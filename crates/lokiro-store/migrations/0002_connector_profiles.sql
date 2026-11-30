CREATE TABLE IF NOT EXISTS connector_profiles (
    id              TEXT PRIMARY KEY,
    workspace_id    TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    name            TEXT NOT NULL,
    provider        TEXT NOT NULL,
    transport       TEXT NOT NULL,
    model           TEXT,
    effort          TEXT,
    roles_json      TEXT NOT NULL DEFAULT '[]',
    mcp_server_name TEXT NOT NULL DEFAULT 'lokiro',
    custom_mcp_url  TEXT,
    extra_config_json TEXT NOT NULL DEFAULT '{}',
    enabled         INTEGER NOT NULL DEFAULT 1,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_connector_profiles_ws ON connector_profiles(workspace_id, name);
