//! Expiry on an injected clock: readers see `expired` at once, and the
//! sweeper appends one `expired` event per overdue request, durably.

#[path = "signing_support/mod.rs"]
mod support;

use axum::http::StatusCode;
use chrono::Duration;
use serde_json::{Value, json};
use support::{Harness, READER, REQUESTER, sha_hex};

#[tokio::test]
async fn the_sweeper_expires_overdue_requests_once() {
    let h = Harness::new();
    h.provision().await;
    let (_, short) = h
        .call(
            REQUESTER,
            "POST",
            "/api/v1/signing/requests",
            "/api/v1/signing/requests",
            &json!({"key_alias": "longhand-skills", "payload_digest": sha_hex(b"a"), "payload_size": 1,
                "purpose": "p", "subject": "s", "on_behalf_of": {"subject": "u", "kind": "agent"},
                "expires_in_seconds": 60}),
        )
        .await;
    let (status, long) = h.file(b"b", None).await;
    assert_eq!(status, StatusCode::CREATED);

    assert_eq!(h.service.sweep_expired().await.unwrap(), 0);
    h.clock.advance(Duration::seconds(61));
    assert_eq!(h.service.sweep_expired().await.unwrap(), 1);
    assert_eq!(h.service.sweep_expired().await.unwrap(), 0, "never twice");

    let id = short["request_id"].as_str().unwrap();
    let (_, read) = h
        .call(
            READER,
            "GET",
            "/api/v1/signing/requests/{id}",
            &format!("/api/v1/signing/requests/{id}"),
            &Value::Null,
        )
        .await;
    assert_eq!(read["state"], "expired");
    assert_eq!(read["history"][1]["by"], "sweeper");

    let id = long["request_id"].as_str().unwrap();
    let (_, read) = h
        .call(
            READER,
            "GET",
            "/api/v1/signing/requests/{id}",
            &format!("/api/v1/signing/requests/{id}"),
            &Value::Null,
        )
        .await;
    assert_eq!(read["state"], "pending", "default expiry is 72 hours");

    let h = h.restart();
    assert_eq!(
        h.service.sweep_expired().await.unwrap(),
        0,
        "the fold keeps the expiry"
    );
    h.clock.advance(Duration::hours(72));
    assert_eq!(h.service.sweep_expired().await.unwrap(), 1);
}
