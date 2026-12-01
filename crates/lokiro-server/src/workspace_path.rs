//! Workspace root path normalization and resolution helpers for `lokiro-server`.
//!
//! Mirrors the canonical path rules in `lokiro-core` while additionally resolving
//! relative local paths (such as `.` or `./subproject`) against the server's current
//! working directory, without mangling POSIX-style test paths (such as `/tmp/repo-crud`)
//! on Windows.

use chrono::Utc;
use uuid::Uuid;

use lokiro_core::{
    AntigravityProjectDescriptor, IsolationMode, LokiroError, LokiroResult, Workspace,
    WorkspaceAntigravityBinding, WorkspaceProjectBindingStatus,
};
use lokiro_store::Store;

/// Pure lexical normalization for a workspace `root_path`.
pub fn normalize_workspace_root_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let mut s = trimmed.replace('\\', "/");
    let mut is_unc = false;

    if let Some(rest) = s.strip_prefix("//?/") {
        if rest.len() >= 4
            && rest[..3].eq_ignore_ascii_case("unc")
            && rest.as_bytes()[3] == b'/'
        {
            is_unc = true;
            s = rest[4..].to_string();
        } else {
            s = rest.to_string();
        }
    } else if s.starts_with("//") && !s.starts_with("///") {
        is_unc = true;
        s = s[2..].to_string();
    }

    enum RootKind {
        Unc,
        Posix,
        WindowsDriveRooted(char),
        WindowsDriveRelative(char),
        Relative,
    }

    let (root_kind, remainder): (RootKind, &str) = if is_unc {
        (RootKind::Unc, s.trim_start_matches('/'))
    } else if s.starts_with('/') {
        (RootKind::Posix, s.trim_start_matches('/'))
    } else {
        let bytes = s.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            let drive = (bytes[0] as char).to_ascii_uppercase();
            if bytes.len() == 2 {
                (RootKind::WindowsDriveRooted(drive), "")
            } else if bytes[2] == b'/' {
                (
                    RootKind::WindowsDriveRooted(drive),
                    s[3..].trim_start_matches('/'),
                )
            } else {
                (RootKind::WindowsDriveRelative(drive), &s[2..])
            }
        } else {
            (RootKind::Relative, s.as_str())
        }
    };

    let mut segments: Vec<&str> = Vec::new();
    for seg in remainder.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            match root_kind {
                RootKind::Relative | RootKind::WindowsDriveRelative(_) => {
                    if let Some(&last) = segments.last() {
                        if last != ".." {
                            segments.pop();
                        } else {
                            segments.push("..");
                        }
                    } else {
                        segments.push("..");
                    }
                }
                RootKind::Unc => {
                    if segments.len() > 2 {
                        segments.pop();
                    }
                }
                RootKind::Posix | RootKind::WindowsDriveRooted(_) => {
                    segments.pop();
                }
            }
        } else {
            segments.push(seg);
        }
    }

    match root_kind {
        RootKind::Unc => format!("//{}", segments.join("/")),
        RootKind::Posix => {
            if segments.is_empty() {
                "/".to_string()
            } else {
                format!("/{}", segments.join("/"))
            }
        }
        RootKind::WindowsDriveRooted(drive) => {
            if segments.is_empty() {
                format!("{drive}:/")
            } else {
                format!("{drive}:/{}", segments.join("/"))
            }
        }
        RootKind::WindowsDriveRelative(drive) => {
            if segments.is_empty() {
                format!("{drive}:")
            } else {
                format!("{drive}:{}", segments.join("/"))
            }
        }
        RootKind::Relative => {
            if segments.is_empty() {
                ".".to_string()
            } else {
                segments.join("/")
            }
        }
    }
}

fn is_windows_case_insensitive_path(normalized: &str) -> bool {
    let bytes = normalized.as_bytes();
    normalized.starts_with("//")
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

/// Computes a canonical comparison key for grouping tasks into the same Workspace.
pub fn workspace_path_key(raw: &str) -> String {
    let normalized = normalize_workspace_root_path(raw);
    if is_windows_case_insensitive_path(&normalized) {
        normalized.to_lowercase()
    } else {
        normalized
    }
}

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

/// Derives a default Workspace display name from a path basename.
pub fn default_workspace_name_from_path(normalized: &str) -> String {
    let norm = normalize_workspace_root_path(normalized);
    if norm.is_empty() || norm == "/" || norm == "." || norm == ".." {
        return "workspace".to_string();
    }

    let trimmed = norm.trim_end_matches('/');
    let bytes = trimmed.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return (bytes[0] as char).to_ascii_uppercase().to_string();
    }

    let candidate = trimmed
        .rsplit('/')
        .find(|seg| !seg.is_empty() && *seg != "." && *seg != "..")
        .unwrap_or("");

    if candidate.is_empty() {
        "workspace".to_string()
    } else if candidate.len() == 2
        && candidate.as_bytes()[0].is_ascii_alphabetic()
        && candidate.as_bytes()[1] == b':'
    {
        (candidate.as_bytes()[0] as char)
            .to_ascii_uppercase()
            .to_string()
    } else {
        candidate.to_string()
    }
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

fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Normalizes an Antigravity project path or `file://` / `file:///` URI into canonical form.
pub fn normalize_antigravity_project_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let candidate = if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("file://") {
        let after_scheme = &trimmed[7..];
        let (is_unc_host, body) = if after_scheme.starts_with('/') {
            (false, after_scheme)
        } else if after_scheme.len() >= 10
            && after_scheme[..10].eq_ignore_ascii_case("localhost/")
        {
            (false, &after_scheme[9..])
        } else if after_scheme.eq_ignore_ascii_case("localhost") {
            (false, "/")
        } else {
            (true, after_scheme)
        };

        let decoded = percent_decode_utf8(body).replace('\\', "/");
        if is_unc_host {
            format!("//{}", decoded.trim_start_matches('/'))
        } else {
            let without_leading = decoded.trim_start_matches('/');
            let bytes = without_leading.as_bytes();
            if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                without_leading.to_string()
            } else {
                decoded
            }
        }
    } else {
        trimmed.to_string()
    };

    normalize_workspace_root_path(&candidate)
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
    let bound_pid = ws
        .antigravity_project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let matched_project = if ws_key.is_empty() {
        None
    } else {
        projects.iter().find(|proj| {
            proj.workspace_paths.iter().any(|candidate| {
                let ckey = workspace_path_key(&normalize_antigravity_project_path(candidate));
                !ckey.is_empty() && ckey == ws_key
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
        let bound_project_obj = projects.iter().find(|p| p.id == *pid);
        let bound_path_conflicts = bound_project_obj.is_some_and(|p| {
            !p.workspace_paths.is_empty()
                && !p.workspace_paths.iter().any(|candidate| {
                    let ckey = workspace_path_key(&normalize_antigravity_project_path(candidate));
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
                    " Open this repository in Antigravity or bind `antigravity_project_id` to prevent conversations landing in the host project.".to_string()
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
    antigravity_project_id: Option<&str>,
) -> LokiroResult<(Workspace, bool, String)> {
    let normalized = resolve_local_workspace_root_path(raw_path);
    if normalized.is_empty() {
        return Err(LokiroError::Validation(
            "workspace root_path must not be empty".to_string(),
        ));
    }
    let clean_pid = antigravity_project_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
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
