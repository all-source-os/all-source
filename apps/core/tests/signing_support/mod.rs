//! Shared harness for the signing route tests: a signing service over a
//! temporary system store, its router, and tokens minted from fixed keys.
#![allow(dead_code)]

use allsource_core::{
    application::services::signing::{
        Clock, MasterKey, SigningAvailability, SigningConfig, SigningService,
    },
    infrastructure::{
        persistence::SystemMetadataStore,
        security::{
            AuthContext, Claims, Role,
            signing_tokens::{ADMIN_HEADER, CALLER_HEADER, SigningTokenKeys},
        },
        web::signing_api::{SigningApiState, router},
    },
};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use chrono::{DateTime, Duration, TimeZone, Utc};
use ed25519_dalek::{Signer, SigningKey};
use parking_lot::Mutex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use tempfile::TempDir;
use tower::ServiceExt;

pub const TENANT: &str = "tenant-a";
pub const REQUESTER: (&str, &str) = ("longhand-request", "thumb-request");
pub const APPROVER: (&str, &str) = ("longhand-approve", "thumb-approve");
pub const READER: (&str, &str) = ("longhand-read", "thumb-read");

pub struct ManualClock(Mutex<DateTime<Utc>>);

impl ManualClock {
    pub fn advance(&self, by: Duration) {
        *self.0.lock() += by;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock()
    }
}

pub fn gateway_key() -> SigningKey {
    SigningKey::from_bytes(&[1u8; 32])
}

pub fn admin_key() -> SigningKey {
    SigningKey::from_bytes(&[2u8; 32])
}

pub fn sha_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn mint(key: &SigningKey, header: &Value, claims: &Value) -> String {
    let h = URL_SAFE_NO_PAD.encode(serde_json::to_vec(header).unwrap());
    let c = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).unwrap());
    let signature = key.sign(format!("{h}.{c}").as_bytes());
    format!("{h}.{c}.{}", URL_SAFE_NO_PAD.encode(signature.to_bytes()))
}

pub struct Harness {
    pub dir: TempDir,
    pub clock: Arc<ManualClock>,
    pub service: Arc<SigningService>,
    pub app: Router,
    jti: AtomicU64,
}

pub fn config() -> SigningConfig {
    SigningConfig {
        master_key: MasterKey::parse(&STANDARD.encode([7u8; 32])),
        tokens: SigningTokenKeys::from_values(
            Some(&STANDARD.encode(gateway_key().verifying_key().to_bytes())),
            Some(&format!(
                "owner-1={}",
                STANDARD.encode(admin_key().verifying_key().to_bytes())
            )),
        ),
        sweep_interval: None,
    }
}

impl Harness {
    pub fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let clock = Arc::new(ManualClock(Mutex::new(
            Utc.with_ymd_and_hms(2026, 12, 16, 12, 0, 0).unwrap(),
        )));
        Self::open(dir, clock)
    }

    pub fn open(dir: TempDir, clock: Arc<ManualClock>) -> Self {
        let store = Arc::new(SystemMetadataStore::new(dir.path()).unwrap());
        let availability = SigningAvailability::build(Some(store), config(), clock.clone());
        let service = availability.service().unwrap().clone();
        let app = router(SigningApiState::new(availability));
        Self {
            dir,
            clock,
            service,
            app,
            jti: AtomicU64::new(0),
        }
    }

    /// Drops the service and boots a new one over the same store.
    pub fn restart(self) -> Self {
        let Self { dir, clock, .. } = self;
        Self::open(dir, clock)
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    pub fn next_jti(&self) -> String {
        format!("jti-{}", self.jti.fetch_add(1, Ordering::SeqCst))
    }

    pub fn now(&self) -> i64 {
        self.clock.now().timestamp()
    }

    pub fn caller_token(
        &self,
        principal: (&str, &str),
        route: &str,
        body: &[u8],
        request_id: Option<&str>,
        payload_digest: Option<&str>,
    ) -> String {
        let mut claims = json!({
            "aud": "core-signing",
            "tenant_id": TENANT,
            "route": route,
            "client_id": principal.0,
            "thumbprint": principal.1,
            "assertion_jti": self.next_jti(),
            "body_sha256": sha_hex(body),
            "iat": self.now(),
            "exp": self.now() + 60,
        });
        if let Some(id) = request_id {
            claims["request_id"] = json!(id);
        }
        if let Some(digest) = payload_digest {
            claims["payload_digest"] = json!(digest);
        }
        mint(&gateway_key(), &json!({"alg": "EdDSA"}), &claims)
    }

    pub fn admin_token(&self, method: &str, path: &str, body: &[u8]) -> String {
        mint(
            &admin_key(),
            &json!({"alg": "EdDSA", "kid": "owner-1"}),
            &json!({
                "sub": "decebal",
                "aud": "allsource-signing-admin",
                "tenant_id": TENANT,
                "method": method,
                "path": path,
                "body_sha256": sha_hex(body),
                "jti": self.next_jti(),
                "iat": self.now(),
                "exp": self.now() + 120,
            }),
        )
    }

    pub async fn send(
        &self,
        method: &str,
        path: &str,
        body: &[u8],
        header: Option<(&str, String)>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json");
        if let Some((name, value)) = header {
            request = request.header(name, value);
        }
        let mut request = request.body(Body::from(body.to_vec())).unwrap();
        request.extensions_mut().insert(AuthContext {
            claims: Claims {
                sub: "delegated".into(),
                tenant_id: TENANT.into(),
                role: Role::Admin,
                exp: self.now() + 60,
                iat: self.now(),
                iss: "allsource".into(),
            },
        });
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 16 << 20).await.unwrap();
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value)
    }

    /// A request-route call carrying a fresh caller token.
    pub async fn call(
        &self,
        principal: (&str, &str),
        method: &str,
        template: &str,
        path: &str,
        body: &Value,
    ) -> (StatusCode, Value) {
        let bytes = if body.is_null() {
            Vec::new()
        } else {
            serde_json::to_vec(body).unwrap()
        };
        let request_id = template
            .contains("{id}/")
            .then(|| path.split('/').nth(5).unwrap());
        let digest = (template.ends_with("/approve") || template.ends_with("/reject"))
            .then(|| body["payload_digest"].as_str())
            .flatten();
        let token = self.caller_token(
            principal,
            &format!("{method} {template}"),
            &bytes,
            request_id,
            digest,
        );
        self.send(method, path, &bytes, Some((CALLER_HEADER, token)))
            .await
    }

    pub async fn admin(&self, method: &str, path: &str, body: &Value) -> (StatusCode, Value) {
        let bytes = if body.is_null() {
            Vec::new()
        } else {
            serde_json::to_vec(body).unwrap()
        };
        let token = self.admin_token(method, path, &bytes);
        self.send(method, path, &bytes, Some((ADMIN_HEADER, token)))
            .await
    }

    pub async fn grant(&self, principal: (&str, &str), role: &str) {
        let (status, body) = self
            .admin(
                "POST",
                "/api/v1/signing/admin/grants",
                &json!({"client_id": principal.0, "thumbprint": principal.1, "role": role}),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }

    /// Imports the Longhand vector seed as `longhand-skills` and grants the
    /// three standard principals.
    pub async fn provision(&self) {
        let seed = STANDARD.encode(hex::decode(vector()["seed_hex"].as_str().unwrap()).unwrap());
        let (status, body) = self
            .admin(
                "POST",
                "/api/v1/signing/admin/keys/import",
                &json!({"alias": "longhand-skills", "purpose": "longhand.skill.publish", "seed": seed}),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        self.grant(REQUESTER, "request").await;
        self.grant(APPROVER, "approve").await;
        self.grant(READER, "read").await;
    }

    pub async fn file(
        &self,
        payload: &[u8],
        client_request_id: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut body = json!({
            "key_alias": "longhand-skills",
            "payload_digest": sha_hex(payload),
            "payload_size": payload.len(),
            "purpose": "longhand.skill.publish",
            "subject": "pr-summary@1.2.0",
            "on_behalf_of": {"subject": "user-7", "kind": "agent"},
        });
        if let Some(id) = client_request_id {
            body["client_request_id"] = json!(id);
        }
        self.call(
            REQUESTER,
            "POST",
            "/api/v1/signing/requests",
            "/api/v1/signing/requests",
            &body,
        )
        .await
    }

    pub async fn approve(
        &self,
        principal: (&str, &str),
        id: &str,
        payload: &[u8],
    ) -> (StatusCode, Value) {
        self.call(
            principal,
            "POST",
            "/api/v1/signing/requests/{id}/approve",
            &format!("/api/v1/signing/requests/{id}/approve"),
            &json!({
                "payload_digest": sha_hex(payload),
                "payload": STANDARD.encode(payload),
                "approver": {"subject": "admin-1", "display": "admin@example.com", "session_kind": "human"},
            }),
        )
        .await
    }
}

pub fn vector() -> Value {
    serde_json::from_str(include_str!(
        "../../../../sdks/contract/signing/longhand_skill_vector.json"
    ))
    .unwrap()
}

pub fn vector_payload() -> Vec<u8> {
    vector()["payload"].as_str().unwrap().as_bytes().to_vec()
}
