//! Shared application state for the Lokiro HTTP/WebSocket control plane and orchestrator.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::{Mutex, RwLock, mpsc, oneshot};
use tokio::task::JoinHandle;

use lokiro_runtime::{ApprovalDecision, LeaseManager, WorktreeInfo, WorktreeManager};
use lokiro_store::Store;

/// Commands sent from REST/MCP handlers to the background orchestrator loop.
#[derive(Debug, Clone)]
pub enum OrchestratorCommand {
    /// Enable and immediately dispatch mock workers for `run_id`.
    DispatchMock { run_id: String },
    /// Notify orchestrator that a run was resumed and ready steps should be dispatched.
    RunResumed { run_id: String },
    /// Notify orchestrator that a run was cancelled.
    RunCancelled { run_id: String },
    /// Relay a human approval resolution to any waiting runtime adapter or pending merge.
    ApprovalResolved { approval_id: String, approved: bool },
}

/// Bookkeeping for a task worktree awaiting approval before merge/cleanup.
#[derive(Debug, Clone)]
pub struct PendingWorktreeMerge {
    pub worktree: WorktreeInfo,
    pub target_branch: String,
    pub run_id: String,
    pub task_id: String,
}

/// Shared control-plane state injected into Axum routers and background orchestrator tasks.
#[derive(Clone)]
pub struct AppState {
    pub store: Store,
    pub worktree_mgr: Arc<WorktreeManager>,
    pub lease_mgr: Arc<LeaseManager>,
    pub http_port: u16,
    pub orchestrator_tx: mpsc::Sender<OrchestratorCommand>,
    pub active_runs: Arc<RwLock<HashMap<String, JoinHandle<()>>>>,
    pub mock_enabled_runs: Arc<RwLock<HashSet<String>>>,
    pub in_flight_steps: Arc<Mutex<HashSet<(String, String)>>>,
    pub pending_runtime_approvals: Arc<Mutex<HashMap<String, oneshot::Sender<ApprovalDecision>>>>,
    pub pending_worktree_merges: Arc<Mutex<HashMap<(String, String), PendingWorktreeMerge>>>,
    pub git_repo_locks: Arc<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>>,
}

impl AppState {
    /// Creates a new `AppState` and returns the `(AppState, mpsc::Receiver<OrchestratorCommand>)` pair.
    pub fn new(store: Store) -> (Self, mpsc::Receiver<OrchestratorCommand>) {
        Self::with_port(store, 7420)
    }

    /// Creates a new `AppState` bound to `http_port` along with the orchestrator command receiver.
    pub fn with_port(
        store: Store,
        http_port: u16,
    ) -> (Self, mpsc::Receiver<OrchestratorCommand>) {
        let (orchestrator_tx, orchestrator_rx) = mpsc::channel(256);
        let state = Self {
            store,
            worktree_mgr: Arc::new(WorktreeManager::new()),
            lease_mgr: Arc::new(LeaseManager::new()),
            http_port,
            orchestrator_tx,
            active_runs: Arc::new(RwLock::new(HashMap::new())),
            mock_enabled_runs: Arc::new(RwLock::new(HashSet::new())),
            in_flight_steps: Arc::new(Mutex::new(HashSet::new())),
            pending_runtime_approvals: Arc::new(Mutex::new(HashMap::new())),
            pending_worktree_merges: Arc::new(Mutex::new(HashMap::new())),
            git_repo_locks: Arc::new(Mutex::new(HashMap::new())),
        };
        (state, orchestrator_rx)
    }

    /// Registers a `oneshot::Sender<ApprovalDecision>` for a runtime approval bridged to
    /// Lokiro's `approvals` table (`approval_id`).
    pub async fn register_runtime_approval(
        &self,
        approval_id: String,
        responder: oneshot::Sender<ApprovalDecision>,
    ) {
        self.pending_runtime_approvals
            .lock()
            .await
            .insert(approval_id, responder);
    }

    /// Relays a resolved approval decision to any waiting runtime adapter (`CodexAppServerAdapter`).
    /// Returns `true` if a waiting oneshot channel was found and notified.
    pub async fn relay_runtime_approval(&self, approval_id: &str, approved: bool) -> bool {
        let sender = self
            .pending_runtime_approvals
            .lock()
            .await
            .remove(approval_id);
        if let Some(tx) = sender {
            let decision = if approved {
                ApprovalDecision::Accept
            } else {
                ApprovalDecision::Decline
            };
            let _ = tx.send(decision);
            true
        } else {
            false
        }
    }

    /// Acquires or creates a per-repository mutex to serialize `git worktree` and `git merge`
    /// metadata mutations on the shared `.git` directory.
    pub async fn repo_lock(&self, repo_root: PathBuf) -> Arc<Mutex<()>> {
        let mut guard = self.git_repo_locks.lock().await;
        guard
            .entry(repo_root)
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }
}
