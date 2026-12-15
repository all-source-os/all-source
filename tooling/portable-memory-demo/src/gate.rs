//! The only door from the internet to the demo memory.
//!
//! Prime in embedded HTTP mode leaves its REST routes open and guards only
//! `/mcp` with a key. Consumer connector screens (ChatGPT, Gemini, Grok) take a
//! URL plus OAuth or nothing, so they cannot send that key. The gate forwards
//! `POST /m/<secret>/mcp` to Prime's `/mcp` with the key added and answers
//! every other path with 404, so the tunnel never exposes REST.

use axum::{
    Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use std::sync::Arc;

struct Gate {
    secret: String,
    upstream: String,
    key: String,
    http: reqwest::Client,
}

pub fn router(secret: String, upstream: String, key: String) -> Router {
    let state = Arc::new(Gate {
        secret,
        upstream: format!("{upstream}/mcp"),
        key,
        http: reqwest::Client::new(),
    });
    Router::new()
        .route("/m/{secret}/mcp", post(forward).fallback(log_unmatched))
        .fallback(log_unmatched)
        .with_state(state)
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

async fn forward(
    State(gate): State<Arc<Gate>>,
    Path(secret): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !same(&secret, &gate.secret) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut req = gate
        .http
        .post(&gate.upstream)
        .bearer_auth(&gate.key)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.clone());
    if let Some(accept) = headers.get(header::ACCEPT) {
        req = req.header(header::ACCEPT, accept);
    }
    if let Some(sid) = headers.get("mcp-session-id") {
        req = req.header("mcp-session-id", sid);
    }
    let client = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-")
        .to_string();
    let call = rpc_summary(&body);
    match req.send().await {
        Ok(resp) => {
            let status =
                StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            let h = |n: &str| {
                headers
                    .get(n)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("-")
                    .to_string()
            };
            eprintln!(
                "gate {} {call} client={client:?} accept={:?} ctype={:?} mcp-proto={:?} session={:?} -> ctype={:?}",
                status.as_u16(),
                h("accept"),
                h("content-type"),
                h("mcp-protocol-version"),
                h("mcp-session-id"),
                resp.headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("-"),
            );
            let mut out = HeaderMap::new();
            for name in [header::CONTENT_TYPE.as_str(), "mcp-session-id"] {
                if let Some(v) = resp.headers().get(name)
                    && let Ok(v) = header::HeaderValue::from_bytes(v.as_bytes())
                {
                    out.insert(header::HeaderName::from_static(name), v);
                }
            }
            if call.starts_with("initialize") && !out.contains_key("mcp-session-id") {
                out.insert(
                    header::HeaderName::from_static("mcp-session-id"),
                    header::HeaderValue::from_str(&session_id())
                        .unwrap_or(header::HeaderValue::from_static("prime")),
                );
            }
            let bytes = resp.bytes().await.unwrap_or_default();
            if call.starts_with("initialize") {
                eprintln!("gate   request  {}", String::from_utf8_lossy(&body));
                eprintln!("gate   response {}", String::from_utf8_lossy(&bytes));
            }
            (status, out, bytes).into_response()
        }
        Err(e) => {
            eprintln!("gate 502 {call} client={client:?} upstream={e}");
            StatusCode::BAD_GATEWAY.into_response()
        }
    }
}

fn session_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!("prime-{nanos:x}")
}

/// `method` and, for `tools/call`, the tool name; never the arguments.
fn rpc_summary(body: &[u8]) -> String {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) else {
        return "non-json".into();
    };
    let method = v["method"].as_str().unwrap_or("-");
    match v["params"]["name"].as_str() {
        Some(tool) if method == "tools/call" => format!("{method} {tool}"),
        _ => format!(
            "{method} proto={}",
            v["params"]["protocolVersion"].as_str().unwrap_or("-")
        ),
    }
}

/// Logs requests the router does not match, so a client probing other paths
/// (OAuth discovery, SSE GET) shows up in the log as well.
pub async fn log_unmatched(req: axum::extract::Request) -> StatusCode {
    let path = req.uri().path();
    let shown = if path.starts_with("/m/") {
        "/m/<secret-or-other>"
    } else {
        path
    };
    let accept = req
        .headers()
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-");
    // A GET on the MCP path asks for a server-sent event stream, which this
    // server does not offer; the spec answer is 405.
    let status = if path.ends_with("/mcp") {
        StatusCode::METHOD_NOT_ALLOWED
    } else {
        StatusCode::NOT_FOUND
    };
    eprintln!(
        "gate {} {} {shown} accept={accept:?}",
        status.as_u16(),
        req.method()
    );
    status
}
