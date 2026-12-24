//! End-to-end integration tests for Sequential Single-Window execution, shared single-window
//! conversation continuity (`Resume`-only, zero `Fork`), REST/WebSocket `execution_mode` APIs,
//! and the 5-action Dialogue Triage Engine (`proceed_as_is`, `answer_in_same_window` with
//! `MAX_CLARIFICATION_ROUNDS` circuit breaker, `append_incremental_context`,
//! `adjust_next_task_content`, and `escalate_to_human` -> `continue_with_supplement` resume).

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::task::JoinHandle;

use lokiro_runtime::AntigravityConversationAdapter;

mod common;
use common::{
    TempDirGuard, TestWsClient, api_get, api_patch, api_post, bind_mock, create_edge,
    create_task_id, create_ws_body, jid, resolve_approval, spawn_test_server, wait_approvals,
    wait_run_status, write_http_json,
};

static SEQ_OPENAI_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn conv_json(id: impl Into<String>, run_state: &str, summary: impl Into<String>) -> Value {
    json!({ "conversation": { "id": id.into(), "state": { "runState": run_state, "summary": summary.into() } } })
}

#[derive(Debug, Clone)]
struct RecordedOpenAiReq {
    resp_id: String,
    is_triage: bool,
    instructions: String,
    input: String,
    previous_response_id: Option<String>,
    prompt_cache_key: Option<String>,
}

/// Spawns a flexible local OpenAI Responses SSE mock server for `CodexApiAdapter`.
///
/// The `responder` closure receives `(call_index_1_based, is_triage, &instructions, &input, previous_response_id)`
/// and returns `(assistant_text, optional_delay)`.
async fn spawn_custom_openai_responses_server<F>(
    responder: F,
) -> (
    SocketAddr,
    Arc<Mutex<Vec<RecordedOpenAiReq>>>,
    Arc<AtomicUsize>,
    JoinHandle<()>,
)
where
    F: Fn(usize, bool, &str, &str, Option<&str>) -> (String, Duration) + Send + Sync + 'static,
{
    let (listener, addr) = bind_mock().await;
    let recorded: Arc<Mutex<Vec<RecordedOpenAiReq>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_srv = Arc::clone(&recorded);
    let exec_seq = Arc::new(AtomicUsize::new(0));
    let triage_seq = Arc::new(AtomicUsize::new(0));
    let active_exec = Arc::new(AtomicUsize::new(0));
    let peak_exec = Arc::new(AtomicUsize::new(0));
    let peak_srv = Arc::clone(&peak_exec);
    let responder = Arc::new(responder);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let rec_ref = Arc::clone(&recorded_srv);
            let exec_seq_ref = Arc::clone(&exec_seq);
            let triage_seq_ref = Arc::clone(&triage_seq);
            let active_ref = Arc::clone(&active_exec);
            let peak_ref = Arc::clone(&peak_srv);
            let resp_fn = Arc::clone(&responder);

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
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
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

                let instructions = body_json["instructions"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                let input = body_json["input"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                let previous_response_id = body_json
                    .get("previous_response_id")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                let prompt_cache_key = body_json
                    .get("prompt_cache_key")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);

                let is_triage = instructions.contains("evaluating a Lokiro single-window agent turn");
                let (call_idx, resp_id) = if is_triage {
                    let idx = triage_seq_ref.fetch_add(1, Ordering::SeqCst) + 1;
                    (idx, format!("triage-{idx}"))
                } else {
                    let cur = active_ref.fetch_add(1, Ordering::SeqCst) + 1;
                    peak_ref.fetch_max(cur, Ordering::SeqCst);
                    let idx = exec_seq_ref.fetch_add(1, Ordering::SeqCst) + 1;
                    (idx, format!("resp-{idx}"))
                };

                let (out_text, delay) = resp_fn(
                    call_idx,
                    is_triage,
                    &instructions,
                    &input,
                    previous_response_id.as_deref(),
                );
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                if !is_triage {
                    active_ref.fetch_sub(1, Ordering::SeqCst);
                }

                rec_ref.lock().unwrap().push(RecordedOpenAiReq {
                    resp_id: resp_id.clone(),
                    is_triage,
                    instructions,
                    input,
                    previous_response_id,
                    prompt_cache_key,
                });

                let created_evt = json!({ "type": "response.created", "response": { "id": resp_id, "model": "gpt-4.1" } });
                let delta_evt = json!({ "type": "response.output_text.delta", "delta": out_text });
                let completed_evt = json!({
                    "type": "response.completed",
                    "response": {
                        "id": resp_id,
                        "model": "gpt-4.1",
                        "usage": {
                            "input_tokens": 120,
                            "output_tokens": 24,
                            "input_tokens_details": { "cached_tokens": 96 }
                        }
                    }
                });
                let sse_body =
                    format!("data: {created_evt}\n\ndata: {delta_evt}\n\ndata: {completed_evt}\n\n");
                let http_resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sse_body.len(),
                    sse_body
                );
                let _ = sock.write_all(http_resp.as_bytes()).await;
            });
        }
    });

    (addr, recorded, peak_exec, handle)
}

async fn collect_ws_event_types_until(
    ws: &mut TestWsClient,
    expected_types: &[&str],
    timeout: Duration,
) -> Vec<Value> {
    let mut events = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if expected_types.iter().all(|t| seen.contains(*t)) {
            break;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        match ws.next_text_frame(remaining.min(Duration::from_millis(250))).await {
            Some(text) => {
                if let Ok(val) = serde_json::from_str::<Value>(&text) {
                    if let Some(et) = val.get("event_type").and_then(Value::as_str) {
                        seen.insert(et.to_string());
                    }
                    events.push(val);
                }
            }
            None => continue,
        }
    }
    events
}

// =============================================================================
// 1. Strict Sequential Execution: Serial Decompose, Priority + Bottom-Up, REST/WS
// =============================================================================

#[tokio::test]
async fn e2e_sequential_single_window_serial_order_priority_decompose_and_rest_ws() {
    let _env_guard = SEQ_OPENAI_ENV_LOCK.lock().await;
    unsafe {
        std::env::set_var("OPENAI_API_KEY", "test-openai-key");
    }

    let exec_order: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let exec_order_srv = Arc::clone(&exec_order);

    let (mock_addr, recorded, peak_exec, mock_handle) =
        spawn_custom_openai_responses_server(move |_idx, is_triage, _sys, input, _prev| {
            if is_triage {
                return ("non-json-fallback".to_string(), Duration::ZERO);
            }
            if input.contains("Top-Down planning") && input.contains("Existing children: 0 / 3") {
                if input.contains("Slow Branch") {
                    return (
                        json!({
                            "subtasks": [{
                                "title": "Leaf From Slow Branch",
                                "description": "Execute slow branch deliverable",
                                "write_scope": ["src/slow/**"]
                            }]
                        })
                        .to_string(),
                        Duration::from_millis(180),
                    );
                }
                if input.contains("Fast Branch") {
                    return (
                        json!({
                            "subtasks": [{
                                "title": "Leaf From Fast Branch",
                                "description": "Execute fast branch deliverable",
                                "write_scope": ["src/fast/**"]
                            }]
                        })
                        .to_string(),
                        Duration::from_millis(80),
                    );
                }
                return (r#"{"subtasks":[]}"#.to_string(), Duration::from_millis(30));
            }
            if input.contains("Top-Down planning") {
                return (r#"{"subtasks":[]}"#.to_string(), Duration::from_millis(20));
            }

            let label = if input.contains("Title: Priority Leaf P0") {
                "P0"
            } else if input.contains("Title: Priority Leaf P1") {
                "P1"
            } else if input.contains("Title: Priority Leaf P2") {
                "P2"
            } else if input.contains("Title: Leaf From Slow Branch") {
                "SlowLeaf"
            } else if input.contains("Title: Leaf From Fast Branch") {
                "FastLeaf"
            } else if input.contains("Title: Priority Parent") {
                "PriorityParent"
            } else if input.contains("Title: Slow Branch") {
                "SlowBranch"
            } else if input.contains("Title: Fast Branch") {
                "FastBranch"
            } else if input.contains("Title: Top Decompose Root") {
                "DecomposeRoot"
            } else {
                "Other"
            };
            exec_order_srv.lock().unwrap().push(label.to_string());
            (format!("Completed {label} cleanly."), Duration::from_millis(90))
        })
        .await;

    let tmp = TempDirGuard::new("lokiro-seq-order-e2e");
    let ws_dir = tmp.path.join("repo");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let srv = spawn_test_server(&tmp.path.join("lokiro.db"), None).await;
    let addr = srv.addr;

    // 1a. Workspace defaults to `sequential_single_window`.
    let ws = api_post(
        addr,
        "/api/v1/workspaces",
        json!({
            "name": "seq-default-ws",
            "root_path": ws_dir.to_string_lossy(),
            "default_isolation": "shared_lock"
        }),
        201,
    )
    .await;
    let ws_id = jid(&ws);
    assert_eq!(ws["default_execution_mode"], "sequential_single_window");

    // Verify PATCH workspace default_execution_mode toggles and persists cleanly.
    let ws_par = api_patch(
        addr,
        &format!("/api/v1/workspaces/{ws_id}"),
        json!({ "default_execution_mode": "parallel" }),
        200,
    )
    .await;
    assert_eq!(ws_par["default_execution_mode"], "parallel");
    let ws_seq = api_patch(
        addr,
        &format!("/api/v1/workspaces/{ws_id}"),
        json!({ "default_execution_mode": "sequential_single_window" }),
        200,
    )
    .await;
    assert_eq!(ws_seq["default_execution_mode"], "sequential_single_window");

    let prof = api_post(
        addr,
        &format!("/api/v1/workspaces/{ws_id}/connectors/profiles"),
        json!({
            "name": "codex-api-seq",
            "provider": "codex",
            "transport": "codex_api",
            "model": "gpt-4.1",
            "extra_config": { "endpoint_url": format!("http://{mock_addr}/v1/responses") }
        }),
        201,
    )
    .await;
    let profile_id = jid(&prof);

    // 1b. Priority + Bottom-Up ordering test: Parent with P2, P0, P1 leaves (approval_policy=none).
    let prio_parent = create_task_id(
        addr,
        &ws_id,
        json!({
            "title": "Priority Parent",
            "description": "Roll up priority leaves",
            "status": "ready",
            "preferred_provider": "codex",
            "isolation_mode": "shared_lock",
            "approval_policy": "none",
            "write_scope": ["src/prio/**"],
            "metadata": { "connector_profile_id": profile_id, "runtime_hint": "codex_api" }
        }),
    )
    .await;

    for (title, level, scope) in [
        ("Priority Leaf P2", "P2", "src/p2.rs"),
        ("Priority Leaf P0", "P0", "src/p0.rs"),
        ("Priority Leaf P1", "P1", "src/p1.rs"),
    ] {
        let _ = api_post(
            addr,
            &format!("/api/v1/tasks/{prio_parent}/subtasks"),
            json!({
                "title": title,
                "description": format!("Execute {title}"),
                "created_by_type": "agent",
                "created_by_id": "planner",
                "priority_level": level,
                "isolation_mode": "shared_lock",
                "approval_policy": "none",
                "preferred_provider": "codex",
                "write_scope": [scope],
                "metadata": { "connector_profile_id": profile_id, "runtime_hint": "codex_api" }
            }),
            201,
        )
        .await;
    }

    let mut ws_client =
        TestWsClient::connect(addr, &format!("/ws/events?workspace_id={ws_id}")).await;

    let run1 = api_post(
        addr,
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        json!({
            "entry_task_ids": [prio_parent],
            "include_pinned_context": true,
            "dispatch_live_agents": true
        }),
        201,
    )
    .await;
    let run1_id = jid(&run1["run"]);
    assert_eq!(run1["run"]["execution_mode"], "sequential_single_window");

    // All 3 leaves execute strictly serially (P0 -> P1 -> P2) then pause for human leaf confirmation.
    let leaf_apprs = wait_approvals(addr, &ws_id, Duration::from_secs(20), "3 priority leaves", |arr| {
        (arr.len() == 3).then(|| arr.to_vec())
    })
    .await;

    // 1c. Test PATCH /api/v1/runs/{run_id}/execution-mode while run1 is active (`waiting_approval`)
    //     + WebSocket `run.execution_mode_changed` stream, then switch back to sequential before completing.
    let patch_par = api_patch(
        addr,
        &format!("/api/v1/runs/{run1_id}/execution-mode"),
        json!({ "execution_mode": "parallel", "actor": "qa_director" }),
        200,
    )
    .await;
    assert_eq!(patch_par["execution_mode"], "parallel");
    let ws_evts = collect_ws_event_types_until(
        &mut ws_client,
        &["run.execution_mode_changed"],
        Duration::from_secs(5),
    )
    .await;
    let mode_ev = ws_evts
        .iter()
        .find(|e| e["event_type"] == "run.execution_mode_changed")
        .expect("run.execution_mode_changed must stream over /ws/events");
    assert_eq!(mode_ev["payload"]["execution_mode"], "parallel");
    assert_eq!(mode_ev["payload"]["previous_execution_mode"], "sequential_single_window");

    let patch_seq = api_patch(
        addr,
        &format!("/api/v1/runs/{run1_id}/execution-mode"),
        json!({ "execution_mode": "sequential_single_window", "actor": "qa_director" }),
        200,
    )
    .await;
    assert_eq!(patch_seq["execution_mode"], "sequential_single_window");

    for a in &leaf_apprs {
        resolve_approval(addr, a["id"].as_str().unwrap(), "approved", "verified").await;
    }

    wait_run_status(addr, &run1_id, Duration::from_secs(20), "completed").await;

    assert_eq!(
        peak_exec.load(Ordering::SeqCst),
        1,
        "in-flight executions must NEVER exceed 1 in sequential_single_window mode"
    );
    assert_eq!(
        *exec_order.lock().unwrap(),
        vec!["P0", "P1", "P2", "PriorityParent"],
        "must execute strictly by priority (P0 -> P1 -> P2) then Bottom-Up Parent"
    );

    // Terminal Completed run rejects execution-mode mutation with 409 CONFLICT.
    let err_resp = api_patch(
        addr,
        &format!("/api/v1/runs/{run1_id}/execution-mode"),
        json!({ "execution_mode": "parallel" }),
        409,
    )
    .await;
    assert_eq!(err_resp["code"], "CONFLICT");

    // 1d. Serial decomposition: Top Root -> Slow Branch + Fast Branch (both need Top-Down decompose).
    //     In sequential_single_window mode, peak_exec MUST stay 1 across decomposition + execution.
    exec_order.lock().unwrap().clear();
    let root_id = create_task_id(
        addr,
        &ws_id,
        json!({
            "title": "Top Decompose Root",
            "status": "ready",
            "preferred_provider": "codex",
            "isolation_mode": "shared_lock",
            "approval_policy": "none",
            "write_scope": ["src/root/**"],
            "metadata": { "connector_profile_id": profile_id, "runtime_hint": "codex_api" }
        }),
    )
    .await;
    let slow_id = create_task_id(
        addr,
        &ws_id,
        json!({
            "title": "Slow Branch",
            "status": "ready",
            "priority_level": "P0",
            "preferred_provider": "codex",
            "isolation_mode": "shared_lock",
            "approval_policy": "none",
            "write_scope": ["src/slow/**"],
            "metadata": { "connector_profile_id": profile_id, "runtime_hint": "codex_api" }
        }),
    )
    .await;
    let fast_id = create_task_id(
        addr,
        &ws_id,
        json!({
            "title": "Fast Branch",
            "status": "ready",
            "priority_level": "P1",
            "preferred_provider": "codex",
            "isolation_mode": "shared_lock",
            "approval_policy": "none",
            "write_scope": ["src/fast/**"],
            "metadata": { "connector_profile_id": profile_id, "runtime_hint": "codex_api" }
        }),
    )
    .await;
    create_edge(addr, &ws_id, &root_id, &slow_id, "hard_dependency").await;
    create_edge(addr, &ws_id, &root_id, &fast_id, "hard_dependency").await;

    let run2 = api_post(
        addr,
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        json!({
            "entry_task_ids": [root_id],
            "include_pinned_context": true,
            "dispatch_live_agents": true
        }),
        201,
    )
    .await;
    let run2_id = jid(&run2["run"]);

    // Approve the 2 decomposed agent leaf confirmations when ready.
    let apprs = wait_approvals(addr, &ws_id, Duration::from_secs(20), "2 decomposed leaves", |arr| {
        (arr.len() == 2).then(|| arr.to_vec())
    })
    .await;
    for a in &apprs {
        resolve_approval(addr, a["id"].as_str().unwrap(), "approved", "verified").await;
    }
    wait_run_status(addr, &run2_id, Duration::from_secs(20), "completed").await;

    assert_eq!(
        peak_exec.load(Ordering::SeqCst),
        1,
        "serial decompose + execution must keep peak concurrent calls == 1"
    );

    // Verify no leaf executed before all Top-Down planning calls in run2 finished.
    let all_reqs = recorded.lock().unwrap().clone();
    let run2_reqs: Vec<&RecordedOpenAiReq> = all_reqs
        .iter()
        .filter(|r| !r.is_triage && (r.input.contains("Slow") || r.input.contains("Fast") || r.input.contains("Top Decompose Root")))
        .collect();
    let last_decomp_idx = run2_reqs
        .iter()
        .rposition(|r| r.input.contains("Top-Down planning"))
        .expect("run2 should include Top-Down planning calls");
    let first_leaf_idx = run2_reqs
        .iter()
        .position(|r| !r.input.contains("Top-Down planning") && (r.input.contains("Leaf From Slow") || r.input.contains("Leaf From Fast")))
        .expect("run2 should include leaf execution calls");
    assert!(
        first_leaf_idx > last_decomp_idx,
        "no leaf may start mid-decompose in sequential_single_window mode (first_leaf={first_leaf_idx}, last_decomp={last_decomp_idx})"
    );

    mock_handle.abort();
}

// =============================================================================
// 2. Single-Window Shared Conversation Continuity (Strict Resume, Zero Fork)
// =============================================================================

#[tokio::test]
async fn e2e_single_window_shared_conversation_resume_no_fork_across_lifecycle() {
    let _env_guard = SEQ_OPENAI_ENV_LOCK.lock().await;
    unsafe {
        std::env::set_var("OPENAI_API_KEY", "test-openai-key");
    }

    let (mock_addr, recorded, peak_exec, mock_handle) =
        spawn_custom_openai_responses_server(move |idx, is_triage, _sys, input, _prev| {
            if is_triage {
                return ("non-json-fallback".to_string(), Duration::ZERO);
            }
            if input.contains("Top-Down planning") {
                return (
                    json!({
                        "subtasks": [
                            { "title": "Leaf Alpha", "description": "Implement alpha module", "write_scope": ["src/alpha/**"] },
                            { "title": "Leaf Beta", "description": "Implement beta module", "write_scope": ["src/beta/**"] }
                        ]
                    })
                    .to_string(),
                    Duration::from_millis(40),
                );
            }
            (format!("Completed step turn {idx} cleanly."), Duration::from_millis(40))
        })
        .await;

    let tmp = TempDirGuard::new("lokiro-seq-resume-e2e");
    let ws_dir = tmp.path.join("repo");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let srv = spawn_test_server(&tmp.path.join("lokiro.db"), None).await;
    let addr = srv.addr;

    let ws_id = create_ws_body(
        addr,
        json!({
            "name": "single-window-resume-ws",
            "root_path": ws_dir.to_string_lossy(),
            "default_isolation": "shared_lock"
        }),
    )
    .await;

    let _ = api_post(
        addr,
        &format!("/api/v1/workspaces/{ws_id}/context/docs"),
        json!({
            "slug": "architecture-rules",
            "title": "Architecture Rules",
            "content": "STATIC_PREFIX_INVARIANT: All services use deterministic JSON schemas.",
            "pinned": true,
            "tags": ["arch"]
        }),
        201,
    )
    .await;

    let prof = api_post(
        addr,
        &format!("/api/v1/workspaces/{ws_id}/connectors/profiles"),
        json!({
            "name": "codex-api-resume",
            "provider": "codex",
            "transport": "codex_api",
            "model": "gpt-4.1",
            "extra_config": { "endpoint_url": format!("http://{mock_addr}/v1/responses") }
        }),
        201,
    )
    .await;
    let profile_id = jid(&prof);

    let parent_id = create_task_id(
        addr,
        &ws_id,
        json!({
            "title": "Single Window Parent",
            "description": "Coordinate alpha and beta in one continuous window",
            "status": "ready",
            "preferred_provider": "codex",
            "isolation_mode": "shared_lock",
            "approval_policy": "none",
            "write_scope": ["src/**"],
            "metadata": { "connector_profile_id": profile_id, "runtime_hint": "codex_api" }
        }),
    )
    .await;

    let run = api_post(
        addr,
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        json!({
            "entry_task_ids": [parent_id],
            "include_pinned_context": true,
            "dispatch_live_agents": true
        }),
        201,
    )
    .await;
    let run_id = jid(&run["run"]);

    // Both leaves finish sequentially and await human confirmation.
    let apprs = wait_approvals(addr, &ws_id, Duration::from_secs(20), "2 leaf approvals", |arr| {
        (arr.len() == 2).then(|| arr.to_vec())
    })
    .await;
    for a in &apprs {
        resolve_approval(addr, a["id"].as_str().unwrap(), "approved", "Leaf verified").await;
    }

    wait_run_status(addr, &run_id, Duration::from_secs(20), "completed").await;
    assert_eq!(peak_exec.load(Ordering::SeqCst), 1);

    let exec_reqs: Vec<RecordedOpenAiReq> = recorded
        .lock()
        .unwrap()
        .iter()
        .filter(|r| !r.is_triage)
        .cloned()
        .collect();
    // Exact 4 turns: Decompose -> Leaf Alpha -> Leaf Beta -> Parent Rollup
    assert_eq!(
        exec_reqs.len(),
        4,
        "expected 4 linear single-window turns, got {}: {exec_reqs:#?}",
        exec_reqs.len()
    );
    // Strict linear Resume chain: None -> resp-1 -> resp-2 -> resp-3 (NEVER Fork both from resp-1!)
    assert_eq!(exec_reqs[0].resp_id, "resp-1");
    assert_eq!(exec_reqs[0].previous_response_id.as_deref(), None);
    assert_eq!(exec_reqs[1].previous_response_id.as_deref(), Some("resp-1"));
    assert_eq!(exec_reqs[2].previous_response_id.as_deref(), Some("resp-2"));
    assert_eq!(exec_reqs[3].previous_response_id.as_deref(), Some("resp-3"));

    // Static Master Context instructions prefix remains byte-identical across all step turns for KV cache!
    assert_eq!(
        exec_reqs[1].instructions, exec_reqs[2].instructions,
        "Leaf Beta must preserve byte-identical static prefix from Leaf Alpha"
    );
    assert_eq!(
        exec_reqs[2].instructions, exec_reqs[3].instructions,
        "Parent roll-up must preserve byte-identical static prefix from Leaf Beta"
    );
    assert_eq!(exec_reqs[1].prompt_cache_key, exec_reqs[2].prompt_cache_key);
    assert_eq!(exec_reqs[2].prompt_cache_key, exec_reqs[3].prompt_cache_key);

    // Verify `single_window_conversation_id` metadata recorded on parent & leaves.
    let tasks = api_get(addr, &format!("/api/v1/workspaces/{ws_id}/tasks")).await;
    for t in tasks.as_array().unwrap() {
        assert!(
            t["metadata"]["single_window_conversation_id"]
                .as_str()
                .is_some_and(|s| s.starts_with("resp-")),
            "task '{}' missing single_window_conversation_id: {t}",
            t["title"]
        );
    }

    // Verify timeline never used `parent_fork`.
    let timeline = api_get(addr, &format!("/api/v1/runs/{run_id}/timeline")).await;
    let dispatched: Vec<&Value> = timeline
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["event_type"] == "orchestrator.step_dispatched")
        .collect();
    assert_eq!(dispatched.len(), 3);
    for ev in dispatched {
        assert_eq!(ev["payload"]["execution_mode"], "sequential_single_window");
        let strat = ev["payload"]["session_strategy"].as_str().unwrap_or("");
        assert_ne!(strat, "parent_fork", "Fork is forbidden in sequential_single_window mode");
        assert!(
            strat.starts_with("single_window_"),
            "expected single_window_* session_strategy, got '{strat}'"
        );
    }

    mock_handle.abort();
}

// =============================================================================
// 3. Clarification in Same Window + MAX_CLARIFICATION_ROUNDS Circuit Breaker ->
//    Escalate to Human -> Resume in Same Window via `continue_with_supplement`
// =============================================================================

#[tokio::test]
async fn e2e_dialogue_clarification_same_window_circuit_breaker_and_human_resume() {
    let _env_guard = SEQ_OPENAI_ENV_LOCK.lock().await;
    unsafe {
        std::env::set_var("OPENAI_API_KEY", "test-openai-key");
    }

    let task1_turns = Arc::new(AtomicUsize::new(0));
    let task1_turns_srv = Arc::clone(&task1_turns);

    let (mock_addr, recorded, peak_exec, mock_handle) =
        spawn_custom_openai_responses_server(move |_idx, is_triage, _sys, input, _prev| {
            if is_triage {
                // Force deterministic fallback to validate built-in Master Context grounding & circuit breaker.
                return ("not-json".to_string(), Duration::ZERO);
            }
            if input.contains("Title: Followup Storage Task") {
                return ("Completed followup storage verification cleanly.".to_string(), Duration::from_millis(20));
            }
            let turn = task1_turns_srv.fetch_add(1, Ordering::SeqCst) + 1;
            match turn {
                // Turn 1: Grounded technical question answerable from Master Context -> round 1/2
                1 => (
                    "Before writing persistence code: should we enable SQLite WAL journal mode? Please confirm.".to_string(),
                    Duration::from_millis(20),
                ),
                // Turn 2: Second grounded question -> round 2/2
                2 => (
                    "Should SQLite foreign keys enforcement stay enabled in WAL mode? Please clarify.".to_string(),
                    Duration::from_millis(20),
                ),
                // Turn 3: Third question -> hits MAX_CLARIFICATION_ROUNDS=2 circuit breaker -> escalate_to_human!
                3 => (
                    "Which production cloud region should receive the SQLite WAL snapshot backup?".to_string(),
                    Duration::from_millis(20),
                ),
                // Turn 4: After human replies via `continue_with_supplement`, finishes cleanly in the SAME window!
                _ => (
                    "Implemented SQLite WAL persistence with foreign keys and us-west-2 backup cleanly.".to_string(),
                    Duration::from_millis(20),
                ),
            }
        })
        .await;

    let tmp = TempDirGuard::new("lokiro-seq-clarify-e2e");
    let ws_dir = tmp.path.join("repo");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let srv = spawn_test_server(&tmp.path.join("lokiro.db"), None).await;
    let addr = srv.addr;

    let ws_id = create_ws_body(
        addr,
        json!({
            "name": "clarify-escalate-ws",
            "root_path": ws_dir.to_string_lossy(),
            "default_isolation": "shared_lock"
        }),
    )
    .await;

    let _ = api_post(
        addr,
        &format!("/api/v1/workspaces/{ws_id}/context/docs"),
        json!({
            "slug": "sqlite-policy",
            "title": "SQLite Persistence Policy",
            "content": "Always enable SQLite WAL journal mode with strict foreign keys enforcement enabled.",
            "pinned": true,
            "tags": ["storage"]
        }),
        201,
    )
    .await;

    let prof = api_post(
        addr,
        &format!("/api/v1/workspaces/{ws_id}/connectors/profiles"),
        json!({
            "name": "codex-api-clarify",
            "provider": "codex",
            "transport": "codex_api",
            "model": "gpt-4.1",
            "extra_config": { "endpoint_url": format!("http://{mock_addr}/v1/responses") }
        }),
        201,
    )
    .await;
    let profile_id = jid(&prof);

    let t1_id = create_task_id(
        addr,
        &ws_id,
        json!({
            "title": "Primary Storage Task",
            "description": "Implement SQLite persistence layer",
            "status": "ready",
            "priority_level": "P0",
            "created_by_type": "agent",
            "preferred_provider": "codex",
            "isolation_mode": "shared_lock",
            "approval_policy": "none",
            "write_scope": ["src/storage.rs"],
            "metadata": { "connector_profile_id": profile_id, "runtime_hint": "codex_api" }
        }),
    )
    .await;

    let t2_id = create_task_id(
        addr,
        &ws_id,
        json!({
            "title": "Followup Storage Task",
            "description": "Verify storage indexes",
            "status": "ready",
            "priority_level": "P1",
            "created_by_type": "agent",
            "preferred_provider": "codex",
            "isolation_mode": "shared_lock",
            "approval_policy": "none",
            "write_scope": ["src/indexes.rs"],
            "metadata": { "connector_profile_id": profile_id, "runtime_hint": "codex_api" }
        }),
    )
    .await;

    let mut ws_client =
        TestWsClient::connect(addr, &format!("/ws/events?workspace_id={ws_id}")).await;

    let run = api_post(
        addr,
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        json!({
            "entry_task_ids": [t1_id, t2_id],
            "include_pinned_context": true,
            "dispatch_live_agents": true
        }),
        201,
    )
    .await;
    let run_id = jid(&run["run"]);

    // Wait for escalation HITL approval after 2 auto-clarification rounds hit the circuit breaker!
    let escalated_approvals =
        wait_approvals(addr, &ws_id, Duration::from_secs(20), "dialogue escalation approval", |arr| {
            let matching: Vec<Value> = arr
                .iter()
                .filter(|a| a["payload"]["dialogue_escalation"] == true)
                .cloned()
                .collect();
            (!matching.is_empty()).then_some(matching)
        })
        .await;
    let esc_appr = &escalated_approvals[0];
    let esc_appr_id = jid(esc_appr);
    assert_eq!(esc_appr["task_id"], t1_id);
    assert_eq!(esc_appr["payload"]["clarification_rounds"], 2);
    assert!(
        esc_appr["payload"]["questions"]
            .as_array()
            .is_some_and(|q| !q.is_empty()),
        "escalation approval must list detected questions: {esc_appr}"
    );

    // Run MUST be paused in `waiting_approval` and Task 2 MUST NOT have started!
    let paused_detail = wait_run_status(addr, &run_id, Duration::from_secs(5), "waiting_approval").await;
    let t2_step = paused_detail["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["task_id"] == t2_id)
        .unwrap();
    assert_eq!(
        t2_step["status"], "ready",
        "Task 2 must stay paused while Task 1 is escalated to human"
    );

    // Verify WebSocket streamed both `dialogue.clarification_replied` and `dialogue.escalated`.
    let ws_evts = collect_ws_event_types_until(
        &mut ws_client,
        &["dialogue.clarification_replied", "dialogue.escalated"],
        Duration::from_secs(5),
    )
    .await;
    assert!(
        ws_evts
            .iter()
            .filter(|e| e["event_type"] == "dialogue.clarification_replied")
            .count()
            >= 2,
        "expected >= 2 dialogue.clarification_replied WS events: {ws_evts:#?}"
    );
    assert!(
        ws_evts.iter().any(|e| e["event_type"] == "dialogue.escalated"),
        "expected dialogue.escalated WS event"
    );

    // Human replies via `continue` (`continue_with_supplement`) -> resumes Task 1 in the SAME window!
    let _ = api_post(
        addr,
        &format!("/api/v1/approvals/{esc_appr_id}/resolve"),
        json!({
            "decision": "continue",
            "decided_by": "human_director",
            "supplement": "Use us-west-2 for SQLite WAL snapshot backups and finish now.",
            "auto_redispatch": true
        }),
        200,
    )
    .await;

    // Wait for both agent leaves (Task 1 resumed -> in_review, then Task 2 -> in_review), then approve!
    let done_apprs = wait_approvals(addr, &ws_id, Duration::from_secs(20), "2 completion approvals", |arr| {
        let non_esc: Vec<Value> = arr
            .iter()
            .filter(|a| a["payload"]["dialogue_escalation"] != true)
            .cloned()
            .collect();
        (non_esc.len() == 2).then_some(non_esc)
    })
    .await;
    for a in &done_apprs {
        resolve_approval(addr, a["id"].as_str().unwrap(), "approved", "verified").await;
    }
    wait_run_status(addr, &run_id, Duration::from_secs(20), "completed").await;
    assert_eq!(peak_exec.load(Ordering::SeqCst), 1);

    let exec_reqs: Vec<RecordedOpenAiReq> = recorded
        .lock()
        .unwrap()
        .iter()
        .filter(|r| !r.is_triage)
        .cloned()
        .collect();
    // 5 turns total in ONE unbroken chain:
    //   1: Task 1 initial (None -> resp-1)
    //   2: Task 1 clarify round 1 (resp-1 -> resp-2)
    //   3: Task 1 clarify round 2 (resp-2 -> resp-3) -> escalates
    //   4: Task 1 human-supplement resume (resp-3 -> resp-4) -> completes Task 1
    //   5: Task 2 in same window (resp-4 -> resp-5) -> completes run
    assert_eq!(
        exec_reqs.len(),
        5,
        "expected 5 unbroken single-window turns, got {}: {exec_reqs:#?}",
        exec_reqs.len()
    );
    assert_eq!(exec_reqs[0].previous_response_id.as_deref(), None);
    assert_eq!(exec_reqs[1].previous_response_id.as_deref(), Some("resp-1"));
    assert_eq!(exec_reqs[2].previous_response_id.as_deref(), Some("resp-2"));
    assert_eq!(exec_reqs[3].previous_response_id.as_deref(), Some("resp-3"));
    assert_eq!(exec_reqs[4].previous_response_id.as_deref(), Some("resp-4"));

    assert!(
        exec_reqs[1].input.contains("Clarification Reply (Same Window — Round 1/2)")
            && exec_reqs[1].input.contains("SQLite WAL"),
        "Round 1 reply must inject grounded Master Context answer: {}",
        exec_reqs[1].input
    );
    assert!(
        exec_reqs[2].input.contains("Clarification Reply (Same Window — Round 2/2)"),
        "Round 2 reply missing header: {}",
        exec_reqs[2].input
    );
    assert!(
        exec_reqs[3].input.contains("Use us-west-2 for SQLite WAL snapshot backups"),
        "Human supplement must be delivered into same-window resume prompt: {}",
        exec_reqs[3].input
    );
    assert_eq!(exec_reqs[0].instructions, exec_reqs[3].instructions);
    assert_eq!(exec_reqs[3].instructions, exec_reqs[4].instructions);

    mock_handle.abort();
}

// =============================================================================
// 4. Supplemental Details -> `append_incremental_context` -> Next Delta Prompt
// =============================================================================

#[tokio::test]
async fn e2e_dialogue_incremental_context_appended_into_next_delta_prompt() {
    let _env_guard = SEQ_OPENAI_ENV_LOCK.lock().await;
    unsafe {
        std::env::set_var("OPENAI_API_KEY", "test-openai-key");
    }

    let (mock_addr, recorded, _peak_exec, mock_handle) =
        spawn_custom_openai_responses_server(move |_idx, is_triage, _sys, input, _prev| {
            if is_triage {
                return ("non-json-fallback".to_string(), Duration::ZERO);
            }
            if input.contains("Title: Task A Auth Header") {
                return (
                    "Implemented auth middleware cleanly.\nConstraint: All downstream handlers must propagate header X-Lokiro-Trace-V2.".to_string(),
                    Duration::from_millis(20),
                );
            }
            ("Implemented Task B endpoint cleanly.".to_string(), Duration::from_millis(20))
        })
        .await;

    let tmp = TempDirGuard::new("lokiro-seq-inc-ctx-e2e");
    let ws_dir = tmp.path.join("repo");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let srv = spawn_test_server(&tmp.path.join("lokiro.db"), None).await;
    let addr = srv.addr;

    let ws_id = create_ws_body(
        addr,
        json!({
            "name": "inc-ctx-ws",
            "root_path": ws_dir.to_string_lossy(),
            "default_isolation": "shared_lock"
        }),
    )
    .await;

    let prof = api_post(
        addr,
        &format!("/api/v1/workspaces/{ws_id}/connectors/profiles"),
        json!({
            "name": "codex-api-inc",
            "provider": "codex",
            "transport": "codex_api",
            "model": "gpt-4.1",
            "extra_config": { "endpoint_url": format!("http://{mock_addr}/v1/responses") }
        }),
        201,
    )
    .await;
    let profile_id = jid(&prof);

    let ta_id = create_task_id(
        addr,
        &ws_id,
        json!({
            "title": "Task A Auth Header",
            "description": "Add auth middleware",
            "status": "ready",
            "priority_level": "P0",
            "created_by_type": "agent",
            "preferred_provider": "codex",
            "isolation_mode": "shared_lock",
            "approval_policy": "none",
            "write_scope": ["src/auth.rs"],
            "metadata": { "connector_profile_id": profile_id, "runtime_hint": "codex_api" }
        }),
    )
    .await;

    let tb_id = create_task_id(
        addr,
        &ws_id,
        json!({
            "title": "Task B API Handler",
            "description": "Implement downstream API handler",
            "status": "ready",
            "priority_level": "P1",
            "created_by_type": "agent",
            "preferred_provider": "codex",
            "isolation_mode": "shared_lock",
            "approval_policy": "none",
            "write_scope": ["src/handler.rs"],
            "metadata": { "connector_profile_id": profile_id, "runtime_hint": "codex_api" }
        }),
    )
    .await;

    let mut ws_client =
        TestWsClient::connect(addr, &format!("/ws/events?workspace_id={ws_id}")).await;

    let run = api_post(
        addr,
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        json!({
            "entry_task_ids": [ta_id, tb_id],
            "include_pinned_context": true,
            "dispatch_live_agents": true
        }),
        201,
    )
    .await;
    let run_id = jid(&run["run"]);

    let apprs = wait_approvals(addr, &ws_id, Duration::from_secs(20), "2 leaf approvals", |arr| {
        (arr.len() == 2).then(|| arr.to_vec())
    })
    .await;
    for a in &apprs {
        resolve_approval(addr, a["id"].as_str().unwrap(), "approved", "verified").await;
    }
    wait_run_status(addr, &run_id, Duration::from_secs(20), "completed").await;

    let ws_evts = collect_ws_event_types_until(
        &mut ws_client,
        &["dialogue.context_appended"],
        Duration::from_secs(5),
    )
    .await;
    assert!(
        ws_evts.iter().any(|e| e["event_type"] == "dialogue.context_appended"),
        "expected dialogue.context_appended WS event: {ws_evts:#?}"
    );

    let tb_after = api_get(addr, &format!("/api/v1/tasks/{tb_id}")).await;
    let inc_notes = tb_after["metadata"]["incremental_dialogue_notes"]
        .as_array()
        .expect("Task B metadata must store incremental_dialogue_notes");
    assert!(
        inc_notes
            .iter()
            .any(|n| n["note"].as_str().unwrap_or("").contains("X-Lokiro-Trace-V2")),
        "expected X-Lokiro-Trace-V2 in Task B incremental_dialogue_notes: {inc_notes:?}"
    );

    let exec_reqs: Vec<RecordedOpenAiReq> = recorded
        .lock()
        .unwrap()
        .iter()
        .filter(|r| !r.is_triage)
        .cloned()
        .collect();
    assert_eq!(exec_reqs.len(), 2);
    assert_eq!(exec_reqs[1].previous_response_id.as_deref(), Some("resp-1"));
    assert!(
        exec_reqs[1]
            .input
            .contains("## Incremental Context From Previous Turns"),
        "Task B delta prompt must include Incremental Context section:\n{}",
        exec_reqs[1].input
    );
    assert!(
        exec_reqs[1].input.contains("X-Lokiro-Trace-V2"),
        "Task B delta prompt must contain propagated constraint:\n{}",
        exec_reqs[1].input
    );
    assert_eq!(
        exec_reqs[0].instructions, exec_reqs[1].instructions,
        "static prefix must remain byte-identical when injecting incremental context"
    );

    mock_handle.abort();
}

// =============================================================================
// 5. `adjust_next_task_content`: Preserves `original_description`, Updates Next
//    Task Content, Records `dialogue_adjustments` + `dialogue.task_adjusted`
// =============================================================================

#[tokio::test]
async fn e2e_dialogue_adjusts_next_task_content_and_preserves_original_description() {
    let _env_guard = SEQ_OPENAI_ENV_LOCK.lock().await;
    unsafe {
        std::env::set_var("OPENAI_API_KEY", "test-openai-key");
    }

    let (mock_addr, recorded, _peak_exec, mock_handle) =
        spawn_custom_openai_responses_server(move |_idx, is_triage, _sys, input, _prev| {
            if is_triage {
                // Exercise model-assisted structured JSON triage decision!
                return (
                    json!({
                        "action": "adjust_next_task_content",
                        "rationale": "Upstream deprecated XML; downstream parser task must switch to JSON.",
                        "incremental_notes": ["Upstream API now emits JSON v2 instead of XML."],
                        "adjusted_next_description": "Build JSON v2 parser endpoint instead of legacy XML parser."
                    })
                    .to_string(),
                    Duration::from_millis(10),
                );
            }
            if input.contains("Title: Task 1 Protocol Audit") {
                return (
                    "Completed protocol audit.\nNote for next task: update the next task to parse JSON v2 instead of XML.".to_string(),
                    Duration::from_millis(20),
                );
            }
            ("Implemented JSON v2 parser cleanly.".to_string(), Duration::from_millis(20))
        })
        .await;

    let tmp = TempDirGuard::new("lokiro-seq-adjust-e2e");
    let ws_dir = tmp.path.join("repo");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let srv = spawn_test_server(&tmp.path.join("lokiro.db"), None).await;
    let addr = srv.addr;

    let ws_id = create_ws_body(
        addr,
        json!({
            "name": "adjust-next-ws",
            "root_path": ws_dir.to_string_lossy(),
            "default_isolation": "shared_lock"
        }),
    )
    .await;

    let prof = api_post(
        addr,
        &format!("/api/v1/workspaces/{ws_id}/connectors/profiles"),
        json!({
            "name": "codex-api-adj",
            "provider": "codex",
            "transport": "codex_api",
            "model": "gpt-4.1",
            "extra_config": { "endpoint_url": format!("http://{mock_addr}/v1/responses") }
        }),
        201,
    )
    .await;
    let profile_id = jid(&prof);

    let t1_id = create_task_id(
        addr,
        &ws_id,
        json!({
            "title": "Task 1 Protocol Audit",
            "description": "Audit upstream payload format",
            "status": "ready",
            "priority_level": "P0",
            "created_by_type": "agent",
            "preferred_provider": "codex",
            "isolation_mode": "shared_lock",
            "approval_policy": "none",
            "write_scope": ["src/audit.rs"],
            "metadata": { "connector_profile_id": profile_id, "runtime_hint": "codex_api" }
        }),
    )
    .await;

    let original_t2_desc = "ORIGINAL_DESC: Build legacy XML parser endpoint.";
    let t2_id = create_task_id(
        addr,
        &ws_id,
        json!({
            "title": "Task 2 Payload Parser",
            "description": original_t2_desc,
            "status": "ready",
            "priority_level": "P1",
            "created_by_type": "agent",
            "preferred_provider": "codex",
            "isolation_mode": "shared_lock",
            "approval_policy": "none",
            "write_scope": ["src/parser.rs"],
            "metadata": { "connector_profile_id": profile_id, "runtime_hint": "codex_api" }
        }),
    )
    .await;

    let mut ws_client =
        TestWsClient::connect(addr, &format!("/ws/events?workspace_id={ws_id}")).await;

    let run = api_post(
        addr,
        &format!("/api/v1/workspaces/{ws_id}/runs"),
        json!({
            "entry_task_ids": [t1_id, t2_id],
            "include_pinned_context": true,
            "dispatch_live_agents": true
        }),
        201,
    )
    .await;
    let run_id = jid(&run["run"]);

    let apprs = wait_approvals(addr, &ws_id, Duration::from_secs(20), "2 leaf approvals", |arr| {
        (arr.len() == 2).then(|| arr.to_vec())
    })
    .await;
    for a in &apprs {
        resolve_approval(addr, a["id"].as_str().unwrap(), "approved", "verified").await;
    }
    wait_run_status(addr, &run_id, Duration::from_secs(20), "completed").await;

    // Verify WebSocket & audit stream emitted `dialogue.task_adjusted`.
    let ws_evts = collect_ws_event_types_until(
        &mut ws_client,
        &["dialogue.task_adjusted"],
        Duration::from_secs(5),
    )
    .await;
    let adj_ev = ws_evts
        .iter()
        .find(|e| e["event_type"] == "dialogue.task_adjusted")
        .expect("expected dialogue.task_adjusted WS event");
    assert_eq!(adj_ev["payload"]["target_task_id"], t2_id);
    assert_eq!(adj_ev["payload"]["original_description"], original_t2_desc);

    // Verify Task 2 persisted `original_description`, updated `description`, and recorded `dialogue_adjustments`.
    let t2_after = api_get(addr, &format!("/api/v1/tasks/{t2_id}")).await;
    assert_eq!(
        t2_after["metadata"]["original_description"], original_t2_desc,
        "original_description must be preserved intact before first adjustment"
    );
    assert_eq!(
        t2_after["description"],
        "Build JSON v2 parser endpoint instead of legacy XML parser."
    );
    let adjustments = t2_after["metadata"]["dialogue_adjustments"]
        .as_array()
        .expect("dialogue_adjustments must be recorded on adjusted task");
    assert_eq!(adjustments.len(), 1);
    assert_eq!(adjustments[0]["source_task_id"], t1_id);
    assert_eq!(adjustments[0]["previous_description"], original_t2_desc);

    // Verify Task 2 received adjusted description + `## Adjusted Task Content Notes` in the SAME window!
    let exec_reqs: Vec<RecordedOpenAiReq> = recorded
        .lock()
        .unwrap()
        .iter()
        .filter(|r| !r.is_triage)
        .cloned()
        .collect();
    assert_eq!(exec_reqs.len(), 2);
    assert_eq!(exec_reqs[1].previous_response_id.as_deref(), Some("resp-1"));
    assert!(
        exec_reqs[1].input.contains("## Adjusted Task Content Notes"),
        "Task 2 delta prompt must contain Adjusted Task Content Notes:\n{}",
        exec_reqs[1].input
    );
    assert!(
        exec_reqs[1].input.contains("Build JSON v2 parser endpoint"),
        "Task 2 delta prompt must contain updated description:\n{}",
        exec_reqs[1].input
    );
    assert_eq!(exec_reqs[0].instructions, exec_reqs[1].instructions);

    mock_handle.abort();
}

// =============================================================================
// 6. Same-Workspace To-Do Serialization under Sequential Single-Window Mode
// =============================================================================

#[tokio::test]
async fn e2e_sequential_single_window_serializes_same_workspace_todos() {
    let (ls_listener, ls_addr) = bind_mock().await;
    let active_todos = Arc::new(AtomicUsize::new(0));
    let peak_todos = Arc::new(AtomicUsize::new(0));
    let seq = Arc::new(AtomicUsize::new(0));
    let conv_done_at: Arc<Mutex<HashMap<String, Instant>>> = Arc::new(Mutex::new(HashMap::new()));

    let active_srv = Arc::clone(&active_todos);
    let peak_srv = Arc::clone(&peak_todos);
    let seq_srv = Arc::clone(&seq);
    let done_srv = Arc::clone(&conv_done_at);

    let ls_handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = ls_listener.accept().await else {
                break;
            };
            let active_ref = Arc::clone(&active_srv);
            let peak_ref = Arc::clone(&peak_srv);
            let seq_ref = Arc::clone(&seq_srv);
            let done_ref = Arc::clone(&done_srv);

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
                    let cur = active_ref.fetch_add(1, Ordering::SeqCst) + 1;
                    peak_ref.fetch_max(cur, Ordering::SeqCst);
                    let idx = seq_ref.fetch_add(1, Ordering::SeqCst) + 1;
                    let cid = format!("conv-todo-{idx}");
                    done_ref
                        .lock()
                        .unwrap()
                        .insert(cid.clone(), Instant::now() + Duration::from_millis(160));
                    conv_json(cid, "RUN_STATE_RUNNING", "")
                } else {
                    let body_part = req_text.split("\r\n\r\n").nth(1).unwrap_or("");
                    let cid = serde_json::from_str::<Value>(body_part)
                        .ok()
                        .and_then(|v| v.get("conversationId").and_then(Value::as_str).map(ToString::to_string))
                        .unwrap_or_default();
                    let ready = done_ref
                        .lock()
                        .unwrap()
                        .get(&cid)
                        .is_some_and(|t| Instant::now() >= *t);
                    if ready {
                        if done_ref.lock().unwrap().remove(&cid).is_some() {
                            active_ref.fetch_sub(1, Ordering::SeqCst);
                        }
                        conv_json(cid, "RUN_STATE_IDLE", "Todo executed cleanly.")
                    } else {
                        conv_json(cid, "RUN_STATE_RUNNING", "")
                    }
                };
                write_http_json(&mut sock, 200, &resp_body).await;
            });
        }
    });

    let tmp = TempDirGuard::new("lokiro-seq-todos-e2e");
    let ws_dir = tmp.path.join("repo");
    std::fs::create_dir_all(&ws_dir).unwrap();
    let srv = spawn_test_server(&tmp.path.join("lokiro.db"), None).await;
    let addr = srv.addr;
    *srv.state.antigravity_conversation_override.write().await = Some(
        AntigravityConversationAdapter::with_endpoint(
            format!("http://{ls_addr}"),
            "csrf-todo",
            Some("proj-todo".to_string()),
        )
        .with_poll_interval(Duration::from_millis(20)),
    );

    let ws_id = create_ws_body(
        addr,
        json!({
            "name": "seq-todo-ws",
            "root_path": ws_dir.to_string_lossy(),
            "default_isolation": "shared_lock"
        }),
    )
    .await;

    let todo1 = api_post(
        addr,
        &format!("/api/v1/workspaces/{ws_id}/todos"),
        json!({
            "title": "Todo Serial 1",
            "description": "First workspace todo",
            "preferred_provider": "antigravity"
        }),
        201,
    )
    .await;
    let todo2 = api_post(
        addr,
        &format!("/api/v1/workspaces/{ws_id}/todos"),
        json!({
            "title": "Todo Serial 2",
            "description": "Second workspace todo",
            "preferred_provider": "antigravity"
        }),
        201,
    )
    .await;
    let t1_id = jid(&todo1["item"]);
    let t2_id = jid(&todo2["item"]);

    // Fire both To-Dos back-to-back concurrently.
    let _ = api_post(addr, &format!("/api/v1/todos/{t1_id}/run"), json!({}), 200).await;
    let _ = api_post(addr, &format!("/api/v1/todos/{t2_id}/run"), json!({}), 200).await;

    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let g1 = api_get(addr, &format!("/api/v1/todos/{t1_id}")).await;
        let g2 = api_get(addr, &format!("/api/v1/todos/{t2_id}")).await;
        if g1["item"]["status"] == "completed" && g2["item"]["status"] == "completed" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for both serialized todos: t1={g1}, t2={g2}"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    assert_eq!(
        peak_todos.load(Ordering::SeqCst),
        1,
        "same-workspace To-Dos must execute strictly serially (peak=1) in sequential_single_window mode"
    );

    ls_handle.abort();
}
