//! Search Console through the treg CLI, not the treg MCP: the CLI login and
//! the MCP key are separate credentials, and the MCP one expiring left a whole
//! run without Search Console data while the CLI still worked.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::{Duration as Days, Utc};

use super::{Check, Severity, Site, Status};
use crate::pct;

/// Search Console data lags about two days, so the window ends there.
fn window() -> (String, String) {
    let end = Utc::now().date_naive() - Days::days(2);
    let start = end - Days::days(27);
    (start.to_string(), end.to_string())
}

async fn query(tool: &str, property: &str, body: &serde_json::Value) -> Result<serde_json::Value> {
    let path = format!(
        "/webmasters/v3/sites/{}/searchAnalytics/query",
        pct::encode(property)
    );
    let output = tokio::time::timeout(
        Duration::from_secs(60),
        tokio::process::Command::new("treg")
            .args(["call", tool, &path, "--method", "POST", "--data"])
            .arg(body.to_string())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .context("treg call exceeded 60s")?
    .context("spawning treg failed")?;
    let value: serde_json::Value = serde_json::from_slice(&output.stdout)
        .with_context(|| format!("treg returned no JSON (exit {})", output.status))?;
    if !output.status.success() || value.get("error").is_some() || value.get("detail").is_some() {
        bail!("{value}");
    }
    Ok(value)
}

fn rows(value: &serde_json::Value) -> &[serde_json::Value] {
    value["rows"].as_array().map_or(&[], Vec::as_slice)
}

/// Pulls 28-day totals and top 10 pages and queries into `raw/gsc-*.json`.
pub async fn run(site: &Site, raw_dir: &Path) -> Vec<Check> {
    let (Some(property), Some(tool)) = (site.gsc_property.as_deref(), site.gsc_tool.as_deref())
    else {
        return vec![Check::new(
            "gsc",
            Status::SetupRequired,
            Severity::High,
            "manifest names no gsc_property and gsc_tool for this host",
            "sites.json",
        )];
    };
    let (start, end) = window();
    let source = |name: &str| format!("raw/gsc-{name}.json");
    let mut checks = Vec::new();

    let totals_body = serde_json::json!({"startDate": start, "endDate": end});
    match query(tool, property, &totals_body).await {
        Ok(value) => {
            let _ = std::fs::write(raw_dir.join("gsc-totals.json"), value.to_string());
            let row = rows(&value).first().cloned().unwrap_or_default();
            checks.push(Check::new(
                "gsc-28d-totals",
                if row.is_null() {
                    Status::Warn
                } else {
                    Status::Pass
                },
                Severity::Info,
                format!(
                    "{start}..{end}: {} clicks, {} impressions, position {:.1}",
                    row["clicks"],
                    row["impressions"],
                    row["position"].as_f64().unwrap_or(0.0)
                ),
                source("totals"),
            ));
        }
        Err(error) => {
            checks.push(Check::new(
                "gsc-28d-totals",
                Status::SetupRequired,
                Severity::High,
                format!("treg tool {tool} refused property {property}: {error:#}"),
                format!("treg call {tool}"),
            ));
            return checks;
        }
    }

    for dimension in ["page", "query"] {
        let body = serde_json::json!({
            "startDate": start, "endDate": end, "dimensions": [dimension], "rowLimit": 10
        });
        match query(tool, property, &body).await {
            Ok(value) => {
                let _ = std::fs::write(
                    raw_dir.join(format!("gsc-top-{dimension}.json")),
                    value.to_string(),
                );
            }
            Err(error) => checks.push(Check::new(
                &format!("gsc-top-{dimension}"),
                Status::SetupRequired,
                Severity::Medium,
                format!("{error:#}"),
                format!("treg call {tool}"),
            )),
        }
    }
    checks
}
