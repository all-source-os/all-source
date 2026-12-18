//! Signature request lifecycle through the routes: ADR-026 section 3
//! invariants 1 to 7, each as its own test.

#[path = "signing_support/mod.rs"]
mod support;

use allsource_core::infrastructure::security::signing_tokens::CALLER_HEADER;
use axum::http::StatusCode;
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::Duration;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde_json::{Value, json};
use std::sync::Arc;
use support::{APPROVER, Harness, READER, REQUESTER, sha_hex, vector, vector_payload};

async fn provisioned() -> Harness {
    let h = Harness::new();
    h.provision().await;
    h
}

async fn filed(h: &Harness, payload: &[u8]) -> String {
    let (status, body) = h.file(payload, None).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    body["request_id"].as_str().unwrap().to_string()
}

fn code(value: &Value) -> &str {
    value["error"].as_str().unwrap_or("")
}

#[tokio::test]
async fn file_approve_and_read_back_issued() {
    let h = provisioned().await;
    let payload = vector_payload();
    let (status, request) = h.file(&payload, None).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(request["state"], "pending");
    assert_eq!(request["requester"]["client_id"], REQUESTER.0);
    assert_eq!(request["requester"]["thumbprint"], REQUESTER.1);
    let id = request["request_id"].as_str().unwrap();

    let (status, issued) = h.approve(APPROVER, id, &payload).await;
    assert_eq!(status, StatusCode::OK, "{issued}");
    assert_eq!(issued["state"], "issued");
    assert_eq!(
        issued["signature"].as_str().unwrap(),
        vector()["signature_base64"].as_str().unwrap()
    );
    let public_key: [u8; 32] = STANDARD
        .decode(issued["public_key"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    VerifyingKey::from_bytes(&public_key)
        .unwrap()
        .verify(
            &payload,
            &Signature::from_slice(
                &STANDARD
                    .decode(issued["signature"].as_str().unwrap())
                    .unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
    assert_eq!(issued["approver"]["subject"], "admin-1");
    assert_eq!(issued["approver"]["client_id"], APPROVER.0);
    let history: Vec<&str> = issued["history"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap())
        .collect();
    assert_eq!(history, ["requested", "issued"]);

    let h = h.restart();
    let (status, read) = h
        .call(
            READER,
            "GET",
            "/api/v1/signing/requests/{id}",
            &format!("/api/v1/signing/requests/{id}"),
            &Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(read["state"], "issued");
    assert_eq!(read["signature"], issued["signature"]);
}

#[tokio::test]
async fn invariant_1_no_issue_without_the_exact_payload() {
    let h = provisioned().await;
    let payload = vector_payload();
    let id = filed(&h, &payload).await;

    let mut other = payload.clone();
    other[0] ^= 1;
    let (status, value) = h.approve(APPROVER, &id, &other).await;
    assert_eq!(
        (status, code(&value)),
        (StatusCode::CONFLICT, "digest_mismatch"),
        "other digest"
    );

    let path = format!("/api/v1/signing/requests/{id}/approve");
    let (status, value) = h
        .call(
            APPROVER,
            "POST",
            "/api/v1/signing/requests/{id}/approve",
            &path,
            &json!({
                "payload_digest": sha_hex(&payload),
                "payload": STANDARD.encode(&other),
                "approver": {"subject": "a", "display": "a", "session_kind": "human"},
            }),
        )
        .await;
    assert_eq!(
        (status, code(&value)),
        (StatusCode::CONFLICT, "digest_mismatch"),
        "payload not hashing to digest"
    );

    let (status, value) = h
        .call(
            APPROVER,
            "POST",
            "/api/v1/signing/requests/{id}/approve",
            &path,
            &json!({
                "payload_digest": sha_hex(&payload),
                "payload": "%%%",
                "approver": {"subject": "a", "display": "a", "session_kind": "human"},
            }),
        )
        .await;
    assert_eq!(
        (status, code(&value)),
        (StatusCode::BAD_REQUEST, "invalid_payload")
    );

    let (_, read) = h
        .call(
            READER,
            "GET",
            "/api/v1/signing/requests/{id}",
            &format!("/api/v1/signing/requests/{id}"),
            &Value::Null,
        )
        .await;
    assert_eq!(read["state"], "pending");
}

#[tokio::test]
async fn invariant_2_concurrent_approves_issue_once() {
    let h = Arc::new(provisioned().await);
    let payload = vector_payload();
    let id = filed(&h, &payload).await;
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let (h, id, payload) = (h.clone(), id.clone(), payload.clone());
        tasks.push(tokio::spawn(async move {
            h.approve(APPROVER, &id, &payload).await
        }));
    }
    let mut issued = 0;
    for task in tasks {
        let (status, value) = task.await.unwrap();
        match status {
            StatusCode::OK => issued += 1,
            StatusCode::CONFLICT => assert_eq!(code(&value), "request_not_pending"),
            other => panic!("{other} {value}"),
        }
    }
    assert_eq!(issued, 1);
    let h = Arc::try_unwrap(h).ok().unwrap().restart();
    let (_, read) = h
        .call(
            READER,
            "GET",
            "/api/v1/signing/requests/{id}",
            &format!("/api/v1/signing/requests/{id}"),
            &Value::Null,
        )
        .await;
    assert_eq!(
        read["history"].as_array().unwrap().len(),
        2,
        "one terminal event"
    );
}

#[tokio::test]
async fn invariant_2_terminal_requests_refuse_every_decision() {
    let h = provisioned().await;
    let payload = vector_payload();
    let id = filed(&h, &payload).await;
    let (status, _) = h
        .call(
            REQUESTER,
            "POST",
            "/api/v1/signing/requests/{id}/cancel",
            &format!("/api/v1/signing/requests/{id}/cancel"),
            &Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, value) = h.approve(APPROVER, &id, &payload).await;
    assert_eq!(
        (status, code(&value)),
        (StatusCode::CONFLICT, "request_not_pending")
    );
    let (status, value) = h
        .call(
            APPROVER,
            "POST",
            "/api/v1/signing/requests/{id}/reject",
            &format!("/api/v1/signing/requests/{id}/reject"),
            &json!({"payload_digest": sha_hex(&payload), "reason": "no", "approver": {"subject": "a", "display": "a", "session_kind": "human"}}),
        )
        .await;
    assert_eq!(
        (status, code(&value)),
        (StatusCode::CONFLICT, "request_not_pending")
    );
}

#[tokio::test]
async fn invariant_2_a_disabled_key_cannot_issue() {
    let h = provisioned().await;
    let payload = vector_payload();
    let id = filed(&h, &payload).await;
    let (status, _) = h
        .admin(
            "POST",
            "/api/v1/signing/admin/keys/longhand-skills/disable",
            &Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, value) = h.approve(APPROVER, &id, &payload).await;
    assert_eq!(
        (status, code(&value)),
        (StatusCode::CONFLICT, "key_disabled")
    );
    let (status, value) = h.file(b"another payload", None).await;
    assert_eq!(
        (status, code(&value)),
        (StatusCode::CONFLICT, "key_disabled")
    );
}

#[tokio::test]
async fn invariant_3_pending_cap_and_idempotent_filing() {
    let h = provisioned().await;
    let (status, first) = h.file(b"payload-0", Some("crid-0")).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, again) = h.file(b"payload-0", Some("crid-0")).await;
    assert_eq!(status, StatusCode::OK, "idempotent hit");
    assert_eq!(again["request_id"], first["request_id"]);
    let (status, value) = h.file(b"payload-other", Some("crid-0")).await;
    assert_eq!(
        (status, code(&value)),
        (StatusCode::CONFLICT, "client_request_id_reused")
    );

    for i in 1..100 {
        let (status, value) = h.file(format!("payload-{i}").as_bytes(), None).await;
        assert_eq!(status, StatusCode::CREATED, "{i} {value}");
    }
    let (status, value) = h.file(b"payload-101", None).await;
    assert_eq!(
        (status, code(&value)),
        (StatusCode::TOO_MANY_REQUESTS, "signing_pending_limit")
    );

    let id = first["request_id"].as_str().unwrap();
    h.call(
        REQUESTER,
        "POST",
        "/api/v1/signing/requests/{id}/cancel",
        &format!("/api/v1/signing/requests/{id}/cancel"),
        &Value::Null,
    )
    .await;
    let (status, refiled) = h.file(b"payload-0", Some("crid-0")).await;
    assert_eq!(status, StatusCode::CREATED, "a terminal match files anew");
    assert_ne!(refiled["request_id"], first["request_id"]);
}

#[tokio::test]
async fn invariant_3_concurrent_filings_respect_the_cap_and_the_id() {
    let h = Arc::new(provisioned().await);
    for i in 0..95 {
        h.file(format!("fill-{i}").as_bytes(), None).await;
    }
    let mut tasks = Vec::new();
    for i in 0..10 {
        let h = h.clone();
        tasks.push(tokio::spawn(async move {
            h.file(format!("race-{i}").as_bytes(), None).await.0
        }));
    }
    let mut created = 0;
    for task in tasks {
        if task.await.unwrap() == StatusCode::CREATED {
            created += 1;
        }
    }
    assert_eq!(created, 5);

    let h = Arc::new(provisioned().await);
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let h = h.clone();
        tasks.push(tokio::spawn(async move {
            h.file(b"same", Some("same-id")).await.1["request_id"].clone()
        }));
    }
    let mut ids = std::collections::HashSet::new();
    for task in tasks {
        ids.insert(task.await.unwrap().to_string());
    }
    assert_eq!(ids.len(), 1, "one request for one client_request_id");
}

#[tokio::test]
async fn invariant_4_every_route_checks_core_grants() {
    let h = provisioned().await;
    let payload = vector_payload();
    let stranger = ("stranger", "thumb-x");

    let (status, value) = h
        .call(APPROVER, "POST", "/api/v1/signing/requests", "/api/v1/signing/requests",
            &json!({"key_alias": "longhand-skills", "payload_digest": sha_hex(&payload), "payload_size": payload.len(),
                "purpose": "p", "subject": "s", "on_behalf_of": {"subject": "u", "kind": "agent"}}))
        .await;
    assert_eq!(
        (status, code(&value)),
        (StatusCode::FORBIDDEN, "signing_role_required"),
        "approve key cannot file"
    );

    let id = filed(&h, &payload).await;
    let (status, value) = h.approve(REQUESTER, &id, &payload).await;
    assert_eq!(
        (status, code(&value)),
        (StatusCode::FORBIDDEN, "signing_role_required"),
        "request key cannot approve"
    );
    let (status, value) = h.approve(READER, &id, &payload).await;
    assert_eq!(
        (status, code(&value)),
        (StatusCode::FORBIDDEN, "signing_role_required"),
        "read key cannot approve"
    );
    let (status, _) = h
        .approve((APPROVER.0, "rotated-thumb"), &id, &payload)
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "a grant names its thumbprint"
    );

    let (status, _) = h
        .call(
            stranger,
            "GET",
            "/api/v1/signing/requests/{id}",
            &format!("/api/v1/signing/requests/{id}"),
            &Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = h
        .call(
            stranger,
            "GET",
            "/api/v1/signing/keys",
            "/api/v1/signing/keys",
            &Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, keys) = h
        .call(
            READER,
            "GET",
            "/api/v1/signing/keys",
            "/api/v1/signing/keys",
            &Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(keys["keys"][0]["alias"], "longhand-skills");

    let (status, value) = h
        .call(
            APPROVER,
            "POST",
            "/api/v1/signing/requests/{id}/approve",
            &format!("/api/v1/signing/requests/{id}/approve"),
            &json!({"payload_digest": sha_hex(&payload), "payload": STANDARD.encode(&payload),
                "approver": {"subject": "a", "display": "a", "session_kind": "agent"}}),
        )
        .await;
    assert_eq!(
        (status, code(&value)),
        (StatusCode::FORBIDDEN, "approver_not_human")
    );

    let (status, value) = h
        .call(
            ("other-requester", "t"),
            "POST",
            "/api/v1/signing/requests/{id}/cancel",
            &format!("/api/v1/signing/requests/{id}/cancel"),
            &Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
    h.grant(("other-requester", "t"), "request").await;
    let (status, value) = h
        .call(
            ("other-requester", "t"),
            "POST",
            "/api/v1/signing/requests/{id}/cancel",
            &format!("/api/v1/signing/requests/{id}/cancel"),
            &Value::Null,
        )
        .await;
    assert_eq!(
        (status, code(&value)),
        (StatusCode::FORBIDDEN, "not_requester")
    );
    h.grant((REQUESTER.0, "rotated-request-key"), "request")
        .await;
    let (status, _) = h
        .call(
            (REQUESTER.0, "rotated-request-key"),
            "POST",
            "/api/v1/signing/requests/{id}/cancel",
            &format!("/api/v1/signing/requests/{id}/cancel"),
            &Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "same client_id cancels");
}

#[tokio::test]
async fn invariant_4_caller_token_is_the_only_proof() {
    let h = provisioned().await;
    let payload = vector_payload();
    let id = filed(&h, &payload).await;
    let path = format!("/api/v1/signing/requests/{id}/approve");
    let body = serde_json::to_vec(
        &json!({"payload_digest": sha_hex(&payload), "payload": STANDARD.encode(&payload),
        "approver": {"subject": "a", "display": "a", "session_kind": "human"}}),
    )
    .unwrap();

    let (status, value) = h.send("POST", &path, &body, None).await;
    assert_eq!(
        (status, code(&value)),
        (StatusCode::FORBIDDEN, "caller_token_required")
    );

    let wrong_request = h.caller_token(
        APPROVER,
        "POST /api/v1/signing/requests/{id}/approve",
        &body,
        Some("other"),
        Some(&sha_hex(&payload)),
    );
    let (status, value) = h
        .send("POST", &path, &body, Some((CALLER_HEADER, wrong_request)))
        .await;
    assert_eq!(
        (status, code(&value)),
        (StatusCode::FORBIDDEN, "caller_token_required")
    );

    let wrong_route = h.caller_token(
        APPROVER,
        "POST /api/v1/signing/requests/{id}/reject",
        &body,
        Some(&id),
        Some(&sha_hex(&payload)),
    );
    let (status, _) = h
        .send("POST", &path, &body, Some((CALLER_HEADER, wrong_route)))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn invariant_5_expired_before_the_sweeper_runs() {
    let h = provisioned().await;
    let payload = vector_payload();
    let id = filed(&h, &payload).await;
    h.clock.advance(Duration::hours(72));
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
    let (status, value) = h.approve(APPROVER, &id, &payload).await;
    assert_eq!(
        (status, code(&value)),
        (StatusCode::GONE, "request_expired")
    );
    let (_, pending) = h
        .call(
            READER,
            "GET",
            "/api/v1/signing/requests",
            "/api/v1/signing/requests?state=pending",
            &Value::Null,
        )
        .await;
    assert!(pending["requests"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn invariant_6_requests_and_keys_belong_to_their_tenant() {
    let h = provisioned().await;
    let id = filed(&h, &vector_payload()).await;
    let request_id = uuid::Uuid::new_v4().to_string();
    let (status, value) = h
        .call(
            READER,
            "GET",
            "/api/v1/signing/requests/{id}",
            &format!("/api/v1/signing/requests/{request_id}"),
            &Value::Null,
        )
        .await;
    assert_eq!(
        (status, code(&value)),
        (StatusCode::NOT_FOUND, "request_not_found")
    );

    let other = allsource_core::application::services::signing::Principal {
        client_id: REQUESTER.0.into(),
        thumbprint: REQUESTER.1.into(),
    };
    assert!(h.service.get_request("tenant-b", &other, &id).is_err());
    let (status, value) = h
        .call(
            READER,
            "GET",
            "/api/v1/signing/keys/{alias}",
            "/api/v1/signing/keys/missing",
            &Value::Null,
        )
        .await;
    assert_eq!(
        (status, code(&value)),
        (StatusCode::NOT_FOUND, "key_not_found")
    );
}

#[tokio::test]
async fn invariant_7_an_assertion_is_spent_once() {
    let h = provisioned().await;
    let payload = vector_payload();
    let body = serde_json::to_vec(&json!({"key_alias": "longhand-skills", "payload_digest": sha_hex(&payload),
        "payload_size": payload.len(), "purpose": "p", "subject": "s", "on_behalf_of": {"subject": "u", "kind": "human"}}))
    .unwrap();
    let token = h.caller_token(
        REQUESTER,
        "POST /api/v1/signing/requests",
        &body,
        None,
        None,
    );
    let (status, _) = h
        .send(
            "POST",
            "/api/v1/signing/requests",
            &body,
            Some((CALLER_HEADER, token.clone())),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, value) = h
        .send(
            "POST",
            "/api/v1/signing/requests",
            &body,
            Some((CALLER_HEADER, token.clone())),
        )
        .await;
    assert_eq!(
        (status, code(&value)),
        (StatusCode::FORBIDDEN, "assertion_replayed")
    );
}

#[tokio::test]
async fn reject_records_reason_and_approver() {
    let h = provisioned().await;
    let payload = vector_payload();
    let id = filed(&h, &payload).await;
    let (status, rejected) = h
        .call(
            APPROVER,
            "POST",
            "/api/v1/signing/requests/{id}/reject",
            &format!("/api/v1/signing/requests/{id}/reject"),
            &json!({"payload_digest": sha_hex(&payload), "reason": "wrong version", "approver": {"subject": "admin-1", "display": "Admin", "session_kind": "human"}}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{rejected}");
    assert_eq!(rejected["state"], "rejected");
    assert_eq!(rejected["reason"], "wrong version");
    assert!(rejected.get("signature").is_none());
}

#[tokio::test]
async fn filing_validates_its_fields() {
    let h = provisioned().await;
    let base = json!({"key_alias": "longhand-skills", "payload_digest": sha_hex(b"x"), "payload_size": 1,
        "purpose": "p", "subject": "s", "on_behalf_of": {"subject": "u", "kind": "agent"}});
    let cases = [
        ("payload_digest", json!("ABC"), "invalid_digest"),
        ("payload_size", json!(0), "invalid_payload_size"),
        (
            "payload_size",
            json!(4 * 1024 * 1024 + 1),
            "invalid_payload_size",
        ),
        ("purpose", json!(""), "invalid_label"),
        ("subject", json!("x".repeat(129)), "invalid_label"),
        (
            "on_behalf_of",
            json!({"subject": "u", "kind": "robot"}),
            "invalid_label",
        ),
        ("expires_in_seconds", json!(59), "invalid_expiry"),
        ("expires_in_seconds", json!(604_801), "invalid_expiry"),
        ("key_alias", json!("missing"), "key_not_found"),
    ];
    for (field, value, expected) in cases {
        let mut body = base.clone();
        body[field] = value;
        let (_, got) = h
            .call(
                REQUESTER,
                "POST",
                "/api/v1/signing/requests",
                "/api/v1/signing/requests",
                &body,
            )
            .await;
        assert_eq!(code(&got), expected, "{field}");
    }
}

#[tokio::test]
async fn list_pages_oldest_first() {
    let h = provisioned().await;
    for i in 0..5 {
        h.file(format!("p-{i}").as_bytes(), None).await;
        h.clock.advance(Duration::seconds(1));
    }
    let (_, first) = h
        .call(
            READER,
            "GET",
            "/api/v1/signing/requests",
            "/api/v1/signing/requests?limit=2",
            &Value::Null,
        )
        .await;
    let page = first["requests"].as_array().unwrap();
    assert_eq!(page.len(), 2);
    assert!(page[0]["requested_at"].as_str() < page[1]["requested_at"].as_str());
    let next = first["next"].as_str().unwrap();
    let (_, second) = h
        .call(
            READER,
            "GET",
            "/api/v1/signing/requests",
            &format!("/api/v1/signing/requests?limit=2&after={next}"),
            &Value::Null,
        )
        .await;
    assert_eq!(second["requests"].as_array().unwrap().len(), 2);
    assert_ne!(second["requests"][0]["request_id"], page[1]["request_id"]);
    let (_, bad) = h
        .call(
            READER,
            "GET",
            "/api/v1/signing/requests",
            "/api/v1/signing/requests?limit=101",
            &Value::Null,
        )
        .await;
    assert_eq!(code(&bad), "invalid_label");
}

#[tokio::test]
async fn lock_entries_do_not_outlive_their_writes() {
    let h = Arc::new(provisioned().await);
    let payload = vector_payload();
    for n in 0..20 {
        let bogus = format!("00000000-0000-4000-8000-{n:012}");
        let (status, _) = h.approve(APPROVER, &bogus, &payload).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    let id = filed(&h, &payload).await;
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let (h, id, payload) = (h.clone(), id.clone(), payload.clone());
        tasks.push(tokio::spawn(async move {
            h.approve(APPROVER, &id, &payload).await
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    assert_eq!(h.service.lock_entries(), 0);
}

#[tokio::test]
async fn a_client_swapped_to_approve_cannot_approve_its_own_request() {
    let h = provisioned().await;
    let payload = vector_payload();
    let id = filed(&h, &payload).await;

    let (status, body) = h
        .admin(
            "POST",
            "/api/v1/signing/admin/grants/revoke",
            &json!({"client_id": REQUESTER.0, "thumbprint": REQUESTER.1, "role": "request"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    h.grant(REQUESTER, "approve").await;

    let (status, body) = h.approve(REQUESTER, &id, &payload).await;
    assert_eq!(
        (status, code(&body)),
        (StatusCode::FORBIDDEN, "signing_role_required"),
        "{body}"
    );

    let (status, body) = h.approve(APPROVER, &id, &payload).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}
