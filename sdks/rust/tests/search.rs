//! Search retry rules (ADR-023 section 6): `index_building` waits out
//! `Retry-After`, capacity and unavailable return at once, and nothing a
//! search does reaches the circuit breaker.

use std::time::Duration;

use allsource::{
    CircuitState, ClientConfig, Error, HybridSearchParams, QueryClient, QueryEventsParams,
    SemanticSearchParams,
};
use serde_json::json;
use wiremock::{
    matchers::{method, path},
    Mock, MockServer, ResponseTemplate,
};

fn client(server: &MockServer, search_index_wait: Duration) -> QueryClient {
    let mut config = ClientConfig::new(&server.uri(), "test-key");
    config.retry.base_delay = Duration::from_millis(1);
    config.circuit_breaker_threshold = 1;
    config.search_index_wait = search_index_wait;
    QueryClient::with_config(config).unwrap()
}

fn building() -> ResponseTemplate {
    ResponseTemplate::new(503)
        .insert_header("Retry-After", "2")
        .set_body_json(json!({"error": "index_building", "message": "still building"}))
}

#[tokio::test]
async fn index_building_past_the_wait_returns_its_retry_after() {
    let server = MockServer::start().await;
    Mock::given(path("/api/v1/search/hybrid"))
        .respond_with(building())
        .mount(&server)
        .await;
    let client = client(&server, Duration::from_secs(1));
    let err = client
        .search_hybrid(HybridSearchParams::new("x"))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::SearchIndexBuilding { message, retry_after }
            if message == "still building" && *retry_after == Duration::from_secs(2)),
        "{err:?}"
    );
    assert_eq!(err.retry_after(), Some(Duration::from_secs(2)));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    assert_eq!(client.circuit_state(), CircuitState::Closed);
}

#[tokio::test]
async fn search_unavailable_is_not_retried() {
    let server = MockServer::start().await;
    Mock::given(path("/api/v1/search/semantic"))
        .respond_with(
            ResponseTemplate::new(503)
                .set_body_json(json!({"error": "search_unavailable", "message": "no embedder"})),
        )
        .mount(&server)
        .await;
    let client = client(&server, Duration::from_secs(30));
    let err = client
        .search_semantic(SemanticSearchParams::new("x"))
        .await
        .unwrap_err();
    assert!(matches!(&err, Error::SearchUnavailable { message } if message == "no embedder"));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    assert_eq!(client.circuit_state(), CircuitState::Closed);
}

#[tokio::test]
async fn invalid_input_carries_the_message_not_the_code() {
    let server = MockServer::start().await;
    Mock::given(path("/api/v1/search/hybrid"))
        .respond_with(
            ResponseTemplate::new(400)
                .set_body_json(json!({"error": "invalid_input", "message": "empty query"})),
        )
        .mount(&server)
        .await;
    let err = client(&server, Duration::from_secs(30))
        .search_hybrid(HybridSearchParams::new(""))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::Api { status: 400, message, .. } if message == "empty query"),
        "{err:?}"
    );
}

#[tokio::test]
async fn a_failing_search_never_opens_the_breaker_for_other_calls() {
    let server = MockServer::start().await;
    Mock::given(path("/api/v1/search/hybrid"))
        .respond_with(ResponseTemplate::new(502).set_body_json(json!({"error": "bad_gateway"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/events/query"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"events": [], "count": 0})))
        .mount(&server)
        .await;
    let client = client(&server, Duration::from_secs(30));
    let err = client
        .search_hybrid(HybridSearchParams::new("x"))
        .await
        .unwrap_err();
    assert!(err.is_server_error(), "{err:?}");
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 4, "one send and max_retries (3) resends");
    assert_eq!(client.circuit_state(), CircuitState::Closed);
    client.query_events(QueryEventsParams::new()).await.unwrap();
}

#[tokio::test]
async fn semantic_sends_only_set_parameters_and_no_tenant() {
    let server = MockServer::start().await;
    Mock::given(path("/api/v1/search/semantic"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results": [], "count": 0})))
        .mount(&server)
        .await;
    let result = client(&server, Duration::from_secs(30))
        .search_semantic(SemanticSearchParams::new("late payment"))
        .await
        .unwrap();
    assert!(result.hits.is_empty() && !result.partial && result.mode.is_none());
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests[0].url.query(), Some("query=late+payment"));
}
