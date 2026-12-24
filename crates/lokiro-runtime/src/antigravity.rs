//! 100% ToS-compliant Antigravity IDE connector, CLI (`agy`), and local ConversationService adapter.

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
    AgentProvider, AgentTransport, IncrementalDialogueNote, LokiroError, LokiroResult,
    METADATA_INCREMENTAL_DIALOGUE_NOTES, METADATA_PREVIOUS_WORKING_DIR, ReasoningEffort,
    SubagentAssistPolicy, TaskNode, default_workspace_name_from_path, estimate_tokens,
    extract_usage_from_json, normalize_workspace_root_path, read_first_nonempty_json_str,
    read_nonempty_json_str, render_incremental_dialogue_notes, truncate_to_token_budget,
    truncate_utf8_bytes as core_truncate_utf8_bytes, workspace_path_key,
};

use crate::adapter::{
    AdapterEvent, BoxFuture, ConversationTurn, ExecutionContext, ExecutionOutcome, RuntimeAdapter,
    RuntimeHealth, SessionContinuation, detect_local_runtimes, finalize_usage_stats,
    find_binary_in_path,
};
use crate::api_clients::compact_gemini_conversation_history;

#[derive(Debug, Default, Clone, Copy)]
pub struct AntigravityConnector;

impl AntigravityConnector {
    pub fn mcp_url(port: u16) -> String {
        format!("http://127.0.0.1:{port}/mcp")
    }

    pub fn render_mcp_config(port: u16) -> Value { json!({ "mcpServers": { "lokiro": { "serverUrl": Self::mcp_url(port) } } }) }

    pub fn merge_mcp_config(existing_json: Option<&str>, port: u16) -> LokiroResult<Value> {
        let mut root = match existing_json {
            Some(raw) if !raw.trim().is_empty() => serde_json::from_str::<Value>(raw).map_err(|err| { LokiroError::Validation(format!("existing .agents/mcp_config.json is invalid JSON: {err}")) })?, _ => Value::Object(Map::new()),
        };
        let root_obj = root.as_object_mut().ok_or_else(|| { LokiroError::Validation(".agents/mcp_config.json root must be a JSON object".into()) })?;
        let servers_obj = root_obj.entry("mcpServers".to_string()).or_insert_with(|| Value::Object(Map::new())).as_object_mut().ok_or_else(|| { LokiroError::Validation("mcpServers field in mcp_config.json must be an object".into()) })?;
        servers_obj.insert("lokiro".to_string(), json!({ "serverUrl": Self::mcp_url(port) }));
        Ok(root)
    }

    pub async fn write_mcp_config(workspace_root: &Path, port: u16) -> LokiroResult<PathBuf> {
        let agents_dir = workspace_root.join(".agents");
        let config_path = agents_dir.join("mcp_config.json");
        let existing = match tokio::fs::read_to_string(&config_path).await {
            Ok(c) => Some(c), Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => { return Err(LokiroError::Runtime(format!("failed to read {}: {err}", config_path.display()))); }
        };
        let target_url = Self::mcp_url(port);
        if let Some(ref raw) = existing
            && !raw.trim().is_empty()
            && let Ok(parsed) = serde_json::from_str::<Value>(raw)
            && parsed
                .get("mcpServers")
                .and_then(Value::as_object)
                .and_then(|servers| servers.get("lokiro"))
                .and_then(Value::as_object)
                .and_then(|lokiro| lokiro.get("serverUrl"))
                .and_then(Value::as_str)
                == Some(target_url.as_str())
        {
            return Ok(config_path);
        }
        tokio::fs::create_dir_all(&agents_dir).await.map_err(|err| { LokiroError::Runtime(format!("failed to create {}: {err}", agents_dir.display())) })?;
        let merged = Self::merge_mcp_config(existing.as_deref(), port)?;
        let pretty = serde_json::to_string_pretty(&merged).map_err(|err| { LokiroError::Internal(format!("failed to serialize mcp_config.json: {err}")) })?;
        let next_content = format!("{pretty}\n");
        if existing.as_deref() == Some(next_content.as_str()) {
            return Ok(config_path);
        }
        tokio::fs::write(&config_path, next_content).await.map_err(|err| { LokiroError::Runtime(format!("failed to write {}: {err}", config_path.display())) })?;
        Ok(config_path)
    }

    pub fn codex_mcp_add_command(port: u16) -> String { Self::codex_mcp_add_command_for(port, "lokiro", None) }

    pub fn codex_mcp_add_command_for(port: u16, server_name: &str, custom_url: Option<&str>) -> String {
        let alias = if server_name.trim().is_empty() { "lokiro" } else { server_name.trim() };
        let url = custom_url.map(str::trim).filter(|u| !u.is_empty()).map(ToString::to_string).unwrap_or_else(|| Self::mcp_url(port));
        format!("codex mcp add {alias} --url {url}")
    }

    pub fn render_mcp_config_with_options(port: u16, server_name: &str, custom_url: Option<&str>, _model: Option<&str>, _effort: Option<ReasoningEffort>) -> Value {
        let alias = if server_name.trim().is_empty() { "lokiro" } else { server_name.trim() };
        let url = custom_url.map(str::trim).filter(|u| !u.is_empty()).map(ToString::to_string).unwrap_or_else(|| Self::mcp_url(port));
        json!({ "mcpServers": { alias: { "serverUrl": url } } })
    }

    pub fn codex_launch_command(model: Option<&str>, effort: Option<ReasoningEffort>, prompt: Option<&str>) -> String {
        let mut parts = vec!["codex".to_string()];
        if let Some(m) = model.map(str::trim).filter(|m| !m.is_empty()) { parts.extend(["-m".into(), m.into()]); }
        if let Some(eff) = effort { parts.extend(["-c".into(), format!("'model_reasoning_effort=\"{}\"'", eff.as_str())]); }
        if let Some(p) = prompt.map(str::trim).filter(|p| !p.is_empty()) { parts.push(format!("\"{}\"", p.replace('"', "\\\""))); }
        parts.join(" ")
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render_agent_bootstrap_prompt(
        workspace_id: &str, agent_name: &str, provider: AgentProvider, transport: AgentTransport, model: Option<&str>, effort: Option<ReasoningEffort>, roles: &[String], mcp_url: &str,
    ) -> String {
        let model_line = model.map(str::trim).filter(|m| !m.is_empty()).map(|m| format!("- Model: `{m}`\n")).unwrap_or_default();
        let effort_line = effort.map(|e| format!("- Reasoning Effort: `{}`\n", e.as_str())).unwrap_or_default();
        let roles_json = serde_json::to_string(roles).unwrap_or_else(|_| "[]".to_string());
        let mut metadata = Map::new();
        if let Some(m) = model.map(str::trim).filter(|m| !m.is_empty()) { metadata.insert("model".to_string(), json!(m)); }
        if let Some(e) = effort { metadata.insert("effort".to_string(), json!(e.as_str())); }
        let metadata_json =
            serde_json::to_string(&Value::Object(metadata)).unwrap_or_else(|_| "{}".to_string());

        format!(
            "Connect to Lokiro MCP at `{mcp_url}` (workspace `{workspace_id}`):\n\
             {model_line}{effort_line}\
             1. Call `agent_register` with:\n\
                workspace_id=\"{workspace_id}\", name=\"{agent_name}\", provider=\"{}\", transport=\"{}\", capabilities={roles_json}, metadata={metadata_json}\n\
             2. Call `task_list_ready` / `task_claim_next` and `context_get_packet` to pick up ready nodes.\n\
             3. In-task Subagent Parallel Assistance is enabled by default (up to 4 parallel subagents unless overridden in task metadata): delegate parallel exploration, disjoint-file edits, or tests inside your assigned working directory & write scope, while keeping final verification and `task_submit_handoff` on the primary task agent.\n\
             4. Coordinate via `peer_discover` & `discussion_post`, then finish with `task_submit_handoff`.",
            provider.as_str(), transport.as_str(),
        )
    }

    pub fn render_worker_instructions(workspace_id: &str, task: &TaskNode, port: u16) -> String {
        let write_scope = if task.write_scope.is_empty() { "(none declared)".to_string() } else { task.write_scope.join(", ") };
        let subagent_policy = SubagentAssistPolicy::from_task_metadata(&task.metadata);
        let subagent_line = if subagent_policy.enabled {
            let write_note = if subagent_policy.allow_write_delegation {
                "read-only research, disjoint-file edits, parallel tests, and review"
            } else {
                "read-only research, tests, and review (no write delegation)"
            };
            format!(
                "- Subagent Parallel Assist: enabled (max {} parallel subagents; {}; subagents must stay inside your working directory & declared write scope, and ONLY the primary agent calls `context_propose_patch` / `task_submit_handoff`)\n",
                subagent_policy.max_parallel_subagents, write_note,
            )
        } else {
            "- Subagent Parallel Assist: disabled for this task\n".to_string()
        };
        format!(
            "You are collaborating inside Lokiro Workspace `{workspace_id}` via the `lokiro` MCP server ({mcp_url}).\n\
             \nAssigned Task:\n- Task ID: `{task_id}`\n- Title: {title}\n- Isolation Mode: {isolation:?}\n- Declared Write Scope: {write_scope}\n{subagent_line}\
             \nRequired MCP Protocol Workflow:\n\
             1. Call `agent_register` (provider: `antigravity`, transport: `mcp_streamable_http`) if not yet registered.\n\
             2. Call `context_get_packet` for `task_id = \"{task_id}\"` to load pinned Master Context docs and upstream handoffs.\n\
             3. Call `task_claim` for `task_id = \"{task_id}\"` and acquire any needed file leases via `lease_acquire`.\n\
             4. Use `peer_discover` and `discussion_post` / `discussion_read` strictly within your compiled visibility scope.\n\
             5. Never edit files outside your declared write scope; propose Master Context changes only via `context_propose_patch`.\n\
             6. Report progress via `task_report_progress` and finish by calling `task_submit_handoff`.\n\
             \nTask Description:\n{description}",
            mcp_url = Self::mcp_url(port), task_id = task.id, title = task.title, isolation = task.isolation_mode, description = task.description,
        )
    }
}

#[derive(Debug, Clone)]
pub struct AntigravityCliAdapter { agy_bin: String, cancellations: Arc<Mutex<HashMap<String, oneshot::Sender<()>>>> }

impl Default for AntigravityCliAdapter { fn default() -> Self { Self::new("agy") } }

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliProjectEnvAction { Set(String), Remove, Inherit }

impl AntigravityCliAdapter {
    pub fn new(agy_bin: impl Into<String>) -> Self { Self { agy_bin: agy_bin.into(), cancellations: Arc::new(Mutex::new(HashMap::new())) } }

    pub fn is_available(&self) -> bool {
        if self.agy_bin.contains('/') || self.agy_bin.contains('\\') { Path::new(&self.agy_bin).is_file() } else { find_binary_in_path(&self.agy_bin).is_some() }
    }

    pub fn build_args(ctx: &ExecutionContext) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(model) = ctx.model.as_deref().filter(|m| !m.trim().is_empty()) { args.extend(["--model".into(), model.into()]); }
        let effective_prompt =
            AntigravityConversationAdapter::compose_prompt_with_system_prefix(ctx.system_prompt.as_deref(), &ctx.prompt);
        args.extend(["-p".into(), effective_prompt, "--output-format".into(), "stream-json".into()]);
        args
    }

    pub fn parse_ndjson_line(step_id: &str, line: &str) -> Option<AdapterEvent> {
        let trimmed = line.trim();
        if trimmed.is_empty() { return None; }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            return Some(AdapterEvent::OutputDelta { step_id: step_id.to_string(), stream: "stdout".to_string(), text: trimmed.to_string() });
        };
        let kind = val.get("type").or_else(|| val.get("event")).and_then(Value::as_str).unwrap_or("");
        match kind {
            "assistant" | "message" | "delta" | "text" | "content_block_delta" => { Some(AdapterEvent::OutputDelta { step_id: step_id.to_string(), stream: "assistant".to_string(), text: extract_agy_text(&val) }) }
            "tool_use" | "tool_call" => Some(AdapterEvent::ToolCall {
                step_id: step_id.to_string(), tool_name: read_first_nonempty_json_str(&val, &["name", "tool"]).unwrap_or_else(|| "agy_tool".into()), arguments: val.get("input").or_else(|| val.get("arguments")).cloned().unwrap_or(Value::Null),
            }),
            "result" | "done" | "completed" => Some(AdapterEvent::Completed { step_id: step_id.to_string(), summary: extract_agy_text(&val), raw_output: Some(val) }),
            "error" => Some(AdapterEvent::Failed {
                step_id: step_id.to_string(), error: val.get("error").and_then(|e| e.get("message").and_then(Value::as_str).or_else(|| e.as_str())).or_else(|| val.get("message").and_then(Value::as_str)).unwrap_or("agy CLI execution failed").to_string(),
            }),
            _ => {
                let text = extract_agy_text(&val);
                if !text.is_empty() {
                    Some(AdapterEvent::OutputDelta { step_id: step_id.to_string(), stream: "assistant".to_string(), text })
                } else { Some(AdapterEvent::Progress { step_id: step_id.to_string(), percent: None, message: if kind.is_empty() { trimmed } else { kind }.to_string(), }) }
            }
        }
    }

    pub fn resolve_project_env_action(ctx: &ExecutionContext, host_workspace_root_override: Option<&Path>) -> CliProjectEnvAction {
        if let Some(explicit) = extract_explicit_project_id(&ctx.metadata) {
            if is_standalone_antigravity_project_id(&explicit) || is_codex_project_id(&explicit) {
                return CliProjectEnvAction::Remove;
            }
            return CliProjectEnvAction::Set(explicit);
        }
        let host_root = read_nonempty_json_str(&ctx.metadata, "host_workspace_root").map(PathBuf::from).or_else(|| host_workspace_root_override.map(Path::to_path_buf)).or_else(default_host_workspace_root);
        let Some(host_root) = host_root else { return CliProjectEnvAction::Inherit; };
        let host_norm = resolve_workspace_root_for_comparison(&host_root.to_string_lossy(), None);
        let ws_norm = resolve_effective_workspace_root(&ctx.workspace_root, &ctx.metadata, Some(Path::new(&host_norm)));
        let host_key = workspace_path_key(&host_norm);
        let ws_key = workspace_path_key(&ws_norm);
        if !host_key.is_empty() && !ws_key.is_empty() && host_key != ws_key { CliProjectEnvAction::Remove } else { CliProjectEnvAction::Inherit }
    }
}

impl RuntimeAdapter for AntigravityCliAdapter {
    fn name(&self) -> &'static str { "antigravity-cli" }
    fn provider(&self) -> AgentProvider { AgentProvider::Antigravity }
    fn transport(&self) -> AgentTransport { AgentTransport::AntigravityCli }
    fn health_check(&self) -> BoxFuture<'_, LokiroResult<RuntimeHealth>> { Box::pin(async { Ok(detect_local_runtimes().await) }) }

    fn execute(&self, ctx: ExecutionContext, events: mpsc::Sender<AdapterEvent>) -> BoxFuture<'_, LokiroResult<ExecutionOutcome>> {
        Box::pin(async move {
            if !self.is_available() {
                return Err(LokiroError::Runtime(format!("'{}' CLI not found on PATH; use AntigravityConnector (.agents/mcp_config.json) instead", self.agy_bin)));
            }
            let step_id = ctx.step_id.clone();
            let started_at = Instant::now();
            let _ = events.send(AdapterEvent::Started { step_id: step_id.clone(), provider: AgentProvider::Antigravity, transport: AgentTransport::AntigravityCli }).await;

            let mut cmd = Command::new(&self.agy_bin);
            cmd.args(Self::build_args(&ctx)).current_dir(&ctx.working_dir).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
            match Self::resolve_project_env_action(&ctx, None) {
                CliProjectEnvAction::Set(pid) => { cmd.env("ANTIGRAVITY_PROJECT_ID", pid); }
                CliProjectEnvAction::Remove => { cmd.env_remove("ANTIGRAVITY_PROJECT_ID"); }
                CliProjectEnvAction::Inherit => {}
            }

            let mut child = cmd.spawn().map_err(|err| { LokiroError::Runtime(format!("failed to spawn '{}': {err}", self.agy_bin)) })?;
            let (cancel_tx, mut cancel_rx) = oneshot::channel();
            self.cancellations.lock().await.insert(step_id.clone(), cancel_tx);

            let stdout = child.stdout.take().ok_or_else(|| LokiroError::Runtime("agy CLI stdout pipe unavailable".into()))?;
            let stderr_task = child.stderr.take().map(|pipe| {
                tokio::spawn(async move {
                    let mut lines = BufReader::new(pipe).lines();
                    let mut buf = Vec::new();
                    while let Ok(Some(line)) = lines.next_line().await { buf.push(line); }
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
                    next = lines.next_line() => match next {
                        Ok(Some(line)) => if let Some(evt) = Self::parse_ndjson_line(&step_id, &line) {
                            match &evt {
                                AdapterEvent::OutputDelta { text, .. } => {
                                    if first_delta_at.is_none() && !text.is_empty() { first_delta_at = Some(Instant::now()); }
                                    full_output.push_str(text);
                                }
                                AdapterEvent::ToolCall { .. } => tool_calls_count += 1,
                                AdapterEvent::Completed { summary, raw_output, .. } => {
                                    if full_output.is_empty() && !summary.is_empty() { full_output = summary.clone(); }
                                    final_raw = raw_output.clone();
                                }
                                AdapterEvent::Failed { error, .. } => failure = Some(error.clone()),
                                _ => {}
                            }
                            let _ = events.send(evt).await;
                        },
                        Ok(None) => break,
                        Err(err) => {
                            self.cancellations.lock().await.remove(&step_id);
                            return Err(LokiroError::Runtime(format!("error reading agy stdout: {err}")));
                        }
                    }
                }
            }

            let status = child.wait().await.map_err(|err| LokiroError::Runtime(format!("failed waiting for agy CLI: {err}")))?;
            self.cancellations.lock().await.remove(&step_id);
            let stderr_text = match stderr_task { Some(h) => h.await.unwrap_or_default(), None => String::new() };
            if let Some(err) = failure { return Err(LokiroError::Runtime(err)); }
            if !status.success() {
                let msg = format!("agy exited with status {:?}: {}", status.code(), stderr_text.trim());
                let _ = events.send(AdapterEvent::Failed { step_id: step_id.clone(), error: msg.clone() }).await;
                return Err(LokiroError::Runtime(msg));
            }

            let summary = if full_output.trim().is_empty() { format!("agy completed task {}", ctx.task.id) } else { full_output };
            let finished_at = Instant::now();
            let model_name = ctx.model.as_deref().filter(|m| !m.trim().is_empty()).unwrap_or("antigravity-cli");
            let usage = finalize_usage_stats(
                final_raw.as_ref().and_then(extract_usage_from_json), model_name, estimate_tokens(&ctx.prompt) as u64, estimate_tokens(&summary) as u64,
                finished_at.duration_since(started_at).as_millis() as u64, first_delta_at.map(|t| t.duration_since(started_at).as_millis() as u64), first_delta_at.map(|t| finished_at.duration_since(t).as_millis() as u64), Some(tool_calls_count),
            );
            let _ = events.send(AdapterEvent::Usage { step_id: step_id.clone(), usage: usage.clone() }).await;
            let _ = events.send(AdapterEvent::Completed { step_id: step_id.clone(), summary: summary.clone(), raw_output: final_raw.clone() }).await;
            Ok(ExecutionOutcome { step_id, summary, changed_files: Vec::new(), raw_output: final_raw, usage: Some(usage), completed_at: Utc::now() })
        })
    }

    fn cancel(&self, step_id: &str) -> BoxFuture<'_, LokiroResult<()>> {
        let step_id = step_id.to_string();
        Box::pin(async move { if let Some(tx) = self.cancellations.lock().await.remove(&step_id) { let _ = tx.send(()); } Ok(()) })
    }
}

fn extract_agy_text(val: &Value) -> String {
    if let Some(s) = val.get("text").or_else(|| val.get("result")).or_else(|| val.get("delta").and_then(|d| d.get("text"))).or_else(|| val.get("message").and_then(|m| m.get("text"))).and_then(Value::as_str)
    { return s.to_string(); }
    if let Some(content) = val.get("message").and_then(|m| m.get("content")).or_else(|| val.get("content")).and_then(Value::as_array)
    {
        let joined: String = content.iter().filter_map(|part| part.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join("");
        if !joined.is_empty() { return joined; }
    }
    String::new()
}

pub const DEFAULT_ANTIGRAVITY_MODEL: &str = "gemini-pro-orchestrator-neon";
pub const FALLBACK_ANTIGRAVITY_NEON_MODEL: &str = "gemini-4-neon-high";
pub const DEFAULT_ANTIGRAVITY_EFFORT: ReasoningEffort = ReasoningEffort::High;
pub const ANTIGRAVITY_SUPPORTED_EFFORTS: &[ReasoningEffort] = &[ReasoningEffort::Minimal, ReasoningEffort::Low, ReasoningEffort::Medium, ReasoningEffort::High, ReasoningEffort::XHigh, ReasoningEffort::Max];

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")] pub enum AntigravityModelTier { Pro, Flash, FlashLite }

impl AntigravityModelTier {
    pub const fn as_str(self) -> &'static str { match self { Self::Pro => "pro", Self::Flash => "flash", Self::FlashLite => "flash_lite" } }
    pub const fn default_effort(self) -> ReasoningEffort { match self { Self::Pro => ReasoningEffort::High, Self::Flash => ReasoningEffort::Medium, Self::FlashLite => ReasoningEffort::Minimal } }
    pub const fn from_effort(effort: Option<ReasoningEffort>) -> Self {
        match effort { Some(ReasoningEffort::Minimal) => Self::FlashLite, Some(ReasoningEffort::Low | ReasoningEffort::Medium) => Self::Flash, Some(ReasoningEffort::High | ReasoningEffort::XHigh | ReasoningEffort::Max) | None => { Self::Pro } }
    }
}

impl fmt::Display for AntigravityModelTier { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.as_str()) } }

impl FromStr for AntigravityModelTier {
    type Err = LokiroError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let lower_owned = s.trim().to_ascii_lowercase();
        match strip_antigravity_namespace(&lower_owned) {
            "pro" => Ok(Self::Pro), "flash" => Ok(Self::Flash), "flash_lite" | "flash-lite" | "flashlite" | "flash lite" => Ok(Self::FlashLite), _ => Err(LokiroError::Validation(format!("unknown Antigravity ConversationService tier: {s}"))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AntigravityModelPreset {
    pub id: &'static str,
    pub display_name: &'static str,
    pub tier: AntigravityModelTier,
    pub default_effort: ReasoningEffort,
    pub is_abstract_tier: bool,
    pub map_to_tier_on_create: bool,
    pub dynamic_model_routing: bool,
    pub cache_stable_model_id: Option<&'static str>,
    pub aliases: &'static [&'static str],
}

#[allow(clippy::too_many_arguments)]
const fn mk_preset(
    id: &'static str, display_name: &'static str, tier: AntigravityModelTier, default_effort: ReasoningEffort, is_abstract_tier: bool, dynamic_model_routing: bool, cache_stable_model_id: Option<&'static str>, aliases: &'static [&'static str],
) -> AntigravityModelPreset { AntigravityModelPreset { id, display_name, tier, default_effort, is_abstract_tier, map_to_tier_on_create: is_abstract_tier, dynamic_model_routing, cache_stable_model_id, aliases } }

pub const ANTIGRAVITY_MODEL_PRESETS: &[AntigravityModelPreset] = &[
    mk_preset("gemini-pro-orchestrator-neon", "Orchestrator (Neon) — Gemini 4 Neon High", AntigravityModelTier::Pro, ReasoningEffort::High, false, true, Some("gemini-4-neon-high"), &[
        "orchestrator-neon", "orchestrator_neon", "orchestrator (neon)", "orchestrator gemini 4 neon high", "orchestrator gemini 4 neon (high)", "orchestrator-gemini-4-neon-high", "gemini-4-neon-orchestrator",
        "model_placeholder_m537", "antigravity/gemini-pro-orchestrator-neon", "models/gemini-pro-orchestrator-neon",
    ]),
    mk_preset("gemini-4-neon-high", "Gemini 4 Neon (High)", AntigravityModelTier::Pro, ReasoningEffort::High, false, false, Some("gemini-4-neon-high"), &[
        "gemini 4 neon high", "gemini 4 neon (high)", "model_placeholder_m532", "antigravity/gemini-4-neon-high", "models/gemini-4-neon-high",
    ]),
    mk_preset("gemini-4-neon-xhigh", "Gemini 4 Neon (XHigh)", AntigravityModelTier::Pro, ReasoningEffort::XHigh, false, false, Some("gemini-4-neon-xhigh"), &["antigravity/gemini-4-neon-xhigh", "models/gemini-4-neon-xhigh"]),
    mk_preset("gemini-4-neon-medium", "Gemini 4 Neon (Medium)", AntigravityModelTier::Pro, ReasoningEffort::Medium, false, false, Some("gemini-4-neon-medium"), &["antigravity/gemini-4-neon-medium", "models/gemini-4-neon-medium"]),
    mk_preset("gemini-pro-orchestrator", "Orchestrator (Carbon)", AntigravityModelTier::Pro, ReasoningEffort::High, false, true, Some("gemini-4-carbon-high"), &[
        "orchestrator-carbon", "orchestrator (carbon)", "antigravity/gemini-pro-orchestrator", "models/gemini-pro-orchestrator",
    ]),
    mk_preset("gemini-pro-orchestrator-argon", "Orchestrator (Argon)", AntigravityModelTier::Pro, ReasoningEffort::High, false, true, Some("gemini-4-argon-high"), &[
        "orchestrator-argon", "orchestrator (argon)", "antigravity/gemini-pro-orchestrator-argon", "models/gemini-pro-orchestrator-argon",
    ]),
    mk_preset("gemini-4-hydrogen-high", "Gemini 4 Hydrogen (High)", AntigravityModelTier::Pro, ReasoningEffort::High, false, false, Some("gemini-4-hydrogen-high"), &["antigravity/gemini-4-hydrogen-high", "models/gemini-4-hydrogen-high"]),
    mk_preset("gemini-4-hydrogen-xhigh", "Gemini 4 Hydrogen (XHigh)", AntigravityModelTier::Pro, ReasoningEffort::XHigh, false, false, Some("gemini-4-hydrogen-xhigh"), &["antigravity/gemini-4-hydrogen-xhigh", "models/gemini-4-hydrogen-xhigh"]),
    mk_preset("gemini-4-carbon-high", "Gemini 4 Carbon (High)", AntigravityModelTier::Pro, ReasoningEffort::High, false, false, Some("gemini-4-carbon-high"), &["antigravity/gemini-4-carbon-high", "models/gemini-4-carbon-high"]),
    mk_preset("gemini-3.8-flash-high", "Gemini 3.8 Flash (High)", AntigravityModelTier::Flash, ReasoningEffort::High, false, false, Some("gemini-3.8-flash-high"), &["antigravity/gemini-3.8-flash-high", "models/gemini-3.8-flash-high"]),
    mk_preset("claude-opus-5-5-high", "Claude Opus 5.5 (High)", AntigravityModelTier::Pro, ReasoningEffort::High, false, false, Some("claude-opus-5-5-high"), &["antigravity/claude-opus-5-5-high"]),
    mk_preset("claude-sonnet-5-5-high", "Claude Sonnet 5.5 (High)", AntigravityModelTier::Pro, ReasoningEffort::High, false, false, Some("claude-sonnet-5-5-high"), &["antigravity/claude-sonnet-5-5-high"]),
    mk_preset("pro", "Antigravity Pro Tier (Hydrogen XHigh)", AntigravityModelTier::Pro, ReasoningEffort::High, true, true, Some("gemini-4-neon-high"), &["antigravity/pro", "antigravity:pro"]),
    mk_preset("flash", "Antigravity Flash Tier (Hydrogen High)", AntigravityModelTier::Flash, ReasoningEffort::Medium, true, true, Some("gemini-3.8-flash-high"), &["antigravity/flash", "antigravity:flash"]),
    mk_preset("flash_lite", "Antigravity Flash Lite Tier (Gemini 3.5 Flash Lite)", AntigravityModelTier::FlashLite, ReasoningEffort::Minimal, true, false, Some("flash_lite"), &[
        "flash-lite", "flashlite", "flash lite", "gemini-3.5-flash-lite", "antigravity/flash_lite", "antigravity/flash-lite", "antigravity:flash_lite", "antigravity:flash-lite",
    ]),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityModelResolution {
    pub configured_model: Option<String>,
    pub request_model: String,
    pub fallback_tier: AntigravityModelTier,
    pub effective_effort: ReasoningEffort,
    pub preset: Option<&'static AntigravityModelPreset>,
}

pub const fn antigravity_model_presets() -> &'static [AntigravityModelPreset] { ANTIGRAVITY_MODEL_PRESETS }

pub fn antigravity_preset_model_ids() -> Vec<&'static str> { ANTIGRAVITY_MODEL_PRESETS.iter().map(|p| p.id).collect() }

pub const fn antigravity_tier_for_effort(effort: Option<ReasoningEffort>) -> AntigravityModelTier { AntigravityModelTier::from_effort(effort) }

pub fn find_antigravity_model_preset(model: &str) -> Option<&'static AntigravityModelPreset> {
    let trimmed = model.trim();
    if trimmed.is_empty() { return None; }
    let lower = trimmed.to_ascii_lowercase();
    let stripped = strip_antigravity_namespace(&lower);
    ANTIGRAVITY_MODEL_PRESETS.iter().find(|p| { p.id == lower || p.id == stripped || p.aliases.iter().any(|a| *a == lower || *a == stripped) })
}

pub fn antigravity_default_effort_for_model(model: Option<&str>) -> ReasoningEffort {
    if let Some(raw) = model.map(str::trim).filter(|m| !m.is_empty()) {
        if let Some(preset) = find_antigravity_model_preset(raw) { return preset.default_effort; }
        let lower = raw.to_ascii_lowercase();
        if let Some(effort) = infer_effort_from_model_suffix(&lower) { return effort; }
        if let Some(tier) = infer_antigravity_tier_hint(&lower) { return tier.default_effort(); }
    }
    DEFAULT_ANTIGRAVITY_EFFORT
}

pub(crate) fn strip_antigravity_namespace(lower: &str) -> &str {
    for prefix in ["antigravity/", "antigravity:", "models/"] { if let Some(rest) = lower.strip_prefix(prefix) { return rest; } }
    lower
}

pub(crate) fn strip_antigravity_namespace_preserving_case(raw: &str) -> &str {
    let lower = raw.to_ascii_lowercase();
    for prefix in ["antigravity/", "antigravity:", "models/"] { if lower.starts_with(prefix) { return &raw[prefix.len()..]; } }
    raw
}

pub(crate) fn has_model_segment(lower: &str, token: &str) -> bool { lower.split(|c: char| !c.is_ascii_alphanumeric()).any(|seg| seg == token) }

pub(crate) fn infer_effort_from_model_suffix(lower: &str) -> Option<ReasoningEffort> {
    let normalized = lower.trim().to_ascii_lowercase();
    let stripped = strip_antigravity_namespace(&normalized);
    for (tok, eff) in [
        ("xhigh", ReasoningEffort::XHigh), ("max", ReasoningEffort::Max), ("high", ReasoningEffort::High), ("medium", ReasoningEffort::Medium), ("low", ReasoningEffort::Low), ("minimal", ReasoningEffort::Minimal),
    ] {
        if has_model_segment(stripped, tok) { return Some(eff); }
    }
    None
}

pub(crate) fn is_flash_lite_alias(lower: &str) -> bool {
    lower.contains("flash-lite")
        || lower.contains("flash_lite")
        || lower.contains("flashlite")
        || (has_model_segment(lower, "flash") && has_model_segment(lower, "lite"))
}

fn is_legacy_gemini_flash_lite_alias(stripped: &str) -> bool {
    matches!(
        stripped,
        "flash-lite" | "flash_lite" | "flashlite" | "flash lite" | "gemini-flash-lite"
    ) || ((stripped.starts_with("gemini-1.") || stripped.starts_with("gemini-2."))
        && is_flash_lite_alias(stripped))
}

fn is_legacy_gemini_flash_alias(stripped: &str) -> bool {
    matches!(stripped, "gemini-2.5-flash" | "gemini-2.5-flash-thinking" | "gemini-2.0-flash" | "gemini-1.5-flash" | "gemini-flash")
}

fn is_legacy_gemini_pro_alias(stripped: &str) -> bool {
    matches!(stripped, "gemini-2.5-pro" | "gemini-2.0-pro" | "gemini-1.5-pro" | "gemini-pro")
        || ((stripped.starts_with("gemini-1.") || stripped.starts_with("gemini-2."))
            && has_model_segment(stripped, "pro")
            && !has_model_segment(stripped, "orchestrator"))
}

pub fn infer_antigravity_tier_hint(model: &str) -> Option<AntigravityModelTier> {
    let lower = model.trim().to_ascii_lowercase();
    let s = strip_antigravity_namespace(&lower);
    if s.is_empty() { return None; }
    if is_flash_lite_alias(s) { return Some(AntigravityModelTier::FlashLite); }
    if s.contains("flash") || has_model_segment(s, "haiku") { return Some(AntigravityModelTier::Flash); }
    if (s.starts_with("gemini-") || s.starts_with("gemini_"))
        && (has_model_segment(s, "lite") || has_model_segment(s, "nano"))
    { return Some(AntigravityModelTier::FlashLite); }
    if ["orchestrator", "helium", "neon", "hydrogen", "carbon", "argon", "sonnet", "opus", "ultra", "pro"]
        .iter()
        .any(|k| has_model_segment(s, k))
    { return Some(AntigravityModelTier::Pro); }
    if s.starts_with("claude-") || s.starts_with("claude_") { return Some(AntigravityModelTier::Pro); }
    if has_model_segment(s, "minimal") { return Some(AntigravityModelTier::FlashLite); }
    if has_model_segment(s, "low") || has_model_segment(s, "medium") { return Some(AntigravityModelTier::Flash); }
    if ["high", "xhigh", "max"].iter().any(|k| has_model_segment(s, k)) { return Some(AntigravityModelTier::Pro); }
    if s.starts_with("gemini-") || s.starts_with("gemini_") || s.starts_with("model_placeholder_") {
        return Some(AntigravityModelTier::Pro);
    }
    None
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AntigravityProjectInfo {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub workspace_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_host: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AntigravityProjectResolution {
    #[serde(default, skip_serializing_if = "Option::is_none")] pub project_id: Option<String>,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub matched_path: Option<String>,
    pub workspace_root: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub host_workspace_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub mismatch_reason: Option<String>,
}

fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    let hex_val = |b: u8| match b { b'0'..=b'9' => Some(b - b'0'), b'a'..=b'f' => Some(b - b'a' + 10), b'A'..=b'F' => Some(b - b'A' + 10), _ => None };
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        { out.push((hi << 4) | lo); i += 3; continue; }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn is_rooted_path_str(path: &str) -> bool {
    let bytes = path.as_bytes();
    path.starts_with('/')
        || path.starts_with('\\')
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

pub fn normalize_antigravity_project_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() { return String::new(); }
    let candidate = if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("file://") {
        let after = &trimmed[7..];
        let (is_unc_host, body) = if after.starts_with('/') { (false, after) } else if after.len() >= 10 && after[..10].eq_ignore_ascii_case("localhost/") {
            (false, &after[9..])
        } else if after.eq_ignore_ascii_case("localhost") { (false, "/") } else { (true, after) };
        let decoded = percent_decode_utf8(body).replace('\\', "/");
        if is_unc_host {
            format!("//{}", decoded.trim_start_matches('/'))
        } else {
            let without_leading = decoded.trim_start_matches('/');
            let bytes = without_leading.as_bytes();
            if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' { without_leading.to_string() } else { decoded }
        }
    } else { trimmed.to_string() };
    normalize_workspace_root_path(&candidate)
}

pub const ANTIGRAVITY_STANDALONE_PROJECT_ID: &str = "outside-of-project";
pub const CODEX_PROJECT_ID_PREFIX: &str = "codex:";

pub fn is_standalone_antigravity_project_id(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.eq_ignore_ascii_case(ANTIGRAVITY_STANDALONE_PROJECT_ID)
        || trimmed.eq_ignore_ascii_case("standalone")
}

pub fn is_codex_project_id(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.len() > CODEX_PROJECT_ID_PREFIX.len()
        && trimmed[..CODEX_PROJECT_ID_PREFIX.len()].eq_ignore_ascii_case(CODEX_PROJECT_ID_PREFIX)
}

pub fn antigravity_project_path_matches(workspace_root: &str, candidate_path: &str) -> bool {
    let left_key = workspace_path_key(&normalize_antigravity_project_path(workspace_root));
    let right_key = workspace_path_key(&normalize_antigravity_project_path(candidate_path));
    !left_key.is_empty() && left_key == right_key
}

fn default_host_workspace_root() -> Option<PathBuf> {
    for var in ["ANTIGRAVITY_WORKSPACE_ROOT", "ANTIGRAVITY_PROJECT_ROOT"] {
        if let Ok(val) = std::env::var(var) { let trimmed = val.trim(); if !trimmed.is_empty() { return Some(PathBuf::from(trimmed)); } }
    }
    std::env::current_dir().ok()
}

fn resolve_workspace_root_for_comparison(raw: &str, base_dir: Option<&Path>) -> String {
    let norm = normalize_antigravity_project_path(raw);
    if norm.is_empty() || is_rooted_path_str(&norm) { return norm; }
    if let Some(base) = base_dir.filter(|b| !b.as_os_str().is_empty()) {
        let base_norm = normalize_antigravity_project_path(&base.to_string_lossy());
        if !base_norm.is_empty() { return normalize_antigravity_project_path(&PathBuf::from(&base_norm).join(&norm).to_string_lossy()); }
    }
    if let Ok(cwd) = std::env::current_dir() { return normalize_antigravity_project_path(&cwd.join(&norm).to_string_lossy()); }
    norm
}

fn extract_explicit_project_id(metadata: &Value) -> Option<String> {
    read_first_nonempty_json_str(metadata, &["antigravity_project_id", "project_id"])
}

fn resolve_effective_workspace_root(workspace_root: &Path, metadata: &Value, host_root_for_relative: Option<&Path>) -> String {
    let raw_from_path = workspace_root.to_string_lossy();
    let norm_from_path = normalize_antigravity_project_path(&raw_from_path);
    if is_rooted_path_str(&norm_from_path) { return norm_from_path; }
    if let Some(meta_root) = read_nonempty_json_str(metadata, "workspace_root") {
        let norm_meta = normalize_antigravity_project_path(&meta_root);
        if is_rooted_path_str(&norm_meta) { return norm_meta; }
    }
    resolve_workspace_root_for_comparison(&raw_from_path, host_root_for_relative)
}

pub fn is_connect_unimplemented_error(status: StatusCode, body: &str) -> bool {
    if matches!(status, StatusCode::NOT_FOUND | StatusCode::NOT_IMPLEMENTED | StatusCode::METHOD_NOT_ALLOWED) { return true; }
    let lower = body.to_ascii_lowercase();
    lower.contains("\"code\":\"unimplemented\"")
        || lower.contains("\"code\": \"unimplemented\"")
        || lower.contains("unimplemented")
        || lower.contains("unknown service")
        || lower.contains("unknown method")
}

pub fn collect_paths_from_value(val: &Value, out: &mut Vec<String>) {
    match val {
        Value::String(s) => {
            let norm = normalize_antigravity_project_path(s);
            if !norm.is_empty() {
                let key = workspace_path_key(&norm);
                if !out.iter().any(|existing| workspace_path_key(existing) == key) { out.push(norm); }
            }
        }
        Value::Array(arr) => { for item in arr { collect_paths_from_value(item, out); } }
        Value::Object(map) => {
            for key in [
                "workspacePaths", "workspace_paths", "workspaceUris", "workspace_uris", "workspacePath", "workspace_path", "workspaceUri", "workspace_uri",
                "rootPath", "root_path", "rootUri", "root_uri", "rootPaths", "root_paths", "remotePath", "remote_path",
                "projectResources", "project_resources", "resources", "gitFolder", "git_folder", "localFolder", "local_folder",
                "folder", "folderUri", "folder_uri", "folderPath", "folder_path",
                "path", "uri", "directory", "dir", "cwd", "folders", "roots", "paths", "directories",
            ] {
                if let Some(child) = map.get(key) { collect_paths_from_value(child, out); }
            }
        }
        _ => {}
    }
}

pub(crate) fn merge_project_info(by_id: &mut HashMap<String, usize>, results: &mut Vec<AntigravityProjectInfo>, info: AntigravityProjectInfo) {
    if let Some(&idx) = by_id.get(&info.id) {
        let existing = &mut results[idx];
        let existing_had_paths = !existing.workspace_paths.is_empty();
        if (existing.name == existing.id || (!existing_had_paths && !info.workspace_paths.is_empty()))
            && !info.name.is_empty()
            && info.name != info.id
        {
            existing.name = info.name;
        }
        if existing.provider.is_none() && info.provider.is_some() {
            existing.provider = info.provider;
        }
        if let Some(next_source) = info.source {
            let prefer_next = existing.source.is_none()
                || (existing.source.as_deref() == Some("antigravity_ls") && next_source == "antigravity_config");
            if prefer_next {
                existing.source = Some(next_source);
            }
        }
        if existing.remote_host.is_none() && info.remote_host.is_some() {
            existing.remote_host = info.remote_host;
        }
        for path in info.workspace_paths {
            let key = workspace_path_key(&path);
            if !key.is_empty() && !existing.workspace_paths.iter().any(|p| workspace_path_key(p) == key) {
                existing.workspace_paths.push(path);
            }
        }
    } else {
        by_id.insert(info.id.clone(), results.len());
        results.push(info);
    }
}

fn parse_project_info(val: &Value) -> Option<AntigravityProjectInfo> {
    let map = val.as_object()?;
    let id = read_first_nonempty_json_str(val, &["id", "projectId", "project_id"])?;
    let mut workspace_paths = Vec::new();
    collect_paths_from_value(val, &mut workspace_paths);
    if let Some(nested) = map.get("workspace").or_else(|| map.get("metadata")) { collect_paths_from_value(nested, &mut workspace_paths); }
    let name = read_first_nonempty_json_str(val, &["name", "displayName", "display_name", "title"]).or_else(|| workspace_paths.first().map(|p| default_workspace_name_from_path(p))).unwrap_or_else(|| id.clone());
    Some(AntigravityProjectInfo {
        id,
        name,
        workspace_paths,
        provider: Some("antigravity".to_string()),
        source: Some("antigravity_ls".to_string()),
        remote_host: None,
    })
}

pub fn parse_projects_list_response(payload: &Value) -> Vec<AntigravityProjectInfo> {
    let Some(items) = payload.as_array().or_else(|| payload.get("projects").and_then(Value::as_array)).or_else(|| payload.get("items").and_then(Value::as_array)).or_else(|| payload.get("workspaces").and_then(Value::as_array)).or_else(|| payload.get("data").and_then(Value::as_array))
    else { return Vec::new(); };
    let mut by_id = HashMap::new();
    let mut results = Vec::new();
    for item in items { if let Some(info) = parse_project_info(item) { merge_project_info(&mut by_id, &mut results, info); } }
    results
}

pub fn parse_projects_from_conversations_response(payload: &Value) -> Vec<AntigravityProjectInfo> {
    let Some(items) = payload.as_array().or_else(|| payload.get("conversations").and_then(Value::as_array)).or_else(|| payload.get("items").and_then(Value::as_array)).or_else(|| payload.get("data").and_then(Value::as_array))
    else { return Vec::new(); };

    let mut by_id = HashMap::new();
    let mut results = Vec::new();
    for item in items {
        let conv = item.get("conversation").unwrap_or(item);
        let Some(map) = conv.as_object() else { continue; };
        let project_obj = map.get("project");
        let id = project_obj.and_then(|p| read_first_nonempty_json_str(p, &["id", "projectId", "project_id"])).or_else(|| read_first_nonempty_json_str(conv, &["projectId", "project_id"])).or_else(|| map.get("metadata").and_then(|m| read_first_nonempty_json_str(m, &["projectId", "project_id"])));
        let Some(id) = id else { continue; };
        if is_standalone_antigravity_project_id(&id) { continue; }

        let mut workspace_paths = Vec::new();
        if let Some(p) = project_obj { collect_paths_from_value(p, &mut workspace_paths); }
        collect_paths_from_value(conv, &mut workspace_paths);
        if let Some(meta) = map.get("metadata") { collect_paths_from_value(meta, &mut workspace_paths); }

        let conv_title_fallback = map.get("annotations").and_then(|a| read_nonempty_json_str(a, "title")).or_else(|| map.get("state").and_then(|s| read_nonempty_json_str(s, "summary"))).map(|s| {
                let first_line = s.lines().next().unwrap_or(&s).trim();
                let mut truncated: String = first_line.chars().take(60).collect();
                if first_line.chars().count() > 60 { truncated.push('…'); }
                truncated
            }).filter(|s| !s.is_empty());

        let name = project_obj.and_then(|p| read_first_nonempty_json_str(p, &["name", "displayName", "display_name"])).or_else(|| read_first_nonempty_json_str(conv, &["projectName", "project_name"])).or_else(|| workspace_paths.first().map(|p| default_workspace_name_from_path(p))).or(conv_title_fallback).unwrap_or_else(|| id.clone());

        merge_project_info(
            &mut by_id,
            &mut results,
            AntigravityProjectInfo {
                id,
                name,
                workspace_paths,
                provider: Some("antigravity".to_string()),
                source: Some("antigravity_ls".to_string()),
                remote_host: None,
            },
        );
    }
    results
}

const PROJECTS_CACHE_TTL: Duration = Duration::from_secs(30);
const PROJECTS_CACHE_MAX_ENTRIES: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ProjectsCacheKey {
    base_url: String,
    csrf_token: String,
    local_projects_dirs: Option<Vec<PathBuf>>,
    local_summaries_dbs: Option<Vec<PathBuf>>,
}

type ProjectsCacheMap = HashMap<ProjectsCacheKey, (Instant, Vec<AntigravityProjectInfo>)>;

fn projects_cache() -> &'static tokio::sync::RwLock<ProjectsCacheMap> {
    static CACHE: std::sync::OnceLock<tokio::sync::RwLock<ProjectsCacheMap>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| tokio::sync::RwLock::new(HashMap::new()))
}

#[derive(Debug, Clone)]
pub struct AntigravityConversationAdapter {
    base_url: String, csrf_token: String, project_id: Option<String>, host_workspace_root: Option<PathBuf>, auto_resolve_project: bool, require_bound_project: bool,
    poll_interval: Duration, custom_poll_interval: bool, stall_timeout: Duration, waiting_state_max_polls: u32, brain_dir: Option<PathBuf>, prefer_cache_stable_model: bool,
    local_discovery_paths: Option<crate::project_discovery::LocalProjectDiscoveryPaths>,
    client: reqwest::Client, cancellations: Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>,
}

impl AntigravityConversationAdapter {
    pub fn from_env() -> Option<Self> {
        let addr = std::env::var("ANTIGRAVITY_LS_ADDRESS").ok()?;
        let addr_trimmed = addr.trim();
        let token = std::env::var("ANTIGRAVITY_CSRF_TOKEN").ok()?;
        let token_trimmed = token.trim();
        if addr_trimmed.is_empty() || token_trimmed.is_empty() { return None; }
        let base_url = if addr_trimmed.starts_with("http://") || addr_trimmed.starts_with("https://") {
            addr_trimmed.trim_end_matches('/').to_string()
        } else { format!("http://{}", addr_trimmed.trim_end_matches('/')) };
        let project_id = std::env::var("ANTIGRAVITY_PROJECT_ID").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        Some(Self {
            host_workspace_root: default_host_workspace_root(),
            auto_resolve_project: true,
            local_discovery_paths: Some(crate::project_discovery::LocalProjectDiscoveryPaths::detect_from_env()),
            ..Self::with_endpoint(base_url, token_trimmed.to_string(), project_id)
        })
    }

    pub fn with_endpoint(base_url: impl Into<String>, csrf_token: impl Into<String>, project_id: Option<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(), csrf_token: csrf_token.into(), project_id, host_workspace_root: None, auto_resolve_project: false,
            require_bound_project: false, poll_interval: Duration::from_secs(2), custom_poll_interval: false, stall_timeout: default_stall_timeout_from_env(), waiting_state_max_polls: DEFAULT_WAITING_STATE_MAX_POLLS, brain_dir: None,
            prefer_cache_stable_model: false, local_discovery_paths: None, client: crate::local_http_client(), cancellations: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn with_host_workspace_root(mut self, root: impl Into<PathBuf>) -> Self { self.host_workspace_root = Some(root.into()); self }
    pub fn with_auto_resolve_project(mut self, enabled: bool) -> Self { self.auto_resolve_project = enabled; self }
    pub fn with_require_bound_project(mut self, require: bool) -> Self { self.require_bound_project = require; self }
    pub fn with_local_discovery_paths(mut self, paths: crate::project_discovery::LocalProjectDiscoveryPaths) -> Self {
        self.local_discovery_paths = Some(paths);
        self
    }
    pub fn host_workspace_root(&self) -> Option<&Path> { self.host_workspace_root.as_deref() }
    pub fn default_project_id(&self) -> Option<&str> { self.project_id.as_deref() }
    pub fn base_url(&self) -> &str { &self.base_url }
    pub fn with_poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval.max(Duration::from_millis(10));
        self.custom_poll_interval = true;
        self
    }
    pub fn with_stall_timeout(mut self, timeout: Duration) -> Self { self.stall_timeout = timeout.max(Duration::from_millis(10)); self }
    pub fn stall_timeout(&self) -> Duration { self.stall_timeout }
    pub fn with_waiting_state_max_polls(mut self, max_polls: u32) -> Self { self.waiting_state_max_polls = max_polls.max(1); self }
    pub fn with_brain_dir(mut self, dir: impl Into<PathBuf>) -> Self { self.brain_dir = Some(dir.into()); self }
    pub fn with_prefer_cache_stable_model(mut self, prefer: bool) -> Self { self.prefer_cache_stable_model = prefer; self }
    pub fn prefers_cache_stable_model(&self) -> bool { self.prefer_cache_stable_model }
    pub fn is_available() -> bool { Self::from_env().is_some() }

    fn next_poll_delay(&self, completed_polls: u32) -> Duration {
        if self.custom_poll_interval {
            return self.poll_interval;
        }
        let adaptive = match completed_polls {
            0..=3 => Duration::from_millis(500),
            4..=7 => Duration::from_millis(1000),
            8..=11 => Duration::from_millis(1500),
            _ => self.poll_interval,
        };
        adaptive.min(self.poll_interval)
    }

    fn projects_cache_key(&self) -> ProjectsCacheKey {
        ProjectsCacheKey {
            base_url: self.base_url.clone(),
            csrf_token: self.csrf_token.clone(),
            local_projects_dirs: self.local_discovery_paths.as_ref().map(|p| p.antigravity_projects_dirs.clone()),
            local_summaries_dbs: self.local_discovery_paths.as_ref().map(|p| p.antigravity_summaries_dbs.clone()),
        }
    }

    pub fn resolve_model_with_effort(model: Option<&str>, effort: Option<ReasoningEffort>) -> AntigravityModelResolution {
        let configured_model = model.map(str::trim).filter(|m| !m.is_empty()).map(ToString::to_string);
        if let Some(raw) = configured_model.as_deref() {
            let lower = raw.to_ascii_lowercase();
            let stripped = strip_antigravity_namespace(&lower);
            if let Some(preset) = find_antigravity_model_preset(raw) {
                return AntigravityModelResolution {
                    configured_model, request_model: if preset.map_to_tier_on_create { preset.tier.as_str().to_string() } else { preset.id.to_string() },
                    fallback_tier: preset.tier, effective_effort: effort.unwrap_or(preset.default_effort), preset: Some(preset),
                };
            }
            for (cond, tier_name, tier, def_eff) in [
                (is_legacy_gemini_flash_lite_alias(stripped), "flash_lite", AntigravityModelTier::FlashLite, ReasoningEffort::Minimal), (is_legacy_gemini_flash_alias(stripped), "flash", AntigravityModelTier::Flash, ReasoningEffort::Medium),
                (is_legacy_gemini_pro_alias(stripped), "pro", AntigravityModelTier::Pro, ReasoningEffort::High),
            ] {
                if cond {
                    return AntigravityModelResolution { configured_model, request_model: tier.as_str().to_string(), fallback_tier: tier, effective_effort: effort.unwrap_or(def_eff), preset: find_antigravity_model_preset(tier_name) };
                }
            }
            let fallback_tier = infer_antigravity_tier_hint(stripped).unwrap_or_else(|| AntigravityModelTier::from_effort(effort));
            let clean_concrete = strip_antigravity_namespace_preserving_case(raw).trim();
            let request_model = if clean_concrete.is_empty() { raw } else { clean_concrete }.to_string();
            let inferred_effort = infer_effort_from_model_suffix(&lower).unwrap_or_else(|| fallback_tier.default_effort());
            return AntigravityModelResolution { configured_model, request_model, fallback_tier, effective_effort: effort.unwrap_or(inferred_effort), preset: None };
        }

        let tier = AntigravityModelTier::from_effort(effort);
        if tier == AntigravityModelTier::Pro {
            return AntigravityModelResolution {
                configured_model: None, request_model: DEFAULT_ANTIGRAVITY_MODEL.to_string(), fallback_tier: AntigravityModelTier::Pro,
                effective_effort: effort.unwrap_or(DEFAULT_ANTIGRAVITY_EFFORT), preset: find_antigravity_model_preset(DEFAULT_ANTIGRAVITY_MODEL),
            };
        }
        AntigravityModelResolution { configured_model: None, request_model: tier.as_str().to_string(), fallback_tier: tier, effective_effort: effort.unwrap_or_else(|| tier.default_effort()), preset: find_antigravity_model_preset(tier.as_str()) }
    }

    pub fn resolve_cache_stable_model(model: Option<&str>, effort: Option<ReasoningEffort>) -> AntigravityModelResolution {
        let mut res = Self::resolve_model_with_effort(model, effort);
        if let Some(preset) = res.preset {
            if preset.dynamic_model_routing && let Some(stable_id) = preset.cache_stable_model_id {
                res.request_model = stable_id.to_string();
                if let Some(stable_preset) = find_antigravity_model_preset(stable_id) { res.preset = Some(stable_preset); }
            }
            return res;
        }
        let lower = res.request_model.to_ascii_lowercase();
        if has_model_segment(&lower, "orchestrator") {
            let stable_id = if has_model_segment(&lower, "helium") {
                "gemini-4-helium-high"
            } else if has_model_segment(&lower, "hydrogen") {
                "gemini-4-hydrogen-high"
            } else if has_model_segment(&lower, "carbon") {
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

    pub fn compose_prompt_with_system_prefix(system_prompt: Option<&str>, prompt: &str) -> String {
        let Some(sys) = system_prompt.map(str::trim).filter(|s| !s.is_empty()) else { return prompt.to_string(); };
        if prompt == sys || prompt.trim_start().starts_with(sys) { return prompt.to_string(); }
        if prompt.trim().is_empty() { return sys.to_string(); }
        format!("{sys}\n\n{prompt}")
    }

    pub fn map_model_with_effort(model: Option<&str>, effort: Option<ReasoningEffort>) -> String {
        Self::resolve_model_with_effort(model, effort).request_model
    }

    pub fn map_model_for_conversation_service(model: Option<&str>) -> String { Self::map_model_with_effort(model, None) }

    pub fn extract_conversation_model(payload: &Value) -> Option<String> {
        let conv = payload.get("conversation").unwrap_or(payload);
        conv.get("state").and_then(extract_model_from_container).or_else(|| extract_model_from_container(conv)).or_else(|| (!std::ptr::eq(conv, payload)).then(|| extract_model_from_container(payload)).flatten())
    }

    pub fn extract_conversation_project_id(payload: &Value) -> Option<String> {
        let extract_from = |obj: &Value| -> Option<String> {
            let map = obj.as_object()?;
            read_first_nonempty_json_str(obj, &["projectId", "project_id"]).or_else(|| {
                    map.get("project").and_then(|p| read_first_nonempty_json_str(p, &["id", "projectId", "project_id"]))
                }).or_else(|| { ["state", "metadata"].iter().find_map(|k| { map.get(*k).and_then(|sub| read_first_nonempty_json_str(sub, &["projectId", "project_id"])) }) })
        };
        let conv = payload.get("conversation").unwrap_or(payload);
        extract_from(conv).or_else(|| (!std::ptr::eq(conv, payload)).then(|| extract_from(payload)).flatten())
    }

    pub async fn list_projects(&self) -> LokiroResult<Vec<AntigravityProjectInfo>> {
        let cache_key = self.projects_cache_key();
        {
            let guard = projects_cache().read().await;
            if let Some((cached_at, cached)) = guard.get(&cache_key)
                && cached_at.elapsed() < PROJECTS_CACHE_TTL
            {
                return Ok(cached.clone());
            }
        }

        let mut results: Vec<AntigravityProjectInfo> = Vec::new();
        let mut ls_err: Option<String> = None;
        for (service, method, body, parse_fn) in [
            ("product.v1.ProjectService", "ListProjects", json!({}), parse_projects_list_response as fn(&Value) -> Vec<AntigravityProjectInfo>),
            ("product.v1.ConversationService", "ListProjects", json!({}), parse_projects_list_response),
            ("product.v1.ConversationService", "ListConversations", json!({ "pageSize": 100 }), parse_projects_from_conversations_response),
        ] {
            match self.call_connect_method(service, method, &body).await {
                Ok(val) => {
                    results = parse_fn(&val);
                    ls_err = None;
                    break;
                }
                Err((status, msg)) if is_connect_unimplemented_error(status, &msg) => continue,
                Err((_, msg)) => {
                    ls_err = Some(msg);
                    break;
                }
            }
        }
        let mut has_local = false;
        if let Some(ref paths) = self.local_discovery_paths {
            let local = crate::project_discovery::discover_local_antigravity_projects(paths).await;
            if !local.is_empty() {
                has_local = true;
                let mut by_id = HashMap::new();
                for (idx, p) in results.iter().enumerate() {
                    by_id.insert(p.id.clone(), idx);
                }
                for item in local {
                    merge_project_info(&mut by_id, &mut results, item);
                }
            }
        }
        if !has_local
            && let Some(msg) = ls_err
        {
            return Err(LokiroError::Runtime(msg));
        }

        let mut guard = projects_cache().write().await;
        if guard.len() >= PROJECTS_CACHE_MAX_ENTRIES {
            guard.retain(|_, (ts, _)| ts.elapsed() < PROJECTS_CACHE_TTL);
            if guard.len() >= PROJECTS_CACHE_MAX_ENTRIES {
                guard.clear();
            }
        }
        guard.insert(cache_key, (Instant::now(), results.clone()));
        Ok(results)
    }

    pub async fn create_project(&self, name: &str, root_path: &Path) -> LokiroResult<Option<AntigravityProjectInfo>> {
        let normalized_root = normalize_antigravity_project_path(&root_path.to_string_lossy());
        if normalized_root.is_empty() { return Ok(None); }
        let clean_name = name.trim();
        let effective_name = if clean_name.is_empty() { default_workspace_name_from_path(&normalized_root) } else { clean_name.to_string() };
        let body = json!({ "name": effective_name, "displayName": effective_name, "rootPath": normalized_root, "workspacePaths": [normalized_root] });
        match self.call_connect_method("product.v1.ProjectService", "CreateProject", &body).await {
            Ok(val) => {
                let Some(mut info) = parse_project_info(val.get("project").unwrap_or(&val)) else { return Ok(None); };
                if info.workspace_paths.is_empty() { info.workspace_paths.push(normalized_root); }
                projects_cache().write().await.remove(&self.projects_cache_key());
                Ok(Some(info))
            }
            Err((status, msg)) if is_connect_unimplemented_error(status, &msg) => Ok(None), Err((_, msg)) => Err(LokiroError::Runtime(msg)),
        }
    }

    pub async fn resolve_project_for_workspace(&self, workspace_root: &Path, workspace_name: Option<&str>, metadata: &Value) -> LokiroResult<AntigravityProjectResolution> {
        let host_root_path = read_nonempty_json_str(metadata, "host_workspace_root").map(PathBuf::from).or_else(|| self.host_workspace_root.clone());
        let host_root_norm = host_root_path.as_deref().map(|p| resolve_workspace_root_for_comparison(&p.to_string_lossy(), None)).filter(|s| !s.is_empty());

        let resolved_ws_root = resolve_effective_workspace_root(workspace_root, metadata, host_root_norm.as_deref().map(Path::new));
        let ws_key = workspace_path_key(&resolved_ws_root);
        let host_key = host_root_norm.as_deref().map(workspace_path_key);
        let is_host_matched = host_key.as_deref().is_some_and(|hk| !hk.is_empty() && !ws_key.is_empty() && hk == ws_key);
        let is_cross_workspace = host_key.as_deref().is_some_and(|hk| !hk.is_empty() && !ws_key.is_empty() && hk != ws_key);

        let mk_res = |project_id, source: &str, matched_path, mismatch_reason| AntigravityProjectResolution {
            project_id, source: source.to_string(), matched_path, workspace_root: resolved_ws_root.clone(), host_workspace_root: host_root_norm.clone(), mismatch_reason,
        };

        let mut bound_to_codex = false;
        if let Some(explicit_pid) = extract_explicit_project_id(metadata) {
            if is_standalone_antigravity_project_id(&explicit_pid) {
                return Ok(mk_res(None, "standalone_binding", None, None));
            }
            if is_codex_project_id(&explicit_pid) {
                bound_to_codex = true;
            } else {
                let matched = (!resolved_ws_root.is_empty()).then(|| resolved_ws_root.clone());
                return Ok(mk_res(Some(explicit_pid), "workspace_binding", matched, None));
            }
        }

        if is_host_matched && let Some(host_pid) = self.project_id.clone() {
            return Ok(mk_res(Some(host_pid), "host_env_matched", host_root_norm.clone(), None));
        }

        if self.auto_resolve_project && !ws_key.is_empty() {
            if let Ok(projects) = self.list_projects().await {
                for project in projects {
                    if is_standalone_antigravity_project_id(&project.id) || is_codex_project_id(&project.id) { continue; }
                    if let Some(matched_path) = project.workspace_paths.iter().find(|c| antigravity_project_path_matches(&resolved_ws_root, c))
                    { return Ok(mk_res(Some(project.id), "ls_project_match", Some(normalize_antigravity_project_path(matched_path)), None)); }
                }
            }

            if !bound_to_codex {
                let derived_name = workspace_name.map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string).or_else(|| read_nonempty_json_str(metadata, "workspace_name")).unwrap_or_else(|| default_workspace_name_from_path(&resolved_ws_root));
                if let Ok(Some(created)) = self.create_project(&derived_name, Path::new(&resolved_ws_root)).await {
                    return Ok(mk_res(Some(created.id), "ls_project_created", Some(resolved_ws_root.clone()), None));
                }
            }
        }

        if bound_to_codex {
            return Ok(mk_res(None, "codex_binding_standalone", None, None));
        }

        if is_cross_workspace && let Some(host_pid) = self.project_id.clone() {
            let allow_fallback = metadata.get("allow_host_project_fallback").and_then(Value::as_bool).unwrap_or(false);
            let host_display = host_root_norm.as_deref().unwrap_or("<unknown>");
            let reason = format!("Target workspace '{resolved_ws_root}' does not match host Antigravity workspace '{host_display}' (host projectId '{host_pid}')");
            if allow_fallback { return Ok(mk_res(Some(host_pid), "host_fallback_allowed", None, Some(reason))); }
            let strict_require = self.require_bound_project
                || metadata.get("require_antigravity_project").and_then(Value::as_bool).unwrap_or(false);
            if strict_require {
                return Err(LokiroError::Runtime(format!(
                    "Refusing to create Antigravity conversation in mismatched host project: {reason}. \
                     Open '{resolved_ws_root}' in Antigravity so the Language Server registers its project, \
                     or bind `antigravity_project_id` on this Lokiro workspace."
                )));
            }
            return Ok(mk_res(None, "standalone_outside_project", None, None));
        }

        let source = if self.project_id.is_some() { "default_env" } else { "unresolved" };
        Ok(mk_res(self.project_id.clone(), source, None, None))
    }

    pub async fn get_conversation(&self, conversation_id: &str) -> LokiroResult<Value> {
        self.call_service("GetConversation", &json!({ "conversationId": conversation_id })).await.map_err(|(_, msg)| LokiroError::Runtime(msg))
    }

    pub async fn attach_and_wait(
        &self, step_id: String, task_id: String, conversation_id: String, model_hint: Option<String>, events: mpsc::Sender<AdapterEvent>,
    ) -> LokiroResult<ExecutionOutcome> {
        self.attach_and_wait_with_options(step_id, task_id, conversation_id, model_hint, false, events).await
    }

    pub async fn attach_and_wait_with_options(
        &self, step_id: String, task_id: String, conversation_id: String, model_hint: Option<String>, capture_waiting_for_user: bool, events: mpsc::Sender<AdapterEvent>,
    ) -> LokiroResult<ExecutionOutcome> {
        let started_at = Instant::now();
        let initial_resp = self.get_conversation(&conversation_id).await?;
        let mut resolved_model = match Self::extract_conversation_model(&initial_resp) { Some(m) => Some(m), None => read_transcript_actual_model_async(self.brain_dir.clone(), conversation_id.clone(), None).await.and_then(|(m, _)| m) };
        let fallback_hint = model_hint.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string);
        let mut effective_model = resolved_model.clone().or_else(|| fallback_hint.clone()).unwrap_or_else(|| "antigravity".to_string());
        let requested_model = fallback_hint.clone().unwrap_or_else(|| effective_model.clone());

        let initial_conv = initial_resp.get("conversation").cloned().unwrap_or(initial_resp);
        let initial_state = initial_conv.get("state");
        let initial_run_state = initial_state.and_then(|s| s.get("runState")).and_then(Value::as_str).unwrap_or("RUN_STATE_IDLE");
        let initial_summary = initial_state.and_then(|s| read_nonempty_json_str(s, "summary"));

        let (final_conv, waiting_run_state) = if matches!(initial_run_state, "RUN_STATE_CANCELLING" | "RUN_STATE_CANCELLED" | "RUN_STATE_ERROR" | "RUN_STATE_FAILED") {
            let _ = events.send(AdapterEvent::ConversationState {
                    step_id: step_id.clone(), conversation_id: conversation_id.clone(), provider: AgentProvider::Antigravity, model: Some(effective_model), run_state: initial_run_state.to_string(), summary: initial_summary.clone(),
                }).await;
            if matches!(initial_run_state, "RUN_STATE_CANCELLING" | "RUN_STATE_CANCELLED") {
                return Err(LokiroError::Runtime(format!("Antigravity conversation {conversation_id} was cancelled ({initial_run_state})")));
            }
            let detail = extract_state_error_detail(initial_state, initial_summary.as_deref());
            return Err(LokiroError::Runtime(format!("Antigravity conversation {conversation_id} failed ({initial_run_state}){detail}")));
        } else if initial_run_state == "RUN_STATE_IDLE" {
            (initial_conv, None)
        } else {
            let _ = events.send(AdapterEvent::ConversationState {
                    step_id: step_id.clone(), conversation_id: conversation_id.clone(), provider: AgentProvider::Antigravity, model: Some(effective_model.clone()), run_state: initial_run_state.to_string(), summary: initial_summary.clone(),
                }).await;
            match self.poll_conversation_until_done(&step_id, &conversation_id, &requested_model, &mut effective_model, &mut resolved_model, None, initial_summary, true, capture_waiting_for_user, &events).await? {
                PollConversationOutcome::Completed(c) => (c, None),
                PollConversationOutcome::WaitingForUser { conversation, run_state } => (conversation, Some(run_state)),
            }
        };

        let returned_project_id = Self::extract_conversation_project_id(&final_conv);
        let meta = ConversationOutcomeMeta {
            configured_model: fallback_hint, requested_model, effective_model, resolved_model, fallback_tier: None, fallback_used: false, prompt_for_estimate: "",
            project_id: returned_project_id.clone(), project_resolution_source: None, returned_project_id, project_mismatch: false, workspace_root: None,
            host_workspace_root: self.host_workspace_root.as_deref().map(|p| normalize_antigravity_project_path(&p.to_string_lossy())),
            subagent_policy: None, waiting_run_state,
        };
        Ok(self.finalize_conversation_outcome(step_id, &task_id, conversation_id, final_conv, meta, started_at, &events).await)
    }

    #[allow(clippy::too_many_arguments)]
    async fn poll_conversation_until_done(
        &self, step_id: &str, conv_id: &str, requested_model: &str, effective_model: &mut String, resolved_model: &mut Option<String>, initial_update_time: Option<String>,
        initial_summary: Option<String>, mut saw_running: bool, capture_waiting_for_user: bool, events: &mpsc::Sender<AdapterEvent>,
    ) -> LokiroResult<PollConversationOutcome> {
        let (cancel_tx, mut cancel_rx) = oneshot::channel();
        self.cancellations.lock().await.insert(step_id.to_string(), cancel_tx);

        let (mut polls, mut waiting_polls) = (0u32, 0u32);
        let mut last_waiting_state: Option<String> = None;
        let mut last_summary = initial_summary.clone();
        let mut last_raw_summary = initial_summary.clone();
        let mut last_update_time = initial_update_time.clone();
        let mut last_generated_title: Option<String> = None;
        let mut last_activity_transcript_fp: Option<TranscriptFingerprint> =
            read_transcript_fingerprint_async(self.brain_dir.clone(), conv_id.to_string()).await;
        // If model is already known prior to polling, seed `last_transcript_fp` so unchanged
        // transcripts never trigger a file open on poll 1.
        let mut last_transcript_fp: Option<TranscriptFingerprint> = if resolved_model.is_some() {
            last_activity_transcript_fp
        } else {
            None
        };
        let mut last_activity_at = Instant::now();

        let result = loop {
            let sleep_delay = self.next_poll_delay(polls);
            tokio::select! {
                _ = &mut cancel_rx => break Err(LokiroError::Runtime(format!("step {step_id} cancelled (Antigravity conversation {conv_id})"))),
                _ = tokio::time::sleep(sleep_delay) => {
                    polls += 1;
                    let resp = match self.get_conversation(conv_id).await { Ok(v) => v, Err(err) => break Err(err) };
                    let rpc_resolved_model = Self::extract_conversation_model(&resp);
                    let scan_mode = if rpc_resolved_model.is_some() {
                        TranscriptModelScanMode::FingerprintOnly
                    } else if resolved_model.is_some() {
                        TranscriptModelScanMode::IncrementalTailOnly
                    } else {
                        TranscriptModelScanMode::TailThenFull
                    };
                    let transcript_snapshot = poll_transcript_state_async(
                        self.brain_dir.clone(),
                        conv_id.to_string(),
                        last_transcript_fp,
                        scan_mode,
                    ).await;
                    if transcript_snapshot.fingerprint.is_some() {
                        last_transcript_fp = transcript_snapshot.fingerprint;
                    }
                    let current_transcript_fp = transcript_snapshot.fingerprint;
                    let polled_resolved_model = rpc_resolved_model.or(transcript_snapshot.model);
                    let transcript_changed = current_transcript_fp.is_some() && current_transcript_fp != last_activity_transcript_fp;
                    if transcript_changed {
                        last_activity_transcript_fp = current_transcript_fp;
                    }

                    let effective_model_changed = polled_resolved_model.as_deref().is_some_and(|next| next != effective_model.as_str());
                    if let Some(next_model) = polled_resolved_model { *resolved_model = Some(next_model.clone()); *effective_model = next_model; }

                    let conv = resp.get("conversation").cloned().unwrap_or(resp);
                    let state_obj = conv.get("state");
                    let run_state = state_obj.and_then(|s| s.get("runState")).and_then(Value::as_str).unwrap_or("RUN_STATE_IDLE");
                    let current_update_time = state_obj.and_then(|s| s.get("updateTime")).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
                    let current_summary = state_obj.and_then(|s| s.get("summary")).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
                    let current_generated_title = extract_generated_conversation_title(&conv);
                    let title_updated = current_generated_title.is_some() && current_generated_title != last_generated_title;
                    let event_summary = if title_updated { current_generated_title.as_deref() } else { match current_summary { Some(s) if !is_generic_conversation_summary(s) => Some(s), _ => current_generated_title.as_deref().or(current_summary) } };

                    let update_time_progressed = current_update_time.is_some() && current_update_time != last_update_time.as_deref();
                    if update_time_progressed { last_update_time = current_update_time.map(ToString::to_string); }
                    let raw_summary_progressed = current_summary.is_some() && current_summary != last_raw_summary.as_deref();
                    if raw_summary_progressed { last_raw_summary = current_summary.map(ToString::to_string); }

                    let made_progress = update_time_progressed || raw_summary_progressed || title_updated || effective_model_changed || transcript_changed;
                    if made_progress { last_activity_at = Instant::now(); }

                    if run_state == "RUN_STATE_RUNNING" {
                        waiting_polls = 0;
                        last_waiting_state = None;
                        let mut emitted_event = false;
                        if !saw_running || event_summary != last_summary.as_deref() || title_updated || effective_model_changed {
                            if !saw_running {
                                saw_running = true;
                                last_activity_at = Instant::now();
                                let _ = events.send(AdapterEvent::Progress { step_id: step_id.to_string(), percent: Some(60), message: format!("Antigravity conversation {conv_id} ({effective_model}) is running") }).await;
                            } else if effective_model_changed {
                                let _ = events.send(AdapterEvent::Progress { step_id: step_id.to_string(), percent: Some(60), message: format!("Antigravity conversation {conv_id} resolved model {effective_model} (requested {requested_model})") }).await;
                            }
                            last_summary = event_summary.map(ToString::to_string);
                            if current_generated_title.is_some() { last_generated_title = current_generated_title.clone(); }
                            let _ = events.send(AdapterEvent::ConversationState {
                                step_id: step_id.to_string(), conversation_id: conv_id.to_string(), provider: AgentProvider::Antigravity, model: Some(effective_model.clone()), run_state: "RUN_STATE_RUNNING".to_string(), summary: last_summary.clone(),
                            }).await;
                            emitted_event = true;
                        }
                        if !emitted_event && (transcript_changed || update_time_progressed) {
                            let _ = events.send(AdapterEvent::Progress {
                                step_id: step_id.to_string(), percent: Some(65), message: format!("Antigravity conversation {conv_id} active progress detected"),
                            }).await;
                        }
                        if last_activity_at.elapsed() >= self.stall_timeout {
                            let idle_secs = last_activity_at.elapsed().as_secs_f64();
                            let timeout_secs = self.stall_timeout.as_secs_f64();
                            break Err(LokiroError::Runtime(format!(
                                "Antigravity conversation {conv_id} stalled in RUN_STATE_RUNNING with no updateTime, summary, or transcript activity for {idle_secs:.1}s (timeout {timeout_secs:.1}s)"
                            )));
                        }
                        continue;
                    }

                    if matches!(run_state, "RUN_STATE_CANCELLING" | "RUN_STATE_CANCELLED" | "RUN_STATE_ERROR" | "RUN_STATE_FAILED") {
                        let _ = events.send(AdapterEvent::ConversationState {
                            step_id: step_id.to_string(), conversation_id: conv_id.to_string(), provider: AgentProvider::Antigravity, model: Some(effective_model.clone()),
                            run_state: run_state.to_string(), summary: current_summary.map(ToString::to_string),
                        }).await;
                        if matches!(run_state, "RUN_STATE_CANCELLING" | "RUN_STATE_CANCELLED") {
                            break Err(LokiroError::Runtime(format!("Antigravity conversation {conv_id} was cancelled ({run_state})")));
                        }
                        let detail = extract_state_error_detail(state_obj, current_summary);
                        break Err(LokiroError::Runtime(format!("Antigravity conversation {conv_id} failed ({run_state}){detail}")));
                    }

                    if is_waiting_for_user_run_state(run_state) {
                        waiting_polls += 1;
                        if last_waiting_state.as_deref() != Some(run_state) || current_summary != last_summary.as_deref() {
                            if waiting_polls == 1 {
                                let _ = events.send(AdapterEvent::Progress { step_id: step_id.to_string(), percent: Some(85), message: format!("Antigravity conversation {conv_id} entered waiting state {run_state}") }).await;
                            }
                            last_waiting_state = Some(run_state.to_string());
                            last_summary = current_summary.map(ToString::to_string);
                            let _ = events.send(AdapterEvent::ConversationState {
                                step_id: step_id.to_string(), conversation_id: conv_id.to_string(), provider: AgentProvider::Antigravity, model: Some(effective_model.clone()), run_state: run_state.to_string(), summary: last_summary.clone(),
                            }).await;
                        }
                        if waiting_polls >= self.waiting_state_max_polls {
                            if capture_waiting_for_user && is_capturable_waiting_for_user_state(run_state) {
                                let captured_state = run_state.to_string();
                                let _ = events.send(AdapterEvent::Progress {
                                    step_id: step_id.to_string(),
                                    percent: Some(90),
                                    message: format!("Captured Antigravity waiting-for-user state {captured_state} on conversation {conv_id} for dialogue triage"),
                                }).await;
                                break Ok(PollConversationOutcome::WaitingForUser {
                                    conversation: conv,
                                    run_state: captured_state,
                                });
                            }
                            break Err(LokiroError::Runtime(format!("Antigravity conversation {conv_id} stalled in waiting state {run_state} after {waiting_polls} poll(s) waiting for manual user input")));
                        }
                        continue;
                    }

                    waiting_polls = 0;
                    last_waiting_state = None;
                    let update_time_changed = current_update_time.is_some_and(|t| Some(t) != initial_update_time.as_deref());
                    let summary_changed = current_summary.is_some_and(|s| Some(s) != initial_summary.as_deref());

                    if run_state == "RUN_STATE_IDLE" && (saw_running || update_time_changed || summary_changed || polls >= 8) {
                        if effective_model_changed {
                            let _ = events.send(AdapterEvent::Progress { step_id: step_id.to_string(), percent: Some(90), message: format!("Antigravity conversation {conv_id} resolved model {effective_model} (requested {requested_model})") }).await;
                        }
                        break Ok(PollConversationOutcome::Completed(conv));
                    }
                    if run_state == "RUN_STATE_IDLE" && effective_model_changed {
                        let _ = events.send(AdapterEvent::Progress { step_id: step_id.to_string(), percent: Some(45), message: format!("Antigravity conversation {conv_id} resolved model {effective_model} (requested {requested_model})") }).await;
                        let _ = events.send(AdapterEvent::ConversationState {
                            step_id: step_id.to_string(), conversation_id: conv_id.to_string(), provider: AgentProvider::Antigravity, model: Some(effective_model.clone()),
                            run_state: "starting".to_string(), summary: current_summary.map(ToString::to_string),
                        }).await;
                    } else if run_state != "RUN_STATE_IDLE" && last_activity_at.elapsed() >= self.stall_timeout {
                        let idle_secs = last_activity_at.elapsed().as_secs_f64();
                        let timeout_secs = self.stall_timeout.as_secs_f64();
                        break Err(LokiroError::Runtime(format!(
                            "Antigravity conversation {conv_id} stalled in state {run_state} with no activity for {idle_secs:.1}s (timeout {timeout_secs:.1}s)"
                        )));
                    }
                }
            }
        };
        self.cancellations.lock().await.remove(step_id);
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn finalize_conversation_outcome(
        &self, step_id: String, task_id: &str, conv_id: String, final_conv: Value, meta: ConversationOutcomeMeta<'_>, started_at: Instant, events: &mpsc::Sender<AdapterEvent>,
    ) -> ExecutionOutcome {
        let assistant_text = read_transcript_last_assistant_text_async(self.brain_dir.clone(), conv_id.clone()).await;
        let raw_state_summary = final_conv.get("state").and_then(|s| s.get("summary")).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
        let waiting_assistant_text = meta.waiting_run_state.as_ref().map(|_| {
            assistant_text
                .clone()
                .or_else(|| raw_state_summary.filter(|s| !is_generic_conversation_summary(s)).map(ToString::to_string))
                .unwrap_or_default()
        });
        let conv_summary = if let Some(ref waiting_state) = meta.waiting_run_state {
            match (assistant_text.as_deref(), raw_state_summary) {
                (Some(text), _) => text.to_string(),
                (None, Some(s)) => s.to_string(),
                (None, None) => format!("Antigravity conversation {conv_id} waiting for user input ({waiting_state})"),
            }
        } else {
            match (raw_state_summary, assistant_text.as_deref()) {
                (Some(s), Some(text)) if is_generic_conversation_summary(s) => text.to_string(),
                (Some(s), _) => s.to_string(),
                (None, Some(text)) => text.to_string(),
                (None, None) => format!("Antigravity conversation {conv_id} completed task {task_id}"),
            }
        };

        let generated_title = extract_generated_conversation_title(&final_conv);
        let returned_project_id = meta.returned_project_id.clone().or_else(|| Self::extract_conversation_project_id(&final_conv));
        let mut project_mismatch = meta.project_mismatch;
        if !project_mismatch
            && let (Some(expected), Some(actual)) = (meta.project_id.as_deref(), returned_project_id.as_deref())
            && expected != actual
        {
            project_mismatch = true;
            let _ = events.send(AdapterEvent::Progress { step_id: step_id.clone(), percent: Some(95), message: format!("Warning: Antigravity conversation {conv_id} belongs to project '{actual}', expected '{expected}'") }).await;
        }

        let mut telemetry_output = json!({
            "conversation_id": conv_id, "configured_model": meta.configured_model, "requested_model": meta.requested_model, "effective_model": meta.effective_model,
            "resolved_model": meta.resolved_model, "fallback_tier": meta.fallback_tier, "fallback_used": meta.fallback_used, "project_id": meta.project_id,
            "project_resolution_source": meta.project_resolution_source, "returned_project_id": returned_project_id, "project_mismatch": project_mismatch,
            "workspace_root": meta.workspace_root, "host_workspace_root": meta.host_workspace_root, "conversation": final_conv,
        });
        if let Some(obj) = telemetry_output.as_object_mut() {
            if let Some(ref title) = generated_title { obj.insert("generated_title".to_string(), json!(title)); }
            if let Some(ref waiting_state) = meta.waiting_run_state {
                obj.insert("waiting_for_user".to_string(), json!(true));
                obj.insert("waiting_run_state".to_string(), json!(waiting_state));
                obj.insert("assistant_text".to_string(), json!(waiting_assistant_text.as_deref().unwrap_or("")));
            } else if let Some(ref text) = assistant_text {
                obj.insert("assistant_text".to_string(), json!(text));
            }
            if let Some(ref policy) = meta.subagent_policy {
                obj.insert("subagent_assist".to_string(), json!(policy.enabled));
                obj.insert("subagent_max_parallel".to_string(), json!(policy.max_parallel_subagents));
            }
        }

        let usage = finalize_usage_stats(
            extract_usage_from_json(&telemetry_output).or_else(|| extract_usage_from_json(&final_conv)), &meta.effective_model,
            estimate_tokens(meta.prompt_for_estimate) as u64, estimate_tokens(&conv_summary) as u64, started_at.elapsed().as_millis() as u64, None, None, None,
        );
        let final_run_state = meta.waiting_run_state.unwrap_or_else(|| "RUN_STATE_IDLE".to_string());
        let _ = events.send(AdapterEvent::Usage { step_id: step_id.clone(), usage: usage.clone() }).await;
        let _ = events.send(AdapterEvent::ConversationState {
            step_id: step_id.clone(), conversation_id: conv_id, provider: AgentProvider::Antigravity, model: Some(meta.effective_model), run_state: final_run_state, summary: Some(conv_summary.clone()),
        }).await;
        let _ = events.send(AdapterEvent::Completed { step_id: step_id.clone(), summary: conv_summary.clone(), raw_output: Some(telemetry_output.clone()) }).await;

        ExecutionOutcome { step_id, summary: conv_summary, changed_files: Vec::new(), raw_output: Some(telemetry_output), usage: Some(usage), completed_at: Utc::now() }
    }

    pub async fn list_models(
        &self,
        force_refresh: bool,
    ) -> LokiroResult<crate::antigravity_models::AntigravityModelCatalog> {
        Ok(crate::antigravity_models::discover_antigravity_models(
            Some(self.base_url.as_str()),
            Some(self.csrf_token.as_str()),
            self.local_discovery_paths.as_ref(),
            force_refresh,
        )
        .await)
    }

    async fn call_service(&self, method: &str, body: &Value) -> Result<Value, (StatusCode, String)> {
        self.call_connect_method("product.v1.ConversationService", method, body).await
    }

    pub async fn call_connect_method(&self, service: &str, method: &str, body: &Value) -> Result<Value, (StatusCode, String)> {
        let url = format!("{}/{service}/{method}", self.base_url);
        let short_service = service.rsplit('.').next().unwrap_or(service);
        let resp = self.client.post(&url).header("Content-Type", "application/json").header("Connect-Protocol-Version", "1").header("x-antigravity-csrf-token", &self.csrf_token).json(body).send().await.map_err(|err| {
                let suffix = if err.is_connect() {
                    " (local Antigravity Language Server unreachable; if Antigravity restarted, restart lokiro serve to refresh ANTIGRAVITY_LS_ADDRESS/ANTIGRAVITY_CSRF_TOKEN)"
                } else { "" };
                (StatusCode::BAD_GATEWAY, format!("{short_service}/{method} request failed: {err}{suffix}"))
            })?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() { return Err((status, format!("{short_service}/{method} HTTP {status}: {text}"))); }
        serde_json::from_str::<Value>(&text).map_err(|err| (StatusCode::BAD_GATEWAY, format!("{short_service}/{method} invalid JSON: {err}")))
    }
}

enum PollConversationOutcome {
    Completed(Value),
    WaitingForUser { conversation: Value, run_state: String },
}

struct ConversationOutcomeMeta<'a> {
    configured_model: Option<String>, requested_model: String, effective_model: String, resolved_model: Option<String>, fallback_tier: Option<String>, fallback_used: bool,
    prompt_for_estimate: &'a str, project_id: Option<String>, project_resolution_source: Option<String>, returned_project_id: Option<String>, project_mismatch: bool, workspace_root: Option<String>, host_workspace_root: Option<String>,
    subagent_policy: Option<SubagentAssistPolicy>, waiting_run_state: Option<String>,
}

impl RuntimeAdapter for AntigravityConversationAdapter {
    fn name(&self) -> &'static str { "antigravity-conversation" }
    fn provider(&self) -> AgentProvider { AgentProvider::Antigravity }
    fn transport(&self) -> AgentTransport { AgentTransport::AntigravityConversation }
    fn health_check(&self) -> BoxFuture<'_, LokiroResult<RuntimeHealth>> { Box::pin(async { Ok(detect_local_runtimes().await) }) }

    fn execute(&self, ctx: ExecutionContext, events: mpsc::Sender<AdapterEvent>) -> BoxFuture<'_, LokiroResult<ExecutionOutcome>> {
        let adapter = self.clone();
        Box::pin(async move {
            let step_id = ctx.step_id.clone();
            let _ = events.send(AdapterEvent::Started { step_id: step_id.clone(), provider: AgentProvider::Antigravity, transport: AgentTransport::AntigravityConversation }).await;

            let ws_short = lokiro_core::short_id(ctx.workspace_id.trim());
            let force_title = ctx.metadata.get("force_conversation_title").and_then(Value::as_bool).unwrap_or(false);
            let explicit_title = force_title.then(|| read_nonempty_json_str(&ctx.metadata, "conversation_title")).flatten().map(|s| compact_fallback_conversation_title(&s)).filter(|s| !s.is_empty());

            let prefer_cache_stable = adapter.prefer_cache_stable_model
                || ctx.metadata.get("prefer_cache_stable_model").and_then(Value::as_bool).unwrap_or(false);
            let resolution = if prefer_cache_stable {
                Self::resolve_cache_stable_model(ctx.model.as_deref(), ctx.effort)
            } else { Self::resolve_model_with_effort(ctx.model.as_deref(), ctx.effort) };
            let requested_model = resolution.request_model.clone();
            let fallback_tier = resolution.fallback_tier.as_str().to_string();

            let subagent_policy = ctx.subagent_policy();
            let subagent_tag = if subagent_policy.enabled { "subagents-enabled" } else { "subagents-disabled" };
            let mut tags = vec!["lokiro".into(), "automated".into(), format!("workspace:{ws_short}"), subagent_tag.into()];
            if let Some(extra_tags) = ctx.metadata.get("conversation_tags").and_then(Value::as_array) {
                for t in extra_tags.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                    if !tags.iter().any(|existing| existing == t) { tags.push(t.to_string()); }
                }
            }

            let ws_label = read_nonempty_json_str(&ctx.metadata, "workspace_name").or_else(|| ctx.workspace_root.file_name().and_then(|s| s.to_str()).map(str::trim).filter(|s| !s.is_empty() && *s != "." && *s != "..").map(ToString::to_string)).unwrap_or_else(|| ws_short.clone());

            let project_resolution = adapter.resolve_project_for_workspace(&ctx.workspace_root, Some(ws_label.as_str()), &ctx.metadata).await?;
            let capture_waiting_for_user = ctx.capture_waiting_for_user();

            let mut fallback_prompt_enrichment: Option<String> = None;
            if let Some(SessionContinuation::Resume { session_id }) = ctx.session_continuation.as_ref() {
                let prior_conv_id = session_id.trim();
                if !prior_conv_id.is_empty() {
                    let resume_started_at = Instant::now();
                    match adapter.get_conversation(prior_conv_id).await {
                        Ok(prior_resp) => {
                            let prior_conv = prior_resp.get("conversation").cloned().unwrap_or_else(|| prior_resp.clone());
                            let prior_state = prior_conv.get("state");
                            let prior_run_state = prior_state
                                .and_then(|s| s.get("runState"))
                                .and_then(Value::as_str)
                                .unwrap_or("RUN_STATE_IDLE");
                            let prior_update_time = prior_state
                                .and_then(|s| s.get("updateTime"))
                                .and_then(Value::as_str)
                                .map(ToString::to_string);
                            let prior_summary = prior_state.and_then(|s| read_nonempty_json_str(s, "summary"));
                            let mut resolved_model = match Self::extract_conversation_model(&prior_resp) {
                                Some(m) => Some(m),
                                None => read_transcript_actual_model_async(adapter.brain_dir.clone(), prior_conv_id.to_string(), None)
                                    .await
                                    .and_then(|(m, _)| m),
                            };
                            let mut effective_model = resolved_model.clone().unwrap_or_else(|| requested_model.clone());
                            let returned_project_id_initial = Self::extract_conversation_project_id(&prior_resp);

                            if prior_run_state == "RUN_STATE_RUNNING" {
                                let _ = events.send(AdapterEvent::Progress {
                                    step_id: step_id.clone(),
                                    percent: Some(35),
                                    message: format!("Re-attaching to active Antigravity conversation {prior_conv_id} ({effective_model})"),
                                }).await;
                                let _ = events.send(AdapterEvent::ConversationState {
                                    step_id: step_id.clone(),
                                    conversation_id: prior_conv_id.to_string(),
                                    provider: AgentProvider::Antigravity,
                                    model: Some(effective_model.clone()),
                                    run_state: "RUN_STATE_RUNNING".to_string(),
                                    summary: prior_summary.clone(),
                                }).await;

                                let (final_conv, waiting_run_state) = match adapter.poll_conversation_until_done(
                                    &step_id,
                                    prior_conv_id,
                                    &requested_model,
                                    &mut effective_model,
                                    &mut resolved_model,
                                    prior_update_time,
                                    prior_summary,
                                    true,
                                    capture_waiting_for_user,
                                    &events,
                                ).await? {
                                    PollConversationOutcome::Completed(c) => (c, None),
                                    PollConversationOutcome::WaitingForUser { conversation, run_state } => (conversation, Some(run_state)),
                                };

                                let returned_project_id = Self::extract_conversation_project_id(&final_conv).or(returned_project_id_initial);
                                let meta = ConversationOutcomeMeta {
                                    configured_model: resolution.configured_model,
                                    requested_model,
                                    effective_model,
                                    resolved_model,
                                    fallback_tier: Some(fallback_tier),
                                    fallback_used: false,
                                    prompt_for_estimate: &ctx.prompt,
                                    project_id: project_resolution.project_id,
                                    project_resolution_source: Some(project_resolution.source),
                                    returned_project_id,
                                    project_mismatch: false,
                                    workspace_root: (!project_resolution.workspace_root.is_empty()).then_some(project_resolution.workspace_root),
                                    host_workspace_root: project_resolution.host_workspace_root,
                                    subagent_policy: Some(subagent_policy.clone()),
                                    waiting_run_state,
                                };
                                return Ok(adapter.finalize_conversation_outcome(step_id, &ctx.task.id, prior_conv_id.to_string(), final_conv, meta, resume_started_at, &events).await);
                            } else {
                                let _ = events.send(AdapterEvent::Progress {
                                    step_id: step_id.clone(),
                                    percent: Some(20),
                                    message: format!("Prior Antigravity conversation {prior_conv_id} is in state {prior_run_state}; starting continuation conversation with prior context"),
                                }).await;
                                fallback_prompt_enrichment = build_prior_conversation_fallback_context(
                                    adapter.brain_dir.clone(),
                                    prior_conv_id,
                                    prior_summary.as_deref(),
                                    &ctx.conversation_history,
                                    &ctx.metadata,
                                    Some(&ctx.working_dir),
                                ).await;
                            }
                        }
                        Err(err) => {
                            let _ = events.send(AdapterEvent::Progress {
                                step_id: step_id.clone(),
                                percent: Some(20),
                                message: format!("Could not query prior Antigravity conversation {prior_conv_id} ({err}); falling back to CreateConversation with prior transcript context"),
                            }).await;
                            fallback_prompt_enrichment = build_prior_conversation_fallback_context(
                                adapter.brain_dir.clone(),
                                prior_conv_id,
                                None,
                                &ctx.conversation_history,
                                &ctx.metadata,
                                Some(&ctx.working_dir),
                            ).await;
                        }
                    }
                }
            }

            let base_prompt_for_create = if ctx.session_continuation.is_some() {
                read_nonempty_json_str(&ctx.metadata, "fallback_full_prompt").unwrap_or_else(|| ctx.prompt.clone())
            } else {
                ctx.prompt.clone()
            };
            let mut effective_prompt = Self::compose_prompt_with_system_prefix(ctx.system_prompt.as_deref(), &base_prompt_for_create);
            if let Some(enrichment) = fallback_prompt_enrichment.as_deref().filter(|s| !s.trim().is_empty()) {
                if !effective_prompt.is_empty() { effective_prompt.push_str("\n\n"); }
                effective_prompt.push_str(enrichment);
            }

            let mut create_body = json!({ "model": requested_model, "tags": tags, "prompt": [{ "text": effective_prompt }] });
            if let Some(ref title) = explicit_title { create_body["title"] = json!(title); }
            if let Some(pid) = project_resolution.project_id.as_deref() { create_body["projectId"] = json!(pid); }

            let fallback_title_source = read_nonempty_json_str(&ctx.metadata, "conversation_title").unwrap_or_else(|| ctx.task.title.clone());
            let started_at = Instant::now();
            let (created, sent_model, fallback_used) = adapter
                .create_with_model_fallbacks(
                    &mut create_body,
                    &fallback_title_source,
                    &requested_model,
                    resolution.fallback_tier,
                )
                .await?;

            let conv_obj = created.get("conversation");
            let conv_id = conv_obj.and_then(|c| c.get("id")).and_then(Value::as_str).ok_or_else(|| LokiroError::Runtime("ConversationService/CreateConversation response missing conversation.id".into()))?
                .to_string();
            let state = conv_obj.and_then(|c| c.get("state"));
            let initial_update_time = state.and_then(|s| s.get("updateTime")).and_then(Value::as_str).map(ToString::to_string);
            let initial_summary = state.and_then(|s| read_nonempty_json_str(s, "summary"));
            let initial_event_summary = extract_generated_conversation_title(&created).or_else(|| initial_summary.clone());
            let initial_run_state = state.and_then(|s| s.get("runState")).and_then(Value::as_str).unwrap_or("starting");

            let mut resolved_model = Self::extract_conversation_model(&created);
            let mut effective_model = resolved_model.clone().unwrap_or_else(|| sent_model.clone());
            let progress_msg = match (fallback_used, resolved_model.as_deref()) {
                (true, Some(r)) if r != sent_model => format!("Started Antigravity conversation {conv_id} with model {effective_model} (fallback from {requested_model} via tier {sent_model}; resolved {r})"),
                (true, _) => format!("Started Antigravity conversation {conv_id} with model {effective_model} (fallback from {requested_model})"),
                (false, Some(r)) if r != requested_model => format!("Started Antigravity conversation {conv_id} with model {effective_model} (requested {requested_model}; resolved {r})"),
                _ => format!("Started Antigravity conversation {conv_id} with model {effective_model}"),
            };
            let _ = events.send(AdapterEvent::Progress { step_id: step_id.clone(), percent: Some(30), message: progress_msg }).await;

            let returned_project_id_initial = Self::extract_conversation_project_id(&created);
            let is_cross_workspace = project_resolution.host_workspace_root.as_deref().map(workspace_path_key).is_some_and(|hk| {
                let wk = workspace_path_key(&project_resolution.workspace_root);
                !hk.is_empty() && !wk.is_empty() && hk != wk
            });
            let mut project_mismatch = project_resolution.mismatch_reason.is_some();
            let mut mismatch_detail = project_resolution.mismatch_reason.clone();
            if let Some(ref actual_pid) = returned_project_id_initial {
                if let Some(expected_pid) = project_resolution.project_id.as_deref() {
                    if actual_pid != expected_pid {
                        project_mismatch = true;
                        mismatch_detail = Some(format!("Antigravity conversation {conv_id} was created in project '{actual_pid}', expected '{expected_pid}' for workspace '{}'", project_resolution.workspace_root));
                    }
                } else if is_cross_workspace && adapter.project_id.as_deref() == Some(actual_pid.as_str()) {
                    project_mismatch = true;
                    mismatch_detail = Some(format!("Antigravity conversation {conv_id} for non-host workspace '{}' landed in host project '{actual_pid}'", project_resolution.workspace_root));
                }
            }
            if project_mismatch {
                let warn_msg = mismatch_detail.unwrap_or_else(|| format!("Warning: Antigravity conversation {conv_id} project mismatch for workspace '{}'", project_resolution.workspace_root));
                let _ = events.send(AdapterEvent::Progress { step_id: step_id.clone(), percent: Some(32), message: format!("Warning: {warn_msg}") }).await;
            }

            let _ = events.send(AdapterEvent::ConversationState {
                step_id: step_id.clone(), conversation_id: conv_id.clone(), provider: AgentProvider::Antigravity, model: Some(effective_model.clone()),
                run_state: if initial_run_state == "RUN_STATE_RUNNING" { "RUN_STATE_RUNNING" } else { "starting" }.to_string(), summary: initial_event_summary,
            }).await;

            let (final_conv, waiting_run_state) = match adapter.poll_conversation_until_done(
                &step_id,
                &conv_id,
                &requested_model,
                &mut effective_model,
                &mut resolved_model,
                initial_update_time,
                initial_summary,
                initial_run_state == "RUN_STATE_RUNNING",
                capture_waiting_for_user,
                &events,
            ).await? {
                PollConversationOutcome::Completed(c) => (c, None),
                PollConversationOutcome::WaitingForUser { conversation, run_state } => (conversation, Some(run_state)),
            };

            let returned_project_id = Self::extract_conversation_project_id(&final_conv).or(returned_project_id_initial);
            if !project_mismatch
                && let Some(ref actual_pid) = returned_project_id
                && is_cross_workspace
                && project_resolution.source != "workspace_binding"
                && adapter.project_id.as_deref() == Some(actual_pid.as_str())
            {
                project_mismatch = true;
                let _ = events.send(AdapterEvent::Progress {
                    step_id: step_id.clone(), percent: Some(95), message: format!("Warning: Antigravity conversation {conv_id} for non-host workspace '{}' belongs to host project '{actual_pid}'", project_resolution.workspace_root),
                }).await;
            }

            let meta = ConversationOutcomeMeta {
                configured_model: resolution.configured_model, requested_model, effective_model, resolved_model, fallback_tier: Some(fallback_tier), fallback_used, prompt_for_estimate: &effective_prompt,
                project_id: project_resolution.project_id, project_resolution_source: Some(project_resolution.source), returned_project_id, project_mismatch,
                workspace_root: (!project_resolution.workspace_root.is_empty()).then_some(project_resolution.workspace_root), host_workspace_root: project_resolution.host_workspace_root,
                subagent_policy: Some(subagent_policy), waiting_run_state,
            };
            Ok(adapter.finalize_conversation_outcome(step_id, &ctx.task.id, conv_id, final_conv, meta, started_at, &events).await)
        })
    }

    fn cancel(&self, step_id: &str) -> BoxFuture<'_, LokiroResult<()>> {
        let step_id = step_id.to_string();
        Box::pin(async move { if let Some(tx) = self.cancellations.lock().await.remove(&step_id) { let _ = tx.send(()); } Ok(()) })
    }
}

impl AntigravityConversationAdapter {
    async fn create_with_title_retry(&self, create_body: &mut Value, fallback_title_source: &str) -> Result<Value, (StatusCode, String)> {
        match self.call_service("CreateConversation", create_body).await {
            Ok(v) => Ok(v),
            Err((status, msg)) if create_body.get("title").is_none() && is_title_required_create_error(status, &msg) => {
                create_body["title"] = json!(compact_fallback_conversation_title(fallback_title_source));
                self.call_service("CreateConversation", create_body).await
            }
            Err(e) => Err(e),
        }
    }

    async fn create_with_model_fallbacks(
        &self,
        create_body: &mut Value,
        fallback_title_source: &str,
        requested_model: &str,
        fallback_tier: AntigravityModelTier,
    ) -> LokiroResult<(Value, String, bool)> {
        let fallback_tier_str = fallback_tier.as_str().to_string();
        let mut fallback_candidates = Vec::new();
        let req_lower = requested_model.to_ascii_lowercase();
        if has_model_segment(&req_lower, "orchestrator") {
            let stable_candidate = Self::resolve_cache_stable_model(Some(requested_model), None).request_model;
            if stable_candidate != requested_model
                && stable_candidate != fallback_tier_str
                && !fallback_candidates.contains(&stable_candidate)
            {
                fallback_candidates.push(stable_candidate);
            }
        }
        if fallback_tier == AntigravityModelTier::Pro
            && requested_model != FALLBACK_ANTIGRAVITY_NEON_MODEL
            && requested_model != fallback_tier_str
            && !fallback_candidates.iter().any(|c| c == FALLBACK_ANTIGRAVITY_NEON_MODEL)
        {
            fallback_candidates.push(FALLBACK_ANTIGRAVITY_NEON_MODEL.to_string());
        }
        if requested_model != fallback_tier_str && !fallback_candidates.contains(&fallback_tier_str) {
            fallback_candidates.push(fallback_tier_str);
        }

        let mut sent_model = requested_model.to_string();
        let mut fallback_used = false;
        match self.create_with_title_retry(create_body, fallback_title_source).await {
            Ok(v) => Ok((v, sent_model, fallback_used)),
            Err((mut last_status, mut last_err)) => {
                for candidate in fallback_candidates {
                    if !matches!(
                        last_status,
                        StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND | StatusCode::UNPROCESSABLE_ENTITY
                    ) {
                        break;
                    }
                    create_body["model"] = json!(candidate);
                    sent_model = candidate;
                    fallback_used = true;
                    match self.create_with_title_retry(create_body, fallback_title_source).await {
                        Ok(v) => return Ok((v, sent_model, fallback_used)),
                        Err((st, msg)) => {
                            last_status = st;
                            last_err = msg;
                        }
                    }
                }
                Err(LokiroError::Runtime(last_err))
            }
        }
    }
}

const MODEL_KEYS: &[&str] = &[
    "resolvedModel", "resolved_model", "effectiveModel", "effective_model", "actualModel", "actual_model", "activeModel", "active_model",
    "currentModel", "current_model", "selectedModel", "selected_model", "modelId", "model_id", "modelName", "model_name", "model",
];

fn read_model_value(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => { let t = s.trim(); (!t.is_empty()).then(|| t.to_string()) }
        Value::Object(map) => MODEL_KEYS.iter().chain(["id", "name"].iter()).find_map(|k| map.get(*k).and_then(read_model_value)), _ => None,
    }
}

fn extract_model_from_container(obj: &Value) -> Option<String> {
    let map = obj.as_object()?;
    MODEL_KEYS.iter().find_map(|k| map.get(*k).and_then(read_model_value)).or_else(|| { ["modelConfig", "model_config", "cascadeConfig", "cascade_config", "config", "metadata"].iter().find_map(|k| map.get(*k).and_then(extract_model_from_container)) })
}

type TranscriptFingerprint = (u64, Option<SystemTime>);
const TRANSCRIPT_TAIL_BYTES: u64 = 64 * 1024;
const MAX_TRANSCRIPT_ASSISTANT_TEXT_BYTES: usize = 4 * 1024;
const MAX_TRANSCRIPT_FULL_FALLBACK_BYTES: u64 = 512 * 1024;
const DEFAULT_WAITING_STATE_MAX_POLLS: u32 = 3;
const DEFAULT_ANTIGRAVITY_STALL_TIMEOUT_SECS: u64 = 900;
const FALLBACK_CONVERSATION_TITLE_MAX_UNITS: usize = 44;

fn default_stall_timeout_from_env() -> Duration {
    std::env::var("LOKIRO_ANTIGRAVITY_STALL_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&secs| secs > 0)
        .map(Duration::from_secs)
        .unwrap_or_else(|| Duration::from_secs(DEFAULT_ANTIGRAVITY_STALL_TIMEOUT_SECS))
}

const DEFAULT_FALLBACK_HISTORY_TOKEN_BUDGET: usize = 1_500;
const DEFAULT_FALLBACK_INCREMENTAL_TOKEN_BUDGET: usize = 800;

fn extract_incremental_dialogue_context(metadata: &Value, max_tokens: usize) -> Option<String> {
    if max_tokens == 0 {
        return None;
    }
    let mut blocks: Vec<String> = Vec::new();
    if let Some(notes_val) = metadata.get(METADATA_INCREMENTAL_DIALOGUE_NOTES) {
        if let Ok(notes) = serde_json::from_value::<Vec<IncrementalDialogueNote>>(notes_val.clone()) {
            let rendered = render_incremental_dialogue_notes(&notes, max_tokens);
            if !rendered.trim().is_empty() {
                blocks.push(rendered);
            }
        } else if let Some(arr) = notes_val.as_array() {
            let lines: Vec<String> = arr
                .iter()
                .filter_map(|item| match item {
                    Value::String(s) => {
                        let t = s.trim();
                        (!t.is_empty()).then(|| format!("- {t}"))
                    }
                    Value::Object(_) => read_first_nonempty_json_str(item, &["content", "note", "text"])
                        .map(|t| format!("- {t}")),
                    _ => None,
                })
                .collect();
            if !lines.is_empty() {
                blocks.push(lines.join("\n"));
            }
        } else if let Some(s) = notes_val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            blocks.push(format!("- {s}"));
        }
    }

    if let Some(inc_val) = metadata.get("incremental_context") {
        match inc_val {
            Value::String(s) => {
                let t = s.trim();
                if !t.is_empty() && !blocks.iter().any(|b| b.contains(t)) {
                    blocks.push(t.to_string());
                }
            }
            Value::Array(arr) => {
                let lines: Vec<String> = arr
                    .iter()
                    .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
                    .map(|s| format!("- {s}"))
                    .collect();
                if !lines.is_empty() {
                    blocks.push(lines.join("\n"));
                }
            }
            _ => {}
        }
    }

    if blocks.is_empty() {
        return None;
    }
    let combined = blocks.join("\n");
    let bounded = truncate_to_token_budget(&combined, max_tokens);
    (!bounded.trim().is_empty()).then_some(bounded)
}

/// Formats bounded fallback context when a sequential single-window Antigravity conversation
/// continues via `CreateConversation`, preserving the prior assistant excerpt, token-capped
/// `conversation_history` turns, incremental dialogue notes, and worktree switch context.
pub fn format_prior_conversation_fallback_context(
    prior_conv_id: &str,
    prior_excerpt: Option<&str>,
    conversation_history: &[ConversationTurn],
    metadata: &Value,
    current_working_dir: Option<&Path>,
) -> Option<String> {
    let history_budget = metadata
        .get("fallback_history_token_budget")
        .and_then(Value::as_u64)
        .map(|v| (v as usize).clamp(64, 8_192))
        .unwrap_or(DEFAULT_FALLBACK_HISTORY_TOKEN_BUDGET);
    let incremental_budget = metadata
        .get("fallback_incremental_token_budget")
        .and_then(Value::as_u64)
        .map(|v| (v as usize).clamp(64, 4_096))
        .unwrap_or(DEFAULT_FALLBACK_INCREMENTAL_TOKEN_BUDGET);

    let mut sections: Vec<String> = Vec::new();
    if let Some(excerpt) = prior_excerpt.map(str::trim).filter(|s| !s.is_empty()) {
        sections.push(format!(
            "The prior Antigravity conversation could not be continued in-place. Last assistant update from `{prior_conv_id}`:\n{excerpt}"
        ));
    }

    if !conversation_history.is_empty() {
        let compacted = compact_gemini_conversation_history(conversation_history, history_budget);
        let turn_lines: Vec<String> = compacted
            .iter()
            .filter_map(|t| {
                let text = t.text.trim();
                if text.is_empty() {
                    return None;
                }
                let role = if t.role.trim().is_empty() { "user" } else { t.role.trim() };
                Some(format!("- [{role}] {text}"))
            })
            .collect();
        if !turn_lines.is_empty() {
            let rendered_turns = truncate_to_token_budget(&turn_lines.join("\n"), history_budget);
            if !rendered_turns.trim().is_empty() {
                sections.push(format!("### Recent Conversation Turns\n{rendered_turns}"));
            }
        }
    }

    if let Some(inc_block) = extract_incremental_dialogue_context(metadata, incremental_budget) {
        sections.push(format!("### Incremental Dialogue Context\n{inc_block}"));
    }

    if let (Some(prev_raw), Some(curr_path)) = (
        read_nonempty_json_str(metadata, METADATA_PREVIOUS_WORKING_DIR),
        current_working_dir,
    ) {
        let prev_norm = normalize_workspace_root_path(&prev_raw);
        let curr_norm = normalize_workspace_root_path(&curr_path.to_string_lossy());
        if !prev_norm.is_empty()
            && !curr_norm.is_empty()
            && workspace_path_key(&prev_norm) != workspace_path_key(&curr_norm)
        {
            sections.push(format!(
                "### Working Directory Switch\n- Previous working directory: `{prev_norm}`\n- Current working directory: `{curr_norm}`"
            ));
        }
    }

    if sections.is_empty() {
        return None;
    }

    Some(format!(
        "## Prior Conversation Resume Context (`{prior_conv_id}`)\n{}",
        sections.join("\n\n")
    ))
}

async fn build_prior_conversation_fallback_context(
    brain_dir: Option<PathBuf>,
    prior_conv_id: &str,
    prior_state_summary: Option<&str>,
    conversation_history: &[ConversationTurn],
    metadata: &Value,
    current_working_dir: Option<&Path>,
) -> Option<String> {
    let transcript_excerpt = read_transcript_last_assistant_text_async(brain_dir, prior_conv_id.to_string()).await;
    let fallback_summary = prior_state_summary
        .map(str::trim)
        .filter(|s| !s.is_empty() && !is_generic_conversation_summary(s))
        .map(ToString::to_string);
    let excerpt = transcript_excerpt.or(fallback_summary);
    format_prior_conversation_fallback_context(
        prior_conv_id,
        excerpt.as_deref(),
        conversation_history,
        metadata,
        current_working_dir,
    )
}

fn is_capturable_waiting_for_user_state(run_state: &str) -> bool {
    matches!(
        run_state,
        "RUN_STATE_WAITING_FOR_USER" | "RUN_STATE_AWAITING_INPUT" | "RUN_STATE_INPUT_REQUIRED"
    )
}

fn is_waiting_for_user_run_state(run_state: &str) -> bool {
    is_capturable_waiting_for_user_state(run_state)
        || matches!(run_state, "RUN_STATE_WAITING" | "RUN_STATE_PAUSED")
}

fn extract_state_error_detail(state_obj: Option<&Value>, current_summary: Option<&str>) -> String {
    let msg = state_obj.and_then(|s| {
            s.get("error").or_else(|| s.get("errorMessage")).or_else(|| s.get("error_message")).or_else(|| s.get("message"))
        }).and_then(|v| match v {
            Value::String(s) => Some(s.trim()), Value::Object(map) => map.get("message").and_then(Value::as_str).map(str::trim), _ => None,
        }).filter(|s| !s.is_empty()).or(current_summary);
    msg.map(|detail| format!(": {detail}")).unwrap_or_default()
}

fn char_display_width(ch: char) -> usize {
    match ch as u32 { 0x1100..=0x115F | 0x2E80..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFE10..=0xFE6F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x20000..=0x2FA1F => 2, _ => 1 }
}

fn display_width(s: &str) -> usize { s.chars().map(char_display_width).sum() }

fn strip_templated_title_prefixes(raw: &str) -> String {
    let mut current = raw.trim().to_string();
    loop {
        let lower = current.to_ascii_lowercase();
        let next = if let Some(rest_after_open) = current.strip_prefix('[') && let Some(close_idx) = rest_after_open.find(']')
        {
            let tail = rest_after_open[close_idx + 1..].trim_start();
            let tl = tail.to_ascii_lowercase();
            (tl.starts_with("lokiro:") || tl.starts_with("lokiro：") || tl.starts_with("lokiro shared") || tl.starts_with("summarize approval:")).then(|| tail.to_string())
        } else if lower.starts_with("lokiro shared")
            && let Some(colon_idx) = current.find([':', '：'])
            && current[..colon_idx].len() <= 48
        {
            let delim_len = current[colon_idx..].chars().next().map(char::len_utf8).unwrap_or(1);
            Some(current[colon_idx + delim_len..].trim_start().to_string())
        } else { ["lokiro:", "lokiro：", "summarize approval:"].iter().find_map(|pfx| { lower.starts_with(pfx).then(|| current[pfx.len()..].trim_start().to_string()) }) };
        match next { Some(stripped) if stripped != current => current = stripped, _ => break }
    }
    current
}

pub fn compact_fallback_conversation_title(raw: &str) -> String {
    let first_line = raw.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let collapsed = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    let cleaned = strip_templated_title_prefixes(&collapsed);
    let cleaned = cleaned.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '“' | '”')).trim();
    if cleaned.is_empty() { return "Lokiro Task".to_string(); }
    if display_width(cleaned) <= FALLBACK_CONVERSATION_TITLE_MAX_UNITS { return cleaned.to_string(); }

    let max_units = FALLBACK_CONVERSATION_TITLE_MAX_UNITS;
    let min_clause_units = max_units * 40 / 100;
    let (mut units, mut budget_end) = (0usize, 0usize);
    let (mut sentence_cut, mut pause_cut, mut word_cut, mut prev_char) = (None, None, None, None);

    for (idx, ch) in cleaned.char_indices() {
        let w = char_display_width(ch);
        if units + w > max_units { break; }
        units += w;
        let next_idx = idx + ch.len_utf8();
        if units <= max_units.saturating_sub(1) { budget_end = next_idx; }
        if units >= min_clause_units {
            if matches!(ch, '。' | '！' | '？' | '；' | ';')
                || (matches!(ch, '.' | '!' | '?') && cleaned[next_idx..].starts_with(char::is_whitespace))
            { sentence_cut = Some(idx); } else if matches!(ch, '，' | '、' | ',' | '：' | ':' | '—' | '–') {
                pause_cut = Some(idx);
            } else if ch.is_whitespace() && prev_char.is_some_and(|p: char| !p.is_whitespace()) { word_cut = Some(idx); }
        }
        prev_char = Some(ch);
    }

    fn trim_punct(s: &str) -> &str {
        s.trim().trim_end_matches([',', '.', ';', ':', '-', '—', '–', '，', '。', '；', '：', '、']).trim()
    }

    if let Some(cut) = sentence_cut.or(pause_cut) {
        let candidate = trim_punct(&cleaned[..cut]);
        if !candidate.is_empty() { return candidate.to_string(); }
    }

    let mut slice = &cleaned[..budget_end];
    if let Some(next_ch) = cleaned[budget_end..].chars().next()
        && next_ch.is_ascii_alphanumeric()
        && let Some(wc) = word_cut
        && wc <= budget_end
    { slice = &cleaned[..wc]; }
    let trimmed = trim_punct(slice);
    if trimmed.is_empty() { "Lokiro Task".to_string() } else { format!("{trimmed}…") }
}

fn is_title_required_create_error(status: StatusCode, err_msg: &str) -> bool {
    if !matches!(status, StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY) { return false; }
    let lower = err_msg.to_ascii_lowercase();
    lower.contains("title")
        && ["required", "missing", "empty", "blank", "must", "invalid"].iter().any(|k| lower.contains(k))
}

fn is_generic_conversation_summary(summary: &str) -> bool {
    let lower = summary.trim().to_ascii_lowercase();
    if lower.is_empty()
        || matches!(lower.as_str(), "new conversation" | "untitled" | "untitled conversation" | "conversation" | "antigravity conversation" | "running" | "starting" | "idle")
        || ["antigravity conversation ", "lokiro ", "lokiro:", "lokiro："].iter().any(|p| lower.starts_with(p))
    { return true; }
    if let Some(rest) = lower.strip_prefix('[') && let Some((_, tail)) = rest.split_once(']')
    { let tail = tail.trim_start(); if ["lokiro:", "lokiro：", "lokiro "].iter().any(|p| tail.starts_with(p)) { return true; } }
    false
}

fn is_non_title_status_text(candidate: &str) -> bool {
    let trimmed = candidate.trim();
    if trimmed.is_empty() || trimmed.contains(['\n', '\r']) || is_generic_conversation_summary(trimmed) { return true; }
    let lower = trimmed.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "done" | "completed" | "complete" | "decomposed" | "finished" | "success" | "succeeded" | "ok" | "error" | "failed" | "cancelled" | "canceled"
    ) || ["{", "[", "```", "http://", "https://", "error:", "failed:", "summarize approval:"].iter().any(|p| lower.starts_with(p))
}

pub fn extract_generated_conversation_title(conv: &Value) -> Option<String> {
    let inner = conv.get("conversation").unwrap_or(conv);
    let state = inner.get("state");
    for raw in [inner.get("title").and_then(Value::as_str), state.and_then(|s| s.get("title")).and_then(Value::as_str)].into_iter().flatten() {
        let trimmed = raw.trim();
        let width = display_width(trimmed);
        if (2..=80).contains(&width) && !is_non_title_status_text(trimmed) { return Some(trimmed.to_string()); }
    }
    if let Some(raw_summary) = state.and_then(|s| s.get("summary")).and_then(Value::as_str) {
        let trimmed = raw_summary.trim();
        let width = display_width(trimmed);
        if (4..=64).contains(&width) && !is_non_title_status_text(trimmed) { return Some(trimmed.to_string()); }
    }
    None
}

fn resolve_transcript_path(brain_dir_override: Option<PathBuf>, conv_id: &str) -> Option<PathBuf> {
    let trimmed = conv_id.trim();
    if trimmed.is_empty() || trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains("..") { return None; }
    let brain_dir = brain_dir_override.or_else(|| std::env::var("ANTIGRAVITY_BRAIN_DIR").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).map(PathBuf::from)).or_else(|| std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(|h| PathBuf::from(h).join(".gemini").join("antigravity").join("brain")))?;
    Some(brain_dir.join(trimmed).join(".system_generated").join("logs").join("transcript.jsonl"))
}

fn extract_text_from_parts(parts: &[Value]) -> Option<String> {
    let chunks: Vec<&str> = parts.iter().filter_map(|part| match part {
            Value::Object(obj) if obj.get("thought").and_then(Value::as_bool) != Some(true) => { obj.get("text").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) }
            Value::String(s) => { let t = s.trim(); (!t.is_empty()).then_some(t) }
            _ => None,
        }).collect();
    (!chunks.is_empty()).then(|| chunks.join("\n"))
}

fn extract_assistant_text_from_value(val: &Value) -> Option<String> {
    let obj = val.as_object()?;
    let entry_type = obj.get("type").and_then(Value::as_str).map(|s| s.trim().to_ascii_uppercase());
    if entry_type.as_deref().is_some_and(|ty| matches!(
        ty, "USER_INPUT" | "GENERIC" | "TOOL_RESULT" | "TOOL_OUTPUT" | "TOOL_CALL" | "SYSTEM" | "CHECKPOINT" | "EPH_CONTEXT" | "ERROR"
    )) {
        return None;
    }
    let role = obj.get("role").and_then(Value::as_str).map(|s| s.trim().to_ascii_lowercase());
    if role.as_deref().is_some_and(|r| matches!(r, "user" | "system" | "tool")) { return None; }
    let source = obj.get("source").and_then(Value::as_str).map(|s| s.trim().to_ascii_uppercase());
    let is_assistant_entry = matches!(
        entry_type.as_deref(),
        Some("PLANNER_RESPONSE" | "ASSISTANT_RESPONSE" | "MODEL_RESPONSE" | "ASSISTANT_MESSAGE" | "ASSISTANT" | "NOTIFY_USER" | "RESPONSE" | "MESSAGE")
    ) || matches!(role.as_deref(), Some("assistant" | "model"))
        || (source.as_deref() == Some("MODEL") && entry_type.as_deref().is_none_or(|ty| ty.ends_with("RESPONSE") || ty.ends_with("MESSAGE")));
    if !is_assistant_entry { return None; }

    let extract_text_val = |v: &Value| -> Option<String> {
        match v {
            Value::String(s) => { let t = s.trim(); (!t.is_empty()).then(|| t.to_string()) }
            Value::Array(arr) => extract_text_from_parts(arr), Value::Object(_) => read_first_nonempty_json_str(v, &["text", "content"]).or_else(|| v.get("parts").and_then(Value::as_array).and_then(|arr| extract_text_from_parts(arr))), _ => None,
        }
    };

    let candidate = obj.get("response").or_else(|| obj.get("output_text")).or_else(|| obj.get("content")).or_else(|| obj.get("text")).and_then(extract_text_val).or_else(|| {
            obj.get("message").and_then(|m| match m {
                Value::String(s) => extract_text_val(m).or_else(|| Some(s.trim().to_string()).filter(|s| !s.is_empty())),
                Value::Object(inner) => inner.get("content").or_else(|| inner.get("text")).and_then(extract_text_val).or_else(|| inner.get("parts").and_then(Value::as_array).and_then(|a| extract_text_from_parts(a))), _ => None,
            })
        }).or_else(|| obj.get("parts").and_then(Value::as_array).and_then(|arr| extract_text_from_parts(arr)))?;

    let trimmed = candidate.trim();
    (!trimmed.is_empty()).then(|| core_truncate_utf8_bytes(trimmed, MAX_TRANSCRIPT_ASSISTANT_TEXT_BYTES, ""))
}

fn read_transcript_tail_then_full<F, R>(
    brain_dir_override: Option<PathBuf>, conv_id: &str, last_fp: Option<TranscriptFingerprint>, allow_full_when_large: bool, parse_lines: F,
) -> Option<(Option<R>, TranscriptFingerprint)>
where
    F: Fn(&str) -> Option<R>,
{
    let transcript_path = resolve_transcript_path(brain_dir_override, conv_id)?;
    let meta = std::fs::metadata(&transcript_path).ok()?;
    let fp: TranscriptFingerprint = (meta.len(), meta.modified().ok());
    if last_fp == Some(fp) { return None; }
    let file_len = meta.len();
    let mut file = std::fs::File::open(&transcript_path).ok()?;
    if file_len > TRANSCRIPT_TAIL_BYTES {
        let start = file_len - TRANSCRIPT_TAIL_BYTES;
        if file.seek(SeekFrom::Start(start)).is_ok() {
            let mut buf = Vec::with_capacity(TRANSCRIPT_TAIL_BYTES as usize);
            if file.read_to_end(&mut buf).is_ok() {
                let tail_str = String::from_utf8_lossy(&buf);
                let clean_tail = tail_str.find('\n').map(|idx| &tail_str[idx + 1..]).unwrap_or(&tail_str);
                if let Some(found) = parse_lines(clean_tail) { return Some((Some(found), fp)); }
            }
        }
        if !allow_full_when_large && file_len > MAX_TRANSCRIPT_FULL_FALLBACK_BYTES { return Some((None, fp)); }
        file.seek(SeekFrom::Start(0)).ok()?;
    }
    let mut full = String::new();
    file.read_to_string(&mut full).ok()?;
    Some((parse_lines(&full), fp))
}

async fn read_transcript_last_assistant_text_async(brain_dir_override: Option<PathBuf>, conv_id: String) -> Option<String> {
    tokio::task::spawn_blocking(move || {
        read_transcript_tail_then_full(brain_dir_override, &conv_id, None, false, |raw| {
            raw.lines().rev().find_map(|line| {
                let l = line.trim();
                (l.starts_with('{')).then(|| serde_json::from_str::<Value>(l).ok()).flatten().and_then(|val| extract_assistant_text_from_value(&val))
            })
        }).and_then(|(v, _)| v)
    }).await.ok().flatten()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TranscriptModelScanMode {
    /// Only check file metadata `(len, modified)` without opening or reading `transcript.jsonl`.
    FingerprintOnly,
    /// Model is already known: never trigger a full-file read; only inspect newly appended tail
    /// bytes (capped at `TRANSCRIPT_TAIL_BYTES`) when the file grows so model substitutions in
    /// recent turns are still detected with O(1) I/O.
    IncrementalTailOnly,
    /// Model is not yet known: read bounded tail first and fall back to full scan only on the
    /// initial read; subsequent appends scan only newly appended bytes.
    TailThenFull,
}

#[derive(Debug, Clone)]
struct TranscriptPollSnapshot {
    fingerprint: Option<TranscriptFingerprint>,
    model: Option<String>,
}

fn parse_transcript_model_lines(raw: &str) -> Option<String> {
    raw.lines().rev().find_map(|line| {
        let l = line.trim();
        (!l.is_empty() && l.contains("\"model\""))
            .then(|| serde_json::from_str::<Value>(l).ok())
            .flatten()
            .and_then(|val| read_nonempty_json_str(&val, "model"))
    })
}

fn read_transcript_range_tail(path: &Path, start_offset: u64, file_len: u64) -> Option<String> {
    if file_len <= start_offset { return None; }
    let mut file = std::fs::File::open(path).ok()?;
    let clamped_start = start_offset.max(file_len.saturating_sub(TRANSCRIPT_TAIL_BYTES));
    if clamped_start > 0 {
        file.seek(SeekFrom::Start(clamped_start)).ok()?;
    }
    let to_read = (file_len - clamped_start).min(TRANSCRIPT_TAIL_BYTES) as usize;
    let mut buf = Vec::with_capacity(to_read);
    file.read_to_end(&mut buf).ok()?;
    let slice_str = String::from_utf8_lossy(&buf);
    let clean = if clamped_start > start_offset {
        slice_str.find('\n').map(|idx| &slice_str[idx + 1..]).unwrap_or(&slice_str)
    } else {
        &slice_str
    };
    parse_transcript_model_lines(clean)
}

async fn poll_transcript_state_async(
    brain_dir_override: Option<PathBuf>, conv_id: String, last_fp: Option<TranscriptFingerprint>, scan_mode: TranscriptModelScanMode,
) -> TranscriptPollSnapshot {
    tokio::task::spawn_blocking(move || {
        let Some(transcript_path) = resolve_transcript_path(brain_dir_override, &conv_id) else {
            return TranscriptPollSnapshot { fingerprint: None, model: None };
        };
        let Ok(meta) = std::fs::metadata(&transcript_path) else {
            return TranscriptPollSnapshot { fingerprint: None, model: None };
        };
        let file_len = meta.len();
        let fp: TranscriptFingerprint = (file_len, meta.modified().ok());
        if last_fp == Some(fp) || scan_mode == TranscriptModelScanMode::FingerprintOnly {
            return TranscriptPollSnapshot { fingerprint: Some(fp), model: None };
        }
        let model = match scan_mode {
            TranscriptModelScanMode::FingerprintOnly => None,
            TranscriptModelScanMode::IncrementalTailOnly => {
                let prev_len = last_fp.map(|(len, _)| len).unwrap_or(0);
                if file_len > prev_len {
                    read_transcript_range_tail(&transcript_path, prev_len, file_len)
                } else {
                    None
                }
            }
            TranscriptModelScanMode::TailThenFull => {
                if let Some((prev_len, _)) = last_fp
                    && file_len >= prev_len
                {
                    // Already scanned [0..prev_len]; only inspect newly appended bytes.
                    read_transcript_range_tail(&transcript_path, prev_len, file_len)
                } else {
                    let mut file = match std::fs::File::open(&transcript_path) {
                        Ok(f) => f,
                        Err(_) => return TranscriptPollSnapshot { fingerprint: Some(fp), model: None },
                    };
                    if file_len > TRANSCRIPT_TAIL_BYTES {
                        let start = file_len - TRANSCRIPT_TAIL_BYTES;
                        if file.seek(SeekFrom::Start(start)).is_ok() {
                            let mut buf = Vec::with_capacity(TRANSCRIPT_TAIL_BYTES as usize);
                            if file.read_to_end(&mut buf).is_ok() {
                                let tail_str = String::from_utf8_lossy(&buf);
                                let clean_tail = tail_str.find('\n').map(|idx| &tail_str[idx + 1..]).unwrap_or(&tail_str);
                                if let Some(found) = parse_transcript_model_lines(clean_tail) {
                                    return TranscriptPollSnapshot { fingerprint: Some(fp), model: Some(found) };
                                }
                            }
                        }
                        if file.seek(SeekFrom::Start(0)).is_err() {
                            return TranscriptPollSnapshot { fingerprint: Some(fp), model: None };
                        }
                    }
                    let mut full = String::new();
                    if file.read_to_string(&mut full).is_ok() {
                        parse_transcript_model_lines(&full)
                    } else {
                        None
                    }
                }
            }
        };
        TranscriptPollSnapshot { fingerprint: Some(fp), model }
    }).await.unwrap_or(TranscriptPollSnapshot { fingerprint: None, model: None })
}

async fn read_transcript_fingerprint_async(brain_dir_override: Option<PathBuf>, conv_id: String) -> Option<TranscriptFingerprint> {
    tokio::task::spawn_blocking(move || {
        let transcript_path = resolve_transcript_path(brain_dir_override, &conv_id)?;
        let meta = std::fs::metadata(&transcript_path).ok()?;
        Some((meta.len(), meta.modified().ok()))
    }).await.ok().flatten()
}

async fn read_transcript_actual_model_async(brain_dir_override: Option<PathBuf>, conv_id: String, last_fp: Option<TranscriptFingerprint>) -> Option<(Option<String>, TranscriptFingerprint)> {
    tokio::task::spawn_blocking(move || {
        read_transcript_tail_then_full(brain_dir_override, &conv_id, last_fp, true, parse_transcript_model_lines)
    }).await.ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_poll_delay_ramps_smoothly_and_respects_custom_poll_interval() {
        let default_adapter = AntigravityConversationAdapter::with_endpoint("http://127.0.0.1:9", "tok", None);
        assert_eq!(default_adapter.next_poll_delay(0), Duration::from_millis(500));
        assert_eq!(default_adapter.next_poll_delay(3), Duration::from_millis(500));
        assert_eq!(default_adapter.next_poll_delay(4), Duration::from_millis(1000));
        assert_eq!(default_adapter.next_poll_delay(7), Duration::from_millis(1000));
        assert_eq!(default_adapter.next_poll_delay(8), Duration::from_millis(1500));
        assert_eq!(default_adapter.next_poll_delay(11), Duration::from_millis(1500));
        assert_eq!(default_adapter.next_poll_delay(12), Duration::from_secs(2));
        assert_eq!(default_adapter.next_poll_delay(50), Duration::from_secs(2));

        let custom_adapter = default_adapter.with_poll_interval(Duration::from_millis(25));
        for polls in [0, 1, 5, 10, 20] {
            assert_eq!(custom_adapter.next_poll_delay(polls), Duration::from_millis(25));
        }
    }
}
