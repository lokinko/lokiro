//! Shared application state for the Lokiro HTTP/WebSocket control plane and orchestrator.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::{Mutex, RwLock, mpsc, oneshot};
use tokio::task::JoinHandle;

use lokiro_runtime::{
    AntigravityConversationAdapter, ApprovalDecision, ConversationTurn, LeaseManager, WorktreeInfo,
    WorktreeManager,
};
use lokiro_store::Store;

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
    ApprovalResolved {
        approval_id: String,
        approved: bool,
        continue_with_supplement: bool,
        auto_redispatch: bool,
    },
    /// Retry two-party joint merge conflict resolution for a persisted `worktree_merge_conflicts` record.
    RetryConflictResolution {
        conflict_id: String,
        human_guidance: Option<String>,
    },
}

/// Bookkeeping for a task worktree awaiting approval before merge/cleanup.
#[derive(Debug, Clone)]
pub struct PendingWorktreeMerge {
    pub worktree: WorktreeInfo,
    pub target_branch: String,
    pub run_id: String,
    pub task_id: String,
}

/// Optional run-level or decomposition-level provider/model/effort override selected by the user.
#[derive(Debug, Clone, Default)]
pub struct OrchestratorModelOverride {
    pub provider: Option<lokiro_core::AgentProvider>,
    pub model: Option<String>,
    pub effort: Option<lokiro_core::ReasoningEffort>,
}

/// Shared conversation/thread session tracked per `(scope_key, parent_task_id)` so subtasks
/// and parent roll-ups can reuse the same provider session & KV-cache prefix.
#[derive(Debug, Clone)]
pub struct SharedConversationSession {
    pub conversation_id: String,
    pub provider: lokiro_core::AgentProvider,
    pub transport: lokiro_core::AgentTransport,
    pub model: Option<String>,
    pub turns: Vec<ConversationTurn>,
}

/// Shared control-plane state injected into Axum routers and background orchestrator tasks.
///
/// Durable execution state (run dispatch mode, active jobs, pending worktree merges, and shared
/// sessions) is persisted in SQLite via `store`; this struct holds only process-local handles
/// and synchronization primitives.
#[derive(Clone)]
pub struct AppState {
    pub store: Store,
    pub worktree_mgr: Arc<WorktreeManager>,
    pub lease_mgr: Arc<LeaseManager>,
    pub http_port: u16,
    pub orchestrator_tx: mpsc::Sender<OrchestratorCommand>,
    pub active_runs: Arc<RwLock<HashMap<String, JoinHandle<()>>>>,
    pub antigravity_conversation_override: Arc<RwLock<Option<AntigravityConversationAdapter>>>,
    pub parent_session_locks: Arc<Mutex<HashMap<(String, String), Arc<Mutex<()>>>>>,
    pub in_flight_steps: Arc<Mutex<HashSet<(String, String)>>>,
    pub in_flight_conflicts: Arc<Mutex<HashSet<String>>>,
    pub handled_approvals: Arc<Mutex<HashSet<String>>>,
    pub pending_runtime_approvals: Arc<Mutex<HashMap<String, oneshot::Sender<ApprovalDecision>>>>,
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
            antigravity_conversation_override: Arc::new(RwLock::new(None)),
            parent_session_locks: Arc::new(Mutex::new(HashMap::new())),
            in_flight_steps: Arc::new(Mutex::new(HashSet::new())),
            in_flight_conflicts: Arc::new(Mutex::new(HashSet::new())),
            handled_approvals: Arc::new(Mutex::new(HashSet::new())),
            pending_runtime_approvals: Arc::new(Mutex::new(HashMap::new())),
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

    /// Formats a workspace-namespaced shared session scope key so multi-task sessions
    /// never collide or leak across different workspaces.
    pub fn workspace_session_scope(workspace_id: &str, run_id: Option<&str>) -> String {
        match run_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(rid) => format!("ws:{workspace_id}:run:{rid}"),
            None => format!("ws:{workspace_id}"),
        }
    }

    /// Acquires or creates a per-`(scope_key, parent_task_id)` mutex to serialize multi-turn
    /// session resumption across siblings sharing the same provider thread.
    pub async fn parent_session_lock(
        &self,
        scope_key: String,
        parent_task_id: String,
    ) -> Arc<Mutex<()>> {
        let mut guard = self.parent_session_locks.lock().await;
        guard
            .entry((scope_key, parent_task_id))
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    /// Acquires or creates a workspace-isolated parent session lock keyed by
    /// `(ws:<workspace_id>[:run:<run_id>], parent_task_id)`.
    pub async fn workspace_parent_session_lock(
        &self,
        workspace_id: &str,
        run_id: Option<&str>,
        parent_task_id: &str,
    ) -> Arc<Mutex<()>> {
        let scope_key = Self::workspace_session_scope(workspace_id, run_id);
        self.parent_session_lock(scope_key, parent_task_id.to_string())
            .await
    }

    /// Mirrors newly acquired SQLite file leases into the in-memory `LeaseManager`.
    pub fn track_leases(&self, leases: &[lokiro_core::FileLease]) {
        for lease in leases {
            let _ = self.lease_mgr.track(lease.clone());
        }
    }

    /// Reconciles the in-memory `LeaseManager` for `workspace_id` against authoritative SQLite
    /// `file_leases` using a monotonic snapshot sequence so concurrent acquisitions are preserved.
    pub async fn reconcile_workspace_leases(&self, workspace_id: &str) {
        let snapshot_seq = self.lease_mgr.current_seq();
        if let Ok(active) = self.store.list_active_leases(workspace_id).await {
            let _ = self
                .lease_mgr
                .reconcile_workspace(workspace_id, active, snapshot_seq);
        }
    }

    /// Reconciles the in-memory `LeaseManager` across all workspaces against authoritative SQLite
    /// `file_leases`.
    pub async fn reconcile_all_leases(&self) {
        if let Ok(workspaces) = self.store.list_workspaces().await {
            for ws in workspaces {
                self.reconcile_workspace_leases(&ws.id).await;
            }
        }
    }
}
