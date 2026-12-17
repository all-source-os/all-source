use crate::error::AllSourceError;

/// Every refusal of a signing call, with the ADR-026 code and status.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SigningError {
    #[error("signing is not configured: {0}")]
    Unconfigured(&'static str),
    #[error("key management is unavailable: {0}")]
    KmsUnavailable(String),
    #[error("{0}")]
    InvalidDigest(String),
    #[error("{0}")]
    InvalidPayload(String),
    #[error("{0}")]
    InvalidPayloadSize(String),
    #[error("{0}")]
    InvalidSeed(String),
    #[error("{0}")]
    InvalidLabel(String),
    #[error("{0}")]
    InvalidExpiry(String),
    #[error("{0}")]
    CallerTokenRequired(String),
    #[error("{0}")]
    SigningRoleRequired(String),
    #[error("approver.session_kind must be human")]
    ApproverNotHuman,
    #[error("only the requester's client may cancel")]
    NotRequester,
    #[error("client assertion already used for a signing write")]
    AssertionReplayed,
    #[error("{0}")]
    SigningAdminRequired(String),
    #[error("signature request not found")]
    RequestNotFound,
    #[error("signing key not found")]
    KeyNotFound,
    #[error("{0}")]
    DigestMismatch(String),
    #[error("signature request is not pending")]
    RequestNotPending,
    #[error("client_request_id names a different pending request")]
    ClientRequestIdReused,
    #[error("key alias already exists")]
    AliasTaken,
    #[error("{0}")]
    GrantConflict(String),
    #[error("signing key is disabled")]
    KeyDisabled,
    #[error("signature request expired")]
    RequestExpired,
    #[error("{0}")]
    PayloadTooLarge(String),
    #[error("tenant has 100 pending signature requests")]
    PendingLimit,
    #[error("signing writes go to the leader")]
    ReadOnly,
    #[error("storage failed: {0}")]
    Storage(String),
}

impl SigningError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unconfigured(_) => "signing_unconfigured",
            Self::KmsUnavailable(_) | Self::Storage(_) => "kms_unavailable",
            Self::InvalidDigest(_) => "invalid_digest",
            Self::InvalidPayload(_) => "invalid_payload",
            Self::InvalidPayloadSize(_) => "invalid_payload_size",
            Self::InvalidSeed(_) => "invalid_seed",
            Self::InvalidLabel(_) => "invalid_label",
            Self::InvalidExpiry(_) => "invalid_expiry",
            Self::CallerTokenRequired(_) => "caller_token_required",
            Self::SigningRoleRequired(_) => "signing_role_required",
            Self::ApproverNotHuman => "approver_not_human",
            Self::NotRequester => "not_requester",
            Self::AssertionReplayed => "assertion_replayed",
            Self::SigningAdminRequired(_) => "signing_admin_required",
            Self::RequestNotFound => "request_not_found",
            Self::KeyNotFound => "key_not_found",
            Self::DigestMismatch(_) => "digest_mismatch",
            Self::RequestNotPending => "request_not_pending",
            Self::ClientRequestIdReused => "client_request_id_reused",
            Self::AliasTaken => "alias_taken",
            Self::GrantConflict(_) => "grant_conflict",
            Self::KeyDisabled => "key_disabled",
            Self::RequestExpired => "request_expired",
            Self::PayloadTooLarge(_) => "payload_too_large",
            Self::PendingLimit => "signing_pending_limit",
            Self::ReadOnly => "read_only",
        }
    }

    pub fn status(&self) -> u16 {
        match self {
            Self::InvalidDigest(_)
            | Self::InvalidPayload(_)
            | Self::InvalidPayloadSize(_)
            | Self::InvalidSeed(_)
            | Self::InvalidLabel(_)
            | Self::InvalidExpiry(_) => 400,
            Self::CallerTokenRequired(_)
            | Self::SigningRoleRequired(_)
            | Self::ApproverNotHuman
            | Self::NotRequester
            | Self::AssertionReplayed
            | Self::SigningAdminRequired(_) => 403,
            Self::RequestNotFound | Self::KeyNotFound => 404,
            Self::DigestMismatch(_)
            | Self::RequestNotPending
            | Self::ClientRequestIdReused
            | Self::AliasTaken
            | Self::GrantConflict(_)
            | Self::KeyDisabled
            | Self::ReadOnly => 409,
            Self::RequestExpired => 410,
            Self::PayloadTooLarge(_) => 413,
            Self::PendingLimit => 429,
            Self::Unconfigured(_) | Self::KmsUnavailable(_) | Self::Storage(_) => 503,
        }
    }
}

impl From<AllSourceError> for SigningError {
    fn from(e: AllSourceError) -> Self {
        Self::Storage(e.to_string())
    }
}

pub type SigningResult<T> = std::result::Result<T, SigningError>;
