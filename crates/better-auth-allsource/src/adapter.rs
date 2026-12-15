use async_trait::async_trait;
use better_auth_core::{
    adapters::traits::{
        AccountOps, ApiKeyOps, InvitationOps, MemberOps, OrganizationOps, PasskeyOps, SessionOps,
        TwoFactorOps, UserOps, VerificationOps,
    },
    error::{AuthError, AuthResult},
    types::{
        Account, ApiKey, CreateAccount, CreateApiKey, CreateInvitation, CreateMember,
        CreateOrganization, CreatePasskey, CreateSession, CreateTwoFactor, CreateUser,
        CreateVerification, Invitation, InvitationStatus, ListUsersParams, Member, Organization,
        Passkey, Session, TwoFactor, UpdateAccount, UpdateApiKey, UpdateOrganization, UpdateUser,
        User, Verification,
    },
    PASSWORD_HASH_KEY,
};
use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::{
    client::{undecodable, AllsourceClient, Matches, ENTITY_WINDOW, NEWEST, SWEEP},
    credentials::CredentialProvider,
    user_record::UserRecord,
};
use serde::de::DeserializeOwned;
use std::collections::HashSet;

/// Password-like keys refused inside `User.metadata`. `PASSWORD_HASH_KEY` is
/// absent because better-auth-core 0.10's email/password plugin writes the
/// hash there on sign-up and `AuthUser::password_hash` reads it back on
/// sign-in; refusing it makes every email sign-up fail.
const FORBIDDEN_METADATA_KEYS: &[&str] = &[
    "password",
    "passwordHash",
    "passwd",
    "hashed_password",
    "hashedPassword",
];

/// Validate caller-supplied metadata before it lands in an event.
///
/// Refuses the password-like keys in [`FORBIDDEN_METADATA_KEYS`]: a hash
/// stored under any of them is one better-auth-core never reads. Any other
/// non-null metadata except better-auth-core's own [`PASSWORD_HASH_KEY`] is
/// logged at `warn` level so side-channel use stays visible.
fn validate_metadata(metadata: Option<&serde_json::Value>) -> Result<(), AuthError> {
    let Some(value) = metadata else {
        return Ok(());
    };
    if value.is_null() {
        return Ok(());
    }
    if let Some(obj) = value.as_object() {
        for forbidden in FORBIDDEN_METADATA_KEYS {
            if obj.contains_key(*forbidden) {
                return Err(AuthError::config(format!(
                    "User.metadata.{forbidden} is reserved — better-auth-core reads a password hash only from User.metadata.{PASSWORD_HASH_KEY} or Account.password. See better-auth-allsource README §Storing password hashes."
                )));
            }
        }
        if obj.keys().all(|key| key == PASSWORD_HASH_KEY) {
            return Ok(());
        }
        tracing::warn!(
            keys = ?obj.keys().collect::<Vec<_>>(),
            "User.metadata is set on create_user/update_user — confirm this is not a credentials side-channel; Account.password is the canonical password-hash field"
        );
    } else {
        tracing::warn!(
            metadata_type = %value_type_label(value),
            "User.metadata is a non-object value — round-trips via UserRecord but most consumers expect an object",
        );
    }
    Ok(())
}

fn value_type_label(v: &serde_json::Value) -> &'static str {
    match v {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "bool",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

/// Allsource-backed `DatabaseAdapter` for better-auth-rs.
///
/// Each auth entity is stored as an Allsource event stream:
/// - Entity ID pattern: `auth-{type}:{id}` (e.g., `auth-user:abc123`)
/// - Each create/update appends a full-state snapshot event
/// - Deletes append a `_deleted: true` marker
/// - Reads fetch the latest event and deserialize the payload
///
/// This gives you event-sourced auth with full history and time-travel.
pub struct AllsourceAuthAdapter {
    client: AllsourceClient,
}

impl AllsourceAuthAdapter {
    /// Use an explicit storage tenant for direct-to-Core deployments.
    pub fn with_tenant_id(mut self, tenant_id: impl Into<String>) -> Self {
        self.client = self.client.with_tenant_id(tenant_id);
        self
    }

    /// Serve a read answered within `ttl` without asking Core again. Writes
    /// through this adapter clear the cache at once; writes from another
    /// process (a second replica) become visible after at most `ttl`.
    pub fn with_read_ttl(mut self, ttl: std::time::Duration) -> Self {
        self.client = self.client.with_read_ttl(ttl);
        self
    }

    /// Replace `better_auth` in the `x-allsource-caller` header each read
    /// carries (`better_auth.member`, `better_auth.session`, …). Must match
    /// `^[a-z][a-z0-9_.]*$`.
    pub fn with_caller_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.client = self.client.with_caller_prefix(prefix);
        self
    }

    /// Create a new adapter.
    ///
    /// - `core_url`: Allsource Core URL (e.g., `http://localhost:3900`)
    /// - `query_url`: Allsource Query Service URL (e.g., `http://localhost:3902`)
    /// - `api_key`: API key for authentication (e.g., `ask_...`)
    pub fn new(core_url: &str, query_url: &str, api_key: &str) -> Self {
        Self {
            client: AllsourceClient::new(core_url, query_url, api_key),
        }
    }

    /// Create an adapter that asks `provider` for the bearer before every
    /// request, e.g. a short-lived ES256 client assertion.
    pub fn with_credential_provider(
        core_url: &str,
        query_url: &str,
        provider: impl CredentialProvider + 'static,
    ) -> Self {
        Self {
            client: AllsourceClient::with_credential_provider(core_url, query_url, provider),
        }
    }

    /// Writes `emailNormalized` onto every live user that has an email but no
    /// normalized field, so email lookups find it in one filtered read. Safe to
    /// run repeatedly and concurrently: each append is conditional on the version
    /// it read, a lost race re-reads the user, and a user that already carries the
    /// field is counted and skipped. Call once at startup after upgrading, and only
    /// after every writer runs this version.
    ///
    /// A user the sweep sees updated after it started without the field came from
    /// an older writer, so the backfill fails with a conflict that names it. It does
    /// not see users an older writer creates after the sweep's read, nor an older
    /// write that lands after the backfill's own append; upgrading every writer
    /// first is what rules those out.
    ///
    /// One whole-type sweep reads the user events, so it fails with
    /// [`AllsourceAuthError::Truncated`] (via `AuthError`) past 100,000 events.
    pub async fn backfill_normalized_emails(&self) -> AuthResult<EmailBackfill> {
        const ATTEMPTS: usize = 3;
        let sweep_started = Utc::now();
        let users: Vec<serde_json::Value> = self
            .client
            .query_all("auth.user.", "user")
            .await
            .map_err(AuthError::from)?;
        let mut report = EmailBackfill {
            scanned: users.len(),
            ..EmailBackfill::default()
        };
        for user in users {
            let Some(id) = user.get("id").and_then(serde_json::Value::as_str) else {
                continue;
            };
            if user.get(EMAIL_NORMALIZED).is_some() {
                report.already_normalized += 1;
                continue;
            }
            let entity = user_entity(id);
            let mut attempt = 0;
            loop {
                attempt += 1;
                let current: Option<(serde_json::Value, u64)> = self
                    .client
                    .get_latest_versioned(&entity, ENTITY_WINDOW)
                    .await
                    .map_err(AuthError::from)?;
                let Some((mut payload, version)) = current else {
                    report.gone += 1;
                    break;
                };
                if payload.get(EMAIL_NORMALIZED).is_some() {
                    report.already_normalized += 1;
                    break;
                }
                let Some(normalized) = payload
                    .get("email")
                    .and_then(serde_json::Value::as_str)
                    .map(normalize_email)
                else {
                    report.without_email += 1;
                    break;
                };
                if updated_after(&payload, sweep_started) {
                    return Err(AuthError::conflict(format!(
                        "user {id} was written after the backfill sweep started without emailNormalized: a writer older than this version is running; upgrade it and rerun the backfill"
                    )));
                }
                if let Some(obj) = payload.as_object_mut() {
                    obj.insert(EMAIL_NORMALIZED.into(), normalized.into());
                }
                let appended = self
                    .client
                    .compare_append(&entity, "auth.user.updated", payload, version)
                    .await
                    .map_err(AuthError::from)?;
                if appended {
                    report.backfilled += 1;
                    break;
                }
                if attempt == ATTEMPTS {
                    return Err(AuthError::conflict(format!(
                        "user {id} changed on every backfill attempt; rerun the backfill"
                    )));
                }
            }
        }
        Ok(report)
    }

    /// Every user whose creation or update event carries `field == value`, at
    /// its current state. One filtered read over the whole user type, then one
    /// entity read per candidate not already in `seen`.
    async fn live_users(
        &self,
        field: &str,
        value: &str,
        seen: &mut HashSet<String>,
    ) -> AuthResult<Vec<User>> {
        let filter = [(field, value)];
        let mut matches = Matches::new("auth.user.", &filter, SWEEP);
        let records: Vec<UserRecord> = self
            .client
            .live_matches(
                &mut matches,
                by_id(user_entity),
                &filter,
                |_: &UserRecord| true,
                usize::MAX,
                seen,
            )
            .await
            .map_err(AuthError::from)?;
        Ok(records.into_iter().map(UserRecord::into_user).collect())
    }

    /// The newest entity created under `created_type` whose creation payload
    /// matches `filter` and that `keep` accepts, read back at its current
    /// state so an update is seen and a tombstone hides it. Pages newest-first
    /// until a live match is found.
    async fn find_live_created<T, F>(
        &self,
        created_type: &str,
        filter: &[(&str, &str)],
        entity: fn(&str) -> String,
        keep: F,
    ) -> AuthResult<Option<T>>
    where
        T: DeserializeOwned,
        F: Fn(&T) -> bool,
    {
        let live: Vec<T> = self
            .client
            .find_live(created_type, filter, by_id(entity), keep, 1, NEWEST)
            .await
            .map_err(AuthError::from)?;
        Ok(live.into_iter().next())
    }

    /// Every entity created under `created_type` whose creation payload has
    /// `field == value`, at its current state, newest creation first, at most
    /// `limit`. `field` is the name Core stores (camelCase for these payloads).
    async fn live_by_field<T: DeserializeOwned>(
        &self,
        created_type: &str,
        field: &str,
        value: &str,
        entity_of: impl Fn(&serde_json::Value) -> Option<String>,
        limit: usize,
    ) -> AuthResult<Vec<T>> {
        self.client
            .find_live(
                created_type,
                &[(field, value)],
                entity_of,
                |_: &T| true,
                limit,
                SWEEP,
            )
            .await
            .map_err(AuthError::from)
    }

    /// The live verification issued for `identifier`, newest first. Paging
    /// continues past tombstones, so an old live verification behind many
    /// consumed ones is still found. A tombstone is matched by its identifier
    /// when it carries one; an older writer's tombstone without it is caught by
    /// the entity read.
    async fn find_live_verification(&self, identifier: &str) -> AuthResult<Option<Verification>> {
        let mut matches = Matches::new("auth.verification.", &[("identifier", identifier)], NEWEST);
        let now = Utc::now();
        let mut dead = HashSet::new();
        while let Some(events) = self
            .client
            .next_page(&mut matches)
            .await
            .map_err(AuthError::from)?
        {
            for event in events {
                if event.payload.get("_deleted").and_then(|v| v.as_bool()) == Some(true) {
                    if let Some(id) = event.payload.get("id").and_then(|v| v.as_str()) {
                        dead.insert(id.to_string());
                    }
                    continue;
                }
                let v = match serde_json::from_value::<Verification>(event.payload.clone()) {
                    Ok(v) => v,
                    Err(err) => {
                        let id = event.payload.get("id").and_then(|v| v.as_str());
                        if id.is_some_and(|id| dead.contains(id)) {
                            continue;
                        }
                        let entity = verification_entity(id.unwrap_or_default());
                        return Err(undecodable(&entity, err).into());
                    }
                };
                if !dead.insert(v.id.clone()) || v.expires_at <= now {
                    continue;
                }
                let current: Option<Verification> = self
                    .client
                    .get_latest_windowed(&verification_entity(&v.id), ENTITY_WINDOW)
                    .await
                    .map_err(AuthError::from)?;
                if let Some(current) = current.filter(|current| {
                    current.identifier == identifier && current.expires_at > Utc::now()
                }) {
                    return Ok(Some(current));
                }
            }
        }
        Ok(None)
    }
}

/// The canonical user when several share a looked-up value: the oldest one.
fn oldest(users: Vec<User>) -> Option<User> {
    users.into_iter().min_by_key(|u| u.created_at)
}

/// Payload key of the trimmed, lowercased email. Email lookups filter on it, so
/// it must be on every user event that carries an email.
const EMAIL_NORMALIZED: &str = "emailNormalized";

fn normalize_email(email: &str) -> String {
    email.trim().to_lowercase()
}

/// True when the payload's `updatedAt` is later than `since`.
fn updated_after(payload: &serde_json::Value, since: DateTime<Utc>) -> bool {
    payload
        .get("updatedAt")
        .and_then(|v| serde_json::from_value::<DateTime<Utc>>(v.clone()).ok())
        .is_some_and(|at| at > since)
}

/// The payload of a user creation or update event: the full user state plus
/// [`EMAIL_NORMALIZED`] when the user has an email.
fn user_payload(user: &User) -> Result<serde_json::Value, AuthError> {
    let mut payload = serde_json::to_value(UserRecord(user.clone())).map_err(AuthError::from)?;
    if let (Some(email), Some(obj)) = (&user.email, payload.as_object_mut()) {
        obj.insert(EMAIL_NORMALIZED.into(), normalize_email(email).into());
    }
    Ok(payload)
}

/// What one [`AllsourceAuthAdapter::backfill_normalized_emails`] run did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EmailBackfill {
    /// Live users in the sweep.
    pub scanned: usize,
    /// Users that already carried [`EMAIL_NORMALIZED`] when read.
    pub already_normalized: usize,
    /// Users with no email. They never carry the field.
    pub without_email: usize,
    /// Users this run appended the field to.
    pub backfilled: usize,
    /// Users deleted between the sweep and their append.
    pub gone: usize,
}

/// Refuses a caller-supplied id that would collide with another entity's stream
/// id. `bare_id` strips `auth-<kind>:` from a payload id, so user `auth-user:x`
/// would group with user `x` under `query_all`.
fn check_caller_id(id: &str) -> Result<(), AuthError> {
    if id.starts_with("auth-") && id.contains(':') {
        return Err(AuthError::bad_request(
            "ids that start with \"auth-\" and contain ':' are reserved for stream ids",
        ));
    }
    Ok(())
}

/// A tombstone issued by this version names its identifier, which is what
/// lets [`AllsourceAuthAdapter::find_live_verification`] see it in its single
/// filtered read.
fn verification_tombstone(id: &str) -> serde_json::Value {
    let mut payload = serde_json::json!({ "_deleted": true, "id": id });
    if let Some(identifier) = identifier_of(id) {
        payload["identifier"] = serde_json::Value::String(identifier.to_string());
    }
    payload
}

/// A verification id is `<identifier>#<uuid>`; ids issued before that, or
/// too long to tag, are a bare uuid and name no identifier.
fn identifier_of(id: &str) -> Option<&str> {
    id.rsplit_once('#').map(|(identifier, _)| identifier)
}

/// Core refuses a longer entity id. A verification whose tagged id would not
/// fit keeps a bare uuid and the two-read lookup.
const MAX_ENTITY_ID_LEN: usize = 128;

// Entity ID helpers
fn user_entity(id: &str) -> String {
    format!("auth-user:{id}")
}
fn session_entity(token: &str) -> String {
    format!("auth-session:{token}")
}
fn account_entity(id: &str) -> String {
    format!("auth-account:{id}")
}
fn verification_entity(id: &str) -> String {
    format!("auth-verification:{id}")
}
fn org_entity(id: &str) -> String {
    format!("auth-org:{id}")
}
fn member_entity(id: &str) -> String {
    format!("auth-member:{id}")
}
fn invitation_entity(id: &str) -> String {
    format!("auth-invitation:{id}")
}
fn two_factor_entity(id: &str) -> String {
    format!("auth-2fa:{id}")
}
fn api_key_entity(id: &str) -> String {
    format!("auth-apikey:{id}")
}
fn passkey_entity(id: &str) -> String {
    format!("auth-passkey:{id}")
}

/// Stream of a creation payload keyed by its `id`.
fn by_id(entity: fn(&str) -> String) -> impl Fn(&serde_json::Value) -> Option<String> {
    move |payload: &serde_json::Value| {
        payload
            .get("id")
            .and_then(serde_json::Value::as_str)
            .map(entity)
    }
}

/// Stream of a session creation payload, which is keyed by its `token`.
fn session_of(payload: &serde_json::Value) -> Option<String> {
    payload
        .get("token")
        .and_then(serde_json::Value::as_str)
        .map(session_entity)
}

// ── UserOps ──

#[async_trait]
impl UserOps for AllsourceAuthAdapter {
    type User = User;

    async fn create_user(&self, input: CreateUser) -> AuthResult<User> {
        validate_metadata(input.metadata.as_ref())?;
        if let Some(id) = &input.id {
            check_caller_id(id)?;
        }

        let id = input
            .id
            .clone()
            .unwrap_or_else(|| Uuid::new_v4().to_string());

        // Check email uniqueness against CURRENT folded state (issue #214) so a
        // user whose email arrived via auth.user.updated still blocks a duplicate.
        if let Some(email) = &input.email {
            if self.get_user_by_email(email).await?.is_some() {
                return Err(AuthError::config("Email already exists"));
            }
        }

        // Check username uniqueness (same folded-state lookup).
        if let Some(username) = &input.username {
            if self.get_user_by_username(username).await?.is_some() {
                return Err(AuthError::conflict(
                    "A user with this username already exists",
                ));
            }
        }

        let now = Utc::now();
        let user = User {
            id: id.clone(),
            email: input.email,
            name: input.name,
            image: input.image,
            email_verified: input.email_verified.unwrap_or(false),
            created_at: now,
            updated_at: now,
            username: input.username,
            display_username: input.display_username,
            two_factor_enabled: false,
            role: input.role,
            banned: false,
            ban_reason: None,
            ban_expires: None,
            metadata: input.metadata.unwrap_or(serde_json::Value::Null),
        };

        // Serialize through `UserRecord` so `metadata` round-trips through
        // the event payload. Plain `serde_json::to_value(&user)` would drop
        // the field because of upstream `#[serde(skip)]` (issue #187).
        let payload = user_payload(&user)?;
        let created = self
            .client
            .compare_append(&user_entity(&id), "auth.user.created", payload, 0)
            .await
            .map_err(AuthError::from)?;
        if !created {
            return Err(AuthError::conflict(format!("user {id} already exists")));
        }

        // Store password in the account, not the user (matches better-auth pattern)
        // Password is handled via AccountOps

        Ok(user)
    }

    async fn get_user_by_id(&self, id: &str) -> AuthResult<Option<User>> {
        let record: Option<UserRecord> = self
            .client
            .get_latest(&user_entity(id))
            .await
            .map_err(AuthError::from)?;
        Ok(record.map(UserRecord::into_user))
    }

    /// Case-insensitive. One read on [`EMAIL_NORMALIZED`] finds every user written
    /// by this version. Users written before the field existed are found by an
    /// exact-case read on `email` for the typed address, until
    /// [`AllsourceAuthAdapter::backfill_normalized_emails`] has run. Neither read
    /// scans: each is one `payload_filter` request per page.
    async fn get_user_by_email(&self, email: &str) -> AuthResult<Option<User>> {
        let mut seen = HashSet::new();
        let mut found = self
            .live_users(EMAIL_NORMALIZED, &normalize_email(email), &mut seen)
            .await?;
        found.extend(self.live_users("email", email, &mut seen).await?);
        Ok(oldest(found))
    }

    async fn get_user_by_username(&self, username: &str) -> AuthResult<Option<User>> {
        let mut seen = HashSet::new();
        Ok(oldest(
            self.live_users("username", username, &mut seen).await?,
        ))
    }

    async fn update_user(&self, id: &str, update: UpdateUser) -> AuthResult<User> {
        validate_metadata(update.metadata.as_ref())?;

        let mut user = self
            .get_user_by_id(id)
            .await?
            .ok_or(AuthError::UserNotFound)?;

        if let Some(email) = &update.email {
            let unchanged = user
                .email
                .as_deref()
                .is_some_and(|current| normalize_email(current) == normalize_email(email));
            if !unchanged {
                if let Some(holder) = self.get_user_by_email(email).await? {
                    if holder.id != id {
                        return Err(AuthError::conflict("Email already exists"));
                    }
                }
            }
        }

        if let Some(email) = update.email {
            user.email = Some(email);
        }
        if let Some(name) = update.name {
            user.name = Some(name);
        }
        if let Some(image) = update.image {
            user.image = Some(image);
        }
        if let Some(verified) = update.email_verified {
            user.email_verified = verified;
        }
        if let Some(username) = update.username {
            user.username = Some(username);
        }
        if let Some(display_username) = update.display_username {
            user.display_username = Some(display_username);
        }
        if let Some(role) = update.role {
            user.role = Some(role);
        }
        if let Some(banned) = update.banned {
            user.banned = banned;
        }
        if let Some(ban_reason) = update.ban_reason {
            user.ban_reason = Some(ban_reason);
        }
        if let Some(ban_expires) = update.ban_expires {
            user.ban_expires = Some(ban_expires);
        }
        if let Some(two_factor_enabled) = update.two_factor_enabled {
            user.two_factor_enabled = two_factor_enabled;
        }
        if let Some(metadata) = update.metadata {
            user.metadata = metadata;
        }
        user.updated_at = Utc::now();

        // Round-trip metadata via UserRecord (see create_user).
        let payload = user_payload(&user)?;
        self.client
            .append_event(&user_entity(id), "auth.user.updated", payload)
            .await
            .map_err(AuthError::from)?;

        Ok(user)
    }

    async fn delete_user(&self, id: &str) -> AuthResult<()> {
        self.client
            .append_delete(&user_entity(id), "auth.user.deleted")
            .await
            .map_err(AuthError::from)
    }

    async fn list_users(&self, params: ListUsersParams) -> AuthResult<(Vec<User>, usize)> {
        let records: Vec<UserRecord> = self
            .client
            .query_all("auth.user.", "user")
            .await
            .map_err(AuthError::from)?;
        let mut users: Vec<User> = records.into_iter().map(UserRecord::into_user).collect();

        // Apply search filter
        if let Some(search_value) = &params.search_value {
            let field = params.search_field.as_deref().unwrap_or("email");
            let op = params.search_operator.as_deref().unwrap_or("contains");
            let sv = search_value.to_lowercase();
            users.retain(|u| {
                let field_val = match field {
                    "name" => u.name.as_deref().unwrap_or("").to_lowercase(),
                    _ => u.email.as_deref().unwrap_or("").to_lowercase(),
                };
                match op {
                    "starts_with" => field_val.starts_with(&sv),
                    "ends_with" => field_val.ends_with(&sv),
                    _ => field_val.contains(&sv),
                }
            });
        }

        // Apply filter
        if let Some(filter_value) = &params.filter_value {
            let field = params.filter_field.as_deref().unwrap_or("email");
            let op = params.filter_operator.as_deref().unwrap_or("eq");
            let fv = filter_value.to_lowercase();
            users.retain(|u| {
                let field_val = match field {
                    "name" => u.name.as_deref().unwrap_or("").to_lowercase(),
                    "role" => u.role.as_deref().unwrap_or("").to_lowercase(),
                    _ => u.email.as_deref().unwrap_or("").to_lowercase(),
                };
                match op {
                    "contains" => field_val.contains(&fv),
                    "starts_with" => field_val.starts_with(&fv),
                    "ends_with" => field_val.ends_with(&fv),
                    "ne" => field_val != fv,
                    _ => field_val == fv,
                }
            });
        }

        let total = users.len();
        let offset = params.offset.unwrap_or(0);
        let limit = params.limit.unwrap_or(100);
        let paged: Vec<User> = users.into_iter().skip(offset).take(limit).collect();

        Ok((paged, total))
    }
}

// ── SessionOps ──

#[async_trait]
impl SessionOps for AllsourceAuthAdapter {
    type Session = Session;

    async fn create_session(&self, input: CreateSession) -> AuthResult<Session> {
        let id = Uuid::new_v4().to_string();
        let token = format!("session_{}", Uuid::new_v4());
        let now = Utc::now();

        let session = Session {
            id,
            token: token.clone(),
            user_id: input.user_id,
            expires_at: input.expires_at,
            created_at: now,
            updated_at: now,
            ip_address: input.ip_address,
            user_agent: input.user_agent,
            impersonated_by: input.impersonated_by,
            active_organization_id: input.active_organization_id,
            active: true,
        };

        let payload = serde_json::to_value(&session).map_err(AuthError::from)?;
        self.client
            .append_event(&session_entity(&token), "auth.session.created", payload)
            .await
            .map_err(AuthError::from)?;

        Ok(session)
    }

    async fn get_session(&self, token: &str) -> AuthResult<Option<Session>> {
        let session: Option<Session> = self
            .client
            .get_latest_session(&session_entity(token))
            .await
            .map_err(AuthError::from)?;
        // Session.active is #[serde(skip)] so it defaults to false after deserialization.
        // Non-deleted sessions retrieved from the store are active.
        Ok(session.map(|mut s| {
            s.active = true;
            s
        }))
    }

    async fn get_user_sessions(&self, user_id: &str) -> AuthResult<Vec<Session>> {
        // Every session event carries userId, so the whole session type is
        // matched; each candidate is then read at its current state.
        let sessions: Vec<Session> = self
            .client
            .find_live(
                "auth.session.",
                &[("userId", user_id)],
                session_of,
                |_: &Session| true,
                usize::MAX,
                SWEEP,
            )
            .await
            .map_err(AuthError::from)?;
        Ok(sessions
            .into_iter()
            .map(|mut s| {
                s.active = true;
                s
            })
            .collect())
    }

    async fn update_session_expiry(
        &self,
        token: &str,
        expires_at: DateTime<Utc>,
    ) -> AuthResult<()> {
        if let Some(mut session) = self.get_session(token).await? {
            session.expires_at = expires_at;
            session.updated_at = Utc::now();
            let payload = serde_json::to_value(&session).map_err(AuthError::from)?;
            self.client
                .append_event(
                    &session_entity(token),
                    "auth.session.expiry_updated",
                    payload,
                )
                .await
                .map_err(AuthError::from)?;
        }
        Ok(())
    }

    async fn delete_session(&self, token: &str) -> AuthResult<()> {
        self.client
            .append_delete(&session_entity(token), "auth.session.deleted")
            .await
            .map_err(AuthError::from)
    }

    async fn delete_user_sessions(&self, user_id: &str) -> AuthResult<()> {
        let sessions = self.get_user_sessions(user_id).await?;
        for session in sessions {
            self.delete_session(&session.token).await?;
        }
        Ok(())
    }

    async fn delete_expired_sessions(&self) -> AuthResult<usize> {
        Ok(0)
    }

    async fn update_session_active_organization(
        &self,
        token: &str,
        organization_id: Option<&str>,
    ) -> AuthResult<Session> {
        let mut session = self
            .get_session(token)
            .await?
            .ok_or(AuthError::SessionNotFound)?;

        session.active_organization_id = organization_id.map(|s| s.to_string());
        session.updated_at = Utc::now();

        let payload = serde_json::to_value(&session).map_err(AuthError::from)?;
        self.client
            .append_event(&session_entity(token), "auth.session.updated", payload)
            .await
            .map_err(AuthError::from)?;

        Ok(session)
    }
}

// ── AccountOps ──

#[async_trait]
impl AccountOps for AllsourceAuthAdapter {
    type Account = Account;

    async fn create_account(&self, input: CreateAccount) -> AuthResult<Account> {
        let id = Uuid::new_v4().to_string();
        let now = Utc::now();

        let account = Account {
            id: id.clone(),
            account_id: input.account_id,
            provider_id: input.provider_id,
            user_id: input.user_id,
            access_token: input.access_token,
            refresh_token: input.refresh_token,
            id_token: input.id_token,
            access_token_expires_at: input.access_token_expires_at,
            refresh_token_expires_at: input.refresh_token_expires_at,
            scope: input.scope,
            password: input.password,
            created_at: now,
            updated_at: now,
        };

        let payload = serde_json::to_value(&account).map_err(AuthError::from)?;
        self.client
            .append_event(&account_entity(&id), "auth.account.created", payload)
            .await
            .map_err(AuthError::from)?;

        Ok(account)
    }

    async fn get_account(
        &self,
        provider: &str,
        provider_account_id: &str,
    ) -> AuthResult<Option<Account>> {
        // Filter on creations only: every sign-in appends an `updated` event
        // carrying the same lookup fields, so a match on any account event
        // fills the window with copies of one account.
        self.find_live_created(
            "auth.account.created",
            &[("providerId", provider), ("accountId", provider_account_id)],
            account_entity,
            |current: &Account| {
                current.provider_id == provider && current.account_id == provider_account_id
            },
        )
        .await
    }

    async fn get_user_accounts(&self, user_id: &str) -> AuthResult<Vec<Account>> {
        self.client
            .find_live(
                "auth.account.",
                &[("userId", user_id)],
                by_id(account_entity),
                |_: &Account| true,
                usize::MAX,
                SWEEP,
            )
            .await
            .map_err(AuthError::from)
    }

    async fn update_account(&self, id: &str, update: UpdateAccount) -> AuthResult<Account> {
        let mut account: Account = self
            .client
            .get_latest(&account_entity(id))
            .await
            .map_err(AuthError::from)?
            .ok_or_else(|| AuthError::not_found("Account not found"))?;

        if let Some(access_token) = update.access_token {
            account.access_token = Some(access_token);
        }
        if let Some(refresh_token) = update.refresh_token {
            account.refresh_token = Some(refresh_token);
        }
        if let Some(id_token) = update.id_token {
            account.id_token = Some(id_token);
        }
        if let Some(expires_at) = update.access_token_expires_at {
            account.access_token_expires_at = Some(expires_at);
        }
        if let Some(expires_at) = update.refresh_token_expires_at {
            account.refresh_token_expires_at = Some(expires_at);
        }
        if let Some(scope) = update.scope {
            account.scope = Some(scope);
        }
        if let Some(password) = update.password {
            account.password = Some(password);
        }
        account.updated_at = Utc::now();

        let payload = serde_json::to_value(&account).map_err(AuthError::from)?;
        self.client
            .append_event(&account_entity(id), "auth.account.updated", payload)
            .await
            .map_err(AuthError::from)?;

        Ok(account)
    }

    async fn delete_account(&self, id: &str) -> AuthResult<()> {
        let current: Option<Account> = self
            .client
            .get_latest_windowed(&account_entity(id), ENTITY_WINDOW)
            .await
            .map_err(AuthError::from)?;
        let mut payload = serde_json::json!({ "_deleted": true, "id": id });
        if let Some(account) = current {
            payload["providerId"] = serde_json::Value::String(account.provider_id);
            payload["accountId"] = serde_json::Value::String(account.account_id);
        }
        self.client
            .append_event(&account_entity(id), "auth.account.deleted", payload)
            .await
            .map_err(AuthError::from)
    }
}

// ── VerificationOps ──

#[async_trait]
impl VerificationOps for AllsourceAuthAdapter {
    type Verification = Verification;

    async fn create_verification(&self, input: CreateVerification) -> AuthResult<Verification> {
        let uuid = Uuid::new_v4().to_string();
        let tagged = format!("{}#{uuid}", input.identifier);
        let id = if verification_entity(&tagged).len() <= MAX_ENTITY_ID_LEN {
            tagged
        } else {
            uuid
        };
        let now = Utc::now();

        let verification = Verification {
            id: id.clone(),
            identifier: input.identifier,
            value: input.value,
            expires_at: input.expires_at,
            created_at: now,
            updated_at: now,
        };

        let payload = serde_json::to_value(&verification).map_err(AuthError::from)?;
        self.client
            .append_event(
                &verification_entity(&id),
                "auth.verification.created",
                payload,
            )
            .await
            .map_err(AuthError::from)?;

        Ok(verification)
    }

    async fn get_verification(
        &self,
        identifier: &str,
        value: &str,
    ) -> AuthResult<Option<Verification>> {
        self.find_live_created(
            "auth.verification.created",
            &[("identifier", identifier), ("value", value)],
            verification_entity,
            |v: &Verification| {
                v.identifier == identifier && v.value == value && v.expires_at > Utc::now()
            },
        )
        .await
    }

    async fn get_verification_by_value(&self, value: &str) -> AuthResult<Option<Verification>> {
        let now = Utc::now();
        self.find_live_created(
            "auth.verification.created",
            &[("value", value)],
            verification_entity,
            |v: &Verification| v.value == value && v.expires_at > now,
        )
        .await
    }

    async fn get_verification_by_identifier(
        &self,
        identifier: &str,
    ) -> AuthResult<Option<Verification>> {
        self.find_live_verification(identifier).await
    }

    async fn consume_verification(
        &self,
        identifier: &str,
        value: &str,
    ) -> AuthResult<Option<Verification>> {
        let mut matches = Matches::new(
            "auth.verification.created",
            &[("identifier", identifier), ("value", value)],
            NEWEST,
        );
        let mut seen = HashSet::new();
        while let Some(events) = self
            .client
            .next_page(&mut matches)
            .await
            .map_err(AuthError::from)?
        {
            for event in events {
                let Some(id) = event.payload.get("id").and_then(serde_json::Value::as_str) else {
                    continue;
                };
                if !seen.insert(id.to_owned()) {
                    continue;
                }
                let entity = verification_entity(id);
                let current: Option<(Verification, u64)> = self
                    .client
                    .get_latest_versioned(&entity, ENTITY_WINDOW)
                    .await
                    .map_err(AuthError::from)?;
                let Some((v, revision)) = current.filter(|(v, _)| {
                    v.id == id
                        && v.identifier == identifier
                        && v.value == value
                        && v.expires_at > Utc::now()
                }) else {
                    continue;
                };
                let consumed = self
                    .client
                    .compare_append(
                        &entity,
                        "auth.verification.consumed",
                        verification_tombstone(id),
                        revision,
                    )
                    .await?;
                return Ok(consumed.then_some(v));
            }
        }
        Ok(None)
    }

    /// Fenced on the stream version it read, and refused when the
    /// verification is already gone: the OAuth callback looks a state up and
    /// then deletes it, so of two callbacks presenting the same state only
    /// the one whose delete lands may sign in.
    async fn delete_verification(&self, id: &str) -> AuthResult<()> {
        let entity = verification_entity(id);
        let current: Option<(Verification, u64)> = self
            .client
            .get_latest_versioned(&entity, ENTITY_WINDOW)
            .await
            .map_err(AuthError::from)?;
        let Some((_, revision)) = current else {
            return Err(AuthError::bad_request("Invalid or expired verification"));
        };
        let deleted = self
            .client
            .compare_append(
                &entity,
                "auth.verification.deleted",
                verification_tombstone(id),
                revision,
            )
            .await?;
        if deleted {
            Ok(())
        } else {
            Err(AuthError::bad_request("Invalid or expired verification"))
        }
    }

    async fn delete_expired_verifications(&self) -> AuthResult<usize> {
        Ok(0)
    }
}

// ── OrganizationOps ──

#[async_trait]
impl OrganizationOps for AllsourceAuthAdapter {
    type Organization = Organization;

    async fn create_organization(&self, input: CreateOrganization) -> AuthResult<Organization> {
        if let Some(id) = &input.id {
            check_caller_id(id)?;
        }
        // Check slug uniqueness against live organizations only.
        if self.get_organization_by_slug(&input.slug).await?.is_some() {
            return Err(AuthError::conflict("Organization slug already exists"));
        }

        let id = input
            .id
            .clone()
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let now = Utc::now();

        let org = Organization {
            id: id.clone(),
            name: input.name,
            slug: input.slug,
            logo: input.logo,
            metadata: input.metadata,
            created_at: now,
            updated_at: now,
        };

        let payload = serde_json::to_value(&org).map_err(AuthError::from)?;
        let created = self
            .client
            .compare_append(&org_entity(&id), "auth.org.created", payload, 0)
            .await
            .map_err(AuthError::from)?;
        if !created {
            return Err(AuthError::conflict(format!(
                "organization {id} already exists"
            )));
        }

        Ok(org)
    }

    async fn get_organization_by_id(&self, id: &str) -> AuthResult<Option<Organization>> {
        self.client
            .get_latest(&org_entity(id))
            .await
            .map_err(AuthError::from)
    }

    /// The slug is mutable, so every organisation event is matched: a rename
    /// moves the slug to the updated event, and the entity read confirms it.
    async fn get_organization_by_slug(&self, slug: &str) -> AuthResult<Option<Organization>> {
        let live: Vec<Organization> = self
            .client
            .find_live(
                "auth.org.",
                &[("slug", slug)],
                by_id(org_entity),
                |_: &Organization| true,
                1,
                SWEEP,
            )
            .await
            .map_err(AuthError::from)?;
        Ok(live.into_iter().next())
    }

    async fn update_organization(
        &self,
        id: &str,
        update: UpdateOrganization,
    ) -> AuthResult<Organization> {
        let mut org: Organization = self
            .get_organization_by_id(id)
            .await?
            .ok_or_else(|| AuthError::not_found("Organization not found"))?;

        if let Some(name) = update.name {
            org.name = name;
        }
        if let Some(slug) = update.slug {
            org.slug = slug;
        }
        if let Some(logo) = update.logo {
            org.logo = Some(logo);
        }
        if let Some(metadata) = update.metadata {
            org.metadata = Some(metadata);
        }
        org.updated_at = Utc::now();

        let payload = serde_json::to_value(&org).map_err(AuthError::from)?;
        self.client
            .append_event(&org_entity(id), "auth.org.updated", payload)
            .await
            .map_err(AuthError::from)?;

        Ok(org)
    }

    async fn delete_organization(&self, id: &str) -> AuthResult<()> {
        self.client
            .append_delete(&org_entity(id), "auth.org.deleted")
            .await
            .map_err(AuthError::from)?;

        // Also delete members and invitations for this org
        let members: Vec<Member> = self
            .live_by_field(
                "auth.member.created",
                "organizationId",
                id,
                by_id(member_entity),
                usize::MAX,
            )
            .await?;
        for m in members {
            self.client
                .append_delete(&member_entity(&m.id), "auth.member.deleted")
                .await
                .map_err(AuthError::from)?;
        }

        let invitations: Vec<Invitation> = self
            .live_by_field(
                "auth.invitation.created",
                "organizationId",
                id,
                by_id(invitation_entity),
                usize::MAX,
            )
            .await?;
        for i in invitations {
            self.client
                .append_delete(&invitation_entity(&i.id), "auth.invitation.deleted")
                .await
                .map_err(AuthError::from)?;
        }

        Ok(())
    }

    async fn list_user_organizations(&self, user_id: &str) -> AuthResult<Vec<Organization>> {
        let members: Vec<Member> = self
            .live_by_field(
                "auth.member.created",
                "userId",
                user_id,
                by_id(member_entity),
                usize::MAX,
            )
            .await?;

        let mut orgs = Vec::new();
        for m in members {
            if let Some(org) = self.get_organization_by_id(&m.organization_id).await? {
                orgs.push(org);
            }
        }
        Ok(orgs)
    }
}

// ── MemberOps ──

#[async_trait]
impl MemberOps for AllsourceAuthAdapter {
    type Member = Member;

    async fn create_member(&self, input: CreateMember) -> AuthResult<Member> {
        // Check if already a member
        let existing: Vec<Member> = self
            .live_by_field(
                "auth.member.created",
                "organizationId",
                &input.organization_id,
                by_id(member_entity),
                usize::MAX,
            )
            .await?;

        if existing.iter().any(|m| m.user_id == input.user_id) {
            return Err(AuthError::conflict(
                "User is already a member of this organization",
            ));
        }

        let id = Uuid::new_v4().to_string();
        let now = Utc::now();

        let member = Member {
            id: id.clone(),
            organization_id: input.organization_id,
            user_id: input.user_id,
            role: input.role,
            created_at: now,
        };

        let payload = serde_json::to_value(&member).map_err(AuthError::from)?;
        self.client
            .append_event(&member_entity(&id), "auth.member.created", payload)
            .await
            .map_err(AuthError::from)?;

        Ok(member)
    }

    async fn get_member(&self, organization_id: &str, user_id: &str) -> AuthResult<Option<Member>> {
        let members: Vec<Member> = self
            .live_by_field(
                "auth.member.created",
                "organizationId",
                organization_id,
                by_id(member_entity),
                usize::MAX,
            )
            .await?;

        Ok(members.into_iter().find(|m| m.user_id == user_id))
    }

    async fn get_member_by_id(&self, id: &str) -> AuthResult<Option<Member>> {
        self.client
            .get_latest(&member_entity(id))
            .await
            .map_err(AuthError::from)
    }

    async fn update_member_role(&self, member_id: &str, role: &str) -> AuthResult<Member> {
        let mut member: Member = self
            .get_member_by_id(member_id)
            .await?
            .ok_or_else(|| AuthError::not_found("Member not found"))?;

        member.role = role.to_string();

        let payload = serde_json::to_value(&member).map_err(AuthError::from)?;
        self.client
            .append_event(&member_entity(member_id), "auth.member.updated", payload)
            .await
            .map_err(AuthError::from)?;

        Ok(member)
    }

    async fn delete_member(&self, member_id: &str) -> AuthResult<()> {
        self.client
            .append_delete(&member_entity(member_id), "auth.member.deleted")
            .await
            .map_err(AuthError::from)
    }

    async fn list_organization_members(&self, organization_id: &str) -> AuthResult<Vec<Member>> {
        self.live_by_field(
            "auth.member.created",
            "organizationId",
            organization_id,
            by_id(member_entity),
            usize::MAX,
        )
        .await
    }

    async fn count_organization_members(&self, organization_id: &str) -> AuthResult<usize> {
        Ok(self.list_organization_members(organization_id).await?.len())
    }

    async fn count_organization_owners(&self, organization_id: &str) -> AuthResult<usize> {
        let members = self.list_organization_members(organization_id).await?;
        Ok(members.iter().filter(|m| m.role == "owner").count())
    }
}

// ── InvitationOps ──

#[async_trait]
impl InvitationOps for AllsourceAuthAdapter {
    type Invitation = Invitation;

    async fn create_invitation(&self, input: CreateInvitation) -> AuthResult<Invitation> {
        let id = Uuid::new_v4().to_string();
        let now = Utc::now();

        let invitation = Invitation {
            id: id.clone(),
            organization_id: input.organization_id,
            email: input.email,
            role: input.role,
            status: InvitationStatus::Pending,
            inviter_id: input.inviter_id,
            expires_at: input.expires_at,
            created_at: now,
        };

        let payload = serde_json::to_value(&invitation).map_err(AuthError::from)?;
        self.client
            .append_event(&invitation_entity(&id), "auth.invitation.created", payload)
            .await
            .map_err(AuthError::from)?;

        Ok(invitation)
    }

    async fn get_invitation_by_id(&self, id: &str) -> AuthResult<Option<Invitation>> {
        self.client
            .get_latest(&invitation_entity(id))
            .await
            .map_err(AuthError::from)
    }

    async fn get_pending_invitation(
        &self,
        organization_id: &str,
        email: &str,
    ) -> AuthResult<Option<Invitation>> {
        let invitations: Vec<Invitation> = self
            .live_by_field(
                "auth.invitation.created",
                "organizationId",
                organization_id,
                by_id(invitation_entity),
                usize::MAX,
            )
            .await?;

        Ok(invitations.into_iter().find(|i| {
            i.email.to_lowercase() == email.to_lowercase() && i.status == InvitationStatus::Pending
        }))
    }

    async fn update_invitation_status(
        &self,
        id: &str,
        status: InvitationStatus,
    ) -> AuthResult<Invitation> {
        let mut invitation = self
            .get_invitation_by_id(id)
            .await?
            .ok_or_else(|| AuthError::not_found("Invitation not found"))?;

        invitation.status = status;

        let payload = serde_json::to_value(&invitation).map_err(AuthError::from)?;
        self.client
            .append_event(&invitation_entity(id), "auth.invitation.updated", payload)
            .await
            .map_err(AuthError::from)?;

        Ok(invitation)
    }

    async fn list_organization_invitations(
        &self,
        organization_id: &str,
    ) -> AuthResult<Vec<Invitation>> {
        self.live_by_field(
            "auth.invitation.created",
            "organizationId",
            organization_id,
            by_id(invitation_entity),
            usize::MAX,
        )
        .await
    }

    async fn list_user_invitations(&self, email: &str) -> AuthResult<Vec<Invitation>> {
        let all: Vec<Invitation> = self
            .live_by_field(
                "auth.invitation.created",
                "email",
                email,
                by_id(invitation_entity),
                usize::MAX,
            )
            .await?;

        let now = Utc::now();
        Ok(all
            .into_iter()
            .filter(|i| i.status == InvitationStatus::Pending && i.expires_at > now)
            .collect())
    }
}

// ── TwoFactorOps ──

#[async_trait]
impl TwoFactorOps for AllsourceAuthAdapter {
    type TwoFactor = TwoFactor;

    async fn create_two_factor(&self, input: CreateTwoFactor) -> AuthResult<TwoFactor> {
        // Check if user already has 2FA
        if self
            .get_two_factor_by_user_id(&input.user_id)
            .await?
            .is_some()
        {
            return Err(AuthError::conflict(
                "Two-factor authentication already enabled for this user",
            ));
        }

        let id = Uuid::new_v4().to_string();
        let now = Utc::now();

        let two_factor = TwoFactor {
            id: id.clone(),
            secret: input.secret,
            backup_codes: input.backup_codes,
            user_id: input.user_id,
            created_at: now,
            updated_at: now,
        };

        let payload = serde_json::to_value(&two_factor).map_err(AuthError::from)?;
        self.client
            .append_event(&two_factor_entity(&id), "auth.two_factor.created", payload)
            .await
            .map_err(AuthError::from)?;

        Ok(two_factor)
    }

    async fn get_two_factor_by_user_id(&self, user_id: &str) -> AuthResult<Option<TwoFactor>> {
        let live: Vec<TwoFactor> = self
            .live_by_field(
                "auth.two_factor.created",
                "userId",
                user_id,
                by_id(two_factor_entity),
                1,
            )
            .await?;
        Ok(live.into_iter().next())
    }

    async fn update_two_factor_backup_codes(
        &self,
        user_id: &str,
        backup_codes: &str,
    ) -> AuthResult<TwoFactor> {
        let mut tf = self
            .get_two_factor_by_user_id(user_id)
            .await?
            .ok_or_else(|| AuthError::not_found("Two-factor record not found"))?;

        tf.backup_codes = Some(backup_codes.to_string());
        tf.updated_at = Utc::now();

        let payload = serde_json::to_value(&tf).map_err(AuthError::from)?;
        self.client
            .append_event(
                &two_factor_entity(&tf.id),
                "auth.two_factor.updated",
                payload,
            )
            .await
            .map_err(AuthError::from)?;

        Ok(tf)
    }

    async fn delete_two_factor(&self, user_id: &str) -> AuthResult<()> {
        if let Some(tf) = self.get_two_factor_by_user_id(user_id).await? {
            self.client
                .append_delete(&two_factor_entity(&tf.id), "auth.two_factor.deleted")
                .await
                .map_err(AuthError::from)?;
        }
        Ok(())
    }
}

// ── ApiKeyOps ──

#[async_trait]
impl ApiKeyOps for AllsourceAuthAdapter {
    type ApiKey = ApiKey;

    async fn create_api_key(&self, input: CreateApiKey) -> AuthResult<ApiKey> {
        // Check hash uniqueness
        if self.get_api_key_by_hash(&input.key_hash).await?.is_some() {
            return Err(AuthError::conflict("API key already exists"));
        }

        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();

        let api_key = ApiKey {
            id: id.clone(),
            name: input.name,
            start: input.start,
            prefix: input.prefix,
            key_hash: input.key_hash,
            user_id: input.user_id,
            refill_interval: input.refill_interval,
            refill_amount: input.refill_amount,
            last_refill_at: None,
            enabled: input.enabled,
            rate_limit_enabled: input.rate_limit_enabled,
            rate_limit_time_window: input.rate_limit_time_window,
            rate_limit_max: input.rate_limit_max,
            request_count: Some(0),
            remaining: input.remaining,
            last_request: None,
            expires_at: input.expires_at,
            created_at: now.clone(),
            updated_at: now,
            permissions: input.permissions,
            metadata: input.metadata,
        };

        let payload = serde_json::to_value(&api_key).map_err(AuthError::from)?;
        self.client
            .append_event(&api_key_entity(&id), "auth.api_key.created", payload)
            .await
            .map_err(AuthError::from)?;

        Ok(api_key)
    }

    async fn get_api_key_by_id(&self, id: &str) -> AuthResult<Option<ApiKey>> {
        self.client
            .get_latest(&api_key_entity(id))
            .await
            .map_err(AuthError::from)
    }

    async fn get_api_key_by_hash(&self, hash: &str) -> AuthResult<Option<ApiKey>> {
        let live: Vec<ApiKey> = self
            .live_by_field(
                "auth.api_key.created",
                "key",
                hash,
                by_id(api_key_entity),
                1,
            )
            .await?;
        Ok(live.into_iter().next())
    }

    async fn list_api_keys_by_user(&self, user_id: &str) -> AuthResult<Vec<ApiKey>> {
        let mut keys: Vec<ApiKey> = self
            .live_by_field(
                "auth.api_key.created",
                "userId",
                user_id,
                by_id(api_key_entity),
                usize::MAX,
            )
            .await?;

        keys.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(keys)
    }

    async fn update_api_key(&self, id: &str, update: UpdateApiKey) -> AuthResult<ApiKey> {
        let mut key = self
            .get_api_key_by_id(id)
            .await?
            .ok_or_else(|| AuthError::not_found("API key not found"))?;

        if let Some(name) = update.name {
            key.name = Some(name);
        }
        if let Some(enabled) = update.enabled {
            key.enabled = enabled;
        }
        if let Some(remaining) = update.remaining {
            key.remaining = Some(remaining);
        }
        if let Some(rate_limit_enabled) = update.rate_limit_enabled {
            key.rate_limit_enabled = rate_limit_enabled;
        }
        if let Some(window) = update.rate_limit_time_window {
            key.rate_limit_time_window = Some(window);
        }
        if let Some(max) = update.rate_limit_max {
            key.rate_limit_max = Some(max);
        }
        if let Some(interval) = update.refill_interval {
            key.refill_interval = Some(interval);
        }
        if let Some(amount) = update.refill_amount {
            key.refill_amount = Some(amount);
        }
        if let Some(permissions) = update.permissions {
            key.permissions = Some(permissions);
        }
        if let Some(metadata) = update.metadata {
            key.metadata = Some(metadata);
        }
        if let Some(expires_at) = update.expires_at {
            key.expires_at = expires_at;
        }
        if let Some(last_request) = update.last_request {
            key.last_request = last_request;
        }
        if let Some(request_count) = update.request_count {
            key.request_count = Some(request_count);
        }
        if let Some(last_refill_at) = update.last_refill_at {
            key.last_refill_at = last_refill_at;
        }
        key.updated_at = Utc::now().to_rfc3339();

        let payload = serde_json::to_value(&key).map_err(AuthError::from)?;
        self.client
            .append_event(&api_key_entity(id), "auth.api_key.updated", payload)
            .await
            .map_err(AuthError::from)?;

        Ok(key)
    }

    async fn delete_api_key(&self, id: &str) -> AuthResult<()> {
        self.client
            .append_delete(&api_key_entity(id), "auth.api_key.deleted")
            .await
            .map_err(AuthError::from)
    }

    async fn delete_expired_api_keys(&self) -> AuthResult<usize> {
        let all: Vec<ApiKey> = self
            .client
            .query_all("auth.api_key.", "apikey")
            .await
            .map_err(AuthError::from)?;

        let now = Utc::now();
        let mut deleted = 0;
        for key in all {
            if let Some(expires_at) = &key.expires_at {
                if let Ok(exp) = chrono::DateTime::parse_from_rfc3339(expires_at) {
                    if exp <= now {
                        self.delete_api_key(&key.id).await?;
                        deleted += 1;
                    }
                }
            }
        }
        Ok(deleted)
    }
}

// ── PasskeyOps ──

#[async_trait]
impl PasskeyOps for AllsourceAuthAdapter {
    type Passkey = Passkey;

    async fn create_passkey(&self, input: CreatePasskey) -> AuthResult<Passkey> {
        // Check credential_id uniqueness
        if self
            .get_passkey_by_credential_id(&input.credential_id)
            .await?
            .is_some()
        {
            return Err(AuthError::conflict(
                "A passkey with this credential ID already exists",
            ));
        }

        let id = Uuid::new_v4().to_string();
        let now = Utc::now();

        let passkey = Passkey {
            id: id.clone(),
            name: input.name,
            public_key: input.public_key,
            user_id: input.user_id,
            credential_id: input.credential_id,
            counter: input.counter,
            device_type: input.device_type,
            backed_up: input.backed_up,
            transports: input.transports,
            created_at: now,
        };

        let payload = serde_json::to_value(&passkey).map_err(AuthError::from)?;
        self.client
            .append_event(&passkey_entity(&id), "auth.passkey.created", payload)
            .await
            .map_err(AuthError::from)?;

        Ok(passkey)
    }

    async fn get_passkey_by_id(&self, id: &str) -> AuthResult<Option<Passkey>> {
        self.client
            .get_latest(&passkey_entity(id))
            .await
            .map_err(AuthError::from)
    }

    async fn get_passkey_by_credential_id(
        &self,
        credential_id: &str,
    ) -> AuthResult<Option<Passkey>> {
        let live: Vec<Passkey> = self
            .live_by_field(
                "auth.passkey.created",
                "credentialID",
                credential_id,
                by_id(passkey_entity),
                1,
            )
            .await?;
        Ok(live.into_iter().next())
    }

    async fn list_passkeys_by_user(&self, user_id: &str) -> AuthResult<Vec<Passkey>> {
        let mut passkeys: Vec<Passkey> = self
            .live_by_field(
                "auth.passkey.created",
                "userId",
                user_id,
                by_id(passkey_entity),
                usize::MAX,
            )
            .await?;

        passkeys.sort_by_key(|p| std::cmp::Reverse(p.created_at));
        Ok(passkeys)
    }

    async fn update_passkey_counter(&self, id: &str, counter: u64) -> AuthResult<Passkey> {
        let mut passkey = self
            .get_passkey_by_id(id)
            .await?
            .ok_or_else(|| AuthError::not_found("Passkey not found"))?;

        passkey.counter = counter;

        let payload = serde_json::to_value(&passkey).map_err(AuthError::from)?;
        self.client
            .append_event(&passkey_entity(id), "auth.passkey.updated", payload)
            .await
            .map_err(AuthError::from)?;

        Ok(passkey)
    }

    async fn update_passkey_name(&self, id: &str, name: &str) -> AuthResult<Passkey> {
        let mut passkey = self
            .get_passkey_by_id(id)
            .await?
            .ok_or_else(|| AuthError::not_found("Passkey not found"))?;

        passkey.name = name.to_string();

        let payload = serde_json::to_value(&passkey).map_err(AuthError::from)?;
        self.client
            .append_event(&passkey_entity(id), "auth.passkey.updated", payload)
            .await
            .map_err(AuthError::from)?;

        Ok(passkey)
    }

    async fn delete_passkey(&self, id: &str) -> AuthResult<()> {
        self.client
            .append_delete(&passkey_entity(id), "auth.passkey.deleted")
            .await
            .map_err(AuthError::from)
    }
}

#[cfg(test)]
mod metadata_tests {
    use super::*;

    #[test]
    fn validate_metadata_allows_none() {
        validate_metadata(None).expect("None metadata must be accepted");
    }

    #[test]
    fn validate_metadata_allows_null() {
        validate_metadata(Some(&serde_json::Value::Null)).expect("null metadata must be accepted");
    }

    #[test]
    fn validate_metadata_allows_app_keys() {
        let meta = serde_json::json!({
            "preferred_theme": "dark",
            "feature_flags": ["a", "b"],
        });
        validate_metadata(Some(&meta))
            .expect("ordinary metadata keys must round-trip without error");
    }

    /// better-auth-core 0.10's email/password sign-up writes its hash here.
    #[test]
    fn validate_metadata_accepts_core_password_hash_key() {
        assert_eq!(PASSWORD_HASH_KEY, "password_hash");
        let meta = serde_json::json!({ PASSWORD_HASH_KEY: "$argon2id$v=19$…" });
        validate_metadata(Some(&meta)).expect("better-auth-core's own hash key must be accepted");
    }

    #[test]
    fn validate_metadata_rejects_a_hash_core_never_reads() {
        let meta = serde_json::json!({ "passwordHash": "$2b$10$abcd…" });
        let err = validate_metadata(Some(&meta)).expect_err("passwordHash must be rejected");
        let rendered = format!("{err}");
        assert!(
            rendered.contains("Account.password") && rendered.contains(PASSWORD_HASH_KEY),
            "error must name both fields core reads — got {rendered:?}"
        );
    }

    #[test]
    fn validate_metadata_rejects_each_forbidden_key() {
        for key in FORBIDDEN_METADATA_KEYS {
            let meta = serde_json::json!({ *key: "x" });
            assert!(
                validate_metadata(Some(&meta)).is_err(),
                "metadata key {key} must be rejected"
            );
        }
    }

    #[test]
    fn validate_metadata_warns_but_allows_non_object() {
        // Should not error; tracing::warn is fire-and-forget.
        validate_metadata(Some(&serde_json::json!("just a string"))).unwrap();
        validate_metadata(Some(&serde_json::json!(42))).unwrap();
        validate_metadata(Some(&serde_json::json!(["a", "b"]))).unwrap();
    }
}
