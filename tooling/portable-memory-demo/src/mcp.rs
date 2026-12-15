//! Minimal MCP-over-HTTP client for Prime's `/mcp` endpoint.

use serde_json::{Value, json};

pub struct Client {
    http: reqwest::Client,
    url: String,
    key: String,
}

impl Client {
    pub fn new(base: &str, key: &str) -> Self {
        Self {
            http: reqwest::Client::new(),
            url: format!("{base}/mcp"),
            key: key.to_string(),
        }
    }

    /// Calls a Prime tool and returns its parsed JSON result.
    pub async fn call(&self, tool: &str, arguments: Value) -> Result<Value, String> {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                          "params": {"name": tool, "arguments": arguments}});
        let resp: Value = self
            .http
            .post(&self.url)
            .bearer_auth(&self.key)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("{tool}: {e}"))?
            .json()
            .await
            .map_err(|e| format!("{tool}: {e}"))?;
        if let Some(err) = resp.get("error") {
            return Err(format!("{tool}: {err}"));
        }
        let text = resp["result"]["content"][0]["text"]
            .as_str()
            .ok_or_else(|| format!("{tool}: no text content in {resp}"))?;
        if resp["result"]["isError"].as_bool() == Some(true) {
            return Err(format!("{tool}: {text}"));
        }
        serde_json::from_str(text).map_err(|e| format!("{tool}: {e}: {text}"))
    }
}
