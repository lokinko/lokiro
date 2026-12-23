use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::sqlite::SqliteRow;

use lokiro_core::{AgentProvider, LokiroError, LokiroResult, TodoItem, TodoPriority, TodoStatus};

use super::Store;
use super::rows::{
    RowExt, clean_opt_str, emit_audit_tx, exec_strs, fetch_one_by, row_to_workspace, to_json_string,
};
use crate::db::{fmt_dt, map_sqlx_err};

/// Partial update patch for [`TodoItem`] records.
///
/// Nullable fields use double-`Option` (`Option<Option<T>>`) so callers can distinguish
/// between leaving a field unchanged (`None`), explicitly clearing it (`Some(None)`), or
/// setting a new value (`Some(Some(val))`).
#[derive(Debug, Clone, Default)]
pub struct TodoUpdatePatch {
    pub workspace_id: Option<Option<String>>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub source: Option<String>,
    pub status: Option<TodoStatus>,
    pub priority: Option<TodoPriority>,
    pub scheduled_at: Option<Option<DateTime<Utc>>>,
    pub cron_expr: Option<Option<String>>,
    pub preferred_provider: Option<Option<AgentProvider>>,
    pub result_summary: Option<Option<String>>,
    pub result_payload: Option<Value>,
    pub last_error: Option<Option<String>>,
    pub linked_task_id: Option<Option<String>>,
    pub linked_run_id: Option<Option<String>>,
    pub metadata: Option<Value>,
    pub executed_at: Option<Option<DateTime<Utc>>>,
    pub completed_at: Option<Option<DateTime<Utc>>>,
}

/// Query filter for listing To-Do items across or within workspaces.
#[derive(Debug, Clone, Default)]
pub struct TodoListFilter {
    pub workspace_id: Option<String>,
    pub unbound_only: bool,
    pub status: Option<TodoStatus>,
    pub priority: Option<TodoPriority>,
    pub q: Option<String>,
    pub limit: Option<usize>,
}

fn escape_sql_like_pattern(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('%');
    for ch in raw.to_lowercase().chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            other => out.push(other),
        }
    }
    out.push('%');
    out
}

fn row_to_todo(row: &SqliteRow) -> LokiroResult<TodoItem> {
    Ok(TodoItem {
        id: row.s("id"),
        workspace_id: clean_opt_str(row.os("workspace_id").as_deref()),
        title: row.s("title"),
        description: row.s("description"),
        source: row.s("source"),
        status: row.parsed("status")?,
        priority: row.parsed("priority")?,
        scheduled_at: row.odt("scheduled_at")?,
        cron_expr: clean_opt_str(row.os("cron_expr").as_deref()),
        preferred_provider: row.oparsed("preferred_provider")?,
        result_summary: clean_opt_str(row.os("result_summary").as_deref()),
        result_payload: row.json("result_payload_json")?,
        last_error: clean_opt_str(row.os("last_error").as_deref()),
        linked_task_id: clean_opt_str(row.os("linked_task_id").as_deref()),
        linked_run_id: clean_opt_str(row.os("linked_run_id").as_deref()),
        metadata: row.json("metadata_json")?,
        created_at: row.dt("created_at")?,
        updated_at: row.dt("updated_at")?,
        executed_at: row.odt("executed_at")?,
        completed_at: row.odt("completed_at")?,
    })
}

async fn emit_todo_workspace_bound_audits(
    conn: &mut sqlx::SqliteConnection,
    events: &mut Vec<lokiro_core::AuditEvent>,
    todo: &TodoItem,
    previous_workspace_id: Option<&str>,
) -> LokiroResult<()> {
    let payload = json!({
        "todo_id": todo.id,
        "title": todo.title,
        "previous_workspace_id": previous_workspace_id,
        "workspace_id": todo.workspace_id,
    });
    // `audit_events.workspace_id` is NOT NULL REFERENCES workspaces(id): never pass an empty workspace ID.
    if let Some(new_ws) = todo.workspace_id.as_deref().filter(|s| !s.is_empty()) {
        emit_audit_tx(
            conn,
            events,
            new_ws,
            todo.linked_run_id.as_deref(),
            todo.linked_task_id.as_deref(),
            None,
            "todo.workspace_bound",
            "human_director",
            payload.clone(),
        )
        .await?;
    }
    if let Some(old_ws) = previous_workspace_id
        .filter(|s| !s.is_empty() && todo.workspace_id.as_deref() != Some(*s))
    {
        emit_audit_tx(
            conn,
            events,
            old_ws,
            todo.linked_run_id.as_deref(),
            todo.linked_task_id.as_deref(),
            None,
            "todo.workspace_bound",
            "human_director",
            payload,
        )
        .await?;
    }
    Ok(())
}

impl Store {
    /// Persists a new [`TodoItem`]. Emits a `todo.created` audit event only when bound to a workspace.
    pub async fn create_todo(&self, mut item: TodoItem) -> LokiroResult<TodoItem> {
        let trimmed_title = item.title.trim();
        if trimmed_title.is_empty() {
            return Err(LokiroError::Validation(
                "todo title must not be empty".to_string(),
            ));
        }
        item.title = trimmed_title.to_string();
        item.source = clean_opt_str(Some(item.source.as_str()))
            .unwrap_or_else(|| "manual".to_string());
        item.workspace_id = clean_opt_str(item.workspace_id.as_deref());
        item.cron_expr = clean_opt_str(item.cron_expr.as_deref());
        item.result_summary = clean_opt_str(item.result_summary.as_deref());
        item.last_error = clean_opt_str(item.last_error.as_deref());
        item.linked_task_id = clean_opt_str(item.linked_task_id.as_deref());
        item.linked_run_id = clean_opt_str(item.linked_run_id.as_deref());

        in_tx!(self, conn, events, {
            if let Some(ref ws_id) = item.workspace_id {
                let _ = fetch_one_by(
                    &mut *conn,
                    "workspaces",
                    "id",
                    ws_id,
                    "workspace",
                    row_to_workspace,
                )
                .await?;
            }

            sqlx::query(
                "INSERT INTO todo_items ( \
                    id, workspace_id, title, description, source, status, priority, \
                    scheduled_at, cron_expr, preferred_provider, result_summary, result_payload_json, \
                    last_error, linked_task_id, linked_run_id, metadata_json, \
                    created_at, updated_at, executed_at, completed_at \
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&item.id)
            .bind(&item.workspace_id)
            .bind(&item.title)
            .bind(&item.description)
            .bind(&item.source)
            .bind(item.status.as_str())
            .bind(item.priority.as_str())
            .bind(item.scheduled_at.map(fmt_dt))
            .bind(&item.cron_expr)
            .bind(item.preferred_provider.map(|p| p.as_str()))
            .bind(&item.result_summary)
            .bind(to_json_string(&item.result_payload)?)
            .bind(&item.last_error)
            .bind(&item.linked_task_id)
            .bind(&item.linked_run_id)
            .bind(to_json_string(&item.metadata)?)
            .bind(fmt_dt(item.created_at))
            .bind(fmt_dt(item.updated_at))
            .bind(item.executed_at.map(fmt_dt))
            .bind(item.completed_at.map(fmt_dt))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            if let Some(ws_id) = item.workspace_id.as_deref().filter(|s| !s.is_empty()) {
                emit_audit_tx(
                    &mut conn,
                    &mut events,
                    ws_id,
                    item.linked_run_id.as_deref(),
                    item.linked_task_id.as_deref(),
                    None,
                    "todo.created",
                    "human_director",
                    json!({
                        "todo_id": item.id,
                        "title": item.title,
                        "status": item.status,
                        "priority": item.priority,
                        "source": item.source,
                        "workspace_id": ws_id,
                    }),
                )
                .await?;
            }

            Ok(item)
        })
    }

    /// Fetches a single [`TodoItem`] by ID.
    pub async fn get_todo(&self, todo_id: &str) -> LokiroResult<TodoItem> {
        fetch_one_by(&self.pool, "todo_items", "id", todo_id, "todo item", row_to_todo).await
    }

    /// Lists To-Do items matching `filter`, ordered by priority (`p0`..`p3`) then creation time.
    pub async fn list_todos(&self, filter: TodoListFilter) -> LokiroResult<Vec<TodoItem>> {
        let clean_ws_id = clean_opt_str(filter.workspace_id.as_deref());
        if filter.unbound_only && clean_ws_id.is_some() {
            return Err(LokiroError::Validation(
                "cannot filter todos by both workspace_id and unbound_only=true".to_string(),
            ));
        }
        if filter.limit == Some(0) {
            return Ok(Vec::new());
        }

        let mut sql = String::from("SELECT * FROM todo_items WHERE 1 = 1");
        let mut str_binds: Vec<String> = Vec::new();

        if filter.unbound_only {
            sql.push_str(" AND workspace_id IS NULL");
        } else if let Some(ws_id) = clean_ws_id {
            sql.push_str(" AND workspace_id = ?");
            str_binds.push(ws_id);
        }

        if let Some(status) = filter.status {
            sql.push_str(" AND status = ?");
            str_binds.push(status.as_str().to_string());
        }

        if let Some(priority) = filter.priority {
            sql.push_str(" AND priority = ?");
            str_binds.push(priority.as_str().to_string());
        }

        if let Some(query) = clean_opt_str(filter.q.as_deref()) {
            let pattern = escape_sql_like_pattern(&query);
            sql.push_str(
                " AND (LOWER(title) LIKE ? ESCAPE '\\' OR LOWER(description) LIKE ? ESCAPE '\\' OR LOWER(source) LIKE ? ESCAPE '\\')",
            );
            str_binds.push(pattern.clone());
            str_binds.push(pattern.clone());
            str_binds.push(pattern);
        }

        sql.push_str(" ORDER BY priority ASC, created_at ASC, id ASC");
        if filter.limit.is_some() {
            sql.push_str(" LIMIT ?");
        }

        let mut q = sqlx::query(&sql);
        for b in &str_binds {
            q = q.bind(b);
        }
        if let Some(limit) = filter.limit {
            q = q.bind(limit.min(i64::MAX as usize) as i64);
        }

        q.fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?
            .iter()
            .map(row_to_todo)
            .collect()
    }

    /// Lists To-Do items bound to a specific `workspace_id`.
    pub async fn list_workspace_todos(
        &self,
        workspace_id: &str,
        status: Option<TodoStatus>,
        limit: Option<usize>,
    ) -> LokiroResult<Vec<TodoItem>> {
        self.list_todos(TodoListFilter {
            workspace_id: Some(workspace_id.to_string()),
            unbound_only: false,
            status,
            priority: None,
            q: None,
            limit,
        })
        .await
    }

    /// Applies a partial [`TodoUpdatePatch`] to an existing [`TodoItem`].
    ///
    /// Emits `todo.workspace_bound` when workspace binding changes and `todo.updated` whenever
    /// either the target or original `workspace_id` is present (respecting `audit_events` FK).
    pub async fn update_todo(&self, todo_id: &str, patch: TodoUpdatePatch) -> LokiroResult<TodoItem> {
        let now = Utc::now();
        in_tx!(self, conn, events, {
            let mut todo =
                fetch_one_by(&mut *conn, "todo_items", "id", todo_id, "todo item", row_to_todo)
                    .await?;
            let old_workspace_id = todo.workspace_id.clone();
            let old_status = todo.status;
            let mut workspace_changed = false;

            if let Some(ws_opt) = patch.workspace_id {
                let next_ws = clean_opt_str(ws_opt.as_deref());
                if let Some(ref ws_id) = next_ws {
                    let _ = fetch_one_by(
                        &mut *conn,
                        "workspaces",
                        "id",
                        ws_id,
                        "workspace",
                        row_to_workspace,
                    )
                    .await?;
                }
                if todo.workspace_id != next_ws {
                    workspace_changed = true;
                }
                todo.workspace_id = next_ws;
            }
            if let Some(raw_title) = patch.title {
                let trimmed = raw_title.trim();
                if trimmed.is_empty() {
                    return Err(LokiroError::Validation(
                        "todo title must not be empty".to_string(),
                    ));
                }
                todo.title = trimmed.to_string();
            }
            if let Some(desc) = patch.description {
                todo.description = desc;
            }
            if let Some(raw_source) = patch.source {
                let trimmed = raw_source.trim();
                if trimmed.is_empty() {
                    return Err(LokiroError::Validation(
                        "todo source must not be empty".to_string(),
                    ));
                }
                todo.source = trimmed.to_string();
            }
            if let Some(next_status) = patch.status {
                todo.status = next_status;
                if next_status == TodoStatus::Running
                    && patch.executed_at.is_none()
                    && todo.executed_at.is_none()
                {
                    todo.executed_at = Some(now);
                }
                if next_status.is_terminal()
                    && patch.completed_at.is_none()
                    && todo.completed_at.is_none()
                {
                    todo.completed_at = Some(now);
                }
            }
            if let Some(priority) = patch.priority {
                todo.priority = priority;
            }
            if let Some(scheduled_opt) = patch.scheduled_at {
                todo.scheduled_at = scheduled_opt;
            }
            if let Some(cron_opt) = patch.cron_expr {
                todo.cron_expr = clean_opt_str(cron_opt.as_deref());
            }
            if let Some(provider_opt) = patch.preferred_provider {
                todo.preferred_provider = provider_opt;
            }
            if let Some(summary_opt) = patch.result_summary {
                todo.result_summary = clean_opt_str(summary_opt.as_deref());
            }
            if let Some(payload) = patch.result_payload {
                todo.result_payload = payload;
            }
            if let Some(err_opt) = patch.last_error {
                todo.last_error = clean_opt_str(err_opt.as_deref());
            }
            if let Some(task_opt) = patch.linked_task_id {
                todo.linked_task_id = clean_opt_str(task_opt.as_deref());
            }
            if let Some(run_opt) = patch.linked_run_id {
                todo.linked_run_id = clean_opt_str(run_opt.as_deref());
            }
            if let Some(metadata) = patch.metadata {
                todo.metadata = metadata;
            }
            if let Some(exec_opt) = patch.executed_at {
                todo.executed_at = exec_opt;
            }
            if let Some(comp_opt) = patch.completed_at {
                todo.completed_at = comp_opt;
            }

            todo.updated_at = now;

            sqlx::query(
                "UPDATE todo_items SET \
                    workspace_id = ?, title = ?, description = ?, source = ?, status = ?, priority = ?, \
                    scheduled_at = ?, cron_expr = ?, preferred_provider = ?, result_summary = ?, \
                    result_payload_json = ?, last_error = ?, linked_task_id = ?, linked_run_id = ?, \
                    metadata_json = ?, updated_at = ?, executed_at = ?, completed_at = ? \
                WHERE id = ?",
            )
            .bind(&todo.workspace_id)
            .bind(&todo.title)
            .bind(&todo.description)
            .bind(&todo.source)
            .bind(todo.status.as_str())
            .bind(todo.priority.as_str())
            .bind(todo.scheduled_at.map(fmt_dt))
            .bind(&todo.cron_expr)
            .bind(todo.preferred_provider.map(|p| p.as_str()))
            .bind(&todo.result_summary)
            .bind(to_json_string(&todo.result_payload)?)
            .bind(&todo.last_error)
            .bind(&todo.linked_task_id)
            .bind(&todo.linked_run_id)
            .bind(to_json_string(&todo.metadata)?)
            .bind(fmt_dt(todo.updated_at))
            .bind(todo.executed_at.map(fmt_dt))
            .bind(todo.completed_at.map(fmt_dt))
            .bind(&todo.id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            if workspace_changed {
                emit_todo_workspace_bound_audits(
                    &mut conn,
                    &mut events,
                    &todo,
                    old_workspace_id.as_deref(),
                )
                .await?;
            }

            let audit_ws_id = todo
                .workspace_id
                .as_deref()
                .or(old_workspace_id.as_deref())
                .filter(|s| !s.is_empty());
            if let Some(ws_id) = audit_ws_id {
                emit_audit_tx(
                    &mut conn,
                    &mut events,
                    ws_id,
                    todo.linked_run_id.as_deref(),
                    todo.linked_task_id.as_deref(),
                    None,
                    "todo.updated",
                    "human_director",
                    json!({
                        "todo_id": todo.id,
                        "title": todo.title,
                        "status": todo.status,
                        "previous_status": old_status,
                        "priority": todo.priority,
                        "workspace_id": todo.workspace_id,
                        "previous_workspace_id": old_workspace_id,
                    }),
                )
                .await?;
            }

            Ok(todo)
        })
    }

    /// Binds, rebinds, or unbinds (`workspace_id = None`) a [`TodoItem`] to/from a workspace.
    pub async fn bind_todo_workspace(
        &self,
        todo_id: &str,
        workspace_id: Option<&str>,
    ) -> LokiroResult<TodoItem> {
        let clean_target = clean_opt_str(workspace_id);
        let now = Utc::now();
        in_tx!(self, conn, events, {
            let mut todo =
                fetch_one_by(&mut *conn, "todo_items", "id", todo_id, "todo item", row_to_todo)
                    .await?;
            if let Some(ref ws_id) = clean_target {
                let _ = fetch_one_by(
                    &mut *conn,
                    "workspaces",
                    "id",
                    ws_id,
                    "workspace",
                    row_to_workspace,
                )
                .await?;
            }
            let old_workspace_id = todo.workspace_id.clone();
            todo.workspace_id = clean_target;
            todo.updated_at = now;

            sqlx::query("UPDATE todo_items SET workspace_id = ?, updated_at = ? WHERE id = ?")
                .bind(&todo.workspace_id)
                .bind(fmt_dt(todo.updated_at))
                .bind(&todo.id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;

            emit_todo_workspace_bound_audits(
                &mut conn,
                &mut events,
                &todo,
                old_workspace_id.as_deref(),
            )
            .await?;

            Ok(todo)
        })
    }

    /// Deletes a [`TodoItem`] by ID. Emits `todo.deleted` only when the item was bound to a workspace.
    pub async fn delete_todo(&self, todo_id: &str) -> LokiroResult<TodoItem> {
        in_tx!(self, conn, events, {
            let todo =
                fetch_one_by(&mut *conn, "todo_items", "id", todo_id, "todo item", row_to_todo)
                    .await?;
            exec_strs(&mut *conn, "DELETE FROM todo_items WHERE id = ?", &[todo_id]).await?;

            if let Some(ws_id) = todo.workspace_id.as_deref().filter(|s| !s.is_empty()) {
                emit_audit_tx(
                    &mut conn,
                    &mut events,
                    ws_id,
                    todo.linked_run_id.as_deref(),
                    todo.linked_task_id.as_deref(),
                    None,
                    "todo.deleted",
                    "human_director",
                    json!({
                        "todo_id": todo.id,
                        "title": todo.title,
                        "workspace_id": ws_id,
                    }),
                )
                .await?;
            }

            Ok(todo)
        })
    }
}
