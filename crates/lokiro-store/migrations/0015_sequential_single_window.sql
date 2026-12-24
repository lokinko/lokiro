-- Add persistent sequential_single_window / parallel execution mode configuration on workspaces and workflow_runs.
ALTER TABLE workspaces
    ADD COLUMN default_execution_mode TEXT NOT NULL DEFAULT 'sequential_single_window'
    CHECK (default_execution_mode IN ('sequential_single_window', 'parallel'));

ALTER TABLE workflow_runs
    ADD COLUMN execution_mode TEXT NOT NULL DEFAULT 'sequential_single_window'
    CHECK (execution_mode IN ('sequential_single_window', 'parallel'));
