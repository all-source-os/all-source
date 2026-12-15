//! Where a tenant's backfill reads from: its history hydrated with
//! `ensure_tenant_loaded`, then paged through its feed, 500 events at most
//! per page (ADR-023 section 3).

use crate::{
    domain::entities::Event,
    error::{AllSourceError, Result},
    store::{
        EventStore,
        feed::{FeedCursor, MODEL_EVENT},
    },
};

pub const PAGE: usize = 500;

/// One page of a tenant's history.
pub struct BackfillPage {
    pub events: Vec<Event>,
    pub cursor: FeedCursor,
    pub caught_up: bool,
}

pub trait BackfillSource: Send + Sync {
    /// Makes the tenant's history resident. Sync I/O: call off the workers.
    fn load(&self, tenant_id: &str) -> Result<()>;

    /// Sync I/O: call off the workers.
    fn page(&self, tenant_id: &str, cursor: Option<FeedCursor>) -> Result<BackfillPage>;
}

impl BackfillSource for EventStore {
    fn load(&self, tenant_id: &str) -> Result<()> {
        self.ensure_tenant_loaded(tenant_id)
    }

    fn page(&self, tenant_id: &str, cursor: Option<FeedCursor>) -> Result<BackfillPage> {
        let page = self.tenant_feed(tenant_id, cursor, PAGE)?;
        Ok(BackfillPage {
            events: page
                .events
                .into_iter()
                .filter(|dto| dto.event_type != MODEL_EVENT)
                .map(|dto| {
                    Event::reconstruct_from_strings(
                        dto.id,
                        dto.event_type,
                        dto.entity_id,
                        dto.tenant_id,
                        dto.payload,
                        dto.timestamp,
                        dto.metadata,
                        dto.version,
                    )
                })
                .collect(),
            cursor: page.cursor,
            caught_up: page.caught_up,
        })
    }
}

/// The feed rebuilt or lost its index under the cursor: page again from the
/// start. Already indexed events are skipped, so nothing is indexed twice.
pub fn restart_from_start(err: &AllSourceError) -> bool {
    matches!(err, AllSourceError::StorageError(m) if m.ends_with("; retry"))
}
