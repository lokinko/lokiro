//! SQLite WAL connection pool, pragma setup, and migration runner for Lokiro.

use std::borrow::Cow;
use std::path::Path;
use std::str::FromStr;
use std::sync::OnceLock;
use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::migrate::{Migration, MigrationType, Migrator};
use sqlx::pool::PoolConnection;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Sqlite, SqlitePool};

use lokiro_core::{LokiroError, LokiroResult};

/// Maps a [`sqlx::Error`] into [`LokiroError`].
pub fn map_sqlx_err(err: sqlx::Error) -> LokiroError {
    match &err {
        sqlx::Error::RowNotFound => LokiroError::NotFound("database record not found".to_string()),
        sqlx::Error::Database(db_err) => match db_err.message() {
            m if m.contains("UNIQUE constraint failed") || m.contains("PRIMARY KEY constraint failed") => LokiroError::Conflict(m.to_string()),
            m if m.contains("FOREIGN KEY constraint failed") || m.contains("CHECK constraint failed") => LokiroError::Validation(m.to_string()),
            m => LokiroError::Storage(m.to_string()),
        },
        _ => LokiroError::Storage(err.to_string()),
    }
}

/// Parses an RFC3339 timestamp string stored in SQLite into [`DateTime<Utc>`].
pub fn parse_dt(raw: &str) -> LokiroResult<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw).map(|dt| dt.with_timezone(&Utc)).map_err(|e| LokiroError::Storage(format!("invalid timestamp '{raw}': {e}")))
}

/// Formats a [`DateTime<Utc>`] into canonical RFC3339 UTC string for SQLite storage.
pub fn fmt_dt(dt: DateTime<Utc>) -> String { dt.to_rfc3339() }

fn embedded_migrator() -> Migrator {
    static MIGRATIONS: OnceLock<Vec<Migration>> = OnceLock::new();
    let list = MIGRATIONS.get_or_init(|| {
        const RAW: &[(i64, &str, &str)] = &[
            (1, "init", include_str!("../migrations/0001_init.sql")),
            (2, "connector profiles", include_str!("../migrations/0002_connector_profiles.sql")),
            (3, "agent transport check", include_str!("../migrations/0003_agent_transport_check.sql")),
            (4, "task authorship and hierarchy", include_str!("../migrations/0004_task_authorship_and_hierarchy.sql")),
            (5, "telemetry records", include_str!("../migrations/0005_telemetry_records.sql")),
            (6, "orchestrator durability", include_str!("../migrations/0006_orchestrator_durability.sql")),
            (7, "worktree merge conflicts", include_str!("../migrations/0007_worktree_merge_conflicts.sql")),
            (8, "conflict query indexes", include_str!("../migrations/0008_conflict_query_indexes.sql")),
            (9, "workspace antigravity project", include_str!("../migrations/0009_workspace_antigravity_project.sql")),
            (10, "remove waves", include_str!("../migrations/0010_remove_waves.sql")),
            (11, "exec efficiency indexes", include_str!("../migrations/0011_exec_efficiency_indexes.sql")),
            (12, "run modes", include_str!("../migrations/0012_run_modes.sql")),
            (13, "todo items workspace", include_str!("../migrations/0013_todo_items_workspace.sql")),
            (14, "task priority and schedules", include_str!("../migrations/0013_task_priority_and_schedules.sql")),
            (15, "sequential single window", include_str!("../migrations/0015_sequential_single_window.sql")),
        ];
        RAW.iter().map(|&(v, desc, sql)| Migration::new(v, Cow::Borrowed(desc), MigrationType::Simple, Cow::Borrowed(sql), false)).collect()
    });
    Migrator { migrations: Cow::Borrowed(list.as_slice()), ..Migrator::DEFAULT }
}

pub(crate) async fn passive_checkpoint_and_shrink(pool: &SqlitePool, checkpoint: bool) {
    if checkpoint { let _ = sqlx::query("PRAGMA wal_checkpoint(PASSIVE)").execute(pool).await; }
    let _ = sqlx::query("PRAGMA shrink_memory").execute(pool).await;
}

/// Opens a SQLite WAL connection pool and executes embedded migrations.
pub async fn init_sqlite_pool(database_url: &str) -> LokiroResult<SqlitePool> {
    let is_memory = database_url == ":memory:" || database_url.starts_with("sqlite::memory:") || database_url.contains("mode=memory");

    let mut opts = SqliteConnectOptions::from_str(database_url)
        .map_err(|e| LokiroError::Storage(format!("invalid sqlite url '{database_url}': {e}")))?
        .create_if_missing(true).synchronous(SqliteSynchronous::Normal).foreign_keys(true)
        .busy_timeout(Duration::from_millis(5000)).statement_cache_capacity(128);
    for (k, v) in [("cache_size", "-2048"), ("mmap_size", "0"), ("temp_store", "MEMORY"), ("journal_size_limit", "2097152"), ("wal_autocheckpoint", "500")] {
        opts = opts.pragma(k, v);
    }
    if !is_memory { opts = opts.journal_mode(SqliteJournalMode::Wal); }

    let pool = SqlitePoolOptions::new()
        .max_connections(if is_memory { 1 } else { 8 }).min_connections(1).idle_timeout(Duration::from_secs(60))
        .connect_with(opts).await.map_err(map_sqlx_err)?;

    embedded_migrator().run(&pool).await.map_err(|e| LokiroError::Storage(format!("migration failed: {e}")))?;
    passive_checkpoint_and_shrink(&pool, !is_memory).await;
    Ok(pool)
}

/// Opens a file-backed SQLite WAL database at `path` (creating parent directories if needed).
pub async fn init_sqlite_path(path: &Path) -> LokiroResult<SqlitePool> {
    if let Some(parent) = path.parent() && !parent.as_os_str().is_empty() {
        std::fs::create_dir_all(parent).map_err(|e| LokiroError::Storage(format!("failed to create sqlite directory '{}': {e}", parent.display())))?;
    }
    init_sqlite_pool(&format!("sqlite://{}", path.to_string_lossy().replace('\\', "/"))).await
}

/// Begins a `BEGIN IMMEDIATE` transaction on a dedicated connection from `pool`.
pub async fn begin_immediate(pool: &SqlitePool) -> LokiroResult<PoolConnection<Sqlite>> {
    let mut conn = pool.acquire().await.map_err(map_sqlx_err)?;
    sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await.map_err(map_sqlx_err)?;
    Ok(conn)
}

/// Commits an active transaction started with [`begin_immediate`] and releases the connection.
pub async fn commit_tx(mut conn: PoolConnection<Sqlite>) -> LokiroResult<()> {
    sqlx::query("COMMIT").execute(&mut *conn).await.map_err(map_sqlx_err)?;
    Ok(())
}

/// Rolls back an active transaction started with [`begin_immediate`] and releases the connection.
pub async fn rollback_tx(mut conn: PoolConnection<Sqlite>) { let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await; }
