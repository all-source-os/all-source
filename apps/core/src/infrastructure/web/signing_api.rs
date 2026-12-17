//! Approval-gated signing routes (ADR-026 section 4).
//!
//! Request routes trust only the gateway's caller token for the principal;
//! admin routes trust only the owner's signing-admin token. The delegation
//! bearer the gateway also sends admits nothing here on its own. Roles come
//! from Core's grants.

use crate::{
    application::services::signing::{
        AdminActor, ApproveRequest, FileRequest, ListFilter, Principal, RejectRequest,
        RequestState, SigningAvailability, SigningError, SigningRole, SigningService,
    },
    infrastructure::security::{
        middleware::Authenticated,
        signing_tokens::{
            ADMIN_HEADER, CALLER_HEADER, CallerExpectation, TokenError, verify_admin_token,
            verify_caller_token,
        },
    },
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State, rejection::BytesRejection},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::sync::Arc;

pub const REQUESTS_PATH: &str = "/api/v1/signing/requests";
pub const REQUEST_PATH: &str = "/api/v1/signing/requests/{id}";
pub const APPROVE_PATH: &str = "/api/v1/signing/requests/{id}/approve";
pub const REJECT_PATH: &str = "/api/v1/signing/requests/{id}/reject";
pub const CANCEL_PATH: &str = "/api/v1/signing/requests/{id}/cancel";
pub const KEYS_PATH: &str = "/api/v1/signing/keys";
pub const KEY_PATH: &str = "/api/v1/signing/keys/{alias}";
pub const ADMIN_KEYS_PATH: &str = "/api/v1/signing/admin/keys";
pub const ADMIN_IMPORT_PATH: &str = "/api/v1/signing/admin/keys/import";
pub const ADMIN_DISABLE_PATH: &str = "/api/v1/signing/admin/keys/{alias}/disable";
pub const ADMIN_ENABLE_PATH: &str = "/api/v1/signing/admin/keys/{alias}/enable";
pub const ADMIN_GRANTS_PATH: &str = "/api/v1/signing/admin/grants";
pub const ADMIN_REVOKE_PATH: &str = "/api/v1/signing/admin/grants/revoke";

const LIMIT_SMALL: usize = 1 << 10;
const LIMIT_ADMIN: usize = 4 << 10;
const LIMIT_REQUEST: usize = 16 << 10;
const LIMIT_APPROVE: usize = 6 << 20;

#[derive(Clone)]
pub struct SigningApiState {
    signing: SigningAvailability,
}

impl SigningApiState {
    pub fn new(signing: SigningAvailability) -> Self {
        Self { signing }
    }
}

fn refusal(status: u16, code: &str, message: impl Into<String>) -> Response {
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        Json(json!({"error": code, "message": message.into()})),
    )
        .into_response()
}

impl IntoResponse for SigningError {
    fn into_response(self) -> Response {
        refusal(self.status(), self.code(), self.to_string())
    }
}

impl From<TokenError> for SigningError {
    fn from(e: TokenError) -> Self {
        match e {
            TokenError::CallerTokenRequired(reason) => Self::CallerTokenRequired(reason.into()),
            TokenError::AssertionReplayed => Self::AssertionReplayed,
            TokenError::SigningAdminRequired(reason) => Self::SigningAdminRequired(reason.into()),
        }
    }
}

type Outcome = Result<Response, SigningError>;

/// The body under the route's limit; over it is `413 payload_too_large`.
fn body(body: Result<Bytes, BytesRejection>) -> Result<Bytes, SigningError> {
    body.map_err(|e| {
        if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
            SigningError::PayloadTooLarge("body over the route limit".into())
        } else {
            SigningError::InvalidLabel(format!("unreadable body: {e}"))
        }
    })
}

fn parse<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, SigningError> {
    serde_json::from_slice(bytes)
        .map_err(|e| SigningError::InvalidLabel(format!("invalid body: {e}")))
}

/// One admitted request-route call: the service and the proven principal.
struct Caller {
    service: Arc<SigningService>,
    tenant_id: String,
    principal: Principal,
}

#[derive(Clone, Copy)]
struct Call<'a> {
    route: &'static str,
    method: &'static str,
    request_id: Option<&'a str>,
    write: bool,
}

fn admit(
    state: &SigningApiState,
    auth: &Authenticated,
    headers: &HeaderMap,
    call: Call<'_>,
    body: &[u8],
) -> Result<Caller, SigningError> {
    let service = Arc::clone(state.signing.service()?);
    let caller_key = service
        .tokens()
        .caller
        .ok_or(SigningError::Unconfigured("caller public key missing"))?;
    let tenant_id = auth.0.tenant_id().to_string();
    let token = headers
        .get(CALLER_HEADER)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| SigningError::CallerTokenRequired("caller token missing".into()))?;
    let digest = if call.route == APPROVE_PATH || call.route == REJECT_PATH {
        serde_json::from_slice::<Value>(body)
            .ok()
            .and_then(|v| v.get("payload_digest")?.as_str().map(str::to_string))
    } else {
        None
    };
    let route = format!("{} {}", call.method, call.route);
    let now = service.clock().now().timestamp();
    let claims = verify_caller_token(
        token,
        &caller_key,
        &CallerExpectation {
            tenant_id: &tenant_id,
            route: &route,
            body,
            request_id: call.request_id,
            payload_digest: digest.as_deref(),
        },
        now,
    )?;
    if call.write {
        service
            .replay_guard()
            .check_and_record(&tenant_id, &claims.assertion_jti, now)?;
    }
    Ok(Caller {
        service,
        tenant_id,
        principal: Principal {
            client_id: claims.client_id,
            thumbprint: claims.thumbprint,
        },
    })
}

fn ok(status: StatusCode, value: impl serde::Serialize) -> Outcome {
    Ok((status, Json(value)).into_response())
}

async fn file_request(
    State(state): State<SigningApiState>,
    auth: Authenticated,
    headers: HeaderMap,
    raw: Result<Bytes, BytesRejection>,
) -> Outcome {
    let raw = body(raw)?;
    let call = Call {
        route: REQUESTS_PATH,
        method: "POST",
        request_id: None,
        write: true,
    };
    let c = admit(&state, &auth, &headers, call, &raw)?;
    let input: FileRequest = parse(&raw)?;
    let (view, created) = c
        .service
        .file_request(&c.tenant_id, &c.principal, input)
        .await?;
    ok(
        if created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        view,
    )
}

#[derive(Debug, Deserialize)]
struct ListQuery {
    state: Option<String>,
    purpose: Option<String>,
    limit: Option<usize>,
    after: Option<String>,
}

async fn list_requests(
    State(state): State<SigningApiState>,
    auth: Authenticated,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Outcome {
    let call = Call {
        route: REQUESTS_PATH,
        method: "GET",
        request_id: None,
        write: false,
    };
    let c = admit(&state, &auth, &headers, call, b"")?;
    let filter = ListFilter {
        state: query
            .state
            .as_deref()
            .map(RequestState::parse)
            .transpose()?,
        purpose: query.purpose,
        limit: query.limit,
        after: query.after,
    };
    ok(
        StatusCode::OK,
        c.service
            .list_requests(&c.tenant_id, &c.principal, &filter)?,
    )
}

async fn get_request(
    State(state): State<SigningApiState>,
    auth: Authenticated,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Outcome {
    let call = Call {
        route: REQUEST_PATH,
        method: "GET",
        request_id: None,
        write: false,
    };
    let c = admit(&state, &auth, &headers, call, b"")?;
    ok(
        StatusCode::OK,
        c.service.get_request(&c.tenant_id, &c.principal, &id)?,
    )
}

async fn approve_request(
    State(state): State<SigningApiState>,
    auth: Authenticated,
    headers: HeaderMap,
    Path(id): Path<String>,
    raw: Result<Bytes, BytesRejection>,
) -> Outcome {
    let raw = body(raw)?;
    let call = Call {
        route: APPROVE_PATH,
        method: "POST",
        request_id: Some(&id),
        write: true,
    };
    let c = admit(&state, &auth, &headers, call, &raw)?;
    let input: ApproveRequest = parse(&raw)?;
    ok(
        StatusCode::OK,
        c.service
            .approve_request(&c.tenant_id, &c.principal, &id, input)
            .await?,
    )
}

async fn reject_request(
    State(state): State<SigningApiState>,
    auth: Authenticated,
    headers: HeaderMap,
    Path(id): Path<String>,
    raw: Result<Bytes, BytesRejection>,
) -> Outcome {
    let raw = body(raw)?;
    let call = Call {
        route: REJECT_PATH,
        method: "POST",
        request_id: Some(&id),
        write: true,
    };
    let c = admit(&state, &auth, &headers, call, &raw)?;
    let input: RejectRequest = parse(&raw)?;
    ok(
        StatusCode::OK,
        c.service
            .reject_request(&c.tenant_id, &c.principal, &id, input)
            .await?,
    )
}

async fn cancel_request(
    State(state): State<SigningApiState>,
    auth: Authenticated,
    headers: HeaderMap,
    Path(id): Path<String>,
    raw: Result<Bytes, BytesRejection>,
) -> Outcome {
    let raw = body(raw)?;
    let call = Call {
        route: CANCEL_PATH,
        method: "POST",
        request_id: Some(&id),
        write: true,
    };
    let c = admit(&state, &auth, &headers, call, &raw)?;
    ok(
        StatusCode::OK,
        c.service
            .cancel_request(&c.tenant_id, &c.principal, &id)
            .await?,
    )
}

async fn list_keys(
    State(state): State<SigningApiState>,
    auth: Authenticated,
    headers: HeaderMap,
) -> Outcome {
    let call = Call {
        route: KEYS_PATH,
        method: "GET",
        request_id: None,
        write: false,
    };
    let c = admit(&state, &auth, &headers, call, b"")?;
    if !c.service.holds_any(&c.tenant_id, &c.principal) {
        return Err(SigningError::SigningRoleRequired(
            "this client key holds no signing grant".into(),
        ));
    }
    ok(
        StatusCode::OK,
        json!({"keys": c.service.list_keys(&c.tenant_id)}),
    )
}

async fn get_key(
    State(state): State<SigningApiState>,
    auth: Authenticated,
    headers: HeaderMap,
    Path(alias): Path<String>,
) -> Outcome {
    let call = Call {
        route: KEY_PATH,
        method: "GET",
        request_id: None,
        write: false,
    };
    let c = admit(&state, &auth, &headers, call, b"")?;
    if !c.service.holds_any(&c.tenant_id, &c.principal) {
        return Err(SigningError::SigningRoleRequired(
            "this client key holds no signing grant".into(),
        ));
    }
    ok(StatusCode::OK, c.service.get_key(&c.tenant_id, &alias)?)
}

/// One admitted admin call: the service, the token's tenant and its signer.
struct AdminCaller {
    service: Arc<SigningService>,
    tenant_id: String,
    actor: AdminActor,
}

fn admit_admin(
    state: &SigningApiState,
    auth: &Authenticated,
    headers: &HeaderMap,
    method: &Method,
    path: &str,
    body: &[u8],
) -> Result<AdminCaller, SigningError> {
    let service = Arc::clone(state.signing.service()?);
    let admins = service
        .tokens()
        .admins
        .clone()
        .ok_or(SigningError::Unconfigured(
            "signing-admin public keys missing",
        ))?;
    let token = headers
        .get(ADMIN_HEADER)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| SigningError::SigningAdminRequired("signing-admin token missing".into()))?;
    let now = service.clock().now().timestamp();
    let claims = verify_admin_token(token, &admins, method.as_str(), path, body, now)?;
    if claims.tenant_id != auth.0.tenant_id() {
        return Err(SigningError::SigningAdminRequired(
            "token tenant differs from the delegation".into(),
        ));
    }
    Ok(AdminCaller {
        service,
        tenant_id: claims.tenant_id,
        actor: AdminActor {
            sub: claims.sub,
            jti: claims.jti,
        },
    })
}

#[derive(Debug, Deserialize)]
struct KeyBody {
    alias: String,
    purpose: String,
    #[serde(default)]
    seed: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GrantBody {
    client_id: String,
    thumbprint: String,
    role: String,
}

async fn admin_create_key(
    State(state): State<SigningApiState>,
    auth: Authenticated,
    headers: HeaderMap,
    raw: Result<Bytes, BytesRejection>,
) -> Outcome {
    let raw = body(raw)?;
    let a = admit_admin(
        &state,
        &auth,
        &headers,
        &Method::POST,
        ADMIN_KEYS_PATH,
        &raw,
    )?;
    let input: KeyBody = parse(&raw)?;
    let key = a
        .service
        .create_key(&a.tenant_id, &input.alias, &input.purpose, &a.actor)
        .await?;
    ok(StatusCode::CREATED, key)
}

async fn admin_import_key(
    State(state): State<SigningApiState>,
    auth: Authenticated,
    headers: HeaderMap,
    raw: Result<Bytes, BytesRejection>,
) -> Outcome {
    let raw = body(raw)?;
    let a = admit_admin(
        &state,
        &auth,
        &headers,
        &Method::POST,
        ADMIN_IMPORT_PATH,
        &raw,
    )?;
    let input: KeyBody = parse(&raw)?;
    let seed = input
        .seed
        .ok_or_else(|| SigningError::InvalidSeed("seed missing".into()))?;
    let key = a
        .service
        .import_key(&a.tenant_id, &input.alias, &input.purpose, &seed, &a.actor)
        .await?;
    ok(StatusCode::CREATED, key)
}

async fn admin_list_keys(
    State(state): State<SigningApiState>,
    auth: Authenticated,
    headers: HeaderMap,
) -> Outcome {
    let a = admit_admin(&state, &auth, &headers, &Method::GET, ADMIN_KEYS_PATH, b"")?;
    ok(
        StatusCode::OK,
        json!({"keys": a.service.list_keys(&a.tenant_id)}),
    )
}

async fn admin_set_key(
    state: SigningApiState,
    auth: Authenticated,
    headers: HeaderMap,
    alias: String,
    raw: Result<Bytes, BytesRejection>,
    enabled: bool,
) -> Outcome {
    let raw = body(raw)?;
    let action = if enabled { "enable" } else { "disable" };
    let path = format!("/api/v1/signing/admin/keys/{alias}/{action}");
    let a = admit_admin(&state, &auth, &headers, &Method::POST, &path, &raw)?;
    let key = a
        .service
        .set_key_enabled(&a.tenant_id, &alias, enabled, &a.actor)
        .await?;
    ok(StatusCode::OK, key)
}

async fn admin_disable_key(
    State(state): State<SigningApiState>,
    auth: Authenticated,
    headers: HeaderMap,
    Path(alias): Path<String>,
    raw: Result<Bytes, BytesRejection>,
) -> Outcome {
    admin_set_key(state, auth, headers, alias, raw, false).await
}

async fn admin_enable_key(
    State(state): State<SigningApiState>,
    auth: Authenticated,
    headers: HeaderMap,
    Path(alias): Path<String>,
    raw: Result<Bytes, BytesRejection>,
) -> Outcome {
    admin_set_key(state, auth, headers, alias, raw, true).await
}

async fn admin_list_grants(
    State(state): State<SigningApiState>,
    auth: Authenticated,
    headers: HeaderMap,
) -> Outcome {
    let a = admit_admin(
        &state,
        &auth,
        &headers,
        &Method::GET,
        ADMIN_GRANTS_PATH,
        b"",
    )?;
    ok(
        StatusCode::OK,
        json!({"grants": a.service.list_grants(&a.tenant_id)}),
    )
}

async fn admin_add_grant(
    State(state): State<SigningApiState>,
    auth: Authenticated,
    headers: HeaderMap,
    raw: Result<Bytes, BytesRejection>,
) -> Outcome {
    let raw = body(raw)?;
    let a = admit_admin(
        &state,
        &auth,
        &headers,
        &Method::POST,
        ADMIN_GRANTS_PATH,
        &raw,
    )?;
    let input: GrantBody = parse(&raw)?;
    let principal = Principal {
        client_id: input.client_id,
        thumbprint: input.thumbprint,
    };
    let grant = a
        .service
        .add_grant(
            &a.tenant_id,
            &principal,
            SigningRole::parse(&input.role)?,
            &a.actor,
        )
        .await?;
    ok(StatusCode::CREATED, grant)
}

async fn admin_revoke_grant(
    State(state): State<SigningApiState>,
    auth: Authenticated,
    headers: HeaderMap,
    raw: Result<Bytes, BytesRejection>,
) -> Outcome {
    let raw = body(raw)?;
    let a = admit_admin(
        &state,
        &auth,
        &headers,
        &Method::POST,
        ADMIN_REVOKE_PATH,
        &raw,
    )?;
    let input: GrantBody = parse(&raw)?;
    let role = SigningRole::parse(&input.role)?;
    let principal = Principal {
        client_id: input.client_id,
        thumbprint: input.thumbprint,
    };
    a.service
        .revoke_grant(&a.tenant_id, &principal, role, &a.actor)
        .await?;
    ok(
        StatusCode::OK,
        json!({"client_id": principal.client_id, "thumbprint": principal.thumbprint, "role": role, "revoked": true}),
    )
}

/// Every signing route, each with its own body limit. Core's default limit
/// is smaller than the approve limit, so each route sets its own.
pub fn router<S>(state: SigningApiState) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let limit = DefaultBodyLimit::max;
    Router::new()
        .route(
            REQUESTS_PATH,
            post(file_request)
                .layer(limit(LIMIT_REQUEST))
                .get(list_requests),
        )
        .route(REQUEST_PATH, get(get_request))
        .route(
            APPROVE_PATH,
            post(approve_request).layer(limit(LIMIT_APPROVE)),
        )
        .route(
            REJECT_PATH,
            post(reject_request).layer(limit(LIMIT_REQUEST)),
        )
        .route(CANCEL_PATH, post(cancel_request).layer(limit(LIMIT_SMALL)))
        .route(KEYS_PATH, get(list_keys))
        .route(KEY_PATH, get(get_key))
        .route(
            ADMIN_KEYS_PATH,
            post(admin_create_key)
                .layer(limit(LIMIT_ADMIN))
                .get(admin_list_keys),
        )
        .route(
            ADMIN_IMPORT_PATH,
            post(admin_import_key).layer(limit(LIMIT_ADMIN)),
        )
        .route(
            ADMIN_DISABLE_PATH,
            post(admin_disable_key).layer(limit(LIMIT_SMALL)),
        )
        .route(
            ADMIN_ENABLE_PATH,
            post(admin_enable_key).layer(limit(LIMIT_SMALL)),
        )
        .route(
            ADMIN_GRANTS_PATH,
            post(admin_add_grant)
                .layer(limit(LIMIT_ADMIN))
                .get(admin_list_grants),
        )
        .route(
            ADMIN_REVOKE_PATH,
            post(admin_revoke_grant).layer(limit(LIMIT_ADMIN)),
        )
        .with_state(state)
}
