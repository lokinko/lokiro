//! 100% ToS-compliant Antigravity IDE connector, CLI (`agy`), and local ConversationService adapter.

use std::{
    collections::HashMap, fmt, io::{Read, Seek, SeekFrom}, path::{Path, PathBuf},
    str::FromStr, sync::OnceLock, time::{Duration, Instant, SystemTime},
};

use chrono::Utc;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::{process::Command, sync::mpsc};

use lokiro_core::{
    AgentProvider, AgentTransport, IncrementalDialogueNote, LokiroError, LokiroResult,
    METADATA_INCREMENTAL_DIALOGUE_NOTES, METADATA_PREVIOUS_WORKING_DIR, ReasoningEffort,
    SubagentAssistPolicy, TaskNode, default_workspace_name_from_path, estimate_tokens,
    extract_usage_from_json, normalize_workspace_root_path, read_first_nonempty_json_str,
    read_nonempty_json_str, render_incremental_dialogue_notes, truncate_to_token_budget,
    truncate_utf8_bytes as core_truncate_utf8_bytes, workspace_path_key,
};

use crate::adapter::{
    AdapterEvent, BoxFuture, CancelRegistry, CliStreamConfig, ConversationTurn, EventSink,
    ExecutionContext, ExecutionOutcome, RuntimeAdapter, RuntimeHealth, SessionContinuation,
    UsageSpec, compose_prompt_with_prefix, detect_local_runtimes, extract_json_error_message,
    finalize_usage_stats, find_binary_in_path, finish_execution, run_streaming_cli_child,
};
use crate::api_clients::compact_gemini_conversation_history;
use crate::project_discovery::{LocalProjectDiscoveryPaths, discover_local_antigravity_projects};
use crate::{TtlCache, env_nonempty, non_empty_trimmed};

#[derive(Debug, Default, Clone, Copy)]
pub struct AntigravityConnector;

impl AntigravityConnector {
    pub fn mcp_url(port: u16) -> String { format!("http://127.0.0.1:{port}/mcp") }
    pub fn render_mcp_config(port: u16) -> Value { json!({ "mcpServers": { "lokiro": { "serverUrl": Self::mcp_url(port) } } }) }
    pub fn codex_mcp_add_command(port: u16) -> String { Self::codex_mcp_add_command_for(port, "lokiro", None) }
    fn resolve_mcp_target<'a>(port: u16, server_name: &'a str, custom_url: Option<&str>) -> (&'a str, String) {
        (non_empty_trimmed(server_name).unwrap_or("lokiro"), custom_url.and_then(non_empty_trimmed).map(ToString::to_string).unwrap_or_else(|| Self::mcp_url(port)))
    }
    pub fn merge_mcp_config(existing_json: Option<&str>, port: u16) -> LokiroResult<Value> {
        let mut root = match existing_json.and_then(non_empty_trimmed) {
            Some(raw) => serde_json::from_str::<Value>(raw).map_err(|e| LokiroError::Validation(format!("existing .agents/mcp_config.json is invalid JSON: {e}")))?,
            None => Value::Object(Map::new()),
        };
        let servers = root.as_object_mut().ok_or_else(|| LokiroError::Validation(".agents/mcp_config.json root must be a JSON object".into()))?
            .entry("mcpServers".to_string()).or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut().ok_or_else(|| LokiroError::Validation("mcpServers field in mcp_config.json must be an object".into()))?;
        servers.insert("lokiro".into(), json!({ "serverUrl": Self::mcp_url(port) }));
        Ok(root)
    }
    pub async fn write_mcp_config(workspace_root: &Path, port: u16) -> LokiroResult<PathBuf> {
        let agents_dir = workspace_root.join(".agents");
        let config_path = agents_dir.join("mcp_config.json");
        let existing = match tokio::fs::read_to_string(&config_path).await {
            Ok(c) => Some(c),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(LokiroError::Runtime(format!("failed to read {}: {e}", config_path.display()))),
        };
        if let Some(raw) = existing.as_deref().and_then(non_empty_trimmed) && let Ok(parsed) = serde_json::from_str::<Value>(raw)
            && parsed.pointer("/mcpServers/lokiro/serverUrl").and_then(Value::as_str) == Some(Self::mcp_url(port).as_str())
        { return Ok(config_path); }
        tokio::fs::create_dir_all(&agents_dir).await.map_err(|e| LokiroError::Runtime(format!("failed to create {}: {e}", agents_dir.display())))?;
        let next = format!("{}\n", serde_json::to_string_pretty(&Self::merge_mcp_config(existing.as_deref(), port)?).map_err(|e| LokiroError::Internal(format!("failed to serialize mcp_config.json: {e}")))?);
        if existing.as_deref() != Some(next.as_str()) {
            tokio::fs::write(&config_path, next).await.map_err(|e| LokiroError::Runtime(format!("failed to write {}: {e}", config_path.display())))?;
        }
        Ok(config_path)
    }
    pub fn codex_mcp_add_command_for(port: u16, server_name: &str, custom_url: Option<&str>) -> String { let (a, u) = Self::resolve_mcp_target(port, server_name, custom_url); format!("codex mcp add {a} --url {u}") }
    pub fn render_mcp_config_with_options(port: u16, server_name: &str, custom_url: Option<&str>, _model: Option<&str>, _effort: Option<ReasoningEffort>) -> Value { let (a, u) = Self::resolve_mcp_target(port, server_name, custom_url); json!({ "mcpServers": { a: { "serverUrl": u } } }) }
    pub fn codex_launch_command(model: Option<&str>, effort: Option<ReasoningEffort>, prompt: Option<&str>) -> String {
        let mut parts = vec!["codex".to_string()];
        if let Some(m) = model.and_then(non_empty_trimmed) { parts.extend(["-m".into(), m.into()]); }
        if let Some(eff) = effort { parts.extend(["-c".into(), format!("'model_reasoning_effort=\"{}\"'", eff.as_str())]); }
        if let Some(p) = prompt.and_then(non_empty_trimmed) { parts.push(format!("\"{}\"", p.replace('"', "\\\""))); }
        parts.join(" ")
    }
    #[allow(clippy::too_many_arguments)]
    pub fn render_agent_bootstrap_prompt(
        workspace_id: &str, agent_name: &str, provider: AgentProvider, transport: AgentTransport,
        model: Option<&str>, effort: Option<ReasoningEffort>, roles: &[String], mcp_url: &str,
    ) -> String {
        let m_clean = model.and_then(non_empty_trimmed);
        let (model_line, effort_line) = (m_clean.map(|m| format!("- Model: `{m}`\n")).unwrap_or_default(), effort.map(|e| format!("- Reasoning Effort: `{}`\n", e.as_str())).unwrap_or_default());
        let roles_json = serde_json::to_string(roles).unwrap_or_else(|_| "[]".into());
        let mut meta = Map::new();
        if let Some(m) = m_clean { meta.insert("model".into(), json!(m)); }
        if let Some(e) = effort { meta.insert("effort".into(), json!(e.as_str())); }
        let meta_json = serde_json::to_string(&Value::Object(meta)).unwrap_or_else(|_| "{}".into());
        format!(
            "Connect to Lokiro MCP at `{mcp_url}` (workspace `{workspace_id}`):\n\
             {model_line}{effort_line}\
             1. Call `agent_register` with:\n\
                workspace_id=\"{workspace_id}\", name=\"{agent_name}\", provider=\"{}\", transport=\"{}\", capabilities={roles_json}, metadata={meta_json}\n\
             2. Call `task_list_ready` / `task_claim_next` and `context_get_packet` to pick up ready nodes.\n\
             3. In-task Subagent Parallel Assistance is enabled by default (up to 4 parallel subagents unless overridden in task metadata): delegate parallel exploration, disjoint-file edits, or tests inside your assigned working directory & write scope, while keeping final verification and `task_submit_handoff` on the primary task agent.\n\
             4. Coordinate via `peer_discover` & `discussion_post`, then finish with `task_submit_handoff`.",
            provider.as_str(), transport.as_str(),
        )
    }
    pub fn render_worker_instructions(workspace_id: &str, task: &TaskNode, port: u16) -> String {
        let write_scope = if task.write_scope.is_empty() { "(none declared)".into() } else { task.write_scope.join(", ") };
        let sp = SubagentAssistPolicy::from_task_metadata(&task.metadata);
        let subagent_line = if sp.enabled {
            let note = if sp.allow_write_delegation { "read-only research, disjoint-file edits, parallel tests, and review" }
            else { "read-only research, tests, and review (no write delegation)" };
            format!("- Subagent Parallel Assist: enabled (max {} parallel subagents; {note}; subagents must stay inside your working directory & declared write scope, and ONLY the primary agent calls `context_propose_patch` / `task_submit_handoff`)\n", sp.max_parallel_subagents)
        } else { "- Subagent Parallel Assist: disabled for this task\n".into() };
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
pub struct AntigravityCliAdapter { agy_bin: String, cancellations: CancelRegistry }
impl Default for AntigravityCliAdapter { fn default() -> Self { Self::new("agy") } }

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliProjectEnvAction { Set(String), Remove, Inherit }

impl AntigravityCliAdapter {
    pub fn new(agy_bin: impl Into<String>) -> Self { Self { agy_bin: agy_bin.into(), cancellations: CancelRegistry::new() } }
    pub fn is_available(&self) -> bool { if self.agy_bin.contains(['/', '\\']) { Path::new(&self.agy_bin).is_file() } else { find_binary_in_path(&self.agy_bin).is_some() } }
    pub fn build_args(ctx: &ExecutionContext) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(m) = ctx.model.as_deref().and_then(non_empty_trimmed) { args.extend(["--model".into(), m.into()]); }
        args.extend(["-p".into(), compose_prompt_with_prefix(ctx.system_prompt.as_deref(), &ctx.prompt), "--output-format".into(), "stream-json".into()]);
        args
    }
    pub fn parse_ndjson_line(step_id: &str, line: &str) -> Option<AdapterEvent> {
        let trimmed = line.trim();
        if trimmed.is_empty() { return None; }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else { return Some(AdapterEvent::OutputDelta { step_id: step_id.into(), stream: "stdout".into(), text: trimmed.into() }); };
        let kind = val.get("type").or_else(|| val.get("event")).and_then(Value::as_str).unwrap_or("");
        match kind {
            "assistant" | "message" | "delta" | "text" | "content_block_delta" => Some(AdapterEvent::OutputDelta { step_id: step_id.into(), stream: "assistant".into(), text: extract_agy_text(&val) }),
            "tool_use" | "tool_call" => Some(AdapterEvent::ToolCall { step_id: step_id.into(), tool_name: read_first_nonempty_json_str(&val, &["name", "tool"]).unwrap_or_else(|| "agy_tool".into()), arguments: val.get("input").or_else(|| val.get("arguments")).cloned().unwrap_or(Value::Null) }),
            "result" | "done" | "completed" => Some(AdapterEvent::Completed { step_id: step_id.into(), summary: extract_agy_text(&val), raw_output: Some(val) }),
            "error" => Some(AdapterEvent::Failed { step_id: step_id.into(), error: extract_json_error_message(&val).unwrap_or_else(|| "agy CLI execution failed".into()) }),
            _ => {
                let text = extract_agy_text(&val);
                if !text.is_empty() { Some(AdapterEvent::OutputDelta { step_id: step_id.into(), stream: "assistant".into(), text }) }
                else { Some(AdapterEvent::Progress { step_id: step_id.into(), percent: None, message: (if kind.is_empty() { trimmed } else { kind }).into() }) }
            }
        }
    }
    pub fn resolve_project_env_action(ctx: &ExecutionContext, host_workspace_root_override: Option<&Path>) -> CliProjectEnvAction {
        if let Some(explicit) = extract_explicit_project_id(&ctx.metadata) {
            return if is_standalone_antigravity_project_id(&explicit) || is_codex_project_id(&explicit) { CliProjectEnvAction::Remove } else { CliProjectEnvAction::Set(explicit) };
        }
        let Some(host_root) = read_nonempty_json_str(&ctx.metadata, "host_workspace_root").map(PathBuf::from).or_else(|| host_workspace_root_override.map(Path::to_path_buf)).or_else(default_host_workspace_root) else { return CliProjectEnvAction::Inherit; };
        let host_norm = resolve_workspace_root_for_comparison(&host_root.to_string_lossy(), None);
        let ws_norm = resolve_effective_workspace_root(&ctx.workspace_root, &ctx.metadata, Some(Path::new(&host_norm)));
        if paths_differ(Some(&host_norm), &ws_norm) { CliProjectEnvAction::Remove } else { CliProjectEnvAction::Inherit }
    }
}

impl RuntimeAdapter for AntigravityCliAdapter {
    fn name(&self) -> &'static str { "antigravity-cli" }
    fn provider(&self) -> AgentProvider { AgentProvider::Antigravity }
    fn transport(&self) -> AgentTransport { AgentTransport::AntigravityCli }
    fn health_check(&self) -> BoxFuture<'_, LokiroResult<RuntimeHealth>> { Box::pin(async { Ok(detect_local_runtimes().await) }) }
    fn cancel(&self, step_id: &str) -> BoxFuture<'_, LokiroResult<()>> { self.cancellations.cancel_future(step_id) }

    fn execute(&self, ctx: ExecutionContext, events: mpsc::Sender<AdapterEvent>) -> BoxFuture<'_, LokiroResult<ExecutionOutcome>> {
        Box::pin(async move {
            if !self.is_available() { return Err(LokiroError::Runtime(format!("'{}' CLI not found on PATH; use AntigravityConnector (.agents/mcp_config.json) instead", self.agy_bin))); }
            let (sink, started_at) = (EventSink::new(&events, &ctx.step_id), Instant::now());
            sink.started(AgentProvider::Antigravity, AgentTransport::AntigravityCli).await;
            let mut cmd = Command::new(&self.agy_bin);
            cmd.args(Self::build_args(&ctx)).current_dir(&ctx.working_dir);
            match Self::resolve_project_env_action(&ctx, None) {
                CliProjectEnvAction::Set(pid) => { cmd.env("ANTIGRAVITY_PROJECT_ID", pid); }
                CliProjectEnvAction::Remove => { cmd.env_remove("ANTIGRAVITY_PROJECT_ID"); }
                CliProjectEnvAction::Inherit => {}
            }
            let cfg = CliStreamConfig { bin: &self.agy_bin, label: "agy", append_deltas: true, emit_exit_failure: true, parse_line: Self::parse_ndjson_line };
            let stream = run_streaming_cli_child(cmd, cfg, &ctx, sink, &self.cancellations).await?;
            let summary = if stream.summary.trim().is_empty() { format!("agy completed task {}", ctx.task.id) } else { stream.summary };
            let spec = UsageSpec {
                reported: stream.raw_output.as_ref().and_then(extract_usage_from_json), model: ctx.effective_model("antigravity-cli"),
                prompt_tokens: estimate_tokens(&ctx.prompt) as u64, started_at, first_delta_at: stream.first_delta_at, tool_calls: Some(stream.tool_calls_count),
            };
            Ok(finish_execution(sink, summary, stream.raw_output, spec, true).await)
        })
    }
}

fn extract_agy_text(val: &Value) -> String {
    if let Some(s) = val.get("text").or_else(|| val.get("result")).or_else(|| val.get("delta").and_then(|d| d.get("text")))
        .or_else(|| val.get("message").and_then(|m| m.get("text"))).and_then(Value::as_str)
    { return s.to_string(); }
    val.get("message").and_then(|m| m.get("content")).or_else(|| val.get("content")).and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(|p| p.get("text").and_then(Value::as_str)).collect()).unwrap_or_default()
}

pub const DEFAULT_ANTIGRAVITY_MODEL: &str = "gemini-pro-orchestrator-neon";
pub const FALLBACK_ANTIGRAVITY_NEON_MODEL: &str = "gemini-4-neon-high";
pub const DEFAULT_ANTIGRAVITY_EFFORT: ReasoningEffort = ReasoningEffort::High;
pub const ANTIGRAVITY_SUPPORTED_EFFORTS: &[ReasoningEffort] = &[ReasoningEffort::Minimal, ReasoningEffort::Low, ReasoningEffort::Medium, ReasoningEffort::High, ReasoningEffort::XHigh, ReasoningEffort::Max];

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AntigravityModelTier { Pro, Flash, FlashLite }

impl AntigravityModelTier {
    pub const fn as_str(self) -> &'static str { match self { Self::Pro => "pro", Self::Flash => "flash", Self::FlashLite => "flash_lite" } }
    pub const fn default_effort(self) -> ReasoningEffort { match self { Self::Pro => ReasoningEffort::High, Self::Flash => ReasoningEffort::Medium, Self::FlashLite => ReasoningEffort::Minimal } }
    pub const fn from_effort(effort: Option<ReasoningEffort>) -> Self { match effort { Some(ReasoningEffort::Minimal) => Self::FlashLite, Some(ReasoningEffort::Low | ReasoningEffort::Medium) => Self::Flash, _ => Self::Pro } }
}

impl fmt::Display for AntigravityModelTier { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.as_str()) } }
impl FromStr for AntigravityModelTier {
    type Err = LokiroError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let lower = s.trim().to_ascii_lowercase();
        match strip_antigravity_namespace(&lower) {
            "pro" => Ok(Self::Pro), "flash" => Ok(Self::Flash), "flash_lite" | "flash-lite" | "flashlite" | "flash lite" => Ok(Self::FlashLite),
            _ => Err(LokiroError::Validation(format!("unknown Antigravity ConversationService tier: {s}"))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AntigravityModelPreset {
    pub id: &'static str, pub display_name: &'static str, pub tier: AntigravityModelTier,
    pub default_effort: ReasoningEffort, pub is_abstract_tier: bool, pub map_to_tier_on_create: bool,
    pub dynamic_model_routing: bool, pub cache_stable_model_id: Option<&'static str>, pub aliases: &'static [&'static str],
}

#[allow(clippy::too_many_arguments)]
const fn mk_preset(id: &'static str, display_name: &'static str, tier: AntigravityModelTier, default_effort: ReasoningEffort, is_abstract_tier: bool, dynamic_model_routing: bool, cache_stable_model_id: Option<&'static str>, aliases: &'static [&'static str]) -> AntigravityModelPreset {
    AntigravityModelPreset { id, display_name, tier, default_effort, is_abstract_tier, map_to_tier_on_create: is_abstract_tier, dynamic_model_routing, cache_stable_model_id, aliases }
}

pub const ANTIGRAVITY_MODEL_PRESETS: &[AntigravityModelPreset] = &[
    mk_preset("gemini-pro-orchestrator-neon", "Orchestrator (Neon) — Gemini 4 Neon High", AntigravityModelTier::Pro, ReasoningEffort::High, false, true, Some("gemini-4-neon-high"), &["orchestrator-neon", "orchestrator_neon", "orchestrator (neon)", "orchestrator gemini 4 neon high", "orchestrator gemini 4 neon (high)", "orchestrator-gemini-4-neon-high", "gemini-4-neon-orchestrator", "model_placeholder_m537"]),
    mk_preset("gemini-4-neon-high", "Gemini 4 Neon (High)", AntigravityModelTier::Pro, ReasoningEffort::High, false, false, Some("gemini-4-neon-high"), &["gemini 4 neon high", "gemini 4 neon (high)", "model_placeholder_m532"]),
    mk_preset("gemini-4-neon-xhigh", "Gemini 4 Neon (XHigh)", AntigravityModelTier::Pro, ReasoningEffort::XHigh, false, false, Some("gemini-4-neon-xhigh"), &[]),
    mk_preset("gemini-4-neon-medium", "Gemini 4 Neon (Medium)", AntigravityModelTier::Pro, ReasoningEffort::Medium, false, false, Some("gemini-4-neon-medium"), &[]),
    mk_preset("gemini-pro-orchestrator", "Orchestrator (Carbon)", AntigravityModelTier::Pro, ReasoningEffort::High, false, true, Some("gemini-4-carbon-high"), &["orchestrator-carbon", "orchestrator (carbon)"]),
    mk_preset("gemini-pro-orchestrator-argon", "Orchestrator (Argon)", AntigravityModelTier::Pro, ReasoningEffort::High, false, true, Some("gemini-4-argon-high"), &["orchestrator-argon", "orchestrator (argon)"]),
    mk_preset("gemini-4-hydrogen-high", "Gemini 4 Hydrogen (High)", AntigravityModelTier::Pro, ReasoningEffort::High, false, false, Some("gemini-4-hydrogen-high"), &[]),
    mk_preset("gemini-4-hydrogen-xhigh", "Gemini 4 Hydrogen (XHigh)", AntigravityModelTier::Pro, ReasoningEffort::XHigh, false, false, Some("gemini-4-hydrogen-xhigh"), &[]),
    mk_preset("gemini-4-carbon-high", "Gemini 4 Carbon (High)", AntigravityModelTier::Pro, ReasoningEffort::High, false, false, Some("gemini-4-carbon-high"), &[]),
    mk_preset("gemini-3.8-flash-high", "Gemini 3.8 Flash (High)", AntigravityModelTier::Flash, ReasoningEffort::High, false, false, Some("gemini-3.8-flash-high"), &[]),
    mk_preset("claude-opus-5-5-high", "Claude Opus 5.5 (High)", AntigravityModelTier::Pro, ReasoningEffort::High, false, false, Some("claude-opus-5-5-high"), &[]),
    mk_preset("claude-sonnet-5-5-high", "Claude Sonnet 5.5 (High)", AntigravityModelTier::Pro, ReasoningEffort::High, false, false, Some("claude-sonnet-5-5-high"), &[]),
    mk_preset("pro", "Antigravity Pro Tier (Hydrogen XHigh)", AntigravityModelTier::Pro, ReasoningEffort::High, true, true, Some("gemini-4-neon-high"), &[]),
    mk_preset("flash", "Antigravity Flash Tier (Hydrogen High)", AntigravityModelTier::Flash, ReasoningEffort::Medium, true, true, Some("gemini-3.8-flash-high"), &[]),
    mk_preset("flash_lite", "Antigravity Flash Lite Tier (Gemini 3.5 Flash Lite)", AntigravityModelTier::FlashLite, ReasoningEffort::Minimal, true, false, Some("flash_lite"), &["flash-lite", "flashlite", "flash lite", "gemini-3.5-flash-lite"]),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityModelResolution {
    pub configured_model: Option<String>, pub request_model: String, pub fallback_tier: AntigravityModelTier,
    pub effective_effort: ReasoningEffort, pub preset: Option<&'static AntigravityModelPreset>,
}

pub const fn antigravity_model_presets() -> &'static [AntigravityModelPreset] { ANTIGRAVITY_MODEL_PRESETS }
pub fn antigravity_preset_model_ids() -> Vec<&'static str> { ANTIGRAVITY_MODEL_PRESETS.iter().map(|p| p.id).collect() }
pub const fn antigravity_tier_for_effort(effort: Option<ReasoningEffort>) -> AntigravityModelTier { AntigravityModelTier::from_effort(effort) }

pub fn find_antigravity_model_preset(model: &str) -> Option<&'static AntigravityModelPreset> {
    let lower = non_empty_trimmed(model)?.to_ascii_lowercase();
    let stripped = strip_antigravity_namespace(&lower);
    ANTIGRAVITY_MODEL_PRESETS.iter().find(|p| p.id == lower || p.id == stripped || p.aliases.iter().any(|a| *a == lower || *a == stripped))
}

pub fn antigravity_default_effort_for_model(model: Option<&str>) -> ReasoningEffort {
    if let Some(raw) = model.and_then(non_empty_trimmed) {
        if let Some(p) = find_antigravity_model_preset(raw) { return p.default_effort; }
        let l = raw.to_ascii_lowercase();
        if let Some(e) = infer_effort_from_model_suffix(&l).or_else(|| infer_antigravity_tier_hint(&l).map(AntigravityModelTier::default_effort)) { return e; }
    }
    DEFAULT_ANTIGRAVITY_EFFORT
}

const NS_PREFIXES: &[&str] = &["antigravity/", "antigravity:", "models/"];
pub(crate) fn strip_antigravity_namespace(lower: &str) -> &str { NS_PREFIXES.iter().find_map(|p| lower.strip_prefix(p)).unwrap_or(lower) }
pub(crate) fn strip_antigravity_namespace_preserving_case(raw: &str) -> &str { let l = raw.to_ascii_lowercase(); NS_PREFIXES.iter().find_map(|p| l.starts_with(p).then(|| &raw[p.len()..])).unwrap_or(raw) }
pub(crate) fn has_model_segment(lower: &str, token: &str) -> bool { lower.split(|c: char| !c.is_ascii_alphanumeric()).any(|seg| seg == token) }
pub(crate) fn is_flash_lite_alias(s: &str) -> bool { s.contains("flash-lite") || s.contains("flash_lite") || s.contains("flashlite") || (has_model_segment(s, "flash") && has_model_segment(s, "lite")) }
pub(crate) fn infer_effort_from_model_suffix(lower: &str) -> Option<ReasoningEffort> {
    let normalized = lower.trim().to_ascii_lowercase();
    let s = strip_antigravity_namespace(&normalized);
    [("xhigh", ReasoningEffort::XHigh), ("max", ReasoningEffort::Max), ("high", ReasoningEffort::High), ("medium", ReasoningEffort::Medium), ("low", ReasoningEffort::Low), ("minimal", ReasoningEffort::Minimal)]
        .into_iter().find_map(|(t, e)| has_model_segment(s, t).then_some(e))
}
fn is_legacy_gemini_flash_lite_alias(stripped: &str) -> bool {
    matches!(stripped, "flash-lite" | "flash_lite" | "flashlite" | "flash lite" | "gemini-flash-lite")
        || ((stripped.starts_with("gemini-1.") || stripped.starts_with("gemini-2.")) && is_flash_lite_alias(stripped))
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
        .iter().any(|k| has_model_segment(s, k))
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
    pub id: String, pub name: String, #[serde(default)] pub workspace_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub remote_host: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AntigravityProjectResolution {
    #[serde(default, skip_serializing_if = "Option::is_none")] pub project_id: Option<String>, pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub matched_path: Option<String>, pub workspace_root: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub host_workspace_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub mismatch_reason: Option<String>,
}

pub const ANTIGRAVITY_STANDALONE_PROJECT_ID: &str = "outside-of-project";
pub const CODEX_PROJECT_ID_PREFIX: &str = "codex:";
pub fn is_standalone_antigravity_project_id(raw: &str) -> bool { let t = raw.trim(); t.eq_ignore_ascii_case(ANTIGRAVITY_STANDALONE_PROJECT_ID) || t.eq_ignore_ascii_case("standalone") }
pub fn is_codex_project_id(raw: &str) -> bool {
    let t = raw.trim();
    t.len() > CODEX_PROJECT_ID_PREFIX.len() && t.get(..CODEX_PROJECT_ID_PREFIX.len()).is_some_and(|p| p.eq_ignore_ascii_case(CODEX_PROJECT_ID_PREFIX))
}
pub fn antigravity_project_path_matches(workspace_root: &str, candidate_path: &str) -> bool {
    let (l, r) = (workspace_path_key(&normalize_antigravity_project_path(workspace_root)), workspace_path_key(&normalize_antigravity_project_path(candidate_path)));
    !l.is_empty() && l == r
}
fn paths_differ(host_norm: Option<&str>, ws_norm: &str) -> bool {
    let wk = workspace_path_key(ws_norm);
    host_norm.map(workspace_path_key).is_some_and(|hk| !hk.is_empty() && !wk.is_empty() && hk != wk)
}
fn is_drive_prefixed(path: &str) -> bool { let b = path.as_bytes(); b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' }
fn is_rooted_path_str(path: &str) -> bool { path.starts_with(['/', '\\']) || is_drive_prefixed(path) }
fn default_host_workspace_root() -> Option<PathBuf> { ["ANTIGRAVITY_WORKSPACE_ROOT", "ANTIGRAVITY_PROJECT_ROOT"].into_iter().find_map(env_nonempty).map(PathBuf::from).or_else(|| std::env::current_dir().ok()) }
fn extract_explicit_project_id(metadata: &Value) -> Option<String> { read_first_nonempty_json_str(metadata, &["antigravity_project_id", "project_id"]) }

fn percent_decode_utf8(input: &str) -> String {
    let (bytes, mut out, mut i) = (input.as_bytes(), Vec::with_capacity(input.len()), 0usize);
    let hex = |b: u8| match b { b'0'..=b'9' => Some(b - b'0'), b'a'..=b'f' => Some(b - b'a' + 10), b'A'..=b'F' => Some(b - b'A' + 10), _ => None };
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() && let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) { out.push((hi << 4) | lo); i += 3; continue; }
        out.push(bytes[i]); i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
pub fn normalize_antigravity_project_path(raw: &str) -> String {
    let Some(trimmed) = non_empty_trimmed(raw) else { return String::new(); };
    let candidate = if trimmed.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("file://")) {
        let after = &trimmed[7..];
        let (is_unc, body) = if after.starts_with('/') { (false, after) }
        else if after.get(..10).is_some_and(|p| p.eq_ignore_ascii_case("localhost/")) { (false, &after[9..]) }
        else if after.eq_ignore_ascii_case("localhost") { (false, "/") }
        else { (true, after) };
        let decoded = percent_decode_utf8(body).replace('\\', "/");
        if is_unc { format!("//{}", decoded.trim_start_matches('/')) }
        else { let s = decoded.trim_start_matches('/'); if is_drive_prefixed(s) { s.to_string() } else { decoded } }
    } else { trimmed.to_string() };
    normalize_workspace_root_path(&candidate)
}
fn resolve_workspace_root_for_comparison(raw: &str, base_dir: Option<&Path>) -> String {
    let norm = normalize_antigravity_project_path(raw);
    if norm.is_empty() || is_rooted_path_str(&norm) { return norm; }
    if let Some(base) = base_dir.filter(|b| !b.as_os_str().is_empty()) {
        let base_norm = normalize_antigravity_project_path(&base.to_string_lossy());
        if !base_norm.is_empty() { return normalize_antigravity_project_path(&PathBuf::from(&base_norm).join(&norm).to_string_lossy()); }
    }
    std::env::current_dir().ok().map(|cwd| normalize_antigravity_project_path(&cwd.join(&norm).to_string_lossy())).unwrap_or(norm)
}
fn resolve_effective_workspace_root(workspace_root: &Path, metadata: &Value, host_root_for_relative: Option<&Path>) -> String {
    let raw = workspace_root.to_string_lossy();
    let norm = normalize_antigravity_project_path(&raw);
    if is_rooted_path_str(&norm) { return norm; }
    if let Some(meta_root) = read_nonempty_json_str(metadata, "workspace_root") {
        let nm = normalize_antigravity_project_path(&meta_root);
        if is_rooted_path_str(&nm) { return nm; }
    }
    resolve_workspace_root_for_comparison(&raw, host_root_for_relative)
}
pub fn is_connect_unimplemented_error(status: StatusCode, body: &str) -> bool {
    matches!(status, StatusCode::NOT_FOUND | StatusCode::NOT_IMPLEMENTED | StatusCode::METHOD_NOT_ALLOWED)
        || { let l = body.to_ascii_lowercase(); ["unimplemented", "unknown service", "unknown method"].iter().any(|k| l.contains(k)) }
}
fn push_unique_ws_path(out: &mut Vec<String>, path: String) {
    let key = workspace_path_key(&path);
    if !key.is_empty() && !out.iter().any(|p| workspace_path_key(p) == key) { out.push(path); }
}
pub fn collect_paths_from_value(val: &Value, out: &mut Vec<String>) {
    const KEYS: &[&str] = &[
        "workspacePaths", "workspace_paths", "workspaceUris", "workspace_uris", "workspacePath", "workspace_path", "workspaceUri", "workspace_uri",
        "rootPath", "root_path", "rootUri", "root_uri", "rootPaths", "root_paths", "remotePath", "remote_path", "projectResources", "project_resources",
        "resources", "gitFolder", "git_folder", "localFolder", "local_folder", "folder", "folderUri", "folder_uri", "folderPath", "folder_path",
        "path", "uri", "directory", "dir", "cwd", "folders", "roots", "paths", "directories",
    ];
    match val {
        Value::String(s) => { let norm = normalize_antigravity_project_path(s); if !norm.is_empty() { push_unique_ws_path(out, norm); } }
        Value::Array(arr) => arr.iter().for_each(|item| collect_paths_from_value(item, out)),
        Value::Object(map) => KEYS.iter().filter_map(|k| map.get(*k)).for_each(|child| collect_paths_from_value(child, out)),
        _ => {}
    }
}
pub(crate) fn merge_project_info(by_id: &mut HashMap<String, usize>, results: &mut Vec<AntigravityProjectInfo>, info: AntigravityProjectInfo) {
    if let Some(&idx) = by_id.get(&info.id) {
        let ex = &mut results[idx];
        if (ex.name == ex.id || (ex.workspace_paths.is_empty() && !info.workspace_paths.is_empty())) && !info.name.is_empty() && info.name != info.id { ex.name = info.name; }
        if ex.provider.is_none() { ex.provider = info.provider; }
        if let Some(src) = info.source && (ex.source.is_none() || (ex.source.as_deref() == Some("antigravity_ls") && src == "antigravity_config")) { ex.source = Some(src); }
        if ex.remote_host.is_none() { ex.remote_host = info.remote_host; }
        info.workspace_paths.into_iter().for_each(|p| push_unique_ws_path(&mut ex.workspace_paths, p));
    } else {
        by_id.insert(info.id.clone(), results.len());
        results.push(info);
    }
}

fn merge_all_projects(infos: impl IntoIterator<Item = AntigravityProjectInfo>) -> Vec<AntigravityProjectInfo> {
    let (mut by_id, mut results) = (HashMap::new(), Vec::new());
    for info in infos { merge_project_info(&mut by_id, &mut results, info); }
    results
}
fn mk_ls_project(id: String, name: String, workspace_paths: Vec<String>) -> AntigravityProjectInfo {
    AntigravityProjectInfo { id, name, workspace_paths, provider: Some("antigravity".into()), source: Some("antigravity_ls".into()), remote_host: None }
}
fn first_array_field<'a>(payload: &'a Value, keys: &[&str]) -> Option<&'a [Value]> {
    payload.as_array().or_else(|| keys.iter().find_map(|k| payload.get(*k).and_then(Value::as_array))).map(Vec::as_slice)
}
fn parse_project_info(val: &Value) -> Option<AntigravityProjectInfo> {
    let map = val.as_object()?;
    let id = read_first_nonempty_json_str(val, &["id", "projectId", "project_id"])?;
    let mut workspace_paths = Vec::new();
    collect_paths_from_value(val, &mut workspace_paths);
    if let Some(nested) = map.get("workspace").or_else(|| map.get("metadata")) { collect_paths_from_value(nested, &mut workspace_paths); }
    let name = read_first_nonempty_json_str(val, &["name", "displayName", "display_name", "title"])
        .or_else(|| workspace_paths.first().map(|p| default_workspace_name_from_path(p))).unwrap_or_else(|| id.clone());
    Some(mk_ls_project(id, name, workspace_paths))
}

pub fn parse_projects_list_response(payload: &Value) -> Vec<AntigravityProjectInfo> {
    first_array_field(payload, &["projects", "items", "workspaces", "data"])
        .map(|items| merge_all_projects(items.iter().filter_map(parse_project_info))).unwrap_or_default()
}
pub fn parse_projects_from_conversations_response(payload: &Value) -> Vec<AntigravityProjectInfo> {
    let Some(items) = first_array_field(payload, &["conversations", "items", "data"]) else { return Vec::new(); };
    merge_all_projects(items.iter().filter_map(|item| {
        let conv = item.get("conversation").unwrap_or(item);
        let map = conv.as_object()?;
        let proj = map.get("project");
        let id = proj.and_then(|p| read_first_nonempty_json_str(p, &["id", "projectId", "project_id"]))
            .or_else(|| read_first_nonempty_json_str(conv, &["projectId", "project_id"]))
            .or_else(|| map.get("metadata").and_then(|m| read_first_nonempty_json_str(m, &["projectId", "project_id"])))
            .filter(|id| !is_standalone_antigravity_project_id(id))?;
        let mut workspace_paths = Vec::new();
        for src in [proj, Some(conv), map.get("metadata")].into_iter().flatten() { collect_paths_from_value(src, &mut workspace_paths); }
        let title_fb = map.get("annotations").and_then(|a| read_nonempty_json_str(a, "title")).or_else(|| map.get("state").and_then(|s| read_nonempty_json_str(s, "summary")))
            .and_then(|s| { let f = s.lines().next().unwrap_or(&s).trim(); let mut o: String = f.chars().take(60).collect(); if f.chars().count() > 60 { o.push('…'); } (!o.is_empty()).then_some(o) });
        let name = proj.and_then(|p| read_first_nonempty_json_str(p, &["name", "displayName", "display_name"]))
            .or_else(|| read_first_nonempty_json_str(conv, &["projectName", "project_name"]))
            .or_else(|| workspace_paths.first().map(|p| default_workspace_name_from_path(p))).or(title_fb).unwrap_or_else(|| id.clone());
        Some(mk_ls_project(id, name, workspace_paths))
    }))
}

type ProjectsCacheKey = (String, String, Option<Vec<PathBuf>>, Option<Vec<PathBuf>>);
fn projects_cache() -> &'static TtlCache<ProjectsCacheKey, Vec<AntigravityProjectInfo>> {
    static CACHE: OnceLock<TtlCache<ProjectsCacheKey, Vec<AntigravityProjectInfo>>> = OnceLock::new();
    CACHE.get_or_init(|| TtlCache::new(64))
}

struct ConvStateView<'a> { conv: &'a Value, state: Option<&'a Value>, run_state: &'a str, update_time: Option<&'a str>, summary: Option<&'a str> }
fn view_conv_state<'a>(payload: &'a Value, default_state: &'a str) -> ConvStateView<'a> {
    let conv = payload.get("conversation").unwrap_or(payload);
    let state = conv.get("state");
    ConvStateView {
        conv, state,
        run_state: state.and_then(|s| s.get("runState")).and_then(Value::as_str).unwrap_or(default_state),
        update_time: state.and_then(|s| s.get("updateTime")).and_then(Value::as_str).and_then(non_empty_trimmed),
        summary: state.and_then(|s| s.get("summary")).and_then(Value::as_str).and_then(non_empty_trimmed),
    }
}
fn is_terminal_run_state(s: &str) -> bool { matches!(s, "RUN_STATE_CANCELLING" | "RUN_STATE_CANCELLED" | "RUN_STATE_ERROR" | "RUN_STATE_FAILED") }
async fn emit_ag_state(sink: EventSink<'_>, conv_id: &str, model: &str, state: &str, summary: Option<String>) {
    sink.conv_state(conv_id, AgentProvider::Antigravity, Some(model.into()), state, summary).await;
}
async fn fail_if_terminal_state(sink: EventSink<'_>, conv_id: &str, model: &str, view: &ConvStateView<'_>) -> LokiroResult<()> {
    if !is_terminal_run_state(view.run_state) { return Ok(()); }
    emit_ag_state(sink, conv_id, model, view.run_state, view.summary.map(ToString::to_string)).await;
    if matches!(view.run_state, "RUN_STATE_CANCELLING" | "RUN_STATE_CANCELLED") {
        Err(LokiroError::Runtime(format!("Antigravity conversation {conv_id} was cancelled ({})", view.run_state)))
    } else {
        Err(LokiroError::Runtime(format!("Antigravity conversation {conv_id} failed ({}){}", view.run_state, extract_state_error_detail(view.state, view.summary))))
    }
}

struct PollSeed {
    conv_id: String, requested_model: String, effective_model: String, resolved_model: Option<String>,
    initial_update_time: Option<String>, initial_summary: Option<String>, saw_running: bool, started_at: Instant,
}
#[derive(Default)]
struct OutcomeExtra<'a> {
    configured_model: Option<String>, fallback_tier: Option<String>, fallback_used: bool, prompt_for_estimate: &'a str,
    project_id: Option<String>, project_resolution_source: Option<String>, returned_project_id: Option<String>,
    project_mismatch: bool, workspace_root: Option<String>, host_workspace_root: Option<String>,
    subagent_policy: Option<SubagentAssistPolicy>, waiting_run_state: Option<String>,
}
impl<'a> OutcomeExtra<'a> {
    fn from_exec(res: &AntigravityModelResolution, proj: AntigravityProjectResolution, fallback_used: bool, prompt: &'a str, returned_project_id: Option<String>, project_mismatch: bool, policy: SubagentAssistPolicy) -> Self {
        Self {
            configured_model: res.configured_model.clone(), fallback_tier: Some(res.fallback_tier.as_str().into()), fallback_used, prompt_for_estimate: prompt,
            project_id: proj.project_id, project_resolution_source: Some(proj.source), returned_project_id, project_mismatch,
            workspace_root: (!proj.workspace_root.is_empty()).then_some(proj.workspace_root), host_workspace_root: proj.host_workspace_root,
            subagent_policy: Some(policy), waiting_run_state: None,
        }
    }
    fn with_waiting_run_state(mut self, waiting_run_state: Option<String>) -> Self { self.waiting_run_state = waiting_run_state; self }
}

#[derive(Debug, Clone)]
pub struct AntigravityConversationAdapter {
    base_url: String, csrf_token: String, project_id: Option<String>, host_workspace_root: Option<PathBuf>,
    auto_resolve_project: bool, require_bound_project: bool, poll_interval: Duration, custom_poll_interval: bool,
    stall_timeout: Duration, waiting_state_max_polls: u32, brain_dir: Option<PathBuf>, prefer_cache_stable_model: bool,
    local_discovery_paths: Option<LocalProjectDiscoveryPaths>, client: reqwest::Client, cancellations: CancelRegistry,
}

impl AntigravityConversationAdapter {
    pub fn from_env() -> Option<Self> {
        let (addr, token) = (env_nonempty("ANTIGRAVITY_LS_ADDRESS")?, env_nonempty("ANTIGRAVITY_CSRF_TOKEN")?);
        let t = addr.trim_end_matches('/');
        let base_url = if t.starts_with("http://") || t.starts_with("https://") { t.to_string() } else { format!("http://{t}") };
        Some(Self { host_workspace_root: default_host_workspace_root(), auto_resolve_project: true, local_discovery_paths: Some(LocalProjectDiscoveryPaths::detect_from_env()), ..Self::with_endpoint(base_url, token, env_nonempty("ANTIGRAVITY_PROJECT_ID")) })
    }
    pub fn with_endpoint(base_url: impl Into<String>, csrf_token: impl Into<String>, project_id: Option<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').into(), csrf_token: csrf_token.into(), project_id,
            host_workspace_root: None, auto_resolve_project: false, require_bound_project: false,
            poll_interval: Duration::from_secs(2), custom_poll_interval: false, stall_timeout: default_stall_timeout_from_env(),
            waiting_state_max_polls: 3, brain_dir: None, prefer_cache_stable_model: false,
            local_discovery_paths: None, client: crate::local_http_client(), cancellations: CancelRegistry::new(),
        }
    }
    pub fn with_host_workspace_root(mut self, root: impl Into<PathBuf>) -> Self { self.host_workspace_root = Some(root.into()); self }
    pub fn with_auto_resolve_project(mut self, enabled: bool) -> Self { self.auto_resolve_project = enabled; self }
    pub fn with_require_bound_project(mut self, require: bool) -> Self { self.require_bound_project = require; self }
    pub fn with_local_discovery_paths(mut self, paths: LocalProjectDiscoveryPaths) -> Self { self.local_discovery_paths = Some(paths); self }
    pub fn host_workspace_root(&self) -> Option<&Path> { self.host_workspace_root.as_deref() }
    pub fn default_project_id(&self) -> Option<&str> { self.project_id.as_deref() }
    pub fn base_url(&self) -> &str { &self.base_url }
    pub fn with_poll_interval(mut self, interval: Duration) -> Self { self.poll_interval = interval.max(Duration::from_millis(10)); self.custom_poll_interval = true; self }
    pub fn with_stall_timeout(mut self, timeout: Duration) -> Self { self.stall_timeout = timeout.max(Duration::from_millis(10)); self }
    pub fn stall_timeout(&self) -> Duration { self.stall_timeout }
    pub fn with_waiting_state_max_polls(mut self, max_polls: u32) -> Self { self.waiting_state_max_polls = max_polls.max(1); self }
    pub fn with_brain_dir(mut self, dir: impl Into<PathBuf>) -> Self { self.brain_dir = Some(dir.into()); self }
    pub fn with_prefer_cache_stable_model(mut self, prefer: bool) -> Self { self.prefer_cache_stable_model = prefer; self }
    pub fn prefers_cache_stable_model(&self) -> bool { self.prefer_cache_stable_model }
    pub fn is_available() -> bool { Self::from_env().is_some() }
    pub fn compose_prompt_with_system_prefix(system_prompt: Option<&str>, prompt: &str) -> String { compose_prompt_with_prefix(system_prompt, prompt) }
    pub fn map_model_with_effort(model: Option<&str>, effort: Option<ReasoningEffort>) -> String { Self::resolve_model_with_effort(model, effort).request_model }
    pub fn map_model_for_conversation_service(model: Option<&str>) -> String { Self::map_model_with_effort(model, None) }
    fn next_poll_delay(&self, completed_polls: u32) -> Duration {
        if self.custom_poll_interval { return self.poll_interval; }
        match completed_polls { 0..=3 => Duration::from_millis(500), 4..=7 => Duration::from_millis(1000), 8..=11 => Duration::from_millis(1500), _ => self.poll_interval }.min(self.poll_interval)
    }
    fn projects_cache_key(&self) -> ProjectsCacheKey { (self.base_url.clone(), self.csrf_token.clone(), self.local_discovery_paths.as_ref().map(|p| p.antigravity_projects_dirs.clone()), self.local_discovery_paths.as_ref().map(|p| p.antigravity_summaries_dbs.clone())) }
    pub fn resolve_model_with_effort(model: Option<&str>, effort: Option<ReasoningEffort>) -> AntigravityModelResolution {
        let configured_model = model.and_then(non_empty_trimmed).map(ToString::to_string);
        let mk = |req: &str, tier, def_eff, preset| AntigravityModelResolution { configured_model: configured_model.clone(), request_model: req.into(), fallback_tier: tier, effective_effort: effort.unwrap_or(def_eff), preset };
        if let Some(raw) = configured_model.as_deref() {
            let lower = raw.to_ascii_lowercase();
            let s = strip_antigravity_namespace(&lower);
            if let Some(p) = find_antigravity_model_preset(raw) { return mk(if p.map_to_tier_on_create { p.tier.as_str() } else { p.id }, p.tier, p.default_effort, Some(p)); }
            for (cond, name, tier, eff) in [
                (is_legacy_gemini_flash_lite_alias(s), "flash_lite", AntigravityModelTier::FlashLite, ReasoningEffort::Minimal),
                (is_legacy_gemini_flash_alias(s), "flash", AntigravityModelTier::Flash, ReasoningEffort::Medium),
                (is_legacy_gemini_pro_alias(s), "pro", AntigravityModelTier::Pro, ReasoningEffort::High),
            ] {
                if cond { return mk(tier.as_str(), tier, eff, find_antigravity_model_preset(name)); }
            }
            let tier = infer_antigravity_tier_hint(s).unwrap_or_else(|| AntigravityModelTier::from_effort(effort));
            let clean = strip_antigravity_namespace_preserving_case(raw).trim();
            return mk(if clean.is_empty() { raw } else { clean }, tier, infer_effort_from_model_suffix(&lower).unwrap_or_else(|| tier.default_effort()), None);
        }
        let tier = AntigravityModelTier::from_effort(effort);
        let (req, eff) = if tier == AntigravityModelTier::Pro { (DEFAULT_ANTIGRAVITY_MODEL, DEFAULT_ANTIGRAVITY_EFFORT) } else { (tier.as_str(), tier.default_effort()) };
        mk(req, tier, eff, find_antigravity_model_preset(req))
    }
    pub fn resolve_cache_stable_model(model: Option<&str>, effort: Option<ReasoningEffort>) -> AntigravityModelResolution {
        let mut res = Self::resolve_model_with_effort(model, effort);
        if let Some(p) = res.preset {
            if p.dynamic_model_routing && let Some(sid) = p.cache_stable_model_id { res.request_model = sid.into(); if let Some(sp) = find_antigravity_model_preset(sid) { res.preset = Some(sp); } }
            return res;
        }
        let lower = res.request_model.to_ascii_lowercase();
        if has_model_segment(&lower, "orchestrator") {
            let sid = if has_model_segment(&lower, "helium") {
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
            res.request_model = sid.into(); res.preset = find_antigravity_model_preset(sid);
        }
        res
    }
    pub fn extract_conversation_model(payload: &Value) -> Option<String> {
        let conv = payload.get("conversation").unwrap_or(payload);
        conv.get("state").and_then(extract_model_from_container).or_else(|| extract_model_from_container(conv))
            .or_else(|| (!std::ptr::eq(conv, payload)).then(|| extract_model_from_container(payload)).flatten())
    }
    pub fn extract_conversation_project_id(payload: &Value) -> Option<String> {
        let from_obj = |obj: &Value| {
            let map = obj.as_object()?;
            read_first_nonempty_json_str(obj, &["projectId", "project_id"])
                .or_else(|| map.get("project").and_then(|p| read_first_nonempty_json_str(p, &["id", "projectId", "project_id"])))
                .or_else(|| ["state", "metadata"].iter().find_map(|k| map.get(*k).and_then(|s| read_first_nonempty_json_str(s, &["projectId", "project_id"]))))
        };
        let conv = payload.get("conversation").unwrap_or(payload);
        from_obj(conv).or_else(|| (!std::ptr::eq(conv, payload)).then(|| from_obj(payload)).flatten())
    }

    pub async fn list_projects(&self) -> LokiroResult<Vec<AntigravityProjectInfo>> {
        let (cache_key, ttl) = (self.projects_cache_key(), Duration::from_secs(30));
        if let Some(cached) = projects_cache().get(&cache_key, ttl) { return Ok(cached); }
        let (mut results, mut ls_err) = (Vec::new(), None);
        for (svc, method, body, parse_fn) in [
            ("product.v1.ProjectService", "ListProjects", json!({}), parse_projects_list_response as fn(&Value) -> Vec<AntigravityProjectInfo>),
            ("product.v1.ConversationService", "ListProjects", json!({}), parse_projects_list_response),
            ("product.v1.ConversationService", "ListConversations", json!({ "pageSize": 100 }), parse_projects_from_conversations_response),
        ] {
            match self.call_connect_method(svc, method, &body).await {
                Ok(val) => { results = parse_fn(&val); ls_err = None; break; }
                Err((st, msg)) if is_connect_unimplemented_error(st, &msg) => continue,
                Err((_, msg)) => { ls_err = Some(msg); break; }
            }
        }
        let mut has_local = false;
        if let Some(ref paths) = self.local_discovery_paths {
            let local = discover_local_antigravity_projects(paths).await;
            if !local.is_empty() { has_local = true; results = merge_all_projects(results.into_iter().chain(local)); }
        }
        if !has_local && let Some(msg) = ls_err { return Err(LokiroError::Runtime(msg)); }
        projects_cache().insert(cache_key, results.clone(), ttl);
        Ok(results)
    }
    pub async fn create_project(&self, name: &str, root_path: &Path) -> LokiroResult<Option<AntigravityProjectInfo>> {
        let root = normalize_antigravity_project_path(&root_path.to_string_lossy());
        if root.is_empty() { return Ok(None); }
        let eff = non_empty_trimmed(name).map(ToString::to_string).unwrap_or_else(|| default_workspace_name_from_path(&root));
        match self.call_connect_method("product.v1.ProjectService", "CreateProject", &json!({ "name": eff, "displayName": eff, "rootPath": root, "workspacePaths": [root] })).await {
            Ok(val) => {
                let Some(mut info) = parse_project_info(val.get("project").unwrap_or(&val)) else { return Ok(None); };
                if info.workspace_paths.is_empty() { info.workspace_paths.push(root); }
                projects_cache().remove(&self.projects_cache_key());
                Ok(Some(info))
            }
            Err((st, msg)) if is_connect_unimplemented_error(st, &msg) => Ok(None),
            Err((_, msg)) => Err(LokiroError::Runtime(msg)),
        }
    }
    pub async fn resolve_project_for_workspace(&self, workspace_root: &Path, workspace_name: Option<&str>, metadata: &Value) -> LokiroResult<AntigravityProjectResolution> {
        let host_norm = read_nonempty_json_str(metadata, "host_workspace_root").map(PathBuf::from).or_else(|| self.host_workspace_root.clone())
            .as_deref().map(|p| resolve_workspace_root_for_comparison(&p.to_string_lossy(), None)).filter(|s| !s.is_empty());
        let ws_root = resolve_effective_workspace_root(workspace_root, metadata, host_norm.as_deref().map(Path::new));
        let ws_key = workspace_path_key(&ws_root);
        let is_host_matched = host_norm.as_deref().map(workspace_path_key).is_some_and(|hk| !hk.is_empty() && !ws_key.is_empty() && hk == ws_key);
        let mk_res = |project_id, source: &str, matched_path, mismatch_reason| AntigravityProjectResolution {
            project_id, source: source.into(), matched_path, workspace_root: ws_root.clone(), host_workspace_root: host_norm.clone(), mismatch_reason,
        };
        let mut bound_to_codex = false;
        if let Some(pid) = extract_explicit_project_id(metadata) {
            if is_standalone_antigravity_project_id(&pid) { return Ok(mk_res(None, "standalone_binding", None, None)); }
            if is_codex_project_id(&pid) { bound_to_codex = true; }
            else { return Ok(mk_res(Some(pid), "workspace_binding", (!ws_root.is_empty()).then(|| ws_root.clone()), None)); }
        }
        if is_host_matched && let Some(host_pid) = self.project_id.clone() { return Ok(mk_res(Some(host_pid), "host_env_matched", host_norm.clone(), None)); }
        if self.auto_resolve_project && !ws_key.is_empty() {
            if let Ok(projects) = self.list_projects().await {
                for p in projects.into_iter().filter(|p| !is_standalone_antigravity_project_id(&p.id) && !is_codex_project_id(&p.id)) {
                    if let Some(m) = p.workspace_paths.iter().find(|c| antigravity_project_path_matches(&ws_root, c)) { return Ok(mk_res(Some(p.id), "ls_project_match", Some(normalize_antigravity_project_path(m)), None)); }
                }
            }
            if !bound_to_codex {
                let derived = workspace_name.and_then(non_empty_trimmed).map(ToString::to_string).or_else(|| read_nonempty_json_str(metadata, "workspace_name")).unwrap_or_else(|| default_workspace_name_from_path(&ws_root));
                if let Ok(Some(created)) = self.create_project(&derived, Path::new(&ws_root)).await { return Ok(mk_res(Some(created.id), "ls_project_created", Some(ws_root.clone()), None)); }
            }
        }
        if bound_to_codex { return Ok(mk_res(None, "codex_binding_standalone", None, None)); }
        if paths_differ(host_norm.as_deref(), &ws_root) && let Some(host_pid) = self.project_id.clone() {
            let reason = format!("Target workspace '{ws_root}' does not match host Antigravity workspace '{}' (host projectId '{host_pid}')", host_norm.as_deref().unwrap_or("<unknown>"));
            if metadata.get("allow_host_project_fallback").and_then(Value::as_bool).unwrap_or(false) { return Ok(mk_res(Some(host_pid), "host_fallback_allowed", None, Some(reason))); }
            if self.require_bound_project || metadata.get("require_antigravity_project").and_then(Value::as_bool).unwrap_or(false) {
                return Err(LokiroError::Runtime(format!("Refusing to create Antigravity conversation in mismatched host project: {reason}. Open '{ws_root}' in Antigravity so the Language Server registers its project, or bind `antigravity_project_id` on this Lokiro workspace.")));
            }
            return Ok(mk_res(None, "standalone_outside_project", None, None));
        }
        Ok(mk_res(self.project_id.clone(), if self.project_id.is_some() { "default_env" } else { "unresolved" }, None, None))
    }

    pub async fn get_conversation(&self, conversation_id: &str) -> LokiroResult<Value> {
        self.call_service("GetConversation", &json!({ "conversationId": conversation_id })).await.map_err(|(_, msg)| LokiroError::Runtime(msg))
    }
    async fn resolve_initial_model(&self, payload: &Value, conv_id: &str) -> Option<String> {
        if let Some(m) = Self::extract_conversation_model(payload) { return Some(m); }
        poll_transcript_state_async(self.brain_dir.clone(), conv_id.to_string(), None, TranscriptModelScanMode::TailThenFull).await.1
    }

    pub async fn attach_and_wait(
        &self, step_id: String, task_id: String, conversation_id: String, model_hint: Option<String>, events: mpsc::Sender<AdapterEvent>,
    ) -> LokiroResult<ExecutionOutcome> {
        self.attach_and_wait_with_options(step_id, task_id, conversation_id, model_hint, false, events).await
    }

    pub async fn attach_and_wait_with_options(
        &self, step_id: String, task_id: String, conversation_id: String, model_hint: Option<String>, capture_waiting_for_user: bool, events: mpsc::Sender<AdapterEvent>,
    ) -> LokiroResult<ExecutionOutcome> {
        let (started_at, sink) = (Instant::now(), EventSink::new(&events, &step_id));
        let initial_resp = self.get_conversation(&conversation_id).await?;
        let resolved_model = self.resolve_initial_model(&initial_resp, &conversation_id).await;
        let fallback_hint = model_hint.as_deref().and_then(non_empty_trimmed).map(ToString::to_string);
        let effective_model = resolved_model.clone().or_else(|| fallback_hint.clone()).unwrap_or_else(|| "antigravity".into());
        let requested_model = fallback_hint.clone().unwrap_or_else(|| effective_model.clone());
        let view = view_conv_state(&initial_resp, "RUN_STATE_IDLE");
        fail_if_terminal_state(sink, &conversation_id, &effective_model, &view).await?;

        let mut seed = PollSeed { conv_id: conversation_id, requested_model, effective_model, resolved_model, initial_update_time: None, initial_summary: view.summary.map(ToString::to_string), saw_running: true, started_at };
        let (final_conv, waiting_run_state) = if view.run_state == "RUN_STATE_IDLE" { (view.conv.clone(), None) } else {
            emit_ag_state(sink, &seed.conv_id, &seed.effective_model, view.run_state, seed.initial_summary.clone()).await;
            match self.poll_conversation_until_done(sink, &mut seed, capture_waiting_for_user).await? {
                PollConversationOutcome::Completed(c) => (c, None),
                PollConversationOutcome::WaitingForUser { conversation, run_state } => (conversation, Some(run_state)),
            }
        };
        let returned_project_id = Self::extract_conversation_project_id(&final_conv);
        let extra = OutcomeExtra {
            configured_model: fallback_hint, project_id: returned_project_id.clone(), returned_project_id,
            host_workspace_root: self.host_workspace_root.as_deref().map(|p| normalize_antigravity_project_path(&p.to_string_lossy())),
            waiting_run_state,
            ..Default::default()
        };
        Ok(self.finalize_conversation_outcome(sink, &task_id, seed, final_conv, extra).await)
    }

    async fn poll_conversation_until_done(&self, sink: EventSink<'_>, seed: &mut PollSeed, capture_waiting_for_user: bool) -> LokiroResult<PollConversationOutcome> {
        fn track_change(cur: Option<&str>, prev: &mut Option<String>) -> bool {
            let chg = cur.is_some() && cur != prev.as_deref();
            if chg { *prev = cur.map(ToString::to_string); }
            chg
        }
        fn resolved_msg(seed: &PollSeed) -> String {
            format!("Antigravity conversation {} resolved model {} (requested {})", seed.conv_id, seed.effective_model, seed.requested_model)
        }
        fn stall_err(conv_id: &str, detail: &str, since: Instant, timeout: Duration) -> LokiroError {
            LokiroError::Runtime(format!("Antigravity conversation {conv_id} stalled in {detail} for {:.1}s (timeout {:.1}s)", since.elapsed().as_secs_f64(), timeout.as_secs_f64()))
        }
        let (_guard, mut cancel_rx) = self.cancellations.register(sink.step_id);
        let (mut polls, mut waiting_polls, mut last_activity_at) = (0u32, 0u32, Instant::now());
        let (mut last_waiting, mut last_title): (Option<String>, Option<String>) = (None, None);
        let (mut last_summary, mut last_raw_summary, mut last_update) = (seed.initial_summary.clone(), seed.initial_summary.clone(), seed.initial_update_time.clone());
        let mut last_activity_fp = poll_transcript_state_async(self.brain_dir.clone(), seed.conv_id.clone(), None, TranscriptModelScanMode::FingerprintOnly).await.0;
        let mut last_model_fp = if seed.resolved_model.is_some() { last_activity_fp } else { None };

        loop {
            tokio::select! {
                _ = &mut cancel_rx => return Err(LokiroError::Runtime(format!("step {} cancelled (Antigravity conversation {})", sink.step_id, seed.conv_id))),
                _ = tokio::time::sleep(self.next_poll_delay(polls)) => {
                    polls += 1;
                    let resp = self.get_conversation(&seed.conv_id).await?;
                    let rpc_model = Self::extract_conversation_model(&resp);
                    let mode = if rpc_model.is_some() { TranscriptModelScanMode::FingerprintOnly } else if seed.resolved_model.is_some() { TranscriptModelScanMode::IncrementalTailOnly } else { TranscriptModelScanMode::TailThenFull };
                    let (snap_fp, snap_model) = poll_transcript_state_async(self.brain_dir.clone(), seed.conv_id.clone(), last_model_fp, mode).await;
                    if snap_fp.is_some() { last_model_fp = snap_fp; }
                    let tx_changed = snap_fp.is_some() && snap_fp != last_activity_fp;
                    if tx_changed { last_activity_fp = snap_fp; }
                    let polled_model = rpc_model.or(snap_model);
                    let model_changed = polled_model.as_deref().is_some_and(|n| n != seed.effective_model.as_str());
                    if let Some(m) = polled_model { seed.resolved_model = Some(m.clone()); seed.effective_model = m; }

                    let view = view_conv_state(&resp, "RUN_STATE_IDLE");
                    let gen_title = extract_generated_conversation_title(view.conv);
                    let title_updated = gen_title.is_some() && gen_title != last_title;
                    let event_summary = if title_updated { gen_title.as_deref() } else if view.summary.is_some_and(|s| !is_generic_conversation_summary(s)) { view.summary } else { gen_title.as_deref().or(view.summary) };
                    let update_prog = track_change(view.update_time, &mut last_update);
                    let raw_prog = track_change(view.summary, &mut last_raw_summary);
                    if update_prog || raw_prog || title_updated || model_changed || tx_changed { last_activity_at = Instant::now(); }
                    if !is_waiting_for_user_run_state(view.run_state) { waiting_polls = 0; last_waiting = None; }

                    match view.run_state {
                        "RUN_STATE_RUNNING" => {
                            let mut emitted = false;
                            if !seed.saw_running || event_summary != last_summary.as_deref() || title_updated || model_changed {
                                if !seed.saw_running {
                                    seed.saw_running = true; last_activity_at = Instant::now();
                                    sink.progress(Some(60), format!("Antigravity conversation {} ({}) is running", seed.conv_id, seed.effective_model)).await;
                                } else if model_changed { sink.progress(Some(60), resolved_msg(seed)).await; }
                                last_summary = event_summary.map(ToString::to_string);
                                if gen_title.is_some() { last_title = gen_title; }
                                emit_ag_state(sink, &seed.conv_id, &seed.effective_model, "RUN_STATE_RUNNING", last_summary.clone()).await;
                                emitted = true;
                            }
                            if !emitted && (tx_changed || update_prog) { sink.progress(Some(65), format!("Antigravity conversation {} active progress detected", seed.conv_id)).await; }
                            if last_activity_at.elapsed() >= self.stall_timeout { return Err(stall_err(&seed.conv_id, "RUN_STATE_RUNNING with no updateTime, summary, or transcript activity", last_activity_at, self.stall_timeout)); }
                        }
                        s if is_terminal_run_state(s) => fail_if_terminal_state(sink, &seed.conv_id, &seed.effective_model, &view).await?,
                        s if is_waiting_for_user_run_state(s) => {
                            waiting_polls += 1;
                            if last_waiting.as_deref() != Some(s) || view.summary != last_summary.as_deref() {
                                if waiting_polls == 1 { sink.progress(Some(85), format!("Antigravity conversation {} entered waiting state {s}", seed.conv_id)).await; }
                                last_waiting = Some(s.into()); last_summary = view.summary.map(ToString::to_string);
                                emit_ag_state(sink, &seed.conv_id, &seed.effective_model, s, last_summary.clone()).await;
                            }
                            if waiting_polls >= self.waiting_state_max_polls {
                                if capture_waiting_for_user && is_capturable_waiting_for_user_state(s) {
                                    let captured_state = s.to_string();
                                    sink.progress(Some(90), format!("Captured Antigravity waiting-for-user state {captured_state} on conversation {} for dialogue triage", seed.conv_id)).await;
                                    return Ok(PollConversationOutcome::WaitingForUser {
                                        conversation: view.conv.clone(),
                                        run_state: captured_state,
                                    });
                                }
                                return Err(LokiroError::Runtime(format!("Antigravity conversation {} stalled in waiting state {s} after {waiting_polls} poll(s) waiting for manual user input", seed.conv_id)));
                            }
                        }
                        "RUN_STATE_IDLE" => {
                            let upd_chg = view.update_time.is_some_and(|t| Some(t) != seed.initial_update_time.as_deref());
                            let sum_chg = view.summary.is_some_and(|s| Some(s) != seed.initial_summary.as_deref());
                            if seed.saw_running || upd_chg || sum_chg || polls >= 8 {
                                if model_changed { sink.progress(Some(90), resolved_msg(seed)).await; }
                                return Ok(PollConversationOutcome::Completed(view.conv.clone()));
                            }
                            if model_changed {
                                sink.progress(Some(45), resolved_msg(seed)).await;
                                emit_ag_state(sink, &seed.conv_id, &seed.effective_model, "starting", view.summary.map(ToString::to_string)).await;
                            }
                        }
                        other if last_activity_at.elapsed() >= self.stall_timeout => return Err(stall_err(&seed.conv_id, &format!("state {other} with no activity"), last_activity_at, self.stall_timeout)),
                        _ => {}
                    }
                }
            }
        }
    }

    async fn finalize_conversation_outcome(&self, sink: EventSink<'_>, task_id: &str, seed: PollSeed, final_conv: Value, extra: OutcomeExtra<'_>) -> ExecutionOutcome {
        let conv_id = seed.conv_id;
        let assistant_text = read_transcript_last_assistant_text_async(self.brain_dir.clone(), conv_id.clone()).await;
        let raw_summary = final_conv.get("state").and_then(|s| s.get("summary")).and_then(Value::as_str).and_then(non_empty_trimmed);
        let waiting_assistant_text = extra.waiting_run_state.as_ref().map(|_| {
            assistant_text.clone()
                .or_else(|| raw_summary.filter(|s| !is_generic_conversation_summary(s)).map(ToString::to_string))
                .unwrap_or_default()
        });
        let conv_summary = if let Some(ref waiting_state) = extra.waiting_run_state {
            match (assistant_text.as_deref(), raw_summary) {
                (Some(t), _) => t.to_string(),
                (None, Some(s)) => s.to_string(),
                (None, None) => format!("Antigravity conversation {conv_id} waiting for user input ({waiting_state})"),
            }
        } else {
            match (raw_summary, assistant_text.as_deref()) {
                (Some(s), Some(t)) if is_generic_conversation_summary(s) => t.to_string(),
                (Some(s), _) => s.to_string(),
                (None, Some(t)) => t.to_string(),
                (None, None) => format!("Antigravity conversation {conv_id} completed task {task_id}"),
            }
        };
        let returned_project_id = extra.returned_project_id.clone().or_else(|| Self::extract_conversation_project_id(&final_conv));
        let mut project_mismatch = extra.project_mismatch;
        if !project_mismatch && let (Some(exp), Some(act)) = (extra.project_id.as_deref(), returned_project_id.as_deref()) && exp != act {
            project_mismatch = true;
            sink.progress(Some(95), format!("Warning: Antigravity conversation {conv_id} belongs to project '{act}', expected '{exp}'")).await;
        }
        let mut telemetry = json!({
            "conversation_id": conv_id, "configured_model": extra.configured_model, "requested_model": seed.requested_model,
            "effective_model": seed.effective_model, "resolved_model": seed.resolved_model, "fallback_tier": extra.fallback_tier,
            "fallback_used": extra.fallback_used, "project_id": extra.project_id, "project_resolution_source": extra.project_resolution_source,
            "returned_project_id": returned_project_id, "project_mismatch": project_mismatch,
            "workspace_root": extra.workspace_root, "host_workspace_root": extra.host_workspace_root, "conversation": final_conv,
        });
        if let Some(obj) = telemetry.as_object_mut() {
            if let Some(title) = extract_generated_conversation_title(&final_conv) { obj.insert("generated_title".into(), json!(title)); }
            if let Some(ref waiting_state) = extra.waiting_run_state {
                obj.insert("waiting_for_user".into(), json!(true));
                obj.insert("waiting_run_state".into(), json!(waiting_state));
                obj.insert("assistant_text".into(), json!(waiting_assistant_text.as_deref().unwrap_or("")));
            } else if let Some(text) = &assistant_text {
                obj.insert("assistant_text".into(), json!(text));
            }
            if let Some(p) = &extra.subagent_policy { obj.insert("subagent_assist".into(), json!(p.enabled)); obj.insert("subagent_max_parallel".into(), json!(p.max_parallel_subagents)); }
        }
        let spec = UsageSpec { reported: extract_usage_from_json(&telemetry).or_else(|| extract_usage_from_json(&final_conv)), model: &seed.effective_model, prompt_tokens: estimate_tokens(extra.prompt_for_estimate) as u64, started_at: seed.started_at, first_delta_at: None, tool_calls: None };
        let usage = finalize_usage_stats(spec, estimate_tokens(&conv_summary) as u64);
        let final_run_state = extra.waiting_run_state.as_deref().unwrap_or("RUN_STATE_IDLE");
        sink.usage(&usage).await;
        emit_ag_state(sink, &conv_id, &seed.effective_model, final_run_state, Some(conv_summary.clone())).await;
        sink.completed(&conv_summary, Some(telemetry.clone())).await;
        ExecutionOutcome { step_id: sink.step_id.into(), summary: conv_summary, changed_files: Vec::new(), raw_output: Some(telemetry), usage: Some(usage), completed_at: Utc::now() }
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

    async fn call_service(&self, method: &str, body: &Value) -> Result<Value, (StatusCode, String)> { self.call_connect_method("product.v1.ConversationService", method, body).await }
    pub async fn call_connect_method(&self, service: &str, method: &str, body: &Value) -> Result<Value, (StatusCode, String)> {
        let short = service.rsplit('.').next().unwrap_or(service);
        let resp = self.client.post(format!("{}/{service}/{method}", self.base_url))
            .header("Content-Type", "application/json").header("Connect-Protocol-Version", "1").header("x-antigravity-csrf-token", &self.csrf_token)
            .json(body).send().await.map_err(|err| {
                let suffix = if err.is_connect() { " (local Antigravity Language Server unreachable; if Antigravity restarted, restart lokiro serve to refresh ANTIGRAVITY_LS_ADDRESS/ANTIGRAVITY_CSRF_TOKEN)" } else { "" };
                (StatusCode::BAD_GATEWAY, format!("{short}/{method} request failed: {err}{suffix}"))
            })?;
        let (status, text) = (resp.status(), resp.text().await.unwrap_or_default());
        if !status.is_success() { return Err((status, format!("{short}/{method} HTTP {status}: {text}"))); }
        serde_json::from_str(&text).map_err(|err| (StatusCode::BAD_GATEWAY, format!("{short}/{method} invalid JSON: {err}")))
    }
    async fn create_with_model_fallbacks(&self, body: &mut Value, title_src: &str, res: &AntigravityModelResolution) -> LokiroResult<(Value, String, bool)> {
        let (req, tier_str) = (res.request_model.as_str(), res.fallback_tier.as_str());
        let mut models = vec![req.to_string()];
        let req_lower = req.to_ascii_lowercase();
        if has_model_segment(&req_lower, "orchestrator") {
            let stable = Self::resolve_cache_stable_model(Some(req), None).request_model;
            if stable != req && stable != tier_str && !models.contains(&stable) { models.push(stable); }
        }
        if res.fallback_tier == AntigravityModelTier::Pro
            && req != FALLBACK_ANTIGRAVITY_NEON_MODEL
            && req != tier_str
            && !models.iter().any(|m| m == FALLBACK_ANTIGRAVITY_NEON_MODEL)
        { models.push(FALLBACK_ANTIGRAVITY_NEON_MODEL.into()); }
        if req != tier_str && !models.iter().any(|m| m == tier_str) { models.push(tier_str.into()); }
        let mut last_err = String::new();
        for (idx, model) in models.into_iter().enumerate() {
            if idx > 0 { body["model"] = json!(model); }
            let attempt = match self.call_service("CreateConversation", body).await {
                Err((st, msg)) if body.get("title").is_none() && is_title_required_create_error(st, &msg) => {
                    body["title"] = json!(compact_fallback_conversation_title(title_src));
                    self.call_service("CreateConversation", body).await
                }
                other => other,
            };
            match attempt {
                Ok(v) => return Ok((v, model, idx > 0)),
                Err((st, msg)) => { last_err = msg; if !matches!(st, StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND | StatusCode::UNPROCESSABLE_ENTITY) { break; } }
            }
        }
        Err(LokiroError::Runtime(last_err))
    }
}

enum PollConversationOutcome {
    Completed(Value),
    WaitingForUser { conversation: Value, run_state: String },
}
impl RuntimeAdapter for AntigravityConversationAdapter {
    fn name(&self) -> &'static str { "antigravity-conversation" }
    fn provider(&self) -> AgentProvider { AgentProvider::Antigravity }
    fn transport(&self) -> AgentTransport { AgentTransport::AntigravityConversation }
    fn health_check(&self) -> BoxFuture<'_, LokiroResult<RuntimeHealth>> { Box::pin(async { Ok(detect_local_runtimes().await) }) }
    fn cancel(&self, step_id: &str) -> BoxFuture<'_, LokiroResult<()>> { self.cancellations.cancel_future(step_id) }

    fn execute(&self, ctx: ExecutionContext, events: mpsc::Sender<AdapterEvent>) -> BoxFuture<'_, LokiroResult<ExecutionOutcome>> {
        let adapter = self.clone();
        Box::pin(async move {
            let sink = EventSink::new(&events, &ctx.step_id);
            sink.started(AgentProvider::Antigravity, AgentTransport::AntigravityConversation).await;
            let ws_short = lokiro_core::short_id(ctx.workspace_id.trim());
            let explicit_title = ctx.metadata.get("force_conversation_title").and_then(Value::as_bool).unwrap_or(false)
                .then(|| read_nonempty_json_str(&ctx.metadata, "conversation_title")).flatten().map(|s| compact_fallback_conversation_title(&s)).filter(|s| !s.is_empty());
            let prefer_stable = adapter.prefer_cache_stable_model || ctx.metadata.get("prefer_cache_stable_model").and_then(Value::as_bool).unwrap_or(false);
            let res = if prefer_stable { Self::resolve_cache_stable_model(ctx.model.as_deref(), ctx.effort) } else { Self::resolve_model_with_effort(ctx.model.as_deref(), ctx.effort) };
            let subagent_policy = ctx.subagent_policy();
            let mut tags = vec!["lokiro".into(), "automated".into(), format!("workspace:{ws_short}"), (if subagent_policy.enabled { "subagents-enabled" } else { "subagents-disabled" }).into()];
            if let Some(extra) = ctx.metadata.get("conversation_tags").and_then(Value::as_array) {
                for t in extra.iter().filter_map(Value::as_str).filter_map(non_empty_trimmed) { if !tags.iter().any(|e| e == t) { tags.push(t.to_string()); } }
            }
            let ws_label = read_nonempty_json_str(&ctx.metadata, "workspace_name")
                .or_else(|| ctx.workspace_root.file_name().and_then(std::ffi::OsStr::to_str).and_then(non_empty_trimmed).filter(|s| *s != "." && *s != "..").map(ToString::to_string))
                .unwrap_or_else(|| ws_short.clone());
            let proj_res = adapter.resolve_project_for_workspace(&ctx.workspace_root, Some(&ws_label), &ctx.metadata).await?;
            let capture_waiting_for_user = ctx.capture_waiting_for_user();
            let mut fallback_enrichment = None;
            if let Some(SessionContinuation::Resume { session_id }) = ctx.session_continuation.as_ref() && let Some(prior_id) = non_empty_trimmed(session_id) {
                let resume_started = Instant::now();
                let (msg, prior_sum) = match adapter.get_conversation(prior_id).await {
                    Ok(prior_resp) => {
                        let view = view_conv_state(&prior_resp, "RUN_STATE_IDLE");
                        if view.run_state == "RUN_STATE_RUNNING" {
                            let resolved_model = adapter.resolve_initial_model(&prior_resp, prior_id).await;
                            let effective_model = resolved_model.clone().unwrap_or_else(|| res.request_model.clone());
                            let initial_pid = Self::extract_conversation_project_id(&prior_resp);
                            sink.progress(Some(35), format!("Re-attaching to active Antigravity conversation {prior_id} ({effective_model})")).await;
                            emit_ag_state(sink, prior_id, &effective_model, "RUN_STATE_RUNNING", view.summary.map(ToString::to_string)).await;
                            let mut seed = PollSeed { conv_id: prior_id.into(), requested_model: res.request_model.clone(), effective_model, resolved_model, initial_update_time: view.update_time.map(ToString::to_string), initial_summary: view.summary.map(ToString::to_string), saw_running: true, started_at: resume_started };
                            let (final_conv, waiting_run_state) = match adapter.poll_conversation_until_done(sink, &mut seed, capture_waiting_for_user).await? {
                                PollConversationOutcome::Completed(c) => (c, None),
                                PollConversationOutcome::WaitingForUser { conversation, run_state } => (conversation, Some(run_state)),
                            };
                            let extra = OutcomeExtra::from_exec(&res, proj_res, false, &ctx.prompt, Self::extract_conversation_project_id(&final_conv).or(initial_pid), false, subagent_policy)
                                .with_waiting_run_state(waiting_run_state);
                            return Ok(adapter.finalize_conversation_outcome(sink, &ctx.task.id, seed, final_conv, extra).await);
                        }
                        (format!("Prior Antigravity conversation {prior_id} is in state {}; starting continuation conversation with prior context", view.run_state), view.summary.map(ToString::to_string))
                    }
                    Err(err) => (format!("Could not query prior Antigravity conversation {prior_id} ({err}); falling back to CreateConversation with prior transcript context"), None),
                };
                sink.progress(Some(20), msg).await;
                fallback_enrichment = build_prior_conversation_fallback_context(
                    adapter.brain_dir.clone(), prior_id, prior_sum.as_deref(),
                    &ctx.conversation_history, &ctx.metadata, Some(&ctx.working_dir),
                ).await;
            }
            let base_prompt = if ctx.session_continuation.is_some() { read_nonempty_json_str(&ctx.metadata, "fallback_full_prompt").unwrap_or_else(|| ctx.prompt.clone()) } else { ctx.prompt.clone() };
            let mut effective_prompt = compose_prompt_with_prefix(ctx.system_prompt.as_deref(), &base_prompt);
            if let Some(enr) = fallback_enrichment.as_deref().and_then(non_empty_trimmed) {
                if !effective_prompt.is_empty() { effective_prompt.push_str("\n\n"); }
                effective_prompt.push_str(enr);
            }
            let mut create_body = json!({ "model": res.request_model, "tags": tags, "prompt": [{ "text": effective_prompt }] });
            if let Some(ref title) = explicit_title { create_body["title"] = json!(title); }
            if let Some(pid) = proj_res.project_id.as_deref() { create_body["projectId"] = json!(pid); }
            let title_src = read_nonempty_json_str(&ctx.metadata, "conversation_title").unwrap_or_else(|| ctx.task.title.clone());
            let started_at = Instant::now();
            let (created, sent_model, fallback_used) = adapter.create_with_model_fallbacks(&mut create_body, &title_src, &res).await?;
            let conv_id = created.pointer("/conversation/id").and_then(Value::as_str).ok_or_else(|| LokiroError::Runtime("ConversationService/CreateConversation response missing conversation.id".into()))?.to_string();
            let view = view_conv_state(&created, "starting");
            let init_event_summary = extract_generated_conversation_title(&created).or_else(|| view.summary.map(ToString::to_string));
            let resolved_model = Self::extract_conversation_model(&created);
            let effective_model = resolved_model.clone().unwrap_or_else(|| sent_model.clone());
            let req_m = &res.request_model;
            let progress_msg = match (fallback_used, resolved_model.as_deref()) {
                (true, Some(r)) if r != sent_model => format!("Started Antigravity conversation {conv_id} with model {effective_model} (fallback from {req_m} via tier {sent_model}; resolved {r})"),
                (true, _) => format!("Started Antigravity conversation {conv_id} with model {effective_model} (fallback from {req_m})"),
                (false, Some(r)) if r != req_m => format!("Started Antigravity conversation {conv_id} with model {effective_model} (requested {req_m}; resolved {r})"),
                _ => format!("Started Antigravity conversation {conv_id} with model {effective_model}"),
            };
            sink.progress(Some(30), progress_msg).await;
            let initial_pid = Self::extract_conversation_project_id(&created);
            let is_cross_ws = paths_differ(proj_res.host_workspace_root.as_deref(), &proj_res.workspace_root);
            let (mut project_mismatch, mut detail) = (proj_res.mismatch_reason.is_some(), proj_res.mismatch_reason.clone());
            if let Some(ref actual) = initial_pid {
                if let Some(exp) = proj_res.project_id.as_deref() {
                    if actual != exp { project_mismatch = true; detail = Some(format!("Antigravity conversation {conv_id} was created in project '{actual}', expected '{exp}' for workspace '{}'", proj_res.workspace_root)); }
                } else if is_cross_ws && adapter.project_id.as_deref() == Some(actual.as_str()) {
                    project_mismatch = true; detail = Some(format!("Antigravity conversation {conv_id} for non-host workspace '{}' landed in host project '{actual}'", proj_res.workspace_root));
                }
            }
            if project_mismatch { sink.progress(Some(32), format!("Warning: {}", detail.unwrap_or_else(|| format!("Warning: Antigravity conversation {conv_id} project mismatch for workspace '{}'", proj_res.workspace_root)))).await; }
            emit_ag_state(sink, &conv_id, &effective_model, if view.run_state == "RUN_STATE_RUNNING" { "RUN_STATE_RUNNING" } else { "starting" }, init_event_summary).await;
            let mut seed = PollSeed { conv_id: conv_id.clone(), requested_model: res.request_model.clone(), effective_model, resolved_model, initial_update_time: view.update_time.map(ToString::to_string), initial_summary: view.summary.map(ToString::to_string), saw_running: view.run_state == "RUN_STATE_RUNNING", started_at };
            let (final_conv, waiting_run_state) = match adapter.poll_conversation_until_done(sink, &mut seed, capture_waiting_for_user).await? {
                PollConversationOutcome::Completed(c) => (c, None),
                PollConversationOutcome::WaitingForUser { conversation, run_state } => (conversation, Some(run_state)),
            };
            let returned_pid = Self::extract_conversation_project_id(&final_conv).or(initial_pid);
            if !project_mismatch && let Some(ref actual) = returned_pid && is_cross_ws && proj_res.source != "workspace_binding" && adapter.project_id.as_deref() == Some(actual.as_str()) {
                project_mismatch = true;
                sink.progress(Some(95), format!("Warning: Antigravity conversation {conv_id} for non-host workspace '{}' belongs to host project '{actual}'", proj_res.workspace_root)).await;
            }
            let extra = OutcomeExtra::from_exec(&res, proj_res, fallback_used, &effective_prompt, returned_pid, project_mismatch, subagent_policy)
                .with_waiting_run_state(waiting_run_state);
            Ok(adapter.finalize_conversation_outcome(sink, &ctx.task.id, seed, final_conv, extra).await)
        })
    }
}

const MODEL_KEYS: &[&str] = &["resolvedModel", "resolved_model", "effectiveModel", "effective_model", "actualModel", "actual_model", "activeModel", "active_model", "currentModel", "current_model", "selectedModel", "selected_model", "modelId", "model_id", "modelName", "model_name", "model"];
const TRANSCRIPT_TAIL_BYTES: u64 = 64 * 1024;
type TranscriptFingerprint = (u64, Option<SystemTime>);

fn read_model_value(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => non_empty_trimmed(s).map(ToString::to_string),
        Value::Object(map) => MODEL_KEYS.iter().chain(["id", "name"].iter()).find_map(|k| map.get(*k).and_then(read_model_value)),
        _ => None,
    }
}
fn extract_model_from_container(obj: &Value) -> Option<String> {
    let map = obj.as_object()?;
    MODEL_KEYS.iter().find_map(|k| map.get(*k).and_then(read_model_value))
        .or_else(|| ["modelConfig", "model_config", "cascadeConfig", "cascade_config", "config", "metadata"].iter().find_map(|k| map.get(*k).and_then(extract_model_from_container)))
}
fn default_stall_timeout_from_env() -> Duration {
    env_nonempty("LOKIRO_ANTIGRAVITY_STALL_TIMEOUT_SECS").and_then(|v| v.parse::<u64>().ok()).filter(|&s| s > 0).map(Duration::from_secs).unwrap_or_else(|| Duration::from_secs(900))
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
    state_obj.and_then(extract_json_error_message).or_else(|| current_summary.and_then(non_empty_trimmed).map(ToString::to_string)).map(|d| format!(": {d}")).unwrap_or_default()
}
fn char_display_width(ch: char) -> usize {
    match ch as u32 { 0x1100..=0x115F | 0x2E80..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFE10..=0xFE6F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x20000..=0x2FA1F => 2, _ => 1 }
}
fn display_width(s: &str) -> usize { s.chars().map(char_display_width).sum() }

fn strip_templated_title_prefixes(raw: &str) -> String {
    let mut cur = raw.trim().to_string();
    loop {
        let lower = cur.to_ascii_lowercase();
        let next = if let Some(rest) = cur.strip_prefix('[') && let Some(close) = rest.find(']') {
            let tail = rest[close + 1..].trim_start();
            ["lokiro:", "lokiro：", "lokiro shared", "summarize approval:"].iter().any(|p| tail.to_ascii_lowercase().starts_with(p)).then(|| tail.to_string())
        } else if lower.starts_with("lokiro shared") && let Some(colon) = cur.find([':', '：']) && colon <= 48 {
            Some(cur[colon + cur[colon..].chars().next().map_or(1, char::len_utf8)..].trim_start().to_string())
        } else {
            ["lokiro:", "lokiro：", "summarize approval:"].iter().find_map(|p| lower.starts_with(p).then(|| cur[p.len()..].trim_start().to_string()))
        };
        match next { Some(s) if s != cur => cur = s, _ => break }
    }
    cur
}
pub fn compact_fallback_conversation_title(raw: &str) -> String {
    let first_line = raw.lines().filter_map(non_empty_trimmed).next().unwrap_or("");
    let cleaned_owned = strip_templated_title_prefixes(&first_line.split_whitespace().collect::<Vec<_>>().join(" "));
    let cleaned = cleaned_owned.trim_matches(['"', '\'', '`', '“', '”']).trim();
    if cleaned.is_empty() { return "Lokiro Task".into(); }
    const MAX_UNITS: usize = 44;
    if display_width(cleaned) <= MAX_UNITS { return cleaned.to_string(); }
    let (mut units, mut budget_end, mut sentence_cut, mut pause_cut, mut word_cut, mut prev_char) = (0usize, 0usize, None, None, None, None);
    for (idx, ch) in cleaned.char_indices() {
        let w = char_display_width(ch);
        if units + w > MAX_UNITS { break; }
        units += w;
        let next_idx = idx + ch.len_utf8();
        if units < MAX_UNITS { budget_end = next_idx; }
        if units >= MAX_UNITS * 40 / 100 {
            if matches!(ch, '。' | '！' | '？' | '；' | ';') || (matches!(ch, '.' | '!' | '?') && cleaned[next_idx..].starts_with(char::is_whitespace)) { sentence_cut = Some(idx); }
            else if matches!(ch, '，' | '、' | ',' | '：' | ':' | '—' | '–') { pause_cut = Some(idx); }
            else if ch.is_whitespace() && prev_char.is_some_and(|p: char| !p.is_whitespace()) { word_cut = Some(idx); }
        }
        prev_char = Some(ch);
    }
    fn trim_punct(s: &str) -> &str { s.trim().trim_end_matches([',', '.', ';', ':', '-', '—', '–', '，', '。', '；', '：', '、']).trim() }
    if let Some(cut) = sentence_cut.or(pause_cut) { let c = trim_punct(&cleaned[..cut]); if !c.is_empty() { return c.to_string(); } }
    let mut slice = &cleaned[..budget_end];
    if cleaned[budget_end..].chars().next().is_some_and(|c| c.is_ascii_alphanumeric()) && let Some(wc) = word_cut && wc <= budget_end { slice = &cleaned[..wc]; }
    let trimmed = trim_punct(slice);
    if trimmed.is_empty() { "Lokiro Task".into() } else { format!("{trimmed}…") }
}

fn is_title_required_create_error(status: StatusCode, err_msg: &str) -> bool {
    matches!(status, StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY)
        && { let l = err_msg.to_ascii_lowercase(); l.contains("title") && ["required", "missing", "empty", "blank", "must", "invalid"].iter().any(|k| l.contains(k)) }
}
fn is_generic_conversation_summary(summary: &str) -> bool {
    let l = summary.trim().to_ascii_lowercase();
    l.is_empty() || matches!(l.as_str(), "new conversation" | "untitled" | "untitled conversation" | "conversation" | "antigravity conversation" | "running" | "starting" | "idle")
        || ["antigravity conversation ", "lokiro ", "lokiro:", "lokiro："].iter().any(|p| l.starts_with(p))
        || l.strip_prefix('[').and_then(|r| r.split_once(']')).is_some_and(|(_, tail)| { let t = tail.trim_start(); ["lokiro:", "lokiro：", "lokiro "].iter().any(|p| t.starts_with(p)) })
}
fn is_non_title_status_text(candidate: &str) -> bool {
    let t = candidate.trim();
    if t.is_empty() || t.contains(['\n', '\r']) || is_generic_conversation_summary(t) { return true; }
    let l = t.to_ascii_lowercase();
    matches!(l.as_str(), "done" | "completed" | "complete" | "decomposed" | "finished" | "success" | "succeeded" | "ok" | "error" | "failed" | "cancelled" | "canceled")
        || ["{", "[", "```", "http://", "https://", "error:", "failed:", "summarize approval:"].iter().any(|p| l.starts_with(p))
}
pub fn extract_generated_conversation_title(conv: &Value) -> Option<String> {
    let inner = conv.get("conversation").unwrap_or(conv);
    let state = inner.get("state");
    for raw in [inner.get("title"), state.and_then(|s| s.get("title"))].into_iter().flatten().filter_map(Value::as_str) {
        let t = raw.trim();
        if (2..=80).contains(&display_width(t)) && !is_non_title_status_text(t) { return Some(t.to_string()); }
    }
    state.and_then(|s| s.get("summary")).and_then(Value::as_str).map(str::trim)
        .filter(|t| (4..=64).contains(&display_width(t)) && !is_non_title_status_text(t)).map(ToString::to_string)
}

fn resolve_transcript_path(brain_dir_override: Option<PathBuf>, conv_id: &str) -> Option<PathBuf> {
    let t = non_empty_trimmed(conv_id)?;
    if t.contains(['/', '\\']) || t.contains("..") { return None; }
    let brain_dir = brain_dir_override.or_else(|| env_nonempty("ANTIGRAVITY_BRAIN_DIR").map(PathBuf::from))
        .or_else(|| std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(|h| PathBuf::from(h).join(".gemini").join("antigravity").join("brain")))?;
    Some(brain_dir.join(t).join(".system_generated").join("logs").join("transcript.jsonl"))
}
fn extract_text_from_parts(parts: &[Value]) -> Option<String> {
    let chunks: Vec<&str> = parts.iter().filter_map(|p| match p {
        Value::Object(o) if o.get("thought").and_then(Value::as_bool) != Some(true) => o.get("text").and_then(Value::as_str).and_then(non_empty_trimmed),
        Value::String(s) => non_empty_trimmed(s),
        _ => None,
    }).collect();
    (!chunks.is_empty()).then(|| chunks.join("\n"))
}
fn extract_text_val(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => non_empty_trimmed(s).map(ToString::to_string),
        Value::Array(arr) => extract_text_from_parts(arr),
        Value::Object(map) => ["text", "content"].iter().find_map(|k| map.get(*k).and_then(extract_text_val))
            .or_else(|| map.get("parts").and_then(Value::as_array).and_then(|a| extract_text_from_parts(a))),
        _ => None,
    }
}
fn extract_assistant_text_from_value(val: &Value) -> Option<String> {
    let obj = val.as_object()?;
    let entry_type = obj.get("type").and_then(Value::as_str).map(|s| s.trim().to_ascii_uppercase());
    if entry_type.as_deref().is_some_and(|ty| matches!(ty, "USER_INPUT" | "GENERIC" | "TOOL_RESULT" | "TOOL_OUTPUT" | "TOOL_CALL" | "SYSTEM" | "CHECKPOINT" | "EPH_CONTEXT" | "ERROR")) { return None; }
    let role = obj.get("role").and_then(Value::as_str).map(|s| s.trim().to_ascii_lowercase());
    if role.as_deref().is_some_and(|r| matches!(r, "user" | "system" | "tool")) { return None; }
    let source = obj.get("source").and_then(Value::as_str).map(|s| s.trim().to_ascii_uppercase());
    let is_asst = matches!(entry_type.as_deref(), Some("PLANNER_RESPONSE" | "ASSISTANT_RESPONSE" | "MODEL_RESPONSE" | "ASSISTANT_MESSAGE" | "ASSISTANT" | "NOTIFY_USER" | "RESPONSE" | "MESSAGE"))
        || matches!(role.as_deref(), Some("assistant" | "model"))
        || (source.as_deref() == Some("MODEL") && entry_type.as_deref().is_none_or(|ty| ty.ends_with("RESPONSE") || ty.ends_with("MESSAGE")));
    if !is_asst { return None; }
    let cand = ["response", "output_text", "content", "text", "message"].iter().find_map(|k| obj.get(*k).and_then(extract_text_val))
        .or_else(|| obj.get("parts").and_then(Value::as_array).and_then(|a| extract_text_from_parts(a)))?;
    non_empty_trimmed(&cand).map(|t| core_truncate_utf8_bytes(t, 4 * 1024, ""))
}

fn find_rev_jsonl<R>(raw: &str, needle: &str, f: impl Fn(&Value) -> Option<R>) -> Option<R> {
    raw.lines().rev().find_map(|l| {
        let t = l.trim();
        (t.starts_with('{') && (needle.is_empty() || t.contains(needle)))
            .then(|| serde_json::from_str::<Value>(t).ok()).flatten().and_then(|v| f(&v))
    })
}
fn read_tail_slice(file: &mut std::fs::File, start: u64, cap: u64, drop_partial: bool) -> Option<String> {
    if start > 0 { file.seek(SeekFrom::Start(start)).ok()?; }
    let mut buf = Vec::with_capacity(cap as usize);
    file.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    if drop_partial && let Some((_, rest)) = text.split_once('\n') { return Some(rest.to_string()); }
    Some(text.into_owned())
}
fn read_tail_then_full<R>(path: &Path, file_len: u64, allow_full_when_large: bool, parse: impl Fn(&str) -> Option<R>) -> Option<R> {
    let mut file = std::fs::File::open(path).ok()?;
    if file_len > TRANSCRIPT_TAIL_BYTES {
        if let Some(tail) = read_tail_slice(&mut file, file_len - TRANSCRIPT_TAIL_BYTES, TRANSCRIPT_TAIL_BYTES, true) && let Some(found) = parse(&tail) { return Some(found); }
        if !allow_full_when_large && file_len > 512 * 1024 { return None; }
        file.seek(SeekFrom::Start(0)).ok()?;
    }
    let mut full = String::new();
    file.read_to_string(&mut full).ok()?;
    parse(&full)
}
async fn read_transcript_last_assistant_text_async(brain_dir: Option<PathBuf>, conv_id: String) -> Option<String> {
    tokio::task::spawn_blocking(move || {
        let path = resolve_transcript_path(brain_dir, &conv_id)?;
        read_tail_then_full(&path, std::fs::metadata(&path).ok()?.len(), false, |raw| find_rev_jsonl(raw, "", extract_assistant_text_from_value))
    }).await.ok().flatten()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TranscriptModelScanMode { FingerprintOnly, IncrementalTailOnly, TailThenFull }
fn read_transcript_range_tail(path: &Path, start: u64, file_len: u64) -> Option<String> {
    if file_len <= start { return None; }
    let clamped = start.max(file_len.saturating_sub(TRANSCRIPT_TAIL_BYTES));
    find_rev_jsonl(&read_tail_slice(&mut std::fs::File::open(path).ok()?, clamped, (file_len - clamped).min(TRANSCRIPT_TAIL_BYTES), clamped > start)?, "\"model\"", |v| read_nonempty_json_str(v, "model"))
}
async fn poll_transcript_state_async(brain_dir: Option<PathBuf>, conv_id: String, last_fp: Option<TranscriptFingerprint>, mode: TranscriptModelScanMode) -> (Option<TranscriptFingerprint>, Option<String>) {
    tokio::task::spawn_blocking(move || {
        let Some(path) = resolve_transcript_path(brain_dir, &conv_id) else { return (None, None); };
        let Ok(meta) = std::fs::metadata(&path) else { return (None, None); };
        let (file_len, fp) = (meta.len(), (meta.len(), meta.modified().ok()));
        if last_fp == Some(fp) || mode == TranscriptModelScanMode::FingerprintOnly { return (Some(fp), None); }
        let model = match mode {
            TranscriptModelScanMode::FingerprintOnly => None,
            TranscriptModelScanMode::IncrementalTailOnly => { let prev = last_fp.map(|(l, _)| l).unwrap_or(0); (file_len > prev).then(|| read_transcript_range_tail(&path, prev, file_len)).flatten() }
            TranscriptModelScanMode::TailThenFull => match last_fp {
                Some((prev, _)) if file_len >= prev => read_transcript_range_tail(&path, prev, file_len),
                _ => read_tail_then_full(&path, file_len, true, |raw| find_rev_jsonl(raw, "\"model\"", |v| read_nonempty_json_str(v, "model"))),
            },
        };
        (Some(fp), model)
    }).await.unwrap_or((None, None))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn adaptive_poll_delay_ramps_smoothly_and_respects_custom_poll_interval() {
        let d = AntigravityConversationAdapter::with_endpoint("http://127.0.0.1:9", "tok", None);
        for (p, ms) in [(0, 500), (3, 500), (4, 1000), (7, 1000), (8, 1500), (11, 1500), (12, 2000), (50, 2000)] { assert_eq!(d.next_poll_delay(p), Duration::from_millis(ms)); }
        let custom = d.with_poll_interval(Duration::from_millis(25));
        for p in [0, 1, 5, 10, 20] { assert_eq!(custom.next_poll_delay(p), Duration::from_millis(25)); }
    }
}
