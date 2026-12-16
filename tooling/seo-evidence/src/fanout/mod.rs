//! Audits several hosts in one run without sharing a context between them.
//!
//! Each host gets a deterministic HTTP probe (this crate, no model) and, only
//! when the host is meant to rank, one headless `claude -p` run that reads the
//! probe's saved output. The run's result is accepted only after it parses
//! against [`AgentReport`]; `summary.json` is written by this crate, never by
//! the model, so its presence means the host finished.

pub mod agent;
pub mod gsc;
pub mod matrix;
pub mod probe;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// What a host is for. Decides which findings are defects: a `noindex` on the
/// marketing site is critical, the same header on the admin app is the point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Expect {
    Indexable,
    Redirect,
    Private,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Site {
    pub domain: String,
    pub expect: Expect,
    #[serde(default)]
    pub gsc_property: Option<String>,
    /// The treg tool holding a Search Console connection with access to
    /// `gsc_property`. Named because a team can hold several, and treg
    /// refuses an unnamed call when more than one matches.
    #[serde(default)]
    pub gsc_tool: Option<String>,
    /// Required for `redirect`: the URL the host must permanently redirect to.
    #[serde(default)]
    pub redirect_to: Option<String>,
    /// Paths probed besides `/`, for `indexable` hosts.
    #[serde(default)]
    pub pages: Vec<String>,
}

impl Site {
    pub fn origin(&self) -> String {
        format!("https://{}", self.domain)
    }
}

pub fn load_manifest(path: &Path) -> Result<Vec<Site>> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("reading manifest {} failed", path.display()))?;
    let sites: Vec<Site> = serde_json::from_str(&raw)
        .with_context(|| format!("manifest {} does not parse", path.display()))?;
    if sites.is_empty() {
        bail!("manifest {} lists no sites", path.display());
    }
    for site in &sites {
        if site.expect == Expect::Redirect && site.redirect_to.is_none() {
            bail!("{}: expect=redirect needs redirect_to", site.domain);
        }
    }
    let mut domains: Vec<&str> = sites.iter().map(|s| s.domain.as_str()).collect();
    domains.sort_unstable();
    if domains.windows(2).any(|pair| pair[0] == pair[1]) {
        bail!("manifest {} lists a domain twice", path.display());
    }
    Ok(sites)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Critical,
    High,
    Medium,
    Low,
    Info,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pass,
    Fail,
    Warn,
    /// A credential or connection is absent; carries no measurement.
    SetupRequired,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Check {
    pub id: String,
    pub status: Status,
    pub severity: Severity,
    /// What was observed. Required non-empty for anything but a pass.
    pub evidence: String,
    /// The saved file, URL or treg call id the evidence came from.
    pub source: String,
}

impl Check {
    pub fn new(
        id: &str,
        status: Status,
        severity: Severity,
        evidence: impl Into<String>,
        source: impl Into<String>,
    ) -> Self {
        Self {
            id: id.to_owned(),
            status,
            severity,
            evidence: evidence.into(),
            source: source.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TregCall {
    pub call_id: String,
    pub tool: String,
    pub usd: f64,
}

/// The file the headless run must write. Anything that fails to parse into
/// this, or fails [`AgentReport::validate`], is a failed run.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentReport {
    pub domain: String,
    pub checks: Vec<Check>,
    pub treg_spend_usd: f64,
    #[serde(default)]
    pub treg_calls: Vec<TregCall>,
}

impl AgentReport {
    pub fn validate(&self, domain: &str) -> Result<()> {
        if self.domain != domain {
            bail!("report is for {}, expected {domain}", self.domain);
        }
        if self.checks.is_empty() {
            bail!("report has no checks");
        }
        if let Some(bare) = self
            .checks
            .iter()
            .find(|c| c.status != Status::Pass && c.evidence.trim().is_empty())
        {
            bail!("check {} is not a pass and carries no evidence", bare.id);
        }
        let summed: f64 = self.treg_calls.iter().map(|c| c.usd).sum();
        if (summed - self.treg_spend_usd).abs() > 0.0001 {
            bail!(
                "treg_spend_usd {} does not equal the sum of treg_calls {summed}",
                self.treg_spend_usd
            );
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AgentOutcome {
    /// The host is not meant to rank; the probe covers it.
    NotNeeded,
    Completed {
        claude_cost_usd: Option<f64>,
        treg_spend_usd: f64,
        treg_calls: Vec<TregCall>,
    },
    Failed {
        reason: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Summary {
    pub domain: String,
    pub expect: Expect,
    pub captured_at: chrono::DateTime<chrono::Utc>,
    pub checks: Vec<Check>,
    pub agent: AgentOutcome,
}

impl Summary {
    /// A summary whose agent failed is kept for the record but re-run on resume.
    pub fn is_complete(&self) -> bool {
        !matches!(self.agent, AgentOutcome::Failed { .. })
    }
}

pub fn site_dir(out_dir: &Path, domain: &str) -> PathBuf {
    out_dir.join(domain)
}

pub fn read_summary(out_dir: &Path, domain: &str) -> Option<Summary> {
    let raw = std::fs::read_to_string(site_dir(out_dir, domain).join("summary.json")).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Sites still owed a run: no summary, an unparseable one, or a failed agent.
pub fn pending<'a>(sites: &'a [Site], out_dir: &Path) -> Vec<&'a Site> {
    sites
        .iter()
        .filter(|site| !read_summary(out_dir, &site.domain).is_some_and(|s| s.is_complete()))
        .collect()
}
