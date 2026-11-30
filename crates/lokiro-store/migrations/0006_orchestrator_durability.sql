-- 0006_orchestrator_durability.sql: Durable SQLite persistence for orchestrator state,
-- in-flight runtime jobs, deferred worktree merges, and shared conversation sessions.

CREATE TABLE run_runtime_state (
    run_id            TEXT PRIMARY KEY REFERENCES workflow_runs(id) ON DELETE CASCADE,
    workspace_id      TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    dispatch_mode     TEXT NOT NULL DEFAULT 'none' CHECK (dispatch_mode IN ('none', 'mock', 'live')),
    decomposing       INTEGER NOT NULL DEFAULT 0 CHECK (decomposing IN (0, 1)),
    override_provider TEXT,
    override_model    TEXT,
    override_effort   TEXT,
    recovery_attempts INTEGER NOT NULL DEFAULT 0,
    last_error        TEXT,
    updated_at        TEXT NOT NULL
);

CREATE INDEX idx_run_runtime_state_ws ON run_runtime_state(workspace_id, dispatch_mode);

CREATE TABLE runtime_jobs (
    id              TEXT PRIMARY KEY,
    workspace_id    TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    run_id          TEXT REFERENCES workflow_runs(id) ON DELETE CASCADE,
    task_id         TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    job_kind        TEXT NOT NULL CHECK (job_kind IN ('decompose', 'step', 'shared_group')),
    status          TEXT NOT NULL CHECK (status IN ('pending', 'running', 'completed', 'failed', 'cancelled')),
    provider        TEXT,
    transport       TEXT,
    agent_id        TEXT,
    conversation_id TEXT,
    model           TEXT,
    effort          TEXT,
    attempt_count   INTEGER NOT NULL DEFAULT 1,
    last_error      TEXT,
    payload_json    TEXT NOT NULL DEFAULT '{}',
    started_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL,
    finished_at     TEXT
);

CREATE INDEX idx_runtime_jobs_run_status ON runtime_jobs(run_id, status);
CREATE INDEX idx_runtime_jobs_task_status ON runtime_jobs(task_id, job_kind, status);
CREATE INDEX idx_runtime_jobs_ws_status ON runtime_jobs(workspace_id, status);

CREATE TABLE pending_worktree_merges (
    run_id        TEXT NOT NULL REFERENCES workflow_runs(id) ON DELETE CASCADE,
    task_id       TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    repo_root     TEXT NOT NULL,
    worktree_path TEXT NOT NULL,
    branch        TEXT NOT NULL,
    target_branch TEXT NOT NULL,
    created_at    TEXT NOT NULL,
    PRIMARY KEY (run_id, task_id)
);

CREATE TABLE shared_sessions (
    scope_key       TEXT NOT NULL,
    parent_task_id  TEXT NOT NULL,
    conversation_id TEXT NOT NULL,
    provider        TEXT NOT NULL,
    transport       TEXT NOT NULL,
    model           TEXT,
    turns_json      TEXT NOT NULL DEFAULT '[]',
    updated_at      TEXT NOT NULL,
    PRIMARY KEY (scope_key, parent_task_id)
);
