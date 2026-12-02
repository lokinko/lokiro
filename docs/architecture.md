# Lokiro System Architecture & Tech Stack

## 1. Executive Summary

**Lokiro** is a local-first multi-agent collaborative Working Space that unifies **Master Context governance**, a **Kanban + DAG task compiler**, **Bottom-Up DAG execution**, **bounded peer communication**, **file/worktree conflict prevention**, **human-in-the-loop (HITL) approvals**, and **append-only audit replay**.

Unlike chat-only orchestrators or fragile prompt wrappers, Lokiro treats multi-agent software engineering as a **compiled, transactional workflow**:

1. **Deterministic Compilation**: Selecting any task node in the DAG compiles an immutable `CompiledPlan` (with a SHA-256 `plan_hash`) containing deterministically ordered Bottom-Up `PlannedTask` entries (`depends_on_task_ids`), conflict/scope diagnostics, bounded peer visibility rules, and context packet slices.
2. **Atomic Execution State**: SQLite in WAL mode with foreign keys enforces atomic task claims, optimistic revision checks, TTL file leases, and an append-only audit log.
3. **Strict Protocol & ToS Compliance**: Agents connect exclusively via the official `rmcp` MCP server, official vendor CLIs (`codex app-server`, `codex exec`, `agy`), or user-supplied API keys.

---

## 2. System Component Topology

```mermaid
flowchart TB
    subgraph Clients["Clients & External Agent Runtimes"]
        UI["Web Console\n(React 19 + TaskTreeView + Tailwind)"]
        AGY_IDE["Antigravity IDE / CLI\n(.agents/mcp_config.json / agy -p)"]
        CODEX_CLI["Codex CLI\n(codex mcp add / app-server / exec)"]
        API_AGENTS["API Agents\n(Codex Responses API <16 / Gemini API)"]
    end

    subgraph Server["lokiro-server (Axum 0.8 + Tokio + CLI)"]
        REST["REST API\n/api/v1/*"]
        WS["WebSocket Hub\n/ws/events"]
        MCP_HTTP["Streamable HTTP MCP\n/mcp"]
        MCP_STDIO["Stdio Bridge\nlokiro mcp-stdio"]
        ORCH["Workflow Run Orchestrator\n& Background Sweepers"]
    end

    subgraph Libraries["Core Workspace Crates"]
        MCP["lokiro-mcp\n(rmcp v3 Server, 18 Tools, 3 Resources)"]
        RUNTIME["lokiro-runtime\n(Adapters, Lease Enforcer, Git Worktrees)"]
        CORE["lokiro-core\n(Domain DTOs, DAG Compiler, Context Slicer)"]
        STORE["lokiro-store\n(sqlx 0.8 SQLite WAL + Audit Log)"]
    end

    subgraph Storage["Local Workspace Persistence"]
        DB[("SQLite WAL DB\n.lokiro/lokiro.db")]
        WT[("Git Worktrees\n.lokiro/worktrees/<run>/<task>")]
        REPO[("Target Git Repository")]
    end

    UI <-->|"HTTP / WS"| REST
    UI <-->|"Real-time Events"| WS
    AGY_IDE <-->|"MCP HTTP or Stdio"| MCP_HTTP
    AGY_IDE <-->|"MCP Stdio"| MCP_STDIO
    CODEX_CLI <-->|"MCP HTTP or Stdio"| MCP_HTTP
    CODEX_CLI <-->|"JSON-RPC / JSONL"| RUNTIME
    API_AGENTS <-->|"SSE / HTTPS"| RUNTIME

    MCP_HTTP --> MCP
    MCP_STDIO --> MCP
    MCP --> CORE
    MCP --> STORE
    REST --> CORE
    REST --> STORE
    REST --> ORCH
    ORCH --> RUNTIME
    ORCH --> CORE
    ORCH --> STORE
    RUNTIME --> CORE
    RUNTIME --> STORE
    RUNTIME --> WT
    RUNTIME --> REPO
    STORE --> DB
```

---

## 3. Lifecycle Sequence: Compile, Claim, Execute, Approve & Replay

```mermaid
sequenceDiagram
    actor Human as Human Director (Web UI)
    participant Server as lokiro-server / REST
    participant Compiler as lokiro-core Compiler
    participant Store as lokiro-store (SQLite WAL)
    participant Runtime as lokiro-runtime Adapter
    participant Agent as Agent (Codex / Antigravity)

    Human->>Server: POST /api/v1/workspaces/{id}/compile (entry_task_ids)
    Server->>Store: Load tasks, edges, context docs
    Server->>Compiler: compile_workflow_with_docs(tasks, edges, docs, options)
    Compiler-->>Server: CompiledPlan (bottom-up PlannedTask DAG, leaf gates, visibility, plan_hash)
    Server-->>Human: Return preview plan & diagnostics

    Human->>Server: POST /api/v1/workspaces/{id}/runs (entry_task_ids, dispatch mode)
    Server->>Store: Persist workflow_runs + run_steps + compiled channels + audit_event
    opt Stage 1: Top-Down Understanding & Leaf Decomposition
        Server->>Runtime: BFS unexpanded Human leaves -> create <=3 Agent leaf cases/layer
        Server->>Store: replan_run_after_decomposition(updated bottom-up PlannedTask DAG)
    end
    Server->>Runtime: Dispatch Ready leaf cases (bottom-up -> human confirm -> parent)

    Agent->>Server: MCP task_claim_next / Adapter turn/start
    Server->>Store: claim_task_atomic(task_id, agent_id)
    Store-->>Server: Claimed Task + ContextPacket

    opt Agent modifies shared files
        Agent->>Server: MCP lease_acquire(["crates/lokiro-core/**"])
        Server->>Store: Check non-overlapping active leases & insert file_leases
    end

    opt Command or Master Context patch requires approval
        Agent->>Server: MCP human_request_approval / app-server requestApproval
        Server->>Store: Insert approvals (Pending) + audit_event
        Server-->>Human: WS broadcast approval.requested
        Human->>Server: POST /api/v1/approvals/{id}/resolve (Approved)
        Server->>Store: Update approvals + apply patch / resume turn + audit_event
    end

    Agent->>Server: MCP task_submit_handoff(summary, artifacts)
    Server->>Store: Mark step Completed, unlock ready parent steps (prerequisites_unlocked), emit audit_event
    Server-->>Human: WS broadcast run.step_completed
```

---

## 4. Tech Stack & Architectural Rationale

| Layer | Choice | Rationale |
| :--- | :--- | :--- |
| **Language & Async Runtime** | **Rust** (`>= 1.88`) + **Tokio 1** (`full`) | Zero-cost concurrency for parallel subagent adapters, deterministic compiler invariants via strong algebraic enums, single static binary distribution with zero runtime dependencies. |
| **MCP SDK** | **Official `rmcp` (`3.12`)** (`server`, `macros`, `transport-io`, `transport-streamable-http-server`) | First-party Rust Model Context Protocol implementation supporting both Streamable HTTP (`/mcp`) and `stdio` transports with `schemars` (`1.x`) JSON Schemas via `#[tool_router]`. |
| **HTTP & WebSocket Server** | **Axum 0.8** (`ws`, `macros`) + **tower-http** | Tower-native middleware ecosystem, seamless mounting of `rmcp`'s `StreamableHttpService` alongside `/api/v1/*` REST routes and `/ws/events` WebSocket fan-out. |
| **Persistence** | **SQLite** via **`sqlx 0.8`** (`sqlite`, `runtime-tokio`, `migrate`) | Zero-config single-file local database (`.lokiro/lokiro.db`). WAL mode enables concurrent reads during writes; `BEGIN IMMEDIATE` transactions guarantee atomic task claims and conflict-free file lease checks without an external Postgres daemon. |
| **Scope Matching & Hashing** | **`globset`** + **`sha2`** | Fast compiled glob automata for `write_scope` conflict analysis and lease overlap checks; SHA-256 for deterministic `plan_hash` and content-addressable context revisions. |
| **Web Console** | **React 19** + **TypeScript** + **Vite** + **Tailwind CSS** + **`lucide-react`** | Responsive dual Kanban + hierarchical `TaskTreeView` DAG workbench with Bottom-Up run preview (`RunConfirmModal`), live run/session controls, inline diff viewers, and timeline scrubbing. |

---

## 5. Five-Crate Workspace Boundaries

Lokiro enforces strict dependency layering across five Rust workspace crates under `crates/`:

```mermaid
flowchart LR
    SERVER["lokiro-server"] --> MCP["lokiro-mcp"]
    SERVER --> RUNTIME["lokiro-runtime"]
    SERVER --> STORE["lokiro-store"]
    SERVER --> CORE["lokiro-core"]
    MCP --> STORE
    MCP --> CORE
    RUNTIME --> STORE
    RUNTIME --> CORE
    STORE --> CORE
```

| Crate | Responsibility | Allowed Dependencies | Must NOT Contain |
| :--- | :--- | :--- | :--- |
| **`lokiro-core`** | Pure domain DTOs & enums (`model.rs`), DAG Workflow Compiler (`compiler.rs`), Bounded Discovery compiler, Context Packet builder (`context.rs`), `LokiroError`. | `serde`, `serde_json`, `globset`, `sha2`, `chrono`, `uuid`, `thiserror`, `schemars` | Database pools, filesystem I/O, network clients, Tokio tasks, Axum/rmcp types. |
| **`lokiro-store`** | SQLite schema migrations, `Store` repository, `claim_task_atomic`, optimistic `base_version` locking, TTL lease sweeper queries, append-only `audit_events`, broadcast event bus. | `lokiro-core`, `sqlx`, `tokio`, `serde_json`, `chrono`, `uuid`, `tracing` | HTTP handlers, MCP tool routing, external CLI spawning. |
| **`lokiro-runtime`** | `RuntimeAdapter` trait (`ExecutionContext`/`StepExecutionContext`, `ExecutionOutcome`), `LeaseManager`, `WorktreeManager` (`.lokiro/worktrees/`), compliant adapters (`CodexAppServerAdapter`, `CodexExecAdapter`, `AntigravityConnector`, `AntigravityCliAdapter`, `CodexApiAdapter`, `GeminiApiAdapter`, `MockAgentAdapter`). | `lokiro-core`, `tokio`, `reqwest`, `globset`, `serde_json`, `chrono`, `uuid`, `futures` | Axum routes, WebSocket state, SQL DDL strings. |
| **`lokiro-mcp`** | Official `rmcp` server (`LokiroMcpServer`), 18 `#[tool]` handlers, 3 MCP Resource handlers (`lokiro://...`), Streamable HTTP service factory & stdio server/HTTP proxy (`proxy.rs`). | `lokiro-core`, `lokiro-store`, `lokiro-runtime`, `rmcp`, `schemars`, `serde`, `serde_json`, `tokio`, `anyhow` | Direct CLI spawning, React asset serving, REST `/api/v1` routes. |
| **`lokiro-server`** | Binary entrypoint (`lokiro`), `clap` CLI (`serve`, `mcp-stdio`, `init-connectors`), Axum router (`/api/v1/*`, `/ws/events`, `/mcp`, static `web/dist`), workflow orchestrator & background sweepers. | All 4 internal crates + `axum`, `tower-http`, `clap`, `anyhow`, `tracing-subscriber` | Business logic that belongs in `lokiro-core` or raw SQL that belongs in `lokiro-store`. |

---

## 6. Legal Subscription & API Integration Compliance Matrix

Lokiro is architected to be **100% compliant with vendor Terms of Service**:
- **Never** extract, copy, decrypt, refresh, or proxy personal IDE/CLI OAuth tokens or session cookies.
- **Never** impersonate first-party IDE clients or reverse-engineer private endpoints.
- **Always** integrate through officially documented local MCP configs, documented vendor CLIs running under the user's own authenticated local session, or explicit user-provided API keys.

| Platform / Provider | Integration Mode | Transport / Invocation | Auth Mechanism | Concurrency & Guardrails |
| :--- | :--- | :--- | :--- | :--- |
| **Antigravity (IDE / Agent)** | `AntigravityConnector` (MCP Client) | Generates `.agents/mcp_config.json` pointing to `http://127.0.0.1:7420/mcp` or `lokiro mcp-stdio` | Managed natively by Antigravity IDE | Bounded by compiled `DiscoveryPolicy` & `CompiledChannelSpec` |
| **Antigravity CLI** | `AntigravityCliAdapter` (Optional headless) | `agy -p "<prompt>" --output-format stream-json` | User's authenticated `agy` local CLI session | Process-isolated per step; stdout JSON stream parsed to `audit_events` |
| **OpenAI Codex CLI (Interactive MCP)** | Codex MCP Registration | `codex mcp add lokiro -- lokiro mcp-stdio --hub http://127.0.0.1:7420` (or HTTP MCP config) | Managed natively by Codex CLI | Agent uses Lokiro MCP tools for claims, leases, and context |
| **OpenAI Codex App-Server** | `CodexAppServerAdapter` (Supervised) | Bidirectional JSON-RPC over stdio: `initialize` → `thread/start` → `turn/start` | User's authenticated `codex` local CLI session | `item/commandExecution/requestApproval` forwarded to Lokiro HITL `approvals` |
| **OpenAI Codex Exec** | `CodexExecAdapter` (One-shot) | `codex exec --json --cd <worktree_or_workspace>` | User's authenticated `codex` local CLI session | Runs inside assigned `.lokiro/worktrees/<run>/<task>` directory |
| **OpenAI Codex / Responses API** | `CodexApiAdapter` (BYO Key) | HTTPS `POST /v1/responses` (SSE streaming) | `OPENAI_API_KEY` env var | Strictly bounded by `tokio::sync::Semaphore` with permits `< 16` (default `8`, hard cap `15`) |
| **Google Gemini API** | `GeminiApiAdapter` (BYO Key) | Official Gemini REST/SSE API | `GEMINI_API_KEY` env var | Configurable rate-limit semaphore & token budget tracking |
| **Deterministic CI / Tests** | `MockAgentAdapter` | In-process Rust async task | None | Deterministic scripted responses for compiler, lease, and replay E2E tests |

---

## 7. Non-Functional & Security Guarantees

1. **Localhost Binding by Default**: `lokiro serve` binds `127.0.0.1:7420` (`--host 127.0.0.1 --port 7420`) by default so unauthenticated traffic is restricted to the local loopback interface.
2. **Workspace Path Confinement**: `FileLease` globs, `write_scope` patterns, and `context_read_doc` / Git worktree paths are canonicalized and validated against the workspace root; path traversal (`..` escaping root) and symlink escapes are rejected with `LokiroError::PolicyViolation`.
3. **Zero Credential Persistence**: Lokiro never writes `OPENAI_API_KEY`, `GEMINI_API_KEY`, or external session credentials to SQLite or `audit_events`. Secrets remain in process environment variables only.
4. **Deterministic Replayability**: Every workflow run captures an immutable `CompiledPlan` snapshot (`plan_hash`), task input `ContextPacket` hashes, and ordered `audit_events` (`seq` monotonic integer) so any run can be reconstructed step-by-step in the Timeline Replay UI.
5. **Crash Resilience & Lease Recovery**: SQLite WAL survives unclean shutdowns; background sweepers expire stale `file_leases` (`expires_at < now`) and mark unresponsive agents `Offline` when heartbeats exceed TTL, releasing blocked work cleanly.
6. **Subprocess Hygiene**: Child CLI processes (`codex app-server`, `codex exec`, `agy`) are spawned with `kill_on_drop(true)`, isolated working directories (`--cd`), and captured `stdout`/`stderr` streams bounded in memory.
