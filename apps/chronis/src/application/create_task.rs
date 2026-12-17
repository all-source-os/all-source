use crate::{
    domain::{
        error::ChronError,
        levels::{LevelNode, check_level_write, resolve_create_type},
        repository::{NewTask, TaskRepository},
        task::{Confidence, Level, TaskType},
    },
    infrastructure::id::generate_task_id,
};

#[derive(Debug, Default)]
pub struct CreateTaskInput<'a> {
    pub title: &'a str,
    pub priority: &'a str,
    pub blocked_by: &'a [String],
    /// `None` resolves by level (ADR-024 §7).
    pub task_type: Option<TaskType>,
    pub parent: Option<&'a str>,
    pub description: Option<&'a str>,
    pub level: Option<Level>,
    pub confidence: Option<Confidence>,
    /// Record despite a level-rule violation.
    pub force: bool,
}

#[derive(Debug)]
pub struct CreateTaskOutput {
    /// The ID the task was *actually* persisted under. May differ from the
    /// first candidate ID if a collision forced a retry — callers MUST report
    /// this value, never a locally-generated guess (issue #194).
    pub id: String,
    pub task_type: TaskType,
}

const NEW_ID: &str = "the new record";

/// How many fresh IDs we try before giving up. Collisions should be vanishingly
/// rare with 24 bits of entropy, so any exhaustion here signals something is
/// badly wrong (e.g. a stuck/degenerate RNG) and we fail loudly rather than
/// risk mutating an existing record.
const MAX_ID_ATTEMPTS: usize = 8;

#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub async fn create_task(
    repo: &impl TaskRepository,
    input: CreateTaskInput<'_>,
) -> Result<CreateTaskOutput, ChronError> {
    create_task_with_id_gen(repo, input, generate_task_id).await
}

/// Collision-safe create with an injectable ID generator (for tests).
///
/// Generates a candidate ID and asks the repository to create the task. The
/// repository rejects any ID that already maps to a projected task
/// (`ChronError::IdAlreadyTaken`) *before* emitting a single event, so a
/// collision never mutates or leaks fields onto the existing record. On
/// collision we retry with a fresh ID up to `MAX_ID_ATTEMPTS`; if every
/// candidate is taken we fail with `ChronError::IdCollisionExhausted` and a
/// non-zero exit — we never fall back to mutating an existing task.
///
/// The returned `id` is the one the task was genuinely persisted under.
pub async fn create_task_with_id_gen(
    repo: &impl TaskRepository,
    input: CreateTaskInput<'_>,
    mut gen_id: impl FnMut() -> String,
) -> Result<CreateTaskOutput, ChronError> {
    let task_type = resolve_create_type(input.task_type, input.level);
    if !input.force {
        let universe: Vec<_> = input
            .parent
            .and_then(|p| repo.get_task(p).ok())
            .into_iter()
            .collect();
        let proposed = LevelNode {
            id: NEW_ID,
            task_type,
            level: input.level,
            parent: input.parent,
        };
        let violations = check_level_write(&universe, proposed);
        if !violations.is_empty() {
            return Err(ChronError::LevelRule {
                id: NEW_ID.to_string(),
                violations,
            });
        }
    }

    for _ in 0..MAX_ID_ATTEMPTS {
        let id = gen_id();
        let new_task = NewTask {
            id: &id,
            title: input.title,
            priority: input.priority,
            blocked_by: input.blocked_by,
            task_type,
            parent: input.parent,
            description: input.description,
            level: input.level,
            confidence: input.confidence,
        };
        match repo.create_task(&new_task).await {
            Ok(()) => return Ok(CreateTaskOutput { id, task_type }),
            // Collision: the candidate ID is taken. The repository guaranteed
            // no events were emitted against it — try a fresh ID.
            Err(ChronError::IdAlreadyTaken(_)) => continue,
            Err(e) => return Err(e),
        }
    }
    Err(ChronError::IdCollisionExhausted(MAX_ID_ATTEMPTS))
}
