//! End-to-end integration tests for `lokiro-server`:
//! real SQLite WAL store, real temporary Git repository, real Axum TCP listener,
//! real HTTP/1.1 + WebSocket client, 5-node diamond DAG compilation from mid-node,
//! parallel Git worktree execution, human director interjection, HITL approvals,
//! Master Context revision governance, runtime ApprovalBridge relay, and audit replay.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use uuid::Uuid;

use axum::Router;
use lokiro_core::{
    AgentInfo, AgentProvider, AgentStatus, AgentTransport, ApprovalKind, ApprovalStatus,
    AuditEvent, RunStatus, TaskStatus,
};
use lokiro_mcp::{build_streamable_http_service_with_managers, run_stdio_proxy_io};
use lokiro_runtime::{ApprovalDecision, RuntimeApprovalRequest, resolve_git_binary};
use lokiro_server::app::build_app;
use lokiro_server::orchestrator::{spawn_approval_bridge_relay, spawn_orchestrator};
use lokiro_server::state::AppState;
use lokiro_store::Store;

/// Generous polling budget for Git worktree E2E tests on Windows where `git.exe` spawns can
/// intermittently stall for 10–30s under endpoint security scanning.
const WORKTREE_TEST_TIMEOUT: Duration = Duration::from_secs(120);

// =============================================================================
// Minimal Real HTTP/1.1 & RFC 6455 WebSocket Test Client (zero extra crate deps)
// =============================================================================

struct HttpResponse {
    status: u16,
    body: Vec<u8>,
}

impl HttpResponse {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| {
            panic!(
                "invalid JSON body (status {}): {e}\nbody: {}",
                self.status,
                String::from_utf8_lossy(&self.body)
            )
        })
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

async fn http_request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    json_body: Option<Value>,
) -> HttpResponse {
    let mut stream = TcpStream::connect(addr)
        .await
        .expect("connect to test HTTP server");

    let body_bytes = json_body
        .map(|v| serde_json::to_vec(&v).unwrap())
        .unwrap_or_default();

    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAccept: application/json\r\n"
    );
    if !body_bytes.is_empty() {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!("Content-Length: {}\r\n", body_bytes.len()));
    }
    req.push_str("\r\n");

    stream.write_all(req.as_bytes()).await.unwrap();
    if !body_bytes.is_empty() {
        stream.write_all(&body_bytes).await.unwrap();
    }
    stream.flush().await.unwrap();

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();

    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP response header terminator");
    let header_str = String::from_utf8_lossy(&raw[..header_end]);
    let mut lines = header_str.split("\r\n");
    let status_line = lines.next().expect("HTTP status line");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("HTTP status code")
        .parse()
        .expect("numeric status code");

    let is_chunked = lines.any(|l| {
        let lower = l.to_ascii_lowercase();
        lower.starts_with("transfer-encoding:") && lower.contains("chunked")
    });

    let body_raw = &raw[header_end + 4..];
    let body = if is_chunked {
        decode_chunked(body_raw)
    } else {
        body_raw.to_vec()
    };

    HttpResponse { status, body }
}

fn decode_chunked(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(pos) = data.windows(2).position(|w| w == b"\r\n") {
        let size_str = std::str::from_utf8(&data[..pos]).unwrap().trim();
        let size_hex = size_str.split(';').next().unwrap().trim();
        let Ok(len) = usize::from_str_radix(size_hex, 16) else {
            break;
        };
        data = &data[pos + 2..];
        if len == 0 {
            break;
        }
        let take = len.min(data.len());
        out.extend_from_slice(&data[..take]);
        data = &data[take..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    out
}

struct TestWsClient {
    reader: BufReader<tokio::net::tcp::OwnedReadHalf>,
    writer: tokio::net::tcp::OwnedWriteHalf,
}

impl TestWsClient {
    async fn connect(addr: SocketAddr, path: &str) -> Self {
        let stream = TcpStream::connect(addr)
            .await
            .expect("connect to test WS server");
        let (read_half, mut write_half) = stream.into_split();
        let req = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: {addr}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        write_half.write_all(req.as_bytes()).await.unwrap();
        write_half.flush().await.unwrap();

        let mut reader = BufReader::new(read_half);
        let mut status_line = String::new();
        reader.read_line(&mut status_line).await.unwrap();
        assert!(
            status_line.contains("101"),
            "expected 101 Switching Protocols, got: {status_line}"
        );
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            if line == "\r\n" || line.is_empty() {
                break;
            }
        }

        Self {
            reader,
            writer: write_half,
        }
    }

    async fn next_text_frame(&mut self, timeout: Duration) -> Option<String> {
        tokio::time::timeout(timeout, async {
            let mut assembled = Vec::new();
            let mut reading_text = false;
            loop {
                let mut hdr = [0u8; 2];
                if self.reader.read_exact(&mut hdr).await.is_err() {
                    return None;
                }
                let fin = (hdr[0] & 0x80) != 0;
                let opcode = hdr[0] & 0x0F;
                let masked = (hdr[1] & 0x80) != 0;
                let len7 = (hdr[1] & 0x7F) as u64;

                let payload_len: usize = match len7 {
                    126 => {
                        let mut ext = [0u8; 2];
                        self.reader.read_exact(&mut ext).await.ok()?;
                        u16::from_be_bytes(ext) as usize
                    }
                    127 => {
                        let mut ext = [0u8; 8];
                        self.reader.read_exact(&mut ext).await.ok()?;
                        u64::from_be_bytes(ext) as usize
                    }
                    n => n as usize,
                };

                let mask = if masked {
                    let mut m = [0u8; 4];
                    self.reader.read_exact(&mut m).await.ok()?;
                    Some(m)
                } else {
                    None
                };

                let mut payload = vec![0u8; payload_len];
                self.reader.read_exact(&mut payload).await.ok()?;
                if let Some(m) = mask {
                    for (i, b) in payload.iter_mut().enumerate() {
                        *b ^= m[i % 4];
                    }
                }

                match opcode {
                    0x8 => return None,
                    0x9 => {
                        // Reply to Ping with masked Pong
                        let mut pong = vec![0x8A, 0x80];
                        pong.extend_from_slice(&[0, 0, 0, 0]);
                        let _ = self.writer.write_all(&pong).await;
                        continue;
                    }
                    0xA => continue,
                    0x1 => {
                        reading_text = true;
                        assembled.extend_from_slice(&payload);
                    }
                    0x0 if reading_text => {
                        assembled.extend_from_slice(&payload);
                    }
                    _ => continue,
                }

                if fin && reading_text {
                    return String::from_utf8(assembled).ok();
                }
            }
        })
        .await
        .ok()
        .flatten()
    }
}

// =============================================================================
// Temp Directory & Git Repo Fixture
// =============================================================================

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self { path: dir }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn init_git_repo(repo_dir: &Path) {
    let run_git = |args: &[&str]| {
        let out = Command::new(resolve_git_binary())
            .args(args)
            .current_dir(repo_dir)
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(&["init"]);
    run_git(&["config", "user.name", "Lokiro Test"]);
    run_git(&["config", "user.email", "lokiro-test@example.com"]);
    std::fs::write(repo_dir.join("README.md"), "# Lokiro Test Repo\n").unwrap();
    run_git(&["add", "-A"]);
    run_git(&["commit", "-m", "chore: initial commit"]);
}

struct TestServer {
    addr: SocketAddr,
    state: AppState,
    _orch_handle: JoinHandle<()>,
    _srv_handle: JoinHandle<()>,
}

async fn spawn_test_server(db_path: &Path, web_dist: Option<PathBuf>) -> TestServer {
    let store = Store::connect_path(db_path)
        .await
        .expect("connect sqlite store");
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().unwrap();

    let (state, cmd_rx) = AppState::with_port(store, addr.port());
    let orch_handle = spawn_orchestrator(state.clone(), cmd_rx);
    let mcp_service = build_streamable_http_service_with_managers(
        state.store.clone(),
        state.worktree_mgr.clone(),
        state.lease_mgr.clone(),
    );
    let mcp_router = Router::new().nest_service("/mcp", mcp_service);
    let app = build_app(state.clone(), Some(mcp_router), web_dist);

    let srv_handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    TestServer {
        addr,
        state,
        _orch_handle: orch_handle,
        _srv_handle: srv_handle,
    }
}

// =============================================================================
// Full Diamond DAG + Worktree + HITL + WebSocket + Context Revision E2E Test
// =============================================================================

#[tokio::test]
async fn e2e_diamond_dag_worktrees_hitl_ws_and_context_revisions() {
    let tmp = TempDirGuard::new("lokiro-e2e-diamond");
    let repo_dir = tmp.path.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_git_repo(&repo_dir);

    let db_path = tmp.path.join("lokiro.db");
    let srv = spawn_test_server(&db_path, None).await;
    let addr = srv.addr;

    // 1. Health check
    let health = http_request(addr, "GET", "/health", None).await;
    assert_eq!(health.status, 200);
    let health_json = health.json();
    assert_eq!(health_json["status"], "ok");
    assert_eq!(health_json["sqlite_wal"], true);

    // 2. Create Workspace bound to the real temp Git repo
    let ws_res = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "e2e-diamond-ws",
            "root_path": repo_dir.to_string_lossy(),
            "description": "E2E diamond DAG test workspace",
            "default_isolation": "shared_lock"
        })),
    )
    .await;
    assert_eq!(ws_res.status, 201, "{}", ws_res.text());
    let ws_id = ws_res.json()["id"].as_str().unwrap().to_string();

    // Connect real WebSocket subscriber before actions begin
    let mut ws = TestWsClient::connect(
        addr,
        &format!("/ws/events?workspace_id={ws_id}&after_seq=0"),
    )
    .await;

    // 3. Create Master Context Doc
    let doc_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/context/docs"),
        Some(json!({
            "slug": "architecture-charter",
            "title": "Architecture Charter",
            "content": "# Charter v1\nInitial rules.",
            "pinned": true,
            "tags": ["architecture", "backend"],
            "updated_by": "human_director"
        })),
    )
    .await;
    assert_eq!(doc_res.status, 201, "{}", doc_res.text());
    let doc_id = doc_res.json()["id"].as_str().unwrap().to_string();

    // 4. Create 5-node diamond DAG: T1 -> T2 -> (T3 || T4) -> T5
    // T1 is already done so mid-node compilation from T2 has no unmet upstream errors.
    let t1 = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "T1 Seed Spec",
            "status": "done",
            "isolation_mode": "read_only",
            "approval_policy": "none"
        })),
    )
    .await
    .json();
    let t1_id = t1["id"].as_str().unwrap().to_string();

    let t2 = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "T2 Contract Design",
            "status": "ready",
            "isolation_mode": "shared_lock",
            "approval_policy": "none",
            "write_scope": ["specs/**"]
        })),
    )
    .await
    .json();
    let t2_id = t2["id"].as_str().unwrap().to_string();

    // T3: GitWorktree + SameWave (WavePeers) + OnComplete (BeforeHandoff approval)
    let t3 = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "T3 Backend Worktree",
            "status": "backlog",
            "isolation_mode": "git_worktree",
            "approval_policy": "on_complete",
            "discovery_policy": {
                "mode": "same_wave",
                "allowed_peer_ids": [],
                "allowed_channels": [],
                "max_messages_per_run": 10,
                "allow_direct_peer_messaging": false
            },
            "write_scope": ["src/backend/**"],
            "metadata": {
                "mock_write_file": {
                    "relative_path": "src/backend/mod.rs",
                    "content": "pub fn backend_ready() -> bool { true }\n"
                }
            }
        })),
    )
    .await
    .json();
    let t3_id = t3["id"].as_str().unwrap().to_string();

    // T4: parallel GitWorktree + SameWave + proposes Master Context patch
    let t4 = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "T4 Client Worktree",
            "status": "backlog",
            "isolation_mode": "git_worktree",
            "approval_policy": "none",
            "discovery_policy": {
                "mode": "same_wave",
                "allowed_peer_ids": [],
                "allowed_channels": [],
                "max_messages_per_run": 10,
                "allow_direct_peer_messaging": false
            },
            "write_scope": ["src/client/**"],
            "metadata": {
                "mock_write_file": {
                    "relative_path": "src/client/mod.rs",
                    "content": "pub fn client_ready() -> bool { true }\n"
                },
                "mock_propose_context_patch": {
                    "doc_id": doc_id,
                    "proposed_content": "# Charter v2\nInitial rules.\n- Verified client + backend parallel worktrees.",
                    "diff_summary": "Add verified parallel worktree note",
                    "rationale": "Record Wave 1 client lane architectural decision"
                }
            }
        })),
    )
    .await
    .json();
    let t4_id = t4["id"].as_str().unwrap().to_string();

    let t5 = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "T5 Integration Signoff",
            "status": "backlog",
            "isolation_mode": "read_only",
            "approval_policy": "none",
            "read_scope": ["src/**"]
        })),
    )
    .await
    .json();
    let t5_id = t5["id"].as_str().unwrap().to_string();

    // Create diamond edges
    for (from, to, kind) in [
        (&t1_id, &t2_id, "hard_dependency"),
        (&t2_id, &t3_id, "artifact_handoff"),
        (&t2_id, &t4_id, "artifact_handoff"),
        (&t3_id, &t5_id, "hard_dependency"),
        (&t4_id, &t5_id, "hard_dependency"),
    ] {
        let edge_res = http_request(
            addr,
            "POST",
            &format!("/api/v1/workspaces/{ws_id}/edges"),
            Some(json!({
                "from_task_id": from,
                "to_task_id": to,
                "kind": kind
            })),
        )
        .await;
        assert_eq!(edge_res.status, 201, "{}", edge_res.text());
    }

    // 5. Dry-run compile from top-level node T2 -> (T3 || T4) -> T5 (compiled Bottom-Up)
    let compile_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/compile"),
        Some(json!({
            "entry_task_ids": [t2_id],
            "include_pinned_context": true
        })),
    )
    .await;
    assert_eq!(compile_res.status, 200, "{}", compile_res.text());
    let plan = compile_res.json();
    assert_eq!(plan["has_errors"], false);
    assert_eq!(plan["execution_order"], "bottom_up");
    let waves = plan["waves"].as_array().unwrap();
    assert_eq!(waves.len(), 3, "expected 3 Bottom-Up waves: T5 -> (T3||T4) -> T2");
    assert_eq!(waves[0]["lanes"].as_array().unwrap().len(), 1);
    assert_eq!(waves[0]["lanes"][0]["task_id"], t5_id);
    assert_eq!(waves[1]["lanes"].as_array().unwrap().len(), 2);
    assert_eq!(waves[2]["lanes"].as_array().unwrap().len(), 1);
    assert_eq!(waves[2]["lanes"][0]["task_id"], t2_id);
    // Verify WavePeers visibility between T3 and T4
    let vis = plan["visibility_matrix"].as_array().unwrap();
    let t3_vis = vis.iter().find(|v| v["task_id"] == t3_id).unwrap();
    assert!(
        t3_vis["visible_peer_task_ids"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p == &t4_id),
        "T3 should discover same-wave peer T4"
    );

    // 6. Start workflow run & dispatch mock workers
    // Stage 1 automatically decomposes unexpanded human leaf T5 into 2 Agent leaf cases,
    // replans Bottom-Up (Wave 0 = 2 T5 leaves -> Wave 1 = T5 -> Wave 2 = T3||T4 -> Wave 3 = T2),
    // and enforces human confirmation on Wave 0 leaves before rolling upward.
    let start_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [t2_id],
            "include_pinned_context": true,
            "dispatch_mock_agents": true
        })),
    )
    .await;
    assert_eq!(start_res.status, 201, "{}", start_res.text());
    let run_id = start_res.json()["run"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Wait for Stage 1 auto-decomposed Wave 0 leaves (under T5) to reach in_review
    let deadline_w0 = Instant::now() + WORKTREE_TEST_TIMEOUT;
    loop {
        let detail = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
            .await
            .json();
        let steps = detail["steps"].as_array().unwrap();
        let w0_in_review = steps
            .iter()
            .filter(|s| s["wave_index"] == 0 && s["status"] == "in_review")
            .count();
        if steps.len() == 6 && w0_in_review == 2 {
            let t5_step = steps.iter().find(|s| s["task_id"] == t5_id).unwrap();
            assert_eq!(t5_step["status"], "blocked");
            break;
        }
        assert!(
            Instant::now() < deadline_w0,
            "timed out waiting for auto-decomposed Wave 0 leaves in_review: {detail}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Approve both Wave 0 leaf human confirmation gates so Bottom-Up execution advances through T5 to (T3 || T4)
    let leaf_approvals = http_request(
        addr,
        "GET",
        &format!("/api/v1/approvals?workspace_id={ws_id}&status=pending"),
        None,
    )
    .await
    .json();
    let leaf_pending = leaf_approvals.as_array().unwrap();
    assert_eq!(leaf_pending.len(), 2, "expected 2 leaf confirmation approvals: {leaf_approvals}");
    for appr in leaf_pending {
        let aid = appr["id"].as_str().unwrap();
        let res = http_request(
            addr,
            "POST",
            &format!("/api/v1/approvals/{aid}/resolve"),
            Some(json!({
                "decision": "approved",
                "decided_by": "human_director",
                "decision_note": "Leaf case confirmed"
            })),
        )
        .await;
        assert_eq!(res.status, 200, "{}", res.text());
    }

    // Wait until T3 reaches InReview and T4 reaches Done (waiting for T3 handoff approval before Wave 3 T2)
    let deadline = Instant::now() + WORKTREE_TEST_TIMEOUT;
    loop {
        let detail = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
            .await
            .json();
        let steps = detail["steps"].as_array().unwrap();
        let t3_step = steps.iter().find(|s| s["task_id"] == t3_id).unwrap();
        let t4_step = steps.iter().find(|s| s["task_id"] == t4_id).unwrap();
        if t3_step["status"] == "in_review" && t4_step["status"] == "done" {
            // Confirm T2 (top wave) is still blocked behind Wave 2 approval barrier
            let t2_step = steps.iter().find(|s| s["task_id"] == t2_id).unwrap();
            assert_eq!(t2_step["status"], "blocked");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for T3=in_review & T4=done: {detail}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // 7. Inject [HUMAN DIRECTOR] message into the run's bounded discussion channel
    let channels = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}/channels"), None)
        .await
        .json();
    let channels_arr = channels.as_array().unwrap();
    assert!(!channels_arr.is_empty(), "expected compiled run channels");
    let ch_id = channels_arr[0]["id"].as_str().unwrap().to_string();

    let interject_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/channels/{ch_id}/messages"),
        Some(json!({
            "content": "[HUMAN DIRECTOR] Prioritize clean error handling before final sign-off."
        })),
    )
    .await;
    assert_eq!(interject_res.status, 201, "{}", interject_res.text());
    assert_eq!(interject_res.json()["sender_type"], "human_director");

    let msgs = http_request(addr, "GET", &format!("/api/v1/channels/{ch_id}/messages"), None)
        .await
        .json();
    assert!(
        msgs.as_array()
            .unwrap()
            .iter()
            .any(|m| m["sender_type"] == "human_director"),
        "human director message must appear in channel history"
    );

    // 8. Approve T4's Master Context patch proposal & verify revision bumped to v2
    let proposals = http_request(
        addr,
        "GET",
        &format!("/api/v1/workspaces/{ws_id}/context/proposals"),
        None,
    )
    .await
    .json();
    let prop_arr = proposals.as_array().unwrap();
    assert_eq!(prop_arr.len(), 1, "expected 1 context patch proposal from T4");
    let prop_id = prop_arr[0]["id"].as_str().unwrap().to_string();

    let resolve_prop = http_request(
        addr,
        "POST",
        &format!("/api/v1/context/proposals/{prop_id}/resolve"),
        Some(json!({
            "decision": "approved",
            "reviewed_by": "human_director",
            "review_comment": "LGTM"
        })),
    )
    .await;
    assert_eq!(resolve_prop.status, 200, "{}", resolve_prop.text());
    assert_eq!(resolve_prop.json()["status"], "applied");

    let updated_doc = http_request(addr, "GET", &format!("/api/v1/context/docs/{doc_id}"), None)
        .await
        .json();
    assert_eq!(updated_doc["version"], 2);
    assert!(
        updated_doc["content"]
            .as_str()
            .unwrap()
            .contains("Verified client + backend")
    );

    let revisions = http_request(
        addr,
        "GET",
        &format!("/api/v1/context/docs/{doc_id}/revisions"),
        None,
    )
    .await
    .json();
    assert_eq!(revisions.as_array().unwrap().len(), 2);

    // 9. Approve T3's TaskCompletion handoff & wait for Wave 3 (T2) + Run completion
    let approvals = http_request(
        addr,
        "GET",
        &format!("/api/v1/approvals?workspace_id={ws_id}&status=pending"),
        None,
    )
    .await
    .json();
    let t3_approval = approvals
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["task_id"] == t3_id && a["kind"] == "task_completion")
        .expect("pending T3 task_completion approval");
    let t3_approval_id = t3_approval["id"].as_str().unwrap().to_string();

    let approve_t3 = http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{t3_approval_id}/resolve"),
        Some(json!({
            "decision": "approved",
            "decided_by": "human_director",
            "decision_note": "Backend worktree diff approved"
        })),
    )
    .await;
    assert_eq!(approve_t3.status, 200, "{}", approve_t3.text());
    assert_eq!(approve_t3.json()["status"], "approved");

    // Wait for T2 (top wave) and the WorkflowRun to reach Completed
    let deadline = Instant::now() + WORKTREE_TEST_TIMEOUT;
    loop {
        let detail = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
            .await
            .json();
        if detail["run"]["status"] == "completed" {
            let steps = detail["steps"].as_array().unwrap();
            let t2_step = steps.iter().find(|s| s["task_id"] == t2_id).unwrap();
            assert_eq!(t2_step["status"], "done");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for run completion: {detail}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Verify both worktrees merged into the temp Git repo root
    assert!(
        repo_dir.join("src/backend/mod.rs").is_file(),
        "T3 worktree deliverable must be merged to repo root"
    );
    assert!(
        repo_dir.join("src/client/mod.rs").is_file(),
        "T4 worktree deliverable must be merged to repo root"
    );

    // Verify agents registry recorded mock workers
    let agents = http_request(addr, "GET", &format!("/api/v1/agents?workspace_id={ws_id}"), None)
        .await
        .json();
    assert!(!agents.as_array().unwrap().is_empty());

    // 10. Verify /api/v1/runs/{run_id}/timeline audit replay events
    let timeline_res = http_request(
        addr,
        "GET",
        &format!("/api/v1/runs/{run_id}/timeline?limit=500"),
        None,
    )
    .await;
    assert_eq!(timeline_res.status, 200);
    let timeline: Vec<AuditEvent> = serde_json::from_slice(&timeline_res.body).unwrap();
    let event_types: Vec<&str> = timeline.iter().map(|e| e.event_type.as_str()).collect();
    for expected in [
        "run.started",
        "run.wave_started",
        "worktree.created",
        "task.claimed",
        "discussion.message_posted",
        "task.handoff",
        "approval.requested",
        "approval.resolved",
        "worktree.merged",
        "run.completed",
    ] {
        assert!(
            event_types.contains(&expected),
            "timeline missing expected event '{expected}'; got: {event_types:?}"
        );
    }

    // 11. Verify WebSocket streamed real AuditEvent JSON frames
    let mut ws_event_types = Vec::new();
    while let Some(frame) = ws.next_text_frame(Duration::from_millis(300)).await {
        let ev: AuditEvent = serde_json::from_str(&frame).expect("valid AuditEvent JSON over WS");
        ws_event_types.push(ev.event_type);
        if ws_event_types.iter().any(|t| t == "run.completed") {
            break;
        }
    }
    assert!(
        ws_event_types.iter().any(|t| t == "run.started"),
        "WebSocket missed run.started; got: {ws_event_types:?}"
    );
    assert!(
        ws_event_types.iter().any(|t| t == "run.completed"),
        "WebSocket missed run.completed; got: {ws_event_types:?}"
    );
}

// =============================================================================
// Additional Control Plane Tests: ApprovalBridge, Connectors, Static SPA, Lifecycle
// =============================================================================

#[tokio::test]
async fn e2e_runtime_approval_bridge_connectors_and_static_spa() {
    let tmp = TempDirGuard::new("lokiro-e2e-bridge");
    let ws_dir = tmp.path.join("workspace");
    let web_dist = tmp.path.join("web_dist");
    std::fs::create_dir_all(&ws_dir).unwrap();
    std::fs::create_dir_all(&web_dist).unwrap();
    std::fs::write(web_dist.join("index.html"), "<html><body>Lokiro UI</body></html>").unwrap();

    let db_path = tmp.path.join("lokiro.db");
    let store = Store::connect_path(&db_path).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let (state, cmd_rx) = AppState::with_port(store.clone(), addr.port());
    let _orch = spawn_orchestrator(state.clone(), cmd_rx);
    let app = build_app(state.clone(), None, Some(web_dist));
    let _srv = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    // 1. Verify SPA fallback serving
    let spa = http_request(addr, "GET", "/boards/demo", None).await;
    assert_eq!(spa.status, 200);
    assert!(spa.text().contains("Lokiro UI"));

    // 2. Create workspace & test connectors status/generate
    let ws = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "connectors-ws",
            "root_path": ws_dir.to_string_lossy()
        })),
    )
    .await
    .json();
    let ws_id = ws["id"].as_str().unwrap().to_string();

    let status_before = http_request(
        addr,
        "GET",
        &format!("/api/v1/connectors/status?workspace_id={ws_id}"),
        None,
    )
    .await;
    assert_eq!(status_before.status, 200);
    assert_eq!(status_before.json()["antigravity_configured"], false);

    let gen_res = http_request(
        addr,
        "POST",
        "/api/v1/connectors/generate",
        Some(json!({ "workspace_id": ws_id })),
    )
    .await;
    assert_eq!(gen_res.status, 200, "{}", gen_res.text());
    assert_eq!(gen_res.json()["written"], true);
    assert!(ws_dir.join(".agents/mcp_config.json").is_file());

    let status_after = http_request(
        addr,
        "GET",
        &format!("/api/v1/workspaces/{ws_id}/connectors/status"),
        None,
    )
    .await
    .json();
    assert_eq!(status_after["antigravity_configured"], true);

    // 3. Verify ApprovalBridge <-> /api/v1/approvals/{id}/resolve oneshot relay
    let now = chrono::Utc::now();
    store
        .register_agent(AgentInfo {
            id: "codex-app-1".to_string(),
            workspace_id: ws_id.clone(),
            name: "Codex App Server".to_string(),
            provider: AgentProvider::Codex,
            transport: AgentTransport::CodexAppServer,
            status: AgentStatus::Busy,
            capabilities: vec!["code".to_string()],
            current_task_id: None,
            last_heartbeat_at: now,
            metadata: json!({}),
            registered_at: now,
        })
        .await
        .unwrap();

    let bridge = spawn_approval_bridge_relay(
        state.clone(),
        ws_id.clone(),
        None,
        None,
        Some("codex-app-1".to_string()),
    );

    let req_fut = tokio::spawn(async move {
        bridge
            .request_approval(RuntimeApprovalRequest {
                request_id: "rpc-99".to_string(),
                kind: ApprovalKind::CommandExecution,
                title: "Run cargo test".to_string(),
                description: "Verify runtime command approval bridge".to_string(),
                payload: json!({ "command": "cargo test" }),
            })
            .await
    });

    // Wait for pending approval to appear in REST queue
    let approval_deadline = Instant::now() + Duration::from_secs(5);
    let approval_id = loop {
        let list = http_request(
            addr,
            "GET",
            &format!("/api/v1/workspaces/{ws_id}/approvals?status=pending"),
            None,
        )
        .await
        .json();
        if let Some(first) = list.as_array().and_then(|a| a.first()) {
            break first["id"].as_str().unwrap().to_string();
        }
        assert!(Instant::now() < approval_deadline, "timed out waiting for bridge approval");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    let res = http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{approval_id}/resolve"),
        Some(json!({ "decision": "approved", "decided_by": "human_director" })),
    )
    .await;
    assert_eq!(res.status, 200);
    assert_eq!(res.json()["status"], ApprovalStatus::Approved.as_str());

    let decision = req_fut.await.unwrap().expect("oneshot approval decision");
    assert_eq!(decision, ApprovalDecision::Accept);

    // 4. Verify run pause/resume/cancel & dispatch-mock endpoints
    let t = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({ "title": "Single Pauseable Task", "status": "ready" })),
    )
    .await
    .json();
    let tid = t["id"].as_str().unwrap().to_string();

    let run = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [tid],
            "dispatch_mock_agents": false
        })),
    )
    .await
    .json();
    let rid = run["run"]["id"].as_str().unwrap().to_string();

    let paused = http_request(addr, "POST", &format!("/api/v1/runs/{rid}/pause"), None)
        .await
        .json();
    assert_eq!(paused["status"], RunStatus::Paused.as_str());

    let resumed = http_request(addr, "POST", &format!("/api/v1/runs/{rid}/resume"), None)
        .await
        .json();
    assert_eq!(resumed["status"], RunStatus::Running.as_str());

    let dispatched = http_request(
        addr,
        "POST",
        &format!("/api/v1/runs/{rid}/dispatch-mock"),
        None,
    )
    .await;
    assert_eq!(dispatched.status, 200);

    // Wait for auto-decomposed Wave 0+ leaf approvals and complete bottom-up roll-up to tid
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut approved_ids = std::collections::HashSet::new();
    loop {
        let pending_approvals = http_request(
            addr,
            "GET",
            &format!("/api/v1/approvals?workspace_id={ws_id}&status=pending"),
            None,
        )
        .await
        .json();
        for appr in pending_approvals.as_array().unwrap() {
            let aid = appr["id"].as_str().unwrap().to_string();
            if approved_ids.insert(aid.clone()) {
                let res = http_request(
                    addr,
                    "POST",
                    &format!("/api/v1/approvals/{aid}/resolve"),
                    Some(json!({
                        "decision": "approved",
                        "decided_by": "human_director",
                        "decision_note": "Leaf verified"
                    })),
                )
                .await;
                assert_eq!(res.status, 200, "{}", res.text());
            }
        }

        let d = http_request(addr, "GET", &format!("/api/v1/runs/{rid}"), None)
            .await
            .json();
        if d["run"]["status"] == "completed" {
            let steps = d["steps"].as_array().unwrap();
            assert_eq!(steps.len(), 3);
            assert!(steps.iter().all(|s| s["status"] == TaskStatus::Done.as_str()));
            assert_eq!(approved_ids.len(), 2, "both auto-decomposed leaves must require human approval");
            break;
        }
        assert!(Instant::now() < deadline, "timed out: {d}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

struct McpHttpResponse {
    status: u16,
    session_id: Option<String>,
    content_type: String,
    body: Vec<u8>,
}

async fn mcp_http_post(
    addr: SocketAddr,
    payload: &Value,
    session_id: Option<&str>,
) -> McpHttpResponse {
    let mut stream = TcpStream::connect(addr)
        .await
        .expect("connect to MCP HTTP server");
    let body_bytes = serde_json::to_vec(payload).unwrap();
    let mut req = format!(
        "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\n",
        body_bytes.len()
    );
    if let Some(sid) = session_id {
        req.push_str(&format!("Mcp-Session-Id: {sid}\r\n"));
    }
    req.push_str("\r\n");

    stream.write_all(req.as_bytes()).await.unwrap();
    stream.write_all(&body_bytes).await.unwrap();
    stream.flush().await.unwrap();

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();

    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP response header terminator");
    let header_str = String::from_utf8_lossy(&raw[..header_end]);
    let mut lines = header_str.split("\r\n");
    let status_line = lines.next().expect("HTTP status line");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("HTTP status code")
        .parse()
        .expect("numeric status code");

    let mut sid = None;
    let mut content_type = String::new();
    let mut is_chunked = false;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            let lower = name.trim().to_ascii_lowercase();
            let val = value.trim().to_string();
            if lower == "mcp-session-id" {
                sid = Some(val);
            } else if lower == "content-type" {
                content_type = val;
            } else if lower == "transfer-encoding" && val.to_ascii_lowercase().contains("chunked") {
                is_chunked = true;
            }
        }
    }

    let body_raw = &raw[header_end + 4..];
    let body = if is_chunked {
        decode_chunked(body_raw)
    } else {
        body_raw.to_vec()
    };

    McpHttpResponse {
        status,
        session_id: sid,
        content_type,
        body,
    }
}

fn parse_mcp_json_response(resp: &McpHttpResponse) -> Value {
    let text = String::from_utf8_lossy(&resp.body);
    if resp
        .content_type
        .to_ascii_lowercase()
        .contains("text/event-stream")
    {
        for line in text.lines() {
            let trimmed = line.trim_end_matches('\r');
            if let Some(data) = trimmed.strip_prefix("data:") {
                let candidate = data.trim();
                if !candidate.is_empty() {
                    return serde_json::from_str(candidate).unwrap_or_else(|e| {
                        panic!("invalid SSE JSON payload: {e}\npayload: {candidate}")
                    });
                }
            }
        }
        panic!("no SSE data payload in MCP response: {text}");
    } else {
        serde_json::from_slice(&resp.body).unwrap_or_else(|e| {
            panic!("invalid JSON payload (status {}): {e}\nbody: {text}", resp.status)
        })
    }
}

#[tokio::test]
async fn e2e_mcp_streamable_http_and_stdio_proxy_handshake() {
    let temp = TempDirGuard::new("lokiro-mcp-e2e");
    let ws_dir = temp.path.join("workspace");
    std::fs::create_dir_all(&ws_dir).unwrap();

    let db_path = temp.path.join("lokiro.db");
    let srv = spawn_test_server(&db_path, None).await;
    let addr = srv.addr;

    // Create workspace and a ready task over REST so MCP tools/resources can inspect them
    let ws = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "MCP E2E Workspace",
            "root_path": ws_dir.to_string_lossy(),
            "default_branch": "main"
        })),
    )
    .await
    .json();
    let ws_id = ws["id"].as_str().unwrap().to_string();

    let task = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "MCP Ready Task",
            "status": "ready",
            "write_scope": ["src/**"]
        })),
    )
    .await
    .json();
    let task_id = task["id"].as_str().unwrap().to_string();

    // 1. Streamable HTTP: initialize
    let init_resp = mcp_http_post(
        addr,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "lokiro-e2e-test", "version": "0.1.0" }
            }
        }),
        None,
    )
    .await;
    assert_eq!(init_resp.status, 200, "{}", String::from_utf8_lossy(&init_resp.body));
    let session_id = init_resp
        .session_id
        .clone()
        .expect("Mcp-Session-Id header returned on initialize");
    let init_json = parse_mcp_json_response(&init_resp);
    assert_eq!(init_json["id"], 1);
    assert_eq!(init_json["result"]["serverInfo"]["name"], "lokiro-mcp");

    // 2. notifications/initialized
    let notif_resp = mcp_http_post(
        addr,
        &json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }),
        Some(&session_id),
    )
    .await;
    assert!(
        notif_resp.status == 202 || notif_resp.status == 200,
        "unexpected status {} for notifications/initialized",
        notif_resp.status
    );

    // 3. tools/list -> all 18 tools
    let tools_resp = mcp_http_post(
        addr,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        }),
        Some(&session_id),
    )
    .await;
    assert_eq!(tools_resp.status, 200);
    let tools_json = parse_mcp_json_response(&tools_resp);
    let tools = tools_json["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 18, "expected 18 MCP tools, got {}", tools.len());

    // 4. resources/list -> includes workspace master-context and task packet
    let res_resp = mcp_http_post(
        addr,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "resources/list",
            "params": {}
        }),
        Some(&session_id),
    )
    .await;
    assert_eq!(res_resp.status, 200);
    let res_json = parse_mcp_json_response(&res_resp);
    let resources = res_json["result"]["resources"].as_array().unwrap();
    let uris: Vec<&str> = resources
        .iter()
        .filter_map(|r| r["uri"].as_str())
        .collect();
    assert!(uris.contains(&format!("lokiro://workspaces/{ws_id}/master-context").as_str()));
    assert!(uris.contains(&format!("lokiro://tasks/{task_id}/packet").as_str()));

    // 5. Real MCP tool calls: agent_register + task_list_ready
    let reg_resp = mcp_http_post(
        addr,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "agent_register",
                "arguments": {
                    "workspace_id": ws_id,
                    "name": "http-mcp-agent",
                    "provider": "antigravity",
                    "transport": "mcp_streamable_http",
                    "model": "gemini-4-neon-high",
                    "effort": "high",
                    "capabilities": ["rust"]
                }
            }
        }),
        Some(&session_id),
    )
    .await;
    assert_eq!(reg_resp.status, 200);
    let reg_json = parse_mcp_json_response(&reg_resp);
    assert!(reg_json["error"].is_null(), "agent_register error: {reg_json}");
    assert_eq!(
        reg_json["result"]["structuredContent"]["agent"]["name"],
        "http-mcp-agent"
    );
    assert_eq!(
        reg_json["result"]["structuredContent"]["agent"]["metadata"]["model"],
        "gemini-4-neon-high"
    );
    assert_eq!(
        reg_json["result"]["structuredContent"]["agent"]["metadata"]["effort"],
        "high"
    );

    let ready_resp = mcp_http_post(
        addr,
        &json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "task_list_ready",
                "arguments": {
                    "workspace_id": ws_id
                }
            }
        }),
        Some(&session_id),
    )
    .await;
    assert_eq!(ready_resp.status, 200);
    let ready_json = parse_mcp_json_response(&ready_resp);
    let ready_tasks = ready_json["result"]["structuredContent"]["tasks"]
        .as_array()
        .unwrap();
    assert_eq!(ready_tasks.len(), 1);
    assert_eq!(ready_tasks[0]["id"], task_id);

    // 6. Verify lokiro_mcp::run_stdio_proxy_io against the real /mcp Axum endpoint
    let proxy_input = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":10,\"method\":\"initialize\",\"params\":{{\"protocolVersion\":\"2025-03-26\",\"capabilities\":{{}},\"clientInfo\":{{\"name\":\"stdio-proxy-test\",\"version\":\"0.1.0\"}}}}}}\n\
         {{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}}\n\
         {{\"jsonrpc\":\"2.0\",\"id\":11,\"method\":\"tools/call\",\"params\":{{\"name\":\"task_list_ready\",\"arguments\":{{\"workspace_id\":\"{ws_id}\"}}}}}}\n"
    );
    let mut proxy_out = Vec::new();
    run_stdio_proxy_io(&format!("http://{addr}"), proxy_input.as_bytes(), &mut proxy_out)
        .await
        .expect("run_stdio_proxy_io against live /mcp");
    let out_text = String::from_utf8(proxy_out).unwrap();
    let out_lines: Vec<Value> = out_text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(out_lines.len(), 2, "expected init + tools/call responses: {out_text}");
    assert_eq!(out_lines[0]["id"], 10);
    assert_eq!(out_lines[1]["id"], 11);
    assert_eq!(
        out_lines[1]["result"]["structuredContent"]["tasks"][0]["id"],
        task_id
    );

    // 7. ConnectorProfile CRUD, provider_presets, and model/effort connector init
    let status_res = http_request(
        addr,
        "GET",
        &format!("/api/v1/workspaces/{ws_id}/connectors/status"),
        None,
    )
    .await;
    assert_eq!(status_res.status, 200);
    let presets = status_res.json()["provider_presets"].as_array().unwrap().clone();
    assert!(presets.iter().any(|p| p["provider"] == "antigravity"));
    assert!(presets.iter().any(|p| p["provider"] == "codex"));

    let prof_create = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/connectors/profiles"),
        Some(json!({
            "name": "Codex Sol High",
            "provider": "codex",
            "transport": "mcp_streamable_http",
            "model": "codex/gpt-6.2-sol",
            "effort": "high",
            "roles": ["reviewer"],
            "mcp_server_name": "lokiro-codex"
        })),
    )
    .await;
    assert_eq!(prof_create.status, 201, "{}", prof_create.text());
    let prof_id = prof_create.json()["id"].as_str().unwrap().to_string();
    assert_eq!(prof_create.json()["model"], "codex/gpt-6.2-sol");
    assert_eq!(prof_create.json()["effort"], "high");

    let prof_patch = http_request(
        addr,
        "PATCH",
        &format!("/api/v1/connectors/profiles/{prof_id}"),
        Some(json!({
            "effort": "xhigh",
            "model": "o3"
        })),
    )
    .await;
    assert_eq!(prof_patch.status, 200, "{}", prof_patch.text());
    assert_eq!(prof_patch.json()["effort"], "xhigh");
    assert_eq!(prof_patch.json()["model"], "o3");

    let init_custom = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/connectors/init"),
        Some(json!({
            "mcp_server_name": "lokiro-codex",
            "provider": "codex",
            "transport": "mcp_streamable_http",
            "model": "codex/gpt-6.2-sol",
            "effort": "high",
            "roles": ["reviewer"],
            "write": false
        })),
    )
    .await;
    assert_eq!(init_custom.status, 200, "{}", init_custom.text());
    assert!(
        init_custom.json()["codex_launch_command"]
            .as_str()
            .unwrap()
            .contains("model_reasoning_effort=\"high\"")
    );
    assert!(
        init_custom.json()["agent_bootstrap_prompt"]
            .as_str()
            .unwrap()
            .contains("codex/gpt-6.2-sol")
    );

    let prof_del = http_request(
        addr,
        "DELETE",
        &format!("/api/v1/connectors/profiles/{prof_id}"),
        None,
    )
    .await;
    assert_eq!(prof_del.status, 204);
}

#[tokio::test]
async fn e2e_wave0_to_two_wave1_antigravity_live_dispatch() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    // Mock Antigravity official Connect HTTP+JSON ConversationService
    let ls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ls_addr = ls_listener.local_addr().unwrap();
    let create_count = Arc::new(AtomicUsize::new(0));
    let create_count_srv = Arc::clone(&create_count);

    let conv_summaries: Arc<std::sync::Mutex<std::collections::HashMap<String, String>>> =
        Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));

    let ls_server = tokio::spawn(async move {
        let mut seq = 0usize;
        loop {
            let Ok((mut sock, _)) = ls_listener.accept().await else {
                break;
            };
            let create_ref = Arc::clone(&create_count_srv);
            let summaries_ref = Arc::clone(&conv_summaries);
            seq += 1;
            let local_seq = seq;
            tokio::spawn(async move {
                let mut buf = vec![0u8; 32768];
                let Ok(n) = sock.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let req_text = String::from_utf8_lossy(&buf[..n]).to_string();
                let resp_body = if req_text.contains("CreateConversation") {
                    let idx = create_ref.fetch_add(1, Ordering::SeqCst) + 1;
                    let cid = format!("conv-{idx}");
                    let summary = if req_text.contains("Top-Down planning")
                        && req_text.contains("Existing children: 0 / 3")
                    {
                        format!(
                            r#"{{"subtasks":[{{"title":"Leaf {idx}-A","description":"Bottom leaf {idx}-A","write_scope":["crates/leaf_{idx}_a/**"]}},{{"title":"Leaf {idx}-B","description":"Bottom leaf {idx}-B","write_scope":["crates/leaf_{idx}_b/**"]}}]}}"#
                        )
                    } else if req_text.contains("Top-Down planning") {
                        r#"{"subtasks":[]}"#.to_string()
                    } else {
                        "Completed via official Antigravity ConversationService".to_string()
                    };
                    summaries_ref.lock().unwrap().insert(cid.clone(), summary);
                    json!({
                        "conversation": {
                            "id": cid,
                            "state": {
                                "runState": "RUN_STATE_RUNNING",
                                "summary": ""
                            }
                        }
                    })
                } else {
                    let body_part = req_text.split("\r\n\r\n").nth(1).unwrap_or("");
                    let cid = serde_json::from_str::<Value>(body_part)
                        .ok()
                        .and_then(|v| {
                            v.get("conversationId")
                                .and_then(Value::as_str)
                                .map(ToString::to_string)
                        })
                        .unwrap_or_else(|| format!("conv-{local_seq}"));
                    let summary = summaries_ref
                        .lock()
                        .unwrap()
                        .get(&cid)
                        .cloned()
                        .unwrap_or_else(|| {
                            "Completed via official Antigravity ConversationService".to_string()
                        });
                    json!({
                        "conversation": {
                            "id": cid,
                            "state": {
                                "runState": "RUN_STATE_IDLE",
                                "summary": summary
                            }
                        }
                    })
                };
                let body_str = serde_json::to_string(&resp_body).unwrap();
                let http_resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_str.len(),
                    body_str
                );
                let _ = sock.write_all(http_resp.as_bytes()).await;
            });
        }
    });

    let temp_ws = TempDirGuard::new("lokiro-e2e-agy-live");
    let db_path = temp_ws.path.join("test.db");
    let srv = spawn_test_server(&db_path, None).await;
    let addr = srv.addr;
    *srv.state.antigravity_conversation_override.write().await = Some(
        lokiro_runtime::AntigravityConversationAdapter::with_endpoint(
            format!("http://{ls_addr}"),
            "test-csrf",
            Some("proj-e2e".to_string()),
        )
        .with_poll_interval(Duration::from_millis(15)),
    );

    let ws_res = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "agy-live-ws",
            "root_path": temp_ws.path.to_string_lossy(),
            "default_isolation": "shared_lock"
        })),
    )
    .await;
    assert_eq!(ws_res.status, 201);
    let ws_id = ws_res.json()["id"].as_str().unwrap().to_string();

    // Create Wave 0 root task -> Wave 1 Task A & Wave 1 Task B (disjoint write scopes)
    let mut task_ids = Vec::new();
    for (title, scope) in [
        ("Main Wave 0 Task", "crates/core/**"),
        ("Wave 1 Branch A", "crates/a/**"),
        ("Wave 1 Branch B", "crates/b/**"),
    ] {
        let t = http_request(
            addr,
            "POST",
            &format!("/api/v1/workspaces/{ws_id}/tasks"),
            Some(json!({
                "title": title,
                "description": format!("Execute {title}"),
                "status": "ready",
                "isolation_mode": "shared_lock",
                "preferred_provider": "antigravity",
                "write_scope": [scope],
                "metadata": { "model": "pro", "effort": "high" }
            })),
        )
        .await;
        assert_eq!(t.status, 201);
        task_ids.push(t.json()["id"].as_str().unwrap().to_string());
    }
    let (t0, t1a, t1b) = (&task_ids[0], &task_ids[1], &task_ids[2]);

    for down in [t1a, t1b] {
        let e = http_request(
            addr,
            "POST",
            &format!("/api/v1/workspaces/{ws_id}/edges"),
            Some(json!({
                "from_task_id": t0,
                "to_task_id": down,
                "kind": "hard_dependency"
            })),
        )
        .await;
        assert_eq!(e.status, 201);
    }

    // Start run from top-level task with dispatch_live_agents = true
    // Stage 1: visits t0 (2 existing human children -> returns subtasks: []), expands t1a (2 leaves) & t1b (2 leaves)
    // Stage 2: executes Bottom-Up: Wave 0 (4 leaves -> human confirm) -> Wave 1 (t1a || t1b) -> Wave 2 (t0)
    let start = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [t0],
            "include_pinned_context": true,
            "dispatch_live_agents": true
        })),
    )
    .await;
    assert_eq!(start.status, 201, "{}", start.text());
    let run_id = start.json()["run"]["id"].as_str().unwrap().to_string();

    // Wait for 4 Stage-1 Agent leaf cases to finish execution and pause at human confirmation
    let deadline_w0 = Instant::now() + Duration::from_secs(15);
    loop {
        let detail = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
            .await
            .json();
        let steps = detail["steps"].as_array().unwrap();
        let w0_in_review = steps
            .iter()
            .filter(|s| s["wave_index"] == 0 && s["status"] == "in_review")
            .count();
        if steps.len() == 7 && w0_in_review == 4 {
            break;
        }
        assert!(
            Instant::now() < deadline_w0,
            "timed out waiting for 4 Wave 0 live leaves in_review: {detail}"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let pending_approvals = http_request(
        addr,
        "GET",
        &format!("/api/v1/approvals?workspace_id={ws_id}&status=pending"),
        None,
    )
    .await
    .json();
    let pending_arr = pending_approvals.as_array().unwrap();
    assert_eq!(pending_arr.len(), 4, "expected 4 pending leaf confirmations: {pending_approvals}");
    for appr in pending_arr {
        let aid = appr["id"].as_str().unwrap();
        let res = http_request(
            addr,
            "POST",
            &format!("/api/v1/approvals/{aid}/resolve"),
            Some(json!({
                "decision": "approved",
                "decided_by": "human_director",
                "decision_note": "Live Antigravity leaf verified"
            })),
        )
        .await;
        assert_eq!(res.status, 200, "{}", res.text());
    }

    // Wait for Bottom-Up Wave 1 (t1a || t1b) and Wave 2 (t0) to complete
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let detail = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
            .await
            .json();
        if detail["run"]["status"] == "completed" {
            let steps = detail["steps"].as_array().unwrap();
            assert_eq!(steps.len(), 7);
            assert!(steps.iter().all(|s| s["status"] == "done"));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for live Antigravity run completion: {detail}"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    // Stage 1: 3 Top-Down conversations (t0, t1a, t1b)
    // Stage 2: 2 shared Wave-0 sibling conversations (t1a leaves + t1b leaves) + 2 Wave-1 (t1a, t1b) + 1 Wave-2 (t0) = 8
    assert_eq!(create_count.load(Ordering::SeqCst), 8);

    // Verify Wave 0 sibling leaves under t1a & t1b shared one conversation per parent
    let timeline = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}/timeline"), None)
        .await
        .json();
    let events = timeline.as_array().unwrap();
    let mut convs_by_parent: std::collections::HashMap<String, std::collections::BTreeSet<String>> =
        std::collections::HashMap::new();
    let mut shared_tasks = std::collections::BTreeSet::new();
    for ev in events {
        if ev["event_type"] == "task.conversation_state"
            && ev["payload"]["phase"] == "executing"
            && ev["payload"]["shared_conversation"] == true
        {
            if let (Some(pid), Some(cid), Some(tid)) = (
                ev["payload"]["shared_parent_task_id"].as_str(),
                ev["payload"]["conversation_id"].as_str(),
                ev["task_id"].as_str(),
            ) {
                convs_by_parent
                    .entry(pid.to_string())
                    .or_default()
                    .insert(cid.to_string());
                shared_tasks.insert(tid.to_string());
            }
        }
    }
    assert_eq!(
        shared_tasks.len(),
        4,
        "expected all 4 Wave 0 leaves in shared sibling conversations: {timeline}"
    );
    assert_eq!(convs_by_parent.get(t1a).map(|s| s.len()), Some(1));
    assert_eq!(convs_by_parent.get(t1b).map(|s| s.len()), Some(1));
    assert_ne!(
        convs_by_parent.get(t1a),
        convs_by_parent.get(t1b),
        "different parents should still use separate shared conversations"
    );
    // .agents/mcp_config.json was automatically written for the workspace
    assert!(temp_ws.path.join(".agents").join("mcp_config.json").exists());

    ls_server.abort();
}

#[tokio::test]
async fn e2e_top_down_agent_subtasks_bottom_up_human_confirm() {
    let temp_ws = TempDirGuard::new("lokiro-e2e-bu");
    let db_path = temp_ws.path.join("test.db");
    let srv = spawn_test_server(&db_path, None).await;
    let addr = srv.addr;

    let ws_res = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "Bottom-Up Workspace",
            "root_path": temp_ws.path.to_string_lossy(),
            "default_isolation": "shared_lock"
        })),
    )
    .await;
    assert_eq!(ws_res.status, 201);
    let ws_id = ws_res.json()["id"].as_str().unwrap().to_string();

    // 1. Human creates two root optimization tasks
    let root_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Root Latency Optimization",
            "description": "Top-level goal planned by human",
            "status": "ready",
            "isolation_mode": "shared_lock",
            "approval_policy": "none",
            "write_scope": ["src/root.rs"]
        })),
    )
    .await;
    assert_eq!(root_res.status, 201);
    assert_eq!(root_res.json()["created_by_type"], "human");
    let root_id = root_res.json()["id"].as_str().unwrap().to_string();

    let other_human_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Decompose Target",
            "description": "Human root for AI mock decompose check",
            "status": "ready"
        })),
    )
    .await;
    assert_eq!(other_human_res.status, 201);
    let other_human_id = other_human_res.json()["id"].as_str().unwrap().to_string();

    // Verify AI Top-Down mock decompose creates 2 child cases
    let decomp_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{other_human_id}/decompose"),
        Some(json!({
            "max_subtasks": 2,
            "use_mock": true,
            "hint": "Split into latency and memory cases"
        })),
    )
    .await;
    assert_eq!(decomp_res.status, 200, "{}", decomp_res.text());
    assert_eq!(decomp_res.json()["created_tasks"].as_array().unwrap().len(), 2);
    assert_eq!(decomp_res.json()["remaining_child_slots"], 1);

    // 2. Agent creates 3 leaf cases under `root_id`; 4th and nested agent-under-agent return 403
    let mut leaf_ids = Vec::new();
    for i in 1..=3 {
        let sub_res = http_request(
            addr,
            "POST",
            &format!("/api/v1/tasks/{root_id}/subtasks"),
            Some(json!({
                "title": format!("Leaf Case {i}"),
                "description": format!("Optimize case {i}"),
                "created_by_type": "agent",
                "created_by_id": "planner-agent-1",
                "isolation_mode": "shared_lock",
                "approval_policy": "none",
                "write_scope": [format!("src/case_{i}.rs")]
            })),
        )
        .await;
        assert_eq!(sub_res.status, 201, "{}", sub_res.text());
        assert_eq!(sub_res.json()["task"]["created_by_type"], "agent");
        assert_eq!(sub_res.json()["remaining_child_slots"], 3 - i);
        leaf_ids.push(sub_res.json()["task"]["id"].as_str().unwrap().to_string());
    }

    let sub_4th = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{root_id}/subtasks"),
        Some(json!({
            "title": "Leaf Case 4",
            "created_by_type": "agent",
            "created_by_id": "planner-agent-1"
        })),
    )
    .await;
    assert_eq!(sub_4th.status, 403);
    assert_eq!(sub_4th.json()["code"], "POLICY_VIOLATION");

    let sub_nested = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{}/subtasks", leaf_ids[0]),
        Some(json!({
            "title": "Grandchild Case",
            "created_by_type": "agent",
            "created_by_id": "planner-agent-1"
        })),
    )
    .await;
    assert_eq!(sub_nested.status, 403);
    assert_eq!(sub_nested.json()["code"], "POLICY_VIOLATION");

    // 3. Compile & Start unified run (Top-Down -> Bottom-Up -> Leaf Human Confirm)
    let start_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [root_id],
            "include_pinned_context": true,
            "dispatch_mock_agents": true
        })),
    )
    .await;
    assert_eq!(start_res.status, 201, "{}", start_res.text());
    let run_id = start_res.json()["run"]["id"].as_str().unwrap().to_string();
    let waves = start_res.json()["run"]["compiled_plan"]["waves"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(waves.len(), 2);
    assert_eq!(waves[0]["lanes"].as_array().unwrap().len(), 3);
    assert_eq!(waves[1]["lanes"][0]["task_id"], root_id);

    // 4. Wait for Wave 0 leaves to reach `in_review` while Wave 1 root remains `blocked`
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let detail = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
            .await
            .json();
        let steps = detail["steps"].as_array().unwrap();
        let w0_in_review = steps
            .iter()
            .filter(|s| s["wave_index"] == 0 && s["status"] == "in_review")
            .count();
        if w0_in_review == 3 {
            let root_step = steps.iter().find(|s| s["task_id"] == root_id).unwrap();
            assert_eq!(root_step["status"], "blocked");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for Wave 0 leaves in_review: {detail}"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    // 5. Verify 3 pending human confirmation approvals and approve all 3
    let approvals = http_request(
        addr,
        "GET",
        &format!("/api/v1/workspaces/{ws_id}/approvals?status=pending"),
        None,
    )
    .await
    .json();
    let pending_arr = approvals.as_array().unwrap();
    assert_eq!(pending_arr.len(), 3, "expected 3 pending leaf confirmations");
    for appr in pending_arr {
        assert_eq!(appr["kind"], "task_completion");
        let aid = appr["id"].as_str().unwrap();
        let resolve = http_request(
            addr,
            "POST",
            &format!("/api/v1/approvals/{aid}/resolve"),
            Some(json!({
                "approve": true,
                "decided_by": "human_director",
                "decision_note": "Leaf case verified by human"
            })),
        )
        .await;
        assert_eq!(resolve.status, 200, "{}", resolve.text());
    }

    // 6. Wait for Wave 1 root to automatically unlock, run, and complete the workflow
    let deadline2 = Instant::now() + Duration::from_secs(10);
    loop {
        let detail = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
            .await
            .json();
        if detail["run"]["status"] == "completed" {
            let steps = detail["steps"].as_array().unwrap();
            assert_eq!(steps.len(), 4);
            assert!(steps.iter().all(|s| s["status"] == "done"));
            break;
        }
        assert!(
            Instant::now() < deadline2,
            "timed out waiting for Bottom-Up Wave 1 completion: {detail}"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    // 7. Create a fresh unexpanded Human task (0 children) and start run directly:
    // verify Stage 1 automatically decomposes it into 2 Agent leaves and runs Stage 2 Bottom-Up.
    let auto_root = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Auto-Decomposed Root Goal",
            "description": "Starts with 0 children and auto-decomposes on launch",
            "status": "ready",
            "isolation_mode": "read_only"
        })),
    )
    .await
    .json();
    let auto_root_id = auto_root["id"].as_str().unwrap().to_string();

    let auto_start = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [auto_root_id],
            "include_pinned_context": true,
            "dispatch_mock_agents": true
        })),
    )
    .await;
    assert_eq!(auto_start.status, 201, "{}", auto_start.text());
    let auto_run_id = auto_start.json()["run"]["id"].as_str().unwrap().to_string();

    let deadline_auto = Instant::now() + Duration::from_secs(10);
    loop {
        let detail = http_request(addr, "GET", &format!("/api/v1/runs/{auto_run_id}"), None)
            .await
            .json();
        let steps = detail["steps"].as_array().unwrap();
        if steps.len() == 3
            && steps
                .iter()
                .filter(|s| s["wave_index"] == 0 && s["status"] == "in_review")
                .count()
                == 2
        {
            let root_step = steps.iter().find(|s| s["task_id"] == auto_root_id).unwrap();
            assert_eq!(root_step["status"], "blocked");
            break;
        }
        assert!(
            Instant::now() < deadline_auto,
            "timed out waiting for auto-decomposed Wave 0 leaves: {detail}"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let auto_approvals = http_request(
        addr,
        "GET",
        &format!("/api/v1/workspaces/{ws_id}/approvals?status=pending"),
        None,
    )
    .await
    .json();
    for appr in auto_approvals.as_array().unwrap() {
        let aid = appr["id"].as_str().unwrap();
        let resolve = http_request(
            addr,
            "POST",
            &format!("/api/v1/approvals/{aid}/resolve"),
            Some(json!({
                "approve": true,
                "decided_by": "human_director",
                "decision_note": "Auto-decomposed leaf verified"
            })),
        )
        .await;
        assert_eq!(resolve.status, 200, "{}", resolve.text());
    }

    let deadline_auto2 = Instant::now() + Duration::from_secs(10);
    loop {
        let detail = http_request(addr, "GET", &format!("/api/v1/runs/{auto_run_id}"), None)
            .await
            .json();
        if detail["run"]["status"] == "completed" {
            let steps = detail["steps"].as_array().unwrap();
            assert_eq!(steps.len(), 3);
            assert!(steps.iter().all(|s| s["status"] == "done"));
            break;
        }
        assert!(
            Instant::now() < deadline_auto2,
            "timed out waiting for auto-decomposed run completion: {detail}"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

fn extract_backtick_after(text: &str, marker: &str) -> Option<String> {
    let idx = text.find(marker)?;
    let rest = &text[idx + marker.len()..];
    let end = rest.find('`')?;
    Some(rest[..end].to_string())
}

#[tokio::test]
async fn e2e_live_step_self_handoff_merges_worktree_and_preserves_fail_or_release() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let repo_guard = TempDirGuard::new("lokiro-e2e-live-exit");
    let repo_dir = repo_guard.path.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let db_path = repo_guard.path.join("test.db");
    init_git_repo(&repo_dir);

    let ls_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ls_addr = ls_listener.local_addr().unwrap();

    let srv = spawn_test_server(&db_path, None).await;
    let addr = srv.addr;
    *srv.state.antigravity_conversation_override.write().await = Some(
        lokiro_runtime::AntigravityConversationAdapter::with_endpoint(
            format!("http://{ls_addr}"),
            "test-csrf",
            Some("proj-exit".to_string()),
        )
        .with_poll_interval(Duration::from_millis(15)),
    );

    let ws_res = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "live-exit-ws",
            "root_path": repo_dir.to_string_lossy(),
            "default_isolation": "git_worktree"
        })),
    )
    .await;
    assert_eq!(ws_res.status, 201);
    let ws_id = ws_res.json()["id"].as_str().unwrap().to_string();

    // Helper: create a Human parent (non-leaf thanks to an already-Done child agent leaf)
    let make_non_leaf = |title: String, iso: &'static str| {
        let ws_id = ws_id.clone();
        async move {
            let parent = http_request(
                addr,
                "POST",
                &format!("/api/v1/workspaces/{ws_id}/tasks"),
                Some(json!({
                    "title": title,
                    "description": "Live step exit behavior test",
                    "status": "ready",
                    "isolation_mode": iso,
                    "approval_policy": "none",
                    "preferred_provider": "antigravity"
                })),
            )
            .await
            .json();
            let pid = parent["id"].as_str().unwrap().to_string();

            let child = http_request(
                addr,
                "POST",
                &format!("/api/v1/tasks/{pid}/subtasks"),
                Some(json!({
                    "title": format!("{title} Pre-Done Leaf"),
                    "created_by_type": "agent",
                    "created_by_id": "test-planner",
                    "isolation_mode": "read_only"
                })),
            )
            .await
            .json();
            let cid = child["task"]["id"].as_str().unwrap().to_string();

            let patch = http_request(
                addr,
                "PATCH",
                &format!("/api/v1/tasks/{cid}"),
                Some(json!({ "status": "done", "expected_version": 1 })),
            )
            .await;
            assert_eq!(patch.status, 200, "{}", patch.text());
            pid
        }
    };

    let self_handoff_id = make_non_leaf("Self Handoff Parent".to_string(), "git_worktree").await;
    let self_fail_id = make_non_leaf("Self Fail Parent".to_string(), "git_worktree").await;
    let self_release_id = make_non_leaf("Self Release Parent".to_string(), "git_worktree").await;

    let srv_store = srv.state.store.clone();
    let ws_srv = ws_id.clone();
    let sh_id = self_handoff_id.clone();
    let sf_id = self_fail_id.clone();
    let sr_id = self_release_id.clone();
    let ls_seq = Arc::new(AtomicUsize::new(0));
    let conv_idle_hits = Arc::new(AtomicUsize::new(0));
    let conv_idle_hits_srv = Arc::clone(&conv_idle_hits);

    let ls_server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = ls_listener.accept().await else {
                break;
            };
            let store = srv_store.clone();
            let ws_id = ws_srv.clone();
            let sh_id = sh_id.clone();
            let sf_id = sf_id.clone();
            let sr_id = sr_id.clone();
            let seq_ref = Arc::clone(&ls_seq);
            let idle_ref = Arc::clone(&conv_idle_hits_srv);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 65536];
                let Ok(n) = sock.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let req_text = String::from_utf8_lossy(&buf[..n]).to_string();
                let resp_body = if req_text.contains("CreateConversation") {
                    let body_raw = req_text.split("\r\n\r\n").nth(1).unwrap_or("");
                    let body_json: Value = serde_json::from_str(body_raw).unwrap_or(Value::Null);
                    let prompt_text = body_json["prompt"][0]["text"]
                        .as_str()
                        .unwrap_or(&req_text);
                    let run_id = extract_backtick_after(prompt_text, "(Run `").unwrap_or_default();
                    let agent_id =
                        extract_backtick_after(prompt_text, ", Agent `").unwrap_or_default();
                    let workdir =
                        extract_backtick_after(prompt_text, "Working directory: `").unwrap_or_default();

                    if prompt_text.contains(&sh_id) {
                        let out_file = std::path::Path::new(&workdir).join("src/self_handoff.rs");
                        if let Some(p) = out_file.parent() {
                            let _ = tokio::fs::create_dir_all(p).await;
                        }
                        tokio::fs::write(&out_file, "pub fn from_mcp_handoff() -> bool { true }\n")
                            .await
                            .unwrap();
                        store
                            .submit_task_handoff(
                                &ws_id,
                                Some(&run_id),
                                &sh_id,
                                &agent_id,
                                "Self submitted via MCP",
                                Some("src/self_handoff.rs created"),
                                false,
                            )
                            .await
                            .unwrap();
                    } else if prompt_text.contains(&sf_id) {
                        store
                            .release_or_fail_task(
                                &ws_id,
                                Some(&run_id),
                                &sf_id,
                                &agent_id,
                                true,
                                "Explicit fail via MCP",
                            )
                            .await
                            .unwrap();
                    } else if prompt_text.contains(&sr_id) {
                        store
                            .release_or_fail_task(
                                &ws_id,
                                Some(&run_id),
                                &sr_id,
                                &agent_id,
                                false,
                                "Explicit release via MCP",
                            )
                            .await
                            .unwrap();
                    }

                    let idx = seq_ref.fetch_add(1, Ordering::SeqCst) + 1;
                    json!({
                        "conversation": {
                            "id": format!("conv-exit-{idx}"),
                            "state": { "runState": "RUN_STATE_RUNNING", "summary": "" }
                        }
                    })
                } else {
                    idle_ref.fetch_add(1, Ordering::SeqCst);
                    json!({
                        "conversation": {
                            "id": "conv-exit-poll",
                            "state": {
                                "runState": "RUN_STATE_IDLE",
                                "summary": "Conversation finished"
                            }
                        }
                    })
                };

                let body_str = serde_json::to_string(&resp_body).unwrap();
                let http_resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_str.len(),
                    body_str
                );
                let _ = sock.write_all(http_resp.as_bytes()).await;
            });
        }
    });

    // Case A: Agent self-submits handoff -> Done; orchestrator must commit & merge worktree to repo_dir
    let run_a = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [self_handoff_id],
            "dispatch_live_agents": true
        })),
    )
    .await;
    assert_eq!(run_a.status, 201, "{}", run_a.text());
    let run_a_id = run_a.json()["run"]["id"].as_str().unwrap().to_string();

    let deadline_a = Instant::now() + WORKTREE_TEST_TIMEOUT;
    loop {
        let d = http_request(addr, "GET", &format!("/api/v1/runs/{run_a_id}"), None)
            .await
            .json();
        if d["run"]["status"] == "completed" && repo_dir.join("src/self_handoff.rs").is_file() {
            break;
        }
        assert!(
            Instant::now() < deadline_a,
            "timed out waiting for self-handoff worktree merge: {d}"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    // Case B: Agent self-fails via MCP -> execute_live_step must NOT overwrite status to Done
    let hits_before_b = conv_idle_hits.load(Ordering::SeqCst);
    let run_b = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [self_fail_id],
            "dispatch_live_agents": true
        })),
    )
    .await;
    assert_eq!(run_b.status, 201, "{}", run_b.text());

    let deadline_b = Instant::now() + WORKTREE_TEST_TIMEOUT;
    while conv_idle_hits.load(Ordering::SeqCst) == hits_before_b {
        assert!(Instant::now() < deadline_b, "timed out waiting for Case B poll");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    tokio::time::sleep(Duration::from_millis(250)).await;
    let task_b = http_request(addr, "GET", &format!("/api/v1/tasks/{self_fail_id}"), None)
        .await
        .json();
    assert_eq!(
        task_b["status"], "failed",
        "failed task must stay failed after execute_live_step exits: {task_b}"
    );

    // Case C: Agent releases back to Ready via MCP -> execute_live_step must NOT overwrite to Done
    let hits_before_c = conv_idle_hits.load(Ordering::SeqCst);
    let run_c = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [self_release_id],
            "dispatch_live_agents": true
        })),
    )
    .await;
    assert_eq!(run_c.status, 201, "{}", run_c.text());

    let deadline_c = Instant::now() + WORKTREE_TEST_TIMEOUT;
    while conv_idle_hits.load(Ordering::SeqCst) == hits_before_c {
        assert!(Instant::now() < deadline_c, "timed out waiting for Case C poll");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    tokio::time::sleep(Duration::from_millis(250)).await;
    let task_c = http_request(addr, "GET", &format!("/api/v1/tasks/{self_release_id}"), None)
        .await
        .json();
    assert_eq!(
        task_c["status"], "ready",
        "released task must remain ready after execute_live_step exits: {task_c}"
    );

    ls_server.abort();
}

#[tokio::test]
async fn e2e_compile_dirty_repo_warning_and_reset_done_tasks_rerun() {
    let tmp = TempDirGuard::new("lokiro-e2e-dirty-reset");
    let repo_dir = tmp.path.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_git_repo(&repo_dir);

    let db_path = tmp.path.join("lokiro.db");
    let srv = spawn_test_server(&db_path, None).await;
    let addr = srv.addr;

    let ws_res = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "dirty-reset-ws",
            "root_path": repo_dir.to_string_lossy(),
            "default_isolation": "git_worktree"
        })),
    )
    .await;
    assert_eq!(ws_res.status, 201);
    let ws_id = ws_res.json()["id"].as_str().unwrap().to_string();

    // Parent task + 2 already-done child tasks (simulating post-mock-run state)
    let parent = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "优化 lokiro 仓库",
            "status": "ready",
            "isolation_mode": "git_worktree",
            "approval_policy": "none"
        })),
    )
    .await
    .json();
    let parent_id = parent["id"].as_str().unwrap().to_string();

    let child1 = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{parent_id}/subtasks"),
        Some(json!({
            "title": "树状图分支拆解",
            "isolation_mode": "git_worktree"
        })),
    )
    .await
    .json();
    let child1_id = child1["task"]["id"].as_str().unwrap().to_string();

    let child2 = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{parent_id}/subtasks"),
        Some(json!({
            "title": "加入对中文的支持",
            "isolation_mode": "git_worktree"
        })),
    )
    .await
    .json();
    let child2_id = child2["task"]["id"].as_str().unwrap().to_string();

    // Mark both children as Done (as if a prior mock run completed them)
    for cid in [&child1_id, &child2_id] {
        let p = http_request(
            addr,
            "PATCH",
            &format!("/api/v1/tasks/{cid}"),
            Some(json!({ "status": "done" })),
        )
        .await;
        assert_eq!(p.status, 200);
    }

    // Dirty the git working tree and verify compile surfaces DIRTY_WORKSPACE_REPO warning
    std::fs::write(repo_dir.join("README.md"), "# Uncommitted edit\n").unwrap();
    let compile_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/compile"),
        Some(json!({
            "entry_task_ids": [parent_id],
            "include_pinned_context": true
        })),
    )
    .await;
    assert_eq!(compile_res.status, 200, "{}", compile_res.text());
    let plan = compile_res.json();
    let diags = plan["diagnostics"].as_array().unwrap();
    assert!(
        diags.iter().any(|d| d["code"] == "DIRTY_WORKSPACE_REPO"),
        "expected DIRTY_WORKSPACE_REPO warning, got: {plan}"
    );
    assert!(
        diags.iter().any(|d| d["code"] == "DONE_TASK_SATISFIED"),
        "expected DONE_TASK_SATISFIED before reset, got: {plan}"
    );

    // Start a run with reset_done_tasks = true -> Wave 0 children must be Ready (not skipped as Done!)
    let run_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [parent_id],
            "reset_done_tasks": true,
            "dispatch_mock_agents": false,
            "dispatch_live_agents": false
        })),
    )
    .await;
    assert_eq!(run_res.status, 201, "{}", run_res.text());
    let detail = run_res.json();
    assert_eq!(detail["run"]["current_wave"], 0);
    let steps = detail["steps"].as_array().unwrap();
    let c1_step = steps.iter().find(|s| s["task_id"] == child1_id).unwrap();
    let c2_step = steps.iter().find(|s| s["task_id"] == child2_id).unwrap();
    let p_step = steps.iter().find(|s| s["task_id"] == parent_id).unwrap();
    assert_eq!(c1_step["status"], "ready");
    assert_eq!(c2_step["status"], "ready");
    assert_eq!(p_step["status"], "blocked");
}

#[tokio::test]
async fn e2e_antigravity_orchestrator_model_override_and_cross_task_context_passing() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let temp_ws = TempDirGuard::new("lokiro-e2e-agy-override");
    let db_path = temp_ws.path.join("test.db");
    let srv = spawn_test_server(&db_path, None).await;
    let addr = srv.addr;

    let ws_res = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "agy-override-ctx-ws",
            "root_path": temp_ws.path.to_string_lossy(),
            "default_isolation": "shared_lock"
        })),
    )
    .await;
    assert_eq!(ws_res.status, 201, "{}", ws_res.text());
    let ws_id = ws_res.json()["id"].as_str().unwrap().to_string();

    let doc_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/context/docs"),
        Some(json!({
            "slug": "shared-contract",
            "title": "Shared Architecture Contract",
            "content": "Contract Baseline v1",
            "pinned": true,
            "tags": ["contract"]
        })),
    )
    .await;
    assert_eq!(doc_res.status, 201, "{}", doc_res.text());
    let doc_id = doc_res.json()["id"].as_str().unwrap().to_string();

    // Human root task without task-level preferred_provider so run default_provider/model/effort applies.
    let root_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Root Rollup Task",
            "description": "Integrate Wave 0 leaf outputs",
            "status": "ready",
            "isolation_mode": "shared_lock",
            "write_scope": ["crates/app/**"],
            "discovery_policy": {
                "mode": "workspace_wide",
                "allowed_peer_ids": [],
                "allowed_channels": ["global"],
                "max_messages_per_run": 30,
                "allow_direct_peer_messaging": true
            }
        })),
    )
    .await;
    assert_eq!(root_res.status, 201, "{}", root_res.text());
    let root_id = root_res.json()["id"].as_str().unwrap().to_string();

    let leaf1_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{root_id}/subtasks"),
        Some(json!({
            "title": "Leaf 1 Storage",
            "description": "Implement WAL module",
            "created_by_type": "agent",
            "created_by_id": "planner-init",
            "isolation_mode": "shared_lock",
            "approval_policy": "on_complete",
            "write_scope": ["crates/storage/**"],
            "edge_kind": "artifact_handoff"
        })),
    )
    .await;
    assert_eq!(leaf1_res.status, 201, "{}", leaf1_res.text());
    let leaf1_id = leaf1_res.json()["task"]["id"].as_str().unwrap().to_string();

    let leaf2_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{root_id}/subtasks"),
        Some(json!({
            "title": "Leaf 2 API",
            "description": "Implement API endpoints",
            "created_by_type": "agent",
            "created_by_id": "planner-init",
            "isolation_mode": "shared_lock",
            "approval_policy": "on_complete",
            "write_scope": ["crates/api/**"],
            "edge_kind": "hard_dependency"
        })),
    )
    .await;
    assert_eq!(leaf2_res.status, 201, "{}", leaf2_res.text());
    let leaf2_id = leaf2_res.json()["task"]["id"].as_str().unwrap().to_string();

    // Start mock ConversationService recording every CreateConversation payload
    let ls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ls_addr = ls_listener.local_addr().unwrap();
    let seq = Arc::new(AtomicUsize::new(0));
    let recorded_creates: Arc<std::sync::Mutex<Vec<Value>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let conv_summaries: Arc<std::sync::Mutex<std::collections::HashMap<String, String>>> =
        Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));

    let store_srv = srv.state.store.clone();
    let ws_srv = ws_id.clone();
    let doc_srv = doc_id.clone();
    let l1_srv = leaf1_id.clone();
    let l2_srv = leaf2_id.clone();
    let root_srv = root_id.clone();
    let seq_srv = Arc::clone(&seq);
    let rec_srv = Arc::clone(&recorded_creates);
    let sum_srv = Arc::clone(&conv_summaries);

    let ls_server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = ls_listener.accept().await else {
                break;
            };
            let store = store_srv.clone();
            let ws = ws_srv.clone();
            let doc_id = doc_srv.clone();
            let l1 = l1_srv.clone();
            let l2 = l2_srv.clone();
            let root = root_srv.clone();
            let seq_ref = Arc::clone(&seq_srv);
            let rec_ref = Arc::clone(&rec_srv);
            let sum_ref = Arc::clone(&sum_srv);

            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                let header_end;
                loop {
                    let Ok(n) = sock.read(&mut chunk).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    raw.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = pos + 4;
                        break;
                    }
                }
                let req_headers = String::from_utf8_lossy(&raw[..header_end]).into_owned();
                let content_len = req_headers
                    .lines()
                    .find_map(|line| {
                        let (name, val) = line.split_once(':')?;
                        if name.trim().eq_ignore_ascii_case("content-length") {
                            val.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                while raw.len() < header_end + content_len {
                    let Ok(n) = sock.read(&mut chunk).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&chunk[..n]);
                }
                let req_text = req_headers;
                let body_raw = &raw[header_end..(header_end + content_len).min(raw.len())];
                let body_json: Value = serde_json::from_slice(body_raw).unwrap_or(Value::Null);

                let resp_body = if req_text.contains("CreateConversation") {
                    rec_ref.lock().unwrap().push(body_json.clone());
                    let idx = seq_ref.fetch_add(1, Ordering::SeqCst) + 1;
                    let cid = format!("conv-ov-{idx}");
                    let prompt_text = body_json["prompt"][0]["text"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();

                    let current_tid = extract_backtick_after(
                        &prompt_text,
                        "You are executing Lokiro workflow task `",
                    )
                    .unwrap_or_default();

                    let summary = if prompt_text.contains("Top-Down planning") {
                        if prompt_text.contains("Existing children: 0 / 3") {
                            r#"{"subtasks":[{"title":"Fresh Decomposed Case","description":"Subcase via Antigravity Pro","write_scope":["crates/**"]}]}"#.to_string()
                        } else {
                            r#"{"subtasks":[]}"#.to_string()
                        }
                    } else if prompt_text.contains(&format!("Task `{l1}`"))
                        && prompt_text.contains(&format!("Task `{l2}`"))
                    {
                        let l1_slice = prompt_text
                            .split(&format!("Task `{l1}`"))
                            .nth(1)
                            .unwrap_or(&prompt_text);
                        let l2_slice = prompt_text
                            .split(&format!("Task `{l2}`"))
                            .nth(1)
                            .unwrap_or(&prompt_text);
                        let run_id = extract_backtick_after(l1_slice, "(Run `")
                            .or_else(|| extract_backtick_after(&prompt_text, "(Run `"))
                            .unwrap_or_default();
                        let l1_agent_id = extract_backtick_after(l1_slice, ", Agent `").unwrap_or_default();
                        let l2_agent_id = extract_backtick_after(l2_slice, ", Agent `").unwrap_or_default();
                        let _ = store
                            .apply_context_revision(
                                &doc_id,
                                1,
                                "Contract Baseline v2 (Updated by Leaf 1)",
                                "Leaf 1 updated shared contract",
                                &l1_agent_id,
                                None,
                            )
                            .await;
                        if let Ok(chs) = store.list_channels(&ws, Some(&run_id)).await
                            && let Some(ch) = chs.into_iter().find(|c| c.name == "workspace:run")
                        {
                            let _ = store
                                .post_discussion_message(
                                    &ch.id,
                                    &l1_agent_id,
                                    "Leaf 1 Worker",
                                    lokiro_core::SenderType::Agent,
                                    Some(&l1),
                                    "Wave 0 Leaf 1 contract ready: WAL header v2",
                                    None,
                                )
                                .await;
                        }
                        store
                            .submit_task_handoff(
                                &ws,
                                Some(&run_id),
                                &l1,
                                &l1_agent_id,
                                "Leaf 1 completed storage engine",
                                Some("crates/storage/lib.rs (+45)"),
                                true,
                            )
                            .await
                            .unwrap();
                        store
                            .submit_task_handoff(
                                &ws,
                                Some(&run_id),
                                &l2,
                                &l2_agent_id,
                                "Leaf 2 completed API routes",
                                Some("crates/api/routes.rs (+30)"),
                                true,
                            )
                            .await
                            .unwrap();
                        "Leaf 1 & Leaf 2 submitted in shared conversation".to_string()
                    } else if current_tid == l1 {
                        let run_id = extract_backtick_after(&prompt_text, "(Run `").unwrap_or_default();
                        let agent_id = extract_backtick_after(&prompt_text, ", Agent `").unwrap_or_default();
                        let _ = store
                            .apply_context_revision(
                                &doc_id,
                                1,
                                "Contract Baseline v2 (Updated by Leaf 1)",
                                "Leaf 1 updated shared contract",
                                &agent_id,
                                None,
                            )
                            .await;
                        if let Ok(chs) = store.list_channels(&ws, Some(&run_id)).await
                            && let Some(ch) = chs.into_iter().find(|c| c.name == "workspace:run")
                        {
                            let _ = store
                                .post_discussion_message(
                                    &ch.id,
                                    &agent_id,
                                    "Leaf 1 Worker",
                                    lokiro_core::SenderType::Agent,
                                    Some(&l1),
                                    "Wave 0 Leaf 1 contract ready: WAL header v2",
                                    None,
                                )
                                .await;
                        }
                        store
                            .submit_task_handoff(
                                &ws,
                                Some(&run_id),
                                &l1,
                                &agent_id,
                                "Leaf 1 completed storage engine",
                                Some("crates/storage/lib.rs (+45)"),
                                true,
                            )
                            .await
                            .unwrap();
                        "Leaf 1 submitted".to_string()
                    } else if current_tid == l2 {
                        let run_id = extract_backtick_after(&prompt_text, "(Run `").unwrap_or_default();
                        let agent_id = extract_backtick_after(&prompt_text, ", Agent `").unwrap_or_default();
                        store
                            .submit_task_handoff(
                                &ws,
                                Some(&run_id),
                                &l2,
                                &agent_id,
                                "Leaf 2 completed API routes",
                                Some("crates/api/routes.rs (+30)"),
                                true,
                            )
                            .await
                            .unwrap();
                        "Leaf 2 submitted".to_string()
                    } else if current_tid == root {
                        "Root integrated Wave 0 context".to_string()
                    } else {
                        "Completed".to_string()
                    };

                    sum_ref.lock().unwrap().insert(cid.clone(), summary);
                    json!({
                        "conversation": {
                            "id": cid,
                            "state": {
                                "runState": "RUN_STATE_RUNNING",
                                "updateTime": "2026-11-30T00:00:00Z",
                                "summary": ""
                            }
                        }
                    })
                } else {
                    let cid = body_json
                        .get("conversationId")
                        .and_then(Value::as_str)
                        .unwrap_or("conv-unknown")
                        .to_string();
                    let summary = sum_ref
                        .lock()
                        .unwrap()
                        .get(&cid)
                        .cloned()
                        .unwrap_or_else(|| "Completed".to_string());
                    json!({
                        "conversation": {
                            "id": cid,
                            "state": {
                                "runState": "RUN_STATE_IDLE",
                                "updateTime": "2026-11-30T00:00:05Z",
                                "summary": summary
                            }
                        }
                    })
                };

                let body_str = serde_json::to_string(&resp_body).unwrap();
                let http_resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_str.len(),
                    body_str
                );
                let _ = sock.write_all(http_resp.as_bytes()).await;
            });
        }
    });

    *srv.state.antigravity_conversation_override.write().await = Some(
        lokiro_runtime::AntigravityConversationAdapter::with_endpoint(
            format!("http://{ls_addr}"),
            "test-csrf",
            Some("proj-override".to_string()),
        )
        .with_poll_interval(Duration::from_millis(15)),
    );

    // 1. Start live run with run-level default_provider="antigravity", default_model="flash", default_effort="high"
    let run_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [root_id],
            "include_pinned_context": true,
            "dispatch_live_agents": true,
            "default_provider": "antigravity",
            "default_model": "flash",
            "default_effort": "high"
        })),
    )
    .await;
    assert_eq!(run_res.status, 201, "{}", run_res.text());
    let run_id = run_res.json()["run"]["id"].as_str().unwrap().to_string();

    // Wait for both Wave 0 leaves to reach in_review
    let deadline_w0 = Instant::now() + Duration::from_secs(15);
    loop {
        let d = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
            .await
            .json();
        let steps = d["steps"].as_array().unwrap();
        let w0_in_review = steps
            .iter()
            .filter(|s| s["wave_index"] == 0 && s["status"] == "in_review")
            .count();
        if w0_in_review == 2 {
            break;
        }
        assert!(Instant::now() < deadline_w0, "timed out waiting for Wave 0 in_review: {d}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    // Approve both Wave 0 leaves -> unlocks Wave 1 Root
    let pending = http_request(
        addr,
        "GET",
        &format!("/api/v1/approvals?workspace_id={ws_id}&status=pending"),
        None,
    )
    .await
    .json();
    let pending_arr = pending.as_array().unwrap();
    assert_eq!(pending_arr.len(), 2, "{pending}");
    for appr in pending_arr {
        let aid = appr["id"].as_str().unwrap();
        let r = http_request(
            addr,
            "POST",
            &format!("/api/v1/approvals/{aid}/resolve"),
            Some(json!({ "decision": "approved", "decided_by": "human_director" })),
        )
        .await;
        assert_eq!(r.status, 200, "{}", r.text());
    }

    // Wait for run completion
    let deadline_done = Instant::now() + Duration::from_secs(15);
    loop {
        let d = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
            .await
            .json();
        if d["run"]["status"] == "completed" {
            break;
        }
        assert!(Instant::now() < deadline_done, "timed out waiting for run completion: {d}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    // Verify CreateConversation calls for the run all received model="flash" and Root prompt got full context
    {
        let calls = recorded_creates.lock().unwrap();
        assert_eq!(calls.len(), 2, "expected 2 CreateConversation calls (1 Wave 0 shared sibling batch + 1 Wave 1 Root), got {}", calls.len());
        for c in calls.iter() {
            assert_eq!(c["model"], "flash", "expected run-level flash override: {c}");
        }
        let root_call = calls
            .iter()
            .find(|c| {
                c["prompt"][0]["text"]
                    .as_str()
                    .is_some_and(|p| p.contains(&format!("You are executing Lokiro workflow task `{root_id}`")))
            })
            .expect("expected Wave 1 Root execution call");
        let root_prompt = root_call["prompt"][0]["text"].as_str().unwrap();
        assert!(
            root_prompt.contains("Contract Baseline v2 (Updated by Leaf 1)"),
            "expected updated Master Context v2 in Root prompt:\n{root_prompt}"
        );
        assert!(
            root_prompt.contains("Leaf 1 completed storage engine")
                && root_prompt.contains("crates/storage/lib.rs (+45)"),
            "expected Leaf 1 handoff & diff in Root prompt:\n{root_prompt}"
        );
        assert!(
            root_prompt.contains("Leaf 2 completed API routes")
                && root_prompt.contains("crates/api/routes.rs (+30)"),
            "expected Leaf 2 handoff & diff in Root prompt:\n{root_prompt}"
        );
        assert!(
            root_prompt.contains("Recent Visible Channel Messages")
                && root_prompt.contains("Wave 0 Leaf 1 contract ready: WAL header v2"),
            "expected Wave 0 discussion message in Root prompt:\n{root_prompt}"
        );
    }

    // Check orchestrator.step_dispatched audit events recorded model="flash"
    let timeline = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}/timeline"), None)
        .await
        .json();
    let events = timeline.as_array().unwrap();
    let dispatched: Vec<&Value> = events
        .iter()
        .filter(|e| e["event_type"] == "orchestrator.step_dispatched")
        .collect();
    assert_eq!(dispatched.len(), 3, "expected 3 dispatched steps: {timeline}");
    for ev in dispatched {
        assert_eq!(ev["payload"]["provider"], "antigravity");
        assert_eq!(ev["payload"]["model"], "flash");
        assert_eq!(ev["payload"]["effort"], "high");
    }
    let exec_conv_states: Vec<&Value> = events
        .iter()
        .filter(|e| {
            e["event_type"] == "task.conversation_state"
                && e["payload"]["phase"] == "executing"
        })
        .collect();
    assert!(
        !exec_conv_states.is_empty(),
        "expected executing task.conversation_state events in run timeline: {timeline}"
    );
    let l1_conv = exec_conv_states
        .iter()
        .find(|e| e["task_id"] == leaf1_id && e["payload"]["shared_conversation"] == true)
        .and_then(|e| e["payload"]["conversation_id"].as_str())
        .expect("expected leaf1 shared_conversation event");
    let l2_conv = exec_conv_states
        .iter()
        .find(|e| e["task_id"] == leaf2_id && e["payload"]["shared_conversation"] == true)
        .and_then(|e| e["payload"]["conversation_id"].as_str())
        .expect("expected leaf2 shared_conversation event");
    assert_eq!(l1_conv, l2_conv, "expected Wave 0 sibling leaves l1 & l2 to share one conversation_id");

    // 2. Test DecomposeTaskRequest provider/model override ("antigravity" / "pro")
    let fresh_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Fresh Human Feature",
            "description": "Needs Antigravity Pro decomposition",
            "status": "ready"
        })),
    )
    .await;
    assert_eq!(fresh_res.status, 201);
    let fresh_id = fresh_res.json()["id"].as_str().unwrap().to_string();

    let dec_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{fresh_id}/decompose"),
        Some(json!({
            "provider": "antigravity",
            "model": "pro"
        })),
    )
    .await;
    assert_eq!(dec_res.status, 200, "{}", dec_res.text());
    let dec_json = dec_res.json();
    assert_eq!(dec_json["created_tasks"].as_array().unwrap().len(), 1);
    assert_eq!(dec_json["created_tasks"][0]["title"], "Fresh Decomposed Case");

    {
        let calls = recorded_creates.lock().unwrap();
        let last_call = calls.last().unwrap();
        assert_eq!(last_call["model"], "pro");
        let dec_prompt = last_call["prompt"][0]["text"].as_str().unwrap();
        assert!(dec_prompt.contains("task_create_subtask"));
        assert!(dec_prompt.contains("Antigravity Conversation Mode"));
    }

    // Verify decomposition emitted live conversation_state and decompose_completed events for fresh_id
    let ws_timeline = http_request(addr, "GET", &format!("/api/v1/workspaces/{ws_id}/audit"), None)
        .await
        .json();
    let fresh_events: Vec<&Value> = ws_timeline
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["task_id"].as_str() == Some(fresh_id.as_str()))
        .collect();
    assert!(
        fresh_events.iter().any(|e| e["event_type"] == "task.decompose_dispatched"),
        "expected task.decompose_dispatched for fresh task: {ws_timeline}"
    );
    assert!(
        fresh_events.iter().any(|e| {
            e["event_type"] == "task.conversation_state"
                && e["payload"]["phase"] == "decomposing"
                && e["payload"]["conversation_id"].as_str().is_some()
        }),
        "expected decomposing task.conversation_state with conversation_id: {ws_timeline}"
    );
    assert!(
        fresh_events.iter().any(|e| {
            e["event_type"] == "task.decompose_completed"
                && e["payload"]["created_count"] == 1
                && e["payload"]["conversation_id"].as_str().is_some()
        }),
        "expected task.decompose_completed for fresh task: {ws_timeline}"
    );

    ls_server.abort();
}

#[tokio::test]
async fn dashboard_telemetry_endpoints_aggregate_usage_and_kv_cache() {
    let tmp = TempDirGuard::new("lokiro-e2e-dashboard");
    let ws_dir = tmp.path.join("workspace");
    std::fs::create_dir_all(&ws_dir).unwrap();

    let db_path = tmp.path.join("lokiro.db");
    let store = Store::connect_path(&db_path).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let (state, cmd_rx) = AppState::with_port(store.clone(), addr.port());
    let _orch = spawn_orchestrator(state.clone(), cmd_rx);
    let app = build_app(state, None, None);
    let _srv = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    // Create workspace, pinned context doc, and 2 tasks
    let ws = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "telemetry-ws",
            "root_path": ws_dir.to_string_lossy()
        })),
    )
    .await
    .json();
    let ws_id = ws["id"].as_str().unwrap().to_string();

    let doc_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/context/docs"),
        Some(json!({
            "slug": "arch-rules",
            "title": "Architecture Rules",
            "content": "Keep KV-cache prefix stable across workflow steps.",
            "pinned": true
        })),
    )
    .await;
    assert_eq!(doc_res.status, 201);

    let t1 = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({ "title": "Implement Backend Telemetry", "status": "done" })),
    )
    .await
    .json();
    let t1_id = t1["id"].as_str().unwrap().to_string();

    let t2 = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({ "title": "Verify KV-Cache Metrics", "status": "running" })),
    )
    .await
    .json();
    let t2_id = t2["id"].as_str().unwrap().to_string();

    // POST 2 LLM usage records
    let rec1 = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/telemetry/usage"),
        Some(json!({
            "task_id": t1_id,
            "provider": "codex",
            "transport": "codex_api",
            "model": "codex/gpt-6.2-sol",
            "phase": "executing",
            "input_tokens": 4000,
            "cache_read_tokens": 16000,
            "cache_write_tokens": 1000,
            "output_tokens": 1200,
            "thinking_tokens": 300,
            "duration_ms": 4200,
            "ttft_ms": 600,
            "tool_calls_count": 3,
            "tool_exec_ms": 800
        })),
    )
    .await;
    assert_eq!(rec1.status, 201, "{}", rec1.text());
    let rec1_json = rec1.json();
    assert!(rec1_json["cost_usd"].as_f64().unwrap_or(0.0) > 0.0);
    assert!(rec1_json["cache_savings_usd"].as_f64().unwrap_or(0.0) > 0.0);
    assert!(rec1_json["context_window"].as_u64().unwrap_or(0) > 0);

    let rec2 = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/telemetry/usage"),
        Some(json!({
            "task_id": t2_id,
            "provider": "gemini",
            "transport": "gemini_api",
            "model": "gemini-2.5-flash",
            "phase": "executing",
            "input_tokens": 2000,
            "cache_read_tokens": 8000,
            "cache_write_tokens": 0,
            "output_tokens": 800,
            "thinking_tokens": 0,
            "duration_ms": 2100,
            "ttft_ms": 350,
            "tool_calls_count": 1,
            "tool_exec_ms": 250
        })),
    )
    .await;
    assert_eq!(rec2.status, 201, "{}", rec2.text());

    // GET telemetry list
    let list_res = http_request(
        addr,
        "GET",
        &format!("/api/v1/workspaces/{ws_id}/telemetry/usage"),
        None,
    )
    .await;
    assert_eq!(list_res.status, 200);
    let list_arr = list_res.json();
    assert_eq!(list_arr.as_array().unwrap().len(), 2);

    // GET dashboard snapshot (30d)
    let dash_res = http_request(
        addr,
        "GET",
        &format!("/api/v1/workspaces/{ws_id}/dashboard?range=30d"),
        None,
    )
    .await;
    assert_eq!(dash_res.status, 200, "{}", dash_res.text());
    let dash = dash_res.json();

    assert_eq!(dash["kpis"]["total_calls"], 2);
    assert_eq!(dash["kpis"]["cache_read_tokens"], 24000);
    assert_eq!(dash["kpis"]["uncached_input_tokens"], 6000);
    assert_eq!(dash["kpis"]["cache_write_tokens"], 1000);
    assert_eq!(dash["kpis"]["output_tokens"], 2000);
    // 24000 / (6000 + 24000 + 1000) * 100 = 77.419... -> 77.42
    let hit_pct = dash["kpis"]["cache_hit_pct"].as_f64().unwrap();
    assert!((hit_pct - 77.42).abs() < 0.05, "unexpected hit_pct: {hit_pct}");
    assert!(dash["kpis"]["total_cost_usd"].as_f64().unwrap() > 0.0);
    assert!(dash["kpis"]["cache_savings_usd"].as_f64().unwrap() > 0.0);
    assert!(dash["kpis"]["pinned_docs_tokens"].as_u64().unwrap() > 0);

    assert_eq!(dash["daily_series"].as_array().unwrap().len(), 30);
    assert_eq!(dash["activity_heatmap"].as_array().unwrap().len(), 84);
    assert_eq!(dash["model_usage"].as_array().unwrap().len(), 2);
    assert_eq!(dash["provider_usage"].as_array().unwrap().len(), 2);
    assert!(dash["sessions"].as_array().unwrap().len() >= 2);

    // GET dashboard filtered by provider=codex
    let filtered = http_request(
        addr,
        "GET",
        &format!("/api/v1/workspaces/{ws_id}/dashboard?range=30d&provider=codex"),
        None,
    )
    .await;
    assert_eq!(filtered.status, 200);
    let filtered_json = filtered.json();
    assert_eq!(filtered_json["kpis"]["total_calls"], 1);
    assert_eq!(filtered_json["kpis"]["cache_read_tokens"], 16000);
}

#[tokio::test]
async fn dashboard_syncs_antigravity_transcript_at_task_level() {
    let tmp = TempDirGuard::new("lokiro-e2e-transcript");
    let ws_dir = tmp.path.join("workspace");
    let brain_dir = tmp.path.join("brain");
    let conv_id = "conv-telemetry-sync-test";
    let conv_logs = brain_dir
        .join(conv_id)
        .join(".system_generated")
        .join("logs");
    std::fs::create_dir_all(&ws_dir).unwrap();
    std::fs::create_dir_all(&conv_logs).unwrap();

    let now_rfc3339 = chrono::Utc::now().to_rfc3339();
    let transcript = [
        json!({
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "status": "DONE",
            "created_at": now_rfc3339,
            "content": "Execute task"
        })
        .to_string(),
        json!({
            "step_index": 1,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": now_rfc3339,
            "model": "gemini-4-hydrogen-tiered-xhigh",
            "input_tokens": 10000,
            "cache_read_tokens": 30000,
            "output_tokens": 1200,
            "thinking": "Reasoning text for test",
            "tool_calls": [
                { "name": "read_file" },
                { "name": "run_command" }
            ]
        })
        .to_string(),
        json!({
            "step_index": 2,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": now_rfc3339,
            "model": "gemini-4-hydrogen-tiered-xhigh",
            "input_tokens": 2000,
            "cache_read_tokens": 48000,
            "output_tokens": 800,
            "tool_calls": [
                { "name": "read_file" }
            ]
        })
        .to_string(),
    ]
    .join("\n");
    std::fs::write(conv_logs.join("transcript.jsonl"), transcript).unwrap();

    // Point ANTIGRAVITY_BRAIN_DIR at the temp brain dir for this test
    let prev_env = std::env::var_os("ANTIGRAVITY_BRAIN_DIR");
    unsafe {
        std::env::set_var("ANTIGRAVITY_BRAIN_DIR", &brain_dir);
    }

    let db_path = tmp.path.join("lokiro.db");
    let store = Store::connect_path(&db_path).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let (state, cmd_rx) = AppState::with_port(store.clone(), addr.port());
    let _orch = spawn_orchestrator(state.clone(), cmd_rx);
    let app = build_app(state, None, None);
    let _srv = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let ws = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "agy-transcript-ws",
            "root_path": ws_dir.to_string_lossy()
        })),
    )
    .await
    .json();
    let ws_id = ws["id"].as_str().unwrap().to_string();

    let task = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({ "title": "Leaf Antigravity Task", "status": "in_review" })),
    )
    .await
    .json();
    let task_id = task["id"].as_str().unwrap().to_string();

    store
        .append_audit_event(
            &ws_id,
            Some("run-agy-sync"),
            Some(&task_id),
            Some("agent-agy-1"),
            "task.conversation_state",
            "system",
            json!({
                "conversation_id": conv_id,
                "provider": "antigravity",
                "model": "pro",
                "phase": "executing",
                "run_state": "RUN_STATE_IDLE"
            }),
        )
        .await
        .unwrap();

    // Call dashboard twice to assert idempotent upsert (still 2 turns, grouped under 1 task)
    let _ = http_request(
        addr,
        "GET",
        &format!("/api/v1/workspaces/{ws_id}/dashboard?range=30d"),
        None,
    )
    .await;
    let dash_res = http_request(
        addr,
        "GET",
        &format!("/api/v1/workspaces/{ws_id}/dashboard?range=30d"),
        None,
    )
    .await;
    assert_eq!(dash_res.status, 200, "{}", dash_res.text());
    let dash = dash_res.json();

    assert_eq!(dash["kpis"]["total_calls"], 2);
    assert_eq!(dash["kpis"]["uncached_input_tokens"], 12000);
    assert_eq!(dash["kpis"]["cache_read_tokens"], 78000);
    assert_eq!(dash["kpis"]["output_tokens"], 2000);
    assert_eq!(dash["kpis"]["total_tokens"], 92000);
    let hit_pct = dash["kpis"]["cache_hit_pct"].as_f64().unwrap();
    // 78000 / 90000 = 86.67%
    assert!((hit_pct - 86.67).abs() < 0.05, "unexpected hit_pct: {hit_pct}");

    assert_eq!(dash["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(dash["sessions"][0]["kind"], "task");
    assert_eq!(dash["sessions"][0]["title"], "Leaf Antigravity Task");
    assert_eq!(dash["sessions"][0]["status"], "in_review");
    assert_eq!(dash["sessions"][0]["calls"], 2);
    assert_eq!(dash["tool_calls_rank"][0]["name"], "read_file");
    assert_eq!(dash["tool_calls_rank"][0]["count"], 2);

    unsafe {
        match prev_env {
            Some(v) => std::env::set_var("ANTIGRAVITY_BRAIN_DIR", v),
            None => std::env::remove_var("ANTIGRAVITY_BRAIN_DIR"),
        }
    }
}

#[tokio::test]
async fn e2e_parallel_decompose_and_pipelined_execution() {
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn read_http_body(sock: &mut tokio::net::TcpStream) -> (String, Value) {
        let mut raw = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut header_end = None;
        loop {
            let n = sock.read(&mut chunk).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&chunk[..n]);
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos + 4);
                break;
            }
        }
        let Some(body_start) = header_end else {
            return (String::new(), Value::Null);
        };
        let headers = String::from_utf8_lossy(&raw[..body_start]).to_string();
        let content_len = headers
            .lines()
            .find_map(|line| {
                let (name, val) = line.split_once(':')?;
                if name.trim().eq_ignore_ascii_case("content-length") {
                    val.trim().parse::<usize>().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);
        while raw.len() < body_start + content_len {
            let n = sock.read(&mut chunk).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&chunk[..n]);
        }
        let body_json =
            serde_json::from_slice(&raw[body_start..body_start + content_len]).unwrap_or(Value::Null);
        (headers, body_json)
    }

    let ls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ls_addr = ls_listener.local_addr().unwrap();

    let seq_counter = Arc::new(AtomicUsize::new(0));
    let active_decomposes = Arc::new(AtomicUsize::new(0));
    let peak_decomposes = Arc::new(AtomicUsize::new(0));
    let slow_decompose_finished_at = Arc::new(Mutex::new(None::<Instant>));
    let fast_leaf_exec_started_at = Arc::new(Mutex::new(None::<Instant>));
    let slow_conv_ids = Arc::new(Mutex::new(HashSet::<String>::new()));
    let conv_summaries = Arc::new(Mutex::new(std::collections::HashMap::<String, String>::new()));

    let seq_srv = Arc::clone(&seq_counter);
    let active_srv = Arc::clone(&active_decomposes);
    let peak_srv = Arc::clone(&peak_decomposes);
    let slow_done_srv = Arc::clone(&slow_decompose_finished_at);
    let fast_exec_srv = Arc::clone(&fast_leaf_exec_started_at);
    let slow_cids_srv = Arc::clone(&slow_conv_ids);
    let summaries_srv = Arc::clone(&conv_summaries);

    let ls_server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = ls_listener.accept().await else {
                break;
            };
            let seq_ref = Arc::clone(&seq_srv);
            let active_ref = Arc::clone(&active_srv);
            let peak_ref = Arc::clone(&peak_srv);
            let slow_done_ref = Arc::clone(&slow_done_srv);
            let fast_exec_ref = Arc::clone(&fast_exec_srv);
            let slow_cids_ref = Arc::clone(&slow_cids_srv);
            let sum_ref = Arc::clone(&summaries_srv);

            tokio::spawn(async move {
                let (headers, body_json) = read_http_body(&mut sock).await;
                if headers.is_empty() {
                    return;
                }
                let resp_body = if headers.contains("CreateConversation") {
                    let idx = seq_ref.fetch_add(1, Ordering::SeqCst) + 1;
                    let cid = format!("conv-par-{idx}");
                    let prompt_text = body_json["prompt"][0]["text"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();

                    let summary = if prompt_text.contains("Top-Down planning")
                        && prompt_text.contains("Existing children: 0 / 3")
                    {
                        if prompt_text.contains("Slow Branch") {
                            let cur = active_ref.fetch_add(1, Ordering::SeqCst) + 1;
                            peak_ref.fetch_max(cur, Ordering::SeqCst);
                            slow_cids_ref.lock().unwrap().insert(cid.clone());
                            tokio::time::sleep(Duration::from_millis(650)).await;
                            active_ref.fetch_sub(1, Ordering::SeqCst);
                            r#"{"subtasks":[{"title":"Slow Leaf 1","description":"Execute slow leaf","write_scope":["crates/slow/one/**"]}]}"#.to_string()
                        } else if prompt_text.contains("Fast Branch") {
                            let cur = active_ref.fetch_add(1, Ordering::SeqCst) + 1;
                            peak_ref.fetch_max(cur, Ordering::SeqCst);
                            tokio::time::sleep(Duration::from_millis(180)).await;
                            active_ref.fetch_sub(1, Ordering::SeqCst);
                            r#"{"subtasks":[{"title":"Fast Leaf 1","description":"Execute fast leaf","write_scope":["crates/fast/one/**"]}]}"#.to_string()
                        } else {
                            r#"{"subtasks":[]}"#.to_string()
                        }
                    } else if prompt_text.contains("Top-Down planning") {
                        r#"{"subtasks":[]}"#.to_string()
                    } else {
                        if prompt_text.contains("Fast Leaf 1") {
                            let mut slot = fast_exec_ref.lock().unwrap();
                            if slot.is_none() {
                                *slot = Some(Instant::now());
                            }
                        }
                        "Executed cleanly".to_string()
                    };

                    sum_ref.lock().unwrap().insert(cid.clone(), summary);
                    json!({
                        "conversation": {
                            "id": cid,
                            "state": {
                                "runState": "RUN_STATE_RUNNING",
                                "summary": ""
                            }
                        }
                    })
                } else {
                    let cid = body_json
                        .get("conversationId")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if slow_cids_ref.lock().unwrap().contains(&cid) {
                        let mut slot = slow_done_ref.lock().unwrap();
                        if slot.is_none() {
                            *slot = Some(Instant::now());
                        }
                    }
                    let summary = sum_ref
                        .lock()
                        .unwrap()
                        .get(&cid)
                        .cloned()
                        .unwrap_or_else(|| "Executed cleanly".to_string());
                    json!({
                        "conversation": {
                            "id": cid,
                            "state": {
                                "runState": "RUN_STATE_IDLE",
                                "summary": summary
                            }
                        }
                    })
                };

                let body_str = serde_json::to_string(&resp_body).unwrap();
                let http_resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_str.len(),
                    body_str
                );
                let _ = sock.write_all(http_resp.as_bytes()).await;
            });
        }
    });

    let temp_ws = TempDirGuard::new("lokiro-e2e-par");
    let db_path = temp_ws.path.join("test.db");
    let srv = spawn_test_server(&db_path, None).await;
    let addr = srv.addr;
    *srv.state.antigravity_conversation_override.write().await = Some(
        lokiro_runtime::AntigravityConversationAdapter::with_endpoint(
            format!("http://{ls_addr}"),
            "csrf-par",
            Some("proj-par".to_string()),
        )
        .with_poll_interval(Duration::from_millis(15)),
    );

    let ws_res = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "par-ws",
            "root_path": temp_ws.path.to_string_lossy(),
            "default_isolation": "shared_lock"
        })),
    )
    .await;
    assert_eq!(ws_res.status, 201);
    let ws_id = ws_res.json()["id"].as_str().unwrap().to_string();

    let prof = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/connectors/profiles"),
        Some(json!({
            "name": "antigravity-par",
            "provider": "antigravity",
            "transport": "antigravity_conversation",
            "model": "pro",
            "effort": "high",
            "roles": ["planner", "worker"],
            "mcp_server_name": "lokiro",
            "extra_config": {
                "ls_endpoint": format!("http://{ls_addr}"),
                "csrf_token": "csrf-par",
                "poll_interval_ms": 10
            },
            "enabled": true
        })),
    )
    .await;
    assert_eq!(prof.status, 201, "{}", prof.text());

    let mut tids = Vec::new();
    for (title, scope) in [
        ("Root Integration", "crates/root/**"),
        ("Fast Branch", "crates/fast/**"),
        ("Slow Branch", "crates/slow/**"),
    ] {
        let t = http_request(
            addr,
            "POST",
            &format!("/api/v1/workspaces/{ws_id}/tasks"),
            Some(json!({
                "title": title,
                "description": format!("Work on {title}"),
                "status": "ready",
                "isolation_mode": "shared_lock",
                "preferred_provider": "antigravity",
                "write_scope": [scope]
            })),
        )
        .await;
        assert_eq!(t.status, 201);
        tids.push(t.json()["id"].as_str().unwrap().to_string());
    }
    let (root_id, fast_id, slow_id) = (&tids[0], &tids[1], &tids[2]);
    for down in [fast_id, slow_id] {
        let e = http_request(
            addr,
            "POST",
            &format!("/api/v1/workspaces/{ws_id}/edges"),
            Some(json!({
                "from_task_id": root_id,
                "to_task_id": down,
                "kind": "hard_dependency"
            })),
        )
        .await;
        assert_eq!(e.status, 201);
    }

    let start = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [root_id],
            "include_pinned_context": true,
            "dispatch_live_agents": true
        })),
    )
    .await;
    assert_eq!(start.status, 201, "{}", start.text());
    let run_id = start.json()["run"]["id"].as_str().unwrap().to_string();

    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let pending = http_request(
            addr,
            "GET",
            &format!("/api/v1/approvals?workspace_id={ws_id}&status=pending"),
            None,
        )
        .await
        .json();
        if let Some(arr) = pending.as_array() {
            for appr in arr {
                if let Some(aid) = appr["id"].as_str() {
                    let _ = http_request(
                        addr,
                        "POST",
                        &format!("/api/v1/approvals/{aid}/resolve"),
                        Some(json!({
                            "decision": "approved",
                            "decided_by": "human_director",
                            "decision_note": "Approved in pipelined test"
                        })),
                    )
                    .await;
                }
            }
        }
        let detail = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
            .await
            .json();
        if detail["run"]["status"] == "completed" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for pipelined run completion: {detail}"
        );
        tokio::time::sleep(Duration::from_millis(35)).await;
    }

    assert!(
        peak_decomposes.load(Ordering::SeqCst) >= 2,
        "expected >= 2 concurrent in-flight decompositions, peak was {}",
        peak_decomposes.load(Ordering::SeqCst)
    );
    let fast_exec = fast_leaf_exec_started_at
        .lock()
        .unwrap()
        .expect("expected Fast Leaf 1 execution timestamp");
    let slow_done = slow_decompose_finished_at
        .lock()
        .unwrap()
        .expect("expected Slow Branch decompose completion timestamp");
    assert!(
        fast_exec < slow_done,
        "expected Fast Leaf 1 execution ({fast_exec:?}) to begin before Slow Branch finished decomposing ({slow_done:?})"
    );

    ls_server.abort();
}

#[tokio::test]
async fn e2e_context_inheritance_and_batch_parallel_decompose() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn read_http_body(sock: &mut tokio::net::TcpStream) -> (String, Value) {
        let mut raw = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut header_end = None;
        loop {
            let n = sock.read(&mut chunk).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&chunk[..n]);
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos + 4);
                break;
            }
        }
        let Some(body_start) = header_end else {
            return (String::new(), Value::Null);
        };
        let headers = String::from_utf8_lossy(&raw[..body_start]).to_string();
        let content_len = headers
            .lines()
            .find_map(|line| {
                let (name, val) = line.split_once(':')?;
                if name.trim().eq_ignore_ascii_case("content-length") {
                    val.trim().parse::<usize>().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);
        while raw.len() < body_start + content_len {
            let n = sock.read(&mut chunk).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&chunk[..n]);
        }
        let body_json =
            serde_json::from_slice(&raw[body_start..body_start + content_len]).unwrap_or(Value::Null);
        (headers, body_json)
    }

    let ls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ls_addr = ls_listener.local_addr().unwrap();

    let seq_counter = Arc::new(AtomicUsize::new(0));
    let recorded_creates = Arc::new(Mutex::new(Vec::<Value>::new()));
    let conv_summaries = Arc::new(Mutex::new(std::collections::HashMap::<String, String>::new()));

    let seq_srv = Arc::clone(&seq_counter);
    let rec_srv = Arc::clone(&recorded_creates);
    let summaries_srv = Arc::clone(&conv_summaries);

    let ls_server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = ls_listener.accept().await else {
                break;
            };
            let seq_ref = Arc::clone(&seq_srv);
            let rec_ref = Arc::clone(&rec_srv);
            let sum_ref = Arc::clone(&summaries_srv);

            tokio::spawn(async move {
                let (headers, body_json) = read_http_body(&mut sock).await;
                if headers.is_empty() {
                    return;
                }
                let resp_body = if headers.contains("CreateConversation") {
                    rec_ref.lock().unwrap().push(body_json.clone());
                    let idx = seq_ref.fetch_add(1, Ordering::SeqCst) + 1;
                    let cid = format!("conv-inh-{idx}");
                    let prompt_text = body_json["prompt"][0]["text"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();

                    let summary = if prompt_text.contains("Top-Down planning")
                        && prompt_text.contains("Existing children: 0 / 3")
                    {
                        if prompt_text.contains("Branch A") {
                            r#"{"subtasks":[{"title":"Auth Handler","description":"Implement JWT verifier","write_scope":["crates/a/handler.rs"]},{"title":"Auth Tests","description":"Add JWT unit tests","write_scope":["crates/a/tests.rs"]}]}"#.to_string()
                        } else if prompt_text.contains("Branch B") {
                            r#"{"subtasks":[{"title":"Billing Engine","description":"Compute usage invoice","write_scope":["crates/b/engine.rs"]},{"title":"Billing Tests","description":"Verify billing math","write_scope":["crates/b/tests.rs"]}]}"#.to_string()
                        } else {
                            r#"{"subtasks":[]}"#.to_string()
                        }
                    } else if prompt_text.contains("Top-Down planning") {
                        r#"{"subtasks":[]}"#.to_string()
                    } else {
                        "Executed cleanly".to_string()
                    };

                    sum_ref.lock().unwrap().insert(cid.clone(), summary);
                    json!({
                        "conversation": {
                            "id": cid,
                            "state": {
                                "runState": "RUN_STATE_RUNNING",
                                "summary": ""
                            }
                        }
                    })
                } else {
                    let cid = body_json
                        .get("conversationId")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let summary = sum_ref
                        .lock()
                        .unwrap()
                        .get(&cid)
                        .cloned()
                        .unwrap_or_else(|| "Executed cleanly".to_string());
                    json!({
                        "conversation": {
                            "id": cid,
                            "state": {
                                "runState": "RUN_STATE_IDLE",
                                "summary": summary
                            }
                        }
                    })
                };

                let body_str = serde_json::to_string(&resp_body).unwrap();
                let http_resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_str.len(),
                    body_str
                );
                let _ = sock.write_all(http_resp.as_bytes()).await;
            });
        }
    });

    let temp_ws = TempDirGuard::new("lokiro-e2e-inh");
    let db_path = temp_ws.path.join("test.db");
    let srv = spawn_test_server(&db_path, None).await;
    let addr = srv.addr;
    *srv.state.antigravity_conversation_override.write().await = Some(
        lokiro_runtime::AntigravityConversationAdapter::with_endpoint(
            format!("http://{ls_addr}"),
            "csrf-inh",
            Some("proj-inh".to_string()),
        )
        .with_poll_interval(Duration::from_millis(15)),
    );

    let ws_res = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "inh-ws",
            "root_path": temp_ws.path.to_string_lossy(),
            "default_isolation": "shared_lock"
        })),
    )
    .await;
    assert_eq!(ws_res.status, 201);
    let ws_id = ws_res.json()["id"].as_str().unwrap().to_string();

    let prof = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/connectors/profiles"),
        Some(json!({
            "name": "antigravity-inh",
            "provider": "antigravity",
            "transport": "antigravity_conversation",
            "model": "pro",
            "effort": "high",
            "roles": ["planner", "worker"],
            "mcp_server_name": "lokiro",
            "extra_config": {
                "ls_endpoint": format!("http://{ls_addr}"),
                "csrf_token": "csrf-inh",
                "poll_interval_ms": 10
            },
            "enabled": true
        })),
    )
    .await;
    assert_eq!(prof.status, 201, "{}", prof.text());

    let doc_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/context/docs"),
        Some(json!({
            "slug": "arch-spec",
            "title": "Architecture Spec",
            "content": "Always share token validation across services.",
            "pinned": true
        })),
    )
    .await;
    assert_eq!(doc_res.status, 201, "{}", doc_res.text());

    let mut tids = Vec::new();
    for (title, scope) in [
        ("Build Service", "crates/root/**"),
        ("Branch A", "crates/a/**"),
        ("Branch B", "crates/b/**"),
    ] {
        let t = http_request(
            addr,
            "POST",
            &format!("/api/v1/workspaces/{ws_id}/tasks"),
            Some(json!({
                "title": title,
                "description": format!("Implement {title}"),
                "status": "ready",
                "isolation_mode": "shared_lock",
                "preferred_provider": "antigravity",
                "write_scope": [scope]
            })),
        )
        .await;
        assert_eq!(t.status, 201);
        tids.push(t.json()["id"].as_str().unwrap().to_string());
    }
    let (root_id, branch_a, branch_b) = (&tids[0], &tids[1], &tids[2]);
    for down in [branch_a, branch_b] {
        let e = http_request(
            addr,
            "POST",
            &format!("/api/v1/workspaces/{ws_id}/edges"),
            Some(json!({
                "from_task_id": root_id,
                "to_task_id": down,
                "kind": "hard_dependency"
            })),
        )
        .await;
        assert_eq!(e.status, 201);
    }

    // Batch parallel decompose branch_a & branch_b
    let batch_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks/decompose-batch"),
        Some(json!({
            "task_ids": [branch_a, branch_b],
            "use_mock": false
        })),
    )
    .await;
    assert_eq!(batch_res.status, 200, "{}", batch_res.text());
    let batch_json = batch_res.json();
    assert_eq!(batch_json["total_requested"], 2);
    assert_eq!(batch_json["succeeded"], 2);
    assert_eq!(batch_json["failed"], 0);

    let all_tasks = http_request(addr, "GET", &format!("/api/v1/workspaces/{ws_id}/tasks"), None)
        .await
        .json();
    let tasks_arr = all_tasks.as_array().unwrap();
    let parent_a = tasks_arr.iter().find(|t| t["id"] == *branch_a).unwrap();
    let parent_shared_cid = parent_a["metadata"]["shared_conversation_id"]
        .as_str()
        .expect("expected parent_a shared_conversation_id after decompose");
    assert!(!parent_shared_cid.is_empty());

    let child_a1 = tasks_arr
        .iter()
        .find(|t| t["title"] == "Auth Handler")
        .expect("expected Auth Handler subtask");
    let child_a2 = tasks_arr
        .iter()
        .find(|t| t["title"] == "Auth Tests")
        .expect("expected Auth Tests subtask");
    let child_a1_id = child_a1["id"].as_str().unwrap().to_string();
    let child_a2_id = child_a2["id"].as_str().unwrap().to_string();

    assert!(
        child_a1["metadata"]["decomposition_summary"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "expected inherited decomposition_summary on child_a1: {child_a1}"
    );
    assert_eq!(child_a1["metadata"]["shared_conversation_id"], parent_shared_cid);
    assert_eq!(child_a1["metadata"]["inherited_parent_title"], "Branch A");
    assert_eq!(child_a1["metadata"]["shared_context_group"], *branch_a);

    // Verify MCP context_get_packet assembly includes ancestor chain, siblings, and shared conversation metadata
    let packet = lokiro_mcp::resources::assemble_context_packet(
        &srv.state.store,
        &ws_id,
        &child_a1_id,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(packet.ancestor_chain.len(), 2);
    assert_eq!(packet.ancestor_chain[0].task_id, *root_id);
    assert_eq!(packet.ancestor_chain[1].task_id, *branch_a);
    assert!(
        packet
            .sibling_tasks
            .iter()
            .any(|s| s.task_id == child_a2_id),
        "expected sibling child_a2 in ContextPacket: {packet:?}"
    );
    assert_eq!(
        packet.shared_conversation_id.as_deref(),
        Some(parent_shared_cid)
    );
    assert_eq!(
        packet.shared_context_group.as_deref(),
        Some(branch_a.as_str())
    );

    // Clear recorded creates from decomposition, then start live run and inspect cache-friendly prompt prefix ordering
    recorded_creates.lock().unwrap().clear();
    let start = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [root_id],
            "include_pinned_context": true,
            "dispatch_live_agents": true
        })),
    )
    .await;
    assert_eq!(start.status, 201, "{}", start.text());
    let run_id = start.json()["run"]["id"].as_str().unwrap().to_string();

    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let pending = http_request(
            addr,
            "GET",
            &format!("/api/v1/approvals?workspace_id={ws_id}&status=pending"),
            None,
        )
        .await
        .json();
        if let Some(arr) = pending.as_array() {
            for appr in arr {
                if let Some(aid) = appr["id"].as_str() {
                    let _ = http_request(
                        addr,
                        "POST",
                        &format!("/api/v1/approvals/{aid}/resolve"),
                        Some(json!({
                            "decision": "approved",
                            "decided_by": "human_director",
                            "decision_note": "Approved in context inheritance test"
                        })),
                    )
                    .await;
                }
            }
        }
        let detail = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
            .await
            .json();
        if detail["run"]["status"] == "completed" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for inheritance test run completion: {detail}"
        );
        tokio::time::sleep(Duration::from_millis(35)).await;
    }

    let calls = recorded_creates.lock().unwrap();
    let shared_exec_prompt = calls
        .iter()
        .filter_map(|c| c["prompt"][0]["text"].as_str())
        .find(|p| {
            !p.contains("Top-Down planning")
                && p.contains("Auth Handler")
                && p.contains("Auth Tests")
        })
        .expect("expected shared execution prompt containing Branch A sibling subtasks");

    let pos_master = shared_exec_prompt
        .find("Architecture Spec")
        .expect("missing Master Context doc");
    let pos_ancestor = shared_exec_prompt
        .find("Ancestor & Parent Context")
        .expect("missing Ancestor & Parent Context");
    let pos_sibling_plan = shared_exec_prompt
        .find("Shared Sibling Plan")
        .expect("missing Shared Sibling Plan");
    let pos_subtask = shared_exec_prompt
        .find("### Sibling Subtask")
        .expect("missing task-specific sibling section");
    assert!(
        pos_master < pos_ancestor && pos_ancestor < pos_sibling_plan && pos_sibling_plan < pos_subtask,
        "expected stable KV-cache prefix order (Master -> Ancestor -> SiblingPlan -> TaskDelta):\n{shared_exec_prompt}"
    );

    ls_server.abort();
}

#[tokio::test]
async fn e2e_provider_presets_minimal_effort_and_model_telemetry_alignment() {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex as StdMutex};

    let tmp = TempDirGuard::new("lokiro-e2e-model-telemetry");
    let ws_dir = tmp.path.join("workspace");
    std::fs::create_dir_all(&ws_dir).unwrap();

    // Mock Antigravity ConversationService tracking requests, simulating concrete fallback
    // (`gemini-4-neon-high` -> `pro`), runtime resolved model (`gemini-4-neon-resolved`),
    // Minimal effort (`flash_lite`), and GetConversation error (`gemini-4-hydrogen-high`).
    let mock_ls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_ls_addr = mock_ls_listener.local_addr().unwrap();
    let create_models: Arc<StdMutex<Vec<String>>> = Arc::new(StdMutex::new(Vec::new()));
    let create_models_srv = Arc::clone(&create_models);
    let conv_state_map: Arc<StdMutex<HashMap<String, String>>> =
        Arc::new(StdMutex::new(HashMap::new()));
    let conv_state_map_srv = Arc::clone(&conv_state_map);
    let conv_seq = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    let mock_ls_handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = mock_ls_listener.accept().await else {
                break;
            };
            let create_models_ref = Arc::clone(&create_models_srv);
            let conv_map_ref = Arc::clone(&conv_state_map_srv);
            let seq_ref = Arc::clone(&conv_seq);
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let Ok(n) = sock.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if header_end.is_none()
                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let headers_str = String::from_utf8_lossy(&raw[..pos]);
                        for line in headers_str.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(hend) = header_end
                        && raw.len() >= hend + content_len
                    {
                        break;
                    }
                }
                let Some(hend) = header_end else {
                    return;
                };
                let req_head = String::from_utf8_lossy(&raw[..hend]).to_string();
                let body_bytes = &raw[hend..raw.len().min(hend + content_len)];
                let body_json: Value = serde_json::from_slice(body_bytes).unwrap_or(Value::Null);

                let (status_line, resp_json): (&str, Value) =
                    if req_head.contains("CreateConversation") {
                        let req_model = body_json["model"].as_str().unwrap_or("").to_string();
                        create_models_ref.lock().unwrap().push(req_model.clone());
                        if req_model == "gemini-4-neon-high" {
                            (
                                "HTTP/1.1 400 Bad Request",
                                json!({
                                    "code": "invalid_argument",
                                    "message": "unsupported concrete model gemini-4-neon-high"
                                }),
                            )
                        } else {
                            let idx = seq_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                            let cid = format!("conv-tel-{idx}");
                            let prompt_text = body_json["prompt"][0]["text"].as_str().unwrap_or("");
                            let mode = if req_model == "pro"
                                && prompt_text.contains("Neon Fallback Task")
                            {
                                "neon-resolved".to_string()
                            } else if req_model == "gemini-4-hydrogen-high" {
                                "fail-poll".to_string()
                            } else if prompt_text.contains("MinimalEffortGoal") {
                                "decompose-minimal".to_string()
                            } else {
                                "normal".to_string()
                            };
                            conv_map_ref.lock().unwrap().insert(cid.clone(), mode);
                            (
                                "HTTP/1.1 200 OK",
                                json!({
                                    "conversation": {
                                        "id": cid
                                    }
                                }),
                            )
                        }
                    } else if req_head.contains("GetConversation") {
                        let cid = body_json["conversationId"]
                            .as_str()
                            .unwrap_or("")
                            .to_string();
                        let mode = conv_map_ref
                            .lock()
                            .unwrap()
                            .get(&cid)
                            .cloned()
                            .unwrap_or_else(|| "normal".to_string());
                        if mode == "fail-poll" {
                            (
                                "HTTP/1.1 500 Internal Server Error",
                                json!({
                                    "code": "internal",
                                    "message": "simulated GetConversation failure"
                                }),
                            )
                        } else if mode == "neon-resolved" {
                            (
                                "HTTP/1.1 200 OK",
                                json!({
                                    "conversation": {
                                        "id": cid,
                                        "model": "gemini-4-neon-resolved",
                                        "state": {
                                            "runState": "RUN_STATE_IDLE",
                                            "summary": "Executed Neon task via pro fallback -> gemini-4-neon-resolved"
                                        }
                                    }
                                }),
                            )
                        } else if mode == "decompose-minimal" {
                            (
                                "HTTP/1.1 200 OK",
                                json!({
                                    "conversation": {
                                        "id": cid,
                                        "state": {
                                            "runState": "RUN_STATE_IDLE",
                                            "summary": r#"{"subtasks":[{"title":"Minimal Subcase","description":"Fast leaf","write_scope":["crates/lokiro-server/**"]}]}"#
                                        }
                                    }
                                }),
                            )
                        } else {
                            (
                                "HTTP/1.1 200 OK",
                                json!({
                                    "conversation": {
                                        "id": cid,
                                        "state": {
                                            "runState": "RUN_STATE_IDLE",
                                            "summary": "Executed standard Antigravity step"
                                        }
                                    }
                                }),
                            )
                        }
                    } else {
                        ("HTTP/1.1 404 Not Found", json!({ "error": "unknown method" }))
                    };

                let body_str = resp_json.to_string();
                let resp = format!(
                    "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_str.len(),
                    body_str
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let db_path = tmp.path.join("lokiro.db");
    let store = Store::connect_path(&db_path).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let (state, cmd_rx) = AppState::with_port(store.clone(), addr.port());
    *state.antigravity_conversation_override.write().await = Some(
        lokiro_runtime::AntigravityConversationAdapter::with_endpoint(
            format!("http://{mock_ls_addr}"),
            "test-csrf-token",
            None,
        )
        .with_poll_interval(Duration::from_millis(10)),
    );
    let _orch = spawn_orchestrator(state.clone(), cmd_rx);
    let app = build_app(state.clone(), None, None);
    let _srv = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    // 1. Verify /api/v1/connectors/status ProviderModelPreset alignment with lokiro-runtime
    let status_res = http_request(addr, "GET", "/api/v1/connectors/status", None).await;
    assert_eq!(status_res.status, 200, "{}", status_res.text());
    let presets = status_res.json()["provider_presets"]
        .as_array()
        .unwrap()
        .clone();

    let agy_preset = presets
        .iter()
        .find(|p| p["provider"] == "antigravity")
        .expect("antigravity preset missing");
    let expected_ids: Vec<Value> = lokiro_runtime::antigravity_preset_model_ids()
        .into_iter()
        .map(Value::from)
        .collect();
    assert_eq!(agy_preset["models"].as_array().unwrap(), &expected_ids);

    let agy_options = agy_preset["model_options"]
        .as_array()
        .expect("model_options missing on antigravity preset");
    let runtime_presets = lokiro_runtime::antigravity_model_presets();
    assert_eq!(agy_options.len(), runtime_presets.len());
    for (opt, rp) in agy_options.iter().zip(runtime_presets.iter()) {
        assert_eq!(opt["id"], rp.id);
        assert_eq!(opt["label"], rp.display_name);
        assert_eq!(opt["mapped_tier"], rp.tier.as_str());
        assert_eq!(opt["tier"], rp.tier.as_str());
        assert!(
            opt["description"]
                .as_str()
                .is_some_and(|d| !d.trim().is_empty()),
            "expected non-empty description for {}: {opt}",
            rp.id
        );
    }

    let agy_efforts = agy_preset["efforts"].as_array().unwrap();
    assert!(
        agy_efforts.iter().any(|e| e == "minimal"),
        "Antigravity efforts must include 'minimal': {agy_preset}"
    );
    assert_eq!(agy_preset["effort_tier_map"]["minimal"], "flash_lite");
    for effort in lokiro_runtime::ANTIGRAVITY_SUPPORTED_EFFORTS {
        assert_eq!(
            agy_preset["effort_tier_map"][effort.as_str()],
            lokiro_runtime::antigravity_tier_for_effort(Some(*effort)).as_str()
        );
    }

    for prov in ["codex", "gemini", "claude"] {
        let p = presets
            .iter()
            .find(|p| p["provider"] == prov)
            .unwrap_or_else(|| panic!("missing preset for {prov}"));
        let models = p["models"].as_array().unwrap();
        let opts = p["model_options"].as_array().unwrap();
        assert_eq!(opts.len(), models.len(), "provider {prov} models vs model_options");
        for opt in opts {
            assert!(opt.get("id").and_then(Value::as_str).is_some());
            assert!(opt.get("label").and_then(Value::as_str).is_some());
            assert!(opt.get("mapped_tier").is_some());
            assert!(opt.get("description").and_then(Value::as_str).is_some());
        }
    }

    // 2. Create workspace & open WebSocket subscriber
    let ws_created = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "telemetry-alignment-ws",
            "root_path": ws_dir.to_string_lossy(),
            "default_isolation": "shared_lock"
        })),
    )
    .await
    .json();
    let ws_id = ws_created["id"].as_str().unwrap().to_string();

    let mut ws = TestWsClient::connect(
        addr,
        &format!("/ws/events?workspace_id={ws_id}&after_seq=0"),
    )
    .await;

    // 3. Decompose with NO explicit model and effort="minimal" -> resolves to requested/effective "flash_lite"
    let min_goal = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "MinimalEffortGoal",
            "description": "Use minimal reasoning effort tier mapping",
            "status": "ready",
            "preferred_provider": "antigravity",
            "metadata": { "effort": "minimal" }
        })),
    )
    .await
    .json();
    let min_goal_id = min_goal["id"].as_str().unwrap().to_string();

    let dec_min = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{min_goal_id}/decompose"),
        Some(json!({})),
    )
    .await;
    assert_eq!(dec_min.status, 200, "{}", dec_min.text());

    let ws_audit_min = http_request(
        addr,
        "GET",
        &format!("/api/v1/workspaces/{ws_id}/audit?limit=200"),
        None,
    )
    .await
    .json();
    let min_events: Vec<&Value> = ws_audit_min
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["task_id"] == min_goal_id)
        .collect();
    for evt_type in [
        "task.decompose_dispatched",
        "task.conversation_state",
        "task.decompose_completed",
    ] {
        let ev = min_events
            .iter()
            .find(|e| e["event_type"] == evt_type)
            .unwrap_or_else(|| panic!("missing {evt_type} for minimal decompose: {ws_audit_min}"));
        assert!(ev["payload"]["configured_model"].is_null());
        assert_eq!(ev["payload"]["requested_model"], "flash_lite");
        assert_eq!(ev["payload"]["effective_model"], "flash_lite");
        assert_eq!(ev["payload"]["model"], "flash_lite");
        assert_eq!(ev["payload"]["fallback_tier"], "flash_lite");
        assert_eq!(ev["payload"]["fallback_used"], false);
        assert_eq!(ev["payload"]["effort"], "minimal");
    }

    // 4. Execute live Parent -> Leaf hierarchy covering concrete fallback (`gemini-4-neon-high` -> `pro` -> `gemini-4-neon-resolved`)
    //    on the non-leaf Parent (which emits BOTH `task.handoff` and `run.step_completed`)
    //    and preset alias normalization (`gemini-2.5-flash` -> `flash`, default effort `medium`) on Leaf.
    let neon_task = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Neon Fallback Task",
            "description": "Concrete model fallback and runtime model override",
            "status": "ready",
            "approval_policy": "none",
            "write_scope": ["crates/neon/**"],
            "preferred_provider": "antigravity",
            "metadata": { "model": "gemini-4-neon-high", "effort": "high" }
        })),
    )
    .await
    .json();
    let neon_id = neon_task["id"].as_str().unwrap().to_string();

    let flash_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Alias Flash Task",
            "description": "Maps concrete alias gemini-2.5-flash to flash tier",
            "status": "ready",
            "created_by_type": "agent",
            "created_by_id": "agent-seed",
            "approval_policy": "on_complete",
            "write_scope": ["crates/flash/**"],
            "preferred_provider": "antigravity",
            "metadata": { "model": "gemini-2.5-flash" }
        })),
    )
    .await;
    assert_eq!(flash_res.status, 201, "{}", flash_res.text());
    let flash_id = flash_res.json()["id"].as_str().unwrap().to_string();

    let edge_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/edges"),
        Some(json!({
            "from_task_id": neon_id,
            "to_task_id": flash_id,
            "kind": "hard_dependency"
        })),
    )
    .await;
    assert_eq!(edge_res.status, 201, "{}", edge_res.text());

    let run_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [neon_id],
            "include_pinned_context": false,
            "dispatch_live_agents": true
        })),
    )
    .await;
    assert_eq!(run_res.status, 201, "{}", run_res.text());
    let run_id = run_res.json()["run"]["id"].as_str().unwrap().to_string();

    let deadline_done = Instant::now() + Duration::from_secs(15);
    loop {
        let pending = http_request(
            addr,
            "GET",
            &format!("/api/v1/workspaces/{ws_id}/approvals?status=pending"),
            None,
        )
        .await
        .json();
        if let Some(arr) = pending.as_array() {
            for ap in arr {
                let ap_id = ap["id"].as_str().unwrap();
                let r = http_request(
                    addr,
                    "POST",
                    &format!("/api/v1/approvals/{ap_id}/resolve"),
                    Some(json!({ "decision": "approved", "decided_by": "human_director" })),
                )
                .await;
                assert_eq!(r.status, 200, "{}", r.text());
            }
        }
        let d = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
            .await
            .json();
        if d["run"]["status"] == "completed" {
            break;
        }
        assert!(Instant::now() < deadline_done, "timed out waiting for run completion: {d}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Verify AgentInfo.metadata via /api/v1/agents
    let agents = http_request(
        addr,
        "GET",
        &format!("/api/v1/agents?workspace_id={ws_id}"),
        None,
    )
    .await
    .json();
    let agents_arr = agents.as_array().unwrap();
    let neon_agent = agents_arr
        .iter()
        .find(|a| a["metadata"]["requested_model"] == "gemini-4-neon-high")
        .unwrap_or_else(|| panic!("expected Neon worker AgentInfo with telemetry metadata: {agents}"));
    assert_eq!(neon_agent["metadata"]["configured_model"], "gemini-4-neon-high");
    assert_eq!(neon_agent["metadata"]["requested_model"], "gemini-4-neon-high");
    assert_eq!(neon_agent["metadata"]["effective_model"], "gemini-4-neon-resolved");
    assert_eq!(neon_agent["metadata"]["resolved_model"], "gemini-4-neon-resolved");
    assert_eq!(neon_agent["metadata"]["model"], "gemini-4-neon-resolved");
    assert_eq!(neon_agent["metadata"]["fallback_tier"], "pro");
    assert_eq!(neon_agent["metadata"]["fallback_used"], true);
    assert_eq!(neon_agent["metadata"]["effort"], "high");
    assert!(neon_agent["metadata"]["conversation_id"].as_str().is_some());

    let flash_agent = agents_arr
        .iter()
        .find(|a| a["metadata"]["configured_model"] == "gemini-2.5-flash")
        .unwrap_or_else(|| panic!("expected Flash alias worker AgentInfo: {agents}"));
    assert_eq!(flash_agent["metadata"]["requested_model"], "flash");
    assert_eq!(flash_agent["metadata"]["effective_model"], "flash");
    assert_eq!(flash_agent["metadata"]["model"], "flash");
    assert_eq!(flash_agent["metadata"]["fallback_tier"], "flash");
    assert_eq!(flash_agent["metadata"]["fallback_used"], false);
    assert_eq!(flash_agent["metadata"]["effort"], "medium");

    // Verify /api/v1/runs/{run_id}/timeline & /api/v1/workspaces/{ws_id}/audit
    let timeline = http_request(
        addr,
        "GET",
        &format!("/api/v1/runs/{run_id}/timeline?limit=200"),
        None,
    )
    .await
    .json();
    let timeline_arr = timeline.as_array().unwrap();
    let neon_events: Vec<&Value> = timeline_arr
        .iter()
        .filter(|e| e["task_id"] == neon_id)
        .collect();

    let disp_ev = neon_events
        .iter()
        .find(|e| e["event_type"] == "orchestrator.step_dispatched")
        .expect("missing orchestrator.step_dispatched for Neon task");
    assert_eq!(disp_ev["payload"]["configured_model"], "gemini-4-neon-high");
    assert_eq!(disp_ev["payload"]["requested_model"], "gemini-4-neon-high");
    assert_eq!(disp_ev["payload"]["effective_model"], "gemini-4-neon-high");
    assert_eq!(disp_ev["payload"]["model"], "gemini-4-neon-high");
    assert_eq!(disp_ev["payload"]["fallback_tier"], "pro");
    assert_eq!(disp_ev["payload"]["fallback_used"], false);

    let conv_ev = neon_events
        .iter()
        .rev()
        .find(|e| e["event_type"] == "task.conversation_state")
        .expect("missing task.conversation_state for Neon task");
    assert_eq!(conv_ev["payload"]["requested_model"], "gemini-4-neon-high");
    assert_eq!(conv_ev["payload"]["effective_model"], "gemini-4-neon-resolved");
    assert_eq!(conv_ev["payload"]["resolved_model"], "gemini-4-neon-resolved");
    assert_eq!(conv_ev["payload"]["fallback_used"], true);
    assert_eq!(conv_ev["payload"]["model"], "gemini-4-neon-resolved");

    for completed_ev_type in ["run.step_completed", "task.handoff"] {
        let ev = neon_events
            .iter()
            .find(|e| e["event_type"] == completed_ev_type)
            .unwrap_or_else(|| panic!("missing {completed_ev_type} for Neon task: {timeline}"));
        assert_eq!(ev["payload"]["configured_model"], "gemini-4-neon-high");
        assert_eq!(ev["payload"]["requested_model"], "gemini-4-neon-high");
        assert_eq!(ev["payload"]["effective_model"], "gemini-4-neon-resolved");
        assert_eq!(ev["payload"]["resolved_model"], "gemini-4-neon-resolved");
        assert_eq!(ev["payload"]["model"], "gemini-4-neon-resolved");
        assert_eq!(ev["payload"]["fallback_tier"], "pro");
        assert_eq!(ev["payload"]["fallback_used"], true);
        assert_eq!(ev["payload"]["effort"], "high");
    }

    let flash_handoff = timeline_arr
        .iter()
        .find(|e| e["task_id"] == flash_id && e["event_type"] == "task.handoff")
        .unwrap_or_else(|| panic!("missing task.handoff for Flash leaf task: {timeline}"));
    assert_eq!(flash_handoff["payload"]["configured_model"], "gemini-2.5-flash");
    assert_eq!(flash_handoff["payload"]["requested_model"], "flash");
    assert_eq!(flash_handoff["payload"]["effective_model"], "flash");
    assert_eq!(flash_handoff["payload"]["effort"], "medium");

    // Verify CreateConversation actually received flash_lite, gemini-4-neon-high -> pro retry, and flash
    {
        let created_list = create_models.lock().unwrap();
        assert!(created_list.contains(&"flash_lite".to_string()));
        assert!(created_list.contains(&"gemini-4-neon-high".to_string()));
        assert!(created_list.contains(&"pro".to_string()));
        assert!(created_list.contains(&"flash".to_string()));
    }

    // 5. Verify failed decomposition emits complete telemetry in task.decompose_failed
    let fail_goal = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Failing Decompose Task",
            "description": "Triggers GetConversation 500 error",
            "status": "ready",
            "preferred_provider": "antigravity",
            "metadata": { "model": "gemini-4-hydrogen-high", "effort": "xhigh" }
        })),
    )
    .await
    .json();
    let fail_goal_id = fail_goal["id"].as_str().unwrap().to_string();

    let dec_fail = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{fail_goal_id}/decompose"),
        Some(json!({})),
    )
    .await;
    assert_ne!(dec_fail.status, 200, "expected failing decompose status");

    let ws_audit_final = http_request(
        addr,
        "GET",
        &format!("/api/v1/workspaces/{ws_id}/audit?limit=500"),
        None,
    )
    .await
    .json();
    let fail_ev = ws_audit_final
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["task_id"] == fail_goal_id && e["event_type"] == "task.decompose_failed")
        .unwrap_or_else(|| panic!("expected task.decompose_failed event: {ws_audit_final}"));
    assert_eq!(fail_ev["payload"]["configured_model"], "gemini-4-hydrogen-high");
    assert_eq!(fail_ev["payload"]["requested_model"], "gemini-4-hydrogen-high");
    assert_eq!(fail_ev["payload"]["effective_model"], "gemini-4-hydrogen-high");
    assert_eq!(fail_ev["payload"]["fallback_tier"], "pro");
    assert_eq!(fail_ev["payload"]["effort"], "xhigh");
    assert!(fail_ev["payload"]["conversation_id"].as_str().is_some());

    // 6. Verify WebSocket /ws/events live stream also delivered enriched task.handoff & run.step_completed
    let mut ws_frames = Vec::new();
    while let Some(frame) = ws.next_text_frame(Duration::from_millis(300)).await {
        let ev: AuditEvent = serde_json::from_str(&frame).expect("valid AuditEvent JSON over WS");
        ws_frames.push(ev);
    }
    for evt_type in ["task.handoff", "run.step_completed"] {
        let ws_neon = ws_frames
            .iter()
            .find(|e| e.task_id.as_deref() == Some(neon_id.as_str()) && e.event_type == evt_type)
            .unwrap_or_else(|| panic!("WS missed enriched {evt_type} for Neon task"));
        assert_eq!(ws_neon.payload["requested_model"], "gemini-4-neon-high");
        assert_eq!(ws_neon.payload["effective_model"], "gemini-4-neon-resolved");
        assert_eq!(ws_neon.payload["fallback_used"], true);
    }

    mock_ls_handle.abort();
}

#[tokio::test]
async fn e2e_approval_ai_summary_and_continue_with_supplement() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let tmp = TempDirGuard::new("lokiro-e2e-app-sup");
    let repo_dir = tmp.path.clone();
    init_git_repo(&repo_dir);

    let srv = spawn_test_server(&tmp.path.join("lokiro.db"), None).await;
    let addr = srv.addr;

    let ws_res = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "approval-sup-ws",
            "root_path": repo_dir.to_string_lossy(),
            "default_isolation": "git_worktree"
        })),
    )
    .await;
    assert_eq!(ws_res.status, 201, "{}", ws_res.text());
    let ws_id = ws_res.json()["id"].as_str().unwrap().to_string();

    let task_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Implement Feature With Review",
            "description": "Write implementation and tests in isolated worktree",
            "status": "ready",
            "isolation_mode": "git_worktree",
            "approval_policy": "on_complete",
            "preferred_provider": "antigravity"
        })),
    )
    .await;
    assert_eq!(task_res.status, 201, "{}", task_res.text());
    let task_id = task_res.json()["id"].as_str().unwrap().to_string();

    let ls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ls_addr = ls_listener.local_addr().unwrap();
    let seq = Arc::new(AtomicUsize::new(0));
    let recorded_prompts: Arc<std::sync::Mutex<Vec<String>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let conv_summaries: Arc<std::sync::Mutex<std::collections::HashMap<String, String>>> =
        Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));

    let seq_srv = Arc::clone(&seq);
    let rec_srv = Arc::clone(&recorded_prompts);
    let sum_srv = Arc::clone(&conv_summaries);

    let ls_handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = ls_listener.accept().await else {
                break;
            };
            let seq_ref = Arc::clone(&seq_srv);
            let rec_ref = Arc::clone(&rec_srv);
            let sum_ref = Arc::clone(&sum_srv);

            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                let header_end;
                loop {
                    let Ok(n) = sock.read(&mut chunk).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    raw.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = pos + 4;
                        break;
                    }
                }
                let req_headers = String::from_utf8_lossy(&raw[..header_end]).into_owned();
                let content_len = req_headers
                    .lines()
                    .find_map(|line| {
                        let (name, val) = line.split_once(':')?;
                        if name.trim().eq_ignore_ascii_case("content-length") {
                            val.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                while raw.len() < header_end + content_len {
                    let Ok(n) = sock.read(&mut chunk).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&chunk[..n]);
                }
                let req_text = req_headers;
                let body_raw = &raw[header_end..(header_end + content_len).min(raw.len())];
                let body_json: Value = serde_json::from_slice(body_raw).unwrap_or(Value::Null);

                let resp_body = if req_text.contains("CreateConversation") {
                    let idx = seq_ref.fetch_add(1, Ordering::SeqCst) + 1;
                    let cid = format!("conv-sup-{idx}");
                    let prompt_text = body_json["prompt"][0]["text"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    rec_ref.lock().unwrap().push(prompt_text.clone());

                    let summary = if prompt_text.contains("You are reviewing a Lokiro Human-in-the-Loop approval item") {
                        json!({
                            "conclusion": "Pass 1 wrote pass1.txt; edge-case tests still missing.",
                            "highlights": ["Created pass1.txt in task worktree"],
                            "verification": "No automated edge-case tests yet",
                            "risks": ["Missing edge-case test coverage"],
                            "recommendation": "continue",
                            "recommendation_reason": "Ask agent to add edge-case tests"
                        })
                        .to_string()
                    } else if prompt_text.contains("Human Director Revision Feedback") {
                        let workdir = extract_backtick_after(&prompt_text, "Working directory: `")
                            .expect("workdir in pass 2 prompt");
                        assert!(
                            Path::new(&workdir).join("pass1.txt").exists(),
                            "expected pass 2 worktree '{workdir}' to preserve pass1.txt"
                        );
                        std::fs::write(Path::new(&workdir).join("pass2.txt"), "edge tests v2\n")
                            .unwrap();
                        "Added edge-case tests in pass2.txt".to_string()
                    } else if prompt_text.contains("Top-Down planning") {
                        r#"{"subtasks":[]}"#.to_string()
                    } else {
                        let workdir = extract_backtick_after(&prompt_text, "Working directory: `")
                            .expect("workdir in pass 1 prompt");
                        std::fs::write(Path::new(&workdir).join("pass1.txt"), "feature v1\n")
                            .unwrap();
                        "Implemented feature v1 in pass1.txt".to_string()
                    };

                    sum_ref.lock().unwrap().insert(cid.clone(), summary);
                    json!({
                        "conversation": {
                            "id": cid,
                            "state": {
                                "runState": "RUN_STATE_RUNNING",
                                "updateTime": "2026-11-30T00:00:00Z",
                                "summary": "Initial prompt echo"
                            }
                        }
                    })
                } else {
                    let cid = body_json["conversationId"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    let summary = sum_ref
                        .lock()
                        .unwrap()
                        .get(&cid)
                        .cloned()
                        .unwrap_or_default();
                    json!({
                        "conversation": {
                            "id": cid,
                            "state": {
                                "runState": "RUN_STATE_IDLE",
                                "updateTime": "2026-11-30T00:00:05Z",
                                "summary": summary
                            }
                        }
                    })
                };

                let body_str = serde_json::to_string(&resp_body).unwrap();
                let http_resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_str.len(),
                    body_str
                );
                let _ = sock.write_all(http_resp.as_bytes()).await;
            });
        }
    });

    *srv.state.antigravity_conversation_override.write().await = Some(
        lokiro_runtime::AntigravityConversationAdapter::with_endpoint(
            format!("http://{ls_addr}"),
            "csrf-sup",
            None,
        )
        .with_poll_interval(Duration::from_millis(15)),
    );

    // 1. Start live run -> pass 1 executes in worktree -> enters in_review with pending approval
    let run_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [task_id],
            "dispatch_live_agents": true,
            "default_provider": "antigravity",
            "default_model": "flash"
        })),
    )
    .await;
    assert_eq!(run_res.status, 201, "{}", run_res.text());
    let run_id = run_res.json()["run"]["id"].as_str().unwrap().to_string();

    let wait_pending_approval = || async {
        let deadline = Instant::now() + WORKTREE_TEST_TIMEOUT;
        loop {
            let list = http_request(
                addr,
                "GET",
                &format!("/api/v1/workspaces/{ws_id}/approvals?status=pending"),
                None,
            )
            .await
            .json();
            let arr = list.as_array().unwrap();
            if let Some(app) = arr.first() {
                return app.clone();
            }
            assert!(Instant::now() < deadline, "timed out waiting for pending approval");
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    };

    let app1 = wait_pending_approval().await;
    let app1_id = app1["id"].as_str().unwrap().to_string();

    // 2. Call AI summarize endpoint
    let sum_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{app1_id}/summarize"),
        Some(json!({ "provider": "antigravity", "model": "flash", "language": "en" })),
    )
    .await;
    assert_eq!(sum_res.status, 200, "{}", sum_res.text());
    let sum_json = sum_res.json();
    assert_eq!(
        sum_json["summary"]["conclusion"],
        "Pass 1 wrote pass1.txt; edge-case tests still missing."
    );
    assert_eq!(sum_json["summary"]["recommendation"], "continue");
    assert_eq!(
        sum_json["approval"]["payload"]["ai_summary"]["conclusion"],
        "Pass 1 wrote pass1.txt; edge-case tests still missing."
    );

    // Verify summarize-pending skips already-summarized item when force=false
    let batch_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/approvals/summarize-pending"),
        Some(json!({ "force": false })),
    )
    .await;
    assert_eq!(batch_res.status, 200, "{}", batch_res.text());
    assert_eq!(batch_res.json()["skipped_count"], 1);
    assert_eq!(batch_res.json()["summarized"].as_array().unwrap().len(), 0);

    // 3. Resolve with decision="continue" & supplement -> triggers pass 2 reusing existing worktree
    let cont_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{app1_id}/resolve"),
        Some(json!({
            "decision": "continue",
            "supplement": "Please also add edge-case tests",
            "auto_redispatch": true
        })),
    )
    .await;
    assert_eq!(cont_res.status, 200, "{}", cont_res.text());
    assert_eq!(
        cont_res.json()["payload"]["resolution_action"],
        "continue_with_supplement"
    );

    // Wait for new pending approval from pass 2 (guaranteed distinct ID from app1_id)
    let deadline_p2 = Instant::now() + WORKTREE_TEST_TIMEOUT;
    let app2_id = loop {
        let list = http_request(
            addr,
            "GET",
            &format!("/api/v1/workspaces/{ws_id}/approvals?status=pending"),
            None,
        )
        .await
        .json();
        if let Some(found) = list
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"].as_str() != Some(app1_id.as_str()))
        {
            break found["id"].as_str().unwrap().to_string();
        }
        assert!(Instant::now() < deadline_p2, "timed out waiting for pass 2 pending approval");
        tokio::time::sleep(Duration::from_millis(30)).await;
    };

    {
        let prompts = recorded_prompts.lock().unwrap();
        let pass2_prompt = prompts
            .iter()
            .find(|p| p.contains("Human Director Revision Feedback"))
            .expect("expected pass 2 prompt with revision feedback");
        assert!(pass2_prompt.contains("Please also add edge-case tests"));
    }

    // 4. Approve pass 2 -> completes run & merges both pass1.txt and pass2.txt into target repo!
    let approve2 = http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{app2_id}/resolve"),
        Some(json!({ "decision": "approved", "decided_by": "human_director" })),
    )
    .await;
    assert_eq!(approve2.status, 200, "{}", approve2.text());

    let deadline_done = Instant::now() + WORKTREE_TEST_TIMEOUT;
    loop {
        let d = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
            .await
            .json();
        if d["run"]["status"] == "completed" {
            break;
        }
        assert!(Instant::now() < deadline_done, "timed out waiting for completed run: {d}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    if !(repo_dir.join("pass1.txt").exists() && repo_dir.join("pass2.txt").exists()) {
        let evs = http_request(
            addr,
            "GET",
            &format!("/api/v1/workspaces/{ws_id}/audit?limit=100"),
            None,
        )
        .await
        .json();
        panic!(
            "expected merged repo to contain both pass1.txt and pass2.txt (p1={}, p2={}); audit={evs}",
            repo_dir.join("pass1.txt").exists(),
            repo_dir.join("pass2.txt").exists(),
        );
    }

    ls_handle.abort();
}

#[tokio::test]
async fn e2e_waiting_approval_cancel_cascade_and_manual_progress_sync() {
    let tmp = TempDirGuard::new("lokiro-e2e-state-sync");
    let srv = spawn_test_server(&tmp.path.join("lokiro.db"), None).await;
    let addr = srv.addr;

    let ws_id = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "state-sync-ws",
            "root_path": tmp.path.to_string_lossy(),
            "default_isolation": "shared_lock"
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Create parent + agent-authored leaf child (so Stage 1 decompose skips creating extra leaves)
    let parent_id = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Parent Integration",
            "status": "ready",
            "isolation_mode": "shared_lock",
            "approval_policy": "none",
            "write_scope": ["src/parent.rs"]
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let child_id = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{parent_id}/subtasks"),
        Some(json!({
            "title": "Leaf Case",
            "created_by_type": "agent",
            "created_by_id": "planner-1",
            "isolation_mode": "shared_lock",
            "approval_policy": "on_complete",
            "write_scope": ["src/leaf.rs"]
        })),
    )
    .await
    .json()["task"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 1. Start mock run -> leaf enters in_review, run transitions to waiting_approval
    let run1_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [parent_id],
            "dispatch_mock_agents": true
        })),
    )
    .await;
    assert_eq!(run1_res.status, 201, "{}", run1_res.text());
    let run1_id = run1_res.json()["run"]["id"].as_str().unwrap().to_string();

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let d = http_request(addr, "GET", &format!("/api/v1/runs/{run1_id}"), None)
            .await
            .json();
        if d["run"]["status"] == "waiting_approval" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for run1 waiting_approval: {d}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // 2. Cancel run1 while waiting_approval -> expires approvals, cancels steps, resets leaf to ready!
    let cancel_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/runs/{run1_id}/cancel"),
        None,
    )
    .await;
    assert_eq!(cancel_res.status, 200, "{}", cancel_res.text());
    assert_eq!(cancel_res.json()["status"], "cancelled");

    // Resuming cancelled run must be rejected with 409 Conflict
    let resume_err = http_request(
        addr,
        "POST",
        &format!("/api/v1/runs/{run1_id}/resume"),
        None,
    )
    .await;
    assert_eq!(resume_err.status, 409, "{}", resume_err.text());

    let pending_apps = http_request(
        addr,
        "GET",
        &format!("/api/v1/workspaces/{ws_id}/approvals?status=pending"),
        None,
    )
    .await
    .json();
    assert_eq!(pending_apps.as_array().unwrap().len(), 0);

    let leaf_after_cancel = http_request(addr, "GET", &format!("/api/v1/tasks/{child_id}"), None)
        .await
        .json();
    assert_eq!(leaf_after_cancel["status"], "ready");
    assert_eq!(leaf_after_cancel["kanban_column"], "ready");
    assert!(leaf_after_cancel["assigned_agent_id"].is_null());

    // 3. Start run2 (with mock workers) -> wait for leaf waiting_approval ->
    //    manually PATCH leaf to "done" -> expires approval, unlocks Wave 1 parent, mock completes run2!
    let run2_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [parent_id],
            "dispatch_mock_agents": true
        })),
    )
    .await;
    assert_eq!(run2_res.status, 201, "{}", run2_res.text());
    let run2_id = run2_res.json()["run"]["id"].as_str().unwrap().to_string();

    let deadline_w = Instant::now() + Duration::from_secs(10);
    loop {
        let d = http_request(addr, "GET", &format!("/api/v1/runs/{run2_id}"), None)
            .await
            .json();
        if d["run"]["status"] == "waiting_approval" {
            break;
        }
        assert!(
            Instant::now() < deadline_w,
            "timed out waiting for run2 waiting_approval: {d}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let leaf_cur = http_request(addr, "GET", &format!("/api/v1/tasks/{child_id}"), None)
        .await
        .json();
    let patch_res = http_request(
        addr,
        "PATCH",
        &format!("/api/v1/tasks/{child_id}"),
        Some(json!({
            "status": "done",
            "expected_version": leaf_cur["version"].as_i64().unwrap()
        })),
    )
    .await;
    assert_eq!(patch_res.status, 200, "{}", patch_res.text());
    assert_eq!(patch_res.json()["kanban_column"], "done");

    let deadline_done = Instant::now() + Duration::from_secs(10);
    loop {
        let d = http_request(addr, "GET", &format!("/api/v1/runs/{run2_id}"), None)
            .await
            .json();
        if d["run"]["status"] == "completed" {
            break;
        }
        assert!(
            Instant::now() < deadline_done,
            "timed out waiting for run2 completion after manual leaf done: {d}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let parent_done = http_request(addr, "GET", &format!("/api/v1/tasks/{parent_id}"), None)
        .await
        .json();
    assert_eq!(parent_done["status"], "done");
    assert_eq!(parent_done["kanban_column"], "done");
}

// =============================================================================
// Crash / Restart Durability & Recovery E2E Tests
// =============================================================================

#[tokio::test]
async fn restart_recovers_interrupted_decomposition_reattaches_conversation_and_dispatches_children()
{
    use chrono::Utc;
    use lokiro_core::{CompileOptions, DiscoveryPolicy, IsolationMode, TaskAuthorType, TaskNode, Workspace, compile_workflow};
    use lokiro_store::{RunDispatchMode, RunRuntimeState, RuntimeJob, RuntimeJobKind, RuntimeJobStatus};

    let tmp = TempDirGuard::new("lokiro-recover-decomp");
    let repo_dir = tmp.path.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_git_repo(&repo_dir);

    let mock_ls = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_ls_addr = mock_ls.local_addr().unwrap();
    let decomp_polls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let decomp_polls_srv = std::sync::Arc::clone(&decomp_polls);

    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = mock_ls.accept().await else {
                break;
            };
            let polls_c = std::sync::Arc::clone(&decomp_polls_srv);
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                let header_end;
                loop {
                    let Ok(n) = sock.read(&mut chunk).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    raw.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = pos + 4;
                        break;
                    }
                }
                let headers = String::from_utf8_lossy(&raw[..header_end]).into_owned();
                let first_line = headers.lines().next().unwrap_or("").to_string();
                let content_len = headers
                    .lines()
                    .find_map(|line| {
                        let (name, val) = line.split_once(':')?;
                        if name.trim().eq_ignore_ascii_case("content-length") {
                            val.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                while raw.len() < header_end + content_len {
                    let Ok(n) = sock.read(&mut chunk).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&chunk[..n]);
                }
                let body: Value =
                    serde_json::from_slice(&raw[header_end..header_end + content_len])
                        .unwrap_or_default();

                let resp_json = if first_line.contains("CreateConversation") {
                    json!({
                        "conversation": {
                            "id": format!("conv-leaf-{}", Uuid::new_v4()),
                            "state": {
                                "runState": "RUN_STATE_IDLE",
                                "summary": "Executed recovered leaf task",
                                "model": "gemini-3.5-flash"
                            }
                        }
                    })
                } else {
                    let cid = body["conversationId"].as_str().unwrap_or("");
                    if cid == "conv-dec-1" {
                        let p = polls_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        if p == 0 {
                            json!({
                                "conversation": {
                                    "id": "conv-dec-1",
                                    "state": {
                                        "runState": "RUN_STATE_RUNNING",
                                        "model": "gemini-3.5-pro"
                                    }
                                }
                            })
                        } else {
                            let subtasks_json = json!({
                                "subtasks": [
                                    { "title": "Child A", "description": "Do A", "write_scope": ["a/**"] },
                                    { "title": "Child B", "description": "Do B", "write_scope": ["b/**"] }
                                ]
                            })
                            .to_string();
                            json!({
                                "conversation": {
                                    "id": "conv-dec-1",
                                    "state": {
                                        "runState": "RUN_STATE_IDLE",
                                        "summary": subtasks_json,
                                        "model": "gemini-3.5-pro"
                                    }
                                }
                            })
                        }
                    } else {
                        json!({
                            "conversation": {
                                "id": cid,
                                "state": {
                                    "runState": "RUN_STATE_IDLE",
                                    "summary": "Executed leaf"
                                }
                            }
                        })
                    }
                };
                let body_str = resp_json.to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_str.len(),
                    body_str
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let db_path = tmp.path.join("lokiro.db");
    let ws_id = "ws-rec-dec";
    let parent_id = "parent-dec-1";
    let run_id;

    // Persist interrupted run state + active Decompose RuntimeJob before simulated server restart.
    {
        let store = Store::connect_path(&db_path).await.unwrap();
        let now = Utc::now();
        store
            .create_workspace(Workspace {
                id: ws_id.to_string(),
                name: "Recover Decomp".to_string(),
                root_path: repo_dir.to_string_lossy().to_string(),
                description: None,
                default_isolation: IsolationMode::SharedLock,
                antigravity_project_id: None,
                created_at: now,
                updated_at: now,
            })
            .await
            .unwrap();
        let parent = store
            .create_task(TaskNode {
                id: parent_id.to_string(),
                workspace_id: ws_id.to_string(),
                title: "Parent Goal".to_string(),
                description: "Decompose cleanly".to_string(),
                status: TaskStatus::Ready,
                priority: 10,
                isolation_mode: IsolationMode::SharedLock,
                approval_policy: lokiro_core::ApprovalPolicy::None,
                discovery_policy: DiscoveryPolicy::default(),
                write_scope: vec!["src/**".to_string()],
                read_scope: Vec::new(),
                context_doc_ids: Vec::new(),
                assigned_agent_id: None,
                preferred_provider: Some(AgentProvider::Antigravity),
                created_by_type: TaskAuthorType::Human,
                created_by_id: "human_director".to_string(),
                parent_task_id: None,
                kanban_column: "ready".to_string(),
                position_x: 0.0,
                position_y: 0.0,
                version: 1,
                metadata: json!({}),
                created_at: now,
                updated_at: now,
            })
            .await
            .unwrap();
        let plan = compile_workflow(
            std::slice::from_ref(&parent),
            &[],
            &[parent_id.to_string()],
            &CompileOptions {
                entry_task_ids: vec![parent_id.to_string()],
                max_parallel_per_wave: None,
                include_pinned_context: true,
            },
        )
        .unwrap();
        let (run, _, _) = store
            .start_run(ws_id, plan, "human_director")
            .await
            .unwrap();
        run_id = run.id.clone();

        store
            .upsert_run_runtime_state(RunRuntimeState {
                run_id: run_id.clone(),
                workspace_id: ws_id.to_string(),
                dispatch_mode: RunDispatchMode::Live,
                decomposing: true,
                override_provider: None,
                override_model: None,
                override_effort: None,
                recovery_attempts: 0,
                last_error: None,
                updated_at: now,
            })
            .await
            .unwrap();
        store
            .create_runtime_job(RuntimeJob {
                id: "job-dec-1".to_string(),
                workspace_id: ws_id.to_string(),
                run_id: Some(run_id.clone()),
                task_id: parent_id.to_string(),
                job_kind: RuntimeJobKind::Decompose,
                status: RuntimeJobStatus::Running,
                provider: Some(AgentProvider::Antigravity),
                transport: Some(AgentTransport::AntigravityConversation),
                agent_id: Some("planner-antigravity-parent".to_string()),
                conversation_id: Some("conv-dec-1".to_string()),
                model: Some("gemini-3.5-pro".to_string()),
                effort: None,
                attempt_count: 1,
                last_error: None,
                payload_json: json!({ "target_count": 3 }),
                started_at: now,
                updated_at: now,
                finished_at: None,
            })
            .await
            .unwrap();
        store.pool().close().await;
    }

    // Boot fresh server pointing at same DB and wait for automatic startup recovery!
    let store = Store::connect_path(&db_path).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (state, cmd_rx) = AppState::with_port(store, addr.port());
    *state.antigravity_conversation_override.write().await = Some(
        lokiro_runtime::AntigravityConversationAdapter::with_endpoint(
            format!("http://{mock_ls_addr}"),
            "test-csrf-token",
            None,
        )
        .with_poll_interval(Duration::from_millis(15)),
    );
    let _orch = spawn_orchestrator(state.clone(), cmd_rx);
    let app = build_app(state, None, None);
    let _srv = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let evs = http_request(
            addr,
            "GET",
            &format!("/api/v1/workspaces/{ws_id}/audit?run_id={run_id}&limit=100"),
            None,
        )
        .await
        .json();
        let arr = evs.as_array().cloned().unwrap_or_default();
        let saw_dec_completed = arr.iter().any(|e| {
            e["event_type"] == "task.decompose_completed" && e["payload"]["recovered"] == true
        });
        let saw_run_decomp_done = arr.iter().any(|e| e["event_type"] == "run.decomposing_completed");
        let tasks = http_request(addr, "GET", &format!("/api/v1/workspaces/{ws_id}/tasks"), None)
            .await
            .json();
        let child_count = tasks
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["parent_task_id"] == parent_id)
            .count();

        if saw_dec_completed && saw_run_decomp_done && child_count == 2 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for decompose recovery; events={arr:?}, tasks={tasks:?}"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    // Also verify run compiled child waves and progressed past decomposing!
    let detail = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
        .await
        .json();
    let waves = detail["run"]["compiled_plan"]["waves"].as_array().unwrap();
    assert!(
        waves.len() >= 2,
        "expected leaf wave + parent wave after recovery replan: {detail}"
    );
}

#[tokio::test]
async fn restart_preserves_pending_worktree_merge_across_approval() {
    use chrono::Utc;
    use lokiro_core::{
        ApprovalPolicy, CompileOptions, DiscoveryPolicy, IsolationMode, TaskAuthorType, TaskNode,
        Workspace, compile_workflow,
    };
    use lokiro_runtime::WorktreeManager;
    use lokiro_store::{PendingWorktreeMergeRecord, RunDispatchMode, RunRuntimeState};

    let tmp = TempDirGuard::new("lokiro-recover-wt");
    let repo_dir = tmp.path.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_git_repo(&repo_dir);

    let wt_mgr = WorktreeManager::new();
    let head_out = Command::new(resolve_git_binary())
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(&repo_dir)
        .output()
        .unwrap();
    assert!(head_out.status.success());
    let base_branch = String::from_utf8_lossy(&head_out.stdout).trim().to_string();

    let db_path = tmp.path.join("lokiro.db");
    let ws_id = "ws-rec-wt";
    let task_id = "task-wt-1";

    {
        let store = Store::connect_path(&db_path).await.unwrap();
        let now = Utc::now();
        store
            .create_workspace(Workspace {
                id: ws_id.to_string(),
                name: "Recover Worktree".to_string(),
                root_path: repo_dir.to_string_lossy().to_string(),
                description: None,
                default_isolation: IsolationMode::GitWorktree,
                antigravity_project_id: None,
                created_at: now,
                updated_at: now,
            })
            .await
            .unwrap();
        store
            .register_agent(AgentInfo {
                id: "ag-wt-1".to_string(),
                workspace_id: ws_id.to_string(),
                name: "Worker".to_string(),
                provider: AgentProvider::Mock,
                transport: AgentTransport::InProcess,
                status: AgentStatus::Idle,
                capabilities: Vec::new(),
                current_task_id: None,
                last_heartbeat_at: now,
                metadata: json!({}),
                registered_at: now,
            })
            .await
            .unwrap();
        let task = store
            .create_task(TaskNode {
                id: task_id.to_string(),
                workspace_id: ws_id.to_string(),
                title: "WT Task".to_string(),
                description: "Worktree merge test".to_string(),
                status: TaskStatus::Ready,
                priority: 10,
                isolation_mode: IsolationMode::GitWorktree,
                approval_policy: ApprovalPolicy::OnComplete,
                discovery_policy: DiscoveryPolicy::default(),
                write_scope: vec!["recovered_merge.txt".to_string()],
                read_scope: Vec::new(),
                context_doc_ids: Vec::new(),
                assigned_agent_id: None,
                preferred_provider: Some(AgentProvider::Mock),
                created_by_type: TaskAuthorType::Human,
                created_by_id: "human_director".to_string(),
                parent_task_id: None,
                kanban_column: "ready".to_string(),
                position_x: 0.0,
                position_y: 0.0,
                version: 1,
                metadata: json!({}),
                created_at: now,
                updated_at: now,
            })
            .await
            .unwrap();
        let plan = compile_workflow(
            std::slice::from_ref(&task),
            &[],
            &[task_id.to_string()],
            &CompileOptions {
                entry_task_ids: vec![task_id.to_string()],
                max_parallel_per_wave: None,
                include_pinned_context: true,
            },
        )
        .unwrap();
        let (run, _, _) = store
            .start_run(ws_id, plan, "human_director")
            .await
            .unwrap();
        let wt_info = wt_mgr
            .create_worktree(&repo_dir, &run.id, task_id, Some(&base_branch))
            .await
            .unwrap();
        std::fs::write(wt_info.worktree_path.join("recovered_merge.txt"), "merged ok\n").unwrap();
        let add_out = Command::new(resolve_git_binary())
            .args(["add", "-A"])
            .current_dir(&wt_info.worktree_path)
            .output()
            .unwrap();
        assert!(add_out.status.success());
        let commit_out = Command::new(resolve_git_binary())
            .args(["commit", "-m", "feat: commit inside worktree"])
            .current_dir(&wt_info.worktree_path)
            .output()
            .unwrap();
        assert!(commit_out.status.success());

        store
            .upsert_run_runtime_state(RunRuntimeState {
                run_id: run.id.clone(),
                workspace_id: ws_id.to_string(),
                dispatch_mode: RunDispatchMode::Live,
                decomposing: false,
                override_provider: None,
                override_model: None,
                override_effort: None,
                recovery_attempts: 0,
                last_error: None,
                updated_at: now,
            })
            .await
            .unwrap();
        store
            .claim_task_atomic(ws_id, Some(&run.id), task_id, "ag-wt-1", Some(120))
            .await
            .unwrap();
        store
            .submit_task_handoff(
                ws_id,
                Some(&run.id),
                task_id,
                "ag-wt-1",
                "Ready for merge",
                None,
                true,
            )
            .await
            .unwrap();
        store
            .upsert_pending_worktree_merge(PendingWorktreeMergeRecord {
                run_id: run.id.clone(),
                task_id: task_id.to_string(),
                repo_root: wt_info.repo_root.to_string_lossy().to_string(),
                worktree_path: wt_info.worktree_path.to_string_lossy().to_string(),
                branch: wt_info.branch.clone(),
                target_branch: base_branch.clone(),
                created_at: now,
            })
            .await
            .unwrap();
        let apps = store
            .list_approvals(ws_id, Some(ApprovalStatus::Pending))
            .await
            .unwrap();
        assert!(!apps.is_empty());
        store.pool().close().await;
    }

    // Restart fresh server & resolve pending approval -> persisted pending_worktree_merge must execute!
    let srv = spawn_test_server(&db_path, None).await;
    let apps = http_request(
        srv.addr,
        "GET",
        &format!("/api/v1/workspaces/{ws_id}/approvals?status=pending"),
        None,
    )
    .await
    .json();
    let real_app_id = apps[0]["id"].as_str().unwrap().to_string();

    let res = http_request(
        srv.addr,
        "POST",
        &format!("/api/v1/approvals/{real_app_id}/resolve"),
        Some(json!({ "approve": true, "reviewer_id": "human_director" })),
    )
    .await;
    assert_eq!(res.status, 200, "{}", res.text());

    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if repo_dir.join("recovered_merge.txt").exists() {
            break;
        }
        if Instant::now() >= deadline {
            let evs = http_request(
                srv.addr,
                "GET",
                &format!("/api/v1/workspaces/{ws_id}/audit?limit=50"),
                None,
            )
            .await
            .json();
            let pending = srv
                .state
                .store
                .take_pending_worktree_merge(
                    res.json()["run_id"].as_str().unwrap_or(""),
                    task_id,
                )
                .await;
            panic!(
                "timed out waiting for recovered worktree merge; pending_row={pending:?}, audit={evs}"
            );
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("recovered_merge.txt")).unwrap(),
        "merged ok\n"
    );
}

#[tokio::test]
async fn restart_recovers_interrupted_step_and_respects_retry_cap() {
    use chrono::Utc;
    use lokiro_core::{
        ApprovalPolicy, CompileOptions, DiscoveryPolicy, IsolationMode, TaskAuthorType, TaskNode,
        Workspace, compile_workflow,
    };
    use lokiro_store::{RunDispatchMode, RunRuntimeState, RuntimeJob, RuntimeJobKind, RuntimeJobStatus};

    let tmp = TempDirGuard::new("lokiro-recover-step-cap");
    let repo_dir = tmp.path.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_git_repo(&repo_dir);

    let db_path = tmp.path.join("lokiro.db");
    let srv = spawn_test_server(&db_path, None).await;

    let ws_id = "ws-rec-cap";
    let task_id = "task-cap-1";
    let now = Utc::now();
    srv.state
        .store
        .create_workspace(Workspace {
            id: ws_id.to_string(),
            name: "Recover Step Cap".to_string(),
            root_path: repo_dir.to_string_lossy().to_string(),
            description: None,
            default_isolation: IsolationMode::SharedLock,
            antigravity_project_id: None,
            created_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
    srv.state
        .store
        .register_agent(AgentInfo {
            id: "ag-cap-1".to_string(),
            workspace_id: ws_id.to_string(),
            name: "MCP Worker".to_string(),
            provider: AgentProvider::Claude,
            transport: AgentTransport::McpStreamableHttp,
            status: AgentStatus::Idle,
            capabilities: Vec::new(),
            current_task_id: None,
            last_heartbeat_at: now,
            metadata: json!({}),
            registered_at: now,
        })
        .await
        .unwrap();
    let task = srv
        .state
        .store
        .create_task(TaskNode {
            id: task_id.to_string(),
            workspace_id: ws_id.to_string(),
            title: "Interrupted Step".to_string(),
            description: "Should reset once then fail on cap".to_string(),
            status: TaskStatus::Ready,
            priority: 10,
            isolation_mode: IsolationMode::SharedLock,
            approval_policy: ApprovalPolicy::None,
            discovery_policy: DiscoveryPolicy::default(),
            write_scope: vec!["src/**".to_string()],
            read_scope: Vec::new(),
            context_doc_ids: Vec::new(),
            assigned_agent_id: None,
            preferred_provider: Some(AgentProvider::Claude),
            created_by_type: TaskAuthorType::Human,
            created_by_id: "human_director".to_string(),
            parent_task_id: None,
            kanban_column: "ready".to_string(),
            position_x: 0.0,
            position_y: 0.0,
            version: 1,
            metadata: json!({}),
            created_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
    let plan = compile_workflow(
        std::slice::from_ref(&task),
        &[],
        &[task_id.to_string()],
        &CompileOptions {
            entry_task_ids: vec![task_id.to_string()],
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )
    .unwrap();
    let (run, _, _) = srv
        .state
        .store
        .start_run(ws_id, plan, "human_director")
        .await
        .unwrap();
    srv.state
        .store
        .upsert_run_runtime_state(RunRuntimeState {
            run_id: run.id.clone(),
            workspace_id: ws_id.to_string(),
            dispatch_mode: RunDispatchMode::None,
            decomposing: false,
            override_provider: None,
            override_model: None,
            override_effort: None,
            recovery_attempts: 0,
            last_error: None,
            updated_at: now,
        })
        .await
        .unwrap();

    // Attempt 1 interrupted -> recover resets step cleanly to Ready.
    srv.state
        .store
        .claim_task_atomic(ws_id, Some(&run.id), task_id, "ag-cap-1", Some(60))
        .await
        .unwrap();
    srv.state
        .store
        .create_runtime_job(RuntimeJob {
            id: "job-step-1".to_string(),
            workspace_id: ws_id.to_string(),
            run_id: Some(run.id.clone()),
            task_id: task_id.to_string(),
            job_kind: RuntimeJobKind::Step,
            status: RuntimeJobStatus::Running,
            provider: Some(AgentProvider::Claude),
            transport: Some(AgentTransport::McpStreamableHttp),
            agent_id: Some("ag-cap-1".to_string()),
            conversation_id: None,
            model: None,
            effort: None,
            attempt_count: 1,
            last_error: None,
            payload_json: json!({}),
            started_at: now,
            updated_at: now,
            finished_at: None,
        })
        .await
        .unwrap();

    let rec1 = http_request(srv.addr, "POST", &format!("/api/v1/runs/{}/recover", run.id), None).await;
    assert_eq!(rec1.status, 200, "{}", rec1.text());
    assert_eq!(rec1.json()["reset_steps"], 1);
    assert_eq!(
        srv.state.store.get_task(task_id).await.unwrap().status,
        TaskStatus::Ready
    );

    // Attempt 2 interrupted (reaches MAX_RECOVERY_ATTEMPTS = 2) -> recover fails task cleanly.
    srv.state
        .store
        .claim_task_atomic(ws_id, Some(&run.id), task_id, "ag-cap-1", Some(60))
        .await
        .unwrap();
    srv.state
        .store
        .create_runtime_job(RuntimeJob {
            id: "job-step-2".to_string(),
            workspace_id: ws_id.to_string(),
            run_id: Some(run.id.clone()),
            task_id: task_id.to_string(),
            job_kind: RuntimeJobKind::Step,
            status: RuntimeJobStatus::Running,
            provider: Some(AgentProvider::Claude),
            transport: Some(AgentTransport::McpStreamableHttp),
            agent_id: Some("ag-cap-1".to_string()),
            conversation_id: None,
            model: None,
            effort: None,
            attempt_count: 2,
            last_error: None,
            payload_json: json!({}),
            started_at: Utc::now(),
            updated_at: Utc::now(),
            finished_at: None,
        })
        .await
        .unwrap();

    let rec2 = http_request(srv.addr, "POST", &format!("/api/v1/runs/{}/recover", run.id), None).await;
    assert_eq!(rec2.status, 200, "{}", rec2.text());
    assert_eq!(
        srv.state.store.get_task(task_id).await.unwrap().status,
        TaskStatus::Failed
    );
    let evs = srv
        .state
        .store
        .list_timeline(ws_id, Some(&run.id), None, None, Some(100))
        .await
        .unwrap();
    assert!(evs.iter().any(|e| e.event_type == "run.step_recovered"));
}

#[tokio::test]
async fn e2e_multi_leaf_waiting_approval_manual_ready_redispatches_and_delete_advances() {
    let tmp = TempDirGuard::new("lokiro-e2e-multi-wa");
    let srv = spawn_test_server(&tmp.path.join("lokiro.db"), None).await;
    let addr = srv.addr;

    let ws_id = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "multi-wa-ws",
            "root_path": tmp.path.to_string_lossy(),
            "default_isolation": "shared_lock"
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let parent_id = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Parent Rollup",
            "status": "ready",
            "isolation_mode": "shared_lock",
            "approval_policy": "none",
            "write_scope": ["src/parent.rs"]
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let leaf1_id = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{parent_id}/subtasks"),
        Some(json!({
            "title": "Leaf 1",
            "created_by_type": "agent",
            "created_by_id": "planner-1",
            "isolation_mode": "shared_lock",
            "approval_policy": "on_complete",
            "write_scope": ["src/leaf1.rs"]
        })),
    )
    .await
    .json()["task"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let leaf2_id = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{parent_id}/subtasks"),
        Some(json!({
            "title": "Leaf 2",
            "created_by_type": "agent",
            "created_by_id": "planner-1",
            "isolation_mode": "shared_lock",
            "approval_policy": "on_complete",
            "write_scope": ["src/leaf2.rs"]
        })),
    )
    .await
    .json()["task"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let run_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [parent_id],
            "dispatch_mock_agents": true
        })),
    )
    .await;
    assert_eq!(run_res.status, 201, "{}", run_res.text());
    let run_id = run_res.json()["run"]["id"].as_str().unwrap().to_string();

    // 1. Wait until both leaves enter in_review and run enters waiting_approval
    let deadline1 = Instant::now() + Duration::from_secs(10);
    loop {
        let d = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
            .await
            .json();
        if d["run"]["status"] == "waiting_approval" {
            break;
        }
        assert!(
            Instant::now() < deadline1,
            "timed out waiting for initial waiting_approval: {d}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let pending_before = http_request(
        addr,
        "GET",
        &format!("/api/v1/workspaces/{ws_id}/approvals?status=pending"),
        None,
    )
    .await
    .json();
    assert_eq!(pending_before.as_array().unwrap().len(), 2);
    let leaf1_app_id = pending_before
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["task_id"] == leaf1_id)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 2. Manually PATCH Leaf 1 -> ready while Leaf 2 stays in_review.
    //    Run MUST exit waiting_approval -> running, expire old Leaf 1 approval, and
    //    automatically re-dispatch Leaf 1 back into in_review with a NEW pending approval!
    let leaf1_cur = http_request(addr, "GET", &format!("/api/v1/tasks/{leaf1_id}"), None)
        .await
        .json();
    let patch_res = http_request(
        addr,
        "PATCH",
        &format!("/api/v1/tasks/{leaf1_id}"),
        Some(json!({
            "status": "ready",
            "expected_version": leaf1_cur["version"]
        })),
    )
    .await;
    assert_eq!(patch_res.status, 200, "{}", patch_res.text());

    let deadline2 = Instant::now() + Duration::from_secs(10);
    let new_leaf1_app_id: String = loop {
        let pending = http_request(
            addr,
            "GET",
            &format!("/api/v1/workspaces/{ws_id}/approvals?status=pending"),
            None,
        )
        .await
        .json();
        if let Some(found) = pending
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["task_id"] == leaf1_id && a["id"] != leaf1_app_id)
        {
            break found["id"].as_str().unwrap().to_string();
        }
        assert!(
            Instant::now() < deadline2,
            "timed out waiting for Leaf 1 auto re-dispatch after manual Ready: {pending}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };

    // 3. Delete Leaf 2 while in_review -> expires Leaf 2's pending approval!
    let del_res = http_request(addr, "DELETE", &format!("/api/v1/tasks/{leaf2_id}"), None).await;
    assert_eq!(del_res.status, 204, "{}", del_res.text());

    let pending_after_del = http_request(
        addr,
        "GET",
        &format!("/api/v1/workspaces/{ws_id}/approvals?status=pending"),
        None,
    )
    .await
    .json();
    assert_eq!(pending_after_del.as_array().unwrap().len(), 1);
    assert_eq!(pending_after_del[0]["id"], new_leaf1_app_id);

    // 4. Approve Leaf 1 -> advances to Wave 1 parent and completes run!
    let approve_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{new_leaf1_app_id}/resolve"),
        Some(json!({ "decision": "approved", "decision_note": "LGTM" })),
    )
    .await;
    assert_eq!(approve_res.status, 200, "{}", approve_res.text());

    let deadline3 = Instant::now() + Duration::from_secs(10);
    loop {
        let d = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
            .await
            .json();
        if d["run"]["status"] == "completed" {
            break;
        }
        assert!(
            Instant::now() < deadline3,
            "timed out waiting for run completion after delete + approve: {d}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn lease_mgr_stays_in_sync_across_http_and_mcp_mutations() {
    use chrono::Utc;
    use lokiro_mcp::server::LokiroMcpServer;
    use lokiro_mcp::tools::{LeaseAcquireRequestParams, LeaseAcquireResponse};
    use rmcp::handler::server::wrapper::Parameters;

    let store = Store::in_memory().await.unwrap();
    let (state, _cmd_rx) = AppState::new(store.clone());
    let mcp = LokiroMcpServer::new(
        store.clone(),
        state.worktree_mgr.clone(),
        state.lease_mgr.clone(),
    );

    let app = build_app(state.clone(), None, None);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let _server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let ws_id = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "lease-sync-ws",
            "root_path": "/tmp/lease-sync-ws",
            "default_isolation": "shared_lock"
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let create_task = |title: &str, scope: &str| {
        let ws = ws_id.clone();
        let title = title.to_string();
        let scope = scope.to_string();
        async move {
            http_request(
                addr,
                "POST",
                &format!("/api/v1/workspaces/{ws}/tasks"),
                Some(json!({
                    "title": title,
                    "status": "ready",
                    "isolation_mode": "shared_lock",
                    "write_scope": [scope]
                })),
            )
            .await
            .json()
        }
    };

    let t1 = create_task("T1", "src/t1.rs").await;
    let t2 = create_task("T2", "src/t2.rs").await;
    let t3 = create_task("T3", "src/t3.rs").await;
    let t4 = create_task("T4", "src/t4.rs").await;
    let t_reacq = create_task("T-Reacquire", "src/**").await;
    let t1_id = t1["id"].as_str().unwrap().to_string();
    let t2_id = t2["id"].as_str().unwrap().to_string();
    let t3_id = t3["id"].as_str().unwrap().to_string();
    let t4_id = t4["id"].as_str().unwrap().to_string();
    let t_reacq_id = t_reacq["id"].as_str().unwrap().to_string();

    for aid in ["ag-1", "ag-2", "ag-3", "ag-4", "ag-5"] {
        store
            .register_agent(lokiro_core::AgentInfo {
                id: aid.to_string(),
                workspace_id: ws_id.clone(),
                name: aid.to_string(),
                provider: lokiro_core::AgentProvider::Mock,
                transport: lokiro_core::AgentTransport::McpStreamableHttp,
                status: lokiro_core::AgentStatus::Idle,
                capabilities: vec!["code".to_string()],
                current_task_id: None,
                last_heartbeat_at: Utc::now(),
                metadata: json!({}),
                registered_at: Utc::now(),
            })
            .await
            .unwrap();
    }

    let acquire_mcp = |task_id: &str, agent_id: &str, glob: &str, run_id: Option<String>| {
        let mcp = mcp.clone();
        let ws = ws_id.clone();
        let task_id = task_id.to_string();
        let agent_id = agent_id.to_string();
        let glob = glob.to_string();
        async move {
            let res = mcp
                .lease_acquire(Parameters(LeaseAcquireRequestParams {
                    workspace_id: ws,
                    run_id,
                    task_id,
                    agent_id,
                    glob_pattern: glob,
                    exclusive: Some(true),
                    ttl_seconds: Some(300),
                }))
                .await
                .expect("lease_acquire should succeed");
            let text = res.content[0].as_text().unwrap().text.clone();
            let parsed: LeaseAcquireResponse = serde_json::from_str(&text).unwrap();
            parsed.lease
        }
    };

    // 1. Acquire leases via MCP and verify state.lease_mgr holds exact SQLite IDs.
    let l1 = acquire_mcp(&t1_id, "ag-1", "src/t1.rs", None).await;
    let l2 = acquire_mcp(&t2_id, "ag-2", "src/t2.rs", None).await;
    let l3 = acquire_mcp(&t3_id, "ag-3", "src/t3.rs", None).await;
    let mem_ids: Vec<String> = state
        .lease_mgr
        .active_leases(&ws_id, Utc::now())
        .unwrap()
        .into_iter()
        .map(|l| l.id)
        .collect();
    assert!(mem_ids.contains(&l1.id));
    assert!(mem_ids.contains(&l2.id));
    assert!(mem_ids.contains(&l3.id));

    // 2. HTTP DELETE /api/v1/leases/{id} clears state.lease_mgr immediately.
    let del_lease = http_request(addr, "DELETE", &format!("/api/v1/leases/{}", l1.id), None).await;
    assert_eq!(del_lease.status, 204);
    assert!(
        !state
            .lease_mgr
            .active_leases(&ws_id, Utc::now())
            .unwrap()
            .iter()
            .any(|l| l.id == l1.id),
        "DELETE /api/v1/leases must clear in-memory LeaseManager"
    );

    // 3. HTTP PATCH /api/v1/tasks/{id} moving t2 to Done clears state.lease_mgr immediately.
    let patch_t2 = http_request(
        addr,
        "PATCH",
        &format!("/api/v1/tasks/{t2_id}"),
        Some(json!({ "status": "done", "expected_version": t2["version"] })),
    )
    .await;
    assert_eq!(patch_t2.status, 200);
    assert!(
        !state
            .lease_mgr
            .active_leases(&ws_id, Utc::now())
            .unwrap()
            .iter()
            .any(|l| l.task_id == t2_id),
        "PATCH task -> Done must clear in-memory LeaseManager"
    );

    // 4. HTTP DELETE /api/v1/tasks/{id} clears state.lease_mgr immediately.
    let del_t3 = http_request(addr, "DELETE", &format!("/api/v1/tasks/{t3_id}"), None).await;
    assert_eq!(del_t3.status, 204);
    assert!(
        !state
            .lease_mgr
            .active_leases(&ws_id, Utc::now())
            .unwrap()
            .iter()
            .any(|l| l.task_id == t3_id),
        "DELETE task must clear in-memory LeaseManager"
    );

    // 5. Start run on t4, acquire lease (with run_id = None), then cancel run -> lease cleared in both SQLite & LeaseManager.
    let run_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [t4_id],
            "dispatch_mock_agents": false,
            "dispatch_live_agents": false
        })),
    )
    .await;
    assert_eq!(run_res.status, 201, "{}", run_res.text());
    let run_id = run_res.json()["run"]["id"].as_str().unwrap().to_string();
    let l4 = acquire_mcp(&t4_id, "ag-4", "src/t4.rs", None).await;
    assert!(
        state
            .lease_mgr
            .active_leases(&ws_id, Utc::now())
            .unwrap()
            .iter()
            .any(|l| l.id == l4.id)
    );

    let cancel_res = http_request(addr, "POST", &format!("/api/v1/runs/{run_id}/cancel"), None).await;
    assert_eq!(cancel_res.status, 200);
    assert!(
        state
            .lease_mgr
            .active_leases(&ws_id, Utc::now())
            .unwrap()
            .is_empty(),
        "POST /api/v1/runs/{{id}}/cancel must clear all run/step leases from LeaseManager"
    );

    // 6. Verify another agent can immediately acquire an overlapping exclusive lease covering all freed globs!
    let reacquired = acquire_mcp(&t_reacq_id, "ag-5", "src/**", None).await;
    assert_eq!(reacquired.task_id, t_reacq_id);
    assert_eq!(
        state.lease_mgr.active_leases(&ws_id, Utc::now()).unwrap().len(),
        1
    );
}

#[tokio::test]
async fn ws_events_recovers_from_broadcast_lag_and_latest_audit_api() {
    let store = Store::in_memory().await.unwrap();
    let (state, _cmd_rx) = AppState::new(store.clone());

    let app = build_app(state.clone(), None, None);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let _server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let ws_id = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "ws-lag-test",
            "root_path": "/tmp/ws-lag-test",
            "default_isolation": "shared_lock"
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Seed initial event so WS connects with an established after_seq.
    let seed_ev = store
        .append_audit_event(&ws_id, None, None, None, "task.progress", "bot", json!({ "idx": 0 }))
        .await
        .unwrap();

    let mut ws = TestWsClient::connect(
        addr,
        &format!("/ws/events?workspace_id={ws_id}&after_seq={}", seed_ev.seq),
    )
    .await;

    // Burst 320 events (> 256 AUDIT_BROADCAST_CAPACITY) without reading from the socket so
    // the server's broadcast::Receiver hits RecvError::Lagged and must catch up from SQLite.
    let mut expected_seqs = Vec::with_capacity(320);
    for i in 1..=320 {
        let ev = store
            .append_audit_event(
                &ws_id,
                None,
                None,
                None,
                "task.progress",
                "bot",
                json!({ "idx": i }),
            )
            .await
            .unwrap();
        expected_seqs.push(ev.seq);
    }

    // Read all 320 events from the WebSocket — zero events may be permanently dropped!
    let mut received_seqs = Vec::with_capacity(320);
    let deadline = Instant::now() + Duration::from_secs(10);
    while received_seqs.len() < 320 {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out after receiving {}/320 events (last={:?})",
            received_seqs.len(),
            received_seqs.last()
        );
        if let Some(txt) = ws.next_text_frame(remaining.min(Duration::from_secs(2))).await
            && let Ok(ev) = serde_json::from_str::<Value>(&txt)
            && let Some(seq) = ev["seq"].as_i64()
        {
            received_seqs.push(seq);
        }
    }
    assert_eq!(received_seqs, expected_seqs, "WS lag recovery must deliver every missed event in order");

    // Verify HTTP GET /api/v1/workspaces/{id}/audit?latest=true&limit=25 returns the tail window.
    let latest_res = http_request(
        addr,
        "GET",
        &format!("/api/v1/workspaces/{ws_id}/audit?latest=true&limit=25"),
        None,
    )
    .await;
    assert_eq!(latest_res.status, 200);
    let latest_arr = latest_res.json();
    let arr = latest_arr.as_array().unwrap();
    assert_eq!(arr.len(), 25);
    assert_eq!(arr.first().unwrap()["payload"]["idx"], 296);
    assert_eq!(arr.last().unwrap()["payload"]["idx"], 320);
    assert_eq!(arr.last().unwrap()["seq"].as_i64().unwrap(), *expected_seqs.last().unwrap());
}

#[tokio::test]
async fn ws_events_global_stream_and_multibatch_catchup_pagination() {
    let store = Store::in_memory().await.unwrap();
    let (state, _cmd_rx) = AppState::new(store.clone());

    let app = build_app(state.clone(), None, None);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let _server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let ws_a = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "ws-global-a",
            "root_path": "/tmp/ws-global-a",
            "default_isolation": "shared_lock"
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let ws_b = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "ws-global-b",
            "root_path": "/tmp/ws-global-b",
            "default_isolation": "shared_lock"
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let seed = store
        .append_audit_event(&ws_a, None, None, None, "task.progress", "bot", json!({ "idx": 0 }))
        .await
        .unwrap();

    // Connect WITHOUT workspace_id to exercise `list_timeline_all` + >500 multi-batch pagination.
    let mut ws = TestWsClient::connect(addr, &format!("/ws/events?after_seq={}", seed.seq)).await;

    // Emit 560 events alternating across ws_a and ws_b (> 256 broadcast cap AND > 500 catchup batch size).
    let mut expected_seqs = Vec::with_capacity(560);
    for i in 1..=560 {
        let ws_target = if i % 2 == 0 { &ws_b } else { &ws_a };
        let ev = store
            .append_audit_event(
                ws_target,
                None,
                None,
                None,
                "task.progress",
                "bot",
                json!({ "idx": i }),
            )
            .await
            .unwrap();
        expected_seqs.push(ev.seq);
    }

    let mut received_seqs = Vec::with_capacity(560);
    let mut saw_ws_a = false;
    let mut saw_ws_b = false;
    let deadline = Instant::now() + Duration::from_secs(12);
    while received_seqs.len() < 560 {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out after receiving {}/560 global WS events (last={:?})",
            received_seqs.len(),
            received_seqs.last()
        );
        if let Some(txt) = ws.next_text_frame(remaining.min(Duration::from_secs(2))).await
            && let Ok(ev) = serde_json::from_str::<Value>(&txt)
            && let Some(seq) = ev["seq"].as_i64()
        {
            if ev["workspace_id"].as_str() == Some(ws_a.as_str()) {
                saw_ws_a = true;
            }
            if ev["workspace_id"].as_str() == Some(ws_b.as_str()) {
                saw_ws_b = true;
            }
            received_seqs.push(seq);
        }
    }
    assert!(saw_ws_a && saw_ws_b, "global WS stream must deliver events from all workspaces");
    assert_eq!(
        received_seqs, expected_seqs,
        "global WS lag recovery must paginate across >500 events with zero drops or duplicates"
    );
}

#[tokio::test]
async fn e2e_decompose_upgrades_shared_lock_parent_and_enforces_git_worktree_subtasks() {
    let tmp = TempDirGuard::new("lokiro-e2e-wt-decompose");
    let repo_dir = tmp.path.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_git_repo(&repo_dir);

    let srv = spawn_test_server(&tmp.path.join("lokiro.db"), None).await;
    let addr = srv.addr;

    // Default workspace isolation is now git_worktree when omitted
    let ws_res = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "wt-decompose-ws",
            "root_path": repo_dir.to_string_lossy()
        })),
    )
    .await;
    assert_eq!(ws_res.status, 201, "{}", ws_res.text());
    let ws_json = ws_res.json();
    assert_eq!(ws_json["default_isolation"], "git_worktree");
    let ws_id = ws_json["id"].as_str().unwrap().to_string();

    // Even if parent starts explicitly as shared_lock, top-down decomposition on a Git repo upgrades
    // parent and creates all subtasks with git_worktree isolation.
    let parent_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "SharedLock Parent",
            "description": "Should upgrade to git_worktree during decompose",
            "status": "ready",
            "isolation_mode": "shared_lock"
        })),
    )
    .await;
    assert_eq!(parent_res.status, 201, "{}", parent_res.text());
    let parent_id = parent_res.json()["id"].as_str().unwrap().to_string();

    let dec_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{parent_id}/decompose"),
        Some(json!({
            "max_subtasks": 2,
            "use_mock": true
        })),
    )
    .await;
    assert_eq!(dec_res.status, 200, "{}", dec_res.text());
    let dec_json = dec_res.json();
    let created = dec_json["created_tasks"].as_array().unwrap();
    assert_eq!(created.len(), 2);
    for child in created {
        assert_eq!(child["isolation_mode"], "git_worktree");
    }

    let refreshed_parent = http_request(addr, "GET", &format!("/api/v1/tasks/{parent_id}"), None)
        .await
        .json();
    assert_eq!(refreshed_parent["isolation_mode"], "git_worktree");
}

#[tokio::test]
async fn e2e_mock_worktree_conflict_joint_two_agent_resolution_and_merge() {
    let tmp = TempDirGuard::new("lokiro-e2e-joint-mock");
    let repo_dir = tmp.path.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_git_repo(&repo_dir);
    std::fs::write(repo_dir.join("shared.txt"), "base line\n").unwrap();
    let add_out = Command::new(resolve_git_binary())
        .args(["add", "-A"])
        .current_dir(&repo_dir)
        .output()
        .unwrap();
    assert!(add_out.status.success());
    let commit_out = Command::new(resolve_git_binary())
        .args(["commit", "-m", "add shared.txt"])
        .current_dir(&repo_dir)
        .output()
        .unwrap();
    assert!(commit_out.status.success());

    let srv = spawn_test_server(&tmp.path.join("lokiro.db"), None).await;
    let addr = srv.addr;

    let ws_id = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "joint-mock-ws",
            "root_path": repo_dir.to_string_lossy(),
            "default_isolation": "git_worktree"
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Create a human root and two agent leaf subtasks that both modify shared.txt in isolated git worktrees
    let root_id = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Root Goal",
            "status": "ready",
            "isolation_mode": "git_worktree"
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let t_a_id = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{root_id}/subtasks"),
        Some(json!({
            "title": "Task A",
            "description": "Edit shared.txt in worktree A",
            "created_by_type": "agent",
            "created_by_id": "planner",
            "priority": 100,
            "isolation_mode": "git_worktree",
            "approval_policy": "on_complete",
            "write_scope": ["shared.txt"],
            "metadata": {
                "mock_write_file": {
                    "relative_path": "shared.txt",
                    "content": "base line\nline from task A\n"
                }
            }
        })),
    )
    .await
    .json()["task"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let t_b_id = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{root_id}/subtasks"),
        Some(json!({
            "title": "Task B",
            "description": "Edit shared.txt in worktree B",
            "created_by_type": "agent",
            "created_by_id": "planner",
            "priority": 50,
            "isolation_mode": "git_worktree",
            "approval_policy": "on_complete",
            "write_scope": ["shared.txt"],
            "metadata": {
                "mock_write_file": {
                    "relative_path": "shared.txt",
                    "content": "base line\nline from task B\n"
                }
            }
        })),
    )
    .await
    .json()["task"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let run_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [root_id],
            "dispatch_mock_agents": true
        })),
    )
    .await;
    assert_eq!(run_res.status, 201, "{}", run_res.text());
    let run_id = run_res.json()["run"]["id"].as_str().unwrap().to_string();

    // Wait for first TaskCompletion approval, approve it, wait for its merge, then approve the second
    let deadline_1 = Instant::now() + WORKTREE_TEST_TIMEOUT;
    let app_1 = loop {
        let list = http_request(
            addr,
            "GET",
            &format!("/api/v1/workspaces/{ws_id}/approvals?status=pending"),
            None,
        )
        .await
        .json();
        if let Some(first) = list
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["kind"] == "task_completion")
        {
            break first.clone();
        }
        assert!(Instant::now() < deadline_1, "timed out waiting for first pending approval");
        tokio::time::sleep(Duration::from_millis(30)).await;
    };
    let app_1_id = app_1["id"].as_str().unwrap().to_string();
    let first_task_id = app_1["task_id"].as_str().unwrap().to_string();
    let second_task_id = if first_task_id == t_a_id {
        t_b_id.clone()
    } else {
        t_a_id.clone()
    };
    let expected_first_marker = if first_task_id == t_a_id {
        "line from task A"
    } else {
        "line from task B"
    };

    let res_1 = http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{app_1_id}/resolve"),
        Some(json!({ "approve": true, "decided_by": "human_director" })),
    )
    .await;
    assert_eq!(res_1.status, 200, "{}", res_1.text());

    let deadline_merge_1 = Instant::now() + WORKTREE_TEST_TIMEOUT;
    loop {
        let content = std::fs::read_to_string(repo_dir.join("shared.txt")).unwrap();
        if content.contains(expected_first_marker) {
            break;
        }
        assert!(Instant::now() < deadline_merge_1, "timed out waiting for first task merge: {content}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    let deadline_2 = Instant::now() + WORKTREE_TEST_TIMEOUT;
    let app_2_id = loop {
        let list = http_request(
            addr,
            "GET",
            &format!("/api/v1/workspaces/{ws_id}/approvals?status=pending"),
            None,
        )
        .await
        .json();
        if let Some(second) = list.as_array().unwrap().iter().find(|a| {
            a["kind"] == "task_completion" && a["task_id"].as_str() == Some(second_task_id.as_str())
        }) {
            break second["id"].as_str().unwrap().to_string();
        }
        assert!(Instant::now() < deadline_2, "timed out waiting for second pending approval");
        tokio::time::sleep(Duration::from_millis(30)).await;
    };

    // Approve second task -> hits real conflict with first task -> orchestrator runs two-party joint resolution!
    let res_2 = http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{app_2_id}/resolve"),
        Some(json!({ "approve": true, "decided_by": "human_director" })),
    )
    .await;
    assert_eq!(res_2.status, 200, "{}", res_2.text());

    // Wait for run completion and conflict record status == "resolved"
    let deadline_done = Instant::now() + WORKTREE_TEST_TIMEOUT;
    loop {
        let detail = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
            .await
            .json();
        let conflicts = http_request(
            addr,
            "GET",
            &format!("/api/v1/workspaces/{ws_id}/worktree-conflicts?run_id={run_id}"),
            None,
        )
        .await
        .json();
        if detail["run"]["status"] == "completed"
            && conflicts
                .as_array()
                .is_some_and(|c| !c.is_empty() && c[0]["status"] == "resolved")
        {
            break;
        }
        assert!(
            Instant::now() < deadline_done,
            "timed out waiting for joint conflict resolution & run completion: run={detail}, conflicts={conflicts}"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    // Verify merged file contains BOTH changes and zero conflict markers
    let final_text = std::fs::read_to_string(repo_dir.join("shared.txt")).unwrap();
    assert!(final_text.contains("line from task A"), "missing A: {final_text}");
    assert!(final_text.contains("line from task B"), "missing B: {final_text}");
    assert!(!final_text.contains("<<<<<<<"), "found leftover conflict markers: {final_text}");

    // Verify conflict record, channel messages, and audit events
    let conflicts = http_request(
        addr,
        "GET",
        &format!("/api/v1/workspaces/{ws_id}/worktree-conflicts?run_id={run_id}"),
        None,
    )
    .await
    .json();
    let rec = &conflicts.as_array().unwrap()[0];
    assert_eq!(rec["status"], "resolved");
    assert_eq!(rec["incoming_task_id"], second_task_id);
    assert_eq!(rec["counterparty_task_id"], first_task_id);
    assert_eq!(rec["conflicted_files"], json!(["shared.txt"]));
    assert!(rec["resolved_merge_sha"].as_str().is_some());
    let channel_id = rec["conflict_channel_id"].as_str().unwrap();

    let msgs = http_request(
        addr,
        "GET",
        &format!("/api/v1/channels/{channel_id}/messages"),
        None,
    )
    .await
    .json();
    let msg_arr = msgs.as_array().unwrap();
    assert!(
        msg_arr.iter().any(|m| m["task_id"].as_str() == Some(t_a_id.as_str())),
        "expected counterparty Task A agent messages in conflict channel: {msg_arr:?}"
    );
    assert!(
        msg_arr.iter().any(|m| m["task_id"].as_str() == Some(t_b_id.as_str())),
        "expected incoming Task B agent messages in conflict channel: {msg_arr:?}"
    );

    let timeline = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}/timeline"), None)
        .await
        .json();
    let events = timeline.as_array().unwrap();
    assert!(events.iter().any(|e| e["event_type"] == "worktree.merge_conflict"));
    assert!(events.iter().any(|e| e["event_type"] == "worktree.conflict_party_responded"));
    assert!(events.iter().any(|e| e["event_type"] == "worktree.merge_conflict_resolved"));
}

#[tokio::test]
async fn e2e_unresolvable_conflict_escalates_and_succeeds_on_retry() {
    let tmp = TempDirGuard::new("lokiro-e2e-conflict-escalate");
    let repo_dir = tmp.path.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_git_repo(&repo_dir);
    std::fs::write(repo_dir.join("shared.txt"), "base\n").unwrap();
    Command::new(resolve_git_binary())
        .args(["add", "-A"])
        .current_dir(&repo_dir)
        .output()
        .unwrap();
    Command::new(resolve_git_binary())
        .args(["commit", "-m", "add shared.txt"])
        .current_dir(&repo_dir)
        .output()
        .unwrap();

    let srv = spawn_test_server(&tmp.path.join("lokiro.db"), None).await;
    let addr = srv.addr;

    let ws_id = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "escalate-ws",
            "root_path": repo_dir.to_string_lossy(),
            "default_isolation": "git_worktree"
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let root_id = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Root Escalation Goal",
            "status": "ready",
            "isolation_mode": "git_worktree"
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let t_a_id = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{root_id}/subtasks"),
        Some(json!({
            "title": "First Task",
            "created_by_type": "agent",
            "created_by_id": "planner",
            "isolation_mode": "git_worktree",
            "approval_policy": "on_complete",
            "write_scope": ["shared.txt"],
            "metadata": {
                "mock_conflict_fail": true,
                "mock_write_file": { "relative_path": "shared.txt", "content": "base\nfirst\n" }
            }
        })),
    )
    .await
    .json()["task"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let t_b_id = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{root_id}/subtasks"),
        Some(json!({
            "title": "Second Task Failing Conflict",
            "created_by_type": "agent",
            "created_by_id": "planner",
            "isolation_mode": "git_worktree",
            "approval_policy": "on_complete",
            "write_scope": ["shared.txt"],
            "metadata": {
                "mock_conflict_fail": true,
                "mock_write_file": { "relative_path": "shared.txt", "content": "base\nsecond\n" }
            }
        })),
    )
    .await
    .json()["task"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let run_id = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [root_id],
            "dispatch_mock_agents": true
        })),
    )
    .await
    .json()["run"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let deadline_1 = Instant::now() + WORKTREE_TEST_TIMEOUT;
    let app_1 = loop {
        let list = http_request(
            addr,
            "GET",
            &format!("/api/v1/workspaces/{ws_id}/approvals?status=pending"),
            None,
        )
        .await
        .json();
        if let Some(first) = list
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["kind"] == "task_completion")
        {
            break first.clone();
        }
        assert!(Instant::now() < deadline_1);
        tokio::time::sleep(Duration::from_millis(30)).await;
    };
    let app_1_id = app_1["id"].as_str().unwrap().to_string();
    let first_task_id = app_1["task_id"].as_str().unwrap().to_string();
    let second_task_id = if first_task_id == t_a_id {
        t_b_id.clone()
    } else {
        t_a_id.clone()
    };
    let expected_first_marker = if first_task_id == t_a_id { "first" } else { "second" };

    http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{app_1_id}/resolve"),
        Some(json!({ "approve": true })),
    )
    .await;

    let deadline_m1 = Instant::now() + WORKTREE_TEST_TIMEOUT;
    loop {
        let content = std::fs::read_to_string(repo_dir.join("shared.txt")).unwrap();
        if content.contains(expected_first_marker) {
            break;
        }
        assert!(Instant::now() < deadline_m1, "timed out waiting for first merge: {content}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    let deadline_2 = Instant::now() + WORKTREE_TEST_TIMEOUT;
    let app_2_id = loop {
        let list = http_request(
            addr,
            "GET",
            &format!("/api/v1/workspaces/{ws_id}/approvals?status=pending"),
            None,
        )
        .await
        .json();
        if let Some(second) = list.as_array().unwrap().iter().find(|a| {
            a["kind"] == "task_completion" && a["task_id"].as_str() == Some(second_task_id.as_str())
        }) {
            break second["id"].as_str().unwrap().to_string();
        }
        assert!(Instant::now() < deadline_2);
        tokio::time::sleep(Duration::from_millis(30)).await;
    };

    http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{app_2_id}/resolve"),
        Some(json!({ "approve": true })),
    )
    .await;

    // Wait for escalation approval (kind=file_conflict_override) & conflict status=escalated
    let deadline_esc = Instant::now() + WORKTREE_TEST_TIMEOUT;
    let (override_app_id, conflict_id, wt_path) = loop {
        let apps = http_request(
            addr,
            "GET",
            &format!("/api/v1/workspaces/{ws_id}/approvals?status=pending"),
            None,
        )
        .await
        .json();
        let conflicts = http_request(
            addr,
            "GET",
            &format!("/api/v1/workspaces/{ws_id}/worktree-conflicts?run_id={run_id}"),
            None,
        )
        .await
        .json();
        if let Some(ov) = apps
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["kind"] == "file_conflict_override")
            && let Some(c) = conflicts.as_array().unwrap().first()
            && c["status"] == "escalated"
        {
            break (
                ov["id"].as_str().unwrap().to_string(),
                c["id"].as_str().unwrap().to_string(),
                c["worktree_path"].as_str().unwrap().to_string(),
            );
        }
        assert!(Instant::now() < deadline_esc, "timed out waiting for escalation");
        tokio::time::sleep(Duration::from_millis(30)).await;
    };

    // Repo root stays clean and worktree is preserved
    assert!(srv.state.worktree_mgr.list_dirty_paths(&repo_dir).await.is_empty());
    assert!(Path::new(&wt_path).exists());

    // Clear mock_conflict_fail on the incoming conflicting task, then approve FileConflictOverride -> triggers retry and completes!
    let task_in = srv.state.store.get_task(&second_task_id).await.unwrap();
    srv.state
        .store
        .update_task(
            &second_task_id,
            lokiro_store::TaskUpdatePatch {
                metadata: Some(json!({})),
                expected_version: Some(task_in.version),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let ov_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{override_app_id}/resolve"),
        Some(json!({
            "approve": true,
            "decision_note": "Merge both changes keeping first and second"
        })),
    )
    .await;
    assert_eq!(ov_res.status, 200, "{}", ov_res.text());

    let deadline_retry = Instant::now() + WORKTREE_TEST_TIMEOUT;
    loop {
        let conflicts = http_request(
            addr,
            "GET",
            &format!("/api/v1/workspaces/{ws_id}/worktree-conflicts?run_id={run_id}"),
            None,
        )
        .await
        .json();
        let rec = conflicts
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"].as_str() == Some(conflict_id.as_str()))
            .unwrap();
        if rec["status"] == "resolved" {
            break;
        }
        assert!(Instant::now() < deadline_retry, "timed out waiting for retry resolution: {rec}");
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let final_text = std::fs::read_to_string(repo_dir.join("shared.txt")).unwrap();
    assert!(final_text.contains("first") && final_text.contains("second"), "got: {final_text}");
    assert!(!final_text.contains("<<<<<<<"));
}

#[tokio::test]
async fn e2e_live_joint_two_agent_conflict_resolution_via_antigravity_stub() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let tmp = TempDirGuard::new("lokiro-e2e-joint-live");
    let repo_dir = tmp.path.clone();
    init_git_repo(&repo_dir);
    std::fs::write(repo_dir.join("shared.txt"), "header\n").unwrap();
    Command::new(resolve_git_binary())
        .args(["add", "-A"])
        .current_dir(&repo_dir)
        .output()
        .unwrap();
    Command::new(resolve_git_binary())
        .args(["commit", "-m", "add shared.txt"])
        .current_dir(&repo_dir)
        .output()
        .unwrap();

    let srv = spawn_test_server(&tmp.path.join("lokiro.db"), None).await;
    let addr = srv.addr;

    let ws_id = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "joint-live-ws",
            "root_path": repo_dir.to_string_lossy(),
            "default_isolation": "git_worktree"
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let ls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ls_addr = ls_listener.local_addr().unwrap();
    let seq = Arc::new(AtomicUsize::new(0));
    let conv_summaries: Arc<std::sync::Mutex<std::collections::HashMap<String, String>>> =
        Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    let phases_seen: Arc<std::sync::Mutex<Vec<String>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));

    let seq_srv = Arc::clone(&seq);
    let sum_srv = Arc::clone(&conv_summaries);
    let phases_srv = Arc::clone(&phases_seen);

    let ls_handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = ls_listener.accept().await else {
                break;
            };
            let seq_ref = Arc::clone(&seq_srv);
            let sum_ref = Arc::clone(&sum_srv);
            let phases_ref = Arc::clone(&phases_srv);

            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                let header_end;
                loop {
                    let Ok(n) = sock.read(&mut chunk).await else { return; };
                    if n == 0 { return; }
                    raw.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = pos + 4;
                        break;
                    }
                }
                let req_headers = String::from_utf8_lossy(&raw[..header_end]).into_owned();
                let content_len = req_headers
                    .lines()
                    .find_map(|line| {
                        let (name, val) = line.split_once(':')?;
                        if name.trim().eq_ignore_ascii_case("content-length") {
                            val.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                while raw.len() < header_end + content_len {
                    let Ok(n) = sock.read(&mut chunk).await else { return; };
                    if n == 0 { break; }
                    raw.extend_from_slice(&chunk[..n]);
                }
                let body_raw = &raw[header_end..(header_end + content_len).min(raw.len())];
                let body_json: Value = serde_json::from_slice(body_raw).unwrap_or(Value::Null);

                let resp_body = if req_headers.contains("CreateConversation") {
                    let idx = seq_ref.fetch_add(1, Ordering::SeqCst) + 1;
                    let cid = format!("conv-live-conf-{idx}");
                    let prompt_text = body_json["prompt"][0]["text"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();

                    let summary = if prompt_text.contains("Counterparty Agent")
                        && prompt_text.contains("Read-Only Advisory")
                    {
                        phases_ref.lock().unwrap().push("cp_proposal".to_string());
                        "Counterparty Proposal: Keep 'live A' intact.".to_string()
                    } else if prompt_text.contains("Incoming Agent")
                        && prompt_text.contains("Your worktree")
                    {
                        phases_ref.lock().unwrap().push("in_resolve".to_string());
                        // Extract worktree path from "Your worktree `<path>`"
                        if let Some(start) = prompt_text.find("Your worktree `") {
                            let rest = &prompt_text[start + "Your worktree `".len()..];
                            if let Some(end) = rest.find('`') {
                                let wt = PathBuf::from(&rest[..end]);
                                std::fs::write(
                                    wt.join("shared.txt"),
                                    "header\nlive A\nlive B\n",
                                )
                                .unwrap();
                            }
                        }
                        "Resolved shared.txt preserving both live A and live B.".to_string()
                    } else if prompt_text.contains("Counterparty Agent")
                        && prompt_text.contains("Proposed Resolution Diff")
                    {
                        phases_ref.lock().unwrap().push("cp_signoff".to_string());
                        r#"{"approved": true, "feedback": "Both live A and live B preserved cleanly."}"#
                            .to_string()
                    } else {
                        "Generic summary".to_string()
                    };

                    sum_ref.lock().unwrap().insert(cid.clone(), summary);
                    json!({
                        "conversation": {
                            "id": cid,
                            "state": {
                                "runState": "RUN_STATE_RUNNING",
                                "updateTime": "2026-11-30T00:00:00Z",
                                "summary": ""
                            }
                        }
                    })
                } else {
                    let cid = body_json["conversationId"].as_str().unwrap_or("unknown");
                    let summary = sum_ref
                        .lock()
                        .unwrap()
                        .get(cid)
                        .cloned()
                        .unwrap_or_else(|| "Idle".to_string());
                    json!({
                        "conversation": {
                            "id": cid,
                            "state": {
                                "runState": "RUN_STATE_IDLE",
                                "updateTime": "2026-11-30T00:00:05Z",
                                "summary": summary
                            }
                        }
                    })
                };

                let body_str = serde_json::to_string(&resp_body).unwrap();
                let http_resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_str.len(),
                    body_str
                );
                let _ = sock.write_all(http_resp.as_bytes()).await;
            });
        }
    });

    *srv.state.antigravity_conversation_override.write().await = Some(
        lokiro_runtime::AntigravityConversationAdapter::with_endpoint(
            format!("http://{ls_addr}"),
            "csrf-live-conf",
            None,
        )
        .with_poll_interval(Duration::from_millis(15)),
    );

    for aid in ["live-ag-a", "live-ag-b"] {
        srv.state
            .store
            .register_agent(AgentInfo {
                id: aid.to_string(),
                workspace_id: ws_id.clone(),
                name: aid.to_string(),
                provider: AgentProvider::Antigravity,
                transport: AgentTransport::AntigravityConversation,
                status: AgentStatus::Idle,
                capabilities: vec![],
                current_task_id: None,
                last_heartbeat_at: chrono::Utc::now(),
                metadata: json!({}),
                registered_at: chrono::Utc::now(),
            })
            .await
            .unwrap();
    }

    // Create Task A (already merged) & Task B (incoming worktree with conflicting edit), then trigger resolve via FileConflictOverride / merge
    let t_a = srv
        .state
        .store
        .create_task(lokiro_core::TaskNode {
            id: "task-a-live".to_string(),
            workspace_id: ws_id.clone(),
            title: "Live Task A".to_string(),
            description: "First merged live task".to_string(),
            status: TaskStatus::Done,
            priority: 10,
            isolation_mode: lokiro_core::IsolationMode::GitWorktree,
            approval_policy: lokiro_core::ApprovalPolicy::OnComplete,
            discovery_policy: lokiro_core::DiscoveryPolicy::default(),
            write_scope: vec!["shared.txt".to_string()],
            read_scope: vec![],
            context_doc_ids: vec![],
            assigned_agent_id: Some("live-ag-a".to_string()),
            preferred_provider: Some(AgentProvider::Antigravity),
            created_by_type: lokiro_core::TaskAuthorType::Human,
            created_by_id: "human_director".to_string(),
            parent_task_id: None,
            kanban_column: "done".to_string(),
            position_x: 0.0,
            position_y: 0.0,
            version: 1,
            metadata: json!({}),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        })
        .await
        .unwrap();

    let t_b = srv
        .state
        .store
        .create_task(lokiro_core::TaskNode {
            id: "task-b-live".to_string(),
            workspace_id: ws_id.clone(),
            title: "Live Task B".to_string(),
            description: "Conflicting live task".to_string(),
            status: TaskStatus::InReview,
            priority: 10,
            isolation_mode: lokiro_core::IsolationMode::GitWorktree,
            approval_policy: lokiro_core::ApprovalPolicy::OnComplete,
            discovery_policy: lokiro_core::DiscoveryPolicy::default(),
            write_scope: vec!["shared.txt".to_string()],
            read_scope: vec![],
            context_doc_ids: vec![],
            assigned_agent_id: Some("live-ag-b".to_string()),
            preferred_provider: Some(AgentProvider::Antigravity),
            created_by_type: lokiro_core::TaskAuthorType::Human,
            created_by_id: "human_director".to_string(),
            parent_task_id: None,
            kanban_column: "in_review".to_string(),
            position_x: 0.0,
            position_y: 0.0,
            version: 1,
            metadata: json!({}),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        })
        .await
        .unwrap();

    let plan = lokiro_core::compile_workflow(
        &[t_a.clone(), t_b.clone()],
        &[],
        &[t_a.id.clone(), t_b.id.clone()],
        &lokiro_core::CompileOptions {
            entry_task_ids: vec![t_a.id.clone(), t_b.id.clone()],
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )
    .unwrap();
    let (run, _, _) = srv
        .state
        .store
        .start_run(&ws_id, plan, "human_director")
        .await
        .unwrap();

    let base_branch = String::from_utf8_lossy(
        &Command::new(resolve_git_binary())
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .current_dir(&repo_dir)
            .output()
            .unwrap()
            .stdout,
    )
    .trim()
    .to_string();

    // Commit Task A directly to base branch and emit worktree.merged attribution event
    let wt_a = srv
        .state
        .worktree_mgr
        .create_worktree(&repo_dir, &run.id, &t_a.id, Some(&base_branch))
        .await
        .unwrap();
    let wt_b = srv
        .state
        .worktree_mgr
        .create_worktree(&repo_dir, &run.id, &t_b.id, Some(&base_branch))
        .await
        .unwrap();

    std::fs::write(wt_a.worktree_path.join("shared.txt"), "header\nlive A\n").unwrap();
    srv.state
        .worktree_mgr
        .commit_worktree_changes(&wt_a.worktree_path, "feat: live A")
        .await
        .unwrap();
    let merge_a_sha = srv
        .state
        .worktree_mgr
        .merge_worktree_to_base(&repo_dir, &wt_a.branch, &base_branch)
        .await
        .unwrap();
    srv.state
        .worktree_mgr
        .cleanup_worktree(&repo_dir, &wt_a.worktree_path, Some(&wt_a.branch))
        .await
        .unwrap();
    srv.state
        .store
        .append_audit_event(
            &ws_id,
            Some(&run.id),
            Some(&t_a.id),
            Some("live-ag-a"),
            "worktree.merged",
            "system",
            json!({
                "branch": wt_a.branch,
                "target_branch": base_branch,
                "merge_sha": merge_a_sha,
                "agent_id": "live-ag-a",
                "changed_files": ["shared.txt"],
            }),
        )
        .await
        .unwrap();

    std::fs::write(wt_b.worktree_path.join("shared.txt"), "header\nlive B\n").unwrap();
    srv.state
        .worktree_mgr
        .commit_worktree_changes(&wt_b.worktree_path, "feat: live B")
        .await
        .unwrap();

    srv.state
        .store
        .upsert_pending_worktree_merge(lokiro_store::PendingWorktreeMergeRecord {
            run_id: run.id.clone(),
            task_id: t_b.id.clone(),
            repo_root: repo_dir.to_string_lossy().to_string(),
            worktree_path: wt_b.worktree_path.to_string_lossy().to_string(),
            branch: wt_b.branch.clone(),
            target_branch: base_branch.clone(),
            created_at: chrono::Utc::now(),
        })
        .await
        .unwrap();
    let app_b = srv
        .state
        .store
        .create_approval(lokiro_core::ApprovalRequest {
            id: Uuid::new_v4().to_string(),
            workspace_id: ws_id.clone(),
            run_id: Some(run.id.clone()),
            task_id: Some(t_b.id.clone()),
            agent_id: Some("live-ag-b".to_string()),
            kind: ApprovalKind::TaskCompletion,
            title: "Approve Live Task B".to_string(),
            description: "Triggers live joint conflict resolution".to_string(),
            payload: json!({}),
            status: ApprovalStatus::Pending,
            decided_by: None,
            decision_note: None,
            created_at: chrono::Utc::now(),
            decided_at: None,
        })
        .await
        .unwrap();

    let res_b = http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{}/resolve", app_b.id),
        Some(json!({ "approve": true })),
    )
    .await;
    assert_eq!(res_b.status, 200, "{}", res_b.text());

    let deadline = Instant::now() + WORKTREE_TEST_TIMEOUT;
    loop {
        let conflicts = http_request(
            addr,
            "GET",
            &format!("/api/v1/workspaces/{ws_id}/worktree-conflicts?run_id={}", run.id),
            None,
        )
        .await
        .json();
        if conflicts
            .as_array()
            .is_some_and(|c| !c.is_empty() && c[0]["status"] == "resolved")
        {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for live conflict resolution: {conflicts}");
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let seen = phases_seen.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![
            "cp_proposal".to_string(),
            "in_resolve".to_string(),
            "cp_signoff".to_string()
        ]
    );
    let final_text = std::fs::read_to_string(repo_dir.join("shared.txt")).unwrap();
    assert!(final_text.contains("live A") && final_text.contains("live B"), "got: {final_text}");
    assert!(!final_text.contains("<<<<<<<"));

    ls_handle.abort();
}

#[tokio::test]
async fn e2e_live_conflict_skips_phase1_with_handoff_and_incrementally_retries_round2() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let tmp = TempDirGuard::new("lokiro-e2e-incremental-retry");
    let repo_dir = tmp.path.clone();
    init_git_repo(&repo_dir);
    std::fs::write(repo_dir.join("keep_r1.txt"), "base_r1\n").unwrap();
    std::fs::write(repo_dir.join("fix_r2.txt"), "base_r2\n").unwrap();
    Command::new(resolve_git_binary())
        .args(["add", "-A"])
        .current_dir(&repo_dir)
        .output()
        .unwrap();
    Command::new(resolve_git_binary())
        .args(["commit", "-m", "add two files"])
        .current_dir(&repo_dir)
        .output()
        .unwrap();

    let srv = spawn_test_server(&tmp.path.join("lokiro.db"), None).await;
    let addr = srv.addr;

    let ws_id = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "incremental-live-ws",
            "root_path": repo_dir.to_string_lossy(),
            "default_isolation": "git_worktree"
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let ls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ls_addr = ls_listener.local_addr().unwrap();
    let seq = Arc::new(AtomicUsize::new(0));
    let in_round = Arc::new(AtomicUsize::new(0));
    let signoff_round = Arc::new(AtomicUsize::new(0));
    let round2_preserved_r1_edit = Arc::new(AtomicBool::new(false));
    let conv_summaries: Arc<std::sync::Mutex<std::collections::HashMap<String, String>>> =
        Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    let phases_seen: Arc<std::sync::Mutex<Vec<String>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));

    let seq_srv = Arc::clone(&seq);
    let in_round_srv = Arc::clone(&in_round);
    let signoff_round_srv = Arc::clone(&signoff_round);
    let preserved_srv = Arc::clone(&round2_preserved_r1_edit);
    let sum_srv = Arc::clone(&conv_summaries);
    let phases_srv = Arc::clone(&phases_seen);

    let ls_handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = ls_listener.accept().await else {
                break;
            };
            let seq_ref = Arc::clone(&seq_srv);
            let in_round_ref = Arc::clone(&in_round_srv);
            let signoff_round_ref = Arc::clone(&signoff_round_srv);
            let preserved_ref = Arc::clone(&preserved_srv);
            let sum_ref = Arc::clone(&sum_srv);
            let phases_ref = Arc::clone(&phases_srv);

            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                let header_end;
                loop {
                    let Ok(n) = sock.read(&mut chunk).await else { return; };
                    if n == 0 { return; }
                    raw.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = pos + 4;
                        break;
                    }
                }
                let req_headers = String::from_utf8_lossy(&raw[..header_end]).into_owned();
                let content_len = req_headers
                    .lines()
                    .find_map(|line| {
                        let (name, val) = line.split_once(':')?;
                        if name.trim().eq_ignore_ascii_case("content-length") {
                            val.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                while raw.len() < header_end + content_len {
                    let Ok(n) = sock.read(&mut chunk).await else { return; };
                    if n == 0 { break; }
                    raw.extend_from_slice(&chunk[..n]);
                }
                let body_raw = &raw[header_end..(header_end + content_len).min(raw.len())];
                let body_json: Value = serde_json::from_slice(body_raw).unwrap_or(Value::Null);

                let resp_body = if req_headers.contains("CreateConversation") {
                    let idx = seq_ref.fetch_add(1, Ordering::SeqCst) + 1;
                    let cid = format!("conv-incr-{idx}");
                    let prompt_text = body_json["prompt"][0]["text"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();

                    let summary = if prompt_text.contains("Counterparty Agent")
                        && prompt_text.contains("Read-Only Advisory")
                    {
                        phases_ref.lock().unwrap().push("cp_proposal".to_string());
                        "Unexpected live proposal".to_string()
                    } else if prompt_text.contains("Incoming Agent")
                        && prompt_text.contains("Your worktree")
                    {
                        let r = in_round_ref.fetch_add(1, Ordering::SeqCst) + 1;
                        phases_ref.lock().unwrap().push(format!("in_resolve_{r}"));
                        if let Some(start) = prompt_text.find("Your worktree `") {
                            let rest = &prompt_text[start + "Your worktree `".len()..];
                            if let Some(end) = rest.find('`') {
                                let wt = PathBuf::from(&rest[..end]);
                                if r == 1 {
                                    // Round 1: cleanly resolves keep_r1.txt, but omits counterparty line in fix_r2.txt.
                                    std::fs::write(
                                        wt.join("keep_r1.txt"),
                                        "base_r1\nr1 from A\nr1 from B\n",
                                    )
                                    .unwrap();
                                    std::fs::write(wt.join("fix_r2.txt"), "base_r2\nr2 from B\n")
                                        .unwrap();
                                } else {
                                    // Round 2: verify keep_r1.txt STILL has Round 1's resolution (not reset by abort!).
                                    let existing_r1 =
                                        std::fs::read_to_string(wt.join("keep_r1.txt"))
                                            .unwrap_or_default();
                                    if existing_r1 == "base_r1\nr1 from A\nr1 from B\n"
                                        && !existing_r1.contains("<<<<<<<")
                                    {
                                        preserved_ref.store(true, Ordering::SeqCst);
                                    }
                                    // Incrementally fix ONLY fix_r2.txt without rewriting keep_r1.txt.
                                    std::fs::write(
                                        wt.join("fix_r2.txt"),
                                        "base_r2\nr2 from A\nr2 from B\n",
                                    )
                                    .unwrap();
                                }
                            }
                        }
                        format!("Incoming resolution round {r}")
                    } else if prompt_text.contains("Counterparty Agent")
                        && prompt_text.contains("Proposed Resolution Diff")
                    {
                        let r = signoff_round_ref.fetch_add(1, Ordering::SeqCst) + 1;
                        phases_ref.lock().unwrap().push(format!("cp_signoff_{r}"));
                        if r == 1 {
                            r#"{"approved": false, "feedback": "Missing 'r2 from A' in fix_r2.txt; keep keep_r1.txt intact."}"#
                                .to_string()
                        } else {
                            r#"{"approved": true, "feedback": "Incremental Round 2 fix approved."}"#
                                .to_string()
                        }
                    } else {
                        "Generic summary".to_string()
                    };

                    sum_ref.lock().unwrap().insert(cid.clone(), summary);
                    json!({
                        "conversation": {
                            "id": cid,
                            "state": {
                                "runState": "RUN_STATE_RUNNING",
                                "updateTime": "2026-11-30T00:00:00Z",
                                "summary": ""
                            }
                        }
                    })
                } else {
                    let cid = body_json["conversationId"].as_str().unwrap_or("unknown");
                    let summary = sum_ref
                        .lock()
                        .unwrap()
                        .get(cid)
                        .cloned()
                        .unwrap_or_else(|| "Idle".to_string());
                    json!({
                        "conversation": {
                            "id": cid,
                            "state": {
                                "runState": "RUN_STATE_IDLE",
                                "updateTime": "2026-11-30T00:00:05Z",
                                "summary": summary
                            }
                        }
                    })
                };

                let body_str = serde_json::to_string(&resp_body).unwrap();
                let http_resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_str.len(),
                    body_str
                );
                let _ = sock.write_all(http_resp.as_bytes()).await;
            });
        }
    });

    *srv.state.antigravity_conversation_override.write().await = Some(
        lokiro_runtime::AntigravityConversationAdapter::with_endpoint(
            format!("http://{ls_addr}"),
            "csrf-incr",
            None,
        )
        .with_poll_interval(Duration::from_millis(15)),
    );

    for aid in ["incr-ag-a", "incr-ag-b"] {
        srv.state
            .store
            .register_agent(AgentInfo {
                id: aid.to_string(),
                workspace_id: ws_id.clone(),
                name: aid.to_string(),
                provider: AgentProvider::Antigravity,
                transport: AgentTransport::AntigravityConversation,
                status: AgentStatus::Idle,
                capabilities: vec![],
                current_task_id: None,
                last_heartbeat_at: chrono::Utc::now(),
                metadata: json!({}),
                registered_at: chrono::Utc::now(),
            })
            .await
            .unwrap();
    }

    let t_a = srv
        .state
        .store
        .create_task(lokiro_core::TaskNode {
            id: "task-a-incr".to_string(),
            workspace_id: ws_id.clone(),
            title: "Incr Task A".to_string(),
            description: "Merged task with handoff context".to_string(),
            status: TaskStatus::Ready,
            priority: 10,
            isolation_mode: lokiro_core::IsolationMode::GitWorktree,
            approval_policy: lokiro_core::ApprovalPolicy::None,
            discovery_policy: lokiro_core::DiscoveryPolicy::default(),
            write_scope: vec!["keep_r1.txt".to_string(), "fix_r2.txt".to_string()],
            read_scope: vec![],
            context_doc_ids: vec![],
            assigned_agent_id: Some("incr-ag-a".to_string()),
            preferred_provider: Some(AgentProvider::Antigravity),
            created_by_type: lokiro_core::TaskAuthorType::Human,
            created_by_id: "human_director".to_string(),
            parent_task_id: None,
            kanban_column: "ready".to_string(),
            position_x: 0.0,
            position_y: 0.0,
            version: 1,
            metadata: json!({}),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        })
        .await
        .unwrap();

    let t_b = srv
        .state
        .store
        .create_task(lokiro_core::TaskNode {
            id: "task-b-incr".to_string(),
            workspace_id: ws_id.clone(),
            title: "Incr Task B".to_string(),
            description: "Incoming task needing incremental retry".to_string(),
            status: TaskStatus::InReview,
            priority: 10,
            isolation_mode: lokiro_core::IsolationMode::GitWorktree,
            approval_policy: lokiro_core::ApprovalPolicy::OnComplete,
            discovery_policy: lokiro_core::DiscoveryPolicy::default(),
            write_scope: vec!["keep_r1.txt".to_string(), "fix_r2.txt".to_string()],
            read_scope: vec![],
            context_doc_ids: vec![],
            assigned_agent_id: Some("incr-ag-b".to_string()),
            preferred_provider: Some(AgentProvider::Antigravity),
            created_by_type: lokiro_core::TaskAuthorType::Human,
            created_by_id: "human_director".to_string(),
            parent_task_id: None,
            kanban_column: "in_review".to_string(),
            position_x: 0.0,
            position_y: 0.0,
            version: 1,
            metadata: json!({}),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        })
        .await
        .unwrap();

    let plan = lokiro_core::compile_workflow(
        &[t_a.clone(), t_b.clone()],
        &[],
        &[t_a.id.clone(), t_b.id.clone()],
        &lokiro_core::CompileOptions {
            entry_task_ids: vec![t_a.id.clone(), t_b.id.clone()],
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )
    .unwrap();
    let (run, _, _) = srv
        .state
        .store
        .start_run(&ws_id, plan, "human_director")
        .await
        .unwrap();

    // Claim & submit handoff for Task A so its `run_steps` row has persisted handoff_summary + diff_summary.
    srv.state
        .store
        .claim_task_atomic(&ws_id, Some(&run.id), &t_a.id, "incr-ag-a", Some(60))
        .await
        .unwrap();
    srv.state
        .store
        .submit_task_handoff(
            &ws_id,
            Some(&run.id),
            &t_a.id,
            "incr-ag-a",
            "Must preserve 'r1 from A' in keep_r1.txt and 'r2 from A' in fix_r2.txt.",
            Some("diff --git a/keep_r1.txt b/keep_r1.txt\n+r1 from A\n+r2 from A"),
            false,
        )
        .await
        .unwrap();

    let base_branch = String::from_utf8_lossy(
        &Command::new(resolve_git_binary())
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .current_dir(&repo_dir)
            .output()
            .unwrap()
            .stdout,
    )
    .trim()
    .to_string();

    let wt_a = srv
        .state
        .worktree_mgr
        .create_worktree(&repo_dir, &run.id, &t_a.id, Some(&base_branch))
        .await
        .unwrap();
    let wt_b = srv
        .state
        .worktree_mgr
        .create_worktree(&repo_dir, &run.id, &t_b.id, Some(&base_branch))
        .await
        .unwrap();

    std::fs::write(wt_a.worktree_path.join("keep_r1.txt"), "base_r1\nr1 from A\n").unwrap();
    std::fs::write(wt_a.worktree_path.join("fix_r2.txt"), "base_r2\nr2 from A\n").unwrap();
    srv.state
        .worktree_mgr
        .commit_worktree_changes(&wt_a.worktree_path, "feat: A edits both files")
        .await
        .unwrap();
    let merge_a_sha = srv
        .state
        .worktree_mgr
        .merge_worktree_to_base(&repo_dir, &wt_a.branch, &base_branch)
        .await
        .unwrap();
    srv.state
        .worktree_mgr
        .cleanup_worktree(&repo_dir, &wt_a.worktree_path, Some(&wt_a.branch))
        .await
        .unwrap();
    srv.state
        .store
        .append_audit_event(
            &ws_id,
            Some(&run.id),
            Some(&t_a.id),
            Some("incr-ag-a"),
            "worktree.merged",
            "system",
            json!({
                "branch": wt_a.branch,
                "target_branch": base_branch,
                "merge_sha": merge_a_sha,
                "agent_id": "incr-ag-a",
                "changed_files": ["keep_r1.txt", "fix_r2.txt"],
            }),
        )
        .await
        .unwrap();

    std::fs::write(wt_b.worktree_path.join("keep_r1.txt"), "base_r1\nr1 from B\n").unwrap();
    std::fs::write(wt_b.worktree_path.join("fix_r2.txt"), "base_r2\nr2 from B\n").unwrap();
    srv.state
        .worktree_mgr
        .commit_worktree_changes(&wt_b.worktree_path, "feat: B edits both files")
        .await
        .unwrap();

    srv.state
        .store
        .upsert_pending_worktree_merge(lokiro_store::PendingWorktreeMergeRecord {
            run_id: run.id.clone(),
            task_id: t_b.id.clone(),
            repo_root: repo_dir.to_string_lossy().to_string(),
            worktree_path: wt_b.worktree_path.to_string_lossy().to_string(),
            branch: wt_b.branch.clone(),
            target_branch: base_branch.clone(),
            created_at: chrono::Utc::now(),
        })
        .await
        .unwrap();
    let app_b = srv
        .state
        .store
        .create_approval(lokiro_core::ApprovalRequest {
            id: Uuid::new_v4().to_string(),
            workspace_id: ws_id.clone(),
            run_id: Some(run.id.clone()),
            task_id: Some(t_b.id.clone()),
            agent_id: Some("incr-ag-b".to_string()),
            kind: ApprovalKind::TaskCompletion,
            title: "Approve Incr Task B".to_string(),
            description: "Triggers optimized live joint conflict resolution".to_string(),
            payload: json!({}),
            status: ApprovalStatus::Pending,
            decided_by: None,
            decision_note: None,
            created_at: chrono::Utc::now(),
            decided_at: None,
        })
        .await
        .unwrap();

    let res_b = http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{}/resolve", app_b.id),
        Some(json!({ "approve": true })),
    )
    .await;
    assert_eq!(res_b.status, 200, "{}", res_b.text());

    let deadline = Instant::now() + WORKTREE_TEST_TIMEOUT;
    let channel_id = loop {
        let conflicts = http_request(
            addr,
            "GET",
            &format!("/api/v1/workspaces/{ws_id}/worktree-conflicts?run_id={}", run.id),
            None,
        )
        .await
        .json();
        if conflicts
            .as_array()
            .is_some_and(|c| !c.is_empty() && c[0]["status"] == "resolved")
        {
            break conflicts[0]["conflict_channel_id"]
                .as_str()
                .unwrap()
                .to_string();
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for incremental conflict resolution: {conflicts}"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    };

    // 1. Phase 1 live LLM turn was skipped because Task A already had handoff/diff context.
    let seen = phases_seen.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![
            "in_resolve_1".to_string(),
            "cp_signoff_1".to_string(),
            "in_resolve_2".to_string(),
            "cp_signoff_2".to_string(),
        ]
    );

    // 2. Round 2 preserved Round 1's clean keep_r1.txt edit in the worktree (no abort wipe!).
    assert!(
        round2_preserved_r1_edit.load(Ordering::SeqCst),
        "Round 2 should preserve Round 1's resolved keep_r1.txt for incremental repair"
    );

    // 3. Conflict channel contains the synthesized preservation constraints from Task A's handoff.
    let msgs = srv
        .state
        .store
        .list_discussion_messages(&channel_id, None, Some(50))
        .await
        .unwrap();
    assert!(
        msgs.iter()
            .any(|m| m.content.contains("[Structured Preservation Constraints]")),
        "expected synthesized preservation constraints in conflict channel: {msgs:?}"
    );

    // 4. Both files merged cleanly with both parties' edits preserved.
    let final_r1 = std::fs::read_to_string(repo_dir.join("keep_r1.txt")).unwrap();
    let final_r2 = std::fs::read_to_string(repo_dir.join("fix_r2.txt")).unwrap();
    assert!(final_r1.contains("r1 from A") && final_r1.contains("r1 from B"));
    assert!(final_r2.contains("r2 from A") && final_r2.contains("r2 from B"));
    assert!(!final_r1.contains("<<<<<<<") && !final_r2.contains("<<<<<<<"));

    ls_handle.abort();
}

#[tokio::test]
async fn e2e_workspace_path_resolution_tasks_by_path_and_isolated_sessions() {
    let tmp = TempDirGuard::new("ws-sessions-e2e");
    let db_path = tmp.path.join("lokiro.db");
    let srv = spawn_test_server(&db_path, None).await;
    let addr = srv.addr;

    // 1. Resolve workspace with Windows backslashes -> 201 Created, normalized path & basename name
    let r1 = http_request(
        addr,
        "POST",
        "/api/v1/workspaces/resolve",
        Some(json!({
            "root_path": r"D:\dir\proj",
            "description": "Primary repo"
        })),
    )
    .await;
    assert_eq!(r1.status, 201, "{}", r1.text());
    let j1 = r1.json();
    assert_eq!(j1["created"], true);
    assert_eq!(j1["normalized_root_path"], "D:/dir/proj");
    assert_eq!(j1["workspace"]["name"], "proj");
    assert_eq!(j1["workspace"]["root_path"], "D:/dir/proj");
    let ws1_id = j1["workspace"]["id"].as_str().unwrap().to_string();

    // 2. Same working path written differently (lowercase drive, forward slashes, trailing slash, \\?\)
    for variant in ["d:/dir/proj/", r"\\?\d:\DIR\.\sub\..\proj\"] {
        let r_same = http_request(
            addr,
            "POST",
            "/api/v1/workspaces/resolve",
            Some(json!({ "root_path": variant })),
        )
        .await;
        assert_eq!(r_same.status, 200, "variant {variant}: {}", r_same.text());
        let js = r_same.json();
        assert_eq!(js["created"], false);
        assert_eq!(js["workspace"]["id"], ws1_id);
    }

    // 3. POST /api/v1/workspaces preserves 409 Conflict by default, and reuses when resolve_existing=true
    let conflict = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "dup-proj",
            "root_path": "d:/dir/proj/"
        })),
    )
    .await;
    assert_eq!(conflict.status, 409, "{}", conflict.text());

    let reused = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "dup-proj",
            "root_path": "d:/dir/proj/",
            "resolve_existing": true
        })),
    )
    .await;
    assert_eq!(reused.status, 200, "{}", reused.text());
    assert_eq!(reused.json()["id"], ws1_id);

    // 4. POST /api/v1/tasks/by-path groups same-path tasks into ws1 and isolates a different path into ws2
    let t1_res = http_request(
        addr,
        "POST",
        "/api/v1/tasks/by-path",
        Some(json!({
            "working_path": r"D:\dir\proj\",
            "title": "Task A1",
            "description": "First task in proj",
            "status": "ready"
        })),
    )
    .await;
    assert_eq!(t1_res.status, 201, "{}", t1_res.text());
    let t1_json = t1_res.json();
    assert_eq!(t1_json["workspace_created"], false);
    assert_eq!(t1_json["workspace"]["id"], ws1_id);
    assert_eq!(t1_json["task"]["workspace_id"], ws1_id);
    let t1_id = t1_json["task"]["id"].as_str().unwrap().to_string();

    let t2_res = http_request(
        addr,
        "POST",
        "/api/v1/tasks/by-path",
        Some(json!({
            "working_path": "d:/dir/proj",
            "title": "Task A2 Done",
            "status": "done"
        })),
    )
    .await;
    assert_eq!(t2_res.status, 201, "{}", t2_res.text());
    assert_eq!(t2_res.json()["workspace"]["id"], ws1_id);

    let t3_res = http_request(
        addr,
        "POST",
        "/api/v1/tasks/by-path",
        Some(json!({
            "working_path": "/tmp/other-service/",
            "title": "Task B1",
            "status": "in_review"
        })),
    )
    .await;
    assert_eq!(t3_res.status, 201, "{}", t3_res.text());
    let t3_json = t3_res.json();
    assert_eq!(t3_json["workspace_created"], true);
    assert_eq!(t3_json["workspace"]["name"], "other-service");
    assert_eq!(t3_json["workspace"]["root_path"], "/tmp/other-service");
    let ws2_id = t3_json["workspace"]["id"].as_str().unwrap().to_string();
    assert_ne!(ws2_id, ws1_id);
    let t3_id = t3_json["task"]["id"].as_str().unwrap().to_string();

    // 5. GET /api/v1/workspaces/sessions aggregates both workspaces cleanly
    let sessions_res = http_request(addr, "GET", "/api/v1/workspaces/sessions", None).await;
    assert_eq!(sessions_res.status, 200, "{}", sessions_res.text());
    let groups = sessions_res.json()["workspaces"].as_array().unwrap().clone();
    assert_eq!(groups.len(), 2);

    let g1 = groups
        .iter()
        .find(|g| g["workspace"]["id"] == ws1_id)
        .expect("ws1 group missing");
    assert_eq!(g1["normalized_root_path"], "D:/dir/proj");
    assert_eq!(g1["task_counts"]["total"], 2);
    assert_eq!(g1["task_counts"]["done"], 1);
    assert_eq!(g1["tasks"].as_array().unwrap().len(), 2);

    let g2 = groups
        .iter()
        .find(|g| g["workspace"]["id"] == ws2_id)
        .expect("ws2 group missing");
    assert_eq!(g2["task_counts"]["total"], 1);
    assert_eq!(g2["task_counts"]["in_review"], 1);

    // Filter out done tasks while keeping counts intact
    let filtered = http_request(
        addr,
        "GET",
        "/api/v1/workspaces/sessions?include_done=false&limit_per_workspace=1",
        None,
    )
    .await
    .json();
    let fg1 = filtered["workspaces"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["workspace"]["id"] == ws1_id)
        .unwrap();
    assert_eq!(fg1["task_counts"]["total"], 2);
    assert_eq!(fg1["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(fg1["tasks"][0]["task"]["id"], t1_id);

    // 6. POST /api/v1/tasks/{id}/session/message auto-creates task:<id> channel & emits audit
    let msg_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{t1_id}/session/message"),
        Some(json!({
            "content": "Please prioritize unit test coverage.",
            "sender_name": "Lead Architect"
        })),
    )
    .await;
    assert_eq!(msg_res.status, 201, "{}", msg_res.text());
    let msg_json = msg_res.json();
    let ch1_id = msg_json["channel"]["id"].as_str().unwrap().to_string();
    assert_eq!(msg_json["channel"]["workspace_id"], ws1_id);
    assert_eq!(msg_json["channel"]["name"], format!("task:{t1_id}"));
    assert_eq!(msg_json["message"]["sender_type"], "human_director");
    assert_eq!(msg_json["message"]["sender_name"], "Lead Architect");
    assert_eq!(msg_json["message"]["task_id"], t1_id);

    // Cross-workspace channel posting must be rejected with 403 PolicyViolation
    let cross_ws = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{t3_id}/session/message"),
        Some(json!({
            "content": "Attempt cross-workspace leak",
            "channel_id": ch1_id
        })),
    )
    .await;
    assert_eq!(cross_ws.status, 403, "{}", cross_ws.text());

    // 7. GET /api/v1/tasks/{id}/session aggregates workspace, channels, messages & events
    let detail_res = http_request(addr, "GET", &format!("/api/v1/tasks/{t1_id}/session"), None).await;
    assert_eq!(detail_res.status, 200, "{}", detail_res.text());
    let detail = detail_res.json();
    assert_eq!(detail["workspace"]["id"], ws1_id);
    assert_eq!(detail["task"]["id"], t1_id);
    assert_eq!(detail["channels"].as_array().unwrap().len(), 1);
    assert_eq!(detail["messages"].as_array().unwrap().len(), 1);
    assert_eq!(
        detail["messages"][0]["content"],
        "Please prioritize unit test coverage."
    );
    assert!(
        detail["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|ev| ev["event_type"] == "discussion.message_posted"),
        "expected discussion.message_posted audit event in task session detail"
    );
}

#[tokio::test]
async fn delete_parent_task_cascades_children_and_cleans_runtime_resources() {
    use chrono::Utc;
    use lokiro_core::{
        ApprovalPolicy, ApprovalRequest, CompileOptions, DiscoveryPolicy, EdgeKind, IsolationMode,
        TaskAuthorType, TaskEdge, TaskNode, Workspace, compile_workflow,
    };
    use lokiro_store::PendingWorktreeMergeRecord;

    let tmp = TempDirGuard::new("lokiro-e2e-cascade-del");
    let repo_dir = tmp.path.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_git_repo(&repo_dir);

    let head_out = Command::new(resolve_git_binary())
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(&repo_dir)
        .output()
        .unwrap();
    assert!(head_out.status.success());
    let base_branch = String::from_utf8_lossy(&head_out.stdout).trim().to_string();

    let store = Store::in_memory().await.unwrap();
    let (state, _cmd_rx) = AppState::new(store.clone());

    let app = build_app(state.clone(), None, None);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let _server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let now = Utc::now();
    let ws_id = "ws-e2e-cascade";
    store
        .create_workspace(Workspace {
            id: ws_id.to_string(),
            name: "Cascade Delete E2E".to_string(),
            root_path: repo_dir.to_string_lossy().to_string(),
            description: None,
            default_isolation: IsolationMode::SharedLock,
            antigravity_project_id: None,
            created_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
    store
        .register_agent(AgentInfo {
            id: "ag-e2e-child".to_string(),
            workspace_id: ws_id.to_string(),
            name: "Child Worker".to_string(),
            provider: AgentProvider::Codex,
            transport: AgentTransport::McpStreamableHttp,
            status: AgentStatus::Idle,
            capabilities: Vec::new(),
            current_task_id: None,
            last_heartbeat_at: now,
            metadata: json!({}),
            registered_at: now,
        })
        .await
        .unwrap();

    let make_node = |id: &str, parent_task_id: Option<&str>, scope: &[&str]| TaskNode {
        id: id.to_string(),
        workspace_id: ws_id.to_string(),
        title: format!("Task {id}"),
        description: String::new(),
        status: TaskStatus::Ready,
        priority: 10,
        isolation_mode: IsolationMode::SharedLock,
        approval_policy: ApprovalPolicy::None,
        discovery_policy: DiscoveryPolicy::default(),
        write_scope: scope.iter().map(|s| s.to_string()).collect(),
        read_scope: Vec::new(),
        context_doc_ids: Vec::new(),
        assigned_agent_id: None,
        preferred_provider: None,
        created_by_type: TaskAuthorType::Human,
        created_by_id: "human_director".to_string(),
        parent_task_id: parent_task_id.map(ToString::to_string),
        kanban_column: "ready".to_string(),
        position_x: 0.0,
        position_y: 0.0,
        version: 1,
        metadata: json!({}),
        created_at: now,
        updated_at: now,
    };

    let parent = make_node("e2e-parent", None, &["src/parent.rs"]);
    let child = make_node("e2e-child", Some("e2e-parent"), &["src/child.rs"]);
    let grandchild = make_node("e2e-grandchild", Some("e2e-child"), &["src/grandchild.rs"]);
    let unrelated = make_node("e2e-unrelated", None, &["src/other.rs"]);
    for t in [parent, child, grandchild, unrelated] {
        store.create_task(t).await.unwrap();
    }

    for (eid, from, to) in [
        ("edge-p-c", "e2e-parent", "e2e-child"),
        ("edge-c-gc", "e2e-child", "e2e-grandchild"),
    ] {
        store
            .create_edge(TaskEdge {
                id: eid.to_string(),
                workspace_id: ws_id.to_string(),
                from_task_id: from.to_string(),
                to_task_id: to.to_string(),
                kind: EdgeKind::HardDependency,
                condition: None,
                created_at: now,
            })
            .await
            .unwrap();
    }

    let all_tasks = store.list_tasks(ws_id, None).await.unwrap();
    let all_edges = store.list_edges(ws_id).await.unwrap();
    let plan = compile_workflow(
        &all_tasks,
        &all_edges,
        &["e2e-parent".to_string()],
        &CompileOptions {
            entry_task_ids: vec!["e2e-parent".to_string()],
            max_parallel_per_wave: None,
            include_pinned_context: false,
        },
    )
    .unwrap();
    let (run, _, _) = store
        .start_run(ws_id, plan, "human_director")
        .await
        .unwrap();

    // 1. Claim grandchild and mirror its active lease into AppState's in-memory LeaseManager.
    let claimed = store
        .claim_task_atomic(
            ws_id,
            Some(&run.id),
            "e2e-grandchild",
            "ag-e2e-child",
            Some(120),
        )
        .await
        .unwrap();
    state.track_leases(&claimed.leases);
    assert_eq!(
        state.lease_mgr.active_leases(ws_id, Utc::now()).unwrap().len(),
        1
    );

    // 2. Register a pending approval for grandchild + runtime approval oneshot channel.
    let runtime_app = store
        .create_approval(ApprovalRequest {
            id: "app-e2e-grandchild".to_string(),
            workspace_id: ws_id.to_string(),
            run_id: Some(run.id.clone()),
            task_id: Some("e2e-grandchild".to_string()),
            agent_id: Some("ag-e2e-child".to_string()),
            kind: ApprovalKind::CommandExecution,
            title: "Run child command".to_string(),
            description: String::new(),
            payload: json!({}),
            status: ApprovalStatus::Pending,
            decided_by: None,
            decision_note: None,
            created_at: now,
            decided_at: None,
        })
        .await
        .unwrap();
    let (approval_tx, approval_rx) = tokio::sync::oneshot::channel();
    state
        .register_runtime_approval(runtime_app.id.clone(), approval_tx)
        .await;

    // 3. Populate in_flight_steps with deleted child + grandchild AND an unrelated surviving task.
    {
        let mut in_flight = state.in_flight_steps.lock().await;
        in_flight.insert((run.id.clone(), "e2e-child".to_string()));
        in_flight.insert((run.id.clone(), "e2e-grandchild".to_string()));
        in_flight.insert((run.id.clone(), "e2e-unrelated".to_string()));
    }

    // 4. Create a real Git worktree on disk for e2e-child and persist PendingWorktreeMergeRecord.
    let wt_info = state
        .worktree_mgr
        .create_worktree(&repo_dir, &run.id, "e2e-child", Some(&base_branch))
        .await
        .unwrap();
    assert!(wt_info.worktree_path.exists());
    store
        .upsert_pending_worktree_merge(PendingWorktreeMergeRecord {
            run_id: run.id.clone(),
            task_id: "e2e-child".to_string(),
            repo_root: wt_info.repo_root.to_string_lossy().to_string(),
            worktree_path: wt_info.worktree_path.to_string_lossy().to_string(),
            branch: wt_info.branch.clone(),
            target_branch: base_branch.clone(),
            created_at: now,
        })
        .await
        .unwrap();

    // Execute HTTP DELETE on parent task.
    let del_res = http_request(addr, "DELETE", "/api/v1/tasks/e2e-parent", None).await;
    assert_eq!(del_res.status, 204, "{}", del_res.text());

    // Parent, child, and grandchild must all be deleted; unrelated task survives.
    for deleted_id in ["e2e-parent", "e2e-child", "e2e-grandchild"] {
        let get_res = http_request(addr, "GET", &format!("/api/v1/tasks/{deleted_id}"), None).await;
        assert_eq!(get_res.status, 404, "expected {deleted_id} to be deleted");
    }
    let keep_res = http_request(addr, "GET", "/api/v1/tasks/e2e-unrelated", None).await;
    assert_eq!(keep_res.status, 200, "{}", keep_res.text());

    // In-memory LeaseManager must have immediately released grandchild's lease.
    assert!(
        state
            .lease_mgr
            .active_leases(ws_id, Utc::now())
            .unwrap()
            .is_empty(),
        "child/grandchild leases must be released from LeaseManager immediately"
    );

    // Grandchild's approval must be expired in SQLite and declined over the runtime channel.
    assert_eq!(
        store.get_approval(&runtime_app.id).await.unwrap().status,
        ApprovalStatus::Expired
    );
    let decision = tokio::time::timeout(Duration::from_secs(2), approval_rx)
        .await
        .expect("runtime approval must resolve promptly")
        .expect("runtime approval sender must not be dropped without decision");
    assert_eq!(decision, ApprovalDecision::Decline);

    // in_flight_steps must drop deleted child/grandchild entries while preserving unrelated task.
    {
        let in_flight = state.in_flight_steps.lock().await;
        assert!(!in_flight.contains(&(run.id.clone(), "e2e-child".to_string())));
        assert!(!in_flight.contains(&(run.id.clone(), "e2e-grandchild".to_string())));
        assert!(in_flight.contains(&(run.id.clone(), "e2e-unrelated".to_string())));
    }

    // Pending worktree directory on disk must be cleaned up and record removed.
    assert!(
        !wt_info.worktree_path.exists(),
        "orphaned child worktree directory must be removed from disk"
    );
    assert!(store
        .take_pending_worktree_merge(&run.id, "e2e-child")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn e2e_parent_rollup_after_child_conflict_auto_completes_both_handoff_paths() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let tmp = TempDirGuard::new("lokiro-e2e-parent-rollup");
    let repo_dir = tmp.path.clone();
    init_git_repo(&repo_dir);
    std::fs::write(repo_dir.join("shared.txt"), "base\n").unwrap();
    Command::new(resolve_git_binary())
        .args(["add", "-A"])
        .current_dir(&repo_dir)
        .output()
        .unwrap();
    Command::new(resolve_git_binary())
        .args(["commit", "-m", "initial shared.txt"])
        .current_dir(&repo_dir)
        .output()
        .unwrap();

    let srv = spawn_test_server(&tmp.path.join("lokiro.db"), None).await;
    let addr = srv.addr;

    let ws_id = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "parent-rollup-ws",
            "root_path": repo_dir.to_string_lossy(),
            "default_isolation": "git_worktree"
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let ls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ls_addr = ls_listener.local_addr().unwrap();
    let seq = Arc::new(AtomicUsize::new(0));
    let conv_summaries: Arc<std::sync::Mutex<std::collections::HashMap<String, String>>> =
        Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    let captured_prompts: Arc<std::sync::Mutex<Vec<String>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let store_for_stub = srv.state.store.clone();
    let ws_id_for_stub = ws_id.clone();

    let seq_srv = Arc::clone(&seq);
    let sum_srv = Arc::clone(&conv_summaries);
    let prompts_srv = Arc::clone(&captured_prompts);

    let ls_handle = tokio::spawn(async move {
        fn extract_backtick_after(haystack: &str, prefix: &str) -> Option<String> {
            let start = haystack.find(prefix)?;
            let rest = &haystack[start + prefix.len()..];
            let end = rest.find('`')?;
            Some(rest[..end].to_string())
        }

        loop {
            let Ok((mut sock, _)) = ls_listener.accept().await else {
                break;
            };
            let seq_ref = Arc::clone(&seq_srv);
            let sum_ref = Arc::clone(&sum_srv);
            let prompts_ref = Arc::clone(&prompts_srv);
            let store_ref = store_for_stub.clone();
            let ws_ref = ws_id_for_stub.clone();

            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                let header_end;
                loop {
                    let Ok(n) = sock.read(&mut chunk).await else { return; };
                    if n == 0 { return; }
                    raw.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = pos + 4;
                        break;
                    }
                }
                let req_headers = String::from_utf8_lossy(&raw[..header_end]).into_owned();
                let content_len = req_headers
                    .lines()
                    .find_map(|line| {
                        let (name, val) = line.split_once(':')?;
                        if name.trim().eq_ignore_ascii_case("content-length") {
                            val.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                while raw.len() < header_end + content_len {
                    let Ok(n) = sock.read(&mut chunk).await else { return; };
                    if n == 0 { break; }
                    raw.extend_from_slice(&chunk[..n]);
                }
                let body_raw = &raw[header_end..(header_end + content_len).min(raw.len())];
                let body_json: Value = serde_json::from_slice(body_raw).unwrap_or(Value::Null);

                let resp_body = if req_headers.contains("CreateConversation") {
                    let idx = seq_ref.fetch_add(1, Ordering::SeqCst) + 1;
                    let cid = format!("conv-rollup-{idx}");
                    let prompt_text = body_json["prompt"][0]["text"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    prompts_ref.lock().unwrap().push(prompt_text.clone());

                    let summary = if prompt_text.contains("Incoming Agent")
                        && prompt_text.contains("Your worktree `")
                    {
                        if let Some(wt_str) =
                            extract_backtick_after(&prompt_text, "Your worktree `")
                        {
                            std::fs::write(
                                PathBuf::from(&wt_str).join("shared.txt"),
                                "base\nalpha\nbeta\n",
                            )
                            .unwrap();
                        }
                        "Resolved shared.txt preserving alpha and beta.".to_string()
                    } else if prompt_text.contains("Counterparty Agent")
                        && prompt_text.contains("Proposed Resolution Diff")
                    {
                        r#"{"approved": true, "feedback": "Both alpha and beta preserved cleanly."}"#
                            .to_string()
                    } else if prompt_text.contains("Title: Child Alpha") {
                        if let Some(wd) =
                            extract_backtick_after(&prompt_text, "Working directory: `")
                        {
                            std::fs::write(PathBuf::from(wd).join("shared.txt"), "base\nalpha\n")
                                .unwrap();
                        }
                        "Child Alpha wrote alpha.".to_string()
                    } else if prompt_text.contains("Title: Child Beta") {
                        if let Some(wd) =
                            extract_backtick_after(&prompt_text, "Working directory: `")
                        {
                            std::fs::write(PathBuf::from(wd).join("shared.txt"), "base\nbeta\n")
                                .unwrap();
                        }
                        "Child Beta wrote beta.".to_string()
                    } else if prompt_text.contains("Title: Parent Auto Non-Self") {
                        if let Some(wd) =
                            extract_backtick_after(&prompt_text, "Working directory: `")
                        {
                            let p = PathBuf::from(wd);
                            let existing =
                                std::fs::read_to_string(p.join("shared.txt")).unwrap_or_default();
                            std::fs::write(
                                p.join("shared.txt"),
                                format!("{existing}parent_verified\n"),
                            )
                            .unwrap();
                            std::fs::write(p.join("integration.txt"), "parent_rollup_ok\n")
                                .unwrap();
                        }
                        "Parent verified child conflict integration and committed fixes."
                            .to_string()
                    } else if prompt_text.contains("Title: Child Gamma") {
                        if let Some(wd) =
                            extract_backtick_after(&prompt_text, "Working directory: `")
                        {
                            std::fs::write(PathBuf::from(wd).join("gamma.txt"), "gamma\n")
                                .unwrap();
                        }
                        "Child Gamma completed.".to_string()
                    } else if prompt_text.contains("Title: Parent Auto Self-Handoff") {
                        if let Some(wd) =
                            extract_backtick_after(&prompt_text, "Working directory: `")
                        {
                            std::fs::write(
                                PathBuf::from(wd).join("parent_self_fix.txt"),
                                "self-handoff commit\n",
                            )
                            .unwrap();
                        }
                        // Simulate agent calling MCP `task_submit_handoff` mid-turn BEFORE
                        // `GetConversation` reaches `RUN_STATE_IDLE`!
                        if let (Some(tid), Some(rid), Some(aid)) = (
                            extract_backtick_after(&prompt_text, "Lokiro workflow task `"),
                            extract_backtick_after(&prompt_text, "(Run `"),
                            extract_backtick_after(&prompt_text, ", Agent `"),
                        ) {
                            let _ = store_ref
                                .submit_task_handoff(
                                    &ws_ref,
                                    Some(&rid),
                                    &tid,
                                    &aid,
                                    "Parent self-handoff summary",
                                    None,
                                    false,
                                )
                                .await;
                        }
                        "Parent self-handoff completed.".to_string()
                    } else {
                        "Completed.".to_string()
                    };

                    sum_ref.lock().unwrap().insert(cid.clone(), summary);
                    json!({
                        "conversation": {
                            "id": cid,
                            "state": {
                                "runState": "RUN_STATE_RUNNING",
                                "updateTime": "2026-12-01T00:00:00Z",
                                "summary": ""
                            }
                        }
                    })
                } else {
                    let cid = body_json["conversationId"].as_str().unwrap_or("unknown");
                    let summary = sum_ref
                        .lock()
                        .unwrap()
                        .get(cid)
                        .cloned()
                        .unwrap_or_else(|| "Idle".to_string());
                    json!({
                        "conversation": {
                            "id": cid,
                            "state": {
                                "runState": "RUN_STATE_IDLE",
                                "updateTime": "2026-12-01T00:00:05Z",
                                "summary": summary
                            }
                        }
                    })
                };

                let body_str = serde_json::to_string(&resp_body).unwrap();
                let http_resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_str.len(),
                    body_str
                );
                let _ = sock.write_all(http_resp.as_bytes()).await;
            });
        }
    });

    *srv.state.antigravity_conversation_override.write().await = Some(
        lokiro_runtime::AntigravityConversationAdapter::with_endpoint(
            format!("http://{ls_addr}"),
            "csrf-parent-rollup",
            None,
        )
        .with_poll_interval(Duration::from_millis(15)),
    );

    // --- Path A: Non-self-handoff parent roll-up after two conflicting children ---
    let parent1_id = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Parent Auto Non-Self",
            "description": "Integrate conflicting child edits and verify",
            "status": "ready",
            "isolation_mode": "git_worktree",
            "approval_policy": "none",
            "preferred_provider": "antigravity",
            "metadata": { "shared_conversation": false }
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    for (title, scope) in [("Child Alpha", "shared.txt"), ("Child Beta", "shared.txt")] {
        let res = http_request(
            addr,
            "POST",
            &format!("/api/v1/tasks/{parent1_id}/subtasks"),
            Some(json!({
                "title": title,
                "description": format!("Implement {title}"),
                "created_by_type": "agent",
                "created_by_id": "planner",
                "isolation_mode": "git_worktree",
                "approval_policy": "on_complete",
                "preferred_provider": "antigravity",
                "write_scope": [scope],
                "metadata": { "shared_conversation": false }
            })),
        )
        .await;
        assert_eq!(res.status, 201, "{}", res.text());
    }

    let run1_id = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [parent1_id],
            "dispatch_live_agents": true
        })),
    )
    .await
    .json()["run"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Wait until both Wave 0 children reach pending task_completion approvals.
    let deadline_w0 = Instant::now() + WORKTREE_TEST_TIMEOUT;
    let leaf_apps: Vec<Value> = loop {
        let apps = http_request(
            addr,
            "GET",
            &format!("/api/v1/workspaces/{ws_id}/approvals?status=pending"),
            None,
        )
        .await
        .json();
        let matching: Vec<Value> = apps
            .as_array()
            .unwrap()
            .iter()
            .filter(|a| {
                a["kind"] == "task_completion" && a["run_id"].as_str() == Some(run1_id.as_str())
            })
            .cloned()
            .collect();
        if matching.len() == 2 {
            break matching;
        }
        assert!(
            Instant::now() < deadline_w0,
            "timed out waiting for 2 leaf approvals, got {matching:?}"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    };

    // Approve first child and wait for it to merge to main so second child deterministically conflicts.
    let first_app_id = leaf_apps[0]["id"].as_str().unwrap();
    let res_a1 = http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{first_app_id}/resolve"),
        Some(json!({ "approve": true })),
    )
    .await;
    assert_eq!(res_a1.status, 200, "{}", res_a1.text());

    let deadline_m1 = Instant::now() + WORKTREE_TEST_TIMEOUT;
    loop {
        let content = std::fs::read_to_string(repo_dir.join("shared.txt")).unwrap();
        if content.contains("alpha") || content.contains("beta") {
            break;
        }
        assert!(Instant::now() < deadline_m1, "timed out waiting for child 1 merge");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    // Approve second child -> triggers live joint conflict resolution -> unlocks Parent 1 -> auto-completes!
    let second_app_id = leaf_apps[1]["id"].as_str().unwrap();
    let res_a2 = http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{second_app_id}/resolve"),
        Some(json!({ "approve": true })),
    )
    .await;
    assert_eq!(res_a2.status, 200, "{}", res_a2.text());

    let deadline_r1 = Instant::now() + WORKTREE_TEST_TIMEOUT;
    loop {
        let run = http_request(addr, "GET", &format!("/api/v1/runs/{run1_id}"), None)
            .await
            .json();
        if run["run"]["status"] == "completed" {
            break;
        }
        assert!(
            Instant::now() < deadline_r1,
            "timed out waiting for run1 auto-completion, status={}",
            run["run"]["status"]
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let p1 = srv.state.store.get_task(&parent1_id).await.unwrap();
    assert_eq!(p1.status, TaskStatus::Done);
    let shared_after_r1 = std::fs::read_to_string(repo_dir.join("shared.txt")).unwrap();
    assert!(shared_after_r1.contains("alpha"), "got: {shared_after_r1}");
    assert!(shared_after_r1.contains("beta"), "got: {shared_after_r1}");
    assert!(
        shared_after_r1.contains("parent_verified"),
        "expected parent integration commit on main, got: {shared_after_r1}"
    );
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("integration.txt")).unwrap(),
        "parent_rollup_ok\n"
    );

    // Verify Parent 1 prompt included roll-up & conflict integration context and autonomous contract,
    // and conflict Phase 2 prompt included explicit full worktree path & single-turn instruction.
    {
        let prompts = captured_prompts.lock().unwrap();
        let parent_prompt = prompts
            .iter()
            .find(|p| p.contains("Title: Parent Auto Non-Self"))
            .expect("parent1 prompt captured");
        assert!(parent_prompt.contains("## Parent Roll-Up & Conflict Integration Context"));
        assert!(parent_prompt.contains("Child Alpha"));
        assert!(parent_prompt.contains("Child Beta"));
        assert!(parent_prompt.contains("Child Worktree Merge Conflicts"));
        assert!(parent_prompt.contains("DO NOT pause to ask the user questions"));
        assert!(parent_prompt.contains("ALWAYS call `task_submit_handoff"));

        let conflict_prompt = prompts
            .iter()
            .find(|p| p.contains("Incoming Agent") && p.contains("Your worktree `"))
            .expect("conflict phase 2 prompt captured");
        assert!(conflict_prompt.contains("Conflicted File Paths"));
        assert!(conflict_prompt.contains("shared.txt"));
        assert!(conflict_prompt.contains("autonomously in a single turn"));
    }

    // Verify conflict turn relayed conversation state / progress events to audit timeline.
    let timeline_r1 = srv
        .state
        .store
        .list_timeline(&ws_id, Some(&run1_id), None, None, Some(200))
        .await
        .unwrap();
    assert!(
        timeline_r1.iter().any(|ev| {
            ev.event_type == "task.conversation_state"
                && ev.payload.get("phase").and_then(Value::as_str) == Some("conflict_resolution")
        }),
        "expected conflict_resolution task.conversation_state audit event"
    );

    // --- Path B: Self-handoff parent roll-up (calls task_submit_handoff mid-turn) ---
    let parent2_id = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Parent Auto Self-Handoff",
            "description": "Self-handoff parent with worktree commit",
            "status": "ready",
            "isolation_mode": "git_worktree",
            "approval_policy": "none",
            "preferred_provider": "antigravity",
            "metadata": { "shared_conversation": false }
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let gamma_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{parent2_id}/subtasks"),
        Some(json!({
            "title": "Child Gamma",
            "description": "Single leaf child",
            "created_by_type": "agent",
            "created_by_id": "planner",
            "isolation_mode": "git_worktree",
            "approval_policy": "on_complete",
            "preferred_provider": "antigravity",
            "write_scope": ["gamma.txt"],
            "metadata": { "shared_conversation": false }
        })),
    )
    .await;
    assert_eq!(gamma_res.status, 201, "{}", gamma_res.text());

    let run2_id = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [parent2_id],
            "dispatch_live_agents": true
        })),
    )
    .await
    .json()["run"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let deadline_g = Instant::now() + WORKTREE_TEST_TIMEOUT;
    let gamma_app_id = loop {
        let apps = http_request(
            addr,
            "GET",
            &format!("/api/v1/workspaces/{ws_id}/approvals?status=pending"),
            None,
        )
        .await
        .json();
        if let Some(a) = apps.as_array().unwrap().iter().find(|a| {
            a["kind"] == "task_completion" && a["run_id"].as_str() == Some(run2_id.as_str())
        }) {
            break a["id"].as_str().unwrap().to_string();
        }
        assert!(Instant::now() < deadline_g, "timed out waiting for gamma approval");
        tokio::time::sleep(Duration::from_millis(30)).await;
    };

    let res_g = http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{gamma_app_id}/resolve"),
        Some(json!({ "approve": true })),
    )
    .await;
    assert_eq!(res_g.status, 200, "{}", res_g.text());

    let deadline_r2 = Instant::now() + WORKTREE_TEST_TIMEOUT;
    loop {
        let run = http_request(addr, "GET", &format!("/api/v1/runs/{run2_id}"), None)
            .await
            .json();
        if run["run"]["status"] == "completed"
            && repo_dir.join("parent_self_fix.txt").exists()
        {
            break;
        }
        assert!(
            Instant::now() < deadline_r2,
            "timed out waiting for run2 self-handoff completion & merge, status={}",
            run["run"]["status"]
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    assert_eq!(
        srv.state.store.get_task(&parent2_id).await.unwrap().status,
        TaskStatus::Done
    );
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("parent_self_fix.txt")).unwrap(),
        "self-handoff commit\n"
    );

    ls_handle.abort();
}

#[tokio::test]
async fn e2e_retry_worktree_conflict_endpoint_settles_override_approval_and_unlocks_parent_once() {
    let tmp = TempDirGuard::new("lokiro-e2e-retry-settles");
    let repo_dir = tmp.path.clone();
    init_git_repo(&repo_dir);
    std::fs::write(repo_dir.join("shared.txt"), "base\n").unwrap();
    Command::new(resolve_git_binary())
        .args(["add", "-A"])
        .current_dir(&repo_dir)
        .output()
        .unwrap();
    Command::new(resolve_git_binary())
        .args(["commit", "-m", "initial shared.txt"])
        .current_dir(&repo_dir)
        .output()
        .unwrap();

    let srv = spawn_test_server(&tmp.path.join("lokiro.db"), None).await;
    let addr = srv.addr;

    let ws_id = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "retry-settle-ws",
            "root_path": repo_dir.to_string_lossy(),
            "default_isolation": "git_worktree"
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let root_id = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Root Retry Settle",
            "status": "ready",
            "isolation_mode": "git_worktree",
            "approval_policy": "none"
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let t_a_id = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{root_id}/subtasks"),
        Some(json!({
            "title": "Retry Child A",
            "created_by_type": "agent",
            "created_by_id": "planner",
            "isolation_mode": "git_worktree",
            "approval_policy": "on_complete",
            "write_scope": ["shared.txt"],
            "metadata": {
                "mock_conflict_fail": true,
                "mock_write_file": { "relative_path": "shared.txt", "content": "base\nchild_a\n" }
            }
        })),
    )
    .await
    .json()["task"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let t_b_id = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{root_id}/subtasks"),
        Some(json!({
            "title": "Retry Child B",
            "created_by_type": "agent",
            "created_by_id": "planner",
            "isolation_mode": "git_worktree",
            "approval_policy": "on_complete",
            "write_scope": ["shared.txt"],
            "metadata": {
                "mock_conflict_fail": true,
                "mock_write_file": { "relative_path": "shared.txt", "content": "base\nchild_b\n" }
            }
        })),
    )
    .await
    .json()["task"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let run_id = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [root_id],
            "dispatch_mock_agents": true
        })),
    )
    .await
    .json()["run"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Approve first child -> merges cleanly.
    let deadline_1 = Instant::now() + WORKTREE_TEST_TIMEOUT;
    let app_1 = loop {
        let list = http_request(
            addr,
            "GET",
            &format!("/api/v1/workspaces/{ws_id}/approvals?status=pending"),
            None,
        )
        .await
        .json();
        if let Some(first) = list
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["kind"] == "task_completion")
        {
            break first.clone();
        }
        assert!(Instant::now() < deadline_1);
        tokio::time::sleep(Duration::from_millis(30)).await;
    };
    let app_1_id = app_1["id"].as_str().unwrap().to_string();
    let first_task_id = app_1["task_id"].as_str().unwrap().to_string();
    let second_task_id = if first_task_id == t_a_id {
        t_b_id.clone()
    } else {
        t_a_id.clone()
    };
    let expected_first_marker = if first_task_id == t_a_id {
        "child_a"
    } else {
        "child_b"
    };

    http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{app_1_id}/resolve"),
        Some(json!({ "approve": true })),
    )
    .await;

    let deadline_m1 = Instant::now() + WORKTREE_TEST_TIMEOUT;
    loop {
        let content = std::fs::read_to_string(repo_dir.join("shared.txt")).unwrap();
        if content.contains(expected_first_marker) {
            break;
        }
        assert!(Instant::now() < deadline_m1);
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    // Approve second child -> escalates conflict & creates pending FileConflictOverride approval.
    let deadline_2 = Instant::now() + WORKTREE_TEST_TIMEOUT;
    let app_2_id = loop {
        let list = http_request(
            addr,
            "GET",
            &format!("/api/v1/workspaces/{ws_id}/approvals?status=pending"),
            None,
        )
        .await
        .json();
        if let Some(second) = list.as_array().unwrap().iter().find(|a| {
            a["kind"] == "task_completion" && a["task_id"].as_str() == Some(second_task_id.as_str())
        }) {
            break second["id"].as_str().unwrap().to_string();
        }
        assert!(Instant::now() < deadline_2);
        tokio::time::sleep(Duration::from_millis(30)).await;
    };

    http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{app_2_id}/resolve"),
        Some(json!({ "approve": true })),
    )
    .await;

    let deadline_esc = Instant::now() + WORKTREE_TEST_TIMEOUT;
    let (override_app_id, conflict_id) = loop {
        let apps = http_request(
            addr,
            "GET",
            &format!("/api/v1/workspaces/{ws_id}/approvals?status=pending"),
            None,
        )
        .await
        .json();
        let conflicts = http_request(
            addr,
            "GET",
            &format!("/api/v1/workspaces/{ws_id}/worktree-conflicts?run_id={run_id}"),
            None,
        )
        .await
        .json();
        if let Some(ov) = apps
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["kind"] == "file_conflict_override")
            && let Some(c) = conflicts.as_array().unwrap().first()
            && c["status"] == "escalated"
        {
            break (
                ov["id"].as_str().unwrap().to_string(),
                c["id"].as_str().unwrap().to_string(),
            );
        }
        assert!(Instant::now() < deadline_esc, "timed out waiting for escalation");
        tokio::time::sleep(Duration::from_millis(30)).await;
    };

    // Parent must remain Blocked while conflict is escalated.
    assert_eq!(
        srv.state.store.get_task(&root_id).await.unwrap().status,
        TaskStatus::Blocked
    );

    // Clear mock_conflict_fail and retry directly via `/api/v1/worktree-conflicts/{id}/retry`.
    let task_in = srv.state.store.get_task(&second_task_id).await.unwrap();
    srv.state
        .store
        .update_task(
            &second_task_id,
            lokiro_store::TaskUpdatePatch {
                metadata: Some(json!({})),
                expected_version: Some(task_in.version),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let retry_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/worktree-conflicts/{conflict_id}/retry"),
        Some(json!({ "guidance": "Combine child_a and child_b" })),
    )
    .await;
    assert_eq!(retry_res.status, 200, "{}", retry_res.text());

    // Wait for workflow run to auto-complete through Parent roll-up!
    let deadline_done = Instant::now() + WORKTREE_TEST_TIMEOUT;
    loop {
        let run = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
            .await
            .json();
        if run["run"]["status"] == "completed" {
            break;
        }
        assert!(
            Instant::now() < deadline_done,
            "timed out waiting for run completion after conflict retry, status={}",
            run["run"]["status"]
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    // 1. Conflict record is resolved.
    let conf = srv
        .state
        .store
        .get_worktree_merge_conflict(&conflict_id)
        .await
        .unwrap();
    assert_eq!(conf.status, lokiro_store::WorktreeConflictStatus::Resolved);

    // 2. Pending FileConflictOverride approval was auto-settled!
    let settled_app = srv.state.store.get_approval(&override_app_id).await.unwrap();
    assert_eq!(settled_app.status, ApprovalStatus::Approved);
    let remaining_pending = srv
        .state
        .store
        .list_approvals(&ws_id, Some(ApprovalStatus::Pending))
        .await
        .unwrap();
    assert!(
        remaining_pending.is_empty(),
        "expected zero pending approvals after conflict retry, got {remaining_pending:?}"
    );

    // 3. Parent task executed exactly once and reached Done (zero duplicate dispatch).
    assert_eq!(
        srv.state.store.get_task(&root_id).await.unwrap().status,
        TaskStatus::Done
    );
    let timeline = srv
        .state
        .store
        .list_timeline(&ws_id, Some(&run_id), None, None, Some(200))
        .await
        .unwrap();
    let parent_handoffs = timeline
        .iter()
        .filter(|ev| {
            ev.event_type == "task.handoff" && ev.task_id.as_deref() == Some(root_id.as_str())
        })
        .count();
    assert_eq!(
        parent_handoffs, 1,
        "parent roll-up must execute and hand off exactly once"
    );

    // 4. Merged main repo contains both children's edits cleanly.
    let final_text = std::fs::read_to_string(repo_dir.join("shared.txt")).unwrap();
    assert!(
        final_text.contains("child_a") && final_text.contains("child_b"),
        "got: {final_text}"
    );
    assert!(!final_text.contains("<<<<<<<"));
}

#[tokio::test]
async fn parent_worktree_merge_lifecycle_and_rollup_optimizing_sessions_e2e() {
    let tmp = TempDirGuard::new("parent-rollup-lifecycle");
    let db_path = tmp.path.join("lokiro.db");
    let repo_dir = tmp.path.join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_git_repo(&repo_dir);
    let srv = spawn_test_server(&db_path, None).await;
    let addr = srv.addr;
    let repo_str = repo_dir.to_string_lossy().to_string();

    // 1. Create workspace backed by real temp Git repo
    let ws_res = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "Parent Rollup Lifecycle WS",
            "root_path": repo_str,
            "default_isolation": "git_worktree"
        })),
    )
    .await;
    assert_eq!(ws_res.status, 201, "{}", ws_res.text());
    let ws_id = ws_res.json()["id"].as_str().unwrap().to_string();

    // 2. Create parent + 2 agent git_worktree children (requiring human confirmation on complete)
    let p_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Parent Integration Rollup",
            "description": "Integrate and optimize children",
            "isolation_mode": "shared_lock",
            "approval_policy": "none"
        })),
    )
    .await;
    assert_eq!(p_res.status, 201, "{}", p_res.text());
    let parent_id = p_res.json()["id"].as_str().unwrap().to_string();

    let c1_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Child Alpha",
            "description": "Implement alpha module",
            "parent_task_id": parent_id,
            "created_by_type": "agent",
            "isolation_mode": "git_worktree",
            "approval_policy": "on_complete",
            "write_scope": ["alpha.txt"]
        })),
    )
    .await;
    assert_eq!(c1_res.status, 201, "{}", c1_res.text());
    let c1_id = c1_res.json()["id"].as_str().unwrap().to_string();

    let c2_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Child Beta",
            "description": "Implement beta module",
            "parent_task_id": parent_id,
            "created_by_type": "agent",
            "isolation_mode": "git_worktree",
            "approval_policy": "on_complete",
            "write_scope": ["beta.txt"]
        })),
    )
    .await;
    assert_eq!(c2_res.status, 201, "{}", c2_res.text());
    let c2_id = c2_res.json()["id"].as_str().unwrap().to_string();

    for cid in [&c1_id, &c2_id] {
        let edge_res = http_request(
            addr,
            "POST",
            &format!("/api/v1/workspaces/{ws_id}/edges"),
            Some(json!({
                "from_task_id": parent_id,
                "to_task_id": cid,
                "kind": "hard_dependency"
            })),
        )
        .await;
        assert!(
            edge_res.status == 201 || edge_res.status == 409,
            "{}",
            edge_res.text()
        );
    }

    // 3. Start mock workflow run rooted at parent
    let run_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [parent_id],
            "dispatch_mock_agents": true
        })),
    )
    .await;
    assert_eq!(run_res.status, 201, "{}", run_res.text());
    let run_id = run_res.json()["run"]["id"].as_str().unwrap().to_string();

    // Wait for both children to reach in_review with pending approvals AND for Wave 0 to settle
    // into `waiting_approval` (so mock worktree cleanup finishes before we recreate child worktrees).
    let deadline = Instant::now() + WORKTREE_TEST_TIMEOUT;
    let (app_c1, app_c2) = loop {
        let apps = http_request(
            addr,
            "GET",
            &format!("/api/v1/approvals?workspace_id={ws_id}&status=pending"),
            None,
        )
        .await
        .json();
        let arr = apps.as_array().unwrap();
        let a1 = arr.iter().find(|a| a["task_id"] == c1_id);
        let a2 = arr.iter().find(|a| a["task_id"] == c2_id);
        if let (Some(a1), Some(a2)) = (a1, a2) {
            let run_state = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
                .await
                .json();
            if run_state["run"]["status"] == "waiting_approval"
                || run_state["status"] == "waiting_approval"
            {
                break (
                    a1["id"].as_str().unwrap().to_string(),
                    a2["id"].as_str().unwrap().to_string(),
                );
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for child approvals & Wave 0 settle: {apps}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };

    // Provision real child worktrees with commits so deferred merges execute real merges
    // (`StoreMockCallbacks` cleans up empty mock worktrees that had no commits).
    let base_branch = String::from_utf8(
        Command::new(resolve_git_binary())
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .current_dir(&repo_dir)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    let run_short: String = run_id.chars().take(8).collect();
    for (cid, fname) in [(&c1_id, "alpha.txt"), (&c2_id, "beta.txt")] {
        let task_short: String = cid.chars().take(8).collect();
        let branch_name = format!("lokiro/{run_short}/{task_short}");
        let old_wt = repo_dir
            .join(".lokiro")
            .join("worktrees")
            .join(&run_short)
            .join(&task_short);
        if old_wt.exists() {
            let _ = Command::new(resolve_git_binary())
                .args(["worktree", "remove", "--force", &old_wt.to_string_lossy()])
                .current_dir(&repo_dir)
                .output();
        }
        let _ = Command::new(resolve_git_binary())
            .args(["branch", "-D", &branch_name])
            .current_dir(&repo_dir)
            .output();
        let _ = Command::new(resolve_git_binary())
            .args(["worktree", "prune"])
            .current_dir(&repo_dir)
            .output();
        let wt = srv
            .state
            .worktree_mgr
            .create_worktree(&repo_dir, &run_id, cid, Some(&base_branch))
            .await
            .unwrap();
        std::fs::write(wt.worktree_path.join(fname), format!("deliverable for {cid}\n")).unwrap();
        srv.state
            .worktree_mgr
            .commit_worktree_changes(&wt.worktree_path, "feat: child work")
            .await
            .unwrap();
        srv.state
            .store
            .upsert_pending_worktree_merge(lokiro_store::PendingWorktreeMergeRecord {
                run_id: run_id.clone(),
                task_id: cid.clone(),
                repo_root: wt.repo_root.to_string_lossy().to_string(),
                worktree_path: wt.worktree_path.to_string_lossy().to_string(),
                branch: wt.branch,
                target_branch: base_branch.clone(),
                created_at: chrono::Utc::now(),
            })
            .await
            .unwrap();
    }

    // Approve C1 and C2 -> merges run, then Wave 1 parent rollup runs and completes
    let r1 = http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{app_c1}/resolve"),
        Some(json!({ "decision": "approved", "decided_by": "human_director" })),
    )
    .await;
    assert_eq!(r1.status, 200, "{}", r1.text());

    let r2 = http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{app_c2}/resolve"),
        Some(json!({ "decision": "approved", "decided_by": "human_director" })),
    )
    .await;
    assert_eq!(r2.status, 200, "{}", r2.text());

    // Wait for workflow run to complete
    let deadline = Instant::now() + WORKTREE_TEST_TIMEOUT;
    loop {
        let detail = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
            .await
            .json();
        if detail["run"]["status"] == "completed" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for parent rollup run completion: {detail}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // 4. Inspect timeline events for worktree.merge_started, worktree.merged, task.updated, and optimizing dispatch
    let timeline_res = http_request(
        addr,
        "GET",
        &format!("/api/v1/runs/{run_id}/timeline?limit=500"),
        None,
    )
    .await;
    assert_eq!(timeline_res.status, 200);
    let timeline: Vec<AuditEvent> = serde_json::from_slice(&timeline_res.body).unwrap();

    let merge_started_events: Vec<&AuditEvent> = timeline
        .iter()
        .filter(|e| e.event_type == "worktree.merge_started")
        .collect();
    assert_eq!(
        merge_started_events.len(),
        2,
        "expected 2 worktree.merge_started events"
    );
    for ev in &merge_started_events {
        assert_eq!(ev.payload["parent_task_id"].as_str(), Some(parent_id.as_str()));
        assert_eq!(ev.payload["total_child_count"].as_u64(), Some(2));
    }

    let merged_events: Vec<&AuditEvent> = timeline
        .iter()
        .filter(|e| e.event_type == "worktree.merged")
        .collect();
    assert_eq!(merged_events.len(), 2, "expected 2 worktree.merged events");
    for ev in &merged_events {
        assert_eq!(ev.payload["parent_task_id"].as_str(), Some(parent_id.as_str()));
        assert_eq!(ev.payload["total_child_count"].as_u64(), Some(2));
    }
    assert!(
        merged_events
            .iter()
            .any(|ev| ev.payload["merged_child_count"].as_u64() == Some(2)),
        "final worktree.merged should report merged_child_count=2; got: {merged_events:?}"
    );

    assert!(
        timeline.iter().any(|ev| {
            ev.event_type == "task.updated"
                && ev.task_id.as_deref() == Some(parent_id.as_str())
                && ev.payload["status"] == "ready"
                && ev.payload["reason"] == "wave_unlocked"
        }),
        "expected task.updated wave_unlocked for parent"
    );

    let parent_dispatch = timeline
        .iter()
        .find(|ev| {
            ev.event_type == "orchestrator.step_dispatched"
                && ev.task_id.as_deref() == Some(parent_id.as_str())
        })
        .expect("expected orchestrator.step_dispatched for parent");
    assert_eq!(parent_dispatch.payload["phase"], "optimizing");
    assert_eq!(parent_dispatch.payload["step_role"], "parent_rollup");
    let dispatched_children: Vec<&str> = parent_dispatch.payload["child_task_ids"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(dispatched_children.contains(&c1_id.as_str()));
    assert!(dispatched_children.contains(&c2_id.as_str()));

    let c1_dispatch = timeline
        .iter()
        .find(|ev| {
            ev.event_type == "orchestrator.step_dispatched"
                && ev.task_id.as_deref() == Some(c1_id.as_str())
        })
        .expect("expected orchestrator.step_dispatched for child c1");
    assert_eq!(c1_dispatch.payload["phase"], "executing");
    assert_eq!(c1_dispatch.payload["step_role"], "leaf");

    // 5. Verify GET /api/v1/workspaces/sessions reflects parent optimizing phase
    let sessions = http_request(addr, "GET", "/api/v1/workspaces/sessions", None)
        .await
        .json();
    let ws_group = sessions["workspaces"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["workspace"]["id"] == ws_id)
        .expect("workspace group missing");
    let parent_summary = ws_group["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task"]["id"] == parent_id)
        .expect("parent task summary missing");
    assert_eq!(parent_summary["phase"], "optimizing");
    assert_eq!(parent_summary["active"], false);

    // 6. Verify worktree.merge_failed event emission when deferred merge fails + sessions "merging" phase
    let p2_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Parent Merge Failure Host",
            "description": "Parent tracking broken child merge",
            "isolation_mode": "shared_lock",
            "approval_policy": "none"
        })),
    )
    .await;
    let p2_id = p2_res.json()["id"].as_str().unwrap().to_string();
    let c3_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Child Broken Merge",
            "description": "Will fail deferred merge",
            "parent_task_id": p2_id,
            "isolation_mode": "git_worktree",
            "approval_policy": "on_complete"
        })),
    )
    .await;
    let c3_id = c3_res.json()["id"].as_str().unwrap().to_string();
    let edge_c3 = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/edges"),
        Some(json!({
            "from_task_id": p2_id,
            "to_task_id": c3_id,
            "kind": "hard_dependency"
        })),
    )
    .await;
    assert!(
        edge_c3.status == 201 || edge_c3.status == 409,
        "{}",
        edge_c3.text()
    );

    // Emit active merge_started on c3 -> sessions must surface parent p2 as phase="merging", active=true
    srv.state
        .store
        .append_audit_event(
            &ws_id,
            Some(&run_id),
            Some(&c3_id),
            Some("ag-c3"),
            "worktree.merge_started",
            "system",
            json!({
                "branch": "lokiro/missing/c3",
                "target_branch": "main",
                "parent_task_id": p2_id,
                "merged_child_count": 0,
                "total_child_count": 1,
                "agent_id": "ag-c3"
            }),
        )
        .await
        .unwrap();
    let sessions_merging = http_request(addr, "GET", "/api/v1/workspaces/sessions", None)
        .await
        .json();
    let p2_merging = sessions_merging["workspaces"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["workspace"]["id"] == ws_id)
        .unwrap()["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task"]["id"] == p2_id)
        .unwrap();
    assert_eq!(p2_merging["phase"], "merging");
    assert_eq!(p2_merging["active"], true);

    // Register a broken pending worktree merge + approval for c3, resolve approval -> emits worktree.merge_failed
    let run2_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [p2_id],
            "dispatch_mock_agents": false
        })),
    )
    .await;
    assert_eq!(run2_res.status, 201, "{}", run2_res.text());
    let run2_id = run2_res.json()["run"]["id"].as_str().unwrap().to_string();

    srv.state
        .store
        .upsert_pending_worktree_merge(lokiro_store::PendingWorktreeMergeRecord {
            run_id: run2_id.clone(),
            task_id: c3_id.clone(),
            repo_root: repo_str.clone(),
            worktree_path: repo_dir.join(".nonexistent-wt").to_string_lossy().to_string(),
            branch: "lokiro/does-not-exist-branch".to_string(),
            target_branch: "main".to_string(),
            created_at: chrono::Utc::now(),
        })
        .await
        .unwrap();
    srv.state
        .store
        .register_agent(lokiro_core::AgentInfo {
            id: "ag-c3".to_string(),
            workspace_id: ws_id.clone(),
            name: "Agent C3".to_string(),
            provider: lokiro_core::AgentProvider::Mock,
            transport: lokiro_core::AgentTransport::InProcess,
            status: lokiro_core::AgentStatus::Idle,
            capabilities: vec!["mock".to_string()],
            current_task_id: None,
            last_heartbeat_at: chrono::Utc::now(),
            metadata: json!({}),
            registered_at: chrono::Utc::now(),
        })
        .await
        .unwrap();
    let handoff_c3 = srv
        .state
        .store
        .submit_task_handoff(
            &ws_id,
            Some(&run2_id),
            &c3_id,
            "ag-c3",
            "ready for broken merge",
            None,
            true,
        )
        .await
        .unwrap();
    let app_c3 = handoff_c3.approval_id.expect("c3 approval id");
    let resolve_c3 = http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{app_c3}/resolve"),
        Some(json!({ "decision": "approved", "decided_by": "human_director" })),
    )
    .await;
    assert_eq!(resolve_c3.status, 200, "{}", resolve_c3.text());

    let deadline = Instant::now() + WORKTREE_TEST_TIMEOUT;
    loop {
        let tl = srv
            .state
            .store
            .list_timeline(&ws_id, Some(&run2_id), None, Some("worktree.merge_failed"), Some(20))
            .await
            .unwrap();
        if let Some(ev) = tl.first() {
            assert_eq!(ev.task_id.as_deref(), Some(c3_id.as_str()));
            assert_eq!(ev.payload["parent_task_id"].as_str(), Some(p2_id.as_str()));
            assert_eq!(ev.payload["branch"], "lokiro/does-not-exist-branch");
            assert!(ev.payload["error"].as_str().is_some_and(|s| !s.is_empty()));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for worktree.merge_failed event"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

static OPENAI_E2E_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn spawn_mock_openai_responses_server(
    approval_json_mode: bool,
) -> (
    std::net::SocketAddr,
    std::sync::Arc<std::sync::Mutex<Vec<(String, Value)>>>,
    tokio::task::JoinHandle<()>,
) {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let recorded: Arc<std::sync::Mutex<Vec<(String, Value)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded_srv = Arc::clone(&recorded);
    let seq = Arc::new(AtomicUsize::new(0));

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let rec_ref = Arc::clone(&recorded_srv);
            let seq_ref = Arc::clone(&seq);
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                let header_end;
                loop {
                    let n = match sock.read(&mut chunk).await {
                        Ok(0) | Err(_) => {
                            header_end = None;
                            break;
                        }
                        Ok(n) => n,
                    };
                    raw.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = Some(pos + 4);
                        break;
                    }
                }
                let Some(header_end) = header_end else {
                    return;
                };
                let headers = String::from_utf8_lossy(&raw[..header_end]);
                let content_len = headers
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            v.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                while raw.len() < header_end + content_len {
                    let Ok(n) = sock.read(&mut chunk).await else {
                        break;
                    };
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&chunk[..n]);
                }
                let body_raw = &raw[header_end..(header_end + content_len).min(raw.len())];
                let body_json: Value = serde_json::from_slice(body_raw).unwrap_or(Value::Null);

                let idx = seq_ref.fetch_add(1, Ordering::SeqCst) + 1;
                let resp_id = format!("resp-{idx}");
                rec_ref
                    .lock()
                    .unwrap()
                    .push((resp_id.clone(), body_json.clone()));

                let input_text = body_json["input"].as_str().unwrap_or("");
                let out_text = if approval_json_mode {
                    json!({
                        "conclusion": "Looks solid and verified.",
                        "highlights": ["Checked payload"],
                        "verification": "All tests pass",
                        "risks": [],
                        "recommendation": "approve",
                        "recommendation_reason": "Ready to merge"
                    })
                    .to_string()
                } else if input_text.contains("Top-Down planning") {
                    json!({
                        "subtasks": [
                            {
                                "title": "Leaf One",
                                "description": "Implement module one",
                                "write_scope": ["src/one/**"]
                            },
                            {
                                "title": "Leaf Two",
                                "description": "Implement module two",
                                "write_scope": ["src/two/**"]
                            }
                        ]
                    })
                    .to_string()
                } else {
                    format!("Completed turn {resp_id}")
                };

                let created_evt = json!({
                    "type": "response.created",
                    "response": { "id": resp_id, "model": "gpt-4.1" }
                });
                let delta_evt = json!({
                    "type": "response.output_text.delta",
                    "delta": out_text
                });
                let completed_evt = json!({
                    "type": "response.completed",
                    "response": {
                        "id": resp_id,
                        "model": "gpt-4.1",
                        "usage": {
                            "input_tokens": 120,
                            "output_tokens": 24,
                            "input_tokens_details": { "cached_tokens": 90 }
                        }
                    }
                });
                let sse_body = format!(
                    "data: {created_evt}\n\ndata: {delta_evt}\n\ndata: {completed_evt}\n\n"
                );
                let http_resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sse_body.len(),
                    sse_body
                );
                let _ = sock.write_all(http_resp.as_bytes()).await;
            });
        }
    });

    (addr, recorded, handle)
}

#[tokio::test]
async fn e2e_resumable_fork_frozen_prefix_and_compact_revision_delta() {
    let _env_guard = OPENAI_E2E_ENV_LOCK.lock().await;
    unsafe {
        std::env::set_var("OPENAI_API_KEY", "test-openai-key");
    }

    let (mock_addr, recorded, mock_handle) = spawn_mock_openai_responses_server(false).await;
    let tmp = TempDirGuard::new("lokiro-e2e-fork-frozen-prefix");
    let ws_dir = tmp.path.join("workspace");
    std::fs::create_dir_all(&ws_dir).unwrap();

    let srv = spawn_test_server(&tmp.path.join("lokiro.db"), None).await;
    let addr = srv.addr;

    let ws_res = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "Fork Prefix WS",
            "root_path": ws_dir.to_string_lossy()
        })),
    )
    .await;
    assert_eq!(ws_res.status, 201);
    let ws_id = ws_res.json()["id"].as_str().unwrap().to_string();

    // Pinned Master Context Doc v1 + non-pinned Scoped Doc
    let pinned_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/context/docs"),
        Some(json!({
            "slug": "master-rules",
            "title": "Master Rules",
            "content": "RULE_V1: Always preserve invariants",
            "pinned": true,
            "tags": []
        })),
    )
    .await;
    assert_eq!(pinned_res.status, 201);
    let pinned_doc_id = pinned_res.json()["id"].as_str().unwrap().to_string();

    let scoped_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/context/docs"),
        Some(json!({
            "slug": "scoped-src-guide",
            "title": "Scoped Src Guide",
            "content": "SCOPED_SRC_CONTEXT_BODY",
            "pinned": false,
            "tags": ["src"]
        })),
    )
    .await;
    assert_eq!(scoped_res.status, 201);

    // ConnectorProfile pointing CodexApiAdapter at local mock server
    let prof_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/connectors/profiles"),
        Some(json!({
            "name": "codex-api-mock",
            "provider": "codex",
            "transport": "codex_api",
            "model": "gpt-4.1",
            "extra_config": {
                "endpoint_url": format!("http://{mock_addr}/v1/responses")
            }
        })),
    )
    .await;
    assert_eq!(prof_res.status, 201, "{}", prof_res.text());
    let profile_id = prof_res.json()["id"].as_str().unwrap().to_string();

    let parent_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Parent Feature",
            "description": "Coordinate two leaf modules",
            "status": "ready",
            "preferred_provider": "codex",
            "write_scope": ["src/**"],
            "metadata": {
                "connector_profile_id": profile_id,
                "runtime_hint": "codex_api"
            }
        })),
    )
    .await;
    assert_eq!(parent_res.status, 201);
    let parent_id = parent_res.json()["id"].as_str().unwrap().to_string();

    let run_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [parent_id],
            "include_pinned_context": true,
            "dispatch_live_agents": true
        })),
    )
    .await;
    assert_eq!(run_res.status, 201, "{}", run_res.text());
    let run_id = run_res.json()["run"]["id"].as_str().unwrap().to_string();

    // Wait for both Wave 0 siblings ("Leaf One" and "Leaf Two") to reach pending approval
    let deadline_w0 = Instant::now() + WORKTREE_TEST_TIMEOUT;
    let w0_approvals = loop {
        let list = http_request(
            addr,
            "GET",
            &format!("/api/v1/workspaces/{ws_id}/approvals?status=pending"),
            None,
        )
        .await
        .json();
        let arr = list.as_array().unwrap();
        if arr.len() >= 2 {
            break arr.clone();
        }
        assert!(
            Instant::now() < deadline_w0,
            "timed out waiting for 2 pending leaf approvals: {list}"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    };

    let tasks_now = http_request(addr, "GET", &format!("/api/v1/workspaces/{ws_id}/tasks"), None)
        .await
        .json();
    let tasks_arr = tasks_now.as_array().unwrap();
    let leaf1_id = tasks_arr
        .iter()
        .find(|t| t["title"] == "Leaf One")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let leaf2_id = tasks_arr
        .iter()
        .find(|t| t["title"] == "Leaf Two")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let app_leaf1_id = w0_approvals
        .iter()
        .find(|a| a["task_id"] == leaf1_id)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let app_leaf2_id = w0_approvals
        .iter()
        .find(|a| a["task_id"] == leaf2_id)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Update pinned doc to v2 before Parent Roll-up runs, and approve Leaf One + request revision on Leaf Two
    let upd_doc = http_request(
        addr,
        "PUT",
        &format!("/api/v1/context/docs/{pinned_doc_id}"),
        Some(json!({
            "content": "RULE_V2: Updated invariant after leaf 1",
            "summary": "Update master rules to v2",
            "author": "human_director"
        })),
    )
    .await;
    assert_eq!(upd_doc.status, 200, "{}", upd_doc.text());

    let approve1 = http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{app_leaf1_id}/resolve"),
        Some(json!({ "decision": "approved" })),
    )
    .await;
    assert_eq!(approve1.status, 200);

    let rev2 = http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{app_leaf2_id}/resolve"),
        Some(json!({
            "decision": "continue",
            "supplement": "Add unit test for edge case",
            "auto_redispatch": true
        })),
    )
    .await;
    assert_eq!(rev2.status, 200, "{}", rev2.text());

    // Wait for Leaf Two's revision pass pending approval
    let deadline_rev = Instant::now() + WORKTREE_TEST_TIMEOUT;
    let app_leaf2_rev_id = loop {
        let list = http_request(
            addr,
            "GET",
            &format!("/api/v1/workspaces/{ws_id}/approvals?status=pending"),
            None,
        )
        .await
        .json();
        if let Some(found) = list
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["task_id"] == leaf2_id && a["id"] != app_leaf2_id)
        {
            break found["id"].as_str().unwrap().to_string();
        }
        assert!(
            Instant::now() < deadline_rev,
            "timed out waiting for Leaf Two revision approval: {list}"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    };

    let approve2 = http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{app_leaf2_rev_id}/resolve"),
        Some(json!({ "decision": "approved" })),
    )
    .await;
    assert_eq!(approve2.status, 200);

    // Wait for run completion (Parent Roll-up)
    let deadline_done = Instant::now() + WORKTREE_TEST_TIMEOUT;
    loop {
        let d = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
            .await
            .json();
        if d["run"]["status"] == "completed" {
            break;
        }
        assert!(
            Instant::now() < deadline_done,
            "timed out waiting for run completion: {d}"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    let reqs = recorded.lock().unwrap().clone();
    // Expect 5 calls: Decompose (resp-1), Leaf One (fork), Leaf Two (fork), Leaf Two revision (resume), Parent Roll-up (resume)
    assert_eq!(reqs.len(), 5, "expected 5 OpenAI Responses calls, got {}: {reqs:#?}", reqs.len());

    let (dec_id, dec_body) = &reqs[0];
    assert_eq!(dec_id, "resp-1");
    assert!(dec_body["input"].as_str().unwrap().contains("Top-Down planning"));
    let frozen_instructions = dec_body["instructions"].as_str().unwrap().to_string();
    let shared_cache_key = dec_body["prompt_cache_key"].as_str().unwrap().to_string();
    assert!(shared_cache_key.starts_with(&format!("lokiro:{ws_id}:ctx:")));
    assert!(frozen_instructions.contains("RULE_V1: Always preserve invariants"));
    // Scoped docs must NOT pollute the cacheable system prefix!
    assert!(!frozen_instructions.contains("SCOPED_SRC_CONTEXT_BODY"));

    // All 5 calls must share the exact same byte-identical `instructions` and `prompt_cache_key`
    for (rid, body) in &reqs {
        assert_eq!(
            body["instructions"].as_str().unwrap(),
            frozen_instructions,
            "instructions mutated on {rid}, breaking KV-cache!"
        );
        assert_eq!(
            body["prompt_cache_key"].as_str().unwrap(),
            shared_cache_key,
            "prompt_cache_key changed on {rid}"
        );
    }

    // Find Leaf One, Leaf Two initial, Leaf Two revision, and Parent Roll-up calls
    let leaf1_call = reqs
        .iter()
        .find(|(_, b)| b["input"].as_str().unwrap().contains(&format!("task `{leaf1_id}`")))
        .expect("missing Leaf One call");
    let leaf2_init_call = reqs
        .iter()
        .find(|(_, b)| {
            let inp = b["input"].as_str().unwrap();
            inp.contains(&format!("task `{leaf2_id}`"))
                && !inp.contains("Human Director Revision Feedback")
        })
        .expect("missing Leaf Two initial call");
    let leaf2_rev_call = reqs
        .iter()
        .find(|(_, b)| {
            let inp = b["input"].as_str().unwrap();
            inp.contains(&format!("task `{leaf2_id}`"))
                && inp.contains("Human Director Revision Feedback")
        })
        .expect("missing Leaf Two revision call");
    let parent_rollup_call = reqs
        .iter()
        .find(|(_, b)| {
            b["input"]
                .as_str()
                .unwrap()
                .contains(&format!("You are executing Lokiro workflow task `{parent_id}`"))
        })
        .expect("missing Parent Roll-up call");

    // Both siblings fork in parallel from the parent decompose anchor ("resp-1")
    assert_eq!(leaf1_call.1["previous_response_id"], "resp-1");
    assert_eq!(leaf2_init_call.1["previous_response_id"], "resp-1");

    // Leaf Two revision resumes Leaf Two's own session with compact delta (no repeated Master Context)
    assert_eq!(leaf2_rev_call.1["previous_response_id"], leaf2_init_call.0);
    let rev_input = leaf2_rev_call.1["input"].as_str().unwrap();
    assert!(rev_input.contains("Add unit test for edge case"));
    assert!(!rev_input.contains("RULE_V1: Always preserve invariants"));

    // Parent Roll-up resumes parent decompose anchor ("resp-1") and delivers updated v2 doc as delta
    assert_eq!(parent_rollup_call.1["previous_response_id"], "resp-1");
    let rollup_input = parent_rollup_call.1["input"].as_str().unwrap();
    assert!(
        rollup_input.contains("Updated Master Context Docs")
            && rollup_input.contains("RULE_V2: Updated invariant after leaf 1"),
        "expected updated v2 Master Context doc in roll-up delta:\n{rollup_input}"
    );

    mock_handle.abort();
}

#[tokio::test]
async fn e2e_approval_summary_uses_static_system_prompt_and_deduplicates_payload() {
    let _env_guard = OPENAI_E2E_ENV_LOCK.lock().await;
    unsafe {
        std::env::set_var("OPENAI_API_KEY", "test-openai-key");
    }

    let (mock_addr, recorded, mock_handle) = spawn_mock_openai_responses_server(true).await;
    let tmp = TempDirGuard::new("lokiro-e2e-approval-summary-cache");
    let ws_dir = tmp.path.join("workspace");
    std::fs::create_dir_all(&ws_dir).unwrap();

    let srv = spawn_test_server(&tmp.path.join("lokiro.db"), None).await;
    let addr = srv.addr;

    let ws_res = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "Approval Cache WS",
            "root_path": ws_dir.to_string_lossy()
        })),
    )
    .await;
    assert_eq!(ws_res.status, 201);
    let ws_id = ws_res.json()["id"].as_str().unwrap().to_string();

    let prof_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/connectors/profiles"),
        Some(json!({
            "name": "codex-api-summary",
            "provider": "codex",
            "transport": "codex_api",
            "model": "gpt-4.1",
            "extra_config": {
                "endpoint_url": format!("http://{mock_addr}/v1/responses")
            }
        })),
    )
    .await;
    assert_eq!(prof_res.status, 201);

    let appr = srv
        .state
        .store
        .create_approval(lokiro_core::ApprovalRequest {
            id: Uuid::new_v4().to_string(),
            workspace_id: ws_id.clone(),
            run_id: None,
            task_id: None,
            agent_id: None,
            kind: ApprovalKind::TaskCompletion,
            title: "Verify cacheable approval summary".to_string(),
            description: "Check static prompt & payload deduplication".to_string(),
            payload: json!({
                "handoff_summary": "UNIQUE_HANDOFF_BODY_TEXT",
                "diff_summary": "UNIQUE_DIFF_BODY_TEXT",
                "extra_field": "keep_me_in_raw_payload"
            }),
            status: ApprovalStatus::Pending,
            decided_by: None,
            decision_note: None,
            created_at: chrono::Utc::now(),
            decided_at: None,
        })
        .await
        .unwrap();

    let sum_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{}/summarize", appr.id),
        Some(json!({ "provider": "codex", "language": "en" })),
    )
    .await;
    assert_eq!(sum_res.status, 200, "{}", sum_res.text());

    let reqs = recorded.lock().unwrap().clone();
    assert_eq!(reqs.len(), 1);
    let body = &reqs[0].1;
    let instructions = body["instructions"].as_str().unwrap();
    let input = body["input"].as_str().unwrap();

    assert!(instructions.contains("You are reviewing a Lokiro Human-in-the-Loop approval item"));
    assert!(!instructions.contains(&appr.id));
    assert_eq!(
        body["prompt_cache_key"].as_str().unwrap(),
        format!("lokiro:{ws_id}:approval-summary:en")
    );
    assert!(input.contains("UNIQUE_HANDOFF_BODY_TEXT"));
    assert!(input.contains("UNIQUE_DIFF_BODY_TEXT"));
    assert!(input.contains("extra_field"));
    let raw_payload_part = input
        .split("## Raw Payload")
        .nth(1)
        .expect("expected ## Raw Payload section for extra_field");
    assert!(!raw_payload_part.contains("UNIQUE_HANDOFF_BODY_TEXT"));
    assert!(!raw_payload_part.contains("UNIQUE_DIFF_BODY_TEXT"));

    mock_handle.abort();
}

#[tokio::test]
async fn e2e_compile_preview_worktree_branches_readable_diagnostics_and_dirty_repo_samples() {
    let tmp = TempDirGuard::new("lokiro-e2e-compile-preview");
    let repo_dir = tmp.path.join("preview-repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    init_git_repo(&repo_dir);

    let db_path = tmp.path.join("lokiro.db");
    let srv = spawn_test_server(&db_path, None).await;
    let addr = srv.addr;

    let ws_name = "compile-preview-space";
    let ws_root_str = repo_dir.to_string_lossy().to_string();
    let ws_res = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": ws_name,
            "root_path": ws_root_str,
            "default_isolation": "git_worktree"
        })),
    )
    .await;
    assert_eq!(ws_res.status, 201, "{}", ws_res.text());
    let ws_json = ws_res.json();
    let ws_id = ws_json["id"].as_str().unwrap().to_string();
    let canonical_ws_root = ws_json["root_path"].as_str().unwrap().to_string();

    let parent = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Execution Preview Epic",
            "status": "ready",
            "isolation_mode": "read_only"
        })),
    )
    .await
    .json();
    let parent_id = parent["id"].as_str().unwrap().to_string();

    let wt_child = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{parent_id}/subtasks"),
        Some(json!({
            "title": "Backend Compiler Metadata",
            "isolation_mode": "git_worktree",
            "write_scope": ["crates/lokiro-core/**"]
        })),
    )
    .await
    .json();
    let wt_child_id = wt_child["task"]["id"].as_str().unwrap().to_string();

    let sl_child = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{parent_id}/subtasks"),
        Some(json!({
            "title": "Shared Lock Config",
            "isolation_mode": "shared_lock",
            "write_scope": []
        })),
    )
    .await
    .json();
    let sl_child_id = sl_child["task"]["id"].as_str().unwrap().to_string();

    let done_child = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{parent_id}/subtasks"),
        Some(json!({
            "title": "Done Baseline",
            "isolation_mode": "read_only"
        })),
    )
    .await
    .json();
    let done_child_id = done_child["task"]["id"].as_str().unwrap().to_string();

    let mark_done = http_request(
        addr,
        "PATCH",
        &format!("/api/v1/tasks/{done_child_id}"),
        Some(json!({ "status": "done" })),
    )
    .await;
    assert_eq!(mark_done.status, 200, "{}", mark_done.text());

    // Create 7 dirty/untracked paths to verify max 5 sample paths + "+2 more"
    std::fs::write(repo_dir.join("README.md"), "# Modified\n").unwrap();
    for idx in 1..=6 {
        std::fs::write(repo_dir.join(format!("dirty_{idx:02}.txt")), format!("dirty {idx}\n"))
            .unwrap();
    }

    let compile_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/compile"),
        Some(json!({
            "entry_task_ids": [parent_id],
            "include_pinned_context": true
        })),
    )
    .await;
    assert_eq!(compile_res.status, 200, "{}", compile_res.text());
    let plan = compile_res.json();

    // 1. Verify preview worktree_branch populated on git_worktree lanes and null on others
    let waves = plan["waves"].as_array().unwrap();
    let mut found_wt = false;
    let mut found_sl = false;
    for wave in waves {
        let w_idx = wave["wave_index"].as_u64().unwrap();
        for lane in wave["lanes"].as_array().unwrap() {
            let tid = lane["task_id"].as_str().unwrap();
            if tid == wt_child_id {
                found_wt = true;
                let expected = format!("lokiro/w{w_idx}/{}", &wt_child_id[..8]);
                assert_eq!(lane["worktree_branch"].as_str(), Some(expected.as_str()));
            } else if tid == sl_child_id {
                found_sl = true;
                assert!(lane["worktree_branch"].is_null());
            }
        }
    }
    assert!(found_wt && found_sl);

    // 2. Verify readable task titles in diagnostics and barrier_reason
    let diags = plan["diagnostics"].as_array().unwrap();
    let done_diag = diags
        .iter()
        .find(|d| d["code"] == "DONE_TASK_SATISFIED")
        .expect("DONE_TASK_SATISFIED diagnostic");
    let done_msg = done_diag["message"].as_str().unwrap();
    assert!(
        done_msg.contains(&format!("Done Baseline ({})", &done_child_id[..8])),
        "got: {done_msg}"
    );
    assert!(!done_msg.contains(&done_child_id), "raw UUID leaked: {done_msg}");

    let empty_diag = diags
        .iter()
        .find(|d| d["code"] == "EMPTY_WRITE_SCOPE_WILDCARD")
        .expect("EMPTY_WRITE_SCOPE_WILDCARD diagnostic");
    let empty_msg = empty_diag["message"].as_str().unwrap();
    assert!(
        empty_msg.contains(&format!("Shared Lock Config ({})", &sl_child_id[..8])),
        "got: {empty_msg}"
    );
    assert!(!empty_msg.contains(&sl_child_id), "raw UUID leaked: {empty_msg}");

    // 3. Verify DIRTY_WORKSPACE_REPO includes workspace name, path, up to 5 samples, and "+2 more"
    let dirty_diag = diags
        .iter()
        .find(|d| d["code"] == "DIRTY_WORKSPACE_REPO")
        .expect("DIRTY_WORKSPACE_REPO diagnostic");
    let dirty_msg = dirty_diag["message"].as_str().unwrap();
    assert!(dirty_msg.contains(ws_name), "missing workspace name: {dirty_msg}");
    assert!(
        dirty_msg.contains(&canonical_ws_root) || dirty_msg.contains(&ws_root_str),
        "missing workspace path ({canonical_ws_root} / {ws_root_str}): {dirty_msg}"
    );
    assert!(dirty_msg.contains("7 uncommitted/untracked path(s)"), "got: {dirty_msg}");
    assert!(dirty_msg.contains("README.md"), "missing README.md sample: {dirty_msg}");
    assert!(dirty_msg.contains("dirty_01.txt"), "missing dirty_01.txt sample: {dirty_msg}");
    assert!(dirty_msg.contains("dirty_04.txt"), "missing dirty_04.txt sample: {dirty_msg}");
    assert!(dirty_msg.contains("+2 more"), "missing +2 more suffix: {dirty_msg}");
    assert!(!dirty_msg.contains("dirty_05.txt"), "should cap samples at 5: {dirty_msg}");
    assert!(!dirty_msg.contains("dirty_06.txt"), "should cap samples at 5: {dirty_msg}");

    // 4. Remove 5 untracked files (leaving 2 dirty paths) and verify no "+N more" suffix
    for idx in 2..=6 {
        std::fs::remove_file(repo_dir.join(format!("dirty_{idx:02}.txt"))).unwrap();
    }
    let compile_res2 = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/compile"),
        Some(json!({
            "entry_task_ids": [parent_id],
            "include_pinned_context": true
        })),
    )
    .await;
    assert_eq!(compile_res2.status, 200, "{}", compile_res2.text());
    let plan2 = compile_res2.json();
    let dirty_diag2 = plan2["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["code"] == "DIRTY_WORKSPACE_REPO")
        .expect("DIRTY_WORKSPACE_REPO diagnostic");
    let dirty_msg2 = dirty_diag2["message"].as_str().unwrap();
    assert!(dirty_msg2.contains("2 uncommitted/untracked path(s)"), "got: {dirty_msg2}");
    assert!(dirty_msg2.contains("README.md") && dirty_msg2.contains("dirty_01.txt"), "got: {dirty_msg2}");
    assert!(!dirty_msg2.contains("more"), "unexpected overflow suffix: {dirty_msg2}");
}

#[tokio::test]
async fn e2e_concise_titles_native_generation_backfill_and_generate_endpoint() {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let ls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ls_addr = ls_listener.local_addr().unwrap();
    let recorded_creates: Arc<std::sync::Mutex<Vec<Value>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let conv_outputs: Arc<std::sync::Mutex<HashMap<String, (Option<String>, String)>>> =
        Arc::new(std::sync::Mutex::new(HashMap::new()));
    let conv_seq = Arc::new(AtomicUsize::new(0));

    let rec_srv = Arc::clone(&recorded_creates);
    let out_srv = Arc::clone(&conv_outputs);
    let seq_srv = Arc::clone(&conv_seq);

    let ls_handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = ls_listener.accept().await else {
                break;
            };
            let rec_ref = Arc::clone(&rec_srv);
            let out_ref = Arc::clone(&out_srv);
            let seq_ref = Arc::clone(&seq_srv);
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let mut header_end = None;
                loop {
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = Some(pos + 4);
                        break;
                    }
                }
                let Some(body_start) = header_end else {
                    return;
                };
                let headers = String::from_utf8_lossy(&raw[..body_start]).to_string();
                let content_len = headers
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while raw.len() < body_start + content_len {
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                }
                let req_line = headers.lines().next().unwrap_or("");
                let body_json: Value =
                    serde_json::from_slice(&raw[body_start..body_start + content_len])
                        .unwrap_or(Value::Null);

                let resp_body = if req_line.contains("CreateConversation") {
                    rec_ref.lock().unwrap().push(body_json.clone());
                    let idx = seq_ref.fetch_add(1, Ordering::SeqCst) + 1;
                    let cid = format!("conv-title-{idx}");
                    let prompt_text = body_json["prompt"][0]["text"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();

                    let (gen_title, summary) = if prompt_text.contains("You distill verbose software engineering task requests") {
                        (
                            Some("优化任务标题精简展示".to_string()),
                            r#"{"title":"优化任务标题精简展示"}"#.to_string(),
                        )
                    } else if prompt_text.contains("Top-Down planning") {
                        (
                            Some("复用原生对话标题生成".to_string()),
                            r#"{"subtasks":[{"title":"Auth Handler","description":"Implement concise auth check","write_scope":["crates/a/**"]},{"title":"当前拆解出来的子任务标题非常非常长而且包含了过多冗余的细节描述需要编排器在落盘时自动进行非破坏性精简并保留原文","description":"Detail body for long subtask","write_scope":["crates/b/**"]}]}"#.to_string(),
                        )
                    } else if prompt_text.contains("Shared Sibling Execution Batch") {
                        (
                            Some("共享组原生生成标题".to_string()),
                            "Shared batch completed cleanly".to_string(),
                        )
                    } else if prompt_text.contains("Short Title") {
                        (
                            Some("Alternate Generated Title".to_string()),
                            "Executed short title task".to_string(),
                        )
                    } else {
                        (
                            Some("优化标题回填链路".to_string()),
                            "Executed long title task".to_string(),
                        )
                    };

                    out_ref.lock().unwrap().insert(cid.clone(), (gen_title, summary));
                    json!({
                        "conversation": {
                            "id": cid,
                            "state": {
                                "runState": "RUN_STATE_RUNNING",
                                "summary": ""
                            }
                        }
                    })
                } else {
                    let cid = body_json
                        .get("conversationId")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let (gen_title, summary) = out_ref
                        .lock()
                        .unwrap()
                        .get(&cid)
                        .cloned()
                        .unwrap_or((None, "Done".to_string()));
                    let mut conv_obj = json!({
                        "id": cid,
                        "state": {
                            "runState": "RUN_STATE_IDLE",
                            "summary": summary
                        }
                    });
                    if let Some(t) = gen_title {
                        conv_obj["title"] = json!(t);
                    }
                    json!({ "conversation": conv_obj })
                };

                let body_str = serde_json::to_string(&resp_body).unwrap();
                let http_resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_str.len(),
                    body_str
                );
                let _ = sock.write_all(http_resp.as_bytes()).await;
            });
        }
    });

    let tmp = TempDirGuard::new("lokiro-e2e-concise-titles");
    let ws_dir = tmp.path.join("workspace");
    std::fs::create_dir_all(&ws_dir).unwrap();

    let srv = spawn_test_server(&tmp.path.join("lokiro.db"), None).await;
    let addr = srv.addr;
    *srv.state.antigravity_conversation_override.write().await = Some(
        lokiro_runtime::AntigravityConversationAdapter::with_endpoint(
            format!("http://{ls_addr}"),
            "csrf-title",
            Some("proj-title".to_string()),
        )
        .with_poll_interval(Duration::from_millis(15)),
    );

    let ws_res = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "concise-title-ws",
            "root_path": ws_dir.to_string_lossy(),
            "default_isolation": "shared_lock"
        })),
    )
    .await;
    assert_eq!(ws_res.status, 201);
    let ws_id = ws_res.json()["id"].as_str().unwrap().to_string();

    let prof = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/connectors/profiles"),
        Some(json!({
            "name": "agy-conv-title",
            "provider": "antigravity",
            "transport": "antigravity_conversation",
            "model": "gemini-4-neon-high"
        })),
    )
    .await;
    assert_eq!(prof.status, 201);

    // 1. Test POST /api/v1/workspaces/{id}/tasks/generate-title (mock + live)
    let raw_verbose_req = "当前发起的任务和子任务标题过长且难读，希望默认复用 Antigravity 原生自动标题生成能力并在前端和编排器做非破坏性精简展示";
    let gen_mock = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks/generate-title"),
        Some(json!({
            "text": raw_verbose_req,
            "use_mock": true,
            "language": "zh"
        })),
    )
    .await;
    assert_eq!(gen_mock.status, 200, "{}", gen_mock.text());
    let gen_mock_json = gen_mock.json();
    assert_eq!(gen_mock_json["generated_by"], "local_compactor");
    assert_eq!(gen_mock_json["compacted"], true);
    assert_eq!(gen_mock_json["description"], raw_verbose_req);
    assert!(
        !lokiro_server::orchestrator::is_overly_long_task_title(
            gen_mock_json["title"].as_str().unwrap()
        ),
        "mock generated title should be concise: {gen_mock_json}"
    );

    let gen_live = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks/generate-title"),
        Some(json!({
            "text": raw_verbose_req,
            "description": "补充验收说明",
            "provider": "antigravity",
            "language": "zh"
        })),
    )
    .await;
    assert_eq!(gen_live.status, 200, "{}", gen_live.text());
    let gen_live_json = gen_live.json();
    assert_eq!(gen_live_json["title"], "优化任务标题精简展示");
    assert_eq!(gen_live_json["compacted"], true);
    assert!(
        gen_live_json["description"]
            .as_str()
            .unwrap()
            .contains(raw_verbose_req)
            && gen_live_json["description"]
                .as_str()
                .unwrap()
                .contains("补充验收说明"),
        "live generated description should preserve full requirement + existing description: {gen_live_json}"
    );
    assert!(
        gen_live_json["generated_by"]
            .as_str()
            .unwrap()
            .starts_with("antigravity:"),
        "expected antigravity generated_by, got {gen_live_json}"
    );

    // 2. Test mock decompose compacts overly long parent title when naming child cases
    let mock_parent = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": raw_verbose_req,
            "description": "",
            "isolation_mode": "shared_lock"
        })),
    )
    .await;
    assert_eq!(mock_parent.status, 201);
    let mock_parent_id = mock_parent.json()["id"].as_str().unwrap().to_string();
    let mock_dec = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{mock_parent_id}/decompose"),
        Some(json!({ "max_subtasks": 2, "use_mock": true })),
    )
    .await;
    assert_eq!(mock_dec.status, 200, "{}", mock_dec.text());
    let mock_children = mock_dec.json()["created_tasks"].as_array().unwrap().clone();
    assert_eq!(mock_children.len(), 2);
    for child in &mock_children {
        let ct = child["title"].as_str().unwrap();
        assert!(
            !lokiro_server::orchestrator::is_overly_long_task_title(ct),
            "mock child title should be compact, got '{ct}'"
        );
    }

    // 3. Test live decompose: parent with overly long title & empty description gets native generated
    //    title backfill; short child stays untouched; overly long child gets compacted non-destructively.
    let live_parent = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": raw_verbose_req,
            "description": "",
            "isolation_mode": "shared_lock",
            "preferred_provider": "antigravity",
            "metadata": {
                "conversation_title": "stale-title-must-be-stripped",
                "force_conversation_title": true
            }
        })),
    )
    .await;
    assert_eq!(live_parent.status, 201);
    let live_parent_id = live_parent.json()["id"].as_str().unwrap().to_string();

    let live_dec = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{live_parent_id}/decompose"),
        Some(json!({ "max_subtasks": 2, "provider": "antigravity" })),
    )
    .await;
    assert_eq!(live_dec.status, 200, "{}", live_dec.text());
    let live_dec_json = live_dec.json();
    let live_children = live_dec_json["created_tasks"].as_array().unwrap();
    assert_eq!(live_children.len(), 2);

    let short_child = live_children
        .iter()
        .find(|t| t["title"] == "Auth Handler")
        .expect("concise child title 'Auth Handler' must stay untouched");
    assert!(
        short_child["metadata"].get("original_title").is_none(),
        "concise child should not be marked compacted: {short_child}"
    );

    let compacted_child = live_children
        .iter()
        .find(|t| t["title"] != "Auth Handler")
        .expect("expected second normalized child");
    let compacted_child_title = compacted_child["title"].as_str().unwrap();
    assert!(
        !lokiro_server::orchestrator::is_overly_long_task_title(compacted_child_title),
        "long agent subtask title should be compacted, got '{compacted_child_title}'"
    );
    assert!(
        compacted_child["metadata"]["original_title"]
            .as_str()
            .unwrap()
            .contains("当前拆解出来的子任务标题非常非常长"),
        "original long subtask title must be preserved in metadata.original_title: {compacted_child}"
    );
    assert!(
        compacted_child["description"]
            .as_str()
            .unwrap()
            .contains("当前拆解出来的子任务标题非常非常长")
            && compacted_child["description"]
                .as_str()
                .unwrap()
                .contains("Detail body for long subtask"),
        "original long subtask title must be preserved in description: {compacted_child}"
    );

    let parent_after_dec = http_request(addr, "GET", &format!("/api/v1/tasks/{live_parent_id}"), None)
        .await
        .json();
    assert_eq!(
        parent_after_dec["title"], "复用原生对话标题生成",
        "overly long parent title should be backfilled with Antigravity generated title: {parent_after_dec}"
    );
    assert_eq!(
        parent_after_dec["description"], raw_verbose_req,
        "empty parent description should preserve the original long title text"
    );
    assert_eq!(
        parent_after_dec["metadata"]["original_title"], raw_verbose_req,
        "parent metadata.original_title should preserve original title"
    );
    assert_eq!(
        parent_after_dec["metadata"]["conversation_generated_title"],
        "复用原生对话标题生成"
    );

    // 4. Test single-task & shared-group live execution:
    //    - Short task title is NOT overwritten even when Antigravity returns a generated title
    //    - Shared group execution does NOT inject `Lokiro Shared` or any `title` into CreateConversation
    let short_task_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Short Title",
            "description": "Must stay intact",
            "isolation_mode": "shared_lock",
            "approval_policy": "none",
            "preferred_provider": "antigravity",
            "write_scope": ["crates/short/**"]
        })),
    )
    .await;
    assert_eq!(short_task_res.status, 201);
    let short_task_id = short_task_res.json()["id"].as_str().unwrap().to_string();

    // Create a shared-group parent with two disjoint sibling subtasks (both approval_policy=none)
    let sg_parent_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "这个共享父任务本身有一个非常非常长而且超过四十四宽度单位的原始标题用于在共享会话执行时验证标题回填能力",
            "description": "",
            "isolation_mode": "shared_lock",
            "approval_policy": "none",
            "preferred_provider": "antigravity"
        })),
    )
    .await;
    assert_eq!(sg_parent_res.status, 201);
    let sg_parent_id = sg_parent_res.json()["id"].as_str().unwrap().to_string();

    for (title, scope) in [
        ("Sibling One", "crates/s1/**"),
        ("Sibling Two", "crates/s2/**"),
    ] {
        let sub = http_request(
            addr,
            "POST",
            &format!("/api/v1/tasks/{sg_parent_id}/subtasks"),
            Some(json!({
                "title": title,
                "description": "Disjoint sibling",
                "created_by_type": "agent",
                "created_by_id": "planner",
                "isolation_mode": "shared_lock",
                "approval_policy": "none",
                "write_scope": [scope],
                "preferred_provider": "antigravity",
                "metadata": {
                    "shared_context_group": sg_parent_id,
                    "conversation_title": "stale-sibling-title",
                    "force_conversation_title": true
                }
            })),
        )
        .await;
        assert_eq!(sub.status, 201, "{}", sub.text());
    }

    // Run short task + shared group siblings via live dispatch
    let run_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [short_task_id, sg_parent_id],
            "max_parallel": 4
        })),
    )
    .await;
    assert_eq!(run_res.status, 201, "{}", run_res.text());
    let run_id = run_res.json()["run"]["id"].as_str().unwrap().to_string();

    let disp_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/runs/{run_id}/dispatch-live"),
        Some(json!({ "provider": "antigravity" })),
    )
    .await;
    assert_eq!(disp_res.status, 200, "{}", disp_res.text());

    // Wait for run completion, approving bottom-up leaf reviews along the way
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let detail = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
            .await
            .json();
        let st = detail["run"]["status"].as_str().unwrap_or("");
        if st == "completed" {
            break;
        }
        if st == "waiting_approval" {
            let apprs = http_request(
                addr,
                "GET",
                &format!("/api/v1/workspaces/{ws_id}/approvals?status=pending"),
                None,
            )
            .await
            .json();
            if let Some(arr) = apprs.as_array() {
                for ap in arr {
                    if let Some(aid) = ap["id"].as_str() {
                        let res = http_request(
                            addr,
                            "POST",
                            &format!("/api/v1/approvals/{aid}/resolve"),
                            Some(json!({
                                "decision": "approved",
                                "decided_by": "human_director",
                                "decision_note": "Verified"
                            })),
                        )
                        .await;
                        assert_eq!(res.status, 200, "{}", res.text());
                    }
                }
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for live run completion: {detail}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Verify short task title was NOT overwritten, while generated title was recorded in metadata
    let short_after = http_request(addr, "GET", &format!("/api/v1/tasks/{short_task_id}"), None)
        .await
        .json();
    assert_eq!(short_after["title"], "Short Title");
    assert_eq!(
        short_after["metadata"]["conversation_generated_title"],
        "Alternate Generated Title"
    );

    // Verify shared group parent title was backfilled with generated title
    let sg_parent_after = http_request(addr, "GET", &format!("/api/v1/tasks/{sg_parent_id}"), None)
        .await
        .json();
    assert_eq!(sg_parent_after["title"], "共享组原生生成标题");
    assert!(
        sg_parent_after["metadata"]["original_title"]
            .as_str()
            .unwrap()
            .contains("这个共享父任务本身有一个非常非常长")
    );

    // Verify NONE of the CreateConversation payloads injected `title` (neither single nor shared group)
    let creates = recorded_creates.lock().unwrap();
    assert!(
        creates.len() >= 4,
        "expected live generate-title + decompose + single + shared CreateConversation calls, got {}",
        creates.len()
    );
    let mut saw_shared_tag = false;
    for req in creates.iter() {
        assert!(
            req.get("title").is_none(),
            "CreateConversation must omit title so Antigravity generates it natively, got {req}"
        );
        if let Some(tags) = req.get("tags").and_then(Value::as_array)
            && tags.iter().any(|t| t.as_str() == Some("shared-context"))
        {
            saw_shared_tag = true;
        }
    }
    assert!(
        saw_shared_tag,
        "expected shared-group CreateConversation to retain 'shared-context' tag"
    );

    ls_handle.abort();
}

#[tokio::test]
async fn workspace_antigravity_project_binding_discovery_resolve_and_orchestrator_propagation() {
    use axum::routing::post;
    use lokiro_runtime::AntigravityConversationAdapter;
    use lokiro_server::state::AntigravitySessionOverride;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    // 1. Start mock Antigravity Language Server implementing Connect HTTP+JSON endpoints.
    let captured_creates: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_creates_srv = captured_creates.clone();
    let ls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ls_addr = ls_listener.local_addr().unwrap();

    let ls_router = Router::new()
        .route(
            "/product.v1.ProjectService/ListProjects",
            post(|| async {
                axum::Json(json!({
                    "projects": [
                        {
                            "id": "proj-lokiro-host",
                            "name": "lokiro",
                            "workspacePaths": ["D:/Users/Desktop/home/code/coding_space/lokiro"]
                        },
                        {
                            "id": "proj-beluga-ls",
                            "name": "beluga-claw",
                            "workspaceUris": ["file:///d%3A/Users/Desktop/home/code/coding_space/"]
                        }
                    ]
                }))
            }),
        )
        .route(
            "/product.v1.ProjectService/CreateProject",
            post(|axum::Json(body): axum::Json<Value>| async move {
                let name = body["name"].as_str().unwrap_or("created").to_string();
                let root = body["rootPath"].as_str().unwrap_or("").to_string();
                axum::Json(json!({
                    "project": {
                        "id": format!("proj-created-{name}"),
                        "name": name,
                        "workspacePaths": [root]
                    }
                }))
            }),
        )
        .route(
            "/product.v1.ConversationService/CreateConversation",
            post(move |axum::Json(body): axum::Json<Value>| {
                let captured = captured_creates_srv.clone();
                async move {
                    captured.lock().await.push(body);
                    axum::Json(json!({
                        "conversation": {
                            "id": "conv-e2e-beluga-1",
                            "projectId": "proj-beluga-ls",
                            "state": {
                                "runState": "RUN_STATE_RUNNING",
                                "summary": ""
                            }
                        }
                    }))
                }
            }),
        )
        .route(
            "/product.v1.ConversationService/GetConversation",
            post(|| async {
                axum::Json(json!({
                    "conversation": {
                        "id": "conv-e2e-beluga-1",
                        "projectId": "proj-beluga-ls",
                        "state": {
                            "runState": "RUN_STATE_IDLE",
                            "updateTime": "2026-12-01T00:00:10Z",
                            "summary": r#"{"subtasks":[{"title":"Leaf A","description":"Do A","write_scope":["src/a/**"]}]}"#
                        }
                    }
                }))
            }),
        );

    let ls_handle = tokio::spawn(async move {
        let _ = axum::serve(ls_listener, ls_router).await;
    });

    // 2. Boot real Lokiro server pointing at mock LS + host workspace = lokiro.
    let store = Store::in_memory().await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (state, _cmd_rx) = AppState::with_port(store, addr.port());
    *state.antigravity_session_override.write().await = Some(AntigravitySessionOverride {
        ls_base_url: Some(format!("http://{ls_addr}")),
        csrf_token: Some("csrf-e2e-test".to_string()),
        host_project_id: Some("proj-lokiro-host".to_string()),
        host_workspace_root: Some(r"D:\Users\Desktop\home\code\coding_space\lokiro".to_string()),
    });
    *state.antigravity_conversation_override.write().await = Some(
        AntigravityConversationAdapter::with_endpoint(
            format!("http://{ls_addr}"),
            "csrf-e2e-test",
            Some("proj-lokiro-host".to_string()),
        )
        .with_poll_interval(Duration::from_millis(10)),
    );

    let app = build_app(state.clone(), None, None);
    let srv_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // 3. Create lokiro (child dir) and beluga-claw (parent dir) workspaces without project IDs.
    let ws_lokiro_res = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "lokiro",
            "root_path": r"D:\Users\Desktop\home\code\coding_space\lokiro"
        })),
    )
    .await;
    assert_eq!(ws_lokiro_res.status, 201, "{}", ws_lokiro_res.text());
    let ws_lokiro_id = ws_lokiro_res.json()["id"].as_str().unwrap().to_string();

    let ws_beluga_res = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({
            "name": "beluga-claw",
            "root_path": r"D:\Users\Desktop\home\code\coding_space"
        })),
    )
    .await;
    assert_eq!(ws_beluga_res.status, 201, "{}", ws_beluga_res.text());
    let ws_beluga_id = ws_beluga_res.json()["id"].as_str().unwrap().to_string();

    // 4. GET /api/v1/antigravity/projects distinguishes parent vs child strictly!
    let projects_res = http_request(addr, "GET", "/api/v1/antigravity/projects", None).await;
    assert_eq!(projects_res.status, 200, "{}", projects_res.text());
    let projects_json = projects_res.json();
    assert_eq!(projects_json["available"], true);
    assert_eq!(projects_json["host_project_id"], "proj-lokiro-host");
    assert_eq!(
        projects_json["host_workspace_root"],
        "D:/Users/Desktop/home/code/coding_space/lokiro"
    );
    let bindings = projects_json["workspace_bindings"].as_array().unwrap();
    let lokiro_binding = bindings
        .iter()
        .find(|b| b["workspace_id"] == ws_lokiro_id)
        .expect("lokiro binding");
    assert_eq!(lokiro_binding["status"], "host_matched");
    assert_eq!(lokiro_binding["matched_project_id"], "proj-lokiro-host");

    let beluga_binding = bindings
        .iter()
        .find(|b| b["workspace_id"] == ws_beluga_id)
        .expect("beluga binding");
    assert_eq!(beluga_binding["status"], "mismatch");
    assert_eq!(beluga_binding["matched_project_id"], "proj-beluga-ls");
    assert!(beluga_binding["warning"].as_str().unwrap().contains("beluga-claw"));

    // 5. GET /api/v1/workspaces/sessions & connectors/status expose binding status & mismatch warning.
    let sessions_res = http_request(addr, "GET", "/api/v1/workspaces/sessions", None).await;
    assert_eq!(sessions_res.status, 200, "{}", sessions_res.text());
    let sess_groups = sessions_res.json()["workspaces"].as_array().unwrap().clone();
    let beluga_grp = sess_groups
        .iter()
        .find(|g| g["workspace"]["id"] == ws_beluga_id)
        .expect("beluga session group");
    assert_eq!(beluga_grp["project_binding_status"], "mismatch");
    assert_eq!(beluga_grp["host_antigravity_project_id"], "proj-lokiro-host");

    let conn_res = http_request(
        addr,
        "GET",
        &format!("/api/v1/workspaces/{ws_beluga_id}/connectors/status"),
        None,
    )
    .await;
    assert_eq!(conn_res.status, 200, "{}", conn_res.text());
    let conn_json = conn_res.json();
    assert_eq!(conn_json["project_binding_status"], "mismatch");
    assert_eq!(conn_json["host_antigravity_project_id"], "proj-lokiro-host");
    assert_eq!(
        conn_json["host_workspace_root"],
        "D:/Users/Desktop/home/code/coding_space/lokiro"
    );

    // 6. POST /api/v1/workspaces/{id}/antigravity-project/resolve auto-matches beluga-claw & persists!
    let resolve_beluga = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_beluga_id}/antigravity-project/resolve"),
        Some(json!({})),
    )
    .await;
    assert_eq!(resolve_beluga.status, 200, "{}", resolve_beluga.text());
    let resolve_json = resolve_beluga.json();
    assert_eq!(resolve_json["resolved"], true);
    assert_eq!(resolve_json["source"], "ls_project_match");
    assert_eq!(resolve_json["workspace"]["antigravity_project_id"], "proj-beluga-ls");
    assert_eq!(resolve_json["binding"]["status"], "bound");

    // 7. Create a third workspace via /api/v1/tasks/by-path & resolve via CreateProject fallback.
    let by_path_res = http_request(
        addr,
        "POST",
        "/api/v1/tasks/by-path",
        Some(json!({
            "working_path": r"D:\Users\Desktop\home\code\gamma-app",
            "workspace_name": "gamma-app",
            "title": "Gamma Task"
        })),
    )
    .await;
    assert_eq!(by_path_res.status, 201, "{}", by_path_res.text());
    let ws_gamma_id = by_path_res.json()["workspace"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let resolve_gamma = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_gamma_id}/antigravity-project/resolve"),
        Some(json!({ "create_if_missing": true })),
    )
    .await;
    assert_eq!(resolve_gamma.status, 200, "{}", resolve_gamma.text());
    let rg_json = resolve_gamma.json();
    assert_eq!(rg_json["resolved"], true);
    assert_eq!(rg_json["created_project"], true);
    assert_eq!(rg_json["source"], "ls_project_created");
    assert_eq!(
        rg_json["workspace"]["antigravity_project_id"],
        "proj-created-gamma-app"
    );

    // 8. PATCH /api/v1/workspaces/{id} updates fields and clears/sets antigravity_project_id.
    let patch_res = http_request(
        addr,
        "PATCH",
        &format!("/api/v1/workspaces/{ws_gamma_id}"),
        Some(json!({
            "name": "gamma-app-v2",
            "antigravity_project_id": null
        })),
    )
    .await;
    assert_eq!(patch_res.status, 200, "{}", patch_res.text());
    let patched = patch_res.json();
    assert_eq!(patched["name"], "gamma-app-v2");
    assert!(patched.get("antigravity_project_id").is_none());

    // 9. Trigger live decompose on beluga-claw: verify projectId is proj-beluga-ls, title is omitted
    //    (native auto-titling), and prompt includes Workspace Name & Workspace Root Path.
    let task_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_beluga_id}/tasks"),
        Some(json!({
            "title": "Fix Beluga Routing",
            "description": "Ensure tasks route to beluga-claw",
            "preferred_provider": "antigravity"
        })),
    )
    .await;
    assert_eq!(task_res.status, 201, "{}", task_res.text());
    let beluga_task_id = task_res.json()["id"].as_str().unwrap().to_string();

    let dec_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/tasks/{beluga_task_id}/decompose"),
        Some(json!({
            "use_mock": false,
            "provider": "antigravity",
            "max_subtasks": 1
        })),
    )
    .await;
    assert_eq!(dec_res.status, 200, "{}", dec_res.text());

    let creates = captured_creates.lock().await;
    assert_eq!(creates.len(), 1);
    assert_eq!(creates[0]["projectId"], "proj-beluga-ls");
    assert!(
        creates[0].get("title").is_none(),
        "default CreateConversation must omit title to preserve native auto-titling, got: {}",
        creates[0]
    );
    let create_prompt = creates[0]["prompt"][0]["text"].as_str().unwrap();
    assert!(
        create_prompt.contains("Workspace Name: `beluga-claw`")
            && create_prompt.contains("Workspace Root Path: `D:/Users/Desktop/home/code/coding_space`"),
        "missing workspace identity in prompt: {create_prompt}"
    );

    srv_handle.abort();
    ls_handle.abort();
}
