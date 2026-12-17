use allsource_core::infrastructure::security::signing_tokens::{
    ASSERTION_REPLAY_WINDOW_SECS, AssertionReplayGuard, CallerExpectation, SigningTokenKeys,
    TokenError, parse_admin_keys, parse_public_key, verify_admin_token, verify_caller_token,
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

const NOW: i64 = 1_800_000_000;
const APPROVE: &str = "POST /api/v1/signing/requests/{id}/approve";
const DIGEST: &str = "389e21201b54373697fdac804a6c9048da9a0ae6ccd28b9436452b7103a586ae";
const BODY: &[u8] = br#"{"payload_digest":"389e"}"#;

fn gateway_key() -> SigningKey {
    SigningKey::from_bytes(&[1u8; 32])
}

fn admin_key() -> SigningKey {
    SigningKey::from_bytes(&[2u8; 32])
}

fn sha(body: &[u8]) -> String {
    hex::encode(Sha256::digest(body))
}

fn mint(key: &SigningKey, header: &Value, claims: &Value) -> String {
    let h = URL_SAFE_NO_PAD.encode(serde_json::to_vec(header).unwrap());
    let c = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).unwrap());
    let signature = key.sign(format!("{h}.{c}").as_bytes());
    format!("{h}.{c}.{}", URL_SAFE_NO_PAD.encode(signature.to_bytes()))
}

fn caller_claims() -> Value {
    json!({
        "aud": "core-signing",
        "tenant_id": "tenant-a",
        "route": APPROVE,
        "client_id": "approver-client",
        "thumbprint": "thumb-1",
        "assertion_jti": "jti-1",
        "body_sha256": sha(BODY),
        "iat": NOW,
        "exp": NOW + 60,
        "request_id": "req-1",
        "payload_digest": DIGEST,
    })
}

fn expectation() -> CallerExpectation<'static> {
    CallerExpectation {
        tenant_id: "tenant-a",
        route: APPROVE,
        body: BODY,
        request_id: Some("req-1"),
        payload_digest: Some(DIGEST),
    }
}

fn caller(claims: &Value) -> String {
    mint(
        &gateway_key(),
        &json!({"alg": "EdDSA", "typ": "JWT"}),
        claims,
    )
}

fn verify(token: &str, now: i64) -> Result<String, TokenError> {
    verify_caller_token(token, &gateway_key().verifying_key(), &expectation(), now)
        .map(|claims| claims.client_id)
}

fn with(mut claims: Value, field: &str, value: Value) -> Value {
    if value.is_null() {
        claims.as_object_mut().unwrap().remove(field);
    } else {
        claims[field] = value;
    }
    claims
}

#[test]
fn a_valid_caller_token_yields_the_principal() {
    let claims = verify_caller_token(
        &caller(&caller_claims()),
        &gateway_key().verifying_key(),
        &expectation(),
        NOW + 10,
    )
    .unwrap();
    assert_eq!(claims.client_id, "approver-client");
    assert_eq!(claims.thumbprint, "thumb-1");
    assert_eq!(claims.assertion_jti, "jti-1");
}

#[test]
fn every_caller_mismatch_is_caller_token_required() {
    let refused = |claims: Value, label: &str| {
        let err = verify(&caller(&claims), NOW).expect_err(label);
        assert_eq!(err.code(), "caller_token_required", "{label}");
    };
    refused(with(caller_claims(), "aud", json!("other")), "aud");
    refused(
        with(caller_claims(), "tenant_id", json!("tenant-b")),
        "tenant",
    );
    refused(
        with(
            caller_claims(),
            "route",
            json!("POST /api/v1/signing/requests/{id}/reject"),
        ),
        "route",
    );
    refused(
        with(caller_claims(), "body_sha256", json!(sha(b"other"))),
        "body",
    );
    refused(
        with(caller_claims(), "request_id", json!("req-2")),
        "request",
    );
    refused(
        with(caller_claims(), "request_id", Value::Null),
        "request missing",
    );
    refused(
        with(caller_claims(), "payload_digest", json!("0".repeat(64))),
        "digest",
    );
    refused(
        with(caller_claims(), "payload_digest", Value::Null),
        "digest missing",
    );
    refused(with(caller_claims(), "client_id", json!("")), "principal");
}

#[test]
fn caller_token_on_a_route_without_request_must_not_carry_one() {
    let claims = with(
        with(
            caller_claims(),
            "route",
            json!("POST /api/v1/signing/requests"),
        ),
        "payload_digest",
        Value::Null,
    );
    let expect = CallerExpectation {
        route: "POST /api/v1/signing/requests",
        request_id: None,
        payload_digest: None,
        ..expectation()
    };
    let err = verify_caller_token(
        &caller(&claims),
        &gateway_key().verifying_key(),
        &expect,
        NOW,
    )
    .unwrap_err();
    assert_eq!(err.code(), "caller_token_required");

    let claims = with(claims, "request_id", Value::Null);
    verify_caller_token(
        &caller(&claims),
        &gateway_key().verifying_key(),
        &expect,
        NOW,
    )
    .unwrap();
}

#[test]
fn caller_expiry_allows_30_seconds_of_skew() {
    let token = caller(&caller_claims());
    assert!(verify(&token, NOW + 60 + 30).is_ok());
    assert_eq!(
        verify(&token, NOW + 60 + 31).unwrap_err().code(),
        "caller_token_required"
    );
    assert!(verify(&token, NOW - 30).is_ok());
    assert!(verify(&token, NOW - 31).is_err(), "iat in the future");
}

#[test]
fn caller_token_signed_by_another_key_or_alg_is_refused() {
    let forged = mint(&admin_key(), &json!({"alg": "EdDSA"}), &caller_claims());
    assert!(verify(&forged, NOW).is_err());

    let hs = mint(&gateway_key(), &json!({"alg": "HS256"}), &caller_claims());
    assert!(verify(&hs, NOW).is_err());

    let token = caller(&caller_claims());
    let mut parts: Vec<&str> = token.split('.').collect();
    let tampered = URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(&with(caller_claims(), "client_id", json!("someone"))).unwrap());
    parts[1] = &tampered;
    assert!(verify(&parts.join("."), NOW).is_err());
    assert!(verify("not.a.token", NOW).is_err());
    assert!(verify("", NOW).is_err());
}

#[test]
fn a_replayed_assertion_jti_is_refused_within_120_seconds() {
    let guard = AssertionReplayGuard::new();
    guard.check_and_record("tenant-a", "jti-1", NOW).unwrap();
    assert_eq!(
        guard.check_and_record("tenant-a", "jti-1", NOW + 60),
        Err(TokenError::AssertionReplayed)
    );
    assert_eq!(TokenError::AssertionReplayed.code(), "assertion_replayed");
    guard
        .check_and_record("tenant-b", "jti-1", NOW + 60)
        .unwrap();
    guard
        .check_and_record("tenant-a", "jti-1", NOW + ASSERTION_REPLAY_WINDOW_SECS + 1)
        .unwrap();
}

fn admin_claims(path: &str, body: &[u8]) -> Value {
    json!({
        "sub": "decebal",
        "aud": "allsource-signing-admin",
        "tenant_id": "tenant-a",
        "method": "POST",
        "path": path,
        "body_sha256": sha(body),
        "jti": "admin-jti-1",
        "iat": NOW,
        "exp": NOW + 300,
    })
}

fn admin_keys() -> HashMap<String, VerifyingKey> {
    HashMap::from([("owner-1".to_string(), admin_key().verifying_key())])
}

fn admin(kid: &str, claims: &Value) -> String {
    mint(&admin_key(), &json!({"alg": "EdDSA", "kid": kid}), claims)
}

const ADMIN_PATH: &str = "/api/v1/signing/admin/keys/longhand-skills/disable";

#[test]
fn a_valid_admin_token_yields_sub_and_jti() {
    let claims = verify_admin_token(
        &admin("owner-1", &admin_claims(ADMIN_PATH, b"")),
        &admin_keys(),
        "POST",
        ADMIN_PATH,
        b"",
        NOW,
    )
    .unwrap();
    assert_eq!(claims.sub, "decebal");
    assert_eq!(claims.jti, "admin-jti-1");
    assert_eq!(claims.tenant_id, "tenant-a");
}

#[test]
fn every_admin_mismatch_is_signing_admin_required() {
    let keys = admin_keys();
    let check = |token: String, method: &str, path: &str, body: &[u8], now: i64, label: &str| {
        let err = verify_admin_token(&token, &keys, method, path, body, now).expect_err(label);
        assert_eq!(err.code(), "signing_admin_required", "{label}");
    };
    let good = admin_claims(ADMIN_PATH, b"");
    check(
        admin("owner-1", &good),
        "POST",
        "/api/v1/signing/admin/keys/other/disable",
        b"",
        NOW,
        "path",
    );
    check(
        admin("owner-1", &good),
        "POST",
        ADMIN_PATH,
        b"{}",
        NOW,
        "body",
    );
    check(
        admin("owner-1", &good),
        "GET",
        ADMIN_PATH,
        b"",
        NOW,
        "method",
    );
    check(
        admin("owner-1", &good),
        "POST",
        ADMIN_PATH,
        b"",
        NOW + 331,
        "expired",
    );
    check(admin("unknown", &good), "POST", ADMIN_PATH, b"", NOW, "kid");
    check(
        admin("owner-1", &with(good.clone(), "aud", json!("core-signing"))),
        "POST",
        ADMIN_PATH,
        b"",
        NOW,
        "aud",
    );
    check(
        admin("owner-1", &with(good.clone(), "exp", json!(NOW + 301))),
        "POST",
        ADMIN_PATH,
        b"",
        NOW,
        "lifetime",
    );
    check(
        mint(
            &gateway_key(),
            &json!({"alg": "EdDSA", "kid": "owner-1"}),
            &good,
        ),
        "POST",
        ADMIN_PATH,
        b"",
        NOW,
        "wrong signer",
    );
    check(
        mint(&admin_key(), &json!({"alg": "EdDSA"}), &good),
        "POST",
        ADMIN_PATH,
        b"",
        NOW,
        "no kid",
    );
}

#[test]
fn malformed_key_values_count_as_missing() {
    let caller_pk = STANDARD.encode(gateway_key().verifying_key().to_bytes());
    let admin_pk = STANDARD.encode(admin_key().verifying_key().to_bytes());

    assert!(parse_public_key(&caller_pk).is_some());
    assert!(parse_public_key("not base64!").is_none());
    assert!(parse_public_key(&STANDARD.encode([0u8; 31])).is_none());

    assert_eq!(
        parse_admin_keys(&format!("owner-1={admin_pk}, owner-2={caller_pk}"))
            .unwrap()
            .len(),
        2
    );
    assert!(parse_admin_keys(&format!("owner-1={admin_pk},owner-2")).is_none());
    assert!(parse_admin_keys(&format!("owner-1={admin_pk},owner-2=xyz")).is_none());
    assert!(parse_admin_keys(&format!("owner-1={admin_pk},owner-1={caller_pk}")).is_none());
    assert!(parse_admin_keys("").is_none());

    let keys = SigningTokenKeys::from_values(Some(&caller_pk), Some(&format!("k={admin_pk}")));
    assert!(keys.is_complete());
    let keys = SigningTokenKeys::from_values(Some("garbage"), Some(&format!("k={admin_pk}")));
    assert!(keys.caller.is_none());
    assert!(!keys.is_complete());
    assert!(!SigningTokenKeys::from_values(Some(&caller_pk), None).is_complete());
}

#[test]
fn the_gateway_shared_vector_verifies() {
    let vector: Value = serde_json::from_str(include_str!(
        "../../../sdks/contract/signing/caller_token_vector.json"
    ))
    .unwrap();
    let key = parse_public_key(vector["public_key_base64"].as_str().unwrap()).unwrap();
    let claims = &vector["claims"];
    let expect = CallerExpectation {
        tenant_id: claims["tenant_id"].as_str().unwrap(),
        route: claims["route"].as_str().unwrap(),
        body: vector["body"].as_str().unwrap().as_bytes(),
        request_id: claims["request_id"].as_str(),
        payload_digest: claims["payload_digest"].as_str(),
    };
    let verified = verify_caller_token(
        vector["token"].as_str().unwrap(),
        &key,
        &expect,
        claims["iat"].as_i64().unwrap() + 5,
    )
    .unwrap();
    assert_eq!(verified.client_id, "approver-client");
    assert_eq!(verified.thumbprint, "thumb-1");
}
