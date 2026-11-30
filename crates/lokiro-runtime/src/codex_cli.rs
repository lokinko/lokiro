//! 100% ToS-compliant local official Codex CLI adapters (`codex exec` & `codex app-server`).
//!
//! These adapters invoke the user's locally authenticated `codex` binary directly
//! without reading, extracting, decrypting, or proxying any OAuth credentials.

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Arc;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::sync::{Mutex, mpsc, oneshot};

use lokiro_core::{
    AgentProvider, AgentTransport, ApprovalKind, ApprovalPolicy, IsolationMode, LokiroError,
    LokiroResult,
};

use crate::adapter::{
    AdapterEvent, ApprovalDecision, BoxFuture, ExecutionContext, ExecutionOutcome, RuntimeAdapter,
    RuntimeApprovalRequest, RuntimeHealth, detect_local_runtimes,
};

/// Non-interactive Codex CLI runner (`codex exec --json ...`).
#[derive(Debug, Clone)]
pub struct CodexExecAdapter {
    codex_bin: String,
    cancellations: Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>,
}

impl Default for CodexExecAdapter {
    fn default() -> Self {
        Self::new("codex")
    }
}

impl CodexExecAdapter {
    pub fn new(codex_bin: impl Into<String>) -> Self {
        Self {
            codex_bin: codex_bin.into(),
            cancellations: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Builds CLI arguments for `codex exec --json --cd <workdir> -s <sandbox> ... <prompt>`.
    pub fn build_args(ctx: &ExecutionContext) -> Vec<String> {
        let sandbox = match ctx.task.isolation_mode {
            IsolationMode::ReadOnly => "read-only",
            IsolationMode::SharedLock | IsolationMode::GitWorktree => "workspace-write",
        };

        let mut args = vec![
            "exec".to_string(),
            "--json".to_string(),
            "--cd".to_string(),
            ctx.working_dir.to_string_lossy().into_owned(),
            "-s".to_string(),
            sandbox.to_string(),
        ];

        if let Some(model) = ctx.model.as_deref().filter(|m| !m.trim().is_empty()) {
            args.push("--model".to_string());
            args.push(model.to_string());
        }

        if let Some(mcp_url) = ctx.mcp_server_url.as_deref().filter(|u| !u.trim().is_empty()) {
            args.push("-c".to_string());
            args.push(format!("mcp_servers.lokiro.url=\"{mcp_url}\""));
        }

        args.push(ctx.prompt.clone());
        args
    }

    /// Parses one JSONL line emitted by `codex exec --json` into an [`AdapterEvent`].
    pub fn parse_jsonl_line(step_id: &str, line: &str) -> Option<AdapterEvent> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }

        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            return Some(AdapterEvent::OutputDelta {
                step_id: step_id.to_string(),
                stream: "stdout".to_string(),
                text: trimmed.to_string(),
            });
        };

        let event_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        match event_type {
            "thread.started" => Some(AdapterEvent::Progress {
                step_id: step_id.to_string(),
                percent: Some(10),
                message: "codex thread started".to_string(),
            }),
            "turn.started" => Some(AdapterEvent::Progress {
                step_id: step_id.to_string(),
                percent: Some(20),
                message: "codex turn started".to_string(),
            }),
            "item.agent_message.delta" | "agent_message.delta" | "message.delta" => {
                let text = val
                    .get("delta")
                    .or_else(|| val.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                Some(AdapterEvent::OutputDelta {
                    step_id: step_id.to_string(),
                    stream: "assistant".to_string(),
                    text,
                })
            }
            "item.completed" | "item.started" => {
                let item = val.get("item").unwrap_or(&val);
                let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
                if item_type == "agent_message" {
                    let text = extract_text_field(item);
                    if !text.is_empty() {
                        return Some(AdapterEvent::OutputDelta {
                            step_id: step_id.to_string(),
                            stream: "assistant".to_string(),
                            text,
                        });
                    }
                } else if item_type == "command_execution" {
                    let cmd = item
                        .get("command")
                        .and_then(Value::as_str)
                        .unwrap_or("command");
                    return Some(AdapterEvent::ToolCall {
                        step_id: step_id.to_string(),
                        tool_name: "command_execution".to_string(),
                        arguments: json!({ "command": cmd, "phase": event_type }),
                    });
                } else if item_type == "file_change" {
                    return Some(AdapterEvent::Artifact {
                        step_id: step_id.to_string(),
                        name: "file_change".to_string(),
                        path: item
                            .get("path")
                            .and_then(Value::as_str)
                            .map(ToString::to_string),
                        summary: item
                            .get("summary")
                            .and_then(Value::as_str)
                            .unwrap_or("file modified")
                            .to_string(),
                    });
                }
                Some(AdapterEvent::Progress {
                    step_id: step_id.to_string(),
                    percent: None,
                    message: format!("{event_type}:{item_type}"),
                })
            }
            "turn.completed" => Some(AdapterEvent::Completed {
                step_id: step_id.to_string(),
                summary: extract_text_field(&val),
                raw_output: Some(val),
            }),
            "turn.failed" | "error" => {
                let err_msg = val
                    .get("error")
                    .and_then(|e| e.get("message").and_then(Value::as_str).or_else(|| e.as_str()))
                    .or_else(|| val.get("message").and_then(Value::as_str))
                    .unwrap_or("codex exec failed")
                    .to_string();
                Some(AdapterEvent::Failed {
                    step_id: step_id.to_string(),
                    error: err_msg,
                })
            }
            _ => Some(AdapterEvent::Progress {
                step_id: step_id.to_string(),
                percent: None,
                message: if event_type.is_empty() {
                    trimmed.to_string()
                } else {
                    event_type.to_string()
                },
            }),
        }
    }
}

impl RuntimeAdapter for CodexExecAdapter {
    fn name(&self) -> &'static str {
        "codex-exec"
    }

    fn provider(&self) -> AgentProvider {
        AgentProvider::Codex
    }

    fn transport(&self) -> AgentTransport {
        AgentTransport::CodexExec
    }

    fn health_check(&self) -> BoxFuture<'_, LokiroResult<RuntimeHealth>> {
        Box::pin(async { Ok(detect_local_runtimes().await) })
    }

    fn execute(
        &self,
        ctx: ExecutionContext,
        events: mpsc::Sender<AdapterEvent>,
    ) -> BoxFuture<'_, LokiroResult<ExecutionOutcome>> {
        Box::pin(async move {
            let step_id = ctx.step_id.clone();
            let args = Self::build_args(&ctx);

            let _ = events
                .send(AdapterEvent::Started {
                    step_id: step_id.clone(),
                    provider: AgentProvider::Codex,
                    transport: AgentTransport::CodexExec,
                })
                .await;

            let mut child = Command::new(&self.codex_bin)
                .args(&args)
                .current_dir(&ctx.working_dir)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|err| {
                    LokiroError::Runtime(format!("failed to spawn '{}': {err}", self.codex_bin))
                })?;

            let (cancel_tx, mut cancel_rx) = oneshot::channel();
            self.cancellations
                .lock()
                .await
                .insert(step_id.clone(), cancel_tx);

            let stdout = child.stdout.take().ok_or_else(|| {
                LokiroError::Runtime("codex exec stdout pipe unavailable".to_string())
            })?;
            let stderr = child.stderr.take();

            let mut stdout_lines = BufReader::new(stdout).lines();
            let mut last_summary = String::new();
            let mut last_raw: Option<Value> = None;
            let mut failure_msg: Option<String> = None;

            let stderr_handle = stderr.map(|err_pipe| {
                tokio::spawn(async move {
                    let mut reader = BufReader::new(err_pipe).lines();
                    let mut collected = Vec::new();
                    while let Ok(Some(line)) = reader.next_line().await {
                        collected.push(line);
                    }
                    collected.join("\n")
                })
            });

            loop {
                tokio::select! {
                    _ = &mut cancel_rx => {
                        let _ = child.kill().await;
                        self.cancellations.lock().await.remove(&step_id);
                        return Err(LokiroError::Runtime(format!("step {step_id} cancelled")));
                    }
                    line_res = stdout_lines.next_line() => {
                        match line_res {
                            Ok(Some(line)) => {
                                if let Some(evt) = Self::parse_jsonl_line(&step_id, &line) {
                                    match &evt {
                                        AdapterEvent::OutputDelta { text, .. } if !text.is_empty() => {
                                            last_summary = text.clone();
                                        }
                                        AdapterEvent::Completed { summary, raw_output, .. } => {
                                            if !summary.is_empty() {
                                                last_summary = summary.clone();
                                            }
                                            last_raw = raw_output.clone();
                                        }
                                        AdapterEvent::Failed { error, .. } => {
                                            failure_msg = Some(error.clone());
                                        }
                                        _ => {}
                                    }
                                    let _ = events.send(evt).await;
                                }
                            }
                            Ok(None) => break,
                            Err(err) => {
                                self.cancellations.lock().await.remove(&step_id);
                                return Err(LokiroError::Runtime(format!(
                                    "error reading codex exec stdout: {err}"
                                )));
                            }
                        }
                    }
                }
            }

            let status = child.wait().await.map_err(|err| {
                LokiroError::Runtime(format!("failed waiting for codex exec: {err}"))
            })?;
            self.cancellations.lock().await.remove(&step_id);

            let stderr_text = match stderr_handle {
                Some(h) => h.await.unwrap_or_default(),
                None => String::new(),
            };

            if let Some(err) = failure_msg {
                return Err(LokiroError::Runtime(err));
            }
            if !status.success() {
                let msg = format!(
                    "codex exec exited with status {:?}: {}",
                    status.code(),
                    stderr_text.trim()
                );
                let _ = events
                    .send(AdapterEvent::Failed {
                        step_id: step_id.clone(),
                        error: msg.clone(),
                    })
                    .await;
                return Err(LokiroError::Runtime(msg));
            }

            let summary = if last_summary.is_empty() {
                format!("codex exec completed for task {}", ctx.task.id)
            } else {
                last_summary
            };

            let _ = events
                .send(AdapterEvent::Completed {
                    step_id: step_id.clone(),
                    summary: summary.clone(),
                    raw_output: last_raw.clone(),
                })
                .await;

            Ok(ExecutionOutcome {
                step_id,
                summary,
                changed_files: Vec::new(),
                raw_output: last_raw,
                completed_at: Utc::now(),
            })
        })
    }

    fn cancel(&self, step_id: &str) -> BoxFuture<'_, LokiroResult<()>> {
        let step_id = step_id.to_string();
        Box::pin(async move {
            if let Some(tx) = self.cancellations.lock().await.remove(&step_id) {
                let _ = tx.send(());
            }
            Ok(())
        })
    }
}

/// Decoded JSON-RPC 2.0 frame emitted by `codex app-server --stdio`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "frame_kind", rename_all = "snake_case")]
pub enum JsonRpcFrame {
    Response {
        id: Value,
        result: Option<Value>,
        error: Option<Value>,
    },
    ServerRequest {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
}

/// Parses a single JSON-RPC 2.0 line from `codex app-server --stdio`.
pub fn parse_jsonrpc_frame(line: &str) -> LokiroResult<JsonRpcFrame> {
    let val: Value = serde_json::from_str(line.trim()).map_err(|err| {
        LokiroError::Runtime(format!("invalid JSON-RPC frame from codex app-server: {err}"))
    })?;

    let has_method = val.get("method").and_then(Value::as_str);
    let has_id = val.get("id").cloned().filter(|v| !v.is_null());

    match (has_id, has_method) {
        (Some(id), Some(method)) => Ok(JsonRpcFrame::ServerRequest {
            id,
            method: method.to_string(),
            params: val.get("params").cloned().unwrap_or(Value::Null),
        }),
        (None, Some(method)) => Ok(JsonRpcFrame::Notification {
            method: method.to_string(),
            params: val.get("params").cloned().unwrap_or(Value::Null),
        }),
        (Some(id), None) => Ok(JsonRpcFrame::Response {
            id,
            result: val.get("result").cloned(),
            error: val.get("error").cloned(),
        }),
        (None, None) => Err(LokiroError::Runtime(
            "JSON-RPC frame missing both 'id' and 'method'".to_string(),
        )),
    }
}

/// Converts a Codex App-Server approval request into a Lokiro [`RuntimeApprovalRequest`].
pub fn parse_codex_approval_request(
    id: &Value,
    method: &str,
    params: &Value,
) -> Option<RuntimeApprovalRequest> {
    let kind = match method {
        "item/commandExecution/requestApproval" | "execCommandApproval" => {
            ApprovalKind::CommandExecution
        }
        "item/fileChange/requestApproval" | "applyPatchApproval" => ApprovalKind::FileConflictOverride,
        _ => return None,
    };

    let request_id = match id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };

    let title = match kind {
        ApprovalKind::CommandExecution => {
            let cmd = params
                .get("command")
                .or_else(|| params.get("parsedCmd"))
                .and_then(Value::as_str)
                .unwrap_or("Command execution approval");
            format!("Codex Command Approval: {cmd}")
        }
        _ => "Codex File Change Approval".to_string(),
    };

    let description = params
        .get("reason")
        .and_then(Value::as_str)
        .or_else(|| params.get("cwd").and_then(Value::as_str))
        .unwrap_or(method)
        .to_string();

    Some(RuntimeApprovalRequest {
        request_id,
        kind,
        title,
        description,
        payload: json!({
            "method": method,
            "params": params,
        }),
    })
}

/// Formats a JSON-RPC 2.0 approval response (`{"decision": "accept" | "decline"}`).
pub fn format_codex_approval_response(id: Value, decision: ApprovalDecision) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "decision": decision.as_codex_str(),
        }
    })
}

/// Translates a `codex app-server` notification into an [`AdapterEvent`].
pub fn parse_codex_notification(
    step_id: &str,
    method: &str,
    params: &Value,
) -> Option<AdapterEvent> {
    match method {
        "item/agentMessage/delta" | "item/commandExecution/outputDelta" => {
            let text = params
                .get("delta")
                .or_else(|| params.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let stream = if method.contains("commandExecution") {
                "command"
            } else {
                "assistant"
            };
            Some(AdapterEvent::OutputDelta {
                step_id: step_id.to_string(),
                stream: stream.to_string(),
                text,
            })
        }
        "item/completed" => {
            let summary = extract_text_field(params);
            if summary.is_empty() {
                Some(AdapterEvent::Progress {
                    step_id: step_id.to_string(),
                    percent: None,
                    message: "codex item completed".to_string(),
                })
            } else {
                Some(AdapterEvent::OutputDelta {
                    step_id: step_id.to_string(),
                    stream: "assistant".to_string(),
                    text: summary,
                })
            }
        }
        "turn/completed" => Some(AdapterEvent::Completed {
            step_id: step_id.to_string(),
            summary: extract_text_field(params),
            raw_output: Some(params.clone()),
        }),
        "turn/failed" | "error" => {
            let msg = params
                .get("error")
                .and_then(|e| e.get("message").and_then(Value::as_str).or_else(|| e.as_str()))
                .or_else(|| params.get("message").and_then(Value::as_str))
                .unwrap_or("codex app-server turn failed")
                .to_string();
            Some(AdapterEvent::Failed {
                step_id: step_id.to_string(),
                error: msg,
            })
        }
        _ => Some(AdapterEvent::Progress {
            step_id: step_id.to_string(),
            percent: None,
            message: method.to_string(),
        }),
    }
}

/// Bidirectional JSON-RPC adapter for `codex app-server --stdio` with HITL approval forwarding.
#[derive(Debug, Clone)]
pub struct CodexAppServerAdapter {
    codex_bin: String,
    cancellations: Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>,
}

impl Default for CodexAppServerAdapter {
    fn default() -> Self {
        Self::new("codex")
    }
}

impl CodexAppServerAdapter {
    pub fn new(codex_bin: impl Into<String>) -> Self {
        Self {
            codex_bin: codex_bin.into(),
            cancellations: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Builds the `initialize`, `initialized`, `thread/start`, and `turn/start` payloads.
    pub fn build_handshake_requests(ctx: &ExecutionContext) -> (Value, Value, Value) {
        let sandbox = match ctx.task.isolation_mode {
            IsolationMode::ReadOnly => "read-only",
            IsolationMode::SharedLock | IsolationMode::GitWorktree => "workspace-write",
        };

        let init = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "clientInfo": {
                    "name": "lokiro",
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }
        });

        let initialized = json!({
            "jsonrpc": "2.0",
            "method": "initialized",
            "params": {}
        });

        let mut thread_params = json!({
            "cwd": ctx.working_dir.to_string_lossy().into_owned(),
            "sandbox": sandbox,
        });
        if let Some(model) = ctx.model.as_deref().filter(|m| !m.trim().is_empty()) {
            thread_params["model"] = json!(model);
        }

        let thread_start = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "thread/start",
            "params": thread_params,
        });

        (init, initialized, thread_start)
    }

    pub fn build_turn_start_request(thread_id: &str, prompt: &str) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "turn/start",
            "params": {
                "threadId": thread_id,
                "input": [
                    {
                        "type": "text",
                        "text": prompt,
                    }
                ]
            }
        })
    }
}

impl RuntimeAdapter for CodexAppServerAdapter {
    fn name(&self) -> &'static str {
        "codex-app-server"
    }

    fn provider(&self) -> AgentProvider {
        AgentProvider::Codex
    }

    fn transport(&self) -> AgentTransport {
        AgentTransport::CodexAppServer
    }

    fn health_check(&self) -> BoxFuture<'_, LokiroResult<RuntimeHealth>> {
        Box::pin(async { Ok(detect_local_runtimes().await) })
    }

    fn execute(
        &self,
        ctx: ExecutionContext,
        events: mpsc::Sender<AdapterEvent>,
    ) -> BoxFuture<'_, LokiroResult<ExecutionOutcome>> {
        Box::pin(async move {
            let step_id = ctx.step_id.clone();
            let _ = events
                .send(AdapterEvent::Started {
                    step_id: step_id.clone(),
                    provider: AgentProvider::Codex,
                    transport: AgentTransport::CodexAppServer,
                })
                .await;

            let mut child = Command::new(&self.codex_bin)
                .args(["app-server", "--stdio"])
                .current_dir(&ctx.working_dir)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|err| {
                    LokiroError::Runtime(format!(
                        "failed to spawn '{} app-server --stdio': {err}",
                        self.codex_bin
                    ))
                })?;

            let (cancel_tx, mut cancel_rx) = oneshot::channel();
            self.cancellations
                .lock()
                .await
                .insert(step_id.clone(), cancel_tx);

            let mut stdin = child.stdin.take().ok_or_else(|| {
                LokiroError::Runtime("codex app-server stdin unavailable".to_string())
            })?;
            let stdout = child.stdout.take().ok_or_else(|| {
                LokiroError::Runtime("codex app-server stdout unavailable".to_string())
            })?;
            let mut lines = BufReader::new(stdout).lines();

            let (init_req, initialized_notif, thread_req) = Self::build_handshake_requests(&ctx);

            write_jsonrpc_line(&mut stdin, &init_req).await?;
            let _init_resp = wait_for_response(&mut lines, &Value::from(1)).await?;

            write_jsonrpc_line(&mut stdin, &initialized_notif).await?;
            write_jsonrpc_line(&mut stdin, &thread_req).await?;
            let thread_resp = wait_for_response(&mut lines, &Value::from(2)).await?;

            let thread_id = thread_resp
                .get("thread")
                .and_then(|t| t.get("id"))
                .or_else(|| thread_resp.get("threadId"))
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    LokiroError::Runtime("codex app-server thread/start missing threadId".into())
                })?
                .to_string();

            let turn_req = Self::build_turn_start_request(&thread_id, &ctx.prompt);
            write_jsonrpc_line(&mut stdin, &turn_req).await?;

            let mut accumulated_text = String::new();
            let mut final_raw: Option<Value> = None;

            loop {
                tokio::select! {
                    _ = &mut cancel_rx => {
                        let _ = child.kill().await;
                        self.cancellations.lock().await.remove(&step_id);
                        return Err(LokiroError::Runtime(format!("step {step_id} cancelled")));
                    }
                    line_res = lines.next_line() => {
                        let line = match line_res {
                            Ok(Some(l)) => l,
                            Ok(None) => break,
                            Err(err) => {
                                self.cancellations.lock().await.remove(&step_id);
                                return Err(LokiroError::Runtime(format!(
                                    "error reading codex app-server stdout: {err}"
                                )));
                            }
                        };

                        if line.trim().is_empty() {
                            continue;
                        }

                        match parse_jsonrpc_frame(&line)? {
                            JsonRpcFrame::Response { error: Some(err), .. } => {
                                self.cancellations.lock().await.remove(&step_id);
                                return Err(LokiroError::Runtime(format!(
                                    "codex app-server JSON-RPC error: {err}"
                                )));
                            }
                            JsonRpcFrame::Response { .. } => {}
                            JsonRpcFrame::ServerRequest { id, method, params } => {
                                if let Some(req) = parse_codex_approval_request(&id, &method, &params) {
                                    let _ = events
                                        .send(AdapterEvent::ApprovalRequested {
                                            step_id: step_id.clone(),
                                            request: req.clone(),
                                        })
                                        .await;

                                    let decision = resolve_approval(&ctx, req.clone()).await?;
                                    let _ = events
                                        .send(AdapterEvent::ApprovalResolved {
                                            step_id: step_id.clone(),
                                            request_id: req.request_id,
                                            decision,
                                        })
                                        .await;

                                    let reply = format_codex_approval_response(id, decision);
                                    write_jsonrpc_line(&mut stdin, &reply).await?;
                                } else {
                                    let unsupported = json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "error": {
                                            "code": -32601,
                                            "message": format!("unsupported server request: {method}")
                                        }
                                    });
                                    write_jsonrpc_line(&mut stdin, &unsupported).await?;
                                }
                            }
                            JsonRpcFrame::Notification { method, params } => {
                                if let Some(evt) = parse_codex_notification(&step_id, &method, &params) {
                                    let is_done = matches!(evt, AdapterEvent::Completed { .. });
                                    let is_failed = matches!(evt, AdapterEvent::Failed { .. });
                                    match &evt {
                                        AdapterEvent::OutputDelta { stream, text, .. } if stream == "assistant" => {
                                            accumulated_text.push_str(text);
                                        }
                                        AdapterEvent::Completed { raw_output, summary, .. } => {
                                            if accumulated_text.is_empty() && !summary.is_empty() {
                                                accumulated_text = summary.clone();
                                            }
                                            final_raw = raw_output.clone();
                                        }
                                        AdapterEvent::Failed { error, .. } => {
                                            let _ = events.send(evt.clone()).await;
                                            let _ = child.kill().await;
                                            self.cancellations.lock().await.remove(&step_id);
                                            return Err(LokiroError::Runtime(error.clone()));
                                        }
                                        _ => {}
                                    }
                                    let _ = events.send(evt).await;
                                    if is_done || is_failed {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }

            drop(stdin);
            let _ = child.wait().await;
            self.cancellations.lock().await.remove(&step_id);

            let summary = if accumulated_text.trim().is_empty() {
                format!("codex app-server completed task {}", ctx.task.id)
            } else {
                accumulated_text
            };

            Ok(ExecutionOutcome {
                step_id,
                summary,
                changed_files: Vec::new(),
                raw_output: final_raw,
                completed_at: Utc::now(),
            })
        })
    }

    fn cancel(&self, step_id: &str) -> BoxFuture<'_, LokiroResult<()>> {
        let step_id = step_id.to_string();
        Box::pin(async move {
            if let Some(tx) = self.cancellations.lock().await.remove(&step_id) {
                let _ = tx.send(());
            }
            Ok(())
        })
    }
}

async fn resolve_approval(
    ctx: &ExecutionContext,
    req: RuntimeApprovalRequest,
) -> LokiroResult<ApprovalDecision> {
    if let Some(handler) = &ctx.approval_handler {
        return handler(req).await;
    }

    match ctx.task.approval_policy {
        ApprovalPolicy::None => Ok(ApprovalDecision::Accept),
        _ => Ok(ApprovalDecision::Decline),
    }
}

async fn write_jsonrpc_line(stdin: &mut ChildStdin, value: &Value) -> LokiroResult<()> {
    let mut bytes = serde_json::to_vec(value)
        .map_err(|err| LokiroError::Runtime(format!("failed to serialize JSON-RPC: {err}")))?;
    bytes.push(b'\n');
    stdin
        .write_all(&bytes)
        .await
        .map_err(|err| LokiroError::Runtime(format!("failed writing to app-server stdin: {err}")))?;
    stdin
        .flush()
        .await
        .map_err(|err| LokiroError::Runtime(format!("failed flushing app-server stdin: {err}")))
}

async fn wait_for_response(
    lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    expected_id: &Value,
) -> LokiroResult<Value> {
    while let Some(line) = lines.next_line().await.map_err(|err| {
        LokiroError::Runtime(format!("error reading codex app-server handshake: {err}"))
    })? {
        if line.trim().is_empty() {
            continue;
        }
        if let JsonRpcFrame::Response { id, result, error } = parse_jsonrpc_frame(&line)? {
            if &id == expected_id {
                if let Some(err) = error {
                    return Err(LokiroError::Runtime(format!(
                        "codex app-server error for id {id}: {err}"
                    )));
                }
                return Ok(result.unwrap_or(Value::Null));
            }
        }
    }
    Err(LokiroError::Runtime(format!(
        "codex app-server exited before responding to request id {expected_id}"
    )))
}

fn extract_text_field(val: &Value) -> String {
    val.get("text")
        .or_else(|| val.get("summary"))
        .or_else(|| val.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}
