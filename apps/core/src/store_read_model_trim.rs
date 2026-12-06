use super::EventStore;
use crate::{
    error::Result,
    infrastructure::{
        persistence::{
            ArchiveReadLimits,
            storage_trim::TrimLimits,
            storage_trim_pass::{self, PassOptions, PassReport, TrimPassState},
        },
        web::api_v1::{AtomicNodeRole, NodeRole},
    },
};
use std::time::Instant;

#[cfg(test)]
#[path = "store_read_model_trim_tests.rs"]
mod tests;

impl EventStore {
    /// One read-model trim pass over this store's archive. Only the server
    /// binary starts it, on the leader, after the compaction sweep. With a cold
    /// tier configured it trims nothing, since it drops rows without archiving
    /// them.
    pub fn trim_read_models(
        &self,
        state: &mut TrimPassState,
        options: &PassOptions<'_>,
    ) -> Result<PassReport> {
        let report = if self
            .compaction_manager()
            .is_some_and(|manager| manager.config().archive.is_some())
        {
            let mut report = PassReport::default();
            report.skipped.insert("cold_tier", 1);
            report
        } else if let Some(storage) = self.parquet_storage() {
            let root = storage.read().storage_dir().to_path_buf();
            storage_trim_pass::run_pass(
                &root,
                state,
                options,
                || storage.read(),
                |tenant| self.begin_archive_rename(tenant),
            )?
        } else {
            return Ok(PassReport::default());
        };
        self.metrics().record_read_model_trim(
            &report.skipped,
            &report.refused,
            report.files_rewritten,
            report.rows_removed,
            report.unindexed_files,
            report.unreachable_bytes,
        );
        Ok(report)
    }

    /// The compaction tick's trim: one pass with the server's 240 s deadline,
    /// leader status read from `role` before each tenant. `role` is the atomic
    /// `promote_handler` writes, so a follower promoted at runtime trims from
    /// the next tick.
    pub fn trim_read_models_on_tick(
        &self,
        role: &AtomicNodeRole,
        state: &mut TrimPassState,
    ) -> Result<PassReport> {
        let is_leader = || role.load() == NodeRole::Leader;
        self.trim_read_models(
            state,
            &PassOptions {
                deadline: Instant::now() + ArchiveReadLimits::maintenance_listing().timeout,
                is_leader: &is_leader,
                limits: TrimLimits::default(),
            },
        )
    }
}
