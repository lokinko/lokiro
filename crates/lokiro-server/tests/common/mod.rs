#![allow(dead_code)]

use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use axum::Router;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use uuid::Uuid;

use lokiro_mcp::build_streamable_http_service_with_managers;
use lokiro_runtime::resolve_git_binary;
use lokiro_server::app::build_app;
use lokiro_server::orchestrator::spawn_orchestrator;
use lokiro_server::state::AppState;
use lokiro_store::Store;

pub struct HttpResponse { pub status: u16, pub body: Vec<u8> }

impl HttpResponse {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| { panic!("invalid JSON (status {}): {e}\n{}", self.status, String::from_utf8_lossy(&self.body)) })
    }

    pub fn text(&self) -> String { String::from_utf8_lossy(&self.body).into_owned() }
}

pub async fn api_req(addr: SocketAddr, method: &str, path: &str, body: Option<Value>, expected: u16) -> Value {
    let res = http_request(addr, method, path, body).await;
    assert_eq!(res.status, expected, "{method} {path} failed: {}", res.text());
    if res.body.is_empty() { Value::Null } else { res.json() }
}

pub async fn api_ok(addr: SocketAddr, method: &str, path: &str, body: Option<Value>) -> Value {
    let res = http_request(addr, method, path, body).await;
    assert!((200..300).contains(&res.status), "{method} {path} failed ({}): {}", res.status, res.text());
    if res.body.is_empty() { Value::Null } else { res.json() }
}
pub async fn ok_post(addr: SocketAddr, path: &str, body: Value) -> Value { api_ok(addr, "POST", path, Some(body)).await }
pub async fn ok_patch(addr: SocketAddr, path: &str, body: Value) -> Value { api_ok(addr, "PATCH", path, Some(body)).await }

pub async fn api_get(addr: SocketAddr, path: &str) -> Value { api_req(addr, "GET", path, None, 200).await }
pub async fn api_post(addr: SocketAddr, path: &str, body: Value, expected: u16) -> Value { api_req(addr, "POST", path, Some(body), expected).await }
pub async fn api_patch(addr: SocketAddr, path: &str, body: Value, expected: u16) -> Value { api_req(addr, "PATCH", path, Some(body), expected).await }
pub async fn api_put(addr: SocketAddr, path: &str, body: Value, expected: u16) -> Value { api_req(addr, "PUT", path, Some(body), expected).await }
pub async fn api_del(addr: SocketAddr, path: &str, expected: u16) -> Value { api_req(addr, "DELETE", path, None, expected).await }

pub fn jstr<'a>(v: &'a Value, k: &str) -> &'a str { v[k].as_str().unwrap_or_else(|| panic!("missing str {k}: {v}")) }
pub fn jid(v: &Value) -> String { jstr(v, "id").to_string() }

pub async fn create_ws_body(addr: SocketAddr, body: Value) -> String { jid(&api_post(addr, "/api/v1/workspaces", body, 201).await) }

pub async fn create_ws(addr: SocketAddr, name: &str, root: &Path, default_isolation: &str) -> String {
    create_ws_body(addr, json!({ "name": name, "root_path": root.to_string_lossy(), "default_isolation": default_isolation })).await
}

pub async fn create_task(addr: SocketAddr, ws_id: &str, body: Value) -> Value {
    api_post(addr, &format!("/api/v1/workspaces/{ws_id}/tasks"), body, 201).await
}

pub async fn create_task_id(addr: SocketAddr, ws_id: &str, body: Value) -> String { jid(&create_task(addr, ws_id, body).await) }

pub async fn create_edge(addr: SocketAddr, ws_id: &str, from: impl AsRef<str>, to: impl AsRef<str>, kind: &str) -> Value {
    api_post(addr, &format!("/api/v1/workspaces/{ws_id}/edges"), json!({ "from_task_id": from.as_ref(), "to_task_id": to.as_ref(), "kind": kind }), 201).await
}

pub async fn resolve_approval(addr: SocketAddr, aid: impl AsRef<str>, decision: &str, note: &str) -> Value {
    api_post(addr, &format!("/api/v1/approvals/{}/resolve", aid.as_ref()), json!({ "decision": decision, "decided_by": "human_director", "decision_note": note }), 200).await
}

pub async fn wait_until<F, Fut, T>(timeout: Duration, label: &str, mut f: F) -> T
where
    F: FnMut() -> Fut, Fut: Future<Output = Result<T, String>>,
{
    let deadline = Instant::now() + timeout;
    let mut last_err;
    loop {
        match f().await { Ok(v) => return v, Err(e) => last_err = e }
        assert!(Instant::now() < deadline, "timed out waiting for {label}: {last_err}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

pub async fn wait_run<F, T>(addr: SocketAddr, run_id: &str, timeout: Duration, label: &str, mut pred: F) -> T
where
    F: FnMut(&Value) -> Option<T>,
{
    let deadline = Instant::now() + timeout;
    loop {
        let detail = api_get(addr, &format!("/api/v1/runs/{run_id}")).await;
        if let Some(v) = pred(&detail) { return v; }
        assert!(Instant::now() < deadline, "timed out waiting for {label}: {detail}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

pub async fn wait_run_status(addr: SocketAddr, run_id: &str, timeout: Duration, status: &str) -> Value {
    wait_run(addr, run_id, timeout, &format!("run {status}"), |d| (d["run"]["status"] == status).then(|| d.clone())).await
}

pub async fn wait_approvals<F, T>(addr: SocketAddr, ws_id: &str, timeout: Duration, label: &str, mut pred: F) -> T
where
    F: FnMut(&[Value]) -> Option<T>,
{
    let deadline = Instant::now() + timeout;
    loop {
        let list = api_get(addr, &format!("/api/v1/approvals?workspace_id={ws_id}&status=pending")).await;
        if let Some(v) = list.as_array().and_then(|arr| pred(arr)) { return v; }
        assert!(Instant::now() < deadline, "timed out waiting for {label}: {list}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

pub async fn approve_all_pending(addr: SocketAddr, ws_id: &str, expected_count: usize, note: &str) {
    let list = api_get(addr, &format!("/api/v1/approvals?workspace_id={ws_id}&status=pending")).await;
    let arr = list.as_array().unwrap();
    assert_eq!(arr.len(), expected_count, "expected {expected_count} pending approvals: {list}");
    for a in arr { resolve_approval(addr, jstr(a, "id"), "approved", note).await; }
}

pub struct TestEnv {
    pub tmp: TempDirGuard,
    pub repo_dir: PathBuf,
    pub srv: TestServer,
    pub addr: SocketAddr,
}

impl TestEnv {
    pub async fn git(prefix: &str) -> Self {
        let tmp = TempDirGuard::new(prefix);
        let repo_dir = tmp.path.join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        init_git_repo(&repo_dir);
        let srv = spawn_test_server(&tmp.path.join("lokiro.db"), None).await;
        let addr = srv.addr;
        Self { tmp, repo_dir, srv, addr }
    }

    pub async fn plain(prefix: &str, web_dist: Option<PathBuf>) -> Self {
        let tmp = TempDirGuard::new(prefix);
        let repo_dir = tmp.path.join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        let srv = spawn_test_server(&tmp.path.join("lokiro.db"), web_dist).await;
        let addr = srv.addr;
        Self { tmp, repo_dir, srv, addr }
    }
}

pub async fn http_request(addr: SocketAddr, method: &str, path: &str, json_body: Option<Value>) -> HttpResponse {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let body_bytes = json_body.map(|v| serde_json::to_vec(&v).unwrap()).unwrap_or_default();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAccept: application/json\r\n");
    if !body_bytes.is_empty() { req.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body_bytes.len())); }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    if !body_bytes.is_empty() { stream.write_all(&body_bytes).await.unwrap(); }
    stream.flush().await.unwrap();

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let header_end = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let header_str = String::from_utf8_lossy(&raw[..header_end]);
    let mut lines = header_str.split("\r\n");
    let status: u16 = lines.next().unwrap().split_whitespace().nth(1).unwrap().parse().unwrap();
    let is_chunked = lines.any(|l| { let low = l.to_ascii_lowercase(); low.starts_with("transfer-encoding:") && low.contains("chunked") });
    let body_raw = &raw[header_end + 4..];
    let body = if is_chunked { decode_chunked(body_raw) } else { body_raw.to_vec() };
    HttpResponse { status, body }
}

pub fn decode_chunked(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(pos) = data.windows(2).position(|w| w == b"\r\n") {
        let size_hex = std::str::from_utf8(&data[..pos]).unwrap().trim().split(';').next().unwrap().trim();
        let Ok(len) = usize::from_str_radix(size_hex, 16) else { break; };
        data = &data[pos + 2..];
        if len == 0 { break; }
        let take = len.min(data.len());
        out.extend_from_slice(&data[..take]);
        data = &data[take..];
        if data.starts_with(b"\r\n") { data = &data[2..]; }
    }
    out
}

pub struct TestWsClient { reader: BufReader<tokio::net::tcp::OwnedReadHalf>, writer: tokio::net::tcp::OwnedWriteHalf }

impl TestWsClient {
    pub async fn connect(addr: SocketAddr, path: &str) -> Self {
        let stream = TcpStream::connect(addr).await.expect("connect to test WS server");
        let (read_half, mut write_half) = stream.into_split();
        let req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n");
        write_half.write_all(req.as_bytes()).await.unwrap();
        write_half.flush().await.unwrap();

        let mut reader = BufReader::new(read_half);
        let mut status_line = String::new();
        reader.read_line(&mut status_line).await.unwrap();
        assert!(status_line.contains("101"), "expected 101 Switching Protocols, got: {status_line}");
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            if line == "\r\n" || line.is_empty() { break; }
        }
        Self { reader, writer: write_half }
    }

    pub async fn next_text_frame(&mut self, timeout: Duration) -> Option<String> {
        tokio::time::timeout(timeout, async {
            let mut assembled = Vec::new();
            let mut reading_text = false;
            loop {
                let mut hdr = [0u8; 2];
                if self.reader.read_exact(&mut hdr).await.is_err() { return None; }
                let fin = (hdr[0] & 0x80) != 0;
                let opcode = hdr[0] & 0x0F;
                let masked = (hdr[1] & 0x80) != 0;
                let payload_len: usize = match (hdr[1] & 0x7F) as u64 {
                    126 => { let mut ext = [0u8; 2]; self.reader.read_exact(&mut ext).await.ok()?; u16::from_be_bytes(ext) as usize }
                    127 => { let mut ext = [0u8; 8]; self.reader.read_exact(&mut ext).await.ok()?; u64::from_be_bytes(ext) as usize }
                    n => n as usize,
                };
                let mask = if masked {
                    let mut m = [0u8; 4];
                    self.reader.read_exact(&mut m).await.ok()?;
                    Some(m)
                } else { None };
                let mut payload = vec![0u8; payload_len];
                self.reader.read_exact(&mut payload).await.ok()?;
                if let Some(m) = mask { for (i, b) in payload.iter_mut().enumerate() { *b ^= m[i % 4]; } }
                match opcode {
                    0x8 => return None,
                    0x9 => { let _ = self.writer.write_all(&[0x8A, 0x80, 0, 0, 0, 0]).await; continue; }
                    0xA => continue,
                    0x1 => { reading_text = true; assembled.extend_from_slice(&payload); }
                    0x0 if reading_text => { assembled.extend_from_slice(&payload); }
                    _ => continue,
                }
                if fin && reading_text { return String::from_utf8(assembled).ok(); }
            }
        }).await.ok().flatten()
    }
}

pub struct TempDirGuard { pub path: PathBuf }

impl TempDirGuard {
    pub fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self { path: dir }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.path); }
}

pub fn init_git_repo(repo_dir: &Path) {
    let run_git = |args: &[&str]| {
        let out = Command::new(resolve_git_binary()).args(args).current_dir(repo_dir).output().expect("spawn git");
        assert!(out.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
    };
    run_git(&["init"]);
    run_git(&["config", "user.name", "Lokiro Test"]);
    run_git(&["config", "user.email", "lokiro-test@example.com"]);
    std::fs::write(repo_dir.join("README.md"), "# Lokiro Test Repo\n").unwrap();
    run_git(&["add", "-A"]);
    run_git(&["commit", "-m", "chore: initial commit"]);
}

pub fn resolve_git_base_branch(repo_dir: &Path) -> String {
    for attempt in 0..5 {
        if let Ok(out) = Command::new(resolve_git_binary()).args(["rev-parse", "--abbrev-ref", "HEAD"]).current_dir(repo_dir).output()
            && out.status.success()
        {
            let branch = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !branch.is_empty() && branch != "HEAD" { return branch; }
        }
        if attempt < 4 { std::thread::sleep(Duration::from_millis(25)); }
    }
    let fallback = std::fs::read_to_string(repo_dir.join(".git").join("HEAD")).ok()
        .and_then(|head| head.trim().strip_prefix("ref: refs/heads/").map(str::to_string)).unwrap_or_default();
    assert!(!fallback.is_empty(), "failed to resolve non-empty base branch for {}", repo_dir.display());
    fallback
}

pub struct TestServer {
    pub addr: SocketAddr,
    pub state: AppState,
    pub _orch_handle: JoinHandle<()>,
    pub _srv_handle: JoinHandle<()>,
}

pub async fn spawn_test_server(db_path: &Path, web_dist: Option<PathBuf>) -> TestServer {
    let store = Store::connect_path(db_path).await.expect("connect sqlite store");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ephemeral port");
    let addr = listener.local_addr().unwrap();
    let (state, cmd_rx) = AppState::with_port(store, addr.port());
    let orch_handle = spawn_orchestrator(state.clone(), cmd_rx);
    let mcp_service = build_streamable_http_service_with_managers(state.store.clone(), state.worktree_mgr.clone(), state.lease_mgr.clone());
    let app = build_app(state.clone(), Some(Router::new().nest_service("/mcp", mcp_service)), web_dist);
    let srv_handle = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
    TestServer { addr, state, _orch_handle: orch_handle, _srv_handle: srv_handle }
}

pub async fn read_http_json_req(sock: &mut TcpStream) -> Option<(String, Value)> {
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end;
    loop {
        let n = sock.read(&mut chunk).await.ok()?;
        if n == 0 { return None; }
        raw.extend_from_slice(&chunk[..n]);
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") { header_end = pos + 4; break; }
    }
    let req_headers = String::from_utf8_lossy(&raw[..header_end]).into_owned();
    let content_len = req_headers.lines().find_map(|line| {
        let (name, val) = line.split_once(':')?;
        name.trim().eq_ignore_ascii_case("content-length").then(|| val.trim().parse::<usize>().ok()).flatten()
    }).unwrap_or(0);
    while raw.len() < header_end + content_len {
        let n = sock.read(&mut chunk).await.ok()?;
        if n == 0 { break; }
        raw.extend_from_slice(&chunk[..n]);
    }
    let body_raw = &raw[header_end..(header_end + content_len).min(raw.len())];
    Some((req_headers, serde_json::from_slice(body_raw).unwrap_or(Value::Null)))
}

pub async fn write_http_json(sock: &mut TcpStream, status: u16, body: &Value) {
    let body_str = serde_json::to_string(body).unwrap();
    let reason = if status == 200 { "OK" } else { "ERR" };
    let resp = format!("HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_str}", body_str.len());
    let _ = sock.write_all(resp.as_bytes()).await;
}

pub async fn spawn_json_mock_status<F, Fut>(handler: F) -> (SocketAddr, JoinHandle<()>)
where
    F: Fn(String, Value) -> Fut + Send + Sync + 'static, Fut: Future<Output = (u16, Value)> + Send,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handler = std::sync::Arc::new(handler);
    let handle = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let h = handler.clone();
            tokio::spawn(async move {
                if let Some((headers, body)) = read_http_json_req(&mut sock).await {
                    let (status, resp) = h(headers, body).await;
                    write_http_json(&mut sock, status, &resp).await;
                }
            });
        }
    });
    (addr, handle)
}

pub async fn spawn_json_mock<F, Fut>(handler: F) -> (SocketAddr, JoinHandle<()>)
where
    F: Fn(String, Value) -> Fut + Send + Sync + 'static, Fut: Future<Output = Value> + Send,
{
    let handler = std::sync::Arc::new(handler);
    spawn_json_mock_status(move |h, b| {
        let f = handler.clone();
        async move { (200, f(h, b).await) }
    }).await
}

pub async fn bind_mock() -> (TcpListener, SocketAddr) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = l.local_addr().unwrap();
    (l, a)
}

pub async fn next_req(l: &TcpListener) -> (TcpStream, String, Value) {
    let (mut sock, _) = l.accept().await.unwrap();
    let (hdr, body) = read_http_json_req(&mut sock).await.unwrap_or_default();
    (sock, hdr, body)
}

pub async fn spawn_router(router: Router) -> (SocketAddr, JoinHandle<()>) {
    let (l, a) = bind_mock().await;
    let h = tokio::spawn(async move { let _ = axum::serve(l, router).await; });
    (a, h)
}

pub fn conv_json(id: impl AsRef<str>, state: &str, summary: impl AsRef<str>) -> Value {
    json!({ "conversation": { "id": id.as_ref(), "state": { "runState": state, "summary": summary.as_ref() } } })
}

pub fn mk_task_node(id: &str, ws_id: &str, title: &str, status: lokiro_core::TaskStatus, iso: lokiro_core::IsolationMode) -> lokiro_core::TaskNode {
    let now = chrono::Utc::now();
    lokiro_core::TaskNode {
        id: id.into(), workspace_id: ws_id.into(), title: title.into(), description: "".into(), status, priority: 10, isolation_mode: iso, approval_policy: lokiro_core::ApprovalPolicy::OnComplete,
        discovery_policy: lokiro_core::DiscoveryPolicy::default(), write_scope: vec![], read_scope: vec![], context_doc_ids: vec![], assigned_agent_id: None, preferred_provider: None,
        created_by_type: lokiro_core::TaskAuthorType::Human, created_by_id: "human_director".into(),
        parent_task_id: None, kanban_column: status.as_str().into(), position_x: 0.0, position_y: 0.0, version: 1, metadata: json!({}), created_at: now, updated_at: now,
    }
}

pub fn mk_agent_info(id: &str, ws_id: &str, name: &str, provider: lokiro_core::AgentProvider, transport: lokiro_core::AgentTransport) -> lokiro_core::AgentInfo {
    let now = chrono::Utc::now();
    lokiro_core::AgentInfo {
        id: id.into(), workspace_id: ws_id.into(), name: name.into(), provider, transport, status: lokiro_core::AgentStatus::Idle, capabilities: vec![], current_task_id: None, last_heartbeat_at: now, metadata: json!({}), registered_at: now,
    }
}

pub fn mk_approval_req(id: &str, ws_id: &str, run_id: Option<&str>, task_id: Option<&str>, agent_id: Option<&str>, kind: lokiro_core::ApprovalKind, title: &str) -> lokiro_core::ApprovalRequest {
    lokiro_core::ApprovalRequest {
        id: id.into(), workspace_id: ws_id.into(), run_id: run_id.map(Into::into), task_id: task_id.map(Into::into), agent_id: agent_id.map(Into::into), kind, title: title.into(), description: "".into(),
        payload: json!({}), status: lokiro_core::ApprovalStatus::Pending, decided_by: None, decision_note: None, created_at: chrono::Utc::now(), decided_at: None,
    }
}

pub fn git_commit_file(repo_dir: &Path, rel: &str, content: &str, msg: &str) {
    let p = repo_dir.join(rel);
    if let Some(par) = p.parent() { std::fs::create_dir_all(par).unwrap(); }
    std::fs::write(&p, content).unwrap();
    for args in [vec!["add", "-A"], vec!["commit", "-m", msg]] {
        let out = Command::new(resolve_git_binary()).args(&args).current_dir(repo_dir).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }
}

pub async fn wait_approval<F>(addr: SocketAddr, ws_id: &str, timeout: Duration, label: &str, mut pred: F) -> Value
where
    F: FnMut(&Value) -> bool,
{ wait_approvals(addr, ws_id, timeout, label, |arr| arr.iter().find(|a| pred(a)).cloned()).await }

pub async fn wait_conflict_status(addr: SocketAddr, ws_id: &str, run_id: &str, timeout: Duration, status: &str) -> Value {
    let deadline = Instant::now() + timeout;
    loop {
        let list = api_get(addr, &format!("/api/v1/workspaces/{ws_id}/worktree-conflicts?run_id={run_id}")).await;
        if let Some(c) = list.as_array().and_then(|arr| arr.iter().find(|c| c["status"] == status)) { return c.clone(); }
        assert!(Instant::now() < deadline, "timed out waiting for conflict status '{status}': {list}");
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

pub async fn spawn_agy_mock<F>(prefix: &'static str, on_create: F) -> (SocketAddr, JoinHandle<()>)
where
    F: Fn(&str, &str, &Value) -> String + Send + Sync + 'static,
{
    let seq = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let sums = std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::<String, String>::new()));
    let on_create = std::sync::Arc::new(on_create);
    spawn_json_mock(move |headers, body| {
        let (seq, sums, on_create) = (seq.clone(), sums.clone(), on_create.clone());
        async move {
            if headers.contains("CreateConversation") {
                let cid = format!("{prefix}-{}", seq.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1);
                let prompt = body["prompt"][0]["text"].as_str().unwrap_or_default();
                let sum = on_create(&cid, prompt, &body);
                sums.lock().unwrap().insert(cid.clone(), sum);
                conv_json(cid, "RUN_STATE_RUNNING", "")
            } else {
                let cid = body["conversationId"].as_str().unwrap_or_default().to_string();
                let sum = sums.lock().unwrap().get(&cid).cloned().unwrap_or_default();
                conv_json(cid, "RUN_STATE_IDLE", sum)
            }
        }
    }).await
}
