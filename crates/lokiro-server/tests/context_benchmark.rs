//! Reproducible before-vs-after benchmark for Lokiro context management, token usage,
//! and KV-cache prefix hit rates across GeminiApi, CodexApi, AntigravityConversation,
//! Approval AI Summary, and MCP ContextPacket assembly.

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use axum::Router;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use uuid::Uuid;

use lokiro_core::{
    ApprovalKind, ApprovalPolicy, ApprovalRequest, ApprovalStatus, EdgeKind, IsolationMode,
    TaskAuthorType, estimate_tokens, estimate_usage_cost,
};
use lokiro_mcp::{build_streamable_http_service_with_managers, resources::assemble_context_packet};
use lokiro_runtime::AntigravityConversationAdapter;
use lokiro_server::app::build_app;
use lokiro_server::orchestrator::spawn_orchestrator;
use lokiro_server::state::AppState;
use lokiro_store::{CreateSubtaskInput, Store};

static BENCH_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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

struct HttpResponse {
    status: u16,
    body: Vec<u8>,
}

impl HttpResponse {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| {
            panic!(
                "invalid JSON (status {}): {e}\n{}",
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
    let mut stream = TcpStream::connect(addr).await.unwrap();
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

    let header_end = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let header_str = String::from_utf8_lossy(&raw[..header_end]);
    let mut lines = header_str.split("\r\n");
    let status_line = lines.next().unwrap();
    let status: u16 = status_line.split_whitespace().nth(1).unwrap().parse().unwrap();
    let is_chunked = lines.any(|l| {
        let low = l.to_ascii_lowercase();
        low.starts_with("transfer-encoding:") && low.contains("chunked")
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

struct TestServer {
    addr: SocketAddr,
    state: AppState,
    _orch_handle: JoinHandle<()>,
    _srv_handle: JoinHandle<()>,
}

async fn spawn_test_server(db_path: &Path) -> TestServer {
    let store = Store::connect_path(db_path).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let (state, cmd_rx) = AppState::with_port(store, addr.port());
    let orch_handle = spawn_orchestrator(state.clone(), cmd_rx);
    let mcp_service = build_streamable_http_service_with_managers(
        state.store.clone(),
        state.worktree_mgr.clone(),
        state.lease_mgr.clone(),
    );
    let mcp_router = Router::new().nest_service("/mcp", mcp_service);
    let app = build_app(state.clone(), Some(mcp_router), None);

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

fn lcp_bytes(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count()
}

fn max_lcp_tokens(current: &str, pool: &[String]) -> u64 {
    let cur = current.as_bytes();
    let best_bytes = pool
        .iter()
        .map(|prev| lcp_bytes(cur, prev.as_bytes()))
        .max()
        .unwrap_or(0);
    // Realistic KV-cache block minimum threshold (256 bytes ~= 64 tokens).
    if best_bytes < 256 {
        0
    } else {
        (best_bytes / 4) as u64
    }
}

async fn read_http_req_and_json(sock: &mut TcpStream) -> Option<(String, Value)> {
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end;
    loop {
        let n = sock.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        raw.extend_from_slice(&chunk[..n]);
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
    }
    let headers = String::from_utf8_lossy(&raw[..header_end]).to_string();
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
        let n = sock.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..n]);
    }
    let body_raw = &raw[header_end..(header_end + content_len).min(raw.len())];
    let body_json = serde_json::from_slice(body_raw).unwrap_or(Value::Null);
    Some((headers, body_json))
}

fn make_realistic_doc(slug: &str, title: &str, keyword: &str, tokens: usize) -> String {
    let unit = format!(
        "[{slug}] {title}: enforce strict invariants for {keyword} module, verify deterministic state transitions, validate API contracts and error boundaries.\n"
    );
    let target_bytes = tokens * 4;
    let mut out = String::with_capacity(target_bytes + 256);
    while out.len() < target_bytes {
        out.push_str(&unit);
    }
    out
}

fn make_realistic_assistant_output(label: &str, tokens: usize) -> String {
    let unit = format!(
        "Implemented and verified {label}: updated module logic, ran targeted unit tests, checked edge cases and schema alignment.\n"
    );
    let target_bytes = tokens * 4;
    let mut out = String::with_capacity(target_bytes + 256);
    while out.len() < target_bytes {
        out.push_str(&unit);
    }
    out
}

#[derive(Debug, Default)]
struct ApiTraceEntry {
    input_tokens: u64,
    cache_read_tokens: u64,
    uncached_input_tokens: u64,
    output_tokens: u64,
    input_preview: String,
}

async fn spawn_gemini_kv_mock_server(
    simulated_latency: Duration,
) -> (
    SocketAddr,
    Arc<StdMutex<Vec<ApiTraceEntry>>>,
    JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let traces: Arc<StdMutex<Vec<ApiTraceEntry>>> = Arc::new(StdMutex::new(Vec::new()));
    let cached_prefixes: Arc<StdMutex<Vec<String>>> = Arc::new(StdMutex::new(Vec::new()));
    let traces_srv = Arc::clone(&traces);
    let cache_srv = Arc::clone(&cached_prefixes);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let traces_ref = Arc::clone(&traces_srv);
            let cache_ref = Arc::clone(&cache_srv);
            tokio::spawn(async move {
                let Some((_, body)) = read_http_req_and_json(&mut sock).await else {
                    return;
                };
                tokio::time::sleep(simulated_latency).await;

                let sys_text = body["systemInstruction"]["parts"][0]["text"]
                    .as_str()
                    .unwrap_or("");
                let contents = body["contents"].as_array().cloned().unwrap_or_default();
                let last_user_text = contents
                    .last()
                    .and_then(|c| c["parts"][0]["text"].as_str())
                    .unwrap_or("")
                    .to_string();

                let mut canonical = format!("SYS\n{sys_text}\n");
                for turn in &contents {
                    let role = turn["role"].as_str().unwrap_or("user");
                    let text = turn["parts"][0]["text"].as_str().unwrap_or("");
                    canonical.push_str(&format!("[{role}]\n{text}\n"));
                }

                let total_input = estimate_tokens(&canonical) as u64;
                let (cache_read, out_text) = {
                    let mut pool = cache_ref.lock().unwrap();
                    let hit = max_lcp_tokens(&canonical, &pool).min(total_input);
                    pool.push(canonical);
                    let reply = if last_user_text.contains("Top-Down planning") {
                        json!({
                            "subtasks": [
                                { "title": "Auth Module", "description": "Build auth checks", "write_scope": ["crates/auth/**"] },
                                { "title": "Storage Module", "description": "Build storage layer", "write_scope": ["crates/storage/**"] },
                                { "title": "Billing Module", "description": "Build billing engine", "write_scope": ["crates/billing/**"] }
                            ]
                        })
                        .to_string()
                    } else {
                        make_realistic_assistant_output("Gemini task execution", 1200)
                    };
                    (hit, reply)
                };
                let uncached = total_input.saturating_sub(cache_read);
                let out_tokens = estimate_tokens(&out_text) as u64;

                traces_ref.lock().unwrap().push(ApiTraceEntry {
                    input_tokens: total_input,
                    cache_read_tokens: cache_read,
                    uncached_input_tokens: uncached,
                    output_tokens: out_tokens,
                    input_preview: last_user_text.chars().take(180).collect(),
                });

                let resp_json = json!({
                    "candidates": [{ "content": { "parts": [{ "text": out_text }] } }],
                    "usageMetadata": {
                        "promptTokenCount": total_input,
                        "cachedContentTokenCount": cache_read,
                        "candidatesTokenCount": out_tokens,
                        "totalTokenCount": total_input + out_tokens
                    }
                })
                .to_string();
                let http_resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_json.len(),
                    resp_json
                );
                let _ = sock.write_all(http_resp.as_bytes()).await;
            });
        }
    });

    (addr, traces, handle)
}

async fn spawn_codex_kv_mock_server(
    simulated_latency: Duration,
    approval_mode: bool,
) -> (
    SocketAddr,
    Arc<StdMutex<Vec<ApiTraceEntry>>>,
    JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let traces: Arc<StdMutex<Vec<ApiTraceEntry>>> = Arc::new(StdMutex::new(Vec::new()));
    // Stores full response history per response_id: Vec<String> of [user, assistant, ...]
    let resp_histories: Arc<StdMutex<HashMap<String, Vec<String>>>> =
        Arc::new(StdMutex::new(HashMap::new()));
    // Per prompt_cache_key shard pool of full canonical strings seen so far
    let shard_caches: Arc<StdMutex<HashMap<String, Vec<String>>>> =
        Arc::new(StdMutex::new(HashMap::new()));
    let seq = Arc::new(AtomicUsize::new(0));

    let traces_srv = Arc::clone(&traces);
    let hist_srv = Arc::clone(&resp_histories);
    let shard_srv = Arc::clone(&shard_caches);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let traces_ref = Arc::clone(&traces_srv);
            let hist_ref = Arc::clone(&hist_srv);
            let shard_ref = Arc::clone(&shard_srv);
            let seq_ref = Arc::clone(&seq);

            tokio::spawn(async move {
                let Some((_, body)) = read_http_req_and_json(&mut sock).await else {
                    return;
                };
                tokio::time::sleep(simulated_latency).await;

                let instructions = body["instructions"].as_str().unwrap_or("");
                let input_text = body["input"].as_str().unwrap_or("");
                let cache_key = body["prompt_cache_key"]
                    .as_str()
                    .unwrap_or("_default_")
                    .to_string();
                let prev_id = body["previous_response_id"].as_str();

                let idx = seq_ref.fetch_add(1, Ordering::SeqCst) + 1;
                let resp_id = format!("resp-{idx}");

                let out_text = if approval_mode {
                    json!({
                        "conclusion": "Approved with clean test verification.",
                        "highlights": ["Verified scoped edits"],
                        "verification": "cargo test passed",
                        "risks": [],
                        "recommendation": "approve",
                        "recommendation_reason": "Meets invariants"
                    })
                    .to_string()
                } else if input_text.contains("Top-Down planning") {
                    json!({
                        "subtasks": [
                            { "title": "Auth Module", "description": "Build auth checks", "write_scope": ["crates/auth/**"] },
                            { "title": "Storage Module", "description": "Build storage layer", "write_scope": ["crates/storage/**"] },
                            { "title": "Billing Module", "description": "Build billing engine", "write_scope": ["crates/billing/**"] }
                        ]
                    })
                    .to_string()
                } else {
                    make_realistic_assistant_output("Codex task execution", 1200)
                };

                let mut prior_turns = {
                    let h = hist_ref.lock().unwrap();
                    prev_id
                        .and_then(|pid| h.get(pid).cloned())
                        .unwrap_or_default()
                };

                let mut canonical = format!("INST\n{instructions}\n");
                for t in &prior_turns {
                    canonical.push_str(t);
                    canonical.push('\n');
                }
                canonical.push_str(&format!("[user]\n{input_text}\n"));

                let total_input = estimate_tokens(&canonical) as u64;
                let cache_read = {
                    let mut shards = shard_ref.lock().unwrap();
                    let pool = shards.entry(cache_key).or_default();
                    let hit = max_lcp_tokens(&canonical, pool).min(total_input);
                    pool.push(canonical);
                    hit
                };
                let uncached = total_input.saturating_sub(cache_read);
                let out_tokens = estimate_tokens(&out_text) as u64;

                prior_turns.push(format!("[user]\n{input_text}"));
                prior_turns.push(format!("[assistant]\n{out_text}"));
                hist_ref.lock().unwrap().insert(resp_id.clone(), prior_turns);

                traces_ref.lock().unwrap().push(ApiTraceEntry {
                    input_tokens: total_input,
                    cache_read_tokens: cache_read,
                    uncached_input_tokens: uncached,
                    output_tokens: out_tokens,
                    input_preview: input_text.chars().take(180).collect(),
                });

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
                            "input_tokens": total_input,
                            "output_tokens": out_tokens,
                            "input_tokens_details": { "cached_tokens": cache_read }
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

    (addr, traces, handle)
}

async fn run_resumable_benchmark_workflow(
    provider: &str,
    transport: &str,
    model: &str,
    extra_config: Value,
    traces: &Arc<StdMutex<Vec<ApiTraceEntry>>>,
) -> Value {
    let tmp = TempDirGuard::new(&format!("lokiro-bench-{provider}"));
    let ws_dir = tmp.path.join("workspace");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let srv = spawn_test_server(&tmp.path.join("lokiro.db")).await;
    let addr = srv.addr;

    let ws_id = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({ "name": "Bench WS", "root_path": ws_dir.to_string_lossy() })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 3 pinned docs (~3000 tokens total) + 3 scoped docs (~600 tokens each)
    let mut pinned_doc_ids = Vec::new();
    for (slug, title, kw) in [
        ("arch-core", "Architecture Core", "architecture"),
        ("security-policy", "Security Policy", "security"),
        ("testing-standards", "Testing Standards", "verification"),
    ] {
        let doc = http_request(
            addr,
            "POST",
            &format!("/api/v1/workspaces/{ws_id}/context/docs"),
            Some(json!({
                "slug": slug,
                "title": title,
                "content": make_realistic_doc(slug, title, kw, 1000),
                "pinned": true,
                "tags": []
            })),
        )
        .await
        .json();
        pinned_doc_ids.push(doc["id"].as_str().unwrap().to_string());
    }

    for (slug, title, tag) in [
        ("auth-spec", "Auth Spec", "auth"),
        ("storage-spec", "Storage Spec", "storage"),
        ("billing-spec", "Billing Spec", "billing"),
    ] {
        let r = http_request(
            addr,
            "POST",
            &format!("/api/v1/workspaces/{ws_id}/context/docs"),
            Some(json!({
                "slug": slug,
                "title": title,
                "content": make_realistic_doc(slug, title, tag, 600),
                "pinned": false,
                "tags": [tag]
            })),
        )
        .await;
        assert_eq!(r.status, 201);
    }

    let prof = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/connectors/profiles"),
        Some(json!({
            "name": format!("bench-{provider}"),
            "provider": provider,
            "transport": transport,
            "model": model,
            "extra_config": extra_config
        })),
    )
    .await;
    assert_eq!(prof.status, 201, "{}", prof.text());
    let profile_id = prof.json()["id"].as_str().unwrap().to_string();

    let parent_id = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Platform Rollout",
            "description": "Coordinate auth, storage, and billing modules",
            "status": "ready",
            "preferred_provider": provider,
            "write_scope": ["crates/**"],
            "metadata": {
                "connector_profile_id": profile_id,
                "runtime_hint": transport
            }
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let t0 = Instant::now();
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

    // Wait for all 3 leaf approvals
    let deadline_w0 = Instant::now() + Duration::from_secs(30);
    let w0_approvals = loop {
        let arr = http_request(
            addr,
            "GET",
            &format!("/api/v1/workspaces/{ws_id}/approvals?status=pending"),
            None,
        )
        .await
        .json()
        .as_array()
        .unwrap()
        .clone();
        if arr.len() >= 3 {
            break arr;
        }
        if Instant::now() >= deadline_w0 {
            let detail = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
                .await
                .json();
            let trace_cnt = traces.lock().unwrap().len();
            panic!(
                "timed out waiting for 3 leaf approvals (provider={provider}, traces={trace_cnt}, approvals={arr:?}, run_detail={detail})"
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    let tasks_arr = http_request(addr, "GET", &format!("/api/v1/workspaces/{ws_id}/tasks"), None)
        .await
        .json()
        .as_array()
        .unwrap()
        .clone();
    let billing_id = tasks_arr
        .iter()
        .find(|t| t["title"] == "Billing Module")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Update first pinned doc to v2 before parent roll-up
    let upd = http_request(
        addr,
        "PUT",
        &format!("/api/v1/context/docs/{}", pinned_doc_ids[0]),
        Some(json!({
            "content": make_realistic_doc("arch-core-v2", "Architecture Core v2", "architecture_v2", 1000),
            "summary": "Upgrade arch-core to v2",
            "author": "human_director"
        })),
    )
    .await;
    assert_eq!(upd.status, 200);

    // Approve Auth & Storage, request revision on Billing
    let mut billing_app_id = String::new();
    for appr in &w0_approvals {
        let aid = appr["id"].as_str().unwrap().to_string();
        if appr["task_id"] == billing_id {
            billing_app_id = aid;
        } else {
            let r = http_request(
                addr,
                "POST",
                &format!("/api/v1/approvals/{aid}/resolve"),
                Some(json!({ "decision": "approved" })),
            )
            .await;
            assert_eq!(r.status, 200);
        }
    }

    let rev = http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{billing_app_id}/resolve"),
        Some(json!({
            "decision": "continue",
            "supplement": "Add idempotency key check on billing webhook",
            "auto_redispatch": true
        })),
    )
    .await;
    assert_eq!(rev.status, 200);

    // Wait for Billing revision approval
    let deadline_rev = Instant::now() + Duration::from_secs(30);
    let rev_app_id = loop {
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
            .find(|a| a["task_id"] == billing_id && a["id"] != billing_app_id)
        {
            break found["id"].as_str().unwrap().to_string();
        }
        assert!(Instant::now() < deadline_rev, "timed out waiting for Billing revision approval");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    let approve_rev = http_request(
        addr,
        "POST",
        &format!("/api/v1/approvals/{rev_app_id}/resolve"),
        Some(json!({ "decision": "approved" })),
    )
    .await;
    assert_eq!(approve_rev.status, 200);

    // Wait for run completion
    let deadline_done = Instant::now() + Duration::from_secs(30);
    loop {
        let d = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
            .await
            .json();
        if d["run"]["status"] == "completed" {
            break;
        }
        assert!(Instant::now() < deadline_done, "timed out waiting for run completion: {d}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let wall_ms = t0.elapsed().as_millis() as u64;

    let captured = traces.lock().unwrap();
    let calls = captured.len();
    let total_input_tokens: u64 = captured.iter().map(|t| t.input_tokens).sum();
    let cache_read_tokens: u64 = captured.iter().map(|t| t.cache_read_tokens).sum();
    let uncached_input_tokens: u64 = captured.iter().map(|t| t.uncached_input_tokens).sum();
    let output_tokens: u64 = captured.iter().map(|t| t.output_tokens).sum();
    let cache_hit_pct = if total_input_tokens == 0 {
        0.0
    } else {
        (cache_read_tokens as f64 / total_input_tokens as f64 * 1000.0).round() / 10.0
    };
    let (cost_usd, savings_usd) = estimate_usage_cost(
        model,
        uncached_input_tokens,
        cache_read_tokens,
        0,
        output_tokens,
    );
    let revision_uncached = captured
        .iter()
        .find(|t| t.input_preview.contains("Continue Lokiro") || t.input_preview.contains(&billing_id))
        .map(|_| 0);
    let _ = revision_uncached;
    let rev_turn_uncached = captured
        .iter()
        .rev()
        .nth(1) // penultimate call is typically the revision retry before parent roll-up
        .map(|t| t.uncached_input_tokens)
        .unwrap_or(0);

    json!({
        "calls": calls,
        "total_input_tokens": total_input_tokens,
        "cache_read_tokens": cache_read_tokens,
        "uncached_input_tokens": uncached_input_tokens,
        "cache_hit_pct": cache_hit_pct,
        "estimated_cost_usd": cost_usd,
        "cache_savings_usd": savings_usd,
        "penultimate_uncached_tokens": rev_turn_uncached,
        "wall_ms": wall_ms,
    })
}

async fn run_antigravity_shared_batch_benchmark() -> Value {
    let tmp = TempDirGuard::new("lokiro-bench-antigravity");
    let ws_dir = tmp.path.join("workspace");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let srv = spawn_test_server(&tmp.path.join("lokiro.db")).await;
    let addr = srv.addr;

    let ws_id = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({ "name": "AG Bench WS", "root_path": ws_dir.to_string_lossy() })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    for (slug, title, kw, pinned, tag) in [
        ("pinned-arch", "Pinned Architecture", "system", true, ""),
        ("pinned-sec", "Pinned Security", "security", true, ""),
        ("scoped-auth", "Auth Scoped Guide", "auth", false, "auth"),
        ("scoped-ui", "UI Scoped Guide", "ui", false, "ui"),
    ] {
        let tags = if tag.is_empty() { json!([]) } else { json!([tag]) };
        http_request(
            addr,
            "POST",
            &format!("/api/v1/workspaces/{ws_id}/context/docs"),
            Some(json!({
                "slug": slug,
                "title": title,
                "content": make_realistic_doc(slug, title, kw, 900),
                "pinned": pinned,
                "tags": tags
            })),
        )
        .await;
    }

    let root_id = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Root App",
            "description": "Top goal",
            "status": "ready",
            "preferred_provider": "antigravity"
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let branch_a = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Branch A",
            "description": "Auth work",
            "status": "ready",
            "preferred_provider": "antigravity",
            "write_scope": ["crates/auth/**"]
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let branch_b = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Branch B",
            "description": "UI work",
            "status": "ready",
            "preferred_provider": "antigravity",
            "write_scope": ["web/ui/**"]
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Shared completed upstream setup task referenced by both Branch A siblings
    let base_setup = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Base Setup",
            "description": "Shared core setup",
            "status": "ready",
            "preferred_provider": "antigravity"
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    for down in [&branch_a, &branch_b] {
        http_request(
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
    }

    let a1 = srv
        .state
        .store
        .create_subtask(CreateSubtaskInput {
            workspace_id: ws_id.clone(),
            parent_task_id: branch_a.clone(),
            title: "Auth Core".to_string(),
            description: "Implement auth core".to_string(),
            created_by_type: TaskAuthorType::Agent,
            created_by_id: "planner".to_string(),
            priority: Some(10),
            isolation_mode: Some(IsolationMode::SharedLock),
            approval_policy: Some(ApprovalPolicy::OnComplete),
            write_scope: vec!["crates/auth/core/**".to_string()],
            read_scope: vec![],
            preferred_provider: Some(lokiro_core::AgentProvider::Antigravity),
            edge_kind: Some(EdgeKind::HardDependency),
            metadata: None,
        })
        .await
        .unwrap()
        .task;
    let a2 = srv
        .state
        .store
        .create_subtask(CreateSubtaskInput {
            workspace_id: ws_id.clone(),
            parent_task_id: branch_a.clone(),
            title: "Auth Middleware".to_string(),
            description: "Implement auth middleware".to_string(),
            created_by_type: TaskAuthorType::Agent,
            created_by_id: "planner".to_string(),
            priority: Some(10),
            isolation_mode: Some(IsolationMode::SharedLock),
            approval_policy: Some(ApprovalPolicy::OnComplete),
            write_scope: vec!["crates/auth/mw/**".to_string()],
            read_scope: vec![],
            preferred_provider: Some(lokiro_core::AgentProvider::Antigravity),
            edge_kind: Some(EdgeKind::HardDependency),
            metadata: None,
        })
        .await
        .unwrap()
        .task;

    let b1 = srv
        .state
        .store
        .create_subtask(CreateSubtaskInput {
            workspace_id: ws_id.clone(),
            parent_task_id: branch_b.clone(),
            title: "UI Form".to_string(),
            description: "Build UI form".to_string(),
            created_by_type: TaskAuthorType::Agent,
            created_by_id: "planner".to_string(),
            priority: Some(10),
            isolation_mode: Some(IsolationMode::SharedLock),
            approval_policy: Some(ApprovalPolicy::OnComplete),
            write_scope: vec!["web/ui/form/**".to_string()],
            read_scope: vec![],
            preferred_provider: Some(lokiro_core::AgentProvider::Antigravity),
            edge_kind: Some(EdgeKind::HardDependency),
            metadata: None,
        })
        .await
        .unwrap()
        .task;
    let b2 = srv
        .state
        .store
        .create_subtask(CreateSubtaskInput {
            workspace_id: ws_id.clone(),
            parent_task_id: branch_b.clone(),
            title: "UI Table".to_string(),
            description: "Build UI table".to_string(),
            created_by_type: TaskAuthorType::Agent,
            created_by_id: "planner".to_string(),
            priority: Some(10),
            isolation_mode: Some(IsolationMode::SharedLock),
            approval_policy: Some(ApprovalPolicy::OnComplete),
            write_scope: vec!["web/ui/table/**".to_string()],
            read_scope: vec![],
            preferred_provider: Some(lokiro_core::AgentProvider::Antigravity),
            edge_kind: Some(EdgeKind::HardDependency),
            metadata: None,
        })
        .await
        .unwrap()
        .task;

    for sib in [&a1.id, &a2.id] {
        http_request(
            addr,
            "POST",
            &format!("/api/v1/workspaces/{ws_id}/edges"),
            Some(json!({
                "from_task_id": sib,
                "to_task_id": base_setup,
                "kind": "artifact_handoff"
            })),
        )
        .await;
    }

    // Mock Antigravity ConversationService recording prompts
    let ls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ls_addr = ls_listener.local_addr().unwrap();
    let prompts_cap: Arc<StdMutex<Vec<String>>> = Arc::new(StdMutex::new(Vec::new()));
    let prompts_srv = Arc::clone(&prompts_cap);
    let seq = Arc::new(AtomicUsize::new(0));
    let base_setup_marker = "SHARED_BASE_SETUP_HANDOFF_MARKER_12345";
    let base_setup_handoff = format!(
        "{base_setup_marker}: {}",
        make_realistic_assistant_output("Base Setup", 350)
    );

    let ls_handle = tokio::spawn(async move {
        let conv_summaries: Arc<StdMutex<HashMap<String, String>>> =
            Arc::new(StdMutex::new(HashMap::new()));
        loop {
            let Ok((mut sock, _)) = ls_listener.accept().await else {
                break;
            };
            let prompts_ref = Arc::clone(&prompts_srv);
            let sum_ref = Arc::clone(&conv_summaries);
            let seq_ref = Arc::clone(&seq);
            let base_handoff = base_setup_handoff.clone();
            let base_id = base_setup.clone();
            tokio::spawn(async move {
                let Some((headers, body)) = read_http_req_and_json(&mut sock).await else {
                    return;
                };
                let resp_body = if headers.contains("CreateConversation") {
                    let idx = seq_ref.fetch_add(1, Ordering::SeqCst) + 1;
                    let cid = format!("conv-ag-{idx}");
                    let prompt_text = body["prompt"][0]["text"]
                        .as_str()
                        .unwrap_or("")
                        .to_string();
                    prompts_ref.lock().unwrap().push(prompt_text.clone());

                    let summary = if prompt_text.contains(&format!("task `{base_id}`")) {
                        base_handoff
                    } else if prompt_text.contains("Top-Down planning") {
                        r#"{"subtasks":[]}"#.to_string()
                    } else {
                        "Completed Antigravity batch/step".to_string()
                    };
                    sum_ref.lock().unwrap().insert(cid.clone(), summary);
                    json!({
                        "conversation": {
                            "id": cid,
                            "state": { "runState": "RUN_STATE_RUNNING", "updateTime": "2026-11-30T00:00:00Z", "summary": "" }
                        }
                    })
                } else {
                    let cid = body["conversationId"].as_str().unwrap_or("");
                    let summary = sum_ref
                        .lock()
                        .unwrap()
                        .get(cid)
                        .cloned()
                        .unwrap_or_else(|| "Done".to_string());
                    json!({
                        "conversation": {
                            "id": cid,
                            "state": { "runState": "RUN_STATE_IDLE", "updateTime": "2026-11-30T00:00:02Z", "summary": summary }
                        }
                    })
                };
                let resp_str = resp_body.to_string();
                let http_resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_str.len(),
                    resp_str
                );
                let _ = sock.write_all(http_resp.as_bytes()).await;
            });
        }
    });

    *srv.state.antigravity_conversation_override.write().await = Some(
        AntigravityConversationAdapter::with_endpoint(
            format!("http://{ls_addr}"),
            "bench-csrf",
            None,
        )
        .with_poll_interval(Duration::from_millis(10)),
    );

    let run_res = http_request(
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
    assert_eq!(run_res.status, 201);
    let run_id = run_res.json()["run"]["id"].as_str().unwrap().to_string();

    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let pending = http_request(
            addr,
            "GET",
            &format!("/api/v1/approvals?workspace_id={ws_id}&status=pending"),
            None,
        )
        .await
        .json();
        for appr in pending.as_array().unwrap() {
            let aid = appr["id"].as_str().unwrap();
            http_request(
                addr,
                "POST",
                &format!("/api/v1/approvals/{aid}/resolve"),
                Some(json!({ "decision": "approved" })),
            )
            .await;
        }
        let d = http_request(addr, "GET", &format!("/api/v1/runs/{run_id}"), None)
            .await
            .json();
        if d["run"]["status"] == "completed" {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for AG run: {d}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    ls_handle.abort();

    let prompts = prompts_cap.lock().unwrap().clone();
    let total_prompt_tokens: u64 = prompts.iter().map(|p| estimate_tokens(p) as u64).sum();
    let mut lcp_sum = 0u64;
    let mut lcp_count = 0u64;
    for i in 1..prompts.len() {
        let hit = max_lcp_tokens(&prompts[i], &prompts[..i]);
        lcp_sum += hit;
        lcp_count += 1;
    }
    let avg_lcp = if lcp_count == 0 {
        0.0
    } else {
        (lcp_sum as f64 / lcp_count as f64 * 10.0).round() / 10.0
    };
    let share_pct = if total_prompt_tokens == 0 {
        0.0
    } else {
        (lcp_sum as f64 / total_prompt_tokens as f64 * 1000.0).round() / 10.0
    };
    let branch_a_prompt = prompts
        .iter()
        .find(|p| p.contains("Auth Core") && p.contains("Auth Middleware"))
        .cloned()
        .unwrap_or_default();
    let handoff_occurrences = branch_a_prompt.matches(base_setup_marker).count();

    let _ = (&b1, &b2);
    json!({
        "conversations": prompts.len(),
        "total_prompt_tokens": total_prompt_tokens,
        "sum_cross_conv_lcp_tokens": lcp_sum,
        "avg_cross_conv_lcp_tokens": avg_lcp,
        "cross_conv_prefix_share_pct": share_pct,
        "shared_handoff_occurrences_in_branch_a": handoff_occurrences,
    })
}

async fn run_approval_summary_benchmark() -> Value {
    let (mock_addr, traces, mock_handle) =
        spawn_codex_kv_mock_server(Duration::from_millis(10), true).await;
    let tmp = TempDirGuard::new("lokiro-bench-approval");
    let ws_dir = tmp.path.join("workspace");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let srv = spawn_test_server(&tmp.path.join("lokiro.db")).await;
    let addr = srv.addr;

    let ws_id = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({ "name": "Approval Bench WS", "root_path": ws_dir.to_string_lossy() })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/connectors/profiles"),
        Some(json!({
            "name": "codex-approval",
            "provider": "codex",
            "transport": "codex_api",
            "model": "gpt-4.1",
            "extra_config": { "endpoint_url": format!("http://{mock_addr}/v1/responses") }
        })),
    )
    .await;

    for i in 1..=5 {
        let appr = srv
            .state
            .store
            .create_approval(ApprovalRequest {
                id: Uuid::new_v4().to_string(),
                workspace_id: ws_id.clone(),
                run_id: None,
                task_id: None,
                agent_id: None,
                kind: ApprovalKind::TaskCompletion,
                title: format!("Leaf Task #{i}"),
                description: make_realistic_doc(&format!("desc-{i}"), "Task Summary", "leaf", 400),
                payload: json!({
                    "handoff_summary": make_realistic_assistant_output(&format!("Leaf {i}"), 500),
                    "diff_summary": format!("crates/mod_{i}/lib.rs | 120 +++--\n{}", "+line\n".repeat(120)),
                    "extra_meta": { "wave": 0, "lane": i }
                }),
                status: ApprovalStatus::Pending,
                decided_by: None,
                decision_note: None,
                created_at: chrono::Utc::now(),
                decided_at: None,
            })
            .await
            .unwrap();

        let res = http_request(
            addr,
            "POST",
            &format!("/api/v1/approvals/{}/summarize", appr.id),
            Some(json!({ "provider": "codex", "language": "en" })),
        )
        .await;
        assert_eq!(res.status, 200, "{}", res.text());
    }
    mock_handle.abort();

    let captured = traces.lock().unwrap();
    let total_input: u64 = captured.iter().map(|t| t.input_tokens).sum();
    let cache_read: u64 = captured.iter().map(|t| t.cache_read_tokens).sum();
    let uncached: u64 = captured.iter().map(|t| t.uncached_input_tokens).sum();
    let output: u64 = captured.iter().map(|t| t.output_tokens).sum();
    let hit_pct = (cache_read as f64 / total_input.max(1) as f64 * 1000.0).round() / 10.0;
    let (cost, savings) = estimate_usage_cost("gpt-4.1", uncached, cache_read, 0, output);

    json!({
        "calls": captured.len(),
        "total_input_tokens": total_input,
        "cache_read_tokens": cache_read,
        "uncached_input_tokens": uncached,
        "cache_hit_pct": hit_pct,
        "estimated_cost_usd": cost,
        "cache_savings_usd": savings,
    })
}

async fn run_context_packet_benchmark() -> Value {
    let tmp = TempDirGuard::new("lokiro-bench-packet");
    let ws_dir = tmp.path.join("workspace");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let srv = spawn_test_server(&tmp.path.join("lokiro.db")).await;
    let addr = srv.addr;

    let ws_id = http_request(
        addr,
        "POST",
        "/api/v1/workspaces",
        Some(json!({ "name": "Packet Bench WS", "root_path": ws_dir.to_string_lossy() })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    for (slug, title, tag) in [
        ("billing-doc", "Billing Rules", "billing"),
        ("frontend-doc", "Frontend UI", "frontend"),
        ("storage-doc", "Storage Engine", "storage"),
    ] {
        http_request(
            addr,
            "POST",
            &format!("/api/v1/workspaces/{ws_id}/context/docs"),
            Some(json!({
                "slug": slug,
                "title": title,
                "content": make_realistic_doc(slug, title, tag, 300),
                "pinned": false,
                "tags": [tag]
            })),
        )
        .await;
    }

    let root = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Root Platform",
            "description": make_realistic_doc("root", "Root", "platform", 900),
            "status": "ready",
            "metadata": { "decomposition_summary": make_realistic_doc("dec-r", "Dec", "root", 800) }
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let parent = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/tasks"),
        Some(json!({
            "title": "Data Layer",
            "description": make_realistic_doc("parent", "Data Layer", "storage", 900),
            "status": "ready",
            "parent_task_id": root,
            "metadata": { "decomposition_summary": make_realistic_doc("dec-p", "Dec", "parent", 800) }
        })),
    )
    .await
    .json()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let sib1 = srv
        .state
        .store
        .create_subtask(CreateSubtaskInput {
            workspace_id: ws_id.clone(),
            parent_task_id: parent.clone(),
            title: "WAL Writer".to_string(),
            description: "Write WAL".to_string(),
            created_by_type: TaskAuthorType::Agent,
            created_by_id: "planner".to_string(),
            priority: Some(10),
            isolation_mode: Some(IsolationMode::GitWorktree),
            approval_policy: Some(ApprovalPolicy::OnComplete),
            write_scope: vec!["crates/storage/wal/**".to_string()],
            read_scope: vec![],
            preferred_provider: None,
            edge_kind: Some(EdgeKind::HardDependency),
            metadata: None,
        })
        .await
        .unwrap()
        .task;

    let target = srv
        .state
        .store
        .create_subtask(CreateSubtaskInput {
            workspace_id: ws_id.clone(),
            parent_task_id: parent.clone(),
            title: "Snapshot Compactor".to_string(),
            description: "Compact snapshots".to_string(),
            created_by_type: TaskAuthorType::Agent,
            created_by_id: "planner".to_string(),
            priority: Some(10),
            isolation_mode: Some(IsolationMode::GitWorktree),
            approval_policy: Some(ApprovalPolicy::OnComplete),
            write_scope: vec!["crates/storage/snapshot/**".to_string()],
            read_scope: vec![],
            preferred_provider: None,
            edge_kind: Some(EdgeKind::HardDependency),
            metadata: Some(json!({
                "decomposition_summary": "Touches billing and frontend mentions in summary",
                "human_supplements": [{ "note": "Check billing & frontend edge cases" }],
                "shared_conversation_id": "conv-billing-frontend-123"
            })),
        })
        .await
        .unwrap()
        .task;

    // Link sib1 -> target as upstream handoff AND keep both under parent (causes duplicate handoff before fix)
    http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/edges"),
        Some(json!({
            "from_task_id": target.id,
            "to_task_id": sib1.id,
            "kind": "artifact_handoff"
        })),
    )
    .await;

    srv.state
        .store
        .register_agent(lokiro_core::AgentInfo {
            id: "ag-bench-1".to_string(),
            workspace_id: ws_id.clone(),
            name: "Bench Agent".to_string(),
            provider: lokiro_core::AgentProvider::Mock,
            transport: lokiro_core::AgentTransport::InProcess,
            status: lokiro_core::AgentStatus::Idle,
            capabilities: vec![],
            current_task_id: None,
            last_heartbeat_at: chrono::Utc::now(),
            metadata: json!({}),
            registered_at: chrono::Utc::now(),
        })
        .await
        .unwrap();
    srv.state
        .store
        .claim_task_atomic(&ws_id, None, &sib1.id, "ag-bench-1", Some(300))
        .await
        .unwrap();
    srv.state
        .store
        .submit_task_handoff(
            &ws_id,
            None,
            &sib1.id,
            "ag-bench-1",
            &make_realistic_assistant_output("WAL Writer", 500),
            None,
            false,
        )
        .await
        .unwrap();

    // 10 unrelated tasks with active leases
    for i in 0..8 {
        let other = http_request(
            addr,
            "POST",
            &format!("/api/v1/workspaces/{ws_id}/tasks"),
            Some(json!({
                "title": format!("Unrelated Task {i}"),
                "description": "Unrelated",
                "status": "ready",
                "write_scope": [format!("web/unrelated_{i}/**")]
            })),
        )
        .await
        .json()["id"]
            .as_str()
            .unwrap()
            .to_string();
        srv.state
            .store
            .claim_task_atomic(&ws_id, None, &other, "ag-bench-1", Some(300))
            .await
            .unwrap();
    }

    let run = http_request(
        addr,
        "POST",
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        Some(json!({ "entry_task_ids": [target.id] })),
    )
    .await
    .json()["run"]
        .clone();
    let run_id = run["id"].as_str().unwrap().to_string();

    let packet = assemble_context_packet(
        &srv.state.store,
        &ws_id,
        &target.id,
        Some(&run_id),
        Some(2048),
    )
    .await
    .unwrap();

    let json_bytes = serde_json::to_vec(&packet).unwrap().len();
    let dup_handoffs = packet
        .sibling_tasks
        .iter()
        .filter(|s| {
            s.handoff_summary.is_some()
                && packet
                    .upstream_handoffs
                    .iter()
                    .any(|u| u.task_id == s.task_id && u.handoff_summary.is_some())
        })
        .count();

    let _ = BTreeMap::<String, i64>::new();
    json!({
        "total_estimated_tokens": packet.total_estimated_tokens,
        "json_bytes": json_bytes,
        "scoped_docs_count": packet.scoped_docs.len(),
        "duplicate_sibling_handoffs": dup_handoffs,
        "active_leases_count": packet.active_leases.len(),
    })
}

#[tokio::test]
async fn bench_context_kv_cache_metrics() {
    let _env_guard = BENCH_ENV_LOCK.lock().await;
    unsafe {
        std::env::set_var("GEMINI_API_KEY", "bench-gemini-key");
        std::env::set_var("OPENAI_API_KEY", "bench-openai-key");
    }

    let (gem_addr, gem_traces, gem_srv) =
        spawn_gemini_kv_mock_server(Duration::from_millis(80)).await;
    let gemini = run_resumable_benchmark_workflow(
        "gemini",
        "gemini_api",
        "gemini-2.5-flash",
        json!({ "base_url": format!("http://{gem_addr}/v1beta") }),
        &gem_traces,
    )
    .await;
    gem_srv.abort();

    let (codex_addr, codex_traces, codex_srv) =
        spawn_codex_kv_mock_server(Duration::from_millis(80), false).await;
    let codex = run_resumable_benchmark_workflow(
        "codex",
        "codex_api",
        "gpt-4.1",
        json!({ "endpoint_url": format!("http://{codex_addr}/v1/responses") }),
        &codex_traces,
    )
    .await;
    codex_srv.abort();

    let antigravity = run_antigravity_shared_batch_benchmark().await;
    let approval_summary = run_approval_summary_benchmark().await;
    let context_packet = run_context_packet_benchmark().await;

    let report = json!({
        "gemini": gemini,
        "codex": codex,
        "antigravity": antigravity,
        "approval_summary": approval_summary,
        "context_packet": context_packet,
    });
    println!("BENCH_JSON:{}", serde_json::to_string(&report).unwrap());

    assert!(report["gemini"]["cache_hit_pct"].as_f64().unwrap() > 45.0);
    assert!(report["codex"]["cache_hit_pct"].as_f64().unwrap() > 45.0);
    assert!(report["approval_summary"]["cache_hit_pct"].as_f64().unwrap() > 5.0);
    assert!(report["approval_summary"]["total_input_tokens"].as_u64().unwrap() < 7500);
    assert_eq!(report["antigravity"]["shared_handoff_occurrences_in_branch_a"], 1);
    assert_eq!(report["context_packet"]["scoped_docs_count"], 1);
    assert_eq!(report["context_packet"]["duplicate_sibling_handoffs"], 0);
    assert!(report["context_packet"]["active_leases_count"].as_u64().unwrap() <= 2);
}
