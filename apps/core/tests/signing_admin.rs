//! Core admin routes for signing keys and grants: only a signing-admin
//! token reaches them, each token applies once, and grants keep request and
//! approve apart per client_id.

#[path = "signing_support/mod.rs"]
mod support;

use allsource_core::infrastructure::security::signing_tokens::ADMIN_HEADER;
use axum::http::StatusCode;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use support::{APPROVER, Harness, REQUESTER, sha_hex, vector};

const KEYS: &str = "/api/v1/signing/admin/keys";
const IMPORT: &str = "/api/v1/signing/admin/keys/import";
const GRANTS: &str = "/api/v1/signing/admin/grants";
const REVOKE: &str = "/api/v1/signing/admin/grants/revoke";

fn seed() -> String {
    STANDARD.encode(hex::decode(vector()["seed_hex"].as_str().unwrap()).unwrap())
}

#[tokio::test]
async fn create_import_disable_enable_and_list_keys() {
    let h = Harness::new();
    let (status, created) = h
        .admin("POST", KEYS, &json!({"alias": "fresh", "purpose": "p"}))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["origin"], "created");
    assert_eq!(created["created_by"], "decebal");

    let (status, imported) = h
        .admin(
            "POST",
            IMPORT,
            &json!({"alias": "longhand-skills", "purpose": "p", "seed": seed()}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(imported["origin"], "imported");
    assert_eq!(
        hex::encode(
            STANDARD
                .decode(imported["public_key"].as_str().unwrap())
                .unwrap()
        ),
        vector()["public_key_hex"].as_str().unwrap()
    );
    assert!(
        !imported.to_string().contains(&seed()),
        "the seed is never returned"
    );

    let (status, disabled) = h
        .admin(
            "POST",
            "/api/v1/signing/admin/keys/fresh/disable",
            &Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(disabled["status"], "disabled");
    let (_, enabled) = h
        .admin(
            "POST",
            "/api/v1/signing/admin/keys/fresh/enable",
            &Value::Null,
        )
        .await;
    assert_eq!(enabled["status"], "active");

    let (status, listed) = h.admin("GET", KEYS, &Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["keys"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn key_errors_carry_their_codes() {
    let h = Harness::new();
    h.admin("POST", KEYS, &json!({"alias": "a", "purpose": "p"}))
        .await;
    let cases = [
        (
            KEYS,
            json!({"alias": "a", "purpose": "p"}),
            StatusCode::CONFLICT,
            "alias_taken",
        ),
        (
            IMPORT,
            json!({"alias": "a", "purpose": "p", "seed": seed()}),
            StatusCode::CONFLICT,
            "alias_taken",
        ),
        (
            IMPORT,
            json!({"alias": "b", "purpose": "p", "seed": "c2hvcnQ="}),
            StatusCode::BAD_REQUEST,
            "invalid_seed",
        ),
        (
            KEYS,
            json!({"alias": "Bad Alias", "purpose": "p"}),
            StatusCode::BAD_REQUEST,
            "invalid_label",
        ),
        (
            KEYS,
            json!({"alias": "c", "purpose": ""}),
            StatusCode::BAD_REQUEST,
            "invalid_label",
        ),
    ];
    for (path, body, status, code) in cases {
        let (got, value) = h.admin("POST", path, &body).await;
        assert_eq!(
            (got, value["error"].as_str().unwrap()),
            (status, code),
            "{body}"
        );
    }
    let (got, value) = h
        .admin(
            "POST",
            "/api/v1/signing/admin/keys/missing/disable",
            &Value::Null,
        )
        .await;
    assert_eq!(
        (got, value["error"].as_str().unwrap()),
        (StatusCode::NOT_FOUND, "key_not_found")
    );
}

#[tokio::test]
async fn admin_routes_need_a_valid_signing_admin_token() {
    let h = Harness::new();
    let body = serde_json::to_vec(&json!({"alias": "a", "purpose": "p"})).unwrap();

    let (status, value) = h.send("POST", KEYS, &body, None).await;
    assert_eq!(
        (status, value["error"].as_str().unwrap()),
        (StatusCode::FORBIDDEN, "signing_admin_required")
    );

    let other_path = h.admin_token("POST", IMPORT, &body);
    let (status, _) = h
        .send("POST", KEYS, &body, Some((ADMIN_HEADER, other_path)))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let other_body = h.admin_token("POST", KEYS, b"{}");
    let (status, _) = h
        .send("POST", KEYS, &body, Some((ADMIN_HEADER, other_body)))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let token = h.admin_token("POST", KEYS, &body);
    let (status, _) = h
        .send("POST", KEYS, &body, Some((ADMIN_HEADER, token.clone())))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let replay = serde_json::to_vec(&json!({"alias": "a", "purpose": "p"})).unwrap();
    let (status, value) = h
        .send("POST", KEYS, &replay, Some((ADMIN_HEADER, token)))
        .await;
    assert_eq!(
        (status, value["error"].as_str().unwrap()),
        (StatusCode::FORBIDDEN, "signing_admin_required"),
        "a used jti is refused before the alias check"
    );
}

#[tokio::test]
async fn a_used_admin_jti_stays_refused_after_restart() {
    let h = Harness::new();
    let body = serde_json::to_vec(&json!({"alias": "a", "purpose": "p"})).unwrap();
    let token = h.admin_token("POST", KEYS, &body);
    let (status, _) = h
        .send("POST", KEYS, &body, Some((ADMIN_HEADER, token.clone())))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let h = h.restart();
    let body = serde_json::to_vec(&json!({"alias": "a", "purpose": "p"})).unwrap();
    let (status, value) = h
        .send("POST", KEYS, &body, Some((ADMIN_HEADER, token)))
        .await;
    assert_eq!(value["error"], "signing_admin_required", "{status}");
}

#[tokio::test]
async fn one_client_id_never_holds_both_request_and_approve() {
    let h = Harness::new();
    h.grant(REQUESTER, "request").await;
    let (status, value) = h
        .admin(
            "POST",
            GRANTS,
            &json!({"client_id": REQUESTER.0, "thumbprint": "rotated-key", "role": "approve"}),
        )
        .await;
    assert_eq!(
        (status, value["error"].as_str().unwrap()),
        (StatusCode::CONFLICT, "grant_conflict")
    );

    h.grant(APPROVER, "approve").await;
    let (status, _) = h
        .admin(
            "POST",
            GRANTS,
            &json!({"client_id": APPROVER.0, "thumbprint": APPROVER.1, "role": "request"}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, _) = h
        .admin(
            "POST",
            REVOKE,
            &json!({"client_id": APPROVER.0, "thumbprint": APPROVER.1, "role": "approve"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    h.grant(APPROVER, "request").await;

    let (_, listed) = h.admin("GET", GRANTS, &Value::Null).await;
    let roles: Vec<(String, String)> = listed["grants"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| {
            (
                g["client_id"].as_str().unwrap().into(),
                g["role"].as_str().unwrap().into(),
            )
        })
        .collect();
    assert_eq!(roles.len(), 2, "{roles:?}");
    assert!(roles.contains(&(APPROVER.0.into(), "request".into())));

    let (status, value) = h
        .admin(
            "POST",
            GRANTS,
            &json!({"client_id": "x", "thumbprint": "t", "role": "owner"}),
        )
        .await;
    assert_eq!(
        (status, value["error"].as_str().unwrap()),
        (StatusCode::BAD_REQUEST, "invalid_label")
    );
}

#[tokio::test]
async fn grants_survive_a_restart() {
    let h = Harness::new();
    h.grant(REQUESTER, "request").await;
    h.grant(APPROVER, "approve").await;
    let h = h.restart();
    let (_, listed) = h.admin("GET", GRANTS, &Value::Null).await;
    assert_eq!(listed["grants"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn concurrent_grants_keep_the_separation() {
    let h = std::sync::Arc::new(Harness::new());
    let mut tasks = Vec::new();
    for (i, role) in ["request", "approve"].iter().cycle().take(10).enumerate() {
        let h = h.clone();
        let role = role.to_string();
        tasks.push(tokio::spawn(async move {
            h.admin(
                "POST",
                GRANTS,
                &json!({"client_id": "same-client", "thumbprint": format!("t{i}"), "role": role}),
            )
            .await
            .0
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    let (_, listed) = h.admin("GET", GRANTS, &Value::Null).await;
    let roles: std::collections::HashSet<String> = listed["grants"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["role"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(roles.len(), 1, "one client_id ended with {roles:?}");
}

#[tokio::test]
async fn concurrent_imports_of_one_alias_create_one_key() {
    let h = std::sync::Arc::new(Harness::new());
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let h = h.clone();
        tasks.push(tokio::spawn(async move {
            h.admin(
                "POST",
                IMPORT,
                &json!({"alias": "same", "purpose": "p", "seed": seed()}),
            )
            .await
            .0
        }));
    }
    let mut created = 0;
    for task in tasks {
        if task.await.unwrap() == StatusCode::CREATED {
            created += 1;
        }
    }
    assert_eq!(created, 1);
    let _ = sha_hex(b"");
}

#[tokio::test]
async fn concurrent_replays_of_one_admin_token_land_once() {
    let h = std::sync::Arc::new(Harness::new());
    let body =
        serde_json::to_vec(&json!({"client_id": "c", "thumbprint": "t", "role": "read"})).unwrap();
    let token = h.admin_token("POST", GRANTS, &body);
    let mut tasks = Vec::new();
    for _ in 0..6 {
        let (h, token) = (h.clone(), token.clone());
        let body = body.clone();
        tasks.push(tokio::spawn(async move {
            h.send("POST", GRANTS, &body, Some((ADMIN_HEADER, token)))
                .await
                .0
        }));
    }
    let mut created = 0;
    for task in tasks {
        if task.await.unwrap() == StatusCode::CREATED {
            created += 1;
        }
    }
    assert_eq!(created, 1);
}

#[tokio::test]
async fn an_admin_token_that_changed_nothing_cannot_apply_later() {
    let h = Harness::new();
    let absent = serde_json::to_vec(
        &json!({"client_id": APPROVER.0, "thumbprint": APPROVER.1, "role": "approve"}),
    )
    .unwrap();
    let no_op = h.admin_token("POST", REVOKE, &absent);
    let (status, _) = h
        .send("POST", REVOKE, &absent, Some((ADMIN_HEADER, no_op.clone())))
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "revoking a grant not held is a no-op"
    );

    h.grant(REQUESTER, "request").await;
    let conflicting = serde_json::to_vec(
        &json!({"client_id": REQUESTER.0, "thumbprint": REQUESTER.1, "role": "approve"}),
    )
    .unwrap();
    let refused = h.admin_token("POST", GRANTS, &conflicting);
    let (status, _) = h
        .send(
            "POST",
            GRANTS,
            &conflicting,
            Some((ADMIN_HEADER, refused.clone())),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Change the state each token was ignored or refused against.
    h.grant(APPROVER, "approve").await;
    let (status, _) = h
        .admin(
            "POST",
            REVOKE,
            &json!({"client_id": REQUESTER.0, "thumbprint": REQUESTER.1, "role": "request"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let h = h.restart();
    let (_, value) = h
        .send("POST", REVOKE, &absent, Some((ADMIN_HEADER, no_op)))
        .await;
    assert_eq!(
        value["error"], "signing_admin_required",
        "no-op token replayed"
    );
    let (_, value) = h
        .send("POST", GRANTS, &conflicting, Some((ADMIN_HEADER, refused)))
        .await;
    assert_eq!(
        value["error"], "signing_admin_required",
        "refused token replayed"
    );

    let (_, listed) = h.admin("GET", GRANTS, &Value::Null).await;
    let roles: Vec<(&str, &str)> = listed["grants"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| {
            (
                g["client_id"].as_str().unwrap(),
                g["role"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(roles, vec![(APPROVER.0, "approve")]);
}
