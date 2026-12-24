//! Recall when a newer node replaces older ones.
//!
//! Twenty notes say "we use mysql"; a newer one says "from 2027 we're on
//! postgres" and supersedes them. A query worded like the old notes must
//! answer with the new one. Every test embeds fixed 4-dim vectors, so the
//! semantic arm runs without an embedding model on disk.

use serde_json::json;

use crate::prime::{
    Prime, SUPERSEDES,
    types::{AsOf, RecallQuery, Retrieval, node_entity_id},
};

const MYSQL_QUERY: [f32; 4] = [1.0, 0.0, 0.0, 0.0];

async fn note(prime: &Prime, text: &str, tenant: Option<&str>, vector: [f32; 4]) -> String {
    let mut props = json!({ "name": text });
    if let Some(t) = tenant {
        props["tenant_id"] = json!(t);
    }
    let id = prime.add_node("note", props).await.unwrap();
    let entity = node_entity_id("note", id.as_str());
    prime
        .embed(&entity, Some(text), vector.to_vec())
        .await
        .unwrap();
    entity
}

/// A mysql note: close to the query, each one slightly different.
fn mysql_vector(i: usize) -> [f32; 4] {
    [1.0, 0.01 * i as f32, 0.0, 0.0]
}

/// The postgres note: far enough from the query that twenty mysql notes
/// outrank it on similarity alone.
const POSTGRES_VECTOR: [f32; 4] = [0.4, 0.9, 0.0, 0.0];

async fn mysql_notes(prime: &Prime, n: usize) -> Vec<String> {
    let mut ids = Vec::with_capacity(n);
    for i in 0..n {
        ids.push(note(prime, &format!("we use mysql ({i})"), None, mysql_vector(i)).await);
    }
    ids
}

async fn postgres_superseding(prime: &Prime, old: &[String]) -> String {
    let id = prime
        .add_node_superseding(
            "note",
            json!({ "name": "from 2027 we're on postgres" }),
            None,
            None,
            old,
        )
        .await
        .unwrap();
    let entity = node_entity_id("note", id.as_str());
    prime
        .embed(&entity, Some("postgres"), POSTGRES_VECTOR.to_vec())
        .await
        .unwrap();
    entity
}

fn query(depth: usize) -> RecallQuery {
    RecallQuery {
        vector: Some(MYSQL_QUERY.to_vec()),
        depth,
        top_k: 10,
        ..RecallQuery::default()
    }
}

fn ids(result: &crate::prime::types::RecallResult) -> Vec<String> {
    result
        .nodes
        .iter()
        .map(|sn| node_entity_id(&sn.node.node_type, sn.node.id.as_str()))
        .collect()
}

#[tokio::test]
async fn a_superseding_note_replaces_twenty_older_ones() {
    let prime = Prime::open_in_memory().await.unwrap();
    let mysql = mysql_notes(&prime, 20).await;
    let postgres = postgres_superseding(&prime, &mysql).await;

    for depth in [0, 1] {
        let result = prime.recall(query(depth)).await.unwrap();
        assert_eq!(result.retrieval, Retrieval::Semantic);
        let got = ids(&result);
        assert_eq!(got, vec![postgres.clone()], "depth {depth}: {got:?}");
        let top = &result.nodes[0];
        assert_eq!(top.supersedes.len(), 20, "one per replaced candidate");
        assert!(top.superseded_by.is_empty());
    }
}

#[tokio::test]
async fn the_replacement_scores_at_least_as_high_as_what_it_replaced() {
    let prime = Prime::open_in_memory().await.unwrap();
    let mysql = mysql_notes(&prime, 3).await;
    let before = prime.recall(query(0)).await.unwrap();
    let best_old = before.nodes[0].score;

    postgres_superseding(&prime, &mysql).await;
    let after = prime.recall(query(0)).await.unwrap();
    assert_eq!(after.nodes.len(), 1);
    assert!(after.nodes[0].score >= best_old);
}

#[tokio::test]
async fn partial_supersession_keeps_the_notes_not_replaced() {
    let prime = Prime::open_in_memory().await.unwrap();
    let mysql = mysql_notes(&prime, 6).await;
    let postgres = postgres_superseding(&prime, &mysql[..3]).await;

    let got = ids(&prime.recall(query(0)).await.unwrap());
    assert!(got.contains(&postgres));
    for old in &mysql[..3] {
        assert!(!got.contains(old), "replaced note {old} returned");
    }
    for kept in &mysql[3..] {
        assert!(got.contains(kept), "unreplaced note {kept} dropped");
    }
}

#[tokio::test]
async fn a_chain_resolves_to_its_newest_node() {
    let prime = Prime::open_in_memory().await.unwrap();
    let a = note(&prime, "we use mysql", None, mysql_vector(0)).await;
    let b = note(&prime, "we use mariadb", None, [0.0, 0.0, 1.0, 0.0]).await;
    let c = note(&prime, "we use postgres", None, [0.0, 0.0, 0.0, 1.0]).await;
    prime.add_edge(&b, &a, SUPERSEDES, None).await.unwrap();
    prime.add_edge(&c, &b, SUPERSEDES, None).await.unwrap();

    let result = prime.recall(query(0)).await.unwrap();
    assert_eq!(ids(&result), vec![c]);
    let mut replaced = result.nodes[0].supersedes.clone();
    replaced.sort();
    let mut want = vec![a, b];
    want.sort();
    assert_eq!(replaced, want, "both links of the chain were candidates");
}

#[tokio::test]
async fn a_supersession_cycle_replaces_nothing() {
    let prime = Prime::open_in_memory().await.unwrap();
    let a = note(&prime, "we use mysql", None, mysql_vector(0)).await;
    let b = note(&prime, "we use mysql 8", None, mysql_vector(1)).await;
    prime.add_edge(&b, &a, SUPERSEDES, None).await.unwrap();
    prime.add_edge(&a, &b, SUPERSEDES, None).await.unwrap();

    let mut got = ids(&prime.recall(query(0)).await.unwrap());
    got.sort();
    let mut want = vec![a, b];
    want.sort();
    assert_eq!(got, want);
}

#[tokio::test]
async fn a_cycle_with_an_exit_resolves_to_the_exit() {
    let prime = Prime::open_in_memory().await.unwrap();
    let a = note(&prime, "we use mysql", None, mysql_vector(0)).await;
    let b = note(&prime, "we use mysql 8", None, mysql_vector(1)).await;
    prime.add_edge(&b, &a, SUPERSEDES, None).await.unwrap();
    prime.add_edge(&a, &b, SUPERSEDES, None).await.unwrap();
    let postgres = postgres_superseding(&prime, std::slice::from_ref(&b)).await;

    assert_eq!(ids(&prime.recall(query(0)).await.unwrap()), vec![postgres]);
}

#[tokio::test]
async fn include_superseded_returns_both_and_says_why() {
    let prime = Prime::open_in_memory().await.unwrap();
    let mysql = mysql_notes(&prime, 1).await;
    let postgres = postgres_superseding(&prime, &mysql).await;

    let result = prime
        .recall(RecallQuery {
            include_superseded: true,
            ..query(0)
        })
        .await
        .unwrap();
    let got = ids(&result);
    assert!(
        got.contains(&postgres) && got.contains(&mysql[0]),
        "{got:?}"
    );
    let old = result
        .nodes
        .iter()
        .find(|sn| node_entity_id("note", sn.node.id.as_str()) == mysql[0])
        .unwrap();
    assert_eq!(old.superseded_by, vec![postgres.clone()]);
    let new = result
        .nodes
        .iter()
        .find(|sn| node_entity_id("note", sn.node.id.as_str()) == postgres)
        .unwrap();
    assert_eq!(new.supersedes, mysql);
}

#[tokio::test]
async fn recall_at_before_the_supersedes_edge_returns_the_old_fact() {
    let prime = Prime::open_in_memory().await.unwrap();
    let mysql = note(&prime, "we use mysql", None, mysql_vector(0)).await;
    let postgres = note(&prime, "from 2027 we're on postgres", None, POSTGRES_VECTOR).await;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let before_edge = chrono::Utc::now();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    prime
        .add_edge(&postgres, &mysql, SUPERSEDES, None)
        .await
        .unwrap();

    let then = prime
        .recall_at(query(0), AsOf::recorded(before_edge))
        .await
        .unwrap();
    assert!(ids(&then).contains(&mysql), "{:?}", ids(&then));

    let now = prime.recall(query(0)).await.unwrap();
    assert!(!ids(&now).contains(&mysql));
    assert!(ids(&now).contains(&postgres));
}

#[tokio::test]
async fn recall_at_after_the_edge_drops_the_old_fact() {
    let prime = Prime::open_in_memory().await.unwrap();
    let mysql = mysql_notes(&prime, 3).await;
    let postgres = postgres_superseding(&prime, &mysql).await;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    let at = AsOf::recorded(chrono::Utc::now());
    assert_eq!(
        ids(&prime.recall_at(query(0), at).await.unwrap()),
        vec![postgres]
    );
}

#[tokio::test]
async fn superseding_another_tenants_node_is_refused() {
    let prime = Prime::open_in_memory().await.unwrap();
    let theirs = note(&prime, "we use mysql", Some("tenant-a"), mysql_vector(0)).await;

    let write = prime
        .add_node_superseding(
            "note",
            json!({ "name": "we're on postgres", "tenant_id": "tenant-b" }),
            None,
            None,
            std::slice::from_ref(&theirs),
        )
        .await;
    assert!(write.is_err(), "cross-tenant supersede accepted");
    assert!(
        prime.nodes_by_type("note").len() == 1,
        "a refused write still created its node"
    );

    let mine = note(
        &prime,
        "we're on postgres",
        Some("tenant-b"),
        POSTGRES_VECTOR,
    )
    .await;
    assert!(
        prime
            .add_edge(&mine, &theirs, SUPERSEDES, None)
            .await
            .is_err(),
        "cross-tenant supersedes edge accepted"
    );

    let result = prime
        .recall(RecallQuery {
            tenant: Some("tenant-a".into()),
            ..query(0)
        })
        .await
        .unwrap();
    assert_eq!(ids(&result), vec![theirs]);
}

#[tokio::test]
async fn superseding_a_missing_node_is_refused() {
    let prime = Prime::open_in_memory().await.unwrap();
    let write = prime
        .add_node_superseding(
            "note",
            json!({ "name": "we're on postgres" }),
            None,
            None,
            &["node:note:does-not-exist".to_string()],
        )
        .await;
    assert!(write.is_err());
    assert!(prime.nodes_by_type("note").is_empty());
}

#[tokio::test]
async fn similar_lists_the_nearest_same_type_nodes() {
    let prime = Prime::open_in_memory().await.unwrap();
    let mysql = mysql_notes(&prime, 7).await;
    let other_type = prime
        .add_node("person", json!({ "name": "we use mysql" }))
        .await
        .unwrap();
    prime
        .embed(
            &node_entity_id("person", other_type.as_str()),
            None,
            MYSQL_QUERY.to_vec(),
        )
        .await
        .unwrap();
    let far = note(&prime, "lunch is at noon", None, [0.0, 0.0, 0.0, 1.0]).await;

    let similar = prime.similar_nodes("note", &MYSQL_QUERY, None, None, 5, 0.8);
    assert_eq!(similar.len(), 5);
    for s in &similar {
        assert!(mysql.contains(&s.entity_id), "{s:?}");
        assert!(s.similarity >= 0.8);
        assert!(s.text.contains("mysql"));
    }
    assert!(!similar.iter().any(|s| s.entity_id == far));

    let excluded = prime.similar_nodes("note", &MYSQL_QUERY, None, Some(&mysql[0]), 50, 0.8);
    assert_eq!(excluded.len(), 6);
}

#[tokio::test]
async fn similar_stays_inside_the_tenant() {
    let prime = Prime::open_in_memory().await.unwrap();
    let a = note(&prime, "we use mysql", Some("tenant-a"), mysql_vector(0)).await;
    note(&prime, "we use mysql", Some("tenant-b"), mysql_vector(1)).await;

    let similar = prime.similar_nodes("note", &MYSQL_QUERY, Some("tenant-a"), None, 5, 0.5);
    assert_eq!(similar.len(), 1);
    assert_eq!(similar[0].entity_id, a);
}
