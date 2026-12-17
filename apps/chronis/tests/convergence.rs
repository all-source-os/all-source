use allsource_core::embedded::{Config, EmbeddedCore, IngestEvent, Query};
use chronis::domain::order_key::{ArrivalOrder, WriterTime};
use serde_json::json;

const NONCE: &str = "0123456789abcdef0123456789abcdef";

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
