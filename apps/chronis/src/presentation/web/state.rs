use crate::infrastructure::core_task_repo::CoreTaskRepository;
use std::sync::Arc;

#[derive(Clone)]
pub struct AppState {
    pub repo: Arc<CoreTaskRepository>,
    /// `[claims] lease_secs`; checked per claim so a bad value refuses the write.
    pub configured_lease_secs: Option<u64>,
}
