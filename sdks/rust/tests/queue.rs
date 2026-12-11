//! Queue behaviour the contract fixtures cannot reach: retry bypass, the
//! reason cut, progress coalescing, auto-extend, sweep and dismiss recovery
//! limits, and the sink refusals of the design's Semantic ISA test matrix
//! (`docs/plans/2026-12-05-sdk-work-queues-design.md`).

#![cfg(feature = "queue")]

#[path = "common/queue_seams.rs"]
mod queue_seams;

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use allsource::{
    CircuitState, ClientConfig, CompleteOptions, Conditional, DismissOptions, Error, ExtendOptions,
    FailOptions, Job, ListOptions, NewItem, QueryClient, Queue, QueueOptions, SweepResult,
    ViewEntitiesParams, WorkOptions,
};
use futures_util::StreamExt;
use queue_seams::{ts, Seams};
use serde_json::{json, Value};
use tokio::sync::Semaphore;
use wiremock::{
    matchers::{body_partial_json, method, path, query_param},
    Mock, MockServer, Request, ResponseTemplate,
};

const NOW: &str = "2026-12-05T10:00:00.000Z";
const VIEW: &str = "/api/v1/views/queue_triage";
const ENTITIES: &str = "/api/v1/views/queue_triage/entities";
const CHANGES: &str = "/api/v1/views/queue_triage/changes";
const EVENTS: &str = "/api/v1/events";
const QUERY: &str = "/api/v1/events/query";

fn id(n: u32) -> String {
    format!("01M92T{n:020}")
}

fn client_with(
    server: &MockServer,
    configure: impl FnOnce(ClientConfig) -> ClientConfig,
) -> QueryClient {
    let mut config = ClientConfig::new(&server.uri(), "test-key");
    config.timeout = Duration::from_secs(2);
    QueryClient::with_config(configure(config)).unwrap()
}

fn client(server: &MockServer) -> QueryClient {
    client_with(server, |c| c)
}

fn queue(server: &MockServer, seams: &Seams, lanes: &[&str]) -> Queue {
    client(server)
        .queue("triage", seams.options(lanes))
        .unwrap()
}

fn row(lane: &str, n: u32, state: Value) -> Value {
    let mut state = state;
    let rank = state["rank"].as_str().unwrap_or("500000000").to_string();
    state["lane"] = json!(lane);
    state["rank"] = json!(rank);
    json!({"key": format!("{lane}:{rank}:queue:triage:item:{}", id(n)), "state": state, "version": 1})
}

fn enqueued(lane: &str, n: u32) -> Value {
    row(
        lane,
        n,
        json!({"status": "enqueued", "seq": 1, "attempts": 0, "expires_at": "2026-12-19T10:00:00.000Z"}),
    )
}

#[allow(clippy::needless_pass_by_value)]
fn page(rows: Vec<Value>, revision: u64) -> Value {
    json!({"view": "queue_triage", "rows": rows, "next": null, "revision": revision, "generation": 1, "ready": true})
}

fn accepted() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({"event_id": "e", "timestamp": NOW}))
}

fn conflict() -> ResponseTemplate {
    ResponseTemplate::new(409).set_body_json(
        json!({"error": "version_conflict", "expected_version": 1, "current_version": 7}),
    )
}

#[allow(clippy::needless_pass_by_value)]
fn events(list: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({"events": list, "count": 0}))
}

#[allow(clippy::needless_pass_by_value)]
fn event(n: u32, state: &str, version: u64, payload: Value) -> Value {
    json!({
        "id": format!("ev-{version}"), "event_type": format!("queue.triage.item.{state}"),
        "entity_id": format!("queue:triage:item:{}", id(n)), "payload": payload,
        "timestamp": "2026-12-05T09:00:00.000Z", "version": version
    })
}

async fn mount_view(server: &MockServer, q: &Queue) {
    Mock::given(method("GET"))
        .and(path(VIEW))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"view": "queue_triage", "definition": q.definition(), "generation": 1, "revision": 1, "ready": true}),
        ))
        .mount(server)
        .await;
}

async fn mount_page(server: &MockServer, lane: &str, rows: Vec<Value>) {
    Mock::given(method("GET"))
        .and(path(ENTITIES))
        .and(query_param("prefix", format!("{lane}:")))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(rows, 3)))
        .mount(server)
        .await;
}

/// `changes` answers 402, so a `work()` loop that reaches its wait ends.
async fn mount_changes_402(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path(CHANGES))
        .respond_with(
            ResponseTemplate::new(402).set_body_json(json!({"error": "payment required"})),
        )
        .mount(server)
        .await;
}

async fn received(server: &MockServer, verb: &str, route: &str) -> Vec<Request> {
    server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.method.as_str() == verb && r.url.path() == route)
        .collect()
}

async fn appended(server: &MockServer) -> Vec<Value> {
    received(server, "POST", EVENTS)
        .await
        .iter()
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect()
}

async fn of_type(server: &MockServer, state: &str) -> Vec<Value> {
    let wanted = format!("queue.triage.{state}");
    appended(server)
        .await
        .into_iter()
        .filter(|b| b["event_type"] == wanted.as_str())
        .collect()
}

async fn within<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .expect("finished in time")
}

/// A queue on lane `urgent` and a job claimed from its one row, `id(1)`.
async fn claimed_job(server: &MockServer, options: QueueOptions) -> (Queue, Job) {
    let q = client(server).queue("triage", options).unwrap();
    mount_view(server, &q).await;
    mount_page(server, "urgent", vec![enqueued("urgent", 1)]).await;
    Mock::given(method("POST"))
        .and(path(EVENTS))
        .respond_with(accepted())
        .mount(server)
        .await;
    let job = within(q.work(WorkOptions::new("worker-1")).next())
        .await
        .unwrap()
        .unwrap();
    (q, job)
}

#[tokio::test]
async fn a_failed_read_is_sent_once() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(ENTITIES))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({"error": "boom"})))
        .mount(&server)
        .await;
    let seams = Seams::new(ts(NOW), vec![]);
    let err = queue(&server, &seams, &["urgent"])
        .list(ListOptions::lane("urgent"))
        .await
        .unwrap_err();
    assert!(err.is_server_error(), "{err:?}");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn twenty_claim_conflicts_leave_the_next_request_sent() {
    let server = MockServer::start().await;
    let seams = Seams::new(ts(NOW), vec![]);
    let qs = client_with(&server, |mut c| {
        c.circuit_breaker_threshold = 1;
        c
    });
    let q = qs
        .queue("triage", seams.options(&["urgent", "default"]))
        .unwrap();
    mount_view(&server, &q).await;
    mount_page(
        &server,
        "urgent",
        (1..=20).map(|n| enqueued("urgent", n)).collect(),
    )
    .await;
    mount_page(&server, "default", vec![]).await;
    Mock::given(method("POST"))
        .and(path(EVENTS))
        .respond_with(conflict())
        .mount(&server)
        .await;
    mount_changes_402(&server).await;

    let item = within(q.work(WorkOptions::new("worker-1")).next()).await;
    assert!(
        matches!(item, Some(Err(Error::QuotaExceeded { status: 402 }))),
        "{item:?}"
    );

    let claims = appended(&server).await;
    assert_eq!(claims.len(), 20);
    assert!(
        claims
            .iter()
            .all(|c| c["expected_version"] == 1 && c["payload"]["seq"] == 2),
        "a 409's current_version is never used"
    );
    let defaults: Vec<_> = received(&server, "GET", ENTITIES)
        .await
        .into_iter()
        .filter(|r| r.url.query().unwrap_or_default().contains("default"))
        .collect();
    assert_eq!(defaults.len(), 1, "the request after twenty 409s was sent");
    assert_eq!(received(&server, "GET", CHANGES).await.len(), 1);
    assert_eq!(qs.circuit_state(), CircuitState::Closed);
}

#[tokio::test]
async fn ten_refusals_leave_the_next_request_sent_and_feed_nothing() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(ENTITIES))
        .respond_with(
            ResponseTemplate::new(503)
                .insert_header("Retry-After", "60")
                .set_body_json(json!({"error": "core_unavailable", "scope": "tenant"})),
        )
        .up_to_n_times(10)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(ENTITIES))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(vec![], 3)))
        .mount(&server)
        .await;
    let seams = Seams::new(ts(NOW), vec![]);
    let qs = client_with(&server, |mut c| {
        c.circuit_breaker_threshold = 1;
        c.retry.max_retries = 0;
        c
    });
    let q = qs.queue("triage", seams.options(&["urgent"])).unwrap();

    let started = Instant::now();
    for _ in 0..10 {
        assert!(q.list(ListOptions::lane("urgent")).await.is_err());
    }
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "no ride-through sleeps"
    );
    assert!(q.list(ListOptions::lane("urgent")).await.is_ok());
    assert_eq!(server.received_requests().await.unwrap().len(), 11);

    assert_eq!(
        qs.circuit_state(),
        CircuitState::Closed,
        "the breaker was never fed"
    );
    qs.view_entities("queue_triage", &ViewEntitiesParams::new())
        .await
        .expect("no cached rate-limit refusal from queue traffic");
    assert_eq!(server.received_requests().await.unwrap().len(), 12);
}

#[tokio::test]
async fn ten_connection_failures_feed_nothing() {
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let mut config = ClientConfig::new(&format!("http://127.0.0.1:{port}"), "test-key");
    config.circuit_breaker_threshold = 1;
    let qs = QueryClient::with_config(config).unwrap();
    let seams = Seams::new(ts(NOW), vec![]);
    let q = qs.queue("triage", seams.options(&["urgent"])).unwrap();
    let started = Instant::now();
    for _ in 0..10 {
        let err = q.list(ListOptions::lane("urgent")).await.unwrap_err();
        assert!(matches!(err, Error::Http(_)), "{err:?}");
    }
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "no restart ride-through"
    );
    assert_eq!(qs.circuit_state(), CircuitState::Closed);
}

#[tokio::test]
async fn a_client_level_caller_is_replaced_on_queue_requests() {
    let server = MockServer::start().await;
    mount_page(&server, "urgent", vec![]).await;
    let seams = Seams::new(ts(NOW), vec![]);
    let q = client_with(&server, |c| c.with_caller("app.main"))
        .queue("triage", seams.options(&["urgent"]))
        .unwrap();
    q.list(ListOptions::lane("urgent")).await.unwrap();
    let sent = &server.received_requests().await.unwrap()[0];
    let callers: Vec<_> = sent
        .headers
        .get_all("x-allsource-caller")
        .iter()
        .map(|v| v.to_str().unwrap().to_string())
        .collect();
    assert_eq!(callers, ["queue.triage"]);
}

async fn enqueue_against(
    server: &MockServer,
    seams: &Seams,
    answer: ResponseTemplate,
) -> Result<allsource::Enqueued, Error> {
    let q = queue(server, seams, &["urgent"]);
    mount_view(server, &q).await;
    Mock::given(method("POST"))
        .and(path(EVENTS))
        .respond_with(answer)
        .mount(server)
        .await;
    q.enqueue(NewItem::new().lane("urgent")).await
}

#[tokio::test]
async fn a_schema_violation_is_not_resent() {
    let server = MockServer::start().await;
    let seams = Seams::new(ts(NOW), vec![id(1)]);
    let err = enqueue_against(
        &server,
        &seams,
        ResponseTemplate::new(422).set_body_json(
            json!({"error": {"code": "schema_violation", "message": "lane is not allowed"}}),
        ),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&err, Error::EventRejected { detail } if detail == "lane is not allowed"),
        "{err:?}"
    );
    assert_eq!(appended(&server).await.len(), 1);
}

#[tokio::test]
async fn a_named_refusal_is_sent_at_most_three_times() {
    let server = MockServer::start().await;
    let seams = Seams::new(ts(NOW), vec![id(1)]);
    let err = enqueue_against(
        &server,
        &seams,
        ResponseTemplate::new(503).set_body_json(json!({"error": "archive_index_incomplete"})),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, Error::Api { status: 503, .. }), "{err:?}");
    assert_eq!(appended(&server).await.len(), 3);
    assert_eq!(
        seams.sleeps(),
        [Duration::ZERO, Duration::ZERO],
        "backoff with random 0"
    );
}

#[tokio::test]
async fn retry_after_takes_an_http_date_and_is_capped() {
    for (header, expected) in [
        ("Sat, 05 Dec 2026 10:00:10 GMT", Duration::from_secs(10)),
        ("600", Duration::from_secs(60)),
        ("soon", Duration::ZERO),
    ] {
        let server = MockServer::start().await;
        let seams = Seams::new(ts(NOW), vec![id(1)]);
        Mock::given(method("POST"))
            .and(path(EVENTS))
            .respond_with(
                ResponseTemplate::new(503)
                    .insert_header("Retry-After", header)
                    .set_body_json(json!({"error": "not_ready"})),
            )
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        enqueue_against(&server, &seams, accepted()).await.unwrap();
        assert_eq!(seams.sleeps(), [expected], "Retry-After: {header}");
    }
}

#[tokio::test]
async fn an_ambiguous_claim_that_another_worker_holds_is_not_resent() {
    let server = MockServer::start().await;
    let seams = Seams::new(ts(NOW), vec![]);
    let q = queue(&server, &seams, &["urgent"]);
    mount_view(&server, &q).await;
    mount_page(&server, "urgent", vec![enqueued("urgent", 1)]).await;
    Mock::given(method("POST"))
        .and(path(EVENTS))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(QUERY))
        .respond_with(events(json!([event(
            1,
            "claimed",
            2,
            json!({
                "lane": "urgent", "rank": "500000000", "seq": 2, "worker": "worker-2",
                "lease_until": "2026-12-05T10:05:00.000Z", "attempt": 1
            })
        )])))
        .mount(&server)
        .await;
    mount_changes_402(&server).await;

    let item = within(q.work(WorkOptions::new("worker-1")).next()).await;
    assert!(
        matches!(item, Some(Err(Error::QuotaExceeded { .. }))),
        "no job: {item:?}"
    );
    assert_eq!(appended(&server).await.len(), 1);
    let read = &received(&server, "GET", QUERY).await[0];
    assert_eq!(read.headers.get("x-consistency").unwrap(), "strong");
}

#[tokio::test]
async fn rows_that_cannot_be_claimed_send_nothing() {
    let server = MockServer::start().await;
    let seams = Seams::new(ts(NOW), vec![]);
    let q = queue(&server, &seams, &["urgent"]);
    mount_view(&server, &q).await;
    mount_page(
        &server,
        "urgent",
        vec![
            row("urgent", 1, json!({"status": "claimed", "seq": 2, "attempts": 5,
                "lease_until": "2026-12-05T10:01:00.000Z", "expires_at": "2026-12-19T10:00:00.000Z"})),
            row("urgent", 2, json!({"status": "retry_scheduled", "seq": 3, "attempts": 1,
                "not_before": "2026-12-05T10:00:07.500Z", "expires_at": "2026-12-19T10:00:00.000Z"})),
            row("urgent", 3, json!({"status": "enqueued", "attempts": 0, "expires_at": "2026-12-19T10:00:00.000Z"})),
            row("urgent", 4, json!({"status": "enqueued", "seq": "1", "attempts": 0})),
        ],
    )
    .await;
    mount_changes_402(&server).await;
    let item = within(q.work(WorkOptions::new("worker-1")).next()).await;
    assert!(
        matches!(item, Some(Err(Error::QuotaExceeded { .. }))),
        "{item:?}"
    );
    assert!(
        appended(&server).await.is_empty(),
        "live lease, future not_before, missing or string seq"
    );
    let changes = &received(&server, "GET", CHANGES).await[0];
    let wait: Vec<_> = changes
        .url
        .query_pairs()
        .filter(|(k, _)| k == "wait")
        .collect();
    assert_eq!(wait[0].1, "8", "due at the retry's not_before, 7.5 s away");
}

#[tokio::test]
async fn sweep_leaves_unaged_and_held_rows() {
    let server = MockServer::start().await;
    let seams = Seams::new(ts(NOW), vec![]);
    mount_page(
        &server,
        "urgent",
        vec![
            enqueued("urgent", 1),
            row("urgent", 2, json!({"status": "claimed", "seq": 2, "attempts": 1,
                "lease_until": "2026-12-05T10:03:00.000Z", "expires_at": "2026-12-05T09:00:00.000Z"})),
        ],
    )
    .await;
    let got = queue(&server, &seams, &["urgent"]).sweep().await.unwrap();
    assert_eq!(got, SweepResult { expired: 0 });
    assert!(appended(&server).await.is_empty());
}

fn aged(n: u32, seq: u64) -> Value {
    row(
        "urgent",
        n,
        json!({"status": "released", "seq": seq, "attempts": 1,
        "expires_at": "2026-12-05T09:00:00.000Z"}),
    )
}

async fn sweep_with_newest(
    newest: Value,
    second_answer: ResponseTemplate,
) -> (SweepResult, MockServer) {
    let server = MockServer::start().await;
    let seams = Seams::new(ts(NOW), vec![]);
    mount_page(&server, "urgent", vec![aged(1, 3)]).await;
    Mock::given(method("POST"))
        .and(path(EVENTS))
        .and(body_partial_json(json!({"expected_version": 3})))
        .respond_with(conflict())
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(EVENTS))
        .respond_with(second_answer)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(QUERY))
        .respond_with(events(json!([newest])))
        .mount(&server)
        .await;
    let got = queue(&server, &seams, &["urgent"]).sweep().await.unwrap();
    (got, server)
}

#[tokio::test]
async fn sweep_does_not_retry_after_a_terminal_or_foreign_newest_event() {
    let terminal = event(
        1,
        "completed",
        4,
        json!({"lane": "urgent", "rank": "500000000"}),
    );
    let mut foreign = event(1, "released", 4, json!({}));
    foreign["event_type"] = json!("billing.invoice.sent");
    for newest in [terminal, foreign] {
        let (got, server) = sweep_with_newest(newest, accepted()).await;
        assert_eq!(got, SweepResult { expired: 0 });
        assert_eq!(appended(&server).await.len(), 1);
        assert_eq!(received(&server, "GET", QUERY).await.len(), 1);
    }
}

#[tokio::test]
async fn sweep_stops_after_a_second_conflict() {
    let newest = event(
        1,
        "released",
        4,
        json!({"lane": "urgent", "rank": "500000000"}),
    );
    let (got, server) = sweep_with_newest(newest, conflict()).await;
    assert_eq!(got, SweepResult { expired: 0 });
    let posts = appended(&server).await;
    assert_eq!(posts.len(), 2, "one retry, no third request");
    assert_eq!(posts[1]["expected_version"], 4);
    assert_eq!(posts[1]["payload"]["seq"], 5);
    assert_eq!(received(&server, "GET", QUERY).await.len(), 1);
}

#[tokio::test]
async fn dismiss_retries_past_an_sdk_claim_once_then_raises() {
    let server = MockServer::start().await;
    let seams = Seams::new(ts(NOW), vec![]);
    mount_page(&server, "urgent", vec![aged(1, 3)]).await;
    Mock::given(method("POST"))
        .and(path(EVENTS))
        .respond_with(conflict())
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(QUERY))
        .respond_with(events(json!([event(
            1,
            "claimed",
            4,
            json!({
                "lane": "urgent", "rank": "500000000", "seq": 4, "worker": "worker-2",
                "lease_until": "2026-12-05T10:04:00.000Z", "attempt": 2
            })
        )])))
        .mount(&server)
        .await;
    let q = queue(&server, &seams, &["urgent"]);
    let Conditional::Modified(listed) = q.list(ListOptions::lane("urgent")).await.unwrap() else {
        panic!("a page");
    };
    let err = q
        .dismiss(&listed.rows[0], DismissOptions::new().reason("duplicate"))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::ItemNotOpen { id: got } if *got == id(1)),
        "{err:?}"
    );
    let posts = appended(&server).await;
    assert_eq!(posts.len(), 2);
    assert_eq!(
        posts[1]["expected_version"], 4,
        "dismiss retries whoever wrote the newest event"
    );
}

#[tokio::test]
async fn refused_inputs_send_nothing() {
    let server = MockServer::start().await;
    let seams = Seams::new(ts(NOW), vec!["not-a-ulid".to_string()]);
    let q = queue(&server, &seams, &["urgent", "default"]);

    let err = q.enqueue(NewItem::new().lane("bulk")).await.unwrap_err();
    assert!(
        matches!(err, Error::InvalidQueueInput { field: "lane" }),
        "{err:?}"
    );
    let err = q
        .enqueue(NewItem::new().rank(1_000_000_000))
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::InvalidQueueInput { field: "rank" }),
        "{err:?}"
    );
    let err = q
        .enqueue(NewItem::new().data(json!([1])))
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::InvalidQueueInput { field: "data" }),
        "{err:?}"
    );
    let err = q
        .enqueue(NewItem::new().reference(&"r".repeat(257)))
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::InvalidQueueInput { field: "ref" }),
        "{err:?}"
    );
    let err = q.enqueue(NewItem::new()).await.unwrap_err();
    assert!(
        matches!(err, Error::InvalidQueueInput { field: "id" }),
        "{err:?}"
    );
    let item = within(q.work(WorkOptions::new("worker 1")).next()).await;
    assert!(
        matches!(
            item,
            Some(Err(Error::InvalidQueueInput { field: "worker" }))
        ),
        "{item:?}"
    );
    let err = q
        .list(ListOptions::lane("urgent").limit(501))
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::InvalidQueueInput { field: "limit" }),
        "{err:?}"
    );

    for lanes in [vec![], vec!["Urgent"], vec!["a", "a"], vec!["a:b"]] {
        let err = client(&server)
            .queue("triage", seams.options(&lanes))
            .unwrap_err();
        assert!(
            matches!(err, Error::InvalidQueueInput { field: "lanes" }),
            "{lanes:?}: {err:?}"
        );
    }
    let long = "q".repeat(43);
    assert!(client(&server).queue(&long, seams.options(&["a"])).is_err());
    assert!(client(&server)
        .queue(&"q".repeat(42), seams.options(&["a"]))
        .is_ok());

    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn work_never_calls_migrate_view() {
    let server = MockServer::start().await;
    let seams = Seams::new(ts(NOW), vec![]);
    Mock::given(method("GET"))
        .and(path(VIEW))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "view": "queue_triage", "generation": 2, "revision": 9, "ready": true,
            "definition": {"source": {"prefixes": ["queue.triage.item."]}, "key": "{entity_id}", "ops": []}
        })))
        .mount(&server)
        .await;
    let q = queue(&server, &seams, &["urgent"]);
    let mut jobs = q.work(WorkOptions::new("worker-1"));
    let item = within(jobs.next()).await;
    assert!(
        matches!(
            item,
            Some(Err(Error::QueueDefinitionMismatch {
                stored_generation: 2
            }))
        ),
        "{item:?}"
    );
    assert!(within(jobs.next()).await.is_none());
    assert!(received(&server, "PUT", VIEW).await.is_empty());
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

async fn mount_view_not_found(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path(VIEW))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"error": "view_not_found"})))
        .mount(server)
        .await;
}

#[tokio::test]
async fn ensure_view_defines_a_missing_view_once() {
    let server = MockServer::start().await;
    let seams = Seams::new(ts(NOW), vec![]);
    let q = queue(&server, &seams, &["urgent"]);
    mount_view_not_found(&server).await;
    Mock::given(method("PUT"))
        .and(path(VIEW))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"view": "queue_triage", "definition": q.definition(), "generation": 1, "revision": 0, "ready": false}),
        ))
        .mount(&server)
        .await;

    within(q.ensure_view()).await.unwrap();
    within(q.ensure_view()).await.unwrap();

    let puts = received(&server, "PUT", VIEW).await;
    assert_eq!(puts.len(), 1);
    let sent: Value = serde_json::from_slice(&puts[0].body).unwrap();
    assert_eq!(sent, q.definition());
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn ensure_view_leaves_an_equal_view_alone() {
    let server = MockServer::start().await;
    let seams = Seams::new(ts(NOW), vec![]);
    let q = queue(&server, &seams, &["urgent"]);
    mount_view(&server, &q).await;

    within(q.ensure_view()).await.unwrap();

    assert!(received(&server, "PUT", VIEW).await.is_empty());
}

#[tokio::test]
async fn ensure_view_never_replaces_a_different_view() {
    let server = MockServer::start().await;
    let seams = Seams::new(ts(NOW), vec![]);
    Mock::given(method("GET"))
        .and(path(VIEW))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "view": "queue_triage", "generation": 3, "revision": 9, "ready": true,
            "definition": {"source": {"prefixes": ["queue.triage.item."]}, "key": "{entity_id}", "ops": []}
        })))
        .mount(&server)
        .await;
    let q = queue(&server, &seams, &["urgent"]);

    let answer = within(q.ensure_view()).await;

    assert!(
        matches!(
            answer,
            Err(Error::QueueDefinitionMismatch {
                stored_generation: 3
            })
        ),
        "{answer:?}"
    );
    assert!(received(&server, "PUT", VIEW).await.is_empty());
}

#[tokio::test]
async fn ensure_view_without_define_view_does_not_define() {
    let server = MockServer::start().await;
    let seams = Seams::new(ts(NOW), vec![]);
    let q = client(&server)
        .queue("triage", seams.options(&["urgent"]).define_view(false))
        .unwrap();
    mount_view_not_found(&server).await;

    let answer = within(q.ensure_view()).await;

    assert!(matches!(answer, Err(Error::ViewNotDefined)), "{answer:?}");
    assert!(received(&server, "PUT", VIEW).await.is_empty());
}

#[tokio::test]
async fn the_reason_is_cut_at_a_character_boundary() {
    let server = MockServer::start().await;
    let seams = Seams::new(ts(NOW), vec![]);
    let (_q, job) = claimed_job(&server, seams.options(&["urgent"])).await;
    let reason = "€".repeat(400);
    job.fail(FailOptions::new(&reason)).await.unwrap();
    let failed = of_type(&server, "item.retry_scheduled").await;
    let sent = failed[0]["payload"]["reason"].as_str().unwrap();
    assert_eq!(sent.len(), 1023, "341 three-byte characters");
    assert!(reason.starts_with(sent));
}

#[tokio::test]
async fn fail_without_retry_dead_letters() {
    let server = MockServer::start().await;
    let seams = Seams::new(ts(NOW), vec![]);
    let (_q, job) = claimed_job(&server, seams.options(&["urgent"])).await;
    job.fail(FailOptions::new("bad input").retry(false))
        .await
        .unwrap();
    let sent = of_type(&server, "item.dead_lettered").await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["expected_version"], 2);
    assert!(of_type(&server, "item.retry_scheduled").await.is_empty());
}

/// A sleep seam that waits until the test releases it.
fn gated(seams: &Seams, gate: &Arc<Semaphore>) -> QueueOptions {
    let gate = Arc::clone(gate);
    seams.options(&["urgent"]).sleep(move |_| {
        let gate = Arc::clone(&gate);
        Box::pin(async move {
            gate.acquire().await.unwrap().forget();
        })
    })
}

async fn eventually(server: &MockServer, state: &str, count: usize) -> Vec<Value> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let sent = of_type(server, state).await;
        if sent.len() >= count || Instant::now() > deadline {
            return sent;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn progress_keeps_only_the_latest_value_inside_the_window() {
    let server = MockServer::start().await;
    let seams = Seams::new(ts(NOW), vec![]);
    let gate = Arc::new(Semaphore::new(0));
    let (_q, job) = claimed_job(&server, gated(&seams, &gate)).await;

    job.progress(json!({"n": 1})).await.unwrap();
    seams.advance(Duration::from_secs(30));
    job.progress(json!({"n": 2})).await.unwrap();
    seams.advance(Duration::from_secs(10));
    job.progress(json!({"n": 3})).await.unwrap();
    assert_eq!(of_type(&server, "progress.reported").await.len(), 1);

    seams.advance(Duration::from_secs(20));
    gate.add_permits(1);
    let sent = eventually(&server, "progress.reported", 2).await;
    let values: Vec<_> = sent
        .iter()
        .map(|b| b["payload"]["data"]["n"].clone())
        .collect();
    assert_eq!(values, [json!(1), json!(3)]);
    assert!(sent.iter().all(|b| b.get("expected_version").is_none()));
    assert!(sent.iter().all(|b| b["payload"]["seq_at_report"] == 2));
}

#[tokio::test]
async fn complete_discards_pending_progress() {
    let server = MockServer::start().await;
    let seams = Seams::new(ts(NOW), vec![]);
    let gate = Arc::new(Semaphore::new(0));
    let (_q, job) = claimed_job(&server, gated(&seams, &gate)).await;

    job.progress(json!({"n": 1})).await.unwrap();
    seams.advance(Duration::from_secs(10));
    job.progress(json!({"n": 2})).await.unwrap();
    job.complete(CompleteOptions::new()).await.unwrap();
    gate.add_permits(1);
    tokio::time::sleep(Duration::from_millis(200)).await;

    assert_eq!(of_type(&server, "progress.reported").await.len(), 1);
    assert_eq!(of_type(&server, "item.completed").await.len(), 1);
}

#[tokio::test]
async fn the_lease_is_extended_at_half_the_lease() {
    let server = MockServer::start().await;
    let seams = Seams::new(ts(NOW), vec![]);
    let (_q, job) = claimed_job(&server, seams.options(&["urgent"])).await;
    assert_eq!(of_type(&server, "item.claimed").await.len(), 1);

    seams.advance(Duration::from_secs(149));
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        of_type(&server, "item.claimed").await.len(),
        1,
        "not yet due"
    );

    seams.advance(Duration::from_secs(2));
    let claims = eventually(&server, "item.claimed", 2).await;
    assert_eq!(claims.len(), 2, "one auto-extend");
    assert_eq!(claims[1]["expected_version"], 2);
    assert_eq!(claims[1]["payload"]["attempt"], 1);
    assert_eq!(claims[1]["payload"]["worker"], "worker-1");
    assert_eq!(
        claims[1]["payload"]["lease_until"],
        "2026-12-05T10:07:31.000Z"
    );

    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        of_type(&server, "item.claimed").await.len(),
        2,
        "once per half lease"
    );
    job.extend(ExtendOptions::default()).await.unwrap();
    assert_eq!(
        of_type(&server, "item.claimed").await.len(),
        2,
        "an explicit extend inside lease/2 sends nothing"
    );
    assert_eq!(job.version().await, 3);
}

#[tokio::test]
async fn after_a_lost_lease_the_job_sends_nothing() {
    let server = MockServer::start().await;
    let seams = Seams::new(ts(NOW), vec![]);
    Mock::given(method("POST"))
        .and(path(EVENTS))
        .and(body_partial_json(json!({"expected_version": 2})))
        .respond_with(conflict())
        .with_priority(1)
        .mount(&server)
        .await;
    let (_q, job) = claimed_job(&server, seams.options(&["urgent"])).await;
    seams.advance(Duration::from_secs(151));

    let err = job.extend(ExtendOptions::default()).await.unwrap_err();
    assert!(matches!(err, Error::LeaseLost { .. }), "{err:?}");
    let err = job.extend(ExtendOptions::default()).await.unwrap_err();
    assert!(matches!(err, Error::LeaseLost { .. }), "{err:?}");
    let err = job.release().await.unwrap_err();
    assert!(matches!(err, Error::LeaseLost { .. }), "{err:?}");
    assert_eq!(appended(&server).await.len(), 2, "the claim and one extend");
}

#[tokio::test]
async fn a_quota_refusal_of_an_auto_extend_is_not_resent_and_ends_work() {
    let server = MockServer::start().await;
    let seams = Seams::new(ts(NOW), vec![]);
    Mock::given(method("POST"))
        .and(path(EVENTS))
        .and(body_partial_json(json!({"expected_version": 2})))
        .respond_with(ResponseTemplate::new(429).set_body_json(json!({"error": "quota_exceeded"})))
        .with_priority(1)
        .mount(&server)
        .await;
    let q = queue(&server, &seams, &["urgent"]);
    mount_view(&server, &q).await;
    mount_page(&server, "urgent", vec![enqueued("urgent", 1)]).await;
    Mock::given(method("POST"))
        .and(path(EVENTS))
        .respond_with(accepted())
        .mount(&server)
        .await;
    let mut jobs = q.work(WorkOptions::new("worker-1"));
    let _job = within(jobs.next()).await.unwrap().unwrap();

    seams.advance(Duration::from_secs(151));
    let claims = eventually(&server, "item.claimed", 2).await;
    assert_eq!(claims.len(), 2, "the claim and one extend");
    assert_eq!(claims[1]["expected_version"], 2);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(
        of_type(&server, "item.claimed").await.len(),
        2,
        "the quota answer is not resent"
    );

    let item = within(jobs.next()).await;
    assert!(
        matches!(item, Some(Err(Error::QuotaExceeded { status: 429 }))),
        "{item:?}"
    );
    assert!(within(jobs.next()).await.is_none());
    assert_eq!(of_type(&server, "item.claimed").await.len(), 2);
}

#[tokio::test]
async fn a_failed_auto_extend_waits_half_a_lease_before_the_next() {
    let server = MockServer::start().await;
    let seams = Seams::new(ts(NOW), vec![]);
    Mock::given(method("POST"))
        .and(path(EVENTS))
        .and(body_partial_json(json!({"expected_version": 2})))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({"error": "bad_request"})))
        .with_priority(1)
        .mount(&server)
        .await;
    let (_q, _job) = claimed_job(&server, seams.options(&["urgent"])).await;

    seams.advance(Duration::from_secs(151));
    assert_eq!(eventually(&server, "item.claimed", 2).await.len(), 2);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(
        of_type(&server, "item.claimed").await.len(),
        2,
        "no resend inside lease / 2"
    );

    seams.advance(Duration::from_secs(150));
    assert_eq!(
        eventually(&server, "item.claimed", 3).await.len(),
        3,
        "tried again after lease / 2"
    );
}

async fn work_ends_on_a_changes_refusal(answer: ResponseTemplate) -> Error {
    let server = MockServer::start().await;
    let seams = Seams::new(ts(NOW), vec![]);
    let q = queue(&server, &seams, &["urgent"]);
    mount_view(&server, &q).await;
    mount_page(&server, "urgent", vec![]).await;
    Mock::given(method("GET"))
        .and(path(CHANGES))
        .respond_with(answer)
        .mount(&server)
        .await;
    let mut jobs = q.work(WorkOptions::new("worker-1"));
    let err = match within(jobs.next()).await {
        Some(Err(err)) => err,
        other => panic!("expected an error, got {other:?}"),
    };
    assert!(within(jobs.next()).await.is_none());
    assert_eq!(received(&server, "GET", CHANGES).await.len(), 1);
    assert!(seams.sleeps().is_empty(), "no backoff");
    err
}

#[tokio::test]
async fn a_view_not_found_on_changes_ends_work() {
    let err = work_ends_on_a_changes_refusal(
        ResponseTemplate::new(404).set_body_json(json!({"error": "view_not_found"})),
    )
    .await;
    assert!(err.is_not_found(), "{err:?}");
}

#[tokio::test]
async fn an_invalid_view_on_changes_ends_work() {
    let err = work_ends_on_a_changes_refusal(
        ResponseTemplate::new(400)
            .set_body_json(json!({"error": "invalid_view", "detail": "bad key"})),
    )
    .await;
    assert!(
        matches!(&err, Error::InvalidView { detail } if detail == "bad key"),
        "{err:?}"
    );
}

#[tokio::test]
async fn two_work_loops_share_one_held_changes_request() {
    let server = MockServer::start().await;
    let seams = Seams::new(ts(NOW), vec![]);
    let q = queue(&server, &seams, &["urgent"]);
    mount_view(&server, &q).await;
    mount_page(&server, "urgent", vec![]).await;
    Mock::given(method("GET"))
        .and(path(CHANGES))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"view": "queue_triage", "changes": [], "revision": 3, "caught_up": true}))
                .set_delay(Duration::from_secs(3)),
        )
        .mount(&server)
        .await;

    let mut a = q.work(WorkOptions::new("worker-1"));
    let mut b = q.clone().work(WorkOptions::new("worker-2"));
    let polled = tokio::time::timeout(Duration::from_millis(1000), async {
        tokio::join!(a.next(), b.next())
    })
    .await;
    assert!(polled.is_err(), "both loops are still waiting");
    assert_eq!(
        received(&server, "GET", ENTITIES).await.len(),
        2,
        "each loop scanned"
    );
    assert_eq!(
        received(&server, "GET", CHANGES).await.len(),
        1,
        "one held request"
    );
}

#[tokio::test]
async fn default_ids_are_monotonic_ulids() {
    let server = MockServer::start().await;
    let seams = Seams::new(ts(NOW), vec![]);
    let mut options = seams.options(&["urgent"]);
    options.new_id = None;
    let q = client(&server).queue("triage", options).unwrap();
    mount_view(&server, &q).await;
    Mock::given(method("POST"))
        .and(path(EVENTS))
        .respond_with(accepted())
        .mount(&server)
        .await;
    let mut ids = Vec::new();
    for _ in 0..3 {
        ids.push(q.enqueue(NewItem::new().lane("urgent")).await.unwrap().id);
    }
    assert!(ids.iter().all(|id| id.len() == 26), "{ids:?}");
    assert!(
        ids.windows(2).all(|w| w[0] < w[1]),
        "same millisecond, rising: {ids:?}"
    );
    let time_part = &ids[0][..10];
    assert!(ids.iter().all(|id| &id[..10] == time_part));
}
