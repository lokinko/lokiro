-- 0005_telemetry_records.sql: Persisted LLM token consumption, KV-cache & timing telemetry records.

CREATE TABLE llm_usage_records (
    id                  TEXT PRIMARY KEY,
    workspace_id        TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    run_id              TEXT REFERENCES workflow_runs(id) ON DELETE SET NULL,
    task_id             TEXT REFERENCES tasks(id) ON DELETE SET NULL,
    step_id             TEXT,
    agent_id            TEXT,
    provider            TEXT NOT NULL CHECK (provider IN ('antigravity', 'codex', 'gemini', 'claude', 'custom', 'mock')),
    transport           TEXT NOT NULL CHECK (transport IN (
                            'mcp_streamable_http', 'mcp_stdio', 'codex_app_server',
                            'codex_exec', 'codex_api', 'gemini_api', 'antigravity_cli',
                            'antigravity_conversation', 'in_process'
                        )),
    model               TEXT NOT NULL,
    phase               TEXT NOT NULL DEFAULT 'executing',
    input_tokens        INTEGER NOT NULL DEFAULT 0,
    cache_read_tokens   INTEGER NOT NULL DEFAULT 0,
    cache_write_tokens  INTEGER NOT NULL DEFAULT 0,
    output_tokens       INTEGER NOT NULL DEFAULT 0,
    thinking_tokens     INTEGER NOT NULL DEFAULT 0,
    context_window      INTEGER,
    context_used_tokens INTEGER,
    ttft_ms             INTEGER,
    streaming_ms        INTEGER,
    duration_ms         INTEGER NOT NULL DEFAULT 0,
    tool_calls_count    INTEGER NOT NULL DEFAULT 0,
    tool_exec_ms        INTEGER NOT NULL DEFAULT 0,
    cost_usd            REAL,
    cache_savings_usd   REAL,
    estimated           INTEGER NOT NULL DEFAULT 0 CHECK (estimated IN (0, 1)),
    metadata_json       TEXT NOT NULL DEFAULT '{}',
    created_at          TEXT NOT NULL
);

CREATE INDEX idx_llm_usage_ws_created ON llm_usage_records(workspace_id, created_at DESC);
CREATE INDEX idx_llm_usage_run_created ON llm_usage_records(run_id, created_at DESC);
CREATE INDEX idx_llm_usage_task_created ON llm_usage_records(task_id, created_at DESC);
