use std::collections::HashSet;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::{Value, json};
use sqlx::SqliteConnection;
use uuid::Uuid;

use lokiro_core::{
    AgentInfo, AgentStatus, ApprovalKind, ApprovalRequest, ApprovalStatus, AuditEvent, ConnectorProfile,
    DialogueAdjustmentRecord, DiscussionChannel, DiscussionMessage, FileLease, IncrementalDialogueNote,
    LlmUsageRecord, LokiroError, LokiroResult, METADATA_INCREMENTAL_DIALOGUE_NOTES, RunStatus,
    SenderType, TaskNode, TaskStatus, WorkflowRun, compiler::{normalize_scope_pattern, scopes_overlap},
    default_context_window, estimate_usage_cost, policy::can_post_message,
};

use super::rows::*;
use super::{
    ConnectorProfilePatch, DEFAULT_WORKTREE_CONFLICTS_LIST_LIMIT, MAX_CONFLICT_LAST_ERROR_BYTES,
    MAX_CONFLICT_RESOLUTION_SUMMARY_BYTES, PendingWorktreeMergeRecord, RunRuntimeState, RuntimeJob,
    RuntimeJobKind, RuntimeJobStatus, SharedSessionRecord, Store, WorktreeConflictStatus,
    WorktreeMergeConflictRecord,
};
use crate::db::{fmt_dt, map_sqlx_err};

fn normalize_usage_record(r: &mut LlmUsageRecord) {
    if r.id.trim().is_empty() { r.id = Uuid::new_v4().to_string(); }
    if r.phase.trim().is_empty() { r.phase = "executing".to_string(); }
    if r.model.trim().is_empty() { r.model = "unknown".to_string(); }
    if r.context_window.is_none() { r.context_window = Some(default_context_window(&r.model)); }
    if r.context_used_tokens.is_none() { r.context_used_tokens = Some(r.total_tokens()); }
    if r.cost_usd.is_none() || r.cache_savings_usd.is_none() {
        let (est_cost, est_sav) = estimate_usage_cost(&r.model, r.input_tokens, r.cache_read_tokens, r.cache_write_tokens, r.output_tokens);
        if r.cost_usd.is_none() { r.cost_usd = est_cost; }
        if r.cache_savings_usd.is_none() { r.cache_savings_usd = est_sav; }
    }
}

fn connector_profile_payload(p: &ConnectorProfile) -> Value { json!({ "profile_id": p.id, "name": p.name, "provider": p.provider, "transport": p.transport, "model": p.model, "effort": p.effort }) }

async fn insert_llm_usage_tx(conn: &mut SqliteConnection, r: &LlmUsageRecord, run_id: Option<&str>, task_id: Option<&str>, upsert: bool) -> LokiroResult<()> {
    const BASE: &str = "INSERT INTO llm_usage_records (id, workspace_id, run_id, task_id, step_id, agent_id, provider, transport, model, phase, input_tokens, cache_read_tokens, cache_write_tokens, output_tokens, thinking_tokens, context_window, context_used_tokens, ttft_ms, streaming_ms, duration_ms, tool_calls_count, tool_exec_ms, cost_usd, cache_savings_usd, estimated, metadata_json, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)";
    let sql = if upsert { format!("{BASE} ON CONFLICT(id) DO UPDATE SET run_id = COALESCE(excluded.run_id, llm_usage_records.run_id), task_id = COALESCE(excluded.task_id, llm_usage_records.task_id), model = excluded.model, input_tokens = excluded.input_tokens, cache_read_tokens = excluded.cache_read_tokens, cache_write_tokens = excluded.cache_write_tokens, output_tokens = excluded.output_tokens, thinking_tokens = excluded.thinking_tokens, context_window = excluded.context_window, context_used_tokens = excluded.context_used_tokens, duration_ms = excluded.duration_ms, streaming_ms = excluded.streaming_ms, tool_calls_count = excluded.tool_calls_count, tool_exec_ms = excluded.tool_exec_ms, cost_usd = excluded.cost_usd, cache_savings_usd = excluded.cache_savings_usd, estimated = excluded.estimated, metadata_json = excluded.metadata_json") } else { BASE.to_string() };
    sqlx::query(&sql)
        .bind(&r.id).bind(&r.workspace_id).bind(run_id).bind(task_id).bind(&r.step_id).bind(&r.agent_id).bind(r.provider.as_str()).bind(r.transport.as_str())
        .bind(&r.model).bind(&r.phase).bind(r.input_tokens as i64).bind(r.cache_read_tokens as i64).bind(r.cache_write_tokens as i64).bind(r.output_tokens as i64)
        .bind(r.thinking_tokens as i64).bind(r.context_window.map(|v| v as i64)).bind(r.context_used_tokens.map(|v| v as i64)).bind(r.ttft_ms.map(|v| v as i64))
        .bind(r.streaming_ms.map(|v| v as i64)).bind(r.duration_ms as i64).bind(r.tool_calls_count as i64).bind(r.tool_exec_ms as i64)
        .bind(r.cost_usd).bind(r.cache_savings_usd).bind(i64::from(r.estimated)).bind(to_json_string(&r.metadata)?).bind(fmt_dt(r.created_at)).execute(conn).await.map_err(map_sqlx_err)?;
    Ok(())
}

impl Store {
    // --- Agents ---

    pub async fn register_agent(&self, agent: AgentInfo) -> LokiroResult<AgentInfo> {
        in_tx!(self, conn, events, {
            sqlx::query("INSERT INTO agents (id, workspace_id, name, provider, transport, status, capabilities_json, current_task_id, last_heartbeat_at, metadata_json, registered_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(id) DO UPDATE SET name = excluded.name, provider = excluded.provider, transport = excluded.transport, status = excluded.status, capabilities_json = excluded.capabilities_json, last_heartbeat_at = excluded.last_heartbeat_at, metadata_json = excluded.metadata_json")
                .bind(&agent.id).bind(&agent.workspace_id).bind(&agent.name).bind(agent.provider.as_str()).bind(agent.transport.as_str())
                .bind(agent.status.as_str()).bind(to_json_string(&agent.capabilities)?).bind(&agent.current_task_id)
                .bind(fmt_dt(agent.last_heartbeat_at)).bind(to_json_string(&agent.metadata)?).bind(fmt_dt(agent.registered_at))
                .execute(&mut *conn).await.map_err(map_sqlx_err)?;
            emit_audit_tx(&mut conn, &mut events, &agent.workspace_id, None, None, Some(&agent.id), "agent.registered", &format!("agent:{}", agent.id), json!({ "name": agent.name, "provider": agent.provider, "transport": agent.transport })).await?;
            Ok(agent)
        })
    }

    pub async fn get_agent(&self, agent_id: &str) -> LokiroResult<AgentInfo> { fetch_one_by(&self.pool, "agents", "id", agent_id, "agent", row_to_agent).await }
    pub async fn list_agents(&self, workspace_id: &str) -> LokiroResult<Vec<AgentInfo>> { list_mapped(&self.pool, "SELECT * FROM agents WHERE workspace_id = ? ORDER BY registered_at ASC", &[workspace_id], row_to_agent).await }

    pub async fn heartbeat_agent(&self, agent_id: &str, status: Option<AgentStatus>, extend_lease_ids: &[String], extend_ttl_seconds: Option<u64>) -> LokiroResult<(AgentInfo, Vec<String>)> {
        let now = Utc::now();
        let (now_str, exp_str) = (fmt_dt(now), fmt_dt(now + ChronoDuration::seconds(extend_ttl_seconds.unwrap_or(300).clamp(1, 3600) as i64)));
        in_tx!(self, conn, {
            let mut agent = fetch_one_by(&mut *conn, "agents", "id", agent_id, "agent", row_to_agent).await?;
            if let Some(st) = status { agent.status = st; }
            agent.last_heartbeat_at = now;
            exec_strs(&mut *conn, "UPDATE agents SET status = ?, last_heartbeat_at = ? WHERE id = ?", &[agent.status.as_str(), &now_str, agent_id]).await?;
            let mut extended = Vec::new();
            for lid in extend_lease_ids {
                if exec_strs(&mut *conn, "UPDATE file_leases SET expires_at = ? WHERE id = ? AND agent_id = ? AND released_at IS NULL", &[&exp_str, lid, agent_id]).await? == 1 { extended.push(lid.clone()); }
            }
            Ok((agent, extended))
        })
    }

    // --- Connector Profiles ---

    pub async fn create_connector_profile(&self, mut p: ConnectorProfile) -> LokiroResult<ConnectorProfile> {
        if p.name.trim().is_empty() { return Err(LokiroError::Validation("connector profile name must not be empty".to_string())); }
        if p.mcp_server_name.trim().is_empty() { p.mcp_server_name = "lokiro".to_string(); }
        let now = Utc::now();
        if p.id.trim().is_empty() { p.id = Uuid::new_v4().to_string(); }
        (p.created_at, p.updated_at) = (now, now);
        in_tx!(self, conn, events, {
            sqlx::query("INSERT INTO connector_profiles (id, workspace_id, name, provider, transport, model, effort, roles_json, mcp_server_name, custom_mcp_url, extra_config_json, enabled, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
                .bind(&p.id).bind(&p.workspace_id).bind(&p.name).bind(p.provider.as_str()).bind(p.transport.as_str()).bind(p.model.as_deref())
                .bind(p.effort.map(|e| e.as_str())).bind(to_json_string(&p.roles)?).bind(&p.mcp_server_name).bind(p.custom_mcp_url.as_deref())
                .bind(to_json_string(&p.extra_config)?).bind(i64::from(p.enabled)).bind(fmt_dt(p.created_at)).bind(fmt_dt(p.updated_at))
                .execute(&mut *conn).await.map_err(map_sqlx_err)?;
            emit_audit_tx(&mut conn, &mut events, &p.workspace_id, None, None, None, "connector_profile.created", "human_director", connector_profile_payload(&p)).await?;
            Ok(p)
        })
    }

    pub async fn get_connector_profile(&self, profile_id: &str) -> LokiroResult<ConnectorProfile> { fetch_one_by(&self.pool, "connector_profiles", "id", profile_id, "connector profile", row_to_connector_profile).await }
    pub async fn list_connector_profiles(&self, workspace_id: &str) -> LokiroResult<Vec<ConnectorProfile>> { list_mapped(&self.pool, "SELECT * FROM connector_profiles WHERE workspace_id = ? ORDER BY created_at ASC", &[workspace_id], row_to_connector_profile).await }

    pub async fn update_connector_profile(&self, profile_id: &str, patch: ConnectorProfilePatch) -> LokiroResult<ConnectorProfile> {
        let now = Utc::now();
        in_tx!(self, conn, events, {
            let mut p = fetch_one_by(&mut *conn, "connector_profiles", "id", profile_id, "connector profile", row_to_connector_profile).await?;
            if let Some(name) = patch.name {
                if name.trim().is_empty() { return Err(LokiroError::Validation("connector profile name must not be empty".to_string())); }
                p.name = name;
            }
            if let Some(v) = patch.provider { p.provider = v; }
            if let Some(v) = patch.transport { p.transport = v; }
            if let Some(v) = patch.model { p.model = clean_opt_str(v.as_deref()); }
            if let Some(v) = patch.effort { p.effort = v; }
            if let Some(v) = patch.roles { p.roles = v; }
            if let Some(a) = patch.mcp_server_name { p.mcp_server_name = if a.trim().is_empty() { "lokiro".to_string() } else { a }; }
            if let Some(v) = patch.custom_mcp_url { p.custom_mcp_url = clean_opt_str(v.as_deref()); }
            if let Some(v) = patch.extra_config { p.extra_config = v; }
            if let Some(v) = patch.enabled { p.enabled = v; }
            p.updated_at = now;
            sqlx::query("UPDATE connector_profiles SET name = ?, provider = ?, transport = ?, model = ?, effort = ?, roles_json = ?, mcp_server_name = ?, custom_mcp_url = ?, extra_config_json = ?, enabled = ?, updated_at = ? WHERE id = ?")
                .bind(&p.name).bind(p.provider.as_str()).bind(p.transport.as_str()).bind(p.model.as_deref()).bind(p.effort.map(|e| e.as_str()))
                .bind(to_json_string(&p.roles)?).bind(&p.mcp_server_name).bind(p.custom_mcp_url.as_deref()).bind(to_json_string(&p.extra_config)?)
                .bind(i64::from(p.enabled)).bind(fmt_dt(p.updated_at)).bind(&p.id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
            emit_audit_tx(&mut conn, &mut events, &p.workspace_id, None, None, None, "connector_profile.updated", "human_director", connector_profile_payload(&p)).await?;
            Ok(p)
        })
    }

    pub async fn delete_connector_profile(&self, profile_id: &str) -> LokiroResult<()> {
        in_tx!(self, conn, events, {
            let p = fetch_one_by(&mut *conn, "connector_profiles", "id", profile_id, "connector profile", row_to_connector_profile).await?;
            exec_strs(&mut *conn, "DELETE FROM connector_profiles WHERE id = ?", &[profile_id]).await?;
            emit_audit_tx(&mut conn, &mut events, &p.workspace_id, None, None, None, "connector_profile.deleted", "human_director", json!({ "profile_id": p.id, "name": p.name })).await?;
            Ok(())
        })
    }

    // --- File Leases ---

    #[allow(clippy::too_many_arguments)]
    pub async fn acquire_lease(&self, workspace_id: &str, run_id: Option<&str>, task_id: &str, agent_id: &str, glob_pattern: &str, exclusive: bool, ttl_seconds: u64) -> LokiroResult<FileLease> {
        let normalized = normalize_scope_pattern(glob_pattern);
        if normalized.split('/').any(|seg| seg == "..") { return Err(LokiroError::PolicyViolation(format!("lease glob_pattern '{glob_pattern}' contains forbidden parent traversal"))); }
        let now = Utc::now();
        let expires_at = now + ChronoDuration::seconds(ttl_seconds.clamp(1, 3600) as i64);
        let (now_str, exp_str, actor) = (fmt_dt(now), fmt_dt(expires_at), format!("agent:{agent_id}"));
        in_tx!(self, conn, events, {
            if let Some(mut lease) = fetch_opt_mapped(&mut *conn, "SELECT * FROM file_leases WHERE workspace_id = ? AND task_id = ? AND agent_id = ? AND glob_pattern = ? AND released_at IS NULL AND expires_at > ?", &[workspace_id, task_id, agent_id, &normalized, &now_str], row_to_lease).await? {
                lease.expires_at = expires_at;
                exec_strs(&mut *conn, "UPDATE file_leases SET expires_at = ? WHERE id = ?", &[&exp_str, &lease.id]).await?;
                emit_audit_tx(&mut conn, &mut events, workspace_id, run_id, Some(task_id), Some(agent_id), "lease.acquired", &actor, json!({ "lease_id": lease.id, "glob_pattern": lease.glob_pattern, "renewed": true })).await?;
                return Ok(lease);
            }
            for other in list_mapped(&mut *conn, "SELECT * FROM file_leases WHERE workspace_id = ? AND task_id <> ? AND released_at IS NULL AND expires_at > ?", &[workspace_id, task_id, &now_str], row_to_lease).await? {
                if (exclusive || other.exclusive) && scopes_overlap(std::slice::from_ref(&normalized), std::slice::from_ref(&other.glob_pattern)) {
                    return Err(LokiroError::LeaseDenied(format!("pattern '{normalized}' conflicts with active lease '{}' owned by agent '{}' on task '{}'", other.glob_pattern, other.agent_id, other.task_id)));
                }
            }
            let lease = FileLease { id: Uuid::new_v4().to_string(), workspace_id: workspace_id.to_string(), run_id: run_id.map(ToOwned::to_owned), task_id: task_id.to_string(), agent_id: agent_id.to_string(), glob_pattern: normalized, exclusive, acquired_at: now, expires_at };
            sqlx::query("INSERT INTO file_leases (id, workspace_id, run_id, task_id, agent_id, glob_pattern, exclusive, acquired_at, expires_at, released_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, NULL)")
                .bind(&lease.id).bind(&lease.workspace_id).bind(&lease.run_id).bind(&lease.task_id).bind(&lease.agent_id).bind(&lease.glob_pattern).bind(i64::from(lease.exclusive)).bind(&now_str).bind(&exp_str)
                .execute(&mut *conn).await.map_err(map_sqlx_err)?;
            emit_audit_tx(&mut conn, &mut events, workspace_id, run_id, Some(task_id), Some(agent_id), "lease.acquired", &actor, json!({ "lease_id": lease.id, "glob_pattern": lease.glob_pattern, "exclusive": lease.exclusive })).await?;
            Ok(lease)
        })
    }

    pub async fn release_lease(&self, lease_id: &str, actor: &str) -> LokiroResult<DateTime<Utc>> {
        let now = Utc::now();
        let now_str = fmt_dt(now);
        in_tx!(self, conn, events, {
            let lease = fetch_one_by(&mut *conn, "file_leases", "id", lease_id, "file lease", row_to_lease).await?;
            exec_strs(&mut *conn, "UPDATE file_leases SET released_at = ? WHERE id = ? AND released_at IS NULL", &[&now_str, lease_id]).await?;
            emit_audit_tx(&mut conn, &mut events, &lease.workspace_id, lease.run_id.as_deref(), Some(&lease.task_id), Some(&lease.agent_id), "lease.released", actor, json!({ "lease_id": lease_id, "glob_pattern": lease.glob_pattern })).await?;
            Ok(now)
        })
    }

    pub async fn list_active_leases(&self, workspace_id: &str) -> LokiroResult<Vec<FileLease>> { list_mapped(&self.pool, "SELECT * FROM file_leases WHERE workspace_id = ? AND released_at IS NULL AND expires_at > ? ORDER BY acquired_at ASC", &[workspace_id, &fmt_dt(Utc::now())], row_to_lease).await }

    pub async fn expire_stale_leases(&self) -> LokiroResult<Vec<FileLease>> {
        let now_str = fmt_dt(Utc::now());
        in_tx!(self, conn, events, {
            let expired = list_mapped(&mut *conn, "SELECT * FROM file_leases WHERE released_at IS NULL AND expires_at <= ?", &[&now_str], row_to_lease).await?;
            for lease in &expired {
                exec_strs(&mut *conn, "UPDATE file_leases SET released_at = ? WHERE id = ?", &[&now_str, &lease.id]).await?;
                emit_audit_tx(&mut conn, &mut events, &lease.workspace_id, lease.run_id.as_deref(), Some(&lease.task_id), Some(&lease.agent_id), "lease.expired", "system", json!({ "lease_id": lease.id, "glob_pattern": lease.glob_pattern })).await?;
            }
            Ok(expired)
        })
    }

    // --- Discussion Channels & Messages ---

    pub async fn create_channel(&self, channel: DiscussionChannel) -> LokiroResult<DiscussionChannel> {
        sqlx::query("INSERT INTO discussion_channels (id, workspace_id, run_id, name, topic, participant_task_ids_json, message_budget, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)")
            .bind(&channel.id).bind(&channel.workspace_id).bind(&channel.run_id).bind(&channel.name).bind(&channel.topic)
            .bind(to_json_string(&channel.participant_task_ids)?).bind(i64::from(channel.message_budget)).bind(fmt_dt(channel.created_at))
            .execute(&self.pool).await.map_err(map_sqlx_err)?;
        Ok(channel)
    }

    pub async fn get_channel(&self, channel_id: &str) -> LokiroResult<DiscussionChannel> { fetch_one_by(&self.pool, "discussion_channels", "id", channel_id, "discussion channel", row_to_channel).await }
    pub async fn list_channels(&self, workspace_id: &str, run_id: Option<&str>) -> LokiroResult<Vec<DiscussionChannel>> { list_where_opt(&self.pool, "SELECT * FROM discussion_channels WHERE workspace_id = ?", " AND run_id = ?", run_id, " ORDER BY created_at ASC", &[workspace_id], row_to_channel).await }

    pub async fn resolve_channel(&self, workspace_id: &str, channel_id_or_name: &str, run_id: Option<&str>) -> LokiroResult<DiscussionChannel> {
        if let Some(ch) = fetch_opt_mapped(&self.pool, "SELECT * FROM discussion_channels WHERE id = ? AND workspace_id = ?", &[channel_id_or_name, workspace_id], row_to_channel).await? { return Ok(ch); }
        if let Some(rid) = run_id && let Some(ch) = fetch_opt_mapped(&self.pool, "SELECT * FROM discussion_channels WHERE workspace_id = ? AND run_id = ? AND name = ? LIMIT 1", &[workspace_id, rid, channel_id_or_name], row_to_channel).await? { return Ok(ch); }
        fetch_opt_mapped(&self.pool, "SELECT c.* FROM discussion_channels c LEFT JOIN workflow_runs r ON r.id = c.run_id WHERE c.workspace_id = ? AND c.name = ? ORDER BY (r.status = 'running') DESC, c.created_at DESC LIMIT 1", &[workspace_id, channel_id_or_name], row_to_channel)
            .await?.ok_or_else(|| LokiroError::NotFound(format!("discussion channel '{channel_id_or_name}' in workspace '{workspace_id}'")))
    }

    pub async fn ensure_conflict_channel(&self, workspace_id: &str, run_id: &str, name: &str, topic: &str, participant_task_ids: Vec<String>, message_budget: u32) -> LokiroResult<DiscussionChannel> {
        let mut deduped = Vec::new();
        for tid in participant_task_ids { if !tid.trim().is_empty() && !deduped.contains(&tid) { deduped.push(tid); } }
        if let Some(mut ch) = fetch_opt_mapped(&self.pool, "SELECT * FROM discussion_channels WHERE workspace_id = ? AND run_id = ? AND name = ? LIMIT 1", &[workspace_id, run_id, name], row_to_channel).await? {
            let before = ch.participant_task_ids.len();
            for tid in deduped { if !ch.participant_task_ids.contains(&tid) { ch.participant_task_ids.push(tid); } }
            if ch.participant_task_ids.len() != before { exec_strs(&self.pool, "UPDATE discussion_channels SET participant_task_ids_json = ? WHERE id = ?", &[&to_json_string(&ch.participant_task_ids)?, &ch.id]).await?; }
            return Ok(ch);
        }
        self.create_channel(DiscussionChannel { id: Uuid::new_v4().to_string(), workspace_id: workspace_id.to_string(), run_id: Some(run_id.to_string()), name: name.to_string(), topic: topic.to_string(), participant_task_ids: deduped, message_budget, created_at: Utc::now() }).await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn post_discussion_message(&self, channel_id: &str, sender_id: &str, sender_name: &str, sender_type: SenderType, task_id: Option<&str>, content: &str, reply_to_id: Option<&str>) -> LokiroResult<(DiscussionMessage, u32)> {
        let now = Utc::now();
        in_tx!(self, conn, events, {
            let channel = fetch_one_by(&mut *conn, "discussion_channels", "id", channel_id, "discussion channel", row_to_channel).await?;
            let task = match task_id { Some(tid) => Some(fetch_one_by(&mut *conn, "tasks", "id", tid, "task", row_to_task).await?), None => None };
            let ch_cnt = scalar_i64(&mut *conn, "SELECT COUNT(*) FROM discussion_messages WHERE channel_id = ? AND sender_type = 'agent'", &[channel_id]).await?;
            let task_cnt = match (task_id, channel.run_id.as_deref()) {
                (Some(tid), Some(rid)) => scalar_i64(&mut *conn, "SELECT COUNT(*) FROM discussion_messages m INNER JOIN discussion_channels c ON c.id = m.channel_id WHERE c.run_id = ? AND m.task_id = ? AND m.sender_type = 'agent'", &[rid, tid]).await?,
                (Some(tid), None) => scalar_i64(&mut *conn, "SELECT COUNT(*) FROM discussion_messages WHERE channel_id = ? AND task_id = ? AND sender_type = 'agent'", &[channel_id, tid]).await?,
                _ => 0,
            };
            let remaining = can_post_message(&channel, task.as_ref(), sender_type, ch_cnt as u32, task_cnt as u32)?;
            let msg = DiscussionMessage {
                id: Uuid::new_v4().to_string(), channel_id: channel_id.to_string(), workspace_id: channel.workspace_id.clone(), sender_id: sender_id.to_string(),
                sender_name: sender_name.to_string(), sender_type, task_id: task_id.map(ToOwned::to_owned), content: content.to_string(), reply_to_id: reply_to_id.map(ToOwned::to_owned), created_at: now,
            };
            sqlx::query("INSERT INTO discussion_messages (id, channel_id, workspace_id, sender_id, sender_name, sender_type, task_id, content, reply_to_id, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
                .bind(&msg.id).bind(&msg.channel_id).bind(&msg.workspace_id).bind(&msg.sender_id).bind(&msg.sender_name).bind(msg.sender_type.as_str())
                .bind(&msg.task_id).bind(&msg.content).bind(&msg.reply_to_id).bind(fmt_dt(msg.created_at)).execute(&mut *conn).await.map_err(map_sqlx_err)?;
            emit_audit_tx(&mut conn, &mut events, &channel.workspace_id, channel.run_id.as_deref(), task_id, (sender_type == SenderType::Agent).then_some(sender_id), "discussion.message_posted", sender_id, json!({ "channel_id": channel_id, "channel_name": channel.name, "sender_type": sender_type, "message_id": msg.id })).await?;
            Ok((msg, remaining))
        })
    }

    pub async fn post_human_interjection(&self, channel_id: &str, author_name: &str, content: &str, reply_to_id: Option<&str>) -> LokiroResult<DiscussionMessage> { Ok(self.post_discussion_message(channel_id, &format!("human:{author_name}"), author_name, SenderType::HumanDirector, None, content, reply_to_id).await?.0) }

    pub async fn list_discussion_messages(&self, channel_id: &str, since: Option<DateTime<Utc>>, limit: Option<usize>) -> LokiroResult<Vec<DiscussionMessage>> {
        let lim = limit.unwrap_or(200) as i64;
        let rows = match since {
            Some(ts) => sqlx::query("SELECT * FROM discussion_messages WHERE channel_id = ? AND created_at > ? ORDER BY created_at ASC LIMIT ?").bind(channel_id).bind(fmt_dt(ts)).bind(lim).fetch_all(&self.pool).await.map_err(map_sqlx_err)?,
            None => sqlx::query("SELECT * FROM discussion_messages WHERE channel_id = ? ORDER BY created_at ASC LIMIT ?").bind(channel_id).bind(lim).fetch_all(&self.pool).await.map_err(map_sqlx_err)?,
        };
        rows.iter().map(row_to_message).collect()
    }

    pub async fn list_recent_discussion_messages(&self, channel_id: &str, limit: usize) -> LokiroResult<Vec<DiscussionMessage>> {
        if limit == 0 { return Ok(Vec::new()); }
        let mut msgs: Vec<DiscussionMessage> = sqlx::query("SELECT * FROM discussion_messages WHERE channel_id = ? ORDER BY created_at DESC LIMIT ?").bind(channel_id).bind(limit as i64).fetch_all(&self.pool).await.map_err(map_sqlx_err)?.iter().map(row_to_message).collect::<LokiroResult<_>>()?;
        msgs.reverse();
        Ok(msgs)
    }

    // --- Approvals ---

    pub async fn create_approval(&self, req: ApprovalRequest) -> LokiroResult<ApprovalRequest> {
        in_tx!(self, conn, events, {
            insert_approval_tx(&mut conn, &req).await?;
            let actor = req.agent_id.as_deref().map(|a| format!("agent:{a}")).unwrap_or_else(|| "system".to_string());
            emit_audit_tx(&mut conn, &mut events, &req.workspace_id, req.run_id.as_deref(), req.task_id.as_deref(), req.agent_id.as_deref(), "approval.requested", &actor, json!({ "approval_id": req.id, "kind": req.kind, "title": req.title })).await?;
            Ok(req)
        })
    }

    pub async fn get_approval(&self, approval_id: &str) -> LokiroResult<ApprovalRequest> { fetch_one_by(&self.pool, "approvals", "id", approval_id, "approval", row_to_approval).await }
    pub async fn list_approvals(&self, workspace_id: &str, status: Option<ApprovalStatus>) -> LokiroResult<Vec<ApprovalRequest>> { list_where_opt(&self.pool, "SELECT * FROM approvals WHERE workspace_id = ?", " AND status = ?", status.map(|s| s.as_str()), " ORDER BY created_at DESC", &[workspace_id], row_to_approval).await }
    pub async fn resolve_approval(&self, approval_id: &str, approve: bool, decided_by: &str, decision_note: Option<&str>) -> LokiroResult<ApprovalRequest> { self.resolve_approval_with_options(approval_id, approve, decided_by, decision_note, true).await }

    async fn load_pending_approval_and_resolve_patch(&self, approval_id: &str, approve: bool, decided_by: &str, note: Option<&str>) -> LokiroResult<ApprovalRequest> {
        let approval = self.get_approval(approval_id).await?;
        if approval.status != ApprovalStatus::Pending { return Err(LokiroError::Conflict(format!("approval '{approval_id}' is already {:?}", approval.status))); }
        if approval.kind == ApprovalKind::ContextPatch && let Some(pid) = approval.payload.get("proposal_id").and_then(Value::as_str) {
            self.resolve_context_patch(pid, approve, decided_by, note).await?;
        }
        Ok(approval)
    }

    pub async fn resolve_approval_with_options(&self, approval_id: &str, approve: bool, decided_by: &str, decision_note: Option<&str>, advance_run: bool) -> LokiroResult<ApprovalRequest> {
        let approval = self.load_pending_approval_and_resolve_patch(approval_id, approve, decided_by, decision_note).await?;
        let now = Utc::now();
        let (now_str, next_status) = (fmt_dt(now), if approve { ApprovalStatus::Approved } else { ApprovalStatus::Rejected });
        let updated = in_tx!(self, conn, events, {
            if sqlx::query("UPDATE approvals SET status = ?, decided_by = ?, decision_note = ?, decided_at = ? WHERE id = ? AND status = 'pending'")
                .bind(next_status.as_str()).bind(decided_by).bind(decision_note).bind(&now_str).bind(approval_id).execute(&mut *conn).await.map_err(map_sqlx_err)?.rows_affected() != 1
            { return Err(LokiroError::Conflict(format!("approval '{approval_id}' was resolved concurrently"))); }

            let mut task_next_opt = None;
            if approval.kind == ApprovalKind::TaskCompletion && let Some(ref tid) = approval.task_id {
                let tn = if approve { TaskStatus::Done } else { TaskStatus::Blocked };
                task_next_opt = Some(tn);
                let task_sql = if approve { "UPDATE tasks SET status = ?, kanban_column = ?, version = version + 1, updated_at = ? WHERE id = ?" } else { "UPDATE tasks SET status = ?, kanban_column = ?, assigned_agent_id = NULL, version = version + 1, updated_at = ? WHERE id = ?" };
                exec_strs(&mut *conn, task_sql, &[tn.as_str(), tn.as_str(), &now_str, tid]).await?;
                match (approval.run_id.as_deref(), approve) {
                    (Some(rid), true) => { exec_strs(&mut *conn, "UPDATE run_steps SET status = ?, finished_at = ? WHERE run_id = ? AND task_id = ?", &[tn.as_str(), &now_str, rid, tid]).await?; }
                    (Some(rid), false) => { exec_strs(&mut *conn, "UPDATE run_steps SET status = ?, agent_id = NULL, finished_at = NULL WHERE run_id = ? AND task_id = ?", &[tn.as_str(), rid, tid]).await?; }
                    (None, true) => { let _ = unlock_ready_downstream_tx(&mut conn, &approval.workspace_id, tid, now, &mut events).await?; }
                    (None, false) => {}
                }
            }
            let mut payload = json!({ "approval_id": approval_id, "kind": approval.kind, "status": next_status, "decision_note": decision_note });
            if let Some(tn) = task_next_opt { payload["task_status"] = json!(tn); }
            emit_audit_tx(&mut conn, &mut events, &approval.workspace_id, approval.run_id.as_deref(), approval.task_id.as_deref(), approval.agent_id.as_deref(), "approval.resolved", decided_by, payload).await?;
            fetch_one_by(&mut *conn, "approvals", "id", approval_id, "approval", row_to_approval).await
        })?;
        if advance_run && updated.kind == ApprovalKind::TaskCompletion && let Some(ref rid) = updated.run_id { let _ = self.advance_run(rid).await?; }
        Ok(updated)
    }

    pub async fn update_approval_ai_summary(&self, approval_id: &str, ai_summary: Value) -> LokiroResult<ApprovalRequest> {
        let now_str = fmt_dt(Utc::now());
        in_tx!(self, conn, events, {
            let existing = fetch_one_by(&mut *conn, "approvals", "id", approval_id, "approval", row_to_approval).await?;
            let mut map = match existing.payload { Value::Object(m) => m, _ => serde_json::Map::new() };
            map.insert("ai_summary".to_string(), ai_summary.clone());
            exec_strs(&mut *conn, "UPDATE approvals SET payload_json = ? WHERE id = ?", &[&to_json_string(&Value::Object(map))?, approval_id]).await?;
            emit_audit_tx(&mut conn, &mut events, &existing.workspace_id, existing.run_id.as_deref(), existing.task_id.as_deref(), existing.agent_id.as_deref(), "approval.summarized", "orchestrator", json!({ "approval_id": approval_id, "ai_summary": ai_summary, "summarized_at": now_str })).await?;
            fetch_one_by(&mut *conn, "approvals", "id", approval_id, "approval", row_to_approval).await
        })
    }

    pub async fn continue_approval_with_supplement(&self, approval_id: &str, decided_by: &str, supplement: &str) -> LokiroResult<ApprovalRequest> {
        let trimmed = supplement.trim();
        if trimmed.is_empty() { return Err(LokiroError::Validation("supplement text is required to continue task".to_string())); }
        let approval = self.load_pending_approval_and_resolve_patch(approval_id, false, decided_by, Some(trimmed)).await?;
        let now_str = fmt_dt(Utc::now());
        let updated = in_tx!(self, conn, events, {
            let mut map = match approval.payload.clone() { Value::Object(m) => m, _ => serde_json::Map::new() };
            map.insert("resolution_action".to_string(), Value::String("continue_with_supplement".to_string()));
            map.insert("supplement".to_string(), Value::String(trimmed.to_string()));
            if exec_strs(&mut *conn, "UPDATE approvals SET status = 'rejected', decided_by = ?, decision_note = ?, decided_at = ?, payload_json = ? WHERE id = ? AND status = 'pending'", &[decided_by, trimmed, &now_str, &to_json_string(&Value::Object(map))?, approval_id]).await? != 1 {
                return Err(LokiroError::Conflict(format!("approval '{approval_id}' was resolved concurrently")));
            }
            if let Some(ref tid) = approval.task_id && let Some(raw_meta) = scalar_opt_str(&mut *conn, "SELECT metadata_json FROM tasks WHERE id = ?", &[tid]).await? {
                let mut meta = match serde_json::from_str::<Value>(&raw_meta) { Ok(Value::Object(m)) => m, _ => serde_json::Map::new() };
                let mut history = meta.get("human_supplements").and_then(Value::as_array).cloned().unwrap_or_default();
                history.push(json!({ "note": trimmed, "approval_id": approval_id, "decided_by": decided_by, "created_at": now_str }));
                meta.insert("human_supplements".to_string(), Value::Array(history));
                meta.insert("latest_human_supplement".to_string(), Value::String(trimmed.to_string()));
                let meta_str = to_json_string(&Value::Object(meta))?;
                if approval.kind == ApprovalKind::TaskCompletion {
                    exec_strs(&mut *conn, "UPDATE tasks SET status = 'ready', kanban_column = 'ready', assigned_agent_id = NULL, metadata_json = ?, version = version + 1, updated_at = ? WHERE id = ?", &[&meta_str, &now_str, tid]).await?;
                    if let Some(ref rid) = approval.run_id {
                        exec_strs(&mut *conn, "UPDATE run_steps SET status = 'ready', agent_id = NULL, started_at = NULL, finished_at = NULL, error_message = NULL WHERE run_id = ? AND task_id = ?", &[rid, tid]).await?;
                        if exec_strs(&mut *conn, "UPDATE workflow_runs SET status = 'running', finished_at = NULL WHERE id = ? AND status = 'waiting_approval'", &[rid]).await? > 0 {
                            emit_audit_tx(&mut conn, &mut events, &approval.workspace_id, Some(rid), Some(tid), None, "run.resumed", decided_by, json!({ "status": RunStatus::Running, "reason": "continue_with_supplement" })).await?;
                        }
                        exec_strs(&mut *conn, "UPDATE approvals SET status = 'expired', decided_by = ?, decision_note = 'Superseded by human supplement revision', decided_at = ? WHERE run_id = ? AND task_id = ? AND kind = 'task_completion' AND status = 'pending' AND id != ?", &[decided_by, &now_str, rid, tid, approval_id]).await?;
                    }
                } else { exec_strs(&mut *conn, "UPDATE tasks SET metadata_json = ?, version = version + 1, updated_at = ? WHERE id = ?", &[&meta_str, &now_str, tid]).await?; }
            }
            emit_audit_tx(&mut conn, &mut events, &approval.workspace_id, approval.run_id.as_deref(), approval.task_id.as_deref(), approval.agent_id.as_deref(), "approval.resolved", decided_by, json!({ "approval_id": approval_id, "kind": approval.kind, "status": ApprovalStatus::Rejected, "task_status": (approval.kind == ApprovalKind::TaskCompletion).then_some(TaskStatus::Ready), "action": "continue_with_supplement", "decision_note": trimmed })).await?;
            emit_audit_tx(&mut conn, &mut events, &approval.workspace_id, approval.run_id.as_deref(), approval.task_id.as_deref(), approval.agent_id.as_deref(), "approval.continued", decided_by, json!({ "approval_id": approval_id, "run_id": approval.run_id, "task_id": approval.task_id, "supplement": trimmed })).await?;
            fetch_one_by(&mut *conn, "approvals", "id", approval_id, "approval", row_to_approval).await
        })?;
        if let Some(ref rid) = updated.run_id && let Ok(channels) = self.list_channels(&updated.workspace_id, Some(rid)).await {
            let target = updated.task_id.as_deref().and_then(|tid| { let s: String = tid.chars().take(8).collect(); channels.iter().find(|c| c.name.contains(tid) || c.name.contains(&s)) }).or_else(|| channels.first());
            if let Some(ch) = target { let _ = self.post_human_interjection(&ch.id, decided_by, &format!("[Supplement & Continue] {trimmed}"), None).await; }
        }
        Ok(updated)
    }

    // --- Audit Events & Timeline Replay ---

    #[allow(clippy::too_many_arguments)]
    pub async fn append_audit_event(&self, workspace_id: &str, run_id: Option<&str>, task_id: Option<&str>, agent_id: Option<&str>, event_type: &str, actor: &str, payload: Value) -> LokiroResult<AuditEvent> {
        let mut conn = self.pool.acquire().await.map_err(map_sqlx_err)?;
        let ev = insert_audit_tx(&mut conn, workspace_id, run_id, task_id, agent_id, event_type, actor, payload).await?;
        self.broadcast_events(vec![ev.clone()]);
        Ok(ev)
    }

    async fn query_timeline(&self, workspace_id: &str, run_id: Option<&str>, after_seq: Option<i64>, event_type: Option<&str>, limit: Option<usize>, descending: bool) -> LokiroResult<Vec<AuditEvent>> {
        let mut sql = String::from("SELECT * FROM audit_events WHERE workspace_id = ? AND seq > ?");
        if run_id.is_some() { sql.push_str(" AND run_id = ?"); }
        if event_type.is_some() { sql.push_str(" AND event_type = ?"); }
        sql.push_str(if descending { " ORDER BY seq DESC LIMIT ?" } else { " ORDER BY seq ASC LIMIT ?" });
        let mut q = sqlx::query(&sql).bind(workspace_id).bind(after_seq.unwrap_or(0));
        if let Some(rid) = run_id { q = q.bind(rid); }
        if let Some(et) = event_type { q = q.bind(et); }
        let mut events: Vec<AuditEvent> = q.bind(limit.unwrap_or(200) as i64).fetch_all(&self.pool).await.map_err(map_sqlx_err)?.iter().map(row_to_audit_event).collect::<LokiroResult<_>>()?;
        if descending { events.reverse(); }
        Ok(events)
    }

    pub async fn list_timeline(&self, workspace_id: &str, run_id: Option<&str>, after_seq: Option<i64>, event_type: Option<&str>, limit: Option<usize>) -> LokiroResult<Vec<AuditEvent>> { self.query_timeline(workspace_id, run_id, after_seq, event_type, limit, false).await }
    pub async fn list_latest_timeline(&self, workspace_id: &str, run_id: Option<&str>, after_seq: Option<i64>, event_type: Option<&str>, limit: Option<usize>) -> LokiroResult<Vec<AuditEvent>> { self.query_timeline(workspace_id, run_id, after_seq, event_type, limit, true).await }

    pub async fn list_latest_task_timeline(&self, workspace_id: &str, task_id: &str, limit: Option<usize>) -> LokiroResult<Vec<AuditEvent>> {
        let mut events: Vec<AuditEvent> = sqlx::query("SELECT * FROM audit_events WHERE workspace_id = ? AND task_id = ? ORDER BY seq DESC LIMIT ?").bind(workspace_id).bind(task_id).bind(limit.unwrap_or(200) as i64).fetch_all(&self.pool).await.map_err(map_sqlx_err)?.iter().map(row_to_audit_event).collect::<LokiroResult<_>>()?;
        events.reverse();
        Ok(events)
    }

    pub async fn list_timeline_all(&self, run_id: Option<&str>, after_seq: Option<i64>, limit: Option<usize>) -> LokiroResult<Vec<AuditEvent>> {
        let (after, lim) = (after_seq.unwrap_or(0), limit.unwrap_or(500) as i64);
        let rows = match run_id {
            Some(rid) => sqlx::query("SELECT * FROM audit_events WHERE run_id = ? AND seq > ? ORDER BY seq ASC LIMIT ?").bind(rid).bind(after).bind(lim).fetch_all(&self.pool).await.map_err(map_sqlx_err)?,
            None => sqlx::query("SELECT * FROM audit_events WHERE seq > ? ORDER BY seq ASC LIMIT ?").bind(after).bind(lim).fetch_all(&self.pool).await.map_err(map_sqlx_err)?,
        };
        rows.iter().map(row_to_audit_event).collect()
    }

    // --- LLM Token & KV-Cache Telemetry ---

    pub async fn record_llm_usage(&self, mut record: LlmUsageRecord) -> LokiroResult<LlmUsageRecord> {
        normalize_usage_record(&mut record);
        in_tx!(self, conn, events, {
            insert_llm_usage_tx(&mut conn, &record, record.run_id.as_deref(), record.task_id.as_deref(), false).await?;
            let actor = record.agent_id.as_deref().map(|a| format!("agent:{a}")).unwrap_or_else(|| "system".to_string());
            emit_audit_tx(&mut conn, &mut events, &record.workspace_id, record.run_id.as_deref(), record.task_id.as_deref(), record.agent_id.as_deref(), "telemetry.usage_recorded", &actor, json!({ "record_id": record.id, "model": record.model, "provider": record.provider, "phase": record.phase, "total_tokens": record.total_tokens(), "cache_read_tokens": record.cache_read_tokens, "cache_hit_pct": record.cache_hit_pct(), "cost_usd": record.cost_usd, "duration_ms": record.duration_ms })).await?;
            Ok(record)
        })
    }

    pub async fn upsert_llm_usage_batch(&self, mut records: Vec<LlmUsageRecord>) -> LokiroResult<usize> {
        if records.is_empty() { return Ok(0); }
        for r in &mut records { normalize_usage_record(r); }
        in_tx!(self, conn, {
            let valid_runs: HashSet<String> = scalar_strs(&mut *conn, "SELECT id FROM workflow_runs", &[]).await?.into_iter().collect();
            let valid_tasks: HashSet<String> = scalar_strs(&mut *conn, "SELECT id FROM tasks", &[]).await?.into_iter().collect();
            for r in &records { insert_llm_usage_tx(&mut conn, r, r.run_id.as_deref().filter(|id| valid_runs.contains(*id)), r.task_id.as_deref().filter(|id| valid_tasks.contains(*id)), true).await?; }
            Ok(records.len())
        })
    }

    pub async fn list_llm_usage(&self, workspace_id: &str, run_id: Option<&str>, task_id: Option<&str>, limit: Option<i64>) -> LokiroResult<Vec<LlmUsageRecord>> {
        let mut sql = String::from("SELECT * FROM llm_usage_records WHERE workspace_id = ?");
        if run_id.is_some() { sql.push_str(" AND run_id = ?"); }
        if task_id.is_some() { sql.push_str(" AND task_id = ?"); }
        sql.push_str(" ORDER BY created_at DESC LIMIT ?");
        let mut q = sqlx::query(&sql).bind(workspace_id);
        if let Some(rid) = run_id { q = q.bind(rid); }
        if let Some(tid) = task_id { q = q.bind(tid); }
        q.bind(limit.unwrap_or(2000).clamp(1, 10_000)).fetch_all(&self.pool).await.map_err(map_sqlx_err)?.iter().map(row_to_llm_usage_record).collect()
    }

    // --- Durable Orchestrator Runtime State, Jobs, Pending Merges, Sessions & Recovery ---

    pub async fn upsert_run_runtime_state(&self, state: RunRuntimeState) -> LokiroResult<RunRuntimeState> {
        sqlx::query("INSERT INTO run_runtime_state (run_id, workspace_id, dispatch_mode, decomposing, override_provider, override_model, override_effort, recovery_attempts, last_error, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(run_id) DO UPDATE SET workspace_id = excluded.workspace_id, dispatch_mode = excluded.dispatch_mode, decomposing = excluded.decomposing, override_provider = excluded.override_provider, override_model = excluded.override_model, override_effort = excluded.override_effort, recovery_attempts = excluded.recovery_attempts, last_error = excluded.last_error, updated_at = excluded.updated_at")
            .bind(&state.run_id).bind(&state.workspace_id).bind(state.dispatch_mode.as_str()).bind(i64::from(state.decomposing)).bind(state.override_provider.map(|p| p.as_str()))
            .bind(&state.override_model).bind(state.override_effort.map(|e| e.as_str())).bind(state.recovery_attempts as i64).bind(&state.last_error).bind(fmt_dt(state.updated_at))
            .execute(&self.pool).await.map_err(map_sqlx_err)?;
        Ok(state)
    }

    pub async fn get_run_runtime_state(&self, run_id: &str) -> LokiroResult<Option<RunRuntimeState>> { fetch_opt_mapped(&self.pool, "SELECT * FROM run_runtime_state WHERE run_id = ?", &[run_id], row_to_run_runtime_state).await }
    pub async fn set_run_decomposing(&self, run_id: &str, decomposing: bool) -> LokiroResult<()> { sqlx::query("UPDATE run_runtime_state SET decomposing = ?, updated_at = ? WHERE run_id = ?").bind(i64::from(decomposing)).bind(fmt_dt(Utc::now())).bind(run_id).execute(&self.pool).await.map_err(map_sqlx_err)?; Ok(()) }
    pub async fn increment_run_recovery_attempts(&self, run_id: &str, last_error: Option<&str>) -> LokiroResult<()> { sqlx::query("UPDATE run_runtime_state SET recovery_attempts = recovery_attempts + 1, last_error = COALESCE(?, last_error), updated_at = ? WHERE run_id = ?").bind(last_error).bind(fmt_dt(Utc::now())).bind(run_id).execute(&self.pool).await.map_err(map_sqlx_err)?; Ok(()) }
    pub async fn reset_run_recovery_attempts(&self, run_id: &str) -> LokiroResult<()> { exec_strs(&self.pool, "UPDATE run_runtime_state SET recovery_attempts = 0, last_error = NULL, updated_at = ? WHERE run_id = ?", &[&fmt_dt(Utc::now()), run_id]).await?; Ok(()) }
    pub async fn list_active_runs_all_workspaces(&self) -> LokiroResult<Vec<WorkflowRun>> { list_mapped(&self.pool, "SELECT * FROM workflow_runs WHERE status IN ('running', 'waiting_approval') ORDER BY created_at ASC", &[], row_to_run).await }

    pub async fn create_runtime_job(&self, mut job: RuntimeJob) -> LokiroResult<RuntimeJob> {
        if job.id.trim().is_empty() { job.id = Uuid::new_v4().to_string(); }
        sqlx::query("INSERT INTO runtime_jobs (id, workspace_id, run_id, task_id, job_kind, status, provider, transport, agent_id, conversation_id, model, effort, attempt_count, last_error, payload_json, started_at, updated_at, finished_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
            .bind(&job.id).bind(&job.workspace_id).bind(&job.run_id).bind(&job.task_id).bind(job.job_kind.as_str()).bind(job.status.as_str())
            .bind(job.provider.map(|p| p.as_str())).bind(job.transport.map(|t| t.as_str())).bind(&job.agent_id).bind(&job.conversation_id).bind(&job.model)
            .bind(job.effort.map(|e| e.as_str())).bind(job.attempt_count as i64).bind(&job.last_error).bind(to_json_string(&job.payload_json)?)
            .bind(fmt_dt(job.started_at)).bind(fmt_dt(job.updated_at)).bind(job.finished_at.map(fmt_dt)).execute(&self.pool).await.map_err(map_sqlx_err)?;
        Ok(job)
    }

    pub async fn update_runtime_job_conversation(&self, job_id: &str, conversation_id: &str, model: Option<&str>) -> LokiroResult<()> { sqlx::query("UPDATE runtime_jobs SET conversation_id = ?, model = COALESCE(?, model), updated_at = ? WHERE id = ?").bind(conversation_id).bind(model).bind(fmt_dt(Utc::now())).bind(job_id).execute(&self.pool).await.map_err(map_sqlx_err)?; Ok(()) }
    pub async fn finish_runtime_job(&self, job_id: &str, status: RuntimeJobStatus, last_error: Option<&str>) -> LokiroResult<()> { let now_str = fmt_dt(Utc::now()); sqlx::query("UPDATE runtime_jobs SET status = ?, last_error = COALESCE(?, last_error), updated_at = ?, finished_at = COALESCE(finished_at, ?) WHERE id = ?").bind(status.as_str()).bind(last_error).bind(&now_str).bind(&now_str).bind(job_id).execute(&self.pool).await.map_err(map_sqlx_err)?; Ok(()) }
    pub async fn cancel_runtime_jobs_for_run(&self, run_id: &str, reason: &str) -> LokiroResult<usize> { Ok(cancel_runtime_jobs_tx(&self.pool, "run_id", run_id, reason, &fmt_dt(Utc::now())).await? as usize) }

    pub async fn cancel_active_runtime_jobs_for_tasks(&self, task_ids: &[String], reason: &str) -> LokiroResult<usize> {
        if task_ids.is_empty() { return Ok(0); }
        let now_str = fmt_dt(Utc::now());
        in_tx!(self, conn, {
            let mut total = 0usize;
            for tid in task_ids { total += cancel_runtime_jobs_tx(&mut *conn, "task_id", tid, reason, &now_str).await? as usize; }
            Ok(total)
        })
    }

    pub async fn find_latest_runtime_job_for_task(&self, workspace_id: &str, task_id: &str, kind: Option<RuntimeJobKind>) -> LokiroResult<Option<RuntimeJob>> { Ok(list_where_opt(&self.pool, "SELECT * FROM runtime_jobs WHERE workspace_id = ? AND task_id = ?", " AND job_kind = ?", kind.map(|k| k.as_str()), " ORDER BY updated_at DESC, started_at DESC LIMIT 1", &[workspace_id, task_id], row_to_runtime_job).await?.into_iter().next()) }
    pub async fn list_active_runtime_jobs(&self, run_id: Option<&str>) -> LokiroResult<Vec<RuntimeJob>> { list_where_opt(&self.pool, "SELECT * FROM runtime_jobs WHERE status IN ('pending', 'running')", " AND run_id = ?", run_id, " ORDER BY started_at ASC", &[], row_to_runtime_job).await }
    pub async fn list_active_runtime_jobs_for_workspace(&self, workspace_id: &str) -> LokiroResult<Vec<RuntimeJob>> { list_mapped(&self.pool, "SELECT * FROM runtime_jobs WHERE workspace_id = ? AND status IN ('pending', 'running') ORDER BY started_at ASC", &[workspace_id], row_to_runtime_job).await }
    pub async fn has_active_runtime_job_for_task(&self, task_id: &str, kind: RuntimeJobKind) -> LokiroResult<bool> { Ok(scalar_i64(&self.pool, "SELECT COUNT(*) FROM runtime_jobs WHERE task_id = ? AND job_kind = ? AND status IN ('pending', 'running')", &[task_id, kind.as_str()]).await? > 0) }
    pub async fn get_active_decomposing_task_ids(&self, run_id: &str) -> LokiroResult<HashSet<String>> { Ok(scalar_strs(&self.pool, "SELECT task_id FROM runtime_jobs WHERE run_id = ? AND job_kind = 'decompose' AND status IN ('pending', 'running')", &[run_id]).await?.into_iter().collect()) }

    pub async fn count_runtime_jobs_for_task(&self, run_id: Option<&str>, task_id: &str, kind: RuntimeJobKind) -> LokiroResult<u32> {
        let c = match run_id {
            Some(rid) => scalar_i64(&self.pool, "SELECT COUNT(*) FROM runtime_jobs WHERE run_id = ? AND task_id = ? AND job_kind = ?", &[rid, task_id, kind.as_str()]).await?,
            None => scalar_i64(&self.pool, "SELECT COUNT(*) FROM runtime_jobs WHERE task_id = ? AND job_kind = ?", &[task_id, kind.as_str()]).await?,
        };
        Ok(c.max(0) as u32)
    }

    pub async fn upsert_pending_worktree_merge(&self, rec: PendingWorktreeMergeRecord) -> LokiroResult<()> { upsert_pending_worktree_merge_tx(&self.pool, &rec).await }
    pub async fn get_pending_worktree_merge(&self, run_id: &str, task_id: &str) -> LokiroResult<Option<PendingWorktreeMergeRecord>> { fetch_opt_mapped(&self.pool, "SELECT * FROM pending_worktree_merges WHERE run_id = ? AND task_id = ?", &[run_id, task_id], row_to_pending_worktree_merge).await }
    pub async fn list_pending_worktree_merges_for_run(&self, run_id: &str) -> LokiroResult<Vec<PendingWorktreeMergeRecord>> { list_mapped(&self.pool, "SELECT * FROM pending_worktree_merges WHERE run_id = ? ORDER BY created_at DESC", &[run_id], row_to_pending_worktree_merge).await }
    pub async fn list_pending_worktree_merges_for_workspace(&self, workspace_id: &str) -> LokiroResult<Vec<PendingWorktreeMergeRecord>> { list_mapped(&self.pool, "SELECT p.* FROM pending_worktree_merges p INNER JOIN workflow_runs r ON r.id = p.run_id WHERE r.workspace_id = ? ORDER BY p.created_at DESC", &[workspace_id], row_to_pending_worktree_merge).await }
    pub async fn find_latest_pending_worktree_for_task(&self, task_id: &str) -> LokiroResult<Option<PendingWorktreeMergeRecord>> { fetch_opt_mapped(&self.pool, "SELECT * FROM pending_worktree_merges WHERE task_id = ? ORDER BY created_at DESC LIMIT 1", &[task_id], row_to_pending_worktree_merge).await }
    pub async fn take_all_pending_worktree_merges_for_run(&self, run_id: &str) -> LokiroResult<Vec<PendingWorktreeMergeRecord>> { self.take_pending_worktree_merges_by("run_id", run_id).await }
    pub async fn take_pending_worktree_merges_for_task(&self, task_id: &str) -> LokiroResult<Vec<PendingWorktreeMergeRecord>> { self.take_pending_worktree_merges_by("task_id", task_id).await }

    pub async fn take_pending_worktree_merge(&self, run_id: &str, task_id: &str) -> LokiroResult<Option<PendingWorktreeMergeRecord>> {
        in_tx!(self, conn, {
            let parsed = fetch_opt_mapped(&mut *conn, "SELECT * FROM pending_worktree_merges WHERE run_id = ? AND task_id = ?", &[run_id, task_id], row_to_pending_worktree_merge).await?;
            if parsed.is_some() { exec_strs(&mut *conn, "DELETE FROM pending_worktree_merges WHERE run_id = ? AND task_id = ?", &[run_id, task_id]).await?; }
            Ok(parsed)
        })
    }

    async fn take_pending_worktree_merges_by(&self, col: &str, val: &str) -> LokiroResult<Vec<PendingWorktreeMergeRecord>> {
        in_tx!(self, conn, {
            let parsed = list_mapped(&mut *conn, &format!("SELECT * FROM pending_worktree_merges WHERE {col} = ?"), &[val], row_to_pending_worktree_merge).await?;
            if !parsed.is_empty() { exec_strs(&mut *conn, &format!("DELETE FROM pending_worktree_merges WHERE {col} = ?"), &[val]).await?; }
            Ok(parsed)
        })
    }

    pub async fn rebind_pending_worktree_merge(&self, old_run_id: &str, new_run_id: &str, task_id: &str) -> LokiroResult<Option<PendingWorktreeMergeRecord>> {
        in_tx!(self, conn, {
            let Some(mut rec) = fetch_opt_mapped(&mut *conn, "SELECT * FROM pending_worktree_merges WHERE run_id = ? AND task_id = ?", &[old_run_id, task_id], row_to_pending_worktree_merge).await? else { return Ok(None); };
            if old_run_id == new_run_id { return Ok(Some(rec)); }
            (rec.run_id, rec.created_at) = (new_run_id.to_string(), Utc::now());
            upsert_pending_worktree_merge_tx(&mut *conn, &rec).await?;
            exec_strs(&mut *conn, "DELETE FROM pending_worktree_merges WHERE run_id = ? AND task_id = ?", &[old_run_id, task_id]).await?;
            Ok(Some(rec))
        })
    }

    pub async fn upsert_shared_session(&self, rec: SharedSessionRecord) -> LokiroResult<()> {
        sqlx::query("INSERT INTO shared_sessions (scope_key, parent_task_id, conversation_id, provider, transport, model, turns_json, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(scope_key, parent_task_id) DO UPDATE SET conversation_id = excluded.conversation_id, provider = excluded.provider, transport = excluded.transport, model = excluded.model, turns_json = excluded.turns_json, updated_at = excluded.updated_at")
            .bind(&rec.scope_key).bind(&rec.parent_task_id).bind(&rec.conversation_id).bind(rec.provider.as_str())
            .bind(rec.transport.as_str()).bind(&rec.model).bind(to_json_string(&rec.turns_json)?).bind(fmt_dt(rec.updated_at))
            .execute(&self.pool).await.map_err(map_sqlx_err)?;
        Ok(())
    }

    pub async fn get_shared_session(&self, scope_key: &str, parent_task_id: &str) -> LokiroResult<Option<SharedSessionRecord>> { fetch_opt_mapped(&self.pool, "SELECT * FROM shared_sessions WHERE scope_key = ? AND parent_task_id = ?", &[scope_key, parent_task_id], row_to_shared_session).await }
    pub async fn has_shared_session(&self, scope_key: &str, parent_task_id: &str) -> LokiroResult<bool> { Ok(scalar_i64(&self.pool, "SELECT COUNT(*) FROM shared_sessions WHERE scope_key = ? AND parent_task_id = ?", &[scope_key, parent_task_id]).await? > 0) }
    pub async fn list_shared_sessions_for_scope(&self, scope_key: &str) -> LokiroResult<Vec<SharedSessionRecord>> { list_mapped(&self.pool, "SELECT * FROM shared_sessions WHERE scope_key = ? ORDER BY updated_at DESC, parent_task_id ASC", &[scope_key], row_to_shared_session).await }
    pub async fn list_shared_sessions_for_workspace(&self, workspace_id: &str) -> LokiroResult<Vec<SharedSessionRecord>> { let (exact, like) = (format!("ws:{workspace_id}"), format!("ws:{workspace_id}:%")); list_mapped(&self.pool, "SELECT * FROM shared_sessions WHERE scope_key = ? OR scope_key LIKE ? OR scope_key IN (SELECT id FROM workflow_runs WHERE workspace_id = ?) ORDER BY updated_at DESC, scope_key ASC, parent_task_id ASC", &[&exact, &like, workspace_id], row_to_shared_session).await }
    pub async fn delete_shared_sessions_for_scope(&self, scope_key: &str) -> LokiroResult<()> { exec_strs(&self.pool, "DELETE FROM shared_sessions WHERE scope_key = ?", &[scope_key]).await?; Ok(()) }

    pub async fn delete_shared_session(&self, scope_key: &str, parent_task_id: &str) -> LokiroResult<bool> {
        let res = sqlx::query("DELETE FROM shared_sessions WHERE scope_key = ? AND parent_task_id = ?")
            .bind(scope_key)
            .bind(parent_task_id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        Ok(res.rows_affected() > 0)
    }

    /// Transactionally appends an [`IncrementalDialogueNote`] onto `task.metadata["incremental_dialogue_notes"]`
    /// and emits a `dialogue.note_appended` audit event so subsequent sequential turns pick it up.
    pub async fn append_task_incremental_dialogue_note(
        &self,
        task_id: &str,
        note: &IncrementalDialogueNote,
        actor: &str,
    ) -> LokiroResult<TaskNode> {
        let now_str = fmt_dt(Utc::now());
        in_tx!(self, conn, events, {
            let row = sqlx::query("SELECT * FROM tasks WHERE id = ?")
                .bind(task_id)
                .fetch_optional(&mut *conn)
                .await
                .map_err(map_sqlx_err)?
                .ok_or_else(|| LokiroError::NotFound(format!("task '{task_id}'")))?;
            let task = row_to_task(&row)?;

            let mut meta_map = match task.metadata {
                Value::Object(map) => map,
                _ => serde_json::Map::new(),
            };
            let mut notes = meta_map
                .get(METADATA_INCREMENTAL_DIALOGUE_NOTES)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let note_val = serde_json::to_value(note).map_err(|e| LokiroError::Internal(e.to_string()))?;
            notes.push(note_val.clone());
            meta_map.insert(METADATA_INCREMENTAL_DIALOGUE_NOTES.to_string(), Value::Array(notes));
            meta_map.insert("latest_incremental_dialogue_note".to_string(), note_val.clone());

            let meta_str = to_json_string(&Value::Object(meta_map))?;
            sqlx::query("UPDATE tasks SET metadata_json = ?, version = version + 1, updated_at = ? WHERE id = ?")
                .bind(&meta_str)
                .bind(&now_str)
                .bind(task_id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;

            events.push(
                insert_audit_tx(
                    &mut conn,
                    &task.workspace_id,
                    note.run_id.as_deref(),
                    Some(task_id),
                    None,
                    "dialogue.note_appended",
                    actor,
                    json!({ "note": note_val }),
                )
                .await?,
            );

            let updated_row = sqlx::query("SELECT * FROM tasks WHERE id = ?")
                .bind(task_id)
                .fetch_one(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
            row_to_task(&updated_row)
        })
    }

    /// Persists a [`DialogueAdjustmentRecord`] into the append-only audit stream as `dialogue.adjusted`.
    pub async fn record_dialogue_adjustment(&self, record: &DialogueAdjustmentRecord) -> LokiroResult<AuditEvent> {
        let payload = serde_json::to_value(record).map_err(|e| LokiroError::Internal(e.to_string()))?;
        let actor = if record.actor.trim().is_empty() { "orchestrator" } else { record.actor.as_str() };
        self.append_audit_event(
            &record.workspace_id,
            record.run_id.as_deref(),
            Some(&record.source_task_id),
            None,
            "dialogue.adjusted",
            actor,
            payload,
        )
        .await
    }

    /// Lists persisted [`DialogueAdjustmentRecord`] entries from the audit timeline in chronological order.
    pub async fn list_dialogue_adjustments(
        &self,
        workspace_id: &str,
        run_id: Option<&str>,
        limit: Option<usize>,
    ) -> LokiroResult<Vec<DialogueAdjustmentRecord>> {
        let events = self
            .list_timeline(workspace_id, run_id, Some(0), Some("dialogue.adjusted"), limit)
            .await?;
        let mut records = Vec::with_capacity(events.len());
        for ev in events {
            if let Ok(rec) = serde_json::from_value::<DialogueAdjustmentRecord>(ev.payload) {
                records.push(rec);
            }
        }
        Ok(records)
    }

    pub async fn upsert_worktree_merge_conflict(&self, mut rec: WorktreeMergeConflictRecord) -> LokiroResult<WorktreeMergeConflictRecord> {
        if rec.id.trim().is_empty() { rec.id = Uuid::new_v4().to_string(); }
        rec.resolution_summary = rec.resolution_summary.as_deref().map(|s| truncate_repo_text(s, MAX_CONFLICT_RESOLUTION_SUMMARY_BYTES));
        rec.last_error = rec.last_error.as_deref().map(|s| truncate_repo_text(s, MAX_CONFLICT_LAST_ERROR_BYTES));
        sqlx::query("INSERT INTO worktree_merge_conflicts (id, workspace_id, run_id, incoming_task_id, incoming_agent_id, counterparty_task_id, counterparty_agent_id, branch, target_branch, worktree_path, conflicted_files_json, conflict_channel_id, status, rounds_attempted, resolved_merge_sha, resolution_summary, last_error, created_at, updated_at, resolved_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(id) DO UPDATE SET incoming_agent_id = excluded.incoming_agent_id, counterparty_task_id = excluded.counterparty_task_id, counterparty_agent_id = excluded.counterparty_agent_id, conflicted_files_json = excluded.conflicted_files_json, conflict_channel_id = excluded.conflict_channel_id, status = excluded.status, rounds_attempted = excluded.rounds_attempted, resolved_merge_sha = excluded.resolved_merge_sha, resolution_summary = excluded.resolution_summary, last_error = excluded.last_error, updated_at = excluded.updated_at, resolved_at = excluded.resolved_at")
            .bind(&rec.id).bind(&rec.workspace_id).bind(&rec.run_id).bind(&rec.incoming_task_id).bind(&rec.incoming_agent_id).bind(&rec.counterparty_task_id)
            .bind(&rec.counterparty_agent_id).bind(&rec.branch).bind(&rec.target_branch).bind(&rec.worktree_path).bind(to_json_string(&rec.conflicted_files)?)
            .bind(&rec.conflict_channel_id).bind(rec.status.as_str()).bind(i64::from(rec.rounds_attempted)).bind(&rec.resolved_merge_sha).bind(&rec.resolution_summary)
            .bind(&rec.last_error).bind(fmt_dt(rec.created_at)).bind(fmt_dt(rec.updated_at)).bind(rec.resolved_at.map(fmt_dt)).execute(&self.pool).await.map_err(map_sqlx_err)?;
        Ok(rec)
    }

    pub async fn get_worktree_merge_conflict(&self, conflict_id: &str) -> LokiroResult<WorktreeMergeConflictRecord> { fetch_one_by(&self.pool, "worktree_merge_conflicts", "id", conflict_id, "worktree merge conflict", row_to_worktree_merge_conflict).await }
    pub async fn find_active_worktree_merge_conflict(&self, run_id: &str, incoming_task_id: &str) -> LokiroResult<Option<WorktreeMergeConflictRecord>> { fetch_opt_mapped(&self.pool, "SELECT * FROM worktree_merge_conflicts WHERE run_id = ? AND incoming_task_id = ? AND status IN ('resolving', 'escalated', 'failed') ORDER BY +created_at DESC LIMIT 1", &[run_id, incoming_task_id], row_to_worktree_merge_conflict).await }
    pub async fn find_latest_task_agent_id(&self, workspace_id: &str, run_id: &str, task_id: &str) -> LokiroResult<Option<String>> { scalar_opt_str(&self.pool, "SELECT agent_id FROM audit_events WHERE run_id = ? AND task_id = ? AND workspace_id = ? AND agent_id IS NOT NULL AND TRIM(agent_id) != '' ORDER BY seq DESC LIMIT 1", &[run_id, task_id, workspace_id]).await }

    pub async fn list_worktree_merge_conflicts(&self, workspace_id: &str, run_id: Option<&str>) -> LokiroResult<Vec<WorktreeMergeConflictRecord>> {
        match run_id {
            Some(rid) => list_mapped(&self.pool, "SELECT * FROM worktree_merge_conflicts WHERE workspace_id = ? AND run_id = ? ORDER BY created_at DESC", &[workspace_id, rid], row_to_worktree_merge_conflict).await,
            None => list_mapped(&self.pool, &format!("SELECT * FROM worktree_merge_conflicts WHERE workspace_id = ? ORDER BY created_at DESC LIMIT {DEFAULT_WORKTREE_CONFLICTS_LIST_LIMIT}"), &[workspace_id], row_to_worktree_merge_conflict).await,
        }
    }

    pub async fn update_worktree_merge_conflict_status(&self, conflict_id: &str, status: WorktreeConflictStatus, rounds_attempted: Option<u32>, resolved_merge_sha: Option<&str>, resolution_summary: Option<&str>, last_error: Option<&str>) -> LokiroResult<WorktreeMergeConflictRecord> {
        let now_str = fmt_dt(Utc::now());
        row_to_worktree_merge_conflict(&sqlx::query("UPDATE worktree_merge_conflicts SET status = ?, rounds_attempted = COALESCE(?, rounds_attempted), resolved_merge_sha = COALESCE(?, resolved_merge_sha), resolution_summary = COALESCE(?, resolution_summary), last_error = CASE WHEN ? = 1 THEN NULL ELSE COALESCE(?, last_error) END, updated_at = ?, resolved_at = COALESCE(?, resolved_at) WHERE id = ? RETURNING *")
            .bind(status.as_str()).bind(rounds_attempted.map(i64::from)).bind(resolved_merge_sha).bind(resolution_summary.map(|s| truncate_repo_text(s, MAX_CONFLICT_RESOLUTION_SUMMARY_BYTES)))
            .bind(i64::from(last_error.is_none() && status == WorktreeConflictStatus::Resolved)).bind(last_error.map(|s| truncate_repo_text(s, MAX_CONFLICT_LAST_ERROR_BYTES)))
            .bind(&now_str).bind((status == WorktreeConflictStatus::Resolved).then_some(now_str.as_str())).bind(conflict_id)
            .fetch_optional(&self.pool).await.map_err(map_sqlx_err)?.ok_or_else(|| LokiroError::NotFound(format!("worktree merge conflict '{conflict_id}'")))?)
    }

    pub async fn reset_interrupted_step_to_ready(&self, workspace_id: &str, run_id: &str, task_id: &str, reason: &str) -> LokiroResult<bool> { self.reset_step_to_ready_for_recovery(workspace_id, run_id, task_id, reason, false).await }

    pub async fn reset_step_to_ready_for_recovery(&self, workspace_id: &str, run_id: &str, task_id: &str, reason: &str, include_failed: bool) -> LokiroResult<bool> {
        let now_str = fmt_dt(Utc::now());
        in_tx!(self, conn, events, {
            release_task_leases_and_agent_tx(&mut conn, task_id, &now_str).await?;
            let (step_in, task_in) = if include_failed { ("'claimed', 'running', 'failed', 'cancelled'", "'claimed', 'running', 'failed', 'cancelled', 'blocked'") } else { ("'claimed', 'running'", "'claimed', 'running'") };
            let step_upd = exec_strs(&mut *conn, &format!("UPDATE run_steps SET status = 'ready', agent_id = NULL, started_at = NULL, finished_at = NULL, error_message = ? WHERE run_id = ? AND task_id = ? AND status IN ({step_in})"), &[reason, run_id, task_id]).await?;
            let task_upd = exec_strs(&mut *conn, &format!("UPDATE tasks SET status = 'ready', kanban_column = 'ready', assigned_agent_id = NULL, version = version + 1, updated_at = ? WHERE id = ? AND workspace_id = ? AND status IN ({task_in})"), &[&now_str, task_id, workspace_id]).await?;
            let changed = step_upd > 0 || task_upd > 0;
            if changed { emit_audit_tx(&mut conn, &mut events, workspace_id, Some(run_id), Some(task_id), None, "run.step_recovered", "system:recovery", json!({ "status": TaskStatus::Ready, "reason": reason, "include_failed": include_failed })).await?; }
            Ok(changed)
        })
    }

    pub async fn expire_orphaned_command_approvals(&self, run_id: &str, reason: &str) -> LokiroResult<usize> { Ok(exec_strs(&self.pool, "UPDATE approvals SET status = 'expired', decided_by = 'system:recovery', decision_note = ?, decided_at = ? WHERE run_id = ? AND kind = 'command_execution' AND status = 'pending'", &[reason, &fmt_dt(Utc::now()), run_id]).await? as usize) }
}
