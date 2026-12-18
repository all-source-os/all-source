use super::*;
use crate::ClientConfig;
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::Mutex};
use wiremock::{
    matchers::{method, path},
    Mock, MockServer, Request, Respond, ResponseTemplate,
};

const WORKER: &str = "test-worker";

fn sample_event(entity: &str, event_type: &str, version: i64) -> Event {
    Event {
        id: format!("evt-{entity}-{version}"),
        event_type: event_type.into(),
        entity_id: entity.into(),
        payload: json!({}),
        metadata: json!({}),
        timestamp: "2026-04-17T00:00:00Z".into(),
        version: Some(version),
        tenant_id: None,
        valid_from: None,
        valid_to: None,
    }
}

/// Core's feed and one read model, with the rules from `store_feed.rs`
/// (`tenant_feed_scoped`) and `store_read_model.rs` (`commit_read_model_meta`):
/// a cursor from another epoch or past the head is a 409 `version_conflict`;
/// a commit needs the current revision and a checkpoint inside the current
/// epoch, at or after the model's own unless it resets.
#[derive(Default)]
struct FakeCore {
    epoch: u64,
    events: Vec<Event>,
    revision: u64,
    checkpoint: Option<FeedCursor>,
    rows: BTreeMap<String, Value>,
    feed_failures: usize,
    feed_queries: Vec<BTreeMap<String, String>>,
    commits: Vec<Value>,
}

type Shared = Arc<Mutex<FakeCore>>;

fn conflict(expected: u64, current: u64) -> ResponseTemplate {
    ResponseTemplate::new(409).set_body_json(json!({
        "error": "version_conflict", "expected_version": expected, "current_version": current
    }))
}

struct Feed(Shared);

impl Respond for Feed {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let mut core = self.0.lock().unwrap();
        let query: BTreeMap<String, String> = request.url.query_pairs().into_owned().collect();
        core.feed_queries.push(query.clone());
        if core.feed_failures > 0 {
            core.feed_failures -= 1;
            return ResponseTemplate::new(500).set_body_json(json!({"error": "boom"}));
        }
        let epoch = query
            .get("epoch")
            .map_or(core.epoch, |e| e.parse().unwrap());
        let start: usize = query.get("position").map_or(0, |p| p.parse().unwrap());
        let head = core.events.len();
        if epoch != core.epoch || start > head {
            return conflict(epoch, core.epoch);
        }
        let limit: usize = query.get("limit").map_or(100, |l| l.parse().unwrap());
        let prefixes: Vec<&str> = query
            .get("prefixes")
            .map(|p| p.split(',').filter(|s| !s.is_empty()).collect())
            .unwrap_or_default();
        let mut events = Vec::new();
        let mut positions = Vec::new();
        let mut stop = start;
        while stop < head && events.len() < limit {
            let event = &core.events[stop];
            stop += 1;
            if prefixes.is_empty() || prefixes.iter().any(|p| event.event_type.starts_with(p)) {
                events.push(event.clone());
                positions.push(stop);
            }
        }
        ResponseTemplate::new(200).set_body_json(json!({
            "tenant_id": "t1",
            "cursor": {"epoch": core.epoch, "position": stop},
            "head": {"epoch": core.epoch, "position": head},
            "events": events,
            "positions": positions,
            "caught_up": stop >= head,
        }))
    }
}

struct ModelRead(Shared);

impl Respond for ModelRead {
    fn respond(&self, _: &Request) -> ResponseTemplate {
        let core = self.0.lock().unwrap();
        ResponseTemplate::new(200).set_body_json(json!({
            "revision": core.revision,
            "content_revision": core.revision,
            "checkpoint": core.checkpoint,
            "ready": true,
            "unchanged": false,
            "rows": core.rows,
            "next": null,
        }))
    }
}

struct ModelCommit(Shared);

impl Respond for ModelCommit {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let mut core = self.0.lock().unwrap();
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        core.commits.push(body.clone());
        let commit: ReadModelCommit = serde_json::from_value(body).unwrap();
        if commit.expected_revision != core.revision {
            return conflict(commit.expected_revision, core.revision);
        }
        let outside = commit.checkpoint.epoch != core.epoch
            || commit.checkpoint.position as usize > core.events.len();
        let regresses = !commit.reset
            && core.checkpoint.is_some_and(|old| {
                old.epoch != commit.checkpoint.epoch || old.position > commit.checkpoint.position
            });
        if outside || regresses {
            return ResponseTemplate::new(400).set_body_json(json!({"error": "bad checkpoint"}));
        }
        if commit.reset {
            core.rows.clear();
        }
        for (key, value) in commit.changes {
            match value {
                Some(value) => core.rows.insert(key, value),
                None => core.rows.remove(&key),
            };
        }
        core.revision += 1;
        core.checkpoint = Some(commit.checkpoint);
        ResponseTemplate::new(200).set_body_json(json!({"revision": core.revision}))
    }
}

async fn fake_core(core: FakeCore) -> (MockServer, Shared) {
    let server = MockServer::start().await;
    let shared = Arc::new(Mutex::new(core));
    Mock::given(method("GET"))
        .and(path("/api/v1/event-feed"))
        .respond_with(Feed(Arc::clone(&shared)))
        .mount(&server)
        .await;
    let model = format!("/api/v1/read-models/{WORKER}");
    Mock::given(method("GET"))
        .and(path(model.as_str()))
        .respond_with(ModelRead(Arc::clone(&shared)))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path(model.as_str()))
        .respond_with(ModelCommit(Arc::clone(&shared)))
        .mount(&server)
        .await;
    (server, shared)
}

fn events(n: usize, offset: usize) -> Vec<Event> {
    (offset + 1..=offset + n)
        .map(|i| sample_event(&format!("e{i}"), "test.event", 1))
        .collect()
}

fn core_client(server: &MockServer) -> CoreClient {
    let mut config = ClientConfig::new(&server.uri(), "test");
    config.retry.max_retries = 0;
    config.retry.unavailable_window = Duration::ZERO;
    config.circuit_breaker_threshold = 1000;
    CoreClient::with_config(config).unwrap()
}

/// A worker counting events per entity, flushing every entry.
fn counting_worker(
    server: &MockServer,
    seen: Arc<AtomicU64>,
) -> ProjectionWorker<HashMap<String, u64>> {
    ProjectionWorker::<HashMap<String, u64>>::builder(core_client(server))
        .name(WORKER)
        .event_types(&["test."])
        .reducer(move |state, event| {
            *state.entry(event.entity_id.clone()).or_insert(0) += 1;
            seen.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .state_flush_entities(|state| state.iter().map(|(k, v)| (k.clone(), json!(*v))).collect())
        .poll_interval(Duration::from_millis(10))
        .build()
        .unwrap()
}

async fn wait_for(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[test]
fn builder_requires_name_and_reducer() {
    let dummy = CoreClient::new("http://localhost:1", "k").unwrap();
    let err = ProjectionWorker::<Vec<String>>::builder(dummy.clone())
        .reducer(|_, _| Ok(()))
        .build()
        .err()
        .unwrap();
    assert!(matches!(err, Error::Config(_)));

    let err = ProjectionWorker::<Vec<String>>::builder(dummy)
        .name("w")
        .build()
        .err()
        .unwrap();
    assert!(matches!(err, Error::Config(_)));
}

#[test]
fn builder_refuses_names_core_cannot_hold_as_a_read_model() {
    let dummy = CoreClient::new("http://localhost:1", "k").unwrap();
    let long = "x".repeat(65);
    for name in [
        "",
        "a:b",
        "a/b",
        "view_assets",
        "views_registry",
        "views_index",
        &long,
    ] {
        let err = ProjectionWorker::<Vec<String>>::builder(dummy.clone())
            .name(name)
            .reducer(|_, _| Ok(()))
            .build()
            .err();
        assert!(
            matches!(err, Some(Error::Config(_))),
            "{name:?} was accepted"
        );
    }
}

#[test]
fn builder_refuses_more_prefixes_than_core_accepts() {
    let dummy = CoreClient::new("http://localhost:1", "k").unwrap();
    let nine = ["a", "b", "c", "d", "e", "f", "g", "h", "i"];
    let err = ProjectionWorker::<Vec<String>>::builder(dummy.clone())
        .name("w")
        .event_types(&nine)
        .reducer(|_, _| Ok(()))
        .build()
        .err();
    assert!(matches!(err, Some(Error::Config(_))));

    let long = "p".repeat(129);
    let err = ProjectionWorker::<Vec<String>>::builder(dummy)
        .name("w")
        .event_types(&[&long])
        .reducer(|_, _| Ok(()))
        .build()
        .err();
    assert!(matches!(err, Some(Error::Config(_))));
}

#[test]
fn builder_defaults() {
    let dummy = CoreClient::new("http://localhost:1", "k").unwrap();
    let worker = ProjectionWorker::<Vec<String>>::builder(dummy)
        .name("w")
        .reducer(|_, _| Ok(()))
        .checkpoint_interval(0)
        .build()
        .unwrap();
    assert_eq!(worker.checkpoint_interval, 1);
    assert_eq!(worker.poll_interval, Duration::from_secs(1));
}

#[tokio::test]
async fn first_start_replays_from_the_beginning_and_commits_state_with_the_cursor() {
    let (server, core) = fake_core(FakeCore {
        epoch: 7,
        events: vec![
            sample_event("a", "test.event", 1),
            sample_event("x", "other.event", 1),
            sample_event("b", "test.event", 1),
        ],
        ..FakeCore::default()
    })
    .await;
    let seen = Arc::new(AtomicU64::new(0));
    let handle = counting_worker(&server, Arc::clone(&seen))
        .start()
        .await
        .unwrap();
    wait_for("catch-up commit", || {
        !core.lock().unwrap().commits.is_empty()
    })
    .await;
    assert!(handle.is_caught_up());
    assert_eq!(handle.current_position(), 3);
    handle.stop().await.unwrap();

    let core = core.lock().unwrap();
    let first = &core.feed_queries[0];
    assert!(
        !first.contains_key("epoch") && !first.contains_key("position"),
        "{first:?}"
    );
    assert_eq!(first.get("prefixes").map(String::as_str), Some("test."));
    assert_eq!(
        seen.load(Ordering::SeqCst),
        2,
        "other.event is filtered by Core"
    );
    assert_eq!(
        core.commits[0],
        json!({
            "expected_revision": 0,
            "checkpoint": {"epoch": 7, "position": 3},
            "ready": true,
            "reset": false,
            "changes": {"a": 1, "b": 1}
        })
    );
    assert_eq!(core.commits.len(), 1, "stop commits nothing new");
}

#[tokio::test]
async fn restart_resumes_after_the_committed_cursor_without_double_apply() {
    let (server, core) = fake_core(FakeCore {
        epoch: 7,
        events: events(10, 0),
        ..FakeCore::default()
    })
    .await;

    let run1 = Arc::new(AtomicU64::new(0));
    let handle = counting_worker(&server, Arc::clone(&run1))
        .start()
        .await
        .unwrap();
    wait_for("run 1 caught up", || handle.is_caught_up()).await;
    handle.stop().await.unwrap();
    assert_eq!(run1.load(Ordering::SeqCst), 10);

    core.lock().unwrap().events.extend(events(5, 10));
    let run2 = Arc::new(AtomicU64::new(0));
    let handle = counting_worker(&server, Arc::clone(&run2))
        .start()
        .await
        .unwrap();
    wait_for("run 2 commit", || {
        core.lock().unwrap().checkpoint.map(|c| c.position) == Some(15)
    })
    .await;
    handle.stop().await.unwrap();

    assert_eq!(run2.load(Ordering::SeqCst), 5, "only the 5 new events");
    let core = core.lock().unwrap();
    let resumed = core
        .feed_queries
        .iter()
        .find(|q| q.get("position").map(String::as_str) == Some("10"))
        .expect("run 2 reads from the committed position");
    assert_eq!(resumed.get("epoch").map(String::as_str), Some("7"));
    assert_eq!(core.rows.len(), 15, "run 1 rows kept, run 2 rows added");
}

#[tokio::test]
async fn an_empty_feed_commits_nothing_and_still_reports_caught_up() {
    let (server, core) = fake_core(FakeCore {
        epoch: 7,
        ..FakeCore::default()
    })
    .await;
    let handle = counting_worker(&server, Arc::new(AtomicU64::new(0)))
        .start()
        .await
        .unwrap();
    wait_for("several polls", || {
        core.lock().unwrap().feed_queries.len() >= 3
    })
    .await;
    assert!(handle.is_caught_up());
    handle.stop().await.unwrap();

    let core = core.lock().unwrap();
    assert!(core.commits.is_empty(), "{:?}", core.commits);
    assert!(core.feed_queries[1..]
        .iter()
        .all(|q| q.get("epoch").map(String::as_str) == Some("7")
            && q.get("position").map(String::as_str) == Some("0")));
}

#[tokio::test]
async fn feed_errors_back_off_then_recover() {
    let (server, core) = fake_core(FakeCore {
        epoch: 7,
        events: events(3, 0),
        feed_failures: 3,
        ..FakeCore::default()
    })
    .await;
    let seen = Arc::new(AtomicU64::new(0));
    let started = Instant::now();
    let handle = counting_worker(&server, Arc::clone(&seen))
        .start()
        .await
        .unwrap();
    wait_for("recovery", || handle.is_caught_up()).await;
    // 100ms + 200ms + 400ms between the four attempts.
    assert!(
        started.elapsed() >= Duration::from_millis(700),
        "{:?}",
        started.elapsed()
    );
    handle.stop().await.unwrap();
    assert_eq!(seen.load(Ordering::SeqCst), 3);
    assert_eq!(core.lock().unwrap().checkpoint.map(|c| c.position), Some(3));
}

#[tokio::test]
async fn a_renumbered_feed_rebuilds_state_and_resets_the_model() {
    let (server, core) = fake_core(FakeCore {
        epoch: 8,
        events: events(4, 0),
        revision: 3,
        checkpoint: Some(FeedCursor {
            epoch: 7,
            position: 2,
        }),
        rows: BTreeMap::from([("stale".to_string(), json!(9))]),
        ..FakeCore::default()
    })
    .await;
    let seen = Arc::new(AtomicU64::new(0));
    let handle = counting_worker(&server, Arc::clone(&seen))
        .start()
        .await
        .unwrap();
    wait_for("rebuild commit", || {
        !core.lock().unwrap().commits.is_empty()
    })
    .await;
    handle.stop().await.unwrap();

    let core = core.lock().unwrap();
    assert_eq!(
        seen.load(Ordering::SeqCst),
        4,
        "all of the new epoch, from 0"
    );
    assert_eq!(core.commits[0]["reset"], json!(true));
    assert_eq!(
        core.commits[0]["checkpoint"],
        json!({"epoch": 8, "position": 4})
    );
    assert!(!core.rows.contains_key("stale"));
    assert_eq!(core.rows.len(), 4);
}

#[tokio::test]
async fn without_a_flusher_commits_carry_the_cursor_only() {
    let (server, core) = fake_core(FakeCore {
        epoch: 7,
        events: events(25, 0),
        ..FakeCore::default()
    })
    .await;
    let handle = ProjectionWorker::<u64>::builder(core_client(&server))
        .name(WORKER)
        .reducer(|state, _| {
            *state += 1;
            Ok(())
        })
        .poll_interval(Duration::from_millis(10))
        .build()
        .unwrap()
        .start()
        .await
        .unwrap();
    wait_for("commit", || !core.lock().unwrap().commits.is_empty()).await;
    assert_eq!(*handle.state().read().await, 25);
    handle.stop().await.unwrap();
    let core = core.lock().unwrap();
    assert_eq!(core.commits[0]["changes"], json!({}));
    assert_eq!(
        core.commits[0]["checkpoint"],
        json!({"epoch": 7, "position": 25})
    );
}

#[tokio::test]
async fn checkpoint_interval_commits_during_replay() {
    let (server, core) = fake_core(FakeCore {
        epoch: 7,
        events: events(1200, 0),
        ..FakeCore::default()
    })
    .await;
    let handle = ProjectionWorker::<u64>::builder(core_client(&server))
        .name(WORKER)
        .reducer(|state, _| {
            *state += 1;
            Ok(())
        })
        .checkpoint_interval(500)
        .poll_interval(Duration::from_millis(10))
        .build()
        .unwrap()
        .start()
        .await
        .unwrap();
    wait_for("caught up", || handle.is_caught_up()).await;
    handle.stop().await.unwrap();
    let core = core.lock().unwrap();
    let positions: Vec<Value> = core
        .commits
        .iter()
        .map(|c| c["checkpoint"]["position"].clone())
        .collect();
    // Pages of 500: commits at 500 and 1000 by count, 1200 on reaching the head.
    assert_eq!(positions, [json!(500), json!(1000), json!(1200)]);
}

#[tokio::test]
async fn state_too_big_for_one_commit_carries_the_cursor_on_the_last_commit_only() {
    let (server, core) = fake_core(FakeCore {
        epoch: 7,
        events: events(600, 0),
        ..FakeCore::default()
    })
    .await;
    let handle = counting_worker(&server, Arc::new(AtomicU64::new(0)))
        .start()
        .await
        .unwrap();
    wait_for("caught up", || handle.is_caught_up()).await;
    handle.stop().await.unwrap();
    let core = core.lock().unwrap();
    let checkpoints: Vec<Value> = core
        .commits
        .iter()
        .map(|c| c["checkpoint"].clone())
        .collect();
    // The first page passes checkpoint_interval (100): 500 rows at 500. Reaching
    // the head commits 600 rows as 500 at the old checkpoint, then 100 at 600.
    assert_eq!(
        checkpoints,
        [
            json!({"epoch": 7, "position": 500}),
            json!({"epoch": 7, "position": 500}),
            json!({"epoch": 7, "position": 600}),
        ]
    );
    assert_eq!(core.rows.len(), 600);
}

#[tokio::test]
async fn reducer_error_stops_the_worker_without_committing_past_it() {
    let (server, core) = fake_core(FakeCore {
        epoch: 7,
        events: vec![
            sample_event("good", "test.event", 1),
            sample_event("bad", "test.event", 1),
        ],
        ..FakeCore::default()
    })
    .await;
    let mut handle = ProjectionWorker::<u64>::builder(core_client(&server))
        .name(WORKER)
        .reducer(|_, event| {
            if event.entity_id == "bad" {
                Err(Error::Config("nope".into()))
            } else {
                Ok(())
            }
        })
        .poll_interval(Duration::from_millis(10))
        .build()
        .unwrap()
        .start()
        .await
        .unwrap();
    let task = handle.task.take().unwrap();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("worker task ends")
        .unwrap();
    assert!(core.lock().unwrap().commits.is_empty());
}

#[tokio::test]
async fn deduplicates_events_by_version_per_entity() {
    let (server, _core) = fake_core(FakeCore {
        epoch: 7,
        events: vec![
            sample_event("entity-a", "test.event", 1),
            sample_event("entity-a", "test.event", 2),
            sample_event("entity-a", "test.event", 2),
            sample_event("entity-b", "test.event", 1),
            sample_event("entity-a", "test.event", 1),
        ],
        ..FakeCore::default()
    })
    .await;
    let seen = Arc::new(AtomicU64::new(0));
    let handle = counting_worker(&server, Arc::clone(&seen))
        .start()
        .await
        .unwrap();
    wait_for("caught up", || handle.is_caught_up()).await;
    handle.stop().await.unwrap();
    assert_eq!(seen.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn a_concurrent_writer_is_retried_once_after_rereading_the_revision() {
    let (server, core) = fake_core(FakeCore {
        epoch: 7,
        events: events(2, 0),
        ..FakeCore::default()
    })
    .await;
    let mut worker = counting_worker(&server, Arc::new(AtomicU64::new(0)));
    let mut progress = worker.load_progress().await.unwrap();
    assert!(worker.poll_once(&mut progress).await.is_ok());
    // Another writer commits first.
    core.lock().unwrap().revision = 1;
    worker.commit(&mut progress, true).await.unwrap();

    let core = core.lock().unwrap();
    assert_eq!(core.commits.len(), 2, "one conflict plus one retry");
    assert_eq!(core.commits[1]["expected_revision"], json!(1));
    assert_eq!(progress.revision, 2);
    assert_eq!(progress.committed, progress.cursor);
}

#[test]
fn backoff_grows_exponentially_and_clamps() {
    let mut b = ExpBackoff::new();
    let d1 = b.next();
    let d2 = b.next();
    let d3 = b.next();
    assert!(d2 > d1, "d2 ({d2:?}) should exceed d1 ({d1:?})");
    assert!(d3 > d2);
    for _ in 0..20 {
        let _ = b.next();
    }
    assert!(b.next() <= Duration::from_secs(30));
}

#[test]
fn backoff_resets_on_success() {
    let mut b = ExpBackoff::new();
    b.next();
    b.next();
    b.reset();
    assert_eq!(b.next(), Duration::from_millis(100));
}

#[tokio::test]
#[allow(deprecated)]
async fn run_with_stream_applies_events_to_memory_only() {
    use crate::ws::{StreamItem, StreamMode, StreamedEvent};
    let (server, core) = fake_core(FakeCore::default()).await;
    let mut worker = counting_worker(&server, Arc::new(AtomicU64::new(0)));
    let items = vec![
        Ok(StreamItem::Event(StreamedEvent {
            position: Some(1),
            event: sample_event("a", "test.event", 1),
            mode: StreamMode::Replay,
        })),
        Ok(StreamItem::ReplayComplete { replayed: 1 }),
        Ok(StreamItem::Event(StreamedEvent {
            position: None,
            event: sample_event("b", "test.event", 1),
            mode: StreamMode::Live,
        })),
    ];
    worker
        .run_with_stream(futures_util::stream::iter(items))
        .await
        .unwrap();
    assert_eq!(worker.state().read().await.len(), 2);
    assert!(server.received_requests().await.unwrap().is_empty());
    assert!(core.lock().unwrap().commits.is_empty());
}
