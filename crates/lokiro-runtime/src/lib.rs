//! Agent runtime adapters, file lease evaluator/manager, and Git worktree manager for Lokiro.

pub mod adapter;
pub mod antigravity;
pub mod api_clients;
pub mod codex_cli;
pub mod leases;
pub mod mock;
pub mod project_discovery;
pub mod worktree;

pub use lokiro_core::{LokiroError, LokiroResult};

pub use adapter::{
    AdapterEvent, ApprovalBridge, ApprovalCallback, ApprovalDecision, BoxFuture, ConversationTurn, ExecutionContext, ExecutionOutcome, PendingApprovalPrompt, RuntimeAdapter,
    RuntimeApprovalRequest, RuntimeBinaryStatus, RuntimeHealth, SessionContinuation, StepExecutionContext, detect_local_runtimes, find_binary_in_path,
};
pub use antigravity::{
    ANTIGRAVITY_MODEL_PRESETS, ANTIGRAVITY_STANDALONE_PROJECT_ID, ANTIGRAVITY_SUPPORTED_EFFORTS, AntigravityCliAdapter, AntigravityConnector, AntigravityConversationAdapter,
    AntigravityModelPreset, AntigravityModelResolution, AntigravityModelTier, AntigravityProjectInfo, AntigravityProjectResolution, CODEX_PROJECT_ID_PREFIX, CliProjectEnvAction,
    DEFAULT_ANTIGRAVITY_EFFORT, DEFAULT_ANTIGRAVITY_MODEL, FALLBACK_ANTIGRAVITY_NEON_MODEL, antigravity_default_effort_for_model, antigravity_model_presets, antigravity_preset_model_ids,
    antigravity_project_path_matches, antigravity_tier_for_effort, find_antigravity_model_preset, is_codex_project_id, is_standalone_antigravity_project_id, normalize_antigravity_project_path,
};
pub use project_discovery::{
    LocalProjectDiscoveryPaths, discover_local_antigravity_projects, discover_local_codex_projects,
    discover_local_projects, parse_codex_config_toml_projects,
};
pub use api_clients::{
    CodexApiAdapter, DEFAULT_CODEX_API_MODEL, DEFAULT_GEMINI_BASE_URL, DEFAULT_GEMINI_HISTORY_TOKEN_BUDGET, DEFAULT_GEMINI_MODEL, DEFAULT_OPENAI_RESPONSES_URL,
    GeminiApiAdapter, MAX_CODEX_API_CONCURRENCY, MAX_PROMPT_CACHE_KEY_LEN, compact_gemini_conversation_history, normalize_prompt_cache_key,
};
pub use codex_cli::{ CodexAppServerAdapter, CodexExecAdapter, JsonRpcFrame, format_codex_approval_response, parse_codex_approval_request, parse_codex_notification, parse_jsonrpc_frame };
pub use leases::{ DEFAULT_LEASE_TTL_SECONDS, LeaseAcquireRequest, LeaseEvaluator, LeaseManager, MAX_LEASE_TTL_SECONDS };
pub use mock::{ MockAgentAdapter, MockAgentConfig, MockFileWrite, MockRuntimeCallbacks, NoopMockCallbacks };
pub use worktree::{ ConflictedFileInfo, DEFAULT_MAX_PATCH_BYTES, DiffSummary, ManagedWorktreeEntry, MergeConflictDetails, MergeWorktreeOutcome, PruneWorktreesReport, WorktreeInfo, WorktreeManager, WorktreeResumeState, resolve_git_binary, short_id };

pub(crate) fn shared_http_client() -> reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| { reqwest::Client::builder().pool_max_idle_per_host(4).pool_idle_timeout(std::time::Duration::from_secs(30)).build().unwrap_or_else(|_| reqwest::Client::new()) }).clone()
}

pub fn local_http_client() -> reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| { reqwest::Client::builder().no_proxy().pool_max_idle_per_host(4).pool_idle_timeout(std::time::Duration::from_secs(30)).build().unwrap_or_else(|_| reqwest::Client::new()) }).clone()
}
