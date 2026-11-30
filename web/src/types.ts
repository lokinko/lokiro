export type IsolationMode = "shared_lock" | "git_worktree" | "read_only";

export type ApprovalPolicy =
  | "none"
  | "before_execute"
  | "on_context_write"
  | "on_complete"
  | "always";

export type DiscoveryMode =
  | "isolated"
  | "up_down_only"
  | "same_wave"
  | "channel_scoped"
  | "workspace_wide";

export type TaskStatus =
  | "backlog"
  | "ready"
  | "claimed"
  | "running"
  | "blocked"
  | "in_review"
  | "done"
  | "failed"
  | "cancelled";

export type EdgeKind = "hard_dependency" | "soft_context" | "artifact_handoff";

export type PatchStatus =
  | "pending"
  | "approved"
  | "rejected"
  | "applied"
  | "superseded";

export type UnmetUpstreamStrategy =
  | "block_and_warn"
  | "include_upstream"
  | "ignore_upstream";

export type DiagnosticSeverity = "info" | "warning" | "error";

export type RunStatus =
  | "pending"
  | "running"
  | "paused"
  | "waiting_approval"
  | "completed"
  | "failed"
  | "cancelled";

export type AgentProvider =
  | "antigravity"
  | "codex"
  | "gemini"
  | "claude"
  | "custom"
  | "mock";

export type AgentTransport =
  | "mcp_streamable_http"
  | "mcp_stdio"
  | "codex_app_server"
  | "codex_exec"
  | "codex_api"
  | "gemini_api"
  | "antigravity_cli"
  | "in_process";

export type AgentStatus = "idle" | "busy" | "offline" | "error";

export type SenderType = "agent" | "human_director" | "system";

export type ApprovalKind =
  | "context_patch"
  | "task_execution"
  | "task_completion"
  | "command_execution"
  | "file_conflict_override"
  | "custom";

export type ApprovalStatus = "pending" | "approved" | "rejected" | "expired";

export interface Workspace {
  id: string;
  name: string;
  root_path: string;
  description?: string | null;
  default_isolation: IsolationMode;
  created_at: string;
  updated_at: string;
}

export interface MasterContextDoc {
  id: string;
  workspace_id: string;
  slug: string;
  title: string;
  content: string;
  version: number;
  pinned: boolean;
  tags: string[];
  updated_by: string;
  created_at: string;
  updated_at: string;
}

export interface MasterContextRevision {
  id: string;
  doc_id: string;
  workspace_id: string;
  version: number;
  content: string;
  summary: string;
  author: string;
  created_at: string;
}

export interface ContextPatchProposal {
  id: string;
  workspace_id: string;
  doc_id: string;
  base_version: number;
  proposed_content: string;
  diff_summary: string;
  rationale: string;
  proposer_agent_id?: string | null;
  task_id?: string | null;
  status: PatchStatus;
  reviewed_by?: string | null;
  review_comment?: string | null;
  created_at: string;
  reviewed_at?: string | null;
}

export interface DiscoveryPolicy {
  mode: DiscoveryMode;
  allowed_peer_ids: string[];
  allowed_channels: string[];
  max_messages_per_run: number;
  allow_direct_peer_messaging: boolean;
}

export interface TaskMetadata {
  acceptance_criteria?: string;
  role_tag?: string;
  runtime_hint?: string;
  group_id?: string;
  allowed_roles?: string[];
  [key: string]: unknown;
}

export interface TaskNode {
  id: string;
  workspace_id: string;
  title: string;
  description: string;
  status: TaskStatus;
  priority: number;
  isolation_mode: IsolationMode;
  approval_policy: ApprovalPolicy;
  discovery_policy: DiscoveryPolicy;
  write_scope: string[];
  read_scope: string[];
  context_doc_ids: string[];
  assigned_agent_id?: string | null;
  preferred_provider?: AgentProvider | null;
  kanban_column: string;
  position_x: number;
  position_y: number;
  version: number;
  metadata: TaskMetadata;
  created_at: string;
  updated_at: string;
}

export interface TaskEdge {
  id: string;
  workspace_id: string;
  from_task_id: string;
  to_task_id: string;
  kind: EdgeKind;
  condition?: string | null;
  created_at: string;
}

export interface CompileOptions {
  entry_task_ids: string[];
  unmet_upstream_strategy: UnmetUpstreamStrategy;
  max_parallel_per_wave?: number | null;
  include_pinned_context: boolean;
}

export interface CompilerDiagnostic {
  code: string;
  severity: DiagnosticSeverity;
  message: string;
  task_ids: string[];
}

export interface WaveLane {
  lane_index: number;
  task_id: string;
  isolation_mode: IsolationMode;
  write_scope: string[];
  assigned_agent_id?: string | null;
  worktree_branch?: string | null;
}

export interface ExecutionWave {
  wave_index: number;
  lanes: WaveLane[];
  is_serial_barrier: boolean;
  barrier_reason?: string | null;
}

export interface CompiledChannelSpec {
  name: string;
  topic: string;
  participant_task_ids: string[];
  message_budget: number;
}

export interface VisibilityEntry {
  task_id: string;
  visible_peer_task_ids: string[];
  visible_channels: string[];
  discovery_mode: DiscoveryMode;
}

export interface ContextPlanEntry {
  task_id: string;
  doc_ids: string[];
  pinned_doc_ids: string[];
  upstream_handoff_task_ids: string[];
}

export interface CompiledPlan {
  plan_hash: string;
  workspace_id: string;
  entry_task_ids: string[];
  included_task_ids: string[];
  waves: ExecutionWave[];
  channels: CompiledChannelSpec[];
  visibility_matrix: VisibilityEntry[];
  context_plan: ContextPlanEntry[];
  diagnostics: CompilerDiagnostic[];
  has_errors: boolean;
  compiled_at: string;
}

export interface WorkflowRun {
  id: string;
  workspace_id: string;
  plan_hash: string;
  compiled_plan: CompiledPlan;
  status: RunStatus;
  current_wave: number;
  triggered_by: string;
  started_at?: string | null;
  finished_at?: string | null;
  created_at: string;
}

export interface RunStep {
  id: string;
  run_id: string;
  task_id: string;
  wave_index: number;
  lane_index: number;
  agent_id?: string | null;
  status: TaskStatus;
  worktree_path?: string | null;
  diff_summary?: string | null;
  handoff_summary?: string | null;
  error_message?: string | null;
  started_at?: string | null;
  finished_at?: string | null;
}

export interface AgentInfo {
  id: string;
  workspace_id: string;
  name: string;
  provider: AgentProvider;
  transport: AgentTransport;
  status: AgentStatus;
  capabilities: string[];
  current_task_id?: string | null;
  last_heartbeat_at: string;
  metadata: Record<string, unknown>;
  registered_at: string;
}

export interface FileLease {
  id: string;
  workspace_id: string;
  run_id?: string | null;
  task_id: string;
  agent_id: string;
  glob_pattern: string;
  exclusive: boolean;
  acquired_at: string;
  expires_at: string;
}

export interface DiscussionChannel {
  id: string;
  workspace_id: string;
  run_id?: string | null;
  name: string;
  topic: string;
  participant_task_ids: string[];
  message_budget: number;
  created_at: string;
}

export interface DiscussionMessage {
  id: string;
  channel_id: string;
  workspace_id: string;
  sender_id: string;
  sender_name: string;
  sender_type: SenderType;
  task_id?: string | null;
  content: string;
  reply_to_id?: string | null;
  created_at: string;
}

export interface ApprovalRequest {
  id: string;
  workspace_id: string;
  run_id?: string | null;
  task_id?: string | null;
  agent_id?: string | null;
  kind: ApprovalKind;
  title: string;
  description: string;
  payload: Record<string, unknown>;
  status: ApprovalStatus;
  decided_by?: string | null;
  decision_note?: string | null;
  created_at: string;
  decided_at?: string | null;
}

export interface AuditEvent {
  seq: number;
  id: string;
  workspace_id: string;
  run_id?: string | null;
  task_id?: string | null;
  agent_id?: string | null;
  event_type: string;
  actor: string;
  payload: Record<string, unknown>;
  created_at: string;
}

// REST API Payloads & Responses

export interface HealthResponse {
  status: string;
  sqlite_wal?: boolean;
  version?: string;
}

export interface CreateWorkspaceRequest {
  name: string;
  root_path: string;
  description?: string;
  default_isolation?: IsolationMode;
}

export interface WorkspaceContextResponse {
  docs: MasterContextDoc[];
  proposals: ContextPatchProposal[];
}

export interface CreateContextDocRequest {
  slug: string;
  title: string;
  content: string;
  pinned?: boolean;
  tags?: string[];
  updated_by?: string;
}

export interface UpdateContextDocRequest {
  title?: string;
  content?: string;
  pinned?: boolean;
  tags?: string[];
  expected_version: number;
  base_version?: number;
  summary?: string;
  updated_by?: string;
}

export interface ResolvePatchProposalRequest {
  decision: "approved" | "rejected";
  reviewed_by?: string;
  review_comment?: string;
}

export interface CreateTaskRequest {
  title: string;
  description?: string;
  status?: TaskStatus;
  priority?: number;
  isolation_mode?: IsolationMode;
  approval_policy?: ApprovalPolicy;
  discovery_policy?: DiscoveryPolicy;
  write_scope?: string[];
  read_scope?: string[];
  context_doc_ids?: string[];
  preferred_provider?: AgentProvider | null;
  kanban_column?: string;
  position_x?: number;
  position_y?: number;
  metadata?: TaskMetadata;
}

export interface UpdateTaskRequest {
  title?: string;
  description?: string;
  status?: TaskStatus;
  priority?: number;
  isolation_mode?: IsolationMode;
  approval_policy?: ApprovalPolicy;
  discovery_policy?: DiscoveryPolicy;
  write_scope?: string[];
  read_scope?: string[];
  context_doc_ids?: string[];
  assigned_agent_id?: string | null;
  preferred_provider?: AgentProvider | null;
  kanban_column?: string;
  position_x?: number;
  position_y?: number;
  metadata?: TaskMetadata;
  expected_version: number;
}

export interface CreateEdgeRequest {
  from_task_id: string;
  to_task_id: string;
  kind: EdgeKind;
  condition?: string | null;
}

export interface StartRunRequest {
  entry_task_ids: string[];
  unmet_upstream_strategy: UnmetUpstreamStrategy;
  max_parallel_per_wave?: number | null;
  include_pinned_context?: boolean;
  triggered_by?: string;
  dispatch_mock_agents?: boolean;
}

export interface WorkflowRunDetail {
  run: WorkflowRun;
  steps: RunStep[];
}

export interface PostChannelMessageRequest {
  content: string;
  sender_id?: string;
  sender_name?: string;
  sender_type?: SenderType;
  task_id?: string | null;
  reply_to_id?: string | null;
}

export interface ResolveApprovalRequest {
  decision: "approved" | "rejected";
  decided_by?: string;
  decision_note?: string;
  human_note?: string;
}

export interface RuntimeToolHealth {
  name: string;
  available: boolean;
  version?: string | null;
  path?: string | null;
  detail?: string | null;
}

export interface ConnectorsStatusResponse {
  mcp_http_url: string;
  antigravity_config_path?: string;
  antigravity_configured: boolean;
  antigravity_config_json?: string;
  codex_mcp_add_command?: string;
  runtimes: RuntimeToolHealth[];
  env_keys?: Record<string, boolean>;
}

export interface InitConnectorsRequest {
  mcp_url?: string;
  include_stdio?: boolean;
}

export interface InitConnectorsResponse {
  config_path: string;
  antigravity_config_json: string;
  codex_mcp_add_command: string;
  written: boolean;
}

export type ConsoleTab =
  | "board"
  | "waves"
  | "context"
  | "discussions"
  | "approvals"
  | "connectors"
  | "replay";
