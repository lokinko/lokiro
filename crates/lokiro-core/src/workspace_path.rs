//! Cross-platform workspace root path normalization, comparison keys, and default naming.

fn drive_letter(s: &str) -> Option<char> {
    let b = s.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':').then(|| (b[0] as char).to_ascii_uppercase())
}

/// Pure lexical normalization for a workspace `root_path` (slash style, `\\?\` / UNC, `.` / `..`, drive casing).
pub fn normalize_workspace_root_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() { return String::new(); }
    let slashed = trimmed.replace('\\', "/");
    let (is_unc, s) = if let Some(rest) = slashed.strip_prefix("//?/") {
        if rest.len() >= 4 && rest[..3].eq_ignore_ascii_case("unc") && rest.as_bytes()[3] == b'/' { (true, &rest[4..]) } else { (false, rest) }
    } else if slashed.starts_with("//") && !slashed.starts_with("///") { (true, &slashed[2..]) } else { (false, slashed.as_str()) };

    enum RootKind { Unc, Posix, DriveRooted(char), DriveRelative(char), Relative }
    let (root_kind, remainder) = if is_unc { (RootKind::Unc, s.trim_start_matches('/')) }
    else if s.starts_with('/') { (RootKind::Posix, s.trim_start_matches('/')) }
    else if let Some(drive) = drive_letter(s) {
        match s.as_bytes().get(2) {
            None => (RootKind::DriveRooted(drive), ""),
            Some(&b'/') => (RootKind::DriveRooted(drive), s[3..].trim_start_matches('/')),
            Some(_) => (RootKind::DriveRelative(drive), &s[2..]),
        }
    } else { (RootKind::Relative, s) };

    let mut segments: Vec<&str> = Vec::new();
    for seg in remainder.split('/').filter(|seg| !matches!(*seg, "" | ".")) {
        if seg == ".." {
            match root_kind {
                RootKind::Relative | RootKind::DriveRelative(_) => if segments.last().is_some_and(|&l| l != "..") { segments.pop(); } else { segments.push(".."); },
                RootKind::Unc => if segments.len() > 2 { segments.pop(); },
                RootKind::Posix | RootKind::DriveRooted(_) => { segments.pop(); }
            }
        } else { segments.push(seg); }
    }
    let joined = segments.join("/");
    match root_kind {
        RootKind::Unc => format!("//{joined}"), RootKind::Posix => format!("/{joined}"),
        RootKind::DriveRooted(d) => format!("{d}:/{joined}"), RootKind::DriveRelative(d) => format!("{d}:{joined}"),
        RootKind::Relative if joined.is_empty() => ".".to_string(), RootKind::Relative => joined,
    }
}

/// Computes a canonical comparison key (case-insensitive for Windows drive/UNC paths, case-sensitive for POSIX).
pub fn workspace_path_key(raw: &str) -> String {
    let norm = normalize_workspace_root_path(raw);
    if norm.starts_with("//") || drive_letter(&norm).is_some() { norm.to_lowercase() } else { norm }
}

/// Derives a clean default Workspace name from a workspace path using its directory basename.
pub fn default_workspace_name_from_path(normalized: &str) -> String {
    let norm = normalize_workspace_root_path(normalized);
    let candidate = norm.trim_end_matches('/').rsplit('/').find(|seg| !matches!(*seg, "" | "." | "..")).unwrap_or("");
    match drive_letter(candidate) {
        _ if candidate.is_empty() => "workspace".to_string(),
        Some(d) if candidate.len() == 2 => d.to_string(),
        _ => candidate.to_string(),
    }
}
