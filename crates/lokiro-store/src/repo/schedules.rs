//! SQLite persistence for `task_schedules`: CRUD, priority-ordered due schedule lookup,
//! `BEGIN IMMEDIATE` atomic claiming, trigger result recording, and `tasks.metadata_json["schedule"]` sync.

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};
use sqlx::SqliteConnection;
use uuid::Uuid;

use lokiro_core::{
    CronExpr, LokiroError, LokiroResult, ScheduleKind, ScheduleRunStatus, TaskNode,
    TaskScheduleRecord, TaskScheduleSpec, TaskStatus, compute_next_run_after_trigger,
    validate_and_compute_next_run, validate_schedule_timezone,
};

use super::rows::{
    emit_audit_tx, fetch_opt_mapped, list_mapped, row_to_task, row_to_task_schedule,
    to_json_string, truncate_repo_text,
};
use super::{MAX_CONFLICT_LAST_ERROR_BYTES, Store};
use crate::db::{fmt_dt, map_sqlx_err};

/// Fixed-width UTC RFC3339 format (`YYYY-MM-DDTHH:MM:SS.NNNNNNNNNZ`) so SQLite string
/// comparisons (`<=`, `=`, `ORDER BY ASC`) match exact nanosecond chronological order.
fn fmt_schedule_dt(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Nanos, true)
}

async fn load_task_for_schedule_tx(conn: &mut SqliteConnection, task_id: &str) -> LokiroResult<TaskNode> {
    fetch_opt_mapped(conn, "SELECT * FROM tasks WHERE id = ?", &[task_id], row_to_task)
        .await?
        .ok_or_else(|| LokiroError::NotFound(format!("task '{task_id}'")))
}

async fn sync_task_schedule_metadata_tx(
    conn: &mut SqliteConnection,
    task_id: &str,
    mut metadata: Value,
    schedule: Option<&TaskScheduleRecord>,
    now: DateTime<Utc>,
) -> LokiroResult<()> {
    match schedule {
        Some(record) => record.write_to_task_metadata(&mut metadata),
        None => {
            let _ = TaskScheduleSpec::remove_from_task_metadata(&mut metadata);
        }
    }
    sqlx::query("UPDATE tasks SET metadata_json = ?, updated_at = ? WHERE id = ?")
        .bind(to_json_string(&metadata)?)
        .bind(fmt_dt(now))
        .bind(task_id)
        .execute(conn)
        .await
        .map_err(map_sqlx_err)?;
    Ok(())
}

fn schedule_audit_event_type(status: ScheduleRunStatus) -> &'static str {
    match status {
        ScheduleRunStatus::Triggered => "task.schedule_triggered",
        ScheduleRunStatus::SkippedBusy => "task.schedule_skipped",
        ScheduleRunStatus::Failed => "task.schedule_failed",
        ScheduleRunStatus::Completed | ScheduleRunStatus::Idle => "task.schedule_updated",
    }
}

fn normalize_actor(actor: &str) -> &str {
    let trimmed = actor.trim();
    if trimmed.is_empty() { "human_director" } else { trimmed }
}

impl Store {
    /// Creates or updates the schedule attached to `task_id`, validating `spec`, computing
    /// `next_run_at`, synchronizing `tasks.metadata_json["schedule"]`, and emitting
    /// `task.schedule_updated`.
    pub async fn upsert_task_schedule(
        &self,
        task_id: &str,
        spec: TaskScheduleSpec,
        actor: &str,
    ) -> LokiroResult<TaskScheduleRecord> {
        self.upsert_task_schedule_at(task_id, spec, actor, Utc::now()).await
    }

    /// Deterministic-clock variant of [`Store::upsert_task_schedule`].
    pub async fn upsert_task_schedule_at(
        &self,
        task_id: &str,
        spec: TaskScheduleSpec,
        actor: &str,
        now: DateTime<Utc>,
    ) -> LokiroResult<TaskScheduleRecord> {
        let canonical_tz = validate_schedule_timezone(&spec.timezone)?.to_string();
        let mut computed_next = validate_and_compute_next_run(&spec, now)?;

        let (cron_expr, interval_seconds, run_at) = match spec.kind {
            ScheduleKind::Once => (None, None, spec.run_at),
            ScheduleKind::Interval => (None, spec.interval_seconds, None),
            ScheduleKind::Cron => {
                let raw = spec.cron_expr.as_deref().unwrap_or_default().trim();
                let parsed = CronExpr::parse(raw)?;
                (Some(parsed.as_str().to_string()), None, None)
            }
        };

        let actor_str = normalize_actor(actor).to_string();
        let metadata_val = if spec.metadata.is_object() { spec.metadata } else { json!({}) };

        in_tx!(self, conn, events, {
            let task = load_task_for_schedule_tx(&mut conn, task_id).await?;
            if spec.enabled && task.status == TaskStatus::Cancelled {
                return Err(LokiroError::Validation(format!(
                    "cannot enable schedule on cancelled task '{task_id}'"
                )));
            }

            let existing = fetch_opt_mapped(
                &mut *conn,
                "SELECT * FROM task_schedules WHERE task_id = ?",
                &[task_id],
                row_to_task_schedule,
            )
            .await?;

            let (id, created_at, last_run_at, last_run_id, last_status, last_error, run_count) =
                match existing {
                    Some(prev) => (
                        prev.id,
                        prev.created_at,
                        prev.last_run_at,
                        prev.last_run_id,
                        prev.last_status,
                        prev.last_error,
                        prev.run_count,
                    ),
                    None => (
                        Uuid::new_v4().to_string(),
                        now,
                        None,
                        None,
                        ScheduleRunStatus::Idle,
                        None,
                        0u64,
                    ),
                };

            if spec.max_runs.is_some_and(|max| run_count >= max) {
                computed_next = None;
            }

            let record = TaskScheduleRecord {
                id,
                workspace_id: task.workspace_id.clone(),
                task_id: task.id.clone(),
                enabled: spec.enabled,
                kind: spec.kind,
                cron_expr,
                interval_seconds,
                run_at,
                timezone: canonical_tz,
                priority_override: spec.priority_override,
                run_mode: spec.run_mode,
                dispatch_mode: spec.dispatch_mode,
                next_run_at: computed_next,
                last_run_at,
                last_run_id,
                last_status,
                last_error,
                run_count,
                max_runs: spec.max_runs,
                metadata: metadata_val,
                created_at,
                updated_at: now,
            };

            sqlx::query(
                "INSERT INTO task_schedules ( \
                    id, workspace_id, task_id, kind, cron_expr, interval_seconds, run_at, timezone, \
                    enabled, priority_override, run_mode, dispatch_mode, next_run_at, last_run_at, \
                    last_run_id, last_status, last_error, run_count, max_runs, metadata_json, \
                    created_at, updated_at \
                 ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT(task_id) DO UPDATE SET \
                    kind = excluded.kind, \
                    cron_expr = excluded.cron_expr, \
                    interval_seconds = excluded.interval_seconds, \
                    run_at = excluded.run_at, \
                    timezone = excluded.timezone, \
                    enabled = excluded.enabled, \
                    priority_override = excluded.priority_override, \
                    run_mode = excluded.run_mode, \
                    dispatch_mode = excluded.dispatch_mode, \
                    next_run_at = excluded.next_run_at, \
                    max_runs = excluded.max_runs, \
                    metadata_json = excluded.metadata_json, \
                    updated_at = excluded.updated_at",
            )
            .bind(&record.id)
            .bind(&record.workspace_id)
            .bind(&record.task_id)
            .bind(record.kind.as_str())
            .bind(&record.cron_expr)
            .bind(record.interval_seconds.map(|v| v as i64))
            .bind(record.run_at.map(fmt_schedule_dt))
            .bind(&record.timezone)
            .bind(i64::from(record.enabled))
            .bind(record.priority_override)
            .bind(record.run_mode.as_str())
            .bind(record.dispatch_mode.as_str())
            .bind(record.next_run_at.map(fmt_schedule_dt))
            .bind(record.last_run_at.map(fmt_schedule_dt))
            .bind(&record.last_run_id)
            .bind(record.last_status.as_str())
            .bind(&record.last_error)
            .bind(record.run_count as i64)
            .bind(record.max_runs.map(|v| v as i64))
            .bind(to_json_string(&record.metadata)?)
            .bind(fmt_schedule_dt(record.created_at))
            .bind(fmt_schedule_dt(record.updated_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            sync_task_schedule_metadata_tx(&mut conn, &task.id, task.metadata, Some(&record), now).await?;

            emit_audit_tx(
                &mut conn,
                &mut events,
                &record.workspace_id,
                None,
                Some(&record.task_id),
                None,
                "task.schedule_updated",
                &actor_str,
                json!({
                    "schedule_id": record.id,
                    "task_id": record.task_id,
                    "enabled": record.enabled,
                    "kind": record.kind,
                    "cron_expr": record.cron_expr,
                    "interval_seconds": record.interval_seconds,
                    "run_at": record.run_at,
                    "timezone": record.timezone,
                    "priority_override": record.priority_override,
                    "run_mode": record.run_mode,
                    "dispatch_mode": record.dispatch_mode,
                    "next_run_at": record.next_run_at,
                    "max_runs": record.max_runs,
                }),
            )
            .await?;

            Ok(record)
        })
    }

    /// Fetches the schedule attached to `task_id`, if any.
    pub async fn get_task_schedule(&self, task_id: &str) -> LokiroResult<Option<TaskScheduleRecord>> {
        fetch_opt_mapped(
            &self.pool,
            "SELECT * FROM task_schedules WHERE task_id = ?",
            &[task_id],
            row_to_task_schedule,
        )
        .await
    }

    /// Fetches a schedule by its primary `schedule_id`, if it exists.
    pub async fn get_task_schedule_by_id(&self, schedule_id: &str) -> LokiroResult<Option<TaskScheduleRecord>> {
        fetch_opt_mapped(
            &self.pool,
            "SELECT * FROM task_schedules WHERE id = ?",
            &[schedule_id],
            row_to_task_schedule,
        )
        .await
    }

    /// Lists all schedules in `workspace_id`, ordered by effective priority DESC, enabled DESC,
    /// then earliest `next_run_at` ASC.
    pub async fn list_workspace_schedules(&self, workspace_id: &str) -> LokiroResult<Vec<TaskScheduleRecord>> {
        list_mapped(
            &self.pool,
            "SELECT s.* \
             FROM task_schedules s \
             INNER JOIN tasks t ON t.id = s.task_id \
             WHERE s.workspace_id = ? \
             ORDER BY COALESCE(s.priority_override, t.priority) DESC, \
                      s.enabled DESC, \
                      CASE WHEN s.next_run_at IS NULL THEN 1 ELSE 0 END ASC, \
                      s.next_run_at ASC, \
                      s.created_at ASC",
            &[workspace_id],
            row_to_task_schedule,
        )
        .await
    }

    /// Deletes the schedule attached to `task_id`, removes `tasks.metadata_json["schedule"]`,
    /// and emits `task.schedule_updated` when a schedule existed. Returns `true` if a row was deleted.
    pub async fn delete_task_schedule(&self, task_id: &str, actor: &str) -> LokiroResult<bool> {
        let now = Utc::now();
        let actor_str = normalize_actor(actor).to_string();

        in_tx!(self, conn, events, {
            let task = load_task_for_schedule_tx(&mut conn, task_id).await?;
            let existing = fetch_opt_mapped(
                &mut *conn,
                "SELECT * FROM task_schedules WHERE task_id = ?",
                &[task_id],
                row_to_task_schedule,
            )
            .await?;

            let del = sqlx::query("DELETE FROM task_schedules WHERE task_id = ?")
                .bind(task_id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;

            let deleted = del.rows_affected() > 0;
            if deleted || task.metadata.get("schedule").is_some() {
                sync_task_schedule_metadata_tx(&mut conn, &task.id, task.metadata, None, now).await?;
            }

            if let Some(prev) = existing
                && deleted
            {
                emit_audit_tx(
                    &mut conn,
                    &mut events,
                    &task.workspace_id,
                    None,
                    Some(&task.id),
                    None,
                    "task.schedule_updated",
                    &actor_str,
                    json!({
                        "schedule_id": prev.id,
                        "task_id": task.id,
                        "deleted": true,
                        "enabled": false,
                    }),
                )
                .await?;
            }

            Ok(deleted)
        })
    }

    /// Lists enabled schedules whose `next_run_at <= now`, ordered strictly by effective priority
    /// `COALESCE(s.priority_override, t.priority) DESC`, then `s.next_run_at ASC`.
    pub async fn list_due_schedules_prioritized(
        &self,
        now: DateTime<Utc>,
        limit: usize,
    ) -> LokiroResult<Vec<TaskScheduleRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let now_str = fmt_schedule_dt(now);
        let rows = sqlx::query(
            "SELECT s.* \
             FROM task_schedules s \
             INNER JOIN tasks t ON t.id = s.task_id \
             WHERE s.enabled = 1 \
               AND s.next_run_at IS NOT NULL \
               AND s.next_run_at <= ? \
               AND t.status <> 'cancelled' \
               AND (s.max_runs IS NULL OR s.run_count < s.max_runs) \
             ORDER BY COALESCE(s.priority_override, t.priority) DESC, s.next_run_at ASC, s.created_at ASC \
             LIMIT ?",
        )
        .bind(&now_str)
        .bind(limit.min(i64::MAX as usize) as i64)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;

        rows.iter().map(row_to_task_schedule).collect()
    }

    /// Atomically claims a due schedule slot inside a `BEGIN IMMEDIATE` transaction to prevent
    /// double-firing across concurrent ticks or workers.
    ///
    /// Succeeds only when the schedule is still `enabled`, `next_run_at == Some(expected_next_run_at)`,
    /// `expected_next_run_at <= now`, `max_runs` is not exhausted, and the underlying task is not
    /// cancelled. Advances `next_run_at` (or disables one-shot/exhausted schedules), increments
    /// `run_count`, sets `last_run_at = Some(now)` and `last_status = Triggered`, and synchronizes
    /// `tasks.metadata_json["schedule"]`.
    pub async fn claim_due_schedule_atomic(
        &self,
        schedule_id: &str,
        expected_next_run_at: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> LokiroResult<Option<TaskScheduleRecord>> {
        if expected_next_run_at > now {
            return Ok(None);
        }
        let expected_str = fmt_schedule_dt(expected_next_run_at);
        let now_str = fmt_schedule_dt(now);

        in_tx!(self, conn, {
            let Some(mut record) = fetch_opt_mapped(
                &mut *conn,
                "SELECT * FROM task_schedules WHERE id = ?",
                &[schedule_id],
                row_to_task_schedule,
            )
            .await?
            else {
                return Ok(None);
            };

            if !record.enabled || record.next_run_at != Some(expected_next_run_at) {
                return Ok(None);
            }
            if record.max_runs.is_some_and(|max| record.run_count >= max) {
                return Ok(None);
            }

            let Some(task) = fetch_opt_mapped(
                &mut *conn,
                "SELECT * FROM tasks WHERE id = ?",
                &[record.task_id.as_str()],
                row_to_task,
            )
            .await?
            else {
                return Ok(None);
            };
            if task.status == TaskStatus::Cancelled {
                return Ok(None);
            }

            let new_run_count = record.run_count.saturating_add(1);
            let next_after = compute_next_run_after_trigger(&record.to_spec(), now, new_run_count)?;
            let new_enabled = match record.kind {
                ScheduleKind::Once => false,
                ScheduleKind::Interval | ScheduleKind::Cron => {
                    record.enabled
                        && next_after.is_some()
                        && record.max_runs.is_none_or(|max| new_run_count < max)
                }
            };

            let next_after_str = next_after.map(fmt_schedule_dt);
            let upd = sqlx::query(
                "UPDATE task_schedules \
                 SET enabled = ?, \
                     next_run_at = ?, \
                     last_run_at = ?, \
                     last_status = 'triggered', \
                     last_error = NULL, \
                     run_count = ?, \
                     updated_at = ? \
                 WHERE id = ? AND enabled = 1 AND next_run_at = ?",
            )
            .bind(i64::from(new_enabled))
            .bind(&next_after_str)
            .bind(&now_str)
            .bind(new_run_count as i64)
            .bind(&now_str)
            .bind(schedule_id)
            .bind(&expected_str)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            if upd.rows_affected() != 1 {
                return Ok(None);
            }

            record.enabled = new_enabled;
            record.next_run_at = next_after;
            record.last_run_at = Some(now);
            record.last_status = ScheduleRunStatus::Triggered;
            record.last_error = None;
            record.run_count = new_run_count;
            record.updated_at = now;

            sync_task_schedule_metadata_tx(&mut conn, &task.id, task.metadata, Some(&record), now).await?;
            Ok(Some(record))
        })
    }

    /// Records the execution outcome of a claimed or manually triggered schedule, synchronizes
    /// `tasks.metadata_json["schedule"]`, and emits the corresponding audit event
    /// (`task.schedule_triggered`, `task.schedule_skipped`, `task.schedule_failed`, or
    /// `task.schedule_updated`).
    pub async fn record_schedule_trigger_result(
        &self,
        schedule_id: &str,
        status: ScheduleRunStatus,
        run_id: Option<&str>,
        error: Option<&str>,
        now: DateTime<Utc>,
    ) -> LokiroResult<TaskScheduleRecord> {
        let now_str = fmt_schedule_dt(now);
        let clean_run_id = run_id.map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string);
        let clean_error = error
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|e| truncate_repo_text(e, MAX_CONFLICT_LAST_ERROR_BYTES));

        in_tx!(self, conn, events, {
            let mut record = fetch_opt_mapped(
                &mut *conn,
                "SELECT * FROM task_schedules WHERE id = ?",
                &[schedule_id],
                row_to_task_schedule,
            )
            .await?
            .ok_or_else(|| LokiroError::NotFound(format!("task schedule '{schedule_id}'")))?;

            record.last_status = status;
            if let Some(ref rid) = clean_run_id {
                record.last_run_id = Some(rid.clone());
            }
            record.last_error = clean_error.clone();
            if status == ScheduleRunStatus::Triggered || record.last_run_at.is_none() {
                record.last_run_at = Some(now);
            }
            record.updated_at = now;

            sqlx::query(
                "UPDATE task_schedules \
                 SET last_run_at = ?, last_run_id = ?, last_status = ?, last_error = ?, updated_at = ? \
                 WHERE id = ?",
            )
            .bind(record.last_run_at.map(fmt_schedule_dt))
            .bind(&record.last_run_id)
            .bind(record.last_status.as_str())
            .bind(&record.last_error)
            .bind(&now_str)
            .bind(schedule_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            if let Some(task) = fetch_opt_mapped(
                &mut *conn,
                "SELECT * FROM tasks WHERE id = ?",
                &[record.task_id.as_str()],
                row_to_task,
            )
            .await?
            {
                sync_task_schedule_metadata_tx(&mut conn, &task.id, task.metadata, Some(&record), now).await?;
            }

            let event_type = schedule_audit_event_type(status);
            emit_audit_tx(
                &mut conn,
                &mut events,
                &record.workspace_id,
                clean_run_id.as_deref().or(record.last_run_id.as_deref()),
                Some(&record.task_id),
                None,
                event_type,
                "scheduler",
                json!({
                    "schedule_id": record.id,
                    "task_id": record.task_id,
                    "status": record.last_status,
                    "run_id": record.last_run_id,
                    "error": record.last_error,
                    "run_count": record.run_count,
                    "next_run_at": record.next_run_at,
                }),
            )
            .await?;

            Ok(record)
        })
    }

    /// Records a manual schedule trigger (`POST /api/v1/tasks/{task_id}/schedule/trigger`),
    /// incrementing `run_count` when triggered, enforcing `max_runs`, synchronizing task metadata,
    /// and emitting the corresponding schedule audit event.
    pub async fn record_manual_schedule_trigger(
        &self,
        task_id: &str,
        status: ScheduleRunStatus,
        run_id: Option<&str>,
        error: Option<&str>,
        actor: &str,
        now: DateTime<Utc>,
    ) -> LokiroResult<TaskScheduleRecord> {
        let now_str = fmt_schedule_dt(now);
        let actor_str = normalize_actor(actor).to_string();
        let clean_run_id = run_id.map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string);
        let clean_error = error
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|e| truncate_repo_text(e, MAX_CONFLICT_LAST_ERROR_BYTES));

        in_tx!(self, conn, events, {
            let mut record = fetch_opt_mapped(
                &mut *conn,
                "SELECT * FROM task_schedules WHERE task_id = ?",
                &[task_id],
                row_to_task_schedule,
            )
            .await?
            .ok_or_else(|| LokiroError::NotFound(format!("schedule for task '{task_id}'")))?;

            if status == ScheduleRunStatus::Triggered {
                record.run_count = record.run_count.saturating_add(1);
                if record.max_runs.is_some_and(|max| record.run_count >= max) {
                    record.enabled = false;
                    record.next_run_at = None;
                }
            }
            record.last_status = status;
            if let Some(ref rid) = clean_run_id {
                record.last_run_id = Some(rid.clone());
            }
            record.last_error = clean_error.clone();
            record.last_run_at = Some(now);
            record.updated_at = now;

            sqlx::query(
                "UPDATE task_schedules \
                 SET enabled = ?, next_run_at = ?, last_run_at = ?, last_run_id = ?, \
                     last_status = ?, last_error = ?, run_count = ?, updated_at = ? \
                 WHERE id = ?",
            )
            .bind(i64::from(record.enabled))
            .bind(record.next_run_at.map(fmt_schedule_dt))
            .bind(record.last_run_at.map(fmt_schedule_dt))
            .bind(&record.last_run_id)
            .bind(record.last_status.as_str())
            .bind(&record.last_error)
            .bind(record.run_count as i64)
            .bind(&now_str)
            .bind(&record.id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            if let Some(task) = fetch_opt_mapped(
                &mut *conn,
                "SELECT * FROM tasks WHERE id = ?",
                &[task_id],
                row_to_task,
            )
            .await?
            {
                sync_task_schedule_metadata_tx(&mut conn, &task.id, task.metadata, Some(&record), now).await?;
            }

            let event_type = schedule_audit_event_type(status);
            emit_audit_tx(
                &mut conn,
                &mut events,
                &record.workspace_id,
                clean_run_id.as_deref().or(record.last_run_id.as_deref()),
                Some(&record.task_id),
                None,
                event_type,
                &actor_str,
                json!({
                    "schedule_id": record.id,
                    "task_id": record.task_id,
                    "status": record.last_status,
                    "run_id": record.last_run_id,
                    "error": record.last_error,
                    "run_count": record.run_count,
                    "next_run_at": record.next_run_at,
                    "manual": true,
                }),
            )
            .await?;

            Ok(record)
        })
    }
}
