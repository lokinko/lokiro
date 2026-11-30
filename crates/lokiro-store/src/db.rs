//! SQLite WAL connection pool, pragma setup, and migration runner for Lokiro.

use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::pool::PoolConnection;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Sqlite, SqlitePool};

use lokiro_core::{LokiroError, LokiroResult};

/// Maps a [`sqlx::Error`] into [`LokiroError`].
pub fn map_sqlx_err(err: sqlx::Error) -> LokiroError {
    match &err {
        sqlx::Error::RowNotFound => LokiroError::NotFound("database record not found".to_string()),
        sqlx::Error::Database(db_err) => {
            let msg = db_err.message();
            if msg.contains("UNIQUE constraint failed")
                || msg.contains("PRIMARY KEY constraint failed")
            {
                LokiroError::Conflict(msg.to_string())
            } else if msg.contains("FOREIGN KEY constraint failed")
                || msg.contains("CHECK constraint failed")
            {
                LokiroError::Validation(msg.to_string())
            } else {
                LokiroError::Storage(msg.to_string())
            }
        }
        _ => LokiroError::Storage(err.to_string()),
    }
}

/// Parses an RFC3339 timestamp string stored in SQLite into [`DateTime<Utc>`].
pub fn parse_dt(raw: &str) -> LokiroResult<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| LokiroError::Storage(format!("invalid timestamp '{raw}': {e}")))
}

/// Formats a [`DateTime<Utc>`] into canonical RFC3339 UTC string for SQLite storage.
pub fn fmt_dt(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339()
}

/// Opens a SQLite WAL connection pool and executes embedded migrations.
pub async fn init_sqlite_pool(database_url: &str) -> LokiroResult<SqlitePool> {
    let is_memory = database_url == ":memory:"
        || database_url.starts_with("sqlite::memory:")
        || database_url.contains("mode=memory");

    let mut opts = SqliteConnectOptions::from_str(database_url)
        .map_err(|e| LokiroError::Storage(format!("invalid sqlite url '{database_url}': {e}")))?
        .create_if_missing(true)
        .synchronous(SqliteSynchronous::Normal)
        .foreign_keys(true)
        .busy_timeout(Duration::from_millis(5000))
        .statement_cache_capacity(16)
        .pragma("cache_size", "-256")
        .pragma("mmap_size", "0")
        .pragma("temp_store", "FILE")
        .pragma("journal_size_limit", "2097152")
        .pragma("wal_autocheckpoint", "500");

    if !is_memory {
        opts = opts.journal_mode(SqliteJournalMode::Wal);
    }

    let max_conns = if is_memory { 1 } else { 4 };

    let pool = SqlitePoolOptions::new()
        .max_connections(max_conns)
        .min_connections(1)
        .idle_timeout(Duration::from_secs(60))
        .connect_with(opts)
        .await
        .map_err(map_sqlx_err)?;

    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .map_err(|e| LokiroError::Storage(format!("migration failed: {e}")))?;

    if !is_memory {
        let _ = sqlx::query("PRAGMA wal_checkpoint(PASSIVE)")
            .execute(&pool)
            .await;
    }
    let _ = sqlx::query("PRAGMA shrink_memory").execute(&pool).await;

    Ok(pool)
}

/// Opens a file-backed SQLite WAL database at `path` (creating parent directories if needed).
pub async fn init_sqlite_path(path: &Path) -> LokiroResult<SqlitePool> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| {
            LokiroError::Storage(format!(
                "failed to create sqlite directory '{}': {e}",
                parent.display()
            ))
        })?;
    }
    let url = format!("sqlite://{}", path.to_string_lossy().replace('\\', "/"));
    init_sqlite_pool(&url).await
}

/// Begins a `BEGIN IMMEDIATE` transaction on a dedicated connection from `pool`.
pub async fn begin_immediate(pool: &SqlitePool) -> LokiroResult<PoolConnection<Sqlite>> {
    let mut conn = pool.acquire().await.map_err(map_sqlx_err)?;
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *conn)
        .await
        .map_err(map_sqlx_err)?;
    Ok(conn)
}

/// Commits an active transaction started with [`begin_immediate`] and releases the connection.
pub async fn commit_tx(mut conn: PoolConnection<Sqlite>) -> LokiroResult<()> {
    sqlx::query("COMMIT")
        .execute(&mut *conn)
        .await
        .map_err(map_sqlx_err)?;
    Ok(())
}

/// Rolls back an active transaction started with [`begin_immediate`] and releases the connection.
pub async fn rollback_tx(mut conn: PoolConnection<Sqlite>) {
    let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
}
