use std::path::Path;

use chrono::Utc;

use crate::{
    application::{
        add_dependency, approve_task, archive_task, bet_task, claim_task, complete_task,
        create_task, edit_task,
        filter_tasks::{self, ArchivedScope, ClaimState, TaskFilter},
        get_task, link_task, list_tasks, migrate_beads, release_task, remove_dependency,
        renew_task, reparent_task, roadmap, sync_http,
    },
    domain::{
        error::ChronError,
        lifecycle::{claim_staleness, lease_expiry},
        order_key::WriterTime,
        repository::{TaskEdit, TaskRepository},
    },
    errln,
    infrastructure::{
        config::{ChronisConfig, CoreMode, SyncConfig},
        core_task_repo::CoreTaskRepository,
        prime_setup, workspace,
    },
    outln,
    presentation::{
        cli::{
            ArchiveArgs, BetCommands, Command, DepCommands, Depth, LinkCommands, OutputFormat,
            PrimeArgs, PrimeCommands, RoadmapFormat, TaskCommands,
        },
        output::{print_task_json, print_task_table, print_task_tsv},
        presence::TerminalPresence,
        roadmap as render_roadmap, toon,
    },
};

/// Prints each distinct read and fold warning the command saw, once, to stderr.
pub fn print_read_warnings(repo: &CoreTaskRepository) {
    for w in repo.take_warnings() {
        errln!("warning: {w}");
    }
    for w in repo.fold_warnings() {
        errln!("warning: {w}");
    }
}

/// Warns the caller, once per shown record, that a steal of theirs did not apply.
fn warn_lost_steals(repo: &CoreTaskRepository, shown: impl Fn(&str) -> bool) {
    let agent = crate::infrastructure::agent_id();
    for (id, holder) in repo.lost_steals(&agent) {
        if shown(&id) {
            errln!("warning: {}", ChronError::StealLost { id, holder });
        }
    }
}

/// Collect task IDs for a cascade operation: the target plus all descendants.
/// Without cascade, returns just the target ID.
fn collect_cascade_ids(
    repo: &CoreTaskRepository,
    root_id: &str,
    cascade: bool,
) -> Result<Vec<String>, ChronError> {
    if !cascade {
        return Ok(vec![root_id.to_string()]);
    }
    // The visited set is what makes this terminate. `cn task reparent` refuses
    // to write a cycle, but data written before that check existed can still
    // hold one, and an unguarded walk would spin forever on it.
    let mut ids = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut stack = vec![root_id.to_string()];
    while let Some(id) = stack.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        let children = repo.children_of(&id)?;
        for child in &children {
            stack.push(child.id.clone());
        }
        ids.push(id);
    }
    // Children first, parent last (bottom-up order)
    ids.reverse();
    Ok(ids)
}

/// Resolve which task IDs to archive based on CLI args.
fn resolve_archive_ids(
    repo: &CoreTaskRepository,
    args: &ArchiveArgs,
) -> Result<Vec<String>, ChronError> {
    use crate::domain::task::TaskStatus;

    if !args.ids.is_empty() {
        return Ok(args.ids.clone());
    }

    // Get all tasks including non-archived ones via list_tasks_all
    let all = repo.list_tasks_all(None)?;

    if args.all_done {
        return Ok(all
            .into_iter()
            .filter(|t| t.status == TaskStatus::Done && !t.archived)
            .map(|t| t.id)
            .collect());
    }

    if let Some(days) = args.done_before {
        let cutoff = Utc::now() - chrono::Duration::days(days as i64);
        return Ok(all
            .into_iter()
            .filter(|t| {
                t.status == TaskStatus::Done
                    && !t.archived
                    && t.done_at.is_some_and(|done_at| done_at < cutoff)
            })
            .map(|t| t.id)
            .collect());
    }

    Err(ChronError::Sync(
        "specify task IDs, --all-done, or --done-before".to_string(),
    ))
}

pub fn dispatch_init(args: &super::cli::InitArgs) -> Result<(), ChronError> {
    let cwd = std::env::current_dir()?;
    if let Some(ref remote_url) = args.remote {
        if args
            .signing_key
            .as_deref()
            .is_some_and(|key| key.contains("-----BEGIN"))
        {
            return Err(ChronError::Sync(
                "--signing-key takes a path; config.toml is tracked in git, \
                 so put the PEM in ALLSOURCE_CLIENT_SIGNING_KEY instead"
                    .into(),
            ));
        }
        let sync = SyncConfig {
            remote_url: Some(remote_url.clone()),
            api_key: args.api_key.clone(),
            client_id: args.client_id.clone(),
            tenant_id: args.tenant_id.clone(),
            client_kid: args.client_kid.clone(),
            signing_key_path: args.signing_key.clone(),
            audience: args.audience.clone(),
        };
        workspace::init_workspace_with_sync(&cwd, sync)
    } else {
        workspace::init_workspace(&cwd)
    }
}

/// Wire Prime MCP into Claude Code for the current project.
///
/// Runs outside the `Workspace::open` path because (a) it can operate on
/// projects that haven't run `cn init` yet, and (b) it doesn't need the
/// embedded chronis event store — Prime has its own data dir.
pub fn dispatch_prime(args: &PrimeArgs, toon_mode: bool) -> Result<(), ChronError> {
    let cwd = std::env::current_dir()?;
    match &args.subcommand {
        PrimeCommands::Setup(setup_args) => {
            let report = prime_setup::run_prime_setup(
                &cwd,
                setup_args.bin.as_deref(),
                setup_args.data_dir.as_deref(),
            )?;
            if toon_mode {
                println!(
                    "ok:prime.setup:{}:{}",
                    report.mcp_json_path.display(),
                    if report.replaced_existing {
                        "replaced"
                    } else {
                        "added"
                    }
                );
            } else {
                let verb = if report.replaced_existing {
                    "Updated"
                } else {
                    "Added"
                };
                outln!("Prime MCP wired into Claude Code.");
                outln!(
                    "  Binary:       {} ({})",
                    report.bin_path,
                    report.bin_version
                );
                outln!("  Data dir:     {}", report.data_dir.display());
                outln!(
                    "  {} `prime` entry in {}",
                    verb,
                    report.mcp_json_path.display()
                );
                outln!();
                outln!(
                    "Next: open a NEW Claude Code session in this directory. \
                     `mcp__prime__*` tools will load on session start. \
                     Try `prime_add_node` then `prime_recall` to confirm."
                );
            }
            Ok(())
        }
    }
}

#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub async fn dispatch(
    cmd: &Command,
    repo: &CoreTaskRepository,
    workspace_root: &Path,
    config: &ChronisConfig,
    toon_mode: bool,
) -> Result<(), ChronError> {
    match cmd {
        Command::Init(_) => unreachable!(),
        Command::Task(args) => match &args.subcommand {
            TaskCommands::Create(create_args) => {
                let output = create_task::create_task(
                    repo,
                    create_task::CreateTaskInput {
                        title: &create_args.title,
                        priority: &create_args.priority.to_string(),
                        blocked_by: &create_args.blocked_by,
                        task_type: create_args.task_type,
                        parent: create_args.parent.as_deref(),
                        description: create_args.description.as_deref(),
                        level: create_args.level,
                        confidence: create_args.confidence,
                        force: create_args.force,
                    },
                )
                .await?;
                if toon_mode {
                    print!(
                        "{}",
                        toon::created(
                            &output.task_type.to_string(),
                            &output.id,
                            &create_args.title
                        )
                    );
                } else {
                    outln!(
                        "Created {} {}: {}",
                        output.task_type,
                        output.id,
                        create_args.title
                    );
                }
            }
            TaskCommands::Reparent(args) => {
                let new_parent = if args.root {
                    None
                } else {
                    args.new_parent.as_deref()
                };
                let universe = repo.list_tasks_all(None)?;
                let warnings =
                    reparent_task::reparent_task(repo, &universe, &args.id, new_parent, args.force)
                        .await?;

                if toon_mode {
                    print!("{}", toon::action("reparented", &args.id));
                } else {
                    for w in &warnings {
                        outln!("warning: {w}");
                    }
                    match new_parent {
                        Some(p) => outln!("Moved task {} under {p}", args.id),
                        None => outln!("Detached task {} to standalone", args.id),
                    }
                }
            }
            TaskCommands::Edit(edit_args) => {
                // Resolve the description: `-d -` reads stdin; --append-description
                // reads the current value and appends (read-modify-write here so
                // the event still carries the full final value — the projection
                // stays a simple last-write-wins setter).
                let description = if let Some(ref d) = edit_args.description {
                    if d == "-" {
                        use std::io::Read;
                        let mut buf = String::new();
                        std::io::stdin().read_to_string(&mut buf)?;
                        Some(buf.trim_end().to_string())
                    } else {
                        Some(d.clone())
                    }
                } else if let Some(ref append) = edit_args.append_description {
                    let current = repo
                        .get_task(&edit_args.id)?
                        .description
                        .unwrap_or_default();
                    Some(if current.is_empty() {
                        append.clone()
                    } else {
                        format!("{current}\n{append}")
                    })
                } else {
                    None
                };

                let edit = TaskEdit {
                    title: edit_args.title.clone(),
                    description,
                    priority: edit_args.priority,
                    task_type: edit_args.task_type,
                    level: if edit_args.clear_level {
                        Some(None)
                    } else {
                        edit_args.level.map(Some)
                    },
                    confidence: if edit_args.clear_confidence {
                        Some(None)
                    } else {
                        edit_args.confidence.map(Some)
                    },
                };
                edit_task::edit_task(repo, &edit_args.id, edit, edit_args.force).await?;
                if toon_mode {
                    print!("{}", toon::action("edited", &edit_args.id));
                } else {
                    outln!("Edited task {}", edit_args.id);
                }
            }
        },
        Command::List(args) => {
            let archived = if args.archived {
                ArchivedScope::Only
            } else if args.all {
                ArchivedScope::All
            } else {
                ArchivedScope::Active
            };
            let claim_state = if args.claimed {
                ClaimState::Claimed
            } else if args.unclaimed {
                ClaimState::Unclaimed
            } else {
                ClaimState::Any
            };
            let filter = TaskFilter {
                statuses: args.status.clone(),
                priorities: args.priority.clone(),
                types: args.task_type.clone(),
                levels: args.level.clone(),
                confidences: args.confidence.clone(),
                claimed_by: args.claimed_by.clone(),
                claim_state,
                parent: args.parent.clone(),
                recursive: args.depth == Depth::All,
                blocked_by: args.blocked_by.clone(),
                no_blockers: args.no_blockers,
                archived,
                stale_at: args.stale.then(|| repo.now()),
            };

            // The filter resolves ancestry and blocker-done state, so it needs
            // the FULL universe (including archived + done), not a pre-filtered
            // slice. list_tasks_all(None) returns every task.
            let universe = repo.list_tasks_all(None)?;
            let tasks = filter_tasks::apply(&universe, &filter);

            // Explicit --format wins; otherwise the global --toon flag selects
            // TOON, falling back to the human table.
            let format = args.format.unwrap_or(if toon_mode {
                OutputFormat::Toon
            } else {
                OutputFormat::Table
            });
            let now = repo.now();
            match format {
                OutputFormat::Toon => print!("{}", toon::tasks_at(&tasks, now)),
                OutputFormat::Json => print_task_json(&tasks),
                OutputFormat::Tsv => print_task_tsv(&tasks),
                OutputFormat::Table => print_task_table(&tasks, now),
            }
            warn_lost_steals(repo, |id| tasks.iter().any(|t| t.id == id));
        }
        Command::Show(args) => {
            let detail = get_task::get_task(repo, &args.id).await?;
            warn_lost_steals(repo, |id| id == args.id);
            if toon_mode {
                print!("{}", toon::task_detail(&detail));
                let children = repo.children_of(&args.id)?;
                print!("{}", toon::children(&children));
                print!("{}", toon::links(&detail.task.links));
                print!("{}", toon::timeline(&detail.timeline));
            } else {
                let task = &detail.task;
                outln!("Task: {}", task.id);
                outln!("Type: {}", task.task_type);
                if let Some(ref raw) = task.task_type_raw {
                    outln!("Stored type: {raw}");
                }
                if let Some(level) = task.level {
                    outln!("Level: {level}");
                }
                if let Some(ref raw) = task.level_raw {
                    outln!("Stored level: {raw}");
                }
                if let Some(confidence) = task.confidence {
                    outln!("Confidence: {confidence}");
                }
                if let Some(ref raw) = task.confidence_raw {
                    outln!("Stored confidence: {raw}");
                }
                if task.level == Some(crate::domain::task::Level::Bet) {
                    match (&task.bet_placed_by, &task.bet_unplaced_reason) {
                        (Some(by), _) => {
                            let at = task
                                .bet_placed_at
                                .map(|at| format!(" at {}", WriterTime::from_datetime(at)))
                                .unwrap_or_default();
                            outln!("Placement: placed by {by}{at}");
                        }
                        (None, Some(reason)) => outln!("Placement: candidate ({reason})"),
                        (None, None) => outln!("Placement: candidate"),
                    }
                }
                outln!("Title: {}", task.title);
                if let Some(ref desc) = task.description {
                    outln!("Description: {desc}");
                }
                outln!("Priority: {}", task.priority);
                outln!("Status: {}", task.status);
                if let Some(ref parent) = task.parent {
                    outln!("Parent: {parent}");
                }
                if let Some(ref claimed) = task.claimed_by {
                    outln!("Claimed by: {claimed}");
                }
                if let Some(ref claim_id) = task.claim_id {
                    outln!("Claim id: {claim_id}");
                }
                if let Some(secs) = task.lease_secs {
                    outln!("Lease: {secs}s");
                }
                if let Some(renewed) = task.lease_renewed_at {
                    outln!("Lease renewed: {}", WriterTime::from_datetime(renewed));
                }
                if let Some(expiry) = lease_expiry(task) {
                    let stale = if claim_staleness(task, repo.now()) == Some(true) {
                        " (stale)"
                    } else {
                        ""
                    };
                    outln!("Lease expires: {expiry}{stale}");
                }
                if !task.blocked_by.is_empty() {
                    outln!("Blocked by: {}", task.blocked_by.join(", "));
                }
                if let Some(ref reason) = task.done_reason {
                    outln!("Done reason: {reason}");
                }
                if !task.links.is_empty() {
                    outln!();
                    outln!("Links:");
                    for link in &task.links {
                        outln!(
                            "  [{}] {}",
                            link.kind.to_string().escape_debug(),
                            link.target.escape_debug()
                        );
                    }
                }
                // Show children
                let children = repo.children_of(&args.id)?;
                if !children.is_empty() {
                    outln!();
                    outln!("Children:");
                    for child in &children {
                        outln!("  {} [{}] {}", child.id, child.status, child.title);
                    }
                }
                if !detail.timeline.is_empty() {
                    outln!();
                    outln!("Timeline:");
                    for entry in &detail.timeline {
                        outln!("  {} — {}", entry.timestamp, entry.event_type);
                    }
                }
            }
        }
        Command::Ready(args) => {
            let tasks = if args.stale {
                list_tasks::ready_with_stale(repo)?
            } else {
                list_tasks::ready_tasks(repo)?
            };
            let now = repo.now();
            if toon_mode {
                print!("{}", toon::tasks_at(&tasks, now));
            } else {
                print_task_table(&tasks, now);
            }
        }
        Command::Claim(args) if args.steal => {
            let lease_secs = claim_task::resolve_lease_secs(args.lease, config.claim_lease_secs())?;
            let agent = crate::infrastructure::agent_id();
            let from = claim_task::steal_task(repo, &args.id, &agent, lease_secs).await?;
            if toon_mode {
                print!("{}", toon::stolen(&args.id, &from));
            } else {
                let at = repo
                    .get_task(&args.id)?
                    .lease_renewed_at
                    .map(|at| WriterTime::from_datetime(at).to_string())
                    .unwrap_or_default();
                outln!(
                    "Stole task {} from {from} (agent: {agent}, at {at})",
                    args.id
                );
            }
        }
        Command::Renew(args) => {
            let agent = crate::infrastructure::agent_id();
            let ids = collect_cascade_ids(repo, &args.id, args.cascade)?;
            let tasks = ids
                .iter()
                .map(|id| repo.get_task(id))
                .collect::<Result<Vec<_>, _>>()?;
            for (id, expiry) in renew_task::renew_tasks(repo, &args.id, &tasks, &agent).await? {
                if toon_mode {
                    print!("{}", toon::renewed(&id, expiry));
                } else {
                    outln!("Renewed task {id}; lease expires at {expiry}");
                }
            }
        }
        Command::Claim(args) => {
            let lease_secs = claim_task::resolve_lease_secs(args.lease, config.claim_lease_secs())?;
            let agent = crate::infrastructure::agent_id();
            let ids = collect_cascade_ids(repo, &args.id, args.cascade)?;
            let tasks = ids
                .iter()
                .map(|id| repo.get_task(id))
                .collect::<Result<Vec<_>, _>>()?;
            let plan = claim_task::plan_claim(&args.id, &tasks)?;

            for id in &plan.to_claim {
                claim_task::claim_task(repo, id, &agent, lease_secs).await?;
                if toon_mode {
                    print!("{}", toon::action("claimed", id));
                } else {
                    outln!("Claimed task {id} (agent: {agent})");
                }
            }

            for skipped in &plan.skipped {
                if toon_mode {
                    print!("{}", toon::action("skipped", &skipped.id));
                } else {
                    let held = skipped
                        .held_by
                        .as_deref()
                        .map(|h| format!(", held by {h}"))
                        .unwrap_or_default();
                    outln!("Skipped {} ({}{held})", skipped.id, skipped.status);
                }
            }
        }
        Command::Release(args) => {
            let agent = crate::infrastructure::agent_id();
            release_task::release_task(repo, &args.id, &agent, args.reason.as_deref(), args.force)
                .await?;
            if toon_mode {
                print!("{}", toon::action("released", &args.id));
            } else {
                outln!("Released task {} (by: {agent})", args.id);
            }
        }
        Command::Done(args) => {
            let ids = collect_cascade_ids(repo, &args.id, args.cascade)?;
            for id in &ids {
                let task = repo.get_task(id)?;
                if task.status == crate::domain::task::TaskStatus::Done {
                    continue;
                }
                complete_task::complete_task(repo, id, args.reason.as_deref()).await?;
                if toon_mode {
                    print!("{}", toon::action("done", id));
                } else {
                    outln!("Completed task {id}");
                }
            }
        }
        Command::Approve(args) => {
            approve_task::approve_task(repo, &args.id).await?;
            if toon_mode {
                print!("{}", toon::action("approved", &args.id));
            } else {
                outln!("Approved task {}", args.id);
            }
        }
        Command::Archive(args) => {
            let ids = resolve_archive_ids(repo, args)?;
            if ids.is_empty() && !toon_mode {
                outln!("No tasks to archive.");
            }
            for id in &ids {
                archive_task::archive_task(repo, id).await?;
                if toon_mode {
                    print!("{}", toon::action("archived", id));
                } else {
                    outln!("Archived task {id}");
                }
            }
        }
        Command::Unarchive(args) => {
            for id in &args.ids {
                archive_task::unarchive_task(repo, id).await?;
                if toon_mode {
                    print!("{}", toon::action("unarchived", id));
                } else {
                    outln!("Unarchived task {id}");
                }
            }
        }
        Command::Dep(args) => match &args.subcommand {
            DepCommands::Add(a) => {
                add_dependency::add_dependency(repo, &a.task_id, &a.blocker_id).await?;
                if toon_mode {
                    println!("ok:dep.added:{}:{}", a.task_id, a.blocker_id);
                } else {
                    outln!(
                        "Added dependency: {} blocked by {}",
                        a.task_id,
                        a.blocker_id
                    );
                }
            }
            DepCommands::Remove(a) => {
                remove_dependency::remove_dependency(repo, &a.task_id, &a.blocker_id).await?;
                if toon_mode {
                    println!("ok:dep.removed:{}:{}", a.task_id, a.blocker_id);
                } else {
                    outln!(
                        "Removed dependency: {} no longer blocked by {}",
                        a.task_id,
                        a.blocker_id
                    );
                }
            }
        },
        Command::Link(args) => {
            let agent = crate::infrastructure::agent_id();
            match &args.subcommand {
                LinkCommands::Add(a) => {
                    let link = link_task::add_link(
                        repo,
                        &a.id,
                        &a.target,
                        a.kind.clone(),
                        &agent,
                        |rel| workspace::file_exists_under(workspace_root, rel),
                    )
                    .await?;
                    if toon_mode {
                        print!("{}", toon::action("linked", &a.id));
                    } else {
                        outln!("Linked task {} to {} ({})", a.id, link.target, link.kind);
                    }
                }
                LinkCommands::Remove(a) => {
                    link_task::remove_link(repo, &a.id, &a.target, &agent).await?;
                    if toon_mode {
                        print!("{}", toon::action("unlinked", &a.id));
                    } else {
                        outln!("Unlinked task {} from {}", a.id, a.target);
                    }
                }
            }
        }
        Command::Bet(args) => {
            let human = crate::infrastructure::human_label();
            let agent = crate::infrastructure::agent_id();
            let actor = bet_task::BetActor {
                human: &human,
                agent_id: &agent,
            };
            let mut presence = TerminalPresence;
            match &args.subcommand {
                BetCommands::Place(a) => {
                    bet_task::place_bet(repo, &mut presence, &a.id, &actor).await?;
                    if toon_mode {
                        print!("{}", toon::action("bet", &a.id));
                    } else {
                        outln!("Placed bet {} (by {human})", a.id);
                    }
                }
                BetCommands::Withdraw(a) => {
                    bet_task::withdraw_bet(repo, &mut presence, &a.id, &a.reason, &actor).await?;
                    if toon_mode {
                        print!("{}", toon::action("withdrawn", &a.id));
                    } else {
                        outln!("Withdrew bet {} (by {human})", a.id);
                    }
                }
            }
        }
        Command::Roadmap(args) => {
            let tree = roadmap::roadmap(repo, args.goal.as_deref())?;
            let format = args.format.unwrap_or(if toon_mode {
                RoadmapFormat::Toon
            } else {
                RoadmapFormat::Text
            });
            match format {
                RoadmapFormat::Toon => print!("{}", render_roadmap::toon(&tree)),
                RoadmapFormat::Json => {
                    let value = render_roadmap::json(&tree, &repo.warnings());
                    match serde_json::to_string_pretty(&value) {
                        Ok(s) => println!("{s}"),
                        Err(e) => errln!("error: failed to serialize the roadmap: {e}"),
                    }
                }
                RoadmapFormat::Text => {
                    for line in render_roadmap::human(&tree) {
                        outln!("{line}");
                    }
                }
            }
        }
        Command::MigrateBeads(args) => {
            let result = migrate_beads::migrate_beads(repo, &args.beads_dir).await?;
            for warning in &result.warnings {
                errln!("{warning}");
            }
            if toon_mode {
                println!("ok:migrate:{}:{}", result.migrated, result.skipped);
            } else {
                outln!(
                    "Migration complete: {} migrated, {} skipped (already exist)",
                    result.migrated,
                    result.skipped
                );
            }
        }
        Command::Sync(args) if args.git => {
            match crate::application::sync_git::sync_git(workspace_root)? {
                crate::application::sync_git::GitSyncOutcome::NothingToSync => {
                    if toon_mode {
                        println!("ok:sync:git:noop");
                    } else {
                        outln!("No .chronis changes to sync.");
                    }
                }
                crate::application::sync_git::GitSyncOutcome::Synced { branch, files } => {
                    if toon_mode {
                        println!("ok:sync:git:{branch}:{files}");
                    } else {
                        outln!("Synced {files} .chronis file(s) and pushed {branch}.");
                    }
                }
            }
        }
        Command::Sync(_) => {
            if config.mode == CoreMode::Remote {
                if toon_mode {
                    println!("ok:sync:noop");
                } else {
                    outln!("Remote mode — already connected to Core. Nothing to sync.");
                }
            } else {
                sync_http::sync_http(repo.backend(), config, workspace_root).await?;
                if toon_mode {
                    println!("ok:sync");
                }
            }
        }
        Command::Tui | Command::Serve(_) | Command::Prime(_) => {
            unreachable!("handled in main.rs")
        }
    }
    Ok(())
}
