//! SQLite WAL persistence layer and append-only audit store for Lokiro.

pub mod db;
pub mod repo;

pub use lokiro_core::{LokiroError, LokiroResult};
pub use repo::{ClaimedTaskResult, HandoffResult, Store, TaskUpdatePatch};
