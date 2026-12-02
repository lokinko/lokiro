//! Shared application state for the Lokiro HTTP/WebSocket control plane and orchestrator.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{Mutex, RwLock, Semaphore, mpsc, oneshot};
use tokio::task::{AbortHandle, JoinHandle};

use lokiro_runtime::{ AntigravityConversationAdapter, ApprovalDecision, ConversationTurn, LeaseManager, WorktreeInfo, WorktreeManager };
use lokiro_store::Store;

/// Maximum number of concurrent two-party merge conflict resolutions to bound subprocess/memory spikes.
pub const MAX_CONCURRENT_CONFLICT_RESOLUTIONS: usize = 2;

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
    pub parent_session_locks: ParentSessionLocks,
    pub in_flight_steps: Arc<Mutex<HashSet<(String, String)>>>,
    pub in_flight_step_handles: Arc<Mutex<HashMap<(String, String), InFlightStepEntry>>>,
    pub deferred_redispatch_steps: Arc<Mutex<HashSet<(String, String)>>>,
    pub in_flight_conflicts: Arc<Mutex<HashSet<String>>>,
    pub conflict_resolution_semaphore: Arc<Semaphore>,
    pub handled_approvals: Arc<Mutex<HashSet<String>>>,
    handled_approval_order: Arc<Mutex<VecDeque<String>>>,
    pub pending_runtime_approvals: Arc<Mutex<HashMap<String, oneshot::Sender<ApprovalDecision>>>>,
    pub git_repo_locks: Arc<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>>,
}

impl AppState {
    /// Canonical key used in `in_flight_conflicts` across merge orchestration and crash recovery.
    pub fn conflict_guard_key(run_id: &str, task_id: &str) -> String { format!("{run_id}:{task_id}") }

    /// Creates a new `AppState` and returns the `(AppState, mpsc::Receiver<OrchestratorCommand>)` pair.
    pub fn new(store: Store) -> (Self, mpsc::Receiver<OrchestratorCommand>) { Self::with_port(store, 7420) }

    /// Creates a new `AppState` bound to `http_port` along with the orchestrator command receiver.
    pub fn with_port(store: Store, http_port: u16) -> (Self, mpsc::Receiver<OrchestratorCommand>) {
        let (orchestrator_tx, orchestrator_rx) = mpsc::channel(256);
        let state = Self {
            store, worktree_mgr: Arc::new(WorktreeManager::new()), lease_mgr: Arc::new(LeaseManager::new()), http_port, orchestrator_tx, active_runs: Arc::new(RwLock::new(HashMap::new())), antigravity_conversation_override: Arc::new(RwLock::new(None)),
            antigravity_session_override: Arc::new(RwLock::new(None)), parent_session_locks: Arc::new(Mutex::new(HashMap::new())), in_flight_steps: Arc::new(Mutex::new(HashSet::new())), in_flight_step_handles: Arc::new(Mutex::new(HashMap::new())), deferred_redispatch_steps: Arc::new(Mutex::new(HashSet::new())), in_flight_conflicts: Arc::new(Mutex::new(HashSet::new())),
            conflict_resolution_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_CONFLICT_RESOLUTIONS)), handled_approvals: Arc::new(Mutex::new(HashSet::new())),
            handled_approval_order: Arc::new(Mutex::new(VecDeque::new())), pending_runtime_approvals: Arc::new(Mutex::new(HashMap::new())), git_repo_locks: Arc::new(Mutex::new(HashMap::new())),
        };
        (state, orchestrator_rx)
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
        {
            let mut in_flight = self.in_flight_steps.lock().await;
            let mut handles = self.in_flight_step_handles.lock().await;
            let mut deferred = self.deferred_redispatch_steps.lock().await;

            let matching_handle_keys: Vec<(String, String)> = handles.keys().filter(|(rid, _)| rid == run_id).cloned().collect();
            for key in matching_handle_keys {
                if let Some(entry) = handles.remove(&key) {
                    entry.handle.abort();
                }
                in_flight.remove(&key);
                deferred.remove(&key);
                if !aborted_tasks.contains(&key.1) { aborted_tasks.push(key.1); }
            }

            let remaining_in_flight: Vec<(String, String)> = in_flight.iter().filter(|(rid, _)| rid == run_id).cloned().collect();
            for key in remaining_in_flight {
                in_flight.remove(&key);
                deferred.remove(&key);
                if !aborted_tasks.contains(&key.1) { aborted_tasks.push(key.1); }
            }
        }
        aborted_tasks
    }

    /// Aborts a specific tracked in-flight step `(run_id, task_id)` and cleans up its in-memory tracking.
    pub async fn abort_in_flight_step(&self, run_id: &str, task_id: &str) -> bool {
        let key = (run_id.to_string(), task_id.to_string());
        let mut in_flight = self.in_flight_steps.lock().await;
        let mut handles = self.in_flight_step_handles.lock().await;
        let mut deferred = self.deferred_redispatch_steps.lock().await;

        let removed_handle = handles.remove(&key);
        if let Some(entry) = removed_handle.as_ref() {
            entry.handle.abort();
        }
        let removed_in_flight = in_flight.remove(&key);
        deferred.remove(&key);
        removed_handle.is_some() || removed_in_flight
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
            for key in &finished_keys {
                in_flight.remove(key);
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

    /// Removes `keys` from `in_flight_steps` and triggers `RunResumed` for any deferred re-dispatches.
    pub async fn finish_in_flight_steps(&self, keys: &[(String, String)]) {
        let deferred_runs: Vec<String> = {
            let mut in_flight = self.in_flight_steps.lock().await;
            let mut handles = self.in_flight_step_handles.lock().await;
            let mut deferred = self.deferred_redispatch_steps.lock().await;
            let mut runs = Vec::new();
            for key in keys {
                in_flight.remove(key);
                handles.remove(key);
                if deferred.remove(key) && !runs.contains(&key.0) { runs.push(key.0.clone()); }
            }
            runs
        };
        for run_id in deferred_runs { let _ = self.orchestrator_tx.send(OrchestratorCommand::RunResumed { run_id }).await; }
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

    /// Prunes idle `git_repo_locks`, `parent_session_locks`, and caps `handled_approvals`
    /// to prevent unbounded resident memory growth across long-lived server runs.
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
            let mut handled = self.handled_approvals.lock().await;
            let mut order = self.handled_approval_order.lock().await;
            Self::trim_handled_approvals_locked(&mut handled, &mut order, MAX_HANDLED_APPROVALS);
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
