-- Add task authorship distinction (human vs agent) and parent linkage for controlled decomposition.
ALTER TABLE tasks ADD COLUMN created_by_type TEXT NOT NULL DEFAULT 'human' CHECK (created_by_type IN ('human', 'agent'));
ALTER TABLE tasks ADD COLUMN created_by_id TEXT NOT NULL DEFAULT 'human_director';
ALTER TABLE tasks ADD COLUMN parent_task_id TEXT REFERENCES tasks(id) ON DELETE SET NULL;

CREATE INDEX IF NOT EXISTS idx_tasks_parent ON tasks (workspace_id, parent_task_id);
