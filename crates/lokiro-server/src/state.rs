//! Shared application state for the Lokiro HTTP/WebSocket control plane and orchestrator.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::Hash;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use tokio::sync::{Mutex, RwLock, Semaphore, mpsc, oneshot};
use tokio::task::{AbortHandle, JoinHandle};

use lokiro_runtime::{AntigravityConversationAdapter, ApprovalDecision, ConversationTurn, LeaseManager, WorktreeInfo, WorktreeManager};
use lokiro_store::Store;
use serde::{Deserialize, Serialize};

pub use lokiro_core::ExecutionMode;

/// Incremental context note carried forward across turns in a shared single-window conversation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IncrementalDialogueNote {
    pub id: String,
    pub source_task_id: String,
    pub source_task_title: String,
    #[serde(alias = "content")]
    pub note: String,
    pub created_at: String,
}

pub const MAX_CONCURRENT_CONFLICT_RESOLUTIONS: usize = 4;
pub const DEFAULT_MAX_PARALLEL_STEPS: usize = 12;
pub const MAX_HANDLED_APPROVALS: usize = 2048;

#[derive(Debug, Clone)]
pub enum OrchestratorCommand {
    DispatchMock { run_id: String },
    DispatchLive { run_id: String },
    RunResumed { run_id: String },
    RunCancelled { run_id: String },
    RecoverRun { run_id: String },
    ApprovalResolved { approval_id: String, approved: bool, continue_with_supplement: bool, auto_redispatch: bool },
    RetryConflictResolution { conflict_id: String, human_guidance: Option<String> },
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

#[derive(Debug, Clone)]
pub struct PendingWorktreeMerge { pub worktree: WorktreeInfo, pub target_branch: String, pub run_id: String, pub task_id: String }
#[derive(Debug, Clone, Default)]
pub struct OrchestratorModelOverride { pub provider: Option<lokiro_core::AgentProvider>, pub model: Option<String>, pub effort: Option<lokiro_core::ReasoningEffort> }
#[derive(Debug, Clone)]
pub struct SharedConversationSession {
    pub conversation_id: String, pub provider: lokiro_core::AgentProvider, pub transport: lokiro_core::AgentTransport,
    pub model: Option<String>, pub turns: Vec<ConversationTurn>, pub frozen_system_prompt: Option<String>,
    pub prefix_sha256: Option<String>, pub seen_doc_versions: BTreeMap<String, i64>, pub seen_message_ids: Vec<String>,
    pub seen_handoff_fingerprints: BTreeMap<String, String>, pub seen_supplement_count: usize, pub seen_task_ids: Vec<String>,
    /// Pending incremental context notes queued for injection into subsequent same-window turns.
    pub pending_incremental_notes: Vec<IncrementalDialogueNote>,
    /// IDs of incremental dialogue notes already injected into a previous same-window turn.
    pub delivered_incremental_note_ids: Vec<String>,
    /// Ordered sequence of task IDs executed inside this single conversation window.
    pub window_task_sequence: Vec<String>,
    /// Automatic same-window clarification round count per `task_id` (capped by `MAX_CLARIFICATION_ROUNDS`).
    pub clarification_rounds_by_task: BTreeMap<String, u32>,
}
#[derive(Debug, Clone, Default)]
pub struct AntigravitySessionOverride {
    pub ls_base_url: Option<String>, pub csrf_token: Option<String>, pub host_project_id: Option<String>,
    pub host_workspace_root: Option<String>, pub local_discovery_paths: Option<lokiro_runtime::LocalProjectDiscoveryPaths>,
}

pub type ParentSessionLocks = Arc<Mutex<HashMap<(String, String), Arc<Mutex<()>>>>>;

#[derive(Debug, Clone)]
pub struct InFlightStepEntry { pub handle: AbortHandle, pub started_at: Instant, pub last_activity_at: Instant }
#[derive(Debug, Default)]
pub struct RunDispatchCoalesceEntry {
    pub in_progress: bool, pub pending_rerun: bool, pub pending_advance: bool,
    pub pending_workspace_id: Option<String>, pub pending_context: Option<String>,
}

/// Cancellation-safe RAII guard owning the active single-flight dispatch slot for `run_id`.
pub struct CoalescedDispatchGuard {
    map: Arc<StdMutex<HashMap<String, RunDispatchCoalesceEntry>>>,
    orchestrator_tx: mpsc::Sender<OrchestratorCommand>, run_id: String, released: bool,
}
impl CoalescedDispatchGuard {
    pub fn finish_or_take_next(&mut self) -> Option<(bool, Option<String>, String)> {
        let mut guard = self.map.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = guard.get_mut(&self.run_id) && e.pending_rerun {
            e.pending_rerun = false;
            return Some((std::mem::take(&mut e.pending_advance), e.pending_workspace_id.take(), e.pending_context.take().unwrap_or_else(|| "coalesced".to_string())));
        }
        guard.remove(&self.run_id);
        self.released = true;
        None
    }
}
impl Drop for CoalescedDispatchGuard {
    fn drop(&mut self) {
        if self.released { return; }
        if self.map.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.run_id).is_some_and(|e| e.pending_rerun) {
            let _ = self.orchestrator_tx.try_send(OrchestratorCommand::RunResumed { run_id: self.run_id.clone() });
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    pub store: Store, pub worktree_mgr: Arc<WorktreeManager>, pub lease_mgr: Arc<LeaseManager>, pub http_port: u16,
    pub orchestrator_tx: mpsc::Sender<OrchestratorCommand>,
    pub active_runs: Arc<RwLock<HashMap<String, JoinHandle<()>>>>,
    pub antigravity_conversation_override: Arc<RwLock<Option<AntigravityConversationAdapter>>>,
    pub antigravity_session_override: Arc<RwLock<Option<AntigravitySessionOverride>>>,
    pub antigravity_models_fingerprint: Arc<RwLock<Option<String>>>,
    pub antigravity_models_poll_interval: Option<Duration>,
    pub parent_session_locks: ParentSessionLocks,
    pub in_flight_steps: Arc<Mutex<HashSet<(String, String)>>>,
    pub shared_batch_extra_steps: Arc<Mutex<HashSet<(String, String)>>>,
    pub in_flight_step_handles: Arc<Mutex<HashMap<(String, String), InFlightStepEntry>>>,
    pub deferred_redispatch_steps: Arc<Mutex<HashSet<(String, String)>>>,
    pub throttled_dispatch_runs: Arc<Mutex<HashSet<String>>>,
    pub run_dispatch_coalesce: Arc<StdMutex<HashMap<String, RunDispatchCoalesceEntry>>>,
    pub max_parallel_steps: usize, pub watchdog_running: Arc<AtomicBool>,
    pub scheduler_running: Arc<AtomicBool>, pub scheduler_tick_lock: Arc<Mutex<()>>,
    pub in_flight_scheduled_tasks: Arc<StdMutex<HashSet<String>>>,
    pub in_flight_conflicts: Arc<Mutex<HashSet<String>>>, pub conflict_resolution_semaphore: Arc<Semaphore>,
    pub handled_approvals: Arc<Mutex<HashSet<String>>>, handled_approval_order: Arc<Mutex<VecDeque<String>>>,
    pub turbo_runs: Arc<Mutex<HashSet<String>>>, pub in_flight_turbo_reviews: Arc<Mutex<HashSet<String>>>,
    pub escalated_turbo_approvals: Arc<Mutex<HashSet<String>>>,
    pub pending_runtime_approvals: Arc<Mutex<HashMap<String, oneshot::Sender<ApprovalDecision>>>>,
    pub in_flight_todos: Arc<Mutex<HashMap<String, AbortHandle>>>,
    pub git_repo_locks: Arc<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>>,
    pub run_lifecycle_locks: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
    /// Workspace-level default execution mode cache (backed durably by `workspaces.default_execution_mode`).
    pub workspace_execution_modes: Arc<RwLock<HashMap<String, ExecutionMode>>>,
    /// Run-level execution mode cache (backed durably by `workflow_runs.execution_mode`).
    pub run_execution_modes: Arc<RwLock<HashMap<String, ExecutionMode>>>,
    /// Per-workspace mutex serializing single-window To-Do / sequential executions in the same workspace.
    pub workspace_window_locks: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
    /// Maps active `run_id -> workspace_id` for tracked `in_flight_steps` so single-window dispatch
    /// can check workspace-wide occupancy under `in_flight_steps` without extra DB lookups.
    pub in_flight_run_workspaces: Arc<Mutex<HashMap<String, String>>>,
}

fn env_usize(name: &str) -> Option<usize> { std::env::var(name).ok().and_then(|v| v.trim().parse().ok()) }
fn oversized(cap: usize, len: usize, floor: usize) -> bool { cap > floor && cap > len.saturating_mul(4) }
async fn get_or_init_lock<K: Eq + Hash>(map: &Mutex<HashMap<K, Arc<Mutex<()>>>>, key: K) -> Arc<Mutex<()>> {
    map.lock().await.entry(key).or_insert_with(|| Arc::new(Mutex::new(()))).clone()
}
async fn prune_lock_map<K: Eq + Hash>(map: &Mutex<HashMap<K, Arc<Mutex<()>>>>) {
    let mut g = map.lock().await;
    g.retain(|_, lock| Arc::strong_count(lock) > 1 || lock.try_lock().is_err());
    if oversized(g.capacity(), g.len(), 64) { g.shrink_to_fit(); }
}
async fn shrink_set(set: &Mutex<HashSet<String>>) {
    let mut g = set.lock().await;
    if oversized(g.capacity(), g.len(), 64) { g.shrink_to_fit(); }
}

impl AppState {
    pub fn conflict_guard_key(run_id: &str, task_id: &str) -> String { format!("{run_id}:{task_id}") }
    pub fn max_parallel_steps_from_env() -> usize { env_usize("LOKIRO_MAX_PARALLEL_STEPS").filter(|&n| n >= 1).unwrap_or(DEFAULT_MAX_PARALLEL_STEPS) }
    pub fn max_concurrent_conflict_resolutions_from_env() -> usize {
        env_usize("LOKIRO_MAX_CONCURRENT_CONFLICT_RESOLUTIONS").map_or(MAX_CONCURRENT_CONFLICT_RESOLUTIONS, |n| n.clamp(1, 15))
    }
    pub(crate) fn effective_in_flight_slot_count_locked(in_flight: &HashSet<(String, String)>, batch_extra: &HashSet<(String, String)>) -> usize {
        in_flight.iter().filter(|k| !batch_extra.contains(*k)).count()
    }
    pub async fn promote_batch_slot(&self, run_id: &str, task_id: &str) { self.shared_batch_extra_steps.lock().await.remove(&(run_id.to_string(), task_id.to_string())); }
    pub fn new(store: Store) -> (Self, mpsc::Receiver<OrchestratorCommand>) { Self::with_port(store, 7420) }

    pub fn with_port(store: Store, http_port: u16) -> (Self, mpsc::Receiver<OrchestratorCommand>) {
        let (orchestrator_tx, orchestrator_rx) = mpsc::channel(256);
        let state = Self {
            store, worktree_mgr: Arc::new(WorktreeManager::new()), lease_mgr: Arc::new(LeaseManager::new()),
            http_port, orchestrator_tx, active_runs: Arc::default(), antigravity_conversation_override: Arc::default(),
            antigravity_session_override: Arc::default(), antigravity_models_fingerprint: Arc::default(),
            antigravity_models_poll_interval: None, parent_session_locks: Arc::default(), in_flight_steps: Arc::default(),
            shared_batch_extra_steps: Arc::default(), in_flight_step_handles: Arc::default(), deferred_redispatch_steps: Arc::default(),
            throttled_dispatch_runs: Arc::default(), run_dispatch_coalesce: Arc::default(), max_parallel_steps: Self::max_parallel_steps_from_env(),
            watchdog_running: Arc::default(), scheduler_running: Arc::default(), scheduler_tick_lock: Arc::default(),
            in_flight_scheduled_tasks: Arc::default(), in_flight_conflicts: Arc::default(),
            conflict_resolution_semaphore: Arc::new(Semaphore::new(Self::max_concurrent_conflict_resolutions_from_env())),
            handled_approvals: Arc::default(), handled_approval_order: Arc::default(), turbo_runs: Arc::default(),
            in_flight_turbo_reviews: Arc::default(), escalated_turbo_approvals: Arc::default(), pending_runtime_approvals: Arc::default(),
            in_flight_todos: Arc::default(), git_repo_locks: Arc::default(), run_lifecycle_locks: Arc::default(),
            workspace_execution_modes: Arc::default(), run_execution_modes: Arc::default(),
            workspace_window_locks: Arc::default(), in_flight_run_workspaces: Arc::default(),
        };
        (state, orchestrator_rx)
    }

    pub fn with_max_parallel_steps(mut self, max_steps: usize) -> Self { self.max_parallel_steps = max_steps.max(1); self }

    /// Overrides the Antigravity model catalog background poll interval (primarily for deterministic tests).
    pub fn with_antigravity_models_poll_interval(mut self, interval: Duration) -> Self {
        self.antigravity_models_poll_interval = Some(interval.max(Duration::from_millis(10)));
        self
    }

    pub fn try_begin_coalesced_dispatch(&self, run_id: &str, advance: bool, workspace_id: Option<&str>, context: &str) -> Option<CoalescedDispatchGuard> {
        let mut guard = self.run_dispatch_coalesce.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.entry(run_id.to_string()).or_default();
        if entry.in_progress {
            entry.pending_rerun = true;
            entry.pending_advance |= advance;
            if let Some(ws) = workspace_id { entry.pending_workspace_id = Some(ws.to_string()); }
            entry.pending_context = Some(context.to_string());
            return None;
        }
        *entry = RunDispatchCoalesceEntry { in_progress: true, ..Default::default() };
        Some(CoalescedDispatchGuard { map: Arc::clone(&self.run_dispatch_coalesce), orchestrator_tx: self.orchestrator_tx.clone(), run_id: run_id.to_string(), released: false })
    }

    pub async fn mark_run_throttled(&self, run_id: &str) { self.throttled_dispatch_runs.lock().await.insert(run_id.to_string()); }
    pub fn try_begin_watchdog_tick(&self) -> bool { self.watchdog_running.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok() }
    pub fn end_watchdog_tick(&self) { self.watchdog_running.store(false, Ordering::Release); }

    pub fn try_begin_scheduler_tick(&self) -> bool { self.scheduler_running.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok() }
    pub fn end_scheduler_tick(&self) { self.scheduler_running.store(false, Ordering::Release); }
    pub fn try_begin_scheduled_task(&self, task_id: &str) -> bool { self.in_flight_scheduled_tasks.lock().unwrap_or_else(|e| e.into_inner()).insert(task_id.to_string()) }
    pub fn end_scheduled_task(&self, task_id: &str) { self.in_flight_scheduled_tasks.lock().unwrap_or_else(|e| e.into_inner()).remove(task_id); }
    pub async fn register_in_flight_step_handle(&self, run_id: &str, task_id: &str, handle: AbortHandle) {
        let key = (run_id.to_string(), task_id.to_string());
        let in_flight = self.in_flight_steps.lock().await;
        if !in_flight.contains(&key) || handle.is_finished() { return; }
        let now = Instant::now();
        self.in_flight_step_handles.lock().await.insert(key, InFlightStepEntry { handle, started_at: now, last_activity_at: now });
    }

    pub async fn touch_in_flight_step(&self, run_id: &str, task_id: &str) {
        if let Some(entry) = self.in_flight_step_handles.lock().await.get_mut(&(run_id.to_string(), task_id.to_string())) {
            entry.last_activity_at = Instant::now();
        }
    }

    async fn wake_runs(&self, runs: Vec<String>) {
        for run_id in runs { let _ = self.orchestrator_tx.send(OrchestratorCommand::RunResumed { run_id }).await; }
    }

    async fn drain_throttled_into(&self, in_flight: &HashSet<(String, String)>, batch_extra: &HashSet<(String, String)>, out: &mut Vec<String>, exclude: Option<&str>) {
        if Self::effective_in_flight_slot_count_locked(in_flight, batch_extra) < self.max_parallel_steps {
            for rid in self.throttled_dispatch_runs.lock().await.drain() {
                if exclude != Some(rid.as_str()) && !out.contains(&rid) { out.push(rid); }
            }
        }
    }

    pub async fn abort_in_flight_run_steps(&self, run_id: &str) -> Vec<String> {
        let (mut aborted_tasks, mut runs_to_wake) = (Vec::new(), Vec::new());
        {
            let mut in_flight = self.in_flight_steps.lock().await;
            let mut batch_extra = self.shared_batch_extra_steps.lock().await;
            let mut handles = self.in_flight_step_handles.lock().await;
            let mut deferred = self.deferred_redispatch_steps.lock().await;
            let keys: Vec<(String, String)> = handles.keys().chain(in_flight.iter()).filter(|(r, _)| r == run_id).cloned().collect();
            for key in keys {
                if let Some(e) = handles.remove(&key) { e.handle.abort(); }
                in_flight.remove(&key); batch_extra.remove(&key); deferred.remove(&key);
                if !aborted_tasks.contains(&key.1) { aborted_tasks.push(key.1); }
            }
            if !aborted_tasks.is_empty() {
                self.in_flight_run_workspaces.lock().await.remove(run_id);
                self.drain_throttled_into(&in_flight, &batch_extra, &mut runs_to_wake, Some(run_id)).await;
            }
        }
        self.wake_runs(runs_to_wake).await;
        aborted_tasks
    }

    pub async fn abort_in_flight_step(&self, run_id: &str, task_id: &str) -> bool {
        let (key, mut runs_to_wake) = ((run_id.to_string(), task_id.to_string()), Vec::new());
        let removed = {
            let mut in_flight = self.in_flight_steps.lock().await;
            let mut batch_extra = self.shared_batch_extra_steps.lock().await;
            let mut handles = self.in_flight_step_handles.lock().await;
            let mut deferred = self.deferred_redispatch_steps.lock().await;
            let had_handle = handles.remove(&key).inspect(|e| e.handle.abort()).is_some();
            let removed = in_flight.remove(&key) || had_handle;
            batch_extra.remove(&key); deferred.remove(&key);
            if removed {
                if !in_flight.iter().any(|(rid, _)| rid == run_id) {
                    self.in_flight_run_workspaces.lock().await.remove(run_id);
                }
                if self.throttled_dispatch_runs.lock().await.remove(run_id) && !runs_to_wake.iter().any(|r| r == run_id) {
                    runs_to_wake.push(run_id.to_string());
                }
                self.drain_throttled_into(&in_flight, &batch_extra, &mut runs_to_wake, None).await;
            }
            removed
        };
        self.wake_runs(runs_to_wake).await;
        removed
    }

    pub async fn list_stalled_in_flight_steps(&self, max_idle: Duration) -> Vec<(String, String, Duration)> {
        let (mut stalled, mut finished_keys) = (Vec::new(), Vec::new());
        {
            let mut handles = self.in_flight_step_handles.lock().await;
            for (key, entry) in handles.iter() {
                if entry.handle.is_finished() { finished_keys.push(key.clone()); continue; }
                let idle = entry.last_activity_at.elapsed();
                if idle >= max_idle { stalled.push((key.0.clone(), key.1.clone(), idle)); }
            }
            for key in &finished_keys { handles.remove(key); }
        }
        if !finished_keys.is_empty() {
            let (mut in_flight, mut batch_extra) = (self.in_flight_steps.lock().await, self.shared_batch_extra_steps.lock().await);
            for key in &finished_keys { in_flight.remove(key); batch_extra.remove(key); }
        }
        stalled
    }

    pub async fn mark_step_deferred_if_in_flight(&self, run_id: &str, task_id: &str) -> bool {
        let key = (run_id.to_string(), task_id.to_string());
        let in_flight = self.in_flight_steps.lock().await;
        if in_flight.contains(&key) { self.deferred_redispatch_steps.lock().await.insert(key); true } else { false }
    }

    /// Atomically finishes `finished` while promoting `next_to_promote` (when present) out of
    /// `shared_batch_extra_steps` so a sequential `serial_resume` chain keeps holding its single
    /// active concurrency slot continuously without waking another run prematurely.
    pub async fn finish_in_flight_step_and_promote_next(&self, finished: (String, String), next_to_promote: Option<(String, String)>) {
        let mut runs_to_wake = Vec::new();
        {
            let mut in_flight = self.in_flight_steps.lock().await;
            let mut batch_extra = self.shared_batch_extra_steps.lock().await;
            let mut handles = self.in_flight_step_handles.lock().await;
            let mut deferred = self.deferred_redispatch_steps.lock().await;
            if let Some(ref next_key) = next_to_promote { batch_extra.remove(next_key); }
            in_flight.remove(&finished); batch_extra.remove(&finished); handles.remove(&finished);
            if deferred.remove(&finished) && !runs_to_wake.contains(&finished.0) { runs_to_wake.push(finished.0.clone()); }
            if !in_flight.iter().any(|(rid, _)| rid == &finished.0) {
                self.in_flight_run_workspaces.lock().await.remove(&finished.0);
                if self.throttled_dispatch_runs.lock().await.remove(&finished.0) && !runs_to_wake.contains(&finished.0) {
                    runs_to_wake.push(finished.0.clone());
                }
            }
            self.drain_throttled_into(&in_flight, &batch_extra, &mut runs_to_wake, None).await;
        }
        self.wake_runs(runs_to_wake).await;
    }
    pub async fn finish_in_flight_steps(&self, keys: &[(String, String)]) {
        let mut runs_to_wake = Vec::new();
        {
            let mut in_flight = self.in_flight_steps.lock().await;
            let mut batch_extra = self.shared_batch_extra_steps.lock().await;
            let mut handles = self.in_flight_step_handles.lock().await;
            let mut deferred = self.deferred_redispatch_steps.lock().await;
            let mut finished_runs: HashSet<String> = HashSet::new();
            for key in keys {
                in_flight.remove(key); batch_extra.remove(key); handles.remove(key);
                finished_runs.insert(key.0.clone());
                if deferred.remove(key) && !runs_to_wake.contains(&key.0) { runs_to_wake.push(key.0.clone()); }
            }
            {
                let mut run_ws = self.in_flight_run_workspaces.lock().await;
                let mut throttled = self.throttled_dispatch_runs.lock().await;
                for rid in &finished_runs {
                    if !in_flight.iter().any(|(r, _)| r == rid) {
                        run_ws.remove(rid);
                        if throttled.remove(rid) && !runs_to_wake.contains(rid) {
                            runs_to_wake.push(rid.clone());
                        }
                    }
                }
            }
            self.drain_throttled_into(&in_flight, &batch_extra, &mut runs_to_wake, None).await;
        }
        self.wake_runs(runs_to_wake).await;
    }

    pub async fn mark_approval_handled(&self, approval_id: &str) -> bool {
        let mut handled = self.handled_approvals.lock().await;
        if !handled.insert(approval_id.to_string()) { return false; }
        let mut order = self.handled_approval_order.lock().await;
        order.push_back(approval_id.to_string());
        Self::trim_handled_approvals_locked(&mut handled, &mut order, MAX_HANDLED_APPROVALS);
        true
    }

    pub async fn set_run_turbo_mode(&self, run_id: &str, enabled: bool) {
        let mut t = self.turbo_runs.lock().await;
        if enabled { t.insert(run_id.to_string()); } else { t.remove(run_id); }
    }
    pub async fn is_run_turbo_enabled(&self, run_id: &str) -> bool { self.turbo_runs.lock().await.contains(run_id) }
    pub async fn try_begin_turbo_review(&self, approval_id: &str) -> bool { self.in_flight_turbo_reviews.lock().await.insert(approval_id.to_string()) }
    pub async fn finish_turbo_review(&self, approval_id: &str) { self.in_flight_turbo_reviews.lock().await.remove(approval_id); }
    pub async fn mark_turbo_approval_escalated(&self, approval_id: &str) { self.escalated_turbo_approvals.lock().await.insert(approval_id.to_string()); }
    pub async fn is_turbo_approval_escalated(&self, approval_id: &str) -> bool { self.escalated_turbo_approvals.lock().await.contains(approval_id) }

    pub async fn clear_turbo_run_state(&self, run_id: &str, approval_ids: &[String]) {
        self.turbo_runs.lock().await.remove(run_id);
        if !approval_ids.is_empty() {
            { let mut g = self.in_flight_turbo_reviews.lock().await; for aid in approval_ids { g.remove(aid); } }
            { let mut g = self.escalated_turbo_approvals.lock().await; for aid in approval_ids { g.remove(aid); } }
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
    /// `throttled_dispatch_runs`, `in_flight_todos`, and caps `handled_approvals` to prevent
    /// unbounded resident memory growth across long-lived server runs.
    pub async fn prune_idle_caches(&self) {
        prune_lock_map(&self.git_repo_locks).await;
        prune_lock_map(&self.parent_session_locks).await;
        prune_lock_map(&self.run_lifecycle_locks).await;
        prune_lock_map(&self.workspace_window_locks).await;
        {
            let mut c = self.run_dispatch_coalesce.lock().unwrap_or_else(|e| e.into_inner());
            c.retain(|_, e| e.in_progress || e.pending_rerun);
            if oversized(c.capacity(), c.len(), 64) { c.shrink_to_fit(); }
        }
        shrink_set(&self.throttled_dispatch_runs).await;
        {
            let mut h = self.handled_approvals.lock().await;
            let mut o = self.handled_approval_order.lock().await;
            Self::trim_handled_approvals_locked(&mut h, &mut o, MAX_HANDLED_APPROVALS);
        }
        shrink_set(&self.turbo_runs).await;
        shrink_set(&self.escalated_turbo_approvals).await;
        {
            let mut todos = self.in_flight_todos.lock().await;
            todos.retain(|_, handle| !handle.is_finished());
            if oversized(todos.capacity(), todos.len(), 64) { todos.shrink_to_fit(); }
        }
    }

    fn trim_handled_approvals_locked(handled: &mut HashSet<String>, order: &mut VecDeque<String>, max_entries: usize) {
        while handled.len() > max_entries {
            if let Some(k) = order.pop_front().or_else(|| handled.iter().next().cloned()) { handled.remove(&k); } else { break; }
        }
        let floor = max_entries.saturating_mul(2);
        while order.len() > floor { order.pop_front(); }
        if oversized(handled.capacity(), handled.len(), floor) { handled.shrink_to_fit(); }
        if oversized(order.capacity(), order.len(), floor) { order.shrink_to_fit(); }
    }

    pub async fn register_runtime_approval(&self, approval_id: String, responder: oneshot::Sender<ApprovalDecision>) {
        self.pending_runtime_approvals.lock().await.insert(approval_id, responder);
    }
    pub async fn relay_runtime_approval(&self, approval_id: &str, approved: bool) -> bool {
        let sender = self.pending_runtime_approvals.lock().await.remove(approval_id);
        sender.is_some_and(|tx| { let _ = tx.send(if approved { ApprovalDecision::Accept } else { ApprovalDecision::Decline }); true })
    }
    pub async fn repo_lock(&self, repo_root: PathBuf) -> Arc<Mutex<()>> { get_or_init_lock(&self.git_repo_locks, repo_root).await }
    pub async fn run_lifecycle_lock(&self, run_id: &str) -> Arc<Mutex<()>> { get_or_init_lock(&self.run_lifecycle_locks, run_id.to_string()).await }

    /// Acquires or creates a per-`workspace_id` single-window mutex used to serialize To-Do and
    /// single-window critical sections when the workspace runs in `sequential_single_window` mode.
    pub async fn workspace_window_lock(&self, workspace_id: &str) -> Arc<Mutex<()>> {
        get_or_init_lock(&self.workspace_window_locks, workspace_id.to_string()).await
    }

    /// Caches the default [`ExecutionMode`] for `workspace_id` in memory.
    pub async fn set_workspace_execution_mode(&self, workspace_id: &str, mode: ExecutionMode) {
        self.workspace_execution_modes.write().await.insert(workspace_id.to_string(), mode);
    }

    /// Reads the cached default [`ExecutionMode`] for `workspace_id`, if populated.
    pub async fn get_workspace_execution_mode_cached(&self, workspace_id: &str) -> Option<ExecutionMode> {
        self.workspace_execution_modes.read().await.get(workspace_id).copied()
    }

    /// Caches the active [`ExecutionMode`] for `run_id` in memory.
    pub async fn set_run_execution_mode(&self, run_id: &str, mode: ExecutionMode) {
        self.run_execution_modes.write().await.insert(run_id.to_string(), mode);
    }

    /// Reads the cached [`ExecutionMode`] for `run_id`, if populated.
    pub async fn get_run_execution_mode_cached(&self, run_id: &str) -> Option<ExecutionMode> {
        self.run_execution_modes.read().await.get(run_id).copied()
    }

    /// Records the owning `workspace_id` for an active `run_id` with in-flight steps.
    pub async fn register_in_flight_run_workspace(&self, run_id: &str, workspace_id: &str) {
        self.in_flight_run_workspaces.lock().await.insert(run_id.to_string(), workspace_id.to_string());
    }

    /// Returns `true` if `in_flight` currently holds any active step for `run_id` or for any
    /// other active run belonging to `workspace_id`.
    pub(crate) async fn has_in_flight_step_for_run_or_workspace_locked(
        &self, in_flight: &HashSet<(String, String)>, run_id: &str, workspace_id: &str,
    ) -> bool {
        if in_flight.iter().any(|(rid, _)| rid == run_id) { return true; }
        let run_ws = self.in_flight_run_workspaces.lock().await;
        in_flight.iter().any(|(rid, _)| run_ws.get(rid).is_some_and(|ws| ws == workspace_id))
    }
    pub fn workspace_session_scope(workspace_id: &str, run_id: Option<&str>) -> String {
        match run_id.map(str::trim).filter(|s| !s.is_empty()) { Some(rid) => format!("ws:{workspace_id}:run:{rid}"), None => format!("ws:{workspace_id}") }
    }
    pub async fn parent_session_lock(&self, scope_key: String, parent_task_id: String) -> Arc<Mutex<()>> {
        get_or_init_lock(&self.parent_session_locks, (scope_key, parent_task_id)).await
    }
    pub async fn workspace_parent_session_lock(&self, workspace_id: &str, run_id: Option<&str>, parent_task_id: &str) -> Arc<Mutex<()>> {
        self.parent_session_lock(Self::workspace_session_scope(workspace_id, run_id), parent_task_id.to_string()).await
    }
    pub fn track_leases(&self, leases: &[lokiro_core::FileLease]) { for lease in leases { let _ = self.lease_mgr.track(lease.clone()); } }
    pub async fn reconcile_workspace_leases(&self, workspace_id: &str) {
        let seq = self.lease_mgr.current_seq();
        if let Ok(active) = self.store.list_active_leases(workspace_id).await { let _ = self.lease_mgr.reconcile_workspace(workspace_id, active, seq); }
    }
    pub async fn reconcile_all_leases(&self) {
        if let Ok(workspaces) = self.store.list_workspaces().await { for ws in workspaces { self.reconcile_workspace_leases(&ws.id).await; } }
    }
}
