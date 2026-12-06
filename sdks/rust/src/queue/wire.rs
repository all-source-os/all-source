//! The requests a queue sends and how their answers are classified.
//!
//! Every request goes out once through `HttpTransport::send_raw`: the
//! client's retries, restart ride-through, cached rate-limit refusal and
//! circuit breaker never see queue traffic. The only
//! resends are the ones the design names (`docs/plans/2026-12-05-sdk-work-queues-design.md`,
//! "Answers to an append").

use std::time::{Duration, SystemTime};

use reqwest::{header::HeaderMap, Method};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{codec, QueueCore};
use crate::{
    client::{error_for_status, RawRequest, RawResponse},
    error::{error_code, Error},
    response_meta::parse_retry_after,
    types::{Event, CALLER_HEADER},
};

pub(crate) const PAYLOAD_LIMIT: usize = 4096;
pub(crate) const REASON_LIMIT: usize = 1024;
const MAX_APPEND_SENDS: u32 = 3;
const RETRY_AFTER_CAP: Duration = Duration::from_secs(60);
const CONSISTENCY_HEADER: &str = "x-consistency";
/// Refusals Core answers before appending anything.
const NOTHING_APPENDED: [&str; 4] = [
    "archive_index_incomplete",
    "archive_hydration_refused",
    "archive_budget_exceeded",
    "not_ready",
];

/// One queue event payload. Field order is the wire order, which
/// `queue_payload_boundary` pins byte for byte.
#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct Payload {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) item: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) lane: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) rank: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) seq: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) seq_at_report: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) expires_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) worker: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) lease_until: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) attempt: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) not_before: Option<String>,
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    pub(crate) reference: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) data: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<String>,
}

impl Payload {
    /// `lane`, `rank` and `seq`, which every item event carries.
    pub(crate) fn item_event(lane: &str, rank: &str, seq: u64) -> Self {
        Self {
            lane: Some(lane.to_string()),
            rank: Some(rank.to_string()),
            seq: Some(seq),
            ..Self::default()
        }
    }
}

/// An append, already measured and encoded: `body` is exactly what is sent.
#[derive(Debug, Clone)]
pub(crate) struct Append {
    pub(crate) event_type: String,
    pub(crate) entity_id: String,
    pub(crate) payload: Payload,
    pub(crate) body: Vec<u8>,
}

impl Append {
    /// Measures the payload as compact UTF-8 JSON with nothing escaped beyond
    /// what JSON requires, refuses it over [`PAYLOAD_LIMIT`], and builds the
    /// envelope around those same bytes.
    pub(crate) fn new(
        event_type: String,
        entity_id: String,
        expected_version: Option<u64>,
        payload: Payload,
    ) -> Result<Self, Error> {
        let payload_bytes = serde_json::to_vec(&payload)?;
        if payload_bytes.len() > PAYLOAD_LIMIT {
            return Err(Error::PayloadTooLarge {
                bytes: payload_bytes.len(),
                limit: PAYLOAD_LIMIT,
            });
        }
        let mut body = Vec::with_capacity(payload_bytes.len() + 160);
        body.extend_from_slice(b"{\"event_type\":");
        body.extend_from_slice(&serde_json::to_vec(&event_type)?);
        body.extend_from_slice(b",\"entity_id\":");
        body.extend_from_slice(&serde_json::to_vec(&entity_id)?);
        if let Some(version) = expected_version {
            body.extend_from_slice(b",\"expected_version\":");
            body.extend_from_slice(version.to_string().as_bytes());
        }
        body.extend_from_slice(b",\"payload\":");
        body.extend_from_slice(&payload_bytes);
        body.push(b'}');
        Ok(Self {
            event_type,
            entity_id,
            payload,
            body,
        })
    }
}

/// What an append's answer says about the item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AppendAnswer {
    Done {
        version: Option<u64>,
    },
    Conflict,
    /// The append may or may not have landed.
    Ambiguous,
}

/// A read's answer, classified for the `work()` loop.
#[derive(Debug)]
pub(crate) enum ReadClass {
    Ok(RawResponse),
    Quota(u16),
    /// Worth repeating after `Retry-After` (when the server sent one) or a
    /// backoff.
    Retry {
        after: Option<Duration>,
        error: Error,
    },
    Fatal(Error),
}

impl ReadClass {
    /// Outside `work()`, a read is never repeated.
    pub(crate) fn into_result(self) -> Result<RawResponse, Error> {
        match self {
            ReadClass::Ok(resp) => Ok(resp),
            ReadClass::Quota(status) => Err(Error::QuotaExceeded { status }),
            ReadClass::Retry { error, .. } | ReadClass::Fatal(error) => Err(error),
        }
    }
}

pub(crate) fn json_body(resp: &RawResponse) -> Option<Value> {
    serde_json::from_slice(&resp.body).ok()
}

fn is_quota(status: u16, body: Option<&Value>) -> bool {
    status == 402 || (status == 429 && body.and_then(error_code) == Some("quota_exceeded"))
}

pub(crate) fn error_from(resp: &RawResponse) -> Error {
    error_for_status(
        resp.status,
        parse_retry_after(&resp.headers),
        json_body(resp),
    )
}

/// `Retry-After` for queue use: whole seconds or an HTTP date taken against
/// the clock seam, capped at 60 s; anything else is ignored.
pub(crate) fn retry_after(headers: &HeaderMap, now: SystemTime) -> Option<Duration> {
    let raw = headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim();
    let wait = if !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) {
        Duration::from_secs(raw.parse().ok()?)
    } else {
        codec::parse_http_date(raw)?
            .duration_since(now)
            .unwrap_or(Duration::ZERO)
    };
    Some(wait.min(RETRY_AFTER_CAP))
}

pub(crate) fn classify_read(result: Result<RawResponse, Error>, now: SystemTime) -> ReadClass {
    let resp = match result {
        Ok(resp) => resp,
        Err(error @ Error::Http(_)) => return ReadClass::Retry { after: None, error },
        Err(error) => return ReadClass::Fatal(error),
    };
    let body = json_body(&resp);
    match resp.status {
        200..=299 | 304 => ReadClass::Ok(resp),
        status if is_quota(status, body.as_ref()) => ReadClass::Quota(status),
        429 | 503 => ReadClass::Retry {
            after: retry_after(&resp.headers, now),
            error: error_from(&resp),
        },
        400..=499 => ReadClass::Fatal(error_from(&resp)),
        _ => ReadClass::Retry {
            after: None,
            error: error_from(&resp),
        },
    }
}

/// The 2xx body of a read, or [`Error::Json`] when it does not parse.
pub(crate) fn parse_ok<T: for<'de> Deserialize<'de>>(resp: &RawResponse) -> Result<T, Error> {
    serde_json::from_slice(&resp.body).map_err(Error::from)
}

#[derive(Deserialize)]
struct EventsBody {
    #[serde(default)]
    events: Vec<Event>,
}

impl QueueCore {
    pub(crate) fn now(&self) -> SystemTime {
        (self.opts.clock)()
    }

    pub(crate) async fn sleep(&self, wait: Duration) {
        (self.opts.sleep)(wait).await;
    }

    /// Full jitter: `floor(random() * min(20000, 250 * 2^n))` ms for the
    /// n-th consecutive failure.
    pub(crate) fn backoff(&self, n: u32) -> Duration {
        let ceiling = 250u64.saturating_mul(1u64 << n.min(16)).min(20_000);
        let r = (self.opts.random)().clamp(0.0, 1.0);
        Duration::from_millis((r * ceiling as f64).floor() as u64)
    }

    fn headers(&self, strong: bool) -> Vec<(&'static str, String)> {
        let mut headers = vec![(CALLER_HEADER, self.caller.clone())];
        if strong {
            headers.push((CONSISTENCY_HEADER, "strong".to_string()));
        }
        headers
    }

    pub(crate) async fn send(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        extra_headers: &[(&'static str, String)],
        body: Option<Vec<u8>>,
        timeout: Option<Duration>,
    ) -> Result<RawResponse, Error> {
        let mut headers = self.headers(false);
        headers.extend(extra_headers.iter().cloned());
        self.transport
            .send_raw(&RawRequest {
                method,
                path,
                query,
                headers: &headers,
                body,
                timeout,
            })
            .await
    }

    /// Appends under the answer classes, in their fixed order. Named refusals
    /// resend the identical body, at most three sends in all.
    pub(crate) async fn send_append(&self, append: &Append) -> Result<AppendAnswer, Error> {
        let mut sends = 0;
        loop {
            sends += 1;
            let resp = match self
                .send(
                    Method::POST,
                    "/api/v1/events",
                    &[],
                    &[],
                    Some(append.body.clone()),
                    None,
                )
                .await
            {
                Ok(resp) => resp,
                Err(Error::Http(e)) => {
                    tracing::warn!(entity_id = %append.entity_id, error = %e, "queue append got no answer");
                    return Ok(AppendAnswer::Ambiguous);
                }
                Err(e) => return Err(e),
            };
            let body = json_body(&resp);
            let code = body.as_ref().and_then(error_code);
            match resp.status {
                200..=299 => {
                    return Ok(AppendAnswer::Done {
                        version: body
                            .as_ref()
                            .and_then(|b| b.get("version"))
                            .and_then(Value::as_u64),
                    })
                }
                409 if code == Some("version_conflict") => return Ok(AppendAnswer::Conflict),
                status if is_quota(status, body.as_ref()) => {
                    return Err(Error::QuotaExceeded { status })
                }
                status
                    if status == 429
                        || (status == 503
                            && code.is_some_and(|c| NOTHING_APPENDED.contains(&c))) =>
                {
                    if sends >= MAX_APPEND_SENDS {
                        return Err(error_from(&resp));
                    }
                    let wait = retry_after(&resp.headers, self.now())
                        .unwrap_or_else(|| self.backoff(sends - 1));
                    tracing::debug!(
                        status,
                        code = code.unwrap_or(""),
                        wait_ms = wait.as_millis(),
                        "queue append refused; resending"
                    );
                    self.sleep(wait).await;
                }
                422 if code == Some("schema_violation") => {
                    let detail = body
                        .as_ref()
                        .and_then(|b| {
                            b.get("error")
                                .and_then(|e| e.get("message").or_else(|| e.get("detail")))
                                .or_else(|| b.get("detail"))
                                .or_else(|| b.get("message"))
                        })
                        .and_then(Value::as_str)
                        .unwrap_or("schema_violation")
                        .to_string();
                    return Err(Error::EventRejected { detail });
                }
                400..=499 => return Err(error_from(&resp)),
                status => {
                    tracing::warn!(entity_id = %append.entity_id, status, "queue append outcome is ambiguous");
                    return Ok(AppendAnswer::Ambiguous);
                }
            }
        }
    }

    /// `GET /api/v1/events/query` for one item entity, newest first when
    /// `newest_first`, with `X-Consistency: strong` when `strong`.
    pub(crate) async fn read_events(
        &self,
        entity_id: &str,
        event_type: Option<&str>,
        limit: u32,
        newest_first: bool,
        strong: bool,
    ) -> Result<Vec<Event>, Error> {
        let mut query = vec![("entity_id", entity_id.to_string())];
        if let Some(event_type) = event_type {
            query.push(("event_type", event_type.to_string()));
        }
        query.push(("limit", limit.to_string()));
        if newest_first {
            query.push(("order", "desc".to_string()));
        }
        let extra = if strong {
            vec![(CONSISTENCY_HEADER, "strong".to_string())]
        } else {
            Vec::new()
        };
        let result = self
            .send(
                Method::GET,
                "/api/v1/events/query",
                &query,
                &extra,
                None,
                None,
            )
            .await;
        let resp = classify_read(result, self.now()).into_result()?;
        Ok(parse_ok::<EventsBody>(&resp)?.events)
    }

    /// The ambiguous-outcome read: did `append` land? It did when an event of
    /// the sent type carries `version == seq` and, for a claim, this worker
    /// and the `lease_until` sent. A failed read is [`Error::OutcomeUnknown`].
    pub(crate) async fn landed(&self, append: &Append, item_id: &str) -> Result<bool, Error> {
        let events = match self
            .read_events(&append.entity_id, Some(&append.event_type), 5, true, true)
            .await
        {
            Ok(events) => events,
            Err(e @ Error::QuotaExceeded { .. }) => return Err(e),
            Err(e) => {
                tracing::warn!(entity_id = %append.entity_id, error = %e, "queue outcome read failed");
                return Err(Error::OutcomeUnknown {
                    id: item_id.to_string(),
                });
            }
        };
        let seq = append.payload.seq;
        Ok(events.iter().any(|event| {
            let same_version = event
                .version
                .and_then(|v| u64::try_from(v).ok())
                .is_some_and(|v| Some(v) == seq);
            let field = |name: &str| event.payload.get(name).and_then(Value::as_str);
            let same_holder = append.payload.worker.is_none()
                || (field("worker") == append.payload.worker.as_deref()
                    && field("lease_until") == append.payload.lease_until.as_deref());
            same_version && same_holder
        }))
    }
}

/// The longest prefix of whole UTF-8 characters that is at most 1,024 bytes.
pub(crate) fn cut_reason(reason: &str) -> String {
    if reason.len() <= REASON_LIMIT {
        return reason.to_string();
    }
    let mut end = REASON_LIMIT;
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    reason[..end].to_string()
}
