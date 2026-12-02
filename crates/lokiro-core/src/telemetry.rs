//! Token consumption, KV-cache telemetry, pricing estimation, and Dashboard aggregation.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Datelike, Duration as ChronoDuration, NaiveDate, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::context::estimate_tokens;
use crate::model::{ AgentProvider, AgentTransport, AuditEvent, MasterContextDoc, RunStatus, TaskNode, TaskStatus, WorkflowRun };
use crate::utils::read_first_nonempty_json_str;

/// Normalized per-call LLM token, KV-cache, context window, and timing telemetry.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct LlmUsageStats {
    #[serde(default, skip_serializing_if = "Option::is_none")] pub model: Option<String>,
    #[serde(default)] pub input_tokens: u64,
    #[serde(default)] pub cache_read_tokens: u64,
    #[serde(default)] pub cache_write_tokens: u64,
    #[serde(default)] pub output_tokens: u64,
    #[serde(default)] pub thinking_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub context_used_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub ttft_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub streaming_ms: Option<u64>,
    #[serde(default)] pub duration_ms: u64,
    #[serde(default)] pub tool_calls_count: u64,
    #[serde(default)] pub tool_exec_ms: u64,
    #[serde(default)] pub estimated: bool,
}

impl LlmUsageStats {
    pub fn total_input_tokens(&self) -> u64 { self.input_tokens.saturating_add(self.cache_read_tokens).saturating_add(self.cache_write_tokens) }
    pub fn total_tokens(&self) -> u64 { self.total_input_tokens().saturating_add(self.output_tokens) }
    pub fn response_tokens(&self) -> u64 { self.output_tokens.saturating_sub(self.thinking_tokens) }
    pub fn cache_hit_pct(&self) -> Option<f64> { pct_opt(self.cache_read_tokens, self.total_input_tokens()) }
}

/// Persisted telemetry record for a single runtime/LLM execution or MCP-reported usage event.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct LlmUsageRecord {
    pub id: String,
    pub workspace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub step_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub agent_id: Option<String>,
    pub provider: AgentProvider,
    pub transport: AgentTransport,
    pub model: String,
    pub phase: String,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub thinking_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub context_used_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub ttft_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub streaming_ms: Option<u64>,
    pub duration_ms: u64,
    pub tool_calls_count: u64,
    pub tool_exec_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub cache_savings_usd: Option<f64>,
    pub estimated: bool,
    #[serde(default)] pub metadata: Value,
    pub created_at: DateTime<Utc>,
}

impl LlmUsageRecord {
    pub fn total_input_tokens(&self) -> u64 { self.input_tokens.saturating_add(self.cache_read_tokens).saturating_add(self.cache_write_tokens) }
    pub fn total_tokens(&self) -> u64 { self.total_input_tokens().saturating_add(self.output_tokens) }
    pub fn response_tokens(&self) -> u64 { self.output_tokens.saturating_sub(self.thinking_tokens) }
    pub fn cache_hit_pct(&self) -> Option<f64> { pct_opt(self.cache_read_tokens, self.total_input_tokens()) }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct DashboardDateRange {
    pub range: String,
    pub start_date: String,
    pub end_date: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub date_filter: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct DashboardKpis {
    pub total_calls: u64,
    pub total_runs: u64,
    pub active_runs: u64,
    pub total_tasks: u64,
    pub completed_tasks: u64,
    pub total_tokens: u64,
    pub total_input_tokens: u64,
    pub uncached_input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub thinking_tokens: u64,
    pub response_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub cache_hit_pct: Option<f64>,
    pub cache_hit_calls: u64,
    pub evaluated_cache_calls: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub total_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub cache_savings_usd: Option<f64>,
    pub priced_calls: u64,
    pub total_tool_calls: u64,
    pub tool_exec_sec: f64,
    pub active_duration_sec: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub avg_ttft_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub avg_output_tps: Option<f64>,
    pub master_context_tokens: u64,
    pub master_context_docs_count: u64,
    pub pinned_docs_tokens: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct DailyUsagePoint {
    pub date: String,
    pub total_tokens: u64,
    pub uncached_input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub cache_hit_pct: Option<f64>,
    pub cost_usd: f64,
    pub cache_savings_usd: f64,
    pub priced_calls: u64,
    pub call_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct HeatmapCell {
    pub date: String,
    pub day_of_week: u32,
    pub calls: u64,
    pub total_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub cache_hit_pct: Option<f64>,
    pub level_calls: u8,
    pub level_tokens: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct ModelUsageSummary {
    pub model: String,
    pub provider: AgentProvider,
    pub total_tokens: u64,
    pub total_input_tokens: u64,
    pub uncached_input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub thinking_tokens: u64,
    pub call_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub cache_hit_pct: Option<f64>,
    pub share_pct: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub cache_savings_usd: Option<f64>,
    pub priced: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub avg_ttft_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub avg_tps: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct TokenBreakdownItem { pub key: String, pub label: String, pub color: String, pub tokens: u64, pub pct: f64 }

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct TimingBreakdownItem { pub key: String, pub label: String, pub color: String, pub sec: f64, pub pct: f64, pub count: u64 }

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct TimingBreakdown {
    pub total_sec: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub avg_output_tps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub avg_ttft_ms: Option<f64>,
    pub items: Vec<TimingBreakdownItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct RankedMetricItem {
    pub name: String,
    pub count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub secondary_value: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct ProviderUsageSummary {
    pub provider: AgentProvider,
    pub total_tokens: u64,
    pub cache_read_tokens: u64,
    pub total_input_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub cache_hit_pct: Option<f64>,
    pub call_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub cost_usd: Option<f64>,
    pub priced: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct TaskUsageSummary {
    pub task_id: String,
    pub task_title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub status: Option<TaskStatus>,
    pub total_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub cache_hit_pct: Option<f64>,
    pub call_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub cost_usd: Option<f64>,
    pub priced: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct TelemetryRecentCall {
    pub id: String,
    pub model: String,
    pub provider: AgentProvider,
    pub phase: String,
    pub total_input_tokens: u64,
    pub uncached_input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub thinking_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub cache_hit_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub ttft_ms: Option<u64>,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub tps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub cost_usd: Option<f64>,
    pub estimated: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct TelemetrySessionSummary {
    pub id: String,
    pub kind: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub task_id: Option<String>,
    pub provider: AgentProvider,
    pub model: String,
    pub status: String,
    pub calls: u64,
    pub steps_count: u64,
    pub total_tokens: u64,
    pub total_input_tokens: u64,
    pub uncached_input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub thinking_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub cache_hit_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub latest_cache_hit_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub context_used_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub context_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub cache_savings_usd: Option<f64>,
    pub priced: bool,
    pub duration_sec: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub avg_ttft_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub avg_tps: Option<f64>,
    pub last_activity_at: DateTime<Utc>,
    pub date_key: String,
    #[serde(default)] pub models: Vec<ModelUsageSummary>,
    #[serde(default)] pub recent_calls: Vec<TelemetryRecentCall>,
}

pub const CONTEXT_SPIKE_DELTA_THRESHOLD: u64 = 12_000;
pub const CACHE_IDLE_TTL_GAP_SECONDS: i64 = 240;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")] pub enum CacheDropReason { ModelSwitch, IdleTtlGap, PrefixInvalidation }

impl CacheDropReason {
    pub const fn as_str(self) -> &'static str { match self { Self::ModelSwitch => "model_switch", Self::IdleTtlGap => "idle_ttl_gap", Self::PrefixInvalidation => "prefix_invalidation" } }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct CacheDropBreakdown {
    pub model_switch_drops: u64,
    pub model_switch_wasted_tokens: u64,
    pub idle_ttl_gap_drops: u64,
    pub idle_ttl_gap_wasted_tokens: u64,
    pub prefix_invalidation_drops: u64,
    pub prefix_invalidation_wasted_tokens: u64,
    pub total_drops: u64,
    pub total_wasted_tokens: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ContextPatternHotspot { pub kind: String, pub pattern: String, pub occurrences: u64, pub tokens_impact: u64 }

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ContextOptimizationRecommendation { pub code: String, pub severity: String, pub title: String, pub detail: String, pub estimated_recoverable_tokens: u64 }

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct ContextCacheDiagnostics {
    pub analyzed_sessions: u64,
    pub analyzed_turns: u64,
    pub total_input_tokens: u64,
    pub total_uncached_input_tokens: u64,
    pub cold_start_uncached_tokens: u64,
    pub mid_session_drop_uncached_tokens: u64,
    pub steady_delta_uncached_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub mid_session_drop_share_pct: Option<f64>,
    pub cache_drops: CacheDropBreakdown,
    pub peak_context_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub peak_context_session_id: Option<String>,
    pub single_turn_spike_count: u64,
    pub single_turn_spike_threshold: u64,
    pub max_single_turn_delta: u64,
    #[serde(default)] pub repeated_patterns: Vec<ContextPatternHotspot>,
    #[serde(default)] pub recommendations: Vec<ContextOptimizationRecommendation>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct DashboardSnapshot {
    pub workspace_id: String,
    pub generated_at: DateTime<Utc>,
    pub date_range: DashboardDateRange,
    pub kpis: DashboardKpis,
    #[serde(default)] pub daily_series: Vec<DailyUsagePoint>,
    #[serde(default)] pub activity_heatmap: Vec<HeatmapCell>,
    #[serde(default)] pub model_usage: Vec<ModelUsageSummary>,
    #[serde(default)] pub token_breakdown: Vec<TokenBreakdownItem>,
    pub timing_breakdown: TimingBreakdown,
    #[serde(default)] pub provider_usage: Vec<ProviderUsageSummary>,
    #[serde(default)] pub tool_calls_rank: Vec<RankedMetricItem>,
    #[serde(default)] pub task_usage_rank: Vec<RankedMetricItem>,
    #[serde(default)] pub sessions: Vec<TelemetrySessionSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub context_diagnostics: Option<ContextCacheDiagnostics>,
}

#[derive(Debug, Clone, Default)]
pub struct DashboardQueryOptions {
    pub range: String,
    pub date_filter: Option<String>,
    pub provider_filter: Option<AgentProvider>,
    pub run_id_filter: Option<String>,
    pub now: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelPricingTier { pub id: &'static str, pub input_per_1m: f64, pub cache_read_per_1m: f64, pub cache_write_per_1m: f64, pub output_per_1m: f64 }

const fn tier(id: &'static str, input: f64, cache_read: f64, cache_write: f64, output: f64) -> ModelPricingTier { ModelPricingTier { id, input_per_1m: input, cache_read_per_1m: cache_read, cache_write_per_1m: cache_write, output_per_1m: output } }

pub fn lookup_model_pricing(model: &str) -> Option<ModelPricingTier> {
    let m = model.trim().to_ascii_lowercase();
    if m.is_empty() { return None; }
    if (m.contains("claude") && m.contains("opus")) || m.contains("opus-4") || m.contains("opus-5") {
        Some(tier("claude-opus", 15.0, 1.5, 18.75, 75.0))
    } else if (m.contains("claude") && m.contains("sonnet")) || m.contains("sonnet-") {
        Some(tier("claude-sonnet", 3.0, 0.3, 3.75, 15.0))
    } else if m.contains("haiku") { Some(tier("claude-haiku", 0.8, 0.08, 1.0, 4.0)) } else if m.contains("neon") || (m.contains("gemini") && m.contains("pro")) || m == "pro" {
        Some(tier("gemini-4-neon", 1.25, 0.125, 1.5625, 10.0))
    } else if m.contains("carbon") { Some(tier("gemini-4-carbon", 0.6, 0.06, 0.75, 5.0)) } else if m.contains("argon") { Some(tier("gemini-4-argon", 0.25, 0.025, 0.3125, 2.0)) } else if m.contains("hydrogen") { Some(tier("gemini-4-hydrogen", 2.0, 0.2, 2.5, 12.0)) } else if (m.contains("gemini") && m.contains("flash"))
        || m.contains("gemini-3")
        || m.contains("gemini-2.5")
        || matches!(m.as_str(), "flash" | "flash_lite")
    { Some(tier("gemini-flash", 0.3, 0.03, 0.375, 2.5)) } else if m.contains("gpt-oss") { Some(tier("gpt-oss", 0.2, 0.05, 0.2, 0.8)) } else if m.contains("gpt-4.1") { Some(tier("gpt-4.1", 2.0, 0.5, 2.0, 8.0)) } else if m.contains("codex") || m.contains("gpt-6") || m.contains("gpt-5") {
        Some(tier("gpt-6-codex", 2.5, 0.25, 2.5, 15.0))
    } else if m.contains("gpt-4") { Some(tier("gpt-4o", 2.5, 1.25, 2.5, 10.0)) } else if m.starts_with("o1") || m.starts_with("o3") || m.starts_with("o4") {
        Some(tier("openai-reasoning", 1.1, 0.275, 1.1, 4.4))
    } else { None }
}

pub fn estimate_usage_cost(model: &str, input_tokens: u64, cache_read_tokens: u64, cache_write_tokens: u64, output_tokens: u64) -> (Option<f64>, Option<f64>) {
    let Some(t) = lookup_model_pricing(model) else { return (None, None); };
    let raw_cost = (input_tokens as f64 * t.input_per_1m
        + cache_read_tokens as f64 * t.cache_read_per_1m
        + cache_write_tokens as f64 * t.cache_write_per_1m
        + output_tokens as f64 * t.output_per_1m)
        / 1_000_000.0;
    let savings = if cache_read_tokens > 0 && t.input_per_1m > t.cache_read_per_1m {
        (cache_read_tokens as f64 * (t.input_per_1m - t.cache_read_per_1m)) / 1_000_000.0
    } else { 0.0 };
    (Some(round_usd(raw_cost)), Some(round_usd(savings)))
}

pub fn default_context_window(model: &str) -> u64 {
    let m = model.trim().to_ascii_lowercase();
    if m.contains("gemini")
        || m.contains("neon")
        || m.contains("carbon")
        || m.contains("argon")
        || m.contains("hydrogen")
        || matches!(m.as_str(), "pro" | "flash" | "flash_lite")
        || m.contains("gpt-4.1")
    { 1_000_000 } else if m.contains("codex") || m.contains("gpt-5") || m.contains("gpt-6") { 400_000 } else if m.contains("claude")
        || m.contains("opus")
        || m.contains("sonnet")
        || m.contains("haiku")
        || m.starts_with("o1")
        || m.starts_with("o3")
        || m.starts_with("o4")
    { 200_000 } else { 128_000 }
}

fn first_u64(obj: &Value, keys: &[&str]) -> u64 { keys.iter().find_map(|k| obj.get(*k).and_then(Value::as_u64)).unwrap_or(0) }

pub fn extract_usage_from_json(val: &Value) -> Option<LlmUsageStats> {
    if val.is_null() { return None; }
    let model = read_first_nonempty_json_str(val, &["model", "effective_model", "modelVersion"]).or_else(|| { val.get("response").and_then(|r| read_first_nonempty_json_str(r, &["model"])) });

    if let Some(meta) = val.get("usageMetadata").or_else(|| val.get("usage_metadata")) {
        let prompt = first_u64(meta, &["promptTokenCount"]);
        let cache_read = first_u64(meta, &["cachedContentTokenCount"]);
        let thoughts = first_u64(meta, &["thoughtsTokenCount"]);
        let candidates = first_u64(meta, &["candidatesTokenCount"]);
        let total = first_u64(meta, &["totalTokenCount"]);
        let output = if candidates > 0 {
            if total >= prompt + candidates + thoughts && thoughts > 0 { candidates.saturating_add(thoughts) } else { candidates }
        } else { total.saturating_sub(prompt) };
        if prompt > 0 || output > 0 || cache_read > 0 {
            return Some(LlmUsageStats {
                model, input_tokens: prompt.saturating_sub(cache_read), cache_read_tokens: cache_read, output_tokens: output, thinking_tokens: thoughts, context_used_tokens: Some(prompt.saturating_add(output)),
                ..Default::default()
            });
        }
    }

    let usage = val.get("response").and_then(|r| r.get("usage")).or_else(|| val.get("usage")).or_else(|| val.get("tokenUsage")).or_else(|| { val.get("conversation").and_then(|c| c.get("state")).and_then(|s| s.get("usage")) })?;
    if !usage.is_object() { return None; }

    let has_anthropic = [
        "cache_read_input_tokens", "cache_creation_input_tokens", "cacheReadTokens", "cacheWriteTokens", "cacheWriteInputTokens",
    ].iter().any(|k| usage.get(*k).is_some());

    if has_anthropic {
        let input_tokens = first_u64(usage, &["input_tokens", "inputTokens"]);
        let cache_read = first_u64(usage, &["cache_read_input_tokens", "cacheReadTokens"]);
        let cache_write = first_u64(usage, &["cache_creation_input_tokens", "cacheWriteTokens", "cacheWriteInputTokens"]);
        let output = first_u64(usage, &["output_tokens", "outputTokens"]);
        let thinking = first_u64(usage, &["thinking_output_tokens", "thinkingOutputTokens"]);
        let total_in = input_tokens.saturating_add(cache_read).saturating_add(cache_write);
        if total_in > 0 || output > 0 {
            return Some(LlmUsageStats {
                model, input_tokens, cache_read_tokens: cache_read, cache_write_tokens: cache_write, output_tokens: output, thinking_tokens: thinking, context_used_tokens: Some(total_in.saturating_add(output)),
                ..Default::default()
            });
        }
    }

    let total_input = first_u64(usage, &["input_tokens", "prompt_tokens", "inputTokens"]);
    let cache_read = usage.get("input_tokens_details").or_else(|| usage.get("prompt_tokens_details")).and_then(|d| d.get("cached_tokens")).and_then(Value::as_u64).unwrap_or_else(|| first_u64(usage, &["cached_input_tokens", "cachedInputTokens"]));
    let output = first_u64(usage, &["output_tokens", "completion_tokens", "outputTokens"]);
    let thinking = usage.get("output_tokens_details").or_else(|| usage.get("completion_tokens_details")).and_then(|d| d.get("reasoning_tokens")).and_then(Value::as_u64).unwrap_or_else(|| first_u64(usage, &["reasoning_output_tokens", "reasoningOutputTokens"]));

    if total_input == 0 && output == 0 && cache_read == 0 { return None; }

    let context_window = usage.get("model_context_window").or_else(|| usage.get("context_window")).and_then(Value::as_u64);

    Some(LlmUsageStats {
        model, input_tokens: total_input.saturating_sub(cache_read), cache_read_tokens: cache_read, output_tokens: output, thinking_tokens: thinking, context_window, context_used_tokens: Some(total_input.saturating_add(output)),
        ..Default::default()
    })
}

#[derive(Default)]
struct DailyAcc { total_tokens: u64, uncached: u64, cache_read: u64, cache_write: u64, output: u64, cost_usd: f64, cache_savings_usd: f64, priced_calls: u64, call_count: u64 }

#[derive(Default)]
struct ModelAcc {
    provider: Option<AgentProvider>, total_tokens: u64, total_input: u64, uncached: u64, cache_read: u64, cache_write: u64, output: u64, thinking: u64, call_count: u64,
    cost_usd: f64, cache_savings_usd: f64, priced: bool, ttft_sum_ms: u64, ttft_count: u64, stream_ms: u64, stream_out: u64,
}

impl ModelAcc {
    fn add(&mut self, r: &LlmUsageRecord, rec_in: u64, rec_tot: u64, rec_cost: Option<f64>, rec_savings: Option<f64>, eff_st_ms: Option<u64>) {
        if self.provider.is_none() { self.provider = Some(r.provider); }
        self.total_tokens = self.total_tokens.saturating_add(rec_tot);
        self.total_input = self.total_input.saturating_add(rec_in);
        self.uncached = self.uncached.saturating_add(r.input_tokens);
        self.cache_read = self.cache_read.saturating_add(r.cache_read_tokens);
        self.cache_write = self.cache_write.saturating_add(r.cache_write_tokens);
        self.output = self.output.saturating_add(r.output_tokens);
        self.thinking = self.thinking.saturating_add(r.thinking_tokens);
        self.call_count += 1;
        if let Some(c) = rec_cost { self.cost_usd += c; self.priced = true; }
        if let Some(s) = rec_savings { self.cache_savings_usd += s; }
        if let Some(ttft) = r.ttft_ms { self.ttft_sum_ms = self.ttft_sum_ms.saturating_add(ttft); self.ttft_count += 1; }
        if let Some(st_ms) = eff_st_ms
            && st_ms > 0
            && r.output_tokens > 0
        { self.stream_ms = self.stream_ms.saturating_add(st_ms); self.stream_out = self.stream_out.saturating_add(r.output_tokens); }
    }

    fn into_summary(self, model: String, grand_total_tokens: u64, fallback_provider: AgentProvider, include_timing: bool) -> ModelUsageSummary {
        ModelUsageSummary {
            model, provider: self.provider.unwrap_or(fallback_provider), total_tokens: self.total_tokens, total_input_tokens: self.total_input,
            uncached_input_tokens: self.uncached, cache_read_tokens: self.cache_read, cache_write_tokens: self.cache_write, output_tokens: self.output,
            thinking_tokens: self.thinking, call_count: self.call_count, cache_hit_pct: pct_opt(self.cache_read, self.total_input),
            share_pct: if grand_total_tokens > 0 { round_pct(self.total_tokens as f64 / grand_total_tokens as f64 * 100.0) } else { 0.0 },
            cost_usd: self.priced.then(|| round_usd(self.cost_usd)), cache_savings_usd: self.priced.then(|| round_usd(self.cache_savings_usd)), priced: self.priced,
            avg_ttft_ms: (include_timing && self.ttft_count > 0).then(|| round_pct(self.ttft_sum_ms as f64 / self.ttft_count as f64)),
            avg_tps: (include_timing && self.stream_ms > 0 && self.stream_out > 0).then(|| round_pct(self.stream_out as f64 / (self.stream_ms as f64 / 1000.0))),
        }
    }
}

#[derive(Default)]
struct EntityAcc { total_tokens: u64, cache_read: u64, total_input: u64, call_count: u64, cost_usd: f64, priced: bool }

impl EntityAcc {
    fn add(&mut self, rec_tot: u64, rec_in: u64, cache_read: u64, cost: Option<f64>) {
        self.total_tokens = self.total_tokens.saturating_add(rec_tot);
        self.cache_read = self.cache_read.saturating_add(cache_read);
        self.total_input = self.total_input.saturating_add(rec_in);
        self.call_count += 1;
        if let Some(c) = cost { self.cost_usd += c; self.priced = true; }
    }
}

fn effective_streaming_ms(r: &LlmUsageRecord) -> Option<u64> {
    r.streaming_ms.filter(|ms| *ms > 0).or_else(|| (r.duration_ms > 0).then(|| r.duration_ms.saturating_sub(r.ttft_ms.unwrap_or(0)).max(1)))
}

fn record_cost_and_savings(r: &LlmUsageRecord) -> (Option<f64>, Option<f64>) {
    if r.cost_usd.is_some() && r.cache_savings_usd.is_some() { return (r.cost_usd, r.cache_savings_usd); }
    let (est_cost, est_sav) = estimate_usage_cost(&r.model, r.input_tokens, r.cache_read_tokens, r.cache_write_tokens, r.output_tokens);
    (r.cost_usd.or(est_cost), r.cache_savings_usd.or(est_sav))
}

pub fn build_dashboard_snapshot(
    workspace_id: &str, records: &[LlmUsageRecord], tasks: &[TaskNode], runs: &[WorkflowRun], docs: &[MasterContextDoc], audit_events: &[AuditEvent], options: &DashboardQueryOptions,
) -> DashboardSnapshot {
    let now = options.now.unwrap_or_else(Utc::now);
    let today = now.date_naive();
    let today_key = today.format("%Y-%m-%d").to_string();

    let range = match options.range.trim() { r @ ("today" | "7d" | "30d" | "all") => r.to_string(), _ => "30d".to_string() };
    let parsed_date_filter = options.date_filter.as_deref().map(str::trim).and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok().map(|d| (s.to_string(), d)));
    let date_filter = parsed_date_filter.as_ref().map(|(s, _)| s.clone());
    let date_filter_naive = parsed_date_filter.as_ref().map(|(_, d)| *d);

    let earliest_date = records.iter().map(|r| r.created_at.date_naive()).min();
    let start_date_naive = match range.as_str() { "today" => Some(today), "7d" => Some(today - ChronoDuration::days(6)), "30d" => Some(today - ChronoDuration::days(29)), _ => earliest_date };
    let effective_start = date_filter.clone().or_else(|| start_date_naive.map(|d| d.format("%Y-%m-%d").to_string())).unwrap_or_else(|| today_key.clone());
    let effective_end = date_filter.clone().unwrap_or_else(|| today_key.clone());

    let in_date_window = |d: NaiveDate| -> bool {
        if let Some(df) = date_filter_naive { return d == df; }
        start_date_naive.is_none_or(|sd| d >= sd) && d <= today
    };

    // 1. 84-day Activity Heatmap.
    let heatmap_start = today - ChronoDuration::days(83);
    let mut heatmap_buckets: BTreeMap<NaiveDate, (u64, u64, u64, u64)> = (0..84).map(|i| (heatmap_start + ChronoDuration::days(i), (0, 0, 0, 0))).collect();
    let mut scoped_records: Vec<&LlmUsageRecord> = Vec::new();
    for r in records {
        if options.provider_filter.is_some_and(|p| r.provider != p)
            || options.run_id_filter.as_deref().is_some_and(|rid| r.run_id.as_deref() != Some(rid))
        { continue; }
        let d = r.created_at.date_naive();
        if let Some(entry) = heatmap_buckets.get_mut(&d) {
            entry.0 += 1;
            entry.1 = entry.1.saturating_add(r.total_tokens());
            entry.2 = entry.2.saturating_add(r.cache_read_tokens);
            entry.3 = entry.3.saturating_add(r.total_input_tokens());
        }
        if in_date_window(d) { scoped_records.push(r); }
    }
    let max_hm_calls = heatmap_buckets.values().map(|v| v.0).max().unwrap_or(0);
    let max_hm_tokens = heatmap_buckets.values().map(|v| v.1).max().unwrap_or(0);
    let activity_heatmap: Vec<HeatmapCell> = heatmap_buckets.into_iter().map(|(d, (calls, tok, cr, tin))| HeatmapCell {
            date: d.format("%Y-%m-%d").to_string(), day_of_week: d.weekday().num_days_from_sunday(), calls, total_tokens: tok, cache_hit_pct: pct_opt(cr, tin),
            level_calls: compute_heat_level(calls, max_hm_calls), level_tokens: compute_heat_level(tok, max_hm_tokens),
        }).collect();

    scoped_records.sort_by_key(|a| std::cmp::Reverse(a.created_at));

    // 2. Single-pass accumulation across KPIs, Daily, Model, Provider, Task, and Sessions.
    let (mut total_tokens, mut total_input_tokens, mut uncached_input_tokens) = (0u64, 0u64, 0u64);
    let (mut cache_read_tokens, mut cache_write_tokens, mut output_tokens, mut thinking_tokens) =
        (0u64, 0u64, 0u64, 0u64);
    let (mut cache_hit_calls, mut evaluated_cache_calls, mut priced_calls) = (0u64, 0u64, 0u64);
    let (mut total_cost_sum, mut cache_savings_sum) = (0.0f64, 0.0f64);
    let (mut total_tool_calls, mut tool_exec_ms, mut active_duration_ms) = (0u64, 0u64, 0u64);
    let (mut ttft_sum_ms, mut ttft_count, mut streaming_ms_sum, mut streaming_output_sum) =
        (0u64, 0u64, 0u64, 0u64);

    type SessionRecordEntry<'a> = (&'a LlmUsageRecord, Option<f64>, Option<f64>);

    let mut daily_acc: HashMap<NaiveDate, DailyAcc> = HashMap::new();
    let mut model_acc: HashMap<String, ModelAcc> = HashMap::new();
    let mut provider_acc: HashMap<AgentProvider, EntityAcc> = HashMap::new();
    let mut task_acc: HashMap<String, EntityAcc> = HashMap::new();
    let mut session_groups: HashMap<String, Vec<SessionRecordEntry<'_>>> = HashMap::new();

    for &r in &scoped_records {
        let rec_in = r.total_input_tokens();
        let rec_tot = r.total_tokens();
        let (rec_cost, rec_savings) = record_cost_and_savings(r);
        let eff_st_ms = effective_streaming_ms(r);

        total_tokens = total_tokens.saturating_add(rec_tot);
        total_input_tokens = total_input_tokens.saturating_add(rec_in);
        uncached_input_tokens = uncached_input_tokens.saturating_add(r.input_tokens);
        cache_read_tokens = cache_read_tokens.saturating_add(r.cache_read_tokens);
        cache_write_tokens = cache_write_tokens.saturating_add(r.cache_write_tokens);
        output_tokens = output_tokens.saturating_add(r.output_tokens);
        thinking_tokens = thinking_tokens.saturating_add(r.thinking_tokens);

        if rec_in > 0 { evaluated_cache_calls += 1; if r.cache_read_tokens > 0 { cache_hit_calls += 1; } }
        if let Some(c) = rec_cost { total_cost_sum += c; priced_calls += 1; }
        if let Some(s) = rec_savings { cache_savings_sum += s; }
        total_tool_calls = total_tool_calls.saturating_add(r.tool_calls_count);
        tool_exec_ms = tool_exec_ms.saturating_add(r.tool_exec_ms);
        active_duration_ms = active_duration_ms.saturating_add(r.duration_ms);
        if let Some(ttft) = r.ttft_ms { ttft_sum_ms = ttft_sum_ms.saturating_add(ttft); ttft_count += 1; }
        if let Some(st_ms) = eff_st_ms
            && r.output_tokens > 0
        { streaming_ms_sum = streaming_ms_sum.saturating_add(st_ms); streaming_output_sum = streaming_output_sum.saturating_add(r.output_tokens); }

        let d = daily_acc.entry(r.created_at.date_naive()).or_default();
        d.total_tokens = d.total_tokens.saturating_add(rec_tot);
        d.uncached = d.uncached.saturating_add(r.input_tokens);
        d.cache_read = d.cache_read.saturating_add(r.cache_read_tokens);
        d.cache_write = d.cache_write.saturating_add(r.cache_write_tokens);
        d.output = d.output.saturating_add(r.output_tokens);
        d.call_count += 1;
        if let Some(c) = rec_cost { d.cost_usd += c; d.priced_calls += 1; }
        if let Some(s) = rec_savings { d.cache_savings_usd += s; }

        let mkey = if r.model.trim().is_empty() { "unknown".to_string() } else { r.model.trim().to_string() };
        model_acc.entry(mkey).or_default().add(r, rec_in, rec_tot, rec_cost, rec_savings, eff_st_ms);
        provider_acc.entry(r.provider).or_default().add(rec_tot, rec_in, r.cache_read_tokens, rec_cost);
        if let Some(ref tid) = r.task_id { task_acc.entry(tid.clone()).or_default().add(rec_tot, rec_in, r.cache_read_tokens, rec_cost); }

        let session_key = if let Some(ref tid) = r.task_id {
            format!("task:{tid}")
        } else if let Some(ref rid) = r.run_id {
            format!("run:{rid}")
        } else { format!("call:{}", r.id) };
        session_groups.entry(session_key).or_default().push((r, rec_cost, rec_savings));
    }

    // 3. Daily series.
    let chart_end = date_filter_naive.unwrap_or(today);
    let chart_days_count: i64 = if date_filter_naive.is_some() {
        if range == "today" { 1 } else { 7 }
    } else { match range.as_str() { "today" => 1, "7d" => 7, "30d" => 30, _ => earliest_date.filter(|ed| *ed <= today).map(|ed| ((today - ed).num_days() + 1).clamp(7, 60)).unwrap_or(30) } };
    let daily_series: Vec<DailyUsagePoint> = (0..chart_days_count).rev().map(|i| {
            let day = chart_end - ChronoDuration::days(i);
            let date = day.format("%Y-%m-%d").to_string();
            if let Some(acc) = daily_acc.get(&day) {
                DailyUsagePoint {
                    date, total_tokens: acc.total_tokens, uncached_input_tokens: acc.uncached, cache_read_tokens: acc.cache_read, cache_write_tokens: acc.cache_write,
                    output_tokens: acc.output, cache_hit_pct: pct_opt(acc.cache_read, acc.uncached + acc.cache_read + acc.cache_write), cost_usd: round_usd(acc.cost_usd),
                    cache_savings_usd: round_usd(acc.cache_savings_usd), priced_calls: acc.priced_calls, call_count: acc.call_count,
                }
            } else { DailyUsagePoint { date, total_tokens: 0, uncached_input_tokens: 0, cache_read_tokens: 0, cache_write_tokens: 0, output_tokens: 0, cache_hit_pct: None, cost_usd: 0.0, cache_savings_usd: 0.0, priced_calls: 0, call_count: 0, } }
        }).collect();

    // 4. Model Usage, Breakdown, Timing, Provider Usage.
    let mut model_usage: Vec<ModelUsageSummary> = model_acc.into_iter().map(|(m, acc)| acc.into_summary(m, total_tokens, AgentProvider::Custom, true)).collect();
    model_usage.sort_by(|a, b| { b.total_tokens.cmp(&a.total_tokens).then_with(|| b.call_count.cmp(&a.call_count)) });

    let response_tokens = output_tokens.saturating_sub(thinking_tokens);
    let token_breakdown = [
        ("cache_read", "KV-Cache 命中读", "#10b981", cache_read_tokens), ("uncached_input", "未缓存新输入", "#3b82f6", uncached_input_tokens),
        ("cache_write", "KV-Cache 写入", "#a855f7", cache_write_tokens), ("thinking", "模型思考输出", "#ec4899", thinking_tokens), ("response", "模型回复输出", "#f59e0b", response_tokens),
    ].into_iter().map(|(k, l, c, tok)| TokenBreakdownItem { key: k.to_string(), label: l.to_string(), color: c.to_string(), tokens: tok, pct: if total_tokens > 0 { round_pct(tok as f64 / total_tokens as f64 * 100.0) } else { 0.0 } }).collect();

    let total_active_sec = round_sec(active_duration_ms as f64 / 1000.0);
    let bounded_wait = round_sec(ttft_sum_ms as f64 / 1000.0).min(total_active_sec);
    let bounded_stream = round_sec(streaming_ms_sum as f64 / 1000.0).min((total_active_sec - bounded_wait).max(0.0));
    let bounded_tool = round_sec(tool_exec_ms as f64 / 1000.0).min((total_active_sec - bounded_wait - bounded_stream).max(0.0));
    let other_sec = round_sec((total_active_sec - bounded_wait - bounded_stream - bounded_tool).max(0.0));

    let timing_items = [
        ("wait_ttft", "首字等待 (TTFT)", "#3b82f6", bounded_wait, ttft_count), ("streaming", "模型生成流式", "#a855f7", bounded_stream, scoped_records.len() as u64),
        ("tool_exec", "工具与命令执行", "#10b981", bounded_tool, total_tool_calls), ("other", "调度与上下文开销", "#64748b", other_sec, 0),
    ].into_iter().map(|(k, l, c, sec, count)| TimingBreakdownItem { key: k.to_string(), label: l.to_string(), color: c.to_string(), sec, pct: if total_active_sec > 0.0 { round_pct(sec / total_active_sec * 100.0) } else { 0.0 }, count }).collect();

    let avg_ttft_ms = (ttft_count > 0).then(|| round_pct(ttft_sum_ms as f64 / ttft_count as f64));
    let avg_output_tps = (streaming_ms_sum > 0 && streaming_output_sum > 0).then(|| round_pct(streaming_output_sum as f64 / (streaming_ms_sum as f64 / 1000.0)));
    let timing_breakdown = TimingBreakdown { total_sec: total_active_sec, avg_output_tps, avg_ttft_ms, items: timing_items };

    let mut provider_usage: Vec<ProviderUsageSummary> = provider_acc.into_iter().map(|(provider, acc)| ProviderUsageSummary {
            provider, total_tokens: acc.total_tokens, cache_read_tokens: acc.cache_read, total_input_tokens: acc.total_input,
            cache_hit_pct: pct_opt(acc.cache_read, acc.total_input), call_count: acc.call_count, cost_usd: acc.priced.then(|| round_usd(acc.cost_usd)), priced: acc.priced,
        }).collect();
    provider_usage.sort_by_key(|a| std::cmp::Reverse(a.total_tokens));

    // 5. Tool & Task Rankings.
    let mut tool_counts: HashMap<String, u64> = HashMap::new();
    let mut audit_tool_total: u64 = 0;
    for ev in audit_events {
        if options.run_id_filter.as_deref().is_some_and(|rid| ev.run_id.as_deref() != Some(rid))
            || !in_date_window(ev.created_at.date_naive())
        { continue; }
        let tool_label = if ev.event_type == "runtime.tool_call" {
            ev.payload.get("tool_name").and_then(Value::as_str).map(ToString::to_string)
        } else if matches!(
            ev.event_type.as_str(),
            "task.claimed"
                | "task.handoff"
                | "lease.acquired"
                | "context.patch_proposed"
                | "discussion.message_posted"
                | "approval.requested"
                | "worktree.created"
        ) { Some(ev.event_type.clone()) } else { None };
        if let Some(name) = tool_label { *tool_counts.entry(name).or_insert(0) += 1; audit_tool_total += 1; }
    }
    for r in &scoped_records {
        if let Some(names) = r.metadata.get("tool_names").and_then(Value::as_array) {
            for name in names.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                *tool_counts.entry(name.to_string()).or_insert(0) += 1;
            }
        }
    }
    let mut tool_calls_rank: Vec<RankedMetricItem> = tool_counts.into_iter().map(|(name, count)| RankedMetricItem { name, count, secondary_value: None, detail: None }).collect();
    tool_calls_rank.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
    tool_calls_rank.truncate(10);

    let task_map: HashMap<&str, &TaskNode> = tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let run_map: HashMap<&str, &WorkflowRun> = runs.iter().map(|r| (r.id.as_str(), r)).collect();
    let mut task_rank_list: Vec<TaskUsageSummary> = task_acc.into_iter().map(|(task_id, acc)| {
            let t = task_map.get(task_id.as_str()).copied();
            TaskUsageSummary {
                task_title: t.map(|n| n.title.clone()).unwrap_or_else(|| task_id.clone()), status: t.map(|n| n.status), task_id, total_tokens: acc.total_tokens,
                cache_hit_pct: pct_opt(acc.cache_read, acc.total_input), call_count: acc.call_count, cost_usd: acc.priced.then(|| round_usd(acc.cost_usd)), priced: acc.priced,
            }
        }).collect();
    task_rank_list.sort_by_key(|a| std::cmp::Reverse(a.total_tokens));
    let task_usage_rank = task_rank_list.iter().take(10).map(|item| RankedMetricItem { name: item.task_title.clone(), count: item.total_tokens, secondary_value: item.cache_hit_pct, detail: item.cost_usd.map(|c| format!("${c:.4}")) }).collect();

    // 6. Sessions browser.
    let mut sessions: Vec<TelemetrySessionSummary> = session_groups.into_iter().map(|(key, mut recs)| {
            recs.sort_by_key(|a| std::cmp::Reverse(a.0.created_at));
            let latest = recs[0].0;
            let (kind, run_id, task_id, title, status, steps_count) = if let Some(ref tid) = latest.task_id {
                let t_opt = task_map.get(tid.as_str()).copied();
                let distinct_runs: HashSet<&str> = recs.iter().filter_map(|(r, _, _)| r.run_id.as_deref().filter(|s| !s.is_empty())).collect();
                (
                    "task".to_string(), latest.run_id.clone(), Some(tid.clone()), t_opt.map(|t| t.title.clone()).unwrap_or_else(|| format!("Task {}", &tid[..tid.len().min(8)])),
                    t_opt.map(|t| t.status.as_str().to_string()).unwrap_or_else(|| "done".to_string()), (distinct_runs.len() as u64).max(1),
                )
            } else if let Some(ref rid) = latest.run_id {
                let run_opt = run_map.get(rid.as_str()).copied();
                let title = run_opt.and_then(|r| r.compiled_plan.entry_task_ids.first()).and_then(|tid| task_map.get(tid.as_str())).map(|t| format!("Run · {}", t.title)).unwrap_or_else(|| format!("Run {}", &rid[..rid.len().min(8)]));
                ("run".to_string(), Some(rid.clone()), None, title, run_opt.map(|r| r.status.as_str().to_string()).unwrap_or_else(|| "completed".to_string()), run_opt.map(|r| r.compiled_plan.included_task_ids.len() as u64).unwrap_or(recs.len() as u64))
            } else { ("call".to_string(), None, None, format!("{} ({})", latest.model, latest.phase), "done".to_string(), 1) };

            let (mut s_tot, mut s_in, mut s_uncached, mut s_cr, mut s_cw, mut s_out, mut s_think) =
                (0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
            let (mut s_cost, mut s_savings, mut s_priced) = (0.0f64, 0.0f64, false);
            let (mut s_dur_ms, mut s_ttft_sum, mut s_ttft_cnt, mut s_stream_ms, mut s_stream_out) =
                (0u64, 0u64, 0u64, 0u64, 0u64);
            let mut s_model_acc: HashMap<String, ModelAcc> = HashMap::new();
            let mut recent_calls = Vec::with_capacity(recs.len().min(25));

            for (idx, &(r, r_cost, r_sav)) in recs.iter().enumerate() {
                let r_in = r.total_input_tokens();
                let r_tot = r.total_tokens();
                let eff_st_ms = effective_streaming_ms(r);
                s_tot = s_tot.saturating_add(r_tot);
                s_in = s_in.saturating_add(r_in);
                s_uncached = s_uncached.saturating_add(r.input_tokens);
                s_cr = s_cr.saturating_add(r.cache_read_tokens);
                s_cw = s_cw.saturating_add(r.cache_write_tokens);
                s_out = s_out.saturating_add(r.output_tokens);
                s_think = s_think.saturating_add(r.thinking_tokens);
                s_dur_ms = s_dur_ms.saturating_add(r.duration_ms);
                if let Some(c) = r_cost { s_cost += c; s_priced = true; }
                if let Some(sv) = r_sav { s_savings += sv; }
                if let Some(ttft) = r.ttft_ms { s_ttft_sum += ttft; s_ttft_cnt += 1; }
                if let Some(st_ms) = eff_st_ms && r.output_tokens > 0 { s_stream_ms += st_ms; s_stream_out += r.output_tokens; }
                s_model_acc.entry(r.model.clone()).or_default().add(r, r_in, r_tot, r_cost, r_sav, eff_st_ms);
                if idx < 25 {
                    recent_calls.push(TelemetryRecentCall {
                        id: r.id.clone(), model: r.model.clone(), provider: r.provider, phase: r.phase.clone(), total_input_tokens: r_in,
                        uncached_input_tokens: r.input_tokens, cache_read_tokens: r.cache_read_tokens, cache_write_tokens: r.cache_write_tokens,
                        output_tokens: r.output_tokens, thinking_tokens: r.thinking_tokens, cache_hit_pct: r.cache_hit_pct(), ttft_ms: r.ttft_ms, duration_ms: r.duration_ms,
                        tps: eff_st_ms.and_then(|ms| { (ms > 0 && r.output_tokens > 0).then(|| round_pct(r.output_tokens as f64 / (ms as f64 / 1000.0))) }), cost_usd: r_cost.map(round_usd), estimated: r.estimated, created_at: r.created_at,
                    });
                }
            }

            let mut s_models: Vec<ModelUsageSummary> = s_model_acc.into_iter().map(|(m, acc)| acc.into_summary(m, s_tot, latest.provider, false)).collect();
            s_models.sort_by_key(|a| std::cmp::Reverse(a.total_tokens));

            let ctx_win = latest.context_window.or_else(|| Some(default_context_window(&latest.model)));
            let ctx_used = latest.context_used_tokens.or_else(|| Some(latest.total_tokens()));
            let ctx_pct = match (ctx_used, ctx_win) { (Some(u), Some(w)) if w > 0 => Some(round_pct((u as f64 / w as f64 * 100.0).min(100.0))), _ => None };

            TelemetrySessionSummary {
                id: key, kind, title, run_id, task_id, provider: latest.provider, model: latest.model.clone(), status, calls: recs.len() as u64, steps_count,
                total_tokens: s_tot, total_input_tokens: s_in, uncached_input_tokens: s_uncached, cache_read_tokens: s_cr, cache_write_tokens: s_cw, output_tokens: s_out,
                thinking_tokens: s_think, cache_hit_pct: pct_opt(s_cr, s_in), latest_cache_hit_pct: latest.cache_hit_pct(), context_window: ctx_win,
                context_used_tokens: ctx_used, context_pct: ctx_pct, cost_usd: s_priced.then(|| round_usd(s_cost)), cache_savings_usd: s_priced.then(|| round_usd(s_savings)),
                priced: s_priced, duration_sec: round_sec(s_dur_ms as f64 / 1000.0), avg_ttft_ms: (s_ttft_cnt > 0).then(|| round_pct(s_ttft_sum as f64 / s_ttft_cnt as f64)),
                avg_tps: (s_stream_ms > 0 && s_stream_out > 0).then(|| round_pct(s_stream_out as f64 / (s_stream_ms as f64 / 1000.0))), last_activity_at: latest.created_at,
                date_key: latest.created_at.format("%Y-%m-%d").to_string(), models: s_models, recent_calls,
            }
        }).collect();
    sessions.sort_by_key(|a| std::cmp::Reverse(a.last_activity_at));

    let (mut master_context_tokens, mut pinned_docs_tokens) = (0u64, 0u64);
    for d in docs {
        let dt = (estimate_tokens(&d.title) + estimate_tokens(&d.content)) as u64;
        master_context_tokens = master_context_tokens.saturating_add(dt);
        if d.pinned { pinned_docs_tokens = pinned_docs_tokens.saturating_add(dt); }
    }

    let kpis = DashboardKpis {
        total_calls: scoped_records.len() as u64, total_runs: runs.len() as u64, active_runs: runs.iter().filter(|r| matches!(r.status, RunStatus::Running | RunStatus::WaitingApproval)).count() as u64, total_tasks: tasks.len() as u64,
        completed_tasks: tasks.iter().filter(|t| t.status == TaskStatus::Done).count() as u64, total_tokens, total_input_tokens, uncached_input_tokens, cache_read_tokens,
        cache_write_tokens, output_tokens, thinking_tokens, response_tokens, cache_hit_pct: pct_opt(cache_read_tokens, total_input_tokens), cache_hit_calls, evaluated_cache_calls, total_cost_usd: (priced_calls > 0).then(|| round_usd(total_cost_sum)),
        cache_savings_usd: (priced_calls > 0).then(|| round_usd(cache_savings_sum)), priced_calls, total_tool_calls: total_tool_calls.max(audit_tool_total),
        tool_exec_sec: round_sec(tool_exec_ms as f64 / 1000.0), active_duration_sec: total_active_sec, avg_ttft_ms, avg_output_tps, master_context_tokens, master_context_docs_count: docs.len() as u64, pinned_docs_tokens,
    };

    DashboardSnapshot {
        workspace_id: workspace_id.to_string(), generated_at: now, date_range: DashboardDateRange { range, start_date: effective_start, end_date: effective_end, date_filter },
        kpis, daily_series, activity_heatmap, model_usage, token_breakdown, timing_breakdown, provider_usage, tool_calls_rank, task_usage_rank, sessions, context_diagnostics: Some(analyze_context_cache_diagnostics_refs(&scoped_records, docs)),
    }
}

pub fn analyze_context_cache_diagnostics(records: &[LlmUsageRecord], docs: &[MasterContextDoc]) -> ContextCacheDiagnostics {
    let refs: Vec<&LlmUsageRecord> = records.iter().collect();
    analyze_context_cache_diagnostics_refs(&refs, docs)
}

fn parse_explicit_drop_reason(meta: &Value) -> Option<CacheDropReason> {
    match meta.get("cache_drop_reason").and_then(Value::as_str).map(str::trim) {
        Some("model_switch") => Some(CacheDropReason::ModelSwitch), Some("idle_ttl_gap") => Some(CacheDropReason::IdleTtlGap), Some("prefix_invalidation") => Some(CacheDropReason::PrefixInvalidation), _ => None,
    }
}

fn add_hotspot(acc: &mut HashMap<(String, String), (u64, u64)>, kind: &str, pattern: String, impact: u64) {
    let entry = acc.entry((kind.to_string(), pattern)).or_insert((0, 0));
    entry.0 += 1;
    entry.1 = entry.1.saturating_add(impact);
}

fn analyze_context_cache_diagnostics_refs(records: &[&LlmUsageRecord], docs: &[MasterContextDoc]) -> ContextCacheDiagnostics {
    let mut sessions: BTreeMap<String, Vec<&LlmUsageRecord>> = BTreeMap::new();
    for r in records {
        let key = read_first_nonempty_json_str(&r.metadata, &["conversation_id"]).map(|cid| format!("conv:{cid}")).or_else(|| r.task_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(|tid| format!("task:{tid}"))).or_else(|| r.run_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(|rid| format!("run:{rid}"))).unwrap_or_else(|| format!("call:{}", r.id));
        sessions.entry(key).or_default().push(*r);
    }

    let analyzed_sessions = sessions.len() as u64;
    let (mut total_input_tokens, mut total_uncached_input_tokens) = (0u64, 0u64);
    let (mut cold_start_uncached_tokens, mut mid_session_drop_uncached_tokens, mut steady_delta_uncached_tokens) =
        (0u64, 0u64, 0u64);
    let mut drops = CacheDropBreakdown::default();
    let (mut peak_context_tokens, mut peak_context_session_id) = (0u64, None);
    let (mut single_turn_spike_count, mut max_single_turn_delta, mut analyzed_turns) = (0u64, 0u64, 0u64);
    let mut pattern_acc: HashMap<(String, String), (u64, u64)> = HashMap::new();

    for (session_id, mut turns) in sessions {
        turns.sort_by(|a, b| {
            match (
                a.metadata.get("step_index").and_then(Value::as_u64), b.metadata.get("step_index").and_then(Value::as_u64),
            ) {
                (Some(ia), Some(ib)) => ia.cmp(&ib).then_with(|| a.created_at.cmp(&b.created_at)), _ => a.created_at.cmp(&b.created_at),
            }.then_with(|| a.id.cmp(&b.id))
        });

        for (idx, turn) in turns.iter().enumerate() {
            analyzed_turns += 1;
            let turn_in = turn.total_input_tokens();
            let turn_uncached = turn.input_tokens;
            total_input_tokens = total_input_tokens.saturating_add(turn_in);
            total_uncached_input_tokens = total_uncached_input_tokens.saturating_add(turn_uncached);

            let ctx_len = turn.context_used_tokens.unwrap_or_else(|| turn.total_tokens()).max(turn_in);
            if ctx_len > peak_context_tokens { peak_context_tokens = ctx_len; peak_context_session_id = Some(session_id.clone()); }

            if idx == 0 { cold_start_uncached_tokens = cold_start_uncached_tokens.saturating_add(turn_uncached); continue; }

            let prev = turns[idx - 1];
            let prev_in = prev.total_input_tokens();
            let delta_in = turn_in.saturating_sub(prev_in);
            max_single_turn_delta = max_single_turn_delta.max(delta_in);

            if delta_in > CONTEXT_SPIKE_DELTA_THRESHOLD {
                single_turn_spike_count += 1;
                let mut tagged_tool = false;
                if let Some(names) = turn.metadata.get("tool_names").and_then(Value::as_array) {
                    let mut seen = HashSet::new();
                    for clean in names.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                        if seen.insert(clean) {
                            tagged_tool = true;
                            add_hotspot(&mut pattern_acc, "context_spike_tool", clean.to_string(), delta_in);
                        }
                    }
                }
                if !tagged_tool {
                    let phase = if turn.phase.trim().is_empty() { "unknown" } else { turn.phase.trim() };
                    add_hotspot(&mut pattern_acc, "context_spike_phase", phase.to_string(), delta_in);
                }
            }

            let recomputed_prefix = turn_uncached.saturating_sub(delta_in);
            let explicit_reason = parse_explicit_drop_reason(&turn.metadata);
            let is_drop = (explicit_reason.is_some() && recomputed_prefix > 0)
                || (prev_in > 0 && recomputed_prefix >= 500 && (turn.cache_read_tokens == 0 || recomputed_prefix.saturating_mul(5) >= prev_in));

            if is_drop {
                let wasted = recomputed_prefix.min(turn_uncached);
                mid_session_drop_uncached_tokens = mid_session_drop_uncached_tokens.saturating_add(wasted);
                steady_delta_uncached_tokens = steady_delta_uncached_tokens.saturating_add(turn_uncached.saturating_sub(wasted));

                let (prev_model, curr_model) = (prev.model.trim(), turn.model.trim());
                let model_switched = turn.metadata.get("model_switched").and_then(Value::as_bool).unwrap_or(false)
                    || (!prev_model.is_empty() && !curr_model.is_empty() && !prev_model.eq_ignore_ascii_case(curr_model));
                let gap_sec = turn.metadata.get("prev_turn_gap_sec").and_then(Value::as_i64).unwrap_or_else(|| (turn.created_at - prev.created_at).num_seconds().max(0));

                let reason = if explicit_reason == Some(CacheDropReason::ModelSwitch) || model_switched {
                    CacheDropReason::ModelSwitch
                } else if explicit_reason == Some(CacheDropReason::IdleTtlGap) || gap_sec > CACHE_IDLE_TTL_GAP_SECONDS {
                    CacheDropReason::IdleTtlGap
                } else { CacheDropReason::PrefixInvalidation };

                drops.total_drops += 1;
                drops.total_wasted_tokens = drops.total_wasted_tokens.saturating_add(wasted);
                match reason {
                    CacheDropReason::ModelSwitch => {
                        drops.model_switch_drops += 1;
                        drops.model_switch_wasted_tokens = drops.model_switch_wasted_tokens.saturating_add(wasted);
                        let tr = format!("{} -> {}", if prev_model.is_empty() { "unknown" } else { prev_model }, if curr_model.is_empty() { "unknown" } else { curr_model });
                        add_hotspot(&mut pattern_acc, "model_switch", tr, wasted);
                    }
                    CacheDropReason::IdleTtlGap => {
                        drops.idle_ttl_gap_drops += 1;
                        drops.idle_ttl_gap_wasted_tokens = drops.idle_ttl_gap_wasted_tokens.saturating_add(wasted);
                        add_hotspot(&mut pattern_acc, "idle_ttl_gap", format!("gap>{CACHE_IDLE_TTL_GAP_SECONDS}s"), wasted);
                    }
                    CacheDropReason::PrefixInvalidation => {
                        drops.prefix_invalidation_drops += 1;
                        drops.prefix_invalidation_wasted_tokens = drops.prefix_invalidation_wasted_tokens.saturating_add(wasted);
                        let label = if curr_model.is_empty() { "same-model prefix change".to_string() } else { format!("{curr_model} prefix change") };
                        add_hotspot(&mut pattern_acc, "prefix_invalidation", label, wasted);
                    }
                }
            } else { steady_delta_uncached_tokens = steady_delta_uncached_tokens.saturating_add(turn_uncached); }
        }
    }

    let mut repeated_patterns: Vec<ContextPatternHotspot> = pattern_acc.into_iter().map(|((kind, pattern), (occurrences, tokens_impact))| ContextPatternHotspot { kind, pattern, occurrences, tokens_impact }).collect();
    repeated_patterns.sort_by(|a, b| { b.tokens_impact.cmp(&a.tokens_impact).then_with(|| b.occurrences.cmp(&a.occurrences)).then_with(|| a.pattern.cmp(&b.pattern)) });
    repeated_patterns.truncate(8);

    let mut recommendations = Vec::new();
    let mut push_rec = |code: &str, severity: &str, title: &str, detail: String, recoverable: u64| {
        recommendations.push(ContextOptimizationRecommendation { code: code.to_string(), severity: severity.to_string(), title: title.to_string(), detail, estimated_recoverable_tokens: recoverable });
    };

    if docs.is_empty() {
        push_rec(
            "EMPTY_MASTER_CONTEXT", "high", "Pin a compact Workspace Architecture & Hot-File Map",
            "Workspace has 0 Master Context docs; sessions repeatedly cold-scan large source files and MCP schemas. Pin a compact architecture & hot-file index doc (800-1,200 tokens).".into(), cold_start_uncached_tokens / 3,
        );
    }
    if drops.model_switch_drops > 0 {
        push_rec(
            "DYNAMIC_MODEL_SWITCH_DROPS", "high", "Lock sessions to a cache-stable single model",
            format!("{} mid-session KV-cache drops ({} wasted uncached tokens) were caused by dynamic model switches. Enable cache-stable single-model locking (e.g., gemini-4-neon-high) instead of dynamic orchestrator routing.", drops.model_switch_drops, drops.model_switch_wasted_tokens),
            drops.model_switch_wasted_tokens,
        );
    }
    if drops.prefix_invalidation_drops > 0 {
        push_rec(
            "PREFIX_INVALIDATION_DROPS", "high", "Strictly separate static prefix from volatile runtime deltas",
            format!("{} same-model mid-session KV-cache invalidations ({} wasted uncached tokens) occurred within the TTL window. Keep volatile sibling status, handoffs, leases, and channel messages out of the static system prefix.", drops.prefix_invalidation_drops, drops.prefix_invalidation_wasted_tokens),
            drops.prefix_invalidation_wasted_tokens,
        );
    }
    if drops.idle_ttl_gap_drops > 0 {
        push_rec(
            "IDLE_TTL_CACHE_EXPIRY", "medium", "Extend prompt cache retention or reduce inter-turn idle gaps",
            format!("{} KV-cache drops ({} wasted uncached tokens) followed idle gaps >{}s. Configure extended prompt_cache_retention or batch sibling turns closer together.", drops.idle_ttl_gap_drops, drops.idle_ttl_gap_wasted_tokens, CACHE_IDLE_TTL_GAP_SECONDS),
            drops.idle_ttl_gap_wasted_tokens,
        );
    }
    if peak_context_tokens >= 120_000 {
        push_rec(
            "LONG_SESSION_COMPACTION", if peak_context_tokens >= 250_000 { "high" } else { "medium" }, "Enable bounded history compaction for long sessions",
            format!(
                "Peak session context reached {} tokens{}. Apply bounded sliding-window turn compaction and token-budgeted context slicing to prevent quadratic input growth.", peak_context_tokens,
                peak_context_session_id.as_deref().map(|s| format!(" ({s})")).unwrap_or_default()
            ),
            steady_delta_uncached_tokens / 4,
        );
    }
    if single_turn_spike_count > 0 {
        push_rec(
            "CONTEXT_SPIKE_BURSTS", if single_turn_spike_count >= 3 { "medium" } else { "info" }, "Curb single-turn context spikes from bulk file reads",
            format!("{single_turn_spike_count} turn(s) increased input context by >{CONTEXT_SPIKE_DELTA_THRESHOLD} tokens (max single-turn delta: {max_single_turn_delta} tokens). Use targeted line-range reads and Planner file-scope hints."),
            max_single_turn_delta.saturating_sub(CONTEXT_SPIKE_DELTA_THRESHOLD),
        );
    }

    ContextCacheDiagnostics {
        analyzed_sessions, analyzed_turns, total_input_tokens, total_uncached_input_tokens, cold_start_uncached_tokens, mid_session_drop_uncached_tokens,
        steady_delta_uncached_tokens, mid_session_drop_share_pct: pct_opt(mid_session_drop_uncached_tokens, total_uncached_input_tokens), cache_drops: drops,
        peak_context_tokens, peak_context_session_id, single_turn_spike_count, single_turn_spike_threshold: CONTEXT_SPIKE_DELTA_THRESHOLD, max_single_turn_delta, repeated_patterns, recommendations,
    }
}

fn pct_opt(num: u64, den: u64) -> Option<f64> { (den > 0).then(|| round_pct(num as f64 / den as f64 * 100.0)) }

fn compute_heat_level(val: u64, max_val: u64) -> u8 {
    if val == 0 || max_val == 0 { return 0; }
    let ratio = val as f64 / max_val as f64;
    if ratio >= 0.75 { 4 } else if ratio >= 0.45 { 3 } else if ratio >= 0.20 { 2 } else { 1 }
}

fn round_pct(v: f64) -> f64 { if !v.is_finite() { 0.0 } else { (v * 100.0).round() / 100.0 } }

fn round_sec(v: f64) -> f64 { round_pct(v) }

fn round_usd(v: f64) -> f64 { if !v.is_finite() { 0.0 } else { (v * 1_000_000.0).round() / 1_000_000.0 } }

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ApprovalPolicy, DiscoveryPolicy, IsolationMode, TaskAuthorType};
    use serde_json::json;

    #[test]
    fn pricing_and_kv_cache_savings_math() {
        let tier = lookup_model_pricing("gemini-4-neon").expect("gemini-4-neon tier");
        assert_eq!(tier.id, "gemini-4-neon");
        let (cost, savings) = estimate_usage_cost("gemini-4-neon", 200_000, 800_000, 0, 50_000);
        assert!((cost.unwrap() - 0.85).abs() < 1e-6);
        assert!((savings.unwrap() - 0.90).abs() < 1e-6);
        assert_eq!(default_context_window("gemini-4-neon"), 1_000_000);
        assert_eq!(default_context_window("gpt-6.2-sol"), 400_000);
        assert_eq!(default_context_window("claude-sonnet-4"), 200_000);
    }

    #[test]
    fn extracts_openai_gemini_anthropic_and_codex_usage_without_double_counting() {
        let openai = json!({ "response": { "model": "gpt-6.2-sol", "usage": { "input_tokens": 10_000, "input_tokens_details": { "cached_tokens": 7_500 }, "output_tokens": 1_200, "output_tokens_details": { "reasoning_tokens": 400 } } } });
        let u1 = extract_usage_from_json(&openai).expect("openai usage");
        assert_eq!((u1.input_tokens, u1.cache_read_tokens, u1.total_input_tokens(), u1.output_tokens, u1.thinking_tokens, u1.cache_hit_pct()), (2_500, 7_500, 10_000, 1_200, 400, Some(75.0)));

        let gemini = json!({ "modelVersion": "gemini-2.5-flash", "usageMetadata": { "promptTokenCount": 8_000, "cachedContentTokenCount": 6_000, "candidatesTokenCount": 900, "thoughtsTokenCount": 300, "totalTokenCount": 9_200 } });
        let u2 = extract_usage_from_json(&gemini).expect("gemini usage");
        assert_eq!((u2.input_tokens, u2.cache_read_tokens, u2.total_input_tokens(), u2.output_tokens, u2.thinking_tokens), (2_000, 6_000, 8_000, 1_200, 300));

        let claude = json!({ "model": "claude-sonnet-4", "usage": { "input_tokens": 1_500, "cache_read_input_tokens": 8_000, "cache_creation_input_tokens": 500, "output_tokens": 600 } });
        let u3 = extract_usage_from_json(&claude).expect("claude usage");
        assert_eq!((u3.input_tokens, u3.cache_read_tokens, u3.cache_write_tokens, u3.total_input_tokens(), u3.cache_hit_pct()), (1_500, 8_000, 500, 10_000, Some(80.0)));
    }

    #[test]
    fn builds_dashboard_snapshot_with_filters_heatmap_and_kv_cache_metrics() {
        let now = DateTime::parse_from_rfc3339("2026-11-30T12:00:00Z").unwrap().with_timezone(&Utc);
        let task = TaskNode {
            id: "task-1".into(), workspace_id: "ws-1".into(), title: "Optimize KV-cache dashboard".into(), description: "Desc".into(), status: TaskStatus::Done, priority: 10,
            isolation_mode: IsolationMode::GitWorktree, approval_policy: ApprovalPolicy::None, discovery_policy: DiscoveryPolicy::default(), write_scope: vec![], read_scope: vec![],
            context_doc_ids: vec![], assigned_agent_id: None, preferred_provider: Some(AgentProvider::Antigravity), created_by_type: TaskAuthorType::Human, created_by_id: "human_director".into(),
            parent_task_id: None, kanban_column: "done".into(), position_x: 0.0, position_y: 0.0, version: 1, metadata: json!({}), created_at: now, updated_at: now,
        };
        let docs = vec![MasterContextDoc {
            id: "doc-1".into(), workspace_id: "ws-1".into(), slug: "arch".into(), title: "Architecture".into(), content: "x".repeat(400), version: 1, pinned: true, tags: vec![], updated_by: "human".into(), created_at: now, updated_at: now,
        }];
        let make_rec = |id: &str, run_id: Option<&str>, provider, transport, model: &str, phase: &str, in_t, cr_t, think_t, cw, ttft, tc, te, dt| LlmUsageRecord {
            id: id.into(), workspace_id: "ws-1".into(), run_id: run_id.map(str::to_string), task_id: Some("task-1".into()), step_id: None, agent_id: Some("agent-1".into()),
            provider, transport, model: model.into(), phase: phase.into(), input_tokens: in_t, cache_read_tokens: cr_t, cache_write_tokens: 0, output_tokens: 1_000,
            thinking_tokens: think_t, context_window: Some(cw), context_used_tokens: Some(11_000), ttft_ms: Some(ttft), streaming_ms: Some(2_000), duration_ms: 3_000,
            tool_calls_count: tc, tool_exec_ms: te, cost_usd: None, cache_savings_usd: None, estimated: false, metadata: json!({}), created_at: dt,
        };
        let rec1 = make_rec("u1", Some("run-1"), AgentProvider::Antigravity, AgentTransport::AntigravityConversation, "gemini-4-neon", "executing", 2_000, 8_000, 300, 1_000_000, 450, 4, 400, now);
        let rec2 = make_rec("u2", None, AgentProvider::Codex, AgentTransport::CodexApi, "gpt-6.2-sol", "decomposing", 5_000, 5_000, 200, 400_000, 550, 1, 100, now - ChronoDuration::days(10));
        let audit = vec![AuditEvent {
            seq: 1, id: "a1".into(), workspace_id: "ws-1".into(), run_id: Some("run-1".into()), task_id: Some("task-1".into()), agent_id: Some("agent-1".into()),
            event_type: "runtime.tool_call".into(), actor: "agent:1".into(), payload: json!({ "tool_name": "read_file" }), created_at: now,
        }];

        let snap = build_dashboard_snapshot("ws-1", &[rec1.clone(), rec2.clone()], std::slice::from_ref(&task), &[], &docs, &audit, &DashboardQueryOptions { range: "30d".into(), now: Some(now), ..Default::default() });
        assert_eq!((snap.kpis.total_calls, snap.kpis.total_tokens, snap.kpis.cache_read_tokens, snap.kpis.total_input_tokens, snap.kpis.cache_hit_pct), (2, 22_000, 13_000, 20_000, Some(65.0)));
        assert_eq!((snap.activity_heatmap.len(), snap.daily_series.len(), snap.model_usage.len(), snap.provider_usage.len()), (84, 30, 2, 2));
        assert_eq!(snap.tool_calls_rank[0].name, "read_file");
        assert!(snap.kpis.pinned_docs_tokens >= 100);
        assert_eq!((snap.sessions.len(), snap.sessions[0].kind.as_str(), snap.sessions[0].calls), (1, "task", 2));

        let today_snap = build_dashboard_snapshot("ws-1", &[rec1, rec2], &[task], &[], &docs, &audit, &DashboardQueryOptions { range: "today".into(), now: Some(now), ..Default::default() });
        assert_eq!((today_snap.kpis.total_calls, today_snap.kpis.cache_hit_pct, today_snap.daily_series.len()), (1, Some(80.0), 1));
    }
}
