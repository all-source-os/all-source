//! Verification of the two EdDSA tokens that admit a signing call (ADR-026).
//!
//! The caller token is signed by the gateway and names the registered client
//! key behind a request-route call; the signing-admin token is signed by the
//! owner's offline key and authorises one key or grant change. Both are
//! compact JWS. Neither depends on `JWT_SECRET`, so no holder of that secret
//! can mint one. Pure verification: the store-backed admin `jti` check lives
//! with the admin routes.

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use dashmap::DashMap;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};

pub const CALLER_HEADER: &str = "x-allsource-signing-caller";
pub const ADMIN_HEADER: &str = "x-allsource-signing-admin";
pub const CALLER_AUDIENCE: &str = "core-signing";
pub const ADMIN_AUDIENCE: &str = "allsource-signing-admin";

/// Clock skew tolerated on `exp` and `iat`.
pub const SKEW_SECS: i64 = 30;
/// A client assertion's `jti` is refused again for this long.
pub const ASSERTION_REPLAY_WINDOW_SECS: i64 = 120;
const ADMIN_MAX_LIFETIME_SECS: i64 = 300;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenError {
    /// `403 caller_token_required`
    CallerTokenRequired(&'static str),
    /// `403 assertion_replayed`
    AssertionReplayed,
    /// `403 signing_admin_required`
    SigningAdminRequired(&'static str),
}

impl TokenError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::CallerTokenRequired(_) => "caller_token_required",
            Self::AssertionReplayed => "assertion_replayed",
            Self::SigningAdminRequired(_) => "signing_admin_required",
        }
    }

    pub fn reason(&self) -> &'static str {
        match self {
            Self::CallerTokenRequired(reason) | Self::SigningAdminRequired(reason) => reason,
            Self::AssertionReplayed => "client assertion already used for a signing write",
        }
    }
}

/// A base64 32-byte Ed25519 public key; anything else is `None`.
pub fn parse_public_key(value: &str) -> Option<VerifyingKey> {
    let bytes: [u8; 32] = STANDARD.decode(value.trim()).ok()?.try_into().ok()?;
    VerifyingKey::from_bytes(&bytes).ok()
}

/// `ALLSOURCE_SIGNING_ADMIN_PUBKEYS`: comma-separated `<kid>=<base64 key>`.
/// One malformed pair makes the whole value `None`, as if unset.
pub fn parse_admin_keys(value: &str) -> Option<HashMap<String, VerifyingKey>> {
    let mut keys = HashMap::new();
    for pair in value.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (kid, key) = pair.split_once('=')?;
        let kid = kid.trim();
        if kid.is_empty()
            || keys
                .insert(kid.to_string(), parse_public_key(key)?)
                .is_some()
        {
            return None;
        }
    }
    (!keys.is_empty()).then_some(keys)
}

/// The public keys Core verifies signing tokens with. A missing or malformed
/// value is `None`, and the signing routes answer `503 signing_unconfigured`.
#[derive(Debug, Clone, Default)]
pub struct SigningTokenKeys {
    pub caller: Option<VerifyingKey>,
    pub admins: Option<HashMap<String, VerifyingKey>>,
}

impl SigningTokenKeys {
    pub fn from_values(caller: Option<&str>, admins: Option<&str>) -> Self {
        Self {
            caller: caller.and_then(parse_public_key),
            admins: admins.and_then(parse_admin_keys),
        }
    }

    pub fn from_env() -> Self {
        let caller = std::env::var("ALLSOURCE_SIGNING_CALLER_PUBKEY").ok();
        let admins = std::env::var("ALLSOURCE_SIGNING_ADMIN_PUBKEYS").ok();
        Self::from_values(caller.as_deref(), admins.as_deref())
    }

    pub fn is_complete(&self) -> bool {
        self.caller.is_some() && self.admins.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CallerClaims {
    pub aud: String,
    pub tenant_id: String,
    pub route: String,
    pub client_id: String,
    pub thumbprint: String,
    pub assertion_jti: String,
    pub body_sha256: String,
    pub iat: i64,
    pub exp: i64,
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub payload_digest: Option<String>,
}

/// What the call being admitted is. `request_id` and `payload_digest` are
/// `Some` exactly on the routes that carry them, and the token must match.
#[derive(Debug, Clone, Copy)]
pub struct CallerExpectation<'a> {
    pub tenant_id: &'a str,
    /// `"<METHOD> <path template>"`, e.g. `POST /api/v1/signing/requests/{id}/approve`
    pub route: &'a str,
    pub body: &'a [u8],
    pub request_id: Option<&'a str>,
    pub payload_digest: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AdminClaims {
    pub sub: String,
    pub aud: String,
    pub tenant_id: String,
    pub method: String,
    pub path: String,
    pub body_sha256: String,
    pub jti: String,
    pub iat: i64,
    pub exp: i64,
}

#[derive(Deserialize)]
struct Header {
    alg: String,
    #[serde(default)]
    kid: Option<String>,
}

fn body_sha256(body: &[u8]) -> String {
    hex::encode(Sha256::digest(body))
}

/// Splits a compact JWS and checks its EdDSA signature with the key
/// `pick_key` chooses from the header.
fn verify_jws<C: DeserializeOwned>(
    token: &str,
    pick_key: impl FnOnce(&Header) -> Option<VerifyingKey>,
) -> Option<C> {
    let mut parts = token.trim().split('.');
    let (header_b64, claims_b64, signature_b64) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let header: Header = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(header_b64).ok()?).ok()?;
    if header.alg != "EdDSA" {
        return None;
    }
    let key = pick_key(&header)?;
    let signature: [u8; 64] = URL_SAFE_NO_PAD
        .decode(signature_b64)
        .ok()?
        .try_into()
        .ok()?;
    let signed = format!("{header_b64}.{claims_b64}");
    key.verify_strict(signed.as_bytes(), &Signature::from_bytes(&signature))
        .ok()?;
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(claims_b64).ok()?).ok()
}

fn fresh(iat: i64, exp: i64, now: i64) -> bool {
    exp + SKEW_SECS >= now && iat <= now + SKEW_SECS && iat <= exp
}

/// Verifies a gateway caller token against the call it admits. Replay of
/// `assertion_jti` is checked separately by [`AssertionReplayGuard`].
pub fn verify_caller_token(
    token: &str,
    key: &VerifyingKey,
    expect: &CallerExpectation<'_>,
    now: i64,
) -> Result<CallerClaims, TokenError> {
    use TokenError::CallerTokenRequired as Refused;
    let claims: CallerClaims = verify_jws(token, |_| Some(*key)).ok_or(Refused("bad signature"))?;
    if claims.aud != CALLER_AUDIENCE {
        return Err(Refused("wrong audience"));
    }
    if !fresh(claims.iat, claims.exp, now) {
        return Err(Refused("expired"));
    }
    if claims.tenant_id != expect.tenant_id {
        return Err(Refused("wrong tenant"));
    }
    if claims.route != expect.route {
        return Err(Refused("wrong route"));
    }
    if claims.body_sha256 != body_sha256(expect.body) {
        return Err(Refused("body digest mismatch"));
    }
    if claims.request_id.as_deref() != expect.request_id {
        return Err(Refused("wrong request"));
    }
    if claims.payload_digest.as_deref() != expect.payload_digest {
        return Err(Refused("wrong payload digest"));
    }
    if claims.client_id.is_empty()
        || claims.thumbprint.is_empty()
        || claims.assertion_jti.is_empty()
    {
        return Err(Refused("missing principal"));
    }
    Ok(claims)
}

/// Verifies a signing-admin token for one concrete call. Uniqueness of `jti`
/// against recorded admin events is the caller's check.
pub fn verify_admin_token<S: std::hash::BuildHasher>(
    token: &str,
    keys: &HashMap<String, VerifyingKey, S>,
    method: &str,
    path: &str,
    body: &[u8],
    now: i64,
) -> Result<AdminClaims, TokenError> {
    use TokenError::SigningAdminRequired as Refused;
    let claims: AdminClaims = verify_jws(token, |header| {
        header.kid.as_deref().and_then(|kid| keys.get(kid)).copied()
    })
    .ok_or(Refused("bad signature or unknown kid"))?;
    if claims.aud != ADMIN_AUDIENCE {
        return Err(Refused("wrong audience"));
    }
    if claims.exp - claims.iat > ADMIN_MAX_LIFETIME_SECS {
        return Err(Refused("lifetime over 300 seconds"));
    }
    if !fresh(claims.iat, claims.exp, now) {
        return Err(Refused("expired"));
    }
    if !claims.method.eq_ignore_ascii_case(method) {
        return Err(Refused("wrong method"));
    }
    if claims.path != path {
        return Err(Refused("wrong path"));
    }
    if claims.body_sha256 != body_sha256(body) {
        return Err(Refused("body digest mismatch"));
    }
    if claims.sub.is_empty() || claims.jti.is_empty() || claims.tenant_id.is_empty() {
        return Err(Refused("missing sub, jti or tenant"));
    }
    Ok(claims)
}

/// The `assertion_jti`s of the last [`ASSERTION_REPLAY_WINDOW_SECS`] per
/// tenant. Held on the leader only; a follower refuses signing writes anyway.
#[derive(Debug, Default)]
pub struct AssertionReplayGuard {
    seen: DashMap<String, VecDeque<(i64, String)>>,
}

impl AssertionReplayGuard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records `jti` for `tenant_id`, or refuses it if seen in the window.
    pub fn check_and_record(&self, tenant_id: &str, jti: &str, now: i64) -> Result<(), TokenError> {
        let mut seen = self.seen.entry(tenant_id.to_string()).or_default();
        while seen
            .front()
            .is_some_and(|(at, _)| *at + ASSERTION_REPLAY_WINDOW_SECS < now)
        {
            seen.pop_front();
        }
        if seen.iter().any(|(_, seen_jti)| seen_jti == jti) {
            return Err(TokenError::AssertionReplayed);
        }
        seen.push_back((now, jti.to_string()));
        Ok(())
    }
}
