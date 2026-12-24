use super::*;
use crate::prime::{facade::Prime, schema::EnforcementMode};
use std::sync::Mutex;
use wiremock::{
    Mock, MockServer, Request, Respond, ResponseTemplate,
    matchers::{method, path},
};

/// Posted events, returned by the query endpoint the way Core returns them,
/// so a forced re-hydrate sees what was written.
#[derive(Clone, Default)]
struct CoreEvents(Arc<Mutex<Vec<Value>>>);

impl Respond for CoreEvents {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let mut events = self.0.lock().unwrap();
        if req.method.as_str() == "POST" {
            let body: Value = serde_json::from_slice(&req.body).unwrap_or_default();
            let n = events.len();
            events.push(json!({
                "id": format!("00000000-0000-0000-0000-{:012}", n + 1),
                "event_type": body["event_type"],
                "entity_id": body["entity_id"],
                "tenant_id": body["tenant_id"],
                "payload": body.get("payload").cloned().unwrap_or_else(|| json!({})),
                "metadata": body["metadata"],
                "timestamp": format!("2026-06-06T00:{:02}:{:02}Z", n / 60, n % 60),
                "version": 1,
            }));
            return ResponseTemplate::new(200).set_body_json(json!({"ok": true}));
        }
        let filters: Vec<(String, String)> = req
            .url
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        let matching: Vec<Value> = events
            .iter()
            .filter(|e| {
                filters.iter().all(|(k, v)| match k.as_str() {
                    "entity_id" | "event_type" | "tenant_id" => e[k.as_str()] == *v,
                    "event_type_prefix" => e["event_type"]
                        .as_str()
                        .is_some_and(|t| t.starts_with(v.as_str())),
                    _ => true,
                })
            })
            .cloned()
            .collect();
        let count = matching.len();
        ResponseTemplate::new(200).set_body_json(json!({"events": matching, "count": count}))
    }
}

async fn empty_core() -> MockServer {
    let server = MockServer::start().await;
    let events = CoreEvents::default();
    Mock::given(method("GET"))
        .and(path("/api/v1/events/query"))
        .respond_with(events.clone())
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/events"))
        .respond_with(events)
        .mount(&server)
        .await;
    server
}

async fn posted_events(server: &MockServer) -> Vec<Value> {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|r| r.method.as_str() == "POST")
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect()
}

fn hosted(server: &MockServer) -> HostedPrime {
    HostedPrime::connect(server.uri(), None, 8, Duration::from_mins(1))
}

const PERSON: &str = r#"{"properties": {"age": {"kind": "integer", "min": 0, "max": 150}}}"#;

#[tokio::test]
async fn hosted_and_embedded_refuse_the_same_invalid_write_identically() {
    let server = empty_core().await;
    let h = hosted(&server);
    let schema: Value = serde_json::from_str(PERSON).unwrap();
    h.register_kind("t", SchemaKind::Node, "person", schema.clone())
        .await
        .unwrap();
    h.set_enforcement("t", EnforcementMode::Strict)
        .await
        .unwrap();

    let embedded = Prime::open_in_memory().await.unwrap();
    embedded
        .register_kind(SchemaKind::Node, "person", schema)
        .await
        .unwrap();
    embedded
        .set_enforcement(EnforcementMode::Strict)
        .await
        .unwrap();

    for props in [
        json!({"age": "old"}),
        json!({"age": 151}),
        json!({"age": 1.5}),
    ] {
        let hosted_err = h.add_node("t", "person", props.clone()).await.unwrap_err();
        let embedded_err = embedded.add_node("person", props).await.unwrap_err();
        let AllSourceError::ValidationError(hosted_msg) = hosted_err else {
            panic!("hosted refusal must be a validation error: {hosted_err}");
        };
        assert_eq!(Some(hosted_msg), embedded_err.validation_message());
    }

    let hosted_unknown = h.add_node("t", "gadget", json!({})).await.unwrap_err();
    let embedded_unknown = embedded.add_node("gadget", json!({})).await.unwrap_err();
    assert_eq!(
        hosted_unknown.to_string(),
        format!(
            "Validation error: {}",
            embedded_unknown.validation_message().unwrap()
        )
    );
}

#[tokio::test]
async fn hosted_tenant_less_reads_and_writes_are_refused_before_any_core_call() {
    let server = empty_core().await;
    let h = hosted(&server);
    for tenant in ["", "  "] {
        assert!(h.tenant_graph(tenant).await.is_err());
        assert!(h.get_node(tenant, "node:a:1").await.is_err());
        assert!(h.search(tenant, "a").await.is_err());
        assert!(h.stats(tenant).await.is_err());
        assert!(h.history(tenant, "node:a:1").await.is_err());
        assert!(h.full_graph(tenant, None, None).await.is_err());
        assert!(h.kinds(tenant).await.is_err());
        assert!(h.observations(tenant, "node:a:1").await.is_err());
        assert!(h.projection_defs(tenant).await.is_err());
        assert!(
            h.neighbors(tenant, "node:a:1", None, Direction::Both)
                .await
                .is_err()
        );
        let err = h.add_node(tenant, "a", json!({})).await.unwrap_err();
        assert!(err.to_string().contains("authenticated tenant"), "{err}");
    }
    let requests = server.received_requests().await.unwrap_or_default();
    assert!(requests.is_empty(), "no request may reach Core unscoped");
}

#[tokio::test]
async fn hosted_invalid_confidence_appends_no_event() {
    let server = empty_core().await;
    let h = hosted(&server);
    for bad in [1.5, -0.1, f64::NAN] {
        let err = h
            .add_node_asserted(
                "t",
                "person",
                json!({}),
                Some(Assertion::agent().with_confidence(bad)),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("assertion.confidence"), "{err}");
    }
    assert!(posted_events(&server).await.is_empty());
}

#[tokio::test]
async fn hosted_refuses_an_extraction_that_does_not_name_its_run_and_source() {
    let server = empty_core().await;
    let h = hosted(&server);
    for (assertion, field) in [
        (
            Assertion::extraction().with_derived_from(vec!["https://example.com/a".into()]),
            "assertion.run_id",
        ),
        (
            Assertion::extraction().with_run_id("run-1"),
            "assertion.derived_from",
        ),
        (
            Assertion::extraction()
                .with_run_id("run-1")
                .with_derived_from(vec![" ".into()]),
            "assertion.derived_from",
        ),
    ] {
        let err = h
            .add_node_asserted("t", "person", json!({}), Some(assertion))
            .await
            .unwrap_err();
        assert!(err.to_string().contains(field), "{err}");
    }
    assert!(posted_events(&server).await.is_empty());

    h.add_node_asserted(
        "t",
        "person",
        json!({}),
        Some(
            Assertion::extraction()
                .with_run_id("run-1")
                .with_derived_from(vec!["https://example.com/a".into()]),
        ),
    )
    .await
    .unwrap();
    let posted = posted_events(&server).await;
    assert_eq!(posted[0]["metadata"]["assertion"]["run_id"], "run-1");
    assert_eq!(
        posted[0]["metadata"]["assertion"]["derived_from"],
        json!(["https://example.com/a"])
    );
}

#[tokio::test]
async fn a_tenant_that_never_set_a_mode_is_warned_and_never_refused() {
    let server = empty_core().await;
    let h = hosted(&server);
    h.add_node("t", "gadget", json!({})).await.unwrap();
    h.add_edge("t", "node:gadget:missing", "node:gadget:gone", "uses", None)
        .await
        .expect("warn refuses nothing, missing endpoints included");

    let posted = posted_events(&server).await;
    assert_eq!(posted.len(), 2);
    assert_eq!(
        posted[0]["metadata"]["validation_warnings"][0]["field"],
        "node_type"
    );
    assert_eq!(
        posted[1]["metadata"]["validation_warnings"][0]["field"],
        "relation"
    );
}

#[tokio::test]
async fn hosted_records_the_server_stamped_principal_beside_the_claimed_actor() {
    let server = empty_core().await;
    let h = hosted(&server);
    h.add_node_asserted(
        "t",
        "person",
        json!({"name": "A"}),
        Some(
            Assertion::agent()
                .with_actor("claimed")
                .with_recorded_by("user-42"),
        ),
    )
    .await
    .unwrap();
    let posted = posted_events(&server).await;
    let assertion = &posted[0]["metadata"]["assertion"];
    assert_eq!(assertion["actor"], "claimed");
    assert_eq!(assertion["recorded_by"], "user-42");
    let decoded = Assertion::from_metadata(Some(&posted[0]["metadata"]));
    assert_eq!(decoded.recorded_by.as_deref(), Some("user-42"));
}

#[tokio::test]
async fn hosted_write_metadata_matches_the_warm_read() {
    let server = empty_core().await;
    let h = hosted(&server);
    h.add_node_asserted(
        "t",
        "person",
        json!({"name": "A"}),
        Some(Assertion::user().with_actor("ann")),
    )
    .await
    .unwrap();
    let posted = posted_events(&server).await;
    assert_eq!(posted[0]["tenant_id"], "t");
    assert_eq!(posted[0]["metadata"]["assertion"]["source"], "user");
    assert_eq!(posted[0]["metadata"]["assertion"]["actor"], "ann");
    assert_eq!(posted[0]["metadata"]["source_priority"], 1000);
}

#[tokio::test]
async fn hosted_kind_registration_and_enforcement_are_tenant_scoped() {
    let server = empty_core().await;
    let h = hosted(&server);
    h.register_kind(
        "tenant-a",
        SchemaKind::Node,
        "person",
        serde_json::from_str(PERSON).unwrap(),
    )
    .await
    .unwrap();
    h.set_enforcement("tenant-a", EnforcementMode::Strict)
        .await
        .unwrap();

    assert_eq!(h.kinds("tenant-a").await.unwrap().len(), 1);
    assert!(h.kinds("tenant-b").await.unwrap().is_empty());
    assert_eq!(
        h.enforcement("tenant-b").await.unwrap(),
        EnforcementMode::Warn
    );
    h.add_node("tenant-b", "person", json!({"age": "old"}))
        .await
        .expect("tenant-b never set a mode, so it is warned, not refused");
    assert!(
        h.add_node("tenant-a", "person", json!({"age": "old"}))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn hosted_breaking_reregistration_is_refused() {
    let server = empty_core().await;
    let h = hosted(&server);
    h.register_kind(
        "t",
        SchemaKind::Node,
        "person",
        serde_json::from_str(PERSON).unwrap(),
    )
    .await
    .unwrap();
    let err = h
        .register_kind(
            "t",
            SchemaKind::Node,
            "person",
            json!({"properties": {"age": {"kind": "string"}}}),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("kind changed"), "{err}");
    let ok = h
        .register_kind(
            "t",
            SchemaKind::Node,
            "person",
            json!({"properties": {"age": {"kind": "integer", "min": 0, "max": 200}}}),
        )
        .await
        .unwrap();
    assert_eq!(ok.version, 2);
}

#[tokio::test]
async fn a_second_instance_with_a_warm_bundle_sees_nodes_and_kinds_written_by_the_first() {
    let server = empty_core().await;
    let a = hosted(&server);
    let b = hosted(&server);
    b.stats("t").await.unwrap();

    let id = a.add_node("t", "person", json!({"age": 30})).await.unwrap();
    b.update_node(
        "t",
        &node_entity_id("person", id.as_str()),
        json!({"age": 31}),
    )
    .await
    .unwrap();

    a.register_kind(
        "t",
        SchemaKind::Node,
        "person",
        serde_json::from_str(PERSON).unwrap(),
    )
    .await
    .unwrap();
    let err = b
        .register_kind(
            "t",
            SchemaKind::Node,
            "person",
            json!({"properties": {"age": {"kind": "string"}}}),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("kind changed"), "{err}");
}

#[cfg(feature = "prime-vectors")]
#[tokio::test]
async fn hosted_recall_answers_with_the_superseding_node() {
    let server = empty_core().await;
    let h = hosted(&server);
    let mut old = Vec::new();
    for i in 0..5u8 {
        let id = h
            .add_node(
                "t",
                "note",
                json!({ "name": format!("we use mysql ({i})") }),
            )
            .await
            .unwrap();
        let entity = node_entity_id("note", id.as_str());
        h.embed("t", &entity, vec![1.0, 0.01 * f32::from(i), 0.0, 0.0], None)
            .await
            .unwrap();
        old.push(entity);
    }
    let new = h
        .add_node_superseding(
            "t",
            "note",
            json!({ "name": "from 2027 we're on postgres" }),
            None,
            &old,
        )
        .await
        .unwrap();
    let new = node_entity_id("note", new.as_str());
    h.embed("t", &new, vec![0.4, 0.9, 0.0, 0.0], None)
        .await
        .unwrap();

    let got = h
        .recall_scored("t", &[1.0, 0.0, 0.0, 0.0], 5, false)
        .await
        .unwrap();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(node_entity_id("note", got[0].node.id.as_str()), new);
    assert_eq!(got[0].supersedes.len(), 5);

    let history = h
        .recall_scored("t", &[1.0, 0.0, 0.0, 0.0], 5, true)
        .await
        .unwrap();
    assert_eq!(history.len(), 6);
    assert!(
        history
            .iter()
            .filter(|sn| node_entity_id("note", sn.node.id.as_str()) != new)
            .all(|sn| sn.superseded_by == vec![new.clone()])
    );
}

#[tokio::test]
async fn hosted_refuses_to_supersede_another_tenants_node() {
    let server = empty_core().await;
    let h = hosted(&server);
    let theirs = h
        .add_node("tenant-a", "note", json!({ "name": "we use mysql" }))
        .await
        .unwrap();
    let theirs = node_entity_id("note", theirs.as_str());

    let refused = h
        .add_node_superseding(
            "tenant-b",
            "note",
            json!({ "name": "we're on postgres" }),
            None,
            std::slice::from_ref(&theirs),
        )
        .await;
    assert!(refused.is_err());
    assert!(h.search("tenant-b", "note").await.unwrap().is_empty());

    let mine = h
        .add_node("tenant-b", "note", json!({ "name": "we're on postgres" }))
        .await
        .unwrap();
    let mine = node_entity_id("note", mine.as_str());
    assert!(
        h.add_edge("tenant-b", &mine, &theirs, SUPERSEDES, None)
            .await
            .is_err()
    );
}
