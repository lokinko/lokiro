//! Unified `RuntimeAdapter` trait, execution context, events, approval bridge, and local runtime probing.

use std::collections::HashMap;
use std::ffi::OsString;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

use lokiro_core::{
    AgentProvider, AgentTransport, ApprovalKind, LlmUsageStats, LokiroError, LokiroResult,
    ReasoningEffort, SubagentAssistPolicy, TaskNode, estimate_tokens,
};

use crate::{TtlCache, env_nonempty, non_empty_trimmed};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision { Accept, Decline }

impl ApprovalDecision {
    pub fn as_codex_str(self) -> &'static str {
        match self { Self::Accept => "accept", Self::Decline => "decline" }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RuntimeApprovalRequest {
    pub request_id: String,
    pub kind: ApprovalKind,
    pub title: String,
    pub description: String,
    #[serde(default)] pub payload: Value,
}

#[derive(Debug)]
pub struct PendingApprovalPrompt {
    pub request: RuntimeApprovalRequest,
    pub responder: oneshot::Sender<ApprovalDecision>,
}

pub type ApprovalCallback = Arc<dyn Fn(RuntimeApprovalRequest) -> BoxFuture<'static, LokiroResult<ApprovalDecision>> + Send + Sync>;

#[derive(Clone)]
pub struct ApprovalBridge { tx: mpsc::Sender<PendingApprovalPrompt> }

impl ApprovalBridge {
    pub fn channel(buffer: usize) -> (Self, mpsc::Receiver<PendingApprovalPrompt>) {
        let (tx, rx) = mpsc::channel(buffer);
        (Self { tx }, rx)
    }

    pub async fn request_approval(&self, request: RuntimeApprovalRequest) -> LokiroResult<ApprovalDecision> {
        let (responder, resp_rx) = oneshot::channel();
        self.tx.send(PendingApprovalPrompt { request, responder }).await
            .map_err(|_| LokiroError::ApprovalRequired("approval receiver dropped before resolving request".into()))?;
        resp_rx.await.map_err(|_| LokiroError::ApprovalRequired("approval responder dropped without sending decision".into()))
    }

    pub fn into_callback(self) -> ApprovalCallback {
        Arc::new(move |req| { let bridge = self.clone(); Box::pin(async move { bridge.request_approval(req).await }) })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum SessionContinuation { Resume { session_id: String }, Fork { session_id: String } }

impl SessionContinuation {
    pub(crate) fn session_id(&self) -> &str {
        match self { Self::Resume { session_id } | Self::Fork { session_id } => session_id.as_str() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConversationTurn { pub role: String, pub text: String }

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

impl ExecutionContext {
    pub(crate) fn effective_model<'a>(&'a self, default: &'a str) -> &'a str {
        self.model.as_deref().and_then(non_empty_trimmed).unwrap_or(default)
    }

    /// Resolves effective in-task [`SubagentAssistPolicy`] (`self.metadata` overrides `self.task.metadata`).
    pub fn subagent_policy(&self) -> SubagentAssistPolicy {
        match (&self.task.metadata, &self.metadata) {
            (Value::Object(t), Value::Object(c)) => {
                let mut merged = t.clone();
                merged.extend(c.iter().map(|(k, v)| (k.clone(), v.clone())));
                SubagentAssistPolicy::from_task_metadata(&Value::Object(merged))
            }
            (_, Value::Object(_)) => SubagentAssistPolicy::from_task_metadata(&self.metadata),
            _ => SubagentAssistPolicy::from_task_metadata(&self.task.metadata),
        }
    }

    /// Returns `true` when the caller opted in via `metadata["capture_waiting_for_user"] == true`
    /// to capture waiting-for-user states as structured [`ExecutionOutcome`] payloads.
    pub fn capture_waiting_for_user(&self) -> bool {
        self.metadata
            .get(lokiro_core::METADATA_CAPTURE_WAITING_FOR_USER)
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }
}

impl std::fmt::Debug for ExecutionContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExecutionContext")
            .field("workspace_id", &self.workspace_id).field("run_id", &self.run_id)
            .field("step_id", &self.step_id).field("agent_id", &self.agent_id)
            .field("task_id", &self.task.id).field("workspace_root", &self.workspace_root)
            .field("working_dir", &self.working_dir).field("mcp_server_url", &self.mcp_server_url)
            .field("has_system_prompt", &self.system_prompt.is_some())
            .field("session_continuation", &self.session_continuation).field("cache_key", &self.cache_key)
            .field("history_turns", &self.conversation_history.len()).field("model", &self.model)
            .field("effort", &self.effort).field("has_approval_handler", &self.approval_handler.is_some())
            .finish()
    }
}

pub type StepExecutionContext = ExecutionContext;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AdapterEvent {
    Started { step_id: String, provider: AgentProvider, transport: AgentTransport },
    OutputDelta { step_id: String, stream: String, text: String },
    Progress { step_id: String, percent: Option<u8>, message: String },
    ConversationState {
        step_id: String, conversation_id: String, provider: AgentProvider,
        model: Option<String>, run_state: String, summary: Option<String>,
    },
    ToolCall { step_id: String, tool_name: String, arguments: Value },
    Usage { step_id: String, usage: LlmUsageStats },
    ApprovalRequested { step_id: String, request: RuntimeApprovalRequest },
    ApprovalResolved { step_id: String, request_id: String, decision: ApprovalDecision },
    Artifact { step_id: String, name: String, path: Option<String>, summary: String },
    Completed { step_id: String, summary: String, raw_output: Option<Value> },
    Failed { step_id: String, error: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExecutionOutcome {
    pub step_id: String,
    pub summary: String,
    #[serde(default)] pub changed_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub raw_output: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub usage: Option<LlmUsageStats>,
    pub completed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeBinaryStatus {
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub version: Option<String>,
}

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

pub trait RuntimeAdapter: Send + Sync {
    fn name(&self) -> &'static str;
    fn provider(&self) -> AgentProvider;
    fn transport(&self) -> AgentTransport;
    fn health_check(&self) -> BoxFuture<'_, LokiroResult<RuntimeHealth>>;
    fn execute(&self, ctx: ExecutionContext, events: mpsc::Sender<AdapterEvent>) -> BoxFuture<'_, LokiroResult<ExecutionOutcome>>;
    fn cancel(&self, _step_id: &str) -> BoxFuture<'_, LokiroResult<()>> { Box::pin(async { Ok(()) }) }
}

type CachedProbes = (RuntimeBinaryStatus, RuntimeBinaryStatus, RuntimeBinaryStatus);
type BinaryLookupKey = (OsString, OsString, String);

const RUNTIME_HEALTH_CACHE_TTL: Duration = Duration::from_secs(60);
const FIND_BINARY_CACHE_TTL: Duration = Duration::from_secs(30);

fn binary_probe_cache() -> &'static TtlCache<(), CachedProbes> {
    static CACHE: OnceLock<TtlCache<(), CachedProbes>> = OnceLock::new();
    CACHE.get_or_init(|| TtlCache::new(1))
}

fn find_binary_cache() -> &'static TtlCache<BinaryLookupKey, Option<PathBuf>> {
    static CACHE: OnceLock<TtlCache<BinaryLookupKey, Option<PathBuf>>> = OnceLock::new();
    CACHE.get_or_init(|| TtlCache::new(128))
}

/// Probes `git`, `codex`, and `agy` on `PATH` (cached 60s), plus live env API key presence.
pub async fn detect_local_runtimes() -> RuntimeHealth {
    detect_local_runtimes_with_refresh(false).await
}

/// Probes `git`, `codex`, and `agy` on `PATH` (cached 60s unless `force_refresh` is true),
/// without reading or touching any OAuth credentials, cookies, or token files.
pub async fn detect_local_runtimes_with_refresh(force_refresh: bool) -> RuntimeHealth {
    let cached = (!force_refresh)
        .then(|| binary_probe_cache().get(&(), RUNTIME_HEALTH_CACHE_TTL))
        .flatten();
    let (git, codex, agy) = match cached {
        Some(probes) => probes,
        None => {
            if force_refresh {
                find_binary_cache().clear();
            }
            let fresh = tokio::join!(probe_binary("git"), probe_binary("codex"), probe_binary("agy"));
            binary_probe_cache().insert((), fresh.clone(), RUNTIME_HEALTH_CACHE_TTL);
            fresh
        }
    };
    let agy_conv_ok = env_nonempty("ANTIGRAVITY_LS_ADDRESS").is_some() && env_nonempty("ANTIGRAVITY_CSRF_TOKEN").is_some();
    let has_env = |k| std::env::var_os(k).is_some_and(|v| !v.is_empty());
    RuntimeHealth {
        git, codex, agy,
        antigravity_conversation: RuntimeBinaryStatus {
            available: agy_conv_ok, path: None, version: agy_conv_ok.then(|| "Official ConversationService".into()),
        },
        openai_api_key_present: has_env("OPENAI_API_KEY"),
        gemini_api_key_present: has_env("GEMINI_API_KEY"),
        checked_at: Utc::now(),
    }
}

/// Searches `PATH` for `binary_name` (respecting `PATHEXT` on Windows) with 30s TTL caching.
///
/// On Windows, executable `PATHEXT` entries (`.exe`, `.com`, `.cmd`, `.bat` in `PATHEXT` order)
/// are strictly preferred ahead of extensionless POSIX shims (such as npm's `codex` shell script).
pub fn find_binary_in_path(binary_name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    let key = (path_var.clone(), std::env::var_os("PATHEXT").unwrap_or_default(), binary_name.to_string());
    if let Some(cached) = find_binary_cache().get(&key, FIND_BINARY_CACHE_TTL) {
        return cached;
    }
    let dirs: Vec<PathBuf> = std::env::split_paths(&path_var).collect();
    let found = find_binary_in_dirs(&dirs, binary_name);
    find_binary_cache().insert(key, found.clone(), FIND_BINARY_CACHE_TTL);
    found
}

fn find_binary_in_dirs(dirs: &[PathBuf], binary_name: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if Path::new(binary_name).extension().is_some() {
            return dirs.iter().map(|dir| dir.join(binary_name)).find(|p| p.is_file());
        }
        let pathext_candidates = binary_pathext_candidates(binary_name);
        if let Some(found) = dirs
            .iter()
            .flat_map(|dir| pathext_candidates.iter().map(move |c| dir.join(c)))
            .find(|p| p.is_file())
        {
            return Some(found);
        }
        dirs.iter().map(|dir| dir.join(binary_name)).find(|p| p.is_file())
    }
    #[cfg(not(windows))]
    {
        let candidates = binary_candidates(binary_name);
        dirs.iter()
            .flat_map(|dir| candidates.iter().map(move |c| dir.join(c)))
            .find(|p| p.is_file())
    }
}

/// Resolves a binary name or explicit path to a directly spawnable executable path.
///
/// Bare command names are resolved via [`find_binary_in_path`]. Explicit extensionless paths on
/// Windows prefer sibling `PATHEXT` executables (e.g., `codex.cmd` / `codex.exe`) if present.
pub fn resolve_binary_path(binary: &str) -> PathBuf {
    let path = Path::new(binary);
    if path.is_absolute() || binary.contains('/') || binary.contains('\\') {
        #[cfg(windows)]
        {
            if path.extension().is_none()
                && let (Some(parent), Some(file_name)) =
                    (path.parent(), path.file_name().and_then(|n| n.to_str()))
            {
                for cand in binary_pathext_candidates(file_name) {
                    let candidate_path = parent.join(cand);
                    if candidate_path.is_file() {
                        return candidate_path;
                    }
                }
            }
        }
        return path.to_path_buf();
    }
    find_binary_in_path(binary).unwrap_or_else(|| path.to_path_buf())
}

/// Builds a `tokio::process::Command` for an already-resolved executable path.
///
/// On Windows, `.cmd`/`.bat` shims are executed cleanly via `Command::new(resolved)` with
/// `CREATE_NO_WINDOW` so background runtime probes and CLI invocations never flash console windows.
pub fn command_for_resolved_path(resolved: &Path) -> Command {
    let mut cmd = Command::new(resolved);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Resolves `binary` (preferring Windows `PATHEXT` executables) and builds a spawn-ready `Command`.
pub fn build_resolved_command(binary: &str) -> Command {
    let resolved = resolve_binary_path(binary);
    command_for_resolved_path(&resolved)
}

async fn probe_binary(binary_name: &str) -> RuntimeBinaryStatus {
    let name = binary_name.to_string();
    let Some(path) = tokio::task::spawn_blocking(move || find_binary_in_path(&name)).await.ok().flatten() else {
        return RuntimeBinaryStatus { available: false, path: None, version: None };
    };
    let version = tokio::time::timeout(
        Duration::from_secs(5),
        command_for_resolved_path(&path).arg("--version").stdin(Stdio::null()).output(),
    )
    .await.ok().and_then(Result::ok).filter(|o| o.status.success())
    .and_then(|o| {
        let stdout = String::from_utf8_lossy(&o.stdout);
        let raw = if !stdout.trim().is_empty() { stdout } else { String::from_utf8_lossy(&o.stderr) };
        raw.trim().lines().next().map(|s| s.trim().to_string())
    });
    RuntimeBinaryStatus { available: true, path: Some(path), version }
}

#[cfg(windows)]
fn binary_pathext_candidates(name: &str) -> Vec<String> {
    let pathext = std::env::var("PATHEXT")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into());
    let mut preferred_exts: Vec<String> = Vec::new();
    let mut other_exts: Vec<String> = Vec::new();
    for raw_ext in pathext.split(';').map(str::trim).filter(|e| !e.is_empty()) {
        let norm = if raw_ext.starts_with('.') {
            raw_ext.to_ascii_lowercase()
        } else {
            format!(".{}", raw_ext.to_ascii_lowercase())
        };
        if matches!(norm.as_str(), ".exe" | ".com" | ".cmd" | ".bat") {
            if !preferred_exts.contains(&norm) {
                preferred_exts.push(norm);
            }
        } else if !other_exts.contains(&norm) {
            other_exts.push(norm);
        }
    }
    for fallback in [".exe", ".com", ".cmd", ".bat"] {
        if !preferred_exts.iter().any(|e| e == fallback) {
            preferred_exts.push(fallback.to_string());
        }
    }
    preferred_exts
        .into_iter()
        .chain(other_exts)
        .map(|ext| format!("{name}{ext}"))
        .collect()
}

#[allow(dead_code)]
fn binary_candidates(name: &str) -> Vec<String> {
    #[cfg(windows)]
    {
        if Path::new(name).extension().is_some() {
            return vec![name.to_string()];
        }
        let mut out = binary_pathext_candidates(name);
        out.push(name.to_string());
        out
    }
    #[cfg(not(windows))]
    { let _ = Path::new(name); vec![name.to_string()] }
}

pub(crate) struct UsageSpec<'a> {
    pub(crate) reported: Option<LlmUsageStats>, pub(crate) model: &'a str, pub(crate) prompt_tokens: u64,
    pub(crate) started_at: Instant, pub(crate) first_delta_at: Option<Instant>, pub(crate) tool_calls: Option<u64>,
}

pub(crate) fn finalize_usage_stats(spec: UsageSpec<'_>, output_tokens: u64) -> LlmUsageStats {
    let now = Instant::now();
    let mut usage = spec.reported.unwrap_or_else(|| LlmUsageStats {
        model: Some(spec.model.to_string()), input_tokens: spec.prompt_tokens, output_tokens,
        context_used_tokens: Some(spec.prompt_tokens.saturating_add(output_tokens)), estimated: true,
        ..Default::default()
    });
    let model = usage.model.get_or_insert_with(|| spec.model.to_string());
    usage.context_window.get_or_insert_with(|| lokiro_core::default_context_window(model));
    if let Some(first) = spec.first_delta_at {
        usage.ttft_ms = Some(first.duration_since(spec.started_at).as_millis() as u64);
        usage.streaming_ms = Some(now.duration_since(first).as_millis() as u64);
    }
    usage.duration_ms = (now.duration_since(spec.started_at).as_millis() as u64).max(1);
    if let Some(calls) = spec.tool_calls { usage.tool_calls_count = calls; }
    usage
}

pub(crate) async fn finish_execution(
    sink: EventSink<'_>, summary: String, raw_output: Option<Value>, spec: UsageSpec<'_>, emit_completed: bool,
) -> ExecutionOutcome {
    let usage = finalize_usage_stats(spec, estimate_tokens(&summary) as u64);
    sink.usage(&usage).await;
    if emit_completed { sink.completed(&summary, raw_output.clone()).await; }
    ExecutionOutcome {
        step_id: sink.step_id.to_string(), summary, changed_files: Vec::new(),
        raw_output, usage: Some(usage), completed_at: Utc::now(),
    }
}

pub(crate) fn compose_prompt_with_prefix(system_prompt: Option<&str>, prompt: &str) -> String {
    let Some(sys) = system_prompt.and_then(non_empty_trimmed) else { return prompt.to_string(); };
    if prompt == sys || prompt.trim_start().starts_with(sys) { prompt.to_string() }
    else if prompt.trim().is_empty() { sys.to_string() }
    else { format!("{sys}\n\n{prompt}") }
}

pub(crate) fn strip_system_prefix<'a>(system_prompt: Option<&str>, prompt: &'a str) -> &'a str {
    if let Some(sys) = system_prompt.and_then(non_empty_trimmed)
        && let Some(rest) = prompt.trim_start().strip_prefix(sys)
    {
        let delta = rest.trim_start_matches(['\r', '\n', ' ', '\t']);
        if !delta.is_empty() { return delta; }
    }
    prompt
}

/// Prepends a concise working-directory switch header when resuming a shared single-window
/// conversation across distinct worktrees (signaled via `metadata["previous_working_dir"]`)
/// and `prompt` does not already mention the new `ctx.working_dir`.
pub(crate) fn apply_working_dir_switch_context(ctx: &ExecutionContext, prompt: String) -> String {
    if !matches!(ctx.session_continuation, Some(SessionContinuation::Resume { .. })) {
        return prompt;
    }
    let Some(prev_raw) = lokiro_core::read_nonempty_json_str(
        &ctx.metadata,
        lokiro_core::METADATA_PREVIOUS_WORKING_DIR,
    ) else {
        return prompt;
    };
    let prev_norm = lokiro_core::normalize_workspace_root_path(&prev_raw);
    let curr_raw = ctx.working_dir.to_string_lossy();
    let curr_norm = lokiro_core::normalize_workspace_root_path(&curr_raw);
    if prev_norm.is_empty() || curr_norm.is_empty() {
        return prompt;
    }
    if lokiro_core::workspace_path_key(&prev_norm) == lokiro_core::workspace_path_key(&curr_norm) {
        return prompt;
    }
    let curr_raw_trimmed = curr_raw.trim();
    if prompt.contains(&curr_norm)
        || (!curr_raw_trimmed.is_empty() && prompt.contains(curr_raw_trimmed))
    {
        return prompt;
    }
    let header = format!(
        "[Working Directory Switched: previous `{prev_norm}` -> current `{curr_norm}`]"
    );
    if prompt.trim().is_empty() {
        header
    } else {
        format!("{header}\n\n{prompt}")
    }
}

pub(crate) fn extract_json_error_message(val: &Value) -> Option<String> {
    fn from_err(v: &Value) -> Option<&str> { v.get("error").and_then(|e| e.get("message").and_then(Value::as_str).or_else(|| e.as_str())) }
    from_err(val)
        .or_else(|| val.get("response").and_then(from_err))
        .or_else(|| ["errorMessage", "error_message", "message"].iter().find_map(|k| val.get(*k).and_then(Value::as_str)))
        .and_then(non_empty_trimmed)
        .map(ToString::to_string)
}

pub(crate) fn insert_conversation_id(raw: &mut Option<Value>, conv_id: &str) {
    if let Some(obj) = raw.get_or_insert_with(|| json!({})).as_object_mut() {
        obj.insert("conversation_id".into(), json!(conv_id));
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct CancelRegistry { inner: Arc<StdMutex<HashMap<String, oneshot::Sender<()>>>> }
pub(crate) struct CancelGuard { registry: CancelRegistry, step_id: String }

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = self.registry.inner.lock() { map.remove(&self.step_id); }
    }
}

impl CancelRegistry {
    pub(crate) fn new() -> Self { Self::default() }
    pub(crate) fn register(&self, step_id: &str) -> (CancelGuard, oneshot::Receiver<()>) {
        let (tx, rx) = oneshot::channel();
        if let Ok(mut map) = self.inner.lock() { map.insert(step_id.to_string(), tx); }
        (CancelGuard { registry: self.clone(), step_id: step_id.to_string() }, rx)
    }
    pub(crate) fn cancel(&self, step_id: &str) {
        if let Ok(mut map) = self.inner.lock() && let Some(tx) = map.remove(step_id) { let _ = tx.send(()); }
    }
    pub(crate) fn cancel_future(&self, step_id: &str) -> BoxFuture<'_, LokiroResult<()>> {
        let id = step_id.to_string();
        Box::pin(async move { self.cancel(&id); Ok(()) })
    }
}

#[derive(Clone, Copy)]
pub(crate) struct EventSink<'a> { tx: &'a mpsc::Sender<AdapterEvent>, pub(crate) step_id: &'a str }

impl<'a> EventSink<'a> {
    pub(crate) fn new(tx: &'a mpsc::Sender<AdapterEvent>, step_id: &'a str) -> Self { Self { tx, step_id } }
    pub(crate) async fn send(&self, evt: AdapterEvent) { let _ = self.tx.send(evt).await; }
    pub(crate) async fn started(&self, provider: AgentProvider, transport: AgentTransport) { self.send(AdapterEvent::Started { step_id: self.step_id.into(), provider, transport }).await; }
    pub(crate) async fn progress(&self, percent: Option<u8>, message: impl Into<String>) { self.send(AdapterEvent::Progress { step_id: self.step_id.into(), percent, message: message.into() }).await; }
    pub(crate) async fn delta(&self, stream: &str, text: impl Into<String>) { self.send(AdapterEvent::OutputDelta { step_id: self.step_id.into(), stream: stream.into(), text: text.into() }).await; }
    pub(crate) async fn usage(&self, usage: &LlmUsageStats) { self.send(AdapterEvent::Usage { step_id: self.step_id.into(), usage: usage.clone() }).await; }
    pub(crate) async fn completed(&self, summary: &str, raw_output: Option<Value>) { self.send(AdapterEvent::Completed { step_id: self.step_id.into(), summary: summary.into(), raw_output }).await; }
    pub(crate) async fn failed(&self, error: impl Into<String>) { self.send(AdapterEvent::Failed { step_id: self.step_id.into(), error: error.into() }).await; }
    pub(crate) async fn conv_state(
        &self, conversation_id: impl Into<String>, provider: AgentProvider,
        model: Option<String>, run_state: impl Into<String>, summary: Option<String>,
    ) {
        self.send(AdapterEvent::ConversationState {
            step_id: self.step_id.into(), conversation_id: conversation_id.into(), provider,
            model, run_state: run_state.into(), summary,
        }).await;
    }
}

pub(crate) struct CliStreamConfig<'a> {
    pub(crate) bin: &'a str, pub(crate) label: &'a str, pub(crate) append_deltas: bool,
    pub(crate) emit_exit_failure: bool, pub(crate) parse_line: fn(&str, &str) -> Option<AdapterEvent>,
}

pub(crate) struct CliStreamOutcome {
    pub(crate) summary: String, pub(crate) raw_output: Option<Value>, pub(crate) conversation_id: Option<String>,
    pub(crate) first_delta_at: Option<Instant>, pub(crate) tool_calls_count: u64,
}

#[allow(dead_code)]
pub(crate) async fn run_streaming_cli_child(
    cmd: Command, cfg: CliStreamConfig<'_>, ctx: &ExecutionContext, sink: EventSink<'_>, cancellations: &CancelRegistry,
) -> LokiroResult<CliStreamOutcome> {
    run_streaming_cli_child_with_stdin(cmd, cfg, ctx, sink, cancellations, None).await
}

pub(crate) async fn run_streaming_cli_child_with_stdin(
    mut cmd: Command, cfg: CliStreamConfig<'_>, ctx: &ExecutionContext, sink: EventSink<'_>,
    cancellations: &CancelRegistry, stdin_payload: Option<String>,
) -> LokiroResult<CliStreamOutcome> {
    if stdin_payload.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn()
        .map_err(|err| LokiroError::Runtime(format!("failed to spawn '{}': {err}", cfg.bin)))?;

    let stdin_writer = match (stdin_payload, child.stdin.take()) {
        (Some(payload), Some(mut pipe)) => Some(tokio::spawn(async move {
            let _ = pipe.write_all(payload.as_bytes()).await;
            let _ = pipe.flush().await;
            let _ = pipe.shutdown().await;
            drop(pipe);
        })),
        _ => None,
    };
    let (_guard, mut cancel_rx) = cancellations.register(&ctx.step_id);
    let stdout = child.stdout.take().ok_or_else(|| LokiroError::Runtime(format!("{} stdout pipe unavailable", cfg.label)))?;
    let stderr_handle = child.stderr.take().map(|mut pipe| tokio::spawn(async move {
        let mut buf = Vec::new();
        let _ = pipe.read_to_end(&mut buf).await;
        String::from_utf8_lossy(&buf).into_owned()
    }));

    let mut lines = BufReader::new(stdout).lines();
    let (mut summary, mut raw_output, mut failure) = (String::new(), None, None);
    let (mut first_delta_at, mut tool_calls_count, mut conversation_id) = (None, 0u64, None);

    loop {
        tokio::select! {
            _ = &mut cancel_rx => {
                if let Some(handle) = stdin_writer {
                    handle.abort();
                }
                let _ = child.kill().await;
                return Err(LokiroError::Runtime(format!("step {} cancelled", ctx.step_id)));
            }
            next = lines.next_line() => match next {
                Ok(Some(line)) => if let Some(mut evt) = (cfg.parse_line)(&ctx.step_id, &line) {
                    match &mut evt {
                        AdapterEvent::ConversationState { conversation_id: cid, model, .. } => {
                            conversation_id = Some(cid.clone());
                            if model.is_none() { *model = ctx.model.clone(); }
                        }
                        AdapterEvent::OutputDelta { text, .. } if !text.is_empty() => {
                            first_delta_at.get_or_insert_with(Instant::now);
                            if cfg.append_deltas { summary.push_str(text); } else { summary = text.clone(); }
                        }
                        AdapterEvent::ToolCall { .. } => tool_calls_count += 1,
                        AdapterEvent::Completed { summary: s, raw_output: raw, .. } => {
                            if !s.is_empty() && (!cfg.append_deltas || summary.is_empty()) { summary = s.clone(); }
                            raw_output = raw.clone();
                        }
                        AdapterEvent::Failed { error, .. } => failure = Some(error.clone()),
                        _ => {}
                    }
                    sink.send(evt).await;
                },
                Ok(None) => break,
                Err(err) => {
                    if let Some(handle) = stdin_writer {
                        handle.abort();
                    }
                    return Err(LokiroError::Runtime(format!("error reading {} stdout: {err}", cfg.label)));
                }
            }
        }
    }

    if let Some(handle) = stdin_writer {
        let _ = handle.await;
    }

    let status = child.wait().await.map_err(|err| LokiroError::Runtime(format!("failed waiting for {}: {err}", cfg.label)))?;
    let stderr_text = if let Some(h) = stderr_handle { h.await.unwrap_or_default() } else { String::new() };
    if let Some(err) = failure { return Err(LokiroError::Runtime(err)); }
    if !status.success() {
        let msg = format!("{} exited with status {:?}: {}", cfg.label, status.code(), stderr_text.trim());
        if cfg.emit_exit_failure { sink.failed(&msg).await; }
        return Err(LokiroError::Runtime(msg));
    }
    Ok(CliStreamOutcome { summary, raw_output, conversation_id, first_delta_at, tool_calls_count })
}
