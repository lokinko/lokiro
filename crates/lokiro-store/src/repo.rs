//! SQLite WAL repository (`Store`) implementing full CRUD, transactional task claiming,
//! optimistic context locking, wave progression, HITL approvals, and append-only audit replay.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::str::FromStr;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::{Value, json};
use sqlx::sqlite::SqliteRow;
use sqlx::{Row, SqliteConnection, SqlitePool};
use tokio::sync::broadcast;
use uuid::Uuid;

use lokiro_core::{
    AgentInfo, AgentProvider, AgentStatus, AgentTransport, ApprovalKind, ApprovalPolicy,
    ApprovalRequest, ApprovalStatus, AuditEvent, CompiledPlan, ConnectorProfile,
    ContextPatchProposal, DiscoveryPolicy, DiscussionChannel, DiscussionMessage, EdgeKind,
    FileLease, IsolationMode, LlmUsageRecord, LokiroError, LokiroResult,
    MAX_CHILDREN_PER_PARENT, MasterContextDoc, MasterContextRevision, PatchStatus, ReasoningEffort,
    RunStatus, RunStep, SenderType, TaskAuthorType, TaskEdge, TaskNode, TaskStatus, WorkflowRun,
    Workspace,
    compiler::{normalize_scope_pattern, scopes_overlap},
    default_context_window, default_workspace_name_from_path, estimate_usage_cost,
    normalize_workspace_root_path,
    policy::can_post_message,
    workspace_path_key,
};

use crate::db::{
    begin_immediate, commit_tx, fmt_dt, init_sqlite_path, init_sqlite_pool, map_sqlx_err, parse_dt,
    rollback_tx,
};

const AUDIT_BROADCAST_CAPACITY: usize = 256;
const MAX_CONFLICT_RESOLUTION_SUMMARY_BYTES: usize = 8 * 1024;
const MAX_CONFLICT_LAST_ERROR_BYTES: usize = 4 * 1024;
const DEFAULT_WORKTREE_CONFLICTS_LIST_LIMIT: usize = 200;

type RunInitTxResult = (
    WorkflowRun,
    Vec<RunStep>,
    Vec<DiscussionChannel>,
    Vec<AuditEvent>,
);

/// Patch payload for updating an existing [`Workspace`].
#[derive(Debug, Clone, Default)]
pub struct WorkspaceUpdatePatch {
    pub name: Option<String>,
    pub root_path: Option<String>,
    pub description: Option<Option<String>>,
    pub default_isolation: Option<IsolationMode>,
    pub antigravity_project_id: Option<Option<String>>,
}

/// Patch payload for updating an existing [`ConnectorProfile`].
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

/// Patch payload for updating an existing [`TaskNode`] with optional optimistic locking.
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

/// Result returned by [`Store::claim_task_atomic`] and [`Store::claim_next_ready_task`].
#[derive(Debug, Clone)]
pub struct ClaimedTaskResult {
    pub task: TaskNode,
    pub run_step: Option<RunStep>,
    pub leases: Vec<FileLease>,
    pub audit_event: AuditEvent,
}

/// Result returned by [`Store::submit_task_handoff`].
#[derive(Debug, Clone)]
pub struct HandoffResult {
    pub task_status: TaskStatus,
    pub unlocked_downstream_task_ids: Vec<String>,
    pub approval_id: Option<String>,
}

/// Input payload for creating a bounded child task node under an existing parent task.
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

/// Result returned by [`Store::create_subtask`].
#[derive(Debug, Clone)]
pub struct CreateSubtaskResult {
    pub task: TaskNode,
    pub edge: TaskEdge,
    pub remaining_child_slots: usize,
}

/// Persisted dispatch mode for an orchestrated [`WorkflowRun`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RunDispatchMode {
    None,
    Mock,
    Live,
}

impl RunDispatchMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Mock => "mock",
            Self::Live => "live",
        }
    }
}

impl FromStr for RunDispatchMode {
    type Err = LokiroError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "none" => Ok(Self::None),
            "mock" => Ok(Self::Mock),
            "live" => Ok(Self::Live),
            other => Err(LokiroError::Storage(format!(
                "invalid run dispatch mode '{other}'"
            ))),
        }
    }
}

/// Durable orchestrator execution metadata for a [`WorkflowRun`].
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

/// Kind of durable orchestrator job tracked in `runtime_jobs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuntimeJobKind {
    Decompose,
    Step,
    SharedGroup,
}

impl RuntimeJobKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Decompose => "decompose",
            Self::Step => "step",
            Self::SharedGroup => "shared_group",
        }
    }
}

impl FromStr for RuntimeJobKind {
    type Err = LokiroError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "decompose" => Ok(Self::Decompose),
            "step" => Ok(Self::Step),
            "shared_group" => Ok(Self::SharedGroup),
            other => Err(LokiroError::Storage(format!(
                "invalid runtime job kind '{other}'"
            ))),
        }
    }
}

/// Lifecycle status of a [`RuntimeJob`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuntimeJobStatus {
    Pending,
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl RuntimeJobStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

impl FromStr for RuntimeJobStatus {
    type Err = LokiroError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pending" => Ok(Self::Pending),
            "running" => Ok(Self::Running),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(LokiroError::Storage(format!(
                "invalid runtime job status '{other}'"
            ))),
        }
    }
}

/// Durable record of an in-flight or historical decompose/step/group execution job.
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

/// Persisted worktree awaiting HITL approval before merge or cleanup.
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

/// Summary of cascaded database deletions and runtime resources that callers must clean up
/// after [`Store::delete_task`] commits.
#[derive(Debug, Clone)]
pub struct DeleteTaskOutcome {
    pub workspace_id: String,
    pub deleted_task_ids: Vec<String>,
    pub expired_approval_ids: Vec<String>,
    pub orphaned_worktrees: Vec<PendingWorktreeMergeRecord>,
}

/// Persisted shared conversation session keyed by `(scope_key, parent_task_id)`.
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

/// Resolution lifecycle status of a [`WorktreeMergeConflictRecord`].
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeConflictStatus {
    Resolving,
    Resolved,
    Escalated,
    Failed,
}

impl WorktreeConflictStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Resolving => "resolving",
            Self::Resolved => "resolved",
            Self::Escalated => "escalated",
            Self::Failed => "failed",
        }
    }
}

impl FromStr for WorktreeConflictStatus {
    type Err = LokiroError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "resolving" => Ok(Self::Resolving),
            "resolved" => Ok(Self::Resolved),
            "escalated" => Ok(Self::Escalated),
            "failed" => Ok(Self::Failed),
            other => Err(LokiroError::Storage(format!(
                "invalid worktree conflict status '{other}'"
            ))),
        }
    }
}

/// Durable record of a Git worktree merge conflict and its two-party resolution state.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct WorktreeMergeConflictRecord {
    pub id: String,
    pub workspace_id: String,
    pub run_id: String,
    pub incoming_task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incoming_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counterparty_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counterparty_agent_id: Option<String>,
    pub branch: String,
    pub target_branch: String,
    pub worktree_path: String,
    #[serde(default)]
    pub conflicted_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict_channel_id: Option<String>,
    pub status: WorktreeConflictStatus,
    pub rounds_attempted: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_merge_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<DateTime<Utc>>,
}

/// SQLite WAL-backed persistence store and real-time audit broadcaster.
#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
    audit_tx: broadcast::Sender<AuditEvent>,
}

impl Store {
    /// Connects to a SQLite database URL, configures WAL/FK pragmas, and runs migrations.
    pub async fn connect(database_url: &str) -> LokiroResult<Self> {
        let pool = init_sqlite_pool(database_url).await?;
        let (audit_tx, _) = broadcast::channel(AUDIT_BROADCAST_CAPACITY);
        Ok(Self { pool, audit_tx })
    }

    /// Connects to a file-backed SQLite WAL database at `path` and runs migrations.
    pub async fn connect_path(path: &Path) -> LokiroResult<Self> {
        let pool = init_sqlite_path(path).await?;
        let (audit_tx, _) = broadcast::channel(AUDIT_BROADCAST_CAPACITY);
        Ok(Self { pool, audit_tx })
    }

    /// Creates an ephemeral in-memory SQLite database with migrations applied.
    pub async fn in_memory() -> LokiroResult<Self> {
        Self::connect("sqlite::memory:").await
    }

    /// Returns a reference to the underlying `sqlx::SqlitePool`.
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Returns a clone of the audit event broadcast sender.
    pub fn audit_sender(&self) -> broadcast::Sender<AuditEvent> {
        self.audit_tx.clone()
    }

    /// Subscribes to live committed [`AuditEvent`] notifications.
    pub fn subscribe_audit(&self) -> broadcast::Receiver<AuditEvent> {
        self.audit_tx.subscribe()
    }

    /// Runs a passive WAL checkpoint and shrinks SQLite's page-cache memory allocation.
    pub async fn compact_memory(&self) {
        let _ = sqlx::query("PRAGMA wal_checkpoint(PASSIVE)")
            .execute(&self.pool)
            .await;
        let _ = sqlx::query("PRAGMA shrink_memory")
            .execute(&self.pool)
            .await;
    }

    fn broadcast_events(&self, events: Vec<AuditEvent>) {
        for ev in events {
            let _ = self.audit_tx.send(ev);
        }
    }

    // -------------------------------------------------------------------------
    // Workspaces CRUD
    // -------------------------------------------------------------------------

    pub async fn create_workspace(&self, mut ws: Workspace) -> LokiroResult<Workspace> {
        let normalized_root = normalize_workspace_root_path(&ws.root_path);
        if normalized_root.is_empty() {
            return Err(LokiroError::Validation(
                "workspace root_path must not be empty".to_string(),
            ));
        }
        let target_key = workspace_path_key(&normalized_root);
        ws.root_path = normalized_root;
        ws.antigravity_project_id = ws
            .antigravity_project_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<Workspace> = async {
            let existing_rows = sqlx::query("SELECT * FROM workspaces ORDER BY created_at ASC")
                .fetch_all(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
            for row in &existing_rows {
                let existing = row_to_workspace(row)?;
                if workspace_path_key(&existing.root_path) == target_key {
                    return Err(LokiroError::Conflict(format!(
                        "workspace already exists for root_path '{}' (existing id '{}')",
                        ws.root_path, existing.id
                    )));
                }
            }

            sqlx::query(
                r#"
                INSERT INTO workspaces (id, name, root_path, description, default_isolation, antigravity_project_id, created_at, updated_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&ws.id)
            .bind(&ws.name)
            .bind(&ws.root_path)
            .bind(&ws.description)
            .bind(ws.default_isolation.as_str())
            .bind(&ws.antigravity_project_id)
            .bind(fmt_dt(ws.created_at))
            .bind(fmt_dt(ws.updated_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            Ok(ws)
        }
        .await;

        match res {
            Ok(created) => {
                commit_tx(conn).await?;
                Ok(created)
            }
            Err(err) => {
                rollback_tx(conn).await;
                Err(err)
            }
        }
    }

    pub async fn update_workspace(
        &self,
        workspace_id: &str,
        patch: WorkspaceUpdatePatch,
    ) -> LokiroResult<Workspace> {
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<Workspace> = async {
            let existing_row = sqlx::query("SELECT * FROM workspaces WHERE id = ?")
                .bind(workspace_id)
                .fetch_optional(&mut *conn)
                .await
                .map_err(map_sqlx_err)?
                .ok_or_else(|| LokiroError::NotFound(format!("workspace '{workspace_id}'")))?;
            let mut ws = row_to_workspace(&existing_row)?;

            if let Some(raw_name) = patch.name {
                let trimmed = raw_name.trim();
                if trimmed.is_empty() {
                    return Err(LokiroError::Validation(
                        "workspace name must not be empty".to_string(),
                    ));
                }
                ws.name = trimmed.to_string();
            }

            if let Some(raw_root) = patch.root_path {
                let normalized_root = normalize_workspace_root_path(&raw_root);
                if normalized_root.is_empty() {
                    return Err(LokiroError::Validation(
                        "workspace root_path must not be empty".to_string(),
                    ));
                }
                let target_key = workspace_path_key(&normalized_root);
                let all_rows = sqlx::query("SELECT * FROM workspaces WHERE id != ?")
                    .bind(workspace_id)
                    .fetch_all(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                for row in &all_rows {
                    let other = row_to_workspace(row)?;
                    if workspace_path_key(&other.root_path) == target_key {
                        return Err(LokiroError::Conflict(format!(
                            "workspace already exists for root_path '{}' (existing id '{}')",
                            normalized_root, other.id
                        )));
                    }
                }
                ws.root_path = normalized_root;
            }

            if let Some(desc_opt) = patch.description {
                ws.description = desc_opt
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
            }

            if let Some(iso) = patch.default_isolation {
                ws.default_isolation = iso;
            }

            if let Some(pid_opt) = patch.antigravity_project_id {
                ws.antigravity_project_id = pid_opt
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
            }

            ws.updated_at = Utc::now();

            sqlx::query(
                r#"
                UPDATE workspaces
                SET name = ?, root_path = ?, description = ?, default_isolation = ?, antigravity_project_id = ?, updated_at = ?
                WHERE id = ?
                "#,
            )
            .bind(&ws.name)
            .bind(&ws.root_path)
            .bind(&ws.description)
            .bind(ws.default_isolation.as_str())
            .bind(&ws.antigravity_project_id)
            .bind(fmt_dt(ws.updated_at))
            .bind(&ws.id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            Ok(ws)
        }
        .await;

        match res {
            Ok(updated) => {
                commit_tx(conn).await?;
                Ok(updated)
            }
            Err(err) => {
                rollback_tx(conn).await;
                Err(err)
            }
        }
    }

    pub async fn set_workspace_antigravity_project_id(
        &self,
        workspace_id: &str,
        antigravity_project_id: Option<&str>,
    ) -> LokiroResult<Workspace> {
        self.update_workspace(
            workspace_id,
            WorkspaceUpdatePatch {
                antigravity_project_id: Some(antigravity_project_id.map(ToString::to_string)),
                ..Default::default()
            },
        )
        .await
    }

    pub async fn get_workspace(&self, workspace_id: &str) -> LokiroResult<Workspace> {
        let row = sqlx::query("SELECT * FROM workspaces WHERE id = ?")
            .bind(workspace_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("workspace '{workspace_id}'")))?;
        row_to_workspace(&row)
    }

    pub async fn get_workspace_by_root(&self, root_path: &str) -> LokiroResult<Option<Workspace>> {
        let normalized = normalize_workspace_root_path(root_path);
        if normalized.is_empty() {
            return Ok(None);
        }

        // Fast exact match against normalized path or raw historical path.
        if let Some(row) = sqlx::query(
            "SELECT * FROM workspaces WHERE root_path = ? OR root_path = ? ORDER BY created_at ASC LIMIT 1",
        )
        .bind(&normalized)
        .bind(root_path.trim())
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_err)?
        {
            return Ok(Some(row_to_workspace(&row)?));
        }

        // Fallback canonical key match to handle legacy unnormalized slashes / Windows drive casing.
        let target_key = workspace_path_key(&normalized);
        let rows = sqlx::query("SELECT * FROM workspaces ORDER BY created_at ASC")
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        for row in &rows {
            let ws = row_to_workspace(row)?;
            if workspace_path_key(&ws.root_path) == target_key {
                return Ok(Some(ws));
            }
        }
        Ok(None)
    }

    /// Idempotently resolves an existing workspace matching the normalized working path key
    /// or creates a new workspace if none exists.
    ///
    /// Returns `(workspace, created)` where `created == true` iff a new row was inserted.
    pub async fn resolve_or_create_workspace_by_path(
        &self,
        raw_path: &str,
        name: Option<&str>,
        description: Option<&str>,
        default_isolation: Option<IsolationMode>,
    ) -> LokiroResult<(Workspace, bool)> {
        let normalized = normalize_workspace_root_path(raw_path);
        if normalized.is_empty() {
            return Err(LokiroError::Validation(
                "workspace root_path must not be empty".to_string(),
            ));
        }
        let target_key = workspace_path_key(&normalized);

        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<(Workspace, bool)> = async {
            let rows = sqlx::query("SELECT * FROM workspaces ORDER BY created_at ASC")
                .fetch_all(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
            for row in &rows {
                let ws = row_to_workspace(row)?;
                if workspace_path_key(&ws.root_path) == target_key {
                    return Ok((ws, false));
                }
            }

            let resolved_name = name
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| default_workspace_name_from_path(&normalized));
            let now = Utc::now();
            let ws = Workspace {
                id: Uuid::new_v4().to_string(),
                name: resolved_name,
                root_path: normalized,
                description: description
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string),
                default_isolation: default_isolation.unwrap_or(IsolationMode::GitWorktree),
                antigravity_project_id: None,
                created_at: now,
                updated_at: now,
            };

            sqlx::query(
                r#"
                INSERT INTO workspaces (id, name, root_path, description, default_isolation, antigravity_project_id, created_at, updated_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&ws.id)
            .bind(&ws.name)
            .bind(&ws.root_path)
            .bind(&ws.description)
            .bind(ws.default_isolation.as_str())
            .bind(&ws.antigravity_project_id)
            .bind(fmt_dt(ws.created_at))
            .bind(fmt_dt(ws.updated_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            Ok((ws, true))
        }
        .await;

        match res {
            Ok(outcome) => {
                commit_tx(conn).await?;
                Ok(outcome)
            }
            Err(err) => {
                rollback_tx(conn).await;
                Err(err)
            }
        }
    }

    /// Safely consolidates historical duplicate workspaces whose `root_path` values normalize to
    /// the same [`workspace_path_key`] (e.g. differing only by slashes, trailing separator, or
    /// Windows drive/path case) into the earliest canonical workspace.
    ///
    /// Reassigns tasks, edges, context docs/revisions/proposals, runs, agents, leases, channels,
    /// messages, approvals, audit events, connector profiles, telemetry, runtime durability state,
    /// shared sessions, and merge conflict records before removing the duplicate workspace rows.
    ///
    /// Returns the number of duplicate workspaces consolidated.
    pub async fn consolidate_duplicate_path_workspaces(&self) -> LokiroResult<usize> {
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<usize> = async {
            let rows = sqlx::query("SELECT * FROM workspaces ORDER BY created_at ASC, id ASC")
                .fetch_all(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;

            let mut groups: HashMap<String, Vec<Workspace>> = HashMap::new();
            let mut key_order: Vec<String> = Vec::new();
            for row in &rows {
                let ws = row_to_workspace(row)?;
                let key = workspace_path_key(&ws.root_path);
                if !groups.contains_key(&key) {
                    key_order.push(key.clone());
                }
                groups.entry(key).or_default().push(ws);
            }

            let mut consolidated_count = 0usize;
            let now_str = fmt_dt(Utc::now());

            for key in key_order {
                let Some(group) = groups.get(&key) else {
                    continue;
                };
                if group.len() <= 1 {
                    continue;
                }

                let primary = &group[0];
                let normalized_primary_root = normalize_workspace_root_path(&primary.root_path);
                let mut preserved_project_id = primary
                    .antigravity_project_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);

                for dup in &group[1..] {
                    if preserved_project_id.is_none() {
                        preserved_project_id = dup
                            .antigravity_project_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string);
                    }
                    // 1. Master Context docs: avoid UNIQUE(workspace_id, slug) collisions
                    let existing_slugs: HashSet<String> = sqlx::query_scalar(
                        "SELECT slug FROM master_context_docs WHERE workspace_id = ?",
                    )
                    .bind(&primary.id)
                    .fetch_all(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?
                    .into_iter()
                    .collect();

                    let dup_docs = sqlx::query(
                        "SELECT id, slug FROM master_context_docs WHERE workspace_id = ?",
                    )
                    .bind(&dup.id)
                    .fetch_all(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;

                    let mut used_slugs = existing_slugs;
                    let short_dup: String = dup.id.chars().take(8).collect();
                    for doc_row in dup_docs {
                        let doc_id: String = doc_row.get("id");
                        let slug: String = doc_row.get("slug");
                        let next_slug = if used_slugs.contains(&slug) {
                            let mut candidate = format!("{slug}-{short_dup}");
                            let mut idx = 2usize;
                            while used_slugs.contains(&candidate) {
                                candidate = format!("{slug}-{short_dup}-{idx}");
                                idx += 1;
                            }
                            candidate
                        } else {
                            slug
                        };
                        used_slugs.insert(next_slug.clone());
                        sqlx::query(
                            "UPDATE master_context_docs SET workspace_id = ?, slug = ? WHERE id = ?",
                        )
                        .bind(&primary.id)
                        .bind(&next_slug)
                        .bind(&doc_id)
                        .execute(&mut *conn)
                        .await
                        .map_err(map_sqlx_err)?;
                    }

                    for table in [
                        "master_context_revisions",
                        "context_patch_proposals",
                        "tasks",
                        "workflow_runs",
                        "agents",
                        "file_leases",
                        "discussion_messages",
                        "approvals",
                        "audit_events",
                        "connector_profiles",
                        "llm_usage_records",
                        "run_runtime_state",
                        "runtime_jobs",
                        "worktree_merge_conflicts",
                    ] {
                        let sql = format!("UPDATE {table} SET workspace_id = ? WHERE workspace_id = ?");
                        sqlx::query(&sql)
                            .bind(&primary.id)
                            .bind(&dup.id)
                            .execute(&mut *conn)
                            .await
                            .map_err(map_sqlx_err)?;
                    }

                    // 2. Task edges: avoid UNIQUE(workspace_id, from_task_id, to_task_id, kind)
                    sqlx::query(
                        "UPDATE OR IGNORE task_edges SET workspace_id = ? WHERE workspace_id = ?",
                    )
                    .bind(&primary.id)
                    .bind(&dup.id)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                    sqlx::query("DELETE FROM task_edges WHERE workspace_id = ?")
                        .bind(&dup.id)
                        .execute(&mut *conn)
                        .await
                        .map_err(map_sqlx_err)?;

                    // 3. Discussion channels: avoid UNIQUE(workspace_id, run_id, name)
                    let dup_channels = sqlx::query(
                        "SELECT id, run_id, name FROM discussion_channels WHERE workspace_id = ?",
                    )
                    .bind(&dup.id)
                    .fetch_all(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                    for ch_row in dup_channels {
                        let ch_id: String = ch_row.get("id");
                        let ch_run_id: Option<String> = ch_row.get("run_id");
                        let ch_name: String = ch_row.get("name");
                        let conflict_id: Option<String> = if let Some(ref rid) = ch_run_id {
                            sqlx::query_scalar(
                                "SELECT id FROM discussion_channels WHERE workspace_id = ? AND run_id = ? AND name = ? LIMIT 1",
                            )
                            .bind(&primary.id)
                            .bind(rid)
                            .bind(&ch_name)
                            .fetch_optional(&mut *conn)
                            .await
                            .map_err(map_sqlx_err)?
                        } else {
                            None
                        };

                        if let Some(target_ch_id) = conflict_id {
                            sqlx::query(
                                "UPDATE discussion_messages SET channel_id = ?, workspace_id = ? WHERE channel_id = ?",
                            )
                            .bind(&target_ch_id)
                            .bind(&primary.id)
                            .bind(&ch_id)
                            .execute(&mut *conn)
                            .await
                            .map_err(map_sqlx_err)?;
                            sqlx::query(
                                "UPDATE worktree_merge_conflicts SET conflict_channel_id = ? WHERE conflict_channel_id = ?",
                            )
                            .bind(&target_ch_id)
                            .bind(&ch_id)
                            .execute(&mut *conn)
                            .await
                            .map_err(map_sqlx_err)?;
                            sqlx::query("DELETE FROM discussion_channels WHERE id = ?")
                                .bind(&ch_id)
                                .execute(&mut *conn)
                                .await
                                .map_err(map_sqlx_err)?;
                        } else {
                            sqlx::query(
                                "UPDATE discussion_channels SET workspace_id = ? WHERE id = ?",
                            )
                            .bind(&primary.id)
                            .bind(&ch_id)
                            .execute(&mut *conn)
                            .await
                            .map_err(map_sqlx_err)?;
                        }
                    }

                    // 4. Shared sessions scoped to `ws:{dup.id}` or `ws:{dup.id}:...`
                    let dup_ws_scope = format!("ws:{}", dup.id);
                    let primary_ws_scope = format!("ws:{}", primary.id);
                    sqlx::query(
                        "UPDATE OR IGNORE shared_sessions SET scope_key = ? WHERE scope_key = ?",
                    )
                    .bind(&primary_ws_scope)
                    .bind(&dup_ws_scope)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                    sqlx::query("DELETE FROM shared_sessions WHERE scope_key = ?")
                        .bind(&dup_ws_scope)
                        .execute(&mut *conn)
                        .await
                        .map_err(map_sqlx_err)?;

                    let dup_prefix = format!("ws:{}:", dup.id);
                    let primary_prefix = format!("ws:{}:", primary.id);
                    let prefixed_rows = sqlx::query(
                        "SELECT scope_key, parent_task_id FROM shared_sessions WHERE scope_key LIKE ?",
                    )
                    .bind(format!("{dup_prefix}%"))
                    .fetch_all(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                    for prow in prefixed_rows {
                        let old_scope: String = prow.get("scope_key");
                        let ptid: String = prow.get("parent_task_id");
                        if let Some(suffix) = old_scope.strip_prefix(&dup_prefix) {
                            let new_scope = format!("{primary_prefix}{suffix}");
                            sqlx::query(
                                "UPDATE OR IGNORE shared_sessions SET scope_key = ? WHERE scope_key = ? AND parent_task_id = ?",
                            )
                            .bind(&new_scope)
                            .bind(&old_scope)
                            .bind(&ptid)
                            .execute(&mut *conn)
                            .await
                            .map_err(map_sqlx_err)?;
                            sqlx::query(
                                "DELETE FROM shared_sessions WHERE scope_key = ? AND parent_task_id = ?",
                            )
                            .bind(&old_scope)
                            .bind(&ptid)
                            .execute(&mut *conn)
                            .await
                            .map_err(map_sqlx_err)?;
                        }
                    }

                    // 5. Remove now-empty duplicate workspace row
                    sqlx::query("DELETE FROM workspaces WHERE id = ?")
                        .bind(&dup.id)
                        .execute(&mut *conn)
                        .await
                        .map_err(map_sqlx_err)?;

                    consolidated_count += 1;
                }

                // 6. Normalize the canonical primary workspace root_path and preserve any non-empty
                //    `antigravity_project_id` once duplicates are removed.
                let project_id_changed = primary.antigravity_project_id != preserved_project_id;
                if primary.root_path != normalized_primary_root || project_id_changed {
                    sqlx::query(
                        "UPDATE workspaces SET root_path = ?, antigravity_project_id = ?, updated_at = ? WHERE id = ?",
                    )
                    .bind(&normalized_primary_root)
                    .bind(&preserved_project_id)
                    .bind(&now_str)
                    .bind(&primary.id)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                }
            }

            Ok(consolidated_count)
        }
        .await;

        match res {
            Ok(count) => {
                commit_tx(conn).await?;
                Ok(count)
            }
            Err(err) => {
                rollback_tx(conn).await;
                Err(err)
            }
        }
    }

    pub async fn list_workspaces(&self) -> LokiroResult<Vec<Workspace>> {
        let rows = sqlx::query("SELECT * FROM workspaces ORDER BY created_at ASC")
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        rows.iter().map(row_to_workspace).collect()
    }

    pub async fn delete_workspace(&self, workspace_id: &str) -> LokiroResult<()> {
        let res = sqlx::query("DELETE FROM workspaces WHERE id = ?")
            .bind(workspace_id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        if res.rows_affected() == 0 {
            return Err(LokiroError::NotFound(format!("workspace '{workspace_id}'")));
        }
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Master Context Docs, Revisions & Patch Proposals
    // -------------------------------------------------------------------------

    pub async fn create_context_doc(
        &self,
        doc: MasterContextDoc,
        summary: &str,
    ) -> LokiroResult<MasterContextDoc> {
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<AuditEvent> = async {
            let tags_json = serde_json::to_string(&doc.tags)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;

            sqlx::query(
                r#"
                INSERT INTO master_context_docs
                    (id, workspace_id, slug, title, content, version, pinned, tags_json, updated_by, created_at, updated_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&doc.id)
            .bind(&doc.workspace_id)
            .bind(&doc.slug)
            .bind(&doc.title)
            .bind(&doc.content)
            .bind(doc.version)
            .bind(i64::from(doc.pinned))
            .bind(tags_json)
            .bind(&doc.updated_by)
            .bind(fmt_dt(doc.created_at))
            .bind(fmt_dt(doc.updated_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let rev_id = Uuid::new_v4().to_string();
            sqlx::query(
                r#"
                INSERT INTO master_context_revisions
                    (id, doc_id, workspace_id, version, content, summary, author, created_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&rev_id)
            .bind(&doc.id)
            .bind(&doc.workspace_id)
            .bind(doc.version)
            .bind(&doc.content)
            .bind(summary)
            .bind(&doc.updated_by)
            .bind(fmt_dt(doc.created_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            insert_audit_tx(
                &mut conn,
                &doc.workspace_id,
                None,
                None,
                None,
                "context.doc_updated",
                &doc.updated_by,
                json!({ "doc_id": doc.id, "slug": doc.slug, "version": doc.version }),
            )
            .await
        }
        .await;

        match res {
            Ok(ev) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev]);
                Ok(doc)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn get_context_doc(&self, doc_id: &str) -> LokiroResult<MasterContextDoc> {
        let row = sqlx::query("SELECT * FROM master_context_docs WHERE id = ?")
            .bind(doc_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("context doc '{doc_id}'")))?;
        row_to_doc(&row)
    }

    pub async fn get_context_doc_by_slug(
        &self,
        workspace_id: &str,
        slug: &str,
    ) -> LokiroResult<MasterContextDoc> {
        let row = sqlx::query("SELECT * FROM master_context_docs WHERE workspace_id = ? AND slug = ?")
            .bind(workspace_id)
            .bind(slug)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("context doc slug '{slug}'")))?;
        row_to_doc(&row)
    }

    pub async fn list_context_docs(&self, workspace_id: &str) -> LokiroResult<Vec<MasterContextDoc>> {
        let rows = sqlx::query(
            "SELECT * FROM master_context_docs WHERE workspace_id = ? ORDER BY pinned DESC, slug ASC",
        )
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        rows.iter().map(row_to_doc).collect()
    }

    pub async fn update_context_doc_metadata(
        &self,
        doc_id: &str,
        title: Option<&str>,
        pinned: Option<bool>,
        tags: Option<Vec<String>>,
    ) -> LokiroResult<MasterContextDoc> {
        let mut doc = self.get_context_doc(doc_id).await?;
        if let Some(t) = title {
            doc.title = t.to_string();
        }
        if let Some(p) = pinned {
            doc.pinned = p;
        }
        if let Some(tg) = tags {
            doc.tags = tg;
        }
        doc.updated_at = Utc::now();
        let tags_json = serde_json::to_string(&doc.tags)
            .map_err(|e| LokiroError::Internal(e.to_string()))?;

        sqlx::query(
            "UPDATE master_context_docs SET title = ?, pinned = ?, tags_json = ?, updated_at = ? WHERE id = ?",
        )
        .bind(&doc.title)
        .bind(i64::from(doc.pinned))
        .bind(tags_json)
        .bind(fmt_dt(doc.updated_at))
        .bind(&doc.id)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;

        Ok(doc)
    }

    pub async fn list_context_revisions(
        &self,
        doc_id: &str,
    ) -> LokiroResult<Vec<MasterContextRevision>> {
        let rows = sqlx::query(
            "SELECT * FROM master_context_revisions WHERE doc_id = ? ORDER BY version DESC",
        )
        .bind(doc_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        rows.iter().map(row_to_revision).collect()
    }

    pub async fn get_context_revision(
        &self,
        doc_id: &str,
        version: i64,
    ) -> LokiroResult<MasterContextRevision> {
        let row = sqlx::query(
            "SELECT * FROM master_context_revisions WHERE doc_id = ? AND version = ?",
        )
        .bind(doc_id)
        .bind(version)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_err)?
        .ok_or_else(|| {
            LokiroError::NotFound(format!("context revision '{doc_id}' v{version}"))
        })?;
        row_to_revision(&row)
    }

    /// Applies a new content revision to a Master Context document using optimistic locking on
    /// `base_version`.
    ///
    /// If `proposal_id` is supplied and `base_version` is stale, the proposal is marked
    /// [`PatchStatus::Superseded`] and [`LokiroError::Conflict`] is returned.
    pub async fn apply_context_revision(
        &self,
        doc_id: &str,
        base_version: i64,
        new_content: &str,
        summary: &str,
        author: &str,
        proposal_id: Option<&str>,
    ) -> LokiroResult<(MasterContextDoc, MasterContextRevision)> {
        let now = Utc::now();
        let mut conn = begin_immediate(&self.pool).await?;

        let existing_row = sqlx::query("SELECT * FROM master_context_docs WHERE id = ?")
            .bind(doc_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

        let Some(existing_row) = existing_row else {
            rollback_tx(conn).await;
            return Err(LokiroError::NotFound(format!("context doc '{doc_id}'")));
        };
        let existing_doc = row_to_doc(&existing_row)?;

        let update_res = sqlx::query(
            r#"
            UPDATE master_context_docs
            SET content = ?, version = version + 1, updated_by = ?, updated_at = ?
            WHERE id = ? AND version = ?
            "#,
        )
        .bind(new_content)
        .bind(author)
        .bind(fmt_dt(now))
        .bind(doc_id)
        .bind(base_version)
        .execute(&mut *conn)
        .await
        .map_err(map_sqlx_err)?;

        if update_res.rows_affected() == 0 {
            if let Some(pid) = proposal_id {
                let _ = sqlx::query(
                    r#"
                    UPDATE context_patch_proposals
                    SET status = 'superseded', reviewed_by = ?, review_comment = ?, reviewed_at = ?
                    WHERE id = ? AND status = 'pending'
                    "#,
                )
                .bind(author)
                .bind(format!(
                    "superseded: expected base_version {base_version}, current version {}",
                    existing_doc.version
                ))
                .bind(fmt_dt(now))
                .bind(pid)
                .execute(&mut *conn)
                .await;
                let _ = commit_tx(conn).await;
            } else {
                rollback_tx(conn).await;
            }
            return Err(LokiroError::Conflict(format!(
                "context doc '{doc_id}' version mismatch: expected {base_version}, current {}",
                existing_doc.version
            )));
        }

        let res: LokiroResult<(MasterContextDoc, MasterContextRevision, AuditEvent)> = async {
            let new_version = base_version + 1;
            let rev = MasterContextRevision {
                id: Uuid::new_v4().to_string(),
                doc_id: doc_id.to_string(),
                workspace_id: existing_doc.workspace_id.clone(),
                version: new_version,
                content: new_content.to_string(),
                summary: summary.to_string(),
                author: author.to_string(),
                created_at: now,
            };

            sqlx::query(
                r#"
                INSERT INTO master_context_revisions
                    (id, doc_id, workspace_id, version, content, summary, author, created_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&rev.id)
            .bind(&rev.doc_id)
            .bind(&rev.workspace_id)
            .bind(rev.version)
            .bind(&rev.content)
            .bind(&rev.summary)
            .bind(&rev.author)
            .bind(fmt_dt(rev.created_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            if let Some(pid) = proposal_id {
                sqlx::query(
                    r#"
                    UPDATE context_patch_proposals
                    SET status = 'applied', reviewed_by = ?, reviewed_at = ?
                    WHERE id = ?
                    "#,
                )
                .bind(author)
                .bind(fmt_dt(now))
                .bind(pid)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
            }

            let updated_row = sqlx::query("SELECT * FROM master_context_docs WHERE id = ?")
                .bind(doc_id)
                .fetch_one(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
            let updated_doc = row_to_doc(&updated_row)?;

            let ev = insert_audit_tx(
                &mut conn,
                &updated_doc.workspace_id,
                None,
                None,
                None,
                "context.doc_updated",
                author,
                json!({
                    "doc_id": doc_id,
                    "slug": updated_doc.slug,
                    "version": new_version,
                    "proposal_id": proposal_id,
                }),
            )
            .await?;

            Ok((updated_doc, rev, ev))
        }
        .await;

        match res {
            Ok((doc, rev, ev)) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev]);
                Ok((doc, rev))
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn propose_context_patch(
        &self,
        workspace_id: &str,
        doc_id: &str,
        base_version: i64,
        proposed_content: &str,
        diff_summary: &str,
        rationale: &str,
        proposer_agent_id: Option<&str>,
        task_id: Option<&str>,
    ) -> LokiroResult<(ContextPatchProposal, ApprovalRequest)> {
        let now = Utc::now();
        let mut conn = begin_immediate(&self.pool).await?;

        let res: LokiroResult<(ContextPatchProposal, ApprovalRequest, Vec<AuditEvent>)> = async {
            let doc_row = sqlx::query(
                "SELECT * FROM master_context_docs WHERE id = ? AND workspace_id = ?",
            )
            .bind(doc_id)
            .bind(workspace_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("context doc '{doc_id}'")))?;
            let doc = row_to_doc(&doc_row)?;

            if doc.version != base_version {
                return Err(LokiroError::Conflict(format!(
                    "context doc '{doc_id}' version mismatch: expected {base_version}, current {}",
                    doc.version
                )));
            }

            let proposal = ContextPatchProposal {
                id: Uuid::new_v4().to_string(),
                workspace_id: workspace_id.to_string(),
                doc_id: doc_id.to_string(),
                base_version,
                proposed_content: proposed_content.to_string(),
                diff_summary: diff_summary.to_string(),
                rationale: rationale.to_string(),
                proposer_agent_id: proposer_agent_id.map(ToOwned::to_owned),
                task_id: task_id.map(ToOwned::to_owned),
                status: PatchStatus::Pending,
                reviewed_by: None,
                review_comment: None,
                created_at: now,
                reviewed_at: None,
            };

            sqlx::query(
                r#"
                INSERT INTO context_patch_proposals
                    (id, workspace_id, doc_id, base_version, proposed_content, diff_summary, rationale,
                     proposer_agent_id, task_id, status, reviewed_by, review_comment, created_at, reviewed_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, NULL, ?, NULL)
                "#,
            )
            .bind(&proposal.id)
            .bind(&proposal.workspace_id)
            .bind(&proposal.doc_id)
            .bind(proposal.base_version)
            .bind(&proposal.proposed_content)
            .bind(&proposal.diff_summary)
            .bind(&proposal.rationale)
            .bind(&proposal.proposer_agent_id)
            .bind(&proposal.task_id)
            .bind(proposal.status.as_str())
            .bind(fmt_dt(proposal.created_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let approval = ApprovalRequest {
                id: Uuid::new_v4().to_string(),
                workspace_id: workspace_id.to_string(),
                run_id: None,
                task_id: task_id.map(ToOwned::to_owned),
                agent_id: proposer_agent_id.map(ToOwned::to_owned),
                kind: ApprovalKind::ContextPatch,
                title: format!("Context patch for '{}' (v{base_version})", doc.slug),
                description: rationale.to_string(),
                payload: json!({
                    "proposal_id": proposal.id,
                    "doc_id": doc_id,
                    "slug": doc.slug,
                    "base_version": base_version,
                    "diff_summary": diff_summary,
                }),
                status: ApprovalStatus::Pending,
                decided_by: None,
                decision_note: None,
                created_at: now,
                decided_at: None,
            };

            insert_approval_tx(&mut conn, &approval).await?;

            let actor = proposer_agent_id
                .map(|a| format!("agent:{a}"))
                .unwrap_or_else(|| "system".to_string());
            let ev1 = insert_audit_tx(
                &mut conn,
                workspace_id,
                None,
                task_id,
                proposer_agent_id,
                "context.patch_proposed",
                &actor,
                json!({
                    "proposal_id": proposal.id,
                    "doc_id": doc_id,
                    "base_version": base_version,
                    "approval_id": approval.id,
                }),
            )
            .await?;

            Ok((proposal, approval, vec![ev1]))
        }
        .await;

        match res {
            Ok((proposal, approval, events)) => {
                commit_tx(conn).await?;
                self.broadcast_events(events);
                Ok((proposal, approval))
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn get_context_proposal(
        &self,
        proposal_id: &str,
    ) -> LokiroResult<ContextPatchProposal> {
        let row = sqlx::query("SELECT * FROM context_patch_proposals WHERE id = ?")
            .bind(proposal_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("context proposal '{proposal_id}'")))?;
        row_to_proposal(&row)
    }

    pub async fn list_context_proposals(
        &self,
        workspace_id: &str,
        status: Option<PatchStatus>,
    ) -> LokiroResult<Vec<ContextPatchProposal>> {
        let rows = if let Some(st) = status {
            sqlx::query(
                "SELECT * FROM context_patch_proposals WHERE workspace_id = ? AND status = ? ORDER BY created_at DESC",
            )
            .bind(workspace_id)
            .bind(st.as_str())
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        } else {
            sqlx::query(
                "SELECT * FROM context_patch_proposals WHERE workspace_id = ? ORDER BY created_at DESC",
            )
            .bind(workspace_id)
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        };
        rows.iter().map(row_to_proposal).collect()
    }

    pub async fn resolve_context_patch(
        &self,
        proposal_id: &str,
        approve: bool,
        reviewed_by: &str,
        review_comment: Option<&str>,
    ) -> LokiroResult<ContextPatchProposal> {
        let proposal = self.get_context_proposal(proposal_id).await?;
        if proposal.status != PatchStatus::Pending {
            return Err(LokiroError::Conflict(format!(
                "context proposal '{proposal_id}' is already {:?}",
                proposal.status
            )));
        }

        if approve {
            self.apply_context_revision(
                &proposal.doc_id,
                proposal.base_version,
                &proposal.proposed_content,
                &proposal.diff_summary,
                reviewed_by,
                Some(proposal_id),
            )
            .await?;
            let now = Utc::now();
            sqlx::query(
                "UPDATE context_patch_proposals SET review_comment = ? WHERE id = ?",
            )
            .bind(review_comment)
            .bind(proposal_id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;

            let ev = self
                .append_audit_event(
                    &proposal.workspace_id,
                    None,
                    proposal.task_id.as_deref(),
                    proposal.proposer_agent_id.as_deref(),
                    "context.patch_resolved",
                    reviewed_by,
                    json!({ "proposal_id": proposal_id, "approved": true, "resolved_at": fmt_dt(now) }),
                )
                .await?;
            let _ = ev;
        } else {
            let now = Utc::now();
            sqlx::query(
                r#"
                UPDATE context_patch_proposals
                SET status = 'rejected', reviewed_by = ?, review_comment = ?, reviewed_at = ?
                WHERE id = ? AND status = 'pending'
                "#,
            )
            .bind(reviewed_by)
            .bind(review_comment)
            .bind(fmt_dt(now))
            .bind(proposal_id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;

            self.append_audit_event(
                &proposal.workspace_id,
                None,
                proposal.task_id.as_deref(),
                proposal.proposer_agent_id.as_deref(),
                "context.patch_resolved",
                reviewed_by,
                json!({ "proposal_id": proposal_id, "approved": false }),
            )
            .await?;
        }

        self.get_context_proposal(proposal_id).await
    }

    // -------------------------------------------------------------------------
    // Tasks & Edges CRUD
    // -------------------------------------------------------------------------

    pub async fn create_task(&self, task: TaskNode) -> LokiroResult<TaskNode> {
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<AuditEvent> = async {
            if let Some(ref pid) = task.parent_task_id {
                let _ = validate_parent_for_child_tx(
                    &mut conn,
                    &task.workspace_id,
                    pid,
                    task.created_by_type,
                    &task.id,
                )
                .await?;
            }

            let discovery_json = serde_json::to_string(&task.discovery_policy)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;
            let write_json = serde_json::to_string(&task.write_scope)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;
            let read_json = serde_json::to_string(&task.read_scope)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;
            let doc_ids_json = serde_json::to_string(&task.context_doc_ids)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;
            let meta_json = serde_json::to_string(&task.metadata)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;

            sqlx::query(
                r#"
                INSERT INTO tasks (
                    id, workspace_id, title, description, status, priority,
                    isolation_mode, approval_policy, discovery_policy_json,
                    write_scope_json, read_scope_json, context_doc_ids_json,
                    assigned_agent_id, preferred_provider,
                    created_by_type, created_by_id, parent_task_id,
                    kanban_column, position_x, position_y, version, metadata_json, created_at, updated_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&task.id)
            .bind(&task.workspace_id)
            .bind(&task.title)
            .bind(&task.description)
            .bind(task.status.as_str())
            .bind(task.priority)
            .bind(task.isolation_mode.as_str())
            .bind(task.approval_policy.as_str())
            .bind(discovery_json)
            .bind(write_json)
            .bind(read_json)
            .bind(doc_ids_json)
            .bind(&task.assigned_agent_id)
            .bind(task.preferred_provider.map(|p| p.as_str()))
            .bind(task.created_by_type.as_str())
            .bind(&task.created_by_id)
            .bind(&task.parent_task_id)
            .bind(&task.kanban_column)
            .bind(task.position_x)
            .bind(task.position_y)
            .bind(task.version)
            .bind(meta_json)
            .bind(fmt_dt(task.created_at))
            .bind(fmt_dt(task.updated_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            insert_audit_tx(
                &mut conn,
                &task.workspace_id,
                None,
                Some(&task.id),
                None,
                "task.created",
                &task.created_by_id,
                json!({
                    "title": task.title,
                    "status": task.status,
                    "created_by_type": task.created_by_type,
                    "parent_task_id": task.parent_task_id,
                }),
            )
            .await
        }
        .await;

        match res {
            Ok(ev) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev]);
                Ok(task)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    /// Creates a bounded child task node under `input.parent_task_id`, auto-wiring the parent -> child edge.
    ///
    /// Enforces:
    /// - Agent-created subtasks may ONLY sit one layer beneath a human-created node.
    /// - Every parent node can have at most [`MAX_CHILDREN_PER_PARENT`] (3) non-cancelled children.
    pub async fn create_subtask(&self, input: CreateSubtaskInput) -> LokiroResult<CreateSubtaskResult> {
        if input.title.trim().is_empty() {
            return Err(LokiroError::Validation("subtask title must not be empty".into()));
        }
        let mut conn = begin_immediate(&self.pool).await?;
        let now = Utc::now();

        let res: LokiroResult<(CreateSubtaskResult, AuditEvent)> = async {
            let child_id = Uuid::new_v4().to_string();
            let (parent, existing_count) = validate_parent_for_child_tx(
                &mut conn,
                &input.workspace_id,
                &input.parent_task_id,
                input.created_by_type,
                &child_id,
            )
            .await?;

            let author_id = if input.created_by_id.trim().is_empty() {
                if input.created_by_type == TaskAuthorType::Human {
                    "human_director".to_string()
                } else {
                    "agent_worker".to_string()
                }
            } else {
                input.created_by_id.trim().to_string()
            };

            let write_scope = if input.write_scope.is_empty() {
                parent.write_scope.clone()
            } else {
                input.write_scope
            };
            let read_scope = if input.read_scope.is_empty() {
                parent.read_scope.clone()
            } else {
                input.read_scope
            };

            let mut merged_meta = match input.metadata {
                Some(Value::Object(map)) => map,
                _ => serde_json::Map::new(),
            };
            for key in [
                "model",
                "effort",
                "connector_profile_id",
                "runtime_hint",
                "shared_conversation",
            ] {
                if !merged_meta.contains_key(key)
                    && let Some(val) = parent.metadata.get(key)
                {
                    merged_meta.insert(key.to_string(), val.clone());
                }
            }
            if let Some(conv_val) = parent
                .metadata
                .get("shared_conversation_id")
                .or_else(|| parent.metadata.get("decomposition_conversation_id"))
            {
                if !merged_meta.contains_key("parent_conversation_id") {
                    merged_meta.insert("parent_conversation_id".to_string(), conv_val.clone());
                }
                if !merged_meta.contains_key("shared_conversation_id") {
                    merged_meta.insert("shared_conversation_id".to_string(), conv_val.clone());
                }
            }
            if !merged_meta.contains_key("decomposition_summary")
                && let Some(summary_val) = parent.metadata.get("decomposition_summary")
            {
                merged_meta.insert("decomposition_summary".to_string(), summary_val.clone());
            }
            if !merged_meta.contains_key("inherited_parent_title") {
                merged_meta.insert(
                    "inherited_parent_title".to_string(),
                    Value::String(parent.title.clone()),
                );
            }
            if !merged_meta.contains_key("inherited_parent_description")
                && !parent.description.trim().is_empty()
            {
                merged_meta.insert(
                    "inherited_parent_description".to_string(),
                    Value::String(parent.description.clone()),
                );
            }
            if input.created_by_type == TaskAuthorType::Agent
                && !merged_meta.contains_key("shared_context_group")
            {
                merged_meta.insert(
                    "shared_context_group".to_string(),
                    Value::String(parent.id.clone()),
                );
            }

            let resolved_isolation = match input.isolation_mode {
                Some(IsolationMode::ReadOnly) => IsolationMode::ReadOnly,
                Some(IsolationMode::GitWorktree) => IsolationMode::GitWorktree,
                Some(IsolationMode::SharedLock) => {
                    if input.created_by_type == TaskAuthorType::Agent {
                        IsolationMode::GitWorktree
                    } else {
                        IsolationMode::SharedLock
                    }
                }
                None => {
                    if parent.isolation_mode == IsolationMode::ReadOnly {
                        IsolationMode::ReadOnly
                    } else {
                        IsolationMode::GitWorktree
                    }
                }
            };

            let pos_x = parent.position_x + ((existing_count as f64) - 1.0) * 260.0;
            let pos_y = parent.position_y + 180.0;
            let task = TaskNode {
                id: child_id.clone(),
                workspace_id: input.workspace_id.clone(),
                title: input.title.trim().to_string(),
                description: input.description,
                status: TaskStatus::Ready,
                priority: input.priority.unwrap_or(parent.priority),
                isolation_mode: resolved_isolation,
                approval_policy: input.approval_policy.unwrap_or_else(|| {
                    if input.created_by_type == TaskAuthorType::Human {
                        ApprovalPolicy::None
                    } else {
                        ApprovalPolicy::OnComplete
                    }
                }),
                discovery_policy: parent.discovery_policy.clone(),
                write_scope,
                read_scope,
                context_doc_ids: parent.context_doc_ids.clone(),
                assigned_agent_id: None,
                preferred_provider: input.preferred_provider.or(parent.preferred_provider),
                created_by_type: input.created_by_type,
                created_by_id: author_id.clone(),
                parent_task_id: Some(parent.id.clone()),
                kanban_column: "ready".to_string(),
                position_x: pos_x,
                position_y: pos_y,
                version: 1,
                metadata: Value::Object(merged_meta),
                created_at: now,
                updated_at: now,
            };

            let discovery_json = serde_json::to_string(&task.discovery_policy)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;
            let write_json = serde_json::to_string(&task.write_scope)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;
            let read_json = serde_json::to_string(&task.read_scope)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;
            let doc_ids_json = serde_json::to_string(&task.context_doc_ids)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;
            let meta_json = serde_json::to_string(&task.metadata)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;

            sqlx::query(
                r#"
                INSERT INTO tasks (
                    id, workspace_id, title, description, status, priority,
                    isolation_mode, approval_policy, discovery_policy_json,
                    write_scope_json, read_scope_json, context_doc_ids_json,
                    assigned_agent_id, preferred_provider,
                    created_by_type, created_by_id, parent_task_id,
                    kanban_column, position_x, position_y, version, metadata_json, created_at, updated_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&task.id)
            .bind(&task.workspace_id)
            .bind(&task.title)
            .bind(&task.description)
            .bind(task.status.as_str())
            .bind(task.priority)
            .bind(task.isolation_mode.as_str())
            .bind(task.approval_policy.as_str())
            .bind(discovery_json)
            .bind(write_json)
            .bind(read_json)
            .bind(doc_ids_json)
            .bind(&task.assigned_agent_id)
            .bind(task.preferred_provider.map(|p| p.as_str()))
            .bind(task.created_by_type.as_str())
            .bind(&task.created_by_id)
            .bind(&task.parent_task_id)
            .bind(&task.kanban_column)
            .bind(task.position_x)
            .bind(task.position_y)
            .bind(task.version)
            .bind(meta_json)
            .bind(fmt_dt(task.created_at))
            .bind(fmt_dt(task.updated_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let edge = TaskEdge {
                id: Uuid::new_v4().to_string(),
                workspace_id: input.workspace_id.clone(),
                from_task_id: parent.id.clone(),
                to_task_id: task.id.clone(),
                kind: input.edge_kind.unwrap_or(EdgeKind::HardDependency),
                condition: None,
                created_at: now,
            };

            sqlx::query(
                r#"
                INSERT INTO task_edges (id, workspace_id, from_task_id, to_task_id, kind, condition, created_at)
                VALUES (?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&edge.id)
            .bind(&edge.workspace_id)
            .bind(&edge.from_task_id)
            .bind(&edge.to_task_id)
            .bind(edge.kind.as_str())
            .bind(&edge.condition)
            .bind(fmt_dt(edge.created_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let actor = if task.created_by_type == TaskAuthorType::Agent {
                format!("agent:{author_id}")
            } else {
                author_id.clone()
            };
            let ev = insert_audit_tx(
                &mut conn,
                &task.workspace_id,
                None,
                Some(&task.id),
                (task.created_by_type == TaskAuthorType::Agent).then_some(author_id.as_str()),
                "task.subtask_created",
                &actor,
                json!({
                    "parent_task_id": parent.id,
                    "title": task.title,
                    "created_by_type": task.created_by_type,
                    "created_by_id": task.created_by_id,
                }),
            )
            .await?;

            Ok((
                CreateSubtaskResult {
                    task,
                    edge,
                    remaining_child_slots: MAX_CHILDREN_PER_PARENT.saturating_sub(existing_count + 1),
                },
                ev,
            ))
        }
        .await;

        match res {
            Ok((created, ev)) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev]);
                Ok(created)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn count_task_children(&self, workspace_id: &str, parent_task_id: &str) -> LokiroResult<usize> {
        let count: i64 = sqlx::query_scalar(
            r#"
            SELECT COUNT(DISTINCT id)
            FROM tasks
            WHERE workspace_id = ?
              AND status <> 'cancelled'
              AND (
                parent_task_id = ?
                OR id IN (
                    SELECT to_task_id FROM task_edges WHERE workspace_id = ? AND from_task_id = ?
                )
              )
            "#,
        )
        .bind(workspace_id)
        .bind(parent_task_id)
        .bind(workspace_id)
        .bind(parent_task_id)
        .fetch_one(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(count.max(0) as usize)
    }

    pub async fn get_task(&self, task_id: &str) -> LokiroResult<TaskNode> {
        let row = sqlx::query("SELECT * FROM tasks WHERE id = ?")
            .bind(task_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("task '{task_id}'")))?;
        row_to_task(&row)
    }

    pub async fn list_tasks(
        &self,
        workspace_id: &str,
        status: Option<TaskStatus>,
    ) -> LokiroResult<Vec<TaskNode>> {
        let rows = if let Some(st) = status {
            sqlx::query(
                "SELECT * FROM tasks WHERE workspace_id = ? AND status = ? ORDER BY priority DESC, created_at ASC",
            )
            .bind(workspace_id)
            .bind(st.as_str())
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        } else {
            sqlx::query(
                "SELECT * FROM tasks WHERE workspace_id = ? ORDER BY priority DESC, created_at ASC",
            )
            .bind(workspace_id)
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        };
        rows.iter().map(row_to_task).collect()
    }

    /// Lists all tasks across all workspaces in a single query to avoid N+1 roundtrips
    /// when aggregating cross-workspace session views.
    pub async fn list_all_workspace_tasks(&self) -> LokiroResult<Vec<TaskNode>> {
        let rows = sqlx::query(
            "SELECT * FROM tasks ORDER BY workspace_id ASC, priority DESC, updated_at DESC, created_at ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        rows.iter().map(row_to_task).collect()
    }

    pub async fn update_task(
        &self,
        task_id: &str,
        patch: TaskUpdatePatch,
    ) -> LokiroResult<TaskNode> {
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<(TaskNode, Vec<AuditEvent>, Vec<String>)> = async {
            let row = sqlx::query("SELECT * FROM tasks WHERE id = ?")
                .bind(task_id)
                .fetch_optional(&mut *conn)
                .await
                .map_err(map_sqlx_err)?
                .ok_or_else(|| LokiroError::NotFound(format!("task '{task_id}'")))?;
            let mut task = row_to_task(&row)?;

            if let Some(exp) = patch.expected_version
                && task.version != exp
            {
                return Err(LokiroError::Conflict(format!(
                    "task '{task_id}' version mismatch: expected {exp}, current {}",
                    task.version
                )));
            }

            let old_status = task.status;
            let status_patched = patch.status.is_some();
            let assigned_patched = patch.assigned_agent_id.is_some();

            if let Some(v) = patch.title {
                task.title = v;
            }
            if let Some(v) = patch.description {
                task.description = v;
            }
            if let Some(v) = patch.status {
                task.status = v;
            }
            if let Some(v) = patch.priority {
                task.priority = v;
            }
            if let Some(v) = patch.isolation_mode {
                task.isolation_mode = v;
            }
            if let Some(v) = patch.approval_policy {
                task.approval_policy = v;
            }
            if let Some(v) = patch.discovery_policy {
                task.discovery_policy = v;
            }
            if let Some(v) = patch.write_scope {
                task.write_scope = v;
            }
            if let Some(v) = patch.read_scope {
                task.read_scope = v;
            }
            if let Some(v) = patch.context_doc_ids {
                task.context_doc_ids = v;
            }
            if let Some(v) = patch.assigned_agent_id {
                task.assigned_agent_id = v;
            }
            if let Some(v) = patch.preferred_provider {
                task.preferred_provider = v;
            }
            if let Some(v) = patch.kanban_column {
                task.kanban_column = v;
            } else if status_patched {
                task.kanban_column = task.status.as_str().to_string();
            }
            if let Some(v) = patch.position_x {
                task.position_x = v;
            }
            if let Some(v) = patch.position_y {
                task.position_y = v;
            }
            if let Some(v) = patch.metadata {
                task.metadata = v;
            }

            let status_changed = task.status != old_status;
            if status_changed
                && !assigned_patched
                && matches!(
                    task.status,
                    TaskStatus::Backlog
                        | TaskStatus::Ready
                        | TaskStatus::Blocked
                        | TaskStatus::Cancelled
                )
            {
                task.assigned_agent_id = None;
            }

            let old_version = task.version;
            task.version += 1;
            let now = Utc::now();
            task.updated_at = now;

            let discovery_json = serde_json::to_string(&task.discovery_policy)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;
            let write_json = serde_json::to_string(&task.write_scope)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;
            let read_json = serde_json::to_string(&task.read_scope)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;
            let doc_ids_json = serde_json::to_string(&task.context_doc_ids)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;
            let meta_json = serde_json::to_string(&task.metadata)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;

            let upd = sqlx::query(
                r#"
                UPDATE tasks SET
                    title = ?, description = ?, status = ?, priority = ?,
                    isolation_mode = ?, approval_policy = ?, discovery_policy_json = ?,
                    write_scope_json = ?, read_scope_json = ?, context_doc_ids_json = ?,
                    assigned_agent_id = ?, preferred_provider = ?, kanban_column = ?,
                    position_x = ?, position_y = ?, version = ?, metadata_json = ?, updated_at = ?
                WHERE id = ? AND version = ?
                "#,
            )
            .bind(&task.title)
            .bind(&task.description)
            .bind(task.status.as_str())
            .bind(task.priority)
            .bind(task.isolation_mode.as_str())
            .bind(task.approval_policy.as_str())
            .bind(discovery_json)
            .bind(write_json)
            .bind(read_json)
            .bind(doc_ids_json)
            .bind(&task.assigned_agent_id)
            .bind(task.preferred_provider.map(|p| p.as_str()))
            .bind(&task.kanban_column)
            .bind(task.position_x)
            .bind(task.position_y)
            .bind(task.version)
            .bind(meta_json)
            .bind(fmt_dt(task.updated_at))
            .bind(&task.id)
            .bind(old_version)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            if upd.rows_affected() == 0 {
                return Err(LokiroError::Conflict(format!(
                    "concurrent modification on task '{task_id}'"
                )));
            }

            let mut events = Vec::new();
            let mut affected_active_runs = Vec::new();

            if status_changed {
                let now_str = fmt_dt(now);

                // Release active file leases, free busy agents, and cancel in-flight runtime jobs when leaving active execution.
                if !matches!(task.status, TaskStatus::Claimed | TaskStatus::Running) {
                    sqlx::query(
                        "UPDATE file_leases SET released_at = ? WHERE task_id = ? AND released_at IS NULL",
                    )
                    .bind(&now_str)
                    .bind(&task.id)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;

                    sqlx::query(
                        "UPDATE agents SET status = 'idle', current_task_id = NULL, last_heartbeat_at = ? WHERE current_task_id = ?",
                    )
                    .bind(&now_str)
                    .bind(&task.id)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;

                    sqlx::query(
                        r#"
                        UPDATE runtime_jobs
                        SET status = 'cancelled',
                            last_error = COALESCE(last_error, ?),
                            updated_at = ?,
                            finished_at = COALESCE(finished_at, ?)
                        WHERE task_id = ? AND status IN ('pending', 'running')
                        "#,
                    )
                    .bind(format!(
                        "superseded by manual task status change to '{}'",
                        task.status.as_str()
                    ))
                    .bind(&now_str)
                    .bind(&now_str)
                    .bind(&task.id)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                }

                // Expire stale pending task_completion approvals whenever a task is not InReview,
                // and expire execution/command approvals if the task is manually moved to Done/Cancelled.
                if task.status != TaskStatus::InReview {
                    let note = format!(
                        "superseded by manual task status change to '{}'",
                        task.status.as_str()
                    );
                    if matches!(task.status, TaskStatus::Done | TaskStatus::Cancelled) {
                        sqlx::query(
                            r#"
                            UPDATE approvals
                            SET status = 'expired',
                                decided_by = 'system',
                                decision_note = ?,
                                decided_at = ?
                            WHERE task_id = ?
                              AND kind IN ('task_completion', 'task_execution', 'command_execution', 'file_conflict_override')
                              AND status = 'pending'
                            "#,
                        )
                        .bind(&note)
                        .bind(&now_str)
                        .bind(&task.id)
                        .execute(&mut *conn)
                        .await
                        .map_err(map_sqlx_err)?;
                    } else {
                        sqlx::query(
                            r#"
                            UPDATE approvals
                            SET status = 'expired',
                                decided_by = 'system',
                                decision_note = ?,
                                decided_at = ?
                            WHERE task_id = ? AND kind = 'task_completion' AND status = 'pending'
                            "#,
                        )
                        .bind(&note)
                        .bind(&now_str)
                        .bind(&task.id)
                        .execute(&mut *conn)
                        .await
                        .map_err(map_sqlx_err)?;
                    }
                }

                // Synchronize run_steps in any active (running / waiting_approval / paused) runs.
                let active_run_rows = sqlx::query(
                    r#"
                    SELECT rs.run_id, wr.status AS run_status
                    FROM run_steps rs
                    INNER JOIN workflow_runs wr ON wr.id = rs.run_id
                    WHERE rs.task_id = ?
                      AND wr.status IN ('running', 'waiting_approval', 'paused')
                    "#,
                )
                .bind(&task.id)
                .fetch_all(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;

                for rrow in &active_run_rows {
                    let rid: String = rrow.get("run_id");
                    let rstatus: String = rrow.get("run_status");
                    match task.status {
                        TaskStatus::Backlog | TaskStatus::Ready | TaskStatus::Blocked => {
                            sqlx::query(
                                r#"
                                UPDATE run_steps
                                SET status = ?, agent_id = NULL, started_at = NULL, finished_at = NULL, error_message = NULL
                                WHERE run_id = ? AND task_id = ?
                                "#,
                            )
                            .bind(task.status.as_str())
                            .bind(&rid)
                            .bind(&task.id)
                            .execute(&mut *conn)
                            .await
                            .map_err(map_sqlx_err)?;
                        }
                        TaskStatus::Done | TaskStatus::Failed | TaskStatus::Cancelled => {
                            sqlx::query(
                                r#"
                                UPDATE run_steps
                                SET status = ?, finished_at = COALESCE(finished_at, ?)
                                WHERE run_id = ? AND task_id = ?
                                "#,
                            )
                            .bind(task.status.as_str())
                            .bind(&now_str)
                            .bind(&rid)
                            .bind(&task.id)
                            .execute(&mut *conn)
                            .await
                            .map_err(map_sqlx_err)?;
                        }
                        TaskStatus::Claimed | TaskStatus::Running | TaskStatus::InReview => {
                            sqlx::query(
                                "UPDATE run_steps SET status = ? WHERE run_id = ? AND task_id = ?",
                            )
                            .bind(task.status.as_str())
                            .bind(&rid)
                            .bind(&task.id)
                            .execute(&mut *conn)
                            .await
                            .map_err(map_sqlx_err)?;
                        }
                    }

                    if rstatus != "paused" {
                        affected_active_runs.push(rid);
                    }
                }

                if matches!(task.status, TaskStatus::Done | TaskStatus::Cancelled)
                    && active_run_rows.is_empty()
                {
                    let _ = unlock_ready_downstream_tx(
                        &mut conn,
                        &task.workspace_id,
                        &task.id,
                        now,
                        &mut events,
                    )
                    .await?;
                }
            }

            let ev = insert_audit_tx(
                &mut conn,
                &task.workspace_id,
                affected_active_runs.first().map(String::as_str),
                Some(&task.id),
                task.assigned_agent_id.as_deref(),
                "task.updated",
                "system",
                json!({
                    "title": task.title,
                    "status": task.status,
                    "previous_status": old_status,
                    "version": task.version,
                }),
            )
            .await?;
            events.push(ev);

            Ok((task, events, affected_active_runs))
        }
        .await;

        match res {
            Ok((task, events, affected_runs)) => {
                commit_tx(conn).await?;
                self.broadcast_events(events);
                for rid in affected_runs {
                    let _ = self.advance_run_waves(&rid).await;
                }
                Ok(task)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn delete_task(&self, task_id: &str) -> LokiroResult<DeleteTaskOutcome> {
        let mut conn = begin_immediate(&self.pool).await?;
        let now = Utc::now();
        let now_str = fmt_dt(now);
        let res: LokiroResult<(Vec<AuditEvent>, Vec<String>, DeleteTaskOutcome)> = async {
            let task_row = sqlx::query("SELECT * FROM tasks WHERE id = ?")
                .bind(task_id)
                .fetch_optional(&mut *conn)
                .await
                .map_err(map_sqlx_err)?
                .ok_or_else(|| LokiroError::NotFound(format!("task '{task_id}'")))?;
            let task = row_to_task(&task_row)?;

            // Collect the full cycle-safe cascade delete set within the same workspace.
            let ws_task_rows = sqlx::query(
                "SELECT id, title, parent_task_id FROM tasks WHERE workspace_id = ? ORDER BY created_at ASC, id ASC",
            )
            .bind(&task.workspace_id)
            .fetch_all(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let mut task_hierarchy_inputs: Vec<(String, Option<String>)> =
                Vec::with_capacity(ws_task_rows.len());
            let mut task_meta_by_id: HashMap<String, (String, Option<String>)> =
                HashMap::with_capacity(ws_task_rows.len());
            for r in &ws_task_rows {
                let id: String = r.get("id");
                let title: String = r.get("title");
                let parent_task_id: Option<String> = r.get("parent_task_id");
                task_meta_by_id.insert(id.clone(), (title, parent_task_id.clone()));
                task_hierarchy_inputs.push((id, parent_task_id));
            }

            let ws_edge_rows = sqlx::query(
                "SELECT from_task_id, to_task_id FROM task_edges WHERE workspace_id = ?",
            )
            .bind(&task.workspace_id)
            .fetch_all(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;
            let edge_inputs: Vec<(String, String)> = ws_edge_rows
                .iter()
                .map(|r| (r.get("from_task_id"), r.get("to_task_id")))
                .collect();

            let deleted_task_ids =
                collect_cascade_delete_task_ids(task_id, &task_hierarchy_inputs, &edge_inputs);
            let delete_set: HashSet<&str> = deleted_task_ids.iter().map(String::as_str).collect();

            // Capture active/suspended runs, surviving external parents, pending worktrees,
            // and pending approval IDs BEFORE ON DELETE CASCADE / SET NULL mutates them.
            let mut has_active_or_paused_run = false;
            let mut affected_active_runs = Vec::new();
            let mut seen_active_runs = HashSet::new();
            let mut orphaned_worktrees = Vec::new();
            let mut expired_approval_ids = Vec::new();
            let mut seen_expired_approvals = HashSet::new();

            for tid in &deleted_task_ids {
                let active_run_rows = sqlx::query(
                    r#"
                    SELECT rs.run_id, wr.status AS run_status
                    FROM run_steps rs
                    INNER JOIN workflow_runs wr ON wr.id = rs.run_id
                    WHERE rs.task_id = ?
                      AND wr.status IN ('running', 'waiting_approval', 'paused')
                    "#,
                )
                .bind(tid)
                .fetch_all(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
                for rrow in &active_run_rows {
                    has_active_or_paused_run = true;
                    let rid: String = rrow.get("run_id");
                    let rstatus: String = rrow.get("run_status");
                    if rstatus != "paused" && seen_active_runs.insert(rid.clone()) {
                        affected_active_runs.push(rid);
                    }
                }

                let wt_rows =
                    sqlx::query("SELECT * FROM pending_worktree_merges WHERE task_id = ?")
                        .bind(tid)
                        .fetch_all(&mut *conn)
                        .await
                        .map_err(map_sqlx_err)?;
                for wrow in &wt_rows {
                    orphaned_worktrees.push(row_to_pending_worktree_merge(wrow)?);
                }

                let app_rows = sqlx::query(
                    "SELECT id FROM approvals WHERE task_id = ? AND status = 'pending'",
                )
                .bind(tid)
                .fetch_all(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
                for arow in &app_rows {
                    let aid: String = arow.get("id");
                    if seen_expired_approvals.insert(aid.clone()) {
                        expired_approval_ids.push(aid);
                    }
                }
            }

            let mut external_parent_ids = Vec::new();
            let mut seen_external_parents = HashSet::new();
            for (from_id, to_id) in &edge_inputs {
                if delete_set.contains(to_id.as_str())
                    && !delete_set.contains(from_id.as_str())
                    && seen_external_parents.insert(from_id.clone())
                {
                    external_parent_ids.push(from_id.clone());
                }
            }

            // Free busy agents, expire pending approvals, and remove workspace-scoped shared
            // sessions BEFORE deleting tasks (and triggering ON DELETE SET NULL / CASCADE).
            let ws_scope = format!("ws:{}", task.workspace_id);
            let ws_prefix = format!("ws:{}:%", task.workspace_id);
            for tid in &deleted_task_ids {
                sqlx::query(
                    "UPDATE agents SET status = 'idle', current_task_id = NULL, last_heartbeat_at = ? WHERE current_task_id = ?",
                )
                .bind(&now_str)
                .bind(tid)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;

                sqlx::query(
                    r#"
                    UPDATE approvals
                    SET status = 'expired',
                        decided_by = 'human_director',
                        decision_note = 'task deleted',
                        decided_at = ?
                    WHERE task_id = ? AND status = 'pending'
                    "#,
                )
                .bind(&now_str)
                .bind(tid)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;

                sqlx::query(
                    r#"
                    DELETE FROM shared_sessions
                    WHERE parent_task_id = ?
                      AND (
                          scope_key = ?
                          OR scope_key LIKE ?
                          OR scope_key IN (SELECT id FROM workflow_runs WHERE workspace_id = ?)
                      )
                    "#,
                )
                .bind(tid)
                .bind(&ws_scope)
                .bind(&ws_prefix)
                .bind(&task.workspace_id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
            }

            // Delete descendants first, then root task, inside the same transaction.
            let mut root_deleted = false;
            for tid in deleted_task_ids.iter().rev() {
                let del = sqlx::query("DELETE FROM tasks WHERE id = ?")
                    .bind(tid)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                if tid == task_id && del.rows_affected() > 0 {
                    root_deleted = true;
                }
            }
            if !root_deleted {
                return Err(LokiroError::NotFound(format!("task '{task_id}'")));
            }

            let cascaded_child_ids: Vec<String> =
                deleted_task_ids.iter().skip(1).cloned().collect();
            let primary_run_id = affected_active_runs.first().map(String::as_str);
            let mut events = Vec::new();

            for child_id in &cascaded_child_ids {
                let (child_title, child_parent_id) = task_meta_by_id
                    .get(child_id)
                    .cloned()
                    .unwrap_or_else(|| (child_id.clone(), None));
                events.push(
                    insert_audit_tx(
                        &mut conn,
                        &task.workspace_id,
                        primary_run_id,
                        Some(child_id.as_str()),
                        None,
                        "task.deleted",
                        "human_director",
                        json!({
                            "task_id": child_id,
                            "title": child_title,
                            "parent_task_id": child_parent_id,
                            "cascaded_from_task_id": task_id,
                        }),
                    )
                    .await?,
                );
            }

            events.push(
                insert_audit_tx(
                    &mut conn,
                    &task.workspace_id,
                    primary_run_id,
                    Some(task_id),
                    None,
                    "task.deleted",
                    "human_director",
                    json!({
                        "task_id": task_id,
                        "title": task.title,
                        "parent_task_id": task.parent_task_id,
                        "deleted_task_ids": deleted_task_ids,
                        "cascaded_child_ids": cascaded_child_ids,
                    }),
                )
                .await?,
            );

            // If outside any active run, unlock surviving external parents whose remaining
            // hard prerequisites are now satisfied.
            if !has_active_or_paused_run {
                for parent_id in &external_parent_ids {
                    let unmet: i64 = sqlx::query_scalar(
                        r#"
                        SELECT COUNT(*)
                        FROM task_edges e
                        INNER JOIN tasks t ON t.id = e.to_task_id
                        WHERE e.workspace_id = ?
                          AND e.from_task_id = ?
                          AND e.kind IN ('hard_dependency', 'artifact_handoff')
                          AND t.status NOT IN ('done', 'cancelled')
                        "#,
                    )
                    .bind(&task.workspace_id)
                    .bind(parent_id)
                    .fetch_one(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;

                    if unmet == 0 {
                        let parent_before = sqlx::query(
                            "SELECT title, status, version FROM tasks WHERE id = ? AND status IN ('backlog', 'blocked')",
                        )
                        .bind(parent_id)
                        .fetch_optional(&mut *conn)
                        .await
                        .map_err(map_sqlx_err)?;

                        if let Some(prow) = parent_before {
                            let parent_title: String = prow.get("title");
                            let prev_status: String = prow.get("status");
                            let prev_version: i64 = prow.get("version");
                            let upd = sqlx::query(
                                "UPDATE tasks SET status = 'ready', kanban_column = 'ready', version = version + 1, updated_at = ? WHERE id = ? AND status IN ('backlog', 'blocked')",
                            )
                            .bind(&now_str)
                            .bind(parent_id)
                            .execute(&mut *conn)
                            .await
                            .map_err(map_sqlx_err)?;
                            if upd.rows_affected() > 0 {
                                events.push(
                                    insert_audit_tx(
                                        &mut conn,
                                        &task.workspace_id,
                                        None,
                                        Some(parent_id),
                                        None,
                                        "task.updated",
                                        "system",
                                        json!({
                                            "title": parent_title,
                                            "status": TaskStatus::Ready,
                                            "previous_status": prev_status,
                                            "version": prev_version + 1,
                                            "reason": "prerequisite_deleted",
                                            "deleted_task_id": task_id,
                                        }),
                                    )
                                    .await?,
                                );
                            }
                        }
                    }
                }
            }

            let outcome = DeleteTaskOutcome {
                workspace_id: task.workspace_id.clone(),
                deleted_task_ids,
                expired_approval_ids,
                orphaned_worktrees,
            };

            Ok((events, affected_active_runs, outcome))
        }
        .await;

        match res {
            Ok((events, affected_runs, outcome)) => {
                commit_tx(conn).await?;
                self.broadcast_events(events);
                for rid in affected_runs {
                    let _ = self.advance_run_waves(&rid).await;
                }
                Ok(outcome)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn create_edge(&self, edge: TaskEdge) -> LokiroResult<TaskEdge> {
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<TaskEdge> = async {
            let to_task = row_to_task(
                &sqlx::query("SELECT * FROM tasks WHERE id = ? AND workspace_id = ?")
                    .bind(&edge.to_task_id)
                    .bind(&edge.workspace_id)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?
                    .ok_or_else(|| LokiroError::NotFound(format!("task '{}'", edge.to_task_id)))?,
            )?;

            let _ = validate_parent_for_child_tx(
                &mut conn,
                &edge.workspace_id,
                &edge.from_task_id,
                to_task.created_by_type,
                &edge.to_task_id,
            )
            .await?;

            sqlx::query(
                r#"
                INSERT INTO task_edges (id, workspace_id, from_task_id, to_task_id, kind, condition, created_at)
                VALUES (?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&edge.id)
            .bind(&edge.workspace_id)
            .bind(&edge.from_task_id)
            .bind(&edge.to_task_id)
            .bind(edge.kind.as_str())
            .bind(&edge.condition)
            .bind(fmt_dt(edge.created_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            Ok(edge)
        }
        .await;

        match res {
            Ok(created) => {
                commit_tx(conn).await?;
                Ok(created)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn list_edges(&self, workspace_id: &str) -> LokiroResult<Vec<TaskEdge>> {
        let rows = sqlx::query(
            "SELECT * FROM task_edges WHERE workspace_id = ? ORDER BY created_at ASC",
        )
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        rows.iter().map(row_to_edge).collect()
    }

    pub async fn delete_edge(&self, edge_id: &str) -> LokiroResult<()> {
        let mut conn = begin_immediate(&self.pool).await?;
        let now = Utc::now();
        let res: LokiroResult<AuditEvent> = async {
            let edge_row = sqlx::query("SELECT * FROM task_edges WHERE id = ?")
                .bind(edge_id)
                .fetch_optional(&mut *conn)
                .await
                .map_err(map_sqlx_err)?
                .ok_or_else(|| LokiroError::NotFound(format!("edge '{edge_id}'")))?;
            let edge = row_to_edge(&edge_row)?;

            let del = sqlx::query("DELETE FROM task_edges WHERE id = ?")
                .bind(edge_id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
            if del.rows_affected() == 0 {
                return Err(LokiroError::NotFound(format!("edge '{edge_id}'")));
            }

            let remaining_same_pair: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM task_edges WHERE workspace_id = ? AND from_task_id = ? AND to_task_id = ?",
            )
            .bind(&edge.workspace_id)
            .bind(&edge.from_task_id)
            .bind(&edge.to_task_id)
            .fetch_one(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let mut cleared_parent = false;
            if remaining_same_pair == 0 {
                let upd = sqlx::query(
                    "UPDATE tasks SET parent_task_id = NULL, version = version + 1, updated_at = ? WHERE id = ? AND workspace_id = ? AND parent_task_id = ?",
                )
                .bind(fmt_dt(now))
                .bind(&edge.to_task_id)
                .bind(&edge.workspace_id)
                .bind(&edge.from_task_id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
                cleared_parent = upd.rows_affected() > 0;
            }

            insert_audit_tx(
                &mut conn,
                &edge.workspace_id,
                None,
                Some(&edge.to_task_id),
                None,
                "task.edge_deleted",
                "human_director",
                json!({
                    "edge_id": edge.id,
                    "from_task_id": edge.from_task_id,
                    "to_task_id": edge.to_task_id,
                    "kind": edge.kind,
                    "cleared_parent_task_id": cleared_parent,
                }),
            )
            .await
        }
        .await;

        match res {
            Ok(ev) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev]);
                Ok(())
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    // -------------------------------------------------------------------------
    // Workflow Runs, RunSteps & Wave Progression
    // -------------------------------------------------------------------------

    /// Persists a new [`WorkflowRun`], materializes its [`RunStep`]s across waves, provisions
    /// compiled [`DiscussionChannel`]s, marks wave 0 tasks `Ready`, and records audit events.
    pub async fn start_run(
        &self,
        workspace_id: &str,
        plan: CompiledPlan,
        triggered_by: &str,
    ) -> LokiroResult<(WorkflowRun, Vec<RunStep>, Vec<DiscussionChannel>)> {
        if plan.has_errors {
            return Err(LokiroError::Validation(
                "cannot start workflow run from a compiled plan containing errors".to_string(),
            ));
        }

        let now = Utc::now();
        let run_id = Uuid::new_v4().to_string();
        let entry_set: HashSet<&str> = plan.entry_task_ids.iter().map(String::as_str).collect();
        let compiled_plan_json = serde_json::to_string(&plan)
            .map_err(|e| LokiroError::Internal(e.to_string()))?;

        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<RunInitTxResult> = async {
            let run = WorkflowRun {
                id: run_id.clone(),
                workspace_id: workspace_id.to_string(),
                plan_hash: plan.plan_hash.clone(),
                compiled_plan: plan.clone(),
                status: if plan.waves.is_empty() {
                    RunStatus::Completed
                } else {
                    RunStatus::Running
                },
                current_wave: 0,
                triggered_by: triggered_by.to_string(),
                started_at: Some(now),
                finished_at: if plan.waves.is_empty() { Some(now) } else { None },
                created_at: now,
            };

            sqlx::query(
                r#"
                INSERT INTO workflow_runs
                    (id, workspace_id, plan_hash, compiled_plan_json, status, current_wave, triggered_by, started_at, finished_at, created_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&run.id)
            .bind(&run.workspace_id)
            .bind(&run.plan_hash)
            .bind(compiled_plan_json)
            .bind(run.status.as_str())
            .bind(run.current_wave as i64)
            .bind(&run.triggered_by)
            .bind(run.started_at.map(fmt_dt))
            .bind(run.finished_at.map(fmt_dt))
            .bind(fmt_dt(run.created_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let mut steps = Vec::new();
            let mut status_updates: Vec<(String, TaskStatus, TaskStatus, usize)> = Vec::new();
            for wave in &plan.waves {
                for lane in &wave.lanes {
                    let task_row = sqlx::query("SELECT status FROM tasks WHERE id = ? AND workspace_id = ?")
                        .bind(&lane.task_id)
                        .bind(workspace_id)
                        .fetch_optional(&mut *conn)
                        .await
                        .map_err(map_sqlx_err)?
                        .ok_or_else(|| LokiroError::NotFound(format!("task '{}'", lane.task_id)))?;
                    let current_status =
                        TaskStatus::from_str(task_row.get::<String, _>("status").as_str())?;

                    let is_already_done =
                        current_status == TaskStatus::Done && !entry_set.contains(lane.task_id.as_str());
                    let step_status = if is_already_done {
                        TaskStatus::Done
                    } else if wave.wave_index == 0 {
                        TaskStatus::Ready
                    } else {
                        TaskStatus::Blocked
                    };

                    if matches!(step_status, TaskStatus::Ready | TaskStatus::Blocked) {
                        let now_str = fmt_dt(now);
                        if matches!(
                            current_status,
                            TaskStatus::Claimed | TaskStatus::Running | TaskStatus::InReview
                        ) {
                            sqlx::query(
                                "UPDATE file_leases SET released_at = ? WHERE task_id = ? AND released_at IS NULL",
                            )
                            .bind(&now_str)
                            .bind(&lane.task_id)
                            .execute(&mut *conn)
                            .await
                            .map_err(map_sqlx_err)?;

                            sqlx::query(
                                "UPDATE agents SET status = 'idle', current_task_id = NULL, last_heartbeat_at = ? WHERE current_task_id = ?",
                            )
                            .bind(&now_str)
                            .bind(&lane.task_id)
                            .execute(&mut *conn)
                            .await
                            .map_err(map_sqlx_err)?;

                            sqlx::query(
                                r#"
                                UPDATE approvals
                                SET status = 'expired',
                                    decided_by = 'system',
                                    decision_note = 'superseded by new workflow run',
                                    decided_at = ?
                                WHERE task_id = ? AND kind = 'task_completion' AND status = 'pending'
                                "#,
                            )
                            .bind(&now_str)
                            .bind(&lane.task_id)
                            .execute(&mut *conn)
                            .await
                            .map_err(map_sqlx_err)?;
                        }

                        sqlx::query(
                            r#"
                            UPDATE tasks
                            SET status = ?, kanban_column = ?, assigned_agent_id = NULL, version = version + 1, updated_at = ?
                            WHERE id = ? AND workspace_id = ?
                            "#,
                        )
                        .bind(step_status.as_str())
                        .bind(step_status.as_str())
                        .bind(&now_str)
                        .bind(&lane.task_id)
                        .bind(workspace_id)
                        .execute(&mut *conn)
                        .await
                        .map_err(map_sqlx_err)?;

                        if current_status != step_status {
                            status_updates.push((
                                lane.task_id.clone(),
                                step_status,
                                current_status,
                                wave.wave_index,
                            ));
                        }
                    }

                    let step = RunStep {
                        id: Uuid::new_v4().to_string(),
                        run_id: run_id.clone(),
                        task_id: lane.task_id.clone(),
                        wave_index: wave.wave_index,
                        lane_index: lane.lane_index,
                        agent_id: None,
                        status: step_status,
                        worktree_path: None,
                        diff_summary: None,
                        handoff_summary: None,
                        error_message: None,
                        started_at: None,
                        finished_at: if is_already_done { Some(now) } else { None },
                    };

                    sqlx::query(
                        r#"
                        INSERT INTO run_steps
                            (id, run_id, task_id, wave_index, lane_index, agent_id, status,
                             worktree_path, diff_summary, handoff_summary, error_message, started_at, finished_at)
                        VALUES (?, ?, ?, ?, ?, NULL, ?, NULL, NULL, NULL, NULL, NULL, ?)
                        "#,
                    )
                    .bind(&step.id)
                    .bind(&step.run_id)
                    .bind(&step.task_id)
                    .bind(step.wave_index as i64)
                    .bind(step.lane_index as i64)
                    .bind(step.status.as_str())
                    .bind(step.finished_at.map(fmt_dt))
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;

                    steps.push(step);
                }
            }

            let mut channels = Vec::new();
            for spec in &plan.channels {
                let channel = DiscussionChannel {
                    id: Uuid::new_v4().to_string(),
                    workspace_id: workspace_id.to_string(),
                    run_id: Some(run_id.clone()),
                    name: spec.name.clone(),
                    topic: spec.topic.clone(),
                    participant_task_ids: spec.participant_task_ids.clone(),
                    message_budget: spec.message_budget,
                    created_at: now,
                };
                let participants_json = serde_json::to_string(&channel.participant_task_ids)
                    .map_err(|e| LokiroError::Internal(e.to_string()))?;
                sqlx::query(
                    r#"
                    INSERT INTO discussion_channels
                        (id, workspace_id, run_id, name, topic, participant_task_ids_json, message_budget, created_at)
                    VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                    "#,
                )
                .bind(&channel.id)
                .bind(&channel.workspace_id)
                .bind(&channel.run_id)
                .bind(&channel.name)
                .bind(&channel.topic)
                .bind(participants_json)
                .bind(i64::from(channel.message_budget))
                .bind(fmt_dt(channel.created_at))
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
                channels.push(channel);
            }

            let mut events = Vec::new();
            events.push(
                insert_audit_tx(
                    &mut conn,
                    workspace_id,
                    Some(&run.id),
                    None,
                    None,
                    "run.started",
                    triggered_by,
                    json!({
                        "plan_hash": run.plan_hash,
                        "wave_count": plan.waves.len(),
                        "task_count": plan.included_task_ids.len(),
                    }),
                )
                .await?,
            );

            for (tid, next_status, prev_status, wave_index) in status_updates {
                events.push(
                    insert_audit_tx(
                        &mut conn,
                        workspace_id,
                        Some(&run.id),
                        Some(&tid),
                        None,
                        "task.updated",
                        "system",
                        json!({
                            "status": next_status,
                            "previous_status": prev_status,
                            "wave_index": wave_index,
                            "reason": "run_started",
                        }),
                    )
                    .await?,
                );
            }

            if !plan.waves.is_empty() {
                events.push(
                    insert_audit_tx(
                        &mut conn,
                        workspace_id,
                        Some(&run.id),
                        None,
                        None,
                        "run.wave_started",
                        triggered_by,
                        json!({ "wave_index": 0 }),
                    )
                    .await?,
                );
            }

            Ok((run, steps, channels, events))
        }
        .await;

        match res {
            Ok((run, _steps, channels, events)) => {
                commit_tx(conn).await?;
                self.broadcast_events(events);
                // In case wave 0 consisted exclusively of already-done non-entry tasks, advance automatically.
                let updated_run = self.advance_run_waves(&run.id).await?;
                let updated_steps = self.list_run_steps(&run.id).await?;
                Ok((updated_run, updated_steps, channels))
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    /// Replaces a running workflow's compiled plan, run steps, and discussion channels after
    /// Stage 1 Top-Down decomposition expands leaf tasks under human nodes.
    pub async fn replan_run_after_decomposition(
        &self,
        run_id: &str,
        new_plan: CompiledPlan,
    ) -> LokiroResult<(WorkflowRun, Vec<RunStep>, Vec<DiscussionChannel>)> {
        let empty = HashSet::new();
        self.replan_run_preserving_progress(run_id, new_plan, &empty)
            .await
    }

    /// Incrementally updates a running workflow's compiled plan, run steps, and discussion
    /// channels while preserving already-claimed/running/in-review/done/failed steps and keeping
    /// `decomposing_task_ids` (plus their ancestors) blocked until their decomposition finishes.
    pub async fn replan_run_preserving_progress(
        &self,
        run_id: &str,
        new_plan: CompiledPlan,
        decomposing_task_ids: &HashSet<String>,
    ) -> LokiroResult<(WorkflowRun, Vec<RunStep>, Vec<DiscussionChannel>)> {
        if new_plan.has_errors {
            return Err(LokiroError::Validation(
                "cannot replan workflow run from a compiled plan containing errors".to_string(),
            ));
        }

        let now = Utc::now();
        let compiled_plan_json = serde_json::to_string(&new_plan)
            .map_err(|e| LokiroError::Internal(e.to_string()))?;

        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<RunInitTxResult> = async {
            let existing = row_to_run(
                &sqlx::query("SELECT * FROM workflow_runs WHERE id = ?")
                    .bind(run_id)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?
                    .ok_or_else(|| LokiroError::NotFound(format!("workflow run '{run_id}'")))?,
            )?;
            if !matches!(existing.status, RunStatus::Running | RunStatus::WaitingApproval) {
                return Err(LokiroError::Conflict(format!(
                    "workflow run '{run_id}' is {:?} and cannot be replanned",
                    existing.status
                )));
            }

            let existing_step_rows = sqlx::query("SELECT * FROM run_steps WHERE run_id = ?")
                .bind(run_id)
                .fetch_all(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
            let mut existing_steps: HashMap<String, RunStep> = HashMap::new();
            for row in &existing_step_rows {
                let s = row_to_run_step(row)?;
                existing_steps.insert(s.task_id.clone(), s);
            }

            // Compute decomposing tasks, all their ancestors (so parents cannot run prematurely),
            // and any partial agent-authored direct children of an actively-decomposing task
            // (so sibling leaves unlock together once that parent finishes decomposing).
            let mut blocked_by_decomposing: HashSet<String> = decomposing_task_ids.clone();
            if !blocked_by_decomposing.is_empty() {
                let mut parents_by_child: HashMap<String, Vec<String>> = HashMap::new();
                let mut agent_children_by_parent: HashMap<String, Vec<String>> = HashMap::new();
                let task_parent_rows = sqlx::query(
                    "SELECT id, parent_task_id, created_by_type FROM tasks WHERE workspace_id = ? AND parent_task_id IS NOT NULL",
                )
                .bind(&existing.workspace_id)
                .fetch_all(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
                for row in &task_parent_rows {
                    let cid: String = row.get("id");
                    let author_type: String = row.get("created_by_type");
                    if let Some(pid) = row.get::<Option<String>, _>("parent_task_id") {
                        parents_by_child.entry(cid.clone()).or_default().push(pid.clone());
                        if author_type == "agent" {
                            agent_children_by_parent.entry(pid).or_default().push(cid);
                        }
                    }
                }
                let edge_rows = sqlx::query(
                    "SELECT from_task_id, to_task_id FROM task_edges WHERE workspace_id = ?",
                )
                .bind(&existing.workspace_id)
                .fetch_all(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
                for row in &edge_rows {
                    let from_id: String = row.get("from_task_id");
                    let to_id: String = row.get("to_task_id");
                    parents_by_child.entry(to_id).or_default().push(from_id);
                }

                let mut queue: Vec<String> = blocked_by_decomposing.iter().cloned().collect();
                while let Some(cid) = queue.pop() {
                    if let Some(pids) = parents_by_child.get(&cid) {
                        for pid in pids {
                            if blocked_by_decomposing.insert(pid.clone()) {
                                queue.push(pid.clone());
                            }
                        }
                    }
                }

                for dec_id in decomposing_task_ids {
                    if let Some(children) = agent_children_by_parent.get(dec_id) {
                        for cid in children {
                            blocked_by_decomposing.insert(cid.clone());
                        }
                    }
                }
            }

            let entry_set: HashSet<&str> = new_plan.entry_task_ids.iter().map(String::as_str).collect();
            let next_status = if !decomposing_task_ids.is_empty() || !new_plan.waves.is_empty() {
                RunStatus::Running
            } else {
                RunStatus::Completed
            };

            sqlx::query("DELETE FROM run_steps WHERE run_id = ?")
                .bind(run_id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;

            let mut steps = Vec::new();
            let mut status_updates: Vec<(String, TaskStatus, TaskStatus, usize)> = Vec::new();
            let mut all_prev_waves_done = true;
            for wave in &new_plan.waves {
                let mut wave_all_done = true;
                for lane in &wave.lanes {
                    let task_row =
                        sqlx::query("SELECT status FROM tasks WHERE id = ? AND workspace_id = ?")
                            .bind(&lane.task_id)
                            .bind(&existing.workspace_id)
                            .fetch_optional(&mut *conn)
                            .await
                            .map_err(map_sqlx_err)?
                            .ok_or_else(|| LokiroError::NotFound(format!("task '{}'", lane.task_id)))?;
                    let current_status =
                        TaskStatus::from_str(task_row.get::<String, _>("status").as_str())?;

                    let preserved = existing_steps.get(&lane.task_id).filter(|prev| {
                        matches!(
                            prev.status,
                            TaskStatus::Claimed
                                | TaskStatus::Running
                                | TaskStatus::InReview
                                | TaskStatus::Done
                                | TaskStatus::Failed
                                | TaskStatus::Cancelled
                        )
                    });

                    let step = if let Some(prev) = preserved {
                        RunStep {
                            id: prev.id.clone(),
                            run_id: run_id.to_string(),
                            task_id: lane.task_id.clone(),
                            wave_index: wave.wave_index,
                            lane_index: lane.lane_index,
                            agent_id: prev.agent_id.clone(),
                            status: prev.status,
                            worktree_path: prev.worktree_path.clone(),
                            diff_summary: prev.diff_summary.clone(),
                            handoff_summary: prev.handoff_summary.clone(),
                            error_message: prev.error_message.clone(),
                            started_at: prev.started_at,
                            finished_at: prev.finished_at,
                        }
                    } else {
                        let is_already_done = current_status == TaskStatus::Done
                            && !entry_set.contains(lane.task_id.as_str());
                        let step_status = if blocked_by_decomposing.contains(&lane.task_id) {
                            TaskStatus::Blocked
                        } else if is_already_done {
                            TaskStatus::Done
                        } else if all_prev_waves_done {
                            TaskStatus::Ready
                        } else {
                            TaskStatus::Blocked
                        };

                        if step_status == TaskStatus::Ready {
                            sqlx::query(
                                "UPDATE tasks SET status = 'ready', kanban_column = 'ready', assigned_agent_id = NULL, version = version + 1, updated_at = ? WHERE id = ? AND workspace_id = ?",
                            )
                            .bind(fmt_dt(now))
                            .bind(&lane.task_id)
                            .bind(&existing.workspace_id)
                            .execute(&mut *conn)
                            .await
                            .map_err(map_sqlx_err)?;
                            if current_status != TaskStatus::Ready {
                                status_updates.push((
                                    lane.task_id.clone(),
                                    TaskStatus::Ready,
                                    current_status,
                                    wave.wave_index,
                                ));
                            }
                        } else if step_status == TaskStatus::Blocked {
                            sqlx::query(
                                "UPDATE tasks SET status = 'blocked', kanban_column = 'blocked', assigned_agent_id = NULL, version = version + 1, updated_at = ? WHERE id = ? AND workspace_id = ?",
                            )
                            .bind(fmt_dt(now))
                            .bind(&lane.task_id)
                            .bind(&existing.workspace_id)
                            .execute(&mut *conn)
                            .await
                            .map_err(map_sqlx_err)?;
                            if current_status != TaskStatus::Blocked {
                                status_updates.push((
                                    lane.task_id.clone(),
                                    TaskStatus::Blocked,
                                    current_status,
                                    wave.wave_index,
                                ));
                            }
                        }

                        RunStep {
                            id: Uuid::new_v4().to_string(),
                            run_id: run_id.to_string(),
                            task_id: lane.task_id.clone(),
                            wave_index: wave.wave_index,
                            lane_index: lane.lane_index,
                            agent_id: None,
                            status: step_status,
                            worktree_path: None,
                            diff_summary: None,
                            handoff_summary: None,
                            error_message: None,
                            started_at: None,
                            finished_at: if is_already_done { Some(now) } else { None },
                        }
                    };

                    sqlx::query(
                        r#"
                        INSERT INTO run_steps
                            (id, run_id, task_id, wave_index, lane_index, agent_id, status,
                             worktree_path, diff_summary, handoff_summary, error_message, started_at, finished_at)
                        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                        "#,
                    )
                    .bind(&step.id)
                    .bind(&step.run_id)
                    .bind(&step.task_id)
                    .bind(step.wave_index as i64)
                    .bind(step.lane_index as i64)
                    .bind(&step.agent_id)
                    .bind(step.status.as_str())
                    .bind(&step.worktree_path)
                    .bind(&step.diff_summary)
                    .bind(&step.handoff_summary)
                    .bind(&step.error_message)
                    .bind(step.started_at.map(fmt_dt))
                    .bind(step.finished_at.map(fmt_dt))
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;

                    if !matches!(step.status, TaskStatus::Done | TaskStatus::Cancelled) {
                        wave_all_done = false;
                    }
                    steps.push(step);
                }
                all_prev_waves_done = all_prev_waves_done && wave_all_done;
            }

            let next_current_wave = steps
                .iter()
                .filter(|s| !matches!(s.status, TaskStatus::Done | TaskStatus::Cancelled))
                .map(|s| s.wave_index)
                .min()
                .unwrap_or_else(|| new_plan.waves.len().saturating_sub(1));

            let finished_at_opt = (next_status == RunStatus::Completed).then_some(fmt_dt(now));
            sqlx::query(
                "UPDATE workflow_runs SET plan_hash = ?, compiled_plan_json = ?, status = ?, current_wave = ?, finished_at = COALESCE(?, finished_at) WHERE id = ?",
            )
            .bind(&new_plan.plan_hash)
            .bind(compiled_plan_json)
            .bind(next_status.as_str())
            .bind(next_current_wave as i64)
            .bind(&finished_at_opt)
            .bind(run_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let mut channels = Vec::new();
            for spec in &new_plan.channels {
                let channel = DiscussionChannel {
                    id: Uuid::new_v4().to_string(),
                    workspace_id: existing.workspace_id.clone(),
                    run_id: Some(run_id.to_string()),
                    name: spec.name.clone(),
                    topic: spec.topic.clone(),
                    participant_task_ids: spec.participant_task_ids.clone(),
                    message_budget: spec.message_budget,
                    created_at: now,
                };
                let participants_json = serde_json::to_string(&channel.participant_task_ids)
                    .map_err(|e| LokiroError::Internal(e.to_string()))?;
                sqlx::query(
                    r#"
                    INSERT INTO discussion_channels
                        (id, workspace_id, run_id, name, topic, participant_task_ids_json, message_budget, created_at)
                    VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                    ON CONFLICT (workspace_id, run_id, name) DO UPDATE SET
                        topic = excluded.topic,
                        participant_task_ids_json = excluded.participant_task_ids_json,
                        message_budget = excluded.message_budget
                    "#,
                )
                .bind(&channel.id)
                .bind(&channel.workspace_id)
                .bind(&channel.run_id)
                .bind(&channel.name)
                .bind(&channel.topic)
                .bind(participants_json)
                .bind(i64::from(channel.message_budget))
                .bind(fmt_dt(channel.created_at))
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
                channels.push(channel);
            }

            let mut events = Vec::new();
            events.push(
                insert_audit_tx(
                    &mut conn,
                    &existing.workspace_id,
                    Some(run_id),
                    None,
                    None,
                    "run.recompiled_after_decompose",
                    "system",
                    json!({
                        "plan_hash": new_plan.plan_hash,
                        "wave_count": new_plan.waves.len(),
                        "task_count": new_plan.included_task_ids.len(),
                        "leaf_count": new_plan.leaf_task_ids.len(),
                        "decomposing_remaining": decomposing_task_ids.len(),
                    }),
                )
                .await?,
            );

            for (tid, next_status, prev_status, wave_index) in status_updates {
                events.push(
                    insert_audit_tx(
                        &mut conn,
                        &existing.workspace_id,
                        Some(run_id),
                        Some(&tid),
                        None,
                        "task.updated",
                        "system",
                        json!({
                            "status": next_status,
                            "previous_status": prev_status,
                            "wave_index": wave_index,
                            "reason": "run_replanned",
                        }),
                    )
                    .await?,
                );
            }

            let has_ready_in_wave = steps
                .iter()
                .any(|s| s.wave_index == next_current_wave && s.status == TaskStatus::Ready);
            if next_status == RunStatus::Completed {
                events.push(
                    insert_audit_tx(
                        &mut conn,
                        &existing.workspace_id,
                        Some(run_id),
                        None,
                        None,
                        "run.completed",
                        "system",
                        json!({ "total_waves": new_plan.waves.len() }),
                    )
                    .await?,
                );
            } else if !new_plan.waves.is_empty() && has_ready_in_wave {
                events.push(
                    insert_audit_tx(
                        &mut conn,
                        &existing.workspace_id,
                        Some(run_id),
                        None,
                        None,
                        "run.wave_started",
                        "system",
                        json!({ "wave_index": next_current_wave }),
                    )
                    .await?,
                );
            }

            let updated_run = row_to_run(
                &sqlx::query("SELECT * FROM workflow_runs WHERE id = ?")
                    .bind(run_id)
                    .fetch_one(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?,
            )?;

            Ok((updated_run, steps, channels, events))
        }
        .await;

        match res {
            Ok((run, _steps, channels, events)) => {
                commit_tx(conn).await?;
                self.broadcast_events(events);
                let updated_run = if decomposing_task_ids.is_empty() {
                    self.advance_run_waves(&run.id).await?
                } else {
                    run
                };
                let updated_steps = self.list_run_steps(&updated_run.id).await?;
                Ok((updated_run, updated_steps, channels))
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn get_run(&self, run_id: &str) -> LokiroResult<WorkflowRun> {
        let row = sqlx::query("SELECT * FROM workflow_runs WHERE id = ?")
            .bind(run_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("workflow run '{run_id}'")))?;
        row_to_run(&row)
    }

    pub async fn list_runs(&self, workspace_id: &str) -> LokiroResult<Vec<WorkflowRun>> {
        let rows = sqlx::query(
            "SELECT * FROM workflow_runs WHERE workspace_id = ? ORDER BY created_at DESC",
        )
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        rows.iter().map(row_to_run).collect()
    }

    pub async fn list_run_steps(&self, run_id: &str) -> LokiroResult<Vec<RunStep>> {
        let rows = sqlx::query(
            "SELECT * FROM run_steps WHERE run_id = ? ORDER BY wave_index ASC, lane_index ASC",
        )
        .bind(run_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        rows.iter().map(row_to_run_step).collect()
    }

    /// Returns the most recent `(handoff_summary, diff_summary)` across completed or handed-off
    /// workflow steps in `workspace_id` for each requested task id.
    pub async fn latest_task_handoffs(
        &self,
        workspace_id: &str,
        task_ids: &[String],
    ) -> LokiroResult<HashMap<String, (Option<String>, Option<String>)>> {
        let mut out = HashMap::new();
        if task_ids.is_empty() {
            return Ok(out);
        }
        let target_set: HashSet<&str> = task_ids.iter().map(String::as_str).collect();
        let rows = sqlx::query(
            r#"
            SELECT rs.task_id, rs.handoff_summary, rs.diff_summary
            FROM run_steps rs
            JOIN workflow_runs wr ON wr.id = rs.run_id
            WHERE wr.workspace_id = ?
              AND (rs.handoff_summary IS NOT NULL OR rs.diff_summary IS NOT NULL)
            ORDER BY COALESCE(rs.finished_at, rs.started_at, wr.created_at) DESC, rs.id DESC
            "#,
        )
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;

        for row in rows {
            let tid: String = row.try_get("task_id").map_err(map_sqlx_err)?;
            if !target_set.contains(tid.as_str()) {
                continue;
            }
            if out.contains_key(&tid) {
                continue;
            }
            let handoff_summary: Option<String> =
                row.try_get("handoff_summary").map_err(map_sqlx_err)?;
            let diff_summary: Option<String> =
                row.try_get("diff_summary").map_err(map_sqlx_err)?;
            out.insert(tid, (handoff_summary, diff_summary));
        }
        Ok(out)
    }

    pub async fn update_run_step_worktree(
        &self,
        run_id: &str,
        task_id: &str,
        worktree_path: &str,
    ) -> LokiroResult<()> {
        sqlx::query("UPDATE run_steps SET worktree_path = ? WHERE run_id = ? AND task_id = ?")
            .bind(worktree_path)
            .bind(run_id)
            .bind(task_id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        Ok(())
    }

    pub async fn update_run_status(
        &self,
        run_id: &str,
        new_status: RunStatus,
        actor: &str,
    ) -> LokiroResult<WorkflowRun> {
        let now = Utc::now();
        let now_str = fmt_dt(now);
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<(WorkflowRun, Vec<AuditEvent>)> = async {
            let run = row_to_run(
                &sqlx::query("SELECT * FROM workflow_runs WHERE id = ?")
                    .bind(run_id)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?
                    .ok_or_else(|| LokiroError::NotFound(format!("workflow run '{run_id}'")))?,
            )?;

            if matches!(
                run.status,
                RunStatus::Completed | RunStatus::Failed | RunStatus::Cancelled
            ) && new_status != run.status
            {
                return Err(LokiroError::Conflict(format!(
                    "workflow run '{run_id}' is already {:?} and cannot transition to {:?}",
                    run.status, new_status
                )));
            }

            let finished_at = matches!(
                new_status,
                RunStatus::Completed | RunStatus::Failed | RunStatus::Cancelled
            )
            .then_some(now);

            sqlx::query("UPDATE workflow_runs SET status = ?, finished_at = COALESCE(?, finished_at) WHERE id = ?")
                .bind(new_status.as_str())
                .bind(finished_at.map(fmt_dt))
                .bind(run_id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;

            let mut events = Vec::new();

            if matches!(new_status, RunStatus::Cancelled | RunStatus::Failed) {
                cleanup_terminated_run_tx(
                    &mut conn,
                    &run,
                    new_status,
                    actor,
                    &now_str,
                    &mut events,
                )
                .await?;
            }

            let event_type = match new_status {
                RunStatus::Paused => "run.paused",
                RunStatus::Running => "run.resumed",
                RunStatus::WaitingApproval => "run.waiting_approval",
                RunStatus::Cancelled => "run.cancelled",
                RunStatus::Completed => "run.completed",
                RunStatus::Failed => "run.failed",
                _ => "run.status_changed",
            };

            let ev = insert_audit_tx(
                &mut conn,
                &run.workspace_id,
                Some(run_id),
                None,
                None,
                event_type,
                actor,
                json!({ "status": new_status }),
            )
            .await?;
            events.push(ev);

            let updated = row_to_run(
                &sqlx::query("SELECT * FROM workflow_runs WHERE id = ?")
                    .bind(run_id)
                    .fetch_one(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?,
            )?;

            Ok((updated, events))
        }
        .await;

        match res {
            Ok((updated, events)) => {
                commit_tx(conn).await?;
                self.broadcast_events(events);
                if new_status == RunStatus::Running {
                    return self.advance_run_waves(run_id).await;
                }
                Ok(updated)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    /// Evaluates whether the active wave of `run_id` has completed and advances to the next wave
    /// (or completes the run if all waves are done). Also keeps `RunStatus::WaitingApproval`
    /// synchronized when the active wave is solely waiting on human review gates.
    pub async fn advance_run_waves(&self, run_id: &str) -> LokiroResult<WorkflowRun> {
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<(WorkflowRun, Vec<AuditEvent>)> = async {
            let mut events = Vec::new();
            loop {
                let run = row_to_run(
                    &sqlx::query("SELECT * FROM workflow_runs WHERE id = ?")
                        .bind(run_id)
                        .fetch_optional(&mut *conn)
                        .await
                        .map_err(map_sqlx_err)?
                        .ok_or_else(|| LokiroError::NotFound(format!("workflow run '{run_id}'")))?,
                )?;

                if !matches!(run.status, RunStatus::Running | RunStatus::WaitingApproval) {
                    return Ok((run, events));
                }

                let step_rows = sqlx::query(
                    "SELECT * FROM run_steps WHERE run_id = ? ORDER BY wave_index ASC, lane_index ASC",
                )
                .bind(run_id)
                .fetch_all(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
                let steps: Vec<RunStep> = step_rows
                    .iter()
                    .map(row_to_run_step)
                    .collect::<LokiroResult<_>>()?;

                let wave_steps: Vec<&RunStep> = steps
                    .iter()
                    .filter(|s| s.wave_index == run.current_wave)
                    .collect();

                if wave_steps.iter().any(|s| s.status == TaskStatus::Failed) {
                    let now = Utc::now();
                    let now_str = fmt_dt(now);
                    sqlx::query(
                        "UPDATE workflow_runs SET status = 'failed', finished_at = ? WHERE id = ?",
                    )
                    .bind(&now_str)
                    .bind(run_id)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                    cleanup_terminated_run_tx(
                        &mut conn,
                        &run,
                        RunStatus::Failed,
                        "system",
                        &now_str,
                        &mut events,
                    )
                    .await?;
                    events.push(
                        insert_audit_tx(
                            &mut conn,
                            &run.workspace_id,
                            Some(run_id),
                            None,
                            None,
                            "run.failed",
                            "system",
                            json!({ "wave_index": run.current_wave }),
                        )
                        .await?,
                    );
                    let updated = row_to_run(
                        &sqlx::query("SELECT * FROM workflow_runs WHERE id = ?")
                            .bind(run_id)
                            .fetch_one(&mut *conn)
                            .await
                            .map_err(map_sqlx_err)?,
                    )?;
                    return Ok((updated, events));
                }

                let wave_all_done = wave_steps
                    .iter()
                    .all(|s| matches!(s.status, TaskStatus::Done | TaskStatus::Cancelled));

                if !wave_steps.is_empty() && !wave_all_done {
                    let has_in_review = wave_steps.iter().any(|s| s.status == TaskStatus::InReview);
                    let has_runnable = wave_steps.iter().any(|s| {
                        matches!(
                            s.status,
                            TaskStatus::Ready | TaskStatus::Claimed | TaskStatus::Running
                        )
                    });
                    let only_done_or_review = wave_steps.iter().all(|s| {
                        matches!(
                            s.status,
                            TaskStatus::Done | TaskStatus::Cancelled | TaskStatus::InReview
                        )
                    });

                    if has_in_review && only_done_or_review {
                        if run.status != RunStatus::WaitingApproval {
                            sqlx::query(
                                "UPDATE workflow_runs SET status = 'waiting_approval' WHERE id = ?",
                            )
                            .bind(run_id)
                            .execute(&mut *conn)
                            .await
                            .map_err(map_sqlx_err)?;
                            events.push(
                                insert_audit_tx(
                                    &mut conn,
                                    &run.workspace_id,
                                    Some(run_id),
                                    None,
                                    None,
                                    "run.waiting_approval",
                                    "system",
                                    json!({
                                        "wave_index": run.current_wave,
                                        "status": RunStatus::WaitingApproval,
                                    }),
                                )
                                .await?,
                            );
                            let updated = row_to_run(
                                &sqlx::query("SELECT * FROM workflow_runs WHERE id = ?")
                                    .bind(run_id)
                                    .fetch_one(&mut *conn)
                                    .await
                                    .map_err(map_sqlx_err)?,
                            )?;
                            return Ok((updated, events));
                        }
                    } else if run.status == RunStatus::WaitingApproval
                        && (!has_in_review || has_runnable)
                    {
                        sqlx::query("UPDATE workflow_runs SET status = 'running' WHERE id = ?")
                            .bind(run_id)
                            .execute(&mut *conn)
                            .await
                            .map_err(map_sqlx_err)?;
                        events.push(
                            insert_audit_tx(
                                &mut conn,
                                &run.workspace_id,
                                Some(run_id),
                                None,
                                None,
                                "run.resumed",
                                "system",
                                json!({
                                    "wave_index": run.current_wave,
                                    "status": RunStatus::Running,
                                }),
                            )
                            .await?,
                        );
                        let updated = row_to_run(
                            &sqlx::query("SELECT * FROM workflow_runs WHERE id = ?")
                                .bind(run_id)
                                .fetch_one(&mut *conn)
                                .await
                                .map_err(map_sqlx_err)?,
                        )?;
                        return Ok((updated, events));
                    }

                    return Ok((run, events));
                }

                // Never advance to the next wave or complete the run while any task in the
                // current wave still has a pending worktree merge, an active/escalated merge
                // conflict, or an unresolved `file_conflict_override` approval.
                if !wave_steps.is_empty() {
                    let wave_task_ids: std::collections::HashSet<&str> =
                        wave_steps.iter().map(|s| s.task_id.as_str()).collect();

                    let pending_merge_task_ids: Vec<String> = sqlx::query_scalar(
                        "SELECT task_id FROM pending_worktree_merges WHERE run_id = ?",
                    )
                    .bind(run_id)
                    .fetch_all(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                    let has_pending_merge = pending_merge_task_ids
                        .iter()
                        .any(|tid| wave_task_ids.contains(tid.as_str()));

                    let conflict_rows: Vec<(String, String)> = sqlx::query_as(
                        "SELECT incoming_task_id, status FROM worktree_merge_conflicts WHERE run_id = ? AND status IN ('resolving', 'escalated')",
                    )
                    .bind(run_id)
                    .fetch_all(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                    let mut has_resolving_conflict = false;
                    let mut has_escalated_conflict = false;
                    for (incoming_task_id, status) in conflict_rows {
                        if wave_task_ids.contains(incoming_task_id.as_str()) {
                            match status.as_str() {
                                "resolving" => has_resolving_conflict = true,
                                "escalated" => has_escalated_conflict = true,
                                _ => {}
                            }
                        }
                    }

                    let pending_override_count: i64 = sqlx::query_scalar(
                        "SELECT COUNT(*) FROM approvals WHERE run_id = ? AND kind = 'file_conflict_override' AND status = 'pending'",
                    )
                    .bind(run_id)
                    .fetch_one(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                    let has_pending_conflict_override = pending_override_count > 0;

                    if has_pending_merge
                        || has_resolving_conflict
                        || has_escalated_conflict
                        || has_pending_conflict_override
                    {
                        if !has_resolving_conflict
                            && (has_escalated_conflict || has_pending_conflict_override)
                        {
                            if run.status != RunStatus::WaitingApproval {
                                sqlx::query(
                                    "UPDATE workflow_runs SET status = 'waiting_approval' WHERE id = ?",
                                )
                                .bind(run_id)
                                .execute(&mut *conn)
                                .await
                                .map_err(map_sqlx_err)?;
                                events.push(
                                    insert_audit_tx(
                                        &mut conn,
                                        &run.workspace_id,
                                        Some(run_id),
                                        None,
                                        None,
                                        "run.waiting_approval",
                                        "system",
                                        json!({
                                            "wave_index": run.current_wave,
                                            "status": RunStatus::WaitingApproval,
                                            "reason": "worktree_merge_conflict",
                                        }),
                                    )
                                    .await?,
                                );
                                let updated = row_to_run(
                                    &sqlx::query("SELECT * FROM workflow_runs WHERE id = ?")
                                        .bind(run_id)
                                        .fetch_one(&mut *conn)
                                        .await
                                        .map_err(map_sqlx_err)?,
                                )?;
                                return Ok((updated, events));
                            }
                        } else if run.status == RunStatus::WaitingApproval {
                            sqlx::query("UPDATE workflow_runs SET status = 'running' WHERE id = ?")
                                .bind(run_id)
                                .execute(&mut *conn)
                                .await
                                .map_err(map_sqlx_err)?;
                            events.push(
                                insert_audit_tx(
                                    &mut conn,
                                    &run.workspace_id,
                                    Some(run_id),
                                    None,
                                    None,
                                    "run.resumed",
                                    "system",
                                    json!({
                                        "wave_index": run.current_wave,
                                        "status": RunStatus::Running,
                                    }),
                                )
                                .await?,
                            );
                            let updated = row_to_run(
                                &sqlx::query("SELECT * FROM workflow_runs WHERE id = ?")
                                    .bind(run_id)
                                    .fetch_one(&mut *conn)
                                    .await
                                    .map_err(map_sqlx_err)?,
                            )?;
                            return Ok((updated, events));
                        }

                        return Ok((run, events));
                    }
                }

                let next_wave = run.current_wave + 1;
                if next_wave >= run.compiled_plan.waves.len() {
                    let now = Utc::now();
                    sqlx::query(
                        "UPDATE workflow_runs SET status = 'completed', finished_at = ? WHERE id = ?",
                    )
                    .bind(fmt_dt(now))
                    .bind(run_id)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                    events.push(
                        insert_audit_tx(
                            &mut conn,
                            &run.workspace_id,
                            Some(run_id),
                            None,
                            None,
                            "run.completed",
                            "system",
                            json!({ "total_waves": run.compiled_plan.waves.len() }),
                        )
                        .await?,
                    );
                    let updated = row_to_run(
                        &sqlx::query("SELECT * FROM workflow_runs WHERE id = ?")
                            .bind(run_id)
                            .fetch_one(&mut *conn)
                            .await
                            .map_err(map_sqlx_err)?,
                    )?;
                    return Ok((updated, events));
                }

                let now = Utc::now();
                let now_str = fmt_dt(now);
                sqlx::query(
                    "UPDATE workflow_runs SET status = 'running', current_wave = ? WHERE id = ?",
                )
                .bind(next_wave as i64)
                .bind(run_id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;

                for step in steps.iter().filter(|s| s.wave_index == next_wave) {
                    if matches!(step.status, TaskStatus::Done | TaskStatus::Cancelled) {
                        continue;
                    }
                    let task_status_opt: Option<String> = sqlx::query_scalar(
                        "SELECT status FROM tasks WHERE id = ?",
                    )
                    .bind(&step.task_id)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                    if let Some(ref ts) = task_status_opt
                        && matches!(ts.as_str(), "done" | "cancelled")
                    {
                        sqlx::query(
                            "UPDATE run_steps SET status = ?, finished_at = COALESCE(finished_at, ?) WHERE id = ?",
                        )
                        .bind(ts)
                        .bind(&now_str)
                        .bind(&step.id)
                        .execute(&mut *conn)
                        .await
                        .map_err(map_sqlx_err)?;
                        events.push(
                            insert_audit_tx(
                                &mut conn,
                                &run.workspace_id,
                                Some(run_id),
                                Some(&step.task_id),
                                None,
                                "task.updated",
                                "system",
                                json!({
                                    "status": ts,
                                    "previous_status": step.status,
                                    "wave_index": next_wave,
                                    "reason": "wave_unlocked",
                                }),
                            )
                            .await?,
                        );
                        continue;
                    }
                    let step_upd = sqlx::query(
                        "UPDATE run_steps SET status = 'ready' WHERE id = ? AND status IN ('blocked', 'backlog')",
                    )
                    .bind(&step.id)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                    if step_upd.rows_affected() > 0 || step.status == TaskStatus::Ready {
                        let task_upd = sqlx::query(
                            "UPDATE tasks SET status = 'ready', kanban_column = 'ready', assigned_agent_id = NULL, version = version + 1, updated_at = ? WHERE id = ? AND status IN ('blocked', 'backlog', 'ready')",
                        )
                        .bind(&now_str)
                        .bind(&step.task_id)
                        .execute(&mut *conn)
                        .await
                        .map_err(map_sqlx_err)?;
                        let prev_task_status = task_status_opt.as_deref();
                        let task_changed =
                            task_upd.rows_affected() > 0 && prev_task_status != Some("ready");
                        let step_changed = step_upd.rows_affected() > 0;
                        if task_changed || step_changed {
                            let prev_status = prev_task_status
                                .filter(|s| *s != "ready")
                                .unwrap_or(step.status.as_str());
                            events.push(
                                insert_audit_tx(
                                    &mut conn,
                                    &run.workspace_id,
                                    Some(run_id),
                                    Some(&step.task_id),
                                    None,
                                    "task.updated",
                                    "system",
                                    json!({
                                        "status": TaskStatus::Ready,
                                        "previous_status": prev_status,
                                        "wave_index": next_wave,
                                        "reason": "wave_unlocked",
                                    }),
                                )
                                .await?,
                            );
                        }
                    }
                }

                events.push(
                    insert_audit_tx(
                        &mut conn,
                        &run.workspace_id,
                        Some(run_id),
                        None,
                        None,
                        "run.wave_started",
                        "system",
                        json!({ "wave_index": next_wave }),
                    )
                    .await?,
                );
            }
        }
        .await;

        match res {
            Ok((run, events)) => {
                commit_tx(conn).await?;
                self.broadcast_events(events);
                Ok(run)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn list_ready_tasks(
        &self,
        workspace_id: &str,
        run_id: Option<&str>,
        preferred_provider: Option<AgentProvider>,
        limit: Option<usize>,
    ) -> LokiroResult<Vec<TaskNode>> {
        let mut tasks = if let Some(rid) = run_id {
            let rows = sqlx::query(
                r#"
                SELECT t.*
                FROM tasks t
                INNER JOIN run_steps rs ON rs.task_id = t.id
                WHERE t.workspace_id = ?
                  AND rs.run_id = ?
                  AND rs.status = 'ready'
                  AND t.status = 'ready'
                ORDER BY t.priority DESC, t.created_at ASC
                "#,
            )
            .bind(workspace_id)
            .bind(rid)
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
            rows.iter()
                .map(row_to_task)
                .collect::<LokiroResult<Vec<_>>>()?
        } else {
            self.list_tasks(workspace_id, Some(TaskStatus::Ready))
                .await?
        };

        if let Some(prov) = preferred_provider {
            tasks.retain(|t| t.preferred_provider.is_none() || t.preferred_provider == Some(prov));
        }
        if let Some(lim) = limit {
            tasks.truncate(lim);
        }
        Ok(tasks)
    }

    /// Atomically claims a `Ready` task (and optional `RunStep`) inside a single `BEGIN IMMEDIATE`
    /// SQLite transaction, enforcing upstream readiness and non-overlapping active `file_leases`.
    pub async fn claim_task_atomic(
        &self,
        workspace_id: &str,
        run_id: Option<&str>,
        task_id: &str,
        agent_id: &str,
        lease_ttl_seconds: Option<u64>,
    ) -> LokiroResult<ClaimedTaskResult> {
        let now = Utc::now();
        let ttl_secs = lease_ttl_seconds.unwrap_or(300).clamp(1, 3600) as i64;
        let expires_at = now + ChronoDuration::seconds(ttl_secs);

        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<ClaimedTaskResult> = async {
            // 1. Verify Agent Registration
            let agent_row = sqlx::query(
                "SELECT * FROM agents WHERE id = ? AND workspace_id = ?",
            )
            .bind(agent_id)
            .bind(workspace_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("agent '{agent_id}'")))?;
            let agent = row_to_agent(&agent_row)?;
            if !matches!(agent.status, AgentStatus::Idle | AgentStatus::Busy) {
                return Err(LokiroError::Conflict(format!(
                    "agent '{agent_id}' is {:?} and cannot claim tasks",
                    agent.status
                )));
            }

            // 2. Resolve effective run_id (explicit or active run containing this task) & verify RunStep readiness
            let effective_run_id = resolve_active_run_for_task_tx(
                &mut conn,
                workspace_id,
                task_id,
                run_id,
                true,
            )
            .await?;

            if let Some(ref rid) = effective_run_id {
                let run_row = sqlx::query(
                    "SELECT * FROM workflow_runs WHERE id = ? AND workspace_id = ?",
                )
                .bind(rid)
                .bind(workspace_id)
                .fetch_optional(&mut *conn)
                .await
                .map_err(map_sqlx_err)?
                .ok_or_else(|| LokiroError::NotFound(format!("workflow run '{rid}'")))?;
                let run = row_to_run(&run_row)?;
                if run.status != RunStatus::Running {
                    return Err(LokiroError::Conflict(format!(
                        "workflow run '{rid}' is {:?}, not running",
                        run.status
                    )));
                }

                let step_row = sqlx::query(
                    "SELECT * FROM run_steps WHERE run_id = ? AND task_id = ?",
                )
                .bind(rid)
                .bind(task_id)
                .fetch_optional(&mut *conn)
                .await
                .map_err(map_sqlx_err)?
                .ok_or_else(|| {
                    LokiroError::NotFound(format!("run step for task '{task_id}' in run '{rid}'"))
                })?;
                let step = row_to_run_step(&step_row)?;
                if step.status != TaskStatus::Ready || step.agent_id.is_some() {
                    return Err(LokiroError::Conflict(format!(
                        "run step for task '{task_id}' is not ready (status: {:?})",
                        step.status
                    )));
                }
            }

            // 3. Verify Task is Ready & unassigned
            let task_row = sqlx::query(
                "SELECT * FROM tasks WHERE id = ? AND workspace_id = ?",
            )
            .bind(task_id)
            .bind(workspace_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("task '{task_id}'")))?;
            let task = row_to_task(&task_row)?;

            if task.status != TaskStatus::Ready || task.assigned_agent_id.is_some() {
                return Err(LokiroError::Conflict(format!(
                    "task '{task_id}' is not ready for claiming (status: {:?})",
                    task.status
                )));
            }

            // 4. Verify zero unmet child prerequisites (unified Bottom-Up execution: children -> parent)
            let unmet_rows = sqlx::query(
                r#"
                SELECT t.id, t.status
                FROM task_edges e
                INNER JOIN tasks t ON t.id = e.to_task_id
                WHERE e.workspace_id = ?
                  AND e.from_task_id = ?
                  AND e.kind IN ('hard_dependency', 'artifact_handoff')
                  AND t.status NOT IN ('done', 'cancelled')
                "#,
            )
            .bind(workspace_id)
            .bind(task_id)
            .fetch_all(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            if let Some(unmet) = unmet_rows.first() {
                let uid: String = unmet.get("id");
                return Err(LokiroError::Conflict(format!(
                    "task '{task_id}' has unmet child prerequisite task '{uid}'"
                )));
            }

            // 5. Verify no overlapping active file_leases and acquire lease(s) for SharedLock
            let mut acquired_leases = Vec::new();
            if task.isolation_mode == IsolationMode::SharedLock {
                let claim_patterns: Vec<String> = if task.write_scope.is_empty() {
                    vec!["**/*".to_string()]
                } else {
                    task.write_scope
                        .iter()
                        .map(|p| normalize_scope_pattern(p))
                        .collect()
                };

                let active_rows = sqlx::query(
                    r#"
                    SELECT * FROM file_leases
                    WHERE workspace_id = ?
                      AND task_id <> ?
                      AND released_at IS NULL
                      AND expires_at > ?
                    "#,
                )
                .bind(workspace_id)
                .bind(task_id)
                .bind(fmt_dt(now))
                .fetch_all(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;

                for row in &active_rows {
                    let lease = row_to_lease(row)?;
                    if scopes_overlap(&claim_patterns, std::slice::from_ref(&lease.glob_pattern)) {
                        return Err(LokiroError::LeaseDenied(format!(
                            "write_scope {:?} overlaps active lease '{}' held by agent '{}' on task '{}'",
                            claim_patterns, lease.glob_pattern, lease.agent_id, lease.task_id
                        )));
                    }
                }

                for pattern in claim_patterns {
                    let lease = FileLease {
                        id: Uuid::new_v4().to_string(),
                        workspace_id: workspace_id.to_string(),
                        run_id: effective_run_id.clone(),
                        task_id: task_id.to_string(),
                        agent_id: agent_id.to_string(),
                        glob_pattern: pattern,
                        exclusive: true,
                        acquired_at: now,
                        expires_at,
                    };
                    sqlx::query(
                        r#"
                        INSERT INTO file_leases
                            (id, workspace_id, run_id, task_id, agent_id, glob_pattern, exclusive, acquired_at, expires_at, released_at)
                        VALUES (?, ?, ?, ?, ?, ?, 1, ?, ?, NULL)
                        "#,
                    )
                    .bind(&lease.id)
                    .bind(&lease.workspace_id)
                    .bind(&lease.run_id)
                    .bind(&lease.task_id)
                    .bind(&lease.agent_id)
                    .bind(&lease.glob_pattern)
                    .bind(fmt_dt(lease.acquired_at))
                    .bind(fmt_dt(lease.expires_at))
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                    acquired_leases.push(lease);
                }
            }

            // 6. Atomic state transition
            let upd_task = sqlx::query(
                r#"
                UPDATE tasks
                SET status = 'claimed', kanban_column = 'claimed', assigned_agent_id = ?, version = version + 1, updated_at = ?
                WHERE id = ? AND workspace_id = ? AND status = 'ready' AND assigned_agent_id IS NULL
                "#,
            )
            .bind(agent_id)
            .bind(fmt_dt(now))
            .bind(task_id)
            .bind(workspace_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            if upd_task.rows_affected() != 1 {
                return Err(LokiroError::Conflict(format!(
                    "task '{task_id}' was claimed concurrently"
                )));
            }

            let updated_step = if let Some(ref rid) = effective_run_id {
                let upd_step = sqlx::query(
                    r#"
                    UPDATE run_steps
                    SET status = 'running', agent_id = ?, started_at = ?
                    WHERE run_id = ? AND task_id = ? AND status = 'ready' AND agent_id IS NULL
                    "#,
                )
                .bind(agent_id)
                .bind(fmt_dt(now))
                .bind(rid)
                .bind(task_id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;

                if upd_step.rows_affected() != 1 {
                    return Err(LokiroError::Conflict(format!(
                        "run step for task '{task_id}' was claimed concurrently"
                    )));
                }

                let step_row = sqlx::query(
                    "SELECT * FROM run_steps WHERE run_id = ? AND task_id = ?",
                )
                .bind(rid)
                .bind(task_id)
                .fetch_one(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
                Some(row_to_run_step(&step_row)?)
            } else {
                None
            };

            sqlx::query(
                "UPDATE agents SET status = 'busy', current_task_id = ?, last_heartbeat_at = ? WHERE id = ?",
            )
            .bind(task_id)
            .bind(fmt_dt(now))
            .bind(agent_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let updated_task = row_to_task(
                &sqlx::query("SELECT * FROM tasks WHERE id = ?")
                    .bind(task_id)
                    .fetch_one(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?,
            )?;

            let ev = insert_audit_tx(
                &mut conn,
                workspace_id,
                effective_run_id.as_deref(),
                Some(task_id),
                Some(agent_id),
                "task.claimed",
                &format!("agent:{agent_id}"),
                json!({
                    "isolation_mode": updated_task.isolation_mode,
                    "leases_acquired": acquired_leases.len(),
                }),
            )
            .await?;

            Ok(ClaimedTaskResult {
                task: updated_task,
                run_step: updated_step,
                leases: acquired_leases,
                audit_event: ev,
            })
        }
        .await;

        match res {
            Ok(claimed) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![claimed.audit_event.clone()]);
                Ok(claimed)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn claim_next_ready_task(
        &self,
        workspace_id: &str,
        run_id: Option<&str>,
        agent_id: &str,
        preferred_provider: Option<AgentProvider>,
        lease_ttl_seconds: Option<u64>,
    ) -> LokiroResult<Option<ClaimedTaskResult>> {
        let ready = self
            .list_ready_tasks(workspace_id, run_id, preferred_provider, None)
            .await?;

        for candidate in ready {
            match self
                .claim_task_atomic(
                    workspace_id,
                    run_id,
                    &candidate.id,
                    agent_id,
                    lease_ttl_seconds,
                )
                .await
            {
                Ok(claimed) => return Ok(Some(claimed)),
                Err(LokiroError::Conflict(_)) | Err(LokiroError::LeaseDenied(_)) => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(None)
    }

    pub async fn report_task_progress(
        &self,
        workspace_id: &str,
        run_id: Option<&str>,
        task_id: &str,
        agent_id: &str,
        percent: Option<u8>,
        message: &str,
    ) -> LokiroResult<AuditEvent> {
        let now = Utc::now();
        let now_str = fmt_dt(now);
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<AuditEvent> = async {
            let current_status_str: String = sqlx::query_scalar(
                "SELECT status FROM tasks WHERE id = ? AND workspace_id = ?",
            )
            .bind(task_id)
            .bind(workspace_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("task '{task_id}'")))?;
            let current_status = TaskStatus::from_str(&current_status_str)?;
            if matches!(
                current_status,
                TaskStatus::InReview | TaskStatus::Done | TaskStatus::Failed | TaskStatus::Cancelled
            ) {
                return Err(LokiroError::Conflict(format!(
                    "task '{task_id}' is already {:?} and cannot accept active progress updates",
                    current_status
                )));
            }

            let effective_run_id = resolve_active_run_for_task_tx(
                &mut conn,
                workspace_id,
                task_id,
                run_id,
                false,
            )
            .await?;

            let upd = sqlx::query(
                "UPDATE tasks SET status = 'running', kanban_column = 'running', version = version + 1, updated_at = ? WHERE id = ? AND workspace_id = ? AND status = 'claimed'",
            )
            .bind(&now_str)
            .bind(task_id)
            .bind(workspace_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let transitioned_to_running = upd.rows_affected() > 0;

            if let Some(ref rid) = effective_run_id {
                sqlx::query(
                    "UPDATE run_steps SET status = 'running', started_at = COALESCE(started_at, ?) WHERE run_id = ? AND task_id = ? AND status = 'claimed'",
                )
                .bind(&now_str)
                .bind(rid)
                .bind(task_id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
            }

            sqlx::query("UPDATE agents SET last_heartbeat_at = ? WHERE id = ?")
                .bind(&now_str)
                .bind(agent_id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;

            let mut payload = json!({
                "percent": percent,
                "message": message,
            });
            if transitioned_to_running {
                payload["status"] = json!(TaskStatus::Running);
                payload["transitioned_to_running"] = json!(true);
            }

            insert_audit_tx(
                &mut conn,
                workspace_id,
                effective_run_id.as_deref(),
                Some(task_id),
                Some(agent_id),
                "task.progress",
                &format!("agent:{agent_id}"),
                payload,
            )
            .await
        }
        .await;

        match res {
            Ok(ev) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev.clone()]);
                Ok(ev)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn submit_task_handoff(
        &self,
        workspace_id: &str,
        run_id: Option<&str>,
        task_id: &str,
        agent_id: &str,
        handoff_summary: &str,
        diff_summary: Option<&str>,
        requires_approval: bool,
    ) -> LokiroResult<HandoffResult> {
        let now = Utc::now();
        let now_str = fmt_dt(now);
        let mut conn = begin_immediate(&self.pool).await?;

        let res: LokiroResult<(HandoffResult, Vec<AuditEvent>, Option<String>)> = async {
            let task = row_to_task(
                &sqlx::query("SELECT * FROM tasks WHERE id = ? AND workspace_id = ?")
                    .bind(task_id)
                    .bind(workspace_id)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?
                    .ok_or_else(|| LokiroError::NotFound(format!("task '{task_id}'")))?,
            )?;

            let effective_run_id = resolve_active_run_for_task_tx(
                &mut conn,
                workspace_id,
                task_id,
                run_id,
                false,
            )
            .await?;

            let run_opt = if let Some(ref rid) = effective_run_id {
                let row = sqlx::query("SELECT * FROM workflow_runs WHERE id = ?")
                    .bind(rid)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                row.as_ref().map(row_to_run).transpose()?
            } else {
                None
            };

            if let Some(ref r) = run_opt
                && matches!(
                    r.status,
                    RunStatus::Cancelled | RunStatus::Failed | RunStatus::Completed
                )
            {
                return Err(LokiroError::Conflict(format!(
                    "workflow run '{}' is already {:?} and cannot accept task handoff",
                    r.id, r.status
                )));
            }

            if matches!(task.status, TaskStatus::Done | TaskStatus::Cancelled) {
                return Err(LokiroError::Conflict(format!(
                    "task '{task_id}' is already {:?} and cannot accept another handoff",
                    task.status
                )));
            }

            if matches!(task.status, TaskStatus::Claimed | TaskStatus::Running)
                && let Some(ref owner) = task.assigned_agent_id
                && owner != agent_id
            {
                return Err(LokiroError::Conflict(format!(
                    "task '{task_id}' is currently assigned to agent '{owner}', not '{agent_id}'"
                )));
            }

            let in_human_confirm_gate = run_opt.as_ref().is_some_and(|r| {
                r.compiled_plan
                    .human_confirm_task_ids
                    .iter()
                    .any(|id| id == task_id)
            });
            let is_leaf_case = run_opt
                .as_ref()
                .is_some_and(|r| r.compiled_plan.leaf_task_ids.iter().any(|id| id == task_id));

            let needs_approval = requires_approval
                || matches!(
                    task.approval_policy,
                    ApprovalPolicy::OnComplete | ApprovalPolicy::Always
                )
                || in_human_confirm_gate;
            let next_status = if needs_approval {
                TaskStatus::InReview
            } else {
                TaskStatus::Done
            };

            if task.status == TaskStatus::InReview && needs_approval {
                let existing_pending: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM approvals WHERE workspace_id = ? AND task_id = ? AND kind = 'task_completion' AND status = 'pending'",
                )
                .bind(workspace_id)
                .bind(task_id)
                .fetch_one(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
                if existing_pending > 0 {
                    return Err(LokiroError::Conflict(format!(
                        "task '{task_id}' is already in_review with a pending approval"
                    )));
                }
            }

            sqlx::query(
                "UPDATE tasks SET status = ?, kanban_column = ?, version = version + 1, updated_at = ? WHERE id = ?",
            )
            .bind(next_status.as_str())
            .bind(next_status.as_str())
            .bind(&now_str)
            .bind(task_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            if let Some(ref rid) = effective_run_id {
                sqlx::query(
                    r#"
                    UPDATE run_steps
                    SET status = ?, handoff_summary = ?, diff_summary = COALESCE(?, diff_summary), finished_at = ?
                    WHERE run_id = ? AND task_id = ?
                    "#,
                )
                .bind(next_status.as_str())
                .bind(handoff_summary)
                .bind(diff_summary)
                .bind(if needs_approval { None } else { Some(now_str.clone()) })
                .bind(rid)
                .bind(task_id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
            }

            sqlx::query(
                "UPDATE file_leases SET released_at = ? WHERE task_id = ? AND released_at IS NULL",
            )
            .bind(&now_str)
            .bind(task_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            sqlx::query(
                "UPDATE agents SET status = 'idle', current_task_id = NULL, last_heartbeat_at = ? WHERE current_task_id = ? OR (id = ? AND current_task_id IS NULL)",
            )
            .bind(&now_str)
            .bind(task_id)
            .bind(agent_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let mut events = Vec::new();
            events.push(
                insert_audit_tx(
                    &mut conn,
                    workspace_id,
                    effective_run_id.as_deref(),
                    Some(task_id),
                    Some(agent_id),
                    "task.handoff",
                    &format!("agent:{agent_id}"),
                    json!({
                        "status": next_status,
                        "task_status": next_status,
                        "handoff_summary": handoff_summary,
                        "diff_summary": diff_summary,
                    }),
                )
                .await?,
            );

            let mut approval_id = None;
            let mut unlocked = Vec::new();

            if needs_approval {
                let approval_title = if in_human_confirm_gate {
                    format!("Human Confirmation Required: '{}'", task.title)
                } else {
                    format!("Review completion of '{}'", task.title)
                };
                let approval = ApprovalRequest {
                    id: Uuid::new_v4().to_string(),
                    workspace_id: workspace_id.to_string(),
                    run_id: effective_run_id.clone(),
                    task_id: Some(task_id.to_string()),
                    agent_id: Some(agent_id.to_string()),
                    kind: ApprovalKind::TaskCompletion,
                    title: approval_title,
                    description: handoff_summary.to_string(),
                    payload: json!({
                        "handoff_summary": handoff_summary,
                        "diff_summary": diff_summary,
                        "is_leaf": is_leaf_case,
                        "human_confirm_gate": in_human_confirm_gate,
                    }),
                    status: ApprovalStatus::Pending,
                    decided_by: None,
                    decision_note: None,
                    created_at: now,
                    decided_at: None,
                };
                insert_approval_tx(&mut conn, &approval).await?;
                events.push(
                    insert_audit_tx(
                        &mut conn,
                        workspace_id,
                        effective_run_id.as_deref(),
                        Some(task_id),
                        Some(agent_id),
                        "approval.requested",
                        &format!("agent:{agent_id}"),
                        json!({
                            "approval_id": approval.id,
                            "kind": approval.kind,
                            "title": approval.title,
                        }),
                    )
                    .await?,
                );
                approval_id = Some(approval.id);
            } else if effective_run_id.is_none() {
                unlocked = unlock_ready_downstream_tx(
                    &mut conn,
                    workspace_id,
                    task_id,
                    now,
                    &mut events,
                )
                .await?;
            } else {
                events.push(
                    insert_audit_tx(
                        &mut conn,
                        workspace_id,
                        effective_run_id.as_deref(),
                        Some(task_id),
                        Some(agent_id),
                        "run.step_completed",
                        &format!("agent:{agent_id}"),
                        json!({
                            "status": TaskStatus::Done,
                            "task_status": TaskStatus::Done,
                            "diff_summary": diff_summary,
                            "handoff_summary": handoff_summary,
                        }),
                    )
                    .await?,
                );
            }

            Ok((
                HandoffResult {
                    task_status: next_status,
                    unlocked_downstream_task_ids: unlocked,
                    approval_id,
                },
                events,
                effective_run_id,
            ))
        }
        .await;

        match res {
            Ok((mut handoff, events, effective_run_id)) => {
                commit_tx(conn).await?;
                self.broadcast_events(events);
                if let Some(ref rid) = effective_run_id {
                    let prev_wave = self.get_run(rid).await?.current_wave;
                    let updated_run = self.advance_run_waves(rid).await?;
                    if !matches!(handoff.task_status, TaskStatus::InReview)
                        && updated_run.current_wave > prev_wave
                    {
                        let steps = self.list_run_steps(rid).await?;
                        handoff.unlocked_downstream_task_ids = steps
                            .into_iter()
                            .filter(|s| {
                                s.wave_index == updated_run.current_wave
                                    && s.status == TaskStatus::Ready
                            })
                            .map(|s| s.task_id)
                            .collect();
                    }
                }
                Ok(handoff)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn release_or_fail_task(
        &self,
        workspace_id: &str,
        run_id: Option<&str>,
        task_id: &str,
        agent_id: &str,
        fail: bool,
        reason: &str,
    ) -> LokiroResult<(TaskStatus, Vec<String>)> {
        let now = Utc::now();
        let now_str = fmt_dt(now);
        let mut conn = begin_immediate(&self.pool).await?;

        struct ReleaseOrFailOutcome {
            status: TaskStatus,
            released_ids: Vec<String>,
            event: Option<AuditEvent>,
            effective_run_id: Option<String>,
            transitioned: bool,
        }

        let res: LokiroResult<ReleaseOrFailOutcome> = async {
            let task = row_to_task(
                &sqlx::query("SELECT * FROM tasks WHERE id = ? AND workspace_id = ?")
                    .bind(task_id)
                    .bind(workspace_id)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?
                    .ok_or_else(|| LokiroError::NotFound(format!("task '{task_id}'")))?,
            )?;

            let effective_run_id = resolve_active_run_for_task_tx(
                &mut conn,
                workspace_id,
                task_id,
                run_id,
                false,
            )
            .await?;

            let run_opt = if let Some(ref rid) = effective_run_id {
                let row = sqlx::query("SELECT * FROM workflow_runs WHERE id = ?")
                    .bind(rid)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                row.as_ref().map(row_to_run).transpose()?
            } else {
                None
            };

            let lease_rows = sqlx::query(
                "SELECT id FROM file_leases WHERE task_id = ? AND agent_id = ? AND released_at IS NULL",
            )
            .bind(task_id)
            .bind(agent_id)
            .fetch_all(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;
            let released_ids: Vec<String> = lease_rows.iter().map(|r| r.get("id")).collect();

            sqlx::query(
                "UPDATE file_leases SET released_at = ? WHERE task_id = ? AND agent_id = ? AND released_at IS NULL",
            )
            .bind(&now_str)
            .bind(task_id)
            .bind(agent_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            sqlx::query(
                "UPDATE agents SET status = 'idle', current_task_id = NULL, last_heartbeat_at = ? WHERE id = ? AND (current_task_id = ? OR current_task_id IS NULL)",
            )
            .bind(&now_str)
            .bind(agent_id)
            .bind(task_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            // Guard: never overwrite an already-finished/in-review/cancelled task, another agent's
            // active claim, or a terminated (cancelled/completed/failed) run.
            if matches!(
                task.status,
                TaskStatus::Done | TaskStatus::Cancelled | TaskStatus::InReview
            ) || task
                .assigned_agent_id
                .as_deref()
                .is_some_and(|owner| owner != agent_id)
                || run_opt.as_ref().is_some_and(|r| {
                    matches!(
                        r.status,
                        RunStatus::Cancelled | RunStatus::Completed | RunStatus::Failed
                    )
                })
            {
                return Ok(ReleaseOrFailOutcome {
                    status: task.status,
                    released_ids,
                    event: None,
                    effective_run_id,
                    transitioned: false,
                });
            }

            let next_status = if fail {
                TaskStatus::Failed
            } else {
                TaskStatus::Ready
            };

            sqlx::query(
                r#"
                UPDATE tasks
                SET status = ?, kanban_column = ?, assigned_agent_id = NULL, version = version + 1, updated_at = ?
                WHERE id = ? AND workspace_id = ?
                "#,
            )
            .bind(next_status.as_str())
            .bind(next_status.as_str())
            .bind(&now_str)
            .bind(task_id)
            .bind(workspace_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            if let Some(ref rid) = effective_run_id {
                if fail {
                    sqlx::query(
                        "UPDATE run_steps SET status = 'failed', error_message = ?, finished_at = ? WHERE run_id = ? AND task_id = ?",
                    )
                    .bind(reason)
                    .bind(&now_str)
                    .bind(rid)
                    .bind(task_id)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                } else {
                    sqlx::query(
                        "UPDATE run_steps SET status = 'ready', agent_id = NULL, started_at = NULL, finished_at = NULL, error_message = NULL WHERE run_id = ? AND task_id = ?",
                    )
                    .bind(rid)
                    .bind(task_id)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                }
            }

            let ev = insert_audit_tx(
                &mut conn,
                workspace_id,
                effective_run_id.as_deref(),
                Some(task_id),
                Some(agent_id),
                if fail { "task.failed" } else { "task.released" },
                &format!("agent:{agent_id}"),
                json!({
                    "reason": reason,
                    "status": next_status,
                    "released_lease_ids": released_ids,
                }),
            )
            .await?;

            Ok(ReleaseOrFailOutcome {
                status: next_status,
                released_ids,
                event: Some(ev),
                effective_run_id,
                transitioned: true,
            })
        }
        .await;

        match res {
            Ok(ReleaseOrFailOutcome {
                status,
                released_ids,
                event,
                effective_run_id,
                transitioned,
            }) => {
                commit_tx(conn).await?;
                if let Some(ev) = event {
                    self.broadcast_events(vec![ev]);
                }
                if transitioned && let Some(ref rid) = effective_run_id {
                    let _ = self.advance_run_waves(rid).await?;
                }
                Ok((status, released_ids))
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    // -------------------------------------------------------------------------
    // Agents
    // -------------------------------------------------------------------------

    pub async fn register_agent(&self, agent: AgentInfo) -> LokiroResult<AgentInfo> {
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<AuditEvent> = async {
            let caps_json = serde_json::to_string(&agent.capabilities)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;
            let meta_json = serde_json::to_string(&agent.metadata)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;

            sqlx::query(
                r#"
                INSERT INTO agents (
                    id, workspace_id, name, provider, transport, status,
                    capabilities_json, current_task_id, last_heartbeat_at, metadata_json, registered_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT(id) DO UPDATE SET
                    name = excluded.name,
                    provider = excluded.provider,
                    transport = excluded.transport,
                    status = excluded.status,
                    capabilities_json = excluded.capabilities_json,
                    last_heartbeat_at = excluded.last_heartbeat_at,
                    metadata_json = excluded.metadata_json
                "#,
            )
            .bind(&agent.id)
            .bind(&agent.workspace_id)
            .bind(&agent.name)
            .bind(agent.provider.as_str())
            .bind(agent.transport.as_str())
            .bind(agent.status.as_str())
            .bind(caps_json)
            .bind(&agent.current_task_id)
            .bind(fmt_dt(agent.last_heartbeat_at))
            .bind(meta_json)
            .bind(fmt_dt(agent.registered_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            insert_audit_tx(
                &mut conn,
                &agent.workspace_id,
                None,
                None,
                Some(&agent.id),
                "agent.registered",
                &format!("agent:{}", agent.id),
                json!({
                    "name": agent.name,
                    "provider": agent.provider,
                    "transport": agent.transport,
                }),
            )
            .await
        }
        .await;

        match res {
            Ok(ev) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev]);
                Ok(agent)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn get_agent(&self, agent_id: &str) -> LokiroResult<AgentInfo> {
        let row = sqlx::query("SELECT * FROM agents WHERE id = ?")
            .bind(agent_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("agent '{agent_id}'")))?;
        row_to_agent(&row)
    }

    pub async fn list_agents(&self, workspace_id: &str) -> LokiroResult<Vec<AgentInfo>> {
        let rows = sqlx::query(
            "SELECT * FROM agents WHERE workspace_id = ? ORDER BY registered_at ASC",
        )
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        rows.iter().map(row_to_agent).collect()
    }

    pub async fn heartbeat_agent(
        &self,
        agent_id: &str,
        status: Option<AgentStatus>,
        extend_lease_ids: &[String],
        extend_ttl_seconds: Option<u64>,
    ) -> LokiroResult<(AgentInfo, Vec<String>)> {
        let now = Utc::now();
        let new_expires =
            now + ChronoDuration::seconds(extend_ttl_seconds.unwrap_or(300).clamp(1, 3600) as i64);

        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<(AgentInfo, Vec<String>)> = async {
            let mut agent = row_to_agent(
                &sqlx::query("SELECT * FROM agents WHERE id = ?")
                    .bind(agent_id)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?
                    .ok_or_else(|| LokiroError::NotFound(format!("agent '{agent_id}'")))?,
            )?;

            if let Some(st) = status {
                agent.status = st;
            }
            agent.last_heartbeat_at = now;

            sqlx::query("UPDATE agents SET status = ?, last_heartbeat_at = ? WHERE id = ?")
                .bind(agent.status.as_str())
                .bind(fmt_dt(now))
                .bind(agent_id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;

            let mut extended = Vec::new();
            for lid in extend_lease_ids {
                let r = sqlx::query(
                    "UPDATE file_leases SET expires_at = ? WHERE id = ? AND agent_id = ? AND released_at IS NULL",
                )
                .bind(fmt_dt(new_expires))
                .bind(lid)
                .bind(agent_id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
                if r.rows_affected() == 1 {
                    extended.push(lid.clone());
                }
            }

            Ok((agent, extended))
        }
        .await;

        match res {
            Ok(out) => {
                commit_tx(conn).await?;
                Ok(out)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    // -------------------------------------------------------------------------
    // Connector Profiles (Per-MCP Model & Reasoning Effort)
    // -------------------------------------------------------------------------

    pub async fn create_connector_profile(
        &self,
        mut profile: ConnectorProfile,
    ) -> LokiroResult<ConnectorProfile> {
        if profile.name.trim().is_empty() {
            return Err(LokiroError::Validation(
                "connector profile name must not be empty".to_string(),
            ));
        }
        if profile.mcp_server_name.trim().is_empty() {
            profile.mcp_server_name = "lokiro".to_string();
        }
        let now = Utc::now();
        if profile.id.trim().is_empty() {
            profile.id = Uuid::new_v4().to_string();
        }
        profile.created_at = now;
        profile.updated_at = now;

        let roles_json = serde_json::to_string(&profile.roles).map_err(|e| {
            LokiroError::Internal(format!("failed to serialize connector roles: {e}"))
        })?;
        let extra_json = serde_json::to_string(&profile.extra_config).map_err(|e| {
            LokiroError::Internal(format!("failed to serialize extra_config: {e}"))
        })?;

        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<AuditEvent> = async {
            sqlx::query(
                r#"
                INSERT INTO connector_profiles (
                    id, workspace_id, name, provider, transport, model, effort,
                    roles_json, mcp_server_name, custom_mcp_url, extra_config_json,
                    enabled, created_at, updated_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&profile.id)
            .bind(&profile.workspace_id)
            .bind(&profile.name)
            .bind(profile.provider.as_str())
            .bind(profile.transport.as_str())
            .bind(profile.model.as_deref())
            .bind(profile.effort.map(|e| e.as_str()))
            .bind(&roles_json)
            .bind(&profile.mcp_server_name)
            .bind(profile.custom_mcp_url.as_deref())
            .bind(&extra_json)
            .bind(if profile.enabled { 1i64 } else { 0i64 })
            .bind(fmt_dt(profile.created_at))
            .bind(fmt_dt(profile.updated_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            insert_audit_tx(
                &mut conn,
                &profile.workspace_id,
                None,
                None,
                None,
                "connector_profile.created",
                "human_director",
                json!({
                    "profile_id": profile.id,
                    "name": profile.name,
                    "provider": profile.provider,
                    "transport": profile.transport,
                    "model": profile.model,
                    "effort": profile.effort,
                }),
            )
            .await
        }
        .await;

        match res {
            Ok(ev) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev]);
                Ok(profile)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn get_connector_profile(&self, profile_id: &str) -> LokiroResult<ConnectorProfile> {
        let row = sqlx::query("SELECT * FROM connector_profiles WHERE id = ?")
            .bind(profile_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("connector profile '{profile_id}'")))?;
        row_to_connector_profile(&row)
    }

    pub async fn list_connector_profiles(
        &self,
        workspace_id: &str,
    ) -> LokiroResult<Vec<ConnectorProfile>> {
        let rows = sqlx::query(
            "SELECT * FROM connector_profiles WHERE workspace_id = ? ORDER BY created_at ASC",
        )
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        rows.iter().map(row_to_connector_profile).collect()
    }

    pub async fn update_connector_profile(
        &self,
        profile_id: &str,
        patch: ConnectorProfilePatch,
    ) -> LokiroResult<ConnectorProfile> {
        let now = Utc::now();
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<(ConnectorProfile, AuditEvent)> = async {
            let mut profile = row_to_connector_profile(
                &sqlx::query("SELECT * FROM connector_profiles WHERE id = ?")
                    .bind(profile_id)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?
                    .ok_or_else(|| {
                        LokiroError::NotFound(format!("connector profile '{profile_id}'"))
                    })?,
            )?;

            if let Some(name) = patch.name {
                if name.trim().is_empty() {
                    return Err(LokiroError::Validation(
                        "connector profile name must not be empty".to_string(),
                    ));
                }
                profile.name = name;
            }
            if let Some(provider) = patch.provider {
                profile.provider = provider;
            }
            if let Some(transport) = patch.transport {
                profile.transport = transport;
            }
            if let Some(model) = patch.model {
                profile.model = model.and_then(|m| {
                    let t = m.trim().to_string();
                    if t.is_empty() { None } else { Some(t) }
                });
            }
            if let Some(effort) = patch.effort {
                profile.effort = effort;
            }
            if let Some(roles) = patch.roles {
                profile.roles = roles;
            }
            if let Some(alias) = patch.mcp_server_name {
                profile.mcp_server_name = if alias.trim().is_empty() {
                    "lokiro".to_string()
                } else {
                    alias
                };
            }
            if let Some(url) = patch.custom_mcp_url {
                profile.custom_mcp_url = url.and_then(|u| {
                    let t = u.trim().to_string();
                    if t.is_empty() { None } else { Some(t) }
                });
            }
            if let Some(extra) = patch.extra_config {
                profile.extra_config = extra;
            }
            if let Some(enabled) = patch.enabled {
                profile.enabled = enabled;
            }
            profile.updated_at = now;

            let roles_json = serde_json::to_string(&profile.roles).map_err(|e| {
                LokiroError::Internal(format!("failed to serialize connector roles: {e}"))
            })?;
            let extra_json = serde_json::to_string(&profile.extra_config).map_err(|e| {
                LokiroError::Internal(format!("failed to serialize extra_config: {e}"))
            })?;

            sqlx::query(
                r#"
                UPDATE connector_profiles
                SET name = ?, provider = ?, transport = ?, model = ?, effort = ?,
                    roles_json = ?, mcp_server_name = ?, custom_mcp_url = ?,
                    extra_config_json = ?, enabled = ?, updated_at = ?
                WHERE id = ?
                "#,
            )
            .bind(&profile.name)
            .bind(profile.provider.as_str())
            .bind(profile.transport.as_str())
            .bind(profile.model.as_deref())
            .bind(profile.effort.map(|e| e.as_str()))
            .bind(&roles_json)
            .bind(&profile.mcp_server_name)
            .bind(profile.custom_mcp_url.as_deref())
            .bind(&extra_json)
            .bind(if profile.enabled { 1i64 } else { 0i64 })
            .bind(fmt_dt(profile.updated_at))
            .bind(&profile.id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let ev = insert_audit_tx(
                &mut conn,
                &profile.workspace_id,
                None,
                None,
                None,
                "connector_profile.updated",
                "human_director",
                json!({
                    "profile_id": profile.id,
                    "name": profile.name,
                    "provider": profile.provider,
                    "transport": profile.transport,
                    "model": profile.model,
                    "effort": profile.effort,
                }),
            )
            .await?;

            Ok((profile, ev))
        }
        .await;

        match res {
            Ok((updated, ev)) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev]);
                Ok(updated)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn delete_connector_profile(&self, profile_id: &str) -> LokiroResult<()> {
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<AuditEvent> = async {
            let profile = row_to_connector_profile(
                &sqlx::query("SELECT * FROM connector_profiles WHERE id = ?")
                    .bind(profile_id)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?
                    .ok_or_else(|| {
                        LokiroError::NotFound(format!("connector profile '{profile_id}'"))
                    })?,
            )?;

            sqlx::query("DELETE FROM connector_profiles WHERE id = ?")
                .bind(profile_id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;

            insert_audit_tx(
                &mut conn,
                &profile.workspace_id,
                None,
                None,
                None,
                "connector_profile.deleted",
                "human_director",
                json!({
                    "profile_id": profile.id,
                    "name": profile.name,
                }),
            )
            .await
        }
        .await;

        match res {
            Ok(ev) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev]);
                Ok(())
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    // -------------------------------------------------------------------------
    // File Leases
    // -------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub async fn acquire_lease(
        &self,
        workspace_id: &str,
        run_id: Option<&str>,
        task_id: &str,
        agent_id: &str,
        glob_pattern: &str,
        exclusive: bool,
        ttl_seconds: u64,
    ) -> LokiroResult<FileLease> {
        let normalized = normalize_scope_pattern(glob_pattern);
        if normalized.split('/').any(|seg| seg == "..") {
            return Err(LokiroError::PolicyViolation(format!(
                "lease glob_pattern '{glob_pattern}' contains forbidden parent traversal"
            )));
        }

        let now = Utc::now();
        let expires_at = now + ChronoDuration::seconds(ttl_seconds.clamp(1, 3600) as i64);
        let mut conn = begin_immediate(&self.pool).await?;

        let res: LokiroResult<(FileLease, AuditEvent)> = async {
            // Idempotent renewal if same (task_id, agent_id, glob_pattern) is active
            let existing = sqlx::query(
                r#"
                SELECT * FROM file_leases
                WHERE workspace_id = ? AND task_id = ? AND agent_id = ? AND glob_pattern = ?
                  AND released_at IS NULL AND expires_at > ?
                "#,
            )
            .bind(workspace_id)
            .bind(task_id)
            .bind(agent_id)
            .bind(&normalized)
            .bind(fmt_dt(now))
            .fetch_optional(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            if let Some(row) = existing {
                let mut lease = row_to_lease(&row)?;
                lease.expires_at = expires_at;
                sqlx::query("UPDATE file_leases SET expires_at = ? WHERE id = ?")
                    .bind(fmt_dt(expires_at))
                    .bind(&lease.id)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                let ev = insert_audit_tx(
                    &mut conn,
                    workspace_id,
                    run_id,
                    Some(task_id),
                    Some(agent_id),
                    "lease.acquired",
                    &format!("agent:{agent_id}"),
                    json!({ "lease_id": lease.id, "glob_pattern": lease.glob_pattern, "renewed": true }),
                )
                .await?;
                return Ok((lease, ev));
            }

            let active_rows = sqlx::query(
                r#"
                SELECT * FROM file_leases
                WHERE workspace_id = ? AND task_id <> ? AND released_at IS NULL AND expires_at > ?
                "#,
            )
            .bind(workspace_id)
            .bind(task_id)
            .bind(fmt_dt(now))
            .fetch_all(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            for row in &active_rows {
                let other = row_to_lease(row)?;
                if (exclusive || other.exclusive)
                    && scopes_overlap(
                        std::slice::from_ref(&normalized),
                        std::slice::from_ref(&other.glob_pattern),
                    )
                {
                    return Err(LokiroError::LeaseDenied(format!(
                        "pattern '{normalized}' conflicts with active lease '{}' owned by agent '{}' on task '{}'",
                        other.glob_pattern, other.agent_id, other.task_id
                    )));
                }
            }

            let lease = FileLease {
                id: Uuid::new_v4().to_string(),
                workspace_id: workspace_id.to_string(),
                run_id: run_id.map(ToOwned::to_owned),
                task_id: task_id.to_string(),
                agent_id: agent_id.to_string(),
                glob_pattern: normalized,
                exclusive,
                acquired_at: now,
                expires_at,
            };

            sqlx::query(
                r#"
                INSERT INTO file_leases
                    (id, workspace_id, run_id, task_id, agent_id, glob_pattern, exclusive, acquired_at, expires_at, released_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, NULL)
                "#,
            )
            .bind(&lease.id)
            .bind(&lease.workspace_id)
            .bind(&lease.run_id)
            .bind(&lease.task_id)
            .bind(&lease.agent_id)
            .bind(&lease.glob_pattern)
            .bind(i64::from(lease.exclusive))
            .bind(fmt_dt(lease.acquired_at))
            .bind(fmt_dt(lease.expires_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let ev = insert_audit_tx(
                &mut conn,
                workspace_id,
                run_id,
                Some(task_id),
                Some(agent_id),
                "lease.acquired",
                &format!("agent:{agent_id}"),
                json!({
                    "lease_id": lease.id,
                    "glob_pattern": lease.glob_pattern,
                    "exclusive": lease.exclusive,
                }),
            )
            .await?;

            Ok((lease, ev))
        }
        .await;

        match res {
            Ok((lease, ev)) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev]);
                Ok(lease)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn release_lease(&self, lease_id: &str, actor: &str) -> LokiroResult<DateTime<Utc>> {
        let now = Utc::now();
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<AuditEvent> = async {
            let row = sqlx::query("SELECT * FROM file_leases WHERE id = ?")
                .bind(lease_id)
                .fetch_optional(&mut *conn)
                .await
                .map_err(map_sqlx_err)?
                .ok_or_else(|| LokiroError::NotFound(format!("file lease '{lease_id}'")))?;
            let lease = row_to_lease(&row)?;

            sqlx::query("UPDATE file_leases SET released_at = ? WHERE id = ? AND released_at IS NULL")
                .bind(fmt_dt(now))
                .bind(lease_id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;

            insert_audit_tx(
                &mut conn,
                &lease.workspace_id,
                lease.run_id.as_deref(),
                Some(&lease.task_id),
                Some(&lease.agent_id),
                "lease.released",
                actor,
                json!({ "lease_id": lease_id, "glob_pattern": lease.glob_pattern }),
            )
            .await
        }
        .await;

        match res {
            Ok(ev) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev]);
                Ok(now)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn list_active_leases(&self, workspace_id: &str) -> LokiroResult<Vec<FileLease>> {
        let now = fmt_dt(Utc::now());
        let rows = sqlx::query(
            "SELECT * FROM file_leases WHERE workspace_id = ? AND released_at IS NULL AND expires_at > ? ORDER BY acquired_at ASC",
        )
        .bind(workspace_id)
        .bind(now)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        rows.iter().map(row_to_lease).collect()
    }

    pub async fn expire_stale_leases(&self) -> LokiroResult<Vec<FileLease>> {
        let now = Utc::now();
        let now_str = fmt_dt(now);
        let mut conn = begin_immediate(&self.pool).await?;

        let res: LokiroResult<(Vec<FileLease>, Vec<AuditEvent>)> = async {
            let rows = sqlx::query(
                "SELECT * FROM file_leases WHERE released_at IS NULL AND expires_at <= ?",
            )
            .bind(&now_str)
            .fetch_all(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let mut expired = Vec::with_capacity(rows.len());
            let mut events = Vec::with_capacity(rows.len());
            for row in &rows {
                let lease = row_to_lease(row)?;
                sqlx::query("UPDATE file_leases SET released_at = ? WHERE id = ?")
                    .bind(&now_str)
                    .bind(&lease.id)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                events.push(
                    insert_audit_tx(
                        &mut conn,
                        &lease.workspace_id,
                        lease.run_id.as_deref(),
                        Some(&lease.task_id),
                        Some(&lease.agent_id),
                        "lease.expired",
                        "system",
                        json!({ "lease_id": lease.id, "glob_pattern": lease.glob_pattern }),
                    )
                    .await?,
                );
                expired.push(lease);
            }
            Ok((expired, events))
        }
        .await;

        match res {
            Ok((expired, events)) => {
                commit_tx(conn).await?;
                self.broadcast_events(events);
                Ok(expired)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    // -------------------------------------------------------------------------
    // Discussion Channels & Messages (including Human Director interjections)
    // -------------------------------------------------------------------------

    pub async fn create_channel(
        &self,
        channel: DiscussionChannel,
    ) -> LokiroResult<DiscussionChannel> {
        let participants_json = serde_json::to_string(&channel.participant_task_ids)
            .map_err(|e| LokiroError::Internal(e.to_string()))?;
        sqlx::query(
            r#"
            INSERT INTO discussion_channels
                (id, workspace_id, run_id, name, topic, participant_task_ids_json, message_budget, created_at)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&channel.id)
        .bind(&channel.workspace_id)
        .bind(&channel.run_id)
        .bind(&channel.name)
        .bind(&channel.topic)
        .bind(participants_json)
        .bind(i64::from(channel.message_budget))
        .bind(fmt_dt(channel.created_at))
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(channel)
    }

    pub async fn get_channel(&self, channel_id: &str) -> LokiroResult<DiscussionChannel> {
        let row = sqlx::query("SELECT * FROM discussion_channels WHERE id = ?")
            .bind(channel_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("discussion channel '{channel_id}'")))?;
        row_to_channel(&row)
    }

    /// Resolves a discussion channel inside `workspace_id` by exact UUID (`id`) OR by visible channel
    /// name (e.g. `task:<uuid>`, `wave:0`, `handoff:<a>-><b>`), preferring `run_id` if provided and
    /// otherwise preferring active (`running`) workflow runs.
    pub async fn resolve_channel(
        &self,
        workspace_id: &str,
        channel_id_or_name: &str,
        run_id: Option<&str>,
    ) -> LokiroResult<DiscussionChannel> {
        if let Some(row) =
            sqlx::query("SELECT * FROM discussion_channels WHERE id = ? AND workspace_id = ?")
                .bind(channel_id_or_name)
                .bind(workspace_id)
                .fetch_optional(&self.pool)
                .await
                .map_err(map_sqlx_err)?
        {
            return row_to_channel(&row);
        }

        if let Some(rid) = run_id
            && let Some(row) = sqlx::query(
                "SELECT * FROM discussion_channels WHERE workspace_id = ? AND run_id = ? AND name = ? LIMIT 1",
            )
            .bind(workspace_id)
            .bind(rid)
            .bind(channel_id_or_name)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        {
            return row_to_channel(&row);
        }

        if let Some(row) = sqlx::query(
            "SELECT c.* FROM discussion_channels c \
             LEFT JOIN workflow_runs r ON r.id = c.run_id \
             WHERE c.workspace_id = ? AND c.name = ? \
             ORDER BY (r.status = 'running') DESC, c.created_at DESC \
             LIMIT 1",
        )
        .bind(workspace_id)
        .bind(channel_id_or_name)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_err)?
        {
            return row_to_channel(&row);
        }

        Err(LokiroError::NotFound(format!(
            "discussion channel '{channel_id_or_name}' in workspace '{workspace_id}'"
        )))
    }

    pub async fn list_channels(
        &self,
        workspace_id: &str,
        run_id: Option<&str>,
    ) -> LokiroResult<Vec<DiscussionChannel>> {
        let rows = if let Some(rid) = run_id {
            sqlx::query(
                "SELECT * FROM discussion_channels WHERE workspace_id = ? AND run_id = ? ORDER BY created_at ASC",
            )
            .bind(workspace_id)
            .bind(rid)
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        } else {
            sqlx::query(
                "SELECT * FROM discussion_channels WHERE workspace_id = ? ORDER BY created_at ASC",
            )
            .bind(workspace_id)
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        };
        rows.iter().map(row_to_channel).collect()
    }

    /// Ensures a bounded conflict collaboration channel exists for `(workspace_id, run_id, name)`
    /// and updates its participants if new tasks join on retry.
    pub async fn ensure_conflict_channel(
        &self,
        workspace_id: &str,
        run_id: &str,
        name: &str,
        topic: &str,
        participant_task_ids: Vec<String>,
        message_budget: u32,
    ) -> LokiroResult<DiscussionChannel> {
        let mut deduped = Vec::new();
        for tid in participant_task_ids {
            if !tid.trim().is_empty() && !deduped.contains(&tid) {
                deduped.push(tid);
            }
        }

        if let Some(row) = sqlx::query(
            "SELECT * FROM discussion_channels WHERE workspace_id = ? AND run_id = ? AND name = ? LIMIT 1",
        )
        .bind(workspace_id)
        .bind(run_id)
        .bind(name)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_err)?
        {
            let mut ch = row_to_channel(&row)?;
            let mut merged = ch.participant_task_ids.clone();
            let mut changed = false;
            for tid in deduped {
                if !merged.contains(&tid) {
                    merged.push(tid);
                    changed = true;
                }
            }
            if changed {
                let participants_json = serde_json::to_string(&merged)
                    .map_err(|e| LokiroError::Internal(e.to_string()))?;
                sqlx::query("UPDATE discussion_channels SET participant_task_ids_json = ? WHERE id = ?")
                    .bind(participants_json)
                    .bind(&ch.id)
                    .execute(&self.pool)
                    .await
                    .map_err(map_sqlx_err)?;
                ch.participant_task_ids = merged;
            }
            return Ok(ch);
        }

        let channel = DiscussionChannel {
            id: Uuid::new_v4().to_string(),
            workspace_id: workspace_id.to_string(),
            run_id: Some(run_id.to_string()),
            name: name.to_string(),
            topic: topic.to_string(),
            participant_task_ids: deduped,
            message_budget,
            created_at: Utc::now(),
        };
        self.create_channel(channel).await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn post_discussion_message(
        &self,
        channel_id: &str,
        sender_id: &str,
        sender_name: &str,
        sender_type: SenderType,
        task_id: Option<&str>,
        content: &str,
        reply_to_id: Option<&str>,
    ) -> LokiroResult<(DiscussionMessage, u32)> {
        let now = Utc::now();
        let mut conn = begin_immediate(&self.pool).await?;

        let res: LokiroResult<(DiscussionMessage, u32, AuditEvent)> = async {
            let channel = row_to_channel(
                &sqlx::query("SELECT * FROM discussion_channels WHERE id = ?")
                    .bind(channel_id)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?
                    .ok_or_else(|| {
                        LokiroError::NotFound(format!("discussion channel '{channel_id}'"))
                    })?,
            )?;

            let task = if let Some(tid) = task_id {
                let row = sqlx::query("SELECT * FROM tasks WHERE id = ?")
                    .bind(tid)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?
                    .ok_or_else(|| LokiroError::NotFound(format!("task '{tid}'")))?;
                Some(row_to_task(&row)?)
            } else {
                None
            };

            let channel_agent_count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM discussion_messages WHERE channel_id = ? AND sender_type = 'agent'",
            )
            .bind(channel_id)
            .fetch_one(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let task_run_count: i64 = if let Some(tid) = task_id {
                if let Some(ref rid) = channel.run_id {
                    sqlx::query_scalar(
                        r#"
                        SELECT COUNT(*)
                        FROM discussion_messages m
                        INNER JOIN discussion_channels c ON c.id = m.channel_id
                        WHERE c.run_id = ? AND m.task_id = ? AND m.sender_type = 'agent'
                        "#,
                    )
                    .bind(rid)
                    .bind(tid)
                    .fetch_one(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?
                } else {
                    sqlx::query_scalar(
                        "SELECT COUNT(*) FROM discussion_messages WHERE channel_id = ? AND task_id = ? AND sender_type = 'agent'",
                    )
                    .bind(channel_id)
                    .bind(tid)
                    .fetch_one(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?
                }
            } else {
                0
            };

            let remaining = can_post_message(
                &channel,
                task.as_ref(),
                sender_type,
                channel_agent_count as u32,
                task_run_count as u32,
            )?;

            let msg = DiscussionMessage {
                id: Uuid::new_v4().to_string(),
                channel_id: channel_id.to_string(),
                workspace_id: channel.workspace_id.clone(),
                sender_id: sender_id.to_string(),
                sender_name: sender_name.to_string(),
                sender_type,
                task_id: task_id.map(ToOwned::to_owned),
                content: content.to_string(),
                reply_to_id: reply_to_id.map(ToOwned::to_owned),
                created_at: now,
            };

            sqlx::query(
                r#"
                INSERT INTO discussion_messages
                    (id, channel_id, workspace_id, sender_id, sender_name, sender_type, task_id, content, reply_to_id, created_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&msg.id)
            .bind(&msg.channel_id)
            .bind(&msg.workspace_id)
            .bind(&msg.sender_id)
            .bind(&msg.sender_name)
            .bind(msg.sender_type.as_str())
            .bind(&msg.task_id)
            .bind(&msg.content)
            .bind(&msg.reply_to_id)
            .bind(fmt_dt(msg.created_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let ev = insert_audit_tx(
                &mut conn,
                &channel.workspace_id,
                channel.run_id.as_deref(),
                task_id,
                (sender_type == SenderType::Agent).then_some(sender_id),
                "discussion.message_posted",
                sender_id,
                json!({
                    "channel_id": channel_id,
                    "channel_name": channel.name,
                    "sender_type": sender_type,
                    "message_id": msg.id,
                }),
            )
            .await?;

            Ok((msg, remaining, ev))
        }
        .await;

        match res {
            Ok((msg, rem, ev)) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev]);
                Ok((msg, rem))
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    /// Posts a `[HUMAN DIRECTOR]` interjection message that bypasses agent message budgets.
    pub async fn post_human_interjection(
        &self,
        channel_id: &str,
        author_name: &str,
        content: &str,
        reply_to_id: Option<&str>,
    ) -> LokiroResult<DiscussionMessage> {
        let (msg, _) = self
            .post_discussion_message(
                channel_id,
                &format!("human:{author_name}"),
                author_name,
                SenderType::HumanDirector,
                None,
                content,
                reply_to_id,
            )
            .await?;
        Ok(msg)
    }

    pub async fn list_discussion_messages(
        &self,
        channel_id: &str,
        since: Option<DateTime<Utc>>,
        limit: Option<usize>,
    ) -> LokiroResult<Vec<DiscussionMessage>> {
        let lim = limit.unwrap_or(200) as i64;
        let rows = if let Some(ts) = since {
            sqlx::query(
                "SELECT * FROM discussion_messages WHERE channel_id = ? AND created_at > ? ORDER BY created_at ASC LIMIT ?",
            )
            .bind(channel_id)
            .bind(fmt_dt(ts))
            .bind(lim)
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        } else {
            sqlx::query(
                "SELECT * FROM discussion_messages WHERE channel_id = ? ORDER BY created_at ASC LIMIT ?",
            )
            .bind(channel_id)
            .bind(lim)
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        };
        rows.iter().map(row_to_message).collect()
    }

    /// Returns the most recent `limit` messages in `channel_id` restored to chronological
    /// ascending order, avoiding full-channel scans on long conflict threads.
    pub async fn list_recent_discussion_messages(
        &self,
        channel_id: &str,
        limit: usize,
    ) -> LokiroResult<Vec<DiscussionMessage>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let rows = sqlx::query(
            "SELECT * FROM discussion_messages WHERE channel_id = ? ORDER BY created_at DESC LIMIT ?",
        )
        .bind(channel_id)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;

        let mut messages: Vec<DiscussionMessage> = rows
            .iter()
            .map(row_to_message)
            .collect::<LokiroResult<Vec<_>>>()?;
        messages.reverse();
        Ok(messages)
    }

    // -------------------------------------------------------------------------
    // Approvals
    // -------------------------------------------------------------------------

    pub async fn create_approval(&self, req: ApprovalRequest) -> LokiroResult<ApprovalRequest> {
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<AuditEvent> = async {
            insert_approval_tx(&mut conn, &req).await?;
            insert_audit_tx(
                &mut conn,
                &req.workspace_id,
                req.run_id.as_deref(),
                req.task_id.as_deref(),
                req.agent_id.as_deref(),
                "approval.requested",
                req.agent_id
                    .as_deref()
                    .map(|a| format!("agent:{a}"))
                    .unwrap_or_else(|| "system".to_string())
                    .as_str(),
                json!({
                    "approval_id": req.id,
                    "kind": req.kind,
                    "title": req.title,
                }),
            )
            .await
        }
        .await;

        match res {
            Ok(ev) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev]);
                Ok(req)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn get_approval(&self, approval_id: &str) -> LokiroResult<ApprovalRequest> {
        let row = sqlx::query("SELECT * FROM approvals WHERE id = ?")
            .bind(approval_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("approval '{approval_id}'")))?;
        row_to_approval(&row)
    }

    pub async fn list_approvals(
        &self,
        workspace_id: &str,
        status: Option<ApprovalStatus>,
    ) -> LokiroResult<Vec<ApprovalRequest>> {
        let rows = if let Some(st) = status {
            sqlx::query(
                "SELECT * FROM approvals WHERE workspace_id = ? AND status = ? ORDER BY created_at DESC",
            )
            .bind(workspace_id)
            .bind(st.as_str())
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        } else {
            sqlx::query(
                "SELECT * FROM approvals WHERE workspace_id = ? ORDER BY created_at DESC",
            )
            .bind(workspace_id)
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        };
        rows.iter().map(row_to_approval).collect()
    }

    pub async fn resolve_approval(
        &self,
        approval_id: &str,
        approve: bool,
        decided_by: &str,
        decision_note: Option<&str>,
    ) -> LokiroResult<ApprovalRequest> {
        self.resolve_approval_with_options(approval_id, approve, decided_by, decision_note, true)
            .await
    }

    pub async fn resolve_approval_with_options(
        &self,
        approval_id: &str,
        approve: bool,
        decided_by: &str,
        decision_note: Option<&str>,
        advance_waves: bool,
    ) -> LokiroResult<ApprovalRequest> {
        let approval = self.get_approval(approval_id).await?;
        if approval.status != ApprovalStatus::Pending {
            return Err(LokiroError::Conflict(format!(
                "approval '{approval_id}' is already {:?}",
                approval.status
            )));
        }

        if approval.kind == ApprovalKind::ContextPatch
            && let Some(proposal_id) = approval.payload.get("proposal_id").and_then(Value::as_str)
        {
            self.resolve_context_patch(proposal_id, approve, decided_by, decision_note)
                .await?;
        }

        let now = Utc::now();
        let now_str = fmt_dt(now);
        let next_status = if approve {
            ApprovalStatus::Approved
        } else {
            ApprovalStatus::Rejected
        };

        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<(ApprovalRequest, Vec<AuditEvent>)> = async {
            let upd = sqlx::query(
                r#"
                UPDATE approvals
                SET status = ?, decided_by = ?, decision_note = ?, decided_at = ?
                WHERE id = ? AND status = 'pending'
                "#,
            )
            .bind(next_status.as_str())
            .bind(decided_by)
            .bind(decision_note)
            .bind(&now_str)
            .bind(approval_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            if upd.rows_affected() != 1 {
                return Err(LokiroError::Conflict(format!(
                    "approval '{approval_id}' was resolved concurrently"
                )));
            }

            let mut events = Vec::new();
            let mut task_next_opt: Option<TaskStatus> = None;
            if approval.kind == ApprovalKind::TaskCompletion
                && let Some(ref tid) = approval.task_id
            {
                let task_next = if approve {
                    TaskStatus::Done
                } else {
                    TaskStatus::Blocked
                };
                task_next_opt = Some(task_next);

                if approve {
                    sqlx::query(
                        "UPDATE tasks SET status = ?, kanban_column = ?, version = version + 1, updated_at = ? WHERE id = ?",
                    )
                    .bind(task_next.as_str())
                    .bind(task_next.as_str())
                    .bind(&now_str)
                    .bind(tid)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                } else {
                    sqlx::query(
                        "UPDATE tasks SET status = ?, kanban_column = ?, assigned_agent_id = NULL, version = version + 1, updated_at = ? WHERE id = ?",
                    )
                    .bind(task_next.as_str())
                    .bind(task_next.as_str())
                    .bind(&now_str)
                    .bind(tid)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                }

                if let Some(ref rid) = approval.run_id {
                    if approve {
                        sqlx::query(
                            "UPDATE run_steps SET status = ?, finished_at = ? WHERE run_id = ? AND task_id = ?",
                        )
                        .bind(task_next.as_str())
                        .bind(&now_str)
                        .bind(rid)
                        .bind(tid)
                        .execute(&mut *conn)
                        .await
                        .map_err(map_sqlx_err)?;
                    } else {
                        sqlx::query(
                            "UPDATE run_steps SET status = ?, agent_id = NULL, finished_at = NULL WHERE run_id = ? AND task_id = ?",
                        )
                        .bind(task_next.as_str())
                        .bind(rid)
                        .bind(tid)
                        .execute(&mut *conn)
                        .await
                        .map_err(map_sqlx_err)?;
                    }
                } else if approve {
                    let _ = unlock_ready_downstream_tx(
                        &mut conn,
                        &approval.workspace_id,
                        tid,
                        now,
                        &mut events,
                    )
                    .await?;
                }
            }

            let mut resolved_payload = json!({
                "approval_id": approval_id,
                "kind": approval.kind,
                "status": next_status,
                "decision_note": decision_note,
            });
            if let Some(tn) = task_next_opt {
                resolved_payload["task_status"] = json!(tn);
            }

            events.push(
                insert_audit_tx(
                    &mut conn,
                    &approval.workspace_id,
                    approval.run_id.as_deref(),
                    approval.task_id.as_deref(),
                    approval.agent_id.as_deref(),
                    "approval.resolved",
                    decided_by,
                    resolved_payload,
                )
                .await?,
            );

            let updated = row_to_approval(
                &sqlx::query("SELECT * FROM approvals WHERE id = ?")
                    .bind(approval_id)
                    .fetch_one(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?,
            )?;

            Ok((updated, events))
        }
        .await;

        match res {
            Ok((updated, events)) => {
                commit_tx(conn).await?;
                self.broadcast_events(events);
                if advance_waves
                    && updated.kind == ApprovalKind::TaskCompletion
                    && let Some(ref rid) = updated.run_id
                {
                    let _ = self.advance_run_waves(rid).await?;
                }
                Ok(updated)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    /// Persists an AI-generated conclusion summary inside `approvals.payload_json["ai_summary"]`
    /// and emits an `approval.summarized` audit event.
    pub async fn update_approval_ai_summary(
        &self,
        approval_id: &str,
        ai_summary: Value,
    ) -> LokiroResult<ApprovalRequest> {
        let now = Utc::now();
        let mut conn = begin_immediate(&self.pool).await?;

        let res: LokiroResult<(ApprovalRequest, Vec<AuditEvent>)> = async {
            let existing = row_to_approval(
                &sqlx::query("SELECT * FROM approvals WHERE id = ?")
                    .bind(approval_id)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?
                    .ok_or_else(|| LokiroError::NotFound(format!("approval '{approval_id}'")))?,
            )?;

            let mut payload_map = match existing.payload {
                Value::Object(map) => map,
                _ => serde_json::Map::new(),
            };
            payload_map.insert("ai_summary".to_string(), ai_summary.clone());
            let payload_str = serde_json::to_string(&Value::Object(payload_map))
                .map_err(|e| LokiroError::Internal(e.to_string()))?;

            sqlx::query("UPDATE approvals SET payload_json = ? WHERE id = ?")
                .bind(&payload_str)
                .bind(approval_id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;

            let ev = insert_audit_tx(
                &mut conn,
                &existing.workspace_id,
                existing.run_id.as_deref(),
                existing.task_id.as_deref(),
                existing.agent_id.as_deref(),
                "approval.summarized",
                "orchestrator",
                json!({
                    "approval_id": approval_id,
                    "ai_summary": ai_summary,
                    "summarized_at": fmt_dt(now),
                }),
            )
            .await?;

            let updated = row_to_approval(
                &sqlx::query("SELECT * FROM approvals WHERE id = ?")
                    .bind(approval_id)
                    .fetch_one(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?,
            )?;

            Ok((updated, vec![ev]))
        }
        .await;

        match res {
            Ok((updated, events)) => {
                commit_tx(conn).await?;
                self.broadcast_events(events);
                Ok(updated)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    /// Resolves a pending approval with human supplemental instructions and resets a
    /// `TaskCompletion` task/step back to `ready` so the orchestrator can continue work.
    pub async fn continue_approval_with_supplement(
        &self,
        approval_id: &str,
        decided_by: &str,
        supplement: &str,
    ) -> LokiroResult<ApprovalRequest> {
        let trimmed = supplement.trim();
        if trimmed.is_empty() {
            return Err(LokiroError::Validation(
                "supplement text is required to continue task".to_string(),
            ));
        }

        let approval = self.get_approval(approval_id).await?;
        if approval.status != ApprovalStatus::Pending {
            return Err(LokiroError::Conflict(format!(
                "approval '{approval_id}' is already {:?}",
                approval.status
            )));
        }

        if approval.kind == ApprovalKind::ContextPatch
            && let Some(proposal_id) = approval.payload.get("proposal_id").and_then(Value::as_str)
        {
            self.resolve_context_patch(proposal_id, false, decided_by, Some(trimmed))
                .await?;
        }

        let now = Utc::now();
        let now_str = fmt_dt(now);
        let mut conn = begin_immediate(&self.pool).await?;

        let res: LokiroResult<(ApprovalRequest, Vec<AuditEvent>)> = async {
            let mut payload_map = match approval.payload.clone() {
                Value::Object(map) => map,
                _ => serde_json::Map::new(),
            };
            payload_map.insert(
                "resolution_action".to_string(),
                Value::String("continue_with_supplement".to_string()),
            );
            payload_map.insert(
                "supplement".to_string(),
                Value::String(trimmed.to_string()),
            );
            let payload_str = serde_json::to_string(&Value::Object(payload_map))
                .map_err(|e| LokiroError::Internal(e.to_string()))?;

            let upd = sqlx::query(
                r#"
                UPDATE approvals
                SET status = 'rejected', decided_by = ?, decision_note = ?, decided_at = ?, payload_json = ?
                WHERE id = ? AND status = 'pending'
                "#,
            )
            .bind(decided_by)
            .bind(trimmed)
            .bind(&now_str)
            .bind(&payload_str)
            .bind(approval_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            if upd.rows_affected() != 1 {
                return Err(LokiroError::Conflict(format!(
                    "approval '{approval_id}' was resolved concurrently"
                )));
            }

            let mut events = Vec::new();
            if let Some(ref tid) = approval.task_id {
                let task_row = sqlx::query("SELECT metadata_json FROM tasks WHERE id = ?")
                    .bind(tid)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                if let Some(row) = task_row {
                    let raw_meta: String = row.get("metadata_json");
                    let mut meta_map = match serde_json::from_str::<Value>(&raw_meta) {
                        Ok(Value::Object(map)) => map,
                        _ => serde_json::Map::new(),
                    };
                    let mut history = meta_map
                        .get("human_supplements")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    history.push(json!({
                        "note": trimmed,
                        "approval_id": approval_id,
                        "decided_by": decided_by,
                        "created_at": now_str,
                    }));
                    meta_map.insert("human_supplements".to_string(), Value::Array(history));
                    meta_map.insert(
                        "latest_human_supplement".to_string(),
                        Value::String(trimmed.to_string()),
                    );
                    let meta_str = serde_json::to_string(&Value::Object(meta_map))
                        .map_err(|e| LokiroError::Internal(e.to_string()))?;

                    if approval.kind == ApprovalKind::TaskCompletion {
                        sqlx::query(
                            "UPDATE tasks SET status = 'ready', kanban_column = 'ready', assigned_agent_id = NULL, metadata_json = ?, version = version + 1, updated_at = ? WHERE id = ?",
                        )
                        .bind(&meta_str)
                        .bind(&now_str)
                        .bind(tid)
                        .execute(&mut *conn)
                        .await
                        .map_err(map_sqlx_err)?;

                        if let Some(ref rid) = approval.run_id {
                            sqlx::query(
                                "UPDATE run_steps SET status = 'ready', agent_id = NULL, started_at = NULL, finished_at = NULL, error_message = NULL WHERE run_id = ? AND task_id = ?",
                            )
                            .bind(rid)
                            .bind(tid)
                            .execute(&mut *conn)
                            .await
                            .map_err(map_sqlx_err)?;

                            let run_upd = sqlx::query(
                                "UPDATE workflow_runs SET status = 'running', finished_at = NULL WHERE id = ? AND status = 'waiting_approval'",
                            )
                            .bind(rid)
                            .execute(&mut *conn)
                            .await
                            .map_err(map_sqlx_err)?;

                            if run_upd.rows_affected() > 0 {
                                events.push(
                                    insert_audit_tx(
                                        &mut conn,
                                        &approval.workspace_id,
                                        Some(rid),
                                        Some(tid),
                                        None,
                                        "run.resumed",
                                        decided_by,
                                        json!({
                                            "status": RunStatus::Running,
                                            "reason": "continue_with_supplement",
                                        }),
                                    )
                                    .await?,
                                );
                            }

                            sqlx::query(
                                r#"
                                UPDATE approvals
                                SET status = 'expired', decided_by = ?, decision_note = 'Superseded by human supplement revision', decided_at = ?
                                WHERE run_id = ? AND task_id = ? AND kind = 'task_completion' AND status = 'pending' AND id != ?
                                "#,
                            )
                            .bind(decided_by)
                            .bind(&now_str)
                            .bind(rid)
                            .bind(tid)
                            .bind(approval_id)
                            .execute(&mut *conn)
                            .await
                            .map_err(map_sqlx_err)?;
                        }
                    } else {
                        sqlx::query(
                            "UPDATE tasks SET metadata_json = ?, version = version + 1, updated_at = ? WHERE id = ?",
                        )
                        .bind(&meta_str)
                        .bind(&now_str)
                        .bind(tid)
                        .execute(&mut *conn)
                        .await
                        .map_err(map_sqlx_err)?;
                    }
                }
            }

            events.push(
                insert_audit_tx(
                    &mut conn,
                    &approval.workspace_id,
                    approval.run_id.as_deref(),
                    approval.task_id.as_deref(),
                    approval.agent_id.as_deref(),
                    "approval.resolved",
                    decided_by,
                    json!({
                        "approval_id": approval_id,
                        "kind": approval.kind,
                        "status": ApprovalStatus::Rejected,
                        "task_status": if approval.kind == ApprovalKind::TaskCompletion { Some(TaskStatus::Ready) } else { None },
                        "action": "continue_with_supplement",
                        "decision_note": trimmed,
                    }),
                )
                .await?,
            );

            events.push(
                insert_audit_tx(
                    &mut conn,
                    &approval.workspace_id,
                    approval.run_id.as_deref(),
                    approval.task_id.as_deref(),
                    approval.agent_id.as_deref(),
                    "approval.continued",
                    decided_by,
                    json!({
                        "approval_id": approval_id,
                        "run_id": approval.run_id,
                        "task_id": approval.task_id,
                        "supplement": trimmed,
                    }),
                )
                .await?,
            );

            let updated = row_to_approval(
                &sqlx::query("SELECT * FROM approvals WHERE id = ?")
                    .bind(approval_id)
                    .fetch_one(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?,
            )?;

            Ok((updated, events))
        }
        .await;

        match res {
            Ok((updated, events)) => {
                commit_tx(conn).await?;
                self.broadcast_events(events);

                // Record the supplement as a HumanDirective in the matching discussion channel if one exists.
                if let Some(ref rid) = updated.run_id
                    && let Ok(channels) = self.list_channels(&updated.workspace_id, Some(rid)).await
                {
                    let target_channel = if let Some(ref tid) = updated.task_id {
                        let short: String = tid.chars().take(8).collect();
                        channels
                            .iter()
                            .find(|c| c.name.contains(tid.as_str()) || c.name.contains(&short))
                            .or_else(|| channels.first())
                    } else {
                        channels.first()
                    };
                    if let Some(ch) = target_channel {
                        let content = format!("[Supplement & Continue] {trimmed}");
                        let _ = self
                            .post_human_interjection(&ch.id, decided_by, &content, None)
                            .await;
                    }
                }

                Ok(updated)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    // -------------------------------------------------------------------------
    // Append-Only Audit Events & Timeline Replay
    // -------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub async fn append_audit_event(
        &self,
        workspace_id: &str,
        run_id: Option<&str>,
        task_id: Option<&str>,
        agent_id: Option<&str>,
        event_type: &str,
        actor: &str,
        payload: Value,
    ) -> LokiroResult<AuditEvent> {
        let mut conn = self.pool.acquire().await.map_err(map_sqlx_err)?;
        let ev = insert_audit_tx(
            &mut conn,
            workspace_id,
            run_id,
            task_id,
            agent_id,
            event_type,
            actor,
            payload,
        )
        .await?;
        self.broadcast_events(vec![ev.clone()]);
        Ok(ev)
    }

    pub async fn list_timeline(
        &self,
        workspace_id: &str,
        run_id: Option<&str>,
        after_seq: Option<i64>,
        event_type: Option<&str>,
        limit: Option<usize>,
    ) -> LokiroResult<Vec<AuditEvent>> {
        let after = after_seq.unwrap_or(0);
        let lim = limit.unwrap_or(200) as i64;

        let rows = match (run_id, event_type) {
            (Some(rid), Some(et)) => {
                sqlx::query(
                    "SELECT * FROM audit_events WHERE workspace_id = ? AND run_id = ? AND event_type = ? AND seq > ? ORDER BY seq ASC LIMIT ?",
                )
                .bind(workspace_id)
                .bind(rid)
                .bind(et)
                .bind(after)
                .bind(lim)
                .fetch_all(&self.pool)
                .await
                .map_err(map_sqlx_err)?
            }
            (Some(rid), None) => {
                sqlx::query(
                    "SELECT * FROM audit_events WHERE workspace_id = ? AND run_id = ? AND seq > ? ORDER BY seq ASC LIMIT ?",
                )
                .bind(workspace_id)
                .bind(rid)
                .bind(after)
                .bind(lim)
                .fetch_all(&self.pool)
                .await
                .map_err(map_sqlx_err)?
            }
            (None, Some(et)) => {
                sqlx::query(
                    "SELECT * FROM audit_events WHERE workspace_id = ? AND event_type = ? AND seq > ? ORDER BY seq ASC LIMIT ?",
                )
                .bind(workspace_id)
                .bind(et)
                .bind(after)
                .bind(lim)
                .fetch_all(&self.pool)
                .await
                .map_err(map_sqlx_err)?
            }
            (None, None) => {
                sqlx::query(
                    "SELECT * FROM audit_events WHERE workspace_id = ? AND seq > ? ORDER BY seq ASC LIMIT ?",
                )
                .bind(workspace_id)
                .bind(after)
                .bind(lim)
                .fetch_all(&self.pool)
                .await
                .map_err(map_sqlx_err)?
            }
        };

        rows.iter().map(row_to_audit_event).collect()
    }

    /// Returns the most recent `limit` audit events (after optional `after_seq`) in chronological
    /// ascending `seq` order so UI hydration gets the latest tail instead of the oldest window.
    pub async fn list_latest_timeline(
        &self,
        workspace_id: &str,
        run_id: Option<&str>,
        after_seq: Option<i64>,
        event_type: Option<&str>,
        limit: Option<usize>,
    ) -> LokiroResult<Vec<AuditEvent>> {
        let after = after_seq.unwrap_or(0);
        let lim = limit.unwrap_or(200) as i64;

        let rows = match (run_id, event_type) {
            (Some(rid), Some(et)) => {
                sqlx::query(
                    "SELECT * FROM audit_events WHERE workspace_id = ? AND run_id = ? AND event_type = ? AND seq > ? ORDER BY seq DESC LIMIT ?",
                )
                .bind(workspace_id)
                .bind(rid)
                .bind(et)
                .bind(after)
                .bind(lim)
                .fetch_all(&self.pool)
                .await
                .map_err(map_sqlx_err)?
            }
            (Some(rid), None) => {
                sqlx::query(
                    "SELECT * FROM audit_events WHERE workspace_id = ? AND run_id = ? AND seq > ? ORDER BY seq DESC LIMIT ?",
                )
                .bind(workspace_id)
                .bind(rid)
                .bind(after)
                .bind(lim)
                .fetch_all(&self.pool)
                .await
                .map_err(map_sqlx_err)?
            }
            (None, Some(et)) => {
                sqlx::query(
                    "SELECT * FROM audit_events WHERE workspace_id = ? AND event_type = ? AND seq > ? ORDER BY seq DESC LIMIT ?",
                )
                .bind(workspace_id)
                .bind(et)
                .bind(after)
                .bind(lim)
                .fetch_all(&self.pool)
                .await
                .map_err(map_sqlx_err)?
            }
            (None, None) => {
                sqlx::query(
                    "SELECT * FROM audit_events WHERE workspace_id = ? AND seq > ? ORDER BY seq DESC LIMIT ?",
                )
                .bind(workspace_id)
                .bind(after)
                .bind(lim)
                .fetch_all(&self.pool)
                .await
                .map_err(map_sqlx_err)?
            }
        };

        let mut events: Vec<AuditEvent> = rows
            .iter()
            .map(row_to_audit_event)
            .collect::<LokiroResult<Vec<_>>>()?;
        events.reverse();
        Ok(events)
    }

    /// Returns audit events across all workspaces after `after_seq` in ascending `seq` order.
    pub async fn list_timeline_all(
        &self,
        run_id: Option<&str>,
        after_seq: Option<i64>,
        limit: Option<usize>,
    ) -> LokiroResult<Vec<AuditEvent>> {
        let after = after_seq.unwrap_or(0);
        let lim = limit.unwrap_or(500) as i64;

        let rows = if let Some(rid) = run_id {
            sqlx::query(
                "SELECT * FROM audit_events WHERE run_id = ? AND seq > ? ORDER BY seq ASC LIMIT ?",
            )
            .bind(rid)
            .bind(after)
            .bind(lim)
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        } else {
            sqlx::query("SELECT * FROM audit_events WHERE seq > ? ORDER BY seq ASC LIMIT ?")
                .bind(after)
                .bind(lim)
                .fetch_all(&self.pool)
                .await
                .map_err(map_sqlx_err)?
        };

        rows.iter().map(row_to_audit_event).collect()
    }

    // -------------------------------------------------------------------------
    // LLM Token & KV-Cache Telemetry
    // -------------------------------------------------------------------------

    /// Persists an [`LlmUsageRecord`], enriching pricing/context defaults and broadcasting
    /// a `"telemetry.usage_recorded"` audit event.
    pub async fn record_llm_usage(&self, mut record: LlmUsageRecord) -> LokiroResult<LlmUsageRecord> {
        if record.id.trim().is_empty() {
            record.id = Uuid::new_v4().to_string();
        }
        if record.phase.trim().is_empty() {
            record.phase = "executing".to_string();
        }
        if record.model.trim().is_empty() {
            record.model = "unknown".to_string();
        }
        if record.context_window.is_none() {
            record.context_window = Some(default_context_window(&record.model));
        }
        if record.context_used_tokens.is_none() {
            record.context_used_tokens = Some(record.total_tokens());
        }
        if record.cost_usd.is_none() || record.cache_savings_usd.is_none() {
            let (est_cost, est_sav) = estimate_usage_cost(
                &record.model,
                record.input_tokens,
                record.cache_read_tokens,
                record.cache_write_tokens,
                record.output_tokens,
            );
            if record.cost_usd.is_none() {
                record.cost_usd = est_cost;
            }
            if record.cache_savings_usd.is_none() {
                record.cache_savings_usd = est_sav;
            }
        }

        let metadata_json = serde_json::to_string(&record.metadata)
            .map_err(|e| LokiroError::Internal(e.to_string()))?;

        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<AuditEvent> = async {
            sqlx::query(
                r#"
                INSERT INTO llm_usage_records (
                    id, workspace_id, run_id, task_id, step_id, agent_id,
                    provider, transport, model, phase,
                    input_tokens, cache_read_tokens, cache_write_tokens, output_tokens, thinking_tokens,
                    context_window, context_used_tokens, ttft_ms, streaming_ms, duration_ms,
                    tool_calls_count, tool_exec_ms, cost_usd, cache_savings_usd, estimated,
                    metadata_json, created_at
                )
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&record.id)
            .bind(&record.workspace_id)
            .bind(&record.run_id)
            .bind(&record.task_id)
            .bind(&record.step_id)
            .bind(&record.agent_id)
            .bind(record.provider.as_str())
            .bind(record.transport.as_str())
            .bind(&record.model)
            .bind(&record.phase)
            .bind(record.input_tokens as i64)
            .bind(record.cache_read_tokens as i64)
            .bind(record.cache_write_tokens as i64)
            .bind(record.output_tokens as i64)
            .bind(record.thinking_tokens as i64)
            .bind(record.context_window.map(|v| v as i64))
            .bind(record.context_used_tokens.map(|v| v as i64))
            .bind(record.ttft_ms.map(|v| v as i64))
            .bind(record.streaming_ms.map(|v| v as i64))
            .bind(record.duration_ms as i64)
            .bind(record.tool_calls_count as i64)
            .bind(record.tool_exec_ms as i64)
            .bind(record.cost_usd)
            .bind(record.cache_savings_usd)
            .bind(if record.estimated { 1i64 } else { 0i64 })
            .bind(metadata_json)
            .bind(fmt_dt(record.created_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let actor = record
                .agent_id
                .as_deref()
                .map(|a| format!("agent:{a}"))
                .unwrap_or_else(|| "system".to_string());

            insert_audit_tx(
                &mut conn,
                &record.workspace_id,
                record.run_id.as_deref(),
                record.task_id.as_deref(),
                record.agent_id.as_deref(),
                "telemetry.usage_recorded",
                &actor,
                json!({
                    "record_id": record.id,
                    "model": record.model,
                    "provider": record.provider,
                    "phase": record.phase,
                    "total_tokens": record.total_tokens(),
                    "cache_read_tokens": record.cache_read_tokens,
                    "cache_hit_pct": record.cache_hit_pct(),
                    "cost_usd": record.cost_usd,
                    "duration_ms": record.duration_ms,
                }),
            )
            .await
        }
        .await;

        match res {
            Ok(ev) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev]);
                Ok(record)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    /// Idempotently upserts a batch of [`LlmUsageRecord`]s by `id` inside a single transaction
    /// without flooding the audit log with per-turn events (used by transcript sync).
    pub async fn upsert_llm_usage_batch(
        &self,
        mut records: Vec<LlmUsageRecord>,
    ) -> LokiroResult<usize> {
        if records.is_empty() {
            return Ok(0);
        }

        for record in &mut records {
            if record.id.trim().is_empty() {
                record.id = Uuid::new_v4().to_string();
            }
            if record.phase.trim().is_empty() {
                record.phase = "executing".to_string();
            }
            if record.model.trim().is_empty() {
                record.model = "unknown".to_string();
            }
            if record.context_window.is_none() {
                record.context_window = Some(default_context_window(&record.model));
            }
            if record.context_used_tokens.is_none() {
                record.context_used_tokens = Some(record.total_tokens());
            }
            if record.cost_usd.is_none() || record.cache_savings_usd.is_none() {
                let (est_cost, est_sav) = estimate_usage_cost(
                    &record.model,
                    record.input_tokens,
                    record.cache_read_tokens,
                    record.cache_write_tokens,
                    record.output_tokens,
                );
                if record.cost_usd.is_none() {
                    record.cost_usd = est_cost;
                }
                if record.cache_savings_usd.is_none() {
                    record.cache_savings_usd = est_sav;
                }
            }
        }

        let count = records.len();
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<()> = async {
            let valid_run_rows: Vec<(String,)> =
                sqlx::query_as("SELECT id FROM workflow_runs")
                    .fetch_all(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
            let valid_runs: std::collections::HashSet<String> =
                valid_run_rows.into_iter().map(|r| r.0).collect();

            let valid_task_rows: Vec<(String,)> = sqlx::query_as("SELECT id FROM tasks")
                .fetch_all(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
            let valid_tasks: std::collections::HashSet<String> =
                valid_task_rows.into_iter().map(|r| r.0).collect();

            for record in &records {
                let effective_run_id = record
                    .run_id
                    .as_deref()
                    .filter(|id| valid_runs.contains(*id));
                let effective_task_id = record
                    .task_id
                    .as_deref()
                    .filter(|id| valid_tasks.contains(*id));
                let metadata_json = serde_json::to_string(&record.metadata)
                    .map_err(|e| LokiroError::Internal(e.to_string()))?;
                sqlx::query(
                    r#"
                    INSERT INTO llm_usage_records (
                        id, workspace_id, run_id, task_id, step_id, agent_id,
                        provider, transport, model, phase,
                        input_tokens, cache_read_tokens, cache_write_tokens, output_tokens, thinking_tokens,
                        context_window, context_used_tokens, ttft_ms, streaming_ms, duration_ms,
                        tool_calls_count, tool_exec_ms, cost_usd, cache_savings_usd, estimated,
                        metadata_json, created_at
                    )
                    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                    ON CONFLICT(id) DO UPDATE SET
                        run_id = COALESCE(excluded.run_id, llm_usage_records.run_id),
                        task_id = COALESCE(excluded.task_id, llm_usage_records.task_id),
                        model = excluded.model,
                        input_tokens = excluded.input_tokens,
                        cache_read_tokens = excluded.cache_read_tokens,
                        cache_write_tokens = excluded.cache_write_tokens,
                        output_tokens = excluded.output_tokens,
                        thinking_tokens = excluded.thinking_tokens,
                        context_window = excluded.context_window,
                        context_used_tokens = excluded.context_used_tokens,
                        duration_ms = excluded.duration_ms,
                        streaming_ms = excluded.streaming_ms,
                        tool_calls_count = excluded.tool_calls_count,
                        tool_exec_ms = excluded.tool_exec_ms,
                        cost_usd = excluded.cost_usd,
                        cache_savings_usd = excluded.cache_savings_usd,
                        estimated = excluded.estimated,
                        metadata_json = excluded.metadata_json
                    "#,
                )
                .bind(&record.id)
                .bind(&record.workspace_id)
                .bind(effective_run_id)
                .bind(effective_task_id)
                .bind(&record.step_id)
                .bind(&record.agent_id)
                .bind(record.provider.as_str())
                .bind(record.transport.as_str())
                .bind(&record.model)
                .bind(&record.phase)
                .bind(record.input_tokens as i64)
                .bind(record.cache_read_tokens as i64)
                .bind(record.cache_write_tokens as i64)
                .bind(record.output_tokens as i64)
                .bind(record.thinking_tokens as i64)
                .bind(record.context_window.map(|v| v as i64))
                .bind(record.context_used_tokens.map(|v| v as i64))
                .bind(record.ttft_ms.map(|v| v as i64))
                .bind(record.streaming_ms.map(|v| v as i64))
                .bind(record.duration_ms as i64)
                .bind(record.tool_calls_count as i64)
                .bind(record.tool_exec_ms as i64)
                .bind(record.cost_usd)
                .bind(record.cache_savings_usd)
                .bind(if record.estimated { 1i64 } else { 0i64 })
                .bind(metadata_json)
                .bind(fmt_dt(record.created_at))
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
            }
            Ok(())
        }
        .await;

        match res {
            Ok(()) => {
                commit_tx(conn).await?;
                Ok(count)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    /// Lists recorded LLM usage rows for a workspace, optionally filtered by `run_id` or `task_id`.
    pub async fn list_llm_usage(
        &self,
        workspace_id: &str,
        run_id: Option<&str>,
        task_id: Option<&str>,
        limit: Option<i64>,
    ) -> LokiroResult<Vec<LlmUsageRecord>> {
        let lim = limit.unwrap_or(2000).clamp(1, 10_000);
        let rows = match (run_id, task_id) {
            (Some(rid), Some(tid)) => {
                sqlx::query(
                    "SELECT * FROM llm_usage_records WHERE workspace_id = ? AND run_id = ? AND task_id = ? ORDER BY created_at DESC LIMIT ?",
                )
                .bind(workspace_id)
                .bind(rid)
                .bind(tid)
                .bind(lim)
                .fetch_all(&self.pool)
                .await
                .map_err(map_sqlx_err)?
            }
            (Some(rid), None) => {
                sqlx::query(
                    "SELECT * FROM llm_usage_records WHERE workspace_id = ? AND run_id = ? ORDER BY created_at DESC LIMIT ?",
                )
                .bind(workspace_id)
                .bind(rid)
                .bind(lim)
                .fetch_all(&self.pool)
                .await
                .map_err(map_sqlx_err)?
            }
            (None, Some(tid)) => {
                sqlx::query(
                    "SELECT * FROM llm_usage_records WHERE workspace_id = ? AND task_id = ? ORDER BY created_at DESC LIMIT ?",
                )
                .bind(workspace_id)
                .bind(tid)
                .bind(lim)
                .fetch_all(&self.pool)
                .await
                .map_err(map_sqlx_err)?
            }
            (None, None) => {
                sqlx::query(
                    "SELECT * FROM llm_usage_records WHERE workspace_id = ? ORDER BY created_at DESC LIMIT ?",
                )
                .bind(workspace_id)
                .bind(lim)
                .fetch_all(&self.pool)
                .await
                .map_err(map_sqlx_err)?
            }
        };

        rows.iter().map(row_to_llm_usage_record).collect()
    }

    // =========================================================================
    // Durable Orchestrator Runtime State, Jobs, Pending Merges & Sessions
    // =========================================================================

    /// Inserts or updates durable dispatch/override/decomposing state for a workflow run.
    pub async fn upsert_run_runtime_state(
        &self,
        state: RunRuntimeState,
    ) -> LokiroResult<RunRuntimeState> {
        let now_str = fmt_dt(state.updated_at);
        sqlx::query(
            r#"
            INSERT INTO run_runtime_state (
                run_id, workspace_id, dispatch_mode, decomposing,
                override_provider, override_model, override_effort,
                recovery_attempts, last_error, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(run_id) DO UPDATE SET
                workspace_id = excluded.workspace_id,
                dispatch_mode = excluded.dispatch_mode,
                decomposing = excluded.decomposing,
                override_provider = excluded.override_provider,
                override_model = excluded.override_model,
                override_effort = excluded.override_effort,
                recovery_attempts = excluded.recovery_attempts,
                last_error = excluded.last_error,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&state.run_id)
        .bind(&state.workspace_id)
        .bind(state.dispatch_mode.as_str())
        .bind(if state.decomposing { 1i64 } else { 0i64 })
        .bind(state.override_provider.map(|p| p.as_str().to_string()))
        .bind(&state.override_model)
        .bind(state.override_effort.map(|e| e.as_str().to_string()))
        .bind(state.recovery_attempts as i64)
        .bind(&state.last_error)
        .bind(&now_str)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;

        Ok(state)
    }

    /// Fetches durable orchestrator state for `run_id`, if present.
    pub async fn get_run_runtime_state(
        &self,
        run_id: &str,
    ) -> LokiroResult<Option<RunRuntimeState>> {
        let row = sqlx::query("SELECT * FROM run_runtime_state WHERE run_id = ?")
            .bind(run_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        row.as_ref().map(row_to_run_runtime_state).transpose()
    }

    /// Updates the durable `decomposing` flag for `run_id`.
    pub async fn set_run_decomposing(&self, run_id: &str, decomposing: bool) -> LokiroResult<()> {
        sqlx::query("UPDATE run_runtime_state SET decomposing = ?, updated_at = ? WHERE run_id = ?")
            .bind(if decomposing { 1i64 } else { 0i64 })
            .bind(fmt_dt(Utc::now()))
            .bind(run_id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        Ok(())
    }

    /// Increments `recovery_attempts` and stores optional `last_error` on `run_runtime_state`.
    pub async fn increment_run_recovery_attempts(
        &self,
        run_id: &str,
        last_error: Option<&str>,
    ) -> LokiroResult<()> {
        sqlx::query(
            r#"
            UPDATE run_runtime_state
            SET recovery_attempts = recovery_attempts + 1,
                last_error = COALESCE(?, last_error),
                updated_at = ?
            WHERE run_id = ?
            "#,
        )
        .bind(last_error)
        .bind(fmt_dt(Utc::now()))
        .bind(run_id)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    /// Lists all active (`running` or `waiting_approval`) workflow runs across all workspaces.
    pub async fn list_active_runs_all_workspaces(&self) -> LokiroResult<Vec<WorkflowRun>> {
        let rows = sqlx::query(
            "SELECT * FROM workflow_runs WHERE status IN ('running', 'waiting_approval') ORDER BY created_at ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        rows.iter().map(row_to_run).collect()
    }

    /// Inserts a new durable [`RuntimeJob`] record.
    pub async fn create_runtime_job(&self, mut job: RuntimeJob) -> LokiroResult<RuntimeJob> {
        if job.id.trim().is_empty() {
            job.id = Uuid::new_v4().to_string();
        }
        let payload_str = serde_json::to_string(&job.payload_json)
            .map_err(|e| LokiroError::Internal(e.to_string()))?;
        sqlx::query(
            r#"
            INSERT INTO runtime_jobs (
                id, workspace_id, run_id, task_id, job_kind, status,
                provider, transport, agent_id, conversation_id, model, effort,
                attempt_count, last_error, payload_json, started_at, updated_at, finished_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&job.id)
        .bind(&job.workspace_id)
        .bind(&job.run_id)
        .bind(&job.task_id)
        .bind(job.job_kind.as_str())
        .bind(job.status.as_str())
        .bind(job.provider.map(|p| p.as_str().to_string()))
        .bind(job.transport.map(|t| t.as_str().to_string()))
        .bind(&job.agent_id)
        .bind(&job.conversation_id)
        .bind(&job.model)
        .bind(job.effort.map(|e| e.as_str().to_string()))
        .bind(job.attempt_count as i64)
        .bind(&job.last_error)
        .bind(payload_str)
        .bind(fmt_dt(job.started_at))
        .bind(fmt_dt(job.updated_at))
        .bind(job.finished_at.map(fmt_dt))
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(job)
    }

    /// Persists the live `conversation_id` (and resolved `model` if present) on a [`RuntimeJob`].
    pub async fn update_runtime_job_conversation(
        &self,
        job_id: &str,
        conversation_id: &str,
        model: Option<&str>,
    ) -> LokiroResult<()> {
        sqlx::query(
            r#"
            UPDATE runtime_jobs
            SET conversation_id = ?,
                model = COALESCE(?, model),
                updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(conversation_id)
        .bind(model)
        .bind(fmt_dt(Utc::now()))
        .bind(job_id)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    /// Marks a [`RuntimeJob`] terminal (`completed`, `failed`, or `cancelled`) with optional error.
    pub async fn finish_runtime_job(
        &self,
        job_id: &str,
        status: RuntimeJobStatus,
        last_error: Option<&str>,
    ) -> LokiroResult<()> {
        let now_str = fmt_dt(Utc::now());
        sqlx::query(
            r#"
            UPDATE runtime_jobs
            SET status = ?,
                last_error = COALESCE(?, last_error),
                updated_at = ?,
                finished_at = COALESCE(finished_at, ?)
            WHERE id = ?
            "#,
        )
        .bind(status.as_str())
        .bind(last_error)
        .bind(&now_str)
        .bind(&now_str)
        .bind(job_id)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    /// Cancels all `pending`/`running` jobs associated with `run_id`.
    pub async fn cancel_runtime_jobs_for_run(
        &self,
        run_id: &str,
        reason: &str,
    ) -> LokiroResult<usize> {
        let now_str = fmt_dt(Utc::now());
        let res = sqlx::query(
            r#"
            UPDATE runtime_jobs
            SET status = 'cancelled',
                last_error = COALESCE(last_error, ?),
                updated_at = ?,
                finished_at = COALESCE(finished_at, ?)
            WHERE run_id = ? AND status IN ('pending', 'running')
            "#,
        )
        .bind(reason)
        .bind(&now_str)
        .bind(&now_str)
        .bind(run_id)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(res.rows_affected() as usize)
    }

    /// Lists all `pending` or `running` [`RuntimeJob`] records (optionally scoped to `run_id`).
    pub async fn list_active_runtime_jobs(
        &self,
        run_id: Option<&str>,
    ) -> LokiroResult<Vec<RuntimeJob>> {
        let rows = if let Some(rid) = run_id {
            sqlx::query(
                "SELECT * FROM runtime_jobs WHERE run_id = ? AND status IN ('pending', 'running') ORDER BY started_at ASC",
            )
            .bind(rid)
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        } else {
            sqlx::query(
                "SELECT * FROM runtime_jobs WHERE status IN ('pending', 'running') ORDER BY started_at ASC",
            )
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        };
        rows.iter().map(row_to_runtime_job).collect()
    }

    /// Returns `true` if `task_id` currently has an active (`pending` | `running`) job of `kind`.
    pub async fn has_active_runtime_job_for_task(
        &self,
        task_id: &str,
        kind: RuntimeJobKind,
    ) -> LokiroResult<bool> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM runtime_jobs WHERE task_id = ? AND job_kind = ? AND status IN ('pending', 'running')",
        )
        .bind(task_id)
        .bind(kind.as_str())
        .fetch_one(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(count > 0)
    }

    /// Counts historical + active jobs of `kind` for `task_id` (optionally scoped to `run_id`).
    pub async fn count_runtime_jobs_for_task(
        &self,
        run_id: Option<&str>,
        task_id: &str,
        kind: RuntimeJobKind,
    ) -> LokiroResult<u32> {
        let count: i64 = if let Some(rid) = run_id {
            sqlx::query_scalar(
                "SELECT COUNT(*) FROM runtime_jobs WHERE run_id = ? AND task_id = ? AND job_kind = ?",
            )
            .bind(rid)
            .bind(task_id)
            .bind(kind.as_str())
            .fetch_one(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        } else {
            sqlx::query_scalar(
                "SELECT COUNT(*) FROM runtime_jobs WHERE task_id = ? AND job_kind = ?",
            )
            .bind(task_id)
            .bind(kind.as_str())
            .fetch_one(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        };
        Ok(count.max(0) as u32)
    }

    /// Returns the set of `task_id`s currently executing an active `decompose` job in `run_id`.
    pub async fn get_active_decomposing_task_ids(
        &self,
        run_id: &str,
    ) -> LokiroResult<HashSet<String>> {
        let rows: Vec<(String,)> = sqlx::query_as(
            "SELECT task_id FROM runtime_jobs WHERE run_id = ? AND job_kind = 'decompose' AND status IN ('pending', 'running')",
        )
        .bind(run_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(rows.into_iter().map(|r| r.0).collect())
    }

    /// Persists a deferred worktree merge record for `(run_id, task_id)`.
    pub async fn upsert_pending_worktree_merge(
        &self,
        rec: PendingWorktreeMergeRecord,
    ) -> LokiroResult<()> {
        sqlx::query(
            r#"
            INSERT INTO pending_worktree_merges (
                run_id, task_id, repo_root, worktree_path, branch, target_branch, created_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(run_id, task_id) DO UPDATE SET
                repo_root = excluded.repo_root,
                worktree_path = excluded.worktree_path,
                branch = excluded.branch,
                target_branch = excluded.target_branch,
                created_at = excluded.created_at
            "#,
        )
        .bind(&rec.run_id)
        .bind(&rec.task_id)
        .bind(&rec.repo_root)
        .bind(&rec.worktree_path)
        .bind(&rec.branch)
        .bind(&rec.target_branch)
        .bind(fmt_dt(rec.created_at))
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    /// Atomically removes and returns the pending worktree merge for `(run_id, task_id)`.
    pub async fn take_pending_worktree_merge(
        &self,
        run_id: &str,
        task_id: &str,
    ) -> LokiroResult<Option<PendingWorktreeMergeRecord>> {
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<Option<PendingWorktreeMergeRecord>> = async {
            let row = sqlx::query(
                "SELECT * FROM pending_worktree_merges WHERE run_id = ? AND task_id = ?",
            )
            .bind(run_id)
            .bind(task_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;
            let parsed = row.as_ref().map(row_to_pending_worktree_merge).transpose()?;
            if parsed.is_some() {
                sqlx::query("DELETE FROM pending_worktree_merges WHERE run_id = ? AND task_id = ?")
                    .bind(run_id)
                    .bind(task_id)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
            }
            Ok(parsed)
        }
        .await;
        match res {
            Ok(rec) => {
                commit_tx(conn).await?;
                Ok(rec)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    /// Atomically removes and returns all pending worktree merges for `run_id`.
    pub async fn take_all_pending_worktree_merges_for_run(
        &self,
        run_id: &str,
    ) -> LokiroResult<Vec<PendingWorktreeMergeRecord>> {
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<Vec<PendingWorktreeMergeRecord>> = async {
            let rows = sqlx::query("SELECT * FROM pending_worktree_merges WHERE run_id = ?")
                .bind(run_id)
                .fetch_all(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
            let parsed: Vec<PendingWorktreeMergeRecord> = rows
                .iter()
                .map(row_to_pending_worktree_merge)
                .collect::<LokiroResult<_>>()?;
            if !parsed.is_empty() {
                sqlx::query("DELETE FROM pending_worktree_merges WHERE run_id = ?")
                    .bind(run_id)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
            }
            Ok(parsed)
        }
        .await;
        match res {
            Ok(items) => {
                commit_tx(conn).await?;
                Ok(items)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    /// Inserts or updates a shared conversation session keyed by `(scope_key, parent_task_id)`.
    pub async fn upsert_shared_session(&self, rec: SharedSessionRecord) -> LokiroResult<()> {
        let turns_str = serde_json::to_string(&rec.turns_json)
            .map_err(|e| LokiroError::Internal(e.to_string()))?;
        sqlx::query(
            r#"
            INSERT INTO shared_sessions (
                scope_key, parent_task_id, conversation_id, provider, transport, model, turns_json, updated_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(scope_key, parent_task_id) DO UPDATE SET
                conversation_id = excluded.conversation_id,
                provider = excluded.provider,
                transport = excluded.transport,
                model = excluded.model,
                turns_json = excluded.turns_json,
                updated_at = excluded.updated_at
            "#,
        )
        .bind(&rec.scope_key)
        .bind(&rec.parent_task_id)
        .bind(&rec.conversation_id)
        .bind(rec.provider.as_str())
        .bind(rec.transport.as_str())
        .bind(&rec.model)
        .bind(turns_str)
        .bind(fmt_dt(rec.updated_at))
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(())
    }

    /// Fetches a persisted shared session by `(scope_key, parent_task_id)`.
    pub async fn get_shared_session(
        &self,
        scope_key: &str,
        parent_task_id: &str,
    ) -> LokiroResult<Option<SharedSessionRecord>> {
        let row = sqlx::query(
            "SELECT * FROM shared_sessions WHERE scope_key = ? AND parent_task_id = ?",
        )
        .bind(scope_key)
        .bind(parent_task_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        row.as_ref().map(row_to_shared_session).transpose()
    }

    /// Returns `true` if a shared session exists for `(scope_key, parent_task_id)`.
    pub async fn has_shared_session(
        &self,
        scope_key: &str,
        parent_task_id: &str,
    ) -> LokiroResult<bool> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM shared_sessions WHERE scope_key = ? AND parent_task_id = ?",
        )
        .bind(scope_key)
        .bind(parent_task_id)
        .fetch_one(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(count > 0)
    }

    /// Lists all persisted shared sessions matching `scope_key`, newest first.
    pub async fn list_shared_sessions_for_scope(
        &self,
        scope_key: &str,
    ) -> LokiroResult<Vec<SharedSessionRecord>> {
        let rows = sqlx::query(
            "SELECT * FROM shared_sessions WHERE scope_key = ? ORDER BY updated_at DESC, parent_task_id ASC",
        )
        .bind(scope_key)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        rows.iter().map(row_to_shared_session).collect()
    }

    /// Lists all persisted shared sessions belonging to `workspace_id`, covering
    /// workspace-scoped keys (`ws:{workspace_id}` and `ws:{workspace_id}:...`) as well
    /// as run-scoped keys for workflow runs belonging to `workspace_id`.
    pub async fn list_shared_sessions_for_workspace(
        &self,
        workspace_id: &str,
    ) -> LokiroResult<Vec<SharedSessionRecord>> {
        let ws_scope = format!("ws:{workspace_id}");
        let ws_prefix = format!("ws:{workspace_id}:%");
        let rows = sqlx::query(
            r#"
            SELECT * FROM shared_sessions
            WHERE scope_key = ?
               OR scope_key LIKE ?
               OR scope_key IN (SELECT id FROM workflow_runs WHERE workspace_id = ?)
            ORDER BY updated_at DESC, scope_key ASC, parent_task_id ASC
            "#,
        )
        .bind(&ws_scope)
        .bind(&ws_prefix)
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        rows.iter().map(row_to_shared_session).collect()
    }

    /// Deletes all shared sessions associated with `scope_key`.
    pub async fn delete_shared_sessions_for_scope(&self, scope_key: &str) -> LokiroResult<()> {
        sqlx::query("DELETE FROM shared_sessions WHERE scope_key = ?")
            .bind(scope_key)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        Ok(())
    }

    /// Inserts or updates a durable [`WorktreeMergeConflictRecord`].
    pub async fn upsert_worktree_merge_conflict(
        &self,
        mut rec: WorktreeMergeConflictRecord,
    ) -> LokiroResult<WorktreeMergeConflictRecord> {
        if rec.id.trim().is_empty() {
            rec.id = Uuid::new_v4().to_string();
        }
        rec.resolution_summary = rec
            .resolution_summary
            .as_deref()
            .map(|s| truncate_utf8_bytes(s, MAX_CONFLICT_RESOLUTION_SUMMARY_BYTES));
        rec.last_error = rec
            .last_error
            .as_deref()
            .map(|s| truncate_utf8_bytes(s, MAX_CONFLICT_LAST_ERROR_BYTES));

        let files_json = serde_json::to_string(&rec.conflicted_files)
            .map_err(|e| LokiroError::Internal(e.to_string()))?;
        sqlx::query(
            r#"
            INSERT INTO worktree_merge_conflicts (
                id, workspace_id, run_id, incoming_task_id, incoming_agent_id,
                counterparty_task_id, counterparty_agent_id, branch, target_branch,
                worktree_path, conflicted_files_json, conflict_channel_id, status,
                rounds_attempted, resolved_merge_sha, resolution_summary, last_error,
                created_at, updated_at, resolved_at
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(id) DO UPDATE SET
                incoming_agent_id = excluded.incoming_agent_id,
                counterparty_task_id = excluded.counterparty_task_id,
                counterparty_agent_id = excluded.counterparty_agent_id,
                conflicted_files_json = excluded.conflicted_files_json,
                conflict_channel_id = excluded.conflict_channel_id,
                status = excluded.status,
                rounds_attempted = excluded.rounds_attempted,
                resolved_merge_sha = excluded.resolved_merge_sha,
                resolution_summary = excluded.resolution_summary,
                last_error = excluded.last_error,
                updated_at = excluded.updated_at,
                resolved_at = excluded.resolved_at
            "#,
        )
        .bind(&rec.id)
        .bind(&rec.workspace_id)
        .bind(&rec.run_id)
        .bind(&rec.incoming_task_id)
        .bind(&rec.incoming_agent_id)
        .bind(&rec.counterparty_task_id)
        .bind(&rec.counterparty_agent_id)
        .bind(&rec.branch)
        .bind(&rec.target_branch)
        .bind(&rec.worktree_path)
        .bind(files_json)
        .bind(&rec.conflict_channel_id)
        .bind(rec.status.as_str())
        .bind(i64::from(rec.rounds_attempted))
        .bind(&rec.resolved_merge_sha)
        .bind(&rec.resolution_summary)
        .bind(&rec.last_error)
        .bind(fmt_dt(rec.created_at))
        .bind(fmt_dt(rec.updated_at))
        .bind(rec.resolved_at.map(fmt_dt))
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(rec)
    }

    /// Fetches a single [`WorktreeMergeConflictRecord`] by `conflict_id`.
    pub async fn get_worktree_merge_conflict(
        &self,
        conflict_id: &str,
    ) -> LokiroResult<WorktreeMergeConflictRecord> {
        let row = sqlx::query("SELECT * FROM worktree_merge_conflicts WHERE id = ?")
            .bind(conflict_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| {
                LokiroError::NotFound(format!("worktree merge conflict '{conflict_id}'"))
            })?;
        row_to_worktree_merge_conflict(&row)
    }

    /// Point-lookup for the most recent unresolved conflict for `(run_id, incoming_task_id)`.
    pub async fn find_active_worktree_merge_conflict(
        &self,
        run_id: &str,
        incoming_task_id: &str,
    ) -> LokiroResult<Option<WorktreeMergeConflictRecord>> {
        let row = sqlx::query(
            r#"
            SELECT *
            FROM worktree_merge_conflicts
            WHERE run_id = ?
              AND incoming_task_id = ?
              AND status IN ('resolving', 'escalated', 'failed')
            ORDER BY +created_at DESC
            LIMIT 1
            "#,
        )
        .bind(run_id)
        .bind(incoming_task_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        row.as_ref().map(row_to_worktree_merge_conflict).transpose()
    }

    /// Scalar lookup for the most recent non-empty `agent_id` recorded on `audit_events`
    /// for `(workspace_id, run_id, task_id)`, avoiding full JSON event deserialization.
    pub async fn find_latest_task_agent_id(
        &self,
        workspace_id: &str,
        run_id: &str,
        task_id: &str,
    ) -> LokiroResult<Option<String>> {
        let agent_id: Option<String> = sqlx::query_scalar(
            r#"
            SELECT agent_id
            FROM audit_events
            WHERE run_id = ?
              AND task_id = ?
              AND workspace_id = ?
              AND agent_id IS NOT NULL
              AND TRIM(agent_id) != ''
            ORDER BY seq DESC
            LIMIT 1
            "#,
        )
        .bind(run_id)
        .bind(task_id)
        .bind(workspace_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(agent_id)
    }

    /// Lists [`WorktreeMergeConflictRecord`] entries for `workspace_id`, optionally filtered by `run_id`.
    /// When `run_id` is `None`, caps the result to the latest 200 entries to prevent unbounded memory growth.
    pub async fn list_worktree_merge_conflicts(
        &self,
        workspace_id: &str,
        run_id: Option<&str>,
    ) -> LokiroResult<Vec<WorktreeMergeConflictRecord>> {
        let rows = if let Some(rid) = run_id {
            sqlx::query(
                "SELECT * FROM worktree_merge_conflicts WHERE workspace_id = ? AND run_id = ? ORDER BY created_at DESC",
            )
            .bind(workspace_id)
            .bind(rid)
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        } else {
            sqlx::query(
                "SELECT * FROM worktree_merge_conflicts WHERE workspace_id = ? ORDER BY created_at DESC LIMIT ?",
            )
            .bind(workspace_id)
            .bind(DEFAULT_WORKTREE_CONFLICTS_LIST_LIMIT as i64)
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        };
        rows.iter().map(row_to_worktree_merge_conflict).collect()
    }

    /// Updates status, round count, merge SHA, summary, or error for an existing conflict record
    /// in a single `UPDATE ... RETURNING *` round-trip.
    pub async fn update_worktree_merge_conflict_status(
        &self,
        conflict_id: &str,
        status: WorktreeConflictStatus,
        rounds_attempted: Option<u32>,
        resolved_merge_sha: Option<&str>,
        resolution_summary: Option<&str>,
        last_error: Option<&str>,
    ) -> LokiroResult<WorktreeMergeConflictRecord> {
        let now_str = fmt_dt(Utc::now());
        let bounded_summary = resolution_summary
            .map(|s| truncate_utf8_bytes(s, MAX_CONFLICT_RESOLUTION_SUMMARY_BYTES));
        let bounded_error =
            last_error.map(|s| truncate_utf8_bytes(s, MAX_CONFLICT_LAST_ERROR_BYTES));
        let clear_error = i64::from(last_error.is_none() && status == WorktreeConflictStatus::Resolved);
        let resolved_at_param = (status == WorktreeConflictStatus::Resolved).then_some(now_str.as_str());

        let row = sqlx::query(
            r#"
            UPDATE worktree_merge_conflicts
            SET status = ?,
                rounds_attempted = COALESCE(?, rounds_attempted),
                resolved_merge_sha = COALESCE(?, resolved_merge_sha),
                resolution_summary = COALESCE(?, resolution_summary),
                last_error = CASE WHEN ? = 1 THEN NULL ELSE COALESCE(?, last_error) END,
                updated_at = ?,
                resolved_at = COALESCE(?, resolved_at)
            WHERE id = ?
            RETURNING *
            "#,
        )
        .bind(status.as_str())
        .bind(rounds_attempted.map(i64::from))
        .bind(resolved_merge_sha)
        .bind(bounded_summary)
        .bind(clear_error)
        .bind(bounded_error)
        .bind(&now_str)
        .bind(resolved_at_param)
        .bind(conflict_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_err)?
        .ok_or_else(|| {
            LokiroError::NotFound(format!("worktree merge conflict '{conflict_id}'"))
        })?;

        row_to_worktree_merge_conflict(&row)
    }

    /// Releases active leases, idles assigned agents, and resets an interrupted `claimed`/`running`
    /// step & task back to `ready` inside a single `BEGIN IMMEDIATE` transaction.
    pub async fn reset_interrupted_step_to_ready(
        &self,
        workspace_id: &str,
        run_id: &str,
        task_id: &str,
        reason: &str,
    ) -> LokiroResult<bool> {
        let now_str = fmt_dt(Utc::now());
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<(bool, Option<AuditEvent>)> = async {
            sqlx::query(
                "UPDATE file_leases SET released_at = ? WHERE task_id = ? AND released_at IS NULL",
            )
            .bind(&now_str)
            .bind(task_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            sqlx::query(
                "UPDATE agents SET status = 'idle', current_task_id = NULL, last_heartbeat_at = ? WHERE current_task_id = ?",
            )
            .bind(&now_str)
            .bind(task_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let step_upd = sqlx::query(
                r#"
                UPDATE run_steps
                SET status = 'ready',
                    agent_id = NULL,
                    started_at = NULL,
                    finished_at = NULL,
                    error_message = ?
                WHERE run_id = ? AND task_id = ? AND status IN ('claimed', 'running')
                "#,
            )
            .bind(reason)
            .bind(run_id)
            .bind(task_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let task_upd = sqlx::query(
                r#"
                UPDATE tasks
                SET status = 'ready',
                    kanban_column = 'ready',
                    assigned_agent_id = NULL,
                    version = version + 1,
                    updated_at = ?
                WHERE id = ? AND workspace_id = ? AND status IN ('claimed', 'running')
                "#,
            )
            .bind(&now_str)
            .bind(task_id)
            .bind(workspace_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let changed = step_upd.rows_affected() > 0 || task_upd.rows_affected() > 0;
            let event = if changed {
                Some(
                    insert_audit_tx(
                        &mut conn,
                        workspace_id,
                        Some(run_id),
                        Some(task_id),
                        None,
                        "run.step_recovered",
                        "system:recovery",
                        json!({
                            "status": TaskStatus::Ready,
                            "reason": reason,
                        }),
                    )
                    .await?,
                )
            } else {
                None
            };

            Ok((changed, event))
        }
        .await;

        match res {
            Ok((changed, event)) => {
                commit_tx(conn).await?;
                if let Some(ev) = event {
                    self.broadcast_events(vec![ev]);
                }
                Ok(changed)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    /// Expires orphaned `command_execution` approvals for `run_id` when the owning subprocess died.
    pub async fn expire_orphaned_command_approvals(
        &self,
        run_id: &str,
        reason: &str,
    ) -> LokiroResult<usize> {
        let now_str = fmt_dt(Utc::now());
        let res = sqlx::query(
            r#"
            UPDATE approvals
            SET status = 'expired',
                decided_by = 'system:recovery',
                decision_note = ?,
                decided_at = ?
            WHERE run_id = ? AND kind = 'command_execution' AND status = 'pending'
            "#,
        )
        .bind(reason)
        .bind(&now_str)
        .bind(run_id)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(res.rows_affected() as usize)
    }
}

// =============================================================================
// Internal transaction helpers & SQLite row mappers
// =============================================================================

#[allow(clippy::too_many_arguments)]
async fn insert_audit_tx(
    conn: &mut SqliteConnection,
    workspace_id: &str,
    run_id: Option<&str>,
    task_id: Option<&str>,
    agent_id: Option<&str>,
    event_type: &str,
    actor: &str,
    payload: Value,
) -> LokiroResult<AuditEvent> {
    let id = Uuid::new_v4().to_string();
    let now = Utc::now();
    let payload_json = serde_json::to_string(&payload)
        .map_err(|e| LokiroError::Internal(e.to_string()))?;

    let row = sqlx::query(
        r#"
        INSERT INTO audit_events
            (id, workspace_id, run_id, task_id, agent_id, event_type, actor, payload_json, created_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
        RETURNING seq, id, workspace_id, run_id, task_id, agent_id, event_type, actor, payload_json, created_at
        "#,
    )
    .bind(&id)
    .bind(workspace_id)
    .bind(run_id)
    .bind(task_id)
    .bind(agent_id)
    .bind(event_type)
    .bind(actor)
    .bind(payload_json)
    .bind(fmt_dt(now))
    .fetch_one(conn)
    .await
    .map_err(map_sqlx_err)?;

    row_to_audit_event(&row)
}

async fn insert_approval_tx(
    conn: &mut SqliteConnection,
    req: &ApprovalRequest,
) -> LokiroResult<()> {
    let payload_json = serde_json::to_string(&req.payload)
        .map_err(|e| LokiroError::Internal(e.to_string()))?;

    sqlx::query(
        r#"
        INSERT INTO approvals
            (id, workspace_id, run_id, task_id, agent_id, kind, title, description, payload_json, status, decided_by, decision_note, created_at, decided_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(&req.id)
    .bind(&req.workspace_id)
    .bind(&req.run_id)
    .bind(&req.task_id)
    .bind(&req.agent_id)
    .bind(req.kind.as_str())
    .bind(&req.title)
    .bind(&req.description)
    .bind(payload_json)
    .bind(req.status.as_str())
    .bind(&req.decided_by)
    .bind(&req.decision_note)
    .bind(fmt_dt(req.created_at))
    .bind(req.decided_at.map(fmt_dt))
    .execute(conn)
    .await
    .map_err(map_sqlx_err)?;
    Ok(())
}

async fn validate_parent_for_child_tx(
    conn: &mut SqliteConnection,
    workspace_id: &str,
    parent_task_id: &str,
    child_author_type: TaskAuthorType,
    exclude_child_id: &str,
) -> LokiroResult<(TaskNode, usize)> {
    let parent_row = sqlx::query("SELECT * FROM tasks WHERE id = ? AND workspace_id = ?")
        .bind(parent_task_id)
        .bind(workspace_id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(map_sqlx_err)?
        .ok_or_else(|| LokiroError::NotFound(format!("parent task '{parent_task_id}'")))?;
    let parent = row_to_task(&parent_row)?;

    if parent.status == TaskStatus::Cancelled {
        return Err(LokiroError::Validation(format!(
            "cannot attach child node under cancelled task '{parent_task_id}'"
        )));
    }

    if child_author_type == TaskAuthorType::Agent && parent.created_by_type != TaskAuthorType::Human
    {
        return Err(LokiroError::PolicyViolation(format!(
            "agents can only create child nodes one layer beneath human-created tasks; '{parent_task_id}' was created by an agent"
        )));
    }

    let existing_count: i64 = sqlx::query_scalar(
        r#"
        SELECT COUNT(DISTINCT id)
        FROM tasks
        WHERE workspace_id = ?
          AND status <> 'cancelled'
          AND id <> ?
          AND (
            parent_task_id = ?
            OR id IN (
                SELECT to_task_id FROM task_edges WHERE workspace_id = ? AND from_task_id = ?
            )
          )
        "#,
    )
    .bind(workspace_id)
    .bind(exclude_child_id)
    .bind(parent_task_id)
    .bind(workspace_id)
    .bind(parent_task_id)
    .fetch_one(&mut *conn)
    .await
    .map_err(map_sqlx_err)?;

    if existing_count >= MAX_CHILDREN_PER_PARENT as i64 {
        return Err(LokiroError::PolicyViolation(format!(
            "parent task '{parent_task_id}' already has {existing_count} child nodes (max {MAX_CHILDREN_PER_PARENT} per layer)"
        )));
    }

    Ok((parent, existing_count.max(0) as usize))
}

async fn unlock_ready_downstream_tx(
    conn: &mut SqliteConnection,
    workspace_id: &str,
    completed_task_id: &str,
    now: DateTime<Utc>,
    events: &mut Vec<AuditEvent>,
) -> LokiroResult<Vec<String>> {
    let mut unlocked = BTreeSet::new();
    let candidate_rows = sqlx::query(
        "SELECT DISTINCT from_task_id FROM task_edges WHERE workspace_id = ? AND to_task_id = ?",
    )
    .bind(workspace_id)
    .bind(completed_task_id)
    .fetch_all(&mut *conn)
    .await
    .map_err(map_sqlx_err)?;

    let now_str = fmt_dt(now);
    for row in candidate_rows {
        let parent_id: String = row.get("from_task_id");
        let unmet: i64 = sqlx::query_scalar(
            r#"
            SELECT COUNT(*)
            FROM task_edges e
            INNER JOIN tasks t ON t.id = e.to_task_id
            WHERE e.workspace_id = ?
              AND e.from_task_id = ?
              AND e.kind IN ('hard_dependency', 'artifact_handoff')
              AND t.status NOT IN ('done', 'cancelled')
            "#,
        )
        .bind(workspace_id)
        .bind(&parent_id)
        .fetch_one(&mut *conn)
        .await
        .map_err(map_sqlx_err)?;

        if unmet == 0 {
            let parent_before = sqlx::query(
                "SELECT title, status, version FROM tasks WHERE id = ? AND status IN ('backlog', 'blocked')",
            )
            .bind(&parent_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            if let Some(prow) = parent_before {
                let parent_title: String = prow.get("title");
                let prev_status: String = prow.get("status");
                let prev_version: i64 = prow.get("version");
                let upd = sqlx::query(
                    "UPDATE tasks SET status = 'ready', kanban_column = 'ready', version = version + 1, updated_at = ? WHERE id = ? AND status IN ('backlog', 'blocked')",
                )
                .bind(&now_str)
                .bind(&parent_id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
                if upd.rows_affected() > 0 {
                    events.push(
                        insert_audit_tx(
                            &mut *conn,
                            workspace_id,
                            None,
                            Some(&parent_id),
                            None,
                            "task.updated",
                            "system",
                            json!({
                                "title": parent_title,
                                "status": TaskStatus::Ready,
                                "previous_status": prev_status,
                                "version": prev_version + 1,
                                "reason": "prerequisites_satisfied",
                                "completed_task_id": completed_task_id,
                            }),
                        )
                        .await?,
                    );
                    unlocked.insert(parent_id);
                }
            }
        }
    }

    Ok(unlocked.into_iter().collect())
}

async fn cleanup_terminated_run_tx(
    conn: &mut SqliteConnection,
    run: &WorkflowRun,
    terminal_status: RunStatus,
    actor: &str,
    now_str: &str,
    events: &mut Vec<AuditEvent>,
) -> LokiroResult<()> {
    let run_id = run.id.as_str();
    let reason = if terminal_status == RunStatus::Failed {
        "workflow run failed"
    } else {
        "workflow run cancelled"
    };

    // 1. Release all active leases owned by this run.
    sqlx::query(
        "UPDATE file_leases SET released_at = ? WHERE run_id = ? AND released_at IS NULL",
    )
    .bind(now_str)
    .bind(run_id)
    .execute(&mut *conn)
    .await
    .map_err(map_sqlx_err)?;

    // 2. Expire all pending approvals attached to this run.
    sqlx::query(
        r#"
        UPDATE approvals
        SET status = 'expired',
            decided_by = ?,
            decision_note = ?,
            decided_at = ?
        WHERE run_id = ? AND status = 'pending'
        "#,
    )
    .bind(actor)
    .bind(reason)
    .bind(now_str)
    .bind(run_id)
    .execute(&mut *conn)
    .await
    .map_err(map_sqlx_err)?;

    // 3. Cancel non-terminal run_steps and release active tasks/leases/agents so sibling tasks
    // do not stay stuck in claimed/running/in_review after cancellation or failure.
    let step_rows = sqlx::query(
        "SELECT * FROM run_steps WHERE run_id = ? AND status NOT IN ('done', 'failed', 'cancelled')",
    )
    .bind(run_id)
    .fetch_all(&mut *conn)
    .await
    .map_err(map_sqlx_err)?;

    sqlx::query(
        "UPDATE run_steps SET status = 'cancelled', finished_at = COALESCE(finished_at, ?) WHERE run_id = ? AND status NOT IN ('done', 'failed', 'cancelled')",
    )
    .bind(now_str)
    .bind(run_id)
    .execute(&mut *conn)
    .await
    .map_err(map_sqlx_err)?;

    let task_reset_sql = if terminal_status == RunStatus::Cancelled {
        r#"
        UPDATE tasks
        SET status = 'ready', kanban_column = 'ready', assigned_agent_id = NULL, version = version + 1, updated_at = ?
        WHERE id = ? AND workspace_id = ? AND status IN ('claimed', 'running', 'in_review', 'blocked')
        "#
    } else {
        r#"
        UPDATE tasks
        SET status = 'ready', kanban_column = 'ready', assigned_agent_id = NULL, version = version + 1, updated_at = ?
        WHERE id = ? AND workspace_id = ? AND status IN ('claimed', 'running', 'in_review')
        "#
    };

    for srow in &step_rows {
        let step = row_to_run_step(srow)?;

        sqlx::query(
            "UPDATE file_leases SET released_at = ? WHERE task_id = ? AND released_at IS NULL",
        )
        .bind(now_str)
        .bind(&step.task_id)
        .execute(&mut *conn)
        .await
        .map_err(map_sqlx_err)?;

        // Expire any task-scoped pending approvals (e.g., task_completion/task_execution/command)
        // attached to this non-terminal run step whose run_id was left NULL.
        sqlx::query(
            r#"
            UPDATE approvals
            SET status = 'expired',
                decided_by = ?,
                decision_note = ?,
                decided_at = ?
            WHERE task_id = ? AND run_id IS NULL AND kind <> 'context_patch' AND status = 'pending'
            "#,
        )
        .bind(actor)
        .bind(reason)
        .bind(now_str)
        .bind(&step.task_id)
        .execute(&mut *conn)
        .await
        .map_err(map_sqlx_err)?;

        sqlx::query(
            "UPDATE agents SET status = 'idle', current_task_id = NULL, last_heartbeat_at = ? WHERE current_task_id = ?",
        )
        .bind(now_str)
        .bind(&step.task_id)
        .execute(&mut *conn)
        .await
        .map_err(map_sqlx_err)?;

        let upd = sqlx::query(task_reset_sql)
            .bind(now_str)
            .bind(&step.task_id)
            .bind(&run.workspace_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

        if upd.rows_affected() > 0 {
            events.push(
                insert_audit_tx(
                    &mut *conn,
                    &run.workspace_id,
                    Some(run_id),
                    Some(&step.task_id),
                    step.agent_id.as_deref(),
                    "task.released",
                    actor,
                    json!({
                        "reason": reason,
                        "status": TaskStatus::Ready,
                    }),
                )
                .await?,
            );
        }
    }

    // 4. Mark any pending/running durable runtime jobs cancelled and clear decomposing flag.
    sqlx::query(
        r#"
        UPDATE runtime_jobs
        SET status = 'cancelled',
            last_error = COALESCE(last_error, ?),
            updated_at = ?,
            finished_at = COALESCE(finished_at, ?)
        WHERE run_id = ? AND status IN ('pending', 'running')
        "#,
    )
    .bind(reason)
    .bind(now_str)
    .bind(now_str)
    .bind(run_id)
    .execute(&mut *conn)
    .await
    .map_err(map_sqlx_err)?;

    sqlx::query(
        "UPDATE run_runtime_state SET decomposing = 0, updated_at = ? WHERE run_id = ?",
    )
    .bind(now_str)
    .bind(run_id)
    .execute(&mut *conn)
    .await
    .map_err(map_sqlx_err)?;

    Ok(())
}

async fn resolve_active_run_for_task_tx(
    conn: &mut SqliteConnection,
    workspace_id: &str,
    task_id: &str,
    provided_run_id: Option<&str>,
    running_only: bool,
) -> LokiroResult<Option<String>> {
    if let Some(rid) = provided_run_id {
        return Ok(Some(rid.to_string()));
    }
    let query = if running_only {
        r#"
        SELECT rs.run_id
        FROM run_steps rs
        INNER JOIN workflow_runs wr ON wr.id = rs.run_id
        WHERE wr.workspace_id = ?
          AND rs.task_id = ?
          AND wr.status = 'running'
        ORDER BY wr.created_at DESC
        LIMIT 1
        "#
    } else {
        r#"
        SELECT rs.run_id
        FROM run_steps rs
        INNER JOIN workflow_runs wr ON wr.id = rs.run_id
        WHERE wr.workspace_id = ?
          AND rs.task_id = ?
          AND wr.status IN ('running', 'waiting_approval', 'paused')
        ORDER BY wr.created_at DESC
        LIMIT 1
        "#
    };
    let found: Option<String> = sqlx::query_scalar(query)
        .bind(workspace_id)
        .bind(task_id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(map_sqlx_err)?;
    Ok(found)
}

fn parse_json_field<T: serde::de::DeserializeOwned>(raw: &str, field: &str) -> LokiroResult<T> {
    serde_json::from_str(raw)
        .map_err(|e| LokiroError::Storage(format!("invalid JSON in '{field}': {e}")))
}

fn row_to_workspace(row: &SqliteRow) -> LokiroResult<Workspace> {
    let antigravity_project_id = row
        .try_get::<Option<String>, _>("antigravity_project_id")
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    Ok(Workspace {
        id: row.get("id"),
        name: row.get("name"),
        root_path: row.get("root_path"),
        description: row.get("description"),
        default_isolation: IsolationMode::from_str(
            row.get::<String, _>("default_isolation").as_str(),
        )?,
        antigravity_project_id,
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
        updated_at: parse_dt(&row.get::<String, _>("updated_at"))?,
    })
}

fn row_to_doc(row: &SqliteRow) -> LokiroResult<MasterContextDoc> {
    Ok(MasterContextDoc {
        id: row.get("id"),
        workspace_id: row.get("workspace_id"),
        slug: row.get("slug"),
        title: row.get("title"),
        content: row.get("content"),
        version: row.get("version"),
        pinned: row.get::<i64, _>("pinned") != 0,
        tags: parse_json_field(&row.get::<String, _>("tags_json"), "tags_json")?,
        updated_by: row.get("updated_by"),
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
        updated_at: parse_dt(&row.get::<String, _>("updated_at"))?,
    })
}

fn row_to_revision(row: &SqliteRow) -> LokiroResult<MasterContextRevision> {
    Ok(MasterContextRevision {
        id: row.get("id"),
        doc_id: row.get("doc_id"),
        workspace_id: row.get("workspace_id"),
        version: row.get("version"),
        content: row.get("content"),
        summary: row.get("summary"),
        author: row.get("author"),
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
    })
}

fn row_to_proposal(row: &SqliteRow) -> LokiroResult<ContextPatchProposal> {
    Ok(ContextPatchProposal {
        id: row.get("id"),
        workspace_id: row.get("workspace_id"),
        doc_id: row.get("doc_id"),
        base_version: row.get("base_version"),
        proposed_content: row.get("proposed_content"),
        diff_summary: row.get("diff_summary"),
        rationale: row.get("rationale"),
        proposer_agent_id: row.get("proposer_agent_id"),
        task_id: row.get("task_id"),
        status: PatchStatus::from_str(row.get::<String, _>("status").as_str())?,
        reviewed_by: row.get("reviewed_by"),
        review_comment: row.get("review_comment"),
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
        reviewed_at: row
            .get::<Option<String>, _>("reviewed_at")
            .as_deref()
            .map(parse_dt)
            .transpose()?,
    })
}

fn row_to_task(row: &SqliteRow) -> LokiroResult<TaskNode> {
    let preferred_provider = row
        .get::<Option<String>, _>("preferred_provider")
        .as_deref()
        .map(AgentProvider::from_str)
        .transpose()?;

    Ok(TaskNode {
        id: row.get("id"),
        workspace_id: row.get("workspace_id"),
        title: row.get("title"),
        description: row.get("description"),
        status: TaskStatus::from_str(row.get::<String, _>("status").as_str())?,
        priority: row.get("priority"),
        isolation_mode: IsolationMode::from_str(
            row.get::<String, _>("isolation_mode").as_str(),
        )?,
        approval_policy: ApprovalPolicy::from_str(
            row.get::<String, _>("approval_policy").as_str(),
        )?,
        discovery_policy: parse_json_field(
            &row.get::<String, _>("discovery_policy_json"),
            "discovery_policy_json",
        )?,
        write_scope: parse_json_field(
            &row.get::<String, _>("write_scope_json"),
            "write_scope_json",
        )?,
        read_scope: parse_json_field(
            &row.get::<String, _>("read_scope_json"),
            "read_scope_json",
        )?,
        context_doc_ids: parse_json_field(
            &row.get::<String, _>("context_doc_ids_json"),
            "context_doc_ids_json",
        )?,
        assigned_agent_id: row.get("assigned_agent_id"),
        preferred_provider,
        created_by_type: TaskAuthorType::from_str(
            row.get::<String, _>("created_by_type").as_str(),
        )?,
        created_by_id: row.get("created_by_id"),
        parent_task_id: row.get("parent_task_id"),
        kanban_column: row.get("kanban_column"),
        position_x: row.get("position_x"),
        position_y: row.get("position_y"),
        version: row.get("version"),
        metadata: parse_json_field(&row.get::<String, _>("metadata_json"), "metadata_json")?,
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
        updated_at: parse_dt(&row.get::<String, _>("updated_at"))?,
    })
}

fn row_to_edge(row: &SqliteRow) -> LokiroResult<TaskEdge> {
    Ok(TaskEdge {
        id: row.get("id"),
        workspace_id: row.get("workspace_id"),
        from_task_id: row.get("from_task_id"),
        to_task_id: row.get("to_task_id"),
        kind: EdgeKind::from_str(row.get::<String, _>("kind").as_str())?,
        condition: row.get("condition"),
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
    })
}

fn row_to_run(row: &SqliteRow) -> LokiroResult<WorkflowRun> {
    Ok(WorkflowRun {
        id: row.get("id"),
        workspace_id: row.get("workspace_id"),
        plan_hash: row.get("plan_hash"),
        compiled_plan: parse_json_field(
            &row.get::<String, _>("compiled_plan_json"),
            "compiled_plan_json",
        )?,
        status: RunStatus::from_str(row.get::<String, _>("status").as_str())?,
        current_wave: row.get::<i64, _>("current_wave") as usize,
        triggered_by: row.get("triggered_by"),
        started_at: row
            .get::<Option<String>, _>("started_at")
            .as_deref()
            .map(parse_dt)
            .transpose()?,
        finished_at: row
            .get::<Option<String>, _>("finished_at")
            .as_deref()
            .map(parse_dt)
            .transpose()?,
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
    })
}

fn row_to_run_step(row: &SqliteRow) -> LokiroResult<RunStep> {
    Ok(RunStep {
        id: row.get("id"),
        run_id: row.get("run_id"),
        task_id: row.get("task_id"),
        wave_index: row.get::<i64, _>("wave_index") as usize,
        lane_index: row.get::<i64, _>("lane_index") as usize,
        agent_id: row.get("agent_id"),
        status: TaskStatus::from_str(row.get::<String, _>("status").as_str())?,
        worktree_path: row.get("worktree_path"),
        diff_summary: row.get("diff_summary"),
        handoff_summary: row.get("handoff_summary"),
        error_message: row.get("error_message"),
        started_at: row
            .get::<Option<String>, _>("started_at")
            .as_deref()
            .map(parse_dt)
            .transpose()?,
        finished_at: row
            .get::<Option<String>, _>("finished_at")
            .as_deref()
            .map(parse_dt)
            .transpose()?,
    })
}

fn row_to_agent(row: &SqliteRow) -> LokiroResult<AgentInfo> {
    Ok(AgentInfo {
        id: row.get("id"),
        workspace_id: row.get("workspace_id"),
        name: row.get("name"),
        provider: AgentProvider::from_str(row.get::<String, _>("provider").as_str())?,
        transport: AgentTransport::from_str(row.get::<String, _>("transport").as_str())?,
        status: AgentStatus::from_str(row.get::<String, _>("status").as_str())?,
        capabilities: parse_json_field(
            &row.get::<String, _>("capabilities_json"),
            "capabilities_json",
        )?,
        current_task_id: row.get("current_task_id"),
        last_heartbeat_at: parse_dt(&row.get::<String, _>("last_heartbeat_at"))?,
        metadata: parse_json_field(&row.get::<String, _>("metadata_json"), "metadata_json")?,
        registered_at: parse_dt(&row.get::<String, _>("registered_at"))?,
    })
}

fn row_to_lease(row: &SqliteRow) -> LokiroResult<FileLease> {
    Ok(FileLease {
        id: row.get("id"),
        workspace_id: row.get("workspace_id"),
        run_id: row.get("run_id"),
        task_id: row.get("task_id"),
        agent_id: row.get("agent_id"),
        glob_pattern: row.get("glob_pattern"),
        exclusive: row.get::<i64, _>("exclusive") != 0,
        acquired_at: parse_dt(&row.get::<String, _>("acquired_at"))?,
        expires_at: parse_dt(&row.get::<String, _>("expires_at"))?,
    })
}

fn row_to_channel(row: &SqliteRow) -> LokiroResult<DiscussionChannel> {
    Ok(DiscussionChannel {
        id: row.get("id"),
        workspace_id: row.get("workspace_id"),
        run_id: row.get("run_id"),
        name: row.get("name"),
        topic: row.get("topic"),
        participant_task_ids: parse_json_field(
            &row.get::<String, _>("participant_task_ids_json"),
            "participant_task_ids_json",
        )?,
        message_budget: row.get::<i64, _>("message_budget") as u32,
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
    })
}

fn row_to_message(row: &SqliteRow) -> LokiroResult<DiscussionMessage> {
    Ok(DiscussionMessage {
        id: row.get("id"),
        channel_id: row.get("channel_id"),
        workspace_id: row.get("workspace_id"),
        sender_id: row.get("sender_id"),
        sender_name: row.get("sender_name"),
        sender_type: SenderType::from_str(row.get::<String, _>("sender_type").as_str())?,
        task_id: row.get("task_id"),
        content: row.get("content"),
        reply_to_id: row.get("reply_to_id"),
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
    })
}

fn row_to_approval(row: &SqliteRow) -> LokiroResult<ApprovalRequest> {
    Ok(ApprovalRequest {
        id: row.get("id"),
        workspace_id: row.get("workspace_id"),
        run_id: row.get("run_id"),
        task_id: row.get("task_id"),
        agent_id: row.get("agent_id"),
        kind: ApprovalKind::from_str(row.get::<String, _>("kind").as_str())?,
        title: row.get("title"),
        description: row.get("description"),
        payload: parse_json_field(&row.get::<String, _>("payload_json"), "payload_json")?,
        status: ApprovalStatus::from_str(row.get::<String, _>("status").as_str())?,
        decided_by: row.get("decided_by"),
        decision_note: row.get("decision_note"),
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
        decided_at: row
            .get::<Option<String>, _>("decided_at")
            .as_deref()
            .map(parse_dt)
            .transpose()?,
    })
}

fn row_to_audit_event(row: &SqliteRow) -> LokiroResult<AuditEvent> {
    Ok(AuditEvent {
        seq: row.get("seq"),
        id: row.get("id"),
        workspace_id: row.get("workspace_id"),
        run_id: row.get("run_id"),
        task_id: row.get("task_id"),
        agent_id: row.get("agent_id"),
        event_type: row.get("event_type"),
        actor: row.get("actor"),
        payload: parse_json_field(&row.get::<String, _>("payload_json"), "payload_json")?,
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
    })
}

fn row_to_connector_profile(row: &SqliteRow) -> LokiroResult<ConnectorProfile> {
    let effort = row
        .get::<Option<String>, _>("effort")
        .as_deref()
        .map(ReasoningEffort::from_str)
        .transpose()?;

    Ok(ConnectorProfile {
        id: row.get("id"),
        workspace_id: row.get("workspace_id"),
        name: row.get("name"),
        provider: AgentProvider::from_str(row.get::<String, _>("provider").as_str())?,
        transport: AgentTransport::from_str(row.get::<String, _>("transport").as_str())?,
        model: row.get("model"),
        effort,
        roles: parse_json_field(&row.get::<String, _>("roles_json"), "roles_json")?,
        mcp_server_name: row.get("mcp_server_name"),
        custom_mcp_url: row.get("custom_mcp_url"),
        extra_config: parse_json_field(
            &row.get::<String, _>("extra_config_json"),
            "extra_config_json",
        )?,
        enabled: row.get::<i64, _>("enabled") != 0,
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
        updated_at: parse_dt(&row.get::<String, _>("updated_at"))?,
    })
}

fn row_to_llm_usage_record(row: &SqliteRow) -> LokiroResult<LlmUsageRecord> {
    Ok(LlmUsageRecord {
        id: row.get("id"),
        workspace_id: row.get("workspace_id"),
        run_id: row.get("run_id"),
        task_id: row.get("task_id"),
        step_id: row.get("step_id"),
        agent_id: row.get("agent_id"),
        provider: AgentProvider::from_str(row.get::<String, _>("provider").as_str())?,
        transport: AgentTransport::from_str(row.get::<String, _>("transport").as_str())?,
        model: row.get("model"),
        phase: row.get("phase"),
        input_tokens: row.get::<i64, _>("input_tokens").max(0) as u64,
        cache_read_tokens: row.get::<i64, _>("cache_read_tokens").max(0) as u64,
        cache_write_tokens: row.get::<i64, _>("cache_write_tokens").max(0) as u64,
        output_tokens: row.get::<i64, _>("output_tokens").max(0) as u64,
        thinking_tokens: row.get::<i64, _>("thinking_tokens").max(0) as u64,
        context_window: row
            .get::<Option<i64>, _>("context_window")
            .map(|v| v.max(0) as u64),
        context_used_tokens: row
            .get::<Option<i64>, _>("context_used_tokens")
            .map(|v| v.max(0) as u64),
        ttft_ms: row
            .get::<Option<i64>, _>("ttft_ms")
            .map(|v| v.max(0) as u64),
        streaming_ms: row
            .get::<Option<i64>, _>("streaming_ms")
            .map(|v| v.max(0) as u64),
        duration_ms: row.get::<i64, _>("duration_ms").max(0) as u64,
        tool_calls_count: row.get::<i64, _>("tool_calls_count").max(0) as u64,
        tool_exec_ms: row.get::<i64, _>("tool_exec_ms").max(0) as u64,
        cost_usd: row.get("cost_usd"),
        cache_savings_usd: row.get("cache_savings_usd"),
        estimated: row.get::<i64, _>("estimated") != 0,
        metadata: parse_json_field(&row.get::<String, _>("metadata_json"), "metadata_json")?,
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
    })
}

fn row_to_run_runtime_state(row: &SqliteRow) -> LokiroResult<RunRuntimeState> {
    let override_provider = row
        .get::<Option<String>, _>("override_provider")
        .as_deref()
        .map(AgentProvider::from_str)
        .transpose()?;
    let override_effort = row
        .get::<Option<String>, _>("override_effort")
        .as_deref()
        .map(ReasoningEffort::from_str)
        .transpose()?;

    Ok(RunRuntimeState {
        run_id: row.get("run_id"),
        workspace_id: row.get("workspace_id"),
        dispatch_mode: RunDispatchMode::from_str(
            row.get::<String, _>("dispatch_mode").as_str(),
        )?,
        decomposing: row.get::<i64, _>("decomposing") != 0,
        override_provider,
        override_model: row.get("override_model"),
        override_effort,
        recovery_attempts: row.get::<i64, _>("recovery_attempts").max(0) as u32,
        last_error: row.get("last_error"),
        updated_at: parse_dt(&row.get::<String, _>("updated_at"))?,
    })
}

fn row_to_runtime_job(row: &SqliteRow) -> LokiroResult<RuntimeJob> {
    let provider = row
        .get::<Option<String>, _>("provider")
        .as_deref()
        .map(AgentProvider::from_str)
        .transpose()?;
    let transport = row
        .get::<Option<String>, _>("transport")
        .as_deref()
        .map(AgentTransport::from_str)
        .transpose()?;
    let effort = row
        .get::<Option<String>, _>("effort")
        .as_deref()
        .map(ReasoningEffort::from_str)
        .transpose()?;

    Ok(RuntimeJob {
        id: row.get("id"),
        workspace_id: row.get("workspace_id"),
        run_id: row.get("run_id"),
        task_id: row.get("task_id"),
        job_kind: RuntimeJobKind::from_str(row.get::<String, _>("job_kind").as_str())?,
        status: RuntimeJobStatus::from_str(row.get::<String, _>("status").as_str())?,
        provider,
        transport,
        agent_id: row.get("agent_id"),
        conversation_id: row.get("conversation_id"),
        model: row.get("model"),
        effort,
        attempt_count: row.get::<i64, _>("attempt_count").max(1) as u32,
        last_error: row.get("last_error"),
        payload_json: parse_json_field(&row.get::<String, _>("payload_json"), "payload_json")?,
        started_at: parse_dt(&row.get::<String, _>("started_at"))?,
        updated_at: parse_dt(&row.get::<String, _>("updated_at"))?,
        finished_at: row
            .get::<Option<String>, _>("finished_at")
            .as_deref()
            .map(parse_dt)
            .transpose()?,
    })
}

fn row_to_pending_worktree_merge(row: &SqliteRow) -> LokiroResult<PendingWorktreeMergeRecord> {
    Ok(PendingWorktreeMergeRecord {
        run_id: row.get("run_id"),
        task_id: row.get("task_id"),
        repo_root: row.get("repo_root"),
        worktree_path: row.get("worktree_path"),
        branch: row.get("branch"),
        target_branch: row.get("target_branch"),
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
    })
}

fn row_to_shared_session(row: &SqliteRow) -> LokiroResult<SharedSessionRecord> {
    Ok(SharedSessionRecord {
        scope_key: row.get("scope_key"),
        parent_task_id: row.get("parent_task_id"),
        conversation_id: row.get("conversation_id"),
        provider: AgentProvider::from_str(row.get::<String, _>("provider").as_str())?,
        transport: AgentTransport::from_str(row.get::<String, _>("transport").as_str())?,
        model: row.get("model"),
        turns_json: parse_json_field(&row.get::<String, _>("turns_json"), "turns_json")?,
        updated_at: parse_dt(&row.get::<String, _>("updated_at"))?,
    })
}

fn row_to_worktree_merge_conflict(row: &SqliteRow) -> LokiroResult<WorktreeMergeConflictRecord> {
    Ok(WorktreeMergeConflictRecord {
        id: row.get("id"),
        workspace_id: row.get("workspace_id"),
        run_id: row.get("run_id"),
        incoming_task_id: row.get("incoming_task_id"),
        incoming_agent_id: row.get("incoming_agent_id"),
        counterparty_task_id: row.get("counterparty_task_id"),
        counterparty_agent_id: row.get("counterparty_agent_id"),
        branch: row.get("branch"),
        target_branch: row.get("target_branch"),
        worktree_path: row.get("worktree_path"),
        conflicted_files: parse_json_field(
            &row.get::<String, _>("conflicted_files_json"),
            "conflicted_files_json",
        )?,
        conflict_channel_id: row.get("conflict_channel_id"),
        status: WorktreeConflictStatus::from_str(row.get::<String, _>("status").as_str())?,
        rounds_attempted: row.get::<i64, _>("rounds_attempted").max(0) as u32,
        resolved_merge_sha: row.get("resolved_merge_sha"),
        resolution_summary: row.get("resolution_summary"),
        last_error: row.get("last_error"),
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
        updated_at: parse_dt(&row.get::<String, _>("updated_at"))?,
        resolved_at: row
            .get::<Option<String>, _>("resolved_at")
            .as_deref()
            .map(parse_dt)
            .transpose()?,
    })
}

fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_string();
    }
    const SUFFIX: &str = "... [truncated]";
    if max_bytes <= SUFFIX.len() {
        let mut end = max_bytes.min(input.len());
        while end > 0 && !input.is_char_boundary(end) {
            end -= 1;
        }
        return input[..end].to_string();
    }
    let budget = max_bytes - SUFFIX.len();
    let mut end = budget.min(input.len());
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + SUFFIX.len());
    out.push_str(&input[..end]);
    out.push_str(SUFFIX);
    out
}

/// Computes the deterministic, cycle-safe cascade deletion set starting from `root_task_id`
/// within a single workspace.
///
/// Starting with `delete_set = { root_task_id }`, repeats until fixed point:
/// - If `t.parent_task_id` is in `delete_set`, `t.id` is added.
/// - If `t.parent_task_id` is `None` (or empty) and `t.id` has at least one non-self-loop
///   incoming edge `from_task_id -> t.id` where every non-self-loop incoming parent is in
///   `delete_set`, `t.id` is added.
///
/// This cascades multi-level subtrees (including cancelled nodes) and pure-edge branches,
/// protects detached nodes and diamond-shared nodes that still have a surviving external parent,
/// and terminates safely even when cyclic edges exist.
pub fn collect_cascade_delete_task_ids(
    root_task_id: &str,
    tasks: &[(String, Option<String>)],
    edges: &[(String, String)],
) -> Vec<String> {
    let mut incoming_parents: HashMap<&str, HashSet<&str>> = HashMap::new();
    for (from_id, to_id) in edges {
        if from_id == to_id {
            continue;
        }
        incoming_parents
            .entry(to_id.as_str())
            .or_default()
            .insert(from_id.as_str());
    }

    let mut delete_set: HashSet<String> = HashSet::new();
    delete_set.insert(root_task_id.to_string());
    let mut ordered: Vec<String> = vec![root_task_id.to_string()];

    let mut changed = true;
    while changed {
        changed = false;
        for (id, parent_task_id) in tasks {
            if delete_set.contains(id.as_str()) {
                continue;
            }
            let should_delete = match parent_task_id.as_deref().filter(|pid| !pid.is_empty()) {
                Some(pid) => delete_set.contains(pid),
                None => incoming_parents.get(id.as_str()).is_some_and(|parents| {
                    !parents.is_empty() && parents.iter().all(|p| delete_set.contains(*p))
                }),
            };
            if should_delete {
                delete_set.insert(id.clone());
                ordered.push(id.clone());
                changed = true;
            }
        }
    }

    ordered
}
