use allsource_core::{
    error::AllSourceError,
    security::{
        KeyAlgorithm, KeyOrigin, KeyPurpose, KeyStatus, KmsClient, KmsConfig, LocalKms, SigningSeed,
    },
};
use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use sha2::{Digest, Sha256};

const TENANT: &str = "tenant-a";

fn kms() -> LocalKms {
    LocalKms::new(KmsConfig::default())
}

fn purpose() -> KeyPurpose {
    KeyPurpose::Custom("longhand.skills".to_string())
}

fn seed_from_hex(hex_seed: &str) -> SigningSeed {
    SigningSeed::from_bytes(&hex::decode(hex_seed).unwrap()).unwrap()
}

fn vector() -> serde_json::Value {
    serde_json::from_str(include_str!(
        "../../../sdks/contract/signing/longhand_skill_vector.json"
    ))
    .unwrap()
}

#[tokio::test]
async fn created_ed25519_key_signs_bytes_its_public_key_verifies() {
    let kms = kms();
    let key = kms
        .create_key(TENANT, "skills".into(), purpose(), KeyAlgorithm::Ed25519)
        .await
        .unwrap();

    assert_eq!(key.tenant_id, TENANT);
    assert_eq!(key.origin, KeyOrigin::Created);
    assert_eq!(key.status, KeyStatus::Active);

    let public_key = kms.public_key(TENANT, &key.key_id).await.unwrap();
    assert_eq!(key.public_key.as_deref(), Some(public_key.as_slice()));

    let payload = b"exact payload bytes";
    let signature = kms.sign(TENANT, &key.key_id, payload).await.unwrap();
    assert_eq!(signature.len(), 64);

    let verifying = VerifyingKey::from_bytes(&public_key.clone().try_into().unwrap()).unwrap();
    verifying
        .verify(payload, &Signature::from_slice(&signature).unwrap())
        .expect("pure Ed25519 over the payload bytes");
}

#[tokio::test]
async fn two_created_keys_have_different_seeds() {
    let kms = kms();
    let a = kms
        .create_key(TENANT, "a".into(), purpose(), KeyAlgorithm::Ed25519)
        .await
        .unwrap();
    let b = kms
        .create_key(TENANT, "b".into(), purpose(), KeyAlgorithm::Ed25519)
        .await
        .unwrap();
    assert_ne!(a.public_key, b.public_key);
}

#[tokio::test]
async fn imported_seed_matches_rfc_8032_vectors() {
    let cases = [
        (
            "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
            "",
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        ),
        (
            "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
            "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
            "72",
            "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00",
        ),
    ];
    let kms = kms();
    for (i, (seed, public_key, message, signature)) in cases.into_iter().enumerate() {
        let key = kms
            .import_key(TENANT, format!("rfc-{i}"), purpose(), seed_from_hex(seed))
            .await
            .unwrap();
        assert_eq!(key.origin, KeyOrigin::Imported);
        assert_eq!(
            hex::encode(kms.public_key(TENANT, &key.key_id).await.unwrap()),
            public_key
        );
        let signed = kms
            .sign(TENANT, &key.key_id, &hex::decode(message).unwrap())
            .await
            .unwrap();
        assert_eq!(hex::encode(signed), signature, "rfc vector {i}");
    }
}

#[tokio::test]
async fn imported_seed_reproduces_the_longhand_signature_byte_for_byte() {
    let vector = vector();
    let kms = kms();
    let key = kms
        .import_key(
            TENANT,
            "longhand-skills".into(),
            purpose(),
            seed_from_hex(vector["seed_hex"].as_str().unwrap()),
        )
        .await
        .unwrap();

    let payload = vector["payload"].as_str().unwrap().as_bytes();
    assert_eq!(
        hex::encode(Sha256::digest(payload)),
        vector["payload_sha256"].as_str().unwrap()
    );

    let public_key = kms.public_key(TENANT, &key.key_id).await.unwrap();
    assert_eq!(
        hex::encode(&public_key),
        vector["public_key_hex"].as_str().unwrap()
    );
    assert_eq!(
        hex::encode(&Sha256::digest(&public_key)[..8]),
        vector["longhand_key_id"].as_str().unwrap()
    );

    let signature = kms.sign(TENANT, &key.key_id, payload).await.unwrap();
    assert_eq!(
        STANDARD.encode(signature),
        vector["signature_base64"].as_str().unwrap()
    );
}

#[tokio::test]
async fn seed_must_be_32_bytes() {
    assert!(SigningSeed::from_bytes(&[7u8; 31]).is_err());
    assert!(SigningSeed::from_bytes(&[7u8; 33]).is_err());
    assert!(SigningSeed::from_bytes(&[7u8; 32]).is_ok());
}

#[tokio::test]
async fn sign_refuses_another_tenants_key() {
    let kms = kms();
    let key = kms
        .create_key(TENANT, "skills".into(), purpose(), KeyAlgorithm::Ed25519)
        .await
        .unwrap();

    assert!(matches!(
        kms.sign("tenant-b", &key.key_id, b"x").await,
        Err(AllSourceError::EntityNotFound(_))
    ));
    assert!(matches!(
        kms.public_key("tenant-b", &key.key_id).await,
        Err(AllSourceError::EntityNotFound(_))
    ));
    assert!(matches!(
        kms.get_key("tenant-b", &key.key_id).await,
        Err(AllSourceError::EntityNotFound(_))
    ));
    assert!(kms.list_keys("tenant-b").await.unwrap().is_empty());
    assert!(kms.disable_key("tenant-b", &key.key_id).await.is_err());
    assert_eq!(kms.list_keys(TENANT).await.unwrap().len(), 1);
}

#[tokio::test]
async fn sign_refuses_a_disabled_key_until_enabled() {
    let kms = kms();
    let key = kms
        .create_key(TENANT, "skills".into(), purpose(), KeyAlgorithm::Ed25519)
        .await
        .unwrap();

    kms.disable_key(TENANT, &key.key_id).await.unwrap();
    assert_eq!(
        kms.get_key(TENANT, &key.key_id).await.unwrap().status,
        KeyStatus::Disabled
    );
    assert!(matches!(
        kms.sign(TENANT, &key.key_id, b"x").await,
        Err(AllSourceError::ValidationError(_))
    ));

    kms.enable_key(TENANT, &key.key_id).await.unwrap();
    assert!(kms.sign(TENANT, &key.key_id, b"x").await.is_ok());
}

#[tokio::test]
async fn sign_refuses_a_non_ed25519_key() {
    let kms = kms();
    let key = kms
        .create_key(
            TENANT,
            "aes".into(),
            KeyPurpose::DataEncryption,
            KeyAlgorithm::Aes256Gcm,
        )
        .await
        .unwrap();
    assert!(matches!(
        kms.sign(TENANT, &key.key_id, b"x").await,
        Err(AllSourceError::ValidationError(_))
    ));
    assert!(kms.public_key(TENANT, &key.key_id).await.is_err());
}

#[tokio::test]
async fn symmetric_operations_refuse_an_ed25519_key() {
    let kms = kms();
    let key = kms
        .create_key(TENANT, "skills".into(), purpose(), KeyAlgorithm::Ed25519)
        .await
        .unwrap();
    let id = key.key_id.as_str();

    assert!(matches!(
        kms.encrypt(id, b"x").await,
        Err(AllSourceError::ValidationError(_))
    ));
    assert!(matches!(
        kms.decrypt(id, &[0u8; 40]).await,
        Err(AllSourceError::ValidationError(_))
    ));
    assert!(matches!(
        kms.rotate_key(id).await,
        Err(AllSourceError::ValidationError(_))
    ));
    assert!(matches!(
        kms.generate_data_key(id).await,
        Err(AllSourceError::ValidationError(_))
    ));

    let unchanged = kms.public_key(TENANT, id).await.unwrap();
    assert_eq!(key.public_key.as_deref(), Some(unchanged.as_slice()));
}

#[tokio::test]
async fn alias_is_unique_per_tenant_not_per_seed() {
    let kms = kms();
    let seed = "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb";
    kms.import_key(TENANT, "skills".into(), purpose(), seed_from_hex(seed))
        .await
        .unwrap();
    kms.import_key(TENANT, "seeds".into(), purpose(), seed_from_hex(seed))
        .await
        .unwrap();
    assert!(
        kms.create_key(TENANT, "skills".into(), purpose(), KeyAlgorithm::Ed25519)
            .await
            .is_err()
    );
    kms.create_key(
        "tenant-b",
        "skills".into(),
        purpose(),
        KeyAlgorithm::Ed25519,
    )
    .await
    .unwrap();
}

#[test]
fn seed_never_appears_in_debug_output() {
    let raw = [0xabu8; 32];
    let seed = SigningSeed::from_bytes(&raw).unwrap();
    let debug = format!("{seed:?}");
    assert!(!debug.contains(&hex::encode(raw)));
    assert!(!debug.contains("171"));
    assert!(!debug.to_lowercase().contains("ab, ab"));
}
