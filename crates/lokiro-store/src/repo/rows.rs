use std::collections::{BTreeSet, HashMap, HashSet};
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sqlx::sqlite::SqliteRow;
use sqlx::{Row, SqliteConnection};
use uuid::Uuid;

use lokiro_core::{
    AgentInfo, ApprovalRequest, AuditEvent, ConnectorProfile, ContextPatchProposal, DiscussionChannel, DiscussionMessage, FileLease, LlmUsageRecord, LokiroError, LokiroResult,
    MAX_CHILDREN_PER_PARENT, MasterContextDoc, MasterContextRevision, RunMode, RunStatus, RunStep, TaskAuthorType, TaskEdge, TaskNode, TaskStatus, WorkflowRun, Workspace,
};

use super::{ PendingWorktreeMergeRecord, RunRuntimeState, RuntimeJob, SharedSessionRecord, WorktreeMergeConflictRecord };
use crate::db::{fmt_dt, map_sqlx_err, parse_dt};

pub(super) trait RowExt {
    fn s(&self, col: &str) -> String;
    fn os(&self, col: &str) -> Option<String>;
    fn dt(&self, col: &str) -> LokiroResult<DateTime<Utc>>;
    fn odt(&self, col: &str) -> LokiroResult<Option<DateTime<Utc>>>;
    fn json<T: DeserializeOwned>(&self, col: &str) -> LokiroResult<T>;
    fn parsed<T: FromStr<Err = LokiroError>>(&self, col: &str) -> LokiroResult<T>;
    fn oparsed<T: FromStr<Err = LokiroError>>(&self, col: &str) -> LokiroResult<Option<T>>;
    fn b(&self, col: &str) -> bool;
}

impl RowExt for SqliteRow {
    fn s(&self, col: &str) -> String { self.get(col) }
    fn os(&self, col: &str) -> Option<String> { self.get(col) }
    fn dt(&self, col: &str) -> LokiroResult<DateTime<Utc>> { parse_dt(&self.get::<String, _>(col)) }
    fn odt(&self, col: &str) -> LokiroResult<Option<DateTime<Utc>>> { self.get::<Option<String>, _>(col).as_deref().map(parse_dt).transpose() }
    fn json<T: DeserializeOwned>(&self, col: &str) -> LokiroResult<T> {
        let raw: String = self.get(col);
        serde_json::from_str(&raw).map_err(|e| LokiroError::Storage(format!("invalid JSON in '{col}': {e}")))
    }
    fn parsed<T: FromStr<Err = LokiroError>>(&self, col: &str) -> LokiroResult<T> { T::from_str(self.get::<String, _>(col).as_str()) }
    fn oparsed<T: FromStr<Err = LokiroError>>(&self, col: &str) -> LokiroResult<Option<T>> {
        self.get::<Option<String>, _>(col).as_deref().map(T::from_str).transpose()
    }
    fn b(&self, col: &str) -> bool { self.get::<i64, _>(col) != 0 }
}

pub(super) fn to_json_string<T: serde::Serialize + ?Sized>(value: &T) -> LokiroResult<String> {
    serde_json::to_string(value).map_err(|e| LokiroError::Internal(e.to_string()))
}

pub(super) fn opt_u64(row: &SqliteRow, col: &str) -> Option<u64> { row.get::<Option<i64>, _>(col).map(|v| v.max(0) as u64) }

pub(super) fn truncate_repo_text(input: &str, max_bytes: usize) -> String { lokiro_core::truncate_utf8_bytes(input, max_bytes, "... [truncated]") }

#[allow(clippy::too_many_arguments)]
pub(super) async fn insert_audit_tx(
    conn: &mut SqliteConnection, workspace_id: &str, run_id: Option<&str>, task_id: Option<&str>, agent_id: Option<&str>, event_type: &str, actor: &str, payload: Value,
) -> LokiroResult<AuditEvent> {
    let id = Uuid::new_v4().to_string();
    let payload_json = to_json_string(&payload)?;
    let row = sqlx::query(
        "INSERT INTO audit_events (id, workspace_id, run_id, task_id, agent_id, event_type, actor, payload_json, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING seq, id, workspace_id, run_id, task_id, agent_id, event_type, actor, payload_json, created_at",
    ).bind(&id).bind(workspace_id).bind(run_id).bind(task_id).bind(agent_id).bind(event_type).bind(actor).bind(payload_json).bind(fmt_dt(Utc::now())).fetch_one(conn).await.map_err(map_sqlx_err)?;

    row_to_audit_event(&row)
}

pub(super) async fn insert_approval_tx(conn: &mut SqliteConnection, req: &ApprovalRequest) -> LokiroResult<()> {
    sqlx::query(
        "INSERT INTO approvals (id, workspace_id, run_id, task_id, agent_id, kind, title, description, payload_json, status, decided_by, decision_note, created_at, decided_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    ).bind(&req.id).bind(&req.workspace_id).bind(&req.run_id).bind(&req.task_id).bind(&req.agent_id).bind(req.kind.as_str()).bind(&req.title).bind(&req.description).bind(to_json_string(&req.payload)?).bind(req.status.as_str()).bind(&req.decided_by).bind(&req.decision_note).bind(fmt_dt(req.created_at)).bind(req.decided_at.map(fmt_dt)).execute(conn).await.map_err(map_sqlx_err)?;
    Ok(())
}

pub(super) async fn validate_parent_for_child_tx(
    conn: &mut SqliteConnection, workspace_id: &str, parent_task_id: &str, child_author_type: TaskAuthorType, exclude_child_id: &str,
) -> LokiroResult<(TaskNode, usize)> {
    let parent_row = sqlx::query("SELECT * FROM tasks WHERE id = ? AND workspace_id = ?").bind(parent_task_id).bind(workspace_id).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)?
        .ok_or_else(|| LokiroError::NotFound(format!("parent task '{parent_task_id}'")))?;
    let parent = row_to_task(&parent_row)?;

    if parent.status == TaskStatus::Cancelled {
        return Err(LokiroError::Validation(format!("cannot attach child node under cancelled task '{parent_task_id}'")));
    }
    if child_author_type == TaskAuthorType::Agent && parent.created_by_type != TaskAuthorType::Human
    {
        return Err(LokiroError::PolicyViolation(format!("agents can only create child nodes one layer beneath human-created tasks; '{parent_task_id}' was created by an agent")));
    }

    let existing_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(DISTINCT id) FROM tasks WHERE workspace_id = ? AND status <> 'cancelled' AND id <> ? AND (parent_task_id = ? OR id IN (SELECT to_task_id FROM task_edges WHERE workspace_id = ? AND from_task_id = ?))",
    ).bind(workspace_id).bind(exclude_child_id).bind(parent_task_id).bind(workspace_id).bind(parent_task_id).fetch_one(&mut *conn).await.map_err(map_sqlx_err)?;

    if existing_count >= MAX_CHILDREN_PER_PARENT as i64 {
        return Err(LokiroError::PolicyViolation(format!("parent task '{parent_task_id}' already has {existing_count} child nodes (max {MAX_CHILDREN_PER_PARENT} per layer)")));
    }

    Ok((parent, existing_count.max(0) as usize))
}

pub(super) async fn unlock_ready_downstream_tx(
    conn: &mut SqliteConnection, workspace_id: &str, completed_task_id: &str, now: DateTime<Utc>, events: &mut Vec<AuditEvent>,
) -> LokiroResult<Vec<String>> {
    let mut unlocked = BTreeSet::new();
    let candidate_rows = sqlx::query(
        "SELECT DISTINCT from_task_id FROM task_edges WHERE workspace_id = ? AND to_task_id = ?",
    ).bind(workspace_id).bind(completed_task_id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?;

    let now_str = fmt_dt(now);
    for row in candidate_rows {
        let parent_id = row.s("from_task_id");
        let unmet: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM task_edges e INNER JOIN tasks t ON t.id = e.to_task_id WHERE e.workspace_id = ? AND e.from_task_id = ? AND e.kind IN ('hard_dependency', 'artifact_handoff') AND t.status NOT IN ('done', 'cancelled')",
        ).bind(workspace_id).bind(&parent_id).fetch_one(&mut *conn).await.map_err(map_sqlx_err)?;

        if unmet == 0
            && let Some(prow) = sqlx::query(
                "SELECT title, status, version FROM tasks WHERE id = ? AND status IN ('backlog', 'blocked')",
            ).bind(&parent_id).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)?
        {
            let parent_title = prow.s("title");
            let prev_status = prow.s("status");
            let prev_version: i64 = prow.get("version");
            let upd = sqlx::query(
                "UPDATE tasks SET status = 'ready', kanban_column = 'ready', version = version + 1, updated_at = ? WHERE id = ? AND status IN ('backlog', 'blocked')",
            ).bind(&now_str).bind(&parent_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
            if upd.rows_affected() > 0 {
                events.push(
                    insert_audit_tx(
                        &mut *conn, workspace_id, None, Some(&parent_id), None, "task.updated", "system",
                        json!({ "title": parent_title, "status": TaskStatus::Ready, "previous_status": prev_status, "version": prev_version + 1, "reason": "prerequisites_satisfied", "completed_task_id": completed_task_id }),
                    ).await?,
                );
                unlocked.insert(parent_id);
            }
        }
    }

    Ok(unlocked.into_iter().collect())
}

pub(super) async fn cleanup_terminated_run_tx(
    conn: &mut SqliteConnection, run: &WorkflowRun, terminal_status: RunStatus, actor: &str, now_str: &str, events: &mut Vec<AuditEvent>,
) -> LokiroResult<()> {
    let empty_preserved = HashSet::new();
    cleanup_terminated_run_with_preserved_tx(conn, run, terminal_status, actor, now_str, &empty_preserved, events).await
}

pub(super) async fn cleanup_terminated_run_with_preserved_tx(
    conn: &mut SqliteConnection, run: &WorkflowRun, terminal_status: RunStatus, actor: &str, now_str: &str, preserved_task_ids: &HashSet<String>, events: &mut Vec<AuditEvent>,
) -> LokiroResult<()> {
    let run_id = run.id.as_str();
    let reason = if terminal_status == RunStatus::Failed { "workflow run failed" } else { "workflow run cancelled" };

    sqlx::query("UPDATE file_leases SET released_at = ? WHERE run_id = ? AND released_at IS NULL").bind(now_str).bind(run_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

    sqlx::query(
        "UPDATE approvals SET status = 'expired', decided_by = ?, decision_note = ?, decided_at = ? WHERE run_id = ? AND status = 'pending'",
    ).bind(actor).bind(reason).bind(now_str).bind(run_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

    let step_rows = sqlx::query(
        "SELECT * FROM run_steps WHERE run_id = ? AND status NOT IN ('done', 'failed', 'cancelled')",
    ).bind(run_id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?;

    // Retain `worktree_path` and `error_message` on `run_steps` for resume diagnostics.
    sqlx::query(
        "UPDATE run_steps SET status = 'cancelled', finished_at = COALESCE(finished_at, ?) WHERE run_id = ? AND status NOT IN ('done', 'failed', 'cancelled')",
    ).bind(now_str).bind(run_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

    let task_reset_sql = if terminal_status == RunStatus::Cancelled {
        "UPDATE tasks SET status = 'ready', kanban_column = 'ready', assigned_agent_id = NULL, version = version + 1, updated_at = ? WHERE id = ? AND workspace_id = ? AND status IN ('claimed', 'running', 'in_review', 'blocked')"
    } else { "UPDATE tasks SET status = 'ready', kanban_column = 'ready', assigned_agent_id = NULL, version = version + 1, updated_at = ? WHERE id = ? AND workspace_id = ? AND status IN ('claimed', 'running', 'in_review')" };

    for srow in &step_rows {
        let step = row_to_run_step(srow)?;
        if preserved_task_ids.contains(&step.task_id) {
            continue;
        }
        sqlx::query("UPDATE file_leases SET released_at = ? WHERE task_id = ? AND released_at IS NULL").bind(now_str).bind(&step.task_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

        sqlx::query(
            "UPDATE approvals SET status = 'expired', decided_by = ?, decision_note = ?, decided_at = ? WHERE task_id = ? AND run_id IS NULL AND kind <> 'context_patch' AND status = 'pending'",
        ).bind(actor).bind(reason).bind(now_str).bind(&step.task_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

        sqlx::query(
            "UPDATE agents SET status = 'idle', current_task_id = NULL, last_heartbeat_at = ? WHERE current_task_id = ?",
        ).bind(now_str).bind(&step.task_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

        let upd = sqlx::query(task_reset_sql).bind(now_str).bind(&step.task_id).bind(&run.workspace_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

        if upd.rows_affected() > 0 {
            events.push(insert_audit_tx( &mut *conn, &run.workspace_id, Some(run_id), Some(&step.task_id), step.agent_id.as_deref(), "task.released", actor, json!({ "reason": reason, "status": TaskStatus::Ready }), ).await?);
        }
    }

    sqlx::query(
        "UPDATE runtime_jobs SET status = 'cancelled', last_error = COALESCE(last_error, ?), updated_at = ?, finished_at = COALESCE(finished_at, ?) WHERE run_id = ? AND status IN ('pending', 'running')",
    ).bind(reason).bind(now_str).bind(now_str).bind(run_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

    sqlx::query("UPDATE run_runtime_state SET decomposing = 0, updated_at = ? WHERE run_id = ?").bind(now_str).bind(run_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

    Ok(())
}

pub(super) async fn resolve_active_run_for_task_tx(
    conn: &mut SqliteConnection, workspace_id: &str, task_id: &str, provided_run_id: Option<&str>, running_only: bool,
) -> LokiroResult<Option<String>> {
    if let Some(rid) = provided_run_id { return Ok(Some(rid.to_string())); }
    let query = if running_only {
        "SELECT rs.run_id FROM run_steps rs INNER JOIN workflow_runs wr ON wr.id = rs.run_id WHERE wr.workspace_id = ? AND rs.task_id = ? AND wr.status = 'running' ORDER BY wr.created_at DESC LIMIT 1"
    } else { "SELECT rs.run_id FROM run_steps rs INNER JOIN workflow_runs wr ON wr.id = rs.run_id WHERE wr.workspace_id = ? AND rs.task_id = ? AND wr.status IN ('running', 'waiting_approval', 'paused') ORDER BY wr.created_at DESC LIMIT 1" };
    sqlx::query_scalar(query).bind(workspace_id).bind(task_id).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)
}

pub(super) fn row_to_workspace(row: &SqliteRow) -> LokiroResult<Workspace> {
    let default_run_mode = row
        .try_get::<Option<String>, _>("default_run_mode")
        .ok()
        .flatten()
        .as_deref()
        .map(RunMode::from_str)
        .transpose()?
        .unwrap_or_default();
    let antigravity_project_id = row.try_get::<Option<String>, _>("antigravity_project_id").ok().flatten().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    Ok(Workspace {
        id: row.s("id"), name: row.s("name"), root_path: row.s("root_path"), description: row.os("description"), default_isolation: row.parsed("default_isolation")?,
        default_run_mode, antigravity_project_id, created_at: row.dt("created_at")?, updated_at: row.dt("updated_at")?,
    })
}

pub(super) fn row_to_doc(row: &SqliteRow) -> LokiroResult<MasterContextDoc> {
    Ok(MasterContextDoc {
        id: row.s("id"), workspace_id: row.s("workspace_id"), slug: row.s("slug"), title: row.s("title"), content: row.s("content"), version: row.get("version"),
        pinned: row.b("pinned"), tags: row.json("tags_json")?, updated_by: row.s("updated_by"), created_at: row.dt("created_at")?, updated_at: row.dt("updated_at")?,
    })
}

pub(super) fn row_to_revision(row: &SqliteRow) -> LokiroResult<MasterContextRevision> {
    Ok(MasterContextRevision { id: row.s("id"), doc_id: row.s("doc_id"), workspace_id: row.s("workspace_id"), version: row.get("version"), content: row.s("content"), summary: row.s("summary"), author: row.s("author"), created_at: row.dt("created_at")? })
}

pub(super) fn row_to_proposal(row: &SqliteRow) -> LokiroResult<ContextPatchProposal> {
    Ok(ContextPatchProposal {
        id: row.s("id"), workspace_id: row.s("workspace_id"), doc_id: row.s("doc_id"), base_version: row.get("base_version"), proposed_content: row.s("proposed_content"),
        diff_summary: row.s("diff_summary"), rationale: row.s("rationale"), proposer_agent_id: row.os("proposer_agent_id"), task_id: row.os("task_id"),
        status: row.parsed("status")?, reviewed_by: row.os("reviewed_by"), review_comment: row.os("review_comment"), created_at: row.dt("created_at")?, reviewed_at: row.odt("reviewed_at")?,
    })
}

pub(super) fn row_to_task(row: &SqliteRow) -> LokiroResult<TaskNode> {
    Ok(TaskNode {
        id: row.s("id"), workspace_id: row.s("workspace_id"), title: row.s("title"), description: row.s("description"), status: row.parsed("status")?,
        priority: row.get("priority"), isolation_mode: row.parsed("isolation_mode")?, approval_policy: row.parsed("approval_policy")?,
        discovery_policy: row.json("discovery_policy_json")?, write_scope: row.json("write_scope_json")?, read_scope: row.json("read_scope_json")?,
        context_doc_ids: row.json("context_doc_ids_json")?, assigned_agent_id: row.os("assigned_agent_id"), preferred_provider: row.oparsed("preferred_provider")?,
        created_by_type: row.parsed("created_by_type")?, created_by_id: row.s("created_by_id"), parent_task_id: row.os("parent_task_id"),
        kanban_column: row.s("kanban_column"), position_x: row.get("position_x"), position_y: row.get("position_y"), version: row.get("version"), metadata: row.json("metadata_json")?, created_at: row.dt("created_at")?, updated_at: row.dt("updated_at")?,
    })
}

pub(super) fn row_to_edge(row: &SqliteRow) -> LokiroResult<TaskEdge> {
    Ok(TaskEdge { id: row.s("id"), workspace_id: row.s("workspace_id"), from_task_id: row.s("from_task_id"), to_task_id: row.s("to_task_id"), kind: row.parsed("kind")?, condition: row.os("condition"), created_at: row.dt("created_at")? })
}

pub(super) fn row_to_run(row: &SqliteRow) -> LokiroResult<WorkflowRun> {
    let run_mode = row
        .try_get::<Option<String>, _>("run_mode")
        .ok()
        .flatten()
        .as_deref()
        .map(RunMode::from_str)
        .transpose()?
        .unwrap_or_default();
    Ok(WorkflowRun {
        id: row.s("id"), workspace_id: row.s("workspace_id"), plan_hash: row.s("plan_hash"), compiled_plan: row.json("compiled_plan_json")?, status: row.parsed("status")?,
        run_mode, triggered_by: row.s("triggered_by"), started_at: row.odt("started_at")?, finished_at: row.odt("finished_at")?, created_at: row.dt("created_at")?,
    })
}

pub(super) fn row_to_run_step(row: &SqliteRow) -> LokiroResult<RunStep> {
    Ok(RunStep {
        id: row.s("id"), run_id: row.s("run_id"), task_id: row.s("task_id"), agent_id: row.os("agent_id"), status: row.parsed("status")?, worktree_path: row.os("worktree_path"),
        diff_summary: row.os("diff_summary"), handoff_summary: row.os("handoff_summary"), error_message: row.os("error_message"), started_at: row.odt("started_at")?, finished_at: row.odt("finished_at")?,
    })
}

pub(super) fn row_to_agent(row: &SqliteRow) -> LokiroResult<AgentInfo> {
    Ok(AgentInfo {
        id: row.s("id"), workspace_id: row.s("workspace_id"), name: row.s("name"), provider: row.parsed("provider")?, transport: row.parsed("transport")?,
        status: row.parsed("status")?, capabilities: row.json("capabilities_json")?, current_task_id: row.os("current_task_id"),
        last_heartbeat_at: row.dt("last_heartbeat_at")?, metadata: row.json("metadata_json")?, registered_at: row.dt("registered_at")?,
    })
}

pub(super) fn row_to_lease(row: &SqliteRow) -> LokiroResult<FileLease> {
    Ok(FileLease {
        id: row.s("id"), workspace_id: row.s("workspace_id"), run_id: row.os("run_id"), task_id: row.s("task_id"), agent_id: row.s("agent_id"),
        glob_pattern: row.s("glob_pattern"), exclusive: row.b("exclusive"), acquired_at: row.dt("acquired_at")?, expires_at: row.dt("expires_at")?,
    })
}

pub(super) fn row_to_channel(row: &SqliteRow) -> LokiroResult<DiscussionChannel> {
    Ok(DiscussionChannel {
        id: row.s("id"), workspace_id: row.s("workspace_id"), run_id: row.os("run_id"), name: row.s("name"), topic: row.s("topic"),
        participant_task_ids: row.json("participant_task_ids_json")?, message_budget: row.get::<i64, _>("message_budget") as u32, created_at: row.dt("created_at")?,
    })
}

pub(super) fn row_to_message(row: &SqliteRow) -> LokiroResult<DiscussionMessage> {
    Ok(DiscussionMessage {
        id: row.s("id"), channel_id: row.s("channel_id"), workspace_id: row.s("workspace_id"), sender_id: row.s("sender_id"), sender_name: row.s("sender_name"),
        sender_type: row.parsed("sender_type")?, task_id: row.os("task_id"), content: row.s("content"), reply_to_id: row.os("reply_to_id"), created_at: row.dt("created_at")?,
    })
}

pub(super) fn row_to_approval(row: &SqliteRow) -> LokiroResult<ApprovalRequest> {
    Ok(ApprovalRequest {
        id: row.s("id"), workspace_id: row.s("workspace_id"), run_id: row.os("run_id"), task_id: row.os("task_id"), agent_id: row.os("agent_id"), kind: row.parsed("kind")?,
        title: row.s("title"), description: row.s("description"), payload: row.json("payload_json")?, status: row.parsed("status")?, decided_by: row.os("decided_by"),
        decision_note: row.os("decision_note"), created_at: row.dt("created_at")?, decided_at: row.odt("decided_at")?,
    })
}

pub(super) fn row_to_audit_event(row: &SqliteRow) -> LokiroResult<AuditEvent> {
    Ok(AuditEvent {
        seq: row.get("seq"), id: row.s("id"), workspace_id: row.s("workspace_id"), run_id: row.os("run_id"), task_id: row.os("task_id"), agent_id: row.os("agent_id"),
        event_type: row.s("event_type"), actor: row.s("actor"), payload: row.json("payload_json")?, created_at: row.dt("created_at")?,
    })
}

pub(super) fn row_to_connector_profile(row: &SqliteRow) -> LokiroResult<ConnectorProfile> {
    Ok(ConnectorProfile {
        id: row.s("id"), workspace_id: row.s("workspace_id"), name: row.s("name"), provider: row.parsed("provider")?, transport: row.parsed("transport")?,
        model: row.os("model"), effort: row.oparsed("effort")?, roles: row.json("roles_json")?, mcp_server_name: row.s("mcp_server_name"),
        custom_mcp_url: row.os("custom_mcp_url"), extra_config: row.json("extra_config_json")?, enabled: row.b("enabled"), created_at: row.dt("created_at")?, updated_at: row.dt("updated_at")?,
    })
}

pub(super) fn row_to_llm_usage_record(row: &SqliteRow) -> LokiroResult<LlmUsageRecord> {
    Ok(LlmUsageRecord {
        id: row.s("id"), workspace_id: row.s("workspace_id"), run_id: row.os("run_id"), task_id: row.os("task_id"), step_id: row.os("step_id"), agent_id: row.os("agent_id"),
        provider: row.parsed("provider")?, transport: row.parsed("transport")?, model: row.s("model"), phase: row.s("phase"),
        input_tokens: row.get::<i64, _>("input_tokens").max(0) as u64, cache_read_tokens: row.get::<i64, _>("cache_read_tokens").max(0) as u64,
        cache_write_tokens: row.get::<i64, _>("cache_write_tokens").max(0) as u64, output_tokens: row.get::<i64, _>("output_tokens").max(0) as u64,
        thinking_tokens: row.get::<i64, _>("thinking_tokens").max(0) as u64, context_window: opt_u64(row, "context_window"),
        context_used_tokens: opt_u64(row, "context_used_tokens"), ttft_ms: opt_u64(row, "ttft_ms"), streaming_ms: opt_u64(row, "streaming_ms"),
        duration_ms: row.get::<i64, _>("duration_ms").max(0) as u64, tool_calls_count: row.get::<i64, _>("tool_calls_count").max(0) as u64,
        tool_exec_ms: row.get::<i64, _>("tool_exec_ms").max(0) as u64, cost_usd: row.get("cost_usd"), cache_savings_usd: row.get("cache_savings_usd"), estimated: row.b("estimated"), metadata: row.json("metadata_json")?, created_at: row.dt("created_at")?,
    })
}

pub(super) fn row_to_run_runtime_state(row: &SqliteRow) -> LokiroResult<RunRuntimeState> {
    Ok(RunRuntimeState {
        run_id: row.s("run_id"), workspace_id: row.s("workspace_id"), dispatch_mode: row.parsed("dispatch_mode")?, decomposing: row.b("decomposing"),
        override_provider: row.oparsed("override_provider")?, override_model: row.os("override_model"), override_effort: row.oparsed("override_effort")?,
        recovery_attempts: row.get::<i64, _>("recovery_attempts").max(0) as u32, last_error: row.os("last_error"), updated_at: row.dt("updated_at")?,
    })
}

pub(super) fn row_to_runtime_job(row: &SqliteRow) -> LokiroResult<RuntimeJob> {
    Ok(RuntimeJob {
        id: row.s("id"), workspace_id: row.s("workspace_id"), run_id: row.os("run_id"), task_id: row.s("task_id"), job_kind: row.parsed("job_kind")?,
        status: row.parsed("status")?, provider: row.oparsed("provider")?, transport: row.oparsed("transport")?, agent_id: row.os("agent_id"),
        conversation_id: row.os("conversation_id"), model: row.os("model"), effort: row.oparsed("effort")?, attempt_count: row.get::<i64, _>("attempt_count").max(1) as u32,
        last_error: row.os("last_error"), payload_json: row.json("payload_json")?, started_at: row.dt("started_at")?, updated_at: row.dt("updated_at")?, finished_at: row.odt("finished_at")?,
    })
}

pub(super) fn row_to_pending_worktree_merge(row: &SqliteRow) -> LokiroResult<PendingWorktreeMergeRecord> {
    Ok(PendingWorktreeMergeRecord {
        run_id: row.s("run_id"), task_id: row.s("task_id"), repo_root: row.s("repo_root"), worktree_path: row.s("worktree_path"), branch: row.s("branch"), target_branch: row.s("target_branch"), created_at: row.dt("created_at")?,
    })
}

pub(super) fn row_to_shared_session(row: &SqliteRow) -> LokiroResult<SharedSessionRecord> {
    Ok(SharedSessionRecord {
        scope_key: row.s("scope_key"), parent_task_id: row.s("parent_task_id"), conversation_id: row.s("conversation_id"), provider: row.parsed("provider")?,
        transport: row.parsed("transport")?, model: row.os("model"), turns_json: row.json("turns_json")?, updated_at: row.dt("updated_at")?,
    })
}

pub(super) fn row_to_worktree_merge_conflict(row: &SqliteRow) -> LokiroResult<WorktreeMergeConflictRecord> {
    Ok(WorktreeMergeConflictRecord {
        id: row.s("id"), workspace_id: row.s("workspace_id"), run_id: row.s("run_id"), incoming_task_id: row.s("incoming_task_id"),
        incoming_agent_id: row.os("incoming_agent_id"), counterparty_task_id: row.os("counterparty_task_id"), counterparty_agent_id: row.os("counterparty_agent_id"),
        branch: row.s("branch"), target_branch: row.s("target_branch"), worktree_path: row.s("worktree_path"), conflicted_files: row.json("conflicted_files_json")?,
        conflict_channel_id: row.os("conflict_channel_id"), status: row.parsed("status")?, rounds_attempted: row.get::<i64, _>("rounds_attempted").max(0) as u32,
        resolved_merge_sha: row.os("resolved_merge_sha"), resolution_summary: row.os("resolution_summary"), last_error: row.os("last_error"), created_at: row.dt("created_at")?, updated_at: row.dt("updated_at")?, resolved_at: row.odt("resolved_at")?,
    })
}

/// Computes the deterministic, cycle-safe cascade deletion set starting from `root_task_id`
/// within a single workspace.
pub fn collect_cascade_delete_task_ids(root_task_id: &str, tasks: &[(String, Option<String>)], edges: &[(String, String)]) -> Vec<String> {
    let mut incoming_parents: HashMap<&str, HashSet<&str>> = HashMap::new();
    for (from_id, to_id) in edges { if from_id != to_id { incoming_parents.entry(to_id.as_str()).or_default().insert(from_id.as_str()); } }

    let mut delete_set: HashSet<String> = HashSet::from([root_task_id.to_string()]);
    let mut ordered = vec![root_task_id.to_string()];

    let mut changed = true;
    while changed {
        changed = false;
        for (id, parent_task_id) in tasks {
            if delete_set.contains(id.as_str()) { continue; }
            let should_delete = match parent_task_id.as_deref().filter(|pid| !pid.is_empty()) {
                Some(pid) => delete_set.contains(pid), None => incoming_parents.get(id.as_str()).is_some_and(|parents| { !parents.is_empty() && parents.iter().all(|p| delete_set.contains(*p)) }),
            };
            if should_delete { delete_set.insert(id.clone()); ordered.push(id.clone()); changed = true; }
        }
    }

    ordered
}
