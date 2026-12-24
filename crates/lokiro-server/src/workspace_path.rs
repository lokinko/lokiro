//! Workspace root path normalization and resolution helpers for `lokiro-server`.
//!
//! Re-exports canonical lexical path helpers from `lokiro-core` and `lokiro-runtime` while
//! additionally resolving relative local paths (such as `.` or `./subproject`) against the
//! server's current working directory, without mangling POSIX-style test paths (such as
//! `/tmp/repo-crud`) on Windows.

use chrono::Utc;
use uuid::Uuid;

pub use lokiro_core::{
    default_workspace_name_from_path, normalize_workspace_root_path, workspace_path_key,
};
use lokiro_core::{
    AntigravityProjectDescriptor, IsolationMode, LokiroError, LokiroResult, RunMode, Workspace,
    WorkspaceAntigravityBinding, WorkspaceProjectBindingStatus,
};
pub use lokiro_runtime::normalize_antigravity_project_path;
use lokiro_store::Store;

/// Returns `true` if `trimmed` is already rooted (POSIX `/...`, UNC `\\...` / `//...`,
/// extended `\\?\...`, or Windows drive `C:...`).
fn is_rooted_workspace_path(trimmed: &str) -> bool {
    let bytes = trimmed.as_bytes();
    trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

/// Resolves a local workspace path against `std::env::current_dir()` if relative (e.g. `.`),
/// then normalizes slashes, drive casing, trailing separators, and `\\?\` prefixes.
///
/// POSIX-style absolute paths (such as `/tmp/repo-crud`) are kept lexical without attaching
/// a Windows host drive prefix.
pub fn resolve_local_workspace_root_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if is_rooted_workspace_path(trimmed) {
        return normalize_workspace_root_path(trimmed);
    }
    if let Ok(cwd) = std::env::current_dir() {
        let joined = cwd.join(trimmed);
        return normalize_workspace_root_path(&joined.to_string_lossy());
    }
    normalize_workspace_root_path(trimmed)
}

/// Resolves the host Antigravity session workspace root from official env vars
/// (`ANTIGRAVITY_WORKSPACE_ROOT`, `ANTIGRAVITY_PROJECT_ROOT`) or falls back to
/// `std::env::current_dir()`, normalized via [`normalize_workspace_root_path`].
pub fn resolve_host_workspace_root() -> Option<String> {
    for var in ["ANTIGRAVITY_WORKSPACE_ROOT", "ANTIGRAVITY_PROJECT_ROOT"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                let norm = resolve_local_workspace_root_path(trimmed);
                if !norm.is_empty() {
                    return Some(norm);
                }
            }
        }
    }
    std::env::current_dir()
        .ok()
        .map(|p| normalize_workspace_root_path(&p.to_string_lossy()))
        .filter(|s| !s.is_empty())
}

/// Reads the host session `ANTIGRAVITY_PROJECT_ID` env var when present and non-empty.
pub fn host_antigravity_project_id() -> Option<String> {
    std::env::var("ANTIGRAVITY_PROJECT_ID")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Normalizes an optional Antigravity project ID by trimming whitespace, dropping empty values,
/// and canonicalizing standalone aliases (`standalone`, case variants of `outside-of-project`)
/// to [`lokiro_runtime::ANTIGRAVITY_STANDALONE_PROJECT_ID`].
pub fn normalize_antigravity_project_id(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim).filter(|s| !s.is_empty()).map(|s| {
        if lokiro_runtime::is_standalone_antigravity_project_id(s) {
            lokiro_runtime::ANTIGRAVITY_STANDALONE_PROJECT_ID.to_string()
        } else {
            s.to_string()
        }
    })
}

/// Evaluates how a Lokiro [`Workspace`] corresponds to the active host Antigravity session
/// and any discovered Antigravity projects, using strict canonical `workspace_path_key` equality.
pub fn evaluate_workspace_antigravity_binding(
    ws: &Workspace,
    projects: &[AntigravityProjectDescriptor],
    host_project_id: Option<&str>,
    host_workspace_root: Option<&str>,
) -> WorkspaceAntigravityBinding {
    let normalized_root_path = resolve_local_workspace_root_path(&ws.root_path);
    let ws_key = workspace_path_key(&normalized_root_path);
    let host_root_norm = host_workspace_root
        .map(resolve_local_workspace_root_path)
        .filter(|s| !s.is_empty());
    let host_key = host_root_norm.as_deref().map(workspace_path_key);
    let host_pid = host_project_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let bound_pid = normalize_antigravity_project_id(ws.antigravity_project_id.as_deref());

    let matched_project = if ws_key.is_empty() {
        None
    } else {
        projects
            .iter()
            .find(|proj| {
                !lokiro_runtime::is_codex_project_id(&proj.id)
                    && proj.workspace_paths.iter().any(|candidate| {
                        let ckey = workspace_path_key(&normalize_antigravity_project_path(candidate));
                        !ckey.is_empty() && ckey == ws_key
                    })
            })
            .or_else(|| {
                projects.iter().find(|proj| {
                    lokiro_runtime::is_codex_project_id(&proj.id)
                        && proj.remote_host.is_none()
                        && proj.workspace_paths.iter().any(|candidate| {
                            let ckey =
                                workspace_path_key(&normalize_antigravity_project_path(candidate));
                            !ckey.is_empty() && ckey == ws_key
                        })
                })
            })
    };

    let is_host_same = host_key
        .as_deref()
        .is_some_and(|hk| !hk.is_empty() && !ws_key.is_empty() && hk == ws_key);
    let is_cross_host = host_key
        .as_deref()
        .is_some_and(|hk| !hk.is_empty() && !ws_key.is_empty() && hk != ws_key);

    let (status, warning) = if let Some(ref pid) = bound_pid {
        if lokiro_runtime::is_standalone_antigravity_project_id(pid) {
            (WorkspaceProjectBindingStatus::Bound, None)
        } else if lokiro_runtime::is_codex_project_id(pid) {
            let bound_project_obj = projects.iter().find(|p| p.id == *pid);
            let bound_path_conflicts = bound_project_obj.is_some_and(|p| {
                p.remote_host.is_none()
                    && !p.workspace_paths.is_empty()
                    && !p.workspace_paths.iter().any(|candidate| {
                        let ckey =
                            workspace_path_key(&normalize_antigravity_project_path(candidate));
                        !ckey.is_empty() && ckey == ws_key
                    })
            });
            if bound_path_conflicts {
                let suggestion = matched_project
                    .map(|m| format!(" Discovered matching project '{}' ({}).", m.name, m.id))
                    .unwrap_or_default();
                (
                    WorkspaceProjectBindingStatus::Mismatch,
                    Some(format!(
                        "Workspace '{}' ({normalized_root_path}) is bound to Codex project '{pid}', which belongs to a different path.{suggestion}",
                        ws.name
                    )),
                )
            } else {
                (WorkspaceProjectBindingStatus::Bound, None)
            }
        } else {
            let bound_project_obj = projects.iter().find(|p| p.id == *pid);
            let bound_path_conflicts = bound_project_obj.is_some_and(|p| {
                !p.workspace_paths.is_empty()
                    && !p.workspace_paths.iter().any(|candidate| {
                        let ckey =
                            workspace_path_key(&normalize_antigravity_project_path(candidate));
                        !ckey.is_empty() && ckey == ws_key
                    })
            });
            let bound_to_mismatched_host = is_cross_host
                && host_pid.as_deref() == Some(pid.as_str())
                && matched_project.is_none_or(|m| m.id != *pid);

            if bound_path_conflicts || bound_to_mismatched_host {
                let suggestion = matched_project
                    .map(|m| format!(" Discovered matching project '{}' ({}).", m.name, m.id))
                    .unwrap_or_default();
                (
                    WorkspaceProjectBindingStatus::Mismatch,
                    Some(format!(
                        "Workspace '{}' ({normalized_root_path}) is bound to Antigravity project '{pid}', which belongs to a different path.{suggestion}",
                        ws.name
                    )),
                )
            } else {
                (WorkspaceProjectBindingStatus::Bound, None)
            }
        }
    } else if is_host_same {
        if host_pid.is_some() {
            (WorkspaceProjectBindingStatus::HostMatched, None)
        } else {
            (WorkspaceProjectBindingStatus::Unbound, None)
        }
    } else if is_cross_host {
        if let Some(ref hpid) = host_pid {
            let host_display = host_root_norm.as_deref().unwrap_or("<host>");
            let suggestion = matched_project
                .map(|m| {
                    format!(
                        " Matching Antigravity project '{}' ({}) was found — click Sync/Bind to attach it.",
                        m.name, m.id
                    )
                })
                .unwrap_or_else(|| {
                    " Open this repository in Antigravity, click Sync/Bind to use standalone (`outside-of-project`) conversations, or bind `antigravity_project_id` manually.".to_string()
                });
            (
                WorkspaceProjectBindingStatus::Mismatch,
                Some(format!(
                    "Workspace '{}' ({normalized_root_path}) differs from host Antigravity session '{}' ({hpid}) and has no bound Antigravity project.{suggestion}",
                    ws.name, host_display
                )),
            )
        } else {
            (
                WorkspaceProjectBindingStatus::Unbound,
                Some(format!(
                    "Workspace '{}' ({normalized_root_path}) differs from host working directory and has no bound Antigravity project.",
                    ws.name
                )),
            )
        }
    } else {
        (WorkspaceProjectBindingStatus::Unbound, None)
    };

    WorkspaceAntigravityBinding {
        workspace_id: ws.id.clone(),
        workspace_name: ws.name.clone(),
        normalized_root_path,
        antigravity_project_id: bound_pid,
        host_antigravity_project_id: host_pid,
        host_workspace_root: host_root_norm,
        matched_project_id: matched_project.map(|p| p.id.clone()),
        matched_project_name: matched_project.map(|p| p.name.clone()),
        status,
        warning,
    }
}

/// Finds an existing workspace in `store` whose normalized path key matches `target_key`.
pub async fn find_workspace_by_path_key(
    store: &Store,
    target_key: &str,
) -> LokiroResult<Option<Workspace>> {
    let workspaces = store.list_workspaces().await?;
    Ok(workspaces
        .into_iter()
        .find(|ws| workspace_path_key(&ws.root_path) == target_key))
}

/// Idempotently resolves or creates a workspace by working path.
///
/// Returns `(workspace, created, normalized_root_path)`.
pub async fn resolve_or_create_workspace_in_store(
    store: &Store,
    raw_path: &str,
    name: Option<&str>,
    description: Option<&str>,
    default_isolation: Option<IsolationMode>,
    default_run_mode: Option<RunMode>,
    antigravity_project_id: Option<&str>,
) -> LokiroResult<(Workspace, bool, String)> {
    let normalized = resolve_local_workspace_root_path(raw_path);
    if normalized.is_empty() {
        return Err(LokiroError::Validation(
            "workspace root_path must not be empty".to_string(),
        ));
    }
    let clean_pid = normalize_antigravity_project_id(antigravity_project_id);
    let target_key = workspace_path_key(&normalized);

    if let Some(existing) = find_workspace_by_path_key(store, &target_key).await? {
        if existing.antigravity_project_id.is_none()
            && let Some(ref pid) = clean_pid
            && let Ok(updated) = store
                .set_workspace_antigravity_project_id(&existing.id, Some(pid))
                .await
        {
            return Ok((updated, false, normalized));
        }
        return Ok((existing, false, normalized));
    }

    let ws_name = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| default_workspace_name_from_path(&normalized));
    let now = Utc::now();
    let ws = Workspace {
        id: Uuid::new_v4().to_string(),
        name: ws_name,
        root_path: normalized.clone(),
        description: description
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        default_isolation: default_isolation.unwrap_or(IsolationMode::GitWorktree),
        default_run_mode: default_run_mode.unwrap_or_default(),
        default_execution_mode: lokiro_core::ExecutionMode::default(),
        antigravity_project_id: clean_pid,
        created_at: now,
        updated_at: now,
    };

    match store.create_workspace(ws).await {
        Ok(created) => Ok((created, true, normalized)),
        Err(LokiroError::Conflict(_)) => {
            if let Some(existing) = find_workspace_by_path_key(store, &target_key).await? {
                Ok((existing, false, normalized))
            } else {
                Err(LokiroError::Conflict(format!(
                    "workspace already exists for root_path '{normalized}'"
                )))
            }
        }
        Err(err) => Err(err),
    }
}
