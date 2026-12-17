//! Approval-gated signing (ADR-026): a request key files a signature request
//! over a payload's digest; an approve key, used only from a human session,
//! resends the exact payload and receives the signature. Keys and grants are
//! changed only by `tooling/signing-admin`.

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A registered client key as Core sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SigningPrincipal {
    pub client_id: String,
    pub thumbprint: String,
}

/// The approve key and the human the consumer asserted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SigningApprover {
    pub client_id: String,
    pub thumbprint: String,
    pub subject: String,
    pub display: String,
    pub session_kind: String,
}

/// Who a request was filed for; `kind` is `agent` or `human`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnBehalfOf {
    pub subject: String,
    pub kind: String,
}

/// One entry of a request's history, oldest first. `by` is a principal, an
/// admin name, or `"sweeper"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SignatureRequestEvent {
    #[serde(rename = "type")]
    pub kind: String,
    pub at: String,
    pub by: Value,
}

/// A request as every signing route returns it. `state` is `pending`,
/// `issued`, `rejected`, `cancelled` or `expired`; `signature` and
/// `public_key` are standard base64 once issued.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SignatureRequest {
    pub request_id: String,
    pub state: String,
    pub key_alias: String,
    pub key_id: String,
    pub purpose: String,
    pub subject: String,
    pub payload_digest: String,
    pub payload_size: u64,
    #[serde(default)]
    pub client_request_id: Option<String>,
    pub requester: SigningPrincipal,
    pub on_behalf_of: OnBehalfOf,
    pub expires_at: String,
    pub requested_at: String,
    #[serde(default)]
    pub decided_at: Option<String>,
    #[serde(default)]
    pub approver: Option<SigningApprover>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub signature: Option<String>,
    #[serde(default)]
    pub public_key: Option<String>,
    #[serde(default)]
    pub history: Vec<SignatureRequestEvent>,
}

/// A filing's answer. `created` is false for an idempotent hit on a pending
/// request with the same `client_request_id`.
#[derive(Debug, Clone, PartialEq)]
pub struct FiledSignatureRequest {
    pub request: SignatureRequest,
    pub created: bool,
}

/// A signing key's public record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SigningKey {
    pub key_id: String,
    pub alias: String,
    pub algorithm: String,
    pub status: String,
    pub origin: String,
    pub public_key: String,
    pub created_by: String,
    pub created_at: String,
}

/// One page of requests, oldest `requested_at` first; pass `next` back as
/// [`ListSignatureRequestsParams::after`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SignatureRequestPage {
    #[serde(default)]
    pub requests: Vec<SignatureRequest>,
    #[serde(default)]
    pub next: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct SigningKeys {
    #[serde(default)]
    pub keys: Vec<SigningKey>,
}

/// The fields of a filing. `payload_digest` is lowercase hex SHA-256 of the
/// payload bytes.
#[derive(Debug, Clone, Serialize)]
pub struct FileSignatureRequestParams {
    pub key_alias: String,
    pub payload_digest: String,
    pub payload_size: u64,
    pub purpose: String,
    pub subject: String,
    pub on_behalf_of: OnBehalfOf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_in_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_request_id: Option<String>,
}

/// Filters and paging of [`crate::QueryClient::list_signature_requests`].
#[derive(Debug, Clone, Default)]
pub struct ListSignatureRequestsParams {
    pub state: Option<String>,
    pub purpose: Option<String>,
    pub limit: Option<usize>,
    pub after: Option<String>,
}

impl ListSignatureRequestsParams {
    pub(crate) fn to_query_pairs(&self) -> Vec<(&'static str, String)> {
        let mut pairs = Vec::new();
        if let Some(state) = &self.state {
            pairs.push(("state", state.clone()));
        }
        if let Some(purpose) = &self.purpose {
            pairs.push(("purpose", purpose.clone()));
        }
        if let Some(limit) = self.limit {
            pairs.push(("limit", limit.to_string()));
        }
        if let Some(after) = &self.after {
            pairs.push(("after", after.clone()));
        }
        pairs
    }
}

/// The human the consumer asserts made a decision; `session_kind` must be
/// `"human"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Approver {
    pub subject: String,
    pub display: String,
    pub session_kind: String,
}

impl Approver {
    pub fn human(subject: impl Into<String>, display: impl Into<String>) -> Self {
        Self {
            subject: subject.into(),
            display: display.into(),
            session_kind: "human".into(),
        }
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct ApproveBody<'a> {
    pub payload_digest: &'a str,
    pub payload: String,
    pub approver: &'a Approver,
}

impl<'a> ApproveBody<'a> {
    pub(crate) fn new(payload_digest: &'a str, payload: &[u8], approver: &'a Approver) -> Self {
        Self {
            payload_digest,
            payload: STANDARD.encode(payload),
            approver,
        }
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct RejectBody<'a> {
    pub payload_digest: &'a str,
    pub reason: &'a str,
    pub approver: &'a Approver,
}

pub(crate) fn request_path(request_id: &str, action: Option<&str>) -> String {
    let id = crate::projection_api::urlencode(request_id);
    match action {
        Some(action) => format!("/api/v1/signing/requests/{id}/{action}"),
        None => format!("/api/v1/signing/requests/{id}"),
    }
}
