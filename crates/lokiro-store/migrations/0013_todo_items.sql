-- 0013_todo_items.sql: Persistent To-Do items for automated event intake, execution, and result return.

CREATE TABLE todo_items (
    id                   TEXT PRIMARY KEY,
    workspace_id         TEXT REFERENCES workspaces(id) ON DELETE SET NULL,
    title                TEXT NOT NULL,
    description          TEXT NOT NULL DEFAULT '',
    source               TEXT NOT NULL DEFAULT 'manual',
    event_payload_json   TEXT NOT NULL DEFAULT '{}',
    status               TEXT NOT NULL DEFAULT 'pending'
                         CHECK (status IN ('pending', 'queued', 'running', 'succeeded', 'failed', 'cancelled')),
    priority             TEXT NOT NULL DEFAULT 'p2'
                         CHECK (priority IN ('p0', 'p1', 'p2', 'p3')),
    auto_run             INTEGER NOT NULL DEFAULT 1 CHECK (auto_run IN (0, 1)),
    preferred_provider   TEXT CHECK (preferred_provider IN ('antigravity', 'codex', 'gemini', 'claude', 'custom', 'mock')),
    model                TEXT,
    effort               TEXT CHECK (effort IN ('minimal', 'low', 'medium', 'high', 'xhigh', 'max')),
    schedule_kind        TEXT CHECK (schedule_kind IN ('once', 'interval', 'cron')),
    cron_expr            TEXT,
    next_run_at          TEXT,
    last_scheduled_at    TEXT,
    result_summary       TEXT,
    result_payload_json  TEXT NOT NULL DEFAULT '{}',
    error_message        TEXT,
    conversation_id      TEXT,
    started_at           TEXT,
    finished_at          TEXT,
    created_at           TEXT NOT NULL,
    updated_at           TEXT NOT NULL
);

CREATE INDEX idx_todo_items_status_priority_created
    ON todo_items(status, priority, created_at);
CREATE INDEX idx_todo_items_ws_status
    ON todo_items(workspace_id, status);
CREATE INDEX idx_todo_items_next_run_at
    ON todo_items(next_run_at)
    WHERE next_run_at IS NOT NULL;
