# Spec 03: Runtime Anti-Conflict & Compliant Agent Adapters

**Crate Owner**: `crates/lokiro-runtime` (`leases.rs`, `worktree.rs`, `adapter.rs`, `codex_cli.rs`, `antigravity.rs`, `api_clients.rs`, `mock.rs`)

---

## 1. Anti-Conflict Layer

Lokiro prevents concurrent agents from corrupting shared files through two complementary mechanisms based on each task's `IsolationMode`:

- **`ReadOnly`**: No write leases permitted; adapter executes with read-only instructions or worktree inspection.
- **`SharedLock`**: Executes in the workspace root using **Glob File Leases** (`file_leases`).
- **`GitWorktree`**: Executes inside an isolated Git worktree at `.lokiro/worktrees/<run_id>/<task_id>`.

### 1.1 Glob File Leases & TTL Sweeper (`leases.rs`)

1. **Path & Glob Normalization**:
   - All `glob_pattern` values are normalized (`\` → `/`, leading `./` stripped).
   - Patterns containing `..` segments or absolute roots outside the workspace are rejected with `LokiroError::PolicyViolation`.
2. **Scope Containment Check**:
   - Before acquiring a lease for `task_id`, `LeaseManager` (via `LeaseEvaluator::validate_task_lease_scope`) verifies that the requested `glob_pattern` falls within the task's declared `write_scope` (unless `exclusive == false` and within `read_scope`).
3. **Overlap Detection**:
   - Uses `lokiro-core::compiler::scopes_overlap` (`globset` + structural prefix matching) against all active leases (`released_at IS NULL AND expires_at > now`) in the same `workspace_id`.
   - An `exclusive = true` lease conflicts with any other task's `exclusive = true` or `exclusive = false` lease on overlapping globs (returning `LokiroError::LeaseDenied`).
   - Multiple `exclusive = false` (shared read) leases may coexist on overlapping globs.
4. **TTL & Background Sweeper**:
   - Default lease TTL: `300s` (configurable, max `3600s`).
   - Agents renew leases via `agent_heartbeat` or `lease_acquire` (idempotent extension if already owned by same `(task_id, agent_id, glob_pattern)`).
   - `lokiro-server` spawns a background sweeper every `15s` that sets `released_at = now` on expired leases and writes `lease.expired` to `audit_events`.

### 1.2 Git Worktree Isolation (`worktree.rs`)

For `IsolationMode::GitWorktree`, `WorktreeManager` isolates all filesystem edits:

1. **Provisioning**:
   - Path: `<workspace_root>/.lokiro/worktrees/<run_id>/<task_id>`
   - Branch: `lokiro/<run_id_8>/<task_id_8>` branched from the repository default branch (or specified base commit).
   - Command: `git worktree add -b <branch> <worktree_path> <base_ref>`
   - Records `worktree_path` on `run_steps` (with `PlannedTask.worktree_branch` previewed as `lokiro/task/{short_id}` at compile time) and emits `worktree.created`.
2. **Diff & Patch Capture**:
   - On `task_submit_handoff` (or step completion), runtime captures:
     - `git status --porcelain`
     - `git diff --stat` stored in `RunStep.diff_summary` and unified diff patch saved under `.lokiro/patches/<run_id>/<task_id>.patch`.
3. **Merge & Cleanup**:
   - If the task's `ApprovalPolicy` is `OnComplete` or `Always`, or if the compiler flagged `WORKTREE_MERGE_OVERLAP`, Lokiro creates an `ApprovalRequest` (`ApprovalKind::TaskCompletion` or `ApprovalKind::FileConflictOverride`) showing the captured diff.
   - Once approved (or automatically if policy permits and merge is clean), Lokiro merges `<branch>` into the target branch (`git merge --no-ff` or `--ff-only`), emits `worktree.merged`, and runs `git worktree remove --force <worktree_path>` + `git branch -D <branch>`.
   - On `RunStatus::Cancelled` or `Failed`, worktrees can be preserved for inspection or pruned via `cleanup_run_worktrees(run_id)`.

---

## 2. `RuntimeAdapter` Trait Contract (`adapter.rs`)

```rust
pub trait RuntimeAdapter: Send + Sync {
    fn name(&self) -> &'static str;
    fn provider(&self) -> AgentProvider;
    fn transport(&self) -> AgentTransport;

    fn health_check(&self) -> BoxFuture<'_, LokiroResult<RuntimeHealth>>;

    fn execute(
        &self,
        ctx: ExecutionContext,
        events: mpsc::Sender<AdapterEvent>,
    ) -> BoxFuture<'_, LokiroResult<ExecutionOutcome>>;

    fn cancel(&self, _step_id: &str) -> BoxFuture<'_, LokiroResult<()>> {
        Box::pin(async { Ok(()) })
    }
}
```

`ExecutionContext` (aliased as `StepExecutionContext`) supplies:
- `workspace_root: PathBuf`, `working_dir: PathBuf` (worktree path for `GitWorktree`, else workspace root)
- `workspace_id: String`, `run_id: Option<String>`, `step_id: String`, `agent_id: String`, `task: TaskNode`, `prompt: String`, `model: Option<String>`, `effort: Option<ReasoningEffort>` (propagated to `codex exec -c model_reasoning_effort=...`, `codex app-server` `turn/start.effort`, `CodexApiAdapter` `reasoning.effort`, and `GeminiApiAdapter` `thinkingConfig.thinkingBudget`)
- `mcp_server_url: Option<String>` (so CLI agents can call Lokiro MCP tools during execution)
- `approval_handler: Option<ApprovalCallback>` (bridged via `ApprovalBridge` to block on Lokiro HITL approvals)

---

## 3. Compliant Runtime Adapters

> **ToS Compliance Guarantee**: None of these adapters extract, read, decrypt, or proxy IDE/CLI OAuth tokens or cookies. Local CLI adapters execute official vendor binaries under the user's own authenticated local environment, and API adapters require explicit user-supplied API keys (`OPENAI_API_KEY`, `GEMINI_API_KEY`).

### 3.1 `CodexAppServerAdapter` (Official Bidirectional JSON-RPC)

Runs `codex app-server` as a child process over `stdin`/`stdout` JSON-RPC 2.0:

```mermaid
sequenceDiagram
    participant RT as CodexAppServerAdapter
    participant CLI as codex app-server (stdio)
    participant HITL as Lokiro Approvals Queue

    RT->>CLI: {"jsonrpc":"2.0","id":1,"method":"initialize","params":{...}}
    CLI-->>RT: {"jsonrpc":"2.0","id":1,"result":{...}}
    RT->>CLI: {"jsonrpc":"2.0","id":2,"method":"thread/start","params":{"cwd":"<working_dir>"}}
    CLI-->>RT: {"jsonrpc":"2.0","id":2,"result":{"threadId":"..."}}
    RT->>CLI: {"jsonrpc":"2.0","id":3,"method":"turn/start","params":{"threadId":"...","input":[...]}}

    loop Streaming Notifications & Server Requests
        CLI-->>RT: notification: item/agentMessage/delta
        RT->>RT: Emit AdapterEvent::OutputDelta -> audit_events / WS
        CLI-->>RT: request (id=99): item/commandExecution/requestApproval
        RT->>HITL: Create ApprovalRequest (Kind=CommandExecution, status=Pending)
        HITL-->>RT: Human resolves (Approved / Rejected)
        RT->>CLI: {"jsonrpc":"2.0","id":99,"result":{"decision":"accept" | "decline"}}
    end

    CLI-->>RT: notification: turn/completed
```

- Every `item/commandExecution/requestApproval` and file-change approval request from `codex app-server` is translated into a Lokiro `ApprovalRequest` (`ApprovalKind::CommandExecution`), pausing only that turn while other independent ready DAG tasks keep running.
- Respects `TaskNode.approval_policy`: `None` auto-approves within `write_scope`, `BeforeExecute`/`Always` always routes to the Human Director queue.

### 3.2 `CodexExecAdapter` (Official Non-Interactive JSONL CLI)

Invokes the official Codex CLI headless runner:
```bash
codex exec --json --cd <working_dir> "<rendered_context_packet_and_task_prompt>"
```
- Parses newline-delimited JSON events (`--json`) from `stdout` in real time.
- Emits `AdapterEvent::Progress` and `AdapterEvent::Artifact` to `audit_events` and WebSocket subscribers.
- Intended for `GitWorktree` or `ReadOnly` steps where interactive command approvals are not required or workspace sandbox flags match `TaskNode.isolation_mode`.

### 3.3 `AntigravityConnector`, `AntigravityConversationAdapter` & `AntigravityCliAdapter`

1. **`AntigravityConnector`** (`lokiro init-connectors`):
   - Writes `.agents/mcp_config.json` in the workspace root (merging safely if the file already exists) with an entry for `lokiro`:
     - Streamable HTTP entry (`"serverUrl": "http://127.0.0.1:7420/mcp"`) or stdio bridge (`command: "lokiro", args: ["mcp-stdio", "--hub", "http://127.0.0.1:7420"]`).
   - Allows interactive Antigravity IDE sessions to register via `agent_register`, discover ready tasks via `task_list_ready` / `task_claim_next`, acquire file leases, and collaborate with Codex or API agents on the same DAG.
2. **`AntigravityConversationAdapter`** (`AgentTransport::AntigravityConversation`):
   - Uses ONLY the official environment variables injected inside an active Antigravity session (`ANTIGRAVITY_LS_ADDRESS`, `ANTIGRAVITY_CSRF_TOKEN`, optional `ANTIGRAVITY_PROJECT_ID`) to call the local Connect HTTP+JSON `product.v1.ConversationService` (`CreateConversation` + `GetConversation`).
   - Automatically ensures `.agents/mcp_config.json` is written for the workspace so spawned Antigravity conversations can call Lokiro MCP tools directly, then tracks `RUN_STATE_RUNNING -> RUN_STATE_IDLE` to unlock ready parent tasks in the Bottom-Up DAG.
3. **`AntigravityCliAdapter`**:
   - Invokes the official Antigravity CLI when installed (`agy` on `PATH`):
     ```bash
     agy -p "<rendered_prompt>" --output-format stream-json
     ```
   - Sets current working directory to `<working_dir>` (worktree or workspace root) and streams JSON events to Lokiro's audit & progress pipeline.

### 3.4 `CodexApiAdapter` (BYO `OPENAI_API_KEY`, Semaphore `< 16`)

- Calls the official OpenAI Responses API (`POST https://api.openai.com/v1/responses`) with `stream: true` over `reqwest`.
- Reads `OPENAI_API_KEY` from process environment (`LokiroError::Runtime` if unset; never logged or stored in SQLite).
- Enforces a global `Arc<tokio::sync::Semaphore>` strictly bounded to **`< 16`** concurrent requests (default `8`, hard maximum `15`, validated at startup).
- Supports tool-calling bridges back into Lokiro's `context_read_doc`, `discussion_post`, and `task_submit_handoff` operations.

### 3.5 `GeminiApiAdapter` (BYO `GEMINI_API_KEY`)

- Calls Google's official Gemini API (`generativelanguage.googleapis.com`) using `GEMINI_API_KEY` from the process environment.
- Supports streaming responses, structured JSON handoff extraction, and bounded retry with exponential backoff on HTTP `429`/`503`.

### 3.6 `MockAgentAdapter` (CI & Deterministic E2E)

- In-process adapter (`AgentTransport::InProcess`, `AgentProvider::Mock`).
- Executes deterministic scripted behaviors per task title/tag (e.g., claim → acquire lease → sleep `N`ms → post bounded discussion message → propose context patch or submit handoff), enabling fast CI tests for Bottom-Up DAG compilation, dependency unlocking, lease conflicts, approvals, and audit replay without external API calls or CLIs.
