//! The SDK against the shared latest-state fixtures in `sdks/contract/fixtures/`.
//!
//! Every `*.json` there is loaded, and a fixture with no case below fails the
//! run, so a fixture added for another SDK cannot be skipped here. Each case
//! answers the SDK's request with the fixture's response, then checks the
//! request the SDK sent and the value it returned (`sdks/contract/README.md`).

use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    time::{Duration, Instant},
};

use allsource::{
    Approver, CircuitState, ClientConfig, Conditional, EntityStateParams, Error, FeedCursor,
    FeedParams, FileSignatureRequestParams, HybridSearchParams, LatestRow,
    ListSignatureRequestsParams, OnBehalfOf, QueryClient, QueryEventsParams, ReadModelCommit,
    ReadModelPageParams, SemanticSearchParams, SyncChange, SyncOptions, ViewChangesParams,
    ViewEntitiesParams,
};
use serde::Deserialize;
use serde_json::{json, Value};
use wiremock::{
    matchers::{any, method, path, query_param, query_param_is_missing},
    Mock, MockServer, Request, ResponseTemplate,
};

#[derive(Debug, Clone, Deserialize)]
struct Fixture {
    name: String,
    description: String,
    #[serde(default)]
    request: Option<FixtureRequest>,
    #[serde(default)]
    response: Option<FixtureResponse>,
    /// The queue's clock seam, RFC 3339.
    #[serde(default)]
    #[cfg_attr(not(feature = "queue"), allow(dead_code))]
    now: Option<String>,
    /// Fed in order to the queue's item-id seam.
    #[serde(default)]
    #[cfg_attr(not(feature = "queue"), allow(dead_code))]
    ids: Option<Vec<String>>,
    /// Served in order, one per request.
    #[serde(default)]
    exchanges: Option<Vec<Exchange>>,
}

#[derive(Debug, Clone, Deserialize)]
struct FixtureRequest {
    method: String,
    path: String,
    #[serde(default)]
    query: BTreeMap<String, String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    body: Value,
    /// The exact body, compared byte for byte instead of as JSON.
    #[serde(default)]
    body_bytes: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct FixtureResponse {
    status: u16,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    body: Value,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(not(feature = "queue"), allow(dead_code))]
struct Exchange {
    request: FixtureRequest,
    /// `None`: the request gets no answer.
    #[serde(default)]
    response: Option<FixtureResponse>,
    #[serde(default)]
    now: Option<String>,
}

impl FixtureResponse {
    fn template(&self) -> ResponseTemplate {
        let mut template = ResponseTemplate::new(self.status);
        for (name, value) in &self.headers {
            template = template.insert_header(name.as_str(), value.as_str());
        }
        if !self.body.is_null() {
            template = template.set_body_json(&self.body);
        }
        template
    }
}

impl Fixture {
    fn req(&self) -> &FixtureRequest {
        self.request
            .as_ref()
            .unwrap_or_else(|| panic!("{}: no top-level request", self.name))
    }

    fn resp(&self) -> &FixtureResponse {
        self.response
            .as_ref()
            .unwrap_or_else(|| panic!("{}: no top-level response", self.name))
    }

    fn response_header(&self, name: &str) -> Option<String> {
        self.response
            .as_ref()?
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    }

    fn request_header(&self, name: &str) -> String {
        self.req()
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map_or_else(
                || panic!("{}: no request header {name}", self.name),
                |(_, v)| v.clone(),
            )
    }

    fn template(&self) -> ResponseTemplate {
        self.resp().template()
    }
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../contract/fixtures")
}

fn load_all() -> Vec<Fixture> {
    let dir = fixtures_dir();
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "no fixtures in {}", dir.display());
    paths
        .iter()
        .map(|path| {
            let text = std::fs::read_to_string(path).unwrap();
            let fixture: Fixture =
                serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let stem = path.file_stem().unwrap().to_string_lossy();
            assert_eq!(fixture.name, stem, "fixture name must equal its file name");
            let single = fixture.request.is_some() || fixture.response.is_some();
            assert!(
                !(single && fixture.exchanges.is_some()),
                "{}: request/response and exchanges are exclusive",
                fixture.name
            );
            assert_eq!(
                fixture.request.is_some(),
                fixture.response.is_some(),
                "{}: request and response are both set or both null",
                fixture.name
            );
            fixture
        })
        .collect()
}

fn load(name: &str) -> Fixture {
    load_all()
        .into_iter()
        .find(|f| f.name == name)
        .unwrap_or_else(|| panic!("no fixture {name}"))
}

fn client(server: &MockServer) -> QueryClient {
    let mut config = ClientConfig::new(&server.uri(), "test-key");
    config.retry.base_delay = Duration::from_millis(1);
    QueryClient::with_config(config).unwrap()
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(b) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap()
}

fn decoded_segments(path: &str) -> Vec<String> {
    path.split('/').map(percent_decode).collect()
}

fn query_of(request: &Request) -> BTreeMap<String, String> {
    request
        .url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

/// Rules 1-4 of `sdks/contract/README.md`, plus `body_bytes`: every way
/// `request` differs from `expected`.
fn request_mismatches(name: &str, expected: &FixtureRequest, request: &Request) -> Vec<String> {
    let mut out = Vec::new();
    let method = request.method.to_string();
    if method != expected.method {
        out.push(format!(
            "{name}: method {method}, expected {}",
            expected.method
        ));
    }
    let path = decoded_segments(request.url.path());
    if path != decoded_segments(&expected.path) {
        out.push(format!("{name}: path {path:?}, expected {}", expected.path));
    }
    let query = query_of(request);
    if query != expected.query {
        out.push(format!(
            "{name}: query {query:?}, expected {:?} (no description here allows extra parameters)",
            expected.query
        ));
    }
    for (header, value) in &expected.headers {
        let sent = request
            .headers
            .get(header.as_str())
            .and_then(|v| v.to_str().ok());
        if sent != Some(value.as_str()) {
            out.push(format!(
                "{name}: header {header} {sent:?}, expected {value}"
            ));
        }
    }
    if let Some(bytes) = &expected.body_bytes {
        if request.body != bytes.as_bytes() {
            out.push(format!(
                "{name}: body bytes differ\n sent:     {}\n expected: {bytes}",
                String::from_utf8_lossy(&request.body)
            ));
        }
    } else if expected.body.is_null() {
        if !request.body.is_empty() {
            out.push(format!("{name}: no body expected"));
        }
    } else {
        match serde_json::from_slice::<Value>(&request.body) {
            Ok(sent) if sent == expected.body => {}
            Ok(sent) => out.push(format!("{name}: body {sent}, expected {}", expected.body)),
            Err(e) => out.push(format!("{name}: body is not JSON: {e}")),
        }
    }
    out
}

/// Rules 1-4 of `sdks/contract/README.md` against the one request the SDK
/// sent.
fn assert_request(fixture: &Fixture, request: &Request) {
    let mismatches = request_mismatches(&fixture.name, fixture.req(), request);
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

/// Serve `fixture.response` to whatever the SDK sends, run `call`, and check
/// that exactly one request matching the fixture went out.
async fn served<T, F, Fut>(fixture: &Fixture, call: F) -> T
where
    F: FnOnce(QueryClient) -> Fut,
    Fut: std::future::Future<Output = T>,
{
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(fixture.template())
        .mount(&server)
        .await;
    let result = call(client(&server)).await;
    let requests = server.received_requests().await.unwrap();
    assert_eq!(
        requests.len(),
        1,
        "{}: exactly one request, never a retry",
        fixture.name
    );
    assert_request(fixture, &requests[0]);
    result
}

async fn run_case(fixture: &Fixture) {
    let etag = fixture.response_header("ETag");
    match fixture.name.as_str() {
        "entity_state" => {
            let state = served(fixture, |c| async move {
                c.entity_state("skill:abc", &EntityStateParams::new()).await
            })
            .await
            .unwrap()
            .modified()
            .expect("a 200 body");
            assert_eq!(state.entity_id, "skill:abc");
            assert_eq!(state.current_state["status"], "published");
            assert_eq!(state.version, Some(12));
            assert_eq!(state.event_count, 12);
            assert!(state.history.is_none());
            assert_eq!(state.etag, etag);
        }
        "entity_state_not_modified" => {
            let tag = fixture.request_header("If-None-Match");
            let result = served(fixture, |c| async move {
                c.entity_state("skill:abc", &EntityStateParams::new().if_none_match(&tag))
                    .await
            })
            .await
            .unwrap();
            match result {
                Conditional::NotModified { etag: got } => assert_eq!(got, etag),
                Conditional::Modified(state) => panic!("expected NotModified, got {state:?}"),
            }
        }
        "event_feed" => {
            let page = served(fixture, |c| async move {
                c.feed(
                    &FeedParams::new()
                        .cursor(FeedCursor {
                            epoch: 41,
                            position: 0,
                        })
                        .prefixes(&["skill."])
                        .limit(100),
                )
                .await
            })
            .await
            .unwrap();
            assert_eq!(page.tenant_id, "t1");
            assert_eq!(page.events.len(), 1);
            assert_eq!(page.events[0].event_type, "skill.published");
            assert!(page.caught_up);
            assert_eq!(
                page.head,
                FeedCursor {
                    epoch: 41,
                    position: 3
                }
            );
            assert_eq!(
                page.next_cursor(),
                FeedCursor {
                    epoch: 41,
                    position: 1
                }
            );
        }
        "event_feed_epoch_changed" => {
            let err = served(fixture, |c| async move {
                c.feed(&FeedParams::new().cursor(FeedCursor {
                    epoch: 40,
                    position: 17,
                }))
                .await
            })
            .await
            .unwrap_err();
            assert!(
                matches!(
                    err,
                    Error::FeedEpochChanged {
                        expected: 40,
                        current: 41
                    }
                ),
                "{err:?}"
            );
        }
        "events_query_with_entity_version" => {
            let resp = served(fixture, |c| async move {
                c.query_events(QueryEventsParams::new().entity_id("skill:abc").limit(1))
                    .await
            })
            .await
            .unwrap();
            assert_eq!(resp.entity_version, Some(12));
            assert_eq!(resp.events.len(), 1);
            assert_eq!(resp.has_more, Some(true));
            assert_eq!(resp.meta.etag, etag);
        }
        "rate_limited_retry_after" => {
            let err = served(fixture, |c| async move {
                c.view_changes("ops_status", &ViewChangesParams::after(61))
                    .await
            })
            .await
            .unwrap_err();
            assert!(
                matches!(
                    err,
                    Error::RateLimited {
                        retry_after: Some(d),
                        ..
                    } if d == Duration::from_secs(1)
                ),
                "{err:?}"
            );
        }
        "read_model_commit" => {
            let revision = served(fixture, |c| async move {
                c.read_model("skills")
                    .commit(
                        &ReadModelCommit::new(
                            7,
                            FeedCursor {
                                epoch: 41,
                                position: 3,
                            },
                        )
                        .upsert("skill:abc", json!({"status": "retired"}))
                        .delete("skill:old"),
                    )
                    .await
            })
            .await
            .unwrap();
            assert_eq!(revision, 8);
        }
        "read_model_commit_conflict" => {
            let err = served(fixture, |c| async move {
                c.read_model("skills")
                    .commit(
                        &ReadModelCommit::new(
                            6,
                            FeedCursor {
                                epoch: 41,
                                position: 3,
                            },
                        )
                        .upsert("skill:abc", json!({"status": "retired"})),
                    )
                    .await
            })
            .await
            .unwrap_err();
            assert!(
                matches!(
                    err,
                    Error::VersionConflict {
                        expected: 6,
                        current: 7
                    }
                ),
                "{err:?}"
            );
        }
        "read_model_page" => {
            let page = served(fixture, |c| async move {
                c.read_model("skills")
                    .page(&ReadModelPageParams::new().prefix("skill:").limit(100))
                    .await
            })
            .await
            .unwrap();
            assert_eq!(page.content_revision, 7);
            assert!(!page.unchanged);
            assert_eq!(page.rows["skill:abc"], json!({"status": "published"}));
            assert_eq!(
                page.checkpoint,
                Some(FeedCursor {
                    epoch: 41,
                    position: 3
                })
            );
            assert!(page.next.is_none());
        }
        "read_model_unchanged" => {
            let page = served(fixture, |c| async move {
                c.read_model("skills")
                    .page(&ReadModelPageParams::new().prefix("skill:").revision(7))
                    .await
            })
            .await
            .unwrap();
            assert!(page.unchanged);
            assert!(page.rows.is_empty());
        }
        "view_changes" => {
            let changes = served(fixture, |c| async move {
                c.view_changes("ops_status", &ViewChangesParams::after(61))
                    .await
            })
            .await
            .unwrap();
            assert_eq!(changes.revision, 62);
            assert_eq!(changes.changes.len(), 2);
            assert_eq!(
                changes.changes[0].state,
                Some(json!({"ok": 1431, "failed": 2}))
            );
            assert_eq!(changes.changes[1].key, "probe-z:2026-10-20");
            assert!(
                changes.changes[1].state.is_none(),
                "null state is a deletion"
            );
        }
        "view_changes_empty_after_wait" => {
            let changes = served(fixture, |c| async move {
                c.view_changes(
                    "ops_status",
                    &ViewChangesParams::after(62).wait(Duration::from_secs(20)),
                )
                .await
            })
            .await
            .unwrap();
            assert!(changes.changes.is_empty());
            assert!(changes.caught_up);
            assert_eq!(changes.revision, 62);
        }
        "view_changes_reset" => {
            let err = served(fixture, |c| async move {
                c.view_changes("ops_status", &ViewChangesParams::after(12))
                    .await
            })
            .await
            .unwrap_err();
            assert!(matches!(err, Error::ViewReset { generation: 3 }), "{err:?}");
        }
        "view_define" => {
            let definition = fixture.req().body.clone();
            let info = served(fixture, |c| async move {
                c.define_view("ops_status", &definition).await
            })
            .await
            .unwrap();
            assert_eq!(info.view, "ops_status");
            assert_eq!(info.generation, 1);
            assert_eq!(info.revision, 0);
            assert!(info.checkpoint.is_none());
            assert!(!info.ready);
            assert_eq!(info.definition, fixture.req().body);
        }
        "view_define_invalid" => {
            let definition = fixture.req().body.clone();
            let err = served(fixture, |c| async move {
                c.define_view("ops_status", &definition).await
            })
            .await
            .unwrap_err();
            match err {
                Error::InvalidView { detail } => {
                    assert_eq!(detail, "ops must contain 1..64 operations");
                }
                other => panic!("expected InvalidView, got {other:?}"),
            }
        }
        "view_entities_page_1" => {
            let page = served(fixture, |c| async move {
                c.latest_many("ops_status", ViewEntitiesParams::new().limit(2))
                    .next_page()
                    .await
            })
            .await
            .unwrap()
            .expect("a first page");
            assert_eq!(page.rows.len(), 2);
            assert_eq!(page.next.as_deref(), Some("probe-a:2026-10-27"));
            assert_eq!(page.revision, 61);
        }
        "view_entities_page_2" => {
            let page = served(fixture, |c| async move {
                c.view_entities(
                    "ops_status",
                    &ViewEntitiesParams::new()
                        .after("probe-a:2026-10-27")
                        .limit(2),
                )
                .await
            })
            .await
            .unwrap();
            assert_eq!(page.rows.len(), 1);
            assert!(page.next.is_none());
            assert_eq!(page.revision, 61);
        }
        "view_get" => {
            let info = served(fixture, |c| async move { c.get_view("ops_status").await })
                .await
                .unwrap();
            assert_eq!(info.generation, 2);
            assert_eq!(info.revision, 62);
            assert_eq!(
                info.checkpoint,
                Some(FeedCursor {
                    epoch: 41,
                    position: 9120
                })
            );
            assert!(info.ready);
            assert_eq!(info.definition["key"], "{payload.probe}:{day:timestamp}");
        }
        "view_latest" => {
            let row = served(fixture, |c| async move {
                c.latest("ops_status", "probe-a:2026-10-27", None).await
            })
            .await
            .unwrap();
            match row {
                LatestRow::Found(row) => {
                    assert_eq!(row.key, "probe-a:2026-10-27");
                    assert_eq!(row.state, json!({"ok": 1430, "failed": 2}));
                    assert_eq!(row.version, 57);
                    assert_eq!(row.etag, etag);
                }
                other => panic!("expected Found, got {other:?}"),
            }
        }
        "view_latest_not_found" => {
            let row = served(fixture, |c| async move {
                c.latest("ops_status", "probe-q:2026-10-27", None).await
            })
            .await
            .unwrap();
            assert!(
                matches!(row, LatestRow::NotFound { ready: true }),
                "{row:?}"
            );
        }
        "view_latest_not_modified" => {
            let tag = fixture.request_header("If-None-Match");
            let row = served(fixture, |c| async move {
                c.latest("ops_status", "probe-a:2026-10-27", Some(tag.as_str()))
                    .await
            })
            .await
            .unwrap();
            match row {
                LatestRow::NotModified { etag: got } => assert_eq!(got, etag),
                other => panic!("expected NotModified, got {other:?}"),
            }
        }
        "views_list" => {
            let views = served(fixture, |c| async move { c.list_views().await })
                .await
                .unwrap();
            let names: Vec<_> = views.iter().map(|v| v.view.as_str()).collect();
            assert_eq!(names, ["ops_status", "skill_catalog"]);
            assert!(views[0].ready);
            assert!(!views[1].ready);
            assert_eq!(views[0].revision, 62);
        }
        "entity_state_as_of_valid" => {
            let state = served(fixture, |c| async move {
                c.entity_state(
                    "skill:abc",
                    &EntityStateParams::new().as_of_valid("2026-09-15T00:00:00Z"),
                )
                .await
            })
            .await
            .unwrap()
            .modified()
            .expect("a 200 body");
            assert_eq!(state.as_of_valid.as_deref(), Some("2026-09-15T00:00:00Z"));
            assert_eq!(state.as_of, None);
            assert_eq!(state.version, Some(3));
            assert_eq!(state.etag, etag);
        }
        "events_query_valid_time" => {
            let resp = served(fixture, |c| async move {
                c.query_events(
                    QueryEventsParams::new()
                        .entity_id("skill:abc")
                        .as_of_valid("2026-09-15T00:00:00Z")
                        .since_valid("2026-09-01T00:00:00Z")
                        .limit(1),
                )
                .await
            })
            .await
            .unwrap();
            assert_eq!(resp.events.len(), 1);
            assert_eq!(
                resp.events[0].valid_from.as_deref(),
                Some("2026-09-05T00:00:00Z")
            );
            assert_eq!(resp.events[0].valid_to, None);
            assert_eq!(resp.entity_version, Some(3));
            assert_eq!(resp.meta.etag, etag);
        }
        "search_hybrid" => {
            let result = served(fixture, |c| async move {
                c.search_hybrid(hybrid_params()).await
            })
            .await
            .unwrap();
            assert!(!result.partial);
            assert_eq!(result.mode.as_deref(), Some("keyword"));
            let hits: Vec<_> = result
                .hits
                .iter()
                .map(|h| (h.event_id.as_str(), h.entity_id.as_str(), h.keyword_score))
                .collect();
            assert_eq!(
                hits,
                [
                    (
                        "0193b7a2-4c1e-7d3a-9f10-2b6c8e4a1d01",
                        "note:41",
                        Some(0.91)
                    ),
                    ("0193b7a2-4c1e-7d3a-9f10-2b6c8e4a1d02", "note:17", Some(0.4)),
                ]
            );
            assert_eq!(result.hits[0].semantic_score, None);
            assert_eq!(result.hits[0].payload, note_41());
        }
        "search_semantic" => {
            let result = served(fixture, |c| async move {
                c.search_semantic(semantic_params()).await
            })
            .await
            .unwrap();
            assert!(result.partial);
            assert_eq!(result.mode, None);
            assert_eq!(result.hits.len(), 1);
            let hit = &result.hits[0];
            assert_eq!(hit.score, 0.83);
            assert_eq!(hit.event_type, "note.created");
            assert_eq!(hit.timestamp, "2026-12-01T09:30:00Z");
            assert_eq!((hit.semantic_score, hit.keyword_score), (None, None));
            assert_eq!(hit.payload, note_41());
        }
        "search_index_building" => {
            let answer = load("search_hybrid");
            let server = MockServer::start().await;
            Mock::given(any())
                .respond_with(fixture.template())
                .up_to_n_times(1)
                .mount(&server)
                .await;
            Mock::given(any())
                .respond_with(answer.template())
                .mount(&server)
                .await;
            let client = breaker_of_one(&server);
            let started = Instant::now();
            let result = client.search_hybrid(hybrid_params()).await.unwrap();
            assert!(
                started.elapsed() >= Duration::from_secs(2),
                "waited out Retry-After: 2"
            );
            assert_eq!(result.hits.len(), 2);
            assert_eq!(client.circuit_state(), CircuitState::Closed);
            let requests = server.received_requests().await.unwrap();
            assert_eq!(requests.len(), 2);
            assert_request(fixture, &requests[0]);
            assert_request(&answer, &requests[1]);
        }
        "search_capacity" => {
            let server = MockServer::start().await;
            mount(&server, fixture, Mock::given(any())).await;
            let client = breaker_of_one(&server);
            let err = client.search_semantic(semantic_params()).await.unwrap_err();
            assert!(
                matches!(&err, Error::SearchCapacity { message }
                    if message == "search capacity is full; no new tenant can be indexed"),
                "{err:?}"
            );
            assert_eq!(client.circuit_state(), CircuitState::Closed);
            let requests = server.received_requests().await.unwrap();
            assert_eq!(requests.len(), 1, "search_capacity is never retried");
            assert_request(fixture, &requests[0]);
        }
        name if name.starts_with("signing_") => signing_case(fixture).await,
        name if name.starts_with("queue_") => queue_case(fixture).await,
        other => panic!(
            "fixture {other} has no case in tests/contract_fixtures.rs: {}",
            fixture.description
        ),
    }
}

const SIGNING_REQUEST_ID: &str = "5f1c2a9e-3b7d-4c11-9a0e-6d2f8b4c1e70";

fn signing_vector() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../apps/core/tests/fixtures/signing/longhand_skill_vector.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn signing_digest() -> String {
    signing_vector()["payload_sha256"]
        .as_str()
        .unwrap()
        .to_string()
}

fn signing_payload() -> Vec<u8> {
    signing_vector()["payload"]
        .as_str()
        .unwrap()
        .as_bytes()
        .to_vec()
}

fn file_params() -> FileSignatureRequestParams {
    let digest = signing_digest();
    FileSignatureRequestParams {
        key_alias: "longhand-skills".into(),
        payload_size: signing_payload().len() as u64,
        purpose: "longhand.skill.publish".into(),
        subject: "pr-summary@1.2.0".into(),
        on_behalf_of: OnBehalfOf {
            subject: "user-7".into(),
            kind: "agent".into(),
        },
        expires_in_seconds: None,
        client_request_id: Some(format!("longhand.skill.publish:pr-summary@1.2.0:{digest}")),
        payload_digest: digest,
    }
}

fn signing_approver() -> Approver {
    Approver::human("user-admin-1", "admin@longhand.example")
}

async fn approve(c: QueryClient) -> Result<allsource::SignatureRequest, Error> {
    c.approve_signature_request(
        SIGNING_REQUEST_ID,
        &signing_digest(),
        &signing_payload(),
        &signing_approver(),
    )
    .await
}

fn expect_signing_code(err: &Error, expected: &str) -> Option<Duration> {
    match err {
        Error::Signing {
            code, retry_after, ..
        } if code == expected => *retry_after,
        other => panic!("want signing error {expected}, got {other:?}"),
    }
}

async fn signing_case(fixture: &Fixture) {
    let signature = signing_vector()["signature_base64"]
        .as_str()
        .unwrap()
        .to_string();
    match fixture.name.as_str() {
        "signing_file" | "signing_file_idempotent" => {
            let filed = served(fixture, |c| async move {
                c.file_signature_request(file_params()).await
            })
            .await
            .unwrap();
            assert_eq!(filed.created, fixture.name == "signing_file");
            assert_eq!(filed.request.request_id, SIGNING_REQUEST_ID);
            assert_eq!(filed.request.state, "pending");
        }
        "signing_get_issued" => {
            let request = served(fixture, |c| async move {
                c.get_signature_request(SIGNING_REQUEST_ID).await
            })
            .await
            .unwrap();
            assert_eq!(request.state, "issued");
            assert_eq!(request.signature.as_deref(), Some(signature.as_str()));
            let kinds: Vec<_> = request.history.iter().map(|h| h.kind.as_str()).collect();
            assert_eq!(kinds, ["requested", "issued"]);
        }
        "signing_list" => {
            let page = served(fixture, |c| async move {
                c.list_signature_requests(ListSignatureRequestsParams {
                    state: Some("pending".into()),
                    purpose: Some("longhand.skill.publish".into()),
                    limit: Some(2),
                    after: None,
                })
                .await
            })
            .await
            .unwrap();
            assert_eq!(page.requests.len(), 2);
            assert_eq!(
                page.next.as_deref(),
                Some("MjAyNi0xMi0xNlQxMjowMDowMCswMDowMHw4YTJkNGY2MS0wYzNlLTRiOWEtYjdkNS0xOWUzYzZhMGY4NDI")
            );
        }
        "signing_approve" => {
            let request = served(fixture, approve).await.unwrap();
            assert_eq!(request.state, "issued");
            assert_eq!(request.signature.as_deref(), Some(signature.as_str()));
            assert_eq!(request.approver.unwrap().session_kind, "human");
        }
        "signing_reject" => {
            let request = served(fixture, |c| async move {
                c.reject_signature_request(
                    SIGNING_REQUEST_ID,
                    &signing_digest(),
                    "wrong version",
                    &signing_approver(),
                )
                .await
            })
            .await
            .unwrap();
            assert_eq!(request.state, "rejected");
            assert_eq!(request.reason.as_deref(), Some("wrong version"));
        }
        "signing_cancel" => {
            let request = served(fixture, |c| async move {
                c.cancel_signature_request(SIGNING_REQUEST_ID).await
            })
            .await
            .unwrap();
            assert_eq!(request.state, "cancelled");
        }
        "signing_key_get" => {
            let key = served(fixture, |c| async move {
                c.get_signing_key("longhand-skills").await
            })
            .await
            .unwrap();
            assert_eq!(key.origin, "imported");
            assert_eq!(
                key.public_key,
                "jJNlBvUdH2EUhjocuEqp7JiMyGS9t5sQxWLcJ2qwmSg="
            );
        }
        "signing_keys_list" => {
            let keys = served(fixture, |c| async move { c.list_signing_keys().await })
                .await
                .unwrap();
            assert_eq!(keys.len(), 1);
            assert_eq!(keys[0].alias, "longhand-skills");
        }
        "signing_digest_mismatch" | "signing_request_not_pending" | "signing_request_expired" => {
            let server = MockServer::start().await;
            mount(&server, fixture, Mock::given(any())).await;
            let client = breaker_of_one(&server);
            let err = approve(client.clone()).await.unwrap_err();
            let code = fixture.resp().body["error"].as_str().unwrap();
            expect_signing_code(&err, code);
            assert_eq!(client.circuit_state(), CircuitState::Closed);
            let requests = server.received_requests().await.unwrap();
            assert_eq!(requests.len(), 1, "{} is never retried", fixture.name);
            assert_request(fixture, &requests[0]);
        }
        "signing_pending_limit" => {
            let server = MockServer::start().await;
            mount(&server, fixture, Mock::given(any())).await;
            let client = breaker_of_one(&server);
            let err = client
                .file_signature_request(file_params())
                .await
                .unwrap_err();
            expect_signing_code(&err, "signing_pending_limit");
            let requests = server.received_requests().await.unwrap();
            assert_eq!(requests.len(), 1, "signing_pending_limit is never retried");
            assert_request(fixture, &requests[0]);
        }
        "signing_rate_limited" => {
            let exchanges = fixture.exchanges.as_ref().expect("exchanges");
            let server = MockServer::start().await;
            Mock::given(any())
                .respond_with(exchanges[0].response.as_ref().unwrap().template())
                .up_to_n_times(1)
                .mount(&server)
                .await;
            Mock::given(any())
                .respond_with(exchanges[1].response.as_ref().unwrap().template())
                .mount(&server)
                .await;
            let started = Instant::now();
            let filed = client(&server)
                .file_signature_request(file_params())
                .await
                .unwrap();
            assert!(
                started.elapsed() >= Duration::from_secs(1),
                "waited out Retry-After: 1"
            );
            assert!(filed.created);
            let requests = server.received_requests().await.unwrap();
            assert_eq!(requests.len(), 2);
            for (exchange, request) in exchanges.iter().zip(&requests) {
                let mismatches = request_mismatches(&fixture.name, &exchange.request, request);
                assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
            }

            let limited = MockServer::start().await;
            Mock::given(any())
                .respond_with(exchanges[0].response.as_ref().unwrap().template())
                .mount(&limited)
                .await;
            let err = approve(client(&limited)).await.unwrap_err();
            let retry_after = expect_signing_code(&err, "signing_rate_limited");
            assert_eq!(retry_after, Some(Duration::from_secs(1)));
            assert_eq!(limited.received_requests().await.unwrap().len(), 1);
        }
        other => panic!(
            "fixture {other} has no signing case: {}",
            fixture.description
        ),
    }
}

fn hybrid_params() -> HybridSearchParams {
    HybridSearchParams::new("invoice overdue")
        .limit(5)
        .event_type("note.created")
        .semantic_weight(0.7)
        .keyword_weight(0.3)
}

fn semantic_params() -> SemanticSearchParams {
    SemanticSearchParams::new("late payment")
        .limit(3)
        .event_type("note.created")
        .min_similarity(0.5)
}

fn note_41() -> Value {
    json!({"title": "Invoice 1042 overdue", "body": "Chase the client on Friday."})
}

/// A client whose breaker opens on one recorded failure, with retries on.
fn breaker_of_one(server: &MockServer) -> QueryClient {
    let mut config = ClientConfig::new(&server.uri(), "test-key");
    config.retry.base_delay = Duration::from_millis(1);
    config.circuit_breaker_threshold = 1;
    QueryClient::with_config(config).unwrap()
}

#[tokio::test]
async fn every_fixture_is_consumed_and_honoured() {
    for fixture in load_all() {
        run_case(&fixture).await;
    }
}

async fn mount(server: &MockServer, fixture: &Fixture, mock: wiremock::MockBuilder) {
    mock.respond_with(fixture.template()).mount(server).await;
}

fn view_entities(server_path: &str) -> wiremock::MockBuilder {
    Mock::given(method("GET")).and(path(server_path))
}

const ENTITIES: &str = "/api/v1/views/ops_status/entities";
const CHANGES: &str = "/api/v1/views/ops_status/changes";

/// Fixture-only sync scenario, steps 1, 2, 3, 6 and 4 of
/// `sdks/contract/README.md`.
#[tokio::test]
async fn sync_snapshots_then_follows_changes_and_waits_out_a_429() {
    let server = MockServer::start().await;
    mount(
        &server,
        &load("view_entities_page_1"),
        view_entities(ENTITIES).and(query_param_is_missing("after")),
    )
    .await;
    mount(
        &server,
        &load("view_entities_page_2"),
        view_entities(ENTITIES).and(query_param("after", "probe-a:2026-10-27")),
    )
    .await;
    Mock::given(method("GET"))
        .and(path(CHANGES))
        .and(query_param("after", "61"))
        .respond_with(load("rate_limited_retry_after").template())
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    mount(
        &server,
        &load("view_changes"),
        Mock::given(method("GET"))
            .and(path(CHANGES))
            .and(query_param("after", "61")),
    )
    .await;
    Mock::given(method("GET"))
        .and(path(CHANGES))
        .and(query_param("after", "62"))
        .and(query_param("wait", "20"))
        .respond_with(
            load("view_changes_empty_after_wait")
                .template()
                .set_delay(Duration::from_millis(100)),
        )
        .mount(&server)
        .await;

    let qs = client(&server);
    let mut sync = qs.sync(
        "ops_status",
        SyncOptions::new()
            .page_size(2)
            .wait(Duration::from_secs(20)),
    );
    let mut rows: HashMap<String, (Value, u64)> = HashMap::new();
    let mut apply = |batch: allsource::SyncBatch| {
        if batch.reset {
            rows.clear();
        }
        for change in batch.changes {
            match change {
                SyncChange::Upsert {
                    key,
                    state,
                    version,
                } => {
                    rows.insert(key, (state, version));
                }
                SyncChange::Delete { key, .. } => {
                    rows.remove(&key);
                }
            }
        }
        batch.checkpoint
    };

    let first = sync.next().await.unwrap();
    assert!(first.reset && first.snapshot);
    assert_eq!(
        apply(first),
        None,
        "no checkpoint partway through the pages"
    );

    let second = sync.next().await.unwrap();
    assert!(!second.reset && second.snapshot);
    assert_eq!(apply(second), Some(61));

    let started = Instant::now();
    let third = sync.next().await.unwrap();
    assert!(
        started.elapsed() >= Duration::from_secs(1),
        "waited out Retry-After: 1"
    );
    assert!(!third.snapshot);
    assert_eq!(apply(third), Some(62));

    assert_eq!(rows.len(), 2);
    assert_eq!(rows["probe-a:2026-10-26"].1, 40);
    assert_eq!(
        rows["probe-a:2026-10-27"],
        (json!({"ok": 1431, "failed": 2}), 62)
    );
    assert!(!rows.contains_key("probe-z:2026-10-20"));

    assert!(
        tokio::time::timeout(Duration::from_millis(400), sync.next())
            .await
            .is_err(),
        "an empty long poll yields nothing"
    );
    assert_eq!(sync.checkpoint(), Some(62));

    let requests = server.received_requests().await.unwrap();
    let changes: Vec<BTreeMap<String, String>> = requests
        .iter()
        .filter(|r| r.url.path() == CHANGES)
        .map(query_of)
        .collect();
    let after_61: Vec<_> = changes.iter().filter(|q| q["after"] == "61").collect();
    assert_eq!(after_61.len(), 2, "the 429'd request is repeated once");
    assert!(
        after_61.iter().all(|q| !q.contains_key("wait")),
        "no wait before the first caught-up answer"
    );
    assert!(changes
        .iter()
        .any(|q| q.get("after").map(String::as_str) == Some("62")
            && q.get("wait").map(String::as_str) == Some("20")));
}

/// Step 5: a stale checkpoint is reset and the sync re-reads the pages.
#[tokio::test]
async fn sync_resnapshots_after_view_reset() {
    let server = MockServer::start().await;
    mount(
        &server,
        &load("view_changes_reset"),
        Mock::given(method("GET"))
            .and(path(CHANGES))
            .and(query_param("after", "12")),
    )
    .await;
    mount(
        &server,
        &load("view_entities_page_1"),
        view_entities(ENTITIES).and(query_param_is_missing("after")),
    )
    .await;
    mount(
        &server,
        &load("view_entities_page_2"),
        view_entities(ENTITIES).and(query_param("after", "probe-a:2026-10-27")),
    )
    .await;

    let qs = client(&server);
    let mut sync = qs.sync("ops_status", SyncOptions::new().checkpoint(12).page_size(2));
    let batch = sync.next().await.unwrap();
    assert!(batch.reset, "local rows must be discarded");
    assert!(batch.snapshot);
    let keys: Vec<_> = batch.changes.iter().map(SyncChange::key).collect();
    assert_eq!(keys, ["probe-a:2026-10-26", "probe-a:2026-10-27"]);
    assert_eq!(sync.checkpoint(), None);

    let last = sync.next().await.unwrap();
    assert_eq!(last.checkpoint, Some(61));
}

/// Without the `queue` feature there is no queue to drive: only each
/// request the fixture names is checked for a method and a Core path.
#[cfg(not(feature = "queue"))]
async fn queue_case(fixture: &Fixture) {
    let requests: Vec<&FixtureRequest> = fixture
        .request
        .iter()
        .chain(fixture.exchanges.iter().flatten().map(|e| &e.request))
        .collect();
    if requests.is_empty() {
        assert!(
            fixture.response.is_none(),
            "{}: a response with no request",
            fixture.name
        );
    }
    for request in requests {
        assert!(
            ["GET", "POST", "PUT", "DELETE"].contains(&request.method.as_str()),
            "{}: method {:?}",
            fixture.name,
            request.method
        );
        assert!(
            request.path.starts_with("/api/v1/"),
            "{}: path {:?}",
            fixture.name,
            request.path
        );
    }
}

#[cfg(feature = "queue")]
#[path = "common/queue_seams.rs"]
mod queue_seams;

#[cfg(feature = "queue")]
async fn queue_case(fixture: &Fixture) {
    queue_harness::run(fixture).await;
}

#[cfg(feature = "queue")]
mod queue_harness {
    use std::{
        future::Future,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc, Mutex,
        },
        time::Duration,
    };

    use allsource::{
        ClientConfig, CompleteOptions, Conditional, DismissOptions, Enqueued, Error, ExtendOptions,
        FailOptions, Job, JobStream, ListOptions, NewItem, QueryClient, Queue, QueueOptions,
        SweepResult, WorkOptions,
    };
    use futures_util::StreamExt;
    use serde_json::json;
    use tokio::sync::watch;
    use wiremock::{matchers::any, Mock, MockServer, Request, Respond, ResponseTemplate};

    use super::{
        queue_seams::{ts, Seams},
        request_mismatches, Exchange, Fixture,
    };

    const LANES: [&str; 2] = ["urgent", "default"];
    const CALL_DEADLINE: Duration = Duration::from_secs(15);
    /// A request with `"response": null` is held past the client's timeout,
    /// so the SDK sees no answer.
    const CLIENT_TIMEOUT: Duration = Duration::from_secs(2);
    const NO_ANSWER_DELAY: Duration = Duration::from_secs(30);
    const ENQUEUED_ID: &str = "01M92TAW80BGX9W5YJTGRPB3J3";
    const CLAIMED_ID: &str = "01M92T7720BGX9W5YKA4FDPY5K";

    struct Script {
        name: String,
        exchanges: Vec<Exchange>,
        calls: AtomicUsize,
        failures: Mutex<Vec<String>>,
        seams: Seams,
        done: watch::Sender<bool>,
    }

    /// Answers request `i` with exchange `i`, after checking the request
    /// against it; any request past the last is a failure.
    struct Serve(Arc<Script>);

    impl Respond for Serve {
        fn respond(&self, request: &Request) -> ResponseTemplate {
            let script = &self.0;
            let i = script.calls.fetch_add(1, Ordering::SeqCst);
            let Some(exchange) = script.exchanges.get(i) else {
                script.failures.lock().unwrap().push(format!(
                    "{}: request {i} past the last exchange: {} {}",
                    script.name, request.method, request.url
                ));
                return ResponseTemplate::new(599).set_delay(Duration::from_secs(3600));
            };
            let label = format!("{} exchange {i}", script.name);
            script.failures.lock().unwrap().extend(request_mismatches(
                &label,
                &exchange.request,
                request,
            ));
            if let Some(now) = &exchange.now {
                script.seams.set(ts(now));
            }
            if i + 1 == script.exchanges.len() {
                script.done.send_replace(true);
            }
            match &exchange.response {
                Some(response) => response.template(),
                None => ResponseTemplate::new(599).set_delay(NO_ANSWER_DELAY),
            }
        }
    }

    struct Harness {
        server: MockServer,
        script: Arc<Script>,
        done: watch::Receiver<bool>,
    }

    impl Harness {
        async fn start(fixture: &Fixture) -> Self {
            let exchanges = match (&fixture.exchanges, &fixture.request) {
                (Some(exchanges), _) => exchanges.clone(),
                (None, Some(request)) => vec![Exchange {
                    request: request.clone(),
                    response: fixture.response.clone(),
                    now: None,
                }],
                (None, None) => Vec::new(),
            };
            let now = ts(fixture.now.as_deref().unwrap_or("2026-12-05T10:00:00.000Z"));
            let (tx, done) = watch::channel(exchanges.is_empty());
            let script = Arc::new(Script {
                name: fixture.name.clone(),
                exchanges,
                calls: AtomicUsize::new(0),
                failures: Mutex::new(Vec::new()),
                seams: Seams::new(now, fixture.ids.clone().unwrap_or_default()),
                done: tx,
            });
            let server = MockServer::start().await;
            Mock::given(any())
                .respond_with(Serve(Arc::clone(&script)))
                .mount(&server)
                .await;
            Self {
                server,
                script,
                done,
            }
        }

        fn seams(&self) -> &Seams {
            &self.script.seams
        }

        fn client(&self) -> QueryClient {
            let mut config = ClientConfig::new(&self.server.uri(), "test-key");
            config.timeout = CLIENT_TIMEOUT;
            QueryClient::with_config(config).unwrap()
        }

        fn queue_with(&self, configure: impl FnOnce(QueueOptions) -> QueueOptions) -> Queue {
            self.client()
                .queue("triage", configure(self.seams().options(&LANES)))
                .unwrap()
        }

        fn queue(&self) -> Queue {
            self.queue_with(|options| options)
        }

        fn last_exchange_now(&self) -> std::time::SystemTime {
            ts(self
                .script
                .exchanges
                .last()
                .and_then(|e| e.now.as_deref())
                .expect("the last exchange carries now"))
        }

        async fn wait_done(&self) {
            let mut done = self.done.clone();
            call(wait_for(&mut done)).await;
        }

        /// Drive `work()` until the last exchange is served, then drop it
        /// before it can send again. Nothing may be yielded first.
        async fn until_done(&self, mut stream: JobStream) {
            let mut done = self.done.clone();
            call(async {
                tokio::select! {
                    biased;
                    () = wait_for(&mut done) => {}
                    item = stream.next() => panic!(
                        "{}: work() yielded {item:?} before the last exchange",
                        self.script.name
                    ),
                }
            })
            .await;
            drop(stream);
        }

        fn finish(&self) {
            let name = &self.script.name;
            let failures = self.script.failures.lock().unwrap().clone();
            assert!(failures.is_empty(), "{}", failures.join("\n"));
            assert_eq!(
                self.script.calls.load(Ordering::SeqCst),
                self.script.exchanges.len(),
                "{name}: every exchange served, and nothing past the last"
            );
        }
    }

    async fn wait_for(done: &mut watch::Receiver<bool>) {
        while !*done.borrow() {
            if done.changed().await.is_err() {
                return;
            }
        }
    }

    async fn call<T>(future: impl Future<Output = T>) -> T {
        tokio::time::timeout(CALL_DEADLINE, future)
            .await
            .expect("the call finished")
    }

    async fn first_job(stream: &mut JobStream) -> Job {
        call(stream.next())
            .await
            .expect("work() yielded an item")
            .expect("work() yielded a job")
    }

    fn refund() -> NewItem {
        NewItem::new()
            .lane("urgent")
            .rank(42)
            .reference("doc:4711")
            .data(json!({"subject": "Refund request"}))
    }

    fn enqueued() -> Enqueued {
        Enqueued {
            id: ENQUEUED_ID.to_string(),
            version: 1,
        }
    }

    pub(super) async fn run(fixture: &Fixture) {
        let h = Harness::start(fixture).await;
        let name = fixture.name.as_str();
        match name {
            "queue_view_define"
            | "queue_view_get_existing"
            | "queue_enqueue"
            | "queue_enqueue_archive_503"
            | "queue_enqueue_ambiguous_absent"
            | "queue_enqueue_ambiguous_claimed" => {
                let got = call(h.queue().enqueue(refund())).await;
                assert_eq!(got.unwrap(), enqueued(), "{name}");
            }
            "queue_views_disabled" => {
                let err = call(h.queue().enqueue(refund())).await.unwrap_err();
                assert!(matches!(err, Error::ViewsDisabled), "{name}: {err:?}");
            }
            "queue_view_mismatch" => {
                let err = call(h.queue().enqueue(refund())).await.unwrap_err();
                assert!(
                    matches!(
                        err,
                        Error::QueueDefinitionMismatch {
                            stored_generation: 2
                        }
                    ),
                    "{name}: {err:?}"
                );
            }
            "queue_view_missing_no_define" => {
                let q = h.queue_with(|o| o.define_view(false));
                let err = call(q.enqueue(refund())).await.unwrap_err();
                assert!(matches!(err, Error::ViewNotDefined), "{name}: {err:?}");
            }
            "queue_view_migrate" => {
                let info = call(h.queue().migrate_view(3)).await.unwrap();
                assert_eq!(info.generation, 4);
            }
            "queue_view_migrate_moved" => {
                let err = call(h.queue().migrate_view(3)).await.unwrap_err();
                assert!(
                    matches!(
                        err,
                        Error::QueueDefinitionMismatch {
                            stored_generation: 4
                        }
                    ),
                    "{name}: {err:?}"
                );
            }
            "queue_name_invalid" => {
                let err = h
                    .client()
                    .queue("Triage-1", h.seams().options(&LANES))
                    .unwrap_err();
                assert!(
                    matches!(err, Error::InvalidQueueInput { field: "name" }),
                    "{name}: {err:?}"
                );
            }
            "queue_enqueue_too_large" => {
                let item = NewItem::new()
                    .lane("urgent")
                    .data(json!({"blob": "x".repeat(3994)}));
                let err = call(h.queue().enqueue(item)).await.unwrap_err();
                assert!(err.to_string().contains("ref"), "{name}: {err}");
                assert!(
                    matches!(
                        err,
                        Error::PayloadTooLarge {
                            bytes: 4097,
                            limit: 4096
                        }
                    ),
                    "{name}: {err:?}"
                );
            }
            "queue_payload_boundary" => {
                let note = format!("<b>R&D</b> café ünïcødé 🚀 {}", "x".repeat(3959));
                let item = NewItem::new().lane("urgent").data(json!({ "note": note }));
                let got = call(h.queue().enqueue(item)).await.unwrap();
                assert_eq!(got.id, "01M92TAW80BGX9W5YJYDPC626Z");
            }
            "queue_enqueue_quota_exceeded" => {
                let err = call(h.queue().enqueue(refund())).await.unwrap_err();
                assert!(
                    matches!(err, Error::QuotaExceeded { status: 429 }),
                    "{name}: {err:?}"
                );
            }
            "queue_enqueue_payment_required" => {
                let err = call(h.queue().enqueue(refund())).await.unwrap_err();
                assert!(
                    matches!(err, Error::QuotaExceeded { status: 402 }),
                    "{name}: {err:?}"
                );
            }
            "queue_list_lane" => {
                let etag = fixture.response_header("ETag");
                let page = match call(h.queue().list(ListOptions::lane("urgent")))
                    .await
                    .unwrap()
                {
                    Conditional::Modified(page) => page,
                    other @ Conditional::NotModified { .. } => panic!("{name}: {other:?}"),
                };
                assert_eq!(page.rows.len(), 2);
                assert_eq!(page.dropped, 0);
                assert_eq!(page.rows[0].id, "01M92T1Q90BGX9W5YK2AM210VV");
                assert_eq!(page.rows[0].status, "enqueued");
                assert_eq!(page.rows[0].seq, 1);
                assert_eq!(page.rows[0].rank, 500_000_000);
                assert_eq!(page.rows[0].reference.as_deref(), Some("doc:4711"));
                assert_eq!(page.rows[1].status, "claimed");
                assert_eq!(page.rows[1].worker.as_deref(), Some("worker-0"));
                assert_eq!(page.rows[1].attempts, 1);
                assert!(page.next.is_none());
                assert_eq!(page.revision, 6);
                assert_eq!(page.etag, etag);
            }
            "queue_list_not_modified" => {
                let tag = fixture.request_header("If-None-Match");
                let got = call(
                    h.queue()
                        .list(ListOptions::lane("urgent").if_none_match(&tag)),
                )
                .await
                .unwrap();
                match got {
                    Conditional::NotModified { etag } => {
                        assert_eq!(etag.as_deref(), Some(tag.as_str()));
                    }
                    Conditional::Modified(page) => {
                        panic!("{name}: expected NotModified, got {page:?}")
                    }
                }
            }
            "queue_dismiss" => {
                let q = h.queue();
                let Conditional::Modified(page) =
                    call(q.list(ListOptions::lane("urgent"))).await.unwrap()
                else {
                    panic!("{name}: a page");
                };
                call(q.dismiss(&page.rows[0], DismissOptions::new().reason("duplicate")))
                    .await
                    .unwrap();
            }
            "queue_sweep_expire" | "queue_sweep_recover" => {
                let got = call(h.queue().sweep()).await.unwrap();
                assert_eq!(got, SweepResult { expired: 1 }, "{name}");
            }
            "queue_sweep_live_claim" => {
                let got = call(h.queue().sweep()).await.unwrap();
                assert_eq!(got, SweepResult { expired: 0 }, "{name}");
            }
            "queue_claim" | "queue_claim_ambiguous" => {
                let mut jobs = h.queue().work(WorkOptions::new("worker-1"));
                let job = first_job(&mut jobs).await;
                assert_eq!(job.id(), CLAIMED_ID);
                assert_eq!(job.version().await, 2);
                assert_eq!(job.attempt(), 1);
                assert_eq!(job.lane(), "urgent");
            }
            "queue_claim_conflict" => {
                let mut jobs = h.queue().work(WorkOptions::new("worker-1"));
                let job = first_job(&mut jobs).await;
                assert_eq!(job.id(), "01M92T7720BGX9W5YKHYASCVFB");
                assert_eq!(job.version().await, 2);
            }
            "queue_claim_expired_lease" => {
                let mut jobs = h.queue().work(WorkOptions::new("worker-1"));
                let job = first_job(&mut jobs).await;
                assert_eq!(job.attempt(), 2);
                assert_eq!(job.version().await, 3);
            }
            "queue_work_page_2" => {
                let mut jobs = h.queue().work(WorkOptions::new("worker-1"));
                let job = first_job(&mut jobs).await;
                assert_eq!(job.id(), "01M92T84BGBGX9W5YKXN3TXQDZ");
            }
            "queue_job_data" => {
                let mut jobs = h.queue().work(WorkOptions::new("worker-1"));
                let job = first_job(&mut jobs).await;
                let expected = Some(json!({"subject": "Refund request"}));
                assert_eq!(call(job.data()).await.unwrap(), expected);
                assert_eq!(
                    call(job.data()).await.unwrap(),
                    expected,
                    "served from the cache"
                );
            }
            "queue_complete" | "queue_complete_500" | "queue_complete_archive_503" => {
                let mut jobs = h.queue().work(WorkOptions::new("worker-1"));
                let job = first_job(&mut jobs).await;
                call(job.complete(CompleteOptions::new().reference("reply:9f2c")))
                    .await
                    .unwrap();
            }
            "queue_complete_lease_lost" => {
                let mut jobs = h.queue().work(WorkOptions::new("worker-1"));
                let job = first_job(&mut jobs).await;
                let err = call(job.complete(CompleteOptions::new().reference("reply:9f2c")))
                    .await
                    .unwrap_err();
                assert!(
                    matches!(&err, Error::LeaseLost { id } if id == CLAIMED_ID),
                    "{name}: {err:?}"
                );
            }
            "queue_fail_retry" | "queue_fail_dead_letter" => {
                let mut jobs = h.queue().work(WorkOptions::new("worker-1"));
                let job = first_job(&mut jobs).await;
                call(job.fail(FailOptions::new("upstream timeout")))
                    .await
                    .unwrap();
            }
            "queue_release" => {
                let mut jobs = h.queue().work(WorkOptions::new("worker-1"));
                let job = first_job(&mut jobs).await;
                call(job.release()).await.unwrap();
            }
            "queue_extend" => {
                let mut jobs = h.queue().work(WorkOptions::new("worker-1"));
                let job = first_job(&mut jobs).await;
                drop(jobs);
                h.seams().set(h.last_exchange_now());
                call(job.extend(ExtendOptions::default())).await.unwrap();
                h.wait_done().await;
                assert_eq!(job.version().await, 3);
            }
            "queue_progress" => {
                let mut jobs = h.queue().work(WorkOptions::new("worker-1"));
                let job = first_job(&mut jobs).await;
                call(job.progress(json!({"pct": 40}))).await.unwrap();
            }
            "queue_progress_coalesced" => {
                let mut jobs = h.queue().work(WorkOptions::new("worker-1"));
                let job = first_job(&mut jobs).await;
                drop(jobs);
                call(job.progress(json!({"pct": 40}))).await.unwrap();
                h.seams().advance(Duration::from_secs(30));
                call(job.progress(json!({"pct": 70}))).await.unwrap();
                h.wait_done().await;
            }
            "queue_claim_exhausted"
            | "queue_wait_idle"
            | "queue_wait_changed"
            | "queue_wait_unavailable"
            | "queue_wait_due"
            | "queue_wait_due_past"
            | "queue_wait_reset" => {
                h.until_done(h.queue().work(WorkOptions::new("worker-1")))
                    .await;
            }
            "queue_wait_payment_required" => {
                let mut jobs = h.queue().work(WorkOptions::new("worker-1"));
                let item = call(jobs.next()).await.expect("an item");
                assert!(
                    matches!(item, Err(Error::QuotaExceeded { status: 402 })),
                    "{name}: {item:?}"
                );
                assert!(call(jobs.next()).await.is_none(), "{name}: work() ended");
            }
            other => panic!(
                "fixture {other} has no queue case in tests/contract_fixtures.rs: {}",
                fixture.description
            ),
        }

        let sleeps = h.seams().sleeps();
        match name {
            "queue_enqueue_archive_503" => assert_eq!(sleeps, [Duration::from_secs(1)], "{name}"),
            "queue_complete_archive_503" => assert_eq!(sleeps, [Duration::from_secs(30)], "{name}"),
            "queue_wait_unavailable" => assert_eq!(sleeps, [Duration::from_secs(2)], "{name}"),
            "queue_progress_coalesced" => {}
            _ => assert!(sleeps.is_empty(), "{name}: unexpected sleeps {sleeps:?}"),
        }
        h.finish();
    }
}
