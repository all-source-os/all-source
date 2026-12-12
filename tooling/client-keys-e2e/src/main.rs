//! Drives ADR-022 against a local Core and control plane through real HTTP.
//!
//! `setup`: onboard a placeholder tenant, give it an owner by operator
//! invitation, register kid1 as that owner, call the data plane with kid1.
//! `rotate`, once kid1 is an hour old: rotate kid1 to kid2 with the Rust SDK,
//! call with kid2, self-revoke kid1, cascade from kid1, register keys from a
//! public JWKS.
//!
//! `E2E_DIR` holds `secret` (the shared JWT secret of Core and the control
//! plane), `kid1.pem`/`kid1.jwk.json`/`kid1.kid`, `kid2.pem`, and receives
//! `state.json`. `E2E_BASE` is the control plane (default 127.0.0.1:3971).
//! The procedure is in docs/evidence/2026-12-12-tenant-self-serve-client-keys.html.

use std::{
    fs,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use allsource::{
    ClientConfig, Es256AssertionProvider, QueryClient, QueryEventsParams, SuccessorKey,
};
use serde_json::{Value, json};

fn base() -> String {
    std::env::var("E2E_BASE").unwrap_or_else(|_| "http://127.0.0.1:3971".to_string())
}
const AUDIENCE: &str = "https://api.all-source.xyz";
const CLIENT: &str = "e2e-service";

fn dir() -> PathBuf {
    PathBuf::from(std::env::var("E2E_DIR").expect("E2E_DIR"))
}

fn session(sub: &str, tenant: &str, role: &str, email: &str) -> String {
    let secret = fs::read_to_string(dir().join("secret")).expect("secret");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = json!({"sub": sub, "tenant_id": tenant, "role": role, "email": email, "email_verified": true,
        "provider": "google", "username": sub, "iat": now, "exp": now + 3600});
    jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &claims,
        &jsonwebtoken::EncodingKey::from_secret(secret.trim().as_bytes()),
    )
    .expect("session")
}

async fn call(
    http: &reqwest::Client,
    method: reqwest::Method,
    path: &str,
    bearer: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let mut request = http
        .request(method.clone(), format!("{}{path}", base()))
        .bearer_auth(bearer);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.expect("request");
    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    let value = serde_json::from_str(&text).unwrap_or(Value::String(text));
    println!("{method} {path} -> {status} {value}");
    (status, value)
}

fn check(label: &str, ok: bool) {
    println!("{} {label}", if ok { "PASS" } else { "FAIL" });
    if !ok {
        std::process::exit(1);
    }
}

fn state() -> Value {
    serde_json::from_str(&fs::read_to_string(dir().join("state.json")).expect("state.json"))
        .expect("state")
}

fn provider(pem: &str, tenant: &str, kid: &str) -> Es256AssertionProvider {
    Es256AssertionProvider::from_pkcs8_pem(
        &fs::read(dir().join(pem)).expect("pem"),
        CLIENT,
        tenant,
        kid,
        AUDIENCE,
    )
    .expect("provider")
}

fn client(provider: Es256AssertionProvider) -> QueryClient {
    QueryClient::with_config_and_credential_provider(ClientConfig::new(&base(), ""), provider)
        .expect("client")
}

async fn setup(http: &reqwest::Client) {
    let (status, body) = call(
        http,
        reqwest::Method::POST,
        "/api/v1/onboard/start",
        "",
        Some(json!({"email": "e2e@placeholder.test"})),
    )
    .await;
    let tenant = body["tenant_id"]
        .as_str()
        .unwrap_or("onboard-e2e-at-placeholder-test")
        .to_string();
    check(
        "placeholder tenant onboarded",
        status < 300 || status == 409,
    );

    let operator = session("operator-1", "system", "admin", "operator@example.test");
    let owner_sub = "oauth:google:e2e-owner";
    let (status, _) = call(
        http,
        reqwest::Method::GET,
        &format!("/api/v1/tenants/{tenant}/client-keys"),
        &session(owner_sub, &tenant, "developer", "owner@example.test"),
        None,
    )
    .await;
    check("admin-less tenant answers owner_required", status == 403);

    let (status, body) = call(
        http,
        reqwest::Method::POST,
        &format!("/api/v1/admin/tenants/{tenant}/owner-invitations"),
        &operator,
        Some(json!({"email": "owner@example.test"})),
    )
    .await;
    check("operator issues owner invitation", status == 201);
    let token = body["token"].as_str().expect("token").to_string();

    let (_, own) = call(
        http,
        reqwest::Method::POST,
        "/api/v1/onboard/start",
        "",
        Some(json!({"email": "owner@own-workspace.test"})),
    )
    .await;
    let own_tenant = own["tenant_id"]
        .as_str()
        .unwrap_or("onboard-owner-at-own-workspace-test")
        .to_string();
    let (status, body) = call(
        http,
        reqwest::Method::POST,
        "/api/v1/teams/join",
        &session(owner_sub, &own_tenant, "developer", "owner@example.test"),
        Some(json!({"token": token})),
    )
    .await;
    check(
        "new owner joins with matching verified email",
        status == 200 && body["tenant_id"] == tenant.as_str(),
    );
    let owner = body["token"].as_str().expect("session").to_string();

    let (status, body) = call(
        http,
        reqwest::Method::POST,
        &format!("/api/v1/admin/tenants/{tenant}/owner-invitations"),
        &operator,
        Some(json!({"email": "second@example.test"})),
    )
    .await;
    check(
        "second owner invitation refused",
        status == 409 && body["error"] == "team_has_admin",
    );

    let jwk: Value =
        serde_json::from_str(&fs::read_to_string(dir().join("kid1.jwk.json")).expect("jwk"))
            .expect("jwk json");
    let (status, body) = call(
        http,
        reqwest::Method::POST,
        &format!("/api/v1/tenants/{tenant}/client-keys"),
        &owner,
        Some(json!({"client_id": CLIENT, "jwk": jwk, "scopes": ["events:read", "events:write"]})),
    )
    .await;
    check("owner registers kid1", status == 201);
    let kid1 = body["kid"].as_str().expect("kid").to_string();
    let local = fs::read_to_string(dir().join("kid1.kid")).expect("kid1.kid");
    check(
        "server kid equals local RFC 7638 thumbprint",
        local.trim() == kid1,
    );

    let (status, _) = call(http, reqwest::Method::POST, &format!("/api/v1/tenants/{tenant}/client-keys"), &owner,
        Some(json!({"client_id": CLIENT, "jwk": {"kty": "EC", "crv": "P-256", "x": jwk["x"], "y": jwk["y"], "d": "AAAA"}, "scopes": ["events:read"]}))).await;
    check("JWK with d refused", status == 400);

    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let kid1_client = client(provider("kid1.pem", &tenant, &kid1));
    let result = kid1_client
        .query_events(QueryEventsParams {
            limit: Some(1),
            ..Default::default()
        })
        .await;
    println!("kid1 query: {result:?}");
    check("kid1 assertion reaches the data plane", result.is_ok());

    fs::write(
        dir().join("state.json"),
        json!({"tenant": tenant, "owner": owner, "kid1": kid1}).to_string(),
    )
    .expect("state");
}

async fn rotate(http: &reqwest::Client) {
    let state = state();
    let tenant = state["tenant"].as_str().unwrap().to_string();
    let owner = session(
        "oauth:google:e2e-owner",
        &tenant,
        "developer",
        "owner@example.test",
    );
    let kid1 = state["kid1"].as_str().unwrap().to_string();
    let parent = provider("kid1.pem", &tenant, &kid1);
    let successor = SuccessorKey::from_pkcs8_pem(&fs::read(dir().join("kid2.pem")).unwrap())
        .expect("successor");
    let sdk = client(provider("kid1.pem", &tenant, &kid1));

    let rotated = sdk
        .rotate_client_key(&parent, &successor, &["events:read".to_string()], false)
        .await;
    println!("rotate: {rotated:?}");
    check("kid1-signed call rotates to kid2", rotated.is_ok());
    let kid2 = successor.kid().to_string();

    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let kid2_client = client(provider("kid2.pem", &tenant, &kid2));
    check(
        "kid2 reaches the data plane",
        kid2_client
            .query_events(QueryEventsParams {
                limit: Some(1),
                ..Default::default()
            })
            .await
            .is_ok(),
    );

    let revoked = sdk.revoke_own_client_key(&parent).await;
    println!("self-revoke: {revoked:?}");
    check("kid1 revokes itself with a proof", revoked.is_ok());
    check(
        "kid2 outlives its self-revoked parent",
        kid2_client
            .query_events(QueryEventsParams {
                limit: Some(1),
                ..Default::default()
            })
            .await
            .is_ok(),
    );

    let (status, body) = call(
        http,
        reqwest::Method::DELETE,
        &format!("/api/v1/tenants/{tenant}/client-keys/{kid1}?cascade=true"),
        &owner,
        None,
    )
    .await;
    check(
        "owner cascade from revoked kid1 reaches kid2",
        status == 200 && body["cascaded"] == json!([kid2]),
    );
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    check(
        "kid2 refused after cascade",
        kid2_client
            .query_events(QueryEventsParams {
                limit: Some(1),
                ..Default::default()
            })
            .await
            .is_err(),
    );

    let source = format!("/api/v1/tenants/{tenant}/client-key-source");
    let (status, _) = call(
        http,
        reqwest::Method::PUT,
        &source,
        &owner,
        Some(json!({
        "jwks_uri": "https://www.gstatic.com/iap/verify/public_key-jwk", "client_id": "iap-mirror",
        "scopes": ["events:read"], "revoke_missing": false})),
    )
    .await;
    check("owner sets a public JWKS source", status == 200);
    let (status, body) = call(
        http,
        reqwest::Method::POST,
        &format!("{source}/sync"),
        &owner,
        None,
    )
    .await;
    let registered = body["status"]["last"]["registered"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0);
    check(
        "JWKS sync registers the published P-256 keys",
        status == 200 && registered > 0,
    );
    let (status, body) = call(
        http,
        reqwest::Method::GET,
        &format!("/api/v1/tenants/{tenant}/client-keys"),
        &owner,
        None,
    )
    .await;
    let jwks_keys = body["client_keys"]
        .as_array()
        .map(|keys| keys.iter().filter(|k| k["source"] == "jwks").count())
        .unwrap_or(0);
    check(
        "fetched keys are ordinary registrations with source jwks",
        status == 200 && jwks_keys == registered,
    );
}

#[tokio::main]
async fn main() {
    let http = reqwest::Client::new();
    match std::env::args().nth(1).as_deref() {
        Some("setup") => setup(&http).await,
        Some("rotate") => rotate(&http).await,
        _ => {
            eprintln!("usage: client-keys-e2e setup|rotate");
            std::process::exit(2);
        }
    }
}
