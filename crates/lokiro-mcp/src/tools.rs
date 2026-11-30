//! All 17 Lokiro MCP tools implemented via `rmcp`'s `#[tool_router]` and `#[tool]`.

use std::collections::{HashMap, HashSet};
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
use lokiro_core::{
    AgentInfo, AgentProvider, AgentStatus, AgentTransport, ApprovalKind, ApprovalRequest,
    ApprovalStatus, CompiledChannelSpec, ContextPatchProposal, DiscoveryMode, DiscussionChannel,
    DiscussionMessage, FileLease, IsolationMode, LokiroError, RunStatus, RunStep, SenderType,
    TaskNode, TaskStatus,
};
use lokiro_runtime::{DEFAULT_LEASE_TTL_SECONDS, LeaseAcquireRequest, LeaseEvaluator};

use crate::resources::assemble_context_packet;
use crate::server::{LokiroMcpServer, map_lokiro_err, ok_json};

// =============================================================================
// 1. Identity & Bounded Discovery (3 Tools)
// =============================================================================

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct AgentRegisterRequest {
    pub workspace_id: String,
    pub name: String,
    pub provider: AgentProvider,
    pub transport: AgentTransport,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub metadata: Option<Value>,
    /// Optional explicit agent ID for idempotent re-registration.
    #[serde(default)]
    pub agent_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AgentRegisterResponse {
    pub agent: AgentInfo,
    pub server_time: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct AgentHeartbeatRequest {
    pub agent_id: String,
    #[serde(default)]
    pub status: Option<AgentStatus>,
    #[serde(default)]
    pub extend_lease_ids: Vec<String>,
    #[serde(default)]
    pub ttl_seconds: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AgentHeartbeatResponse {
    pub agent_id: String,
    pub acknowledged_at: DateTime<Utc>,
    pub extended_leases: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct PeerDiscoverRequest {
    pub workspace_id: String,
    pub agent_id: String,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub task_id: Option<String>,
    /// Optional target peer task ID to validate against compiled visibility boundaries.
    #[serde(default)]
    pub peer_task_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PeerSummary {
    pub task_id: String,
    pub task_title: String,
    pub task_status: TaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_provider: Option<AgentProvider>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_status: Option<AgentStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PeerDiscoverResponse {
    pub discovery_mode: DiscoveryMode,
    pub visible_peers: Vec<PeerSummary>,
    pub channels: Vec<CompiledChannelSpec>,
}

// =============================================================================
// 2. Master Context Exchange (3 Tools)
// =============================================================================

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct ContextGetPacketRequest {
    pub workspace_id: String,
    pub task_id: String,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub token_budget: Option<usize>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct ContextReadDocRequest {
    pub workspace_id: String,
    #[serde(default)]
    pub doc_id: Option<String>,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub version: Option<i64>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct ContextProposePatchRequest {
    pub workspace_id: String,
    pub doc_id: String,
    #[serde(default)]
    pub task_id: Option<String>,
    pub agent_id: String,
    pub base_version: i64,
    pub proposed_content: String,
    pub diff_summary: String,
    pub rationale: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ContextProposePatchResponse {
    pub proposal: ContextPatchProposal,
    pub approval: ApprovalRequest,
}

// =============================================================================
// 3. Task Lifecycle (6 Tools)
// =============================================================================

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct TaskListReadyRequest {
    pub workspace_id: String,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub preferred_provider: Option<AgentProvider>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskListReadyResponse {
    pub tasks: Vec<TaskNode>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct TaskClaimRequest {
    pub workspace_id: String,
    pub task_id: String,
    pub agent_id: String,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub lease_ttl_seconds: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskClaimResponse {
    pub claimed: bool,
    pub task: TaskNode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_step: Option<RunStep>,
    pub context_packet: ContextPacket,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct TaskClaimNextRequest {
    pub workspace_id: String,
    pub agent_id: String,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub preferred_provider: Option<AgentProvider>,
    #[serde(default)]
    pub lease_ttl_seconds: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskClaimNextResponse {
    pub claimed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<TaskNode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_step: Option<RunStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_packet: Option<ContextPacket>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct TaskReportProgressRequest {
    pub workspace_id: String,
    pub task_id: String,
    pub agent_id: String,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub percent: Option<u8>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskReportProgressResponse {
    pub recorded: bool,
    pub audit_seq: i64,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct TaskSubmitHandoffRequest {
    pub workspace_id: String,
    pub task_id: String,
    pub agent_id: String,
    #[serde(default)]
    pub run_id: Option<String>,
    pub handoff_summary: String,
    #[serde(default)]
    pub diff_summary: Option<String>,
    #[serde(default)]
    pub requires_approval: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskSubmitHandoffResponse {
    pub task_status: TaskStatus,
    pub unlocked_downstream_task_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskReleaseOutcome {
    Release,
    Fail,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct TaskReleaseOrFailRequest {
    pub workspace_id: String,
    pub task_id: String,
    pub agent_id: String,
    #[serde(default)]
    pub run_id: Option<String>,
    pub outcome: TaskReleaseOutcome,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskReleaseOrFailResponse {
    pub task_status: TaskStatus,
    pub released_lease_ids: Vec<String>,
}

// =============================================================================
// 4. Bounded Discussion & HITL (3 Tools)
// =============================================================================

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct DiscussionPostRequest {
    pub workspace_id: String,
    pub channel_id: String,
    pub agent_id: String,
    #[serde(default)]
    pub task_id: Option<String>,
    pub content: String,
    #[serde(default)]
    pub reply_to_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DiscussionPostResponse {
    pub message: DiscussionMessage,
    pub remaining_budget: u32,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct DiscussionReadRequest {
    pub workspace_id: String,
    pub channel_id: String,
    pub agent_id: String,
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub since: Option<DateTime<Utc>>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DiscussionReadResponse {
    pub channel: DiscussionChannel,
    pub messages: Vec<DiscussionMessage>,
    pub human_directives_count: usize,
    pub human_directives: Vec<DiscussionMessage>,
    pub highlighted_directives: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct HumanRequestApprovalRequest {
    pub workspace_id: String,
    pub agent_id: String,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub task_id: Option<String>,
    pub kind: ApprovalKind,
    pub title: String,
    pub description: String,
    #[serde(default)]
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HumanRequestApprovalResponse {
    pub approval: ApprovalRequest,
}

// =============================================================================
// 5. Anti-Conflict File Leases (2 Tools)
// =============================================================================

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct LeaseAcquireRequestParams {
    pub workspace_id: String,
    pub task_id: String,
    pub agent_id: String,
    #[serde(default)]
    pub run_id: Option<String>,
    pub glob_pattern: String,
    #[serde(default)]
    pub exclusive: Option<bool>,
    #[serde(default)]
    pub ttl_seconds: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct LeaseAcquireResponse {
    pub lease: FileLease,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct LeaseReleaseRequest {
    pub workspace_id: String,
    pub lease_id: String,
    pub agent_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct LeaseReleaseResponse {
    pub released: bool,
    pub released_at: DateTime<Utc>,
}

// =============================================================================
// Tool Router Implementation (All 17 Tools)
// =============================================================================

#[tool_router(vis = "pub(crate)")]
impl LokiroMcpServer {
    /// Register an agent in a Lokiro workspace.
    #[tool(
        name = "agent_register",
        description = "Register or update an agent identity in a Lokiro workspace"
    )]
    pub async fn agent_register(
        &self,
        Parameters(req): Parameters<AgentRegisterRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.store
            .get_workspace(&req.workspace_id)
            .await
            .map_err(map_lokiro_err)?;

        let now = Utc::now();
        let agent = AgentInfo {
            id: req.agent_id.unwrap_or_else(|| Uuid::new_v4().to_string()),
            workspace_id: req.workspace_id,
            name: req.name,
            provider: req.provider,
            transport: req.transport,
            status: AgentStatus::Idle,
            capabilities: req.capabilities,
            current_task_id: None,
            last_heartbeat_at: now,
            metadata: req
                .metadata
                .unwrap_or_else(|| Value::Object(Default::default())),
            registered_at: now,
        };

        let saved = self
            .store
            .register_agent(agent)
            .await
            .map_err(map_lokiro_err)?;

        ok_json(&AgentRegisterResponse {
            agent: saved,
            server_time: Utc::now(),
        })
    }

    /// Record an agent heartbeat and optionally extend owned file leases.
    #[tool(
        name = "agent_heartbeat",
        description = "Send an agent heartbeat and optionally extend active file lease TTLs"
    )]
    pub async fn agent_heartbeat(
        &self,
        Parameters(req): Parameters<AgentHeartbeatRequest>,
    ) -> Result<CallToolResult, McpError> {
        let (agent, extended_leases) = self
            .store
            .heartbeat_agent(
                &req.agent_id,
                req.status,
                &req.extend_lease_ids,
                req.ttl_seconds,
            )
            .await
            .map_err(map_lokiro_err)?;

        let now = Utc::now();
        for lease_id in &extended_leases {
            let _ = self
                .lease_mgr
                .renew(lease_id, &agent.id, req.ttl_seconds, now);
        }

        ok_json(&AgentHeartbeatResponse {
            agent_id: agent.id,
            acknowledged_at: now,
            extended_leases,
        })
    }

    /// Discover bounded peers and scoped channels for the calling agent/task.
    #[tool(
        name = "peer_discover",
        description = "Discover permitted peer tasks and discussion channels within compiled visibility bounds"
    )]
    pub async fn peer_discover(
        &self,
        Parameters(req): Parameters<PeerDiscoverRequest>,
    ) -> Result<CallToolResult, McpError> {
        let agent = self
            .store
            .get_agent(&req.agent_id)
            .await
            .map_err(map_lokiro_err)?;
        if agent.workspace_id != req.workspace_id {
            return Err(map_lokiro_err(LokiroError::NotFound(format!(
                "agent '{}' in workspace '{}'",
                req.agent_id, req.workspace_id
            ))));
        }

        let effective_task_id = req.task_id.or(agent.current_task_id.clone());

        let run = if let Some(rid) = req.run_id.as_deref() {
            let run = self.store.get_run(rid).await.map_err(map_lokiro_err)?;
            if run.workspace_id != req.workspace_id {
                return Err(map_lokiro_err(LokiroError::NotFound(format!(
                    "workflow run '{rid}' in workspace '{}'",
                    req.workspace_id
                ))));
            }
            Some(run)
        } else if let Some(tid) = effective_task_id.as_deref() {
            let runs = self
                .store
                .list_runs(&req.workspace_id)
                .await
                .map_err(map_lokiro_err)?;
            runs.into_iter()
                .filter(|r| {
                    r.compiled_plan
                        .included_task_ids
                        .iter()
                        .any(|id| id == tid)
                })
                .max_by_key(|r| (r.status == RunStatus::Running, r.created_at))
        } else {
            None
        };

        let (Some(run), Some(tid)) = (run, effective_task_id) else {
            if let Some(target_peer) = req.peer_task_id {
                return Err(map_lokiro_err(LokiroError::PolicyViolation(format!(
                    "no compiled visibility scope permits discovering peer '{target_peer}'"
                ))));
            }
            return ok_json(&PeerDiscoverResponse {
                discovery_mode: DiscoveryMode::Isolated,
                visible_peers: Vec::new(),
                channels: Vec::new(),
            });
        };

        let plan = &run.compiled_plan;
        let entry = visibility_entry(plan, &tid);
        let discovery_mode = entry
            .map(|e| e.discovery_mode)
            .unwrap_or(DiscoveryMode::Isolated);

        if let Some(target_peer) = req.peer_task_id.as_deref() {
            if !can_discover(plan, &tid, target_peer) {
                return Err(map_lokiro_err(LokiroError::PolicyViolation(format!(
                    "task '{tid}' is not permitted to discover peer task '{target_peer}' under {:?}",
                    discovery_mode
                ))));
            }
        }

        let mut peer_ids: Vec<String> = allowed_peers(plan, &tid)
            .into_iter()
            .filter(|peer_id| can_discover(plan, &tid, peer_id))
            .collect();

        if let Some(target_peer) = req.peer_task_id.as_deref() {
            peer_ids.retain(|id| id == target_peer);
        }

        let peer_set: HashSet<&str> = peer_ids.iter().map(String::as_str).collect();
        let tasks = self
            .store
            .list_tasks(&req.workspace_id, None)
            .await
            .map_err(map_lokiro_err)?;
        let agents = self
            .store
            .list_agents(&req.workspace_id)
            .await
            .map_err(map_lokiro_err)?;
        let agent_map: HashMap<&str, &AgentInfo> =
            agents.iter().map(|a| (a.id.as_str(), a)).collect();

        let visible_peers = tasks
            .into_iter()
            .filter(|t| peer_set.contains(t.id.as_str()))
            .map(|t| {
                let assigned = t
                    .assigned_agent_id
                    .as_deref()
                    .and_then(|aid| agent_map.get(aid).copied());
                PeerSummary {
                    task_id: t.id,
                    task_title: t.title,
                    task_status: t.status,
                    assigned_agent_id: t.assigned_agent_id,
                    agent_name: assigned.map(|a| a.name.clone()),
                    agent_provider: assigned.map(|a| a.provider),
                    agent_status: assigned.map(|a| a.status),
                }
            })
            .collect();

        let channels = plan
            .channels
            .iter()
            .filter(|ch| can_access_channel(plan, &tid, &ch.name))
            .cloned()
            .collect();

        ok_json(&PeerDiscoverResponse {
            discovery_mode,
            visible_peers,
            channels,
        })
    }

    /// Build and return a token-budgeted Master Context & coordination packet for a task.
    #[tool(
        name = "context_get_packet",
        description = "Assemble a bounded ContextPacket for a task (pinned docs, scoped docs, upstream handoffs, leases, channels)"
    )]
    pub async fn context_get_packet(
        &self,
        Parameters(req): Parameters<ContextGetPacketRequest>,
    ) -> Result<CallToolResult, McpError> {
        let packet = assemble_context_packet(
            &self.store,
            &req.workspace_id,
            &req.task_id,
            req.run_id.as_deref(),
            req.token_budget,
        )
        .await
        .map_err(map_lokiro_err)?;

        ok_json(&packet)
    }

    /// Read a Master Context document (or a historical revision by version).
    #[tool(
        name = "context_read_doc",
        description = "Read a Master Context document by ID or slug, optionally at a specific historical version"
    )]
    pub async fn context_read_doc(
        &self,
        Parameters(req): Parameters<ContextReadDocRequest>,
    ) -> Result<CallToolResult, McpError> {
        let doc = if let Some(doc_id) = req.doc_id.as_deref() {
            let d = self
                .store
                .get_context_doc(doc_id)
                .await
                .map_err(map_lokiro_err)?;
            if d.workspace_id != req.workspace_id {
                return Err(map_lokiro_err(LokiroError::NotFound(format!(
                    "context doc '{doc_id}' in workspace '{}'",
                    req.workspace_id
                ))));
            }
            d
        } else if let Some(slug) = req.slug.as_deref() {
            self.store
                .get_context_doc_by_slug(&req.workspace_id, slug)
                .await
                .map_err(map_lokiro_err)?
        } else {
            return Err(map_lokiro_err(LokiroError::Validation(
                "either doc_id or slug must be provided".to_string(),
            )));
        };

        if let Some(version) = req.version {
            let rev = self
                .store
                .get_context_revision(&doc.id, version)
                .await
                .map_err(map_lokiro_err)?;
            ok_json(&rev)
        } else {
            ok_json(&doc)
        }
    }

    /// Propose a controlled Master Context document patch (queued for HITL approval).
    #[tool(
        name = "context_propose_patch",
        description = "Propose a version-checked Master Context patch and enqueue an approval request"
    )]
    pub async fn context_propose_patch(
        &self,
        Parameters(req): Parameters<ContextProposePatchRequest>,
    ) -> Result<CallToolResult, McpError> {
        let (proposal, approval) = self
            .store
            .propose_context_patch(
                &req.workspace_id,
                &req.doc_id,
                req.base_version,
                &req.proposed_content,
                &req.diff_summary,
                &req.rationale,
                Some(&req.agent_id),
                req.task_id.as_deref(),
            )
            .await
            .map_err(map_lokiro_err)?;

        ok_json(&ContextProposePatchResponse { proposal, approval })
    }

    /// List ready tasks in a workspace (optionally scoped to a workflow run).
    #[tool(
        name = "task_list_ready",
        description = "List tasks currently in Ready status eligible for claiming"
    )]
    pub async fn task_list_ready(
        &self,
        Parameters(req): Parameters<TaskListReadyRequest>,
    ) -> Result<CallToolResult, McpError> {
        let tasks = self
            .store
            .list_ready_tasks(
                &req.workspace_id,
                req.run_id.as_deref(),
                req.preferred_provider,
                req.limit,
            )
            .await
            .map_err(map_lokiro_err)?;

        ok_json(&TaskListReadyResponse { tasks })
    }

    /// Atomically claim a specific Ready task and return its ContextPacket.
    #[tool(
        name = "task_claim",
        description = "Atomically claim a specific Ready task, acquire SharedLock leases, and return its ContextPacket"
    )]
    pub async fn task_claim(
        &self,
        Parameters(req): Parameters<TaskClaimRequest>,
    ) -> Result<CallToolResult, McpError> {
        let mut claimed = self
            .store
            .claim_task_atomic(
                &req.workspace_id,
                req.run_id.as_deref(),
                &req.task_id,
                &req.agent_id,
                req.lease_ttl_seconds,
            )
            .await
            .map_err(map_lokiro_err)?;

        self.maybe_provision_worktree(
            &req.workspace_id,
            req.run_id.as_deref(),
            &claimed.task,
            claimed.run_step.as_mut(),
        )
        .await;

        let context_packet = assemble_context_packet(
            &self.store,
            &req.workspace_id,
            &claimed.task.id,
            req.run_id.as_deref(),
            None,
        )
        .await
        .map_err(map_lokiro_err)?;

        ok_json(&TaskClaimResponse {
            claimed: true,
            task: claimed.task,
            run_step: claimed.run_step,
            context_packet,
        })
    }

    /// Atomically claim the next available Ready task matching optional provider preference.
    #[tool(
        name = "task_claim_next",
        description = "Atomically claim the highest-priority Ready task and return its ContextPacket"
    )]
    pub async fn task_claim_next(
        &self,
        Parameters(req): Parameters<TaskClaimNextRequest>,
    ) -> Result<CallToolResult, McpError> {
        let Some(mut claimed) = self
            .store
            .claim_next_ready_task(
                &req.workspace_id,
                req.run_id.as_deref(),
                &req.agent_id,
                req.preferred_provider,
                req.lease_ttl_seconds,
            )
            .await
            .map_err(map_lokiro_err)?
        else {
            return ok_json(&TaskClaimNextResponse {
                claimed: false,
                task: None,
                run_step: None,
                context_packet: None,
            });
        };

        self.maybe_provision_worktree(
            &req.workspace_id,
            req.run_id.as_deref(),
            &claimed.task,
            claimed.run_step.as_mut(),
        )
        .await;

        let context_packet = assemble_context_packet(
            &self.store,
            &req.workspace_id,
            &claimed.task.id,
            req.run_id.as_deref(),
            None,
        )
        .await
        .map_err(map_lokiro_err)?;

        ok_json(&TaskClaimNextResponse {
            claimed: true,
            task: Some(claimed.task),
            run_step: claimed.run_step,
            context_packet: Some(context_packet),
        })
    }

    /// Record task execution progress in the append-only audit log.
    #[tool(
        name = "task_report_progress",
        description = "Report execution progress percentage and status message for a claimed task"
    )]
    pub async fn task_report_progress(
        &self,
        Parameters(req): Parameters<TaskReportProgressRequest>,
    ) -> Result<CallToolResult, McpError> {
        if let Some(pct) = req.percent
            && pct > 100
        {
            return Err(map_lokiro_err(LokiroError::Validation(format!(
                "percent must be between 0 and 100 (got {pct})"
            ))));
        }

        let ev = self
            .store
            .report_task_progress(
                &req.workspace_id,
                req.run_id.as_deref(),
                &req.task_id,
                &req.agent_id,
                req.percent,
                &req.message,
            )
            .await
            .map_err(map_lokiro_err)?;

        ok_json(&TaskReportProgressResponse {
            recorded: true,
            audit_seq: ev.seq,
        })
    }

    /// Submit task handoff, capture git worktree diff if present, enforce approval policy, and advance waves.
    #[tool(
        name = "task_submit_handoff",
        description = "Submit task completion handoff, capture Git worktree diff if present, enforce approval_policy, and advance workflow waves"
    )]
    pub async fn task_submit_handoff(
        &self,
        Parameters(req): Parameters<TaskSubmitHandoffRequest>,
    ) -> Result<CallToolResult, McpError> {
        let mut resolved_diff_summary = req.diff_summary.clone();

        if resolved_diff_summary.is_none()
            && let Some(rid) = req.run_id.as_deref()
        {
            let steps = self
                .store
                .list_run_steps(rid)
                .await
                .map_err(map_lokiro_err)?;
            if let Some(wt_path) = steps
                .into_iter()
                .find(|s| s.task_id == req.task_id)
                .and_then(|s| s.worktree_path)
            {
                let path = Path::new(&wt_path);
                if path.exists() {
                    match self.worktree_mgr.capture_diff_summary(path).await {
                        Ok(diff) => {
                            let formatted = format_diff_summary(&diff);
                            if !formatted.is_empty() {
                                resolved_diff_summary = Some(formatted);
                            }
                        }
                        Err(err) => {
                            tracing::warn!(
                                task_id = %req.task_id,
                                worktree = %wt_path,
                                error = %err,
                                "failed to capture git diff summary from worktree during handoff"
                            );
                        }
                    }
                }
            }
        }

        let handoff = self
            .store
            .submit_task_handoff(
                &req.workspace_id,
                req.run_id.as_deref(),
                &req.task_id,
                &req.agent_id,
                &req.handoff_summary,
                resolved_diff_summary.as_deref(),
                req.requires_approval.unwrap_or(false),
            )
            .await
            .map_err(map_lokiro_err)?;

        ok_json(&TaskSubmitHandoffResponse {
            task_status: handoff.task_status,
            unlocked_downstream_task_ids: handoff.unlocked_downstream_task_ids,
            approval_id: handoff.approval_id,
        })
    }

    /// Release a claimed task back to Ready or mark it Failed, releasing held leases.
    #[tool(
        name = "task_release_or_fail",
        description = "Release a claimed task back to Ready or fail it, releasing any active file leases"
    )]
    pub async fn task_release_or_fail(
        &self,
        Parameters(req): Parameters<TaskReleaseOrFailRequest>,
    ) -> Result<CallToolResult, McpError> {
        let fail = matches!(req.outcome, TaskReleaseOutcome::Fail);
        let (task_status, released_lease_ids) = self
            .store
            .release_or_fail_task(
                &req.workspace_id,
                req.run_id.as_deref(),
                &req.task_id,
                &req.agent_id,
                fail,
                &req.reason,
            )
            .await
            .map_err(map_lokiro_err)?;

        for lid in &released_lease_ids {
            let _ = self.lease_mgr.release(&req.workspace_id, lid, &req.agent_id);
        }

        ok_json(&TaskReleaseOrFailResponse {
            task_status,
            released_lease_ids,
        })
    }

    /// Post a message to a bounded discussion channel, enforcing channel access and message budgets.
    #[tool(
        name = "discussion_post",
        description = "Post a message to a bounded discussion channel, enforcing visibility scope and message budget"
    )]
    pub async fn discussion_post(
        &self,
        Parameters(req): Parameters<DiscussionPostRequest>,
    ) -> Result<CallToolResult, McpError> {
        let agent = self
            .store
            .get_agent(&req.agent_id)
            .await
            .map_err(map_lokiro_err)?;
        if agent.workspace_id != req.workspace_id {
            return Err(map_lokiro_err(LokiroError::NotFound(format!(
                "agent '{}' in workspace '{}'",
                req.agent_id, req.workspace_id
            ))));
        }

        let channel = self
            .store
            .get_channel(&req.channel_id)
            .await
            .map_err(map_lokiro_err)?;
        if channel.workspace_id != req.workspace_id {
            return Err(map_lokiro_err(LokiroError::NotFound(format!(
                "discussion channel '{}' in workspace '{}'",
                req.channel_id, req.workspace_id
            ))));
        }

        let effective_task_id = req.task_id.or(agent.current_task_id);
        if let Some(rid) = channel.run_id.as_deref() {
            let run = self.store.get_run(rid).await.map_err(map_lokiro_err)?;
            if let Some(tid) = effective_task_id.as_deref() {
                if !can_access_channel(&run.compiled_plan, tid, &channel.name) {
                    return Err(map_lokiro_err(LokiroError::PolicyViolation(format!(
                        "task '{tid}' is not permitted to access channel '{}'",
                        channel.name
                    ))));
                }
            } else if !channel.participant_task_ids.is_empty() {
                return Err(map_lokiro_err(LokiroError::PolicyViolation(format!(
                    "agent '{}' has no authorized task_id for scoped channel '{}'",
                    req.agent_id, channel.name
                ))));
            }
        }

        let (message, remaining_budget) = self
            .store
            .post_discussion_message(
                &req.channel_id,
                &agent.id,
                &agent.name,
                SenderType::Agent,
                effective_task_id.as_deref(),
                &req.content,
                req.reply_to_id.as_deref(),
            )
            .await
            .map_err(map_lokiro_err)?;

        ok_json(&DiscussionPostResponse {
            message,
            remaining_budget,
        })
    }

    /// Read messages from a bounded discussion channel and highlight `[HUMAN DIRECTOR]` directives.
    #[tool(
        name = "discussion_read",
        description = "Read discussion messages in a channel and highlight [HUMAN DIRECTOR] directives"
    )]
    pub async fn discussion_read(
        &self,
        Parameters(req): Parameters<DiscussionReadRequest>,
    ) -> Result<CallToolResult, McpError> {
        let agent = self
            .store
            .get_agent(&req.agent_id)
            .await
            .map_err(map_lokiro_err)?;
        if agent.workspace_id != req.workspace_id {
            return Err(map_lokiro_err(LokiroError::NotFound(format!(
                "agent '{}' in workspace '{}'",
                req.agent_id, req.workspace_id
            ))));
        }

        let channel = self
            .store
            .get_channel(&req.channel_id)
            .await
            .map_err(map_lokiro_err)?;
        if channel.workspace_id != req.workspace_id {
            return Err(map_lokiro_err(LokiroError::NotFound(format!(
                "discussion channel '{}' in workspace '{}'",
                req.channel_id, req.workspace_id
            ))));
        }

        let effective_task_id = req.task_id.or(agent.current_task_id);
        if let Some(rid) = channel.run_id.as_deref()
            && let Some(tid) = effective_task_id.as_deref()
        {
            let run = self.store.get_run(rid).await.map_err(map_lokiro_err)?;
            if !can_access_channel(&run.compiled_plan, tid, &channel.name) {
                return Err(map_lokiro_err(LokiroError::PolicyViolation(format!(
                    "task '{tid}' is not permitted to read channel '{}'",
                    channel.name
                ))));
            }
        }

        let messages = self
            .store
            .list_discussion_messages(&req.channel_id, req.since, req.limit)
            .await
            .map_err(map_lokiro_err)?;

        let human_directives: Vec<DiscussionMessage> = messages
            .iter()
            .filter(|m| m.sender_type == SenderType::HumanDirector)
            .cloned()
            .collect();
        let human_directives_count = human_directives.len();
        let highlighted_directives: Vec<String> = human_directives
            .iter()
            .map(|m| {
                if m.content.contains("[HUMAN DIRECTOR]") {
                    format!("{}: {}", m.sender_name, m.content)
                } else {
                    format!("[HUMAN DIRECTOR] {}: {}", m.sender_name, m.content)
                }
            })
            .collect();

        ok_json(&DiscussionReadResponse {
            channel,
            messages,
            human_directives_count,
            human_directives,
            highlighted_directives,
        })
    }

    /// Create a Human-in-the-Loop approval request in the workspace queue.
    #[tool(
        name = "human_request_approval",
        description = "Request Human-in-the-Loop approval for a command, task step, override, or custom action"
    )]
    pub async fn human_request_approval(
        &self,
        Parameters(req): Parameters<HumanRequestApprovalRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.store
            .get_workspace(&req.workspace_id)
            .await
            .map_err(map_lokiro_err)?;

        let approval = ApprovalRequest {
            id: Uuid::new_v4().to_string(),
            workspace_id: req.workspace_id,
            run_id: req.run_id,
            task_id: req.task_id,
            agent_id: Some(req.agent_id),
            kind: req.kind,
            title: req.title,
            description: req.description,
            payload: req.payload,
            status: ApprovalStatus::Pending,
            decided_by: None,
            decision_note: None,
            created_at: Utc::now(),
            decided_at: None,
        };

        let created = self
            .store
            .create_approval(approval)
            .await
            .map_err(map_lokiro_err)?;

        ok_json(&HumanRequestApprovalResponse { approval: created })
    }

    /// Acquire a TTL-backed glob file lease enforcing task scopes and anti-conflict rules.
    #[tool(
        name = "lease_acquire",
        description = "Acquire a TTL-backed glob file lease within task read/write scope boundaries"
    )]
    pub async fn lease_acquire(
        &self,
        Parameters(req): Parameters<LeaseAcquireRequestParams>,
    ) -> Result<CallToolResult, McpError> {
        let task = self
            .store
            .get_task(&req.task_id)
            .await
            .map_err(map_lokiro_err)?;
        if task.workspace_id != req.workspace_id {
            return Err(map_lokiro_err(LokiroError::NotFound(format!(
                "task '{}' in workspace '{}'",
                req.task_id, req.workspace_id
            ))));
        }

        let exclusive = req.exclusive.unwrap_or(true);
        let normalized_glob =
            LeaseEvaluator::validate_task_lease_scope(&task, &req.glob_pattern, exclusive)
                .map_err(map_lokiro_err)?;

        let now = Utc::now();
        let active = self
            .store
            .list_active_leases(&req.workspace_id)
            .await
            .map_err(map_lokiro_err)?;
        let conflicts = LeaseEvaluator::find_conflicts(
            &req.workspace_id,
            &req.task_id,
            &req.agent_id,
            &normalized_glob,
            exclusive,
            &active,
            now,
        )
        .map_err(map_lokiro_err)?;
        if let Some(first) = conflicts.first() {
            return Err(map_lokiro_err(LokiroError::LeaseDenied(format!(
                "pattern '{}' conflicts with active {} lease '{}' held by agent '{}' on task '{}'",
                normalized_glob,
                if first.exclusive { "exclusive" } else { "shared" },
                first.glob_pattern,
                first.agent_id,
                first.task_id
            ))));
        }

        let ttl = req.ttl_seconds.unwrap_or(DEFAULT_LEASE_TTL_SECONDS);
        let lease = self
            .store
            .acquire_lease(
                &req.workspace_id,
                req.run_id.as_deref(),
                &req.task_id,
                &req.agent_id,
                &normalized_glob,
                exclusive,
                ttl,
            )
            .await
            .map_err(map_lokiro_err)?;

        let _ = self.lease_mgr.acquire(
            LeaseAcquireRequest {
                workspace_id: lease.workspace_id.clone(),
                run_id: lease.run_id.clone(),
                task_id: lease.task_id.clone(),
                agent_id: lease.agent_id.clone(),
                glob_pattern: lease.glob_pattern.clone(),
                exclusive: lease.exclusive,
                ttl_seconds: Some(ttl),
            },
            now,
        );

        ok_json(&LeaseAcquireResponse { lease })
    }

    /// Release an active file lease held by the requesting agent.
    #[tool(
        name = "lease_release",
        description = "Release an active file lease owned by the requesting agent"
    )]
    pub async fn lease_release(
        &self,
        Parameters(req): Parameters<LeaseReleaseRequest>,
    ) -> Result<CallToolResult, McpError> {
        let active = self
            .store
            .list_active_leases(&req.workspace_id)
            .await
            .map_err(map_lokiro_err)?;
        if let Some(lease) = active.iter().find(|l| l.id == req.lease_id)
            && lease.agent_id != req.agent_id
        {
            return Err(map_lokiro_err(LokiroError::PolicyViolation(format!(
                "agent '{}' cannot release lease '{}' owned by '{}'",
                req.agent_id, req.lease_id, lease.agent_id
            ))));
        }

        let released_at = self
            .store
            .release_lease(&req.lease_id, &format!("agent:{}", req.agent_id))
            .await
            .map_err(map_lokiro_err)?;

        let _ = self
            .lease_mgr
            .release(&req.workspace_id, &req.lease_id, &req.agent_id);

        ok_json(&LeaseReleaseResponse {
            released: true,
            released_at,
        })
    }
}

impl LokiroMcpServer {
    async fn maybe_provision_worktree(
        &self,
        workspace_id: &str,
        run_id: Option<&str>,
        task: &TaskNode,
        run_step: Option<&mut RunStep>,
    ) {
        if task.isolation_mode != IsolationMode::GitWorktree {
            return;
        }
        let Some(rid) = run_id else {
            return;
        };
        let Some(step) = run_step else {
            return;
        };
        if step.worktree_path.is_some() {
            return;
        }
        let Ok(ws) = self.store.get_workspace(workspace_id).await else {
            return;
        };
        let root_path = Path::new(&ws.root_path);
        if !root_path.join(".git").exists() {
            return;
        }

        match self
            .worktree_mgr
            .create_worktree(root_path, rid, &task.id, None)
            .await
        {
            Ok(info) => {
                let wt_str = info.worktree_path.to_string_lossy().into_owned();
                if self
                    .store
                    .update_run_step_worktree(rid, &task.id, &wt_str)
                    .await
                    .is_ok()
                {
                    step.worktree_path = Some(wt_str);
                }
            }
            Err(err) => {
                tracing::warn!(
                    workspace_id = %workspace_id,
                    run_id = %rid,
                    task_id = %task.id,
                    error = %err,
                    "failed to provision git worktree on task claim"
                );
            }
        }
    }
}

fn format_diff_summary(diff: &lokiro_runtime::DiffSummary) -> String {
    if !diff.stat.is_empty() && !diff.patch.is_empty() {
        format!("{}\n\n{}", diff.stat, diff.patch)
    } else if !diff.stat.is_empty() {
        diff.stat.clone()
    } else if !diff.patch.is_empty() {
        diff.patch.clone()
    } else if !diff.changed_files.is_empty() {
        format!("Changed files: {}", diff.changed_files.join(", "))
    } else {
        String::new()
    }
}
