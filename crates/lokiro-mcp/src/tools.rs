//! All 18 Lokiro MCP tools implemented via `rmcp`'s `#[tool_router]` and `#[tool]`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use chrono::{DateTime, Utc};
use rmcp::ErrorData as McpError;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::{tool, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use lokiro_core::context::ContextPacket;
use lokiro_core::policy::{allowed_peers, can_access_channel, can_discover, visibility_entry};
use lokiro_core::utils::{read_nonempty_json_str, trim_nonempty};
use lokiro_core::{
    AgentInfo, AgentProvider, AgentStatus, AgentTransport, ApprovalKind, ApprovalRequest, ApprovalStatus, CompiledChannelSpec, ContextPatchProposal, DiscoveryMode, DiscussionChannel,
    DiscussionMessage, EdgeKind, FileLease, IsolationMode, LlmUsageRecord, LlmUsageStats, LokiroError, PriorityLevel, ReasoningEffort, RunStep, SenderType, TaskAuthorType, TaskEdge, TaskNode, TaskStatus, resolve_priority_weight,
};
use lokiro_runtime::{DEFAULT_LEASE_TTL_SECONDS, LeaseEvaluator};
use lokiro_store::CreateSubtaskInput;

use crate::resources::{assemble_context_packet, find_latest_run_for_task};
use crate::server::{LokiroMcpServer, map_lokiro_err, ok_json};

macro_rules! mcp_dto {
    (@acc [$($d:ident),*] $n:ident { $($out:tt)* }) => { #[derive(Debug, Clone, $($d),*)] pub struct $n { $($out)* } };
    (@acc [$($d:ident),*] $n:ident { $($out:tt)* } $(#[$fm:meta])* ? $f:ident : $t:ty, $($r:tt)*) => {
        mcp_dto!(@acc [$($d),*] $n { $($out)* $(#[$fm])* #[serde(default, skip_serializing_if = "Option::is_none")] pub $f: Option<$t>, } $($r)*);
    };
    (@acc [$($d:ident),*] $n:ident { $($out:tt)* } $(#[$fm:meta])* @ $f:ident : $t:ty, $($r:tt)*) => {
        mcp_dto!(@acc [$($d),*] $n { $($out)* $(#[$fm])* #[serde(default)] pub $f: $t, } $($r)*);
    };
    (@acc [$($d:ident),*] $n:ident { $($out:tt)* } $(#[$fm:meta])* $f:ident : $t:ty, $($r:tt)*) => {
        mcp_dto!(@acc [$($d),*] $n { $($out)* $(#[$fm])* pub $f: $t, } $($r)*);
    };
    (req $n:ident { $($b:tt)* }) => { mcp_dto!(@acc [Deserialize, JsonSchema] $n {} $($b)*); };
    (resp $n:ident { $($b:tt)* }) => { mcp_dto!(@acc [Serialize, Deserialize, JsonSchema] $n {} $($b)*); };
}

// 1. Identity & Bounded Discovery DTOs
mcp_dto!(req AgentRegisterRequest {
    workspace_id: String, name: String, provider: AgentProvider, transport: AgentTransport, @model: Option<String>,
    @effort: Option<ReasoningEffort>, @capabilities: Vec<String>, @metadata: Option<Value>,
    /// Optional explicit agent ID for idempotent re-registration.
    @agent_id: Option<String>,
});
mcp_dto!(resp AgentRegisterResponse { agent: AgentInfo, server_time: DateTime<Utc>, });
mcp_dto!(req AgentHeartbeatRequest { agent_id: String, @status: Option<AgentStatus>, @extend_lease_ids: Vec<String>, @ttl_seconds: Option<u64>, });
mcp_dto!(resp AgentHeartbeatResponse { agent_id: String, acknowledged_at: DateTime<Utc>, extended_leases: Vec<String>, });
mcp_dto!(req PeerDiscoverRequest {
    workspace_id: String, agent_id: String, @run_id: Option<String>, @task_id: Option<String>,
    /// Optional target peer task ID to validate against compiled visibility boundaries.
    @peer_task_id: Option<String>,
});
mcp_dto!(resp PeerSummary { task_id: String, task_title: String, task_status: TaskStatus, ?assigned_agent_id: String, ?agent_name: String, ?agent_provider: AgentProvider, ?agent_status: AgentStatus, });
mcp_dto!(resp PeerDiscoverResponse { discovery_mode: DiscoveryMode, visible_peers: Vec<PeerSummary>, channels: Vec<CompiledChannelSpec>, });

// 2. Master Context Exchange DTOs
mcp_dto!(req ContextGetPacketRequest {
    workspace_id: String, task_id: String, @run_id: Option<String>, @token_budget: Option<usize>,
    /// Optional SHA-256 of the caller's last received packet; if unchanged, returns a compact unchanged summary.
    @known_packet_sha256: Option<String>,
    /// Optional map of `doc_id -> version` already cached by the caller; matching docs omit `content` and return metadata stubs.
    @known_doc_versions: Option<BTreeMap<String, i64>>,
});
mcp_dto!(resp ContextPacketUnchangedResponse {
    unchanged: bool, workspace_id: String, task_id: String, ?run_id: String, packet_sha256: String,
    ?stable_prefix_sha256: String, ?prompt_cache_key: String, total_estimated_tokens: usize, pinned_doc_count: usize, scoped_doc_count: usize,
});
#[derive(Debug, Clone, Serialize)]
struct IncrementalContextPacketResponse { #[serde(flatten)] packet: ContextPacket, #[serde(skip_serializing_if = "Vec::is_empty")] elided_unchanged_doc_ids: Vec<String> }
mcp_dto!(req ContextReadDocRequest { workspace_id: String, @doc_id: Option<String>, @slug: Option<String>, @version: Option<i64>, });
mcp_dto!(req ContextProposePatchRequest { workspace_id: String, doc_id: String, @task_id: Option<String>, agent_id: String, base_version: i64, proposed_content: String, diff_summary: String, rationale: String, });
mcp_dto!(resp ContextProposePatchResponse { proposal: ContextPatchProposal, approval: ApprovalRequest, });

// 3. Task Lifecycle DTOs
mcp_dto!(req TaskListReadyRequest { workspace_id: String, @run_id: Option<String>, @preferred_provider: Option<AgentProvider>, @limit: Option<usize>, });
mcp_dto!(resp TaskListReadyResponse { tasks: Vec<TaskNode>, });
mcp_dto!(req TaskClaimRequest { workspace_id: String, task_id: String, agent_id: String, @run_id: Option<String>, @lease_ttl_seconds: Option<u64>, });
mcp_dto!(resp TaskClaimResponse { claimed: bool, task: TaskNode, ?run_step: RunStep, context_packet: ContextPacket, });
mcp_dto!(req TaskClaimNextRequest { workspace_id: String, agent_id: String, @run_id: Option<String>, @preferred_provider: Option<AgentProvider>, @lease_ttl_seconds: Option<u64>, });
mcp_dto!(resp TaskClaimNextResponse { claimed: bool, ?task: TaskNode, ?run_step: RunStep, ?context_packet: ContextPacket, });
mcp_dto!(req TaskReportProgressRequest { workspace_id: String, task_id: String, agent_id: String, @run_id: Option<String>, @percent: Option<u8>, message: String, @usage: Option<LlmUsageStats>, });
mcp_dto!(resp TaskReportProgressResponse { recorded: bool, audit_seq: i64, });
mcp_dto!(req TaskSubmitHandoffRequest { workspace_id: String, task_id: String, agent_id: String, @run_id: Option<String>, handoff_summary: String, @diff_summary: Option<String>, @requires_approval: Option<bool>, @usage: Option<LlmUsageStats>, });
mcp_dto!(resp TaskSubmitHandoffResponse { task_status: TaskStatus, unlocked_downstream_task_ids: Vec<String>, ?approval_id: String, });
#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")] pub enum TaskReleaseOutcome { Release, Fail }
mcp_dto!(req TaskReleaseOrFailRequest { workspace_id: String, task_id: String, agent_id: String, @run_id: Option<String>, outcome: TaskReleaseOutcome, reason: String, });
mcp_dto!(resp TaskReleaseOrFailResponse { task_status: TaskStatus, released_lease_ids: Vec<String>, });
mcp_dto!(req TaskCreateSubtaskRequest {
    workspace_id: String, parent_task_id: String, agent_id: String, title: String, description: String, @priority: Option<i32>,
    @priority_level: Option<PriorityLevel>, @isolation_mode: Option<IsolationMode>, @write_scope: Vec<String>, @read_scope: Vec<String>,
    @preferred_provider: Option<AgentProvider>, @edge_kind: Option<EdgeKind>, @metadata: Option<Value>,
});
mcp_dto!(resp TaskCreateSubtaskResponse { task: TaskNode, edge: TaskEdge, remaining_child_slots: usize, });

// 4. Bounded Discussion, HITL & Lease DTOs
mcp_dto!(req DiscussionPostRequest {
    workspace_id: String,
    /// Channel UUID (`id`) or visible channel name (e.g. `task:<uuid>`, `workspace:run`, `handoff:<a>-><b>`).
    channel_id: String,
    agent_id: String, @run_id: Option<String>, @task_id: Option<String>, content: String, @reply_to_id: Option<String>,
});
mcp_dto!(resp DiscussionPostResponse { message: DiscussionMessage, remaining_budget: u32, });
mcp_dto!(req DiscussionReadRequest {
    workspace_id: String,
    /// Channel UUID (`id`) or visible channel name (e.g. `task:<uuid>`, `workspace:run`, `handoff:<a>-><b>`).
    channel_id: String,
    agent_id: String, @run_id: Option<String>, @task_id: Option<String>, @since: Option<DateTime<Utc>>, @limit: Option<usize>,
});
mcp_dto!(resp DiscussionReadResponse { channel: DiscussionChannel, messages: Vec<DiscussionMessage>, human_directives_count: usize, human_directives: Vec<DiscussionMessage>, highlighted_directives: Vec<String>, });
mcp_dto!(req HumanRequestApprovalRequest { workspace_id: String, agent_id: String, @run_id: Option<String>, @task_id: Option<String>, kind: ApprovalKind, title: String, description: String, @payload: Value, });
mcp_dto!(resp HumanRequestApprovalResponse { approval: ApprovalRequest, });
mcp_dto!(req LeaseAcquireRequestParams { workspace_id: String, task_id: String, agent_id: String, @run_id: Option<String>, glob_pattern: String, @exclusive: Option<bool>, @ttl_seconds: Option<u64>, });
mcp_dto!(resp LeaseAcquireResponse { lease: FileLease, });
mcp_dto!(req LeaseReleaseRequest { workspace_id: String, lease_id: String, agent_id: String, });
mcp_dto!(resp LeaseReleaseResponse { released: bool, released_at: DateTime<Utc>, });

fn ensure_ws(actual_ws: &str, expected_ws: &str, kind: &str, id: &str) -> Result<(), McpError> {
    if actual_ws == expected_ws { Ok(()) } else { Err(map_lokiro_err(LokiroError::NotFound(format!("{kind} '{id}' in workspace '{expected_ws}'")))) }
}

// Tool Router Implementation (All 18 Tools)
#[tool_router(vis = "pub(crate)")]
impl LokiroMcpServer {
    #[tool(name = "agent_register", description = "Register or update an agent identity in a Lokiro workspace")]
    pub async fn agent_register(&self, Parameters(req): Parameters<AgentRegisterRequest>) -> Result<CallToolResult, McpError> {
        self.store.get_workspace(&req.workspace_id).await.map_err(map_lokiro_err)?;
        let now = Utc::now();
        let mut metadata = req.metadata.unwrap_or_else(|| Value::Object(Default::default()));
        if let Some(obj) = metadata.as_object_mut() {
            if let Some(model) = trim_nonempty(req.model.as_deref()) { obj.insert("model".into(), Value::String(model.into())); }
            if let Some(effort) = req.effort { obj.insert("effort".into(), Value::String(effort.as_str().into())); }
        }
        let agent = self.store.register_agent(AgentInfo {
            id: req.agent_id.unwrap_or_else(|| Uuid::new_v4().to_string()), workspace_id: req.workspace_id, name: req.name, provider: req.provider,
            transport: req.transport, status: AgentStatus::Idle, capabilities: req.capabilities, current_task_id: None, last_heartbeat_at: now, metadata, registered_at: now,
        }).await.map_err(map_lokiro_err)?;
        ok_json(&AgentRegisterResponse { agent, server_time: Utc::now() })
    }

    #[tool(name = "agent_heartbeat", description = "Send an agent heartbeat and optionally extend active file lease TTLs")]
    pub async fn agent_heartbeat(&self, Parameters(req): Parameters<AgentHeartbeatRequest>) -> Result<CallToolResult, McpError> {
        let (agent, extended_leases) = self.store.heartbeat_agent(&req.agent_id, req.status, &req.extend_lease_ids, req.ttl_seconds).await.map_err(map_lokiro_err)?;
        let now = Utc::now();
        if extended_leases.iter().any(|lid| self.lease_mgr.renew(lid, &agent.id, req.ttl_seconds, now).is_err()) { let _ = self.sync_workspace_leases(&agent.workspace_id).await; }
        ok_json(&AgentHeartbeatResponse { agent_id: agent.id, acknowledged_at: now, extended_leases })
    }

    #[tool(name = "peer_discover", description = "Discover permitted peer tasks and discussion channels within compiled visibility bounds")]
    pub async fn peer_discover(&self, Parameters(req): Parameters<PeerDiscoverRequest>) -> Result<CallToolResult, McpError> {
        let agent = self.verify_agent_in_workspace(&req.workspace_id, &req.agent_id).await?;
        let effective_task_id = req.task_id.or(agent.current_task_id.clone());
        let run = if let Some(rid) = req.run_id.as_deref() {
            let run = self.store.get_run(rid).await.map_err(map_lokiro_err)?;
            ensure_ws(&run.workspace_id, &req.workspace_id, "workflow run", rid)?;
            Some(run)
        } else { find_latest_run_for_task(&self.store, &req.workspace_id, effective_task_id.as_deref(), false).await.map_err(map_lokiro_err)? };

        let (Some(run), Some(tid)) = (run, effective_task_id) else {
            if let Some(tp) = req.peer_task_id { return Err(map_lokiro_err(LokiroError::PolicyViolation(format!("no compiled visibility scope permits discovering peer '{tp}'")))); }
            return ok_json(&PeerDiscoverResponse { discovery_mode: DiscoveryMode::Isolated, visible_peers: Vec::new(), channels: Vec::new() });
        };
        let plan = &run.compiled_plan;
        let discovery_mode = visibility_entry(plan, &tid).map_or(DiscoveryMode::Isolated, |e| e.discovery_mode);
        if let Some(tp) = req.peer_task_id.as_deref() && !can_discover(plan, &tid, tp) {
            return Err(map_lokiro_err(LokiroError::PolicyViolation(format!("task '{tid}' is not permitted to discover peer task '{tp}' under {:?}", discovery_mode))));
        }
        let peer_set: HashSet<String> = allowed_peers(plan, &tid).into_iter().filter(|p| can_discover(plan, &tid, p) && req.peer_task_id.as_deref().is_none_or(|tp| p == tp)).collect();
        let (tasks, agents) = (self.store.list_tasks(&req.workspace_id, None).await.map_err(map_lokiro_err)?, self.store.list_agents(&req.workspace_id).await.map_err(map_lokiro_err)?);
        let agent_map: HashMap<&str, &AgentInfo> = agents.iter().map(|a| (a.id.as_str(), a)).collect();
        let visible_peers = tasks.into_iter().filter(|t| peer_set.contains(&t.id)).map(|t| {
            let a = t.assigned_agent_id.as_deref().and_then(|aid| agent_map.get(aid).copied());
            PeerSummary { task_id: t.id, task_title: t.title, task_status: t.status, assigned_agent_id: t.assigned_agent_id, agent_name: a.map(|x| x.name.clone()), agent_provider: a.map(|x| x.provider), agent_status: a.map(|x| x.status) }
        }).collect();
        let channels = plan.channels.iter().filter(|ch| can_access_channel(plan, &tid, &ch.name)).cloned().collect();
        ok_json(&PeerDiscoverResponse { discovery_mode, visible_peers, channels })
    }

    #[tool(name = "context_get_packet", description = "Assemble a bounded ContextPacket for a task (supports known_packet_sha256 short-circuit and known_doc_versions body elision)")]
    pub async fn context_get_packet(&self, Parameters(req): Parameters<ContextGetPacketRequest>) -> Result<CallToolResult, McpError> {
        let mut packet = assemble_context_packet(&self.store, &req.workspace_id, &req.task_id, req.run_id.as_deref(), req.token_budget).await.map_err(map_lokiro_err)?;
        if trim_nonempty(req.known_packet_sha256.as_deref()) == Some(packet.packet_sha256.as_str()) {
            return ok_json(&ContextPacketUnchangedResponse {
                unchanged: true, workspace_id: packet.workspace_id, task_id: packet.task_id, run_id: packet.run_id, packet_sha256: packet.packet_sha256,
                stable_prefix_sha256: packet.stable_prefix_sha256, prompt_cache_key: packet.prompt_cache_key, total_estimated_tokens: packet.total_estimated_tokens,
                pinned_doc_count: packet.pinned_docs.len(), scoped_doc_count: packet.scoped_docs.len(),
            });
        }
        if let Some(known_versions) = req.known_doc_versions.as_ref().filter(|m| !m.is_empty()) {
            let mut elided = Vec::new();
            for doc in packet.pinned_docs.iter_mut().chain(packet.scoped_docs.iter_mut()) {
                if known_versions.get(&doc.id).copied() == Some(doc.version) {
                    doc.content.clear();
                    if !elided.iter().any(|id| id == &doc.id) { elided.push(doc.id.clone()); }
                }
            }
            if !elided.is_empty() { return ok_json(&IncrementalContextPacketResponse { packet, elided_unchanged_doc_ids: elided }); }
        }
        ok_json(&packet)
    }

    #[tool(name = "context_read_doc", description = "Read a Master Context document by ID or slug, optionally at a specific historical version")]
    pub async fn context_read_doc(&self, Parameters(req): Parameters<ContextReadDocRequest>) -> Result<CallToolResult, McpError> {
        let doc = if let Some(doc_id) = req.doc_id.as_deref() {
            let d = self.store.get_context_doc(doc_id).await.map_err(map_lokiro_err)?;
            ensure_ws(&d.workspace_id, &req.workspace_id, "context doc", doc_id)?;
            d
        } else if let Some(slug) = req.slug.as_deref() { self.store.get_context_doc_by_slug(&req.workspace_id, slug).await.map_err(map_lokiro_err)? }
        else { return Err(map_lokiro_err(LokiroError::Validation("either doc_id or slug must be provided".to_string()))); };
        if let Some(version) = req.version { ok_json(&self.store.get_context_revision(&doc.id, version).await.map_err(map_lokiro_err)?) } else { ok_json(&doc) }
    }

    #[tool(name = "context_propose_patch", description = "Propose a version-checked Master Context patch and enqueue an approval request")]
    pub async fn context_propose_patch(&self, Parameters(req): Parameters<ContextProposePatchRequest>) -> Result<CallToolResult, McpError> {
        let (proposal, approval) = self.store.propose_context_patch(&req.workspace_id, &req.doc_id, req.base_version, &req.proposed_content, &req.diff_summary, &req.rationale, Some(&req.agent_id), req.task_id.as_deref()).await.map_err(map_lokiro_err)?;
        ok_json(&ContextProposePatchResponse { proposal, approval })
    }

    #[tool(name = "task_list_ready", description = "List tasks currently in Ready status eligible for claiming")]
    pub async fn task_list_ready(&self, Parameters(req): Parameters<TaskListReadyRequest>) -> Result<CallToolResult, McpError> {
        ok_json(&TaskListReadyResponse { tasks: self.store.list_ready_tasks(&req.workspace_id, req.run_id.as_deref(), req.preferred_provider, req.limit).await.map_err(map_lokiro_err)? })
    }

    #[tool(name = "task_claim", description = "Atomically claim a specific Ready task, acquire SharedLock leases, and return its ContextPacket")]
    pub async fn task_claim(&self, Parameters(req): Parameters<TaskClaimRequest>) -> Result<CallToolResult, McpError> {
        let mut claimed = self.store.claim_task_atomic(&req.workspace_id, req.run_id.as_deref(), &req.task_id, &req.agent_id, req.lease_ttl_seconds).await.map_err(map_lokiro_err)?;
        let context_packet = self.finalize_claimed_task(&req.workspace_id, req.run_id.as_deref(), &mut claimed).await?;
        ok_json(&TaskClaimResponse { claimed: true, task: claimed.task, run_step: claimed.run_step, context_packet })
    }

    #[tool(name = "task_claim_next", description = "Atomically claim the highest-priority Ready task and return its ContextPacket")]
    pub async fn task_claim_next(&self, Parameters(req): Parameters<TaskClaimNextRequest>) -> Result<CallToolResult, McpError> {
        let Some(mut claimed) = self.store.claim_next_ready_task(&req.workspace_id, req.run_id.as_deref(), &req.agent_id, req.preferred_provider, req.lease_ttl_seconds).await.map_err(map_lokiro_err)?
        else { return ok_json(&TaskClaimNextResponse { claimed: false, task: None, run_step: None, context_packet: None }); };
        let context_packet = self.finalize_claimed_task(&req.workspace_id, req.run_id.as_deref(), &mut claimed).await?;
        ok_json(&TaskClaimNextResponse { claimed: true, task: Some(claimed.task), run_step: claimed.run_step, context_packet: Some(context_packet) })
    }

    #[tool(name = "task_report_progress", description = "Report execution progress percentage and status message for a claimed task")]
    pub async fn task_report_progress(&self, Parameters(req): Parameters<TaskReportProgressRequest>) -> Result<CallToolResult, McpError> {
        if let Some(pct) = req.percent && pct > 100 { return Err(map_lokiro_err(LokiroError::Validation(format!("percent must be between 0 and 100 (got {pct})")))); }
        let ev = self.store.report_task_progress(&req.workspace_id, req.run_id.as_deref(), &req.task_id, &req.agent_id, req.percent, &req.message).await.map_err(map_lokiro_err)?;
        if let Some(usage) = req.usage { self.record_mcp_usage(&req.workspace_id, req.run_id.as_deref(), &req.task_id, &req.agent_id, usage).await; }
        ok_json(&TaskReportProgressResponse { recorded: true, audit_seq: ev.seq })
    }

    #[tool(name = "task_submit_handoff", description = "Submit task completion handoff, capture Git worktree diff if present, enforce approval_policy, and advance workflow DAG progression")]
    pub async fn task_submit_handoff(&self, Parameters(req): Parameters<TaskSubmitHandoffRequest>) -> Result<CallToolResult, McpError> {
        let mut resolved_diff = req.diff_summary.clone();
        let effective_run_id = match req.run_id { Some(rid) => Some(rid), None => find_latest_run_for_task(&self.store, &req.workspace_id, Some(&req.task_id), true).await.ok().flatten().map(|r| r.id) };
        if resolved_diff.is_none()
            && let Some(rid) = effective_run_id.as_deref()
            && let Some(wt_path) = self.store.list_run_steps(rid).await.map_err(map_lokiro_err)?.into_iter().find(|s| s.task_id == req.task_id).and_then(|s| s.worktree_path)
            && Path::new(&wt_path).exists()
        {
            match self.worktree_mgr.capture_diff_summary(Path::new(&wt_path)).await {
                Ok(diff) => { let f = format_diff_summary(&diff); if !f.is_empty() { resolved_diff = Some(f); } }
                Err(err) => tracing::warn!(task_id = %req.task_id, worktree = %wt_path, error = %err, "failed to capture git diff summary from worktree during handoff"),
            }
        }
        let handoff = self.store.submit_task_handoff(&req.workspace_id, effective_run_id.as_deref(), &req.task_id, &req.agent_id, &req.handoff_summary, resolved_diff.as_deref(), req.requires_approval.unwrap_or(false)).await.map_err(map_lokiro_err)?;
        let _ = self.lease_mgr.release_for_task(&req.task_id);
        let _ = self.sync_workspace_leases(&req.workspace_id).await;
        if let Some(usage) = req.usage { self.record_mcp_usage(&req.workspace_id, effective_run_id.as_deref(), &req.task_id, &req.agent_id, usage).await; }
        ok_json(&TaskSubmitHandoffResponse { task_status: handoff.task_status, unlocked_downstream_task_ids: handoff.unlocked_downstream_task_ids, approval_id: handoff.approval_id })
    }

    #[tool(name = "task_release_or_fail", description = "Release a claimed task back to Ready or fail it, releasing any active file leases")]
    pub async fn task_release_or_fail(&self, Parameters(req): Parameters<TaskReleaseOrFailRequest>) -> Result<CallToolResult, McpError> {
        let (task_status, released_lease_ids) = self.store.release_or_fail_task(&req.workspace_id, req.run_id.as_deref(), &req.task_id, &req.agent_id, matches!(req.outcome, TaskReleaseOutcome::Fail), &req.reason).await.map_err(map_lokiro_err)?;
        for lid in &released_lease_ids { let _ = self.lease_mgr.release_by_id(lid); }
        let _ = self.sync_workspace_leases(&req.workspace_id).await;
        ok_json(&TaskReleaseOrFailResponse { task_status, released_lease_ids })
    }

    #[tool(name = "task_create_subtask", description = "Create a child optimization case directly beneath a human-created task (max 3 children per layer, max 1 agent layer under human nodes)")]
    pub async fn task_create_subtask(&self, Parameters(req): Parameters<TaskCreateSubtaskRequest>) -> Result<CallToolResult, McpError> {
        let isolation_mode = Some(match req.isolation_mode { Some(IsolationMode::ReadOnly) => IsolationMode::ReadOnly, _ => IsolationMode::GitWorktree });
        let resolved_priority = resolve_priority_weight(req.priority, req.priority_level);
        let mut metadata = req.metadata;
        if let Some(weight) = resolved_priority
            && req.priority_level.is_some()
        {
            let mut meta_val = metadata.unwrap_or_else(|| serde_json::json!({}));
            PriorityLevel::from_weight(weight).write_to_task_metadata(&mut meta_val);
            metadata = Some(meta_val);
        }
        let created = self.store.create_subtask(CreateSubtaskInput {
            workspace_id: req.workspace_id, parent_task_id: req.parent_task_id, title: req.title, description: req.description, created_by_type: TaskAuthorType::Agent,
            created_by_id: req.agent_id, priority: resolved_priority, isolation_mode, approval_policy: None, write_scope: req.write_scope, read_scope: req.read_scope,
            preferred_provider: req.preferred_provider, edge_kind: req.edge_kind, metadata,
        }).await.map_err(map_lokiro_err)?;
        ok_json(&TaskCreateSubtaskResponse { task: created.task, edge: created.edge, remaining_child_slots: created.remaining_child_slots })
    }

    #[tool(name = "discussion_post", description = "Post a message to a bounded discussion channel, enforcing visibility scope and message budget")]
    pub async fn discussion_post(&self, Parameters(req): Parameters<DiscussionPostRequest>) -> Result<CallToolResult, McpError> {
        let (agent, effective_task_id, channel) = self.authorize_channel_access(&req.workspace_id, &req.agent_id, &req.channel_id, req.run_id.as_deref(), req.task_id, "access").await?;
        let (message, remaining_budget) = self.store.post_discussion_message(&channel.id, &agent.id, &agent.name, SenderType::Agent, effective_task_id.as_deref(), &req.content, req.reply_to_id.as_deref()).await.map_err(map_lokiro_err)?;
        ok_json(&DiscussionPostResponse { message, remaining_budget })
    }

    #[tool(name = "discussion_read", description = "Read discussion messages in a channel (by channel ID or visible name such as task:<uuid>) and highlight [HUMAN DIRECTOR] directives")]
    pub async fn discussion_read(&self, Parameters(req): Parameters<DiscussionReadRequest>) -> Result<CallToolResult, McpError> {
        let (_, _, channel) = self.authorize_channel_access(&req.workspace_id, &req.agent_id, &req.channel_id, req.run_id.as_deref(), req.task_id, "read").await?;
        let messages = self.store.list_discussion_messages(&channel.id, req.since, req.limit).await.map_err(map_lokiro_err)?;
        let human_directives: Vec<DiscussionMessage> = messages.iter().filter(|m| m.sender_type == SenderType::HumanDirector).cloned().collect();
        let highlighted_directives = human_directives.iter().map(|m| format!("{}{}: {}", if m.content.contains("[HUMAN DIRECTOR]") { "" } else { "[HUMAN DIRECTOR] " }, m.sender_name, m.content)).collect();
        ok_json(&DiscussionReadResponse { human_directives_count: human_directives.len(), channel, messages, human_directives, highlighted_directives })
    }

    #[tool(name = "human_request_approval", description = "Request Human-in-the-Loop approval for a command, task step, override, or custom action")]
    pub async fn human_request_approval(&self, Parameters(req): Parameters<HumanRequestApprovalRequest>) -> Result<CallToolResult, McpError> {
        self.store.get_workspace(&req.workspace_id).await.map_err(map_lokiro_err)?;
        let approval = self.store.create_approval(ApprovalRequest {
            id: Uuid::new_v4().to_string(), workspace_id: req.workspace_id, run_id: req.run_id, task_id: req.task_id, agent_id: Some(req.agent_id),
            kind: req.kind, title: req.title, description: req.description, payload: req.payload, status: ApprovalStatus::Pending,
            decided_by: None, decision_note: None, created_at: Utc::now(), decided_at: None,
        }).await.map_err(map_lokiro_err)?;
        ok_json(&HumanRequestApprovalResponse { approval })
    }

    #[tool(name = "lease_acquire", description = "Acquire a TTL-backed glob file lease within task read/write scope boundaries")]
    pub async fn lease_acquire(&self, Parameters(req): Parameters<LeaseAcquireRequestParams>) -> Result<CallToolResult, McpError> {
        let task = self.store.get_task(&req.task_id).await.map_err(map_lokiro_err)?;
        ensure_ws(&task.workspace_id, &req.workspace_id, "task", &req.task_id)?;
        let exclusive = req.exclusive.unwrap_or(true);
        let normalized_glob = LeaseEvaluator::validate_task_lease_scope(&task, &req.glob_pattern, exclusive).map_err(map_lokiro_err)?;
        let active = self.sync_workspace_leases(&req.workspace_id).await?;
        let conflicts = LeaseEvaluator::find_conflicts(&req.workspace_id, &req.task_id, &req.agent_id, &normalized_glob, exclusive, &active, Utc::now()).map_err(map_lokiro_err)?;
        if let Some(first) = conflicts.first() {
            return Err(map_lokiro_err(LokiroError::LeaseDenied(format!("pattern '{}' conflicts with active {} lease '{}' held by agent '{}' on task '{}'", normalized_glob, if first.exclusive { "exclusive" } else { "shared" }, first.glob_pattern, first.agent_id, first.task_id))));
        }
        let lease = self.store.acquire_lease(&req.workspace_id, req.run_id.as_deref(), &req.task_id, &req.agent_id, &normalized_glob, exclusive, req.ttl_seconds.unwrap_or(DEFAULT_LEASE_TTL_SECONDS)).await.map_err(map_lokiro_err)?;
        let _ = self.lease_mgr.track(lease.clone());
        ok_json(&LeaseAcquireResponse { lease })
    }

    #[tool(name = "lease_release", description = "Release an active file lease owned by the requesting agent")]
    pub async fn lease_release(&self, Parameters(req): Parameters<LeaseReleaseRequest>) -> Result<CallToolResult, McpError> {
        let active = self.store.list_active_leases(&req.workspace_id).await.map_err(map_lokiro_err)?;
        if let Some(lease) = active.iter().find(|l| l.id == req.lease_id) && lease.agent_id != req.agent_id {
            return Err(map_lokiro_err(LokiroError::PolicyViolation(format!("agent '{}' cannot release lease '{}' owned by '{}'", req.agent_id, req.lease_id, lease.agent_id))));
        }
        let released_at = self.store.release_lease(&req.lease_id, &format!("agent:{}", req.agent_id)).await.map_err(map_lokiro_err)?;
        let _ = self.lease_mgr.release_by_id(&req.lease_id);
        ok_json(&LeaseReleaseResponse { released: true, released_at })
    }
}

impl LokiroMcpServer {
    async fn verify_agent_in_workspace(&self, workspace_id: &str, agent_id: &str) -> Result<AgentInfo, McpError> {
        let agent = self.store.get_agent(agent_id).await.map_err(map_lokiro_err)?;
        ensure_ws(&agent.workspace_id, workspace_id, "agent", agent_id)?;
        Ok(agent)
    }

    async fn authorize_channel_access(&self, workspace_id: &str, agent_id: &str, channel_id: &str, run_id_hint: Option<&str>, task_id_override: Option<String>, verb: &str) -> Result<(AgentInfo, Option<String>, DiscussionChannel), McpError> {
        let agent = self.verify_agent_in_workspace(workspace_id, agent_id).await?;
        let effective_task_id = task_id_override.or_else(|| agent.current_task_id.clone());
        let effective_run_id = match run_id_hint {
            Some(rid) => Some(rid.to_string()),
            None => find_latest_run_for_task(&self.store, workspace_id, effective_task_id.as_deref(), false).await.map_err(map_lokiro_err)?.map(|r| r.id),
        };
        let channel = self.store.resolve_channel(workspace_id, channel_id, effective_run_id.as_deref()).await.map_err(map_lokiro_err)?;
        if let Some(rid) = channel.run_id.as_deref() {
            let run = self.store.get_run(rid).await.map_err(map_lokiro_err)?;
            if let Some(tid) = effective_task_id.as_deref() {
                if !can_access_channel(&run.compiled_plan, tid, &channel.name) && !(channel.name.starts_with("conflict:") && channel.participant_task_ids.iter().any(|id| id == tid)) {
                    return Err(map_lokiro_err(LokiroError::PolicyViolation(format!("task '{tid}' is not permitted to {verb} channel '{}'", channel.name))));
                }
            } else if !channel.participant_task_ids.is_empty() {
                return Err(map_lokiro_err(LokiroError::PolicyViolation(format!("agent '{agent_id}' has no authorized task_id for scoped channel '{}'", channel.name))));
            }
        }
        Ok((agent, effective_task_id, channel))
    }

    async fn finalize_claimed_task(&self, workspace_id: &str, run_id_hint: Option<&str>, claimed: &mut lokiro_store::ClaimedTaskResult) -> Result<ContextPacket, McpError> {
        for lease in &claimed.leases { let _ = self.lease_mgr.track(lease.clone()); }
        let effective_run_id = run_id_hint.map(ToString::to_string).or_else(|| claimed.run_step.as_ref().map(|s| s.run_id.clone()));
        self.maybe_provision_worktree(workspace_id, effective_run_id.as_deref(), &claimed.task, claimed.run_step.as_mut()).await;
        assemble_context_packet(&self.store, workspace_id, &claimed.task.id, effective_run_id.as_deref(), None).await.map_err(map_lokiro_err)
    }

    async fn sync_workspace_leases(&self, workspace_id: &str) -> Result<Vec<FileLease>, McpError> {
        let seq = self.lease_mgr.current_seq();
        let active = self.store.list_active_leases(workspace_id).await.map_err(map_lokiro_err)?;
        let _ = self.lease_mgr.reconcile_workspace(workspace_id, active.clone(), seq);
        Ok(active)
    }

    async fn record_mcp_usage(&self, workspace_id: &str, run_id: Option<&str>, task_id: &str, agent_id: &str, u: LlmUsageStats) {
        let agent = self.store.get_agent(agent_id).await.ok();
        let (provider, transport) = (agent.as_ref().map_or(AgentProvider::Custom, |a| a.provider), agent.as_ref().map_or(AgentTransport::McpStreamableHttp, |a| a.transport));
        let model = trim_nonempty(u.model.as_deref()).map(ToString::to_string)
            .or_else(|| agent.as_ref().and_then(|a| read_nonempty_json_str(&a.metadata, "model"))).unwrap_or_else(|| provider.as_str().to_string());
        let record = LlmUsageRecord {
            id: String::new(), workspace_id: workspace_id.to_string(), run_id: run_id.map(ToString::to_string), task_id: Some(task_id.to_string()), step_id: None,
            agent_id: Some(agent_id.to_string()), provider, transport, model, phase: "mcp_reported".to_string(), input_tokens: u.input_tokens,
            cache_read_tokens: u.cache_read_tokens, cache_write_tokens: u.cache_write_tokens, output_tokens: u.output_tokens, thinking_tokens: u.thinking_tokens,
            context_window: u.context_window, context_used_tokens: u.context_used_tokens, ttft_ms: u.ttft_ms, streaming_ms: u.streaming_ms,
            duration_ms: u.duration_ms, tool_calls_count: u.tool_calls_count, tool_exec_ms: u.tool_exec_ms, cost_usd: None, cache_savings_usd: None,
            estimated: u.estimated, metadata: serde_json::json!({ "reported_via": "mcp" }), created_at: Utc::now(),
        };
        if let Err(err) = self.store.record_llm_usage(record).await { tracing::warn!(%agent_id, %task_id, error = %err, "failed to record MCP usage telemetry"); }
    }

    async fn maybe_provision_worktree(&self, workspace_id: &str, run_id: Option<&str>, task: &TaskNode, run_step: Option<&mut RunStep>) {
        let (Some(rid), Some(step)) = (run_id, run_step) else { return; };
        if task.isolation_mode != IsolationMode::GitWorktree || step.worktree_path.is_some() { return; }
        let Ok(ws) = self.store.get_workspace(workspace_id).await else { return; };
        let root_path = Path::new(&ws.root_path);
        if !root_path.join(".git").exists() { return; }
        match self.worktree_mgr.create_worktree(root_path, rid, &task.id, None).await {
            Ok(info) => { let wt = info.worktree_path.to_string_lossy().into_owned(); if self.store.update_run_step_worktree(rid, &task.id, &wt).await.is_ok() { step.worktree_path = Some(wt); } }
            Err(err) => tracing::warn!(workspace_id = %workspace_id, run_id = %rid, task_id = %task.id, error = %err, "failed to provision git worktree on task claim"),
        }
    }
}

fn format_diff_summary(d: &lokiro_runtime::DiffSummary) -> String {
    match (d.stat.is_empty(), d.patch.is_empty()) {
        (false, false) => format!("{}\n\n{}", d.stat, d.patch),
        (false, true) => d.stat.clone(),
        (true, false) => d.patch.clone(),
        (true, true) if !d.changed_files.is_empty() => format!("Changed files: {}", d.changed_files.join(", ")),
        _ => String::new(),
    }
}
