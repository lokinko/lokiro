//! Workspace root path normalization and resolution helpers for `lokiro-server`.
//!
//! Mirrors the canonical path rules in `lokiro-core` while additionally resolving
//! relative local paths (such as `.` or `./subproject`) against the server's current
//! working directory, without mangling POSIX-style test paths (such as `/tmp/repo-crud`)
//! on Windows.

use chrono::Utc;
use uuid::Uuid;

use lokiro_core::{IsolationMode, LokiroError, LokiroResult, Workspace};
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
) -> LokiroResult<(Workspace, bool, String)> {
    let normalized = resolve_local_workspace_root_path(raw_path);
    if normalized.is_empty() {
        return Err(LokiroError::Validation(
            "workspace root_path must not be empty".to_string(),
        ));
    }
    let target_key = workspace_path_key(&normalized);

    if let Some(existing) = find_workspace_by_path_key(store, &target_key).await? {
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
