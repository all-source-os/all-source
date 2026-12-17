use allsource_core::{
    application::services::projection::Projection,
    domain::entities::Event,
    embedded::{Config, EmbeddedCore, IngestEvent, Query},
};
use chronis::{
    domain::order_key::{ArrivalOrder, WriterTime},
    infrastructure::projection::TaskProjection,
};
use serde_json::{Value, json};

const NONCE: &str = "0123456789abcdef0123456789abcdef";
const ID: &str = "t-race";

fn at(sec: u32) -> String {
    format!("2026-12-17T10:{:02}:{:02}.000Z", sec / 60, sec % 60)
}

fn nonce(n: u128) -> String {
    format!("{n:032x}")
}

fn ev(event_type: &str, mut payload: Value, stamp: Option<(u32, u128)>) -> Event {
    if let Some((sec, n)) = stamp {
        payload["at"] = json!(at(sec));
        payload["nonce"] = json!(nonce(n));
    }
    Event::reconstruct_from_strings(
        uuid::Uuid::new_v4(),
        event_type.to_string(),
        ID.to_string(),
        "default".to_string(),
        payload,
        chrono::Utc::now(),
        None,
        1,
    )
}

fn created() -> Event {
    ev(
        "task.created",
        json!({"title": "race", "priority": "p2", "task_type": "task"}),
        Some((0, 100)),
    )
}

fn claim(sec: u32, n: u128, agent: &str, lease: u64) -> Event {
    ev(
        "workflow.claimed",
        json!({"agent_id": agent, "lease_secs": lease}),
        Some((sec, n)),
    )
}

fn release(sec: u32, n: u128, agent: &str, claim_id: u128) -> Event {
    ev(
        "workflow.released",
        json!({"agent_id": agent, "claim_id": nonce(claim_id)}),
        Some((sec, n)),
    )
}

/// The pair `cn claim --steal` writes: release at `sec`, claim 1 ms later.
fn steal(sec: u32, release_n: u128, claim_n: u128, agent: &str, victim: u128) -> [Event; 2] {
    let rel = ev(
        "workflow.released",
        json!({"agent_id": agent, "claim_id": nonce(victim), "steal": true,
               "reason": "lease expired"}),
        Some((sec, release_n)),
    );
    let mut cl = ev(
        "workflow.claimed",
        json!({"agent_id": agent, "lease_secs": 60, "pair": nonce(release_n)}),
        Some((sec, claim_n)),
    );
    cl.payload["at"] = json!(format!("{}1Z", &at(sec)[..22]));
    [rel, cl]
}

fn renew(sec: u32, n: u128, agent: &str, claim_id: u128) -> Event {
    ev(
        "workflow.lease.renewed",
        json!({"agent_id": agent, "claim_id": nonce(claim_id)}),
        Some((sec, n)),
    )
}

fn complete(sec: u32, n: u128) -> Event {
    ev(
        "workflow.step.completed",
        json!({"reason": "done"}),
        Some((sec, n)),
    )
}

/// (status, claimed_by, claim_id) after folding `events` in this order.
fn outcome(events: &[&Event]) -> (Value, Value, Value) {
    let proj = TaskProjection::new();
    for e in events {
        proj.process(e).expect("process");
    }
    let row = proj.get_state(ID).expect("row");
    (
        row["status"].clone(),
        row["claimed_by"].clone(),
        row.get("claim_id").cloned().unwrap_or(Value::Null),
    )
}

/// Two stores receive the same events, one in `events` order, one reversed
/// after `task.created`; both must fold to `want`.
fn converge(events: &[Event], want: (Value, Value, Value)) {
    let forward: Vec<&Event> = events.iter().collect();
    let mut backward: Vec<&Event> = events.iter().collect();
    backward[1..].reverse();
    let a = outcome(&forward);
    let b = outcome(&backward);
    assert_eq!(a, b, "stores diverged");
    assert_eq!(a, want);
}

#[test]
fn convergence_steal_steal_release() {
    let [b_rel, b_claim] = steal(100, 10, 11, "b", 1);
    let [c_rel, c_claim] = steal(101, 20, 21, "c", 1);
    let events = [
        created(),
        claim(1, 1, "a", 60),
        b_rel,
        b_claim,
        c_rel,
        c_claim,
        release(200, 30, "b", 11),
    ];
    converge(&events, (json!("open"), Value::Null, Value::Null));

    let without_release = &events[..6];
    converge(
        without_release,
        (json!("in-progress"), json!("b"), json!(nonce(11))),
    );
}

#[test]
fn convergence_steal_vs_late_renewal() {
    let [b_rel, b_claim] = steal(100, 10, 11, "b", 1);
    let events = [
        created(),
        claim(1, 1, "a", 60),
        b_rel,
        b_claim,
        renew(50, 5, "a", 1),
    ];
    converge(&events, (json!("in-progress"), json!("a"), json!(nonce(1))));
}

#[test]
fn convergence_reclaim_by_same_label_then_old_steal() {
    let [b_rel, b_claim] = steal(300, 10, 11, "b", 1);
    let events = [
        created(),
        claim(1, 1, "a", 60),
        release(2, 2, "a", 1),
        claim(250, 3, "a", 60),
        b_rel,
        b_claim,
    ];
    converge(&events, (json!("in-progress"), json!("a"), json!(nonce(3))));
}

#[test]
fn convergence_done_racing_steal() {
    let [b_rel, b_claim] = steal(100, 10, 11, "b", 1);
    for (done_at, finisher) in [(90, "a"), (110, "b")] {
        let events = [
            created(),
            claim(1, 1, "a", 60),
            b_rel.clone(),
            b_claim.clone(),
            complete(done_at, 40),
        ];
        converge(&events, (json!("done"), json!(finisher), Value::Null));
    }
}

#[test]
fn convergence_legacy_claim_released_by_writer_release_without_claim_id() {
    let legacy_claim = ev("workflow.claimed", json!({"agent_id": "old"}), None);
    let rel = ev(
        "workflow.released",
        json!({"agent_id": "new"}),
        Some((5, 2)),
    );
    let unrelated = ev("task.updated", json!({"title": "x"}), Some((3, 3)));
    let one = outcome(&[&created(), &legacy_claim, &rel]);
    let two = outcome(&[&created(), &legacy_claim, &unrelated, &rel]);
    assert_eq!(one, two);
    assert_eq!(one, (json!("open"), Value::Null, Value::Null));

    let held = outcome(&[&created(), &legacy_claim]);
    assert_eq!(held, (json!("in-progress"), json!("old"), Value::Null));
}

/// The writer clock of the 0.10 event is older than the replay, so the
/// record time Core re-stamps on ingest would put it before the 0.9.3 event
/// that preceded it in the stream. The order key must not.
#[tokio::test]
async fn remote_replay_keeps_legacy_then_writer_history_in_stream_order() {
    let stream = [
        (
            "task.created",
            json!({"title": "legacy", "task_type": "task", "priority": "p2"}),
        ),
        (
            "task.updated",
            json!({"title": "renamed", "at": "2020-01-01T00:00:00.000Z", "nonce": NONCE}),
        ),
    ];

    let config = Config::builder()
        .single_tenant(true)
        .build()
        .expect("config");
    let local = EmbeddedCore::open(config).await.expect("core");
    for (event_type, payload) in &stream {
        local
            .ingest(IngestEvent {
                entity_id: "t-conv1",
                event_type,
                payload: payload.clone(),
                metadata: None,
                tenant_id: None,
            })
            .await
            .expect("ingest");
    }

    let replayed = local
        .query(Query::new().entity_id("t-conv1"))
        .await
        .expect("query");
    let types: Vec<&str> = replayed.iter().map(|e| e.event_type.as_str()).collect();
    assert_eq!(types, ["task.created", "task.updated"]);

    let legacy_record_time = WriterTime::from_datetime(replayed[0].timestamp);
    let writer_at = WriterTime::parse("2020-01-01T00:00:00.000Z").expect("at");
    assert!(
        writer_at < legacy_record_time,
        "record time would invert the stream"
    );

    let mut order = ArrivalOrder::new();
    let mut keyed: Vec<_> = replayed
        .iter()
        .map(|e| (order.key_for_payload(&e.payload), e.event_type.as_str()))
        .collect();
    assert!(keyed[0].0.is_inferred());
    assert!(!keyed[1].0.is_inferred());
    keyed.sort_by_key(|(k, _)| *k);
    let folded: Vec<&str> = keyed.iter().map(|(_, t)| *t).collect();
    assert_eq!(folded, ["task.created", "task.updated"]);
}
