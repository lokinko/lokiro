//! Cross-platform workspace root path normalization, comparison keys, and default naming.
//!
//! Establishes the core Lokiro invariant:
//! **Workspace = normalized working path (`root_path`)**, so tasks sharing the same
//! working directory always belong to the same Workspace regardless of slash style,
//! trailing separators, `\\?\` extended-length prefixes, or Windows drive/path casing.

/// Pure lexical normalization for a workspace `root_path`.
///
/// Rules:
/// - Trims surrounding whitespace; returns `""` if empty.
/// - Strips Windows extended-length prefixes (`\\?\` and `\\?\UNC\...` -> `//...`).
/// - Converts `\` to `/`, collapses redundant consecutive slashes while preserving
///   leading UNC `//`, and lexically resolves `.` and `..` segments.
/// - Removes trailing `/` while preserving root paths `/` and Windows drive roots `C:/`.
/// - Uppercases Windows drive letters (e.g. `d:/foo` -> `D:/foo`).
/// - Preserves POSIX-style absolute paths (e.g. `/tmp/repo-crud`) on Windows without
///   attaching a host drive prefix.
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

/// Returns `true` if a normalized path represents a Windows drive path (`C:/...`, `C:...`)
/// or UNC network path (`//server/share/...`).
fn is_windows_case_insensitive_path(normalized: &str) -> bool {
    let bytes = normalized.as_bytes();
    normalized.starts_with("//")
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

/// Computes a canonical comparison key for grouping tasks into the same Workspace.
///
/// Windows drive paths and UNC paths are normalized case-insensitively so
/// `D:\Repo\App\` and `d:/repo/app` yield the exact same key (`d:/repo/app`),
/// while POSIX paths preserve case sensitivity.
pub fn workspace_path_key(raw: &str) -> String {
    let normalized = normalize_workspace_root_path(raw);
    if is_windows_case_insensitive_path(&normalized) {
        normalized.to_lowercase()
    } else {
        normalized
    }
}

/// Derives a clean default Workspace name from a workspace path using its directory basename.
///
/// Falls back to `"workspace"` for empty, `.`, `..`, or `/` paths, and to the drive letter
/// (e.g. `"C"`) for bare Windows drive roots (`C:/`).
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
