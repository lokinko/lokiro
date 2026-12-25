//! Workspace root path normalization and resolution helpers for `lokiro-server`.

use chrono::Utc;
use uuid::Uuid;

pub use lokiro_core::{default_workspace_name_from_path, normalize_workspace_root_path, workspace_path_key};
use lokiro_core::{
    AntigravityProjectDescriptor, IsolationMode, LokiroError, LokiroResult, RunMode, Workspace,
    WorkspaceAntigravityBinding, WorkspaceProjectBindingStatus,
};
pub use lokiro_runtime::normalize_antigravity_project_path;
use lokiro_store::Store;

fn is_rooted_workspace_path(trimmed: &str) -> bool {
    let b = trimmed.as_bytes();
    trimmed.starts_with('/') || trimmed.starts_with('\\') || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
}

pub fn resolve_local_workspace_root_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() { return String::new(); }
    if is_rooted_workspace_path(trimmed) { return normalize_workspace_root_path(trimmed); }
    match std::env::current_dir() {
        Ok(cwd) => normalize_workspace_root_path(&cwd.join(trimmed).to_string_lossy()),
        Err(_) => normalize_workspace_root_path(trimmed),
    }
}

pub fn resolve_host_workspace_root() -> Option<String> {
    ["ANTIGRAVITY_WORKSPACE_ROOT", "ANTIGRAVITY_PROJECT_ROOT"].into_iter()
        .filter_map(|v| std::env::var(v).ok()).map(|v| resolve_local_workspace_root_path(&v)).find(|s| !s.is_empty())
        .or_else(|| std::env::current_dir().ok().map(|p| normalize_workspace_root_path(&p.to_string_lossy())).filter(|s| !s.is_empty()))
}

pub fn host_antigravity_project_id() -> Option<String> {
    std::env::var("ANTIGRAVITY_PROJECT_ID").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

pub fn normalize_antigravity_project_id(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim).filter(|s| !s.is_empty()).map(|s| {
        if lokiro_runtime::is_standalone_antigravity_project_id(s) { lokiro_runtime::ANTIGRAVITY_STANDALONE_PROJECT_ID.to_string() }
        else { s.to_string() }
    })
}

pub(crate) fn project_matches_path_key(paths: &[String], target_key: &str) -> bool {
    !target_key.is_empty() && paths.iter().any(|p| workspace_path_key(&normalize_antigravity_project_path(p)) == target_key)
}

pub(crate) fn find_matching_project<'a>(projects: &'a [AntigravityProjectDescriptor], ws_key: &str, codex: bool) -> Option<&'a AntigravityProjectDescriptor> {
    if ws_key.is_empty() { return None; }
    projects.iter().find(|p| lokiro_runtime::is_codex_project_id(&p.id) == codex && (!codex || p.remote_host.is_none()) && project_matches_path_key(&p.workspace_paths, ws_key))
}

pub fn evaluate_workspace_antigravity_binding(
    ws: &Workspace, projects: &[AntigravityProjectDescriptor], host_project_id: Option<&str>, host_workspace_root: Option<&str>,
) -> WorkspaceAntigravityBinding {
    let normalized_root_path = resolve_local_workspace_root_path(&ws.root_path);
    let ws_key = workspace_path_key(&normalized_root_path);
    let host_root_norm = host_workspace_root.map(resolve_local_workspace_root_path).filter(|s| !s.is_empty());
    let host_key = host_root_norm.as_deref().map(workspace_path_key);
    let host_pid = host_project_id.map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string);
    let bound_pid = normalize_antigravity_project_id(ws.antigravity_project_id.as_deref());
    let matched_project = find_matching_project(projects, &ws_key, false).or_else(|| find_matching_project(projects, &ws_key, true));

    let is_host_same = host_key.as_deref().is_some_and(|hk| !hk.is_empty() && !ws_key.is_empty() && hk == ws_key);
    let is_cross_host = host_key.as_deref().is_some_and(|hk| !hk.is_empty() && !ws_key.is_empty() && hk != ws_key);

    let (status, warning) = if let Some(ref pid) = bound_pid {
        if lokiro_runtime::is_standalone_antigravity_project_id(pid) {
            (WorkspaceProjectBindingStatus::Bound, None)
        } else {
            let is_codex = lokiro_runtime::is_codex_project_id(pid);
            let path_conflicts = projects.iter().find(|p| p.id == *pid).is_some_and(|p| {
                (!is_codex || p.remote_host.is_none()) && !p.workspace_paths.is_empty() && !project_matches_path_key(&p.workspace_paths, &ws_key)
            });
            let host_conflict = !is_codex && is_cross_host && host_pid.as_deref() == Some(pid.as_str()) && matched_project.is_none_or(|m| m.id != *pid);
            if path_conflicts || host_conflict {
                let kind = if is_codex { "Codex" } else { "Antigravity" };
                let suggestion = matched_project.map(|m| format!(" Discovered matching project '{}' ({}).", m.name, m.id)).unwrap_or_default();
                (WorkspaceProjectBindingStatus::Mismatch, Some(format!("Workspace '{}' ({normalized_root_path}) is bound to {kind} project '{pid}', which belongs to a different path.{suggestion}", ws.name)))
            } else { (WorkspaceProjectBindingStatus::Bound, None) }
        }
    } else if is_host_same {
        (if host_pid.is_some() { WorkspaceProjectBindingStatus::HostMatched } else { WorkspaceProjectBindingStatus::Unbound }, None)
    } else if is_cross_host {
        if let Some(ref hpid) = host_pid {
            let host_display = host_root_norm.as_deref().unwrap_or("<host>");
            let suggestion = matched_project
                .map(|m| format!(" Matching Antigravity project '{}' ({}) was found — click Sync/Bind to attach it.", m.name, m.id))
                .unwrap_or_else(|| " Open this repository in Antigravity, click Sync/Bind to use standalone (`outside-of-project`) conversations, or bind `antigravity_project_id` manually.".to_string());
            (WorkspaceProjectBindingStatus::Mismatch, Some(format!("Workspace '{}' ({normalized_root_path}) differs from host Antigravity session '{}' ({hpid}) and has no bound Antigravity project.{suggestion}", ws.name, host_display)))
        } else {
            (WorkspaceProjectBindingStatus::Unbound, Some(format!("Workspace '{}' ({normalized_root_path}) differs from host working directory and has no bound Antigravity project.", ws.name)))
        }
    } else { (WorkspaceProjectBindingStatus::Unbound, None) };

    WorkspaceAntigravityBinding {
        workspace_id: ws.id.clone(), workspace_name: ws.name.clone(), normalized_root_path,
        antigravity_project_id: bound_pid, host_antigravity_project_id: host_pid, host_workspace_root: host_root_norm,
        matched_project_id: matched_project.map(|p| p.id.clone()), matched_project_name: matched_project.map(|p| p.name.clone()),
        status, warning,
    }
}

pub async fn find_workspace_by_path_key(store: &Store, target_key: &str) -> LokiroResult<Option<Workspace>> {
    Ok(store.list_workspaces().await?.into_iter().find(|ws| workspace_path_key(&ws.root_path) == target_key))
}

pub async fn resolve_or_create_workspace_in_store(
    store: &Store, raw_path: &str, name: Option<&str>, description: Option<&str>,
    default_isolation: Option<IsolationMode>, default_run_mode: Option<RunMode>, antigravity_project_id: Option<&str>,
) -> LokiroResult<(Workspace, bool, String)> {
    let normalized = resolve_local_workspace_root_path(raw_path);
    if normalized.is_empty() { return Err(LokiroError::Validation("workspace root_path must not be empty".to_string())); }
    let (clean_pid, target_key) = (normalize_antigravity_project_id(antigravity_project_id), workspace_path_key(&normalized));

    if let Some(existing) = find_workspace_by_path_key(store, &target_key).await? {
        if existing.antigravity_project_id.is_none()
            && let Some(ref pid) = clean_pid
            && let Ok(updated) = store.set_workspace_antigravity_project_id(&existing.id, Some(pid)).await
        { return Ok((updated, false, normalized)); }
        return Ok((existing, false, normalized));
    }

    let now = Utc::now();
    let ws = Workspace {
        id: Uuid::new_v4().to_string(),
        name: name.map(str::trim).filter(|s| !s.is_empty()).map_or_else(|| default_workspace_name_from_path(&normalized), ToString::to_string),
        root_path: normalized.clone(),
        description: description.map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string),
        default_isolation: default_isolation.unwrap_or(IsolationMode::GitWorktree),
        default_run_mode: default_run_mode.unwrap_or_default(),
        default_execution_mode: lokiro_core::ExecutionMode::default(),
        antigravity_project_id: clean_pid, created_at: now, updated_at: now,
    };
    match store.create_workspace(ws).await {
        Ok(created) => Ok((created, true, normalized)),
        Err(LokiroError::Conflict(_)) => match find_workspace_by_path_key(store, &target_key).await? {
            Some(existing) => Ok((existing, false, normalized)),
            None => Err(LokiroError::Conflict(format!("workspace already exists for root_path '{normalized}'"))),
        },
        Err(err) => Err(err),
    }
}
