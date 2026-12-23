-- 0013_todo_items_workspace.sql: Persistent To-Do List items with optional Workspace, Task, and Workflow Run links.

CREATE TABLE todo_items (
    id                  TEXT PRIMARY KEY,
    workspace_id        TEXT REFERENCES workspaces(id) ON DELETE SET NULL,
    title               TEXT NOT NULL,
    description         TEXT NOT NULL DEFAULT '',
    source              TEXT NOT NULL DEFAULT 'manual',
    status              TEXT NOT NULL DEFAULT 'pending'
                        CHECK (status IN ('pending', 'queued', 'running', 'completed', 'failed', 'cancelled')),
    priority            TEXT NOT NULL DEFAULT 'p2'
                        CHECK (priority IN ('p0', 'p1', 'p2', 'p3')),
    scheduled_at        TEXT,
    cron_expr           TEXT,
    preferred_provider  TEXT CHECK (preferred_provider IS NULL OR preferred_provider IN ('antigravity', 'codex', 'gemini', 'claude', 'custom', 'mock')),
    result_summary      TEXT,
    result_payload_json TEXT NOT NULL DEFAULT '{}',
    last_error          TEXT,
    linked_task_id      TEXT REFERENCES tasks(id) ON DELETE SET NULL,
    linked_run_id       TEXT REFERENCES workflow_runs(id) ON DELETE SET NULL,
    metadata_json       TEXT NOT NULL DEFAULT '{}',
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL,
    executed_at         TEXT,
    completed_at        TEXT
);

CREATE INDEX idx_todo_items_workspace_status ON todo_items(workspace_id, status);
CREATE INDEX idx_todo_items_status_priority ON todo_items(status, priority, scheduled_at, created_at);
