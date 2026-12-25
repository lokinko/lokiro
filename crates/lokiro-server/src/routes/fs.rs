//! Local filesystem directory browser and optional native OS folder picker endpoints.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use axum::Json;
use axum::extract::{Query, State};
use serde::{Deserialize, Serialize};

use lokiro_core::LokiroError;

use crate::state::AppState;
use crate::workspace_path::{
    normalize_workspace_root_path, resolve_host_workspace_root, resolve_local_workspace_root_path,
};

use super::ApiResult;

#[derive(Debug, Default, Deserialize)]
pub struct ListDirectoriesQuery { pub path: Option<String>, #[serde(default)] pub show_hidden: bool }

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FsRootKind { Host, Home, Drive, Root }

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FsRootEntry { pub label: String, pub path: String, pub kind: FsRootKind }

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FsDirectoryEntry { pub name: String, pub path: String, pub is_git_repo: bool, pub is_hidden: bool }

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ListDirectoriesResponse {
    pub current_path: String, pub parent_path: Option<String>, pub is_git_repo: bool,
    pub roots: Vec<FsRootEntry>, pub entries: Vec<FsDirectoryEntry>,
}

#[derive(Debug, Default, Deserialize)]
pub struct PickDirectoryRequest { pub initial_path: Option<String>, pub title: Option<String> }

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PickDirectoryResponse {
    pub supported: bool, pub cancelled: bool, pub path: Option<String>, pub message: Option<String>,
}

impl PickDirectoryResponse {
    fn unsupported(msg: impl Into<String>) -> Self { Self { supported: false, cancelled: false, path: None, message: Some(msg.into()) } }
    fn cancelled() -> Self { Self { supported: true, cancelled: true, path: None, message: None } }
    fn selected(path: String) -> Self { Self { supported: true, cancelled: false, path: Some(path), message: None } }
}

/// `GET /api/v1/fs/directories`
pub async fn list_directories(
    State(state): State<AppState>, Query(query): Query<ListDirectoriesQuery>,
) -> ApiResult<Json<ListDirectoriesResponse>> {
    let host_override = state.antigravity_session_override.read().await.as_ref().and_then(|ov| ov.host_workspace_root.clone());
    let listing = tokio::task::spawn_blocking(move || {
        build_directory_listing_with_host(query.path.as_deref(), query.show_hidden, host_override.as_deref())
    })
    .await
    .map_err(|err| LokiroError::Internal(format!("directory listing task failed: {err}")))??;
    Ok(Json(listing))
}

/// `POST /api/v1/fs/pick-directory`
pub async fn pick_directory(payload: Option<Json<PickDirectoryRequest>>) -> ApiResult<Json<PickDirectoryResponse>> {
    let req = payload.map(|Json(body)| body).unwrap_or_default();
    if is_native_picker_disabled() {
        return Ok(Json(PickDirectoryResponse::unsupported("Native directory picker is disabled by LOKIRO_DISABLE_NATIVE_PICKER")));
    }
    let initial_dir = resolve_picker_initial_dir(req.initial_path.as_deref());
    let title = req.title.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("Select Workspace Folder").to_string();
    Ok(Json(invoke_native_directory_picker(initial_dir.as_deref(), &title).await))
}

/// Builds a [`ListDirectoriesResponse`] synchronously for `requested_path` and `show_hidden`.
pub fn build_directory_listing(requested_path: Option<&str>, show_hidden: bool) -> Result<ListDirectoriesResponse, LokiroError> {
    build_directory_listing_with_host(requested_path, show_hidden, None)
}

fn build_directory_listing_with_host(
    requested_path: Option<&str>, show_hidden: bool, host_override: Option<&str>,
) -> Result<ListDirectoriesResponse, LokiroError> {
    let resolved_host = resolve_effective_host_root(host_override);
    let target_normalized = resolve_target_directory_path(requested_path, resolved_host.as_deref())?;
    let target_fs_path = PathBuf::from(&target_normalized);

    let map_io = |action: &str, err: std::io::Error| {
        if err.kind() == ErrorKind::NotFound { LokiroError::NotFound(format!("directory not found: {target_normalized}")) }
        else { LokiroError::Validation(format!("cannot {action} directory '{target_normalized}': {err}")) }
    };
    if !std::fs::metadata(&target_fs_path).map_err(|e| map_io("access", e))?.is_dir() {
        return Err(LokiroError::Validation(format!("path is not a directory: {target_normalized}")));
    }

    let mut entries = Vec::new();
    for entry in std::fs::read_dir(&target_fs_path).map_err(|e| map_io("read", e))?.flatten() {
        let entry_path = entry.path();
        let is_dir = match entry.file_type() {
            Ok(ft) if ft.is_dir() => true,
            Ok(ft) if !ft.is_symlink() => false,
            _ => std::fs::metadata(&entry_path).is_ok_and(|m| m.is_dir()),
        };
        if !is_dir { continue; }
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_hidden = is_hidden_directory_entry(&name, &entry);
        if !show_hidden && is_hidden { continue; }
        entries.push(FsDirectoryEntry {
            name, path: normalize_workspace_root_path(&entry_path.to_string_lossy()),
            is_git_repo: is_git_repo_dir(&entry_path), is_hidden,
        });
    }
    entries.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.name.cmp(&b.name)));

    let current_path = normalize_workspace_root_path(&target_normalized);
    Ok(ListDirectoriesResponse {
        parent_path: compute_parent_path(&current_path), current_path,
        is_git_repo: is_git_repo_dir(&target_fs_path),
        roots: discover_fs_roots(resolved_host.as_deref()), entries,
    })
}

/// Pure parser turning native folder-picker subprocess status/stdout/stderr into a [`PickDirectoryResponse`].
pub fn parse_picked_directory_output(
    exit_code: Option<i32>, stdout: &str, stderr: &str, cancel_exit_codes: &[i32],
) -> PickDirectoryResponse {
    let selected = stdout.lines().rev().map(|l| l.trim().trim_start_matches('\u{feff}')).find(|l| !l.is_empty());
    if exit_code == Some(0) {
        return selected.map(resolve_local_workspace_root_path).filter(|s| !s.is_empty())
            .map_or_else(PickDirectoryResponse::cancelled, PickDirectoryResponse::selected);
    }
    let trimmed_err = stderr.trim();
    if let Some(code) = exit_code && cancel_exit_codes.contains(&code) && (code != 1 || trimmed_err.is_empty()) {
        return PickDirectoryResponse::cancelled();
    }
    let message = if !trimmed_err.is_empty() {
        trimmed_err.to_string()
    } else if let Some(code) = exit_code {
        format!("Native directory picker exited with status code {code}")
    } else {
        "Native directory picker terminated unexpectedly".to_string()
    };
    PickDirectoryResponse::unsupported(message)
}

fn is_native_picker_disabled() -> bool {
    std::env::var("LOKIRO_DISABLE_NATIVE_PICKER").ok().is_some_and(|val| {
        let v = val.trim();
        v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes")
    })
}

fn resolve_existing_dir(raw: &str) -> Option<String> {
    let norm = resolve_local_workspace_root_path(raw);
    (!norm.is_empty() && Path::new(&norm).is_dir()).then_some(norm)
}

fn resolve_effective_host_root(host_override: Option<&str>) -> Option<String> {
    host_override.and_then(resolve_existing_dir)
        .or_else(|| resolve_host_workspace_root().filter(|p| Path::new(p).is_dir()))
}

fn resolve_user_home_dir() -> Option<String> {
    ["USERPROFILE", "HOME"].into_iter().filter_map(|v| std::env::var(v).ok()).find_map(|v| resolve_existing_dir(&v))
}

fn resolve_target_directory_path(requested_path: Option<&str>, resolved_host: Option<&str>) -> Result<String, LokiroError> {
    if let Some(raw) = requested_path.map(str::trim).filter(|s| !s.is_empty()) {
        let norm = resolve_local_workspace_root_path(raw);
        if norm.is_empty() { return Err(LokiroError::Validation("directory path must not be empty".to_string())); }
        return Ok(norm);
    }
    resolved_host.filter(|h| Path::new(h).is_dir()).map(normalize_workspace_root_path)
        .or_else(resolve_user_home_dir)
        .or_else(|| std::env::current_dir().ok().map(|c| normalize_workspace_root_path(&c.to_string_lossy())).filter(|s| !s.is_empty()))
        .ok_or_else(|| LokiroError::NotFound("unable to resolve a default local directory".to_string()))
}

fn is_git_repo_dir(dir: &Path) -> bool {
    std::fs::metadata(dir.join(".git")).is_ok_and(|m| m.is_dir() || m.is_file())
}

fn is_hidden_directory_entry(name: &str, entry: &std::fs::DirEntry) -> bool {
    if name.starts_with('.') { return true; }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if entry.metadata().is_ok_and(|m| (m.file_attributes() & (0x0000_0002 | 0x0000_0004)) != 0) { return true; }
    }
    #[cfg(not(windows))]
    { let _ = entry; }
    false
}

fn compute_parent_path(current_normalized: &str) -> Option<String> {
    let parent_str = Path::new(current_normalized).parent()?.to_string_lossy();
    if parent_str.is_empty() { return None; }
    let norm = normalize_workspace_root_path(&parent_str);
    (!norm.is_empty() && norm != current_normalized).then_some(norm)
}

fn discover_fs_roots(resolved_host: Option<&str>) -> Vec<FsRootEntry> {
    let mut roots = Vec::new();
    if let Some(host) = resolved_host && Path::new(host).is_dir() {
        roots.push(FsRootEntry { label: "Host".to_string(), path: normalize_workspace_root_path(host), kind: FsRootKind::Host });
    }
    if let Some(home) = resolve_user_home_dir() {
        roots.push(FsRootEntry { label: "Home".to_string(), path: home, kind: FsRootKind::Home });
    }
    #[cfg(windows)]
    for letter in 'A'..='Z' {
        let drive_path = format!("{letter}:/");
        if Path::new(&drive_path).is_dir() {
            roots.push(FsRootEntry { label: drive_path.clone(), path: drive_path, kind: FsRootKind::Drive });
        }
    }
    #[cfg(not(windows))]
    if Path::new("/").is_dir() {
        roots.push(FsRootEntry { label: "/".to_string(), path: "/".to_string(), kind: FsRootKind::Root });
    }
    roots
}

fn resolve_picker_initial_dir(raw_initial: Option<&str>) -> Option<String> {
    let norm = resolve_local_workspace_root_path(raw_initial?);
    if norm.is_empty() { return None; }
    let p = Path::new(&norm);
    if p.is_dir() { return Some(norm); }
    if p.is_file() && let Some(parent) = p.parent() && parent.is_dir() {
        return Some(normalize_workspace_root_path(&parent.to_string_lossy()));
    }
    None
}

#[cfg(any(target_os = "windows", unix))]
fn parse_cmd_output(output: std::process::Output, cancel_codes: &[i32]) -> PickDirectoryResponse {
    parse_picked_directory_output(
        output.status.code(), &String::from_utf8_lossy(&output.stdout), &String::from_utf8_lossy(&output.stderr), cancel_codes,
    )
}

#[cfg(target_os = "windows")]
const WINDOWS_PICK_DIR_SCRIPT: &str = r#"
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
Add-Type -AssemblyName System.Windows.Forms; Add-Type -AssemblyName System.Drawing
[System.Windows.Forms.Application]::EnableVisualStyles()
$owner = New-Object System.Windows.Forms.Form
$owner.TopMost = $true; $owner.StartPosition = [System.Windows.Forms.FormStartPosition]::CenterScreen
$owner.ShowInTaskbar = $false; $owner.Opacity = 0; $owner.Size = New-Object System.Drawing.Size(1, 1)
$dialog = New-Object System.Windows.Forms.FolderBrowserDialog
if ($dialog.PSObject.Properties['UseDescriptionForTitle']) { $dialog.UseDescriptionForTitle = $true }
$dialog.ShowNewFolderButton = $true
if (-not [string]::IsNullOrWhiteSpace($env:LOKIRO_PICK_TITLE)) { $dialog.Description = $env:LOKIRO_PICK_TITLE }
if (-not [string]::IsNullOrWhiteSpace($env:LOKIRO_PICK_INITIAL_PATH)) {
    $winPath = $env:LOKIRO_PICK_INITIAL_PATH -replace '/', '\'
    if (Test-Path -LiteralPath $winPath -PathType Container) { $dialog.SelectedPath = $winPath }
}
$owner.Show(); $owner.Activate()
try {
    if ($dialog.ShowDialog($owner) -eq [System.Windows.Forms.DialogResult]::OK -and -not [string]::IsNullOrWhiteSpace($dialog.SelectedPath)) {
        [Console]::Out.WriteLine($dialog.SelectedPath); exit 0
    } else { exit 10 }
} finally { $dialog.Dispose(); $owner.Close(); $owner.Dispose() }
"#;

#[cfg(target_os = "macos")]
const MACOS_PICK_DIR_SCRIPT: &str = r#"
set pickTitle to system attribute "LOKIRO_PICK_TITLE"
if pickTitle is "" then set pickTitle to "Select Workspace Folder"
set initPath to system attribute "LOKIRO_PICK_INITIAL_PATH"
try
    if initPath is not "" then
        set chosenFolder to choose folder with prompt pickTitle default location (POSIX file initPath)
    else
        set chosenFolder to choose folder with prompt pickTitle
    end if
    return POSIX path of chosenFolder
on error number -128
    return ""
end try
"#;

#[cfg(target_os = "windows")]
async fn invoke_native_directory_picker(initial_path: Option<&str>, title: &str) -> PickDirectoryResponse {
    let mut cmd = tokio::process::Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-STA", "-Command", WINDOWS_PICK_DIR_SCRIPT])
        .env("LOKIRO_PICK_TITLE", title).env("LOKIRO_PICK_INITIAL_PATH", initial_path.unwrap_or(""))
        .creation_flags(0x0800_0000);
    match cmd.output().await {
        Ok(output) => parse_cmd_output(output, &[10]),
        Err(err) => PickDirectoryResponse::unsupported(format!("Failed to launch Windows folder picker: {err}")),
    }
}

#[cfg(target_os = "macos")]
async fn invoke_native_directory_picker(initial_path: Option<&str>, title: &str) -> PickDirectoryResponse {
    let mut cmd = tokio::process::Command::new("osascript");
    cmd.args(["-e", MACOS_PICK_DIR_SCRIPT])
        .env("LOKIRO_PICK_TITLE", title).env("LOKIRO_PICK_INITIAL_PATH", initial_path.unwrap_or(""));
    match cmd.output().await {
        Ok(output) => parse_cmd_output(output, &[]),
        Err(err) => PickDirectoryResponse::unsupported(format!("Failed to launch macOS folder picker: {err}")),
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
async fn invoke_native_directory_picker(initial_path: Option<&str>, title: &str) -> PickDirectoryResponse {
    if !["DISPLAY", "WAYLAND_DISPLAY"].into_iter().any(|v| std::env::var(v).ok().is_some_and(|s| !s.trim().is_empty())) {
        return PickDirectoryResponse::unsupported("No graphical display (DISPLAY/WAYLAND_DISPLAY) available");
    }
    let init_env = initial_path.unwrap_or("");
    let mut zenity = tokio::process::Command::new("zenity");
    zenity.args(["--file-selection", "--directory"]).env("LOKIRO_PICK_TITLE", title).env("LOKIRO_PICK_INITIAL_PATH", init_env);
    if !title.is_empty() { zenity.arg(format!("--title={title}")); }
    if let Some(init) = initial_path {
        zenity.arg(format!("--filename={}{}", init, if init.ends_with('/') { "" } else { "/" }));
    }
    match zenity.output().await {
        Ok(out) => return parse_cmd_output(out, &[1]),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return PickDirectoryResponse::unsupported(format!("Failed to launch zenity: {e}")),
    }
    let mut kdialog = tokio::process::Command::new("kdialog");
    kdialog.arg("--getexistingdirectory").arg(initial_path.unwrap_or("."))
        .env("LOKIRO_PICK_TITLE", title).env("LOKIRO_PICK_INITIAL_PATH", init_env);
    if !title.is_empty() { kdialog.args(["--title", title]); }
    match kdialog.output().await {
        Ok(out) => parse_cmd_output(out, &[1]),
        Err(e) if e.kind() == ErrorKind::NotFound => PickDirectoryResponse::unsupported("Native folder picker unavailable (install zenity or kdialog)"),
        Err(e) => PickDirectoryResponse::unsupported(format!("Failed to launch kdialog: {e}")),
    }
}

#[cfg(not(any(target_os = "windows", unix)))]
async fn invoke_native_directory_picker(_initial_path: Option<&str>, _title: &str) -> PickDirectoryResponse {
    PickDirectoryResponse::unsupported("Native folder picker is not supported on this platform")
}
