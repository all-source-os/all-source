//! Cross-site roll-up: every non-pass check, most severe first.

use std::fmt::Write as _;

use super::{AgentOutcome, Status, Summary};

pub fn render(summaries: &[Summary], treg_spent_usd: Option<f64>) -> String {
    let mut out = String::from("| Host | Expect | Fail | Warn | Setup required | Agent |\n");
    out.push_str("|---|---|---|---|---|---|\n");
    for summary in summaries {
        let count = |status| summary.checks.iter().filter(|c| c.status == status).count();
        let agent = match &summary.agent {
            AgentOutcome::NotNeeded => "not needed".to_owned(),
            AgentOutcome::Completed {
                claude_cost_usd,
                treg_spend_usd,
                ..
            } => format!(
                "claude ${:.2}, treg ${treg_spend_usd:.2}",
                claude_cost_usd.unwrap_or(0.0)
            ),
            AgentOutcome::Failed { reason } => format!("failed: {reason}"),
        };
        let _ = writeln!(
            out,
            "| {} | {:?} | {} | {} | {} | {agent} |",
            summary.domain,
            summary.expect,
            count(Status::Fail),
            count(Status::Warn),
            count(Status::SetupRequired),
        );
    }
    if let Some(spent) = treg_spent_usd {
        let _ = writeln!(out, "\ntreg balance moved by ${spent:.4} over the run.");
    }

    let mut findings: Vec<_> = summaries
        .iter()
        .flat_map(|s| s.checks.iter().map(move |c| (s.domain.as_str(), c)))
        .filter(|(_, c)| c.status != Status::Pass)
        .collect();
    findings.sort_by(|a, b| {
        a.1.severity
            .cmp(&b.1.severity)
            .then(a.0.cmp(b.0))
            .then(a.1.id.cmp(&b.1.id))
    });

    out.push_str("\n## Findings, most severe first\n\n");
    if findings.is_empty() {
        out.push_str("None.\n");
        return out;
    }
    out.push_str("| Severity | Status | Host | Check | Evidence | Source |\n");
    out.push_str("|---|---|---|---|---|---|\n");
    for (domain, check) in findings {
        let _ = writeln!(
            out,
            "| {:?} | {:?} | {domain} | `{}` | {} | `{}` |",
            check.severity,
            check.status,
            check.id,
            check.evidence.replace('|', "\\|").replace('\n', " "),
            check.source,
        );
    }
    out
}
