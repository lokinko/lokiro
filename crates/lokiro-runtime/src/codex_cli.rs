//! 100% ToS-compliant local official Codex CLI adapters (`codex exec` & `codex app-server`).

use std::path::Path;
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::ChildStdin;
use tokio::sync::mpsc;

use lokiro_core::{
    AgentProvider, AgentTransport, ApprovalKind, ApprovalPolicy, IsolationMode, LlmUsageStats,
    LokiroError, LokiroResult, ReasoningEffort, estimate_tokens, extract_usage_from_json,
    read_first_nonempty_json_str, read_nonempty_json_str, truncate_utf8_bytes,
};

use crate::adapter::{
    AdapterEvent, ApprovalDecision, BoxFuture, CancelRegistry, EventSink, ExecutionContext,
    ExecutionOutcome, RuntimeAdapter, RuntimeApprovalRequest, RuntimeHealth, SessionContinuation,
    apply_working_dir_switch_context, build_resolved_command, command_for_resolved_path,
    detect_local_runtimes, extract_json_error_message, finalize_usage_stats, find_binary_in_path,
    insert_conversation_id, resolve_binary_path, run_streaming_cli_child, strip_system_prefix,
};
use crate::{TtlCache, non_empty_trimmed};

const CODEX_DISCOVERY_CACHE_TTL: Duration = Duration::from_secs(60);
const CODEX_DISCOVERY_APP_SERVER_TIMEOUT: Duration = Duration::from_secs(6);
const CODEX_DISCOVERY_LOGIN_STATUS_TIMEOUT: Duration = Duration::from_secs(4);
const CODEX_MODEL_LIST_MAX_PAGES: usize = 5;

/// Redacted local Codex CLI authentication / subscription status (never stores tokens or PII).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct CodexSubscriptionStatus {
    pub authenticated: bool,
    /// Account auth type from v2 `account/read`: `"chatgpt"`, `"apiKey"`, `"amazonBedrock"`, `"gcp"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_type: Option<String>,
    /// Subscription plan tier for ChatGPT accounts (e.g. `"plus"`, `"pro"`, `"team"`, `"enterprise"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_type: Option<String>,
    /// Display name of the selected ChatGPT workspace, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_name: Option<String>,
    pub requires_openai_auth: bool,
    /// Discovery source: `"app_server"`, `"login_status"`, or `"unavailable"`.
    pub source: String,
}

impl CodexSubscriptionStatus {
    pub fn unavailable() -> Self {
        Self {
            authenticated: false,
            auth_type: None,
            plan_type: None,
            workspace_name: None,
            requires_openai_auth: true,
            source: "unavailable".to_string(),
        }
    }

    /// Returns a human-readable, strictly redacted summary suitable for connector status displays.
    pub fn detail_summary(&self) -> String {
        if !self.authenticated {
            return if self.source == "unavailable" {
                "Official Codex CLI / App-Server".to_string()
            } else {
                "Official Codex CLI / App-Server (Not signed in; run `codex login`)".to_string()
            };
        }
        match self.auth_type.as_deref() {
            Some("chatgpt") => {
                let plan_label = self
                    .plan_type
                    .as_deref()
                    .and_then(non_empty_trimmed)
                    .map(format_codex_plan_label);
                let ws_label = self.workspace_name.as_deref().and_then(non_empty_trimmed);
                match (plan_label, ws_label) {
                    (Some(plan), Some(ws)) => {
                        format!("Official Codex CLI / App-Server (ChatGPT {plan} — {ws})")
                    }
                    (Some(plan), None) => {
                        format!("Official Codex CLI / App-Server (ChatGPT {plan})")
                    }
                    (None, Some(ws)) => {
                        format!("Official Codex CLI / App-Server (ChatGPT — {ws})")
                    }
                    (None, None) => {
                        "Official Codex CLI / App-Server (ChatGPT subscription)".to_string()
                    }
                }
            }
            Some("apiKey") => "Official Codex CLI / App-Server (API Key auth)".to_string(),
            Some("amazonBedrock") => "Official Codex CLI / App-Server (Amazon Bedrock)".to_string(),
            Some("gcp") => "Official Codex CLI / App-Server (GCP Vertex AI)".to_string(),
            Some(other) => format!("Official Codex CLI / App-Server ({other})"),
            None => "Official Codex CLI / App-Server (Authenticated)".to_string(),
        }
    }
}

fn format_codex_plan_label(raw: &str) -> String {
    match raw.to_ascii_lowercase().as_str() {
        "free" => "Free".into(),
        "go" => "Go".into(),
        "plus" => "Plus".into(),
        "pro" => "Pro".into(),
        "prolite" => "Pro Lite".into(),
        "promax" => "Pro Max".into(),
        "team" => "Team".into(),
        "business" => "Business".into(),
        "enterprise" => "Enterprise".into(),
        "edu" => "Edu".into(),
        "edu_plus" => "Edu Plus".into(),
        "edu_pro" => "Edu Pro".into(),
        _ => raw.to_string(),
    }
}

/// Reasoning effort option advertised by a model in v2 `model/list`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodexReasoningEffortOption {
    pub reasoning_effort: String,
    #[serde(default)]
    pub description: String,
}

/// Service tier advertised by a model in v2 `model/list` (e.g. `priority` / Fast).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodexModelServiceTier {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
}

/// Model entry discovered live from `codex app-server --stdio` JSON-RPC v2 `model/list`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodexDiscoveredModel {
    pub id: String,
    pub model: String,
    pub display_name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_reasoning_effort: Option<String>,
    #[serde(default)]
    pub supported_reasoning_efforts: Vec<CodexReasoningEffortOption>,
    #[serde(default)]
    pub service_tiers: Vec<CodexModelServiceTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgrade: Option<String>,
}

impl CodexDiscoveredModel {
    pub fn parsed_default_effort(&self) -> Option<ReasoningEffort> {
        self.default_reasoning_effort.as_deref().and_then(parse_codex_reasoning_effort)
    }

    pub fn parsed_supported_efforts(&self) -> Vec<ReasoningEffort> {
        let mut out = Vec::new();
        for opt in &self.supported_reasoning_efforts {
            if let Some(eff) = parse_codex_reasoning_effort(&opt.reasoning_effort)
                && !out.contains(&eff)
            {
                out.push(eff);
            }
        }
        out
    }
}

/// Combined cached snapshot from a single ToS-compliant `codex app-server --stdio` discovery probe.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodexDiscoverySnapshot {
    pub subscription: CodexSubscriptionStatus,
    #[serde(default)]
    pub models: Vec<CodexDiscoveredModel>,
}

impl CodexDiscoverySnapshot {
    pub fn unavailable() -> Self {
        Self { subscription: CodexSubscriptionStatus::unavailable(), models: Vec::new() }
    }
}

fn codex_discovery_cache() -> &'static TtlCache<String, CodexDiscoverySnapshot> {
    static CACHE: OnceLock<TtlCache<String, CodexDiscoverySnapshot>> = OnceLock::new();
    CACHE.get_or_init(|| TtlCache::new(16))
}

/// Maps a Codex v2 reasoning effort string (e.g. `"low"`, `"xhigh"`, `"max"`, `"ultra"`) to [`ReasoningEffort`].
pub fn parse_codex_reasoning_effort(raw: &str) -> Option<ReasoningEffort> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "minimal" | "none" => Some(ReasoningEffort::Minimal),
        "low" => Some(ReasoningEffort::Low),
        "medium" => Some(ReasoningEffort::Medium),
        "high" => Some(ReasoningEffort::High),
        "xhigh" => Some(ReasoningEffort::XHigh),
        "max" | "ultra" => Some(ReasoningEffort::Max),
        _ => None,
    }
}

/// Parses a Codex App-Server v2 `account/read` (`GetAccountResponse`) JSON payload into a strictly
/// redacted [`CodexSubscriptionStatus`] (never extracts or retains tokens, emails, or account IDs).
pub fn parse_codex_account_response(result: &Value) -> CodexSubscriptionStatus {
    let requires_openai_auth = result
        .get("requiresOpenaiAuth")
        .or_else(|| result.get("requires_openai_auth"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let account = result.get("account").filter(|v| v.is_object());
    let Some(account) = account else {
        return CodexSubscriptionStatus {
            authenticated: false,
            auth_type: None,
            plan_type: None,
            workspace_name: None,
            requires_openai_auth,
            source: "app_server".to_string(),
        };
    };

    let auth_type = account
        .get("type")
        .and_then(Value::as_str)
        .and_then(non_empty_trimmed)
        .map(ToString::to_string);
    let plan_type = account
        .get("planType")
        .or_else(|| account.get("plan_type"))
        .and_then(Value::as_str)
        .and_then(non_empty_trimmed)
        .map(ToString::to_string);
    let workspace_name = account
        .get("workspaceName")
        .or_else(|| account.get("workspace_name"))
        .and_then(Value::as_str)
        .and_then(non_empty_trimmed)
        .map(ToString::to_string);

    CodexSubscriptionStatus {
        authenticated: auth_type.is_some(),
        auth_type,
        plan_type,
        workspace_name,
        requires_openai_auth,
        source: "app_server".to_string(),
    }
}

/// Parses `codex login status` CLI output as a graceful fallback when `app-server` probing fails.
pub fn parse_codex_login_status(output: &str, exit_success: bool) -> CodexSubscriptionStatus {
    let lower = output.trim().to_ascii_lowercase();
    if !exit_success || lower.is_empty() || lower.contains("not logged in") || lower.contains("logged out") {
        return CodexSubscriptionStatus {
            authenticated: false,
            auth_type: None,
            plan_type: None,
            workspace_name: None,
            requires_openai_auth: true,
            source: "login_status".to_string(),
        };
    }
    let auth_type = if lower.contains("chatgpt") {
        Some("chatgpt".to_string())
    } else if lower.contains("api key") || lower.contains("apikey") {
        Some("apiKey".to_string())
    } else if lower.contains("bedrock") {
        Some("amazonBedrock".to_string())
    } else if lower.contains("gcp") || lower.contains("vertex") {
        Some("gcp".to_string())
    } else {
        None
    };
    let authenticated = auth_type.is_some() || lower.contains("logged in");
    CodexSubscriptionStatus {
        authenticated,
        auth_type,
        plan_type: None,
        workspace_name: None,
        requires_openai_auth: true,
        source: "login_status".to_string(),
    }
}

/// Parses a Codex App-Server v2 `model/list` (`ModelListResponse`) JSON payload.
pub fn parse_codex_model_list_response(result: &Value) -> Vec<CodexDiscoveredModel> {
    let Some(items) = result.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let model = item
            .get("model")
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .and_then(non_empty_trimmed);
        let Some(model) = model else { continue };
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .and_then(non_empty_trimmed)
            .unwrap_or(model)
            .to_string();
        let display_name = item
            .get("displayName")
            .or_else(|| item.get("display_name"))
            .and_then(Value::as_str)
            .and_then(non_empty_trimmed)
            .unwrap_or(model)
            .to_string();
        let description = item
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let is_default = item
            .get("isDefault")
            .or_else(|| item.get("is_default"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let hidden = item.get("hidden").and_then(Value::as_bool).unwrap_or(false);
        let default_reasoning_effort = item
            .get("defaultReasoningEffort")
            .or_else(|| item.get("default_reasoning_effort"))
            .and_then(Value::as_str)
            .and_then(non_empty_trimmed)
            .map(ToString::to_string);

        let supported_reasoning_efforts = item
            .get("supportedReasoningEfforts")
            .or_else(|| item.get("supported_reasoning_efforts"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|entry| {
                        if let Some(s) = entry.as_str().and_then(non_empty_trimmed) {
                            return Some(CodexReasoningEffortOption {
                                reasoning_effort: s.to_string(),
                                description: String::new(),
                            });
                        }
                        let effort = entry
                            .get("reasoningEffort")
                            .or_else(|| entry.get("reasoning_effort"))
                            .and_then(Value::as_str)
                            .and_then(non_empty_trimmed)?;
                        let desc = entry
                            .get("description")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .unwrap_or("")
                            .to_string();
                        Some(CodexReasoningEffortOption {
                            reasoning_effort: effort.to_string(),
                            description: desc,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let service_tiers = item
            .get("serviceTiers")
            .or_else(|| item.get("service_tiers"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|tier| {
                        let tid = tier.get("id").and_then(Value::as_str).and_then(non_empty_trimmed)?;
                        let name = tier
                            .get("name")
                            .and_then(Value::as_str)
                            .and_then(non_empty_trimmed)
                            .unwrap_or(tid);
                        let desc = tier
                            .get("description")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .unwrap_or("")
                            .to_string();
                        Some(CodexModelServiceTier {
                            id: tid.to_string(),
                            name: name.to_string(),
                            description: desc,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let upgrade = item
            .get("upgrade")
            .and_then(Value::as_str)
            .and_then(non_empty_trimmed)
            .map(ToString::to_string)
            .or_else(|| {
                item.get("upgradeInfo")
                    .or_else(|| item.get("upgrade_info"))
                    .and_then(|u| u.get("model"))
                    .and_then(Value::as_str)
                    .and_then(non_empty_trimmed)
                    .map(ToString::to_string)
            });

        out.push(CodexDiscoveredModel {
            id,
            model: model.to_string(),
            display_name,
            description,
            is_default,
            hidden,
            default_reasoning_effort,
            supported_reasoning_efforts,
            service_tiers,
            upgrade,
        });
    }
    out
}

async fn probe_codex_login_status_fallback(resolved_bin: &Path) -> Option<CodexSubscriptionStatus> {
    let out = tokio::time::timeout(
        CODEX_DISCOVERY_LOGIN_STATUS_TIMEOUT,
        command_for_resolved_path(resolved_bin)
            .args(["login", "status"])
            .stdin(Stdio::null())
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let combined = if !stdout.trim().is_empty() {
        stdout.into_owned()
    } else {
        stderr.into_owned()
    };
    Some(parse_codex_login_status(&combined, out.status.success()))
}

async fn probe_codex_via_app_server(
    resolved_bin: &Path,
) -> LokiroResult<(Option<CodexSubscriptionStatus>, Vec<CodexDiscoveredModel>)> {
    let mut child = command_for_resolved_path(resolved_bin)
        .args(["app-server", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|err| {
            LokiroError::Runtime(format!(
                "failed to spawn '{} app-server --stdio' for discovery: {err}",
                resolved_bin.display()
            ))
        })?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| LokiroError::Runtime("codex discovery stdin unavailable".into()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| LokiroError::Runtime("codex discovery stdout unavailable".into()))?;
    let mut lines = BufReader::new(stdout).lines();

    let init_req = build_codex_initialize_request();
    let initialized_notif = json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} });
    write_jsonrpc_line(&mut stdin, &init_req).await?;
    let _ = wait_for_response(&mut lines, &Value::from(1)).await?;
    write_jsonrpc_line(&mut stdin, &initialized_notif).await?;

    let account_req_id: i64 = 2;
    let mut models_req_id: i64 = 3;
    write_jsonrpc_line(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": account_req_id,
            "method": "account/read",
            "params": { "refreshToken": false }
        }),
    )
    .await?;
    write_jsonrpc_line(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": models_req_id,
            "method": "model/list",
            "params": { "includeHidden": false }
        }),
    )
    .await?;

    let mut subscription: Option<CodexSubscriptionStatus> = None;
    let mut models: Vec<CodexDiscoveredModel> = Vec::new();
    let mut account_done = false;
    let mut models_done = false;
    let mut pages_fetched: usize = 1;

    while !(account_done && models_done) {
        let Some(line) = lines.next_line().await.map_err(|err| {
            LokiroError::Runtime(format!("error reading codex discovery stdout: {err}"))
        })?
        else {
            break;
        };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(frame) = parse_jsonrpc_frame(&line) else {
            continue;
        };
        match frame {
            JsonRpcFrame::Response { id, result, error } => {
                if id == Value::from(account_req_id) {
                    if error.is_none()
                        && let Some(ref res) = result
                    {
                        subscription = Some(parse_codex_account_response(res));
                    }
                    account_done = true;
                } else if id == Value::from(models_req_id) {
                    if error.is_none()
                        && let Some(ref res) = result
                    {
                        for m in parse_codex_model_list_response(res) {
                            if !models.iter().any(|existing| existing.id == m.id) {
                                models.push(m);
                            }
                        }
                        let next_cursor = res
                            .get("nextCursor")
                            .or_else(|| res.get("next_cursor"))
                            .and_then(Value::as_str)
                            .and_then(non_empty_trimmed);
                        if let Some(cursor) = next_cursor
                            && pages_fetched < CODEX_MODEL_LIST_MAX_PAGES
                        {
                            pages_fetched += 1;
                            models_req_id += 1;
                            write_jsonrpc_line(
                                &mut stdin,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": models_req_id,
                                    "method": "model/list",
                                    "params": { "cursor": cursor, "includeHidden": false }
                                }),
                            )
                            .await?;
                        } else {
                            models_done = true;
                        }
                    } else {
                        models_done = true;
                    }
                }
            }
            JsonRpcFrame::ServerRequest { id, method, .. } => {
                let _ = write_jsonrpc_line(
                    &mut stdin,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32601, "message": format!("unsupported discovery request: {method}") }
                    }),
                )
                .await;
            }
            JsonRpcFrame::Notification { .. } => {}
        }
    }

    drop(stdin);
    let _ = child.kill().await;
    let _ = child.wait().await;
    Ok((subscription, models))
}

/// Probes local Codex subscription status and available models via `codex app-server --stdio`
/// JSON-RPC v2 (`account/read` + `model/list`), cached for 60s unless `force_refresh` is true.
///
/// 100% ToS-compliant: never reads auth files or extracts OAuth tokens; gracefully falls back to
/// `codex login status` and empty model list when `app-server` is unavailable or unauthenticated.
pub async fn probe_codex_discovery(force_refresh: bool) -> CodexDiscoverySnapshot {
    probe_codex_discovery_with_bin("codex", force_refresh).await
}

/// Same as [`probe_codex_discovery`] targeting an explicit Codex binary name or path.
pub async fn probe_codex_discovery_with_bin(
    codex_bin: &str,
    force_refresh: bool,
) -> CodexDiscoverySnapshot {
    let bin_owned = codex_bin.to_string();
    let resolved_opt = tokio::task::spawn_blocking(move || {
        let p = Path::new(&bin_owned);
        if p.is_absolute() || bin_owned.contains('/') || bin_owned.contains('\\') {
            let resolved = resolve_binary_path(&bin_owned);
            resolved.is_file().then_some(resolved)
        } else {
            find_binary_in_path(&bin_owned)
        }
    })
    .await
    .ok()
    .flatten();

    let Some(resolved) = resolved_opt else {
        return CodexDiscoverySnapshot::unavailable();
    };

    let cache_key = resolved.to_string_lossy().into_owned();
    if !force_refresh
        && let Some(cached) = codex_discovery_cache().get(&cache_key, CODEX_DISCOVERY_CACHE_TTL)
    {
        return cached;
    }

    let (sub_opt, models) = match tokio::time::timeout(
        CODEX_DISCOVERY_APP_SERVER_TIMEOUT,
        probe_codex_via_app_server(&resolved),
    )
    .await
    {
        Ok(Ok(pair)) => pair,
        _ => (None, Vec::new()),
    };

    let subscription = match sub_opt {
        Some(sub) => sub,
        None => probe_codex_login_status_fallback(&resolved)
            .await
            .unwrap_or_else(CodexSubscriptionStatus::unavailable),
    };

    let snapshot = CodexDiscoverySnapshot { subscription, models };
    codex_discovery_cache().insert(cache_key, snapshot.clone(), CODEX_DISCOVERY_CACHE_TTL);
    snapshot
}

/// Returns the cached, redacted local Codex subscription/auth status (bypassing cache when `force_refresh` is true).
pub async fn probe_codex_subscription(force_refresh: bool) -> CodexSubscriptionStatus {
    probe_codex_discovery(force_refresh).await.subscription
}

/// Returns the cached live Codex model list from `codex app-server --stdio` `model/list` (empty when unavailable/unauthenticated).
pub async fn discover_codex_models(force_refresh: bool) -> Vec<CodexDiscoveredModel> {
    probe_codex_discovery(force_refresh).await.models
}

fn is_inside_git_repo(dir: &Path) -> bool {
    let abs = if dir.is_absolute() {
        dir.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(dir)
    } else {
        dir.to_path_buf()
    };
    abs.ancestors().any(|anc| anc.join(".git").exists())
}

fn codex_approval_policy(policy: ApprovalPolicy) -> &'static str {
    match policy {
        ApprovalPolicy::None => "never",
        _ => "on-request",
    }
}

fn build_codex_initialize_request() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "clientInfo": {
                "name": "lokiro",
                "title": "Lokiro Orchestrator",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "capabilities": {
                "experimentalApi": false,
            }
        }
    })
}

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
        let base = match (&ctx.session_continuation, sys) {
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
        };
        apply_working_dir_switch_context(ctx, base)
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
        if !is_inside_git_repo(&ctx.working_dir) {
            args.push("--skip-git-repo-check".into());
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
        // Deliver prompt over stdin (`-`) to avoid Windows cmd.exe 8,191-char / newline limits.
        args.push("-".to_string());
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
        let mut cmd = build_resolved_command(&self.codex_bin);
        cmd.args(Self::build_args_with_subagent_config(ctx, include_subagent_config))
            .current_dir(&ctx.working_dir);
        let prompt = Self::compose_prompt(ctx);
        let stream = run_streaming_cli_child(
            cmd,
            &self.codex_bin,
            "codex exec",
            ctx,
            sink,
            &self.cancellations,
            false,
            false,
            Some(prompt),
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
        "item/permissions/requestApproval" => ApprovalKind::Custom,
        _ => return None,
    };
    let request_id = match id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let title = match method {
        "item/commandExecution/requestApproval" | "execCommandApproval" => {
            let cmd = params
                .get("command")
                .or_else(|| params.get("parsedCmd"))
                .and_then(Value::as_str)
                .unwrap_or("Command execution approval");
            format!("Codex Command Approval: {cmd}")
        }
        "item/permissions/requestApproval" => {
            let mut scopes = Vec::new();
            if let Some(perms) = params.get("permissions").and_then(Value::as_object) {
                if perms.get("network").is_some_and(|v| !v.is_null()) {
                    scopes.push("network");
                }
                if perms.get("fileSystem").or_else(|| perms.get("file_system")).is_some_and(|v| !v.is_null()) {
                    scopes.push("fileSystem");
                }
            }
            if scopes.is_empty() {
                "Codex Permissions Approval".into()
            } else {
                format!("Codex Permissions Approval ({})", scopes.join(", "))
            }
        }
        _ => "Codex File Change Approval".into(),
    };
    let description = read_first_nonempty_json_str(params, &["reason", "cwd"]).unwrap_or_else(|| method.into());
    Some(RuntimeApprovalRequest { request_id, kind, title, description, payload: json!({ "method": method, "params": params }) })
}

pub fn format_codex_approval_response(id: Value, decision: ApprovalDecision) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": { "decision": decision.as_codex_str() } })
}

/// Formats a JSON-RPC v2 approval response matching the exact server request method schema
/// (handling `item/permissions/requestApproval`'s `PermissionsRequestApprovalResponse` shape).
pub fn format_codex_approval_response_for_request(
    id: Value,
    method: &str,
    params: &Value,
    decision: ApprovalDecision,
) -> Value {
    if method == "item/permissions/requestApproval" {
        let permissions = match decision {
            ApprovalDecision::Accept => {
                params.get("permissions").cloned().filter(|v| v.is_object()).unwrap_or_else(|| json!({}))
            }
            ApprovalDecision::Decline => json!({}),
        };
        return json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "permissions": permissions,
                "scope": "turn"
            }
        });
    }
    format_codex_approval_response(id, decision)
}

fn extract_turn_error_message(turn: &Value, fallback_params: &Value, status: &str) -> String {
    if let Some(err) = turn.get("error") {
        if let Some(msg) = err.as_str().and_then(non_empty_trimmed) {
            return msg.to_string();
        }
        if let Some(msg) = err.get("message").and_then(Value::as_str).and_then(non_empty_trimmed) {
            let details = err
                .get("additionalDetails")
                .or_else(|| err.get("additional_details"))
                .and_then(Value::as_str)
                .and_then(non_empty_trimmed);
            return match details {
                Some(extra) => format!("{msg} ({extra})"),
                None => msg.to_string(),
            };
        }
    }
    extract_json_error_message(turn)
        .or_else(|| extract_json_error_message(fallback_params))
        .unwrap_or_else(|| format!("codex app-server turn {status}"))
}

fn extract_turn_completed_summary(params: &Value) -> String {
    let direct = extract_text_field(params);
    if !direct.is_empty() {
        return direct;
    }
    if let Some(items) = params.get("turn").and_then(|t| t.get("items")).and_then(Value::as_array) {
        for item in items.iter().rev() {
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
            if matches!(item_type, "agentMessage" | "agent_message") {
                let text = extract_text_field(item);
                if !text.is_empty() {
                    return text;
                }
            }
        }
    }
    String::new()
}

pub fn parse_codex_notification(step_id: &str, method: &str, params: &Value) -> Option<AdapterEvent> {
    match method {
        "item/agentMessage/delta" | "item/commandExecution/outputDelta" => Some(AdapterEvent::OutputDelta {
            step_id: step_id.into(),
            stream: if method.contains("commandExecution") { "command" } else { "assistant" }.into(),
            text: params.get("delta").or_else(|| params.get("text")).and_then(Value::as_str).unwrap_or("").into(),
        }),
        "item/fileChange/outputDelta" => Some(AdapterEvent::OutputDelta {
            step_id: step_id.into(),
            stream: "file_change".into(),
            text: params.get("delta").or_else(|| params.get("text")).and_then(Value::as_str).unwrap_or("").into(),
        }),
        "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => Some(AdapterEvent::OutputDelta {
            step_id: step_id.into(),
            stream: "reasoning".into(),
            text: params.get("delta").or_else(|| params.get("text")).and_then(Value::as_str).unwrap_or("").into(),
        }),
        "item/mcpToolCall/progress" => {
            let msg = read_first_nonempty_json_str(params, &["message", "text", "summary"])
                .unwrap_or_else(|| "item/mcpToolCall/progress".into());
            Some(AdapterEvent::Progress {
                step_id: step_id.into(),
                percent: None,
                message: msg,
            })
        }
        "turn/diff/updated" => {
            let diff = params.get("diff").and_then(Value::as_str).unwrap_or("");
            let summary = if diff.trim().is_empty() {
                "turn diff updated".to_string()
            } else {
                let line_count = diff.lines().count();
                let preview = truncate_utf8_bytes(diff.trim(), 240, "...");
                format!("turn diff updated ({line_count} lines): {preview}")
            };
            Some(AdapterEvent::Artifact {
                step_id: step_id.into(),
                name: "turn_diff".into(),
                path: None,
                summary,
            })
        }
        "model/rerouted" => {
            let from_model = params
                .get("fromModel")
                .or_else(|| params.get("from_model"))
                .and_then(Value::as_str)
                .and_then(non_empty_trimmed);
            let to_model = params
                .get("toModel")
                .or_else(|| params.get("to_model"))
                .and_then(Value::as_str)
                .and_then(non_empty_trimmed);
            let reason = params.get("reason").and_then(Value::as_str).and_then(non_empty_trimmed);
            let msg = match (from_model, to_model, reason) {
                (Some(f), Some(t), Some(r)) => format!("model rerouted: {f} -> {t} ({r})"),
                (Some(f), Some(t), None) => format!("model rerouted: {f} -> {t}"),
                (_, Some(t), Some(r)) => format!("model rerouted to {t} ({r})"),
                (_, Some(t), None) => format!("model rerouted to {t}"),
                _ => "model rerouted".to_string(),
            };
            if let Some(tid) = params
                .get("threadId")
                .or_else(|| params.get("thread_id"))
                .and_then(Value::as_str)
                .and_then(non_empty_trimmed)
            {
                Some(AdapterEvent::ConversationState {
                    step_id: step_id.into(),
                    conversation_id: tid.into(),
                    provider: AgentProvider::Codex,
                    model: to_model.map(ToString::to_string),
                    run_state: "RUN_STATE_RUNNING".into(),
                    summary: Some(msg),
                })
            } else {
                Some(AdapterEvent::Progress {
                    step_id: step_id.into(),
                    percent: None,
                    message: msg,
                })
            }
        }
        "item/started" | "item/completed" => {
            if let Some(item) = params.get("item")
                && let Some(item_type) = item.get("type").and_then(Value::as_str)
            {
                if is_subagent_item_type(item_type) {
                    let tool = read_first_nonempty_json_str(item, &["tool", "name", "action"])
                        .unwrap_or_else(|| item_type.to_string());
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
                if method == "item/started" && matches!(item_type, "mcpToolCall" | "mcp_tool_call") {
                    let server = item.get("server").and_then(Value::as_str).and_then(non_empty_trimmed);
                    let tool = read_first_nonempty_json_str(item, &["tool", "name"]).unwrap_or_else(|| "mcp_tool".into());
                    let tool_name = match server {
                        Some(srv) => format!("mcp:{srv}:{tool}"),
                        None => format!("mcp:{tool}"),
                    };
                    return Some(AdapterEvent::ToolCall {
                        step_id: step_id.into(),
                        tool_name,
                        arguments: item.get("arguments").cloned().unwrap_or_else(|| item.clone()),
                    });
                }
                if method == "item/started" && matches!(item_type, "commandExecution" | "command_execution") {
                    let cmd = item.get("command").and_then(Value::as_str).unwrap_or("command");
                    return Some(AdapterEvent::ToolCall {
                        step_id: step_id.into(),
                        tool_name: "command_execution".into(),
                        arguments: json!({ "command": cmd, "method": method }),
                    });
                }
                if method == "item/completed" && matches!(item_type, "agentMessage" | "agent_message") {
                    let text = extract_text_field(item);
                    if !text.is_empty() {
                        return Some(AdapterEvent::OutputDelta {
                            step_id: step_id.into(),
                            stream: "assistant".into(),
                            text,
                        });
                    }
                }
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
        "turn/completed" => {
            if let Some(turn) = params.get("turn")
                && let Some(status) = turn.get("status").and_then(Value::as_str)
                && matches!(status, "failed" | "interrupted")
            {
                return Some(AdapterEvent::Failed {
                    step_id: step_id.into(),
                    error: extract_turn_error_message(turn, params, status),
                });
            }
            Some(AdapterEvent::Completed {
                step_id: step_id.into(),
                summary: extract_turn_completed_summary(params),
                raw_output: Some(params.clone()),
            })
        }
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

    /// Builds CLI arguments for launching `codex app-server --stdio`, propagating `ctx.mcp_server_url`
    /// via `-c mcp_servers.lokiro.url="..."` so Lokiro MCP tools connect automatically.
    pub fn build_spawn_args(ctx: &ExecutionContext) -> Vec<String> {
        let mut args = vec!["app-server".to_string()];
        if let Some(mcp_url) = ctx.mcp_server_url.as_deref().and_then(non_empty_trimmed) {
            args.extend(["-c".into(), format!("mcp_servers.lokiro.url=\"{mcp_url}\"")]);
        }
        args.push("--stdio".to_string());
        args
    }

    pub fn build_handshake_requests(ctx: &ExecutionContext) -> (Value, Value, Value) {
        Self::build_handshake_requests_with_subagent_config(ctx, true)
    }

    pub fn build_handshake_requests_with_subagent_config(
        ctx: &ExecutionContext,
        include_subagent_config: bool,
    ) -> (Value, Value, Value) {
        let init = build_codex_initialize_request();
        let initialized = json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} });
        let mut thread_params = json!({
            "cwd": ctx.working_dir.to_string_lossy().into_owned(),
            "sandbox": sandbox_for(ctx.task.isolation_mode),
            "approvalPolicy": codex_approval_policy(ctx.task.approval_policy),
        });
        if let Some(model) = ctx.model.as_deref().and_then(non_empty_trimmed) {
            thread_params["model"] = json!(model);
        }
        let mut config_map = serde_json::Map::new();
        if include_subagent_config {
            let policy = ctx.subagent_policy();
            config_map.insert("features".to_string(), json!({ "multi_agent": policy.enabled }));
            if policy.enabled {
                config_map.insert("agents".to_string(), json!({ "max_threads": policy.max_parallel_subagents }));
            }
        }
        if let Some(mcp_url) = ctx.mcp_server_url.as_deref().and_then(non_empty_trimmed) {
            config_map.insert("mcp_servers".to_string(), json!({ "lokiro": { "url": mcp_url } }));
        }
        if !config_map.is_empty() {
            thread_params["config"] = Value::Object(config_map);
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
        apply_working_dir_switch_context(
            ctx,
            strip_system_prefix(ctx.system_prompt.as_deref(), &ctx.prompt).to_string(),
        )
    }

    pub fn build_turn_start_request(thread_id: &str, prompt: &str) -> Value {
        Self::build_turn_start_request_with_options(thread_id, prompt, None, None)
    }

    pub fn build_turn_start_request_with_effort(
        thread_id: &str,
        prompt: &str,
        effort: Option<ReasoningEffort>,
    ) -> Value {
        Self::build_turn_start_request_with_options(thread_id, prompt, None, effort)
    }

    pub fn build_turn_start_request_with_options(
        thread_id: &str,
        prompt: &str,
        model: Option<&str>,
        effort: Option<ReasoningEffort>,
    ) -> Value {
        let mut params = json!({ "threadId": thread_id, "input": [{ "type": "text", "text": prompt }] });
        if let Some(m) = model.and_then(non_empty_trimmed) {
            params["model"] = json!(m);
        }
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
        let mut child = build_resolved_command(&self.codex_bin)
            .args(Self::build_spawn_args(ctx))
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
        let stderr_handle = child.stderr.take().map(|pipe| {
            tokio::spawn(async move {
                let mut err_lines = BufReader::new(pipe).lines();
                let mut buf = Vec::new();
                while let Ok(Some(line)) = err_lines.next_line().await {
                    buf.push(line);
                }
                buf.join("\n")
            })
        });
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

        let resumed_thread_id = match &ctx.session_continuation {
            Some(SessionContinuation::Resume { session_id }) => non_empty_trimmed(session_id),
            _ => None,
        };
        let thread_id = thread_resp
            .get("thread")
            .and_then(|t| t.get("id"))
            .or_else(|| thread_resp.get("threadId"))
            .or_else(|| thread_resp.get("thread_id"))
            .and_then(Value::as_str)
            .and_then(non_empty_trimmed)
            .or(resumed_thread_id)
            .ok_or_else(|| LokiroError::Runtime("codex app-server thread/start missing threadId".into()))?
            .to_string();
        let mut active_model = thread_resp
            .get("model")
            .and_then(Value::as_str)
            .and_then(non_empty_trimmed)
            .map(ToString::to_string)
            .or_else(|| ctx.model.clone());
        sink.conv_state(&thread_id, AgentProvider::Codex, active_model.clone(), "RUN_STATE_RUNNING", Some(format!("codex app-server thread {thread_id}"))).await;

        let started_at = Instant::now();
        write_jsonrpc_line(
            &mut stdin,
            &Self::build_turn_start_request_with_options(
                &thread_id,
                &Self::effective_turn_prompt(ctx),
                ctx.model.as_deref(),
                ctx.effort,
            ),
        )
        .await?;

        let mut accumulated_text = String::new();
        let mut final_raw: Option<Value> = None;
        let mut latest_usage: Option<LlmUsageStats> = None;
        let mut first_delta_at: Option<Instant> = None;
        let mut tool_calls_count: u64 = 0;
        let mut turn_completed = false;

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
                                write_jsonrpc_line(&mut stdin, &format_codex_approval_response_for_request(id, &method, &params, decision)).await?;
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
                                    AdapterEvent::ConversationState { model: Some(m), .. } => {
                                        active_model = Some(m.clone());
                                    }
                                    AdapterEvent::OutputDelta { stream, text, .. } if stream == "assistant" => {
                                        if !text.is_empty() { first_delta_at.get_or_insert_with(Instant::now); }
                                        accumulated_text.push_str(text);
                                    }
                                    AdapterEvent::ToolCall { .. } => tool_calls_count += 1,
                                    AdapterEvent::Completed { raw_output, summary, .. } => {
                                        turn_completed = true;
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
        let status = child.wait().await.ok();
        let stderr_text = match stderr_handle {
            Some(h) => h.await.unwrap_or_default(),
            None => String::new(),
        };
        if !turn_completed
            && let Some(st) = status
            && !st.success()
        {
            let msg = format!(
                "codex app-server exited before turn/completed with status {:?}: {}",
                st.code(),
                stderr_text.trim()
            );
            sink.failed(&msg).await;
            return Err(LokiroError::Runtime(msg));
        }

        if let Some(ref resolved_model) = active_model {
            let obj = final_raw.get_or_insert_with(|| json!({}));
            if let Some(map) = obj.as_object_mut() {
                map.entry("effective_model".to_string()).or_insert_with(|| json!(resolved_model));
            }
        }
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
            active_model.as_deref().unwrap_or("codex-app-server"),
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
