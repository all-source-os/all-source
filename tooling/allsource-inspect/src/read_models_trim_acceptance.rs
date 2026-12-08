//! `read-models --trim-acceptance`: runs the read-model trim pass on a scratch
//! copy of one tenant's archive and compares each model's restore before and
//! after it.

use crate::{
    read_models_check_trim::{
        copy_tree, elapsed_ms, entity_payloads, parquet_files, refuse_overlap,
    },
    text_storage::tree_bytes,
};
use allsource_core::{
    infrastructure::persistence::{
        ArchiveReadLimits,
        storage_model_journal::{self as journal, IndexEntry, Outcome},
        storage_trim::TrimLimits,
        storage_trim_pass::{PassOptions, TrimPassState, run_pass},
    },
    store::{EventStore, EventStoreConfig, read_model::ReadModel},
};
use anyhow::{Context, bail};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
    time::{Duration, Instant},
};
use uuid::Uuid;

/// The server's pass deadline (`ArchiveReadLimits::maintenance_listing`).
const PASS_DEADLINE: Duration = Duration::from_secs(240);
/// Production's strict archive limits (`apps/core/fly.toml`), under which the
/// restore runs; the library defaults are smaller.
const STRICT_DECODED_BYTES: u64 = 805_306_368;
const STRICT_TIMEOUT: Duration = Duration::from_secs(60);

pub struct Options<'a> {
    /// Archive root, laid out `<tenant>/<yyyy-mm>/*.parquet`. Never written.
    pub storage: &'a Path,
    pub tenant: &'a str,
    /// Empty or absent directory that receives the copy the pass trims.
    pub scratch: &'a Path,
}

#[derive(Serialize, Default, Debug)]
pub struct ModelAcceptance {
    pub entity: String,
    pub revision_before: u64,
    pub revision_after: u64,
    /// SHA-256 of the restored rows and their versions.
    pub digest_before: String,
    pub digest_after: String,
    /// Every field the fold produces compares equal.
    pub same_fold_state: bool,
    /// The restore's error under the library's default strict archive limits,
    /// or `None` when it succeeds there too.
    pub default_limits_error_before: Option<String>,
    pub default_limits_error_after: Option<String>,
}

#[derive(Serialize, Default, Debug)]
pub struct PassSummary {
    pub files_rewritten: u64,
    pub rows_removed: u64,
    pub refused: BTreeMap<String, u64>,
    pub skipped: BTreeMap<String, u64>,
    pub unindexed_files: u64,
    pub unreachable_bytes: u64,
    pub wall_ms: u64,
}

#[derive(Serialize, Default, Debug)]
pub struct Report {
    pub tenant: String,
    pub models: Vec<ModelAcceptance>,
    pub pass: PassSummary,
    /// Parsed-tree bytes of every archived read-model commit, one copy per id:
    /// what a hydration of the tenant decodes for them.
    pub commit_tree_bytes_before: u64,
    pub commit_tree_bytes_after: u64,
    /// Tree bytes of the commits below each model's newest archived reset.
    pub candidate_tree_bytes: u64,
}

pub fn trim_acceptance(options: &Options<'_>) -> anyhow::Result<Report> {
    refuse_overlap(options.storage, options.scratch)?;
    let copy = options.scratch.join(options.tenant);
    if copy.exists() {
        bail!(
            "{} already exists; --scratch must not hold this tenant",
            copy.display()
        );
    }
    copy_tree(&options.storage.join(options.tenant), &copy)?;

    let before = survey(options.scratch, options.tenant)?;
    let started = Instant::now();
    let leader = || true;
    let pass = run_pass(
        options.scratch,
        &mut TrimPassState::default(),
        &PassOptions {
            deadline: started + PASS_DEADLINE,
            is_leader: &leader,
            limits: TrimLimits::default(),
        },
        || (),
        |_| (),
    )?;
    let wall_ms = elapsed_ms(started);
    let after = survey(options.scratch, options.tenant)?;

    let mut models = Vec::new();
    for (entity, restored) in &before.models {
        let trimmed = after
            .models
            .get(entity)
            .with_context(|| format!("{entity} has no commits after the trim"))?;
        models.push(ModelAcceptance {
            entity: entity.clone(),
            revision_before: restored.revision,
            revision_after: trimmed.revision,
            digest_before: digest(restored)?,
            digest_after: digest(trimmed)?,
            same_fold_state: restored.same_fold_state(trimmed),
            default_limits_error_before: before
                .default_limits_errors
                .get(entity)
                .cloned()
                .flatten(),
            default_limits_error_after: after.default_limits_errors.get(entity).cloned().flatten(),
        });
    }
    let labels = |counts: &BTreeMap<&'static str, u64>| {
        counts
            .iter()
            .map(|(reason, count)| ((*reason).to_owned(), *count))
            .collect()
    };
    Ok(Report {
        tenant: options.tenant.to_owned(),
        models,
        pass: PassSummary {
            files_rewritten: pass.files_rewritten,
            rows_removed: pass.rows_removed,
            refused: labels(&pass.refused),
            skipped: labels(&pass.skipped),
            unindexed_files: pass.unindexed_files,
            unreachable_bytes: pass.unreachable_bytes,
            wall_ms,
        },
        commit_tree_bytes_before: before.tree_bytes,
        commit_tree_bytes_after: after.tree_bytes,
        candidate_tree_bytes: before.candidate_tree_bytes,
    })
}

struct Survey {
    models: BTreeMap<String, ReadModel>,
    default_limits_errors: BTreeMap<String, Option<String>>,
    tree_bytes: u64,
    candidate_tree_bytes: u64,
}

/// Restores every model of the tenant through Core's own restore path, on a
/// fresh read-only store over `root`, and measures the archived commit trees.
fn survey(root: &Path, tenant: &str) -> anyhow::Result<Survey> {
    let tenant_root = root.join(tenant);
    let index = match journal::index_tenant(
        &parquet_files(&tenant_root)?,
        Instant::now() + PASS_DEADLINE,
        &ArchiveReadLimits::maintenance_file(),
        &ArchiveReadLimits::maintenance_batch(),
    )? {
        Ok(index) => index,
        Err(skip) => bail!("archive changed while it was indexed: {skip:?}"),
    };
    let mut by_entity: BTreeMap<&str, Vec<&IndexEntry>> = BTreeMap::new();
    for entry in &index.entries {
        by_entity.entry(&entry.entity).or_default().push(entry);
    }
    let candidates: HashSet<Uuid> = journal::verdicts(&index.entries)
        .into_iter()
        .filter_map(|verdict| match verdict.outcome {
            Outcome::Trim { candidates, .. } => Some(candidates),
            _ => None,
        })
        .flatten()
        .map(|(_, id)| id)
        .collect();

    let mut defaults = EventStoreConfig::with_persistence(root);
    defaults.read_only = true;
    let default_store = EventStore::with_config(defaults);
    let mut config = EventStoreConfig::with_persistence(root);
    config.read_only = true;
    config.strict_archive_limits.max_uncompressed_bytes = STRICT_DECODED_BYTES;
    config.strict_archive_limits.timeout = STRICT_TIMEOUT;
    let store = EventStore::with_config(config);
    let mut survey = Survey {
        models: BTreeMap::new(),
        default_limits_errors: BTreeMap::new(),
        tree_bytes: 0,
        candidate_tree_bytes: 0,
    };
    for (entity, entries) in by_entity {
        for ((_, id), payload) in &entity_payloads(&entries, entity)? {
            let tree = tree_bytes(payload);
            survey.tree_bytes += tree;
            if candidates.contains(id) {
                survey.candidate_tree_bytes += tree;
            }
        }
        let model = store
            .restore_read_model_entity(tenant, entity)
            .with_context(|| format!("Core cannot restore {entity}"))?;
        survey.models.insert(entity.to_owned(), model);
        let under_defaults = default_store
            .restore_read_model_entity(tenant, entity)
            .err()
            .map(|error| error.to_string());
        survey
            .default_limits_errors
            .insert(entity.to_owned(), under_defaults);
    }
    Ok(survey)
}

fn digest(model: &ReadModel) -> anyhow::Result<String> {
    let mut hash = Sha256::new();
    hash.update(serde_json::to_vec(&(&model.rows, model.versions()))?);
    Ok(format!("{:x}", hash.finalize()))
}

#[cfg(test)]
#[path = "read_models_trim_acceptance_tests.rs"]
mod tests;
