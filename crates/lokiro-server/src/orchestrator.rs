//! Background orchestrator loop, lease TTL reaper, approval bridge relay, and mock worker dispatcher.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::sync::{Semaphore, broadcast, mpsc};
use tokio::task::{JoinHandle, JoinSet};
use uuid::Uuid;

use lokiro_core::{
    AgentInfo, AgentProvider, AgentStatus, AgentTransport, AncestorContextSlice, ApprovalKind,
    ApprovalPolicy, ApprovalRequest, ApprovalStatus, AuditEvent, CompileOptions, CompiledPlan,
    DiscussionChannel, EdgeKind, IsolationMode, LlmUsageRecord, LlmUsageStats, LokiroError,
    LokiroResult, MAX_CHILDREN_PER_PARENT, MasterContextDoc, PatchStatus, ReasoningEffort,
    SenderType, SiblingTaskSlice, TaskAuthorType, TaskEdge, TaskNode, TaskStatus,
    UpstreamHandoffSlice, build_context_packet, compile_workflow_with_docs,
    compiler::scopes_overlap, default_context_window, estimate_tokens,
    policy::{allowed_channels, allowed_peers}, short_sha256, truncate_text_bounded,
};
use lokiro_store::{
    CreateSubtaskInput, PendingWorktreeMergeRecord, RunDispatchMode, RunRuntimeState, RuntimeJob,
    RuntimeJobKind, RuntimeJobStatus, SharedSessionRecord, TaskUpdatePatch,
    WorktreeConflictStatus, WorktreeMergeConflictRecord,
};
use lokiro_runtime::{
    AdapterEvent, AntigravityCliAdapter, AntigravityConnector, AntigravityConversationAdapter,
    ApprovalBridge, BoxFuture, CodexApiAdapter, CodexAppServerAdapter, CodexExecAdapter,
    ConversationTurn, DEFAULT_ANTIGRAVITY_MODEL, DEFAULT_CODEX_API_MODEL, DEFAULT_GEMINI_MODEL,
    ExecutionContext, GeminiApiAdapter, MergeConflictDetails, MergeWorktreeOutcome,
    MockAgentAdapter, MockAgentConfig, MockRuntimeCallbacks, RuntimeAdapter, SessionContinuation,
    WorktreeInfo, find_antigravity_model_preset, find_binary_in_path, resolve_git_binary,
    short_id,
};

use crate::state::{
    AppState, OrchestratorCommand, OrchestratorModelOverride, PendingWorktreeMerge,
    SharedConversationSession,
};

/// Default interval for sweeping expired file leases and running the recovery watchdog (15 seconds).
pub const LEASE_REAPER_INTERVAL: Duration = Duration::from_secs(15);

/// Maximum number of concurrent top-down task decompositions across branches/batches (`< 16`).
pub const MAX_PARALLEL_DECOMPOSES: usize = 8;

/// Maximum automatic crash/error recovery attempts per task/job before failing cleanly.
pub const MAX_RECOVERY_ATTEMPTS: u32 = 2;

const MAX_STORED_TURN_CHARS: usize = 6_000;
const MAX_SESSION_HISTORY_TOKENS: usize = 24_000;
const MAX_ANCESTOR_SUMMARY_CHARS: usize = 1_500;
const MAX_HANDOFF_PROMPT_CHARS: usize = 2_000;
const MAX_CHANNEL_MSG_CHARS: usize = 800;

/// Summary returned by startup and on-demand crash/error recovery.
#[derive(Debug, Clone, Default, Serialize)]
pub struct RecoveryReport {
    pub recovered_runs: usize,
    pub reattached_decomposes: usize,
    pub finalized_decomposes: usize,
    pub retried_decomposes: usize,
    pub failed_decomposes: usize,
    pub reattached_steps: usize,
    pub reset_steps: usize,
    pub completed_empty_runs: usize,
    pub expired_approvals: usize,
}

impl RecoveryReport {
    fn has_activity(&self) -> bool {
        self.reattached_decomposes > 0
            || self.finalized_decomposes > 0
            || self.retried_decomposes > 0
            || self.failed_decomposes > 0
            || self.reattached_steps > 0
            || self.reset_steps > 0
            || self.completed_empty_runs > 0
            || self.expired_approvals > 0
    }
}

async fn ensure_run_runtime_state(
    store: &lokiro_store::Store,
    run_id: &str,
    workspace_id: &str,
    dispatch_mode: RunDispatchMode,
) -> LokiroResult<RunRuntimeState> {
    if let Some(mut existing) = store.get_run_runtime_state(run_id).await? {
        if existing.dispatch_mode != dispatch_mode && dispatch_mode != RunDispatchMode::None {
            existing.dispatch_mode = dispatch_mode;
            existing.updated_at = Utc::now();
            return store.upsert_run_runtime_state(existing).await;
        }
        return Ok(existing);
    }
    store
        .upsert_run_runtime_state(RunRuntimeState {
            run_id: run_id.to_string(),
            workspace_id: workspace_id.to_string(),
            dispatch_mode,
            decomposing: false,
            override_provider: None,
            override_model: None,
            override_effort: None,
            recovery_attempts: 0,
            last_error: None,
            updated_at: Utc::now(),
        })
        .await
}

async fn run_dispatch_mode(store: &lokiro_store::Store, run_id: &str) -> RunDispatchMode {
    store
        .get_run_runtime_state(run_id)
        .await
        .ok()
        .flatten()
        .map(|s| s.dispatch_mode)
        .unwrap_or(RunDispatchMode::None)
}

async fn run_model_override(
    store: &lokiro_store::Store,
    run_id: &str,
) -> Option<OrchestratorModelOverride> {
    let rt = store.get_run_runtime_state(run_id).await.ok().flatten()?;
    if rt.override_provider.is_some()
        || rt.override_model.is_some()
        || rt.override_effort.is_some()
    {
        Some(OrchestratorModelOverride {
            provider: rt.override_provider,
            model: rt.override_model,
            effort: rt.override_effort,
        })
    } else {
        None
    }
}

async fn is_run_decomposing(store: &lokiro_store::Store, run_id: &str) -> bool {
    store
        .get_run_runtime_state(run_id)
        .await
        .ok()
        .flatten()
        .is_some_and(|s| s.decomposing)
}

async fn persist_pending_worktree_merge(
    store: &lokiro_store::Store,
    item: &PendingWorktreeMerge,
) -> LokiroResult<()> {
    store
        .upsert_pending_worktree_merge(PendingWorktreeMergeRecord {
            run_id: item.run_id.clone(),
            task_id: item.task_id.clone(),
            repo_root: item.worktree.repo_root.to_string_lossy().to_string(),
            worktree_path: item.worktree.worktree_path.to_string_lossy().to_string(),
            branch: item.worktree.branch.clone(),
            target_branch: item.target_branch.clone(),
            created_at: Utc::now(),
        })
        .await
}

fn record_to_pending_merge(rec: PendingWorktreeMergeRecord) -> PendingWorktreeMerge {
    PendingWorktreeMerge {
        worktree: WorktreeInfo {
            repo_root: std::path::PathBuf::from(rec.repo_root),
            worktree_path: std::path::PathBuf::from(rec.worktree_path),
            branch: rec.branch,
            base_ref: rec.target_branch.clone(),
        },
        target_branch: rec.target_branch,
        run_id: rec.run_id,
        task_id: rec.task_id,
    }
}

async fn take_pending_worktree_merge_item(
    store: &lokiro_store::Store,
    run_id: &str,
    task_id: &str,
) -> Option<PendingWorktreeMerge> {
    store
        .take_pending_worktree_merge(run_id, task_id)
        .await
        .ok()
        .flatten()
        .map(record_to_pending_merge)
}

async fn take_all_pending_worktree_merges_items(
    store: &lokiro_store::Store,
    run_id: &str,
) -> Vec<PendingWorktreeMerge> {
    store
        .take_all_pending_worktree_merges_for_run(run_id)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(record_to_pending_merge)
        .collect()
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct PersistedSharedSessionV2 {
    #[serde(default = "default_session_schema_version")]
    version: u32,
    #[serde(default)]
    frozen_system_prompt: Option<String>,
    #[serde(default)]
    prefix_sha256: Option<String>,
    #[serde(default)]
    seen_doc_versions: BTreeMap<String, i64>,
    #[serde(default)]
    seen_message_ids: Vec<String>,
    #[serde(default)]
    seen_handoff_fingerprints: BTreeMap<String, String>,
    #[serde(default)]
    seen_supplement_count: usize,
    #[serde(default)]
    seen_task_ids: Vec<String>,
    #[serde(default)]
    turns: Vec<ConversationTurn>,
}

const fn default_session_schema_version() -> u32 {
    2
}

async fn load_shared_session(
    store: &lokiro_store::Store,
    scope_key: &str,
    parent_task_id: &str,
) -> Option<SharedConversationSession> {
    let rec = store
        .get_shared_session(scope_key, parent_task_id)
        .await
        .ok()
        .flatten()?;
    if rec.turns_json.is_object() {
        let v2 = serde_json::from_value::<PersistedSharedSessionV2>(rec.turns_json)
            .unwrap_or_default();
        return Some(SharedConversationSession {
            conversation_id: rec.conversation_id,
            provider: rec.provider,
            transport: rec.transport,
            model: rec.model,
            turns: v2.turns,
            frozen_system_prompt: v2.frozen_system_prompt,
            prefix_sha256: v2.prefix_sha256,
            seen_doc_versions: v2.seen_doc_versions,
            seen_message_ids: v2.seen_message_ids,
            seen_handoff_fingerprints: v2.seen_handoff_fingerprints,
            seen_supplement_count: v2.seen_supplement_count,
            seen_task_ids: v2.seen_task_ids,
        });
    }
    let turns = serde_json::from_value::<Vec<ConversationTurn>>(rec.turns_json).unwrap_or_default();
    Some(SharedConversationSession {
        conversation_id: rec.conversation_id,
        provider: rec.provider,
        transport: rec.transport,
        model: rec.model,
        turns,
        frozen_system_prompt: None,
        prefix_sha256: None,
        seen_doc_versions: BTreeMap::new(),
        seen_message_ids: Vec::new(),
        seen_handoff_fingerprints: BTreeMap::new(),
        seen_supplement_count: 0,
        seen_task_ids: Vec::new(),
    })
}

async fn save_shared_session(
    store: &lokiro_store::Store,
    scope_key: &str,
    parent_task_id: &str,
    session: &SharedConversationSession,
) {
    let v2 = PersistedSharedSessionV2 {
        version: 2,
        frozen_system_prompt: session.frozen_system_prompt.clone(),
        prefix_sha256: session.prefix_sha256.clone(),
        seen_doc_versions: session.seen_doc_versions.clone(),
        seen_message_ids: session.seen_message_ids.clone(),
        seen_handoff_fingerprints: session.seen_handoff_fingerprints.clone(),
        seen_supplement_count: session.seen_supplement_count,
        seen_task_ids: session.seen_task_ids.clone(),
        turns: session.turns.clone(),
    };
    let turns_json = serde_json::to_value(&v2).unwrap_or_else(|_| json!({ "version": 2, "turns": [] }));
    let _ = store
        .upsert_shared_session(SharedSessionRecord {
            scope_key: scope_key.to_string(),
            parent_task_id: parent_task_id.to_string(),
            conversation_id: session.conversation_id.clone(),
            provider: session.provider,
            transport: session.transport,
            model: session.model.clone(),
            turns_json,
            updated_at: Utc::now(),
        })
        .await;
}

fn append_session_turn_bounded(
    turns: &mut Vec<ConversationTurn>,
    user_text: String,
    assistant_text: String,
) {
    let bounded_user = if user_text.chars().count() > MAX_STORED_TURN_CHARS * 2 {
        truncate_text_bounded(&user_text, MAX_STORED_TURN_CHARS * 2)
    } else {
        user_text
    };
    let bounded_assistant = truncate_text_bounded(&assistant_text, MAX_STORED_TURN_CHARS);

    turns.push(ConversationTurn {
        role: "user".to_string(),
        text: bounded_user,
    });
    turns.push(ConversationTurn {
        role: "assistant".to_string(),
        text: bounded_assistant,
    });

    let total_tokens: usize = turns.iter().map(|t| estimate_tokens(&t.text)).sum();
    if total_tokens > MAX_SESSION_HISTORY_TOKENS && turns.len() > 6 {
        // Keep Turn 0 (indices 0..2: decompose/anchor pair) and the last 4 turns intact;
        // compact middle turns [2..turns.len()-4] into a single concise summary pair.
        let split_end = turns.len().saturating_sub(4);
        let middle = &turns[2..split_end];
        let compacted_snippets: Vec<String> = middle
            .iter()
            .map(|t| {
                let single_line = t.text.lines().next().unwrap_or("").trim();
                format!("[{}]: {}", t.role, truncate_text_bounded(single_line, 240))
            })
            .collect();
        let summary_user = format!(
            "[Compacted {} intermediate conversation turns]\n{}",
            middle.len(),
            truncate_text_bounded(&compacted_snippets.join("\n"), 2_000)
        );
        let summary_assistant =
            "Acknowledged prior intermediate turns; continuing with latest context.".to_string();

        let mut next = Vec::with_capacity(8);
        next.extend_from_slice(&turns[..2]);
        next.push(ConversationTurn {
            role: "user".to_string(),
            text: summary_user,
        });
        next.push(ConversationTurn {
            role: "assistant".to_string(),
            text: summary_assistant,
        });
        next.extend_from_slice(&turns[split_end..]);
        *turns = next;
    }
}

/// Best-effort compaction of the OS process heap (and optional startup working set trim) on Windows.
fn trim_process_memory(trim_working_set: bool) {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut std::ffi::c_void;
            fn SetProcessWorkingSetSize(
                process: *mut std::ffi::c_void,
                min_size: usize,
                max_size: usize,
            ) -> i32;
            fn GetProcessHeap() -> *mut std::ffi::c_void;
            fn HeapCompact(heap: *mut std::ffi::c_void, flags: u32) -> usize;
        }
        // SAFETY: Standard Win32 calls using the current process pseudo-handle and default heap handle.
        unsafe {
            let heap = GetProcessHeap();
            if !heap.is_null() {
                let _ = HeapCompact(heap, 0);
            }
            if trim_working_set {
                let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = trim_working_set;
    }
}

/// Spawns the background orchestrator loop listening to `store.subscribe_audit()`,
/// orchestrator commands, and the periodic lease TTL + recovery watchdog reaper.
pub fn spawn_orchestrator(
    state: AppState,
    mut cmd_rx: mpsc::Receiver<OrchestratorCommand>,
) -> JoinHandle<()> {
    let mut audit_rx = state.store.subscribe_audit();
    tokio::spawn(async move {
        if let Err(err) = recover_orchestrator_state(&state).await {
            tracing::warn!(error = %err, "startup orchestrator recovery failed");
        }
        state.reconcile_all_leases().await;
        state.store.compact_memory().await;
        trim_process_memory(true);

        let mut reaper = tokio::time::interval(LEASE_REAPER_INTERVAL);
        // Consume the immediate first tick so startup doesn't run a redundant sweep.
        reaper.tick().await;
        let mut reaper_ticks: u64 = 0;

        loop {
            tokio::select! {
                cmd = cmd_rx.recv() => {
                    match cmd {
                        Some(OrchestratorCommand::DispatchMock { run_id }) => {
                            if let Err(err) = dispatch_mock_workers(&state, &run_id).await {
                                tracing::warn!(%run_id, error = %err, "failed to dispatch mock workers");
                            }
                        }
                        Some(OrchestratorCommand::DispatchLive { run_id }) => {
                            if let Err(err) = dispatch_live_workers(&state, &run_id).await {
                                tracing::warn!(%run_id, error = %err, "failed to dispatch live workers");
                            }
                        }
                        Some(OrchestratorCommand::RunResumed { run_id }) => {
                            match run_dispatch_mode(&state.store, &run_id).await {
                                RunDispatchMode::Mock => {
                                    if let Err(err) = dispatch_mock_wave(&state, &run_id).await {
                                        tracing::warn!(%run_id, error = %err, "failed to dispatch resumed mock wave");
                                    }
                                }
                                RunDispatchMode::Live => {
                                    if let Err(err) = dispatch_live_wave(&state, &run_id).await {
                                        tracing::warn!(%run_id, error = %err, "failed to dispatch resumed live wave");
                                    }
                                }
                                RunDispatchMode::None => {}
                            }
                        }
                        Some(OrchestratorCommand::RunCancelled { run_id }) => {
                            cleanup_run_orchestrator_state(&state, &run_id, true).await;
                        }
                        Some(OrchestratorCommand::RecoverRun { run_id }) => {
                            if let Err(err) = recover_run(&state, &run_id).await {
                                tracing::warn!(%run_id, error = %err, "on-demand run recovery failed");
                            }
                        }
                        Some(OrchestratorCommand::ApprovalResolved {
                            approval_id,
                            approved,
                            continue_with_supplement,
                            auto_redispatch,
                        }) => {
                            let state_c = state.clone();
                            tokio::spawn(async move {
                                handle_approval_resolved(
                                    &state_c,
                                    &approval_id,
                                    approved,
                                    continue_with_supplement,
                                    auto_redispatch,
                                )
                                .await;
                            });
                        }
                        Some(OrchestratorCommand::RetryConflictResolution {
                            conflict_id,
                            human_guidance,
                        }) => {
                            let state_c = state.clone();
                            tokio::spawn(async move {
                                if let Err(err) = retry_conflict_resolution(
                                    &state_c,
                                    &conflict_id,
                                    human_guidance.as_deref(),
                                )
                                .await
                                {
                                    tracing::warn!(
                                        %conflict_id,
                                        error = %err,
                                        "retry_conflict_resolution failed"
                                    );
                                }
                            });
                        }
                        None => break,
                    }
                }
                ev_res = audit_rx.recv() => {
                    match ev_res {
                        Ok(ev) => handle_audit_event(&state, ev).await,
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::debug!(skipped, "orchestrator audit subscriber lagged");
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
                _ = reaper.tick() => {
                    reaper_ticks = reaper_ticks.wrapping_add(1);
                    if let Err(err) = state.store.expire_stale_leases().await {
                        tracing::debug!(error = %err, "lease TTL reaper failed");
                    }
                    let _ = state.lease_mgr.sweep_expired(Utc::now());
                    state.reconcile_all_leases().await;
                    run_watchdog_tick(&state).await;
                    if reaper_ticks.is_multiple_of(20) {
                        state.store.compact_memory().await;
                        trim_process_memory(false);
                    }
                }
            }
        }
    })
}

async fn resolve_antigravity_adapter_for_recovery(
    state: &AppState,
) -> Option<AntigravityConversationAdapter> {
    if let Some(ov) = state
        .antigravity_conversation_override
        .read()
        .await
        .as_ref()
    {
        return Some(ov.clone());
    }
    AntigravityConversationAdapter::from_env()
}

fn parse_provider_str(s: &str) -> Option<AgentProvider> {
    serde_json::from_value(Value::String(s.to_string())).ok()
}

fn parse_transport_str(s: &str) -> Option<AgentTransport> {
    serde_json::from_value(Value::String(s.to_string())).ok()
}

fn extract_conversation_state_and_summary(payload: &Value) -> (&str, String, Option<String>) {
    let conv = payload.get("conversation").unwrap_or(payload);
    let conv_state = conv.get("state");
    let run_state = conv_state
        .and_then(|s| s.get("runState"))
        .and_then(Value::as_str)
        .unwrap_or("RUN_STATE_IDLE");
    let summary = conv_state
        .and_then(|s| s.get("summary"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let resolved_model = AntigravityConversationAdapter::extract_conversation_model(payload);
    (run_state, summary, resolved_model)
}

async fn reconstruct_legacy_run_state_if_needed(
    state: &AppState,
    run: &lokiro_core::WorkflowRun,
) -> LokiroResult<RunRuntimeState> {
    if let Some(existing) = state.store.get_run_runtime_state(&run.id).await? {
        return Ok(existing);
    }

    let events = state
        .store
        .list_timeline(&run.workspace_id, Some(&run.id), None, None, Some(500))
        .await?;
    let mut dispatch_mode = RunDispatchMode::None;
    let mut decomposing = false;

    #[derive(Default)]
    struct LegacyDecomposeTrack {
        provider: Option<AgentProvider>,
        transport: Option<AgentTransport>,
        agent_id: Option<String>,
        conversation_id: Option<String>,
        model: Option<String>,
    }

    let mut open_decomposes: HashMap<String, LegacyDecomposeTrack> = HashMap::new();
    let mut step_conversations: HashMap<String, (Option<AgentProvider>, Option<AgentTransport>, String, Option<String>)> =
        HashMap::new();

    for ev in &events {
        match ev.event_type.as_str() {
            "orchestrator.mock_dispatched" => {
                dispatch_mode = RunDispatchMode::Mock;
            }
            "orchestrator.step_dispatched" => {
                dispatch_mode = RunDispatchMode::Live;
            }
            "run.decomposing_started" => {
                decomposing = true;
                match ev.payload.get("mode").and_then(Value::as_str) {
                    Some("mock") => dispatch_mode = RunDispatchMode::Mock,
                    Some("live") => dispatch_mode = RunDispatchMode::Live,
                    _ if dispatch_mode == RunDispatchMode::None => {
                        dispatch_mode = RunDispatchMode::Live;
                    }
                    _ => {}
                }
            }
            "run.decomposing_completed" | "run.cancelled" | "run.failed" | "run.completed" => {
                decomposing = false;
            }
            "task.decompose_dispatched" => {
                let provider = ev
                    .payload
                    .get("provider")
                    .and_then(Value::as_str)
                    .and_then(parse_provider_str);
                let transport = ev
                    .payload
                    .get("transport")
                    .and_then(Value::as_str)
                    .and_then(parse_transport_str);
                let model = ev
                    .payload
                    .get("effective_model")
                    .or_else(|| ev.payload.get("requested_model"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                if provider == Some(AgentProvider::Mock) {
                    dispatch_mode = RunDispatchMode::Mock;
                } else if dispatch_mode == RunDispatchMode::None {
                    dispatch_mode = RunDispatchMode::Live;
                }
                if let Some(tid) = ev.task_id.as_ref() {
                    open_decomposes.insert(
                        tid.clone(),
                        LegacyDecomposeTrack {
                            provider,
                            transport,
                            agent_id: ev.agent_id.clone(),
                            conversation_id: None,
                            model,
                        },
                    );
                }
            }
            "task.conversation_state" => {
                let Some(tid) = ev.task_id.as_ref() else {
                    continue;
                };
                let Some(cid) = ev
                    .payload
                    .get("conversation_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                else {
                    continue;
                };
                let phase = ev.payload.get("phase").and_then(Value::as_str);
                let provider = ev
                    .payload
                    .get("provider")
                    .and_then(Value::as_str)
                    .and_then(parse_provider_str);
                let transport = ev
                    .payload
                    .get("transport")
                    .and_then(Value::as_str)
                    .and_then(parse_transport_str);
                let model = ev
                    .payload
                    .get("resolved_model")
                    .or_else(|| ev.payload.get("effective_model"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                if phase == Some("decomposing") || open_decomposes.contains_key(tid) {
                    let entry = open_decomposes.entry(tid.clone()).or_default();
                    entry.conversation_id = Some(cid);
                    if entry.provider.is_none() {
                        entry.provider = provider;
                    }
                    if entry.transport.is_none() {
                        entry.transport = transport;
                    }
                    if entry.model.is_none() {
                        entry.model = model;
                    }
                    if entry.agent_id.is_none() {
                        entry.agent_id = ev.agent_id.clone();
                    }
                } else {
                    step_conversations.insert(tid.clone(), (provider, transport, cid, model));
                }
            }
            "task.decompose_completed" | "task.decompose_failed" => {
                if let Some(tid) = ev.task_id.as_ref() {
                    open_decomposes.remove(tid);
                }
            }
            _ => {}
        }
    }

    let persisted = state
        .store
        .upsert_run_runtime_state(RunRuntimeState {
            run_id: run.id.clone(),
            workspace_id: run.workspace_id.clone(),
            dispatch_mode,
            decomposing,
            override_provider: None,
            override_model: None,
            override_effort: None,
            recovery_attempts: 0,
            last_error: None,
            updated_at: Utc::now(),
        })
        .await?;

    if decomposing {
        for (tid, track) in open_decomposes {
            if !state
                .store
                .has_active_runtime_job_for_task(&tid, RuntimeJobKind::Decompose)
                .await?
            {
                let _ = state
                    .store
                    .create_runtime_job(RuntimeJob {
                        id: String::new(),
                        workspace_id: run.workspace_id.clone(),
                        run_id: Some(run.id.clone()),
                        task_id: tid,
                        job_kind: RuntimeJobKind::Decompose,
                        status: RuntimeJobStatus::Running,
                        provider: track.provider,
                        transport: track.transport,
                        agent_id: track.agent_id,
                        conversation_id: track.conversation_id,
                        model: track.model,
                        effort: None,
                        attempt_count: 1,
                        last_error: None,
                        payload_json: json!({ "legacy_reconstructed": true }),
                        started_at: Utc::now(),
                        updated_at: Utc::now(),
                        finished_at: None,
                    })
                    .await;
            }
        }
    }

    let steps = state.store.list_run_steps(&run.id).await?;
    for step in steps {
        if matches!(
            step.status,
            TaskStatus::Claimed | TaskStatus::Running
        ) && !state
            .store
            .has_active_runtime_job_for_task(&step.task_id, RuntimeJobKind::Step)
            .await?
            && let Some((provider, transport, cid, model)) = step_conversations.remove(&step.task_id)
        {
            let _ = state
                .store
                .create_runtime_job(RuntimeJob {
                    id: String::new(),
                    workspace_id: run.workspace_id.clone(),
                    run_id: Some(run.id.clone()),
                    task_id: step.task_id,
                    job_kind: RuntimeJobKind::Step,
                    status: RuntimeJobStatus::Running,
                    provider,
                    transport,
                    agent_id: step.agent_id,
                    conversation_id: Some(cid),
                    model,
                    effort: None,
                    attempt_count: 1,
                    last_error: None,
                    payload_json: json!({ "legacy_reconstructed": true }),
                    started_at: Utc::now(),
                    updated_at: Utc::now(),
                    finished_at: None,
                })
                .await;
        }
    }

    Ok(persisted)
}

async fn recompile_and_replan_run(
    state: &AppState,
    run_id: &str,
    blocked_task_ids: &HashSet<String>,
) -> LokiroResult<()> {
    let run = state.store.get_run(run_id).await?;
    let ws_id = run.workspace_id.as_str();
    let tasks = state.store.list_tasks(ws_id, None).await?;
    let edges = state.store.list_edges(ws_id).await?;
    let docs = state.store.list_context_docs(ws_id).await?;
    let new_plan = compile_workflow_with_docs(
        &tasks,
        &edges,
        &docs,
        &run.compiled_plan.entry_task_ids,
        &CompileOptions {
            entry_task_ids: run.compiled_plan.entry_task_ids.clone(),
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )?;
    state
        .store
        .replan_run_preserving_progress(run_id, new_plan, blocked_task_ids)
        .await?;
    Ok(())
}

async fn recover_decomposing_job_sync_or_queue(
    state: &AppState,
    job: &RuntimeJob,
    workspace_id: &str,
    run_id: Option<&str>,
    ag_adapter: Option<&AntigravityConversationAdapter>,
) -> LokiroResult<(Option<(RuntimeJob, TaskNode, String, HashSet<String>, usize)>, Option<RuntimeJob>, usize, bool, bool)> {
    // Returns: (reattach_item, retry_item_job, finalized_count, finalized_flag, failed_flag)
    let parent = match state.store.get_task(&job.task_id).await {
        Ok(t) => t,
        Err(err) => {
            let _ = state
                .store
                .finish_runtime_job(&job.id, RuntimeJobStatus::Failed, Some(&err.to_string()))
                .await;
            return Ok((None, None, 0, false, true));
        }
    };

    let existing_children_ids: HashSet<String> = job
        .payload_json
        .get("existing_children_ids")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    let current_child_count = state
        .store
        .count_task_children(workspace_id, &job.task_id)
        .await
        .unwrap_or(0);

    let provider = job.provider.unwrap_or(AgentProvider::Antigravity);
    let transport = job
        .transport
        .unwrap_or(AgentTransport::AntigravityConversation);
    let agent_id = job
        .agent_id
        .clone()
        .unwrap_or_else(|| format!("planner-{}-{}", provider.as_str(), short_id(&job.task_id)));

    // Case A: Children already exist (all slots filled or grew since dispatch).
    if current_child_count >= MAX_CHILDREN_PER_PARENT
        || (!existing_children_ids.is_empty() && current_child_count > existing_children_ids.len())
        || (job
            .payload_json
            .get("legacy_reconstructed")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            && current_child_count > 0)
    {
        let mut summary = parent
            .metadata
            .get("decomposition_summary")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let mut resolved_model = job.model.clone();
        if let (Some(ag), Some(cid)) = (ag_adapter, job.conversation_id.as_deref())
            && let Ok(conv) = ag.get_conversation(cid).await
        {
            let (_, conv_summary, conv_model) = extract_conversation_state_and_summary(&conv);
            if summary.is_empty() && !conv_summary.is_empty() {
                summary = conv_summary;
            }
            if conv_model.is_some() {
                resolved_model = conv_model;
            }
        }
        if summary.is_empty() {
            summary = format!(
                "Recovered completed decomposition for '{}' with {} existing child task(s).",
                parent.title, current_child_count
            );
        }
        let telemetry = resolve_model_telemetry(provider, transport, resolved_model, job.effort);
        let effective_existing = if existing_children_ids.is_empty() {
            // Avoid counting human-created children as newly created by planner if unknown.
            state
                .store
                .list_tasks(workspace_id, None)
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|t| {
                    t.parent_task_id.as_deref() == Some(parent.id.as_str())
                        && t.created_by_type == TaskAuthorType::Human
                })
                .map(|t| t.id)
                .collect()
        } else {
            existing_children_ids
        };
        let outcome = finalize_decompose_outcome(FinalizeDecomposeParams {
            state,
            workspace_id,
            run_id,
            parent: &parent,
            agent_id: &agent_id,
            provider,
            transport,
            telemetry: &telemetry,
            conversation_id: job.conversation_id.clone(),
            summary,
            prompt_text: None,
            system_prefix: None,
            prefix_sha256: None,
            seen_doc_versions: BTreeMap::new(),
            existing_children_ids: effective_existing,
            target_count: 0,
            recovered: true,
        })
        .await?;
        let _ = state
            .store
            .finish_runtime_job(&job.id, RuntimeJobStatus::Completed, None)
            .await;
        return Ok((None, None, outcome.created_tasks.len(), true, false));
    }

    // Case B: Antigravity ConversationService re-attach check.
    let is_ag_conv = job.transport == Some(AgentTransport::AntigravityConversation)
        || (job.transport.is_none() && job.conversation_id.is_some());
    if is_ag_conv
        && let (Some(ag), Some(cid)) = (ag_adapter, job.conversation_id.as_deref())
        && let Ok(conv) = ag.get_conversation(cid).await
    {
        let (run_state, summary, resolved_model) = extract_conversation_state_and_summary(&conv);
        if run_state == "RUN_STATE_IDLE" {
            let telemetry =
                resolve_model_telemetry(provider, transport, resolved_model.or(job.model.clone()), job.effort);
            let remaining = MAX_CHILDREN_PER_PARENT.saturating_sub(current_child_count);
            let target_count = job
                .payload_json
                .get("target_count")
                .and_then(Value::as_u64)
                .map(|v| (v as usize).min(remaining))
                .unwrap_or(remaining);
            let outcome = finalize_decompose_outcome(FinalizeDecomposeParams {
                state,
                workspace_id,
                run_id,
                parent: &parent,
                agent_id: &agent_id,
                provider,
                transport,
                telemetry: &telemetry,
                conversation_id: Some(cid.to_string()),
                summary,
                prompt_text: None,
                system_prefix: None,
                prefix_sha256: None,
                seen_doc_versions: BTreeMap::new(),
                existing_children_ids,
                target_count,
                recovered: true,
            })
            .await?;
            let _ = state
                .store
                .finish_runtime_job(&job.id, RuntimeJobStatus::Completed, None)
                .await;
            return Ok((None, None, outcome.created_tasks.len(), true, false));
        }
        if run_state == "RUN_STATE_RUNNING" {
            let remaining = MAX_CHILDREN_PER_PARENT.saturating_sub(current_child_count);
            let target_count = job
                .payload_json
                .get("target_count")
                .and_then(Value::as_u64)
                .map(|v| (v as usize).min(remaining))
                .unwrap_or(remaining);
            return Ok((
                Some((
                    job.clone(),
                    parent,
                    cid.to_string(),
                    existing_children_ids,
                    target_count,
                )),
                None,
                0,
                false,
                false,
            ));
        }
    }

    // Case C: Interrupted without re-attachable live conversation -> mark Failed and check retry cap.
    let _ = state
        .store
        .finish_runtime_job(
            &job.id,
            RuntimeJobStatus::Failed,
            Some("interrupted by server restart"),
        )
        .await;
    let attempts = state
        .store
        .count_runtime_jobs_for_task(run_id, &job.task_id, RuntimeJobKind::Decompose)
        .await?;
    if attempts < MAX_RECOVERY_ATTEMPTS {
        Ok((None, Some(job.clone()), 0, false, false))
    } else {
        let _ = state
            .store
            .append_audit_event(
                workspace_id,
                run_id,
                Some(&job.task_id),
                Some(&agent_id),
                "task.decompose_failed",
                "system:recovery",
                json!({
                    "provider": provider,
                    "transport": transport,
                    "conversation_id": job.conversation_id,
                    "error": "recovery attempt limit exceeded",
                    "recovered": true,
                }),
            )
            .await;
        Ok((None, None, 0, false, true))
    }
}

/// Triggers idempotent crash/error recovery for a single workflow `run_id`.
pub async fn recover_run(state: &AppState, run_id: &str) -> LokiroResult<RecoveryReport> {
    let recover_lock = state
        .parent_session_lock("__recover_run__".to_string(), run_id.to_string())
        .await;
    let _recover_guard = recover_lock.lock_owned().await;

    {
        let mut active = state.active_runs.write().await;
        active.retain(|_, handle| !handle.is_finished());
        if active.contains_key(run_id) {
            return Ok(RecoveryReport::default());
        }
    }

    let run = state.store.get_run(run_id).await?;
    if !matches!(
        run.status,
        lokiro_core::RunStatus::Running | lokiro_core::RunStatus::WaitingApproval
    ) {
        return Ok(RecoveryReport::default());
    }

    let mut report = RecoveryReport::default();
    let rt_state = reconstruct_legacy_run_state_if_needed(state, &run).await?;
    report.expired_approvals = state
        .store
        .expire_orphaned_command_approvals(run_id, "server restarted while awaiting command approval")
        .await?;

    let active_jobs = state.store.list_active_runtime_jobs(Some(run_id)).await?;
    let mut decompose_jobs = Vec::new();
    let mut step_jobs = Vec::new();
    for job in active_jobs {
        match job.job_kind {
            RuntimeJobKind::Decompose => decompose_jobs.push(job),
            RuntimeJobKind::Step | RuntimeJobKind::SharedGroup => step_jobs.push(job),
        }
    }

    let run_steps = state.store.list_run_steps(run_id).await?;
    if run.status == lokiro_core::RunStatus::Running
        && !rt_state.decomposing
        && decompose_jobs.is_empty()
        && run_steps.is_empty()
    {
        let _ = state
            .store
            .update_run_status(run_id, lokiro_core::RunStatus::Completed, "system:recovery")
            .await?;
        report.completed_empty_runs += 1;
        report.recovered_runs = 1;
        let _ = state
            .store
            .append_audit_event(
                &run.workspace_id,
                Some(run_id),
                None,
                None,
                "run.recovered",
                "system:recovery",
                serde_json::to_value(&report).unwrap_or_else(|_| json!({})),
            )
            .await;
        return Ok(report);
    }

    let ag_adapter = resolve_antigravity_adapter_for_recovery(state).await;
    let run_override = run_model_override(&state.store, run_id).await;
    let use_mock = rt_state.dispatch_mode == RunDispatchMode::Mock;

    // 1. Recover interrupted Decompose jobs.
    let mut bg_reattach_decomposes = Vec::new();
    let mut bg_retry_decomposes = Vec::new();
    let mut finalized_created_total = 0usize;

    for job in &decompose_jobs {
        match recover_decomposing_job_sync_or_queue(
            state,
            job,
            &run.workspace_id,
            Some(run_id),
            ag_adapter.as_ref(),
        )
        .await
        {
            Ok((reattach_opt, retry_opt, created, finalized, failed)) => {
                finalized_created_total += created;
                if finalized {
                    report.finalized_decomposes += 1;
                }
                if failed {
                    report.failed_decomposes += 1;
                }
                if let Some(item) = reattach_opt {
                    report.reattached_decomposes += 1;
                    bg_reattach_decomposes.push(item);
                }
                if let Some(item) = retry_opt {
                    report.retried_decomposes += 1;
                    bg_retry_decomposes.push(item);
                }
            }
            Err(err) => {
                tracing::warn!(%run_id, job_id = %job.id, error = %err, "failed to recover decompose job");
                let _ = state
                    .store
                    .finish_runtime_job(&job.id, RuntimeJobStatus::Failed, Some(&err.to_string()))
                    .await;
                report.failed_decomposes += 1;
            }
        }
    }

    let mut spawned_bg_decompose = false;
    if !bg_reattach_decomposes.is_empty() || !bg_retry_decomposes.is_empty() {
        spawned_bg_decompose = true;
        let _ = state.store.set_run_decomposing(run_id, true).await;
        let mut still_decomposing: HashSet<String> = HashSet::new();
        for (j, _, _, _, _) in &bg_reattach_decomposes {
            still_decomposing.insert(j.task_id.clone());
        }
        for j in &bg_retry_decomposes {
            still_decomposing.insert(j.task_id.clone());
        }
        let _ = recompile_and_replan_run(state, run_id, &still_decomposing).await;

        let state_c = state.clone();
        let ws_id_c = run.workspace_id.clone();
        let run_id_c = run.id.clone();
        let override_c = run_override.clone();
        let ag_bg = ag_adapter.clone();
        let handle = tokio::spawn(async move {
            let sem = Arc::new(Semaphore::new(MAX_PARALLEL_DECOMPOSES));
            let mut join_set: JoinSet<(String, usize)> = JoinSet::new();

            if let Some(ag) = ag_bg {
                for (job, parent, cid, existing_ids, target_count) in bg_reattach_decomposes {
                    let sem_c = Arc::clone(&sem);
                    let st = state_c.clone();
                    let ws = ws_id_c.clone();
                    let rid = run_id_c.clone();
                    let ag_c = ag.clone();
                    join_set.spawn(async move {
                        let _permit = sem_c.acquire_owned().await;
                        let provider = job.provider.unwrap_or(AgentProvider::Antigravity);
                        let transport = job
                            .transport
                            .unwrap_or(AgentTransport::AntigravityConversation);
                        let agent_id = job.agent_id.clone().unwrap_or_else(|| {
                            format!("planner-{}-{}", provider.as_str(), short_id(&job.task_id))
                        });
                        let (events_tx, mut events_rx) = mpsc::channel(32);
                        let relay = tokio::spawn(async move {
                            while events_rx.recv().await.is_some() {}
                        });
                        let step_id = format!("decompose-{}", short_id(&job.task_id));
                        let outcome_res = ag_c
                            .attach_and_wait(
                                step_id,
                                job.task_id.clone(),
                                cid.clone(),
                                job.model.clone(),
                                events_tx,
                            )
                            .await;
                        let _ = relay.await;
                        let mut created = 0usize;
                        match outcome_res {
                            Ok(outcome) => {
                                let eff_model = outcome
                                    .raw_output
                                    .as_ref()
                                    .and_then(|v| {
                                        v.get("effective_model")
                                            .or_else(|| v.get("resolved_model"))
                                            .and_then(Value::as_str)
                                    })
                                    .map(ToString::to_string)
                                    .or_else(|| job.model.clone());
                                let telemetry = resolve_model_telemetry(
                                    provider,
                                    transport,
                                    eff_model,
                                    job.effort,
                                );
                                match finalize_decompose_outcome(FinalizeDecomposeParams {
                                    state: &st,
                                    workspace_id: &ws,
                                    run_id: Some(&rid),
                                    parent: &parent,
                                    agent_id: &agent_id,
                                    provider,
                                    transport,
                                    telemetry: &telemetry,
                                    conversation_id: Some(cid),
                                    summary: outcome.summary,
                                    prompt_text: None,
                                    system_prefix: None,
                                    prefix_sha256: None,
                                    seen_doc_versions: BTreeMap::new(),
                                    existing_children_ids: existing_ids,
                                    target_count,
                                    recovered: true,
                                })
                                .await
                                {
                                    Ok(dec) => {
                                        created = dec.created_tasks.len();
                                        let _ = st
                                            .store
                                            .finish_runtime_job(
                                                &job.id,
                                                RuntimeJobStatus::Completed,
                                                None,
                                            )
                                            .await;
                                    }
                                    Err(err) => {
                                        let _ = st
                                            .store
                                            .finish_runtime_job(
                                                &job.id,
                                                RuntimeJobStatus::Failed,
                                                Some(&err.to_string()),
                                            )
                                            .await;
                                    }
                                }
                            }
                            Err(err) => {
                                let _ = st
                                    .store
                                    .finish_runtime_job(
                                        &job.id,
                                        RuntimeJobStatus::Failed,
                                        Some(&err.to_string()),
                                    )
                                    .await;
                            }
                        }
                        (job.task_id, created)
                    });
                }
            }

            for job in bg_retry_decomposes {
                let sem_c = Arc::clone(&sem);
                let st = state_c.clone();
                let ws = ws_id_c.clone();
                let rid = run_id_c.clone();
                let ov = override_c.clone();
                join_set.spawn(async move {
                    let _permit = sem_c.acquire_owned().await;
                    let requested = job
                        .payload_json
                        .get("requested_count")
                        .and_then(Value::as_u64)
                        .map(|v| v as usize);
                    let hint = job
                        .payload_json
                        .get("hint")
                        .and_then(Value::as_str)
                        .map(ToString::to_string);
                    let job_mock = job
                        .payload_json
                        .get("use_mock")
                        .and_then(Value::as_bool)
                        .unwrap_or(use_mock);
                    let created = decompose_task_top_down_in_run(
                        &st,
                        &ws,
                        Some(&rid),
                        &job.task_id,
                        requested,
                        hint.as_deref(),
                        job_mock,
                        ov.as_ref(),
                        None,
                    )
                    .await
                    .map(|o| o.created_tasks.len())
                    .unwrap_or(0);
                    (job.task_id, created)
                });
            }

            let mut total_created = finalized_created_total;
            while let Some(joined) = join_set.join_next().await {
                if let Ok((tid, created)) = joined {
                    still_decomposing.remove(&tid);
                    total_created += created;
                    if let Ok(latest) = state_c.store.get_run(&run_id_c).await
                        && !matches!(
                            latest.status,
                            lokiro_core::RunStatus::Running | lokiro_core::RunStatus::WaitingApproval
                        )
                    {
                        join_set.abort_all();
                        break;
                    }
                    let _ = recompile_and_replan_run(&state_c, &run_id_c, &still_decomposing).await;
                    if use_mock {
                        let _ = dispatch_mock_wave(&state_c, &run_id_c).await;
                    } else {
                        let _ = dispatch_live_wave(&state_c, &run_id_c).await;
                    }
                }
            }

            let _ = state_c.store.set_run_decomposing(&run_id_c, false).await;
            let _ = state_c.store.advance_run_waves(&run_id_c).await;
            let _ = state_c
                .store
                .append_audit_event(
                    &ws_id_c,
                    Some(&run_id_c),
                    None,
                    None,
                    "run.decomposing_completed",
                    "system:recovery",
                    json!({ "created_subtasks": total_created, "recovered": true }),
                )
                .await;
            if use_mock {
                let _ = dispatch_mock_wave(&state_c, &run_id_c).await;
            } else {
                let _ = dispatch_live_wave(&state_c, &run_id_c).await;
            }
            state_c.active_runs.write().await.remove(&run_id_c);
        });
        state
            .active_runs
            .write()
            .await
            .insert(run_id.to_string(), handle);
    } else if rt_state.decomposing || !decompose_jobs.is_empty() {
        let _ = recompile_and_replan_run(state, run_id, &HashSet::new()).await;
        let _ = state.store.set_run_decomposing(run_id, false).await;
        let _ = state.store.advance_run_waves(run_id).await;
        let _ = state
            .store
            .append_audit_event(
                &run.workspace_id,
                Some(run_id),
                None,
                None,
                "run.decomposing_completed",
                "system:recovery",
                json!({
                    "created_subtasks": finalized_created_total,
                    "recovered": true,
                }),
            )
            .await;
    }

    // 2. Recover interrupted Step / SharedGroup jobs & stuck claimed/running steps.
    let mut step_job_by_task: HashMap<String, RuntimeJob> = HashMap::new();
    for job in step_jobs {
        step_job_by_task.insert(job.task_id.clone(), job);
    }
    let mut interrupted_task_ids: BTreeSet<String> = step_job_by_task.keys().cloned().collect();
    for step in &run_steps {
        if matches!(
            step.status,
            TaskStatus::Claimed | TaskStatus::Running
        ) {
            interrupted_task_ids.insert(step.task_id.clone());
        }
    }

    let latest_run = state.store.get_run(run_id).await.unwrap_or(run);
    for task_id in interrupted_task_ids {
        {
            let in_flight = state.in_flight_steps.lock().await;
            if in_flight.contains(&(run_id.to_string(), task_id.clone())) {
                continue;
            }
        }
        let job_opt = step_job_by_task.remove(&task_id);
        let task_opt = state.store.get_task(&task_id).await.ok();
        let step_opt = run_steps.iter().find(|s| s.task_id == task_id);

        if let Some(ref task) = task_opt
            && !matches!(task.status, TaskStatus::Claimed | TaskStatus::Running)
        {
            if let Some(ref job) = job_opt {
                let _ = state
                    .store
                    .finish_runtime_job(&job.id, RuntimeJobStatus::Completed, None)
                    .await;
            }
            continue;
        }

        if let Some(ref job) = job_opt
            && (job.transport == Some(AgentTransport::AntigravityConversation)
                || (job.transport.is_none() && job.conversation_id.is_some()))
            && let (Some(ag), Some(cid), Some(task)) = (
                ag_adapter.as_ref(),
                job.conversation_id.as_deref(),
                task_opt.as_ref(),
            )
            && let Ok(conv) = ag.get_conversation(cid).await
        {
            let (conv_state, summary, _) = extract_conversation_state_and_summary(&conv);
            let agent_id = job
                .agent_id
                .clone()
                .or_else(|| step_opt.and_then(|s| s.agent_id.clone()))
                .unwrap_or_else(|| format!("live-recovered-{}", short_id(&task_id)));
            if conv_state == "RUN_STATE_IDLE" {
                let worktree_pair = take_pending_worktree_merge_item(&state.store, run_id, &task_id)
                    .await
                    .map(|p| (p.worktree, p.target_branch));
                match reconcile_task_outcome(
                    state,
                    &latest_run.workspace_id,
                    run_id,
                    &latest_run.compiled_plan,
                    task,
                    &agent_id,
                    &summary,
                    worktree_pair,
                )
                .await
                {
                    Ok(()) => {
                        let _ = state
                            .store
                            .finish_runtime_job(&job.id, RuntimeJobStatus::Completed, None)
                            .await;
                    }
                    Err(err) => {
                        let _ = state
                            .store
                            .finish_runtime_job(
                                &job.id,
                                RuntimeJobStatus::Failed,
                                Some(&err.to_string()),
                            )
                            .await;
                    }
                }
                report.reattached_steps += 1;
                continue;
            } else if conv_state == "RUN_STATE_RUNNING" {
                let can_claim = {
                    let mut in_flight = state.in_flight_steps.lock().await;
                    in_flight.insert((run_id.to_string(), task_id.clone()))
                };
                if can_claim {
                    let st = state.clone();
                    let ag_c = ag.clone();
                    let job_c = job.clone();
                    let task_c = task.clone();
                    let plan_c = latest_run.compiled_plan.clone();
                    let ws_c = latest_run.workspace_id.clone();
                    let rid_c = latest_run.id.clone();
                    let step_id_c = step_opt
                        .map(|s| s.id.clone())
                        .unwrap_or_else(|| format!("step-{}", short_id(&task_id)));
                    let cid_c = cid.to_string();
                    tokio::spawn(async move {
                        let (events_tx, mut events_rx) = mpsc::channel(32);
                        let relay = tokio::spawn(async move {
                            while events_rx.recv().await.is_some() {}
                        });
                        let res = ag_c
                            .attach_and_wait(
                                step_id_c,
                                task_c.id.clone(),
                                cid_c,
                                job_c.model.clone(),
                                events_tx,
                            )
                            .await;
                        let _ = relay.await;
                        match res {
                            Ok(outcome) => {
                                let wt_pair =
                                    take_pending_worktree_merge_item(&st.store, &rid_c, &task_c.id)
                                        .await
                                        .map(|p| (p.worktree, p.target_branch));
                                match reconcile_task_outcome(
                                    &st,
                                    &ws_c,
                                    &rid_c,
                                    &plan_c,
                                    &task_c,
                                    &agent_id,
                                    &outcome.summary,
                                    wt_pair,
                                )
                                .await
                                {
                                    Ok(()) => {
                                        let _ = st
                                            .store
                                            .finish_runtime_job(
                                                &job_c.id,
                                                RuntimeJobStatus::Completed,
                                                None,
                                            )
                                            .await;
                                    }
                                    Err(err) => {
                                        let _ = st
                                            .store
                                            .finish_runtime_job(
                                                &job_c.id,
                                                RuntimeJobStatus::Failed,
                                                Some(&err.to_string()),
                                            )
                                            .await;
                                    }
                                }
                            }
                            Err(err) => {
                                let _ = st
                                    .store
                                    .finish_runtime_job(
                                        &job_c.id,
                                        RuntimeJobStatus::Failed,
                                        Some(&err.to_string()),
                                    )
                                    .await;
                                handle_worker_step_error(
                                    &st,
                                    &ws_c,
                                    &rid_c,
                                    &task_c.id,
                                    &agent_id,
                                    &err,
                                )
                                .await;
                            }
                        }
                        st.in_flight_steps
                            .lock()
                            .await
                            .remove(&(rid_c, task_c.id));
                    });
                    report.reattached_steps += 1;
                    continue;
                }
            }
        }

        if let Some(ref job) = job_opt {
            let _ = state
                .store
                .finish_runtime_job(
                    &job.id,
                    RuntimeJobStatus::Failed,
                    Some("interrupted by server restart"),
                )
                .await;
        }
        let step_attempts = state
            .store
            .count_runtime_jobs_for_task(Some(run_id), &task_id, RuntimeJobKind::Step)
            .await?
            + state
                .store
                .count_runtime_jobs_for_task(Some(run_id), &task_id, RuntimeJobKind::SharedGroup)
                .await?;
        let agent_id = job_opt
            .as_ref()
            .and_then(|j| j.agent_id.clone())
            .or_else(|| step_opt.and_then(|s| s.agent_id.clone()))
            .unwrap_or_else(|| "system:recovery".to_string());

        if step_attempts < MAX_RECOVERY_ATTEMPTS {
            if state
                .store
                .reset_interrupted_step_to_ready(
                    &latest_run.workspace_id,
                    run_id,
                    &task_id,
                    "recovered after server restart",
                )
                .await?
            {
                let _ = state.lease_mgr.release_for_task(&task_id);
                report.reset_steps += 1;
            }
        } else {
            let _ = state
                .store
                .release_or_fail_task(
                    &latest_run.workspace_id,
                    Some(run_id),
                    &task_id,
                    &agent_id,
                    true,
                    "recovery attempt limit exceeded after server restart",
                )
                .await;
            let _ = state.lease_mgr.release_for_task(&task_id);
            report.reset_steps += 1;
        }
    }

    let _ = state.store.advance_run_waves(run_id).await;
    state.reconcile_workspace_leases(&latest_run.workspace_id).await;

    // Reset any worktree conflict left in `resolving` across server restart so it can be retried.
    for rec in state
        .store
        .list_worktree_merge_conflicts(&latest_run.workspace_id, Some(run_id))
        .await
        .unwrap_or_default()
    {
        if rec.status == WorktreeConflictStatus::Resolving
            && !state.in_flight_conflicts.lock().await.contains(&rec.id)
        {
            let _ = state
                .store
                .update_worktree_merge_conflict_status(
                    &rec.id,
                    WorktreeConflictStatus::Escalated,
                    None,
                    None,
                    None,
                    Some("conflict resolution interrupted by server restart; ready for retry"),
                )
                .await;
        }
    }
    if report.has_activity() {
        report.recovered_runs = 1;
        let _ = state
            .store
            .increment_run_recovery_attempts(run_id, None)
            .await;
        let _ = state
            .store
            .append_audit_event(
                &latest_run.workspace_id,
                Some(run_id),
                None,
                None,
                "run.recovered",
                "system:recovery",
                serde_json::to_value(&report).unwrap_or_else(|_| json!({})),
            )
            .await;
    }

    if !spawned_bg_decompose
        && let Ok(refreshed_run) = state.store.get_run(run_id).await
        && refreshed_run.status == lokiro_core::RunStatus::Running
    {
        match rt_state.dispatch_mode {
            RunDispatchMode::Mock => {
                let _ = dispatch_mock_wave(state, run_id).await;
            }
            RunDispatchMode::Live => {
                let _ = dispatch_live_wave(state, run_id).await;
            }
            RunDispatchMode::None => {}
        }
    }

    Ok(report)
}

/// Recovers all interrupted runs and standalone decompose jobs at orchestrator startup.
pub async fn recover_orchestrator_state(state: &AppState) -> LokiroResult<RecoveryReport> {
    let mut aggregate = RecoveryReport::default();
    let active_runs = state.store.list_active_runs_all_workspaces().await?;
    for run in active_runs {
        match recover_run(state, &run.id).await {
            Ok(rep) => {
                aggregate.recovered_runs += rep.recovered_runs;
                aggregate.reattached_decomposes += rep.reattached_decomposes;
                aggregate.finalized_decomposes += rep.finalized_decomposes;
                aggregate.retried_decomposes += rep.retried_decomposes;
                aggregate.failed_decomposes += rep.failed_decomposes;
                aggregate.reattached_steps += rep.reattached_steps;
                aggregate.reset_steps += rep.reset_steps;
                aggregate.completed_empty_runs += rep.completed_empty_runs;
                aggregate.expired_approvals += rep.expired_approvals;
            }
            Err(err) => {
                tracing::warn!(run_id = %run.id, error = %err, "startup run recovery failed");
            }
        }
    }

    // Recover standalone (run_id IS NULL) interrupted Decompose jobs.
    let remaining_jobs = state.store.list_active_runtime_jobs(None).await?;
    let standalone_decomposes: Vec<RuntimeJob> = remaining_jobs
        .into_iter()
        .filter(|j| j.run_id.is_none() && j.job_kind == RuntimeJobKind::Decompose)
        .collect();
    if !standalone_decomposes.is_empty() {
        let ag_adapter = resolve_antigravity_adapter_for_recovery(state).await;
        for job in standalone_decomposes {
            let ws_id = job.workspace_id.clone();
            match recover_decomposing_job_sync_or_queue(
                state,
                &job,
                &ws_id,
                None,
                ag_adapter.as_ref(),
            )
            .await
            {
                Ok((Some((re_job, parent, cid, existing_ids, target_count)), _, _, _, _)) => {
                    if let Some(ag) = ag_adapter.clone() {
                        aggregate.reattached_decomposes += 1;
                        let st = state.clone();
                        tokio::spawn(async move {
                            let provider = re_job.provider.unwrap_or(AgentProvider::Antigravity);
                            let transport = re_job
                                .transport
                                .unwrap_or(AgentTransport::AntigravityConversation);
                            let agent_id = re_job.agent_id.clone().unwrap_or_else(|| {
                                format!("planner-{}-{}", provider.as_str(), short_id(&re_job.task_id))
                            });
                            let (events_tx, mut events_rx) = mpsc::channel(16);
                            let relay = tokio::spawn(async move {
                                while events_rx.recv().await.is_some() {}
                            });
                            let step_id = format!("decompose-{}", short_id(&re_job.task_id));
                            match ag
                                .attach_and_wait(
                                    step_id,
                                    re_job.task_id.clone(),
                                    cid.clone(),
                                    re_job.model.clone(),
                                    events_tx,
                                )
                                .await
                            {
                                Ok(outcome) => {
                                    let _ = relay.await;
                                    let telemetry = resolve_model_telemetry(
                                        provider,
                                        transport,
                                        re_job.model.clone(),
                                        re_job.effort,
                                    );
                                    match finalize_decompose_outcome(FinalizeDecomposeParams {
                                        state: &st,
                                        workspace_id: &ws_id,
                                        run_id: None,
                                        parent: &parent,
                                        agent_id: &agent_id,
                                        provider,
                                        transport,
                                        telemetry: &telemetry,
                                        conversation_id: Some(cid),
                                        summary: outcome.summary,
                                        prompt_text: None,
                                        system_prefix: None,
                                        prefix_sha256: None,
                                        seen_doc_versions: BTreeMap::new(),
                                        existing_children_ids: existing_ids,
                                        target_count,
                                        recovered: true,
                                    })
                                    .await
                                    {
                                        Ok(_) => {
                                            let _ = st
                                                .store
                                                .finish_runtime_job(
                                                    &re_job.id,
                                                    RuntimeJobStatus::Completed,
                                                    None,
                                                )
                                                .await;
                                        }
                                        Err(err) => {
                                            let _ = st
                                                .store
                                                .finish_runtime_job(
                                                    &re_job.id,
                                                    RuntimeJobStatus::Failed,
                                                    Some(&err.to_string()),
                                                )
                                                .await;
                                        }
                                    }
                                }
                                Err(err) => {
                                    let _ = relay.await;
                                    let _ = st
                                        .store
                                        .finish_runtime_job(
                                            &re_job.id,
                                            RuntimeJobStatus::Failed,
                                            Some(&err.to_string()),
                                        )
                                        .await;
                                }
                            }
                        });
                    } else {
                        let _ = state
                            .store
                            .finish_runtime_job(
                                &re_job.id,
                                RuntimeJobStatus::Failed,
                                Some("interrupted by server restart"),
                            )
                            .await;
                    }
                }
                Ok((_, Some(retry_job), _, _, _)) => {
                    let _ = state
                        .store
                        .finish_runtime_job(
                            &retry_job.id,
                            RuntimeJobStatus::Failed,
                            Some("interrupted by server restart"),
                        )
                        .await;
                    aggregate.failed_decomposes += 1;
                }
                Ok((_, _, _, finalized, failed)) => {
                    if finalized {
                        aggregate.finalized_decomposes += 1;
                    }
                    if failed {
                        aggregate.failed_decomposes += 1;
                    }
                }
                Err(_) => {
                    let _ = state
                        .store
                        .finish_runtime_job(
                            &job.id,
                            RuntimeJobStatus::Failed,
                            Some("interrupted by server restart"),
                        )
                        .await;
                }
            }
        }
    }

    Ok(aggregate)
}

async fn run_watchdog_tick(state: &AppState) {
    let Ok(active_runs) = state.store.list_active_runs_all_workspaces().await else {
        return;
    };

    {
        let mut guard = state.active_runs.write().await;
        guard.retain(|_, h| !h.is_finished());
    }

    for run in active_runs {
        if state.active_runs.read().await.contains_key(&run.id) {
            continue;
        }
        let rt = state.store.get_run_runtime_state(&run.id).await.ok().flatten();
        let active_jobs = state
            .store
            .list_active_runtime_jobs(Some(&run.id))
            .await
            .unwrap_or_default();
        let steps = state
            .store
            .list_run_steps(&run.id)
            .await
            .unwrap_or_default();

        let has_stuck_step = {
            let in_flight = state.in_flight_steps.lock().await;
            run.status == lokiro_core::RunStatus::Running
                && steps.iter().any(|s| {
                    matches!(
                        s.status,
                        TaskStatus::Claimed | TaskStatus::Running
                    ) && !in_flight.contains(&(run.id.clone(), s.task_id.clone()))
                })
        };
        let is_legacy = rt.is_none();
        let is_stuck_decomposing = rt.as_ref().is_some_and(|s| s.decomposing);
        let is_empty_zombie = run.status == lokiro_core::RunStatus::Running
            && steps.is_empty()
            && !is_stuck_decomposing
            && active_jobs.is_empty();

        if is_legacy || is_stuck_decomposing || !active_jobs.is_empty() || has_stuck_step || is_empty_zombie {
            if let Err(err) = recover_run(state, &run.id).await {
                tracing::debug!(run_id = %run.id, error = %err, "watchdog run recovery skipped/failed");
            }
        }
    }
}

/// Creates an [`ApprovalBridge`] whose incoming runtime approval prompts (e.g., from
/// `CodexAppServerAdapter`) are persisted in Lokiro's `approvals` table and resolved via
/// `AppState::pending_runtime_approvals` when `/api/v1/approvals/{id}/resolve` is called.
pub fn spawn_approval_bridge_relay(
    state: AppState,
    workspace_id: String,
    run_id: Option<String>,
    task_id: Option<String>,
    agent_id: Option<String>,
) -> ApprovalBridge {
    let (bridge, mut rx) = ApprovalBridge::channel(32);
    tokio::spawn(async move {
        while let Some(prompt) = rx.recv().await {
            let approval_id = Uuid::new_v4().to_string();
            let req = ApprovalRequest {
                id: approval_id.clone(),
                workspace_id: workspace_id.clone(),
                run_id: run_id.clone(),
                task_id: task_id.clone(),
                agent_id: agent_id.clone(),
                kind: prompt.request.kind,
                title: prompt.request.title,
                description: prompt.request.description,
                payload: json!({
                    "runtime_request_id": prompt.request.request_id,
                    "details": prompt.request.payload,
                }),
                status: ApprovalStatus::Pending,
                decided_by: None,
                decision_note: None,
                created_at: Utc::now(),
                decided_at: None,
            };

            state
                .register_runtime_approval(approval_id.clone(), prompt.responder)
                .await;

            if let Err(err) = state.store.create_approval(req).await {
                tracing::warn!(%approval_id, error = %err, "failed to persist runtime approval");
                state.relay_runtime_approval(&approval_id, false).await;
            }
        }
    });
    bridge
}

/// Enables mock worker execution for `run_id`: runs Stage 1 Top-Down decomposition across
/// unexpanded human nodes, re-compiles Bottom-Up, and dispatches Wave 0 leaf tasks.
pub async fn dispatch_mock_workers(state: &AppState, run_id: &str) -> LokiroResult<()> {
    let run = state.store.get_run(run_id).await?;
    if !matches!(
        run.status,
        lokiro_core::RunStatus::Running | lokiro_core::RunStatus::Pending
    ) {
        return Ok(());
    }

    let _ = ensure_run_runtime_state(
        &state.store,
        run_id,
        &run.workspace_id,
        RunDispatchMode::Mock,
    )
    .await?;
    let _ = state.store.set_run_decomposing(run_id, true).await;

    let state_c = state.clone();
    let run_id_c = run_id.to_string();
    let handle = tokio::spawn(async move {
        if let Err(err) = run_top_down_decompose_phase(&state_c, &run_id_c, true).await {
            tracing::warn!(run_id = %run_id_c, error = %err, "stage 1 mock decompose phase failed");
        }
        let _ = state_c.store.set_run_decomposing(&run_id_c, false).await;
        if let Err(err) = dispatch_mock_wave(&state_c, &run_id_c).await {
            tracing::warn!(run_id = %run_id_c, error = %err, "dispatch_mock_wave failed after decompose");
        }
    });
    if let Some(prev) = state
        .active_runs
        .write()
        .await
        .insert(run_id.to_string(), handle)
    {
        prev.abort();
    }
    Ok(())
}

/// Enables live runtime execution for `run_id`: runs Stage 1 Top-Down decomposition across
/// unexpanded human nodes, re-compiles Bottom-Up, and dispatches Wave 0 leaf tasks.
pub async fn dispatch_live_workers(state: &AppState, run_id: &str) -> LokiroResult<()> {
    let run = state.store.get_run(run_id).await?;
    if !matches!(
        run.status,
        lokiro_core::RunStatus::Running | lokiro_core::RunStatus::Pending
    ) {
        return Ok(());
    }

    let _ = ensure_run_runtime_state(
        &state.store,
        run_id,
        &run.workspace_id,
        RunDispatchMode::Live,
    )
    .await?;
    let _ = state.store.set_run_decomposing(run_id, true).await;

    let state_c = state.clone();
    let run_id_c = run_id.to_string();
    let handle = tokio::spawn(async move {
        if let Err(err) = run_top_down_decompose_phase(&state_c, &run_id_c, false).await {
            tracing::warn!(run_id = %run_id_c, error = %err, "stage 1 live decompose phase failed");
        }
        let _ = state_c.store.set_run_decomposing(&run_id_c, false).await;
        if let Err(err) = dispatch_live_wave(&state_c, &run_id_c).await {
            tracing::warn!(run_id = %run_id_c, error = %err, "dispatch_live_wave failed after decompose");
        }
    });
    if let Some(prev) = state
        .active_runs
        .write()
        .await
        .insert(run_id.to_string(), handle)
    {
        prev.abort();
    }
    Ok(())
}

async fn cleanup_run_orchestrator_state(
    state: &AppState,
    run_id: &str,
    abort_workers: bool,
) {
    let _ = state.store.set_run_decomposing(run_id, false).await;
    let _ = state.store.delete_shared_sessions_for_scope(run_id).await;
    let _ = state.lease_mgr.release_for_run(run_id);
    if let Ok(run) = state.store.get_run(run_id).await {
        state.reconcile_workspace_leases(&run.workspace_id).await;
    }
    if abort_workers {
        let _ = state
            .store
            .cancel_runtime_jobs_for_run(run_id, "workflow run terminated")
            .await;
        if let Some(handle) = state.active_runs.write().await.remove(run_id) {
            handle.abort();
        }
        let orphaned_worktrees = take_all_pending_worktree_merges_items(&state.store, run_id).await;
        for item in orphaned_worktrees {
            let _ = cleanup_worktree_only(state, &item).await;
        }
    }
}

async fn handle_worker_step_error(
    state: &AppState,
    workspace_id: &str,
    run_id: &str,
    task_id: &str,
    fallback_agent_id: &str,
    err: &LokiroError,
) {
    let run = state.store.get_run(run_id).await.ok();
    let task = state.store.get_task(task_id).await.ok();
    let step_agent_id = state
        .store
        .list_run_steps(run_id)
        .await
        .ok()
        .and_then(|steps| steps.into_iter().find(|s| s.task_id == task_id))
        .and_then(|s| s.agent_id);

    if run.as_ref().is_some_and(|r| {
        matches!(
            r.status,
            lokiro_core::RunStatus::Cancelled
                | lokiro_core::RunStatus::Completed
                | lokiro_core::RunStatus::Failed
        )
    }) {
        return;
    }

    if task.as_ref().is_some_and(|t| {
        matches!(
            t.status,
            TaskStatus::Done | TaskStatus::InReview | TaskStatus::Cancelled | TaskStatus::Failed
        )
    }) {
        return;
    }

    // Never clobber a task owned by a different run or external agent.
    if let Some(owner) = task.as_ref().and_then(|t| t.assigned_agent_id.as_deref()) {
        let owned_by_this_step =
            owner == fallback_agent_id || step_agent_id.as_deref() == Some(owner);
        if !owned_by_this_step {
            return;
        }
    }

    let agent_id = task
        .as_ref()
        .and_then(|t| t.assigned_agent_id.clone())
        .or(step_agent_id)
        .unwrap_or_else(|| fallback_agent_id.to_string());

    if run
        .as_ref()
        .is_some_and(|r| r.status == lokiro_core::RunStatus::Paused)
    {
        if task.as_ref().is_some_and(|t| {
            matches!(t.status, TaskStatus::Claimed | TaskStatus::Running)
                && t.assigned_agent_id.as_deref() == Some(agent_id.as_str())
        }) {
            let _ = state
                .store
                .release_or_fail_task(
                    workspace_id,
                    Some(run_id),
                    task_id,
                    &agent_id,
                    false,
                    "workflow run paused",
                )
                .await;
            let _ = state.lease_mgr.release_for_task(task_id);
            state.reconcile_workspace_leases(workspace_id).await;
        }
        return;
    }

    // Conflict errors (e.g., concurrent claim race, already-handed-off task, non-running run)
    // must never fail a task or clobber another worker's active execution.
    if matches!(err, LokiroError::Conflict(_)) {
        return;
    }

    let _ = state
        .store
        .release_or_fail_task(
            workspace_id,
            Some(run_id),
            task_id,
            &agent_id,
            true,
            &err.to_string(),
        )
        .await;
    let _ = state.lease_mgr.release_for_task(task_id);
    state.reconcile_workspace_leases(workspace_id).await;
}

async fn handle_audit_event(state: &AppState, ev: AuditEvent) {
    match ev.event_type.as_str() {
        "task.handoff" | "run.step_completed" => {
            if let Some(ref rid) = ev.run_id {
                let is_decomposing = is_run_decomposing(&state.store, rid).await;
                if !is_decomposing
                    && let Err(err) = state.store.advance_run_waves(rid).await
                {
                    tracing::debug!(run_id = %rid, error = %err, "advance_run_waves on handoff");
                }
                match run_dispatch_mode(&state.store, rid).await {
                    RunDispatchMode::Mock => {
                        if let Err(err) = dispatch_mock_wave(state, rid).await {
                            tracing::warn!(run_id = %rid, error = %err, "dispatch_mock_wave failed");
                        }
                    }
                    RunDispatchMode::Live => {
                        if let Err(err) = dispatch_live_wave(state, rid).await {
                            tracing::warn!(run_id = %rid, error = %err, "dispatch_live_wave failed");
                        }
                    }
                    RunDispatchMode::None => {}
                }
            }
        }
        "task.updated" => {
            if ev.payload.get("status").and_then(Value::as_str) == Some("ready")
                && let Some(ref rid) = ev.run_id
            {
                match run_dispatch_mode(&state.store, rid).await {
                    RunDispatchMode::Mock => {
                        if let Err(err) = dispatch_mock_wave(state, rid).await {
                            tracing::warn!(run_id = %rid, error = %err, "dispatch_mock_wave on task.updated failed");
                        }
                    }
                    RunDispatchMode::Live => {
                        if let Err(err) = dispatch_live_wave(state, rid).await {
                            tracing::warn!(run_id = %rid, error = %err, "dispatch_live_wave on task.updated failed");
                        }
                    }
                    RunDispatchMode::None => {}
                }
            }
        }
        "run.wave_started" | "run.resumed" => {
            if let Some(ref rid) = ev.run_id {
                match run_dispatch_mode(&state.store, rid).await {
                    RunDispatchMode::Mock => {
                        if let Err(err) = dispatch_mock_wave(state, rid).await {
                            tracing::warn!(run_id = %rid, event_type = %ev.event_type, error = %err, "dispatch_mock_wave failed");
                        }
                    }
                    RunDispatchMode::Live => {
                        if let Err(err) = dispatch_live_wave(state, rid).await {
                            tracing::warn!(run_id = %rid, event_type = %ev.event_type, error = %err, "dispatch_live_wave failed");
                        }
                    }
                    RunDispatchMode::None => {}
                }
            }
        }
        "approval.resolved" => {
            if let Some(approval_id) = ev.payload.get("approval_id").and_then(Value::as_str) {
                let approved = ev
                    .payload
                    .get("status")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s == "approved");
                let continue_with_supplement = ev
                    .payload
                    .get("action")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s == "continue_with_supplement");
                if !continue_with_supplement {
                    let state_c = state.clone();
                    let aid = approval_id.to_string();
                    tokio::spawn(async move {
                        handle_approval_resolved(&state_c, &aid, approved, false, false).await;
                    });
                }
            }
        }
        "context.patch_resolved" => {
            let approved = ev
                .payload
                .get("approved")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if approved
                && let Some(proposal_id) = ev.payload.get("proposal_id").and_then(Value::as_str)
            {
                auto_apply_approved_proposal(state, proposal_id).await;
            }
        }
        "run.completed" => {
            if let Some(ref rid) = ev.run_id {
                cleanup_run_orchestrator_state(state, rid, false).await;
            }
        }
        "run.failed" | "run.cancelled" => {
            if let Some(ref rid) = ev.run_id {
                cleanup_run_orchestrator_state(state, rid, true).await;
            }
        }
        _ => {}
    }
}

async fn handle_approval_resolved(
    state: &AppState,
    approval_id: &str,
    approved: bool,
    continue_with_supplement: bool,
    auto_redispatch: bool,
) {
    if !continue_with_supplement {
        let mut handled = state.handled_approvals.lock().await;
        if !handled.insert(approval_id.to_string()) {
            return;
        }
    }

    // 1. Relay to any CodexAppServerAdapter waiting on a oneshot channel.
    state.relay_runtime_approval(approval_id, approved).await;

    let Ok(approval) = state.store.get_approval(approval_id).await else {
        return;
    };

    // 2. Ensure approved ContextPatch proposals are applied to Master Context.
    if approved
        && approval.kind == ApprovalKind::ContextPatch
        && let Some(proposal_id) = approval.payload.get("proposal_id").and_then(Value::as_str)
    {
        auto_apply_approved_proposal(state, proposal_id).await;
    }

    // 3. Complete any deferred Git worktree merge/cleanup and advance waves on TaskCompletion.
    if approval.kind == ApprovalKind::TaskCompletion
        && let (Some(rid), Some(tid)) = (&approval.run_id, &approval.task_id)
    {
        if continue_with_supplement {
            // Ensure run transitions out of waiting_approval if needed before re-dispatching.
            let _ = state.store.advance_run_waves(rid).await;
            let mut mode = run_dispatch_mode(&state.store, rid).await;
            if mode == RunDispatchMode::None && auto_redispatch {
                let _ = ensure_run_runtime_state(
                    &state.store,
                    rid,
                    &approval.workspace_id,
                    RunDispatchMode::Live,
                )
                .await;
                mode = RunDispatchMode::Live;
            }
            // Keep existing worktree & branch so re-dispatch continues from prior changes.
            match mode {
                RunDispatchMode::Mock => {
                    if let Err(err) = dispatch_mock_wave(state, rid).await {
                        tracing::warn!(run_id = %rid, error = %err, "dispatch_mock_wave after supplement failed");
                    }
                }
                RunDispatchMode::Live => {
                    if let Err(err) = dispatch_live_wave(state, rid).await {
                        tracing::warn!(run_id = %rid, error = %err, "dispatch_live_wave after supplement failed");
                    }
                }
                RunDispatchMode::None => {}
            }
            return;
        }

        let pending = take_pending_worktree_merge_item(&state.store, rid, tid).await;
        if let Some(merge_item) = pending {
            if approved {
                match finalize_worktree_merge_or_resolve_conflict(
                    state,
                    &merge_item,
                    approval.agent_id.as_deref(),
                    Some(&approval),
                    None,
                )
                .await
                {
                    Ok(MergeFinalization::Escalated { .. }) => {
                        // Hold wave advancement until the escalated conflict override is resolved.
                        return;
                    }
                    Ok(MergeFinalization::Merged { .. }) => {}
                    Err(err) => {
                        tracing::warn!(run_id = %rid, task_id = %tid, error = %err, "deferred worktree merge failed");
                    }
                }
            } else {
                let _ = cleanup_worktree_only(state, &merge_item).await;
            }
        }

        // Advance waves strictly AFTER deferred worktree merge/cleanup so Wave N+1 sees merged commits
        // and rejected approvals transition the run out of waiting_approval cleanly.
        let _ = state.store.advance_run_waves(rid).await;
        state.reconcile_workspace_leases(&approval.workspace_id).await;

        if approved {
            match run_dispatch_mode(&state.store, rid).await {
                RunDispatchMode::Mock => {
                    if let Err(err) = dispatch_mock_wave(state, rid).await {
                        tracing::warn!(run_id = %rid, error = %err, "dispatch_mock_wave after approval failed");
                    }
                }
                RunDispatchMode::Live => {
                    if let Err(err) = dispatch_live_wave(state, rid).await {
                        tracing::warn!(run_id = %rid, error = %err, "dispatch_live_wave after approval failed");
                    }
                }
                RunDispatchMode::None => {}
            }
        }
    } else if approval.kind == ApprovalKind::FileConflictOverride
        && let Some(conflict_id) = approval.payload.get("conflict_id").and_then(Value::as_str)
    {
        if approved {
            match retry_conflict_resolution(state, conflict_id, approval.decision_note.as_deref())
                .await
            {
                Ok(Some(MergeFinalization::Merged { .. })) => {
                    if let Some(ref rid) = approval.run_id {
                        let _ = state.store.advance_run_waves(rid).await;
                        state.reconcile_workspace_leases(&approval.workspace_id).await;
                        match run_dispatch_mode(&state.store, rid).await {
                            RunDispatchMode::Mock => {
                                let _ = dispatch_mock_wave(state, rid).await;
                            }
                            RunDispatchMode::Live => {
                                let _ = dispatch_live_wave(state, rid).await;
                            }
                            RunDispatchMode::None => {}
                        }
                    }
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(
                        %conflict_id,
                        error = %err,
                        "retry_conflict_resolution on FileConflictOverride failed"
                    );
                }
            }
        } else {
            let _ = state
                .store
                .update_worktree_merge_conflict_status(
                    conflict_id,
                    WorktreeConflictStatus::Failed,
                    None,
                    None,
                    None,
                    Some("Rejected by human director"),
                )
                .await;
            if let (Some(rid), Some(tid)) = (&approval.run_id, &approval.task_id)
                && let Some(merge_item) = take_pending_worktree_merge_item(&state.store, rid, tid).await
            {
                let _ = cleanup_worktree_only(state, &merge_item).await;
            }
        }
    }
}

async fn auto_apply_approved_proposal(state: &AppState, proposal_id: &str) {
    let Ok(proposal) = state.store.get_context_proposal(proposal_id).await else {
        return;
    };
    if proposal.status != PatchStatus::Approved {
        return;
    }
    let reviewer = proposal
        .reviewed_by
        .as_deref()
        .unwrap_or("orchestrator");
    if let Err(err) = state
        .store
        .apply_context_revision(
            &proposal.doc_id,
            proposal.base_version,
            &proposal.proposed_content,
            &proposal.diff_summary,
            reviewer,
            Some(&proposal.id),
        )
        .await
    {
        tracing::warn!(%proposal_id, error = %err, "failed to auto-apply approved context patch");
    }
}

async fn dispatch_mock_wave(state: &AppState, run_id: &str) -> LokiroResult<()> {
    let run = state.store.get_run(run_id).await?;
    if run.status != lokiro_core::RunStatus::Running {
        return Ok(());
    }

    let workspace = state.store.get_workspace(&run.workspace_id).await?;
    let steps = state.store.list_run_steps(run_id).await?;
    let channels = state
        .store
        .list_channels(&run.workspace_id, Some(run_id))
        .await?;

    let decomposing_tasks_for_run = state
        .store
        .get_active_decomposing_task_ids(run_id)
        .await
        .unwrap_or_default();

    let ready_steps: Vec<_> = steps
        .into_iter()
        .filter(|s| {
            s.wave_index == run.current_wave
                && s.status == TaskStatus::Ready
                && !decomposing_tasks_for_run.contains(&s.task_id)
        })
        .collect();

    for step in ready_steps {
        let key = (run_id.to_string(), step.task_id.clone());
        {
            let mut in_flight = state.in_flight_steps.lock().await;
            if !in_flight.insert(key.clone()) {
                continue;
            }
        }

        let state_cloned = state.clone();
        let workspace_cloned = workspace.clone();
        let plan_cloned = run.compiled_plan.clone();
        let channels_cloned = channels.clone();
        let run_id_owned = run_id.to_string();

        tokio::spawn(async move {
            let res = execute_mock_step(
                &state_cloned,
                &workspace_cloned.id,
                Path::new(&workspace_cloned.root_path),
                &run_id_owned,
                &plan_cloned,
                &channels_cloned,
                &step.id,
                &step.task_id,
                step.lane_index,
            )
            .await;

            state_cloned.in_flight_steps.lock().await.remove(&key);

            if let Err(err) = res {
                tracing::warn!(
                    run_id = %run_id_owned,
                    task_id = %step.task_id,
                    error = %err,
                    "mock worker step execution failed"
                );
                let agent_id = format!(
                    "mock-{}-{}",
                    short_id(&run_id_owned),
                    short_id(&step.task_id)
                );
                handle_worker_step_error(
                    &state_cloned,
                    &workspace_cloned.id,
                    &run_id_owned,
                    &step.task_id,
                    &agent_id,
                    &err,
                )
                .await;
            }
        });
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn execute_mock_step(
    state: &AppState,
    workspace_id: &str,
    workspace_root: &Path,
    run_id: &str,
    compiled_plan: &CompiledPlan,
    channels: &[DiscussionChannel],
    step_id: &str,
    task_id: &str,
    lane_index: usize,
) -> LokiroResult<()> {
    let task = state.store.get_task(task_id).await?;
    let agent_id = format!("mock-{}-{}", short_id(run_id), short_id(task_id));
    let agent_name = format!("Mock Worker ({} / lane {})", task.title, lane_index);

    let (working_dir, worktree_pair) = provision_step_worktree(
        state,
        workspace_id,
        workspace_root,
        run_id,
        &task,
        &agent_id,
    )
    .await?;

    let callbacks = Arc::new(StoreMockCallbacks {
        state: state.clone(),
        workspace_id: workspace_id.to_string(),
        run_id: run_id.to_string(),
        task: task.clone(),
        agent_name: agent_name.clone(),
        compiled_plan: compiled_plan.clone(),
        channels: channels.to_vec(),
        worktree: worktree_pair,
    });

    let config = MockAgentConfig {
        step_delay: Duration::from_millis(10),
        file_write: None,
        discussion_message: None,
        handoff_summary: None,
        simulate_failure: task
            .metadata
            .get("mock_simulate_failure")
            .and_then(Value::as_str)
            .map(ToString::to_string),
    };

    let adapter = MockAgentAdapter::new(config).with_callbacks(callbacks);
    let (events_tx, mut events_rx) = mpsc::channel(64);

    let store_for_events = state.store.clone();
    let ws_id_owned = workspace_id.to_string();
    let run_id_owned = run_id.to_string();
    let task_id_owned = task_id.to_string();
    let agent_id_owned = agent_id.clone();

    let events_handle = tokio::spawn(async move {
        while let Some(evt) = events_rx.recv().await {
            if let AdapterEvent::Progress {
                percent: Some(pct),
                message,
                ..
            } = evt
                && (25..100).contains(&pct)
            {
                let _ = store_for_events
                    .report_task_progress(
                        &ws_id_owned,
                        Some(&run_id_owned),
                        &task_id_owned,
                        &agent_id_owned,
                        Some(pct),
                        &message,
                    )
                    .await;
            }
        }
    });

    let task_model = task
        .metadata
        .get("model")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let task_effort = task
        .metadata
        .get("effort")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<lokiro_core::ReasoningEffort>().ok());

    let prompt = format!("Execute task '{}': {}", task.title, task.description);
    let model_hint = task_model.clone();
    let agent_id_for_usage = agent_id.clone();

    let ctx = ExecutionContext {
        workspace_id: workspace_id.to_string(),
        run_id: Some(run_id.to_string()),
        step_id: step_id.to_string(),
        agent_id,
        task: task.clone(),
        workspace_root: workspace_root.to_path_buf(),
        working_dir,
        mcp_server_url: Some(format!("http://127.0.0.1:{}/mcp", state.http_port)),
        prompt: prompt.clone(),
        system_prompt: None,
        session_continuation: None,
        cache_key: None,
        conversation_history: Vec::new(),
        model: task_model,
        effort: task_effort,
        approval_handler: None,
        metadata: task.metadata.clone(),
    };

    let exec_res = adapter.execute(ctx, events_tx).await;
    let _ = events_handle.await;
    if let Ok(ref outcome) = exec_res {
        record_step_usage(
            state,
            workspace_id,
            Some(run_id),
            Some(task_id),
            Some(step_id),
            Some(&agent_id_for_usage),
            AgentProvider::Mock,
            AgentTransport::InProcess,
            model_hint.as_deref(),
            "executing",
            &prompt,
            outcome,
        )
        .await;
    }
    exec_res.map(|_| ())
}

struct StoreMockCallbacks {
    state: AppState,
    workspace_id: String,
    run_id: String,
    task: TaskNode,
    agent_name: String,
    compiled_plan: CompiledPlan,
    channels: Vec<DiscussionChannel>,
    worktree: Option<(lokiro_runtime::WorktreeInfo, String)>,
}

impl MockRuntimeCallbacks for StoreMockCallbacks {
    fn on_register(&self, workspace_id: &str, agent_id: &str) -> BoxFuture<'_, LokiroResult<()>> {
        let store = self.state.store.clone();
        let workspace_id = workspace_id.to_string();
        let agent_id = agent_id.to_string();
        let agent_name = self.agent_name.clone();
        let task_meta = self.task.metadata.clone();
        Box::pin(async move {
            let now = Utc::now();
            let mut metadata = json!({ "mock": true });
            let configured_model = clean_non_empty_str(task_meta.get("model").and_then(Value::as_str));
            let configured_effort = task_meta
                .get("effort")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<ReasoningEffort>().ok());
            if configured_model.is_some() || configured_effort.is_some() {
                let telemetry = resolve_model_telemetry(
                    AgentProvider::Mock,
                    AgentTransport::InProcess,
                    configured_model,
                    configured_effort,
                );
                if let Some(obj) = metadata.as_object_mut() {
                    telemetry.write_to_json_object(obj, None);
                }
            }
            store
                .register_agent(AgentInfo {
                    id: agent_id,
                    workspace_id,
                    name: agent_name,
                    provider: AgentProvider::Mock,
                    transport: AgentTransport::InProcess,
                    status: AgentStatus::Idle,
                    capabilities: vec!["mock".to_string(), "code".to_string()],
                    current_task_id: None,
                    last_heartbeat_at: now,
                    metadata,
                    registered_at: now,
                })
                .await?;
            Ok(())
        })
    }

    fn on_claim(&self, task_id: &str, agent_id: &str) -> BoxFuture<'_, LokiroResult<()>> {
        let state = self.state.clone();
        let workspace_id = self.workspace_id.clone();
        let run_id = self.run_id.clone();
        let task_id = task_id.to_string();
        let agent_id = agent_id.to_string();
        Box::pin(async move {
            let claimed = state
                .store
                .claim_task_atomic(&workspace_id, Some(&run_id), &task_id, &agent_id, Some(300))
                .await?;
            state.track_leases(&claimed.leases);
            Ok(())
        })
    }

    fn on_peer_discover(
        &self,
        task_id: &str,
        _agent_id: &str,
    ) -> BoxFuture<'_, LokiroResult<Vec<String>>> {
        let peers = allowed_peers(&self.compiled_plan, task_id);
        Box::pin(async move { Ok(peers) })
    }

    fn on_discussion_post(
        &self,
        task_id: &str,
        agent_id: &str,
        message: &str,
    ) -> BoxFuture<'_, LokiroResult<()>> {
        let store = self.state.store.clone();
        let allowed = allowed_channels(&self.compiled_plan, task_id);
        let channel = self.channels.iter().find(|ch| {
            allowed.contains(&ch.name)
                && (ch.participant_task_ids.is_empty()
                    || ch.participant_task_ids.iter().any(|id| id == task_id))
        });
        let channel_id = channel.map(|ch| ch.id.clone());
        let task_id = task_id.to_string();
        let agent_id = agent_id.to_string();
        let agent_name = self.agent_name.clone();
        let message = message.to_string();

        Box::pin(async move {
            let Some(cid) = channel_id else {
                return Ok(());
            };
            match store
                .post_discussion_message(
                    &cid,
                    &agent_id,
                    &agent_name,
                    SenderType::Agent,
                    Some(&task_id),
                    &message,
                    None,
                )
                .await
            {
                Ok(_) => Ok(()),
                Err(LokiroError::PolicyViolation(_)) => Ok(()),
                Err(e) => Err(e),
            }
        })
    }

    fn on_handoff(
        &self,
        task_id: &str,
        agent_id: &str,
        summary: &str,
    ) -> BoxFuture<'_, LokiroResult<()>> {
        let state = self.state.clone();
        let workspace_id = self.workspace_id.clone();
        let run_id = self.run_id.clone();
        let task = self.task.clone();
        let worktree = self.worktree.clone();
        let task_id = task_id.to_string();
        let agent_id = agent_id.to_string();
        let summary = summary.to_string();

        Box::pin(async move {
            // Optional Master Context patch proposal declared in task metadata.
            if let Some(patch_spec) = task.metadata.get("mock_propose_context_patch") {
                maybe_propose_mock_context_patch(
                    &state,
                    &workspace_id,
                    &task_id,
                    &agent_id,
                    patch_spec,
                )
                .await?;
            }

            let mut diff_summary: Option<String> = None;
            let mut has_commit = false;

            if let Some((ref wt_info, _)) = worktree {
                let captured = state
                    .worktree_mgr
                    .capture_diff_summary(&wt_info.worktree_path)
                    .await?;
                if !captured.stat.trim().is_empty() {
                    diff_summary = Some(captured.stat.clone());
                } else if !captured.changed_files.is_empty() {
                    diff_summary = Some(format!("changed: {}", captured.changed_files.join(", ")));
                }
                let commit_msg = format!("lokiro({}): {}", short_id(&run_id), task.title);
                if state
                    .worktree_mgr
                    .commit_worktree_changes(&wt_info.worktree_path, &commit_msg)
                    .await?
                    .is_some()
                {
                    has_commit = true;
                }
            }

            // Register pending worktree merge BEFORE submit_task_handoff so an immediate
            // human approval cannot race ahead of pending_worktree_merges registration.
            let pre_registered_merge = worktree.as_ref().map(|(wt_info, target_branch)| {
                PendingWorktreeMerge {
                    worktree: wt_info.clone(),
                    target_branch: target_branch.clone(),
                    run_id: run_id.clone(),
                    task_id: task_id.clone(),
                }
            });
            if let Some(ref merge_item) = pre_registered_merge {
                let _ = persist_pending_worktree_merge(&state.store, merge_item).await;
            }

            let handoff = match state
                .store
                .submit_task_handoff(
                    &workspace_id,
                    Some(&run_id),
                    &task_id,
                    &agent_id,
                    &summary,
                    diff_summary.as_deref(),
                    false,
                )
                .await
            {
                Ok(h) => h,
                Err(err) => {
                    if pre_registered_merge.is_some() {
                        let _ = take_pending_worktree_merge_item(&state.store, &run_id, &task_id).await;
                    }
                    return Err(err);
                }
            };
            let _ = state.lease_mgr.release_for_task(&task_id);
            state.reconcile_workspace_leases(&workspace_id).await;

            if pre_registered_merge.is_some() && handoff.task_status == TaskStatus::Done {
                if let Some(merge_item) =
                    take_pending_worktree_merge_item(&state.store, &run_id, &task_id).await
                {
                    if has_commit {
                        let _ = finalize_worktree_merge_or_resolve_conflict(
                            &state,
                            &merge_item,
                            Some(&agent_id),
                            None,
                            None,
                        )
                        .await?;
                    } else {
                        cleanup_worktree_only(&state, &merge_item).await?;
                    }
                }
            }

            Ok(())
        })
    }
}

async fn maybe_propose_mock_context_patch(
    state: &AppState,
    workspace_id: &str,
    task_id: &str,
    agent_id: &str,
    spec: &Value,
) -> LokiroResult<()> {
    let doc = if let Some(doc_id) = spec.get("doc_id").and_then(Value::as_str) {
        state.store.get_context_doc(doc_id).await?
    } else if let Some(slug) = spec.get("slug").and_then(Value::as_str) {
        state
            .store
            .get_context_doc_by_slug(workspace_id, slug)
            .await?
    } else {
        return Ok(());
    };

    let proposed_content = spec
        .get("proposed_content")
        .and_then(Value::as_str)
        .unwrap_or(&doc.content);
    let diff_summary = spec
        .get("diff_summary")
        .and_then(Value::as_str)
        .unwrap_or("Mock agent proposed context update");
    let rationale = spec
        .get("rationale")
        .and_then(Value::as_str)
        .unwrap_or("Update Master Context with task deliverable summary");

    state
        .store
        .propose_context_patch(
            workspace_id,
            &doc.id,
            doc.version,
            proposed_content,
            diff_summary,
            rationale,
            Some(agent_id),
            Some(task_id),
        )
        .await?;

    Ok(())
}

const MAX_CONFLICT_RESOLUTION_ROUNDS: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
enum MergeFinalization {
    Merged {
        merge_sha: String,
    },
    Escalated {
        conflict_id: String,
        approval_id: String,
    },
}

#[derive(Debug, Clone)]
enum ConflictRoundOutcome {
    ReadyToMerge { summary: String },
    RetryNeeded { reason: String },
    Escalate { reason: String },
}

async fn resolve_task_agent_id(
    store: &lokiro_store::Store,
    workspace_id: &str,
    run_id: &str,
    task_id: &str,
    hint: Option<&str>,
) -> Option<String> {
    if let Some(h) = hint.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(h.to_string());
    }
    if let Ok(steps) = store.list_run_steps(run_id).await
        && let Some(aid) = steps
            .into_iter()
            .find(|s| s.task_id == task_id)
            .and_then(|s| s.agent_id)
            .filter(|s| !s.trim().is_empty())
    {
        return Some(aid);
    }
    if let Ok(task) = store.get_task(task_id).await
        && let Some(aid) = task.assigned_agent_id.filter(|s| !s.trim().is_empty())
    {
        return Some(aid);
    }
    if let Ok(events) = store
        .list_timeline(workspace_id, Some(run_id), Some(0), None, Some(300))
        .await
    {
        for ev in events.into_iter().rev() {
            if ev.task_id.as_deref() == Some(task_id)
                && matches!(
                    ev.event_type.as_str(),
                    "task.handoff" | "orchestrator.step_dispatched" | "task.claimed"
                )
                && let Some(aid) = ev.agent_id.filter(|s| !s.trim().is_empty())
            {
                return Some(aid);
            }
        }
    }
    None
}

async fn identify_conflicting_counterparty(
    store: &lokiro_store::Store,
    workspace_id: &str,
    run_id: &str,
    incoming_task_id: &str,
    conflict: &MergeConflictDetails,
) -> Option<(String, Option<String>, Option<String>)> {
    let target_commits: HashSet<&str> = conflict
        .conflicted_files
        .iter()
        .flat_map(|f| f.target_commits.iter().map(String::as_str))
        .collect();
    let conflicted_paths: Vec<String> = conflict
        .conflicted_files
        .iter()
        .map(|f| f.path.clone())
        .collect();

    if let Ok(mut events) = store
        .list_timeline(workspace_id, None, Some(0), Some("worktree.merged"), Some(300))
        .await
    {
        // Prefer same-run events first, then most recent across workspace.
        events.sort_by(|a, b| {
            let a_same = a.run_id.as_deref() == Some(run_id);
            let b_same = b.run_id.as_deref() == Some(run_id);
            b_same.cmp(&a_same).then_with(|| b.seq.cmp(&a.seq))
        });
        for ev in events {
            let Some(cp_task_id) = ev.task_id.as_deref().filter(|id| *id != incoming_task_id) else {
                continue;
            };
            let merge_sha = ev
                .payload
                .get("merge_sha")
                .and_then(Value::as_str)
                .map(str::to_string);
            let head_sha = ev
                .payload
                .get("head_sha")
                .and_then(Value::as_str)
                .map(str::to_string);
            let sha_match = merge_sha
                .as_deref()
                .is_some_and(|s| target_commits.contains(s))
                || head_sha
                    .as_deref()
                    .is_some_and(|s| target_commits.contains(s));
            let file_match = ev
                .payload
                .get("changed_files")
                .and_then(Value::as_array)
                .is_some_and(|arr| {
                    arr.iter().filter_map(Value::as_str).any(|p| {
                        conflicted_paths.iter().any(|cp| cp == p)
                    })
                });
            if sha_match || file_match {
                let cp_agent = ev
                    .payload
                    .get("agent_id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or(ev.agent_id.clone());
                let resolved_agent =
                    resolve_task_agent_id(store, workspace_id, run_id, cp_task_id, cp_agent.as_deref())
                        .await;
                return Some((cp_task_id.to_string(), resolved_agent, merge_sha));
            }
        }
    }

    // Fallback: match completed tasks in this run whose write_scope overlaps any conflicted file.
    if let Ok(steps) = store.list_run_steps(run_id).await {
        for step in steps {
            if step.task_id == incoming_task_id || step.status != TaskStatus::Done {
                continue;
            }
            if let Ok(t) = store.get_task(&step.task_id).await
                && !t.write_scope.is_empty()
                && scopes_overlap(&t.write_scope, &conflicted_paths)
            {
                let cp_agent = resolve_task_agent_id(
                    store,
                    workspace_id,
                    run_id,
                    &t.id,
                    step.agent_id.as_deref(),
                )
                .await;
                return Some((t.id, cp_agent, None));
            }
        }
    }

    None
}

fn build_conflict_channel_name(incoming_task_id: &str, counterparty_task_id: Option<&str>) -> String {
    match counterparty_task_id {
        Some(cp) => format!("conflict:{}+{}", short_id(incoming_task_id), short_id(cp)),
        None => format!("conflict:{}", short_id(incoming_task_id)),
    }
}

async fn post_conflict_channel_msg(
    store: &lokiro_store::Store,
    channel_id: &str,
    sender_id: &str,
    sender_name: &str,
    sender_type: SenderType,
    task_id: Option<&str>,
    content: &str,
) {
    match store
        .post_discussion_message(
            channel_id,
            sender_id,
            sender_name,
            sender_type,
            task_id,
            content,
            None,
        )
        .await
    {
        Ok(_) => {}
        Err(LokiroError::PolicyViolation(_)) if sender_type == SenderType::Agent => {
            let _ = store
                .post_discussion_message(
                    channel_id,
                    sender_id,
                    sender_name,
                    SenderType::System,
                    task_id,
                    content,
                    None,
                )
                .await;
        }
        Err(err) => {
            tracing::debug!(%channel_id, error = %err, "failed to post conflict channel message");
        }
    }
}

async fn emit_conflict_party_event(
    store: &lokiro_store::Store,
    workspace_id: &str,
    run_id: &str,
    conflict_id: &str,
    channel_id: &str,
    task_id: Option<&str>,
    agent_id: Option<&str>,
    role: &str,
    phase: &str,
    round: u32,
    summary: &str,
) {
    let actor = agent_id
        .map(|a| format!("agent:{a}"))
        .unwrap_or_else(|| "system".to_string());
    let _ = store
        .append_audit_event(
            workspace_id,
            Some(run_id),
            task_id,
            agent_id,
            "worktree.conflict_party_responded",
            &actor,
            json!({
                "conflict_id": conflict_id,
                "conflict_channel_id": channel_id,
                "role": role,
                "phase": phase,
                "round": round,
                "summary": summary,
            }),
        )
        .await;
}

fn resolve_conflict_markers_combined(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut lines = raw.lines().peekable();
    let mut saw_conflict = false;

    while let Some(line) = lines.next() {
        if line.starts_with("<<<<<<<") {
            saw_conflict = true;
            let mut ours = Vec::new();
            let mut theirs = Vec::new();
            let mut in_theirs = false;
            let mut closed = false;
            for inner in lines.by_ref() {
                if inner.starts_with("=======") {
                    in_theirs = true;
                } else if inner.starts_with(">>>>>>>") {
                    closed = true;
                    break;
                } else if in_theirs {
                    theirs.push(inner);
                } else {
                    ours.push(inner);
                }
            }
            if !closed {
                return None;
            }
            // Emit target_branch (theirs during worktree merge) first, then incoming (ours), preserving both sides cleanly.
            for l in theirs {
                out.push_str(l);
                out.push('\n');
            }
            for l in ours {
                if !out.lines().any(|existing| existing == l) || l.trim().is_empty() {
                    out.push_str(l);
                    out.push('\n');
                }
            }
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }

    if !saw_conflict {
        return Some(raw.to_string());
    }
    Some(out)
}

fn parse_conflict_signoff_verdict(summary: &str) -> (bool, String) {
    let trimmed = summary.trim();
    if let Some(start) = trimmed.find('{')
        && let Some(end) = trimmed.rfind('}')
        && let Ok(val) = serde_json::from_str::<Value>(&trimmed[start..=end])
        && let Some(approved) = val.get("approved").and_then(Value::as_bool)
    {
        let feedback = val
            .get("feedback")
            .and_then(Value::as_str)
            .unwrap_or(trimmed)
            .to_string();
        return (approved, feedback);
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("\"approved\":false")
        || lower.contains("\"approved\": false")
        || lower.starts_with("reject")
        || lower.contains("not approved")
    {
        (false, trimmed.to_string())
    } else {
        (true, trimmed.to_string())
    }
}

const CONFLICT_SYSTEM_PROMPT: &str = "You are participating in Lokiro two-party Git worktree merge conflict resolution. Follow each phase's exact read-only or edit instructions, preserve both parties' invariants, and never run `git commit` or `git merge --abort`.";

#[allow(clippy::too_many_arguments)]
async fn execute_conflict_turn(
    state: &AppState,
    adapter: Box<dyn RuntimeAdapter>,
    workspace_id: &str,
    workspace_root: &Path,
    working_dir: &Path,
    run_id: &str,
    step_id: &str,
    agent_id: &str,
    task: &TaskNode,
    model: Option<String>,
    effort: Option<ReasoningEffort>,
    prompt: String,
    system_prompt: Option<String>,
    session_continuation: Option<SessionContinuation>,
    cache_key: Option<String>,
    conversation_history: Vec<ConversationTurn>,
    fallback_full_prompt: Option<String>,
) -> LokiroResult<(lokiro_runtime::ExecutionOutcome, Option<String>)> {
    let provider = adapter.provider();
    let transport = adapter.transport();
    let (events_tx, mut events_rx) = mpsc::channel(32);
    let drain_handle = tokio::spawn(async move {
        let mut cid: Option<String> = None;
        while let Some(evt) = events_rx.recv().await {
            if let AdapterEvent::ConversationState {
                conversation_id, ..
            } = evt
                && !conversation_id.trim().is_empty()
            {
                cid = Some(conversation_id);
            }
        }
        cid
    });
    let mut metadata = task.metadata.clone();
    if let Some(ref fb) = fallback_full_prompt
        && let Some(obj) = metadata.as_object_mut()
    {
        obj.insert("fallback_full_prompt".to_string(), json!(fb));
    }
    let prompt_for_usage = match system_prompt.as_deref() {
        Some(sys) if !sys.trim().is_empty() && !prompt.starts_with(sys) => {
            format!("{sys}\n\n{prompt}")
        }
        _ => prompt.clone(),
    };
    let model_hint = model.clone();
    let ctx = ExecutionContext {
        workspace_id: workspace_id.to_string(),
        run_id: Some(run_id.to_string()),
        step_id: step_id.to_string(),
        agent_id: agent_id.to_string(),
        task: task.clone(),
        workspace_root: workspace_root.to_path_buf(),
        working_dir: working_dir.to_path_buf(),
        mcp_server_url: Some(format!("http://127.0.0.1:{}/mcp", state.http_port)),
        prompt,
        system_prompt,
        session_continuation,
        cache_key,
        conversation_history,
        model,
        effort,
        approval_handler: None,
        metadata,
    };
    let outcome = adapter.execute(ctx, events_tx).await?;
    let event_cid = drain_handle.await.ok().flatten();
    let final_cid = event_cid.or_else(|| {
        outcome
            .raw_output
            .as_ref()
            .and_then(|v| v.get("conversation_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    });
    record_step_usage(
        state,
        workspace_id,
        Some(run_id),
        Some(&task.id),
        Some(step_id),
        Some(agent_id),
        provider,
        transport,
        model_hint.as_deref(),
        "conflict_resolution",
        &prompt_for_usage,
        &outcome,
    )
    .await;
    Ok((outcome, final_cid))
}

#[allow(clippy::too_many_arguments)]
async fn run_mock_joint_conflict_resolution(
    state: &AppState,
    ws_id: &str,
    item: &PendingWorktreeMerge,
    conflict_id: &str,
    channel_id: &str,
    incoming_task: &TaskNode,
    incoming_agent_id: &str,
    counterparty_task: Option<&TaskNode>,
    counterparty_agent_id: Option<&str>,
    conflicted_paths: &[String],
    round: u32,
    human_guidance: Option<&str>,
) -> LokiroResult<ConflictRoundOutcome> {
    if let (Some(cp_task), Some(cp_agent)) = (counterparty_task, counterparty_agent_id) {
        let proposal = format!(
            "[Round {round} Proposal] Counterparty task '{}' ({}) requires preserving its merged edits in [{}].{}",
            cp_task.title,
            cp_agent,
            conflicted_paths.join(", "),
            human_guidance
                .map(|g| format!(" Human guidance: {g}"))
                .unwrap_or_default()
        );
        post_conflict_channel_msg(
            &state.store,
            channel_id,
            cp_agent,
            cp_agent,
            SenderType::Agent,
            Some(&cp_task.id),
            &proposal,
        )
        .await;
        emit_conflict_party_event(
            &state.store,
            ws_id,
            &item.run_id,
            conflict_id,
            channel_id,
            Some(&cp_task.id),
            Some(cp_agent),
            "counterparty",
            "proposal",
            round,
            &proposal,
        )
        .await;
    }

    if incoming_task
        .metadata
        .get("mock_conflict_fail")
        .and_then(Value::as_bool)
        == Some(true)
    {
        let reason = "Incoming mock worker simulated unresolvable conflict (mock_conflict_fail=true)".to_string();
        post_conflict_channel_msg(
            &state.store,
            channel_id,
            incoming_agent_id,
            incoming_agent_id,
            SenderType::Agent,
            Some(&incoming_task.id),
            &reason,
        )
        .await;
        emit_conflict_party_event(
            &state.store,
            ws_id,
            &item.run_id,
            conflict_id,
            channel_id,
            Some(&incoming_task.id),
            Some(incoming_agent_id),
            "incoming",
            "resolution",
            round,
            &reason,
        )
        .await;
        return Ok(ConflictRoundOutcome::Escalate { reason });
    }

    for rel in conflicted_paths {
        let full = item.worktree.worktree_path.join(rel);
        let raw = tokio::fs::read_to_string(&full).await.map_err(|e| {
            LokiroError::Runtime(format!("failed to read conflicted file {}: {e}", full.display()))
        })?;
        let Some(resolved) = resolve_conflict_markers_combined(&raw) else {
            return Ok(ConflictRoundOutcome::RetryNeeded {
                reason: format!("malformed conflict markers in {rel}"),
            });
        };
        tokio::fs::write(&full, resolved).await.map_err(|e| {
            LokiroError::Runtime(format!("failed to write resolved file {}: {e}", full.display()))
        })?;
    }

    let remaining = state
        .worktree_mgr
        .find_remaining_conflict_markers(&item.worktree.worktree_path, conflicted_paths)
        .await?;
    if !remaining.is_empty() {
        return Ok(ConflictRoundOutcome::RetryNeeded {
            reason: format!("conflict markers remain in {}", remaining.join(", ")),
        });
    }

    let resolution_note = format!(
        "[Round {round} Resolution] Incoming task '{}' ({}) combined both parties' edits in [{}] with zero conflict markers.",
        incoming_task.title,
        incoming_agent_id,
        conflicted_paths.join(", ")
    );
    post_conflict_channel_msg(
        &state.store,
        channel_id,
        incoming_agent_id,
        incoming_agent_id,
        SenderType::Agent,
        Some(&incoming_task.id),
        &resolution_note,
    )
    .await;
    emit_conflict_party_event(
        &state.store,
        ws_id,
        &item.run_id,
        conflict_id,
        channel_id,
        Some(&incoming_task.id),
        Some(incoming_agent_id),
        "incoming",
        "resolution",
        round,
        &resolution_note,
    )
    .await;

    if let (Some(cp_task), Some(cp_agent)) = (counterparty_task, counterparty_agent_id) {
        let signoff = format!(
            "{{\"approved\": true, \"feedback\": \"Counterparty '{}' verified preserved edits in [{}].\"}}",
            cp_task.title,
            conflicted_paths.join(", ")
        );
        post_conflict_channel_msg(
            &state.store,
            channel_id,
            cp_agent,
            cp_agent,
            SenderType::Agent,
            Some(&cp_task.id),
            &signoff,
        )
        .await;
        emit_conflict_party_event(
            &state.store,
            ws_id,
            &item.run_id,
            conflict_id,
            channel_id,
            Some(&cp_task.id),
            Some(cp_agent),
            "counterparty",
            "signoff",
            round,
            &signoff,
        )
        .await;
    }

    Ok(ConflictRoundOutcome::ReadyToMerge {
        summary: format!(
            "Joint mock resolution completed in round {round} for [{}]",
            conflicted_paths.join(", ")
        ),
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_live_joint_conflict_resolution(
    state: &AppState,
    ws_id: &str,
    workspace_root: &Path,
    item: &PendingWorktreeMerge,
    conflict_id: &str,
    channel_id: &str,
    channel_name: &str,
    incoming_task: &TaskNode,
    incoming_agent_id: &str,
    counterparty_task: Option<&TaskNode>,
    counterparty_agent_id: Option<&str>,
    details: &MergeConflictDetails,
    conflicted_paths: &[String],
    round: u32,
    human_guidance: Option<&str>,
    prior_feedback: Option<&str>,
) -> LokiroResult<ConflictRoundOutcome> {
    let run_override = run_model_override(&state.store, &item.run_id).await;
    let in_binding = resolve_live_binding(
        state,
        ws_id,
        workspace_root,
        incoming_task,
        run_override.as_ref(),
    )
    .await;
    let cp_binding = if let Some(cp_task) = counterparty_task {
        Some(resolve_live_binding(state, ws_id, workspace_root, cp_task, run_override.as_ref()).await)
    } else {
        None
    };

    if in_binding.provider == AgentProvider::Mock
        && cp_binding
            .as_ref()
            .is_none_or(|b| b.provider == AgentProvider::Mock)
    {
        return run_mock_joint_conflict_resolution(
            state,
            ws_id,
            item,
            conflict_id,
            channel_id,
            incoming_task,
            incoming_agent_id,
            counterparty_task,
            counterparty_agent_id,
            conflicted_paths,
            round,
            human_guidance,
        )
        .await;
    }

    let Some(in_adapter) = in_binding.adapter else {
        return Ok(ConflictRoundOutcome::Escalate {
            reason: in_binding
                .fallback_reason
                .unwrap_or_else(|| "No live adapter available for incoming conflicting task".to_string()),
        });
    };

    let excerpts = details
        .conflicted_files
        .iter()
        .map(|f| format!("### {}\n{}", f.path, f.conflict_excerpt))
        .collect::<Vec<_>>()
        .join("\n\n");

    let conflict_cache_key = Some(format!("lokiro:{ws_id}:conflict:{conflict_id}"));
    let cp_conflict_key = format!("conflict:{conflict_id}:counterparty");
    let in_conflict_key = format!("conflict:{conflict_id}:incoming");

    async fn resolve_conflict_party_session(
        store: &lokiro_store::Store,
        run_id: &str,
        conflict_party_key: &str,
        task_id: &str,
        provider: AgentProvider,
        transport: AgentTransport,
    ) -> (
        Option<SharedConversationSession>,
        Option<SessionContinuation>,
        String,
    ) {
        if !is_resumable_transport(transport) {
            return (None, None, CONFLICT_SYSTEM_PROMPT.to_string());
        }
        let compatible = |s: &SharedConversationSession| {
            s.provider == provider && s.transport == transport && is_resumable_transport(s.transport)
        };
        if let Some(existing) = load_shared_session(store, run_id, conflict_party_key)
            .await
            .filter(compatible)
        {
            let sys = existing
                .frozen_system_prompt
                .clone()
                .unwrap_or_else(|| CONFLICT_SYSTEM_PROMPT.to_string());
            let cont = SessionContinuation::Resume {
                session_id: existing.conversation_id.clone(),
            };
            return (Some(existing), Some(cont), sys);
        }
        let task_key = format!("task:{task_id}");
        if let Some(task_sess) = load_shared_session(store, run_id, &task_key)
            .await
            .filter(compatible)
        {
            let sys = task_sess
                .frozen_system_prompt
                .clone()
                .unwrap_or_else(|| CONFLICT_SYSTEM_PROMPT.to_string());
            let cont = SessionContinuation::Fork {
                session_id: task_sess.conversation_id.clone(),
            };
            return (Some(task_sess), Some(cont), sys);
        }
        (None, None, CONFLICT_SYSTEM_PROMPT.to_string())
    }

    // Phase 1: Counterparty Agent A advisory proposal (round 1)
    if round == 1
        && let (Some(cp_task), Some(cp_agent), Some(cp_b)) = (counterparty_task, counterparty_agent_id, cp_binding.as_ref())
        && let Some(ref cp_adapter_check) = cp_b.adapter
    {
        let _ = cp_adapter_check;
        let cp_binding_fresh =
            resolve_live_binding(state, ws_id, workspace_root, cp_task, run_override.as_ref()).await;
        if let Some(cp_adapter) = cp_binding_fresh.adapter {
            let (cp_prior, cp_cont, cp_sys_prompt) = resolve_conflict_party_session(
                &state.store,
                &item.run_id,
                &cp_conflict_key,
                &cp_task.id,
                cp_binding_fresh.provider,
                cp_binding_fresh.transport,
            )
            .await;
            let proposal_prompt = format!(
                "You are Counterparty Agent `{cp_agent}` for already-merged task `{cp_id}` ('{cp_title}').\n\
                 Incoming task `{in_id}` ('{in_title}', agent `{incoming_agent_id}`) hit a Git merge conflict on branch `{branch}` -> `{target}`.\n\
                 Conflict Channel: `{channel_name}` (id `{channel_id}`)\n\
                 Conflicted Files: {files}\n\
                 {guidance}\n\n\
                 ## Conflict Excerpts\n{excerpts}\n\n\
                 ## Instructions (Read-Only Advisory)\n\
                 1. Do NOT modify files in `{ws_root}`.\n\
                 2. Explain the invariants, contracts, and lines from task '{cp_title}' that MUST be preserved when integrating '{in_title}'.",
                cp_id = cp_task.id,
                cp_title = cp_task.title,
                in_id = incoming_task.id,
                in_title = incoming_task.title,
                branch = item.worktree.branch,
                target = item.target_branch,
                files = conflicted_paths.join(", "),
                guidance = human_guidance
                    .map(|g| format!("Human Guidance: {g}"))
                    .unwrap_or_default(),
                ws_root = workspace_root.display(),
            );
            let step_id = format!("conflict-cp-prop-{}-r{round}", short_id(&cp_task.id));
            let cp_history = cp_prior.as_ref().map(|s| s.turns.clone()).unwrap_or_default();
            let cp_fallback = format!("{cp_sys_prompt}\n\n{proposal_prompt}");
            match execute_conflict_turn(
                state,
                cp_adapter,
                ws_id,
                workspace_root,
                workspace_root,
                &item.run_id,
                &step_id,
                cp_agent,
                cp_task,
                cp_binding_fresh.telemetry.adapter_model.clone(),
                cp_binding_fresh.effort,
                proposal_prompt.clone(),
                Some(cp_sys_prompt.clone()),
                cp_cont,
                conflict_cache_key.clone(),
                cp_history,
                Some(cp_fallback),
            )
            .await
            {
                Ok((out, out_cid)) => {
                    let msg = if out.summary.trim().is_empty() {
                        format!("Counterparty '{}' provided merge invariants for [{}].", cp_task.title, conflicted_paths.join(", "))
                    } else {
                        out.summary
                    };
                    if let Some(cid) = out_cid {
                        let mut turns = cp_prior.as_ref().map(|s| s.turns.clone()).unwrap_or_default();
                        append_session_turn_bounded(&mut turns, proposal_prompt, msg.clone());
                        let mut sess = cp_prior.unwrap_or(SharedConversationSession {
                            conversation_id: cid.clone(),
                            provider: cp_binding_fresh.provider,
                            transport: cp_binding_fresh.transport,
                            model: cp_binding_fresh.telemetry.effective_model.clone(),
                            turns: Vec::new(),
                            frozen_system_prompt: Some(cp_sys_prompt.clone()),
                            prefix_sha256: Some(short_sha256(&cp_sys_prompt)),
                            seen_doc_versions: BTreeMap::new(),
                            seen_message_ids: Vec::new(),
                            seen_handoff_fingerprints: BTreeMap::new(),
                            seen_supplement_count: 0,
                            seen_task_ids: vec![cp_task.id.clone()],
                        });
                        sess.conversation_id = cid;
                        sess.turns = turns;
                        sess.frozen_system_prompt = Some(cp_sys_prompt);
                        save_shared_session(&state.store, &item.run_id, &cp_conflict_key, &sess)
                            .await;
                    }
                    post_conflict_channel_msg(
                        &state.store,
                        channel_id,
                        cp_agent,
                        cp_agent,
                        SenderType::Agent,
                        Some(&cp_task.id),
                        &msg,
                    )
                    .await;
                    emit_conflict_party_event(
                        &state.store,
                        ws_id,
                        &item.run_id,
                        conflict_id,
                        channel_id,
                        Some(&cp_task.id),
                        Some(cp_agent),
                        "counterparty",
                        "proposal",
                        round,
                        &msg,
                    )
                    .await;
                }
                Err(err) => {
                    tracing::warn!(%conflict_id, error = %err, "counterparty proposal turn failed");
                }
            }
        }
    }

    // Phase 2: Incoming Agent B edits files inside isolated worktree
    let (in_prior, in_cont, in_sys_prompt) = resolve_conflict_party_session(
        &state.store,
        &item.run_id,
        &in_conflict_key,
        &incoming_task.id,
        in_binding.provider,
        in_binding.transport,
    )
    .await;

    let transcript_msgs = state
        .store
        .list_discussion_messages(channel_id, None, Some(50))
        .await
        .unwrap_or_default();
    let seen_msg_ids: HashSet<&str> = in_prior
        .as_ref()
        .map(|s| s.seen_message_ids.iter().map(String::as_str).collect())
        .unwrap_or_default();
    let mut updated_in_msg_ids: Vec<String> = in_prior
        .as_ref()
        .map(|s| s.seen_message_ids.clone())
        .unwrap_or_default();
    let full_transcript = transcript_msgs
        .iter()
        .map(|m| format!("- [{}]: {}", m.sender_name, m.content))
        .collect::<Vec<_>>()
        .join("\n");
    let delta_transcript_lines: Vec<String> = transcript_msgs
        .iter()
        .filter(|m| !seen_msg_ids.contains(m.id.as_str()))
        .map(|m| {
            if !updated_in_msg_ids.iter().any(|id| id == &m.id) {
                updated_in_msg_ids.push(m.id.clone());
            }
            format!("- [{}]: {}", m.sender_name, m.content)
        })
        .collect();
    let effective_transcript = if in_prior.is_some() && round > 1 {
        if delta_transcript_lines.is_empty() {
            "(no new channel messages since prior round)".to_string()
        } else {
            delta_transcript_lines.join("\n")
        }
    } else {
        for m in &transcript_msgs {
            if !updated_in_msg_ids.iter().any(|id| id == &m.id) {
                updated_in_msg_ids.push(m.id.clone());
            }
        }
        full_transcript.clone()
    };

    let build_resolve_prompt = |transcript_body: &str| {
        format!(
            "You are Incoming Agent `{incoming_agent_id}` for task `{in_id}` ('{in_title}').\n\
             Your worktree `{wt_dir}` has an active merge from `{target}` with conflicts in: {files}.\n\
             Conflict Channel: `{channel_name}` (id `{channel_id}`)\n\
             {feedback_line}{guidance_line}\n\n\
             ## Joint Conflict Channel Transcript\n{transcript_body}\n\n\
             ## Instructions\n\
             1. Edit ONLY the conflicted files inside `{wt_dir}` to resolve every `<<<<<<<`, `=======`, and `>>>>>>>` marker while preserving BOTH parties' changes.\n\
             2. Do NOT run `git commit` or `git merge --abort` — Lokiro will verify markers, run counterparty sign-off, commit, and merge.\n\
             3. Summarize the exact resolution applied.",
            in_id = incoming_task.id,
            in_title = incoming_task.title,
            wt_dir = item.worktree.worktree_path.display(),
            target = item.target_branch,
            files = conflicted_paths.join(", "),
            feedback_line = prior_feedback
                .map(|f| format!("Prior Round Feedback: {f}\n"))
                .unwrap_or_default(),
            guidance_line = human_guidance
                .map(|g| format!("Human Guidance: {g}\n"))
                .unwrap_or_default(),
        )
    };
    let resolve_prompt = build_resolve_prompt(&effective_transcript);
    let resolve_fallback = format!("{in_sys_prompt}\n\n{}", build_resolve_prompt(&full_transcript));

    let in_step_id = format!("conflict-in-res-{}-r{round}", short_id(&incoming_task.id));
    let in_history = in_prior.as_ref().map(|s| s.turns.clone()).unwrap_or_default();
    let (in_outcome, in_out_cid) = match execute_conflict_turn(
        state,
        in_adapter,
        ws_id,
        workspace_root,
        &item.worktree.worktree_path,
        &item.run_id,
        &in_step_id,
        incoming_agent_id,
        incoming_task,
        in_binding.telemetry.adapter_model.clone(),
        in_binding.effort,
        resolve_prompt.clone(),
        Some(in_sys_prompt.clone()),
        in_cont,
        conflict_cache_key.clone(),
        in_history,
        Some(resolve_fallback),
    )
    .await
    {
        Ok(out) => out,
        Err(err) => {
            return Ok(ConflictRoundOutcome::RetryNeeded {
                reason: format!("Incoming agent conflict resolution turn failed: {err}"),
            });
        }
    };

    let in_summary = if in_outcome.summary.trim().is_empty() {
        format!("Incoming agent resolved conflicts in [{}].", conflicted_paths.join(", "))
    } else {
        in_outcome.summary
    };
    if let Some(cid) = in_out_cid {
        let mut turns = in_prior.as_ref().map(|s| s.turns.clone()).unwrap_or_default();
        append_session_turn_bounded(&mut turns, resolve_prompt, in_summary.clone());
        let mut sess = in_prior.unwrap_or(SharedConversationSession {
            conversation_id: cid.clone(),
            provider: in_binding.provider,
            transport: in_binding.transport,
            model: in_binding.telemetry.effective_model.clone(),
            turns: Vec::new(),
            frozen_system_prompt: Some(in_sys_prompt.clone()),
            prefix_sha256: Some(short_sha256(&in_sys_prompt)),
            seen_doc_versions: BTreeMap::new(),
            seen_message_ids: Vec::new(),
            seen_handoff_fingerprints: BTreeMap::new(),
            seen_supplement_count: 0,
            seen_task_ids: vec![incoming_task.id.clone()],
        });
        sess.conversation_id = cid;
        sess.turns = turns;
        sess.seen_message_ids = updated_in_msg_ids;
        sess.frozen_system_prompt = Some(in_sys_prompt);
        save_shared_session(&state.store, &item.run_id, &in_conflict_key, &sess).await;
    }
    post_conflict_channel_msg(
        &state.store,
        channel_id,
        incoming_agent_id,
        incoming_agent_id,
        SenderType::Agent,
        Some(&incoming_task.id),
        &in_summary,
    )
    .await;
    emit_conflict_party_event(
        &state.store,
        ws_id,
        &item.run_id,
        conflict_id,
        channel_id,
        Some(&incoming_task.id),
        Some(incoming_agent_id),
        "incoming",
        "resolution",
        round,
        &in_summary,
    )
    .await;

    let remaining = state
        .worktree_mgr
        .find_remaining_conflict_markers(&item.worktree.worktree_path, conflicted_paths)
        .await?;
    if !remaining.is_empty() {
        let reason = format!(
            "Conflict markers still present in [{}] after round {round}",
            remaining.join(", ")
        );
        post_conflict_channel_msg(
            &state.store,
            channel_id,
            "system",
            "Lokiro Merge Verifier",
            SenderType::System,
            None,
            &reason,
        )
        .await;
        return Ok(ConflictRoundOutcome::RetryNeeded { reason });
    }

    // Phase 3: Counterparty Agent A joint sign-off
    if let (Some(cp_task), Some(cp_agent)) = (counterparty_task, counterparty_agent_id) {
        let cp_binding_signoff =
            resolve_live_binding(state, ws_id, workspace_root, cp_task, run_override.as_ref()).await;
        if let Some(cp_adapter) = cp_binding_signoff.adapter {
            let (cp_prior, cp_cont, cp_sys_prompt) = resolve_conflict_party_session(
                &state.store,
                &item.run_id,
                &cp_conflict_key,
                &cp_task.id,
                cp_binding_signoff.provider,
                cp_binding_signoff.transport,
            )
            .await;
            let diff_text = state
                .worktree_mgr
                .capture_conflict_resolution_diff(
                    &item.worktree.worktree_path,
                    &item.target_branch,
                    conflicted_paths,
                )
                .await
                .unwrap_or_default();
            let signoff_prompt = format!(
                "You are Counterparty Agent `{cp_agent}` for task `{cp_id}` ('{cp_title}').\n\
                 Incoming Agent `{incoming_agent_id}` ('{in_title}') resolved the conflict in [{}].\n\
                 ## Proposed Resolution Diff against `{target}`\n```diff\n{diff_text}\n```\n\n\
                 ## Instructions\n\
                 Verify that task '{cp_title}' changes and invariants are preserved without regressions. Do NOT modify files.\n\
                 Respond with JSON: {{\"approved\": true, \"feedback\": \"...\"}} or {{\"approved\": false, \"feedback\": \"...\"}}.",
                conflicted_paths.join(", "),
                cp_id = cp_task.id,
                cp_title = cp_task.title,
                in_title = incoming_task.title,
                target = item.target_branch,
            );
            let step_id = format!("conflict-cp-sign-{}-r{round}", short_id(&cp_task.id));
            let cp_history = cp_prior.as_ref().map(|s| s.turns.clone()).unwrap_or_default();
            let cp_fallback = format!("{cp_sys_prompt}\n\n{signoff_prompt}");
            let (signoff_out, signoff_cid) = match execute_conflict_turn(
                state,
                cp_adapter,
                ws_id,
                workspace_root,
                workspace_root,
                &item.run_id,
                &step_id,
                cp_agent,
                cp_task,
                cp_binding_signoff.telemetry.adapter_model.clone(),
                cp_binding_signoff.effort,
                signoff_prompt.clone(),
                Some(cp_sys_prompt.clone()),
                cp_cont,
                conflict_cache_key,
                cp_history,
                Some(cp_fallback),
            )
            .await
            {
                Ok(out) => out,
                Err(err) => {
                    return Ok(ConflictRoundOutcome::RetryNeeded {
                        reason: format!("Counterparty sign-off turn failed: {err}"),
                    });
                }
            };

            if let Some(cid) = signoff_cid {
                let mut turns = cp_prior.as_ref().map(|s| s.turns.clone()).unwrap_or_default();
                append_session_turn_bounded(&mut turns, signoff_prompt, signoff_out.summary.clone());
                let mut sess = cp_prior.unwrap_or(SharedConversationSession {
                    conversation_id: cid.clone(),
                    provider: cp_binding_signoff.provider,
                    transport: cp_binding_signoff.transport,
                    model: cp_binding_signoff.telemetry.effective_model.clone(),
                    turns: Vec::new(),
                    frozen_system_prompt: Some(cp_sys_prompt.clone()),
                    prefix_sha256: Some(short_sha256(&cp_sys_prompt)),
                    seen_doc_versions: BTreeMap::new(),
                    seen_message_ids: Vec::new(),
                    seen_handoff_fingerprints: BTreeMap::new(),
                    seen_supplement_count: 0,
                    seen_task_ids: vec![cp_task.id.clone()],
                });
                sess.conversation_id = cid;
                sess.turns = turns;
                sess.frozen_system_prompt = Some(cp_sys_prompt);
                save_shared_session(&state.store, &item.run_id, &cp_conflict_key, &sess).await;
            }

            let (approved, feedback) = parse_conflict_signoff_verdict(&signoff_out.summary);
            post_conflict_channel_msg(
                &state.store,
                channel_id,
                cp_agent,
                cp_agent,
                SenderType::Agent,
                Some(&cp_task.id),
                &signoff_out.summary,
            )
            .await;
            emit_conflict_party_event(
                &state.store,
                ws_id,
                &item.run_id,
                conflict_id,
                channel_id,
                Some(&cp_task.id),
                Some(cp_agent),
                "counterparty",
                "signoff",
                round,
                &signoff_out.summary,
            )
            .await;

            if !approved {
                return Ok(ConflictRoundOutcome::RetryNeeded { reason: feedback });
            }
        }
    }

    Ok(ConflictRoundOutcome::ReadyToMerge {
        summary: format!(
            "Joint live resolution approved in round {round}: {in_summary}"
        ),
    })
}

async fn finalize_worktree_merge_or_resolve_conflict(
    state: &AppState,
    item: &PendingWorktreeMerge,
    incoming_agent_hint: Option<&str>,
    approval: Option<&ApprovalRequest>,
    human_guidance: Option<&str>,
) -> LokiroResult<MergeFinalization> {
    let guard_key = format!("{}:{}", item.run_id, item.task_id);
    {
        let mut guard = state.in_flight_conflicts.lock().await;
        if !guard.insert(guard_key.clone()) {
            return Err(LokiroError::Conflict(format!(
                "merge/conflict resolution already in flight for task '{}'",
                item.task_id
            )));
        }
    }

    let result = finalize_worktree_merge_inner(
        state,
        item,
        incoming_agent_hint,
        approval,
        human_guidance,
    )
    .await;

    state.in_flight_conflicts.lock().await.remove(&guard_key);
    result
}

async fn finalize_worktree_merge_inner(
    state: &AppState,
    item: &PendingWorktreeMerge,
    incoming_agent_hint: Option<&str>,
    approval: Option<&ApprovalRequest>,
    human_guidance: Option<&str>,
) -> LokiroResult<MergeFinalization> {
    let ws_id = if let Some(app) = approval {
        app.workspace_id.clone()
    } else {
        state.store.get_run(&item.run_id).await?.workspace_id
    };

    let incoming_agent_id = resolve_task_agent_id(
        &state.store,
        &ws_id,
        &item.run_id,
        &item.task_id,
        incoming_agent_hint,
    )
    .await
    .unwrap_or_else(|| format!("agent-{}", short_id(&item.task_id)));

    let existing_conflict = state
        .store
        .list_worktree_merge_conflicts(&ws_id, Some(&item.run_id))
        .await
        .unwrap_or_default()
        .into_iter()
        .find(|c| {
            c.incoming_task_id == item.task_id
                && c.status != WorktreeConflictStatus::Resolved
        });

    let initial_outcome = {
        let lock = state.repo_lock(item.worktree.repo_root.clone()).await;
        let _guard = lock.lock().await;
        state
            .worktree_mgr
            .merge_worktree_to_base_detailed(
                &item.worktree.repo_root,
                &item.worktree.branch,
                &item.target_branch,
            )
            .await?
    };

    let mut details = match initial_outcome {
        MergeWorktreeOutcome::Merged {
            merge_sha,
            merged_files,
            branch_head_sha,
        } => {
            let resolved_by = if let Some(ref existing) = existing_conflict {
                let summary = format!(
                    "Resolved and merged cleanly into '{}' on retry ({})",
                    item.target_branch, merge_sha
                );
                let _ = state
                    .store
                    .update_worktree_merge_conflict_status(
                        &existing.id,
                        WorktreeConflictStatus::Resolved,
                        None,
                        Some(&merge_sha),
                        Some(&summary),
                        None,
                    )
                    .await;
                let _ = state
                    .store
                    .append_audit_event(
                        &ws_id,
                        Some(&item.run_id),
                        Some(&item.task_id),
                        Some(&incoming_agent_id),
                        "worktree.merge_conflict_resolved",
                        "system",
                        json!({
                            "conflict_id": existing.id,
                            "conflict_channel_id": existing.conflict_channel_id,
                            "incoming_task_id": item.task_id,
                            "incoming_agent_id": incoming_agent_id,
                            "counterparty_task_id": existing.counterparty_task_id,
                            "counterparty_agent_id": existing.counterparty_agent_id,
                            "merge_sha": merge_sha,
                            "rounds_attempted": existing.rounds_attempted,
                            "summary": summary,
                        }),
                    )
                    .await;
                let mut parties = vec![incoming_agent_id.clone()];
                if let Some(ref cpa) = existing.counterparty_agent_id {
                    parties.push(cpa.clone());
                }
                Some(parties)
            } else {
                None
            };
            emit_merged_and_cleanup(
                state,
                &ws_id,
                item,
                &merge_sha,
                branch_head_sha.as_deref(),
                &incoming_agent_id,
                &merged_files,
                resolved_by.as_deref(),
            )
            .await?;
            return Ok(MergeFinalization::Merged { merge_sha });
        }
        MergeWorktreeOutcome::Conflict(d) => d,
    };

    // Repo lock is NOT held across conflict resolution or agent turns.

    let cp_info = identify_conflicting_counterparty(
        &state.store,
        &ws_id,
        &item.run_id,
        &item.task_id,
        &details,
    )
    .await;
    let cp_task_id = cp_info
        .as_ref()
        .map(|(tid, _, _)| tid.clone())
        .or_else(|| {
            existing_conflict
                .as_ref()
                .and_then(|c| c.counterparty_task_id.clone())
        });
    let cp_agent_id = cp_info
        .as_ref()
        .and_then(|(_, aid, _)| aid.clone())
        .or_else(|| {
            existing_conflict
                .as_ref()
                .and_then(|c| c.counterparty_agent_id.clone())
        });

    let channel_name = build_conflict_channel_name(&item.task_id, cp_task_id.as_deref());
    let mut participants = vec![item.task_id.clone()];
    if let Some(ref cid) = cp_task_id {
        participants.push(cid.clone());
    }
    let conflicted_paths: Vec<String> = details
        .conflicted_files
        .iter()
        .map(|f| f.path.clone())
        .collect();
    let conflict_channel = state
        .store
        .ensure_conflict_channel(
            &ws_id,
            &item.run_id,
            &channel_name,
            &format!(
                "Joint worktree merge conflict resolution for [{}]",
                conflicted_paths.join(", ")
            ),
            participants,
            40,
        )
        .await?;

    let now = Utc::now();
    let conflict_id = existing_conflict
        .as_ref()
        .map(|c| c.id.clone())
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let prior_rounds = existing_conflict
        .as_ref()
        .map(|c| c.rounds_attempted)
        .unwrap_or(0);

    state
        .store
        .upsert_worktree_merge_conflict(WorktreeMergeConflictRecord {
            id: conflict_id.clone(),
            workspace_id: ws_id.clone(),
            run_id: item.run_id.clone(),
            incoming_task_id: item.task_id.clone(),
            incoming_agent_id: Some(incoming_agent_id.clone()),
            counterparty_task_id: cp_task_id.clone(),
            counterparty_agent_id: cp_agent_id.clone(),
            branch: item.worktree.branch.clone(),
            target_branch: item.target_branch.clone(),
            worktree_path: item.worktree.worktree_path.to_string_lossy().to_string(),
            conflicted_files: conflicted_paths.clone(),
            conflict_channel_id: Some(conflict_channel.id.clone()),
            status: WorktreeConflictStatus::Resolving,
            rounds_attempted: prior_rounds,
            resolved_merge_sha: None,
            resolution_summary: None,
            last_error: None,
            created_at: existing_conflict
                .as_ref()
                .map(|c| c.created_at)
                .unwrap_or(now),
            updated_at: now,
            resolved_at: None,
        })
        .await?;

    let kickoff_msg = format!(
        "Worktree merge conflict detected merging `{}` into `{}`.\nIncoming: task `{}` (agent `{}`)\nCounterparty: task `{}` (agent `{}`)\nConflicted files: {}{}",
        item.worktree.branch,
        item.target_branch,
        item.task_id,
        incoming_agent_id,
        cp_task_id.as_deref().unwrap_or("external"),
        cp_agent_id.as_deref().unwrap_or("unknown"),
        conflicted_paths.join(", "),
        human_guidance
            .map(|g| format!("\nHuman Guidance: {g}"))
            .unwrap_or_default()
    );
    post_conflict_channel_msg(
        &state.store,
        &conflict_channel.id,
        "system",
        "Lokiro Merge Coordinator",
        SenderType::System,
        None,
        &kickoff_msg,
    )
    .await;

    let _ = state
        .store
        .append_audit_event(
            &ws_id,
            Some(&item.run_id),
            Some(&item.task_id),
            Some(&incoming_agent_id),
            "worktree.merge_conflict",
            "system",
            json!({
                "conflict_id": conflict_id,
                "conflict_channel_id": conflict_channel.id,
                "conflict_channel_name": conflict_channel.name,
                "branch": item.worktree.branch,
                "target_branch": item.target_branch,
                "incoming_task_id": item.task_id,
                "incoming_agent_id": incoming_agent_id,
                "counterparty_task_id": cp_task_id,
                "counterparty_agent_id": cp_agent_id,
                "conflicted_files": conflicted_paths,
            }),
        )
        .await;

    let incoming_task = state.store.get_task(&item.task_id).await?;
    let cp_task = if let Some(ref tid) = cp_task_id {
        state.store.get_task(tid).await.ok()
    } else {
        None
    };
    let dispatch_mode = run_dispatch_mode(&state.store, &item.run_id).await;

    let mut total_rounds = prior_rounds;
    let mut last_failure_reason = String::from("Joint conflict resolution did not complete");
    let mut prior_feedback: Option<String> = None;

    for round in 1..=MAX_CONFLICT_RESOLUTION_ROUNDS {
        total_rounds += 1;
        let current_paths: Vec<String> = details
            .conflicted_files
            .iter()
            .map(|f| f.path.clone())
            .collect();

        let unmerged_in_wt = {
            let lock = state.repo_lock(item.worktree.repo_root.clone()).await;
            let _guard = lock.lock().await;
            state
                .worktree_mgr
                .prepare_conflict_resolution_worktree(
                    &item.worktree.worktree_path,
                    &item.target_branch,
                )
                .await?
        };

        let round_outcome = if unmerged_in_wt.is_empty() {
            ConflictRoundOutcome::ReadyToMerge {
                summary: format!(
                    "Merged '{}' cleanly inside worktree during round {round}",
                    item.target_branch
                ),
            }
        } else if dispatch_mode == RunDispatchMode::Mock {
            match run_mock_joint_conflict_resolution(
                state,
                &ws_id,
                item,
                &conflict_id,
                &conflict_channel.id,
                &incoming_task,
                &incoming_agent_id,
                cp_task.as_ref(),
                cp_agent_id.as_deref(),
                &unmerged_in_wt,
                round,
                human_guidance,
            )
            .await
            {
                Ok(o) => o,
                Err(err) => ConflictRoundOutcome::Escalate {
                    reason: err.to_string(),
                },
            }
        } else {
            match run_live_joint_conflict_resolution(
                state,
                &ws_id,
                &item.worktree.repo_root,
                item,
                &conflict_id,
                &conflict_channel.id,
                &conflict_channel.name,
                &incoming_task,
                &incoming_agent_id,
                cp_task.as_ref(),
                cp_agent_id.as_deref(),
                &details,
                &unmerged_in_wt,
                round,
                human_guidance,
                prior_feedback.as_deref(),
            )
            .await
            {
                Ok(o) => o,
                Err(err) => ConflictRoundOutcome::Escalate {
                    reason: err.to_string(),
                },
            }
        };

        match round_outcome {
            ConflictRoundOutcome::ReadyToMerge { summary } => {
                let merge_attempt = {
                    let lock = state.repo_lock(item.worktree.repo_root.clone()).await;
                    let _guard = lock.lock().await;
                    let commit_msg = format!(
                        "lokiro({}): resolve merge conflict with {}",
                        short_id(&item.task_id),
                        cp_task_id.as_deref().map(short_id).unwrap_or_else(|| item.target_branch.clone())
                    );
                    state
                        .worktree_mgr
                        .commit_conflict_resolution(&item.worktree.worktree_path, &commit_msg)
                        .await?;
                    state
                        .worktree_mgr
                        .merge_worktree_to_base_detailed(
                            &item.worktree.repo_root,
                            &item.worktree.branch,
                            &item.target_branch,
                        )
                        .await?
                };

                match merge_attempt {
                    MergeWorktreeOutcome::Merged {
                        merge_sha,
                        merged_files,
                        branch_head_sha,
                    } => {
                        let _ = state
                            .store
                            .update_worktree_merge_conflict_status(
                                &conflict_id,
                                WorktreeConflictStatus::Resolved,
                                Some(total_rounds),
                                Some(&merge_sha),
                                Some(&summary),
                                None,
                            )
                            .await;
                        let _ = state
                            .store
                            .append_audit_event(
                                &ws_id,
                                Some(&item.run_id),
                                Some(&item.task_id),
                                Some(&incoming_agent_id),
                                "worktree.merge_conflict_resolved",
                                "system",
                                json!({
                                    "conflict_id": conflict_id,
                                    "conflict_channel_id": conflict_channel.id,
                                    "incoming_task_id": item.task_id,
                                    "incoming_agent_id": incoming_agent_id,
                                    "counterparty_task_id": cp_task_id,
                                    "counterparty_agent_id": cp_agent_id,
                                    "merge_sha": merge_sha,
                                    "rounds_attempted": total_rounds,
                                    "summary": summary,
                                }),
                            )
                            .await;

                        let mut resolved_by = vec![incoming_agent_id.clone()];
                        if let Some(ref cpa) = cp_agent_id {
                            resolved_by.push(cpa.clone());
                        }
                        emit_merged_and_cleanup(
                            state,
                            &ws_id,
                            item,
                            &merge_sha,
                            branch_head_sha.as_deref(),
                            &incoming_agent_id,
                            &merged_files,
                            Some(&resolved_by),
                        )
                        .await?;
                        return Ok(MergeFinalization::Merged { merge_sha });
                    }
                    MergeWorktreeOutcome::Conflict(next_details) => {
                        details = next_details;
                        last_failure_reason = format!(
                            "Target branch '{}' advanced while merging; re-resolving [{}]",
                            item.target_branch,
                            current_paths.join(", ")
                        );
                        prior_feedback = Some(last_failure_reason.clone());
                    }
                }
            }
            ConflictRoundOutcome::RetryNeeded { reason } => {
                let lock = state.repo_lock(item.worktree.repo_root.clone()).await;
                let _guard = lock.lock().await;
                let _ = state
                    .worktree_mgr
                    .abort_worktree_merge(&item.worktree.worktree_path)
                    .await;
                last_failure_reason = reason.clone();
                prior_feedback = Some(reason);
            }
            ConflictRoundOutcome::Escalate { reason } => {
                let lock = state.repo_lock(item.worktree.repo_root.clone()).await;
                let _guard = lock.lock().await;
                let _ = state
                    .worktree_mgr
                    .abort_worktree_merge(&item.worktree.worktree_path)
                    .await;
                last_failure_reason = reason;
                break;
            }
        }
    }

    // Escalate to HITL FileConflictOverride while preserving worktree & pending merge for retry.
    {
        let lock = state.repo_lock(item.worktree.repo_root.clone()).await;
        let _guard = lock.lock().await;
        let _ = state
            .worktree_mgr
            .abort_worktree_merge(&item.worktree.worktree_path)
            .await;
    }
    let _ = persist_pending_worktree_merge(&state.store, item).await;

    let _ = state
        .store
        .update_worktree_merge_conflict_status(
            &conflict_id,
            WorktreeConflictStatus::Escalated,
            Some(total_rounds),
            None,
            None,
            Some(&last_failure_reason),
        )
        .await;

    let escalated_paths: Vec<String> = details
        .conflicted_files
        .iter()
        .map(|f| f.path.clone())
        .collect();
    let app = state
        .store
        .create_approval(ApprovalRequest {
            id: Uuid::new_v4().to_string(),
            workspace_id: ws_id.clone(),
            run_id: Some(item.run_id.clone()),
            task_id: Some(item.task_id.clone()),
            agent_id: Some(incoming_agent_id.clone()),
            kind: ApprovalKind::FileConflictOverride,
            title: format!("Worktree Merge Conflict: {}", incoming_task.title),
            description: format!(
                "Joint two-agent conflict resolution could not auto-merge '{}' into '{}' ({last_failure_reason}). Inspect channel '{}' and approve/retry.",
                item.worktree.branch, item.target_branch, conflict_channel.name
            ),
            payload: json!({
                "conflict_id": conflict_id,
                "conflict_channel_id": conflict_channel.id,
                "conflict_channel_name": conflict_channel.name,
                "conflicted_files": escalated_paths,
                "incoming_task_id": item.task_id,
                "incoming_agent_id": incoming_agent_id,
                "counterparty_task_id": cp_task_id,
                "counterparty_agent_id": cp_agent_id,
                "worktree_path": item.worktree.worktree_path.to_string_lossy(),
                "branch": item.worktree.branch,
                "target_branch": item.target_branch,
                "error": last_failure_reason,
            }),
            status: ApprovalStatus::Pending,
            decided_by: None,
            decision_note: None,
            created_at: Utc::now(),
            decided_at: None,
        })
        .await?;

    let _ = state
        .store
        .append_audit_event(
            &ws_id,
            Some(&item.run_id),
            Some(&item.task_id),
            Some(&incoming_agent_id),
            "worktree.merge_conflict_escalated",
            "system",
            json!({
                "conflict_id": conflict_id,
                "approval_id": app.id,
                "conflict_channel_id": conflict_channel.id,
                "error": last_failure_reason,
            }),
        )
        .await;

    Ok(MergeFinalization::Escalated {
        conflict_id,
        approval_id: app.id,
    })
}

#[allow(clippy::too_many_arguments)]
async fn emit_merged_and_cleanup(
    state: &AppState,
    ws_id: &str,
    item: &PendingWorktreeMerge,
    merge_sha: &str,
    head_sha: Option<&str>,
    agent_id: &str,
    changed_files: &[String],
    conflict_resolved_by: Option<&[String]>,
) -> LokiroResult<()> {
    let mut payload = json!({
        "branch": item.worktree.branch,
        "target_branch": item.target_branch,
        "merge_sha": merge_sha,
        "head_sha": head_sha,
        "agent_id": agent_id,
        "changed_files": changed_files,
    });
    if let Some(parties) = conflict_resolved_by
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("conflict_resolved_by".to_string(), json!(parties));
    }

    let _ = state
        .store
        .append_audit_event(
            ws_id,
            Some(&item.run_id),
            Some(&item.task_id),
            Some(agent_id),
            "worktree.merged",
            "system",
            payload,
        )
        .await;

    {
        let lock = state.repo_lock(item.worktree.repo_root.clone()).await;
        let _guard = lock.lock().await;
        state
            .worktree_mgr
            .cleanup_worktree(
                &item.worktree.repo_root,
                &item.worktree.worktree_path,
                Some(&item.worktree.branch),
            )
            .await?;
    }

    let _ = state
        .store
        .append_audit_event(
            ws_id,
            Some(&item.run_id),
            Some(&item.task_id),
            Some(agent_id),
            "worktree.removed",
            "system",
            json!({
                "branch": item.worktree.branch,
                "worktree_path": item.worktree.worktree_path.to_string_lossy(),
            }),
        )
        .await;

    Ok(())
}

async fn retry_conflict_resolution(
    state: &AppState,
    conflict_id: &str,
    human_guidance: Option<&str>,
) -> LokiroResult<Option<MergeFinalization>> {
    let rec = state.store.get_worktree_merge_conflict(conflict_id).await?;
    if rec.status == WorktreeConflictStatus::Resolved {
        return Ok(None);
    }

    let ws = state.store.get_workspace(&rec.workspace_id).await?;
    let pending = take_pending_worktree_merge_item(&state.store, &rec.run_id, &rec.incoming_task_id)
        .await
        .unwrap_or_else(|| PendingWorktreeMerge {
            worktree: WorktreeInfo {
                repo_root: std::path::PathBuf::from(&ws.root_path),
                worktree_path: std::path::PathBuf::from(&rec.worktree_path),
                branch: rec.branch.clone(),
                base_ref: rec.target_branch.clone(),
            },
            target_branch: rec.target_branch.clone(),
            run_id: rec.run_id.clone(),
            task_id: rec.incoming_task_id.clone(),
        });

    let outcome = finalize_worktree_merge_or_resolve_conflict(
        state,
        &pending,
        rec.incoming_agent_id.as_deref(),
        None,
        human_guidance,
    )
    .await?;

    if matches!(outcome, MergeFinalization::Merged { .. }) {
        let _ = state.store.advance_run_waves(&rec.run_id).await;
        state.reconcile_workspace_leases(&rec.workspace_id).await;
        match run_dispatch_mode(&state.store, &rec.run_id).await {
            RunDispatchMode::Mock => {
                let _ = dispatch_mock_wave(state, &rec.run_id).await;
            }
            RunDispatchMode::Live => {
                let _ = dispatch_live_wave(state, &rec.run_id).await;
            }
            RunDispatchMode::None => {}
        }
    }

    Ok(Some(outcome))
}

async fn cleanup_worktree_only(
    state: &AppState,
    item: &PendingWorktreeMerge,
) -> LokiroResult<()> {
    let lock = state.repo_lock(item.worktree.repo_root.clone()).await;
    let _guard = lock.lock().await;

    state
        .worktree_mgr
        .cleanup_worktree(
            &item.worktree.repo_root,
            &item.worktree.worktree_path,
            Some(&item.worktree.branch),
        )
        .await?;

    let ws_id = state.store.get_run(&item.run_id).await?.workspace_id;
    let _ = state
        .store
        .append_audit_event(
            &ws_id,
            Some(&item.run_id),
            Some(&item.task_id),
            None,
            "worktree.removed",
            "system",
            json!({
                "branch": item.worktree.branch,
                "worktree_path": item.worktree.worktree_path.to_string_lossy(),
            }),
        )
        .await;

    Ok(())
}

fn read_git_head_fast(dir: &Path) -> Option<(bool, Option<String>)> {
    let git_dir = dir.join(".git");
    if !git_dir.is_dir() {
        return None;
    }
    let head_raw = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let trimmed = head_raw.trim();
    if let Some(ref_part) = trimmed.strip_prefix("ref:") {
        let ref_name = ref_part.trim();
        let branch = ref_name.strip_prefix("refs/heads/").map(ToString::to_string);
        let loose_ref = git_dir.join(ref_name);
        if loose_ref.is_file() {
            return Some((true, branch));
        }
        if let Ok(packed) = std::fs::read_to_string(git_dir.join("packed-refs")) {
            let found = packed.lines().any(|line| {
                let l = line.trim();
                !l.is_empty()
                    && !l.starts_with('#')
                    && !l.starts_with('^')
                    && l.split_whitespace().nth(1) == Some(ref_name)
            });
            if found {
                return Some((true, branch));
            }
        }
        return None;
    }
    if trimmed.len() >= 40 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some((true, None));
    }
    None
}

async fn is_git_repo_with_head(dir: &Path) -> bool {
    if !dir.join(".git").exists() {
        return false;
    }
    if let Some((has_head, _)) = read_git_head_fast(dir) {
        return has_head;
    }
    Command::new(resolve_git_binary())
        .args(["rev-parse", "--verify", "HEAD"])
        .current_dir(dir)
        .output()
        .await
        .map(|o| o.status.success())
        .unwrap_or(false)
}

async fn current_git_branch(dir: &Path) -> Option<String> {
    if let Ok(head_raw) = std::fs::read_to_string(dir.join(".git").join("HEAD"))
        && let Some(ref_part) = head_raw.trim().strip_prefix("ref:")
        && let Some(branch) = ref_part.trim().strip_prefix("refs/heads/")
        && !branch.is_empty()
    {
        return Some(branch.to_string());
    }
    let out = Command::new(resolve_git_binary())
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(dir)
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if name.is_empty() || name == "HEAD" {
        None
    } else {
        Some(name)
    }
}

// =============================================================================
// Live Compliant Runtime Auto-Dispatch (Antigravity ConversationService / Codex / API)
// =============================================================================

fn is_resumable_transport(t: AgentTransport) -> bool {
    matches!(
        t,
        AgentTransport::CodexExec
            | AgentTransport::CodexAppServer
            | AgentTransport::CodexApi
            | AgentTransport::GeminiApi
    )
}

fn is_single_prompt_batch_transport(t: AgentTransport) -> bool {
    matches!(
        t,
        AgentTransport::AntigravityConversation | AgentTransport::AntigravityCli
    )
}

fn shared_conversation_enabled(task: &TaskNode) -> bool {
    task.metadata
        .get("shared_conversation")
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

async fn dispatch_live_wave(state: &AppState, run_id: &str) -> LokiroResult<()> {
    let run = state.store.get_run(run_id).await?;
    if run.status != lokiro_core::RunStatus::Running {
        return Ok(());
    }

    let workspace = state.store.get_workspace(&run.workspace_id).await?;
    let workspace_root = Path::new(&workspace.root_path);
    let steps = state.store.list_run_steps(run_id).await?;
    let decomposing_tasks_for_run = state
        .store
        .get_active_decomposing_task_ids(run_id)
        .await
        .unwrap_or_default();

    let ready_steps: Vec<_> = steps
        .into_iter()
        .filter(|s| {
            s.wave_index == run.current_wave
                && s.status == TaskStatus::Ready
                && !decomposing_tasks_for_run.contains(&s.task_id)
        })
        .collect();

    if ready_steps.is_empty() {
        return Ok(());
    }

    let run_override = run_model_override(&state.store, run_id).await;

    struct Candidate {
        step: lokiro_core::RunStep,
        task: TaskNode,
        binding: ResolvedLiveBinding,
    }

    let mut candidates = Vec::new();
    for step in ready_steps {
        let key = (run_id.to_string(), step.task_id.clone());
        if state.in_flight_steps.lock().await.contains(&key) {
            continue;
        }
        let Ok(task) = state.store.get_task(&step.task_id).await else {
            continue;
        };
        let binding = resolve_live_binding(
            state,
            &workspace.id,
            workspace_root,
            &task,
            run_override.as_ref(),
        )
        .await;
        candidates.push(Candidate {
            step,
            task,
            binding,
        });
    }

    #[derive(Hash, PartialEq, Eq, Clone)]
    struct SiblingGroupKey {
        parent_id: String,
        provider: AgentProvider,
        transport: AgentTransport,
        model: Option<String>,
        effort: Option<ReasoningEffort>,
    }

    let mut batch_groups: HashMap<SiblingGroupKey, Vec<Candidate>> = HashMap::new();
    let mut resumable_groups: HashMap<SiblingGroupKey, Vec<Candidate>> = HashMap::new();
    let mut individuals: Vec<Candidate> = Vec::new();

    for c in candidates {
        if c.binding.adapter.is_some()
            && c.task.created_by_type == TaskAuthorType::Agent
            && shared_conversation_enabled(&c.task)
            && let Some(ref pid) = c.task.parent_task_id
        {
            let gkey = SiblingGroupKey {
                parent_id: pid.clone(),
                provider: c.binding.provider,
                transport: c.binding.transport,
                model: c.binding.model.clone(),
                effort: c.binding.effort,
            };
            if is_single_prompt_batch_transport(c.binding.transport) {
                batch_groups.entry(gkey).or_default().push(c);
                continue;
            }
            let serial_resume = c
                .task
                .metadata
                .get("shared_conversation_mode")
                .and_then(Value::as_str)
                .is_some_and(|m| m == "serial_resume");
            if is_resumable_transport(c.binding.transport) && serial_resume {
                resumable_groups.entry(gkey).or_default().push(c);
                continue;
            }
        }
        individuals.push(c);
    }

    // Move singleton single-prompt groups to individuals; keep >=2 sibling batches together.
    let mut active_batch_groups = Vec::new();
    for (gkey, mut items) in batch_groups {
        if items.len() >= 2 {
            items.sort_by(|a, b| {
                a.step
                    .lane_index
                    .cmp(&b.step.lane_index)
                    .then_with(|| a.task.id.cmp(&b.task.id))
            });
            active_batch_groups.push((gkey, items));
        } else if let Some(single) = items.pop() {
            individuals.push(single);
        }
    }

    // 1. Dispatch single-prompt shared sibling batches (AntigravityConversation / AntigravityCli)
    for (gkey, items) in active_batch_groups {
        let mut claimed_items = Vec::new();
        {
            let mut in_flight = state.in_flight_steps.lock().await;
            for item in items {
                let key = (run_id.to_string(), item.step.task_id.clone());
                if in_flight.insert(key) {
                    claimed_items.push(item);
                }
            }
        }
        if claimed_items.is_empty() {
            continue;
        }
        if claimed_items.len() == 1 {
            let single = claimed_items.pop().unwrap();
            state
                .in_flight_steps
                .lock()
                .await
                .remove(&(run_id.to_string(), single.step.task_id.clone()));
            individuals.push(single);
            continue;
        }

        let state_c = state.clone();
        let workspace_c = workspace.clone();
        let plan_c = run.compiled_plan.clone();
        let run_id_c = run_id.to_string();
        let parent_id_c = gkey.parent_id;
        let first_binding = claimed_items.remove(0);
        let binding = first_binding.binding;
        let mut steps_and_tasks = Vec::with_capacity(claimed_items.len() + 1);
        steps_and_tasks.push((first_binding.step, first_binding.task));
        for item in claimed_items {
            steps_and_tasks.push((item.step, item.task));
        }
        let keys: Vec<(String, String)> = steps_and_tasks
            .iter()
            .map(|(s, _)| (run_id_c.clone(), s.task_id.clone()))
            .collect();

        tokio::spawn(async move {
            let res = execute_live_shared_group(
                &state_c,
                &workspace_c.id,
                Path::new(&workspace_c.root_path),
                &run_id_c,
                &plan_c,
                &parent_id_c,
                &steps_and_tasks,
                binding,
            )
            .await;

            {
                let mut in_flight = state_c.in_flight_steps.lock().await;
                for k in &keys {
                    in_flight.remove(k);
                }
            }

            if let Err(err) = res {
                tracing::warn!(
                    run_id = %run_id_c,
                    parent_task_id = %parent_id_c,
                    error = %err,
                    "shared sibling conversation execution failed"
                );
                for (step, _) in &steps_and_tasks {
                    let fallback_agent = format!(
                        "live-{}-{}",
                        short_id(&run_id_c),
                        short_id(&step.task_id)
                    );
                    handle_worker_step_error(
                        &state_c,
                        &workspace_c.id,
                        &run_id_c,
                        &step.task_id,
                        &fallback_agent,
                        &err,
                    )
                    .await;
                }
            }
        });
    }

    // 2. Dispatch multi-turn resumable sibling groups sequentially per parent lane (parallel across parents)
    for (gkey, mut items) in resumable_groups {
        items.sort_by(|a, b| {
            a.step
                .lane_index
                .cmp(&b.step.lane_index)
                .then_with(|| a.task.id.cmp(&b.task.id))
        });
        let mut claimed_items = Vec::new();
        {
            let mut in_flight = state.in_flight_steps.lock().await;
            for item in items {
                let key = (run_id.to_string(), item.step.task_id.clone());
                if in_flight.insert(key) {
                    claimed_items.push(item);
                }
            }
        }
        if claimed_items.is_empty() {
            continue;
        }

        let state_c = state.clone();
        let workspace_c = workspace.clone();
        let plan_c = run.compiled_plan.clone();
        let run_id_c = run_id.to_string();
        let parent_id_c = gkey.parent_id;
        let step_items: Vec<(lokiro_core::RunStep, TaskNode)> = claimed_items
            .into_iter()
            .map(|c| (c.step, c.task))
            .collect();
        let keys: Vec<(String, String)> = step_items
            .iter()
            .map(|(s, _)| (run_id_c.clone(), s.task_id.clone()))
            .collect();

        tokio::spawn(async move {
            let lock = state_c
                .parent_session_lock(run_id_c.clone(), parent_id_c.clone())
                .await;
            let _guard = lock.lock().await;

            for (step, _) in &step_items {
                let res = execute_live_step_with_session(
                    &state_c,
                    &workspace_c.id,
                    Path::new(&workspace_c.root_path),
                    &run_id_c,
                    &plan_c,
                    &step.id,
                    &step.task_id,
                    step.lane_index,
                    Some(&parent_id_c),
                )
                .await;

                let key = (run_id_c.clone(), step.task_id.clone());
                state_c.in_flight_steps.lock().await.remove(&key);

                if let Err(err) = res {
                    tracing::warn!(
                        run_id = %run_id_c,
                        task_id = %step.task_id,
                        error = %err,
                        "resumable sibling step execution failed"
                    );
                    let fallback_agent = format!(
                        "live-{}-{}",
                        short_id(&run_id_c),
                        short_id(&step.task_id)
                    );
                    handle_worker_step_error(
                        &state_c,
                        &workspace_c.id,
                        &run_id_c,
                        &step.task_id,
                        &fallback_agent,
                        &err,
                    )
                    .await;
                }
            }

            let mut in_flight = state_c.in_flight_steps.lock().await;
            for k in &keys {
                in_flight.remove(k);
            }
        });
    }

    // 3. Dispatch remaining individual steps (singletons, parent roll-ups, MCP pull tasks)
    for item in individuals {
        let key = (run_id.to_string(), item.step.task_id.clone());
        {
            let mut in_flight = state.in_flight_steps.lock().await;
            if !in_flight.insert(key.clone()) {
                continue;
            }
        }

        let state_cloned = state.clone();
        let workspace_cloned = workspace.clone();
        let plan_cloned = run.compiled_plan.clone();
        let run_id_owned = run_id.to_string();
        let step = item.step;

        tokio::spawn(async move {
            let res = execute_live_step_with_session(
                &state_cloned,
                &workspace_cloned.id,
                Path::new(&workspace_cloned.root_path),
                &run_id_owned,
                &plan_cloned,
                &step.id,
                &step.task_id,
                step.lane_index,
                None,
            )
            .await;

            state_cloned.in_flight_steps.lock().await.remove(&key);

            if let Err(err) = res {
                tracing::warn!(
                    run_id = %run_id_owned,
                    task_id = %step.task_id,
                    error = %err,
                    "live runtime step execution failed"
                );
                let fallback_agent = format!(
                    "live-{}-{}",
                    short_id(&run_id_owned),
                    short_id(&step.task_id)
                );
                handle_worker_step_error(
                    &state_cloned,
                    &workspace_cloned.id,
                    &run_id_owned,
                    &step.task_id,
                    &fallback_agent,
                    &err,
                )
                .await;
            }
        });
    }

    Ok(())
}

/// Normalized configured, requested, and resolved/effective model telemetry for an agent run.
#[derive(Debug, Clone)]
struct ModelTelemetrySpec {
    adapter_model: Option<String>,
    configured_model: Option<String>,
    requested_model: Option<String>,
    effective_model: Option<String>,
    fallback_tier: Option<String>,
    resolved_model: Option<String>,
    fallback_used: bool,
    effort: Option<ReasoningEffort>,
}

fn clean_non_empty_str(val: Option<&str>) -> Option<String> {
    val.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

impl ModelTelemetrySpec {
    fn apply_conversation_state(&mut self, event_model: Option<&str>) {
        let Some(cleaned) = clean_non_empty_str(event_model) else {
            return;
        };
        self.effective_model = Some(cleaned.clone());
        if self.fallback_tier.as_deref() == Some(cleaned.as_str())
            && self.requested_model.as_deref() != Some(cleaned.as_str())
        {
            self.fallback_used = true;
        } else if self.requested_model.as_deref() != Some(cleaned.as_str()) {
            self.resolved_model = Some(cleaned);
        }
    }

    fn merge_raw_output(&mut self, raw: Option<&Value>, usage: Option<&LlmUsageStats>) {
        if let Some(v) = raw {
            if let Some(s) = clean_non_empty_str(v.get("configured_model").and_then(Value::as_str)) {
                self.configured_model = Some(s);
            }
            if let Some(s) = clean_non_empty_str(v.get("requested_model").and_then(Value::as_str)) {
                self.requested_model = Some(s);
            }
            if let Some(s) = clean_non_empty_str(v.get("fallback_tier").and_then(Value::as_str)) {
                self.fallback_tier = Some(s);
            }
            if let Some(s) = clean_non_empty_str(v.get("resolved_model").and_then(Value::as_str)) {
                self.resolved_model = Some(s);
            }
            if let Some(b) = v.get("fallback_used").and_then(Value::as_bool) {
                self.fallback_used = b;
            }
            if let Some(s) = clean_non_empty_str(
                v.get("effective_model")
                    .or_else(|| v.get("resolved_model"))
                    .or_else(|| v.get("model"))
                    .and_then(Value::as_str),
            ) {
                self.effective_model = Some(s);
            }
        }
        if let Some(u) = usage
            && let Some(s) = clean_non_empty_str(u.model.as_deref())
            && self.effective_model.as_deref() != Some(s.as_str())
        {
            self.effective_model = Some(s);
        }
    }

    fn write_to_json_object(&self, obj: &mut serde_json::Map<String, Value>, conv_id: Option<&str>) {
        obj.insert("model".to_string(), json!(self.effective_model));
        obj.insert("configured_model".to_string(), json!(self.configured_model));
        obj.insert("requested_model".to_string(), json!(self.requested_model));
        obj.insert("effective_model".to_string(), json!(self.effective_model));
        obj.insert("fallback_used".to_string(), json!(self.fallback_used));
        if let Some(ref resolved) = self.resolved_model {
            obj.insert("resolved_model".to_string(), json!(resolved));
        }
        if let Some(ref tier) = self.fallback_tier {
            obj.insert("fallback_tier".to_string(), json!(tier));
        }
        if let Some(eff) = self.effort {
            obj.insert("effort".to_string(), json!(eff.as_str()));
        }
        if let Some(cid) = clean_non_empty_str(conv_id) {
            obj.insert("conversation_id".to_string(), json!(cid));
        }
    }
}

/// Resolves configured model/effort into adapter input and initial requested/effective telemetry.
fn resolve_model_telemetry(
    provider: AgentProvider,
    transport: AgentTransport,
    raw_model: Option<String>,
    raw_effort: Option<ReasoningEffort>,
) -> ModelTelemetrySpec {
    let configured_model = clean_non_empty_str(raw_model.as_deref());

    match provider {
        AgentProvider::Antigravity => {
            let resolution = AntigravityConversationAdapter::resolve_model_with_effort(
                configured_model.as_deref(),
                raw_effort,
            );
            let requested_model = match transport {
                AgentTransport::AntigravityCli => configured_model
                    .clone()
                    .or_else(|| Some(resolution.request_model.clone())),
                _ => Some(resolution.request_model.clone()),
            };
            ModelTelemetrySpec {
                adapter_model: resolution.configured_model.clone(),
                configured_model: resolution.configured_model,
                requested_model: requested_model.clone(),
                effective_model: requested_model,
                fallback_tier: Some(resolution.fallback_tier.as_str().to_string()),
                resolved_model: None,
                fallback_used: false,
                effort: Some(raw_effort.unwrap_or(resolution.effective_effort)),
            }
        }
        AgentProvider::Codex => {
            let requested = configured_model.clone().or_else(|| {
                (transport == AgentTransport::CodexApi)
                    .then(|| DEFAULT_CODEX_API_MODEL.to_string())
            });
            ModelTelemetrySpec {
                adapter_model: configured_model.clone(),
                configured_model,
                requested_model: requested.clone(),
                effective_model: requested,
                fallback_tier: None,
                resolved_model: None,
                fallback_used: false,
                effort: raw_effort,
            }
        }
        AgentProvider::Gemini => {
            let requested = configured_model
                .clone()
                .or_else(|| Some(DEFAULT_GEMINI_MODEL.to_string()));
            let fallback_tier = requested
                .as_deref()
                .and_then(find_antigravity_model_preset)
                .map(|p| p.tier.as_str().to_string());
            ModelTelemetrySpec {
                adapter_model: configured_model.clone(),
                configured_model,
                requested_model: requested.clone(),
                effective_model: requested,
                fallback_tier,
                resolved_model: None,
                fallback_used: false,
                effort: raw_effort,
            }
        }
        AgentProvider::Mock | AgentProvider::Claude | AgentProvider::Custom => ModelTelemetrySpec {
            adapter_model: configured_model.clone(),
            configured_model: configured_model.clone(),
            requested_model: configured_model.clone(),
            effective_model: configured_model,
            fallback_tier: None,
            resolved_model: None,
            fallback_used: false,
            effort: raw_effort,
        },
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AgentSyncSignature {
    effective_model: Option<String>,
    resolved_model: Option<String>,
    fallback_used: bool,
    conversation_id: Option<String>,
}

#[derive(Debug, Clone)]
struct RuntimeTelemetryState {
    telemetry: ModelTelemetrySpec,
    conversation_id: Option<String>,
    last_synced_signature: Option<AgentSyncSignature>,
}

impl RuntimeTelemetryState {
    fn new(telemetry: ModelTelemetrySpec) -> Self {
        let initial_sig = AgentSyncSignature {
            effective_model: telemetry.effective_model.clone(),
            resolved_model: telemetry.resolved_model.clone(),
            fallback_used: telemetry.fallback_used,
            conversation_id: None,
        };
        Self {
            telemetry,
            conversation_id: None,
            last_synced_signature: Some(initial_sig),
        }
    }

    fn current_signature(&self) -> AgentSyncSignature {
        AgentSyncSignature {
            effective_model: self.telemetry.effective_model.clone(),
            resolved_model: self.telemetry.resolved_model.clone(),
            fallback_used: self.telemetry.fallback_used,
            conversation_id: self.conversation_id.clone(),
        }
    }

    fn mark_sync_needed(&mut self) -> Option<(ModelTelemetrySpec, Option<String>)> {
        let sig = self.current_signature();
        if self.last_synced_signature.as_ref() == Some(&sig) {
            None
        } else {
            self.last_synced_signature = Some(sig);
            Some((self.telemetry.clone(), self.conversation_id.clone()))
        }
    }

    fn merge_outcome(&mut self, outcome: &lokiro_runtime::ExecutionOutcome) {
        if let Some(cid) = clean_non_empty_str(
            outcome
                .raw_output
                .as_ref()
                .and_then(|v| v.get("conversation_id"))
                .and_then(Value::as_str),
        ) {
            self.conversation_id = Some(cid);
        }
        self.telemetry
            .merge_raw_output(outcome.raw_output.as_ref(), outcome.usage.as_ref());
    }
}

#[derive(Clone)]
struct TelemetryRelayContext {
    transport: AgentTransport,
    shared: Arc<tokio::sync::Mutex<RuntimeTelemetryState>>,
    sync_agent_metadata: bool,
    job_ids: Vec<String>,
}

/// Persists updated model telemetry onto an existing `AgentInfo.metadata` without clobbering status.
async fn sync_agent_model_telemetry(
    store: &lokiro_store::Store,
    agent_id: &str,
    telemetry: &ModelTelemetrySpec,
    conversation_id: Option<&str>,
) {
    let Ok(mut agent) = store.get_agent(agent_id).await else {
        return;
    };
    if !agent.metadata.is_object() {
        agent.metadata = json!({});
    }
    if let Some(obj) = agent.metadata.as_object_mut() {
        telemetry.write_to_json_object(obj, conversation_id);
    }
    agent.last_heartbeat_at = Utc::now();
    let _ = store.register_agent(agent).await;
}

fn copy_telemetry_keys_from_map(
    target: &mut serde_json::Map<String, Value>,
    source: &serde_json::Map<String, Value>,
) {
    for key in [
        "model",
        "configured_model",
        "requested_model",
        "effective_model",
        "resolved_model",
        "fallback_tier",
        "fallback_used",
        "effort",
        "conversation_id",
        "provider",
        "transport",
    ] {
        if !target.contains_key(key)
            && let Some(val) = source.get(key)
        {
            target.insert(key.to_string(), val.clone());
        }
    }
}

fn backfill_model_aliases(target: &mut serde_json::Map<String, Value>) {
    if let Some(model_val) = target.get("model").cloned().filter(|v| !v.is_null()) {
        if !target.contains_key("effective_model") {
            target.insert("effective_model".to_string(), model_val.clone());
        }
        if !target.contains_key("requested_model") {
            target.insert("requested_model".to_string(), model_val);
        }
    }
}

fn apply_agent_telemetry_to_payload(payload: &mut Value, agent: &AgentInfo) {
    let Some(target) = payload.as_object_mut() else {
        return;
    };
    if !target.contains_key("provider") {
        target.insert("provider".to_string(), json!(agent.provider));
    }
    if !target.contains_key("transport") {
        target.insert("transport".to_string(), json!(agent.transport));
    }
    if let Some(meta) = agent.metadata.as_object() {
        copy_telemetry_keys_from_map(target, meta);
    }
    backfill_model_aliases(target);
}

/// Enriches `task.handoff` and `run.step_completed` audit events with requested/effective model
/// telemetry recorded on `AgentInfo.metadata` or prior execution events without duplicating rows.
pub(crate) async fn enrich_audit_events(
    store: &lokiro_store::Store,
    workspace_id: &str,
    events: &mut [AuditEvent],
) {
    let needs_enrichment = events
        .iter()
        .any(|ev| matches!(ev.event_type.as_str(), "task.handoff" | "run.step_completed"));
    if !needs_enrichment {
        return;
    }

    let agent_map: HashMap<String, AgentInfo> = store
        .list_agents(workspace_id)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|a| (a.id.clone(), a))
        .collect();

    let mut fallback_by_key: HashMap<(Option<String>, Option<String>), serde_json::Map<String, Value>> =
        HashMap::new();
    for ev in events.iter() {
        if matches!(
            ev.event_type.as_str(),
            "orchestrator.step_dispatched" | "task.conversation_state"
        ) && let Some(src) = ev.payload.as_object()
        {
            let entry = fallback_by_key
                .entry((ev.task_id.clone(), ev.agent_id.clone()))
                .or_default();
            for (k, v) in src {
                if matches!(
                    k.as_str(),
                    "model"
                        | "configured_model"
                        | "requested_model"
                        | "effective_model"
                        | "resolved_model"
                        | "fallback_tier"
                        | "fallback_used"
                        | "effort"
                        | "conversation_id"
                        | "provider"
                        | "transport"
                ) {
                    entry.insert(k.clone(), v.clone());
                }
            }
        }
    }

    for ev in events.iter_mut() {
        if !matches!(ev.event_type.as_str(), "task.handoff" | "run.step_completed") {
            continue;
        }
        if let Some(ref aid) = ev.agent_id
            && let Some(agent) = agent_map.get(aid)
        {
            apply_agent_telemetry_to_payload(&mut ev.payload, agent);
        }
        if let Some(src) = fallback_by_key.get(&(ev.task_id.clone(), ev.agent_id.clone()))
            && let Some(target) = ev.payload.as_object_mut()
        {
            copy_telemetry_keys_from_map(target, src);
            backfill_model_aliases(target);
        }
    }
}

/// Enriches a single streaming `task.handoff` or `run.step_completed` audit event from stored
/// `AgentInfo.metadata` before WebSocket delivery.
pub(crate) async fn enrich_audit_event(store: &lokiro_store::Store, event: &mut AuditEvent) {
    if !matches!(
        event.event_type.as_str(),
        "task.handoff" | "run.step_completed"
    ) {
        return;
    }
    if let Some(ref aid) = event.agent_id
        && let Ok(agent) = store.get_agent(aid).await
    {
        apply_agent_telemetry_to_payload(&mut event.payload, &agent);
    }
}

struct ResolvedLiveBinding {
    provider: AgentProvider,
    transport: AgentTransport,
    model: Option<String>,
    effort: Option<ReasoningEffort>,
    telemetry: ModelTelemetrySpec,
    adapter: Option<Box<dyn RuntimeAdapter>>,
    fallback_reason: Option<String>,
}

async fn resolve_live_binding(
    state: &AppState,
    workspace_id: &str,
    workspace_root: &Path,
    task: &TaskNode,
    override_cfg: Option<&OrchestratorModelOverride>,
) -> ResolvedLiveBinding {
    let profile = if let Some(pid) = task
        .metadata
        .get("connector_profile_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        state.store.get_connector_profile(pid).await.ok()
    } else {
        None
    };

    let profiles = state
        .store
        .list_connector_profiles(workspace_id)
        .await
        .unwrap_or_default();

    let agy_conv_override = state
        .antigravity_conversation_override
        .read()
        .await
        .clone();
    let agy_conv_env = AntigravityConversationAdapter::from_env();
    let agy_conv = agy_conv_override.or(agy_conv_env);

    let override_provider = override_cfg.and_then(|o| o.provider);
    let mut provider = task
        .preferred_provider
        .or_else(|| profile.as_ref().map(|p| p.provider))
        .or(override_provider)
        .unwrap_or_else(|| {
            if agy_conv.is_some() || AntigravityCliAdapter::default().is_available() {
                AgentProvider::Antigravity
            } else if find_binary_in_path("codex").is_some() {
                AgentProvider::Codex
            } else {
                AgentProvider::Antigravity
            }
        });

    let matching_profile = profile.or_else(|| {
        profiles
            .into_iter()
            .find(|p| p.enabled && p.provider == provider)
    });

    if task.preferred_provider.is_none()
        && override_provider.is_none()
        && let Some(ref mp) = matching_profile
    {
        provider = mp.provider;
    }

    let override_model = clean_non_empty_str(override_cfg.and_then(|o| o.model.as_deref()));
    let raw_model = clean_non_empty_str(task.metadata.get("model").and_then(Value::as_str))
        .or(override_model)
        .or_else(|| matching_profile.as_ref().and_then(|p| p.model.clone()));

    let override_effort = override_cfg.and_then(|o| o.effort);
    let raw_effort = task
        .metadata
        .get("effort")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<ReasoningEffort>().ok())
        .or(override_effort)
        .or_else(|| matching_profile.as_ref().and_then(|p| p.effort));

    let hint_transport = task
        .metadata
        .get("runtime_hint")
        .and_then(Value::as_str)
        .and_then(|s| s.trim().parse::<AgentTransport>().ok());

    let preferred_transport = hint_transport.or_else(|| matching_profile.as_ref().map(|p| p.transport));

    let (transport, adapter, fallback_reason): (
        AgentTransport,
        Option<Box<dyn RuntimeAdapter>>,
        Option<String>,
    ) = match provider {
        AgentProvider::Antigravity => {
            let _ = AntigravityConnector::write_mcp_config(workspace_root, state.http_port).await;
            if preferred_transport == Some(AgentTransport::AntigravityCli)
                && AntigravityCliAdapter::default().is_available()
            {
                (
                    AgentTransport::AntigravityCli,
                    Some(Box::new(AntigravityCliAdapter::default())),
                    None,
                )
            } else if let Some(conv_adapter) = agy_conv {
                (
                    AgentTransport::AntigravityConversation,
                    Some(Box::new(conv_adapter)),
                    None,
                )
            } else if AntigravityCliAdapter::default().is_available() {
                (
                    AgentTransport::AntigravityCli,
                    Some(Box::new(AntigravityCliAdapter::default())),
                    None,
                )
            } else {
                (
                    AgentTransport::McpStreamableHttp,
                    None,
                    Some(
                        "Neither official Antigravity ConversationService env (ANTIGRAVITY_LS_ADDRESS/ANTIGRAVITY_CSRF_TOKEN) nor `agy` CLI is available; task remains Ready for manual MCP pull."
                            .to_string(),
                    ),
                )
            }
        }
        AgentProvider::Codex => {
            if preferred_transport == Some(AgentTransport::CodexApi) {
                let mut codex_api = CodexApiAdapter::new();
                if let Some(ep) = matching_profile
                    .as_ref()
                    .and_then(|p| p.extra_config.get("endpoint_url"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    codex_api = codex_api.with_endpoint(ep);
                }
                (
                    AgentTransport::CodexApi,
                    Some(Box::new(codex_api)),
                    None,
                )
            } else if find_binary_in_path("codex").is_some() {
                if preferred_transport == Some(AgentTransport::CodexAppServer) {
                    (
                        AgentTransport::CodexAppServer,
                        Some(Box::new(CodexAppServerAdapter::default())),
                        None,
                    )
                } else {
                    (
                        AgentTransport::CodexExec,
                        Some(Box::new(CodexExecAdapter::default())),
                        None,
                    )
                }
            } else {
                (
                    AgentTransport::McpStreamableHttp,
                    None,
                    Some(
                        "`codex` binary not found on PATH; task remains Ready for MCP client pull."
                            .to_string(),
                    ),
                )
            }
        }
        AgentProvider::Gemini => {
            let mut gemini_api = GeminiApiAdapter::new();
            if let Some(base) = matching_profile
                .as_ref()
                .and_then(|p| p.extra_config.get("base_url"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                gemini_api = gemini_api.with_base_url(base);
            }
            (
                AgentTransport::GeminiApi,
                Some(Box::new(gemini_api)),
                None,
            )
        }
        AgentProvider::Mock => (
            AgentTransport::InProcess,
            Some(Box::new(MockAgentAdapter::default())),
            None,
        ),
        AgentProvider::Claude | AgentProvider::Custom => (
            AgentTransport::McpStreamableHttp,
            None,
            Some(format!(
                "Provider {:?} uses MCP Pull mode; connect your client to http://127.0.0.1:{}/mcp and call task_claim_next.",
                provider, state.http_port
            )),
        ),
    };

    let telemetry = resolve_model_telemetry(provider, transport, raw_model, raw_effort);
    ResolvedLiveBinding {
        provider,
        transport,
        model: telemetry.effective_model.clone(),
        effort: telemetry.effort,
        telemetry,
        adapter,
        fallback_reason,
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_adapter_event_relay(
    store: lokiro_store::Store,
    workspace_id: String,
    run_id: Option<String>,
    task_id: String,
    agent_id: String,
    phase: &'static str,
    telemetry_ctx: TelemetryRelayContext,
    inherited_from_parent: bool,
    mut events_rx: mpsc::Receiver<AdapterEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let actor = format!("agent:{agent_id}");
        while let Some(evt) = events_rx.recv().await {
            match evt {
                AdapterEvent::Progress {
                    percent, message, ..
                } => {
                    let _ = store
                        .report_task_progress(
                            &workspace_id,
                            run_id.as_deref(),
                            &task_id,
                            &agent_id,
                            percent,
                            &message,
                        )
                        .await;
                }
                AdapterEvent::ConversationState {
                    conversation_id,
                    provider,
                    model,
                    run_state,
                    summary,
                    ..
                } => {
                    let (snapshot, sync_payload) = {
                        let mut guard = telemetry_ctx.shared.lock().await;
                        guard.conversation_id = Some(conversation_id.clone());
                        guard.telemetry.apply_conversation_state(model.as_deref());
                        let sync = if telemetry_ctx.sync_agent_metadata {
                            guard.mark_sync_needed()
                        } else {
                            None
                        };
                        (guard.telemetry.clone(), sync)
                    };
                    if let Some((sync_tel, sync_cid)) = sync_payload {
                        sync_agent_model_telemetry(
                            &store,
                            &agent_id,
                            &sync_tel,
                            sync_cid.as_deref(),
                        )
                        .await;
                    }
                    for jid in &telemetry_ctx.job_ids {
                        let _ = store
                            .update_runtime_job_conversation(
                                jid,
                                &conversation_id,
                                snapshot.effective_model.as_deref(),
                            )
                            .await;
                    }
                    let mut payload = json!({
                        "phase": phase,
                        "conversation_id": conversation_id,
                        "provider": provider,
                        "transport": telemetry_ctx.transport,
                        "run_state": run_state,
                        "summary": summary,
                    });
                    if let Some(obj) = payload.as_object_mut() {
                        snapshot.write_to_json_object(obj, None);
                    }
                    if inherited_from_parent {
                        payload["inherited_from_parent"] = json!(true);
                    }
                    let _ = store
                        .append_audit_event(
                            &workspace_id,
                            run_id.as_deref(),
                            Some(&task_id),
                            Some(&agent_id),
                            "task.conversation_state",
                            &actor,
                            payload,
                        )
                        .await;
                }
                AdapterEvent::Completed { raw_output, .. } => {
                    let (sync_payload, cid_opt, model_opt) = {
                        let mut guard = telemetry_ctx.shared.lock().await;
                        if let Some(cid) = clean_non_empty_str(
                            raw_output
                                .as_ref()
                                .and_then(|v| v.get("conversation_id"))
                                .and_then(Value::as_str),
                        ) {
                            guard.conversation_id = Some(cid);
                        }
                        guard.telemetry.merge_raw_output(raw_output.as_ref(), None);
                        let sync = if telemetry_ctx.sync_agent_metadata {
                            guard.mark_sync_needed()
                        } else {
                            None
                        };
                        (
                            sync,
                            guard.conversation_id.clone(),
                            guard.telemetry.effective_model.clone(),
                        )
                    };
                    if let Some((sync_tel, sync_cid)) = sync_payload {
                        sync_agent_model_telemetry(
                            &store,
                            &agent_id,
                            &sync_tel,
                            sync_cid.as_deref(),
                        )
                        .await;
                    }
                    if let Some(cid) = cid_opt {
                        for jid in &telemetry_ctx.job_ids {
                            let _ = store
                                .update_runtime_job_conversation(
                                    jid,
                                    &cid,
                                    model_opt.as_deref(),
                                )
                                .await;
                        }
                    }
                }
                AdapterEvent::ToolCall {
                    tool_name,
                    arguments,
                    ..
                } => {
                    let _ = store
                        .append_audit_event(
                            &workspace_id,
                            run_id.as_deref(),
                            Some(&task_id),
                            Some(&agent_id),
                            "runtime.tool_call",
                            &actor,
                            json!({
                                "phase": phase,
                                "tool_name": tool_name,
                                "arguments": arguments,
                            }),
                        )
                        .await;
                }
                _ => {}
            }
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn spawn_shared_group_event_relay(
    store: lokiro_store::Store,
    workspace_id: String,
    run_id: String,
    parent_task_id: String,
    targets: Vec<(String, String)>,
    telemetry_ctx: TelemetryRelayContext,
    mut events_rx: mpsc::Receiver<AdapterEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let sibling_count = targets.len();
        while let Some(evt) = events_rx.recv().await {
            match evt {
                AdapterEvent::Progress {
                    percent, message, ..
                } => {
                    for (tid, aid) in &targets {
                        let _ = store
                            .report_task_progress(
                                &workspace_id,
                                Some(&run_id),
                                tid,
                                aid,
                                percent,
                                &message,
                            )
                            .await;
                    }
                }
                AdapterEvent::ConversationState {
                    conversation_id,
                    provider,
                    model,
                    run_state,
                    summary,
                    ..
                } => {
                    let (snapshot, sync_payload) = {
                        let mut guard = telemetry_ctx.shared.lock().await;
                        guard.conversation_id = Some(conversation_id.clone());
                        guard.telemetry.apply_conversation_state(model.as_deref());
                        let sync = if telemetry_ctx.sync_agent_metadata {
                            guard.mark_sync_needed()
                        } else {
                            None
                        };
                        (guard.telemetry.clone(), sync)
                    };
                    if let Some((sync_tel, sync_cid)) = sync_payload {
                        for (_, aid) in &targets {
                            sync_agent_model_telemetry(
                                &store,
                                aid,
                                &sync_tel,
                                sync_cid.as_deref(),
                            )
                            .await;
                        }
                    }
                    for jid in &telemetry_ctx.job_ids {
                        let _ = store
                            .update_runtime_job_conversation(
                                jid,
                                &conversation_id,
                                snapshot.effective_model.as_deref(),
                            )
                            .await;
                    }
                    for (tid, aid) in &targets {
                        let actor = format!("agent:{aid}");
                        let mut payload = json!({
                            "phase": "executing",
                            "conversation_id": conversation_id,
                            "provider": provider,
                            "transport": telemetry_ctx.transport,
                            "run_state": run_state,
                            "summary": summary,
                            "shared_conversation": true,
                            "shared_parent_task_id": parent_task_id,
                            "shared_sibling_count": sibling_count,
                        });
                        if let Some(obj) = payload.as_object_mut() {
                            snapshot.write_to_json_object(obj, None);
                        }
                        let _ = store
                            .append_audit_event(
                                &workspace_id,
                                Some(&run_id),
                                Some(tid),
                                Some(aid),
                                "task.conversation_state",
                                &actor,
                                payload,
                            )
                            .await;
                    }
                }
                AdapterEvent::Completed { raw_output, .. } => {
                    let (sync_payload, cid_opt, model_opt) = {
                        let mut guard = telemetry_ctx.shared.lock().await;
                        if let Some(cid) = clean_non_empty_str(
                            raw_output
                                .as_ref()
                                .and_then(|v| v.get("conversation_id"))
                                .and_then(Value::as_str),
                        ) {
                            guard.conversation_id = Some(cid);
                        }
                        guard.telemetry.merge_raw_output(raw_output.as_ref(), None);
                        let sync = if telemetry_ctx.sync_agent_metadata {
                            guard.mark_sync_needed()
                        } else {
                            None
                        };
                        (
                            sync,
                            guard.conversation_id.clone(),
                            guard.telemetry.effective_model.clone(),
                        )
                    };
                    if let Some((sync_tel, sync_cid)) = sync_payload {
                        for (_, aid) in &targets {
                            sync_agent_model_telemetry(
                                &store,
                                aid,
                                &sync_tel,
                                sync_cid.as_deref(),
                            )
                            .await;
                        }
                    }
                    if let Some(cid) = cid_opt {
                        for jid in &telemetry_ctx.job_ids {
                            let _ = store
                                .update_runtime_job_conversation(
                                    jid,
                                    &cid,
                                    model_opt.as_deref(),
                                )
                                .await;
                        }
                    }
                }
                AdapterEvent::ToolCall {
                    tool_name,
                    arguments,
                    ..
                } => {
                    if let Some((first_tid, first_aid)) = targets.first() {
                        let actor = format!("agent:{first_aid}");
                        let _ = store
                            .append_audit_event(
                                &workspace_id,
                                Some(&run_id),
                                Some(first_tid),
                                Some(first_aid),
                                "runtime.tool_call",
                                &actor,
                                json!({
                                    "phase": "executing",
                                    "tool_name": tool_name,
                                    "arguments": arguments,
                                    "shared_conversation": true,
                                    "shared_parent_task_id": parent_task_id,
                                }),
                            )
                            .await;
                    }
                }
                _ => {}
            }
        }
    })
}

async fn provision_step_worktree(
    state: &AppState,
    workspace_id: &str,
    workspace_root: &Path,
    run_id: &str,
    task: &TaskNode,
    agent_id: &str,
) -> LokiroResult<(std::path::PathBuf, Option<(WorktreeInfo, String)>)> {
    if task.isolation_mode == IsolationMode::GitWorktree && is_git_repo_with_head(workspace_root).await
    {
        if let Some(pending) = take_pending_worktree_merge_item(&state.store, run_id, &task.id).await
            && pending.worktree.worktree_path.exists()
        {
            let dir = pending.worktree.worktree_path.clone();
            return Ok((dir, Some((pending.worktree, pending.target_branch))));
        }

        let lock = state.repo_lock(workspace_root.to_path_buf()).await;
        let _guard = lock.lock().await;
        let target_branch = current_git_branch(workspace_root)
            .await
            .unwrap_or_else(|| "main".to_string());

        let run_short = short_id(run_id);
        let task_short = short_id(&task.id);
        let existing_wt_path = workspace_root
            .join(".lokiro")
            .join("worktrees")
            .join(&run_short)
            .join(&task_short);
        if existing_wt_path.join(".git").exists() {
            let wt_info = WorktreeInfo {
                repo_root: workspace_root.to_path_buf(),
                worktree_path: existing_wt_path.clone(),
                branch: format!("lokiro/{run_short}/{task_short}"),
                base_ref: target_branch.clone(),
            };
            let _ = state
                .store
                .update_run_step_worktree(run_id, &task.id, &existing_wt_path.to_string_lossy())
                .await;
            return Ok((existing_wt_path, Some((wt_info, target_branch))));
        }

        let wt_info = state
            .worktree_mgr
            .create_worktree(workspace_root, run_id, &task.id, None)
            .await?;
        state
            .store
            .update_run_step_worktree(run_id, &task.id, &wt_info.worktree_path.to_string_lossy())
            .await?;
        let _ = state
            .store
            .append_audit_event(
                workspace_id,
                Some(run_id),
                Some(&task.id),
                Some(agent_id),
                "worktree.created",
                &format!("agent:{agent_id}"),
                json!({
                    "branch": wt_info.branch,
                    "worktree_path": wt_info.worktree_path.to_string_lossy(),
                }),
            )
            .await;
        let dir = wt_info.worktree_path.clone();
        Ok((dir, Some((wt_info, target_branch))))
    } else {
        Ok((workspace_root.to_path_buf(), None))
    }
}

async fn reconcile_task_outcome(
    state: &AppState,
    workspace_id: &str,
    run_id: &str,
    compiled_plan: &CompiledPlan,
    task: &TaskNode,
    agent_id: &str,
    outcome_summary: &str,
    worktree_pair: Option<(lokiro_runtime::WorktreeInfo, String)>,
) -> LokiroResult<()> {
    let task_id = task.id.as_str();
    let current_task = state.store.get_task(task_id).await?;
    match current_task.status {
        TaskStatus::Claimed | TaskStatus::Running => {
            let mut diff_summary = None;
            let mut has_worktree_commits = false;
            if let Some((ref wt_info, ref target_branch)) = worktree_pair {
                let (diff_opt, has_commits) = commit_worktree_and_check_ahead(
                    state,
                    wt_info,
                    target_branch,
                    task_id,
                    &task.title,
                )
                .await;
                diff_summary = diff_opt;
                has_worktree_commits = has_commits;
            }

            let in_confirm_gate = compiled_plan
                .human_confirm_task_ids
                .iter()
                .any(|id| id == task_id);
            let requires_approval = in_confirm_gate
                || matches!(
                    task.approval_policy,
                    ApprovalPolicy::OnComplete | ApprovalPolicy::Always
                );
            // Register pending worktree merge BEFORE submit_task_handoff so an immediate
            // human approval cannot race ahead of pending_worktree_merges registration.
            let pending_item = worktree_pair.map(|(wt_info, target_branch)| PendingWorktreeMerge {
                worktree: wt_info,
                target_branch,
                run_id: run_id.to_string(),
                task_id: task_id.to_string(),
            });
            if has_worktree_commits
                && let Some(ref item) = pending_item
            {
                let _ = persist_pending_worktree_merge(&state.store, item).await;
            }

            let handoff = match state
                .store
                .submit_task_handoff(
                    workspace_id,
                    Some(run_id),
                    task_id,
                    agent_id,
                    outcome_summary,
                    diff_summary.as_deref(),
                    requires_approval,
                )
                .await
            {
                Ok(h) => h,
                Err(err) => {
                    if has_worktree_commits && pending_item.is_some() {
                        let _ = take_pending_worktree_merge_item(&state.store, run_id, task_id).await;
                    }
                    return Err(err);
                }
            };
            let _ = state.lease_mgr.release_for_task(task_id);
            state.reconcile_workspace_leases(workspace_id).await;

            if let Some(pending) = pending_item {
                if handoff.task_status == TaskStatus::InReview {
                    if !has_worktree_commits {
                        let _ = cleanup_worktree_only(state, &pending).await;
                    }
                } else if has_worktree_commits {
                    let item = take_pending_worktree_merge_item(&state.store, run_id, task_id)
                        .await
                        .unwrap_or(pending);
                    if let Err(err) = finalize_worktree_merge_or_resolve_conflict(
                        state,
                        &item,
                        Some(agent_id),
                        None,
                        None,
                    )
                    .await
                    {
                        tracing::warn!(run_id = %run_id, task_id = %task_id, error = %err, "worktree merge failed");
                    }
                } else {
                    let _ = cleanup_worktree_only(state, &pending).await;
                }
            }
        }
        TaskStatus::Done => {
            if let Some((wt_info, target_branch)) = worktree_pair {
                let (_diff_opt, has_commits) = commit_worktree_and_check_ahead(
                    state,
                    &wt_info,
                    &target_branch,
                    task_id,
                    &task.title,
                )
                .await;
                let pending = PendingWorktreeMerge {
                    worktree: wt_info,
                    target_branch,
                    run_id: run_id.to_string(),
                    task_id: task_id.to_string(),
                };
                if has_commits {
                    if let Err(err) = finalize_worktree_merge_or_resolve_conflict(
                        state,
                        &pending,
                        Some(agent_id),
                        None,
                        None,
                    )
                    .await
                    {
                        tracing::warn!(run_id = %run_id, task_id = %task_id, error = %err, "self-handoff worktree merge failed");
                    }
                } else {
                    let _ = cleanup_worktree_only(state, &pending).await;
                }
            }
        }
        TaskStatus::InReview => {
            if let Some((wt_info, target_branch)) = worktree_pair {
                let (_diff_opt, has_commits) = commit_worktree_and_check_ahead(
                    state,
                    &wt_info,
                    &target_branch,
                    task_id,
                    &task.title,
                )
                .await;
                let pending = PendingWorktreeMerge {
                    worktree: wt_info,
                    target_branch,
                    run_id: run_id.to_string(),
                    task_id: task_id.to_string(),
                };
                if has_commits {
                    let _ = persist_pending_worktree_merge(&state.store, &pending).await;
                    if let Ok(latest) = state.store.get_task(task_id).await
                        && latest.status == TaskStatus::Done
                        && take_pending_worktree_merge_item(&state.store, run_id, task_id)
                            .await
                            .is_some()
                    {
                        let _ = finalize_worktree_merge_or_resolve_conflict(
                            state,
                            &pending,
                            Some(agent_id),
                            None,
                            None,
                        )
                        .await;
                    }
                } else {
                    let _ = cleanup_worktree_only(state, &pending).await;
                }
            }
        }
        TaskStatus::Failed
        | TaskStatus::Ready
        | TaskStatus::Backlog
        | TaskStatus::Blocked
        | TaskStatus::Cancelled => {
            if let Some((wt_info, target_branch)) = worktree_pair {
                let pending = PendingWorktreeMerge {
                    worktree: wt_info,
                    target_branch,
                    run_id: run_id.to_string(),
                    task_id: task_id.to_string(),
                };
                let _ = cleanup_worktree_only(state, &pending).await;
            }
        }
    }
    Ok(())
}

async fn merge_task_metadata(state: &AppState, task_id: &str, patch_entries: &[(&str, Value)]) {
    let Ok(task) = state.store.get_task(task_id).await else {
        return;
    };
    let mut map = match task.metadata {
        Value::Object(m) => m,
        _ => serde_json::Map::new(),
    };
    for (k, v) in patch_entries {
        map.insert((*k).to_string(), v.clone());
    }
    let _ = state
        .store
        .update_task(
            task_id,
            TaskUpdatePatch {
                metadata: Some(Value::Object(map)),
                expected_version: Some(task.version),
                ..Default::default()
            },
        )
        .await;
}

#[allow(clippy::too_many_arguments)]
async fn execute_live_step_with_session(
    state: &AppState,
    workspace_id: &str,
    workspace_root: &Path,
    run_id: &str,
    compiled_plan: &CompiledPlan,
    step_id: &str,
    task_id: &str,
    lane_index: usize,
    session_parent_override: Option<&str>,
) -> LokiroResult<()> {
    let task = state.store.get_task(task_id).await?;
    let run_override = run_model_override(&state.store, run_id).await;
    let binding =
        resolve_live_binding(state, workspace_id, workspace_root, &task, run_override.as_ref())
            .await;

    let Some(adapter) = binding.adapter else {
        let _ = state
            .store
            .append_audit_event(
                workspace_id,
                Some(run_id),
                Some(task_id),
                None,
                "orchestrator.awaiting_mcp_agent",
                "system",
                json!({
                    "provider": binding.provider,
                    "transport": binding.transport,
                    "reason": binding.fallback_reason,
                    "mcp_url": format!("http://127.0.0.1:{}/mcp", state.http_port),
                }),
            )
            .await;
        return Ok(());
    };

    let task_session_key = format!("task:{}", task.id);
    let is_compatible_session = |s: &SharedConversationSession| -> bool {
        s.provider == binding.provider
            && is_resumable_transport(s.transport)
            && (s.transport == binding.transport
                || matches!(
                    (s.transport, binding.transport),
                    (AgentTransport::CodexExec, AgentTransport::CodexExec)
                        | (AgentTransport::CodexAppServer, AgentTransport::CodexAppServer)
                        | (AgentTransport::CodexApi, AgentTransport::CodexApi)
                        | (AgentTransport::GeminiApi, AgentTransport::GeminiApi)
                ))
    };

    let load_compatible_meta_session = || -> Option<SharedConversationSession> {
        let meta_conv_id = task
            .metadata
            .get("shared_conversation_id")
            .or_else(|| task.metadata.get("parent_conversation_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let meta_provider_ok = task
            .metadata
            .get("shared_conversation_provider")
            .and_then(Value::as_str)
            .is_none_or(|p| p == binding.provider.as_str());
        let meta_transport_ok = task
            .metadata
            .get("shared_conversation_transport")
            .and_then(Value::as_str)
            .is_none_or(|t| t == binding.transport.as_str());
        if !(meta_provider_ok && meta_transport_ok) {
            return None;
        }
        Some(SharedConversationSession {
            conversation_id: meta_conv_id.to_string(),
            provider: binding.provider,
            transport: binding.transport,
            model: binding.model.clone(),
            turns: Vec::new(),
            frozen_system_prompt: None,
            prefix_sha256: None,
            seen_doc_versions: BTreeMap::new(),
            seen_message_ids: Vec::new(),
            seen_handoff_fingerprints: BTreeMap::new(),
            seen_supplement_count: 0,
            seen_task_ids: Vec::new(),
        })
    };

    let mut compatible_session: Option<SharedConversationSession> = None;
    let mut session_continuation: Option<SessionContinuation> = None;
    let mut session_strategy = "fresh_shared_prefix";
    let mut lock_key: Option<String> = None;
    let mut session_key: Option<String> = None;

    if is_resumable_transport(binding.transport) && shared_conversation_enabled(&task) {
        // Priority 1: Own task revision resume (task:<task_id>).
        if let Some(own_sess) = load_shared_session(&state.store, run_id, &task_session_key)
            .await
            .filter(is_compatible_session)
        {
            session_continuation = Some(SessionContinuation::Resume {
                session_id: own_sess.conversation_id.clone(),
            });
            compatible_session = Some(own_sess);
            session_strategy = "task_resume";
            lock_key = Some(task_session_key.clone());
            session_key = Some(task_session_key.clone());
        } else if let Some(pid) = session_parent_override {
            // Priority 2: Explicit serial sibling resume (when shared_conversation_mode == "serial_resume").
            let loaded = match load_shared_session(&state.store, run_id, pid).await {
                Some(s) => Some(s),
                None => load_shared_session(&state.store, &format!("ws:{workspace_id}"), pid).await,
            }
            .or_else(load_compatible_meta_session)
            .filter(is_compatible_session);
            if let Some(s) = loaded {
                session_continuation = Some(SessionContinuation::Resume {
                    session_id: s.conversation_id.clone(),
                });
                compatible_session = Some(s);
                session_strategy = "serial_sibling_resume";
                session_key = Some(pid.to_string());
            }
        } else if task.created_by_type == TaskAuthorType::Agent {
            // Priority 3: Parallel Fork from immutable parent decompose anchor (no parent lock!).
            if let Some(ref pid) = task.parent_task_id {
                let loaded = match load_shared_session(&state.store, run_id, pid).await {
                    Some(s) => Some(s),
                    None => {
                        load_shared_session(&state.store, &format!("ws:{workspace_id}"), pid).await
                    }
                }
                .or_else(load_compatible_meta_session)
                .filter(is_compatible_session);
                if let Some(s) = loaded {
                    session_continuation = Some(SessionContinuation::Fork {
                        session_id: s.conversation_id.clone(),
                    });
                    compatible_session = Some(s);
                    session_strategy = "parent_fork";
                    session_key = Some(pid.clone());
                }
            }
        } else {
            // Priority 4: Human parent roll-up resuming its own decompose anchor session.
            let loaded = match load_shared_session(&state.store, run_id, &task.id).await {
                Some(s) => Some(s),
                None => {
                    load_shared_session(&state.store, &format!("ws:{workspace_id}"), &task.id).await
                }
            }
            .or_else(load_compatible_meta_session)
            .filter(is_compatible_session);
            if let Some(s) = loaded {
                session_continuation = Some(SessionContinuation::Resume {
                    session_id: s.conversation_id.clone(),
                });
                compatible_session = Some(s);
                session_strategy = "parent_rollup_resume";
                lock_key = Some(task.id.clone());
                session_key = Some(task.id.clone());
            }
        }
    }

    // Acquire session lock only when resuming a mutable session (not for parallel parent_fork).
    let _session_guard = if session_parent_override.is_none()
        && let Some(ref lk) = lock_key
    {
        let lock = state
            .parent_session_lock(run_id.to_string(), lk.clone())
            .await;
        Some(lock.lock_owned().await)
    } else {
        None
    };

    let inherited_from_parent = session_continuation.is_some();

    let agent_id = format!(
        "live-{}-{}-{}",
        binding.provider.as_str(),
        short_id(run_id),
        short_id(task_id)
    );
    let mut agent_meta = json!({ "lane": lane_index });
    if let Some(obj) = agent_meta.as_object_mut() {
        binding.telemetry.write_to_json_object(obj, None);
    }

    state
        .store
        .register_agent(AgentInfo {
            id: agent_id.clone(),
            workspace_id: workspace_id.to_string(),
            name: format!(
                "{} Worker ({})",
                binding.provider.as_str(),
                task.title
            ),
            provider: binding.provider,
            transport: binding.transport,
            status: AgentStatus::Idle,
            capabilities: task
                .metadata
                .get("role_tag")
                .and_then(Value::as_str)
                .map(|r| vec![r.to_string()])
                .unwrap_or_default(),
            current_task_id: None,
            last_heartbeat_at: Utc::now(),
            metadata: agent_meta,
            registered_at: Utc::now(),
        })
        .await?;

    let claimed = state
        .store
        .claim_task_atomic(workspace_id, Some(run_id), task_id, &agent_id, Some(600))
        .await?;
    state.track_leases(&claimed.leases);

    let step_job = state
        .store
        .create_runtime_job(RuntimeJob {
            id: String::new(),
            workspace_id: workspace_id.to_string(),
            run_id: Some(run_id.to_string()),
            task_id: task_id.to_string(),
            job_kind: RuntimeJobKind::Step,
            status: RuntimeJobStatus::Running,
            provider: Some(binding.provider),
            transport: Some(binding.transport),
            agent_id: Some(agent_id.clone()),
            conversation_id: None,
            model: binding.telemetry.effective_model.clone(),
            effort: binding.effort,
            attempt_count: 1,
            last_error: None,
            payload_json: json!({
                "step_id": step_id,
                "lane_index": lane_index,
                "session_key": session_key,
                "session_strategy": session_strategy,
            }),
            started_at: Utc::now(),
            updated_at: Utc::now(),
            finished_at: None,
        })
        .await?;

    let (working_dir, worktree_pair) = match provision_step_worktree(
        state,
        workspace_id,
        workspace_root,
        run_id,
        &task,
        &agent_id,
    )
    .await
    {
        Ok(res) => res,
        Err(err) => {
            let _ = state
                .store
                .finish_runtime_job(&step_job.id, RuntimeJobStatus::Failed, Some(&err.to_string()))
                .await;
            return Err(err);
        }
    };

    let prompt_bundle = build_live_task_prompt_parts(
        state,
        workspace_id,
        run_id,
        &agent_id,
        &task,
        compiled_plan,
        &working_dir,
        compatible_session.as_ref(),
    )
    .await;

    let mut dispatch_payload = json!({
        "provider": binding.provider,
        "transport": binding.transport,
        "agent_id": agent_id,
        "inherited_from_parent": inherited_from_parent,
        "session_strategy": session_strategy,
        "prefix_sha256": prompt_bundle.prefix_sha256,
        "parent_session_id": session_continuation.as_ref().map(|c| match c {
            SessionContinuation::Resume { session_id }
            | SessionContinuation::Fork { session_id } => session_id.as_str(),
        }),
    });
    if let Some(obj) = dispatch_payload.as_object_mut() {
        binding.telemetry.write_to_json_object(obj, None);
    }
    let _ = state
        .store
        .append_audit_event(
            workspace_id,
            Some(run_id),
            Some(task_id),
            Some(&agent_id),
            "orchestrator.step_dispatched",
            "system",
            dispatch_payload,
        )
        .await;
    let _ = state
        .store
        .report_task_progress(
            workspace_id,
            Some(run_id),
            task_id,
            &agent_id,
            Some(5),
            "Worker started execution",
        )
        .await;

    let (effective_prompt, effective_sys_prompt, conversation_history) = match binding.transport {
        AgentTransport::CodexApi | AgentTransport::GeminiApi => (
            prompt_bundle.delta_prompt.clone(),
            Some(prompt_bundle.effective_system_prefix.clone()),
            compatible_session
                .as_ref()
                .map(|s| s.turns.clone())
                .unwrap_or_default(),
        ),
        AgentTransport::CodexExec | AgentTransport::CodexAppServer => {
            if session_continuation.is_some() {
                (
                    prompt_bundle.delta_prompt.clone(),
                    Some(prompt_bundle.effective_system_prefix.clone()),
                    Vec::new(),
                )
            } else {
                (
                    prompt_bundle.full_prompt.clone(),
                    Some(prompt_bundle.effective_system_prefix.clone()),
                    Vec::new(),
                )
            }
        }
        _ => (prompt_bundle.full_prompt.clone(), None, Vec::new()),
    };

    let mut exec_metadata = task.metadata.clone();
    if let Some(obj) = exec_metadata.as_object_mut() {
        obj.insert(
            "fallback_full_prompt".to_string(),
            json!(prompt_bundle.fallback_full_prompt),
        );
    }

    let cache_key = Some(format!(
        "lokiro:{}:ctx:{}",
        workspace_id, prompt_bundle.workspace_prefix_hash
    ));

    let approval_callback = if binding.transport == AgentTransport::CodexAppServer {
        Some(
            spawn_approval_bridge_relay(
                state.clone(),
                workspace_id.to_string(),
                Some(run_id.to_string()),
                Some(task_id.to_string()),
                Some(agent_id.clone()),
            )
            .into_callback(),
        )
    } else {
        None
    };

    let (events_tx, events_rx) = mpsc::channel(64);
    let runtime_telemetry = Arc::new(tokio::sync::Mutex::new(RuntimeTelemetryState::new(
        binding.telemetry.clone(),
    )));
    let events_handle = spawn_adapter_event_relay(
        state.store.clone(),
        workspace_id.to_string(),
        Some(run_id.to_string()),
        task_id.to_string(),
        agent_id.clone(),
        "executing",
        TelemetryRelayContext {
            transport: binding.transport,
            shared: runtime_telemetry.clone(),
            sync_agent_metadata: true,
            job_ids: vec![step_job.id.clone()],
        },
        inherited_from_parent,
        events_rx,
    );

    let ctx = ExecutionContext {
        workspace_id: workspace_id.to_string(),
        run_id: Some(run_id.to_string()),
        step_id: step_id.to_string(),
        agent_id: agent_id.clone(),
        task: task.clone(),
        workspace_root: workspace_root.to_path_buf(),
        working_dir: working_dir.clone(),
        mcp_server_url: Some(format!("http://127.0.0.1:{}/mcp", state.http_port)),
        prompt: effective_prompt.clone(),
        system_prompt: effective_sys_prompt,
        session_continuation,
        cache_key,
        conversation_history,
        model: binding.telemetry.adapter_model.clone(),
        effort: binding.effort,
        approval_handler: approval_callback,
        metadata: exec_metadata,
    };

    let outcome = match adapter.execute(ctx, events_tx).await {
        Ok(outcome) => {
            let _ = events_handle.await;
            outcome
        }
        Err(err) => {
            let _ = events_handle.await;
            let _ = state
                .store
                .finish_runtime_job(&step_job.id, RuntimeJobStatus::Failed, Some(&err.to_string()))
                .await;
            if let Some((wt_info, target_branch)) = worktree_pair {
                let pending = PendingWorktreeMerge {
                    worktree: wt_info,
                    target_branch,
                    run_id: run_id.to_string(),
                    task_id: task_id.to_string(),
                };
                let _ = cleanup_worktree_only(state, &pending).await;
            }
            return Err(err);
        }
    };

    let (final_telemetry, conv_id) = {
        let mut guard = runtime_telemetry.lock().await;
        guard.merge_outcome(&outcome);
        let needs_sync = guard.mark_sync_needed();
        let telemetry = guard.telemetry.clone();
        let cid = guard.conversation_id.clone();
        drop(guard);
        if let Some((sync_tel, sync_cid)) = needs_sync {
            sync_agent_model_telemetry(&state.store, &agent_id, &sync_tel, sync_cid.as_deref())
                .await;
        }
        (telemetry, cid)
    };

    record_step_usage(
        state,
        workspace_id,
        Some(run_id),
        Some(task_id),
        Some(step_id),
        Some(&agent_id),
        binding.provider,
        binding.transport,
        final_telemetry.effective_model.as_deref(),
        "executing",
        &effective_prompt,
        &outcome,
    )
    .await;

    if let Some(ref cid) = conv_id {
        let mut next_turns = compatible_session
            .as_ref()
            .map(|s| s.turns.clone())
            .unwrap_or_default();
        append_session_turn_bounded(&mut next_turns, effective_prompt, outcome.summary.clone());

        let mut seen_task_ids = compatible_session
            .as_ref()
            .map(|s| s.seen_task_ids.clone())
            .unwrap_or_default();
        if !seen_task_ids.iter().any(|id| id == &task.id) {
            seen_task_ids.push(task.id.clone());
        }

        let session = SharedConversationSession {
            conversation_id: cid.clone(),
            provider: binding.provider,
            transport: binding.transport,
            model: final_telemetry.effective_model.clone(),
            turns: next_turns,
            frozen_system_prompt: Some(prompt_bundle.effective_system_prefix),
            prefix_sha256: Some(prompt_bundle.prefix_sha256),
            seen_doc_versions: prompt_bundle.delivered_doc_versions,
            seen_message_ids: prompt_bundle.delivered_message_ids,
            seen_handoff_fingerprints: prompt_bundle.delivered_handoff_fingerprints,
            seen_supplement_count: prompt_bundle.total_supplement_count,
            seen_task_ids,
        };
        // Always persist under task's own session key (`task:<id>`) for revision retries & conflict forks.
        save_shared_session(&state.store, run_id, &task_session_key, &session).await;
        // Only update the shared/parent key for explicit serial resume or parent roll-up;
        // NEVER overwrite the immutable parent decompose anchor on `parent_fork`.
        if matches!(session_strategy, "serial_sibling_resume" | "parent_rollup_resume")
            && let Some(ref sk) = session_key
        {
            save_shared_session(&state.store, run_id, sk, &session).await;
        }
        merge_task_metadata(
            state,
            task_id,
            &[
                ("shared_conversation_id", json!(cid)),
                ("shared_conversation_provider", json!(binding.provider.as_str())),
                ("shared_conversation_transport", json!(binding.transport.as_str())),
            ],
        )
        .await;
    }

    if let Err(err) = reconcile_task_outcome(
        state,
        workspace_id,
        run_id,
        compiled_plan,
        &task,
        &agent_id,
        &outcome.summary,
        worktree_pair,
    )
    .await
    {
        let _ = state
            .store
            .finish_runtime_job(&step_job.id, RuntimeJobStatus::Failed, Some(&err.to_string()))
            .await;
        return Err(err);
    }

    let _ = state
        .store
        .finish_runtime_job(&step_job.id, RuntimeJobStatus::Completed, None)
        .await;

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn execute_live_shared_group(
    state: &AppState,
    workspace_id: &str,
    workspace_root: &Path,
    run_id: &str,
    compiled_plan: &CompiledPlan,
    parent_task_id: &str,
    steps_and_tasks: &[(lokiro_core::RunStep, TaskNode)],
    binding: ResolvedLiveBinding,
) -> LokiroResult<()> {
    let Some(adapter) = binding.adapter else {
        return Ok(());
    };

    let parent_task = state.store.get_task(parent_task_id).await.ok();
    let parent_title = parent_task
        .as_ref()
        .map(|t| t.title.clone())
        .unwrap_or_else(|| parent_task_id.to_string());

    struct PreparedSibling {
        task: TaskNode,
        agent_id: String,
        job_id: String,
        working_dir: std::path::PathBuf,
        worktree_pair: Option<(lokiro_runtime::WorktreeInfo, String)>,
    }

    let mut prepared: Vec<PreparedSibling> = Vec::with_capacity(steps_and_tasks.len());
    let sibling_count = steps_and_tasks.len();

    let cleanup_prepared = |items: Vec<PreparedSibling>, fail_err: LokiroError| {
        let state = state.clone();
        let workspace_id = workspace_id.to_string();
        let run_id = run_id.to_string();
        async move {
            let err_msg = fail_err.to_string();
            for p in items {
                let _ = state
                    .store
                    .finish_runtime_job(&p.job_id, RuntimeJobStatus::Failed, Some(&err_msg))
                    .await;
                if let Some((wt_info, target_branch)) = p.worktree_pair {
                    let pending = PendingWorktreeMerge {
                        worktree: wt_info,
                        target_branch,
                        run_id: run_id.clone(),
                        task_id: p.task.id.clone(),
                    };
                    let _ = cleanup_worktree_only(&state, &pending).await;
                }
                handle_worker_step_error(
                    &state,
                    &workspace_id,
                    &run_id,
                    &p.task.id,
                    &p.agent_id,
                    &fail_err,
                )
                .await;
            }
        }
    };

    for (step, task) in steps_and_tasks {
        let agent_id = format!(
            "live-{}-{}-{}",
            binding.provider.as_str(),
            short_id(run_id),
            short_id(&task.id)
        );

        let mut agent_meta = json!({
            "lane": step.lane_index,
            "shared_conversation": true,
            "shared_parent_task_id": parent_task_id,
        });
        if let Some(obj) = agent_meta.as_object_mut() {
            binding.telemetry.write_to_json_object(obj, None);
        }

        if let Err(err) = state
            .store
            .register_agent(AgentInfo {
                id: agent_id.clone(),
                workspace_id: workspace_id.to_string(),
                name: format!("{} Shared Worker ({})", binding.provider.as_str(), task.title),
                provider: binding.provider,
                transport: binding.transport,
                status: AgentStatus::Idle,
                capabilities: task
                    .metadata
                    .get("role_tag")
                    .and_then(Value::as_str)
                    .map(|r| vec![r.to_string()])
                    .unwrap_or_default(),
                current_task_id: None,
                last_heartbeat_at: Utc::now(),
                metadata: agent_meta,
                registered_at: Utc::now(),
            })
            .await
        {
            cleanup_prepared(prepared, LokiroError::Runtime(err.to_string())).await;
            return Err(err);
        }

        match state
            .store
            .claim_task_atomic(workspace_id, Some(run_id), &task.id, &agent_id, Some(600))
            .await
        {
            Ok(claimed) => state.track_leases(&claimed.leases),
            Err(err) => {
                let err_copy = match &err {
                    LokiroError::Conflict(msg) => LokiroError::Conflict(msg.clone()),
                    other => LokiroError::Runtime(other.to_string()),
                };
                cleanup_prepared(prepared, err_copy).await;
                return Err(err);
            }
        }

        let job = match state
            .store
            .create_runtime_job(RuntimeJob {
                id: String::new(),
                workspace_id: workspace_id.to_string(),
                run_id: Some(run_id.to_string()),
                task_id: task.id.clone(),
                job_kind: RuntimeJobKind::SharedGroup,
                status: RuntimeJobStatus::Running,
                provider: Some(binding.provider),
                transport: Some(binding.transport),
                agent_id: Some(agent_id.clone()),
                conversation_id: None,
                model: binding.telemetry.effective_model.clone(),
                effort: binding.effort,
                attempt_count: 1,
                last_error: None,
                payload_json: json!({
                    "parent_task_id": parent_task_id,
                    "step_id": step.id,
                    "lane_index": step.lane_index,
                }),
                started_at: Utc::now(),
                updated_at: Utc::now(),
                finished_at: None,
            })
            .await
        {
            Ok(j) => j,
            Err(err) => {
                let err_copy = LokiroError::Runtime(err.to_string());
                cleanup_prepared(prepared, err_copy).await;
                return Err(err);
            }
        };

        let mut dispatch_payload = json!({
            "provider": binding.provider,
            "transport": binding.transport,
            "agent_id": agent_id,
            "shared_conversation": true,
            "shared_parent_task_id": parent_task_id,
            "shared_sibling_count": sibling_count,
        });
        if let Some(obj) = dispatch_payload.as_object_mut() {
            binding.telemetry.write_to_json_object(obj, None);
        }
        let _ = state
            .store
            .append_audit_event(
                workspace_id,
                Some(run_id),
                Some(&task.id),
                Some(&agent_id),
                "orchestrator.step_dispatched",
                "system",
                dispatch_payload,
            )
            .await;
        let _ = state
            .store
            .report_task_progress(
                workspace_id,
                Some(run_id),
                &task.id,
                &agent_id,
                Some(5),
                "Shared worker started execution",
            )
            .await;

        match provision_step_worktree(
            state,
            workspace_id,
            workspace_root,
            run_id,
            task,
            &agent_id,
        )
        .await
        {
            Ok((working_dir, worktree_pair)) => {
                prepared.push(PreparedSibling {
                    task: task.clone(),
                    agent_id,
                    job_id: job.id,
                    working_dir,
                    worktree_pair,
                });
            }
            Err(err) => {
                let _ = state
                    .store
                    .finish_runtime_job(&job.id, RuntimeJobStatus::Failed, Some(&err.to_string()))
                    .await;
                handle_worker_step_error(
                    state,
                    workspace_id,
                    run_id,
                    &task.id,
                    &agent_id,
                    &err,
                )
                .await;
                cleanup_prepared(prepared, LokiroError::Runtime(err.to_string())).await;
                return Err(err);
            }
        }
    }

    let prompt_entries: Vec<(&TaskNode, &str, &Path)> = prepared
        .iter()
        .map(|p| (&p.task, p.agent_id.as_str(), p.working_dir.as_path()))
        .collect();
    let (static_system_prefix, dynamic_batch_body, workspace_prefix_hash) = build_shared_group_prompt(
        state,
        workspace_id,
        run_id,
        parent_task_id,
        &parent_title,
        compiled_plan,
        &prompt_entries,
    )
    .await;

    let lead = &prepared[0];
    let targets: Vec<(String, String)> = prepared
        .iter()
        .map(|p| (p.task.id.clone(), p.agent_id.clone()))
        .collect();
    let job_ids: Vec<String> = prepared.iter().map(|p| p.job_id.clone()).collect();

    let (events_tx, events_rx) = mpsc::channel(64);
    let runtime_telemetry = Arc::new(tokio::sync::Mutex::new(RuntimeTelemetryState::new(
        binding.telemetry.clone(),
    )));
    let events_handle = spawn_shared_group_event_relay(
        state.store.clone(),
        workspace_id.to_string(),
        run_id.to_string(),
        parent_task_id.to_string(),
        targets,
        TelemetryRelayContext {
            transport: binding.transport,
            shared: runtime_telemetry.clone(),
            sync_agent_metadata: true,
            job_ids,
        },
        events_rx,
    );

    let mut group_meta = lead.task.metadata.clone();
    if let Some(obj) = group_meta.as_object_mut() {
        obj.insert(
            "conversation_title".to_string(),
            json!(format!("Lokiro Shared ({} subtasks): {}", sibling_count, parent_title)),
        );
        obj.insert(
            "conversation_tags".to_string(),
            json!(["shared-context", format!("parent:{parent_task_id}")]),
        );
    }

    let mut group_anchor_task = parent_task.unwrap_or_else(|| lead.task.clone());
    if group_anchor_task.isolation_mode == IsolationMode::ReadOnly {
        group_anchor_task.isolation_mode = lead.task.isolation_mode;
    }

    let prompt_for_usage = format!("{static_system_prefix}\n\n{dynamic_batch_body}");
    let step_id_for_usage = format!("shared-{}", short_id(parent_task_id));
    let ctx = ExecutionContext {
        workspace_id: workspace_id.to_string(),
        run_id: Some(run_id.to_string()),
        step_id: step_id_for_usage.clone(),
        agent_id: lead.agent_id.clone(),
        task: group_anchor_task,
        workspace_root: workspace_root.to_path_buf(),
        working_dir: workspace_root.to_path_buf(),
        mcp_server_url: Some(format!("http://127.0.0.1:{}/mcp", state.http_port)),
        prompt: dynamic_batch_body,
        system_prompt: Some(static_system_prefix.clone()),
        session_continuation: None,
        cache_key: Some(format!(
            "lokiro:{workspace_id}:ctx:{workspace_prefix_hash}"
        )),
        conversation_history: Vec::new(),
        model: binding.telemetry.adapter_model.clone(),
        effort: binding.effort,
        approval_handler: None,
        metadata: group_meta,
    };

    let outcome = match adapter.execute(ctx, events_tx).await {
        Ok(outcome) => {
            let _ = events_handle.await;
            outcome
        }
        Err(err) => {
            let _ = events_handle.await;
            cleanup_prepared(prepared, LokiroError::Runtime(err.to_string())).await;
            return Err(err);
        }
    };

    let (final_telemetry, conv_id) = {
        let mut guard = runtime_telemetry.lock().await;
        guard.merge_outcome(&outcome);
        let needs_sync = guard.mark_sync_needed();
        let telemetry = guard.telemetry.clone();
        let cid = guard.conversation_id.clone();
        drop(guard);
        if let Some((sync_tel, sync_cid)) = needs_sync {
            for p in &prepared {
                sync_agent_model_telemetry(&state.store, &p.agent_id, &sync_tel, sync_cid.as_deref())
                    .await;
            }
        }
        (telemetry, cid)
    };

    record_step_usage(
        state,
        workspace_id,
        Some(run_id),
        Some(parent_task_id),
        Some(&step_id_for_usage),
        Some(&lead.agent_id),
        binding.provider,
        binding.transport,
        final_telemetry.effective_model.as_deref(),
        "executing",
        &prompt_for_usage,
        &outcome,
    )
    .await;

    if let Some(ref cid) = conv_id {
        let prefix_sha = short_sha256(&static_system_prefix);
        let session = SharedConversationSession {
            conversation_id: cid.clone(),
            provider: binding.provider,
            transport: binding.transport,
            model: final_telemetry.effective_model.clone(),
            turns: Vec::new(),
            frozen_system_prompt: Some(static_system_prefix),
            prefix_sha256: Some(prefix_sha),
            seen_doc_versions: BTreeMap::new(),
            seen_message_ids: Vec::new(),
            seen_handoff_fingerprints: BTreeMap::new(),
            seen_supplement_count: 0,
            seen_task_ids: prepared.iter().map(|p| p.task.id.clone()).collect(),
        };
        save_shared_session(&state.store, run_id, parent_task_id, &session).await;
        merge_task_metadata(
            state,
            parent_task_id,
            &[("shared_conversation_id", json!(cid))],
        )
        .await;
    }

    for p in prepared {
        if let Some(ref cid) = conv_id {
            merge_task_metadata(
                state,
                &p.task.id,
                &[
                    ("shared_conversation_id", json!(cid)),
                    ("shared_conversation_provider", json!(binding.provider.as_str())),
                    ("shared_conversation_transport", json!(binding.transport.as_str())),
                ],
            )
            .await;
        }
        if let Err(err) = reconcile_task_outcome(
            state,
            workspace_id,
            run_id,
            compiled_plan,
            &p.task,
            &p.agent_id,
            &outcome.summary,
            p.worktree_pair,
        )
        .await
        {
            let _ = state
                .store
                .finish_runtime_job(&p.job_id, RuntimeJobStatus::Failed, Some(&err.to_string()))
                .await;
            return Err(err);
        }
        let _ = state
            .store
            .finish_runtime_job(&p.job_id, RuntimeJobStatus::Completed, None)
            .await;
    }

    Ok(())
}

async fn commit_worktree_and_check_ahead(
    state: &AppState,
    wt_info: &lokiro_runtime::WorktreeInfo,
    target_branch: &str,
    task_id: &str,
    task_title: &str,
) -> (Option<String>, bool) {
    let diff_summary = match state
        .worktree_mgr
        .capture_diff_summary(&wt_info.worktree_path)
        .await
    {
        Ok(diff) if !diff.changed_files.is_empty() => {
            Some(format!("{} files: {}", diff.changed_files.len(), diff.stat))
        }
        _ => None,
    };
    let committed = {
        let lock = state.repo_lock(wt_info.repo_root.clone()).await;
        let _guard = lock.lock().await;
        state
            .worktree_mgr
            .commit_worktree_changes(
                &wt_info.worktree_path,
                &format!("lokiro({}): {}", short_id(task_id), task_title),
            )
            .await
            .ok()
            .flatten()
    };
    let has_commits = committed.is_some()
        || state
            .worktree_mgr
            .has_commits_ahead(&wt_info.repo_root, &wt_info.branch, target_branch)
            .await;
    (diff_summary, has_commits)
}

fn collect_ancestor_chain(
    task: &TaskNode,
    all_tasks: &[TaskNode],
    all_edges: &[TaskEdge],
) -> Vec<AncestorContextSlice> {
    let task_map: HashMap<&str, &TaskNode> =
        all_tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let mut ancestors_rev: Vec<AncestorContextSlice> = Vec::new();
    let mut visited: BTreeSet<String> = BTreeSet::new();
    visited.insert(task.id.clone());

    let mut curr = task;
    loop {
        let next_parent_id = curr
            .parent_task_id
            .as_deref()
            .filter(|pid| !visited.contains(*pid))
            .map(str::to_string)
            .or_else(|| {
                let mut candidates: Vec<&str> = all_edges
                    .iter()
                    .filter(|e| e.to_task_id == curr.id && !visited.contains(&e.from_task_id))
                    .map(|e| e.from_task_id.as_str())
                    .collect();
                candidates.sort_unstable();
                candidates.first().map(|s| (*s).to_string())
            });

        let Some(pid) = next_parent_id else {
            break;
        };
        if !visited.insert(pid.clone()) {
            break;
        }
        let Some(parent_node) = task_map.get(pid.as_str()).copied() else {
            break;
        };
        let decomposition_summary = parent_node
            .metadata
            .get("decomposition_summary")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let shared_conversation_id = parent_node
            .metadata
            .get("shared_conversation_id")
            .or_else(|| parent_node.metadata.get("decomposition_conversation_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        ancestors_rev.push(AncestorContextSlice {
            task_id: parent_node.id.clone(),
            title: parent_node.title.clone(),
            description: parent_node.description.clone(),
            decomposition_summary,
            shared_conversation_id,
        });
        curr = parent_node;
    }

    ancestors_rev.reverse();
    ancestors_rev
}

fn collect_sibling_slices(
    parent_id: &str,
    exclude_task_id: Option<&str>,
    all_tasks: &[TaskNode],
    step_map: &HashMap<&str, &lokiro_core::RunStep>,
    fallback_handoffs: &HashMap<String, (Option<String>, Option<String>)>,
) -> Vec<SiblingTaskSlice> {
    let mut siblings: Vec<SiblingTaskSlice> = all_tasks
        .iter()
        .filter(|t| {
            t.status != TaskStatus::Cancelled
                && t.parent_task_id.as_deref() == Some(parent_id)
                && exclude_task_id.is_none_or(|ex| t.id != ex)
        })
        .map(|t| {
            let step = step_map.get(t.id.as_str()).copied();
            let handoff_summary = step
                .and_then(|s| s.handoff_summary.clone())
                .or_else(|| fallback_handoffs.get(&t.id).and_then(|f| f.0.clone()));
            SiblingTaskSlice {
                task_id: t.id.clone(),
                title: t.title.clone(),
                status: t.status,
                write_scope: t.write_scope.clone(),
                handoff_summary,
            }
        })
        .collect();
    siblings.sort_by(|a, b| a.task_id.cmp(&b.task_id));
    siblings
}

fn doc_versions_map(docs: &[MasterContextDoc]) -> BTreeMap<String, i64> {
    docs.iter().map(|d| (d.id.clone(), d.version)).collect()
}

struct CacheablePrefixBundle {
    workspace_prefix_hash: String,
    system_prefix: String,
    prefix_sha256: String,
    pinned_doc_versions: BTreeMap<String, i64>,
}

#[allow(clippy::too_many_arguments)]
fn build_static_context_prefix(
    workspace_id: &str,
    port: u16,
    docs: &[MasterContextDoc],
    anchor_task: &TaskNode,
    all_tasks: &[TaskNode],
    all_edges: &[TaskEdge],
    extra_parent_hint: Option<&str>,
    include_siblings_for_parent: Option<&str>,
) -> CacheablePrefixBundle {
    // Layer 0 (Workspace Immutable Prefix): pinned Master Context docs ONLY (no per-task scoped docs).
    let mut pinned_docs: Vec<&MasterContextDoc> = docs.iter().filter(|d| d.pinned).collect();
    pinned_docs.sort_by(|a, b| a.slug.cmp(&b.slug).then_with(|| a.id.cmp(&b.id)));
    let pinned_doc_versions: BTreeMap<String, i64> =
        pinned_docs.iter().map(|d| (d.id.clone(), d.version)).collect();

    let ctx_text = pinned_docs
        .iter()
        .map(|d| format!("### {} ({})\n{}", d.title, d.slug, d.content))
        .collect::<Vec<_>>()
        .join("\n\n");
    let ctx_section = if ctx_text.is_empty() {
        "(No pinned context docs)".to_string()
    } else {
        ctx_text
    };
    let execution_order_label =
        "Unified Bottom-Up (Leaf cases implemented & human-verified first, then parent roll-up)";
    let layer0 = format!(
        "Lokiro Workspace `{workspace_id}` | MCP Server URL: `http://127.0.0.1:{port}/mcp`\n\
         Workflow Execution Order: {execution_order_label}\n\n\
         ## Master Context\n\
         {ctx_section}"
    );
    let workspace_prefix_hash = short_sha256(&layer0);

    // Layer 1: Inherited Ancestor & Parent Context (bounded decomposition summaries).
    let ancestors = collect_ancestor_chain(anchor_task, all_tasks, all_edges);
    let mut ancestor_lines = Vec::new();
    for anc in &ancestors {
        let mut line = format!("- `{}` **{}**: {}", anc.task_id, anc.title, anc.description);
        if let Some(ref sum) = anc.decomposition_summary {
            let bounded_sum = truncate_text_bounded(sum, MAX_ANCESTOR_SUMMARY_CHARS);
            line.push_str(&format!("\n  - Decomposition Understanding: {bounded_sum}"));
        }
        ancestor_lines.push(line);
    }
    if let Some(self_sum) = anchor_task
        .metadata
        .get("decomposition_summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let already_in_ancestors = ancestors
            .iter()
            .any(|a| a.decomposition_summary.as_deref() == Some(self_sum));
        if !already_in_ancestors {
            let bounded_sum = truncate_text_bounded(self_sum, MAX_ANCESTOR_SUMMARY_CHARS);
            ancestor_lines.push(format!("- Inherited Parent Understanding: {bounded_sum}"));
        }
    }
    if let Some(hint) = extra_parent_hint.map(str::trim).filter(|s| !s.is_empty()) {
        ancestor_lines.push(format!("- Director / Parent Hint: {hint}"));
    }
    let ancestor_section = if ancestor_lines.is_empty() {
        String::new()
    } else {
        format!(
            "\n\n## Inherited Ancestor & Parent Context\n{}",
            ancestor_lines.join("\n")
        )
    };

    // Layer 2: Static Shared Sibling Plan (task IDs, titles, write scopes ONLY — no volatile status/handoffs).
    let sibling_section = if let Some(pid) = include_siblings_for_parent {
        let mut siblings: Vec<&TaskNode> = all_tasks
            .iter()
            .filter(|t| {
                t.status != TaskStatus::Cancelled
                    && t.parent_task_id.as_deref() == Some(pid)
            })
            .collect();
        siblings.sort_by(|a, b| a.id.cmp(&b.id));
        if siblings.is_empty() {
            String::new()
        } else {
            let lines: Vec<String> = siblings
                .iter()
                .map(|s| {
                    let scope = if s.write_scope.is_empty() {
                        "unrestricted".to_string()
                    } else {
                        s.write_scope.join(", ")
                    };
                    format!("- `{}` **{}** (scope: {})", s.id, s.title, scope)
                })
                .collect();
            format!(
                "\n\n## Shared Sibling Plan (Parent `{pid}`)\n{}",
                lines.join("\n")
            )
        }
    } else {
        String::new()
    };

    let system_prefix = format!("{layer0}{ancestor_section}{sibling_section}");
    let prefix_sha256 = short_sha256(&system_prefix);

    CacheablePrefixBundle {
        workspace_prefix_hash,
        system_prefix,
        prefix_sha256,
        pinned_doc_versions,
    }
}

struct LiveTaskPromptBundle {
    effective_system_prefix: String,
    prefix_sha256: String,
    workspace_prefix_hash: String,
    full_prompt: String,
    delta_prompt: String,
    fallback_full_prompt: String,
    delivered_doc_versions: BTreeMap<String, i64>,
    delivered_message_ids: Vec<String>,
    delivered_handoff_fingerprints: BTreeMap<String, String>,
    total_supplement_count: usize,
}

#[allow(clippy::too_many_arguments)]
async fn build_live_task_prompt_parts(
    state: &AppState,
    workspace_id: &str,
    run_id: &str,
    agent_id: &str,
    task: &TaskNode,
    compiled_plan: &CompiledPlan,
    working_dir: &Path,
    prior_session: Option<&SharedConversationSession>,
) -> LiveTaskPromptBundle {
    let docs = state
        .store
        .list_context_docs(workspace_id)
        .await
        .unwrap_or_default();
    let steps = state
        .store
        .list_run_steps(run_id)
        .await
        .unwrap_or_default();
    let all_tasks = state
        .store
        .list_tasks(workspace_id, None)
        .await
        .unwrap_or_default();
    let all_edges = state
        .store
        .list_edges(workspace_id)
        .await
        .unwrap_or_default();
    let title_map: std::collections::HashMap<&str, &str> = all_tasks
        .iter()
        .map(|t| (t.id.as_str(), t.title.as_str()))
        .collect();
    let edge_kind_map: std::collections::HashMap<(&str, &str), EdgeKind> = all_edges
        .iter()
        .map(|e| ((e.from_task_id.as_str(), e.to_task_id.as_str()), e.kind))
        .collect();
    let step_map: std::collections::HashMap<&str, &lokiro_core::RunStep> =
        steps.iter().map(|s| (s.task_id.as_str(), s)).collect();

    let upstream_ids: Vec<String> = compiled_plan
        .context_plan
        .iter()
        .find(|entry| entry.task_id == task.id)
        .map(|entry| entry.upstream_handoff_task_ids.clone())
        .unwrap_or_default();
    let mut handoff_lookup_ids = upstream_ids.clone();
    if let Some(ref pid) = task.parent_task_id {
        for t in &all_tasks {
            if t.parent_task_id.as_deref() == Some(pid.as_str())
                && !handoff_lookup_ids.contains(&t.id)
            {
                handoff_lookup_ids.push(t.id.clone());
            }
        }
    }
    let fallback_handoffs = state
        .store
        .latest_task_handoffs(workspace_id, &handoff_lookup_ids)
        .await
        .unwrap_or_default();

    let upstream_handoffs: Vec<UpstreamHandoffSlice> = upstream_ids
        .iter()
        .filter_map(|uid| {
            let step = step_map.get(uid.as_str()).copied();
            let fallback = fallback_handoffs.get(uid);
            let handoff_summary = step
                .and_then(|s| s.handoff_summary.clone())
                .or_else(|| fallback.and_then(|f| f.0.clone()));
            let diff_summary = step
                .and_then(|s| s.diff_summary.clone())
                .or_else(|| fallback.and_then(|f| f.1.clone()));
            if handoff_summary.is_none() && diff_summary.is_none() && step.is_none() {
                return None;
            }
            let edge_kind = edge_kind_map
                .get(&(task.id.as_str(), uid.as_str()))
                .copied()
                .unwrap_or(EdgeKind::HardDependency);
            Some(UpstreamHandoffSlice {
                task_id: uid.clone(),
                task_title: title_map
                    .get(uid.as_str())
                    .copied()
                    .unwrap_or(uid.as_str())
                    .to_string(),
                edge_kind,
                diff_summary,
                handoff_summary,
            })
        })
        .collect();
    let visible_ch_names = allowed_channels(compiled_plan, &task.id);
    let visible_channels_spec: Vec<_> = compiled_plan
        .channels
        .iter()
        .filter(|ch| visible_ch_names.iter().any(|n| n == &ch.name))
        .cloned()
        .collect();

    // Single build_context_packet call (active leases omitted here; only needed by MCP agents claiming leases).
    let packet = build_context_packet(
        task,
        Some(run_id),
        &docs,
        upstream_handoffs,
        Vec::new(),
        visible_channels_spec,
        None,
    );

    let prefix_bundle = build_static_context_prefix(
        workspace_id,
        state.http_port,
        &docs,
        task,
        &all_tasks,
        &all_edges,
        None,
        task.parent_task_id.as_deref(),
    );

    let (effective_system_prefix, effective_prefix_sha256, effective_ws_prefix_hash) =
        match prior_session.and_then(|s| {
            s.frozen_system_prompt
                .as_ref()
                .map(|p| (p, s.prefix_sha256.as_ref()))
        }) {
            Some((frozen, sha)) => {
                let frozen_layer0 = frozen
                    .split("\n\n## Inherited Ancestor & Parent Context")
                    .next()
                    .unwrap_or(frozen)
                    .split("\n\n## Shared Sibling Plan")
                    .next()
                    .unwrap_or(frozen);
                (
                    frozen.clone(),
                    sha.cloned().unwrap_or_else(|| short_sha256(frozen)),
                    short_sha256(frozen_layer0),
                )
            }
            None => (
                prefix_bundle.system_prefix.clone(),
                prefix_bundle.prefix_sha256.clone(),
                prefix_bundle.workspace_prefix_hash.clone(),
            ),
        };

    // Track which docs are delivered (either in fresh Layer 0 or as deltas in Layer 3).
    let mut delivered_doc_versions = prior_session
        .map(|s| s.seen_doc_versions.clone())
        .unwrap_or_default();
    if prior_session.and_then(|s| s.frozen_system_prompt.as_ref()).is_none() {
        for (doc_id, ver) in &prefix_bundle.pinned_doc_versions {
            delivered_doc_versions.insert(doc_id.clone(), *ver);
        }
    }

    // Updated or newly pinned Master Context docs when resuming a frozen system prompt.
    let updated_pinned_section = if let Some(prior) = prior_session
        && prior.frozen_system_prompt.is_some()
    {
        let updated_docs: Vec<&MasterContextDoc> = packet
            .pinned_docs
            .iter()
            .filter(|d| prior.seen_doc_versions.get(&d.id).copied() != Some(d.version))
            .collect();
        if updated_docs.is_empty() {
            String::new()
        } else {
            let rendered: Vec<String> = updated_docs
                .iter()
                .map(|d| {
                    delivered_doc_versions.insert(d.id.clone(), d.version);
                    format!("### {} ({}, v{})\n{}", d.title, d.slug, d.version, d.content)
                })
                .collect();
            format!("\n\n## Updated Master Context Docs\n{}", rendered.join("\n\n"))
        }
    } else {
        String::new()
    };

    // Scoped docs live in Layer 3 (task delta), never inside the shared system prefix.
    let build_scoped_docs_section = |filter_seen: bool, versions_out: &mut BTreeMap<String, i64>| {
        let selected: Vec<&MasterContextDoc> = packet
            .scoped_docs
            .iter()
            .filter(|d| {
                if !filter_seen {
                    return true;
                }
                prior_session
                    .is_none_or(|p| p.seen_doc_versions.get(&d.id).copied() != Some(d.version))
            })
            .collect();
        if selected.is_empty() {
            String::new()
        } else {
            let rendered: Vec<String> = selected
                .iter()
                .map(|d| {
                    versions_out.insert(d.id.clone(), d.version);
                    format!("### {} ({})\n{}", d.title, d.slug, d.content)
                })
                .collect();
            format!("\n\n## Scoped Context Docs\n{}", rendered.join("\n\n"))
        }
    };
    let scoped_docs_delta_section = build_scoped_docs_section(true, &mut delivered_doc_versions);
    let mut full_fallback_versions = doc_versions_map(&packet.pinned_docs);
    let scoped_docs_full_section = build_scoped_docs_section(false, &mut full_fallback_versions);

    // Upstream handoffs & non-overlapping completed sibling handoffs (deduplicated by task_id & fingerprint).
    let mut delivered_handoff_fingerprints = prior_session
        .map(|s| s.seen_handoff_fingerprints.clone())
        .unwrap_or_default();

    let mut upstream_lines_delta = Vec::new();
    let mut upstream_lines_full = Vec::new();
    let mut seen_upstream_ids: HashSet<String> = HashSet::new();
    for u in packet
        .upstream_handoffs
        .iter()
        .filter(|u| u.handoff_summary.is_some() || u.diff_summary.is_some())
    {
        seen_upstream_ids.insert(u.task_id.clone());
        let h_raw = u.handoff_summary.as_deref().unwrap_or("");
        let d_raw = u.diff_summary.as_deref().unwrap_or("");
        let fp = short_sha256(&format!("{h_raw}|{d_raw}"));

        let mut parts = Vec::new();
        if let Some(s) = u.handoff_summary.as_deref() {
            parts.push(format!(
                "Handoff: {}",
                truncate_text_bounded(s, MAX_HANDOFF_PROMPT_CHARS)
            ));
        }
        if let Some(d) = u.diff_summary.as_deref() {
            parts.push(format!(
                "Diff: {}",
                truncate_text_bounded(d, MAX_HANDOFF_PROMPT_CHARS)
            ));
        }
        let line = format!(
            "- Task '{}' (`{}`, {:?}): {}",
            u.task_title,
            u.task_id,
            u.edge_kind,
            parts.join(" | ")
        );
        upstream_lines_full.push(line.clone());

        let already_seen = prior_session
            .is_some_and(|p| p.seen_handoff_fingerprints.get(&u.task_id).map(String::as_str) == Some(fp.as_str()));
        if !already_seen {
            delivered_handoff_fingerprints.insert(u.task_id.clone(), fp);
            upstream_lines_delta.push(line);
        }
    }

    let mut sibling_handoff_lines_delta = Vec::new();
    let mut sibling_handoff_lines_full = Vec::new();
    if let Some(ref pid) = task.parent_task_id {
        let siblings = collect_sibling_slices(
            pid,
            Some(&task.id),
            &all_tasks,
            &step_map,
            &fallback_handoffs,
        );
        for sib in siblings {
            if seen_upstream_ids.contains(&sib.task_id) {
                continue;
            }
            if let Some(ref h_raw) = sib.handoff_summary
                && !h_raw.trim().is_empty()
            {
                let fp = short_sha256(h_raw);
                let line = format!(
                    "- Sibling '{}' (`{}`): {}",
                    sib.title,
                    sib.task_id,
                    truncate_text_bounded(h_raw, MAX_HANDOFF_PROMPT_CHARS)
                );
                sibling_handoff_lines_full.push(line.clone());
                let already_seen = prior_session.is_some_and(|p| {
                    p.seen_handoff_fingerprints
                        .get(&sib.task_id)
                        .map(String::as_str)
                        == Some(fp.as_str())
                });
                if !already_seen {
                    delivered_handoff_fingerprints.insert(sib.task_id, fp);
                    sibling_handoff_lines_delta.push(line);
                }
            }
        }
    }

    let format_handoff_sections = |up: &[String], sib: &[String]| -> String {
        let mut out = String::new();
        if !up.is_empty() {
            out.push_str(&format!("\n## Upstream Handoffs\n{}", up.join("\n")));
        }
        if !sib.is_empty() {
            out.push_str(&format!("\n\n## Completed Sibling Handoffs\n{}", sib.join("\n")));
        }
        out
    };
    let handoff_delta_section =
        format_handoff_sections(&upstream_lines_delta, &sibling_handoff_lines_delta);
    let handoff_full_section =
        format_handoff_sections(&upstream_lines_full, &sibling_handoff_lines_full);

    // Recent visible channel messages (deduplicated by message ID against prior_session).
    let mut delivered_message_ids = prior_session
        .map(|s| s.seen_message_ids.clone())
        .unwrap_or_default();
    let prior_msg_id_set: HashSet<&str> = prior_session
        .map(|s| s.seen_message_ids.iter().map(String::as_str).collect())
        .unwrap_or_default();

    let mut recent_messages_delta_lines = Vec::new();
    let mut recent_messages_full_lines = Vec::new();
    if let Ok(run_channels) = state.store.list_channels(workspace_id, Some(run_id)).await {
        for ch in run_channels
            .into_iter()
            .filter(|ch| visible_ch_names.iter().any(|n| n == &ch.name))
        {
            if let Ok(msgs) = state.store.list_discussion_messages(&ch.id, None, Some(10)).await {
                for m in msgs {
                    let line = format!(
                        "- [#{}] {}: {}",
                        ch.name,
                        m.sender_name,
                        truncate_text_bounded(&m.content, MAX_CHANNEL_MSG_CHARS)
                    );
                    if recent_messages_full_lines.len() < 15 {
                        recent_messages_full_lines.push(line.clone());
                    }
                    if !prior_msg_id_set.contains(m.id.as_str())
                        && recent_messages_delta_lines.len() < 15
                    {
                        recent_messages_delta_lines.push(line);
                        if !delivered_message_ids.iter().any(|id| id == &m.id) {
                            delivered_message_ids.push(m.id);
                        }
                    }
                }
            }
            if recent_messages_full_lines.len() >= 15 && recent_messages_delta_lines.len() >= 15 {
                break;
            }
        }
    }
    let recent_messages_delta_section = if recent_messages_delta_lines.is_empty() {
        String::new()
    } else {
        format!(
            "\n\n## Recent Visible Channel Messages\n{}",
            recent_messages_delta_lines.join("\n")
        )
    };
    let recent_messages_full_section = if recent_messages_full_lines.is_empty() {
        String::new()
    } else {
        format!(
            "\n\n## Recent Visible Channel Messages\n{}",
            recent_messages_full_lines.join("\n")
        )
    };

    let visible_peers = allowed_peers(compiled_plan, &task.id);
    let visible_channels = allowed_channels(compiled_plan, &task.id);
    let confirm_note = if compiled_plan
        .human_confirm_task_ids
        .iter()
        .any(|id| id == &task.id)
    {
        "\n   - **Human Acceptance Gate**: This is a leaf / reviewed case. Submitting handoff places it in `in_review` until the Human Director confirms completion before parent waves unlock."
    } else {
        ""
    };

    let mut supplement_lines = Vec::new();
    if let Some(arr) = task
        .metadata
        .get("human_supplements")
        .and_then(Value::as_array)
    {
        for (idx, item) in arr.iter().enumerate() {
            if let Some(note) = item
                .get("note")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let by = item
                    .get("decided_by")
                    .and_then(Value::as_str)
                    .unwrap_or("human_director");
                supplement_lines.push(format!("{}. [{}] {}", idx + 1, by, note));
            }
        }
    }
    if supplement_lines.is_empty()
        && let Some(latest) = task
            .metadata
            .get("latest_human_supplement")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        supplement_lines.push(format!("1. [human_director] {latest}"));
    }
    let total_supplement_count = supplement_lines.len();

    let build_revision_section = |lines: &[String], include_prior_handoff: bool| -> String {
        if lines.is_empty() {
            return String::new();
        }
        let prior_handoff = if include_prior_handoff {
            step_map
                .get(task.id.as_str())
                .and_then(|s| s.handoff_summary.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|h| format!("Previous Handoff Summary: {h}\n"))
                .unwrap_or_default()
        } else {
            String::new()
        };
        format!(
            "\n\n## Human Director Revision Feedback (Must Address)\n{prior_handoff}Feedback History:\n{}\nIMPORTANT: Continue from the current working directory state, address every item in the Human Director's feedback above, verify your changes, and submit an updated handoff via `task_submit_handoff`.",
            lines.join("\n")
        )
    };
    let full_revision_section = build_revision_section(&supplement_lines, true);

    let is_compact_revision = prior_session
        .is_some_and(|s| s.seen_task_ids.iter().any(|id| id == &task.id))
        && !supplement_lines.is_empty();

    let full_delta_prompt = format!(
        "You are executing Lokiro workflow task `{task_id}` (Run `{run_id}`, Agent `{agent_id}`, Workspace `{workspace_id}`).\n\
         Working directory: `{workdir}`\n\
         Lokiro MCP Server URL: `http://127.0.0.1:{port}/mcp`\n\n\
         ## Task\n\
         Title: {title}\n\
         Description: {desc}\n\
         Write Scope: {write_scope}\n\
         Visible Peers: {peers}\n\
         Visible Channels: {chans}{scoped_docs_section}\n\
         {upstream_section}{recent_messages_section}{revision_section}\n\n\
         ## Instructions\n\
         1. Complete this task within `{workdir}` respecting your Write Scope.\n\
         2. If the `lokiro` MCP tools are available in this session, you may use `peer_discover`, `discussion_read`/`discussion_post`, `context_propose_patch`, and call `task_submit_handoff(workspace_id=\"{workspace_id}\", run_id=\"{run_id}\", task_id=\"{task_id}\", agent_id=\"{agent_id}\", handoff_summary=...)` when finished.{confirm_note}\n\
         3. Summarize concrete changes and test results in your final response.",
        task_id = task.id,
        workdir = working_dir.display(),
        port = state.http_port,
        confirm_note = confirm_note,
        title = task.title,
        desc = task.description,
        write_scope = if task.write_scope.is_empty() {
            "unrestricted".to_string()
        } else {
            task.write_scope.join(", ")
        },
        peers = if visible_peers.is_empty() {
            "none".to_string()
        } else {
            visible_peers.join(", ")
        },
        chans = if visible_channels.is_empty() {
            "none".to_string()
        } else {
            visible_channels.join(", ")
        },
        scoped_docs_section = scoped_docs_full_section,
        upstream_section = handoff_full_section,
        recent_messages_section = recent_messages_full_section,
        revision_section = full_revision_section,
    );

    let delta_prompt = if is_compact_revision {
        let seen_count = prior_session.map_or(0, |s| s.seen_supplement_count);
        let new_supplements: &[String] = if seen_count < supplement_lines.len() {
            &supplement_lines[seen_count..]
        } else {
            &supplement_lines[supplement_lines.len() - 1..]
        };
        let compact_revision_section = build_revision_section(new_supplements, false);
        format!(
            "Continue Lokiro workflow task `{task_id}` (Run `{run_id}`, Agent `{agent_id}`, Workspace `{workspace_id}`).\n\
             Working directory: `{workdir}`\
             {updated_pinned_section}{scoped_docs_delta_section}{handoff_delta_section}{recent_messages_delta_section}{compact_revision_section}\n\n\
             ## Instructions\n\
             1. Update your changes inside `{workdir}` addressing the feedback above and verify them.\n\
             2. Call `task_submit_handoff(workspace_id=\"{workspace_id}\", run_id=\"{run_id}\", task_id=\"{task_id}\", agent_id=\"{agent_id}\", handoff_summary=...)` when finished.{confirm_note}",
            task_id = task.id,
            workdir = working_dir.display(),
            confirm_note = confirm_note,
        )
    } else if prior_session.is_some() {
        format!(
            "You are executing Lokiro workflow task `{task_id}` (Run `{run_id}`, Agent `{agent_id}`, Workspace `{workspace_id}`).\n\
             Working directory: `{workdir}`\n\
             Lokiro MCP Server URL: `http://127.0.0.1:{port}/mcp`\n\n\
             ## Task\n\
             Title: {title}\n\
             Description: {desc}\n\
             Write Scope: {write_scope}\n\
             Visible Peers: {peers}\n\
             Visible Channels: {chans}{updated_pinned_section}{scoped_docs_delta_section}\n\
             {handoff_delta_section}{recent_messages_delta_section}{full_revision_section}\n\n\
             ## Instructions\n\
             1. Complete this task within `{workdir}` respecting your Write Scope.\n\
             2. If the `lokiro` MCP tools are available in this session, you may use `peer_discover`, `discussion_read`/`discussion_post`, `context_propose_patch`, and call `task_submit_handoff(workspace_id=\"{workspace_id}\", run_id=\"{run_id}\", task_id=\"{task_id}\", agent_id=\"{agent_id}\", handoff_summary=...)` when finished.{confirm_note}\n\
             3. Summarize concrete changes and test results in your final response.",
            task_id = task.id,
            workdir = working_dir.display(),
            port = state.http_port,
            confirm_note = confirm_note,
            title = task.title,
            desc = task.description,
            write_scope = if task.write_scope.is_empty() {
                "unrestricted".to_string()
            } else {
                task.write_scope.join(", ")
            },
            peers = if visible_peers.is_empty() {
                "none".to_string()
            } else {
                visible_peers.join(", ")
            },
            chans = if visible_channels.is_empty() {
                "none".to_string()
            } else {
                visible_channels.join(", ")
            },
        )
    } else {
        full_delta_prompt.clone()
    };

    let full_prompt = format!("{effective_system_prefix}\n\n{delta_prompt}");
    let fallback_full_prompt = format!("{}\n\n{}", prefix_bundle.system_prefix, full_delta_prompt);

    LiveTaskPromptBundle {
        effective_system_prefix,
        prefix_sha256: effective_prefix_sha256,
        workspace_prefix_hash: effective_ws_prefix_hash,
        full_prompt,
        delta_prompt,
        fallback_full_prompt,
        delivered_doc_versions,
        delivered_message_ids,
        delivered_handoff_fingerprints,
        total_supplement_count,
    }
}

async fn build_shared_group_prompt(
    state: &AppState,
    workspace_id: &str,
    run_id: &str,
    parent_task_id: &str,
    parent_title: &str,
    compiled_plan: &CompiledPlan,
    entries: &[(&TaskNode, &str, &Path)],
) -> (String, String, String) {
    let docs = state
        .store
        .list_context_docs(workspace_id)
        .await
        .unwrap_or_default();
    let steps = state
        .store
        .list_run_steps(run_id)
        .await
        .unwrap_or_default();
    let all_tasks = state
        .store
        .list_tasks(workspace_id, None)
        .await
        .unwrap_or_default();
    let all_edges = state
        .store
        .list_edges(workspace_id)
        .await
        .unwrap_or_default();

    let title_map: HashMap<&str, &str> = all_tasks
        .iter()
        .map(|t| (t.id.as_str(), t.title.as_str()))
        .collect();
    let edge_kind_map: HashMap<(&str, &str), EdgeKind> = all_edges
        .iter()
        .map(|e| ((e.from_task_id.as_str(), e.to_task_id.as_str()), e.kind))
        .collect();
    let step_map: HashMap<&str, &lokiro_core::RunStep> =
        steps.iter().map(|s| (s.task_id.as_str(), s)).collect();

    let mut upstream_ref_counts: HashMap<String, usize> = HashMap::new();
    let mut all_lookup_ids = Vec::new();
    for (task, _, _) in entries {
        if let Some(entry) = compiled_plan.context_plan.iter().find(|e| e.task_id == task.id) {
            for uid in &entry.upstream_handoff_task_ids {
                *upstream_ref_counts.entry(uid.clone()).or_insert(0) += 1;
                if !all_lookup_ids.contains(uid) {
                    all_lookup_ids.push(uid.clone());
                }
            }
        }
    }
    for t in &all_tasks {
        if t.parent_task_id.as_deref() == Some(parent_task_id) && !all_lookup_ids.contains(&t.id) {
            all_lookup_ids.push(t.id.clone());
        }
    }
    let fallback_handoffs = state
        .store
        .latest_task_handoffs(workspace_id, &all_lookup_ids)
        .await
        .unwrap_or_default();

    let anchor = all_tasks
        .iter()
        .find(|t| t.id == parent_task_id)
        .unwrap_or(entries[0].0);
    let prefix_bundle = build_static_context_prefix(
        workspace_id,
        state.http_port,
        &docs,
        anchor,
        &all_tasks,
        &all_edges,
        None,
        Some(parent_task_id),
    );
    let system_prefix = prefix_bundle.system_prefix;

    // Collect deduplicated union of non-pinned scoped docs across anchor and sibling entries.
    let mut scoped_docs_by_id: BTreeMap<String, MasterContextDoc> = BTreeMap::new();
    let anchor_pkt = build_context_packet(anchor, Some(run_id), &docs, Vec::new(), Vec::new(), Vec::new(), None);
    for d in anchor_pkt.scoped_docs {
        scoped_docs_by_id.entry(d.id.clone()).or_insert(d);
    }
    for (task, _, _) in entries {
        let pkt = build_context_packet(task, Some(run_id), &docs, Vec::new(), Vec::new(), Vec::new(), None);
        for d in pkt.scoped_docs {
            scoped_docs_by_id.entry(d.id.clone()).or_insert(d);
        }
    }
    let mut scoped_docs_list: Vec<MasterContextDoc> = scoped_docs_by_id.into_values().collect();
    scoped_docs_list.sort_by(|a, b| a.slug.cmp(&b.slug).then_with(|| a.id.cmp(&b.id)));
    let scoped_docs_section = if scoped_docs_list.is_empty() {
        String::new()
    } else {
        let rendered: Vec<String> = scoped_docs_list
            .iter()
            .map(|d| format!("### {} ({})\n{}", d.title, d.slug, d.content))
            .collect();
        format!("## Scoped Context Docs\n{}\n\n", rendered.join("\n\n"))
    };

    // Lift upstream handoffs referenced by >= 2 siblings once into `## Shared Upstream Handoffs`.
    let format_upstream_line = |uid: &str, edge_kind: EdgeKind| -> Option<String> {
        let step = step_map.get(uid).copied();
        let fallback = fallback_handoffs.get(uid);
        let handoff_summary = step
            .and_then(|s| s.handoff_summary.clone())
            .or_else(|| fallback.and_then(|f| f.0.clone()));
        let diff_summary = step
            .and_then(|s| s.diff_summary.clone())
            .or_else(|| fallback.and_then(|f| f.1.clone()));
        if handoff_summary.is_none() && diff_summary.is_none() {
            return None;
        }
        let mut parts = Vec::new();
        if let Some(s) = handoff_summary {
            parts.push(format!(
                "Handoff: {}",
                truncate_text_bounded(&s, MAX_HANDOFF_PROMPT_CHARS)
            ));
        }
        if let Some(d) = diff_summary {
            parts.push(format!(
                "Diff: {}",
                truncate_text_bounded(&d, MAX_HANDOFF_PROMPT_CHARS)
            ));
        }
        let title = title_map.get(uid).copied().unwrap_or(uid);
        Some(format!(
            "- Task '{title}' (`{uid}`, {edge_kind:?}): {}",
            parts.join(" | ")
        ))
    };

    let mut shared_upstream_ids: Vec<String> = upstream_ref_counts
        .iter()
        .filter_map(|(uid, count)| (*count >= 2).then(|| uid.clone()))
        .collect();
    shared_upstream_ids.sort();
    let shared_upstream_set: HashSet<String> = shared_upstream_ids.iter().cloned().collect();
    let shared_upstream_lines: Vec<String> = shared_upstream_ids
        .iter()
        .filter_map(|uid| format_upstream_line(uid, EdgeKind::HardDependency))
        .collect();
    let shared_upstream_section = if shared_upstream_lines.is_empty() {
        String::new()
    } else {
        format!(
            "## Shared Upstream Handoffs\n{}\n\n",
            shared_upstream_lines.join("\n")
        )
    };

    let mut visible_ch_union: BTreeSet<String> = BTreeSet::new();
    for (task, _, _) in entries {
        for ch in allowed_channels(compiled_plan, &task.id) {
            visible_ch_union.insert(ch);
        }
    }
    let mut recent_messages_lines = Vec::new();
    if let Ok(run_channels) = state.store.list_channels(workspace_id, Some(run_id)).await {
        for ch in run_channels
            .into_iter()
            .filter(|ch| visible_ch_union.contains(&ch.name))
        {
            if let Ok(msgs) = state.store.list_discussion_messages(&ch.id, None, Some(10)).await {
                for m in msgs {
                    recent_messages_lines.push(format!(
                        "- [#{}] {}: {}",
                        ch.name,
                        m.sender_name,
                        truncate_text_bounded(&m.content, MAX_CHANNEL_MSG_CHARS)
                    ));
                    if recent_messages_lines.len() >= 15 {
                        break;
                    }
                }
            }
            if recent_messages_lines.len() >= 15 {
                break;
            }
        }
    }
    let recent_messages_section = if recent_messages_lines.is_empty() {
        String::new()
    } else {
        format!(
            "## Recent Visible Channel Messages\n{}\n\n",
            recent_messages_lines.join("\n")
        )
    };

    let mut subtask_blocks = Vec::with_capacity(entries.len());
    for (idx, (task, agent_id, working_dir)) in entries.iter().enumerate() {
        let visible_peers = allowed_peers(compiled_plan, &task.id);
        let visible_channels = allowed_channels(compiled_plan, &task.id);
        let upstream_ids: Vec<String> = compiled_plan
            .context_plan
            .iter()
            .find(|e| e.task_id == task.id)
            .map(|e| e.upstream_handoff_task_ids.clone())
            .unwrap_or_default();
        let upstream_lines: Vec<String> = upstream_ids
            .iter()
            .filter(|uid| !shared_upstream_set.contains(*uid))
            .filter_map(|uid| {
                let kind = edge_kind_map
                    .get(&(task.id.as_str(), uid.as_str()))
                    .copied()
                    .unwrap_or(EdgeKind::HardDependency);
                format_upstream_line(uid, kind)
            })
            .collect();

        let confirm_note = if compiled_plan
            .human_confirm_task_ids
            .iter()
            .any(|id| id == &task.id)
        {
            " (Human Acceptance Gate: handoff places it in `in_review`)"
        } else {
            ""
        };
        let upstream_block = if upstream_lines.is_empty() {
            String::new()
        } else {
            format!("\nUpstream Handoffs:\n{}", upstream_lines.join("\n"))
        };

        let mut supplement_lines = Vec::new();
        if let Some(arr) = task
            .metadata
            .get("human_supplements")
            .and_then(Value::as_array)
        {
            for (s_idx, item) in arr.iter().enumerate() {
                if let Some(note) = item
                    .get("note")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let by = item
                        .get("decided_by")
                        .and_then(Value::as_str)
                        .unwrap_or("human_director");
                    supplement_lines.push(format!("{}. [{}] {}", s_idx + 1, by, note));
                }
            }
        }
        if supplement_lines.is_empty()
            && let Some(latest) = task
                .metadata
                .get("latest_human_supplement")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            supplement_lines.push(format!("1. [human_director] {latest}"));
        }
        let revision_block = if supplement_lines.is_empty() {
            String::new()
        } else {
            format!(
                "\nHuman Director Revision Feedback (Must Address):\n{}",
                supplement_lines.join("\n")
            )
        };

        subtask_blocks.push(format!(
            "### Sibling Subtask {num}: `{task_id}`\n\
             Task `{task_id}` (Run `{run_id}`, Agent `{agent_id}`, Workspace `{workspace_id}`)\n\
             Working directory: `{workdir}`\n\
             Title: {title}\n\
             Description: {desc}\n\
             Write Scope: {write_scope}\n\
             Visible Peers: {peers}\n\
             Visible Channels: {chans}{confirm_note}{upstream_block}{revision_block}\n\
             Required Handoff Call: `task_submit_handoff(workspace_id=\"{workspace_id}\", run_id=\"{run_id}\", task_id=\"{task_id}\", agent_id=\"{agent_id}\", handoff_summary=...)`",
            num = idx + 1,
            task_id = task.id,
            workdir = working_dir.display(),
            title = task.title,
            desc = task.description,
            write_scope = if task.write_scope.is_empty() {
                "unrestricted".to_string()
            } else {
                task.write_scope.join(", ")
            },
            peers = if visible_peers.is_empty() {
                "none".to_string()
            } else {
                visible_peers.join(", ")
            },
            chans = if visible_channels.is_empty() {
                "none".to_string()
            } else {
                visible_channels.join(", ")
            },
        ));
    }

    let dynamic_body = format!(
        "{scoped_docs_section}{shared_upstream_section}{recent_messages_section}\
         ## Shared Sibling Execution Batch (Parent `{parent_task_id}`: {parent_title})\n\
         You are executing {count} sibling subtasks of parent `{parent_task_id}` inside ONE shared conversation context to maximize cache sharing and cross-subtask consistency.\n\n\
         {subtasks}\n\n\
         ## Shared Batch Instructions\n\
         1. Execute EACH sibling subtask above within its own `Working directory` and declared `Write Scope`.\n\
         2. Call `task_submit_handoff` separately for EACH `task_id` using its matching `agent_id` once its changes are verified.\n\
         3. Summarize concrete changes and test results for every sibling subtask in your final response.",
        count = entries.len(),
        subtasks = subtask_blocks.join("\n\n"),
    );

    (
        system_prefix,
        dynamic_body,
        prefix_bundle.workspace_prefix_hash,
    )
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct DecomposeTaskOutcome {
    pub parent_task_id: String,
    pub created_tasks: Vec<TaskNode>,
    pub created_edges: Vec<TaskEdge>,
    pub remaining_child_slots: usize,
    pub summary: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct BatchDecomposeItemOutcome {
    pub task_id: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<DecomposeTaskOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct BatchDecomposeOutcome {
    pub workspace_id: String,
    pub total_requested: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub results: Vec<BatchDecomposeItemOutcome>,
}

#[derive(Debug, serde::Deserialize)]
struct PlannedSubtaskSpec {
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    write_scope: Vec<String>,
    #[serde(default)]
    read_scope: Vec<String>,
    #[serde(default)]
    isolation_mode: Option<IsolationMode>,
    #[serde(default)]
    priority: Option<i32>,
}

#[derive(Debug, serde::Deserialize)]
struct PlannedSubtasksEnvelope {
    subtasks: Vec<PlannedSubtaskSpec>,
}

fn parse_planned_subtasks(raw: &str) -> Vec<PlannedSubtaskSpec> {
    let trimmed = raw.trim();
    if let Ok(env) = serde_json::from_str::<PlannedSubtasksEnvelope>(trimmed) {
        return env.subtasks;
    }
    if let Ok(arr) = serde_json::from_str::<Vec<PlannedSubtaskSpec>>(trimmed) {
        return arr;
    }
    if let Some(start) = trimmed.find('{')
        && let Some(end) = trimmed.rfind('}')
        && end > start
        && let Ok(env) = serde_json::from_str::<PlannedSubtasksEnvelope>(&trimmed[start..=end])
    {
        return env.subtasks;
    }
    if let Some(start) = trimmed.find('[')
        && let Some(end) = trimmed.rfind(']')
        && end > start
        && let Ok(arr) = serde_json::from_str::<Vec<PlannedSubtaskSpec>>(&trimmed[start..=end])
    {
        return arr;
    }
    Vec::new()
}

/// Performs Stage 1 Top-Down understanding & decomposition in parallel across all Human-created
/// nodes reachable from `entry_task_ids`, replanning incrementally and pipelining ready subtask
/// execution as soon as each branch finishes decomposing.
pub async fn run_top_down_decompose_phase(
    state: &AppState,
    run_id: &str,
    use_mock: bool,
) -> LokiroResult<usize> {
    let run = state.store.get_run(run_id).await?;
    let ws_id = run.workspace_id.clone();
    let run_override = run_model_override(&state.store, run_id).await;
    let mode = if use_mock {
        RunDispatchMode::Mock
    } else {
        RunDispatchMode::Live
    };
    let _ = ensure_run_runtime_state(&state.store, run_id, &ws_id, mode).await;
    let _ = state.store.set_run_decomposing(run_id, true).await;

    let res =
        run_top_down_decompose_phase_inner(state, &run, &ws_id, use_mock, run_override).await;

    let _ = state.store.set_run_decomposing(run_id, false).await;

    if let Err(ref err) = res {
        let _ = state
            .store
            .append_audit_event(
                &ws_id,
                Some(run_id),
                None,
                None,
                "run.decomposing_completed",
                "system",
                json!({ "created_subtasks": 0, "error": err.to_string() }),
            )
            .await;
    }

    res
}

async fn run_top_down_decompose_phase_inner(
    state: &AppState,
    run: &lokiro_core::WorkflowRun,
    ws_id: &str,
    use_mock: bool,
    run_override: Option<OrchestratorModelOverride>,
) -> LokiroResult<usize> {
    let run_id = run.id.as_str();
    let _ = state
        .store
        .append_audit_event(
            ws_id,
            Some(run_id),
            None,
            None,
            "run.decomposing_started",
            "system",
            json!({
                "entry_task_ids": run.compiled_plan.entry_task_ids,
                "mode": if use_mock { "mock" } else { "live" },
                "parallel": true,
            }),
        )
        .await;

    let all_tasks = state.store.list_tasks(ws_id, None).await?;
    let all_edges = state.store.list_edges(ws_id).await?;
    let task_by_id: HashMap<&str, &TaskNode> =
        all_tasks.iter().map(|t| (t.id.as_str(), t)).collect();

    struct DecomposeTarget {
        task_id: String,
        requested: Option<usize>,
        hint: Option<String>,
    }

    let mut queue: VecDeque<String> = run.compiled_plan.entry_task_ids.iter().cloned().collect();
    let mut visited: HashSet<String> = HashSet::new();
    let mut parent_hints: HashMap<String, String> = HashMap::new();
    let mut targets: Vec<DecomposeTarget> = Vec::new();

    while let Some(node_id) = queue.pop_front() {
        if !visited.insert(node_id.clone()) {
            continue;
        }
        let Some(&node) = task_by_id.get(node_id.as_str()) else {
            continue;
        };
        if node.status == TaskStatus::Cancelled || node.created_by_type != TaskAuthorType::Human {
            continue;
        }

        let mut child_ids: Vec<String> = all_tasks
            .iter()
            .filter(|t| {
                t.parent_task_id.as_deref() == Some(node.id.as_str())
                    && t.status != TaskStatus::Cancelled
            })
            .map(|t| t.id.clone())
            .collect();
        for edge in &all_edges {
            if edge.from_task_id == node.id
                && task_by_id
                    .get(edge.to_task_id.as_str())
                    .is_some_and(|t| t.status != TaskStatus::Cancelled)
                && !child_ids.contains(&edge.to_task_id)
            {
                child_ids.push(edge.to_task_id.clone());
            }
        }

        let has_agent_child = child_ids.iter().any(|cid| {
            task_by_id
                .get(cid.as_str())
                .is_some_and(|c| c.created_by_type == TaskAuthorType::Agent)
        });
        let parent_ctx = parent_hints.get(&node.id).cloned();

        for cid in &child_ids {
            if let Some(child) = task_by_id.get(cid.as_str())
                && child.created_by_type == TaskAuthorType::Human
            {
                let combined_hint = match &parent_ctx {
                    Some(p) => format!("{p} -> Human task '{}' ({})", node.title, node.description),
                    None => format!("Top goal '{}' ({})", node.title, node.description),
                };
                parent_hints
                    .entry(child.id.clone())
                    .or_insert(combined_hint);
                queue.push_back(child.id.clone());
            }
        }

        if child_ids.len() >= MAX_CHILDREN_PER_PARENT
            || has_agent_child
            || node.status == TaskStatus::Done
        {
            continue;
        }

        if child_ids.is_empty() {
            targets.push(DecomposeTarget {
                task_id: node.id.clone(),
                requested: if use_mock { Some(2) } else { None },
                hint: parent_ctx,
            });
        } else if !use_mock {
            let existing_list: Vec<String> = child_ids
                .iter()
                .filter_map(|cid| task_by_id.get(cid.as_str()).map(|t| format!("- {}", t.title)))
                .collect();
            let supplement_hint = format!(
                "{}Existing human child tasks:\n{}\nOnly add new child cases (<= {} total) if a critical sub-problem is missing; otherwise return {{\"subtasks\": []}} and summarize how the parent goal breaks down.",
                parent_ctx
                    .as_ref()
                    .map(|p| format!("Parent understanding: {p}\n"))
                    .unwrap_or_default(),
                existing_list.join("\n"),
                MAX_CHILDREN_PER_PARENT,
            );
            targets.push(DecomposeTarget {
                task_id: node.id.clone(),
                requested: None,
                hint: Some(supplement_hint),
            });
        }
    }

    if targets.is_empty() {
        let _ = state
            .store
            .append_audit_event(
                ws_id,
                Some(run_id),
                None,
                None,
                "run.decomposing_completed",
                "system",
                json!({ "created_subtasks": 0 }),
            )
            .await;
        return Ok(0);
    }

    let mut still_decomposing: HashSet<String> =
        targets.iter().map(|t| t.task_id.clone()).collect();

    // Pre-create durable Pending RuntimeJobs for every decomposition target before spawning workers
    // so crash recovery sees all in-flight targets even if the process terminates before spawn.
    let mut queued_targets: Vec<(DecomposeTarget, String)> = Vec::with_capacity(targets.len());
    for target in targets {
        let job = state
            .store
            .create_runtime_job(RuntimeJob {
                id: String::new(),
                workspace_id: ws_id.to_string(),
                run_id: Some(run_id.to_string()),
                task_id: target.task_id.clone(),
                job_kind: RuntimeJobKind::Decompose,
                status: RuntimeJobStatus::Pending,
                provider: run_override.as_ref().and_then(|o| o.provider),
                transport: None,
                agent_id: None,
                conversation_id: None,
                model: run_override.as_ref().and_then(|o| o.model.clone()),
                effort: run_override.as_ref().and_then(|o| o.effort),
                attempt_count: 1,
                last_error: None,
                payload_json: json!({
                    "requested_count": target.requested,
                    "hint": target.hint,
                    "use_mock": use_mock,
                }),
                started_at: Utc::now(),
                updated_at: Utc::now(),
                finished_at: None,
            })
            .await?;
        queued_targets.push((target, job.id));
    }

    // Immediately block decomposing nodes (and their ancestors) while dispatching any already-ready leaves at t=0.
    let _ = state
        .store
        .replan_run_preserving_progress(run_id, run.compiled_plan.clone(), &still_decomposing)
        .await;
    if use_mock {
        let _ = dispatch_mock_wave(state, run_id).await;
    } else {
        let _ = dispatch_live_wave(state, run_id).await;
    }

    let sem = Arc::new(Semaphore::new(MAX_PARALLEL_DECOMPOSES));
    let mut join_set: JoinSet<(String, LokiroResult<DecomposeTaskOutcome>)> = JoinSet::new();

    for (target, job_id) in queued_targets {
        let sem_c = Arc::clone(&sem);
        let state_c = state.clone();
        let ws_id_c = ws_id.to_string();
        let run_id_c = run_id.to_string();
        let override_c = run_override.clone();

        join_set.spawn(async move {
            let _permit = sem_c.acquire_owned().await;
            let res = decompose_task_top_down_in_run(
                &state_c,
                &ws_id_c,
                Some(&run_id_c),
                &target.task_id,
                target.requested,
                target.hint.as_deref(),
                use_mock,
                override_c.as_ref(),
                Some(job_id),
            )
            .await;
            (target.task_id, res)
        });
    }

    let mut total_created = 0usize;
    while let Some(join_res) = join_set.join_next().await {
        match join_res {
            Ok((tid, dec_res)) => {
                still_decomposing.remove(&tid);
                match dec_res {
                    Ok(outcome) => {
                        total_created += outcome.created_tasks.len();
                    }
                    Err(err) => {
                        tracing::warn!(
                            run_id = %run_id,
                            task_id = %tid,
                            error = %err,
                            "parallel top-down decompose skipped"
                        );
                    }
                }

                // Stop replanning/dispatching if the run was cancelled or terminated mid-decompose.
                if let Ok(latest_run) = state.store.get_run(run_id).await
                    && !matches!(
                        latest_run.status,
                        lokiro_core::RunStatus::Running | lokiro_core::RunStatus::WaitingApproval
                    )
                {
                    join_set.abort_all();
                    break;
                }

                // Incrementally recompile and dispatch newly ready subtasks without waiting for slower branches.
                let tasks = state.store.list_tasks(ws_id, None).await?;
                let edges = state.store.list_edges(ws_id).await?;
                let docs = state.store.list_context_docs(ws_id).await?;
                let new_plan = compile_workflow_with_docs(
                    &tasks,
                    &edges,
                    &docs,
                    &run.compiled_plan.entry_task_ids,
                    &CompileOptions {
                        entry_task_ids: run.compiled_plan.entry_task_ids.clone(),
                        max_parallel_per_wave: None,
                        include_pinned_context: true,
                    },
                )?;
                let _ = state
                    .store
                    .replan_run_preserving_progress(run_id, new_plan, &still_decomposing)
                    .await;
                if use_mock {
                    let _ = dispatch_mock_wave(state, run_id).await;
                } else {
                    let _ = dispatch_live_wave(state, run_id).await;
                }
            }
            Err(join_err) => {
                tracing::warn!(run_id = %run_id, error = %join_err, "decompose task join error");
            }
        }
    }

    let _ = state.store.set_run_decomposing(run_id, false).await;

    let _ = state.store.advance_run_waves(run_id).await;
    let _ = state
        .store
        .append_audit_event(
            ws_id,
            Some(run_id),
            None,
            None,
            "run.decomposing_completed",
            "system",
            json!({ "created_subtasks": total_created }),
        )
        .await;

    if use_mock {
        let _ = dispatch_mock_wave(state, run_id).await;
    } else {
        let _ = dispatch_live_wave(state, run_id).await;
    }

    Ok(total_created)
}

/// Performs Top-Down planning & decomposition on a human-defined task node, creating up to
/// [`MAX_CHILDREN_PER_PARENT`] (3) agent-authored child cases one layer below the parent.
pub async fn decompose_task_top_down(
    state: &AppState,
    workspace_id: &str,
    parent_task_id: &str,
    requested_count: Option<usize>,
    hint: Option<&str>,
    use_mock: bool,
    override_cfg: Option<&OrchestratorModelOverride>,
) -> LokiroResult<DecomposeTaskOutcome> {
    decompose_task_top_down_in_run(
        state,
        workspace_id,
        None,
        parent_task_id,
        requested_count,
        hint,
        use_mock,
        override_cfg,
        None,
    )
    .await
}

/// Decomposes multiple human-created tasks concurrently (up to `MAX_PARALLEL_DECOMPOSES`).
#[allow(clippy::too_many_arguments)]
pub async fn decompose_tasks_batch(
    state: &AppState,
    workspace_id: &str,
    task_ids: &[String],
    max_subtasks: Option<usize>,
    hint: Option<&str>,
    use_mock: bool,
    override_cfg: Option<&OrchestratorModelOverride>,
    max_parallel: Option<usize>,
) -> LokiroResult<BatchDecomposeOutcome> {
    let _ = state.store.get_workspace(workspace_id).await?;
    let mut unique_ids = Vec::new();
    let mut seen = HashSet::new();
    for tid in task_ids {
        let clean = tid.trim();
        if !clean.is_empty() && seen.insert(clean.to_string()) {
            unique_ids.push(clean.to_string());
        }
    }

    let total_requested = unique_ids.len();
    let concurrency = max_parallel
        .unwrap_or(MAX_PARALLEL_DECOMPOSES)
        .clamp(1, MAX_PARALLEL_DECOMPOSES);
    let sem = Arc::new(Semaphore::new(concurrency));
    let mut join_set: JoinSet<(usize, String, LokiroResult<DecomposeTaskOutcome>)> = JoinSet::new();

    for (idx, tid) in unique_ids.into_iter().enumerate() {
        let sem_c = Arc::clone(&sem);
        let state_c = state.clone();
        let ws_c = workspace_id.to_string();
        let hint_c = hint.map(ToString::to_string);
        let override_c = override_cfg.cloned();
        join_set.spawn(async move {
            let _permit = sem_c.acquire_owned().await;
            let res = decompose_task_top_down(
                &state_c,
                &ws_c,
                &tid,
                max_subtasks,
                hint_c.as_deref(),
                use_mock,
                override_c.as_ref(),
            )
            .await;
            (idx, tid, res)
        });
    }

    let mut ordered: Vec<(usize, BatchDecomposeItemOutcome)> = Vec::with_capacity(total_requested);
    let mut succeeded = 0usize;
    let mut failed = 0usize;
    while let Some(joined) = join_set.join_next().await {
        match joined {
            Ok((idx, tid, Ok(outcome))) => {
                succeeded += 1;
                ordered.push((
                    idx,
                    BatchDecomposeItemOutcome {
                        task_id: tid,
                        status: "succeeded".to_string(),
                        outcome: Some(outcome),
                        error: None,
                    },
                ));
            }
            Ok((idx, tid, Err(err))) => {
                failed += 1;
                ordered.push((
                    idx,
                    BatchDecomposeItemOutcome {
                        task_id: tid,
                        status: "failed".to_string(),
                        outcome: None,
                        error: Some(err.to_string()),
                    },
                ));
            }
            Err(join_err) => {
                failed += 1;
                ordered.push((
                    usize::MAX,
                    BatchDecomposeItemOutcome {
                        task_id: String::new(),
                        status: "failed".to_string(),
                        outcome: None,
                        error: Some(join_err.to_string()),
                    },
                ));
            }
        }
    }
    ordered.sort_by_key(|(idx, _)| *idx);
    let results = ordered.into_iter().map(|(_, item)| item).collect();

    Ok(BatchDecomposeOutcome {
        workspace_id: workspace_id.to_string(),
        total_requested,
        succeeded,
        failed,
        results,
    })
}

#[allow(clippy::too_many_arguments)]
async fn decompose_task_top_down_in_run(
    state: &AppState,
    workspace_id: &str,
    run_id: Option<&str>,
    parent_task_id: &str,
    requested_count: Option<usize>,
    hint: Option<&str>,
    use_mock: bool,
    override_cfg: Option<&OrchestratorModelOverride>,
    precreated_job_id: Option<String>,
) -> LokiroResult<DecomposeTaskOutcome> {
    let job_id = if let Some(existing_id) = precreated_job_id {
        existing_id
    } else {
        if state
            .store
            .has_active_runtime_job_for_task(parent_task_id, RuntimeJobKind::Decompose)
            .await?
        {
            return Err(LokiroError::Conflict(format!(
                "task '{parent_task_id}' is already being decomposed"
            )));
        }
        let job = state
            .store
            .create_runtime_job(RuntimeJob {
                id: String::new(),
                workspace_id: workspace_id.to_string(),
                run_id: run_id.map(ToString::to_string),
                task_id: parent_task_id.to_string(),
                job_kind: RuntimeJobKind::Decompose,
                status: RuntimeJobStatus::Running,
                provider: override_cfg.and_then(|o| o.provider),
                transport: None,
                agent_id: None,
                conversation_id: None,
                model: override_cfg.and_then(|o| o.model.clone()),
                effort: override_cfg.and_then(|o| o.effort),
                attempt_count: 1,
                last_error: None,
                payload_json: json!({
                    "requested_count": requested_count,
                    "hint": hint,
                    "use_mock": use_mock,
                }),
                started_at: Utc::now(),
                updated_at: Utc::now(),
                finished_at: None,
            })
            .await?;
        job.id
    };

    let result = decompose_task_top_down_inner(
        state,
        workspace_id,
        run_id,
        parent_task_id,
        requested_count,
        hint,
        use_mock,
        override_cfg,
        &job_id,
    )
    .await;

    match &result {
        Ok(_) => {
            let _ = state
                .store
                .finish_runtime_job(&job_id, RuntimeJobStatus::Completed, None)
                .await;
        }
        Err(err) => {
            let _ = state
                .store
                .finish_runtime_job(&job_id, RuntimeJobStatus::Failed, Some(&err.to_string()))
                .await;
        }
    }

    result
}

#[allow(clippy::too_many_arguments)]
async fn decompose_task_top_down_inner(
    state: &AppState,
    workspace_id: &str,
    run_id: Option<&str>,
    parent_task_id: &str,
    requested_count: Option<usize>,
    hint: Option<&str>,
    use_mock: bool,
    override_cfg: Option<&OrchestratorModelOverride>,
    job_id: &str,
) -> LokiroResult<DecomposeTaskOutcome> {
    let workspace = state.store.get_workspace(workspace_id).await?;
    let mut parent = state.store.get_task(parent_task_id).await?;
    if parent.workspace_id != workspace_id {
        return Err(LokiroError::NotFound(format!(
            "task '{parent_task_id}' in workspace '{workspace_id}'"
        )));
    }
    if parent.created_by_type != TaskAuthorType::Human {
        return Err(LokiroError::PolicyViolation(format!(
            "agents may only decompose human-created tasks (max 1 layer under human nodes); '{parent_task_id}' was created by an agent"
        )));
    }

    let existing_count = state
        .store
        .count_task_children(workspace_id, parent_task_id)
        .await?;
    if existing_count >= MAX_CHILDREN_PER_PARENT {
        return Err(LokiroError::PolicyViolation(format!(
            "task '{parent_task_id}' already has {existing_count} child nodes (max {MAX_CHILDREN_PER_PARENT} per layer)"
        )));
    }

    let remaining = MAX_CHILDREN_PER_PARENT - existing_count;
    let target_count = requested_count.unwrap_or(remaining).clamp(1, remaining);

    let workspace_root = Path::new(&workspace.root_path);
    if parent.isolation_mode == IsolationMode::SharedLock && is_git_repo_with_head(workspace_root).await {
        if let Ok(upgraded) = state
            .store
            .update_task(
                parent_task_id,
                TaskUpdatePatch {
                    isolation_mode: Some(IsolationMode::GitWorktree),
                    expected_version: Some(parent.version),
                    ..Default::default()
                },
            )
            .await
        {
            parent = upgraded;
        }
    }
    let binding =
        resolve_live_binding(state, workspace_id, workspace_root, &parent, override_cfg).await;

    let agent_id = format!(
        "planner-{}-{}",
        binding.provider.as_str(),
        short_id(parent_task_id)
    );

    if use_mock || binding.provider == AgentProvider::Mock {
        let mut created_tasks = Vec::new();
        let mut created_edges = Vec::new();
        let mut decompose_dispatch_payload = json!({
            "provider": AgentProvider::Mock,
            "transport": binding.transport,
        });
        if let Some(obj) = decompose_dispatch_payload.as_object_mut() {
            binding.telemetry.write_to_json_object(obj, None);
        }
        let _ = state
            .store
            .append_audit_event(
                workspace_id,
                run_id,
                Some(parent_task_id),
                Some(&agent_id),
                "task.decompose_dispatched",
                "system",
                decompose_dispatch_payload,
            )
            .await;

        let summary = format!(
            "Created {target_count} bottom-level optimization case(s) under '{}'. Ready for Bottom-Up execution.",
            parent.title
        );
        for idx in 1..=target_count {
            let ordinal = existing_count + idx;
            let mut child_meta = serde_json::Map::new();
            for key in ["model", "effort", "connector_profile_id", "runtime_hint"] {
                if let Some(val) = parent.metadata.get(key) {
                    child_meta.insert(key.to_string(), val.clone());
                }
            }
            child_meta.insert(
                "decomposed_by".to_string(),
                Value::String("top_down_planner".to_string()),
            );
            child_meta.insert("case_index".to_string(), json!(ordinal));
            child_meta.insert("decomposition_summary".to_string(), json!(summary));
            child_meta.insert("shared_context_group".to_string(), json!(parent_task_id));
            let res = match state
                .store
                .create_subtask(CreateSubtaskInput {
                    workspace_id: workspace_id.to_string(),
                    parent_task_id: parent_task_id.to_string(),
                    title: format!("{} — Case {}", parent.title, ordinal),
                    description: format!(
                        "Top-down decomposed optimization case #{ordinal} for '{}'.{}",
                        parent.title,
                        hint.map(|h| format!(" Focus: {h}")).unwrap_or_default()
                    ),
                    created_by_type: TaskAuthorType::Agent,
                    created_by_id: agent_id.clone(),
                    priority: Some(parent.priority),
                    isolation_mode: Some(if parent.isolation_mode == IsolationMode::ReadOnly {
                        IsolationMode::ReadOnly
                    } else {
                        IsolationMode::GitWorktree
                    }),
                    approval_policy: Some(ApprovalPolicy::OnComplete),
                    write_scope: parent.write_scope.clone(),
                    read_scope: parent.read_scope.clone(),
                    preferred_provider: parent.preferred_provider,
                    edge_kind: Some(EdgeKind::HardDependency),
                    metadata: Some(Value::Object(child_meta)),
                })
                .await
            {
                Ok(r) => r,
                Err(err) => {
                    let _ = state
                        .store
                        .append_audit_event(
                            workspace_id,
                            run_id,
                            Some(parent_task_id),
                            Some(&agent_id),
                            "task.decompose_failed",
                            &format!("agent:{agent_id}"),
                            json!({
                                "provider": AgentProvider::Mock,
                                "transport": binding.transport,
                                "error": err.to_string(),
                            }),
                        )
                        .await;
                    return Err(err);
                }
            };
            created_tasks.push(res.task);
            created_edges.push(res.edge);
        }

        merge_task_metadata(
            state,
            parent_task_id,
            &[("decomposition_summary", json!(summary))],
        )
        .await;
        let sibling_ids: Vec<String> = created_tasks.iter().map(|t| t.id.clone()).collect();
        for ct in &mut created_tasks {
            merge_task_metadata(state, &ct.id, &[("sibling_task_ids", json!(sibling_ids))]).await;
            if let Ok(refreshed) = state.store.get_task(&ct.id).await {
                *ct = refreshed;
            }
        }

        let final_count = state
            .store
            .count_task_children(workspace_id, parent_task_id)
            .await?;
        let remaining_child_slots = MAX_CHILDREN_PER_PARENT.saturating_sub(final_count);
        let mut mock_complete_payload = json!({
            "provider": AgentProvider::Mock,
            "transport": binding.transport,
            "created_count": created_tasks.len(),
            "remaining_child_slots": remaining_child_slots,
            "summary": summary,
        });
        if let Some(obj) = mock_complete_payload.as_object_mut() {
            binding.telemetry.write_to_json_object(obj, None);
        }
        let _ = state
            .store
            .append_audit_event(
                workspace_id,
                run_id,
                Some(parent_task_id),
                Some(&agent_id),
                "task.decompose_completed",
                &format!("agent:{agent_id}"),
                mock_complete_payload,
            )
            .await;

        let mock_model = binding
            .model
            .clone()
            .unwrap_or_else(|| "mock-planner".to_string());
        let est_in = (estimate_tokens(&parent.description) as u64).max(600);
        let cache_read = est_in * 70 / 100;
        let _ = state
            .store
            .record_llm_usage(LlmUsageRecord {
                id: String::new(),
                workspace_id: workspace_id.to_string(),
                run_id: run_id.map(ToString::to_string),
                task_id: Some(parent_task_id.to_string()),
                step_id: Some(format!("decompose-{}", short_id(parent_task_id))),
                agent_id: Some(agent_id.clone()),
                provider: AgentProvider::Mock,
                transport: AgentTransport::InProcess,
                model: mock_model.clone(),
                phase: "decomposing".to_string(),
                input_tokens: est_in.saturating_sub(cache_read),
                cache_read_tokens: cache_read,
                cache_write_tokens: 0,
                output_tokens: 280,
                thinking_tokens: 80,
                context_window: Some(default_context_window(&mock_model)),
                context_used_tokens: Some(est_in.saturating_add(280)),
                ttft_ms: Some(150),
                streaming_ms: Some(250),
                duration_ms: 420,
                tool_calls_count: created_tasks.len() as u64,
                tool_exec_ms: 25,
                cost_usd: None,
                cache_savings_usd: None,
                estimated: true,
                metadata: json!({ "created_count": created_tasks.len() }),
                created_at: Utc::now(),
            })
            .await;

        return Ok(DecomposeTaskOutcome {
            parent_task_id: parent_task_id.to_string(),
            created_tasks,
            created_edges,
            remaining_child_slots,
            summary,
        });
    }

    let Some(adapter) = binding.adapter else {
        return Err(LokiroError::Runtime(
            binding
                .fallback_reason
                .unwrap_or_else(|| "No live runtime adapter available for AI decomposition; pass use_mock=true or connect an agent runtime.".to_string()),
        ));
    };

    let all_tasks_before = state.store.list_tasks(workspace_id, None).await?;
    let all_edges_before = state.store.list_edges(workspace_id).await?;
    let docs = state.store.list_context_docs(workspace_id).await?;

    let existing_children_ids: HashSet<String> = all_tasks_before
        .iter()
        .filter(|t| t.parent_task_id.as_deref() == Some(parent_task_id))
        .map(|t| t.id.clone())
        .collect();

    let prefix_bundle = build_static_context_prefix(
        workspace_id,
        state.http_port,
        &docs,
        &parent,
        &all_tasks_before,
        &all_edges_before,
        hint,
        None,
    );
    let system_prefix = prefix_bundle.system_prefix;

    let parent_packet = build_context_packet(&parent, run_id, &docs, Vec::new(), Vec::new(), Vec::new(), None);
    let mut decompose_seen_doc_versions = prefix_bundle.pinned_doc_versions.clone();
    let scoped_docs_section = if parent_packet.scoped_docs.is_empty() {
        String::new()
    } else {
        let rendered: Vec<String> = parent_packet
            .scoped_docs
            .iter()
            .map(|d| {
                decompose_seen_doc_versions.insert(d.id.clone(), d.version);
                format!("### {} ({})\n{}", d.title, d.slug, d.content)
            })
            .collect();
        format!("\n\n## Scoped Context Docs\n{}", rendered.join("\n\n"))
    };

    let antigravity_mcp_note = if binding.transport == AgentTransport::AntigravityConversation {
        format!(
            "\n5. IMPORTANT (Antigravity Conversation Mode): `ConversationService` only returns a short summary, so you MUST register every child task via MCP tool `task_create_subtask(workspace_id=\"{workspace_id}\", parent_task_id=\"{parent_task_id}\", agent_id=\"{agent_id}\", ...)` using the `lokiro` MCP endpoint `http://127.0.0.1:{}/mcp`.",
            state.http_port
        )
    } else {
        String::new()
    };

    let delta_prompt = format!(
        "You are performing Top-Down planning & decomposition in Lokiro for human-created task `{parent_task_id}` (Workspace `{workspace_id}`).\n\
         Parent Title: {title}\n\
         Parent Description: {desc}\n\
         Existing children: {existing_count} / {MAX_CHILDREN_PER_PARENT} (you may create at most {target_count} more).\n\
         {hint_line}{scoped_docs_section}\
         \nRules:\n\
         1. Do NOT implement code edits yet — only decompose into concrete bottom-level optimization cases that can later run Bottom-Up.\n\
         2. Maximum {MAX_CHILDREN_PER_PARENT} total children per layer; create at most {target_count} child case(s), strictly one layer under `{parent_task_id}`.\n\
         3. All implementation subtasks MUST use `isolation_mode=\"git_worktree\"` (each subtask runs inside its own isolated Git worktree; any merge conflicts on integration will be resolved jointly by both conflicting agents). Assign disjoint `write_scope` globs across siblings when possible so they schedule in the same wave and share a single conversation context.\n\
         4. Either call MCP tool `task_create_subtask(workspace_id=\"{workspace_id}\", parent_task_id=\"{parent_task_id}\", agent_id=\"{agent_id}\", ...)` for each case, OR return JSON strictly matching: {{\"subtasks\": [{{\"title\": \"...\", \"description\": \"...\", \"write_scope\": [\"...\"]}}]}}.{antigravity_mcp_note}",
        title = parent.title,
        desc = parent.description,
        hint_line = hint.map(|h| format!("Director Hint: {h}\n")).unwrap_or_default(),
        scoped_docs_section = scoped_docs_section,
        antigravity_mcp_note = antigravity_mcp_note,
    );

    let full_prompt = format!("{system_prefix}\n\n{delta_prompt}");
    let (effective_prompt, effective_sys_prompt) = match binding.transport {
        AgentTransport::CodexApi | AgentTransport::GeminiApi => {
            (delta_prompt.clone(), Some(system_prefix.clone()))
        }
        AgentTransport::CodexExec | AgentTransport::CodexAppServer => {
            (full_prompt.clone(), Some(system_prefix.clone()))
        }
        _ => (full_prompt.clone(), None),
    };

    let mut live_dispatch_payload = json!({
        "provider": binding.provider,
        "transport": binding.transport,
    });
    if let Some(obj) = live_dispatch_payload.as_object_mut() {
        binding.telemetry.write_to_json_object(obj, None);
    }
    let _ = state
        .store
        .append_audit_event(
            workspace_id,
            run_id,
            Some(parent_task_id),
            Some(&agent_id),
            "task.decompose_dispatched",
            "system",
            live_dispatch_payload,
        )
        .await;

    let (events_tx, events_rx) = mpsc::channel(32);
    let runtime_telemetry = Arc::new(tokio::sync::Mutex::new(RuntimeTelemetryState::new(
        binding.telemetry.clone(),
    )));
    let events_handle = spawn_adapter_event_relay(
        state.store.clone(),
        workspace_id.to_string(),
        run_id.map(ToString::to_string),
        parent_task_id.to_string(),
        agent_id.clone(),
        "decomposing",
        TelemetryRelayContext {
            transport: binding.transport,
            shared: runtime_telemetry.clone(),
            sync_agent_metadata: false,
            job_ids: vec![job_id.to_string()],
        },
        false,
        events_rx,
    );
    let prompt_for_usage = effective_prompt.clone();
    let step_id_for_usage = format!("decompose-{}", short_id(parent_task_id));
    let ctx = ExecutionContext {
        workspace_id: workspace_id.to_string(),
        run_id: run_id.map(ToString::to_string),
        step_id: step_id_for_usage.clone(),
        agent_id: agent_id.clone(),
        task: parent.clone(),
        workspace_root: workspace_root.to_path_buf(),
        working_dir: workspace_root.to_path_buf(),
        mcp_server_url: Some(format!("http://127.0.0.1:{}/mcp", state.http_port)),
        prompt: effective_prompt.clone(),
        system_prompt: effective_sys_prompt,
        session_continuation: None,
        cache_key: Some(format!(
            "lokiro:{workspace_id}:ctx:{}",
            prefix_bundle.workspace_prefix_hash
        )),
        conversation_history: Vec::new(),
        model: binding.telemetry.adapter_model.clone(),
        effort: binding.effort,
        approval_handler: None,
        metadata: parent.metadata.clone(),
    };

    let outcome = match adapter.execute(ctx, events_tx).await {
        Ok(outcome) => {
            let _ = events_handle.await;
            outcome
        }
        Err(err) => {
            let _ = events_handle.await;
            let (err_telemetry, conv_id) = {
                let guard = runtime_telemetry.lock().await;
                (guard.telemetry.clone(), guard.conversation_id.clone())
            };
            let mut fail_payload = json!({
                "provider": binding.provider,
                "transport": binding.transport,
                "conversation_id": conv_id,
                "error": err.to_string(),
            });
            if let Some(obj) = fail_payload.as_object_mut() {
                err_telemetry.write_to_json_object(obj, conv_id.as_deref());
            }
            let _ = state
                .store
                .append_audit_event(
                    workspace_id,
                    run_id,
                    Some(parent_task_id),
                    Some(&agent_id),
                    "task.decompose_failed",
                    &format!("agent:{agent_id}"),
                    fail_payload,
                )
                .await;
            return Err(err);
        }
    };

    let (final_telemetry, conv_id) = {
        let mut guard = runtime_telemetry.lock().await;
        guard.merge_outcome(&outcome);
        (guard.telemetry.clone(), guard.conversation_id.clone())
    };
    let effective_model = final_telemetry.effective_model.clone();

    record_step_usage(
        state,
        workspace_id,
        run_id,
        Some(parent_task_id),
        Some(&step_id_for_usage),
        Some(&agent_id),
        binding.provider,
        binding.transport,
        effective_model.as_deref(),
        "decomposing",
        &prompt_for_usage,
        &outcome,
    )
    .await;

    finalize_decompose_outcome(FinalizeDecomposeParams {
        state,
        workspace_id,
        run_id,
        parent: &parent,
        agent_id: &agent_id,
        provider: binding.provider,
        transport: binding.transport,
        telemetry: &final_telemetry,
        conversation_id: conv_id,
        summary: outcome.summary,
        prompt_text: Some(effective_prompt),
        system_prefix: Some(system_prefix),
        prefix_sha256: Some(prefix_bundle.prefix_sha256),
        seen_doc_versions: decompose_seen_doc_versions,
        existing_children_ids,
        target_count,
        recovered: false,
    })
    .await
}

struct FinalizeDecomposeParams<'a> {
    state: &'a AppState,
    workspace_id: &'a str,
    run_id: Option<&'a str>,
    parent: &'a TaskNode,
    agent_id: &'a str,
    provider: AgentProvider,
    transport: AgentTransport,
    telemetry: &'a ModelTelemetrySpec,
    conversation_id: Option<String>,
    summary: String,
    prompt_text: Option<String>,
    system_prefix: Option<String>,
    prefix_sha256: Option<String>,
    seen_doc_versions: BTreeMap<String, i64>,
    existing_children_ids: HashSet<String>,
    target_count: usize,
    recovered: bool,
}

async fn finalize_decompose_outcome(
    params: FinalizeDecomposeParams<'_>,
) -> LokiroResult<DecomposeTaskOutcome> {
    let FinalizeDecomposeParams {
        state,
        workspace_id,
        run_id,
        parent,
        agent_id,
        provider,
        transport,
        telemetry,
        conversation_id,
        summary,
        prompt_text,
        system_prefix,
        prefix_sha256,
        seen_doc_versions,
        existing_children_ids,
        target_count,
        recovered,
    } = params;

    let parent_task_id = parent.id.as_str();
    let effective_model = telemetry.effective_model.clone();
    let mut created_tasks = Vec::new();
    let mut created_edges = Vec::new();

    // Check if the live agent already created child tasks via MCP `task_create_subtask`.
    let all_tasks_after = state.store.list_tasks(workspace_id, None).await?;
    let all_edges_after = state.store.list_edges(workspace_id).await?;
    for t in all_tasks_after {
        if t.parent_task_id.as_deref() == Some(parent_task_id)
            && t.status != TaskStatus::Cancelled
            && !existing_children_ids.contains(&t.id)
        {
            if let Some(edge) = all_edges_after
                .iter()
                .find(|e| e.from_task_id == parent_task_id && e.to_task_id == t.id)
            {
                created_edges.push(edge.clone());
            }
            created_tasks.push(t);
        }
    }

    // If the live agent returned JSON subtasks instead of calling MCP directly, persist them safely.
    if created_tasks.is_empty() && !summary.trim().is_empty() && target_count > 0 {
        let parsed = parse_planned_subtasks(&summary);
        for spec in parsed.into_iter().take(target_count) {
            if spec.title.trim().is_empty() {
                continue;
            }
            let mut child_meta = serde_json::Map::new();
            for key in ["model", "effort", "connector_profile_id", "runtime_hint"] {
                if let Some(val) = parent.metadata.get(key) {
                    child_meta.insert(key.to_string(), val.clone());
                }
            }
            child_meta.insert(
                "decomposed_by".to_string(),
                Value::String("top_down_planner".to_string()),
            );

            let res = match state
                .store
                .create_subtask(CreateSubtaskInput {
                    workspace_id: workspace_id.to_string(),
                    parent_task_id: parent_task_id.to_string(),
                    title: spec.title,
                    description: spec.description,
                    created_by_type: TaskAuthorType::Agent,
                    created_by_id: agent_id.to_string(),
                    priority: spec.priority.or(Some(parent.priority)),
                    isolation_mode: Some(match spec.isolation_mode {
                        Some(IsolationMode::ReadOnly) => IsolationMode::ReadOnly,
                        _ => IsolationMode::GitWorktree,
                    }),
                    approval_policy: Some(ApprovalPolicy::OnComplete),
                    write_scope: if spec.write_scope.is_empty() {
                        parent.write_scope.clone()
                    } else {
                        spec.write_scope
                    },
                    read_scope: spec.read_scope,
                    preferred_provider: parent.preferred_provider,
                    edge_kind: Some(EdgeKind::HardDependency),
                    metadata: Some(Value::Object(child_meta)),
                })
                .await
            {
                Ok(r) => r,
                Err(err) => {
                    let mut fail_payload = json!({
                        "provider": provider,
                        "transport": transport,
                        "conversation_id": conversation_id,
                        "error": err.to_string(),
                    });
                    if let Some(obj) = fail_payload.as_object_mut() {
                        telemetry.write_to_json_object(obj, conversation_id.as_deref());
                    }
                    let _ = state
                        .store
                        .append_audit_event(
                            workspace_id,
                            run_id,
                            Some(parent_task_id),
                            Some(agent_id),
                            "task.decompose_failed",
                            &format!("agent:{agent_id}"),
                            fail_payload,
                        )
                        .await;
                    return Err(err);
                }
            };
            created_tasks.push(res.task);
            created_edges.push(res.edge);
        }
    }

    // Persist decomposition understanding & conversation ID onto parent and all newly created subtasks.
    let mut parent_patch = vec![("decomposition_summary", json!(summary))];
    if let Some(ref cid) = conversation_id {
        parent_patch.push(("decomposition_conversation_id", json!(cid)));
        parent_patch.push(("shared_conversation_id", json!(cid)));
        parent_patch.push(("shared_conversation_provider", json!(provider.as_str())));
        parent_patch.push(("shared_conversation_transport", json!(transport.as_str())));
    }
    merge_task_metadata(state, parent_task_id, &parent_patch).await;

    let sibling_ids: Vec<String> = created_tasks.iter().map(|t| t.id.clone()).collect();
    for ct in &mut created_tasks {
        let mut child_patch = vec![
            ("decomposition_summary", json!(summary)),
            ("inherited_parent_title", json!(parent.title)),
            ("inherited_parent_description", json!(parent.description)),
            ("shared_context_group", json!(parent_task_id)),
            ("sibling_task_ids", json!(sibling_ids)),
        ];
        for key in ["model", "effort", "connector_profile_id", "runtime_hint"] {
            if !ct.metadata.get(key).is_some_and(|v| !v.is_null())
                && let Some(val) = parent.metadata.get(key)
            {
                child_patch.push((key, val.clone()));
            }
        }
        if let Some(ref cid) = conversation_id {
            child_patch.push(("parent_conversation_id", json!(cid)));
            child_patch.push(("shared_conversation_id", json!(cid)));
            child_patch.push(("shared_conversation_provider", json!(provider.as_str())));
            child_patch.push(("shared_conversation_transport", json!(transport.as_str())));
        }
        merge_task_metadata(state, &ct.id, &child_patch).await;
        if let Ok(refreshed) = state.store.get_task(&ct.id).await {
            *ct = refreshed;
        }
    }

    if let Some(ref cid) = conversation_id {
        let mut turns = Vec::new();
        if let Some(pt) = prompt_text {
            append_session_turn_bounded(&mut turns, pt, summary.clone());
        }
        let session = SharedConversationSession {
            conversation_id: cid.clone(),
            provider,
            transport,
            model: effective_model.clone(),
            turns,
            frozen_system_prompt: system_prefix,
            prefix_sha256,
            seen_doc_versions,
            seen_message_ids: Vec::new(),
            seen_handoff_fingerprints: BTreeMap::new(),
            seen_supplement_count: 0,
            seen_task_ids: vec![parent_task_id.to_string()],
        };
        save_shared_session(&state.store, &format!("ws:{workspace_id}"), parent_task_id, &session)
            .await;
        if let Some(rid) = run_id {
            save_shared_session(&state.store, rid, parent_task_id, &session).await;
        }
    }

    let final_count = state
        .store
        .count_task_children(workspace_id, parent_task_id)
        .await?;
    let remaining_child_slots = MAX_CHILDREN_PER_PARENT.saturating_sub(final_count);

    let mut completed_payload = json!({
        "provider": provider,
        "transport": transport,
        "conversation_id": conversation_id,
        "created_count": created_tasks.len(),
        "remaining_child_slots": remaining_child_slots,
        "summary": summary,
        "recovered": recovered,
    });
    if let Some(obj) = completed_payload.as_object_mut() {
        telemetry.write_to_json_object(obj, conversation_id.as_deref());
    }
    let _ = state
        .store
        .append_audit_event(
            workspace_id,
            run_id,
            Some(parent_task_id),
            Some(agent_id),
            "task.decompose_completed",
            &format!("agent:{agent_id}"),
            completed_payload,
        )
        .await;

    Ok(DecomposeTaskOutcome {
        parent_task_id: parent_task_id.to_string(),
        created_tasks,
        created_edges,
        remaining_child_slots,
        summary,
    })
}

#[allow(clippy::too_many_arguments)]
async fn record_step_usage(
    state: &AppState,
    workspace_id: &str,
    run_id: Option<&str>,
    task_id: Option<&str>,
    step_id: Option<&str>,
    agent_id: Option<&str>,
    provider: AgentProvider,
    transport: AgentTransport,
    model_hint: Option<&str>,
    phase: &str,
    prompt: &str,
    outcome: &lokiro_runtime::ExecutionOutcome,
) {
    let mut stats: LlmUsageStats = outcome.usage.clone().unwrap_or_else(|| {
        let est_in = (estimate_tokens(prompt) as u64).max(1);
        let est_out = (estimate_tokens(&outcome.summary) as u64).max(1);
        LlmUsageStats {
            model: model_hint.map(ToString::to_string),
            input_tokens: est_in,
            output_tokens: est_out,
            context_used_tokens: Some(est_in.saturating_add(est_out)),
            estimated: true,
            ..Default::default()
        }
    });

    let resolved_model = stats
        .model
        .take()
        .or_else(|| {
            outcome
                .raw_output
                .as_ref()
                .and_then(|v| {
                    v.get("effective_model")
                        .or_else(|| v.get("resolved_model"))
                        .or_else(|| v.get("model"))
                        .and_then(Value::as_str)
                })
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        })
        .or_else(|| {
            model_hint
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        })
        .unwrap_or_else(|| provider.as_str().to_string());

    // When AntigravityConversation finishes and local transcript turns exist, upsert those exact
    // turns first and skip writing a redundant coarse fallback estimate.
    if transport == AgentTransport::AntigravityConversation
        && let Some(conv_id) = outcome
            .raw_output
            .as_ref()
            .and_then(|v| v.get("conversation_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        let binding = crate::telemetry_sync::ConversationBinding {
            workspace_id: workspace_id.to_string(),
            primary_task_id: task_id.map(ToString::to_string),
            candidate_task_ids: task_id.map(|t| vec![t.to_string()]).unwrap_or_default(),
            run_id: run_id.map(ToString::to_string),
            agent_id: agent_id.map(ToString::to_string),
            phase: phase.to_string(),
            fallback_model: Some(resolved_model.clone()),
        };
        if crate::telemetry_sync::sync_single_antigravity_conversation(
            &state.store,
            conv_id,
            &binding,
        )
        .await
            > 0
        {
            return;
        }
    }

    let record = LlmUsageRecord {
        id: String::new(),
        workspace_id: workspace_id.to_string(),
        run_id: run_id.map(ToString::to_string),
        task_id: task_id.map(ToString::to_string),
        step_id: step_id.map(ToString::to_string),
        agent_id: agent_id.map(ToString::to_string),
        provider,
        transport,
        model: resolved_model,
        phase: phase.to_string(),
        input_tokens: stats.input_tokens,
        cache_read_tokens: stats.cache_read_tokens,
        cache_write_tokens: stats.cache_write_tokens,
        output_tokens: stats.output_tokens,
        thinking_tokens: stats.thinking_tokens,
        context_window: stats.context_window,
        context_used_tokens: stats.context_used_tokens,
        ttft_ms: stats.ttft_ms,
        streaming_ms: stats.streaming_ms,
        duration_ms: stats.duration_ms,
        tool_calls_count: stats.tool_calls_count,
        tool_exec_ms: stats.tool_exec_ms,
        cost_usd: None,
        cache_savings_usd: None,
        estimated: stats.estimated,
        metadata: json!({
            "changed_files_count": outcome.changed_files.len(),
        }),
        created_at: Utc::now(),
    };

    if let Err(err) = state.store.record_llm_usage(record).await {
        tracing::warn!(error = %err, "failed to record step LLM usage telemetry");
    }
}

/// Structured AI conclusion summary stored in `approvals.payload_json["ai_summary"]`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalAiSummary {
    pub conclusion: String,
    #[serde(default)]
    pub highlights: Vec<String>,
    #[serde(default)]
    pub verification: String,
    #[serde(default)]
    pub risks: Vec<String>,
    pub recommendation: String,
    #[serde(default)]
    pub recommendation_reason: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub model: String,
    pub generated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SubmitApprovalSummaryInput {
    pub conclusion: String,
    #[serde(default)]
    pub highlights: Vec<String>,
    #[serde(default)]
    pub verification: Option<String>,
    #[serde(default)]
    pub risks: Vec<String>,
    #[serde(default)]
    pub recommendation: Option<String>,
    #[serde(default)]
    pub recommendation_reason: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
}

fn normalize_recommendation(raw: Option<&str>) -> String {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("approve" | "approved" | "accept") => "approve".to_string(),
        Some("reject" | "rejected" | "decline") => "reject".to_string(),
        Some("continue" | "supplement" | "revise" | "request_changes") => "continue".to_string(),
        _ => "approve".to_string(),
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let prefix: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

fn extract_json_object_str(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        return Some(trimmed);
    }
    if let Some(start) = trimmed.find("```json") {
        let rest = &trimmed[start + 7..];
        if let Some(end) = rest.find("```") {
            let inner = rest[..end].trim();
            if inner.starts_with('{') && inner.ends_with('}') {
                return Some(inner);
            }
        }
    }
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    (end > start).then_some(&trimmed[start..=end])
}

fn extract_fallback_fields(
    approval: &ApprovalRequest,
    language: &str,
    linked_task: Option<&TaskNode>,
    diff_summary: Option<&str>,
) -> (String, Vec<String>, String, Vec<String>, String, String) {
    let is_en = language.eq_ignore_ascii_case("en");
    let raw_handoff = approval
        .payload
        .get("handoff_summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let d = approval.description.trim();
            (!d.is_empty()).then_some(d)
        })
        .unwrap_or(approval.title.as_str());

    let conclusion = truncate_chars(
        raw_handoff
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or(approval.title.as_str()),
        220,
    );

    let mut highlights = Vec::new();
    for line in raw_handoff.lines() {
        let cleaned = line.trim().trim_start_matches(['-', '*', '•', ' ']).trim();
        if cleaned.len() >= 12 && highlights.len() < 4 && !highlights.iter().any(|h| h == cleaned) {
            highlights.push(truncate_chars(cleaned, 140));
        }
    }
    if highlights.is_empty()
        && let Some(t) = linked_task
    {
        highlights.push(if is_en {
            format!("Task: {}", t.title)
        } else {
            format!("关联任务：{}", t.title)
        });
    }

    let lower_all = format!("{raw_handoff}\n{}", diff_summary.unwrap_or_default()).to_ascii_lowercase();
    let verification = if let Some(line) = raw_handoff.lines().find(|l| {
        let ll = l.to_ascii_lowercase();
        ll.contains("test")
            || ll.contains("passed")
            || ll.contains("clippy")
            || ll.contains("typecheck")
            || ll.contains("build")
            || l.contains("通过")
            || l.contains("验证")
    }) {
        truncate_chars(line, 180)
    } else if let Some(diff) = diff_summary.map(str::trim).filter(|s| !s.is_empty()) {
        let line_count = diff.lines().count();
        if is_en {
            format!("Diff captured ({line_count} lines); no explicit test output detected.")
        } else {
            format!("已捕获代码变更（{line_count} 行）；正文未包含显式测试结果。")
        }
    } else if is_en {
        "No explicit test or verification log mentioned.".to_string()
    } else {
        "未在交付文本中检测到明确的测试/构建验证记录。".to_string()
    };

    let mut risks = Vec::new();
    let looks_like_echo = raw_handoff.starts_with("You are executing Lokiro workflow task")
        || raw_handoff.len() < 30;
    if looks_like_echo {
        risks.push(if is_en {
            "Agent handoff summary appears incomplete or echoes task prompt."
        } else {
            "交付内容过短或疑似回显提示词，建议确认实际产出。"
        }
        .to_string());
    }
    if lower_all.contains("fail") || lower_all.contains("error") || lower_all.contains("panic") {
        risks.push(if is_en {
            "Failure or error keywords detected in payload."
        } else {
            "交付文本中出现失败/错误关键词，请重点核对。"
        }
        .to_string());
    }

    let (recommendation, reason) = if looks_like_echo || !risks.is_empty() {
        (
            "continue".to_string(),
            if is_en {
                "Recommend reviewing details or requesting a supplemental pass before final approval."
            } else {
                "建议补充具体验收/修改要求后继续推进，或核对原始详情。"
            }
            .to_string(),
        )
    } else {
        (
            "approve".to_string(),
            if is_en {
                "Deliverable summary is clear with no obvious blockers."
            } else {
                "交付结论清晰且未发现明显阻塞风险，可确认批准。"
            }
            .to_string(),
        )
    };

    (
        conclusion,
        highlights,
        verification,
        risks,
        recommendation,
        reason,
    )
}

fn parse_ai_summary_from_output(
    raw_output: &str,
    approval: &ApprovalRequest,
    language: &str,
    linked_task: Option<&TaskNode>,
    diff_summary: Option<&str>,
    provider: &str,
    model: &str,
    now_str: &str,
) -> ApprovalAiSummary {
    let (fb_conc, fb_high, fb_ver, fb_risk, fb_rec, fb_reason) =
        extract_fallback_fields(approval, language, linked_task, diff_summary);

    if let Some(json_slice) = extract_json_object_str(raw_output)
        && let Ok(v) = serde_json::from_str::<Value>(json_slice)
        && let Some(conc) = v
            .get("conclusion")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        let highlights = v
            .get("highlights")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
            })
            .filter(|v| !v.is_empty())
            .unwrap_or(fb_high);
        let verification = v
            .get("verification")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or(fb_ver);
        let risks = v
            .get("risks")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or(fb_risk);
        let recommendation = normalize_recommendation(v.get("recommendation").and_then(Value::as_str));
        let recommendation_reason = v
            .get("recommendation_reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or(fb_reason);
        return ApprovalAiSummary {
            conclusion: conc.to_string(),
            highlights,
            verification,
            risks,
            recommendation,
            recommendation_reason,
            provider: provider.to_string(),
            model: model.to_string(),
            generated_at: now_str.to_string(),
        };
    }

    let trimmed = raw_output.trim();
    let is_generic_conv_msg = trimmed.is_empty()
        || trimmed.starts_with("Antigravity conversation ")
        || trimmed.starts_with("You are summarizing ");
    ApprovalAiSummary {
        conclusion: if is_generic_conv_msg {
            fb_conc
        } else {
            truncate_chars(trimmed, 420)
        },
        highlights: fb_high,
        verification: fb_ver,
        risks: fb_risk,
        recommendation: fb_rec,
        recommendation_reason: fb_reason,
        provider: provider.to_string(),
        model: model.to_string(),
        generated_at: now_str.to_string(),
    }
}

/// Persists an externally submitted structured summary (e.g., from Antigravity conversation callback).
pub async fn submit_approval_summary(
    state: &AppState,
    approval_id: &str,
    input: SubmitApprovalSummaryInput,
) -> LokiroResult<(ApprovalRequest, ApprovalAiSummary)> {
    let conclusion = input.conclusion.trim();
    if conclusion.is_empty() {
        return Err(LokiroError::Validation(
            "summary conclusion cannot be empty".to_string(),
        ));
    }
    let summary = ApprovalAiSummary {
        conclusion: conclusion.to_string(),
        highlights: input
            .highlights
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        verification: input.verification.unwrap_or_default().trim().to_string(),
        risks: input
            .risks
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        recommendation: normalize_recommendation(input.recommendation.as_deref()),
        recommendation_reason: input
            .recommendation_reason
            .unwrap_or_default()
            .trim()
            .to_string(),
        provider: input
            .provider
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "antigravity".to_string()),
        model: input
            .model
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_ANTIGRAVITY_MODEL.to_string()),
        generated_at: Utc::now().to_rfc3339(),
    };
    let updated = state
        .store
        .update_approval_ai_summary(
            approval_id,
            serde_json::to_value(&summary).map_err(|e| LokiroError::Internal(e.to_string()))?,
        )
        .await?;
    Ok((updated, summary))
}

/// Summarizes an approval item using the selected/configured model (or fast local fallback when
/// running in mock/offline mode) and caches the result on `approvals.payload["ai_summary"]`.
pub async fn summarize_approval_with_model(
    state: &AppState,
    approval_id: &str,
    override_cfg: Option<&OrchestratorModelOverride>,
    language: Option<&str>,
    use_mock: bool,
) -> LokiroResult<(ApprovalRequest, ApprovalAiSummary)> {
    let started_at = Utc::now();
    let approval = state.store.get_approval(approval_id).await?;
    let workspace = state.store.get_workspace(&approval.workspace_id).await?;
    let workspace_root = Path::new(&workspace.root_path);
    let lang = language.unwrap_or("zh");

    let linked_task = if let Some(ref tid) = approval.task_id {
        state.store.get_task(tid).await.ok()
    } else {
        None
    };

    let run_step = if let (Some(rid), Some(tid)) = (&approval.run_id, &approval.task_id) {
        state
            .store
            .list_run_steps(rid)
            .await
            .ok()
            .and_then(|steps| steps.into_iter().find(|s| s.task_id == *tid))
    } else {
        None
    };

    let proposal_detail = if let Some(pid) = approval.payload.get("proposal_id").and_then(Value::as_str) {
        state.store.get_context_proposal(pid).await.ok()
    } else {
        None
    };

    let diff_summary = approval
        .payload
        .get("diff_summary")
        .and_then(Value::as_str)
        .or_else(|| run_step.as_ref().and_then(|s| s.diff_summary.as_deref()))
        .or_else(|| proposal_detail.as_ref().map(|p| p.diff_summary.as_str()));

    let synthetic_task = TaskNode {
        id: format!("summarize-{}", short_id(approval_id)),
        workspace_id: workspace.id.clone(),
        title: format!("Summarize Approval: {}", approval.title),
        description: String::new(),
        status: TaskStatus::Ready,
        priority: 0,
        isolation_mode: IsolationMode::SharedLock,
        approval_policy: ApprovalPolicy::None,
        discovery_policy: Default::default(),
        write_scope: Vec::new(),
        read_scope: Vec::new(),
        context_doc_ids: Vec::new(),
        assigned_agent_id: None,
        preferred_provider: override_cfg.and_then(|o| o.provider),
        created_by_type: TaskAuthorType::Human,
        created_by_id: "human_director".to_string(),
        parent_task_id: None,
        kanban_column: "ready".to_string(),
        position_x: 0.0,
        position_y: 0.0,
        version: 1,
        metadata: Value::Object(Default::default()),
        created_at: started_at,
        updated_at: started_at,
    };

    let effective_override = override_cfg.cloned().unwrap_or_default();

    let binding = resolve_live_binding(
        state,
        &workspace.id,
        workspace_root,
        &synthetic_task,
        Some(&effective_override),
    )
    .await;

    let now_str = Utc::now().to_rfc3339();
    if use_mock || binding.provider == AgentProvider::Mock || binding.adapter.is_none() {
        let model_label = if use_mock {
            "local-summarizer".to_string()
        } else {
            binding
                .model
                .clone()
                .unwrap_or_else(|| "local-fallback".to_string())
        };
        let summary = parse_ai_summary_from_output(
            "",
            &approval,
            lang,
            linked_task.as_ref(),
            diff_summary,
            if use_mock { "mock" } else { "local_fallback" },
            &model_label,
            &now_str,
        );
        let updated = state
            .store
            .update_approval_ai_summary(
                approval_id,
                serde_json::to_value(&summary).map_err(|e| LokiroError::Internal(e.to_string()))?,
            )
            .await?;
        return Ok((updated, summary));
    }

    let Some(adapter) = binding.adapter else {
        unreachable!("checked above")
    };

    let handoff_text = approval
        .payload
        .get("handoff_summary")
        .and_then(Value::as_str)
        .or_else(|| run_step.as_ref().and_then(|s| s.handoff_summary.as_deref()))
        .unwrap_or("");

    let lang_instruction = if lang.eq_ignore_ascii_case("en") {
        "Write all summary strings in concise, natural English."
    } else {
        "请使用简洁清晰的中文输出所有字段内容。"
    };
    let callback_note = if binding.transport == AgentTransport::AntigravityConversation {
        format!(
            "\nIMPORTANT (Antigravity Conversation Mode): `ConversationService` only preserves a short text summary, so if you have local HTTP access, POST your JSON object to `http://127.0.0.1:{}/api/v1/approvals/{approval_id}/summary` (`Content-Type: application/json`), AND return the final JSON or concise conclusion in your final response.",
            state.http_port
        )
    } else {
        String::new()
    };

    let static_system_prompt = format!(
        "You are reviewing a Lokiro Human-in-the-Loop approval item to give the Human Director a clear final conclusion.\n\
         {lang_instruction}\n\
         Do NOT modify repository files or run destructive commands.\n\n\
         Return STRICT JSON matching this schema:\n\
         {{\"conclusion\": \"1-2 sentence final conclusion\", \"highlights\": [\"key change 1\", \"key change 2\"], \"verification\": \"test/build status\", \"risks\": [\"any missing check or risk\"], \"recommendation\": \"approve|continue|reject\", \"recommendation_reason\": \"why\"}}"
    );

    let mut filtered_payload = approval.payload.clone();
    if let Some(obj) = filtered_payload.as_object_mut() {
        obj.remove("handoff_summary");
        obj.remove("diff_summary");
        obj.remove("ai_summary");
    }
    let raw_payload_section = if filtered_payload.is_null()
        || filtered_payload
            .as_object()
            .is_some_and(|m| m.is_empty())
    {
        String::new()
    } else {
        let pretty = serde_json::to_string_pretty(&filtered_payload)
            .map_err(|e| LokiroError::Internal(e.to_string()))?;
        format!("\n\n## Raw Payload\n{}", truncate_chars(&pretty, 2000))
    };

    let handoff_section = if handoff_text.trim().is_empty() {
        String::new()
    } else {
        format!(
            "\n\n## Handoff Summary\n{}",
            truncate_chars(handoff_text, 2500)
        )
    };
    let diff_section = match diff_summary.map(str::trim).filter(|s| !s.is_empty()) {
        Some(diff) => format!("\n\n## Diff Summary\n{}", truncate_chars(diff, 2000)),
        None => String::new(),
    };

    let prompt = format!(
        "## Approval Metadata\n\
         Approval ID: `{approval_id}`\n\
         Kind: `{:?}`\n\
         Title: {title}\n\
         Task: {task_title}\n\
         Agent: {agent_id}\n\n\
         ## Description\n\
         {desc}{handoff_section}{diff_section}{raw_payload_section}{callback_note}",
        approval.kind,
        title = approval.title,
        task_title = linked_task
            .as_ref()
            .map(|t| t.title.as_str())
            .unwrap_or("(none)"),
        agent_id = approval.agent_id.as_deref().unwrap_or("(none)"),
        desc = truncate_chars(&approval.description, 2500),
    );

    let (events_tx, _events_rx) = mpsc::channel(32);
    let step_id = format!("summarize-{}", short_id(approval_id));
    let model_hint = binding.model.clone();
    let prompt_for_usage = format!("{static_system_prompt}\n\n{prompt}");
    let ctx = ExecutionContext {
        workspace_id: workspace.id.clone(),
        run_id: approval.run_id.clone(),
        step_id: step_id.clone(),
        agent_id: "approval-summarizer".to_string(),
        task: synthetic_task,
        workspace_root: workspace_root.to_path_buf(),
        working_dir: workspace_root.to_path_buf(),
        mcp_server_url: None,
        prompt: prompt.clone(),
        system_prompt: Some(static_system_prompt),
        session_continuation: None,
        cache_key: Some(format!("lokiro:{}:approval-summary:{lang}", workspace.id)),
        conversation_history: Vec::new(),
        model: binding.model.clone(),
        effort: binding.effort,
        approval_handler: None,
        metadata: Value::Object(Default::default()),
    };

    let outcome = adapter.execute(ctx, events_tx).await?;
    record_step_usage(
        state,
        &workspace.id,
        approval.run_id.as_deref(),
        approval.task_id.as_deref(),
        Some(&step_id),
        Some("approval-summarizer"),
        binding.provider,
        binding.transport,
        model_hint.as_deref(),
        "approval_summary",
        &prompt_for_usage,
        &outcome,
    )
    .await;

    // Check if live Antigravity agent already POSTed structured summary via /summary callback.
    let latest_approval = state.store.get_approval(approval_id).await?;
    if let Some(cb_val) = latest_approval.payload.get("ai_summary")
        && let Ok(mut cb_summary) = serde_json::from_value::<ApprovalAiSummary>(cb_val.clone())
        && let Ok(cb_ts) = chrono::DateTime::parse_from_rfc3339(&cb_summary.generated_at)
        && cb_ts.with_timezone(&Utc) >= started_at
    {
        if cb_summary.provider.is_empty() {
            cb_summary.provider = binding.provider.as_str().to_string();
        }
        if cb_summary.model.is_empty() {
            cb_summary.model = binding
                .model
                .clone()
                .unwrap_or_else(|| binding.provider.as_str().to_string());
        }
        return Ok((latest_approval, cb_summary));
    }

    let eff_model = outcome
        .raw_output
        .as_ref()
        .and_then(|v| {
            v.get("effective_model")
                .or_else(|| v.get("resolved_model"))
                .and_then(Value::as_str)
        })
        .map(ToString::to_string)
        .or(binding.model)
        .unwrap_or_else(|| binding.provider.as_str().to_string());

    let summary = parse_ai_summary_from_output(
        &outcome.summary,
        &approval,
        lang,
        linked_task.as_ref(),
        diff_summary,
        binding.provider.as_str(),
        &eff_model,
        &Utc::now().to_rfc3339(),
    );

    let updated = state
        .store
        .update_approval_ai_summary(
            approval_id,
            serde_json::to_value(&summary).map_err(|e| LokiroError::Internal(e.to_string()))?,
        )
        .await?;
    Ok((updated, summary))
}
