-- no-transaction
PRAGMA foreign_keys = OFF;

CREATE TABLE agents_new (
    id                TEXT PRIMARY KEY,
    workspace_id      TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    name              TEXT NOT NULL,
    provider          TEXT NOT NULL CHECK (provider IN ('antigravity', 'codex', 'gemini', 'claude', 'custom', 'mock')),
    transport         TEXT NOT NULL CHECK (transport IN (
                          'mcp_streamable_http', 'mcp_stdio', 'codex_app_server',
                          'codex_exec', 'codex_api', 'gemini_api', 'antigravity_cli',
                          'antigravity_conversation', 'in_process'
                      )),
    status            TEXT NOT NULL CHECK (status IN ('idle', 'busy', 'offline', 'error')),
    capabilities_json TEXT NOT NULL DEFAULT '[]',
    current_task_id   TEXT REFERENCES tasks(id) ON DELETE SET NULL,
    last_heartbeat_at TEXT NOT NULL,
    metadata_json     TEXT NOT NULL DEFAULT '{}',
    registered_at     TEXT NOT NULL
);

INSERT INTO agents_new (
    id, workspace_id, name, provider, transport, status,
    capabilities_json, current_task_id, last_heartbeat_at, metadata_json, registered_at
)
SELECT
    id, workspace_id, name, provider, transport, status,
    capabilities_json, current_task_id, last_heartbeat_at, metadata_json, registered_at
FROM agents;

DROP TABLE agents;
ALTER TABLE agents_new RENAME TO agents;

PRAGMA foreign_keys = ON;
