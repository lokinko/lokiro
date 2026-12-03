//! Unified `RuntimeAdapter` trait, execution context, events, approval bridge, and local runtime probing.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

use lokiro_core::{ AgentProvider, AgentTransport, ApprovalKind, LlmUsageStats, LokiroError, LokiroResult, ReasoningEffort, TaskNode };

/// Object-safe boxed future alias used by [`RuntimeAdapter`] and [`ApprovalCallback`].
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Human/policy decision returned for runtime-initiated approval requests.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")] pub enum ApprovalDecision { Accept, Decline }

impl ApprovalDecision {
    /// Returns `"accept"` or `"decline"` as expected by Codex App-Server JSON-RPC responses.
    pub fn as_codex_str(self) -> &'static str { match self { Self::Accept => "accept", Self::Decline => "decline" } }
}

/// A runtime-initiated approval prompt (e.g., Codex App-Server command/file approval).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RuntimeApprovalRequest {
    pub request_id: String,
    pub kind: ApprovalKind,
    pub title: String,
    pub description: String,
    #[serde(default)] pub payload: Value,
}

/// Pending approval envelope delivered over an async channel to Lokiro's HITL queue / Web UI.
#[derive(Debug)]
pub struct PendingApprovalPrompt { pub request: RuntimeApprovalRequest, pub responder: oneshot::Sender<ApprovalDecision> }

/// Async callback invoked when a runtime requests command or file-change approval.
pub type ApprovalCallback = Arc<
    dyn Fn(RuntimeApprovalRequest) -> BoxFuture<'static, LokiroResult<ApprovalDecision>>
        + Send
        + Sync,
>;

/// Helper bridge connecting adapter approval requests to an `mpsc` + `oneshot` approval queue.
#[derive(Clone)]
pub struct ApprovalBridge { tx: mpsc::Sender<PendingApprovalPrompt> }

impl ApprovalBridge {
    /// Creates a new `(ApprovalBridge, mpsc::Receiver<PendingApprovalPrompt>)` pair.
    pub fn channel(buffer: usize) -> (Self, mpsc::Receiver<PendingApprovalPrompt>) { let (tx, rx) = mpsc::channel(buffer); (Self { tx }, rx) }

    /// Forwards an approval request to the receiver and awaits its oneshot decision.
    pub async fn request_approval(&self, request: RuntimeApprovalRequest) -> LokiroResult<ApprovalDecision> {
        let (resp_tx, resp_rx) = oneshot::channel();
        self.tx.send(PendingApprovalPrompt { request, responder: resp_tx }).await.map_err(|_| { LokiroError::ApprovalRequired("approval receiver dropped before resolving request".to_string()) })?;

        resp_rx.await.map_err(|_| { LokiroError::ApprovalRequired("approval responder dropped without sending decision".to_string()) })
    }

    /// Converts this bridge into an [`ApprovalCallback`] for [`ExecutionContext`].
    pub fn into_callback(self) -> ApprovalCallback {
        Arc::new(move |req| { let bridge = self.clone(); Box::pin(async move { bridge.request_approval(req).await }) })
    }
}

/// Strategy for continuing an existing conversation/thread across related tasks.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "mode", rename_all = "snake_case")] pub enum SessionContinuation { Resume { session_id: String }, Fork { session_id: String } }

/// A single turn in an explicit multi-turn conversation history (e.g., Gemini REST `contents`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConversationTurn { pub role: String, pub text: String }

/// Execution context passed to any [`RuntimeAdapter`] implementation.
#[derive(Clone)]
pub struct ExecutionContext {
    pub workspace_id: String,
    pub run_id: Option<String>,
    pub step_id: String,
    pub agent_id: String,
    pub task: TaskNode,
    pub workspace_root: PathBuf,
    pub working_dir: PathBuf,
    pub mcp_server_url: Option<String>,
    pub prompt: String,
    pub system_prompt: Option<String>,
    pub session_continuation: Option<SessionContinuation>,
    pub cache_key: Option<String>,
    pub conversation_history: Vec<ConversationTurn>,
    pub model: Option<String>,
    pub effort: Option<ReasoningEffort>,
    pub approval_handler: Option<ApprovalCallback>,
    pub metadata: Value,
}

impl std::fmt::Debug for ExecutionContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExecutionContext").field("workspace_id", &self.workspace_id).field("run_id", &self.run_id).field("step_id", &self.step_id).field("agent_id", &self.agent_id).field("task_id", &self.task.id).field("workspace_root", &self.workspace_root).field("working_dir", &self.working_dir).field("mcp_server_url", &self.mcp_server_url).field("has_system_prompt", &self.system_prompt.is_some()).field("session_continuation", &self.session_continuation).field("cache_key", &self.cache_key).field("history_turns", &self.conversation_history.len()).field("model", &self.model).field("effort", &self.effort).field("has_approval_handler", &self.approval_handler.is_some()).finish()
    }
}

/// Alias matching Spec 03 terminology.
pub type StepExecutionContext = ExecutionContext;

/// Structured events emitted in real time by a [`RuntimeAdapter`] during step execution.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")] pub enum AdapterEvent {
    Started { step_id: String, provider: AgentProvider, transport: AgentTransport }, OutputDelta { step_id: String, stream: String, text: String }, Progress { step_id: String, percent: Option<u8>, message: String },
    ConversationState { step_id: String, conversation_id: String, provider: AgentProvider, model: Option<String>, run_state: String, summary: Option<String> },
    ToolCall { step_id: String, tool_name: String, arguments: Value }, Usage { step_id: String, usage: LlmUsageStats },
    ApprovalRequested { step_id: String, request: RuntimeApprovalRequest }, ApprovalResolved { step_id: String, request_id: String, decision: ApprovalDecision },
    Artifact { step_id: String, name: String, path: Option<String>, summary: String }, Completed { step_id: String, summary: String, raw_output: Option<Value> }, Failed { step_id: String, error: String },
}

/// Final result returned when [`RuntimeAdapter::execute`] succeeds.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExecutionOutcome {
    pub step_id: String,
    pub summary: String,
    #[serde(default)] pub changed_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub raw_output: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub usage: Option<LlmUsageStats>,
    pub completed_at: DateTime<Utc>,
}

/// Binary probe status for a local CLI runtime (`git`, `codex`, `agy`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeBinaryStatus {
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub version: Option<String>,
}

/// Aggregated local runtime & API key presence report (never reads OAuth tokens or secret values).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeHealth {
    pub git: RuntimeBinaryStatus,
    pub codex: RuntimeBinaryStatus,
    pub agy: RuntimeBinaryStatus,
    pub antigravity_conversation: RuntimeBinaryStatus,
    pub openai_api_key_present: bool,
    pub gemini_api_key_present: bool,
    pub checked_at: DateTime<Utc>,
}

/// Unified runtime execution contract implemented by all compliant Lokiro agent adapters.
pub trait RuntimeAdapter: Send + Sync {
    fn name(&self) -> &'static str;
    fn provider(&self) -> AgentProvider;
    fn transport(&self) -> AgentTransport;

    fn health_check(&self) -> BoxFuture<'_, LokiroResult<RuntimeHealth>>;

    fn execute(&self, ctx: ExecutionContext, events: mpsc::Sender<AdapterEvent>) -> BoxFuture<'_, LokiroResult<ExecutionOutcome>>;

    fn cancel(&self, _step_id: &str) -> BoxFuture<'_, LokiroResult<()>> { Box::pin(async { Ok(()) }) }
}

const RUNTIME_HEALTH_CACHE_TTL: Duration = Duration::from_secs(60);

type CachedBinaryProbes = (RuntimeBinaryStatus, RuntimeBinaryStatus, RuntimeBinaryStatus);

fn binary_probe_cache()
-> &'static tokio::sync::RwLock<Option<(std::time::Instant, CachedBinaryProbes)>> {
    static CACHE: std::sync::OnceLock<
        tokio::sync::RwLock<Option<(std::time::Instant, CachedBinaryProbes)>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| tokio::sync::RwLock::new(None))
}

/// Probes `git`, `codex`, and `agy` on `PATH` (cached 60s, non-blocking), plus live env
/// presence of API keys, without reading or touching any OAuth credentials, cookies, or token files.
pub async fn detect_local_runtimes() -> RuntimeHealth {
    let cached = {
        let guard = binary_probe_cache().read().await;
        guard.as_ref().and_then(|(ts, probes)| { (ts.elapsed() < RUNTIME_HEALTH_CACHE_TTL).then(|| probes.clone()) })
    };

    let (git, codex, agy) = if let Some(probes) = cached { probes } else {
        let fresh = tokio::join!(probe_binary("git", &["--version"]), probe_binary("codex", &["--version"]), probe_binary("agy", &["--version"]));
        *binary_probe_cache().write().await = Some((std::time::Instant::now(), fresh.clone()));
        fresh
    };

    let openai_api_key_present = std::env::var_os("OPENAI_API_KEY").is_some_and(|v| !v.is_empty());
    let gemini_api_key_present = std::env::var_os("GEMINI_API_KEY").is_some_and(|v| !v.is_empty());

    let agy_ls_present = std::env::var("ANTIGRAVITY_LS_ADDRESS").ok().is_some_and(|v| !v.trim().is_empty());
    let agy_csrf_present = std::env::var("ANTIGRAVITY_CSRF_TOKEN").ok().is_some_and(|v| !v.trim().is_empty());
    let antigravity_conversation = RuntimeBinaryStatus { available: agy_ls_present && agy_csrf_present, path: None, version: (agy_ls_present && agy_csrf_present).then(|| "Official ConversationService".to_string()) };

    RuntimeHealth { git, codex, agy, antigravity_conversation, openai_api_key_present, gemini_api_key_present, checked_at: Utc::now() }
}

const FIND_BINARY_CACHE_TTL: Duration = Duration::from_secs(30);
const FIND_BINARY_CACHE_MAX_ENTRIES: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct BinaryLookupCacheKey {
    path_env: std::ffi::OsString,
    pathext_env: std::ffi::OsString,
    binary_name: String,
}

type BinaryLookupCache = std::collections::HashMap<BinaryLookupCacheKey, (std::time::Instant, Option<PathBuf>)>;

fn find_binary_cache() -> &'static std::sync::RwLock<BinaryLookupCache> {
    static CACHE: std::sync::OnceLock<std::sync::RwLock<BinaryLookupCache>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::RwLock::new(std::collections::HashMap::new()))
}

/// Searches `PATH` for `binary_name` (respecting `PATHEXT` on Windows) without touching credential files.
///
/// Results are cached per `(PATH, PATHEXT, binary_name)` for a short TTL (30s) so high-frequency
/// scheduling checks do not repeatedly scan `PATH` directories on Tokio worker threads.
pub fn find_binary_in_path(binary_name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    let pathext_var = std::env::var_os("PATHEXT").unwrap_or_default();
    let key = BinaryLookupCacheKey {
        path_env: path_var.clone(),
        pathext_env: pathext_var,
        binary_name: binary_name.to_string(),
    };

    if let Ok(guard) = find_binary_cache().read()
        && let Some((cached_at, cached_path)) = guard.get(&key)
        && cached_at.elapsed() < FIND_BINARY_CACHE_TTL
    {
        return cached_path.clone();
    }

    let candidates = binary_candidates(binary_name);
    let mut found = None;
    'outer: for dir in std::env::split_paths(&path_var) {
        for candidate in &candidates {
            let full = dir.join(candidate);
            if full.is_file() {
                found = Some(full);
                break 'outer;
            }
        }
    }

    if let Ok(mut guard) = find_binary_cache().write() {
        if guard.len() >= FIND_BINARY_CACHE_MAX_ENTRIES {
            guard.retain(|_, (ts, _)| ts.elapsed() < FIND_BINARY_CACHE_TTL);
            if guard.len() >= FIND_BINARY_CACHE_MAX_ENTRIES {
                guard.clear();
            }
        }
        guard.insert(key, (std::time::Instant::now(), found.clone()));
    }

    found
}

async fn probe_binary(binary_name: &str, version_args: &[&str]) -> RuntimeBinaryStatus {
    let name_owned = binary_name.to_string();
    let Some(path) = tokio::task::spawn_blocking(move || find_binary_in_path(&name_owned)).await.ok().flatten()
    else { return RuntimeBinaryStatus { available: false, path: None, version: None }; };

    let version = match tokio::time::timeout(Duration::from_secs(2), Command::new(&path).args(version_args).output()).await
    {
        Ok(Ok(output)) if output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let raw = if !stdout.is_empty() { stdout } else { stderr };
            raw.lines().next().map(|s| s.trim().to_string())
        }
        _ => None,
    };

    RuntimeBinaryStatus { available: true, path: Some(path), version }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn finalize_usage_stats(
    usage_opt: Option<LlmUsageStats>, default_model: &str, prompt_tokens: u64, output_tokens: u64, duration_ms: u64, ttft_ms: Option<u64>, streaming_ms: Option<u64>, tool_calls_count: Option<u64>,
) -> LlmUsageStats {
    let mut usage = usage_opt.unwrap_or_else(|| LlmUsageStats {
        model: Some(default_model.to_string()), input_tokens: prompt_tokens, output_tokens, context_used_tokens: Some(prompt_tokens.saturating_add(output_tokens)), estimated: true,
        ..Default::default()
    });
    if usage.model.is_none() { usage.model = Some(default_model.to_string()); }
    if usage.context_window.is_none() {
        usage.context_window = Some(lokiro_core::default_context_window(usage.model.as_deref().unwrap_or(default_model)));
    }
    if ttft_ms.is_some() { usage.ttft_ms = ttft_ms; }
    if streaming_ms.is_some() { usage.streaming_ms = streaming_ms; }
    usage.duration_ms = duration_ms.max(1);
    if let Some(calls) = tool_calls_count { usage.tool_calls_count = calls; }
    usage
}

pub(crate) fn strip_system_prefix<'a>(system_prompt: Option<&str>, prompt: &'a str) -> &'a str {
    if let Some(sys) = system_prompt.map(str::trim).filter(|s| !s.is_empty())
        && let Some(rest) = prompt.trim_start().strip_prefix(sys)
    { let delta = rest.trim_start_matches(['\r', '\n', ' ', '\t']); if !delta.is_empty() { return delta; } }
    prompt
}

fn binary_candidates(name: &str) -> Vec<String> {
    #[cfg(windows)]
    {
        let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
        let has_ext = Path::new(name).extension().is_some();
        if has_ext { return vec![name.to_string()]; }
        let mut out = vec![name.to_string()];
        for ext in pathext.split(';').filter(|e| !e.is_empty()) {
            let normalized_ext = if ext.starts_with('.') { ext.to_ascii_lowercase() } else { format!(".{}", ext.to_ascii_lowercase()) };
            out.push(format!("{name}{normalized_ext}"));
            out.push(format!("{name}{}", normalized_ext.to_ascii_uppercase()));
        }
        out
    }
    #[cfg(not(windows))]
    { let _ = Path::new(name); vec![name.to_string()] }
}
