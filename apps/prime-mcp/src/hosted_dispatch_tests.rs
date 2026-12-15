use super::*;
use std::time::Duration;
use wiremock::MockServer;

async fn mount_empty_core(server: &MockServer) {
    crate::hosted_test_core::mount_stateful_core(server).await;
}

#[allow(clippy::needless_pass_by_value)] // test helper; clarity over &Value
fn req(id: i64, method: &str, params: Value) -> Request {
    // Build a Request via JSON so we don't depend on field visibility.
    serde_json::from_value(json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    }))
    .unwrap()
}

#[tokio::test]
async fn initialize_returns_server_info() {
    let server = MockServer::start().await;
    let hosted = HostedPrime::connect(server.uri(), None, 8, Duration::from_mins(1));
    let r = req(1, "initialize", json!({}));
    let resp = handle_request_hosted(&hosted, "tenant-a", None, &r)
        .await
        .unwrap();
    let v = serde_json::to_value(&resp).unwrap();
    assert_eq!(v["result"]["serverInfo"]["name"], "allsource-prime");
}

#[tokio::test]
async fn initialize_negotiates_protocol_version() {
    let server = MockServer::start().await;
    let hosted = HostedPrime::connect(server.uri(), None, 8, Duration::from_mins(1));
    for (asked, answered) in [
        (json!({"protocolVersion": "2025-11-25"}), "2025-11-25"),
        (json!({"protocolVersion": "2024-11-05"}), "2024-11-05"),
        (json!({"protocolVersion": "1999-01-01"}), "2025-11-25"),
        (json!({}), "2025-11-25"),
    ] {
        let resp = handle_request_hosted(&hosted, "tenant-a", None, &req(1, "initialize", asked))
            .await
            .unwrap();
        let v = serde_json::to_value(&resp).unwrap();
        assert_eq!(v["result"]["protocolVersion"], answered);
    }
}

#[tokio::test]
async fn notifications_initialized_has_no_reply() {
    let server = MockServer::start().await;
    let hosted = HostedPrime::connect(server.uri(), None, 8, Duration::from_mins(1));
    let r = req(0, "notifications/initialized", json!({}));
    assert!(
        handle_request_hosted(&hosted, "tenant-a", None, &r)
            .await
            .is_none()
    );
}

#[tokio::test]
async fn add_node_then_search_round_trips_with_tenant() {
    let server = MockServer::start().await;
    mount_empty_core(&server).await;
    let hosted = HostedPrime::connect(server.uri(), None, 8, Duration::from_mins(1));

    let add = req(
        1,
        "tools/call",
        json!({ "name": "prime_add_node", "arguments": { "type": "contact", "properties": { "name": "Alice" } } }),
    );
    let resp = handle_request_hosted(&hosted, "tenant-a", None, &add)
        .await
        .unwrap();
    let v = serde_json::to_value(&resp).unwrap();
    assert_ne!(
        v["result"]["isError"],
        json!(true),
        "add_node should succeed"
    );

    let search = req(
        2,
        "tools/call",
        json!({ "name": "prime_search", "arguments": { "type": "contact" } }),
    );
    let resp = handle_request_hosted(&hosted, "tenant-a", None, &search)
        .await
        .unwrap();
    let v = serde_json::to_value(&resp).unwrap();
    let text = v["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("Alice"),
        "search should return the added node; got {text}"
    );
}

#[tokio::test]
async fn render_view_returns_complete_escaped_html_for_the_authenticated_tenant() {
    let server = MockServer::start().await;
    mount_empty_core(&server).await;
    let hosted = HostedPrime::connect(server.uri(), None, 8, Duration::from_mins(1));
    for (tenant, name, company) in [
        ("tenant-a", "Alice <script>", "WolvenTech"),
        ("tenant-a", "Bob", "Other"),
        ("tenant-b", "Carol", "WolvenTech"),
    ] {
        let add = req(
            1,
            "tools/call",
            json!({
                "name": "prime_add_node",
                "arguments": {"type": "contact", "properties": {"name": name, "company": company}}
            }),
        );
        let result = handle_request_hosted(&hosted, tenant, None, &add)
            .await
            .unwrap();
        assert_ne!(
            serde_json::to_value(result).unwrap()["result"]["isError"],
            true
        );
    }
    let render = req(
        2,
        "tools/call",
        json!({
            "name": "prime_render_view",
            "arguments": {
                "node_type": "contact",
                "title": "WolvenTech leads",
                "columns": [{"path": "/name", "label": "Recruiter"}],
                "where": [{"path": "/company", "op": "equals", "values": ["wolventech"]}]
            }
        }),
    );
    let result = handle_request_hosted(&hosted, "tenant-a", None, &render)
        .await
        .unwrap();
    let result = &serde_json::to_value(result).unwrap()["result"];
    assert_eq!(result["structuredContent"]["row_count"], 1);
    let resource = &result["content"][1]["resource"];
    assert_eq!(resource["mimeType"], "text/html");
    let html = resource["text"].as_str().unwrap();
    assert!(html.starts_with("<!doctype html>") && html.ends_with("</html>"));
    assert!(html.contains("Alice &lt;script&gt;"));
    for excluded in ["<script>", "Bob", "Carol"] {
        assert!(!html.contains(excluded), "{excluded} leaked into dataset");
    }
    let app = req(
        3,
        "resources/read",
        json!({"uri": crate::dataset_view::APP_URI}),
    );
    let result = handle_request_hosted(&hosted, "tenant-a", None, &app)
        .await
        .unwrap();
    let result = &serde_json::to_value(result).unwrap()["result"]["contents"][0];
    assert_eq!(result["mimeType"], "text/html;profile=mcp-app");
    assert!(
        result["text"]
            .as_str()
            .unwrap()
            .contains("ui/notifications/tool-result")
    );
}

#[tokio::test]
async fn an_unadvertised_tool_is_refused_without_crashing() {
    let server = MockServer::start().await;
    let hosted = HostedPrime::connect(server.uri(), None, 8, Duration::from_mins(1));
    let r = req(
        1,
        "tools/call",
        json!({ "name": "prime_index", "arguments": {} }),
    );
    let resp = handle_request_hosted(&hosted, "tenant-a", None, &r)
        .await
        .unwrap();
    let v = serde_json::to_value(&resp).unwrap();
    assert_eq!(v["result"]["isError"], json!(true));
    let text = v["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("is not served by the hosted backend"));
}

#[test]
fn hosted_schemas_leave_out_the_time_axes_hosted_does_not_read() {
    let Value::Array(defs) = hosted_tool_definitions() else {
        panic!("tools/list is not an array");
    };
    let names: Vec<&str> = defs.iter().filter_map(|t| t["name"].as_str()).collect();
    for tool in [
        "prime_add_node",
        "prime_update_node",
        "prime_neighbors",
        "prime_recall",
    ] {
        assert!(names.contains(&tool), "{tool} not advertised");
    }
    for t in &defs {
        for arg in UNSERVED_TIME_ARGS {
            assert!(
                t["inputSchema"]["properties"].get(arg).is_none(),
                "{} advertises {arg}",
                t["name"]
            );
        }
    }
}

#[tokio::test]
async fn hound_read_tools_over_shared_hosted_graph() {
    let server = MockServer::start().await;
    mount_empty_core(&server).await; // stateful fake Core
    let hosted = HostedPrime::connect(server.uri(), None, 8, Duration::from_mins(1));
    let t = "team-a";
    let _ = hosted.stats(t).await; // warm the tenant so writes apply to the cache

    let _f = hosted
        .add_node(t, "file", json!({ "path": "a.rs", "domain": "code" }))
        .await
        .unwrap();
    let a = hosted
        .add_node(
            t,
            "function",
            json!({ "name": "alpha", "file": "a.rs", "domain": "code" }),
        )
        .await
        .unwrap();
    let b = hosted
        .add_node(
            t,
            "function",
            json!({ "name": "beta", "file": "a.rs", "domain": "code" }),
        )
        .await
        .unwrap();
    hosted
        .add_edge_weighted(
            t,
            &format!("node:function:{}", a.as_str()),
            &format!("node:function:{}", b.as_str()),
            "calls",
            0.6,
            None,
        )
        .await
        .unwrap();

    let rep = call_hound_report_hosted(&hosted, t, &json!({})).await;
    let text = rep["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("\"node_count\": 3"), "report: {text}");

    let imp = call_hound_impact_hosted(&hosted, t, &json!({ "target": "beta" })).await;
    let text = imp["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("alpha"),
        "impact should surface caller alpha: {text}"
    );

    let pri = call_hound_pr_impact_hosted(&hosted, t, &json!({ "files": ["a.rs"] })).await;
    let text = pri["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("review_queue"), "pr_impact: {text}");
}
