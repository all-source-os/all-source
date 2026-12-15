//! `verify`: the use case's acceptance checks, read from the store itself and
//! from the answers each app gave (saved as text under `transcripts/`).

use crate::mcp;
use serde_json::{Value, json};
use std::path::Path;

/// (provider, words that identify it in an author/source field)
const PROVIDERS: [(&str, &[&str]); 4] = [
    ("claude", &["claude", "anthropic"]),
    ("chatgpt", &["chatgpt", "openai", "gpt"]),
    ("gemini", &["gemini", "google"]),
    ("grok", &["grok", "xai"]),
];

struct Node {
    entity_id: String,
    text: String,
    authors: Vec<&'static str>,
    first_seen: String,
}

struct Check {
    name: String,
    pass: bool,
    evidence: String,
}

fn check(name: &str, pass: bool, evidence: impl Into<String>) -> Check {
    Check {
        name: name.into(),
        pass,
        evidence: evidence.into(),
    }
}

fn authors_in(text: &str) -> Vec<&'static str> {
    let lower = text.to_lowercase();
    PROVIDERS
        .iter()
        .filter(|(_, words)| words.iter().any(|w| lower.contains(w)))
        .map(|(p, _)| *p)
        .collect()
}

fn mentions_any(text: &str, words: &[&str]) -> bool {
    let lower = text.to_lowercase();
    words.iter().any(|w| lower.contains(w))
}

async fn load_nodes(prime: &mcp::Client, base: &str) -> Result<Vec<Node>, String> {
    let graph: Value = reqwest::get(format!("{base}/api/v1/prime/graph"))
        .await
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    let raw = graph["nodes"].as_array().cloned().unwrap_or_default();
    let mut nodes = Vec::new();
    for n in raw {
        let id = n["id"].as_str().unwrap_or_default();
        let ty = n["node_type"]
            .as_str()
            .or(n["type"].as_str())
            .unwrap_or("unknown");
        let entity_id = if id.starts_with("node:") {
            id.to_string()
        } else {
            format!("node:{ty}:{id}")
        };
        let history = prime
            .call("prime_history", json!({"entity_id": entity_id}))
            .await?;
        let events = history["events"].as_array().cloned().unwrap_or_default();
        let first_seen = events
            .iter()
            .filter_map(|e| e["timestamp"].as_str())
            .min()
            .unwrap_or_default()
            .to_string();
        // Authorship: the `source` assertion in the write events, or any
        // author-like property the model set itself.
        let mut who = String::new();
        for e in &events {
            for key in ["source", "assertion", "asserted_by"] {
                if let Some(v) = e["payload"].get(key) {
                    who.push_str(&v.to_string());
                }
            }
        }
        for key in [
            "author",
            "source",
            "recorded_by",
            "saved_by",
            "agent",
            "app",
            "model",
            "by",
        ] {
            if let Some(v) = n["properties"].get(key) {
                who.push_str(&v.to_string());
            }
        }
        nodes.push(Node {
            entity_id,
            text: n["properties"].to_string(),
            authors: authors_in(&who),
            first_seen,
        });
    }
    Ok(nodes)
}

fn transcript(dir: &Path, name: &str) -> Option<String> {
    std::fs::read_to_string(dir.join(name)).ok()
}

pub async fn run(state: &Path, transcripts: &Path, out: Option<&Path>) -> Result<(), String> {
    let session: Value = serde_json::from_str(
        &std::fs::read_to_string(state.join("session.json")).map_err(|e| {
            format!(
                "{}: {e} (is `up` running?)",
                state.join("session.json").display()
            )
        })?,
    )
    .map_err(|e| e.to_string())?;
    let base = session["prime_url"]
        .as_str()
        .ok_or("session.json: no prime_url")?;
    let key = session["key"].as_str().ok_or("session.json: no key")?;
    let prime = mcp::Client::new(base, key);
    let nodes = load_nodes(&prime, base).await?;

    let mut checks = Vec::new();
    let by = |p: &str| {
        nodes
            .iter()
            .filter(|n| n.authors.contains(&p))
            .collect::<Vec<_>>()
    };

    for (p, _) in PROVIDERS {
        let mine = by(p);
        checks.push(check(
            &format!("{p} wrote to the shared memory"),
            !mine.is_empty(),
            mine.iter()
                .map(|n| n.entity_id.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }

    let first = |p: &str| by(p).iter().map(|n| n.first_seen.clone()).min();
    let order: Vec<_> = PROVIDERS
        .iter()
        .filter_map(|(p, _)| first(p).map(|t| (*p, t)))
        .collect();
    let in_order = order.len() == 4 && order.windows(2).all(|w| w[0].1 <= w[1].1);
    checks.push(check(
        "writes landed Monday to Thursday order: claude, chatgpt, gemini, grok",
        in_order,
        order
            .iter()
            .map(|(p, t)| format!("{p} {t}"))
            .collect::<Vec<_>>()
            .join("; "),
    ));

    let carried = by("chatgpt")
        .iter()
        .any(|n| mentions_any(&n.text, &["frankfurt", "400"]));
    checks.push(check(
        "ChatGPT's plan carries Claude's constraint (Frankfurt or 400k)",
        carried,
        "text of nodes ChatGPT wrote",
    ));
    let reviewed = by("gemini")
        .iter()
        .any(|n| mentions_any(&n.text, &["vault", "tokeni"]));
    checks.push(check(
        "Gemini's decision answers ChatGPT's risk (vault / tokenization)",
        reviewed,
        "text of nodes Gemini wrote",
    ));

    let answers = [
        (
            "act2-chatgpt.md",
            "ChatGPT recalled Claude's decision",
            &["frankfurt"][..],
        ),
        (
            "act3-gemini.md",
            "Gemini recalled ChatGPT's risk",
            &["vault"][..],
        ),
        (
            "act4-grok.md",
            "Grok's brief names the location",
            &["frankfurt"][..],
        ),
        (
            "act4-grok.md",
            "Grok's brief names the budget cap",
            &["400"][..],
        ),
        (
            "act4-grok.md",
            "Grok's brief names Wednesday's change",
            &["tokeni"][..],
        ),
    ];
    for (file, name, words) in answers {
        let text = transcript(transcripts, file);
        checks.push(check(
            name,
            text.as_deref().is_some_and(|t| mentions_any(t, words)),
            match text {
                Some(_) => format!("{file} contains {}", words.join("|")),
                None => format!("{file} missing"),
            },
        ));
    }

    let passed = checks.iter().filter(|c| c.pass).count();
    let mut report = format!("# Verify: {passed}/{} checks pass\n\n", checks.len());
    report.push_str(&format!(
        "Store: {base}, {} nodes.\n\n| Check | Result | Evidence |\n|---|---|---|\n",
        nodes.len()
    ));
    for c in &checks {
        report.push_str(&format!(
            "| {} | {} | {} |\n",
            c.name,
            if c.pass { "PASS" } else { "FAIL" },
            c.evidence.replace('|', "/")
        ));
    }
    report.push_str("\n| Node | Authors | First write |\n|---|---|---|\n");
    for n in &nodes {
        report.push_str(&format!(
            "| `{}` | {} | {} |\n",
            n.entity_id,
            n.authors.join(", "),
            n.first_seen
        ));
    }
    print!("{report}");
    if let Some(path) = out {
        std::fs::write(path, &report).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    if passed == checks.len() {
        Ok(())
    } else {
        Err(format!("{} checks failed", checks.len() - passed))
    }
}
