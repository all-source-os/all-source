use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};

use seo_evidence::{
    config, drift, fanout,
    ledger::{Entry, Evidence, Ledger},
    sources::{Source, bing, crux, ga4, gsc, psi, render},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "kebab-case")]
enum Format {
    Json,
    Markdown,
}

#[derive(Parser)]
#[command(
    name = "seo-evidence",
    about = "Collect SEO and AI-search evidence into a state-tagged ledger"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Report which sources are configured, without calling any of them.
    Doctor {
        #[arg(long, value_enum, default_value = "markdown")]
        format: Format,
        /// Exit 2 when any source is still awaiting setup. Use this in CI once
        /// a source is expected to be configured, so a revoked credential
        /// fails the run instead of quietly producing a thinner report.
        #[arg(long)]
        strict: bool,
    },
    /// Query every configured source and write the ledger.
    Collect {
        #[arg(long, value_enum)]
        source: Vec<Source>,
        #[arg(long, value_enum, default_value = "json")]
        format: Format,
        /// Lookback for the time-series sources.
        #[arg(long, default_value_t = 28)]
        window_days: i64,
        #[arg(long)]
        out: Option<String>,
    },
    /// Compare two ledgers and exit 2 if a source stopped answering.
    Drift {
        #[arg(long)]
        before: String,
        #[arg(long)]
        after: String,
    },
    /// Audit every host in a manifest, each in its own process; resumable.
    Fanout {
        #[arg(long, default_value = "tooling/seo-evidence/sites.json")]
        manifest: PathBuf,
        #[arg(long, default_value = ".seo-cache/fanout")]
        out_dir: PathBuf,
        /// Concurrent headless runs. Hosts that need no run do not take a slot.
        #[arg(long, default_value_t = 3)]
        jobs: usize,
        /// Paid treg spend allowed per indexable host.
        #[arg(long, default_value_t = 0.25)]
        treg_budget_usd: f64,
        /// Passed to `claude --max-budget-usd` per host.
        #[arg(long, default_value_t = 1.0)]
        claude_budget_usd: f64,
        /// Wall clock per host. Capped so one invocation stays under 5 minutes.
        #[arg(long, default_value_t = 240)]
        deadline_secs: u64,
        /// Probe only; skip the headless runs.
        #[arg(long)]
        no_agent: bool,
    },
    /// Roll every summary in `out_dir` into one Markdown matrix.
    Matrix {
        #[arg(long, default_value = "tooling/seo-evidence/sites.json")]
        manifest: PathBuf,
        #[arg(long, default_value = ".seo-cache/fanout")]
        out_dir: PathBuf,
        #[arg(long)]
        report: Option<PathBuf>,
    },
}

const MAX_DEADLINE_SECS: u64 = 270;

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Doctor { format, strict } => doctor(format, strict),
        Command::Collect {
            source,
            format,
            window_days,
            out,
        } => collect(source, format, window_days, out).await,
        Command::Drift { before, after } => run_drift(&before, &after),
        Command::Fanout {
            manifest,
            out_dir,
            jobs,
            treg_budget_usd,
            claude_budget_usd,
            deadline_secs,
            no_agent,
        } => {
            run_fanout(
                &manifest,
                &out_dir,
                jobs,
                treg_budget_usd,
                claude_budget_usd,
                Duration::from_secs(deadline_secs.min(MAX_DEADLINE_SECS)),
                no_agent,
            )
            .await
        }
        Command::Matrix {
            manifest,
            out_dir,
            report,
        } => run_matrix(&manifest, &out_dir, report.as_deref()),
    }
}

fn doctor(format: Format, strict: bool) -> Result<()> {
    let entries: Vec<Entry> = Source::ALL
        .iter()
        .map(|source| {
            let missing = config::missing(source.keys());
            let evidence = if missing.is_empty() {
                Evidence::observed(serde_json::json!({
                    "configured": true,
                    "requires_credentials": !source.keys().is_empty(),
                }))
            } else {
                Evidence::setup_required(
                    missing,
                    format!("set the listed variables for {}", source.label()),
                    config::RUNBOOK,
                )
            };
            Entry {
                source: format!("doctor.{source:?}").to_lowercase(),
                measures: source.label().to_owned(),
                evidence,
            }
        })
        .collect();

    let ledger = Ledger::new(config::site_url(), entries);
    emit(&ledger, format)?;

    if strict && ledger.coverage.setup_required > 0 {
        std::process::exit(2);
    }
    Ok(())
}

async fn collect(
    requested: Vec<Source>,
    format: Format,
    window_days: i64,
    out: Option<String>,
) -> Result<()> {
    let selected: Vec<Source> = if requested.is_empty() {
        Source::ALL.to_vec()
    } else {
        requested
    };

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .user_agent("allsource-seo-evidence/0.1")
        .build()
        .context("building the HTTP client failed")?;

    let site = config::site_url();
    let pages = config::default_pages();
    let profile_dir = std::env::temp_dir().join("seo-evidence-chrome");

    let mut entries = Vec::new();
    for source in selected {
        let produced = match source {
            Source::Gsc => gsc::collect(&client, window_days).await,
            Source::Ga4 => ga4::collect(&client, window_days).await,
            Source::Psi => psi::collect(&client, &pages).await,
            Source::Crux => crux::collect(&client, site.trim_end_matches('/')).await,
            Source::Bing => bing::collect(&client, &site).await,
            Source::Render => render::collect(&pages, &profile_dir.to_string_lossy()).await,
        };
        entries.extend(produced?);
    }

    let ledger = Ledger::new(&site, entries);
    if let Some(path) = out {
        std::fs::write(&path, serde_json::to_string_pretty(&ledger)?)
            .with_context(|| format!("writing the ledger to {path} failed"))?;
        eprintln!(
            "wrote {path}: {} observed, {} awaiting setup, {} failed",
            ledger.coverage.observed, ledger.coverage.setup_required, ledger.coverage.failed
        );
    }
    emit(&ledger, format)?;

    // A source that was configured and then refused is a broken pipeline, and
    // the caller must be able to tell that from a source nobody set up yet.
    if ledger.coverage.failed > 0 {
        std::process::exit(2);
    }
    Ok(())
}

fn run_drift(before: &str, after: &str) -> Result<()> {
    let before_json =
        std::fs::read_to_string(before).with_context(|| format!("reading {before} failed"))?;
    let after_json =
        std::fs::read_to_string(after).with_context(|| format!("reading {after} failed"))?;
    let result = drift::compare(&before_json, &after_json)?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    if result.has_regressions() {
        std::process::exit(2);
    }
    Ok(())
}

fn emit(ledger: &Ledger, format: Format) -> Result<()> {
    match format {
        Format::Json => println!("{}", serde_json::to_string_pretty(ledger)?),
        Format::Markdown => println!("{}", ledger.to_markdown()),
    }
    Ok(())
}

async fn treg_balance_micro() -> Option<i64> {
    let output = tokio::time::timeout(
        Duration::from_secs(20),
        tokio::process::Command::new("treg")
            .args(["balance", "--json", "--limit", "1"])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    value.get("balance_micro")?.as_i64()
}

async fn run_fanout(
    manifest: &Path,
    out_dir: &Path,
    jobs: usize,
    treg_budget_usd: f64,
    claude_budget_usd: f64,
    deadline: Duration,
    no_agent: bool,
) -> Result<()> {
    let sites = fanout::load_manifest(manifest)?;
    std::fs::create_dir_all(out_dir)?;
    let pending = fanout::pending(&sites, out_dir);

    // Hosts needing no headless run are cheap and always go; at most `jobs`
    // headless runs start, the rest wait for the next invocation.
    let mut slots = jobs.max(1);
    let mut batch = Vec::new();
    let mut deferred = Vec::new();
    for site in pending {
        let needs_agent = !no_agent && site.expect == fanout::Expect::Indexable;
        if !needs_agent {
            batch.push((site.clone(), false));
        } else if slots > 0 {
            slots -= 1;
            batch.push((site.clone(), true));
        } else {
            deferred.push(site.domain.clone());
        }
    }
    if batch.is_empty() {
        eprintln!("every host in {} already has a complete summary", manifest.display());
        return Ok(());
    }

    let balance_path = out_dir.join("treg-balance.json");
    let mut balance: serde_json::Value = std::fs::read_to_string(&balance_path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    if balance.get("before_micro").is_none() {
        balance["before_micro"] = treg_balance_micro().await.into();
    }

    let mut tasks = tokio::task::JoinSet::new();
    for (site, needs_agent) in batch {
        let dir = fanout::site_dir(out_dir, &site.domain);
        tasks.spawn(async move {
            std::fs::create_dir_all(&dir)?;
            let mut checks = fanout::probe::run(&site, &dir).await?;
            std::fs::write(dir.join("probe.json"), serde_json::to_string_pretty(&checks)?)?;
            let agent = if needs_agent {
                match fanout::agent::run(&site, &dir, treg_budget_usd, claude_budget_usd, deadline)
                    .await
                {
                    Ok(outcome) => {
                        checks.extend(outcome.report.checks);
                        if outcome.report.treg_spend_usd > treg_budget_usd {
                            checks.push(fanout::Check::new(
                                "treg_budget_exceeded",
                                fanout::Status::Fail,
                                fanout::Severity::High,
                                format!(
                                    "spent ${:.4} against a ${treg_budget_usd:.2} cap",
                                    outcome.report.treg_spend_usd
                                ),
                                "agent.json",
                            ));
                        }
                        fanout::AgentOutcome::Completed {
                            claude_cost_usd: outcome.claude_cost_usd,
                            treg_spend_usd: outcome.report.treg_spend_usd,
                            treg_calls: outcome.report.treg_calls,
                        }
                    }
                    Err(error) => fanout::AgentOutcome::Failed {
                        reason: format!("{error:#}"),
                    },
                }
            } else {
                fanout::AgentOutcome::NotNeeded
            };
            let summary = fanout::Summary {
                domain: site.domain.clone(),
                expect: site.expect,
                captured_at: chrono::Utc::now(),
                checks,
                agent,
            };
            std::fs::write(dir.join("summary.json"), serde_json::to_string_pretty(&summary)?)?;
            anyhow::Ok(summary)
        });
    }

    let mut failed = 0;
    while let Some(joined) = tasks.join_next().await {
        match joined.context("a host task panicked")? {
            Ok(summary) if summary.is_complete() => eprintln!("{}: done", summary.domain),
            Ok(summary) => {
                failed += 1;
                if let fanout::AgentOutcome::Failed { reason } = &summary.agent {
                    eprintln!("{}: agent failed: {reason}", summary.domain);
                }
            }
            Err(error) => {
                failed += 1;
                eprintln!("probe failed: {error:#}");
            }
        }
    }

    balance["after_micro"] = treg_balance_micro().await.into();
    std::fs::write(&balance_path, serde_json::to_string_pretty(&balance)?)?;

    if !deferred.is_empty() {
        eprintln!("deferred to the next run: {}", deferred.join(", "));
    }
    if failed > 0 || !deferred.is_empty() {
        std::process::exit(2);
    }
    Ok(())
}

fn run_matrix(manifest: &Path, out_dir: &Path, report: Option<&Path>) -> Result<()> {
    let sites = fanout::load_manifest(manifest)?;
    let summaries: Vec<fanout::Summary> = sites
        .iter()
        .filter_map(|site| fanout::read_summary(out_dir, &site.domain))
        .collect();
    let missing: Vec<&str> = sites
        .iter()
        .filter(|site| !summaries.iter().any(|s| s.domain == site.domain))
        .map(|site| site.domain.as_str())
        .collect();
    let spent = std::fs::read_to_string(out_dir.join("treg-balance.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|b| Some((b["before_micro"].as_i64()? - b["after_micro"].as_i64()?) as f64 / 1e6));

    let mut markdown = fanout::matrix::render(&summaries, spent);
    if !missing.is_empty() {
        let _ = writeln!(markdown, "\nNo summary yet: {}", missing.join(", "));
    }
    match report {
        Some(path) => std::fs::write(path, &markdown)
            .with_context(|| format!("writing {} failed", path.display()))?,
        None => print!("{markdown}"),
    }
    if !missing.is_empty() {
        std::process::exit(2);
    }
    Ok(())
}
