import type {
  AgentInfo, ApprovalRequest, AuditEvent, CompileOptions, CompiledChannelSpec, CompiledPlan, CompilerDiagnostic,
  ConnectorsStatusResponse, ContextPatchProposal, ContextPlanEntry, DiscussionChannel, DiscussionMessage, FileLease,
  LlmUsageRecord, MasterContextDoc, MasterContextRevision, PlannedTask, RunStep, TaskEdge, TaskNode, TodoItemWithWorkspace,
  VisibilityEntry, WorkflowRun, Workspace,
} from "../types";
import { buildTodoWorkspaceBinding } from "../utils/todoWorkspace";
import { defaultContextWindow, estimateUsageCost } from "../utils/dashboardAggregator";
import { buildTaskMap, shortId } from "../utils/format";
import { DEFAULT_PROVIDER_PRESETS } from "../utils/modelPresets";

export interface DemoWorkspaceSlice {
  tasks: TaskNode[]; edges: TaskEdge[]; docs: MasterContextDoc[]; revisions: Record<string, MasterContextRevision[]>;
  proposals: ContextPatchProposal[]; runs: WorkflowRun[]; runSteps: Record<string, RunStep[]>; agents: AgentInfo[];
  leases: FileLease[]; channels: DiscussionChannel[]; messages: Record<string, DiscussionMessage[]>;
  approvals: ApprovalRequest[]; auditEvents: AuditEvent[]; usageRecords: LlmUsageRecord[];
}
export interface DemoSnapshot extends DemoWorkspaceSlice {
  workspaces: Workspace[]; connectors: ConnectorsStatusResponse; workspaceSlices: Record<string, DemoWorkspaceSlice>; todos: TodoItemWithWorkspace[];
}

const now = Date.now(), iso = (off: number) => new Date(now + off * 1000).toISOString();
const S = (a: string, b: string) => a.localeCompare(b);
const sortedOf = (s?: Iterable<string>) => Array.from(s ?? []).sort();
const addSet = <K, V>(m: Map<K, Set<V>>, k: K, v: V) => { let s = m.get(k); if (!s) m.set(k, (s = new Set())); s.add(v); };

type UsageArgs = [string, string | null, string | null, string | null, LlmUsageRecord["provider"], LlmUsageRecord["transport"], string, string, number, number, number, number, number, number, number, number, number | null, number | null, number, boolean?];
export function makeUsageRecord(workspace_id: string, a: UsageArgs): LlmUsageRecord {
  const [id, run_id, task_id, agent_id, provider, transport, model, phase, inp, cr, cw, out, thk, dur, ttft_ms, tool_calls_count, cost_usd, cache_savings_usd, off, estimated = false] = a;
  return {
    id, workspace_id, run_id, task_id, step_id: null, agent_id, provider, transport, model, phase,
    input_tokens: inp, cache_read_tokens: cr, cache_write_tokens: cw, output_tokens: out, thinking_tokens: thk,
    context_window: defaultContextWindow(model), context_used_tokens: inp + cr + cw + out,
    ttft_ms, streaming_ms: Math.round(dur * 0.78), duration_ms: dur, tool_calls_count,
    tool_exec_ms: Math.round(dur * 0.14), cost_usd, cache_savings_usd, estimated, metadata: {},
    created_at: new Date(Date.now() + off * 1000).toISOString(),
  };
}

type AuditRow = [number, string, string | null, string, string, number, Record<string, unknown>, (string | null)?, (string | null)?];
type TaskRow = [string, string, string, TaskNode["status"], number, TaskNode["isolation_mode"], string[], number, number, Partial<TaskNode>?];
const mkAudit = (ws: string, [seq, id, run_id, event_type, actor, off, payload, task_id = null, agent_id = null]: AuditRow): AuditEvent =>
  ({ seq, id, workspace_id: ws, run_id, task_id, agent_id, event_type, actor, payload, created_at: iso(off) });
const mkTask = (ws: string, [id, title, description, status, priority, isolation_mode, write_scope, position_x, position_y, extra]: TaskRow): TaskNode => ({
  id, workspace_id: ws, title, description, status, priority, isolation_mode, approval_policy: "on_complete",
  discovery_policy: { mode: "up_down_only", allowed_peer_ids: [], allowed_channels: [], max_messages_per_run: 20, allow_direct_peer_messaging: false },
  write_scope, read_scope: [], context_doc_ids: [], assigned_agent_id: null, preferred_provider: null,
  kanban_column: status, position_x, position_y, version: 1, metadata: {}, created_at: iso(-3600), updated_at: iso(-300), ...extra,
});
const mkWs = (id: string, name: string, root_path: string, description: string, off: number): Workspace =>
  ({ id, name, root_path, description, default_isolation: "git_worktree", default_run_mode: "default", default_execution_mode: "sequential_single_window", created_at: iso(off), updated_at: iso(-60) });
const mkDoc = (ws: string, id: string, slug: string, title: string, content: string, tags: string[]): MasterContextDoc =>
  ({ id, workspace_id: ws, slug, title, content, version: 1, pinned: true, tags, updated_by: "human_director", created_at: iso(-6000), updated_at: iso(-900) });
const mkMsg = (ws: string, ch: string, id: string, sid: string, name: string, type: DiscussionMessage["sender_type"], content: string, off: number, task_id: string): DiscussionMessage =>
  ({ id, channel_id: ch, workspace_id: ws, sender_id: sid, sender_name: name, sender_type: type, content, task_id, created_at: iso(off) });
const mkRun = (ws: string, id: string, plan: CompiledPlan, off: number, extra: Partial<WorkflowRun> = {}): WorkflowRun =>
  ({ id, workspace_id: ws, plan_hash: plan.plan_hash, compiled_plan: plan, status: "running", run_mode: "default", execution_mode: "sequential_single_window", triggered_by: "human_director", started_at: iso(off), finished_at: null, created_at: iso(off - 10), ...extra });

export function createDemoSnapshot(): DemoSnapshot {
  const ws1 = "ws-lokiro-demo", ws2 = "ws-atlas-payments", r1 = "run-demo-01", r0 = "run-demo-00", r2 = "run-atlas-01", a1 = "agent-codex-app", a2 = "agent-atlas-agy", mSol = "codex/gpt-6.2-sol", mNeon = "gemini-pro-orchestrator-neon", conv1 = "conv-sw-demo-01", conv2 = "conv-atlas-ledger-01", tCore = "t-core-dto", tRuntime = "t-runtime-adapters", tMcp = "t-mcp-tools", tApi = "t-server-api", tLed = "t-atlas-ledger", tHook = "t-atlas-webhook";
  const workspaces = [mkWs(ws1, "lokiro-core-workspace", "D:/workspace/lokiro", "Multi-agent workspace", -7200), mkWs(ws2, "atlas-payments", "D:/workspace/atlas-payments", "Payments settlement & SDK", -5400)];
  const docs = [mkDoc(ws1, "doc-arch", "architecture-invariants", "Architecture Invariants", "# Invariants\n1. Declare `write_scope` or use worktrees.", ["architecture"])];
  const revisions: Record<string, MasterContextRevision[]> = {}, proposals: ContextPatchProposal[] = [], leases: FileLease[] = [];
  const tasks = ([
    [tCore, "Core DTOs & DAG Compiler", "Bottom-Up DAG compiler.", "done", 10, "shared_lock", ["crates/lokiro-core/**"], 60, 160, { approval_policy: "none", context_doc_ids: ["doc-arch"], preferred_provider: "antigravity" }],
    [tRuntime, "Worktree & Compliant Adapters", "Implement GitWorktreeManager, CodexAppServer JSON-RPC approval bridge, and Antigravity connector.", "running", 8, "git_worktree", ["crates/lokiro-runtime/**"], 360, 160, { context_doc_ids: ["doc-arch"], assigned_agent_id: a1, preferred_provider: "codex", metadata: { single_window_conversation_id: conv1, dialogue_clarification_rounds: 1 } }],
    [tMcp, "rmcp 3.12 MCP Server Tools", "Expose 17 MCP tools and 3 lokiro:// resources over Streamable HTTP and stdio. Preserve single-window conversation_id across sequential handoffs and surface structured dialogue clarification notes.", "ready", 7, "shared_lock", ["crates/lokiro-mcp/**"], 640, 80, { approval_policy: "on_context_write", context_doc_ids: ["doc-arch"], preferred_provider: "antigravity", metadata: {
      single_window_conversation_id: conv1,
      original_description: "Expose 17 MCP tools and 3 lokiro:// resources over Streamable HTTP and stdio.",
      incremental_dialogue_notes: [{ id: "note-demo-1", source_task_id: tRuntime, source_task_title: "Worktree & Compliant Adapters", target_task_id: tMcp, conversation_id: conv1, content: "Runtime adapter now returns structured waiting_for_user clarification prompts without probing undocumented endpoints; MCP tool responses should preserve conversation_id.", reason: "Propagate single-window resume contract discovered during runtime adapter implementation.", created_at: iso(-170), actor: "system:dialogue_triage" }],
      dialogue_adjustments: [{ id: "adj-demo-1", source_task_id: tRuntime, source_task_title: "Worktree & Compliant Adapters", target_task_id: tMcp, conversation_id: conv1, previous_description: "Expose 17 MCP tools and 3 lokiro:// resources over Streamable HTTP and stdio.", adjusted_description: "Expose 17 MCP tools and 3 lokiro:// resources over Streamable HTTP and stdio. Preserve single-window conversation_id across sequential handoffs and surface structured dialogue clarification notes.", reason: "Upstream model clarified that single-window session continuity requires passing conversation_id through handoff metadata.", created_at: iso(-165), actor: "system:dialogue_triage" }],
    } }],
    [tApi, "Axum Control Plane & WS", "REST /api/v1/* & /ws/events.", "in_review", 8, "git_worktree", ["crates/lokiro-server/**"], 640, 240, { context_doc_ids: ["doc-arch"], assigned_agent_id: a1, preferred_provider: "codex" }],
  ] as TaskRow[]).map((r) => mkTask(ws1, r));
  const edges: TaskEdge[] = [
    { id: "e-1", workspace_id: ws1, from_task_id: tCore, to_task_id: tRuntime, kind: "hard_dependency", condition: null, created_at: iso(-4200) },
    { id: "e-2", workspace_id: ws1, from_task_id: tRuntime, to_task_id: tApi, kind: "artifact_handoff", condition: null, created_at: iso(-4000) },
    { id: "e-3", workspace_id: ws1, from_task_id: tRuntime, to_task_id: tMcp, kind: "artifact_handoff", condition: null, created_at: iso(-3900) },
  ];
  const runs = [
    mkRun(ws1, r1, compilePlanLocally(ws1, tasks, edges, docs, { entry_task_ids: [tRuntime], include_pinned_context: true }), -600, { single_window_conversation_id: conv1 }),
    mkRun(ws1, r0, compilePlanLocally(ws1, [tasks[0]], [], docs, { entry_task_ids: [tCore], include_pinned_context: true }), -5350, { status: "completed", finished_at: iso(-2400) }),
  ];
  const runSteps: Record<string, RunStep[]> = {
    [r0]: [{ id: "step-hist-1", run_id: r0, task_id: tCore, agent_id: a1, status: "done", diff_summary: "compiler.rs | 184 +++", handoff_summary: "Core DTOs & DAG compiler completed.", started_at: iso(-5340), finished_at: iso(-2400) }],
    [r1]: [
      { id: "step-0", run_id: r1, task_id: tRuntime, agent_id: a1, status: "running", started_at: iso(-400) },
      { id: "step-1", run_id: r1, task_id: tApi, agent_id: a1, status: "in_review", diff_summary: "routes.rs | 214 +++", handoff_summary: "REST & WS ready." },
      { id: "step-2", run_id: r1, task_id: tMcp, agent_id: null, status: "ready" },
    ],
  };
  const agents: AgentInfo[] = [{ id: a1, workspace_id: ws1, name: "codex-app-server", provider: "codex", transport: "codex_app_server", status: "busy", capabilities: ["codex"], current_task_id: tRuntime, last_heartbeat_at: iso(-10), metadata: {}, registered_at: iso(-2400) }];
  const channels: DiscussionChannel[] = [{ id: "ch-core", workspace_id: ws1, run_id: r1, name: "group:core-infra", topic: "Core infra", participant_task_ids: [tCore, tRuntime, tApi], message_budget: 20, created_at: iso(-600) }];
  const messages: Record<string, DiscussionMessage[]> = { "ch-core": [mkMsg(ws1, "ch-core", "msg-1", a1, "codex-app-server", "agent", "Worktree ready.", -380, tApi)] };
  const approvals: ApprovalRequest[] = [
    { id: "app-h-1", workspace_id: ws1, run_id: r1, task_id: tApi, agent_id: a1, kind: "task_completion", title: "Handoff Review: Control Plane", description: "Review diff.", payload: { diff_summary: "routes.rs | 214 +++" }, status: "pending", created_at: iso(-90) },
    { id: "app-dialogue-1", workspace_id: ws1, run_id: r1, task_id: tRuntime, agent_id: a1, kind: "custom", title: "Single-Window Clarification Needed: Worktree & Compliant Adapters", description: "Model asked for confirmation on timeout policy and retry budget before resuming the shared conversation window.", payload: { source: "dialogue_triage", event_type: "dialogue.escalated", dialogue_escalated: true, single_window_conversation_id: conv1, clarification_round: 1, context_summary: "Sequential single-window execution paused on t-runtime-adapters after Codex App-Server asked two policy questions affecting downstream MCP timeout handling.", reason: "Policy decision requires Human Director confirmation rather than autonomous assumption.", questions: ["Should single-window clarification timeout default to 300s or inherit the step heartbeat timeout?", "When a user switches a running sequential workflow to parallel, should in-flight steps finish first?"], suggested_reply: "1) Inherit step heartbeat timeout with a 300s floor; 2) Let the active in-flight step finish cleanly before dispatching queued tasks in parallel." }, status: "pending", created_at: iso(-60) },
  ];
  const swMeta = { conversation_id: conv1, single_window_conversation_id: conv1 };
  const auditEvents = ([
    [1, "evt-1", r1, "run.started", "human_director", -600, { entry_task_ids: [tRuntime], run_mode: "default", execution_mode: "sequential_single_window", single_window_conversation_id: conv1 }],
    [2, "evt-2", r1, "orchestrator.step_dispatched", "system", -410, { ...swMeta, provider: "codex", transport: "codex_app_server", model: mSol, requested_model: mSol, effort: "high", agent_id: a1, execution_mode: "sequential_single_window", shared_conversation: true }, tRuntime, a1],
    [3, "evt-3", r1, "dialogue.triage_evaluated", "system:dialogue_triage", -175, { ...swMeta, action: "append_context", source_task_id: tRuntime, target_task_id: tMcp, reason: "Model surfaced single-window resume details needed by downstream MCP task." }, tRuntime, a1],
    [4, "evt-4", r1, "dialogue.context_appended", "system:dialogue_triage", -170, { ...swMeta, source_task_id: tRuntime, source_task_title: "Worktree & Compliant Adapters", target_task_id: tMcp, note: "Runtime adapter now returns structured waiting_for_user clarification prompts without probing undocumented endpoints; MCP tool responses should preserve conversation_id.", reason: "Propagate single-window resume contract discovered during runtime adapter implementation." }, tMcp, a1],
    [5, "evt-5", r1, "dialogue.task_adjusted", "system:dialogue_triage", -165, { ...swMeta, source_task_id: tRuntime, source_task_title: "Worktree & Compliant Adapters", target_task_id: tMcp, previous_description: "Expose 17 MCP tools and 3 lokiro:// resources over Streamable HTTP and stdio.", adjusted_description: "Expose 17 MCP tools and 3 lokiro:// resources over Streamable HTTP and stdio. Preserve single-window conversation_id across sequential handoffs and surface structured dialogue clarification notes.", reason: "Upstream model clarified that single-window session continuity requires passing conversation_id through handoff metadata." }, tMcp, a1],
    [6, "evt-6", r1, "dialogue.escalated", "system:dialogue_triage", -60, { ...swMeta, approval_id: "app-dialogue-1", reason: "Policy decision requires Human Director confirmation rather than autonomous assumption.", summary: "Sequential single-window execution paused on t-runtime-adapters after Codex App-Server asked two policy questions.", questions: ["Should single-window clarification timeout default to 300s or inherit the step heartbeat timeout?", "When a user switches a running sequential workflow to parallel, should in-flight steps finish first?"], clarification_round: 1 }, tRuntime, a1],
  ] as AuditRow[]).map((r) => mkAudit(ws1, r));
  const mcp = "http://127.0.0.1:8787/mcp";
  const connectors: ConnectorsStatusResponse = {
    mcp_http_url: mcp, antigravity_config_path: ".agents/mcp_config.json", antigravity_configured: false,
    antigravity_config_json: `{"mcpServers":{"lokiro":{"serverUrl":"${mcp}"}}}`, codex_mcp_add_command: `codex mcp add lokiro --url ${mcp}`,
    runtimes: [{ name: "git", available: true, version: "2.47", path: "git" }, { name: "codex", available: true, version: "0.x", path: "codex" }],
    env_keys: { OPENAI_API_KEY: false, GEMINI_API_KEY: false },
    profiles: [{ id: "prof-codex", workspace_id: ws1, name: "Codex Sol", provider: "codex", transport: "codex_app_server", model: mSol, effort: "high", roles: ["backend"], mcp_server_name: "lokiro", custom_mcp_url: null, extra_config: {}, enabled: true, created_at: iso(-1800), updated_at: iso(-1800) }],
    provider_presets: DEFAULT_PROVIDER_PRESETS,
  };
  const c1 = estimateUsageCost(mSol, 4200, 28400, 1800, 3420);
  const usageRecords = [makeUsageRecord(ws1, ["use-1", r1, tApi, a1, "codex", "codex_app_server", mSol, "executing", 4200, 28400, 1800, 3420, 1020, 12000, 420, 3, c1.costUsd, c1.savingsUsd, -180])];

  const ws2Tasks = ([
    [tLed, "Idempotent Ledger Settlement", "Double-entry settlement.", "running", 10, "git_worktree", ["services/ledger/**"], 120, 120, { context_doc_ids: ["doc-atlas"], assigned_agent_id: a2, preferred_provider: "antigravity", created_by_type: "human", parent_task_id: null, updated_at: iso(-55), metadata: { model: mNeon, shared_conversation_id: conv2, shared_conversation_provider: "antigravity", shared_conversation_transport: "antigravity_conversation" } }],
    [tHook, "Webhook HMAC Signature Guard", "Verify HMAC-SHA256.", "in_review", 8, "git_worktree", ["services/webhooks/**"], 420, 120, { context_doc_ids: ["doc-atlas"], assigned_agent_id: a2, preferred_provider: "codex", created_by_type: "agent", parent_task_id: tLed, updated_at: iso(-70), metadata: { model: mSol, shared_conversation_id: conv2, shared_context_group: tLed } }],
    ["t-atlas-sdk", "Checkout SDK Retry Client", "Retry backoff.", "ready", 6, "git_worktree", ["packages/checkout-sdk/**"], 120, 300, { preferred_provider: "antigravity", created_by_type: "human", parent_task_id: null }],
  ] as TaskRow[]).map((r) => mkTask(ws2, r));
  const ws2Edges: TaskEdge[] = [{ id: "e-atlas-1", workspace_id: ws2, from_task_id: tLed, to_task_id: tHook, kind: "hard_dependency", condition: null, created_at: iso(-2200) }];
  const ws2Docs = [mkDoc(ws2, "doc-atlas", "settlement-invariants", "Atlas Invariants", "# Atlas\n- Require Idempotency-Key.", ["payments"])];
  const sc = { conversation_id: conv2, shared_conversation: true };
  const ws2Audit = ([
    [101, "evt-a1", r2, "orchestrator.step_dispatched", "system", -240, { ...sc, provider: "antigravity", transport: "antigravity_conversation", model: mNeon, shared_parent_task_id: tLed }, tLed, a2],
    [102, "evt-a2", r2, "agent.conversation_state", `agent:${a2}`, -55, { ...sc, provider: "antigravity", model: mNeon, run_state: "RUN_STATE_RUNNING", summary: "Running suite" }, tLed, a2],
    [103, "evt-a3", r2, "task.handoff", `agent:${a2}`, -70, { ...sc, provider: "codex", model: mSol, handoff_summary: "HMAC done.", shared_parent_task_id: tLed }, tHook, a2],
  ] as AuditRow[]).map((r) => mkAudit(ws2, r));

  const workspaceSlices: Record<string, DemoWorkspaceSlice> = {
    [ws1]: { tasks, edges, docs, revisions, proposals, runs, runSteps, agents, leases, channels, messages, approvals, auditEvents, usageRecords },
    [ws2]: {
      tasks: ws2Tasks, edges: ws2Edges, docs: ws2Docs, revisions: {}, proposals: [], leases: [], usageRecords: [],
      runs: [mkRun(ws2, r2, compilePlanLocally(ws2, ws2Tasks, ws2Edges, ws2Docs, { entry_task_ids: [tLed], include_pinned_context: true }), -420, { single_window_conversation_id: conv2 })],
      runSteps: { [r2]: [{ id: "step-a1", run_id: r2, task_id: tHook, agent_id: a2, status: "in_review" }, { id: "step-a2", run_id: r2, task_id: tLed, agent_id: a2, status: "running" }] },
      agents: [{ id: a2, workspace_id: ws2, name: "antigravity-atlas", provider: "antigravity", transport: "antigravity_conversation", status: "busy", capabilities: ["payments"], current_task_id: tLed, last_heartbeat_at: iso(-8), metadata: {}, registered_at: iso(-2400) }],
      channels: [{ id: "ch-atlas", workspace_id: ws2, run_id: r2, name: `task:${tLed}`, topic: "Ledger", participant_task_ids: [tLed, tHook], message_budget: 50, created_at: iso(-400) }],
      messages: { "ch-atlas": [mkMsg(ws2, "ch-atlas", "msg-a1", a2, "antigravity-atlas", "agent", "Started tests.", -180, tLed), mkMsg(ws2, "ch-atlas", "msg-a2", "human:Human Director", "Human Director", "human_director", "Return HTTP 401 on replay.", -110, tLed)] },
      approvals: [{ id: "app-a1", workspace_id: ws2, run_id: r2, task_id: tHook, agent_id: a2, kind: "task_completion", title: "Review Webhook HMAC", description: "HMAC green.", payload: {}, status: "pending", created_at: iso(-70) }],
      auditEvents: ws2Audit,
    },
  };
  const lokiroWs = workspaces[0], atlasWs = workspaces[1];
  const lokiroBinding = buildTodoWorkspaceBinding(lokiroWs), atlasBinding = buildTodoWorkspaceBinding(atlasWs);
  const todos: TodoItemWithWorkspace[] = [
    {
      id: "todo-lokiro-wal-timeout",
      workspace_id: ws1,
      workspace: lokiroWs,
      workspace_binding: lokiroBinding,
      title: "Triage SQLite WAL lease lock timeout during parallel worktree merge",
      description: "Reproduce concurrent lease renewal contention in lokiro-store tests and verify busy_timeout threshold.",
      status: "running",
      priority: "p0",
      source: "ci_webhook",
      tags: ["sqlite", "ci", "worktree"],
      preferred_provider: "codex",
      model: mSol,
      effort: "high",
      isolation_mode: "git_worktree",
      linked_task_id: "t-sqlite-store",
      linked_run_id: r1,
      result_summary: null,
      error_message: null,
      metadata: { origin: "github-actions" },
      created_at: iso(-2400),
      updated_at: iso(-90),
      started_at: iso(-300),
      completed_at: null,
    },
    {
      id: "todo-lokiro-mcp-headers",
      workspace_id: ws1,
      workspace: lokiroWs,
      workspace_binding: lokiroBinding,
      title: "Verify rmcp Streamable HTTP session reconnect headers after restart",
      description: "Ensure clients recover cleanly when /mcp drops an old Mcp-Session-Id after server reload.",
      status: "pending",
      priority: "p1",
      source: "manual",
      tags: ["mcp", "network"],
      preferred_provider: "antigravity",
      model: "gemini-4-neon-high",
      effort: "high",
      isolation_mode: "shared_lock",
      linked_task_id: "t-mcp-tools",
      linked_run_id: null,
      result_summary: null,
      error_message: null,
      metadata: {},
      created_at: iso(-1800),
      updated_at: iso(-1800),
      started_at: null,
      completed_at: null,
    },
    {
      id: "todo-lokiro-release-notes",
      workspace_id: ws1,
      workspace: lokiroWs,
      workspace_binding: lokiroBinding,
      title: "Draft changelog notes for Bottom-Up DAG compiler & Turbo mode",
      description: "Summarize recent commits and human-director review highlights for release announcement.",
      status: "completed",
      priority: "p3",
      source: "manual",
      tags: ["docs", "release"],
      preferred_provider: "gemini",
      model: "gemini-2.5-flash",
      effort: "medium",
      isolation_mode: "read_only",
      linked_task_id: tCore,
      linked_run_id: "run-demo-00",
      result_summary: "Drafted 14 release bullets covering Bottom-Up DAG compilation, Turbo auto-review, and worktree conflict resolution.",
      error_message: null,
      metadata: {},
      created_at: iso(-4800),
      updated_at: iso(-1200),
      started_at: iso(-1600),
      completed_at: iso(-1200),
    },
    {
      id: "todo-atlas-webhook-401",
      workspace_id: ws2,
      workspace: atlasWs,
      workspace_binding: atlasBinding,
      title: "Investigate 401 webhook replay spikes from EU merchant gateway",
      description: "Check clock-skew tolerance in HMAC-SHA256 replay guard against burst merchant retries.",
      status: "queued",
      priority: "p0",
      source: "alert",
      tags: ["payments", "webhook", "oncall"],
      preferred_provider: "antigravity",
      model: mNeon,
      effort: "high",
      isolation_mode: "git_worktree",
      linked_task_id: tHook,
      linked_run_id: r2,
      result_summary: null,
      error_message: null,
      metadata: { region: "eu-west-1" },
      created_at: iso(-900),
      updated_at: iso(-140),
      started_at: null,
      completed_at: null,
    },
    {
      id: "todo-atlas-sdk-jitter",
      workspace_id: ws2,
      workspace: atlasWs,
      workspace_binding: atlasBinding,
      title: "Audit Checkout SDK retry jitter backoff against 429 rate limits",
      description: "Confirm exponential backoff caps at 15s and preserves Idempotency-Key across retries.",
      status: "pending",
      priority: "p2",
      source: "manual",
      tags: ["sdk", "retry"],
      preferred_provider: "codex",
      model: mSol,
      effort: "medium",
      isolation_mode: "git_worktree",
      linked_task_id: "t-atlas-sdk",
      linked_run_id: null,
      result_summary: null,
      error_message: null,
      metadata: {},
      created_at: iso(-1500),
      updated_at: iso(-700),
      started_at: null,
      completed_at: null,
    },
    {
      id: "todo-global-security-digest",
      workspace_id: null,
      workspace: null,
      workspace_binding: null,
      title: "Compile daily cross-repo PR & dependency security digest",
      description: "Aggregate open dependency advisories and stale review requests across all monitored repositories.",
      status: "pending",
      priority: "p1",
      source: "cron",
      tags: ["digest", "global", "security"],
      preferred_provider: "gemini",
      model: "gemini-2.5-flash",
      effort: "low",
      isolation_mode: "read_only",
      cron_expr: "0 9 * * 1-5",
      scheduled_at: iso(3600),
      linked_task_id: null,
      linked_run_id: null,
      result_summary: null,
      error_message: null,
      metadata: { scope: "global" },
      created_at: iso(-3600),
      updated_at: iso(-600),
      started_at: null,
      completed_at: null,
    },
    {
      id: "todo-global-cache-budget",
      workspace_id: null,
      workspace: null,
      workspace_binding: null,
      title: "Check weekly LLM KV-cache hit rate and API spend threshold",
      description: "Review global token telemetry across providers and flag models dropping below 65% cache hit rate.",
      status: "completed",
      priority: "p2",
      source: "cron",
      tags: ["telemetry", "budget"],
      preferred_provider: "gemini",
      model: "gemini-2.5-flash",
      effort: "low",
      isolation_mode: "read_only",
      cron_expr: "0 18 * * 5",
      linked_task_id: null,
      linked_run_id: null,
      result_summary: "Global KV-cache hit rate averaged 76.4% across 22 calls; weekly spend remained within budget.",
      error_message: null,
      metadata: { scope: "global" },
      created_at: iso(-6200),
      updated_at: iso(-1100),
      started_at: iso(-1300),
      completed_at: iso(-1100),
    },
  ];
  return { workspaces, tasks, edges, docs, revisions, proposals, runs, runSteps, agents, leases, channels, messages, approvals, auditEvents, connectors, usageRecords, workspaceSlices, todos };
}

const normScope = (p: string) => p.replace(/\\/g, "/").replace(/^\.\//, "").trim();
const litPrefix = (p: string) => { const n = normScope(p), i = n.search(/[*?[{]/); return (i === -1 ? n : n.slice(0, i)).replace(/\/+$/, ""); };
const fmtLbl = (t: TaskNode | undefined, id: string) => (t?.title?.trim() ? `${t.title.trim()} (${shortId(id)})` : shortId(id));
const isWild = (p: string) => /^\*\*?(?:\/\*)?$/.test(p);

export function scopesOverlapDemo(aScopes: string[], bScopes: string[]): string | null {
  for (const rA of aScopes.length ? aScopes : ["**/*"]) {
    const pa = normScope(rA), preA = litPrefix(pa);
    for (const rB of bScopes.length ? bScopes : ["**/*"]) {
      const pb = normScope(rB), preB = litPrefix(pb);
      if (isWild(pa) || isWild(pb) || preA === preB || preA.startsWith(`${preB}/`) || preB.startsWith(`${preA}/`)) return `${pa} ↔ ${pb}`;
    }
  }
  return null;
}

function selectDocs(docs: MasterContextDoc[], t: TaskNode): string[] {
  const ids = new Set<string>(t.context_doc_ids ?? []), txt = `${JSON.stringify(t.metadata ?? {})} ${t.title} ${t.description}`.toLowerCase();
  const scopes = [...t.write_scope, ...t.read_scope].map((s) => s.trim().toLowerCase());
  for (const d of docs) if (!d.pinned && !ids.has(d.id) && (d.tags ?? []).some((raw) => { const tag = raw.trim().toLowerCase(); return tag && (txt.includes(tag) || scopes.some((s) => { const tr = s.replace(/^\*+|\*+$/g, ""); return s.includes(tag) || (tr.length > 0 && tag.includes(tr)); })); })) ids.add(d.id);
  return sortedOf(ids);
}

export function compilePlanLocally(workspaceId: string, tasks: TaskNode[], edges: TaskEdge[], docs: MasterContextDoc[], options: CompileOptions): CompiledPlan {
  const tm = buildTaskMap(tasks), get = (id: string) => tm.get(id)!, sm = () => new Map<string, Set<string>>();
  const diagnostics: CompilerDiagnostic[] = [];
  const diag = (code: string, severity: CompilerDiagnostic["severity"], message: string, task_ids: string[]) => diagnostics.push({ code, severity, message, task_ids });
  const entrySet = new Set(options.entry_task_ids.filter((id) => { const t = tm.get(id); return Boolean(t && t.status !== "cancelled"); }));
  const sortedEntries = sortedOf(entrySet), inc = new Set(sortedEntries), q = [...sortedEntries], skipped = new Set<string>();

  for (let c = 0; c < q.length; c++) {
    for (const e of edges.filter((x) => x.from_task_id === q[c]).sort((a, b) => S(a.to_task_id, b.to_task_id))) {
      const target = tm.get(e.to_task_id);
      if (!target) continue;
      if (target.status === "cancelled") { if (!skipped.has(target.id)) { skipped.add(target.id); diag("CANCELLED_DOWNSTREAM_SKIPPED", "info", `skipped cancelled '${fmtLbl(target, target.id)}'`, [target.id]); } continue; }
      if (!inc.has(e.to_task_id)) { inc.add(e.to_task_id); q.push(e.to_task_id); }
    }
  }

  const subIds = sortedOf(inc);
  for (const id of subIds) if (!entrySet.has(id) && tm.get(id)?.status === "done") diag("DONE_TASK_SATISFIED", "info", `downstream '${fmtLbl(tm.get(id), id)}' done`, [id]);

  const indeg = new Map<string, number>(), depth = new Map<string, number>(), adj = sm(), preds = sm(), children = sm();
  const link = (u: string, v: string) => { if (!adj.get(u)?.has(v)) { addSet(adj, u, v); addSet(preds, v, u); indeg.set(v, (indeg.get(v) ?? 0) + 1); } };
  for (const id of subIds) { const pid = get(id).parent_task_id; if (pid && inc.has(pid)) { addSet(children, pid, id); link(id, pid); } }
  for (const e of edges) if (inc.has(e.from_task_id) && inc.has(e.to_task_id)) { addSet(children, e.from_task_id, e.to_task_id); link(e.to_task_id, e.from_task_id); }

  const leafIds = subIds.filter((id) => !children.get(id)?.size), leafSet = new Set(leafIds);
  const confirmIds = subIds.filter((id) => leafSet.has(id) || get(id).approval_policy === "on_complete" || get(id).approval_policy === "always"), confirmSet = new Set(confirmIds);
  if (leafIds.length) diag("LEAF_HUMAN_CONFIRMATION_ENABLED", "info", `${leafIds.length} leaf task(s) scheduled first`, [...leafIds]);

  const byPrio = (a: string, b: string) => (tm.get(b)?.priority ?? 0) - (tm.get(a)?.priority ?? 0);
  const ready = subIds.filter((id) => !indeg.get(id)).sort(byPrio);
  let visited = 0;
  while (ready.length) {
    const u = ready.shift()!, ud = depth.get(u) ?? 0; visited++;
    for (const v of adj.get(u) ?? []) { depth.set(v, Math.max(depth.get(v) ?? 0, ud + 1)); const d = (indeg.get(v) ?? 0) - 1; indeg.set(v, d); if (d === 0) { ready.push(v); ready.sort(byPrio); } }
  }
  if (visited < subIds.length) {
    const rem = new Set(subIds.filter((id) => (indeg.get(id) ?? 0) > 0)), color = new Map<string, 1 | 2>(), stack: string[] = [];
    let cycle: string[] = [];
    const dfs = (u: string): boolean => {
      color.set(u, 1); stack.push(u);
      for (const v of adj.get(u) ?? []) if (rem.has(v)) { if (color.get(v) === 1) { cycle = [...stack.slice(stack.indexOf(v)), v]; return true; } if (!color.get(v) && dfs(v)) return true; }
      stack.pop(); color.set(u, 2); return false;
    };
    for (const r of rem) if (!color.get(r) && dfs(r)) break;
    diag("DAG_CYCLE_DETECTED", "error", `Cycle: ${cycle.map((id) => fmtLbl(tm.get(id), id)).join(" -> ")}`, cycle);
  }

  const hasErrors = diagnostics.some((d) => d.severity === "error"), plannedTasks: PlannedTask[] = [];
  if (!hasErrors) {
    const anc = sm();
    const getAnc = (id: string): Set<string> => { let s = anc.get(id); if (s) return s; s = new Set(); for (const p of preds.get(id) ?? []) { s.add(p); for (const a of getAnc(p)) s.add(a); } anc.set(id, s); return s; };
    for (const id of subIds) { const t = get(id); getAnc(id); if (t.isolation_mode === "shared_lock" && !t.write_scope.length) diag("EMPTY_WRITE_SCOPE_WILDCARD", "warning", `shared_lock '${fmtLbl(t, id)}' has empty write_scope`, [id]); }
    const sorted = subIds.map(get).sort((a, b) => (depth.get(a.id) ?? 0) - (depth.get(b.id) ?? 0) || b.priority - a.priority || S(a.created_at, b.created_at) || S(a.id, b.id));
    const seen = new Set<string>();
    for (let i = 0; i < sorted.length; i++) {
      const a = sorted[i]; if (a.isolation_mode !== "git_worktree") continue;
      for (let j = i + 1; j < sorted.length; j++) {
        const b = sorted[j]; if (b.isolation_mode !== "git_worktree" || anc.get(a.id)?.has(b.id) || anc.get(b.id)?.has(a.id) || !scopesOverlapDemo(a.write_scope, b.write_scope)) continue;
        const [f, s] = a.id < b.id ? [a.id, b.id] : [b.id, a.id], key = `${f}|${s}`;
        if (!seen.has(key)) { seen.add(key); diag("WORKTREE_MERGE_OVERLAP", "warning", `worktree overlap '${fmtLbl(tm.get(f), f)}' / '${fmtLbl(tm.get(s), s)}'`, [f, s]); }
      }
    }
    for (const t of sorted) plannedTasks.push({ task_id: t.id, isolation_mode: t.isolation_mode, write_scope: t.write_scope, assigned_agent_id: t.assigned_agent_id ?? null, worktree_branch: t.isolation_mode === "git_worktree" ? `lokiro/task/${t.id.replace(/[^A-Za-z0-9_-]/g, "").slice(0, 8) || "task"}` : null, is_leaf: leafSet.has(t.id), requires_human_confirmation: confirmSet.has(t.id), created_by_type: t.created_by_type ?? "human", depends_on_task_ids: sortedOf(preds.get(t.id)) });
  }

  const chDecl = sm(), chParts = sm(), chTopics = new Map<string, string>();
  const regT = (n: string, t: string) => { if (!chTopics.has(n)) chTopics.set(n, t); };
  for (const id of subIds) { const d = get(id).discovery_policy; if (d.mode === "channel_scoped") for (const ch of d.allowed_channels) addSet(chDecl, ch, id); }

  const visibility_matrix: VisibilityEntry[] = subIds.map((id) => {
    const t = get(id), mode = t.discovery_policy.mode, peers = new Set<string>(), chs = new Set<string>();
    const addT = (pfx = "Task") => { const ch = `task:${id}`; regT(ch, `${pfx} '${t.title}'`); chs.add(ch); };
    const addH = (a: string, b: string) => { const h = `handoff:${a}->${b}`; regT(h, `${fmtLbl(tm.get(a), a)} -> ${fmtLbl(tm.get(b), b)}`); chs.add(h); };
    if (mode === "isolated") addT("Isolated");
    else if (mode === "up_down_only") { for (const u of preds.get(id) ?? []) if (u !== id) { peers.add(u); addH(u, id); } for (const v of adj.get(id) ?? []) if (v !== id) { peers.add(v); addH(id, v); } addT(); }
    else if (mode === "channel_scoped") { for (const p of t.discovery_policy.allowed_peer_ids) if (p !== id && inc.has(p)) peers.add(p); for (const ch of t.discovery_policy.allowed_channels) { regT(ch, `Scoped '${ch}'`); chs.add(ch); for (const m of chDecl.get(ch) ?? []) if (m !== id) peers.add(m); } }
    else if (mode === "workspace_wide") { for (const o of subIds) if (o !== id) peers.add(o); regT("workspace:run", "Workspace run"); chs.add("workspace:run"); addT(); }
    for (const ch of chs) addSet(chParts, ch, id);
    return { task_id: id, visible_peer_task_ids: sortedOf(peers), visible_channels: sortedOf(chs), discovery_mode: mode };
  });

  const channels: CompiledChannelSpec[] = Array.from(chParts.entries()).sort(([a], [b]) => S(a, b)).map(([name, ps]) => {
    const pids = sortedOf(ps);
    return { name, topic: chTopics.get(name) ?? `Channel ${name}`, participant_task_ids: pids, message_budget: pids.reduce((mx, tid) => Math.max(mx, tm.get(tid)?.discovery_policy.max_messages_per_run ?? 20), 0) || 20 };
  });
  const pinnedIds = options.include_pinned_context ? Array.from(new Set(docs.filter((d) => d.pinned).sort((a, b) => S(a.slug, b.slug) || S(a.id, b.id)).map((d) => d.id))) : [];
  const context_plan: ContextPlanEntry[] = subIds.map((id) => {
    const up = new Set<string>();
    for (const e of edges) if (e.from_task_id === id && (inc.has(e.to_task_id) || tm.get(e.to_task_id)?.status === "done")) up.add(e.to_task_id);
    for (const cid of children.get(id) ?? []) if (inc.has(cid) || tm.get(cid)?.status === "done") up.add(cid);
    return { task_id: id, doc_ids: selectDocs(docs, get(id)), pinned_doc_ids: [...pinnedIds], upstream_handoff_task_ids: sortedOf(up) };
  });

  const rawHash = JSON.stringify([sortedEntries, subIds, plannedTasks.map((pt) => [pt.task_id, pt.depends_on_task_ids])]);
  let h = 2166136261;
  for (let i = 0; i < rawHash.length; i++) { h ^= rawHash.charCodeAt(i); h = Math.imul(h, 16777619); }
  return {
    plan_hash: `sha256:${(h >>> 0).toString(16).padStart(8, "0")}demo9a4e7c21b0f3`, workspace_id: workspaceId,
    entry_task_ids: sortedEntries, included_task_ids: subIds, execution_order: "bottom_up",
    leaf_task_ids: leafIds, human_confirm_task_ids: confirmIds, tasks: plannedTasks,
    channels, visibility_matrix, context_plan, diagnostics, has_errors: hasErrors, compiled_at: new Date().toISOString(),
  };
}
