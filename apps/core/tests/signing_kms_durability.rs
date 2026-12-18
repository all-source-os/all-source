//! Signing keys survive a restart wrapped under the master key, and the
//! service is built only when everything it needs is configured.

use allsource_core::{
    application::services::signing::{
        AdminActor, Clock, MasterKey, SigningAvailability, SigningConfig, SigningError,
        SigningService, unwrap_seed, wrap_seed,
    },
    domain::value_objects::system_stream::{SystemDomain, kms_events, system_entity_id_value},
    infrastructure::{
        persistence::SystemMetadataStore, security::signing_tokens::SigningTokenKeys,
    },
    security::SigningSeed,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, TimeZone, Utc};
use ed25519_dalek::{Signature, SigningKey, Verifier, VerifyingKey};
use serde_json::json;
use std::{path::Path, sync::Arc};
use tempfile::TempDir;

const TENANT: &str = "tenant-a";

struct FixedClock(DateTime<Utc>);

impl Clock for FixedClock {
    fn now(&self) -> DateTime<Utc> {
        self.0
    }
}

fn clock() -> Arc<dyn Clock> {
    Arc::new(FixedClock(
        Utc.with_ymd_and_hms(2026, 12, 16, 12, 0, 0).unwrap(),
    ))
}

fn b64_public(seed: u8) -> String {
    STANDARD.encode(
        SigningKey::from_bytes(&[seed; 32])
            .verifying_key()
            .to_bytes(),
    )
}

fn master_b64(byte: u8) -> String {
    STANDARD.encode([byte; 32])
}

fn config(master: Option<&str>, caller: Option<&str>, admins: Option<&str>) -> SigningConfig {
    SigningConfig {
        master_key: master.and_then(MasterKey::parse),
        tokens: SigningTokenKeys::from_values(caller, admins),
        sweep_interval: None,
    }
}

fn full_config(master: u8) -> SigningConfig {
    config(
        Some(&master_b64(master)),
        Some(&b64_public(1)),
        Some(&format!("owner-1={}", b64_public(2))),
    )
}

fn service(dir: &Path, master: u8) -> Arc<SigningService> {
    let store = Arc::new(SystemMetadataStore::new(dir).unwrap());
    match SigningAvailability::build(Some(store), full_config(master), clock()) {
        SigningAvailability::Ready(service) => service,
        SigningAvailability::Unavailable(e) => panic!("unavailable: {e}"),
    }
}

fn actor(jti: &str) -> AdminActor {
    AdminActor {
        sub: "decebal".into(),
        jti: jti.into(),
    }
}

fn vector() -> serde_json::Value {
    serde_json::from_str(include_str!(
        "../../../sdks/contract/signing/longhand_skill_vector.json"
    ))
    .unwrap()
}

fn vector_seed_b64() -> String {
    STANDARD.encode(hex::decode(vector()["seed_hex"].as_str().unwrap()).unwrap())
}

fn verify(public_key_b64: &str, payload: &[u8], signature: &[u8]) {
    let key: [u8; 32] = STANDARD.decode(public_key_b64).unwrap().try_into().unwrap();
    VerifyingKey::from_bytes(&key)
        .unwrap()
        .verify(payload, &Signature::from_slice(signature).unwrap())
        .unwrap();
}

#[test]
fn a_wrapped_seed_opens_only_under_its_tenant_and_key_id() {
    let master = MasterKey::parse(&master_b64(7)).unwrap();
    let seed = SigningSeed::from_bytes(&[3u8; 32]).unwrap();
    let (wrapped, nonce) = wrap_seed(&master, TENANT, "key-1", &seed).unwrap();
    assert_ne!(wrapped.as_slice(), seed.as_bytes(), "sealed, not stored");

    let opened = unwrap_seed(&master, TENANT, "key-1", &wrapped, &nonce).unwrap();
    assert_eq!(opened.as_bytes(), seed.as_bytes());

    assert!(unwrap_seed(&master, "tenant-b", "key-1", &wrapped, &nonce).is_err());
    assert!(unwrap_seed(&master, TENANT, "key-2", &wrapped, &nonce).is_err());
    let other = MasterKey::parse(&master_b64(8)).unwrap();
    assert!(unwrap_seed(&other, TENANT, "key-1", &wrapped, &nonce).is_err());
    assert_eq!(format!("{master:?}"), "MasterKey(<redacted>)");
}

#[tokio::test]
async fn created_and_imported_keys_sign_after_a_restart() {
    let dir = TempDir::new().unwrap();
    let payload = vector()["payload"].as_str().unwrap().as_bytes().to_vec();
    {
        let signing = service(dir.path(), 7);
        let created = signing
            .create_key(
                TENANT,
                "longhand-fresh",
                "longhand.skill.publish",
                &actor("j1"),
            )
            .await
            .unwrap();
        assert_eq!(
            created.created_at,
            clock().now(),
            "time comes from the clock"
        );
        signing
            .import_key(
                TENANT,
                "longhand-skills",
                "longhand.skill.publish",
                &vector_seed_b64(),
                &actor("j2"),
            )
            .await
            .unwrap();
        signing
            .sign_with(TENANT, &created.key_id, b"before restart")
            .await
            .unwrap();
    }

    let signing = service(dir.path(), 7);
    let keys = signing.list_keys(TENANT);
    assert_eq!(keys.len(), 2);

    let created = signing.get_key(TENANT, "longhand-fresh").unwrap();
    let signature = signing
        .sign_with(TENANT, &created.key_id, &payload)
        .await
        .unwrap();
    verify(&created.public_key, &payload, &signature);

    let imported = signing.get_key(TENANT, "longhand-skills").unwrap();
    assert_eq!(
        hex::encode(STANDARD.decode(&imported.public_key).unwrap()),
        vector()["public_key_hex"].as_str().unwrap()
    );
    let signature = signing
        .sign_with(TENANT, &imported.key_id, &payload)
        .await
        .unwrap();
    assert_eq!(
        STANDARD.encode(signature),
        vector()["signature_base64"].as_str().unwrap()
    );
}

#[tokio::test]
async fn no_event_carries_the_seed_in_clear() {
    let dir = TempDir::new().unwrap();
    service(dir.path(), 7)
        .import_key(TENANT, "skills", "p", &vector_seed_b64(), &actor("j1"))
        .await
        .unwrap();
    let store = SystemMetadataStore::new(dir.path()).unwrap();
    let events = store.read_stream(SystemDomain::Kms);
    assert_eq!(events.len(), 1);
    let text = events[0].payload().to_string();
    assert!(!text.contains(&vector_seed_b64()));
    assert!(!text.contains(vector()["seed_hex"].as_str().unwrap()));
    assert_eq!(events[0].payload()["origin"], "imported");
}

#[tokio::test]
async fn a_restart_under_another_master_key_cannot_sign() {
    let dir = TempDir::new().unwrap();
    let key_id = service(dir.path(), 7)
        .create_key(TENANT, "skills", "p", &actor("j1"))
        .await
        .unwrap()
        .key_id;
    let err = service(dir.path(), 9)
        .sign_with(TENANT, &key_id, b"x")
        .await
        .unwrap_err();
    assert_eq!(err.code(), "kms_unavailable");
}

#[tokio::test]
async fn a_seed_that_does_not_derive_its_recorded_public_key_is_refused() {
    let dir = TempDir::new().unwrap();
    {
        let store = SystemMetadataStore::new(dir.path()).unwrap();
        let master = MasterKey::parse(&master_b64(7)).unwrap();
        let seed = SigningSeed::from_bytes(&[3u8; 32]).unwrap();
        let (wrapped, nonce) = wrap_seed(&master, TENANT, "key-x", &seed).unwrap();
        store
            .append_system_event(
                kms_events::KEY_IMPORTED,
                system_entity_id_value(SystemDomain::Kms, "key-x"),
                json!({
                    "key_id": "key-x",
                    "tenant_id": TENANT,
                    "alias": "tampered",
                    "algorithm": "Ed25519",
                    "purpose": "p",
                    "origin": "imported",
                    "public_key": b64_public(4),
                    "wrapped_seed": STANDARD.encode(wrapped),
                    "nonce": STANDARD.encode(nonce),
                    "created_by": "decebal",
                    "admin_jti": "j1",
                    "created_at": "2026-12-16T12:00:00Z",
                }),
                None,
            )
            .unwrap();
    }
    let signing = service(dir.path(), 7);
    for _ in 0..2 {
        let err = signing.sign_with(TENANT, "key-x", b"x").await.unwrap_err();
        assert!(matches!(err, SigningError::KmsUnavailable(_)), "{err:?}");
    }
}

#[tokio::test]
async fn disabled_state_and_used_admin_tokens_survive_a_restart() {
    let dir = TempDir::new().unwrap();
    {
        let signing = service(dir.path(), 7);
        signing
            .create_key(TENANT, "skills", "p", &actor("j1"))
            .await
            .unwrap();
        let view = signing
            .set_key_enabled(TENANT, "skills", false, &actor("j2"))
            .await
            .unwrap();
        assert_eq!(view.status, "disabled");
    }
    let signing = service(dir.path(), 7);
    let key = signing.get_key(TENANT, "skills").unwrap();
    assert_eq!(key.status, "disabled");
    assert_eq!(
        signing
            .sign_with(TENANT, &key.key_id, b"x")
            .await
            .unwrap_err(),
        SigningError::KeyDisabled
    );
    let replay = signing
        .set_key_enabled(TENANT, "skills", true, &actor("j2"))
        .await
        .unwrap_err();
    assert_eq!(replay.code(), "signing_admin_required");

    signing
        .set_key_enabled(TENANT, "skills", true, &actor("j3"))
        .await
        .unwrap();
    signing.sign_with(TENANT, &key.key_id, b"x").await.unwrap();
}

#[tokio::test]
async fn keys_are_scoped_to_their_tenant() {
    let dir = TempDir::new().unwrap();
    let signing = service(dir.path(), 7);
    let key = signing
        .create_key(TENANT, "skills", "p", &actor("j1"))
        .await
        .unwrap();
    assert_eq!(
        signing
            .sign_with("tenant-b", &key.key_id, b"x")
            .await
            .unwrap_err(),
        SigningError::KeyNotFound
    );
    assert!(signing.list_keys("tenant-b").is_empty());
    assert_eq!(
        signing.get_key("tenant-b", "skills").unwrap_err(),
        SigningError::KeyNotFound
    );
    signing
        .create_key("tenant-b", "skills", "p", &actor("j1"))
        .await
        .expect("alias and jti are per tenant");
    assert_eq!(
        signing
            .create_key(TENANT, "skills", "p", &actor("j9"))
            .await
            .unwrap_err(),
        SigningError::AliasTaken
    );
}

#[test]
fn configuration_gates_the_service_in_order() {
    let dir = TempDir::new().unwrap();
    let store = || Some(Arc::new(SystemMetadataStore::new(dir.path()).unwrap()));
    let code = |store, config| match SigningAvailability::build(store, config, clock()) {
        SigningAvailability::Ready(_) => "ready",
        SigningAvailability::Unavailable(e) => e.code(),
    };
    let (master, caller) = (master_b64(7), b64_public(1));
    let admins = format!("owner-1={}", b64_public(2));
    let admins = Some(admins.as_str());

    assert_eq!(code(store(), full_config(7)), "ready");
    assert_eq!(
        code(store(), config(Some(&master), None, admins)),
        "signing_unconfigured"
    );
    assert_eq!(
        code(store(), config(Some(&master), Some(&caller), None)),
        "signing_unconfigured"
    );
    assert_eq!(
        code(None, config(None, None, None)),
        "signing_unconfigured",
        "a missing public key is checked first"
    );
    assert_eq!(
        code(store(), config(None, Some(&caller), admins)),
        "kms_unavailable"
    );
    assert_eq!(
        code(store(), config(Some("short"), Some(&caller), admins)),
        "kms_unavailable",
        "a malformed master key counts as missing"
    );
    assert_eq!(code(None, full_config(7)), "kms_unavailable");

    let unavailable = SigningAvailability::build(None, full_config(7), clock());
    assert_eq!(unavailable.service().err().unwrap().status(), 503);
}
