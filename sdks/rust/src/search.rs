//! Hosted event search (ADR-023 section 6): parameters, hits, and the typed
//! errors a search answer maps to. The retry loop lives on the transport.

use std::time::Duration;

use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{error_code, Error};

/// How long a search waits out `503 index_building` by default.
pub const DEFAULT_SEARCH_INDEX_WAIT: Duration = Duration::from_secs(30);

/// The wait when an `index_building` answer carries no `Retry-After`.
pub(crate) const DEFAULT_INDEX_BUILDING_RETRY: Duration = Duration::from_secs(2);

/// Parameters of [`crate::QueryClient::search_hybrid`]. The tenant comes from
/// the credential, never from a parameter; unset fields are not sent.
#[derive(Debug, Clone, Default, Serialize)]
pub struct HybridSearchParams {
    pub query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub semantic_weight: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keyword_weight: Option<f64>,
}

impl HybridSearchParams {
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }

    #[must_use]
    pub fn event_type(mut self, event_type: impl Into<String>) -> Self {
        self.event_type = Some(event_type.into());
        self
    }

    #[must_use]
    pub fn entity_id(mut self, entity_id: impl Into<String>) -> Self {
        self.entity_id = Some(entity_id.into());
        self
    }

    #[must_use]
    pub fn semantic_weight(mut self, weight: f64) -> Self {
        self.semantic_weight = Some(weight);
        self
    }

    #[must_use]
    pub fn keyword_weight(mut self, weight: f64) -> Self {
        self.keyword_weight = Some(weight);
        self
    }
}

/// Parameters of [`crate::QueryClient::search_semantic`].
#[derive(Debug, Clone, Default)]
pub struct SemanticSearchParams {
    pub query: String,
    pub limit: Option<usize>,
    pub event_type: Option<String>,
    pub min_similarity: Option<f64>,
}

impl SemanticSearchParams {
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }

    #[must_use]
    pub fn event_type(mut self, event_type: impl Into<String>) -> Self {
        self.event_type = Some(event_type.into());
        self
    }

    #[must_use]
    pub fn min_similarity(mut self, min_similarity: f64) -> Self {
        self.min_similarity = Some(min_similarity);
        self
    }

    pub(crate) fn to_query_pairs(&self) -> Vec<(&'static str, String)> {
        let mut pairs = vec![("query", self.query.clone())];
        if let Some(limit) = self.limit {
            pairs.push(("limit", limit.to_string()));
        }
        if let Some(event_type) = &self.event_type {
            pairs.push(("event_type", event_type.clone()));
        }
        if let Some(min) = self.min_similarity {
            pairs.push(("min_similarity", min.to_string()));
        }
        pairs
    }
}

/// One search hit. Semantic hits carry no `semantic_score` or `keyword_score`.
#[derive(Debug, Clone, Deserialize)]
pub struct SearchHit {
    pub event_id: String,
    pub score: f64,
    #[serde(default)]
    pub semantic_score: Option<f64>,
    #[serde(default)]
    pub keyword_score: Option<f64>,
    pub event_type: String,
    pub entity_id: String,
    pub timestamp: String,
    /// The event's own payload, so a result renders without a second read.
    #[serde(default)]
    pub payload: Value,
}

/// One search answer.
#[derive(Debug, Clone)]
pub struct SearchResult {
    pub hits: Vec<SearchHit>,
    /// `X-Allsource-Search-Partial: true`: the tenant reached its index cap
    /// and the hits cover what is indexed.
    pub partial: bool,
    /// `X-Allsource-Search-Mode`, `Some("keyword")` when Core has no embedder.
    pub mode: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct SearchBody {
    #[serde(default)]
    pub(crate) results: Vec<SearchHit>,
}

impl SearchResult {
    pub(crate) fn from_parts(body: SearchBody, headers: &HeaderMap) -> Self {
        let header = |name: &str| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        Self {
            hits: body.results,
            partial: header("x-allsource-search-partial")
                .is_some_and(|v| v.eq_ignore_ascii_case("true")),
            mode: header("x-allsource-search-mode"),
        }
    }
}

/// The typed error for a search refusal, mapped from the body's `error` code;
/// `None` when the body carries no search code.
pub(crate) fn search_error(
    status: u16,
    retry_after: Option<Duration>,
    body: Option<&Value>,
) -> Option<Error> {
    let body = body?;
    let code = error_code(body)?;
    let message = body
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or(code)
        .to_string();
    match code {
        "index_building" => Some(Error::SearchIndexBuilding {
            message,
            retry_after: retry_after.unwrap_or(DEFAULT_INDEX_BUILDING_RETRY),
        }),
        "search_capacity" => Some(Error::SearchCapacity { message }),
        "search_unavailable" => Some(Error::SearchUnavailable { message }),
        "invalid_input" | "tenant_mismatch" => Some(Error::Api {
            status,
            message,
            body: Some(body.clone()),
        }),
        _ => None,
    }
}
