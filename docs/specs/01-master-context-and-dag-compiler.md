# Spec 01: Master Context Governance & DAG Workflow Compiler

**Crate Owner**: `crates/lokiro-core` (`model.rs`, `context.rs`, `compiler.rs`, `policy.rs`)

---

## 1. Master Context Governance

Lokiro replaces ad-hoc copy-pasted system prompts with a **versioned, sliceable, human-governed Master Context** per workspace.

### 1.1 Data Model Overview (`model.rs`)

- **`MasterContextDoc`**: Named markdown document scoped to a `workspace_id`:
  - `id: String`, `workspace_id: String`, `slug: String` (unique per workspace, e.g. `"architecture-invariants"`, `"api-contracts"`), `title: String`
  - `pinned: bool` — pinned docs are **always** injected into every `ContextPacket`, regardless of task scope
  - `tags: Vec<String>` — e.g. `["backend", "storage", "rust"]` used for relevance matching against task metadata/scopes
  - `version: i64` (monotonically incremented on every committed revision)
  - `content: String`, `updated_by: String`
- **`MasterContextRevision`**: Immutable snapshot created whenever a document is created, directly edited by a Human Director, or updated via an approved `ContextPatchProposal`. Stores `(id, doc_id, workspace_id, version, content, summary, author, created_at)`.
- **`ContextPatchProposal`**: Agent-proposed modification targeting `(doc_id, base_version)` with `proposed_content`, `diff_summary`, `rationale`, `proposer_agent_id`, `task_id`, and `status: PatchStatus` (`Pending | Approved | Rejected | Applied | Superseded`).

### 1.2 Context Packet Slicing (`context.rs`)

Instead of dumping the entire workspace documentation into every agent turn, `lokiro-core::context::build_context_packet` constructs a bounded `ContextPacket` for a specific `(TaskNode, RunStep)`:

```rust
pub struct ContextPacket {
    pub workspace_id: String,
    pub run_id: Option<String>,
    pub task_id: String,
    pub task_title: String,
    pub task_description: String,
    pub isolation_mode: IsolationMode,
    pub write_scope: Vec<String>,
    pub read_scope: Vec<String>,
    pub pinned_docs: Vec<MasterContextDoc>,
    pub scoped_docs: Vec<MasterContextDoc>,
    pub upstream_handoffs: Vec<UpstreamHandoffSlice>,
    pub active_leases: Vec<FileLease>,
    pub visible_channels: Vec<CompiledChannelSpec>,
    pub total_estimated_tokens: usize,
    pub packet_sha256: String,
}
```

**Slicing Algorithm**:
1. **Pinned Inclusion**: All `MasterContextDoc` entries with `pinned == true` are added first (sorted deterministically by `slug`).
2. **Scope Relevance Scoring**: Remaining docs are scored against the task's `context_doc_ids`, `write_scope`, `read_scope`, and `tags`:
   - `+100` if `doc.id` is explicitly listed in `task.context_doc_ids`.
   - `+50` per matching tag/path prefix between `doc.tags` and `task.write_scope` / `task.read_scope` / `task.metadata`.
3. **Token Budget Enforcement**: Docs with score `> 0` are included in descending score order (tie-broken by `slug`) until `token_budget` (default `8,192` tokens, estimated at `ceil(bytes / 4)`) is reached. Remaining docs are listed by ID in `ContextPlanEntry` so agents can fetch them on demand via `context_read_doc`.
4. **Upstream Handoffs**: Immediate `HardDependency`, `ArtifactHandoff`, and `SoftContext` completed predecessors contribute their `RunStep.handoff_summary` and `diff_summary`.

### 1.3 Controlled Write-Back & Optimistic Locking

Agents **never** overwrite Master Context documents directly.
1. Agent calls MCP tool `context_propose_patch(doc_id, base_version, proposed_content, diff_summary, rationale)`.
2. Store verifies `doc.version == base_version`; if mismatched, returns `LokiroError::Conflict`.
3. Store inserts a `ContextPatchProposal` (`Pending`) and an `ApprovalRequest` (`ApprovalKind::ContextPatch`, `ApprovalStatus::Pending`) and emits `context.patch_proposed`.
4. When a Human Director approves the patch via `POST /api/v1/context/proposals/{proposal_id}/resolve` (or `/api/v1/approvals/{approval_id}/resolve`):
   - Within a single SQLite transaction, `master_context_docs` is checked for `version == base_version` (if another patch landed first, this proposal is marked `PatchStatus::Superseded` and `LokiroError::Conflict` is returned).
   - Otherwise, `version` increments to `base_version + 1`, a new `MasterContextRevision` is appended, the proposal transitions to `PatchStatus::Applied`, and an `audit_events` row is written.

---

## 2. DAG Workflow Compiler (`compiler.rs`)

Lokiro allows a Human Director to click **"Compile & Run from Here"** on **any node** in the Kanban/DAG graph—not just root nodes.

### 2.1 Compiler Inputs & Outputs (`compiler.rs` & `model.rs`)

Entrypoints: `compile_workflow(tasks, edges, pinned_doc_ids, options)` and `compile_workflow_with_docs(tasks, edges, docs, options)`.

```rust
pub struct CompileOptions {
    pub entry_task_ids: Vec<String>, // 1+ arbitrary starting top/root nodes
    pub include_pinned_context: bool,
}

pub enum TaskAuthorType {
    Human, // Human-created root or parent nodes
    Agent, // Agent-created child cases (max 1 layer under Human nodes, max 3 children per layer)
}
```

**Unified Two-Stage Execution Policy**:
1. **Stage 1 (Top-Down Understanding & Decomposition)**: When a run starts, `lokiro-server` walks downward from `entry_task_ids` across `Human`-created tasks, automatically decomposes unexpanded human leaf nodes into `<= 3` `Agent` leaf cases (strictly max 1 layer under human nodes), and atomically replans the run before leaf execution starts.
2. **Stage 2 (Bottom-Up Leaf Implementation, Human Acceptance & Upward Roll-up)**: `compile_workflow_with_docs` ALWAYS schedules pure Bottom-Up DAG dependencies (`edge.to_task_id -> edge.from_task_id`), marks bottom leaf cases (`leaf_task_ids`, with empty `depends_on_task_ids`) as immediately ready, enforces explicit human confirmation (`ApprovalKind::TaskCompletion`) on every leaf (`human_confirm_task_ids`), and unlocks each parent task immediately as soon as its direct prerequisites (`depends_on_task_ids`) complete—rolling child handoffs (`upstream_handoff_task_ids`) upward without waiting on unrelated branches.

**Output (`CompiledPlan`)**:
- `plan_hash: String` — SHA-256 hex digest of canonical plan JSON
- `workspace_id: String`
- `entry_task_ids: Vec<String>`
- `included_task_ids: Vec<String>` (deterministically sorted)
- `execution_order: ExecutionOrder` (always `bottom_up`)
- `leaf_task_ids: Vec<String>`
- `human_confirm_task_ids: Vec<String>`
- `tasks: Vec<PlannedTask>` (ordered deterministically by Bottom-Up topological depth ascending, then `priority DESC, created_at ASC, id ASC`)
- `channels: Vec<CompiledChannelSpec>`
- `visibility_matrix: Vec<VisibilityEntry>`
- `context_plan: Vec<ContextPlanEntry>`
- `diagnostics: Vec<CompilerDiagnostic>` (includes `HIERARCHY_MAX_CHILDREN_EXCEEDED`, `AGENT_SUBTASK_DEPTH_EXCEEDED`, `LEAF_HUMAN_CONFIRMATION_ENABLED`, `WORKTREE_MERGE_OVERLAP`, `EMPTY_WRITE_SCOPE_WILDCARD`, `DAG_CYCLE_DETECTED`)
- `has_errors: bool`
- `compiled_at: DateTime<Utc>`

### 2.2 Step 1: Arbitrary Entry-Node BFS Downward Slicing

1. Validate that all `entry_task_ids` exist and are not `TaskStatus::Cancelled`.
2. Perform deterministic **BFS** following outgoing `task_edges` (`from_task_id -> to_task_id`, sorted by `(kind, to_task_id)`) starting from `entry_task_ids` to collect the reachable descendant subgraph `S`.
3. Skip edges whose target is `TaskStatus::Cancelled` (emit `DiagnosticSeverity::Info`).

### 2.3 Step 2: Bottom-Up Dependency Reversal & Mandatory Leaf Confirmation

1. Invert internal edges `(from -> to) ∈ S` into Bottom-Up execution dependencies `to -> from` so all bottom leaf nodes (`leaf_task_ids`, nodes with 0 non-cancelled children in `S`) sit at topological depth 0 with empty `depends_on_task_ids`.
2. Mark every leaf node in `leaf_task_ids` (plus any task with `ApprovalPolicy::OnComplete | Always`) in `human_confirm_task_ids`, emitting `LEAF_HUMAN_CONFIRMATION_ENABLED`. Parent tasks wait only for their own child tasks (`depends_on_task_ids`) to reach `Done` (human-confirmed when applicable) and receive child handoffs via `ContextPlanEntry.upstream_handoff_task_ids`.

### 2.4 Step 3: Kahn Topological Sort & Exact Cycle Extraction

Using Bottom-Up edges `(child -> parent)` where `child ∈ S ∧ parent ∈ S`:
1. Compute in-degree `indeg[v]` for all `v ∈ S`.
2. Initialize deterministic `BTreeSet` queue with nodes having `indeg == 0` (ordered by `(Reverse(priority), created_at, id)`).
3. Pop nodes in Kahn order to compute **topological dependency layers** (`topo_depth[v] = max(topo_depth[u] + 1)` over predecessors `u`, or `0` if no internal predecessors).
4. **If `visited_count < |S|`**: A cycle exists in the remaining nodes `R = { v ∈ S | indeg[v] > 0 }`.
   - Extract an **exact cycle path** via deterministic DFS restricted to `R`: when encountering `w ∈ on_stack`, slice `path[idx(w)..] + [w]` (e.g. `["task-a", "task-b", "task-a"]`).
   - Emit `DiagnosticSeverity::Error` (`DAG_CYCLE_DETECTED`) with `task_ids` containing the cycle path, and return/surface `LokiroError::CycleDetected(cycle_path)` or `has_errors = true` plan diagnostics.

### 2.5 Step 4: `globset` + Prefix `write_scope` Conflict Analysis

The compiler analyzes `write_scope` globs and `IsolationMode` across tasks that may execute concurrently (pairs without a DAG ancestor/descendant ordering):

1. **Isolation Mode Rules**:
   - If `A.isolation_mode == IsolationMode::ReadOnly` or `B.isolation_mode == IsolationMode::ReadOnly`: **No write conflict**.
   - If `A.isolation_mode == IsolationMode::GitWorktree` and `B.isolation_mode == IsolationMode::GitWorktree`: **No runtime file conflict** (each executes in `.lokiro/worktrees/<run_id>/<task_id>`). If their `write_scope` globs overlap, the compiler emits `DiagnosticSeverity::Warning` (`WORKTREE_MERGE_OVERLAP`) so the human anticipates merge reconciliation.
   - If **at least one** task uses `IsolationMode::SharedLock` and both tasks mutate files:
     - An empty `write_scope` on a `SharedLock` task is treated conservatively as `["**/*"]` with `DiagnosticSeverity::Warning` (`EMPTY_WRITE_SCOPE_WILDCARD`).
     - The compiler does **not** serialize overlapping `SharedLock` tasks with static barriers; instead, concurrent `SharedLock` overlap is protected dynamically at execution time via TTL-backed `file_leases` (`claim_task_atomic` and `lease_acquire` overlap checks using `scopes_overlap`).

2. **Glob Overlap Predicate `scopes_overlap(patterns_a, patterns_b)`**:
   For each pair `(pa, pb)` normalized with forward slashes and trimmed `./`:
   - **Rule A (Universal Wildcard)**: If either pattern is `*`, `**`, or `**/*`, overlap is `true`.
   - **Rule B (Anchor Path Matching via `globset`)**: Generate probe paths from each pattern's literal prefix/segments, compile `globset::GlobSet` for `patterns_a` and test `patterns_b` probes (and vice versa).
   - **Rule C (Structural Prefix Overlap)**: Extract literal directory prefixes before the first glob metacharacter (`*`, `?`, `[`, `{`). If `prefix_a == prefix_b`, or one is a directory prefix of the other, overlap is `true`.

### 2.6 Step 5: Deterministic Bottom-Up `PlannedTask` Materialization

Instead of grouping tasks into synchronous execution batches or static barriers, the compiler materializes a flat, deterministically ordered `CompiledPlan.tasks: Vec<PlannedTask>` that preserves the exact Bottom-Up DAG dependency graph:

```rust
pub struct PlannedTask {
    pub task_id: String,
    pub isolation_mode: IsolationMode,
    pub write_scope: Vec<String>,
    pub assigned_agent_id: Option<String>,
    pub worktree_branch: Option<String>, // preview format: lokiro/task/{short_id}
    pub is_leaf: bool,
    pub requires_human_confirmation: bool,
    pub created_by_type: TaskAuthorType,
    pub depends_on_task_ids: Vec<String>, // sorted Bottom-Up prerequisite child task IDs; empty for leaves
}
```

1. **Deterministic Ordering**: `CompiledPlan.tasks` is ordered by `(topo_depth ASC, priority DESC, created_at ASC, id ASC)`.
2. **Branch-Independent Unlocking**: Each `PlannedTask` records its direct Bottom-Up prerequisites in `depends_on_task_ids` (sorted ascending by task ID; empty for leaf tasks). At runtime, independent branches unlock their parent immediately when all tasks in `depends_on_task_ids` finish—without waiting for unrelated tasks.
3. **Worktree Preview Branch**: For tasks with `IsolationMode::GitWorktree`, `worktree_branch` is populated with the deterministic preview format `lokiro/task/{short_id}`.

```
Bottom-Up DAG Schedule (ordered by topo_depth ASC, priority DESC, created_at ASC, id ASC):
  Depth 0 (leaves, Ready immediately):
    - T2 (SharedLock: crates/core/**, depends_on: [])
    - T3 (SharedLock: crates/core/model.rs, depends_on: [])  <-- guarded dynamically by file_leases
    - T4 (GitWorktree: web/**, branch: lokiro/task/<short_id>, depends_on: [])
  Depth 1 (unlocks per-branch as direct prerequisites complete):
    - T1 (SharedLock: crates/**, depends_on: [T2, T3])       <-- unlocks once T2 & T3 are Done (does not wait on T4)
```

### 2.7 Step 6: Compiled Bounded Discovery Matrix & Message Budgets

To prevent $O(N^2)$ agent chatter, the compiler materializes explicit `VisibilityEntry` and `CompiledChannelSpec` records using each task's `DiscoveryPolicy`:

| `DiscoveryMode` | Visible Peers (`visible_peer_task_ids`) | Auto-Provisioned Channels (`CompiledChannelSpec`) |
| :--- | :--- | :--- |
| **`Isolated`** | None (`[]`) | Task-local channel only (`task:<id>`) |
| **`UpDownOnly`** | Immediate upstream (`u -> t`) and downstream (`t -> v`) tasks in `S` | `task:<id>` + adjacent handoff channels (`handoff:<u>-><t>`) |
| **`ChannelScoped`** | Tasks sharing any `allowed_channels` or `allowed_peer_ids` | Named channels from `allowed_channels` intersected with `S` |
| **`WorkspaceWide`** | All tasks in `S` | `workspace:run` + `task:<id>` |

- `UpDownOnly` retains a backward-compatible serde deserialization alias so legacy SQLite `discovery_policy_json` records continue to deserialize cleanly.
- Every `CompiledChannelSpec` sets `message_budget` (derived from `DiscoveryPolicy.max_messages_per_run`, default `20`) and `participant_task_ids`.
- `SenderType::HumanDirector` messages bypass message budgets and are always visible in every channel.

### 2.8 Step 7: Deterministic `plan_hash`

`CompiledPlan` (excluding volatile `compiled_at`) is serialized using deterministic canonical ordering (`tasks` sorted by `(topo_depth ASC, priority DESC, created_at ASC, id ASC)` and all remaining lists sorted by `id`/`slug`/`name`) and hashed with `sha2::Sha256`:
`plan_hash = "sha256:" + hex(sha256(canonical_plan_bytes))`.
Identical task graph + context state + compile options **always** yield the exact same `plan_hash`.
