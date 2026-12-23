//! SQLite WAL persistence layer and append-only audit store for Lokiro.

pub mod db;
pub mod repo;

pub use lokiro_core::{LokiroError, LokiroResult};
pub use repo::{
    ClaimedTaskResult, ConnectorProfilePatch, CreateSubtaskInput, CreateSubtaskResult, DeleteTaskOutcome, HandoffResult, PendingWorktreeMergeRecord, RunDispatchMode, RunRuntimeState,
    RuntimeJob, RuntimeJobKind, RuntimeJobStatus, SharedSessionRecord, StartRunOptions, StartRunResult, Store, TaskUpdatePatch, TodoListFilter, TodoUpdatePatch, WorkspaceUpdatePatch, WorktreeConflictStatus, WorktreeMergeConflictRecord,
};
