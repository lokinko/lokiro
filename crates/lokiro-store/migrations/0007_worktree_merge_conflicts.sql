-- 0007_worktree_merge_conflicts.sql: Durable tracking of Git worktree merge conflicts and
-- two-party conflict resolution state across conflicting tasks and agents.

CREATE TABLE worktree_merge_conflicts (
    id                    TEXT PRIMARY KEY,
    workspace_id          TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    run_id                TEXT NOT NULL REFERENCES workflow_runs(id) ON DELETE CASCADE,
    incoming_task_id      TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    incoming_agent_id     TEXT,
    counterparty_task_id  TEXT REFERENCES tasks(id) ON DELETE SET NULL,
    counterparty_agent_id TEXT,
    branch                TEXT NOT NULL,
    target_branch         TEXT NOT NULL,
    worktree_path         TEXT NOT NULL,
    conflicted_files_json TEXT NOT NULL DEFAULT '[]',
    conflict_channel_id   TEXT REFERENCES discussion_channels(id) ON DELETE SET NULL,
    status                TEXT NOT NULL CHECK (status IN ('resolving', 'resolved', 'escalated', 'failed')),
    rounds_attempted      INTEGER NOT NULL DEFAULT 0,
    resolved_merge_sha    TEXT,
    resolution_summary    TEXT,
    last_error            TEXT,
    created_at            TEXT NOT NULL,
    updated_at            TEXT NOT NULL,
    resolved_at           TEXT
);

CREATE INDEX idx_worktree_conflicts_ws_status ON worktree_merge_conflicts(workspace_id, status);
CREATE INDEX idx_worktree_conflicts_run ON worktree_merge_conflicts(run_id, created_at);
