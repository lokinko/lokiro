//! Frozen shared domain DTOs, enums, and error types for Lokiro.

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

/// Relationship between a Lokiro Workspace and an Antigravity Conversation Project.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")] pub enum WorkspaceProjectBindingStatus { Bound, HostMatched, Mismatch, Unbound }

/// Metadata describing an Antigravity or Codex project discovered locally or from the Language Server.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AntigravityProjectDescriptor {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub workspace_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_host: Option<String>,
}

/// Evaluated Antigravity project binding status for a Lokiro Workspace.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct WorkspaceAntigravityBinding {
    pub workspace_id: String,
    pub workspace_name: String,
    pub normalized_root_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub antigravity_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub host_antigravity_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub host_workspace_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub matched_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub matched_project_name: Option<String>,
    pub status: WorkspaceProjectBindingStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub warning: Option<String>,
}

/// Execution approval & merge mode for a workspace or workflow run.
///
/// - `Default`: human-in-the-loop review gates remain active.
/// - `Turbo`: AI model automatically reviews pending approvals and drives overall worktree merging.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[serde(rename_all = "snake_case")] pub enum RunMode { #[default] Default, Turbo }

/// A collaborative Lokiro working space bound to a repository root.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct Workspace {
    pub id: String,
    pub name: String,
    pub root_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub description: Option<String>,
    pub default_isolation: IsolationMode,
    #[serde(default)] pub default_run_mode: RunMode,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub antigravity_project_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Execution lifecycle state of a To-Do automation item.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus { #[default] Pending, Queued, Running, Succeeded, Failed, Cancelled }

impl TodoStatus {
    /// Returns `true` if this To-Do item has reached a terminal lifecycle state.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }
}

/// Priority tier governing To-Do queue ordering (`P0` highest urgency .. `P3` lowest).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[serde(rename_all = "snake_case")]
pub enum TodoPriority {
    #[serde(alias = "P0")] P0,
    #[serde(alias = "P1")] P1,
    #[default]
    #[serde(alias = "P2")] P2,
    #[serde(alias = "P3")] P3,
}

impl TodoPriority {
    /// Ascending sort weight (`0` for `P0`, `3` for `P3`) for priority-first ordering.
    pub const fn sort_weight(self) -> i32 {
        match self { Self::P0 => 0, Self::P1 => 1, Self::P2 => 2, Self::P3 => 3 }
    }

    /// Descending urgency score (`100` for `P0`, `10` for `P3`).
    pub const fn rank_score(self) -> i32 {
        match self { Self::P0 => 100, Self::P1 => 70, Self::P2 => 40, Self::P3 => 10 }
    }
}

/// Optional recurring or one-shot schedule kind reserved for scheduled To-Do triggers.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[serde(rename_all = "snake_case")]
pub enum TodoScheduleKind { #[default] Once, Interval, Cron }

fn default_todo_source() -> String { "manual".to_string() }

/// A persistent To-Do item representing an important or ad-hoc event processed automatically by Lokiro.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct TodoItem {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub workspace_id: Option<String>,
    pub title: String,
    #[serde(default)] pub description: String,
    #[serde(default = "default_todo_source")] pub source: String,
    #[serde(default)] pub event_payload: Value,
    #[serde(default)] pub status: TodoStatus,
    #[serde(default)] pub priority: TodoPriority,
    #[serde(default = "default_true")] pub auto_run: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub preferred_provider: Option<AgentProvider>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub effort: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub schedule_kind: Option<TodoScheduleKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub cron_expr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub next_run_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub last_scheduled_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub result_summary: Option<String>,
    #[serde(default)] pub result_payload: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub error_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub started_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub finished_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Result returned when idempotently resolving or creating a workspace by working path.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ResolveWorkspaceResult { pub workspace: Workspace, pub created: bool, pub normalized_root_path: String }

/// A versioned Master Context document governed by the workspace.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct MasterContextDoc {
    pub id: String,
    pub workspace_id: String,
    pub slug: String,
    pub title: String,
    pub content: String,
    pub version: i64,
    pub pinned: bool,
    #[serde(default)] pub tags: Vec<String>,
    pub updated_by: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// An immutable historical snapshot of a Master Context document revision.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct MasterContextRevision {
    pub id: String,
    pub doc_id: String,
    pub workspace_id: String,
    pub version: i64,
    pub content: String,
    pub summary: String,
    pub author: String,
    pub created_at: DateTime<Utc>,
}

/// Lifecycle status of a proposed Master Context patch.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")] pub enum PatchStatus { Pending, Approved, Rejected, Applied, Superseded }

/// A controlled write-back proposal targeting a Master Context document.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ContextPatchProposal {
    pub id: String,
    pub workspace_id: String,
    pub doc_id: String,
    pub base_version: i64,
    pub proposed_content: String,
    pub diff_summary: String,
    pub rationale: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub proposer_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub task_id: Option<String>,
    pub status: PatchStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub reviewed_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub review_comment: Option<String>,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub reviewed_at: Option<DateTime<Utc>>,
}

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

/// Fine-grained peer discovery and discussion budget constraints for a task.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct DiscoveryPolicy {
    pub mode: DiscoveryMode,
    #[serde(default)] pub allowed_peer_ids: Vec<String>,
    #[serde(default)] pub allowed_channels: Vec<String>,
    pub max_messages_per_run: u32,
    pub allow_direct_peer_messaging: bool,
}

impl Default for DiscoveryPolicy {
    fn default() -> Self {
        Self { mode: DiscoveryMode::UpDownOnly, allowed_peer_ids: Vec::new(), allowed_channels: Vec::new(), max_messages_per_run: 20, allow_direct_peer_messaging: false }
    }
}

/// Default maximum number of concurrent subagents allowed inside a single task.
pub const DEFAULT_SUBAGENT_MAX_PARALLEL: u8 = 4;

/// Minimum configurable per-task parallel subagent count.
pub const MIN_SUBAGENT_MAX_PARALLEL: u8 = 1;

/// Maximum configurable per-task parallel subagent count.
pub const MAX_SUBAGENT_MAX_PARALLEL: u8 = 8;

const fn default_subagent_max_parallel() -> u8 { DEFAULT_SUBAGENT_MAX_PARALLEL }

/// Per-task policy governing in-task subagent parallel assistance.
///
/// Enabled by default for all existing and newly created tasks (`enabled = true`,
/// `max_parallel_subagents = 4`, `allow_write_delegation = true`), and configurable via
/// task metadata (`subagent_assist`, `subagent_max_parallel`, `subagent_allow_write`,
/// `subagent_model`, or nested `subagent_policy`).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct SubagentAssistPolicy {
    #[serde(default = "default_true")] pub enabled: bool,
    #[serde(default = "default_subagent_max_parallel")] pub max_parallel_subagents: u8,
    #[serde(default = "default_true")] pub allow_write_delegation: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub preferred_model: Option<String>,
}

impl Default for SubagentAssistPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            max_parallel_subagents: DEFAULT_SUBAGENT_MAX_PARALLEL,
            allow_write_delegation: true,
            preferred_model: None,
        }
    }
}

impl SubagentAssistPolicy {
    /// Clamps `max_parallel_subagents` into `1..=8` and normalizes `preferred_model`.
    pub fn normalized(mut self) -> Self {
        self.max_parallel_subagents = self
            .max_parallel_subagents
            .clamp(MIN_SUBAGENT_MAX_PARALLEL, MAX_SUBAGENT_MAX_PARALLEL);
        self.preferred_model = self
            .preferred_model
            .and_then(|m| {
                let trimmed = m.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_string())
            });
        self
    }

    /// Parses a [`SubagentAssistPolicy`] from arbitrary task `metadata` JSON.
    ///
    /// Supports both flat keys (`subagent_assist`, `subagent_max_parallel`, `subagent_allow_write`,
    /// `subagent_model`) and nested `subagent_policy` objects. Flat top-level keys override nested
    /// values when both are present. Missing keys fall back to enabled defaults.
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
            let raw: i64 = match val {
                Value::Number(n) => n.as_i64().or_else(|| n.as_u64().map(|u| u.min(i64::MAX as u64) as i64))?,
                Value::String(s) => s.trim().parse::<i64>().ok()?,
                _ => return None,
            };
            Some(raw.clamp(MIN_SUBAGENT_MAX_PARALLEL as i64, MAX_SUBAGENT_MAX_PARALLEL as i64) as u8)
        }

        fn apply_object(policy: &mut SubagentAssistPolicy, map: &serde_json::Map<String, Value>) {
            if let Some(enabled) = map.get("enabled").and_then(parse_boolish) {
                policy.enabled = enabled;
            }
            if let Some(max_p) = map
                .get("max_parallel_subagents")
                .or_else(|| map.get("max_parallel"))
                .and_then(parse_u8_clamped)
            {
                policy.max_parallel_subagents = max_p;
            }
            if let Some(allow_w) = map
                .get("allow_write_delegation")
                .or_else(|| map.get("allow_write"))
                .and_then(parse_boolish)
            {
                policy.allow_write_delegation = allow_w;
            }
            if let Some(model_val) = map.get("preferred_model").or_else(|| map.get("model")) {
                match model_val {
                    Value::String(s) => {
                        let trimmed = s.trim();
                        policy.preferred_model = (!trimmed.is_empty()).then(|| trimmed.to_string());
                    }
                    Value::Null => policy.preferred_model = None,
                    _ => {}
                }
            }
        }

        let mut policy = Self::default();
        let Some(map) = metadata.as_object() else {
            return policy;
        };

        if let Some(nested) = map.get("subagent_policy").and_then(Value::as_object) {
            apply_object(&mut policy, nested);
        }

        if let Some(assist_val) = map.get("subagent_assist") {
            if let Some(nested) = assist_val.as_object() {
                apply_object(&mut policy, nested);
            } else if let Some(enabled) = parse_boolish(assist_val) {
                policy.enabled = enabled;
            }
        }
        if let Some(max_p) = map.get("subagent_max_parallel").and_then(parse_u8_clamped) {
            policy.max_parallel_subagents = max_p;
        }
        if let Some(allow_w) = map.get("subagent_allow_write").and_then(parse_boolish) {
            policy.allow_write_delegation = allow_w;
        }
        if let Some(model_val) = map.get("subagent_model") {
            match model_val {
                Value::String(s) => {
                    let trimmed = s.trim();
                    policy.preferred_model = (!trimmed.is_empty()).then(|| trimmed.to_string());
                }
                Value::Null => policy.preferred_model = None,
                _ => {}
            }
        }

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

fn default_human_author() -> String { "human_director".to_string() }

/// A task node represented simultaneously on the Kanban board and DAG canvas.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct TaskNode {
    pub id: String,
    pub workspace_id: String,
    pub title: String,
    pub description: String,
    pub status: TaskStatus,
    pub priority: i32,
    pub isolation_mode: IsolationMode,
    pub approval_policy: ApprovalPolicy,
    pub discovery_policy: DiscoveryPolicy,
    #[serde(default)] pub write_scope: Vec<String>,
    #[serde(default)] pub read_scope: Vec<String>,
    #[serde(default)] pub context_doc_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub assigned_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub preferred_provider: Option<AgentProvider>,
    #[serde(default)] pub created_by_type: TaskAuthorType,
    #[serde(default = "default_human_author")] pub created_by_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub parent_task_id: Option<String>,
    pub kanban_column: String,
    pub position_x: f64,
    pub position_y: f64,
    pub version: i64,
    #[serde(default)] pub metadata: Value,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// A directed edge between two task nodes in a workspace DAG.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct TaskEdge {
    pub id: String,
    pub workspace_id: String,
    pub from_task_id: String,
    pub to_task_id: String,
    pub kind: EdgeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub condition: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// Input options for compiling an arbitrary entry-node subgraph into a unified Bottom-Up execution plan.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct CompileOptions {
    pub entry_task_ids: Vec<String>,
    #[serde(default = "default_true")] pub include_pinned_context: bool,
}

const fn default_true() -> bool { true }

/// Severity level for DAG compiler diagnostics.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")] pub enum DiagnosticSeverity { Info, Warning, Error }

/// A structured diagnostic emitted during DAG compilation.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct CompilerDiagnostic {
    pub code: String,
    pub severity: DiagnosticSeverity,
    pub message: String,
    #[serde(default)] pub task_ids: Vec<String>,
}

/// A single compiled task entry in a Bottom-Up DAG execution plan.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct PlannedTask {
    pub task_id: String,
    pub isolation_mode: IsolationMode,
    #[serde(default)] pub write_scope: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub assigned_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub worktree_branch: Option<String>,
    #[serde(default)] pub is_leaf: bool,
    #[serde(default)] pub requires_human_confirmation: bool,
    #[serde(default)] pub created_by_type: TaskAuthorType,
    #[serde(default)] pub depends_on_task_ids: Vec<String>,
}

/// A discussion channel automatically provisioned for a compiled workflow run.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct CompiledChannelSpec {
    pub name: String,
    pub topic: String,
    #[serde(default)] pub participant_task_ids: Vec<String>,
    pub message_budget: u32,
}

/// Compiled peer visibility entry enforcing bounded discovery for a task.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct VisibilityEntry {
    pub task_id: String,
    #[serde(default)] pub visible_peer_task_ids: Vec<String>,
    #[serde(default)] pub visible_channels: Vec<String>,
    pub discovery_mode: DiscoveryMode,
}

/// Compiled Master Context and upstream handoff slice plan for a task.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ContextPlanEntry {
    pub task_id: String,
    #[serde(default)] pub doc_ids: Vec<String>,
    #[serde(default)] pub pinned_doc_ids: Vec<String>,
    #[serde(default)] pub upstream_handoff_task_ids: Vec<String>,
}

/// Deterministic output of the Lokiro DAG Workflow Compiler.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct CompiledPlan {
    pub plan_hash: String,
    pub workspace_id: String,
    pub entry_task_ids: Vec<String>,
    pub included_task_ids: Vec<String>,
    #[serde(default)] pub execution_order: ExecutionOrder,
    #[serde(default)] pub leaf_task_ids: Vec<String>,
    #[serde(default)] pub human_confirm_task_ids: Vec<String>,
    #[serde(default)] pub tasks: Vec<PlannedTask>,
    #[serde(default)] pub channels: Vec<CompiledChannelSpec>,
    #[serde(default)] pub visibility_matrix: Vec<VisibilityEntry>,
    #[serde(default)] pub context_plan: Vec<ContextPlanEntry>,
    #[serde(default)] pub diagnostics: Vec<CompilerDiagnostic>,
    pub has_errors: bool,
    pub compiled_at: DateTime<Utc>,
}

/// Overall execution status of a workflow run.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")] pub enum RunStatus { Pending, Running, Paused, WaitingApproval, Completed, Failed, Cancelled }

/// A compiled and executing workflow run rooted at selected entry tasks.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct WorkflowRun {
    pub id: String,
    pub workspace_id: String,
    pub plan_hash: String,
    pub compiled_plan: CompiledPlan,
    pub status: RunStatus,
    #[serde(default)] pub run_mode: RunMode,
    pub triggered_by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub started_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub finished_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

/// Per-task execution step within a workflow run.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct RunStep {
    pub id: String,
    pub run_id: String,
    pub task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub agent_id: Option<String>,
    pub status: TaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub worktree_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub diff_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub handoff_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub error_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub started_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub finished_at: Option<DateTime<Utc>>,
}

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

/// Reusable MCP connector profile binding provider, transport, model, and reasoning effort.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct ConnectorProfile {
    pub id: String,
    pub workspace_id: String,
    pub name: String,
    pub provider: AgentProvider,
    pub transport: AgentTransport,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub effort: Option<ReasoningEffort>,
    #[serde(default)] pub roles: Vec<String>,
    pub mcp_server_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub custom_mcp_url: Option<String>,
    #[serde(default)] pub extra_config: Value,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Metadata and heartbeat state for an agent connected to a workspace.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct AgentInfo {
    pub id: String,
    pub workspace_id: String,
    pub name: String,
    pub provider: AgentProvider,
    pub transport: AgentTransport,
    pub status: AgentStatus,
    #[serde(default)] pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub current_task_id: Option<String>,
    pub last_heartbeat_at: DateTime<Utc>,
    #[serde(default)] pub metadata: Value,
    pub registered_at: DateTime<Utc>,
}

/// A TTL-backed glob file lease preventing concurrent conflicting edits.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct FileLease {
    pub id: String,
    pub workspace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub run_id: Option<String>,
    pub task_id: String,
    pub agent_id: String,
    pub glob_pattern: String,
    pub exclusive: bool,
    pub acquired_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

/// Origin classification for a discussion message.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")] pub enum SenderType { Agent, HumanDirector, System }

/// A scoped discussion channel for bounded multi-agent coordination.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct DiscussionChannel {
    pub id: String,
    pub workspace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub run_id: Option<String>,
    pub name: String,
    pub topic: String,
    #[serde(default)] pub participant_task_ids: Vec<String>,
    pub message_budget: u32,
    pub created_at: DateTime<Utc>,
}

/// A message posted in a bounded discussion channel.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct DiscussionMessage {
    pub id: String,
    pub channel_id: String,
    pub workspace_id: String,
    pub sender_id: String,
    pub sender_name: String,
    pub sender_type: SenderType,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub task_id: Option<String>,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub reply_to_id: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// Category of a Human-in-the-Loop approval gate.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")] pub enum ApprovalKind {
    ContextPatch, TaskExecution, TaskCompletion, CommandExecution, FileConflictOverride, Custom,
}

/// Decision state for an approval request.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")] pub enum ApprovalStatus { Pending, Approved, Rejected, Expired }

/// A Human-in-the-Loop approval request surfaced in the Lokiro console.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct ApprovalRequest {
    pub id: String,
    pub workspace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub agent_id: Option<String>,
    pub kind: ApprovalKind,
    pub title: String,
    pub description: String,
    #[serde(default)] pub payload: Value,
    pub status: ApprovalStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub decided_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub decision_note: Option<String>,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub decided_at: Option<DateTime<Utc>>,
}

/// An immutable append-only audit event used for timeline replay and WebSocket streaming.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct AuditEvent {
    pub seq: i64,
    pub id: String,
    pub workspace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub agent_id: Option<String>,
    pub event_type: String,
    pub actor: String,
    #[serde(default)] pub payload: Value,
    pub created_at: DateTime<Utc>,
}

/// Unified domain error type across Lokiro crates.
#[derive(Debug, Error)]
pub enum LokiroError {
    #[error("resource not found: {0}")]
    NotFound(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("validation error: {0}")]
    Validation(String),

    #[error("cycle detected in task graph: {}", .0.join(" -> "))]
    CycleDetected(Vec<String>),

    #[error("file lease denied: {0}")]
    LeaseDenied(String),

    #[error("policy violation: {0}")]
    PolicyViolation(String),

    #[error("human approval required: {0}")]
    ApprovalRequired(String),

    #[error("storage error: {0}")]
    Storage(String),

    #[error("runtime adapter error: {0}")]
    Runtime(String),

    #[error("internal error: {0}")]
    Internal(String),
}

/// Convenience result alias using [`LokiroError`].
pub type LokiroResult<T> = Result<T, LokiroError>;

macro_rules! impl_snake_enum_conv {
    ($ty:ty, $( $variant:ident => $str:literal ),+ $(,)?) => {
        impl $ty {
            /// Returns the canonical `snake_case` string representation of this enum variant.
            pub const fn as_str(&self) -> &'static str { match self { $( Self::$variant => $str, )+ } }
        }

        impl std::fmt::Display for $ty { fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(self.as_str()) } }

        impl std::str::FromStr for $ty {
            type Err = LokiroError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s { $( $str => Ok(Self::$variant), )+ _ => Err(LokiroError::Validation(format!("invalid {} value: '{s}'", stringify!($ty)))) }
            }
        }
    };
}

impl_snake_enum_conv!(PatchStatus, Pending => "pending", Approved => "approved", Rejected => "rejected", Applied => "applied", Superseded => "superseded");

impl_snake_enum_conv!(TaskStatus, Backlog => "backlog", Ready => "ready", Claimed => "claimed", Running => "running", Blocked => "blocked", InReview => "in_review", Done => "done", Failed => "failed", Cancelled => "cancelled");

impl_snake_enum_conv!(EdgeKind, HardDependency => "hard_dependency", SoftContext => "soft_context", ArtifactHandoff => "artifact_handoff");

impl_snake_enum_conv!(IsolationMode, SharedLock => "shared_lock", GitWorktree => "git_worktree", ReadOnly => "read_only");

impl_snake_enum_conv!(ApprovalPolicy, None => "none", BeforeExecute => "before_execute", OnContextWrite => "on_context_write", OnComplete => "on_complete", Always => "always");

impl_snake_enum_conv!(DiscoveryMode, Isolated => "isolated", UpDownOnly => "up_down_only", ChannelScoped => "channel_scoped", WorkspaceWide => "workspace_wide");

impl_snake_enum_conv!(DiagnosticSeverity, Info => "info", Warning => "warning", Error => "error");

impl_snake_enum_conv!(RunStatus, Pending => "pending", Running => "running", Paused => "paused", WaitingApproval => "waiting_approval", Completed => "completed", Failed => "failed", Cancelled => "cancelled");

impl_snake_enum_conv!(AgentProvider, Antigravity => "antigravity", Codex => "codex", Gemini => "gemini", Claude => "claude", Custom => "custom", Mock => "mock");

impl_snake_enum_conv!(
    AgentTransport, McpStreamableHttp => "mcp_streamable_http", McpStdio => "mcp_stdio", CodexAppServer => "codex_app_server", CodexExec => "codex_exec",
    CodexApi => "codex_api", GeminiApi => "gemini_api", AntigravityCli => "antigravity_cli", AntigravityConversation => "antigravity_conversation", InProcess => "in_process",
);

impl_snake_enum_conv!(AgentStatus, Idle => "idle", Busy => "busy", Offline => "offline", Error => "error");

impl_snake_enum_conv!(ReasoningEffort, Minimal => "minimal", Low => "low", Medium => "medium", High => "high", XHigh => "xhigh", Max => "max");

impl_snake_enum_conv!(SenderType, Agent => "agent", HumanDirector => "human_director", System => "system");

impl_snake_enum_conv!(ApprovalKind, ContextPatch => "context_patch", TaskExecution => "task_execution", TaskCompletion => "task_completion", CommandExecution => "command_execution", FileConflictOverride => "file_conflict_override", Custom => "custom");

impl_snake_enum_conv!(ApprovalStatus, Pending => "pending", Approved => "approved", Rejected => "rejected", Expired => "expired");

impl_snake_enum_conv!(TaskAuthorType, Human => "human", Agent => "agent");

impl_snake_enum_conv!(ExecutionOrder, TopDown => "top_down", BottomUp => "bottom_up");

impl_snake_enum_conv!(RunMode, Default => "default", Turbo => "turbo");

impl_snake_enum_conv!(TodoStatus, Pending => "pending", Queued => "queued", Running => "running", Succeeded => "succeeded", Failed => "failed", Cancelled => "cancelled");

impl_snake_enum_conv!(TodoPriority, P0 => "p0", P1 => "p1", P2 => "p2", P3 => "p3");

impl_snake_enum_conv!(TodoScheduleKind, Once => "once", Interval => "interval", Cron => "cron");
