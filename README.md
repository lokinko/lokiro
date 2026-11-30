# Lokiro

**Lokiro** is a local-first, ToS-compliant multi-agent collaborative Working Space built with **Rust**, the official **`rmcp` MCP SDK**, **Axum**, **SQLite WAL (`sqlx`)**, and **React / Vite / Tailwind CSS / `@xyflow/react`**.

It gives human directors and heterogeneous AI coding agents (Antigravity, OpenAI Codex CLI, Codex Responses API, Gemini API) a shared operational substrate: governed Master Context, a Kanban + DAG task graph that compiles and executes from any node, wave-based serial/parallel scheduling, bounded peer discovery & discussion, glob file leases & Git worktree isolation, human-in-the-loop approvals, and deterministic audit replay.

---

## Key Features

- **Master Context Governance**
  - Versioned workspace knowledge base (`master_context_docs` + `master_context_revisions`) with pinned architectural invariants, role-targeted **Context Packet** slicing, optimistic concurrency (`base_version`), and controlled write-back via `context_propose_patch` + human approval.
- **Kanban + DAG Compile-and-Run from Any Node**
  - Manage tasks in synchronized Kanban columns and an interactive `@xyflow/react` DAG canvas.
  - Right-click or select **Compile & Run from Here** on any task node: Lokiro slices the downstream reachable subgraph, resolves unmet upstream prerequisites (`BlockAndWarn` | `IncludeUpstream` | `IgnoreUpstream`), runs Kahn cycle detection with exact cycle path reporting, and produces a deterministic `CompiledPlan` with a SHA-256 `plan_hash`.
- **Serial & Parallel Wave Scheduling**
  - Analyzes `write_scope` globs (`globset` + prefix overlap) and `IsolationMode` (`ReadOnly`, `SharedLock`, `GitWorktree`).
  - Disjoint scopes and `GitWorktree` tasks execute in parallel lanes within a Wave; conflicting `SharedLock` tasks are automatically split into sequential serial barriers with compiler diagnostics.
- **Bounded Discovery & Discussion**
  - Compiles task-scoped visibility matrices (`Isolated`, `UpDownOnly`, `SameWave`, `ChannelScoped`, `WorkspaceWide`) and message budgets (`message_budget` / `max_messages_per_run`) into `CompiledChannelSpec` entries so agents only see relevant peers and channels—preventing context bloat and aimless chatter.
  - Human directors can interject in any channel at any time with `[HUMAN DIRECTOR]` priority badges.
- **File Leases & Git Worktree Isolation**
  - Dual anti-conflict layer: advisory/enforced Glob File Leases with TTL expiration sweeper for `SharedLock` tasks, plus isolated Git worktrees (`.lokiro/worktrees/<run_id>/<task_id>`) with automatic diff/patch capture and reviewable merge/cleanup.
- **HITL Approvals & Audit Replay**
  - Unified approval queue for Master Context patches, `codex app-server` command execution requests (`item/commandExecution/requestApproval`), task handoffs, and worktree merges.
  - Every state transition, tool invocation, discussion message, and approval decision is recorded in an append-only `audit_events` log streamed over `/ws/events` for live updates and timeline scrubbing replay.
- **100% ToS-Compliant Antigravity & Codex Integration**
  - Zero token extraction, zero OAuth spoofing, zero session proxying.
  - Connects via official documented protocols only: MCP (`.agents/mcp_config.json`, `codex mcp add`), official CLIs (`codex app-server`, `codex exec --json`, `agy -p --output-format stream-json`), and user-configured API keys (`OPENAI_API_KEY` with `< 16` concurrency semaphore, `GEMINI_API_KEY`).

---

## Quickstart

### Prerequisites

- **Rust** `>= 1.88` (`stable` toolchain)
- **Node.js** `>= 20` & **pnpm** `>= 9` (for the web console)
- **Git** `>= 2.30` (for `GitWorktree` task isolation)
- Optional agent CLIs: `codex` (OpenAI Codex CLI) and/or `agy` (Antigravity CLI)

### 1. Build & Run the Control Plane

```bash
# Build the frontend bundle
cd web && pnpm install && pnpm build && cd ..

# Start the Lokiro HTTP + WebSocket + Streamable HTTP MCP server
cargo run -p lokiro-server -- serve --host 127.0.0.1 --port 7420 --db .lokiro/lokiro.db --web-dir web/dist
```

Once running:
- **Web Console**: `http://127.0.0.1:7420`
- **Streamable HTTP MCP Endpoint**: `http://127.0.0.1:7420/mcp`
- **REST API**: `http://127.0.0.1:7420/api/v1`
- **WebSocket Event Stream**: `ws://127.0.0.1:7420/ws/events`

### 2. Initialize Official Connectors

Generate `.agents/mcp_config.json` (for Antigravity) and print the `codex mcp add` registration command in a workspace:

```bash
cargo run -p lokiro-server -- init-connectors --workspace . --port 7420
```

### 3. Run the Stdio MCP Bridge (for stdio-only MCP clients)

For MCP hosts that launch a local subprocess over `stdin`/`stdout` instead of Streamable HTTP (either proxying to a running hub with `--hub` / `--server-url`, or opening the SQLite store directly via `--db`):

```bash
# Proxy mode against a running `lokiro serve` hub:
cargo run -p lokiro-server -- mcp-stdio --hub http://127.0.0.1:7420

# Direct local SQLite mode (when `--hub` is omitted):
cargo run -p lokiro-server -- mcp-stdio --db .lokiro/lokiro.db
```

Or register directly with Codex CLI:

```bash
codex mcp add lokiro -- lokiro mcp-stdio --hub http://127.0.0.1:7420
```

---

## Documentation

- [System Architecture & Tech Stack](docs/architecture.md)
- [Spec 01: Master Context Governance & DAG-to-Wave Compiler](docs/specs/01-master-context-and-dag-compiler.md)
- [Spec 02: Storage, Transactional Invariants & Audit Replay](docs/specs/02-storage-and-audit-replay.md)
- [Spec 03: Runtime Anti-Conflict & Compliant Agent Adapters](docs/specs/03-runtime-anti-conflict-and-compliance.md)
- [Spec 04: MCP Protocol (`rmcp`) & Control Plane Contracts](docs/specs/04-mcp-protocol-and-control-plane.md)
- [Spec 05: Kanban + DAG Web Console](docs/specs/05-kanban-dag-web-console.md)
