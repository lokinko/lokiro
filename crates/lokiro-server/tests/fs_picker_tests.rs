//! End-to-end and unit tests for local filesystem directory browsing
//! (`GET /api/v1/fs/directories`) and native directory picker (`POST /api/v1/fs/pick-directory`).

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use uuid::Uuid;

use lokiro_core::LokiroError;
use lokiro_server::app::build_app;
use lokiro_server::routes::fs::{
    FsRootKind, ListDirectoriesResponse, PickDirectoryResponse, build_directory_listing,
    parse_picked_directory_output,
};
use lokiro_server::state::{AntigravitySessionOverride, AppState};
use lokiro_server::workspace_path::normalize_workspace_root_path;
use lokiro_store::Store;

static ENV_MUTEX: Mutex<()> = Mutex::new(());

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp test directory");
        Self { path: dir }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

struct EnvVarGuard {
    key: &'static str,
    previous: Option<String>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let previous = std::env::var(key).ok();
        // SAFETY: Serialized by `ENV_MUTEX` in tests that touch process env vars.
        unsafe {
            std::env::set_var(key, value);
        }
        Self { key, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        // SAFETY: Restoring previous value while still holding `ENV_MUTEX`.
        unsafe {
            match &self.previous {
                Some(prev) => std::env::set_var(self.key, prev),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

struct TestEnv {
    _tmp: TempDirGuard,
    addr: SocketAddr,
    state: AppState,
    client: reqwest::Client,
    srv_handle: JoinHandle<()>,
}

impl TestEnv {
    async fn plain() -> Self {
        let tmp = TempDirGuard::new("lokiro-fs-picker");
        let db_path = tmp.path.join("lokiro.db");
        let store = Store::connect_path(&db_path)
            .await
            .expect("connect sqlite store");
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral port");
        let addr = listener.local_addr().expect("listener local addr");

        let (state, _cmd_rx) = AppState::with_port(store, addr.port());
        let app = build_app(state.clone(), None, None);
        let srv_handle = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve axum app");
        });

        let client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("build reqwest test client");

        Self {
            _tmp: tmp,
            addr,
            state,
            client,
            srv_handle,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    async fn api_get(&self, path: &str, query: &[(&str, &str)]) -> (u16, Value) {
        let mut full_url = self.url(path);
        if !query.is_empty() {
            full_url.push('?');
            for (idx, (k, v)) in query.iter().enumerate() {
                if idx > 0 {
                    full_url.push('&');
                }
                full_url.push_str(&percent_encode_query(k));
                full_url.push('=');
                full_url.push_str(&percent_encode_query(v));
            }
        }
        let resp = self
            .client
            .get(full_url)
            .send()
            .await
            .expect("send GET request");
        let status = resp.status().as_u16();
        let body: Value = resp.json().await.expect("parse GET JSON response");
        (status, body)
    }

    async fn api_post(&self, path: &str, body: Option<Value>) -> (u16, Value) {
        let req = self.client.post(self.url(path));
        let req = match body {
            Some(payload) => req.json(&payload),
            None => req,
        };
        let resp = req.send().await.expect("send POST request");
        let status = resp.status().as_u16();
        let json_body: Value = resp.json().await.expect("parse POST JSON response");
        (status, json_body)
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        self.srv_handle.abort();
    }
}

fn percent_encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => {
                out.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    out
}

fn create_fixture_tree(root: &Path) {
    std::fs::create_dir_all(root.join("zeta")).unwrap();
    std::fs::create_dir_all(root.join("Alpha")).unwrap();
    std::fs::create_dir_all(root.join("beta-repo").join(".git")).unwrap();
    std::fs::create_dir_all(root.join("gamma-wt")).unwrap();
    std::fs::write(
        root.join("gamma-wt").join(".git"),
        "gitdir: /mock/main/.git/worktrees/gamma-wt\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.join(".hidden-dir")).unwrap();
    std::fs::write(root.join("readme.txt"), "not a directory").unwrap();
}

#[tokio::test]
async fn e2e_fs_directories_default_and_host_override() {
    let env = TestEnv::plain().await;
    let host_dir = TempDirGuard::new("lokiro-fs-host");
    std::fs::create_dir_all(host_dir.path.join("sub-project")).unwrap();

    // Override host workspace root via isolated AppState (without mutating global env).
    {
        let mut guard = env.state.antigravity_session_override.write().await;
        *guard = Some(AntigravitySessionOverride {
            host_workspace_root: Some(host_dir.path.to_string_lossy().into_owned()),
            ..Default::default()
        });
    }

    let (status, raw) = env.api_get("/api/v1/fs/directories", &[]).await;
    assert_eq!(status, 200, "unexpected response: {raw}");
    let listing: ListDirectoriesResponse =
        serde_json::from_value(raw).expect("deserialize ListDirectoriesResponse");

    let expected_host = normalize_workspace_root_path(&host_dir.path.to_string_lossy());
    assert_eq!(listing.current_path, expected_host);
    assert!(
        !listing.current_path.contains('\\'),
        "output path must use forward slashes: {}",
        listing.current_path
    );
    assert!(
        listing
            .roots
            .iter()
            .any(|r| r.kind == FsRootKind::Host && r.path == expected_host),
        "roots should contain host entry: {:?}",
        listing.roots
    );
    #[cfg(windows)]
    assert!(
        listing.roots.iter().any(|r| r.kind == FsRootKind::Drive),
        "Windows roots should enumerate at least one drive: {:?}",
        listing.roots
    );
    #[cfg(not(windows))]
    assert!(
        listing
            .roots
            .iter()
            .any(|r| r.kind == FsRootKind::Root && r.path == "/"),
        "Unix roots should contain '/': {:?}",
        listing.roots
    );
    assert_eq!(listing.entries.len(), 1);
    assert_eq!(listing.entries[0].name, "sub-project");

    // Blank path parameter falls back identically to omitted path.
    let (blank_status, blank_raw) = env
        .api_get("/api/v1/fs/directories", &[("path", "   ")])
        .await;
    assert_eq!(blank_status, 200);
    let blank_listing: ListDirectoriesResponse = serde_json::from_value(blank_raw).unwrap();
    assert_eq!(blank_listing.current_path, expected_host);
}

#[tokio::test]
async fn e2e_fs_directories_sorting_git_detection_hidden_and_parent() {
    let env = TestEnv::plain().await;
    let fixture = TempDirGuard::new("lokiro-fs-tree");
    create_fixture_tree(&fixture.path);

    let fixture_str = fixture.path.to_string_lossy().into_owned();
    let expected_current = normalize_workspace_root_path(&fixture_str);
    let expected_parent = fixture
        .path
        .parent()
        .map(|p| normalize_workspace_root_path(&p.to_string_lossy()));

    // Default: show_hidden = false
    let (status, raw) = env
        .api_get("/api/v1/fs/directories", &[("path", &fixture_str)])
        .await;
    assert_eq!(status, 200, "unexpected response: {raw}");
    let listing: ListDirectoriesResponse = serde_json::from_value(raw).unwrap();

    assert_eq!(listing.current_path, expected_current);
    assert_eq!(listing.parent_path, expected_parent);
    assert!(!listing.is_git_repo);

    let names: Vec<&str> = listing.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["Alpha", "beta-repo", "gamma-wt", "zeta"],
        "entries should be sorted case-insensitively and exclude files and dot-hidden dirs"
    );

    let by_name = |name: &str| {
        listing
            .entries
            .iter()
            .find(|e| e.name == name)
            .unwrap_or_else(|| panic!("missing entry {name}"))
    };
    assert!(!by_name("Alpha").is_git_repo);
    assert!(by_name("beta-repo").is_git_repo);
    assert!(by_name("gamma-wt").is_git_repo);
    assert!(!by_name("zeta").is_git_repo);
    assert!(listing.entries.iter().all(|e| !e.is_hidden));

    // Query show_hidden=true -> includes `.hidden-dir`
    let (hidden_status, hidden_raw) = env
        .api_get(
            "/api/v1/fs/directories",
            &[("path", &fixture_str), ("show_hidden", "true")],
        )
        .await;
    assert_eq!(hidden_status, 200);
    let hidden_listing: ListDirectoriesResponse = serde_json::from_value(hidden_raw).unwrap();
    let hidden_entry = hidden_listing
        .entries
        .iter()
        .find(|e| e.name == ".hidden-dir")
        .expect(".hidden-dir should be included when show_hidden=true");
    assert!(hidden_entry.is_hidden);
    assert!(!hidden_entry.is_git_repo);

    // Navigating into both regular `.git` repo and worktree `.git` file repo reports `is_git_repo: true`
    for repo_name in ["beta-repo", "gamma-wt"] {
        let repo_path = fixture.path.join(repo_name).to_string_lossy().into_owned();
        let (st, body) = env
            .api_get("/api/v1/fs/directories", &[("path", &repo_path)])
            .await;
        assert_eq!(st, 200);
        let parsed: ListDirectoriesResponse = serde_json::from_value(body).unwrap();
        assert!(parsed.is_git_repo, "{repo_name} should report is_git_repo=true");
        assert_eq!(parsed.parent_path.as_deref(), Some(expected_current.as_str()));
    }

    // Filesystem root reports `parent_path: null`
    let root_path = {
        #[cfg(windows)]
        {
            let drive_prefix = &expected_current[..3]; // e.g. "C:/" or "D:/"
            drive_prefix.to_string()
        }
        #[cfg(not(windows))]
        {
            "/".to_string()
        }
    };
    let (root_status, root_raw) = env
        .api_get("/api/v1/fs/directories", &[("path", &root_path)])
        .await;
    assert_eq!(root_status, 200, "failed to list root {root_path}: {root_raw}");
    let root_listing: ListDirectoriesResponse = serde_json::from_value(root_raw).unwrap();
    assert_eq!(root_listing.current_path, root_path);
    assert_eq!(root_listing.parent_path, None);
}

#[tokio::test]
async fn e2e_fs_directories_error_validation_404_and_400() {
    let env = TestEnv::plain().await;
    let fixture = TempDirGuard::new("lokiro-fs-errors");
    create_fixture_tree(&fixture.path);

    // 404 NotFound for non-existent directory
    let missing_path = fixture
        .path
        .join("definitely-does-not-exist")
        .to_string_lossy()
        .into_owned();
    let (status_404, body_404) = env
        .api_get("/api/v1/fs/directories", &[("path", &missing_path)])
        .await;
    assert_eq!(status_404, 404, "expected 404, got: {body_404}");
    assert_eq!(body_404["code"], "NOT_FOUND");

    // 400 Validation for regular file
    let file_path = fixture.path.join("readme.txt").to_string_lossy().into_owned();
    let (status_400, body_400) = env
        .api_get("/api/v1/fs/directories", &[("path", &file_path)])
        .await;
    assert_eq!(status_400, 400, "expected 400, got: {body_400}");
    assert_eq!(body_400["code"], "VALIDATION_ERROR");

    // Verify direct helper returns exact LokiroError variants too.
    assert!(matches!(
        build_directory_listing(Some(&missing_path), false),
        Err(LokiroError::NotFound(_))
    ));
    assert!(matches!(
        build_directory_listing(Some(&file_path), false),
        Err(LokiroError::Validation(_))
    ));
}

#[tokio::test]
async fn e2e_fs_pick_directory_disabled_fallback_without_gui() {
    let _lock = ENV_MUTEX.lock().expect("lock ENV_MUTEX");
    let _guard = EnvVarGuard::set("LOKIRO_DISABLE_NATIVE_PICKER", "1");

    let env = TestEnv::plain().await;

    // Request with JSON body
    let (status, raw) = env
        .api_post(
            "/api/v1/fs/pick-directory",
            Some(json!({
                "initial_path": "D:/workspace/demo",
                "title": "Choose Project Folder"
            })),
        )
        .await;
    assert_eq!(status, 200, "unexpected pick-directory response: {raw}");
    let parsed: PickDirectoryResponse = serde_json::from_value(raw).unwrap();
    assert!(!parsed.supported);
    assert!(!parsed.cancelled);
    assert_eq!(parsed.path, None);
    assert!(
        parsed
            .message
            .as_deref()
            .is_some_and(|m| m.contains("LOKIRO_DISABLE_NATIVE_PICKER")),
        "expected disable message, got: {:?}",
        parsed.message
    );

    // Request with no body at all should also succeed cleanly.
    let (empty_status, empty_raw) = env.api_post("/api/v1/fs/pick-directory", None).await;
    assert_eq!(empty_status, 200, "unexpected empty POST response: {empty_raw}");
    let parsed_empty: PickDirectoryResponse = serde_json::from_value(empty_raw).unwrap();
    assert!(!parsed_empty.supported);
    assert!(!parsed_empty.cancelled);
    assert_eq!(parsed_empty.path, None);
}

#[test]
fn unit_parse_picked_directory_output_handles_selection_cancel_and_errors() {
    // 1. Windows selected path with BOM, backslashes, trailing separator, CRLF
    let win_ok = parse_picked_directory_output(
        Some(0),
        "\u{feff}d:\\Users\\Desktop\\my repo\\\r\n",
        "",
        &[10],
    );
    assert_eq!(
        win_ok,
        PickDirectoryResponse {
            supported: true,
            cancelled: false,
            path: Some("D:/Users/Desktop/my repo".to_string()),
            message: None,
        }
    );

    // 2. POSIX selected path
    let posix_ok = parse_picked_directory_output(Some(0), "/home/dev/project/\n", "", &[1]);
    assert_eq!(
        posix_ok,
        PickDirectoryResponse {
            supported: true,
            cancelled: false,
            path: Some("/home/dev/project".to_string()),
            message: None,
        }
    );

    // 3. Explicit cancel exit code (Windows PowerShell exit 10)
    let win_cancel = parse_picked_directory_output(Some(10), "", "", &[10]);
    assert_eq!(
        win_cancel,
        PickDirectoryResponse {
            supported: true,
            cancelled: true,
            path: None,
            message: None,
        }
    );

    // 4. Empty stdout on exit 0 (macOS AppleScript -128 cancel path)
    let mac_cancel = parse_picked_directory_output(Some(0), "   \n", "", &[]);
    assert_eq!(
        mac_cancel,
        PickDirectoryResponse {
            supported: true,
            cancelled: true,
            path: None,
            message: None,
        }
    );

    // 5. Linux zenity/kdialog cancel (exit 1 with empty stderr)
    let linux_cancel = parse_picked_directory_output(Some(1), "", "  ", &[1]);
    assert_eq!(
        linux_cancel,
        PickDirectoryResponse {
            supported: true,
            cancelled: true,
            path: None,
            message: None,
        }
    );

    // 6. Linux display error (exit 1 with non-empty stderr -> unsupported, not cancelled)
    let linux_err = parse_picked_directory_output(
        Some(1),
        "",
        "Gtk-WARNING: cannot open display",
        &[1],
    );
    assert!(!linux_err.supported);
    assert!(!linux_err.cancelled);
    assert_eq!(linux_err.path, None);
    assert_eq!(
        linux_err.message.as_deref(),
        Some("Gtk-WARNING: cannot open display")
    );

    // 7. Non-cancel error exit code
    let crash = parse_picked_directory_output(Some(2), "", "powershell failed", &[10]);
    assert!(!crash.supported);
    assert!(!crash.cancelled);
    assert_eq!(crash.path, None);
    assert_eq!(crash.message.as_deref(), Some("powershell failed"));
}
