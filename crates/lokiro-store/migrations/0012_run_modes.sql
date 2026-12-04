-- Add persistent default/turbo run mode configuration on workspaces and workflow_runs.
ALTER TABLE workspaces
    ADD COLUMN default_run_mode TEXT NOT NULL DEFAULT 'default'
    CHECK (default_run_mode IN ('default', 'turbo'));

ALTER TABLE workflow_runs
    ADD COLUMN run_mode TEXT NOT NULL DEFAULT 'default'
    CHECK (run_mode IN ('default', 'turbo'));
