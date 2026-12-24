//! Supersession: a newer node replacing older ones.
//!
//! A `supersedes` edge runs from the replacement to the node it replaces
//! (new → old). Recall drops a node once a visible node supersedes it and
//! scores the replacement at least as high as what it replaced, so a newer
//! fact is not outvoted by many older copies of the one it corrects.
//!
//! Kept out of `facade.rs` so the embedded facade, the hosted per-tenant
//! bundle and the time-travelled read share one resolution rule.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    hash::BuildHasher,
};

use super::types::{Node, ScoredNode};

/// Relation of an edge from a replacement node to the node it replaces.
pub const SUPERSEDES: &str = "supersedes";

/// Map from a node to the nodes that supersede it, over some slice of the
/// graph. Built either from every `supersedes` edge (the time-travelled read)
/// or by walking incoming edges out from the recalled nodes (the live read).
#[derive(Debug, Default)]
pub struct SupersedeIndex {
    by_old: HashMap<String, Vec<String>>,
}

impl SupersedeIndex {
    /// Index `(source, target)` pairs of `supersedes` edges.
    pub fn from_edges<'a>(edges: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        let mut by_old: HashMap<String, Vec<String>> = HashMap::new();
        for (source, target) in edges {
            if source == target {
                continue;
            }
            let entry = by_old.entry(target.to_string()).or_default();
            if !entry.iter().any(|s| s == source) {
                entry.push(source.to_string());
            }
        }
        Self { by_old }
    }

    /// Index the supersession chains reachable from `starts`, asking
    /// `superseders` for the sources of each node's incoming `supersedes`
    /// edges.
    pub fn walk<'a>(
        starts: impl IntoIterator<Item = &'a String>,
        superseders: impl Fn(&str) -> Vec<String>,
    ) -> Self {
        let mut by_old: HashMap<String, Vec<String>> = HashMap::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut queue: VecDeque<String> = starts.into_iter().cloned().collect();
        while let Some(id) = queue.pop_front() {
            if !seen.insert(id.clone()) {
                continue;
            }
            let sources: Vec<String> = superseders(&id).into_iter().filter(|s| *s != id).collect();
            if sources.is_empty() {
                continue;
            }
            queue.extend(sources.iter().cloned());
            by_old.insert(id, sources);
        }
        Self { by_old }
    }

    pub fn is_empty(&self) -> bool {
        self.by_old.is_empty()
    }

    /// Every node that supersedes one of `starts`, directly or down a chain.
    /// The caller resolves these to decide which are visible.
    pub fn reachable<'a>(&self, starts: impl IntoIterator<Item = &'a String>) -> HashSet<String> {
        let mut out: HashSet<String> = HashSet::new();
        let mut queue: VecDeque<&str> = starts.into_iter().map(String::as_str).collect();
        while let Some(id) = queue.pop_front() {
            for source in self.by_old.get(id).into_iter().flatten() {
                if out.insert(source.clone()) {
                    queue.push_back(source);
                }
            }
        }
        out
    }

    /// The current nodes replacing `id`: the ends of its supersession chains
    /// that no visible node supersedes in turn. Empty when no visible node
    /// supersedes `id`, or when every chain loops back without an end, in
    /// which case nothing in the loop is replaced.
    pub fn heads(&self, id: &str, visible: &dyn Fn(&str) -> bool) -> Vec<String> {
        let visible_superseders = |n: &str| -> Vec<&String> {
            self.by_old
                .get(n)
                .into_iter()
                .flatten()
                .filter(|s| visible(s))
                .collect()
        };
        let mut heads = Vec::new();
        let mut seen: HashSet<&str> = HashSet::from([id]);
        let mut stack: Vec<&str> = visible_superseders(id)
            .into_iter()
            .map(String::as_str)
            .collect();
        while let Some(n) = stack.pop() {
            if !seen.insert(n) {
                continue;
            }
            let next = visible_superseders(n);
            if next.is_empty() {
                heads.push(n.to_string());
            } else {
                stack.extend(next.into_iter().map(String::as_str));
            }
        }
        heads.sort();
        heads
    }
}

/// Replace superseded nodes in a recall's candidate set with their current
/// replacements.
///
/// `visible` holds every node the caller may return, keyed by entity id: the
/// superseders reachable from `scored`, already filtered by tenant and type.
/// A replacement that was not a candidate is pulled in with the replaced
/// node's score, depth and components; one that was keeps the higher score.
/// Replaced nodes are removed unless `include_superseded`, in which case they
/// stay and name their replacements in `superseded_by`.
pub fn resolve<S: BuildHasher, V: BuildHasher>(
    scored: &mut HashMap<String, ScoredNode, S>,
    index: &SupersedeIndex,
    visible: &HashMap<String, Node, V>,
    include_superseded: bool,
) {
    if index.is_empty() {
        return;
    }
    let is_visible = |id: &str| visible.contains_key(id);
    let mut ids: Vec<String> = scored.keys().cloned().collect();
    ids.sort();
    let replaced: Vec<(String, Vec<String>)> = ids
        .into_iter()
        .filter_map(|id| {
            let heads = index.heads(&id, &is_visible);
            (!heads.is_empty()).then_some((id, heads))
        })
        .collect();

    for (old, heads) in &replaced {
        let Some(old_node) = scored.get(old).cloned() else {
            continue;
        };
        for head in heads {
            let Some(node) = visible.get(head) else {
                continue;
            };
            let entry = scored.entry(head.clone()).or_insert_with(|| ScoredNode {
                node: node.clone(),
                score: old_node.score,
                depth: old_node.depth,
                components: old_node.components.clone(),
                supersedes: Vec::new(),
                superseded_by: Vec::new(),
            });
            if old_node.score > entry.score {
                entry.score = old_node.score;
                entry.components = old_node.components.clone();
            }
            entry.depth = entry.depth.min(old_node.depth);
            if !entry.supersedes.contains(old) {
                entry.supersedes.push(old.clone());
            }
        }
        if let Some(entry) = scored.get_mut(old) {
            entry.superseded_by = heads.clone();
        }
    }

    if !include_superseded {
        for (old, _) in &replaced {
            scored.remove(old);
        }
    }
}
