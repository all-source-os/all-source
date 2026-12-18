//! Signing keys: durable as `_system.kms.*` events, seeds wrapped under the
//! master key with AES-256-GCM, unwrapped into the KMS on first use.

use super::{
    SigningService,
    config::MasterKey,
    error::{SigningError, SigningResult},
};
use crate::{
    domain::{
        entities::Event,
        value_objects::system_stream::{SystemDomain, kms_events, system_entity_id_value},
    },
    security::{
        KeyAlgorithm, KeyMetadata, KeyOrigin, KeyPurpose, KeyStatus, KmsClient, SigningSeed,
    },
};
use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, OsRng, Payload, rand_core::RngCore},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};

/// The signing-admin call that makes a key or grant change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminActor {
    pub sub: String,
    pub jti: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Unwrapped {
    No,
    Yes,
    /// The unwrapped seed's public key differs from the recorded one.
    Refused,
}

#[derive(Debug, Clone)]
pub(super) struct KeyRecord {
    pub tenant_id: String,
    pub key_id: String,
    pub alias: String,
    pub purpose: String,
    pub origin: KeyOrigin,
    pub public_key: [u8; 32],
    pub wrapped_seed: Vec<u8>,
    pub nonce: [u8; 12],
    pub created_by: String,
    pub created_at: DateTime<Utc>,
    pub status: KeyStatus,
    pub unwrapped: Unwrapped,
}

/// A key as the routes return it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SigningKeyView {
    pub key_id: String,
    pub alias: String,
    pub algorithm: &'static str,
    pub status: &'static str,
    pub origin: KeyOrigin,
    pub public_key: String,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
}

impl KeyRecord {
    pub(super) fn view(&self) -> SigningKeyView {
        SigningKeyView {
            key_id: self.key_id.clone(),
            alias: self.alias.clone(),
            algorithm: "Ed25519",
            status: if self.status == KeyStatus::Active {
                "active"
            } else {
                "disabled"
            },
            origin: self.origin,
            public_key: STANDARD.encode(self.public_key),
            created_by: self.created_by.clone(),
            created_at: self.created_at,
        }
    }

    fn from_event(payload: &Value) -> Option<Self> {
        let text = |field: &str| payload.get(field)?.as_str().map(str::to_string);
        let bytes = |field: &str| STANDARD.decode(text(field)?).ok();
        Some(Self {
            tenant_id: text("tenant_id")?,
            key_id: text("key_id")?,
            alias: text("alias")?,
            purpose: text("purpose")?,
            origin: serde_json::from_value(payload.get("origin")?.clone()).ok()?,
            public_key: bytes("public_key")?.try_into().ok()?,
            wrapped_seed: bytes("wrapped_seed")?,
            nonce: bytes("nonce")?.try_into().ok()?,
            created_by: text("created_by")?,
            created_at: text("created_at")?.parse().ok()?,
            status: KeyStatus::Active,
            unwrapped: Unwrapped::No,
        })
    }
}

fn aad(tenant_id: &str, key_id: &str) -> Vec<u8> {
    format!("{tenant_id}\n{key_id}").into_bytes()
}

/// Seals `seed` under the master key, bound to its tenant and key id.
pub fn wrap_seed(
    master: &MasterKey,
    tenant_id: &str,
    key_id: &str,
    seed: &SigningSeed,
) -> SigningResult<(Vec<u8>, [u8; 12])> {
    let cipher = Aes256Gcm::new_from_slice(&master.0)
        .map_err(|e| SigningError::KmsUnavailable(format!("master key: {e}")))?;
    let mut nonce = [0u8; 12];
    OsRng.fill_bytes(&mut nonce);
    let sealed = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: seed.as_bytes(),
                aad: &aad(tenant_id, key_id),
            },
        )
        .map_err(|_| SigningError::KmsUnavailable("seed wrap failed".into()))?;
    Ok((sealed, nonce))
}

/// Opens a wrapped seed; fails for another tenant or key id.
pub fn unwrap_seed(
    master: &MasterKey,
    tenant_id: &str,
    key_id: &str,
    wrapped: &[u8],
    nonce: &[u8; 12],
) -> SigningResult<SigningSeed> {
    let cipher = Aes256Gcm::new_from_slice(&master.0)
        .map_err(|e| SigningError::KmsUnavailable(format!("master key: {e}")))?;
    let seed = cipher
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: wrapped,
                aad: &aad(tenant_id, key_id),
            },
        )
        .map_err(|_| SigningError::KmsUnavailable(format!("key {key_id} does not unwrap")))?;
    SigningSeed::from_bytes(&seed).map_err(|e| SigningError::KmsUnavailable(e.to_string()))
}

pub(super) fn validate_alias(alias: &str) -> SigningResult<()> {
    let ok = !alias.is_empty()
        && alias.len() <= 64
        && alias.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
        });
    ok.then_some(())
        .ok_or_else(|| SigningError::InvalidLabel("alias must be 1 to 64 of [a-z0-9._-]".into()))
}

pub(super) fn validate_label(field: &str, value: &str) -> SigningResult<()> {
    let ok =
        !value.is_empty() && value.len() <= 128 && value.bytes().all(|b| (0x20..0x7f).contains(&b));
    ok.then_some(()).ok_or_else(|| {
        SigningError::InvalidLabel(format!("{field} must be 1 to 128 printable ASCII"))
    })
}

impl SigningService {
    /// Folds `_system.kms.*` into the key records. Seeds stay wrapped.
    pub(super) fn fold_keys(&self, events: &[Event]) {
        for event in events {
            let payload = event.payload();
            match event.event_type_str() {
                kms_events::KEY_CREATED | kms_events::KEY_IMPORTED => {
                    if let Some(record) = KeyRecord::from_event(payload) {
                        self.record_admin_jti(&record.tenant_id, payload);
                        self.count_event(&record.tenant_id);
                        self.keys.insert(record.key_id.clone(), record);
                    } else {
                        tracing::error!(
                            entity = event.entity_id_str(),
                            "unreadable signing key event skipped"
                        );
                    }
                }
                kms_events::KEY_DISABLED | kms_events::KEY_ENABLED => {
                    let Some(key_id) = payload.get("key_id").and_then(Value::as_str) else {
                        continue;
                    };
                    if let Some(mut record) = self.keys.get_mut(key_id) {
                        record.status = if event.event_type_str() == kms_events::KEY_DISABLED {
                            KeyStatus::Disabled
                        } else {
                            KeyStatus::Active
                        };
                        let tenant = record.tenant_id.clone();
                        drop(record);
                        self.record_admin_jti(&tenant, payload);
                        self.count_event(&tenant);
                    }
                }
                _ => {}
            }
        }
    }

    pub(super) fn key_by_alias(&self, tenant_id: &str, alias: &str) -> Option<KeyRecord> {
        self.keys
            .iter()
            .find(|r| r.tenant_id == tenant_id && r.alias == alias)
            .map(|r| r.value().clone())
    }

    pub fn get_key(&self, tenant_id: &str, alias: &str) -> SigningResult<SigningKeyView> {
        self.key_by_alias(tenant_id, alias)
            .map(|r| r.view())
            .ok_or(SigningError::KeyNotFound)
    }

    pub fn list_keys(&self, tenant_id: &str) -> Vec<SigningKeyView> {
        let mut keys: Vec<SigningKeyView> = self
            .keys
            .iter()
            .filter(|r| r.tenant_id == tenant_id)
            .map(|r| r.view())
            .collect();
        keys.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.alias.cmp(&b.alias)));
        keys
    }

    /// Creates a key from the OS RNG.
    pub async fn create_key(
        &self,
        tenant_id: &str,
        alias: &str,
        purpose: &str,
        actor: &AdminActor,
    ) -> SigningResult<SigningKeyView> {
        let mut seed = [0u8; 32];
        OsRng.fill_bytes(&mut seed);
        let seed = SigningSeed::from_bytes(&seed).expect("32 bytes");
        self.add_key(tenant_id, alias, purpose, seed, KeyOrigin::Created, actor)
            .await
    }

    /// Imports a supplied seed, so signatures match the consumer's own.
    pub async fn import_key(
        &self,
        tenant_id: &str,
        alias: &str,
        purpose: &str,
        seed_b64: &str,
        actor: &AdminActor,
    ) -> SigningResult<SigningKeyView> {
        let seed = STANDARD
            .decode(seed_b64.trim())
            .ok()
            .and_then(|bytes| SigningSeed::from_bytes(&bytes).ok())
            .ok_or_else(|| SigningError::InvalidSeed("seed must be base64 of 32 bytes".into()))?;
        self.add_key(tenant_id, alias, purpose, seed, KeyOrigin::Imported, actor)
            .await
    }

    async fn add_key(
        &self,
        tenant_id: &str,
        alias: &str,
        purpose: &str,
        seed: SigningSeed,
        origin: KeyOrigin,
        actor: &AdminActor,
    ) -> SigningResult<SigningKeyView> {
        validate_alias(alias)?;
        validate_label("purpose", purpose)?;
        let _tenant = self.lock_tenant(tenant_id).await;
        self.refuse_used_admin_jti(tenant_id, &actor.jti)?;
        let outcome = self.add_key_locked(tenant_id, alias, purpose, &seed, origin, actor);
        self.settle_admin_jti(tenant_id, actor, outcome)
    }

    fn add_key_locked(
        &self,
        tenant_id: &str,
        alias: &str,
        purpose: &str,
        seed: &SigningSeed,
        origin: KeyOrigin,
        actor: &AdminActor,
    ) -> SigningResult<SigningKeyView> {
        if self.key_by_alias(tenant_id, alias).is_some() {
            return Err(SigningError::AliasTaken);
        }

        let key_id = uuid::Uuid::new_v4().to_string();
        let (wrapped_seed, nonce) = wrap_seed(&self.master, tenant_id, &key_id, seed)?;
        let public_key = ed25519_dalek::SigningKey::from_bytes(seed.as_bytes())
            .verifying_key()
            .to_bytes();
        let record = KeyRecord {
            tenant_id: tenant_id.to_string(),
            key_id: key_id.clone(),
            alias: alias.to_string(),
            purpose: purpose.to_string(),
            origin,
            public_key,
            wrapped_seed,
            nonce,
            created_by: actor.sub.clone(),
            created_at: self.clock.now(),
            status: KeyStatus::Active,
            unwrapped: Unwrapped::No,
        };
        let event_type = match origin {
            KeyOrigin::Created => kms_events::KEY_CREATED,
            KeyOrigin::Imported => kms_events::KEY_IMPORTED,
        };
        self.store.append_system_event(
            event_type,
            system_entity_id_value(SystemDomain::Kms, &key_id),
            json!({
                "key_id": key_id,
                "tenant_id": tenant_id,
                "alias": alias,
                "algorithm": "Ed25519",
                "purpose": purpose,
                "origin": origin,
                "public_key": STANDARD.encode(record.public_key),
                "wrapped_seed": STANDARD.encode(&record.wrapped_seed),
                "nonce": STANDARD.encode(record.nonce),
                "created_by": actor.sub,
                "admin_jti": actor.jti,
                "created_at": record.created_at.to_rfc3339(),
            }),
            None,
        )?;
        self.mark_admin_jti(tenant_id, &actor.jti);
        self.count_event(tenant_id);
        let view = record.view();
        self.keys.insert(key_id, record);
        Ok(view)
    }

    /// Disables or enables a key by alias.
    pub async fn set_key_enabled(
        &self,
        tenant_id: &str,
        alias: &str,
        enabled: bool,
        actor: &AdminActor,
    ) -> SigningResult<SigningKeyView> {
        let _tenant = self.lock_tenant(tenant_id).await;
        self.refuse_used_admin_jti(tenant_id, &actor.jti)?;
        let outcome = self.set_key_enabled_locked(tenant_id, alias, enabled, actor);
        let (view, key_id, loaded) = self.settle_admin_jti(tenant_id, actor, outcome)?;
        if loaded {
            let result = if enabled {
                self.kms.enable_key(tenant_id, &key_id).await
            } else {
                self.kms.disable_key(tenant_id, &key_id).await
            };
            result.map_err(SigningError::from)?;
        }
        Ok(view)
    }

    /// Records the status change; returns the view, the key id and whether
    /// the seed is loaded in the KMS.
    fn set_key_enabled_locked(
        &self,
        tenant_id: &str,
        alias: &str,
        enabled: bool,
        actor: &AdminActor,
    ) -> SigningResult<(SigningKeyView, String, bool)> {
        let record = self
            .key_by_alias(tenant_id, alias)
            .ok_or(SigningError::KeyNotFound)?;
        let (event_type, status) = if enabled {
            (kms_events::KEY_ENABLED, KeyStatus::Active)
        } else {
            (kms_events::KEY_DISABLED, KeyStatus::Disabled)
        };
        self.store.append_system_event(
            event_type,
            system_entity_id_value(SystemDomain::Kms, &record.key_id),
            json!({
                "key_id": record.key_id,
                "by": actor.sub,
                "admin_jti": actor.jti,
                "at": self.clock.now().to_rfc3339(),
            }),
            None,
        )?;
        self.mark_admin_jti(tenant_id, &actor.jti);
        self.count_event(tenant_id);
        let mut stored = self
            .keys
            .get_mut(&record.key_id)
            .ok_or(SigningError::KeyNotFound)?;
        stored.status = status;
        let (view, loaded) = (stored.view(), stored.unwrapped == Unwrapped::Yes);
        drop(stored);
        Ok((view, record.key_id, loaded))
    }

    /// Signs with the tenant's key `key_id`, unwrapping its seed on first
    /// use. Refused for a disabled key and for a key whose seed does not
    /// derive the recorded public key.
    pub async fn sign_with(
        &self,
        tenant_id: &str,
        key_id: &str,
        payload: &[u8],
    ) -> SigningResult<Vec<u8>> {
        let record = self
            .keys
            .get(key_id)
            .filter(|r| r.tenant_id == tenant_id)
            .map(|r| r.value().clone())
            .ok_or(SigningError::KeyNotFound)?;
        if record.status != KeyStatus::Active {
            return Err(SigningError::KeyDisabled);
        }
        match record.unwrapped {
            Unwrapped::Refused => {
                return Err(SigningError::KmsUnavailable(format!(
                    "key {key_id} refused: seed does not match its public key"
                )));
            }
            Unwrapped::No => self.unwrap_into_kms(&record)?,
            Unwrapped::Yes => {}
        }
        self.kms
            .sign(tenant_id, key_id, payload)
            .await
            .map_err(SigningError::from)
    }

    fn unwrap_into_kms(&self, record: &KeyRecord) -> SigningResult<()> {
        let mut stored = self
            .keys
            .get_mut(&record.key_id)
            .ok_or(SigningError::KeyNotFound)?;
        if stored.unwrapped == Unwrapped::Yes {
            return Ok(());
        }
        let seed = unwrap_seed(
            &self.master,
            &record.tenant_id,
            &record.key_id,
            &record.wrapped_seed,
            &record.nonce,
        )?;
        let derived = ed25519_dalek::SigningKey::from_bytes(seed.as_bytes())
            .verifying_key()
            .to_bytes();
        if derived != record.public_key {
            stored.unwrapped = Unwrapped::Refused;
            tracing::error!(
                key_id = record.key_id,
                tenant_id = record.tenant_id,
                "signing key refused: unwrapped seed does not derive the recorded public key"
            );
            return Err(SigningError::KmsUnavailable(format!(
                "key {} refused: seed does not match its public key",
                record.key_id
            )));
        }
        self.kms
            .restore_ed25519(
                KeyMetadata {
                    key_id: record.key_id.clone(),
                    tenant_id: record.tenant_id.clone(),
                    alias: record.alias.clone(),
                    purpose: KeyPurpose::Custom(record.purpose.clone()),
                    algorithm: KeyAlgorithm::Ed25519,
                    origin: record.origin,
                    public_key: None,
                    created_at: record.created_at,
                    last_rotated: None,
                    status: KeyStatus::Active,
                    version: 1,
                },
                &seed,
            )
            .map_err(SigningError::from)?;
        stored.unwrapped = Unwrapped::Yes;
        Ok(())
    }
}
