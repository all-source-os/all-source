//! The three signing domains are durable, verbatim and fold apart: a
//! checkpoint and a restart keep every event, and a read of one domain never
//! returns another's.

use allsource_core::{
    domain::value_objects::{
        EntityId, EventType,
        system_stream::{
            SystemDomain, kms_events, signature_events, signing_grant_events, signing_grant_id,
            system_entity_id, system_entity_id_value,
        },
    },
    infrastructure::persistence::{
        SystemCheckpointSettings, SystemCheckpointer, SystemMetadataStore,
    },
};
use serde_json::json;
use std::{path::Path, sync::Arc};
use tempfile::TempDir;

const SIGNING: [SystemDomain; 3] = [
    SystemDomain::Kms,
    SystemDomain::SigningGrant,
    SystemDomain::Signature,
];

fn append_round(store: &SystemMetadataStore, round: u32) {
    let key_id = uuid::Uuid::new_v4().to_string();
    store
        .append_system_event(
            kms_events::KEY_IMPORTED,
            system_entity_id_value(SystemDomain::Kms, &key_id),
            json!({"key_id": key_id, "tenant_id": "t", "round": round}),
            None,
        )
        .unwrap();
    store
        .append_system_event(
            kms_events::KEY_DISABLED,
            system_entity_id_value(SystemDomain::Kms, &key_id),
            json!({"key_id": key_id, "round": round}),
            None,
        )
        .unwrap();

    let grant = signing_grant_id("t", &format!("client-{round}"), "thumb");
    store
        .append_system_event(
            signing_grant_events::ADDED,
            system_entity_id_value(SystemDomain::SigningGrant, &grant),
            json!({"tenant_id": "t", "role": "request", "round": round}),
            None,
        )
        .unwrap();

    let request_id = uuid::Uuid::new_v4().to_string();
    for event_type in [signature_events::REQUESTED, signature_events::ISSUED] {
        store
            .append_system_event(
                event_type,
                system_entity_id_value(SystemDomain::Signature, &request_id),
                json!({"request_id": request_id, "round": round}),
                None,
            )
            .unwrap();
    }
}

fn counts(store: &SystemMetadataStore) -> [usize; 3] {
    SIGNING.map(|domain| store.read_stream(domain).len())
}

fn assert_no_crossing(store: &SystemMetadataStore) {
    for domain in SIGNING {
        let prefix = format!("_system.{}.", domain.as_str());
        let entity_prefix = format!("_system:{}:", domain.as_str());
        for event in store.read_stream(domain) {
            assert!(
                event.event_type_str().starts_with(&prefix),
                "{} read under {}",
                event.event_type_str(),
                domain.as_str()
            );
            assert!(event.entity_id_str().starts_with(&entity_prefix));
        }
    }
}

fn reopen(dir: &Path) -> SystemMetadataStore {
    SystemMetadataStore::new(dir).unwrap()
}

#[test]
fn signing_domains_survive_checkpoint_and_restart_verbatim() {
    let dir = TempDir::new().unwrap();
    {
        let store = Arc::new(SystemMetadataStore::new(dir.path()).unwrap());
        append_round(&store, 1);
        append_round(&store, 2);
        let checkpointer =
            SystemCheckpointer::new(Arc::clone(&store), SystemCheckpointSettings::default());
        checkpointer.checkpoint().unwrap().expect("a checkpoint");
        append_round(&store, 3);
        assert_eq!(counts(&store), [6, 3, 6]);
    }

    let store = reopen(dir.path());
    let checkpoint = store.loaded_checkpoint().expect("booted from a checkpoint");
    for domain in SIGNING {
        let in_checkpoint = checkpoint
            .verbatim
            .iter()
            .filter(|(_, e)| {
                e.entity_id_str()
                    .starts_with(&format!("_system:{}:", domain.as_str()))
            })
            .count();
        assert!(in_checkpoint > 0, "{} not verbatim", domain.as_str());
        assert!(store.folded(domain).is_none());
    }
    assert_eq!(
        counts(&store),
        [6, 3, 6],
        "every event resident after restart"
    );
    assert_no_crossing(&store);

    drop(store);
    let store = Arc::new(reopen(dir.path()));
    append_round(&store, 4);
    SystemCheckpointer::new(Arc::clone(&store), SystemCheckpointSettings::default())
        .checkpoint()
        .unwrap();
    drop(store);
    let store = reopen(dir.path());
    assert_eq!(
        counts(&store),
        [8, 4, 8],
        "a second checkpoint keeps the first's events"
    );
}

#[test]
fn no_domain_name_prefixes_another() {
    let names: Vec<&str> = SystemDomain::all()
        .iter()
        .map(SystemDomain::as_str)
        .collect();
    for a in &names {
        for b in &names {
            if a != b {
                assert!(!b.starts_with(a), "{a} prefixes {b}");
            }
        }
    }
}

#[test]
fn entity_ids_stay_within_128_at_maximum_input_lengths() {
    let tenant = "t".repeat(128);
    let client_id = format!("{}:{}", "c".repeat(100), "k".repeat(99));
    let thumbprint = "x".repeat(43);
    let grant = signing_grant_id(&tenant, &client_id, &thumbprint);
    assert_eq!(grant.len(), 32);
    assert!(
        grant
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    );
    assert_ne!(grant, signing_grant_id(&tenant, &client_id, "y"));

    let ids = [
        system_entity_id(SystemDomain::SigningGrant, &grant),
        system_entity_id(SystemDomain::Kms, &uuid::Uuid::new_v4().to_string()),
        system_entity_id(SystemDomain::Signature, &uuid::Uuid::new_v4().to_string()),
    ];
    for id in ids {
        assert!(id.len() <= 128, "{id}");
        EntityId::new(id).unwrap();
    }
}

#[test]
fn every_signing_event_type_is_valid_and_in_its_domain() {
    let types = [
        (SystemDomain::Kms, kms_events::KEY_CREATED),
        (SystemDomain::Kms, kms_events::KEY_IMPORTED),
        (SystemDomain::Kms, kms_events::KEY_DISABLED),
        (SystemDomain::Kms, kms_events::KEY_ENABLED),
        (SystemDomain::SigningGrant, signing_grant_events::ADDED),
        (SystemDomain::SigningGrant, signing_grant_events::REVOKED),
        (SystemDomain::Signature, signature_events::REQUESTED),
        (SystemDomain::Signature, signature_events::ISSUED),
        (SystemDomain::Signature, signature_events::REJECTED),
        (SystemDomain::Signature, signature_events::CANCELLED),
        (SystemDomain::Signature, signature_events::EXPIRED),
    ];
    for (domain, event_type) in types {
        EventType::new(event_type.to_string()).unwrap();
        assert!(event_type.starts_with(&format!("_system.{}.", domain.as_str())));
    }
}
