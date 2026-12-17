//! Signing grants: which registered client key (`client_id` plus JWK
//! thumbprint) holds which signing role in a tenant. Written only under a
//! signing-admin token.

use super::{
    SigningService,
    error::{SigningError, SigningResult},
    keys::AdminActor,
};
use crate::domain::{
    entities::Event,
    value_objects::system_stream::{
        SystemDomain, signing_grant_events, signing_grant_id, system_entity_id_value,
    },
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SigningRole {
    Request,
    Approve,
    Read,
}

impl SigningRole {
    pub fn parse(role: &str) -> SigningResult<Self> {
        match role {
            "request" => Ok(Self::Request),
            "approve" => Ok(Self::Approve),
            "read" => Ok(Self::Read),
            _ => Err(SigningError::InvalidLabel(
                "role must be request, approve or read".into(),
            )),
        }
    }

    fn opposite(self) -> Option<Self> {
        match self {
            Self::Request => Some(Self::Approve),
            Self::Approve => Some(Self::Request),
            Self::Read => None,
        }
    }
}

/// The registered client key behind a call, as the caller token names it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Principal {
    pub client_id: String,
    pub thumbprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct GrantKey {
    pub tenant_id: String,
    pub client_id: String,
    pub thumbprint: String,
    pub role: SigningRole,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GrantView {
    pub client_id: String,
    pub thumbprint: String,
    pub role: SigningRole,
    pub granted_by: String,
    pub granted_at: DateTime<Utc>,
}

fn validate_principal(client_id: &str, thumbprint: &str) -> SigningResult<()> {
    let printable = |v: &str, max: usize| {
        !v.is_empty() && v.len() <= max && v.bytes().all(|b| (0x21..0x7f).contains(&b))
    };
    if !printable(client_id, 256) || !printable(thumbprint, 128) {
        return Err(SigningError::InvalidLabel(
            "client_id (1 to 256) and thumbprint (1 to 128) must be printable ASCII".into(),
        ));
    }
    Ok(())
}

impl SigningService {
    pub(super) fn fold_grants(&self, events: &[Event]) {
        for event in events {
            let payload = event.payload();
            let text = |f: &str| payload.get(f).and_then(Value::as_str).map(str::to_string);
            let (Some(tenant_id), Some(client_id), Some(thumbprint), Some(role)) = (
                text("tenant_id"),
                text("client_id"),
                text("thumbprint"),
                text("role"),
            ) else {
                tracing::error!(
                    entity = event.entity_id_str(),
                    "unreadable signing grant event skipped"
                );
                continue;
            };
            let Ok(role) = SigningRole::parse(&role) else {
                continue;
            };
            self.record_admin_jti(&tenant_id, payload);
            self.count_event(&tenant_id);
            let key = GrantKey {
                tenant_id,
                client_id,
                thumbprint,
                role,
            };
            match event.event_type_str() {
                signing_grant_events::ADDED => {
                    let view = GrantView {
                        client_id: key.client_id.clone(),
                        thumbprint: key.thumbprint.clone(),
                        role,
                        granted_by: text("by").unwrap_or_default(),
                        granted_at: text("at")
                            .and_then(|at| at.parse().ok())
                            .unwrap_or_else(|| event.timestamp()),
                    };
                    self.grants.insert(key, view);
                }
                signing_grant_events::REVOKED => {
                    self.grants.remove(&key);
                }
                _ => {}
            }
        }
    }

    /// Whether `principal` holds `role` in `tenant_id`.
    pub fn holds(&self, tenant_id: &str, principal: &Principal, role: SigningRole) -> bool {
        self.grants.contains_key(&GrantKey {
            tenant_id: tenant_id.to_string(),
            client_id: principal.client_id.clone(),
            thumbprint: principal.thumbprint.clone(),
            role,
        })
    }

    /// Whether `principal` holds any signing role in `tenant_id`.
    pub fn holds_any(&self, tenant_id: &str, principal: &Principal) -> bool {
        [
            SigningRole::Request,
            SigningRole::Approve,
            SigningRole::Read,
        ]
        .into_iter()
        .any(|role| self.holds(tenant_id, principal, role))
    }

    pub fn list_grants(&self, tenant_id: &str) -> Vec<GrantView> {
        let mut grants: Vec<GrantView> = self
            .grants
            .iter()
            .filter(|g| g.key().tenant_id == tenant_id)
            .map(|g| g.value().clone())
            .collect();
        grants.sort_by(|a, b| {
            a.granted_at
                .cmp(&b.granted_at)
                .then(a.client_id.cmp(&b.client_id))
        });
        grants
    }

    /// Grants `role`. Refused when it would leave one `client_id` holding
    /// both `request` and `approve`, across any of its thumbprints.
    pub async fn add_grant(
        &self,
        tenant_id: &str,
        principal: &Principal,
        role: SigningRole,
        actor: &AdminActor,
    ) -> SigningResult<GrantView> {
        validate_principal(&principal.client_id, &principal.thumbprint)?;
        let _tenant = self.lock_tenant(tenant_id).await;
        self.refuse_used_admin_jti(tenant_id, &actor.jti)?;
        if let Some(opposite) = role.opposite() {
            let conflict = self.grants.iter().any(|g| {
                let k = g.key();
                k.tenant_id == tenant_id && k.client_id == principal.client_id && k.role == opposite
            });
            if conflict {
                return Err(SigningError::GrantConflict(format!(
                    "client {} already holds {:?}; one client_id may not both request and approve",
                    principal.client_id, opposite
                )));
            }
        }
        let key = GrantKey {
            tenant_id: tenant_id.to_string(),
            client_id: principal.client_id.clone(),
            thumbprint: principal.thumbprint.clone(),
            role,
        };
        if let Some(existing) = self.grants.get(&key) {
            return Ok(existing.value().clone());
        }
        let at = self.clock.now();
        self.append_grant_event(signing_grant_events::ADDED, &key, actor, at)?;
        let view = GrantView {
            client_id: key.client_id.clone(),
            thumbprint: key.thumbprint.clone(),
            role,
            granted_by: actor.sub.clone(),
            granted_at: at,
        };
        self.grants.insert(key, view.clone());
        Ok(view)
    }

    /// Revokes `role`; revoking a grant not held changes nothing.
    pub async fn revoke_grant(
        &self,
        tenant_id: &str,
        principal: &Principal,
        role: SigningRole,
        actor: &AdminActor,
    ) -> SigningResult<()> {
        validate_principal(&principal.client_id, &principal.thumbprint)?;
        let _tenant = self.lock_tenant(tenant_id).await;
        self.refuse_used_admin_jti(tenant_id, &actor.jti)?;
        let key = GrantKey {
            tenant_id: tenant_id.to_string(),
            client_id: principal.client_id.clone(),
            thumbprint: principal.thumbprint.clone(),
            role,
        };
        if !self.grants.contains_key(&key) {
            return Ok(());
        }
        self.append_grant_event(signing_grant_events::REVOKED, &key, actor, self.clock.now())?;
        self.grants.remove(&key);
        Ok(())
    }

    fn append_grant_event(
        &self,
        event_type: &str,
        key: &GrantKey,
        actor: &AdminActor,
        at: DateTime<Utc>,
    ) -> SigningResult<()> {
        let grant_id = signing_grant_id(&key.tenant_id, &key.client_id, &key.thumbprint);
        self.store.append_system_event(
            event_type,
            system_entity_id_value(SystemDomain::SigningGrant, &grant_id),
            json!({
                "tenant_id": key.tenant_id,
                "client_id": key.client_id,
                "thumbprint": key.thumbprint,
                "role": key.role,
                "by": actor.sub,
                "admin_jti": actor.jti,
                "at": at.to_rfc3339(),
            }),
            None,
        )?;
        self.mark_admin_jti(&key.tenant_id, &actor.jti);
        self.count_event(&key.tenant_id);
        Ok(())
    }
}
