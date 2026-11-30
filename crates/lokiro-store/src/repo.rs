//! SQLite WAL repository (`Store`) implementing full CRUD, transactional task claiming,
//! optimistic context locking, wave progression, HITL approvals, and append-only audit replay.

use std::collections::{BTreeSet, HashSet};
use std::path::Path;
use std::str::FromStr;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::{Value, json};
use sqlx::sqlite::SqliteRow;
use sqlx::{Row, SqliteConnection, SqlitePool};
use tokio::sync::broadcast;
use uuid::Uuid;

use lokiro_core::{
    AgentInfo, AgentProvider, AgentStatus, AgentTransport, ApprovalKind, ApprovalPolicy,
    ApprovalRequest, ApprovalStatus, AuditEvent, CompiledPlan, ContextPatchProposal,
    DiscoveryPolicy, DiscussionChannel, DiscussionMessage, EdgeKind, FileLease, IsolationMode,
    LokiroError, LokiroResult, MasterContextDoc, MasterContextRevision, PatchStatus, RunStatus,
    RunStep, SenderType, TaskEdge, TaskNode, TaskStatus, WorkflowRun, Workspace,
    compiler::{normalize_scope_pattern, scopes_overlap},
    policy::can_post_message,
};

use crate::db::{
    begin_immediate, commit_tx, fmt_dt, init_sqlite_path, init_sqlite_pool, map_sqlx_err, parse_dt,
    rollback_tx,
};

const AUDIT_BROADCAST_CAPACITY: usize = 1024;

/// Patch payload for updating an existing [`TaskNode`] with optional optimistic locking.
#[derive(Debug, Clone, Default)]
pub struct TaskUpdatePatch {
    pub title: Option<String>,
    pub description: Option<String>,
    pub status: Option<TaskStatus>,
    pub priority: Option<i32>,
    pub isolation_mode: Option<IsolationMode>,
    pub approval_policy: Option<ApprovalPolicy>,
    pub discovery_policy: Option<DiscoveryPolicy>,
    pub write_scope: Option<Vec<String>>,
    pub read_scope: Option<Vec<String>>,
    pub context_doc_ids: Option<Vec<String>>,
    pub assigned_agent_id: Option<Option<String>>,
    pub preferred_provider: Option<Option<AgentProvider>>,
    pub kanban_column: Option<String>,
    pub position_x: Option<f64>,
    pub position_y: Option<f64>,
    pub metadata: Option<Value>,
    pub expected_version: Option<i64>,
}

/// Result returned by [`Store::claim_task_atomic`] and [`Store::claim_next_ready_task`].
#[derive(Debug, Clone)]
pub struct ClaimedTaskResult {
    pub task: TaskNode,
    pub run_step: Option<RunStep>,
    pub leases: Vec<FileLease>,
    pub audit_event: AuditEvent,
}

/// Result returned by [`Store::submit_task_handoff`].
#[derive(Debug, Clone)]
pub struct HandoffResult {
    pub task_status: TaskStatus,
    pub unlocked_downstream_task_ids: Vec<String>,
    pub approval_id: Option<String>,
}

/// SQLite WAL-backed persistence store and real-time audit broadcaster.
#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
    audit_tx: broadcast::Sender<AuditEvent>,
}

impl Store {
    /// Connects to a SQLite database URL, configures WAL/FK pragmas, and runs migrations.
    pub async fn connect(database_url: &str) -> LokiroResult<Self> {
        let pool = init_sqlite_pool(database_url).await?;
        let (audit_tx, _) = broadcast::channel(AUDIT_BROADCAST_CAPACITY);
        Ok(Self { pool, audit_tx })
    }

    /// Connects to a file-backed SQLite WAL database at `path` and runs migrations.
    pub async fn connect_path(path: &Path) -> LokiroResult<Self> {
        let pool = init_sqlite_path(path).await?;
        let (audit_tx, _) = broadcast::channel(AUDIT_BROADCAST_CAPACITY);
        Ok(Self { pool, audit_tx })
    }

    /// Creates an ephemeral in-memory SQLite database with migrations applied.
    pub async fn in_memory() -> LokiroResult<Self> {
        Self::connect("sqlite::memory:").await
    }

    /// Returns a reference to the underlying `sqlx::SqlitePool`.
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Returns a clone of the audit event broadcast sender.
    pub fn audit_sender(&self) -> broadcast::Sender<AuditEvent> {
        self.audit_tx.clone()
    }

    /// Subscribes to live committed [`AuditEvent`] notifications.
    pub fn subscribe_audit(&self) -> broadcast::Receiver<AuditEvent> {
        self.audit_tx.subscribe()
    }

    fn broadcast_events(&self, events: Vec<AuditEvent>) {
        for ev in events {
            let _ = self.audit_tx.send(ev);
        }
    }

    // -------------------------------------------------------------------------
    // Workspaces CRUD
    // -------------------------------------------------------------------------

    pub async fn create_workspace(&self, ws: Workspace) -> LokiroResult<Workspace> {
        sqlx::query(
            r#"
            INSERT INTO workspaces (id, name, root_path, description, default_isolation, created_at, updated_at)
            VALUES (?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&ws.id)
        .bind(&ws.name)
        .bind(&ws.root_path)
        .bind(&ws.description)
        .bind(ws.default_isolation.as_str())
        .bind(fmt_dt(ws.created_at))
        .bind(fmt_dt(ws.updated_at))
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;

        Ok(ws)
    }

    pub async fn get_workspace(&self, workspace_id: &str) -> LokiroResult<Workspace> {
        let row = sqlx::query("SELECT * FROM workspaces WHERE id = ?")
            .bind(workspace_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("workspace '{workspace_id}'")))?;
        row_to_workspace(&row)
    }

    pub async fn get_workspace_by_root(&self, root_path: &str) -> LokiroResult<Option<Workspace>> {
        let row = sqlx::query("SELECT * FROM workspaces WHERE root_path = ?")
            .bind(root_path)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        row.as_ref().map(row_to_workspace).transpose()
    }

    pub async fn list_workspaces(&self) -> LokiroResult<Vec<Workspace>> {
        let rows = sqlx::query("SELECT * FROM workspaces ORDER BY created_at ASC")
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        rows.iter().map(row_to_workspace).collect()
    }

    pub async fn delete_workspace(&self, workspace_id: &str) -> LokiroResult<()> {
        let res = sqlx::query("DELETE FROM workspaces WHERE id = ?")
            .bind(workspace_id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        if res.rows_affected() == 0 {
            return Err(LokiroError::NotFound(format!("workspace '{workspace_id}'")));
        }
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Master Context Docs, Revisions & Patch Proposals
    // -------------------------------------------------------------------------

    pub async fn create_context_doc(
        &self,
        doc: MasterContextDoc,
        summary: &str,
    ) -> LokiroResult<MasterContextDoc> {
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<AuditEvent> = async {
            let tags_json = serde_json::to_string(&doc.tags)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;

            sqlx::query(
                r#"
                INSERT INTO master_context_docs
                    (id, workspace_id, slug, title, content, version, pinned, tags_json, updated_by, created_at, updated_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&doc.id)
            .bind(&doc.workspace_id)
            .bind(&doc.slug)
            .bind(&doc.title)
            .bind(&doc.content)
            .bind(doc.version)
            .bind(i64::from(doc.pinned))
            .bind(tags_json)
            .bind(&doc.updated_by)
            .bind(fmt_dt(doc.created_at))
            .bind(fmt_dt(doc.updated_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let rev_id = Uuid::new_v4().to_string();
            sqlx::query(
                r#"
                INSERT INTO master_context_revisions
                    (id, doc_id, workspace_id, version, content, summary, author, created_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&rev_id)
            .bind(&doc.id)
            .bind(&doc.workspace_id)
            .bind(doc.version)
            .bind(&doc.content)
            .bind(summary)
            .bind(&doc.updated_by)
            .bind(fmt_dt(doc.created_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            insert_audit_tx(
                &mut conn,
                &doc.workspace_id,
                None,
                None,
                None,
                "context.doc_updated",
                &doc.updated_by,
                json!({ "doc_id": doc.id, "slug": doc.slug, "version": doc.version }),
            )
            .await
        }
        .await;

        match res {
            Ok(ev) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev]);
                Ok(doc)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn get_context_doc(&self, doc_id: &str) -> LokiroResult<MasterContextDoc> {
        let row = sqlx::query("SELECT * FROM master_context_docs WHERE id = ?")
            .bind(doc_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("context doc '{doc_id}'")))?;
        row_to_doc(&row)
    }

    pub async fn get_context_doc_by_slug(
        &self,
        workspace_id: &str,
        slug: &str,
    ) -> LokiroResult<MasterContextDoc> {
        let row = sqlx::query("SELECT * FROM master_context_docs WHERE workspace_id = ? AND slug = ?")
            .bind(workspace_id)
            .bind(slug)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("context doc slug '{slug}'")))?;
        row_to_doc(&row)
    }

    pub async fn list_context_docs(&self, workspace_id: &str) -> LokiroResult<Vec<MasterContextDoc>> {
        let rows = sqlx::query(
            "SELECT * FROM master_context_docs WHERE workspace_id = ? ORDER BY pinned DESC, slug ASC",
        )
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        rows.iter().map(row_to_doc).collect()
    }

    pub async fn update_context_doc_metadata(
        &self,
        doc_id: &str,
        title: Option<&str>,
        pinned: Option<bool>,
        tags: Option<Vec<String>>,
    ) -> LokiroResult<MasterContextDoc> {
        let mut doc = self.get_context_doc(doc_id).await?;
        if let Some(t) = title {
            doc.title = t.to_string();
        }
        if let Some(p) = pinned {
            doc.pinned = p;
        }
        if let Some(tg) = tags {
            doc.tags = tg;
        }
        doc.updated_at = Utc::now();
        let tags_json = serde_json::to_string(&doc.tags)
            .map_err(|e| LokiroError::Internal(e.to_string()))?;

        sqlx::query(
            "UPDATE master_context_docs SET title = ?, pinned = ?, tags_json = ?, updated_at = ? WHERE id = ?",
        )
        .bind(&doc.title)
        .bind(i64::from(doc.pinned))
        .bind(tags_json)
        .bind(fmt_dt(doc.updated_at))
        .bind(&doc.id)
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;

        Ok(doc)
    }

    pub async fn list_context_revisions(
        &self,
        doc_id: &str,
    ) -> LokiroResult<Vec<MasterContextRevision>> {
        let rows = sqlx::query(
            "SELECT * FROM master_context_revisions WHERE doc_id = ? ORDER BY version DESC",
        )
        .bind(doc_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        rows.iter().map(row_to_revision).collect()
    }

    pub async fn get_context_revision(
        &self,
        doc_id: &str,
        version: i64,
    ) -> LokiroResult<MasterContextRevision> {
        let row = sqlx::query(
            "SELECT * FROM master_context_revisions WHERE doc_id = ? AND version = ?",
        )
        .bind(doc_id)
        .bind(version)
        .fetch_optional(&self.pool)
        .await
        .map_err(map_sqlx_err)?
        .ok_or_else(|| {
            LokiroError::NotFound(format!("context revision '{doc_id}' v{version}"))
        })?;
        row_to_revision(&row)
    }

    /// Applies a new content revision to a Master Context document using optimistic locking on
    /// `base_version`.
    ///
    /// If `proposal_id` is supplied and `base_version` is stale, the proposal is marked
    /// [`PatchStatus::Superseded`] and [`LokiroError::Conflict`] is returned.
    pub async fn apply_context_revision(
        &self,
        doc_id: &str,
        base_version: i64,
        new_content: &str,
        summary: &str,
        author: &str,
        proposal_id: Option<&str>,
    ) -> LokiroResult<(MasterContextDoc, MasterContextRevision)> {
        let now = Utc::now();
        let mut conn = begin_immediate(&self.pool).await?;

        let existing_row = sqlx::query("SELECT * FROM master_context_docs WHERE id = ?")
            .bind(doc_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

        let Some(existing_row) = existing_row else {
            rollback_tx(conn).await;
            return Err(LokiroError::NotFound(format!("context doc '{doc_id}'")));
        };
        let existing_doc = row_to_doc(&existing_row)?;

        let update_res = sqlx::query(
            r#"
            UPDATE master_context_docs
            SET content = ?, version = version + 1, updated_by = ?, updated_at = ?
            WHERE id = ? AND version = ?
            "#,
        )
        .bind(new_content)
        .bind(author)
        .bind(fmt_dt(now))
        .bind(doc_id)
        .bind(base_version)
        .execute(&mut *conn)
        .await
        .map_err(map_sqlx_err)?;

        if update_res.rows_affected() == 0 {
            if let Some(pid) = proposal_id {
                let _ = sqlx::query(
                    r#"
                    UPDATE context_patch_proposals
                    SET status = 'superseded', reviewed_by = ?, review_comment = ?, reviewed_at = ?
                    WHERE id = ? AND status = 'pending'
                    "#,
                )
                .bind(author)
                .bind(format!(
                    "superseded: expected base_version {base_version}, current version {}",
                    existing_doc.version
                ))
                .bind(fmt_dt(now))
                .bind(pid)
                .execute(&mut *conn)
                .await;
                let _ = commit_tx(conn).await;
            } else {
                rollback_tx(conn).await;
            }
            return Err(LokiroError::Conflict(format!(
                "context doc '{doc_id}' version mismatch: expected {base_version}, current {}",
                existing_doc.version
            )));
        }

        let res: LokiroResult<(MasterContextDoc, MasterContextRevision, AuditEvent)> = async {
            let new_version = base_version + 1;
            let rev = MasterContextRevision {
                id: Uuid::new_v4().to_string(),
                doc_id: doc_id.to_string(),
                workspace_id: existing_doc.workspace_id.clone(),
                version: new_version,
                content: new_content.to_string(),
                summary: summary.to_string(),
                author: author.to_string(),
                created_at: now,
            };

            sqlx::query(
                r#"
                INSERT INTO master_context_revisions
                    (id, doc_id, workspace_id, version, content, summary, author, created_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&rev.id)
            .bind(&rev.doc_id)
            .bind(&rev.workspace_id)
            .bind(rev.version)
            .bind(&rev.content)
            .bind(&rev.summary)
            .bind(&rev.author)
            .bind(fmt_dt(rev.created_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            if let Some(pid) = proposal_id {
                sqlx::query(
                    r#"
                    UPDATE context_patch_proposals
                    SET status = 'applied', reviewed_by = ?, reviewed_at = ?
                    WHERE id = ?
                    "#,
                )
                .bind(author)
                .bind(fmt_dt(now))
                .bind(pid)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
            }

            let updated_row = sqlx::query("SELECT * FROM master_context_docs WHERE id = ?")
                .bind(doc_id)
                .fetch_one(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
            let updated_doc = row_to_doc(&updated_row)?;

            let ev = insert_audit_tx(
                &mut conn,
                &updated_doc.workspace_id,
                None,
                None,
                None,
                "context.doc_updated",
                author,
                json!({
                    "doc_id": doc_id,
                    "slug": updated_doc.slug,
                    "version": new_version,
                    "proposal_id": proposal_id,
                }),
            )
            .await?;

            Ok((updated_doc, rev, ev))
        }
        .await;

        match res {
            Ok((doc, rev, ev)) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev]);
                Ok((doc, rev))
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn propose_context_patch(
        &self,
        workspace_id: &str,
        doc_id: &str,
        base_version: i64,
        proposed_content: &str,
        diff_summary: &str,
        rationale: &str,
        proposer_agent_id: Option<&str>,
        task_id: Option<&str>,
    ) -> LokiroResult<(ContextPatchProposal, ApprovalRequest)> {
        let now = Utc::now();
        let mut conn = begin_immediate(&self.pool).await?;

        let res: LokiroResult<(ContextPatchProposal, ApprovalRequest, Vec<AuditEvent>)> = async {
            let doc_row = sqlx::query(
                "SELECT * FROM master_context_docs WHERE id = ? AND workspace_id = ?",
            )
            .bind(doc_id)
            .bind(workspace_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("context doc '{doc_id}'")))?;
            let doc = row_to_doc(&doc_row)?;

            if doc.version != base_version {
                return Err(LokiroError::Conflict(format!(
                    "context doc '{doc_id}' version mismatch: expected {base_version}, current {}",
                    doc.version
                )));
            }

            let proposal = ContextPatchProposal {
                id: Uuid::new_v4().to_string(),
                workspace_id: workspace_id.to_string(),
                doc_id: doc_id.to_string(),
                base_version,
                proposed_content: proposed_content.to_string(),
                diff_summary: diff_summary.to_string(),
                rationale: rationale.to_string(),
                proposer_agent_id: proposer_agent_id.map(ToOwned::to_owned),
                task_id: task_id.map(ToOwned::to_owned),
                status: PatchStatus::Pending,
                reviewed_by: None,
                review_comment: None,
                created_at: now,
                reviewed_at: None,
            };

            sqlx::query(
                r#"
                INSERT INTO context_patch_proposals
                    (id, workspace_id, doc_id, base_version, proposed_content, diff_summary, rationale,
                     proposer_agent_id, task_id, status, reviewed_by, review_comment, created_at, reviewed_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, NULL, ?, NULL)
                "#,
            )
            .bind(&proposal.id)
            .bind(&proposal.workspace_id)
            .bind(&proposal.doc_id)
            .bind(proposal.base_version)
            .bind(&proposal.proposed_content)
            .bind(&proposal.diff_summary)
            .bind(&proposal.rationale)
            .bind(&proposal.proposer_agent_id)
            .bind(&proposal.task_id)
            .bind(proposal.status.as_str())
            .bind(fmt_dt(proposal.created_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let approval = ApprovalRequest {
                id: Uuid::new_v4().to_string(),
                workspace_id: workspace_id.to_string(),
                run_id: None,
                task_id: task_id.map(ToOwned::to_owned),
                agent_id: proposer_agent_id.map(ToOwned::to_owned),
                kind: ApprovalKind::ContextPatch,
                title: format!("Context patch for '{}' (v{base_version})", doc.slug),
                description: rationale.to_string(),
                payload: json!({
                    "proposal_id": proposal.id,
                    "doc_id": doc_id,
                    "slug": doc.slug,
                    "base_version": base_version,
                    "diff_summary": diff_summary,
                }),
                status: ApprovalStatus::Pending,
                decided_by: None,
                decision_note: None,
                created_at: now,
                decided_at: None,
            };

            insert_approval_tx(&mut conn, &approval).await?;

            let actor = proposer_agent_id
                .map(|a| format!("agent:{a}"))
                .unwrap_or_else(|| "system".to_string());
            let ev1 = insert_audit_tx(
                &mut conn,
                workspace_id,
                None,
                task_id,
                proposer_agent_id,
                "context.patch_proposed",
                &actor,
                json!({
                    "proposal_id": proposal.id,
                    "doc_id": doc_id,
                    "base_version": base_version,
                    "approval_id": approval.id,
                }),
            )
            .await?;

            Ok((proposal, approval, vec![ev1]))
        }
        .await;

        match res {
            Ok((proposal, approval, events)) => {
                commit_tx(conn).await?;
                self.broadcast_events(events);
                Ok((proposal, approval))
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn get_context_proposal(
        &self,
        proposal_id: &str,
    ) -> LokiroResult<ContextPatchProposal> {
        let row = sqlx::query("SELECT * FROM context_patch_proposals WHERE id = ?")
            .bind(proposal_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("context proposal '{proposal_id}'")))?;
        row_to_proposal(&row)
    }

    pub async fn list_context_proposals(
        &self,
        workspace_id: &str,
        status: Option<PatchStatus>,
    ) -> LokiroResult<Vec<ContextPatchProposal>> {
        let rows = if let Some(st) = status {
            sqlx::query(
                "SELECT * FROM context_patch_proposals WHERE workspace_id = ? AND status = ? ORDER BY created_at DESC",
            )
            .bind(workspace_id)
            .bind(st.as_str())
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        } else {
            sqlx::query(
                "SELECT * FROM context_patch_proposals WHERE workspace_id = ? ORDER BY created_at DESC",
            )
            .bind(workspace_id)
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        };
        rows.iter().map(row_to_proposal).collect()
    }

    pub async fn resolve_context_patch(
        &self,
        proposal_id: &str,
        approve: bool,
        reviewed_by: &str,
        review_comment: Option<&str>,
    ) -> LokiroResult<ContextPatchProposal> {
        let proposal = self.get_context_proposal(proposal_id).await?;
        if proposal.status != PatchStatus::Pending {
            return Err(LokiroError::Conflict(format!(
                "context proposal '{proposal_id}' is already {:?}",
                proposal.status
            )));
        }

        if approve {
            self.apply_context_revision(
                &proposal.doc_id,
                proposal.base_version,
                &proposal.proposed_content,
                &proposal.diff_summary,
                reviewed_by,
                Some(proposal_id),
            )
            .await?;
            let now = Utc::now();
            sqlx::query(
                "UPDATE context_patch_proposals SET review_comment = ? WHERE id = ?",
            )
            .bind(review_comment)
            .bind(proposal_id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;

            let ev = self
                .append_audit_event(
                    &proposal.workspace_id,
                    None,
                    proposal.task_id.as_deref(),
                    proposal.proposer_agent_id.as_deref(),
                    "context.patch_resolved",
                    reviewed_by,
                    json!({ "proposal_id": proposal_id, "approved": true, "resolved_at": fmt_dt(now) }),
                )
                .await?;
            let _ = ev;
        } else {
            let now = Utc::now();
            sqlx::query(
                r#"
                UPDATE context_patch_proposals
                SET status = 'rejected', reviewed_by = ?, review_comment = ?, reviewed_at = ?
                WHERE id = ? AND status = 'pending'
                "#,
            )
            .bind(reviewed_by)
            .bind(review_comment)
            .bind(fmt_dt(now))
            .bind(proposal_id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;

            self.append_audit_event(
                &proposal.workspace_id,
                None,
                proposal.task_id.as_deref(),
                proposal.proposer_agent_id.as_deref(),
                "context.patch_resolved",
                reviewed_by,
                json!({ "proposal_id": proposal_id, "approved": false }),
            )
            .await?;
        }

        self.get_context_proposal(proposal_id).await
    }

    // -------------------------------------------------------------------------
    // Tasks & Edges CRUD
    // -------------------------------------------------------------------------

    pub async fn create_task(&self, task: TaskNode) -> LokiroResult<TaskNode> {
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<AuditEvent> = async {
            let discovery_json = serde_json::to_string(&task.discovery_policy)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;
            let write_json = serde_json::to_string(&task.write_scope)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;
            let read_json = serde_json::to_string(&task.read_scope)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;
            let doc_ids_json = serde_json::to_string(&task.context_doc_ids)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;
            let meta_json = serde_json::to_string(&task.metadata)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;

            sqlx::query(
                r#"
                INSERT INTO tasks (
                    id, workspace_id, title, description, status, priority,
                    isolation_mode, approval_policy, discovery_policy_json,
                    write_scope_json, read_scope_json, context_doc_ids_json,
                    assigned_agent_id, preferred_provider, kanban_column,
                    position_x, position_y, version, metadata_json, created_at, updated_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&task.id)
            .bind(&task.workspace_id)
            .bind(&task.title)
            .bind(&task.description)
            .bind(task.status.as_str())
            .bind(task.priority)
            .bind(task.isolation_mode.as_str())
            .bind(task.approval_policy.as_str())
            .bind(discovery_json)
            .bind(write_json)
            .bind(read_json)
            .bind(doc_ids_json)
            .bind(&task.assigned_agent_id)
            .bind(task.preferred_provider.map(|p| p.as_str()))
            .bind(&task.kanban_column)
            .bind(task.position_x)
            .bind(task.position_y)
            .bind(task.version)
            .bind(meta_json)
            .bind(fmt_dt(task.created_at))
            .bind(fmt_dt(task.updated_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            insert_audit_tx(
                &mut conn,
                &task.workspace_id,
                None,
                Some(&task.id),
                None,
                "task.created",
                "system",
                json!({ "title": task.title, "status": task.status }),
            )
            .await
        }
        .await;

        match res {
            Ok(ev) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev]);
                Ok(task)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn get_task(&self, task_id: &str) -> LokiroResult<TaskNode> {
        let row = sqlx::query("SELECT * FROM tasks WHERE id = ?")
            .bind(task_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("task '{task_id}'")))?;
        row_to_task(&row)
    }

    pub async fn list_tasks(
        &self,
        workspace_id: &str,
        status: Option<TaskStatus>,
    ) -> LokiroResult<Vec<TaskNode>> {
        let rows = if let Some(st) = status {
            sqlx::query(
                "SELECT * FROM tasks WHERE workspace_id = ? AND status = ? ORDER BY priority DESC, created_at ASC",
            )
            .bind(workspace_id)
            .bind(st.as_str())
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        } else {
            sqlx::query(
                "SELECT * FROM tasks WHERE workspace_id = ? ORDER BY priority DESC, created_at ASC",
            )
            .bind(workspace_id)
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        };
        rows.iter().map(row_to_task).collect()
    }

    pub async fn update_task(
        &self,
        task_id: &str,
        patch: TaskUpdatePatch,
    ) -> LokiroResult<TaskNode> {
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<(TaskNode, AuditEvent)> = async {
            let row = sqlx::query("SELECT * FROM tasks WHERE id = ?")
                .bind(task_id)
                .fetch_optional(&mut *conn)
                .await
                .map_err(map_sqlx_err)?
                .ok_or_else(|| LokiroError::NotFound(format!("task '{task_id}'")))?;
            let mut task = row_to_task(&row)?;

            if let Some(exp) = patch.expected_version
                && task.version != exp
            {
                return Err(LokiroError::Conflict(format!(
                    "task '{task_id}' version mismatch: expected {exp}, current {}",
                    task.version
                )));
            }

            if let Some(v) = patch.title {
                task.title = v;
            }
            if let Some(v) = patch.description {
                task.description = v;
            }
            if let Some(v) = patch.status {
                task.status = v;
            }
            if let Some(v) = patch.priority {
                task.priority = v;
            }
            if let Some(v) = patch.isolation_mode {
                task.isolation_mode = v;
            }
            if let Some(v) = patch.approval_policy {
                task.approval_policy = v;
            }
            if let Some(v) = patch.discovery_policy {
                task.discovery_policy = v;
            }
            if let Some(v) = patch.write_scope {
                task.write_scope = v;
            }
            if let Some(v) = patch.read_scope {
                task.read_scope = v;
            }
            if let Some(v) = patch.context_doc_ids {
                task.context_doc_ids = v;
            }
            if let Some(v) = patch.assigned_agent_id {
                task.assigned_agent_id = v;
            }
            if let Some(v) = patch.preferred_provider {
                task.preferred_provider = v;
            }
            if let Some(v) = patch.kanban_column {
                task.kanban_column = v;
            }
            if let Some(v) = patch.position_x {
                task.position_x = v;
            }
            if let Some(v) = patch.position_y {
                task.position_y = v;
            }
            if let Some(v) = patch.metadata {
                task.metadata = v;
            }

            let old_version = task.version;
            task.version += 1;
            task.updated_at = Utc::now();

            let discovery_json = serde_json::to_string(&task.discovery_policy)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;
            let write_json = serde_json::to_string(&task.write_scope)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;
            let read_json = serde_json::to_string(&task.read_scope)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;
            let doc_ids_json = serde_json::to_string(&task.context_doc_ids)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;
            let meta_json = serde_json::to_string(&task.metadata)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;

            let upd = sqlx::query(
                r#"
                UPDATE tasks SET
                    title = ?, description = ?, status = ?, priority = ?,
                    isolation_mode = ?, approval_policy = ?, discovery_policy_json = ?,
                    write_scope_json = ?, read_scope_json = ?, context_doc_ids_json = ?,
                    assigned_agent_id = ?, preferred_provider = ?, kanban_column = ?,
                    position_x = ?, position_y = ?, version = ?, metadata_json = ?, updated_at = ?
                WHERE id = ? AND version = ?
                "#,
            )
            .bind(&task.title)
            .bind(&task.description)
            .bind(task.status.as_str())
            .bind(task.priority)
            .bind(task.isolation_mode.as_str())
            .bind(task.approval_policy.as_str())
            .bind(discovery_json)
            .bind(write_json)
            .bind(read_json)
            .bind(doc_ids_json)
            .bind(&task.assigned_agent_id)
            .bind(task.preferred_provider.map(|p| p.as_str()))
            .bind(&task.kanban_column)
            .bind(task.position_x)
            .bind(task.position_y)
            .bind(task.version)
            .bind(meta_json)
            .bind(fmt_dt(task.updated_at))
            .bind(&task.id)
            .bind(old_version)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            if upd.rows_affected() == 0 {
                return Err(LokiroError::Conflict(format!(
                    "concurrent modification on task '{task_id}'"
                )));
            }

            let ev = insert_audit_tx(
                &mut conn,
                &task.workspace_id,
                None,
                Some(&task.id),
                task.assigned_agent_id.as_deref(),
                "task.updated",
                "system",
                json!({ "status": task.status, "version": task.version }),
            )
            .await?;

            Ok((task, ev))
        }
        .await;

        match res {
            Ok((task, ev)) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev]);
                Ok(task)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn delete_task(&self, task_id: &str) -> LokiroResult<()> {
        let res = sqlx::query("DELETE FROM tasks WHERE id = ?")
            .bind(task_id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        if res.rows_affected() == 0 {
            return Err(LokiroError::NotFound(format!("task '{task_id}'")));
        }
        Ok(())
    }

    pub async fn create_edge(&self, edge: TaskEdge) -> LokiroResult<TaskEdge> {
        sqlx::query(
            r#"
            INSERT INTO task_edges (id, workspace_id, from_task_id, to_task_id, kind, condition, created_at)
            VALUES (?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&edge.id)
        .bind(&edge.workspace_id)
        .bind(&edge.from_task_id)
        .bind(&edge.to_task_id)
        .bind(edge.kind.as_str())
        .bind(&edge.condition)
        .bind(fmt_dt(edge.created_at))
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(edge)
    }

    pub async fn list_edges(&self, workspace_id: &str) -> LokiroResult<Vec<TaskEdge>> {
        let rows = sqlx::query(
            "SELECT * FROM task_edges WHERE workspace_id = ? ORDER BY created_at ASC",
        )
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        rows.iter().map(row_to_edge).collect()
    }

    pub async fn delete_edge(&self, edge_id: &str) -> LokiroResult<()> {
        let res = sqlx::query("DELETE FROM task_edges WHERE id = ?")
            .bind(edge_id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        if res.rows_affected() == 0 {
            return Err(LokiroError::NotFound(format!("edge '{edge_id}'")));
        }
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Workflow Runs, RunSteps & Wave Progression
    // -------------------------------------------------------------------------

    /// Persists a new [`WorkflowRun`], materializes its [`RunStep`]s across waves, provisions
    /// compiled [`DiscussionChannel`]s, marks wave 0 tasks `Ready`, and records audit events.
    pub async fn start_run(
        &self,
        workspace_id: &str,
        plan: CompiledPlan,
        triggered_by: &str,
    ) -> LokiroResult<(WorkflowRun, Vec<RunStep>, Vec<DiscussionChannel>)> {
        if plan.has_errors {
            return Err(LokiroError::Validation(
                "cannot start workflow run from a compiled plan containing errors".to_string(),
            ));
        }

        let now = Utc::now();
        let run_id = Uuid::new_v4().to_string();
        let entry_set: HashSet<&str> = plan.entry_task_ids.iter().map(String::as_str).collect();
        let compiled_plan_json = serde_json::to_string(&plan)
            .map_err(|e| LokiroError::Internal(e.to_string()))?;

        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<(
            WorkflowRun,
            Vec<RunStep>,
            Vec<DiscussionChannel>,
            Vec<AuditEvent>,
        )> = async {
            let run = WorkflowRun {
                id: run_id.clone(),
                workspace_id: workspace_id.to_string(),
                plan_hash: plan.plan_hash.clone(),
                compiled_plan: plan.clone(),
                status: if plan.waves.is_empty() {
                    RunStatus::Completed
                } else {
                    RunStatus::Running
                },
                current_wave: 0,
                triggered_by: triggered_by.to_string(),
                started_at: Some(now),
                finished_at: if plan.waves.is_empty() { Some(now) } else { None },
                created_at: now,
            };

            sqlx::query(
                r#"
                INSERT INTO workflow_runs
                    (id, workspace_id, plan_hash, compiled_plan_json, status, current_wave, triggered_by, started_at, finished_at, created_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&run.id)
            .bind(&run.workspace_id)
            .bind(&run.plan_hash)
            .bind(compiled_plan_json)
            .bind(run.status.as_str())
            .bind(run.current_wave as i64)
            .bind(&run.triggered_by)
            .bind(run.started_at.map(fmt_dt))
            .bind(run.finished_at.map(fmt_dt))
            .bind(fmt_dt(run.created_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let mut steps = Vec::new();
            for wave in &plan.waves {
                for lane in &wave.lanes {
                    let task_row = sqlx::query("SELECT status FROM tasks WHERE id = ? AND workspace_id = ?")
                        .bind(&lane.task_id)
                        .bind(workspace_id)
                        .fetch_optional(&mut *conn)
                        .await
                        .map_err(map_sqlx_err)?
                        .ok_or_else(|| LokiroError::NotFound(format!("task '{}'", lane.task_id)))?;
                    let current_status =
                        TaskStatus::from_str(task_row.get::<String, _>("status").as_str())?;

                    let is_already_done =
                        current_status == TaskStatus::Done && !entry_set.contains(lane.task_id.as_str());
                    let step_status = if is_already_done {
                        TaskStatus::Done
                    } else if wave.wave_index == 0 {
                        TaskStatus::Ready
                    } else {
                        TaskStatus::Blocked
                    };

                    if step_status == TaskStatus::Ready {
                        sqlx::query(
                            r#"
                            UPDATE tasks
                            SET status = 'ready', assigned_agent_id = NULL, version = version + 1, updated_at = ?
                            WHERE id = ? AND workspace_id = ?
                            "#,
                        )
                        .bind(fmt_dt(now))
                        .bind(&lane.task_id)
                        .bind(workspace_id)
                        .execute(&mut *conn)
                        .await
                        .map_err(map_sqlx_err)?;
                    }

                    let step = RunStep {
                        id: Uuid::new_v4().to_string(),
                        run_id: run_id.clone(),
                        task_id: lane.task_id.clone(),
                        wave_index: wave.wave_index,
                        lane_index: lane.lane_index,
                        agent_id: None,
                        status: step_status,
                        worktree_path: None,
                        diff_summary: None,
                        handoff_summary: None,
                        error_message: None,
                        started_at: None,
                        finished_at: if is_already_done { Some(now) } else { None },
                    };

                    sqlx::query(
                        r#"
                        INSERT INTO run_steps
                            (id, run_id, task_id, wave_index, lane_index, agent_id, status,
                             worktree_path, diff_summary, handoff_summary, error_message, started_at, finished_at)
                        VALUES (?, ?, ?, ?, ?, NULL, ?, NULL, NULL, NULL, NULL, NULL, ?)
                        "#,
                    )
                    .bind(&step.id)
                    .bind(&step.run_id)
                    .bind(&step.task_id)
                    .bind(step.wave_index as i64)
                    .bind(step.lane_index as i64)
                    .bind(step.status.as_str())
                    .bind(step.finished_at.map(fmt_dt))
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;

                    steps.push(step);
                }
            }

            let mut channels = Vec::new();
            for spec in &plan.channels {
                let channel = DiscussionChannel {
                    id: Uuid::new_v4().to_string(),
                    workspace_id: workspace_id.to_string(),
                    run_id: Some(run_id.clone()),
                    name: spec.name.clone(),
                    topic: spec.topic.clone(),
                    participant_task_ids: spec.participant_task_ids.clone(),
                    message_budget: spec.message_budget,
                    created_at: now,
                };
                let participants_json = serde_json::to_string(&channel.participant_task_ids)
                    .map_err(|e| LokiroError::Internal(e.to_string()))?;
                sqlx::query(
                    r#"
                    INSERT INTO discussion_channels
                        (id, workspace_id, run_id, name, topic, participant_task_ids_json, message_budget, created_at)
                    VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                    "#,
                )
                .bind(&channel.id)
                .bind(&channel.workspace_id)
                .bind(&channel.run_id)
                .bind(&channel.name)
                .bind(&channel.topic)
                .bind(participants_json)
                .bind(i64::from(channel.message_budget))
                .bind(fmt_dt(channel.created_at))
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
                channels.push(channel);
            }

            let mut events = Vec::new();
            events.push(
                insert_audit_tx(
                    &mut conn,
                    workspace_id,
                    Some(&run.id),
                    None,
                    None,
                    "run.started",
                    triggered_by,
                    json!({
                        "plan_hash": run.plan_hash,
                        "wave_count": plan.waves.len(),
                        "task_count": plan.included_task_ids.len(),
                    }),
                )
                .await?,
            );

            if !plan.waves.is_empty() {
                events.push(
                    insert_audit_tx(
                        &mut conn,
                        workspace_id,
                        Some(&run.id),
                        None,
                        None,
                        "run.wave_started",
                        triggered_by,
                        json!({ "wave_index": 0 }),
                    )
                    .await?,
                );
            }

            Ok((run, steps, channels, events))
        }
        .await;

        match res {
            Ok((run, _steps, channels, events)) => {
                commit_tx(conn).await?;
                self.broadcast_events(events);
                // In case wave 0 consisted exclusively of already-done non-entry tasks, advance automatically.
                let updated_run = self.advance_run_waves(&run.id).await?;
                let updated_steps = self.list_run_steps(&run.id).await?;
                Ok((updated_run, updated_steps, channels))
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn get_run(&self, run_id: &str) -> LokiroResult<WorkflowRun> {
        let row = sqlx::query("SELECT * FROM workflow_runs WHERE id = ?")
            .bind(run_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("workflow run '{run_id}'")))?;
        row_to_run(&row)
    }

    pub async fn list_runs(&self, workspace_id: &str) -> LokiroResult<Vec<WorkflowRun>> {
        let rows = sqlx::query(
            "SELECT * FROM workflow_runs WHERE workspace_id = ? ORDER BY created_at DESC",
        )
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        rows.iter().map(row_to_run).collect()
    }

    pub async fn list_run_steps(&self, run_id: &str) -> LokiroResult<Vec<RunStep>> {
        let rows = sqlx::query(
            "SELECT * FROM run_steps WHERE run_id = ? ORDER BY wave_index ASC, lane_index ASC",
        )
        .bind(run_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        rows.iter().map(row_to_run_step).collect()
    }

    pub async fn update_run_step_worktree(
        &self,
        run_id: &str,
        task_id: &str,
        worktree_path: &str,
    ) -> LokiroResult<()> {
        sqlx::query("UPDATE run_steps SET worktree_path = ? WHERE run_id = ? AND task_id = ?")
            .bind(worktree_path)
            .bind(run_id)
            .bind(task_id)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
        Ok(())
    }

    pub async fn update_run_status(
        &self,
        run_id: &str,
        new_status: RunStatus,
        actor: &str,
    ) -> LokiroResult<WorkflowRun> {
        let now = Utc::now();
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<(WorkflowRun, AuditEvent)> = async {
            let run = row_to_run(
                &sqlx::query("SELECT * FROM workflow_runs WHERE id = ?")
                    .bind(run_id)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?
                    .ok_or_else(|| LokiroError::NotFound(format!("workflow run '{run_id}'")))?,
            )?;

            let finished_at = matches!(
                new_status,
                RunStatus::Completed | RunStatus::Failed | RunStatus::Cancelled
            )
            .then_some(now);

            sqlx::query("UPDATE workflow_runs SET status = ?, finished_at = COALESCE(?, finished_at) WHERE id = ?")
                .bind(new_status.as_str())
                .bind(finished_at.map(fmt_dt))
                .bind(run_id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;

            let event_type = match new_status {
                RunStatus::Paused => "run.paused",
                RunStatus::Running => "run.resumed",
                RunStatus::Cancelled => "run.cancelled",
                RunStatus::Completed => "run.completed",
                RunStatus::Failed => "run.failed",
                _ => "run.status_changed",
            };

            let ev = insert_audit_tx(
                &mut conn,
                &run.workspace_id,
                Some(run_id),
                None,
                None,
                event_type,
                actor,
                json!({ "status": new_status }),
            )
            .await?;

            let updated = row_to_run(
                &sqlx::query("SELECT * FROM workflow_runs WHERE id = ?")
                    .bind(run_id)
                    .fetch_one(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?,
            )?;

            Ok((updated, ev))
        }
        .await;

        match res {
            Ok((updated, ev)) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev]);
                Ok(updated)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    /// Evaluates whether the active wave of `run_id` has completed and advances to the next wave
    /// (or completes the run if all waves are done).
    pub async fn advance_run_waves(&self, run_id: &str) -> LokiroResult<WorkflowRun> {
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<(WorkflowRun, Vec<AuditEvent>)> = async {
            let mut events = Vec::new();
            loop {
                let run = row_to_run(
                    &sqlx::query("SELECT * FROM workflow_runs WHERE id = ?")
                        .bind(run_id)
                        .fetch_optional(&mut *conn)
                        .await
                        .map_err(map_sqlx_err)?
                        .ok_or_else(|| LokiroError::NotFound(format!("workflow run '{run_id}'")))?,
                )?;

                if run.status != RunStatus::Running {
                    return Ok((run, events));
                }

                let step_rows = sqlx::query(
                    "SELECT * FROM run_steps WHERE run_id = ? ORDER BY wave_index ASC, lane_index ASC",
                )
                .bind(run_id)
                .fetch_all(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
                let steps: Vec<RunStep> = step_rows
                    .iter()
                    .map(row_to_run_step)
                    .collect::<LokiroResult<_>>()?;

                let wave_steps: Vec<&RunStep> = steps
                    .iter()
                    .filter(|s| s.wave_index == run.current_wave)
                    .collect();

                if wave_steps.iter().any(|s| s.status == TaskStatus::Failed) {
                    let now = Utc::now();
                    sqlx::query(
                        "UPDATE workflow_runs SET status = 'failed', finished_at = ? WHERE id = ?",
                    )
                    .bind(fmt_dt(now))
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
                            "run.failed",
                            "system",
                            json!({ "wave_index": run.current_wave }),
                        )
                        .await?,
                    );
                    let updated = row_to_run(
                        &sqlx::query("SELECT * FROM workflow_runs WHERE id = ?")
                            .bind(run_id)
                            .fetch_one(&mut *conn)
                            .await
                            .map_err(map_sqlx_err)?,
                    )?;
                    return Ok((updated, events));
                }

                if !wave_steps.is_empty() && !wave_steps.iter().all(|s| s.status == TaskStatus::Done)
                {
                    return Ok((run, events));
                }

                let next_wave = run.current_wave + 1;
                if next_wave >= run.compiled_plan.waves.len() {
                    let now = Utc::now();
                    sqlx::query(
                        "UPDATE workflow_runs SET status = 'completed', finished_at = ? WHERE id = ?",
                    )
                    .bind(fmt_dt(now))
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
                            "run.completed",
                            "system",
                            json!({ "total_waves": run.compiled_plan.waves.len() }),
                        )
                        .await?,
                    );
                    let updated = row_to_run(
                        &sqlx::query("SELECT * FROM workflow_runs WHERE id = ?")
                            .bind(run_id)
                            .fetch_one(&mut *conn)
                            .await
                            .map_err(map_sqlx_err)?,
                    )?;
                    return Ok((updated, events));
                }

                let now = Utc::now();
                sqlx::query("UPDATE workflow_runs SET current_wave = ? WHERE id = ?")
                    .bind(next_wave as i64)
                    .bind(run_id)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;

                for step in steps.iter().filter(|s| s.wave_index == next_wave) {
                    if step.status == TaskStatus::Done {
                        continue;
                    }
                    sqlx::query("UPDATE run_steps SET status = 'ready' WHERE id = ? AND status IN ('blocked', 'backlog')")
                        .bind(&step.id)
                        .execute(&mut *conn)
                        .await
                        .map_err(map_sqlx_err)?;
                    sqlx::query(
                        "UPDATE tasks SET status = 'ready', assigned_agent_id = NULL, version = version + 1, updated_at = ? WHERE id = ?",
                    )
                    .bind(fmt_dt(now))
                    .bind(&step.task_id)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                }

                events.push(
                    insert_audit_tx(
                        &mut conn,
                        &run.workspace_id,
                        Some(run_id),
                        None,
                        None,
                        "run.wave_started",
                        "system",
                        json!({ "wave_index": next_wave }),
                    )
                    .await?,
                );
            }
        }
        .await;

        match res {
            Ok((run, events)) => {
                commit_tx(conn).await?;
                self.broadcast_events(events);
                Ok(run)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn list_ready_tasks(
        &self,
        workspace_id: &str,
        run_id: Option<&str>,
        preferred_provider: Option<AgentProvider>,
        limit: Option<usize>,
    ) -> LokiroResult<Vec<TaskNode>> {
        let mut tasks = if let Some(rid) = run_id {
            let rows = sqlx::query(
                r#"
                SELECT t.*
                FROM tasks t
                INNER JOIN run_steps rs ON rs.task_id = t.id
                WHERE t.workspace_id = ?
                  AND rs.run_id = ?
                  AND rs.status = 'ready'
                  AND t.status = 'ready'
                ORDER BY t.priority DESC, t.created_at ASC
                "#,
            )
            .bind(workspace_id)
            .bind(rid)
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?;
            rows.iter()
                .map(row_to_task)
                .collect::<LokiroResult<Vec<_>>>()?
        } else {
            self.list_tasks(workspace_id, Some(TaskStatus::Ready))
                .await?
        };

        if let Some(prov) = preferred_provider {
            tasks.retain(|t| t.preferred_provider.is_none() || t.preferred_provider == Some(prov));
        }
        if let Some(lim) = limit {
            tasks.truncate(lim);
        }
        Ok(tasks)
    }

    /// Atomically claims a `Ready` task (and optional `RunStep`) inside a single `BEGIN IMMEDIATE`
    /// SQLite transaction, enforcing upstream readiness and non-overlapping active `file_leases`.
    pub async fn claim_task_atomic(
        &self,
        workspace_id: &str,
        run_id: Option<&str>,
        task_id: &str,
        agent_id: &str,
        lease_ttl_seconds: Option<u64>,
    ) -> LokiroResult<ClaimedTaskResult> {
        let now = Utc::now();
        let ttl_secs = lease_ttl_seconds.unwrap_or(300).clamp(1, 3600) as i64;
        let expires_at = now + ChronoDuration::seconds(ttl_secs);

        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<ClaimedTaskResult> = async {
            // 1. Verify Agent Registration
            let agent_row = sqlx::query(
                "SELECT * FROM agents WHERE id = ? AND workspace_id = ?",
            )
            .bind(agent_id)
            .bind(workspace_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("agent '{agent_id}'")))?;
            let agent = row_to_agent(&agent_row)?;
            if !matches!(agent.status, AgentStatus::Idle | AgentStatus::Busy) {
                return Err(LokiroError::Conflict(format!(
                    "agent '{agent_id}' is {:?} and cannot claim tasks",
                    agent.status
                )));
            }

            // 2. Verify Run + RunStep readiness if run_id is provided
            let mut ignored_upstream_tasks: HashSet<String> = HashSet::new();
            if let Some(rid) = run_id {
                let run_row = sqlx::query(
                    "SELECT * FROM workflow_runs WHERE id = ? AND workspace_id = ?",
                )
                .bind(rid)
                .bind(workspace_id)
                .fetch_optional(&mut *conn)
                .await
                .map_err(map_sqlx_err)?
                .ok_or_else(|| LokiroError::NotFound(format!("workflow run '{rid}'")))?;
                let run = row_to_run(&run_row)?;
                if run.status != RunStatus::Running {
                    return Err(LokiroError::Conflict(format!(
                        "workflow run '{rid}' is {:?}, not running",
                        run.status
                    )));
                }
                for diag in &run.compiled_plan.diagnostics {
                    if diag.code == "UNMET_UPSTREAM_IGNORED" && diag.task_ids.len() >= 2 {
                        ignored_upstream_tasks.insert(diag.task_ids[1].clone());
                    }
                }

                let step_row = sqlx::query(
                    "SELECT * FROM run_steps WHERE run_id = ? AND task_id = ?",
                )
                .bind(rid)
                .bind(task_id)
                .fetch_optional(&mut *conn)
                .await
                .map_err(map_sqlx_err)?
                .ok_or_else(|| {
                    LokiroError::NotFound(format!("run step for task '{task_id}' in run '{rid}'"))
                })?;
                let step = row_to_run_step(&step_row)?;
                if step.status != TaskStatus::Ready || step.agent_id.is_some() {
                    return Err(LokiroError::Conflict(format!(
                        "run step for task '{task_id}' is not ready (status: {:?})",
                        step.status
                    )));
                }
            }

            // 3. Verify Task is Ready & unassigned
            let task_row = sqlx::query(
                "SELECT * FROM tasks WHERE id = ? AND workspace_id = ?",
            )
            .bind(task_id)
            .bind(workspace_id)
            .fetch_optional(&mut *conn)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("task '{task_id}'")))?;
            let task = row_to_task(&task_row)?;

            if task.status != TaskStatus::Ready || task.assigned_agent_id.is_some() {
                return Err(LokiroError::Conflict(format!(
                    "task '{task_id}' is not ready for claiming (status: {:?})",
                    task.status
                )));
            }

            // 4. Verify zero unmet hard_dependency / artifact_handoff upstream tasks
            if !ignored_upstream_tasks.contains(task_id) {
                let unmet_rows = sqlx::query(
                    r#"
                    SELECT t.id, t.status
                    FROM task_edges e
                    INNER JOIN tasks t ON t.id = e.from_task_id
                    WHERE e.workspace_id = ?
                      AND e.to_task_id = ?
                      AND e.kind IN ('hard_dependency', 'artifact_handoff')
                      AND t.status <> 'done'
                    "#,
                )
                .bind(workspace_id)
                .bind(task_id)
                .fetch_all(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;

                if let Some(unmet) = unmet_rows.first() {
                    let uid: String = unmet.get("id");
                    return Err(LokiroError::Conflict(format!(
                        "task '{task_id}' has unmet upstream dependency '{uid}'"
                    )));
                }
            }

            // 5. Verify no overlapping active file_leases and acquire lease(s) for SharedLock
            let mut acquired_leases = Vec::new();
            if task.isolation_mode == IsolationMode::SharedLock {
                let claim_patterns: Vec<String> = if task.write_scope.is_empty() {
                    vec!["**/*".to_string()]
                } else {
                    task.write_scope
                        .iter()
                        .map(|p| normalize_scope_pattern(p))
                        .collect()
                };

                let active_rows = sqlx::query(
                    r#"
                    SELECT * FROM file_leases
                    WHERE workspace_id = ?
                      AND task_id <> ?
                      AND released_at IS NULL
                      AND expires_at > ?
                    "#,
                )
                .bind(workspace_id)
                .bind(task_id)
                .bind(fmt_dt(now))
                .fetch_all(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;

                for row in &active_rows {
                    let lease = row_to_lease(row)?;
                    if scopes_overlap(&claim_patterns, &[lease.glob_pattern.clone()]) {
                        return Err(LokiroError::LeaseDenied(format!(
                            "write_scope {:?} overlaps active lease '{}' held by agent '{}' on task '{}'",
                            claim_patterns, lease.glob_pattern, lease.agent_id, lease.task_id
                        )));
                    }
                }

                for pattern in claim_patterns {
                    let lease = FileLease {
                        id: Uuid::new_v4().to_string(),
                        workspace_id: workspace_id.to_string(),
                        run_id: run_id.map(ToOwned::to_owned),
                        task_id: task_id.to_string(),
                        agent_id: agent_id.to_string(),
                        glob_pattern: pattern,
                        exclusive: true,
                        acquired_at: now,
                        expires_at,
                    };
                    sqlx::query(
                        r#"
                        INSERT INTO file_leases
                            (id, workspace_id, run_id, task_id, agent_id, glob_pattern, exclusive, acquired_at, expires_at, released_at)
                        VALUES (?, ?, ?, ?, ?, ?, 1, ?, ?, NULL)
                        "#,
                    )
                    .bind(&lease.id)
                    .bind(&lease.workspace_id)
                    .bind(&lease.run_id)
                    .bind(&lease.task_id)
                    .bind(&lease.agent_id)
                    .bind(&lease.glob_pattern)
                    .bind(fmt_dt(lease.acquired_at))
                    .bind(fmt_dt(lease.expires_at))
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                    acquired_leases.push(lease);
                }
            }

            // 6. Atomic state transition
            let upd_task = sqlx::query(
                r#"
                UPDATE tasks
                SET status = 'claimed', assigned_agent_id = ?, version = version + 1, updated_at = ?
                WHERE id = ? AND workspace_id = ? AND status = 'ready' AND assigned_agent_id IS NULL
                "#,
            )
            .bind(agent_id)
            .bind(fmt_dt(now))
            .bind(task_id)
            .bind(workspace_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            if upd_task.rows_affected() != 1 {
                return Err(LokiroError::Conflict(format!(
                    "task '{task_id}' was claimed concurrently"
                )));
            }

            let updated_step = if let Some(rid) = run_id {
                let upd_step = sqlx::query(
                    r#"
                    UPDATE run_steps
                    SET status = 'running', agent_id = ?, started_at = ?
                    WHERE run_id = ? AND task_id = ? AND status = 'ready' AND agent_id IS NULL
                    "#,
                )
                .bind(agent_id)
                .bind(fmt_dt(now))
                .bind(rid)
                .bind(task_id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;

                if upd_step.rows_affected() != 1 {
                    return Err(LokiroError::Conflict(format!(
                        "run step for task '{task_id}' was claimed concurrently"
                    )));
                }

                let step_row = sqlx::query(
                    "SELECT * FROM run_steps WHERE run_id = ? AND task_id = ?",
                )
                .bind(rid)
                .bind(task_id)
                .fetch_one(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
                Some(row_to_run_step(&step_row)?)
            } else {
                None
            };

            sqlx::query(
                "UPDATE agents SET status = 'busy', current_task_id = ?, last_heartbeat_at = ? WHERE id = ?",
            )
            .bind(task_id)
            .bind(fmt_dt(now))
            .bind(agent_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let updated_task = row_to_task(
                &sqlx::query("SELECT * FROM tasks WHERE id = ?")
                    .bind(task_id)
                    .fetch_one(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?,
            )?;

            let ev = insert_audit_tx(
                &mut conn,
                workspace_id,
                run_id,
                Some(task_id),
                Some(agent_id),
                "task.claimed",
                &format!("agent:{agent_id}"),
                json!({
                    "isolation_mode": updated_task.isolation_mode,
                    "leases_acquired": acquired_leases.len(),
                }),
            )
            .await?;

            Ok(ClaimedTaskResult {
                task: updated_task,
                run_step: updated_step,
                leases: acquired_leases,
                audit_event: ev,
            })
        }
        .await;

        match res {
            Ok(claimed) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![claimed.audit_event.clone()]);
                Ok(claimed)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn claim_next_ready_task(
        &self,
        workspace_id: &str,
        run_id: Option<&str>,
        agent_id: &str,
        preferred_provider: Option<AgentProvider>,
        lease_ttl_seconds: Option<u64>,
    ) -> LokiroResult<Option<ClaimedTaskResult>> {
        let ready = self
            .list_ready_tasks(workspace_id, run_id, preferred_provider, None)
            .await?;

        for candidate in ready {
            match self
                .claim_task_atomic(
                    workspace_id,
                    run_id,
                    &candidate.id,
                    agent_id,
                    lease_ttl_seconds,
                )
                .await
            {
                Ok(claimed) => return Ok(Some(claimed)),
                Err(LokiroError::Conflict(_)) | Err(LokiroError::LeaseDenied(_)) => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(None)
    }

    pub async fn report_task_progress(
        &self,
        workspace_id: &str,
        run_id: Option<&str>,
        task_id: &str,
        agent_id: &str,
        percent: Option<u8>,
        message: &str,
    ) -> LokiroResult<AuditEvent> {
        let now = Utc::now();
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<AuditEvent> = async {
            sqlx::query(
                "UPDATE tasks SET status = 'running', updated_at = ? WHERE id = ? AND workspace_id = ? AND status = 'claimed'",
            )
            .bind(fmt_dt(now))
            .bind(task_id)
            .bind(workspace_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            sqlx::query("UPDATE agents SET last_heartbeat_at = ? WHERE id = ?")
                .bind(fmt_dt(now))
                .bind(agent_id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;

            insert_audit_tx(
                &mut conn,
                workspace_id,
                run_id,
                Some(task_id),
                Some(agent_id),
                "task.progress",
                &format!("agent:{agent_id}"),
                json!({ "percent": percent, "message": message }),
            )
            .await
        }
        .await;

        match res {
            Ok(ev) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev.clone()]);
                Ok(ev)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn submit_task_handoff(
        &self,
        workspace_id: &str,
        run_id: Option<&str>,
        task_id: &str,
        agent_id: &str,
        handoff_summary: &str,
        diff_summary: Option<&str>,
        requires_approval: bool,
    ) -> LokiroResult<HandoffResult> {
        let now = Utc::now();
        let mut conn = begin_immediate(&self.pool).await?;

        let res: LokiroResult<(HandoffResult, Vec<AuditEvent>)> = async {
            let task = row_to_task(
                &sqlx::query("SELECT * FROM tasks WHERE id = ? AND workspace_id = ?")
                    .bind(task_id)
                    .bind(workspace_id)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?
                    .ok_or_else(|| LokiroError::NotFound(format!("task '{task_id}'")))?,
            )?;

            let needs_approval = requires_approval
                || matches!(
                    task.approval_policy,
                    ApprovalPolicy::OnComplete | ApprovalPolicy::Always
                );
            let next_status = if needs_approval {
                TaskStatus::InReview
            } else {
                TaskStatus::Done
            };

            sqlx::query(
                "UPDATE tasks SET status = ?, version = version + 1, updated_at = ? WHERE id = ?",
            )
            .bind(next_status.as_str())
            .bind(fmt_dt(now))
            .bind(task_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            if let Some(rid) = run_id {
                sqlx::query(
                    r#"
                    UPDATE run_steps
                    SET status = ?, handoff_summary = ?, diff_summary = COALESCE(?, diff_summary), finished_at = ?
                    WHERE run_id = ? AND task_id = ?
                    "#,
                )
                .bind(next_status.as_str())
                .bind(handoff_summary)
                .bind(diff_summary)
                .bind(if needs_approval { None } else { Some(fmt_dt(now)) })
                .bind(rid)
                .bind(task_id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
            }

            sqlx::query(
                "UPDATE file_leases SET released_at = ? WHERE task_id = ? AND agent_id = ? AND released_at IS NULL",
            )
            .bind(fmt_dt(now))
            .bind(task_id)
            .bind(agent_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            sqlx::query(
                "UPDATE agents SET status = 'idle', current_task_id = NULL, last_heartbeat_at = ? WHERE id = ?",
            )
            .bind(fmt_dt(now))
            .bind(agent_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let mut events = Vec::new();
            events.push(
                insert_audit_tx(
                    &mut conn,
                    workspace_id,
                    run_id,
                    Some(task_id),
                    Some(agent_id),
                    "task.handoff",
                    &format!("agent:{agent_id}"),
                    json!({
                        "status": next_status,
                        "handoff_summary": handoff_summary,
                        "diff_summary": diff_summary,
                    }),
                )
                .await?,
            );

            let mut approval_id = None;
            let mut unlocked = Vec::new();

            if needs_approval {
                let approval = ApprovalRequest {
                    id: Uuid::new_v4().to_string(),
                    workspace_id: workspace_id.to_string(),
                    run_id: run_id.map(ToOwned::to_owned),
                    task_id: Some(task_id.to_string()),
                    agent_id: Some(agent_id.to_string()),
                    kind: ApprovalKind::TaskCompletion,
                    title: format!("Review completion of '{}'", task.title),
                    description: handoff_summary.to_string(),
                    payload: json!({
                        "handoff_summary": handoff_summary,
                        "diff_summary": diff_summary,
                    }),
                    status: ApprovalStatus::Pending,
                    decided_by: None,
                    decision_note: None,
                    created_at: now,
                    decided_at: None,
                };
                insert_approval_tx(&mut conn, &approval).await?;
                events.push(
                    insert_audit_tx(
                        &mut conn,
                        workspace_id,
                        run_id,
                        Some(task_id),
                        Some(agent_id),
                        "approval.requested",
                        &format!("agent:{agent_id}"),
                        json!({ "approval_id": approval.id, "kind": approval.kind }),
                    )
                    .await?,
                );
                approval_id = Some(approval.id);
            } else if run_id.is_none() {
                unlocked = unlock_ready_downstream_tx(&mut conn, workspace_id, task_id, now).await?;
            } else {
                events.push(
                    insert_audit_tx(
                        &mut conn,
                        workspace_id,
                        run_id,
                        Some(task_id),
                        Some(agent_id),
                        "run.step_completed",
                        &format!("agent:{agent_id}"),
                        json!({ "diff_summary": diff_summary }),
                    )
                    .await?,
                );
            }

            Ok((
                HandoffResult {
                    task_status: next_status,
                    unlocked_downstream_task_ids: unlocked,
                    approval_id,
                },
                events,
            ))
        }
        .await;

        match res {
            Ok((mut handoff, events)) => {
                commit_tx(conn).await?;
                self.broadcast_events(events);
                if let Some(rid) = run_id
                    && !matches!(handoff.task_status, TaskStatus::InReview)
                {
                    let prev_wave = self.get_run(rid).await?.current_wave;
                    let updated_run = self.advance_run_waves(rid).await?;
                    if updated_run.current_wave > prev_wave {
                        let steps = self.list_run_steps(rid).await?;
                        handoff.unlocked_downstream_task_ids = steps
                            .into_iter()
                            .filter(|s| {
                                s.wave_index == updated_run.current_wave
                                    && s.status == TaskStatus::Ready
                            })
                            .map(|s| s.task_id)
                            .collect();
                    }
                }
                Ok(handoff)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn release_or_fail_task(
        &self,
        workspace_id: &str,
        run_id: Option<&str>,
        task_id: &str,
        agent_id: &str,
        fail: bool,
        reason: &str,
    ) -> LokiroResult<(TaskStatus, Vec<String>)> {
        let now = Utc::now();
        let mut conn = begin_immediate(&self.pool).await?;

        let res: LokiroResult<(TaskStatus, Vec<String>, AuditEvent)> = async {
            let next_status = if fail {
                TaskStatus::Failed
            } else {
                TaskStatus::Ready
            };

            let lease_rows = sqlx::query(
                "SELECT id FROM file_leases WHERE task_id = ? AND agent_id = ? AND released_at IS NULL",
            )
            .bind(task_id)
            .bind(agent_id)
            .fetch_all(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;
            let released_ids: Vec<String> = lease_rows.iter().map(|r| r.get("id")).collect();

            sqlx::query(
                "UPDATE file_leases SET released_at = ? WHERE task_id = ? AND agent_id = ? AND released_at IS NULL",
            )
            .bind(fmt_dt(now))
            .bind(task_id)
            .bind(agent_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            sqlx::query(
                r#"
                UPDATE tasks
                SET status = ?, assigned_agent_id = NULL, version = version + 1, updated_at = ?
                WHERE id = ? AND workspace_id = ?
                "#,
            )
            .bind(next_status.as_str())
            .bind(fmt_dt(now))
            .bind(task_id)
            .bind(workspace_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            if let Some(rid) = run_id {
                if fail {
                    sqlx::query(
                        "UPDATE run_steps SET status = 'failed', error_message = ?, finished_at = ? WHERE run_id = ? AND task_id = ?",
                    )
                    .bind(reason)
                    .bind(fmt_dt(now))
                    .bind(rid)
                    .bind(task_id)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                } else {
                    sqlx::query(
                        "UPDATE run_steps SET status = 'ready', agent_id = NULL, started_at = NULL WHERE run_id = ? AND task_id = ?",
                    )
                    .bind(rid)
                    .bind(task_id)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                }
            }

            sqlx::query(
                "UPDATE agents SET status = 'idle', current_task_id = NULL, last_heartbeat_at = ? WHERE id = ?",
            )
            .bind(fmt_dt(now))
            .bind(agent_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let ev = insert_audit_tx(
                &mut conn,
                workspace_id,
                run_id,
                Some(task_id),
                Some(agent_id),
                if fail { "task.failed" } else { "task.released" },
                &format!("agent:{agent_id}"),
                json!({ "reason": reason, "released_lease_ids": released_ids }),
            )
            .await?;

            Ok((next_status, released_ids, ev))
        }
        .await;

        match res {
            Ok((status, released, ev)) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev]);
                if fail && let Some(rid) = run_id {
                    let _ = self.advance_run_waves(rid).await?;
                }
                Ok((status, released))
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    // -------------------------------------------------------------------------
    // Agents
    // -------------------------------------------------------------------------

    pub async fn register_agent(&self, agent: AgentInfo) -> LokiroResult<AgentInfo> {
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<AuditEvent> = async {
            let caps_json = serde_json::to_string(&agent.capabilities)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;
            let meta_json = serde_json::to_string(&agent.metadata)
                .map_err(|e| LokiroError::Internal(e.to_string()))?;

            sqlx::query(
                r#"
                INSERT INTO agents (
                    id, workspace_id, name, provider, transport, status,
                    capabilities_json, current_task_id, last_heartbeat_at, metadata_json, registered_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT(id) DO UPDATE SET
                    name = excluded.name,
                    provider = excluded.provider,
                    transport = excluded.transport,
                    status = excluded.status,
                    capabilities_json = excluded.capabilities_json,
                    last_heartbeat_at = excluded.last_heartbeat_at,
                    metadata_json = excluded.metadata_json
                "#,
            )
            .bind(&agent.id)
            .bind(&agent.workspace_id)
            .bind(&agent.name)
            .bind(agent.provider.as_str())
            .bind(agent.transport.as_str())
            .bind(agent.status.as_str())
            .bind(caps_json)
            .bind(&agent.current_task_id)
            .bind(fmt_dt(agent.last_heartbeat_at))
            .bind(meta_json)
            .bind(fmt_dt(agent.registered_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            insert_audit_tx(
                &mut conn,
                &agent.workspace_id,
                None,
                None,
                Some(&agent.id),
                "agent.registered",
                &format!("agent:{}", agent.id),
                json!({
                    "name": agent.name,
                    "provider": agent.provider,
                    "transport": agent.transport,
                }),
            )
            .await
        }
        .await;

        match res {
            Ok(ev) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev]);
                Ok(agent)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn get_agent(&self, agent_id: &str) -> LokiroResult<AgentInfo> {
        let row = sqlx::query("SELECT * FROM agents WHERE id = ?")
            .bind(agent_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("agent '{agent_id}'")))?;
        row_to_agent(&row)
    }

    pub async fn list_agents(&self, workspace_id: &str) -> LokiroResult<Vec<AgentInfo>> {
        let rows = sqlx::query(
            "SELECT * FROM agents WHERE workspace_id = ? ORDER BY registered_at ASC",
        )
        .bind(workspace_id)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        rows.iter().map(row_to_agent).collect()
    }

    pub async fn heartbeat_agent(
        &self,
        agent_id: &str,
        status: Option<AgentStatus>,
        extend_lease_ids: &[String],
        extend_ttl_seconds: Option<u64>,
    ) -> LokiroResult<(AgentInfo, Vec<String>)> {
        let now = Utc::now();
        let new_expires =
            now + ChronoDuration::seconds(extend_ttl_seconds.unwrap_or(300).clamp(1, 3600) as i64);

        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<(AgentInfo, Vec<String>)> = async {
            let mut agent = row_to_agent(
                &sqlx::query("SELECT * FROM agents WHERE id = ?")
                    .bind(agent_id)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?
                    .ok_or_else(|| LokiroError::NotFound(format!("agent '{agent_id}'")))?,
            )?;

            if let Some(st) = status {
                agent.status = st;
            }
            agent.last_heartbeat_at = now;

            sqlx::query("UPDATE agents SET status = ?, last_heartbeat_at = ? WHERE id = ?")
                .bind(agent.status.as_str())
                .bind(fmt_dt(now))
                .bind(agent_id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;

            let mut extended = Vec::new();
            for lid in extend_lease_ids {
                let r = sqlx::query(
                    "UPDATE file_leases SET expires_at = ? WHERE id = ? AND agent_id = ? AND released_at IS NULL",
                )
                .bind(fmt_dt(new_expires))
                .bind(lid)
                .bind(agent_id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;
                if r.rows_affected() == 1 {
                    extended.push(lid.clone());
                }
            }

            Ok((agent, extended))
        }
        .await;

        match res {
            Ok(out) => {
                commit_tx(conn).await?;
                Ok(out)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    // -------------------------------------------------------------------------
    // File Leases
    // -------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub async fn acquire_lease(
        &self,
        workspace_id: &str,
        run_id: Option<&str>,
        task_id: &str,
        agent_id: &str,
        glob_pattern: &str,
        exclusive: bool,
        ttl_seconds: u64,
    ) -> LokiroResult<FileLease> {
        let normalized = normalize_scope_pattern(glob_pattern);
        if normalized.split('/').any(|seg| seg == "..") {
            return Err(LokiroError::PolicyViolation(format!(
                "lease glob_pattern '{glob_pattern}' contains forbidden parent traversal"
            )));
        }

        let now = Utc::now();
        let expires_at = now + ChronoDuration::seconds(ttl_seconds.clamp(1, 3600) as i64);
        let mut conn = begin_immediate(&self.pool).await?;

        let res: LokiroResult<(FileLease, AuditEvent)> = async {
            // Idempotent renewal if same (task_id, agent_id, glob_pattern) is active
            let existing = sqlx::query(
                r#"
                SELECT * FROM file_leases
                WHERE workspace_id = ? AND task_id = ? AND agent_id = ? AND glob_pattern = ?
                  AND released_at IS NULL AND expires_at > ?
                "#,
            )
            .bind(workspace_id)
            .bind(task_id)
            .bind(agent_id)
            .bind(&normalized)
            .bind(fmt_dt(now))
            .fetch_optional(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            if let Some(row) = existing {
                let mut lease = row_to_lease(&row)?;
                lease.expires_at = expires_at;
                sqlx::query("UPDATE file_leases SET expires_at = ? WHERE id = ?")
                    .bind(fmt_dt(expires_at))
                    .bind(&lease.id)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                let ev = insert_audit_tx(
                    &mut conn,
                    workspace_id,
                    run_id,
                    Some(task_id),
                    Some(agent_id),
                    "lease.acquired",
                    &format!("agent:{agent_id}"),
                    json!({ "lease_id": lease.id, "glob_pattern": lease.glob_pattern, "renewed": true }),
                )
                .await?;
                return Ok((lease, ev));
            }

            let active_rows = sqlx::query(
                r#"
                SELECT * FROM file_leases
                WHERE workspace_id = ? AND task_id <> ? AND released_at IS NULL AND expires_at > ?
                "#,
            )
            .bind(workspace_id)
            .bind(task_id)
            .bind(fmt_dt(now))
            .fetch_all(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            for row in &active_rows {
                let other = row_to_lease(row)?;
                if (exclusive || other.exclusive)
                    && scopes_overlap(
                        std::slice::from_ref(&normalized),
                        std::slice::from_ref(&other.glob_pattern),
                    )
                {
                    return Err(LokiroError::LeaseDenied(format!(
                        "pattern '{normalized}' conflicts with active lease '{}' owned by agent '{}' on task '{}'",
                        other.glob_pattern, other.agent_id, other.task_id
                    )));
                }
            }

            let lease = FileLease {
                id: Uuid::new_v4().to_string(),
                workspace_id: workspace_id.to_string(),
                run_id: run_id.map(ToOwned::to_owned),
                task_id: task_id.to_string(),
                agent_id: agent_id.to_string(),
                glob_pattern: normalized,
                exclusive,
                acquired_at: now,
                expires_at,
            };

            sqlx::query(
                r#"
                INSERT INTO file_leases
                    (id, workspace_id, run_id, task_id, agent_id, glob_pattern, exclusive, acquired_at, expires_at, released_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, NULL)
                "#,
            )
            .bind(&lease.id)
            .bind(&lease.workspace_id)
            .bind(&lease.run_id)
            .bind(&lease.task_id)
            .bind(&lease.agent_id)
            .bind(&lease.glob_pattern)
            .bind(i64::from(lease.exclusive))
            .bind(fmt_dt(lease.acquired_at))
            .bind(fmt_dt(lease.expires_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let ev = insert_audit_tx(
                &mut conn,
                workspace_id,
                run_id,
                Some(task_id),
                Some(agent_id),
                "lease.acquired",
                &format!("agent:{agent_id}"),
                json!({
                    "lease_id": lease.id,
                    "glob_pattern": lease.glob_pattern,
                    "exclusive": lease.exclusive,
                }),
            )
            .await?;

            Ok((lease, ev))
        }
        .await;

        match res {
            Ok((lease, ev)) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev]);
                Ok(lease)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn release_lease(&self, lease_id: &str, actor: &str) -> LokiroResult<DateTime<Utc>> {
        let now = Utc::now();
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<AuditEvent> = async {
            let row = sqlx::query("SELECT * FROM file_leases WHERE id = ?")
                .bind(lease_id)
                .fetch_optional(&mut *conn)
                .await
                .map_err(map_sqlx_err)?
                .ok_or_else(|| LokiroError::NotFound(format!("file lease '{lease_id}'")))?;
            let lease = row_to_lease(&row)?;

            sqlx::query("UPDATE file_leases SET released_at = ? WHERE id = ? AND released_at IS NULL")
                .bind(fmt_dt(now))
                .bind(lease_id)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;

            insert_audit_tx(
                &mut conn,
                &lease.workspace_id,
                lease.run_id.as_deref(),
                Some(&lease.task_id),
                Some(&lease.agent_id),
                "lease.released",
                actor,
                json!({ "lease_id": lease_id, "glob_pattern": lease.glob_pattern }),
            )
            .await
        }
        .await;

        match res {
            Ok(ev) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev]);
                Ok(now)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn list_active_leases(&self, workspace_id: &str) -> LokiroResult<Vec<FileLease>> {
        let now = fmt_dt(Utc::now());
        let rows = sqlx::query(
            "SELECT * FROM file_leases WHERE workspace_id = ? AND released_at IS NULL AND expires_at > ? ORDER BY acquired_at ASC",
        )
        .bind(workspace_id)
        .bind(now)
        .fetch_all(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        rows.iter().map(row_to_lease).collect()
    }

    pub async fn expire_stale_leases(&self) -> LokiroResult<Vec<FileLease>> {
        let now = Utc::now();
        let now_str = fmt_dt(now);
        let mut conn = begin_immediate(&self.pool).await?;

        let res: LokiroResult<(Vec<FileLease>, Vec<AuditEvent>)> = async {
            let rows = sqlx::query(
                "SELECT * FROM file_leases WHERE released_at IS NULL AND expires_at <= ?",
            )
            .bind(&now_str)
            .fetch_all(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let mut expired = Vec::with_capacity(rows.len());
            let mut events = Vec::with_capacity(rows.len());
            for row in &rows {
                let lease = row_to_lease(row)?;
                sqlx::query("UPDATE file_leases SET released_at = ? WHERE id = ?")
                    .bind(&now_str)
                    .bind(&lease.id)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                events.push(
                    insert_audit_tx(
                        &mut conn,
                        &lease.workspace_id,
                        lease.run_id.as_deref(),
                        Some(&lease.task_id),
                        Some(&lease.agent_id),
                        "lease.expired",
                        "system",
                        json!({ "lease_id": lease.id, "glob_pattern": lease.glob_pattern }),
                    )
                    .await?,
                );
                expired.push(lease);
            }
            Ok((expired, events))
        }
        .await;

        match res {
            Ok((expired, events)) => {
                commit_tx(conn).await?;
                self.broadcast_events(events);
                Ok(expired)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    // -------------------------------------------------------------------------
    // Discussion Channels & Messages (including Human Director interjections)
    // -------------------------------------------------------------------------

    pub async fn create_channel(
        &self,
        channel: DiscussionChannel,
    ) -> LokiroResult<DiscussionChannel> {
        let participants_json = serde_json::to_string(&channel.participant_task_ids)
            .map_err(|e| LokiroError::Internal(e.to_string()))?;
        sqlx::query(
            r#"
            INSERT INTO discussion_channels
                (id, workspace_id, run_id, name, topic, participant_task_ids_json, message_budget, created_at)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&channel.id)
        .bind(&channel.workspace_id)
        .bind(&channel.run_id)
        .bind(&channel.name)
        .bind(&channel.topic)
        .bind(participants_json)
        .bind(i64::from(channel.message_budget))
        .bind(fmt_dt(channel.created_at))
        .execute(&self.pool)
        .await
        .map_err(map_sqlx_err)?;
        Ok(channel)
    }

    pub async fn get_channel(&self, channel_id: &str) -> LokiroResult<DiscussionChannel> {
        let row = sqlx::query("SELECT * FROM discussion_channels WHERE id = ?")
            .bind(channel_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("discussion channel '{channel_id}'")))?;
        row_to_channel(&row)
    }

    pub async fn list_channels(
        &self,
        workspace_id: &str,
        run_id: Option<&str>,
    ) -> LokiroResult<Vec<DiscussionChannel>> {
        let rows = if let Some(rid) = run_id {
            sqlx::query(
                "SELECT * FROM discussion_channels WHERE workspace_id = ? AND run_id = ? ORDER BY created_at ASC",
            )
            .bind(workspace_id)
            .bind(rid)
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        } else {
            sqlx::query(
                "SELECT * FROM discussion_channels WHERE workspace_id = ? ORDER BY created_at ASC",
            )
            .bind(workspace_id)
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        };
        rows.iter().map(row_to_channel).collect()
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn post_discussion_message(
        &self,
        channel_id: &str,
        sender_id: &str,
        sender_name: &str,
        sender_type: SenderType,
        task_id: Option<&str>,
        content: &str,
        reply_to_id: Option<&str>,
    ) -> LokiroResult<(DiscussionMessage, u32)> {
        let now = Utc::now();
        let mut conn = begin_immediate(&self.pool).await?;

        let res: LokiroResult<(DiscussionMessage, u32, AuditEvent)> = async {
            let channel = row_to_channel(
                &sqlx::query("SELECT * FROM discussion_channels WHERE id = ?")
                    .bind(channel_id)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?
                    .ok_or_else(|| {
                        LokiroError::NotFound(format!("discussion channel '{channel_id}'"))
                    })?,
            )?;

            let task = if let Some(tid) = task_id {
                let row = sqlx::query("SELECT * FROM tasks WHERE id = ?")
                    .bind(tid)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?
                    .ok_or_else(|| LokiroError::NotFound(format!("task '{tid}'")))?;
                Some(row_to_task(&row)?)
            } else {
                None
            };

            let channel_agent_count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM discussion_messages WHERE channel_id = ? AND sender_type = 'agent'",
            )
            .bind(channel_id)
            .fetch_one(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let task_run_count: i64 = if let Some(tid) = task_id {
                if let Some(ref rid) = channel.run_id {
                    sqlx::query_scalar(
                        r#"
                        SELECT COUNT(*)
                        FROM discussion_messages m
                        INNER JOIN discussion_channels c ON c.id = m.channel_id
                        WHERE c.run_id = ? AND m.task_id = ? AND m.sender_type = 'agent'
                        "#,
                    )
                    .bind(rid)
                    .bind(tid)
                    .fetch_one(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?
                } else {
                    sqlx::query_scalar(
                        "SELECT COUNT(*) FROM discussion_messages WHERE channel_id = ? AND task_id = ? AND sender_type = 'agent'",
                    )
                    .bind(channel_id)
                    .bind(tid)
                    .fetch_one(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?
                }
            } else {
                0
            };

            let remaining = can_post_message(
                &channel,
                task.as_ref(),
                sender_type,
                channel_agent_count as u32,
                task_run_count as u32,
            )?;

            let msg = DiscussionMessage {
                id: Uuid::new_v4().to_string(),
                channel_id: channel_id.to_string(),
                workspace_id: channel.workspace_id.clone(),
                sender_id: sender_id.to_string(),
                sender_name: sender_name.to_string(),
                sender_type,
                task_id: task_id.map(ToOwned::to_owned),
                content: content.to_string(),
                reply_to_id: reply_to_id.map(ToOwned::to_owned),
                created_at: now,
            };

            sqlx::query(
                r#"
                INSERT INTO discussion_messages
                    (id, channel_id, workspace_id, sender_id, sender_name, sender_type, task_id, content, reply_to_id, created_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&msg.id)
            .bind(&msg.channel_id)
            .bind(&msg.workspace_id)
            .bind(&msg.sender_id)
            .bind(&msg.sender_name)
            .bind(msg.sender_type.as_str())
            .bind(&msg.task_id)
            .bind(&msg.content)
            .bind(&msg.reply_to_id)
            .bind(fmt_dt(msg.created_at))
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            let ev = insert_audit_tx(
                &mut conn,
                &channel.workspace_id,
                channel.run_id.as_deref(),
                task_id,
                (sender_type == SenderType::Agent).then_some(sender_id),
                "discussion.message_posted",
                sender_id,
                json!({
                    "channel_id": channel_id,
                    "channel_name": channel.name,
                    "sender_type": sender_type,
                    "message_id": msg.id,
                }),
            )
            .await?;

            Ok((msg, remaining, ev))
        }
        .await;

        match res {
            Ok((msg, rem, ev)) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev]);
                Ok((msg, rem))
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    /// Posts a `[HUMAN DIRECTOR]` interjection message that bypasses agent message budgets.
    pub async fn post_human_interjection(
        &self,
        channel_id: &str,
        author_name: &str,
        content: &str,
        reply_to_id: Option<&str>,
    ) -> LokiroResult<DiscussionMessage> {
        let (msg, _) = self
            .post_discussion_message(
                channel_id,
                &format!("human:{author_name}"),
                author_name,
                SenderType::HumanDirector,
                None,
                content,
                reply_to_id,
            )
            .await?;
        Ok(msg)
    }

    pub async fn list_discussion_messages(
        &self,
        channel_id: &str,
        since: Option<DateTime<Utc>>,
        limit: Option<usize>,
    ) -> LokiroResult<Vec<DiscussionMessage>> {
        let lim = limit.unwrap_or(200) as i64;
        let rows = if let Some(ts) = since {
            sqlx::query(
                "SELECT * FROM discussion_messages WHERE channel_id = ? AND created_at > ? ORDER BY created_at ASC LIMIT ?",
            )
            .bind(channel_id)
            .bind(fmt_dt(ts))
            .bind(lim)
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        } else {
            sqlx::query(
                "SELECT * FROM discussion_messages WHERE channel_id = ? ORDER BY created_at ASC LIMIT ?",
            )
            .bind(channel_id)
            .bind(lim)
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        };
        rows.iter().map(row_to_message).collect()
    }

    // -------------------------------------------------------------------------
    // Approvals
    // -------------------------------------------------------------------------

    pub async fn create_approval(&self, req: ApprovalRequest) -> LokiroResult<ApprovalRequest> {
        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<AuditEvent> = async {
            insert_approval_tx(&mut conn, &req).await?;
            insert_audit_tx(
                &mut conn,
                &req.workspace_id,
                req.run_id.as_deref(),
                req.task_id.as_deref(),
                req.agent_id.as_deref(),
                "approval.requested",
                req.agent_id
                    .as_deref()
                    .map(|a| format!("agent:{a}"))
                    .unwrap_or_else(|| "system".to_string())
                    .as_str(),
                json!({
                    "approval_id": req.id,
                    "kind": req.kind,
                    "title": req.title,
                }),
            )
            .await
        }
        .await;

        match res {
            Ok(ev) => {
                commit_tx(conn).await?;
                self.broadcast_events(vec![ev]);
                Ok(req)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    pub async fn get_approval(&self, approval_id: &str) -> LokiroResult<ApprovalRequest> {
        let row = sqlx::query("SELECT * FROM approvals WHERE id = ?")
            .bind(approval_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx_err)?
            .ok_or_else(|| LokiroError::NotFound(format!("approval '{approval_id}'")))?;
        row_to_approval(&row)
    }

    pub async fn list_approvals(
        &self,
        workspace_id: &str,
        status: Option<ApprovalStatus>,
    ) -> LokiroResult<Vec<ApprovalRequest>> {
        let rows = if let Some(st) = status {
            sqlx::query(
                "SELECT * FROM approvals WHERE workspace_id = ? AND status = ? ORDER BY created_at DESC",
            )
            .bind(workspace_id)
            .bind(st.as_str())
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        } else {
            sqlx::query(
                "SELECT * FROM approvals WHERE workspace_id = ? ORDER BY created_at DESC",
            )
            .bind(workspace_id)
            .fetch_all(&self.pool)
            .await
            .map_err(map_sqlx_err)?
        };
        rows.iter().map(row_to_approval).collect()
    }

    pub async fn resolve_approval(
        &self,
        approval_id: &str,
        approve: bool,
        decided_by: &str,
        decision_note: Option<&str>,
    ) -> LokiroResult<ApprovalRequest> {
        let approval = self.get_approval(approval_id).await?;
        if approval.status != ApprovalStatus::Pending {
            return Err(LokiroError::Conflict(format!(
                "approval '{approval_id}' is already {:?}",
                approval.status
            )));
        }

        if approval.kind == ApprovalKind::ContextPatch
            && let Some(proposal_id) = approval.payload.get("proposal_id").and_then(Value::as_str)
        {
            self.resolve_context_patch(proposal_id, approve, decided_by, decision_note)
                .await?;
        }

        let now = Utc::now();
        let next_status = if approve {
            ApprovalStatus::Approved
        } else {
            ApprovalStatus::Rejected
        };

        let mut conn = begin_immediate(&self.pool).await?;
        let res: LokiroResult<(ApprovalRequest, Vec<AuditEvent>)> = async {
            let upd = sqlx::query(
                r#"
                UPDATE approvals
                SET status = ?, decided_by = ?, decision_note = ?, decided_at = ?
                WHERE id = ? AND status = 'pending'
                "#,
            )
            .bind(next_status.as_str())
            .bind(decided_by)
            .bind(decision_note)
            .bind(fmt_dt(now))
            .bind(approval_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;

            if upd.rows_affected() != 1 {
                return Err(LokiroError::Conflict(format!(
                    "approval '{approval_id}' was resolved concurrently"
                )));
            }

            let mut events = Vec::new();
            if approval.kind == ApprovalKind::TaskCompletion
                && let Some(ref tid) = approval.task_id
            {
                let task_next = if approve {
                    TaskStatus::Done
                } else {
                    TaskStatus::Blocked
                };
                sqlx::query(
                    "UPDATE tasks SET status = ?, version = version + 1, updated_at = ? WHERE id = ?",
                )
                .bind(task_next.as_str())
                .bind(fmt_dt(now))
                .bind(tid)
                .execute(&mut *conn)
                .await
                .map_err(map_sqlx_err)?;

                if let Some(ref rid) = approval.run_id {
                    sqlx::query(
                        "UPDATE run_steps SET status = ?, finished_at = ? WHERE run_id = ? AND task_id = ?",
                    )
                    .bind(task_next.as_str())
                    .bind(approve.then(|| fmt_dt(now)))
                    .bind(rid)
                    .bind(tid)
                    .execute(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?;
                } else if approve {
                    let _ = unlock_ready_downstream_tx(&mut conn, &approval.workspace_id, tid, now)
                        .await?;
                }
            }

            events.push(
                insert_audit_tx(
                    &mut conn,
                    &approval.workspace_id,
                    approval.run_id.as_deref(),
                    approval.task_id.as_deref(),
                    approval.agent_id.as_deref(),
                    "approval.resolved",
                    decided_by,
                    json!({
                        "approval_id": approval_id,
                        "status": next_status,
                        "decision_note": decision_note,
                    }),
                )
                .await?,
            );

            let updated = row_to_approval(
                &sqlx::query("SELECT * FROM approvals WHERE id = ?")
                    .bind(approval_id)
                    .fetch_one(&mut *conn)
                    .await
                    .map_err(map_sqlx_err)?,
            )?;

            Ok((updated, events))
        }
        .await;

        match res {
            Ok((updated, events)) => {
                commit_tx(conn).await?;
                self.broadcast_events(events);
                if approve
                    && updated.kind == ApprovalKind::TaskCompletion
                    && let Some(ref rid) = updated.run_id
                {
                    let _ = self.advance_run_waves(rid).await?;
                }
                Ok(updated)
            }
            Err(e) => {
                rollback_tx(conn).await;
                Err(e)
            }
        }
    }

    // -------------------------------------------------------------------------
    // Append-Only Audit Events & Timeline Replay
    // -------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub async fn append_audit_event(
        &self,
        workspace_id: &str,
        run_id: Option<&str>,
        task_id: Option<&str>,
        agent_id: Option<&str>,
        event_type: &str,
        actor: &str,
        payload: Value,
    ) -> LokiroResult<AuditEvent> {
        let mut conn = self.pool.acquire().await.map_err(map_sqlx_err)?;
        let ev = insert_audit_tx(
            &mut conn,
            workspace_id,
            run_id,
            task_id,
            agent_id,
            event_type,
            actor,
            payload,
        )
        .await?;
        self.broadcast_events(vec![ev.clone()]);
        Ok(ev)
    }

    pub async fn list_timeline(
        &self,
        workspace_id: &str,
        run_id: Option<&str>,
        after_seq: Option<i64>,
        event_type: Option<&str>,
        limit: Option<usize>,
    ) -> LokiroResult<Vec<AuditEvent>> {
        let after = after_seq.unwrap_or(0);
        let lim = limit.unwrap_or(200) as i64;

        let rows = match (run_id, event_type) {
            (Some(rid), Some(et)) => {
                sqlx::query(
                    "SELECT * FROM audit_events WHERE workspace_id = ? AND run_id = ? AND event_type = ? AND seq > ? ORDER BY seq ASC LIMIT ?",
                )
                .bind(workspace_id)
                .bind(rid)
                .bind(et)
                .bind(after)
                .bind(lim)
                .fetch_all(&self.pool)
                .await
                .map_err(map_sqlx_err)?
            }
            (Some(rid), None) => {
                sqlx::query(
                    "SELECT * FROM audit_events WHERE workspace_id = ? AND run_id = ? AND seq > ? ORDER BY seq ASC LIMIT ?",
                )
                .bind(workspace_id)
                .bind(rid)
                .bind(after)
                .bind(lim)
                .fetch_all(&self.pool)
                .await
                .map_err(map_sqlx_err)?
            }
            (None, Some(et)) => {
                sqlx::query(
                    "SELECT * FROM audit_events WHERE workspace_id = ? AND event_type = ? AND seq > ? ORDER BY seq ASC LIMIT ?",
                )
                .bind(workspace_id)
                .bind(et)
                .bind(after)
                .bind(lim)
                .fetch_all(&self.pool)
                .await
                .map_err(map_sqlx_err)?
            }
            (None, None) => {
                sqlx::query(
                    "SELECT * FROM audit_events WHERE workspace_id = ? AND seq > ? ORDER BY seq ASC LIMIT ?",
                )
                .bind(workspace_id)
                .bind(after)
                .bind(lim)
                .fetch_all(&self.pool)
                .await
                .map_err(map_sqlx_err)?
            }
        };

        rows.iter().map(row_to_audit_event).collect()
    }
}

// =============================================================================
// Internal transaction helpers & SQLite row mappers
// =============================================================================

#[allow(clippy::too_many_arguments)]
async fn insert_audit_tx(
    conn: &mut SqliteConnection,
    workspace_id: &str,
    run_id: Option<&str>,
    task_id: Option<&str>,
    agent_id: Option<&str>,
    event_type: &str,
    actor: &str,
    payload: Value,
) -> LokiroResult<AuditEvent> {
    let id = Uuid::new_v4().to_string();
    let now = Utc::now();
    let payload_json = serde_json::to_string(&payload)
        .map_err(|e| LokiroError::Internal(e.to_string()))?;

    let row = sqlx::query(
        r#"
        INSERT INTO audit_events
            (id, workspace_id, run_id, task_id, agent_id, event_type, actor, payload_json, created_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
        RETURNING seq, id, workspace_id, run_id, task_id, agent_id, event_type, actor, payload_json, created_at
        "#,
    )
    .bind(&id)
    .bind(workspace_id)
    .bind(run_id)
    .bind(task_id)
    .bind(agent_id)
    .bind(event_type)
    .bind(actor)
    .bind(payload_json)
    .bind(fmt_dt(now))
    .fetch_one(conn)
    .await
    .map_err(map_sqlx_err)?;

    row_to_audit_event(&row)
}

async fn insert_approval_tx(
    conn: &mut SqliteConnection,
    req: &ApprovalRequest,
) -> LokiroResult<()> {
    let payload_json = serde_json::to_string(&req.payload)
        .map_err(|e| LokiroError::Internal(e.to_string()))?;

    sqlx::query(
        r#"
        INSERT INTO approvals
            (id, workspace_id, run_id, task_id, agent_id, kind, title, description, payload_json, status, decided_by, decision_note, created_at, decided_at)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(&req.id)
    .bind(&req.workspace_id)
    .bind(&req.run_id)
    .bind(&req.task_id)
    .bind(&req.agent_id)
    .bind(req.kind.as_str())
    .bind(&req.title)
    .bind(&req.description)
    .bind(payload_json)
    .bind(req.status.as_str())
    .bind(&req.decided_by)
    .bind(&req.decision_note)
    .bind(fmt_dt(req.created_at))
    .bind(req.decided_at.map(fmt_dt))
    .execute(conn)
    .await
    .map_err(map_sqlx_err)?;
    Ok(())
}

async fn unlock_ready_downstream_tx(
    conn: &mut SqliteConnection,
    workspace_id: &str,
    completed_task_id: &str,
    now: DateTime<Utc>,
) -> LokiroResult<Vec<String>> {
    let candidate_rows = sqlx::query(
        "SELECT DISTINCT to_task_id FROM task_edges WHERE workspace_id = ? AND from_task_id = ?",
    )
    .bind(workspace_id)
    .bind(completed_task_id)
    .fetch_all(&mut *conn)
    .await
    .map_err(map_sqlx_err)?;

    let mut unlocked = BTreeSet::new();
    for row in candidate_rows {
        let down_id: String = row.get("to_task_id");
        let unmet: i64 = sqlx::query_scalar(
            r#"
            SELECT COUNT(*)
            FROM task_edges e
            INNER JOIN tasks t ON t.id = e.from_task_id
            WHERE e.workspace_id = ?
              AND e.to_task_id = ?
              AND e.kind IN ('hard_dependency', 'artifact_handoff')
              AND t.status <> 'done'
            "#,
        )
        .bind(workspace_id)
        .bind(&down_id)
        .fetch_one(&mut *conn)
        .await
        .map_err(map_sqlx_err)?;

        if unmet == 0 {
            let upd = sqlx::query(
                "UPDATE tasks SET status = 'ready', version = version + 1, updated_at = ? WHERE id = ? AND status IN ('backlog', 'blocked')",
            )
            .bind(fmt_dt(now))
            .bind(&down_id)
            .execute(&mut *conn)
            .await
            .map_err(map_sqlx_err)?;
            if upd.rows_affected() > 0 {
                unlocked.insert(down_id);
            }
        }
    }

    Ok(unlocked.into_iter().collect())
}

fn parse_json_field<T: serde::de::DeserializeOwned>(raw: &str, field: &str) -> LokiroResult<T> {
    serde_json::from_str(raw)
        .map_err(|e| LokiroError::Storage(format!("invalid JSON in '{field}': {e}")))
}

fn row_to_workspace(row: &SqliteRow) -> LokiroResult<Workspace> {
    Ok(Workspace {
        id: row.get("id"),
        name: row.get("name"),
        root_path: row.get("root_path"),
        description: row.get("description"),
        default_isolation: IsolationMode::from_str(
            row.get::<String, _>("default_isolation").as_str(),
        )?,
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
        updated_at: parse_dt(&row.get::<String, _>("updated_at"))?,
    })
}

fn row_to_doc(row: &SqliteRow) -> LokiroResult<MasterContextDoc> {
    Ok(MasterContextDoc {
        id: row.get("id"),
        workspace_id: row.get("workspace_id"),
        slug: row.get("slug"),
        title: row.get("title"),
        content: row.get("content"),
        version: row.get("version"),
        pinned: row.get::<i64, _>("pinned") != 0,
        tags: parse_json_field(&row.get::<String, _>("tags_json"), "tags_json")?,
        updated_by: row.get("updated_by"),
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
        updated_at: parse_dt(&row.get::<String, _>("updated_at"))?,
    })
}

fn row_to_revision(row: &SqliteRow) -> LokiroResult<MasterContextRevision> {
    Ok(MasterContextRevision {
        id: row.get("id"),
        doc_id: row.get("doc_id"),
        workspace_id: row.get("workspace_id"),
        version: row.get("version"),
        content: row.get("content"),
        summary: row.get("summary"),
        author: row.get("author"),
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
    })
}

fn row_to_proposal(row: &SqliteRow) -> LokiroResult<ContextPatchProposal> {
    Ok(ContextPatchProposal {
        id: row.get("id"),
        workspace_id: row.get("workspace_id"),
        doc_id: row.get("doc_id"),
        base_version: row.get("base_version"),
        proposed_content: row.get("proposed_content"),
        diff_summary: row.get("diff_summary"),
        rationale: row.get("rationale"),
        proposer_agent_id: row.get("proposer_agent_id"),
        task_id: row.get("task_id"),
        status: PatchStatus::from_str(row.get::<String, _>("status").as_str())?,
        reviewed_by: row.get("reviewed_by"),
        review_comment: row.get("review_comment"),
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
        reviewed_at: row
            .get::<Option<String>, _>("reviewed_at")
            .as_deref()
            .map(parse_dt)
            .transpose()?,
    })
}

fn row_to_task(row: &SqliteRow) -> LokiroResult<TaskNode> {
    let preferred_provider = row
        .get::<Option<String>, _>("preferred_provider")
        .as_deref()
        .map(AgentProvider::from_str)
        .transpose()?;

    Ok(TaskNode {
        id: row.get("id"),
        workspace_id: row.get("workspace_id"),
        title: row.get("title"),
        description: row.get("description"),
        status: TaskStatus::from_str(row.get::<String, _>("status").as_str())?,
        priority: row.get("priority"),
        isolation_mode: IsolationMode::from_str(
            row.get::<String, _>("isolation_mode").as_str(),
        )?,
        approval_policy: ApprovalPolicy::from_str(
            row.get::<String, _>("approval_policy").as_str(),
        )?,
        discovery_policy: parse_json_field(
            &row.get::<String, _>("discovery_policy_json"),
            "discovery_policy_json",
        )?,
        write_scope: parse_json_field(
            &row.get::<String, _>("write_scope_json"),
            "write_scope_json",
        )?,
        read_scope: parse_json_field(
            &row.get::<String, _>("read_scope_json"),
            "read_scope_json",
        )?,
        context_doc_ids: parse_json_field(
            &row.get::<String, _>("context_doc_ids_json"),
            "context_doc_ids_json",
        )?,
        assigned_agent_id: row.get("assigned_agent_id"),
        preferred_provider,
        kanban_column: row.get("kanban_column"),
        position_x: row.get("position_x"),
        position_y: row.get("position_y"),
        version: row.get("version"),
        metadata: parse_json_field(&row.get::<String, _>("metadata_json"), "metadata_json")?,
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
        updated_at: parse_dt(&row.get::<String, _>("updated_at"))?,
    })
}

fn row_to_edge(row: &SqliteRow) -> LokiroResult<TaskEdge> {
    Ok(TaskEdge {
        id: row.get("id"),
        workspace_id: row.get("workspace_id"),
        from_task_id: row.get("from_task_id"),
        to_task_id: row.get("to_task_id"),
        kind: EdgeKind::from_str(row.get::<String, _>("kind").as_str())?,
        condition: row.get("condition"),
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
    })
}

fn row_to_run(row: &SqliteRow) -> LokiroResult<WorkflowRun> {
    Ok(WorkflowRun {
        id: row.get("id"),
        workspace_id: row.get("workspace_id"),
        plan_hash: row.get("plan_hash"),
        compiled_plan: parse_json_field(
            &row.get::<String, _>("compiled_plan_json"),
            "compiled_plan_json",
        )?,
        status: RunStatus::from_str(row.get::<String, _>("status").as_str())?,
        current_wave: row.get::<i64, _>("current_wave") as usize,
        triggered_by: row.get("triggered_by"),
        started_at: row
            .get::<Option<String>, _>("started_at")
            .as_deref()
            .map(parse_dt)
            .transpose()?,
        finished_at: row
            .get::<Option<String>, _>("finished_at")
            .as_deref()
            .map(parse_dt)
            .transpose()?,
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
    })
}

fn row_to_run_step(row: &SqliteRow) -> LokiroResult<RunStep> {
    Ok(RunStep {
        id: row.get("id"),
        run_id: row.get("run_id"),
        task_id: row.get("task_id"),
        wave_index: row.get::<i64, _>("wave_index") as usize,
        lane_index: row.get::<i64, _>("lane_index") as usize,
        agent_id: row.get("agent_id"),
        status: TaskStatus::from_str(row.get::<String, _>("status").as_str())?,
        worktree_path: row.get("worktree_path"),
        diff_summary: row.get("diff_summary"),
        handoff_summary: row.get("handoff_summary"),
        error_message: row.get("error_message"),
        started_at: row
            .get::<Option<String>, _>("started_at")
            .as_deref()
            .map(parse_dt)
            .transpose()?,
        finished_at: row
            .get::<Option<String>, _>("finished_at")
            .as_deref()
            .map(parse_dt)
            .transpose()?,
    })
}

fn row_to_agent(row: &SqliteRow) -> LokiroResult<AgentInfo> {
    Ok(AgentInfo {
        id: row.get("id"),
        workspace_id: row.get("workspace_id"),
        name: row.get("name"),
        provider: AgentProvider::from_str(row.get::<String, _>("provider").as_str())?,
        transport: AgentTransport::from_str(row.get::<String, _>("transport").as_str())?,
        status: AgentStatus::from_str(row.get::<String, _>("status").as_str())?,
        capabilities: parse_json_field(
            &row.get::<String, _>("capabilities_json"),
            "capabilities_json",
        )?,
        current_task_id: row.get("current_task_id"),
        last_heartbeat_at: parse_dt(&row.get::<String, _>("last_heartbeat_at"))?,
        metadata: parse_json_field(&row.get::<String, _>("metadata_json"), "metadata_json")?,
        registered_at: parse_dt(&row.get::<String, _>("registered_at"))?,
    })
}

fn row_to_lease(row: &SqliteRow) -> LokiroResult<FileLease> {
    Ok(FileLease {
        id: row.get("id"),
        workspace_id: row.get("workspace_id"),
        run_id: row.get("run_id"),
        task_id: row.get("task_id"),
        agent_id: row.get("agent_id"),
        glob_pattern: row.get("glob_pattern"),
        exclusive: row.get::<i64, _>("exclusive") != 0,
        acquired_at: parse_dt(&row.get::<String, _>("acquired_at"))?,
        expires_at: parse_dt(&row.get::<String, _>("expires_at"))?,
    })
}

fn row_to_channel(row: &SqliteRow) -> LokiroResult<DiscussionChannel> {
    Ok(DiscussionChannel {
        id: row.get("id"),
        workspace_id: row.get("workspace_id"),
        run_id: row.get("run_id"),
        name: row.get("name"),
        topic: row.get("topic"),
        participant_task_ids: parse_json_field(
            &row.get::<String, _>("participant_task_ids_json"),
            "participant_task_ids_json",
        )?,
        message_budget: row.get::<i64, _>("message_budget") as u32,
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
    })
}

fn row_to_message(row: &SqliteRow) -> LokiroResult<DiscussionMessage> {
    Ok(DiscussionMessage {
        id: row.get("id"),
        channel_id: row.get("channel_id"),
        workspace_id: row.get("workspace_id"),
        sender_id: row.get("sender_id"),
        sender_name: row.get("sender_name"),
        sender_type: SenderType::from_str(row.get::<String, _>("sender_type").as_str())?,
        task_id: row.get("task_id"),
        content: row.get("content"),
        reply_to_id: row.get("reply_to_id"),
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
    })
}

fn row_to_approval(row: &SqliteRow) -> LokiroResult<ApprovalRequest> {
    Ok(ApprovalRequest {
        id: row.get("id"),
        workspace_id: row.get("workspace_id"),
        run_id: row.get("run_id"),
        task_id: row.get("task_id"),
        agent_id: row.get("agent_id"),
        kind: ApprovalKind::from_str(row.get::<String, _>("kind").as_str())?,
        title: row.get("title"),
        description: row.get("description"),
        payload: parse_json_field(&row.get::<String, _>("payload_json"), "payload_json")?,
        status: ApprovalStatus::from_str(row.get::<String, _>("status").as_str())?,
        decided_by: row.get("decided_by"),
        decision_note: row.get("decision_note"),
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
        decided_at: row
            .get::<Option<String>, _>("decided_at")
            .as_deref()
            .map(parse_dt)
            .transpose()?,
    })
}

fn row_to_audit_event(row: &SqliteRow) -> LokiroResult<AuditEvent> {
    Ok(AuditEvent {
        seq: row.get("seq"),
        id: row.get("id"),
        workspace_id: row.get("workspace_id"),
        run_id: row.get("run_id"),
        task_id: row.get("task_id"),
        agent_id: row.get("agent_id"),
        event_type: row.get("event_type"),
        actor: row.get("actor"),
        payload: parse_json_field(&row.get::<String, _>("payload_json"), "payload_json")?,
        created_at: parse_dt(&row.get::<String, _>("created_at"))?,
    })
}
