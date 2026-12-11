//! Rotation and self-revocation proofs (ADR-022 section 2) match the shared
//! fixture, and the client sends them as the gateway expects.
#![cfg(feature = "es256-assertion")]

use allsource::{
    ClientConfig, Error, Es256AssertionProvider, QueryClient, RetryConfig, SuccessorKey,
    KEY_PROOF_HEADER,
};
use base64::prelude::{Engine, BASE64_URL_SAFE_NO_PAD};
use jsonwebtoken::{decode, Algorithm, DecodingKey, Validation};
use serde_json::{json, Value};
use std::time::Duration;
use wiremock::{
    matchers::{header_exists, method, path},
    Mock, MockServer, Request, ResponseTemplate,
};

// The TypeScript, Python and Go suites and the gateway's interop test read the
// same file.
const FIXTURE: &str = include_str!("fixtures/client_key_proofs.json");
const PARENT_KEY: &str = include_str!("fixtures/es256_interop_test_key.pem");
const SUCCESSOR_KEY: &str = include_str!("fixtures/es256_interop_successor_key.pem");
const CLIENT: &str = "longhand-control-plane";
const TENANT: &str = "asserted-tenant";
const AUDIENCE: &str = "https://api.all-source.xyz";
const IAT: u64 = 1_794_009_600;
const ROTATE_JTI: &str = "8f0c2a4e-1b3d-4c5e-9f60-7a8b9c0d1e2f";
const REVOKE_JTI: &str = "3e2d1c0b-9a8f-4e7d-8c6b-5a4f3e2d1c0b";
const REGENERATE: &str = "regenerate with `cargo test -p allsource --features es256-assertion \
     --test client_key_proofs -- --ignored write_client_key_proofs_fixture`, then re-run every \
     SDK suite and the gateway's interop test";

fn scopes() -> Vec<String> {
    vec!["events:read".into(), "events:write".into()]
}

fn successor() -> SuccessorKey {
    SuccessorKey::from_pkcs8_pem(SUCCESSOR_KEY.as_bytes()).expect("successor key")
}

fn parent(kid: &str) -> Es256AssertionProvider {
    Es256AssertionProvider::from_pkcs8_pem(PARENT_KEY.as_bytes(), CLIENT, TENANT, kid, AUDIENCE)
        .expect("parent provider")
}

fn parent_kid() -> String {
    SuccessorKey::from_pkcs8_pem(PARENT_KEY.as_bytes())
        .expect("parent key")
        .kid()
        .to_owned()
}

fn segment(token: &str, index: usize) -> Value {
    let part = token.split('.').nth(index).expect("three segments");
    serde_json::from_slice(&BASE64_URL_SAFE_NO_PAD.decode(part).expect("base64url"))
        .expect("JSON segment")
}

fn public(jwk: &Value) -> DecodingKey {
    DecodingKey::from_ec_components(jwk["x"].as_str().expect("x"), jwk["y"].as_str().expect("y"))
        .expect("public key")
}

fn verify(token: &str, key: &DecodingKey, aud: &str) -> Value {
    let mut validation = Validation::new(Algorithm::ES256);
    validation.set_audience(&[aud]);
    validation.validate_exp = false;
    decode::<Value>(token, key, &validation)
        .expect("proof verifies")
        .claims
}

fn build_fixture() -> Value {
    let parent_kid = parent_kid();
    let parent = parent(&parent_kid);
    let parent_jwk = SuccessorKey::from_pkcs8_pem(PARENT_KEY.as_bytes())
        .expect("parent key")
        .public_jwk();
    let successor = successor();
    let body = parent
        .rotation_body_at(&successor, &scopes(), false, ROTATE_JTI, IAT)
        .expect("rotation body");
    let revoke = parent
        .revoke_proof_at(REVOKE_JTI, IAT)
        .expect("revoke proof");
    json!({
        "description": "ADR-022 section 2 proofs. Each SDK verifies every token with the named key's public half, and mints the same headers and claims (signatures differ) from the two PEMs at `iat` with the pinned `jti`. The gateway's interop test verifies the same tokens.",
        "client_id": CLIENT,
        "tenant": TENANT,
        "audience": AUDIENCE,
        "iat": IAT,
        "parent": {"key": "es256_interop_test_key.pem", "kid": parent_kid, "jwk": parent_jwk},
        "successor": {"key": "es256_interop_successor_key.pem", "kid": successor.kid(), "jwk": successor.public_jwk()},
        "rotation": {
            "scopes": scopes(),
            "revoke_self": false,
            "jti": ROTATE_JTI,
            "header_parent": segment(body["parent_proof"].as_str().unwrap(), 0),
            "header_successor": segment(body["successor_proof"].as_str().unwrap(), 0),
            "claims": segment(body["parent_proof"].as_str().unwrap(), 1),
            "request": {
                "method": "POST",
                "path": format!("/api/v1/tenants/{TENANT}/client-keys"),
                "headers": {},
                "body": body,
            },
        },
        "revoke": {
            "jti": REVOKE_JTI,
            "header": segment(&revoke, 0),
            "claims": segment(&revoke, 1),
            "request": {
                "method": "DELETE",
                "path": format!("/api/v1/tenants/{TENANT}/client-keys/{parent_kid}"),
                "headers": {KEY_PROOF_HEADER: revoke},
                "body": null,
            },
        },
    })
}

#[test]
#[ignore]
fn write_client_key_proofs_fixture() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/client_key_proofs.json"
    );
    let text = serde_json::to_string_pretty(&build_fixture()).expect("json") + "\n";
    std::fs::write(path, text).expect("write fixture");
}

#[test]
fn the_committed_proofs_verify_and_are_what_the_sdk_mints_today() {
    let committed: Value = serde_json::from_str(FIXTURE).expect("fixture JSON");
    let minted = build_fixture();

    // Everything but the signatures is deterministic.
    let strip = |mut v: Value| {
        v["rotation"]["request"]["body"]["parent_proof"] = Value::Null;
        v["rotation"]["request"]["body"]["successor_proof"] = Value::Null;
        v["revoke"]["request"]["headers"][KEY_PROOF_HEADER] = Value::Null;
        v
    };
    assert_eq!(
        strip(committed.clone()),
        strip(minted),
        "fixture drifted: {REGENERATE}"
    );

    let parent_key = public(&committed["parent"]["jwk"]);
    let successor_key = public(&committed["successor"]["jwk"]);
    let rotation = &committed["rotation"];
    let body = &rotation["request"]["body"];
    let rotate_aud = format!("{AUDIENCE}/client-keys/rotate");
    for (token, key, header) in [
        (
            &body["parent_proof"],
            &parent_key,
            &rotation["header_parent"],
        ),
        (
            &body["successor_proof"],
            &successor_key,
            &rotation["header_successor"],
        ),
    ] {
        let token = token.as_str().expect("proof");
        assert_eq!(&segment(token, 0), header);
        assert_eq!(verify(token, key, &rotate_aud), rotation["claims"]);
    }
    assert_eq!(rotation["header_parent"]["kid"], committed["parent"]["kid"]);
    assert_eq!(
        rotation["header_successor"]["kid"],
        committed["successor"]["kid"]
    );
    assert_eq!(body["jwk"], committed["successor"]["jwk"]);

    let claims = &rotation["claims"];
    assert_eq!(claims["iss"], CLIENT);
    assert_eq!(claims["sub"], TENANT);
    assert_eq!(claims["parent_kid"], committed["parent"]["kid"]);
    assert_eq!(claims["successor_kid"], committed["successor"]["kid"]);
    assert_eq!(
        claims["exp"].as_u64().unwrap() - claims["iat"].as_u64().unwrap(),
        60
    );

    let revoke = &committed["revoke"];
    let proof = revoke["request"]["headers"][KEY_PROOF_HEADER]
        .as_str()
        .expect("revoke proof");
    assert_eq!(segment(proof, 0), revoke["header"]);
    let revoke_claims = verify(
        proof,
        &parent_key,
        &format!("{AUDIENCE}/client-keys/revoke"),
    );
    assert_eq!(revoke_claims, revoke["claims"]);
    assert_eq!(revoke_claims["kid"], committed["parent"]["kid"]);
    assert!(revoke_claims.get("parent_kid").is_none());
}

#[test]
fn the_successor_kid_is_the_rfc7638_thumbprint_of_its_public_jwk() {
    let jwk = successor().public_jwk();
    let canonical = format!(
        r#"{{"crv":"P-256","kty":"EC","x":"{}","y":"{}"}}"#,
        jwk["x"].as_str().unwrap(),
        jwk["y"].as_str().unwrap()
    );
    let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, canonical.as_bytes());
    assert_eq!(
        successor().kid(),
        BASE64_URL_SAFE_NO_PAD.encode(digest.as_ref())
    );
    assert_eq!(jwk.as_object().unwrap().len(), 4, "kty, crv, x, y only");
}

#[test]
fn a_rotation_needs_a_scope() {
    let err = parent(&parent_kid())
        .rotation_body(&successor(), &[], false)
        .expect_err("refused");
    assert!(matches!(err, Error::Config(_)), "{err:?}");
}

fn client(server: &MockServer) -> QueryClient {
    let mut config = ClientConfig::new(&server.uri(), "static-key-not-used");
    config.retry = RetryConfig {
        base_delay: Duration::from_millis(1),
        ..RetryConfig::default()
    };
    QueryClient::with_config(config).expect("client")
}

fn bearer_kid(request: &Request) -> String {
    let value = request.headers.get("authorization").expect("authorization");
    let token = value
        .to_str()
        .unwrap()
        .strip_prefix("Bearer ")
        .expect("bearer");
    segment(token, 0)["kid"].as_str().expect("kid").to_owned()
}

#[tokio::test]
async fn rotate_sends_both_proofs_under_the_parent_bearer_and_mints_anew_per_attempt() {
    let server = MockServer::start().await;
    let parent_kid = parent_kid();
    let successor = successor();
    Mock::given(method("POST"))
        .and(path(format!("/api/v1/tenants/{TENANT}/client-keys")))
        .respond_with(
            ResponseTemplate::new(503)
                .set_body_json(json!({"error": "authority_unavailable", "message": "retry"})),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/api/v1/tenants/{TENANT}/client-keys")))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "kid": successor.kid(), "tenant_id": TENANT, "client_id": CLIENT,
            "alg": "ES256", "role": "developer", "scopes": scopes(), "source": "key",
            "revoked_kid": parent_kid,
        })))
        .mount(&server)
        .await;

    let rotated = client(&server)
        .rotate_client_key(&parent(&parent_kid), &successor, &scopes(), true)
        .await
        .expect("rotated");
    assert_eq!(rotated.kid, successor.kid());
    assert_eq!(rotated.source.as_deref(), Some("key"));
    assert_eq!(rotated.revoked_kid.as_deref(), Some(parent_kid.as_str()));

    let requests = server.received_requests().await.expect("recorded");
    assert_eq!(requests.len(), 2, "503 is retried once");
    let mut jtis = Vec::new();
    for request in &requests {
        assert_eq!(
            bearer_kid(request),
            parent_kid,
            "bearer is the parent's assertion"
        );
        let body: Value = serde_json::from_slice(&request.body).expect("json body");
        let mut keys: Vec<_> = body.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["jwk", "parent_proof", "successor_proof"]);
        assert_eq!(body["jwk"], successor.public_jwk());
        let parent_claims = segment(body["parent_proof"].as_str().unwrap(), 1);
        assert_eq!(
            parent_claims,
            segment(body["successor_proof"].as_str().unwrap(), 1)
        );
        assert_eq!(parent_claims["revoke_self"], true);
        assert_eq!(parent_claims["scopes"], json!(scopes()));
        jtis.push(parent_claims["jti"].as_str().unwrap().to_owned());
    }
    assert_ne!(jtis[0], jtis[1], "a retry never resends a proof");
}

#[tokio::test]
async fn self_revoke_sends_the_key_proof_header_under_its_own_bearer() {
    let server = MockServer::start().await;
    let parent_kid = parent_kid();
    Mock::given(method("DELETE"))
        .and(path(format!(
            "/api/v1/tenants/{TENANT}/client-keys/{parent_kid}"
        )))
        .and(header_exists(KEY_PROOF_HEADER))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "kid": parent_kid, "revoked_at": "2026-12-11T00:00:00Z", "cascaded": [],
        })))
        .mount(&server)
        .await;

    let revoked = client(&server)
        .revoke_own_client_key(&parent(&parent_kid))
        .await
        .expect("revoked");
    assert_eq!(revoked.kid, parent_kid);
    assert!(!revoked.already_revoked && revoked.cascaded.is_empty());

    let requests = server.received_requests().await.expect("recorded");
    assert_eq!(bearer_kid(&requests[0]), parent_kid);
    let proof = requests[0]
        .headers
        .get(KEY_PROOF_HEADER)
        .unwrap()
        .to_str()
        .unwrap();
    let claims = segment(proof, 1);
    assert_eq!(claims["aud"], format!("{AUDIENCE}/client-keys/revoke"));
    assert_eq!(claims["kid"], parent_kid);
    assert_eq!(claims["sub"], TENANT);
}

#[tokio::test]
async fn a_refusal_surfaces_the_gateway_code() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(409).set_body_json(
            json!({"error": "successor_exists", "message": "parent already has an active successor"}),
        ))
        .mount(&server)
        .await;
    let err = client(&server)
        .rotate_client_key(&parent(&parent_kid()), &successor(), &scopes(), false)
        .await
        .expect_err("refused");
    let Error::Api { status, body, .. } = err else {
        panic!("expected Api error, got {err:?}");
    };
    assert_eq!(status, 409);
    assert_eq!(body.unwrap()["error"], "successor_exists");
}
