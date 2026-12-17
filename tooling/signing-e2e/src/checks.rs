//! The flow and its checks, numbered by the Spec's acceptance list.

use std::{
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use allsource::{
    Approver, ClientConfig, CredentialProvider, Error, Es256AssertionProvider,
    FileSignatureRequestParams, OnBehalfOf, QueryClient, SignatureRequest,
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use p256::{
    SecretKey,
    elliptic_curve::sec1::ToEncodedPoint,
    pkcs8::{EncodePrivateKey, LineEnding},
};
use rand_core::{OsRng, RngCore};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use signing_admin::{AdminCall, AdminIdentity};

use crate::stack::{self, CoreKeys, GatewayKeys, Service};

const AUDIENCE: &str = "https://api.all-source.xyz";
const REQUEST_CLIENT: &str = "e2e-request";
const APPROVE_CLIENT: &str = "e2e-approve";
const STRANGER_CLIENT: &str = "e2e-no-grant";

type Outcome<T = ()> = Result<T, String>;

struct Tally(usize);

impl Tally {
    fn check(&mut self, label: &str, ok: bool, saw: impl std::fmt::Display) -> Outcome {
        if ok {
            self.0 += 1;
            println!("PASS {label}");
            Ok(())
        } else {
            Err(format!("{label}: saw {saw}"))
        }
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn random_b64(len: usize) -> String {
    let mut bytes = vec![0u8; len];
    OsRng.fill_bytes(&mut bytes);
    STANDARD.encode(bytes)
}

fn hs256(secret: &str, claims: Value) -> String {
    jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &claims,
        &jsonwebtoken::EncodingKey::from_secret(secret.as_bytes()),
    )
    .expect("hs256")
}

fn session(secret: &str, sub: &str, tenant: &str, role: &str, email: &str) -> String {
    let now = now();
    hs256(
        secret,
        json!({"sub": sub, "tenant_id": tenant, "role": role, "email": email, "email_verified": true,
            "provider": "google", "username": sub, "iat": now, "exp": now + 3600}),
    )
}

/// The 60-second service delegation every app holding `JWT_SECRET` can mint.
fn delegation(secret: &str, tenant: &str) -> String {
    let now = now();
    hs256(
        secret,
        json!({"sub": "svc", "tenant_id": tenant, "role": "admin", "is_api_key": true,
            "credential_kind": "delegation", "iss": "allsource", "iat": now, "exp": now + 60}),
    )
}

struct ClientKey {
    client_id: &'static str,
    pem: String,
    jwk: Value,
    kid: String,
}

impl ClientKey {
    fn generate(client_id: &'static str) -> Self {
        let secret = SecretKey::random(&mut OsRng);
        let point = secret.public_key().to_encoded_point(false);
        let x = URL_SAFE_NO_PAD.encode(point.x().unwrap());
        let y = URL_SAFE_NO_PAD.encode(point.y().unwrap());
        let canonical = format!(r#"{{"crv":"P-256","kty":"EC","x":"{x}","y":"{y}"}}"#);
        Self {
            client_id,
            pem: secret.to_pkcs8_pem(LineEnding::LF).unwrap().to_string(),
            jwk: json!({"kty": "EC", "crv": "P-256", "x": x, "y": y}),
            kid: URL_SAFE_NO_PAD.encode(Sha256::digest(canonical.as_bytes())),
        }
    }

    fn provider(&self, tenant: &str) -> Es256AssertionProvider {
        Es256AssertionProvider::from_pkcs8_pem(
            self.pem.as_bytes(),
            self.client_id,
            tenant,
            &self.kid,
            AUDIENCE,
        )
        .expect("assertion provider")
    }

    fn client(&self, gateway: &str, tenant: &str) -> QueryClient {
        QueryClient::with_config_and_credential_provider(
            ClientConfig::new(gateway, ""),
            self.provider(tenant),
        )
        .expect("client")
    }
}

struct Http(reqwest::Client);

impl Http {
    async fn send(
        &self,
        method: reqwest::Method,
        url: &str,
        bearer: Option<&str>,
        headers: &[(&str, String)],
        body: Option<Vec<u8>>,
    ) -> (u16, Value) {
        let mut req = self.0.request(method, url);
        if let Some(bearer) = bearer {
            req = req.bearer_auth(bearer);
        }
        for (name, value) in headers {
            req = req.header(*name, value);
        }
        if let Some(body) = body {
            req = req.header("content-type", "application/json").body(body);
        }
        match req.send().await {
            Ok(resp) => {
                let status = resp.status().as_u16();
                let text = resp.text().await.unwrap_or_default();
                (
                    status,
                    serde_json::from_str(&text).unwrap_or(Value::String(text)),
                )
            }
            Err(e) => (0, Value::String(e.to_string())),
        }
    }

    async fn json(
        &self,
        method: reqwest::Method,
        url: &str,
        bearer: Option<&str>,
        body: Value,
    ) -> (u16, Value) {
        self.send(
            method,
            url,
            bearer,
            &[],
            Some(serde_json::to_vec(&body).unwrap()),
        )
        .await
    }
}

fn code(value: &Value) -> &str {
    value.get("error").and_then(Value::as_str).unwrap_or("")
}

fn signing_code(err: &Error) -> (u16, String) {
    match err {
        Error::Signing { status, code, .. } => (*status, code.clone()),
        other => (0, format!("{other:?}")),
    }
}

struct Admin {
    identity: AdminIdentity,
    tenant: String,
}

impl Admin {
    async fn send(&self, http: &Http, gateway: &str, call: &AdminCall) -> (u16, Value) {
        let token = call.token(&self.identity, &self.tenant, now() as i64);
        self.send_with(http, gateway, call, token).await
    }

    async fn send_with(
        &self,
        http: &Http,
        gateway: &str,
        call: &AdminCall,
        token: String,
    ) -> (u16, Value) {
        let method = reqwest::Method::from_bytes(call.method.as_bytes()).unwrap();
        let body = (call.method != "GET").then(|| call.body.clone());
        http.send(
            method,
            &format!("{gateway}{}", call.path),
            None,
            &[(signing_admin::ADMIN_HEADER, token)],
            body,
        )
        .await
    }
}

struct Vector {
    seed_b64: String,
    payload: Vec<u8>,
    digest: String,
    signature: String,
    longhand_key_id: String,
}

fn vector() -> Vector {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../apps/core/tests/fixtures/signing/longhand_skill_vector.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let s = |k: &str| v[k].as_str().unwrap().to_string();
    Vector {
        seed_b64: STANDARD.encode(hex::decode(s("seed_hex")).unwrap()),
        payload: s("payload").into_bytes(),
        digest: s("payload_sha256"),
        signature: s("signature_base64"),
        longhand_key_id: s("longhand_key_id"),
    }
}

fn file_params(v: &Vector, crid: Option<&str>) -> FileSignatureRequestParams {
    FileSignatureRequestParams {
        key_alias: "longhand-skills".into(),
        payload_digest: v.digest.clone(),
        payload_size: v.payload.len() as u64,
        purpose: "longhand.skill.publish".into(),
        subject: "pr-summary@1.2.0".into(),
        on_behalf_of: OnBehalfOf {
            subject: "user-7".into(),
            kind: "agent".into(),
        },
        expires_in_seconds: None,
        client_request_id: crid.map(str::to_string),
    }
}

fn approver() -> Approver {
    Approver::human("user-admin-1", "admin@e2e.test")
}

struct Secrets {
    jwt: String,
    master: String,
    caller_seed: String,
    caller_pub: String,
    admin_line: String,
    admin_key: PathBuf,
}

fn secrets(dir: &Path) -> Secrets {
    let caller_seed = random_b64(32);
    let caller_seed_bytes: [u8; 32] = STANDARD.decode(&caller_seed).unwrap().try_into().unwrap();
    let caller_pub = STANDARD.encode(
        ed25519_dalek::SigningKey::from_bytes(&caller_seed_bytes)
            .verifying_key()
            .to_bytes(),
    );
    let admin_key = dir.join("signing-admin.key");
    let admin_line = signing_admin::keygen(&admin_key, "owner-e2e").expect("keygen");
    Secrets {
        jwt: random_b64(32),
        master: random_b64(32),
        caller_seed,
        caller_pub,
        admin_line,
        admin_key,
    }
}

async fn start(dir: &Path, data: &Path, s: &Secrets, tag: &str) -> Outcome<(Service, Service)> {
    let core = stack::start_core(
        data,
        &CoreKeys {
            jwt_secret: &s.jwt,
            master_key: Some(&s.master),
            caller_pubkey: Some(&s.caller_pub),
            admin_pubkeys: Some(&s.admin_line),
        },
        &dir.join(format!("core-{tag}.log")),
    )
    .await?;
    let gateway = stack::start_gateway(
        &GatewayKeys {
            jwt_secret: &s.jwt,
            core_url: &core.url,
            caller_key: Some(&s.caller_seed),
            admin_pubkeys: Some(&s.admin_line),
        },
        &dir.join(format!("gateway-{tag}.log")),
    )
    .await?;
    Ok((core, gateway))
}

/// Onboards a tenant, gives it an owner and registers `keys` as that owner.
async fn tenant_with_keys(
    http: &Http,
    gw: &str,
    secret: &str,
    keys: &[&ClientKey],
    t: &mut Tally,
) -> Outcome<(String, String)> {
    let (status, body) = http
        .json(
            reqwest::Method::POST,
            &format!("{gw}/api/v1/onboard/start"),
            None,
            json!({"email": "e2e@signing.test"}),
        )
        .await;
    t.check(
        "tenant onboarded",
        status < 300 || status == 409,
        format!("{status} {body}"),
    )?;
    let tenant = body["tenant_id"]
        .as_str()
        .unwrap_or("onboard-e2e-at-signing-test")
        .to_string();

    let operator = session(secret, "operator-1", "system", "admin", "operator@e2e.test");
    let (status, body) = http
        .json(
            reqwest::Method::POST,
            &format!("{gw}/api/v1/admin/tenants/{tenant}/owner-invitations"),
            Some(&operator),
            json!({"email": "owner@e2e.test"}),
        )
        .await;
    t.check(
        "operator invites the owner",
        status == 201,
        format!("{status} {body}"),
    )?;
    let token = body["token"].as_str().unwrap_or_default().to_string();

    let (_, own) = http
        .json(
            reqwest::Method::POST,
            &format!("{gw}/api/v1/onboard/start"),
            None,
            json!({"email": "owner@own.e2e.test"}),
        )
        .await;
    let own_tenant = own["tenant_id"]
        .as_str()
        .unwrap_or("onboard-owner-at-own-e2e-test")
        .to_string();
    let owner_sub = "oauth:google:e2e-signing-owner";
    let (status, body) = http
        .json(
            reqwest::Method::POST,
            &format!("{gw}/api/v1/teams/join"),
            Some(&session(
                secret,
                owner_sub,
                &own_tenant,
                "developer",
                "owner@e2e.test",
            )),
            json!({"token": token}),
        )
        .await;
    t.check(
        "owner joins the tenant",
        status == 200,
        format!("{status} {body}"),
    )?;
    let owner = body["token"].as_str().unwrap_or_default().to_string();

    for key in keys {
        let (status, body) = http
            .json(
                reqwest::Method::POST,
                &format!("{gw}/api/v1/tenants/{tenant}/client-keys"),
                Some(&owner),
                json!({"client_id": key.client_id, "jwk": key.jwk, "scopes": ["events:read"]}),
            )
            .await;
        t.check(
            &format!("owner registers {} key", key.client_id),
            status == 201 && body["kid"] == key.kid.as_str(),
            format!("{status} {body}"),
        )?;
    }
    Ok((tenant, owner))
}

fn verify(public_key_b64: &str, payload: &[u8], signature_b64: &str) -> bool {
    let Ok(key) = STANDARD.decode(public_key_b64) else {
        return false;
    };
    let Ok(key) = <[u8; 32]>::try_from(key.as_slice()) else {
        return false;
    };
    let Ok(sig) = STANDARD.decode(signature_b64) else {
        return false;
    };
    let Ok(sig) = Signature::from_slice(&sig) else {
        return false;
    };
    VerifyingKey::from_bytes(&key).is_ok_and(|k| k.verify(payload, &sig).is_ok())
}

pub async fn run() -> Outcome<usize> {
    let workspace = tempfile::tempdir().map_err(|e| e.to_string())?;
    let dir = workspace.path().to_path_buf();
    let data = dir.join("core-data");
    std::fs::create_dir_all(&data).map_err(|e| e.to_string())?;
    let s = secrets(&dir);
    let http = Http(reqwest::Client::new());
    let v = vector();
    let mut t = Tally(0);

    // 1. Unconfigured: Core without the master key, a gateway without its caller key.
    {
        std::fs::create_dir_all(dir.join("core-unconfigured")).map_err(|e| e.to_string())?;
        let core = stack::start_core(
            &dir.join("core-unconfigured"),
            &CoreKeys {
                jwt_secret: &s.jwt,
                master_key: None,
                caller_pubkey: Some(&s.caller_pub),
                admin_pubkeys: Some(&s.admin_line),
            },
            &dir.join("core-unconfigured.log"),
        )
        .await?;
        let (status, body) = http
            .send(
                reqwest::Method::GET,
                &format!("{}/api/v1/signing/keys", core.url),
                Some(&delegation(&s.jwt, "any")),
                &[],
                None,
            )
            .await;
        t.check(
            "1 Core without master key answers 503 kms_unavailable",
            status == 503 && code(&body) == "kms_unavailable",
            format!("{status} {body}"),
        )?;
        let gateway = stack::start_gateway(
            &GatewayKeys {
                jwt_secret: &s.jwt,
                core_url: &core.url,
                caller_key: None,
                admin_pubkeys: Some(&s.admin_line),
            },
            &dir.join("gateway-unconfigured.log"),
        )
        .await?;
        let (status, body) = http
            .json(
                reqwest::Method::POST,
                &format!("{}/api/v1/signing/admin/keys", gateway.url),
                None,
                json!({}),
            )
            .await;
        t.check(
            "1 gateway without caller key answers 503 signing_unconfigured",
            status == 503 && code(&body) == "signing_unconfigured",
            format!("{status} {body}"),
        )?;
    }

    let (mut core, gateway) = start(&dir, &data, &s, "a").await?;
    let gw = gateway.url.clone();

    let request_key = ClientKey::generate(REQUEST_CLIENT);
    let rotated_request_key = ClientKey::generate(REQUEST_CLIENT);
    let approve_key = ClientKey::generate(APPROVE_CLIENT);
    let stranger_key = ClientKey::generate(STRANGER_CLIENT);
    let (tenant, owner) = tenant_with_keys(
        &http,
        &gw,
        &s.jwt,
        &[
            &request_key,
            &approve_key,
            &stranger_key,
            &rotated_request_key,
        ],
        &mut t,
    )
    .await?;

    // The forged registration lands before any assertion of this tenant is
    // verified, so the gateway's per-tenant key cache reads it from Core.
    let forged_key = ClientKey::generate("e2e-forged");
    let event = json!({"event_type": "clientkey.registered", "entity_id": format!("clientkey:{tenant}"), "tenant_id": tenant,
        "payload": {"kid": forged_key.kid, "client_id": forged_key.client_id, "tenant_id": tenant, "alg": "ES256", "jwk": forged_key.jwk,
            "role": "serviceaccount", "scopes": ["events:read"], "active": true, "created_at": "2026-12-16T00:00:00Z", "created_by": "forger"}});
    let (status, body) = http
        .json(
            reqwest::Method::POST,
            &format!("{}/api/v1/events", core.url),
            Some(&delegation(&s.jwt, &tenant)),
            event,
        )
        .await;
    t.check(
        "5 Core accepts a registration appended under JWT_SECRET",
        status < 300,
        format!("{status} {body}"),
    )?;

    let admin = Admin {
        identity: AdminIdentity {
            key: signing_admin::read_key_file(&s.admin_key).map_err(|e| e.to_string())?,
            kid: "owner-e2e".into(),
            sub: "e2e-owner".into(),
        },
        tenant: tenant.clone(),
    };

    // 2. Seed import through the admin routes, and every way it is refused.
    let seed: [u8; 32] = STANDARD.decode(&v.seed_b64).unwrap().try_into().unwrap();
    let import = AdminCall::import_key("longhand-skills", "longhand.skill.publish", &seed).unwrap();
    let token = import.token(&admin.identity, &tenant, now() as i64);
    let (status, body) = http
        .send(
            reqwest::Method::POST,
            &format!("{gw}{}", import.path),
            Some(&owner),
            &[],
            Some(import.body.clone()),
        )
        .await;
    t.check(
        "2 import with a dashboard session is 403 signing_admin_required",
        status == 403 && code(&body) == "signing_admin_required",
        format!("{status} {body}"),
    )?;
    let (status, body) = admin.send_with(&http, &gw, &import, token.clone()).await;
    t.check(
        "2 import through signing-admin is 201",
        status == 201,
        format!("{status} {body}"),
    )?;
    t.check(
        "2 import response never carries the seed",
        !body.to_string().contains(&v.seed_b64),
        "seed in body",
    )?;
    let (status, body) = admin.send_with(&http, &gw, &import, token).await;
    t.check(
        "2 replayed admin jti is 403 signing_admin_required",
        status == 403 && code(&body) == "signing_admin_required",
        format!("{status} {body}"),
    )?;
    let mut tampered = import.clone();
    tampered.path = "/api/v1/signing/admin/keys".into();
    let wrong_path = tampered.token(&admin.identity, &tenant, now() as i64);
    let (status, _) = admin.send_with(&http, &gw, &import, wrong_path).await;
    t.check(
        "2 admin token for another path is 403",
        status == 403,
        status,
    )?;
    let stale = import.token(&admin.identity, &tenant, now() as i64 - 1000);
    let (status, _) = admin.send_with(&http, &gw, &import, stale).await;
    t.check("2 expired admin token is 403", status == 403, status)?;

    let reader = request_key.client(&gw, &tenant);

    // Grants, and 13: one client_id never holds request and approve.
    for (key, role) in [
        (&request_key, "request"),
        (&rotated_request_key, "request"),
        (&approve_key, "approve"),
    ] {
        let (status, body) = admin
            .send(
                &http,
                &gw,
                &AdminCall::grant(key.client_id, &key.kid, role, false),
            )
            .await;
        t.check(
            &format!("grant {role} to {}", key.client_id),
            status == 201,
            format!("{status} {body}"),
        )?;
    }
    let (status, body) = admin
        .send(
            &http,
            &gw,
            &AdminCall::grant(REQUEST_CLIENT, &request_key.kid, "approve", false),
        )
        .await;
    t.check(
        "13 approve for a request client_id is 409 grant_conflict",
        status == 409 && code(&body) == "grant_conflict",
        format!("{status} {body}"),
    )?;

    let key = reader
        .get_signing_key("longhand-skills")
        .await
        .map_err(|e| format!("{e:?}"))?;
    t.check(
        "2 key reads back imported with its creator",
        key.origin == "imported" && key.created_by == "e2e-owner",
        format!("{key:?}"),
    )?;
    let pk = STANDARD.decode(&key.public_key).unwrap();
    t.check(
        "6 derive_key_id of the public key is Longhand's key_id",
        hex::encode(&Sha256::digest(&pk)[..8]) == v.longhand_key_id,
        hex::encode(&Sha256::digest(&pk)[..8]),
    )?;

    // 3. Filing and idempotency.
    let requester = request_key.client(&gw, &tenant);
    let approver_client = approve_key.client(&gw, &tenant);
    let filed = requester
        .file_signature_request(file_params(&v, Some("crid-1")))
        .await
        .map_err(|e| format!("{e:?}"))?;
    t.check(
        "3 filing is 201",
        filed.created && filed.request.state == "pending",
        format!("{filed:?}"),
    )?;
    let again = requester
        .file_signature_request(file_params(&v, Some("crid-1")))
        .await
        .map_err(|e| format!("{e:?}"))?;
    t.check(
        "3 same id and fields is 200 with the same request",
        !again.created && again.request.request_id == filed.request.request_id,
        format!("{again:?}"),
    )?;
    let mut changed = file_params(&v, Some("crid-1"));
    changed.subject = "pr-summary@1.2.1".into();
    let err = requester.file_signature_request(changed).await.unwrap_err();
    t.check(
        "3 same id, other fields is 409 client_request_id_reused",
        signing_code(&err) == (409, "client_request_id_reused".into()),
        format!("{:?}", signing_code(&err)),
    )?;

    // 4 and 23: credentials that never reach a request route.
    let stranger = stranger_key.client(&gw, &tenant);
    let err = stranger
        .file_signature_request(file_params(&v, None))
        .await
        .unwrap_err();
    t.check(
        "4 key with no grant is 403 signing_role_required",
        signing_code(&err) == (403, "signing_role_required".into()),
        format!("{:?}", signing_code(&err)),
    )?;
    let (status, body) = http
        .send(
            reqwest::Method::GET,
            &format!("{gw}/api/v1/signing/keys"),
            Some(&owner),
            &[],
            None,
        )
        .await;
    t.check(
        "4 dashboard session is 403 signing_credential_refused",
        status == 403 && code(&body) == "signing_credential_refused",
        format!("{status} {body}"),
    )?;
    let forged = hs256(
        &s.jwt,
        json!({"sub": format!("{REQUEST_CLIENT}:{}", request_key.kid), "tenant_id": tenant, "role": "serviceaccount",
        "is_api_key": true, "credential_kind": "client_assertion", "iat": now(), "exp": now() + 60}),
    );
    let (status, body) = http
        .send(
            reqwest::Method::GET,
            &format!("{gw}/api/v1/signing/keys"),
            Some(&forged),
            &[],
            None,
        )
        .await;
    t.check(
        "23 HS256 token claiming client_assertion is 403 signing_credential_refused",
        status == 403 && code(&body) == "signing_credential_refused",
        format!("{status} {body}"),
    )?;

    // 5. A registration appended straight into Core authenticates but holds no grant.
    let err = forged_key
        .client(&gw, &tenant)
        .list_signing_keys()
        .await
        .unwrap_err();
    t.check(
        "5 registration appended straight into Core is 403 signing_role_required",
        signing_code(&err) == (403, "signing_role_required".into()),
        format!("{err:?}"),
    )?;

    // 6 and 7: approve.
    let id = filed.request.request_id.clone();
    let err = requester
        .approve_signature_request(&id, &v.digest, &v.payload, &approver())
        .await
        .unwrap_err();
    t.check(
        "6 approve with the request key is 403 signing_role_required",
        signing_code(&err) == (403, "signing_role_required".into()),
        format!("{:?}", signing_code(&err)),
    )?;
    let mut wrong = v.payload.clone();
    wrong[0] ^= 1;
    let err = approver_client
        .approve_signature_request(&id, &v.digest, &wrong, &approver())
        .await
        .unwrap_err();
    t.check(
        "6 wrong payload is 409 digest_mismatch",
        signing_code(&err) == (409, "digest_mismatch".into()),
        format!("{:?}", signing_code(&err)),
    )?;
    let issued: SignatureRequest = approver_client
        .approve_signature_request(&id, &v.digest, &v.payload, &approver())
        .await
        .map_err(|e| format!("{e:?}"))?;
    let signature = issued.signature.clone().unwrap_or_default();
    t.check(
        "6 approval issues a signature that verifies over the payload",
        issued.state == "issued"
            && verify(
                issued.public_key.as_deref().unwrap_or(""),
                &v.payload,
                &signature,
            ),
        format!("{issued:?}"),
    )?;
    t.check(
        "6 the signature is byte-identical to Longhand's own",
        signature == v.signature,
        &signature,
    )?;
    let err = approver_client
        .approve_signature_request(&id, &v.digest, &v.payload, &approver())
        .await
        .unwrap_err();
    t.check(
        "7 second approve is 409 request_not_pending",
        signing_code(&err) == (409, "request_not_pending".into()),
        format!("{:?}", signing_code(&err)),
    )?;

    // 8. Core trusts only the caller token, never the HS256 delegation.
    let body = serde_json::to_vec(&json!({"payload_digest": v.digest, "payload": STANDARD.encode(&v.payload), "approver": {"subject": "x", "display": "x", "session_kind": "human"}})).unwrap();
    let (status, resp) = http
        .send(
            reqwest::Method::POST,
            &format!("{}/api/v1/signing/requests/{id}/approve", core.url),
            Some(&delegation(&s.jwt, &tenant)),
            &[],
            Some(body),
        )
        .await;
    t.check(
        "8 Core approve with a delegation and no caller token is 403 caller_token_required",
        status == 403 && code(&resp) == "caller_token_required",
        format!("{status} {resp}"),
    )?;

    // 9. Reject.
    let second = requester
        .file_signature_request(file_params(&v, Some("crid-2")))
        .await
        .map_err(|e| format!("{e:?}"))?
        .request;
    let err = requester
        .reject_signature_request(&second.request_id, &v.digest, "no", &approver())
        .await
        .unwrap_err();
    t.check(
        "9 reject with the request key is 403 signing_role_required",
        signing_code(&err).0 == 403,
        format!("{:?}", signing_code(&err)),
    )?;
    let rejected = approver_client
        .reject_signature_request(&second.request_id, &v.digest, "wrong version", &approver())
        .await
        .map_err(|e| format!("{e:?}"))?;
    t.check(
        "9 reject with the approve key is rejected",
        rejected.state == "rejected",
        &rejected.state,
    )?;
    let err = approver_client
        .approve_signature_request(&second.request_id, &v.digest, &v.payload, &approver())
        .await
        .unwrap_err();
    t.check(
        "9 approve after reject is 409",
        signing_code(&err).0 == 409,
        format!("{:?}", signing_code(&err)),
    )?;

    // 10. Cancel.
    let third = requester
        .file_signature_request(file_params(&v, Some("crid-3")))
        .await
        .map_err(|e| format!("{e:?}"))?
        .request;
    let err = approver_client
        .cancel_signature_request(&third.request_id)
        .await
        .unwrap_err();
    t.check(
        "10 cancel by a key without request is 403",
        signing_code(&err).0 == 403,
        format!("{:?}", signing_code(&err)),
    )?;
    let cancelled = rotated_request_key
        .client(&gw, &tenant)
        .cancel_signature_request(&third.request_id)
        .await
        .map_err(|e| format!("{e:?}"))?;
    t.check(
        "10 a rotated key of the requester's client_id cancels",
        cancelled.state == "cancelled",
        &cancelled.state,
    )?;

    // 14. Disable and enable the key.
    let (status, _) = admin
        .send(
            &http,
            &gw,
            &AdminCall::set_key_enabled("longhand-skills", false).unwrap(),
        )
        .await;
    t.check("14 key disabled", status == 200, status)?;
    let err = requester
        .file_signature_request(file_params(&v, None))
        .await
        .unwrap_err();
    t.check(
        "14 filing against a disabled key is 409 key_disabled",
        signing_code(&err) == (409, "key_disabled".into()),
        format!("{:?}", signing_code(&err)),
    )?;
    let (status, _) = admin
        .send(
            &http,
            &gw,
            &AdminCall::set_key_enabled("longhand-skills", true).unwrap(),
        )
        .await;
    t.check("14 key enabled", status == 200, status)?;

    // 15. Body limits at the gateway and at Core.
    let provider = request_key.provider(&tenant);
    let huge = vec![b'a'; 7 << 20];
    let (status, body) = http
        .send(
            reqwest::Method::POST,
            &format!("{gw}/api/v1/signing/requests/{id}/approve"),
            Some(&provider.single_use_bearer().unwrap()),
            &[],
            Some(huge.clone()),
        )
        .await;
    t.check(
        "15 gateway answers an oversize body 413 payload_too_large",
        status == 413 && code(&body) == "payload_too_large",
        format!("{status} {body}"),
    )?;
    let (status, body) = http
        .send(
            reqwest::Method::POST,
            &format!("{}/api/v1/signing/requests", core.url),
            Some(&delegation(&s.jwt, &tenant)),
            &[],
            Some(vec![b'a'; 17 << 10]),
        )
        .await;
    t.check(
        "15 Core answers an oversize body 413 payload_too_large",
        status == 413 && code(&body) == "payload_too_large",
        format!("{status} {body}"),
    )?;

    // 22. One assertion, two signing writes.
    let assertion = provider.single_use_bearer().unwrap();
    let filing = serde_json::to_vec(&json!({"key_alias": "longhand-skills", "payload_digest": v.digest, "payload_size": v.payload.len(),
        "purpose": "p", "subject": "s", "on_behalf_of": {"subject": "u", "kind": "agent"}})).unwrap();
    let (first, _) = http
        .send(
            reqwest::Method::POST,
            &format!("{gw}/api/v1/signing/requests"),
            Some(&assertion),
            &[],
            Some(filing.clone()),
        )
        .await;
    let (status, body) = http
        .send(
            reqwest::Method::POST,
            &format!("{gw}/api/v1/signing/requests"),
            Some(&assertion),
            &[],
            Some(filing),
        )
        .await;
    t.check(
        "22 the same assertion's second signing write is 403 assertion_replayed",
        first == 201 && status == 403 && code(&body) == "assertion_replayed",
        format!("{first} then {status} {body}"),
    )?;

    // 11. The gateway's per-tenant write ceiling.
    // Raw HTTP: the SDK resends a rate-limited filing once after Retry-After,
    // which would hide the 429 this check is looking for.
    let mut limited = None;
    for i in 0..70 {
        let body = serde_json::to_vec(
            &json!({"key_alias": "longhand-skills", "payload_digest": v.digest,
            "payload_size": v.payload.len(), "purpose": "burst", "subject": format!("burst-{i}"),
            "on_behalf_of": {"subject": "u", "kind": "agent"}}),
        )
        .unwrap();
        let (status, body) = http
            .send(
                reqwest::Method::POST,
                &format!("{gw}/api/v1/signing/requests"),
                Some(&provider.single_use_bearer().unwrap()),
                &[],
                Some(body),
            )
            .await;
        if status != 201 {
            limited = Some((status, code(&body).to_string()));
            break;
        }
    }
    t.check(
        "11 writes past 60 a minute are 429 signing_rate_limited",
        limited
            .as_ref()
            .is_some_and(|(s, c)| *s == 429 && c == "signing_rate_limited"),
        format!("{limited:?}"),
    )?;

    // 16. A restart keeps the issued request and the key.
    core.stop();
    drop(gateway);
    let (core2, gateway2) = start(&dir, &data, &s, "b").await?;
    let requester = request_key.client(&gateway2.url, &tenant);
    let approver_client = approve_key.client(&gateway2.url, &tenant);
    let read = requester
        .get_signature_request(&id)
        .await
        .map_err(|e| format!("{e:?}"))?;
    t.check(
        "16 after restart the request reads issued with the same signature",
        read.state == "issued" && read.signature.as_deref() == Some(signature.as_str()),
        format!("{read:?}"),
    )?;
    let fresh = requester
        .file_signature_request(file_params(&v, Some("after-restart")))
        .await
        .map_err(|e| format!("{e:?}"))?
        .request;
    let resigned = approver_client
        .approve_signature_request(&fresh.request_id, &v.digest, &v.payload, &approver())
        .await
        .map_err(|e| format!("{e:?}"))?;
    t.check(
        "16 after restart a new request signs with the unwrapped key",
        resigned.signature.as_deref() == Some(v.signature.as_str()),
        format!("{resigned:?}"),
    )?;

    for (n, why) in [
        (
            "11 (101st pending)",
            "the 60/min gateway ceiling is reached first; covered by Core signing_lifecycle invariant_3",
        ),
        (
            "12",
            "a second tenant's ids answering 404: covered by Core signing_lifecycle invariant_6",
        ),
        (
            "17, 24",
            "expiry and the sweeper on an injected clock: Core signing_expiry and signing_lifecycle invariant_5",
        ),
        (
            "18",
            "follower read_only and home routing: Core signing_routes and gateway TestSigningHomeRouting",
        ),
        (
            "19",
            "MCP tools: apps/mcp-server-elixir mcp_tools_signing_test.exs",
        ),
        (
            "20, 21",
            "restore drill and Longhand end to end: owner and Longhand steps",
        ),
    ] {
        println!("ELSEWHERE {n}: {why}");
    }
    drop((core2, gateway2));
    Ok(t.0)
}
