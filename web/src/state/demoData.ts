import type {
  AgentInfo,
  ApprovalRequest,
  AuditEvent,
  CompileOptions,
  CompiledChannelSpec,
  CompiledPlan,
  CompilerDiagnostic,
  ConnectorsStatusResponse,
  ContextPatchProposal,
  ContextPlanEntry,
  DiscussionChannel,
  DiscussionMessage,
  ExecutionWave,
  FileLease,
  LlmUsageRecord,
  MasterContextDoc,
  MasterContextRevision,
  RunStep,
  TaskEdge,
  TaskNode,
  VisibilityEntry,
  WaveLane,
  WorkflowRun,
  Workspace,
} from "../types";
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
}

const now = Date.now();
const iso = (offsetSec: number) => new Date(now + offsetSec * 1000).toISOString();

export function createDemoSnapshot(): DemoSnapshot {
  const wsId = "ws-lokiro-demo";
  const ws2Id = "ws-atlas-payments";

  const workspaces: Workspace[] = [
    {
      id: wsId,
      name: "lokiro-core-workspace",
      root_path: "D:/workspace/lokiro",
      description:
        "Multi-agent collaborative working space (Rust + rmcp + Axum + SQLite WAL + React DAG Console)",
      default_isolation: "git_worktree",
      created_at: iso(-7200),
      updated_at: iso(-120),
    },
    {
      id: ws2Id,
      name: "atlas-payments",
      root_path: "D:/workspace/atlas-payments",
      description:
        "Payments settlement microservice & checkout SDK isolated in its own working directory",
      default_isolation: "git_worktree",
      created_at: iso(-5400),
      updated_at: iso(-60),
    },
  ];

  const docs: MasterContextDoc[] = [
    {
      id: "doc-arch-invariants",
      workspace_id: wsId,
      slug: "architecture-invariants",
      title: "Architecture & Compliance Invariants",
      content: [
        "# Lokiro Core Invariants",
        "",
        "1. All agent writes must declare `write_scope` globs or execute inside `.lokiro/worktrees/<run>/<task>`.",
        "2. Agents MUST NOT overwrite Master Context directly; propose diffs via `context_propose_patch`.",
        "3. Never read, extract, or proxy IDE/CLI OAuth tokens. Use official MCP / CLI / BYO API transports.",
        "4. Direct API adapters (`CodexApiAdapter`) must enforce `< 16` concurrent calls via Tokio Semaphore.",
      ].join("\n"),
      version: 3,
      pinned: true,
      tags: ["architecture", "security", "compliance"],
      updated_by: "human_director",
      created_at: iso(-7000),
      updated_at: iso(-1800),
    },
    {
      id: "doc-api-contracts",
      workspace_id: wsId,
      slug: "api-contracts",
      title: "REST, MCP & WebSocket Contracts",
      content: [
        "# Control Plane Contracts",
        "",
        "- MCP Streamable HTTP endpoint: `/mcp` (`rmcp 3.12`)",
        "- REST API namespace: `/api/v1/*`",
        "- Audit WebSocket: `/ws/events?workspace_id=<id>&after_seq=<n>`",
        "- All task mutations require optimistic `expected_version`.",
      ].join("\n"),
      version: 2,
      pinned: false,
      tags: ["api", "mcp", "backend"],
      updated_by: "agent:arch-reviewer",
      created_at: iso(-6400),
      updated_at: iso(-900),
    },
    {
      id: "doc-ui-guidelines",
      workspace_id: wsId,
      slug: "ui-control-plane-spec",
      title: "Web Console Design Spec",
      content: [
        "# Web Console UX",
        "",
        "- Dual Kanban + hierarchical TaskTreeView DAG workbench with 1:1 Rust DTO parity.",
        "- Every task card/node provides a direct 'Compile & Run from Here' action.",
        "- `[HUMAN DIRECTOR]` messages bypass agent budgets across all channels.",
      ].join("\n"),
      version: 1,
      pinned: false,
      tags: ["frontend", "web", "dag"],
      updated_by: "human_director",
      created_at: iso(-5000),
      updated_at: iso(-5000),
    },
  ];

  const revisions: Record<string, MasterContextRevision[]> = {
    "doc-arch-invariants": [
      {
        id: "rev-arch-1",
        doc_id: "doc-arch-invariants",
        workspace_id: wsId,
        version: 1,
        content: "# Lokiro Core Invariants\n\n1. All agent writes must declare `write_scope` globs.",
        summary: "Initial architecture invariants",
        author: "human_director",
        created_at: iso(-7000),
      },
      {
        id: "rev-arch-2",
        doc_id: "doc-arch-invariants",
        workspace_id: wsId,
        version: 2,
        content: [
          "# Lokiro Core Invariants",
          "",
          "1. All agent writes must declare `write_scope` globs or execute inside `.lokiro/worktrees/<run>/<task>`.",
          "2. Agents MUST NOT overwrite Master Context directly; propose diffs via `context_propose_patch`.",
        ].join("\n"),
        summary: "Added Git worktree isolation and patch governance rule",
        author: "human_director",
        created_at: iso(-4200),
      },
      {
        id: "rev-arch-3",
        doc_id: "doc-arch-invariants",
        workspace_id: wsId,
        version: 3,
        content: docs[0].content,
        summary: "Added ToS compliance & <16 semaphore concurrency invariant",
        author: "human_director",
        created_at: iso(-1800),
      },
    ],
    "doc-api-contracts": [
      {
        id: "rev-api-1",
        doc_id: "doc-api-contracts",
        workspace_id: wsId,
        version: 1,
        content: "# Control Plane Contracts\n\n- MCP Streamable HTTP endpoint: `/mcp`",
        summary: "Initial MCP contract",
        author: "human_director",
        created_at: iso(-6400),
      },
      {
        id: "rev-api-2",
        doc_id: "doc-api-contracts",
        workspace_id: wsId,
        version: 2,
        content: docs[1].content,
        summary: "Documented optimistic expected_version requirement",
        author: "agent:arch-reviewer",
        created_at: iso(-900),
      },
    ],
  };

  const proposals: ContextPatchProposal[] = [
    {
      id: "prop-1",
      workspace_id: wsId,
      doc_id: "doc-api-contracts",
      base_version: 2,
      proposed_content: [
        "# Control Plane Contracts",
        "",
        "- MCP Streamable HTTP endpoint: `/mcp` (`rmcp 3.12`)",
        "- REST API namespace: `/api/v1/*`",
        "- Audit WebSocket: `/ws/events?workspace_id=<id>&after_seq=<n>`",
        "- All task mutations require optimistic `expected_version`.",
        "- Workflow runs support `dispatch_mock_agents: true` for deterministic CI & live console demos.",
      ].join("\n"),
      diff_summary: "Document dispatch_mock_agents option on POST /api/v1/workspaces/:id/runs",
      rationale: "Keeps REST contract doc synchronized with the one-click mock run launcher.",
      proposer_agent_id: "agent-codex-app",
      task_id: "t-server-api",
      status: "pending",
      created_at: iso(-300),
    },
  ];

  const tasks: TaskNode[] = [
    {
      id: "t-core-dto",
      workspace_id: wsId,
      title: "Core DTOs & DAG Compiler",
      description: "Freeze shared models and implement deterministic DAG-to-Wave compiler with cycle extraction.",
      status: "done",
      priority: 10,
      isolation_mode: "shared_lock",
      approval_policy: "none",
      discovery_policy: {
        mode: "up_down_only",
        allowed_peer_ids: [],
        allowed_channels: [],
        max_messages_per_run: 20,
        allow_direct_peer_messaging: false,
      },
      write_scope: ["crates/lokiro-core/**"],
      read_scope: ["docs/specs/**"],
      context_doc_ids: ["doc-arch-invariants"],
      assigned_agent_id: "agent-antigravity",
      preferred_provider: "antigravity",
      kanban_column: "done",
      position_x: 60,
      position_y: 160,
      version: 4,
      metadata: {
        acceptance_criteria: "All compiler tests pass including cycle path & serial barrier splitting.",
        role_tag: "rust-architect",
        runtime_hint: "antigravity-mcp",
      },
      created_at: iso(-5400),
      updated_at: iso(-2400),
    },
    {
      id: "t-sqlite-store",
      workspace_id: wsId,
      title: "SQLite WAL Store & Leases",
      description: "Implement 14-table migrations, atomic task claim transaction, and audit event broadcaster.",
      status: "ready",
      priority: 9,
      isolation_mode: "git_worktree",
      approval_policy: "none",
      discovery_policy: {
        mode: "same_wave",
        allowed_peer_ids: [],
        allowed_channels: ["wave:0"],
        max_messages_per_run: 20,
        allow_direct_peer_messaging: true,
      },
      write_scope: ["crates/lokiro-store/**"],
      read_scope: ["crates/lokiro-core/**"],
      context_doc_ids: ["doc-arch-invariants", "doc-api-contracts"],
      assigned_agent_id: null,
      preferred_provider: "codex",
      kanban_column: "ready",
      position_x: 370,
      position_y: 60,
      version: 2,
      metadata: {
        acceptance_criteria: "Concurrent claim_task_atomic race test passes with 1 winner.",
        role_tag: "storage-engineer",
        runtime_hint: "codex-app-server",
      },
      created_at: iso(-4800),
      updated_at: iso(-1500),
    },
    {
      id: "t-runtime-adapters",
      workspace_id: wsId,
      title: "Worktree & Compliant Adapters",
      description: "Implement GitWorktreeManager, CodexAppServer JSON-RPC approval bridge, and Antigravity connector.",
      status: "running",
      priority: 8,
      isolation_mode: "git_worktree",
      approval_policy: "on_complete",
      discovery_policy: {
        mode: "same_wave",
        allowed_peer_ids: [],
        allowed_channels: ["wave:0"],
        max_messages_per_run: 25,
        allow_direct_peer_messaging: true,
      },
      write_scope: ["crates/lokiro-runtime/**"],
      read_scope: ["crates/lokiro-core/**"],
      context_doc_ids: ["doc-arch-invariants"],
      assigned_agent_id: "agent-codex-app",
      preferred_provider: "codex",
      kanban_column: "running",
      position_x: 370,
      position_y: 260,
      version: 3,
      metadata: {
        acceptance_criteria: "Real git init worktree edit -> diff capture -> merge test passes.",
        role_tag: "runtime-engineer",
        runtime_hint: "codex-app-server",
      },
      created_at: iso(-4500),
      updated_at: iso(-400),
    },
    {
      id: "t-mcp-tools",
      workspace_id: wsId,
      title: "rmcp 3.12 MCP Server Tools",
      description: "Expose 17 MCP tools and 3 lokiro:// resources over Streamable HTTP and stdio.",
      status: "ready",
      priority: 7,
      isolation_mode: "shared_lock",
      approval_policy: "on_context_write",
      discovery_policy: {
        mode: "up_down_only",
        allowed_peer_ids: [],
        allowed_channels: [],
        max_messages_per_run: 15,
        allow_direct_peer_messaging: false,
      },
      write_scope: ["crates/lokiro-mcp/**", "crates/lokiro-server/src/mcp_mount.rs"],
      read_scope: ["crates/lokiro-store/**"],
      context_doc_ids: ["doc-api-contracts"],
      assigned_agent_id: null,
      preferred_provider: "antigravity",
      kanban_column: "ready",
      position_x: 700,
      position_y: 60,
      version: 1,
      metadata: {
        acceptance_criteria: "All 17 MCP tools enforce bounded discovery and lease checks.",
        role_tag: "mcp-engineer",
        runtime_hint: "antigravity-mcp",
      },
      created_at: iso(-4000),
      updated_at: iso(-1000),
    },
    {
      id: "t-server-api",
      workspace_id: wsId,
      title: "Axum Control Plane & WS Stream",
      description: "Build /api/v1/* endpoints, /ws/events catchup stream, and static console serving.",
      status: "in_review",
      priority: 7,
      isolation_mode: "shared_lock",
      approval_policy: "on_complete",
      discovery_policy: {
        mode: "channel_scoped",
        allowed_peer_ids: [],
        allowed_channels: ["wave:1"],
        max_messages_per_run: 20,
        allow_direct_peer_messaging: true,
      },
      write_scope: ["crates/lokiro-server/**"],
      read_scope: ["crates/lokiro-core/**", "crates/lokiro-store/**"],
      context_doc_ids: ["doc-api-contracts"],
      assigned_agent_id: "agent-codex-app",
      preferred_provider: "codex",
      kanban_column: "in_review",
      position_x: 700,
      position_y: 260,
      version: 5,
      metadata: {
        acceptance_criteria: "WebSocket stream delivers after_seq catchup without gaps.",
        role_tag: "api-engineer",
        runtime_hint: "codex-app-server",
        group_id: "backend-api",
        allowed_roles: ["mcp-engineer", "security-reviewer"],
      },
      created_at: iso(-3600),
      updated_at: iso(-200),
    },
    {
      id: "t-e2e-audit",
      workspace_id: wsId,
      title: "Security & E2E Smoke Audit",
      description: "Verify ToS compliance, zero leaked OAuth tokens, and full E2E mock workflow execution.",
      status: "backlog",
      priority: 5,
      isolation_mode: "read_only",
      approval_policy: "always",
      discovery_policy: {
        mode: "workspace_wide",
        allowed_peer_ids: [],
        allowed_channels: ["workspace:run"],
        max_messages_per_run: 10,
        allow_direct_peer_messaging: false,
      },
      write_scope: [],
      read_scope: ["crates/**", "web/**"],
      context_doc_ids: ["doc-arch-invariants", "doc-ui-guidelines"],
      assigned_agent_id: null,
      preferred_provider: "gemini",
      kanban_column: "backlog",
      position_x: 1020,
      position_y: 160,
      version: 1,
      metadata: {
        acceptance_criteria: "Zero compliance violations; E2E smoke test green.",
        role_tag: "security-reviewer",
        runtime_hint: "gemini-api",
      },
      created_at: iso(-3000),
      updated_at: iso(-3000),
    },
  ];

  const edges: TaskEdge[] = [
    {
      id: "e-1",
      workspace_id: wsId,
      from_task_id: "t-core-dto",
      to_task_id: "t-sqlite-store",
      kind: "hard_dependency",
      condition: null,
      created_at: iso(-5000),
    },
    {
      id: "e-2",
      workspace_id: wsId,
      from_task_id: "t-core-dto",
      to_task_id: "t-runtime-adapters",
      kind: "hard_dependency",
      condition: null,
      created_at: iso(-5000),
    },
    {
      id: "e-3",
      workspace_id: wsId,
      from_task_id: "t-sqlite-store",
      to_task_id: "t-mcp-tools",
      kind: "artifact_handoff",
      condition: "migrations + store traits ready",
      created_at: iso(-4500),
    },
    {
      id: "e-4",
      workspace_id: wsId,
      from_task_id: "t-runtime-adapters",
      to_task_id: "t-server-api",
      kind: "artifact_handoff",
      condition: "RuntimeAdapter traits ready",
      created_at: iso(-4400),
    },
    {
      id: "e-5",
      workspace_id: wsId,
      from_task_id: "t-sqlite-store",
      to_task_id: "t-server-api",
      kind: "soft_context",
      condition: null,
      created_at: iso(-4300),
    },
    {
      id: "e-6",
      workspace_id: wsId,
      from_task_id: "t-mcp-tools",
      to_task_id: "t-e2e-audit",
      kind: "hard_dependency",
      condition: null,
      created_at: iso(-4000),
    },
    {
      id: "e-7",
      workspace_id: wsId,
      from_task_id: "t-server-api",
      to_task_id: "t-e2e-audit",
      kind: "hard_dependency",
      condition: null,
      created_at: iso(-4000),
    },
  ];

  const initialPlan = compilePlanLocally(wsId, tasks, edges, docs, {
    entry_task_ids: ["t-sqlite-store", "t-runtime-adapters"],
    include_pinned_context: true,
  });
  const historyPlan = compilePlanLocally(wsId, [tasks[0]], [], docs, {
    entry_task_ids: ["t-core-dto"],
    include_pinned_context: true,
  });

  const runId = "run-demo-01";
  const historyRunId = "run-demo-00";
  const runs: WorkflowRun[] = [
    {
      id: runId,
      workspace_id: wsId,
      plan_hash: initialPlan.plan_hash,
      compiled_plan: initialPlan,
      status: "running",
      current_wave: 0,
      triggered_by: "human_director",
      started_at: iso(-600),
      finished_at: null,
      created_at: iso(-610),
    },
    {
      id: historyRunId,
      workspace_id: wsId,
      plan_hash: historyPlan.plan_hash,
      compiled_plan: historyPlan,
      status: "completed",
      current_wave: 0,
      triggered_by: "human_director",
      started_at: iso(-5350),
      finished_at: iso(-2400),
      created_at: iso(-5380),
    },
  ];

  const runSteps: Record<string, RunStep[]> = {
    [historyRunId]: [
      {
        id: "step-hist-1",
        run_id: historyRunId,
        task_id: "t-core-dto",
        wave_index: 0,
        lane_index: 0,
        agent_id: "agent-antigravity",
        status: "done",
        provider: "antigravity",
        transport: "antigravity_conversation",
        requested_model: "gemini-4-hydrogen-high",
        effective_model: "pro",
        actual_model: "gemini-2.5-pro",
        fallback_from: "gemini-4-hydrogen-high",
        fallback_used: true,
        fallback_reason: "Requested model unavailable in ConversationService; fell back to pro tier",
        diff_summary: "crates/lokiro-core/src/compiler.rs | 184 +++",
        handoff_summary: "Core DTOs & DAG compiler completed with full unit test coverage.",
        started_at: iso(-5340),
        finished_at: iso(-2400),
      },
    ],
    [runId]: [
      {
        id: "step-1",
        run_id: runId,
        task_id: "t-sqlite-store",
        wave_index: 0,
        lane_index: 0,
        agent_id: null,
        status: "ready",
        worktree_path: ".lokiro/worktrees/run-demo/t-sqlite",
      },
      {
        id: "step-2",
        run_id: runId,
        task_id: "t-runtime-adapters",
        wave_index: 0,
        lane_index: 1,
        agent_id: "agent-codex-app",
        status: "running",
        worktree_path: ".lokiro/worktrees/run-demo/t-runtim",
        started_at: iso(-400),
      },
      {
        id: "step-3",
        run_id: runId,
        task_id: "t-mcp-tools",
        wave_index: 1,
        lane_index: 0,
        status: "backlog",
      },
      {
        id: "step-4",
        run_id: runId,
        task_id: "t-server-api",
        wave_index: 2,
        lane_index: 0,
        agent_id: "agent-codex-app",
        status: "in_review",
        diff_summary: "crates/lokiro-server/src/routes.rs | 214 +++",
        handoff_summary: "REST routes & WebSocket /ws/events catchup implemented; awaiting approval.",
      },
      {
        id: "step-5",
        run_id: runId,
        task_id: "t-e2e-audit",
        wave_index: 3,
        lane_index: 0,
        status: "backlog",
      },
    ],
  };

  const agents: AgentInfo[] = [
    {
      id: "agent-antigravity",
      workspace_id: wsId,
      name: "antigravity-ide-session",
      provider: "antigravity",
      transport: "mcp_streamable_http",
      status: "idle",
      capabilities: ["rust-architect", "mcp-engineer", "frontend"],
      current_task_id: null,
      last_heartbeat_at: iso(-12),
      metadata: { client: "Antigravity IDE", mcp_version: "2025-03-26" },
      registered_at: iso(-3600),
    },
    {
      id: "agent-codex-app",
      workspace_id: wsId,
      name: "codex-app-server-1",
      provider: "codex",
      transport: "codex_app_server",
      status: "busy",
      capabilities: ["runtime-engineer", "storage-engineer", "api-engineer"],
      current_task_id: "t-runtime-adapters",
      last_heartbeat_at: iso(-5),
      metadata: { sandbox: "workspace-write", thread_id: "thr_91f2" },
      registered_at: iso(-1800),
    },
    {
      id: "agent-gemini-audit",
      workspace_id: wsId,
      name: "gemini-security-auditor",
      provider: "gemini",
      transport: "gemini_api",
      status: "idle",
      capabilities: ["security-reviewer", "read-only-audit"],
      current_task_id: null,
      last_heartbeat_at: iso(-45),
      metadata: { model: "gemini-2.5-pro" },
      registered_at: iso(-1200),
    },
  ];

  const leases: FileLease[] = [
    {
      id: "lease-1",
      workspace_id: wsId,
      run_id: runId,
      task_id: "t-server-api",
      agent_id: "agent-codex-app",
      glob_pattern: "crates/lokiro-server/**",
      exclusive: true,
      acquired_at: iso(-350),
      expires_at: iso(250),
    },
  ];

  const channels: DiscussionChannel[] = [
    {
      id: "ch-wave-0",
      workspace_id: wsId,
      run_id: runId,
      name: "wave:0",
      topic: "Wave 0 parallel coordination: SQLite WAL Store & Runtime Adapters",
      participant_task_ids: ["t-sqlite-store", "t-runtime-adapters"],
      message_budget: 20,
      created_at: iso(-600),
    },
    {
      id: "ch-handoff-api",
      workspace_id: wsId,
      run_id: runId,
      name: "handoff:t-mcp-tools->t-server-api",
      topic: "Contract sync between rmcp mount & Axum router",
      participant_task_ids: ["t-mcp-tools", "t-server-api"],
      message_budget: 12,
      created_at: iso(-450),
    },
  ];

  const messages: Record<string, DiscussionMessage[]> = {
    "ch-wave-0": [
      {
        id: "msg-1",
        channel_id: "ch-wave-0",
        workspace_id: wsId,
        sender_id: "agent-codex-app",
        sender_name: "codex-app-server-1",
        sender_type: "agent",
        task_id: "t-runtime-adapters",
        content:
          "Executing inside .lokiro/worktrees/run-demo/t-runtim. Will emit AdapterEvent::OutputDelta and forward commandExecution approvals to HITL queue.",
        created_at: iso(-380),
      },
      {
        id: "msg-2",
        channel_id: "ch-wave-0",
        workspace_id: wsId,
        sender_id: "human_director",
        sender_name: "Human Director",
        sender_type: "human_director",
        content:
          "Keep CodexAppServer JSON-RPC approval payloads explicit with cwd and command array so the Approvals Queue renders them cleanly.",
        created_at: iso(-290),
      },
      {
        id: "msg-3",
        channel_id: "ch-wave-0",
        workspace_id: wsId,
        sender_id: "agent-codex-app",
        sender_name: "codex-app-server-1",
        sender_type: "agent",
        task_id: "t-runtime-adapters",
        content:
          "Acknowledged. Included command, cwd, and sandbox_policy in ApprovalKind::CommandExecution payload.",
        reply_to_id: "msg-2",
        created_at: iso(-240),
      },
    ],
    "ch-handoff-api": [
      {
        id: "msg-4",
        channel_id: "ch-handoff-api",
        workspace_id: wsId,
        sender_id: "agent-antigravity",
        sender_name: "antigravity-ide-session",
        sender_type: "agent",
        task_id: "t-mcp-tools",
        content: "StreamableHttpService mounts cleanly on /mcp via nest_service without touching /api/v1.",
        created_at: iso(-210),
      },
    ],
  };

  const approvals: ApprovalRequest[] = [
    {
      id: "app-cmd-1",
      workspace_id: wsId,
      run_id: runId,
      task_id: "t-runtime-adapters",
      agent_id: "agent-codex-app",
      kind: "command_execution",
      title: "Codex App-Server: Run git worktree integration test",
      description:
        "codex app-server requested approval for item/commandExecution/requestApproval inside worktree.",
      payload: {
        rpc_id: 99,
        method: "item/commandExecution/requestApproval",
        command: ["cargo", "test", "-p", "lokiro-runtime", "--", "worktree"],
        cwd: "D:/workspace/lokiro/.lokiro/worktrees/run-demo/t-runtim",
        reason: "Verify real temp git repository worktree create, edit, diff, and cleanup.",
      },
      status: "pending",
      created_at: iso(-120),
    },
    {
      id: "app-patch-1",
      workspace_id: wsId,
      run_id: runId,
      task_id: "t-server-api",
      agent_id: "agent-codex-app",
      kind: "context_patch",
      title: "Patch Master Context: api-contracts (v2 -> v3)",
      description: "Document dispatch_mock_agents option on POST /api/v1/workspaces/:id/runs",
      payload: {
        proposal_id: "prop-1",
        doc_id: "doc-api-contracts",
        base_version: 2,
        diff_summary: "Add dispatch_mock_agents field documentation",
      },
      status: "pending",
      created_at: iso(-295),
    },
    {
      id: "app-handoff-1",
      workspace_id: wsId,
      run_id: runId,
      task_id: "t-server-api",
      agent_id: "agent-codex-app",
      kind: "task_completion",
      title: "Handoff Review: Axum Control Plane & WS Stream",
      description: "Task policy is OnComplete. Review diff summary before unlocking downstream audit task.",
      payload: {
        diff_summary: "crates/lokiro-server/src/routes.rs | 214 +++\ncrates/lokiro-server/src/ws.rs | 98 +++",
        handoff_summary: "Implemented all /api/v1/* endpoints and /ws/events catchup broadcaster.",
        worktree_branch: "lokiro/run-demo/t-server",
      },
      status: "pending",
      created_at: iso(-90),
    },
  ];

  const auditEvents: AuditEvent[] = [
    {
      seq: 1,
      id: "evt-hist-1",
      workspace_id: wsId,
      run_id: historyRunId,
      task_id: "t-core-dto",
      agent_id: "agent-antigravity",
      event_type: "orchestrator.step_dispatched",
      actor: "system",
      payload: {
        provider: "antigravity",
        transport: "antigravity_conversation",
        model: "gemini-4-hydrogen-high",
        requested_model: "gemini-4-hydrogen-high",
        effort: "high",
        agent_id: "agent-antigravity",
      },
      created_at: iso(-5340),
    },
    {
      seq: 2,
      id: "evt-hist-2",
      workspace_id: wsId,
      run_id: historyRunId,
      task_id: "t-core-dto",
      agent_id: "agent-antigravity",
      event_type: "task.progress",
      actor: "agent:agent-antigravity",
      payload: {
        percent: 30,
        message:
          "Started Antigravity conversation conv-agy-9f1a2b with model pro (fallback from gemini-4-hydrogen-high) (Lokiro: Core DTOs & DAG Compiler)",
        requested_model: "gemini-4-hydrogen-high",
        effective_model: "pro",
        fallback_from: "gemini-4-hydrogen-high",
        fallback_used: true,
        fallback_reason: "Requested model unavailable in ConversationService; fell back to pro tier",
      },
      created_at: iso(-5330),
    },
    {
      seq: 3,
      id: "evt-hist-3",
      workspace_id: wsId,
      run_id: historyRunId,
      task_id: "t-core-dto",
      agent_id: "agent-antigravity",
      event_type: "task.conversation_state",
      actor: "agent:agent-antigravity",
      payload: {
        phase: "executing",
        conversation_id: "conv-agy-9f1a2b",
        provider: "antigravity",
        model: "pro",
        requested_model: "gemini-4-hydrogen-high",
        effective_model: "pro",
        actual_model: "gemini-2.5-pro",
        fallback_from: "gemini-4-hydrogen-high",
        fallback_used: true,
        fallback_reason: "Requested model unavailable in ConversationService; fell back to pro tier",
        run_state: "RUN_STATE_IDLE",
        summary: "Core DTOs & DAG compiler completed and verified.",
      },
      created_at: iso(-2410),
    },
    {
      seq: 4,
      id: "evt-hist-4",
      workspace_id: wsId,
      run_id: historyRunId,
      task_id: "t-core-dto",
      agent_id: "agent-antigravity",
      event_type: "run.step_completed",
      actor: "agent:agent-antigravity",
      payload: {
        task_status: "done",
        actual_model: "gemini-2.5-pro",
        effective_model: "pro",
        requested_model: "gemini-4-hydrogen-high",
        fallback_from: "gemini-4-hydrogen-high",
        fallback_used: true,
        handoff_summary: "Core DTOs & DAG compiler completed with full unit test coverage.",
      },
      created_at: iso(-2400),
    },
    {
      seq: 5,
      id: "evt-1",
      workspace_id: wsId,
      run_id: runId,
      event_type: "run.compiled",
      actor: "human_director",
      payload: { plan_hash: initialPlan.plan_hash, waves: initialPlan.waves.length },
      created_at: iso(-610),
    },
    {
      seq: 6,
      id: "evt-2",
      workspace_id: wsId,
      run_id: runId,
      event_type: "run.started",
      actor: "human_director",
      payload: { entry_task_ids: ["t-sqlite-store", "t-runtime-adapters"] },
      created_at: iso(-600),
    },
    {
      seq: 7,
      id: "evt-3",
      workspace_id: wsId,
      run_id: runId,
      event_type: "run.wave_started",
      actor: "system",
      payload: { wave_index: 0, parallel_lanes: 2 },
      created_at: iso(-595),
    },
    {
      seq: 8,
      id: "evt-4",
      workspace_id: wsId,
      run_id: runId,
      task_id: "t-runtime-adapters",
      agent_id: "agent-codex-app",
      event_type: "worktree.created",
      actor: "agent:agent-codex-app",
      payload: { branch: "lokiro/run-demo/t-runtim", path: ".lokiro/worktrees/run-demo/t-runtim" },
      created_at: iso(-420),
    },
    {
      seq: 9,
      id: "evt-5",
      workspace_id: wsId,
      run_id: runId,
      task_id: "t-runtime-adapters",
      agent_id: "agent-codex-app",
      event_type: "orchestrator.step_dispatched",
      actor: "system",
      payload: {
        provider: "codex",
        transport: "codex_app_server",
        model: "codex/gpt-6.2-sol",
        requested_model: "codex/gpt-6.2-sol",
        effort: "high",
        agent_id: "agent-codex-app",
      },
      created_at: iso(-410),
    },
    {
      seq: 10,
      id: "evt-5b",
      workspace_id: wsId,
      run_id: runId,
      task_id: "t-runtime-adapters",
      agent_id: "agent-codex-app",
      event_type: "task.claimed",
      actor: "agent:agent-codex-app",
      payload: { task_id: "t-runtime-adapters", status: "claimed" },
      created_at: iso(-400),
    },
    {
      seq: 11,
      id: "evt-6",
      workspace_id: wsId,
      run_id: runId,
      task_id: "t-runtime-adapters",
      agent_id: "agent-codex-app",
      event_type: "discussion.message_posted",
      actor: "agent:agent-codex-app",
      payload: { channel: "wave:0", message_id: "msg-1" },
      created_at: iso(-380),
    },
    {
      seq: 12,
      id: "evt-7",
      workspace_id: wsId,
      run_id: runId,
      task_id: "t-server-api",
      agent_id: "agent-codex-app",
      event_type: "lease.acquired",
      actor: "agent:agent-codex-app",
      payload: { lease_id: "lease-1", glob_pattern: "crates/lokiro-server/**", exclusive: true },
      created_at: iso(-350),
    },
    {
      seq: 13,
      id: "evt-8",
      workspace_id: wsId,
      run_id: runId,
      task_id: "t-server-api",
      agent_id: "agent-codex-app",
      event_type: "context.patch_proposed",
      actor: "agent:agent-codex-app",
      payload: { proposal_id: "prop-1", doc_id: "doc-api-contracts", base_version: 2 },
      created_at: iso(-300),
    },
    {
      seq: 14,
      id: "evt-9",
      workspace_id: wsId,
      run_id: runId,
      event_type: "discussion.message_posted",
      actor: "human_director",
      payload: { channel: "wave:0", sender_type: "human_director", message_id: "msg-2" },
      created_at: iso(-290),
    },
    {
      seq: 15,
      id: "evt-10",
      workspace_id: wsId,
      run_id: runId,
      task_id: "t-runtime-adapters",
      agent_id: "agent-codex-app",
      event_type: "task.progress",
      actor: "agent:agent-codex-app",
      payload: { percent: 65, message: "CodexAppServer JSON-RPC bridge & WorktreeManager implemented" },
      created_at: iso(-180),
    },
    {
      seq: 16,
      id: "evt-11",
      workspace_id: wsId,
      run_id: runId,
      task_id: "t-runtime-adapters",
      agent_id: "agent-codex-app",
      event_type: "approval.requested",
      actor: "agent:agent-codex-app",
      payload: { approval_id: "app-cmd-1", kind: "command_execution", title: "Run git worktree integration test" },
      created_at: iso(-120),
    },
  ];

  const connectors: ConnectorsStatusResponse = {
    mcp_http_url: "http://127.0.0.1:8787/mcp",
    antigravity_config_path: ".agents/mcp_config.json",
    antigravity_configured: false,
    antigravity_config_json: JSON.stringify(
      {
        mcpServers: {
          lokiro: {
            serverUrl: "http://127.0.0.1:8787/mcp",
          },
        },
      },
      null,
      2
    ),
    codex_mcp_add_command: "codex mcp add lokiro --url http://127.0.0.1:8787/mcp",
    runtimes: [
      { name: "git", available: true, version: "git version 2.47.1", path: "git" },
      { name: "codex", available: true, version: "codex-cli 0.x", path: "codex" },
      { name: "agy", available: true, version: "agy-cli", path: "agy" },
    ],
    env_keys: {
      OPENAI_API_KEY: false,
      GEMINI_API_KEY: false,
    },
    profiles: [
      {
        id: "prof-agy-neon",
        workspace_id: wsId,
        name: "Antigravity Architect (High)",
        provider: "antigravity",
        transport: "mcp_streamable_http",
        model: "gemini-4-neon-high",
        effort: "high",
        roles: ["architect", "reviewer"],
        mcp_server_name: "lokiro",
        custom_mcp_url: null,
        extra_config: {},
        enabled: true,
        created_at: iso(-3600),
        updated_at: iso(-3600),
      },
      {
        id: "prof-codex-sol",
        workspace_id: wsId,
        name: "Codex Sol Implementer",
        provider: "codex",
        transport: "codex_app_server",
        model: "codex/gpt-6.2-sol",
        effort: "high",
        roles: ["backend", "tests"],
        mcp_server_name: "lokiro",
        custom_mcp_url: null,
        extra_config: {},
        enabled: true,
        created_at: iso(-1800),
        updated_at: iso(-1800),
      },
    ],
    provider_presets: DEFAULT_PROVIDER_PRESETS,
  };

  const makeUsage = (spec: {
    id: string;
    run_id?: string | null;
    task_id?: string | null;
    agent_id?: string | null;
    provider: LlmUsageRecord["provider"];
    transport: LlmUsageRecord["transport"];
    model: string;
    phase: string;
    input_tokens: number;
    cache_read_tokens: number;
    cache_write_tokens: number;
    output_tokens: number;
    thinking_tokens: number;
    ttft_ms: number;
    streaming_ms: number;
    duration_ms: number;
    tool_calls_count: number;
    tool_exec_ms: number;
    estimated?: boolean;
    offsetSec: number;
  }): LlmUsageRecord => {
    const { costUsd, savingsUsd } = estimateUsageCost(
      spec.model,
      spec.input_tokens,
      spec.cache_read_tokens,
      spec.cache_write_tokens,
      spec.output_tokens
    );
    const totalIn =
      spec.input_tokens + spec.cache_read_tokens + spec.cache_write_tokens;
    return {
      id: spec.id,
      workspace_id: wsId,
      run_id: spec.run_id ?? null,
      task_id: spec.task_id ?? null,
      step_id: null,
      agent_id: spec.agent_id ?? null,
      provider: spec.provider,
      transport: spec.transport,
      model: spec.model,
      phase: spec.phase,
      input_tokens: spec.input_tokens,
      cache_read_tokens: spec.cache_read_tokens,
      cache_write_tokens: spec.cache_write_tokens,
      output_tokens: spec.output_tokens,
      thinking_tokens: spec.thinking_tokens,
      context_window: defaultContextWindow(spec.model),
      context_used_tokens: totalIn + spec.output_tokens,
      ttft_ms: spec.ttft_ms,
      streaming_ms: spec.streaming_ms,
      duration_ms: spec.duration_ms,
      tool_calls_count: spec.tool_calls_count,
      tool_exec_ms: spec.tool_exec_ms,
      cost_usd: costUsd,
      cache_savings_usd: savingsUsd,
      estimated: spec.estimated ?? false,
      metadata: {},
      created_at: iso(spec.offsetSec),
    };
  };

  const day = 86400;
  const usageRecords: LlmUsageRecord[] = [
    // Today (active & completed workflow runs)
    makeUsage({
      id: "use-01",
      run_id: runId,
      task_id: "t-runtime-adapters",
      agent_id: "agent-codex-app",
      provider: "codex",
      transport: "codex_app_server",
      model: "codex/gpt-6.2-sol",
      phase: "executing",
      input_tokens: 4200,
      cache_read_tokens: 28400,
      cache_write_tokens: 1800,
      output_tokens: 3420,
      thinking_tokens: 1180,
      ttft_ms: 580,
      streaming_ms: 14200,
      duration_ms: 18900,
      tool_calls_count: 6,
      tool_exec_ms: 4120,
      offsetSec: -180,
    }),
    makeUsage({
      id: "use-02",
      run_id: runId,
      task_id: "t-server-api",
      agent_id: "agent-codex-app",
      provider: "codex",
      transport: "codex_app_server",
      model: "codex/gpt-6.2-sol",
      phase: "executing",
      input_tokens: 2650,
      cache_read_tokens: 34800,
      cache_write_tokens: 900,
      output_tokens: 2890,
      thinking_tokens: 840,
      ttft_ms: 490,
      streaming_ms: 11800,
      duration_ms: 15200,
      tool_calls_count: 5,
      tool_exec_ms: 2910,
      offsetSec: -340,
    }),
    makeUsage({
      id: "use-03",
      run_id: runId,
      task_id: "t-mcp-tools",
      agent_id: "agent-antigravity",
      provider: "antigravity",
      transport: "antigravity_conversation",
      model: "gemini-4-neon",
      phase: "executing",
      input_tokens: 3100,
      cache_read_tokens: 41200,
      cache_write_tokens: 2200,
      output_tokens: 4150,
      thinking_tokens: 1620,
      ttft_ms: 420,
      streaming_ms: 15600,
      duration_ms: 19400,
      tool_calls_count: 7,
      tool_exec_ms: 3380,
      offsetSec: -510,
    }),
    makeUsage({
      id: "use-04",
      run_id: historyRunId,
      task_id: "t-core-dto",
      agent_id: "agent-antigravity",
      provider: "antigravity",
      transport: "antigravity_conversation",
      model: "gemini-4-neon",
      phase: "executing",
      input_tokens: 5800,
      cache_read_tokens: 18600,
      cache_write_tokens: 3400,
      output_tokens: 3780,
      thinking_tokens: 1410,
      ttft_ms: 640,
      streaming_ms: 14900,
      duration_ms: 18600,
      tool_calls_count: 4,
      tool_exec_ms: 3060,
      offsetSec: -2500,
    }),
    makeUsage({
      id: "use-05",
      run_id: historyRunId,
      task_id: "t-core-dto",
      agent_id: "agent-antigravity",
      provider: "antigravity",
      transport: "antigravity_conversation",
      model: "gemini-4-neon",
      phase: "decomposing",
      input_tokens: 7200,
      cache_read_tokens: 9400,
      cache_write_tokens: 4600,
      output_tokens: 1960,
      thinking_tokens: 680,
      ttft_ms: 820,
      streaming_ms: 8400,
      duration_ms: 10300,
      tool_calls_count: 3,
      tool_exec_ms: 1080,
      offsetSec: -5300,
    }),
    makeUsage({
      id: "use-06",
      task_id: "t-e2e-audit",
      agent_id: "agent-gemini-audit",
      provider: "gemini",
      transport: "gemini_api",
      model: "gemini-2.5-flash",
      phase: "executing",
      input_tokens: 2100,
      cache_read_tokens: 24900,
      cache_write_tokens: 0,
      output_tokens: 1640,
      thinking_tokens: 410,
      ttft_ms: 310,
      streaming_ms: 5900,
      duration_ms: 7200,
      tool_calls_count: 2,
      tool_exec_ms: 990,
      offsetSec: -6800,
    }),
    // Day -1 to Day -6 (last 7 days)
    makeUsage({
      id: "use-07",
      task_id: "t-sqlite-store",
      agent_id: "agent-codex-app",
      provider: "codex",
      transport: "codex_api",
      model: "codex/gpt-6.2-sol",
      phase: "executing",
      input_tokens: 3400,
      cache_read_tokens: 29800,
      cache_write_tokens: 1200,
      output_tokens: 2740,
      thinking_tokens: 920,
      ttft_ms: 540,
      streaming_ms: 11200,
      duration_ms: 14100,
      tool_calls_count: 4,
      tool_exec_ms: 2360,
      offsetSec: -1 * day - 1200,
    }),
    makeUsage({
      id: "use-08",
      task_id: "t-server-api",
      agent_id: "agent-codex-app",
      provider: "claude",
      transport: "mcp_streamable_http",
      model: "claude-sonnet-4",
      phase: "mcp_reported",
      input_tokens: 2900,
      cache_read_tokens: 38200,
      cache_write_tokens: 4100,
      output_tokens: 2480,
      thinking_tokens: 790,
      ttft_ms: 760,
      streaming_ms: 12400,
      duration_ms: 15800,
      tool_calls_count: 5,
      tool_exec_ms: 2640,
      offsetSec: -1 * day - 4800,
    }),
    makeUsage({
      id: "use-09",
      task_id: "t-mcp-tools",
      agent_id: "agent-antigravity",
      provider: "antigravity",
      transport: "antigravity_cli",
      model: "gemini-4-neon",
      phase: "executing",
      input_tokens: 2400,
      cache_read_tokens: 31600,
      cache_write_tokens: 1400,
      output_tokens: 3120,
      thinking_tokens: 1050,
      ttft_ms: 480,
      streaming_ms: 11800,
      duration_ms: 14600,
      tool_calls_count: 4,
      tool_exec_ms: 2320,
      offsetSec: -2 * day - 3000,
    }),
    makeUsage({
      id: "use-10",
      task_id: "t-runtime-adapters",
      agent_id: "agent-codex-app",
      provider: "codex",
      transport: "codex_exec",
      model: "codex/gpt-6.2-sol",
      phase: "decomposing",
      input_tokens: 5100,
      cache_read_tokens: 15400,
      cache_write_tokens: 2200,
      output_tokens: 1850,
      thinking_tokens: 540,
      ttft_ms: 690,
      streaming_ms: 7800,
      duration_ms: 9900,
      tool_calls_count: 2,
      tool_exec_ms: 1410,
      offsetSec: -2 * day - 9600,
    }),
    makeUsage({
      id: "use-11",
      task_id: "t-e2e-audit",
      agent_id: "agent-gemini-audit",
      provider: "gemini",
      transport: "gemini_api",
      model: "gemini-2.5-flash",
      phase: "executing",
      input_tokens: 1950,
      cache_read_tokens: 19200,
      cache_write_tokens: 0,
      output_tokens: 1490,
      thinking_tokens: 320,
      ttft_ms: 290,
      streaming_ms: 4900,
      duration_ms: 6100,
      tool_calls_count: 2,
      tool_exec_ms: 910,
      offsetSec: -3 * day - 2100,
    }),
    makeUsage({
      id: "use-12",
      task_id: "t-core-dto",
      agent_id: "agent-antigravity",
      provider: "antigravity",
      transport: "antigravity_conversation",
      model: "gemini-4-neon",
      phase: "executing",
      input_tokens: 1850,
      cache_read_tokens: 27400,
      cache_write_tokens: 800,
      output_tokens: 2210,
      thinking_tokens: 710,
      ttft_ms: 450,
      streaming_ms: 9200,
      duration_ms: 11300,
      tool_calls_count: 3,
      tool_exec_ms: 1650,
      offsetSec: -4 * day - 5400,
    }),
    makeUsage({
      id: "use-13",
      task_id: "t-server-api",
      agent_id: "agent-codex-app",
      provider: "claude",
      transport: "mcp_streamable_http",
      model: "claude-sonnet-4",
      phase: "mcp_reported",
      input_tokens: 1700,
      cache_read_tokens: 44600,
      cache_write_tokens: 2600,
      output_tokens: 2190,
      thinking_tokens: 610,
      ttft_ms: 710,
      streaming_ms: 10900,
      duration_ms: 13600,
      tool_calls_count: 4,
      tool_exec_ms: 1990,
      offsetSec: -5 * day - 3600,
    }),
    makeUsage({
      id: "use-14",
      task_id: "t-sqlite-store",
      agent_id: "agent-codex-app",
      provider: "codex",
      transport: "codex_app_server",
      model: "codex/gpt-6.2-sol",
      phase: "executing",
      input_tokens: 3200,
      cache_read_tokens: 22100,
      cache_write_tokens: 1500,
      output_tokens: 2560,
      thinking_tokens: 820,
      ttft_ms: 560,
      streaming_ms: 10400,
      duration_ms: 13200,
      tool_calls_count: 4,
      tool_exec_ms: 2240,
      offsetSec: -6 * day - 1800,
    }),
    // Older 30d history (Day -8 to Day -24)
    makeUsage({
      id: "use-15",
      task_id: "t-runtime-adapters",
      agent_id: "agent-antigravity",
      provider: "antigravity",
      transport: "antigravity_conversation",
      model: "gemini-4-neon",
      phase: "executing",
      input_tokens: 4600,
      cache_read_tokens: 24200,
      cache_write_tokens: 2400,
      output_tokens: 3180,
      thinking_tokens: 1120,
      ttft_ms: 510,
      streaming_ms: 12100,
      duration_ms: 15100,
      tool_calls_count: 5,
      tool_exec_ms: 2490,
      offsetSec: -8 * day - 4200,
    }),
    makeUsage({
      id: "use-16",
      task_id: "t-mcp-tools",
      agent_id: "agent-codex-app",
      provider: "codex",
      transport: "codex_api",
      model: "codex/gpt-6.2-sol",
      phase: "executing",
      input_tokens: 3900,
      cache_read_tokens: 19600,
      cache_write_tokens: 1100,
      output_tokens: 2340,
      thinking_tokens: 760,
      ttft_ms: 610,
      streaming_ms: 9800,
      duration_ms: 12400,
      tool_calls_count: 3,
      tool_exec_ms: 1990,
      offsetSec: -10 * day - 2900,
    }),
    makeUsage({
      id: "use-17",
      task_id: "t-e2e-audit",
      agent_id: "agent-gemini-audit",
      provider: "gemini",
      transport: "gemini_api",
      model: "gemini-2.5-flash",
      phase: "executing",
      input_tokens: 2400,
      cache_read_tokens: 14800,
      cache_write_tokens: 0,
      output_tokens: 1380,
      thinking_tokens: 290,
      ttft_ms: 340,
      streaming_ms: 4600,
      duration_ms: 5800,
      tool_calls_count: 2,
      tool_exec_ms: 860,
      offsetSec: -12 * day - 5100,
    }),
    makeUsage({
      id: "use-18",
      task_id: "t-server-api",
      agent_id: "agent-codex-app",
      provider: "claude",
      transport: "mcp_streamable_http",
      model: "claude-sonnet-4",
      phase: "mcp_reported",
      input_tokens: 3800,
      cache_read_tokens: 28900,
      cache_write_tokens: 3200,
      output_tokens: 2640,
      thinking_tokens: 740,
      ttft_ms: 820,
      streaming_ms: 12800,
      duration_ms: 16200,
      tool_calls_count: 4,
      tool_exec_ms: 2580,
      offsetSec: -14 * day - 1600,
    }),
    makeUsage({
      id: "use-19",
      task_id: "t-core-dto",
      agent_id: "agent-antigravity",
      provider: "antigravity",
      transport: "antigravity_cli",
      model: "gemini-4-neon",
      phase: "decomposing",
      input_tokens: 6100,
      cache_read_tokens: 11200,
      cache_write_tokens: 3800,
      output_tokens: 2150,
      thinking_tokens: 890,
      ttft_ms: 780,
      streaming_ms: 9100,
      duration_ms: 11400,
      tool_calls_count: 3,
      tool_exec_ms: 1520,
      offsetSec: -16 * day - 3400,
    }),
    makeUsage({
      id: "use-20",
      task_id: "t-sqlite-store",
      agent_id: "agent-codex-app",
      provider: "codex",
      transport: "codex_app_server",
      model: "codex/gpt-6.2-sol",
      phase: "executing",
      input_tokens: 4500,
      cache_read_tokens: 17400,
      cache_write_tokens: 1900,
      output_tokens: 2910,
      thinking_tokens: 950,
      ttft_ms: 630,
      streaming_ms: 11900,
      duration_ms: 14900,
      tool_calls_count: 5,
      tool_exec_ms: 2370,
      offsetSec: -18 * day - 7200,
    }),
    makeUsage({
      id: "use-21",
      task_id: "t-mcp-tools",
      agent_id: "agent-gemini-audit",
      provider: "gemini",
      transport: "gemini_api",
      model: "gemini-2.5-flash",
      phase: "executing",
      input_tokens: 2800,
      cache_read_tokens: 16400,
      cache_write_tokens: 0,
      output_tokens: 1720,
      thinking_tokens: 410,
      ttft_ms: 360,
      streaming_ms: 5600,
      duration_ms: 7100,
      tool_calls_count: 2,
      tool_exec_ms: 1140,
      offsetSec: -20 * day - 4100,
    }),
    makeUsage({
      id: "use-22",
      task_id: "t-runtime-adapters",
      agent_id: "agent-antigravity",
      provider: "antigravity",
      transport: "antigravity_conversation",
      model: "gemini-4-neon",
      phase: "executing",
      input_tokens: 3400,
      cache_read_tokens: 36800,
      cache_write_tokens: 1800,
      output_tokens: 3340,
      thinking_tokens: 1240,
      ttft_ms: 470,
      streaming_ms: 13200,
      duration_ms: 16400,
      tool_calls_count: 5,
      tool_exec_ms: 2730,
      offsetSec: -22 * day - 1900,
    }),
  ];

  const ws2Tasks: TaskNode[] = [
    {
      id: "t-atlas-ledger",
      workspace_id: ws2Id,
      title: "Idempotent Ledger Settlement Pipeline",
      description:
        "Ensure double-entry settlement writes use idempotency keys and emit reconciliation metrics.",
      status: "running",
      priority: 10,
      isolation_mode: "git_worktree",
      approval_policy: "on_complete",
      discovery_policy: {
        mode: "up_down_only",
        allowed_peer_ids: [],
        allowed_channels: [],
        max_messages_per_run: 20,
        allow_direct_peer_messaging: false,
      },
      write_scope: ["services/ledger/**"],
      read_scope: ["contracts/**"],
      context_doc_ids: ["doc-atlas-spec"],
      assigned_agent_id: "agent-atlas-agy",
      preferred_provider: "antigravity",
      created_by_type: "human",
      created_by_id: "human_director",
      parent_task_id: null,
      kanban_column: "running",
      position_x: 120,
      position_y: 120,
      version: 2,
      metadata: {
        model: "gemini-pro-orchestrator-neon",
        shared_conversation_id: "conv-atlas-ledger-01",
        shared_conversation_provider: "antigravity",
        shared_conversation_transport: "antigravity_conversation",
        acceptance_criteria: "All ledger idempotency and retry tests pass under concurrent load.",
      },
      created_at: iso(-2800),
      updated_at: iso(-55),
    },
    {
      id: "t-atlas-webhook",
      workspace_id: ws2Id,
      title: "Webhook Signature Verification & Replay Guard",
      description:
        "Verify HMAC-SHA256 webhook timestamps with a 5-minute replay window and structured error codes.",
      status: "in_review",
      priority: 8,
      isolation_mode: "git_worktree",
      approval_policy: "on_complete",
      discovery_policy: {
        mode: "up_down_only",
        allowed_peer_ids: [],
        allowed_channels: [],
        max_messages_per_run: 20,
        allow_direct_peer_messaging: false,
      },
      write_scope: ["services/webhooks/**"],
      read_scope: ["contracts/**"],
      context_doc_ids: ["doc-atlas-spec"],
      assigned_agent_id: "agent-atlas-agy",
      preferred_provider: "codex",
      created_by_type: "agent",
      created_by_id: "agent-atlas-agy",
      parent_task_id: "t-atlas-ledger",
      kanban_column: "in_review",
      position_x: 420,
      position_y: 120,
      version: 3,
      metadata: {
        model: "codex/gpt-6.2-sol",
        shared_conversation_id: "conv-atlas-ledger-01",
        shared_context_group: "t-atlas-ledger",
        inherited_parent_title: "Idempotent Ledger Settlement Pipeline",
      },
      created_at: iso(-2200),
      updated_at: iso(-70),
    },
    {
      id: "t-atlas-sdk",
      workspace_id: ws2Id,
      title: "Checkout SDK TypeScript Retry Client",
      description: "Add exponential backoff with jitter for 429/503 responses in the browser SDK.",
      status: "ready",
      priority: 6,
      isolation_mode: "git_worktree",
      approval_policy: "on_complete",
      discovery_policy: {
        mode: "up_down_only",
        allowed_peer_ids: [],
        allowed_channels: [],
        max_messages_per_run: 20,
        allow_direct_peer_messaging: false,
      },
      write_scope: ["packages/checkout-sdk/**"],
      read_scope: [],
      context_doc_ids: [],
      assigned_agent_id: null,
      preferred_provider: "antigravity",
      created_by_type: "human",
      created_by_id: "human_director",
      parent_task_id: null,
      kanban_column: "ready",
      position_x: 120,
      position_y: 300,
      version: 1,
      metadata: {},
      created_at: iso(-1600),
      updated_at: iso(-900),
    },
  ];

  const ws2Edges: TaskEdge[] = [
    {
      id: "e-atlas-1",
      workspace_id: ws2Id,
      from_task_id: "t-atlas-ledger",
      to_task_id: "t-atlas-webhook",
      kind: "hard_dependency",
      condition: null,
      created_at: iso(-2200),
    },
  ];

  const ws2Docs: MasterContextDoc[] = [
    {
      id: "doc-atlas-spec",
      workspace_id: ws2Id,
      slug: "settlement-invariants",
      title: "Atlas Payments Settlement Invariants",
      content:
        "# Atlas Payments\n\n- Every settlement mutation requires a unique `Idempotency-Key`.\n- Webhook HMAC verification must reject timestamps older than 300s.",
      version: 1,
      pinned: true,
      tags: ["payments", "security"],
      updated_by: "human_director",
      created_at: iso(-5000),
      updated_at: iso(-5000),
    },
  ];

  const ws2Plan = compilePlanLocally(ws2Id, ws2Tasks, ws2Edges, ws2Docs, {
    entry_task_ids: ["t-atlas-ledger"],
    include_pinned_context: true,
  });
  const ws2RunId = "run-atlas-01";
  const ws2Runs: WorkflowRun[] = [
    {
      id: ws2RunId,
      workspace_id: ws2Id,
      plan_hash: ws2Plan.plan_hash,
      compiled_plan: ws2Plan,
      status: "running",
      current_wave: 0,
      triggered_by: "human_director",
      started_at: iso(-420),
      finished_at: null,
      created_at: iso(-430),
    },
  ];
  const ws2Channels: DiscussionChannel[] = [
    {
      id: "ch-atlas-ledger",
      workspace_id: ws2Id,
      run_id: ws2RunId,
      name: "task:t-atlas-ledger",
      topic: "Session channel for Idempotent Ledger Settlement Pipeline",
      participant_task_ids: ["t-atlas-ledger", "t-atlas-webhook"],
      message_budget: 50,
      created_at: iso(-400),
    },
  ];
  const ws2Messages: Record<string, DiscussionMessage[]> = {
    "ch-atlas-ledger": [
      {
        id: "msg-atlas-1",
        channel_id: "ch-atlas-ledger",
        workspace_id: ws2Id,
        sender_id: "agent-atlas-agy",
        sender_name: "antigravity-atlas",
        sender_type: "agent",
        task_id: "t-atlas-ledger",
        content:
          "Isolated in workspace D:/workspace/atlas-payments. Verified idempotency table lock and started ledger replay tests.",
        created_at: iso(-180),
      },
      {
        id: "msg-atlas-2",
        channel_id: "ch-atlas-ledger",
        workspace_id: ws2Id,
        sender_id: "human:Human Director",
        sender_name: "Human Director",
        sender_type: "human_director",
        task_id: "t-atlas-ledger",
        content: "Ensure webhook replay errors return HTTP 401 with structured error code.",
        created_at: iso(-110),
      },
    ],
  };
  const ws2Approvals: ApprovalRequest[] = [
    {
      id: "app-atlas-webhook",
      workspace_id: ws2Id,
      run_id: ws2RunId,
      task_id: "t-atlas-webhook",
      agent_id: "agent-atlas-agy",
      kind: "task_completion",
      title: "Handoff Review: Webhook Signature Verification & Replay Guard",
      description: "HMAC-SHA256 signature verification & replay window tests are green.",
      payload: {
        diff_summary: "services/webhooks/verify.ts | 142 +++",
        handoff_summary: "Implemented constant-time HMAC check and 300s replay cache.",
      },
      status: "pending",
      created_at: iso(-70),
    },
  ];
  const ws2AuditEvents: AuditEvent[] = [
    {
      seq: 101,
      id: "evt-atlas-1",
      workspace_id: ws2Id,
      run_id: ws2RunId,
      task_id: "t-atlas-ledger",
      agent_id: "agent-atlas-agy",
      event_type: "orchestrator.step_dispatched",
      actor: "system",
      payload: {
        provider: "antigravity",
        transport: "antigravity_conversation",
        model: "gemini-pro-orchestrator-neon",
        conversation_id: "conv-atlas-ledger-01",
        shared_conversation: true,
        shared_parent_task_id: "t-atlas-ledger",
      },
      created_at: iso(-240),
    },
    {
      seq: 102,
      id: "evt-atlas-2",
      workspace_id: ws2Id,
      run_id: ws2RunId,
      task_id: "t-atlas-ledger",
      agent_id: "agent-atlas-agy",
      event_type: "agent.conversation_state",
      actor: "agent:agent-atlas-agy",
      payload: {
        provider: "antigravity",
        model: "gemini-pro-orchestrator-neon",
        conversation_id: "conv-atlas-ledger-01",
        run_state: "RUN_STATE_RUNNING",
        summary: "Running concurrent double-entry idempotency verification suite",
        shared_conversation: true,
      },
      created_at: iso(-55),
    },
    {
      seq: 103,
      id: "evt-atlas-3",
      workspace_id: ws2Id,
      run_id: ws2RunId,
      task_id: "t-atlas-webhook",
      agent_id: "agent-atlas-agy",
      event_type: "task.handoff",
      actor: "agent:agent-atlas-agy",
      payload: {
        provider: "codex",
        model: "codex/gpt-6.2-sol",
        conversation_id: "conv-atlas-ledger-01",
        handoff_summary: "Implemented constant-time HMAC verification and 300s replay window.",
        shared_conversation: true,
        shared_parent_task_id: "t-atlas-ledger",
      },
      created_at: iso(-70),
    },
  ];

  const workspaceSlices: Record<string, DemoWorkspaceSlice> = {
    [wsId]: {
      tasks,
      edges,
      docs,
      revisions,
      proposals,
      runs,
      runSteps,
      agents,
      leases,
      channels,
      messages,
      approvals,
      auditEvents,
      usageRecords,
    },
    [ws2Id]: {
      tasks: ws2Tasks,
      edges: ws2Edges,
      docs: ws2Docs,
      revisions: {},
      proposals: [],
      runs: ws2Runs,
      runSteps: {
        [ws2RunId]: [
          {
            id: "step-atlas-1",
            run_id: ws2RunId,
            task_id: "t-atlas-webhook",
            wave_index: 0,
            lane_index: 0,
            agent_id: "agent-atlas-agy",
            status: "in_review",
            handoff_summary: "Constant-time HMAC check implemented.",
          },
          {
            id: "step-atlas-2",
            run_id: ws2RunId,
            task_id: "t-atlas-ledger",
            wave_index: 1,
            lane_index: 0,
            agent_id: "agent-atlas-agy",
            status: "running",
            started_at: iso(-240),
          },
        ],
      },
      agents: [
        {
          id: "agent-atlas-agy",
          workspace_id: ws2Id,
          name: "antigravity-atlas",
          provider: "antigravity",
          transport: "antigravity_conversation",
          status: "busy",
          capabilities: ["payments", "typescript", "security"],
          current_task_id: "t-atlas-ledger",
          last_heartbeat_at: iso(-8),
          metadata: { workspace_tag: "workspace:ws-atlas" },
          registered_at: iso(-2400),
        },
      ],
      leases: [],
      channels: ws2Channels,
      messages: ws2Messages,
      approvals: ws2Approvals,
      auditEvents: ws2AuditEvents,
      usageRecords: [],
    },
  };

  return {
    workspaces,
    tasks,
    edges,
    docs,
    revisions,
    proposals,
    runs,
    runSteps,
    agents,
    leases,
    channels,
    messages,
    approvals,
    auditEvents,
    connectors,
    usageRecords,
    workspaceSlices,
  };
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
      if (
        pa === "*" ||
        pa === "**" ||
        pa === "**/*" ||
        pb === "*" ||
        pb === "**" ||
        pb === "**/*"
      ) {
        return `${pa} ↔ ${pb}`;
      }
      const preA = literalPrefix(pa);
      const preB = literalPrefix(pb);
      if (
        preA === preB ||
        preA.startsWith(`${preB}/`) ||
        preB.startsWith(`${preA}/`)
      ) {
        return `${pa} ↔ ${pb}`;
      }
    }
  }
  return null;
}

function shortTaskIdDemo(id: string): string {
  return id.slice(0, 8);
}

function formatTaskLabelDemo(task: TaskNode | undefined, fallbackId: string): string {
  const shortId = shortTaskIdDemo(fallbackId);
  const title = task?.title?.trim();
  return title ? `${title} (${shortId})` : shortId;
}

function scoreDocRelevanceDemo(doc: MasterContextDoc, task: TaskNode): number {
  let score = 0;
  if (task.context_doc_ids.includes(doc.id)) {
    score += 100;
  }
  const metadataText = JSON.stringify(task.metadata ?? {}).toLowerCase();
  const titleDescLower = `${task.title} ${task.description}`.toLowerCase();
  const scopes = [...task.write_scope, ...task.read_scope];

  for (const rawTag of doc.tags ?? []) {
    const tag = rawTag.trim().toLowerCase();
    if (!tag) continue;
    const matchesScope = scopes.some((scope) => {
      const s = scope.trim().toLowerCase();
      const trimmed = s.replace(/^\*+|\*+$/g, "");
      return s.includes(tag) || (trimmed.length > 0 && tag.includes(trimmed));
    });
    const matchesMeta = metadataText.includes(tag) || titleDescLower.includes(tag);
    if (matchesScope || matchesMeta) {
      score += 50;
    }
  }
  return score;
}

function selectRelevantDocIdsDemo(docs: MasterContextDoc[], task: TaskNode): string[] {
  const ids = new Set<string>(task.context_doc_ids ?? []);
  for (const doc of docs) {
    if (!doc.pinned && scoreDocRelevanceDemo(doc, task) > 0) {
      ids.add(doc.id);
    }
  }
  return Array.from(ids).sort();
}

/**
 * Deterministic client-side DAG-to-Wave compiler mirror for offline/demo mode.
 */
export function compilePlanLocally(
  workspaceId: string,
  tasks: TaskNode[],
  edges: TaskEdge[],
  docs: MasterContextDoc[],
  options: CompileOptions
): CompiledPlan {
  const taskMap = new Map(tasks.map((t) => [t.id, t]));
  const diagnostics: CompilerDiagnostic[] = [];
  const entrySet = new Set(
    options.entry_task_ids.filter((id) => {
      const t = taskMap.get(id);
      return Boolean(t && t.status !== "cancelled");
    })
  );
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
            code: "CANCELLED_DOWNSTREAM_SKIPPED",
            severity: "info",
            message: `skipped cancelled downstream task '${formatTaskLabelDemo(target, target.id)}' reachable from '${formatTaskLabelDemo(taskMap.get(cur), cur)}'`,
            task_ids: [target.id],
          });
        }
        continue;
      }
      if (!included.has(edge.to_task_id)) {
        included.add(edge.to_task_id);
        queue.push(edge.to_task_id);
      }
    }
  }

  const subIds = Array.from(included).sort();

  for (const id of subIds) {
    const task = taskMap.get(id);
    if (!entrySet.has(id) && task?.status === "done") {
      diagnostics.push({
        code: "DONE_TASK_SATISFIED",
        severity: "info",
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

  for (const id of subIds) {
    indeg.set(id, 0);
    depth.set(id, 0);
    adj.set(id, new Set());
    preds.set(id, new Set());
    childrenMap.set(id, new Set());
  }

  for (const id of subIds) {
    const pid = taskMap.get(id)?.parent_task_id;
    if (pid && included.has(pid)) {
      childrenMap.get(pid)!.add(id);
    }
  }

  for (const e of edges) {
    if (included.has(e.from_task_id) && included.has(e.to_task_id)) {
      childrenMap.get(e.from_task_id)!.add(e.to_task_id);
      const execFrom = e.to_task_id;
      const execTo = e.from_task_id;
      if (!adj.get(execFrom)!.has(execTo)) {
        adj.get(execFrom)!.add(execTo);
        preds.get(execTo)!.add(execFrom);
        indeg.set(execTo, (indeg.get(execTo) ?? 0) + 1);
      }
    }
  }

  const leafTaskIds = subIds.filter((id) => (childrenMap.get(id)?.size ?? 0) === 0);
  const leafSet = new Set(leafTaskIds);
  const humanConfirmIds = subIds.filter((id) => {
    const t = taskMap.get(id)!;
    return (
      leafSet.has(id) ||
      t.approval_policy === "on_complete" ||
      t.approval_policy === "always"
    );
  });
  const humanConfirmSet = new Set(humanConfirmIds);

  if (leafTaskIds.length > 0) {
    diagnostics.push({
      code: "LEAF_HUMAN_CONFIRMATION_ENABLED",
      severity: "info",
      message: `${leafTaskIds.length} bottom leaf case(s) scheduled first (Wave 0+) and require explicit human confirmation before parent waves unlock`,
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
      if (nextDeg === 0) {
        readyQueue.push(v);
        readyQueue.sort((a, b) => (taskMap.get(b)?.priority ?? 0) - (taskMap.get(a)?.priority ?? 0));
      }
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
        if (color.get(v) === 1) {
          const idx = stack.indexOf(v);
          cyclePath = [...stack.slice(idx), v];
          return true;
        }
        if (!color.get(v) && dfs(v)) return true;
      }
      stack.pop();
      color.set(u, 2);
      return false;
    };

    for (const r of remaining) {
      if (!color.get(r) && dfs(r)) break;
    }

    const cycleLabels = cyclePath.map((id) => formatTaskLabelDemo(taskMap.get(id), id));
    diagnostics.push({
      code: "DAG_CYCLE_DETECTED",
      severity: "error",
      message: `Cycle detected in DAG: ${cycleLabels.join(" -> ")}`,
      task_ids: cyclePath,
    });
  }

  // Step 4 & 5: Wave grouping with SharedLock conflict splitting
  const waves: ExecutionWave[] = [];
  const maxDepth = Math.max(0, ...Array.from(depth.values()));
  const maxPerWave = options.max_parallel_per_wave ?? Number.MAX_SAFE_INTEGER;
  const hasErrors = diagnostics.some((d) => d.severity === "error");

  if (!hasErrors) {
    for (const id of subIds) {
      const task = taskMap.get(id)!;
      if (task.isolation_mode === "shared_lock" && task.write_scope.length === 0) {
        diagnostics.push({
          code: "EMPTY_WRITE_SCOPE_WILDCARD",
          severity: "warning",
          message: `shared_lock task '${formatTaskLabelDemo(task, task.id)}' has empty write_scope; conservatively treated as '**/*'`,
          task_ids: [task.id],
        });
      }
    }

    for (let d = 0; d <= maxDepth; d++) {
      const layerTasks = subIds
        .filter((id) => depth.get(id) === d)
        .map((id) => taskMap.get(id)!)
        .sort((a, b) => b.priority - a.priority || a.id.localeCompare(b.id));

      const buckets: Array<{ tasks: TaskNode[]; barrierReason: string | null }> = [];
      const worktreeOverlapPairs = new Set<string>();

      for (const task of layerTasks) {
        let placed = false;
        for (const bucket of buckets) {
          if (bucket.tasks.length >= maxPerWave) continue;

          let conflicts = false;
          for (const existing of bucket.tasks) {
            if (existing.isolation_mode === "read_only" || task.isolation_mode === "read_only") {
              continue;
            }
            if (
              existing.isolation_mode === "git_worktree" &&
              task.isolation_mode === "git_worktree"
            ) {
              const mergeOverlap = scopesOverlapDemo(existing.write_scope, task.write_scope);
              if (mergeOverlap) {
                const [firstId, secondId] =
                  existing.id < task.id ? [existing.id, task.id] : [task.id, existing.id];
                const pairKey = `${firstId}|${secondId}`;
                if (!worktreeOverlapPairs.has(pairKey)) {
                  worktreeOverlapPairs.add(pairKey);
                  diagnostics.push({
                    code: "WORKTREE_MERGE_OVERLAP",
                    severity: "warning",
                    message: `git_worktree tasks '${formatTaskLabelDemo(taskMap.get(firstId), firstId)}' and '${formatTaskLabelDemo(taskMap.get(secondId), secondId)}' have overlapping write_scope; plan merge reconciliation`,
                    task_ids: [firstId, secondId],
                  });
                }
              }
              continue;
            }
            const overlap = scopesOverlapDemo(existing.write_scope, task.write_scope);
            if (overlap) {
              conflicts = true;
              break;
            }
          }

          if (!conflicts) {
            bucket.tasks.push(task);
            placed = true;
            break;
          }
        }

        if (!placed) {
          let reason: string | null = null;
          if (buckets.length > 0) {
            const conflictIds: string[] = [];
            for (const prevBucket of buckets) {
              for (const prev of prevBucket.tasks) {
                if (
                  task.isolation_mode !== "read_only" &&
                  prev.isolation_mode !== "read_only" &&
                  !(
                    task.isolation_mode === "git_worktree" &&
                    prev.isolation_mode === "git_worktree"
                  ) &&
                  scopesOverlapDemo(task.write_scope, prev.write_scope) !== null
                ) {
                  conflictIds.push(prev.id);
                }
              }
            }
            if (conflictIds.length === 0) {
              reason = `max_parallel_per_wave limit (${maxPerWave}) reached; deferred '${formatTaskLabelDemo(task, task.id)}'`;
            } else {
              const conflictLabels = conflictIds.map((cid) =>
                formatTaskLabelDemo(taskMap.get(cid), cid)
              );
              reason = `write_scope overlap between '${formatTaskLabelDemo(task, task.id)}' and [${conflictLabels.join(", ")}]`;
            }
            diagnostics.push({
              code: "SERIAL_BARRIER_INSERTED",
              severity: "info",
              message: reason,
              task_ids: [task.id, ...conflictIds],
            });
          }
          buckets.push({ tasks: [task], barrierReason: reason });
        }
      }

      buckets.forEach((b, idx) => {
        const waveIndex = waves.length;
        const lanes: WaveLane[] = b.tasks.map((t, laneIdx) => ({
          lane_index: laneIdx,
          task_id: t.id,
          isolation_mode: t.isolation_mode,
          write_scope: t.write_scope,
          assigned_agent_id: t.assigned_agent_id ?? null,
          worktree_branch:
            t.isolation_mode === "git_worktree"
              ? `lokiro/w${waveIndex}/${t.id.slice(0, 8)}`
              : null,
          is_leaf: leafSet.has(t.id),
          requires_human_confirmation: humanConfirmSet.has(t.id),
          created_by_type: t.created_by_type ?? "human",
        }));
        waves.push({
          wave_index: waveIndex,
          lanes,
          is_serial_barrier: idx > 0 || b.barrierReason !== null,
          barrier_reason: b.barrierReason,
        });
      });
    }
  }

  // Step 6: Visibility matrix & Channels (aligned with backend compiler.rs)
  const visibility_matrix: VisibilityEntry[] = [];
  const taskWaveMap = new Map<string, number>();
  for (const w of waves) {
    for (const lane of w.lanes) {
      taskWaveMap.set(lane.task_id, w.wave_index);
    }
  }

  const channelDeclaredTasks = new Map<string, Set<string>>();
  for (const id of subIds) {
    const task = taskMap.get(id)!;
    if (task.discovery_policy.mode === "channel_scoped") {
      for (const ch of task.discovery_policy.allowed_channels) {
        if (!channelDeclaredTasks.has(ch)) channelDeclaredTasks.set(ch, new Set());
        channelDeclaredTasks.get(ch)!.add(id);
      }
    }
  }

  const channelParticipants = new Map<string, Set<string>>();
  const channelTopics = new Map<string, string>();
  const registerChannelTopic = (name: string, topic: string) => {
    if (!channelTopics.has(name)) {
      channelTopics.set(name, topic);
    }
  };

  for (const id of subIds) {
    const task = taskMap.get(id)!;
    const mode = task.discovery_policy.mode;
    const waveIdx = taskWaveMap.get(id) ?? 0;
    const up = Array.from(preds.get(id) ?? []).sort();
    const down = Array.from(adj.get(id) ?? []).sort();
    const sameWave =
      waves
        .find((w) => w.wave_index === waveIdx)
        ?.lanes.map((l) => l.task_id)
        .filter((pid) => pid !== id) ?? [];

    const peers = new Set<string>();
    const chs = new Set<string>();

    if (mode === "isolated") {
      const taskCh = `task:${id}`;
      registerChannelTopic(taskCh, `Isolated task channel for '${task.title}'`);
      chs.add(taskCh);
    } else if (mode === "up_down_only") {
      for (const u of up) {
        if (u !== id) {
          peers.add(u);
          const h = `handoff:${u}->${id}`;
          registerChannelTopic(
            h,
            `Handoff coordination ${formatTaskLabelDemo(taskMap.get(u), u)} -> ${formatTaskLabelDemo(task, id)}`
          );
          chs.add(h);
        }
      }
      for (const v of down) {
        if (v !== id) {
          peers.add(v);
          const h = `handoff:${id}->${v}`;
          registerChannelTopic(
            h,
            `Handoff coordination ${formatTaskLabelDemo(task, id)} -> ${formatTaskLabelDemo(taskMap.get(v), v)}`
          );
          chs.add(h);
        }
      }
      const taskCh = `task:${id}`;
      registerChannelTopic(taskCh, `Task channel for '${task.title}'`);
      chs.add(taskCh);
    } else if (mode === "same_wave") {
      for (const p of sameWave) peers.add(p);
      for (const u of up) {
        if (u !== id) {
          peers.add(u);
          const h = `handoff:${u}->${id}`;
          registerChannelTopic(
            h,
            `Handoff coordination ${formatTaskLabelDemo(taskMap.get(u), u)} -> ${formatTaskLabelDemo(task, id)}`
          );
          chs.add(h);
        }
      }
      for (const v of down) {
        if (v !== id) {
          peers.add(v);
          const h = `handoff:${id}->${v}`;
          registerChannelTopic(
            h,
            `Handoff coordination ${formatTaskLabelDemo(task, id)} -> ${formatTaskLabelDemo(taskMap.get(v), v)}`
          );
          chs.add(h);
        }
      }
      const waveCh = `wave:${waveIdx}`;
      registerChannelTopic(waveCh, `Wave ${waveIdx} parallel coordination`);
      chs.add(waveCh);
      const taskCh = `task:${id}`;
      registerChannelTopic(taskCh, `Task channel for '${task.title}'`);
      chs.add(taskCh);
    } else if (mode === "channel_scoped") {
      for (const peerId of task.discovery_policy.allowed_peer_ids) {
        if (peerId !== id && included.has(peerId)) peers.add(peerId);
      }
      for (const ch of task.discovery_policy.allowed_channels) {
        registerChannelTopic(ch, `Scoped coordination channel '${ch}'`);
        chs.add(ch);
        for (const m of channelDeclaredTasks.get(ch) ?? []) {
          if (m !== id) peers.add(m);
        }
      }
    } else if (mode === "workspace_wide") {
      for (const other of subIds) {
        if (other !== id) peers.add(other);
      }
      const wsCh = "workspace:run";
      registerChannelTopic(wsCh, "Workspace-wide run coordination");
      chs.add(wsCh);
      const waveCh = `wave:${waveIdx}`;
      registerChannelTopic(waveCh, `Wave ${waveIdx} coordination`);
      chs.add(waveCh);
      const taskCh = `task:${id}`;
      registerChannelTopic(taskCh, `Task channel for '${task.title}'`);
      chs.add(taskCh);
    }

    for (const ch of chs) {
      if (!channelParticipants.has(ch)) channelParticipants.set(ch, new Set());
      channelParticipants.get(ch)!.add(id);
    }

    visibility_matrix.push({
      task_id: id,
      visible_peer_task_ids: Array.from(peers).sort(),
      visible_channels: Array.from(chs).sort(),
      discovery_mode: mode,
    });
  }

  const channels: CompiledChannelSpec[] = Array.from(channelParticipants.entries())
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([name, participants]) => {
      const participantIds = Array.from(participants).sort();
      const messageBudget = participantIds.reduce((maxBudget, tid) => {
        const b = taskMap.get(tid)?.discovery_policy.max_messages_per_run ?? 20;
        return Math.max(maxBudget, b);
      }, 0);
      return {
        name,
        topic: channelTopics.get(name) ?? `Channel ${name}`,
        participant_task_ids: participantIds,
        message_budget: messageBudget || 20,
      };
    });

  // Step 7: ContextPlanEntry slicing plan (pinned docs, relevant task docs, and upstream handoffs)
  const pinnedIds = options.include_pinned_context
    ? Array.from(
        new Set(
          docs
            .filter((d) => d.pinned)
            .sort((a, b) => a.slug.localeCompare(b.slug) || a.id.localeCompare(b.id))
            .map((d) => d.id)
        )
      )
    : [];

  const context_plan: ContextPlanEntry[] = subIds.map((id) => {
    const t = taskMap.get(id)!;
    const docIds = selectRelevantDocIdsDemo(docs, t);
    const upstreamHandoffs = new Set<string>();
    for (const e of edges) {
      if (e.from_task_id === id) {
        const target = taskMap.get(e.to_task_id);
        if (included.has(e.to_task_id) || target?.status === "done") {
          upstreamHandoffs.add(e.to_task_id);
        }
      }
    }
    for (const cid of childrenMap.get(id) ?? []) {
      const child = taskMap.get(cid);
      if (included.has(cid) || child?.status === "done") {
        upstreamHandoffs.add(cid);
      }
    }
    return {
      task_id: id,
      doc_ids: docIds,
      pinned_doc_ids: [...pinnedIds],
      upstream_handoff_task_ids: Array.from(upstreamHandoffs).sort(),
    };
  });

  // Deterministic pseudo-hash for demo mode
  const rawHashInput = JSON.stringify({
    entry: sortedEntries,
    subIds,
    waves: waves.map((w) => w.lanes.map((l) => l.task_id)),
  });
  let h = 2166136261;
  for (let i = 0; i < rawHashInput.length; i++) {
    h ^= rawHashInput.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  const hex = (h >>> 0).toString(16).padStart(8, "0");

  return {
    plan_hash: `sha256:${hex}demo9a4e7c21b0f3`,
    workspace_id: workspaceId,
    entry_task_ids: sortedEntries,
    included_task_ids: subIds,
    execution_order: executionOrder,
    leaf_task_ids: leafTaskIds,
    human_confirm_task_ids: humanConfirmIds,
    waves,
    channels,
    visibility_matrix,
    context_plan,
    diagnostics,
    has_errors: hasErrors,
    compiled_at: new Date().toISOString(),
  };
}
