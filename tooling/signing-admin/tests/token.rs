use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use ed25519_dalek::{Signature, SigningKey, VerifyingKey};
use serde_json::Value;
use sha2::{Digest, Sha256};
use signing_admin::{AdminCall, AdminIdentity};

const NOW: i64 = 1_800_000_000;

fn identity() -> AdminIdentity {
    AdminIdentity {
        key: SigningKey::from_bytes(&[9u8; 32]),
        kid: "owner-1".into(),
        sub: "decebal".into(),
    }
}

fn decode(part: &str) -> Value {
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(part).unwrap()).unwrap()
}

fn verify(token: &str, public_key: &VerifyingKey) -> (Value, Value) {
    let parts: Vec<&str> = token.split('.').collect();
    assert_eq!(parts.len(), 3);
    let signature: [u8; 64] = URL_SAFE_NO_PAD
        .decode(parts[2])
        .unwrap()
        .try_into()
        .unwrap();
    public_key
        .verify_strict(
            format!("{}.{}", parts[0], parts[1]).as_bytes(),
            &Signature::from_bytes(&signature),
        )
        .expect("token verifies with the admin public key");
    (decode(parts[0]), decode(parts[1]))
}

#[test]
fn token_carries_the_full_claim_set_for_one_concrete_call() {
    let call = AdminCall::set_key_enabled("longhand-skills", false).unwrap();
    let token = call.token(&identity(), "tenant-a", NOW);
    let (header, claims) = verify(&token, &identity().key.verifying_key());

    assert_eq!(header["alg"], "EdDSA");
    assert_eq!(header["kid"], "owner-1");
    assert_eq!(claims["sub"], "decebal");
    assert_eq!(claims["aud"], "allsource-signing-admin");
    assert_eq!(claims["tenant_id"], "tenant-a");
    assert_eq!(claims["method"], "POST");
    assert_eq!(
        claims["path"],
        "/api/v1/signing/admin/keys/longhand-skills/disable"
    );
    assert_eq!(claims["body_sha256"], hex::encode(Sha256::digest(b"")));
    assert_eq!(claims["iat"], NOW);
    let exp = claims["exp"].as_i64().unwrap();
    assert!(exp > NOW && exp <= NOW + 300);
    assert!(!claims["jti"].as_str().unwrap().is_empty());
}

#[test]
fn body_digest_covers_the_exact_bytes_sent() {
    let call = AdminCall::grant("approver-client", "thumb", "approve", false);
    let (_, claims) = verify(
        &call.token(&identity(), "tenant-a", NOW),
        &identity().key.verifying_key(),
    );
    assert_eq!(claims["path"], "/api/v1/signing/admin/grants");
    assert_eq!(
        claims["body_sha256"],
        hex::encode(Sha256::digest(&call.body))
    );
    let body: Value = serde_json::from_slice(&call.body).unwrap();
    assert_eq!(body["role"], "approve");
}

#[test]
fn every_token_has_a_fresh_jti() {
    let call = AdminCall::list_grants();
    let a = verify(
        &call.token(&identity(), "t", NOW),
        &identity().key.verifying_key(),
    )
    .1;
    let b = verify(
        &call.token(&identity(), "t", NOW),
        &identity().key.verifying_key(),
    )
    .1;
    assert_ne!(a["jti"], b["jti"]);
    assert_eq!(a["method"], "GET");
}

#[test]
fn import_body_carries_the_seed_as_standard_base64() {
    let seed = [5u8; 32];
    let call = AdminCall::import_key("longhand-seeds", "longhand.seed.sign", &seed).unwrap();
    let body: Value = serde_json::from_slice(&call.body).unwrap();
    assert_eq!(body["seed"], STANDARD.encode(seed));
    assert_eq!(call.path, "/api/v1/signing/admin/keys/import");
}

#[test]
fn aliases_that_would_need_escaping_are_refused() {
    for alias in ["", "Upper", "a/b", "a b", "a?b", &"x".repeat(65)] {
        assert!(AdminCall::set_key_enabled(alias, true).is_err(), "{alias}");
    }
}
