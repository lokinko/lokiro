//! 100% ToS-compliant local official Codex CLI adapters (`codex exec` & `codex app-server`).

use std::process::Stdio;
use std::time::Instant;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::sync::mpsc;

use lokiro_core::{
    AgentProvider, AgentTransport, ApprovalKind, ApprovalPolicy, IsolationMode, LlmUsageStats,
    LokiroError, LokiroResult, ReasoningEffort, estimate_tokens, extract_usage_from_json,
    read_first_nonempty_json_str, read_nonempty_json_str,
};

use crate::adapter::{
    AdapterEvent, ApprovalDecision, BoxFuture, CancelRegistry, EventSink, ExecutionContext,
    ExecutionOutcome, RuntimeAdapter, RuntimeApprovalRequest, RuntimeHealth, SessionContinuation,
    detect_local_runtimes, extract_json_error_message, finalize_usage_stats,
    insert_conversation_id, run_streaming_cli_child, strip_system_prefix,
};
use crate::non_empty_trimmed;

fn sandbox_for(isolation: IsolationMode) -> &'static str {
    match isolation {
        IsolationMode::ReadOnly => "read-only",
        IsolationMode::SharedLock | IsolationMode::GitWorktree => "workspace-write",
    }
}

fn build_fallback_ctx(ctx: &ExecutionContext) -> ExecutionContext {
    let mut fallback = ctx.clone();
    fallback.session_continuation = None;
    if let Some(full) = read_nonempty_json_str(&ctx.metadata, "fallback_full_prompt") {
        fallback.prompt = full;
    }
    fallback
}

fn extract_text_field(val: &Value) -> String {
    read_first_nonempty_json_str(val, &["text", "summary", "message"]).unwrap_or_default()
}

fn is_unsupported_subagent_config_error(err: &LokiroError) -> bool {
    let lower = err.to_string().to_ascii_lowercase();
    lower.contains("multi_agent")
        || lower.contains("max_threads")
        || lower.contains("unknown field")
        || lower.contains("unknown config")
        || lower.contains("invalid config")
        || lower.contains("unrecognized")
        || lower.contains("unexpected argument")
        || lower.contains("invalid params")
        || lower.contains("did not match any variant")
}

fn is_subagent_item_type(item_type: &str) -> bool {
    let lower = item_type.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "collab_tool_call" | "subagent_call" | "spawn_agent" | "send_input" | "wait_agent" | "close_agent" | "agent_spawn"
    ) || lower.contains("subagent")
        || lower.contains("collab")
}

#[allow(clippy::too_many_arguments)]
async fn finalize_codex_outcome(
    ctx: &ExecutionContext,
    sink: EventSink<'_>,
    summary: String,
    mut raw: Option<Value>,
    conv_id: Option<String>,
    usage_override: Option<LlmUsageStats>,
    default_model: &str,
    started_at: Instant,
    first_delta_at: Option<Instant>,
    tool_calls_count: u64,
    emit_completed: bool,
) -> ExecutionOutcome {
    if let Some(ref tid) = conv_id {
        sink.conv_state(tid, AgentProvider::Codex, ctx.model.clone(), "RUN_STATE_IDLE", Some(summary.clone())).await;
        insert_conversation_id(&mut raw, tid);
    }
    let finished_at = Instant::now();
    let usage = finalize_usage_stats(
        raw.as_ref().and_then(extract_usage_from_json).or(usage_override),
        ctx.effective_model(default_model),
        estimate_tokens(&ctx.prompt) as u64,
        estimate_tokens(&summary) as u64,
        finished_at.duration_since(started_at).as_millis() as u64,
        first_delta_at.map(|t| t.duration_since(started_at).as_millis() as u64),
        first_delta_at.map(|t| finished_at.duration_since(t).as_millis() as u64),
        Some(tool_calls_count),
    );
    sink.usage(&usage).await;
    if emit_completed {
        sink.completed(&summary, raw.clone()).await;
    }
    ExecutionOutcome {
        step_id: ctx.step_id.clone(),
        summary,
        changed_files: Vec::new(),
        raw_output: raw,
        usage: Some(usage),
        completed_at: Utc::now(),
    }
}

/// Non-interactive Codex CLI runner (`codex exec --json ...`).
#[derive(Debug, Clone)]
pub struct CodexExecAdapter {
    codex_bin: String,
    cancellations: CancelRegistry,
}

impl Default for CodexExecAdapter {
    fn default() -> Self { Self::new("codex") }
}

impl CodexExecAdapter {
    pub fn new(codex_bin: impl Into<String>) -> Self {
        Self { codex_bin: codex_bin.into(), cancellations: CancelRegistry::new() }
    }

    pub fn compose_prompt(ctx: &ExecutionContext) -> String {
        let sys = ctx.system_prompt.as_deref().and_then(non_empty_trimmed);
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
            (Some(_), Some(_)) => strip_system_prefix(sys, &ctx.prompt).to_string(),
            (_, None) => ctx.prompt.clone(),
        }
    }

    pub fn build_args(ctx: &ExecutionContext) -> Vec<String> {
        Self::build_args_with_subagent_config(ctx, true)
    }

    pub fn build_args_with_subagent_config(ctx: &ExecutionContext, include_subagent_config: bool) -> Vec<String> {
        let mut args = vec!["exec".to_string()];
        match &ctx.session_continuation {
            Some(SessionContinuation::Resume { .. }) => args.extend(["resume".into(), "--json".into()]),
            Some(SessionContinuation::Fork { .. }) => args.extend(["fork".into(), "--json".into()]),
            None => args.extend([
                "--json".into(),
                "--cd".into(),
                ctx.working_dir.to_string_lossy().into_owned(),
                "-s".into(),
                sandbox_for(ctx.task.isolation_mode).into(),
            ]),
        }
        if let Some(model) = ctx.model.as_deref().and_then(non_empty_trimmed) {
            args.extend(["--model".into(), model.into()]);
        }
        if let Some(effort) = ctx.effort {
            args.extend(["-c".into(), format!("model_reasoning_effort=\"{}\"", effort.as_str())]);
        }
        if let Some(mcp_url) = ctx.mcp_server_url.as_deref().and_then(non_empty_trimmed) {
            args.extend(["-c".into(), format!("mcp_servers.lokiro.url=\"{mcp_url}\"")]);
        }
        if include_subagent_config {
            let policy = ctx.subagent_policy();
            if policy.enabled {
                args.extend([
                    "-c".into(),
                    "features.multi_agent=true".into(),
                    "-c".into(),
                    format!("agents.max_threads={}", policy.max_parallel_subagents),
                ]);
            } else {
                args.extend(["-c".into(), "features.multi_agent=false".into()]);
            }
        }
        if let Some(ref cont) = ctx.session_continuation {
            args.push(cont.session_id().to_string());
        }
        args.push(Self::compose_prompt(ctx));
        args
    }

    pub fn parse_jsonl_line(step_id: &str, line: &str) -> Option<AdapterEvent> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            return Some(AdapterEvent::OutputDelta {
                step_id: step_id.into(),
                stream: "stdout".into(),
                text: trimmed.into(),
            });
        };
        let event_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        match event_type {
            "thread.started" => {
                let tid = val
                    .get("thread_id")
                    .or_else(|| val.get("session_id"))
                    .or_else(|| val.get("thread").and_then(|t| t.get("id")))
                    .and_then(Value::as_str)
                    .and_then(non_empty_trimmed);
                Some(match tid {
                    Some(tid) => AdapterEvent::ConversationState {
                        step_id: step_id.into(),
                        conversation_id: tid.into(),
                        provider: AgentProvider::Codex,
                        model: None,
                        run_state: "RUN_STATE_RUNNING".into(),
                        summary: Some("codex thread started".into()),
                    },
                    None => AdapterEvent::Progress {
                        step_id: step_id.into(),
                        percent: Some(10),
                        message: "codex thread started".into(),
                    },
                })
            }
            "turn.started" => Some(AdapterEvent::Progress {
                step_id: step_id.into(),
                percent: Some(20),
                message: "codex turn started".into(),
            }),
            "item.agent_message.delta" | "agent_message.delta" | "message.delta" => {
                Some(AdapterEvent::OutputDelta {
                    step_id: step_id.into(),
                    stream: "assistant".into(),
                    text: val.get("delta").or_else(|| val.get("text")).and_then(Value::as_str).unwrap_or("").into(),
                })
            }
            "item.completed" | "item.started" => {
                let item = val.get("item").unwrap_or(&val);
                let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
                match item_type {
                    "agent_message" => {
                        let text = extract_text_field(item);
                        if !text.is_empty() {
                            return Some(AdapterEvent::OutputDelta {
                                step_id: step_id.into(),
                                stream: "assistant".into(),
                                text,
                            });
                        }
                    }
                    "command_execution" => {
                        let cmd = item.get("command").and_then(Value::as_str).unwrap_or("command");
                        return Some(AdapterEvent::ToolCall {
                            step_id: step_id.into(),
                            tool_name: "command_execution".into(),
                            arguments: json!({ "command": cmd, "phase": event_type }),
                        });
                    }
                    "file_change" => {
                        return Some(AdapterEvent::Artifact {
                            step_id: step_id.into(),
                            name: "file_change".into(),
                            path: item.get("path").and_then(Value::as_str).map(Into::into),
                            summary: item.get("summary").and_then(Value::as_str).unwrap_or("file modified").into(),
                        });
                    }
                    other if is_subagent_item_type(other) => {
                        let tool = read_first_nonempty_json_str(item, &["tool", "name", "action"]).unwrap_or_else(|| other.to_string());
                        return Some(AdapterEvent::ToolCall {
                            step_id: step_id.into(),
                            tool_name: format!("subagent:{tool}"),
                            arguments: json!({
                                "phase": event_type,
                                "item_type": other,
                                "status": item.get("status").cloned().unwrap_or(Value::Null),
                                "receiver_thread_ids": item.get("receiver_thread_ids").cloned().unwrap_or(Value::Null),
                                "prompt": item.get("prompt").cloned().unwrap_or(Value::Null),
                            }),
                        });
                    }
                    _ => {}
                }
                Some(AdapterEvent::Progress {
                    step_id: step_id.into(),
                    percent: None,
                    message: format!("{event_type}:{item_type}"),
                })
            }
            "turn.completed" => Some(AdapterEvent::Completed {
                step_id: step_id.into(),
                summary: extract_text_field(&val),
                raw_output: Some(val),
            }),
            "turn.failed" | "error" => Some(AdapterEvent::Failed {
                step_id: step_id.into(),
                error: extract_json_error_message(&val).unwrap_or_else(|| "codex exec failed".into()),
            }),
            other if other.starts_with("collab.") || other.starts_with("subagent.") || matches!(other, "agent.spawned" | "agent.completed" | "agent.progress") => {
                if other.contains("spawn") || other.contains("call") {
                    let tool = read_first_nonempty_json_str(&val, &["tool", "name", "action"]).unwrap_or_else(|| other.to_string());
                    Some(AdapterEvent::ToolCall {
                        step_id: step_id.into(),
                        tool_name: format!("subagent:{tool}"),
                        arguments: val,
                    })
                } else {
                    let detail = extract_text_field(&val);
                    Some(AdapterEvent::Progress {
                        step_id: step_id.into(),
                        percent: None,
                        message: if detail.is_empty() { other.to_string() } else { format!("{other}: {detail}") },
                    })
                }
            }
            _ => Some(AdapterEvent::Progress {
                step_id: step_id.into(),
                percent: None,
                message: if event_type.is_empty() { trimmed } else { event_type }.into(),
            }),
        }
    }

    async fn execute_once(
        &self,
        ctx: &ExecutionContext,
        sink: EventSink<'_>,
        include_subagent_config: bool,
    ) -> LokiroResult<ExecutionOutcome> {
        let started_at = Instant::now();
        let mut cmd = Command::new(&self.codex_bin);
        cmd.args(Self::build_args_with_subagent_config(ctx, include_subagent_config))
            .current_dir(&ctx.working_dir);
        let stream = run_streaming_cli_child(
            cmd,
            &self.codex_bin,
            "codex exec",
            ctx,
            sink,
            &self.cancellations,
            false,
            false,
            Self::parse_jsonl_line,
        )
        .await?;

        let summary = if stream.summary.is_empty() {
            format!("codex exec completed for task {}", ctx.task.id)
        } else {
            stream.summary
        };
        let conv_id = stream
            .conversation_id
            .or_else(|| ctx.session_continuation.as_ref().map(|c| c.session_id().to_string()));
        Ok(finalize_codex_outcome(
            ctx,
            sink,
            summary,
            stream.raw_output,
            conv_id,
            None,
            "codex-cli",
            started_at,
            stream.first_delta_at,
            stream.tool_calls_count,
            true,
        )
        .await)
    }

    async fn execute_with_config_fallback(
        &self,
        ctx: &ExecutionContext,
        sink: EventSink<'_>,
    ) -> LokiroResult<ExecutionOutcome> {
        match self.execute_once(ctx, sink, true).await {
            Ok(outcome) => Ok(outcome),
            Err(first_err) if is_unsupported_subagent_config_error(&first_err) => {
                sink.progress(
                    None,
                    format!("codex exec did not recognize subagent config flags ({first_err}); retrying without multi-agent config"),
                )
                .await;
                self.execute_once(ctx, sink, false).await
            }
            Err(err) => Err(err),
        }
    }
}

impl RuntimeAdapter for CodexExecAdapter {
    fn name(&self) -> &'static str { "codex-exec" }
    fn provider(&self) -> AgentProvider { AgentProvider::Codex }
    fn transport(&self) -> AgentTransport { AgentTransport::CodexExec }
    fn health_check(&self) -> BoxFuture<'_, LokiroResult<RuntimeHealth>> {
        Box::pin(async { Ok(detect_local_runtimes().await) })
    }

    fn execute(&self, ctx: ExecutionContext, events: mpsc::Sender<AdapterEvent>) -> BoxFuture<'_, LokiroResult<ExecutionOutcome>> {
        Box::pin(async move {
            let sink = EventSink::new(&events, &ctx.step_id);
            sink.started(AgentProvider::Codex, AgentTransport::CodexExec).await;
            let res = match self.execute_with_config_fallback(&ctx, sink).await {
                Ok(outcome) => Ok(outcome),
                Err(first_err) if ctx.session_continuation.is_some() => {
                    sink.progress(None, format!("codex exec session continuation failed ({first_err}); falling back to fresh session")).await;
                    self.execute_with_config_fallback(&build_fallback_ctx(&ctx), sink).await
                }
                Err(err) => Err(err),
            };
            if let Err(ref err) = res {
                sink.failed(err.to_string()).await;
            }
            res
        })
    }

    fn cancel(&self, step_id: &str) -> BoxFuture<'_, LokiroResult<()>> {
        self.cancellations.cancel_future(step_id)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "frame_kind", rename_all = "snake_case")]
pub enum JsonRpcFrame {
    Response { id: Value, result: Option<Value>, error: Option<Value> },
    ServerRequest { id: Value, method: String, params: Value },
    Notification { method: String, params: Value },
}

pub fn parse_jsonrpc_frame(line: &str) -> LokiroResult<JsonRpcFrame> {
    let val: Value = serde_json::from_str(line.trim())
        .map_err(|err| LokiroError::Runtime(format!("invalid JSON-RPC frame from codex app-server: {err}")))?;
    let method = val.get("method").and_then(Value::as_str);
    let id = val.get("id").cloned().filter(|v| !v.is_null());
    let params = || val.get("params").cloned().unwrap_or(Value::Null);
    match (id, method) {
        (Some(id), Some(m)) => Ok(JsonRpcFrame::ServerRequest { id, method: m.into(), params: params() }),
        (None, Some(m)) => Ok(JsonRpcFrame::Notification { method: m.into(), params: params() }),
        (Some(id), None) => Ok(JsonRpcFrame::Response { id, result: val.get("result").cloned(), error: val.get("error").cloned() }),
        (None, None) => Err(LokiroError::Runtime("JSON-RPC frame missing both 'id' and 'method'".into())),
    }
}

pub fn parse_codex_approval_request(id: &Value, method: &str, params: &Value) -> Option<RuntimeApprovalRequest> {
    let kind = match method {
        "item/commandExecution/requestApproval" | "execCommandApproval" => ApprovalKind::CommandExecution,
        "item/fileChange/requestApproval" | "applyPatchApproval" => ApprovalKind::FileConflictOverride,
        _ => return None,
    };
    let request_id = match id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let title = if kind == ApprovalKind::CommandExecution {
        let cmd = params.get("command").or_else(|| params.get("parsedCmd")).and_then(Value::as_str).unwrap_or("Command execution approval");
        format!("Codex Command Approval: {cmd}")
    } else {
        "Codex File Change Approval".into()
    };
    let description = read_first_nonempty_json_str(params, &["reason", "cwd"]).unwrap_or_else(|| method.into());
    Some(RuntimeApprovalRequest { request_id, kind, title, description, payload: json!({ "method": method, "params": params }) })
}

pub fn format_codex_approval_response(id: Value, decision: ApprovalDecision) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": { "decision": decision.as_codex_str() } })
}

pub fn parse_codex_notification(step_id: &str, method: &str, params: &Value) -> Option<AdapterEvent> {
    match method {
        "item/agentMessage/delta" | "item/commandExecution/outputDelta" => Some(AdapterEvent::OutputDelta {
            step_id: step_id.into(),
            stream: if method.contains("commandExecution") { "command" } else { "assistant" }.into(),
            text: params.get("delta").or_else(|| params.get("text")).and_then(Value::as_str).unwrap_or("").into(),
        }),
        "item/started" | "item/completed" => {
            if let Some(item) = params.get("item")
                && let Some(item_type) = item.get("type").and_then(Value::as_str)
                && is_subagent_item_type(item_type)
            {
                let tool = read_first_nonempty_json_str(item, &["tool", "name", "action"]).unwrap_or_else(|| item_type.to_string());
                return Some(AdapterEvent::ToolCall {
                    step_id: step_id.into(),
                    tool_name: format!("subagent:{tool}"),
                    arguments: json!({
                        "method": method,
                        "item_type": item_type,
                        "item": item,
                    }),
                });
            }
            if method == "item/started" {
                return Some(AdapterEvent::Progress { step_id: step_id.into(), percent: None, message: "codex item started".into() });
            }
            let summary = extract_text_field(params);
            Some(if summary.is_empty() {
                AdapterEvent::Progress { step_id: step_id.into(), percent: None, message: "codex item completed".into() }
            } else {
                AdapterEvent::OutputDelta { step_id: step_id.into(), stream: "assistant".into(), text: summary }
            })
        }
        other if other.starts_with("item/collab") || other.starts_with("collab/") || other.starts_with("subagent/") || other.contains("subagent") => {
            if other.contains("ToolCall") || other.contains("spawn") || other.contains("call") {
                let tool = read_first_nonempty_json_str(params, &["tool", "name", "action"]).unwrap_or_else(|| other.to_string());
                Some(AdapterEvent::ToolCall {
                    step_id: step_id.into(),
                    tool_name: format!("subagent:{tool}"),
                    arguments: params.clone(),
                })
            } else {
                let detail = extract_text_field(params);
                Some(AdapterEvent::Progress {
                    step_id: step_id.into(),
                    percent: None,
                    message: if detail.is_empty() { other.to_string() } else { format!("{other}: {detail}") },
                })
            }
        }
        "turn/completed" => Some(AdapterEvent::Completed {
            step_id: step_id.into(),
            summary: extract_text_field(params),
            raw_output: Some(params.clone()),
        }),
        "turn/failed" | "error" => Some(AdapterEvent::Failed {
            step_id: step_id.into(),
            error: extract_json_error_message(params).unwrap_or_else(|| "codex app-server turn failed".into()),
        }),
        _ => Some(AdapterEvent::Progress { step_id: step_id.into(), percent: None, message: method.into() }),
    }
}

#[derive(Debug, Clone)]
pub struct CodexAppServerAdapter {
    codex_bin: String,
    cancellations: CancelRegistry,
}

impl Default for CodexAppServerAdapter {
    fn default() -> Self { Self::new("codex") }
}

impl CodexAppServerAdapter {
    pub fn new(codex_bin: impl Into<String>) -> Self {
        Self { codex_bin: codex_bin.into(), cancellations: CancelRegistry::new() }
    }

    pub fn build_handshake_requests(ctx: &ExecutionContext) -> (Value, Value, Value) {
        Self::build_handshake_requests_with_subagent_config(ctx, true)
    }

    pub fn build_handshake_requests_with_subagent_config(
        ctx: &ExecutionContext,
        include_subagent_config: bool,
    ) -> (Value, Value, Value) {
        let init = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "clientInfo": { "name": "lokiro", "version": env!("CARGO_PKG_VERSION") } } });
        let initialized = json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} });
        let mut thread_params = json!({ "cwd": ctx.working_dir.to_string_lossy().into_owned(), "sandbox": sandbox_for(ctx.task.isolation_mode) });
        if let Some(model) = ctx.model.as_deref().and_then(non_empty_trimmed) {
            thread_params["model"] = json!(model);
        }
        if include_subagent_config {
            let policy = ctx.subagent_policy();
            thread_params["config"] = if policy.enabled {
                json!({
                    "features": { "multi_agent": true },
                    "agents": { "max_threads": policy.max_parallel_subagents }
                })
            } else {
                json!({ "features": { "multi_agent": false } })
            };
        }
        let thread_method = match &ctx.session_continuation {
            Some(SessionContinuation::Resume { session_id }) => { thread_params["threadId"] = json!(session_id); "thread/resume" }
            Some(SessionContinuation::Fork { session_id }) => { thread_params["threadId"] = json!(session_id); "thread/fork" }
            None => {
                if let Some(sys) = ctx.system_prompt.as_deref().and_then(non_empty_trimmed) {
                    thread_params["developerInstructions"] = json!(sys);
                }
                "thread/start"
            }
        };
        (init, initialized, json!({ "jsonrpc": "2.0", "id": 2, "method": thread_method, "params": thread_params }))
    }

    pub fn effective_turn_prompt(ctx: &ExecutionContext) -> String {
        strip_system_prefix(ctx.system_prompt.as_deref(), &ctx.prompt).to_string()
    }

    pub fn build_turn_start_request(thread_id: &str, prompt: &str) -> Value {
        Self::build_turn_start_request_with_effort(thread_id, prompt, None)
    }

    pub fn build_turn_start_request_with_effort(
        thread_id: &str,
        prompt: &str,
        effort: Option<ReasoningEffort>,
    ) -> Value {
        let mut params = json!({ "threadId": thread_id, "input": [{ "type": "text", "text": prompt }] });
        if let Some(eff) = effort {
            params["effort"] = json!(eff.as_str());
        }
        json!({ "jsonrpc": "2.0", "id": 3, "method": "turn/start", "params": params })
    }

    async fn execute_once(
        &self,
        ctx: &ExecutionContext,
        sink: EventSink<'_>,
        include_subagent_config: bool,
    ) -> LokiroResult<ExecutionOutcome> {
        let mut child = Command::new(&self.codex_bin)
            .args(["app-server", "--stdio"])
            .current_dir(&ctx.working_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|err| LokiroError::Runtime(format!("failed to spawn '{} app-server --stdio': {err}", self.codex_bin)))?;

        let (_guard, mut cancel_rx) = self.cancellations.register(&ctx.step_id);
        let mut stdin = child.stdin.take().ok_or_else(|| LokiroError::Runtime("codex app-server stdin unavailable".into()))?;
        let stdout = child.stdout.take().ok_or_else(|| LokiroError::Runtime("codex app-server stdout unavailable".into()))?;
        let mut lines = BufReader::new(stdout).lines();

        let (init_req, initialized_notif, thread_req) =
            Self::build_handshake_requests_with_subagent_config(ctx, include_subagent_config);
        write_jsonrpc_line(&mut stdin, &init_req).await?;
        let _ = wait_for_response(&mut lines, &Value::from(1)).await?;
        write_jsonrpc_line(&mut stdin, &initialized_notif).await?;
        write_jsonrpc_line(&mut stdin, &thread_req).await?;
        let thread_resp = match wait_for_response(&mut lines, &Value::from(2)).await {
            Ok(resp) => resp,
            Err(err) => {
                let _ = child.kill().await;
                return Err(err);
            }
        };

        let thread_id = thread_resp
            .get("thread")
            .and_then(|t| t.get("id"))
            .or_else(|| thread_resp.get("threadId"))
            .and_then(Value::as_str)
            .ok_or_else(|| LokiroError::Runtime("codex app-server thread/start missing threadId".into()))?
            .to_string();
        sink.conv_state(&thread_id, AgentProvider::Codex, ctx.model.clone(), "RUN_STATE_RUNNING", Some(format!("codex app-server thread {thread_id}"))).await;

        let started_at = Instant::now();
        write_jsonrpc_line(&mut stdin, &Self::build_turn_start_request_with_effort(&thread_id, &Self::effective_turn_prompt(ctx), ctx.effort)).await?;

        let mut accumulated_text = String::new();
        let mut final_raw: Option<Value> = None;
        let mut latest_usage: Option<LlmUsageStats> = None;
        let mut first_delta_at: Option<Instant> = None;
        let mut tool_calls_count: u64 = 0;

        loop {
            tokio::select! {
                _ = &mut cancel_rx => {
                    let _ = child.kill().await;
                    return Err(LokiroError::Runtime(format!("step {} cancelled", ctx.step_id)));
                }
                line_res = lines.next_line() => {
                    let line = match line_res {
                        Ok(Some(l)) => l,
                        Ok(None) => break,
                        Err(err) => return Err(LokiroError::Runtime(format!("error reading codex app-server stdout: {err}"))),
                    };
                    if line.trim().is_empty() { continue; }
                    match parse_jsonrpc_frame(&line)? {
                        JsonRpcFrame::Response { error: Some(err), .. } => {
                            return Err(LokiroError::Runtime(format!("codex app-server JSON-RPC error: {err}")));
                        }
                        JsonRpcFrame::Response { .. } => {}
                        JsonRpcFrame::ServerRequest { id, method, params } => {
                            if let Some(req) = parse_codex_approval_request(&id, &method, &params) {
                                sink.send(AdapterEvent::ApprovalRequested { step_id: ctx.step_id.clone(), request: req.clone() }).await;
                                let decision = resolve_approval(ctx, req.clone()).await?;
                                sink.send(AdapterEvent::ApprovalResolved { step_id: ctx.step_id.clone(), request_id: req.request_id, decision }).await;
                                write_jsonrpc_line(&mut stdin, &format_codex_approval_response(id, decision)).await?;
                            } else {
                                write_jsonrpc_line(&mut stdin, &json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("unsupported server request: {method}") } })).await?;
                            }
                        }
                        JsonRpcFrame::Notification { method, params } => {
                            if method == "thread/tokenUsage/updated" && let Some(u) = extract_usage_from_json(&params) {
                                latest_usage = Some(u);
                            }
                            if let Some(evt) = parse_codex_notification(&ctx.step_id, &method, &params) {
                                let is_done = matches!(evt, AdapterEvent::Completed { .. });
                                match &evt {
                                    AdapterEvent::OutputDelta { stream, text, .. } if stream == "assistant" => {
                                        if !text.is_empty() { first_delta_at.get_or_insert_with(Instant::now); }
                                        accumulated_text.push_str(text);
                                    }
                                    AdapterEvent::ToolCall { .. } => tool_calls_count += 1,
                                    AdapterEvent::Completed { raw_output, summary, .. } => {
                                        if accumulated_text.is_empty() && !summary.is_empty() { accumulated_text = summary.clone(); }
                                        final_raw = raw_output.clone();
                                    }
                                    AdapterEvent::Failed { error, .. } => {
                                        sink.send(evt.clone()).await;
                                        let _ = child.kill().await;
                                        return Err(LokiroError::Runtime(error.clone()));
                                    }
                                    _ => {}
                                }
                                sink.send(evt).await;
                                if is_done { break; }
                            }
                        }
                    }
                }
            }
        }

        drop(stdin);
        let _ = child.wait().await;
        let summary = if accumulated_text.trim().is_empty() {
            format!("codex app-server completed task {}", ctx.task.id)
        } else {
            accumulated_text
        };
        Ok(finalize_codex_outcome(
            ctx,
            sink,
            summary,
            final_raw,
            Some(thread_id),
            latest_usage,
            "codex-app-server",
            started_at,
            first_delta_at,
            tool_calls_count,
            false,
        )
        .await)
    }
    async fn execute_with_config_fallback(
        &self,
        ctx: &ExecutionContext,
        sink: EventSink<'_>,
    ) -> LokiroResult<ExecutionOutcome> {
        match self.execute_once(ctx, sink, true).await {
            Ok(outcome) => Ok(outcome),
            Err(first_err) if is_unsupported_subagent_config_error(&first_err) => {
                sink.progress(
                    None,
                    format!("codex app-server rejected subagent config ({first_err}); retrying without multi-agent config"),
                )
                .await;
                self.execute_once(ctx, sink, false).await
            }
            Err(err) => Err(err),
        }
    }
}

impl RuntimeAdapter for CodexAppServerAdapter {
    fn name(&self) -> &'static str { "codex-app-server" }
    fn provider(&self) -> AgentProvider { AgentProvider::Codex }
    fn transport(&self) -> AgentTransport { AgentTransport::CodexAppServer }
    fn health_check(&self) -> BoxFuture<'_, LokiroResult<RuntimeHealth>> {
        Box::pin(async { Ok(detect_local_runtimes().await) })
    }

    fn execute(&self, ctx: ExecutionContext, events: mpsc::Sender<AdapterEvent>) -> BoxFuture<'_, LokiroResult<ExecutionOutcome>> {
        Box::pin(async move {
            let sink = EventSink::new(&events, &ctx.step_id);
            sink.started(AgentProvider::Codex, AgentTransport::CodexAppServer).await;
            match self.execute_with_config_fallback(&ctx, sink).await {
                Ok(outcome) => Ok(outcome),
                Err(first_err) if ctx.session_continuation.is_some() => {
                    sink.progress(None, format!("codex app-server session continuation failed ({first_err}); falling back to thread/start")).await;
                    self.execute_with_config_fallback(&build_fallback_ctx(&ctx), sink).await
                }
                Err(err) => Err(err),
            }
        })
    }

    fn cancel(&self, step_id: &str) -> BoxFuture<'_, LokiroResult<()>> {
        self.cancellations.cancel_future(step_id)
    }
}

async fn resolve_approval(ctx: &ExecutionContext, req: RuntimeApprovalRequest) -> LokiroResult<ApprovalDecision> {
    if let Some(handler) = &ctx.approval_handler {
        return handler(req).await;
    }
    Ok(match ctx.task.approval_policy {
        ApprovalPolicy::None => ApprovalDecision::Accept,
        _ => ApprovalDecision::Decline,
    })
}

async fn write_jsonrpc_line(stdin: &mut ChildStdin, value: &Value) -> LokiroResult<()> {
    let mut bytes = serde_json::to_vec(value)
        .map_err(|err| LokiroError::Runtime(format!("failed to serialize JSON-RPC: {err}")))?;
    bytes.push(b'\n');
    stdin.write_all(&bytes).await.map_err(|err| LokiroError::Runtime(format!("failed writing to app-server stdin: {err}")))?;
    stdin.flush().await.map_err(|err| LokiroError::Runtime(format!("failed flushing app-server stdin: {err}")))
}

async fn wait_for_response(
    lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    expected_id: &Value,
) -> LokiroResult<Value> {
    while let Some(line) = lines
        .next_line()
        .await
        .map_err(|err| LokiroError::Runtime(format!("error reading codex app-server handshake: {err}")))?
    {
        if line.trim().is_empty() {
            continue;
        }
        if let JsonRpcFrame::Response { id, result, error } = parse_jsonrpc_frame(&line)?
            && &id == expected_id
        {
            if let Some(err) = error {
                return Err(LokiroError::Runtime(format!("codex app-server error for id {id}: {err}")));
            }
            return Ok(result.unwrap_or(Value::Null));
        }
    }
    Err(LokiroError::Runtime(format!("codex app-server exited before responding to request id {expected_id}")))
}
