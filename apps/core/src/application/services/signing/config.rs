use super::error::SigningError;
use crate::infrastructure::security::signing_tokens::SigningTokenKeys;
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use std::{fmt, time::Duration};

pub const MASTER_KEY_ENV: &str = "ALLSOURCE_KMS_MASTER_KEY";
pub const SWEEP_SECS_ENV: &str = "ALLSOURCE_SIGNING_SWEEP_SECS";
pub const DEFAULT_SWEEP: Duration = Duration::from_secs(60);

/// The 32-byte key every signing seed is wrapped under. Never printed.
#[derive(Clone)]
pub struct MasterKey(pub(super) [u8; 32]);

impl MasterKey {
    /// Base64 of exactly 32 bytes; anything else is `None`, as if unset.
    pub fn parse(value: &str) -> Option<Self> {
        let bytes: [u8; 32] = STANDARD.decode(value.trim()).ok()?.try_into().ok()?;
        Some(Self(bytes))
    }
}

impl fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MasterKey(<redacted>)")
    }
}

/// What the signing service needs from its environment.
#[derive(Debug, Clone, Default)]
pub struct SigningConfig {
    pub master_key: Option<MasterKey>,
    pub tokens: SigningTokenKeys,
    pub sweep_interval: Option<Duration>,
}

impl SigningConfig {
    pub fn from_env() -> Self {
        Self {
            master_key: std::env::var(MASTER_KEY_ENV)
                .ok()
                .and_then(|v| MasterKey::parse(&v)),
            tokens: SigningTokenKeys::from_env(),
            sweep_interval: std::env::var(SWEEP_SECS_ENV)
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .filter(|secs| *secs > 0)
                .map(Duration::from_secs),
        }
    }

    /// Why the service cannot be built, checked in the ADR's order: a
    /// missing public key first, then the master key or the store.
    pub fn refusal(&self, has_store: bool) -> Option<SigningError> {
        if self.tokens.caller.is_none() {
            return Some(SigningError::Unconfigured(
                "ALLSOURCE_SIGNING_CALLER_PUBKEY missing or malformed",
            ));
        }
        if self.tokens.admins.is_none() {
            return Some(SigningError::Unconfigured(
                "ALLSOURCE_SIGNING_ADMIN_PUBKEYS missing or malformed",
            ));
        }
        if self.master_key.is_none() {
            return Some(SigningError::KmsUnavailable(format!(
                "{MASTER_KEY_ENV} missing or malformed"
            )));
        }
        if !has_store {
            return Some(SigningError::KmsUnavailable(
                "no system metadata store".to_string(),
            ));
        }
        None
    }
}

/// Where the signing service reads time; tests move it by hand.
pub trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}
