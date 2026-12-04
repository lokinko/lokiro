use std::collections::{HashMap, HashSet};

use chrono::Utc;
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;

use lokiro_core::{
    ApprovalKind, ApprovalRequest, ApprovalStatus, ContextPatchProposal, IsolationMode, LokiroError,
    LokiroResult, MasterContextDoc, MasterContextRevision, PatchStatus, RunMode, Workspace, default_workspace_name_from_path, normalize_workspace_root_path, workspace_path_key,
};

use super::rows::{ RowExt, insert_approval_tx, insert_audit_tx, row_to_doc, row_to_proposal, row_to_revision, row_to_workspace, to_json_string };
use super::{Store, WorkspaceSummary, WorkspaceUpdatePatch};
use crate::db::{begin_immediate, commit_tx, fmt_dt, map_sqlx_err, rollback_tx};

fn clean_opt_str(val: Option<&str>) -> Option<String> { val.map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string) }

impl Store {
    // -------------------------------------------------------------------------
    // Workspaces CRUD
    // -------------------------------------------------------------------------

    pub async fn create_workspace(&self, mut ws: Workspace) -> LokiroResult<Workspace> {
        let normalized_root = normalize_workspace_root_path(&ws.root_path);
        if normalized_root.is_empty() { return Err(LokiroError::Validation("workspace root_path must not be empty".to_string())); }
        let target_key = workspace_path_key(&normalized_root);
        ws.root_path = normalized_root;
        ws.antigravity_project_id = clean_opt_str(ws.antigravity_project_id.as_deref());

        in_tx!(self, conn, {
            let existing_rows = sqlx::query("SELECT * FROM workspaces ORDER BY created_at ASC").fetch_all(&mut *conn).await.map_err(map_sqlx_err)?;
            for row in &existing_rows {
                let existing = row_to_workspace(row)?;
                if workspace_path_key(&existing.root_path) == target_key {
                    return Err(LokiroError::Conflict(format!("workspace already exists for root_path '{}' (existing id '{}')", ws.root_path, existing.id)));
                }
            }

            sqlx::query(
                r#"
                INSERT INTO workspaces (id, name, root_path, description, default_isolation, default_run_mode, antigravity_project_id, created_at, updated_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            ).bind(&ws.id).bind(&ws.name).bind(&ws.root_path).bind(&ws.description).bind(ws.default_isolation.as_str()).bind(ws.default_run_mode.as_str()).bind(&ws.antigravity_project_id).bind(fmt_dt(ws.created_at)).bind(fmt_dt(ws.updated_at)).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            Ok(ws)
        })
    }

    pub async fn update_workspace(&self, workspace_id: &str, patch: WorkspaceUpdatePatch) -> LokiroResult<Workspace> {
        in_tx!(self, conn, {
            let existing_row = sqlx::query("SELECT * FROM workspaces WHERE id = ?").bind(workspace_id).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)?
                .ok_or_else(|| LokiroError::NotFound(format!("workspace '{workspace_id}'")))?;
            let mut ws = row_to_workspace(&existing_row)?;

            if let Some(raw_name) = patch.name {
                let trimmed = raw_name.trim();
                if trimmed.is_empty() { return Err(LokiroError::Validation("workspace name must not be empty".to_string())); }
                ws.name = trimmed.to_string();
            }

            if let Some(raw_root) = patch.root_path {
                let normalized_root = normalize_workspace_root_path(&raw_root);
                if normalized_root.is_empty() { return Err(LokiroError::Validation("workspace root_path must not be empty".to_string())); }
                let target_key = workspace_path_key(&normalized_root);
                let all_rows = sqlx::query("SELECT * FROM workspaces WHERE id != ?").bind(workspace_id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?;
                for row in &all_rows {
                    let other = row_to_workspace(row)?;
                    if workspace_path_key(&other.root_path) == target_key {
                        return Err(LokiroError::Conflict(format!("workspace already exists for root_path '{}' (existing id '{}')", normalized_root, other.id)));
                    }
                }
                ws.root_path = normalized_root;
            }

            if let Some(desc_opt) = patch.description { ws.description = clean_opt_str(desc_opt.as_deref()); }
            if let Some(iso) = patch.default_isolation { ws.default_isolation = iso; }
            if let Some(mode) = patch.default_run_mode { ws.default_run_mode = mode; }
            if let Some(pid_opt) = patch.antigravity_project_id { ws.antigravity_project_id = clean_opt_str(pid_opt.as_deref()); }
            ws.updated_at = Utc::now();

            sqlx::query(
                "UPDATE workspaces SET name = ?, root_path = ?, description = ?, default_isolation = ?, default_run_mode = ?, antigravity_project_id = ?, updated_at = ? WHERE id = ?",
            ).bind(&ws.name).bind(&ws.root_path).bind(&ws.description).bind(ws.default_isolation.as_str()).bind(ws.default_run_mode.as_str()).bind(&ws.antigravity_project_id).bind(fmt_dt(ws.updated_at)).bind(&ws.id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            Ok(ws)
        })
    }

    pub async fn set_workspace_antigravity_project_id(&self, workspace_id: &str, antigravity_project_id: Option<&str>) -> LokiroResult<Workspace> {
        self.update_workspace(workspace_id, WorkspaceUpdatePatch { antigravity_project_id: Some(antigravity_project_id.map(ToString::to_string)),..Default::default() }).await
    }

    pub async fn get_workspace(&self, workspace_id: &str) -> LokiroResult<Workspace> {
        let row = sqlx::query("SELECT * FROM workspaces WHERE id = ?").bind(workspace_id).fetch_optional(&self.pool).await.map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("workspace '{workspace_id}'")))?;
        row_to_workspace(&row)
    }

    pub async fn get_workspace_by_root(&self, root_path: &str) -> LokiroResult<Option<Workspace>> {
        let normalized = normalize_workspace_root_path(root_path);
        if normalized.is_empty() { return Ok(None); }

        if let Some(row) = sqlx::query(
            "SELECT * FROM workspaces WHERE root_path = ? OR root_path = ? ORDER BY created_at ASC LIMIT 1",
        ).bind(&normalized).bind(root_path.trim()).fetch_optional(&self.pool).await.map_err(map_sqlx_err)?
        { return Ok(Some(row_to_workspace(&row)?)); }

        let target_key = workspace_path_key(&normalized);
        for row in &sqlx::query("SELECT * FROM workspaces ORDER BY created_at ASC").fetch_all(&self.pool).await.map_err(map_sqlx_err)?
        { let ws = row_to_workspace(row)?; if workspace_path_key(&ws.root_path) == target_key { return Ok(Some(ws)); } }
        Ok(None)
    }

    pub async fn resolve_or_create_workspace_by_path(
        &self, raw_path: &str, name: Option<&str>, description: Option<&str>, default_isolation: Option<IsolationMode>,
    ) -> LokiroResult<(Workspace, bool)> {
        self.resolve_or_create_workspace_by_path_with_mode(raw_path, name, description, default_isolation, None).await
    }

    pub async fn resolve_or_create_workspace_by_path_with_mode(
        &self, raw_path: &str, name: Option<&str>, description: Option<&str>, default_isolation: Option<IsolationMode>, default_run_mode: Option<RunMode>,
    ) -> LokiroResult<(Workspace, bool)> {
        let normalized = normalize_workspace_root_path(raw_path);
        if normalized.is_empty() { return Err(LokiroError::Validation("workspace root_path must not be empty".to_string())); }
        let target_key = workspace_path_key(&normalized);

        in_tx!(self, conn, {
            for row in &sqlx::query("SELECT * FROM workspaces ORDER BY created_at ASC").fetch_all(&mut *conn).await.map_err(map_sqlx_err)?
            { let ws = row_to_workspace(row)?; if workspace_path_key(&ws.root_path) == target_key { return Ok((ws, false)); } }

            let resolved_name =
                clean_opt_str(name).unwrap_or_else(|| default_workspace_name_from_path(&normalized));
            let now = Utc::now();
            let ws = Workspace {
                id: Uuid::new_v4().to_string(), name: resolved_name, root_path: normalized, description: clean_opt_str(description),
                default_isolation: default_isolation.unwrap_or(IsolationMode::GitWorktree), default_run_mode: default_run_mode.unwrap_or_default(),
                antigravity_project_id: None, created_at: now, updated_at: now,
            };

            sqlx::query(
                "INSERT INTO workspaces (id, name, root_path, description, default_isolation, default_run_mode, antigravity_project_id, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            ).bind(&ws.id).bind(&ws.name).bind(&ws.root_path).bind(&ws.description).bind(ws.default_isolation.as_str()).bind(ws.default_run_mode.as_str()).bind(&ws.antigravity_project_id).bind(fmt_dt(ws.created_at)).bind(fmt_dt(ws.updated_at)).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            Ok((ws, true))
        })
    }

    pub async fn consolidate_duplicate_path_workspaces(&self) -> LokiroResult<usize> {
        in_tx!(self, conn, {
            let rows = sqlx::query("SELECT * FROM workspaces ORDER BY created_at ASC, id ASC").fetch_all(&mut *conn).await.map_err(map_sqlx_err)?;

            let mut groups: HashMap<String, Vec<Workspace>> = HashMap::new();
            let mut key_order = Vec::new();
            for row in &rows {
                let ws = row_to_workspace(row)?;
                let key = workspace_path_key(&ws.root_path);
                if !groups.contains_key(&key) { key_order.push(key.clone()); }
                groups.entry(key).or_default().push(ws);
            }

            let mut consolidated_count = 0usize;
            let now_str = fmt_dt(Utc::now());

            for key in key_order {
                let Some(group) = groups.get(&key) else { continue; };
                if group.len() <= 1 { continue; }

                let primary = &group[0];
                let normalized_primary_root = normalize_workspace_root_path(&primary.root_path);
                let mut preserved_project_id =
                    clean_opt_str(primary.antigravity_project_id.as_deref());

                for dup in &group[1..] {
                    if preserved_project_id.is_none() { preserved_project_id = clean_opt_str(dup.antigravity_project_id.as_deref()); }

                    let mut used_slugs: HashSet<String> = sqlx::query_scalar(
                        "SELECT slug FROM master_context_docs WHERE workspace_id = ?",
                    ).bind(&primary.id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?.into_iter().collect();

                    let short_dup: String = dup.id.chars().take(8).collect();
                    for doc_row in sqlx::query(
                        "SELECT id, slug FROM master_context_docs WHERE workspace_id = ?",
                    ).bind(&dup.id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?
                    {
                        let doc_id = doc_row.s("id");
                        let slug = doc_row.s("slug");
                        let next_slug = if used_slugs.contains(&slug) {
                            let mut candidate = format!("{slug}-{short_dup}");
                            let mut idx = 2usize;
                            while used_slugs.contains(&candidate) { candidate = format!("{slug}-{short_dup}-{idx}"); idx += 1; }
                            candidate
                        } else { slug };
                        used_slugs.insert(next_slug.clone());
                        sqlx::query("UPDATE master_context_docs SET workspace_id = ?, slug = ? WHERE id = ?").bind(&primary.id).bind(&next_slug).bind(&doc_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                    }

                    for table in [
                        "master_context_revisions", "context_patch_proposals", "tasks", "workflow_runs", "agents", "file_leases", "discussion_messages", "approvals",
                        "audit_events", "connector_profiles", "llm_usage_records", "run_runtime_state", "runtime_jobs", "worktree_merge_conflicts",
                    ] {
                        let sql = format!("UPDATE {table} SET workspace_id = ? WHERE workspace_id = ?");
                        sqlx::query(&sql).bind(&primary.id).bind(&dup.id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                    }

                    sqlx::query("UPDATE OR IGNORE task_edges SET workspace_id = ? WHERE workspace_id = ?").bind(&primary.id).bind(&dup.id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                    sqlx::query("DELETE FROM task_edges WHERE workspace_id = ?").bind(&dup.id).execute(&mut *conn).await.map_err(map_sqlx_err)?;

                    for ch_row in sqlx::query(
                        "SELECT id, run_id, name FROM discussion_channels WHERE workspace_id = ?",
                    ).bind(&dup.id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?
                    {
                        let ch_id = ch_row.s("id");
                        let ch_run_id = ch_row.os("run_id");
                        let ch_name = ch_row.s("name");
                        let conflict_id: Option<String> = if let Some(ref rid) = ch_run_id {
                            sqlx::query_scalar(
                                "SELECT id FROM discussion_channels WHERE workspace_id = ? AND run_id = ? AND name = ? LIMIT 1",
                            ).bind(&primary.id).bind(rid).bind(&ch_name).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)?
                        } else { None };

                        if let Some(target_ch_id) = conflict_id {
                            sqlx::query(
                                "UPDATE discussion_messages SET channel_id = ?, workspace_id = ? WHERE channel_id = ?",
                            ).bind(&target_ch_id).bind(&primary.id).bind(&ch_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                            sqlx::query(
                                "UPDATE worktree_merge_conflicts SET conflict_channel_id = ? WHERE conflict_channel_id = ?",
                            ).bind(&target_ch_id).bind(&ch_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                            sqlx::query("DELETE FROM discussion_channels WHERE id = ?").bind(&ch_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                        } else {
                            sqlx::query("UPDATE discussion_channels SET workspace_id = ? WHERE id = ?").bind(&primary.id).bind(&ch_id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                        }
                    }

                    let dup_ws_scope = format!("ws:{}", dup.id);
                    let primary_ws_scope = format!("ws:{}", primary.id);
                    sqlx::query("UPDATE OR IGNORE shared_sessions SET scope_key = ? WHERE scope_key = ?").bind(&primary_ws_scope).bind(&dup_ws_scope).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                    sqlx::query("DELETE FROM shared_sessions WHERE scope_key = ?").bind(&dup_ws_scope).execute(&mut *conn).await.map_err(map_sqlx_err)?;

                    let dup_prefix = format!("ws:{}:", dup.id);
                    let primary_prefix = format!("ws:{}:", primary.id);
                    for prow in sqlx::query(
                        "SELECT scope_key, parent_task_id FROM shared_sessions WHERE scope_key LIKE ?",
                    ).bind(format!("{dup_prefix}%")).fetch_all(&mut *conn).await.map_err(map_sqlx_err)?
                    {
                        let old_scope = prow.s("scope_key");
                        let ptid = prow.s("parent_task_id");
                        if let Some(suffix) = old_scope.strip_prefix(&dup_prefix) {
                            let new_scope = format!("{primary_prefix}{suffix}");
                            sqlx::query(
                                "UPDATE OR IGNORE shared_sessions SET scope_key = ? WHERE scope_key = ? AND parent_task_id = ?",
                            ).bind(&new_scope).bind(&old_scope).bind(&ptid).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                            sqlx::query(
                                "DELETE FROM shared_sessions WHERE scope_key = ? AND parent_task_id = ?",
                            ).bind(&old_scope).bind(&ptid).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                        }
                    }

                    sqlx::query("DELETE FROM workspaces WHERE id = ?").bind(&dup.id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                    consolidated_count += 1;
                }

                if primary.root_path != normalized_primary_root
                    || primary.antigravity_project_id != preserved_project_id
                {
                    sqlx::query(
                        "UPDATE workspaces SET root_path = ?, antigravity_project_id = ?, updated_at = ? WHERE id = ?",
                    ).bind(&normalized_primary_root).bind(&preserved_project_id).bind(&now_str).bind(&primary.id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                }
            }

            Ok(consolidated_count)
        })
    }

    pub async fn list_workspaces(&self) -> LokiroResult<Vec<Workspace>> {
        let rows = sqlx::query("SELECT * FROM workspaces ORDER BY created_at ASC").fetch_all(&self.pool).await.map_err(map_sqlx_err)?;
        rows.iter().map(row_to_workspace).collect()
    }

    pub async fn list_workspace_summaries(&self) -> LokiroResult<Vec<WorkspaceSummary>> {
        let rows = sqlx::query(
            r#"
            SELECT
                w.id AS workspace_id,
                COALESCE(t.total_tasks, 0) AS total_tasks,
                COALESCE(t.running_tasks, 0) AS running_tasks,
                COALESCE(t.in_review_tasks, 0) AS in_review_tasks,
                COALESCE(t.done_tasks, 0) AS done_tasks,
                COALESCE(r.active_runs, 0) AS active_runs,
                COALESCE(a.pending_approvals, 0) AS pending_approvals
            FROM workspaces w
            LEFT JOIN (
                SELECT
                    workspace_id,
                    COUNT(*) AS total_tasks,
                    SUM(CASE WHEN status IN ('running', 'claimed') THEN 1 ELSE 0 END) AS running_tasks,
                    SUM(CASE WHEN status = 'in_review' THEN 1 ELSE 0 END) AS in_review_tasks,
                    SUM(CASE WHEN status = 'done' THEN 1 ELSE 0 END) AS done_tasks
                FROM tasks
                GROUP BY workspace_id
            ) t ON t.workspace_id = w.id
            LEFT JOIN (
                SELECT
                    workspace_id,
                    COUNT(*) AS active_runs
                FROM workflow_runs
                WHERE status IN ('running', 'waiting_approval')
                GROUP BY workspace_id
            ) r ON r.workspace_id = w.id
            LEFT JOIN (
                SELECT
                    workspace_id,
                    COUNT(*) AS pending_approvals
                FROM approvals
                WHERE status = 'pending'
                GROUP BY workspace_id
            ) a ON a.workspace_id = w.id
            ORDER BY w.created_at ASC
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;

        let now = Utc::now();
        Ok(rows
            .into_iter()
            .map(|row| WorkspaceSummary {
                workspace_id: row.s("workspace_id"),
                total_tasks: row.get::<i64, _>("total_tasks").max(0) as u64,
                running_tasks: row.get::<i64, _>("running_tasks").max(0) as u64,
                in_review_tasks: row.get::<i64, _>("in_review_tasks").max(0) as u64,
                done_tasks: row.get::<i64, _>("done_tasks").max(0) as u64,
                active_runs: row.get::<i64, _>("active_runs").max(0) as u64,
                pending_approvals: row.get::<i64, _>("pending_approvals").max(0) as u64,
                updated_at: now,
            })
            .collect())
    }

    pub async fn delete_workspace(&self, workspace_id: &str) -> LokiroResult<()> {
        let res = sqlx::query("DELETE FROM workspaces WHERE id = ?").bind(workspace_id).execute(&self.pool).await.map_err(map_sqlx_err)?;
        if res.rows_affected() == 0 { return Err(LokiroError::NotFound(format!("workspace '{workspace_id}'"))); }
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Master Context Docs, Revisions & Patch Proposals
    // -------------------------------------------------------------------------

    pub async fn create_context_doc(&self, doc: MasterContextDoc, summary: &str) -> LokiroResult<MasterContextDoc> {
        in_tx!(self, conn, events, {
            sqlx::query(
                r#"
                INSERT INTO master_context_docs
                    (id, workspace_id, slug, title, content, version, pinned, tags_json, updated_by, created_at, updated_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            ).bind(&doc.id).bind(&doc.workspace_id).bind(&doc.slug).bind(&doc.title).bind(&doc.content).bind(doc.version).bind(i64::from(doc.pinned)).bind(to_json_string(&doc.tags)?).bind(&doc.updated_by).bind(fmt_dt(doc.created_at)).bind(fmt_dt(doc.updated_at)).execute(&mut *conn)
            .await.map_err(map_sqlx_err)?;

            let rev_id = Uuid::new_v4().to_string();
            sqlx::query(
                "INSERT INTO master_context_revisions (id, doc_id, workspace_id, version, content, summary, author, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            ).bind(&rev_id).bind(&doc.id).bind(&doc.workspace_id).bind(doc.version).bind(&doc.content).bind(summary).bind(&doc.updated_by).bind(fmt_dt(doc.created_at)).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            events.push(insert_audit_tx( &mut conn, &doc.workspace_id, None, None, None, "context.doc_updated", &doc.updated_by, json!({ "doc_id": doc.id, "slug": doc.slug, "version": doc.version }), ).await?);
            Ok(doc)
        })
    }

    pub async fn get_context_doc(&self, doc_id: &str) -> LokiroResult<MasterContextDoc> {
        let row = sqlx::query("SELECT * FROM master_context_docs WHERE id = ?").bind(doc_id).fetch_optional(&self.pool).await.map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("context doc '{doc_id}'")))?;
        row_to_doc(&row)
    }

    pub async fn get_context_doc_by_slug(&self, workspace_id: &str, slug: &str) -> LokiroResult<MasterContextDoc> {
        let row = sqlx::query("SELECT * FROM master_context_docs WHERE workspace_id = ? AND slug = ?").bind(workspace_id).bind(slug).fetch_optional(&self.pool).await.map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("context doc slug '{slug}'")))?;
        row_to_doc(&row)
    }

    pub async fn list_context_docs(&self, workspace_id: &str) -> LokiroResult<Vec<MasterContextDoc>> {
        let rows = sqlx::query(
            "SELECT * FROM master_context_docs WHERE workspace_id = ? ORDER BY pinned DESC, slug ASC",
        ).bind(workspace_id).fetch_all(&self.pool).await.map_err(map_sqlx_err)?;
        rows.iter().map(row_to_doc).collect()
    }

    pub async fn update_context_doc_metadata(&self, doc_id: &str, title: Option<&str>, pinned: Option<bool>, tags: Option<Vec<String>>) -> LokiroResult<MasterContextDoc> {
        let mut doc = self.get_context_doc(doc_id).await?;
        if let Some(t) = title { doc.title = t.to_string(); }
        if let Some(p) = pinned { doc.pinned = p; }
        if let Some(tg) = tags { doc.tags = tg; }
        doc.updated_at = Utc::now();

        sqlx::query(
            "UPDATE master_context_docs SET title = ?, pinned = ?, tags_json = ?, updated_at = ? WHERE id = ?",
        ).bind(&doc.title).bind(i64::from(doc.pinned)).bind(to_json_string(&doc.tags)?).bind(fmt_dt(doc.updated_at)).bind(&doc.id).execute(&self.pool).await.map_err(map_sqlx_err)?;

        Ok(doc)
    }

    pub async fn list_context_revisions(&self, doc_id: &str) -> LokiroResult<Vec<MasterContextRevision>> {
        let rows = sqlx::query("SELECT * FROM master_context_revisions WHERE doc_id = ? ORDER BY version DESC").bind(doc_id).fetch_all(&self.pool).await.map_err(map_sqlx_err)?;
        rows.iter().map(row_to_revision).collect()
    }

    pub async fn get_context_revision(&self, doc_id: &str, version: i64) -> LokiroResult<MasterContextRevision> {
        let row = sqlx::query("SELECT * FROM master_context_revisions WHERE doc_id = ? AND version = ?").bind(doc_id).bind(version).fetch_optional(&self.pool).await.map_err(map_sqlx_err)?
        .ok_or_else(|| LokiroError::NotFound(format!("context revision '{doc_id}' v{version}")))?;
        row_to_revision(&row)
    }

    pub async fn apply_context_revision(
        &self, doc_id: &str, base_version: i64, new_content: &str, summary: &str, author: &str, proposal_id: Option<&str>,
    ) -> LokiroResult<(MasterContextDoc, MasterContextRevision)> {
        let now = Utc::now();
        let mut conn = begin_immediate(&self.pool).await?;

        let Some(existing_row) = sqlx::query("SELECT * FROM master_context_docs WHERE id = ?").bind(doc_id).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)?
        else { rollback_tx(conn).await; return Err(LokiroError::NotFound(format!("context doc '{doc_id}'"))); };
        let existing_doc = row_to_doc(&existing_row)?;

        let update_res = sqlx::query(
            "UPDATE master_context_docs SET content = ?, version = version + 1, updated_by = ?, updated_at = ? WHERE id = ? AND version = ?",
        ).bind(new_content).bind(author).bind(fmt_dt(now)).bind(doc_id).bind(base_version).execute(&mut *conn).await.map_err(map_sqlx_err)?;

        if update_res.rows_affected() == 0 {
            if let Some(pid) = proposal_id {
                let _ = sqlx::query(
                    "UPDATE context_patch_proposals SET status = 'superseded', reviewed_by = ?, review_comment = ?, reviewed_at = ? WHERE id = ? AND status = 'pending'",
                ).bind(author).bind(format!(
                    "superseded: expected base_version {base_version}, current version {}",
                    existing_doc.version
                )).bind(fmt_dt(now)).bind(pid).execute(&mut *conn).await;
                let _ = commit_tx(conn).await;
            } else { rollback_tx(conn).await; }
            return Err(LokiroError::Conflict(format!("context doc '{doc_id}' version mismatch: expected {base_version}, current {}", existing_doc.version)));
        }

        let res: LokiroResult<(MasterContextDoc, MasterContextRevision, lokiro_core::AuditEvent)> =
            async {
                let new_version = base_version + 1;
                let rev = MasterContextRevision {
                    id: Uuid::new_v4().to_string(), doc_id: doc_id.to_string(), workspace_id: existing_doc.workspace_id.clone(), version: new_version,
                    content: new_content.to_string(), summary: summary.to_string(), author: author.to_string(), created_at: now,
                };
                sqlx::query(
                    "INSERT INTO master_context_revisions (id, doc_id, workspace_id, version, content, summary, author, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                ).bind(&rev.id).bind(&rev.doc_id).bind(&rev.workspace_id).bind(rev.version).bind(&rev.content).bind(&rev.summary).bind(&rev.author).bind(fmt_dt(rev.created_at)).execute(&mut *conn).await.map_err(map_sqlx_err)?;

                if let Some(pid) = proposal_id {
                    sqlx::query(
                        "UPDATE context_patch_proposals SET status = 'applied', reviewed_by = ?, reviewed_at = ? WHERE id = ?",
                    ).bind(author).bind(fmt_dt(now)).bind(pid).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                }

                let updated_row = sqlx::query("SELECT * FROM master_context_docs WHERE id = ?").bind(doc_id).fetch_one(&mut *conn).await.map_err(map_sqlx_err)?;
                let updated_doc = row_to_doc(&updated_row)?;
                let ev = insert_audit_tx(&mut conn, &updated_doc.workspace_id, None, None, None, "context.doc_updated", author, json!({ "doc_id": doc_id, "slug": updated_doc.slug, "version": new_version, "proposal_id": proposal_id })).await?;
                Ok((updated_doc, rev, ev))
            }.await;

        match res {
            Ok((doc, rev, ev)) => { commit_tx(conn).await?; self.broadcast_events(vec![ev]); Ok((doc, rev)) }
            Err(e) => { rollback_tx(conn).await; Err(e) }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn propose_context_patch(
        &self, workspace_id: &str, doc_id: &str, base_version: i64, proposed_content: &str, diff_summary: &str, rationale: &str, proposer_agent_id: Option<&str>, task_id: Option<&str>,
    ) -> LokiroResult<(ContextPatchProposal, ApprovalRequest)> {
        let now = Utc::now();
        in_tx!(self, conn, events, {
            let doc_row = sqlx::query("SELECT * FROM master_context_docs WHERE id = ? AND workspace_id = ?").bind(doc_id).bind(workspace_id).fetch_optional(&mut *conn).await.map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("context doc '{doc_id}'")))?;
            let doc = row_to_doc(&doc_row)?;

            if doc.version != base_version {
                return Err(LokiroError::Conflict(format!("context doc '{doc_id}' version mismatch: expected {base_version}, current {}", doc.version)));
            }

            let proposal = ContextPatchProposal {
                id: Uuid::new_v4().to_string(), workspace_id: workspace_id.to_string(), doc_id: doc_id.to_string(), base_version, proposed_content: proposed_content.to_string(), diff_summary: diff_summary.to_string(), rationale: rationale.to_string(),
                proposer_agent_id: proposer_agent_id.map(ToOwned::to_owned), task_id: task_id.map(ToOwned::to_owned), status: PatchStatus::Pending, reviewed_by: None, review_comment: None, created_at: now, reviewed_at: None,
            };

            sqlx::query(
                r#"
                INSERT INTO context_patch_proposals
                    (id, workspace_id, doc_id, base_version, proposed_content, diff_summary, rationale,
                     proposer_agent_id, task_id, status, reviewed_by, review_comment, created_at, reviewed_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, NULL, ?, NULL)
                "#,
            ).bind(&proposal.id).bind(&proposal.workspace_id).bind(&proposal.doc_id).bind(proposal.base_version).bind(&proposal.proposed_content).bind(&proposal.diff_summary).bind(&proposal.rationale).bind(&proposal.proposer_agent_id).bind(&proposal.task_id).bind(proposal.status.as_str()).bind(fmt_dt(proposal.created_at)).execute(&mut *conn).await.map_err(map_sqlx_err)?;

            let approval = ApprovalRequest {
                id: Uuid::new_v4().to_string(), workspace_id: workspace_id.to_string(), run_id: None, task_id: task_id.map(ToOwned::to_owned),
                agent_id: proposer_agent_id.map(ToOwned::to_owned), kind: ApprovalKind::ContextPatch, title: format!("Context patch for '{}' (v{base_version})", doc.slug), description: rationale.to_string(),
                payload: json!({ "proposal_id": proposal.id, "doc_id": doc_id, "slug": doc.slug, "base_version": base_version, "diff_summary": diff_summary }),
                status: ApprovalStatus::Pending, decided_by: None, decision_note: None, created_at: now, decided_at: None,
            };

            insert_approval_tx(&mut conn, &approval).await?;

            let actor = proposer_agent_id.map(|a| format!("agent:{a}")).unwrap_or_else(|| "system".to_string());
            events.push(
                insert_audit_tx(&mut conn, workspace_id, None, task_id, proposer_agent_id, "context.patch_proposed", &actor, json!({ "proposal_id": proposal.id, "doc_id": doc_id, "base_version": base_version, "approval_id": approval.id })).await?,
            );

            Ok((proposal, approval))
        })
    }

    pub async fn get_context_proposal(&self, proposal_id: &str) -> LokiroResult<ContextPatchProposal> {
        let row = sqlx::query("SELECT * FROM context_patch_proposals WHERE id = ?").bind(proposal_id).fetch_optional(&self.pool).await.map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("context proposal '{proposal_id}'")))?;
        row_to_proposal(&row)
    }

    pub async fn list_context_proposals(&self, workspace_id: &str, status: Option<PatchStatus>) -> LokiroResult<Vec<ContextPatchProposal>> {
        let rows = if let Some(st) = status {
            sqlx::query(
                "SELECT * FROM context_patch_proposals WHERE workspace_id = ? AND status = ? ORDER BY created_at DESC",
            ).bind(workspace_id).bind(st.as_str()).fetch_all(&self.pool).await.map_err(map_sqlx_err)?
        } else { sqlx::query("SELECT * FROM context_patch_proposals WHERE workspace_id = ? ORDER BY created_at DESC").bind(workspace_id).fetch_all(&self.pool).await.map_err(map_sqlx_err)? };
        rows.iter().map(row_to_proposal).collect()
    }

    pub async fn resolve_context_patch(&self, proposal_id: &str, approve: bool, reviewed_by: &str, review_comment: Option<&str>) -> LokiroResult<ContextPatchProposal> {
        let proposal = self.get_context_proposal(proposal_id).await?;
        if proposal.status != PatchStatus::Pending {
            return Err(LokiroError::Conflict(format!("context proposal '{proposal_id}' is already {:?}", proposal.status)));
        }

        let now = Utc::now();
        if approve {
            self.apply_context_revision(&proposal.doc_id, proposal.base_version, &proposal.proposed_content, &proposal.diff_summary, reviewed_by, Some(proposal_id)).await?;
            sqlx::query("UPDATE context_patch_proposals SET review_comment = ? WHERE id = ?").bind(review_comment).bind(proposal_id).execute(&self.pool).await.map_err(map_sqlx_err)?;
        } else {
            sqlx::query(
                "UPDATE context_patch_proposals SET status = 'rejected', reviewed_by = ?, review_comment = ?, reviewed_at = ? WHERE id = ? AND status = 'pending'",
            ).bind(reviewed_by).bind(review_comment).bind(fmt_dt(now)).bind(proposal_id).execute(&self.pool).await.map_err(map_sqlx_err)?;
        }

        self.append_audit_event(
            &proposal.workspace_id, None, proposal.task_id.as_deref(), proposal.proposer_agent_id.as_deref(), "context.patch_resolved", reviewed_by, json!({ "proposal_id": proposal_id, "approved": approve, "resolved_at": approve.then(|| fmt_dt(now)) }),
        ).await?;

        self.get_context_proposal(proposal_id).await
    }
}
