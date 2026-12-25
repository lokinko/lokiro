//! Agent runtime adapters, file lease evaluator/manager, and Git worktree manager for Lokiro.

pub mod adapter;
pub mod antigravity;
pub mod antigravity_models;
pub mod api_clients;
pub mod codex_cli;
pub mod leases;
pub mod mock;
pub mod project_discovery;
pub mod worktree;

pub use lokiro_core::{LokiroError, LokiroResult};

pub use adapter::{
    AdapterEvent, ApprovalBridge, ApprovalCallback, ApprovalDecision, BoxFuture, ConversationTurn,
    ExecutionContext, ExecutionOutcome, PendingApprovalPrompt, RuntimeAdapter,
    RuntimeApprovalRequest, RuntimeBinaryStatus, RuntimeHealth, SessionContinuation,
    StepExecutionContext, build_resolved_command, command_for_resolved_path, detect_local_runtimes,
    detect_local_runtimes_with_refresh, find_binary_in_path, resolve_binary_path,
};
pub use antigravity::{
    ANTIGRAVITY_MODEL_PRESETS, ANTIGRAVITY_STANDALONE_PROJECT_ID, ANTIGRAVITY_SUPPORTED_EFFORTS,
    AntigravityCliAdapter, AntigravityConnector, AntigravityConversationAdapter,
    AntigravityModelPreset, AntigravityModelResolution, AntigravityModelTier,
    AntigravityProjectInfo, AntigravityProjectResolution, CODEX_PROJECT_ID_PREFIX,
    CliProjectEnvAction, DEFAULT_ANTIGRAVITY_EFFORT, DEFAULT_ANTIGRAVITY_MODEL,
    FALLBACK_ANTIGRAVITY_NEON_MODEL, antigravity_default_effort_for_model,
    antigravity_model_presets, antigravity_preset_model_ids, antigravity_project_path_matches,
    antigravity_tier_for_effort, find_antigravity_model_preset,
    format_prior_conversation_fallback_context, infer_antigravity_tier_hint,
    is_codex_project_id, is_standalone_antigravity_project_id, normalize_antigravity_project_path,
};
pub use antigravity_models::{
    AntigravityDiscoveredModel, AntigravityModelCatalog, DEFAULT_ANTIGRAVITY_MODELS_CACHE_TTL,
    antigravity_models_cache_ttl, compute_antigravity_models_fingerprint,
    discover_antigravity_models, invalidate_antigravity_models_cache, parse_agy_cli_models_output,
    parse_antigravity_models_response,
};
pub use api_clients::{
    CodexApiAdapter, DEFAULT_CODEX_API_MODEL, DEFAULT_GEMINI_BASE_URL,
    DEFAULT_GEMINI_HISTORY_TOKEN_BUDGET, DEFAULT_GEMINI_MODEL, DEFAULT_OPENAI_RESPONSES_URL,
    GeminiApiAdapter, MAX_CODEX_API_CONCURRENCY, MAX_PROMPT_CACHE_KEY_LEN,
    compact_gemini_conversation_history, normalize_prompt_cache_key,
};
pub use codex_cli::{
    CodexAppServerAdapter, CodexDiscoveredModel, CodexDiscoverySnapshot, CodexExecAdapter,
    CodexModelServiceTier, CodexReasoningEffortOption, CodexSubscriptionStatus, JsonRpcFrame,
    discover_codex_models, format_codex_approval_response,
    format_codex_approval_response_for_request, parse_codex_account_response,
    parse_codex_approval_request, parse_codex_login_status, parse_codex_model_list_response,
    parse_codex_notification, parse_codex_reasoning_effort, parse_jsonrpc_frame,
    probe_codex_discovery, probe_codex_discovery_with_bin, probe_codex_subscription,
};
pub use leases::{
    DEFAULT_LEASE_TTL_SECONDS, LeaseAcquireRequest, LeaseEvaluator, LeaseManager,
    MAX_LEASE_TTL_SECONDS,
};
pub use mock::{
    MockAgentAdapter, MockAgentConfig, MockFileWrite, MockRuntimeCallbacks, NoopMockCallbacks,
};
pub use project_discovery::{
    LocalProjectDiscoveryPaths, discover_local_antigravity_projects,
    discover_local_codex_projects, discover_local_projects, parse_codex_config_toml_projects,
};
pub use worktree::{
    ConflictedFileInfo, DEFAULT_MAX_PATCH_BYTES, DiffSummary, LocalWipApplyOutcome,
    LocalWipPrepOutcome, ManagedWorktreeEntry, MergeConflictDetails, MergeConflictKind,
    MergeWorktreeOutcome, PreparedLocalWipConflict, PruneWorktreesReport, WorktreeInfo,
    WorktreeManager, WorktreeResumeState, resolve_git_binary, short_id,
};

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};

fn build_http_client(no_proxy: bool) -> reqwest::Client {
    let mut b = reqwest::Client::builder()
        .pool_max_idle_per_host(4)
        .pool_idle_timeout(Duration::from_secs(30));
    if no_proxy {
        b = b.no_proxy();
    }
    b.build().unwrap_or_else(|_| reqwest::Client::new())
}

pub(crate) fn shared_http_client() -> reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| build_http_client(false)).clone()
}

pub fn local_http_client() -> reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| build_http_client(true)).clone()
}

pub(crate) fn non_empty_trimmed(s: &str) -> Option<&str> {
    let t = s.trim();
    (!t.is_empty()).then_some(t)
}

pub(crate) fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().and_then(|v| non_empty_trimmed(&v).map(ToString::to_string))
}

pub(crate) struct TtlCache<K, V> {
    inner: RwLock<HashMap<K, (Instant, V)>>,
    max_entries: usize,
}

impl<K: Eq + Hash, V: Clone> TtlCache<K, V> {
    pub(crate) fn new(max_entries: usize) -> Self {
        Self { inner: RwLock::new(HashMap::new()), max_entries }
    }

    pub(crate) fn get(&self, key: &K, ttl: Duration) -> Option<V> {
        if ttl.is_zero() {
            return None;
        }
        let guard = self.inner.read().ok()?;
        guard.get(key).and_then(|(ts, v)| (ts.elapsed() < ttl).then(|| v.clone()))
    }

    pub(crate) fn insert(&self, key: K, val: V, ttl: Duration) {
        if ttl.is_zero() {
            return;
        }
        if let Ok(mut guard) = self.inner.write() {
            if guard.len() >= self.max_entries {
                guard.retain(|_, (ts, _)| ts.elapsed() < ttl);
                if guard.len() >= self.max_entries {
                    guard.clear();
                }
            }
            guard.insert(key, (Instant::now(), val));
        }
    }

    #[allow(dead_code)]
    pub(crate) fn remove(&self, key: &K) {
        if let Ok(mut guard) = self.inner.write() {
            guard.remove(key);
        }
    }

    #[allow(dead_code)]
    pub(crate) fn clear(&self) {
        if let Ok(mut guard) = self.inner.write() {
            guard.clear();
        }
    }
}
