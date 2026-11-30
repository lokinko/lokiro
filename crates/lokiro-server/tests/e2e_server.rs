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
use lokiro_runtime::{ApprovalDecision, RuntimeApprovalRequest};
use lokiro_server::app::build_app;
use lokiro_server::orchestrator::{spawn_approval_bridge_relay, spawn_orchestrator};
use lokiro_server::state::AppState;
use lokiro_store::Store;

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
    loop {
        let Some(pos) = data.windows(2).position(|w| w == b"\r\n") else {
            break;
        };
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
        let out = Command::new("git")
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
    let app = build_app(state, Some(mcp_router), web_dist);

    let srv_handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    TestServer {
        addr,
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

    // 5. Dry-run compile from mid-node T2
    let compile_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/compile"),
        Some(json!({
            "entry_task_ids": [t2_id],
            "unmet_upstream_strategy": "block_and_warn",
            "include_pinned_context": true
        })),
    )
    .await;
    assert_eq!(compile_res.status, 200, "{}", compile_res.text());
    let plan = compile_res.json();
    assert_eq!(plan["has_errors"], false);
    let waves = plan["waves"].as_array().unwrap();
    assert_eq!(waves.len(), 3, "expected 3 waves from T2 -> (T3||T4) -> T5");
    assert_eq!(waves[0]["lanes"].as_array().unwrap().len(), 1);
    assert_eq!(waves[1]["lanes"].as_array().unwrap().len(), 2);
    assert_eq!(waves[2]["lanes"].as_array().unwrap().len(), 1);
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
    let start_res = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({
            "entry_task_ids": [t2_id],
            "unmet_upstream_strategy": "block_and_warn",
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

    // Wait until T3 reaches InReview and T4 reaches Done (waiting for T3 handoff approval)
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let detail = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
            .await
            .json();
        let steps = detail["steps"].as_array().unwrap();
        let t3_step = steps.iter().find(|s| s["task_id"] == t3_id).unwrap();
        let t4_step = steps.iter().find(|s| s["task_id"] == t4_id).unwrap();
        if t3_step["status"] == "in_review" && t4_step["status"] == "done" {
            // Confirm T5 is still blocked behind Wave 1 approval barrier
            let t5_step = steps.iter().find(|s| s["task_id"] == t5_id).unwrap();
            assert_eq!(t5_step["status"], "blocked");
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

    // 9. Approve T3's TaskCompletion handoff & wait for Wave 2 (T5) + Run completion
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

    // Wait for T5 and the WorkflowRun to reach Completed
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let detail = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
            .await
            .json();
        if detail["run"]["status"] == "completed" {
            let steps = detail["steps"].as_array().unwrap();
            let t5_step = steps.iter().find(|s| s["task_id"] == t5_id).unwrap();
            assert_eq!(t5_step["status"], "done");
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
            "unmet_upstream_strategy": "block_and_warn",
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

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let d = http_request(addr, "GET", &format!("/api/v1/runs/{rid}"), None)
            .await
            .json();
        if d["run"]["status"] == "completed" {
            assert_eq!(d["steps"][0]["status"], TaskStatus::Done.as_str());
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

    // 3. tools/list -> all 17 tools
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
    assert_eq!(tools.len(), 17, "expected 17 MCP tools, got {}", tools.len());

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
}
