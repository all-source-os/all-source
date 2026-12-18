//! The roadmap tab (ADR-024 §9): the `cn roadmap` fold as HTML.

use std::fmt::Write as _;

use axum::{
    extract::{Query, State},
    response::Html,
};
use serde::Deserialize;

use super::{
    error::AppError,
    html::{html_escape, url_segment},
};
use crate::{
    application::roadmap::{RoadmapNode, RoadmapTree, roadmap},
    domain::{link::LinkTarget, task::Link},
    presentation::{
        roadmap::{kind, placement, reasons},
        shared::status_css_class,
        web::state::AppState,
    },
};

#[derive(Debug, Deserialize)]
pub struct RoadmapQuery {
    goal: Option<String>,
}

pub async fn partial_roadmap(
    State(state): State<AppState>,
    Query(query): Query<RoadmapQuery>,
) -> Result<Html<String>, AppError> {
    let tree = roadmap(state.repo.as_ref(), query.goal.as_deref())?;
    Ok(Html(roadmap_html(&tree)))
}

pub fn roadmap_html(tree: &RoadmapTree) -> String {
    let mut out = String::new();
    if tree.goals.is_empty() {
        out.push_str("<p class=\"empty-state\">No goals</p>\n");
    }
    for goal in &tree.goals {
        node_html(goal, None, &mut out);
    }
    if !tree.unanchored.is_empty() {
        out.push_str("<div class=\"tree-section\">Unanchored</div>\n");
        for u in &tree.unanchored {
            node_html(&u.node, Some(&reasons(u)), &mut out);
        }
    }
    out
}

fn node_html(node: &RoadmapNode, reason: Option<&str>, out: &mut String) {
    let t = &node.task;
    let detail = format!(
        "hx-get=\"/partials/task-detail/{}\" hx-target=\"#detail-pane\" hx-swap=\"innerHTML\"",
        url_segment(&t.id)
    );
    let inner = node_inner(node, reason);
    if node.children.is_empty() {
        let _ = writeln!(
            out,
            "<div class=\"tree-leaf roadmap-leaf\" data-status=\"{}\" {detail}>{inner}</div>",
            t.status
        );
        return;
    }
    // preventDefault keeps a click on the chip from toggling the <details>.
    let _ = write!(
        out,
        "<details class=\"tree-epic\" open data-status=\"{}\">\n<summary class=\"tree-summary\">{inner}\
         <span class=\"roadmap-chip roadmap-open\" onclick=\"event.preventDefault()\" {detail}>details</span>\
         </summary>\n<div class=\"tree-children\">\n",
        t.status
    );
    for child in &node.children {
        node_html(child, None, out);
    }
    out.push_str("</div>\n</details>\n");
}

fn chip(out: &mut String, class: &str, text: &str) {
    let _ = write!(
        out,
        " <span class=\"roadmap-chip {class}\">{}</span>",
        html_escape(text)
    );
}

fn node_inner(node: &RoadmapNode, reason: Option<&str>) -> String {
    let t = &node.task;
    let k = html_escape(&kind(t));
    let mut s = format!(
        "<span class=\"tree-meta\"><span class=\"tree-id\">{}</span><span class=\"type-badge type-{k}\">{k}</span></span>\
         <span class=\"tree-body\"><span class=\"tree-title\">{}</span> <span class=\"{}\">{}</span>",
        html_escape(&t.id),
        html_escape(&t.title),
        status_css_class(t.status),
        t.status,
    );
    if let Some(c) = t.confidence {
        chip(&mut s, "", &c.to_string());
    }
    if let Some(p) = placement(t) {
        chip(&mut s, if p == "placed" { "roadmap-placed" } else { "" }, p);
    }
    if let Some(ref holder) = t.claimed_by {
        let _ = write!(
            s,
            " <span class=\"card-claimed\">@{}</span>",
            html_escape(holder)
        );
    }
    if node.stale == Some(true) {
        s.push_str(" <span class=\"stale-badge\">stale</span>");
    }
    if !t.links.is_empty() {
        let n = t.links.len();
        chip(
            &mut s,
            "",
            &format!("{n} link{}", if n == 1 { "" } else { "s" }),
        );
        s.push_str(" <span class=\"roadmap-links\">");
        for link in &t.links {
            s.push_str(&link_html(link));
        }
        s.push_str("</span>");
    }
    if let Some(r) = reason {
        chip(&mut s, "roadmap-reason", r);
    }
    s.push_str("</span>");
    if node.total > 0 {
        let class = if node.done == node.total {
            "rollup-complete"
        } else {
            "rollup-partial"
        };
        let _ = write!(
            s,
            "<span class=\"rollup {class}\">{}/{}</span>",
            node.done, node.total
        );
    }
    s
}

/// An anchor only for a target that passes the §8 URL check now; anything else is text.
fn link_html(link: &Link) -> String {
    let kind = html_escape(&link.kind.to_string());
    match LinkTarget::parse(&link.target) {
        Ok(LinkTarget::Url(url)) => {
            let url = html_escape(&url);
            format!(
                "<span>{kind}: <a href=\"{url}\" rel=\"noopener noreferrer\" target=\"_blank\">{url}</a></span>"
            )
        }
        _ => format!(
            "<span>{kind}: <span class=\"roadmap-link-text\">{}</span></span>",
            html_escape(&link.target)
        ),
    }
}
