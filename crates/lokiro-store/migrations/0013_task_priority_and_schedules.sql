-- 0013_task_priority_and_schedules.sql: Priority scheduling index and reusable task_schedules persistence.

CREATE TABLE task_schedules (
    id                TEXT PRIMARY KEY,
    workspace_id      TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    task_id           TEXT NOT NULL UNIQUE REFERENCES tasks(id) ON DELETE CASCADE,
    kind              TEXT NOT NULL CHECK (kind IN ('once', 'interval', 'cron')),
    cron_expr         TEXT,
    interval_seconds  INTEGER CHECK (interval_seconds IS NULL OR interval_seconds >= 30),
    run_at            TEXT,
    timezone          TEXT NOT NULL DEFAULT 'UTC',
    enabled           INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    priority_override INTEGER,
    run_mode          TEXT NOT NULL DEFAULT 'default' CHECK (run_mode IN ('default', 'turbo')),
    dispatch_mode     TEXT NOT NULL DEFAULT 'live' CHECK (dispatch_mode IN ('live', 'mock')),
    next_run_at       TEXT,
    last_run_at       TEXT,
    last_run_id       TEXT,
    last_status       TEXT NOT NULL DEFAULT 'idle'
                      CHECK (last_status IN ('idle', 'triggered', 'skipped_busy', 'completed', 'failed')),
    last_error        TEXT,
    run_count         INTEGER NOT NULL DEFAULT 0 CHECK (run_count >= 0),
    max_runs          INTEGER CHECK (max_runs IS NULL OR max_runs >= 1),
    metadata_json     TEXT NOT NULL DEFAULT '{}',
    created_at        TEXT NOT NULL,
    updated_at        TEXT NOT NULL
);

CREATE INDEX idx_task_schedules_due
    ON task_schedules(enabled, next_run_at);

CREATE INDEX idx_task_schedules_ws
    ON task_schedules(workspace_id, enabled, next_run_at);

CREATE INDEX idx_tasks_ws_priority
    ON tasks(workspace_id, status, priority DESC, created_at ASC);
