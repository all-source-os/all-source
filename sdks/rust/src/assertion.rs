//! ES256 client assertions for a gateway that holds this client's registered
//! public key (`clientkey.registered`). Enabled by the `es256-assertion` feature.

use std::{
    fmt,
    sync::{Mutex, PoisonError},
    time::{SystemTime, UNIX_EPOCH},
};

use jsonwebtoken::{
    encode,
    jwk::{AlgorithmParameters, Jwk, ThumbprintHash},
    Algorithm, EncodingKey, Header,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{client::Minted, projection_api::urlencode, CredentialProvider, Error, QueryClient};

/// Lifetime of each assertion. The gateway refuses anything longer than 60s.
pub const ASSERTION_LIFETIME_SECS: u64 = 60;
/// The header that carries a self-revocation proof.
pub const KEY_PROOF_HEADER: &str = "AllSource-Key-Proof";
/// A cached assertion is replaced this long before it expires.
pub const ASSERTION_REFRESH_SECS: u64 = 15;

#[derive(Serialize)]
struct Claims<'a> {
    iss: &'a str,
    sub: &'a str,
    aud: &'a str,
    iat: u64,
    exp: u64,
    jti: String,
}

#[derive(Serialize)]
struct RotationClaims<'a> {
    iss: &'a str,
    sub: &'a str,
    aud: String,
    parent_kid: &'a str,
    successor_kid: &'a str,
    scopes: &'a [String],
    revoke_self: bool,
    jti: &'a str,
    iat: u64,
    exp: u64,
}

#[derive(Serialize)]
struct RevokeClaims<'a> {
    iss: &'a str,
    sub: &'a str,
    aud: String,
    kid: &'a str,
    jti: &'a str,
    iat: u64,
    exp: u64,
}

fn es256_header(kid: &str) -> Header {
    let mut header = Header::new(Algorithm::ES256);
    header.kid = Some(kid.to_owned());
    header.typ = Some("JWT".into());
    header
}

fn sign<C: Serialize>(kid: &str, claims: &C, key: &EncodingKey) -> Result<String, Error> {
    encode(&es256_header(kid), claims, key)
        .map_err(|e| Error::Config(format!("client key proof signing failed: {e}")))
}

/// The key a client rotates to: a P-256 private key whose public half the
/// rotation request registers. Its kid is the RFC 7638 thumbprint, computed
/// here, because the gateway refuses any other.
pub struct SuccessorKey {
    key: EncodingKey,
    kid: String,
    x: String,
    y: String,
}

impl fmt::Debug for SuccessorKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SuccessorKey")
            .field("kid", &self.kid)
            .finish_non_exhaustive()
    }
}

impl SuccessorKey {
    /// Load a PKCS#8 PEM P-256 private key.
    pub fn from_pkcs8_pem(pem: &[u8]) -> Result<Self, Error> {
        let key = EncodingKey::from_ec_pem(pem)
            .map_err(|e| Error::Config(format!("successor key is not a P-256 PKCS#8 PEM: {e}")))?;
        let jwk = Jwk::from_encoding_key(&key, Algorithm::ES256)
            .map_err(|e| Error::Config(format!("successor key has no P-256 public half: {e}")))?;
        let kid = jwk
            .thumbprint(ThumbprintHash::SHA256)
            .map_err(|e| Error::Config(format!("successor key thumbprint failed: {e}")))?;
        let AlgorithmParameters::EllipticCurve(params) = jwk.algorithm else {
            return Err(Error::Config("successor key is not an EC key".into()));
        };
        Ok(Self {
            key,
            kid,
            x: params.x,
            y: params.y,
        })
    }

    /// The RFC 7638 thumbprint the successor's assertions must carry as `kid`.
    pub fn kid(&self) -> &str {
        &self.kid
    }

    /// The public JWK the rotation registers: `kty`, `crv`, `x`, `y` only.
    pub fn public_jwk(&self) -> Value {
        json!({"kty": "EC", "crv": "P-256", "x": self.x, "y": self.y})
    }
}

/// Mints a 60-second ES256 assertion signed with a P-256 private key and
/// reuses it until 15 seconds before it expires.
///
/// `client_id` becomes `iss`, `tenant` becomes `sub`, `kid` names the
/// registered key (its RFC 7638 thumbprint) and `audience` must equal the
/// gateway's `ALLSOURCE_ASSERTION_AUDIENCE`.
pub struct Es256AssertionProvider {
    key: EncodingKey,
    client_id: String,
    tenant: String,
    kid: String,
    audience: String,
    cached: Mutex<Option<(String, u64)>>,
}

impl fmt::Debug for Es256AssertionProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Es256AssertionProvider")
            .field("client_id", &self.client_id)
            .field("tenant", &self.tenant)
            .field("kid", &self.kid)
            .field("audience", &self.audience)
            .finish_non_exhaustive()
    }
}

fn now_secs() -> Result<u64, Error> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .map_err(|_| Error::Config("system clock is before 1970".into()))
}

impl Es256AssertionProvider {
    /// Build a provider from a PKCS#8 PEM P-256 private key. A key that cannot
    /// sign ES256 is refused here rather than on the first request.
    pub fn from_pkcs8_pem(
        pem: &[u8],
        client_id: impl Into<String>,
        tenant: impl Into<String>,
        kid: impl Into<String>,
        audience: impl Into<String>,
    ) -> Result<Self, Error> {
        let key = EncodingKey::from_ec_pem(pem).map_err(|e| {
            Error::Config(format!("client signing key is not a P-256 PKCS#8 PEM: {e}"))
        })?;
        let provider = Self {
            key,
            client_id: client_id.into(),
            tenant: tenant.into(),
            kid: kid.into(),
            audience: audience.into(),
            cached: Mutex::new(None),
        };
        if provider.client_id.is_empty()
            || provider.tenant.is_empty()
            || provider.kid.is_empty()
            || provider.audience.is_empty()
        {
            return Err(Error::Config(
                "client_id, tenant, kid and audience are all required".into(),
            ));
        }
        provider.mint(now_secs()?)?;
        Ok(provider)
    }

    fn mint(&self, iat: u64) -> Result<(String, u64), Error> {
        let exp = iat + ASSERTION_LIFETIME_SECS;
        let claims = Claims {
            iss: &self.client_id,
            sub: &self.tenant,
            aud: &self.audience,
            iat,
            exp,
            jti: uuid::Uuid::new_v4().to_string(),
        };
        let token = encode(&es256_header(&self.kid), &claims, &self.key)
            .map_err(|e| Error::Config(format!("client assertion signing failed: {e}")))?;
        Ok((token, exp))
    }

    /// The registered key's kid.
    pub fn kid(&self) -> &str {
        &self.kid
    }

    /// The body of a key-authenticated rotation,
    /// `{jwk, parent_proof, successor_proof}`: one claim set signed once by this
    /// key and once by `successor`. `scopes` must be a non-empty subset of this
    /// key's; with `revoke_self` the gateway revokes this key in the same write.
    /// Each call mints a new `jti`, so mint a fresh body for every attempt.
    pub fn rotation_body(
        &self,
        successor: &SuccessorKey,
        scopes: &[String],
        revoke_self: bool,
    ) -> Result<Value, Error> {
        let jti = uuid::Uuid::new_v4().to_string();
        self.rotation_body_at(successor, scopes, revoke_self, &jti, now_secs()?)
    }

    /// [`Self::rotation_body`] with a pinned `jti` and issue time, for fixtures.
    #[doc(hidden)]
    pub fn rotation_body_at(
        &self,
        successor: &SuccessorKey,
        scopes: &[String],
        revoke_self: bool,
        jti: &str,
        iat: u64,
    ) -> Result<Value, Error> {
        if scopes.is_empty() {
            return Err(Error::Config("a successor needs at least one scope".into()));
        }
        let claims = RotationClaims {
            iss: &self.client_id,
            sub: &self.tenant,
            aud: format!("{}/client-keys/rotate", self.audience),
            parent_kid: &self.kid,
            successor_kid: &successor.kid,
            scopes,
            revoke_self,
            jti,
            iat,
            exp: iat + ASSERTION_LIFETIME_SECS,
        };
        Ok(json!({
            "jwk": successor.public_jwk(),
            "parent_proof": sign(&self.kid, &claims, &self.key)?,
            "successor_proof": sign(&successor.kid, &claims, &successor.key)?,
        }))
    }

    /// The `AllSource-Key-Proof` value for revoking this key with its own
    /// credential. Each call mints a new `jti`.
    pub fn revoke_proof(&self) -> Result<String, Error> {
        let jti = uuid::Uuid::new_v4().to_string();
        self.revoke_proof_at(&jti, now_secs()?)
    }

    /// [`Self::revoke_proof`] with a pinned `jti` and issue time, for fixtures.
    #[doc(hidden)]
    pub fn revoke_proof_at(&self, jti: &str, iat: u64) -> Result<String, Error> {
        let claims = RevokeClaims {
            iss: &self.client_id,
            sub: &self.tenant,
            aud: format!("{}/client-keys/revoke", self.audience),
            kid: &self.kid,
            jti,
            iat,
            exp: iat + ASSERTION_LIFETIME_SECS,
        };
        sign(&self.kid, &claims, &self.key)
    }

    pub(crate) fn tenant(&self) -> &str {
        &self.tenant
    }

    /// Mints an uncached assertion issued at `iat` (Unix seconds), for fixtures
    /// that pin the clock.
    #[doc(hidden)]
    pub fn mint_at(&self, iat: u64) -> Result<String, Error> {
        self.mint(iat).map(|(token, _)| token)
    }
}

impl CredentialProvider for Es256AssertionProvider {
    fn bearer(&self) -> Result<String, Error> {
        let now = now_secs()?;
        let mut cached = self.cached.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((token, exp)) = cached.as_ref() {
            if now + ASSERTION_REFRESH_SECS < *exp {
                return Ok(token.clone());
            }
        }
        let (token, exp) = self.mint(now)?;
        *cached = Some((token.clone(), exp));
        Ok(token)
    }

    /// A fresh assertion that is not cached, so no later call reuses its `jti`.
    fn single_use_bearer(&self) -> Result<String, Error> {
        Ok(self.mint(now_secs()?)?.0)
    }
}

/// The gateway's answer to a key-authenticated rotation.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[non_exhaustive]
pub struct RotatedClientKey {
    /// The successor's kid.
    pub kid: String,
    pub tenant_id: String,
    /// Inherited from the parent.
    pub client_id: String,
    #[serde(default)]
    pub alg: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
    /// `key` for a rotation.
    #[serde(default)]
    pub source: Option<String>,
    /// The parent's kid when the request asked for `revoke_self`.
    #[serde(default)]
    pub revoked_kid: Option<String>,
}

/// The gateway's answer to a self-revocation.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[non_exhaustive]
pub struct RevokedClientKey {
    pub kid: String,
    #[serde(default)]
    pub revoked_at: Option<String>,
    #[serde(default)]
    pub already_revoked: bool,
    /// Always empty for a self-revocation, which never cascades.
    #[serde(default)]
    pub cascaded: Vec<String>,
}

impl QueryClient {
    /// Register `successor` as a new client key of `parent`'s tenant,
    /// authenticated by `parent` alone: `POST
    /// /api/v1/tenants/{tenant}/client-keys` with a bearer and a proof signed by
    /// `parent` and a proof signed by `successor`. The successor inherits the
    /// parent's `client_id` and gets `scopes`, which must be a non-empty subset
    /// of the parent's. With `revoke_self` the parent is revoked in the same
    /// write; use it for a key you believe leaked.
    ///
    /// The bearer comes from `parent`, not from the client's own credential.
    /// Every attempt mints new proofs, so a retry is never refused as a replay.
    pub async fn rotate_client_key(
        &self,
        parent: &Es256AssertionProvider,
        successor: &SuccessorKey,
        scopes: &[String],
        revoke_self: bool,
    ) -> Result<RotatedClientKey, Error> {
        if scopes.is_empty() {
            return Err(Error::Config("a successor needs at least one scope".into()));
        }
        let path = format!("/api/v1/tenants/{}/client-keys", urlencode(parent.tenant()));
        self.http()
            .send_minted(reqwest::Method::POST, &path, || {
                Ok(Minted {
                    bearer: parent.bearer()?,
                    headers: Vec::new(),
                    body: Some(parent.rotation_body(successor, scopes, revoke_self)?),
                })
            })
            .await
    }

    /// Revoke `key` with its own credential: `DELETE
    /// /api/v1/tenants/{tenant}/client-keys/{kid}` with a bearer signed by
    /// `key` and an `AllSource-Key-Proof` header. A self-revocation never
    /// revokes the key's successors.
    pub async fn revoke_own_client_key(
        &self,
        key: &Es256AssertionProvider,
    ) -> Result<RevokedClientKey, Error> {
        let path = format!(
            "/api/v1/tenants/{}/client-keys/{}",
            urlencode(key.tenant()),
            urlencode(key.kid())
        );
        self.http()
            .send_minted(reqwest::Method::DELETE, &path, || {
                Ok(Minted {
                    bearer: key.bearer()?,
                    headers: vec![(KEY_PROOF_HEADER, key.revoke_proof()?)],
                    body: None,
                })
            })
            .await
    }
}
