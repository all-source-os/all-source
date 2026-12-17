//! Signing route hardening: followers refuse signing writes, every route
//! enforces its own body limit as JSON, and the per-tenant resident-event
//! gauge reaches /metrics.

#[path = "signing_support/mod.rs"]
mod support;

use allsource_core::{
    AuthManager, RateLimiter, Role,
    api_v1::NodeRole,
    application::services::signing::SystemClock,
    infrastructure::{
        di::ContainerBuilder,
        persistence::{SystemBootstrap, SystemCheckpointSettings},
        repositories::InMemoryTenantRepository,
        web::api_v1::build_v1_router,
    },
    rate_limit::RateLimitConfig,
    store::{EventStore, EventStoreConfig},
};
use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::json;
use std::sync::Arc;
use support::{APPROVER, Harness, sha_hex};
use tempfile::TempDir;
use tower::ServiceExt;

async fn v1(role: NodeRole, dir: &TempDir) -> (axum::Router, String) {
    let (config, _mode) =
        EventStoreConfig::from_env_vars(None, None, None, None, None, None, None, None);
    let store = Arc::new(EventStore::with_config(config));
    let auth = Arc::new(AuthManager::default());
    let (_, key) = auth.create_api_key("signing".into(), support::TENANT.into(), Role::Admin, None);
    let repos = SystemBootstrap::initialize_with(
        dir.path().to_path_buf(),
        None,
        SystemCheckpointSettings::default(),
    )
    .await
    .unwrap();
    let container = ContainerBuilder::new()
        .with_in_memory_repositories()
        .with_system_repositories(repos)
        .with_signing(support::config(), Arc::new(SystemClock))
        .build();
    let app = build_v1_router(
        store,
        auth,
        Arc::new(InMemoryTenantRepository::new()),
        Arc::new(RateLimiter::new(RateLimitConfig::dev_mode())),
        container,
        role,
        None,
        None,
        3910,
        None,
        None,
    )
    .await;
    (app, key)
}

async fn send(
    app: &axum::Router,
    method: Method,
    path: &str,
    key: &str,
    body: &[u8],
) -> (StatusCode, String) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {key}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_vec()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test]
async fn a_follower_refuses_signing_writes_with_read_only() {
    let dir = TempDir::new().unwrap();
    let (app, key) = v1(NodeRole::Follower, &dir).await;
    for path in [
        "/api/v1/signing/requests",
        "/api/v1/signing/requests/r/approve",
        "/api/v1/signing/admin/keys/import",
        "/api/v1/signing/admin/grants",
    ] {
        let (status, body) = send(&app, Method::POST, path, &key, b"{}").await;
        assert_eq!(status, StatusCode::CONFLICT, "{path}: {body}");
        assert!(body.contains("read_only"), "{path}: {body}");
    }

    let dir = TempDir::new().unwrap();
    let (leader, key) = v1(NodeRole::Leader, &dir).await;
    let (status, body) = send(
        &leader,
        Method::POST,
        "/api/v1/signing/requests",
        &key,
        b"{}",
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "the leader serves the route: {body}"
    );
    assert!(body.contains("caller_token_required"));
}

#[tokio::test]
async fn every_route_enforces_its_body_limit_as_json() {
    let h = Harness::new();
    let cases = [
        ("/api/v1/signing/requests", 16 << 10),
        ("/api/v1/signing/requests/r/approve", 6 << 20),
        ("/api/v1/signing/requests/r/reject", 16 << 10),
        ("/api/v1/signing/requests/r/cancel", 1 << 10),
        ("/api/v1/signing/admin/keys", 4 << 10),
        ("/api/v1/signing/admin/keys/import", 4 << 10),
        ("/api/v1/signing/admin/keys/a/disable", 1 << 10),
        ("/api/v1/signing/admin/keys/a/enable", 1 << 10),
        ("/api/v1/signing/admin/grants", 4 << 10),
        ("/api/v1/signing/admin/grants/revoke", 4 << 10),
    ];
    for (path, limit) in cases {
        let over = vec![b'a'; limit + 1];
        let (status, value) = h.send("POST", path, &over, None).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{path}");
        assert_eq!(value["error"], "payload_too_large", "{path}");
    }
}

#[tokio::test]
async fn malformed_json_is_a_json_400() {
    let h = Harness::new();
    h.provision().await;
    let (status, value) = h
        .admin(
            "POST",
            "/api/v1/signing/admin/keys",
            &json!("not an object"),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"], "invalid_label");
}

#[tokio::test]
async fn a_decoded_payload_over_4_mib_is_too_large() {
    let h = Harness::new();
    h.provision().await;
    let (status, filed) = h.file(b"small", None).await;
    assert_eq!(status, StatusCode::CREATED);
    let id = filed["request_id"].as_str().unwrap();
    let payload = vec![0u8; 4 * 1024 * 1024 + 1];
    let (status, value) = h
        .call(
            APPROVER,
            "POST",
            "/api/v1/signing/requests/{id}/approve",
            &format!("/api/v1/signing/requests/{id}/approve"),
            &json!({
                "payload_digest": sha_hex(b"small"),
                "payload": STANDARD.encode(&payload),
                "approver": {"subject": "a", "display": "a", "session_kind": "human"},
            }),
        )
        .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{value}");
    assert_eq!(value["error"], "payload_too_large");
}

#[tokio::test]
async fn the_resident_event_gauge_reaches_metrics() {
    let h = Harness::new();
    h.provision().await;
    let (status, _) = h.file(b"x", None).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        h.service.resident_events(),
        vec![(support::TENANT.to_string(), 5)]
    );
    let Harness { dir, .. } = h;

    let (app, key) = v1(NodeRole::Leader, &dir).await;
    let fingerprint =
        allsource_core::infrastructure::memory::tenant_resident::fingerprint(support::TENANT);
    let line = format!("allsource_signing_tenant_resident_events{{tenant_fp=\"{fingerprint}\"}} 5");
    for _ in 0..100 {
        let (_, metrics) = send(&app, Method::GET, "/metrics", &key, b"").await;
        if metrics.contains(&line) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("{line} not exported");
}
