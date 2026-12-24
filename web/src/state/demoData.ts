import type {
  AgentInfo, ApprovalRequest, AuditEvent, CompileOptions, CompiledChannelSpec, CompiledPlan, CompilerDiagnostic, ConnectorsStatusResponse, ContextPatchProposal, ContextPlanEntry,
  DiscussionChannel, DiscussionMessage, FileLease, LlmUsageRecord, MasterContextDoc, MasterContextRevision, PlannedTask, RunStep, TaskEdge, TaskNode, TodoItemWithWorkspace, VisibilityEntry, WorkflowRun, Workspace,
} from "../types";
import { buildTodoWorkspaceBinding } from "../utils/todoWorkspace";
import { defaultContextWindow, estimateUsageCost } from "../utils/dashboardAggregator";
import { DEFAULT_PROVIDER_PRESETS } from "../utils/modelPresets";

export interface DemoWorkspaceSlice {
  tasks: TaskNode[];
  edges: TaskEdge[];
  docs: MasterContextDoc[];
  revisions: Record<string, MasterContextRevision[]>;
  proposals: ContextPatchProposal[];
  runs: WorkflowRun[];
  runSteps: Record<string, RunStep[]>;
  agents: AgentInfo[];
  leases: FileLease[];
  channels: DiscussionChannel[];
  messages: Record<string, DiscussionMessage[]>;
  approvals: ApprovalRequest[];
  auditEvents: AuditEvent[];
  usageRecords: LlmUsageRecord[];
}

export interface DemoSnapshot {
  workspaces: Workspace[];
  tasks: TaskNode[];
  edges: TaskEdge[];
  docs: MasterContextDoc[];
  revisions: Record<string, MasterContextRevision[]>;
  proposals: ContextPatchProposal[];
  runs: WorkflowRun[];
  runSteps: Record<string, RunStep[]>;
  agents: AgentInfo[];
  leases: FileLease[];
  channels: DiscussionChannel[];
  messages: Record<string, DiscussionMessage[]>;
  approvals: ApprovalRequest[];
  auditEvents: AuditEvent[];
  connectors: ConnectorsStatusResponse;
  usageRecords: LlmUsageRecord[];
  workspaceSlices: Record<string, DemoWorkspaceSlice>;
  todos: TodoItemWithWorkspace[];
}

const now = Date.now();
const iso = (offsetSec: number) => new Date(now + offsetSec * 1000).toISOString();

export function makeUsageRecord(
  workspace_id: string,
  [id, run_id, task_id, agent_id, provider, transport, model, phase, input_tokens, cache_read_tokens, cache_write_tokens, output_tokens, thinking_tokens, duration_ms, ttft_ms, tool_calls_count, cost_usd, cache_savings_usd, offsetSec, estimated = false]:
    [string, string | null, string | null, string | null, LlmUsageRecord["provider"], LlmUsageRecord["transport"], string, string, number, number, number, number, number, number, number, number, number | null, number | null, number, boolean?]
): LlmUsageRecord {
  const totalIn = input_tokens + cache_read_tokens + cache_write_tokens;
  return {
    id, workspace_id, run_id, task_id, step_id: null, agent_id, provider, transport, model, phase, input_tokens, cache_read_tokens, cache_write_tokens, output_tokens, thinking_tokens,
    context_window: defaultContextWindow(model), context_used_tokens: totalIn + output_tokens, ttft_ms, streaming_ms: Math.round(duration_ms * 0.78), duration_ms, tool_calls_count,
    tool_exec_ms: Math.round(duration_ms * 0.14), cost_usd, cache_savings_usd, estimated, metadata: {}, created_at: new Date(Date.now() + offsetSec * 1000).toISOString(),
  };
}

const mkAudit = (
  ws: string,
  [seq, id, run_id, event_type, actor, offsetSec, payload, task_id = null, agent_id = null]: [number, string, string | null, string, string, number, Record<string, unknown>, (string | null)?, (string | null)?]
): AuditEvent => ({ seq, id, workspace_id: ws, run_id, task_id, agent_id, event_type, actor, payload, created_at: iso(offsetSec) });

type TaskTuple = [
  string, string, string, TaskNode["status"], number, TaskNode["isolation_mode"], TaskNode["approval_policy"], TaskNode["discovery_policy"]["mode"], string[], number, boolean, string[], string[], string[],
  string | null, TaskNode["preferred_provider"], number, number, number, Record<string, unknown>, number, number,
  TaskNode["created_by_type"]?, string?, (string | null)? ];
const mkTasks = (ws: string, rows: TaskTuple[]): TaskNode[] => rows.map(([id, title, description, status, priority, isolation_mode, approval_policy, dMode, dChans, dMax, dDirect, write_scope, read_scope, context_doc_ids, assigned_agent_id, preferred_provider, position_x, position_y, version, metadata, cOff, uOff, created_by_type, created_by_id, parent_task_id]) => ({
  id, workspace_id: ws, title, description, status, priority, isolation_mode, approval_policy, discovery_policy: { mode: dMode, allowed_peer_ids: [], allowed_channels: dChans, max_messages_per_run: dMax, allow_direct_peer_messaging: dDirect },
  write_scope, read_scope, context_doc_ids, assigned_agent_id, preferred_provider, ...(created_by_type ? { created_by_type } : {}), ...(created_by_id ? { created_by_id } : {}),
  ...(parent_task_id !== undefined ? { parent_task_id } : {}), kanban_column: status, position_x, position_y, version, metadata, created_at: iso(cOff), updated_at: iso(uOff),
}));

export function createDemoSnapshot(): DemoSnapshot {
  const wsId = "ws-lokiro-demo";
  const ws2Id = "ws-atlas-payments";

  const workspaces: Workspace[] = [
    { id: wsId, name: "lokiro-core-workspace", root_path: "D:/workspace/lokiro", description: "Multi-agent collaborative working space (Rust + rmcp + Axum + SQLite WAL + React DAG Console)", default_isolation: "git_worktree", default_run_mode: "default", default_execution_mode: "sequential_single_window", created_at: iso(-7200), updated_at: iso(-120) },
    { id: ws2Id, name: "atlas-payments", root_path: "D:/workspace/atlas-payments", description: "Payments settlement microservice & checkout SDK isolated in its own working directory", default_isolation: "git_worktree", default_run_mode: "default", default_execution_mode: "sequential_single_window", created_at: iso(-5400), updated_at: iso(-60) },
  ];

  const docs: MasterContextDoc[] = [
    { id: "doc-arch-invariants", workspace_id: wsId, slug: "architecture-invariants", title: "Architecture & Compliance Invariants", content: "# Lokiro Core Invariants\n\n1. All agent writes must declare `write_scope` globs or execute inside `.lokiro/worktrees/<run>/<task>`.\n2. Agents MUST NOT overwrite Master Context directly; propose diffs via `context_propose_patch`.\n3. Never read, extract, or proxy IDE/CLI OAuth tokens. Use official MCP / CLI / BYO API transports.\n4. Direct API adapters (`CodexApiAdapter`) must enforce `< 16` concurrent calls via Tokio Semaphore.", version: 3, pinned: true, tags: ["architecture", "security", "compliance"], updated_by: "human_director", created_at: iso(-7000), updated_at: iso(-1800) },
    { id: "doc-api-contracts", workspace_id: wsId, slug: "api-contracts", title: "REST, MCP & WebSocket Contracts", content: "# Control Plane Contracts\n\n- MCP Streamable HTTP endpoint: `/mcp` (`rmcp 3.12`)\n- REST API namespace: `/api/v1/*`\n- Audit WebSocket: `/ws/events?workspace_id=<id>&after_seq=<n>`\n- All task mutations require optimistic `expected_version`.", version: 2, pinned: false, tags: ["api", "mcp", "backend"], updated_by: "agent:arch-reviewer", created_at: iso(-6400), updated_at: iso(-900) },
    { id: "doc-ui-guidelines", workspace_id: wsId, slug: "ui-control-plane-spec", title: "Web Console Design Spec", content: "# Web Console UX\n\n- Dual Kanban + hierarchical TaskTreeView DAG workbench with 1:1 Rust DTO parity.\n- Every task card/node provides a direct 'Compile & Run from Here' action.\n- `[HUMAN DIRECTOR]` messages bypass agent budgets across all channels.", version: 1, pinned: false, tags: ["frontend", "web", "dag"], updated_by: "human_director", created_at: iso(-5000), updated_at: iso(-5000) },
  ];

  const revisions: Record<string, MasterContextRevision[]> = {
    "doc-arch-invariants": [
      { id: "rev-arch-1", doc_id: "doc-arch-invariants", workspace_id: wsId, version: 1, content: "# Lokiro Core Invariants\n\n1. All agent writes must declare `write_scope` globs.", summary: "Initial architecture invariants", author: "human_director", created_at: iso(-7000) },
      { id: "rev-arch-2", doc_id: "doc-arch-invariants", workspace_id: wsId, version: 2, content: "# Lokiro Core Invariants\n\n1. All agent writes must declare `write_scope` globs or execute inside `.lokiro/worktrees/<run>/<task>`.\n2. Agents MUST NOT overwrite Master Context directly; propose diffs via `context_propose_patch`.", summary: "Added Git worktree isolation and patch governance rule", author: "human_director", created_at: iso(-4200) },
      { id: "rev-arch-3", doc_id: "doc-arch-invariants", workspace_id: wsId, version: 3, content: docs[0].content, summary: "Added ToS compliance & <16 semaphore concurrency invariant", author: "human_director", created_at: iso(-1800) },
    ],
    "doc-api-contracts": [
      { id: "rev-api-1", doc_id: "doc-api-contracts", workspace_id: wsId, version: 1, content: "# Control Plane Contracts\n\n- MCP Streamable HTTP endpoint: `/mcp`", summary: "Initial MCP contract", author: "human_director", created_at: iso(-6400) },
      { id: "rev-api-2", doc_id: "doc-api-contracts", workspace_id: wsId, version: 2, content: docs[1].content, summary: "Documented optimistic expected_version requirement", author: "agent:arch-reviewer", created_at: iso(-900) },
    ],
  };

  const proposals: ContextPatchProposal[] = [
    { id: "prop-1", workspace_id: wsId, doc_id: "doc-api-contracts", base_version: 2, proposed_content: "# Control Plane Contracts\n\n- MCP Streamable HTTP endpoint: `/mcp` (`rmcp 3.12`)\n- REST API namespace: `/api/v1/*`\n- Audit WebSocket: `/ws/events?workspace_id=<id>&after_seq=<n>`\n- All task mutations require optimistic `expected_version`.\n- Workflow runs support `dispatch_mock_agents: true` for deterministic CI & live console demos.", diff_summary: "Document dispatch_mock_agents option on POST /api/v1/workspaces/:id/runs", rationale: "Keeps REST contract doc synchronized with the one-click mock run launcher.", proposer_agent_id: "agent-codex-app", task_id: "t-server-api", status: "pending", created_at: iso(-300) },
  ];

  const tasks = mkTasks(wsId, [
    ["t-core-dto", "Core DTOs & DAG Compiler", "Freeze shared models and implement deterministic Bottom-Up DAG compiler with cycle extraction.", "done", 10, "shared_lock", "none", "up_down_only", [], 20, false, ["crates/lokiro-core/**"], ["docs/specs/**"], ["doc-arch-invariants"], "agent-antigravity", "antigravity", 60, 160, 4, { acceptance_criteria: "All compiler tests pass including cycle path & scope conflict checks.", role_tag: "rust-architect", runtime_hint: "antigravity-mcp" }, -5400, -2400],
    ["t-sqlite-store", "SQLite WAL Store & Leases", "Implement 14-table migrations, atomic task claim transaction, and audit event broadcaster.", "ready", 9, "git_worktree", "none", "channel_scoped", ["group:core-infra"], 20, true, ["crates/lokiro-store/**"], ["crates/lokiro-core/**"], ["doc-arch-invariants", "doc-api-contracts"], null, "codex", 370, 60, 2, { acceptance_criteria: "Concurrent claim_task_atomic race test passes with 1 winner.", role_tag: "storage-engineer", runtime_hint: "codex-app-server" }, -4800, -1500],
    ["t-runtime-adapters", "Worktree & Compliant Adapters", "Implement GitWorktreeManager, CodexAppServer JSON-RPC approval bridge, and Antigravity connector.", "running", 8, "git_worktree", "on_complete", "channel_scoped", ["group:core-infra"], 25, true, ["crates/lokiro-runtime/**"], ["crates/lokiro-core/**"], ["doc-arch-invariants"], "agent-codex-app", "codex", 370, 260, 3, { acceptance_criteria: "Real git init worktree edit -> diff capture -> merge test passes.", role_tag: "runtime-engineer", runtime_hint: "codex-app-server", single_window_conversation_id: "conv-sw-demo-01", dialogue_clarification_rounds: 1 }, -4500, -400],
    ["t-mcp-tools", "rmcp 3.12 MCP Server Tools", "Expose 17 MCP tools and 3 lokiro:// resources over Streamable HTTP and stdio. Preserve single-window conversation_id across sequential handoffs and surface structured dialogue clarification notes.", "ready", 7, "shared_lock", "on_context_write", "up_down_only", [], 15, false, ["crates/lokiro-mcp/**", "crates/lokiro-server/src/mcp_mount.rs"], ["crates/lokiro-store/**"], ["doc-api-contracts"], null, "antigravity", 700, 60, 1, {
      acceptance_criteria: "All 17 MCP tools enforce bounded discovery and lease checks.",
      role_tag: "mcp-engineer",
      runtime_hint: "antigravity-mcp",
      single_window_conversation_id: "conv-sw-demo-01",
      original_description: "Expose 17 MCP tools and 3 lokiro:// resources over Streamable HTTP and stdio.",
      incremental_dialogue_notes: [
        {
          id: "note-demo-1",
          source_task_id: "t-runtime-adapters",
          source_task_title: "Worktree & Compliant Adapters",
          target_task_id: "t-mcp-tools",
          conversation_id: "conv-sw-demo-01",
          content: "Runtime adapter now returns structured waiting_for_user clarification prompts without probing undocumented endpoints; MCP tool responses should preserve conversation_id.",
          reason: "Propagate single-window resume contract discovered during runtime adapter implementation.",
          created_at: iso(-170),
          actor: "system:dialogue_triage",
        },
      ],
      dialogue_adjustments: [
        {
          id: "adj-demo-1",
          source_task_id: "t-runtime-adapters",
          source_task_title: "Worktree & Compliant Adapters",
          target_task_id: "t-mcp-tools",
          conversation_id: "conv-sw-demo-01",
          previous_description: "Expose 17 MCP tools and 3 lokiro:// resources over Streamable HTTP and stdio.",
          adjusted_description: "Expose 17 MCP tools and 3 lokiro:// resources over Streamable HTTP and stdio. Preserve single-window conversation_id across sequential handoffs and surface structured dialogue clarification notes.",
          reason: "Upstream model clarified that single-window session continuity requires passing conversation_id through handoff metadata.",
          created_at: iso(-165),
          actor: "system:dialogue_triage",
        },
      ],
    }, -4000, -1000],
    ["t-server-api", "Axum Control Plane & WS Stream", "Build /api/v1/* endpoints, /ws/events catchup stream, and static console serving.", "in_review", 7, "shared_lock", "on_complete", "channel_scoped", ["group:backend-api"], 20, true, ["crates/lokiro-server/**"], ["crates/lokiro-core/**", "crates/lokiro-store/**"], ["doc-api-contracts"], "agent-codex-app", "codex", 700, 260, 5, { acceptance_criteria: "WebSocket stream delivers after_seq catchup without gaps.", role_tag: "api-engineer", runtime_hint: "codex-app-server", group_id: "backend-api", allowed_roles: ["mcp-engineer", "security-reviewer"] }, -3600, -200],
    ["t-e2e-audit", "Security & E2E Smoke Audit", "Verify ToS compliance, zero leaked OAuth tokens, and full E2E mock workflow execution.", "backlog", 5, "read_only", "always", "workspace_wide", ["workspace:run"], 10, false, [], ["crates/**", "web/**"], ["doc-arch-invariants", "doc-ui-guidelines"], null, "gemini", 1020, 160, 1, { acceptance_criteria: "Zero compliance violations; E2E smoke test green.", role_tag: "security-reviewer", runtime_hint: "gemini-api" }, -3000, -3000],
  ]);

  const edges: TaskEdge[] = [
    { id: "e-1", workspace_id: wsId, from_task_id: "t-core-dto", to_task_id: "t-sqlite-store", kind: "hard_dependency", condition: null, created_at: iso(-5000) }, { id: "e-2", workspace_id: wsId, from_task_id: "t-core-dto", to_task_id: "t-runtime-adapters", kind: "hard_dependency", condition: null, created_at: iso(-5000) },
    { id: "e-3", workspace_id: wsId, from_task_id: "t-sqlite-store", to_task_id: "t-mcp-tools", kind: "artifact_handoff", condition: "migrations + store traits ready", created_at: iso(-4500) },
    { id: "e-4", workspace_id: wsId, from_task_id: "t-runtime-adapters", to_task_id: "t-server-api", kind: "artifact_handoff", condition: "RuntimeAdapter traits ready", created_at: iso(-4400) },
    { id: "e-5", workspace_id: wsId, from_task_id: "t-sqlite-store", to_task_id: "t-server-api", kind: "soft_context", condition: null, created_at: iso(-4300) }, { id: "e-6", workspace_id: wsId, from_task_id: "t-mcp-tools", to_task_id: "t-e2e-audit", kind: "hard_dependency", condition: null, created_at: iso(-4000) },
    { id: "e-7", workspace_id: wsId, from_task_id: "t-server-api", to_task_id: "t-e2e-audit", kind: "hard_dependency", condition: null, created_at: iso(-4000) },
  ];

  const initialPlan = compilePlanLocally(wsId, tasks, edges, docs, { entry_task_ids: ["t-sqlite-store", "t-runtime-adapters"], include_pinned_context: true });
  const historyPlan = compilePlanLocally(wsId, [tasks[0]], [], docs, { entry_task_ids: ["t-core-dto"], include_pinned_context: true });

  const runId = "run-demo-01";
  const historyRunId = "run-demo-00";
  const runs: WorkflowRun[] = [
    { id: runId, workspace_id: wsId, plan_hash: initialPlan.plan_hash, compiled_plan: initialPlan, status: "running", run_mode: "default", execution_mode: "sequential_single_window", single_window_conversation_id: "conv-sw-demo-01", triggered_by: "human_director", started_at: iso(-600), finished_at: null, created_at: iso(-610) },
    { id: historyRunId, workspace_id: wsId, plan_hash: historyPlan.plan_hash, compiled_plan: historyPlan, status: "completed", run_mode: "default", execution_mode: "sequential_single_window", triggered_by: "human_director", started_at: iso(-5350), finished_at: iso(-2400), created_at: iso(-5380) },
  ];

  const runSteps: Record<string, RunStep[]> = {
    [historyRunId]: [{ id: "step-hist-1", run_id: historyRunId, task_id: "t-core-dto", agent_id: "agent-antigravity", status: "done", provider: "antigravity", transport: "antigravity_conversation", requested_model: "gemini-4-hydrogen-high", effective_model: "pro", actual_model: "gemini-2.5-pro", fallback_from: "gemini-4-hydrogen-high", fallback_used: true, fallback_reason: "Requested model unavailable in ConversationService; fell back to pro tier", diff_summary: "crates/lokiro-core/src/compiler.rs | 184 +++", handoff_summary: "Core DTOs & DAG compiler completed with full unit test coverage.", started_at: iso(-5340), finished_at: iso(-2400) }],
    [runId]: [
      { id: "step-1", run_id: runId, task_id: "t-sqlite-store", agent_id: null, status: "ready", worktree_path: ".lokiro/worktrees/run-demo/t-sqlite" },
      { id: "step-2", run_id: runId, task_id: "t-runtime-adapters", agent_id: "agent-codex-app", status: "running", worktree_path: ".lokiro/worktrees/run-demo/t-runtim", started_at: iso(-400) },
      { id: "step-3", run_id: runId, task_id: "t-mcp-tools", status: "backlog" },
      { id: "step-4", run_id: runId, task_id: "t-server-api", agent_id: "agent-codex-app", status: "in_review", diff_summary: "crates/lokiro-server/src/routes.rs | 214 +++", handoff_summary: "REST routes & WebSocket /ws/events catchup implemented; awaiting approval." },
      { id: "step-5", run_id: runId, task_id: "t-e2e-audit", status: "backlog" },
    ],
  };

  const agents: AgentInfo[] = [
    { id: "agent-antigravity", workspace_id: wsId, name: "antigravity-ide-session", provider: "antigravity", transport: "mcp_streamable_http", status: "idle", capabilities: ["rust-architect", "mcp-engineer", "frontend"], current_task_id: null, last_heartbeat_at: iso(-12), metadata: { client: "Antigravity IDE", mcp_version: "2025-03-26" }, registered_at: iso(-3600) },
    { id: "agent-codex-app", workspace_id: wsId, name: "codex-app-server-1", provider: "codex", transport: "codex_app_server", status: "busy", capabilities: ["runtime-engineer", "storage-engineer", "api-engineer"], current_task_id: "t-runtime-adapters", last_heartbeat_at: iso(-5), metadata: { sandbox: "workspace-write", thread_id: "thr_91f2" }, registered_at: iso(-1800) },
    { id: "agent-gemini-audit", workspace_id: wsId, name: "gemini-security-auditor", provider: "gemini", transport: "gemini_api", status: "idle", capabilities: ["security-reviewer", "read-only-audit"], current_task_id: null, last_heartbeat_at: iso(-45), metadata: { model: "gemini-2.5-pro" }, registered_at: iso(-1200) },
  ];

  const leases: FileLease[] = [{ id: "lease-1", workspace_id: wsId, run_id: runId, task_id: "t-server-api", agent_id: "agent-codex-app", glob_pattern: "crates/lokiro-server/**", exclusive: true, acquired_at: iso(-350), expires_at: iso(250) }];

  const channels: DiscussionChannel[] = [
    { id: "ch-core-infra", workspace_id: wsId, run_id: runId, name: "group:core-infra", topic: "Core infra coordination: SQLite WAL Store & Runtime Adapters", participant_task_ids: ["t-sqlite-store", "t-runtime-adapters"], message_budget: 20, created_at: iso(-600) },
    { id: "ch-handoff-api", workspace_id: wsId, run_id: runId, name: "handoff:t-mcp-tools->t-server-api", topic: "Contract sync between rmcp mount & Axum router", participant_task_ids: ["t-mcp-tools", "t-server-api"], message_budget: 12, created_at: iso(-450) },
  ];

  const messages: Record<string, DiscussionMessage[]> = {
    "ch-core-infra": [
      { id: "msg-1", channel_id: "ch-core-infra", workspace_id: wsId, sender_id: "agent-codex-app", sender_name: "codex-app-server-1", sender_type: "agent", task_id: "t-runtime-adapters", content: "Executing inside .lokiro/worktrees/run-demo/t-runtim. Will emit AdapterEvent::OutputDelta and forward commandExecution approvals to HITL queue.", created_at: iso(-380) },
      { id: "msg-2", channel_id: "ch-core-infra", workspace_id: wsId, sender_id: "human_director", sender_name: "Human Director", sender_type: "human_director", content: "Keep CodexAppServer JSON-RPC approval payloads explicit with cwd and command array so the Approvals Queue renders them cleanly.", created_at: iso(-290) },
      { id: "msg-3", channel_id: "ch-core-infra", workspace_id: wsId, sender_id: "agent-codex-app", sender_name: "codex-app-server-1", sender_type: "agent", task_id: "t-runtime-adapters", content: "Acknowledged. Included command, cwd, and sandbox_policy in ApprovalKind::CommandExecution payload.", reply_to_id: "msg-2", created_at: iso(-240) },
    ],
    "ch-handoff-api": [{ id: "msg-4", channel_id: "ch-handoff-api", workspace_id: wsId, sender_id: "agent-antigravity", sender_name: "antigravity-ide-session", sender_type: "agent", task_id: "t-mcp-tools", content: "StreamableHttpService mounts cleanly on /mcp via nest_service without touching /api/v1.", created_at: iso(-210) }],
  };

  const approvals: ApprovalRequest[] = [
    { id: "app-cmd-1", workspace_id: wsId, run_id: runId, task_id: "t-runtime-adapters", agent_id: "agent-codex-app", kind: "command_execution", title: "Codex App-Server: Run git worktree integration test", description: "codex app-server requested approval for item/commandExecution/requestApproval inside worktree.", payload: { rpc_id: 99, method: "item/commandExecution/requestApproval", command: ["cargo", "test", "-p", "lokiro-runtime", "--", "worktree"], cwd: "D:/workspace/lokiro/.lokiro/worktrees/run-demo/t-runtim", reason: "Verify real temp git repository worktree create, edit, diff, and cleanup." }, status: "pending", created_at: iso(-120) },
    { id: "app-patch-1", workspace_id: wsId, run_id: runId, task_id: "t-server-api", agent_id: "agent-codex-app", kind: "context_patch", title: "Patch Master Context: api-contracts (v2 -> v3)", description: "Document dispatch_mock_agents option on POST /api/v1/workspaces/:id/runs", payload: { proposal_id: "prop-1", doc_id: "doc-api-contracts", base_version: 2, diff_summary: "Add dispatch_mock_agents field documentation" }, status: "pending", created_at: iso(-295) },
    { id: "app-handoff-1", workspace_id: wsId, run_id: runId, task_id: "t-server-api", agent_id: "agent-codex-app", kind: "task_completion", title: "Handoff Review: Axum Control Plane & WS Stream", description: "Task policy is OnComplete. Review diff summary before unlocking downstream audit task.", payload: { diff_summary: "crates/lokiro-server/src/routes.rs | 214 +++\ncrates/lokiro-server/src/ws.rs | 98 +++", handoff_summary: "Implemented all /api/v1/* endpoints and /ws/events catchup broadcaster.", worktree_branch: "lokiro/run-demo/t-server" }, status: "pending", created_at: iso(-90) },
    { id: "app-dialogue-1", workspace_id: wsId, run_id: runId, task_id: "t-runtime-adapters", agent_id: "agent-codex-app", kind: "custom", title: "Single-Window Clarification Needed: Worktree & Compliant Adapters", description: "Model asked for confirmation on timeout policy and retry budget before resuming the shared conversation window.", payload: { source: "dialogue_triage", event_type: "dialogue.escalated", dialogue_escalated: true, single_window_conversation_id: "conv-sw-demo-01", clarification_round: 1, context_summary: "Sequential single-window execution paused on t-runtime-adapters after Codex App-Server asked two policy questions affecting downstream MCP timeout handling.", reason: "Policy decision requires Human Director confirmation rather than autonomous assumption.", questions: ["Should single-window clarification timeout default to 300s or inherit the step heartbeat timeout?", "When a user switches a running sequential workflow to parallel, should in-flight steps finish first?"], suggested_reply: "1) Inherit step heartbeat timeout with a 300s floor; 2) Let the active in-flight step finish cleanly before dispatching queued tasks in parallel." }, status: "pending", created_at: iso(-60) },
  ];

  const auditEvents: AuditEvent[] = ([
    [1, "evt-hist-1", historyRunId, "orchestrator.step_dispatched", "system", -5340, { provider: "antigravity", transport: "antigravity_conversation", model: "gemini-4-hydrogen-high", requested_model: "gemini-4-hydrogen-high", effort: "high", agent_id: "agent-antigravity" }, "t-core-dto", "agent-antigravity"],
    [2, "evt-hist-2", historyRunId, "task.progress", "agent:agent-antigravity", -5330, { percent: 30, message: "Started Antigravity conversation conv-agy-9f1a2b with model pro (fallback from gemini-4-hydrogen-high) (Lokiro: Core DTOs & DAG Compiler)", requested_model: "gemini-4-hydrogen-high", effective_model: "pro", fallback_from: "gemini-4-hydrogen-high", fallback_used: true, fallback_reason: "Requested model unavailable in ConversationService; fell back to pro tier" }, "t-core-dto", "agent-antigravity"],
    [3, "evt-hist-3", historyRunId, "task.conversation_state", "agent:agent-antigravity", -2410, { phase: "executing", conversation_id: "conv-agy-9f1a2b", provider: "antigravity", model: "pro", requested_model: "gemini-4-hydrogen-high", effective_model: "pro", actual_model: "gemini-2.5-pro", fallback_from: "gemini-4-hydrogen-high", fallback_used: true, fallback_reason: "Requested model unavailable in ConversationService; fell back to pro tier", run_state: "RUN_STATE_IDLE", summary: "Core DTOs & DAG compiler completed and verified." }, "t-core-dto", "agent-antigravity"],
    [4, "evt-hist-4", historyRunId, "run.step_completed", "agent:agent-antigravity", -2400, { task_status: "done", actual_model: "gemini-2.5-pro", effective_model: "pro", requested_model: "gemini-4-hydrogen-high", fallback_from: "gemini-4-hydrogen-high", fallback_used: true, handoff_summary: "Core DTOs & DAG compiler completed with full unit test coverage." }, "t-core-dto", "agent-antigravity"],
    [5, "evt-1", runId, "run.compiled", "human_director", -610, { plan_hash: initialPlan.plan_hash, tasks: initialPlan.tasks.length }],
    [6, "evt-2", runId, "run.started", "human_director", -600, { entry_task_ids: ["t-sqlite-store", "t-runtime-adapters"], run_mode: "default", execution_mode: "sequential_single_window", single_window_conversation_id: "conv-sw-demo-01" }],
    [7, "evt-4", runId, "worktree.created", "agent:agent-codex-app", -420, { branch: "lokiro/run-demo/t-runtim", path: ".lokiro/worktrees/run-demo/t-runtim" }, "t-runtime-adapters", "agent-codex-app"],
    [8, "evt-5", runId, "orchestrator.step_dispatched", "system", -410, { provider: "codex", transport: "codex_app_server", model: "codex/gpt-6.2-sol", requested_model: "codex/gpt-6.2-sol", effort: "high", agent_id: "agent-codex-app", execution_mode: "sequential_single_window", conversation_id: "conv-sw-demo-01", single_window_conversation_id: "conv-sw-demo-01", shared_conversation: true }, "t-runtime-adapters", "agent-codex-app"],
    [9, "evt-5b", runId, "task.claimed", "agent:agent-codex-app", -400, { task_id: "t-runtime-adapters", status: "claimed" }, "t-runtime-adapters", "agent-codex-app"],
    [10, "evt-6", runId, "discussion.message_posted", "agent:agent-codex-app", -380, { channel: "group:core-infra", message_id: "msg-1" }, "t-runtime-adapters", "agent-codex-app"],
    [11, "evt-7", runId, "lease.acquired", "agent:agent-codex-app", -350, { lease_id: "lease-1", glob_pattern: "crates/lokiro-server/**", exclusive: true }, "t-server-api", "agent-codex-app"],
    [12, "evt-8", runId, "context.patch_proposed", "agent:agent-codex-app", -300, { proposal_id: "prop-1", doc_id: "doc-api-contracts", base_version: 2 }, "t-server-api", "agent-codex-app"],
    [13, "evt-9", runId, "discussion.message_posted", "human_director", -290, { channel: "group:core-infra", sender_type: "human_director", message_id: "msg-2" }],
    [14, "evt-10", runId, "task.progress", "agent:agent-codex-app", -180, { percent: 65, message: "CodexAppServer JSON-RPC bridge & WorktreeManager implemented" }, "t-runtime-adapters", "agent-codex-app"],
    [15, "evt-11", runId, "approval.requested", "agent:agent-codex-app", -120, { approval_id: "app-cmd-1", kind: "command_execution", title: "Run git worktree integration test" }, "t-runtime-adapters", "agent-codex-app"],
    [16, "evt-12", runId, "dialogue.triage_evaluated", "system:dialogue_triage", -175, { action: "append_context", conversation_id: "conv-sw-demo-01", single_window_conversation_id: "conv-sw-demo-01", source_task_id: "t-runtime-adapters", target_task_id: "t-mcp-tools", reason: "Model surfaced single-window resume details needed by downstream MCP task." }, "t-runtime-adapters", "agent-codex-app"],
    [17, "evt-13", runId, "dialogue.context_appended", "system:dialogue_triage", -170, { conversation_id: "conv-sw-demo-01", single_window_conversation_id: "conv-sw-demo-01", source_task_id: "t-runtime-adapters", source_task_title: "Worktree & Compliant Adapters", target_task_id: "t-mcp-tools", note: "Runtime adapter now returns structured waiting_for_user clarification prompts without probing undocumented endpoints; MCP tool responses should preserve conversation_id.", reason: "Propagate single-window resume contract discovered during runtime adapter implementation." }, "t-mcp-tools", "agent-codex-app"],
    [18, "evt-14", runId, "dialogue.task_adjusted", "system:dialogue_triage", -165, { conversation_id: "conv-sw-demo-01", single_window_conversation_id: "conv-sw-demo-01", source_task_id: "t-runtime-adapters", source_task_title: "Worktree & Compliant Adapters", target_task_id: "t-mcp-tools", previous_description: "Expose 17 MCP tools and 3 lokiro:// resources over Streamable HTTP and stdio.", adjusted_description: "Expose 17 MCP tools and 3 lokiro:// resources over Streamable HTTP and stdio. Preserve single-window conversation_id across sequential handoffs and surface structured dialogue clarification notes.", reason: "Upstream model clarified that single-window session continuity requires passing conversation_id through handoff metadata." }, "t-mcp-tools", "agent-codex-app"],
    [19, "evt-15", runId, "dialogue.escalated", "system:dialogue_triage", -60, { approval_id: "app-dialogue-1", conversation_id: "conv-sw-demo-01", single_window_conversation_id: "conv-sw-demo-01", reason: "Policy decision requires Human Director confirmation rather than autonomous assumption.", summary: "Sequential single-window execution paused on t-runtime-adapters after Codex App-Server asked two policy questions.", questions: ["Should single-window clarification timeout default to 300s or inherit the step heartbeat timeout?", "When a user switches a running sequential workflow to parallel, should in-flight steps finish first?"], clarification_round: 1 }, "t-runtime-adapters", "agent-codex-app"],
  ] as Parameters<typeof mkAudit>[1][]).map(r => mkAudit(wsId, r));

  const connectors: ConnectorsStatusResponse = {
    mcp_http_url: "http://127.0.0.1:8787/mcp", antigravity_config_path: ".agents/mcp_config.json", antigravity_configured: false, antigravity_config_json: JSON.stringify({ mcpServers: { lokiro: { serverUrl: "http://127.0.0.1:8787/mcp" }, }, }, null, 2), codex_mcp_add_command: "codex mcp add lokiro --url http://127.0.0.1:8787/mcp",
    runtimes: [{ name: "git", available: true, version: "git version 2.47.1", path: "git" }, { name: "codex", available: true, version: "codex-cli 0.x", path: "codex" }, { name: "agy", available: true, version: "agy-cli", path: "agy" }], env_keys: { OPENAI_API_KEY: false, GEMINI_API_KEY: false },
    profiles: [
      { id: "prof-agy-neon", workspace_id: wsId, name: "Antigravity Architect (High)", provider: "antigravity", transport: "mcp_streamable_http", model: "gemini-4-neon-high", effort: "high", roles: ["architect", "reviewer"], mcp_server_name: "lokiro", custom_mcp_url: null, extra_config: {}, enabled: true, created_at: iso(-3600), updated_at: iso(-3600) },
      { id: "prof-codex-sol", workspace_id: wsId, name: "Codex Sol Implementer", provider: "codex", transport: "codex_app_server", model: "codex/gpt-6.2-sol", effort: "high", roles: ["backend", "tests"], mcp_server_name: "lokiro", custom_mcp_url: null, extra_config: {}, enabled: true, created_at: iso(-1800), updated_at: iso(-1800) },
    ],
    provider_presets: DEFAULT_PROVIDER_PRESETS,
  };

  type UsageTuple = [string, string | null, string | null, string | null, LlmUsageRecord["provider"], LlmUsageRecord["transport"], string, string, number, number, number, number, number, number, number, number, number, number, number, boolean?];
  const makeUsage = ([id, run_id, task_id, agent_id, provider, transport, model, phase, input_tokens, cache_read_tokens, cache_write_tokens, output_tokens, thinking_tokens, ttft_ms, streaming_ms, duration_ms, tool_calls_count, tool_exec_ms, offsetSec, estimated = false]: UsageTuple): LlmUsageRecord => {
    const { costUsd, savingsUsd } = estimateUsageCost(model, input_tokens, cache_read_tokens, cache_write_tokens, output_tokens);
    const totalIn = input_tokens + cache_read_tokens + cache_write_tokens;
    return { id, workspace_id: wsId, run_id, task_id, step_id: null, agent_id, provider, transport, model, phase, input_tokens, cache_read_tokens, cache_write_tokens, output_tokens, thinking_tokens, context_window: defaultContextWindow(model), context_used_tokens: totalIn + output_tokens, ttft_ms, streaming_ms, duration_ms, tool_calls_count, tool_exec_ms, cost_usd: costUsd, cache_savings_usd: savingsUsd, estimated, metadata: {}, created_at: iso(offsetSec) };
  };

  const day = 86400;
  const usageRecords: LlmUsageRecord[] = [

    makeUsage(["use-01", runId, "t-runtime-adapters", "agent-codex-app", "codex", "codex_app_server", "codex/gpt-6.2-sol", "executing", 4200, 28400, 1800, 3420, 1180, 580, 14200, 18900, 6, 4120, -180]),
    makeUsage(["use-02", runId, "t-server-api", "agent-codex-app", "codex", "codex_app_server", "codex/gpt-6.2-sol", "executing", 2650, 34800, 900, 2890, 840, 490, 11800, 15200, 5, 2910, -340]),
    makeUsage(["use-03", runId, "t-mcp-tools", "agent-antigravity", "antigravity", "antigravity_conversation", "gemini-4-neon", "executing", 3100, 41200, 2200, 4150, 1620, 420, 15600, 19400, 7, 3380, -510]),
    makeUsage(["use-04", historyRunId, "t-core-dto", "agent-antigravity", "antigravity", "antigravity_conversation", "gemini-4-neon", "executing", 5800, 18600, 3400, 3780, 1410, 640, 14900, 18600, 4, 3060, -2500]),
    makeUsage(["use-05", historyRunId, "t-core-dto", "agent-antigravity", "antigravity", "antigravity_conversation", "gemini-4-neon", "decomposing", 7200, 9400, 4600, 1960, 680, 820, 8400, 10300, 3, 1080, -5300]),
    makeUsage(["use-06", null, "t-e2e-audit", "agent-gemini-audit", "gemini", "gemini_api", "gemini-2.5-flash", "executing", 2100, 24900, 0, 1640, 410, 310, 5900, 7200, 2, 990, -6800]),

    makeUsage(["use-07", null, "t-sqlite-store", "agent-codex-app", "codex", "codex_api", "codex/gpt-6.2-sol", "executing", 3400, 29800, 1200, 2740, 920, 540, 11200, 14100, 4, 2360, -1 * day - 1200]),
    makeUsage(["use-08", null, "t-server-api", "agent-codex-app", "claude", "mcp_streamable_http", "claude-sonnet-4", "mcp_reported", 2900, 38200, 4100, 2480, 790, 760, 12400, 15800, 5, 2640, -1 * day - 4800]),
    makeUsage(["use-09", null, "t-mcp-tools", "agent-antigravity", "antigravity", "antigravity_cli", "gemini-4-neon", "executing", 2400, 31600, 1400, 3120, 1050, 480, 11800, 14600, 4, 2320, -2 * day - 3000]),
    makeUsage(["use-10", null, "t-runtime-adapters", "agent-codex-app", "codex", "codex_exec", "codex/gpt-6.2-sol", "decomposing", 5100, 15400, 2200, 1850, 540, 690, 7800, 9900, 2, 1410, -2 * day - 9600]),
    makeUsage(["use-11", null, "t-e2e-audit", "agent-gemini-audit", "gemini", "gemini_api", "gemini-2.5-flash", "executing", 1950, 19200, 0, 1490, 320, 290, 4900, 6100, 2, 910, -3 * day - 2100]),
    makeUsage(["use-12", null, "t-core-dto", "agent-antigravity", "antigravity", "antigravity_conversation", "gemini-4-neon", "executing", 1850, 27400, 800, 2210, 710, 450, 9200, 11300, 3, 1650, -4 * day - 5400]),
    makeUsage(["use-13", null, "t-server-api", "agent-codex-app", "claude", "mcp_streamable_http", "claude-sonnet-4", "mcp_reported", 1700, 44600, 2600, 2190, 610, 710, 10900, 13600, 4, 1990, -5 * day - 3600]),
    makeUsage(["use-14", null, "t-sqlite-store", "agent-codex-app", "codex", "codex_app_server", "codex/gpt-6.2-sol", "executing", 3200, 22100, 1500, 2560, 820, 560, 10400, 13200, 4, 2240, -6 * day - 1800]),

    makeUsage(["use-15", null, "t-runtime-adapters", "agent-antigravity", "antigravity", "antigravity_conversation", "gemini-4-neon", "executing", 4600, 24200, 2400, 3180, 1120, 510, 12100, 15100, 5, 2490, -8 * day - 4200]),
    makeUsage(["use-16", null, "t-mcp-tools", "agent-codex-app", "codex", "codex_api", "codex/gpt-6.2-sol", "executing", 3900, 19600, 1100, 2340, 760, 610, 9800, 12400, 3, 1990, -10 * day - 2900]),
    makeUsage(["use-17", null, "t-e2e-audit", "agent-gemini-audit", "gemini", "gemini_api", "gemini-2.5-flash", "executing", 2400, 14800, 0, 1380, 290, 340, 4600, 5800, 2, 860, -12 * day - 5100]),
    makeUsage(["use-18", null, "t-server-api", "agent-codex-app", "claude", "mcp_streamable_http", "claude-sonnet-4", "mcp_reported", 3800, 28900, 3200, 2640, 740, 820, 12800, 16200, 4, 2580, -14 * day - 1600]),
    makeUsage(["use-19", null, "t-core-dto", "agent-antigravity", "antigravity", "antigravity_cli", "gemini-4-neon", "decomposing", 6100, 11200, 3800, 2150, 890, 780, 9100, 11400, 3, 1520, -16 * day - 3400]),
    makeUsage(["use-20", null, "t-sqlite-store", "agent-codex-app", "codex", "codex_app_server", "codex/gpt-6.2-sol", "executing", 4500, 17400, 1900, 2910, 950, 630, 11900, 14900, 5, 2370, -18 * day - 7200]),
    makeUsage(["use-21", null, "t-mcp-tools", "agent-gemini-audit", "gemini", "gemini_api", "gemini-2.5-flash", "executing", 2800, 16400, 0, 1720, 410, 360, 5600, 7100, 2, 1140, -20 * day - 4100]),
    makeUsage(["use-22", null, "t-runtime-adapters", "agent-antigravity", "antigravity", "antigravity_conversation", "gemini-4-neon", "executing", 3400, 36800, 1800, 3340, 1240, 470, 13200, 16400, 5, 2730, -22 * day - 1900]),
  ];

  const ws2Tasks = mkTasks(ws2Id, [
    ["t-atlas-ledger", "Idempotent Ledger Settlement Pipeline", "Ensure double-entry settlement writes use idempotency keys and emit reconciliation metrics.", "running", 10, "git_worktree", "on_complete", "up_down_only", [], 20, false, ["services/ledger/**"], ["contracts/**"], ["doc-atlas-spec"], "agent-atlas-agy", "antigravity", 120, 120, 2, { model: "gemini-pro-orchestrator-neon", shared_conversation_id: "conv-atlas-ledger-01", shared_conversation_provider: "antigravity", shared_conversation_transport: "antigravity_conversation", acceptance_criteria: "All ledger idempotency and retry tests pass under concurrent load." }, -2800, -55, "human", "human_director", null],
    ["t-atlas-webhook", "Webhook Signature Verification & Replay Guard", "Verify HMAC-SHA256 webhook timestamps with a 5-minute replay window and structured error codes.", "in_review", 8, "git_worktree", "on_complete", "up_down_only", [], 20, false, ["services/webhooks/**"], ["contracts/**"], ["doc-atlas-spec"], "agent-atlas-agy", "codex", 420, 120, 3, { model: "codex/gpt-6.2-sol", shared_conversation_id: "conv-atlas-ledger-01", shared_context_group: "t-atlas-ledger", inherited_parent_title: "Idempotent Ledger Settlement Pipeline" }, -2200, -70, "agent", "agent-atlas-agy", "t-atlas-ledger"],
    ["t-atlas-sdk", "Checkout SDK TypeScript Retry Client", "Add exponential backoff with jitter for 429/503 responses in the browser SDK.", "ready", 6, "git_worktree", "on_complete", "up_down_only", [], 20, false, ["packages/checkout-sdk/**"], [], [], null, "antigravity", 120, 300, 1, {}, -1600, -900, "human", "human_director", null],
  ]);

  const ws2Edges: TaskEdge[] = [{ id: "e-atlas-1", workspace_id: ws2Id, from_task_id: "t-atlas-ledger", to_task_id: "t-atlas-webhook", kind: "hard_dependency", condition: null, created_at: iso(-2200) }];

  const ws2Docs: MasterContextDoc[] = [
    { id: "doc-atlas-spec", workspace_id: ws2Id, slug: "settlement-invariants", title: "Atlas Payments Settlement Invariants", content: "# Atlas Payments\n\n- Every settlement mutation requires a unique `Idempotency-Key`.\n- Webhook HMAC verification must reject timestamps older than 300s.", version: 1, pinned: true, tags: ["payments", "security"], updated_by: "human_director", created_at: iso(-5000), updated_at: iso(-5000) },
  ];

  const ws2Plan = compilePlanLocally(ws2Id, ws2Tasks, ws2Edges, ws2Docs, { entry_task_ids: ["t-atlas-ledger"], include_pinned_context: true });
  const ws2RunId = "run-atlas-01";
  const ws2Runs: WorkflowRun[] = [{ id: ws2RunId, workspace_id: ws2Id, plan_hash: ws2Plan.plan_hash, compiled_plan: ws2Plan, status: "running", run_mode: "default", execution_mode: "sequential_single_window", single_window_conversation_id: "conv-atlas-ledger-01", triggered_by: "human_director", started_at: iso(-420), finished_at: null, created_at: iso(-430) }];
  const ws2Channels: DiscussionChannel[] = [{ id: "ch-atlas-ledger", workspace_id: ws2Id, run_id: ws2RunId, name: "task:t-atlas-ledger", topic: "Session channel for Idempotent Ledger Settlement Pipeline", participant_task_ids: ["t-atlas-ledger", "t-atlas-webhook"], message_budget: 50, created_at: iso(-400) }];
  const ws2Messages: Record<string, DiscussionMessage[]> = {
    "ch-atlas-ledger": [
      { id: "msg-atlas-1", channel_id: "ch-atlas-ledger", workspace_id: ws2Id, sender_id: "agent-atlas-agy", sender_name: "antigravity-atlas", sender_type: "agent", task_id: "t-atlas-ledger", content: "Isolated in workspace D:/workspace/atlas-payments. Verified idempotency table lock and started ledger replay tests.", created_at: iso(-180) },
      { id: "msg-atlas-2", channel_id: "ch-atlas-ledger", workspace_id: ws2Id, sender_id: "human:Human Director", sender_name: "Human Director", sender_type: "human_director", task_id: "t-atlas-ledger", content: "Ensure webhook replay errors return HTTP 401 with structured error code.", created_at: iso(-110) },
    ],
  };
  const ws2Approvals: ApprovalRequest[] = [{ id: "app-atlas-webhook", workspace_id: ws2Id, run_id: ws2RunId, task_id: "t-atlas-webhook", agent_id: "agent-atlas-agy", kind: "task_completion", title: "Handoff Review: Webhook Signature Verification & Replay Guard", description: "HMAC-SHA256 signature verification & replay window tests are green.", payload: { diff_summary: "services/webhooks/verify.ts | 142 +++", handoff_summary: "Implemented constant-time HMAC check and 300s replay cache." }, status: "pending", created_at: iso(-70) }];
  const ws2AuditEvents: AuditEvent[] = ([
    [101, "evt-atlas-1", ws2RunId, "orchestrator.step_dispatched", "system", -240, { provider: "antigravity", transport: "antigravity_conversation", model: "gemini-pro-orchestrator-neon", conversation_id: "conv-atlas-ledger-01", shared_conversation: true, shared_parent_task_id: "t-atlas-ledger" }, "t-atlas-ledger", "agent-atlas-agy"],
    [102, "evt-atlas-2", ws2RunId, "agent.conversation_state", "agent:agent-atlas-agy", -55, { provider: "antigravity", model: "gemini-pro-orchestrator-neon", conversation_id: "conv-atlas-ledger-01", run_state: "RUN_STATE_RUNNING", summary: "Running concurrent double-entry idempotency verification suite", shared_conversation: true }, "t-atlas-ledger", "agent-atlas-agy"],
    [103, "evt-atlas-3", ws2RunId, "task.handoff", "agent:agent-atlas-agy", -70, { provider: "codex", model: "codex/gpt-6.2-sol", conversation_id: "conv-atlas-ledger-01", handoff_summary: "Implemented constant-time HMAC verification and 300s replay window.", shared_conversation: true, shared_parent_task_id: "t-atlas-ledger" }, "t-atlas-webhook", "agent-atlas-agy"],
  ] as Parameters<typeof mkAudit>[1][]).map(r => mkAudit(ws2Id, r));

  const workspaceSlices: Record<string, DemoWorkspaceSlice> = {
    [wsId]: { tasks, edges, docs, revisions, proposals, runs, runSteps, agents, leases, channels, messages, approvals, auditEvents, usageRecords },
    [ws2Id]: {
      tasks: ws2Tasks, edges: ws2Edges, docs: ws2Docs, revisions: {}, proposals: [], runs: ws2Runs,
      runSteps: { [ws2RunId]: [{ id: "step-atlas-1", run_id: ws2RunId, task_id: "t-atlas-webhook", agent_id: "agent-atlas-agy", status: "in_review", handoff_summary: "Constant-time HMAC check implemented." }, { id: "step-atlas-2", run_id: ws2RunId, task_id: "t-atlas-ledger", agent_id: "agent-atlas-agy", status: "running", started_at: iso(-240) }] },
      agents: [{ id: "agent-atlas-agy", workspace_id: ws2Id, name: "antigravity-atlas", provider: "antigravity", transport: "antigravity_conversation", status: "busy", capabilities: ["payments", "typescript", "security"], current_task_id: "t-atlas-ledger", last_heartbeat_at: iso(-8), metadata: { workspace_tag: "workspace:ws-atlas" }, registered_at: iso(-2400) }],
      leases: [], channels: ws2Channels, messages: ws2Messages, approvals: ws2Approvals, auditEvents: ws2AuditEvents, usageRecords: [],
    },
  };

  const lokiroWs = workspaces[0];
  const atlasWs = workspaces[1];
  const lokiroBinding = buildTodoWorkspaceBinding(lokiroWs);
  const atlasBinding = buildTodoWorkspaceBinding(atlasWs);

  const todos: TodoItemWithWorkspace[] = [
    {
      id: "todo-lokiro-wal-timeout",
      workspace_id: wsId,
      workspace: lokiroWs,
      workspace_binding: lokiroBinding,
      title: "Triage SQLite WAL lease lock timeout during parallel worktree merge",
      description: "Reproduce concurrent lease renewal contention in lokiro-store tests and verify busy_timeout threshold.",
      status: "running",
      priority: "p0",
      source: "ci_webhook",
      tags: ["sqlite", "ci", "worktree"],
      preferred_provider: "codex",
      model: "codex/gpt-6.2-sol",
      effort: "high",
      isolation_mode: "git_worktree",
      linked_task_id: "t-sqlite-store",
      linked_run_id: runId,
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
      workspace_id: wsId,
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
      workspace_id: wsId,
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
      linked_task_id: "t-core-dto",
      linked_run_id: historyRunId,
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
      workspace_id: ws2Id,
      workspace: atlasWs,
      workspace_binding: atlasBinding,
      title: "Investigate 401 webhook replay spikes from EU merchant gateway",
      description: "Check clock-skew tolerance in HMAC-SHA256 replay guard against burst merchant retries.",
      status: "queued",
      priority: "p0",
      source: "alert",
      tags: ["payments", "webhook", "oncall"],
      preferred_provider: "antigravity",
      model: "gemini-pro-orchestrator-neon",
      effort: "high",
      isolation_mode: "git_worktree",
      linked_task_id: "t-atlas-webhook",
      linked_run_id: ws2RunId,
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
      workspace_id: ws2Id,
      workspace: atlasWs,
      workspace_binding: atlasBinding,
      title: "Audit Checkout SDK retry jitter backoff against 429 rate limits",
      description: "Confirm exponential backoff caps at 15s and preserves Idempotency-Key across retries.",
      status: "pending",
      priority: "p2",
      source: "manual",
      tags: ["sdk", "retry"],
      preferred_provider: "codex",
      model: "codex/gpt-6.2-sol",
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

function normalizeScope(pattern: string): string {
  return pattern.replace(/\\/g, "/").replace(/^\.\//, "").trim();
}

function literalPrefix(pattern: string): string {
  const norm = normalizeScope(pattern);
  const idx = norm.search(/[*?[{]/);
  const prefix = idx === -1 ? norm : norm.slice(0, idx);
  return prefix.replace(/\/+$/, "");
}

export function scopesOverlapDemo(aScopes: string[], bScopes: string[]): string | null {
  const effA = aScopes.length ? aScopes : ["**/*"];
  const effB = bScopes.length ? bScopes : ["**/*"];
  for (const rawA of effA) {
    for (const rawB of effB) {
      const pa = normalizeScope(rawA);
      const pb = normalizeScope(rawB);
      if (pa === "*" || pa === "**" || pa === "**/*" || pb === "*" || pb === "**" || pb === "**/*") { return `${pa} ↔ ${pb}`; }
      const preA = literalPrefix(pa);
      const preB = literalPrefix(pb);
      if (preA === preB || preA.startsWith(`${preB}/`) || preB.startsWith(`${preA}/`)) { return `${pa} ↔ ${pb}`; }
    }
  }
  return null;
}

function shortTaskIdDemo(id: string): string { return id.slice(0, 8); }

function formatTaskLabelDemo(task: TaskNode | undefined, fallbackId: string): string {
  const shortId = shortTaskIdDemo(fallbackId);
  const title = task?.title?.trim();
  return title ? `${title} (${shortId})` : shortId;
}

function scoreDocRelevanceDemo(doc: MasterContextDoc, task: TaskNode): number {
  let score = 0;
  if (task.context_doc_ids.includes(doc.id)) { score += 100; }
  const metadataText = JSON.stringify(task.metadata ?? {}).toLowerCase();
  const titleDescLower = `${task.title} ${task.description}`.toLowerCase();
  const scopes = [...task.write_scope, ...task.read_scope];

  for (const rawTag of doc.tags ?? []) {
    const tag = rawTag.trim().toLowerCase();
    if (!tag) continue;
    const matchesScope = scopes.some((scope) => { const s = scope.trim().toLowerCase(); const trimmed = s.replace(/^\*+|\*+$/g, ""); return s.includes(tag) || (trimmed.length > 0 && tag.includes(trimmed)); });
    const matchesMeta = metadataText.includes(tag) || titleDescLower.includes(tag);
    if (matchesScope || matchesMeta) { score += 50; }
  }
  return score;
}

function selectRelevantDocIdsDemo(docs: MasterContextDoc[], task: TaskNode): string[] {
  const ids = new Set<string>(task.context_doc_ids ?? []);
  for (const doc of docs) { if (!doc.pinned && scoreDocRelevanceDemo(doc, task) > 0) { ids.add(doc.id); } }
  return Array.from(ids).sort();
}

function sanitizeShortTaskIdDemo(id: string): string {
  const sanitized = id.replace(/[^A-Za-z0-9_-]/g, "").slice(0, 8);
  return sanitized || "task";
}

/**
 * Deterministic client-side Bottom-Up DAG compiler mirror for offline/demo mode.
 */
export function compilePlanLocally(
  workspaceId: string, tasks: TaskNode[], edges: TaskEdge[], docs: MasterContextDoc[], options: CompileOptions
): CompiledPlan {
  const taskMap = new Map(tasks.map((t) => [t.id, t]));
  const diagnostics: CompilerDiagnostic[] = [];
  const entrySet = new Set(options.entry_task_ids.filter((id) => { const t = taskMap.get(id); return Boolean(t && t.status !== "cancelled"); }));
  const sortedEntries = Array.from(entrySet).sort();
  const included = new Set<string>(sortedEntries);

  // Step 1: Downstream BFS from entry_task_ids
  const queue = [...sortedEntries];
  const skippedCancelled = new Set<string>();

  let cursor = 0;
  while (cursor < queue.length) {
    const cur = queue[cursor++];
    const outgoing = edges
      .filter((e) => e.from_task_id === cur)
      .sort((a, b) => a.to_task_id.localeCompare(b.to_task_id));
    for (const edge of outgoing) {
      const target = taskMap.get(edge.to_task_id);
      if (!target) continue;
      if (target.status === "cancelled") {
        if (!skippedCancelled.has(target.id)) {
          skippedCancelled.add(target.id);
          diagnostics.push({
            code: "CANCELLED_DOWNSTREAM_SKIPPED", severity: "info",
            message: `skipped cancelled downstream task '${formatTaskLabelDemo(target, target.id)}' reachable from '${formatTaskLabelDemo(taskMap.get(cur), cur)}'`,
            task_ids: [target.id],
          });
        }
        continue;
      }
      if (!included.has(edge.to_task_id)) { included.add(edge.to_task_id); queue.push(edge.to_task_id); }
    }
  }

  const subIds = Array.from(included).sort();

  for (const id of subIds) {
    const task = taskMap.get(id);
    if (!entrySet.has(id) && task?.status === "done") {
      diagnostics.push({
        code: "DONE_TASK_SATISFIED", severity: "info",
        message: `downstream task '${formatTaskLabelDemo(task, id)}' is already done and remains satisfied without re-execution`,
        task_ids: [id],
      });
    }
  }

  // Step 2: Unified Bottom-Up execution (Child -> Parent) with mandatory leaf human confirmation
  const executionOrder = "bottom_up" as const;

  // Step 3: Kahn topological sort + exact cycle path extraction
  const indeg = new Map<string, number>();
  const depth = new Map<string, number>();
  const adj = new Map<string, Set<string>>();
  const preds = new Map<string, Set<string>>();
  const childrenMap = new Map<string, Set<string>>();

  for (const id of subIds) { indeg.set(id, 0); depth.set(id, 0); adj.set(id, new Set()); preds.set(id, new Set()); childrenMap.set(id, new Set()); }

  for (const id of subIds) {
    const pid = taskMap.get(id)?.parent_task_id;
    if (pid && included.has(pid)) {
      childrenMap.get(pid)!.add(id);
      if (!adj.get(id)!.has(pid)) {
        adj.get(id)!.add(pid);
        preds.get(pid)!.add(id);
        indeg.set(pid, (indeg.get(pid) ?? 0) + 1);
      }
    }
  }

  for (const e of edges) {
    if (included.has(e.from_task_id) && included.has(e.to_task_id)) {
      childrenMap.get(e.from_task_id)!.add(e.to_task_id);
      const execFrom = e.to_task_id;
      const execTo = e.from_task_id;
      if (!adj.get(execFrom)!.has(execTo)) { adj.get(execFrom)!.add(execTo); preds.get(execTo)!.add(execFrom); indeg.set(execTo, (indeg.get(execTo) ?? 0) + 1); }
    }
  }

  const leafTaskIds = subIds.filter((id) => (childrenMap.get(id)?.size ?? 0) === 0);
  const leafSet = new Set(leafTaskIds);
  const humanConfirmIds = subIds.filter((id) => { const t = taskMap.get(id)!; return (leafSet.has(id) || t.approval_policy === "on_complete" || t.approval_policy === "always"); });
  const humanConfirmSet = new Set(humanConfirmIds);

  if (leafTaskIds.length > 0) {
    diagnostics.push({
      code: "LEAF_HUMAN_CONFIRMATION_ENABLED", severity: "info",
      message: `${leafTaskIds.length} bottom leaf task(s) scheduled first and require explicit human confirmation before parent tasks unlock`,
      task_ids: [...leafTaskIds],
    });
  }

  const readyQueue = subIds
    .filter((id) => (indeg.get(id) ?? 0) === 0)
    .sort((a, b) => (taskMap.get(b)?.priority ?? 0) - (taskMap.get(a)?.priority ?? 0));

  const visited: string[] = [];
  while (readyQueue.length > 0) {
    const u = readyQueue.shift()!;
    visited.push(u);
    const uDepth = depth.get(u) ?? 0;
    for (const v of adj.get(u) ?? []) {
      depth.set(v, Math.max(depth.get(v) ?? 0, uDepth + 1));
      const nextDeg = (indeg.get(v) ?? 0) - 1;
      indeg.set(v, nextDeg);
      if (nextDeg === 0) { readyQueue.push(v); readyQueue.sort((a, b) => (taskMap.get(b)?.priority ?? 0) - (taskMap.get(a)?.priority ?? 0)); }
    }
  }

  if (visited.length < subIds.length) {
    // Extract exact cycle path
    const remaining = new Set(subIds.filter((id) => (indeg.get(id) ?? 0) > 0));
    const color = new Map<string, 0 | 1 | 2>();
    const stack: string[] = [];
    let cyclePath: string[] = [];

    const dfs = (u: string): boolean => {
      color.set(u, 1);
      stack.push(u);
      for (const v of adj.get(u) ?? []) {
        if (!remaining.has(v)) continue;
        if (color.get(v) === 1) { const idx = stack.indexOf(v); cyclePath = [...stack.slice(idx), v]; return true; }
        if (!color.get(v) && dfs(v)) return true;
      }
      stack.pop();
      color.set(u, 2);
      return false;
    };

    for (const r of remaining) { if (!color.get(r) && dfs(r)) break; }

    const cycleLabels = cyclePath.map((id) => formatTaskLabelDemo(taskMap.get(id), id));
    diagnostics.push({ code: "DAG_CYCLE_DETECTED", severity: "error", message: `Cycle detected in DAG: ${cycleLabels.join(" -> ")}`, task_ids: cyclePath });
  }

  // Step 4: Flat Bottom-Up DAG task plan & scope diagnostics
  const hasErrors = diagnostics.some((d) => d.severity === "error");
  const plannedTasks: PlannedTask[] = [];

  if (!hasErrors) {
    for (const id of subIds) {
      const task = taskMap.get(id)!;
      if (task.isolation_mode === "shared_lock" && task.write_scope.length === 0) {
        diagnostics.push({
          code: "EMPTY_WRITE_SCOPE_WILDCARD", severity: "warning",
          message: `shared_lock task '${formatTaskLabelDemo(task, task.id)}' has empty write_scope; conservatively treated as '**/*'`,
          task_ids: [task.id],
        });
      }
    }

    // Compute transitive ancestors to identify potentially concurrent git_worktree pairs
    const ancestorsByTask = new Map<string, Set<string>>();
    const collectAncestors = (id: string): Set<string> => {
      const cached = ancestorsByTask.get(id);
      if (cached) return cached;
      const set = new Set<string>();
      for (const p of preds.get(id) ?? []) {
        set.add(p);
        for (const anc of collectAncestors(p)) set.add(anc);
      }
      ancestorsByTask.set(id, set);
      return set;
    };
    for (const id of subIds) collectAncestors(id);

    const sortedTasks = subIds
      .map((id) => taskMap.get(id)!)
      .sort(
        (a, b) =>
          (depth.get(a.id) ?? 0) - (depth.get(b.id) ?? 0) ||
          b.priority - a.priority ||
          a.created_at.localeCompare(b.created_at) ||
          a.id.localeCompare(b.id)
      );

    const worktreeOverlapPairs = new Set<string>();
    for (let i = 0; i < sortedTasks.length; i++) {
      const a = sortedTasks[i];
      if (a.isolation_mode !== "git_worktree") continue;
      for (let j = i + 1; j < sortedTasks.length; j++) {
        const b = sortedTasks[j];
        if (b.isolation_mode !== "git_worktree") continue;
        if (ancestorsByTask.get(a.id)?.has(b.id) || ancestorsByTask.get(b.id)?.has(a.id)) {
          continue;
        }
        if (scopesOverlapDemo(a.write_scope, b.write_scope)) {
          const [firstId, secondId] = a.id < b.id ? [a.id, b.id] : [b.id, a.id];
          const pairKey = `${firstId}|${secondId}`;
          if (!worktreeOverlapPairs.has(pairKey)) {
            worktreeOverlapPairs.add(pairKey);
            diagnostics.push({
              code: "WORKTREE_MERGE_OVERLAP", severity: "warning",
              message: `git_worktree tasks '${formatTaskLabelDemo(taskMap.get(firstId), firstId)}' and '${formatTaskLabelDemo(taskMap.get(secondId), secondId)}' have overlapping write_scope; plan merge reconciliation`,
              task_ids: [firstId, secondId],
            });
          }
        }
      }
    }

    for (const t of sortedTasks) {
      plannedTasks.push({
        task_id: t.id,
        isolation_mode: t.isolation_mode,
        write_scope: t.write_scope,
        assigned_agent_id: t.assigned_agent_id ?? null,
        worktree_branch: t.isolation_mode === "git_worktree" ? `lokiro/task/${sanitizeShortTaskIdDemo(t.id)}` : null,
        is_leaf: leafSet.has(t.id),
        requires_human_confirmation: humanConfirmSet.has(t.id),
        created_by_type: t.created_by_type ?? "human",
        depends_on_task_ids: Array.from(preds.get(t.id) ?? []).sort(),
      });
    }
  }

  // Step 5: Visibility matrix & Channels (aligned with backend compiler.rs)
  const visibility_matrix: VisibilityEntry[] = [];

  const channelDeclaredTasks = new Map<string, Set<string>>();
  for (const id of subIds) {
    const task = taskMap.get(id)!;
    if (task.discovery_policy.mode === "channel_scoped") {
      for (const ch of task.discovery_policy.allowed_channels) { if (!channelDeclaredTasks.has(ch)) channelDeclaredTasks.set(ch, new Set()); channelDeclaredTasks.get(ch)!.add(id); }
    }
  }

  const channelParticipants = new Map<string, Set<string>>();
  const channelTopics = new Map<string, string>();
  const registerChannelTopic = (name: string, topic: string) => { if (!channelTopics.has(name)) { channelTopics.set(name, topic); } };

  for (const id of subIds) {
    const task = taskMap.get(id)!;
    const mode = task.discovery_policy.mode;
    const up = Array.from(preds.get(id) ?? []).sort();
    const down = Array.from(adj.get(id) ?? []).sort();

    const peers = new Set<string>();
    const chs = new Set<string>();

    const addHandoffs = (peers: Set<string>, chs: Set<string>) => {
      for (const u of up) if (u !== id) { peers.add(u); const h = `handoff:${u}->${id}`; registerChannelTopic(h, `Handoff coordination ${formatTaskLabelDemo(taskMap.get(u), u)} -> ${formatTaskLabelDemo(task, id)}`); chs.add(h); }
      for (const v of down) if (v !== id) { peers.add(v); const h = `handoff:${id}->${v}`; registerChannelTopic(h, `Handoff coordination ${formatTaskLabelDemo(task, id)} -> ${formatTaskLabelDemo(taskMap.get(v), v)}`); chs.add(h); }
    };
    const addTaskCh = (chs: Set<string>, topicPrefix = "Task") => { const ch = `task:${id}`; registerChannelTopic(ch, `${topicPrefix} channel for '${task.title}'`); chs.add(ch); };

    if (mode === "isolated") {
      addTaskCh(chs, "Isolated task");
    } else if (mode === "up_down_only") {
      addHandoffs(peers, chs);
      addTaskCh(chs);
    } else if (mode === "channel_scoped") {
      for (const peerId of task.discovery_policy.allowed_peer_ids) { if (peerId !== id && included.has(peerId)) peers.add(peerId); }
      for (const ch of task.discovery_policy.allowed_channels) {
        registerChannelTopic(ch, `Scoped coordination channel '${ch}'`); chs.add(ch);
        for (const m of channelDeclaredTasks.get(ch) ?? []) { if (m !== id) peers.add(m); }
      }
    } else if (mode === "workspace_wide") {
      for (const other of subIds) { if (other !== id) peers.add(other); }
      registerChannelTopic("workspace:run", "Workspace-wide run coordination"); chs.add("workspace:run");
      addTaskCh(chs);
    }

    for (const ch of chs) { if (!channelParticipants.has(ch)) channelParticipants.set(ch, new Set()); channelParticipants.get(ch)!.add(id); }

    visibility_matrix.push({ task_id: id, visible_peer_task_ids: Array.from(peers).sort(), visible_channels: Array.from(chs).sort(), discovery_mode: mode });
  }

  const channels: CompiledChannelSpec[] = Array.from(channelParticipants.entries())
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([name, participants]) => {
      const participantIds = Array.from(participants).sort();
      const messageBudget = participantIds.reduce((maxBudget, tid) => { const b = taskMap.get(tid)?.discovery_policy.max_messages_per_run ?? 20; return Math.max(maxBudget, b); }, 0);
      return { name, topic: channelTopics.get(name) ?? `Channel ${name}`, participant_task_ids: participantIds, message_budget: messageBudget || 20 };
    });

  // Step 6: ContextPlanEntry slicing plan (pinned docs, relevant task docs, and upstream handoffs)
  const pinnedIds = options.include_pinned_context ? Array.from(new Set(docs .filter((d) => d.pinned) .sort((a, b) => a.slug.localeCompare(b.slug) || a.id.localeCompare(b.id)) .map((d) => d.id))) : [];

  const context_plan: ContextPlanEntry[] = subIds.map((id) => {
    const t = taskMap.get(id)!;
    const docIds = selectRelevantDocIdsDemo(docs, t);
    const upstreamHandoffs = new Set<string>();
    for (const e of edges) {
      if (e.from_task_id === id) { const target = taskMap.get(e.to_task_id); if (included.has(e.to_task_id) || target?.status === "done") { upstreamHandoffs.add(e.to_task_id); } }
    }
    for (const cid of childrenMap.get(id) ?? []) { const child = taskMap.get(cid); if (included.has(cid) || child?.status === "done") { upstreamHandoffs.add(cid); } }
    return { task_id: id, doc_ids: docIds, pinned_doc_ids: [...pinnedIds], upstream_handoff_task_ids: Array.from(upstreamHandoffs).sort() };
  });

  // Deterministic pseudo-hash for demo mode
  const rawHashInput = JSON.stringify({ entry: sortedEntries, subIds, tasks: plannedTasks.map((pt) => [pt.task_id, pt.depends_on_task_ids ?? []]) });
  let h = 2166136261;
  for (let i = 0; i < rawHashInput.length; i++) { h ^= rawHashInput.charCodeAt(i); h = Math.imul(h, 16777619); }
  const hex = (h >>> 0).toString(16).padStart(8, "0");

  return {
    plan_hash: `sha256:${hex}demo9a4e7c21b0f3`,
    workspace_id: workspaceId, entry_task_ids: sortedEntries, included_task_ids: subIds, execution_order: executionOrder, leaf_task_ids: leafTaskIds, human_confirm_task_ids: humanConfirmIds, tasks: plannedTasks, channels, visibility_matrix, context_plan, diagnostics, has_errors: hasErrors, compiled_at: new Date().toISOString(),
  };
}
