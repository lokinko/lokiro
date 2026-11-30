-- 0001_init.sql: Complete Lokiro SQLite WAL schema (14 tables + 8 indexes)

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
    current_wave        INTEGER NOT NULL DEFAULT 0,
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
    wave_index      INTEGER NOT NULL,
    lane_index      INTEGER NOT NULL,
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
    id                        TEXT PRIMARY KEY,
    workspace_id              TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    run_id                    TEXT REFERENCES workflow_runs(id) ON DELETE CASCADE,
    name                      TEXT NOT NULL,
    topic                     TEXT NOT NULL,
    participant_task_ids_json TEXT NOT NULL DEFAULT '[]',
    message_budget            INTEGER NOT NULL DEFAULT 20,
    created_at                TEXT NOT NULL,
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

CREATE INDEX idx_tasks_ws_status ON tasks(workspace_id, status);
CREATE INDEX idx_edges_ws_from_to ON task_edges(workspace_id, from_task_id, to_task_id);
CREATE INDEX idx_steps_run_wave ON run_steps(run_id, wave_index, status);
CREATE INDEX idx_leases_active ON file_leases(workspace_id, released_at, expires_at);
CREATE INDEX idx_messages_channel ON discussion_messages(channel_id, created_at);
CREATE INDEX idx_approvals_ws_status ON approvals(workspace_id, status);
CREATE INDEX idx_audit_ws_seq ON audit_events(workspace_id, seq);
CREATE INDEX idx_audit_run_seq ON audit_events(run_id, seq);
