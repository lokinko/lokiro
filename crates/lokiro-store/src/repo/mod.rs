//! SQLite WAL repository (`Store`) implementing full CRUD, transactional task claiming,
//! optimistic context locking, DAG dependency progression, HITL approvals, and append-only audit replay.

macro_rules! in_tx {
    ($self:expr, $conn:ident, $body:block) => {{
        let mut $conn = crate::db::begin_immediate(&$self.pool).await?;
        let res: lokiro_core::LokiroResult<_> = async { $body }.await;
        match res {
            Ok(v) => { crate::db::commit_tx($conn).await?; Ok(v) }
            Err(e) => { crate::db::rollback_tx($conn).await; Err(e) }
        }
    }};
    ($self:expr, $conn:ident, $events:ident, $body:block) => {{
        let mut $events: Vec<lokiro_core::AuditEvent> = Vec::new();
        match in_tx!($self, $conn, $body) {
            Ok(val) => { $self.broadcast_events($events); Ok(val) }
            Err(e) => Err(e),
        }
    }};
}

mod collab_runtime;
mod rows;
mod schedules;
mod tasks_runs;
mod todo;
mod workspaces_context;

use std::path::Path;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::SqlitePool;
use tokio::sync::broadcast;

use lokiro_core::{
    AgentProvider, AgentTransport, ApprovalPolicy, AuditEvent, DiscoveryPolicy, EdgeKind,
    ExecutionMode, FileLease, IsolationMode, LokiroError, LokiroResult, ReasoningEffort, RunMode,
    RunStep, TaskAuthorType, TaskEdge, TaskNode, TaskStatus,
};

pub use rows::collect_cascade_delete_task_ids;
pub use todo::{TodoListFilter, TodoUpdatePatch};

const AUDIT_BROADCAST_CAPACITY: usize = 256;
pub(super) const MAX_CONFLICT_RESOLUTION_SUMMARY_BYTES: usize = 8 * 1024;
pub(super) const MAX_CONFLICT_LAST_ERROR_BYTES: usize = 4 * 1024;
pub(super) const DEFAULT_WORKTREE_CONFLICTS_LIST_LIMIT: usize = 200;

macro_rules! impl_enum_str {
    ($ty:ident, $label:expr, { $($var:ident => $str:literal),+ $(,)? }) => {
        impl $ty {
            pub fn as_str(self) -> &'static str { match self { $(Self::$var => $str),+ } }
        }
        impl FromStr for $ty {
            type Err = LokiroError;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s { $($str => Ok(Self::$var),)+ other => Err(LokiroError::Storage(format!("invalid {} '{other}'", $label))) }
            }
        }
    };
}

#[derive(Debug, Clone, Default)]
pub struct WorkspaceUpdatePatch {
    pub name: Option<String>,
    pub root_path: Option<String>,
    pub description: Option<Option<String>>,
    pub default_isolation: Option<IsolationMode>,
    pub default_run_mode: Option<RunMode>,
    pub default_execution_mode: Option<ExecutionMode>,
    pub antigravity_project_id: Option<Option<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceSummary {
    pub workspace_id: String,
    pub total_tasks: u64,
    pub running_tasks: u64,
    pub in_review_tasks: u64,
    pub done_tasks: u64,
    pub active_runs: u64,
    pub pending_approvals: u64,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default)]
pub struct ConnectorProfilePatch {
    pub name: Option<String>,
    pub provider: Option<AgentProvider>,
    pub transport: Option<AgentTransport>,
    pub model: Option<Option<String>>,
    pub effort: Option<Option<ReasoningEffort>>,
    pub roles: Option<Vec<String>>,
    pub mcp_server_name: Option<String>,
    pub custom_mcp_url: Option<Option<String>>,
    pub extra_config: Option<Value>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Default)]
pub struct TaskUpdatePatch {
    pub title: Option<String>,
    pub description: Option<String>,
    pub status: Option<TaskStatus>,
    pub priority: Option<i32>,
    pub isolation_mode: Option<IsolationMode>,
    pub approval_policy: Option<ApprovalPolicy>,
    pub discovery_policy: Option<DiscoveryPolicy>,
    pub write_scope: Option<Vec<String>>,
    pub read_scope: Option<Vec<String>>,
    pub context_doc_ids: Option<Vec<String>>,
    pub assigned_agent_id: Option<Option<String>>,
    pub preferred_provider: Option<Option<AgentProvider>>,
    pub kanban_column: Option<String>,
    pub position_x: Option<f64>,
    pub position_y: Option<f64>,
    pub metadata: Option<Value>,
    pub expected_version: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct ClaimedTaskResult { pub task: TaskNode, pub run_step: Option<RunStep>, pub leases: Vec<FileLease>, pub audit_event: AuditEvent }

#[derive(Debug, Clone)]
pub struct HandoffResult { pub task_status: TaskStatus, pub unlocked_downstream_task_ids: Vec<String>, pub approval_id: Option<String> }

#[derive(Debug, Clone)]
pub struct CreateSubtaskInput {
    pub workspace_id: String,
    pub parent_task_id: String,
    pub title: String,
    pub description: String,
    pub created_by_type: TaskAuthorType,
    pub created_by_id: String,
    pub priority: Option<i32>,
    pub isolation_mode: Option<IsolationMode>,
    pub approval_policy: Option<ApprovalPolicy>,
    pub write_scope: Vec<String>,
    pub read_scope: Vec<String>,
    pub preferred_provider: Option<AgentProvider>,
    pub edge_kind: Option<EdgeKind>,
    pub metadata: Option<Value>,
}

#[derive(Debug, Clone)]
pub struct CreateSubtaskResult { pub task: TaskNode, pub edge: TaskEdge, pub remaining_child_slots: usize }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartRunOptions {
    pub resume_from_checkpoint: bool,
    pub supersede_active_runs: bool,
    pub run_mode: RunMode,
    pub execution_mode: ExecutionMode,
}

impl Default for StartRunOptions {
    fn default() -> Self {
        Self {
            resume_from_checkpoint: true,
            supersede_active_runs: true,
            run_mode: RunMode::Default,
            execution_mode: ExecutionMode::SequentialSingleWindow,
        }
    }
}

#[derive(Debug, Clone)]
pub struct StartRunResult { pub run: lokiro_core::WorkflowRun, pub steps: Vec<RunStep>, pub channels: Vec<lokiro_core::DiscussionChannel>, pub superseded_run_ids: Vec<String> }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RunDispatchMode { None, Mock, Live }
impl_enum_str!(RunDispatchMode, "run dispatch mode", { None => "none", Mock => "mock", Live => "live" });

#[derive(Debug, Clone)]
pub struct RunRuntimeState {
    pub run_id: String,
    pub workspace_id: String,
    pub dispatch_mode: RunDispatchMode,
    pub decomposing: bool,
    pub override_provider: Option<AgentProvider>,
    pub override_model: Option<String>,
    pub override_effort: Option<ReasoningEffort>,
    pub recovery_attempts: u32,
    pub last_error: Option<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuntimeJobKind { Decompose, Step, SharedGroup }
impl_enum_str!(RuntimeJobKind, "runtime job kind", { Decompose => "decompose", Step => "step", SharedGroup => "shared_group" });

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuntimeJobStatus { Pending, Running, Completed, Failed, Cancelled }
impl_enum_str!(RuntimeJobStatus, "runtime job status", { Pending => "pending", Running => "running", Completed => "completed", Failed => "failed", Cancelled => "cancelled" });

#[derive(Debug, Clone)]
pub struct RuntimeJob {
    pub id: String,
    pub workspace_id: String,
    pub run_id: Option<String>,
    pub task_id: String,
    pub job_kind: RuntimeJobKind,
    pub status: RuntimeJobStatus,
    pub provider: Option<AgentProvider>,
    pub transport: Option<AgentTransport>,
    pub agent_id: Option<String>,
    pub conversation_id: Option<String>,
    pub model: Option<String>,
    pub effort: Option<ReasoningEffort>,
    pub attempt_count: u32,
    pub last_error: Option<String>,
    pub payload_json: Value,
    pub started_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct PendingWorktreeMergeRecord {
    pub run_id: String,
    pub task_id: String,
    pub repo_root: String,
    pub worktree_path: String,
    pub branch: String,
    pub target_branch: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct DeleteTaskOutcome { pub workspace_id: String, pub deleted_task_ids: Vec<String>, pub expired_approval_ids: Vec<String>, pub orphaned_worktrees: Vec<PendingWorktreeMergeRecord> }

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SharedSessionRecord {
    pub scope_key: String,
    pub parent_task_id: String,
    pub conversation_id: String,
    pub provider: AgentProvider,
    pub transport: AgentTransport,
    pub model: Option<String>,
    pub turns_json: Value,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeConflictStatus { Resolving, Resolved, Escalated, Failed }
impl_enum_str!(WorktreeConflictStatus, "worktree conflict status", { Resolving => "resolving", Resolved => "resolved", Escalated => "escalated", Failed => "failed" });

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct WorktreeMergeConflictRecord {
    pub id: String,
    pub workspace_id: String,
    pub run_id: String,
    pub incoming_task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub incoming_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub counterparty_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub counterparty_agent_id: Option<String>,
    pub branch: String,
    pub target_branch: String,
    pub worktree_path: String,
    #[serde(default)] pub conflicted_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub conflict_channel_id: Option<String>,
    pub status: WorktreeConflictStatus,
    pub rounds_attempted: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub resolved_merge_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub resolution_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub resolved_at: Option<DateTime<Utc>>,
}

/// SQLite WAL-backed persistence store and real-time audit broadcaster.
#[derive(Clone)]
pub struct Store { pub(super) pool: SqlitePool, pub(super) audit_tx: broadcast::Sender<AuditEvent> }

impl Store {
    fn from_pool(pool: SqlitePool) -> Self {
        let (audit_tx, _) = broadcast::channel(AUDIT_BROADCAST_CAPACITY);
        Self { pool, audit_tx }
    }

    /// Connects to a SQLite database URL, configures WAL/FK pragmas, and runs migrations.
    pub async fn connect(database_url: &str) -> LokiroResult<Self> { Ok(Self::from_pool(crate::db::init_sqlite_pool(database_url).await?)) }

    /// Connects to a file-backed SQLite WAL database at `path` and runs migrations.
    pub async fn connect_path(path: &Path) -> LokiroResult<Self> { Ok(Self::from_pool(crate::db::init_sqlite_path(path).await?)) }

    /// Creates an ephemeral in-memory SQLite database with migrations applied.
    pub async fn in_memory() -> LokiroResult<Self> { Self::connect("sqlite::memory:").await }

    pub fn pool(&self) -> &SqlitePool { &self.pool }
    pub fn audit_sender(&self) -> broadcast::Sender<AuditEvent> { self.audit_tx.clone() }
    pub fn subscribe_audit(&self) -> broadcast::Receiver<AuditEvent> { self.audit_tx.subscribe() }

    /// Runs a passive WAL checkpoint and shrinks SQLite's page-cache memory allocation.
    pub async fn compact_memory(&self) { crate::db::passive_checkpoint_and_shrink(&self.pool, true).await; }

    /// Flushes and truncates the SQLite WAL journal and shrinks page-cache memory before graceful shutdown.
    pub async fn shutdown_checkpoint(&self) {
        for attempt in 0..8 {
            match sqlx::query_as::<_, (i64, i64, i64)>("PRAGMA wal_checkpoint(TRUNCATE)").fetch_one(&self.pool).await {
                Ok((0, _, _)) => break,
                Ok((busy, log, checkpointed)) if attempt == 7 => {
                    tracing::warn!(busy, log, checkpointed, "SQLite shutdown WAL checkpoint (TRUNCATE) remained busy after retries");
                }
                Ok(_) => tokio::time::sleep(std::time::Duration::from_millis(40)).await,
                Err(err) => {
                    tracing::warn!(error = %err, "SQLite shutdown WAL checkpoint (TRUNCATE) failed");
                    break;
                }
            }
        }
        crate::db::passive_checkpoint_and_shrink(&self.pool, false).await;
    }

    pub(super) fn broadcast_events(&self, events: Vec<AuditEvent>) {
        for ev in events { let _ = self.audit_tx.send(ev); }
    }

    /// Transitions a [`lokiro_core::todo::TodoItem`] to `queued` (optionally overriding provider/model/effort)
    /// and clears prior error/completion fields so it can be cleanly dispatched.
    pub async fn mark_todo_queued(
        &self,
        todo_id: &str,
        preferred_provider: Option<AgentProvider>,
        model: Option<&str>,
        effort: Option<ReasoningEffort>,
    ) -> LokiroResult<lokiro_core::todo::TodoItem> {
        let existing = self.get_todo(todo_id).await?;
        if existing.status == lokiro_core::todo::TodoStatus::Running {
            return Err(LokiroError::Conflict(format!("todo '{todo_id}' is already running")));
        }

        let mut next_meta = existing.metadata.clone();
        let mut meta_changed = false;
        let clean_model = model.map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string);
        if clean_model.is_some() || effort.is_some() {
            if !next_meta.is_object() {
                next_meta = serde_json::json!({});
            }
            if let Some(obj) = next_meta.as_object_mut() {
                if let Some(m) = clean_model {
                    obj.insert("model".to_string(), serde_json::json!(m));
                    meta_changed = true;
                }
                if let Some(e) = effort {
                    obj.insert("effort".to_string(), serde_json::json!(e.as_str()));
                    meta_changed = true;
                }
            }
        }

        self.update_todo(
            todo_id,
            TodoUpdatePatch {
                status: Some(lokiro_core::todo::TodoStatus::Queued),
                preferred_provider: preferred_provider.map(Some),
                last_error: Some(None),
                completed_at: Some(None),
                metadata: meta_changed.then_some(next_meta),
                ..Default::default()
            },
        )
        .await
    }

    /// Cancels a [`lokiro_core::todo::TodoItem`] (`status = cancelled`), recording optional `reason`
    /// and stamping `completed_at`. Returns `Conflict` if the item is already `completed`.
    pub async fn cancel_todo(
        &self,
        todo_id: &str,
        reason: Option<&str>,
    ) -> LokiroResult<lokiro_core::todo::TodoItem> {
        let existing = self.get_todo(todo_id).await?;
        if existing.status == lokiro_core::todo::TodoStatus::Completed {
            return Err(LokiroError::Conflict(format!(
                "todo '{todo_id}' already completed and cannot be cancelled"
            )));
        }
        if existing.status == lokiro_core::todo::TodoStatus::Cancelled {
            return Ok(existing);
        }
        let reason_opt = reason.map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string);
        self.update_todo(
            todo_id,
            TodoUpdatePatch {
                status: Some(lokiro_core::todo::TodoStatus::Cancelled),
                last_error: reason_opt.map(Some),
                completed_at: existing.completed_at.is_none().then(|| Some(Utc::now())),
                ..Default::default()
            },
        )
        .await
    }
}
