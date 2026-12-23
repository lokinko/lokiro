use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::SqliteConnection;
use uuid::Uuid;

use lokiro_core::{
    AgentProvider, AuditEvent, LokiroError, LokiroResult, ReasoningEffort, TodoItem, TodoPriority,
    TodoScheduleKind, TodoStatus,
};

use super::rows::{
    clean_opt_str, emit_audit_tx, fetch_one_by, list_mapped, row_to_todo_item, scalar_opt_str,
    to_json_string,
};
use super::{Store, TodoListFilter, TodoUpdatePatch};
use crate::db::{fmt_dt, map_sqlx_err};

async fn emit_todo_audit_tx(
    conn: &mut SqliteConnection,
    events: &mut Vec<AuditEvent>,
    todo: &TodoItem,
    event_type: &str,
    actor: &str,
    extra: Value,
) -> LokiroResult<()> {
    let bound_ws = todo.workspace_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let target_ws_id = match bound_ws {
        Some(ws_id) => Some(ws_id.to_string()),
        None => scalar_opt_str(
            &mut *conn,
            "SELECT id FROM workspaces ORDER BY updated_at DESC LIMIT 1",
            &[],
        )
        .await?,
    };
    let Some(ws_id) = target_ws_id else {
        return Ok(());
    };

    let mut payload = json!({
        "todo_id": todo.id,
        "workspace_id": todo.workspace_id,
        "global_todo": bound_ws.is_none(),
        "title": todo.title,
        "source": todo.source,
        "status": todo.status,
        "priority": todo.priority,
        "auto_run": todo.auto_run,
    });
    if let (Some(base), Some(extra_map)) = (payload.as_object_mut(), extra.as_object()) {
        for (k, v) in extra_map {
            base.insert(k.clone(), v.clone());
        }
    }

    emit_audit_tx(conn, events, &ws_id, None, None, None, event_type, actor, payload).await
}

fn normalize_payload(val: Value) -> Value {
    if val.is_null() { json!({}) } else { val }
}

impl Store {
    /// Creates a new persistent [`TodoItem`] and emits a `todo.created` audit event.
    pub async fn create_todo(&self, mut todo: TodoItem, actor: &str) -> LokiroResult<TodoItem> {
        let trimmed_title = todo.title.trim().to_string();
        if trimmed_title.is_empty() {
            return Err(LokiroError::Validation("todo title must not be empty".into()));
        }
        todo.title = trimmed_title;
        if todo.id.trim().is_empty() {
            todo.id = Uuid::new_v4().to_string();
        }
        todo.workspace_id = clean_opt_str(todo.workspace_id.as_deref());
        let src = todo.source.trim();
        todo.source = if src.is_empty() { "manual".to_string() } else { src.to_string() };
        todo.model = clean_opt_str(todo.model.as_deref());
        todo.cron_expr = clean_opt_str(todo.cron_expr.as_deref());
        todo.result_summary = clean_opt_str(todo.result_summary.as_deref());
        todo.error_message = clean_opt_str(todo.error_message.as_deref());
        todo.conversation_id = clean_opt_str(todo.conversation_id.as_deref());
        todo.event_payload = normalize_payload(todo.event_payload);
        todo.result_payload = normalize_payload(todo.result_payload);

        let actor_str = if actor.trim().is_empty() { "human_director" } else { actor.trim() };

        in_tx!(self, conn, events, {
            sqlx::query(
                "INSERT INTO todo_items (id, workspace_id, title, description, source, event_payload_json, status, priority, auto_run, preferred_provider, model, effort, schedule_kind, cron_expr, next_run_at, last_scheduled_at, result_summary, result_payload_json, error_message, conversation_id, started_at, finished_at, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&todo.id)
            .bind(&todo.workspace_id)
            .bind(&todo.title)
            .bind(&todo.description)
            .bind(&todo.source)
            .bind(to_json_string(&todo.event_payload)?)
            .bind(todo.status.as_str())
            .bind(todo.priority.as_str())
            .bind(i64::from(todo.auto_run))
            .bind(todo.preferred_provider.map(|p| p.as_str()))
            .bind(&todo.model)
            .bind(todo.effort.map(|e| e.as_str()))
            .bind(todo.schedule_kind.map(|s| s.as_str()))
            .bind(&todo.cron_expr)
            .bind(todo.next_run_at.map(fmt_dt))
            .bind(todo.last_scheduled_at.map(fmt_dt))
            .bind(&todo.result_summary)
            .bind(to_json_string(&todo.result_payload)?)
            .bind(&todo.error_message)
            .bind(&todo.conversation_id)
            .bind(todo.started_at.map(fmt_dt))
            .bind(todo.finished_at.map(fmt_dt))
            .bind(fmt_dt(todo.created_at))
            .bind(fmt_dt(todo.updated_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            emit_todo_audit_tx(&mut conn, &mut events, &todo, "todo.created", actor_str, json!({})).await?;
            Ok(todo)
        })
    }

    /// Fetches a single [`TodoItem`] by ID.
    pub async fn get_todo(&self, todo_id: &str) -> LokiroResult<TodoItem> {
        fetch_one_by(&self.pool, "todo_items", "id", todo_id, "todo item", row_to_todo_item).await
    }

    /// Lists [`TodoItem`] records filtered by optional `workspace_id`, `status`, `priority`, and `limit`.
    pub async fn list_todos(&self, filter: TodoListFilter) -> LokiroResult<Vec<TodoItem>> {
        let mut sql = String::from("SELECT * FROM todo_items WHERE 1 = 1");
        let mut owned_binds: Vec<String> = Vec::new();
        if let Some(ws_id) = filter.workspace_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            sql.push_str(" AND workspace_id = ?");
            owned_binds.push(ws_id.to_string());
        }
        if let Some(status) = filter.status {
            sql.push_str(" AND status = ?");
            owned_binds.push(status.as_str().to_string());
        }
        if let Some(priority) = filter.priority {
            sql.push_str(" AND priority = ?");
            owned_binds.push(priority.as_str().to_string());
        }
        sql.push_str(
            " ORDER BY CASE status WHEN 'running' THEN 0 WHEN 'queued' THEN 1 WHEN 'pending' THEN 2 WHEN 'failed' THEN 3 WHEN 'succeeded' THEN 4 ELSE 5 END ASC, CASE priority WHEN 'p0' THEN 0 WHEN 'p1' THEN 1 WHEN 'p2' THEN 2 ELSE 3 END ASC, created_at DESC",
        );
        if let Some(limit) = filter.limit {
            sql.push_str(&format!(" LIMIT {}", limit.max(1)));
        }
        let bind_refs: Vec<&str> = owned_binds.iter().map(String::as_str).collect();
        list_mapped(&self.pool, &sql, &bind_refs, row_to_todo_item).await
    }

    /// Partially updates a [`TodoItem`] and emits `todo.updated`.
    pub async fn update_todo(&self, todo_id: &str, patch: TodoUpdatePatch, actor: &str) -> LokiroResult<TodoItem> {
        let actor_str = if actor.trim().is_empty() { "human_director" } else { actor.trim() };

        in_tx!(self, conn, events, {
            let mut item = fetch_one_by(&mut *conn, "todo_items", "id", todo_id, "todo item", row_to_todo_item).await?;

            if let Some(ws_opt) = patch.workspace_id {
                item.workspace_id = clean_opt_str(ws_opt.as_deref());
            }
            if let Some(title) = patch.title {
                let trimmed = title.trim().to_string();
                if trimmed.is_empty() {
                    return Err(LokiroError::Validation("todo title must not be empty".into()));
                }
                item.title = trimmed;
            }
            if let Some(desc) = patch.description {
                item.description = desc;
            }
            if let Some(source) = patch.source {
                let trimmed = source.trim();
                item.source = if trimmed.is_empty() { "manual".to_string() } else { trimmed.to_string() };
            }
            if let Some(payload) = patch.event_payload {
                item.event_payload = normalize_payload(payload);
            }
            if let Some(status) = patch.status {
                item.status = status;
            }
            if let Some(priority) = patch.priority {
                item.priority = priority;
            }
            if let Some(auto_run) = patch.auto_run {
                item.auto_run = auto_run;
            }
            if let Some(provider) = patch.preferred_provider {
                item.preferred_provider = provider;
            }
            if let Some(model) = patch.model {
                item.model = clean_opt_str(model.as_deref());
            }
            if let Some(effort) = patch.effort {
                item.effort = effort;
            }
            if let Some(schedule_kind) = patch.schedule_kind {
                item.schedule_kind = schedule_kind;
            }
            if let Some(cron_expr) = patch.cron_expr {
                item.cron_expr = clean_opt_str(cron_expr.as_deref());
            }
            if let Some(next_run_at) = patch.next_run_at {
                item.next_run_at = next_run_at;
            }
            if let Some(last_scheduled_at) = patch.last_scheduled_at {
                item.last_scheduled_at = last_scheduled_at;
            }
            if let Some(result_summary) = patch.result_summary {
                item.result_summary = clean_opt_str(result_summary.as_deref());
            }
            if let Some(result_payload) = patch.result_payload {
                item.result_payload = normalize_payload(result_payload);
            }
            if let Some(error_message) = patch.error_message {
                item.error_message = clean_opt_str(error_message.as_deref());
            }
            if let Some(conversation_id) = patch.conversation_id {
                item.conversation_id = clean_opt_str(conversation_id.as_deref());
            }

            item.updated_at = Utc::now();

            sqlx::query(
                "UPDATE todo_items SET workspace_id = ?, title = ?, description = ?, source = ?, event_payload_json = ?, status = ?, priority = ?, auto_run = ?, preferred_provider = ?, model = ?, effort = ?, schedule_kind = ?, cron_expr = ?, next_run_at = ?, last_scheduled_at = ?, result_summary = ?, result_payload_json = ?, error_message = ?, conversation_id = ?, updated_at = ? WHERE id = ?",
            )
            .bind(&item.workspace_id)
            .bind(&item.title)
            .bind(&item.description)
            .bind(&item.source)
            .bind(to_json_string(&item.event_payload)?)
            .bind(item.status.as_str())
            .bind(item.priority.as_str())
            .bind(i64::from(item.auto_run))
            .bind(item.preferred_provider.map(|p| p.as_str()))
            .bind(&item.model)
            .bind(item.effort.map(|e| e.as_str()))
            .bind(item.schedule_kind.map(|s| s.as_str()))
            .bind(&item.cron_expr)
            .bind(item.next_run_at.map(fmt_dt))
            .bind(item.last_scheduled_at.map(fmt_dt))
            .bind(&item.result_summary)
            .bind(to_json_string(&item.result_payload)?)
            .bind(&item.error_message)
            .bind(&item.conversation_id)
            .bind(fmt_dt(item.updated_at))
            .bind(todo_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            emit_todo_audit_tx(&mut conn, &mut events, &item, "todo.updated", actor_str, json!({})).await?;
            Ok(item)
        })
    }

    /// Deletes a [`TodoItem`] by ID and emits `todo.deleted`.
    pub async fn delete_todo(&self, todo_id: &str, actor: &str) -> LokiroResult<TodoItem> {
        let actor_str = if actor.trim().is_empty() { "human_director" } else { actor.trim() };

        in_tx!(self, conn, events, {
            let item = fetch_one_by(&mut *conn, "todo_items", "id", todo_id, "todo item", row_to_todo_item).await?;
            sqlx::query("DELETE FROM todo_items WHERE id = ?")
                .bind(todo_id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
            emit_todo_audit_tx(&mut conn, &mut events, &item, "todo.deleted", actor_str, json!({})).await?;
            Ok(item)
        })
    }

    /// Transitions a [`TodoItem`] to `queued` (optionally overriding execution provider/model/effort)
    /// and clears prior error state so it can be cleanly dispatched.
    pub async fn mark_todo_queued(
        &self,
        todo_id: &str,
        preferred_provider: Option<AgentProvider>,
        model: Option<&str>,
        effort: Option<ReasoningEffort>,
        actor: &str,
    ) -> LokiroResult<TodoItem> {
        let actor_str = if actor.trim().is_empty() { "human_director" } else { actor.trim() };

        in_tx!(self, conn, events, {
            let mut item = fetch_one_by(&mut *conn, "todo_items", "id", todo_id, "todo item", row_to_todo_item).await?;
            if item.status == TodoStatus::Running {
                return Err(LokiroError::Conflict(format!("todo '{todo_id}' is already running")));
            }
            if let Some(p) = preferred_provider {
                item.preferred_provider = Some(p);
            }
            if let Some(m) = clean_opt_str(model) {
                item.model = Some(m);
            }
            if let Some(e) = effort {
                item.effort = Some(e);
            }
            let now = Utc::now();
            item.status = TodoStatus::Queued;
            item.error_message = None;
            item.finished_at = None;
            item.updated_at = now;

            sqlx::query(
                "UPDATE todo_items SET status = 'queued', preferred_provider = ?, model = ?, effort = ?, error_message = NULL, finished_at = NULL, updated_at = ? WHERE id = ?",
            )
            .bind(item.preferred_provider.map(|p| p.as_str()))
            .bind(&item.model)
            .bind(item.effort.map(|e| e.as_str()))
            .bind(fmt_dt(now))
            .bind(todo_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            emit_todo_audit_tx(&mut conn, &mut events, &item, "todo.queued", actor_str, json!({})).await?;
            Ok(item)
        })
    }

    /// Marks a [`TodoItem`] as `running`, stamps `started_at`, and emits `todo.dispatched`.
    pub async fn mark_todo_running(
        &self,
        todo_id: &str,
        actor: &str,
        conversation_id: Option<&str>,
    ) -> LokiroResult<TodoItem> {
        let actor_str = if actor.trim().is_empty() { "todo-runner" } else { actor.trim() };
        let conv_opt = clean_opt_str(conversation_id);

        in_tx!(self, conn, events, {
            let mut item = fetch_one_by(&mut *conn, "todo_items", "id", todo_id, "todo item", row_to_todo_item).await?;
            if item.status == TodoStatus::Cancelled {
                return Err(LokiroError::Conflict(format!("todo '{todo_id}' was cancelled")));
            }
            let now = Utc::now();
            item.status = TodoStatus::Running;
            item.started_at = Some(now);
            item.finished_at = None;
            item.error_message = None;
            if let Some(ref cid) = conv_opt {
                item.conversation_id = Some(cid.clone());
            }
            item.updated_at = now;

            sqlx::query(
                "UPDATE todo_items SET status = 'running', started_at = ?, finished_at = NULL, error_message = NULL, conversation_id = COALESCE(?, conversation_id), updated_at = ? WHERE id = ?",
            )
            .bind(fmt_dt(now))
            .bind(&conv_opt)
            .bind(fmt_dt(now))
            .bind(todo_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            emit_todo_audit_tx(
                &mut conn,
                &mut events,
                &item,
                "todo.dispatched",
                actor_str,
                json!({ "conversation_id": item.conversation_id }),
            )
            .await?;
            Ok(item)
        })
    }

    /// Completes a [`TodoItem`] with `status = succeeded`, persisting `result_summary`,
    /// `result_payload`, `conversation_id`, and `finished_at`, and emits `todo.completed`.
    pub async fn complete_todo(
        &self,
        todo_id: &str,
        result_summary: &str,
        result_payload: Value,
        conversation_id: Option<&str>,
        actor: &str,
    ) -> LokiroResult<TodoItem> {
        let actor_str = if actor.trim().is_empty() { "todo-runner" } else { actor.trim() };
        let summary_opt = clean_opt_str(Some(result_summary));
        let payload_val = normalize_payload(result_payload);
        let conv_opt = clean_opt_str(conversation_id);

        in_tx!(self, conn, events, {
            let mut item = fetch_one_by(&mut *conn, "todo_items", "id", todo_id, "todo item", row_to_todo_item).await?;
            let now = Utc::now();
            item.status = TodoStatus::Succeeded;
            item.result_summary = summary_opt.clone();
            item.result_payload = payload_val.clone();
            item.error_message = None;
            if let Some(ref cid) = conv_opt {
                item.conversation_id = Some(cid.clone());
            }
            item.finished_at = Some(now);
            item.updated_at = now;

            sqlx::query(
                "UPDATE todo_items SET status = 'succeeded', result_summary = ?, result_payload_json = ?, error_message = NULL, conversation_id = COALESCE(?, conversation_id), finished_at = ?, updated_at = ? WHERE id = ?",
            )
            .bind(&item.result_summary)
            .bind(to_json_string(&item.result_payload)?)
            .bind(&conv_opt)
            .bind(fmt_dt(now))
            .bind(fmt_dt(now))
            .bind(todo_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            emit_todo_audit_tx(
                &mut conn,
                &mut events,
                &item,
                "todo.completed",
                actor_str,
                json!({ "result_summary": item.result_summary, "conversation_id": item.conversation_id }),
            )
            .await?;
            Ok(item)
        })
    }

    /// Marks a [`TodoItem`] as `failed`, persisting `error_message` and `finished_at`, and emits `todo.failed`.
    pub async fn fail_todo(
        &self,
        todo_id: &str,
        error_message: &str,
        conversation_id: Option<&str>,
        actor: &str,
    ) -> LokiroResult<TodoItem> {
        let actor_str = if actor.trim().is_empty() { "todo-runner" } else { actor.trim() };
        let err_msg = clean_opt_str(Some(error_message)).unwrap_or_else(|| "execution failed".to_string());
        let conv_opt = clean_opt_str(conversation_id);

        in_tx!(self, conn, events, {
            let mut item = fetch_one_by(&mut *conn, "todo_items", "id", todo_id, "todo item", row_to_todo_item).await?;
            let now = Utc::now();
            item.status = TodoStatus::Failed;
            item.error_message = Some(err_msg.clone());
            if let Some(ref cid) = conv_opt {
                item.conversation_id = Some(cid.clone());
            }
            item.finished_at = Some(now);
            item.updated_at = now;

            sqlx::query(
                "UPDATE todo_items SET status = 'failed', error_message = ?, conversation_id = COALESCE(?, conversation_id), finished_at = ?, updated_at = ? WHERE id = ?",
            )
            .bind(&item.error_message)
            .bind(&conv_opt)
            .bind(fmt_dt(now))
            .bind(fmt_dt(now))
            .bind(todo_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            emit_todo_audit_tx(
                &mut conn,
                &mut events,
                &item,
                "todo.failed",
                actor_str,
                json!({ "error_message": item.error_message, "conversation_id": item.conversation_id }),
            )
            .await?;
            Ok(item)
        })
    }

    /// Cancels a [`TodoItem`] (`status = cancelled`), stamps `finished_at`, and emits `todo.cancelled`.
    pub async fn cancel_todo(
        &self,
        todo_id: &str,
        reason: Option<&str>,
        actor: &str,
    ) -> LokiroResult<TodoItem> {
        let actor_str = if actor.trim().is_empty() { "human_director" } else { actor.trim() };
        let reason_opt = clean_opt_str(reason);

        in_tx!(self, conn, events, {
            let mut item = fetch_one_by(&mut *conn, "todo_items", "id", todo_id, "todo item", row_to_todo_item).await?;
            if item.status == TodoStatus::Succeeded {
                return Err(LokiroError::Conflict(format!("todo '{todo_id}' already succeeded and cannot be cancelled")));
            }
            if item.status == TodoStatus::Cancelled {
                return Ok(item);
            }
            let now = Utc::now();
            item.status = TodoStatus::Cancelled;
            if let Some(ref r) = reason_opt {
                item.error_message = Some(r.clone());
            }
            if item.finished_at.is_none() {
                item.finished_at = Some(now);
            }
            item.updated_at = now;

            sqlx::query(
                "UPDATE todo_items SET status = 'cancelled', error_message = COALESCE(?, error_message), finished_at = COALESCE(finished_at, ?), updated_at = ? WHERE id = ?",
            )
            .bind(&reason_opt)
            .bind(fmt_dt(now))
            .bind(fmt_dt(now))
            .bind(todo_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            emit_todo_audit_tx(
                &mut conn,
                &mut events,
                &item,
                "todo.cancelled",
                actor_str,
                json!({ "reason": reason_opt }),
            )
            .await?;
            Ok(item)
        })
    }
}

#[allow(dead_code)]
const fn _assert_todo_types(_p: Option<TodoPriority>, _s: Option<TodoScheduleKind>, _d: Option<DateTime<Utc>>) {}
