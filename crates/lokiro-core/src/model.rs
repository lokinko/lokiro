//! Frozen shared domain DTOs, enums, and error types for Lokiro.

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::utils::{lokiro_dto, trim_nonempty, trim_nonempty_owned};

/// Relationship between a Lokiro Workspace and an Antigravity Conversation Project.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")] pub enum WorkspaceProjectBindingStatus { Bound, HostMatched, Mismatch, Unbound }

lokiro_dto!(
    /// Metadata describing an Antigravity or Codex project discovered locally or from the Language Server.
    [Eq] struct AntigravityProjectDescriptor { id: String, name: String, @workspace_paths: Vec<String>, ?provider: String, ?source: String, ?remote_host: String, }
);
lokiro_dto!(
    /// Evaluated Antigravity project binding status for a Lokiro Workspace.
    [Eq] struct WorkspaceAntigravityBinding {
        workspace_id: String, workspace_name: String, normalized_root_path: String, ?antigravity_project_id: String,
        ?host_antigravity_project_id: String, ?host_workspace_root: String, ?matched_project_id: String, ?matched_project_name: String,
        status: WorkspaceProjectBindingStatus, ?warning: String,
    }
);

/// Execution approval & merge mode for a workspace or workflow run (`Default` = HITL gates, `Turbo` = AI auto-review/merge).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[serde(rename_all = "snake_case")] pub enum RunMode { #[default] Default, Turbo }

/// Multi-task scheduling & conversation window topology for a workspace or workflow run.
///
/// - `SequentialSingleWindow` (default): executes tasks strictly sequentially inside a single
///   continuous conversation window, triaging follow-up questions and incremental details between turns.
/// - `Parallel`: explicitly allows concurrent multi-task execution across separate windows.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[serde(rename_all = "snake_case")] pub enum ExecutionMode { #[default] SequentialSingleWindow, Parallel }

impl ExecutionMode {
    /// Returns `true` when this mode enforces sequential single-window execution.
    pub const fn is_sequential_single_window(self) -> bool { matches!(self, Self::SequentialSingleWindow) }

    /// Returns `true` when this mode explicitly enables parallel execution.
    pub const fn is_parallel(self) -> bool { matches!(self, Self::Parallel) }
}

lokiro_dto!(
    /// A collaborative Lokiro working space bound to a repository root.
    [Eq] struct Workspace {
        id: String, name: String, root_path: String, ?description: String, default_isolation: IsolationMode,
        @default_run_mode: RunMode, @default_execution_mode: ExecutionMode, ?antigravity_project_id: String,
        created_at: DateTime<Utc>, updated_at: DateTime<Utc>,
    }
);

/// Optional recurring or one-shot schedule kind reserved for scheduled To-Do triggers.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[serde(rename_all = "snake_case")]
pub enum TodoScheduleKind { #[default] Once, Interval, Cron }

lokiro_dto!(
    /// Result returned when idempotently resolving or creating a workspace by working path.
    [Eq] struct ResolveWorkspaceResult { workspace: Workspace, created: bool, normalized_root_path: String, }
);
lokiro_dto!(
    /// A versioned Master Context document governed by the workspace.
    [Eq] struct MasterContextDoc {
        id: String, workspace_id: String, slug: String, title: String, content: String, version: i64, pinned: bool,
        @tags: Vec<String>, updated_by: String, created_at: DateTime<Utc>, updated_at: DateTime<Utc>,
    }
);
lokiro_dto!(
    /// An immutable historical snapshot of a Master Context document revision.
    [Eq] struct MasterContextRevision {
        id: String, doc_id: String, workspace_id: String, version: i64, content: String, summary: String, author: String, created_at: DateTime<Utc>,
    }
);

/// Lifecycle status of a proposed Master Context patch.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")] pub enum PatchStatus { Pending, Approved, Rejected, Applied, Superseded }

lokiro_dto!(
    /// A controlled write-back proposal targeting a Master Context document.
    [Eq] struct ContextPatchProposal {
        id: String, workspace_id: String, doc_id: String, base_version: i64, proposed_content: String, diff_summary: String, rationale: String,
        ?proposer_agent_id: String, ?task_id: String, status: PatchStatus, ?reviewed_by: String, ?review_comment: String, created_at: DateTime<Utc>, ?reviewed_at: DateTime<Utc>,
    }
);

/// Execution lifecycle state of a task node in Kanban / DAG views.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")] pub enum TaskStatus { Backlog, Ready, Claimed, Running, Blocked, InReview, Done, Failed, Cancelled }
/// Semantic relationship between two task nodes in the workspace DAG.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")] pub enum EdgeKind { HardDependency, SoftContext, ArtifactHandoff }
/// Filesystem isolation strategy enforced when executing a task.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[serde(rename_all = "snake_case")] pub enum IsolationMode { #[default] SharedLock, GitWorktree, ReadOnly }
/// Human-in-the-loop approval policy attached to a task.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[serde(rename_all = "snake_case")] pub enum ApprovalPolicy { #[default] None, BeforeExecute, OnContextWrite, OnComplete, Always }
/// Bounded peer discovery visibility scope for an executing task.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[serde(rename_all = "snake_case")] pub enum DiscoveryMode { Isolated, #[default] #[serde(alias = "same_wave")] UpDownOnly, ChannelScoped, WorkspaceWide }

lokiro_dto!(
    /// Fine-grained peer discovery and discussion budget constraints for a task.
    [Eq] struct DiscoveryPolicy { mode: DiscoveryMode, @allowed_peer_ids: Vec<String>, @allowed_channels: Vec<String>, max_messages_per_run: u32, allow_direct_peer_messaging: bool, }
);
impl Default for DiscoveryPolicy {
    fn default() -> Self {
        Self { mode: DiscoveryMode::UpDownOnly, allowed_peer_ids: Vec::new(), allowed_channels: Vec::new(), max_messages_per_run: 20, allow_direct_peer_messaging: false }
    }
}

pub const DEFAULT_SUBAGENT_MAX_PARALLEL: u8 = 4;
pub const MIN_SUBAGENT_MAX_PARALLEL: u8 = 1;
pub const MAX_SUBAGENT_MAX_PARALLEL: u8 = 8;
const fn default_subagent_max_parallel() -> u8 { DEFAULT_SUBAGENT_MAX_PARALLEL }
const fn default_true() -> bool { true }
fn default_human_author() -> String { "human_director".to_string() }

lokiro_dto!(
    /// Per-task policy governing in-task subagent parallel assistance.
    [Eq] struct SubagentAssistPolicy {
        #[serde(default = "default_true")] enabled: bool,
        #[serde(default = "default_subagent_max_parallel")] max_parallel_subagents: u8,
        #[serde(default = "default_true")] allow_write_delegation: bool,
        ?preferred_model: String,
    }
);
impl Default for SubagentAssistPolicy {
    fn default() -> Self { Self { enabled: true, max_parallel_subagents: DEFAULT_SUBAGENT_MAX_PARALLEL, allow_write_delegation: true, preferred_model: None } }
}

impl SubagentAssistPolicy {
    /// Clamps `max_parallel_subagents` into `1..=8` and normalizes `preferred_model`.
    pub fn normalized(mut self) -> Self {
        self.max_parallel_subagents = self.max_parallel_subagents.clamp(MIN_SUBAGENT_MAX_PARALLEL, MAX_SUBAGENT_MAX_PARALLEL);
        self.preferred_model = trim_nonempty_owned(self.preferred_model);
        self
    }

    /// Parses a [`SubagentAssistPolicy`] from flat or nested task `metadata` JSON (flat overrides nested).
    pub fn from_task_metadata(metadata: &Value) -> Self {
        fn parse_boolish(val: &Value) -> Option<bool> {
            match val {
                Value::Bool(b) => Some(*b),
                Value::Number(n) => n.as_i64().map(|v| v != 0),
                Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
                    "true" | "1" | "yes" | "on" | "enabled" => Some(true),
                    "false" | "0" | "no" | "off" | "disabled" => Some(false),
                    _ => None,
                },
                _ => None,
            }
        }
        fn parse_u8_clamped(val: &Value) -> Option<u8> {
            let raw = match val {
                Value::Number(n) => n.as_i64().or_else(|| n.as_u64().map(|u| u.min(i64::MAX as u64) as i64))?,
                Value::String(s) => s.trim().parse::<i64>().ok()?,
                _ => return None,
            };
            Some(raw.clamp(MIN_SUBAGENT_MAX_PARALLEL as i64, MAX_SUBAGENT_MAX_PARALLEL as i64) as u8)
        }
        fn apply_keys(p: &mut SubagentAssistPolicy, m: &serde_json::Map<String, Value>, en: &[&str], mx: &[&str], wr: &[&str], mo: &[&str]) {
            let get = |ks: &[&str]| ks.iter().find_map(|k| m.get(*k));
            if let Some(v) = get(en).and_then(parse_boolish) { p.enabled = v; }
            if let Some(v) = get(mx).and_then(parse_u8_clamped) { p.max_parallel_subagents = v; }
            if let Some(v) = get(wr).and_then(parse_boolish) { p.allow_write_delegation = v; }
            if let Some(v) = get(mo) {
                match v { Value::String(s) => p.preferred_model = trim_nonempty(Some(s)).map(ToOwned::to_owned), Value::Null => p.preferred_model = None, _ => {} }
            }
        }
        let mut policy = Self::default();
        let Some(map) = metadata.as_object() else { return policy; };
        let apply_nested = |p: &mut Self, obj| apply_keys(p, obj, &["enabled"], &["max_parallel_subagents", "max_parallel"], &["allow_write_delegation", "allow_write"], &["preferred_model", "model"]);
        if let Some(obj) = map.get("subagent_policy").and_then(Value::as_object) { apply_nested(&mut policy, obj); }
        if let Some(obj) = map.get("subagent_assist").and_then(Value::as_object) { apply_nested(&mut policy, obj); }
        apply_keys(&mut policy, map, &["subagent_assist"], &["subagent_max_parallel"], &["subagent_allow_write"], &["subagent_model"]);
        policy.normalized()
    }
}

/// Maximum number of direct child nodes permitted under a single parent task per layer.
pub const MAX_CHILDREN_PER_PARENT: usize = 3;

/// Authorship classification for a task node (human-defined vs agent-created subtask).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[serde(rename_all = "snake_case")] pub enum TaskAuthorType { #[default] Human, Agent }
/// Execution direction used by the DAG Workflow Compiler (unified Bottom-Up pipeline).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[serde(rename_all = "snake_case")] pub enum ExecutionOrder { TopDown, #[default] BottomUp }

lokiro_dto!(
    /// A task node represented simultaneously on the Kanban board and DAG canvas.
    struct TaskNode {
        id: String, workspace_id: String, title: String, description: String, status: TaskStatus, priority: i32,
        isolation_mode: IsolationMode, approval_policy: ApprovalPolicy, discovery_policy: DiscoveryPolicy,
        @write_scope: Vec<String>, @read_scope: Vec<String>, @context_doc_ids: Vec<String>,
        ?assigned_agent_id: String, ?preferred_provider: AgentProvider, @created_by_type: TaskAuthorType,
        #[serde(default = "default_human_author")] created_by_id: String, ?parent_task_id: String,
        kanban_column: String, position_x: f64, position_y: f64, version: i64, @metadata: Value,
        created_at: DateTime<Utc>, updated_at: DateTime<Utc>,
    }
);

impl TaskNode {
    /// Returns the canonical [`crate::PriorityLevel`] tier derived from this task's numeric `priority`.
    pub fn priority_level(&self) -> crate::PriorityLevel {
        crate::PriorityLevel::from_weight(self.priority)
    }

    /// Updates `self.priority` to the tier's canonical weight and stores `"priority_level"` in `self.metadata`.
    pub fn apply_priority_level(&mut self, level: crate::PriorityLevel) {
        self.priority = level.weight();
        level.write_to_task_metadata(&mut self.metadata);
    }

    /// Reads an optional [`crate::TaskScheduleSpec`] stored in `self.metadata["schedule"]`.
    pub fn schedule_spec(&self) -> Option<crate::TaskScheduleSpec> {
        crate::TaskScheduleSpec::from_task_metadata(&self.metadata)
    }
}

lokiro_dto!(
    /// A directed edge between two task nodes in a workspace DAG.
    [Eq] struct TaskEdge { id: String, workspace_id: String, from_task_id: String, to_task_id: String, kind: EdgeKind, ?condition: String, created_at: DateTime<Utc>, }
);
lokiro_dto!(
    /// Input options for compiling an arbitrary entry-node subgraph into a unified Bottom-Up execution plan.
    [Eq] struct CompileOptions { entry_task_ids: Vec<String>, #[serde(default = "default_true")] include_pinned_context: bool, }
);

/// Severity level for DAG compiler diagnostics.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")] pub enum DiagnosticSeverity { Info, Warning, Error }

lokiro_dto!(
    /// A structured diagnostic emitted during DAG compilation.
    [Eq] struct CompilerDiagnostic { code: String, severity: DiagnosticSeverity, message: String, @task_ids: Vec<String>, }
);
lokiro_dto!(
    /// A single compiled task entry in a Bottom-Up DAG execution plan.
    [Eq] struct PlannedTask {
        task_id: String, isolation_mode: IsolationMode, @write_scope: Vec<String>, ?assigned_agent_id: String, ?worktree_branch: String,
        @is_leaf: bool, @requires_human_confirmation: bool, @created_by_type: TaskAuthorType, @depends_on_task_ids: Vec<String>,
    }
);
lokiro_dto!(
    /// A discussion channel automatically provisioned for a compiled workflow run.
    [Eq] struct CompiledChannelSpec { name: String, topic: String, @participant_task_ids: Vec<String>, message_budget: u32, }
);
lokiro_dto!(
    /// Compiled peer visibility entry enforcing bounded discovery for a task.
    [Eq] struct VisibilityEntry { task_id: String, @visible_peer_task_ids: Vec<String>, @visible_channels: Vec<String>, discovery_mode: DiscoveryMode, }
);
lokiro_dto!(
    /// Compiled Master Context and upstream handoff slice plan for a task.
    [Eq] struct ContextPlanEntry { task_id: String, @doc_ids: Vec<String>, @pinned_doc_ids: Vec<String>, @upstream_handoff_task_ids: Vec<String>, }
);
lokiro_dto!(
    /// Deterministic output of the Lokiro DAG Workflow Compiler.
    [Eq] struct CompiledPlan {
        plan_hash: String, workspace_id: String, entry_task_ids: Vec<String>, included_task_ids: Vec<String>,
        @execution_order: ExecutionOrder, @leaf_task_ids: Vec<String>, @human_confirm_task_ids: Vec<String>,
        @tasks: Vec<PlannedTask>, @channels: Vec<CompiledChannelSpec>, @visibility_matrix: Vec<VisibilityEntry>,
        @context_plan: Vec<ContextPlanEntry>, @diagnostics: Vec<CompilerDiagnostic>, has_errors: bool, compiled_at: DateTime<Utc>,
    }
);

/// Overall execution status of a workflow run.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")] pub enum RunStatus { Pending, Running, Paused, WaitingApproval, Completed, Failed, Cancelled }

lokiro_dto!(
    /// A compiled and executing workflow run rooted at selected entry tasks.
    [Eq] struct WorkflowRun {
        id: String, workspace_id: String, plan_hash: String, compiled_plan: CompiledPlan, status: RunStatus,
        @run_mode: RunMode, @execution_mode: ExecutionMode, triggered_by: String, ?started_at: DateTime<Utc>,
        ?finished_at: DateTime<Utc>, created_at: DateTime<Utc>,
    }
);
lokiro_dto!(
    /// Per-task execution step within a workflow run.
    [Eq] struct RunStep {
        id: String, run_id: String, task_id: String, ?agent_id: String, status: TaskStatus, ?worktree_path: String,
        ?diff_summary: String, ?handoff_summary: String, ?error_message: String, ?started_at: DateTime<Utc>, ?finished_at: DateTime<Utc>,
    }
);

/// Supported external/internal agent ecosystems.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")] pub enum AgentProvider { Antigravity, Codex, Gemini, Claude, Custom, Mock }
/// Legal integration transport used by a connected or runtime-launched agent.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")] pub enum AgentTransport {
    McpStreamableHttp, McpStdio, CodexAppServer, CodexExec, CodexApi, GeminiApi, AntigravityCli, AntigravityConversation, InProcess,
}
/// Live liveness status of a registered agent.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")] pub enum AgentStatus { Idle, Busy, Offline, Error }
/// Reasoning effort level configured for an MCP connector or task execution.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")] pub enum ReasoningEffort { Minimal, Low, Medium, High, #[serde(rename = "xhigh")] XHigh, Max }

lokiro_dto!(
    /// Reusable MCP connector profile binding provider, transport, model, and reasoning effort.
    struct ConnectorProfile {
        id: String, workspace_id: String, name: String, provider: AgentProvider, transport: AgentTransport, ?model: String,
        ?effort: ReasoningEffort, @roles: Vec<String>, mcp_server_name: String, ?custom_mcp_url: String, @extra_config: Value,
        enabled: bool, created_at: DateTime<Utc>, updated_at: DateTime<Utc>,
    }
);
lokiro_dto!(
    /// Metadata and heartbeat state for an agent connected to a workspace.
    struct AgentInfo {
        id: String, workspace_id: String, name: String, provider: AgentProvider, transport: AgentTransport, status: AgentStatus,
        @capabilities: Vec<String>, ?current_task_id: String, last_heartbeat_at: DateTime<Utc>, @metadata: Value, registered_at: DateTime<Utc>,
    }
);
lokiro_dto!(
    /// A TTL-backed glob file lease preventing concurrent conflicting edits.
    [Eq] struct FileLease {
        id: String, workspace_id: String, ?run_id: String, task_id: String, agent_id: String, glob_pattern: String,
        exclusive: bool, acquired_at: DateTime<Utc>, expires_at: DateTime<Utc>,
    }
);

/// Origin classification for a discussion message.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")] pub enum SenderType { Agent, HumanDirector, System }

lokiro_dto!(
    /// A scoped discussion channel for bounded multi-agent coordination.
    [Eq] struct DiscussionChannel {
        id: String, workspace_id: String, ?run_id: String, name: String, topic: String, @participant_task_ids: Vec<String>, message_budget: u32, created_at: DateTime<Utc>,
    }
);
lokiro_dto!(
    /// A message posted in a bounded discussion channel.
    [Eq] struct DiscussionMessage {
        id: String, channel_id: String, workspace_id: String, sender_id: String, sender_name: String, sender_type: SenderType,
        ?task_id: String, content: String, ?reply_to_id: String, created_at: DateTime<Utc>,
    }
);

/// Category of a Human-in-the-Loop approval gate.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")] pub enum ApprovalKind { ContextPatch, TaskExecution, TaskCompletion, CommandExecution, FileConflictOverride, Custom }
/// Decision state for an approval request.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")] pub enum ApprovalStatus { Pending, Approved, Rejected, Expired }

lokiro_dto!(
    /// A Human-in-the-Loop approval request surfaced in the Lokiro console.
    struct ApprovalRequest {
        id: String, workspace_id: String, ?run_id: String, ?task_id: String, ?agent_id: String, kind: ApprovalKind,
        title: String, description: String, @payload: Value, status: ApprovalStatus, ?decided_by: String,
        ?decision_note: String, created_at: DateTime<Utc>, ?decided_at: DateTime<Utc>,
    }
);
lokiro_dto!(
    /// An immutable append-only audit event used for timeline replay and WebSocket streaming.
    struct AuditEvent {
        seq: i64, id: String, workspace_id: String, ?run_id: String, ?task_id: String, ?agent_id: String,
        event_type: String, actor: String, @payload: Value, created_at: DateTime<Utc>,
    }
);

/// Unified domain error type across Lokiro crates.
#[derive(Debug, Error)]
pub enum LokiroError {
    #[error("resource not found: {0}")] NotFound(String),
    #[error("conflict: {0}")] Conflict(String),
    #[error("validation error: {0}")] Validation(String),
    #[error("cycle detected in task graph: {}", .0.join(" -> "))] CycleDetected(Vec<String>),
    #[error("file lease denied: {0}")] LeaseDenied(String),
    #[error("policy violation: {0}")] PolicyViolation(String),
    #[error("human approval required: {0}")] ApprovalRequired(String),
    #[error("storage error: {0}")] Storage(String),
    #[error("runtime adapter error: {0}")] Runtime(String),
    #[error("internal error: {0}")] Internal(String),
}

/// Convenience result alias using [`LokiroError`].
pub type LokiroResult<T> = Result<T, LokiroError>;

macro_rules! impl_snake_enum_conv {
    ($($ty:ty => { $( $variant:ident => $str:literal ),+ $(,)? });+ $(;)?) => {$(
        impl $ty { pub const fn as_str(&self) -> &'static str { match self { $( Self::$variant => $str, )+ } } }
        impl std::fmt::Display for $ty { fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(self.as_str()) } }
        impl std::str::FromStr for $ty {
            type Err = LokiroError;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s { $( $str => Ok(Self::$variant), )+ _ => Err(LokiroError::Validation(format!("invalid {} value: '{s}'", stringify!($ty)))) }
            }
        }
    )+};
}

impl_snake_enum_conv!(
    PatchStatus => { Pending => "pending", Approved => "approved", Rejected => "rejected", Applied => "applied", Superseded => "superseded" };
    TaskStatus => { Backlog => "backlog", Ready => "ready", Claimed => "claimed", Running => "running", Blocked => "blocked", InReview => "in_review", Done => "done", Failed => "failed", Cancelled => "cancelled" };
    EdgeKind => { HardDependency => "hard_dependency", SoftContext => "soft_context", ArtifactHandoff => "artifact_handoff" };
    IsolationMode => { SharedLock => "shared_lock", GitWorktree => "git_worktree", ReadOnly => "read_only" };
    ApprovalPolicy => { None => "none", BeforeExecute => "before_execute", OnContextWrite => "on_context_write", OnComplete => "on_complete", Always => "always" };
    DiscoveryMode => { Isolated => "isolated", UpDownOnly => "up_down_only", ChannelScoped => "channel_scoped", WorkspaceWide => "workspace_wide" };
    DiagnosticSeverity => { Info => "info", Warning => "warning", Error => "error" };
    RunStatus => { Pending => "pending", Running => "running", Paused => "paused", WaitingApproval => "waiting_approval", Completed => "completed", Failed => "failed", Cancelled => "cancelled" };
    AgentProvider => { Antigravity => "antigravity", Codex => "codex", Gemini => "gemini", Claude => "claude", Custom => "custom", Mock => "mock" };
    AgentTransport => { McpStreamableHttp => "mcp_streamable_http", McpStdio => "mcp_stdio", CodexAppServer => "codex_app_server", CodexExec => "codex_exec", CodexApi => "codex_api", GeminiApi => "gemini_api", AntigravityCli => "antigravity_cli", AntigravityConversation => "antigravity_conversation", InProcess => "in_process" };
    AgentStatus => { Idle => "idle", Busy => "busy", Offline => "offline", Error => "error" };
    ReasoningEffort => { Minimal => "minimal", Low => "low", Medium => "medium", High => "high", XHigh => "xhigh", Max => "max" };
    SenderType => { Agent => "agent", HumanDirector => "human_director", System => "system" };
    ApprovalKind => { ContextPatch => "context_patch", TaskExecution => "task_execution", TaskCompletion => "task_completion", CommandExecution => "command_execution", FileConflictOverride => "file_conflict_override", Custom => "custom" };
    ApprovalStatus => { Pending => "pending", Approved => "approved", Rejected => "rejected", Expired => "expired" };
    TaskAuthorType => { Human => "human", Agent => "agent" };
    ExecutionOrder => { TopDown => "top_down", BottomUp => "bottom_up" };
    RunMode => { Default => "default", Turbo => "turbo" };
    ExecutionMode => { SequentialSingleWindow => "sequential_single_window", Parallel => "parallel" };
    TodoScheduleKind => { Once => "once", Interval => "interval", Cron => "cron" };
);
