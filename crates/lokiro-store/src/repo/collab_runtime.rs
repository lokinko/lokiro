use std::collections::HashSet;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use lokiro_core::{
    AgentInfo, AgentStatus, ApprovalKind, ApprovalRequest, ApprovalStatus, AuditEvent, ConnectorProfile, DialogueAdjustmentRecord, DiscussionChannel, DiscussionMessage, FileLease, IncrementalDialogueNote, LlmUsageRecord, LokiroError,
    LokiroResult, METADATA_INCREMENTAL_DIALOGUE_NOTES, RunStatus, SenderType, TaskNode, TaskStatus, compiler::normalize_scope_pattern, compiler::scopes_overlap, default_context_window, estimate_usage_cost, policy::can_post_message,
};

use super::rows::{
    insert_approval_tx, insert_audit_tx, row_to_agent, row_to_approval, row_to_audit_event, row_to_channel, row_to_connector_profile, row_to_lease, row_to_llm_usage_record,
    row_to_message, row_to_pending_worktree_merge, row_to_run_runtime_state, row_to_runtime_job, row_to_shared_session, row_to_task, row_to_worktree_merge_conflict, to_json_string, truncate_repo_text, unlock_ready_downstream_tx,
};
use super::{
    ConnectorProfilePatch, DEFAULT_WORKTREE_CONFLICTS_LIST_LIMIT, MAX_CONFLICT_LAST_ERROR_BYTES, MAX_CONFLICT_RESOLUTION_SUMMARY_BYTES, PendingWorktreeMergeRecord, RunRuntimeState, RuntimeJob,
    RuntimeJobKind, RuntimeJobStatus, SharedSessionRecord, Store, WorktreeConflictStatus, WorktreeMergeConflictRecord,
};
use crate::db::{fmt_dt, map_sqlx_err};

fn normalize_usage_record(record: &mut LlmUsageRecord) {
    if record.id.trim().is_empty() { record.id = Uuid::new_v4().to_string(); }
    if record.phase.trim().is_empty() { record.phase = "executing".to_string(); }
    if record.model.trim().is_empty() { record.model = "unknown".to_string(); }
    if record.context_window.is_none() { record.context_window = Some(default_context_window(&record.model)); }
    if record.context_used_tokens.is_none() { record.context_used_tokens = Some(record.total_tokens()); }
    if record.cost_usd.is_none() || record.cache_savings_usd.is_none() {
        let (est_cost, est_sav) = estimate_usage_cost(&record.model, record.input_tokens, record.cache_read_tokens, record.cache_write_tokens, record.output_tokens);
        if record.cost_usd.is_none() { record.cost_usd = est_cost; }
        if record.cache_savings_usd.is_none() { record.cache_savings_usd = est_sav; }
    }
}

impl Store {
    // -------------------------------------------------------------------------
    // Agents
    // -------------------------------------------------------------------------

    pub async fn register_agent(&self, agent: AgentInfo) -> LokiroResult<AgentInfo> {
        in_tx!(self, conn, events, {
            sqlx::query(
                "INSERT INTO agents ( id, workspace_id, name, provider, transport, status, capabilities_json, current_task_id, last_heartbeat_at, metadata_json, registered_at ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(id) DO UPDATE SET name = excluded.name, provider = excluded.provider, transport = excluded.transport, status = excluded.status, capabilities_json = excluded.capabilities_json, last_heartbeat_at = excluded.last_heartbeat_at, metadata_json = excluded.metadata_json",
            ).bind(&agent.id).bind(&agent.workspace_id).bind(&agent.name).bind(agent.provider.as_str()).bind(agent.transport.as_str()).bind(agent.status.as_str()).bind(to_json_string(&agent.capabilities)?).bind(&agent.current_task_id).bind(fmt_dt(agent.last_heartbeat_at)).bind(to_json_string(&agent.metadata)?).bind(fmt_dt(agent.registered_at)).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            events.push(insert_audit_tx(&mut conn, &agent.workspace_id, None, None, Some(&agent.id), "agent.registered", &format!("agent:{}", agent.id), json!({ "name": agent.name, "provider": agent.provider, "transport": agent.transport })).await?);
            Ok(agent)
        })
    }

    pub async fn get_agent(&self, agent_id: &str) -> LokiroResult<AgentInfo> {
        let row = sqlx::query("SELECT * FROM agents WHERE id = ?").bind(agent_id).fetch_optional(&self.pool)
            .await.map_err(map_sqlx_err)?.ok_or_else(|| LokiroError::NotFound(format!("agent '{agent_id}'")))?;
        row_to_agent(&row)
    }

    pub async fn list_agents(&self, workspace_id: &str) -> LokiroResult<Vec<AgentInfo>> {
        let rows = sqlx::query("SELECT * FROM agents WHERE workspace_id = ? ORDER BY registered_at ASC").bind(workspace_id).fetch_all(&self.pool).await.map_err(map_sqlx_err)?;
        rows.iter().map(row_to_agent).collect()
    }

    pub async fn heartbeat_agent(&self, agent_id: &str, status: Option<AgentStatus>, extend_lease_ids: &[String], extend_ttl_seconds: Option<u64>) -> LokiroResult<(AgentInfo, Vec<String>)> {
        let now = Utc::now();
        let new_expires =
            now + ChronoDuration::seconds(extend_ttl_seconds.unwrap_or(300).clamp(1, 3600) as i64);

        in_tx!(self, conn, {
            let mut agent = row_to_agent(&sqlx::query("SELECT * FROM agents WHERE id = ?").bind(agent_id).fetch_optional(&mut *conn) .await.map_err(map_sqlx_err)?.ok_or_else(|| LokiroError::NotFound(format!("agent '{agent_id}'")))?)?;

            if let Some(st) = status { agent.status = st; }
            agent.last_heartbeat_at = now;

            sqlx::query("UPDATE agents SET status = ?, last_heartbeat_at = ? WHERE id = ?").bind(agent.status.as_str()).bind(fmt_dt(now)).bind(agent_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            let mut extended = Vec::new();
            for lid in extend_lease_ids {
                let r = sqlx::query(
                    "UPDATE file_leases SET expires_at = ? WHERE id = ? AND agent_id = ? AND released_at IS NULL",
                ).bind(fmt_dt(new_expires)).bind(lid).bind(agent_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                if r.rows_affected() == 1 { extended.push(lid.clone()); }
            }
            Ok((agent, extended))
        })
    }

    // -------------------------------------------------------------------------
    // Connector Profiles (Per-MCP Model & Reasoning Effort)
    // -------------------------------------------------------------------------

    pub async fn create_connector_profile(&self, mut profile: ConnectorProfile) -> LokiroResult<ConnectorProfile> {
        if profile.name.trim().is_empty() { return Err(LokiroError::Validation("connector profile name must not be empty".to_string())); }
        if profile.mcp_server_name.trim().is_empty() { profile.mcp_server_name = "lokiro".to_string(); }
        let now = Utc::now();
        if profile.id.trim().is_empty() { profile.id = Uuid::new_v4().to_string(); }
        profile.created_at = now;
        profile.updated_at = now;

        in_tx!(self, conn, events, {
            sqlx::query(
                "INSERT INTO connector_profiles ( id, workspace_id, name, provider, transport, model, effort, roles_json, mcp_server_name, custom_mcp_url, extra_config_json, enabled, created_at, updated_at ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            ).bind(&profile.id).bind(&profile.workspace_id).bind(&profile.name).bind(profile.provider.as_str()).bind(profile.transport.as_str()).bind(profile.model.as_deref()).bind(profile.effort.map(|e| e.as_str())).bind(to_json_string(&profile.roles)?).bind(&profile.mcp_server_name).bind(profile.custom_mcp_url.as_deref()).bind(to_json_string(&profile.extra_config)?).bind(i64::from(profile.enabled)).bind(fmt_dt(profile.created_at)).bind(fmt_dt(profile.updated_at)).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            events.push(
                insert_audit_tx(
                    &mut conn, &profile.workspace_id, None, None, None, "connector_profile.created", "human_director",
                    json!({ "profile_id": profile.id, "name": profile.name, "provider": profile.provider, "transport": profile.transport, "model": profile.model, "effort": profile.effort }),
                ).await?,
            );
            Ok(profile)
        })
    }

    pub async fn get_connector_profile(&self, profile_id: &str) -> LokiroResult<ConnectorProfile> {
        let row = sqlx::query("SELECT * FROM connector_profiles WHERE id = ?").bind(profile_id).fetch_optional(&self.pool).await.map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("connector profile '{profile_id}'")))?;
        row_to_connector_profile(&row)
    }

    pub async fn list_connector_profiles(&self, workspace_id: &str) -> LokiroResult<Vec<ConnectorProfile>> {
        let rows = sqlx::query(
            "SELECT * FROM connector_profiles WHERE workspace_id = ? ORDER BY created_at ASC",
        ).bind(workspace_id).fetch_all(&self.pool).await.map_err(map_sqlx_err)?;
        rows.iter().map(row_to_connector_profile).collect()
    }

    pub async fn update_connector_profile(&self, profile_id: &str, patch: ConnectorProfilePatch) -> LokiroResult<ConnectorProfile> {
        let now = Utc::now();
        in_tx!(self, conn, events, {
            let mut profile = row_to_connector_profile(
                &sqlx::query("SELECT * FROM connector_profiles WHERE id = ?").bind(profile_id).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)?
                    .ok_or_else(|| { LokiroError::NotFound(format!("connector profile '{profile_id}'")) })?,
            )?;

            if let Some(name) = patch.name {
                if name.trim().is_empty() { return Err(LokiroError::Validation("connector profile name must not be empty".to_string())); }
                profile.name = name;
            }
            if let Some(provider) = patch.provider { profile.provider = provider; }
            if let Some(transport) = patch.transport { profile.transport = transport; }
            if let Some(model) = patch.model { profile.model = model.and_then(|m| { let t = m.trim().to_string(); (!t.is_empty()).then_some(t) }); }
            if let Some(effort) = patch.effort { profile.effort = effort; }
            if let Some(roles) = patch.roles { profile.roles = roles; }
            if let Some(alias) = patch.mcp_server_name { profile.mcp_server_name = if alias.trim().is_empty() { "lokiro".to_string() } else { alias }; }
            if let Some(url) = patch.custom_mcp_url {
                profile.custom_mcp_url = url.and_then(|u| { let t = u.trim().to_string(); (!t.is_empty()).then_some(t) });
            }
            if let Some(extra) = patch.extra_config { profile.extra_config = extra; }
            if let Some(enabled) = patch.enabled { profile.enabled = enabled; }
            profile.updated_at = now;

            sqlx::query(
                "UPDATE connector_profiles SET name = ?, provider = ?, transport = ?, model = ?, effort = ?, roles_json = ?, mcp_server_name = ?, custom_mcp_url = ?, extra_config_json = ?, enabled = ?, updated_at = ? WHERE id = ?",
            ).bind(&profile.name).bind(profile.provider.as_str()).bind(profile.transport.as_str()).bind(profile.model.as_deref()).bind(profile.effort.map(|e| e.as_str())).bind(to_json_string(&profile.roles)?).bind(&profile.mcp_server_name).bind(profile.custom_mcp_url.as_deref()).bind(to_json_string(&profile.extra_config)?).bind(i64::from(profile.enabled)).bind(fmt_dt(profile.updated_at)).bind(&profile.id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            events.push(
                insert_audit_tx(
                    &mut conn, &profile.workspace_id, None, None, None, "connector_profile.updated", "human_director",
                    json!({ "profile_id": profile.id, "name": profile.name, "provider": profile.provider, "transport": profile.transport, "model": profile.model, "effort": profile.effort }),
                ).await?,
            );

            Ok(profile)
        })
    }

    pub async fn delete_connector_profile(&self, profile_id: &str) -> LokiroResult<()> {
        in_tx!(self, conn, events, {
            let profile = row_to_connector_profile(
                &sqlx::query("SELECT * FROM connector_profiles WHERE id = ?").bind(profile_id).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)?
                    .ok_or_else(|| { LokiroError::NotFound(format!("connector profile '{profile_id}'")) })?,
            )?;
            sqlx::query("DELETE FROM connector_profiles WHERE id = ?").bind(profile_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
            events.push(insert_audit_tx( &mut conn, &profile.workspace_id, None, None, None, "connector_profile.deleted", "human_director", json!({ "profile_id": profile.id, "name": profile.name }), ).await?);
            Ok(())
        })
    }

    // -------------------------------------------------------------------------
    // File Leases
    // -------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub async fn acquire_lease(
        &self, workspace_id: &str, run_id: Option<&str>, task_id: &str, agent_id: &str, glob_pattern: &str, exclusive: bool, ttl_seconds: u64,
    ) -> LokiroResult<FileLease> {
        let normalized = normalize_scope_pattern(glob_pattern);
        if normalized.split('/').any(|seg| seg == "..") {
            return Err(LokiroError::PolicyViolation(format!("lease glob_pattern '{glob_pattern}' contains forbidden parent traversal")));
        }
        let now = Utc::now();
        let now_str = fmt_dt(now);
        let expires_at = now + ChronoDuration::seconds(ttl_seconds.clamp(1, 3600) as i64);

        in_tx!(self, conn, events, {
            if let Some(row) = sqlx::query(
                "SELECT * FROM file_leases WHERE workspace_id = ? AND task_id = ? AND agent_id = ? AND glob_pattern = ? AND released_at IS NULL AND expires_at > ?",
            ).bind(workspace_id).bind(task_id).bind(agent_id).bind(&normalized).bind(&now_str).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)?
            {
                let mut lease = row_to_lease(&row)?;
                lease.expires_at = expires_at;
                sqlx::query("UPDATE file_leases SET expires_at = ? WHERE id = ?").bind(fmt_dt(expires_at)).bind(&lease.id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                events.push(insert_audit_tx(&mut conn, workspace_id, run_id, Some(task_id), Some(agent_id), "lease.acquired", &format!("agent:{agent_id}"), json!({ "lease_id": lease.id, "glob_pattern": lease.glob_pattern, "renewed": true })).await?);
                return Ok(lease);
            }

            for row in &sqlx::query(
                "SELECT * FROM file_leases WHERE workspace_id = ? AND task_id <> ? AND released_at IS NULL AND expires_at > ?",
            ).bind(workspace_id).bind(task_id).bind(&now_str).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?
            {
                let other = row_to_lease(row)?;
                if (exclusive || other.exclusive)
                    && scopes_overlap(std::slice::from_ref(&normalized), std::slice::from_ref(&other.glob_pattern))
                {
                    return Err(LokiroError::LeaseDenied(format!("pattern '{normalized}' conflicts with active lease '{}' owned by agent '{}' on task '{}'", other.glob_pattern, other.agent_id, other.task_id)));
                }
            }

            let lease = FileLease {
                id: Uuid::new_v4().to_string(), workspace_id: workspace_id.to_string(), run_id: run_id.map(ToOwned::to_owned), task_id: task_id.to_string(), agent_id: agent_id.to_string(), glob_pattern: normalized, exclusive, acquired_at: now, expires_at,
            };

            sqlx::query(
                "INSERT INTO file_leases (id, workspace_id, run_id, task_id, agent_id, glob_pattern, exclusive, acquired_at, expires_at, released_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, NULL)",
            ).bind(&lease.id).bind(&lease.workspace_id).bind(&lease.run_id).bind(&lease.task_id).bind(&lease.agent_id).bind(&lease.glob_pattern).bind(i64::from(lease.exclusive)).bind(fmt_dt(lease.acquired_at)).bind(fmt_dt(lease.expires_at)).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            events.push(
                insert_audit_tx(&mut conn, workspace_id, run_id, Some(task_id), Some(agent_id), "lease.acquired", &format!("agent:{agent_id}"), json!({ "lease_id": lease.id, "glob_pattern": lease.glob_pattern, "exclusive": lease.exclusive })).await?,
            );
            Ok(lease)
        })
    }

    pub async fn release_lease(&self, lease_id: &str, actor: &str) -> LokiroResult<DateTime<Utc>> {
        let now = Utc::now();
        in_tx!(self, conn, events, {
            let lease = row_to_lease(&sqlx::query("SELECT * FROM file_leases WHERE id = ?").bind(lease_id).fetch_optional(&mut *conn) .await.map_err(map_sqlx_err)?.ok_or_else(|| LokiroError::NotFound(format!("file lease '{lease_id}'")))?)?;
            sqlx::query("UPDATE file_leases SET released_at = ? WHERE id = ? AND released_at IS NULL").bind(fmt_dt(now)).bind(lease_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
            events.push(insert_audit_tx( &mut conn, &lease.workspace_id, lease.run_id.as_deref(), Some(&lease.task_id), Some(&lease.agent_id), "lease.released", actor, json!({ "lease_id": lease_id, "glob_pattern": lease.glob_pattern }), ).await?);
            Ok(now)
        })
    }

    pub async fn list_active_leases(&self, workspace_id: &str) -> LokiroResult<Vec<FileLease>> {
        let rows = sqlx::query(
            "SELECT * FROM file_leases WHERE workspace_id = ? AND released_at IS NULL AND expires_at > ? ORDER BY acquired_at ASC",
        ).bind(workspace_id).bind(fmt_dt(Utc::now())).fetch_all(&self.pool).await.map_err(map_sqlx_err)?;
        rows.iter().map(row_to_lease).collect()
    }

    pub async fn expire_stale_leases(&self) -> LokiroResult<Vec<FileLease>> {
        let now_str = fmt_dt(Utc::now());
        in_tx!(self, conn, events, {
            let rows = sqlx::query("SELECT * FROM file_leases WHERE released_at IS NULL AND expires_at <= ?").bind(&now_str).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?;

            let mut expired = Vec::with_capacity(rows.len());
            for row in &rows {
                let lease = row_to_lease(row)?;
                sqlx::query("UPDATE file_leases SET released_at = ? WHERE id = ?").bind(&now_str).bind(&lease.id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                events.push(insert_audit_tx(&mut conn, &lease.workspace_id, lease.run_id.as_deref(), Some(&lease.task_id), Some(&lease.agent_id), "lease.expired", "system", json!({ "lease_id": lease.id, "glob_pattern": lease.glob_pattern })).await?);
                expired.push(lease);
            }
            Ok(expired)
        })
    }

    // -------------------------------------------------------------------------
    // Discussion Channels & Messages (including Human Director interjections)
    // -------------------------------------------------------------------------

    pub async fn create_channel(&self, channel: DiscussionChannel) -> LokiroResult<DiscussionChannel> {
        sqlx::query(
            "INSERT INTO discussion_channels (id, workspace_id, run_id, name, topic, participant_task_ids_json, message_budget, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        ).bind(&channel.id).bind(&channel.workspace_id).bind(&channel.run_id).bind(&channel.name).bind(&channel.topic).bind(to_json_string(&channel.participant_task_ids)?).bind(i64::from(channel.message_budget)).bind(fmt_dt(channel.created_at)).execute(&self.pool).await.map_err(map_sqlx_err)?;
        Ok(channel)
    }

    pub async fn get_channel(&self, channel_id: &str) -> LokiroResult<DiscussionChannel> {
        let row = sqlx::query("SELECT * FROM discussion_channels WHERE id = ?").bind(channel_id).fetch_optional(&self.pool).await.map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("discussion channel '{channel_id}'")))?;
        row_to_channel(&row)
    }

    pub async fn resolve_channel(&self, workspace_id: &str, channel_id_or_name: &str, run_id: Option<&str>) -> LokiroResult<DiscussionChannel> {
        if let Some(row) =
            sqlx::query("SELECT * FROM discussion_channels WHERE id = ? AND workspace_id = ?").bind(channel_id_or_name).bind(workspace_id).fetch_optional(&self.pool).await.map_err(map_sqlx_err)?
        { return row_to_channel(&row); }

        if let Some(rid) = run_id
            && let Some(row) = sqlx::query(
                "SELECT * FROM discussion_channels WHERE workspace_id = ? AND run_id = ? AND name = ? LIMIT 1",
            ).bind(workspace_id).bind(rid).bind(channel_id_or_name).fetch_optional(&self.pool).await.map_err(map_sqlx_err)?
        { return row_to_channel(&row); }

        if let Some(row) = sqlx::query(
            "SELECT c.* FROM discussion_channels c LEFT JOIN workflow_runs r ON r.id = c.run_id WHERE c.workspace_id = ? AND c.name = ? ORDER BY (r.status = 'running') DESC, c.created_at DESC LIMIT 1",
        ).bind(workspace_id).bind(channel_id_or_name).fetch_optional(&self.pool).await.map_err(map_sqlx_err)?
        { return row_to_channel(&row); }

        Err(LokiroError::NotFound(format!("discussion channel '{channel_id_or_name}' in workspace '{workspace_id}'")))
    }

    pub async fn list_channels(&self, workspace_id: &str, run_id: Option<&str>) -> LokiroResult<Vec<DiscussionChannel>> {
        let rows = if let Some(rid) = run_id {
            sqlx::query(
                "SELECT * FROM discussion_channels WHERE workspace_id = ? AND run_id = ? ORDER BY created_at ASC",
            ).bind(workspace_id).bind(rid).fetch_all(&self.pool).await.map_err(map_sqlx_err)?
        } else { sqlx::query("SELECT * FROM discussion_channels WHERE workspace_id = ? ORDER BY created_at ASC").bind(workspace_id).fetch_all(&self.pool).await.map_err(map_sqlx_err)? };
        rows.iter().map(row_to_channel).collect()
    }

    pub async fn ensure_conflict_channel(
        &self, workspace_id: &str, run_id: &str, name: &str, topic: &str, participant_task_ids: Vec<String>, message_budget: u32,
    ) -> LokiroResult<DiscussionChannel> {
        let mut deduped = Vec::new();
        for tid in participant_task_ids { if !tid.trim().is_empty() && !deduped.contains(&tid) { deduped.push(tid); } }

        if let Some(row) = sqlx::query(
            "SELECT * FROM discussion_channels WHERE workspace_id = ? AND run_id = ? AND name = ? LIMIT 1",
        ).bind(workspace_id).bind(run_id).bind(name).fetch_optional(&self.pool).await.map_err(map_sqlx_err)?
        {
            let mut ch = row_to_channel(&row)?;
            let mut merged = ch.participant_task_ids.clone();
            let mut changed = false;
            for tid in deduped { if !merged.contains(&tid) { merged.push(tid); changed = true; } }
            if changed {
                sqlx::query("UPDATE discussion_channels SET participant_task_ids_json = ? WHERE id = ?").bind(to_json_string(&merged)?).bind(&ch.id).execute(&self.pool).await.map_err(map_sqlx_err)?;
                ch.participant_task_ids = merged;
            }
            return Ok(ch);
        }

        self.create_channel(DiscussionChannel {
            id: Uuid::new_v4().to_string(), workspace_id: workspace_id.to_string(), run_id: Some(run_id.to_string()), name: name.to_string(), topic: topic.to_string(), participant_task_ids: deduped, message_budget, created_at: Utc::now(),
        }).await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn post_discussion_message(
        &self, channel_id: &str, sender_id: &str, sender_name: &str, sender_type: SenderType, task_id: Option<&str>, content: &str, reply_to_id: Option<&str>,
    ) -> LokiroResult<(DiscussionMessage, u32)> {
        let now = Utc::now();
        in_tx!(self, conn, events, {
            let channel = row_to_channel(
                &sqlx::query("SELECT * FROM discussion_channels WHERE id = ?").bind(channel_id).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)?
                    .ok_or_else(|| { LokiroError::NotFound(format!("discussion channel '{channel_id}'")) })?,
            )?;

            let task = if let Some(tid) = task_id {
                Some(row_to_task(&sqlx::query("SELECT * FROM tasks WHERE id = ?").bind(tid).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)?.ok_or_else(|| LokiroError::NotFound(format!("task '{tid}'")))?)?)
            } else { None };

            let channel_agent_count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM discussion_messages WHERE channel_id = ? AND sender_type = 'agent'",
            ).bind(channel_id).fetch_one(&mut *conn).await.map_err(map_sqlx_err)?;

            let task_run_count: i64 = if let Some(tid) = task_id {
                if let Some(ref rid) = channel.run_id {
                    sqlx::query_scalar(
                        "SELECT COUNT(*) FROM discussion_messages m INNER JOIN discussion_channels c ON c.id = m.channel_id WHERE c.run_id = ? AND m.task_id = ? AND m.sender_type = 'agent'",
                    ).bind(rid).bind(tid).fetch_one(&mut *conn).await.map_err(map_sqlx_err)?
                } else { sqlx::query_scalar( "SELECT COUNT(*) FROM discussion_messages WHERE channel_id = ? AND task_id = ? AND sender_type = 'agent'", ).bind(channel_id).bind(tid).fetch_one(&mut *conn).await.map_err(map_sqlx_err)? }
            } else { 0 };

            let remaining = can_post_message(&channel, task.as_ref(), sender_type, channel_agent_count as u32, task_run_count as u32)?;

            let msg = DiscussionMessage {
                id: Uuid::new_v4().to_string(), channel_id: channel_id.to_string(), workspace_id: channel.workspace_id.clone(), sender_id: sender_id.to_string(),
                sender_name: sender_name.to_string(), sender_type, task_id: task_id.map(ToOwned::to_owned), content: content.to_string(), reply_to_id: reply_to_id.map(ToOwned::to_owned), created_at: now,
            };

            sqlx::query(
                "INSERT INTO discussion_messages (id, channel_id, workspace_id, sender_id, sender_name, sender_type, task_id, content, reply_to_id, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            ).bind(&msg.id).bind(&msg.channel_id).bind(&msg.workspace_id).bind(&msg.sender_id).bind(&msg.sender_name).bind(msg.sender_type.as_str()).bind(&msg.task_id).bind(&msg.content).bind(&msg.reply_to_id).bind(fmt_dt(msg.created_at)).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            events.push(
                insert_audit_tx(
                    &mut conn, &channel.workspace_id, channel.run_id.as_deref(), task_id, (sender_type == SenderType::Agent).then_some(sender_id), "discussion.message_posted",
                    sender_id, json!({ "channel_id": channel_id, "channel_name": channel.name, "sender_type": sender_type, "message_id": msg.id }),
                ).await?,
            );

            Ok((msg, remaining))
        })
    }

    pub async fn post_human_interjection(&self, channel_id: &str, author_name: &str, content: &str, reply_to_id: Option<&str>) -> LokiroResult<DiscussionMessage> {
        let (msg, _) = self.post_discussion_message(channel_id, &format!("human:{author_name}"), author_name, SenderType::HumanDirector, None, content, reply_to_id).await?;
        Ok(msg)
    }

    pub async fn list_discussion_messages(&self, channel_id: &str, since: Option<DateTime<Utc>>, limit: Option<usize>) -> LokiroResult<Vec<DiscussionMessage>> {
        let lim = limit.unwrap_or(200) as i64;
        let rows = if let Some(ts) = since {
            sqlx::query(
                "SELECT * FROM discussion_messages WHERE channel_id = ? AND created_at > ? ORDER BY created_at ASC LIMIT ?",
            ).bind(channel_id).bind(fmt_dt(ts)).bind(lim).fetch_all(&self.pool).await.map_err(map_sqlx_err)?
        } else { sqlx::query( "SELECT * FROM discussion_messages WHERE channel_id = ? ORDER BY created_at ASC LIMIT ?", ).bind(channel_id).bind(lim).fetch_all(&self.pool).await.map_err(map_sqlx_err)? };
        rows.iter().map(row_to_message).collect()
    }

    pub async fn list_recent_discussion_messages(&self, channel_id: &str, limit: usize) -> LokiroResult<Vec<DiscussionMessage>> {
        if limit == 0 { return Ok(Vec::new()); }
        let rows = sqlx::query(
            "SELECT * FROM discussion_messages WHERE channel_id = ? ORDER BY created_at DESC LIMIT ?",
        ).bind(channel_id).bind(limit as i64).fetch_all(&self.pool).await.map_err(map_sqlx_err)?;

        let mut messages: Vec<DiscussionMessage> =
            rows.iter().map(row_to_message).collect::<LokiroResult<Vec<_>>>()?;
        messages.reverse();
        Ok(messages)
    }

    // -------------------------------------------------------------------------
    // Approvals
    // -------------------------------------------------------------------------

    pub async fn create_approval(&self, req: ApprovalRequest) -> LokiroResult<ApprovalRequest> {
        in_tx!(self, conn, events, {
            insert_approval_tx(&mut conn, &req).await?;
            let actor = req.agent_id.as_deref().map(|a| format!("agent:{a}")).unwrap_or_else(|| "system".to_string());
            events.push(insert_audit_tx(&mut conn, &req.workspace_id, req.run_id.as_deref(), req.task_id.as_deref(), req.agent_id.as_deref(), "approval.requested", &actor, json!({ "approval_id": req.id, "kind": req.kind, "title": req.title })).await?);
            Ok(req)
        })
    }

    pub async fn get_approval(&self, approval_id: &str) -> LokiroResult<ApprovalRequest> {
        let row = sqlx::query("SELECT * FROM approvals WHERE id = ?").bind(approval_id).fetch_optional(&self.pool).await.map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("approval '{approval_id}'")))?;
        row_to_approval(&row)
    }

    pub async fn list_approvals(&self, workspace_id: &str, status: Option<ApprovalStatus>) -> LokiroResult<Vec<ApprovalRequest>> {
        let rows = if let Some(st) = status {
            sqlx::query(
                "SELECT * FROM approvals WHERE workspace_id = ? AND status = ? ORDER BY created_at DESC",
            ).bind(workspace_id).bind(st.as_str()).fetch_all(&self.pool).await.map_err(map_sqlx_err)?
        } else { sqlx::query("SELECT * FROM approvals WHERE workspace_id = ? ORDER BY created_at DESC").bind(workspace_id).fetch_all(&self.pool).await.map_err(map_sqlx_err)? };
        rows.iter().map(row_to_approval).collect()
    }

    pub async fn resolve_approval(
        &self, approval_id: &str, approve: bool, decided_by: &str, decision_note: Option<&str>,
    ) -> LokiroResult<ApprovalRequest> { self.resolve_approval_with_options(approval_id, approve, decided_by, decision_note, true).await }

    pub async fn resolve_approval_with_options(&self, approval_id: &str, approve: bool, decided_by: &str, decision_note: Option<&str>, advance_run: bool) -> LokiroResult<ApprovalRequest> {
        let approval = self.get_approval(approval_id).await?;
        if approval.status != ApprovalStatus::Pending {
            return Err(LokiroError::Conflict(format!("approval '{approval_id}' is already {:?}", approval.status)));
        }

        if approval.kind == ApprovalKind::ContextPatch
            && let Some(proposal_id) = approval.payload.get("proposal_id").and_then(Value::as_str)
        { self.resolve_context_patch(proposal_id, approve, decided_by, decision_note).await?; }

        let now = Utc::now();
        let now_str = fmt_dt(now);
        let next_status = if approve { ApprovalStatus::Approved } else { ApprovalStatus::Rejected };

        let updated = in_tx!(self, conn, events, {
            let upd = sqlx::query(
                "UPDATE approvals SET status = ?, decided_by = ?, decision_note = ?, decided_at = ? WHERE id = ? AND status = 'pending'",
            ).bind(next_status.as_str()).bind(decided_by).bind(decision_note).bind(&now_str).bind(approval_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
            if upd.rows_affected() != 1 { return Err(LokiroError::Conflict(format!("approval '{approval_id}' was resolved concurrently"))); }

            let mut task_next_opt: Option<TaskStatus> = None;
            if approval.kind == ApprovalKind::TaskCompletion
                && let Some(ref tid) = approval.task_id
            {
                let task_next = if approve { TaskStatus::Done } else { TaskStatus::Blocked };
                task_next_opt = Some(task_next);

                let task_sql = if approve {
                    "UPDATE tasks SET status = ?, kanban_column = ?, version = version + 1, updated_at = ? WHERE id = ?"
                } else { "UPDATE tasks SET status = ?, kanban_column = ?, assigned_agent_id = NULL, version = version + 1, updated_at = ? WHERE id = ?" };
                sqlx::query(task_sql).bind(task_next.as_str()).bind(task_next.as_str()).bind(&now_str).bind(tid).execute(&mut *conn).await.map_err(map_sqlx_err)?;

                if let Some(ref rid) = approval.run_id {
                    if approve {
                        sqlx::query(
                            "UPDATE run_steps SET status = ?, finished_at = ? WHERE run_id = ? AND task_id = ?",
                        ).bind(task_next.as_str()).bind(&now_str).bind(rid).bind(tid).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                    } else {
                        sqlx::query(
                            "UPDATE run_steps SET status = ?, agent_id = NULL, finished_at = NULL WHERE run_id = ? AND task_id = ?",
                        ).bind(task_next.as_str()).bind(rid).bind(tid).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                    }
                } else if approve { let _ = unlock_ready_downstream_tx(&mut conn, &approval.workspace_id, tid, now, &mut events).await?; }
            }

            let mut resolved_payload = json!({ "approval_id": approval_id, "kind": approval.kind, "status": next_status, "decision_note": decision_note });
            if let Some(tn) = task_next_opt { resolved_payload["task_status"] = json!(tn); }

            events.push(insert_audit_tx(&mut conn, &approval.workspace_id, approval.run_id.as_deref(), approval.task_id.as_deref(), approval.agent_id.as_deref(), "approval.resolved", decided_by, resolved_payload).await?);

            row_to_approval(&sqlx::query("SELECT * FROM approvals WHERE id = ?").bind(approval_id).fetch_one(&mut *conn).await.map_err(map_sqlx_err)?)
        })?;

        if advance_run
            && updated.kind == ApprovalKind::TaskCompletion
            && let Some(ref rid) = updated.run_id
        { let _ = self.advance_run(rid).await?; }
        Ok(updated)
    }

    pub async fn update_approval_ai_summary(&self, approval_id: &str, ai_summary: Value) -> LokiroResult<ApprovalRequest> {
        let now_str = fmt_dt(Utc::now());
        in_tx!(self, conn, events, {
            let existing = row_to_approval(&sqlx::query("SELECT * FROM approvals WHERE id = ?").bind(approval_id).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)? .ok_or_else(|| LokiroError::NotFound(format!("approval '{approval_id}'")))?)?;

            let mut payload_map = match existing.payload { Value::Object(map) => map, _ => serde_json::Map::new() };
            payload_map.insert("ai_summary".to_string(), ai_summary.clone());

            sqlx::query("UPDATE approvals SET payload_json = ? WHERE id = ?").bind(to_json_string(&Value::Object(payload_map))?).bind(approval_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            events.push(
                insert_audit_tx(
                    &mut conn, &existing.workspace_id, existing.run_id.as_deref(), existing.task_id.as_deref(), existing.agent_id.as_deref(), "approval.summarized",
                    "orchestrator", json!({ "approval_id": approval_id, "ai_summary": ai_summary, "summarized_at": now_str }),
                ).await?,
            );

            row_to_approval(&sqlx::query("SELECT * FROM approvals WHERE id = ?").bind(approval_id).fetch_one(&mut *conn).await.map_err(map_sqlx_err)?)
        })
    }

    pub async fn continue_approval_with_supplement(&self, approval_id: &str, decided_by: &str, supplement: &str) -> LokiroResult<ApprovalRequest> {
        let trimmed = supplement.trim();
        if trimmed.is_empty() { return Err(LokiroError::Validation("supplement text is required to continue task".to_string())); }
        let approval = self.get_approval(approval_id).await?;
        if approval.status != ApprovalStatus::Pending {
            return Err(LokiroError::Conflict(format!("approval '{approval_id}' is already {:?}", approval.status)));
        }

        if approval.kind == ApprovalKind::ContextPatch
            && let Some(proposal_id) = approval.payload.get("proposal_id").and_then(Value::as_str)
        { self.resolve_context_patch(proposal_id, false, decided_by, Some(trimmed)).await?; }

        let now_str = fmt_dt(Utc::now());
        let updated = in_tx!(self, conn, events, {
            let mut payload_map = match approval.payload.clone() { Value::Object(map) => map, _ => serde_json::Map::new() };
            payload_map.insert("resolution_action".to_string(), Value::String("continue_with_supplement".to_string()));
            payload_map.insert("supplement".to_string(), Value::String(trimmed.to_string()));

            let upd = sqlx::query(
                "UPDATE approvals SET status = 'rejected', decided_by = ?, decision_note = ?, decided_at = ?, payload_json = ? WHERE id = ? AND status = 'pending'",
            ).bind(decided_by).bind(trimmed).bind(&now_str).bind(to_json_string(&Value::Object(payload_map))?).bind(approval_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
            if upd.rows_affected() != 1 { return Err(LokiroError::Conflict(format!("approval '{approval_id}' was resolved concurrently"))); }

            if let Some(ref tid) = approval.task_id
                && let Some(row) = sqlx::query("SELECT metadata_json FROM tasks WHERE id = ?").bind(tid).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)?
            {
                let raw_meta: String = row.get("metadata_json");
                let mut meta_map = match serde_json::from_str::<Value>(&raw_meta) { Ok(Value::Object(map)) => map, _ => serde_json::Map::new() };
                let mut history = meta_map.get("human_supplements").and_then(Value::as_array).cloned().unwrap_or_default();
                history.push(json!({ "note": trimmed, "approval_id": approval_id, "decided_by": decided_by, "created_at": now_str }));
                meta_map.insert("human_supplements".to_string(), Value::Array(history));
                meta_map.insert("latest_human_supplement".to_string(), Value::String(trimmed.to_string()));
                let meta_str = to_json_string(&Value::Object(meta_map))?;

                if approval.kind == ApprovalKind::TaskCompletion {
                    sqlx::query(
                        "UPDATE tasks SET status = 'ready', kanban_column = 'ready', assigned_agent_id = NULL, metadata_json = ?, version = version + 1, updated_at = ? WHERE id = ?",
                    ).bind(&meta_str).bind(&now_str).bind(tid).execute(&mut *conn).await.map_err(map_sqlx_err)?;

                    if let Some(ref rid) = approval.run_id {
                        sqlx::query(
                            "UPDATE run_steps SET status = 'ready', agent_id = NULL, started_at = NULL, finished_at = NULL, error_message = NULL WHERE run_id = ? AND task_id = ?",
                        ).bind(rid).bind(tid).execute(&mut *conn).await.map_err(map_sqlx_err)?;

                        let run_upd = sqlx::query(
                            "UPDATE workflow_runs SET status = 'running', finished_at = NULL WHERE id = ? AND status = 'waiting_approval'",
                        ).bind(rid).execute(&mut *conn).await.map_err(map_sqlx_err)?;

                        if run_upd.rows_affected() > 0 {
                            events.push(insert_audit_tx( &mut conn, &approval.workspace_id, Some(rid), Some(tid), None, "run.resumed", decided_by, json!({ "status": RunStatus::Running, "reason": "continue_with_supplement" }), ).await?);
                        }

                        sqlx::query(
                            "UPDATE approvals SET status = 'expired', decided_by = ?, decision_note = 'Superseded by human supplement revision', decided_at = ? WHERE run_id = ? AND task_id = ? AND kind = 'task_completion' AND status = 'pending' AND id != ?",
                        ).bind(decided_by).bind(&now_str).bind(rid).bind(tid).bind(approval_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                    }
                } else {
                    sqlx::query(
                        "UPDATE tasks SET metadata_json = ?, version = version + 1, updated_at = ? WHERE id = ?",
                    ).bind(&meta_str).bind(&now_str).bind(tid).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                }
            }

            events.push(
                insert_audit_tx(
                    &mut conn, &approval.workspace_id, approval.run_id.as_deref(), approval.task_id.as_deref(), approval.agent_id.as_deref(), "approval.resolved", decided_by,
                    json!({
                        "approval_id": approval_id, "kind": approval.kind, "status": ApprovalStatus::Rejected,
                        "task_status": (approval.kind == ApprovalKind::TaskCompletion).then_some(TaskStatus::Ready), "action": "continue_with_supplement", "decision_note": trimmed,
                    }),
                ).await?,
            );

            events.push(
                insert_audit_tx(
                    &mut conn, &approval.workspace_id, approval.run_id.as_deref(), approval.task_id.as_deref(), approval.agent_id.as_deref(), "approval.continued", decided_by,
                    json!({ "approval_id": approval_id, "run_id": approval.run_id, "task_id": approval.task_id, "supplement": trimmed }),
                ).await?,
            );

            row_to_approval(&sqlx::query("SELECT * FROM approvals WHERE id = ?").bind(approval_id).fetch_one(&mut *conn).await.map_err(map_sqlx_err)?)
        })?;

        if let Some(ref rid) = updated.run_id
            && let Ok(channels) = self.list_channels(&updated.workspace_id, Some(rid)).await
        {
            let target_channel = if let Some(ref tid) = updated.task_id {
                let short: String = tid.chars().take(8).collect();
                channels.iter().find(|c| c.name.contains(tid.as_str()) || c.name.contains(&short)).or_else(|| channels.first())
            } else { channels.first() };
            if let Some(ch) = target_channel {
                let _ = self.post_human_interjection(&ch.id, decided_by, &format!("[Supplement & Continue] {trimmed}"), None).await;
            }
        }

        Ok(updated)
    }

    // -------------------------------------------------------------------------
    // Append-Only Audit Events & Timeline Replay
    // -------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub async fn append_audit_event(
        &self, workspace_id: &str, run_id: Option<&str>, task_id: Option<&str>, agent_id: Option<&str>, event_type: &str, actor: &str, payload: Value,
    ) -> LokiroResult<AuditEvent> {
        let mut conn = self.pool.acquire().await.map_err(map_sqlx_err)?;
        let ev = insert_audit_tx(&mut conn, workspace_id, run_id, task_id, agent_id, event_type, actor, payload).await?;
        self.broadcast_events(vec![ev.clone()]);
        Ok(ev)
    }

    async fn query_timeline(
        &self, workspace_id: &str, run_id: Option<&str>, after_seq: Option<i64>, event_type: Option<&str>, limit: Option<usize>, descending: bool,
    ) -> LokiroResult<Vec<AuditEvent>> {
        let after = after_seq.unwrap_or(0);
        let lim = limit.unwrap_or(200) as i64;
        let order = if descending { "DESC" } else { "ASC" };

        let mut sql =
            String::from("SELECT * FROM audit_events WHERE workspace_id = ? AND seq > ?");
        if run_id.is_some() { sql.push_str(" AND run_id = ?"); }
        if event_type.is_some() { sql.push_str(" AND event_type = ?"); }
        sql.push_str(&format!(" ORDER BY seq {order} LIMIT ?"));

        let mut q = sqlx::query(&sql).bind(workspace_id).bind(after);
        if let Some(rid) = run_id { q = q.bind(rid); }
        if let Some(et) = event_type { q = q.bind(et); }
        let rows = q.bind(lim).fetch_all(&self.pool).await.map_err(map_sqlx_err)?;
        let mut events: Vec<AuditEvent> = rows.iter().map(row_to_audit_event).collect::<LokiroResult<_>>()?;
        if descending { events.reverse(); }
        Ok(events)
    }

    pub async fn list_timeline(
        &self, workspace_id: &str, run_id: Option<&str>, after_seq: Option<i64>, event_type: Option<&str>, limit: Option<usize>,
    ) -> LokiroResult<Vec<AuditEvent>> { self.query_timeline(workspace_id, run_id, after_seq, event_type, limit, false).await }

    pub async fn list_latest_timeline(
        &self, workspace_id: &str, run_id: Option<&str>, after_seq: Option<i64>, event_type: Option<&str>, limit: Option<usize>,
    ) -> LokiroResult<Vec<AuditEvent>> { self.query_timeline(workspace_id, run_id, after_seq, event_type, limit, true).await }

    pub async fn list_latest_task_timeline(
        &self, workspace_id: &str, task_id: &str, limit: Option<usize>,
    ) -> LokiroResult<Vec<AuditEvent>> {
        let lim = limit.unwrap_or(200) as i64;
        let rows = sqlx::query(
            "SELECT * FROM audit_events WHERE workspace_id = ? AND task_id = ? ORDER BY seq DESC LIMIT ?",
        ).bind(workspace_id).bind(task_id).bind(lim).fetch_all(&self.pool).await.map_err(map_sqlx_err)?;
        let mut events: Vec<AuditEvent> = rows.iter().map(row_to_audit_event).collect::<LokiroResult<_>>()?;
        events.reverse();
        Ok(events)
    }

    pub async fn list_timeline_all(&self, run_id: Option<&str>, after_seq: Option<i64>, limit: Option<usize>) -> LokiroResult<Vec<AuditEvent>> {
        let after = after_seq.unwrap_or(0);
        let lim = limit.unwrap_or(500) as i64;
        let rows = if let Some(rid) = run_id {
            sqlx::query("SELECT * FROM audit_events WHERE run_id = ? AND seq > ? ORDER BY seq ASC LIMIT ?").bind(rid).bind(after).bind(lim).fetch_all(&self.pool).await.map_err(map_sqlx_err)?
        } else { sqlx::query("SELECT * FROM audit_events WHERE seq > ? ORDER BY seq ASC LIMIT ?").bind(after).bind(lim).fetch_all(&self.pool).await.map_err(map_sqlx_err)? };
        rows.iter().map(row_to_audit_event).collect()
    }

    // -------------------------------------------------------------------------
    // LLM Token & KV-Cache Telemetry
    // -------------------------------------------------------------------------

    pub async fn record_llm_usage(&self, mut record: LlmUsageRecord) -> LokiroResult<LlmUsageRecord> {
        normalize_usage_record(&mut record);
        in_tx!(self, conn, events, {
            sqlx::query(
                "INSERT INTO llm_usage_records ( id, workspace_id, run_id, task_id, step_id, agent_id, provider, transport, model, phase, input_tokens, cache_read_tokens, cache_write_tokens, output_tokens, thinking_tokens, context_window, context_used_tokens, ttft_ms, streaming_ms, duration_ms, tool_calls_count, tool_exec_ms, cost_usd, cache_savings_usd, estimated, metadata_json, created_at ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            ).bind(&record.id).bind(&record.workspace_id).bind(&record.run_id).bind(&record.task_id).bind(&record.step_id).bind(&record.agent_id).bind(record.provider.as_str()).bind(record.transport.as_str()).bind(&record.model).bind(&record.phase).bind(record.input_tokens as i64).bind(record.cache_read_tokens as i64).bind(record.cache_write_tokens as i64).bind(record.output_tokens as i64).bind(record.thinking_tokens as i64).bind(record.context_window.map(|v| v as i64)).bind(record.context_used_tokens.map(|v| v as i64)).bind(record.ttft_ms.map(|v| v as i64)).bind(record.streaming_ms.map(|v| v as i64)).bind(record.duration_ms as i64).bind(record.tool_calls_count as i64).bind(record.tool_exec_ms as i64).bind(record.cost_usd).bind(record.cache_savings_usd).bind(i64::from(record.estimated)).bind(to_json_string(&record.metadata)?).bind(fmt_dt(record.created_at)).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            let actor = record.agent_id.as_deref().map(|a| format!("agent:{a}")).unwrap_or_else(|| "system".to_string());
            events.push(
                insert_audit_tx(
                    &mut conn, &record.workspace_id, record.run_id.as_deref(), record.task_id.as_deref(), record.agent_id.as_deref(), "telemetry.usage_recorded", &actor,
                    json!({
                        "record_id": record.id, "model": record.model, "provider": record.provider, "phase": record.phase, "total_tokens": record.total_tokens(),
                        "cache_read_tokens": record.cache_read_tokens, "cache_hit_pct": record.cache_hit_pct(), "cost_usd": record.cost_usd, "duration_ms": record.duration_ms,
                    }),
                ).await?,
            );
            Ok(record)
        })
    }

    pub async fn upsert_llm_usage_batch(&self, mut records: Vec<LlmUsageRecord>) -> LokiroResult<usize> {
        if records.is_empty() { return Ok(0); }
        for record in &mut records { normalize_usage_record(record); }
        let count = records.len();
        in_tx!(self, conn, {
            let valid_runs: HashSet<String> = sqlx::query_scalar::<_, String>("SELECT id FROM workflow_runs").fetch_all(&mut *conn).await.map_err(map_sqlx_err)?.into_iter().collect();
            let valid_tasks: HashSet<String> = sqlx::query_scalar::<_, String>("SELECT id FROM tasks").fetch_all(&mut *conn).await.map_err(map_sqlx_err)?.into_iter().collect();

            for record in &records {
                let effective_run_id = record.run_id.as_deref().filter(|id| valid_runs.contains(*id));
                let effective_task_id = record.task_id.as_deref().filter(|id| valid_tasks.contains(*id));
                sqlx::query(
                    "INSERT INTO llm_usage_records ( id, workspace_id, run_id, task_id, step_id, agent_id, provider, transport, model, phase, input_tokens, cache_read_tokens, cache_write_tokens, output_tokens, thinking_tokens, context_window, context_used_tokens, ttft_ms, streaming_ms, duration_ms, tool_calls_count, tool_exec_ms, cost_usd, cache_savings_usd, estimated, metadata_json, created_at ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(id) DO UPDATE SET run_id = COALESCE(excluded.run_id, llm_usage_records.run_id), task_id = COALESCE(excluded.task_id, llm_usage_records.task_id), model = excluded.model, input_tokens = excluded.input_tokens, cache_read_tokens = excluded.cache_read_tokens, cache_write_tokens = excluded.cache_write_tokens, output_tokens = excluded.output_tokens, thinking_tokens = excluded.thinking_tokens, context_window = excluded.context_window, context_used_tokens = excluded.context_used_tokens, duration_ms = excluded.duration_ms, streaming_ms = excluded.streaming_ms, tool_calls_count = excluded.tool_calls_count, tool_exec_ms = excluded.tool_exec_ms, cost_usd = excluded.cost_usd, cache_savings_usd = excluded.cache_savings_usd, estimated = excluded.estimated, metadata_json = excluded.metadata_json",
                ).bind(&record.id).bind(&record.workspace_id).bind(effective_run_id).bind(effective_task_id).bind(&record.step_id).bind(&record.agent_id).bind(record.provider.as_str()).bind(record.transport.as_str()).bind(&record.model).bind(&record.phase).bind(record.input_tokens as i64).bind(record.cache_read_tokens as i64).bind(record.cache_write_tokens as i64).bind(record.output_tokens as i64).bind(record.thinking_tokens as i64).bind(record.context_window.map(|v| v as i64)).bind(record.context_used_tokens.map(|v| v as i64)).bind(record.ttft_ms.map(|v| v as i64)).bind(record.streaming_ms.map(|v| v as i64)).bind(record.duration_ms as i64).bind(record.tool_calls_count as i64).bind(record.tool_exec_ms as i64).bind(record.cost_usd).bind(record.cache_savings_usd).bind(i64::from(record.estimated)).bind(to_json_string(&record.metadata)?).bind(fmt_dt(record.created_at)).execute(&mut *conn)
                .await.map_err(map_sqlx_err)?;
            }
            Ok(count)
        })
    }

    pub async fn list_llm_usage(&self, workspace_id: &str, run_id: Option<&str>, task_id: Option<&str>, limit: Option<i64>) -> LokiroResult<Vec<LlmUsageRecord>> {
        let lim = limit.unwrap_or(2000).clamp(1, 10_000);
        let mut sql = String::from("SELECT * FROM llm_usage_records WHERE workspace_id = ?");
        if run_id.is_some() { sql.push_str(" AND run_id = ?"); }
        if task_id.is_some() { sql.push_str(" AND task_id = ?"); }
        sql.push_str(" ORDER BY created_at DESC LIMIT ?");

        let mut q = sqlx::query(&sql).bind(workspace_id);
        if let Some(rid) = run_id { q = q.bind(rid); }
        if let Some(tid) = task_id { q = q.bind(tid); }
        let rows = q.bind(lim).fetch_all(&self.pool).await.map_err(map_sqlx_err)?;
        rows.iter().map(row_to_llm_usage_record).collect()
    }

    // =========================================================================
    // Durable Orchestrator Runtime State, Jobs, Pending Merges & Sessions
    // =========================================================================

    pub async fn upsert_run_runtime_state(&self, state: RunRuntimeState) -> LokiroResult<RunRuntimeState> {
        sqlx::query(
            "INSERT INTO run_runtime_state ( run_id, workspace_id, dispatch_mode, decomposing, override_provider, override_model, override_effort, recovery_attempts, last_error, updated_at ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(run_id) DO UPDATE SET workspace_id = excluded.workspace_id, dispatch_mode = excluded.dispatch_mode, decomposing = excluded.decomposing, override_provider = excluded.override_provider, override_model = excluded.override_model, override_effort = excluded.override_effort, recovery_attempts = excluded.recovery_attempts, last_error = excluded.last_error, updated_at = excluded.updated_at",
        ).bind(&state.run_id).bind(&state.workspace_id).bind(state.dispatch_mode.as_str()).bind(i64::from(state.decomposing)).bind(state.override_provider.map(|p| p.as_str())).bind(&state.override_model).bind(state.override_effort.map(|e| e.as_str())).bind(state.recovery_attempts as i64).bind(&state.last_error).bind(fmt_dt(state.updated_at)).execute(&self.pool).await.map_err(map_sqlx_err)?;
        Ok(state)
    }

    pub async fn get_run_runtime_state(&self, run_id: &str) -> LokiroResult<Option<RunRuntimeState>> {
        let row = sqlx::query("SELECT * FROM run_runtime_state WHERE run_id = ?").bind(run_id).fetch_optional(&self.pool).await.map_err(map_sqlx_err)?;
        row.as_ref().map(row_to_run_runtime_state).transpose()
    }

    pub async fn set_run_decomposing(&self, run_id: &str, decomposing: bool) -> LokiroResult<()> {
        sqlx::query("UPDATE run_runtime_state SET decomposing = ?, updated_at = ? WHERE run_id = ?").bind(i64::from(decomposing)).bind(fmt_dt(Utc::now())).bind(run_id).execute(&self.pool).await.map_err(map_sqlx_err)?;
        Ok(())
    }

    pub async fn increment_run_recovery_attempts(&self, run_id: &str, last_error: Option<&str>) -> LokiroResult<()> {
        sqlx::query(
            "UPDATE run_runtime_state SET recovery_attempts = recovery_attempts + 1, last_error = COALESCE(?, last_error), updated_at = ? WHERE run_id = ?",
        ).bind(last_error).bind(fmt_dt(Utc::now())).bind(run_id).execute(&self.pool).await.map_err(map_sqlx_err)?;
        Ok(())
    }

    pub async fn reset_run_recovery_attempts(&self, run_id: &str) -> LokiroResult<()> {
        sqlx::query(
            "UPDATE run_runtime_state SET recovery_attempts = 0, last_error = NULL, updated_at = ? WHERE run_id = ?",
        ).bind(fmt_dt(Utc::now())).bind(run_id).execute(&self.pool).await.map_err(map_sqlx_err)?;
        Ok(())
    }

    pub async fn list_active_runs_all_workspaces(&self) -> LokiroResult<Vec<lokiro_core::WorkflowRun>> {
        let rows = sqlx::query(
            "SELECT * FROM workflow_runs WHERE status IN ('running', 'waiting_approval') ORDER BY created_at ASC",
        ).fetch_all(&self.pool).await.map_err(map_sqlx_err)?;
        rows.iter().map(super::rows::row_to_run).collect()
    }

    pub async fn create_runtime_job(&self, mut job: RuntimeJob) -> LokiroResult<RuntimeJob> {
        if job.id.trim().is_empty() { job.id = Uuid::new_v4().to_string(); }
        sqlx::query(
            "INSERT INTO runtime_jobs ( id, workspace_id, run_id, task_id, job_kind, status, provider, transport, agent_id, conversation_id, model, effort, attempt_count, last_error, payload_json, started_at, updated_at, finished_at ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        ).bind(&job.id).bind(&job.workspace_id).bind(&job.run_id).bind(&job.task_id).bind(job.job_kind.as_str()).bind(job.status.as_str()).bind(job.provider.map(|p| p.as_str())).bind(job.transport.map(|t| t.as_str())).bind(&job.agent_id).bind(&job.conversation_id).bind(&job.model).bind(job.effort.map(|e| e.as_str())).bind(job.attempt_count as i64).bind(&job.last_error).bind(to_json_string(&job.payload_json)?).bind(fmt_dt(job.started_at)).bind(fmt_dt(job.updated_at)).bind(job.finished_at.map(fmt_dt)).execute(&self.pool).await.map_err(map_sqlx_err)?;
        Ok(job)
    }

    pub async fn update_runtime_job_conversation(&self, job_id: &str, conversation_id: &str, model: Option<&str>) -> LokiroResult<()> {
        sqlx::query(
            "UPDATE runtime_jobs SET conversation_id = ?, model = COALESCE(?, model), updated_at = ? WHERE id = ?",
        ).bind(conversation_id).bind(model).bind(fmt_dt(Utc::now())).bind(job_id).execute(&self.pool).await.map_err(map_sqlx_err)?;
        Ok(())
    }

    pub async fn finish_runtime_job(&self, job_id: &str, status: RuntimeJobStatus, last_error: Option<&str>) -> LokiroResult<()> {
        let now_str = fmt_dt(Utc::now());
        sqlx::query(
            "UPDATE runtime_jobs SET status = ?, last_error = COALESCE(?, last_error), updated_at = ?, finished_at = COALESCE(finished_at, ?) WHERE id = ?",
        ).bind(status.as_str()).bind(last_error).bind(&now_str).bind(&now_str).bind(job_id).execute(&self.pool).await.map_err(map_sqlx_err)?;
        Ok(())
    }

    pub async fn cancel_runtime_jobs_for_run(&self, run_id: &str, reason: &str) -> LokiroResult<usize> {
        let now_str = fmt_dt(Utc::now());
        let res = sqlx::query(
            "UPDATE runtime_jobs SET status = 'cancelled', last_error = COALESCE(last_error, ?), updated_at = ?, finished_at = COALESCE(finished_at, ?) WHERE run_id = ? AND status IN ('pending', 'running')",
        ).bind(reason).bind(&now_str).bind(&now_str).bind(run_id).execute(&self.pool).await.map_err(map_sqlx_err)?;
        Ok(res.rows_affected() as usize)
    }

    pub async fn cancel_active_runtime_jobs_for_tasks(&self, task_ids: &[String], reason: &str) -> LokiroResult<usize> {
        if task_ids.is_empty() { return Ok(0); }
        let now_str = fmt_dt(Utc::now());
        in_tx!(self, conn, {
            let mut total = 0usize;
            for tid in task_ids {
                let res = sqlx::query(
                    "UPDATE runtime_jobs SET status = 'cancelled', last_error = COALESCE(last_error, ?), updated_at = ?, finished_at = COALESCE(finished_at, ?) WHERE task_id = ? AND status IN ('pending', 'running')",
                ).bind(reason).bind(&now_str).bind(&now_str).bind(tid).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                total += res.rows_affected() as usize;
            }
            Ok(total)
        })
    }

    pub async fn find_latest_runtime_job_for_task(&self, workspace_id: &str, task_id: &str, kind: Option<RuntimeJobKind>) -> LokiroResult<Option<RuntimeJob>> {
        let row = if let Some(k) = kind {
            sqlx::query(
                "SELECT * FROM runtime_jobs WHERE workspace_id = ? AND task_id = ? AND job_kind = ? ORDER BY updated_at DESC, started_at DESC LIMIT 1",
            ).bind(workspace_id).bind(task_id).bind(k.as_str()).fetch_optional(&self.pool).await.map_err(map_sqlx_err)?
        } else {
            sqlx::query(
                "SELECT * FROM runtime_jobs WHERE workspace_id = ? AND task_id = ? ORDER BY updated_at DESC, started_at DESC LIMIT 1",
            ).bind(workspace_id).bind(task_id).fetch_optional(&self.pool).await.map_err(map_sqlx_err)?
        };
        row.as_ref().map(row_to_runtime_job).transpose()
    }

    pub async fn list_active_runtime_jobs(&self, run_id: Option<&str>) -> LokiroResult<Vec<RuntimeJob>> {
        let rows = if let Some(rid) = run_id {
            sqlx::query(
                "SELECT * FROM runtime_jobs WHERE run_id = ? AND status IN ('pending', 'running') ORDER BY started_at ASC",
            ).bind(rid).fetch_all(&self.pool).await.map_err(map_sqlx_err)?
        } else { sqlx::query( "SELECT * FROM runtime_jobs WHERE status IN ('pending', 'running') ORDER BY started_at ASC", ).fetch_all(&self.pool).await.map_err(map_sqlx_err)? };
        rows.iter().map(row_to_runtime_job).collect()
    }

    pub async fn list_active_runtime_jobs_for_workspace(&self, workspace_id: &str) -> LokiroResult<Vec<RuntimeJob>> {
        let rows = sqlx::query(
            "SELECT * FROM runtime_jobs WHERE workspace_id = ? AND status IN ('pending', 'running') ORDER BY started_at ASC",
        ).bind(workspace_id).fetch_all(&self.pool).await.map_err(map_sqlx_err)?;
        rows.iter().map(row_to_runtime_job).collect()
    }

    pub async fn has_active_runtime_job_for_task(&self, task_id: &str, kind: RuntimeJobKind) -> LokiroResult<bool> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM runtime_jobs WHERE task_id = ? AND job_kind = ? AND status IN ('pending', 'running')",
        ).bind(task_id).bind(kind.as_str()).fetch_one(&self.pool).await.map_err(map_sqlx_err)?;
        Ok(count > 0)
    }

    pub async fn count_runtime_jobs_for_task(&self, run_id: Option<&str>, task_id: &str, kind: RuntimeJobKind) -> LokiroResult<u32> {
        let count: i64 = if let Some(rid) = run_id {
            sqlx::query_scalar(
                "SELECT COUNT(*) FROM runtime_jobs WHERE run_id = ? AND task_id = ? AND job_kind = ?",
            ).bind(rid).bind(task_id).bind(kind.as_str()).fetch_one(&self.pool).await.map_err(map_sqlx_err)?
        } else { sqlx::query_scalar("SELECT COUNT(*) FROM runtime_jobs WHERE task_id = ? AND job_kind = ?").bind(task_id).bind(kind.as_str()).fetch_one(&self.pool).await.map_err(map_sqlx_err)? };
        Ok(count.max(0) as u32)
    }

    pub async fn get_active_decomposing_task_ids(&self, run_id: &str) -> LokiroResult<HashSet<String>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT task_id FROM runtime_jobs WHERE run_id = ? AND job_kind = 'decompose' AND status IN ('pending', 'running')",
        ).bind(run_id).fetch_all(&self.pool).await.map_err(map_sqlx_err)?;
        Ok(rows.into_iter().collect())
    }

    pub async fn upsert_pending_worktree_merge(&self, rec: PendingWorktreeMergeRecord) -> LokiroResult<()> {
        sqlx::query(
            "INSERT INTO pending_worktree_merges (run_id, task_id, repo_root, worktree_path, branch, target_branch, created_at) VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT(run_id, task_id) DO UPDATE SET repo_root = excluded.repo_root, worktree_path = excluded.worktree_path, branch = excluded.branch, target_branch = excluded.target_branch, created_at = excluded.created_at",
        ).bind(&rec.run_id).bind(&rec.task_id).bind(&rec.repo_root).bind(&rec.worktree_path).bind(&rec.branch).bind(&rec.target_branch).bind(fmt_dt(rec.created_at)).execute(&self.pool).await.map_err(map_sqlx_err)?;
        Ok(())
    }

    pub async fn take_pending_worktree_merge(&self, run_id: &str, task_id: &str) -> LokiroResult<Option<PendingWorktreeMergeRecord>> {
        in_tx!(self, conn, {
            let row = sqlx::query("SELECT * FROM pending_worktree_merges WHERE run_id = ? AND task_id = ?").bind(run_id).bind(task_id).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)?;
            let parsed = row.as_ref().map(row_to_pending_worktree_merge).transpose()?;
            if parsed.is_some() {
                sqlx::query("DELETE FROM pending_worktree_merges WHERE run_id = ? AND task_id = ?").bind(run_id).bind(task_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
            }
            Ok(parsed)
        })
    }

    pub async fn take_all_pending_worktree_merges_for_run(&self, run_id: &str) -> LokiroResult<Vec<PendingWorktreeMergeRecord>> {
        in_tx!(self, conn, {
            let rows = sqlx::query("SELECT * FROM pending_worktree_merges WHERE run_id = ?").bind(run_id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?;
            let parsed: Vec<PendingWorktreeMergeRecord> = rows.iter().map(row_to_pending_worktree_merge).collect::<LokiroResult<_>>()?;
            if !parsed.is_empty() {
                sqlx::query("DELETE FROM pending_worktree_merges WHERE run_id = ?").bind(run_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
            }
            Ok(parsed)
        })
    }

    pub async fn get_pending_worktree_merge(&self, run_id: &str, task_id: &str) -> LokiroResult<Option<PendingWorktreeMergeRecord>> {
        let row = sqlx::query("SELECT * FROM pending_worktree_merges WHERE run_id = ? AND task_id = ?").bind(run_id).bind(task_id).fetch_optional(&self.pool).await.map_err(map_sqlx_err)?;
        row.as_ref().map(row_to_pending_worktree_merge).transpose()
    }

    pub async fn list_pending_worktree_merges_for_run(&self, run_id: &str) -> LokiroResult<Vec<PendingWorktreeMergeRecord>> {
        let rows = sqlx::query("SELECT * FROM pending_worktree_merges WHERE run_id = ? ORDER BY created_at DESC").bind(run_id).fetch_all(&self.pool).await.map_err(map_sqlx_err)?;
        rows.iter().map(row_to_pending_worktree_merge).collect()
    }

    pub async fn list_pending_worktree_merges_for_workspace(&self, workspace_id: &str) -> LokiroResult<Vec<PendingWorktreeMergeRecord>> {
        let rows = sqlx::query(
            "SELECT p.* FROM pending_worktree_merges p INNER JOIN workflow_runs r ON r.id = p.run_id WHERE r.workspace_id = ? ORDER BY p.created_at DESC",
        ).bind(workspace_id).fetch_all(&self.pool).await.map_err(map_sqlx_err)?;
        rows.iter().map(row_to_pending_worktree_merge).collect()
    }

    pub async fn find_latest_pending_worktree_for_task(&self, task_id: &str) -> LokiroResult<Option<PendingWorktreeMergeRecord>> {
        let row = sqlx::query("SELECT * FROM pending_worktree_merges WHERE task_id = ? ORDER BY created_at DESC LIMIT 1").bind(task_id).fetch_optional(&self.pool).await.map_err(map_sqlx_err)?;
        row.as_ref().map(row_to_pending_worktree_merge).transpose()
    }

    pub async fn rebind_pending_worktree_merge(&self, old_run_id: &str, new_run_id: &str, task_id: &str) -> LokiroResult<Option<PendingWorktreeMergeRecord>> {
        in_tx!(self, conn, {
            let row = sqlx::query("SELECT * FROM pending_worktree_merges WHERE run_id = ? AND task_id = ?").bind(old_run_id).bind(task_id).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)?;
            let Some(mut rec) = row.as_ref().map(row_to_pending_worktree_merge).transpose()? else { return Ok(None); };
            if old_run_id == new_run_id { return Ok(Some(rec)); }
            rec.run_id = new_run_id.to_string();
            rec.created_at = Utc::now();
            sqlx::query(
                "INSERT INTO pending_worktree_merges (run_id, task_id, repo_root, worktree_path, branch, target_branch, created_at) VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT(run_id, task_id) DO UPDATE SET repo_root = excluded.repo_root, worktree_path = excluded.worktree_path, branch = excluded.branch, target_branch = excluded.target_branch, created_at = excluded.created_at",
            ).bind(&rec.run_id).bind(&rec.task_id).bind(&rec.repo_root).bind(&rec.worktree_path).bind(&rec.branch).bind(&rec.target_branch).bind(fmt_dt(rec.created_at)).execute(&mut *conn).await.map_err(map_sqlx_err)?;
            sqlx::query("DELETE FROM pending_worktree_merges WHERE run_id = ? AND task_id = ?").bind(old_run_id).bind(task_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
            Ok(Some(rec))
        })
    }

    pub async fn take_pending_worktree_merges_for_task(&self, task_id: &str) -> LokiroResult<Vec<PendingWorktreeMergeRecord>> {
        in_tx!(self, conn, {
            let rows = sqlx::query("SELECT * FROM pending_worktree_merges WHERE task_id = ?").bind(task_id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?;
            let parsed: Vec<PendingWorktreeMergeRecord> = rows.iter().map(row_to_pending_worktree_merge).collect::<LokiroResult<_>>()?;
            if !parsed.is_empty() {
                sqlx::query("DELETE FROM pending_worktree_merges WHERE task_id = ?").bind(task_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
            }
            Ok(parsed)
        })
    }

    pub async fn upsert_shared_session(&self, rec: SharedSessionRecord) -> LokiroResult<()> {
        sqlx::query(
            "INSERT INTO shared_sessions (scope_key, parent_task_id, conversation_id, provider, transport, model, turns_json, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(scope_key, parent_task_id) DO UPDATE SET conversation_id = excluded.conversation_id, provider = excluded.provider, transport = excluded.transport, model = excluded.model, turns_json = excluded.turns_json, updated_at = excluded.updated_at",
        ).bind(&rec.scope_key).bind(&rec.parent_task_id).bind(&rec.conversation_id).bind(rec.provider.as_str()).bind(rec.transport.as_str()).bind(&rec.model).bind(to_json_string(&rec.turns_json)?).bind(fmt_dt(rec.updated_at)).execute(&self.pool).await.map_err(map_sqlx_err)?;
        Ok(())
    }

    pub async fn get_shared_session(&self, scope_key: &str, parent_task_id: &str) -> LokiroResult<Option<SharedSessionRecord>> {
        let row = sqlx::query("SELECT * FROM shared_sessions WHERE scope_key = ? AND parent_task_id = ?").bind(scope_key).bind(parent_task_id).fetch_optional(&self.pool).await.map_err(map_sqlx_err)?;
        row.as_ref().map(row_to_shared_session).transpose()
    }

    pub async fn has_shared_session(&self, scope_key: &str, parent_task_id: &str) -> LokiroResult<bool> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM shared_sessions WHERE scope_key = ? AND parent_task_id = ?",
        ).bind(scope_key).bind(parent_task_id).fetch_one(&self.pool).await.map_err(map_sqlx_err)?;
        Ok(count > 0)
    }

    pub async fn list_shared_sessions_for_scope(&self, scope_key: &str) -> LokiroResult<Vec<SharedSessionRecord>> {
        let rows = sqlx::query(
            "SELECT * FROM shared_sessions WHERE scope_key = ? ORDER BY updated_at DESC, parent_task_id ASC",
        ).bind(scope_key).fetch_all(&self.pool).await.map_err(map_sqlx_err)?;
        rows.iter().map(row_to_shared_session).collect()
    }

    pub async fn list_shared_sessions_for_workspace(&self, workspace_id: &str) -> LokiroResult<Vec<SharedSessionRecord>> {
        let rows = sqlx::query(
            "SELECT * FROM shared_sessions WHERE scope_key = ? OR scope_key LIKE ? OR scope_key IN (SELECT id FROM workflow_runs WHERE workspace_id = ?) ORDER BY updated_at DESC, scope_key ASC, parent_task_id ASC",
        ).bind(format!("ws:{workspace_id}")).bind(format!("ws:{workspace_id}:%")).bind(workspace_id).fetch_all(&self.pool).await.map_err(map_sqlx_err)?;
        rows.iter().map(row_to_shared_session).collect()
    }

    pub async fn delete_shared_sessions_for_scope(&self, scope_key: &str) -> LokiroResult<()> {
        sqlx::query("DELETE FROM shared_sessions WHERE scope_key = ?").bind(scope_key).execute(&self.pool).await.map_err(map_sqlx_err)?;
        Ok(())
    }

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

        sqlx::query(
            "INSERT INTO worktree_merge_conflicts ( id, workspace_id, run_id, incoming_task_id, incoming_agent_id, counterparty_task_id, counterparty_agent_id, branch, target_branch, worktree_path, conflicted_files_json, conflict_channel_id, status, rounds_attempted, resolved_merge_sha, resolution_summary, last_error, created_at, updated_at, resolved_at ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(id) DO UPDATE SET incoming_agent_id = excluded.incoming_agent_id, counterparty_task_id = excluded.counterparty_task_id, counterparty_agent_id = excluded.counterparty_agent_id, conflicted_files_json = excluded.conflicted_files_json, conflict_channel_id = excluded.conflict_channel_id, status = excluded.status, rounds_attempted = excluded.rounds_attempted, resolved_merge_sha = excluded.resolved_merge_sha, resolution_summary = excluded.resolution_summary, last_error = excluded.last_error, updated_at = excluded.updated_at, resolved_at = excluded.resolved_at",
        ).bind(&rec.id).bind(&rec.workspace_id).bind(&rec.run_id).bind(&rec.incoming_task_id).bind(&rec.incoming_agent_id).bind(&rec.counterparty_task_id).bind(&rec.counterparty_agent_id).bind(&rec.branch).bind(&rec.target_branch).bind(&rec.worktree_path).bind(to_json_string(&rec.conflicted_files)?).bind(&rec.conflict_channel_id).bind(rec.status.as_str()).bind(i64::from(rec.rounds_attempted)).bind(&rec.resolved_merge_sha).bind(&rec.resolution_summary).bind(&rec.last_error).bind(fmt_dt(rec.created_at)).bind(fmt_dt(rec.updated_at)).bind(rec.resolved_at.map(fmt_dt)).execute(&self.pool).await.map_err(map_sqlx_err)?;
        Ok(rec)
    }

    pub async fn get_worktree_merge_conflict(&self, conflict_id: &str) -> LokiroResult<WorktreeMergeConflictRecord> {
        let row = sqlx::query("SELECT * FROM worktree_merge_conflicts WHERE id = ?").bind(conflict_id).fetch_optional(&self.pool).await.map_err(map_sqlx_err)?
            .ok_or_else(|| { LokiroError::NotFound(format!("worktree merge conflict '{conflict_id}'")) })?;
        row_to_worktree_merge_conflict(&row)
    }

    pub async fn find_active_worktree_merge_conflict(&self, run_id: &str, incoming_task_id: &str) -> LokiroResult<Option<WorktreeMergeConflictRecord>> {
        let row = sqlx::query(
            "SELECT * FROM worktree_merge_conflicts WHERE run_id = ? AND incoming_task_id = ? AND status IN ('resolving', 'escalated', 'failed') ORDER BY +created_at DESC LIMIT 1",
        ).bind(run_id).bind(incoming_task_id).fetch_optional(&self.pool).await.map_err(map_sqlx_err)?;
        row.as_ref().map(row_to_worktree_merge_conflict).transpose()
    }

    pub async fn find_latest_task_agent_id(&self, workspace_id: &str, run_id: &str, task_id: &str) -> LokiroResult<Option<String>> {
        sqlx::query_scalar(
            "SELECT agent_id FROM audit_events WHERE run_id = ? AND task_id = ? AND workspace_id = ? AND agent_id IS NOT NULL AND TRIM(agent_id) != '' ORDER BY seq DESC LIMIT 1",
        ).bind(run_id).bind(task_id).bind(workspace_id).fetch_optional(&self.pool).await.map_err(map_sqlx_err)
    }

    pub async fn list_worktree_merge_conflicts(&self, workspace_id: &str, run_id: Option<&str>) -> LokiroResult<Vec<WorktreeMergeConflictRecord>> {
        let rows = if let Some(rid) = run_id {
            sqlx::query(
                "SELECT * FROM worktree_merge_conflicts WHERE workspace_id = ? AND run_id = ? ORDER BY created_at DESC",
            ).bind(workspace_id).bind(rid).fetch_all(&self.pool).await.map_err(map_sqlx_err)?
        } else { sqlx::query( "SELECT * FROM worktree_merge_conflicts WHERE workspace_id = ? ORDER BY created_at DESC LIMIT ?", ).bind(workspace_id).bind(DEFAULT_WORKTREE_CONFLICTS_LIST_LIMIT as i64).fetch_all(&self.pool).await.map_err(map_sqlx_err)? };
        rows.iter().map(row_to_worktree_merge_conflict).collect()
    }

    pub async fn update_worktree_merge_conflict_status(
        &self, conflict_id: &str, status: WorktreeConflictStatus, rounds_attempted: Option<u32>, resolved_merge_sha: Option<&str>, resolution_summary: Option<&str>, last_error: Option<&str>,
    ) -> LokiroResult<WorktreeMergeConflictRecord> {
        let now_str = fmt_dt(Utc::now());
        let bounded_summary = resolution_summary.map(|s| truncate_repo_text(s, MAX_CONFLICT_RESOLUTION_SUMMARY_BYTES));
        let bounded_error =
            last_error.map(|s| truncate_repo_text(s, MAX_CONFLICT_LAST_ERROR_BYTES));
        let clear_error =
            i64::from(last_error.is_none() && status == WorktreeConflictStatus::Resolved);
        let resolved_at_param = (status == WorktreeConflictStatus::Resolved).then_some(now_str.as_str());

        let row = sqlx::query(
            "UPDATE worktree_merge_conflicts SET status = ?, rounds_attempted = COALESCE(?, rounds_attempted), resolved_merge_sha = COALESCE(?, resolved_merge_sha), resolution_summary = COALESCE(?, resolution_summary), last_error = CASE WHEN ? = 1 THEN NULL ELSE COALESCE(?, last_error) END, updated_at = ?, resolved_at = COALESCE(?, resolved_at) WHERE id = ? RETURNING *",
        ).bind(status.as_str()).bind(rounds_attempted.map(i64::from)).bind(resolved_merge_sha).bind(bounded_summary).bind(clear_error).bind(bounded_error).bind(&now_str).bind(resolved_at_param).bind(conflict_id).fetch_optional(&self.pool).await.map_err(map_sqlx_err)?
        .ok_or_else(|| { LokiroError::NotFound(format!("worktree merge conflict '{conflict_id}'")) })?;
        row_to_worktree_merge_conflict(&row)
    }

    pub async fn reset_interrupted_step_to_ready(&self, workspace_id: &str, run_id: &str, task_id: &str, reason: &str) -> LokiroResult<bool> {
        self.reset_step_to_ready_for_recovery(workspace_id, run_id, task_id, reason, false).await
    }

    pub async fn reset_step_to_ready_for_recovery(&self, workspace_id: &str, run_id: &str, task_id: &str, reason: &str, include_failed: bool) -> LokiroResult<bool> {
        let now_str = fmt_dt(Utc::now());
        in_tx!(self, conn, events, {
            sqlx::query("UPDATE file_leases SET released_at = ? WHERE task_id = ? AND released_at IS NULL").bind(&now_str).bind(task_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            sqlx::query(
                "UPDATE agents SET status = 'idle', current_task_id = NULL, last_heartbeat_at = ? WHERE current_task_id = ?",
            ).bind(&now_str).bind(task_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            let step_sql = if include_failed {
                "UPDATE run_steps SET status = 'ready', agent_id = NULL, started_at = NULL, finished_at = NULL, error_message = ? WHERE run_id = ? AND task_id = ? AND status IN ('claimed', 'running', 'failed', 'cancelled')"
            } else {
                "UPDATE run_steps SET status = 'ready', agent_id = NULL, started_at = NULL, finished_at = NULL, error_message = ? WHERE run_id = ? AND task_id = ? AND status IN ('claimed', 'running')"
            };
            let task_sql = if include_failed {
                "UPDATE tasks SET status = 'ready', kanban_column = 'ready', assigned_agent_id = NULL, version = version + 1, updated_at = ? WHERE id = ? AND workspace_id = ? AND status IN ('claimed', 'running', 'failed', 'cancelled', 'blocked')"
            } else {
                "UPDATE tasks SET status = 'ready', kanban_column = 'ready', assigned_agent_id = NULL, version = version + 1, updated_at = ? WHERE id = ? AND workspace_id = ? AND status IN ('claimed', 'running')"
            };

            let step_upd = sqlx::query(step_sql).bind(reason).bind(run_id).bind(task_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
            let task_upd = sqlx::query(task_sql).bind(&now_str).bind(task_id).bind(workspace_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            let changed = step_upd.rows_affected() > 0 || task_upd.rows_affected() > 0;
            if changed {
                events.push(insert_audit_tx(&mut conn, workspace_id, Some(run_id), Some(task_id), None, "run.step_recovered", "system:recovery", json!({ "status": TaskStatus::Ready, "reason": reason, "include_failed": include_failed })).await?);
            }
            Ok(changed)
        })
    }

    pub async fn expire_orphaned_command_approvals(&self, run_id: &str, reason: &str) -> LokiroResult<usize> {
        let now_str = fmt_dt(Utc::now());
        let res = sqlx::query(
            "UPDATE approvals SET status = 'expired', decided_by = 'system:recovery', decision_note = ?, decided_at = ? WHERE run_id = ? AND kind = 'command_execution' AND status = 'pending'",
        ).bind(reason).bind(&now_str).bind(run_id).execute(&self.pool).await.map_err(map_sqlx_err)?;
        Ok(res.rows_affected() as usize)
    }
}
