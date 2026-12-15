//! Invariant: every read returns an entity's current state. A deletion
//! tombstone hides the entity on every read path, whether the tombstone carries
//! the bare id or the legacy `auth-<kind>:<id>` stream id, and whether the read
//! filters on creation fields (tombstones carry none) or folds a whole type.

use better_auth_allsource::AllsourceAuthAdapter;
use better_auth_core::{
    adapters::traits::{
        AccountOps, ApiKeyOps, MemberOps, OrganizationOps, PasskeyOps, SessionOps, TwoFactorOps,
        UserOps,
    },
    types::{
        CreateAccount, CreateApiKey, CreateMember, CreateOrganization, CreatePasskey,
        CreateSession, CreateTwoFactor, CreateUser, ListUsersParams, UpdateUser,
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

/// Largest page the mock returns. Core caps a read, so a caller that asks for
/// more than one page must page or lose rows.
const MAX_PAGE: usize = 1000;

/// Whether the mock honours `order=desc`. `Ignored` returns oldest-first for
/// every read, which is the order a Core that drops `order` would produce.
#[derive(Clone, Copy, PartialEq)]
enum Order {
    Honoured,
    Ignored,
}

struct Request {
    method: String,
    target: String,
    body: String,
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

fn http_response(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// Serves each connection's request through `respond`, one connection at a time.
async fn serve(respond: impl Fn(&Request) -> String + Send + Sync + 'static) -> String {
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
            let mut parts = line.split_whitespace();
            let request = Request {
                method: parts.next().unwrap_or("").to_string(),
                target: parts.next().unwrap_or("").to_string(),
                body: String::from_utf8(body).unwrap(),
            };
            let response = respond(&request);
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

/// A tombstone in the legacy shape: the payload id is the stream id.
fn legacy_tombstone(store: &Store, stream: &str, event_type: &str) {
    record(
        &mut store.lock().unwrap(),
        stream,
        event_type,
        json!({ "_deleted": true, "id": stream }),
        2,
    );
}

/// Every key in `filter` equals the payload's field of that name.
fn payload_matches(payload: &Value, filter: &Value) -> bool {
    filter
        .as_object()
        .unwrap()
        .iter()
        .all(|(key, want)| payload.get(key) == Some(want))
}

/// An in-memory Core. Appends are stored per stream. Queries filter by
/// `event_type_prefix`, `entity_id` and `payload_filter`, then page with
/// `offset` and `limit` (clamped to [`MAX_PAGE`]).
async fn core_with(order: Order) -> (AllsourceAuthAdapter, Store) {
    let store: Store = Arc::new(Mutex::new(Vec::new()));
    let log = store.clone();
    let url = serve(move |request| {
        let mut events = log.lock().unwrap();
        if request.method == "POST" {
            let body: Value = serde_json::from_str(&request.body).unwrap();
            let entity = body["entity_id"].as_str().unwrap().to_string();
            let version = events
                .iter()
                .filter(|e| e["entity_id"].as_str() == Some(entity.as_str()))
                .count()
                + 1;
            record(
                &mut events,
                &entity,
                body["event_type"].as_str().unwrap(),
                body["payload"].clone(),
                version,
            );
            return http_response("200 OK", &json!({ "version": version }).to_string());
        }
        let prefix = query_param(&request.target, "event_type_prefix").unwrap_or_default();
        let entity = query_param(&request.target, "entity_id");
        let filter: Option<Value> = query_param(&request.target, "payload_filter")
            .map(|raw| serde_json::from_str(&raw).unwrap());
        let limit = query_param(&request.target, "limit")
            .and_then(|l| l.parse::<usize>().ok())
            .unwrap_or(MAX_PAGE)
            .min(MAX_PAGE);
        let offset = query_param(&request.target, "offset")
            .and_then(|o| o.parse::<usize>().ok())
            .unwrap_or(0);
        let newest_first = order == Order::Honoured
            && query_param(&request.target, "order").as_deref() == Some("desc");
        let mut matched: Vec<Value> = events
            .iter()
            .filter(|e| e["event_type"].as_str().unwrap_or("").starts_with(&prefix))
            .filter(|e| {
                entity
                    .as_deref()
                    .is_none_or(|id| e["entity_id"].as_str() == Some(id))
            })
            .filter(|e| {
                filter
                    .as_ref()
                    .is_none_or(|f| payload_matches(&e["payload"], f))
            })
            .cloned()
            .collect();
        if newest_first {
            matched.reverse();
        }
        let page: Vec<Value> = matched.into_iter().skip(offset).take(limit).collect();
        http_response("200 OK", &json!({ "events": page }).to_string())
    })
    .await;
    (AllsourceAuthAdapter::new(&url, &url, "test-key"), store)
}

async fn core() -> (AllsourceAuthAdapter, Store) {
    core_with(Order::Honoured).await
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

fn api_key(user_id: &str, key_hash: &str) -> CreateApiKey {
    CreateApiKey {
        user_id: user_id.into(),
        name: None,
        prefix: None,
        key_hash: key_hash.into(),
        start: None,
        expires_at: None,
        remaining: None,
        rate_limit_enabled: false,
        rate_limit_time_window: None,
        rate_limit_max: None,
        refill_interval: None,
        refill_amount: None,
        permissions: None,
        metadata: None,
        enabled: true,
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

fn passkey(user_id: &str, credential_id: &str) -> CreatePasskey {
    CreatePasskey {
        user_id: user_id.into(),
        name: "laptop".into(),
        credential_id: credential_id.into(),
        public_key: "pk".into(),
        counter: 0,
        device_type: "singleDevice".into(),
        backed_up: false,
        transports: None,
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

fn org(name: &str, slug: &str) -> CreateOrganization {
    CreateOrganization {
        id: None,
        name: name.into(),
        slug: slug.into(),
        logo: None,
        metadata: None,
    }
}

fn member(organization_id: &str, user_id: &str) -> CreateMember {
    CreateMember {
        organization_id: organization_id.into(),
        user_id: user_id.into(),
        role: "member".into(),
    }
}

async fn assert_user_gone(adapter: &AllsourceAuthAdapter, email: &str, username: &str) {
    assert!(
        adapter.get_user_by_email(email).await.unwrap().is_none(),
        "deleted user still found by email"
    );
    assert!(
        adapter
            .get_user_by_username(username)
            .await
            .unwrap()
            .is_none(),
        "deleted user still found by username"
    );
    let (listed, total) = adapter
        .list_users(ListUsersParams::default())
        .await
        .unwrap();
    assert!(listed.is_empty() && total == 0, "deleted user still listed");
}

#[tokio::test]
async fn live_user_is_found_by_email_and_username() {
    let (adapter, _) = core().await;
    adapter
        .create_user(user("u1", "a@b.com", "alice"))
        .await
        .unwrap();

    let by_email = adapter.get_user_by_email("a@b.com").await.unwrap();
    assert_eq!(by_email.map(|u| u.id).as_deref(), Some("u1"));
    let by_username = adapter.get_user_by_username("alice").await.unwrap();
    assert_eq!(by_username.map(|u| u.id).as_deref(), Some("u1"));
    let (listed, total) = adapter
        .list_users(ListUsersParams::default())
        .await
        .unwrap();
    assert_eq!((listed.len(), total), (1, 1));
}

#[tokio::test]
async fn deleted_user_is_not_found_and_frees_email_and_username() {
    let (adapter, store) = core().await;
    adapter
        .create_user(user("u1", "a@b.com", "alice"))
        .await
        .unwrap();
    adapter.delete_user("u1").await.unwrap();
    let tombstone = store.lock().unwrap().last().unwrap()["payload"]["id"].clone();
    assert_eq!(tombstone, "u1", "new tombstone must name the bare id");

    assert_user_gone(&adapter, "a@b.com", "alice").await;
    adapter
        .create_user(user("u2", "a@b.com", "alice"))
        .await
        .expect("email and username of a deleted user must be reusable");
}

#[tokio::test]
async fn legacy_tombstone_with_stream_id_hides_user() {
    let (adapter, store) = core().await;
    adapter
        .create_user(user("u1", "a@b.com", "alice"))
        .await
        .unwrap();
    legacy_tombstone(&store, "auth-user:u1", "auth.user.deleted");

    assert_user_gone(&adapter, "a@b.com", "alice").await;
    assert!(adapter.get_user_by_id("u1").await.unwrap().is_none());
    adapter
        .create_user(user("u2", "a@b.com", "alice"))
        .await
        .expect("legacy-tombstoned email and username must be reusable");
}

#[tokio::test]
async fn two_users_deleting_one_leaves_the_other_found() {
    let (adapter, _) = core().await;
    adapter
        .create_user(user("u1", "a@b.com", "alice"))
        .await
        .unwrap();
    adapter
        .create_user(user("u2", "c@d.com", "carol"))
        .await
        .unwrap();
    adapter.delete_user("u1").await.unwrap();

    assert_eq!(
        adapter
            .get_user_by_email("c@d.com")
            .await
            .unwrap()
            .map(|u| u.id)
            .as_deref(),
        Some("u2")
    );
    assert_eq!(
        adapter
            .get_user_by_username("carol")
            .await
            .unwrap()
            .map(|u| u.id)
            .as_deref(),
        Some("u2")
    );
    let (listed, total) = adapter
        .list_users(ListUsersParams::default())
        .await
        .unwrap();
    assert_eq!(total, 1);
    assert_eq!(
        listed.iter().map(|u| u.id.as_str()).collect::<Vec<_>>(),
        ["u2"]
    );
}

#[tokio::test]
async fn updated_user_is_listed_with_current_state() {
    let (adapter, _) = core().await;
    adapter
        .create_user(user("u1", "a@b.com", "alice"))
        .await
        .unwrap();
    adapter
        .update_user("u1", new_email("new@b.com"))
        .await
        .unwrap();

    let (listed, total) = adapter
        .list_users(ListUsersParams::default())
        .await
        .unwrap();
    assert_eq!(total, 1);
    assert_eq!(listed[0].email.as_deref(), Some("new@b.com"));
    assert!(adapter
        .get_user_by_email("a@b.com")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn list_users_reads_past_the_first_page() {
    let (adapter, _) = core().await;
    for n in 0..=MAX_PAGE {
        adapter
            .create_user(bare_user(&format!("u{n}")))
            .await
            .unwrap();
    }
    let (listed, total) = adapter
        .list_users(ListUsersParams {
            limit: Some(MAX_PAGE * 2),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!((listed.len(), total), (MAX_PAGE + 1, MAX_PAGE + 1));
}

#[tokio::test]
async fn reversed_order_still_yields_current_state() {
    let (adapter, _) = core_with(Order::Ignored).await;
    adapter
        .create_user(user("u1", "a@b.com", "alice"))
        .await
        .unwrap();
    adapter
        .update_user("u1", new_email("c@d.com"))
        .await
        .unwrap();
    adapter
        .create_user(user("u2", "e@f.com", "eve"))
        .await
        .unwrap();
    adapter.delete_user("u2").await.unwrap();

    assert!(adapter
        .get_user_by_email("a@b.com")
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        adapter
            .get_user_by_email("c@d.com")
            .await
            .unwrap()
            .map(|u| u.id)
            .as_deref(),
        Some("u1")
    );
    let (listed, total) = adapter
        .list_users(ListUsersParams::default())
        .await
        .unwrap();
    assert_eq!(total, 1);
    assert_eq!(listed[0].email.as_deref(), Some("c@d.com"));
}

#[tokio::test]
async fn caller_id_containing_a_colon_does_not_collide_with_a_deleted_id() {
    let (adapter, _) = core().await;
    adapter
        .create_user(user("session:u1", "a@b.com", "alice"))
        .await
        .unwrap();
    adapter
        .create_user(user("u1", "c@d.com", "carol"))
        .await
        .unwrap();
    adapter.delete_user("u1").await.unwrap();

    let (listed, total) = adapter
        .list_users(ListUsersParams::default())
        .await
        .unwrap();
    assert_eq!((listed.len(), total), (1, 1));
    assert_eq!(listed[0].id, "session:u1");
    assert!(adapter
        .get_user_by_id("session:u1")
        .await
        .unwrap()
        .is_some());
    assert!(
        adapter
            .create_user(user("auth-session:u1", "e@f.com", "erin"))
            .await
            .is_err(),
        "an auth-prefixed id with a colon is reserved for stream ids"
    );
}

#[tokio::test]
async fn deleted_api_key_is_not_resolved_by_hash_or_listed_by_user() {
    let (adapter, _) = core().await;
    let key = adapter
        .create_api_key(api_key("u1", "hash-1"))
        .await
        .unwrap();
    assert!(adapter
        .get_api_key_by_hash("hash-1")
        .await
        .unwrap()
        .is_some());

    adapter.delete_api_key(&key.id).await.unwrap();
    assert!(
        adapter
            .get_api_key_by_hash("hash-1")
            .await
            .unwrap()
            .is_none(),
        "deleted api key resolved by hash"
    );
    assert!(
        adapter
            .list_api_keys_by_user("u1")
            .await
            .unwrap()
            .is_empty(),
        "deleted api key listed for its user"
    );
}

#[tokio::test]
async fn signed_out_session_is_not_listed() {
    let (adapter, _) = core().await;
    let first = adapter.create_session(session("u1")).await.unwrap();
    let second = adapter.create_session(session("u1")).await.unwrap();
    adapter.delete_session(&first.token).await.unwrap();

    let listed: Vec<String> = adapter
        .get_user_sessions("u1")
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.token)
        .collect();
    assert_eq!(listed, [second.token]);
    assert!(adapter.get_session(&first.token).await.unwrap().is_none());
}

#[tokio::test]
async fn deleted_passkey_and_two_factor_are_not_found() {
    let (adapter, _) = core().await;
    let key = adapter
        .create_passkey(passkey("u1", "cred-1"))
        .await
        .unwrap();
    assert!(adapter
        .get_passkey_by_credential_id("cred-1")
        .await
        .unwrap()
        .is_some());
    adapter.delete_passkey(&key.id).await.unwrap();
    assert!(adapter
        .get_passkey_by_credential_id("cred-1")
        .await
        .unwrap()
        .is_none());
    assert!(adapter
        .list_passkeys_by_user("u1")
        .await
        .unwrap()
        .is_empty());

    adapter
        .create_two_factor(CreateTwoFactor {
            user_id: "u1".into(),
            secret: "s".into(),
            backup_codes: None,
        })
        .await
        .unwrap();
    adapter.delete_two_factor("u1").await.unwrap();
    assert!(adapter
        .get_two_factor_by_user_id("u1")
        .await
        .unwrap()
        .is_none());
    adapter
        .create_two_factor(CreateTwoFactor {
            user_id: "u1".into(),
            secret: "s2".into(),
            backup_codes: None,
        })
        .await
        .expect("a deleted two-factor record must not block re-enrolment");
}

#[tokio::test]
async fn deleted_org_is_not_found_and_frees_its_slug() {
    let (adapter, _) = core().await;
    let first = adapter
        .create_organization(org("Acme", "acme"))
        .await
        .unwrap();
    assert!(adapter
        .get_organization_by_slug("acme")
        .await
        .unwrap()
        .is_some());

    adapter.delete_organization(&first.id).await.unwrap();
    assert!(adapter
        .get_organization_by_slug("acme")
        .await
        .unwrap()
        .is_none());
    assert!(adapter
        .get_organization_by_id(&first.id)
        .await
        .unwrap()
        .is_none());
    adapter
        .create_organization(org("Acme again", "acme"))
        .await
        .expect("slug of a deleted organization must be reusable");
}

#[tokio::test]
async fn deleted_member_is_not_found_or_listed() {
    let (adapter, _) = core().await;
    let org = adapter
        .create_organization(org("Beta", "beta"))
        .await
        .unwrap();
    let joined = adapter.create_member(member(&org.id, "u1")).await.unwrap();
    assert!(adapter.get_member(&org.id, "u1").await.unwrap().is_some());
    assert_eq!(
        adapter.list_user_organizations("u1").await.unwrap().len(),
        1
    );

    adapter.delete_member(&joined.id).await.unwrap();
    assert!(adapter.get_member(&org.id, "u1").await.unwrap().is_none());
    assert!(adapter
        .list_organization_members(&org.id)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        adapter.count_organization_members(&org.id).await.unwrap(),
        0
    );
    assert!(adapter
        .list_user_organizations("u1")
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn sweep_deletes_expired_live_key_and_skips_deleted_one() {
    let (adapter, _) = core().await;
    let expired = |hash: &str| {
        let mut input = api_key("u1", hash);
        input.expires_at = Some("2020-01-01T00:00:00Z".into());
        input
    };
    let live = adapter.create_api_key(expired("hash-a")).await.unwrap();
    let dead = adapter.create_api_key(expired("hash-b")).await.unwrap();
    adapter.delete_api_key(&dead.id).await.unwrap();

    assert_eq!(adapter.delete_expired_api_keys().await.unwrap(), 1);
    assert!(adapter.get_api_key_by_id(&live.id).await.unwrap().is_none());
    assert_eq!(adapter.delete_expired_api_keys().await.unwrap(), 0);
}

#[tokio::test]
async fn legacy_tombstones_hide_api_keys_sessions_passkeys_and_two_factor() {
    let (adapter, store) = core().await;

    let key = adapter
        .create_api_key(api_key("u1", "legacy-hash"))
        .await
        .unwrap();
    legacy_tombstone(
        &store,
        &format!("auth-apikey:{}", key.id),
        "auth.api_key.deleted",
    );
    assert!(adapter
        .get_api_key_by_hash("legacy-hash")
        .await
        .unwrap()
        .is_none());
    assert!(adapter.get_api_key_by_id(&key.id).await.unwrap().is_none());
    assert!(adapter
        .list_api_keys_by_user("u1")
        .await
        .unwrap()
        .is_empty());

    let token = adapter.create_session(session("u1")).await.unwrap().token;
    legacy_tombstone(
        &store,
        &format!("auth-session:{token}"),
        "auth.session.deleted",
    );
    assert!(adapter.get_session(&token).await.unwrap().is_none());
    assert!(adapter.get_user_sessions("u1").await.unwrap().is_empty());

    let pk = adapter
        .create_passkey(passkey("u1", "legacy-cred"))
        .await
        .unwrap();
    legacy_tombstone(
        &store,
        &format!("auth-passkey:{}", pk.id),
        "auth.passkey.deleted",
    );
    assert!(adapter
        .get_passkey_by_credential_id("legacy-cred")
        .await
        .unwrap()
        .is_none());
    assert!(adapter
        .list_passkeys_by_user("u1")
        .await
        .unwrap()
        .is_empty());

    adapter
        .create_two_factor(CreateTwoFactor {
            user_id: "u1".into(),
            secret: "s".into(),
            backup_codes: None,
        })
        .await
        .unwrap();
    let tf = adapter
        .get_two_factor_by_user_id("u1")
        .await
        .unwrap()
        .unwrap();
    legacy_tombstone(
        &store,
        &format!("auth-2fa:{}", tf.id),
        "auth.two_factor.deleted",
    );
    assert!(adapter
        .get_two_factor_by_user_id("u1")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn legacy_tombstones_hide_organizations_members_and_accounts() {
    let (adapter, store) = core().await;

    let gamma = adapter
        .create_organization(org("Gamma", "gamma"))
        .await
        .unwrap();
    adapter
        .create_member(member(&gamma.id, "u1"))
        .await
        .unwrap();
    legacy_tombstone(
        &store,
        &format!("auth-org:{}", gamma.id),
        "auth.org.deleted",
    );
    assert!(adapter
        .get_organization_by_slug("gamma")
        .await
        .unwrap()
        .is_none());
    assert!(adapter
        .get_organization_by_id(&gamma.id)
        .await
        .unwrap()
        .is_none());
    assert!(adapter
        .list_user_organizations("u1")
        .await
        .unwrap()
        .is_empty());
    adapter
        .create_organization(org("Gamma again", "gamma"))
        .await
        .expect("slug of a legacy-tombstoned organization must be reusable");

    let delta = adapter
        .create_organization(org("Delta", "delta"))
        .await
        .unwrap();
    let joined = adapter
        .create_member(member(&delta.id, "u1"))
        .await
        .unwrap();
    legacy_tombstone(
        &store,
        &format!("auth-member:{}", joined.id),
        "auth.member.deleted",
    );
    assert!(adapter.get_member(&delta.id, "u1").await.unwrap().is_none());
    assert!(adapter
        .list_organization_members(&delta.id)
        .await
        .unwrap()
        .is_empty());

    let linked = adapter
        .create_account(account("u1", "github", "gh-1"))
        .await
        .unwrap();
    legacy_tombstone(
        &store,
        &format!("auth-account:{}", linked.id),
        "auth.account.deleted",
    );
    assert!(adapter
        .get_account("github", "gh-1")
        .await
        .unwrap()
        .is_none());
    assert!(adapter.get_user_accounts("u1").await.unwrap().is_empty());
}
