use super::*;
use crate::infrastructure::search::QueryEmbedder;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use wiremock::{
    Mock, MockServer, Request, Respond, ResponseTemplate,
    matchers::{method, path},
};

/// Answers one valid embedding per input, in order.
struct EchoEmbeddings;

impl Respond for EchoEmbeddings {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        let n = body["input"].as_array().unwrap().len();
        ResponseTemplate::new(200).set_body_json(embeddings(n, 0.5))
    }
}

fn embeddings(n: usize, value: f64) -> serde_json::Value {
    serde_json::json!({
        "data": (0..n)
            .map(|i| serde_json::json!({ "embedding": vec![value; EMBEDDING_DIMENSIONS], "index": i }))
            .collect::<Vec<_>>()
    })
}

fn config(server: &MockServer) -> RemoteEmbedConfig {
    RemoteEmbedConfig::new(&format!("{}/v1/embeddings", server.uri()), None, None).unwrap()
}

async fn inputs_sent(server: &MockServer) -> Vec<Vec<String>> {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| {
            let body: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
            body["input"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s.as_str().unwrap().to_string())
                .collect()
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn sends_at_most_32_inputs_per_request_in_order() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(EchoEmbeddings)
        .mount(&server)
        .await;
    let embedder = RemoteEmbedder::new(config(&server)).unwrap();
    let texts: Vec<String> = (0..70).map(|i| format!("event {i}")).collect();
    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();

    let out = embedder.embed_many_async(&refs).await.unwrap();

    assert_eq!(out.len(), 70);
    let sent = inputs_sent(&server).await;
    assert_eq!(
        sent.iter().map(Vec::len).collect::<Vec<_>>(),
        vec![32, 32, 6]
    );
    assert_eq!(sent.concat(), texts);
}

#[tokio::test(flavor = "multi_thread")]
async fn cuts_each_input_to_8192_chars_on_a_char_boundary() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(EchoEmbeddings)
        .mount(&server)
        .await;
    let embedder = RemoteEmbedder::new(config(&server)).unwrap();
    let long = "é".repeat(10_000);

    embedder.embed_many_async(&[&long, "short"]).await.unwrap();

    let sent = inputs_sent(&server).await;
    assert_eq!(sent[0][0].chars().count(), MAX_INPUT_CHARS);
    assert_eq!(sent[0][1], "short");
}

#[test]
fn embedding_must_be_384_finite_values() {
    assert!(valid_embedding(&[0.1; EMBEDDING_DIMENSIONS]));
    assert!(!valid_embedding(&[0.1; EMBEDDING_DIMENSIONS - 1]));
    assert!(!valid_embedding(&[0.1; EMBEDDING_DIMENSIONS + 1]));
    let mut nan = vec![0.1; EMBEDDING_DIMENSIONS];
    nan[7] = f32::NAN;
    assert!(!valid_embedding(&nan));
    let mut inf = vec![0.1; EMBEDDING_DIMENSIONS];
    inf[0] = f32::INFINITY;
    assert!(!valid_embedding(&inf));
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_length_embedding_is_rejected_as_a_strike() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{ "embedding": vec![0.5; 383], "index": 0 }]
        })))
        .mount(&server)
        .await;
    let embedder = RemoteEmbedder::new(config(&server)).unwrap();

    let err = embedder.embed_many_async(&["x"]).await.unwrap_err();

    assert_eq!(EmbedFailure::classify(&err), EmbedFailure::Rejected);
}

#[tokio::test(flavor = "multi_thread")]
async fn non_finite_embedding_is_rejected_as_a_strike() {
    let server = MockServer::start().await;
    // 1e39 overflows f32 to infinity.
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(embeddings(1, 1e39)))
        .mount(&server)
        .await;
    let embedder = RemoteEmbedder::new(config(&server)).unwrap();

    let err = embedder.embed_many_async(&["x"]).await.unwrap_err();

    assert_eq!(EmbedFailure::classify(&err), EmbedFailure::Rejected);
}

#[tokio::test(flavor = "multi_thread")]
async fn redirect_is_not_followed() {
    let elsewhere = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(EchoEmbeddings)
        .mount(&elsewhere)
        .await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(307)
                .insert_header("location", format!("{}/v1/embeddings", elsewhere.uri())),
        )
        .mount(&server)
        .await;
    let embedder = RemoteEmbedder::new(config(&server)).unwrap();

    let err = embedder
        .embed_many_async(&["tenant text"])
        .await
        .unwrap_err();

    assert_eq!(EmbedFailure::classify(&err), EmbedFailure::Outage);
    assert!(elsewhere.received_requests().await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn proxy_env_is_ignored() {
    let proxy = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(EchoEmbeddings)
        .mount(&proxy)
        .await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(EchoEmbeddings)
        .mount(&server)
        .await;

    // The crate forbids unsafe, so the proxy env is set on a child run of this
    // test binary rather than with `set_var`.
    let child_test = format!(
        "{}::proxy_env_child",
        module_path!().split_once("::").unwrap().1
    );
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &child_test, "--test-threads=1"])
        .env(PROXY_CHILD_ENV, format!("{}/v1/embeddings", server.uri()))
        .env("HTTP_PROXY", proxy.uri())
        .env("http_proxy", proxy.uri())
        .env("ALL_PROXY", proxy.uri())
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .status()
        .unwrap();

    assert!(status.success());
    assert!(proxy.received_requests().await.unwrap().is_empty());
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

const PROXY_CHILD_ENV: &str = "ALLSOURCE_TEST_PROXY_CHILD_ENDPOINT";

/// Does nothing unless run by `proxy_env_is_ignored` with proxy env set.
#[tokio::test(flavor = "multi_thread")]
async fn proxy_env_child() {
    let Ok(endpoint) = std::env::var(PROXY_CHILD_ENV) else {
        return;
    };
    let config = RemoteEmbedConfig::new(&endpoint, None, None).unwrap();
    RemoteEmbedder::new(config)
        .unwrap()
        .embed_many_async(&["tenant text"])
        .await
        .unwrap();
}

#[test]
fn only_private_hosts_pass_the_host_check() {
    let check = |endpoint: &str, allowed: Option<&str>| {
        RemoteEmbedConfig::new(endpoint, None, allowed)
            .unwrap()
            .host_is_private()
    };
    assert!(check(
        "http://allsource-embed.internal:8080/v1/embeddings",
        None
    ));
    assert!(check("http://127.0.0.1:8080/v1/embeddings", None));
    assert!(check("http://[::1]:8080/v1/embeddings", None));
    assert!(check("http://localhost:8080/v1/embeddings", None));
    assert!(check(
        "http://embed.example.com/v1/embeddings",
        Some("other.example.com, embed.example.com")
    ));

    assert!(!check("https://api.openai.com/v1/embeddings", None));
    assert!(!check("http://allsource-embed.internal.evil.com/v1", None));
    assert!(!check("http://10.0.0.5:8080/v1/embeddings", None));
    assert!(!check(
        "http://embed.example.com/v1/embeddings",
        Some("example.com")
    ));
    assert!(RemoteEmbedConfig::new("file:///etc/passwd", None, None).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn non_private_host_is_never_installed_or_called() {
    let installed = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&installed);
    let config =
        RemoteEmbedConfig::new("https://api.openai.com/v1/embeddings", None, None).unwrap();

    let ok = install(config, Duration::from_millis(10), move |_| {
        flag.store(true, Ordering::SeqCst);
    })
    .await;

    assert!(!ok);
    assert!(!installed.load(Ordering::SeqCst));
}

#[tokio::test(flavor = "multi_thread")]
async fn install_retries_the_probe_until_the_service_answers() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(EchoEmbeddings)
        .with_priority(2)
        .mount(&server)
        .await;
    let installed = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&installed);

    let ok = tokio::time::timeout(
        Duration::from_secs(5),
        install(config(&server), Duration::from_millis(20), move |_| {
            flag.store(true, Ordering::SeqCst);
        }),
    )
    .await
    .unwrap();

    assert!(ok);
    assert!(installed.load(Ordering::SeqCst));
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn server_error_is_an_outage_that_pauses_without_a_strike() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(502))
        .mount(&server)
        .await;
    let embedder = RemoteEmbedder::new(config(&server)).unwrap();
    let err = embedder.embed_many_async(&["x"]).await.unwrap_err();
    let failure = EmbedFailure::classify(&err);
    assert_eq!(failure, EmbedFailure::Outage);

    let mut ledger = StrikeLedger::default();
    let event = Uuid::new_v4();
    let now = Instant::now();
    for _ in 0..5 {
        assert_eq!(
            ledger.record_failure(event, "t1", failure, now),
            StrikeOutcome::Retry
        );
    }
    assert_eq!(ledger.strikes(event), 0);
    assert_eq!(ledger.skipped("t1"), 0);
    assert!(ledger.is_paused(now));
    assert!(ledger.is_paused(now + OUTAGE_PAUSE.saturating_sub(Duration::from_millis(1))));
    assert!(!ledger.is_paused(now + OUTAGE_PAUSE));
}

#[tokio::test(flavor = "multi_thread")]
async fn timeout_is_an_outage() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(embeddings(1, 0.5))
                .set_delay(REQUEST_TIMEOUT + Duration::from_secs(5)),
        )
        .mount(&server)
        .await;
    let embedder = RemoteEmbedder::new(config(&server)).unwrap();

    let started = Instant::now();
    let err = embedder.embed_many_async(&["x"]).await.unwrap_err();

    assert_eq!(EmbedFailure::classify(&err), EmbedFailure::Outage);
    assert!(started.elapsed() < REQUEST_TIMEOUT + Duration::from_secs(2));
}

#[tokio::test(flavor = "multi_thread")]
async fn refused_input_strikes_and_third_strike_skips() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(422))
        .mount(&server)
        .await;
    let embedder = RemoteEmbedder::new(config(&server)).unwrap();
    let err = embedder.embed_many_async(&["x"]).await.unwrap_err();
    let failure = EmbedFailure::classify(&err);
    assert_eq!(failure, EmbedFailure::Rejected);

    let mut ledger = StrikeLedger::default();
    let event = Uuid::new_v4();
    let now = Instant::now();
    assert_eq!(
        ledger.record_failure(event, "t1", failure, now),
        StrikeOutcome::Retry
    );
    assert_eq!(
        ledger.record_failure(event, "t1", failure, now),
        StrikeOutcome::Retry
    );
    assert_eq!(ledger.strikes(event), 2);
    assert_eq!(
        ledger.record_failure(event, "t1", failure, now),
        StrikeOutcome::Skipped
    );
    assert_eq!(ledger.skipped("t1"), 1);
    assert_eq!(ledger.skipped("t2"), 0);
    assert!(!ledger.is_paused(now));
}

#[test]
fn success_clears_strikes() {
    let mut ledger = StrikeLedger::default();
    let event = Uuid::new_v4();
    let now = Instant::now();
    ledger.record_failure(event, "t1", EmbedFailure::Rejected, now);
    ledger.record_success(event);
    assert_eq!(ledger.strikes(event), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn sync_embed_runs_from_spawn_blocking() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(EchoEmbeddings)
        .mount(&server)
        .await;
    let embedder: Arc<dyn QueryEmbedder> = Arc::new(RemoteEmbedder::new(config(&server)).unwrap());

    let (one, many) = tokio::task::spawn_blocking(move || {
        (embedder.embed("query"), embedder.embed_many(&["a", "b"]))
    })
    .await
    .unwrap();

    assert_eq!(one.unwrap().len(), EMBEDDING_DIMENSIONS);
    assert_eq!(many.unwrap().len(), 2);
}

#[test]
fn default_embed_many_loops_over_embed() {
    struct Lengths;
    impl QueryEmbedder for Lengths {
        fn embed(&self, text: &str) -> crate::error::Result<Vec<f32>> {
            Ok(vec![text.len() as f32])
        }
    }
    assert_eq!(
        Lengths.embed_many(&["a", "abc"]).unwrap(),
        vec![vec![1.0], vec![3.0]]
    );
}
