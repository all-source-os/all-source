//! Approval-gated signing (ADR-026): Ed25519 keys held in Core's KMS, signing
//! grants, and signature requests that sign only after an approval.
//!
//! Keys, grants and requests are system events on the tenant's home Core.
//! The lifecycle fold is system metadata kept by Core, like the auth
//! repository's users and keys, not a per-tenant projection.

pub mod config;
pub mod error;
pub mod grants;
pub mod keys;
pub mod requests;

pub use config::{Clock, MasterKey, SigningConfig, SystemClock};
pub use error::{SigningError, SigningResult};
pub use grants::{GrantView, Principal, SigningRole};
pub use keys::{AdminActor, SigningKeyView, unwrap_seed, wrap_seed};
pub use requests::{
    ApproveRequest, Approver, ApproverInput, FileRequest, HistoryEntry, ListFilter, OnBehalfOf,
    RejectRequest, RequestPage, RequestState, RequestView,
};

use crate::{
    domain::value_objects::system_stream::SystemDomain,
    infrastructure::{
        persistence::SystemMetadataStore,
        security::signing_tokens::{AssertionReplayGuard, SigningTokenKeys},
    },
    security::{KmsConfig, LocalKms},
};
use dashmap::{DashMap, DashSet};
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::sync::{Mutex, OwnedMutexGuard};

/// The signing service, or why there is none. Routes answer the refusal.
#[derive(Clone)]
pub enum SigningAvailability {
    Ready(Arc<SigningService>),
    Unavailable(SigningError),
}

impl SigningAvailability {
    /// Builds the service when the store and every key are present; logs the
    /// refusal once otherwise.
    pub fn build(
        store: Option<Arc<SystemMetadataStore>>,
        config: SigningConfig,
        clock: Arc<dyn Clock>,
    ) -> Self {
        if let Some(refusal) = config.refusal(store.is_some()) {
            tracing::warn!(
                code = refusal.code(),
                "approval-gated signing off: {refusal}"
            );
            return Self::Unavailable(refusal);
        }
        let store = store.expect("refusal checks the store");
        let master = config
            .master_key
            .clone()
            .expect("refusal checks the master key");
        Self::Ready(Arc::new(SigningService::boot(store, master, config, clock)))
    }

    pub fn service(&self) -> Result<&Arc<SigningService>, SigningError> {
        match self {
            Self::Ready(service) => Ok(service),
            Self::Unavailable(refusal) => Err(refusal.clone()),
        }
    }
}

pub struct SigningService {
    store: Arc<SystemMetadataStore>,
    kms: LocalKms,
    master: MasterKey,
    tokens: SigningTokenKeys,
    clock: Arc<dyn Clock>,
    sweep_interval: Duration,
    keys: DashMap<String, keys::KeyRecord>,
    grants: DashMap<grants::GrantKey, GrantView>,
    requests: DashMap<String, requests::RequestRecord>,
    /// Held across a request's fold check and append (invariant 2).
    request_locks: DashMap<String, Arc<Mutex<()>>>,
    replay: AssertionReplayGuard,
    /// Resident signing events per tenant, for the retention gauge.
    resident: DashMap<String, u64>,
    /// `(tenant, jti)` of every recorded signing-admin change.
    admin_jtis: DashSet<(String, String)>,
    /// Held across a tenant's fold check and append (ADR-026 invariant 3).
    tenant_locks: DashMap<String, Arc<Mutex<()>>>,
}

impl SigningService {
    fn boot(
        store: Arc<SystemMetadataStore>,
        master: MasterKey,
        config: SigningConfig,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let service = Self {
            kms: LocalKms::new(KmsConfig::default()),
            master,
            tokens: config.tokens,
            clock,
            sweep_interval: config.sweep_interval.unwrap_or(config::DEFAULT_SWEEP),
            keys: DashMap::new(),
            grants: DashMap::new(),
            requests: DashMap::new(),
            request_locks: DashMap::new(),
            replay: AssertionReplayGuard::new(),
            resident: DashMap::new(),
            admin_jtis: DashSet::new(),
            tenant_locks: DashMap::new(),
            store,
        };
        service.fold_keys(&service.store.read_stream(SystemDomain::Kms));
        service.fold_grants(&service.store.read_stream(SystemDomain::SigningGrant));
        service.fold_requests(&service.store.read_stream(SystemDomain::Signature));
        tracing::info!(
            keys = service.keys.len(),
            grants = service.grants.len(),
            requests = service.requests.len(),
            "approval-gated signing ready"
        );
        service
    }

    pub fn tokens(&self) -> &SigningTokenKeys {
        &self.tokens
    }

    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    pub fn sweep_interval(&self) -> Duration {
        self.sweep_interval
    }

    pub(crate) async fn lock_tenant(&self, tenant_id: &str) -> KeyedLockGuard<'_> {
        KeyedLockGuard::acquire(&self.tenant_locks, tenant_id).await
    }

    pub(crate) async fn lock_request(&self, request_id: &str) -> KeyedLockGuard<'_> {
        KeyedLockGuard::acquire(&self.request_locks, request_id).await
    }

    /// Request and tenant lock entries currently allocated. Each entry is
    /// dropped when its last holder or waiter releases it, so this is zero
    /// whenever no signing write is in flight.
    pub fn lock_entries(&self) -> usize {
        self.request_locks.len() + self.tenant_locks.len()
    }

    /// The `assertion_jti`s of recent signing writes (invariant 7).
    pub fn replay_guard(&self) -> &AssertionReplayGuard {
        &self.replay
    }

    pub(super) fn count_event(&self, tenant_id: &str) {
        *self.resident.entry(tenant_id.to_string()).or_default() += 1;
    }

    /// Resident signing events per tenant: every key, grant and request
    /// event is kept (verbatim domains).
    pub fn resident_events(&self) -> Vec<(String, u64)> {
        self.resident
            .iter()
            .map(|e| (e.key().clone(), *e.value()))
            .collect()
    }

    fn record_admin_jti(&self, tenant_id: &str, payload: &Value) {
        if let Some(jti) = payload.get("admin_jti").and_then(Value::as_str) {
            self.mark_admin_jti(tenant_id, jti);
        }
    }

    fn mark_admin_jti(&self, tenant_id: &str, jti: &str) {
        self.admin_jtis
            .insert((tenant_id.to_string(), jti.to_string()));
    }

    fn admin_jti_spent(&self, tenant_id: &str, jti: &str) -> bool {
        self.admin_jtis
            .contains(&(tenant_id.to_string(), jti.to_string()))
    }

    /// A signing-admin token applies at most once (ADR-026 invariant 3).
    fn refuse_used_admin_jti(&self, tenant_id: &str, jti: &str) -> SigningResult<()> {
        if self.admin_jti_spent(tenant_id, jti) {
            return Err(SigningError::SigningAdminRequired(
                "signing-admin token already used".into(),
            ));
        }
        Ok(())
    }
}

/// A per-key mutex guard that removes its map entry when the last holder or
/// waiter lets go. Without it, every request id a principal names, existing
/// or not, would leave an entry behind for the life of the process.
pub(crate) struct KeyedLockGuard<'a> {
    guard: Option<OwnedMutexGuard<()>>,
    locks: &'a DashMap<String, Arc<Mutex<()>>>,
    key: String,
}

impl<'a> KeyedLockGuard<'a> {
    async fn acquire(locks: &'a DashMap<String, Arc<Mutex<()>>>, key: &str) -> Self {
        // Built before the wait, so a caller dropped while queued still
        // prunes the entry it created.
        let mut this = Self {
            guard: None,
            locks,
            key: key.to_string(),
        };
        let lock = locks.entry(this.key.clone()).or_default().clone();
        this.guard = Some(lock.lock_owned().await);
        this
    }
}

impl Drop for KeyedLockGuard<'_> {
    fn drop(&mut self) {
        // Release first so the guard's own `Arc` no longer counts. A waiter
        // cloned its `Arc` under the same shard lock `remove_if` takes, so a
        // count of one means the map holds the only reference.
        drop(self.guard.take());
        self.locks
            .remove_if(&self.key, |_, lock| Arc::strong_count(lock) == 1);
    }
}
