//! Which tenants event search indexes (ADR-023 section 3).
//!
//! A tenant is enrolled by its first search, and only enrolled tenants'
//! events are sent to the embedder. Enrollment is recorded in the system
//! metadata store under [`SystemDomain::Search`], so a restart folds the same
//! set back; without a system store it is held in memory only.

use crate::{
    domain::{
        entities::Event,
        value_objects::system_stream::{
            SYSTEM_ENTITY_ID_PREFIX, SystemDomain, search_events, system_entity_id_value,
            tenant_events,
        },
    },
    error::Result,
    infrastructure::persistence::SystemMetadataStore,
};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use parking_lot::Mutex;
use std::{collections::HashMap, sync::Arc};

pub const IDLE_DAYS_ENV: &str = "ALLSOURCE_SEARCH_IDLE_DAYS";
pub const DEFAULT_IDLE_DAYS: i64 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TenantSearchState {
    /// Enrolled before this boot and not searched since: its history is not
    /// hydrated or backfilled until its next search; live ingest is indexed.
    Cold,
    Backfilling,
    Ready,
    /// Over its memory share: searches answer from what is indexed.
    Capped,
}

#[derive(Debug)]
struct Tenant {
    state: TenantSearchState,
    last_activity: DateTime<Utc>,
    /// The day a `tenant_searched` (or the enrollment) was last written.
    recorded_day: NaiveDate,
}

pub struct Enrollment {
    system: Option<Arc<SystemMetadataStore>>,
    /// Held across the check and the append, so concurrent first searches of
    /// one tenant write one enrollment.
    tenants: Mutex<HashMap<String, Tenant>>,
}

impl Enrollment {
    pub fn in_memory() -> Self {
        Self {
            system: None,
            tenants: Mutex::new(HashMap::new()),
        }
    }

    /// Folds the Search domain into the enrolled set, every tenant `cold`.
    /// Unenrolls tenants whose deletion the Tenant domain shows, and tenants
    /// idle for `idle` or longer.
    pub fn boot(
        system: Option<Arc<SystemMetadataStore>>,
        now: DateTime<Utc>,
        idle: Duration,
    ) -> Self {
        let Some(store) = system else {
            tracing::warn!(
                "event search enrollment is in memory only: no system metadata store; \
                 tenants re-enroll on their next search after a restart"
            );
            return Self::in_memory();
        };

        let mut folded: HashMap<String, Tenant> = HashMap::new();
        for event in store.read_stream(SystemDomain::Search) {
            let Some((tenant_id, at)) = record(&event) else {
                continue;
            };
            match event.event_type_str() {
                search_events::TENANT_ENROLLED => {
                    folded.insert(
                        tenant_id,
                        Tenant {
                            state: TenantSearchState::Cold,
                            last_activity: at,
                            recorded_day: at.date_naive(),
                        },
                    );
                }
                search_events::TENANT_UNENROLLED => {
                    folded.remove(&tenant_id);
                }
                search_events::TENANT_SEARCHED => {
                    if let Some(tenant) = folded.get_mut(&tenant_id) {
                        tenant.last_activity = tenant.last_activity.max(at);
                        tenant.recorded_day = tenant.recorded_day.max(at.date_naive());
                    }
                }
                _ => {}
            }
        }

        let deleted: HashMap<String, DateTime<Utc>> = store
            .read_stream(SystemDomain::Tenant)
            .into_iter()
            .filter(|e| e.event_type_str() == tenant_events::DELETED)
            .filter_map(|e| Some((resource_id(&e, SystemDomain::Tenant)?, e.timestamp())))
            .collect();

        let enrollment = Self {
            system: Some(store),
            tenants: Mutex::new(HashMap::new()),
        };
        let mut kept = HashMap::new();
        for (tenant_id, tenant) in folded {
            let reason = if deleted
                .get(&tenant_id)
                .is_some_and(|at| *at >= tenant.last_activity)
            {
                Some("tenant deleted")
            } else if now - tenant.last_activity >= idle {
                Some("idle")
            } else {
                None
            };
            match reason {
                Some(reason) => {
                    if let Err(e) =
                        enrollment.write(search_events::TENANT_UNENROLLED, &tenant_id, now)
                    {
                        tracing::warn!(
                            "event search could not unenroll {tenant_id} ({reason}): {e}"
                        );
                    } else {
                        tracing::info!("event search unenrolled tenant {tenant_id}: {reason}");
                    }
                }
                None => {
                    kept.insert(tenant_id, tenant);
                }
            }
        }
        tracing::info!(
            "event search enrollment: {} tenants enrolled, all cold",
            kept.len()
        );
        *enrollment.tenants.lock() = kept;
        enrollment
    }

    #[cfg(test)]
    pub(crate) fn admit(&self, tenant_id: &str, now: DateTime<Utc>) -> Result<TenantSearchState> {
        Ok(self
            .admit_within(tenant_id, now, || true)?
            .expect("room is always granted"))
    }

    /// Admits a search from `tenant_id`, enrolling it on its first search when
    /// `room` allows and moving a `cold` tenant to `backfilling`. Records the
    /// search at most once a day. Returns the tenant's state after admission,
    /// or `None` when it is not enrolled and there is no room: nothing is
    /// written then.
    pub fn admit_within(
        &self,
        tenant_id: &str,
        now: DateTime<Utc>,
        room: impl FnOnce() -> bool,
    ) -> Result<Option<TenantSearchState>> {
        let mut tenants = self.tenants.lock();
        let today = now.date_naive();
        let Some(tenant) = tenants.get_mut(tenant_id) else {
            if !room() {
                return Ok(None);
            }
            self.write(search_events::TENANT_ENROLLED, tenant_id, now)?;
            tracing::info!("event search enrolled tenant {tenant_id}");
            tenants.insert(
                tenant_id.to_string(),
                Tenant {
                    state: TenantSearchState::Backfilling,
                    last_activity: now,
                    recorded_day: today,
                },
            );
            return Ok(Some(TenantSearchState::Backfilling));
        };
        tenant.last_activity = now;
        if tenant.recorded_day < today {
            // A lost activity record only shortens the idle window.
            match self.write(search_events::TENANT_SEARCHED, tenant_id, now) {
                Ok(()) => tenant.recorded_day = today,
                Err(e) => {
                    tracing::warn!("event search could not record a search by {tenant_id}: {e}");
                }
            }
        }
        if tenant.state == TenantSearchState::Cold {
            tenant.state = TenantSearchState::Backfilling;
        }
        Ok(Some(tenant.state))
    }

    /// Marks an enrolled tenant `capped`; returns whether it changed.
    pub fn cap(&self, tenant_id: &str) -> bool {
        match self.tenants.lock().get_mut(tenant_id) {
            Some(tenant) if tenant.state != TenantSearchState::Capped => {
                tenant.state = TenantSearchState::Capped;
                true
            }
            _ => false,
        }
    }

    /// Returns whether the tenant was enrolled.
    pub fn unenroll(&self, tenant_id: &str, now: DateTime<Utc>) -> Result<bool> {
        let mut tenants = self.tenants.lock();
        if !tenants.contains_key(tenant_id) {
            return Ok(false);
        }
        self.write(search_events::TENANT_UNENROLLED, tenant_id, now)?;
        tenants.remove(tenant_id);
        Ok(true)
    }

    pub fn state(&self, tenant_id: &str) -> Option<TenantSearchState> {
        self.tenants.lock().get(tenant_id).map(|t| t.state)
    }

    /// Enrolled and not capped: its events may be sent to the embedder.
    pub fn indexes(&self, tenant_id: &str) -> bool {
        self.state(tenant_id)
            .is_some_and(|s| s != TenantSearchState::Capped)
    }

    pub fn in_state(&self, state: TenantSearchState) -> Vec<String> {
        self.tenants
            .lock()
            .iter()
            .filter(|(_, t)| t.state == state)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Moves each of `tenant_ids` still in `from` to `to`.
    pub fn promote(&self, tenant_ids: &[String], from: TenantSearchState, to: TenantSearchState) {
        let mut tenants = self.tenants.lock();
        for tenant_id in tenant_ids {
            if let Some(tenant) = tenants.get_mut(tenant_id)
                && tenant.state == from
            {
                tenant.state = to;
            }
        }
    }

    pub fn len(&self) -> usize {
        self.tenants.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn write(&self, event_type: &str, tenant_id: &str, at: DateTime<Utc>) -> Result<()> {
        let Some(store) = &self.system else {
            return Ok(());
        };
        store.append_system_event(
            event_type,
            system_entity_id_value(SystemDomain::Search, tenant_id),
            serde_json::json!({ "tenant_id": tenant_id, "at": at }),
            None,
        )?;
        Ok(())
    }
}

/// The tenant and time an enrollment event records; `at` falls back to the
/// event's own timestamp.
fn record(event: &Event) -> Option<(String, DateTime<Utc>)> {
    let payload = event.payload();
    let tenant_id = payload
        .get("tenant_id")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .or_else(|| resource_id(event, SystemDomain::Search))?;
    let at = payload
        .get("at")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_else(|| event.timestamp());
    Some((tenant_id, at))
}

fn resource_id(event: &Event, domain: SystemDomain) -> Option<String> {
    event
        .entity_id_str()
        .strip_prefix(SYSTEM_ENTITY_ID_PREFIX)?
        .strip_prefix(domain.as_str())?
        .strip_prefix(':')
        .map(str::to_string)
}

/// `ALLSOURCE_SEARCH_IDLE_DAYS`, default 30.
pub fn idle_from_env() -> Duration {
    let days = std::env::var(IDLE_DAYS_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|d| *d > 0)
        .unwrap_or(DEFAULT_IDLE_DAYS);
    Duration::days(days)
}

#[cfg(test)]
#[path = "event_search_enrollment_tests.rs"]
mod event_search_enrollment_tests;
