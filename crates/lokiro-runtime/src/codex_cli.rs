//! 100% ToS-compliant local official Codex CLI adapters (`codex exec` & `codex app-server`).
//!
//! These adapters invoke the user's locally authenticated `codex` binary directly
//! without reading, extracting, decrypting, or proxying any OAuth credentials.

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Instant;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::sync::{Mutex, mpsc, oneshot};

use lokiro_core::{
    AgentProvider, AgentTransport, ApprovalKind, ApprovalPolicy, IsolationMode, LlmUsageStats,
    LokiroError, LokiroResult, ReasoningEffort, default_context_window, estimate_tokens,
    extract_usage_from_json,
};

use crate::adapter::{
    AdapterEvent, ApprovalDecision, BoxFuture, ExecutionContext, ExecutionOutcome, RuntimeAdapter,
    RuntimeApprovalRequest, RuntimeHealth, SessionContinuation, detect_local_runtimes,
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

    /// Composes the CLI prompt argument for fresh vs `resume`/`fork` sessions:
    /// - Fresh (`session_continuation.is_none()`): idempotently prepends `system_prompt`
    ///   without duplicating it if `ctx.prompt` already starts with the same prefix.
    /// - Continuation (`Resume`/`Fork`): omits `system_prompt` and strips any duplicated
    ///   leading `system_prompt` so only the minimal incremental `delta_prompt` is sent.
    pub fn compose_prompt(ctx: &ExecutionContext) -> String {
        let sys = ctx
            .system_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        match (&ctx.session_continuation, sys) {
            (None, Some(prefix)) => {
                if ctx.prompt.trim_start().starts_with(prefix) {
                    ctx.prompt.clone()
                } else if ctx.prompt.trim().is_empty() {
                    prefix.to_string()
                } else {
                    format!("{prefix}\n\n{}", ctx.prompt)
                }
            }
            (Some(_), Some(prefix)) => {
                if let Some(rest) = ctx.prompt.trim_start().strip_prefix(prefix) {
                    let delta = rest.trim_start_matches(['\r', '\n', ' ', '\t']);
                    if !delta.is_empty() {
                        return delta.to_string();
                    }
                }
                ctx.prompt.clone()
            }
            (_, None) => ctx.prompt.clone(),
        }
    }

    /// Builds CLI arguments for `codex exec` (or `codex exec resume` / `fork` when continuing a session).
    pub fn build_args(ctx: &ExecutionContext) -> Vec<String> {
        let mut args = vec!["exec".to_string()];

        match &ctx.session_continuation {
            Some(SessionContinuation::Resume { .. }) => {
                args.push("resume".to_string());
                args.push("--json".to_string());
            }
            Some(SessionContinuation::Fork { .. }) => {
                args.push("fork".to_string());
                args.push("--json".to_string());
            }
            None => {
                let sandbox = match ctx.task.isolation_mode {
                    IsolationMode::ReadOnly => "read-only",
                    IsolationMode::SharedLock | IsolationMode::GitWorktree => "workspace-write",
                };
                args.push("--json".to_string());
                args.push("--cd".to_string());
                args.push(ctx.working_dir.to_string_lossy().into_owned());
                args.push("-s".to_string());
                args.push(sandbox.to_string());
            }
        }

        if let Some(model) = ctx.model.as_deref().filter(|m| !m.trim().is_empty()) {
            args.push("--model".to_string());
            args.push(model.to_string());
        }

        if let Some(effort) = ctx.effort {
            args.push("-c".to_string());
            args.push(format!("model_reasoning_effort=\"{}\"", effort.as_str()));
        }

        if let Some(mcp_url) = ctx.mcp_server_url.as_deref().filter(|u| !u.trim().is_empty()) {
            args.push("-c".to_string());
            args.push(format!("mcp_servers.lokiro.url=\"{mcp_url}\""));
        }

        if let Some(cont) = &ctx.session_continuation {
            let sid = match cont {
                SessionContinuation::Resume { session_id }
                | SessionContinuation::Fork { session_id } => session_id,
            };
            args.push(sid.clone());
        }

        args.push(Self::compose_prompt(ctx));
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
            "thread.started" => {
                let thread_id = val
                    .get("thread_id")
                    .or_else(|| val.get("session_id"))
                    .or_else(|| val.get("thread").and_then(|t| t.get("id")))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(tid) = thread_id {
                    Some(AdapterEvent::ConversationState {
                        step_id: step_id.to_string(),
                        conversation_id: tid.to_string(),
                        provider: AgentProvider::Codex,
                        model: None,
                        run_state: "RUN_STATE_RUNNING".to_string(),
                        summary: Some("codex thread started".to_string()),
                    })
                } else {
                    Some(AdapterEvent::Progress {
                        step_id: step_id.to_string(),
                        percent: Some(10),
                        message: "codex thread started".to_string(),
                    })
                }
            }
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

impl CodexExecAdapter {
    async fn execute_once(
        &self,
        ctx: &ExecutionContext,
        events: &mpsc::Sender<AdapterEvent>,
    ) -> LokiroResult<ExecutionOutcome> {
        let step_id = ctx.step_id.clone();
        let args = Self::build_args(ctx);
        let started_at = Instant::now();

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
        let mut first_delta_at: Option<Instant> = None;
        let mut tool_calls_count: u64 = 0;
        let mut captured_thread_id: Option<String> =
            ctx.session_continuation.as_ref().map(|c| match c {
                SessionContinuation::Resume { session_id }
                | SessionContinuation::Fork { session_id } => session_id.clone(),
            });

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
                            if let Some(mut evt) = Self::parse_jsonl_line(&step_id, &line) {
                                match &mut evt {
                                    AdapterEvent::ConversationState {
                                        conversation_id,
                                        model,
                                        ..
                                    } => {
                                        captured_thread_id = Some(conversation_id.clone());
                                        if model.is_none() {
                                            *model = ctx.model.clone();
                                        }
                                    }
                                    AdapterEvent::OutputDelta { text, .. } if !text.is_empty() => {
                                        if first_delta_at.is_none() {
                                            first_delta_at = Some(Instant::now());
                                        }
                                        last_summary = text.clone();
                                    }
                                    AdapterEvent::ToolCall { .. } => {
                                        tool_calls_count += 1;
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
            return Err(LokiroError::Runtime(msg));
        }

        let summary = if last_summary.is_empty() {
            format!("codex exec completed for task {}", ctx.task.id)
        } else {
            last_summary
        };

        if let Some(ref tid) = captured_thread_id {
            let _ = events
                .send(AdapterEvent::ConversationState {
                    step_id: step_id.clone(),
                    conversation_id: tid.clone(),
                    provider: AgentProvider::Codex,
                    model: ctx.model.clone(),
                    run_state: "RUN_STATE_IDLE".to_string(),
                    summary: Some(summary.clone()),
                })
                .await;
            let mut raw = last_raw.unwrap_or_else(|| json!({}));
            if let Some(obj) = raw.as_object_mut() {
                obj.insert("conversation_id".to_string(), json!(tid));
            }
            last_raw = Some(raw);
        }

        let finished_at = Instant::now();
        let duration_ms = finished_at.duration_since(started_at).as_millis() as u64;
        let ttft_ms = first_delta_at.map(|t| t.duration_since(started_at).as_millis() as u64);
        let streaming_ms = first_delta_at.map(|t| finished_at.duration_since(t).as_millis() as u64);
        let model_name = ctx
            .model
            .clone()
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| "codex-cli".to_string());

        let mut usage = last_raw
            .as_ref()
            .and_then(extract_usage_from_json)
            .unwrap_or_else(|| {
                let est_in = estimate_tokens(&ctx.prompt) as u64;
                let est_out = estimate_tokens(&summary) as u64;
                LlmUsageStats {
                    model: Some(model_name.clone()),
                    input_tokens: est_in,
                    output_tokens: est_out,
                    context_used_tokens: Some(est_in.saturating_add(est_out)),
                    estimated: true,
                    ..Default::default()
                }
            });
        if usage.model.is_none() {
            usage.model = Some(model_name.clone());
        }
        if usage.context_window.is_none() {
            usage.context_window = Some(default_context_window(
                usage.model.as_deref().unwrap_or(&model_name),
            ));
        }
        usage.ttft_ms = ttft_ms;
        usage.streaming_ms = streaming_ms;
        usage.duration_ms = duration_ms.max(1);
        usage.tool_calls_count = tool_calls_count;

        let _ = events
            .send(AdapterEvent::Usage {
                step_id: step_id.clone(),
                usage: usage.clone(),
            })
            .await;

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
            usage: Some(usage),
            completed_at: Utc::now(),
        })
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
            let _ = events
                .send(AdapterEvent::Started {
                    step_id: step_id.clone(),
                    provider: AgentProvider::Codex,
                    transport: AgentTransport::CodexExec,
                })
                .await;

            match self.execute_once(&ctx, &events).await {
                Ok(outcome) => Ok(outcome),
                Err(first_err) if ctx.session_continuation.is_some() => {
                    let _ = events
                        .send(AdapterEvent::Progress {
                            step_id: step_id.clone(),
                            percent: None,
                            message: format!(
                                "codex exec session continuation failed ({first_err}); falling back to fresh session"
                            ),
                        })
                        .await;
                    let mut fallback = ctx.clone();
                    fallback.session_continuation = None;
                    if let Some(full) = ctx
                        .metadata
                        .get("fallback_full_prompt")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                    {
                        fallback.prompt = full.to_string();
                    }
                    match self.execute_once(&fallback, &events).await {
                        Ok(outcome) => Ok(outcome),
                        Err(err) => {
                            let _ = events
                                .send(AdapterEvent::Failed {
                                    step_id,
                                    error: err.to_string(),
                                })
                                .await;
                            Err(err)
                        }
                    }
                }
                Err(err) => {
                    let _ = events
                        .send(AdapterEvent::Failed {
                            step_id,
                            error: err.to_string(),
                        })
                        .await;
                    Err(err)
                }
            }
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

    /// Builds the `initialize`, `initialized`, and `thread/start` (or `thread/resume` / `thread/fork`) payloads.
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

        let thread_method = match &ctx.session_continuation {
            Some(SessionContinuation::Resume { session_id }) => {
                thread_params["threadId"] = json!(session_id);
                "thread/resume"
            }
            Some(SessionContinuation::Fork { session_id }) => {
                thread_params["threadId"] = json!(session_id);
                "thread/fork"
            }
            None => {
                if let Some(sys) = ctx
                    .system_prompt
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    thread_params["developerInstructions"] = json!(sys);
                }
                "thread/start"
            }
        };

        let thread_start = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": thread_method,
            "params": thread_params,
        });

        (init, initialized, thread_start)
    }

    /// Returns the turn prompt for `turn/start`, stripping any leading `system_prompt`
    /// already pinned via `developerInstructions` on `thread/start` or inherited on resume/fork.
    pub fn effective_turn_prompt(ctx: &ExecutionContext) -> String {
        if let Some(sys) = ctx
            .system_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && let Some(rest) = ctx.prompt.trim_start().strip_prefix(sys)
        {
            let delta = rest.trim_start_matches(['\r', '\n', ' ', '\t']);
            if !delta.is_empty() {
                return delta.to_string();
            }
        }
        ctx.prompt.clone()
    }

    pub fn build_turn_start_request(thread_id: &str, prompt: &str) -> Value {
        Self::build_turn_start_request_with_effort(thread_id, prompt, None)
    }

    pub fn build_turn_start_request_with_effort(
        thread_id: &str,
        prompt: &str,
        effort: Option<ReasoningEffort>,
    ) -> Value {
        let mut params = json!({
            "threadId": thread_id,
            "input": [
                {
                    "type": "text",
                    "text": prompt,
                }
            ]
        });
        if let Some(eff) = effort {
            params["effort"] = json!(eff.as_str());
        }
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "turn/start",
            "params": params
        })
    }

    async fn execute_once(
        &self,
        ctx: &ExecutionContext,
        events: &mpsc::Sender<AdapterEvent>,
    ) -> LokiroResult<ExecutionOutcome> {
        let step_id = ctx.step_id.clone();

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

        let (init_req, initialized_notif, thread_req) = Self::build_handshake_requests(ctx);

        write_jsonrpc_line(&mut stdin, &init_req).await?;
        let _init_resp = wait_for_response(&mut lines, &Value::from(1)).await?;

        write_jsonrpc_line(&mut stdin, &initialized_notif).await?;
        write_jsonrpc_line(&mut stdin, &thread_req).await?;
        let thread_resp = match wait_for_response(&mut lines, &Value::from(2)).await {
            Ok(resp) => resp,
            Err(err) => {
                let _ = child.kill().await;
                self.cancellations.lock().await.remove(&step_id);
                return Err(err);
            }
        };

        let thread_id = thread_resp
            .get("thread")
            .and_then(|t| t.get("id"))
            .or_else(|| thread_resp.get("threadId"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                LokiroError::Runtime("codex app-server thread/start missing threadId".into())
            })?
            .to_string();

        let _ = events
            .send(AdapterEvent::ConversationState {
                step_id: step_id.clone(),
                conversation_id: thread_id.clone(),
                provider: AgentProvider::Codex,
                model: ctx.model.clone(),
                run_state: "RUN_STATE_RUNNING".to_string(),
                summary: Some(format!("codex app-server thread {thread_id}")),
            })
            .await;

        let turn_prompt = Self::effective_turn_prompt(ctx);
        let turn_req =
            Self::build_turn_start_request_with_effort(&thread_id, &turn_prompt, ctx.effort);
        let started_at = Instant::now();
        write_jsonrpc_line(&mut stdin, &turn_req).await?;

        let mut accumulated_text = String::new();
        let mut final_raw: Option<Value> = None;
        let mut latest_usage: Option<LlmUsageStats> = None;
        let mut first_delta_at: Option<Instant> = None;
        let mut tool_calls_count: u64 = 0;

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

                                let decision = resolve_approval(ctx, req.clone()).await?;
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
                            if method == "thread/tokenUsage/updated"
                                && let Some(u) = extract_usage_from_json(&params)
                            {
                                latest_usage = Some(u);
                            }
                            if let Some(evt) = parse_codex_notification(&step_id, &method, &params) {
                                let is_done = matches!(evt, AdapterEvent::Completed { .. });
                                let is_failed = matches!(evt, AdapterEvent::Failed { .. });
                                match &evt {
                                    AdapterEvent::OutputDelta { stream, text, .. } if stream == "assistant" => {
                                        if first_delta_at.is_none() && !text.is_empty() {
                                            first_delta_at = Some(Instant::now());
                                        }
                                        accumulated_text.push_str(text);
                                    }
                                    AdapterEvent::ToolCall { .. } => {
                                        tool_calls_count += 1;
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

        let _ = events
            .send(AdapterEvent::ConversationState {
                step_id: step_id.clone(),
                conversation_id: thread_id.clone(),
                provider: AgentProvider::Codex,
                model: ctx.model.clone(),
                run_state: "RUN_STATE_IDLE".to_string(),
                summary: Some(summary.clone()),
            })
            .await;

        let mut raw = final_raw.unwrap_or_else(|| json!({}));
        if let Some(obj) = raw.as_object_mut() {
            obj.insert("conversation_id".to_string(), json!(thread_id));
        }

        let finished_at = Instant::now();
        let duration_ms = finished_at.duration_since(started_at).as_millis() as u64;
        let ttft_ms = first_delta_at.map(|t| t.duration_since(started_at).as_millis() as u64);
        let streaming_ms = first_delta_at.map(|t| finished_at.duration_since(t).as_millis() as u64);
        let model_name = ctx
            .model
            .clone()
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| "codex-app-server".to_string());

        let mut usage = extract_usage_from_json(&raw)
            .or(latest_usage)
            .unwrap_or_else(|| {
                let est_in = estimate_tokens(&ctx.prompt) as u64;
                let est_out = estimate_tokens(&summary) as u64;
                LlmUsageStats {
                    model: Some(model_name.clone()),
                    input_tokens: est_in,
                    output_tokens: est_out,
                    context_used_tokens: Some(est_in.saturating_add(est_out)),
                    estimated: true,
                    ..Default::default()
                }
            });
        if usage.model.is_none() {
            usage.model = Some(model_name.clone());
        }
        if usage.context_window.is_none() {
            usage.context_window = Some(default_context_window(
                usage.model.as_deref().unwrap_or(&model_name),
            ));
        }
        usage.ttft_ms = ttft_ms;
        usage.streaming_ms = streaming_ms;
        usage.duration_ms = duration_ms.max(1);
        usage.tool_calls_count = tool_calls_count;

        let _ = events
            .send(AdapterEvent::Usage {
                step_id: step_id.clone(),
                usage: usage.clone(),
            })
            .await;

        Ok(ExecutionOutcome {
            step_id,
            summary,
            changed_files: Vec::new(),
            raw_output: Some(raw),
            usage: Some(usage),
            completed_at: Utc::now(),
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

            match self.execute_once(&ctx, &events).await {
                Ok(outcome) => Ok(outcome),
                Err(first_err) if ctx.session_continuation.is_some() => {
                    let _ = events
                        .send(AdapterEvent::Progress {
                            step_id: step_id.clone(),
                            percent: None,
                            message: format!(
                                "codex app-server session continuation failed ({first_err}); falling back to thread/start"
                            ),
                        })
                        .await;
                    let mut fallback = ctx.clone();
                    fallback.session_continuation = None;
                    if let Some(full) = ctx
                        .metadata
                        .get("fallback_full_prompt")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                    {
                        fallback.prompt = full.to_string();
                    }
                    self.execute_once(&fallback, &events).await
                }
                Err(err) => Err(err),
            }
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
        if let JsonRpcFrame::Response { id, result, error } = parse_jsonrpc_frame(&line)?
            && &id == expected_id
        {
            if let Some(err) = error {
                return Err(LokiroError::Runtime(format!(
                    "codex app-server error for id {id}: {err}"
                )));
            }
            return Ok(result.unwrap_or(Value::Null));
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
