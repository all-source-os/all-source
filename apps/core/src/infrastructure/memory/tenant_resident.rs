//! Measured resident bytes per tenant: the sum of `Event::resident_bytes()`
//! over the tenant's events held in memory. The tenant loader's estimate
//! (`estimated_size_bytes`, hydrated events only) read 8.5x low on
//! 2026-10-24; this counts ingested and recovered events too, with the
//! ledger's payload model.
//!
//! Exported labels are tenant fingerprints, never ids, and their number is
//! capped: the largest tenants get their own series, the rest sum into
//! `other`.

use super::ledger::{MapCharge, Owner};
use crate::infrastructure::hash_state::{FastDashMap, fast_dashmap};
use sha2::{Digest, Sha256};
use std::mem::size_of;

/// Series the gauge exports before folding into [`OVERFLOW_LABEL`].
pub const MAX_TENANT_LABELS: usize = 32;

/// Label for tenants past [`MAX_TENANT_LABELS`].
pub const OVERFLOW_LABEL: &str = "other";

pub struct TenantResident {
    bytes: FastDashMap<String, u64>,
    charge: MapCharge,
}

impl TenantResident {
    pub fn new() -> Self {
        Self {
            bytes: fast_dashmap(),
            charge: MapCharge::new(Owner::TenantLoader, size_of::<(String, u64)>()),
        }
    }

    pub fn add(&self, tenant: &str, bytes: u64) {
        self.charge.ensure(
            &self.bytes,
            tenant,
            || tenant.to_string(),
            || 0,
            tenant.len() as u64,
        );
        if let Some(mut held) = self.bytes.get_mut(tenant) {
            *held = held.saturating_add(bytes);
        }
    }

    /// Release `bytes`, dropping the tenant once it holds nothing.
    pub fn sub(&self, tenant: &str, bytes: u64) {
        let empty = self.bytes.get_mut(tenant).is_some_and(|mut held| {
            *held = held.saturating_sub(bytes);
            *held == 0
        });
        if empty {
            self.charge.forget(&self.bytes, tenant, tenant.len() as u64);
        }
    }

    pub fn bytes_for(&self, tenant: &str) -> u64 {
        self.bytes.get(tenant).map_or(0, |held| *held)
    }

    pub fn total_bytes(&self) -> u64 {
        self.bytes.iter().map(|held| *held.value()).sum()
    }

    /// `(label, bytes)` for export: the `cap` largest tenants by fingerprint,
    /// then one `other` row summing the rest when any are left.
    pub fn labelled(&self, cap: usize) -> Vec<(String, u64)> {
        let mut tenants: Vec<(String, u64)> = self
            .bytes
            .iter()
            .map(|held| (held.key().clone(), *held.value()))
            .collect();
        tenants.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let overflow: u64 = tenants.iter().skip(cap).map(|(_, bytes)| *bytes).sum();
        let has_overflow = tenants.len() > cap;
        tenants.truncate(cap);
        let mut rows: Vec<(String, u64)> = tenants
            .into_iter()
            .map(|(tenant, bytes)| (fingerprint(&tenant), bytes))
            .collect();
        if has_overflow {
            rows.push((OVERFLOW_LABEL.to_string(), overflow));
        }
        rows
    }
}

impl Default for TenantResident {
    fn default() -> Self {
        Self::new()
    }
}

/// Six bytes of SHA-256 over the tenant id, the form tenant labels take in
/// logs and metrics.
pub fn fingerprint(tenant: &str) -> String {
    hex::encode(&Sha256::digest(tenant.as_bytes())[..6])
}
