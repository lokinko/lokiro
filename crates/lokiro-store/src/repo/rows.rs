use std::collections::{BTreeSet, HashMap, HashSet};
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use sqlx::sqlite::SqliteRow;
use sqlx::{Row, SqliteConnection, SqliteExecutor};
use uuid::Uuid;

use lokiro_core::{
    AgentInfo, ApprovalRequest, AuditEvent, ConnectorProfile, ContextPatchProposal,
    DiscussionChannel, DiscussionMessage, FileLease, LlmUsageRecord, LokiroError, LokiroResult,
    MAX_CHILDREN_PER_PARENT, MasterContextDoc, MasterContextRevision, RunStatus, RunStep,
    TaskAuthorType, TaskEdge, TaskNode, TaskStatus, WorkflowRun, Workspace,
    compiler::scopes_overlap,
};

use super::{
    PendingWorktreeMergeRecord, RunRuntimeState, RuntimeJob, SharedSessionRecord,
    WorktreeMergeConflictRecord,
};
use crate::db::{fmt_dt, map_sqlx_err, parse_dt};

pub(super) trait RowExt {
    fn s(&self, col: &str) -> String;
    fn os(&self, col: &str) -> Option<String>;
    fn dt(&self, col: &str) -> LokiroResult<DateTime<Utc>>;
    fn odt(&self, col: &str) -> LokiroResult<Option<DateTime<Utc>>>;
    fn json<T: DeserializeOwned>(&self, col: &str) -> LokiroResult<T>;
    fn parsed<T: FromStr<Err = LokiroError>>(&self, col: &str) -> LokiroResult<T>;
    fn oparsed<T: FromStr<Err = LokiroError>>(&self, col: &str) -> LokiroResult<Option<T>>;
    fn parsed_or_default<T: FromStr<Err = LokiroError> + Default>(&self, col: &str) -> LokiroResult<T>;
    fn b(&self, col: &str) -> bool;
    fn u32(&self, col: &str) -> u32;
    fn u64(&self, col: &str) -> u64;
    fn ou64(&self, col: &str) -> Option<u64>;
}

impl RowExt for SqliteRow {
    fn s(&self, col: &str) -> String { self.get(col) }
    fn os(&self, col: &str) -> Option<String> { self.get(col) }
    fn dt(&self, col: &str) -> LokiroResult<DateTime<Utc>> { parse_dt(&self.get::<String, _>(col)) }
    fn odt(&self, col: &str) -> LokiroResult<Option<DateTime<Utc>>> {
        self.get::<Option<String>, _>(col).as_deref().map(parse_dt).transpose()
    }
    fn json<T: DeserializeOwned>(&self, col: &str) -> LokiroResult<T> {
        let raw: String = self.get(col);
        serde_json::from_str(&raw).map_err(|e| LokiroError::Storage(format!("invalid JSON in '{col}': {e}")))
    }
    fn parsed<T: FromStr<Err = LokiroError>>(&self, col: &str) -> LokiroResult<T> {
        T::from_str(self.get::<String, _>(col).as_str())
    }
    fn oparsed<T: FromStr<Err = LokiroError>>(&self, col: &str) -> LokiroResult<Option<T>> {
        self.get::<Option<String>, _>(col).as_deref().map(T::from_str).transpose()
    }
    fn parsed_or_default<T: FromStr<Err = LokiroError> + Default>(&self, col: &str) -> LokiroResult<T> {
        Ok(self.try_get::<Option<String>, _>(col).ok().flatten().as_deref().map(T::from_str).transpose()?.unwrap_or_default())
    }
    fn b(&self, col: &str) -> bool { self.get::<i64, _>(col) != 0 }
    fn u32(&self, col: &str) -> u32 { self.get::<i64, _>(col).max(0) as u32 }
    fn u64(&self, col: &str) -> u64 { self.get::<i64, _>(col).max(0) as u64 }
    fn ou64(&self, col: &str) -> Option<u64> { self.get::<Option<i64>, _>(col).map(|v| v.max(0) as u64) }
}

pub(super) fn to_json_string<T: serde::Serialize + ?Sized>(value: &T) -> LokiroResult<String> {
    serde_json::to_string(value).map_err(|e| LokiroError::Internal(e.to_string()))
}

pub(super) fn clean_opt_str(val: Option<&str>) -> Option<String> {
    val.map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string)
}

pub(super) fn json_object_map(val: Value) -> Map<String, Value> {
    match val { Value::Object(map) => map, _ => Map::new() }
}

pub(super) fn truncate_repo_text(input: &str, max_bytes: usize) -> String {
    lokiro_core::truncate_utf8_bytes(input, max_bytes, "... [truncated]")
}

pub(super) fn dedup_strs(ids: &[String]) -> Vec<&str> {
    let mut seen = HashSet::with_capacity(ids.len());
    ids.iter().map(String::as_str).filter(|id| seen.insert(*id)).collect()
}

pub(super) fn sql_placeholders(n: usize) -> String {
    std::iter::repeat_n("?", n).collect::<Vec<_>>().join(", ")
}

// -------------------------------------------------------------------------
// Reusable SQLite Query Helpers
// -------------------------------------------------------------------------

pub(super) async fn exec_strs<'e, E: SqliteExecutor<'e>>(exec: E, sql: &str, binds: &[&str]) -> LokiroResult<u64> {
    let mut q = sqlx::query(sql);
    for &b in binds { q = q.bind(b); }
    Ok(q.execute(exec).await.map_err(map_sqlx_err)?.rows_affected())
}

pub(super) async fn scalar_i64<'e, E: SqliteExecutor<'e>>(exec: E, sql: &str, binds: &[&str]) -> LokiroResult<i64> {
    let mut q = sqlx::query_scalar::<_, i64>(sql);
    for &b in binds { q = q.bind(b); }
    q.fetch_one(exec).await.map_err(map_sqlx_err)
}

pub(super) async fn scalar_opt_str<'e, E: SqliteExecutor<'e>>(exec: E, sql: &str, binds: &[&str]) -> LokiroResult<Option<String>> {
    let mut q = sqlx::query_scalar::<_, String>(sql);
    for &b in binds { q = q.bind(b); }
    q.fetch_optional(exec).await.map_err(map_sqlx_err)
}

pub(super) async fn scalar_strs<'e, E: SqliteExecutor<'e>>(exec: E, sql: &str, binds: &[&str]) -> LokiroResult<Vec<String>> {
    let mut q = sqlx::query_scalar::<_, String>(sql);
    for &b in binds { q = q.bind(b); }
    q.fetch_all(exec).await.map_err(map_sqlx_err)
}

pub(super) async fn fetch_opt_mapped<'e, E: SqliteExecutor<'e>, T>(
    exec: E, sql: &str, binds: &[&str], map: fn(&SqliteRow) -> LokiroResult<T>,
) -> LokiroResult<Option<T>> {
    let mut q = sqlx::query(sql);
    for &b in binds { q = q.bind(b); }
    q.fetch_optional(exec).await.map_err(map_sqlx_err)?.as_ref().map(map).transpose()
}

pub(super) async fn fetch_one_by<'e, E: SqliteExecutor<'e>, T>(
    exec: E, table: &str, col: &str, id: &str, label: &str, map: fn(&SqliteRow) -> LokiroResult<T>,
) -> LokiroResult<T> {
    let sql = format!("SELECT * FROM {table} WHERE {col} = ?");
    fetch_opt_mapped(exec, &sql, &[id], map).await?.ok_or_else(|| LokiroError::NotFound(format!("{label} '{id}'")))
}

pub(super) async fn list_mapped<'e, E: SqliteExecutor<'e>, T>(
    exec: E, sql: &str, binds: &[&str], map: fn(&SqliteRow) -> LokiroResult<T>,
) -> LokiroResult<Vec<T>> {
    let mut q = sqlx::query(sql);
    for &b in binds { q = q.bind(b); }
    q.fetch_all(exec).await.map_err(map_sqlx_err)?.iter().map(map).collect()
}

pub(super) async fn list_where_opt<'e, E: SqliteExecutor<'e>, T>(
    exec: E, base: &str, opt_clause: &str, opt_val: Option<&str>, suffix: &str, base_binds: &[&str], map: fn(&SqliteRow) -> LokiroResult<T>,
) -> LokiroResult<Vec<T>> {
    let mut sql = String::from(base);
    let mut binds = base_binds.to_vec();
    if let Some(v) = opt_val {
        sql.push_str(opt_clause);
        binds.push(v);
    }
    sql.push_str(suffix);
    list_mapped(exec, &sql, &binds, map).await
}

// -------------------------------------------------------------------------
// Shared Transactional Domain Helpers
// -------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub(super) async fn insert_audit_tx(
    conn: &mut SqliteConnection, workspace_id: &str, run_id: Option<&str>, task_id: Option<&str>,
    agent_id: Option<&str>, event_type: &str, actor: &str, payload: Value,
) -> LokiroResult<AuditEvent> {
    let id = Uuid::new_v4().to_string();
    let row = sqlx::query(
        "INSERT INTO audit_events (id, workspace_id, run_id, task_id, agent_id, event_type, actor, payload_json, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING seq, id, workspace_id, run_id, task_id, agent_id, event_type, actor, payload_json, created_at",
    )
    .bind(&id).bind(workspace_id).bind(run_id).bind(task_id).bind(agent_id)
    .bind(event_type).bind(actor).bind(to_json_string(&payload)?).bind(fmt_dt(Utc::now()))
    .fetch_one(conn).await.map_err(map_sqlx_err)?;
    row_to_audit_event(&row)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn emit_audit_tx(
    conn: &mut SqliteConnection, events: &mut Vec<AuditEvent>, workspace_id: &str,
    run_id: Option<&str>, task_id: Option<&str>, agent_id: Option<&str>, event_type: &str, actor: &str, payload: Value,
) -> LokiroResult<()> {
    events.push(insert_audit_tx(conn, workspace_id, run_id, task_id, agent_id, event_type, actor, payload).await?);
    Ok(())
}

pub(super) async fn insert_approval_tx(conn: &mut SqliteConnection, req: &ApprovalRequest) -> LokiroResult<()> {
    sqlx::query(
        "INSERT INTO approvals (id, workspace_id, run_id, task_id, agent_id, kind, title, description, payload_json, status, decided_by, decision_note, created_at, decided_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&req.id).bind(&req.workspace_id).bind(&req.run_id).bind(&req.task_id).bind(&req.agent_id)
    .bind(req.kind.as_str()).bind(&req.title).bind(&req.description).bind(to_json_string(&req.payload)?)
    .bind(req.status.as_str()).bind(&req.decided_by).bind(&req.decision_note)
    .bind(fmt_dt(req.created_at)).bind(req.decided_at.map(fmt_dt))
    .execute(conn).await.map_err(map_sqlx_err)?;
    Ok(())
}

pub(super) async fn insert_edge_tx(conn: &mut SqliteConnection, edge: &TaskEdge) -> LokiroResult<()> {
    sqlx::query(
        "INSERT INTO task_edges (id, workspace_id, from_task_id, to_task_id, kind, condition, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&edge.id).bind(&edge.workspace_id).bind(&edge.from_task_id).bind(&edge.to_task_id)
    .bind(edge.kind.as_str()).bind(&edge.condition).bind(fmt_dt(edge.created_at))
    .execute(conn).await.map_err(map_sqlx_err)?;
    Ok(())
}

pub(super) async fn insert_lease_tx(conn: &mut SqliteConnection, lease: &FileLease) -> LokiroResult<()> {
    sqlx::query(
        "INSERT INTO file_leases (id, workspace_id, run_id, task_id, agent_id, glob_pattern, exclusive, acquired_at, expires_at, released_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, NULL)",
    )
    .bind(&lease.id).bind(&lease.workspace_id).bind(&lease.run_id).bind(&lease.task_id)
    .bind(&lease.agent_id).bind(&lease.glob_pattern).bind(i64::from(lease.exclusive))
    .bind(fmt_dt(lease.acquired_at)).bind(fmt_dt(lease.expires_at))
    .execute(conn).await.map_err(map_sqlx_err)?;
    Ok(())
}

pub(super) async fn check_lease_conflicts_tx(
    conn: &mut SqliteConnection, workspace_id: &str, task_id: &str, patterns: &[String], exclusive: bool, now_str: &str,
) -> LokiroResult<()> {
    let active = list_mapped(
        &mut *conn,
        "SELECT * FROM file_leases WHERE workspace_id = ? AND task_id <> ? AND released_at IS NULL AND expires_at > ?",
        &[workspace_id, task_id, now_str],
        row_to_lease,
    ).await?;
    for other in active {
        if (exclusive || other.exclusive) && scopes_overlap(patterns, std::slice::from_ref(&other.glob_pattern)) {
            return Err(LokiroError::LeaseDenied(format!(
                "pattern {:?} conflicts with active lease '{}' owned by agent '{}' on task '{}'",
                patterns, other.glob_pattern, other.agent_id, other.task_id
            )));
        }
    }
    Ok(())
}

pub(super) async fn upsert_pending_worktree_merge_tx<'e, E: SqliteExecutor<'e>>(
    exec: E, rec: &PendingWorktreeMergeRecord,
) -> LokiroResult<()> {
    sqlx::query(
        "INSERT INTO pending_worktree_merges (run_id, task_id, repo_root, worktree_path, branch, target_branch, created_at) VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT(run_id, task_id) DO UPDATE SET repo_root = excluded.repo_root, worktree_path = excluded.worktree_path, branch = excluded.branch, target_branch = excluded.target_branch, created_at = excluded.created_at",
    )
    .bind(&rec.run_id).bind(&rec.task_id).bind(&rec.repo_root).bind(&rec.worktree_path)
    .bind(&rec.branch).bind(&rec.target_branch).bind(fmt_dt(rec.created_at))
    .execute(exec).await.map_err(map_sqlx_err)?;
    Ok(())
}

pub(super) async fn release_task_leases_and_agent_tx(conn: &mut SqliteConnection, task_id: &str, now_str: &str) -> LokiroResult<()> {
    exec_strs(&mut *conn, "UPDATE file_leases SET released_at = ? WHERE task_id = ? AND released_at IS NULL", &[now_str, task_id]).await?;
    exec_strs(&mut *conn, "UPDATE agents SET status = 'idle', current_task_id = NULL, last_heartbeat_at = ? WHERE current_task_id = ?", &[now_str, task_id]).await?;
    Ok(())
}

pub(super) async fn cancel_runtime_jobs_tx<'e, E: SqliteExecutor<'e>>(
    exec: E, col: &str, id: &str, reason: &str, now_str: &str,
) -> LokiroResult<u64> {
    let sql = format!(
        "UPDATE runtime_jobs SET status = 'cancelled', last_error = COALESCE(last_error, ?), updated_at = ?, finished_at = COALESCE(finished_at, ?) WHERE {col} = ? AND status IN ('pending', 'running')"
    );
    exec_strs(exec, &sql, &[reason, now_str, now_str, id]).await
}

pub(super) async fn validate_parent_for_child_tx(
    conn: &mut SqliteConnection, workspace_id: &str, parent_task_id: &str, child_author_type: TaskAuthorType, exclude_child_id: &str,
) -> LokiroResult<(TaskNode, usize)> {
    let parent = fetch_opt_mapped(
        &mut *conn, "SELECT * FROM tasks WHERE id = ? AND workspace_id = ?", &[parent_task_id, workspace_id], row_to_task,
    ).await?.ok_or_else(|| LokiroError::NotFound(format!("parent task '{parent_task_id}'")))?;

    if parent.status == TaskStatus::Cancelled {
        return Err(LokiroError::Validation(format!("cannot attach child node under cancelled task '{parent_task_id}'")));
    }
    if child_author_type == TaskAuthorType::Agent && parent.created_by_type != TaskAuthorType::Human {
        return Err(LokiroError::PolicyViolation(format!(
            "agents can only create child nodes one layer beneath human-created tasks; '{parent_task_id}' was created by an agent"
        )));
    }
    let existing_count = scalar_i64(
        &mut *conn,
        "SELECT COUNT(DISTINCT id) FROM tasks WHERE workspace_id = ? AND status <> 'cancelled' AND id <> ? AND (parent_task_id = ? OR id IN (SELECT to_task_id FROM task_edges WHERE workspace_id = ? AND from_task_id = ?))",
        &[workspace_id, exclude_child_id, parent_task_id, workspace_id, parent_task_id],
    ).await?;
    if existing_count >= MAX_CHILDREN_PER_PARENT as i64 {
        return Err(LokiroError::PolicyViolation(format!(
            "parent task '{parent_task_id}' already has {existing_count} child nodes (max {MAX_CHILDREN_PER_PARENT} per layer)"
        )));
    }
    Ok((parent, existing_count.max(0) as usize))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn unlock_candidate_parents_tx(
    conn: &mut SqliteConnection, workspace_id: &str, candidate_ids: &[String], now_str: &str,
    reason: &str, trigger_key: &str, trigger_id: &str, events: &mut Vec<AuditEvent>,
) -> LokiroResult<Vec<String>> {
    let mut unlocked = BTreeSet::new();
    for parent_id in candidate_ids {
        let unmet = scalar_i64(
            &mut *conn,
            "SELECT COUNT(*) FROM task_edges e INNER JOIN tasks t ON t.id = e.to_task_id WHERE e.workspace_id = ? AND e.from_task_id = ? AND e.kind IN ('hard_dependency', 'artifact_handoff') AND t.status NOT IN ('done', 'cancelled')",
            &[workspace_id, parent_id],
        ).await?;
        if unmet != 0 { continue; }

        let Some(prow) = sqlx::query("SELECT title, status, version FROM tasks WHERE id = ? AND status IN ('backlog', 'blocked')")
            .bind(parent_id).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)?
        else { continue; };

        let affected = exec_strs(
            &mut *conn,
            "UPDATE tasks SET status = 'ready', kanban_column = 'ready', version = version + 1, updated_at = ? WHERE id = ? AND status IN ('backlog', 'blocked')",
            &[now_str, parent_id],
        ).await?;
        if affected > 0 {
            let mut payload = json!({
                "title": prow.s("title"), "status": TaskStatus::Ready,
                "previous_status": prow.s("status"), "version": prow.get::<i64, _>("version") + 1,
                "reason": reason,
            });
            payload[trigger_key] = json!(trigger_id);
            emit_audit_tx(&mut *conn, events, workspace_id, None, Some(parent_id), None, "task.updated", "system", payload).await?;
            unlocked.insert(parent_id.clone());
        }
    }
    Ok(unlocked.into_iter().collect())
}

pub(super) async fn unlock_ready_downstream_tx(
    conn: &mut SqliteConnection, workspace_id: &str, completed_task_id: &str, now: DateTime<Utc>, events: &mut Vec<AuditEvent>,
) -> LokiroResult<Vec<String>> {
    let candidates = scalar_strs(
        &mut *conn,
        "SELECT DISTINCT from_task_id FROM task_edges WHERE workspace_id = ? AND to_task_id = ?",
        &[workspace_id, completed_task_id],
    ).await?;
    unlock_candidate_parents_tx(
        conn, workspace_id, &candidates, &fmt_dt(now), "prerequisites_satisfied", "completed_task_id", completed_task_id, events,
    ).await
}

pub(super) async fn cleanup_terminated_run_tx(
    conn: &mut SqliteConnection, run: &WorkflowRun, terminal_status: RunStatus, actor: &str, now_str: &str, events: &mut Vec<AuditEvent>,
) -> LokiroResult<()> {
    cleanup_terminated_run_with_preserved_tx(conn, run, terminal_status, actor, now_str, &HashSet::new(), events).await
}

pub(super) async fn cleanup_terminated_run_with_preserved_tx(
    conn: &mut SqliteConnection, run: &WorkflowRun, terminal_status: RunStatus, actor: &str,
    now_str: &str, preserved_task_ids: &HashSet<String>, events: &mut Vec<AuditEvent>,
) -> LokiroResult<()> {
    let run_id = run.id.as_str();
    let reason = if terminal_status == RunStatus::Failed { "workflow run failed" } else { "workflow run cancelled" };

    exec_strs(&mut *conn, "UPDATE file_leases SET released_at = ? WHERE run_id = ? AND released_at IS NULL", &[now_str, run_id]).await?;
    exec_strs(&mut *conn, "UPDATE approvals SET status = 'expired', decided_by = ?, decision_note = ?, decided_at = ? WHERE run_id = ? AND status = 'pending'", &[actor, reason, now_str, run_id]).await?;

    let steps = list_mapped(&mut *conn, "SELECT * FROM run_steps WHERE run_id = ? AND status NOT IN ('done', 'failed', 'cancelled')", &[run_id], row_to_run_step).await?;
    // Retain `worktree_path` and `error_message` on `run_steps` for resume diagnostics.
    exec_strs(&mut *conn, "UPDATE run_steps SET status = 'cancelled', finished_at = COALESCE(finished_at, ?) WHERE run_id = ? AND status NOT IN ('done', 'failed', 'cancelled')", &[now_str, run_id]).await?;

    let task_reset_sql = if terminal_status == RunStatus::Cancelled {
        "UPDATE tasks SET status = 'ready', kanban_column = 'ready', assigned_agent_id = NULL, version = version + 1, updated_at = ? WHERE id = ? AND workspace_id = ? AND status IN ('claimed', 'running', 'in_review', 'blocked')"
    } else {
        "UPDATE tasks SET status = 'ready', kanban_column = 'ready', assigned_agent_id = NULL, version = version + 1, updated_at = ? WHERE id = ? AND workspace_id = ? AND status IN ('claimed', 'running', 'in_review')"
    };

    for step in &steps {
        if preserved_task_ids.contains(&step.task_id) { continue; }
        release_task_leases_and_agent_tx(&mut *conn, &step.task_id, now_str).await?;
        exec_strs(
            &mut *conn,
            "UPDATE approvals SET status = 'expired', decided_by = ?, decision_note = ?, decided_at = ? WHERE task_id = ? AND run_id IS NULL AND kind <> 'context_patch' AND status = 'pending'",
            &[actor, reason, now_str, &step.task_id],
        ).await?;
        if exec_strs(&mut *conn, task_reset_sql, &[now_str, &step.task_id, &run.workspace_id]).await? > 0 {
            emit_audit_tx(
                &mut *conn, events, &run.workspace_id, Some(run_id), Some(&step.task_id),
                step.agent_id.as_deref(), "task.released", actor, json!({ "reason": reason, "status": TaskStatus::Ready }),
            ).await?;
        }
    }

    cancel_runtime_jobs_tx(&mut *conn, "run_id", run_id, reason, now_str).await?;
    exec_strs(&mut *conn, "UPDATE run_runtime_state SET decomposing = 0, updated_at = ? WHERE run_id = ?", &[now_str, run_id]).await?;
    Ok(())
}

pub(super) async fn resolve_active_run_for_task_tx(
    conn: &mut SqliteConnection, workspace_id: &str, task_id: &str, provided_run_id: Option<&str>, running_only: bool,
) -> LokiroResult<Option<String>> {
    if let Some(rid) = provided_run_id { return Ok(Some(rid.to_string())); }
    let sql = if running_only {
        "SELECT rs.run_id FROM run_steps rs INNER JOIN workflow_runs wr ON wr.id = rs.run_id WHERE wr.workspace_id = ? AND rs.task_id = ? AND wr.status = 'running' ORDER BY wr.created_at DESC LIMIT 1"
    } else {
        "SELECT rs.run_id FROM run_steps rs INNER JOIN workflow_runs wr ON wr.id = rs.run_id WHERE wr.workspace_id = ? AND rs.task_id = ? AND wr.status IN ('running', 'waiting_approval', 'paused') ORDER BY wr.created_at DESC LIMIT 1"
    };
    scalar_opt_str(conn, sql, &[workspace_id, task_id]).await
}

// -------------------------------------------------------------------------
// Declarative Row Mappers
// -------------------------------------------------------------------------

macro_rules! row_field {
    ($row:ident, s $f:ident) => { $row.s(stringify!($f)) };
    ($row:ident, os $f:ident) => { $row.os(stringify!($f)) };
    ($row:ident, get $f:ident) => { $row.get(stringify!($f)) };
    ($row:ident, b $f:ident) => { $row.b(stringify!($f)) };
    ($row:ident, u32 $f:ident) => { $row.u32(stringify!($f)) };
    ($row:ident, u64 $f:ident) => { $row.u64(stringify!($f)) };
    ($row:ident, ou64 $f:ident) => { $row.ou64(stringify!($f)) };
    ($row:ident, dt $f:ident) => { $row.dt(stringify!($f))? };
    ($row:ident, odt $f:ident) => { $row.odt(stringify!($f))? };
    ($row:ident, parsed $f:ident) => { $row.parsed(stringify!($f))? };
    ($row:ident, oparsed $f:ident) => { $row.oparsed(stringify!($f))? };
    ($row:ident, parsed_or_default $f:ident) => { $row.parsed_or_default(stringify!($f))? };
    ($row:ident, json $f:ident) => { $row.json(stringify!($f))? };
    ($row:ident, jsuf $f:ident) => { $row.json(concat!(stringify!($f), "_json"))? };
}

macro_rules! row_mapper {
    ($fn_name:ident -> $ty:ident { $($kind:ident: [$($f:ident),*]),* $(,)? }) => {
        pub(super) fn $fn_name(row: &SqliteRow) -> LokiroResult<$ty> {
            Ok($ty { $($($f: row_field!(row, $kind $f),)*)* })
        }
    };
    ($fn_name:ident ($row:ident) -> $ty:ident { $($kind:ident: [$($f:ident),*]),* ; $($cf:ident: $ce:expr),* $(,)? }) => {
        pub(super) fn $fn_name($row: &SqliteRow) -> LokiroResult<$ty> {
            Ok($ty { $($($f: row_field!($row, $kind $f),)*)* $($cf: $ce,)* })
        }
    };
}

row_mapper!(row_to_workspace(row) -> Workspace {
    s: [id, name, root_path], os: [description], parsed: [default_isolation],
    parsed_or_default: [default_run_mode], dt: [created_at, updated_at];
    antigravity_project_id: clean_opt_str(row.try_get::<Option<String>, _>("antigravity_project_id").ok().flatten().as_deref()),
});
row_mapper!(row_to_doc -> MasterContextDoc {
    s: [id, workspace_id, slug, title, content, updated_by], get: [version], b: [pinned], jsuf: [tags], dt: [created_at, updated_at]
});
row_mapper!(row_to_revision -> MasterContextRevision {
    s: [id, doc_id, workspace_id, content, summary, author], get: [version], dt: [created_at]
});
row_mapper!(row_to_proposal -> ContextPatchProposal {
    s: [id, workspace_id, doc_id, proposed_content, diff_summary, rationale],
    os: [proposer_agent_id, task_id, reviewed_by, review_comment],
    get: [base_version], parsed: [status], dt: [created_at], odt: [reviewed_at]
});
row_mapper!(row_to_task -> TaskNode {
    s: [id, workspace_id, title, description, created_by_id, kanban_column],
    os: [assigned_agent_id, parent_task_id], get: [priority, position_x, position_y, version],
    parsed: [status, isolation_mode, approval_policy, created_by_type], oparsed: [preferred_provider],
    jsuf: [discovery_policy, write_scope, read_scope, context_doc_ids, metadata], dt: [created_at, updated_at]
});
row_mapper!(row_to_edge -> TaskEdge {
    s: [id, workspace_id, from_task_id, to_task_id], os: [condition], parsed: [kind], dt: [created_at]
});
row_mapper!(row_to_run -> WorkflowRun {
    s: [id, workspace_id, plan_hash, triggered_by], jsuf: [compiled_plan],
    parsed: [status], parsed_or_default: [run_mode], dt: [created_at], odt: [started_at, finished_at]
});
row_mapper!(row_to_run_step -> RunStep {
    s: [id, run_id, task_id], os: [agent_id, worktree_path, diff_summary, handoff_summary, error_message], parsed: [status], odt: [started_at, finished_at]
});
row_mapper!(row_to_agent -> AgentInfo {
    s: [id, workspace_id, name], os: [current_task_id], parsed: [provider, transport, status], jsuf: [capabilities, metadata], dt: [last_heartbeat_at, registered_at]
});
row_mapper!(row_to_lease -> FileLease {
    s: [id, workspace_id, task_id, agent_id, glob_pattern], os: [run_id], b: [exclusive], dt: [acquired_at, expires_at]
});
row_mapper!(row_to_channel -> DiscussionChannel {
    s: [id, workspace_id, name, topic], os: [run_id], jsuf: [participant_task_ids], u32: [message_budget], dt: [created_at]
});
row_mapper!(row_to_message -> DiscussionMessage {
    s: [id, channel_id, workspace_id, sender_id, sender_name, content], os: [task_id, reply_to_id], parsed: [sender_type], dt: [created_at]
});
row_mapper!(row_to_approval -> ApprovalRequest {
    s: [id, workspace_id, title, description], os: [run_id, task_id, agent_id, decided_by, decision_note],
    parsed: [kind, status], jsuf: [payload], dt: [created_at], odt: [decided_at]
});
row_mapper!(row_to_audit_event -> AuditEvent {
    get: [seq], s: [id, workspace_id, event_type, actor], os: [run_id, task_id, agent_id], jsuf: [payload], dt: [created_at]
});
row_mapper!(row_to_connector_profile -> ConnectorProfile {
    s: [id, workspace_id, name, mcp_server_name], os: [model, custom_mcp_url], parsed: [provider, transport],
    oparsed: [effort], jsuf: [roles, extra_config], b: [enabled], dt: [created_at, updated_at]
});
row_mapper!(row_to_llm_usage_record -> LlmUsageRecord {
    s: [id, workspace_id, model, phase], os: [run_id, task_id, step_id, agent_id], parsed: [provider, transport],
    u64: [input_tokens, cache_read_tokens, cache_write_tokens, output_tokens, thinking_tokens, duration_ms, tool_calls_count, tool_exec_ms],
    ou64: [context_window, context_used_tokens, ttft_ms, streaming_ms],
    get: [cost_usd, cache_savings_usd], b: [estimated], jsuf: [metadata], dt: [created_at]
});
row_mapper!(row_to_run_runtime_state -> RunRuntimeState {
    s: [run_id, workspace_id], os: [override_model, last_error], parsed: [dispatch_mode],
    oparsed: [override_provider, override_effort], b: [decomposing], u32: [recovery_attempts], dt: [updated_at]
});
row_mapper!(row_to_runtime_job(row) -> RuntimeJob {
    s: [id, workspace_id, task_id], os: [run_id, agent_id, conversation_id, model, last_error],
    parsed: [job_kind, status], oparsed: [provider, transport, effort], json: [payload_json],
    dt: [started_at, updated_at], odt: [finished_at];
    attempt_count: row.get::<i64, _>("attempt_count").max(1) as u32,
});
row_mapper!(row_to_pending_worktree_merge -> PendingWorktreeMergeRecord {
    s: [run_id, task_id, repo_root, worktree_path, branch, target_branch], dt: [created_at]
});
row_mapper!(row_to_shared_session -> SharedSessionRecord {
    s: [scope_key, parent_task_id, conversation_id], os: [model], parsed: [provider, transport], json: [turns_json], dt: [updated_at]
});
row_mapper!(row_to_worktree_merge_conflict -> WorktreeMergeConflictRecord {
    s: [id, workspace_id, run_id, incoming_task_id, branch, target_branch, worktree_path],
    os: [incoming_agent_id, counterparty_task_id, counterparty_agent_id, conflict_channel_id, resolved_merge_sha, resolution_summary, last_error],
    jsuf: [conflicted_files], parsed: [status], u32: [rounds_attempted], dt: [created_at, updated_at], odt: [resolved_at]
});

/// Computes the deterministic, cycle-safe cascade deletion set starting from `root_task_id` within a workspace.
pub fn collect_cascade_delete_task_ids(root_task_id: &str, tasks: &[(String, Option<String>)], edges: &[(String, String)]) -> Vec<String> {
    let mut incoming_parents: HashMap<&str, HashSet<&str>> = HashMap::new();
    for (from_id, to_id) in edges {
        if from_id != to_id {
            incoming_parents.entry(to_id.as_str()).or_default().insert(from_id.as_str());
        }
    }

    let mut delete_set: HashSet<String> = HashSet::from([root_task_id.to_string()]);
    let mut ordered = vec![root_task_id.to_string()];

    let mut changed = true;
    while changed {
        changed = false;
        for (id, parent_task_id) in tasks {
            if delete_set.contains(id.as_str()) { continue; }
            let should_delete = match parent_task_id.as_deref().filter(|pid| !pid.is_empty()) {
                Some(pid) => delete_set.contains(pid),
                None => incoming_parents.get(id.as_str()).is_some_and(|ps| !ps.is_empty() && ps.iter().all(|p| delete_set.contains(*p))),
            };
            if should_delete {
                delete_set.insert(id.clone());
                ordered.push(id.clone());
                changed = true;
            }
        }
    }
    ordered
}
