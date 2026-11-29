use std::fmt::Write;

use allsource_core::prime::Node;
use serde::Deserialize;
use serde_json::{Value, json};

pub const TOOL: &str = "prime_render_view";
pub const APP_URI: &str = "ui://prime/dataset.html";
const MIME: &str = "text/html";
const APP_MIME: &str = "text/html;profile=mcp-app";
const DATASET_URI: &str = "prime://rendered-view/dataset.html";
const MAX_HTML_BYTES: usize = 2 * 1024 * 1024;
const STYLE: &str = "html{color-scheme:light dark;font:15px system-ui}body{margin:0}main{padding:1rem}h1{font-size:1.45rem;margin:0}p{margin:.5rem 0 1rem}.table{overflow:auto;max-height:32rem}table{width:100%;border-collapse:collapse;text-align:left}th,td{padding:.55rem .7rem;border-bottom:1px solid GrayText;vertical-align:top;white-space:pre-wrap;overflow-wrap:anywhere}th{position:sticky;top:0;background:Canvas}code{font-size:.85em}";

pub fn definition() -> Value {
    let pointer = json!({
        "type": "string", "pattern": "^/", "maxLength": 256,
        "description": "JSON pointer into node properties, e.g. /company or /interaction/summary."
    });
    json!({
        "name": TOOL,
        "description": "Render every matching Prime node as a complete HTML table in one call. Set the node type, columns and optional filters. Choose JSON pointers into that type's properties. Every row includes its Prime node ID for provenance.",
        "inputSchema": {
            "type": "object", "additionalProperties": false,
            "required": ["node_type", "title", "columns"],
            "properties": {
                "node_type": {"type": "string", "minLength": 1, "maxLength": 128},
                "title": {"type": "string", "minLength": 1, "maxLength": 160},
                "columns": {"type": "array", "minItems": 1, "maxItems": 12, "items": {
                    "type": "object", "additionalProperties": false, "required": ["path", "label"],
                    "properties": {"path": pointer, "label": {"type": "string", "minLength": 1, "maxLength": 80}}
                }},
                "where": {"type": "array", "maxItems": 12, "description": "AND between clauses, OR between values within a clause.", "items": {
                    "type": "object", "additionalProperties": false, "required": ["path", "op", "values"],
                    "properties": {
                        "path": pointer, "op": {"enum": ["equals", "contains"]},
                        "values": {"type": "array", "minItems": 1, "maxItems": 12, "items": {
                            "type": "string", "minLength": 1, "maxLength": 256
                        }}
                    }
                }}
            }
        },
        "annotations": {"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false},
        "_meta": {"ui": {"resourceUri": APP_URI}}
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct View {
    node_type: String,
    title: String,
    columns: Vec<Column>,
    #[serde(default, rename = "where")]
    filters: Vec<Filter>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Column {
    path: String,
    label: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Filter {
    path: String,
    op: Operator,
    values: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Operator {
    Equals,
    Contains,
}

impl View {
    pub fn parse(args: &Value) -> Result<Self, Value> {
        let mut view: Self = serde_json::from_value(args.clone()).map_err(|_| {
            error("Supply node_type, title and columns. Use where for optional filters.")
        })?;
        if !valid(&view.node_type, 128)
            || !valid(&view.title, 160)
            || !(1..=12).contains(&view.columns.len())
            || view.filters.len() > 12
            || view
                .columns
                .iter()
                .any(|column| !valid_pointer(&column.path) || !valid(&column.label, 80))
            || view.filters.iter().any(|filter| {
                !valid_pointer(&filter.path)
                    || !(1..=12).contains(&filter.values.len())
                    || filter.values.iter().any(|value| !valid(value, 256))
            })
        {
            return Err(error(
                "Check the column and filter limits. Use JSON pointers starting with / for property paths.",
            ));
        }
        for filter in &mut view.filters {
            for value in &mut filter.values {
                *value = value.to_lowercase();
            }
        }
        Ok(view)
    }

    pub fn node_type(&self) -> &str {
        &self.node_type
    }

    pub fn render(&self, mut nodes: Vec<Node>) -> Value {
        nodes.retain(|node| {
            self.filters
                .iter()
                .all(|filter| filter.matches(&node.properties))
        });
        nodes.sort_unstable_by(|left, right| {
            right
                .updated_at
                .cmp(&left.updated_at)
                .then_with(|| left.id.0.cmp(&right.id.0))
        });
        let count = nodes.len();
        let title = escape(&self.title);
        let mut html = format!(
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>{title}</title><style>{STYLE}</style></head><body><main><h1>{title}</h1>"
        );
        if nodes.is_empty() {
            html.push_str("<p>No Prime records match this view.</p>");
        } else {
            let _ = write!(
                html,
                "<p>{count} matching Prime {}</p>",
                if count == 1 { "record" } else { "records" }
            );
            html.push_str("<div class=\"table\" role=\"region\" aria-label=\"Matching records\" tabindex=\"0\"><table><thead><tr>");
            for column in &self.columns {
                let _ = write!(html, "<th scope=\"col\">{}</th>", escape(&column.label));
            }
            html.push_str("<th scope=\"col\">Prime node ID</th></tr></thead><tbody>");
            for node in nodes {
                html.push_str("<tr>");
                for column in &self.columns {
                    let value = node
                        .properties
                        .pointer(&column.path)
                        .map(display)
                        .unwrap_or_default();
                    if value.len() > MAX_HTML_BYTES.saturating_sub(html.len()) {
                        return too_large();
                    }
                    let _ = write!(html, "<td>{}</td>", escape(&value));
                    if html.len() > MAX_HTML_BYTES {
                        return too_large();
                    }
                }
                let _ = write!(html, "<td><code>{}</code></td></tr>", escape(&node.id.0));
                if html.len() > MAX_HTML_BYTES {
                    return too_large();
                }
            }
            html.push_str("</tbody></table></div>");
        }
        html.push_str("</main></body></html>");
        if html.len() > MAX_HTML_BYTES {
            return too_large();
        }
        let bytes = html.len();
        json!({
            "content": [
                {"type": "text", "text": format!("Rendered {count} matching Prime records as HTML ({bytes} bytes).")},
                {"type": "resource", "annotations": {"audience": ["user"]}, "resource": {
                    "uri": DATASET_URI, "mimeType": MIME, "text": html
                }}
            ],
            "structuredContent": {"row_count": count, "html_bytes": bytes}
        })
    }
}

impl Filter {
    fn matches(&self, properties: &Value) -> bool {
        properties
            .pointer(&self.path)
            .is_some_and(|value| match value {
                Value::Array(items) => items.iter().any(|item| self.matches_scalar(item)),
                scalar => self.matches_scalar(scalar),
            })
    }

    fn matches_scalar(&self, value: &Value) -> bool {
        scalar(value).is_some_and(|text| {
            let text = text.to_lowercase();
            self.values.iter().any(|term| match self.op {
                Operator::Equals => text == *term,
                Operator::Contains => text.contains(term),
            })
        })
    }
}

fn valid(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.chars().count() <= max
}

fn valid_pointer(pointer: &str) -> bool {
    pointer.starts_with('/') && valid(pointer, 256)
}

fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(_) | Value::Bool(_) => Some(value.to_string()),
        _ => None,
    }
}

fn display(value: &Value) -> String {
    match value {
        Value::Array(items) => items
            .iter()
            .filter_map(scalar)
            .collect::<Vec<_>>()
            .join(", "),
        single => scalar(single).unwrap_or_default(),
    }
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn error(message: &str) -> Value {
    json!({"isError": true, "content": [{"type": "text", "text": message}]})
}

fn too_large() -> Value {
    error("This view exceeds 2 MiB. Narrow the filters or choose fewer columns and run it again.")
}

pub fn is_app_request(params: Option<&Value>) -> bool {
    params.and_then(|params| params["uri"].as_str()) == Some(APP_URI)
}

pub fn app_resource() -> Value {
    json!({"contents": [{
        "uri": APP_URI,
        "mimeType": APP_MIME,
        "text": include_str!("dataset_view_app.html").replace("/* DATASET_STYLE */", STYLE)
    }]})
}
