//! A manual `POST /api/v1/compaction/trigger` is a sweep like the scheduled
//! one, so it moves the same `/metrics` series.

#![cfg(feature = "server")]

use allsource_core::{
    AuthManager, RateLimiter, Role,
    api_v1::NodeRole,
    infrastructure::{
        di::ContainerBuilder, repositories::InMemoryTenantRepository, web::api_v1::build_v1_router,
    },
    rate_limit::RateLimitConfig,
    store::{EventStore, EventStoreConfig},
};
use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use std::sync::Arc;
use tower::ServiceExt;

#[tokio::test]
async fn a_manual_compaction_is_counted_as_a_sweep() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(EventStore::with_config(EventStoreConfig::with_persistence(
        dir.path(),
    )));
    assert!(store.compaction_manager().is_some());
    let auth = Arc::new(AuthManager::default());
    let (_, key) = auth.create_api_key("operator".into(), "alice".into(), Role::Admin, None);
    let app = build_v1_router(
        Arc::clone(&store),
        Arc::clone(&auth),
        Arc::new(InMemoryTenantRepository::new()),
        Arc::new(RateLimiter::new(RateLimitConfig::dev_mode())),
        ContainerBuilder::new()
            .with_in_memory_repositories()
            .build(),
        NodeRole::Leader,
        None,
        None,
        3910,
        None,
        None,
    )
    .await;

    let response = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/compaction/trigger")
                .header("authorization", format!("Bearer {key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let metrics = store.metrics();
    assert_eq!(metrics.compactions_total.get(), 1);
    assert_eq!(metrics.compaction_duration_seconds.get_sample_count(), 1);
}
