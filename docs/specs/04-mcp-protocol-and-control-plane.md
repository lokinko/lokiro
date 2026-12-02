# Spec 04: MCP Protocol (`rmcp`) & Control Plane Contracts

**Crate Owners**: `crates/lokiro-mcp` (`server.rs`, `tools.rs`, `resources.rs`, `proxy.rs`) & `crates/lokiro-server` (`app.rs`, `routes.rs`, `ws.rs`, `orchestrator.rs`, `state.rs`, `cli.rs`)

---

## 1. Official `rmcp` MCP Server Architecture

Lokiro embeds an official Rust **`rmcp 3.12`** server (`#[tool_router]` + `ServerHandler`) that exposes the exact same tool and resource surface over two transports:

1. **Streamable HTTP (`/mcp`)**: Mounted directly onto the Axum router in `lokiro-server` via `rmcp`'s `StreamableHttpService` (session-aware HTTP + SSE notifications).
2. **Stdio Bridge (`lokiro mcp-stdio`)**: Runs an `rmcp` `stdio` transport process that either connects directly to the workspace SQLite store (`--db .lokiro/lokiro.db` when `--hub` is omitted) or forwards JSON-RPC requests to a running `lokiro serve` instance (`--hub http://127.0.0.1:7420`, alias `--server-url`).

---

## 2. MCP Tools Specification (`18 Tools`)

All tool parameters derive `serde::Deserialize` + `schemars::JsonSchema` (`schemars 1.x`) via `rmcp::handler::server::wrapper::Parameters<T>`. All responses return structured JSON (`CallToolResult::structured(...)`) or structured `McpError`.

### 2.1 Agent Lifecycle & Bounded Discovery (`3 Tools`)

| Tool | Request Parameters | Response Schema |
| :--- | :--- | :--- |
| **`agent_register`** | `{ workspace_id: String, name: String, provider: AgentProvider, transport: AgentTransport, model?: String, effort?: ReasoningEffort, capabilities: Vec<String>, metadata?: Value }` | `{ agent: AgentInfo, server_time: DateTime }` |
| **`agent_heartbeat`** | `{ agent_id: String, status?: AgentStatus, extend_lease_ids?: Vec<String> }` | `{ agent_id: String, acknowledged_at: DateTime, extended_leases: Vec<String> }` |
| **`peer_discover`** | `{ workspace_id: String, agent_id: String, run_id?: String, task_id?: String }` | `{ discovery_mode: DiscoveryMode, visible_peers: Vec<PeerSummary>, channels: Vec<CompiledChannelSpec> }` |

> `peer_discover` strictly enforces the compiled `VisibilityEntry` for `(run_id, task_id)`. If `DiscoveryMode::Isolated`, `visible_peers` is `[]`.

### 2.2 Master Context Governance (`3 Tools`)

| Tool | Request Parameters | Response Schema |
| :--- | :--- | :--- |
| **`context_get_packet`** | `{ workspace_id: String, task_id: String, run_id?: String, token_budget?: usize }` | `ContextPacket` (pinned docs, scoped docs, upstream handoffs, active leases, visible channels, `packet_sha256`) |
| **`context_read_doc`** | `{ workspace_id: String, doc_id?: String, slug?: String, version?: i64 }` | `MasterContextDoc` (or historical `MasterContextRevision` content when `version` is specified) |
| **`context_propose_patch`** | `{ workspace_id: String, doc_id: String, task_id?: String, agent_id: String, base_version: i64, proposed_content: String, diff_summary: String, rationale: String }` | `{ proposal: ContextPatchProposal, approval: ApprovalRequest }` |

### 2.3 Task Execution & DAG Handoff (`7 Tools`)

| Tool | Request Parameters | Response Schema |
| :--- | :--- | :--- |
| **`task_list_ready`** | `{ workspace_id: String, run_id?: String, preferred_provider?: AgentProvider, limit?: usize }` | `{ tasks: Vec<TaskNode> }` |
| **`task_claim`** | `{ workspace_id: String, task_id: String, agent_id: String, run_id?: String }` | `{ claimed: true, task: TaskNode, run_step?: RunStep, context_packet: ContextPacket }` |
| **`task_claim_next`** | `{ workspace_id: String, agent_id: String, run_id?: String, preferred_provider?: AgentProvider }` | `{ claimed: bool, task?: TaskNode, run_step?: RunStep, context_packet?: ContextPacket }` |
| **`task_report_progress`** | `{ workspace_id: String, task_id: String, agent_id: String, run_id?: String, percent?: u8, message: String }` | `{ recorded: true, audit_seq: i64 }` |
| **`task_submit_handoff`** | `{ workspace_id: String, task_id: String, agent_id: String, run_id?: String, handoff_summary: String, diff_summary?: String, requires_approval?: bool }` | `{ task_status: TaskStatus, unlocked_downstream_task_ids: Vec<String>, approval_id?: String }` |
| **`task_release_or_fail`** | `{ workspace_id: String, task_id: String, agent_id: String, run_id?: String, outcome: "release" \| "fail", reason: String }` | `{ task_status: TaskStatus, released_lease_ids: Vec<String> }` |
| **`task_create_subtask`** | `{ workspace_id: String, parent_task_id: String, agent_id: String, title: String, description: String, write_scope?: Vec<String> }` | `{ task: TaskNode, edge: TaskEdge, remaining_child_slots: usize }` (max 3 children per layer; max 1 agent layer under human nodes) |

### 2.4 Bounded Discussion (`2 Tools`)

| Tool | Request Parameters | Response Schema |
| :--- | :--- | :--- |
| **`discussion_post`** | `{ workspace_id: String, channel_id: String, agent_id: String, task_id?: String, content: String, reply_to_id?: String }` | `{ message: DiscussionMessage, remaining_budget: u32 }` (returns `LokiroError::PolicyViolation` if agent exhausted `message_budget`) |
| **`discussion_read`** | `{ workspace_id: String, channel_id: String, agent_id: String, since?: DateTime, limit?: usize }` | `{ channel: DiscussionChannel, messages: Vec<DiscussionMessage>, human_directives_count: usize }` |

### 2.5 Human-in-the-Loop & File Leases (`3 Tools`)

| Tool | Request Parameters | Response Schema |
| :--- | :--- | :--- |
| **`human_request_approval`** | `{ workspace_id: String, agent_id: String, run_id?: String, task_id?: String, kind: ApprovalKind, title: String, description: String, payload: Value }` | `{ approval: ApprovalRequest }` |
| **`lease_acquire`** | `{ workspace_id: String, task_id: String, agent_id: String, run_id?: String, glob_pattern: String, exclusive?: bool, ttl_seconds?: u64 }` | `{ lease: FileLease }` (or `LokiroError::LeaseDenied` detailing conflicting holder) |
| **`lease_release`** | `{ workspace_id: String, lease_id: String, agent_id: String }` | `{ released: true, released_at: DateTime }` |

---

## 3. MCP Resources Specification (`3 Resources`)

| Resource URI Template | MIME Type | Contents |
| :--- | :--- | :--- |
| **`lokiro://workspaces/{id}/master-context`** | `application/json` | Index of all `MasterContextDoc` records (`id`, `slug`, `title`, `version`, `pinned`, `tags`) plus full content of `pinned == true` docs. |
| **`lokiro://runs/{id}/plan`** | `application/json` | Immutable `CompiledPlan` JSON (`plan_hash`, `tasks` as `PlannedTask[]`, `channels`, `visibility_matrix`, `context_plan`, `diagnostics`) and live `RunStep` statuses. |
| **`lokiro://tasks/{task_id}/packet`** | `application/json` | Live `ContextPacket` rendered for `task_id` (pinned + scoped docs, upstream handoffs, active file leases, visible channels). |

---

## 4. Axum REST API (`/api/v1/*`) & WebSocket (`/ws/events`)

### 4.1 REST Endpoints

| Group | Method & Path | Purpose |
| :--- | :--- | :--- |
| **Health** | `GET /health` | Liveness + SQLite WAL connectivity check |
| **Workspaces** | `GET /api/v1/workspaces`<br>`POST /api/v1/workspaces`<br>`GET /api/v1/workspaces/{id}` | List, register/open, or inspect workspaces |
| **Master Context** | `GET /api/v1/workspaces/{id}/context`<br>`POST /api/v1/workspaces/{id}/context/docs`<br>`GET /api/v1/context/docs/{doc_id}`<br>`PUT /api/v1/context/docs/{doc_id}`<br>`GET /api/v1/context/docs/{doc_id}/revisions`<br>`GET /api/v1/workspaces/{id}/context/proposals`<br>`POST /api/v1/workspaces/{id}/context/proposals`<br>`POST /api/v1/context/proposals/{proposal_id}/resolve` | Manage Master Context docs, view revision history, inspect, submit & approve/reject patch proposals |
| **Kanban & DAG** | `GET /api/v1/workspaces/{id}/tasks`<br>`POST /api/v1/workspaces/{id}/tasks`<br>`GET /api/v1/tasks/{task_id}`<br>`PATCH /api/v1/tasks/{task_id}`<br>`DELETE /api/v1/tasks/{task_id}`<br>`POST /api/v1/tasks/{parent_task_id}/subtasks`<br>`POST /api/v1/tasks/{task_id}/decompose`<br>`GET /api/v1/workspaces/{id}/edges`<br>`POST /api/v1/workspaces/{id}/edges`<br>`DELETE /api/v1/edges/{edge_id}` | CRUD for `TaskNode` (`created_by_type`: `human`/`agent`), bounded subtask creation (`<= 3` per layer, max 1 agent layer), Top-Down AI `/decompose`, and `TaskEdge` |
| **Compiler & Runs** | `POST /api/v1/workspaces/{id}/compile`<br>`POST /api/v1/workspaces/{id}/runs`<br>`GET /api/v1/workspaces/{id}/runs`<br>`GET /api/v1/runs/{run_id}`<br>`POST /api/v1/runs/{run_id}/pause`<br>`POST /api/v1/runs/{run_id}/resume`<br>`POST /api/v1/runs/{run_id}/cancel`<br>`POST /api/v1/runs/{run_id}/dispatch-mock`<br>`POST /api/v1/runs/{run_id}/dispatch-live`<br>`GET /api/v1/runs/{run_id}/timeline`<br>`GET /api/v1/runs/{run_id}/channels` | Unified Bottom-Up dry-run compile from `entry_task_ids` (`CompileOptions` / `StartRunRequest` with `entry_task_ids`, `include_pinned_context`, and run dispatch options), start `WorkflowRun` (runs Stage 1 Top-Down auto-decomposition on unexpanded Human leaves -> replans Bottom-Up `PlannedTask` DAG -> runs Stage 2 leaves + human confirmation -> unlocks independent parent branches via `depends_on_task_ids`), runtime dispatch, timeline & run channels |
| **Agents & Leases** | `GET /api/v1/workspaces/{id}/agents`<br>`GET /api/v1/agents`<br>`GET /api/v1/workspaces/{id}/leases`<br>`GET /api/v1/leases`<br>`DELETE /api/v1/leases/{lease_id}` | Live agent registry, heartbeat status, active leases, admin force-release |
| **Discussions** | `GET /api/v1/workspaces/{id}/channels`<br>`GET /api/v1/channels/{channel_id}/messages`<br>`POST /api/v1/channels/{channel_id}/messages` | Read bounded channels and post `[HUMAN DIRECTOR]` interjections |
| **Approvals** | `GET /api/v1/workspaces/{id}/approvals`<br>`GET /api/v1/approvals`<br>`POST /api/v1/approvals/{approval_id}/resolve` | Unified HITL queue resolution (`approved` \| `rejected`) |
| **Connectors** | `GET /api/v1/workspaces/{id}/connectors/status`<br>`POST /api/v1/workspaces/{id}/connectors/init`<br>`GET /api/v1/workspaces/{id}/connectors/profiles`<br>`POST /api/v1/workspaces/{id}/connectors/profiles`<br>`PATCH /api/v1/connectors/profiles/{profile_id}`<br>`DELETE /api/v1/connectors/profiles/{profile_id}`<br>`GET /api/v1/connectors/status`<br>`POST /api/v1/connectors/generate` | Check installed CLIs (`codex`, `agy`), provider model/effort presets, manage reusable `ConnectorProfile`s, and initialize `.agents/mcp_config.json`, Codex launch commands, and agent bootstrap prompts |
| **Audit Replay** | `GET /api/v1/workspaces/{id}/audit` | Query ordered `AuditEvent` records (`?run_id=...&after_seq=...&limit=...&event_type=...`) |

### 4.2 WebSocket Event Envelope (`/ws/events`)

Query parameters: `?workspace_id=<id>&after_seq=<i64>`

Matches `lokiro_core::AuditEvent`:
```json
{
  "seq": 142,
  "id": "0193a8f1-...",
  "workspace_id": "0193a8e0-...",
  "run_id": "0193a8e9-...",
  "task_id": "0193a8ea-...",
  "agent_id": "codex-app-1",
  "event_type": "run.step_completed",
  "actor": "agent:codex-app-1",
  "payload": {
    "diff_summary": "crates/lokiro-core/src/compiler.rs | 120 +++"
  },
  "created_at": "2026-11-30T03:00:00Z"
}
```

Standard `event_type` taxonomy:
- `context.doc_updated`, `context.patch_proposed`, `context.patch_resolved`
- `task.created`, `task.updated`, `task.claimed`, `task.progress`, `task.handoff`, `task.failed`
- `run.compiled`, `run.started`, `run.step_started`, `run.step_completed`, `run.paused`, `run.resumed`, `run.completed`, `run.failed`, `run.cancelled`
- `lease.acquired`, `lease.released`, `lease.expired`
- `worktree.created`, `worktree.merged`, `worktree.removed`
- `discussion.message_posted`
- `approval.requested`, `approval.resolved`
- `agent.registered`, `agent.heartbeat`, `agent.offline`

> When all direct Bottom-Up prerequisites (`depends_on_task_ids`) of a waiting parent task complete, the unlock event records `payload.reason = "prerequisites_unlocked"`. Run and step event payloads expose task/plan metadata directly without batch or lane indices.
