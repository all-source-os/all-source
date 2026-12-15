//! Read budgets and the no-silent-partial rule. The in-memory Core below matches
//! the way Core matches: literal payload keys, exact values, newest first under
//! `order=desc`, paged by `offset` and `limit`. Each test counts the requests a
//! public read sends, so a read that scans more than it must fails here.

use better_auth_allsource::{AllsourceAuthAdapter, EmailBackfill};
use better_auth_core::{
    adapters::traits::{AccountOps, OrganizationOps, SessionOps, UserOps, VerificationOps},
    error::AuthError,
    types::{
        CreateAccount, CreateOrganization, CreateSession, CreateUser, CreateVerification,
        ListUsersParams, UpdateOrganization, UpdateUser,
    },
};
use chrono::{Duration as ChronoDuration, TimeZone, Utc};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};

type Store = Arc<Mutex<Vec<Value>>>;
type Targets = Arc<Mutex<Vec<String>>>;

/// Largest page the mock returns; Core clamps a read the same way.
const MAX_PAGE: usize = 1000;

/// A write that lands on `entity` just before the next conditional append is
/// judged, as a concurrent writer's would.
type Racer = Arc<Mutex<Option<(String, Value)>>>;

struct Fixture {
    adapter: AllsourceAuthAdapter,
    targets: Targets,
    store: Store,
    url: String,
    racer: Racer,
}

impl Fixture {
    /// Number of read requests sent so far.
    fn reads(&self) -> usize {
        self.targets.lock().unwrap().len()
    }

    /// The read requests sent after the first `from` of them.
    fn reads_since(&self, from: usize) -> Vec<String> {
        self.targets.lock().unwrap()[from..].to_vec()
    }
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap();
                out.push(u8::from_str_radix(hex, 16).unwrap());
                i += 2;
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8(out).unwrap()
}

fn query_param(target: &str, key: &str) -> Option<String> {
    target
        .split_once('?')?
        .1
        .split('&')
        .find_map(|pair| pair.strip_prefix(&format!("{key}=")))
        .map(percent_decode)
}

/// The `payload_filter` a read carried, decoded.
fn filter_of(target: &str) -> Option<Value> {
    query_param(target, "payload_filter").map(|raw| serde_json::from_str(&raw).unwrap())
}

fn http_response(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// Serves each connection's request through `respond`, one connection at a time.
/// `respond` gets the request line's target and the body.
async fn serve(respond: impl Fn(&str, &str) -> String + Send + Sync + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let (read_half, mut write_half) = stream.into_split();
            let mut reader = BufReader::new(read_half);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let mut length = 0;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).await.unwrap();
                if header == "\r\n" || header.is_empty() {
                    break;
                }
                if let Some((name, value)) = header.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap();
                    }
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).await.unwrap();
            let target = line.split_whitespace().nth(1).unwrap_or("").to_string();
            let response = respond(&target, &String::from_utf8(body).unwrap());
            write_half.write_all(response.as_bytes()).await.unwrap();
            write_half.shutdown().await.ok();
        }
    });
    format!("http://{addr}")
}

fn record(
    events: &mut Vec<Value>,
    entity_id: &str,
    event_type: &str,
    payload: Value,
    version: usize,
) {
    let n = events.len() + 1;
    events.push(json!({
        "id": format!("00000000-0000-0000-0000-{n:012}"),
        "event_type": event_type,
        "entity_id": entity_id,
        "payload": payload,
        "timestamp": Utc.with_ymd_and_hms(2026, 10, 1, 0, 0, 0).unwrap()
            + ChronoDuration::minutes(n as i64),
        "version": version,
    }));
}

/// The page of `events` a query target asks for, filtered as Core filters it.
fn page_of(events: &[Value], target: &str) -> Vec<Value> {
    let prefix = query_param(target, "event_type_prefix").unwrap_or_default();
    let entity = query_param(target, "entity_id");
    let filter = filter_of(target);
    let limit = query_param(target, "limit")
        .and_then(|l| l.parse::<usize>().ok())
        .unwrap_or(MAX_PAGE)
        .min(MAX_PAGE);
    let offset = query_param(target, "offset")
        .and_then(|o| o.parse::<usize>().ok())
        .unwrap_or(0);
    let mut matched: Vec<Value> = events
        .iter()
        .filter(|e| e["event_type"].as_str().unwrap_or("").starts_with(&prefix))
        .filter(|e| {
            entity
                .as_deref()
                .is_none_or(|id| e["entity_id"].as_str() == Some(id))
        })
        .filter(|e| {
            filter.as_ref().is_none_or(|f| {
                f.as_object()
                    .unwrap()
                    .iter()
                    .all(|(key, want)| e["payload"].get(key) == Some(want))
            })
        })
        .cloned()
        .collect();
    if query_param(target, "order").as_deref() == Some("desc") {
        matched.reverse();
    }
    matched.into_iter().skip(offset).take(limit).collect()
}

/// An in-memory Core that records every read target it is sent.
/// Core's conditional append: refused with 409 unless `expected_version` is the
/// entity's head. A racer, when set, lands first.
async fn core() -> Fixture {
    let store: Store = Arc::new(Mutex::new(Vec::new()));
    let targets: Targets = Arc::new(Mutex::new(Vec::new()));
    let racer: Racer = Arc::new(Mutex::new(None));
    let (log, read_log, race) = (store.clone(), targets.clone(), racer.clone());
    let url = serve(move |target, body| {
        let mut events = log.lock().unwrap();
        if !target.contains("/events/query") {
            let body: Value = serde_json::from_str(body).unwrap();
            let entity = body["entity_id"].as_str().unwrap().to_string();
            if body.get("expected_version").is_some() {
                if let Some((id, payload)) = race.lock().unwrap().take() {
                    let head = head_of(&events, &id);
                    record(&mut events, &id, "auth.user.updated", payload, head + 1);
                }
            }
            let head = head_of(&events, &entity);
            if let Some(expected) = body.get("expected_version").and_then(Value::as_u64) {
                if expected != head as u64 {
                    return http_response("409 Conflict", r#"{"error":"version conflict"}"#);
                }
            }
            let version = head + 1;
            record(
                &mut events,
                &entity,
                body["event_type"].as_str().unwrap(),
                body["payload"].clone(),
                version,
            );
            return http_response("200 OK", &json!({ "version": version }).to_string());
        }
        read_log.lock().unwrap().push(target.to_string());
        let page = page_of(&events, target);
        http_response("200 OK", &json!({ "events": page }).to_string())
    })
    .await;
    Fixture {
        adapter: AllsourceAuthAdapter::new(&url, &url, "test-key"),
        targets,
        store,
        url,
        racer,
    }
}

/// Events already stored under `entity`, which is its head version.
fn head_of(events: &[Value], entity: &str) -> usize {
    events
        .iter()
        .filter(|e| e["entity_id"].as_str() == Some(entity))
        .count()
}

/// A Core that answers every read with the same canned events.
async fn canned(events: Vec<Value>) -> AllsourceAuthAdapter {
    let body = json!({ "events": events }).to_string();
    let url = serve(move |_, _| http_response("200 OK", &body)).await;
    AllsourceAuthAdapter::new(&url, &url, "test-key")
}

fn user(id: &str, email: &str, username: &str) -> CreateUser {
    CreateUser {
        id: Some(id.into()),
        email: Some(email.into()),
        name: None,
        image: None,
        email_verified: None,
        password: None,
        username: Some(username.into()),
        display_username: None,
        role: None,
        metadata: None,
    }
}

fn bare_user(id: &str) -> CreateUser {
    CreateUser {
        id: Some(id.into()),
        email: None,
        name: None,
        image: None,
        email_verified: None,
        password: None,
        username: None,
        display_username: None,
        role: None,
        metadata: None,
    }
}

fn new_email(email: &str) -> UpdateUser {
    UpdateUser {
        email: Some(email.into()),
        name: None,
        image: None,
        email_verified: None,
        username: None,
        display_username: None,
        role: None,
        banned: None,
        ban_reason: None,
        ban_expires: None,
        two_factor_enabled: None,
        metadata: None,
    }
}

fn session(user_id: &str) -> CreateSession {
    CreateSession {
        user_id: user_id.into(),
        expires_at: Utc::now() + ChronoDuration::days(1),
        ip_address: None,
        user_agent: None,
        impersonated_by: None,
        active_organization_id: None,
    }
}

fn account(user_id: &str, provider_id: &str, account_id: &str) -> CreateAccount {
    CreateAccount {
        user_id: user_id.into(),
        account_id: account_id.into(),
        provider_id: provider_id.into(),
        access_token: None,
        refresh_token: None,
        id_token: None,
        access_token_expires_at: None,
        refresh_token_expires_at: None,
        scope: None,
        password: None,
    }
}

fn verification(identifier: &str, value: &str) -> CreateVerification {
    CreateVerification {
        identifier: identifier.into(),
        value: value.into(),
        expires_at: Utc::now() + ChronoDuration::hours(1),
    }
}

// ── Email and username: one filtered read over the whole user type ──

#[tokio::test]
async fn email_lookup_is_one_filtered_read_plus_its_candidate() {
    let fx = core().await;
    for n in 0..30 {
        fx.adapter
            .create_user(user(
                &format!("u{n}"),
                &format!("u{n}@x.com"),
                &format!("name{n}"),
            ))
            .await
            .unwrap();
    }
    fx.adapter
        .create_user(user("t", "t@x.com", "tee"))
        .await
        .unwrap();

    let from = fx.reads();
    let got = fx.adapter.get_user_by_email("t@x.com").await.unwrap();
    assert_eq!(got.map(|u| u.id).as_deref(), Some("t"));

    let reads = fx.reads_since(from);
    assert_eq!(
        reads.len(),
        3,
        "normalized filtered read and its candidate, then the exact-case legacy read, which finds the same user without a second entity read: {reads:?}"
    );
    assert_eq!(
        query_param(&reads[0], "event_type_prefix").as_deref(),
        Some("auth.user.")
    );
    assert_eq!(
        filter_of(&reads[0]),
        Some(json!({ "emailNormalized": "t@x.com" }))
    );
    assert_eq!(
        query_param(&reads[1], "entity_id").as_deref(),
        Some("auth-user:t")
    );
    assert_eq!(filter_of(&reads[2]), Some(json!({ "email": "t@x.com" })));
}

#[tokio::test]
async fn email_lookup_ignores_case_for_a_user_stored_in_mixed_case() {
    let fx = core().await;
    fx.adapter
        .create_user(user("m", "Maya@X.com", "maya"))
        .await
        .unwrap();
    for typed in ["Maya@X.com", "maya@x.com", "MAYA@x.com", " maya@x.com "] {
        let got = fx.adapter.get_user_by_email(typed).await.unwrap();
        assert_eq!(
            got.map(|u| u.id).as_deref(),
            Some("m"),
            "lookup of {typed:?}"
        );
    }
}

#[tokio::test]
async fn create_user_conflicts_on_an_email_that_differs_only_in_case() {
    let fx = core().await;
    fx.adapter
        .create_user(user("m", "Maya@X.com", "maya"))
        .await
        .unwrap();
    let err = fx
        .adapter
        .create_user(user("m2", "maya@x.com", "maya2"))
        .await
        .expect_err("a case variant of a taken email must conflict");
    assert!(err.to_string().contains("Email already exists"), "{err}");
}

#[tokio::test]
async fn email_miss_is_two_filtered_reads_and_never_a_scan() {
    let fx = core().await;
    for n in 0..30 {
        fx.adapter
            .create_user(user(
                &format!("u{n}"),
                &format!("u{n}@x.com"),
                &format!("name{n}"),
            ))
            .await
            .unwrap();
    }

    let from = fx.reads();
    assert!(fx
        .adapter
        .get_user_by_email("nobody@x.com")
        .await
        .unwrap()
        .is_none());

    let reads = fx.reads_since(from);
    assert_eq!(
        reads.len(),
        2,
        "normalized read and exact legacy read, no candidates: {reads:?}"
    );
    for read in &reads {
        assert!(filter_of(read).is_some(), "unfiltered read: {read}");
        assert!(query_param(read, "entity_id").is_none(), "{read}");
    }
}

#[tokio::test]
async fn email_set_by_update_is_found_and_the_old_address_is_not() {
    let fx = core().await;
    fx.adapter.create_user(bare_user("t")).await.unwrap();
    fx.adapter
        .update_user("t", new_email("old@x.com"))
        .await
        .unwrap();
    fx.adapter
        .update_user("t", new_email("new@x.com"))
        .await
        .unwrap();

    assert_eq!(
        fx.adapter
            .get_user_by_email("new@x.com")
            .await
            .unwrap()
            .and_then(|u| u.email)
            .as_deref(),
        Some("new@x.com")
    );

    let from = fx.reads();
    assert!(fx
        .adapter
        .get_user_by_email("old@x.com")
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        fx.reads_since(from).len(),
        3,
        "normalized read matches the old update, its entity read rejects it; the legacy read's candidate was already rejected, so it costs no entity read"
    );
}

#[tokio::test]
async fn of_two_users_sharing_an_email_the_oldest_wins() {
    let fx = core().await;
    fx.adapter.create_user(bare_user("u1")).await.unwrap();
    fx.adapter
        .create_user(user("u2", "c@d.com", "second"))
        .await
        .unwrap();
    // The adapter refuses a second holder of an email, so the duplicates are
    // written straight into the store, as data from before that check would be.
    for id in ["u2", "u1"] {
        let entity = format!("auth-user:{id}");
        let mut payload = latest_payload(&fx.store, &entity);
        payload["email"] = json!("a@b.com");
        payload["emailNormalized"] = json!("a@b.com");
        record(
            &mut fx.store.lock().unwrap(),
            &entity,
            "auth.user.updated",
            payload,
            2,
        );
    }

    let got = fx
        .adapter
        .get_user_by_email("a@b.com")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.id, "u1", "must converge on the oldest user");
}

#[tokio::test]
async fn username_lookup_is_one_filtered_read_plus_its_candidate() {
    let fx = core().await;
    for n in 0..30 {
        fx.adapter
            .create_user(user(
                &format!("u{n}"),
                &format!("u{n}@x.com"),
                &format!("name{n}"),
            ))
            .await
            .unwrap();
    }
    let from = fx.reads();
    let got = fx.adapter.get_user_by_username("name7").await.unwrap();
    assert_eq!(got.map(|u| u.id).as_deref(), Some("u7"));

    let reads = fx.reads_since(from);
    assert_eq!(reads.len(), 2, "{reads:?}");
    assert_eq!(filter_of(&reads[0]), Some(json!({ "username": "name7" })));
}

#[tokio::test]
async fn create_user_checks_email_and_username_with_one_filtered_read_each() {
    let fx = core().await;
    for n in 0..5 {
        fx.adapter
            .create_user(user(
                &format!("u{n}"),
                &format!("u{n}@x.com"),
                &format!("name{n}"),
            ))
            .await
            .unwrap();
    }
    let from = fx.reads();
    fx.adapter
        .create_user(user("n", "n@x.com", "nn"))
        .await
        .unwrap();

    let reads = fx.reads_since(from);
    assert_eq!(
        reads.len(),
        3,
        "normalized and legacy email reads, one username read: {reads:?}"
    );
    assert_eq!(
        filter_of(&reads[0]),
        Some(json!({ "emailNormalized": "n@x.com" }))
    );
    assert_eq!(filter_of(&reads[1]), Some(json!({ "email": "n@x.com" })));
    assert_eq!(filter_of(&reads[2]), Some(json!({ "username": "nn" })));
}

#[tokio::test]
async fn list_users_stays_a_paged_scan_with_no_filter() {
    let fx = core().await;
    for n in 0..3 {
        fx.adapter
            .create_user(user(
                &format!("u{n}"),
                &format!("u{n}@x.com"),
                &format!("name{n}"),
            ))
            .await
            .unwrap();
    }
    let from = fx.reads();
    let (listed, total) = fx
        .adapter
        .list_users(ListUsersParams::default())
        .await
        .unwrap();
    assert_eq!((listed.len(), total), (3, 3));
    let reads = fx.reads_since(from);
    assert_eq!(reads.len(), 1, "{reads:?}");
    assert!(
        filter_of(&reads[0]).is_none(),
        "list reads every user: {reads:?}"
    );
}

// ── Sessions and accounts: one filtered read by userId, then candidates ──

#[tokio::test]
async fn session_listing_is_one_filtered_read_then_one_entity_read_per_session() {
    let fx = core().await;
    for _ in 0..3 {
        fx.adapter.create_session(session("u1")).await.unwrap();
    }
    for _ in 0..2 {
        fx.adapter.create_session(session("u2")).await.unwrap();
    }
    let from = fx.reads();
    let sessions = fx.adapter.get_user_sessions("u1").await.unwrap();
    assert_eq!(sessions.len(), 3);
    assert!(sessions.iter().all(|s| s.user_id == "u1"));

    let reads = fx.reads_since(from);
    assert_eq!(reads.len(), 1 + 3, "{reads:?}");
    assert_eq!(
        query_param(&reads[0], "event_type_prefix").as_deref(),
        Some("auth.session.")
    );
    assert_eq!(filter_of(&reads[0]), Some(json!({ "userId": "u1" })));
    assert!(reads[1..]
        .iter()
        .all(|r| query_param(r, "entity_id").is_some()));
}

#[tokio::test]
async fn account_listing_is_one_filtered_read_then_one_entity_read_per_account() {
    let fx = core().await;
    fx.adapter
        .create_account(account("u1", "github", "gh1"))
        .await
        .unwrap();
    fx.adapter
        .create_account(account("u1", "google", "g1"))
        .await
        .unwrap();
    fx.adapter
        .create_account(account("u2", "github", "gh2"))
        .await
        .unwrap();

    let from = fx.reads();
    let accounts = fx.adapter.get_user_accounts("u1").await.unwrap();
    assert_eq!(accounts.len(), 2);

    let reads = fx.reads_since(from);
    assert_eq!(reads.len(), 1 + 2, "{reads:?}");
    assert_eq!(
        query_param(&reads[0], "event_type_prefix").as_deref(),
        Some("auth.account.")
    );
    assert_eq!(filter_of(&reads[0]), Some(json!({ "userId": "u1" })));
}

#[tokio::test]
async fn account_lookup_is_one_filtered_read_then_its_candidate() {
    let fx = core().await;
    fx.adapter
        .create_account(account("u1", "github", "gh1"))
        .await
        .unwrap();
    fx.adapter
        .create_account(account("u2", "github", "gh2"))
        .await
        .unwrap();

    let from = fx.reads();
    let got = fx.adapter.get_account("github", "gh1").await.unwrap();
    assert_eq!(got.map(|a| a.user_id).as_deref(), Some("u1"));
    assert_eq!(fx.reads_since(from).len(), 2);
}

// ── Mutable keys: a renamed organisation is found under its new slug only ──

#[tokio::test]
async fn renamed_org_is_found_by_new_slug_and_not_by_old() {
    let fx = core().await;
    fx.adapter
        .create_organization(CreateOrganization {
            id: Some("o1".into()),
            name: "Org".into(),
            slug: "old".into(),
            logo: None,
            metadata: None,
        })
        .await
        .unwrap();
    fx.adapter
        .update_organization(
            "o1",
            UpdateOrganization {
                name: None,
                slug: Some("new".into()),
                logo: None,
                metadata: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(
        fx.adapter
            .get_organization_by_slug("new")
            .await
            .unwrap()
            .map(|o| o.id)
            .as_deref(),
        Some("o1"),
        "the renamed slug must resolve"
    );
    assert!(fx
        .adapter
        .get_organization_by_slug("old")
        .await
        .unwrap()
        .is_none());

    let clash = fx
        .adapter
        .create_organization(CreateOrganization {
            id: None,
            name: "Other".into(),
            slug: "new".into(),
            logo: None,
            metadata: None,
        })
        .await;
    assert!(
        clash.is_err(),
        "a new org cannot take a slug a live org holds"
    );
}

// ── Caller-supplied ids: the `auth-<kind>:` prefix is reserved ──

#[tokio::test]
async fn a_user_id_that_collides_with_a_stream_id_is_refused() {
    let fx = core().await;
    fx.adapter.create_user(bare_user("x")).await.unwrap();

    assert!(
        fx.adapter
            .create_user(bare_user("auth-user:x"))
            .await
            .is_err(),
        "auth-user:x would group with user x under query_all"
    );
    let (_, total) = fx
        .adapter
        .list_users(ListUsersParams::default())
        .await
        .unwrap();
    assert_eq!(total, 1, "the refused user must not be written");
    assert!(fx.adapter.get_user_by_id("x").await.unwrap().is_some());
}

#[tokio::test]
async fn an_org_id_that_collides_with_a_stream_id_is_refused() {
    let fx = core().await;
    let input = |id: &str| CreateOrganization {
        id: Some(id.into()),
        name: "Org".into(),
        slug: format!("slug-{id}").replace(':', "-"),
        logo: None,
        metadata: None,
    };
    assert!(fx
        .adapter
        .create_organization(input("auth-org:o"))
        .await
        .is_err());
    assert!(fx.adapter.create_organization(input("o")).await.is_ok());
}

// ── Candidate windows: the newest matches may all be dead ──

#[tokio::test]
async fn a_live_verification_older_than_sixteen_dead_matches_is_still_found() {
    let fx = core().await;
    fx.adapter
        .create_verification(verification("id@x", "v0"))
        .await
        .unwrap();
    for n in 1..=8 {
        let value = format!("v{n}");
        fx.adapter
            .create_verification(verification("id@x", &value))
            .await
            .unwrap();
        assert!(fx
            .adapter
            .consume_verification("id@x", &value)
            .await
            .unwrap()
            .is_some());
    }
    let found = fx
        .adapter
        .get_verification_by_identifier("id@x")
        .await
        .unwrap();
    assert_eq!(found.map(|v| v.value).as_deref(), Some("v0"));
    assert!(fx
        .adapter
        .consume_verification("id@x", "v0")
        .await
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn a_live_account_older_than_sixteen_deleted_ones_is_still_found() {
    let fx = core().await;
    let live = fx
        .adapter
        .create_account(account("u1", "github", "gh1"))
        .await
        .unwrap();
    for _ in 0..16 {
        let dead = fx
            .adapter
            .create_account(account("u1", "github", "gh1"))
            .await
            .unwrap();
        fx.adapter.delete_account(&dead.id).await.unwrap();
    }
    let got = fx.adapter.get_account("github", "gh1").await.unwrap();
    assert_eq!(got.map(|a| a.id).as_deref(), Some(live.id.as_str()));
}

// ── No silent partial results ──

/// A user payload Core would hold for `id`, with every field the adapter reads.
fn user_payload(id: &str, email: &str) -> Value {
    json!({
        "id": id,
        "email": email,
        "name": null,
        "image": null,
        "emailVerified": false,
        "createdAt": "2026-01-01T00:00:00Z",
        "updatedAt": "2026-01-01T00:00:00Z",
        "username": null,
        "displayUsername": null,
        "twoFactorEnabled": false,
        "role": null,
        "banned": false,
        "banReason": null,
        "banExpires": null,
        "metadata": null
    })
}

#[tokio::test]
async fn an_entity_read_that_fills_its_history_cap_is_an_error() {
    let events: Vec<Value> = (0..1000)
        .map(|n| json!({ "payload": user_payload("u1", &format!("e{n}@x.com")), "version": n + 1 }))
        .collect();
    let adapter = canned(events).await;
    assert!(
        adapter.get_user_by_id("u1").await.is_err(),
        "a 1000-event history with no head in view must not resolve to a partial state"
    );
}

#[tokio::test]
async fn a_list_that_reaches_the_page_cap_is_an_error_not_a_prefix() {
    let events: Vec<Value> = (0..200)
        .map(|n| json!({ "payload": user_payload(&format!("u{n}"), &format!("u{n}@x.com")) }))
        .collect();
    let adapter = canned(events).await;
    assert!(
        adapter
            .list_users(ListUsersParams::default())
            .await
            .is_err(),
        "a read that stops at its cap must say so"
    );
}

// ── Legacy users and the backfill ──

/// The newest stored payload under `entity`.
fn latest_payload(store: &Store, entity: &str) -> Value {
    store
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find(|e| e["entity_id"].as_str() == Some(entity))
        .map(|e| e["payload"].clone())
        .unwrap()
}

/// Removes `emailNormalized` from every stored event: the shape a store written
/// before the field existed has.
fn strip_normalized(store: &Store) {
    for event in store.lock().unwrap().iter_mut() {
        if let Some(obj) = event["payload"].as_object_mut() {
            obj.remove("emailNormalized");
        }
    }
}

async fn legacy(users: &[(&str, &str)]) -> Fixture {
    let fx = core().await;
    for (id, email) in users {
        fx.adapter
            .create_user(user(id, email, &format!("n-{id}")))
            .await
            .unwrap();
    }
    strip_normalized(&fx.store);
    fx
}

#[tokio::test]
async fn a_legacy_user_is_found_by_its_exact_address_before_the_backfill() {
    let fx = legacy(&[("lo", "lo@x.com"), ("mx", "Maya@X.com")]).await;
    assert_eq!(
        fx.adapter
            .get_user_by_email("lo@x.com")
            .await
            .unwrap()
            .map(|u| u.id)
            .as_deref(),
        Some("lo")
    );
    assert!(
        fx.adapter
            .get_user_by_email("LO@x.com")
            .await
            .unwrap()
            .is_none(),
        "a mixed-case lookup reads only its typed address before the backfill, so a lowercase legacy user is reached by its lowercase form"
    );
    assert_eq!(
        fx.adapter
            .get_user_by_email("Maya@X.com")
            .await
            .unwrap()
            .map(|u| u.id)
            .as_deref(),
        Some("mx")
    );
    assert!(
        fx.adapter
            .get_user_by_email("maya@x.com")
            .await
            .unwrap()
            .is_none(),
        "a mixed-case legacy user is reachable by case-variants only after the backfill"
    );
}

#[tokio::test]
async fn backfill_gives_legacy_users_the_field_and_a_rerun_changes_nothing() {
    let fx = legacy(&[("a", "Maya@X.com"), ("b", "bo@x.com")]).await;
    fx.adapter.create_user(bare_user("c")).await.unwrap();

    let first = fx.adapter.backfill_normalized_emails().await.unwrap();
    assert_eq!(
        first,
        EmailBackfill {
            scanned: 3,
            already_normalized: 0,
            without_email: 1,
            backfilled: 2,
            gone: 0,
        }
    );
    assert_eq!(
        latest_payload(&fx.store, "auth-user:a")["emailNormalized"],
        json!("maya@x.com")
    );
    assert!(
        latest_payload(&fx.store, "auth-user:c")
            .get("emailNormalized")
            .is_none(),
        "a user without an email carries no normalized field"
    );

    let again = fx.adapter.backfill_normalized_emails().await.unwrap();
    assert_eq!(
        again,
        EmailBackfill {
            scanned: 3,
            already_normalized: 2,
            without_email: 1,
            backfilled: 0,
            gone: 0,
        }
    );

    for typed in ["maya@x.com", "MAYA@X.COM"] {
        assert_eq!(
            fx.adapter
                .get_user_by_email(typed)
                .await
                .unwrap()
                .map(|u| u.id)
                .as_deref(),
            Some("a"),
            "after the backfill, {typed:?} finds the mixed-case user"
        );
    }
}

#[tokio::test]
async fn two_backfills_at_once_backfill_each_user_exactly_once() {
    let fx = legacy(&[("a", "a@x.com"), ("b", "B@x.com"), ("c", "c@x.com")]).await;
    let second = AllsourceAuthAdapter::new(&fx.url, &fx.url, "test-key");
    let (one, two) = tokio::join!(
        fx.adapter.backfill_normalized_emails(),
        second.backfill_normalized_emails()
    );
    let (one, two) = (one.unwrap(), two.unwrap());
    assert_eq!(
        one.backfilled + two.backfilled,
        3,
        "each user is appended once, by whichever run wins its append: {one:?} {two:?}"
    );
    assert_eq!(
        fx.adapter
            .get_user_by_email("b@x.com")
            .await
            .unwrap()
            .map(|u| u.id)
            .as_deref(),
        Some("b")
    );
}

#[tokio::test]
async fn a_backfill_that_loses_its_append_rereads_and_keeps_the_newer_email() {
    let fx = legacy(&[("r", "old@x.com")]).await;
    let mut newer = latest_payload(&fx.store, "auth-user:r");
    newer["email"] = json!("new@x.com");
    *fx.racer.lock().unwrap() = Some(("auth-user:r".into(), newer));

    let report = fx.adapter.backfill_normalized_emails().await.unwrap();
    assert_eq!(report.backfilled, 1, "{report:?}");
    assert_eq!(
        latest_payload(&fx.store, "auth-user:r")["email"],
        json!("new@x.com"),
        "the backfill must not write back the email it read before the race"
    );
    assert_eq!(
        fx.adapter
            .get_user_by_email("new@x.com")
            .await
            .unwrap()
            .map(|u| u.id)
            .as_deref(),
        Some("r")
    );
    assert!(fx
        .adapter
        .get_user_by_email("old@x.com")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn a_mixed_case_email_miss_is_two_filtered_reads() {
    let fx = core().await;
    for n in 0..30 {
        fx.adapter
            .create_user(user(
                &format!("u{n}"),
                &format!("u{n}@x.com"),
                &format!("name{n}"),
            ))
            .await
            .unwrap();
    }

    let from = fx.reads();
    assert!(fx
        .adapter
        .get_user_by_email("Nobody@X.com")
        .await
        .unwrap()
        .is_none());

    let reads = fx.reads_since(from);
    assert_eq!(reads.len(), 2, "{reads:?}");
    assert_eq!(
        filter_of(&reads[0]),
        Some(json!({ "emailNormalized": "nobody@x.com" }))
    );
    assert_eq!(
        filter_of(&reads[1]),
        Some(json!({ "email": "Nobody@X.com" }))
    );
}

#[tokio::test]
async fn a_mixed_case_email_hit_reads_its_candidate_once() {
    let fx = core().await;
    fx.adapter
        .create_user(user("m", "Maya@X.com", "maya"))
        .await
        .unwrap();

    let from = fx.reads();
    let got = fx.adapter.get_user_by_email("Maya@X.com").await.unwrap();
    assert_eq!(got.map(|u| u.id).as_deref(), Some("m"));

    let reads = fx.reads_since(from);
    assert_eq!(
        reads.len(),
        3,
        "normalized read, its candidate's entity read, then the exact-case read, which finds the same user without a second entity read: {reads:?}"
    );
    assert_eq!(
        filter_of(&reads[0]),
        Some(json!({ "emailNormalized": "maya@x.com" }))
    );
    assert_eq!(
        query_param(&reads[1], "entity_id").as_deref(),
        Some("auth-user:m")
    );
    assert_eq!(filter_of(&reads[2]), Some(json!({ "email": "Maya@X.com" })));
}

// ── Live entities that fail to decode are errors, not gaps ──

/// A live user payload whose `createdAt` is not a timestamp, so it cannot decode.
fn malformed_user(id: &str, email: &str) -> Value {
    let mut payload = user_payload(id, email);
    payload["createdAt"] = json!("not a timestamp");
    payload["emailNormalized"] = json!(email.to_lowercase());
    payload
}

#[tokio::test]
async fn a_live_user_that_fails_to_decode_fails_the_list_and_the_lookup() {
    let fx = core().await;
    fx.adapter
        .create_user(user("ok", "ok@x.com", "okay"))
        .await
        .unwrap();
    record(
        &mut fx.store.lock().unwrap(),
        "auth-user:bad",
        "auth.user.created",
        malformed_user("bad", "bad@x.com"),
        1,
    );

    let listed = fx
        .adapter
        .list_users(ListUsersParams::default())
        .await
        .map(|(users, _)| users.len());
    assert!(
        listed.is_err(),
        "list_users must not drop a live user it cannot decode: {listed:?}"
    );
    let found = fx
        .adapter
        .get_user_by_email("bad@x.com")
        .await
        .map(|u| u.map(|u| u.id));
    assert!(
        found.is_err(),
        "a lookup must not return a partial Ok for a malformed live user: {found:?}"
    );
}

#[tokio::test]
async fn a_tombstoned_user_that_fails_to_decode_is_skipped() {
    let fx = core().await;
    {
        let mut events = fx.store.lock().unwrap();
        record(
            &mut events,
            "auth-user:gone",
            "auth.user.created",
            malformed_user("gone", "gone@x.com"),
            1,
        );
        record(
            &mut events,
            "auth-user:gone",
            "auth.user.deleted",
            json!({ "_deleted": true, "id": "gone" }),
            2,
        );
    }

    let (users, total) = fx
        .adapter
        .list_users(ListUsersParams::default())
        .await
        .unwrap();
    assert!(users.is_empty());
    assert_eq!(total, 0);
    assert!(fx
        .adapter
        .get_user_by_email("gone@x.com")
        .await
        .unwrap()
        .is_none());
}

// ── Caller-supplied ids and emails are unique among live entities ──

#[tokio::test]
async fn create_user_refuses_a_caller_id_that_already_exists() {
    let fx = core().await;
    fx.adapter.create_user(bare_user("x")).await.unwrap();

    let err = fx
        .adapter
        .create_user(user("x", "other@x.com", "other"))
        .await
        .expect_err("a taken id must conflict");
    assert!(matches!(err, AuthError::Conflict(_)), "{err}");

    let (_, total) = fx
        .adapter
        .list_users(ListUsersParams::default())
        .await
        .unwrap();
    assert_eq!(total, 1, "the refused user must not be written");
    assert!(fx
        .adapter
        .get_user_by_email("other@x.com")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn create_organization_refuses_a_caller_id_that_already_exists() {
    let fx = core().await;
    let input = |slug: &str| CreateOrganization {
        id: Some("o".into()),
        name: "Org".into(),
        slug: slug.into(),
        logo: None,
        metadata: None,
    };
    fx.adapter
        .create_organization(input("first"))
        .await
        .unwrap();

    let err = fx
        .adapter
        .create_organization(input("second"))
        .await
        .expect_err("a taken id must conflict");
    assert!(matches!(err, AuthError::Conflict(_)), "{err}");
    assert!(fx
        .adapter
        .get_organization_by_slug("second")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn update_user_refuses_an_email_another_live_user_holds() {
    let fx = core().await;
    fx.adapter.create_user(bare_user("u1")).await.unwrap();
    fx.adapter
        .create_user(user("u2", "b@x.com", "second"))
        .await
        .unwrap();

    let err = fx
        .adapter
        .update_user("u1", new_email("B@X.com"))
        .await
        .expect_err("an email another live user holds must conflict");
    assert!(matches!(err, AuthError::Conflict(_)), "{err}");
    assert!(
        fx.adapter
            .get_user_by_id("u1")
            .await
            .unwrap()
            .unwrap()
            .email
            .is_none(),
        "the refused update must not be written"
    );

    fx.adapter
        .update_user("u2", new_email("B@x.COM"))
        .await
        .expect("a user keeping its own address in another case is not a conflict");
}

// ── The backfill refuses a writer older than this version ──

#[tokio::test]
async fn backfill_names_a_writer_that_updates_a_user_after_the_sweep_without_the_field() {
    let fx = legacy(&[("a", "Maya@X.com")]).await;
    let mut stale = latest_payload(&fx.store, "auth-user:a");
    stale["email"] = json!("maya2@x.com");
    stale["updatedAt"] = json!((Utc::now() + ChronoDuration::hours(1)).to_rfc3339());
    *fx.racer.lock().unwrap() = Some(("auth-user:a".into(), stale));

    let err = fx
        .adapter
        .backfill_normalized_emails()
        .await
        .expect_err("a stale writer must fail the backfill");
    assert!(
        err.to_string().contains("user a was written after"),
        "the error must name the stale user: {err}"
    );
}
