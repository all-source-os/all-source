//! One headless `claude -p` run per indexable host.
//!
//! The child runs in its own process group so the deadline kills the MCP
//! servers it starts too; killing only the `claude` pid would reparent them
//! to PID 1.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};

use super::{AgentReport, Site};

/// `mcp__treg` admits every treg tool; Bash is limited to `curl` so the run
/// can re-fetch a page but cannot run anything else on this machine.
pub const ALLOWED_TOOLS: &[&str] = &[
    "Read",
    "Glob",
    "Grep",
    "Write",
    "Skill",
    "mcp__treg",
    "Bash(curl:*)",
];

pub fn prompt(site: &Site, treg_budget_usd: f64) -> String {
    let gsc = site.gsc_property.as_deref().unwrap_or("none registered");
    format!(
        r#"Audit https://{domain} for SEO. Non-interactive run: never ask a question, never wait for input.

Working directory holds this host's evidence:
- probe.json: deterministic checks already done (status, noindex, robots.txt, sitemap, canonical, Search Console totals). Do not repeat them.
- raw/: every fetched response, headers first then body. raw/gsc-totals.json, raw/gsc-top-page.json and raw/gsc-top-query.json hold 28 days of Search Console data for property {gsc}, when probe.json says they were pulled.

Do:
1. Load the claude-seo skill. Review raw/page.*.html for on-page and structured-data defects: title, meta description, headings, JSON-LD validity, internal links, AI-search citability.
2. Read the raw/gsc-*.json files. Flag top pages with high impressions and low CTR, top queries the page titles do not match, and top pages missing from raw/sitemap.xml. Do not fetch Search Console yourself; if the files are absent, say so in report.md and add nothing.
3. treg budget: ${treg_budget_usd:.2} total for this host. Pass max_cost_usd on every paid call. Stop paid calls when the budget is reached. Record every treg call with its call_id and actual cost.
4. Never invent a number. A value you did not observe is setup_required, not a guess.

Write exactly two files in the working directory:
- report.md: findings for a human, evidence first.
- agent.json, this shape and nothing else:
{{"domain":"{domain}","checks":[{{"id":"<kebab-id>","status":"pass|fail|warn|setup_required","severity":"critical|high|medium|low|info","evidence":"<what you observed>","source":"<raw file, URL or treg call_id>"}}],"treg_spend_usd":0.0,"treg_calls":[{{"call_id":"...","tool":"...","usd":0.0}}]}}
treg_spend_usd must equal the sum of treg_calls[].usd. Every non-pass check needs evidence."#,
        domain = site.domain,
    )
}

pub struct Outcome {
    pub report: AgentReport,
    pub claude_cost_usd: Option<f64>,
}

/// Spawns the run in `site_dir`, kills its process group at `deadline`, and
/// parses `agent.json`.
pub async fn run(
    site: &Site,
    site_dir: &Path,
    treg_budget_usd: f64,
    claude_budget_usd: f64,
    deadline: Duration,
) -> Result<Outcome> {
    let mut command = tokio::process::Command::new("claude");
    command
        .arg("-p")
        .arg(prompt(site, treg_budget_usd))
        .arg("--output-format")
        .arg("json")
        .arg("--max-budget-usd")
        .arg(format!("{claude_budget_usd:.2}"))
        .arg("--allowedTools")
        .args(ALLOWED_TOOLS)
        .current_dir(site_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    let child = command.spawn().context("spawning claude failed")?;
    let pgid = child.id();

    let Ok(waited) = tokio::time::timeout(deadline, child.wait_with_output()).await else {
        if let Some(pgid) = pgid {
            let _ = std::process::Command::new("kill")
                .args(["-KILL", &format!("-{pgid}")])
                .status();
        }
        bail!("claude exceeded the {}s deadline", deadline.as_secs());
    };
    let output = waited.context("waiting on claude failed")?;
    std::fs::write(site_dir.join("claude-run.json"), &output.stdout)?;
    std::fs::write(site_dir.join("claude-run.stderr.txt"), &output.stderr)?;

    let run: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_default();
    let claude_cost_usd = run.get("total_cost_usd").and_then(serde_json::Value::as_f64);
    if !output.status.success() || run.get("is_error") == Some(&serde_json::Value::Bool(true)) {
        bail!(
            "claude exited {} ({})",
            output.status,
            run.get("subtype").and_then(|s| s.as_str()).unwrap_or("no result")
        );
    }

    let raw = std::fs::read_to_string(site_dir.join("agent.json"))
        .context("the run wrote no agent.json")?;
    let report: AgentReport = serde_json::from_str(&raw).context("agent.json does not parse")?;
    report.validate(&site.domain)?;
    if std::fs::metadata(site_dir.join("report.md")).map_or(0, |m| m.len()) == 0 {
        bail!("the run wrote no report.md");
    }
    Ok(Outcome {
        report,
        claude_cost_usd,
    })
}
