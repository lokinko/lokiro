-- Remove legacy Wave scheduling columns/index and migrate legacy same_wave discovery policy.

DROP INDEX IF EXISTS idx_steps_run_wave;
CREATE INDEX IF NOT EXISTS idx_steps_run_status ON run_steps(run_id, status);

ALTER TABLE workflow_runs DROP COLUMN current_wave;
ALTER TABLE run_steps DROP COLUMN wave_index;
ALTER TABLE run_steps DROP COLUMN lane_index;

UPDATE tasks
SET discovery_policy_json = replace(discovery_policy_json, '"same_wave"', '"up_down_only"')
WHERE discovery_policy_json LIKE '%"same_wave"%';
