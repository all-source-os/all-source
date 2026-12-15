//! Event search routes: `GET /api/v1/search/semantic` and
//! `POST /api/v1/search/hybrid`.
//!
//! Mounted inside the authenticated v1 router. The tenant is always the
//! credential's; a `tenant_id` in the query or body is accepted only when it
//! names that same tenant.

#[cfg(feature = "search-remote-embed")]
use crate::infrastructure::search::remote_embedder;
use crate::infrastructure::{
    search::{
        EventSearch, EventSearchError, EventSearchHit, HybridSearchParams, SemanticSearchParams,
    },
    security::{auth::Permission, middleware::Authenticated},
};
use axum::{
    Json, Router,
    extract::{
        Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{HeaderValue, StatusCode, header::RETRY_AFTER},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::sync::Notify;

pub const SEMANTIC_PATH: &str = "/api/v1/search/semantic";
pub const HYBRID_PATH: &str = "/api/v1/search/hybrid";
pub const MODE_HEADER: &str = "x-allsource-search-mode";
const INDEX_BUILDING_RETRY_AFTER: &str = "2";

const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone)]
pub struct SearchApiState {
    search: Option<Arc<EventSearch>>,
    demand: Arc<Notify>,
}

impl SearchApiState {
    /// State for an [`EventSearch`] whose embedder and indexing the caller drives.
    pub fn new(search: Option<Arc<EventSearch>>) -> Self {
        Self {
            search,
            demand: Arc::new(Notify::new()),
        }
    }
}

pub fn router<S>(state: SearchApiState) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route(SEMANTIC_PATH, get(semantic))
        .route(HYBRID_PATH, post(hybrid))
        .with_state(state)
}

/// Builds event search over the live store. On the first search request a
/// background task starts keeping the index caught up with ingest. With
/// `prime-vectors` it first loads the embedding model; without it, or when the
/// model fails to load, hybrid search answers keyword-only and semantic search
/// answers 503. With `search-remote-embed` and `ALLSOURCE_EMBED_ENDPOINT` set,
/// the remote embedder is installed from boot instead, once its probe passes.
pub fn start(store: Arc<crate::store::EventStore>) -> SearchApiState {
    let search = match EventSearch::new(store) {
        Ok(search) => search,
        Err(e) => {
            tracing::warn!("event search disabled: {e}");
            return SearchApiState::new(None);
        }
    };
    let state = SearchApiState::new(Some(Arc::clone(&search)));

    // A configured endpoint wins over the in-process model, even when the
    // binary also has `prime-vectors`.
    #[cfg(feature = "search-remote-embed")]
    let remote_configured = match remote_embedder::RemoteEmbedConfig::from_env() {
        Some(Ok(config)) => {
            // A refused host never installs; search then stays keyword-only.
            if config.host_is_private() {
                search.expect_embedder();
            }
            let installing = Arc::clone(&search);
            tokio::spawn(remote_embedder::install(
                config,
                remote_embedder::INSTALL_RETRY,
                move |embedder| installing.set_embedder(embedder),
            ));
            true
        }
        Some(Err(e)) => {
            tracing::error!("event search remote embedder disabled: {e}");
            true
        }
        None => false,
    };
    #[cfg(not(feature = "search-remote-embed"))]
    let remote_configured = false;

    let demand = Arc::clone(&state.demand);
    tokio::spawn(async move {
        demand.notified().await;
        #[cfg(feature = "prime-vectors")]
        if !remote_configured {
            load_in_process_embedder(&search).await;
        }
        #[cfg(not(feature = "prime-vectors"))]
        let _ = remote_configured;
        loop {
            if let Err(e) = search.catch_up().await {
                tracing::warn!("event search indexing failed: {e}");
            }
            tokio::time::sleep(MAINTENANCE_INTERVAL).await;
        }
    });

    state
}

#[cfg(feature = "prime-vectors")]
async fn load_in_process_embedder(search: &EventSearch) {
    match tokio::task::spawn_blocking(crate::prime::vectors::TextEmbedder::new).await {
        Ok(Ok(embedder)) => search.set_embedder(Arc::new(embedder)),
        Ok(Err(e)) => {
            tracing::warn!("event search is keyword-only: embedding model failed to load: {e}");
        }
        Err(e) => {
            tracing::warn!("event search is keyword-only: embedding model load panicked: {e}");
        }
    }
}

#[derive(Debug, Deserialize)]
struct SemanticQuery {
    query: String,
    limit: Option<usize>,
    event_type: Option<String>,
    min_similarity: Option<f32>,
    tenant_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct HybridBody {
    query: String,
    limit: Option<usize>,
    event_type: Option<String>,
    entity_id: Option<String>,
    semantic_weight: Option<f32>,
    keyword_weight: Option<f32>,
    tenant_id: Option<String>,
}

async fn semantic(
    State(state): State<SearchApiState>,
    auth: Authenticated,
    query: Result<Query<SemanticQuery>, QueryRejection>,
) -> Response {
    let Query(query) = match query {
        Ok(q) => q,
        Err(rejection) => {
            return error(&EventSearchError::InvalidInput(rejection.body_text()));
        }
    };
    let (search, tenant) = match admit(&state, &auth, query.tenant_id.as_deref()) {
        Ok(admitted) => admitted,
        Err(refused) => return refused,
    };
    let params = SemanticSearchParams {
        query: query.query,
        limit: query.limit,
        event_type: query.event_type,
        min_similarity: query.min_similarity,
    };
    let result = off_worker(move || search.semantic(&tenant, &params)).await;
    respond(result.map(|hits| (hits, false)), |h| {
        json!({
            "event_id": h.event_id,
            "score": h.score,
            "event_type": h.event_type,
            "entity_id": h.entity_id,
            "timestamp": h.timestamp,
        })
    })
}

async fn hybrid(
    State(state): State<SearchApiState>,
    auth: Authenticated,
    body: Result<Json<HybridBody>, JsonRejection>,
) -> Response {
    let Json(body) = match body {
        Ok(b) => b,
        Err(rejection) => {
            return error(&EventSearchError::InvalidInput(rejection.body_text()));
        }
    };
    let (search, tenant) = match admit(&state, &auth, body.tenant_id.as_deref()) {
        Ok(admitted) => admitted,
        Err(refused) => return refused,
    };
    let params = HybridSearchParams {
        query: body.query,
        limit: body.limit,
        event_type: body.event_type,
        entity_id: body.entity_id,
        semantic_weight: body.semantic_weight,
        keyword_weight: body.keyword_weight,
    };
    let result = off_worker(move || search.hybrid(&tenant, params)).await;
    respond(result.map(|r| (r.hits, r.keyword_only)), |h| {
        json!({
            "event_id": h.event_id,
            "score": h.score,
            "semantic_score": h.semantic_score,
            "keyword_score": h.keyword_score,
            "event_type": h.event_type,
            "entity_id": h.entity_id,
            "timestamp": h.timestamp,
        })
    })
}

/// Searches embed the query, which can wait on the network for seconds:
/// never on an async worker.
async fn off_worker<T: Send + 'static>(
    search: impl FnOnce() -> Result<T, EventSearchError> + Send + 'static,
) -> Result<T, EventSearchError> {
    tokio::task::spawn_blocking(search)
        .await
        .unwrap_or_else(|e| {
            Err(EventSearchError::Internal(format!(
                "search task failed: {e}"
            )))
        })
}

#[allow(clippy::result_large_err)]
fn admit(
    state: &SearchApiState,
    auth: &Authenticated,
    claimed_tenant: Option<&str>,
) -> Result<(Arc<EventSearch>, String), Response> {
    let ctx = &auth.0;
    if ctx.require_permission(Permission::Read).is_err() {
        return Err(coded(
            StatusCode::FORBIDDEN,
            "forbidden",
            "the credential lacks read permission",
        ));
    }
    let tenant = ctx.tenant_id();
    if tenant.trim().is_empty() {
        return Err(coded(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "the credential carries no tenant",
        ));
    }
    if claimed_tenant.is_some_and(|claimed| claimed != tenant) {
        return Err(error(&EventSearchError::TenantMismatch(
            "tenant_id does not match the authenticated tenant".to_string(),
        )));
    }
    state.demand.notify_one();
    let Some(search) = state.search.clone() else {
        return Err(error(&EventSearchError::Unavailable(
            "event search failed to start in this Core".to_string(),
        )));
    };
    Ok((search, tenant.to_string()))
}

/// `keyword_only` adds `X-Allsource-Search-Mode: keyword`.
fn respond(
    result: Result<(Vec<EventSearchHit>, bool), EventSearchError>,
    render: impl Fn(&EventSearchHit) -> Value,
) -> Response {
    match result {
        Ok((hits, keyword_only)) => {
            let results: Vec<Value> = hits.iter().map(render).collect();
            let count = results.len();
            let mut response = Json(json!({ "results": results, "count": count })).into_response();
            if keyword_only {
                response
                    .headers_mut()
                    .insert(MODE_HEADER, HeaderValue::from_static("keyword"));
            }
            response
        }
        Err(e) => error(&e),
    }
}

/// `{"error": <code>, "message": <text>}`. Never a `scope` field: the Rust and
/// Python SDKs read that as a rate-limit refusal.
fn error(err: &EventSearchError) -> Response {
    let status = match err {
        EventSearchError::IndexBuilding(_)
        | EventSearchError::Capacity(_)
        | EventSearchError::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
        EventSearchError::InvalidInput(_) | EventSearchError::TenantMismatch(_) => {
            StatusCode::BAD_REQUEST
        }
        EventSearchError::Internal(m) => {
            tracing::error!("event search failed: {m}");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    };
    let mut response = coded(status, err.code(), &err.to_string());
    if matches!(err, EventSearchError::IndexBuilding(_)) {
        response.headers_mut().insert(
            RETRY_AFTER,
            HeaderValue::from_static(INDEX_BUILDING_RETRY_AFTER),
        );
    }
    response
}

fn coded(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({ "error": code, "message": message }))).into_response()
}

#[cfg(test)]
#[path = "search_api_tests.rs"]
mod search_api_tests;
