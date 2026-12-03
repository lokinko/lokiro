-- 0011_exec_efficiency_indexes.sql: Composite indexes accelerating workflow advancement,
-- handoff/lease cleanup, approval lookups, watchdog scans, and runtime job resolution.

-- Replace legacy alias idx_tasks_parent with canonical idx_tasks_ws_parent (identical key order)
-- so SQLite maintains a single B-tree and deterministically selects idx_tasks_ws_parent.
DROP INDEX IF EXISTS idx_tasks_parent;
CREATE INDEX IF NOT EXISTS idx_tasks_ws_parent
    ON tasks(workspace_id, parent_task_id);

CREATE INDEX IF NOT EXISTS idx_run_steps_task
    ON run_steps(task_id);

CREATE INDEX IF NOT EXISTS idx_file_leases_task_released
    ON file_leases(task_id, released_at);

CREATE INDEX IF NOT EXISTS idx_file_leases_run_released
    ON file_leases(run_id, released_at);

CREATE INDEX IF NOT EXISTS idx_agents_current_task
    ON agents(current_task_id);

CREATE INDEX IF NOT EXISTS idx_approvals_task_kind_status
    ON approvals(task_id, kind, status);

CREATE INDEX IF NOT EXISTS idx_approvals_run_kind_status
    ON approvals(run_id, kind, status);

CREATE INDEX IF NOT EXISTS idx_pending_worktree_merges_task_created
    ON pending_worktree_merges(task_id, created_at DESC);

CREATE INDEX IF NOT EXISTS idx_workflow_runs_status
    ON workflow_runs(status, created_at ASC);

CREATE INDEX IF NOT EXISTS idx_workflow_runs_ws_status
    ON workflow_runs(workspace_id, status, created_at DESC);

CREATE INDEX IF NOT EXISTS idx_runtime_jobs_ws_task_kind_updated
    ON runtime_jobs(workspace_id, task_id, job_kind, updated_at DESC, started_at DESC);
