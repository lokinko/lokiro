# Spec 02: Storage, Transactional Invariants & Audit Replay

**Crate Owner**: `crates/lokiro-store` (`db.rs`, `migrations/`, `repo.rs`)

---

## 1. Persistence Selection & Rationale

Lokiro uses **SQLite** accessed through **`sqlx 0.8`** (`sqlite`, `runtime-tokio`, `migrate`, `chrono`, `uuid`) with **bundled SQLite**:

| Criterion | `sqlx 0.8` + SQLite WAL (Chosen) | PostgreSQL | Embedded KV (`sled` / `redb`) |
| :--- | :--- | :--- | :--- |
| **Deployment** | Zero-config single file (`.lokiro/lokiro.db`) | Requires external daemon & connection setup | Single file, no external daemon |
| **Concurrency** | WAL mode allows concurrent readers alongside serialized `BEGIN IMMEDIATE` writers | Full MVCC | Single-writer, no relational joins or FK constraints |
| **Transactional Invariants** | Native ACID transactions, foreign keys, `CHECK` constraints, unique partial indexes | Native ACID | Manual secondary indexes & invariant checks |
| **Audit Replay Queries** | Indexed range queries (`WHERE workspace_id = ? AND seq > ? ORDER BY seq ASC`) | Indexed range queries | Requires custom scan/index layer |

### Connection Pragmas (Applied on Pool Initialization)

```sql
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;
PRAGMA temp_store = MEMORY;
```

---

## 2. Complete SQLite DDL Schema (`14 Tables`)

```sql
-- 1. workspaces
CREATE TABLE workspaces (
    id                TEXT PRIMARY KEY,
    name              TEXT NOT NULL,
    root_path         TEXT NOT NULL UNIQUE,
    description       TEXT,
    default_isolation TEXT NOT NULL DEFAULT 'shared_lock'
                      CHECK (default_isolation IN ('shared_lock', 'git_worktree', 'read_only')),
    created_at        TEXT NOT NULL,
    updated_at        TEXT NOT NULL
);

-- 2. master_context_docs
CREATE TABLE master_context_docs (
    id              TEXT PRIMARY KEY,
    workspace_id    TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    slug            TEXT NOT NULL,
    title           TEXT NOT NULL,
    content         TEXT NOT NULL,
    version         INTEGER NOT NULL DEFAULT 1,
    pinned          INTEGER NOT NULL DEFAULT 0 CHECK (pinned IN (0, 1)),
    tags_json       TEXT NOT NULL DEFAULT '[]',
    updated_by      TEXT NOT NULL,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL,
    UNIQUE (workspace_id, slug)
);

-- 3. master_context_revisions
CREATE TABLE master_context_revisions (
    id              TEXT PRIMARY KEY,
    doc_id          TEXT NOT NULL REFERENCES master_context_docs(id) ON DELETE CASCADE,
    workspace_id    TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    version         INTEGER NOT NULL,
    content         TEXT NOT NULL,
    summary         TEXT NOT NULL,
    author          TEXT NOT NULL,
    created_at      TEXT NOT NULL,
    UNIQUE (doc_id, version)
);

-- 4. context_patch_proposals
CREATE TABLE context_patch_proposals (
    id                TEXT PRIMARY KEY,
    workspace_id      TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    doc_id            TEXT NOT NULL REFERENCES master_context_docs(id) ON DELETE CASCADE,
    base_version      INTEGER NOT NULL,
    proposed_content  TEXT NOT NULL,
    diff_summary      TEXT NOT NULL,
    rationale         TEXT NOT NULL,
    proposer_agent_id TEXT REFERENCES agents(id) ON DELETE SET NULL,
    task_id           TEXT REFERENCES tasks(id) ON DELETE SET NULL,
    status            TEXT NOT NULL CHECK (status IN ('pending', 'approved', 'rejected', 'applied', 'superseded')),
    reviewed_by       TEXT,
    review_comment    TEXT,
    created_at        TEXT NOT NULL,
    reviewed_at       TEXT
);

-- 5. tasks
CREATE TABLE tasks (
    id                    TEXT PRIMARY KEY,
    workspace_id          TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    title                 TEXT NOT NULL,
    description           TEXT NOT NULL DEFAULT '',
    status                TEXT NOT NULL CHECK (status IN (
                              'backlog', 'ready', 'claimed', 'running',
                              'blocked', 'in_review', 'done', 'failed', 'cancelled'
                          )),
    priority              INTEGER NOT NULL DEFAULT 0,
    isolation_mode        TEXT NOT NULL DEFAULT 'shared_lock'
                          CHECK (isolation_mode IN ('shared_lock', 'git_worktree', 'read_only')),
    approval_policy       TEXT NOT NULL DEFAULT 'none'
                          CHECK (approval_policy IN ('none', 'before_execute', 'on_context_write', 'on_complete', 'always')),
    discovery_policy_json TEXT NOT NULL DEFAULT '{}',
    write_scope_json      TEXT NOT NULL DEFAULT '[]',
    read_scope_json       TEXT NOT NULL DEFAULT '[]',
    context_doc_ids_json  TEXT NOT NULL DEFAULT '[]',
    assigned_agent_id     TEXT REFERENCES agents(id) ON DELETE SET NULL,
    preferred_provider    TEXT CHECK (preferred_provider IN ('antigravity', 'codex', 'gemini', 'claude', 'custom', 'mock')),
    created_by_type       TEXT NOT NULL DEFAULT 'human' CHECK (created_by_type IN ('human', 'agent')),
    created_by_id         TEXT NOT NULL DEFAULT 'human_director',
    parent_task_id        TEXT REFERENCES tasks(id) ON DELETE SET NULL,
    kanban_column         TEXT NOT NULL DEFAULT 'backlog',
    position_x            REAL NOT NULL DEFAULT 0.0,
    position_y            REAL NOT NULL DEFAULT 0.0,
    version               INTEGER NOT NULL DEFAULT 1,
    metadata_json         TEXT NOT NULL DEFAULT '{}',
    created_at            TEXT NOT NULL,
    updated_at            TEXT NOT NULL
);

-- 6. task_edges
CREATE TABLE task_edges (
    id              TEXT PRIMARY KEY,
    workspace_id    TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    from_task_id    TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    to_task_id      TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    kind            TEXT NOT NULL DEFAULT 'hard_dependency'
                    CHECK (kind IN ('hard_dependency', 'soft_context', 'artifact_handoff')),
    condition       TEXT,
    created_at      TEXT NOT NULL,
    CHECK (from_task_id <> to_task_id),
    UNIQUE (workspace_id, from_task_id, to_task_id, kind)
);

-- 7. workflow_runs
CREATE TABLE workflow_runs (
    id                  TEXT PRIMARY KEY,
    workspace_id        TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    plan_hash           TEXT NOT NULL,
    compiled_plan_json  TEXT NOT NULL,
    status              TEXT NOT NULL CHECK (status IN ('pending', 'running', 'paused', 'waiting_approval', 'completed', 'failed', 'cancelled')),
    triggered_by        TEXT NOT NULL,
    started_at          TEXT,
    finished_at         TEXT,
    created_at          TEXT NOT NULL
);

-- 8. run_steps
CREATE TABLE run_steps (
    id              TEXT PRIMARY KEY,
    run_id          TEXT NOT NULL REFERENCES workflow_runs(id) ON DELETE CASCADE,
    task_id         TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    agent_id        TEXT REFERENCES agents(id) ON DELETE SET NULL,
    status          TEXT NOT NULL CHECK (status IN (
                        'backlog', 'ready', 'claimed', 'running',
                        'blocked', 'in_review', 'done', 'failed', 'cancelled'
                    )),
    worktree_path   TEXT,
    diff_summary    TEXT,
    handoff_summary TEXT,
    error_message   TEXT,
    started_at      TEXT,
    finished_at     TEXT,
    UNIQUE (run_id, task_id)
);

-- 9. agents
CREATE TABLE agents (
    id                TEXT PRIMARY KEY,
    workspace_id      TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    name              TEXT NOT NULL,
    provider          TEXT NOT NULL CHECK (provider IN ('antigravity', 'codex', 'gemini', 'claude', 'custom', 'mock')),
    transport         TEXT NOT NULL CHECK (transport IN (
                          'mcp_streamable_http', 'mcp_stdio', 'codex_app_server',
                          'codex_exec', 'codex_api', 'gemini_api', 'antigravity_cli', 'in_process'
                      )),
    status            TEXT NOT NULL CHECK (status IN ('idle', 'busy', 'offline', 'error')),
    capabilities_json TEXT NOT NULL DEFAULT '[]',
    current_task_id   TEXT REFERENCES tasks(id) ON DELETE SET NULL,
    last_heartbeat_at TEXT NOT NULL,
    metadata_json     TEXT NOT NULL DEFAULT '{}',
    registered_at     TEXT NOT NULL
);

-- 10. file_leases
CREATE TABLE file_leases (
    id              TEXT PRIMARY KEY,
    workspace_id    TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    run_id          TEXT REFERENCES workflow_runs(id) ON DELETE CASCADE,
    task_id         TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    agent_id        TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    glob_pattern    TEXT NOT NULL,
    exclusive       INTEGER NOT NULL DEFAULT 1 CHECK (exclusive IN (0, 1)),
    acquired_at     TEXT NOT NULL,
    expires_at      TEXT NOT NULL,
    released_at     TEXT
);

-- 11. discussion_channels
CREATE TABLE discussion_channels (
    id                      TEXT PRIMARY KEY,
    workspace_id            TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    run_id                  TEXT REFERENCES workflow_runs(id) ON DELETE CASCADE,
    name                    TEXT NOT NULL,
    topic                   TEXT NOT NULL,
    participant_task_ids_json TEXT NOT NULL DEFAULT '[]',
    message_budget          INTEGER NOT NULL DEFAULT 20,
    created_at              TEXT NOT NULL,
    UNIQUE (workspace_id, run_id, name)
);

-- 12. discussion_messages
CREATE TABLE discussion_messages (
    id              TEXT PRIMARY KEY,
    channel_id      TEXT NOT NULL REFERENCES discussion_channels(id) ON DELETE CASCADE,
    workspace_id    TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    sender_id       TEXT NOT NULL,
    sender_name     TEXT NOT NULL,
    sender_type     TEXT NOT NULL CHECK (sender_type IN ('agent', 'human_director', 'system')),
    task_id         TEXT REFERENCES tasks(id) ON DELETE SET NULL,
    content         TEXT NOT NULL,
    reply_to_id     TEXT REFERENCES discussion_messages(id) ON DELETE SET NULL,
    created_at      TEXT NOT NULL
);

-- 13. approvals
CREATE TABLE approvals (
    id              TEXT PRIMARY KEY,
    workspace_id    TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    run_id          TEXT REFERENCES workflow_runs(id) ON DELETE SET NULL,
    task_id         TEXT REFERENCES tasks(id) ON DELETE SET NULL,
    agent_id        TEXT REFERENCES agents(id) ON DELETE SET NULL,
    kind            TEXT NOT NULL CHECK (kind IN (
                        'context_patch', 'task_execution', 'task_completion',
                        'command_execution', 'file_conflict_override', 'custom'
                    )),
    title           TEXT NOT NULL,
    description     TEXT NOT NULL DEFAULT '',
    payload_json    TEXT NOT NULL DEFAULT '{}',
    status          TEXT NOT NULL CHECK (status IN ('pending', 'approved', 'rejected', 'expired')),
    decided_by      TEXT,
    decision_note   TEXT,
    created_at      TEXT NOT NULL,
    decided_at      TEXT
);

-- 14. audit_events (Append-Only)
CREATE TABLE audit_events (
    seq             INTEGER PRIMARY KEY AUTOINCREMENT,
    id              TEXT NOT NULL UNIQUE,
    workspace_id    TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    run_id          TEXT,
    task_id         TEXT,
    agent_id        TEXT,
    event_type      TEXT NOT NULL,
    actor           TEXT NOT NULL,
    payload_json    TEXT NOT NULL DEFAULT '{}',
    created_at      TEXT NOT NULL
);

-- 15. connector_profiles (Per-MCP Model & Reasoning Effort Profiles, migration 0002)
CREATE TABLE connector_profiles (
    id                TEXT PRIMARY KEY,
    workspace_id      TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    name              TEXT NOT NULL,
    provider          TEXT NOT NULL,
    transport         TEXT NOT NULL,
    model             TEXT,
    effort            TEXT, -- 'minimal'|'low'|'medium'|'high'|'xhigh'|'max'
    roles_json        TEXT NOT NULL DEFAULT '[]',
    mcp_server_name   TEXT NOT NULL DEFAULT 'lokiro',
    custom_mcp_url    TEXT,
    extra_config_json TEXT NOT NULL DEFAULT '{}',
    enabled           INTEGER NOT NULL DEFAULT 1,
    created_at        TEXT NOT NULL,
    updated_at        TEXT NOT NULL
);

CREATE INDEX idx_tasks_ws_status ON tasks(workspace_id, status);
CREATE INDEX idx_edges_ws_from_to ON task_edges(workspace_id, from_task_id, to_task_id);
CREATE INDEX idx_steps_run_status ON run_steps(run_id, status);
CREATE INDEX idx_leases_active ON file_leases(workspace_id, released_at, expires_at);
CREATE INDEX idx_messages_channel ON discussion_messages(channel_id, created_at);
CREATE INDEX idx_approvals_ws_status ON approvals(workspace_id, status);
CREATE INDEX idx_audit_ws_seq ON audit_events(workspace_id, seq);
CREATE INDEX idx_audit_run_seq ON audit_events(run_id, seq);
CREATE INDEX idx_connector_profiles_ws ON connector_profiles(workspace_id, name);
```

> **Migration History (`0010_remove_waves.sql`)**: Drops legacy `idx_steps_run_wave`, `workflow_runs.current_wave`, `run_steps.wave_index`, and `run_steps.lane_index`; creates `idx_steps_run_status ON run_steps(run_id, status)`; and migrates legacy `"same_wave"` entries in `tasks.discovery_policy_json` to `"up_down_only"`.

---

## 3. Transactional `claim_task_atomic` Invariants

Concurrent agents polling `task_claim` or `task_claim_next` must never double-claim the same task or step.

`Store::claim_task_atomic(workspace_id, run_id, task_id, agent_id)` executes inside a SQLite `BEGIN IMMEDIATE` transaction:

1. **Verify Agent Registration**: Confirm `agents` row exists in `workspace_id` and `status IN ('idle', 'busy')` (not `offline` or `error`).
2. **Verify Task & RunStep Readiness**:
   - If `run_id` is provided: confirm `workflow_runs.status = 'running'` and `run_steps.status = 'ready'` and `run_steps.agent_id IS NULL`.
   - Confirm `tasks.status IN ('ready', 'backlog')` and `tasks.assigned_agent_id IS NULL`.
3. **Verify Bottom-Up Child Dependencies**:
   - Confirm zero unfinished child subtasks (`from_task_id = task_id`, `to_task.status != 'done'`) inside the compiled slice before claiming an upper parent node.
4. **Verify No Active File Lease Conflict (for `shared_lock`)**:
   - If `task.isolation_mode = 'shared_lock'`, check active `file_leases` (`released_at IS NULL AND expires_at > now`) owned by other tasks; if any active `exclusive = 1` lease overlaps `task.write_scope_json`, reject with `LokiroError::LeaseDenied` so the agent waits or claims another ready task.
5. **Atomic Mutation**:
   - `UPDATE tasks SET status = 'claimed', assigned_agent_id = ?, version = version + 1, updated_at = ? WHERE id = ? AND assigned_agent_id IS NULL` (assert `rows_affected() == 1`, else `LokiroError::Conflict`).
   - If `run_id` is present: `UPDATE run_steps SET status = 'running', agent_id = ?, started_at = ? WHERE run_id = ? AND task_id = ? AND status = 'ready'`.
   - `UPDATE agents SET status = 'busy', current_task_id = ?, last_heartbeat_at = ? WHERE id = ?`.
   - Append `audit_events` (`event_type = 'task.claimed'`).
6. **Commit** and push the committed `AuditEvent` onto the in-process `tokio::sync::broadcast::Sender<AuditEvent>`.

**Pure Bottom-Up DAG Dependency Unlocking**: When a step transitions to `done` (after mandatory leaf human confirmation when applicable), the store evaluates waiting parent steps in the compiled plan and immediately transitions any parent whose direct `depends_on_task_ids` are all `done` to `ready`, emitting an unlock audit event (`reason: "prerequisites_unlocked"`) so independent branches advance without waiting for unrelated tasks.

---

## 4. Optimistic Locking via `base_version`

- **`master_context_docs.version` & `context_patch_proposals.base_version`**:
  - Every `context_propose_patch` captures `base_version`.
  - Resolution checks `UPDATE master_context_docs SET content = ?, version = version + 1, updated_by = ?, updated_at = ? WHERE id = ? AND version = ?`.
  - If `rows_affected() == 0`, the transaction aborts the apply, marks the proposal `superseded`, and returns `LokiroError::Conflict`.
- **`tasks.version`**:
  - UI Kanban drags and DAG edits pass `expected_version`. `PATCH /api/v1/tasks/{task_id}` checks `WHERE id = ? AND version = ?`, returning `LokiroError::Conflict` if an agent claimed or completed the task concurrently.

---

## 5. Append-Only Audit Stream & WebSocket Replay

1. **Immutability**: Application code exposes only `INSERT INTO audit_events (...)`; no `UPDATE` or `DELETE` queries exist for `audit_events`.
2. **Real-Time Broadcast**: Every committed store mutation returns its newly assigned `seq` and `AuditEvent` struct, which `lokiro-store` publishes to a `broadcast::Sender<AuditEvent>` (capacity `1024`).
3. **WebSocket Fan-Out (`/ws/events`)**:
   - Clients connect to `/ws/events?workspace_id=<id>&after_seq=<n>`.
   - On connect, the server first queries `SELECT * FROM audit_events WHERE workspace_id = ? AND seq > ? ORDER BY seq ASC` to catch up missed events without gaps, then streams live `broadcast` events with `seq > last_sent_seq`.
4. **Timeline Replay**:
   - `GET /api/v1/workspaces/{id}/audit?run_id=<run_id>&after_seq=<seq>&limit=200` returns ordered events.
   - The frontend Timeline Scrubber steps forward/backward across `seq` indices to reconstruct task statuses, active DAG `run_steps`, file leases, discussion messages, and approvals at any point in a run's history.
