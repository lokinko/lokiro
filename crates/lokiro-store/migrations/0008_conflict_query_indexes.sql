-- 0008_conflict_query_indexes.sql: Composite indexes accelerating merge conflict lookup,
-- reverse timeline attribution, task agent lookup, and recent conflict channel messages.

CREATE INDEX IF NOT EXISTS idx_audit_ws_event_seq
    ON audit_events(workspace_id, event_type, seq DESC);

CREATE INDEX IF NOT EXISTS idx_audit_run_task_seq
    ON audit_events(run_id, task_id, seq DESC);

CREATE INDEX IF NOT EXISTS idx_worktree_conflicts_run_task_status
    ON worktree_merge_conflicts(run_id, incoming_task_id, status);

CREATE INDEX IF NOT EXISTS idx_messages_channel_created_desc
    ON discussion_messages(channel_id, created_at DESC);
