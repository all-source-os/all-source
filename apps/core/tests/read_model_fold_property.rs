//! A reset clears the model, so folding a journal from revision 0 and from its
//! newest reset gives the same state. The read-model trim relies on this to
//! drop every commit below that reset.

use allsource_core::store::{
    feed::FeedCursor,
    read_model::{ModelCommit, fold_journal},
};
use proptest::prelude::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Debug, Clone)]
struct Step {
    reset: bool,
    changes: BTreeMap<String, Option<Value>>,
}

fn step() -> impl Strategy<Value = Step> {
    let change = (0u8..6, proptest::option::of(0i64..1_000))
        .prop_map(|(key, value)| (format!("k{key}"), value.map(|v| json!(v))));
    (
        prop::bool::weighted(0.2),
        prop::collection::vec(change, 0..4),
    )
        .prop_map(|(reset, changes)| Step {
            reset,
            changes: changes.into_iter().collect(),
        })
}

fn payloads(steps: &[Step]) -> Vec<Value> {
    steps
        .iter()
        .enumerate()
        .map(|(revision, step)| {
            serde_json::to_value(ModelCommit {
                expected_revision: revision as u64,
                checkpoint: FeedCursor::default(),
                ready: revision % 2 == 0,
                reset: step.reset,
                prune: false,
                changes: step.changes.clone(),
            })
            .unwrap()
        })
        .collect()
}

fn newest_reset(steps: &[Step]) -> Option<usize> {
    steps.iter().rposition(|step| step.reset)
}

proptest! {
    #[test]
    fn fold_from_zero_equals_fold_from_the_newest_reset(
        steps in prop::collection::vec(step(), 1..40)
    ) {
        let journal = payloads(&steps);
        let from_zero = fold_journal(0, &journal).unwrap();
        if let Some(r) = newest_reset(&steps) {
            let from_reset = fold_journal(r as u64, &journal[r..]).unwrap();
            prop_assert!(from_zero.same_fold_state(&from_reset));
        }
    }

    #[test]
    fn a_break_below_the_newest_reset_does_not_stop_the_fold_from_it(
        steps in prop::collection::vec(step(), 2..40),
        broken in 0usize..40,
    ) {
        let Some(r) = newest_reset(&steps).filter(|r| *r > 0) else {
            return Ok(());
        };
        let mut journal = payloads(&steps);
        let broken = broken % r;
        journal[broken] = json!({"expected_revision": 9_999_999, "changes": {}});
        prop_assert!(fold_journal(0, &journal).is_err());
        prop_assert!(fold_journal(r as u64, &journal[r..]).is_ok());
    }
}
