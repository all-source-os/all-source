//! Core spends a client assertion on its first signing write (ADR-026
//! invariant 7), so two signing writes inside the assertion cache window must
//! carry two different assertions, while reads keep the cached one.
#![cfg(feature = "es256-assertion")]

use allsource::{
    Approver, ClientConfig, Es256AssertionProvider, FileSignatureRequestParams, OnBehalfOf,
    QueryClient,
};
use base64::prelude::{Engine, BASE64_URL_SAFE_NO_PAD};
use serde_json::{json, Value};
use wiremock::{matchers::any, Mock, MockServer, ResponseTemplate};

const KEY: &str = include_str!("fixtures/es256_interop_test_key.pem");

fn jti(authorization: &str) -> String {
    let token = authorization.trim_start_matches("Bearer ");
    let claims: Value = serde_json::from_slice(
        &BASE64_URL_SAFE_NO_PAD
            .decode(token.split('.').nth(1).unwrap())
            .unwrap(),
    )
    .unwrap();
    claims["jti"].as_str().unwrap().to_string()
}

fn request_body() -> Value {
    json!({
        "request_id": "r1", "state": "pending", "key_alias": "k", "key_id": "id",
        "purpose": "p", "subject": "s", "payload_digest": "d", "payload_size": 1,
        "client_request_id": null,
        "requester": {"client_id": "c", "thumbprint": "t"},
        "on_behalf_of": {"subject": "u", "kind": "agent"},
        "expires_at": "2026-12-19T12:00:00Z", "requested_at": "2026-12-16T12:00:00Z",
        "history": []
    })
}

#[tokio::test]
async fn every_signing_write_carries_a_fresh_assertion_and_reads_reuse_one() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(201).set_body_json(request_body()))
        .mount(&server)
        .await;
    let provider = Es256AssertionProvider::from_pkcs8_pem(
        KEY.as_bytes(),
        "longhand-control-plane",
        "asserted-tenant",
        "kid-1",
        "https://api.all-source.xyz",
    )
    .unwrap();
    let client = QueryClient::with_config_and_credential_provider(
        ClientConfig::new(&server.uri(), ""),
        provider,
    )
    .unwrap();

    let params = FileSignatureRequestParams {
        key_alias: "k".into(),
        payload_digest: "d".into(),
        payload_size: 1,
        purpose: "p".into(),
        subject: "s".into(),
        on_behalf_of: OnBehalfOf {
            subject: "u".into(),
            kind: "agent".into(),
        },
        expires_in_seconds: None,
        client_request_id: None,
    };
    client.file_signature_request(params.clone()).await.unwrap();
    client.file_signature_request(params).await.unwrap();
    client.cancel_signature_request("r1").await.unwrap();
    client
        .approve_signature_request("r1", "d", b"x", &Approver::human("a", "a"))
        .await
        .unwrap();
    client.get_signature_request("r1").await.unwrap();
    client.get_signature_request("r1").await.unwrap();

    let jtis: Vec<String> = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| jti(r.headers.get("authorization").unwrap().to_str().unwrap()))
        .collect();
    assert_eq!(jtis.len(), 6);
    let writes: std::collections::HashSet<_> = jtis[..4].iter().collect();
    assert_eq!(
        writes.len(),
        4,
        "each signing write has its own jti: {jtis:?}"
    );
    assert_eq!(jtis[4], jtis[5], "reads reuse the cached assertion");
    assert!(
        !writes.contains(&jtis[4]),
        "a write's assertion is never cached"
    );
}
