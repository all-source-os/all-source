//! Remote embedder for event search: an OpenAI-compatible embeddings endpoint
//! (ADR-023, the `allsource-embed` TEI app) in place of the in-process model,
//! so a musl build can embed without linking onnxruntime.
//!
//! The checks, the failure classification and the strike ledger compile in
//! every build because event search uses them whatever the embedder; the HTTP
//! client needs `search-remote-embed` and `server` (which brings `reqwest`).

use crate::error::AllSourceError;
use std::{
    collections::HashMap,
    net::IpAddr,
    time::{Duration, Instant},
};
use uuid::Uuid;

/// all-MiniLM-L6-v2, the model the in-process path also uses.
pub const EMBEDDING_DIMENSIONS: usize = 384;
pub const MAX_BATCH: usize = 32;
pub const MAX_INPUT_CHARS: usize = 8192;
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
pub const MAX_IN_FLIGHT: usize = 4;
/// How long indexing waits after a transport error, timeout or 5xx.
pub const OUTAGE_PAUSE: Duration = Duration::from_secs(30);
pub const MAX_STRIKES: u8 = 3;
pub const INSTALL_RETRY: Duration = Duration::from_secs(60);

pub const ENDPOINT_ENV: &str = "ALLSOURCE_EMBED_ENDPOINT";
pub const MODEL_ENV: &str = "ALLSOURCE_EMBED_MODEL";
pub const ALLOWED_HOSTS_ENV: &str = "ALLSOURCE_EMBED_ALLOWED_HOSTS";
pub const DEFAULT_MODEL: &str = "sentence-transformers/all-MiniLM-L6-v2";

const PROBE_TEXT: &str = "allsource event search probe";

/// Exactly [`EMBEDDING_DIMENSIONS`] finite values: anything else is never
/// stored or compared.
pub fn valid_embedding(values: &[f32]) -> bool {
    values.len() == EMBEDDING_DIMENSIONS && values.iter().all(|v| v.is_finite())
}

/// Cuts on a char boundary so a multi-byte payload never panics.
pub fn cut_input(text: &str) -> &str {
    match text.char_indices().nth(MAX_INPUT_CHARS) {
        Some((at, _)) => &text[..at],
        None => text,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEmbedConfig {
    pub endpoint: url::Url,
    pub model: String,
    pub allowed_hosts: Vec<String>,
}

impl RemoteEmbedConfig {
    /// `None` when `ALLSOURCE_EMBED_ENDPOINT` is unset: search behaves as
    /// before. A set but unparsable endpoint is an error, never a silent
    /// fallback to the in-process model.
    pub fn from_env() -> Option<std::result::Result<Self, String>> {
        let endpoint = non_empty(ENDPOINT_ENV)?;
        Some(Self::new(
            &endpoint,
            non_empty(MODEL_ENV).as_deref(),
            non_empty(ALLOWED_HOSTS_ENV).as_deref(),
        ))
    }

    pub fn new(
        endpoint: &str,
        model: Option<&str>,
        allowed_hosts: Option<&str>,
    ) -> std::result::Result<Self, String> {
        let endpoint = url::Url::parse(endpoint)
            .map_err(|e| format!("{ENDPOINT_ENV} is not a URL ({endpoint}): {e}"))?;
        if !matches!(endpoint.scheme(), "http" | "https") {
            return Err(format!("{ENDPOINT_ENV} must be http or https: {endpoint}"));
        }
        Ok(Self {
            endpoint,
            model: model.unwrap_or(DEFAULT_MODEL).to_string(),
            allowed_hosts: allowed_hosts
                .unwrap_or_default()
                .split(',')
                .map(|h| h.trim().to_ascii_lowercase())
                .filter(|h| !h.is_empty())
                .collect(),
        })
    }

    /// VERIFY(embed_endpoint_private): tenant text may only go to a host on
    /// Fly's private network, this machine, or one the operator listed.
    pub fn host_is_private(&self) -> bool {
        let Some(host) = self.endpoint.host() else {
            return false;
        };
        let name = match host {
            url::Host::Domain(d) => d.trim_end_matches('.').to_ascii_lowercase(),
            url::Host::Ipv4(ip) => return ip.is_loopback() || self.listed(&ip.to_string()),
            url::Host::Ipv6(ip) => {
                return IpAddr::V6(ip).is_loopback() || self.listed(&ip.to_string());
            }
        };
        name.ends_with(".internal") || name == "localhost" || self.listed(&name)
    }

    fn listed(&self, host: &str) -> bool {
        self.allowed_hosts.iter().any(|h| h == host)
    }
}

fn non_empty(var: &str) -> Option<String> {
    std::env::var(var)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// How a failed embedding is charged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbedFailure {
    /// The service is unreachable, slow or failing: pause indexing, charge no
    /// event. An outage delays indexing; it never drops events.
    Outage,
    /// The service refused this input, or answered with a wrong shape: one
    /// strike against the event.
    Rejected,
}

impl EmbedFailure {
    /// The remote embedder reports a refused input as `InvalidInput`; every
    /// other error is treated as an outage.
    pub fn classify(err: &AllSourceError) -> Self {
        match err {
            AllSourceError::InvalidInput(_) => Self::Rejected,
            _ => Self::Outage,
        }
    }
}

/// What indexing does with an event after a failed embedding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrikeOutcome {
    /// Leave it unindexed; the next catch-up retries it.
    Retry,
    /// Third strike: record it as skipped and never retry it.
    Skipped,
}

/// Per-event strikes, per-tenant skip counts and the outage pause.
#[derive(Debug)]
pub struct StrikeLedger {
    /// Refusals per event, with the event's tenant so unenroll can drop them.
    strikes: HashMap<Uuid, (String, u8)>,
    skipped: HashMap<String, u64>,
    paused_until: Option<Instant>,
    pause: Duration,
}

impl Default for StrikeLedger {
    fn default() -> Self {
        Self::with_pause(OUTAGE_PAUSE)
    }
}

impl StrikeLedger {
    pub fn with_pause(pause: Duration) -> Self {
        Self {
            strikes: HashMap::new(),
            skipped: HashMap::new(),
            paused_until: None,
            pause,
        }
    }

    pub fn record_failure(
        &mut self,
        event_id: Uuid,
        tenant_id: &str,
        failure: EmbedFailure,
        now: Instant,
    ) -> StrikeOutcome {
        match failure {
            EmbedFailure::Outage => {
                self.paused_until = Some(now + self.pause);
                StrikeOutcome::Retry
            }
            EmbedFailure::Rejected => {
                let (_, strikes) = self
                    .strikes
                    .entry(event_id)
                    .or_insert_with(|| (tenant_id.to_string(), 0));
                *strikes += 1;
                if *strikes < MAX_STRIKES {
                    return StrikeOutcome::Retry;
                }
                self.strikes.remove(&event_id);
                *self.skipped.entry(tenant_id.to_string()).or_default() += 1;
                StrikeOutcome::Skipped
            }
        }
    }

    pub fn record_success(&mut self, event_id: Uuid) {
        self.strikes.remove(&event_id);
    }

    pub fn is_paused(&self, now: Instant) -> bool {
        self.paused_until.is_some_and(|until| now < until)
    }

    pub fn strikes(&self, event_id: Uuid) -> u8 {
        self.strikes.get(&event_id).map_or(0, |(_, n)| *n)
    }

    pub fn skipped(&self, tenant_id: &str) -> u64 {
        self.skipped.get(tenant_id).copied().unwrap_or(0)
    }

    pub fn forget_tenant(&mut self, tenant_id: &str) {
        self.skipped.remove(tenant_id);
        self.strikes.retain(|_, (tenant, _)| tenant != tenant_id);
    }

    pub fn set_pause(&mut self, pause: Duration) {
        self.pause = pause;
    }
}

#[cfg(all(feature = "search-remote-embed", feature = "server"))]
pub use client::{RemoteEmbedder, install};

#[cfg(all(feature = "search-remote-embed", feature = "server"))]
mod client {
    use super::*;
    use crate::{error::Result, infrastructure::search::QueryEmbedder};
    use serde::Deserialize;
    use std::sync::Arc;
    use tokio::{runtime::Handle, sync::Semaphore};

    #[derive(Deserialize)]
    struct EmbeddingsResponse {
        data: Vec<EmbeddingRow>,
    }

    #[derive(Deserialize)]
    struct EmbeddingRow {
        embedding: Vec<f32>,
        index: usize,
    }

    pub struct RemoteEmbedder {
        client: reqwest::Client,
        config: RemoteEmbedConfig,
        in_flight: Semaphore,
        runtime: Handle,
    }

    impl RemoteEmbedder {
        /// Must be called on a Tokio runtime: the sync [`QueryEmbedder`]
        /// methods run the async client on it from a blocking thread.
        pub fn new(config: RemoteEmbedConfig) -> std::result::Result<Self, String> {
            let runtime = Handle::try_current()
                .map_err(|_| "the remote embedder needs a Tokio runtime".to_string())?;
            // No redirects and no proxies: a request can only reach the
            // configured, host-checked URL.
            let client = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .timeout(REQUEST_TIMEOUT)
                .build()
                .map_err(|e| format!("failed to build the embeddings HTTP client: {e}"))?;
            Ok(Self {
                client,
                config,
                in_flight: Semaphore::new(MAX_IN_FLIGHT),
                runtime,
            })
        }

        pub fn config(&self) -> &RemoteEmbedConfig {
            &self.config
        }

        /// One request of at most [`MAX_BATCH`] inputs.
        async fn request(&self, inputs: &[&str]) -> Result<Vec<Vec<f32>>> {
            let _permit = self
                .in_flight
                .acquire()
                .await
                .map_err(|e| AllSourceError::InternalError(e.to_string()))?;
            let endpoint = &self.config.endpoint;
            let inputs: Vec<&str> = inputs.iter().map(|t| cut_input(t)).collect();
            let response = self
                .client
                .post(endpoint.clone())
                .json(&serde_json::json!({ "model": self.config.model, "input": inputs }))
                .send()
                .await
                .map_err(|e| outage(format!("embedding request to {endpoint} failed: {e}")))?;

            let status = response.status();
            if status.is_client_error() {
                return Err(AllSourceError::InvalidInput(format!(
                    "embedding endpoint {endpoint} refused the input: HTTP {status}"
                )));
            }
            if !status.is_success() {
                // 5xx, and 3xx because redirects are never followed.
                return Err(outage(format!(
                    "embedding endpoint {endpoint} answered HTTP {status}"
                )));
            }
            let body: EmbeddingsResponse = response.json().await.map_err(|e| {
                AllSourceError::InvalidInput(format!(
                    "embedding endpoint {endpoint} answered an unexpected body: {e}"
                ))
            })?;

            let mut out = vec![None; inputs.len()];
            for row in body.data {
                if !valid_embedding(&row.embedding) {
                    return Err(AllSourceError::InvalidInput(format!(
                        "embedding endpoint {endpoint} answered {} values, expected {EMBEDDING_DIMENSIONS} finite values",
                        row.embedding.len()
                    )));
                }
                if let Some(slot) = out.get_mut(row.index) {
                    *slot = Some(row.embedding);
                }
            }
            out.into_iter().collect::<Option<Vec<_>>>().ok_or_else(|| {
                AllSourceError::InvalidInput(format!(
                    "embedding endpoint {endpoint} answered fewer embeddings than inputs"
                ))
            })
        }

        async fn embed_all(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
            let mut out = Vec::with_capacity(texts.len());
            for chunk in texts.chunks(MAX_BATCH) {
                out.extend(self.request(chunk).await?);
            }
            Ok(out)
        }

        /// Async form for callers already on the runtime (the install probe).
        pub async fn embed_many_async(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
            self.embed_all(texts).await
        }
    }

    fn outage(message: String) -> AllSourceError {
        AllSourceError::InternalError(message)
    }

    /// Called from `spawn_blocking`, never from an async worker:
    /// `Handle::block_on` panics there. reqwest is built without its blocking
    /// client, so the async client is driven on the captured runtime.
    impl QueryEmbedder for RemoteEmbedder {
        fn embed(&self, text: &str) -> Result<Vec<f32>> {
            self.embed_many(&[text])?
                .pop()
                .ok_or_else(|| AllSourceError::InternalError("no embedding returned".into()))
        }

        fn embed_many(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
            self.runtime.block_on(self.embed_all(texts))
        }
    }

    /// Installs the remote embedder once the endpoint passes the host check
    /// and a probe returns [`EMBEDDING_DIMENSIONS`] finite values, retrying
    /// the probe every `retry` so a Core that boots before the embedding
    /// service picks it up. A host that fails the check is refused for good.
    /// Returns whether the embedder was installed.
    pub async fn install(
        config: RemoteEmbedConfig,
        retry: Duration,
        set: impl FnOnce(Arc<dyn QueryEmbedder>),
    ) -> bool {
        if !config.host_is_private() {
            tracing::error!(
                endpoint = %config.endpoint,
                "event search refuses the embedding endpoint: its host is not .internal, \
                 loopback, or listed in {ALLOWED_HOSTS_ENV}"
            );
            return false;
        }
        let embedder = match RemoteEmbedder::new(config) {
            Ok(embedder) => Arc::new(embedder),
            Err(e) => {
                tracing::error!("event search remote embedder disabled: {e}");
                return false;
            }
        };
        loop {
            match embedder.embed_many_async(&[PROBE_TEXT]).await {
                Ok(probe) if probe.len() == 1 => {
                    tracing::info!(
                        endpoint = %embedder.config().endpoint,
                        model = %embedder.config().model,
                        dims = probe[0].len(),
                        "event search remote embedder installed"
                    );
                    set(embedder);
                    return true;
                }
                Ok(probe) => tracing::warn!(
                    "event search embedder probe answered {} embeddings; retrying in {retry:?}",
                    probe.len()
                ),
                Err(e) => {
                    tracing::warn!(
                        "event search embedder probe failed: {e}; retrying in {retry:?}"
                    );
                }
            }
            tokio::time::sleep(retry).await;
        }
    }
}

#[cfg(all(test, feature = "search-remote-embed", feature = "server"))]
#[path = "remote_embedder_tests.rs"]
mod remote_embedder_tests;
