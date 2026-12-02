//! Local filesystem directory browser and optional native OS folder picker endpoints.
//!
//! Provides:
//! - `GET /api/v1/fs/directories?path=<optional>&show_hidden=<optional bool>`
//! - `POST /api/v1/fs/pick-directory`
//!
//! All returned paths are normalized through `normalize_workspace_root_path` /
//! `resolve_local_workspace_root_path` so the browser UI can pick real local absolute
//! directories despite browser file-input sandbox restrictions.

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

/// Query parameters for `GET /api/v1/fs/directories`.
#[derive(Debug, Default, Deserialize)]
pub struct ListDirectoriesQuery {
    pub path: Option<String>,
    #[serde(default)]
    pub show_hidden: bool,
}

/// Kind of quick-access filesystem root entry.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FsRootKind {
    Host,
    Home,
    Drive,
    Root,
}

/// Quick-access filesystem root entry (`host`, `home`, Windows drive, or Unix `/`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FsRootEntry {
    pub label: String,
    pub path: String,
    pub kind: FsRootKind,
}

/// Single subdirectory entry returned by `GET /api/v1/fs/directories`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FsDirectoryEntry {
    pub name: String,
    pub path: String,
    pub is_git_repo: bool,
    pub is_hidden: bool,
}

/// Response payload for `GET /api/v1/fs/directories`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ListDirectoriesResponse {
    pub current_path: String,
    pub parent_path: Option<String>,
    pub is_git_repo: bool,
    pub roots: Vec<FsRootEntry>,
    pub entries: Vec<FsDirectoryEntry>,
}

/// Optional request payload for `POST /api/v1/fs/pick-directory`.
#[derive(Debug, Default, Deserialize)]
pub struct PickDirectoryRequest {
    pub initial_path: Option<String>,
    pub title: Option<String>,
}

/// Response payload for `POST /api/v1/fs/pick-directory`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PickDirectoryResponse {
    pub supported: bool,
    pub cancelled: bool,
    pub path: Option<String>,
    pub message: Option<String>,
}

/// `GET /api/v1/fs/directories`
///
/// Lists subdirectories of `path` (or the default workspace/home/cwd fallback when omitted)
/// on a blocking thread pool task so disk traversal never stalls the Tokio runtime.
pub async fn list_directories(
    State(state): State<AppState>,
    Query(query): Query<ListDirectoriesQuery>,
) -> ApiResult<Json<ListDirectoriesResponse>> {
    let host_override = {
        let guard = state.antigravity_session_override.read().await;
        guard
            .as_ref()
            .and_then(|ov| ov.host_workspace_root.clone())
    };
    let requested_path = query.path;
    let show_hidden = query.show_hidden;

    let listing = tokio::task::spawn_blocking(move || {
        build_directory_listing_with_host(
            requested_path.as_deref(),
            show_hidden,
            host_override.as_deref(),
        )
    })
    .await
    .map_err(|err| LokiroError::Internal(format!("directory listing task failed: {err}")))??;

    Ok(Json(listing))
}

/// `POST /api/v1/fs/pick-directory`
///
/// Opens an optional native OS folder-selection dialog asynchronously via
/// `tokio::process::Command`, passing parameters strictly via environment variables
/// (`LOKIRO_PICK_INITIAL_PATH`, `LOKIRO_PICK_TITLE`) to avoid command injection.
pub async fn pick_directory(
    payload: Option<Json<PickDirectoryRequest>>,
) -> ApiResult<Json<PickDirectoryResponse>> {
    let req = payload.map(|Json(body)| body).unwrap_or_default();

    if is_native_picker_disabled() {
        return Ok(Json(PickDirectoryResponse {
            supported: false,
            cancelled: false,
            path: None,
            message: Some(
                "Native directory picker is disabled by LOKIRO_DISABLE_NATIVE_PICKER".to_string(),
            ),
        }));
    }

    let initial_dir = resolve_picker_initial_dir(req.initial_path.as_deref());
    let title = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Select Workspace Folder")
        .to_string();

    let response = invoke_native_directory_picker(initial_dir.as_deref(), &title).await;
    Ok(Json(response))
}

/// Builds a [`ListDirectoriesResponse`] synchronously for `requested_path` and `show_hidden`.
pub fn build_directory_listing(
    requested_path: Option<&str>,
    show_hidden: bool,
) -> Result<ListDirectoriesResponse, LokiroError> {
    build_directory_listing_with_host(requested_path, show_hidden, None)
}

fn build_directory_listing_with_host(
    requested_path: Option<&str>,
    show_hidden: bool,
    host_override: Option<&str>,
) -> Result<ListDirectoriesResponse, LokiroError> {
    let resolved_host = resolve_effective_host_root(host_override);
    let target_normalized = resolve_target_directory_path(requested_path, resolved_host.as_deref())?;
    let target_fs_path = PathBuf::from(&target_normalized);

    let meta = match std::fs::metadata(&target_fs_path) {
        Ok(m) => m,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Err(LokiroError::NotFound(format!(
                "directory not found: {target_normalized}"
            )));
        }
        Err(err) => {
            return Err(LokiroError::Validation(format!(
                "cannot access directory '{target_normalized}': {err}"
            )));
        }
    };

    if !meta.is_dir() {
        return Err(LokiroError::Validation(format!(
            "path is not a directory: {target_normalized}"
        )));
    }

    let read_dir = match std::fs::read_dir(&target_fs_path) {
        Ok(rd) => rd,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Err(LokiroError::NotFound(format!(
                "directory not found: {target_normalized}"
            )));
        }
        Err(err) => {
            return Err(LokiroError::Validation(format!(
                "cannot read directory '{target_normalized}': {err}"
            )));
        }
    };

    let mut entries = Vec::new();
    for entry_res in read_dir {
        let Ok(entry) = entry_res else {
            // Silently skip individual unreadable entries.
            continue;
        };
        let entry_path = entry.path();
        let is_dir = match entry.file_type() {
            Ok(ft) if ft.is_dir() => true,
            Ok(ft) if ft.is_symlink() => std::fs::metadata(&entry_path)
                .map(|m| m.is_dir())
                .unwrap_or(false),
            Ok(_) => false,
            Err(_) => std::fs::metadata(&entry_path)
                .map(|m| m.is_dir())
                .unwrap_or(false),
        };
        if !is_dir {
            continue;
        }

        let name = entry.file_name().to_string_lossy().into_owned();
        let is_hidden = is_hidden_directory_entry(&name, &entry);
        if !show_hidden && is_hidden {
            continue;
        }

        let norm_entry_path = normalize_workspace_root_path(&entry_path.to_string_lossy());
        let is_git_repo = is_git_repo_dir(&entry_path);

        entries.push(FsDirectoryEntry {
            name,
            path: norm_entry_path,
            is_git_repo,
            is_hidden,
        });
    }

    entries.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
    });

    let current_path = normalize_workspace_root_path(&target_normalized);
    let parent_path = compute_parent_path(&current_path);
    let is_git_repo = is_git_repo_dir(&target_fs_path);
    let roots = discover_fs_roots(resolved_host.as_deref());

    Ok(ListDirectoriesResponse {
        current_path,
        parent_path,
        is_git_repo,
        roots,
        entries,
    })
}

/// Pure parser turning native folder-picker subprocess status/stdout/stderr into a
/// normalized [`PickDirectoryResponse`].
pub fn parse_picked_directory_output(
    exit_code: Option<i32>,
    stdout: &str,
    stderr: &str,
    cancel_exit_codes: &[i32],
) -> PickDirectoryResponse {
    let selected_line = stdout
        .lines()
        .rev()
        .map(|line| line.trim().trim_start_matches('\u{feff}'))
        .find(|line| !line.is_empty());

    if exit_code == Some(0) {
        if let Some(raw_selected) = selected_line {
            let normalized = resolve_local_workspace_root_path(raw_selected);
            if !normalized.is_empty() {
                return PickDirectoryResponse {
                    supported: true,
                    cancelled: false,
                    path: Some(normalized),
                    message: None,
                };
            }
        }
        return PickDirectoryResponse {
            supported: true,
            cancelled: true,
            path: None,
            message: None,
        };
    }

    let trimmed_err = stderr.trim();
    if let Some(code) = exit_code
        && cancel_exit_codes.contains(&code)
        && (code != 1 || trimmed_err.is_empty())
    {
        return PickDirectoryResponse {
            supported: true,
            cancelled: true,
            path: None,
            message: None,
        };
    }

    let message = if trimmed_err.is_empty() {
        match exit_code {
            Some(code) => format!("Native directory picker exited with status code {code}"),
            None => "Native directory picker terminated unexpectedly".to_string(),
        }
    } else {
        trimmed_err.to_string()
    };

    PickDirectoryResponse {
        supported: false,
        cancelled: false,
        path: None,
        message: Some(message),
    }
}

fn is_native_picker_disabled() -> bool {
    std::env::var("LOKIRO_DISABLE_NATIVE_PICKER")
        .ok()
        .map(|val| {
            let v = val.trim();
            v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes")
        })
        .unwrap_or(false)
}

fn resolve_effective_host_root(host_override: Option<&str>) -> Option<String> {
    if let Some(raw) = host_override.map(str::trim).filter(|s| !s.is_empty()) {
        let norm = resolve_local_workspace_root_path(raw);
        if !norm.is_empty() && Path::new(&norm).is_dir() {
            return Some(norm);
        }
    }
    resolve_host_workspace_root().filter(|p| Path::new(p).is_dir())
}

fn resolve_user_home_dir() -> Option<String> {
    for var in ["USERPROFILE", "HOME"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                let norm = resolve_local_workspace_root_path(trimmed);
                if !norm.is_empty() && Path::new(&norm).is_dir() {
                    return Some(norm);
                }
            }
        }
    }
    None
}

fn resolve_target_directory_path(
    requested_path: Option<&str>,
    resolved_host: Option<&str>,
) -> Result<String, LokiroError> {
    if let Some(raw) = requested_path.map(str::trim).filter(|s| !s.is_empty()) {
        let norm = resolve_local_workspace_root_path(raw);
        if norm.is_empty() {
            return Err(LokiroError::Validation(
                "directory path must not be empty".to_string(),
            ));
        }
        return Ok(norm);
    }

    if let Some(host) = resolved_host
        && Path::new(host).is_dir()
    {
        return Ok(normalize_workspace_root_path(host));
    }

    if let Some(home) = resolve_user_home_dir() {
        return Ok(home);
    }

    if let Ok(cwd) = std::env::current_dir() {
        let norm = normalize_workspace_root_path(&cwd.to_string_lossy());
        if !norm.is_empty() {
            return Ok(norm);
        }
    }

    Err(LokiroError::NotFound(
        "unable to resolve a default local directory".to_string(),
    ))
}

fn is_git_repo_dir(dir: &Path) -> bool {
    let dot_git = dir.join(".git");
    std::fs::metadata(&dot_git)
        .map(|meta| meta.is_dir() || meta.is_file())
        .unwrap_or(false)
}

fn is_hidden_directory_entry(name: &str, entry: &std::fs::DirEntry) -> bool {
    if name.starts_with('.') {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x0000_0002;
        const FILE_ATTRIBUTE_SYSTEM: u32 = 0x0000_0004;
        if let Ok(meta) = entry.metadata() {
            let attrs = meta.file_attributes();
            if (attrs & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM)) != 0 {
                return true;
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = entry;
    }
    false
}

fn compute_parent_path(current_normalized: &str) -> Option<String> {
    let path = Path::new(current_normalized);
    let parent = path.parent()?;
    let parent_str = parent.to_string_lossy();
    if parent_str.is_empty() {
        return None;
    }
    let normalized_parent = normalize_workspace_root_path(&parent_str);
    if normalized_parent.is_empty() || normalized_parent == current_normalized {
        None
    } else {
        Some(normalized_parent)
    }
}

fn discover_fs_roots(resolved_host: Option<&str>) -> Vec<FsRootEntry> {
    let mut roots = Vec::new();

    if let Some(host) = resolved_host
        && Path::new(host).is_dir()
    {
        roots.push(FsRootEntry {
            label: "Host".to_string(),
            path: normalize_workspace_root_path(host),
            kind: FsRootKind::Host,
        });
    }

    if let Some(home) = resolve_user_home_dir() {
        roots.push(FsRootEntry {
            label: "Home".to_string(),
            path: home,
            kind: FsRootKind::Home,
        });
    }

    #[cfg(windows)]
    {
        for letter in 'A'..='Z' {
            let drive_path = format!("{letter}:/");
            if Path::new(&drive_path).is_dir() {
                roots.push(FsRootEntry {
                    label: drive_path.clone(),
                    path: drive_path,
                    kind: FsRootKind::Drive,
                });
            }
        }
    }

    #[cfg(not(windows))]
    {
        if Path::new("/").is_dir() {
            roots.push(FsRootEntry {
                label: "/".to_string(),
                path: "/".to_string(),
                kind: FsRootKind::Root,
            });
        }
    }

    roots
}

fn resolve_picker_initial_dir(raw_initial: Option<&str>) -> Option<String> {
    let raw = raw_initial.map(str::trim).filter(|s| !s.is_empty())?;
    let norm = resolve_local_workspace_root_path(raw);
    if norm.is_empty() {
        return None;
    }
    let p = Path::new(&norm);
    if p.is_dir() {
        return Some(norm);
    }
    if p.is_file()
        && let Some(parent) = p.parent()
        && parent.is_dir()
    {
        return Some(normalize_workspace_root_path(&parent.to_string_lossy()));
    }
    None
}

#[cfg(target_os = "windows")]
const WINDOWS_PICK_DIR_SCRIPT: &str = r#"
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
[System.Windows.Forms.Application]::EnableVisualStyles()
$owner = New-Object System.Windows.Forms.Form
$owner.TopMost = $true
$owner.StartPosition = [System.Windows.Forms.FormStartPosition]::CenterScreen
$owner.ShowInTaskbar = $false
$owner.Opacity = 0
$owner.Size = New-Object System.Drawing.Size(1, 1)
$dialog = New-Object System.Windows.Forms.FolderBrowserDialog
if ($dialog.PSObject.Properties['UseDescriptionForTitle']) {
    $dialog.UseDescriptionForTitle = $true
}
$dialog.ShowNewFolderButton = $true
$title = $env:LOKIRO_PICK_TITLE
if (-not [string]::IsNullOrWhiteSpace($title)) {
    $dialog.Description = $title
}
$initPath = $env:LOKIRO_PICK_INITIAL_PATH
if (-not [string]::IsNullOrWhiteSpace($initPath)) {
    $winPath = $initPath -replace '/', '\'
    if (Test-Path -LiteralPath $winPath -PathType Container) {
        $dialog.SelectedPath = $winPath
    }
}
$owner.Show()
$owner.Activate()
try {
    $result = $dialog.ShowDialog($owner)
    if ($result -eq [System.Windows.Forms.DialogResult]::OK -and -not [string]::IsNullOrWhiteSpace($dialog.SelectedPath)) {
        [Console]::Out.WriteLine($dialog.SelectedPath)
        exit 0
    } else {
        exit 10
    }
} finally {
    $dialog.Dispose()
    $owner.Close()
    $owner.Dispose()
}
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
async fn invoke_native_directory_picker(
    initial_path: Option<&str>,
    title: &str,
) -> PickDirectoryResponse {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let mut cmd = tokio::process::Command::new("powershell.exe");
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-STA",
        "-Command",
        WINDOWS_PICK_DIR_SCRIPT,
    ])
    .env("LOKIRO_PICK_TITLE", title)
    .env("LOKIRO_PICK_INITIAL_PATH", initial_path.unwrap_or(""))
    .creation_flags(CREATE_NO_WINDOW);

    match cmd.output().await {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            parse_picked_directory_output(output.status.code(), &stdout, &stderr, &[10])
        }
        Err(err) => PickDirectoryResponse {
            supported: false,
            cancelled: false,
            path: None,
            message: Some(format!("Failed to launch Windows folder picker: {err}")),
        },
    }
}

#[cfg(target_os = "macos")]
async fn invoke_native_directory_picker(
    initial_path: Option<&str>,
    title: &str,
) -> PickDirectoryResponse {
    let mut cmd = tokio::process::Command::new("osascript");
    cmd.args(["-e", MACOS_PICK_DIR_SCRIPT])
        .env("LOKIRO_PICK_TITLE", title)
        .env("LOKIRO_PICK_INITIAL_PATH", initial_path.unwrap_or(""));

    match cmd.output().await {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            parse_picked_directory_output(output.status.code(), &stdout, &stderr, &[])
        }
        Err(err) => PickDirectoryResponse {
            supported: false,
            cancelled: false,
            path: None,
            message: Some(format!("Failed to launch macOS folder picker: {err}")),
        },
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
async fn invoke_native_directory_picker(
    initial_path: Option<&str>,
    title: &str,
) -> PickDirectoryResponse {
    let has_display = std::env::var("DISPLAY")
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
        || std::env::var("WAYLAND_DISPLAY")
            .ok()
            .is_some_and(|v| !v.trim().is_empty());
    if !has_display {
        return PickDirectoryResponse {
            supported: false,
            cancelled: false,
            path: None,
            message: Some("No graphical display (DISPLAY/WAYLAND_DISPLAY) available".to_string()),
        };
    }

    // 1. Try zenity
    let mut zenity = tokio::process::Command::new("zenity");
    zenity
        .args(["--file-selection", "--directory"])
        .env("LOKIRO_PICK_TITLE", title)
        .env("LOKIRO_PICK_INITIAL_PATH", initial_path.unwrap_or(""));
    if !title.is_empty() {
        zenity.arg(format!("--title={title}"));
    }
    if let Some(init) = initial_path {
        let with_slash = if init.ends_with('/') {
            init.to_string()
        } else {
            format!("{init}/")
        };
        zenity.arg(format!("--filename={with_slash}"));
    }

    match zenity.output().await {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            return parse_picked_directory_output(output.status.code(), &stdout, &stderr, &[1]);
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => {
            return PickDirectoryResponse {
                supported: false,
                cancelled: false,
                path: None,
                message: Some(format!("Failed to launch zenity: {err}")),
            };
        }
    }

    // 2. Fallback to kdialog
    let mut kdialog = tokio::process::Command::new("kdialog");
    kdialog
        .arg("--getexistingdirectory")
        .arg(initial_path.unwrap_or("."))
        .env("LOKIRO_PICK_TITLE", title)
        .env("LOKIRO_PICK_INITIAL_PATH", initial_path.unwrap_or(""));
    if !title.is_empty() {
        kdialog.args(["--title", title]);
    }

    match kdialog.output().await {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            parse_picked_directory_output(output.status.code(), &stdout, &stderr, &[1])
        }
        Err(err) if err.kind() == ErrorKind::NotFound => PickDirectoryResponse {
            supported: false,
            cancelled: false,
            path: None,
            message: Some("Native folder picker unavailable (install zenity or kdialog)".to_string()),
        },
        Err(err) => PickDirectoryResponse {
            supported: false,
            cancelled: false,
            path: None,
            message: Some(format!("Failed to launch kdialog: {err}")),
        },
    }
}

#[cfg(not(any(target_os = "windows", unix)))]
async fn invoke_native_directory_picker(
    _initial_path: Option<&str>,
    _title: &str,
) -> PickDirectoryResponse {
    PickDirectoryResponse {
        supported: false,
        cancelled: false,
        path: None,
        message: Some("Native folder picker is not supported on this platform".to_string()),
    }
}
