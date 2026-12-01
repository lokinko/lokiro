//! 100% ToS-compliant Antigravity IDE connector & optional `agy` CLI adapter.
//!
//! Generates standard `.agents/mcp_config.json` and `codex mcp add` wiring so users
//! connect their own authenticated Antigravity / Codex sessions via official MCP.
//! Never reads, extracts, or forwards OAuth tokens.

use std::collections::HashMap;
use std::fmt;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use chrono::Utc;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::{Mutex, mpsc, oneshot};

use lokiro_core::{
    AgentProvider, AgentTransport, LlmUsageStats, LokiroError, LokiroResult, ReasoningEffort,
    TaskNode, default_context_window, estimate_tokens, extract_usage_from_json,
};

use crate::adapter::{
    AdapterEvent, BoxFuture, ExecutionContext, ExecutionOutcome, RuntimeAdapter, RuntimeHealth,
    detect_local_runtimes, find_binary_in_path,
};

/// Generates compliant MCP configuration, CLI registration commands, and worker prompt instructions.
#[derive(Debug, Default, Clone, Copy)]
pub struct AntigravityConnector;

impl AntigravityConnector {
    /// Returns the local Streamable HTTP MCP endpoint URL for `port`.
    pub fn mcp_url(port: u16) -> String {
        format!("http://127.0.0.1:{port}/mcp")
    }

    /// Generates the compliant `.agents/mcp_config.json` JSON object:
    /// `{ "mcpServers": { "lokiro": { "serverUrl": "http://127.0.0.1:<port>/mcp" } } }`.
    pub fn render_mcp_config(port: u16) -> Value {
        json!({
            "mcpServers": {
                "lokiro": {
                    "serverUrl": Self::mcp_url(port)
                }
            }
        })
    }

    /// Safely merges the `lokiro` server entry into an existing `.agents/mcp_config.json` document,
    /// preserving any unrelated `mcpServers` entries or top-level keys.
    pub fn merge_mcp_config(existing_json: Option<&str>, port: u16) -> LokiroResult<Value> {
        let mut root = match existing_json {
            Some(raw) if !raw.trim().is_empty() => serde_json::from_str::<Value>(raw).map_err(|err| {
                LokiroError::Validation(format!(
                    "existing .agents/mcp_config.json is invalid JSON: {err}"
                ))
            })?,
            _ => Value::Object(Map::new()),
        };

        let root_obj = root.as_object_mut().ok_or_else(|| {
            LokiroError::Validation(
                ".agents/mcp_config.json root must be a JSON object".to_string(),
            )
        })?;

        let servers_val = root_obj
            .entry("mcpServers".to_string())
            .or_insert_with(|| Value::Object(Map::new()));

        let servers_obj = servers_val.as_object_mut().ok_or_else(|| {
            LokiroError::Validation("mcpServers field in mcp_config.json must be an object".into())
        })?;

        servers_obj.insert(
            "lokiro".to_string(),
            json!({
                "serverUrl": Self::mcp_url(port)
            }),
        );

        Ok(root)
    }

    /// Writes (or merges into) `<workspace_root>/.agents/mcp_config.json` and returns its path.
    pub async fn write_mcp_config(workspace_root: &Path, port: u16) -> LokiroResult<PathBuf> {
        let agents_dir = workspace_root.join(".agents");
        tokio::fs::create_dir_all(&agents_dir).await.map_err(|err| {
            LokiroError::Runtime(format!(
                "failed to create {}: {err}",
                agents_dir.display()
            ))
        })?;

        let config_path = agents_dir.join("mcp_config.json");
        let existing = match tokio::fs::read_to_string(&config_path).await {
            Ok(content) => Some(content),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => {
                return Err(LokiroError::Runtime(format!(
                    "failed to read {}: {err}",
                    config_path.display()
                )));
            }
        };

        let merged = Self::merge_mcp_config(existing.as_deref(), port)?;
        let pretty = serde_json::to_string_pretty(&merged).map_err(|err| {
            LokiroError::Internal(format!("failed to serialize mcp_config.json: {err}"))
        })?;

        tokio::fs::write(&config_path, format!("{pretty}\n"))
            .await
            .map_err(|err| {
                LokiroError::Runtime(format!(
                    "failed to write {}: {err}",
                    config_path.display()
                ))
            })?;

        Ok(config_path)
    }

    /// Returns the official Codex CLI MCP registration command for Lokiro.
    pub fn codex_mcp_add_command(port: u16) -> String {
        Self::codex_mcp_add_command_for(port, "lokiro", None)
    }

    /// Returns the Codex CLI MCP registration command with custom server alias / URL.
    pub fn codex_mcp_add_command_for(
        port: u16,
        server_name: &str,
        custom_url: Option<&str>,
    ) -> String {
        let alias = if server_name.trim().is_empty() {
            "lokiro"
        } else {
            server_name.trim()
        };
        let url = custom_url
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| Self::mcp_url(port));
        format!("codex mcp add {alias} --url {url}")
    }

    /// Generates an `.agents/mcp_config.json` document with optional server alias, custom URL,
    /// and metadata hints (model / reasoning effort) for Antigravity or generic MCP clients.
    pub fn render_mcp_config_with_options(
        port: u16,
        server_name: &str,
        custom_url: Option<&str>,
        _model: Option<&str>,
        _effort: Option<ReasoningEffort>,
    ) -> Value {
        let alias = if server_name.trim().is_empty() {
            "lokiro"
        } else {
            server_name.trim()
        };
        let url = custom_url
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| Self::mcp_url(port));

        json!({
            "mcpServers": {
                alias: {
                    "serverUrl": url
                }
            }
        })
    }

    /// Builds a Codex CLI launch command applying optional model & reasoning effort overrides.
    pub fn codex_launch_command(
        model: Option<&str>,
        effort: Option<ReasoningEffort>,
        prompt: Option<&str>,
    ) -> String {
        let mut parts = vec!["codex".to_string()];
        if let Some(m) = model.map(str::trim).filter(|m| !m.is_empty()) {
            parts.push("-m".to_string());
            parts.push(m.to_string());
        }
        if let Some(eff) = effort {
            parts.push("-c".to_string());
            parts.push(format!("'model_reasoning_effort=\"{}\"'", eff.as_str()));
        }
        if let Some(p) = prompt.map(str::trim).filter(|p| !p.is_empty()) {
            parts.push(format!("\"{}\"", p.replace('"', "\\\"")));
        }
        parts.join(" ")
    }

    /// Renders a ready-to-paste `agent_register` bootstrap instruction for any MCP client
    /// carrying the selected provider, transport, model, reasoning effort, and role tags.
    #[allow(clippy::too_many_arguments)]
    pub fn render_agent_bootstrap_prompt(
        workspace_id: &str,
        agent_name: &str,
        provider: AgentProvider,
        transport: AgentTransport,
        model: Option<&str>,
        effort: Option<ReasoningEffort>,
        roles: &[String],
        mcp_url: &str,
    ) -> String {
        let model_line = model
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(|m| format!("- Model: `{m}`\n"))
            .unwrap_or_default();
        let effort_line = effort
            .map(|e| format!("- Reasoning Effort: `{}`\n", e.as_str()))
            .unwrap_or_default();
        let roles_json = serde_json::to_string(roles).unwrap_or_else(|_| "[]".to_string());
        let mut metadata = Map::new();
        if let Some(m) = model.map(str::trim).filter(|m| !m.is_empty()) {
            metadata.insert("model".to_string(), json!(m));
        }
        if let Some(e) = effort {
            metadata.insert("effort".to_string(), json!(e.as_str()));
        }
        let metadata_json =
            serde_json::to_string(&Value::Object(metadata)).unwrap_or_else(|_| "{}".to_string());

        format!(
            "Connect to Lokiro MCP at `{mcp_url}` (workspace `{workspace_id}`):\n\
             {model_line}{effort_line}\
             1. Call `agent_register` with:\n\
                workspace_id=\"{workspace_id}\", name=\"{agent_name}\", provider=\"{}\", transport=\"{}\", capabilities={roles_json}, metadata={metadata_json}\n\
             2. Call `task_list_ready` / `task_claim_next` and `context_get_packet` to pick up ready nodes.\n\
             3. Coordinate via `peer_discover` & `discussion_post`, then finish with `task_submit_handoff`.",
            provider.as_str(),
            transport.as_str(),
        )
    }

    /// Renders Antigravity worker prompt instructions bound to the workspace and task contract.
    pub fn render_worker_instructions(workspace_id: &str, task: &TaskNode, port: u16) -> String {
        let write_scope = if task.write_scope.is_empty() {
            "(none declared)".to_string()
        } else {
            task.write_scope.join(", ")
        };

        format!(
            "You are collaborating inside Lokiro Workspace `{workspace_id}` via the `lokiro` MCP server ({mcp_url}).\n\
             \n\
             Assigned Task:\n\
             - Task ID: `{task_id}`\n\
             - Title: {title}\n\
             - Isolation Mode: {isolation:?}\n\
             - Declared Write Scope: {write_scope}\n\
             \n\
             Required MCP Protocol Workflow:\n\
             1. Call `agent_register` (provider: `antigravity`, transport: `mcp_streamable_http`) if not yet registered.\n\
             2. Call `context_get_packet` for `task_id = \"{task_id}\"` to load pinned Master Context docs and upstream handoffs.\n\
             3. Call `task_claim` for `task_id = \"{task_id}\"` and acquire any needed file leases via `lease_acquire`.\n\
             4. Use `peer_discover` and `discussion_post` / `discussion_read` strictly within your compiled visibility scope.\n\
             5. Never edit files outside your declared write scope; propose Master Context changes only via `context_propose_patch`.\n\
             6. Report progress via `task_report_progress` and finish by calling `task_submit_handoff`.\n\
             \n\
             Task Description:\n\
             {description}",
            mcp_url = Self::mcp_url(port),
            task_id = task.id,
            title = task.title,
            isolation = task.isolation_mode,
            description = task.description,
        )
    }
}

/// Optional Antigravity CLI adapter (`agy -p <prompt> --output-format stream-json`).
#[derive(Debug, Clone)]
pub struct AntigravityCliAdapter {
    agy_bin: String,
    cancellations: Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>,
}

impl Default for AntigravityCliAdapter {
    fn default() -> Self {
        Self::new("agy")
    }
}

impl AntigravityCliAdapter {
    pub fn new(agy_bin: impl Into<String>) -> Self {
        Self {
            agy_bin: agy_bin.into(),
            cancellations: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Returns `true` if the `agy` binary is discoverable on `PATH`.
    pub fn is_available(&self) -> bool {
        if self.agy_bin.contains('/') || self.agy_bin.contains('\\') {
            Path::new(&self.agy_bin).is_file()
        } else {
            find_binary_in_path(&self.agy_bin).is_some()
        }
    }

    /// Builds arguments for `agy -p <prompt> --output-format stream-json`.
    pub fn build_args(ctx: &ExecutionContext) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(model) = ctx.model.as_deref().filter(|m| !m.trim().is_empty()) {
            args.push("--model".to_string());
            args.push(model.to_string());
        }
        let effective_prompt = match ctx
            .system_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(sys) if !ctx.prompt.starts_with(sys) => format!("{sys}\n\n{}", ctx.prompt),
            _ => ctx.prompt.clone(),
        };
        args.push("-p".to_string());
        args.push(effective_prompt);
        args.push("--output-format".to_string());
        args.push("stream-json".to_string());
        args
    }

    /// Parses one NDJSON line emitted by `agy -p ... --output-format stream-json`.
    pub fn parse_ndjson_line(step_id: &str, line: &str) -> Option<AdapterEvent> {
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

        let kind = val
            .get("type")
            .or_else(|| val.get("event"))
            .and_then(Value::as_str)
            .unwrap_or("");

        match kind {
            "assistant" | "message" | "delta" | "text" | "content_block_delta" => {
                let text = extract_agy_text(&val);
                Some(AdapterEvent::OutputDelta {
                    step_id: step_id.to_string(),
                    stream: "assistant".to_string(),
                    text,
                })
            }
            "tool_use" | "tool_call" => {
                let tool_name = val
                    .get("name")
                    .or_else(|| val.get("tool"))
                    .and_then(Value::as_str)
                    .unwrap_or("agy_tool")
                    .to_string();
                let arguments = val
                    .get("input")
                    .or_else(|| val.get("arguments"))
                    .cloned()
                    .unwrap_or(Value::Null);
                Some(AdapterEvent::ToolCall {
                    step_id: step_id.to_string(),
                    tool_name,
                    arguments,
                })
            }
            "result" | "done" | "completed" => Some(AdapterEvent::Completed {
                step_id: step_id.to_string(),
                summary: extract_agy_text(&val),
                raw_output: Some(val),
            }),
            "error" => {
                let msg = val
                    .get("error")
                    .and_then(|e| e.get("message").and_then(Value::as_str).or_else(|| e.as_str()))
                    .or_else(|| val.get("message").and_then(Value::as_str))
                    .unwrap_or("agy CLI execution failed")
                    .to_string();
                Some(AdapterEvent::Failed {
                    step_id: step_id.to_string(),
                    error: msg,
                })
            }
            _ => {
                let text = extract_agy_text(&val);
                if !text.is_empty() {
                    Some(AdapterEvent::OutputDelta {
                        step_id: step_id.to_string(),
                        stream: "assistant".to_string(),
                        text,
                    })
                } else {
                    Some(AdapterEvent::Progress {
                        step_id: step_id.to_string(),
                        percent: None,
                        message: if kind.is_empty() {
                            trimmed.to_string()
                        } else {
                            kind.to_string()
                        },
                    })
                }
            }
        }
    }
}

impl RuntimeAdapter for AntigravityCliAdapter {
    fn name(&self) -> &'static str {
        "antigravity-cli"
    }

    fn provider(&self) -> AgentProvider {
        AgentProvider::Antigravity
    }

    fn transport(&self) -> AgentTransport {
        AgentTransport::AntigravityCli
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
            if !self.is_available() {
                return Err(LokiroError::Runtime(format!(
                    "'{}' CLI not found on PATH; use AntigravityConnector (.agents/mcp_config.json) instead",
                    self.agy_bin
                )));
            }

            let step_id = ctx.step_id.clone();
            let args = Self::build_args(&ctx);
            let started_at = Instant::now();

            let _ = events
                .send(AdapterEvent::Started {
                    step_id: step_id.clone(),
                    provider: AgentProvider::Antigravity,
                    transport: AgentTransport::AntigravityCli,
                })
                .await;

            let mut child = Command::new(&self.agy_bin)
                .args(&args)
                .current_dir(&ctx.working_dir)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|err| {
                    LokiroError::Runtime(format!("failed to spawn '{}': {err}", self.agy_bin))
                })?;

            let (cancel_tx, mut cancel_rx) = oneshot::channel();
            self.cancellations
                .lock()
                .await
                .insert(step_id.clone(), cancel_tx);

            let stdout = child.stdout.take().ok_or_else(|| {
                LokiroError::Runtime("agy CLI stdout pipe unavailable".to_string())
            })?;
            let stderr = child.stderr.take();
            let stderr_task = stderr.map(|pipe| {
                tokio::spawn(async move {
                    let mut lines = BufReader::new(pipe).lines();
                    let mut buf = Vec::new();
                    while let Ok(Some(line)) = lines.next_line().await {
                        buf.push(line);
                    }
                    buf.join("\n")
                })
            });

            let mut lines = BufReader::new(stdout).lines();
            let mut full_output = String::new();
            let mut final_raw: Option<Value> = None;
            let mut failure: Option<String> = None;
            let mut first_delta_at: Option<Instant> = None;
            let mut tool_calls_count: u64 = 0;

            loop {
                tokio::select! {
                    _ = &mut cancel_rx => {
                        let _ = child.kill().await;
                        self.cancellations.lock().await.remove(&step_id);
                        return Err(LokiroError::Runtime(format!("step {step_id} cancelled")));
                    }
                    next = lines.next_line() => {
                        match next {
                            Ok(Some(line)) => {
                                if let Some(evt) = Self::parse_ndjson_line(&step_id, &line) {
                                    match &evt {
                                        AdapterEvent::OutputDelta { text, .. } => {
                                            if first_delta_at.is_none() && !text.is_empty() {
                                                first_delta_at = Some(Instant::now());
                                            }
                                            full_output.push_str(text);
                                        }
                                        AdapterEvent::ToolCall { .. } => {
                                            tool_calls_count += 1;
                                        }
                                        AdapterEvent::Completed { summary, raw_output, .. } => {
                                            if full_output.is_empty() && !summary.is_empty() {
                                                full_output = summary.clone();
                                            }
                                            final_raw = raw_output.clone();
                                        }
                                        AdapterEvent::Failed { error, .. } => {
                                            failure = Some(error.clone());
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
                                    "error reading agy stdout: {err}"
                                )));
                            }
                        }
                    }
                }
            }

            let status = child.wait().await.map_err(|err| {
                LokiroError::Runtime(format!("failed waiting for agy CLI: {err}"))
            })?;
            self.cancellations.lock().await.remove(&step_id);

            let stderr_text = match stderr_task {
                Some(h) => h.await.unwrap_or_default(),
                None => String::new(),
            };

            if let Some(err) = failure {
                return Err(LokiroError::Runtime(err));
            }
            if !status.success() {
                let msg = format!(
                    "agy exited with status {:?}: {}",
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

            let summary = if full_output.trim().is_empty() {
                format!("agy completed task {}", ctx.task.id)
            } else {
                full_output
            };

            let finished_at = Instant::now();
            let duration_ms = finished_at.duration_since(started_at).as_millis() as u64;
            let ttft_ms = first_delta_at.map(|t| t.duration_since(started_at).as_millis() as u64);
            let streaming_ms =
                first_delta_at.map(|t| finished_at.duration_since(t).as_millis() as u64);
            let model_name = ctx
                .model
                .clone()
                .filter(|m| !m.trim().is_empty())
                .unwrap_or_else(|| "antigravity-cli".to_string());

            let mut usage = final_raw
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
                    raw_output: final_raw.clone(),
                })
                .await;

            Ok(ExecutionOutcome {
                step_id,
                summary,
                changed_files: Vec::new(),
                raw_output: final_raw,
                usage: Some(usage),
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

fn extract_agy_text(val: &Value) -> String {
    if let Some(s) = val
        .get("text")
        .or_else(|| val.get("result"))
        .or_else(|| val.get("delta").and_then(|d| d.get("text")))
        .or_else(|| val.get("message").and_then(|m| m.get("text")))
        .and_then(Value::as_str)
    {
        return s.to_string();
    }

    if let Some(content) = val
        .get("message")
        .and_then(|m| m.get("content"))
        .or_else(|| val.get("content"))
        .and_then(Value::as_array)
    {
        let joined: String = content
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("");
        if !joined.is_empty() {
            return joined;
        }
    }

    String::new()
}

/// Default Antigravity model when no explicit model override is specified.
///
/// Uses Antigravity's concrete `Orchestrator (Neon)` model (`gemini-pro-orchestrator-neon`,
/// `MODEL_PLACEHOLDER_M537`) instead of the abstract `"pro"` tier alias, because Antigravity's
/// server-managed `"pro"` tier routes to `gemini-4-hydrogen-tiered-xhigh` rather than
/// Orchestrator / Gemini 4 Neon High.
pub const DEFAULT_ANTIGRAVITY_MODEL: &str = "gemini-pro-orchestrator-neon";

/// Primary concrete fallback model for Pro-tier Antigravity requests if
/// `gemini-pro-orchestrator-neon` (or another Pro concrete model) is rejected by the server.
pub const FALLBACK_ANTIGRAVITY_NEON_MODEL: &str = "gemini-4-neon-high";

/// Default Antigravity reasoning effort.
pub const DEFAULT_ANTIGRAVITY_EFFORT: ReasoningEffort = ReasoningEffort::High;

/// Supported `ReasoningEffort` levels for Antigravity runtime presets (including `Minimal`).
pub const ANTIGRAVITY_SUPPORTED_EFFORTS: &[ReasoningEffort] = &[
    ReasoningEffort::Minimal,
    ReasoningEffort::Low,
    ReasoningEffort::Medium,
    ReasoningEffort::High,
    ReasoningEffort::XHigh,
    ReasoningEffort::Max,
];

/// Abstract `product.v1.ConversationService` model tier supported by Antigravity.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AntigravityModelTier {
    Pro,
    Flash,
    FlashLite,
}

impl AntigravityModelTier {
    /// Returns the canonical `ConversationService` abstract tier identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pro => "pro",
            Self::Flash => "flash",
            Self::FlashLite => "flash_lite",
        }
    }

    /// Returns the default `ReasoningEffort` associated with this abstract tier.
    pub const fn default_effort(self) -> ReasoningEffort {
        match self {
            Self::Pro => ReasoningEffort::High,
            Self::Flash => ReasoningEffort::Medium,
            Self::FlashLite => ReasoningEffort::Minimal,
        }
    }

    /// Maps an optional `ReasoningEffort` to its aligned `ConversationService` abstract tier.
    pub const fn from_effort(effort: Option<ReasoningEffort>) -> Self {
        match effort {
            Some(ReasoningEffort::Minimal) => Self::FlashLite,
            Some(ReasoningEffort::Low | ReasoningEffort::Medium) => Self::Flash,
            Some(ReasoningEffort::High | ReasoningEffort::XHigh | ReasoningEffort::Max) | None => {
                Self::Pro
            }
        }
    }
}

impl fmt::Display for AntigravityModelTier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AntigravityModelTier {
    type Err = LokiroError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let lower_owned = s.trim().to_ascii_lowercase();
        let lower = strip_antigravity_namespace(&lower_owned);
        match lower {
            "pro" => Ok(Self::Pro),
            "flash" => Ok(Self::Flash),
            "flash_lite" | "flash-lite" | "flashlite" | "flash lite" => Ok(Self::FlashLite),
            _ => Err(LokiroError::Validation(format!(
                "unknown Antigravity ConversationService tier: {s}"
            ))),
        }
    }
}

/// Unified Antigravity model preset entry connecting concrete model IDs, aliases,
/// `ConversationService` abstract tiers, and default `ReasoningEffort`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AntigravityModelPreset {
    pub id: &'static str,
    pub display_name: &'static str,
    pub tier: AntigravityModelTier,
    pub default_effort: ReasoningEffort,
    pub is_abstract_tier: bool,
    /// If `true`, `CreateConversation` normalizes this preset/alias to `tier.as_str()`
    /// (e.g. `gemini-2.5-flash` -> `flash`, `gemini-2.5-pro` -> `pro`).
    /// Concrete Antigravity IDE model IDs (`gemini-4-neon-high`, `claude-sonnet-4`, etc.)
    /// keep `false` so they are sent directly first and fall back to `tier` only if rejected.
    pub map_to_tier_on_create: bool,
    /// `true` when this model/tier performs server-side dynamic model switching across turns
    /// (e.g. `gemini-pro-orchestrator-neon` or abstract `pro`/`flash` tiers), which can trigger
    /// mid-session KV-cache invalidation.
    pub dynamic_model_routing: bool,
    /// Single-model concrete target ID used when cache-stable model locking is enabled.
    pub cache_stable_model_id: Option<&'static str>,
    pub aliases: &'static [&'static str],
}

/// Unified catalog of Antigravity model presets, concrete IDs, abstract tiers, and effort mappings.
///
/// Ordered with concrete flagship Antigravity IDE models first (`gemini-pro-orchestrator-neon`,
/// `gemini-4-neon-high`, etc.) so task execution directly targets the intended model rather than
/// server-managed tier aliases (`pro` -> `gemini-4-hydrogen-tiered-xhigh`,
/// `flash` -> `gemini-4-hydrogen-tiered-high`, `flash_lite` -> `gemini-3.5-flash-lite`).
pub const ANTIGRAVITY_MODEL_PRESETS: &[AntigravityModelPreset] = &[
    AntigravityModelPreset {
        id: "gemini-pro-orchestrator-neon",
        display_name: "Orchestrator (Neon) — Gemini 4 Neon High",
        tier: AntigravityModelTier::Pro,
        default_effort: ReasoningEffort::High,
        is_abstract_tier: false,
        map_to_tier_on_create: false,
        dynamic_model_routing: true,
        cache_stable_model_id: Some("gemini-4-neon-high"),
        aliases: &[
            "orchestrator-neon",
            "orchestrator_neon",
            "orchestrator (neon)",
            "orchestrator gemini 4 neon high",
            "orchestrator gemini 4 neon (high)",
            "orchestrator-gemini-4-neon-high",
            "gemini-4-neon-orchestrator",
            "model_placeholder_m537",
            "antigravity/gemini-pro-orchestrator-neon",
            "models/gemini-pro-orchestrator-neon",
        ],
    },
    AntigravityModelPreset {
        id: "gemini-4-neon-high",
        display_name: "Gemini 4 Neon (High)",
        tier: AntigravityModelTier::Pro,
        default_effort: ReasoningEffort::High,
        is_abstract_tier: false,
        map_to_tier_on_create: false,
        dynamic_model_routing: false,
        cache_stable_model_id: Some("gemini-4-neon-high"),
        aliases: &[
            "gemini 4 neon high",
            "gemini 4 neon (high)",
            "model_placeholder_m532",
            "antigravity/gemini-4-neon-high",
            "models/gemini-4-neon-high",
        ],
    },
    AntigravityModelPreset {
        id: "gemini-4-neon-xhigh",
        display_name: "Gemini 4 Neon (XHigh)",
        tier: AntigravityModelTier::Pro,
        default_effort: ReasoningEffort::XHigh,
        is_abstract_tier: false,
        map_to_tier_on_create: false,
        dynamic_model_routing: false,
        cache_stable_model_id: Some("gemini-4-neon-xhigh"),
        aliases: &[
            "antigravity/gemini-4-neon-xhigh",
            "models/gemini-4-neon-xhigh",
        ],
    },
    AntigravityModelPreset {
        id: "gemini-4-neon-medium",
        display_name: "Gemini 4 Neon (Medium)",
        tier: AntigravityModelTier::Pro,
        default_effort: ReasoningEffort::Medium,
        is_abstract_tier: false,
        map_to_tier_on_create: false,
        dynamic_model_routing: false,
        cache_stable_model_id: Some("gemini-4-neon-medium"),
        aliases: &[
            "antigravity/gemini-4-neon-medium",
            "models/gemini-4-neon-medium",
        ],
    },
    AntigravityModelPreset {
        id: "gemini-pro-orchestrator",
        display_name: "Orchestrator (Carbon)",
        tier: AntigravityModelTier::Pro,
        default_effort: ReasoningEffort::High,
        is_abstract_tier: false,
        map_to_tier_on_create: false,
        dynamic_model_routing: true,
        cache_stable_model_id: Some("gemini-4-carbon-high"),
        aliases: &[
            "orchestrator-carbon",
            "orchestrator (carbon)",
            "antigravity/gemini-pro-orchestrator",
            "models/gemini-pro-orchestrator",
        ],
    },
    AntigravityModelPreset {
        id: "gemini-pro-orchestrator-argon",
        display_name: "Orchestrator (Argon)",
        tier: AntigravityModelTier::Pro,
        default_effort: ReasoningEffort::High,
        is_abstract_tier: false,
        map_to_tier_on_create: false,
        dynamic_model_routing: true,
        cache_stable_model_id: Some("gemini-4-argon-high"),
        aliases: &[
            "orchestrator-argon",
            "orchestrator (argon)",
            "antigravity/gemini-pro-orchestrator-argon",
            "models/gemini-pro-orchestrator-argon",
        ],
    },
    AntigravityModelPreset {
        id: "gemini-4-hydrogen-high",
        display_name: "Gemini 4 Hydrogen (High)",
        tier: AntigravityModelTier::Pro,
        default_effort: ReasoningEffort::High,
        is_abstract_tier: false,
        map_to_tier_on_create: false,
        dynamic_model_routing: false,
        cache_stable_model_id: Some("gemini-4-hydrogen-high"),
        aliases: &[
            "antigravity/gemini-4-hydrogen-high",
            "models/gemini-4-hydrogen-high",
        ],
    },
    AntigravityModelPreset {
        id: "gemini-4-hydrogen-xhigh",
        display_name: "Gemini 4 Hydrogen (XHigh)",
        tier: AntigravityModelTier::Pro,
        default_effort: ReasoningEffort::XHigh,
        is_abstract_tier: false,
        map_to_tier_on_create: false,
        dynamic_model_routing: false,
        cache_stable_model_id: Some("gemini-4-hydrogen-xhigh"),
        aliases: &[
            "antigravity/gemini-4-hydrogen-xhigh",
            "models/gemini-4-hydrogen-xhigh",
        ],
    },
    AntigravityModelPreset {
        id: "gemini-4-carbon-high",
        display_name: "Gemini 4 Carbon (High)",
        tier: AntigravityModelTier::Pro,
        default_effort: ReasoningEffort::High,
        is_abstract_tier: false,
        map_to_tier_on_create: false,
        dynamic_model_routing: false,
        cache_stable_model_id: Some("gemini-4-carbon-high"),
        aliases: &[
            "antigravity/gemini-4-carbon-high",
            "models/gemini-4-carbon-high",
        ],
    },
    AntigravityModelPreset {
        id: "gemini-3.8-flash-high",
        display_name: "Gemini 3.8 Flash (High)",
        tier: AntigravityModelTier::Flash,
        default_effort: ReasoningEffort::High,
        is_abstract_tier: false,
        map_to_tier_on_create: false,
        dynamic_model_routing: false,
        cache_stable_model_id: Some("gemini-3.8-flash-high"),
        aliases: &[
            "antigravity/gemini-3.8-flash-high",
            "models/gemini-3.8-flash-high",
        ],
    },
    AntigravityModelPreset {
        id: "claude-opus-5-5-high",
        display_name: "Claude Opus 5.5 (High)",
        tier: AntigravityModelTier::Pro,
        default_effort: ReasoningEffort::High,
        is_abstract_tier: false,
        map_to_tier_on_create: false,
        dynamic_model_routing: false,
        cache_stable_model_id: Some("claude-opus-5-5-high"),
        aliases: &["antigravity/claude-opus-5-5-high"],
    },
    AntigravityModelPreset {
        id: "claude-sonnet-5-5-high",
        display_name: "Claude Sonnet 5.5 (High)",
        tier: AntigravityModelTier::Pro,
        default_effort: ReasoningEffort::High,
        is_abstract_tier: false,
        map_to_tier_on_create: false,
        dynamic_model_routing: false,
        cache_stable_model_id: Some("claude-sonnet-5-5-high"),
        aliases: &["antigravity/claude-sonnet-5-5-high"],
    },
    AntigravityModelPreset {
        id: "pro",
        display_name: "Antigravity Pro Tier (Hydrogen XHigh)",
        tier: AntigravityModelTier::Pro,
        default_effort: ReasoningEffort::High,
        is_abstract_tier: true,
        map_to_tier_on_create: true,
        dynamic_model_routing: true,
        cache_stable_model_id: Some("gemini-4-neon-high"),
        aliases: &["antigravity/pro", "antigravity:pro"],
    },
    AntigravityModelPreset {
        id: "flash",
        display_name: "Antigravity Flash Tier (Hydrogen High)",
        tier: AntigravityModelTier::Flash,
        default_effort: ReasoningEffort::Medium,
        is_abstract_tier: true,
        map_to_tier_on_create: true,
        dynamic_model_routing: true,
        cache_stable_model_id: Some("gemini-3.8-flash-high"),
        aliases: &["antigravity/flash", "antigravity:flash"],
    },
    AntigravityModelPreset {
        id: "flash_lite",
        display_name: "Antigravity Flash Lite Tier (Gemini 3.5 Flash Lite)",
        tier: AntigravityModelTier::FlashLite,
        default_effort: ReasoningEffort::Minimal,
        is_abstract_tier: true,
        map_to_tier_on_create: true,
        dynamic_model_routing: false,
        cache_stable_model_id: Some("flash_lite"),
        aliases: &[
            "flash-lite",
            "flashlite",
            "flash lite",
            "gemini-3.5-flash-lite",
            "antigravity/flash_lite",
            "antigravity/flash-lite",
            "antigravity:flash_lite",
            "antigravity:flash-lite",
        ],
    },
];

/// Resolution result for mapping an arbitrary model/effort pair onto Antigravity `ConversationService`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityModelResolution {
    pub configured_model: Option<String>,
    pub request_model: String,
    pub fallback_tier: AntigravityModelTier,
    pub effective_effort: ReasoningEffort,
    pub preset: Option<&'static AntigravityModelPreset>,
}

/// Returns the full unified Antigravity model preset catalog.
pub const fn antigravity_model_presets() -> &'static [AntigravityModelPreset] {
    ANTIGRAVITY_MODEL_PRESETS
}

/// Returns the ordered preset model IDs suitable for UI and connector preset selectors.
pub fn antigravity_preset_model_ids() -> Vec<&'static str> {
    ANTIGRAVITY_MODEL_PRESETS.iter().map(|p| p.id).collect()
}

/// Maps an optional `ReasoningEffort` to its corresponding Antigravity abstract tier.
pub const fn antigravity_tier_for_effort(effort: Option<ReasoningEffort>) -> AntigravityModelTier {
    AntigravityModelTier::from_effort(effort)
}

/// Looks up a catalog entry by canonical preset ID or alias (case-insensitive).
pub fn find_antigravity_model_preset(model: &str) -> Option<&'static AntigravityModelPreset> {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let stripped = strip_antigravity_namespace(&lower);

    ANTIGRAVITY_MODEL_PRESETS.iter().find(|preset| {
        preset.id == lower
            || preset.id == stripped
            || preset
                .aliases
                .iter()
                .any(|alias| *alias == lower || *alias == stripped)
    })
}

/// Returns the default `ReasoningEffort` for a model ID/alias, falling back to `High`.
pub fn antigravity_default_effort_for_model(model: Option<&str>) -> ReasoningEffort {
    if let Some(raw) = model.map(str::trim).filter(|m| !m.is_empty()) {
        if let Some(preset) = find_antigravity_model_preset(raw) {
            return preset.default_effort;
        }
        let lower = raw.to_ascii_lowercase();
        if let Some(effort) = infer_effort_from_model_suffix(&lower) {
            return effort;
        }
        if let Some(tier) = infer_antigravity_tier_hint(&lower) {
            return tier.default_effort();
        }
    }
    DEFAULT_ANTIGRAVITY_EFFORT
}

fn strip_antigravity_namespace(lower: &str) -> &str {
    for prefix in ["antigravity/", "antigravity:", "models/"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            return rest;
        }
    }
    lower
}

fn strip_antigravity_namespace_preserving_case(raw: &str) -> &str {
    let lower = raw.to_ascii_lowercase();
    for prefix in ["antigravity/", "antigravity:", "models/"] {
        if lower.starts_with(prefix) {
            return &raw[prefix.len()..];
        }
    }
    raw
}

fn infer_effort_from_model_suffix(lower: &str) -> Option<ReasoningEffort> {
    let stripped = strip_antigravity_namespace(lower);
    if has_model_segment(stripped, "xhigh") {
        Some(ReasoningEffort::XHigh)
    } else if has_model_segment(stripped, "max") {
        Some(ReasoningEffort::Max)
    } else if has_model_segment(stripped, "high") {
        Some(ReasoningEffort::High)
    } else if has_model_segment(stripped, "medium") {
        Some(ReasoningEffort::Medium)
    } else if has_model_segment(stripped, "low") {
        Some(ReasoningEffort::Low)
    } else if has_model_segment(stripped, "minimal") {
        Some(ReasoningEffort::Minimal)
    } else {
        None
    }
}

fn has_model_segment(lower: &str, token: &str) -> bool {
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|seg| seg == token)
}

fn is_flash_lite_alias(lower: &str) -> bool {
    lower.contains("flash-lite")
        || lower.contains("flash_lite")
        || lower.contains("flashlite")
        || (has_model_segment(lower, "flash") && has_model_segment(lower, "lite"))
}

fn is_legacy_gemini_flash_alias(stripped: &str) -> bool {
    matches!(
        stripped,
        "gemini-2.5-flash"
            | "gemini-2.5-flash-thinking"
            | "gemini-2.0-flash"
            | "gemini-1.5-flash"
            | "gemini-flash"
    )
}

fn is_legacy_gemini_pro_alias(stripped: &str) -> bool {
    matches!(
        stripped,
        "gemini-2.5-pro" | "gemini-1.5-pro" | "gemini-pro"
    ) || (stripped.starts_with("gemini-")
        && has_model_segment(stripped, "pro")
        && !has_model_segment(stripped, "orchestrator"))
}

fn infer_antigravity_tier_hint(lower: &str) -> Option<AntigravityModelTier> {
    let stripped = strip_antigravity_namespace(lower);
    if is_flash_lite_alias(stripped) {
        return Some(AntigravityModelTier::FlashLite);
    }
    if has_model_segment(stripped, "orchestrator")
        || has_model_segment(stripped, "neon")
        || has_model_segment(stripped, "hydrogen")
        || has_model_segment(stripped, "carbon")
        || has_model_segment(stripped, "argon")
        || has_model_segment(stripped, "sonnet")
        || has_model_segment(stripped, "opus")
    {
        return Some(AntigravityModelTier::Pro);
    }
    if stripped.contains("flash") || has_model_segment(stripped, "haiku") {
        return Some(AntigravityModelTier::Flash);
    }
    if has_model_segment(stripped, "minimal") {
        return Some(AntigravityModelTier::FlashLite);
    }
    if has_model_segment(stripped, "low") || has_model_segment(stripped, "medium") {
        return Some(AntigravityModelTier::Flash);
    }
    if has_model_segment(stripped, "pro")
        || has_model_segment(stripped, "high")
        || has_model_segment(stripped, "xhigh")
    {
        return Some(AntigravityModelTier::Pro);
    }
    None
}

/// Official Antigravity local `ConversationService` Connect HTTP+JSON adapter.
///
/// Reads ONLY the official environment variables injected by an active Antigravity session
/// (`ANTIGRAVITY_LS_ADDRESS`, `ANTIGRAVITY_CSRF_TOKEN`, and optional `ANTIGRAVITY_PROJECT_ID`).
/// Never scans undocumented ports or extracts/forwards OAuth credentials.
#[derive(Debug, Clone)]
pub struct AntigravityConversationAdapter {
    base_url: String,
    csrf_token: String,
    project_id: Option<String>,
    poll_interval: Duration,
    waiting_state_max_polls: u32,
    brain_dir: Option<PathBuf>,
    prefer_cache_stable_model: bool,
    client: reqwest::Client,
    cancellations: Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>,
}

impl AntigravityConversationAdapter {
    /// Constructs an adapter from the official Antigravity environment variables if present.
    pub fn from_env() -> Option<Self> {
        let addr = std::env::var("ANTIGRAVITY_LS_ADDRESS").ok()?;
        let addr_trimmed = addr.trim();
        let token = std::env::var("ANTIGRAVITY_CSRF_TOKEN").ok()?;
        let token_trimmed = token.trim();
        if addr_trimmed.is_empty() || token_trimmed.is_empty() {
            return None;
        }
        let base_url = if addr_trimmed.starts_with("http://") || addr_trimmed.starts_with("https://")
        {
            addr_trimmed.trim_end_matches('/').to_string()
        } else {
            format!("http://{}", addr_trimmed.trim_end_matches('/'))
        };
        let project_id = std::env::var("ANTIGRAVITY_PROJECT_ID")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        Some(Self {
            base_url,
            csrf_token: token_trimmed.to_string(),
            project_id,
            poll_interval: Duration::from_secs(2),
            waiting_state_max_polls: DEFAULT_WAITING_STATE_MAX_POLLS,
            brain_dir: None,
            prefer_cache_stable_model: false,
            client: crate::local_http_client(),
            cancellations: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    /// Constructs an adapter pointing at an explicit Connect HTTP+JSON endpoint (used in tests).
    pub fn with_endpoint(
        base_url: impl Into<String>,
        csrf_token: impl Into<String>,
        project_id: Option<String>,
    ) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            csrf_token: csrf_token.into(),
            project_id,
            poll_interval: Duration::from_secs(2),
            waiting_state_max_polls: DEFAULT_WAITING_STATE_MAX_POLLS,
            brain_dir: None,
            prefer_cache_stable_model: false,
            client: crate::local_http_client(),
            cancellations: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Overrides the `GetConversation` polling interval (useful in fast automated tests).
    pub fn with_poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval.max(Duration::from_millis(10));
        self
    }

    /// Overrides the maximum number of consecutive waiting/paused polls
    /// (e.g. `RUN_STATE_WAITING_FOR_USER`) before failing fast so automated steps never stall.
    pub fn with_waiting_state_max_polls(mut self, max_polls: u32) -> Self {
        self.waiting_state_max_polls = max_polls.max(1);
        self
    }

    /// Overrides the local Antigravity `brain` root directory used for `transcript.jsonl` lookup
    /// (useful in isolated automated tests without mutating global environment variables).
    pub fn with_brain_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.brain_dir = Some(dir.into());
        self
    }

    /// Enables or disables single-model locking to avoid mid-session KV-cache invalidation
    /// from server-side dynamic orchestrator model switching.
    pub fn with_prefer_cache_stable_model(mut self, prefer: bool) -> Self {
        self.prefer_cache_stable_model = prefer;
        self
    }

    /// Returns whether cache-stable single-model locking is enabled on this adapter.
    pub fn prefers_cache_stable_model(&self) -> bool {
        self.prefer_cache_stable_model
    }

    /// Returns `true` when official Antigravity `ConversationService` env vars are available.
    pub fn is_available() -> bool {
        Self::from_env().is_some()
    }

    /// Resolves a model string and optional reasoning effort into the primary
    /// `ConversationService` request model, aligned fallback tier, and effective effort.
    pub fn resolve_model_with_effort(
        model: Option<&str>,
        effort: Option<ReasoningEffort>,
    ) -> AntigravityModelResolution {
        let configured_model = model
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(ToString::to_string);

        if let Some(raw) = configured_model.as_deref() {
            let lower = raw.to_ascii_lowercase();
            let stripped = strip_antigravity_namespace(&lower);

            if let Some(preset) = find_antigravity_model_preset(raw) {
                let request_model = if preset.map_to_tier_on_create {
                    preset.tier.as_str().to_string()
                } else {
                    preset.id.to_string()
                };
                return AntigravityModelResolution {
                    configured_model,
                    request_model,
                    fallback_tier: preset.tier,
                    effective_effort: effort.unwrap_or(preset.default_effort),
                    preset: Some(preset),
                };
            }

            if is_flash_lite_alias(stripped) {
                return AntigravityModelResolution {
                    configured_model,
                    request_model: AntigravityModelTier::FlashLite.as_str().to_string(),
                    fallback_tier: AntigravityModelTier::FlashLite,
                    effective_effort: effort.unwrap_or(ReasoningEffort::Minimal),
                    preset: find_antigravity_model_preset("flash_lite"),
                };
            }

            if is_legacy_gemini_flash_alias(stripped) {
                return AntigravityModelResolution {
                    configured_model,
                    request_model: AntigravityModelTier::Flash.as_str().to_string(),
                    fallback_tier: AntigravityModelTier::Flash,
                    effective_effort: effort.unwrap_or(ReasoningEffort::Medium),
                    preset: find_antigravity_model_preset("flash"),
                };
            }

            if is_legacy_gemini_pro_alias(stripped) {
                return AntigravityModelResolution {
                    configured_model,
                    request_model: AntigravityModelTier::Pro.as_str().to_string(),
                    fallback_tier: AntigravityModelTier::Pro,
                    effective_effort: effort.unwrap_or(ReasoningEffort::High),
                    preset: find_antigravity_model_preset("pro"),
                };
            }

            let fallback_tier = infer_antigravity_tier_hint(stripped)
                .unwrap_or_else(|| AntigravityModelTier::from_effort(effort));
            let clean_concrete = strip_antigravity_namespace_preserving_case(raw).trim();
            let request_model = if clean_concrete.is_empty() {
                raw.to_string()
            } else {
                clean_concrete.to_string()
            };
            let inferred_effort = infer_effort_from_model_suffix(&lower)
                .unwrap_or_else(|| fallback_tier.default_effort());
            return AntigravityModelResolution {
                configured_model,
                request_model,
                fallback_tier,
                effective_effort: effort.unwrap_or(inferred_effort),
                preset: None,
            };
        }

        let tier = AntigravityModelTier::from_effort(effort);
        if tier == AntigravityModelTier::Pro {
            let preset = find_antigravity_model_preset(DEFAULT_ANTIGRAVITY_MODEL);
            return AntigravityModelResolution {
                configured_model: None,
                request_model: DEFAULT_ANTIGRAVITY_MODEL.to_string(),
                fallback_tier: AntigravityModelTier::Pro,
                effective_effort: effort.unwrap_or(DEFAULT_ANTIGRAVITY_EFFORT),
                preset,
            };
        }

        let preset = find_antigravity_model_preset(tier.as_str());
        AntigravityModelResolution {
            configured_model: None,
            request_model: tier.as_str().to_string(),
            fallback_tier: tier,
            effective_effort: effort.unwrap_or_else(|| tier.default_effort()),
            preset,
        }
    }

    /// Resolves a model string and optional reasoning effort to a KV-cache-stable single model
    /// when the resolved preset or alias uses server-side dynamic model routing (e.g.
    /// `gemini-pro-orchestrator-neon` / `pro` -> `gemini-4-neon-high`,
    /// `gemini-pro-orchestrator` -> `gemini-4-carbon-high`, `flash` -> `gemini-3.8-flash-high`).
    pub fn resolve_cache_stable_model(
        model: Option<&str>,
        effort: Option<ReasoningEffort>,
    ) -> AntigravityModelResolution {
        let mut res = Self::resolve_model_with_effort(model, effort);
        if let Some(preset) = res.preset {
            if preset.dynamic_model_routing
                && let Some(stable_id) = preset.cache_stable_model_id
            {
                res.request_model = stable_id.to_string();
                if let Some(stable_preset) = find_antigravity_model_preset(stable_id) {
                    res.preset = Some(stable_preset);
                }
            }
            return res;
        }

        let lower = res.request_model.to_ascii_lowercase();
        if has_model_segment(&lower, "orchestrator") {
            let stable_id = if has_model_segment(&lower, "carbon") {
                "gemini-4-carbon-high"
            } else if has_model_segment(&lower, "argon") {
                "gemini-4-argon-high"
            } else {
                FALLBACK_ANTIGRAVITY_NEON_MODEL
            };
            res.request_model = stable_id.to_string();
            res.preset = find_antigravity_model_preset(stable_id);
        }
        res
    }

    /// Idempotently composes an optional stable `system_prompt` with `prompt` without
    /// duplicating the prefix or perturbing its byte boundary.
    pub fn compose_prompt_with_system_prefix(system_prompt: Option<&str>, prompt: &str) -> String {
        let Some(sys) = system_prompt.map(str::trim).filter(|s| !s.is_empty()) else {
            return prompt.to_string();
        };
        if prompt == sys {
            return prompt.to_string();
        }
        let trimmed_prompt = prompt.trim_start();
        if trimmed_prompt.starts_with(sys) {
            return prompt.to_string();
        }
        if prompt.trim().is_empty() {
            return sys.to_string();
        }
        format!("{sys}\n\n{prompt}")
    }

    /// Maps a model string and optional reasoning effort into an Antigravity `ConversationService` tier/ID.
    pub fn map_model_with_effort(
        model: Option<&str>,
        effort: Option<ReasoningEffort>,
    ) -> String {
        Self::resolve_model_with_effort(model, effort).request_model
    }

    /// Maps a model string into an Antigravity `ConversationService` model tier/ID.
    pub fn map_model_for_conversation_service(model: Option<&str>) -> String {
        Self::map_model_with_effort(model, None)
    }

    /// Extracts the resolved/actual model identifier from a `CreateConversation` or
    /// `GetConversation` Connect JSON response payload when present.
    pub fn extract_conversation_model(payload: &Value) -> Option<String> {
        let conv = payload.get("conversation").unwrap_or(payload);
        let state = conv.get("state");

        if let Some(s) = state.and_then(extract_model_from_container) {
            return Some(s);
        }
        if let Some(s) = extract_model_from_container(conv) {
            return Some(s);
        }
        if !std::ptr::eq(conv, payload) {
            return extract_model_from_container(payload);
        }
        None
    }

    /// Calls `ConversationService/GetConversation` for an existing `conversation_id`.
    pub async fn get_conversation(&self, conversation_id: &str) -> LokiroResult<Value> {
        self.call_service("GetConversation", &json!({ "conversationId": conversation_id }))
            .await
            .map_err(|(_, msg)| LokiroError::Runtime(msg))
    }

    /// Re-attaches to an existing Antigravity `conversation_id` after a server restart and waits
    /// until the conversation reaches `RUN_STATE_IDLE` (or immediately finalizes if already idle).
    pub async fn attach_and_wait(
        &self,
        step_id: String,
        task_id: String,
        conversation_id: String,
        model_hint: Option<String>,
        events: mpsc::Sender<AdapterEvent>,
    ) -> LokiroResult<ExecutionOutcome> {
        let started_at = Instant::now();
        let initial_resp = self.get_conversation(&conversation_id).await?;
        let mut resolved_model = match Self::extract_conversation_model(&initial_resp) {
            Some(m) => Some(m),
            None => {
                read_transcript_actual_model_async(
                    self.brain_dir.clone(),
                    conversation_id.clone(),
                    None,
                )
                .await
                .and_then(|(m, _)| m)
            }
        };
        let fallback_hint = model_hint
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let mut effective_model = resolved_model
            .clone()
            .or_else(|| fallback_hint.clone())
            .unwrap_or_else(|| "antigravity".to_string());
        let requested_model = fallback_hint.clone().unwrap_or_else(|| effective_model.clone());

        let initial_conv = initial_resp
            .get("conversation")
            .cloned()
            .unwrap_or(initial_resp);
        let initial_state = initial_conv.get("state");
        let initial_run_state = initial_state
            .and_then(|s| s.get("runState"))
            .and_then(Value::as_str)
            .unwrap_or("RUN_STATE_IDLE");
        let initial_summary = initial_state
            .and_then(|s| s.get("summary"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        if matches!(
            initial_run_state,
            "RUN_STATE_CANCELLING" | "RUN_STATE_CANCELLED"
        ) {
            let _ = events
                .send(AdapterEvent::ConversationState {
                    step_id: step_id.clone(),
                    conversation_id: conversation_id.clone(),
                    provider: AgentProvider::Antigravity,
                    model: Some(effective_model),
                    run_state: initial_run_state.to_string(),
                    summary: initial_summary,
                })
                .await;
            return Err(LokiroError::Runtime(format!(
                "Antigravity conversation {conversation_id} was cancelled ({initial_run_state})"
            )));
        }
        if matches!(initial_run_state, "RUN_STATE_ERROR" | "RUN_STATE_FAILED") {
            let _ = events
                .send(AdapterEvent::ConversationState {
                    step_id: step_id.clone(),
                    conversation_id: conversation_id.clone(),
                    provider: AgentProvider::Antigravity,
                    model: Some(effective_model),
                    run_state: initial_run_state.to_string(),
                    summary: initial_summary.clone(),
                })
                .await;
            let detail = extract_state_error_detail(initial_state, initial_summary.as_deref());
            return Err(LokiroError::Runtime(format!(
                "Antigravity conversation {conversation_id} failed ({initial_run_state}){detail}"
            )));
        }

        let final_conv = if initial_run_state == "RUN_STATE_IDLE" {
            initial_conv
        } else {
            let _ = events
                .send(AdapterEvent::ConversationState {
                    step_id: step_id.clone(),
                    conversation_id: conversation_id.clone(),
                    provider: AgentProvider::Antigravity,
                    model: Some(effective_model.clone()),
                    run_state: initial_run_state.to_string(),
                    summary: initial_summary.clone(),
                })
                .await;

            self.poll_conversation_until_done(
                &step_id,
                &conversation_id,
                &requested_model,
                &mut effective_model,
                &mut resolved_model,
                None,
                initial_summary,
                true,
                &events,
            )
            .await?
        };

        let meta = ConversationOutcomeMeta {
            configured_model: fallback_hint,
            requested_model,
            effective_model,
            resolved_model,
            fallback_tier: None,
            fallback_used: false,
            prompt_for_estimate: "",
        };

        Ok(self
            .finalize_conversation_outcome(
                step_id,
                &task_id,
                conversation_id,
                final_conv,
                meta,
                started_at,
                &events,
            )
            .await)
    }

    #[allow(clippy::too_many_arguments)]
    async fn poll_conversation_until_done(
        &self,
        step_id: &str,
        conv_id: &str,
        requested_model: &str,
        effective_model: &mut String,
        resolved_model: &mut Option<String>,
        initial_update_time: Option<String>,
        initial_summary: Option<String>,
        mut saw_running: bool,
        events: &mpsc::Sender<AdapterEvent>,
    ) -> LokiroResult<Value> {
        let (cancel_tx, mut cancel_rx) = oneshot::channel();
        self.cancellations
            .lock()
            .await
            .insert(step_id.to_string(), cancel_tx);

        let mut polls = 0u32;
        let mut waiting_polls = 0u32;
        let mut last_waiting_state: Option<String> = None;
        let mut last_summary = initial_summary.clone();
        let mut last_generated_title: Option<String> = None;
        let mut last_transcript_fp: Option<TranscriptFingerprint> = None;

        let result = loop {
            tokio::select! {
                _ = &mut cancel_rx => {
                    break Err(LokiroError::Runtime(format!(
                        "step {step_id} cancelled (Antigravity conversation {conv_id})"
                    )));
                }
                _ = tokio::time::sleep(self.poll_interval) => {
                    polls += 1;
                    let resp = match self.get_conversation(conv_id).await {
                        Ok(v) => v,
                        Err(err) => break Err(err),
                    };

                    let polled_resolved_model = match Self::extract_conversation_model(&resp) {
                        Some(m) => Some(m),
                        None => {
                            if let Some((found, fp)) = read_transcript_actual_model_async(
                                self.brain_dir.clone(),
                                conv_id.to_string(),
                                last_transcript_fp,
                            )
                            .await
                            {
                                last_transcript_fp = Some(fp);
                                found
                            } else {
                                None
                            }
                        }
                    };
                    let effective_model_changed = polled_resolved_model
                        .as_deref()
                        .is_some_and(|next| next != effective_model.as_str());
                    if let Some(next_model) = polled_resolved_model {
                        *resolved_model = Some(next_model.clone());
                        *effective_model = next_model;
                    }

                    let conv = resp.get("conversation").cloned().unwrap_or(resp);
                    let state_obj = conv.get("state");
                    let run_state = state_obj
                        .and_then(|s| s.get("runState"))
                        .and_then(Value::as_str)
                        .unwrap_or("RUN_STATE_IDLE");
                    let current_summary = state_obj
                        .and_then(|s| s.get("summary"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let current_generated_title = extract_generated_conversation_title(&conv);
                    let title_updated = current_generated_title.is_some()
                        && current_generated_title != last_generated_title;
                    let event_summary = if title_updated {
                        current_generated_title.as_deref()
                    } else {
                        match current_summary {
                            Some(s) if !is_generic_conversation_summary(s) => Some(s),
                            _ => current_generated_title.as_deref().or(current_summary),
                        }
                    };

                    if run_state == "RUN_STATE_RUNNING" {
                        waiting_polls = 0;
                        last_waiting_state = None;
                        let summary_updated = event_summary != last_summary.as_deref();
                        if !saw_running || summary_updated || title_updated || effective_model_changed {
                            if !saw_running {
                                saw_running = true;
                                let _ = events
                                    .send(AdapterEvent::Progress {
                                        step_id: step_id.to_string(),
                                        percent: Some(60),
                                        message: format!(
                                            "Antigravity conversation {conv_id} ({effective_model}) is running"
                                        ),
                                    })
                                    .await;
                            } else if effective_model_changed {
                                let _ = events
                                    .send(AdapterEvent::Progress {
                                        step_id: step_id.to_string(),
                                        percent: Some(60),
                                        message: format!(
                                            "Antigravity conversation {conv_id} resolved model {effective_model} (requested {requested_model})"
                                        ),
                                    })
                                    .await;
                            }
                            last_summary = event_summary.map(ToString::to_string);
                            if current_generated_title.is_some() {
                                last_generated_title = current_generated_title.clone();
                            }
                            let _ = events
                                .send(AdapterEvent::ConversationState {
                                    step_id: step_id.to_string(),
                                    conversation_id: conv_id.to_string(),
                                    provider: AgentProvider::Antigravity,
                                    model: Some(effective_model.clone()),
                                    run_state: "RUN_STATE_RUNNING".to_string(),
                                    summary: last_summary.clone(),
                                })
                                .await;
                        }
                        continue;
                    }

                    if matches!(run_state, "RUN_STATE_CANCELLING" | "RUN_STATE_CANCELLED") {
                        let _ = events
                            .send(AdapterEvent::ConversationState {
                                step_id: step_id.to_string(),
                                conversation_id: conv_id.to_string(),
                                provider: AgentProvider::Antigravity,
                                model: Some(effective_model.clone()),
                                run_state: run_state.to_string(),
                                summary: current_summary.map(ToString::to_string),
                            })
                            .await;
                        break Err(LokiroError::Runtime(format!(
                            "Antigravity conversation {conv_id} was cancelled ({run_state})"
                        )));
                    }

                    if matches!(run_state, "RUN_STATE_ERROR" | "RUN_STATE_FAILED") {
                        let _ = events
                            .send(AdapterEvent::ConversationState {
                                step_id: step_id.to_string(),
                                conversation_id: conv_id.to_string(),
                                provider: AgentProvider::Antigravity,
                                model: Some(effective_model.clone()),
                                run_state: run_state.to_string(),
                                summary: current_summary.map(ToString::to_string),
                            })
                            .await;
                        let detail = extract_state_error_detail(state_obj, current_summary);
                        break Err(LokiroError::Runtime(format!(
                            "Antigravity conversation {conv_id} failed ({run_state}){detail}"
                        )));
                    }

                    if is_waiting_for_user_run_state(run_state) {
                        waiting_polls += 1;
                        let summary_updated = current_summary != last_summary.as_deref();
                        if last_waiting_state.as_deref() != Some(run_state) || summary_updated {
                            if waiting_polls == 1 {
                                let _ = events
                                    .send(AdapterEvent::Progress {
                                        step_id: step_id.to_string(),
                                        percent: Some(85),
                                        message: format!(
                                            "Antigravity conversation {conv_id} entered waiting state {run_state}"
                                        ),
                                    })
                                    .await;
                            }
                            last_waiting_state = Some(run_state.to_string());
                            last_summary = current_summary.map(ToString::to_string);
                            let _ = events
                                .send(AdapterEvent::ConversationState {
                                    step_id: step_id.to_string(),
                                    conversation_id: conv_id.to_string(),
                                    provider: AgentProvider::Antigravity,
                                    model: Some(effective_model.clone()),
                                    run_state: run_state.to_string(),
                                    summary: last_summary.clone(),
                                })
                                .await;
                        }
                        if waiting_polls >= self.waiting_state_max_polls {
                            break Err(LokiroError::Runtime(format!(
                                "Antigravity conversation {conv_id} stalled in waiting state {run_state} after {waiting_polls} poll(s) waiting for manual user input"
                            )));
                        }
                        continue;
                    }

                    waiting_polls = 0;
                    last_waiting_state = None;

                    let update_time_changed = state_obj
                        .and_then(|s| s.get("updateTime"))
                        .and_then(Value::as_str)
                        .is_some_and(|t| Some(t) != initial_update_time.as_deref());
                    let summary_changed =
                        current_summary.is_some_and(|s| Some(s) != initial_summary.as_deref());

                    if run_state == "RUN_STATE_IDLE"
                        && (saw_running || update_time_changed || summary_changed || polls >= 8)
                    {
                        if effective_model_changed {
                            let _ = events
                                .send(AdapterEvent::Progress {
                                    step_id: step_id.to_string(),
                                    percent: Some(90),
                                    message: format!(
                                        "Antigravity conversation {conv_id} resolved model {effective_model} (requested {requested_model})"
                                    ),
                                })
                                .await;
                        }
                        break Ok(conv);
                    }
                    if run_state == "RUN_STATE_IDLE" && effective_model_changed {
                        let _ = events
                            .send(AdapterEvent::Progress {
                                step_id: step_id.to_string(),
                                percent: Some(45),
                                message: format!(
                                    "Antigravity conversation {conv_id} resolved model {effective_model} (requested {requested_model})"
                                ),
                            })
                            .await;
                        let _ = events
                            .send(AdapterEvent::ConversationState {
                                step_id: step_id.to_string(),
                                conversation_id: conv_id.to_string(),
                                provider: AgentProvider::Antigravity,
                                model: Some(effective_model.clone()),
                                run_state: "starting".to_string(),
                                summary: current_summary.map(ToString::to_string),
                            })
                            .await;
                    }
                }
            }
        };

        self.cancellations.lock().await.remove(step_id);
        result
    }

    async fn finalize_conversation_outcome(
        &self,
        step_id: String,
        task_id: &str,
        conv_id: String,
        final_conv: Value,
        meta: ConversationOutcomeMeta<'_>,
        started_at: Instant,
        events: &mpsc::Sender<AdapterEvent>,
    ) -> ExecutionOutcome {
        let assistant_text =
            read_transcript_last_assistant_text_async(self.brain_dir.clone(), conv_id.clone())
                .await;

        let raw_state_summary = final_conv
            .get("state")
            .and_then(|s| s.get("summary"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let conv_summary = match (raw_state_summary, assistant_text.as_deref()) {
            (Some(s), Some(text)) if is_generic_conversation_summary(s) => text.to_string(),
            (Some(s), _) => s.to_string(),
            (None, Some(text)) => text.to_string(),
            (None, None) => {
                format!("Antigravity conversation {conv_id} completed task {task_id}")
            }
        };

        let generated_title = extract_generated_conversation_title(&final_conv);

        let mut telemetry_output = json!({
            "conversation_id": conv_id,
            "configured_model": meta.configured_model,
            "requested_model": meta.requested_model,
            "effective_model": meta.effective_model,
            "resolved_model": meta.resolved_model,
            "fallback_tier": meta.fallback_tier,
            "fallback_used": meta.fallback_used,
            "conversation": final_conv,
        });
        if let Some(ref title) = generated_title
            && let Some(obj) = telemetry_output.as_object_mut()
        {
            obj.insert("generated_title".to_string(), json!(title));
        }
        if let Some(ref text) = assistant_text
            && let Some(obj) = telemetry_output.as_object_mut()
        {
            obj.insert("assistant_text".to_string(), json!(text));
        }

        let duration_ms = started_at.elapsed().as_millis() as u64;
        let mut usage = extract_usage_from_json(&telemetry_output)
            .or_else(|| extract_usage_from_json(&final_conv))
            .unwrap_or_else(|| {
                let est_in = estimate_tokens(meta.prompt_for_estimate) as u64;
                let est_out = estimate_tokens(&conv_summary) as u64;
                LlmUsageStats {
                    model: Some(meta.effective_model.clone()),
                    input_tokens: est_in,
                    output_tokens: est_out,
                    context_used_tokens: Some(est_in.saturating_add(est_out)),
                    estimated: true,
                    ..Default::default()
                }
            });
        if usage.model.is_none() {
            usage.model = Some(meta.effective_model.clone());
        }
        if usage.context_window.is_none() {
            usage.context_window = Some(default_context_window(
                usage.model.as_deref().unwrap_or(&meta.effective_model),
            ));
        }
        usage.duration_ms = duration_ms.max(1);

        let _ = events
            .send(AdapterEvent::Usage {
                step_id: step_id.clone(),
                usage: usage.clone(),
            })
            .await;

        let _ = events
            .send(AdapterEvent::ConversationState {
                step_id: step_id.clone(),
                conversation_id: conv_id,
                provider: AgentProvider::Antigravity,
                model: Some(meta.effective_model),
                run_state: "RUN_STATE_IDLE".to_string(),
                summary: Some(conv_summary.clone()),
            })
            .await;

        let _ = events
            .send(AdapterEvent::Completed {
                step_id: step_id.clone(),
                summary: conv_summary.clone(),
                raw_output: Some(telemetry_output.clone()),
            })
            .await;

        ExecutionOutcome {
            step_id,
            summary: conv_summary,
            changed_files: Vec::new(),
            raw_output: Some(telemetry_output),
            usage: Some(usage),
            completed_at: Utc::now(),
        }
    }

    async fn call_service(&self, method: &str, body: &Value) -> Result<Value, (StatusCode, String)> {
        let url = format!("{}/product.v1.ConversationService/{method}", self.base_url);
        let resp = self
            .client
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Connect-Protocol-Version", "1")
            .header("x-antigravity-csrf-token", &self.csrf_token)
            .json(body)
            .send()
            .await
            .map_err(|err| {
                let suffix = if err.is_connect() {
                    " (local Antigravity Language Server unreachable; if Antigravity restarted, restart lokiro serve to refresh ANTIGRAVITY_LS_ADDRESS/ANTIGRAVITY_CSRF_TOKEN)"
                } else {
                    ""
                };
                (
                    StatusCode::BAD_GATEWAY,
                    format!("ConversationService/{method} request failed: {err}{suffix}"),
                )
            })?;

        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err((
                status,
                format!("ConversationService/{method} HTTP {status}: {text}"),
            ));
        }

        serde_json::from_str::<Value>(&text).map_err(|err| {
            (
                StatusCode::BAD_GATEWAY,
                format!("ConversationService/{method} invalid JSON: {err}"),
            )
        })
    }
}

struct ConversationOutcomeMeta<'a> {
    configured_model: Option<String>,
    requested_model: String,
    effective_model: String,
    resolved_model: Option<String>,
    fallback_tier: Option<String>,
    fallback_used: bool,
    prompt_for_estimate: &'a str,
}

impl RuntimeAdapter for AntigravityConversationAdapter {
    fn name(&self) -> &'static str {
        "antigravity-conversation"
    }

    fn provider(&self) -> AgentProvider {
        AgentProvider::Antigravity
    }

    fn transport(&self) -> AgentTransport {
        AgentTransport::AntigravityConversation
    }

    fn health_check(&self) -> BoxFuture<'_, LokiroResult<RuntimeHealth>> {
        Box::pin(async { Ok(detect_local_runtimes().await) })
    }

    fn execute(
        &self,
        ctx: ExecutionContext,
        events: mpsc::Sender<AdapterEvent>,
    ) -> BoxFuture<'_, LokiroResult<ExecutionOutcome>> {
        let adapter = self.clone();
        Box::pin(async move {
            let step_id = ctx.step_id.clone();
            let _ = events
                .send(AdapterEvent::Started {
                    step_id: step_id.clone(),
                    provider: AgentProvider::Antigravity,
                    transport: AgentTransport::AntigravityConversation,
                })
                .await;

            let ws_short: String = ctx
                .workspace_id
                .trim()
                .chars()
                .take(8)
                .collect();
            let ws_short = if ws_short.is_empty() {
                "default".to_string()
            } else {
                ws_short
            };

            let force_title = ctx
                .metadata
                .get("force_conversation_title")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let explicit_title = if force_title {
                ctx.metadata
                    .get("conversation_title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(compact_fallback_conversation_title)
                    .filter(|s| !s.is_empty())
            } else {
                None
            };

            let prefer_cache_stable = adapter.prefer_cache_stable_model
                || ctx
                    .metadata
                    .get("prefer_cache_stable_model")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
            let resolution = if prefer_cache_stable {
                Self::resolve_cache_stable_model(ctx.model.as_deref(), ctx.effort)
            } else {
                Self::resolve_model_with_effort(ctx.model.as_deref(), ctx.effort)
            };
            let requested_model = resolution.request_model.clone();
            let fallback_tier = resolution.fallback_tier.as_str().to_string();

            let mut tags = vec![
                "lokiro".to_string(),
                "automated".to_string(),
                format!("workspace:{ws_short}"),
            ];
            if let Some(extra_tags) = ctx
                .metadata
                .get("conversation_tags")
                .and_then(Value::as_array)
            {
                for t in extra_tags.iter().filter_map(Value::as_str) {
                    let clean = t.trim();
                    if !clean.is_empty() && !tags.iter().any(|existing| existing == clean) {
                        tags.push(clean.to_string());
                    }
                }
            }

            let effective_prompt =
                Self::compose_prompt_with_system_prefix(ctx.system_prompt.as_deref(), &ctx.prompt);

            let mut create_body = json!({
                "model": requested_model,
                "tags": tags,
                "prompt": [{ "text": effective_prompt }],
            });
            if let Some(ref title) = explicit_title {
                create_body["title"] = json!(title);
            }
            if let Some(pid) = adapter.project_id.as_deref() {
                create_body["projectId"] = json!(pid);
            }

            let fallback_title_source = ctx
                .metadata
                .get("conversation_title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&ctx.task.title);

            let mut fallback_candidates: Vec<String> = Vec::new();
            if resolution.fallback_tier == AntigravityModelTier::Pro
                && requested_model != FALLBACK_ANTIGRAVITY_NEON_MODEL
                && requested_model != fallback_tier
            {
                fallback_candidates.push(FALLBACK_ANTIGRAVITY_NEON_MODEL.to_string());
            }
            if requested_model != fallback_tier
                && !fallback_candidates.iter().any(|c| c == &fallback_tier)
            {
                fallback_candidates.push(fallback_tier.clone());
            }

            let mut sent_model = requested_model.clone();
            let mut fallback_used = false;
            let started_at = Instant::now();
            let created = match adapter.call_service("CreateConversation", &create_body).await {
                Ok(v) => v,
                Err((mut last_status, mut last_err)) => {
                    let mut recovered = None;
                    if create_body.get("title").is_none()
                        && is_title_required_create_error(last_status, &last_err)
                    {
                        create_body["title"] =
                            json!(compact_fallback_conversation_title(fallback_title_source));
                        match adapter.call_service("CreateConversation", &create_body).await {
                            Ok(v) => {
                                recovered = Some(v);
                            }
                            Err((st, msg)) => {
                                last_status = st;
                                last_err = msg;
                            }
                        }
                    }

                    if recovered.is_none() {
                        for candidate in fallback_candidates {
                            if !matches!(
                                last_status,
                                StatusCode::BAD_REQUEST
                                    | StatusCode::NOT_FOUND
                                    | StatusCode::UNPROCESSABLE_ENTITY
                            ) {
                                break;
                            }
                            create_body["model"] = json!(candidate);
                            sent_model = candidate;
                            fallback_used = true;
                            match adapter.call_service("CreateConversation", &create_body).await {
                                Ok(v) => {
                                    recovered = Some(v);
                                    break;
                                }
                                Err((st, msg)) => {
                                    last_status = st;
                                    last_err = msg;
                                    if create_body.get("title").is_none()
                                        && is_title_required_create_error(last_status, &last_err)
                                    {
                                        create_body["title"] = json!(
                                            compact_fallback_conversation_title(
                                                fallback_title_source
                                            )
                                        );
                                        match adapter
                                            .call_service("CreateConversation", &create_body)
                                            .await
                                        {
                                            Ok(v) => {
                                                recovered = Some(v);
                                                break;
                                            }
                                            Err((st2, msg2)) => {
                                                last_status = st2;
                                                last_err = msg2;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    match recovered {
                        Some(v) => v,
                        None => return Err(LokiroError::Runtime(last_err)),
                    }
                }
            };

            let conv_obj = created.get("conversation");
            let conv_id = conv_obj
                .and_then(|c| c.get("id"))
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    LokiroError::Runtime(
                        "ConversationService/CreateConversation response missing conversation.id"
                            .to_string(),
                    )
                })?
                .to_string();
            let initial_update_time = conv_obj
                .and_then(|c| c.get("state"))
                .and_then(|s| s.get("updateTime"))
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let initial_summary = conv_obj
                .and_then(|c| c.get("state"))
                .and_then(|s| s.get("summary"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let initial_event_summary = extract_generated_conversation_title(&created)
                .or_else(|| initial_summary.clone());
            let initial_run_state = conv_obj
                .and_then(|c| c.get("state"))
                .and_then(|s| s.get("runState"))
                .and_then(Value::as_str)
                .unwrap_or("starting");

            let mut resolved_model = Self::extract_conversation_model(&created);
            let mut effective_model = resolved_model.clone().unwrap_or_else(|| sent_model.clone());

            let progress_msg = match (fallback_used, resolved_model.as_deref()) {
                (true, Some(resolved)) if resolved != sent_model => format!(
                    "Started Antigravity conversation {conv_id} with model {effective_model} (fallback from {requested_model} via tier {sent_model}; resolved {resolved})"
                ),
                (true, _) => format!(
                    "Started Antigravity conversation {conv_id} with model {effective_model} (fallback from {requested_model})"
                ),
                (false, Some(resolved)) if resolved != requested_model => format!(
                    "Started Antigravity conversation {conv_id} with model {effective_model} (requested {requested_model}; resolved {resolved})"
                ),
                (false, _) => format!(
                    "Started Antigravity conversation {conv_id} with model {effective_model}"
                ),
            };

            let _ = events
                .send(AdapterEvent::Progress {
                    step_id: step_id.clone(),
                    percent: Some(30),
                    message: progress_msg,
                })
                .await;

            let initial_conv_state = if initial_run_state == "RUN_STATE_RUNNING" {
                "RUN_STATE_RUNNING".to_string()
            } else {
                "starting".to_string()
            };
            let _ = events
                .send(AdapterEvent::ConversationState {
                    step_id: step_id.clone(),
                    conversation_id: conv_id.clone(),
                    provider: AgentProvider::Antigravity,
                    model: Some(effective_model.clone()),
                    run_state: initial_conv_state,
                    summary: initial_event_summary,
                })
                .await;

            let final_conv = adapter
                .poll_conversation_until_done(
                    &step_id,
                    &conv_id,
                    &requested_model,
                    &mut effective_model,
                    &mut resolved_model,
                    initial_update_time,
                    initial_summary,
                    initial_run_state == "RUN_STATE_RUNNING",
                    &events,
                )
                .await?;

            let meta = ConversationOutcomeMeta {
                configured_model: resolution.configured_model,
                requested_model,
                effective_model,
                resolved_model,
                fallback_tier: Some(fallback_tier),
                fallback_used,
                prompt_for_estimate: &effective_prompt,
            };

            Ok(adapter
                .finalize_conversation_outcome(
                    step_id,
                    &ctx.task.id,
                    conv_id,
                    final_conv,
                    meta,
                    started_at,
                    &events,
                )
                .await)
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

fn read_model_value(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Value::Object(map) => {
            for key in [
                "resolvedModel",
                "resolved_model",
                "effectiveModel",
                "effective_model",
                "actualModel",
                "actual_model",
                "activeModel",
                "active_model",
                "currentModel",
                "current_model",
                "selectedModel",
                "selected_model",
                "modelId",
                "model_id",
                "modelName",
                "model_name",
                "model",
                "id",
                "name",
            ] {
                if let Some(found) = map.get(key).and_then(read_model_value) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn extract_model_from_container(obj: &Value) -> Option<String> {
    let map = obj.as_object()?;
    for key in [
        "resolvedModel",
        "resolved_model",
        "effectiveModel",
        "effective_model",
        "actualModel",
        "actual_model",
        "activeModel",
        "active_model",
        "currentModel",
        "current_model",
        "selectedModel",
        "selected_model",
        "modelId",
        "model_id",
        "modelName",
        "model_name",
        "model",
    ] {
        if let Some(found) = map.get(key).and_then(read_model_value) {
            return Some(found);
        }
    }
    for nested_key in [
        "modelConfig",
        "model_config",
        "cascadeConfig",
        "cascade_config",
        "config",
        "metadata",
    ] {
        if let Some(nested) = map.get(nested_key)
            && let Some(found) = extract_model_from_container(nested)
        {
            return Some(found);
        }
    }
    None
}

type TranscriptFingerprint = (u64, Option<SystemTime>);

const TRANSCRIPT_TAIL_BYTES: u64 = 64 * 1024;
const MAX_TRANSCRIPT_ASSISTANT_TEXT_BYTES: usize = 4 * 1024;
const MAX_TRANSCRIPT_FULL_FALLBACK_BYTES: u64 = 512 * 1024;
const DEFAULT_WAITING_STATE_MAX_POLLS: u32 = 3;

fn is_waiting_for_user_run_state(run_state: &str) -> bool {
    matches!(
        run_state,
        "RUN_STATE_WAITING_FOR_USER"
            | "RUN_STATE_WAITING"
            | "RUN_STATE_PAUSED"
            | "RUN_STATE_AWAITING_INPUT"
            | "RUN_STATE_INPUT_REQUIRED"
    )
}

fn extract_state_error_detail(state_obj: Option<&Value>, current_summary: Option<&str>) -> String {
    let msg = state_obj
        .and_then(|s| {
            s.get("error")
                .or_else(|| s.get("errorMessage"))
                .or_else(|| s.get("error_message"))
                .or_else(|| s.get("message"))
        })
        .and_then(|v| match v {
            Value::String(s) => Some(s.trim()),
            Value::Object(map) => map.get("message").and_then(Value::as_str).map(str::trim),
            _ => None,
        })
        .filter(|s| !s.is_empty())
        .or(current_summary);
    match msg {
        Some(detail) => format!(": {detail}"),
        None => String::new(),
    }
}

const FALLBACK_CONVERSATION_TITLE_MAX_UNITS: usize = 44;

fn char_display_width(ch: char) -> usize {
    match ch as u32 {
        0x1100..=0x115F
        | 0x2E80..=0xA4CF
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE10..=0xFE6F
        | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x20000..=0x2FA1F => 2,
        _ => 1,
    }
}

fn display_width(s: &str) -> usize {
    s.chars().map(char_display_width).sum()
}

fn strip_templated_title_prefixes(raw: &str) -> String {
    let mut current = raw.trim().to_string();
    loop {
        let lower = current.to_ascii_lowercase();
        let next = if let Some(rest_after_open) = current.strip_prefix('[')
            && let Some(close_idx) = rest_after_open.find(']')
        {
            let tail = rest_after_open[close_idx + 1..].trim_start();
            let tail_lower = tail.to_ascii_lowercase();
            if tail_lower.starts_with("lokiro:")
                || tail_lower.starts_with("lokiro：")
                || tail_lower.starts_with("lokiro shared")
                || tail_lower.starts_with("summarize approval:")
            {
                Some(tail.to_string())
            } else {
                None
            }
        } else if lower.starts_with("lokiro shared")
            && let Some(colon_idx) = current.find([':', '：'])
        {
            let prefix_len = current[..colon_idx].len();
            if prefix_len <= 48 {
                let delim_len = current[colon_idx..]
                    .chars()
                    .next()
                    .map(char::len_utf8)
                    .unwrap_or(1);
                Some(current[colon_idx + delim_len..].trim_start().to_string())
            } else {
                None
            }
        } else if lower.starts_with("lokiro:") {
            Some(current["lokiro:".len()..].trim_start().to_string())
        } else if lower.starts_with("lokiro：") {
            Some(current["lokiro：".len()..].trim_start().to_string())
        } else if lower.starts_with("summarize approval:") {
            Some(
                current["summarize approval:".len()..]
                    .trim_start()
                    .to_string(),
            )
        } else {
            None
        };

        match next {
            Some(stripped) if stripped != current => current = stripped,
            _ => break,
        }
    }
    current
}

/// Compacts a raw task or conversation title into a single concise readable line suitable as a
/// compatibility fallback when `CreateConversation` explicitly requires a `title` field.
pub fn compact_fallback_conversation_title(raw: &str) -> String {
    let first_line = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let collapsed = first_line
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let cleaned = strip_templated_title_prefixes(&collapsed);
    let cleaned = cleaned.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '“' | '”')).trim();
    if cleaned.is_empty() {
        return "Lokiro Task".to_string();
    }
    if display_width(cleaned) <= FALLBACK_CONVERSATION_TITLE_MAX_UNITS {
        return cleaned.to_string();
    }

    let max_units = FALLBACK_CONVERSATION_TITLE_MAX_UNITS;
    let min_clause_units = max_units * 40 / 100;
    let mut units = 0usize;
    let mut sentence_cut: Option<usize> = None;
    let mut pause_cut: Option<usize> = None;
    let mut word_cut: Option<usize> = None;
    let mut budget_end = 0usize;
    let mut prev_char: Option<char> = None;

    for (idx, ch) in cleaned.char_indices() {
        let w = char_display_width(ch);
        if units + w > max_units {
            break;
        }
        units += w;
        let next_idx = idx + ch.len_utf8();
        if units <= max_units.saturating_sub(1) {
            budget_end = next_idx;
        }
        if units >= min_clause_units {
            if matches!(ch, '。' | '！' | '？' | '；' | ';')
                || (matches!(ch, '.' | '!' | '?')
                    && cleaned[next_idx..].starts_with(char::is_whitespace))
            {
                sentence_cut = Some(idx);
            } else if matches!(ch, '，' | '、' | ',' | '：' | ':' | '—' | '–') {
                pause_cut = Some(idx);
            } else if ch.is_whitespace() && prev_char.is_some_and(|p| !p.is_whitespace()) {
                word_cut = Some(idx);
            }
        }
        prev_char = Some(ch);
    }

    if let Some(cut) = sentence_cut.or(pause_cut) {
        let candidate = cleaned[..cut]
            .trim()
            .trim_end_matches(|c: char| {
                matches!(
                    c,
                    ',' | '.' | ';' | ':' | '-' | '—' | '–' | '，' | '。' | '；' | '：' | '、'
                )
            })
            .trim();
        if !candidate.is_empty() {
            return candidate.to_string();
        }
    }

    let mut slice = &cleaned[..budget_end];
    if let Some(next_ch) = cleaned[budget_end..].chars().next()
        && next_ch.is_ascii_alphanumeric()
        && let Some(wc) = word_cut
        && wc <= budget_end
    {
        slice = &cleaned[..wc];
    }
    let trimmed = slice
        .trim()
        .trim_end_matches(|c: char| {
            matches!(
                c,
                ',' | '.' | ';' | ':' | '-' | '—' | '–' | '，' | '。' | '；' | '：' | '、'
            )
        })
        .trim();
    if trimmed.is_empty() {
        "Lokiro Task".to_string()
    } else {
        format!("{trimmed}…")
    }
}

fn is_title_required_create_error(status: StatusCode, err_msg: &str) -> bool {
    if !matches!(
        status,
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY
    ) {
        return false;
    }
    let lower = err_msg.to_ascii_lowercase();
    lower.contains("title")
        && (lower.contains("required")
            || lower.contains("missing")
            || lower.contains("empty")
            || lower.contains("blank")
            || lower.contains("must")
            || lower.contains("invalid"))
}

fn is_generic_conversation_summary(summary: &str) -> bool {
    let lower = summary.trim().to_ascii_lowercase();
    if lower.is_empty()
        || matches!(
            lower.as_str(),
            "new conversation"
                | "untitled"
                | "untitled conversation"
                | "conversation"
                | "antigravity conversation"
                | "running"
                | "starting"
                | "idle"
        )
        || lower.starts_with("antigravity conversation ")
        || lower.starts_with("lokiro ")
        || lower.starts_with("lokiro:")
        || lower.starts_with("lokiro：")
    {
        return true;
    }
    if let Some(rest) = lower.strip_prefix('[')
        && let Some((_, tail)) = rest.split_once(']')
    {
        let tail = tail.trim_start();
        if tail.starts_with("lokiro:")
            || tail.starts_with("lokiro：")
            || tail.starts_with("lokiro ")
        {
            return true;
        }
    }
    false
}

fn is_non_title_status_text(candidate: &str) -> bool {
    let trimmed = candidate.trim();
    if trimmed.is_empty() || trimmed.contains('\n') || trimmed.contains('\r') {
        return true;
    }
    if is_generic_conversation_summary(trimmed) {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "done"
            | "completed"
            | "complete"
            | "decomposed"
            | "finished"
            | "success"
            | "succeeded"
            | "ok"
            | "error"
            | "failed"
            | "cancelled"
            | "canceled"
    ) || lower.starts_with('{')
        || lower.starts_with('[')
        || lower.starts_with("```")
        || lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("error:")
        || lower.starts_with("failed:")
        || lower.starts_with("summarize approval:")
}

/// Extracts a native Antigravity-generated conversation title from a `Conversation` or
/// `GetConversation`/`CreateConversation` JSON payload.
/// Prefers `conversation.title` and `conversation.state.title`, falling back to a concise,
/// single-line, non-generic `conversation.state.summary`.
pub fn extract_generated_conversation_title(conv: &Value) -> Option<String> {
    let inner = conv.get("conversation").unwrap_or(conv);
    let state = inner.get("state");

    for explicit in [
        inner.get("title").and_then(Value::as_str),
        state.and_then(|s| s.get("title")).and_then(Value::as_str),
    ] {
        if let Some(raw) = explicit {
            let trimmed = raw.trim();
            let width = display_width(trimmed);
            if width >= 2 && width <= 80 && !is_non_title_status_text(trimmed) {
                return Some(trimmed.to_string());
            }
        }
    }

    if let Some(raw_summary) = state
        .and_then(|s| s.get("summary"))
        .and_then(Value::as_str)
    {
        let trimmed = raw_summary.trim();
        let width = display_width(trimmed);
        if width >= 4 && width <= 64 && !is_non_title_status_text(trimmed) {
            return Some(trimmed.to_string());
        }
    }

    None
}

fn resolve_transcript_path(brain_dir_override: Option<PathBuf>, conv_id: &str) -> Option<PathBuf> {
    let trimmed = conv_id.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
    {
        return None;
    }

    let brain_dir = brain_dir_override
        .or_else(|| {
            std::env::var("ANTIGRAVITY_BRAIN_DIR")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(|h| PathBuf::from(h).join(".gemini").join("antigravity").join("brain"))
        })?;

    Some(
        brain_dir
            .join(trimmed)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl"),
    )
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

fn extract_text_from_parts(parts: &[Value]) -> Option<String> {
    let mut chunks = Vec::new();
    for part in parts {
        if let Some(obj) = part.as_object() {
            if obj.get("thought").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            if let Some(t) = obj
                .get("text")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                chunks.push(t);
            }
        } else if let Some(t) = part.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            chunks.push(t);
        }
    }
    if chunks.is_empty() {
        None
    } else {
        Some(chunks.join("\n"))
    }
}

fn extract_assistant_text_from_value(val: &Value) -> Option<String> {
    let obj = val.as_object()?;

    let entry_type = obj
        .get("type")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_uppercase());
    if let Some(ref ty) = entry_type
        && matches!(
            ty.as_str(),
            "USER_INPUT"
                | "GENERIC"
                | "TOOL_RESULT"
                | "TOOL_OUTPUT"
                | "TOOL_CALL"
                | "SYSTEM"
                | "CHECKPOINT"
                | "EPH_CONTEXT"
                | "ERROR"
        )
    {
        return None;
    }

    let role = obj
        .get("role")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    if let Some(ref r) = role
        && matches!(r.as_str(), "user" | "system" | "tool")
    {
        return None;
    }

    let source = obj
        .get("source")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_uppercase());

    let is_assistant_entry = matches!(
        entry_type.as_deref(),
        Some(
            "PLANNER_RESPONSE"
                | "ASSISTANT_RESPONSE"
                | "MODEL_RESPONSE"
                | "ASSISTANT_MESSAGE"
                | "ASSISTANT"
                | "NOTIFY_USER"
                | "RESPONSE"
                | "MESSAGE"
        )
    ) || matches!(role.as_deref(), Some("assistant" | "model"))
        || (source.as_deref() == Some("MODEL")
            && entry_type
                .as_deref()
                .is_none_or(|ty| ty.ends_with("RESPONSE") || ty.ends_with("MESSAGE")));

    if !is_assistant_entry {
        return None;
    }

    let candidate = obj
        .get("response")
        .or_else(|| obj.get("output_text"))
        .or_else(|| obj.get("content"))
        .or_else(|| obj.get("text"))
        .and_then(|v| match v {
            Value::String(s) => {
                let t = s.trim();
                (!t.is_empty()).then(|| t.to_string())
            }
            Value::Array(arr) => extract_text_from_parts(arr),
            Value::Object(inner) => inner
                .get("text")
                .or_else(|| inner.get("content"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| {
                    inner
                        .get("parts")
                        .and_then(Value::as_array)
                        .and_then(|arr| extract_text_from_parts(arr))
                }),
            _ => None,
        })
        .or_else(|| {
            obj.get("message").and_then(|m| match m {
                Value::String(s) => {
                    let t = s.trim();
                    (!t.is_empty()).then(|| t.to_string())
                }
                Value::Object(inner) => inner
                    .get("content")
                    .or_else(|| inner.get("text"))
                    .and_then(|c| match c {
                        Value::String(s) => {
                            let t = s.trim();
                            (!t.is_empty()).then(|| t.to_string())
                        }
                        Value::Array(arr) => extract_text_from_parts(arr),
                        _ => None,
                    })
                    .or_else(|| {
                        inner
                            .get("parts")
                            .and_then(Value::as_array)
                            .and_then(|arr| extract_text_from_parts(arr))
                    }),
                _ => None,
            })
        })
        .or_else(|| {
            obj.get("parts")
                .and_then(Value::as_array)
                .and_then(|arr| extract_text_from_parts(arr))
        })?;

    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(truncate_utf8_bytes(trimmed, MAX_TRANSCRIPT_ASSISTANT_TEXT_BYTES))
}

fn extract_last_assistant_text_from_lines(raw: &str) -> Option<String> {
    for line in raw.lines().rev() {
        let l = line.trim();
        if l.is_empty() || !l.starts_with('{') {
            continue;
        }
        if let Ok(val) = serde_json::from_str::<Value>(l)
            && let Some(text) = extract_assistant_text_from_value(&val)
        {
            return Some(text);
        }
    }
    None
}

fn read_transcript_last_assistant_text_blocking(
    brain_dir_override: Option<PathBuf>,
    conv_id: &str,
) -> Option<String> {
    let transcript_path = resolve_transcript_path(brain_dir_override, conv_id)?;
    let meta = std::fs::metadata(&transcript_path).ok()?;
    let file_len = meta.len();
    let mut file = std::fs::File::open(&transcript_path).ok()?;

    if file_len > TRANSCRIPT_TAIL_BYTES {
        let start = file_len - TRANSCRIPT_TAIL_BYTES;
        if file.seek(SeekFrom::Start(start)).is_ok() {
            let mut buf = Vec::with_capacity(TRANSCRIPT_TAIL_BYTES as usize);
            if file.read_to_end(&mut buf).is_ok() {
                let tail_str = String::from_utf8_lossy(&buf);
                let clean_tail = tail_str
                    .find('\n')
                    .map(|idx| &tail_str[idx + 1..])
                    .unwrap_or(&tail_str);
                if let Some(found) = extract_last_assistant_text_from_lines(clean_tail) {
                    return Some(found);
                }
            }
        }
        if file_len > MAX_TRANSCRIPT_FULL_FALLBACK_BYTES {
            return None;
        }
        file.seek(SeekFrom::Start(0)).ok()?;
    }

    let mut full = String::new();
    file.read_to_string(&mut full).ok()?;
    extract_last_assistant_text_from_lines(&full)
}

/// Reads the latest bounded assistant text message (<= 4 KiB) from an Antigravity conversation's
/// local `transcript.jsonl` log on a blocking worker thread using the 64 KiB tail-seek pattern.
async fn read_transcript_last_assistant_text_async(
    brain_dir_override: Option<PathBuf>,
    conv_id: String,
) -> Option<String> {
    tokio::task::spawn_blocking(move || {
        read_transcript_last_assistant_text_blocking(brain_dir_override, &conv_id)
    })
    .await
    .ok()
    .flatten()
}

fn extract_last_model_from_lines(raw: &str) -> Option<String> {
    for line in raw.lines().rev() {
        let l = line.trim();
        if l.is_empty() || !l.contains("\"model\"") {
            continue;
        }
        if let Ok(val) = serde_json::from_str::<Value>(l)
            && let Some(m) = val
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            return Some(m.to_string());
        }
    }
    None
}

fn read_transcript_actual_model_blocking(
    brain_dir_override: Option<PathBuf>,
    conv_id: &str,
    last_fp: Option<TranscriptFingerprint>,
) -> Option<(Option<String>, TranscriptFingerprint)> {
    let transcript_path = resolve_transcript_path(brain_dir_override, conv_id)?;
    let meta = std::fs::metadata(&transcript_path).ok()?;
    let fp: TranscriptFingerprint = (meta.len(), meta.modified().ok());
    if last_fp == Some(fp) {
        return None;
    }

    let file_len = meta.len();
    let mut file = std::fs::File::open(&transcript_path).ok()?;
    if file_len > TRANSCRIPT_TAIL_BYTES {
        let start = file_len - TRANSCRIPT_TAIL_BYTES;
        if file.seek(SeekFrom::Start(start)).is_ok() {
            let mut buf = Vec::with_capacity(TRANSCRIPT_TAIL_BYTES as usize);
            if file.read_to_end(&mut buf).is_ok() {
                let tail_str = String::from_utf8_lossy(&buf);
                // Drop the potentially split first line when seeking mid-file.
                let clean_tail = tail_str
                    .find('\n')
                    .map(|idx| &tail_str[idx + 1..])
                    .unwrap_or(&tail_str);
                if let Some(found) = extract_last_model_from_lines(clean_tail) {
                    return Some((Some(found), fp));
                }
            }
        }
        // Fallback to full scan only if the tail 64 KiB contained no `"model"` entry.
        file.seek(SeekFrom::Start(0)).ok()?;
    }

    let mut full = String::new();
    file.read_to_string(&mut full).ok()?;
    Some((extract_last_model_from_lines(&full), fp))
}

/// Reads the latest executed `model` identifier from an Antigravity conversation's local
/// `transcript.jsonl` log on a blocking worker thread when `ConversationService` responses
/// omit the resolved model field. Uses tail-seeking (64 KiB) and file fingerprint caching so
/// polling large transcripts never blocks Tokio workers or re-reads unchanged files.
async fn read_transcript_actual_model_async(
    brain_dir_override: Option<PathBuf>,
    conv_id: String,
    last_fp: Option<TranscriptFingerprint>,
) -> Option<(Option<String>, TranscriptFingerprint)> {
    tokio::task::spawn_blocking(move || {
        read_transcript_actual_model_blocking(brain_dir_override, &conv_id, last_fp)
    })
    .await
    .ok()
    .flatten()
}
