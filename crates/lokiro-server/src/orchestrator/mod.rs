//! Background orchestrator loop, lease TTL reaper, approval bridge relay, and mock worker dispatcher.

pub(super) use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
pub(super) use std::path::{Path, PathBuf};
pub(super) use std::sync::{Arc, Mutex as StdMutex, OnceLock};
pub(super) use std::time::{Duration, UNIX_EPOCH};

pub(super) use chrono::Utc;
pub(super) use serde::{Deserialize, Serialize};
pub(super) use serde_json::{Value, json};
pub(super) use tokio::process::Command;
pub(super) use tokio::sync::{Semaphore, broadcast, mpsc};
pub(super) use tokio::task::{JoinHandle, JoinSet};
pub(super) use uuid::Uuid;

pub(super) use lokiro_core::{
    AgentInfo, AgentProvider, AgentStatus, AgentTransport, AncestorContextSlice, ApprovalKind, ApprovalPolicy, ApprovalRequest, ApprovalStatus, AuditEvent, CompileOptions, CompiledPlan,
    DiscussionChannel, DiscussionMessage, EdgeKind, IsolationMode, LlmUsageRecord, LlmUsageStats, LokiroError, LokiroResult, MAX_CHILDREN_PER_PARENT, MasterContextDoc, PatchStatus,
    ReasoningEffort, SenderType, SiblingTaskSlice, SubagentAssistPolicy, TaskAuthorType, TaskEdge, TaskNode, TaskStatus, UpstreamHandoffSlice, build_context_packet, compile_workflow_with_docs,
    compiler::scopes_overlap, default_context_window, estimate_tokens, policy::{allowed_channels, allowed_peers}, read_nonempty_json_str, sha256_hex, short_sha256, truncate_text_bounded, truncate_to_token_budget,
};
pub(super) use lokiro_store::{ CreateSubtaskInput, PendingWorktreeMergeRecord, RunDispatchMode, RunRuntimeState, RuntimeJob, RuntimeJobKind, RuntimeJobStatus, SharedSessionRecord, TaskUpdatePatch, WorktreeConflictStatus, WorktreeMergeConflictRecord };
pub(super) use lokiro_runtime::{
    AdapterEvent, AntigravityCliAdapter, AntigravityConnector, AntigravityConversationAdapter, ApprovalBridge, BoxFuture, CodexApiAdapter, CodexAppServerAdapter, CodexExecAdapter,
    ConversationTurn, DEFAULT_ANTIGRAVITY_MODEL, DEFAULT_CODEX_API_MODEL, DEFAULT_GEMINI_MODEL, ExecutionContext, GeminiApiAdapter, MergeConflictDetails, MergeWorktreeOutcome,
    MockAgentAdapter, MockAgentConfig, MockRuntimeCallbacks, RuntimeAdapter, SessionContinuation, WorktreeInfo, find_antigravity_model_preset, find_binary_in_path, resolve_git_binary, short_id,
};

pub(super) use crate::state::{ AppState, OrchestratorCommand, OrchestratorModelOverride, PendingWorktreeMerge, SharedConversationSession };

/// Default interval for sweeping expired file leases and running the recovery watchdog (15 seconds).
pub const LEASE_REAPER_INTERVAL: Duration = Duration::from_secs(15);

/// Default interval for background Antigravity model catalog polling (`LOKIRO_ANTIGRAVITY_MODELS_POLL_SECS`).
pub const DEFAULT_ANTIGRAVITY_MODELS_POLL_INTERVAL: Duration = Duration::from_secs(60);

/// Reads the effective Antigravity model catalog background poll interval from
/// `LOKIRO_ANTIGRAVITY_MODELS_POLL_SECS` (default `60s`; `0` disables background polling).
pub fn antigravity_models_poll_interval_from_env() -> Option<Duration> {
    if let Ok(raw) = std::env::var("LOKIRO_ANTIGRAVITY_MODELS_POLL_SECS")
        && let Ok(secs) = raw.trim().parse::<u64>()
    {
        return if secs == 0 { None } else { Some(Duration::from_secs(secs)) };
    }
    Some(DEFAULT_ANTIGRAVITY_MODELS_POLL_INTERVAL)
}

/// Default maximum number of concurrent top-down task decompositions across branches/batches (`< 16`).
pub const MAX_PARALLEL_DECOMPOSES: usize = 12;

/// Reads the effective concurrent top-down decomposition limit from
/// `LOKIRO_MAX_PARALLEL_DECOMPOSES` (default `12`, clamped to `1..=15`).
pub fn max_parallel_decomposes_from_env() -> usize {
    std::env::var("LOKIRO_MAX_PARALLEL_DECOMPOSES")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map(|n| n.clamp(1, 15))
        .unwrap_or(MAX_PARALLEL_DECOMPOSES)
}

/// Maximum automatic crash/error recovery attempts per task/job before failing cleanly.
pub const MAX_RECOVERY_ATTEMPTS: u32 = 2;

pub(super) const MAX_STORED_TURN_CHARS: usize = 6_000;
pub(super) const MAX_SESSION_HISTORY_TOKENS: usize = 24_000;
pub(super) const MAX_HANDOFF_PROMPT_CHARS: usize = 2_000;
pub(super) const MAX_CHANNEL_MSG_CHARS: usize = 800;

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
    pub aborted_stalled_steps: usize,
    pub completed_empty_runs: usize,
    pub expired_approvals: usize,
}

impl RecoveryReport {
    pub(super) fn has_activity(&self) -> bool {
        self.reattached_decomposes > 0
            || self.finalized_decomposes > 0
            || self.retried_decomposes > 0
            || self.failed_decomposes > 0
            || self.reattached_steps > 0
            || self.reset_steps > 0
            || self.aborted_stalled_steps > 0
            || self.completed_empty_runs > 0
            || self.expired_approvals > 0
    }
}

mod context_cache;
mod decompose;
mod dialogue_triage;
mod live_exec;
mod merge_conflict;
mod mock_exec;
mod prompts;
mod recovery;
mod scheduler;
mod telemetry;
mod titles_summary;
mod todo_exec;
mod turbo_review;
mod worktree_gc;

pub use context_cache::*;
pub use decompose::*;
pub use dialogue_triage::*;
pub use crate::state::{ExecutionMode, IncrementalDialogueNote};
pub use prompts::build_cacheable_context_prefix;
pub use recovery::{recover_orchestrator_state, recover_run, recover_run_with_options};
pub use scheduler::*;
pub use titles_summary::{ ApprovalAiSummary, GenerateTaskTitleOutcome, SubmitApprovalSummaryInput, compact_readable_title, generate_concise_task_title, is_overly_long_task_title, submit_approval_summary, summarize_approval_with_model };
pub use todo_exec::{
    ExecutePersistedTodoOptions, TodoExecRequest, TodoExecResult, TodoWorkspaceExecContext,
    TodoWorkspaceTarget, execute_persisted_todo, execute_todo_in_workspace,
    resolve_todo_workspace_context,
};
pub use turbo_review::{ MAX_TURBO_REVISIONS_PER_TASK, TurboReviewDecision, evaluate_turbo_approval_decision };
pub use worktree_gc::{ WorkspaceWorktreeInfo, WorkspaceWorktreesInventory, WorktreeProtectionStatus, inspect_workspace_worktrees, prune_workspace_stale_worktrees, reap_stale_worktrees_all_workspaces, shutdown_orchestrator_and_store };
pub(crate) use live_exec::cleanup_worktree_checkpoints_for_tasks;
pub(crate) use merge_conflict::cleanup_orphaned_worktree_records;
pub(crate) use recovery::{clear_approval_merge_pending, mark_approval_merge_pending};
pub(crate) use telemetry::{enrich_audit_event, enrich_audit_events};

use live_exec::*;
use merge_conflict::*;
use mock_exec::*;
use prompts::*;
use recovery::*;
use telemetry::*;
use titles_summary::*;
use turbo_review::*;
use worktree_gc::cleanup_terminal_run_worktrees;

#[cfg(test)]
mod tests;

pub(super) async fn ensure_run_runtime_state(store: &lokiro_store::Store, run_id: &str, workspace_id: &str, dispatch_mode: RunDispatchMode) -> LokiroResult<RunRuntimeState> {
    if let Some(mut existing) = store.get_run_runtime_state(run_id).await? {
        if existing.dispatch_mode != dispatch_mode && dispatch_mode != RunDispatchMode::None {
            existing.dispatch_mode = dispatch_mode;
            existing.updated_at = Utc::now();
            return store.upsert_run_runtime_state(existing).await;
        }
        return Ok(existing);
    }
    store.upsert_run_runtime_state(RunRuntimeState {
            run_id: run_id.to_string(), workspace_id: workspace_id.to_string(), dispatch_mode, decomposing: false, override_provider: None, override_model: None, override_effort: None, recovery_attempts: 0, last_error: None, updated_at: Utc::now(),
        }).await
}

pub(super) async fn run_dispatch_mode(store: &lokiro_store::Store, run_id: &str) -> RunDispatchMode {
    store.get_run_runtime_state(run_id).await.ok().flatten().map(|s| s.dispatch_mode).unwrap_or(RunDispatchMode::None)
}

pub(super) async fn run_model_override(store: &lokiro_store::Store, run_id: &str) -> Option<OrchestratorModelOverride> {
    let rt = store.get_run_runtime_state(run_id).await.ok().flatten()?;
    if rt.override_provider.is_some()
        || rt.override_model.is_some()
        || rt.override_effort.is_some()
    { Some(OrchestratorModelOverride { provider: rt.override_provider, model: rt.override_model, effort: rt.override_effort }) } else { None }
}

pub(super) async fn is_run_decomposing(store: &lokiro_store::Store, run_id: &str) -> bool {
    store.get_run_runtime_state(run_id).await.ok().flatten().is_some_and(|s| s.decomposing)
}

pub(super) async fn persist_pending_worktree_merge(store: &lokiro_store::Store, item: &PendingWorktreeMerge) -> LokiroResult<()> {
    store.upsert_pending_worktree_merge(PendingWorktreeMergeRecord {
            run_id: item.run_id.clone(), task_id: item.task_id.clone(), repo_root: item.worktree.repo_root.to_string_lossy().to_string(),
            worktree_path: item.worktree.worktree_path.to_string_lossy().to_string(), branch: item.worktree.branch.clone(), target_branch: item.target_branch.clone(), created_at: Utc::now(),
        }).await
}

pub(super) fn record_to_pending_merge(rec: PendingWorktreeMergeRecord) -> PendingWorktreeMerge {
    PendingWorktreeMerge {
        worktree: WorktreeInfo { repo_root: std::path::PathBuf::from(rec.repo_root), worktree_path: std::path::PathBuf::from(rec.worktree_path), branch: rec.branch, base_ref: rec.target_branch.clone() },
        target_branch: rec.target_branch, run_id: rec.run_id, task_id: rec.task_id,
    }
}

pub(super) async fn peek_pending_worktree_merge_item(store: &lokiro_store::Store, run_id: &str, task_id: &str) -> Option<PendingWorktreeMerge> {
    store.get_pending_worktree_merge(run_id, task_id).await.ok().flatten().map(record_to_pending_merge)
}

pub(super) async fn take_pending_worktree_merge_item(store: &lokiro_store::Store, run_id: &str, task_id: &str) -> Option<PendingWorktreeMerge> {
    store.take_pending_worktree_merge(run_id, task_id).await.ok().flatten().map(record_to_pending_merge)
}

pub(super) async fn take_all_pending_worktree_merges_items(store: &lokiro_store::Store, run_id: &str) -> Vec<PendingWorktreeMerge> {
    store.take_all_pending_worktree_merges_for_run(run_id).await.unwrap_or_default().into_iter().map(record_to_pending_merge).collect()
}

pub(super) fn workspace_shared_scope(workspace_id: &str, run_id: Option<&str>) -> String { AppState::workspace_session_scope(workspace_id, run_id) }

pub(super) async fn load_workspace_shared_session(store: &lokiro_store::Store, workspace_id: &str, run_id: Option<&str>, parent_task_id: &str) -> Option<SharedConversationSession> {
    if let Some(rid) = run_id {
        let namespaced = workspace_shared_scope(workspace_id, Some(rid));
        if let Some(session) = load_shared_session(store, &namespaced, parent_task_id).await { return Some(session); }
        // Backward compatibility for runs persisted under un-namespaced `run_id`
        if let Some(session) = load_shared_session(store, rid, parent_task_id).await { return Some(session); }
    }
    load_shared_session(store, &workspace_shared_scope(workspace_id, None), parent_task_id).await
}

#[allow(dead_code)]
pub(super) async fn has_workspace_shared_session(store: &lokiro_store::Store, workspace_id: &str, run_id: &str, parent_task_id: &str) -> bool {
    let namespaced = workspace_shared_scope(workspace_id, Some(run_id));
    if store.has_shared_session(&namespaced, parent_task_id).await.unwrap_or(false)
    { return true; }
    if store.has_shared_session(run_id, parent_task_id).await.unwrap_or(false)
    { return true; }
    store.has_shared_session(&workspace_shared_scope(workspace_id, None), parent_task_id).await.unwrap_or(false)
}

pub(super) async fn save_workspace_shared_session(store: &lokiro_store::Store, workspace_id: &str, run_id: Option<&str>, parent_task_id: &str, session: &SharedConversationSession) {
    let ws_scope = workspace_shared_scope(workspace_id, None);
    save_shared_session(store, &ws_scope, parent_task_id, session).await;
    if let Some(rid) = run_id {
        let run_scope = workspace_shared_scope(workspace_id, Some(rid));
        save_shared_session(store, &run_scope, parent_task_id, session).await;
    }
}

pub(super) fn clear_exec_conversation_title_override(meta: &mut Value) {
    if let Some(obj) = meta.as_object_mut() { obj.remove("conversation_title"); obj.remove("force_conversation_title"); }
}

pub(super) async fn resolve_effective_host_workspace_root(state: &AppState) -> Option<String> {
    if let Some(ov) = state.antigravity_session_override.read().await.clone()
        && let Some(root) = ov.host_workspace_root.as_deref().map(crate::workspace_path::resolve_local_workspace_root_path).filter(|s| !s.is_empty())
    { return Some(root); }
    if let Some(adapter) = state.antigravity_conversation_override.read().await.clone() {
        return adapter.host_workspace_root().map(|p| crate::workspace_path::resolve_local_workspace_root_path(&p.to_string_lossy())).filter(|s| !s.is_empty());
    }
    crate::workspace_path::resolve_host_workspace_root()
}

pub(super) async fn enrich_workspace_exec_metadata(state: &AppState, meta: &mut Value, workspace_id: &str, workspace_root: &Path) -> PathBuf {
    if !meta.is_object() { *meta = json!({}); }
    clear_exec_conversation_title_override(meta);
    let workspace = state.store.get_workspace(workspace_id).await.ok();
    let raw_root_str = workspace_root.to_string_lossy();
    let effective_raw_root = if raw_root_str.trim().is_empty() {
        workspace.as_ref().map(|w| w.root_path.as_str()).unwrap_or("")
    } else { raw_root_str.as_ref() };
    let resolved_root = crate::workspace_path::resolve_local_workspace_root_path(effective_raw_root);
    let resolved_root_buf = if resolved_root.is_empty() { workspace_root.to_path_buf() } else { PathBuf::from(&resolved_root) };

    let workspace_name = workspace.as_ref().map(|w| w.name.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| crate::workspace_path::default_workspace_name_from_path(&resolved_root));

    let mut bound_project_id = workspace.as_ref().and_then(|w| w.antigravity_project_id.as_deref()).map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string);

    if bound_project_id.is_none()
        && let Ok(profiles) = state.store.list_connector_profiles(workspace_id).await
    {
        for prof in profiles {
            if prof.enabled && prof.provider == AgentProvider::Antigravity
                && let Some(pid) = read_nonempty_json_str(&prof.extra_config, "antigravity_project_id").or_else(|| read_nonempty_json_str(&prof.extra_config, "project_id"))
            { bound_project_id = Some(pid); break; }
        }
    }

    let host_workspace_root = resolve_effective_host_workspace_root(state).await;
    let ws_tag = format!("workspace:{}", short_id(workspace_id));
    if let Some(obj) = meta.as_object_mut() {
        obj.insert("workspace_id".to_string(), json!(workspace_id));
        obj.insert("workspace_name".to_string(), json!(workspace_name));
        obj.insert("workspace_root".to_string(), json!(resolved_root));
        if let Some(ref host_root) = host_workspace_root { obj.insert("host_workspace_root".to_string(), json!(host_root)); }
        if let Some(ref pid) = bound_project_id { obj.insert("antigravity_project_id".to_string(), json!(pid)); }
        let entry = obj.entry("conversation_tags".to_string()).or_insert_with(|| json!([]));
        if let Some(arr) = entry.as_array_mut() {
            if !arr.iter().any(|v| v.as_str() == Some(ws_tag.as_str())) { arr.push(json!(ws_tag)); }
        } else { *entry = json!([ws_tag]); }
    }

    resolved_root_buf
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn record_antigravity_project_outcome(
    state: &AppState, workspace_id: &str, run_id: Option<&str>, task_id: Option<&str>, agent_id: Option<&str>, phase: &str, outcome: &lokiro_runtime::ExecutionOutcome,
) {
    let Some(ref raw) = outcome.raw_output else { return; };
    let project_id = read_nonempty_json_str(raw, "project_id");
    let resolution_source = read_nonempty_json_str(raw, "project_resolution_source");
    let returned_project_id = read_nonempty_json_str(raw, "returned_project_id");
    let project_mismatch = raw.get("project_mismatch").and_then(Value::as_bool).unwrap_or(false);
    let conversation_id = read_nonempty_json_str(raw, "conversation_id");
    let workspace_root = read_nonempty_json_str(raw, "workspace_root");
    let host_workspace_root = read_nonempty_json_str(raw, "host_workspace_root");

    if project_id.is_none()
        && resolution_source.is_none()
        && returned_project_id.is_none()
        && !project_mismatch
    { return; }

    let event_type = if project_mismatch { "antigravity.project_mismatch" } else { "antigravity.project_resolved" };
    let _ = state.store.append_audit_event(
            workspace_id, run_id, task_id, agent_id, event_type, "system",
            json!({
                "phase": phase, "conversation_id": conversation_id, "project_id": project_id, "project_resolution_source": resolution_source,
                "returned_project_id": returned_project_id, "project_mismatch": project_mismatch, "workspace_root": workspace_root, "host_workspace_root": host_workspace_root,
            }),
        ).await;

    if !project_mismatch
        && matches!(resolution_source.as_deref(), Some("ls_project_match" | "ls_project_created" | "antigravity_local_match"))
        && let Some(ref resolved_pid) = project_id
        && let Ok(ws) = state.store.get_workspace(workspace_id).await
        && ws.antigravity_project_id.is_none()
        && state.store.set_workspace_antigravity_project_id(workspace_id, Some(resolved_pid)).await.is_ok()
    {
        let _ = state.store.append_audit_event(
                workspace_id, run_id, task_id, agent_id, "workspace.antigravity_project_bound", "system", json!({ "workspace_id": workspace_id, "antigravity_project_id": resolved_pid, "source": resolution_source, "auto_writeback": true }),
            ).await;
    }
}

/// Best-effort compaction of the OS process heap (and optional startup working set trim) on Windows.
pub(super) fn trim_process_memory(trim_working_set: bool) {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut std::ffi::c_void;
            fn SetProcessWorkingSetSize(process: *mut std::ffi::c_void, min_size: usize, max_size: usize) -> i32;
            fn GetProcessHeap() -> *mut std::ffi::c_void;
            fn HeapCompact(heap: *mut std::ffi::c_void, flags: u32) -> usize;
        }
        // SAFETY: Standard Win32 calls using the current process pseudo-handle and default heap handle.
        unsafe {
            let heap = GetProcessHeap();
            if !heap.is_null() { let _ = HeapCompact(heap, 0); }
            if trim_working_set { let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX); }
        }
    }
    #[cfg(not(windows))]
    { let _ = trim_working_set; }
}

fn audit_event_requires_orchestrator_action(ev: &AuditEvent) -> bool {
    match ev.event_type.as_str() {
        "task.handoff"
        | "run.step_completed"
        | "run.started"
        | "run.mode_changed"
        | "run.execution_mode_changed"
        | "run.resumed"
        | "approval.requested"
        | "approval.resolved"
        | "context.patch_resolved"
        | "run.completed"
        | "run.failed"
        | "run.cancelled" => true,
        "task.updated" => ev.payload.get("status").and_then(Value::as_str) == Some("ready") && ev.run_id.is_some(),
        _ => false,
    }
}

struct WatchdogGuard {
    state: AppState,
}

impl Drop for WatchdogGuard {
    fn drop(&mut self) {
        self.state.end_watchdog_tick();
    }
}

struct SchedulerTickGuard {
    state: AppState,
}

impl Drop for SchedulerTickGuard {
    fn drop(&mut self) {
        self.state.end_scheduler_tick();
    }
}

/// Spawns the background orchestrator loop listening to `store.subscribe_audit()`,
/// orchestrator commands, and the periodic lease TTL + recovery watchdog reaper.
pub fn spawn_orchestrator(state: AppState, mut cmd_rx: mpsc::Receiver<OrchestratorCommand>) -> JoinHandle<()> {
    let mut audit_rx = state.store.subscribe_audit();
    tokio::spawn(async move {
        if let Err(err) = recover_orchestrator_state(&state).await { tracing::warn!(error = %err, "startup orchestrator recovery failed"); }
        state.reconcile_all_leases().await;
        state.store.compact_memory().await;
        trim_process_memory(true);

        let mut reaper = tokio::time::interval(LEASE_REAPER_INTERVAL);
        // Consume the immediate first tick so startup doesn't run a redundant sweep.
        reaper.tick().await;
        let mut reaper_ticks: u64 = 0;

        let models_poll_interval = state
            .antigravity_models_poll_interval
            .or_else(antigravity_models_poll_interval_from_env);
        let mut models_poller = models_poll_interval.map(|dur| {
            let mut iv = tokio::time::interval(dur);
            iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            iv
        });
        if let Some(ref mut poller) = models_poller {
            // Consume the immediate first tick so startup doesn't probe before overrides are ready.
            poller.tick().await;
        }
        let models_poll_running = Arc::new(std::sync::atomic::AtomicBool::new(false));

        loop {
            tokio::select! {
                cmd = cmd_rx.recv() => {
                    match cmd {
                        Some(OrchestratorCommand::DispatchMock { run_id }) => {
                            let state_c = state.clone();
                            tokio::spawn(async move {
                                if let Err(err) = dispatch_mock_workers(&state_c, &run_id).await {
                                    tracing::warn!(%run_id, error = %err, "failed to dispatch mock workers");
                                }
                            });
                        }
                        Some(OrchestratorCommand::DispatchLive { run_id }) => {
                            let state_c = state.clone();
                            tokio::spawn(async move {
                                if let Err(err) = dispatch_live_workers(&state_c, &run_id).await {
                                    tracing::warn!(%run_id, error = %err, "failed to dispatch live workers");
                                }
                            });
                        }
                        Some(OrchestratorCommand::RunResumed { run_id }) => {
                            let state_c = state.clone();
                            tokio::spawn(async move {
                                let mode = resolve_dispatch_mode_for_resume(&state_c, &run_id).await;
                                if mode != RunDispatchMode::None {
                                    mark_ready_steps_deferred_if_in_flight(&state_c, &run_id).await;
                                }
                                coalesced_advance_and_dispatch(&state_c, &run_id, false, None, "command.run_resumed").await;
                                if let Ok(run) = state_c.store.get_run(&run_id).await
                                    && run.run_mode == lokiro_core::RunMode::Turbo
                                {
                                    state_c.set_run_turbo_mode(&run_id, true).await;
                                    sweep_turbo_pending_approvals_for_run(&state_c, &run_id).await;
                                }
                            });
                        }
                        Some(OrchestratorCommand::RunCancelled { run_id }) => {
                            let state_c = state.clone();
                            tokio::spawn(async move {
                                cleanup_run_orchestrator_state(&state_c, &run_id, true).await;
                            });
                        }
                        Some(OrchestratorCommand::RecoverRun { run_id }) => {
                            let state_c = state.clone();
                            tokio::spawn(async move {
                                if let Err(err) = recover_run(&state_c, &run_id).await {
                                    tracing::warn!(%run_id, error = %err, "on-demand run recovery failed");
                                }
                            });
                        }
                        Some(OrchestratorCommand::ApprovalResolved {
                            approval_id, approved, continue_with_supplement, auto_redispatch,
                        }) => {
                            let state_c = state.clone();
                            tokio::spawn(async move {
                                handle_approval_resolved(&state_c, &approval_id, approved, continue_with_supplement, auto_redispatch).await;
                            });
                        }
                        Some(OrchestratorCommand::RetryConflictResolution { conflict_id, human_guidance, }) => {
                            let state_c = state.clone();
                            tokio::spawn(async move {
                                if let Err(err) = retry_conflict_resolution(&state_c, &conflict_id, human_guidance.as_deref()).await
                                { tracing::warn!(%conflict_id, error = %err, "retry_conflict_resolution failed"); }
                            });
                        }
                        Some(OrchestratorCommand::SetRunTurboMode { run_id, enabled }) => {
                            let state_c = state.clone();
                            tokio::spawn(async move {
                                state_c.set_run_turbo_mode(&run_id, enabled).await;
                                if enabled {
                                    sweep_turbo_pending_approvals_for_run(&state_c, &run_id).await;
                                }
                            });
                        }
                        Some(OrchestratorCommand::SetRunExecutionMode { run_id, execution_mode }) => {
                            let state_c = state.clone();
                            tokio::spawn(async move {
                                state_c.set_run_execution_mode(&run_id, execution_mode).await;
                                if !execution_mode.is_sequential_single_window() {
                                    coalesced_advance_and_dispatch(&state_c, &run_id, false, None, "command.execution_mode_changed").await;
                                }
                            });
                        }
                        Some(OrchestratorCommand::TurboSweepRun { run_id }) => {
                            let state_c = state.clone();
                            tokio::spawn(async move {
                                sweep_turbo_pending_approvals_for_run(&state_c, &run_id).await;
                            });
                        }
                        Some(OrchestratorCommand::DispatchTodo { todo_id }) => {
                            let state_c = state.clone();
                            tokio::spawn(async move {
                                dispatch_todo(&state_c, &todo_id).await;
                            });
                        }
                        Some(OrchestratorCommand::CancelTodo { todo_id }) => {
                            let state_c = state.clone();
                            tokio::spawn(async move {
                                cancel_todo_execution(&state_c, &todo_id).await;
                            });
                        }
                        Some(OrchestratorCommand::SweepDueSchedules) => {
                            if state.try_begin_scheduler_tick() {
                                let state_c = state.clone();
                                tokio::spawn(async move {
                                    let _guard = SchedulerTickGuard { state: state_c.clone() };
                                    let report = run_due_schedules_tick(&state_c, Utc::now()).await;
                                    if report.triggered > 0 || report.failed > 0 {
                                        tracing::info!(?report, "scheduled task sweep finished");
                                    }
                                });
                            } else {
                                tracing::debug!("skipping overlapping manual SweepDueSchedules tick");
                            }
                        }
                        None => break,
                    }
                }
                ev_res = audit_rx.recv() => {
                    match ev_res {
                        Ok(ev) => {
                            if audit_event_requires_orchestrator_action(&ev) {
                                let state_c = state.clone();
                                tokio::spawn(async move {
                                    handle_audit_event(&state_c, ev).await;
                                });
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(skipped)) => { tracing::debug!(skipped, "orchestrator audit subscriber lagged"); }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
                _ = reaper.tick() => {
                    reaper_ticks = reaper_ticks.wrapping_add(1);
                    if state.try_begin_scheduler_tick() {
                        let state_sched = state.clone();
                        tokio::spawn(async move {
                            let _guard = SchedulerTickGuard { state: state_sched.clone() };
                            let report = run_due_schedules_tick(&state_sched, Utc::now()).await;
                            if report.triggered > 0 || report.failed > 0 {
                                tracing::info!(?report, "periodic due schedule sweep finished");
                            }
                        });
                    } else {
                        tracing::debug!(reaper_ticks, "skipping overlapping orchestrator scheduler tick");
                    }
                    if !state.try_begin_watchdog_tick() {
                        tracing::debug!(reaper_ticks, "skipping overlapping orchestrator watchdog tick");
                        continue;
                    }
                    let state_c = state.clone();
                    let should_compact = reaper_ticks.is_multiple_of(20);
                    tokio::spawn(async move {
                        let _guard = WatchdogGuard { state: state_c.clone() };
                        if let Err(err) = state_c.store.expire_stale_leases().await { tracing::debug!(error = %err, "lease TTL reaper failed"); }
                        let _ = state_c.lease_mgr.sweep_expired(Utc::now());
                        state_c.reconcile_all_leases().await;
                        state_c.prune_idle_caches().await;
                        run_watchdog_tick(&state_c).await;
                        if should_compact {
                            reap_stale_worktrees_all_workspaces(&state_c).await;
                            state_c.store.compact_memory().await;
                            trim_process_memory(false);
                        }
                    });
                }
                _ = async {
                    match models_poller.as_mut() {
                        Some(poller) => { poller.tick().await; }
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    if models_poll_running
                        .compare_exchange(
                            false,
                            true,
                            std::sync::atomic::Ordering::AcqRel,
                            std::sync::atomic::Ordering::Acquire,
                        )
                        .is_ok()
                    {
                        let state_c = state.clone();
                        let flag_c = Arc::clone(&models_poll_running);
                        tokio::spawn(async move {
                            struct PollGuard(Arc<std::sync::atomic::AtomicBool>);
                            impl Drop for PollGuard {
                                fn drop(&mut self) {
                                    self.0.store(false, std::sync::atomic::Ordering::Release);
                                }
                            }
                            let _guard = PollGuard(flag_c);
                            let _ = crate::antigravity_models::poll_antigravity_models_and_notify(&state_c).await;
                        });
                    }
                }
            }
        }
    })
}

/// Creates an [`ApprovalBridge`] whose incoming runtime approval prompts (e.g., from
/// `CodexAppServerAdapter`) are persisted in Lokiro's `approvals` table and resolved via
/// `AppState::pending_runtime_approvals` when `/api/v1/approvals/{id}/resolve` is called.
pub fn spawn_approval_bridge_relay(state: AppState, workspace_id: String, run_id: Option<String>, task_id: Option<String>, agent_id: Option<String>) -> ApprovalBridge {
    let (bridge, mut rx) = ApprovalBridge::channel(32);
    tokio::spawn(async move {
        while let Some(prompt) = rx.recv().await {
            let approval_id = Uuid::new_v4().to_string();
            let req = ApprovalRequest {
                id: approval_id.clone(), workspace_id: workspace_id.clone(), run_id: run_id.clone(), task_id: task_id.clone(), agent_id: agent_id.clone(), kind: prompt.request.kind, title: prompt.request.title, description: prompt.request.description,
                payload: json!({ "runtime_request_id": prompt.request.request_id, "details": prompt.request.payload }), status: ApprovalStatus::Pending, decided_by: None, decision_note: None, created_at: Utc::now(), decided_at: None,
            };

            state.register_runtime_approval(approval_id.clone(), prompt.responder).await;

            if let Err(err) = state.store.create_approval(req).await {
                tracing::warn!(%approval_id, error = %err, "failed to persist runtime approval");
                state.relay_runtime_approval(&approval_id, false).await;
            }
        }
    });
    bridge
}

async fn dispatch_workers(state: &AppState, run_id: &str, is_mock: bool) -> LokiroResult<()> {
    let run = state.store.get_run(run_id).await?;
    if !matches!(run.status, lokiro_core::RunStatus::Running | lokiro_core::RunStatus::Pending) { return Ok(()); }
    let mode = if is_mock { RunDispatchMode::Mock } else { RunDispatchMode::Live };
    let _ = ensure_run_runtime_state(&state.store, run_id, &run.workspace_id, mode).await?;
    let _ = state.store.set_run_decomposing(run_id, true).await;
    let (state_c, run_id_c) = (state.clone(), run_id.to_string());
    let handle = tokio::spawn(async move {
        if let Err(err) = run_top_down_decompose_phase(&state_c, &run_id_c, is_mock).await {
            tracing::warn!(run_id = %run_id_c, is_mock, error = %err, "stage 1 decompose phase failed");
        }
        let _ = state_c.store.set_run_decomposing(&run_id_c, false).await;
        let res = if is_mock { dispatch_mock_run(&state_c, &run_id_c).await } else { dispatch_live_run(&state_c, &run_id_c).await };
        if let Err(err) = res { tracing::warn!(run_id = %run_id_c, is_mock, error = %err, "DAG dispatch failed after decompose"); }
    });
    if let Some(prev) = state.active_runs.write().await.insert(run_id.to_string(), handle) { prev.abort(); }
    Ok(())
}

/// Enables mock worker execution for `run_id`: Stage 1 Top-Down decomposition -> Bottom-Up DAG dispatch.
pub async fn dispatch_mock_workers(state: &AppState, run_id: &str) -> LokiroResult<()> { dispatch_workers(state, run_id, true).await }

/// Enables live runtime execution for `run_id`: Stage 1 Top-Down decomposition -> Bottom-Up DAG dispatch.
pub async fn dispatch_live_workers(state: &AppState, run_id: &str) -> LokiroResult<()> { dispatch_workers(state, run_id, false).await }

pub(super) async fn resolve_dispatch_mode_for_resume(state: &AppState, run_id: &str) -> RunDispatchMode {
    let current = run_dispatch_mode(&state.store, run_id).await;
    if current != RunDispatchMode::None {
        return current;
    }
    let Ok(run) = state.store.get_run(run_id).await else { return RunDispatchMode::None; };
    if let Ok(events) = state.store.list_timeline(&run.workspace_id, Some(run_id), None, None, Some(200)).await {
        let mut inferred = RunDispatchMode::None;
        for ev in &events {
            match ev.event_type.as_str() {
                "orchestrator.mock_dispatched" => { inferred = RunDispatchMode::Mock; }
                "orchestrator.step_dispatched" | "task.conversation_state" => {
                    if ev.payload.get("provider").and_then(Value::as_str) == Some("mock") {
                        inferred = RunDispatchMode::Mock;
                    } else {
                        inferred = RunDispatchMode::Live;
                    }
                }
                "run.decomposing_started" | "task.decompose_dispatched" => {
                    if ev.payload.get("mode").and_then(Value::as_str) == Some("mock")
                        || ev.payload.get("provider").and_then(Value::as_str) == Some("mock")
                    {
                        inferred = RunDispatchMode::Mock;
                    } else if inferred == RunDispatchMode::None {
                        inferred = RunDispatchMode::Live;
                    }
                }
                _ => {}
            }
        }
        if inferred != RunDispatchMode::None {
            let _ = ensure_run_runtime_state(&state.store, run_id, &run.workspace_id, inferred).await;
            return inferred;
        }
    }
    RunDispatchMode::None
}

pub(crate) async fn abort_and_checkpoint_superseded_run(state: &AppState, run_id: &str, preserve_checkpoints: bool) {
    let lifecycle = state.run_lifecycle_lock(run_id).await;
    let _lifecycle_guard = lifecycle.lock().await;
    let _ = state.store.set_run_decomposing(run_id, false).await;
    let _ = state.store.cancel_runtime_jobs_for_run(run_id, "superseded by new workflow run").await;
    if let Some(handle) = state.active_runs.write().await.remove(run_id) { handle.abort(); }
    let _ = state.abort_in_flight_run_steps(run_id).await;
    let _ = state.lease_mgr.release_for_run(run_id);

    if preserve_checkpoints {
        let pending_items: Vec<PendingWorktreeMerge> = state.store
            .list_pending_worktree_merges_for_run(run_id)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(record_to_pending_merge)
            .collect();
        for item in pending_items {
            let title = state.store.get_task(&item.task_id).await.map(|t| t.title).unwrap_or_else(|_| item.task_id.clone());
            let _ = checkpoint_or_cleanup_worktree(state, &item, &title, "run_superseded").await;
        }
    } else {
        let orphaned_worktrees = take_all_pending_worktree_merges_items(&state.store, run_id).await;
        for item in orphaned_worktrees { let _ = cleanup_worktree_only(state, &item).await; }
    }

    if let Ok(run) = state.store.get_run(run_id).await {
        state.reconcile_workspace_leases(&run.workspace_id).await;
    }
}

pub(super) async fn cleanup_run_orchestrator_state(state: &AppState, run_id: &str, abort_workers: bool) {
    let lifecycle = state.run_lifecycle_lock(run_id).await;
    let _lifecycle_guard = lifecycle.lock().await;

    // Guard against stale async `run.failed`/`run.cancelled` cleanup running after the run was
    // already reopened to `Running` via `reopen_run_for_resume`.
    let run_opt = state.store.get_run(run_id).await.ok();
    if let Some(ref run) = run_opt
        && !matches!(
            run.status,
            lokiro_core::RunStatus::Completed | lokiro_core::RunStatus::Failed | lokiro_core::RunStatus::Cancelled
        )
    {
        tracing::debug!(%run_id, status = ?run.status, "skipping stale terminal cleanup for active run");
        return;
    }

    let _ = state.store.set_run_decomposing(run_id, false).await;
    state.deferred_redispatch_steps.lock().await.retain(|(rid, _)| rid != run_id);
    state.throttled_dispatch_runs.lock().await.remove(run_id);
    let run_approval_ids: Vec<String> = if let Some(ref run) = run_opt {
        state
            .store
            .list_approvals(&run.workspace_id, None)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|a| a.run_id.as_deref() == Some(run_id))
            .map(|a| a.id)
            .collect()
    } else {
        Vec::new()
    };
    state.clear_turbo_run_state(run_id, &run_approval_ids).await;
    let _ = state.store.delete_shared_sessions_for_scope(run_id).await;
    let _ = state.lease_mgr.release_for_run(run_id);
    if let Some(ref run) = run_opt {
        let ws_run_scope = workspace_shared_scope(&run.workspace_id, Some(run_id));
        let _ = state.store.delete_shared_sessions_for_scope(&ws_run_scope).await;
        state.reconcile_workspace_leases(&run.workspace_id).await;
    }
    if abort_workers {
        let _ = state.store.cancel_runtime_jobs_for_run(run_id, "workflow run terminated").await;
        if let Some(handle) = state.active_runs.write().await.remove(run_id) { handle.abort(); }
        let _ = state.abort_in_flight_run_steps(run_id).await;
        let pending_worktrees: Vec<PendingWorktreeMerge> = state.store
            .list_pending_worktree_merges_for_run(run_id)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(record_to_pending_merge)
            .collect();
        for item in pending_worktrees {
            let title = state.store.get_task(&item.task_id).await.map(|t| t.title).unwrap_or_else(|_| item.task_id.clone());
            let _ = checkpoint_or_cleanup_worktree(state, &item, &title, "run_terminated").await;
        }
    }
    if let Some(ref run) = run_opt {
        cleanup_terminal_run_worktrees(state, &run.workspace_id, run_id).await;
    }
    state.store.compact_memory().await;
    trim_process_memory(false);
}

/// Dispatches an automated background execution worker for a persisted To-Do item (`todo_id`)
/// using [`execute_persisted_todo`] if not already in flight.
pub async fn dispatch_todo(state: &AppState, todo_id: &str) {
    let todo_id_owned = todo_id.to_string();
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<()>();

    {
        let mut guard = state.in_flight_todos.lock().await;
        if let Some(existing) = guard.get(&todo_id_owned) {
            if !existing.is_finished() {
                tracing::debug!(todo_id = %todo_id_owned, "skipping duplicate todo dispatch while worker is in flight");
                return;
            }
            guard.remove(&todo_id_owned);
        }

        let state_c = state.clone();
        let tid = todo_id_owned.clone();
        let handle = tokio::spawn(async move {
            if ready_rx.await.is_err() {
                return;
            }
            let initial = match state_c.store.get_todo(&tid).await {
                Ok(item) => item,
                Err(err) => {
                    tracing::warn!(todo_id = %tid, error = %err, "failed to load todo for background dispatch");
                    state_c.finish_in_flight_todo(&tid).await;
                    return;
                }
            };
            if initial.status == lokiro_core::todo::TodoStatus::Cancelled {
                state_c.finish_in_flight_todo(&tid).await;
                return;
            }

            // Serialize same-workspace To-Dos when the workspace uses sequential_single_window mode.
            let _ws_window_guard = if let Some(ref ws_id) = initial.workspace_id
                && resolve_workspace_execution_mode(&state_c, ws_id).await.is_sequential_single_window()
            {
                let lock = state_c.workspace_window_lock(ws_id).await;
                Some(lock.lock_owned().await)
            } else {
                None
            };

            // Re-check cancellation after potentially waiting on the workspace single-window lock.
            if let Ok(latest) = state_c.store.get_todo(&tid).await
                && latest.status == lokiro_core::todo::TodoStatus::Cancelled
            {
                state_c.finish_in_flight_todo(&tid).await;
                return;
            }

            let meta_model = read_nonempty_json_str(&initial.metadata, "model");
            let meta_effort = read_nonempty_json_str(&initial.metadata, "effort")
                .and_then(|raw| raw.parse::<ReasoningEffort>().ok());
            let use_mock = initial.preferred_provider == Some(AgentProvider::Mock);
            let model_override = if initial.preferred_provider.is_some()
                || meta_model.is_some()
                || meta_effort.is_some()
            {
                Some(OrchestratorModelOverride {
                    provider: initial.preferred_provider,
                    model: meta_model,
                    effort: meta_effort,
                })
            } else {
                None
            };

            if let Err(err) = execute_persisted_todo(
                &state_c,
                &tid,
                ExecutePersistedTodoOptions {
                    workspace_target_override: None,
                    model_override,
                    use_mock,
                    skip_window_lock: _ws_window_guard.is_some(),
                },
            )
            .await
            {
                tracing::warn!(todo_id = %tid, error = %err, "background todo execution failed");
            }
            state_c.finish_in_flight_todo(&tid).await;
        });

        guard.insert(todo_id_owned, handle.abort_handle());
    }

    let _ = ready_tx.send(());
}

/// Aborts any in-flight background worker for `todo_id` and marks non-terminal rows as `cancelled`.
pub async fn cancel_todo_execution(state: &AppState, todo_id: &str) {
    let _ = state.abort_in_flight_todo(todo_id).await;
    if let Ok(item) = state.store.get_todo(todo_id).await
        && !item.status.is_terminal()
    {
        let _ = state.store.cancel_todo(todo_id, Some("cancelled")).await;
    }
}
