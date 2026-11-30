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
}

const now = Date.now();
const iso = (offsetSec: number) => new Date(now + offsetSec * 1000).toISOString();

export function createDemoSnapshot(): DemoSnapshot {
  const wsId = "ws-lokiro-demo";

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
        "- Dual Kanban + `@xyflow/react` DAG workbench with 1:1 Rust DTO parity.",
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
    unmet_upstream_strategy: "block_and_warn",
    include_pinned_context: true,
  });

  const runId = "run-demo-01";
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
  ];

  const runSteps: Record<string, RunStep[]> = {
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
      id: "evt-1",
      workspace_id: wsId,
      run_id: runId,
      event_type: "run.compiled",
      actor: "human_director",
      payload: { plan_hash: initialPlan.plan_hash, waves: initialPlan.waves.length },
      created_at: iso(-610),
    },
    {
      seq: 2,
      id: "evt-2",
      workspace_id: wsId,
      run_id: runId,
      event_type: "run.started",
      actor: "human_director",
      payload: { entry_task_ids: ["t-sqlite-store", "t-runtime-adapters"] },
      created_at: iso(-600),
    },
    {
      seq: 3,
      id: "evt-3",
      workspace_id: wsId,
      run_id: runId,
      event_type: "run.wave_started",
      actor: "system",
      payload: { wave_index: 0, parallel_lanes: 2 },
      created_at: iso(-595),
    },
    {
      seq: 4,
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
      seq: 5,
      id: "evt-5",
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
      seq: 6,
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
      seq: 7,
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
      seq: 8,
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
      seq: 9,
      id: "evt-9",
      workspace_id: wsId,
      run_id: runId,
      event_type: "discussion.message_posted",
      actor: "human_director",
      payload: { channel: "wave:0", sender_type: "human_director", message_id: "msg-2" },
      created_at: iso(-290),
    },
    {
      seq: 10,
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
      seq: 11,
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
  const included = new Set<string>();

  // Step 1: Downstream BFS from entry_task_ids
  const queue = [...options.entry_task_ids.filter((id) => taskMap.has(id))];
  for (const id of queue) {
    if (taskMap.get(id)?.status !== "cancelled") {
      included.add(id);
    }
  }

  let cursor = 0;
  while (cursor < queue.length) {
    const cur = queue[cursor++];
    const outgoing = edges
      .filter((e) => e.from_task_id === cur)
      .sort((a, b) => a.to_task_id.localeCompare(b.to_task_id));
    for (const edge of outgoing) {
      const target = taskMap.get(edge.to_task_id);
      if (!target || target.status === "cancelled") continue;
      if (!included.has(edge.to_task_id)) {
        included.add(edge.to_task_id);
        queue.push(edge.to_task_id);
      }
    }
  }

  // Step 2: Unmet upstream resolution
  const unmetEdges = edges.filter(
    (e) =>
      included.has(e.to_task_id) &&
      !included.has(e.from_task_id) &&
      (e.kind === "hard_dependency" || e.kind === "artifact_handoff") &&
      taskMap.get(e.from_task_id)?.status !== "done"
  );

  if (unmetEdges.length > 0) {
    if (options.unmet_upstream_strategy === "block_and_warn") {
      for (const ue of unmetEdges) {
        const fromTask = taskMap.get(ue.from_task_id);
        const toTask = taskMap.get(ue.to_task_id);
        diagnostics.push({
          code: "UNMET_UPSTREAM_DEPENDENCY",
          severity: "error",
          message: `Task "${toTask?.title ?? ue.to_task_id}" requires unfinished upstream "${
            fromTask?.title ?? ue.from_task_id
          }" (${ue.kind}).`,
          task_ids: [ue.from_task_id, ue.to_task_id],
        });
      }
    } else if (options.unmet_upstream_strategy === "include_upstream") {
      const revQueue = unmetEdges.map((e) => e.from_task_id);
      const added: string[] = [];
      let rIdx = 0;
      while (rIdx < revQueue.length) {
        const u = revQueue[rIdx++];
        const ut = taskMap.get(u);
        if (!ut || ut.status === "done" || ut.status === "cancelled") continue;
        if (!included.has(u)) {
          included.add(u);
          added.push(u);
          for (const inc of edges) {
            if (
              inc.to_task_id === u &&
              (inc.kind === "hard_dependency" || inc.kind === "artifact_handoff")
            ) {
              revQueue.push(inc.from_task_id);
            }
          }
        }
      }
      if (added.length > 0) {
        diagnostics.push({
          code: "UPSTREAM_AUTO_INCLUDED",
          severity: "warning",
          message: `Auto-included ${added.length} unmet upstream task(s) into the execution slice.`,
          task_ids: added,
        });
      }
    } else {
      diagnostics.push({
        code: "UNMET_UPSTREAM_IGNORED",
        severity: "warning",
        message: `Ignoring ${unmetEdges.length} unmet external upstream dependency edge(s).`,
        task_ids: Array.from(new Set(unmetEdges.flatMap((e) => [e.from_task_id, e.to_task_id]))),
      });
    }
  }

  // Step 3: Kahn topological sort + exact cycle path extraction
  const subIds = Array.from(included).sort();
  const indeg = new Map<string, number>();
  const depth = new Map<string, number>();
  const adj = new Map<string, string[]>();

  for (const id of subIds) {
    indeg.set(id, 0);
    depth.set(id, 0);
    adj.set(id, []);
  }

  for (const e of edges) {
    if (included.has(e.from_task_id) && included.has(e.to_task_id)) {
      adj.get(e.from_task_id)!.push(e.to_task_id);
      indeg.set(e.to_task_id, (indeg.get(e.to_task_id) ?? 0) + 1);
    }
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

    diagnostics.push({
      code: "DAG_CYCLE_DETECTED",
      severity: "error",
      message: `Cycle detected in DAG: ${cyclePath.join(" -> ")}`,
      task_ids: cyclePath,
    });
  }

  // Step 4 & 5: Wave grouping with SharedLock conflict splitting
  const waves: ExecutionWave[] = [];
  const maxDepth = Math.max(0, ...Array.from(depth.values()));
  const maxPerWave = options.max_parallel_per_wave ?? Number.MAX_SAFE_INTEGER;
  const hasErrors = diagnostics.some((d) => d.severity === "error");

  if (!hasErrors) {
    for (let d = 0; d <= maxDepth; d++) {
      const layerTasks = subIds
        .filter((id) => depth.get(id) === d)
        .map((id) => taskMap.get(id)!)
        .sort((a, b) => b.priority - a.priority || a.id.localeCompare(b.id));

      const buckets: Array<{ tasks: TaskNode[]; barrierReason: string | null }> = [];

      for (const task of layerTasks) {
        if (task.isolation_mode === "shared_lock" && task.write_scope.length === 0) {
          diagnostics.push({
            code: "EMPTY_WRITE_SCOPE_WILDCARD",
            severity: "warning",
            message: `Task "${task.title}" uses SharedLock with empty write_scope; treated as **/*.`,
            task_ids: [task.id],
          });
        }

        let placed = false;
        for (const bucket of buckets) {
          if (bucket.tasks.length >= maxPerWave) continue;

          let conflictReason: string | null = null;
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
                diagnostics.push({
                  code: "WORKTREE_MERGE_OVERLAP",
                  severity: "warning",
                  message: `Parallel GitWorktree tasks "${existing.title}" and "${task.title}" touch overlapping paths (${mergeOverlap}); review merge reconciliation.`,
                  task_ids: [existing.id, task.id],
                });
              }
              continue;
            }
            const overlap = scopesOverlapDemo(existing.write_scope, task.write_scope);
            if (overlap) {
              conflictReason = `SharedLock write_scope overlap (${overlap}) with "${existing.title}"`;
              break;
            }
          }

          if (!conflictReason) {
            bucket.tasks.push(task);
            placed = true;
            break;
          }
        }

        if (!placed) {
          const reason =
            buckets.length > 0
              ? `SharedLock write_scope conflict or max_parallel_per_wave cap`
              : null;
          if (reason) {
            diagnostics.push({
              code: "SERIAL_BARRIER_INSERTED",
              severity: "info",
              message: `Inserted serial barrier before "${task.title}": ${reason}.`,
              task_ids: [task.id],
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

  // Step 6: Visibility matrix & Channels
  const channels: CompiledChannelSpec[] = [];
  const visibility_matrix: VisibilityEntry[] = [];
  const taskWaveMap = new Map<string, number>();
  for (const w of waves) {
    for (const lane of w.lanes) {
      taskWaveMap.set(lane.task_id, w.wave_index);
    }
  }

  for (const w of waves) {
    if (w.lanes.length > 1) {
      channels.push({
        name: `wave:${w.wave_index}`,
        topic: `Wave ${w.wave_index} parallel coordination`,
        participant_task_ids: w.lanes.map((l) => l.task_id),
        message_budget: 20,
      });
    }
  }

  for (const id of subIds) {
    const task = taskMap.get(id)!;
    const mode = task.discovery_policy.mode;
    const up = edges.filter((e) => e.to_task_id === id && included.has(e.from_task_id)).map((e) => e.from_task_id);
    const down = edges.filter((e) => e.from_task_id === id && included.has(e.to_task_id)).map((e) => e.to_task_id);
    const sameWave =
      waves.find((w) => w.wave_index === taskWaveMap.get(id))?.lanes.map((l) => l.task_id).filter((pid) => pid !== id) ??
      [];

    let peers: string[] = [];
    const visChannels = [`task:${id}`];

    if (mode === "up_down_only") {
      peers = Array.from(new Set([...up, ...down]));
      for (const p of up) visChannels.push(`handoff:${p}->${id}`);
    } else if (mode === "same_wave") {
      peers = Array.from(new Set([...sameWave, ...up, ...down]));
      if (sameWave.length > 0) visChannels.push(`wave:${taskWaveMap.get(id)}`);
    } else if (mode === "channel_scoped") {
      peers = Array.from(new Set([...task.discovery_policy.allowed_peer_ids, ...sameWave]));
      visChannels.push(...task.discovery_policy.allowed_channels);
    } else if (mode === "workspace_wide") {
      peers = subIds.filter((pid) => pid !== id);
      visChannels.push("workspace:run");
    }

    visibility_matrix.push({
      task_id: id,
      visible_peer_task_ids: peers,
      visible_channels: Array.from(new Set(visChannels)),
      discovery_mode: mode,
    });
  }

  const pinnedIds = options.include_pinned_context
    ? docs.filter((d) => d.pinned).map((d) => d.id)
    : [];

  const context_plan: ContextPlanEntry[] = subIds.map((id) => {
    const t = taskMap.get(id)!;
    const up = edges
      .filter((e) => e.to_task_id === id && included.has(e.from_task_id))
      .map((e) => e.from_task_id);
    return {
      task_id: id,
      doc_ids: t.context_doc_ids,
      pinned_doc_ids: pinnedIds,
      upstream_handoff_task_ids: up,
    };
  });

  // Deterministic pseudo-hash for demo mode
  const rawHashInput = JSON.stringify({
    entry: options.entry_task_ids,
    strategy: options.unmet_upstream_strategy,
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
    entry_task_ids: options.entry_task_ids,
    included_task_ids: subIds,
    waves,
    channels,
    visibility_matrix,
    context_plan,
    diagnostics,
    has_errors: hasErrors,
    compiled_at: new Date().toISOString(),
  };
}
