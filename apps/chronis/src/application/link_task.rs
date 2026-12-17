use crate::domain::{
    error::ChronError,
    link::{self, LinkRule, LinkTarget},
    repository::TaskRepository,
    task::{Link, LinkKind},
};

/// Validates `raw` (ADR-024 §8), infers the kind when `kind` is `None`, and
/// writes `task.link.added`. `path_exists` answers for a repo-relative path.
pub async fn add_link(
    repo: &impl TaskRepository,
    id: &str,
    raw: &str,
    kind: Option<LinkKind>,
    agent_id: &str,
    path_exists: impl Fn(&str) -> bool,
) -> Result<Link, ChronError> {
    repo.get_task(id)?;
    let target = LinkTarget::parse(raw).map_err(|rule| link::invalid(raw, rule))?;
    if target.is_path() && !path_exists(target.as_str()) {
        return Err(link::invalid(raw, LinkRule::Missing));
    }
    let kind = kind.unwrap_or_else(|| target.inferred_kind());
    if let LinkKind::Other(raw_kind) = kind {
        return Err(link::invalid(raw, LinkRule::UnknownKind(raw_kind)));
    }
    repo.add_link(id, target.as_str(), &kind, agent_id).await?;
    Ok(Link {
        target: target.as_str().to_string(),
        kind,
    })
}

/// Writes `task.link.removed` for a target the record holds, matched as given
/// or in its validated form.
pub async fn remove_link(
    repo: &impl TaskRepository,
    id: &str,
    raw: &str,
    agent_id: &str,
) -> Result<(), ChronError> {
    let task = repo.get_task(id)?;
    let canonical = LinkTarget::parse(raw).ok();
    let held = task
        .links
        .iter()
        .find(|l| l.target == raw || canonical.as_ref().is_some_and(|c| l.target == c.as_str()));
    let Some(held) = held else {
        return Err(ChronError::LinkNotFound {
            id: id.to_string(),
            target: link::quoted(raw),
        });
    };
    repo.remove_link(id, &held.target, agent_id).await
}
