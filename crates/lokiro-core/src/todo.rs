//! Domain models for To-Do List items and their optional Lokiro Workspace bindings.

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::model::{
    AgentProvider, LokiroError, Workspace, WorkspaceAntigravityBinding,
    WorkspaceProjectBindingStatus,
};
use crate::workspace_path::normalize_workspace_root_path;

/// Execution lifecycle status of a To-Do item.
#[derive(
    Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord, Hash,
    Default,
)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    #[default]
    Pending,
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl TodoStatus {
    /// Returns the canonical `snake_case` string representation of this status.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Returns `true` when the To-Do item has reached a terminal execution state.
    pub const fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

impl std::fmt::Display for TodoStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for TodoStatus {
    type Err = LokiroError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "pending" => Ok(Self::Pending),
            "queued" => Ok(Self::Queued),
            "running" => Ok(Self::Running),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            _ => Err(LokiroError::Validation(format!(
                "invalid TodoStatus value: '{s}'"
            ))),
        }
    }
}

/// Scheduling priority level for a To-Do item (`p0` highest through `p3` lowest; default `p2`).
#[derive(
    Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord, Hash,
    Default,
)]
#[serde(rename_all = "snake_case")]
pub enum TodoPriority {
    #[serde(alias = "P0")]
    P0,
    #[serde(alias = "P1")]
    P1,
    #[default]
    #[serde(alias = "P2")]
    P2,
    #[serde(alias = "P3")]
    P3,
}

impl TodoPriority {
    /// Returns the canonical `snake_case` string representation (`p0`..`p3`).
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::P0 => "p0",
            Self::P1 => "p1",
            Self::P2 => "p2",
            Self::P3 => "p3",
        }
    }

    /// Numeric scheduling rank (`0` = highest priority `p0`, `3` = lowest priority `p3`).
    pub const fn rank(&self) -> u8 {
        match self {
            Self::P0 => 0,
            Self::P1 => 1,
            Self::P2 => 2,
            Self::P3 => 3,
        }
    }
}

impl std::fmt::Display for TodoPriority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for TodoPriority {
    type Err = LokiroError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "p0" => Ok(Self::P0),
            "p1" => Ok(Self::P1),
            "p2" => Ok(Self::P2),
            "p3" => Ok(Self::P3),
            _ => Err(LokiroError::Validation(format!(
                "invalid TodoPriority value: '{s}'"
            ))),
        }
    }
}

/// Enriched Lokiro Workspace & Antigravity project binding metadata attached to a To-Do item.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct TodoWorkspaceBinding {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normalized_root_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub antigravity_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_binding_status: Option<WorkspaceProjectBindingStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_binding_warning: Option<String>,
}

impl TodoWorkspaceBinding {
    /// Builds a [`TodoWorkspaceBinding`] from an evaluated [`WorkspaceAntigravityBinding`].
    pub fn from_workspace_binding(binding: &WorkspaceAntigravityBinding) -> Self {
        Self {
            workspace_id: Some(binding.workspace_id.clone()),
            workspace_name: Some(binding.workspace_name.clone()),
            normalized_root_path: Some(binding.normalized_root_path.clone()),
            antigravity_project_id: binding.antigravity_project_id.clone(),
            project_binding_status: Some(binding.status),
            project_binding_warning: binding.warning.clone(),
        }
    }

    /// Builds a baseline [`TodoWorkspaceBinding`] directly from a [`Workspace`] without LS status enrichment.
    pub fn from_workspace(ws: &Workspace) -> Self {
        Self {
            workspace_id: Some(ws.id.clone()),
            workspace_name: Some(ws.name.clone()),
            normalized_root_path: Some(normalize_workspace_root_path(&ws.root_path)),
            antigravity_project_id: ws.antigravity_project_id.clone(),
            project_binding_status: None,
            project_binding_warning: None,
        }
    }
}

fn default_todo_source() -> String {
    "manual".to_string()
}

fn default_json_object() -> Value {
    json!({})
}

/// A persistent To-Do List item that can optionally bind to a Lokiro Workspace for automated execution.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct TodoItem {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_todo_source")]
    pub source: String,
    #[serde(default)]
    pub status: TodoStatus,
    #[serde(default)]
    pub priority: TodoPriority,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron_expr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_provider: Option<AgentProvider>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_summary: Option<String>,
    #[serde(default = "default_json_object")]
    pub result_payload: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_run_id: Option<String>,
    #[serde(default = "default_json_object")]
    pub metadata: Value,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executed_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<DateTime<Utc>>,
}

/// A To-Do item paired with its resolved optional workspace & Antigravity binding summary.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct TodoItemWithWorkspace {
    pub item: TodoItem,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_binding: Option<TodoWorkspaceBinding>,
}

impl TodoItemWithWorkspace {
    /// Wraps an unbound [`TodoItem`] with `workspace_binding: None`.
    pub fn unbound(item: TodoItem) -> Self {
        Self {
            item,
            workspace_binding: None,
        }
    }

    /// Wraps a [`TodoItem`] together with its resolved [`TodoWorkspaceBinding`].
    pub fn with_binding(item: TodoItem, workspace_binding: TodoWorkspaceBinding) -> Self {
        Self {
            item,
            workspace_binding: Some(workspace_binding),
        }
    }
}
