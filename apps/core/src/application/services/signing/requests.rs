//! Signature requests (ADR-026 section 3): filed by a `request` principal,
//! signed only when an `approve` principal resends the exact payload.
//! Approval and issuance are one `_system.signature.issued` event, appended
//! only after the signature exists.

use super::{
    SigningService,
    error::{SigningError, SigningResult},
    grants::{Principal, SigningRole},
    keys::validate_label,
};
use crate::{
    domain::{
        entities::Event,
        value_objects::system_stream::{SystemDomain, signature_events, system_entity_id_value},
    },
    security::KeyStatus,
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const MAX_PAYLOAD_BYTES: u64 = 4 * 1024 * 1024;
pub const MAX_PENDING_PER_TENANT: usize = 100;
pub const DEFAULT_EXPIRY_SECS: i64 = 72 * 3600;
pub const MIN_EXPIRY_SECS: i64 = 60;
pub const MAX_EXPIRY_SECS: i64 = 604_800;
const DEFAULT_PAGE: usize = 50;
const MAX_PAGE: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestState {
    Pending,
    Issued,
    Rejected,
    Cancelled,
    Expired,
}

impl RequestState {
    pub fn parse(state: &str) -> SigningResult<Self> {
        serde_json::from_value(Value::String(state.to_string()))
            .map_err(|_| SigningError::InvalidLabel("unknown state".into()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnBehalfOf {
    pub subject: String,
    pub kind: String,
}

/// The human the consumer says approved; recorded as asserted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApproverInput {
    pub subject: String,
    pub display: String,
    pub session_kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approver {
    pub client_id: String,
    pub thumbprint: String,
    pub subject: String,
    pub display: String,
    pub session_kind: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FileRequest {
    pub key_alias: String,
    pub payload_digest: String,
    pub payload_size: u64,
    pub purpose: String,
    pub subject: String,
    pub on_behalf_of: OnBehalfOf,
    #[serde(default)]
    pub expires_in_seconds: Option<i64>,
    #[serde(default)]
    pub client_request_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ApproveRequest {
    pub payload_digest: String,
    pub payload: String,
    pub approver: ApproverInput,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RejectRequest {
    pub payload_digest: String,
    pub reason: String,
    pub approver: ApproverInput,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HistoryEntry {
    /// `requested`, `issued`, `rejected`, `cancelled` or `expired`
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub at: DateTime<Utc>,
    pub by: Value,
}

#[derive(Debug, Clone)]
pub(super) struct RequestRecord {
    request_id: String,
    tenant_id: String,
    key_alias: String,
    key_id: String,
    purpose: String,
    subject: String,
    payload_digest: String,
    payload_size: u64,
    client_request_id: Option<String>,
    requester: Principal,
    on_behalf_of: OnBehalfOf,
    expires_at: DateTime<Utc>,
    requested_at: DateTime<Utc>,
    terminal: Option<RequestState>,
    decided_at: Option<DateTime<Utc>>,
    approver: Option<Approver>,
    reason: Option<String>,
    signature: Option<String>,
    public_key: Option<String>,
    history: Vec<HistoryEntry>,
}

/// A request as every route returns it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RequestView {
    pub request_id: String,
    pub state: RequestState,
    pub key_alias: String,
    pub key_id: String,
    pub purpose: String,
    pub subject: String,
    pub payload_digest: String,
    pub payload_size: u64,
    pub client_request_id: Option<String>,
    pub requester: Principal,
    pub on_behalf_of: OnBehalfOf,
    pub expires_at: DateTime<Utc>,
    pub requested_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approver: Option<Approver>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_key: Option<String>,
    pub history: Vec<HistoryEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RequestPage {
    pub requests: Vec<RequestView>,
    pub next: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ListFilter {
    pub state: Option<RequestState>,
    pub purpose: Option<String>,
    pub limit: Option<usize>,
    pub after: Option<String>,
}

impl RequestRecord {
    /// A request past `expires_at` is expired for every reader, whether or
    /// not the sweeper has appended its event (invariant 5).
    fn state(&self, now: DateTime<Utc>) -> RequestState {
        match self.terminal {
            Some(state) => state,
            None if now >= self.expires_at => RequestState::Expired,
            None => RequestState::Pending,
        }
    }

    fn view(&self, now: DateTime<Utc>) -> RequestView {
        let state = self.state(now);
        let mut history = self.history.clone();
        if state == RequestState::Expired && self.terminal.is_none() {
            history.push(HistoryEntry {
                kind: "expired",
                at: self.expires_at,
                by: json!("sweeper"),
            });
        }
        RequestView {
            request_id: self.request_id.clone(),
            state,
            key_alias: self.key_alias.clone(),
            key_id: self.key_id.clone(),
            purpose: self.purpose.clone(),
            subject: self.subject.clone(),
            payload_digest: self.payload_digest.clone(),
            payload_size: self.payload_size,
            client_request_id: self.client_request_id.clone(),
            requester: self.requester.clone(),
            on_behalf_of: self.on_behalf_of.clone(),
            expires_at: self.expires_at,
            requested_at: self.requested_at,
            decided_at: self
                .decided_at
                .or((state == RequestState::Expired).then_some(self.expires_at)),
            approver: self.approver.clone(),
            reason: self.reason.clone(),
            signature: self.signature.clone(),
            public_key: self.public_key.clone(),
            history,
        }
    }

    fn from_requested(payload: &Value, at: DateTime<Utc>) -> Option<Self> {
        let text = |f: &str| payload.get(f)?.as_str().map(str::to_string);
        let time = |f: &str| text(f)?.parse::<DateTime<Utc>>().ok();
        let requester: Principal =
            serde_json::from_value(payload.get("requester")?.clone()).ok()?;
        let requested_at = time("requested_at").unwrap_or(at);
        Some(Self {
            request_id: text("request_id")?,
            tenant_id: text("tenant_id")?,
            key_alias: text("key_alias")?,
            key_id: text("key_id")?,
            purpose: text("purpose")?,
            subject: text("subject")?,
            payload_digest: text("payload_digest")?,
            payload_size: payload.get("payload_size")?.as_u64()?,
            client_request_id: text("client_request_id"),
            on_behalf_of: serde_json::from_value(payload.get("on_behalf_of")?.clone()).ok()?,
            expires_at: time("expires_at")?,
            requested_at,
            terminal: None,
            decided_at: None,
            approver: None,
            reason: None,
            signature: None,
            public_key: None,
            history: vec![HistoryEntry {
                kind: "requested",
                at: requested_at,
                by: json!(requester),
            }],
            requester,
        })
    }

    fn close(&mut self, state: RequestState, at: DateTime<Utc>, by: Value) {
        self.terminal = Some(state);
        self.decided_at = Some(at);
        let kind = match state {
            RequestState::Pending => "requested",
            RequestState::Issued => "issued",
            RequestState::Rejected => "rejected",
            RequestState::Cancelled => "cancelled",
            RequestState::Expired => "expired",
        };
        self.history.push(HistoryEntry { kind, at, by });
    }
}

fn validate_digest(digest: &str) -> SigningResult<()> {
    let ok = digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    ok.then_some(()).ok_or_else(|| {
        SigningError::InvalidDigest("payload_digest must be 64 lowercase hex characters".into())
    })
}

fn validate_text(field: &str, value: &str, max: usize) -> SigningResult<()> {
    let chars = value.chars().count();
    (chars >= 1 && chars <= max)
        .then_some(())
        .ok_or_else(|| SigningError::InvalidLabel(format!("{field} must be 1 to {max} characters")))
}

fn validate_approver(approver: &ApproverInput) -> SigningResult<()> {
    validate_label("approver.subject", &approver.subject)?;
    validate_text("approver.display", &approver.display, 256)?;
    validate_label("approver.session_kind", &approver.session_kind)?;
    if approver.session_kind != "human" {
        return Err(SigningError::ApproverNotHuman);
    }
    Ok(())
}

fn encode_cursor(record: &RequestRecord) -> String {
    URL_SAFE_NO_PAD.encode(format!(
        "{}|{}",
        record.requested_at.to_rfc3339(),
        record.request_id
    ))
}

fn decode_cursor(cursor: &str) -> SigningResult<(DateTime<Utc>, String)> {
    let bad = || SigningError::InvalidLabel("after is not a cursor from this list".into());
    let raw =
        String::from_utf8(URL_SAFE_NO_PAD.decode(cursor).map_err(|_| bad())?).map_err(|_| bad())?;
    let (at, id) = raw.split_once('|').ok_or_else(bad)?;
    Ok((at.parse().map_err(|_| bad())?, id.to_string()))
}

impl SigningService {
    pub(super) fn fold_requests(&self, events: &[Event]) {
        for event in events {
            let payload = event.payload();
            let text = |f: &str| payload.get(f).and_then(Value::as_str).map(str::to_string);
            let time = |f: &str| {
                text(f)
                    .and_then(|t| t.parse::<DateTime<Utc>>().ok())
                    .unwrap_or_else(|| event.timestamp())
            };
            if event.event_type_str() == signature_events::REQUESTED {
                if let Some(record) = RequestRecord::from_requested(payload, event.timestamp()) {
                    self.count_event(&record.tenant_id);
                    self.requests.insert(record.request_id.clone(), record);
                } else {
                    tracing::error!(
                        entity = event.entity_id_str(),
                        "unreadable signature request skipped"
                    );
                }
                continue;
            }
            let Some(request_id) = text("request_id") else {
                continue;
            };
            let Some(mut record) = self.requests.get_mut(&request_id) else {
                continue;
            };
            if record.terminal.is_some() {
                tracing::error!(
                    request_id,
                    "second terminal event for a signature request ignored"
                );
                continue;
            }
            self.count_event(&record.tenant_id);
            match event.event_type_str() {
                signature_events::ISSUED => {
                    let approver: Option<Approver> = payload
                        .get("approver")
                        .and_then(|a| serde_json::from_value(a.clone()).ok());
                    record.signature = text("signature");
                    record.public_key = text("public_key");
                    let by = approver.as_ref().map_or(
                        Value::Null,
                        |a| json!({"client_id": a.client_id, "thumbprint": a.thumbprint}),
                    );
                    record.approver = approver;
                    record.close(RequestState::Issued, time("approved_at"), by);
                }
                signature_events::REJECTED => {
                    let approver: Option<Approver> = payload
                        .get("approver")
                        .and_then(|a| serde_json::from_value(a.clone()).ok());
                    record.reason = text("reason");
                    let by = approver.as_ref().map_or(
                        Value::Null,
                        |a| json!({"client_id": a.client_id, "thumbprint": a.thumbprint}),
                    );
                    record.approver = approver;
                    record.close(RequestState::Rejected, time("rejected_at"), by);
                }
                signature_events::CANCELLED => {
                    let by = payload.get("requester").cloned().unwrap_or(Value::Null);
                    record.close(RequestState::Cancelled, time("cancelled_at"), by);
                }
                signature_events::EXPIRED => {
                    record.close(RequestState::Expired, time("expired_at"), json!("sweeper"));
                }
                _ => {}
            }
        }
    }

    fn require_role(
        &self,
        tenant_id: &str,
        caller: &Principal,
        role: SigningRole,
    ) -> SigningResult<()> {
        if self.holds(tenant_id, caller, role) {
            Ok(())
        } else {
            Err(SigningError::SigningRoleRequired(format!(
                "this client key does not hold the {role:?} signing grant"
            )))
        }
    }

    fn require_any_role(&self, tenant_id: &str, caller: &Principal) -> SigningResult<()> {
        if self.holds_any(tenant_id, caller) {
            Ok(())
        } else {
            Err(SigningError::SigningRoleRequired(
                "this client key holds no signing grant".into(),
            ))
        }
    }

    fn owned_request(&self, tenant_id: &str, request_id: &str) -> SigningResult<RequestRecord> {
        self.requests
            .get(request_id)
            .filter(|r| r.tenant_id == tenant_id)
            .map(|r| r.value().clone())
            .ok_or(SigningError::RequestNotFound)
    }

    /// Files a request. `Ok((view, true))` is a new request; `false` is an
    /// idempotent hit on a pending one.
    pub async fn file_request(
        &self,
        tenant_id: &str,
        caller: &Principal,
        input: FileRequest,
    ) -> SigningResult<(RequestView, bool)> {
        self.require_role(tenant_id, caller, SigningRole::Request)?;
        validate_digest(&input.payload_digest)?;
        if input.payload_size == 0 || input.payload_size > MAX_PAYLOAD_BYTES {
            return Err(SigningError::InvalidPayloadSize(
                "payload_size must be 1 byte to 4 MiB".into(),
            ));
        }
        validate_label("purpose", &input.purpose)?;
        validate_label("subject", &input.subject)?;
        validate_label("on_behalf_of.subject", &input.on_behalf_of.subject)?;
        if !matches!(input.on_behalf_of.kind.as_str(), "agent" | "human") {
            return Err(SigningError::InvalidLabel(
                "on_behalf_of.kind must be agent or human".into(),
            ));
        }
        if let Some(id) = &input.client_request_id {
            let ok =
                !id.is_empty() && id.len() <= 256 && id.bytes().all(|b| (0x20..0x7f).contains(&b));
            if !ok {
                return Err(SigningError::InvalidLabel(
                    "client_request_id must be 1 to 256 printable ASCII".into(),
                ));
            }
        }
        let expires_in = input.expires_in_seconds.unwrap_or(DEFAULT_EXPIRY_SECS);
        if !(MIN_EXPIRY_SECS..=MAX_EXPIRY_SECS).contains(&expires_in) {
            return Err(SigningError::InvalidExpiry(
                "expires_in_seconds must be 60 to 604800".into(),
            ));
        }

        let _tenant = self.lock_tenant(tenant_id).await;
        let now = self.clock.now();
        let key = self
            .key_by_alias(tenant_id, &input.key_alias)
            .ok_or(SigningError::KeyNotFound)?;
        if key.status != KeyStatus::Active {
            return Err(SigningError::KeyDisabled);
        }

        if let Some(client_request_id) = &input.client_request_id {
            let pending = self.requests.iter().find(|r| {
                r.tenant_id == tenant_id
                    && r.client_request_id.as_deref() == Some(client_request_id)
                    && r.state(now) == RequestState::Pending
            });
            if let Some(existing) = pending {
                let same = existing.payload_digest == input.payload_digest
                    && existing.key_alias == input.key_alias
                    && existing.purpose == input.purpose
                    && existing.subject == input.subject
                    && existing.payload_size == input.payload_size;
                return if same {
                    Ok((existing.view(now), false))
                } else {
                    Err(SigningError::ClientRequestIdReused)
                };
            }
        }

        let pending = self
            .requests
            .iter()
            .filter(|r| r.tenant_id == tenant_id && r.state(now) == RequestState::Pending)
            .count();
        if pending >= MAX_PENDING_PER_TENANT {
            return Err(SigningError::PendingLimit);
        }

        let request_id = uuid::Uuid::new_v4().to_string();
        let expires_at = now + Duration::seconds(expires_in);
        let payload = json!({
            "request_id": request_id,
            "tenant_id": tenant_id,
            "key_alias": input.key_alias,
            "key_id": key.key_id,
            "purpose": input.purpose,
            "subject": input.subject,
            "payload_digest": input.payload_digest,
            "payload_size": input.payload_size,
            "client_request_id": input.client_request_id,
            "requester": caller,
            "on_behalf_of": input.on_behalf_of,
            "expires_at": expires_at.to_rfc3339(),
            "requested_at": now.to_rfc3339(),
        });
        self.store.append_system_event(
            signature_events::REQUESTED,
            system_entity_id_value(SystemDomain::Signature, &request_id),
            payload.clone(),
            None,
        )?;
        self.count_event(tenant_id);
        let record = RequestRecord::from_requested(&payload, now).expect("payload built above");
        let view = record.view(now);
        self.requests.insert(request_id, record);
        Ok((view, true))
    }

    pub fn get_request(
        &self,
        tenant_id: &str,
        caller: &Principal,
        request_id: &str,
    ) -> SigningResult<RequestView> {
        self.require_any_role(tenant_id, caller)?;
        Ok(self
            .owned_request(tenant_id, request_id)?
            .view(self.clock.now()))
    }

    /// Requests oldest `requested_at` first; `next` continues the list.
    pub fn list_requests(
        &self,
        tenant_id: &str,
        caller: &Principal,
        filter: &ListFilter,
    ) -> SigningResult<RequestPage> {
        self.require_any_role(tenant_id, caller)?;
        let limit = filter.limit.unwrap_or(DEFAULT_PAGE);
        if !(1..=MAX_PAGE).contains(&limit) {
            return Err(SigningError::InvalidLabel("limit must be 1 to 100".into()));
        }
        let after = filter.after.as_deref().map(decode_cursor).transpose()?;
        let now = self.clock.now();
        let mut records: Vec<RequestRecord> = self
            .requests
            .iter()
            .filter(|r| r.tenant_id == tenant_id)
            .filter(|r| filter.state.is_none_or(|s| r.state(now) == s))
            .filter(|r| filter.purpose.as_deref().is_none_or(|p| r.purpose == p))
            .filter(|r| {
                after.as_ref().is_none_or(|(at, id)| {
                    (r.requested_at, r.request_id.as_str()) > (*at, id.as_str())
                })
            })
            .map(|r| r.value().clone())
            .collect();
        records
            .sort_by(|a, b| (a.requested_at, &a.request_id).cmp(&(b.requested_at, &b.request_id)));
        let more = records.len() > limit;
        records.truncate(limit);
        Ok(RequestPage {
            next: if more {
                records.last().map(encode_cursor)
            } else {
                None
            },
            requests: records.iter().map(|r| r.view(now)).collect(),
        })
    }

    /// Checks a request can still be decided: pending, unexpired, and the
    /// call names its digest.
    fn decidable(record: &RequestRecord, digest: &str, now: DateTime<Utc>) -> SigningResult<()> {
        match record.state(now) {
            RequestState::Pending => {}
            RequestState::Expired => return Err(SigningError::RequestExpired),
            _ => return Err(SigningError::RequestNotPending),
        }
        if digest != record.payload_digest {
            return Err(SigningError::DigestMismatch(
                "payload_digest is not the requested digest".into(),
            ));
        }
        Ok(())
    }

    /// Signs the resent payload and records approval and signature in one
    /// event (invariants 1, 2 and 4).
    pub async fn approve_request(
        &self,
        tenant_id: &str,
        caller: &Principal,
        request_id: &str,
        input: ApproveRequest,
    ) -> SigningResult<RequestView> {
        self.require_role(tenant_id, caller, SigningRole::Approve)?;
        validate_approver(&input.approver)?;
        validate_digest(&input.payload_digest)?;
        let payload = STANDARD
            .decode(input.payload.as_bytes())
            .map_err(|_| SigningError::InvalidPayload("payload must be standard base64".into()))?;
        if payload.len() as u64 > MAX_PAYLOAD_BYTES {
            return Err(SigningError::PayloadTooLarge("payload over 4 MiB".into()));
        }

        let _request = self.lock_request(request_id).await;
        let now = self.clock.now();
        let record = self.owned_request(tenant_id, request_id)?;
        // Grants keep one client_id from holding both roles at once, but a
        // client whose role was swapped after it filed would otherwise
        // approve its own request.
        if record.requester.client_id == caller.client_id {
            return Err(SigningError::SigningRoleRequired(
                "the requesting client may not approve its own request".into(),
            ));
        }
        Self::decidable(&record, &input.payload_digest, now)?;
        if payload.len() as u64 != record.payload_size
            || hex::encode(Sha256::digest(&payload)) != record.payload_digest
        {
            return Err(SigningError::DigestMismatch(
                "payload length or hash differs from the request".into(),
            ));
        }
        self.require_role(tenant_id, caller, SigningRole::Approve)?;
        let key = self
            .keys
            .get(&record.key_id)
            .filter(|k| k.tenant_id == tenant_id)
            .map(|k| k.value().clone())
            .ok_or(SigningError::KeyNotFound)?;
        if key.status != KeyStatus::Active {
            return Err(SigningError::KeyDisabled);
        }

        let signature = STANDARD.encode(self.sign_with(tenant_id, &record.key_id, &payload).await?);
        let public_key = STANDARD.encode(key.public_key);
        let approver = Approver {
            client_id: caller.client_id.clone(),
            thumbprint: caller.thumbprint.clone(),
            subject: input.approver.subject,
            display: input.approver.display,
            session_kind: input.approver.session_kind,
        };
        let approved_at = self.clock.now();
        self.store.append_system_event(
            signature_events::ISSUED,
            system_entity_id_value(SystemDomain::Signature, request_id),
            json!({
                "request_id": request_id,
                "payload_digest": record.payload_digest,
                "key_id": record.key_id,
                "signature": signature,
                "public_key": public_key,
                "approver": approver,
                "approved_at": approved_at.to_rfc3339(),
            }),
            None,
        )?;
        self.count_event(tenant_id);
        let mut stored = self
            .requests
            .get_mut(request_id)
            .ok_or(SigningError::RequestNotFound)?;
        stored.signature = Some(signature);
        stored.public_key = Some(public_key);
        stored.approver = Some(approver);
        stored.close(RequestState::Issued, approved_at, json!(caller));
        Ok(stored.view(approved_at))
    }

    pub async fn reject_request(
        &self,
        tenant_id: &str,
        caller: &Principal,
        request_id: &str,
        input: RejectRequest,
    ) -> SigningResult<RequestView> {
        self.require_role(tenant_id, caller, SigningRole::Approve)?;
        validate_approver(&input.approver)?;
        validate_digest(&input.payload_digest)?;
        validate_text("reason", &input.reason, 1024)?;

        let _request = self.lock_request(request_id).await;
        let now = self.clock.now();
        let record = self.owned_request(tenant_id, request_id)?;
        Self::decidable(&record, &input.payload_digest, now)?;
        let approver = Approver {
            client_id: caller.client_id.clone(),
            thumbprint: caller.thumbprint.clone(),
            subject: input.approver.subject,
            display: input.approver.display,
            session_kind: input.approver.session_kind,
        };
        self.store.append_system_event(
            signature_events::REJECTED,
            system_entity_id_value(SystemDomain::Signature, request_id),
            json!({
                "request_id": request_id,
                "payload_digest": record.payload_digest,
                "approver": approver,
                "reason": input.reason,
                "rejected_at": now.to_rfc3339(),
            }),
            None,
        )?;
        self.count_event(tenant_id);
        let mut stored = self
            .requests
            .get_mut(request_id)
            .ok_or(SigningError::RequestNotFound)?;
        stored.approver = Some(approver);
        stored.reason = Some(input.reason);
        stored.close(RequestState::Rejected, now, json!(caller));
        Ok(stored.view(now))
    }

    /// Cancel is open to any `request` principal sharing the requester's
    /// `client_id`, so a rotated request key cancels its predecessor's.
    pub async fn cancel_request(
        &self,
        tenant_id: &str,
        caller: &Principal,
        request_id: &str,
    ) -> SigningResult<RequestView> {
        self.require_role(tenant_id, caller, SigningRole::Request)?;
        let _request = self.lock_request(request_id).await;
        let now = self.clock.now();
        let record = self.owned_request(tenant_id, request_id)?;
        if record.requester.client_id != caller.client_id {
            return Err(SigningError::NotRequester);
        }
        match record.state(now) {
            RequestState::Pending => {}
            RequestState::Expired => return Err(SigningError::RequestExpired),
            _ => return Err(SigningError::RequestNotPending),
        }
        self.store.append_system_event(
            signature_events::CANCELLED,
            system_entity_id_value(SystemDomain::Signature, request_id),
            json!({
                "request_id": request_id,
                "requester": caller,
                "cancelled_at": now.to_rfc3339(),
            }),
            None,
        )?;
        self.count_event(tenant_id);
        let mut stored = self
            .requests
            .get_mut(request_id)
            .ok_or(SigningError::RequestNotFound)?;
        stored.close(RequestState::Cancelled, now, json!(caller));
        Ok(stored.view(now))
    }

    /// Appends `expired` for every overdue pending request. The caller runs
    /// it on the leader only. Returns how many it closed.
    pub async fn sweep_expired(&self) -> SigningResult<usize> {
        let now = self.clock.now();
        let overdue: Vec<String> = self
            .requests
            .iter()
            .filter(|r| r.terminal.is_none() && now >= r.expires_at)
            .map(|r| r.request_id.clone())
            .collect();
        let mut closed = 0;
        for request_id in overdue {
            let _request = self.lock_request(&request_id).await;
            let still_open = self
                .requests
                .get(&request_id)
                .is_some_and(|r| r.terminal.is_none());
            if !still_open {
                continue;
            }
            let at = self.clock.now();
            self.store.append_system_event(
                signature_events::EXPIRED,
                system_entity_id_value(SystemDomain::Signature, &request_id),
                json!({"request_id": request_id, "expired_at": at.to_rfc3339()}),
                None,
            )?;
            if let Some(mut stored) = self.requests.get_mut(&request_id) {
                self.count_event(&stored.tenant_id);
                stored.close(RequestState::Expired, at, json!("sweeper"));
            }
            closed += 1;
        }
        Ok(closed)
    }
}
