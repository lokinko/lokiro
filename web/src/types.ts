export type IsolationMode = "shared_lock" | "git_worktree" | "read_only";

export type ApprovalPolicy = "none" | "before_execute" | "on_context_write" | "on_complete" | "always";

export type DiscoveryMode = "isolated" | "up_down_only" | "channel_scoped" | "workspace_wide";

export type TaskStatus = "backlog" | "ready" | "claimed" | "running" | "blocked" | "in_review" | "done" | "failed" | "cancelled";

export type EdgeKind = "hard_dependency" | "soft_context" | "artifact_handoff";

export type PatchStatus = "pending" | "approved" | "rejected" | "applied" | "superseded";

export type DiagnosticSeverity = "info" | "warning" | "error";

export type TaskAuthorType = "human" | "agent";

export type ExecutionOrder = "top_down" | "bottom_up";

export const MAX_CHILDREN_PER_PARENT = 3;

export type RunStatus = "pending" | "running" | "paused" | "waiting_approval" | "completed" | "failed" | "cancelled";

export type RunMode = "default" | "turbo";

export type ExecutionMode = "sequential_single_window" | "parallel";

export type DialogueTriageAction =
  | "proceed_as_is"
  | "answer_in_same_window"
  | "append_incremental_context"
  | "adjust_next_task_content"
  | "escalate_to_human"
  | "continue"
  | "reply_in_window"
  | "append_context"
  | "adjust_next_task"
  | "escalate_human"
  | (string & {});

export interface IncrementalDialogueNote {
  id?: string;
  source_task_id?: string | null;
  source_task_title?: string | null;
  target_task_id?: string | null;
  conversation_id?: string | null;
  content: string;
  reason?: string | null;
  summary?: string | null;
  questions?: string[];
  created_at?: string;
  actor?: string | null;
}

export interface DialogueAdjustmentRecord {
  id?: string;
  source_task_id?: string | null;
  source_task_title?: string | null;
  target_task_id?: string | null;
  conversation_id?: string | null;
  previous_title?: string | null;
  adjusted_title?: string | null;
  previous_description?: string | null;
  adjusted_description?: string | null;
  original_description?: string | null;
  new_description?: string | null;
  reason?: string | null;
  rationale?: string | null;
  summary?: string | null;
  adjusted_fields?: string[];
  created_at?: string;
  actor?: string | null;
}

export type DialogueAuditEventType =
  | "dialogue.triage_evaluated"
  | "dialogue.clarification_replied"
  | "dialogue.context_appended"
  | "dialogue.task_adjusted"
  | "dialogue.escalated";

export interface DialogueTriageEventSummary {
  event_type: DialogueAuditEventType;
  seq?: number;
  run_id?: string | null;
  task_id?: string | null;
  source_task_id?: string | null;
  target_task_id?: string | null;
  conversation_id?: string | null;
  action?: DialogueTriageAction | null;
  summary?: string | null;
  reason?: string | null;
  reply?: string | null;
  note?: string | null;
  questions?: string[];
  previous_description?: string | null;
  adjusted_description?: string | null;
  approval_id?: string | null;
  clarification_round?: number | null;
  actor?: string | null;
  created_at: string;
}

export type PriorityLevel = "P0" | "P1" | "P2" | "P3";

export type ScheduleKind = "once" | "interval" | "cron";

export type ScheduleRunStatus = "idle" | "triggered" | "skipped_busy" | "completed" | "failed";

export type ScheduleDispatchMode = "live" | "mock";

export interface TaskScheduleConfig {
  enabled: boolean;
  kind: ScheduleKind;
  cron_expr?: string | null;
  interval_seconds?: number | null;
  run_at?: string | null;
  timezone?: string;
  run_mode?: RunMode;
  dispatch_mode?: ScheduleDispatchMode;
  next_run_at?: string | null;
  last_run_at?: string | null;
  last_run_id?: string | null;
  last_status?: ScheduleRunStatus;
  last_error?: string | null;
  run_count?: number;
  max_runs?: number | null;
}

export interface TaskScheduleView {
  task_id: string;
  workspace_id: string;
  task_title?: string;
  task_status?: TaskStatus;
  priority?: number;
  priority_level?: PriorityLevel;
  schedule: TaskScheduleConfig;
  updated_at?: string;
}

export interface ValidateScheduleRequest {
  kind: ScheduleKind;
  cron_expr?: string | null;
  interval_seconds?: number | null;
  run_at?: string | null;
  timezone?: string;
  preview_count?: number;
}

export interface ValidateScheduleResponse {
  valid: boolean;
  error?: string | null;
  next_runs: string[];
  next_run_at?: string | null;
  summary?: string | null;
}

export interface TriggerScheduleResponse {
  task_id: string;
  triggered: boolean;
  skipped?: boolean;
  reason?: string | null;
  run_id?: string | null;
  run?: WorkflowRun | null;
  schedule?: TaskScheduleConfig | null;
  status?: ScheduleRunStatus;
}

export type AgentProvider = "antigravity" | "codex" | "gemini" | "claude" | "custom" | "mock";

export type AgentTransport = | "mcp_streamable_http"
  | "mcp_stdio"
  | "codex_app_server"
  | "codex_exec"
  | "codex_api"
  | "gemini_api"
  | "antigravity_cli"
  | "antigravity_conversation"
  | "in_process";

export type AgentStatus = "idle" | "busy" | "offline" | "error";

export type ReasoningEffort = "minimal" | "low" | "medium" | "high" | "xhigh" | "max";

export type SenderType = "agent" | "human_director" | "system";

export type ApprovalKind = "context_patch" | "task_execution" | "task_completion" | "command_execution" | "file_conflict_override" | "custom";

export type ApprovalStatus = "pending" | "approved" | "rejected" | "expired";

export type WorkspaceProjectBindingStatus = "bound" | "host_matched" | "mismatch" | "unbound";

export interface AntigravityProjectInfo {
  id: string;
  name: string;
  workspace_paths: string[];
  provider?: "antigravity" | "codex" | string | null;
  source?: string | null;
  remote_host?: string | null;
}

export interface WorkspaceAntigravityBinding { workspace_id: string; workspace_name: string; normalized_root_path: string; antigravity_project_id?: string | null;
  host_antigravity_project_id?: string | null; host_workspace_root?: string | null; matched_project_id?: string | null; matched_project_name?: string | null;
  status: WorkspaceProjectBindingStatus; warning?: string | null; }

export interface AntigravityProjectsResponse { available: boolean; host_project_id?: string | null; host_workspace_root?: string | null;
  projects: AntigravityProjectInfo[]; workspace_bindings: WorkspaceAntigravityBinding[]; }

export interface Workspace { id: string; name: string; root_path: string; description?: string | null; default_isolation: IsolationMode;
  default_run_mode?: RunMode; default_execution_mode?: ExecutionMode; antigravity_project_id?: string | null; created_at: string; updated_at: string; }

export interface MasterContextDoc { id: string; workspace_id: string; slug: string; title: string; content: string; version: number; pinned: boolean; tags: string[];
  updated_by: string; created_at: string; updated_at: string; }

export interface MasterContextRevision { id: string; doc_id: string; workspace_id: string; version: number; content: string; summary: string; author: string;
  created_at: string; }

export interface ContextPatchProposal { id: string; workspace_id: string; doc_id: string; base_version: number; proposed_content: string; diff_summary: string;
  rationale: string; proposer_agent_id?: string | null; task_id?: string | null; status: PatchStatus; reviewed_by?: string | null; review_comment?: string | null;
  created_at: string; reviewed_at?: string | null; }

export interface DiscoveryPolicy { mode: DiscoveryMode; allowed_peer_ids: string[]; allowed_channels: string[]; max_messages_per_run: number;
  allow_direct_peer_messaging: boolean; }

export interface TaskMetadata { acceptance_criteria?: string; role_tag?: string; runtime_hint?: string; model?: string; effort?: ReasoningEffort;
  connector_profile_id?: string; group_id?: string; allowed_roles?: string[]; original_title?: string; conversation_generated_title?: string;
  conversation_generated_title_source?: string; title_manually_edited?: boolean; title_auto_compacted?: boolean;
  priority_level?: PriorityLevel; schedule?: TaskScheduleConfig | null;
  subagent_assist?: boolean; subagent_max_parallel?: number; subagent_allow_write?: boolean; subagent_model?: string;
  subagent_policy?: { enabled?: boolean; max_parallel_subagents?: number; allow_write_delegation?: boolean; preferred_model?: string | null };
  single_window_conversation_id?: string | null;
  original_description?: string | null;
  incremental_dialogue_notes?: IncrementalDialogueNote[];
  dialogue_adjustments?: DialogueAdjustmentRecord[];
  dialogue_clarification_rounds?: number;
  [key: string]: unknown; }

export interface TaskNode { id: string; workspace_id: string; title: string; description: string; status: TaskStatus; priority: number; isolation_mode: IsolationMode;
  approval_policy: ApprovalPolicy; discovery_policy: DiscoveryPolicy; write_scope: string[]; read_scope: string[]; context_doc_ids: string[];
  assigned_agent_id?: string | null; preferred_provider?: AgentProvider | null; created_by_type?: TaskAuthorType; created_by_id?: string; parent_task_id?: string | null;
  kanban_column: string; position_x: number; position_y: number; version: number; metadata: TaskMetadata; created_at: string; updated_at: string; }

export interface TaskEdge { id: string; workspace_id: string; from_task_id: string; to_task_id: string; kind: EdgeKind; condition?: string | null; created_at: string; }

export interface CompileOptions { entry_task_ids: string[]; include_pinned_context: boolean; }

export interface CompilerDiagnostic { code: string; severity: DiagnosticSeverity; message: string; task_ids: string[]; }

export interface PlannedTask {
  task_id: string;
  isolation_mode: IsolationMode;
  write_scope: string[];
  assigned_agent_id?: string | null;
  worktree_branch?: string | null;
  is_leaf?: boolean;
  requires_human_confirmation?: boolean;
  created_by_type?: TaskAuthorType;
  depends_on_task_ids?: string[];
}

export interface CompiledChannelSpec { name: string; topic: string; participant_task_ids: string[]; message_budget: number; }

export interface VisibilityEntry { task_id: string; visible_peer_task_ids: string[]; visible_channels: string[]; discovery_mode: DiscoveryMode; }

export interface ContextPlanEntry { task_id: string; doc_ids: string[]; pinned_doc_ids: string[]; upstream_handoff_task_ids: string[]; }

export interface CompiledPlan { plan_hash: string; workspace_id: string; entry_task_ids: string[]; included_task_ids: string[]; execution_order?: ExecutionOrder;
  leaf_task_ids?: string[]; human_confirm_task_ids?: string[]; tasks: PlannedTask[]; channels: CompiledChannelSpec[]; visibility_matrix: VisibilityEntry[];
  context_plan: ContextPlanEntry[]; diagnostics: CompilerDiagnostic[]; has_errors: boolean; compiled_at: string; }

export interface WorkflowRun { id: string; workspace_id: string; plan_hash: string; compiled_plan: CompiledPlan; status: RunStatus;
  run_mode?: RunMode; execution_mode?: ExecutionMode; single_window_conversation_id?: string | null; triggered_by: string; started_at?: string | null; finished_at?: string | null; created_at: string; }

export interface RunStep { id: string; run_id: string; task_id: string; agent_id?: string | null; status: TaskStatus;
  worktree_path?: string | null; diff_summary?: string | null; handoff_summary?: string | null; error_message?: string | null; started_at?: string | null;
  finished_at?: string | null; provider?: AgentProvider | null; transport?: AgentTransport | null; model?: string | null; requested_model?: string | null;
  effective_model?: string | null; actual_model?: string | null; fallback_from?: string | null; fallback_used?: boolean; fallback_reason?: string | null; }

export interface AgentInfo { id: string; workspace_id: string; name: string; provider: AgentProvider; transport: AgentTransport; status: AgentStatus;
  capabilities: string[]; current_task_id?: string | null; last_heartbeat_at: string; metadata: Record<string, unknown>; registered_at: string; }

export interface FileLease { id: string; workspace_id: string; run_id?: string | null; task_id: string; agent_id: string; glob_pattern: string; exclusive: boolean;
  acquired_at: string; expires_at: string; }

export interface DiscussionChannel { id: string; workspace_id: string; run_id?: string | null; name: string; topic: string; participant_task_ids: string[];
  message_budget: number; created_at: string; }

export interface DiscussionMessage { id: string; channel_id: string; workspace_id: string; sender_id: string; sender_name: string; sender_type: SenderType;
  task_id?: string | null; content: string; reply_to_id?: string | null; created_at: string; }

export interface ApprovalRequest { id: string; workspace_id: string; run_id?: string | null; task_id?: string | null; agent_id?: string | null; kind: ApprovalKind;
  title: string; description: string; payload: Record<string, unknown>; status: ApprovalStatus; decided_by?: string | null; decision_note?: string | null;
  created_at: string; decided_at?: string | null; }

export type WorktreeConflictStatus = "resolving" | "resolved" | "escalated" | "failed";

export interface WorktreeMergeConflict { id: string; workspace_id: string; run_id: string; incoming_task_id: string; incoming_agent_id?: string | null;
  counterparty_task_id?: string | null; counterparty_agent_id?: string | null; branch: string; target_branch: string; worktree_path: string; conflicted_files: string[];
  conflict_channel_id?: string | null; status: WorktreeConflictStatus; rounds_attempted: number; resolved_merge_sha?: string | null; resolution_summary?: string | null;
  last_error?: string | null; created_at: string; updated_at: string; resolved_at?: string | null; }

export interface AuditEvent { seq: number; id: string; workspace_id: string; run_id?: string | null; task_id?: string | null; agent_id?: string | null;
  event_type: string; actor: string; payload: Record<string, unknown>; created_at: string; }

// REST API Payloads & Responses

export interface HealthResponse { status: string; sqlite_wal?: boolean; version?: string; }

export interface CreateWorkspaceRequest { name: string; root_path: string; description?: string; default_isolation?: IsolationMode;
  default_run_mode?: RunMode; default_execution_mode?: ExecutionMode; antigravity_project_id?: string | null; resolve_existing?: boolean; }

export interface UpdateWorkspaceRequest { name?: string; root_path?: string; description?: string | null; default_isolation?: IsolationMode;
  default_run_mode?: RunMode; default_execution_mode?: ExecutionMode; antigravity_project_id?: string | null; }

export interface ResolveWorkspaceRequest { root_path: string; name?: string; description?: string; default_isolation?: IsolationMode;
  default_run_mode?: RunMode; default_execution_mode?: ExecutionMode; antigravity_project_id?: string | null; }

export interface ResolveWorkspaceProjectRequest { antigravity_project_id?: string | null; create_if_missing?: boolean; }

export interface ResolveWorkspaceProjectResponse { workspace: Workspace; binding: WorkspaceAntigravityBinding; resolved: boolean; created_project: boolean;
  source: string; message?: string | null; }

export interface ResolveWorkspaceResult { workspace: Workspace; created: boolean; normalized_root_path: string; }

export type FsRootKind = "host" | "home" | "drive" | "root";

export interface FsRootEntry { label: string; path: string; kind: FsRootKind; }

export interface FsDirectoryEntry { name: string; path: string; is_git_repo: boolean; is_hidden: boolean; }

export interface ListDirectoriesResponse { current_path: string; parent_path?: string | null; is_git_repo: boolean; roots: FsRootEntry[]; entries: FsDirectoryEntry[]; }

export interface PickDirectoryRequest { initial_path?: string; title?: string; }

export interface PickDirectoryResponse { supported: boolean; cancelled: boolean; path?: string | null; message?: string | null; }

export interface CreateTaskByPathRequest extends CreateTaskRequest { working_path: string; workspace_name?: string; workspace_description?: string;
  default_isolation?: IsolationMode; default_run_mode?: RunMode; default_execution_mode?: ExecutionMode; antigravity_project_id?: string | null; }

export interface CreateTaskByPathResponse { workspace: Workspace; workspace_created: boolean; normalized_root_path?: string; task: TaskNode; }

export interface WorkspaceContextResponse { docs: MasterContextDoc[]; proposals: ContextPatchProposal[]; }

export interface ContextSectionTokens {
  task_core: number;
  pinned_docs: number;
  ancestor_chain: number;
  upstream_handoffs: number;
  scoped_docs: number;
  sibling_tasks: number;
  leases_and_channels: number;
}

export interface AncestorContextSlice {
  task_id: string;
  title: string;
  description: string;
  decomposition_summary?: string | null;
  shared_conversation_id?: string | null;
}

export interface SiblingTaskSlice {
  task_id: string;
  title: string;
  status: TaskStatus;
  write_scope: string[];
  handoff_summary?: string | null;
}

export interface UpstreamHandoffSlice {
  task_id: string;
  task_title: string;
  edge_kind: EdgeKind;
  diff_summary?: string | null;
  handoff_summary?: string | null;
}

export interface ContextPacket {
  workspace_id: string;
  run_id?: string | null;
  task_id: string;
  task_title: string;
  task_description: string;
  isolation_mode: IsolationMode;
  write_scope: string[];
  read_scope: string[];
  pinned_docs: MasterContextDoc[];
  scoped_docs: MasterContextDoc[];
  upstream_handoffs: UpstreamHandoffSlice[];
  active_leases: FileLease[];
  visible_channels: CompiledChannelSpec[];
  ancestor_chain?: AncestorContextSlice[];
  sibling_tasks?: SiblingTaskSlice[];
  shared_conversation_id?: string | null;
  shared_context_group?: string | null;
  token_budget?: number | null;
  stable_prefix_sha256?: string | null;
  prompt_cache_key?: string | null;
  section_tokens?: ContextSectionTokens;
  truncated_sections?: string[];
  omitted_doc_ids?: string[];
  total_estimated_tokens: number;
  packet_sha256: string;
}

export interface TaskContextPacketPreview {
  packet: ContextPacket;
  stable_prefix: string;
  volatile_delta: string;
  stable_prefix_tokens: number;
  volatile_delta_tokens: number;
  default_token_budget: number;
}

export interface WorkspaceArchMapPreview {
  workspace_id: string;
  arch_map: string;
  arch_map_tokens: number;
  has_pinned_architecture_doc: boolean;
  pinned_docs_tokens: number;
  total_docs_tokens: number;
  default_token_budget: number;
}

export interface CreateContextDocRequest { slug: string; title: string; content: string; pinned?: boolean; tags?: string[]; updated_by?: string; }

export interface UpdateContextDocRequest { title?: string; content?: string; pinned?: boolean; tags?: string[]; expected_version: number; base_version?: number;
  summary?: string; updated_by?: string; }

export interface ResolvePatchProposalRequest { decision: "approved" | "rejected"; reviewed_by?: string; review_comment?: string; }

export interface CreateTaskRequest { title: string; description?: string; status?: TaskStatus; priority?: number; priority_level?: PriorityLevel; schedule?: TaskScheduleConfig | null; isolation_mode?: IsolationMode;
  approval_policy?: ApprovalPolicy; discovery_policy?: DiscoveryPolicy; write_scope?: string[]; read_scope?: string[]; context_doc_ids?: string[];
  preferred_provider?: AgentProvider | null; kanban_column?: string; position_x?: number; position_y?: number; metadata?: TaskMetadata; created_by_type?: TaskAuthorType;
  created_by_id?: string; parent_task_id?: string | null; }

export interface CreateSubtaskRequest { title: string; description?: string; created_by_type?: TaskAuthorType; created_by_id?: string; priority?: number; priority_level?: PriorityLevel; schedule?: TaskScheduleConfig | null;
  isolation_mode?: IsolationMode; approval_policy?: ApprovalPolicy; write_scope?: string[]; read_scope?: string[]; preferred_provider?: AgentProvider | null;
  edge_kind?: EdgeKind; metadata?: TaskMetadata; }

export interface CreateSubtaskResponse { task: TaskNode; edge: TaskEdge; remaining_child_slots: number; max_children_per_parent: number; }

export interface DecomposeTaskRequest { max_subtasks?: number; hint?: string; use_mock?: boolean; provider?: AgentProvider | null; model?: string | null;
  effort?: ReasoningEffort | null; }

export interface DecomposeTaskResponse { parent_task_id: string; created_tasks: TaskNode[]; created_edges: TaskEdge[]; remaining_child_slots: number; summary: string; }

export interface DecomposeBatchRequest { task_ids: string[]; max_subtasks?: number; hint?: string; use_mock?: boolean; provider?: AgentProvider | null;
  model?: string | null; effort?: ReasoningEffort | null; max_parallel?: number; }

export interface DecomposeBatchItemOutcome { task_id: string; ok: boolean; outcome?: DecomposeTaskResponse | null; error?: string | null; }

export interface DecomposeBatchResponse { workspace_id: string; total_requested: number; succeeded: number; failed: number; results: DecomposeBatchItemOutcome[]; }

export interface UpdateTaskRequest { title?: string; description?: string; status?: TaskStatus; priority?: number; priority_level?: PriorityLevel; schedule?: TaskScheduleConfig | null; isolation_mode?: IsolationMode;
  approval_policy?: ApprovalPolicy; discovery_policy?: DiscoveryPolicy; write_scope?: string[]; read_scope?: string[]; context_doc_ids?: string[];
  assigned_agent_id?: string | null; preferred_provider?: AgentProvider | null; kanban_column?: string; position_x?: number; position_y?: number; metadata?: TaskMetadata;
  expected_version: number; }

export interface GenerateTaskTitleRequest { text: string; description?: string; language?: "zh" | "en"; use_mock?: boolean; provider?: AgentProvider | null;
  model?: string | null; effort?: ReasoningEffort | null; }

export interface GenerateTaskTitleResponse { title: string; description: string; generated_by: string; compacted: boolean; }

export interface CreateEdgeRequest { from_task_id: string; to_task_id: string; kind: EdgeKind; condition?: string | null; }

export interface StartRunRequest { entry_task_ids: string[]; include_pinned_context?: boolean; triggered_by?: string;
  dispatch_mock_agents?: boolean; dispatch_live_agents?: boolean; reset_done_tasks?: boolean; resume_from_checkpoint?: boolean; supersede_active_runs?: boolean;
  default_provider?: AgentProvider | null; default_model?: string | null; default_effort?: ReasoningEffort | null; run_mode?: RunMode; execution_mode?: ExecutionMode; }

export interface UpdateRunModeRequest { run_mode: RunMode; actor?: string; }

export interface UpdateRunExecutionModeRequest { execution_mode: ExecutionMode; actor?: string; }

export interface RecoverRunOptions { force?: boolean; }

export interface WorkflowRunDetail { run: WorkflowRun; steps: RunStep[]; }

export interface PostChannelMessageRequest { content: string; sender_id?: string; sender_name?: string; sender_type?: SenderType; task_id?: string | null;
  reply_to_id?: string | null; }

export interface ApprovalAiSummary { conclusion: string; highlights: string[]; verification: string; risks: string[];
  recommendation: "approve" | "continue" | "reject" | string; recommendation_reason: string; provider: string; model: string; generated_at: string; }

export interface SummarizeApprovalRequest { provider?: AgentProvider | null; model?: string | null; effort?: ReasoningEffort | null; language?: "zh" | "en";
  use_mock?: boolean; }

export interface SummarizeApprovalResponse { approval: ApprovalRequest; summary: ApprovalAiSummary; }

export interface SummarizePendingApprovalsRequest extends SummarizeApprovalRequest { force?: boolean; }

export interface SummarizePendingApprovalsResponse { workspace_id: string; summarized: ApprovalRequest[]; skipped_count: number; failed_count: number; }

export interface ResolveApprovalRequest { decision: "approved" | "rejected" | "continue"; decided_by?: string; decision_note?: string; human_note?: string;
  supplement?: string; auto_redispatch?: boolean; }

export interface RuntimeToolHealth { name: string; available: boolean; version?: string | null; path?: string | null; detail?: string | null; }

export interface ConnectorProfile { id: string; workspace_id: string; name: string; provider: AgentProvider; transport: AgentTransport; model?: string | null;
  effort?: ReasoningEffort | null; roles: string[]; mcp_server_name: string; custom_mcp_url?: string | null; extra_config: Record<string, unknown>; enabled: boolean;
  created_at: string; updated_at: string; }

export interface ProviderModelOption {
  id: string;
  label: string;
  description?: string | null;
  tier?: string | null;
  mapped_tier?: string | null;
  maps_to?: string | null;
  resolved_model?: string | null;
  kind?: "tier" | "model" | string | null;
  default_effort?: ReasoningEffort | null;
  is_default?: boolean | null;
  deprecated?: boolean | null;
  source?: string | null;
  // Optional compatibility fields for backend serialization variants
  value?: string | null;
  model?: string | null;
  name?: string | null;
  mapped_to?: string | null;
  target_model?: string | null;
  detail?: string | null;
  note?: string | null;
}

export interface ProviderModelPreset {
  provider: AgentProvider;
  label: string;
  default_transport: AgentTransport;
  supported_transports: AgentTransport[];
  models: string[];
  model_options?: ProviderModelOption[];
  efforts: ReasoningEffort[];
  effort_tier_map?: Record<string, string> | null;
  default_model: string;
  default_effort?: ReasoningEffort | null;
  models_source?: string | null;
  models_refreshed_at?: string | null;
  models_fingerprint?: string | null;
}

export interface AntigravityModelsResponse {
  available: boolean;
  source: string;
  refreshed_at: string;
  fingerprint?: string | null;
  default_model: string;
  default_effort?: ReasoningEffort | null;
  models: string[];
  model_options: ProviderModelOption[];
  efforts: ReasoningEffort[];
  effort_tier_map?: Record<string, string> | null;
  preset?: ProviderModelPreset | null;
}

export interface CreateConnectorProfileRequest { name: string; provider: AgentProvider; transport: AgentTransport; model?: string | null; effort?: ReasoningEffort | null;
  roles?: string[]; mcp_server_name?: string; custom_mcp_url?: string | null; extra_config?: Record<string, unknown>; enabled?: boolean; }

export interface UpdateConnectorProfileRequest { name?: string; provider?: AgentProvider; transport?: AgentTransport; model?: string | null;
  effort?: ReasoningEffort | null; roles?: string[]; mcp_server_name?: string; custom_mcp_url?: string | null; extra_config?: Record<string, unknown>; enabled?: boolean;
}

export interface ConnectorsStatusResponse { mcp_http_url: string; antigravity_config_path?: string; antigravity_configured: boolean; antigravity_config_json?: string;
  codex_mcp_add_command?: string; runtimes: RuntimeToolHealth[]; env_keys?: Record<string, boolean>; profiles?: ConnectorProfile[];
  provider_presets?: ProviderModelPreset[]; antigravity_project_id?: string | null; host_antigravity_project_id?: string | null; host_workspace_root?: string | null;
  project_binding_status?: WorkspaceProjectBindingStatus; project_binding_warning?: string | null; }

export interface InitConnectorsRequest { mcp_url?: string; mcp_server_name?: string; provider?: AgentProvider; transport?: AgentTransport; model?: string | null;
  effort?: ReasoningEffort | null; roles?: string[]; agent_name?: string; include_stdio?: boolean; write?: boolean; }

export interface InitConnectorsResponse { config_path: string; antigravity_config_json: string; generic_mcp_config_json?: string; codex_mcp_add_command: string;
  codex_launch_command?: string; agent_bootstrap_prompt?: string; written: boolean; }

export type ConsoleTab = "board" | "todos" | "dashboard" | "context" | "discussions" | "approvals" | "connectors" | "replay";

export type DashboardRange = "today" | "7d" | "30d" | "all";

export interface DashboardSettings { currency: "CNY" | "USD"; usdToCny: number; customBudget: number | null; autoRefresh: boolean; }

export interface LlmUsageStats { model?: string | null; input_tokens: number; cache_read_tokens: number; cache_write_tokens: number; output_tokens: number;
  thinking_tokens: number; context_window?: number | null; context_used_tokens?: number | null; ttft_ms?: number | null; streaming_ms?: number | null;
  duration_ms: number; tool_calls_count: number; tool_exec_ms: number; estimated: boolean; }

export interface LlmUsageRecord { id: string; workspace_id: string; run_id?: string | null; task_id?: string | null; step_id?: string | null; agent_id?: string | null;
  provider: AgentProvider; transport: AgentTransport; model: string; phase: string; input_tokens: number; cache_read_tokens: number; cache_write_tokens: number;
  output_tokens: number; thinking_tokens: number; context_window?: number | null; context_used_tokens?: number | null; ttft_ms?: number | null;
  streaming_ms?: number | null; duration_ms: number; tool_calls_count: number; tool_exec_ms: number; cost_usd?: number | null; cache_savings_usd?: number | null;
  estimated: boolean; metadata: Record<string, unknown>; created_at: string; }

export interface DashboardDateRange { range: string; start_date: string; end_date: string; date_filter?: string | null; }

export interface DashboardKpis { total_calls: number; total_runs: number; active_runs: number; total_tasks: number; completed_tasks: number; total_tokens: number;
  total_input_tokens: number; uncached_input_tokens: number; cache_read_tokens: number; cache_write_tokens: number; output_tokens: number; thinking_tokens: number;
  response_tokens: number; cache_hit_pct?: number | null; cache_hit_calls: number; evaluated_cache_calls: number; total_cost_usd?: number | null;
  cache_savings_usd?: number | null; priced_calls: number; total_tool_calls: number; tool_exec_sec: number; active_duration_sec: number; avg_ttft_ms?: number | null;
  avg_output_tps?: number | null; master_context_tokens: number; master_context_docs_count: number; pinned_docs_tokens: number; }

export interface DailyUsagePoint { date: string; total_tokens: number; uncached_input_tokens: number; cache_read_tokens: number; cache_write_tokens: number;
  output_tokens: number; cache_hit_pct?: number | null; cost_usd: number; cache_savings_usd: number; priced_calls: number; call_count: number; }

export interface HeatmapCell { date: string; day_of_week: number; calls: number; total_tokens: number; cache_hit_pct?: number | null; level_calls: number;
  level_tokens: number; }

export interface ModelUsageSummary { model: string; provider: AgentProvider; total_tokens: number; total_input_tokens: number; uncached_input_tokens: number;
  cache_read_tokens: number; cache_write_tokens: number; output_tokens: number; thinking_tokens: number; call_count: number; cache_hit_pct?: number | null;
  share_pct: number; cost_usd?: number | null; cache_savings_usd?: number | null; priced: boolean; avg_ttft_ms?: number | null; avg_tps?: number | null; }

export interface TokenBreakdownItem { key: string; label: string; color: string; tokens: number; pct: number; }

export interface TimingBreakdownItem { key: string; label: string; color: string; sec: number; pct: number; count: number; }

export interface TimingBreakdown { total_sec: number; avg_output_tps?: number | null; avg_ttft_ms?: number | null; items: TimingBreakdownItem[]; }

export interface RankedMetricItem { name: string; count: number; secondary_value?: number | null; detail?: string | null; }

export interface ProviderUsageSummary { provider: AgentProvider; total_tokens: number; cache_read_tokens: number; total_input_tokens: number;
  cache_hit_pct?: number | null; call_count: number; cost_usd?: number | null; priced: boolean; }

export interface TelemetryRecentCall { id: string; model: string; provider: AgentProvider; phase: string; total_input_tokens: number; uncached_input_tokens: number;
  cache_read_tokens: number; cache_write_tokens: number; output_tokens: number; thinking_tokens: number; cache_hit_pct?: number | null; ttft_ms?: number | null;
  duration_ms: number; tps?: number | null; cost_usd?: number | null; estimated: boolean; created_at: string; }

export interface TelemetrySessionSummary { id: string; kind: string; title: string; run_id?: string | null; task_id?: string | null; provider: AgentProvider;
  model: string; status: string; calls: number; steps_count: number; total_tokens: number; total_input_tokens: number; uncached_input_tokens: number;
  cache_read_tokens: number; cache_write_tokens: number; output_tokens: number; thinking_tokens: number; cache_hit_pct?: number | null;
  latest_cache_hit_pct?: number | null; context_window?: number | null; context_used_tokens?: number | null; context_pct?: number | null; cost_usd?: number | null;
  cache_savings_usd?: number | null; priced: boolean; duration_sec: number; avg_ttft_ms?: number | null; avg_tps?: number | null; last_activity_at: string;
  date_key: string; models: ModelUsageSummary[]; recent_calls: TelemetryRecentCall[]; }

export interface DashboardSnapshot { workspace_id: string; generated_at: string; date_range: DashboardDateRange; kpis: DashboardKpis; daily_series: DailyUsagePoint[];
  activity_heatmap: HeatmapCell[]; model_usage: ModelUsageSummary[]; token_breakdown: TokenBreakdownItem[]; timing_breakdown: TimingBreakdown;
  provider_usage: ProviderUsageSummary[]; tool_calls_rank: RankedMetricItem[]; task_usage_rank: RankedMetricItem[]; sessions: TelemetrySessionSummary[]; }

export type ConversationRunState = "starting" | "RUN_STATE_RUNNING" | "RUN_STATE_IDLE" | "RUN_STATE_CANCELLING" | "failed";

export type TaskActivityPhase = "decomposing" | "executing" | "merging" | "optimizing";

export type TaskMergeStage = "merging" | "conflict_resolving" | "escalated" | "merged" | "failed";

export type TaskStepRole = "leaf" | "parent_rollup";

export interface TaskLiveActivity { taskId: string; runId?: string; phase: TaskActivityPhase; active: boolean; stepRole?: TaskStepRole; mergeStatus?: TaskMergeStage;
  mergedChildCount?: number; totalChildCount?: number; activeMergeTaskIds?: string[]; conflictedFiles?: string[]; provider?: string; transport?: string; model?: string;
  requestedModel?: string; effectiveModel?: string; actualModel?: string; fallbackUsed?: boolean; fallbackFrom?: string; fallbackReason?: string; conversationId?: string;
  conversationState?: ConversationRunState; summary?: string; message?: string; createdSubtasks?: number; sharedConversation?: boolean; sharedParentTaskId?: string;
  sharedSiblingCount?: number; inheritedFromParent?: boolean;
  singleWindowMode?: boolean; singleWindowConversationId?: string; dialogueClarificationRounds?: number;
  dialogueIncrementalNotes?: IncrementalDialogueNote[]; dialogueAdjustments?: DialogueAdjustmentRecord[];
  pendingClarificationQuestions?: string[]; pendingClarificationSummary?: string; pendingClarificationApprovalId?: string;
  lastDialogueEvent?: DialogueTriageEventSummary;
  error?: string; updatedAt?: string; }

// To-Do List & Workspace Binding Contracts

export type TodoStatus = "pending" | "queued" | "running" | "completed" | "failed" | "cancelled";

export type TodoPriority = "p0" | "p1" | "p2" | "p3";

export type TodoScheduleKind = "once" | "interval" | "cron";

export type TodoWorkspaceFilterMode = "all" | "active_workspace" | "workspace" | "unbound";

export interface TodoWorkspaceFilter {
  mode: TodoWorkspaceFilterMode;
  workspaceId?: string | null;
}

export interface TodoWorkspaceBinding {
  workspace_id: string;
  workspace_name: string;
  root_path: string;
  normalized_root_path: string;
  default_isolation?: IsolationMode;
  default_run_mode?: RunMode;
  default_execution_mode?: ExecutionMode;
  antigravity_project_id?: string | null;
  host_antigravity_project_id?: string | null;
  host_workspace_root?: string | null;
  matched_project_id?: string | null;
  matched_project_name?: string | null;
  project_binding_status?: WorkspaceProjectBindingStatus;
  project_binding_warning?: string | null;
}

export interface TodoItem {
  id: string;
  workspace_id?: string | null;
  title: string;
  description: string;
  status: TodoStatus;
  priority: TodoPriority;
  source?: string | null;
  tags?: string[];
  event_payload?: Record<string, unknown>;
  auto_run?: boolean;
  preferred_provider?: AgentProvider | null;
  model?: string | null;
  effort?: ReasoningEffort | null;
  isolation_mode?: IsolationMode | null;
  schedule_kind?: TodoScheduleKind | null;
  cron_expr?: string | null;
  scheduled_at?: string | null;
  next_run_at?: string | null;
  last_scheduled_at?: string | null;
  due_at?: string | null;
  linked_task_id?: string | null;
  linked_run_id?: string | null;
  result_summary?: string | null;
  result_payload?: Record<string, unknown>;
  error_message?: string | null;
  last_error?: string | null;
  conversation_id?: string | null;
  metadata?: Record<string, unknown>;
  created_at: string;
  updated_at: string;
  started_at?: string | null;
  executed_at?: string | null;
  completed_at?: string | null;
  finished_at?: string | null;
}

export interface TodoItemWithWorkspace extends TodoItem {
  workspace?: Workspace | null;
  workspace_binding?: TodoWorkspaceBinding | null;
}

export interface ListTodosQuery {
  workspace_id?: string | null;
  unbound_only?: boolean;
  status?: TodoStatus;
  priority?: TodoPriority;
  q?: string;
  limit?: number;
}

export interface CreateTodoRequest {
  title: string;
  description?: string;
  status?: TodoStatus;
  priority?: TodoPriority;
  workspace_id?: string | null;
  working_path?: string;
  workspace_name?: string;
  workspace_description?: string;
  default_isolation?: IsolationMode;
  default_run_mode?: RunMode;
  default_execution_mode?: ExecutionMode;
  antigravity_project_id?: string | null;
  source?: string | null;
  tags?: string[];
  event_payload?: Record<string, unknown>;
  auto_run?: boolean;
  preferred_provider?: AgentProvider | null;
  model?: string | null;
  effort?: ReasoningEffort | null;
  isolation_mode?: IsolationMode | null;
  schedule_kind?: TodoScheduleKind | null;
  cron_expr?: string | null;
  scheduled_at?: string | null;
  next_run_at?: string | null;
  due_at?: string | null;
  metadata?: Record<string, unknown>;
}

export interface UpdateTodoRequest {
  title?: string;
  description?: string;
  status?: TodoStatus;
  priority?: TodoPriority;
  workspace_id?: string | null;
  working_path?: string;
  workspace_name?: string;
  default_isolation?: IsolationMode;
  default_run_mode?: RunMode;
  default_execution_mode?: ExecutionMode;
  antigravity_project_id?: string | null;
  source?: string | null;
  tags?: string[];
  event_payload?: Record<string, unknown>;
  auto_run?: boolean;
  preferred_provider?: AgentProvider | null;
  model?: string | null;
  effort?: ReasoningEffort | null;
  isolation_mode?: IsolationMode | null;
  schedule_kind?: TodoScheduleKind | null;
  cron_expr?: string | null;
  scheduled_at?: string | null;
  next_run_at?: string | null;
  due_at?: string | null;
  result_summary?: string | null;
  result_payload?: Record<string, unknown>;
  error_message?: string | null;
  last_error?: string | null;
  metadata?: Record<string, unknown>;
}

export interface RunTodoRequest {
  preferred_provider?: AgentProvider | null;
  model?: string | null;
  effort?: ReasoningEffort | null;
}

export interface BindTodoWorkspaceRequest {
  workspace_id?: string | null;
  working_path?: string;
  workspace_name?: string;
  default_isolation?: IsolationMode;
  default_run_mode?: RunMode;
  default_execution_mode?: ExecutionMode;
  antigravity_project_id?: string | null;
}

export interface BindTodoWorkspaceResponse {
  todo: TodoItemWithWorkspace;
  workspace?: Workspace | null;
  workspace_binding?: TodoWorkspaceBinding | null;
  workspace_created?: boolean;
  normalized_root_path?: string | null;
}

export interface ExecuteTodoRequest {
  use_mock?: boolean;
  provider?: AgentProvider | null;
  model?: string | null;
  effort?: ReasoningEffort | null;
  workspace_id?: string | null;
  working_path?: string;
  workspace_name?: string;
  default_isolation?: IsolationMode;
  default_run_mode?: RunMode;
  default_execution_mode?: ExecutionMode;
  antigravity_project_id?: string | null;
  refresh?: boolean;
}

export interface TodoExecResult {
  todo_id: string;
  workspace_id?: string | null;
  workspace_created: boolean;
  normalized_root_path?: string | null;
  antigravity_project_id?: string | null;
  conversation_id?: string | null;
  provider: AgentProvider;
  transport: AgentTransport;
  model?: string | null;
  summary: string;
  raw_output?: Record<string, unknown> | null;
  duration_ms: number;
  succeeded: boolean;
  error?: string | null;
}

export interface ExecuteTodoResponse {
  todo: TodoItemWithWorkspace;
  workspace?: Workspace | null;
  workspace_binding?: TodoWorkspaceBinding | null;
  workspace_created: boolean;
  normalized_root_path?: string | null;
  execution: TodoExecResult;
}
