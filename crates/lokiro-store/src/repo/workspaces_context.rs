use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use serde_json::json;
use sqlx::{SqliteConnection, SqliteExecutor};
use uuid::Uuid;

use lokiro_core::{
    ApprovalKind, ApprovalRequest, ApprovalStatus, ContextPatchProposal, ExecutionMode, IsolationMode,
    LokiroError, LokiroResult, MasterContextDoc, MasterContextRevision, PatchStatus, RunMode, Workspace,
    default_workspace_name_from_path, normalize_workspace_root_path, workspace_path_key,
};

use super::rows::*;
use super::{Store, WorkspaceSummary, WorkspaceUpdatePatch};
use crate::db::{fmt_dt, map_sqlx_err};

fn normalize_required_root(raw: &str) -> LokiroResult<(String, String)> {
    let norm = normalize_workspace_root_path(raw);
    if norm.is_empty() { return Err(LokiroError::Validation("workspace root_path must not be empty".to_string())); }
    let key = workspace_path_key(&norm);
    Ok((norm, key))
}

fn version_mismatch(doc_id: &str, expected: i64, current: i64) -> LokiroError { LokiroError::Conflict(format!("context doc '{doc_id}' version mismatch: expected {expected}, current {current}")) }

async fn find_workspace_by_key<'e, E: SqliteExecutor<'e>>(exec: E, key: &str, exclude_id: Option<&str>) -> LokiroResult<Option<Workspace>> {
    Ok(list_where_opt(exec, "SELECT * FROM workspaces", " WHERE id != ?", exclude_id, " ORDER BY created_at ASC", &[], row_to_workspace).await?.into_iter().find(|ws| workspace_path_key(&ws.root_path) == key))
}

async fn ensure_unique_root_tx(conn: &mut SqliteConnection, root: &str, key: &str, exclude_id: Option<&str>) -> LokiroResult<()> {
    if let Some(other) = find_workspace_by_key(conn, key, exclude_id).await? { return Err(LokiroError::Conflict(format!("workspace already exists for root_path '{root}' (existing id '{}')", other.id))); }
    Ok(())
}

async fn insert_workspace_tx(conn: &mut SqliteConnection, ws: &Workspace) -> LokiroResult<()> {
    sqlx::query("INSERT INTO workspaces (id, name, root_path, description, default_isolation, default_run_mode, default_execution_mode, antigravity_project_id, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
        .bind(&ws.id).bind(&ws.name).bind(&ws.root_path).bind(&ws.description).bind(ws.default_isolation.as_str()).bind(ws.default_run_mode.as_str()).bind(ws.default_execution_mode.as_str())
        .bind(&ws.antigravity_project_id).bind(fmt_dt(ws.created_at)).bind(fmt_dt(ws.updated_at)).execute(conn).await.map_err(map_sqlx_err)?;
    Ok(())
}

async fn migrate_or_drop_tx(conn: &mut SqliteConnection, table: &str, col: &str, new_val: &str, old_val: &str, extra: Option<(&str, &str)>) -> LokiroResult<()> {
    let (w, upd, del) = match extra {
        Some((c, v)) => (format!("{col} = ? AND {c} = ?"), vec![new_val, old_val, v], vec![old_val, v]),
        None => (format!("{col} = ?"), vec![new_val, old_val], vec![old_val]),
    };
    exec_strs(&mut *conn, &format!("UPDATE OR IGNORE {table} SET {col} = ? WHERE {w}"), &upd).await?;
    exec_strs(conn, &format!("DELETE FROM {table} WHERE {w}"), &del).await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn record_revision_tx(conn: &mut SqliteConnection, doc_id: &str, workspace_id: &str, version: i64, content: &str, summary: &str, author: &str, created_at: DateTime<Utc>) -> LokiroResult<MasterContextRevision> {
    let rev = MasterContextRevision { id: Uuid::new_v4().to_string(), doc_id: doc_id.to_string(), workspace_id: workspace_id.to_string(), version, content: content.to_string(), summary: summary.to_string(), author: author.to_string(), created_at };
    sqlx::query("INSERT INTO master_context_revisions (id, doc_id, workspace_id, version, content, summary, author, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)")
        .bind(&rev.id).bind(&rev.doc_id).bind(&rev.workspace_id).bind(rev.version).bind(&rev.content).bind(&rev.summary).bind(&rev.author).bind(fmt_dt(rev.created_at)).execute(conn).await.map_err(map_sqlx_err)?;
    Ok(rev)
}

impl Store {
    // --- Workspaces CRUD ---

    pub async fn create_workspace(&self, mut ws: Workspace) -> LokiroResult<Workspace> {
        let (root, key) = normalize_required_root(&ws.root_path)?;
        (ws.root_path, ws.antigravity_project_id) = (root, clean_opt_str(ws.antigravity_project_id.as_deref()));
        in_tx!(self, conn, { ensure_unique_root_tx(&mut conn, &ws.root_path, &key, None).await?; insert_workspace_tx(&mut conn, &ws).await?; Ok(ws) })
    }

    pub async fn update_workspace(&self, workspace_id: &str, patch: WorkspaceUpdatePatch) -> LokiroResult<Workspace> {
        in_tx!(self, conn, {
            let mut ws = fetch_one_by(&mut *conn, "workspaces", "id", workspace_id, "workspace", row_to_workspace).await?;
            if let Some(raw_name) = patch.name {
                let trimmed = raw_name.trim();
                if trimmed.is_empty() { return Err(LokiroError::Validation("workspace name must not be empty".to_string())); }
                ws.name = trimmed.to_string();
            }
            if let Some(raw_root) = patch.root_path {
                let (norm, key) = normalize_required_root(&raw_root)?;
                ensure_unique_root_tx(&mut conn, &norm, &key, Some(workspace_id)).await?;
                ws.root_path = norm;
            }
            if let Some(v) = patch.description { ws.description = clean_opt_str(v.as_deref()); }
            if let Some(v) = patch.default_isolation { ws.default_isolation = v; }
            if let Some(v) = patch.default_run_mode { ws.default_run_mode = v; }
            if let Some(v) = patch.default_execution_mode { ws.default_execution_mode = v; }
            if let Some(v) = patch.antigravity_project_id { ws.antigravity_project_id = clean_opt_str(v.as_deref()); }
            ws.updated_at = Utc::now();
            sqlx::query("UPDATE workspaces SET name = ?, root_path = ?, description = ?, default_isolation = ?, default_run_mode = ?, default_execution_mode = ?, antigravity_project_id = ?, updated_at = ? WHERE id = ?")
                .bind(&ws.name).bind(&ws.root_path).bind(&ws.description).bind(ws.default_isolation.as_str()).bind(ws.default_run_mode.as_str()).bind(ws.default_execution_mode.as_str())
                .bind(&ws.antigravity_project_id).bind(fmt_dt(ws.updated_at)).bind(&ws.id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
            Ok(ws)
        })
    }

    pub async fn set_workspace_antigravity_project_id(&self, workspace_id: &str, antigravity_project_id: Option<&str>) -> LokiroResult<Workspace> { self.update_workspace(workspace_id, WorkspaceUpdatePatch { antigravity_project_id: Some(antigravity_project_id.map(ToString::to_string)), ..Default::default() }).await }
    pub async fn get_workspace(&self, workspace_id: &str) -> LokiroResult<Workspace> { fetch_one_by(&self.pool, "workspaces", "id", workspace_id, "workspace", row_to_workspace).await }
    pub async fn list_workspaces(&self) -> LokiroResult<Vec<Workspace>> { list_mapped(&self.pool, "SELECT * FROM workspaces ORDER BY created_at ASC", &[], row_to_workspace).await }
    pub async fn resolve_or_create_workspace_by_path(&self, raw_path: &str, name: Option<&str>, description: Option<&str>, default_isolation: Option<IsolationMode>) -> LokiroResult<(Workspace, bool)> { self.resolve_or_create_workspace_by_path_with_mode(raw_path, name, description, default_isolation, None).await }

    pub async fn get_workspace_by_root(&self, root_path: &str) -> LokiroResult<Option<Workspace>> {
        let normalized = normalize_workspace_root_path(root_path);
        if normalized.is_empty() { return Ok(None); }
        if let Some(ws) = fetch_opt_mapped(&self.pool, "SELECT * FROM workspaces WHERE root_path = ? OR root_path = ? ORDER BY created_at ASC LIMIT 1", &[&normalized, root_path.trim()], row_to_workspace).await? { return Ok(Some(ws)); }
        find_workspace_by_key(&self.pool, &workspace_path_key(&normalized), None).await
    }

    pub async fn resolve_or_create_workspace_by_path_with_mode(&self, raw_path: &str, name: Option<&str>, description: Option<&str>, default_isolation: Option<IsolationMode>, default_run_mode: Option<RunMode>) -> LokiroResult<(Workspace, bool)> {
        self.resolve_or_create_workspace_by_path_with_modes(raw_path, name, description, default_isolation, default_run_mode, None).await
    }

    pub async fn resolve_or_create_workspace_by_path_with_modes(&self, raw_path: &str, name: Option<&str>, description: Option<&str>, default_isolation: Option<IsolationMode>, default_run_mode: Option<RunMode>, default_execution_mode: Option<ExecutionMode>) -> LokiroResult<(Workspace, bool)> {
        let (normalized, key) = normalize_required_root(raw_path)?;
        in_tx!(self, conn, {
            if let Some(existing) = find_workspace_by_key(&mut *conn, &key, None).await? { return Ok((existing, false)); }
            let now = Utc::now();
            let ws = Workspace {
                id: Uuid::new_v4().to_string(), name: clean_opt_str(name).unwrap_or_else(|| default_workspace_name_from_path(&normalized)),
                root_path: normalized, description: clean_opt_str(description), default_isolation: default_isolation.unwrap_or(IsolationMode::GitWorktree),
                default_run_mode: default_run_mode.unwrap_or_default(), default_execution_mode: default_execution_mode.unwrap_or_default(),
                antigravity_project_id: None, created_at: now, updated_at: now,
            };
            insert_workspace_tx(&mut conn, &ws).await?;
            Ok((ws, true))
        })
    }

    pub async fn consolidate_duplicate_path_workspaces(&self) -> LokiroResult<usize> {
        const REASSIGN_TABLES: &[&str] = &[
            "master_context_revisions", "context_patch_proposals", "tasks", "workflow_runs", "agents", "file_leases", "discussion_messages",
            "approvals", "audit_events", "connector_profiles", "llm_usage_records", "run_runtime_state", "runtime_jobs", "worktree_merge_conflicts",
            "todo_items",
        ];
        in_tx!(self, conn, {
            let (mut groups, mut key_idx): (Vec<Vec<Workspace>>, HashMap<String, usize>) = (Vec::new(), HashMap::new());
            for ws in list_mapped(&mut *conn, "SELECT * FROM workspaces ORDER BY created_at ASC, id ASC", &[], row_to_workspace).await? {
                let idx = *key_idx.entry(workspace_path_key(&ws.root_path)).or_insert_with(|| { groups.push(Vec::new()); groups.len() - 1 });
                groups[idx].push(ws);
            }
            let (mut count, now_str) = (0usize, fmt_dt(Utc::now()));
            for group in groups.into_iter().filter(|g| g.len() > 1) {
                let (primary, norm_root) = (&group[0], normalize_workspace_root_path(&group[0].root_path));
                let mut preserved_pid = clean_opt_str(primary.antigravity_project_id.as_deref());
                let mut used_slugs: HashSet<String> = scalar_strs(&mut *conn, "SELECT slug FROM master_context_docs WHERE workspace_id = ?", &[&primary.id]).await?.into_iter().collect();

                for dup in &group[1..] {
                    if preserved_pid.is_none() { preserved_pid = clean_opt_str(dup.antigravity_project_id.as_deref()); }
                    let short_dup: String = dup.id.chars().take(8).collect();
                    for (doc_id, slug) in sqlx::query_as::<_, (String, String)>("SELECT id, slug FROM master_context_docs WHERE workspace_id = ?").bind(&dup.id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)? {
                        let next_slug = if used_slugs.contains(&slug) {
                            let (mut c, mut i) = (format!("{slug}-{short_dup}"), 2usize);
                            while used_slugs.contains(&c) { c = format!("{slug}-{short_dup}-{i}"); i += 1; }
                            c
                        } else { slug };
                        used_slugs.insert(next_slug.clone());
                        exec_strs(&mut *conn, "UPDATE master_context_docs SET workspace_id = ?, slug = ? WHERE id = ?", &[&primary.id, &next_slug, &doc_id]).await?;
                    }
                    for table in REASSIGN_TABLES { exec_strs(&mut *conn, &format!("UPDATE {table} SET workspace_id = ? WHERE workspace_id = ?"), &[&primary.id, &dup.id]).await?; }
                    migrate_or_drop_tx(&mut conn, "task_edges", "workspace_id", &primary.id, &dup.id, None).await?;

                    for (ch_id, ch_run_id, ch_name) in sqlx::query_as::<_, (String, Option<String>, String)>("SELECT id, run_id, name FROM discussion_channels WHERE workspace_id = ?").bind(&dup.id).fetch_all(&mut *conn).await.map_err(map_sqlx_err)? {
                        let conflict = match ch_run_id.as_deref() {
                            Some(rid) => scalar_opt_str(&mut *conn, "SELECT id FROM discussion_channels WHERE workspace_id = ? AND run_id = ? AND name = ? LIMIT 1", &[&primary.id, rid, &ch_name]).await?,
                            None => None,
                        };
                        if let Some(tid) = conflict {
                            exec_strs(&mut *conn, "UPDATE discussion_messages SET channel_id = ?, workspace_id = ? WHERE channel_id = ?", &[&tid, &primary.id, &ch_id]).await?;
                            exec_strs(&mut *conn, "UPDATE worktree_merge_conflicts SET conflict_channel_id = ? WHERE conflict_channel_id = ?", &[&tid, &ch_id]).await?;
                            exec_strs(&mut *conn, "DELETE FROM discussion_channels WHERE id = ?", &[&ch_id]).await?;
                        } else { exec_strs(&mut *conn, "UPDATE discussion_channels SET workspace_id = ? WHERE id = ?", &[&primary.id, &ch_id]).await?; }
                    }

                    migrate_or_drop_tx(&mut conn, "shared_sessions", "scope_key", &format!("ws:{}", primary.id), &format!("ws:{}", dup.id), None).await?;
                    let (dup_prefix, primary_prefix) = (format!("ws:{}:", dup.id), format!("ws:{}:", primary.id));
                    for (old_scope, ptid) in sqlx::query_as::<_, (String, String)>("SELECT scope_key, parent_task_id FROM shared_sessions WHERE scope_key LIKE ?").bind(format!("{dup_prefix}%")).fetch_all(&mut *conn).await.map_err(map_sqlx_err)? {
                        if let Some(suffix) = old_scope.strip_prefix(&dup_prefix) { migrate_or_drop_tx(&mut conn, "shared_sessions", "scope_key", &format!("{primary_prefix}{suffix}"), &old_scope, Some(("parent_task_id", &ptid))).await?; }
                    }
                    exec_strs(&mut *conn, "DELETE FROM workspaces WHERE id = ?", &[&dup.id]).await?;
                    count += 1;
                }
                if primary.root_path != norm_root || primary.antigravity_project_id != preserved_pid {
                    sqlx::query("UPDATE workspaces SET root_path = ?, antigravity_project_id = ?, updated_at = ? WHERE id = ?").bind(&norm_root).bind(&preserved_pid).bind(&now_str).bind(&primary.id).execute(&mut *conn).await.map_err(map_sqlx_err)?;
                }
            }
            Ok(count)
        })
    }

    pub async fn list_workspace_summaries(&self) -> LokiroResult<Vec<WorkspaceSummary>> {
        let rows = sqlx::query(
            "SELECT w.id AS workspace_id, COALESCE(t.total_tasks, 0) AS total_tasks, COALESCE(t.running_tasks, 0) AS running_tasks, COALESCE(t.in_review_tasks, 0) AS in_review_tasks, COALESCE(t.done_tasks, 0) AS done_tasks, COALESCE(r.active_runs, 0) AS active_runs, COALESCE(a.pending_approvals, 0) AS pending_approvals FROM workspaces w \
             LEFT JOIN (SELECT workspace_id, COUNT(*) AS total_tasks, SUM(CASE WHEN status IN ('running', 'claimed') THEN 1 ELSE 0 END) AS running_tasks, SUM(CASE WHEN status = 'in_review' THEN 1 ELSE 0 END) AS in_review_tasks, SUM(CASE WHEN status = 'done' THEN 1 ELSE 0 END) AS done_tasks FROM tasks GROUP BY workspace_id) t ON t.workspace_id = w.id \
             LEFT JOIN (SELECT workspace_id, COUNT(*) AS active_runs FROM workflow_runs WHERE status IN ('running', 'waiting_approval') GROUP BY workspace_id) r ON r.workspace_id = w.id \
             LEFT JOIN (SELECT workspace_id, COUNT(*) AS pending_approvals FROM approvals WHERE status = 'pending' GROUP BY workspace_id) a ON a.workspace_id = w.id ORDER BY w.created_at ASC",
        ).fetch_all(&self.pool).await.map_err(map_sqlx_err)?;
        let now = Utc::now();
        Ok(rows.into_iter().map(|r| WorkspaceSummary { workspace_id: r.s("workspace_id"), total_tasks: r.u64("total_tasks"), running_tasks: r.u64("running_tasks"), in_review_tasks: r.u64("in_review_tasks"), done_tasks: r.u64("done_tasks"), active_runs: r.u64("active_runs"), pending_approvals: r.u64("pending_approvals"), updated_at: now }).collect())
    }

    pub async fn delete_workspace(&self, workspace_id: &str) -> LokiroResult<()> {
        if exec_strs(&self.pool, "DELETE FROM workspaces WHERE id = ?", &[workspace_id]).await? == 0 { return Err(LokiroError::NotFound(format!("workspace '{workspace_id}'"))); }
        Ok(())
    }

    // --- Master Context Docs, Revisions & Patch Proposals ---

    pub async fn create_context_doc(&self, doc: MasterContextDoc, summary: &str) -> LokiroResult<MasterContextDoc> {
        in_tx!(self, conn, events, {
            sqlx::query("INSERT INTO master_context_docs (id, workspace_id, slug, title, content, version, pinned, tags_json, updated_by, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
                .bind(&doc.id).bind(&doc.workspace_id).bind(&doc.slug).bind(&doc.title).bind(&doc.content).bind(doc.version).bind(i64::from(doc.pinned))
                .bind(to_json_string(&doc.tags)?).bind(&doc.updated_by).bind(fmt_dt(doc.created_at)).bind(fmt_dt(doc.updated_at)).execute(&mut *conn).await.map_err(map_sqlx_err)?;
            let _ = record_revision_tx(&mut conn, &doc.id, &doc.workspace_id, doc.version, &doc.content, summary, &doc.updated_by, doc.created_at).await?;
            emit_audit_tx(&mut conn, &mut events, &doc.workspace_id, None, None, None, "context.doc_updated", &doc.updated_by, json!({ "doc_id": doc.id, "slug": doc.slug, "version": doc.version })).await?;
            Ok(doc)
        })
    }

    pub async fn get_context_doc(&self, doc_id: &str) -> LokiroResult<MasterContextDoc> { fetch_one_by(&self.pool, "master_context_docs", "id", doc_id, "context doc", row_to_doc).await }
    pub async fn get_context_doc_by_slug(&self, workspace_id: &str, slug: &str) -> LokiroResult<MasterContextDoc> { fetch_opt_mapped(&self.pool, "SELECT * FROM master_context_docs WHERE workspace_id = ? AND slug = ?", &[workspace_id, slug], row_to_doc).await?.ok_or_else(|| LokiroError::NotFound(format!("context doc slug '{slug}'"))) }
    pub async fn list_context_docs(&self, workspace_id: &str) -> LokiroResult<Vec<MasterContextDoc>> { list_mapped(&self.pool, "SELECT * FROM master_context_docs WHERE workspace_id = ? ORDER BY pinned DESC, slug ASC", &[workspace_id], row_to_doc).await }
    pub async fn list_context_revisions(&self, doc_id: &str) -> LokiroResult<Vec<MasterContextRevision>> { list_mapped(&self.pool, "SELECT * FROM master_context_revisions WHERE doc_id = ? ORDER BY version DESC", &[doc_id], row_to_revision).await }
    pub async fn get_context_revision(&self, doc_id: &str, version: i64) -> LokiroResult<MasterContextRevision> { row_to_revision(&sqlx::query("SELECT * FROM master_context_revisions WHERE doc_id = ? AND version = ?").bind(doc_id).bind(version).fetch_optional(&self.pool).await.map_err(map_sqlx_err)?.ok_or_else(|| LokiroError::NotFound(format!("context revision '{doc_id}' v{version}")))?) }
    pub async fn get_context_proposal(&self, proposal_id: &str) -> LokiroResult<ContextPatchProposal> { fetch_one_by(&self.pool, "context_patch_proposals", "id", proposal_id, "context proposal", row_to_proposal).await }
    pub async fn list_context_proposals(&self, workspace_id: &str, status: Option<PatchStatus>) -> LokiroResult<Vec<ContextPatchProposal>> { list_where_opt(&self.pool, "SELECT * FROM context_patch_proposals WHERE workspace_id = ?", " AND status = ?", status.map(|s| s.as_str()), " ORDER BY created_at DESC", &[workspace_id], row_to_proposal).await }

    pub async fn update_context_doc_metadata(&self, doc_id: &str, title: Option<&str>, pinned: Option<bool>, tags: Option<Vec<String>>) -> LokiroResult<MasterContextDoc> {
        let mut doc = self.get_context_doc(doc_id).await?;
        if let Some(t) = title { doc.title = t.to_string(); }
        if let Some(p) = pinned { doc.pinned = p; }
        if let Some(tg) = tags { doc.tags = tg; }
        doc.updated_at = Utc::now();
        sqlx::query("UPDATE master_context_docs SET title = ?, pinned = ?, tags_json = ?, updated_at = ? WHERE id = ?")
            .bind(&doc.title).bind(i64::from(doc.pinned)).bind(to_json_string(&doc.tags)?).bind(fmt_dt(doc.updated_at)).bind(&doc.id).execute(&self.pool).await.map_err(map_sqlx_err)?;
        Ok(doc)
    }

    pub async fn apply_context_revision(&self, doc_id: &str, base_version: i64, new_content: &str, summary: &str, author: &str, proposal_id: Option<&str>) -> LokiroResult<(MasterContextDoc, MasterContextRevision)> {
        let now = Utc::now();
        let now_str = fmt_dt(now);
        let outcome: LokiroResult<(MasterContextDoc, MasterContextRevision)> = in_tx!(self, conn, events, {
            let existing = fetch_one_by(&mut *conn, "master_context_docs", "id", doc_id, "context doc", row_to_doc).await?;
            let upd = sqlx::query("UPDATE master_context_docs SET content = ?, version = version + 1, updated_by = ?, updated_at = ? WHERE id = ? AND version = ?").bind(new_content).bind(author).bind(&now_str).bind(doc_id).bind(base_version).execute(&mut *conn).await.map_err(map_sqlx_err)?;
            if upd.rows_affected() == 0 {
                let conflict = version_mismatch(doc_id, base_version, existing.version);
                if let Some(pid) = proposal_id {
                    let msg = format!("superseded: expected base_version {base_version}, current version {}", existing.version);
                    let _ = exec_strs(&mut *conn, "UPDATE context_patch_proposals SET status = 'superseded', reviewed_by = ?, review_comment = ?, reviewed_at = ? WHERE id = ? AND status = 'pending'", &[author, &msg, &now_str, pid]).await;
                    return Ok(Err(conflict));
                }
                return Err(conflict);
            }
            let new_version = base_version + 1;
            let rev = record_revision_tx(&mut conn, doc_id, &existing.workspace_id, new_version, new_content, summary, author, now).await?;
            if let Some(pid) = proposal_id { exec_strs(&mut *conn, "UPDATE context_patch_proposals SET status = 'applied', reviewed_by = ?, reviewed_at = ? WHERE id = ?", &[author, &now_str, pid]).await?; }
            let updated_doc = fetch_one_by(&mut *conn, "master_context_docs", "id", doc_id, "context doc", row_to_doc).await?;
            emit_audit_tx(&mut conn, &mut events, &updated_doc.workspace_id, None, None, None, "context.doc_updated", author, json!({ "doc_id": doc_id, "slug": updated_doc.slug, "version": new_version, "proposal_id": proposal_id })).await?;
            Ok(Ok((updated_doc, rev)))
        })?;
        outcome
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn propose_context_patch(&self, workspace_id: &str, doc_id: &str, base_version: i64, proposed_content: &str, diff_summary: &str, rationale: &str, proposer_agent_id: Option<&str>, task_id: Option<&str>) -> LokiroResult<(ContextPatchProposal, ApprovalRequest)> {
        let now = Utc::now();
        in_tx!(self, conn, events, {
            let doc = fetch_opt_mapped(&mut *conn, "SELECT * FROM master_context_docs WHERE id = ? AND workspace_id = ?", &[doc_id, workspace_id], row_to_doc).await?.ok_or_else(|| LokiroError::NotFound(format!("context doc '{doc_id}'")))?;
            if doc.version != base_version { return Err(version_mismatch(doc_id, base_version, doc.version)); }
            let proposal = ContextPatchProposal { id: Uuid::new_v4().to_string(), workspace_id: workspace_id.to_string(), doc_id: doc_id.to_string(), base_version, proposed_content: proposed_content.to_string(), diff_summary: diff_summary.to_string(), rationale: rationale.to_string(), proposer_agent_id: proposer_agent_id.map(ToOwned::to_owned), task_id: task_id.map(ToOwned::to_owned), status: PatchStatus::Pending, reviewed_by: None, review_comment: None, created_at: now, reviewed_at: None };
            sqlx::query("INSERT INTO context_patch_proposals (id, workspace_id, doc_id, base_version, proposed_content, diff_summary, rationale, proposer_agent_id, task_id, status, reviewed_by, review_comment, created_at, reviewed_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, NULL, ?, NULL)")
                .bind(&proposal.id).bind(&proposal.workspace_id).bind(&proposal.doc_id).bind(proposal.base_version).bind(&proposal.proposed_content)
                .bind(&proposal.diff_summary).bind(&proposal.rationale).bind(&proposal.proposer_agent_id).bind(&proposal.task_id).bind(proposal.status.as_str()).bind(fmt_dt(proposal.created_at)).execute(&mut *conn).await.map_err(map_sqlx_err)?;
            let approval = ApprovalRequest { id: Uuid::new_v4().to_string(), workspace_id: workspace_id.to_string(), run_id: None, task_id: task_id.map(ToOwned::to_owned), agent_id: proposer_agent_id.map(ToOwned::to_owned), kind: ApprovalKind::ContextPatch, title: format!("Context patch for '{}' (v{base_version})", doc.slug), description: rationale.to_string(), payload: json!({ "proposal_id": proposal.id, "doc_id": doc_id, "slug": doc.slug, "base_version": base_version, "diff_summary": diff_summary }), status: ApprovalStatus::Pending, decided_by: None, decision_note: None, created_at: now, decided_at: None };
            insert_approval_tx(&mut conn, &approval).await?;
            let actor = proposer_agent_id.map(|a| format!("agent:{a}")).unwrap_or_else(|| "system".to_string());
            emit_audit_tx(&mut conn, &mut events, workspace_id, None, task_id, proposer_agent_id, "context.patch_proposed", &actor, json!({ "proposal_id": proposal.id, "doc_id": doc_id, "base_version": base_version, "approval_id": approval.id })).await?;
            Ok((proposal, approval))
        })
    }

    pub async fn resolve_context_patch(&self, proposal_id: &str, approve: bool, reviewed_by: &str, review_comment: Option<&str>) -> LokiroResult<ContextPatchProposal> {
        let proposal = self.get_context_proposal(proposal_id).await?;
        if proposal.status != PatchStatus::Pending { return Err(LokiroError::Conflict(format!("context proposal '{proposal_id}' is already {:?}", proposal.status))); }
        let now = Utc::now();
        if approve {
            self.apply_context_revision(&proposal.doc_id, proposal.base_version, &proposal.proposed_content, &proposal.diff_summary, reviewed_by, Some(proposal_id)).await?;
            sqlx::query("UPDATE context_patch_proposals SET review_comment = ? WHERE id = ?").bind(review_comment).bind(proposal_id).execute(&self.pool).await.map_err(map_sqlx_err)?;
        } else {
            sqlx::query("UPDATE context_patch_proposals SET status = 'rejected', reviewed_by = ?, review_comment = ?, reviewed_at = ? WHERE id = ? AND status = 'pending'").bind(reviewed_by).bind(review_comment).bind(fmt_dt(now)).bind(proposal_id).execute(&self.pool).await.map_err(map_sqlx_err)?;
        }
        self.append_audit_event(&proposal.workspace_id, None, proposal.task_id.as_deref(), proposal.proposer_agent_id.as_deref(), "context.patch_resolved", reviewed_by, json!({ "proposal_id": proposal_id, "approved": approve, "resolved_at": approve.then(|| fmt_dt(now)) })).await?;
        self.get_context_proposal(proposal_id).await
    }
}
