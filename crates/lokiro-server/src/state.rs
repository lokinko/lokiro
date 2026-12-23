//! Shared application state for the Lokiro HTTP/WebSocket control plane and orchestrator.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use tokio::sync::{Mutex, RwLock, Semaphore, mpsc, oneshot};
use tokio::task::{AbortHandle, JoinHandle};

use lokiro_runtime::{ AntigravityConversationAdapter, ApprovalDecision, ConversationTurn, LeaseManager, WorktreeInfo, WorktreeManager };
use lokiro_store::Store;
use serde::{Deserialize, Serialize};

/// Workflow & workspace execution concurrency and conversation window mode.
///
/// PARENT_ROLLUP_SWAP: Replace with `lokiro_core::ExecutionMode` once sibling task `8ae21052`
/// merges into the parent branch.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    /// Strict single-slot sequential execution sharing one conversation window across all tasks.
    #[default]
    SequentialSingleWindow,
    /// Legacy concurrent multi-window execution (`max_parallel_steps`, parallel decompose/fork/batch).
    Parallel,
}

impl ExecutionMode {
    /// Returns the canonical `snake_case` string representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SequentialSingleWindow => "sequential_single_window",
            Self::Parallel => "parallel",
        }
    }

    /// Returns `true` when strict single-window sequential execution is active.
    pub const fn is_sequential_single_window(self) -> bool {
        matches!(self, Self::SequentialSingleWindow)
    }
}

impl std::fmt::Display for ExecutionMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for ExecutionMode {
    type Err = lokiro_core::LokiroError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "sequential_single_window" => Ok(Self::SequentialSingleWindow),
            "parallel" => Ok(Self::Parallel),
            other => Err(lokiro_core::LokiroError::Validation(format!(
                "invalid execution_mode '{other}'; expected 'sequential_single_window' or 'parallel'"
            ))),
        }
    }
}

/// Incremental context note carried forward across turns in a shared single-window conversation.
///
/// PARENT_ROLLUP_SWAP: Align with `lokiro_core` dialogue DTOs once `8ae21052` merges.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IncrementalDialogueNote {
    pub id: String,
    pub source_task_id: String,
    pub source_task_title: String,
    pub note: String,
    pub created_at: String,
}

/// Default maximum number of concurrent two-party merge conflict resolutions (`LOKIRO_MAX_CONCURRENT_CONFLICT_RESOLUTIONS`).
pub const MAX_CONCURRENT_CONFLICT_RESOLUTIONS: usize = 4;

/// Default maximum number of concurrent live step executions (`LOKIRO_MAX_PARALLEL_STEPS`, strictly `< 16`).
pub const DEFAULT_MAX_PARALLEL_STEPS: usize = 12;

/// Maximum number of resolved approval IDs retained in memory for idempotency deduplication.
pub const MAX_HANDLED_APPROVALS: usize = 2048;

/// Commands sent from REST/MCP handlers to the background orchestrator loop.
#[derive(Debug, Clone)]
pub enum OrchestratorCommand {
    /// Enable and immediately dispatch mock workers for `run_id`.
    DispatchMock { run_id: String },
    /// Enable and immediately dispatch live compliant runtime adapters for `run_id`.
    DispatchLive { run_id: String },
    /// Notify orchestrator that a run was resumed and ready steps should be dispatched.
    RunResumed { run_id: String },
    /// Notify orchestrator that a run was cancelled.
    RunCancelled { run_id: String },
    /// Trigger crash/error recovery for a specific `run_id`.
    RecoverRun { run_id: String },
    /// Relay a human approval resolution to any waiting runtime adapter or pending merge.
    ApprovalResolved { approval_id: String, approved: bool, continue_with_supplement: bool, auto_redispatch: bool },
    /// Retry two-party joint merge conflict resolution for a persisted `worktree_merge_conflicts` record.
    RetryConflictResolution { conflict_id: String, human_guidance: Option<String> },
    /// Synchronize in-memory Turbo mode state for `run_id` and sweep pending approvals when enabled.
    SetRunTurboMode { run_id: String, enabled: bool },
    /// Synchronize in-memory execution mode for `run_id` and dispatch ready steps if unblocked.
    SetRunExecutionMode { run_id: String, execution_mode: ExecutionMode },
    /// Sweep and auto-review all pending approvals for a Turbo-enabled `run_id`.
    TurboSweepRun { run_id: String },
    /// Automatically dispatch and execute a persisted To-Do item (`todo_items.id`).
    DispatchTodo { todo_id: String },
    /// Cancel/abort an in-flight To-Do execution if currently running.
    CancelTodo { todo_id: String },
    /// Manually trigger a due-schedules sweep across all workspaces.
    SweepDueSchedules,
}

/// Bookkeeping for a task worktree awaiting approval before merge/cleanup.
#[derive(Debug, Clone)]
pub struct PendingWorktreeMerge { pub worktree: WorktreeInfo, pub target_branch: String, pub run_id: String, pub task_id: String }

/// Optional run-level or decomposition-level provider/model/effort override selected by the user.
#[derive(Debug, Clone, Default)]
pub struct OrchestratorModelOverride { pub provider: Option<lokiro_core::AgentProvider>, pub model: Option<String>, pub effort: Option<lokiro_core::ReasoningEffort> }

/// Shared conversation/thread session tracked per `(scope_key, parent_task_id)` so subtasks
/// and parent roll-ups can reuse the same provider session & KV-cache prefix.
#[derive(Debug, Clone)]
pub struct SharedConversationSession {
    pub conversation_id: String,
    pub provider: lokiro_core::AgentProvider,
    pub transport: lokiro_core::AgentTransport,
    pub model: Option<String>,
    pub turns: Vec<ConversationTurn>,
    pub frozen_system_prompt: Option<String>,
    pub prefix_sha256: Option<String>,
    pub seen_doc_versions: BTreeMap<String, i64>,
    pub seen_message_ids: Vec<String>,
    pub seen_handoff_fingerprints: BTreeMap<String, String>,
    pub seen_supplement_count: usize,
    pub seen_task_ids: Vec<String>,
    /// Pending incremental context notes queued for injection into subsequent same-window turns.
    pub pending_incremental_notes: Vec<IncrementalDialogueNote>,
    /// IDs of incremental dialogue notes already injected into a previous same-window turn.
    pub delivered_incremental_note_ids: Vec<String>,
    /// Ordered sequence of task IDs executed inside this single conversation window.
    pub window_task_sequence: Vec<String>,
    /// Automatic same-window clarification round count per `task_id` (capped by `MAX_CLARIFICATION_ROUNDS`).
    pub clarification_rounds_by_task: BTreeMap<String, u32>,
}

/// Optional explicit Antigravity Language Server session settings (used in isolated tests
/// instead of mutating process-global environment variables).
#[derive(Debug, Clone, Default)]
pub struct AntigravitySessionOverride {
    pub ls_base_url: Option<String>,
    pub csrf_token: Option<String>,
    pub host_project_id: Option<String>,
    pub host_workspace_root: Option<String>,
    pub local_discovery_paths: Option<lokiro_runtime::LocalProjectDiscoveryPaths>,
}

/// Shared control-plane state injected into Axum routers and background orchestrator tasks.
///
/// Durable execution state (run dispatch mode, active jobs, pending worktree merges, and shared
/// sessions) is persisted in SQLite via `store`; this struct holds only process-local handles
/// and synchronization primitives.
pub type ParentSessionLocks = Arc<Mutex<HashMap<(String, String), Arc<Mutex<()>>>>>;

/// Process-local runtime handle and activity timestamps for an active in-flight step worker.
#[derive(Debug, Clone)]
pub struct InFlightStepEntry {
    pub handle: AbortHandle,
    pub started_at: Instant,
    pub last_activity_at: Instant,
}

/// Single-flight / coalescing dispatch state tracked per `run_id`.
#[derive(Debug, Default)]
pub struct RunDispatchCoalesceEntry {
    pub in_progress: bool,
    pub pending_rerun: bool,
    pub pending_advance: bool,
    pub pending_workspace_id: Option<String>,
    pub pending_context: Option<String>,
}

/// Cancellation-safe RAII guard owning the active single-flight dispatch slot for `run_id`.
///
/// Dropping the guard without calling [`CoalescedDispatchGuard::finish_or_take_next`] (for example
/// if the worker task is aborted or panics) automatically clears `in_progress` and re-queues a
/// `RunResumed` command if another trigger coalesced while it was active.
pub struct CoalescedDispatchGuard {
    map: Arc<StdMutex<HashMap<String, RunDispatchCoalesceEntry>>>,
    orchestrator_tx: mpsc::Sender<OrchestratorCommand>,
    run_id: String,
    released: bool,
}

impl CoalescedDispatchGuard {
    /// Atomically checks whether another trigger coalesced while this pass ran.
    ///
    /// Returns `Some((advance, workspace_id, context))` to run one coalesced follow-up pass while
    /// retaining ownership, or `None` after releasing the slot and cleaning up the idle entry.
    pub fn finish_or_take_next(&mut self) -> Option<(bool, Option<String>, String)> {
        let mut guard = self.map.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.get_mut(&self.run_id)
            && entry.pending_rerun
        {
            entry.pending_rerun = false;
            let advance = std::mem::take(&mut entry.pending_advance);
            let ws_id = entry.pending_workspace_id.take();
            let ctx = entry.pending_context.take().unwrap_or_else(|| "coalesced".to_string());
            return Some((advance, ws_id, ctx));
        }
        guard.remove(&self.run_id);
        self.released = true;
        None
    }
}

impl Drop for CoalescedDispatchGuard {
    fn drop(&mut self) {
        if self.released { return; }
        let needs_retrigger = {
            let mut guard = self.map.lock().unwrap_or_else(|e| e.into_inner());
            guard.remove(&self.run_id).is_some_and(|e| e.pending_rerun)
        };
        if needs_retrigger {
            let _ = self.orchestrator_tx.try_send(OrchestratorCommand::RunResumed { run_id: self.run_id.clone() });
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    pub store: Store,
    pub worktree_mgr: Arc<WorktreeManager>,
    pub lease_mgr: Arc<LeaseManager>,
    pub http_port: u16,
    pub orchestrator_tx: mpsc::Sender<OrchestratorCommand>,
    pub active_runs: Arc<RwLock<HashMap<String, JoinHandle<()>>>>,
    pub antigravity_conversation_override: Arc<RwLock<Option<AntigravityConversationAdapter>>>,
    pub antigravity_session_override: Arc<RwLock<Option<AntigravitySessionOverride>>>,
    pub antigravity_models_fingerprint: Arc<RwLock<Option<String>>>,
    pub antigravity_models_poll_interval: Option<Duration>,
    pub parent_session_locks: ParentSessionLocks,
    pub in_flight_steps: Arc<Mutex<HashSet<(String, String)>>>,
    /// Secondary sibling task keys bundled inside an explicit `shared_batch` / `serial_resume`
    /// worker that share a single active concurrency slot with their lead sibling.
    pub shared_batch_extra_steps: Arc<Mutex<HashSet<(String, String)>>>,
    pub in_flight_step_handles: Arc<Mutex<HashMap<(String, String), InFlightStepEntry>>>,
    pub deferred_redispatch_steps: Arc<Mutex<HashSet<(String, String)>>>,
    pub throttled_dispatch_runs: Arc<Mutex<HashSet<String>>>,
    pub run_dispatch_coalesce: Arc<StdMutex<HashMap<String, RunDispatchCoalesceEntry>>>,
    pub max_parallel_steps: usize,
    pub watchdog_running: Arc<AtomicBool>,
    pub scheduler_running: Arc<AtomicBool>,
    pub scheduler_tick_lock: Arc<Mutex<()>>,
    pub in_flight_scheduled_tasks: Arc<StdMutex<HashSet<String>>>,
    pub in_flight_conflicts: Arc<Mutex<HashSet<String>>>,
    pub conflict_resolution_semaphore: Arc<Semaphore>,
    pub handled_approvals: Arc<Mutex<HashSet<String>>>,
    handled_approval_order: Arc<Mutex<VecDeque<String>>>,
    pub turbo_runs: Arc<Mutex<HashSet<String>>>,
    pub in_flight_turbo_reviews: Arc<Mutex<HashSet<String>>>,
    pub escalated_turbo_approvals: Arc<Mutex<HashSet<String>>>,
    pub pending_runtime_approvals: Arc<Mutex<HashMap<String, oneshot::Sender<ApprovalDecision>>>>,
    pub in_flight_todos: Arc<Mutex<HashMap<String, AbortHandle>>>,
    pub git_repo_locks: Arc<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>>,
    pub run_lifecycle_locks: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
    /// Workspace-level default execution mode cache (`sequential_single_window` default | `parallel`).
    /// PARENT_ROLLUP_SWAP: Back directly by `workspaces.default_execution_mode` once `8ae21052` merges.
    pub workspace_execution_modes: Arc<RwLock<HashMap<String, ExecutionMode>>>,
    /// Run-level execution mode cache (`sequential_single_window` default | `parallel`).
    /// PARENT_ROLLUP_SWAP: Back directly by `workflow_runs.execution_mode` once `8ae21052` merges.
    pub run_execution_modes: Arc<RwLock<HashMap<String, ExecutionMode>>>,
    /// Per-workspace mutex serializing single-window To-Do / sequential executions in the same workspace.
    pub workspace_window_locks: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
    /// Maps active `run_id -> workspace_id` for tracked `in_flight_steps` so single-window dispatch
    /// can check workspace-wide occupancy under `in_flight_steps` without extra DB lookups.
    pub in_flight_run_workspaces: Arc<Mutex<HashMap<String, String>>>,
}

impl AppState {
    /// Canonical key used in `in_flight_conflicts` across merge orchestration and crash recovery.
    pub fn conflict_guard_key(run_id: &str, task_id: &str) -> String { format!("{run_id}:{task_id}") }

    /// Reads the configured live step concurrency limit from `LOKIRO_MAX_PARALLEL_STEPS` (default 12).
    pub fn max_parallel_steps_from_env() -> usize {
        std::env::var("LOKIRO_MAX_PARALLEL_STEPS")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|&n| n >= 1)
            .unwrap_or(DEFAULT_MAX_PARALLEL_STEPS)
    }

    /// Reads the configured concurrent conflict resolution limit from
    /// `LOKIRO_MAX_CONCURRENT_CONFLICT_RESOLUTIONS` (default 4, clamped to `1..=15`).
    pub fn max_concurrent_conflict_resolutions_from_env() -> usize {
        std::env::var("LOKIRO_MAX_CONCURRENT_CONFLICT_RESOLUTIONS")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map(|n| n.clamp(1, 15))
            .unwrap_or(MAX_CONCURRENT_CONFLICT_RESOLUTIONS)
    }

    /// Computes effective occupied concurrency slots (excluding secondary sibling keys bundled
    /// inside an active single-worker `shared_batch` or `serial_resume` group).
    pub(crate) fn effective_in_flight_slot_count_locked(
        in_flight: &HashSet<(String, String)>,
        batch_extra: &HashSet<(String, String)>,
    ) -> usize {
        in_flight.iter().filter(|k| !batch_extra.contains(*k)).count()
    }

    /// Promotes a queued `serial_resume` sibling key out of `shared_batch_extra_steps` so it owns
    /// the group's single active concurrency slot while executing.
    pub async fn promote_batch_slot(&self, run_id: &str, task_id: &str) {
        self.shared_batch_extra_steps
            .lock()
            .await
            .remove(&(run_id.to_string(), task_id.to_string()));
    }

    /// Creates a new `AppState` and returns the `(AppState, mpsc::Receiver<OrchestratorCommand>)` pair.
    pub fn new(store: Store) -> (Self, mpsc::Receiver<OrchestratorCommand>) { Self::with_port(store, 7420) }

    /// Creates a new `AppState` bound to `http_port` along with the orchestrator command receiver.
    pub fn with_port(store: Store, http_port: u16) -> (Self, mpsc::Receiver<OrchestratorCommand>) {
        let (orchestrator_tx, orchestrator_rx) = mpsc::channel(256);
        let state = Self {
            store, worktree_mgr: Arc::new(WorktreeManager::new()), lease_mgr: Arc::new(LeaseManager::new()), http_port, orchestrator_tx, active_runs: Arc::new(RwLock::new(HashMap::new())), antigravity_conversation_override: Arc::new(RwLock::new(None)),
            antigravity_session_override: Arc::new(RwLock::new(None)), antigravity_models_fingerprint: Arc::new(RwLock::new(None)), antigravity_models_poll_interval: None, parent_session_locks: Arc::new(Mutex::new(HashMap::new())), in_flight_steps: Arc::new(Mutex::new(HashSet::new())), shared_batch_extra_steps: Arc::new(Mutex::new(HashSet::new())), in_flight_step_handles: Arc::new(Mutex::new(HashMap::new())), deferred_redispatch_steps: Arc::new(Mutex::new(HashSet::new())),
            throttled_dispatch_runs: Arc::new(Mutex::new(HashSet::new())),
            run_dispatch_coalesce: Arc::new(StdMutex::new(HashMap::new())),
            max_parallel_steps: Self::max_parallel_steps_from_env(),
            watchdog_running: Arc::new(AtomicBool::new(false)),
            scheduler_running: Arc::new(AtomicBool::new(false)),
            scheduler_tick_lock: Arc::new(Mutex::new(())),
            in_flight_scheduled_tasks: Arc::new(StdMutex::new(HashSet::new())),
            in_flight_conflicts: Arc::new(Mutex::new(HashSet::new())),
            conflict_resolution_semaphore: Arc::new(Semaphore::new(Self::max_concurrent_conflict_resolutions_from_env())), handled_approvals: Arc::new(Mutex::new(HashSet::new())),
            handled_approval_order: Arc::new(Mutex::new(VecDeque::new())),
            turbo_runs: Arc::new(Mutex::new(HashSet::new())),
            in_flight_turbo_reviews: Arc::new(Mutex::new(HashSet::new())),
            escalated_turbo_approvals: Arc::new(Mutex::new(HashSet::new())),
            pending_runtime_approvals: Arc::new(Mutex::new(HashMap::new())), in_flight_todos: Arc::new(Mutex::new(HashMap::new())), git_repo_locks: Arc::new(Mutex::new(HashMap::new())),
            run_lifecycle_locks: Arc::new(Mutex::new(HashMap::new())),
            workspace_execution_modes: Arc::new(RwLock::new(HashMap::new())),
            run_execution_modes: Arc::new(RwLock::new(HashMap::new())),
            workspace_window_locks: Arc::new(Mutex::new(HashMap::new())),
            in_flight_run_workspaces: Arc::new(Mutex::new(HashMap::new())),
        };
        (state, orchestrator_rx)
    }

    /// Overrides the maximum concurrent live step limit (primarily for deterministic tests).
    pub fn with_max_parallel_steps(mut self, max_steps: usize) -> Self {
        self.max_parallel_steps = max_steps.max(1);
        self
    }

    /// Overrides the Antigravity model catalog background poll interval (primarily for deterministic tests).
    pub fn with_antigravity_models_poll_interval(mut self, interval: Duration) -> Self {
        self.antigravity_models_poll_interval = Some(interval.max(Duration::from_millis(10)));
        self
    }

    /// Attempts to acquire the single-flight dispatch ownership for `run_id`.
    ///
    /// If a dispatch pass is already active for `run_id`, merges `(advance, workspace_id, context)`
    /// into the pending coalesced trigger and returns `None`.
    pub fn try_begin_coalesced_dispatch(
        &self, run_id: &str, advance: bool, workspace_id: Option<&str>, context: &str,
    ) -> Option<CoalescedDispatchGuard> {
        let mut guard = self.run_dispatch_coalesce.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.entry(run_id.to_string()).or_default();
        if entry.in_progress {
            entry.pending_rerun = true;
            entry.pending_advance |= advance;
            if let Some(ws) = workspace_id {
                entry.pending_workspace_id = Some(ws.to_string());
            }
            entry.pending_context = Some(context.to_string());
            return None;
        }
        entry.in_progress = true;
        entry.pending_rerun = false;
        entry.pending_advance = false;
        entry.pending_workspace_id = None;
        entry.pending_context = None;
        Some(CoalescedDispatchGuard {
            map: Arc::clone(&self.run_dispatch_coalesce),
            orchestrator_tx: self.orchestrator_tx.clone(),
            run_id: run_id.to_string(),
            released: false,
        })
    }

    /// Records that `run_id` has Ready steps waiting on `max_parallel_steps` capacity so the next
    /// finishing step automatically triggers a follow-up dispatch.
    pub async fn mark_run_throttled(&self, run_id: &str) {
        self.throttled_dispatch_runs.lock().await.insert(run_id.to_string());
    }

    /// Attempts to acquire the watchdog tick anti-reentrancy flag.
    pub fn try_begin_watchdog_tick(&self) -> bool {
        self.watchdog_running.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }

    /// Releases the watchdog tick anti-reentrancy flag.
    pub fn end_watchdog_tick(&self) {
        self.watchdog_running.store(false, Ordering::Release);
    }

    /// Attempts to acquire the background scheduler tick anti-reentrancy flag.
    pub fn try_begin_scheduler_tick(&self) -> bool {
        self.scheduler_running.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }

    /// Releases the background scheduler tick anti-reentrancy flag.
    pub fn end_scheduler_tick(&self) {
        self.scheduler_running.store(false, Ordering::Release);
    }

    /// Acquires single-flight ownership for triggering a scheduled task `task_id`.
    /// Returns `true` if newly acquired, or `false` if a trigger is already in flight.
    pub fn try_begin_scheduled_task(&self, task_id: &str) -> bool {
        self.in_flight_scheduled_tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(task_id.to_string())
    }

    /// Releases single-flight scheduled-trigger ownership for `task_id`.
    pub fn end_scheduled_task(&self, task_id: &str) {
        self.in_flight_scheduled_tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(task_id);
    }

    /// Registers an abortable worker handle and initial activity timestamp for `(run_id, task_id)`.
    pub async fn register_in_flight_step_handle(&self, run_id: &str, task_id: &str, handle: AbortHandle) {
        let key = (run_id.to_string(), task_id.to_string());
        let in_flight = self.in_flight_steps.lock().await;
        if !in_flight.contains(&key) || handle.is_finished() {
            return;
        }
        let now = Instant::now();
        self.in_flight_step_handles.lock().await.insert(key, InFlightStepEntry { handle, started_at: now, last_activity_at: now });
    }

    /// Updates `last_activity_at` for an active in-flight step so the stall watchdog knows it is making progress.
    pub async fn touch_in_flight_step(&self, run_id: &str, task_id: &str) {
        let key = (run_id.to_string(), task_id.to_string());
        if let Some(entry) = self.in_flight_step_handles.lock().await.get_mut(&key) {
            entry.last_activity_at = Instant::now();
        }
    }

    /// Aborts all tracked in-flight step workers for `run_id`, removing them from `in_flight_steps`,
    /// `in_flight_step_handles`, and `deferred_redispatch_steps`. Returns the aborted `task_id`s.
    pub async fn abort_in_flight_run_steps(&self, run_id: &str) -> Vec<String> {
        let mut aborted_tasks: Vec<String> = Vec::new();
        let runs_to_wake: Vec<String> = {
            let mut in_flight = self.in_flight_steps.lock().await;
            let mut batch_extra = self.shared_batch_extra_steps.lock().await;
            let mut handles = self.in_flight_step_handles.lock().await;
            let mut deferred = self.deferred_redispatch_steps.lock().await;

            let matching_handle_keys: Vec<(String, String)> = handles.keys().filter(|(rid, _)| rid == run_id).cloned().collect();
            for key in matching_handle_keys {
                if let Some(entry) = handles.remove(&key) {
                    entry.handle.abort();
                }
                in_flight.remove(&key);
                batch_extra.remove(&key);
                deferred.remove(&key);
                if !aborted_tasks.contains(&key.1) { aborted_tasks.push(key.1); }
            }

            let remaining_in_flight: Vec<(String, String)> = in_flight.iter().filter(|(rid, _)| rid == run_id).cloned().collect();
            for key in remaining_in_flight {
                in_flight.remove(&key);
                batch_extra.remove(&key);
                deferred.remove(&key);
                if !aborted_tasks.contains(&key.1) { aborted_tasks.push(key.1); }
            }
            if !aborted_tasks.is_empty() {
                self.in_flight_run_workspaces.lock().await.remove(run_id);
            }
            if !aborted_tasks.is_empty()
                && Self::effective_in_flight_slot_count_locked(&in_flight, &batch_extra) < self.max_parallel_steps
            {
                self.throttled_dispatch_runs.lock().await.drain().filter(|r| r != run_id).collect()
            } else {
                Vec::new()
            }
        };
        for wake_run_id in runs_to_wake {
            let _ = self.orchestrator_tx.send(OrchestratorCommand::RunResumed { run_id: wake_run_id }).await;
        }
        aborted_tasks
    }

    /// Aborts a specific tracked in-flight step `(run_id, task_id)` and cleans up its in-memory tracking.
    pub async fn abort_in_flight_step(&self, run_id: &str, task_id: &str) -> bool {
        let key = (run_id.to_string(), task_id.to_string());
        let (removed, runs_to_wake) = {
            let mut in_flight = self.in_flight_steps.lock().await;
            let mut batch_extra = self.shared_batch_extra_steps.lock().await;
            let mut handles = self.in_flight_step_handles.lock().await;
            let mut deferred = self.deferred_redispatch_steps.lock().await;

            let removed_handle = handles.remove(&key);
            if let Some(entry) = removed_handle.as_ref() {
                entry.handle.abort();
            }
            let removed_in_flight = in_flight.remove(&key);
            batch_extra.remove(&key);
            deferred.remove(&key);
            let removed = removed_handle.is_some() || removed_in_flight;
            if removed && !in_flight.iter().any(|(rid, _)| rid == run_id) {
                self.in_flight_run_workspaces.lock().await.remove(run_id);
            }
            let wake: Vec<String> = if removed {
                let mut wake_list = Vec::new();
                let mut throttled = self.throttled_dispatch_runs.lock().await;
                if throttled.remove(run_id) {
                    wake_list.push(run_id.to_string());
                }
                if Self::effective_in_flight_slot_count_locked(&in_flight, &batch_extra) < self.max_parallel_steps {
                    for rid in throttled.drain() {
                        if !wake_list.contains(&rid) {
                            wake_list.push(rid);
                        }
                    }
                }
                wake_list
            } else {
                Vec::new()
            };
            (removed, wake)
        };
        for wake_run_id in runs_to_wake {
            let _ = self.orchestrator_tx.send(OrchestratorCommand::RunResumed { run_id: wake_run_id }).await;
        }
        removed
    }

    /// Returns `(run_id, task_id, idle_duration)` for tracked in-flight steps that have shown zero
    /// activity for at least `max_idle`. Also prunes any handles whose Tokio task already terminated.
    pub async fn list_stalled_in_flight_steps(&self, max_idle: Duration) -> Vec<(String, String, Duration)> {
        let mut stalled = Vec::new();
        let mut finished_keys = Vec::new();
        {
            let mut handles = self.in_flight_step_handles.lock().await;
            for (key, entry) in handles.iter() {
                if entry.handle.is_finished() {
                    finished_keys.push(key.clone());
                    continue;
                }
                let idle = entry.last_activity_at.elapsed();
                if idle >= max_idle {
                    stalled.push((key.0.clone(), key.1.clone(), idle));
                }
            }
            for key in &finished_keys {
                handles.remove(key);
            }
        }
        if !finished_keys.is_empty() {
            let mut in_flight = self.in_flight_steps.lock().await;
            let mut batch_extra = self.shared_batch_extra_steps.lock().await;
            for key in &finished_keys {
                in_flight.remove(key);
                batch_extra.remove(key);
            }
        }
        stalled
    }

    /// Marks `(run_id, task_id)` for immediate re-dispatch if a worker is currently finishing it.
    pub async fn mark_step_deferred_if_in_flight(&self, run_id: &str, task_id: &str) -> bool {
        let key = (run_id.to_string(), task_id.to_string());
        let in_flight = self.in_flight_steps.lock().await;
        if in_flight.contains(&key) {
            self.deferred_redispatch_steps.lock().await.insert(key);
            true
        } else { false }
    }

    /// Atomically finishes `finished` while promoting `next_to_promote` (when present) out of
    /// `shared_batch_extra_steps` so a sequential `serial_resume` chain keeps holding its single
    /// active concurrency slot continuously without waking another run prematurely.
    pub async fn finish_in_flight_step_and_promote_next(
        &self,
        finished: (String, String),
        next_to_promote: Option<(String, String)>,
    ) {
        let runs_to_wake: Vec<String> = {
            let mut in_flight = self.in_flight_steps.lock().await;
            let mut batch_extra = self.shared_batch_extra_steps.lock().await;
            let mut handles = self.in_flight_step_handles.lock().await;
            let mut deferred = self.deferred_redispatch_steps.lock().await;
            let mut runs = Vec::new();
            if let Some(ref next_key) = next_to_promote {
                batch_extra.remove(next_key);
            }
            in_flight.remove(&finished);
            batch_extra.remove(&finished);
            handles.remove(&finished);
            if deferred.remove(&finished) && !runs.contains(&finished.0) {
                runs.push(finished.0.clone());
            }
            if !in_flight.iter().any(|(rid, _)| rid == &finished.0) {
                self.in_flight_run_workspaces.lock().await.remove(&finished.0);
            }
            {
                let mut throttled = self.throttled_dispatch_runs.lock().await;
                if !in_flight.iter().any(|(rid, _)| rid == &finished.0)
                    && throttled.remove(&finished.0)
                    && !runs.contains(&finished.0)
                {
                    runs.push(finished.0.clone());
                }
                if Self::effective_in_flight_slot_count_locked(&in_flight, &batch_extra) < self.max_parallel_steps {
                    for run_id in throttled.drain() {
                        if !runs.contains(&run_id) {
                            runs.push(run_id);
                        }
                    }
                }
            }
            runs
        };
        for run_id in runs_to_wake {
            let _ = self.orchestrator_tx.send(OrchestratorCommand::RunResumed { run_id }).await;
        }
    }

    /// Removes `keys` from `in_flight_steps` and triggers `RunResumed` for any deferred re-dispatches
    /// or capacity-throttled runs waiting on `max_parallel_steps`.
    pub async fn finish_in_flight_steps(&self, keys: &[(String, String)]) {
        let runs_to_wake: Vec<String> = {
            let mut in_flight = self.in_flight_steps.lock().await;
            let mut batch_extra = self.shared_batch_extra_steps.lock().await;
            let mut handles = self.in_flight_step_handles.lock().await;
            let mut deferred = self.deferred_redispatch_steps.lock().await;
            let mut runs = Vec::new();
            let mut finished_runs: HashSet<String> = HashSet::new();
            for key in keys {
                in_flight.remove(key);
                batch_extra.remove(key);
                handles.remove(key);
                finished_runs.insert(key.0.clone());
                if deferred.remove(key) && !runs.contains(&key.0) { runs.push(key.0.clone()); }
            }
            {
                let mut run_ws = self.in_flight_run_workspaces.lock().await;
                for rid in &finished_runs {
                    if !in_flight.iter().any(|(r, _)| r == rid) {
                        run_ws.remove(rid);
                    }
                }
            }
            {
                let mut throttled = self.throttled_dispatch_runs.lock().await;
                for rid in &finished_runs {
                    if !in_flight.iter().any(|(r, _)| r == rid)
                        && throttled.remove(rid)
                        && !runs.contains(rid)
                    {
                        runs.push(rid.clone());
                    }
                }
                if Self::effective_in_flight_slot_count_locked(&in_flight, &batch_extra) < self.max_parallel_steps {
                    for run_id in throttled.drain() {
                        if !runs.contains(&run_id) {
                            runs.push(run_id);
                        }
                    }
                }
            }
            runs
        };
        for run_id in runs_to_wake { let _ = self.orchestrator_tx.send(OrchestratorCommand::RunResumed { run_id }).await; }
    }

    /// Records `approval_id` as handled and enforces `MAX_HANDLED_APPROVALS` FIFO cap.
    /// Returns `true` if `approval_id` was newly recorded, or `false` if already handled.
    pub async fn mark_approval_handled(&self, approval_id: &str) -> bool {
        let mut handled = self.handled_approvals.lock().await;
        if !handled.insert(approval_id.to_string()) { return false; }
        let mut order = self.handled_approval_order.lock().await;
        order.push_back(approval_id.to_string());
        Self::trim_handled_approvals_locked(&mut handled, &mut order, MAX_HANDLED_APPROVALS);
        true
    }

    /// Updates the in-memory Turbo mode toggle cache for `run_id`.
    pub async fn set_run_turbo_mode(&self, run_id: &str, enabled: bool) {
        let mut turbo = self.turbo_runs.lock().await;
        if enabled {
            turbo.insert(run_id.to_string());
        } else {
            turbo.remove(run_id);
        }
    }

    /// Returns `true` if `run_id` is currently cached as Turbo-enabled in memory.
    pub async fn is_run_turbo_enabled(&self, run_id: &str) -> bool {
        self.turbo_runs.lock().await.contains(run_id)
    }

    /// Acquires single-flight ownership for auto-reviewing `approval_id` in Turbo mode.
    /// Returns `true` if newly acquired, or `false` if a Turbo review is already in flight.
    pub async fn try_begin_turbo_review(&self, approval_id: &str) -> bool {
        self.in_flight_turbo_reviews.lock().await.insert(approval_id.to_string())
    }

    /// Releases single-flight Turbo auto-review ownership for `approval_id`.
    pub async fn finish_turbo_review(&self, approval_id: &str) {
        self.in_flight_turbo_reviews.lock().await.remove(approval_id);
    }

    /// Marks `approval_id` as escalated to human review so Turbo sweeps and watchdogs will not re-review it.
    pub async fn mark_turbo_approval_escalated(&self, approval_id: &str) {
        self.escalated_turbo_approvals.lock().await.insert(approval_id.to_string());
    }

    /// Returns `true` if `approval_id` has already been escalated to human review by Turbo mode.
    pub async fn is_turbo_approval_escalated(&self, approval_id: &str) -> bool {
        self.escalated_turbo_approvals.lock().await.contains(approval_id)
    }

    /// Clears Turbo in-memory tracking state for a terminated `run_id` and its associated `approval_ids`.
    pub async fn clear_turbo_run_state(&self, run_id: &str, approval_ids: &[String]) {
        self.turbo_runs.lock().await.remove(run_id);
        if !approval_ids.is_empty() {
            {
                let mut in_flight = self.in_flight_turbo_reviews.lock().await;
                for aid in approval_ids {
                    in_flight.remove(aid);
                }
            }
            {
                let mut escalated = self.escalated_turbo_approvals.lock().await;
                for aid in approval_ids {
                    escalated.remove(aid);
                }
            }
        }
    }

    /// Returns `true` if a background worker is currently executing `todo_id`.
    pub async fn is_todo_in_flight(&self, todo_id: &str) -> bool {
        let mut guard = self.in_flight_todos.lock().await;
        if let Some(handle) = guard.get(todo_id) {
            if handle.is_finished() {
                guard.remove(todo_id);
                false
            } else {
                true
            }
        } else {
            false
        }
    }

    /// Removes `todo_id` from `in_flight_todos` after normal completion or error.
    pub async fn finish_in_flight_todo(&self, todo_id: &str) {
        self.in_flight_todos.lock().await.remove(todo_id);
    }

    /// Aborts an in-flight To-Do worker for `todo_id`, returning `true` if an active handle was aborted.
    pub async fn abort_in_flight_todo(&self, todo_id: &str) -> bool {
        if let Some(handle) = self.in_flight_todos.lock().await.remove(todo_id) {
            let was_active = !handle.is_finished();
            handle.abort();
            was_active
        } else {
            false
        }
    }

    /// Prunes idle `git_repo_locks`, `parent_session_locks`, `run_dispatch_coalesce`,
    /// `throttled_dispatch_runs`, and caps `handled_approvals` to prevent unbounded resident memory
    /// growth across long-lived server runs.
    pub async fn prune_idle_caches(&self) {
        {
            let mut locks = self.git_repo_locks.lock().await;
            locks.retain(|_, lock| Arc::strong_count(lock) > 1 || lock.try_lock().is_err());
            if locks.capacity() > 64 && locks.capacity() > locks.len().saturating_mul(4) { locks.shrink_to_fit(); }
        }
        {
            let mut locks = self.parent_session_locks.lock().await;
            locks.retain(|_, lock| Arc::strong_count(lock) > 1 || lock.try_lock().is_err());
            if locks.capacity() > 64 && locks.capacity() > locks.len().saturating_mul(4) { locks.shrink_to_fit(); }
        }
        {
            let mut locks = self.run_lifecycle_locks.lock().await;
            locks.retain(|_, lock| Arc::strong_count(lock) > 1 || lock.try_lock().is_err());
            if locks.capacity() > 64 && locks.capacity() > locks.len().saturating_mul(4) { locks.shrink_to_fit(); }
        }
        {
            let mut locks = self.workspace_window_locks.lock().await;
            locks.retain(|_, lock| Arc::strong_count(lock) > 1 || lock.try_lock().is_err());
            if locks.capacity() > 64 && locks.capacity() > locks.len().saturating_mul(4) { locks.shrink_to_fit(); }
        }
        {
            let mut coalesce = self.run_dispatch_coalesce.lock().unwrap_or_else(|e| e.into_inner());
            coalesce.retain(|_, entry| entry.in_progress || entry.pending_rerun);
            if coalesce.capacity() > 64 && coalesce.capacity() > coalesce.len().saturating_mul(4) { coalesce.shrink_to_fit(); }
        }
        {
            let mut throttled = self.throttled_dispatch_runs.lock().await;
            if throttled.capacity() > 64 && throttled.capacity() > throttled.len().saturating_mul(4) { throttled.shrink_to_fit(); }
        }
        {
            let mut handled = self.handled_approvals.lock().await;
            let mut order = self.handled_approval_order.lock().await;
            Self::trim_handled_approvals_locked(&mut handled, &mut order, MAX_HANDLED_APPROVALS);
        }
        {
            let mut turbo = self.turbo_runs.lock().await;
            if turbo.capacity() > 64 && turbo.capacity() > turbo.len().saturating_mul(4) { turbo.shrink_to_fit(); }
        }
        {
            let mut escalated = self.escalated_turbo_approvals.lock().await;
            if escalated.capacity() > 64 && escalated.capacity() > escalated.len().saturating_mul(4) { escalated.shrink_to_fit(); }
        }
        {
            let mut todos = self.in_flight_todos.lock().await;
            todos.retain(|_, handle| !handle.is_finished());
            if todos.capacity() > 64 && todos.capacity() > todos.len().saturating_mul(4) { todos.shrink_to_fit(); }
        }
    }

    fn trim_handled_approvals_locked(handled: &mut HashSet<String>, order: &mut VecDeque<String>, max_entries: usize) {
        while handled.len() > max_entries {
            if let Some(oldest) = order.pop_front() { handled.remove(&oldest); } else if let Some(any_key) = handled.iter().next().cloned() { handled.remove(&any_key); } else { break; }
        }
        while order.len() > max_entries.saturating_mul(2) { order.pop_front(); }
        if handled.capacity() > max_entries.saturating_mul(2)
            && handled.capacity() > handled.len().saturating_mul(4)
        { handled.shrink_to_fit(); }
        if order.capacity() > max_entries.saturating_mul(2)
            && order.capacity() > order.len().saturating_mul(4)
        { order.shrink_to_fit(); }
    }

    /// Registers a `oneshot::Sender<ApprovalDecision>` for a runtime approval bridged to
    /// Lokiro's `approvals` table (`approval_id`).
    pub async fn register_runtime_approval(&self, approval_id: String, responder: oneshot::Sender<ApprovalDecision>) {
        self.pending_runtime_approvals.lock().await.insert(approval_id, responder);
    }

    /// Relays a resolved approval decision to any waiting runtime adapter (`CodexAppServerAdapter`).
    /// Returns `true` if a waiting oneshot channel was found and notified.
    pub async fn relay_runtime_approval(&self, approval_id: &str, approved: bool) -> bool {
        let sender = self.pending_runtime_approvals.lock().await.remove(approval_id);
        if let Some(tx) = sender {
            let decision = if approved { ApprovalDecision::Accept } else { ApprovalDecision::Decline };
            let _ = tx.send(decision);
            true
        } else { false }
    }

    /// Acquires or creates a per-repository mutex to serialize `git worktree` and `git merge`
    /// metadata mutations on the shared `.git` directory.
    pub async fn repo_lock(&self, repo_root: PathBuf) -> Arc<Mutex<()>> {
        let mut guard = self.git_repo_locks.lock().await;
        guard.entry(repo_root).or_insert_with(|| Arc::new(Mutex::new(()))).clone()
    }

    /// Acquires or creates a per-`run_id` lifecycle mutex so async terminal cleanup (e.g.
    /// `run.failed` worktree checkpointing) and an immediate `run.resumed` dispatch for the same
    /// run never collide on the same worktree or abort newly-resumed workers.
    pub async fn run_lifecycle_lock(&self, run_id: &str) -> Arc<Mutex<()>> {
        let mut guard = self.run_lifecycle_locks.lock().await;
        guard.entry(run_id.to_string()).or_insert_with(|| Arc::new(Mutex::new(()))).clone()
    }

    /// Acquires or creates a per-`workspace_id` single-window mutex used to serialize To-Do and
    /// single-window critical sections when the workspace runs in `sequential_single_window` mode.
    pub async fn workspace_window_lock(&self, workspace_id: &str) -> Arc<Mutex<()>> {
        let mut guard = self.workspace_window_locks.lock().await;
        guard.entry(workspace_id.to_string()).or_insert_with(|| Arc::new(Mutex::new(()))).clone()
    }

    /// Caches the default [`ExecutionMode`] for `workspace_id` in memory.
    pub async fn set_workspace_execution_mode(&self, workspace_id: &str, mode: ExecutionMode) {
        self.workspace_execution_modes
            .write()
            .await
            .insert(workspace_id.to_string(), mode);
    }

    /// Reads the cached default [`ExecutionMode`] for `workspace_id`, if populated.
    pub async fn get_workspace_execution_mode_cached(&self, workspace_id: &str) -> Option<ExecutionMode> {
        self.workspace_execution_modes.read().await.get(workspace_id).copied()
    }

    /// Caches the active [`ExecutionMode`] for `run_id` in memory.
    pub async fn set_run_execution_mode(&self, run_id: &str, mode: ExecutionMode) {
        self.run_execution_modes
            .write()
            .await
            .insert(run_id.to_string(), mode);
    }

    /// Reads the cached [`ExecutionMode`] for `run_id`, if populated.
    pub async fn get_run_execution_mode_cached(&self, run_id: &str) -> Option<ExecutionMode> {
        self.run_execution_modes.read().await.get(run_id).copied()
    }

    /// Records the owning `workspace_id` for an active `run_id` with in-flight steps.
    pub async fn register_in_flight_run_workspace(&self, run_id: &str, workspace_id: &str) {
        self.in_flight_run_workspaces
            .lock()
            .await
            .insert(run_id.to_string(), workspace_id.to_string());
    }

    /// Returns `true` if `in_flight` currently holds any active step for `run_id` or for any
    /// other active run belonging to `workspace_id`.
    pub(crate) async fn has_in_flight_step_for_run_or_workspace_locked(
        &self,
        in_flight: &HashSet<(String, String)>,
        run_id: &str,
        workspace_id: &str,
    ) -> bool {
        if in_flight.iter().any(|(rid, _)| rid == run_id) {
            return true;
        }
        let run_ws = self.in_flight_run_workspaces.lock().await;
        in_flight.iter().any(|(rid, _)| {
            run_ws.get(rid).is_some_and(|ws| ws == workspace_id)
        })
    }

    /// Formats a workspace-namespaced shared session scope key so multi-task sessions
    /// never collide or leak across different workspaces.
    pub fn workspace_session_scope(workspace_id: &str, run_id: Option<&str>) -> String {
        match run_id.map(str::trim).filter(|s| !s.is_empty()) { Some(rid) => format!("ws:{workspace_id}:run:{rid}"), None => format!("ws:{workspace_id}") }
    }

    /// Acquires or creates a per-`(scope_key, parent_task_id)` mutex to serialize multi-turn
    /// session resumption across siblings sharing the same provider thread.
    pub async fn parent_session_lock(&self, scope_key: String, parent_task_id: String) -> Arc<Mutex<()>> {
        let mut guard = self.parent_session_locks.lock().await;
        guard.entry((scope_key, parent_task_id)).or_insert_with(|| Arc::new(Mutex::new(()))).clone()
    }

    /// Acquires or creates a workspace-isolated parent session lock keyed by
    /// `(ws:<workspace_id>[:run:<run_id>], parent_task_id)`.
    pub async fn workspace_parent_session_lock(&self, workspace_id: &str, run_id: Option<&str>, parent_task_id: &str) -> Arc<Mutex<()>> {
        let scope_key = Self::workspace_session_scope(workspace_id, run_id);
        self.parent_session_lock(scope_key, parent_task_id.to_string()).await
    }

    /// Mirrors newly acquired SQLite file leases into the in-memory `LeaseManager`.
    pub fn track_leases(&self, leases: &[lokiro_core::FileLease]) { for lease in leases { let _ = self.lease_mgr.track(lease.clone()); } }

    /// Reconciles the in-memory `LeaseManager` for `workspace_id` against authoritative SQLite
    /// `file_leases` using a monotonic snapshot sequence so concurrent acquisitions are preserved.
    pub async fn reconcile_workspace_leases(&self, workspace_id: &str) {
        let snapshot_seq = self.lease_mgr.current_seq();
        if let Ok(active) = self.store.list_active_leases(workspace_id).await {
            let _ = self.lease_mgr.reconcile_workspace(workspace_id, active, snapshot_seq);
        }
    }

    /// Reconciles the in-memory `LeaseManager` across all workspaces against authoritative SQLite
    /// `file_leases`.
    pub async fn reconcile_all_leases(&self) {
        if let Ok(workspaces) = self.store.list_workspaces().await { for ws in workspaces { self.reconcile_workspace_leases(&ws.id).await; } }
    }
}
