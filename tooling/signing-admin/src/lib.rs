//! Signing-admin tokens and the admin calls they authorise (ADR-026).
//!
//! A token is a compact JWS (`EdDSA`) over one concrete call: method, path
//! and the SHA-256 of the exact body sent. The gateway and Core both verify
//! it with the public key named by the header's `kid`.

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fmt, io::Write, path::Path};

pub const ADMIN_HEADER: &str = "X-Allsource-Signing-Admin";
pub const AUDIENCE: &str = "allsource-signing-admin";
pub const ADMIN_PREFIX: &str = "/api/v1/signing/admin";
/// Tokens live 120 seconds; the verifier allows at most 300.
pub const TOKEN_LIFETIME_SECS: i64 = 120;

#[derive(Debug)]
pub struct CliError(pub String);

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CliError {}

pub type Result<T> = std::result::Result<T, CliError>;

fn err(message: impl Into<String>) -> CliError {
    CliError(message.into())
}

/// The owner's admin key and the name it signs as.
pub struct AdminIdentity {
    pub key: SigningKey,
    pub kid: String,
    pub sub: String,
}

/// One admin call: what is sent, and the token that authorises it.
#[derive(Debug, Clone, PartialEq)]
pub struct AdminCall {
    pub method: &'static str,
    pub path: String,
    pub body: Vec<u8>,
}

/// Decodes a base64 32-byte seed. The error never repeats the input.
pub fn decode_seed(text: &str) -> Result<[u8; 32]> {
    STANDARD
        .decode(text.trim())
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| err("seed must be base64 of exactly 32 bytes"))
}

pub fn read_key_file(path: &Path) -> Result<SigningKey> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| err(format!("cannot read key file {}: {e}", path.display())))?;
    Ok(SigningKey::from_bytes(&decode_seed(&text)?))
}

pub fn public_key_b64(key: &SigningKey) -> String {
    STANDARD.encode(key.verifying_key().to_bytes())
}

/// Generates a key, writes its seed to `path` with mode 0600 (never over an
/// existing file) and returns the `<kid>=<base64 public key>` line the
/// gateway and Core list in `ALLSOURCE_SIGNING_ADMIN_PUBKEYS`.
pub fn keygen(path: &Path, kid: &str) -> Result<String> {
    validate_kid(kid)?;
    let mut seed = [0u8; 32];
    getrandom::getrandom(&mut seed).map_err(|e| err(format!("OS RNG failed: {e}")))?;
    let key = SigningKey::from_bytes(&seed);

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|e| err(format!("cannot create key file {}: {e}", path.display())))?;
    writeln!(file, "{}", STANDARD.encode(seed))
        .and_then(|()| file.sync_all())
        .map_err(|e| err(format!("cannot write key file {}: {e}", path.display())))?;
    Ok(format!("{kid}={}", public_key_b64(&key)))
}

fn validate_kid(kid: &str) -> Result<()> {
    let ok = !kid.is_empty()
        && kid.len() <= 64
        && kid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    ok.then_some(())
        .ok_or_else(|| err("kid must be 1 to 64 of [A-Za-z0-9._-]"))
}

/// Aliases appear in admin paths, so the CLI refuses anything that would
/// need escaping.
pub fn validate_alias(alias: &str) -> Result<()> {
    let ok = !alias.is_empty()
        && alias.len() <= 64
        && alias.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
        });
    ok.then_some(())
        .ok_or_else(|| err("alias must be 1 to 64 of [a-z0-9._-]"))
}

fn body(value: Value) -> Vec<u8> {
    serde_json::to_vec(&value).expect("json value serialises")
}

impl AdminCall {
    pub fn create_key(alias: &str, purpose: &str) -> Result<Self> {
        validate_alias(alias)?;
        Ok(Self {
            method: "POST",
            path: format!("{ADMIN_PREFIX}/keys"),
            body: body(json!({"alias": alias, "purpose": purpose})),
        })
    }

    pub fn import_key(alias: &str, purpose: &str, seed: &[u8; 32]) -> Result<Self> {
        validate_alias(alias)?;
        Ok(Self {
            method: "POST",
            path: format!("{ADMIN_PREFIX}/keys/import"),
            body: body(json!({"alias": alias, "purpose": purpose, "seed": STANDARD.encode(seed)})),
        })
    }

    pub fn set_key_enabled(alias: &str, enabled: bool) -> Result<Self> {
        validate_alias(alias)?;
        let action = if enabled { "enable" } else { "disable" };
        Ok(Self {
            method: "POST",
            path: format!("{ADMIN_PREFIX}/keys/{alias}/{action}"),
            body: Vec::new(),
        })
    }

    pub fn list_keys() -> Self {
        Self {
            method: "GET",
            path: format!("{ADMIN_PREFIX}/keys"),
            body: Vec::new(),
        }
    }

    pub fn grant(client_id: &str, thumbprint: &str, role: &str, revoke: bool) -> Self {
        let path = if revoke { "grants/revoke" } else { "grants" };
        Self {
            method: "POST",
            path: format!("{ADMIN_PREFIX}/{path}"),
            body: body(json!({"client_id": client_id, "thumbprint": thumbprint, "role": role})),
        }
    }

    pub fn list_grants() -> Self {
        Self {
            method: "GET",
            path: format!("{ADMIN_PREFIX}/grants"),
            body: Vec::new(),
        }
    }

    /// The signing-admin token for exactly this call.
    pub fn token(&self, identity: &AdminIdentity, tenant_id: &str, now: i64) -> String {
        let header = json!({"alg": "EdDSA", "typ": "JWT", "kid": identity.kid});
        let claims = json!({
            "sub": identity.sub,
            "aud": AUDIENCE,
            "tenant_id": tenant_id,
            "method": self.method,
            "path": self.path,
            "body_sha256": hex::encode(Sha256::digest(&self.body)),
            "jti": uuid::Uuid::new_v4().to_string(),
            "iat": now,
            "exp": now + TOKEN_LIFETIME_SECS,
        });
        let header = URL_SAFE_NO_PAD.encode(body(header));
        let claims = URL_SAFE_NO_PAD.encode(body(claims));
        let signature = identity.key.sign(format!("{header}.{claims}").as_bytes());
        format!(
            "{header}.{claims}.{}",
            URL_SAFE_NO_PAD.encode(signature.to_bytes())
        )
    }
}

/// The error code of a non-2xx response, or the status when the body has none.
pub fn error_code(status: u16, body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| format!("http_{status}"))
}
