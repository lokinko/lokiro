use std::collections::{BTreeSet, HashMap, HashSet};
use std::str::FromStr;

use chrono::{Duration as ChronoDuration, Utc};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};
use uuid::Uuid;

use lokiro_core::{
    AgentProvider, AgentStatus, ApprovalKind, ApprovalPolicy, ApprovalRequest, ApprovalStatus, AuditEvent, CompiledPlan, DiscussionChannel, EdgeKind, ExecutionMode, FileLease, IsolationMode, LokiroError,
    LokiroResult, MAX_CHILDREN_PER_PARENT, PRIORITY_LEVEL_METADATA_KEY, PriorityLevel, RunMode, RunStatus, RunStep, TaskAuthorType, TaskEdge, TaskNode, TaskStatus, WorkflowRun, compiler::{normalize_scope_pattern, scopes_overlap},
};

use super::rows::{
    RowExt, collect_cascade_delete_task_ids, insert_approval_tx, insert_audit_tx, resolve_active_run_for_task_tx, row_to_agent, row_to_edge, row_to_lease,
    row_to_pending_worktree_merge, row_to_run, row_to_run_step, row_to_task, to_json_string, unlock_ready_downstream_tx, validate_parent_for_child_tx,
};
use super::{ ClaimedTaskResult, CreateSubtaskInput, CreateSubtaskResult, DeleteTaskOutcome, HandoffResult, StartRunOptions, StartRunResult, Store, TaskUpdatePatch };
use crate::db::{fmt_dt, map_sqlx_err};

const SQLITE_IN_CHUNK_SIZE: usize = 400;

async fn load_task_statuses_by_ids_tx(
    conn: &mut SqliteConnection, workspace_id: Option<&str>, task_ids: &[String],
) -> LokiroResult<HashMap<String, String>> {
    let mut out = HashMap::with_capacity(task_ids.len());
    if task_ids.is_empty() { return Ok(out); }

    let mut unique_ids: Vec<&str> = Vec::with_capacity(task_ids.len());
    let mut seen: HashSet<&str> = HashSet::with_capacity(task_ids.len());
    for tid in task_ids {
        if seen.insert(tid.as_str()) { unique_ids.push(tid.as_str()); }
    }

    for chunk in unique_ids.chunks(SQLITE_IN_CHUNK_SIZE) {
        let placeholders = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(", ");
        let sql = if workspace_id.is_some() {
            format!("SELECT id, status FROM tasks WHERE workspace_id = ? AND id IN ({placeholders})")
        } else {
            format!("SELECT id, status FROM tasks WHERE id IN ({placeholders})")
        };
        let mut q = sqlx::query(&sql);
        if let Some(ws) = workspace_id { q = q.bind(ws); }
        for tid in chunk { q = q.bind(*tid); }
        for row in q.fetch_all(&mut *conn).await.map_err(map_sqlx_err)? {
            out.insert(row.s("id"), row.s("status"));
        }
    }
    Ok(out)
}

async fn load_tasks_with_pending_completion_approval_tx(
    conn: &mut SqliteConnection, task_ids: &[String],
) -> LokiroResult<HashSet<String>> {
    let mut out = HashSet::new();
    if task_ids.is_empty() { return Ok(out); }

    let mut unique_ids: Vec<&str> = Vec::with_capacity(task_ids.len());
    let mut seen: HashSet<&str> = HashSet::with_capacity(task_ids.len());
    for tid in task_ids {
        if seen.insert(tid.as_str()) { unique_ids.push(tid.as_str()); }
    }

    for chunk in unique_ids.chunks(SQLITE_IN_CHUNK_SIZE) {
        let placeholders = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(", ");
        let sql = format!(
            "SELECT DISTINCT task_id FROM approvals WHERE task_id IN ({placeholders}) AND kind = 'task_completion' AND status = 'pending'"
        );
        let mut q = sqlx::query_scalar::<_, Option<String>>(&sql);
        for tid in chunk { q = q.bind(*tid); }
        for tid in q.fetch_all(&mut *conn).await.map_err(map_sqlx_err)?.into_iter().flatten() {
            out.insert(tid);
        }
    }
    Ok(out)
}

async fn insert_task_tx(conn: &mut SqliteConnection, task: &TaskNode) -> LokiroResult<()> {
    sqlx::query(
        "INSERT INTO tasks ( id, workspace_id, title, description, status, priority, isolation_mode, approval_policy, discovery_policy_json, write_scope_json, read_scope_json, context_doc_ids_json, assigned_agent_id, preferred_provider, created_by_type, created_by_id, parent_task_id, kanban_column, position_x, position_y, version, metadata_json, created_at, updated_at ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    ).bind(&task.id).bind(&task.workspace_id).bind(&task.title).bind(&task.description).bind(task.status.as_str()).bind(task.priority).bind(task.isolation_mode.as_str()).bind(task.approval_policy.as_str()).bind(to_json_string(&task.discovery_policy)?).bind(to_json_string(&task.write_scope)?).bind(to_json_string(&task.read_scope)?).bind(to_json_string(&task.context_doc_ids)?).bind(&task.assigned_agent_id).bind(task.preferred_provider.map(|p| p.as_str())).bind(task.created_by_type.as_str()).bind(&task.created_by_id).bind(&task.parent_task_id).bind(&task.kanban_column).bind(task.position_x).bind(task.position_y).bind(task.version).bind(to_json_string(&task.metadata)?).bind(fmt_dt(task.created_at)).bind(fmt_dt(task.updated_at)).execute(conn).await.map_err(map_sqlx_err)?;
    Ok(())
}

async fn insert_run_step_tx(conn: &mut SqliteConnection, step: &RunStep) -> LokiroResult<()> {
    sqlx::query(
        "INSERT INTO run_steps (id, run_id, task_id, agent_id, status, worktree_path, diff_summary, handoff_summary, error_message, started_at, finished_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    ).bind(&step.id).bind(&step.run_id).bind(&step.task_id).bind(&step.agent_id).bind(step.status.as_str()).bind(&step.worktree_path).bind(&step.diff_summary).bind(&step.handoff_summary).bind(&step.error_message).bind(step.started_at.map(fmt_dt)).bind(step.finished_at.map(fmt_dt)).execute(conn).await.map_err(map_sqlx_err)?;
    Ok(())
}

async fn insert_run_channels_tx(
    conn: &mut SqliteConnection, workspace_id: &str, run_id: &str, plan: &CompiledPlan, now: chrono::DateTime<Utc>, upsert: bool,
) -> LokiroResult<Vec<DiscussionChannel>> {
    let mut channels = Vec::with_capacity(plan.channels.len());
    let sql = if upsert {
        "INSERT INTO discussion_channels (id, workspace_id, run_id, name, topic, participant_task_ids_json, message_budget, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (workspace_id, run_id, name) DO UPDATE SET topic = excluded.topic, participant_task_ids_json = excluded.participant_task_ids_json, message_budget = excluded.message_budget"
    } else { "INSERT INTO discussion_channels (id, workspace_id, run_id, name, topic, participant_task_ids_json, message_budget, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)" };

    for spec in &plan.channels {
        let ch = DiscussionChannel {
            id: Uuid::new_v4().to_string(), workspace_id: workspace_id.to_string(), run_id: Some(run_id.to_string()), name: spec.name.clone(), topic: spec.topic.clone(),
            participant_task_ids: spec.participant_task_ids.clone(), message_budget: spec.message_budget, created_at: now,
        };
        sqlx::query(sql).bind(&ch.id).bind(&ch.workspace_id).bind(&ch.run_id).bind(&ch.name).bind(&ch.topic).bind(to_json_string(&ch.participant_task_ids)?).bind(i64::from(ch.message_budget)).bind(fmt_dt(ch.created_at)).execute(&mut *conn).await.map_err(map_sqlx_err)?;
        channels.push(ch);
    }
    Ok(channels)
}

async fn load_task_tx(conn: &mut SqliteConnection, task_id: &str, workspace_id: Option<&str>) -> LokiroResult<TaskNode> {
    let row = match workspace_id {
        Some(ws) => sqlx::query("SELECT * FROM tasks WHERE id = ? AND workspace_id = ?").bind(task_id).bind(ws).fetch_optional(conn).await.map_err(map_sqlx_err)?,
        None => sqlx::query("SELECT * FROM tasks WHERE id = ?").bind(task_id).fetch_optional(conn).await.map_err(map_sqlx_err)?,
    }.ok_or_else(|| LokiroError::NotFound(format!("task '{task_id}'")))?;
    row_to_task(&row)
}

async fn load_run_tx(conn: &mut SqliteConnection, run_id: &str) -> LokiroResult<WorkflowRun> {
    let row = sqlx::query("SELECT * FROM workflow_runs WHERE id = ?").bind(run_id).fetch_optional(conn).await.map_err(map_sqlx_err)?.ok_or_else(|| LokiroError::NotFound(format!("workflow run '{run_id}'")))?;
    row_to_run(&row)
}

async fn release_task_leases_and_agent_tx(conn: &mut SqliteConnection, task_id: &str, now_str: &str) -> LokiroResult<()> {
    sqlx::query("UPDATE file_leases SET released_at = ? WHERE task_id = ? AND released_at IS NULL").bind(now_str).bind(task_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
    sqlx::query(
        "UPDATE agents SET status = 'idle', current_task_id = NULL, last_heartbeat_at = ? WHERE current_task_id = ?",
    ).bind(now_str).bind(task_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
    Ok(())
}

async fn expand_blocked_by_decomposing_tx(
    conn: &mut SqliteConnection, workspace_id: &str, decomposing_task_ids: &HashSet<String>,
) -> LokiroResult<HashSet<String>> {
    let mut blocked = decomposing_task_ids.clone();
    if blocked.is_empty() { return Ok(blocked); }

    let mut parents_by_child: HashMap<String, Vec<String>> = HashMap::new();
    let mut agent_children_by_parent: HashMap<String, Vec<String>> = HashMap::new();
    for row in sqlx::query(
        "SELECT id, parent_task_id, created_by_type FROM tasks WHERE workspace_id = ? AND parent_task_id IS NOT NULL",
    ).bind(workspace_id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?
    {
        let cid = row.s("id");
        if let Some(pid) = row.os("parent_task_id") {
            parents_by_child.entry(cid.clone()).or_default().push(pid.clone());
            if row.s("created_by_type") == "agent" { agent_children_by_parent.entry(pid).or_default().push(cid); }
        }
    }
    for row in sqlx::query("SELECT from_task_id, to_task_id FROM task_edges WHERE workspace_id = ?").bind(workspace_id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?
    { parents_by_child.entry(row.s("to_task_id")).or_default().push(row.s("from_task_id")); }

    let mut queue: Vec<String> = blocked.iter().cloned().collect();
    while let Some(cid) = queue.pop() {
        if let Some(pids) = parents_by_child.get(&cid) {
            for pid in pids { if blocked.insert(pid.clone()) { queue.push(pid.clone()); } }
        }
    }
    for dec_id in decomposing_task_ids {
        if let Some(children) = agent_children_by_parent.get(dec_id) { for cid in children { blocked.insert(cid.clone()); } }
    }
    Ok(blocked)
}

async fn transition_run_status_tx(conn: &mut SqliteConnection, run: &WorkflowRun, status: RunStatus, reason: Option<&str>, events: &mut Vec<AuditEvent>) -> LokiroResult<WorkflowRun> {
    let (event_type, mut payload) = match status {
        RunStatus::WaitingApproval => ("run.waiting_approval", json!({ "status": RunStatus::WaitingApproval })), _ => ("run.resumed", json!({ "status": RunStatus::Running })),
    };
    if let Some(r) = reason { payload["reason"] = json!(r); }

    sqlx::query("UPDATE workflow_runs SET status = ? WHERE id = ?").bind(status.as_str()).bind(&run.id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

    events.push(insert_audit_tx(&mut *conn, &run.workspace_id, Some(&run.id), None, None, event_type, "system", payload).await?);
    load_run_tx(&mut *conn, &run.id).await
}

impl Store {
    // -------------------------------------------------------------------------
    // Tasks & Edges CRUD
    // -------------------------------------------------------------------------

    pub async fn create_task(&self, task: TaskNode) -> LokiroResult<TaskNode> {
        in_tx!(self, conn, events, {
            if let Some(ref pid) = task.parent_task_id {
                let _ = validate_parent_for_child_tx(&mut conn, &task.workspace_id, pid, task.created_by_type, &task.id).await?;
            }
            insert_task_tx(&mut conn, &task).await?;
            events.push(
                insert_audit_tx(
                    &mut conn, &task.workspace_id, None, Some(&task.id), None, "task.created", &task.created_by_id, json!({ "title": task.title, "status": task.status, "created_by_type": task.created_by_type, "parent_task_id": task.parent_task_id }),
                ).await?,
            );
            Ok(task)
        })
    }

    pub async fn create_subtask(&self, input: CreateSubtaskInput) -> LokiroResult<CreateSubtaskResult> {
        if input.title.trim().is_empty() { return Err(LokiroError::Validation("subtask title must not be empty".into())); }
        let now = Utc::now();
        in_tx!(self, conn, events, {
            let child_id = Uuid::new_v4().to_string();
            let (parent, existing_count) = validate_parent_for_child_tx(&mut conn, &input.workspace_id, &input.parent_task_id, input.created_by_type, &child_id).await?;

            let author_id = if input.created_by_id.trim().is_empty() {
                if input.created_by_type == TaskAuthorType::Human { "human_director".to_string() } else { "agent_worker".to_string() }
            } else { input.created_by_id.trim().to_string() };

            let write_scope = if input.write_scope.is_empty() { parent.write_scope.clone() } else { input.write_scope };
            let read_scope = if input.read_scope.is_empty() { parent.read_scope.clone() } else { input.read_scope };

            let mut merged_meta = match input.metadata { Some(Value::Object(map)) => map, _ => serde_json::Map::new() };
            for key in [
                "model", "effort", "connector_profile_id", "runtime_hint", "shared_conversation",
                "shared_conversation_mode", "subagent_assist", "subagent_max_parallel",
                "subagent_allow_write", "subagent_model", "subagent_policy", "decomposition_summary",
            ] {
                if !merged_meta.contains_key(key)
                    && let Some(val) = parent.metadata.get(key)
                { merged_meta.insert(key.to_string(), val.clone()); }
            }
            if let Some(conv_val) = parent.metadata.get("shared_conversation_id").or_else(|| parent.metadata.get("decomposition_conversation_id"))
            {
                merged_meta.entry("parent_conversation_id").or_insert_with(|| conv_val.clone());
                merged_meta.entry("shared_conversation_id").or_insert_with(|| conv_val.clone());
            }
            merged_meta.entry("inherited_parent_title").or_insert_with(|| Value::String(parent.title.clone()));
            if !parent.description.trim().is_empty() {
                merged_meta.entry("inherited_parent_description").or_insert_with(|| Value::String(parent.description.clone()));
            }
            if input.created_by_type == TaskAuthorType::Agent {
                merged_meta.entry("shared_context_group").or_insert_with(|| Value::String(parent.id.clone()));
            }

            let resolved_isolation = match input.isolation_mode {
                Some(IsolationMode::ReadOnly) => IsolationMode::ReadOnly, Some(IsolationMode::GitWorktree) => IsolationMode::GitWorktree,
                Some(IsolationMode::SharedLock) => { if input.created_by_type == TaskAuthorType::Agent { IsolationMode::GitWorktree } else { IsolationMode::SharedLock } }
                None => { if parent.isolation_mode == IsolationMode::ReadOnly { IsolationMode::ReadOnly } else { IsolationMode::GitWorktree } }
            };

            let resolved_priority = input.priority.unwrap_or(parent.priority);
            if input.priority.is_none()
                && !merged_meta.contains_key(PRIORITY_LEVEL_METADATA_KEY)
                && let Some(parent_level) = parent.metadata.get(PRIORITY_LEVEL_METADATA_KEY)
            {
                merged_meta.insert(PRIORITY_LEVEL_METADATA_KEY.to_string(), parent_level.clone());
            } else if merged_meta.contains_key(PRIORITY_LEVEL_METADATA_KEY) {
                merged_meta.insert(
                    PRIORITY_LEVEL_METADATA_KEY.to_string(),
                    Value::String(PriorityLevel::from_weight(resolved_priority).as_str().to_string()),
                );
            }

            let task = TaskNode {
                id: child_id, workspace_id: input.workspace_id.clone(), title: input.title.trim().to_string(), description: input.description, status: TaskStatus::Ready,
                priority: resolved_priority, isolation_mode: resolved_isolation,
                approval_policy: input.approval_policy.unwrap_or_else(|| { if input.created_by_type == TaskAuthorType::Human { ApprovalPolicy::None } else { ApprovalPolicy::OnComplete } }),
                discovery_policy: parent.discovery_policy.clone(), write_scope, read_scope, context_doc_ids: parent.context_doc_ids.clone(), assigned_agent_id: None,
                preferred_provider: input.preferred_provider.or(parent.preferred_provider), created_by_type: input.created_by_type, created_by_id: author_id.clone(),
                parent_task_id: Some(parent.id.clone()), kanban_column: "ready".to_string(), position_x: parent.position_x + ((existing_count as f64) - 1.0) * 260.0,
                position_y: parent.position_y + 180.0, version: 1, metadata: Value::Object(merged_meta), created_at: now, updated_at: now,
            };
            insert_task_tx(&mut conn, &task).await?;

            let edge = TaskEdge {
                id: Uuid::new_v4().to_string(), workspace_id: input.workspace_id, from_task_id: parent.id.clone(), to_task_id: task.id.clone(), kind: input.edge_kind.unwrap_or(EdgeKind::HardDependency), condition: None, created_at: now,
            };
            sqlx::query(
                "INSERT INTO task_edges (id, workspace_id, from_task_id, to_task_id, kind, condition, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
            ).bind(&edge.id).bind(&edge.workspace_id).bind(&edge.from_task_id).bind(&edge.to_task_id).bind(edge.kind.as_str()).bind(&edge.condition).bind(fmt_dt(edge.created_at)).execute(&mut *conn)
            .await.map_err(map_sqlx_err)?;

            let actor = if task.created_by_type == TaskAuthorType::Agent { format!("agent:{author_id}") } else { author_id.clone() };
            events.push(
                insert_audit_tx(
                    &mut conn, &task.workspace_id, None, Some(&task.id), (task.created_by_type == TaskAuthorType::Agent).then_some(author_id.as_str()), "task.subtask_created",
                    &actor, json!({ "parent_task_id": parent.id, "title": task.title, "created_by_type": task.created_by_type, "created_by_id": task.created_by_id }),
                ).await?,
            );

            Ok(CreateSubtaskResult { task, edge, remaining_child_slots: MAX_CHILDREN_PER_PARENT.saturating_sub(existing_count + 1) })
        })
    }

    pub async fn count_task_children(&self, workspace_id: &str, parent_task_id: &str) -> LokiroResult<usize> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(DISTINCT id) FROM tasks WHERE workspace_id = ? AND status <> 'cancelled' AND (parent_task_id = ? OR id IN (SELECT to_task_id FROM task_edges WHERE workspace_id = ? AND from_task_id = ?))",
        ).bind(workspace_id).bind(parent_task_id).bind(workspace_id).bind(parent_task_id).fetch_one(&self.pool).await.map_err(map_sqlx_err)?;
        Ok(count.max(0) as usize)
    }

    pub async fn get_task(&self, task_id: &str) -> LokiroResult<TaskNode> {
        let row = sqlx::query("SELECT * FROM tasks WHERE id = ?").bind(task_id).fetch_optional(&self.pool).await.map_err(map_sqlx_err)?.ok_or_else(|| LokiroError::NotFound(format!("task '{task_id}'")))?;
        row_to_task(&row)
    }

    pub async fn list_tasks(&self, workspace_id: &str, status: Option<TaskStatus>) -> LokiroResult<Vec<TaskNode>> {
        let rows = if let Some(st) = status {
            sqlx::query(
                "SELECT * FROM tasks WHERE workspace_id = ? AND status = ? ORDER BY priority DESC, created_at ASC",
            ).bind(workspace_id).bind(st.as_str()).fetch_all(&self.pool).await.map_err(map_sqlx_err)?
        } else { sqlx::query("SELECT * FROM tasks WHERE workspace_id = ? ORDER BY priority DESC, created_at ASC").bind(workspace_id).fetch_all(&self.pool).await.map_err(map_sqlx_err)? };
        rows.iter().map(row_to_task).collect()
    }

    pub async fn list_all_workspace_tasks(&self) -> LokiroResult<Vec<TaskNode>> {
        let rows = sqlx::query(
            "SELECT * FROM tasks ORDER BY workspace_id ASC, priority DESC, updated_at DESC, created_at ASC",
        ).fetch_all(&self.pool).await.map_err(map_sqlx_err)?;
        rows.iter().map(row_to_task).collect()
    }

    pub async fn update_task(&self, task_id: &str, patch: TaskUpdatePatch) -> LokiroResult<TaskNode> {
        let (task, affected_runs) = in_tx!(self, conn, events, {
            let mut task = load_task_tx(&mut conn, task_id, None).await?;
            if let Some(exp) = patch.expected_version
                && task.version != exp
            { return Err(LokiroError::Conflict(format!("task '{task_id}' version mismatch: expected {exp}, current {}", task.version))); }

            let old_status = task.status;
            let status_patched = patch.status.is_some();
            let assigned_patched = patch.assigned_agent_id.is_some();

            if let Some(v) = patch.title { task.title = v; }
            if let Some(v) = patch.description { task.description = v; }
            if let Some(v) = patch.status { task.status = v; }
            if let Some(v) = patch.priority { task.priority = v; }
            if let Some(v) = patch.isolation_mode { task.isolation_mode = v; }
            if let Some(v) = patch.approval_policy { task.approval_policy = v; }
            if let Some(v) = patch.discovery_policy { task.discovery_policy = v; }
            if let Some(v) = patch.write_scope { task.write_scope = v; }
            if let Some(v) = patch.read_scope { task.read_scope = v; }
            if let Some(v) = patch.context_doc_ids { task.context_doc_ids = v; }
            if let Some(v) = patch.assigned_agent_id { task.assigned_agent_id = v; }
            if let Some(v) = patch.preferred_provider { task.preferred_provider = v; }
            if let Some(v) = patch.kanban_column { task.kanban_column = v; } else if status_patched { task.kanban_column = task.status.as_str().to_string(); }
            if let Some(v) = patch.position_x { task.position_x = v; }
            if let Some(v) = patch.position_y { task.position_y = v; }
            if let Some(v) = patch.metadata { task.metadata = v; }
            if let Some(v) = patch.priority
                && let Some(obj) = task.metadata.as_object_mut()
                && obj.contains_key(PRIORITY_LEVEL_METADATA_KEY)
            {
                obj.insert(
                    PRIORITY_LEVEL_METADATA_KEY.to_string(),
                    Value::String(PriorityLevel::from_weight(v).as_str().to_string()),
                );
            }

            let status_changed = task.status != old_status;
            if status_changed
                && !assigned_patched
                && matches!(task.status, TaskStatus::Backlog | TaskStatus::Ready | TaskStatus::Blocked | TaskStatus::Cancelled)
            { task.assigned_agent_id = None; }

            let old_version = task.version;
            task.version += 1;
            let now = Utc::now();
            task.updated_at = now;

            let upd = sqlx::query(
                "UPDATE tasks SET title = ?, description = ?, status = ?, priority = ?, isolation_mode = ?, approval_policy = ?, discovery_policy_json = ?, write_scope_json = ?, read_scope_json = ?, context_doc_ids_json = ?, assigned_agent_id = ?, preferred_provider = ?, kanban_column = ?, position_x = ?, position_y = ?, version = ?, metadata_json = ?, updated_at = ? WHERE id = ? AND version = ?",
            ).bind(&task.title).bind(&task.description).bind(task.status.as_str()).bind(task.priority).bind(task.isolation_mode.as_str()).bind(task.approval_policy.as_str()).bind(to_json_string(&task.discovery_policy)?).bind(to_json_string(&task.write_scope)?).bind(to_json_string(&task.read_scope)?).bind(to_json_string(&task.context_doc_ids)?).bind(&task.assigned_agent_id).bind(task.preferred_provider.map(|p| p.as_str())).bind(&task.kanban_column).bind(task.position_x).bind(task.position_y).bind(task.version).bind(to_json_string(&task.metadata)?).bind(fmt_dt(task.updated_at)).bind(&task.id).bind(old_version).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            if upd.rows_affected() == 0 { return Err(LokiroError::Conflict(format!("concurrent modification on task '{task_id}'"))); }

            let mut affected_active_runs = Vec::new();
            if status_changed {
                let now_str = fmt_dt(now);
                let note = format!("superseded by manual task status change to '{}'", task.status.as_str());

                if !matches!(task.status, TaskStatus::Claimed | TaskStatus::Running) {
                    release_task_leases_and_agent_tx(&mut conn, &task.id, &now_str).await?;
                    sqlx::query(
                        "UPDATE runtime_jobs SET status = 'cancelled', last_error = COALESCE(last_error, ?), updated_at = ?, finished_at = COALESCE(finished_at, ?) WHERE task_id = ? AND status IN ('pending', 'running')",
                    ).bind(&note).bind(&now_str).bind(&now_str).bind(&task.id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                }

                if task.status != TaskStatus::InReview {
                    let sql = if matches!(task.status, TaskStatus::Done | TaskStatus::Cancelled) {
                        "UPDATE approvals SET status = 'expired', decided_by = 'system', decision_note = ?, decided_at = ? WHERE task_id = ? AND kind IN ('task_completion', 'task_execution', 'command_execution', 'file_conflict_override') AND status = 'pending'"
                    } else { "UPDATE approvals SET status = 'expired', decided_by = 'system', decision_note = ?, decided_at = ? WHERE task_id = ? AND kind = 'task_completion' AND status = 'pending'" };
                    sqlx::query(sql).bind(&note).bind(&now_str).bind(&task.id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                }

                let active_run_rows = sqlx::query(
                    "SELECT rs.run_id, wr.status AS run_status FROM run_steps rs INNER JOIN workflow_runs wr ON wr.id = rs.run_id WHERE rs.task_id = ? AND wr.status IN ('running', 'waiting_approval', 'paused')",
                ).bind(&task.id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?;

                for rrow in &active_run_rows {
                    let rid = rrow.s("run_id");
                    let rstatus = rrow.s("run_status");
                    match task.status {
                        TaskStatus::Backlog | TaskStatus::Ready | TaskStatus::Blocked => {
                            sqlx::query(
                                "UPDATE run_steps SET status = ?, agent_id = NULL, started_at = NULL, finished_at = NULL, error_message = NULL WHERE run_id = ? AND task_id = ?",
                            ).bind(task.status.as_str()).bind(&rid).bind(&task.id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                        }
                        TaskStatus::Done | TaskStatus::Failed | TaskStatus::Cancelled => {
                            sqlx::query(
                                "UPDATE run_steps SET status = ?, finished_at = COALESCE(finished_at, ?) WHERE run_id = ? AND task_id = ?",
                            ).bind(task.status.as_str()).bind(&now_str).bind(&rid).bind(&task.id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                        }
                        TaskStatus::Claimed | TaskStatus::Running | TaskStatus::InReview => {
                            sqlx::query("UPDATE run_steps SET status = ? WHERE run_id = ? AND task_id = ?").bind(task.status.as_str()).bind(&rid).bind(&task.id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                        }
                    }
                    if rstatus != "paused" { affected_active_runs.push(rid); }
                }

                if matches!(task.status, TaskStatus::Done | TaskStatus::Cancelled)
                    && active_run_rows.is_empty()
                { let _ = unlock_ready_downstream_tx(&mut conn, &task.workspace_id, &task.id, now, &mut events).await?; }
            }

            events.push(
                insert_audit_tx(
                    &mut conn, &task.workspace_id, affected_active_runs.first().map(String::as_str), Some(&task.id), task.assigned_agent_id.as_deref(), "task.updated",
                    "system", json!({ "title": task.title, "status": task.status, "previous_status": old_status, "version": task.version }),
                ).await?,
            );

            Ok((task, affected_active_runs))
        })?;

        for rid in affected_runs { let _ = self.advance_run(&rid).await; }
        Ok(task)
    }

    pub async fn delete_task(&self, task_id: &str) -> LokiroResult<DeleteTaskOutcome> {
        let now_str = fmt_dt(Utc::now());
        let (affected_runs, outcome) = in_tx!(self, conn, events, {
            let task = load_task_tx(&mut conn, task_id, None).await?;
            let ws_task_rows = sqlx::query(
                "SELECT id, title, parent_task_id FROM tasks WHERE workspace_id = ? ORDER BY created_at ASC, id ASC",
            ).bind(&task.workspace_id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?;

            let mut hierarchy = Vec::with_capacity(ws_task_rows.len());
            let mut task_meta = HashMap::with_capacity(ws_task_rows.len());
            for r in &ws_task_rows {
                let id = r.s("id");
                let title = r.s("title");
                let pid = r.os("parent_task_id");
                task_meta.insert(id.clone(), (title, pid.clone()));
                hierarchy.push((id, pid));
            }

            let edge_inputs: Vec<(String, String)> = sqlx::query(
                "SELECT from_task_id, to_task_id FROM task_edges WHERE workspace_id = ?",
            ).bind(&task.workspace_id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?.iter().map(|r| (r.s("from_task_id"), r.s("to_task_id"))).collect();

            let deleted_task_ids =
                collect_cascade_delete_task_ids(task_id, &hierarchy, &edge_inputs);
            let delete_set: HashSet<&str> = deleted_task_ids.iter().map(String::as_str).collect();

            let mut has_active_or_paused_run = false;
            let mut affected_active_runs = Vec::new();
            let mut seen_runs = HashSet::new();
            let mut orphaned_worktrees = Vec::new();
            let mut expired_approval_ids = Vec::new();
            let mut seen_approvals = HashSet::new();

            for tid in &deleted_task_ids {
                for rrow in sqlx::query(
                    "SELECT rs.run_id, wr.status AS run_status FROM run_steps rs INNER JOIN workflow_runs wr ON wr.id = rs.run_id WHERE rs.task_id = ? AND wr.status IN ('running', 'waiting_approval', 'paused')",
                ).bind(tid).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?
                {
                    has_active_or_paused_run = true;
                    let rid = rrow.s("run_id");
                    if rrow.s("run_status") != "paused" && seen_runs.insert(rid.clone()) { affected_active_runs.push(rid); }
                }
                for wrow in sqlx::query("SELECT * FROM pending_worktree_merges WHERE task_id = ?").bind(tid).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?
                { orphaned_worktrees.push(row_to_pending_worktree_merge(&wrow)?); }
                for arow in sqlx::query("SELECT id FROM approvals WHERE task_id = ? AND status = 'pending'").bind(tid).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?
                { let aid = arow.s("id"); if seen_approvals.insert(aid.clone()) { expired_approval_ids.push(aid); } }
            }

            let mut external_parent_ids = Vec::new();
            let mut seen_parents = HashSet::new();
            for (from_id, to_id) in &edge_inputs {
                if delete_set.contains(to_id.as_str())
                    && !delete_set.contains(from_id.as_str())
                    && seen_parents.insert(from_id.clone())
                { external_parent_ids.push(from_id.clone()); }
            }

            let ws_scope = format!("ws:{}", task.workspace_id);
            let ws_prefix = format!("ws:{}:%", task.workspace_id);
            for tid in &deleted_task_ids {
                sqlx::query(
                    "UPDATE agents SET status = 'idle', current_task_id = NULL, last_heartbeat_at = ? WHERE current_task_id = ?",
                ).bind(&now_str).bind(tid).execute(&mut *conn).await.map_err(map_sqlx_err)?;

                sqlx::query(
                    "UPDATE approvals SET status = 'expired', decided_by = 'human_director', decision_note = 'task deleted', decided_at = ? WHERE task_id = ? AND status = 'pending'",
                ).bind(&now_str).bind(tid).execute(&mut *conn).await.map_err(map_sqlx_err)?;

                sqlx::query(
                    "DELETE FROM shared_sessions WHERE parent_task_id = ? AND (scope_key = ? OR scope_key LIKE ? OR scope_key IN (SELECT id FROM workflow_runs WHERE workspace_id = ?))",
                ).bind(tid).bind(&ws_scope).bind(&ws_prefix).bind(&task.workspace_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
            }

            let mut root_deleted = false;
            for tid in deleted_task_ids.iter().rev() {
                let del = sqlx::query("DELETE FROM tasks WHERE id = ?").bind(tid).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                if tid == task_id && del.rows_affected() > 0 { root_deleted = true; }
            }
            if !root_deleted { return Err(LokiroError::NotFound(format!("task '{task_id}'"))); }

            let cascaded_child_ids: Vec<String> =
                deleted_task_ids.iter().skip(1).cloned().collect();
            let primary_run_id = affected_active_runs.first().map(String::as_str);

            for child_id in &cascaded_child_ids {
                let (child_title, child_parent_id) = task_meta.get(child_id).cloned().unwrap_or_else(|| (child_id.clone(), None));
                events.push(
                    insert_audit_tx(
                        &mut conn, &task.workspace_id, primary_run_id, Some(child_id.as_str()), None, "task.deleted", "human_director",
                        json!({ "task_id": child_id, "title": child_title, "parent_task_id": child_parent_id, "cascaded_from_task_id": task_id }),
                    ).await?,
                );
            }

            events.push(
                insert_audit_tx(
                    &mut conn, &task.workspace_id, primary_run_id, Some(task_id), None, "task.deleted", "human_director",
                    json!({ "task_id": task_id, "title": task.title, "parent_task_id": task.parent_task_id, "deleted_task_ids": deleted_task_ids, "cascaded_child_ids": cascaded_child_ids }),
                ).await?,
            );

            if !has_active_or_paused_run {
                for parent_id in &external_parent_ids {
                    let unmet: i64 = sqlx::query_scalar(
                        "SELECT COUNT(*) FROM task_edges e INNER JOIN tasks t ON t.id = e.to_task_id WHERE e.workspace_id = ? AND e.from_task_id = ? AND e.kind IN ('hard_dependency', 'artifact_handoff') AND t.status NOT IN ('done', 'cancelled')",
                    ).bind(&task.workspace_id).bind(parent_id).fetch_one(&mut *conn).await.map_err(map_sqlx_err)?;

                    if unmet == 0
                        && let Some(prow) = sqlx::query(
                            "SELECT title, status, version FROM tasks WHERE id = ? AND status IN ('backlog', 'blocked')",
                        ).bind(parent_id).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)?
                    {
                        let parent_title = prow.s("title");
                        let prev_status = prow.s("status");
                        let prev_version: i64 = prow.get("version");
                        let upd = sqlx::query(
                            "UPDATE tasks SET status = 'ready', kanban_column = 'ready', version = version + 1, updated_at = ? WHERE id = ? AND status IN ('backlog', 'blocked')",
                        ).bind(&now_str).bind(parent_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                        if upd.rows_affected() > 0 {
                            events.push(
                                insert_audit_tx(
                                    &mut conn, &task.workspace_id, None, Some(parent_id), None, "task.updated", "system",
                                    json!({ "title": parent_title, "status": TaskStatus::Ready, "previous_status": prev_status, "version": prev_version + 1, "reason": "prerequisite_deleted", "deleted_task_id": task_id }),
                                ).await?,
                            );
                        }
                    }
                }
            }

            Ok((affected_active_runs, DeleteTaskOutcome { workspace_id: task.workspace_id, deleted_task_ids, expired_approval_ids, orphaned_worktrees }))
        })?;

        for rid in affected_runs { let _ = self.advance_run(&rid).await; }
        Ok(outcome)
    }

    pub async fn create_edge(&self, edge: TaskEdge) -> LokiroResult<TaskEdge> {
        in_tx!(self, conn, {
            let to_task =
                load_task_tx(&mut conn, &edge.to_task_id, Some(&edge.workspace_id)).await?;
            let _ = validate_parent_for_child_tx(&mut conn, &edge.workspace_id, &edge.from_task_id, to_task.created_by_type, &edge.to_task_id).await?;

            sqlx::query(
                "INSERT INTO task_edges (id, workspace_id, from_task_id, to_task_id, kind, condition, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
            ).bind(&edge.id).bind(&edge.workspace_id).bind(&edge.from_task_id).bind(&edge.to_task_id).bind(edge.kind.as_str()).bind(&edge.condition).bind(fmt_dt(edge.created_at)).execute(&mut *conn)
            .await.map_err(map_sqlx_err)?;

            Ok(edge)
        })
    }

    pub async fn list_edges(&self, workspace_id: &str) -> LokiroResult<Vec<TaskEdge>> {
        let rows = sqlx::query("SELECT * FROM task_edges WHERE workspace_id = ? ORDER BY created_at ASC").bind(workspace_id).fetch_all(&self.pool).await.map_err(map_sqlx_err)?;
        rows.iter().map(row_to_edge).collect()
    }

    pub async fn delete_edge(&self, edge_id: &str) -> LokiroResult<()> {
        let now_str = fmt_dt(Utc::now());
        in_tx!(self, conn, events, {
            let edge = row_to_edge(&sqlx::query("SELECT * FROM task_edges WHERE id = ?").bind(edge_id).fetch_optional(&mut *conn) .await.map_err(map_sqlx_err)?.ok_or_else(|| LokiroError::NotFound(format!("edge '{edge_id}'")))?)?;

            let del = sqlx::query("DELETE FROM task_edges WHERE id = ?").bind(edge_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
            if del.rows_affected() == 0 { return Err(LokiroError::NotFound(format!("edge '{edge_id}'"))); }

            let remaining: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM task_edges WHERE workspace_id = ? AND from_task_id = ? AND to_task_id = ?",
            ).bind(&edge.workspace_id).bind(&edge.from_task_id).bind(&edge.to_task_id).fetch_one(&mut *conn).await.map_err(map_sqlx_err)?;

            let mut cleared_parent = false;
            if remaining == 0 {
                let upd = sqlx::query(
                    "UPDATE tasks SET parent_task_id = NULL, version = version + 1, updated_at = ? WHERE id = ? AND workspace_id = ? AND parent_task_id = ?",
                ).bind(&now_str).bind(&edge.to_task_id).bind(&edge.workspace_id).bind(&edge.from_task_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                cleared_parent = upd.rows_affected() > 0;
            }

            events.push(
                insert_audit_tx(
                    &mut conn, &edge.workspace_id, None, Some(&edge.to_task_id), None, "task.edge_deleted", "human_director",
                    json!({ "edge_id": edge.id, "from_task_id": edge.from_task_id, "to_task_id": edge.to_task_id, "kind": edge.kind, "cleared_parent_task_id": cleared_parent }),
                ).await?,
            );
            Ok(())
        })
    }

    // -------------------------------------------------------------------------
    // Workflow Runs, RunSteps & DAG Dependency Progression
    // -------------------------------------------------------------------------

    pub async fn start_run(&self, workspace_id: &str, plan: CompiledPlan, triggered_by: &str) -> LokiroResult<(WorkflowRun, Vec<RunStep>, Vec<DiscussionChannel>)> {
        let res = self.start_run_with_options(
            workspace_id,
            plan,
            triggered_by,
            StartRunOptions {
                resume_from_checkpoint: false,
                supersede_active_runs: false,
                run_mode: RunMode::Default,
                execution_mode: ExecutionMode::default(),
            },
        ).await?;
        Ok((res.run, res.steps, res.channels))
    }

    pub async fn start_run_with_options(
        &self, workspace_id: &str, plan: CompiledPlan, triggered_by: &str, options: StartRunOptions,
    ) -> LokiroResult<StartRunResult> {
        if plan.has_errors { return Err(LokiroError::Validation("cannot start workflow run from a compiled plan containing errors".to_string())); }

        let now = Utc::now();
        let now_str = fmt_dt(now);
        let run_id = Uuid::new_v4().to_string();
        let entry_set: HashSet<&str> = plan.entry_task_ids.iter().map(String::as_str).collect();
        let included_set: HashSet<&str> = plan.included_task_ids.iter().map(String::as_str).collect();
        let compiled_plan_json = to_json_string(&plan)?;

        let (run, channels, superseded_run_ids) = in_tx!(self, conn, events, {
            let plan_task_ids: Vec<String> = plan.tasks.iter().map(|p| p.task_id.clone()).collect();

            // Identify non-entry InReview tasks with pending task_completion approvals before any superseding cleanup.
            let mut preserved_in_review_ids: HashSet<String> = HashSet::new();
            let preloaded_task_statuses = if options.resume_from_checkpoint {
                let status_map = load_task_statuses_by_ids_tx(&mut conn, Some(workspace_id), &plan_task_ids).await?;
                let in_review_candidates: Vec<String> = plan
                    .tasks
                    .iter()
                    .filter(|planned| {
                        !entry_set.contains(planned.task_id.as_str())
                            && status_map.get(&planned.task_id).map(String::as_str) == Some("in_review")
                    })
                    .map(|planned| planned.task_id.clone())
                    .collect();
                if !in_review_candidates.is_empty() {
                    preserved_in_review_ids =
                        load_tasks_with_pending_completion_approval_tx(&mut conn, &in_review_candidates).await?;
                }
                Some(status_map)
            } else {
                None
            };

            let run = WorkflowRun {
                id: run_id.clone(), workspace_id: workspace_id.to_string(), plan_hash: plan.plan_hash.clone(), compiled_plan: plan.clone(),
                status: if plan.tasks.is_empty() { RunStatus::Completed } else { RunStatus::Running }, run_mode: options.run_mode, execution_mode: options.execution_mode, triggered_by: triggered_by.to_string(), started_at: Some(now), finished_at: plan.tasks.is_empty().then_some(now), created_at: now,
            };

            sqlx::query(
                "INSERT INTO workflow_runs (id, workspace_id, plan_hash, compiled_plan_json, status, run_mode, execution_mode, triggered_by, started_at, finished_at, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            ).bind(&run.id).bind(&run.workspace_id).bind(&run.plan_hash).bind(compiled_plan_json).bind(run.status.as_str()).bind(run.run_mode.as_str()).bind(run.execution_mode.as_str()).bind(&run.triggered_by).bind(run.started_at.map(fmt_dt)).bind(run.finished_at.map(fmt_dt)).bind(fmt_dt(run.created_at)).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            // Re-link pending task_completion approvals & pending worktree merges for preserved InReview tasks to the new run_id.
            for tid in &preserved_in_review_ids {
                sqlx::query(
                    "UPDATE approvals SET run_id = ? WHERE task_id = ? AND kind = 'task_completion' AND status = 'pending'",
                ).bind(&run_id).bind(tid).execute(&mut *conn).await.map_err(map_sqlx_err)?;

                if let Some(old_wt_row) = sqlx::query(
                    "SELECT * FROM pending_worktree_merges WHERE task_id = ? ORDER BY created_at DESC LIMIT 1",
                ).bind(tid).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)? {
                    let old_wt = row_to_pending_worktree_merge(&old_wt_row)?;
                    if old_wt.run_id != run_id {
                        sqlx::query(
                            "INSERT INTO pending_worktree_merges (run_id, task_id, repo_root, worktree_path, branch, target_branch, created_at) VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT(run_id, task_id) DO UPDATE SET repo_root = excluded.repo_root, worktree_path = excluded.worktree_path, branch = excluded.branch, target_branch = excluded.target_branch, created_at = excluded.created_at",
                        ).bind(&run_id).bind(&old_wt.task_id).bind(&old_wt.repo_root).bind(&old_wt.worktree_path).bind(&old_wt.branch).bind(&old_wt.target_branch).bind(fmt_dt(old_wt.created_at)).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                        sqlx::query("DELETE FROM pending_worktree_merges WHERE run_id = ? AND task_id = ?").bind(&old_wt.run_id).bind(&old_wt.task_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                    }
                }
            }

            // Atomically supersede overlapping active runs and cancel stale runtime_jobs for included tasks.
            let mut superseded_run_ids = Vec::new();
            if options.supersede_active_runs && !included_set.is_empty() {
                let active_run_rows = sqlx::query(
                    "SELECT * FROM workflow_runs WHERE workspace_id = ? AND id != ? AND status IN ('running', 'waiting_approval', 'paused')",
                ).bind(workspace_id).bind(&run_id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?;

                for arow in active_run_rows {
                    let old_run = row_to_run(&arow)?;
                    let step_tids: Vec<String> = sqlx::query_scalar("SELECT task_id FROM run_steps WHERE run_id = ?").bind(&old_run.id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?;
                    let overlaps = step_tids.iter().any(|tid| included_set.contains(tid.as_str()))
                        || old_run.compiled_plan.included_task_ids.iter().any(|tid| included_set.contains(tid.as_str()))
                        || old_run.compiled_plan.entry_task_ids.iter().any(|tid| included_set.contains(tid.as_str()));
                    if !overlaps { continue; }

                    sqlx::query("UPDATE workflow_runs SET status = 'cancelled', finished_at = COALESCE(finished_at, ?) WHERE id = ?").bind(&now_str).bind(&old_run.id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                    super::rows::cleanup_terminated_run_with_preserved_tx(
                        &mut conn, &old_run, RunStatus::Cancelled, triggered_by, &now_str, &preserved_in_review_ids, &mut events,
                    ).await?;
                    events.push(insert_audit_tx(
                        &mut conn, workspace_id, Some(&old_run.id), None, None, "run.cancelled", triggered_by,
                        json!({ "status": RunStatus::Cancelled, "superseded_by_run_id": &run_id, "reason": "superseded_by_new_run" }),
                    ).await?);
                    superseded_run_ids.push(old_run.id);
                }

                for tid in &plan.included_task_ids {
                    sqlx::query(
                        "UPDATE runtime_jobs SET status = 'cancelled', last_error = COALESCE(last_error, 'superseded by new workflow run'), updated_at = ?, finished_at = COALESCE(finished_at, ?) WHERE task_id = ? AND status IN ('pending', 'running')",
                    ).bind(&now_str).bind(&now_str).bind(tid).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                }
            }

            // Reuse preloaded task statuses when no active runs were superseded; otherwise refresh in a single batch query.
            let task_status_map = match preloaded_task_statuses {
                Some(map) if superseded_run_ids.is_empty() => map,
                _ => load_task_statuses_by_ids_tx(&mut conn, Some(workspace_id), &plan_task_ids).await?,
            };

            let mut status_updates = Vec::new();
            for planned in &plan.tasks {
                let status_str = task_status_map
                    .get(&planned.task_id)
                    .ok_or_else(|| LokiroError::NotFound(format!("task '{}'", planned.task_id)))?;
                let current_status = TaskStatus::from_str(status_str.as_str())?;

                let is_already_done =
                    current_status == TaskStatus::Done && !entry_set.contains(planned.task_id.as_str());
                let is_preserved_in_review =
                    options.resume_from_checkpoint && preserved_in_review_ids.contains(&planned.task_id);
                let step_status = if is_already_done {
                    TaskStatus::Done
                } else if is_preserved_in_review {
                    TaskStatus::InReview
                } else if planned.depends_on_task_ids.is_empty() {
                    TaskStatus::Ready
                } else {
                    TaskStatus::Blocked
                };

                if matches!(step_status, TaskStatus::Ready | TaskStatus::Blocked) {
                    if matches!(current_status, TaskStatus::Claimed | TaskStatus::Running | TaskStatus::InReview) {
                        release_task_leases_and_agent_tx(&mut conn, &planned.task_id, &now_str).await?;
                        sqlx::query(
                            "UPDATE approvals SET status = 'expired', decided_by = 'system', decision_note = 'superseded by new workflow run', decided_at = ? WHERE task_id = ? AND kind = 'task_completion' AND status = 'pending'",
                        ).bind(&now_str).bind(&planned.task_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                    }

                    sqlx::query(
                        "UPDATE tasks SET status = ?, kanban_column = ?, assigned_agent_id = NULL, version = version + 1, updated_at = ? WHERE id = ? AND workspace_id = ?",
                    ).bind(step_status.as_str()).bind(step_status.as_str()).bind(&now_str).bind(&planned.task_id).bind(workspace_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

                    if current_status != step_status { status_updates.push((planned.task_id.clone(), step_status, current_status)); }
                }

                let prior_step_meta = if is_preserved_in_review {
                    sqlx::query(
                        "SELECT agent_id, worktree_path, diff_summary, handoff_summary FROM run_steps WHERE task_id = ? ORDER BY COALESCE(finished_at, started_at) DESC, id DESC LIMIT 1",
                    ).bind(&planned.task_id).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)?
                } else { None };

                let step = RunStep {
                    id: Uuid::new_v4().to_string(), run_id: run_id.clone(), task_id: planned.task_id.clone(),
                    agent_id: prior_step_meta.as_ref().and_then(|r| r.os("agent_id")),
                    status: step_status,
                    worktree_path: prior_step_meta.as_ref().and_then(|r| r.os("worktree_path")),
                    diff_summary: prior_step_meta.as_ref().and_then(|r| r.os("diff_summary")),
                    handoff_summary: prior_step_meta.as_ref().and_then(|r| r.os("handoff_summary")),
                    error_message: None,
                    started_at: None,
                    finished_at: is_already_done.then_some(now),
                };
                insert_run_step_tx(&mut conn, &step).await?;
            }

            let channels =
                insert_run_channels_tx(&mut conn, workspace_id, &run_id, &plan, now, false).await?;

            events.push(insert_audit_tx(
                &mut conn, workspace_id, Some(&run.id), None, None, "run.started", triggered_by,
                json!({ "plan_hash": run.plan_hash, "task_count": plan.included_task_ids.len(), "run_mode": run.run_mode, "execution_mode": run.execution_mode, "resume_from_checkpoint": options.resume_from_checkpoint, "superseded_run_ids": &superseded_run_ids }),
            ).await?);

            for (tid, next_status, prev_status) in status_updates {
                events.push(
                    insert_audit_tx(&mut conn, workspace_id, Some(&run.id), Some(&tid), None, "task.updated", "system", json!({ "status": next_status, "previous_status": prev_status, "reason": "run_started" })).await?,
                );
            }

            Ok((run, channels, superseded_run_ids))
        })?;

        let updated_run = self.advance_run(&run.id).await?;
        let updated_steps = self.list_run_steps(&run.id).await?;
        Ok(StartRunResult { run: updated_run, steps: updated_steps, channels, superseded_run_ids })
    }

    /// Reopens a `Paused`, `Failed`, or `Cancelled` workflow run back to `Running` (`finished_at = NULL`),
    /// preserving `Done` and pending-approval `InReview` steps while resetting incomplete steps to
    /// `Ready`/`Blocked`, releasing stale leases/agents, cancelling stale active `runtime_jobs`, and
    /// resetting `run_runtime_state.recovery_attempts = 0`.
    pub async fn reopen_run_for_resume(&self, run_id: &str, actor: &str) -> LokiroResult<WorkflowRun> {
        let now = Utc::now();
        let now_str = fmt_dt(now);
        let reopened = in_tx!(self, conn, events, {
            let run = load_run_tx(&mut conn, run_id).await?;
            if run.status == RunStatus::Completed {
                return Err(LokiroError::Conflict(format!("workflow run '{run_id}' is already Completed and cannot be resumed")));
            }
            if run.status == RunStatus::Running {
                return Ok(run);
            }

            let steps: Vec<RunStep> = sqlx::query(
                "SELECT * FROM run_steps WHERE run_id = ? ORDER BY rowid ASC",
            ).bind(run_id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?.iter().map(row_to_run_step).collect::<LokiroResult<_>>()?;

            let mut step_preserve_kind: HashMap<String, TaskStatus> = HashMap::new();
            for step in &steps {
                let task_status_opt: Option<String> = sqlx::query_scalar(
                    "SELECT status FROM tasks WHERE id = ? AND workspace_id = ?",
                ).bind(&step.task_id).bind(&run.workspace_id).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)?;
                let task_is_done = task_status_opt.as_deref() == Some("done");
                if step.status == TaskStatus::Done || task_is_done {
                    step_preserve_kind.insert(step.id.clone(), TaskStatus::Done);
                    continue;
                }
                if step.status == TaskStatus::InReview || task_status_opt.as_deref() == Some("in_review") {
                    let pending_approval: i64 = sqlx::query_scalar(
                        "SELECT COUNT(*) FROM approvals WHERE task_id = ? AND kind = 'task_completion' AND status = 'pending'",
                    ).bind(&step.task_id).fetch_one(&mut *conn).await.map_err(map_sqlx_err)?;
                    if pending_approval > 0 {
                        sqlx::query(
                            "UPDATE approvals SET run_id = ? WHERE task_id = ? AND kind = 'task_completion' AND status = 'pending'",
                        ).bind(run_id).bind(&step.task_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                        step_preserve_kind.insert(step.id.clone(), TaskStatus::InReview);
                    }
                }
            }

            let has_deps_by_task: HashMap<&str, bool> = run
                .compiled_plan
                .tasks
                .iter()
                .map(|p| (p.task_id.as_str(), !p.depends_on_task_ids.is_empty()))
                .collect();

            let mut reset_count: usize = 0;
            let mut reset_task_ids: Vec<String> = Vec::new();
            for step in &steps {
                if let Some(&preserved) = step_preserve_kind.get(&step.id) {
                    if step.status != preserved {
                        let fin = (preserved == TaskStatus::Done).then_some(now_str.as_str());
                        sqlx::query("UPDATE run_steps SET status = ?, finished_at = COALESCE(finished_at, ?) WHERE id = ?")
                            .bind(preserved.as_str()).bind(fin).bind(&step.id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                    }
                    continue;
                }

                let next_status = if has_deps_by_task.get(step.task_id.as_str()).copied().unwrap_or(false) {
                    TaskStatus::Blocked
                } else {
                    TaskStatus::Ready
                };
                release_task_leases_and_agent_tx(&mut conn, &step.task_id, &now_str).await?;

                sqlx::query(
                    "UPDATE run_steps SET status = ?, agent_id = NULL, started_at = NULL, finished_at = NULL WHERE id = ?",
                ).bind(next_status.as_str()).bind(&step.id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

                sqlx::query(
                    "UPDATE tasks SET status = ?, kanban_column = ?, assigned_agent_id = NULL, version = version + 1, updated_at = ? WHERE id = ? AND workspace_id = ?",
                ).bind(next_status.as_str()).bind(next_status.as_str()).bind(&now_str).bind(&step.task_id).bind(&run.workspace_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

                reset_count += 1;
                reset_task_ids.push(step.task_id.clone());
                events.push(insert_audit_tx(
                    &mut conn, &run.workspace_id, Some(run_id), Some(&step.task_id), None, "task.updated", actor,
                    json!({ "status": next_status, "previous_status": step.status, "reason": "run_reopened_for_resume" }),
                ).await?);
            }

            // Release any lingering run-level leases and cancel stale active runtime_jobs for this run and reset tasks.
            sqlx::query("UPDATE file_leases SET released_at = ? WHERE run_id = ? AND released_at IS NULL").bind(&now_str).bind(run_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
            sqlx::query(
                "UPDATE runtime_jobs SET status = 'cancelled', last_error = COALESCE(last_error, 'cancelled on run resume'), updated_at = ?, finished_at = COALESCE(finished_at, ?) WHERE run_id = ? AND status IN ('pending', 'running')",
            ).bind(&now_str).bind(&now_str).bind(run_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
            for tid in &reset_task_ids {
                sqlx::query(
                    "UPDATE runtime_jobs SET status = 'cancelled', last_error = COALESCE(last_error, 'cancelled on run resume'), updated_at = ?, finished_at = COALESCE(finished_at, ?) WHERE task_id = ? AND status IN ('pending', 'running')",
                ).bind(&now_str).bind(&now_str).bind(tid).execute(&mut *conn).await.map_err(map_sqlx_err)?;
            }

            sqlx::query(
                "UPDATE workflow_runs SET status = 'running', finished_at = NULL WHERE id = ?",
            ).bind(run_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            sqlx::query(
                "UPDATE run_runtime_state SET decomposing = 0, recovery_attempts = 0, last_error = NULL, updated_at = ? WHERE run_id = ?",
            ).bind(&now_str).bind(run_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            events.push(insert_audit_tx(
                &mut conn, &run.workspace_id, Some(run_id), None, None, "run.resumed", actor,
                json!({ "status": RunStatus::Running, "reopened_from": run.status, "reset_steps": reset_count }),
            ).await?);

            load_run_tx(&mut conn, run_id).await
        })?;

        let _ = reopened;
        self.advance_run(run_id).await
    }

    pub async fn replan_run_after_decomposition(&self, run_id: &str, new_plan: CompiledPlan) -> LokiroResult<(WorkflowRun, Vec<RunStep>, Vec<DiscussionChannel>)> {
        let empty = HashSet::new();
        self.replan_run_preserving_progress(run_id, new_plan, &empty).await
    }

    pub async fn replan_run_preserving_progress(
        &self, run_id: &str, new_plan: CompiledPlan, decomposing_task_ids: &HashSet<String>,
    ) -> LokiroResult<(WorkflowRun, Vec<RunStep>, Vec<DiscussionChannel>)> {
        if new_plan.has_errors { return Err(LokiroError::Validation("cannot replan workflow run from a compiled plan containing errors".to_string())); }

        let now = Utc::now();
        let now_str = fmt_dt(now);
        let compiled_plan_json = to_json_string(&new_plan)?;

        let (run, channels) = in_tx!(self, conn, events, {
            let existing = load_run_tx(&mut conn, run_id).await?;
            if !matches!(existing.status, RunStatus::Running | RunStatus::WaitingApproval) {
                return Err(LokiroError::Conflict(format!("workflow run '{run_id}' is {:?} and cannot be replanned", existing.status)));
            }

            let existing_steps: HashMap<String, RunStep> =
                sqlx::query("SELECT * FROM run_steps WHERE run_id = ?").bind(run_id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?.iter().map(|r| row_to_run_step(r).map(|s| (s.task_id.clone(), s)))
                    .collect::<LokiroResult<_>>()?;

            let blocked_by_decomposing = expand_blocked_by_decomposing_tx(&mut conn, &existing.workspace_id, decomposing_task_ids).await?;

            let mut merge_blocked_tasks: HashSet<String> = sqlx::query_scalar(
                "SELECT task_id FROM pending_worktree_merges WHERE run_id = ?",
            ).bind(run_id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?.into_iter().collect();
            for tid in sqlx::query_scalar::<_, String>(
                "SELECT incoming_task_id FROM worktree_merge_conflicts WHERE run_id = ? AND status IN ('resolving', 'escalated')",
            ).bind(run_id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)? {
                merge_blocked_tasks.insert(tid);
            }
            let override_rows: Vec<Option<String>> = sqlx::query_scalar(
                "SELECT task_id FROM approvals WHERE run_id = ? AND kind = 'file_conflict_override' AND status = 'pending'",
            ).bind(run_id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?;
            let has_unscoped_override = override_rows.iter().any(|t| t.is_none());
            for tid in override_rows.into_iter().flatten() { merge_blocked_tasks.insert(tid); }

            let entry_set: HashSet<&str> = new_plan.entry_task_ids.iter().map(String::as_str).collect();
            let next_status = if !decomposing_task_ids.is_empty() || !new_plan.tasks.is_empty() { RunStatus::Running } else { RunStatus::Completed };

            sqlx::query("DELETE FROM run_steps WHERE run_id = ?").bind(run_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            let plan_task_ids: Vec<String> = new_plan.tasks.iter().map(|p| p.task_id.clone()).collect();
            let task_status_map = load_task_statuses_by_ids_tx(&mut conn, Some(&existing.workspace_id), &plan_task_ids).await?;

            let mut step_status_by_task: HashMap<String, TaskStatus> = HashMap::with_capacity(new_plan.tasks.len());
            let mut status_updates = Vec::new();
            for planned in &new_plan.tasks {
                let status_str = task_status_map
                    .get(&planned.task_id)
                    .ok_or_else(|| LokiroError::NotFound(format!("task '{}'", planned.task_id)))?;
                let current_status = TaskStatus::from_str(status_str.as_str())?;

                let preserved = existing_steps.get(&planned.task_id).filter(|prev| { matches!(prev.status, TaskStatus::Claimed | TaskStatus::Running | TaskStatus::InReview | TaskStatus::Done | TaskStatus::Failed | TaskStatus::Cancelled) });

                let step = if let Some(prev) = preserved {
                    let mut s = prev.clone();
                    s.run_id = run_id.to_string();
                    s
                } else {
                    let is_already_done = current_status == TaskStatus::Done
                        && !entry_set.contains(planned.task_id.as_str());
                    let all_deps_satisfied = planned.depends_on_task_ids.iter().all(|dep| {
                        matches!(step_status_by_task.get(dep), Some(TaskStatus::Done | TaskStatus::Cancelled))
                            && !has_unscoped_override
                            && !merge_blocked_tasks.contains(dep)
                    });
                    let step_status = if blocked_by_decomposing.contains(&planned.task_id) {
                        TaskStatus::Blocked
                    } else if is_already_done {
                        TaskStatus::Done
                    } else if all_deps_satisfied {
                        TaskStatus::Ready
                    } else {
                        TaskStatus::Blocked
                    };

                    if matches!(step_status, TaskStatus::Ready | TaskStatus::Blocked) {
                        sqlx::query(
                            "UPDATE tasks SET status = ?, kanban_column = ?, assigned_agent_id = NULL, version = version + 1, updated_at = ? WHERE id = ? AND workspace_id = ?",
                        ).bind(step_status.as_str()).bind(step_status.as_str()).bind(&now_str).bind(&planned.task_id).bind(&existing.workspace_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                        if current_status != step_status {
                            status_updates.push((planned.task_id.clone(), step_status, current_status));
                        }
                    }

                    RunStep {
                        id: Uuid::new_v4().to_string(), run_id: run_id.to_string(), task_id: planned.task_id.clone(),
                        agent_id: None, status: step_status, worktree_path: None, diff_summary: None, handoff_summary: None, error_message: None, started_at: None, finished_at: is_already_done.then_some(now),
                    }
                };

                insert_run_step_tx(&mut conn, &step).await?;
                step_status_by_task.insert(step.task_id.clone(), step.status);
            }

            let finished_at_opt = (next_status == RunStatus::Completed).then_some(&now_str);
            sqlx::query(
                "UPDATE workflow_runs SET plan_hash = ?, compiled_plan_json = ?, status = ?, finished_at = COALESCE(?, finished_at) WHERE id = ?",
            ).bind(&new_plan.plan_hash).bind(compiled_plan_json).bind(next_status.as_str()).bind(finished_at_opt).bind(run_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            let channels = insert_run_channels_tx(&mut conn, &existing.workspace_id, run_id, &new_plan, now, true).await?;

            events.push(
                insert_audit_tx(
                    &mut conn, &existing.workspace_id, Some(run_id), None, None, "run.recompiled_after_decompose", "system",
                    json!({ "plan_hash": new_plan.plan_hash, "task_count": new_plan.included_task_ids.len(), "leaf_count": new_plan.leaf_task_ids.len(), "decomposing_remaining": decomposing_task_ids.len() }),
                ).await?,
            );

            for (tid, next_st, prev_st) in status_updates {
                events.push(
                    insert_audit_tx(&mut conn, &existing.workspace_id, Some(run_id), Some(&tid), None, "task.updated", "system", json!({ "status": next_st, "previous_status": prev_st, "reason": "run_replanned" })).await?,
                );
            }

            if next_status == RunStatus::Completed {
                events.push(insert_audit_tx(&mut conn, &existing.workspace_id, Some(run_id), None, None, "run.completed", "system", json!({ "task_count": new_plan.included_task_ids.len() })).await?);
            }

            let updated_run = load_run_tx(&mut conn, run_id).await?;
            Ok((updated_run, channels))
        })?;

        let updated_run = if decomposing_task_ids.is_empty() { self.advance_run(&run.id).await? } else { run };
        let updated_steps = self.list_run_steps(&updated_run.id).await?;
        Ok((updated_run, updated_steps, channels))
    }

    pub async fn get_run(&self, run_id: &str) -> LokiroResult<WorkflowRun> {
        let row = sqlx::query("SELECT * FROM workflow_runs WHERE id = ?").bind(run_id).fetch_optional(&self.pool).await.map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("workflow run '{run_id}'")))?;
        row_to_run(&row)
    }

    pub async fn list_runs(&self, workspace_id: &str) -> LokiroResult<Vec<WorkflowRun>> {
        let rows = sqlx::query("SELECT * FROM workflow_runs WHERE workspace_id = ? ORDER BY created_at DESC").bind(workspace_id).fetch_all(&self.pool).await.map_err(map_sqlx_err)?;
        rows.iter().map(row_to_run).collect()
    }

    pub async fn list_run_steps(&self, run_id: &str) -> LokiroResult<Vec<RunStep>> {
        let rows = sqlx::query(
            "SELECT * FROM run_steps WHERE run_id = ? ORDER BY rowid ASC",
        ).bind(run_id).fetch_all(&self.pool).await.map_err(map_sqlx_err)?;
        rows.iter().map(row_to_run_step).collect()
    }

    pub async fn latest_task_handoffs(&self, workspace_id: &str, task_ids: &[String]) -> LokiroResult<HashMap<String, (Option<String>, Option<String>)>> {
        let mut out = HashMap::new();
        if task_ids.is_empty() { return Ok(out); }

        let mut unique_ids: Vec<&str> = Vec::with_capacity(task_ids.len());
        let mut seen: HashSet<&str> = HashSet::with_capacity(task_ids.len());
        for tid in task_ids {
            if seen.insert(tid.as_str()) { unique_ids.push(tid.as_str()); }
        }

        for chunk in unique_ids.chunks(SQLITE_IN_CHUNK_SIZE) {
            let placeholders = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(", ");
            // CROSS JOIN locks join order so SQLite always drives from idx_run_steps_task(task_id)
            // rather than scanning all historical workflow_runs in the workspace.
            let sql = format!(
                "SELECT rs.task_id, rs.handoff_summary, rs.diff_summary \
                 FROM run_steps rs \
                 CROSS JOIN workflow_runs wr ON wr.id = rs.run_id \
                 WHERE rs.task_id IN ({placeholders}) \
                   AND wr.workspace_id = ? \
                   AND (rs.handoff_summary IS NOT NULL OR rs.diff_summary IS NOT NULL) \
                 ORDER BY COALESCE(rs.finished_at, rs.started_at, wr.created_at) DESC, rs.id DESC"
            );
            let mut q = sqlx::query(&sql);
            for tid in chunk { q = q.bind(*tid); }
            q = q.bind(workspace_id);

            let rows = q.fetch_all(&self.pool).await.map_err(map_sqlx_err)?;
            for row in rows {
                let tid: String = row.try_get("task_id").map_err(map_sqlx_err)?;
                if out.contains_key(&tid) { continue; }
                let handoff_summary: Option<String> = row.try_get("handoff_summary").map_err(map_sqlx_err)?;
                let diff_summary: Option<String> = row.try_get("diff_summary").map_err(map_sqlx_err)?;
                out.insert(tid, (handoff_summary, diff_summary));
            }
        }
        Ok(out)
    }

    pub async fn update_run_step_worktree(&self, run_id: &str, task_id: &str, worktree_path: &str) -> LokiroResult<()> {
        sqlx::query("UPDATE run_steps SET worktree_path = ? WHERE run_id = ? AND task_id = ?").bind(worktree_path).bind(run_id).bind(task_id).execute(&self.pool).await.map_err(map_sqlx_err)?;
        Ok(())
    }

    pub async fn update_run_mode(&self, run_id: &str, run_mode: RunMode, actor: &str) -> LokiroResult<WorkflowRun> {
        in_tx!(self, conn, events, {
            let run = load_run_tx(&mut conn, run_id).await?;
            if matches!(run.status, RunStatus::Completed | RunStatus::Failed | RunStatus::Cancelled) {
                return Err(LokiroError::Conflict(format!(
                    "workflow run '{run_id}' is already {:?} and its run_mode cannot be changed",
                    run.status
                )));
            }

            let previous_run_mode = run.run_mode;
            if previous_run_mode != run_mode {
                sqlx::query("UPDATE workflow_runs SET run_mode = ? WHERE id = ?")
                    .bind(run_mode.as_str())
                    .bind(run_id)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;

                events.push(
                    insert_audit_tx(
                        &mut conn,
                        &run.workspace_id,
                        Some(run_id),
                        None,
                        None,
                        "run.mode_changed",
                        actor,
                        json!({
                            "run_mode": run_mode,
                            "previous_run_mode": previous_run_mode,
                        }),
                    )
                    .await?,
                );
            }

            load_run_tx(&mut conn, run_id).await
        })
    }

    pub async fn update_run_execution_mode(&self, run_id: &str, execution_mode: ExecutionMode, actor: &str) -> LokiroResult<WorkflowRun> {
        in_tx!(self, conn, events, {
            let run = load_run_tx(&mut conn, run_id).await?;
            if matches!(run.status, RunStatus::Completed | RunStatus::Failed | RunStatus::Cancelled) {
                return Err(LokiroError::Conflict(format!(
                    "workflow run '{run_id}' is already {:?} and its execution_mode cannot be changed",
                    run.status
                )));
            }

            let previous_execution_mode = run.execution_mode;
            if previous_execution_mode != execution_mode {
                sqlx::query("UPDATE workflow_runs SET execution_mode = ? WHERE id = ?")
                    .bind(execution_mode.as_str())
                    .bind(run_id)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;

                events.push(
                    insert_audit_tx(
                        &mut conn,
                        &run.workspace_id,
                        Some(run_id),
                        None,
                        None,
                        "run.execution_mode_changed",
                        actor,
                        json!({
                            "execution_mode": execution_mode,
                            "previous_execution_mode": previous_execution_mode,
                        }),
                    )
                    .await?,
                );
            }

            load_run_tx(&mut conn, run_id).await
        })
    }

    pub async fn update_run_status(&self, run_id: &str, new_status: RunStatus, actor: &str) -> LokiroResult<WorkflowRun> {
        let now_str = fmt_dt(Utc::now());
        let updated = in_tx!(self, conn, events, {
            let run = load_run_tx(&mut conn, run_id).await?;
            if matches!(run.status, RunStatus::Completed | RunStatus::Failed | RunStatus::Cancelled) && new_status != run.status
            {
                return Err(LokiroError::Conflict(format!("workflow run '{run_id}' is already {:?} and cannot transition to {:?}", run.status, new_status)));
            }

            let finished_at = matches!(new_status, RunStatus::Completed | RunStatus::Failed | RunStatus::Cancelled).then_some(&now_str);

            sqlx::query("UPDATE workflow_runs SET status = ?, finished_at = COALESCE(?, finished_at) WHERE id = ?").bind(new_status.as_str()).bind(finished_at).bind(run_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            if matches!(new_status, RunStatus::Cancelled | RunStatus::Failed) {
                super::rows::cleanup_terminated_run_tx(&mut conn, &run, new_status, actor, &now_str, &mut events).await?;
            }

            let event_type = match new_status {
                RunStatus::Paused => "run.paused", RunStatus::Running => "run.resumed", RunStatus::WaitingApproval => "run.waiting_approval",
                RunStatus::Cancelled => "run.cancelled", RunStatus::Completed => "run.completed", RunStatus::Failed => "run.failed", _ => "run.status_changed",
            };
            events.push(insert_audit_tx(&mut conn, &run.workspace_id, Some(run_id), None, None, event_type, actor, json!({ "status": new_status })).await?);

            load_run_tx(&mut conn, run_id).await
        })?;

        if new_status == RunStatus::Running { return self.advance_run(run_id).await; }
        Ok(updated)
    }

    pub async fn advance_run(&self, run_id: &str) -> LokiroResult<WorkflowRun> {
        let (run, _) = self.advance_run_with_unlocked(run_id).await?;
        Ok(run)
    }

    pub async fn advance_run_with_unlocked(&self, run_id: &str) -> LokiroResult<(WorkflowRun, Vec<String>)> {
        in_tx!(self, conn, events, {
            let mut newly_unlocked: Vec<String> = Vec::new();
            let mut unlocked_seen: HashSet<String> = HashSet::new();

            let run = load_run_tx(&mut conn, run_id).await?;
            if !matches!(run.status, RunStatus::Running | RunStatus::WaitingApproval) {
                return Ok((run, newly_unlocked));
            }

            let mut steps: Vec<RunStep> = sqlx::query(
                "SELECT * FROM run_steps WHERE run_id = ? ORDER BY rowid ASC",
            ).bind(run_id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?.iter().map(row_to_run_step).collect::<LokiroResult<_>>()?;

            if steps.iter().any(|s| s.status == TaskStatus::Failed) {
                let now_str = fmt_dt(Utc::now());
                sqlx::query("UPDATE workflow_runs SET status = 'failed', finished_at = ? WHERE id = ?").bind(&now_str).bind(run_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                super::rows::cleanup_terminated_run_tx(&mut conn, &run, RunStatus::Failed, "system", &now_str, &mut events).await?;
                events.push(insert_audit_tx(&mut conn, &run.workspace_id, Some(run_id), None, None, "run.failed", "system", json!({ "status": RunStatus::Failed })).await?);
                return Ok((load_run_tx(&mut conn, run_id).await?, newly_unlocked));
            }

            let pending_merge_task_ids: HashSet<String> = sqlx::query_scalar(
                "SELECT task_id FROM pending_worktree_merges WHERE run_id = ?",
            ).bind(run_id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?.into_iter().collect();

            let conflict_rows: Vec<(String, String)> = sqlx::query_as(
                "SELECT incoming_task_id, status FROM worktree_merge_conflicts WHERE run_id = ? AND status IN ('resolving', 'escalated')",
            ).bind(run_id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?;
            let mut resolving_conflict_tasks: HashSet<String> = HashSet::new();
            let mut escalated_conflict_tasks: HashSet<String> = HashSet::new();
            for (incoming_task_id, status) in conflict_rows {
                match status.as_str() {
                    "resolving" => { resolving_conflict_tasks.insert(incoming_task_id); }
                    "escalated" => { escalated_conflict_tasks.insert(incoming_task_id); }
                    _ => {}
                }
            }

            let pending_override_rows: Vec<Option<String>> = sqlx::query_scalar(
                "SELECT task_id FROM approvals WHERE run_id = ? AND kind = 'file_conflict_override' AND status = 'pending'",
            ).bind(run_id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?;
            let has_pending_conflict_override = !pending_override_rows.is_empty();
            let has_unscoped_conflict_override = pending_override_rows.iter().any(|t| t.is_none());
            let pending_override_tasks: HashSet<String> = pending_override_rows.into_iter().flatten().collect();

            let is_task_merge_or_conflict_blocked = |tid: &str| -> bool {
                has_unscoped_conflict_override
                    || pending_merge_task_ids.contains(tid)
                    || resolving_conflict_tasks.contains(tid)
                    || escalated_conflict_tasks.contains(tid)
                    || pending_override_tasks.contains(tid)
            };

            let active_decomposing_jobs: HashSet<String> = sqlx::query_scalar(
                "SELECT task_id FROM runtime_jobs WHERE run_id = ? AND job_kind = 'decompose' AND status IN ('pending', 'running')",
            ).bind(run_id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?.into_iter().collect();
            let blocked_by_decomposing = expand_blocked_by_decomposing_tx(&mut conn, &run.workspace_id, &active_decomposing_jobs).await?;

            let run_decomposing: bool = sqlx::query_scalar::<_, i64>(
                "SELECT decomposing FROM run_runtime_state WHERE run_id = ?",
            ).bind(run_id).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)?.is_some_and(|v| v != 0);

            let step_index_by_task: HashMap<String, usize> = steps
                .iter()
                .enumerate()
                .map(|(idx, s)| (s.task_id.clone(), idx))
                .collect();
            let mut prereqs_by_task: HashMap<String, BTreeSet<String>> = HashMap::with_capacity(steps.len());
            for s in &steps { prereqs_by_task.insert(s.task_id.clone(), BTreeSet::new()); }
            for planned in &run.compiled_plan.tasks {
                if let Some(set) = prereqs_by_task.get_mut(&planned.task_id) {
                    for dep in &planned.depends_on_task_ids {
                        if step_index_by_task.contains_key(dep.as_str()) { set.insert(dep.clone()); }
                    }
                }
            }
            for row in sqlx::query(
                "SELECT from_task_id, to_task_id FROM task_edges WHERE workspace_id = ?",
            ).bind(&run.workspace_id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)? {
                let parent_id = row.s("from_task_id");
                let child_id = row.s("to_task_id");
                if step_index_by_task.contains_key(parent_id.as_str()) && step_index_by_task.contains_key(child_id.as_str())
                    && let Some(set) = prereqs_by_task.get_mut(&parent_id)
                { set.insert(child_id); }
            }
            for row in sqlx::query(
                "SELECT id, parent_task_id FROM tasks WHERE workspace_id = ? AND status <> 'cancelled' AND parent_task_id IS NOT NULL",
            ).bind(&run.workspace_id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)? {
                let child_id = row.s("id");
                if let Some(parent_id) = row.os("parent_task_id")
                    && step_index_by_task.contains_key(parent_id.as_str()) && step_index_by_task.contains_key(child_id.as_str())
                    && let Some(set) = prereqs_by_task.get_mut(&parent_id)
                { set.insert(child_id); }
            }

            // Batch-load task statuses once for all Blocked/Backlog candidate steps to eliminate N+1 reads.
            let candidate_task_ids: Vec<String> = steps
                .iter()
                .filter(|s| matches!(s.status, TaskStatus::Blocked | TaskStatus::Backlog) && s.started_at.is_none())
                .map(|s| s.task_id.clone())
                .collect();
            let candidate_task_statuses = if candidate_task_ids.is_empty() {
                HashMap::new()
            } else {
                load_task_statuses_by_ids_tx(&mut conn, None, &candidate_task_ids).await?
            };

            let now_str = fmt_dt(Utc::now());
            loop {
                let mut made_progress = false;
                let mut status_transitions: Vec<(usize, TaskStatus)> = Vec::new();
                for idx in 0..steps.len() {
                    let step_status = steps[idx].status;
                    if !matches!(step_status, TaskStatus::Blocked | TaskStatus::Backlog) { continue; }
                    if steps[idx].started_at.is_some() { continue; }
                    if blocked_by_decomposing.contains(&steps[idx].task_id) { continue; }

                    let all_prereqs_ready = prereqs_by_task.get(&steps[idx].task_id).is_none_or(|deps| {
                        deps.iter().all(|dep| {
                            step_index_by_task.get(dep.as_str()).is_none_or(|&dep_idx| {
                                matches!(steps[dep_idx].status, TaskStatus::Done | TaskStatus::Cancelled)
                                    && !is_task_merge_or_conflict_blocked(dep)
                            })
                        })
                    });
                    if !all_prereqs_ready { continue; }

                    let step_id = steps[idx].id.clone();
                    let task_id = steps[idx].task_id.clone();
                    let task_status_opt = candidate_task_statuses.get(&task_id).map(String::as_str);
                    if let Some(ts) = task_status_opt
                        && matches!(ts, "done" | "cancelled")
                    {
                        sqlx::query(
                            "UPDATE run_steps SET status = ?, finished_at = COALESCE(finished_at, ?) WHERE id = ?",
                        ).bind(ts).bind(&now_str).bind(&step_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                        events.push(
                            insert_audit_tx(
                                &mut conn, &run.workspace_id, Some(run_id), Some(&task_id), None, "task.updated", "system",
                                json!({ "status": ts, "previous_status": step_status, "reason": "prerequisites_unlocked" }),
                            ).await?,
                        );
                        let next_status = if ts == "done" { TaskStatus::Done } else { TaskStatus::Cancelled };
                        status_transitions.push((idx, next_status));
                        made_progress = true;
                        continue;
                    }

                    let step_upd = sqlx::query(
                        "UPDATE run_steps SET status = 'ready' WHERE id = ? AND status IN ('blocked', 'backlog')",
                    ).bind(&step_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                    if step_upd.rows_affected() > 0 {
                        let task_upd = sqlx::query(
                            "UPDATE tasks SET status = 'ready', kanban_column = 'ready', assigned_agent_id = NULL, version = version + 1, updated_at = ? WHERE id = ? AND status IN ('blocked', 'backlog', 'ready')",
                        ).bind(&now_str).bind(&task_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                        if (task_upd.rows_affected() > 0 && task_status_opt != Some("ready")) || step_upd.rows_affected() > 0 {
                            let prev_status = task_status_opt.filter(|s| *s != "ready").unwrap_or(step_status.as_str());
                            events.push(
                                insert_audit_tx(
                                    &mut conn, &run.workspace_id, Some(run_id), Some(&task_id), None, "task.updated", "system",
                                    json!({ "status": TaskStatus::Ready, "previous_status": prev_status, "reason": "prerequisites_unlocked" }),
                                ).await?,
                            );
                        }
                        if unlocked_seen.insert(task_id.clone()) { newly_unlocked.push(task_id); }
                        status_transitions.push((idx, TaskStatus::Ready));
                        made_progress = true;
                    }
                }

                for (idx, next_status) in status_transitions {
                    steps[idx].status = next_status;
                }
                if !made_progress { break; }
            }

            let all_done = steps.iter().all(|s| matches!(s.status, TaskStatus::Done | TaskStatus::Cancelled));
            let has_pending_merge = !pending_merge_task_ids.is_empty();
            let has_resolving_conflict = !resolving_conflict_tasks.is_empty();
            let has_escalated_conflict = !escalated_conflict_tasks.is_empty();

            if all_done && !has_pending_merge && !has_resolving_conflict && !has_escalated_conflict && !has_pending_conflict_override && !run_decomposing {
                sqlx::query("UPDATE workflow_runs SET status = 'completed', finished_at = ? WHERE id = ?").bind(fmt_dt(Utc::now())).bind(run_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                events.push(insert_audit_tx(&mut conn, &run.workspace_id, Some(run_id), None, None, "run.completed", "system", json!({ "task_count": run.compiled_plan.included_task_ids.len() })).await?);
                return Ok((load_run_tx(&mut conn, run_id).await?, newly_unlocked));
            }

            let has_runnable = steps.iter().any(|s| matches!(s.status, TaskStatus::Ready | TaskStatus::Claimed | TaskStatus::Running));
            let has_in_review = steps.iter().any(|s| s.status == TaskStatus::InReview);
            let has_active_done_merge = pending_merge_task_ids.iter().any(|tid| {
                step_index_by_task.get(tid.as_str()).is_some_and(|&idx| steps[idx].status == TaskStatus::Done)
            });

            if !has_runnable && !has_resolving_conflict {
                if has_escalated_conflict || has_pending_conflict_override {
                    if run.status != RunStatus::WaitingApproval {
                        let updated = transition_run_status_tx(&mut conn, &run, RunStatus::WaitingApproval, Some("worktree_merge_conflict"), &mut events).await?;
                        return Ok((updated, newly_unlocked));
                    }
                } else if has_in_review && !has_active_done_merge {
                    if run.status != RunStatus::WaitingApproval {
                        let updated = transition_run_status_tx(&mut conn, &run, RunStatus::WaitingApproval, None, &mut events).await?;
                        return Ok((updated, newly_unlocked));
                    }
                } else if run.status == RunStatus::WaitingApproval {
                    let updated = transition_run_status_tx(&mut conn, &run, RunStatus::Running, None, &mut events).await?;
                    return Ok((updated, newly_unlocked));
                }
            } else if run.status == RunStatus::WaitingApproval {
                let updated = transition_run_status_tx(&mut conn, &run, RunStatus::Running, None, &mut events).await?;
                return Ok((updated, newly_unlocked));
            }

            Ok((run, newly_unlocked))
        })
    }

    pub async fn list_ready_tasks(&self, workspace_id: &str, run_id: Option<&str>, preferred_provider: Option<AgentProvider>, limit: Option<usize>) -> LokiroResult<Vec<TaskNode>> {
        let mut tasks = if let Some(rid) = run_id {
            sqlx::query(
                "SELECT t.* FROM tasks t INNER JOIN run_steps rs ON rs.task_id = t.id WHERE t.workspace_id = ? AND rs.run_id = ? AND rs.status = 'ready' AND t.status = 'ready' ORDER BY t.priority DESC, t.created_at ASC",
            ).bind(workspace_id).bind(rid).fetch_all(&self.pool).await.map_err(map_sqlx_err)?.iter().map(row_to_task).collect::<LokiroResult<Vec<_>>>()?
        } else { self.list_tasks(workspace_id, Some(TaskStatus::Ready)).await? };

        if let Some(prov) = preferred_provider { tasks.retain(|t| t.preferred_provider.is_none() || t.preferred_provider == Some(prov)); }
        if let Some(lim) = limit { tasks.truncate(lim); }
        Ok(tasks)
    }

    pub async fn claim_task_atomic(&self, workspace_id: &str, run_id: Option<&str>, task_id: &str, agent_id: &str, lease_ttl_seconds: Option<u64>) -> LokiroResult<ClaimedTaskResult> {
        let now = Utc::now();
        let now_str = fmt_dt(now);
        let ttl_secs = lease_ttl_seconds.unwrap_or(300).clamp(1, 3600) as i64;
        let expires_at = now + ChronoDuration::seconds(ttl_secs);

        in_tx!(self, conn, events, {
            let agent = row_to_agent(
                &sqlx::query("SELECT * FROM agents WHERE id = ? AND workspace_id = ?").bind(agent_id).bind(workspace_id).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)?
                    .ok_or_else(|| LokiroError::NotFound(format!("agent '{agent_id}'")))?,
            )?;
            if !matches!(agent.status, AgentStatus::Idle | AgentStatus::Busy) {
                return Err(LokiroError::Conflict(format!("agent '{agent_id}' is {:?} and cannot claim tasks", agent.status)));
            }

            let effective_run_id =
                resolve_active_run_for_task_tx(&mut conn, workspace_id, task_id, run_id, true).await?;

            if let Some(ref rid) = effective_run_id {
                let run = row_to_run(
                    &sqlx::query("SELECT * FROM workflow_runs WHERE id = ? AND workspace_id = ?").bind(rid).bind(workspace_id).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)?
                        .ok_or_else(|| LokiroError::NotFound(format!("workflow run '{rid}'")))?,
                )?;
                if run.status != RunStatus::Running {
                    return Err(LokiroError::Conflict(format!("workflow run '{rid}' is {:?}, not running", run.status)));
                }
                let step = row_to_run_step(
                    &sqlx::query("SELECT * FROM run_steps WHERE run_id = ? AND task_id = ?").bind(rid).bind(task_id).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)?.ok_or_else(|| {
                            LokiroError::NotFound(format!("run step for task '{task_id}' in run '{rid}'"))
                        })?,
                )?;
                if step.status != TaskStatus::Ready || step.agent_id.is_some() {
                    return Err(LokiroError::Conflict(format!("run step for task '{task_id}' is not ready (status: {:?})", step.status)));
                }
            }

            let task = load_task_tx(&mut conn, task_id, Some(workspace_id)).await?;
            if task.status != TaskStatus::Ready || task.assigned_agent_id.is_some() {
                return Err(LokiroError::Conflict(format!("task '{task_id}' is not ready for claiming (status: {:?})", task.status)));
            }

            if let Some(uid) = sqlx::query_scalar::<_, String>(
                "SELECT t.id FROM task_edges e INNER JOIN tasks t ON t.id = e.to_task_id WHERE e.workspace_id = ? AND e.from_task_id = ? AND e.kind IN ('hard_dependency', 'artifact_handoff') AND t.status NOT IN ('done', 'cancelled') LIMIT 1",
            ).bind(workspace_id).bind(task_id).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)?
            { return Err(LokiroError::Conflict(format!("task '{task_id}' has unmet child prerequisite task '{uid}'"))); }

            let mut acquired_leases = Vec::new();
            if task.isolation_mode == IsolationMode::SharedLock {
                let claim_patterns: Vec<String> = if task.write_scope.is_empty() {
                    vec!["**/*".to_string()]
                } else { task.write_scope.iter().map(|p| normalize_scope_pattern(p)).collect() };

                for row in &sqlx::query(
                    "SELECT * FROM file_leases WHERE workspace_id = ? AND task_id <> ? AND released_at IS NULL AND expires_at > ?",
                ).bind(workspace_id).bind(task_id).bind(&now_str).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?
                {
                    let lease = row_to_lease(row)?;
                    if scopes_overlap(&claim_patterns, std::slice::from_ref(&lease.glob_pattern)) {
                        return Err(LokiroError::LeaseDenied(format!("write_scope {:?} overlaps active lease '{}' held by agent '{}' on task '{}'", claim_patterns, lease.glob_pattern, lease.agent_id, lease.task_id)));
                    }
                }

                for pattern in claim_patterns {
                    let lease = FileLease {
                        id: Uuid::new_v4().to_string(), workspace_id: workspace_id.to_string(), run_id: effective_run_id.clone(), task_id: task_id.to_string(),
                        agent_id: agent_id.to_string(), glob_pattern: pattern, exclusive: true, acquired_at: now, expires_at,
                    };
                    sqlx::query(
                        "INSERT INTO file_leases (id, workspace_id, run_id, task_id, agent_id, glob_pattern, exclusive, acquired_at, expires_at, released_at) VALUES (?, ?, ?, ?, ?, ?, 1, ?, ?, NULL)",
                    ).bind(&lease.id).bind(&lease.workspace_id).bind(&lease.run_id).bind(&lease.task_id).bind(&lease.agent_id).bind(&lease.glob_pattern).bind(fmt_dt(lease.acquired_at)).bind(fmt_dt(lease.expires_at)).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                    acquired_leases.push(lease);
                }
            }

            let upd_task = sqlx::query(
                "UPDATE tasks SET status = 'claimed', kanban_column = 'claimed', assigned_agent_id = ?, version = version + 1, updated_at = ? WHERE id = ? AND workspace_id = ? AND status = 'ready' AND assigned_agent_id IS NULL",
            ).bind(agent_id).bind(&now_str).bind(task_id).bind(workspace_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
            if upd_task.rows_affected() != 1 { return Err(LokiroError::Conflict(format!("task '{task_id}' was claimed concurrently"))); }

            let updated_step = if let Some(ref rid) = effective_run_id {
                let upd_step = sqlx::query(
                    "UPDATE run_steps SET status = 'running', agent_id = ?, started_at = ? WHERE run_id = ? AND task_id = ? AND status = 'ready' AND agent_id IS NULL",
                ).bind(agent_id).bind(&now_str).bind(rid).bind(task_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                if upd_step.rows_affected() != 1 {
                    return Err(LokiroError::Conflict(format!("run step for task '{task_id}' was claimed concurrently")));
                }
                Some(row_to_run_step(&sqlx::query("SELECT * FROM run_steps WHERE run_id = ? AND task_id = ?").bind(rid).bind(task_id).fetch_one(&mut *conn).await.map_err(map_sqlx_err)?)?)
            } else { None };

            sqlx::query(
                "UPDATE agents SET status = 'busy', current_task_id = ?, last_heartbeat_at = ? WHERE id = ?",
            ).bind(task_id).bind(&now_str).bind(agent_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            let updated_task = load_task_tx(&mut conn, task_id, None).await?;
            let ev = insert_audit_tx(
                &mut conn, workspace_id, effective_run_id.as_deref(), Some(task_id), Some(agent_id), "task.claimed", &format!("agent:{agent_id}"), json!({ "isolation_mode": updated_task.isolation_mode, "leases_acquired": acquired_leases.len() }),
            ).await?;
            events.push(ev.clone());

            Ok(ClaimedTaskResult { task: updated_task, run_step: updated_step, leases: acquired_leases, audit_event: ev })
        })
    }

    pub async fn claim_next_ready_task(
        &self, workspace_id: &str, run_id: Option<&str>, agent_id: &str, preferred_provider: Option<AgentProvider>, lease_ttl_seconds: Option<u64>,
    ) -> LokiroResult<Option<ClaimedTaskResult>> {
        for candidate in self.list_ready_tasks(workspace_id, run_id, preferred_provider, None).await?
        {
            match self.claim_task_atomic(workspace_id, run_id, &candidate.id, agent_id, lease_ttl_seconds).await
            { Ok(claimed) => return Ok(Some(claimed)), Err(LokiroError::Conflict(_)) | Err(LokiroError::LeaseDenied(_)) => continue, Err(e) => return Err(e) }
        }
        Ok(None)
    }

    pub async fn report_task_progress(&self, workspace_id: &str, run_id: Option<&str>, task_id: &str, agent_id: &str, percent: Option<u8>, message: &str) -> LokiroResult<AuditEvent> {
        let now_str = fmt_dt(Utc::now());
        in_tx!(self, conn, events, {
            let current_status_str: String =
                sqlx::query_scalar("SELECT status FROM tasks WHERE id = ? AND workspace_id = ?").bind(task_id).bind(workspace_id).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)?
                    .ok_or_else(|| LokiroError::NotFound(format!("task '{task_id}'")))?;
            let current_status = TaskStatus::from_str(&current_status_str)?;
            if matches!(
                current_status,
                TaskStatus::InReview | TaskStatus::Done | TaskStatus::Failed | TaskStatus::Cancelled
            ) {
                return Err(LokiroError::Conflict(format!("task '{task_id}' is already {:?} and cannot accept active progress updates", current_status)));
            }

            let effective_run_id =
                resolve_active_run_for_task_tx(&mut conn, workspace_id, task_id, run_id, false).await?;
            let transitioned_to_running = if current_status == TaskStatus::Claimed {
                let upd = sqlx::query(
                    "UPDATE tasks SET status = 'running', kanban_column = 'running', version = version + 1, updated_at = ? WHERE id = ? AND workspace_id = ? AND status = 'claimed'",
                ).bind(&now_str).bind(task_id).bind(workspace_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                if let Some(ref rid) = effective_run_id {
                    sqlx::query(
                        "UPDATE run_steps SET status = 'running', started_at = COALESCE(started_at, ?) WHERE run_id = ? AND task_id = ? AND status = 'claimed'",
                    ).bind(&now_str).bind(rid).bind(task_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                }
                upd.rows_affected() > 0
            } else {
                false
            };

            sqlx::query("UPDATE agents SET last_heartbeat_at = ? WHERE id = ?").bind(&now_str).bind(agent_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            let mut payload = json!({ "percent": percent, "message": message });
            if transitioned_to_running { payload["status"] = json!(TaskStatus::Running); payload["transitioned_to_running"] = json!(true); }

            let ev = insert_audit_tx(&mut conn, workspace_id, effective_run_id.as_deref(), Some(task_id), Some(agent_id), "task.progress", &format!("agent:{agent_id}"), payload).await?;
            events.push(ev.clone());
            Ok(ev)
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn submit_task_handoff(
        &self, workspace_id: &str, run_id: Option<&str>, task_id: &str, agent_id: &str, handoff_summary: &str, diff_summary: Option<&str>, requires_approval: bool,
    ) -> LokiroResult<HandoffResult> {
        let now = Utc::now();
        let now_str = fmt_dt(now);

        let (mut handoff, effective_run_id) = in_tx!(self, conn, events, {
            let task = load_task_tx(&mut conn, task_id, Some(workspace_id)).await?;
            let effective_run_id =
                resolve_active_run_for_task_tx(&mut conn, workspace_id, task_id, run_id, false).await?;
            let run_opt = if let Some(ref rid) = effective_run_id {
                sqlx::query("SELECT * FROM workflow_runs WHERE id = ?").bind(rid).fetch_optional(&mut *conn)
                    .await.map_err(map_sqlx_err)?.as_ref().map(row_to_run).transpose()?
            } else { None };

            if let Some(ref r) = run_opt
                && matches!(r.status, RunStatus::Cancelled | RunStatus::Failed | RunStatus::Completed)
            { return Err(LokiroError::Conflict(format!("workflow run '{}' is already {:?} and cannot accept task handoff", r.id, r.status))); }
            if matches!(task.status, TaskStatus::Done | TaskStatus::Cancelled) {
                return Err(LokiroError::Conflict(format!("task '{task_id}' is already {:?} and cannot accept another handoff", task.status)));
            }
            if matches!(task.status, TaskStatus::Claimed | TaskStatus::Running)
                && let Some(ref owner) = task.assigned_agent_id
                && owner != agent_id
            { return Err(LokiroError::Conflict(format!("task '{task_id}' is currently assigned to agent '{owner}', not '{agent_id}'"))); }

            let in_human_confirm_gate = run_opt.as_ref().is_some_and(|r| { r.compiled_plan.human_confirm_task_ids.iter().any(|id| id == task_id) });
            let is_leaf_case = run_opt.as_ref().is_some_and(|r| r.compiled_plan.leaf_task_ids.iter().any(|id| id == task_id));
            let needs_approval = requires_approval
                || matches!(task.approval_policy, ApprovalPolicy::OnComplete | ApprovalPolicy::Always)
                || in_human_confirm_gate;
            let next_status = if needs_approval { TaskStatus::InReview } else { TaskStatus::Done };

            if task.status == TaskStatus::InReview && needs_approval {
                let existing_pending: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM approvals WHERE workspace_id = ? AND task_id = ? AND kind = 'task_completion' AND status = 'pending'",
                ).bind(workspace_id).bind(task_id).fetch_one(&mut *conn).await.map_err(map_sqlx_err)?;
                if existing_pending > 0 { return Err(LokiroError::Conflict(format!("task '{task_id}' is already in_review with a pending approval"))); }
            }

            sqlx::query(
                "UPDATE tasks SET status = ?, kanban_column = ?, version = version + 1, updated_at = ? WHERE id = ?",
            ).bind(next_status.as_str()).bind(next_status.as_str()).bind(&now_str).bind(task_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            if let Some(ref rid) = effective_run_id {
                sqlx::query(
                    "UPDATE run_steps SET status = ?, handoff_summary = ?, diff_summary = COALESCE(?, diff_summary), finished_at = ? WHERE run_id = ? AND task_id = ?",
                ).bind(next_status.as_str()).bind(handoff_summary).bind(diff_summary).bind((!needs_approval).then_some(&now_str)).bind(rid).bind(task_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
            }

            sqlx::query("UPDATE file_leases SET released_at = ? WHERE task_id = ? AND released_at IS NULL").bind(&now_str).bind(task_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            sqlx::query(
                "UPDATE agents SET status = 'idle', current_task_id = NULL, last_heartbeat_at = ? WHERE current_task_id = ? OR (id = ? AND current_task_id IS NULL)",
            ).bind(&now_str).bind(task_id).bind(agent_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            events.push(
                insert_audit_tx(
                    &mut conn, workspace_id, effective_run_id.as_deref(), Some(task_id), Some(agent_id), "task.handoff", &format!("agent:{agent_id}"),
                    json!({ "status": next_status, "task_status": next_status, "handoff_summary": handoff_summary, "diff_summary": diff_summary }),
                ).await?,
            );

            let mut approval_id = None;
            let mut unlocked = Vec::new();
            if needs_approval {
                let approval_title = if in_human_confirm_gate {
                    format!("Human Confirmation Required: '{}'", task.title)
                } else { format!("Review completion of '{}'", task.title) };
                let approval = ApprovalRequest {
                    id: Uuid::new_v4().to_string(), workspace_id: workspace_id.to_string(), run_id: effective_run_id.clone(), task_id: Some(task_id.to_string()),
                    agent_id: Some(agent_id.to_string()), kind: ApprovalKind::TaskCompletion, title: approval_title, description: handoff_summary.to_string(),
                    payload: json!({ "handoff_summary": handoff_summary, "diff_summary": diff_summary, "is_leaf": is_leaf_case, "human_confirm_gate": in_human_confirm_gate }),
                    status: ApprovalStatus::Pending, decided_by: None, decision_note: None, created_at: now, decided_at: None,
                };
                insert_approval_tx(&mut conn, &approval).await?;
                events.push(
                    insert_audit_tx(
                        &mut conn, workspace_id, effective_run_id.as_deref(), Some(task_id), Some(agent_id), "approval.requested", &format!("agent:{agent_id}"), json!({ "approval_id": approval.id, "kind": approval.kind, "title": approval.title }),
                    ).await?,
                );
                approval_id = Some(approval.id);
            } else if effective_run_id.is_none() {
                unlocked = unlock_ready_downstream_tx(&mut conn, workspace_id, task_id, now, &mut events).await?;
            } else {
                events.push(
                    insert_audit_tx(
                        &mut conn, workspace_id, effective_run_id.as_deref(), Some(task_id), Some(agent_id), "run.step_completed", &format!("agent:{agent_id}"),
                        json!({ "status": TaskStatus::Done, "task_status": TaskStatus::Done, "diff_summary": diff_summary, "handoff_summary": handoff_summary }),
                    ).await?,
                );
            }

            Ok((HandoffResult { task_status: next_status, unlocked_downstream_task_ids: unlocked, approval_id }, effective_run_id))
        })?;

        if let Some(ref rid) = effective_run_id {
            let (_updated_run, unlocked_ids) = self.advance_run_with_unlocked(rid).await?;
            if !matches!(handoff.task_status, TaskStatus::InReview) {
                handoff.unlocked_downstream_task_ids = unlocked_ids;
            }
        }
        Ok(handoff)
    }

    pub async fn release_or_fail_task(&self, workspace_id: &str, run_id: Option<&str>, task_id: &str, agent_id: &str, fail: bool, reason: &str) -> LokiroResult<(TaskStatus, Vec<String>)> {
        let now_str = fmt_dt(Utc::now());
        let (status, released_ids, effective_run_id, transitioned) = in_tx!(self, conn, events, {
            let task = load_task_tx(&mut conn, task_id, Some(workspace_id)).await?;
            let effective_run_id =
                resolve_active_run_for_task_tx(&mut conn, workspace_id, task_id, run_id, false).await?;
            let run_opt = if let Some(ref rid) = effective_run_id {
                sqlx::query("SELECT * FROM workflow_runs WHERE id = ?").bind(rid).fetch_optional(&mut *conn)
                    .await.map_err(map_sqlx_err)?.as_ref().map(row_to_run).transpose()?
            } else { None };

            let released_ids: Vec<String> = sqlx::query_scalar(
                "SELECT id FROM file_leases WHERE task_id = ? AND agent_id = ? AND released_at IS NULL",
            ).bind(task_id).bind(agent_id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?;

            sqlx::query(
                "UPDATE file_leases SET released_at = ? WHERE task_id = ? AND agent_id = ? AND released_at IS NULL",
            ).bind(&now_str).bind(task_id).bind(agent_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            sqlx::query(
                "UPDATE agents SET status = 'idle', current_task_id = NULL, last_heartbeat_at = ? WHERE id = ? AND (current_task_id = ? OR current_task_id IS NULL)",
            ).bind(&now_str).bind(agent_id).bind(task_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            if matches!(task.status, TaskStatus::Done | TaskStatus::Cancelled | TaskStatus::InReview) || task
                .assigned_agent_id.as_deref().is_some_and(|owner| owner != agent_id)
                || run_opt.as_ref().is_some_and(|r| { matches!(r.status, RunStatus::Cancelled | RunStatus::Completed | RunStatus::Failed) })
            { return Ok((task.status, released_ids, effective_run_id, false)); }

            let next_status = if fail { TaskStatus::Failed } else { TaskStatus::Ready };
            sqlx::query(
                "UPDATE tasks SET status = ?, kanban_column = ?, assigned_agent_id = NULL, version = version + 1, updated_at = ? WHERE id = ? AND workspace_id = ?",
            ).bind(next_status.as_str()).bind(next_status.as_str()).bind(&now_str).bind(task_id).bind(workspace_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            if let Some(ref rid) = effective_run_id {
                if fail {
                    sqlx::query(
                        "UPDATE run_steps SET status = 'failed', error_message = ?, finished_at = ? WHERE run_id = ? AND task_id = ?",
                    ).bind(reason).bind(&now_str).bind(rid).bind(task_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                } else {
                    sqlx::query(
                        "UPDATE run_steps SET status = 'ready', agent_id = NULL, started_at = NULL, finished_at = NULL, error_message = NULL WHERE run_id = ? AND task_id = ?",
                    ).bind(rid).bind(task_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                }
            }

            events.push(
                insert_audit_tx(
                    &mut conn, workspace_id, effective_run_id.as_deref(), Some(task_id), Some(agent_id), if fail { "task.failed" } else { "task.released" },
                    &format!("agent:{agent_id}"), json!({ "reason": reason, "status": next_status, "released_lease_ids": released_ids }),
                ).await?,
            );

            Ok((next_status, released_ids, effective_run_id, true))
        })?;

        if transitioned && let Some(ref rid) = effective_run_id { let _ = self.advance_run(rid).await?; }
        Ok((status, released_ids))
    }
}
