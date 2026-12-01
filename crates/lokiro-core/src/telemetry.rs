//! Token consumption, KV-cache telemetry, pricing estimation, and Dashboard aggregation.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Datelike, Duration as ChronoDuration, NaiveDate, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::context::estimate_tokens;
use crate::model::{
    AgentProvider, AgentTransport, AuditEvent, MasterContextDoc, RunStatus, TaskNode, TaskStatus,
    WorkflowRun,
};

/// Normalized per-call LLM token, KV-cache, context window, and timing telemetry.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct LlmUsageStats {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub thinking_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_used_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streaming_ms: Option<u64>,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub tool_calls_count: u64,
    #[serde(default)]
    pub tool_exec_ms: u64,
    #[serde(default)]
    pub estimated: bool,
}

impl LlmUsageStats {
    /// Total prompt input tokens (`uncached + cache_read + cache_write`).
    pub fn total_input_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens)
    }

    /// Total tokens consumed (`total_input + output`).
    pub fn total_tokens(&self) -> u64 {
        self.total_input_tokens().saturating_add(self.output_tokens)
    }

    /// Non-thinking visible response output tokens (`output - thinking`).
    pub fn response_tokens(&self) -> u64 {
        self.output_tokens.saturating_sub(self.thinking_tokens)
    }

    /// KV-cache read hit percentage across total input tokens (`0.0..=100.0`).
    pub fn cache_hit_pct(&self) -> Option<f64> {
        let total_in = self.total_input_tokens();
        if total_in == 0 {
            None
        } else {
            Some(round_pct(self.cache_read_tokens as f64 / total_in as f64 * 100.0))
        }
    }
}

/// Persisted telemetry record for a single runtime/LLM execution or MCP-reported usage event.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct LlmUsageRecord {
    pub id: String,
    pub workspace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub provider: AgentProvider,
    pub transport: AgentTransport,
    pub model: String,
    pub phase: String,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub thinking_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_used_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streaming_ms: Option<u64>,
    pub duration_ms: u64,
    pub tool_calls_count: u64,
    pub tool_exec_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_savings_usd: Option<f64>,
    pub estimated: bool,
    #[serde(default)]
    pub metadata: Value,
    pub created_at: DateTime<Utc>,
}

impl LlmUsageRecord {
    pub fn total_input_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens)
    }

    pub fn total_tokens(&self) -> u64 {
        self.total_input_tokens().saturating_add(self.output_tokens)
    }

    pub fn response_tokens(&self) -> u64 {
        self.output_tokens.saturating_sub(self.thinking_tokens)
    }

    pub fn cache_hit_pct(&self) -> Option<f64> {
        let total_in = self.total_input_tokens();
        if total_in == 0 {
            None
        } else {
            Some(round_pct(self.cache_read_tokens as f64 / total_in as f64 * 100.0))
        }
    }
}

/// Date range metadata applied when computing a [`DashboardSnapshot`].
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct DashboardDateRange {
    pub range: String,
    pub start_date: String,
    pub end_date: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date_filter: Option<String>,
}

/// Top-row KPI summary metrics for the Lokiro observability Dashboard.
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_hit_pct: Option<f64>,
    pub cache_hit_calls: u64,
    pub evaluated_cache_calls: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_savings_usd: Option<f64>,
    pub priced_calls: u64,
    pub total_tool_calls: u64,
    pub tool_exec_sec: f64,
    pub active_duration_sec: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_ttft_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_output_tps: Option<f64>,
    pub master_context_tokens: u64,
    pub master_context_docs_count: u64,
    pub pinned_docs_tokens: u64,
}

/// One day in the dual-axis token & cost trend chart.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct DailyUsagePoint {
    pub date: String,
    pub total_tokens: u64,
    pub uncached_input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_hit_pct: Option<f64>,
    pub cost_usd: f64,
    pub cache_savings_usd: f64,
    pub priced_calls: u64,
    pub call_count: u64,
}

/// One day cell inside the 12-week (84-day) activity heatmap.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct HeatmapCell {
    pub date: String,
    pub day_of_week: u32,
    pub calls: u64,
    pub total_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_hit_pct: Option<f64>,
    pub level_calls: u8,
    pub level_tokens: u8,
}

/// Per-model aggregated token, KV-cache, cost, and speed breakdown.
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_hit_pct: Option<f64>,
    pub share_pct: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_savings_usd: Option<f64>,
    pub priced: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_ttft_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_tps: Option<f64>,
}

/// One slice of the token/KV-cache breakdown donut chart.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct TokenBreakdownItem {
    pub key: String,
    pub label: String,
    pub color: String,
    pub tokens: u64,
    pub pct: f64,
}

/// One slice of the active execution timing donut chart.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct TimingBreakdownItem {
    pub key: String,
    pub label: String,
    pub color: String,
    pub sec: f64,
    pub pct: f64,
    pub count: u64,
}

/// Timing breakdown summary with output speed and TTFT averages.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct TimingBreakdown {
    pub total_sec: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_output_tps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_ttft_ms: Option<f64>,
    pub items: Vec<TimingBreakdownItem>,
}

/// Generic ranked item used in tool call and insight bar lists.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct RankedMetricItem {
    pub name: String,
    pub count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary_value: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Per-provider token & KV-cache aggregation.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct ProviderUsageSummary {
    pub provider: AgentProvider,
    pub total_tokens: u64,
    pub cache_read_tokens: u64,
    pub total_input_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_hit_pct: Option<f64>,
    pub call_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    pub priced: bool,
}

/// Per-task ranked consumption summary.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct TaskUsageSummary {
    pub task_id: String,
    pub task_title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<TaskStatus>,
    pub total_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_hit_pct: Option<f64>,
    pub call_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    pub priced: bool,
}

/// One recent LLM/runtime call shown inside a session's drill-down detail modal.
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_hit_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<u64>,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    pub estimated: bool,
    pub created_at: DateTime<Utc>,
}

/// Grouped execution session (by workflow run or standalone task) for the sessions browser.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct TelemetrySessionSummary {
    pub id: String,
    pub kind: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_hit_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_cache_hit_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_used_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_savings_usd: Option<f64>,
    pub priced: bool,
    pub duration_sec: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_ttft_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_tps: Option<f64>,
    pub last_activity_at: DateTime<Utc>,
    pub date_key: String,
    #[serde(default)]
    pub models: Vec<ModelUsageSummary>,
    #[serde(default)]
    pub recent_calls: Vec<TelemetryRecentCall>,
}

/// Single-turn input growth threshold (in tokens) counted as a context spike burst.
pub const CONTEXT_SPIKE_DELTA_THRESHOLD: u64 = 12_000;

/// Inter-turn idle gap threshold (in seconds) above which a mid-session KV-cache drop
/// is classified as an `idle_ttl_gap` expiration.
pub const CACHE_IDLE_TTL_GAP_SECONDS: i64 = 240;

/// Root-cause classification for a mid-session KV-cache invalidation drop.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum CacheDropReason {
    ModelSwitch,
    IdleTtlGap,
    PrefixInvalidation,
}

impl CacheDropReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ModelSwitch => "model_switch",
            Self::IdleTtlGap => "idle_ttl_gap",
            Self::PrefixInvalidation => "prefix_invalidation",
        }
    }
}

/// Counts and wasted uncached tokens across the three mid-session KV-cache drop root causes.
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

/// Repeated high-cost context or KV-cache anti-pattern observed across historical turns.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ContextPatternHotspot {
    pub kind: String,
    pub pattern: String,
    pub occurrences: u64,
    pub tokens_impact: u64,
}

/// Structured, actionable context / KV-cache optimization recommendation.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ContextOptimizationRecommendation {
    pub code: String,
    pub severity: String,
    pub title: String,
    pub detail: String,
    pub estimated_recoverable_tokens: u64,
}

/// Aggregated historical context growth & KV-cache invalidation diagnostics.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct ContextCacheDiagnostics {
    pub analyzed_sessions: u64,
    pub analyzed_turns: u64,
    pub total_input_tokens: u64,
    pub total_uncached_input_tokens: u64,
    pub cold_start_uncached_tokens: u64,
    pub mid_session_drop_uncached_tokens: u64,
    pub steady_delta_uncached_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mid_session_drop_share_pct: Option<f64>,
    pub cache_drops: CacheDropBreakdown,
    pub peak_context_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_context_session_id: Option<String>,
    pub single_turn_spike_count: u64,
    pub single_turn_spike_threshold: u64,
    pub max_single_turn_delta: u64,
    #[serde(default)]
    pub repeated_patterns: Vec<ContextPatternHotspot>,
    #[serde(default)]
    pub recommendations: Vec<ContextOptimizationRecommendation>,
}

/// Complete aggregated telemetry snapshot returned by `GET /api/v1/workspaces/{id}/dashboard`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq)]
pub struct DashboardSnapshot {
    pub workspace_id: String,
    pub generated_at: DateTime<Utc>,
    pub date_range: DashboardDateRange,
    pub kpis: DashboardKpis,
    #[serde(default)]
    pub daily_series: Vec<DailyUsagePoint>,
    #[serde(default)]
    pub activity_heatmap: Vec<HeatmapCell>,
    #[serde(default)]
    pub model_usage: Vec<ModelUsageSummary>,
    #[serde(default)]
    pub token_breakdown: Vec<TokenBreakdownItem>,
    pub timing_breakdown: TimingBreakdown,
    #[serde(default)]
    pub provider_usage: Vec<ProviderUsageSummary>,
    #[serde(default)]
    pub tool_calls_rank: Vec<RankedMetricItem>,
    #[serde(default)]
    pub task_usage_rank: Vec<RankedMetricItem>,
    #[serde(default)]
    pub sessions: Vec<TelemetrySessionSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_diagnostics: Option<ContextCacheDiagnostics>,
}

/// Options controlling [`build_dashboard_snapshot`] windowing and filtering.
#[derive(Debug, Clone, Default)]
pub struct DashboardQueryOptions {
    pub range: String,
    pub date_filter: Option<String>,
    pub provider_filter: Option<AgentProvider>,
    pub run_id_filter: Option<String>,
    pub now: Option<DateTime<Utc>>,
}

/// USD per 1M tokens pricing tier for a model family.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelPricingTier {
    pub id: &'static str,
    pub input_per_1m: f64,
    pub cache_read_per_1m: f64,
    pub cache_write_per_1m: f64,
    pub output_per_1m: f64,
}

/// Looks up USD per 1M token pricing rates matching `context-viewer/src/pricing.js` plus GPT-4.1.
pub fn lookup_model_pricing(model: &str) -> Option<ModelPricingTier> {
    let m = model.trim().to_ascii_lowercase();
    if m.is_empty() {
        return None;
    }

    if m.contains("claude") && m.contains("opus") || m.contains("opus-4") || m.contains("opus-5") {
        return Some(ModelPricingTier {
            id: "claude-opus",
            input_per_1m: 15.0,
            cache_read_per_1m: 1.5,
            cache_write_per_1m: 18.75,
            output_per_1m: 75.0,
        });
    }
    if m.contains("claude") && m.contains("sonnet") || m.contains("sonnet-") {
        return Some(ModelPricingTier {
            id: "claude-sonnet",
            input_per_1m: 3.0,
            cache_read_per_1m: 0.3,
            cache_write_per_1m: 3.75,
            output_per_1m: 15.0,
        });
    }
    if m.contains("haiku") {
        return Some(ModelPricingTier {
            id: "claude-haiku",
            input_per_1m: 0.8,
            cache_read_per_1m: 0.08,
            cache_write_per_1m: 1.0,
            output_per_1m: 4.0,
        });
    }
    if m.contains("neon") || (m.contains("gemini") && m.contains("pro")) {
        return Some(ModelPricingTier {
            id: "gemini-4-neon",
            input_per_1m: 1.25,
            cache_read_per_1m: 0.125,
            cache_write_per_1m: 1.5625,
            output_per_1m: 10.0,
        });
    }
    if m.contains("carbon") {
        return Some(ModelPricingTier {
            id: "gemini-4-carbon",
            input_per_1m: 0.6,
            cache_read_per_1m: 0.06,
            cache_write_per_1m: 0.75,
            output_per_1m: 5.0,
        });
    }
    if m.contains("argon") {
        return Some(ModelPricingTier {
            id: "gemini-4-argon",
            input_per_1m: 0.25,
            cache_read_per_1m: 0.025,
            cache_write_per_1m: 0.3125,
            output_per_1m: 2.0,
        });
    }
    if m.contains("hydrogen") {
        return Some(ModelPricingTier {
            id: "gemini-4-hydrogen",
            input_per_1m: 2.0,
            cache_read_per_1m: 0.2,
            cache_write_per_1m: 2.5,
            output_per_1m: 12.0,
        });
    }
    if (m.contains("gemini") && m.contains("flash"))
        || m.contains("gemini-3")
        || m.contains("gemini-2.5")
        || m == "flash"
        || m == "flash_lite"
    {
        return Some(ModelPricingTier {
            id: "gemini-flash",
            input_per_1m: 0.3,
            cache_read_per_1m: 0.03,
            cache_write_per_1m: 0.375,
            output_per_1m: 2.5,
        });
    }
    if m == "pro" {
        return Some(ModelPricingTier {
            id: "gemini-4-neon",
            input_per_1m: 1.25,
            cache_read_per_1m: 0.125,
            cache_write_per_1m: 1.5625,
            output_per_1m: 10.0,
        });
    }
    if m.contains("gpt-oss") {
        return Some(ModelPricingTier {
            id: "gpt-oss",
            input_per_1m: 0.2,
            cache_read_per_1m: 0.05,
            cache_write_per_1m: 0.2,
            output_per_1m: 0.8,
        });
    }
    if m.contains("gpt-4.1") {
        return Some(ModelPricingTier {
            id: "gpt-4.1",
            input_per_1m: 2.0,
            cache_read_per_1m: 0.5,
            cache_write_per_1m: 2.0,
            output_per_1m: 8.0,
        });
    }
    if m.contains("codex") || m.contains("gpt-6") || m.contains("gpt-5") {
        return Some(ModelPricingTier {
            id: "gpt-6-codex",
            input_per_1m: 2.5,
            cache_read_per_1m: 0.25,
            cache_write_per_1m: 2.5,
            output_per_1m: 15.0,
        });
    }
    if m.contains("gpt-4") {
        return Some(ModelPricingTier {
            id: "gpt-4o",
            input_per_1m: 2.5,
            cache_read_per_1m: 1.25,
            cache_write_per_1m: 2.5,
            output_per_1m: 10.0,
        });
    }
    if m.starts_with("o1") || m.starts_with("o3") || m.starts_with("o4") {
        return Some(ModelPricingTier {
            id: "openai-reasoning",
            input_per_1m: 1.1,
            cache_read_per_1m: 0.275,
            cache_write_per_1m: 1.1,
            output_per_1m: 4.4,
        });
    }

    None
}

/// Estimates `(cost_usd, cache_savings_usd)` for a single call.
///
/// `cache_savings_usd` is the amount saved by hitting KV-cache (`cache_read_tokens`)
/// compared to paying full uncached input rates: `cache_read * (input_rate - cache_read_rate) / 1e6`.
pub fn estimate_usage_cost(
    model: &str,
    input_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
    output_tokens: u64,
) -> (Option<f64>, Option<f64>) {
    let Some(tier) = lookup_model_pricing(model) else {
        return (None, None);
    };

    let raw_cost = (input_tokens as f64 * tier.input_per_1m
        + cache_read_tokens as f64 * tier.cache_read_per_1m
        + cache_write_tokens as f64 * tier.cache_write_per_1m
        + output_tokens as f64 * tier.output_per_1m)
        / 1_000_000.0;

    let savings = if cache_read_tokens > 0 && tier.input_per_1m > tier.cache_read_per_1m {
        (cache_read_tokens as f64 * (tier.input_per_1m - tier.cache_read_per_1m)) / 1_000_000.0
    } else {
        0.0
    };

    (Some(round_usd(raw_cost)), Some(round_usd(savings)))
}

/// Returns the default context window size (in tokens) for a given model name.
pub fn default_context_window(model: &str) -> u64 {
    let m = model.trim().to_ascii_lowercase();
    if m.contains("gemini")
        || m.contains("neon")
        || m.contains("carbon")
        || m.contains("argon")
        || m.contains("hydrogen")
        || m == "pro"
        || m == "flash"
        || m == "flash_lite"
        || m.contains("gpt-4.1")
    {
        1_000_000
    } else if m.contains("codex") || m.contains("gpt-5") || m.contains("gpt-6") {
        400_000
    } else if m.contains("claude")
        || m.contains("opus")
        || m.contains("sonnet")
        || m.contains("haiku")
        || m.starts_with("o1")
        || m.starts_with("o3")
        || m.starts_with("o4")
    {
        200_000
    } else {
        128_000
    }
}

/// Extracts normalized [`LlmUsageStats`] from OpenAI Responses API, Gemini `usageMetadata`,
/// Anthropic/Claude, Antigravity, or Codex CLI JSON payloads.
pub fn extract_usage_from_json(val: &Value) -> Option<LlmUsageStats> {
    if val.is_null() {
        return None;
    }

    let model = val
        .get("model")
        .or_else(|| val.get("effective_model"))
        .or_else(|| val.get("modelVersion"))
        .or_else(|| val.get("response").and_then(|r| r.get("model")))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    // 1. Gemini `usageMetadata` (promptTokenCount includes cachedContentTokenCount).
    if let Some(meta) = val.get("usageMetadata").or_else(|| val.get("usage_metadata")) {
        let prompt = meta.get("promptTokenCount").and_then(Value::as_u64).unwrap_or(0);
        let cache_read = meta
            .get("cachedContentTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let uncached = prompt.saturating_sub(cache_read);
        let thoughts = meta
            .get("thoughtsTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let candidates = meta
            .get("candidatesTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let total = meta.get("totalTokenCount").and_then(Value::as_u64).unwrap_or(0);
        let output = if candidates > 0 {
            if total >= prompt + candidates + thoughts && thoughts > 0 {
                candidates.saturating_add(thoughts)
            } else {
                candidates
            }
        } else {
            total.saturating_sub(prompt)
        };

        if prompt > 0 || output > 0 || cache_read > 0 {
            return Some(LlmUsageStats {
                model,
                input_tokens: uncached,
                cache_read_tokens: cache_read,
                cache_write_tokens: 0,
                output_tokens: output,
                thinking_tokens: thoughts,
                context_used_tokens: Some(prompt.saturating_add(output)),
                estimated: false,
                ..Default::default()
            });
        }
    }

    // 2. OpenAI / Anthropic / Codex / Antigravity `usage` object.
    let usage = val
        .get("response")
        .and_then(|r| r.get("usage"))
        .or_else(|| val.get("usage"))
        .or_else(|| val.get("tokenUsage"))
        .or_else(|| {
            val.get("conversation")
                .and_then(|c| c.get("state"))
                .and_then(|s| s.get("usage"))
        })?;

    if !usage.is_object() {
        return None;
    }

    // Anthropic / Antigravity separate cache read & write from uncached `input_tokens`.
    let has_anthropic_cache_fields = usage.get("cache_read_input_tokens").is_some()
        || usage.get("cache_creation_input_tokens").is_some()
        || usage.get("cacheReadTokens").is_some()
        || usage.get("cacheWriteTokens").is_some()
        || usage.get("cacheWriteInputTokens").is_some();

    if has_anthropic_cache_fields {
        let uncached = usage
            .get("input_tokens")
            .or_else(|| usage.get("inputTokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cache_read = usage
            .get("cache_read_input_tokens")
            .or_else(|| usage.get("cacheReadTokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cache_write = usage
            .get("cache_creation_input_tokens")
            .or_else(|| usage.get("cacheWriteTokens"))
            .or_else(|| usage.get("cacheWriteInputTokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let output = usage
            .get("output_tokens")
            .or_else(|| usage.get("outputTokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let thinking = usage
            .get("thinking_output_tokens")
            .or_else(|| usage.get("thinkingOutputTokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let total_in = uncached
            .saturating_add(cache_read)
            .saturating_add(cache_write);

        if total_in > 0 || output > 0 {
            return Some(LlmUsageStats {
                model,
                input_tokens: uncached,
                cache_read_tokens: cache_read,
                cache_write_tokens: cache_write,
                output_tokens: output,
                thinking_tokens: thinking,
                context_used_tokens: Some(total_in.saturating_add(output)),
                estimated: false,
                ..Default::default()
            });
        }
    }

    // OpenAI Responses API & Codex CLI (`input_tokens` includes `cached_tokens` / `cached_input_tokens`).
    let total_input = usage
        .get("input_tokens")
        .or_else(|| usage.get("prompt_tokens"))
        .or_else(|| usage.get("inputTokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_read = usage
        .get("input_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .or_else(|| usage.get("prompt_tokens_details").and_then(|d| d.get("cached_tokens")))
        .or_else(|| usage.get("cached_input_tokens"))
        .or_else(|| usage.get("cachedInputTokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output = usage
        .get("output_tokens")
        .or_else(|| usage.get("completion_tokens"))
        .or_else(|| usage.get("outputTokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let thinking = usage
        .get("output_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        .or_else(|| {
            usage
                .get("completion_tokens_details")
                .and_then(|d| d.get("reasoning_tokens"))
        })
        .or_else(|| usage.get("reasoning_output_tokens"))
        .or_else(|| usage.get("reasoningOutputTokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    if total_input == 0 && output == 0 && cache_read == 0 {
        return None;
    }

    let uncached = total_input.saturating_sub(cache_read);
    let context_window = usage
        .get("model_context_window")
        .or_else(|| usage.get("context_window"))
        .and_then(Value::as_u64);

    Some(LlmUsageStats {
        model,
        input_tokens: uncached,
        cache_read_tokens: cache_read,
        cache_write_tokens: 0,
        output_tokens: output,
        thinking_tokens: thinking,
        context_window,
        context_used_tokens: Some(total_input.saturating_add(output)),
        estimated: false,
        ..Default::default()
    })
}

/// Aggregates workspace telemetry records, runs, tasks, context docs, and audit events
/// into a complete [`DashboardSnapshot`].
pub fn build_dashboard_snapshot(
    workspace_id: &str,
    records: &[LlmUsageRecord],
    tasks: &[TaskNode],
    runs: &[WorkflowRun],
    docs: &[MasterContextDoc],
    audit_events: &[AuditEvent],
    options: &DashboardQueryOptions,
) -> DashboardSnapshot {
    let now = options.now.unwrap_or_else(Utc::now);
    let today = now.date_naive();
    let today_key = today.format("%Y-%m-%d").to_string();

    let range = match options.range.trim() {
        "today" | "7d" | "30d" | "all" => options.range.trim().to_string(),
        _ => "30d".to_string(),
    };
    let date_filter = options
        .date_filter
        .as_deref()
        .map(str::trim)
        .filter(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok())
        .map(ToString::to_string);

    let earliest_date = records
        .iter()
        .map(|r| r.created_at.date_naive())
        .min();

    let start_date_naive: Option<NaiveDate> = match range.as_str() {
        "today" => Some(today),
        "7d" => Some(today - ChronoDuration::days(6)),
        "30d" => Some(today - ChronoDuration::days(29)),
        _ => earliest_date,
    };

    let effective_start = date_filter
        .clone()
        .or_else(|| start_date_naive.map(|d| d.format("%Y-%m-%d").to_string()))
        .unwrap_or_else(|| today_key.clone());
    let effective_end = date_filter.clone().unwrap_or_else(|| today_key.clone());

    let matches_filters = |r: &LlmUsageRecord, ignore_date_window: bool| -> bool {
        if let Some(p) = options.provider_filter
            && r.provider != p
        {
            return false;
        }
        if let Some(ref rid) = options.run_id_filter
            && r.run_id.as_deref() != Some(rid.as_str())
        {
            return false;
        }
        if ignore_date_window {
            return true;
        }
        let dk = r.created_at.format("%Y-%m-%d").to_string();
        if let Some(ref df) = date_filter {
            return &dk == df;
        }
        if let Some(sd) = start_date_naive
            && r.created_at.date_naive() < sd
        {
            return false;
        }
        r.created_at.date_naive() <= today
    };

    // 1. 12-week (84-day) Activity Heatmap across workspace records (respecting provider/run filter).
    let heatmap_start = today - ChronoDuration::days(83);
    let mut heatmap_buckets: BTreeMap<String, (u64, u64, u64, u64)> = BTreeMap::new();
    for i in 0..84 {
        let d = heatmap_start + ChronoDuration::days(i);
        heatmap_buckets.insert(d.format("%Y-%m-%d").to_string(), (0, 0, 0, 0));
    }
    for r in records.iter().filter(|r| matches_filters(r, true)) {
        let dk = r.created_at.format("%Y-%m-%d").to_string();
        if let Some(entry) = heatmap_buckets.get_mut(&dk) {
            entry.0 += 1;
            entry.1 = entry.1.saturating_add(r.total_tokens());
            entry.2 = entry.2.saturating_add(r.cache_read_tokens);
            entry.3 = entry.3.saturating_add(r.total_input_tokens());
        }
    }
    let max_hm_calls = heatmap_buckets.values().map(|v| v.0).max().unwrap_or(0);
    let max_hm_tokens = heatmap_buckets.values().map(|v| v.1).max().unwrap_or(0);
    let activity_heatmap: Vec<HeatmapCell> = heatmap_buckets
        .into_iter()
        .map(|(date, (calls, total_tokens, cache_read, total_in))| {
            let dow = NaiveDate::parse_from_str(&date, "%Y-%m-%d")
                .map(|d| d.weekday().num_days_from_sunday())
                .unwrap_or(0);
            HeatmapCell {
                date,
                day_of_week: dow,
                calls,
                total_tokens,
                cache_hit_pct: if total_in > 0 {
                    Some(round_pct(cache_read as f64 / total_in as f64 * 100.0))
                } else {
                    None
                },
                level_calls: compute_heat_level(calls, max_hm_calls),
                level_tokens: compute_heat_level(total_tokens, max_hm_tokens),
            }
        })
        .collect();

    // 2. Filter records in the active window.
    let mut scoped_records: Vec<&LlmUsageRecord> = records
        .iter()
        .filter(|r| matches_filters(r, false))
        .collect();
    scoped_records.sort_by(|a, b| b.created_at.cmp(&a.created_at));

    // 3. Accumulate KPIs, Daily Series, Models, Providers, Tasks, and Sessions.
    let mut total_tokens: u64 = 0;
    let mut total_input_tokens: u64 = 0;
    let mut uncached_input_tokens: u64 = 0;
    let mut cache_read_tokens: u64 = 0;
    let mut cache_write_tokens: u64 = 0;
    let mut output_tokens: u64 = 0;
    let mut thinking_tokens: u64 = 0;
    let mut cache_hit_calls: u64 = 0;
    let mut evaluated_cache_calls: u64 = 0;
    let mut total_cost_sum: f64 = 0.0;
    let mut cache_savings_sum: f64 = 0.0;
    let mut priced_calls: u64 = 0;
    let mut total_tool_calls: u64 = 0;
    let mut tool_exec_ms: u64 = 0;
    let mut active_duration_ms: u64 = 0;
    let mut ttft_sum_ms: u64 = 0;
    let mut ttft_count: u64 = 0;
    let mut streaming_ms_sum: u64 = 0;
    let mut streaming_output_sum: u64 = 0;

    #[derive(Default)]
    struct DailyAcc {
        total_tokens: u64,
        uncached: u64,
        cache_read: u64,
        cache_write: u64,
        output: u64,
        cost_usd: f64,
        cache_savings_usd: f64,
        priced_calls: u64,
        call_count: u64,
    }
    let mut daily_acc: HashMap<String, DailyAcc> = HashMap::new();

    #[derive(Default)]
    struct ModelAcc {
        provider: Option<AgentProvider>,
        total_tokens: u64,
        total_input: u64,
        uncached: u64,
        cache_read: u64,
        cache_write: u64,
        output: u64,
        thinking: u64,
        call_count: u64,
        cost_usd: f64,
        cache_savings_usd: f64,
        priced: bool,
        ttft_sum_ms: u64,
        ttft_count: u64,
        stream_ms: u64,
        stream_out: u64,
    }
    let mut model_acc: HashMap<String, ModelAcc> = HashMap::new();

    #[derive(Default)]
    struct ProviderAcc {
        total_tokens: u64,
        cache_read: u64,
        total_input: u64,
        call_count: u64,
        cost_usd: f64,
        priced: bool,
    }
    let mut provider_acc: HashMap<AgentProvider, ProviderAcc> = HashMap::new();

    #[derive(Default)]
    struct TaskAcc {
        total_tokens: u64,
        cache_read: u64,
        total_input: u64,
        call_count: u64,
        cost_usd: f64,
        priced: bool,
    }
    let mut task_acc: HashMap<String, TaskAcc> = HashMap::new();

    let mut session_groups: HashMap<String, Vec<&LlmUsageRecord>> = HashMap::new();

    for r in &scoped_records {
        let rec_in = r.total_input_tokens();
        let rec_tot = r.total_tokens();
        let rec_cost = r.cost_usd.or_else(|| {
            estimate_usage_cost(
                &r.model,
                r.input_tokens,
                r.cache_read_tokens,
                r.cache_write_tokens,
                r.output_tokens,
            )
            .0
        });
        let rec_savings = r.cache_savings_usd.or_else(|| {
            estimate_usage_cost(
                &r.model,
                r.input_tokens,
                r.cache_read_tokens,
                r.cache_write_tokens,
                r.output_tokens,
            )
            .1
        });

        total_tokens = total_tokens.saturating_add(rec_tot);
        total_input_tokens = total_input_tokens.saturating_add(rec_in);
        uncached_input_tokens = uncached_input_tokens.saturating_add(r.input_tokens);
        cache_read_tokens = cache_read_tokens.saturating_add(r.cache_read_tokens);
        cache_write_tokens = cache_write_tokens.saturating_add(r.cache_write_tokens);
        output_tokens = output_tokens.saturating_add(r.output_tokens);
        thinking_tokens = thinking_tokens.saturating_add(r.thinking_tokens);

        if rec_in > 0 {
            evaluated_cache_calls += 1;
            if r.cache_read_tokens > 0 {
                cache_hit_calls += 1;
            }
        }
        if let Some(c) = rec_cost {
            total_cost_sum += c;
            priced_calls += 1;
        }
        if let Some(s) = rec_savings {
            cache_savings_sum += s;
        }
        total_tool_calls = total_tool_calls.saturating_add(r.tool_calls_count);
        tool_exec_ms = tool_exec_ms.saturating_add(r.tool_exec_ms);
        active_duration_ms = active_duration_ms.saturating_add(r.duration_ms);
        if let Some(ttft) = r.ttft_ms {
            ttft_sum_ms = ttft_sum_ms.saturating_add(ttft);
            ttft_count += 1;
        }
        if let Some(st_ms) = r.streaming_ms
            && st_ms > 0
            && r.output_tokens > 0
        {
            streaming_ms_sum = streaming_ms_sum.saturating_add(st_ms);
            streaming_output_sum = streaming_output_sum.saturating_add(r.output_tokens);
        } else if r.duration_ms > 0 && r.output_tokens > 0 {
            let eff_stream = r.duration_ms.saturating_sub(r.ttft_ms.unwrap_or(0)).max(1);
            streaming_ms_sum = streaming_ms_sum.saturating_add(eff_stream);
            streaming_output_sum = streaming_output_sum.saturating_add(r.output_tokens);
        }

        let dk = r.created_at.format("%Y-%m-%d").to_string();
        let d_entry = daily_acc.entry(dk).or_default();
        d_entry.total_tokens = d_entry.total_tokens.saturating_add(rec_tot);
        d_entry.uncached = d_entry.uncached.saturating_add(r.input_tokens);
        d_entry.cache_read = d_entry.cache_read.saturating_add(r.cache_read_tokens);
        d_entry.cache_write = d_entry.cache_write.saturating_add(r.cache_write_tokens);
        d_entry.output = d_entry.output.saturating_add(r.output_tokens);
        d_entry.call_count += 1;
        if let Some(c) = rec_cost {
            d_entry.cost_usd += c;
            d_entry.priced_calls += 1;
        }
        if let Some(s) = rec_savings {
            d_entry.cache_savings_usd += s;
        }

        let model_key = if r.model.trim().is_empty() {
            "unknown".to_string()
        } else {
            r.model.trim().to_string()
        };
        let m_entry = model_acc.entry(model_key).or_default();
        if m_entry.provider.is_none() {
            m_entry.provider = Some(r.provider);
        }
        m_entry.total_tokens = m_entry.total_tokens.saturating_add(rec_tot);
        m_entry.total_input = m_entry.total_input.saturating_add(rec_in);
        m_entry.uncached = m_entry.uncached.saturating_add(r.input_tokens);
        m_entry.cache_read = m_entry.cache_read.saturating_add(r.cache_read_tokens);
        m_entry.cache_write = m_entry.cache_write.saturating_add(r.cache_write_tokens);
        m_entry.output = m_entry.output.saturating_add(r.output_tokens);
        m_entry.thinking = m_entry.thinking.saturating_add(r.thinking_tokens);
        m_entry.call_count += 1;
        if let Some(c) = rec_cost {
            m_entry.cost_usd += c;
            m_entry.priced = true;
        }
        if let Some(s) = rec_savings {
            m_entry.cache_savings_usd += s;
        }
        if let Some(ttft) = r.ttft_ms {
            m_entry.ttft_sum_ms = m_entry.ttft_sum_ms.saturating_add(ttft);
            m_entry.ttft_count += 1;
        }
        if let Some(st_ms) = r.streaming_ms.or_else(|| {
            (r.duration_ms > 0).then(|| r.duration_ms.saturating_sub(r.ttft_ms.unwrap_or(0)).max(1))
        }) && st_ms > 0
            && r.output_tokens > 0
        {
            m_entry.stream_ms = m_entry.stream_ms.saturating_add(st_ms);
            m_entry.stream_out = m_entry.stream_out.saturating_add(r.output_tokens);
        }

        let p_entry = provider_acc.entry(r.provider).or_default();
        p_entry.total_tokens = p_entry.total_tokens.saturating_add(rec_tot);
        p_entry.cache_read = p_entry.cache_read.saturating_add(r.cache_read_tokens);
        p_entry.total_input = p_entry.total_input.saturating_add(rec_in);
        p_entry.call_count += 1;
        if let Some(c) = rec_cost {
            p_entry.cost_usd += c;
            p_entry.priced = true;
        }

        if let Some(ref tid) = r.task_id {
            let t_entry = task_acc.entry(tid.clone()).or_default();
            t_entry.total_tokens = t_entry.total_tokens.saturating_add(rec_tot);
            t_entry.cache_read = t_entry.cache_read.saturating_add(r.cache_read_tokens);
            t_entry.total_input = t_entry.total_input.saturating_add(rec_in);
            t_entry.call_count += 1;
            if let Some(c) = rec_cost {
                t_entry.cost_usd += c;
                t_entry.priced = true;
            }
        }

        let session_key = if let Some(ref tid) = r.task_id {
            format!("task:{tid}")
        } else if let Some(ref rid) = r.run_id {
            format!("run:{rid}")
        } else {
            format!("call:{}", r.id)
        };
        session_groups.entry(session_key).or_default().push(r);
    }

    // 4. Daily series (1 day for today, 7 for 7d, 30 for 30d, span up to 60 for all).
    let chart_end = date_filter
        .as_deref()
        .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
        .unwrap_or(today);
    let chart_days_count: i64 = if date_filter.is_some() {
        if range == "today" { 1 } else { 7 }
    } else {
        match range.as_str() {
            "today" => 1,
            "7d" => 7,
            "30d" => 30,
            _ => {
                if let Some(ed) = earliest_date
                    && ed <= today
                {
                    ((today - ed).num_days() + 1).clamp(7, 60)
                } else {
                    30
                }
            }
        }
    };
    let mut daily_series = Vec::with_capacity(chart_days_count as usize);
    for i in (0..chart_days_count).rev() {
        let dk = (chart_end - ChronoDuration::days(i))
            .format("%Y-%m-%d")
            .to_string();
        if let Some(acc) = daily_acc.get(&dk) {
            let total_in = acc.uncached + acc.cache_read + acc.cache_write;
            daily_series.push(DailyUsagePoint {
                date: dk,
                total_tokens: acc.total_tokens,
                uncached_input_tokens: acc.uncached,
                cache_read_tokens: acc.cache_read,
                cache_write_tokens: acc.cache_write,
                output_tokens: acc.output,
                cache_hit_pct: (total_in > 0)
                    .then(|| round_pct(acc.cache_read as f64 / total_in as f64 * 100.0)),
                cost_usd: round_usd(acc.cost_usd),
                cache_savings_usd: round_usd(acc.cache_savings_usd),
                priced_calls: acc.priced_calls,
                call_count: acc.call_count,
            });
        } else {
            daily_series.push(DailyUsagePoint {
                date: dk,
                total_tokens: 0,
                uncached_input_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                output_tokens: 0,
                cache_hit_pct: None,
                cost_usd: 0.0,
                cache_savings_usd: 0.0,
                priced_calls: 0,
                call_count: 0,
            });
        }
    }

    // 5. Model Usage list.
    let mut model_usage: Vec<ModelUsageSummary> = model_acc
        .into_iter()
        .map(|(model, acc)| ModelUsageSummary {
            model,
            provider: acc.provider.unwrap_or(AgentProvider::Custom),
            total_tokens: acc.total_tokens,
            total_input_tokens: acc.total_input,
            uncached_input_tokens: acc.uncached,
            cache_read_tokens: acc.cache_read,
            cache_write_tokens: acc.cache_write,
            output_tokens: acc.output,
            thinking_tokens: acc.thinking,
            call_count: acc.call_count,
            cache_hit_pct: (acc.total_input > 0)
                .then(|| round_pct(acc.cache_read as f64 / acc.total_input as f64 * 100.0)),
            share_pct: if total_tokens > 0 {
                round_pct(acc.total_tokens as f64 / total_tokens as f64 * 100.0)
            } else {
                0.0
            },
            cost_usd: acc.priced.then(|| round_usd(acc.cost_usd)),
            cache_savings_usd: acc.priced.then(|| round_usd(acc.cache_savings_usd)),
            priced: acc.priced,
            avg_ttft_ms: (acc.ttft_count > 0)
                .then(|| round_pct(acc.ttft_sum_ms as f64 / acc.ttft_count as f64)),
            avg_tps: (acc.stream_ms > 0 && acc.stream_out > 0)
                .then(|| round_pct(acc.stream_out as f64 / (acc.stream_ms as f64 / 1000.0))),
        })
        .collect();
    model_usage.sort_by(|a, b| {
        b.total_tokens
            .cmp(&a.total_tokens)
            .then_with(|| b.call_count.cmp(&a.call_count))
    });

    // 6. Token & KV-Cache Breakdown (5 slices).
    let response_tokens = output_tokens.saturating_sub(thinking_tokens);
    let token_cats = [
        ("cache_read", "KV-Cache 命中读", "#10b981", cache_read_tokens),
        ("uncached_input", "未缓存新输入", "#3b82f6", uncached_input_tokens),
        ("cache_write", "KV-Cache 写入", "#a855f7", cache_write_tokens),
        ("thinking", "模型思考输出", "#ec4899", thinking_tokens),
        ("response", "模型回复输出", "#f59e0b", response_tokens),
    ];
    let token_breakdown: Vec<TokenBreakdownItem> = token_cats
        .into_iter()
        .map(|(key, label, color, tok)| TokenBreakdownItem {
            key: key.to_string(),
            label: label.to_string(),
            color: color.to_string(),
            tokens: tok,
            pct: if total_tokens > 0 {
                round_pct(tok as f64 / total_tokens as f64 * 100.0)
            } else {
                0.0
            },
        })
        .collect();

    // 7. Timing Breakdown.
    let total_active_sec = round_sec(active_duration_ms as f64 / 1000.0);
    let wait_sec = round_sec(ttft_sum_ms as f64 / 1000.0);
    let stream_sec_raw = round_sec(streaming_ms_sum as f64 / 1000.0);
    let tool_sec = round_sec(tool_exec_ms as f64 / 1000.0);
    let bounded_wait = wait_sec.min(total_active_sec);
    let bounded_stream = stream_sec_raw.min((total_active_sec - bounded_wait).max(0.0));
    let bounded_tool = tool_sec.min((total_active_sec - bounded_wait - bounded_stream).max(0.0));
    let other_sec = round_sec((total_active_sec - bounded_wait - bounded_stream - bounded_tool).max(0.0));

    let timing_cats = [
        ("wait_ttft", "首字等待 (TTFT)", "#3b82f6", bounded_wait, ttft_count),
        ("streaming", "模型生成流式", "#a855f7", bounded_stream, scoped_records.len() as u64),
        ("tool_exec", "工具与命令执行", "#10b981", bounded_tool, total_tool_calls),
        ("other", "调度与上下文开销", "#64748b", other_sec, 0),
    ];
    let timing_items: Vec<TimingBreakdownItem> = timing_cats
        .into_iter()
        .map(|(key, label, color, sec, count)| TimingBreakdownItem {
            key: key.to_string(),
            label: label.to_string(),
            color: color.to_string(),
            sec,
            pct: if total_active_sec > 0.0 {
                round_pct(sec / total_active_sec * 100.0)
            } else {
                0.0
            },
            count,
        })
        .collect();

    let avg_ttft_ms = (ttft_count > 0).then(|| round_pct(ttft_sum_ms as f64 / ttft_count as f64));
    let avg_output_tps = (streaming_ms_sum > 0 && streaming_output_sum > 0)
        .then(|| round_pct(streaming_output_sum as f64 / (streaming_ms_sum as f64 / 1000.0)));

    let timing_breakdown = TimingBreakdown {
        total_sec: total_active_sec,
        avg_output_tps,
        avg_ttft_ms,
        items: timing_items,
    };

    // 8. Provider usage list.
    let mut provider_usage: Vec<ProviderUsageSummary> = provider_acc
        .into_iter()
        .map(|(provider, acc)| ProviderUsageSummary {
            provider,
            total_tokens: acc.total_tokens,
            cache_read_tokens: acc.cache_read,
            total_input_tokens: acc.total_input,
            cache_hit_pct: (acc.total_input > 0)
                .then(|| round_pct(acc.cache_read as f64 / acc.total_input as f64 * 100.0)),
            call_count: acc.call_count,
            cost_usd: acc.priced.then(|| round_usd(acc.cost_usd)),
            priced: acc.priced,
        })
        .collect();
    provider_usage.sort_by(|a, b| b.total_tokens.cmp(&a.total_tokens));

    // 9. Tool & MCP calls ranking from audit_events in window.
    let mut tool_counts: HashMap<String, u64> = HashMap::new();
    let mut audit_tool_total: u64 = 0;
    for ev in audit_events {
        if let Some(ref rid) = options.run_id_filter
            && ev.run_id.as_deref() != Some(rid.as_str())
        {
            continue;
        }
        let dk = ev.created_at.format("%Y-%m-%d").to_string();
        let in_window = if let Some(ref df) = date_filter {
            &dk == df
        } else if let Some(sd) = start_date_naive {
            ev.created_at.date_naive() >= sd && ev.created_at.date_naive() <= today
        } else {
            ev.created_at.date_naive() <= today
        };
        if !in_window {
            continue;
        }

        let tool_label = if ev.event_type == "runtime.tool_call" {
            ev.payload
                .get("tool_name")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        } else if matches!(
            ev.event_type.as_str(),
            "task.claimed"
                | "task.handoff"
                | "lease.acquired"
                | "context.patch_proposed"
                | "discussion.message_posted"
                | "approval.requested"
                | "worktree.created"
        ) {
            Some(ev.event_type.clone())
        } else {
            None
        };

        if let Some(name) = tool_label {
            *tool_counts.entry(name).or_insert(0) += 1;
            audit_tool_total += 1;
        }
    }
    for r in &scoped_records {
        if let Some(names) = r.metadata.get("tool_names").and_then(Value::as_array) {
            for name in names.iter().filter_map(Value::as_str) {
                let trimmed = name.trim();
                if !trimmed.is_empty() {
                    *tool_counts.entry(trimmed.to_string()).or_insert(0) += 1;
                }
            }
        }
    }
    let mut tool_calls_rank: Vec<RankedMetricItem> = tool_counts
        .into_iter()
        .map(|(name, count)| RankedMetricItem {
            name,
            count,
            secondary_value: None,
            detail: None,
        })
        .collect();
    tool_calls_rank.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
    tool_calls_rank.truncate(10);

    // 10. Task consumption ranking.
    let task_map: HashMap<&str, &TaskNode> = tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let run_map: HashMap<&str, &WorkflowRun> = runs.iter().map(|r| (r.id.as_str(), r)).collect();

    let mut task_rank_list: Vec<TaskUsageSummary> = task_acc
        .into_iter()
        .map(|(task_id, acc)| {
            let t = task_map.get(task_id.as_str()).copied();
            TaskUsageSummary {
                task_title: t
                    .map(|node| node.title.clone())
                    .unwrap_or_else(|| task_id.clone()),
                status: t.map(|node| node.status),
                task_id,
                total_tokens: acc.total_tokens,
                cache_hit_pct: (acc.total_input > 0)
                    .then(|| round_pct(acc.cache_read as f64 / acc.total_input as f64 * 100.0)),
                call_count: acc.call_count,
                cost_usd: acc.priced.then(|| round_usd(acc.cost_usd)),
                priced: acc.priced,
            }
        })
        .collect();
    task_rank_list.sort_by(|a, b| b.total_tokens.cmp(&a.total_tokens));

    let task_usage_rank: Vec<RankedMetricItem> = task_rank_list
        .iter()
        .take(10)
        .map(|item| RankedMetricItem {
            name: item.task_title.clone(),
            count: item.total_tokens,
            secondary_value: item.cache_hit_pct,
            detail: item.cost_usd.map(|c| format!("${c:.4}")),
        })
        .collect();

    // 11. Sessions browser (grouped per task first, falling back to run or standalone call).
    let mut sessions: Vec<TelemetrySessionSummary> = session_groups
        .into_iter()
        .map(|(key, mut recs)| {
            recs.sort_by(|a, b| b.created_at.cmp(&a.created_at));
            let latest = recs[0];
            let (kind, run_id, task_id, title, status, steps_count) =
                if let Some(ref tid) = latest.task_id {
                    let t_opt = task_map.get(tid.as_str()).copied();
                    let title = t_opt
                        .map(|t| t.title.clone())
                        .unwrap_or_else(|| format!("Task {}", &tid[..tid.len().min(8)]));
                    let st = t_opt
                        .map(|t| t.status.as_str().to_string())
                        .unwrap_or_else(|| "done".to_string());
                    let distinct_runs: std::collections::HashSet<&str> = recs
                        .iter()
                        .filter_map(|r| r.run_id.as_deref().filter(|s| !s.is_empty()))
                        .collect();
                    let steps = (distinct_runs.len() as u64).max(1);
                    (
                        "task".to_string(),
                        latest.run_id.clone(),
                        Some(tid.clone()),
                        title,
                        st,
                        steps,
                    )
                } else if let Some(ref rid) = latest.run_id {
                    let run_opt = run_map.get(rid.as_str()).copied();
                    let entry_title = run_opt
                        .and_then(|r| r.compiled_plan.entry_task_ids.first())
                        .and_then(|tid| task_map.get(tid.as_str()))
                        .map(|t| format!("Run · {}", t.title))
                        .unwrap_or_else(|| format!("Run {}", &rid[..rid.len().min(8)]));
                    let st = run_opt
                        .map(|r| r.status.as_str().to_string())
                        .unwrap_or_else(|| "completed".to_string());
                    let steps = run_opt
                        .map(|r| r.compiled_plan.included_task_ids.len() as u64)
                        .unwrap_or(recs.len() as u64);
                    ("run".to_string(), Some(rid.clone()), None, entry_title, st, steps)
                } else {
                    (
                        "call".to_string(),
                        None,
                        None,
                        format!("{} ({})", latest.model, latest.phase),
                        "done".to_string(),
                        1,
                    )
                };

            let mut s_tot = 0u64;
            let mut s_in = 0u64;
            let mut s_uncached = 0u64;
            let mut s_cr = 0u64;
            let mut s_cw = 0u64;
            let mut s_out = 0u64;
            let mut s_think = 0u64;
            let mut s_cost = 0.0f64;
            let mut s_savings = 0.0f64;
            let mut s_priced = false;
            let mut s_dur_ms = 0u64;
            let mut s_ttft_sum = 0u64;
            let mut s_ttft_cnt = 0u64;
            let mut s_stream_ms = 0u64;
            let mut s_stream_out = 0u64;

            let mut s_model_acc: HashMap<String, ModelAcc> = HashMap::new();
            let mut recent_calls = Vec::with_capacity(recs.len().min(25));

            for (idx, r) in recs.iter().enumerate() {
                let r_in = r.total_input_tokens();
                let r_tot = r.total_tokens();
                let r_cost = r.cost_usd.or_else(|| {
                    estimate_usage_cost(
                        &r.model,
                        r.input_tokens,
                        r.cache_read_tokens,
                        r.cache_write_tokens,
                        r.output_tokens,
                    )
                    .0
                });
                let r_sav = r.cache_savings_usd.or_else(|| {
                    estimate_usage_cost(
                        &r.model,
                        r.input_tokens,
                        r.cache_read_tokens,
                        r.cache_write_tokens,
                        r.output_tokens,
                    )
                    .1
                });

                s_tot = s_tot.saturating_add(r_tot);
                s_in = s_in.saturating_add(r_in);
                s_uncached = s_uncached.saturating_add(r.input_tokens);
                s_cr = s_cr.saturating_add(r.cache_read_tokens);
                s_cw = s_cw.saturating_add(r.cache_write_tokens);
                s_out = s_out.saturating_add(r.output_tokens);
                s_think = s_think.saturating_add(r.thinking_tokens);
                s_dur_ms = s_dur_ms.saturating_add(r.duration_ms);
                if let Some(c) = r_cost {
                    s_cost += c;
                    s_priced = true;
                }
                if let Some(sv) = r_sav {
                    s_savings += sv;
                }
                if let Some(ttft) = r.ttft_ms {
                    s_ttft_sum += ttft;
                    s_ttft_cnt += 1;
                }
                let eff_st_ms = r.streaming_ms.or_else(|| {
                    (r.duration_ms > 0)
                        .then(|| r.duration_ms.saturating_sub(r.ttft_ms.unwrap_or(0)).max(1))
                });
                if let Some(st_ms) = eff_st_ms
                    && st_ms > 0
                    && r.output_tokens > 0
                {
                    s_stream_ms += st_ms;
                    s_stream_out += r.output_tokens;
                }

                let m_entry = s_model_acc.entry(r.model.clone()).or_default();
                if m_entry.provider.is_none() {
                    m_entry.provider = Some(r.provider);
                }
                m_entry.total_tokens += r_tot;
                m_entry.total_input += r_in;
                m_entry.uncached += r.input_tokens;
                m_entry.cache_read += r.cache_read_tokens;
                m_entry.cache_write += r.cache_write_tokens;
                m_entry.output += r.output_tokens;
                m_entry.thinking += r.thinking_tokens;
                m_entry.call_count += 1;
                if let Some(c) = r_cost {
                    m_entry.cost_usd += c;
                    m_entry.priced = true;
                }
                if let Some(sv) = r_sav {
                    m_entry.cache_savings_usd += sv;
                }

                if idx < 25 {
                    let call_tps = eff_st_ms.and_then(|ms| {
                        (ms > 0 && r.output_tokens > 0)
                            .then(|| round_pct(r.output_tokens as f64 / (ms as f64 / 1000.0)))
                    });
                    recent_calls.push(TelemetryRecentCall {
                        id: r.id.clone(),
                        model: r.model.clone(),
                        provider: r.provider,
                        phase: r.phase.clone(),
                        total_input_tokens: r_in,
                        uncached_input_tokens: r.input_tokens,
                        cache_read_tokens: r.cache_read_tokens,
                        cache_write_tokens: r.cache_write_tokens,
                        output_tokens: r.output_tokens,
                        thinking_tokens: r.thinking_tokens,
                        cache_hit_pct: r.cache_hit_pct(),
                        ttft_ms: r.ttft_ms,
                        duration_ms: r.duration_ms,
                        tps: call_tps,
                        cost_usd: r_cost.map(round_usd),
                        estimated: r.estimated,
                        created_at: r.created_at,
                    });
                }
            }

            let mut s_models: Vec<ModelUsageSummary> = s_model_acc
                .into_iter()
                .map(|(m, acc)| ModelUsageSummary {
                    model: m,
                    provider: acc.provider.unwrap_or(latest.provider),
                    total_tokens: acc.total_tokens,
                    total_input_tokens: acc.total_input,
                    uncached_input_tokens: acc.uncached,
                    cache_read_tokens: acc.cache_read,
                    cache_write_tokens: acc.cache_write,
                    output_tokens: acc.output,
                    thinking_tokens: acc.thinking,
                    call_count: acc.call_count,
                    cache_hit_pct: (acc.total_input > 0)
                        .then(|| round_pct(acc.cache_read as f64 / acc.total_input as f64 * 100.0)),
                    share_pct: if s_tot > 0 {
                        round_pct(acc.total_tokens as f64 / s_tot as f64 * 100.0)
                    } else {
                        0.0
                    },
                    cost_usd: acc.priced.then(|| round_usd(acc.cost_usd)),
                    cache_savings_usd: acc.priced.then(|| round_usd(acc.cache_savings_usd)),
                    priced: acc.priced,
                    avg_ttft_ms: None,
                    avg_tps: None,
                })
                .collect();
            s_models.sort_by(|a, b| b.total_tokens.cmp(&a.total_tokens));

            let ctx_win = latest
                .context_window
                .or_else(|| Some(default_context_window(&latest.model)));
            let ctx_used = latest
                .context_used_tokens
                .or_else(|| Some(latest.total_tokens()));
            let ctx_pct = match (ctx_used, ctx_win) {
                (Some(u), Some(w)) if w > 0 => Some(round_pct((u as f64 / w as f64 * 100.0).min(100.0))),
                _ => None,
            };

            TelemetrySessionSummary {
                id: key,
                kind,
                title,
                run_id,
                task_id,
                provider: latest.provider,
                model: latest.model.clone(),
                status,
                calls: recs.len() as u64,
                steps_count,
                total_tokens: s_tot,
                total_input_tokens: s_in,
                uncached_input_tokens: s_uncached,
                cache_read_tokens: s_cr,
                cache_write_tokens: s_cw,
                output_tokens: s_out,
                thinking_tokens: s_think,
                cache_hit_pct: (s_in > 0).then(|| round_pct(s_cr as f64 / s_in as f64 * 100.0)),
                latest_cache_hit_pct: latest.cache_hit_pct(),
                context_window: ctx_win,
                context_used_tokens: ctx_used,
                context_pct: ctx_pct,
                cost_usd: s_priced.then(|| round_usd(s_cost)),
                cache_savings_usd: s_priced.then(|| round_usd(s_savings)),
                priced: s_priced,
                duration_sec: round_sec(s_dur_ms as f64 / 1000.0),
                avg_ttft_ms: (s_ttft_cnt > 0)
                    .then(|| round_pct(s_ttft_sum as f64 / s_ttft_cnt as f64)),
                avg_tps: (s_stream_ms > 0 && s_stream_out > 0)
                    .then(|| round_pct(s_stream_out as f64 / (s_stream_ms as f64 / 1000.0))),
                last_activity_at: latest.created_at,
                date_key: latest.created_at.format("%Y-%m-%d").to_string(),
                models: s_models,
                recent_calls,
            }
        })
        .collect();
    sessions.sort_by(|a, b| b.last_activity_at.cmp(&a.last_activity_at));

    // 12. Master Context token footprint.
    let mut master_context_tokens: u64 = 0;
    let mut pinned_docs_tokens: u64 = 0;
    for d in docs {
        let dt = (estimate_tokens(&d.title) + estimate_tokens(&d.content)) as u64;
        master_context_tokens = master_context_tokens.saturating_add(dt);
        if d.pinned {
            pinned_docs_tokens = pinned_docs_tokens.saturating_add(dt);
        }
    }

    let active_runs = runs
        .iter()
        .filter(|r| matches!(r.status, RunStatus::Running | RunStatus::WaitingApproval))
        .count() as u64;
    let completed_tasks = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Done)
        .count() as u64;

    let kpis = DashboardKpis {
        total_calls: scoped_records.len() as u64,
        total_runs: runs.len() as u64,
        active_runs,
        total_tasks: tasks.len() as u64,
        completed_tasks,
        total_tokens,
        total_input_tokens,
        uncached_input_tokens,
        cache_read_tokens,
        cache_write_tokens,
        output_tokens,
        thinking_tokens,
        response_tokens,
        cache_hit_pct: (total_input_tokens > 0)
            .then(|| round_pct(cache_read_tokens as f64 / total_input_tokens as f64 * 100.0)),
        cache_hit_calls,
        evaluated_cache_calls,
        total_cost_usd: (priced_calls > 0).then(|| round_usd(total_cost_sum)),
        cache_savings_usd: (priced_calls > 0).then(|| round_usd(cache_savings_sum)),
        priced_calls,
        total_tool_calls: total_tool_calls.max(audit_tool_total),
        tool_exec_sec: round_sec(tool_exec_ms as f64 / 1000.0),
        active_duration_sec: total_active_sec,
        avg_ttft_ms,
        avg_output_tps,
        master_context_tokens,
        master_context_docs_count: docs.len() as u64,
        pinned_docs_tokens,
    };

    let context_diagnostics =
        Some(analyze_context_cache_diagnostics_refs(&scoped_records, docs));

    DashboardSnapshot {
        workspace_id: workspace_id.to_string(),
        generated_at: now,
        date_range: DashboardDateRange {
            range,
            start_date: effective_start,
            end_date: effective_end,
            date_filter,
        },
        kpis,
        daily_series,
        activity_heatmap,
        model_usage,
        token_breakdown,
        timing_breakdown,
        provider_usage,
        tool_calls_rank,
        task_usage_rank,
        sessions,
        context_diagnostics,
    }
}

/// Analyzes historical [`LlmUsageRecord`] telemetry and [`MasterContextDoc`] state to decompose
/// uncached input tokens, classify mid-session KV-cache drops (`model_switch`, `idle_ttl_gap`,
/// `prefix_invalidation`), detect single-turn context spikes, and emit structured recommendations.
pub fn analyze_context_cache_diagnostics(
    records: &[LlmUsageRecord],
    docs: &[MasterContextDoc],
) -> ContextCacheDiagnostics {
    let refs: Vec<&LlmUsageRecord> = records.iter().collect();
    analyze_context_cache_diagnostics_refs(&refs, docs)
}

fn parse_explicit_drop_reason(meta: &Value) -> Option<CacheDropReason> {
    match meta
        .get("cache_drop_reason")
        .and_then(Value::as_str)
        .map(str::trim)
    {
        Some("model_switch") => Some(CacheDropReason::ModelSwitch),
        Some("idle_ttl_gap") => Some(CacheDropReason::IdleTtlGap),
        Some("prefix_invalidation") => Some(CacheDropReason::PrefixInvalidation),
        _ => None,
    }
}

fn analyze_context_cache_diagnostics_refs(
    records: &[&LlmUsageRecord],
    docs: &[MasterContextDoc],
) -> ContextCacheDiagnostics {
    let mut sessions: BTreeMap<String, Vec<&LlmUsageRecord>> = BTreeMap::new();
    for r in records {
        let key = r
            .metadata
            .get("conversation_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|cid| format!("conv:{cid}"))
            .or_else(|| {
                r.task_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|tid| format!("task:{tid}"))
            })
            .or_else(|| {
                r.run_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|rid| format!("run:{rid}"))
            })
            .unwrap_or_else(|| format!("call:{}", r.id));
        sessions.entry(key).or_default().push(*r);
    }

    let mut total_input_tokens: u64 = 0;
    let mut total_uncached_input_tokens: u64 = 0;
    let mut cold_start_uncached_tokens: u64 = 0;
    let mut mid_session_drop_uncached_tokens: u64 = 0;
    let mut steady_delta_uncached_tokens: u64 = 0;
    let mut drops = CacheDropBreakdown::default();
    let mut peak_context_tokens: u64 = 0;
    let mut peak_context_session_id: Option<String> = None;
    let mut single_turn_spike_count: u64 = 0;
    let mut max_single_turn_delta: u64 = 0;
    let mut analyzed_turns: u64 = 0;

    // (kind, pattern) -> (occurrences, tokens_impact)
    let mut pattern_acc: HashMap<(String, String), (u64, u64)> = HashMap::new();

    for (session_id, mut turns) in sessions {
        turns.sort_by(|a, b| {
            let sa = a.metadata.get("step_index").and_then(Value::as_u64);
            let sb = b.metadata.get("step_index").and_then(Value::as_u64);
            match (sa, sb) {
                (Some(ia), Some(ib)) => ia.cmp(&ib).then_with(|| a.created_at.cmp(&b.created_at)),
                _ => a.created_at.cmp(&b.created_at),
            }
            .then_with(|| a.id.cmp(&b.id))
        });

        for (idx, turn) in turns.iter().enumerate() {
            analyzed_turns += 1;
            let turn_in = turn.total_input_tokens();
            let turn_uncached = turn.input_tokens;
            total_input_tokens = total_input_tokens.saturating_add(turn_in);
            total_uncached_input_tokens = total_uncached_input_tokens.saturating_add(turn_uncached);

            let ctx_len = turn
                .context_used_tokens
                .unwrap_or_else(|| turn.total_tokens())
                .max(turn_in);
            if ctx_len > peak_context_tokens {
                peak_context_tokens = ctx_len;
                peak_context_session_id = Some(session_id.clone());
            }

            if idx == 0 {
                cold_start_uncached_tokens =
                    cold_start_uncached_tokens.saturating_add(turn_uncached);
                continue;
            }

            let prev = turns[idx - 1];
            let prev_in = prev.total_input_tokens();
            let delta_in = turn_in.saturating_sub(prev_in);
            if delta_in > max_single_turn_delta {
                max_single_turn_delta = delta_in;
            }

            if delta_in > CONTEXT_SPIKE_DELTA_THRESHOLD {
                single_turn_spike_count += 1;
                let mut tagged_tool = false;
                if let Some(names) = turn.metadata.get("tool_names").and_then(Value::as_array) {
                    let mut seen_in_turn = std::collections::HashSet::new();
                    for name in names.iter().filter_map(Value::as_str) {
                        let clean = name.trim();
                        if !clean.is_empty() && seen_in_turn.insert(clean) {
                            tagged_tool = true;
                            let entry = pattern_acc
                                .entry(("context_spike_tool".to_string(), clean.to_string()))
                                .or_insert((0, 0));
                            entry.0 += 1;
                            entry.1 = entry.1.saturating_add(delta_in);
                        }
                    }
                }
                if !tagged_tool {
                    let entry = pattern_acc
                        .entry((
                            "context_spike_phase".to_string(),
                            if turn.phase.trim().is_empty() {
                                "unknown".to_string()
                            } else {
                                turn.phase.trim().to_string()
                            },
                        ))
                        .or_insert((0, 0));
                    entry.0 += 1;
                    entry.1 = entry.1.saturating_add(delta_in);
                }
            }

            let recomputed_prefix = turn_uncached.saturating_sub(delta_in);
            let explicit_reason = parse_explicit_drop_reason(&turn.metadata);
            let is_mid_session_drop = (explicit_reason.is_some() && recomputed_prefix > 0)
                || (prev_in > 0
                    && recomputed_prefix >= 500
                    && (turn.cache_read_tokens == 0
                        || recomputed_prefix.saturating_mul(5) >= prev_in));

            if is_mid_session_drop {
                let wasted = recomputed_prefix.min(turn_uncached);
                let steady = turn_uncached.saturating_sub(wasted);
                mid_session_drop_uncached_tokens =
                    mid_session_drop_uncached_tokens.saturating_add(wasted);
                steady_delta_uncached_tokens = steady_delta_uncached_tokens.saturating_add(steady);

                let prev_model = prev.model.trim();
                let curr_model = turn.model.trim();
                let model_switched = turn
                    .metadata
                    .get("model_switched")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || (!prev_model.is_empty()
                        && !curr_model.is_empty()
                        && !prev_model.eq_ignore_ascii_case(curr_model));

                let gap_sec = turn
                    .metadata
                    .get("prev_turn_gap_sec")
                    .and_then(Value::as_i64)
                    .unwrap_or_else(|| (turn.created_at - prev.created_at).num_seconds().max(0));

                let reason = if explicit_reason == Some(CacheDropReason::ModelSwitch)
                    || model_switched
                {
                    CacheDropReason::ModelSwitch
                } else if explicit_reason == Some(CacheDropReason::IdleTtlGap)
                    || gap_sec > CACHE_IDLE_TTL_GAP_SECONDS
                {
                    CacheDropReason::IdleTtlGap
                } else {
                    CacheDropReason::PrefixInvalidation
                };

                drops.total_drops += 1;
                drops.total_wasted_tokens = drops.total_wasted_tokens.saturating_add(wasted);
                match reason {
                    CacheDropReason::ModelSwitch => {
                        drops.model_switch_drops += 1;
                        drops.model_switch_wasted_tokens =
                            drops.model_switch_wasted_tokens.saturating_add(wasted);
                        let transition = format!(
                            "{} -> {}",
                            if prev_model.is_empty() { "unknown" } else { prev_model },
                            if curr_model.is_empty() { "unknown" } else { curr_model }
                        );
                        let entry = pattern_acc
                            .entry(("model_switch".to_string(), transition))
                            .or_insert((0, 0));
                        entry.0 += 1;
                        entry.1 = entry.1.saturating_add(wasted);
                    }
                    CacheDropReason::IdleTtlGap => {
                        drops.idle_ttl_gap_drops += 1;
                        drops.idle_ttl_gap_wasted_tokens =
                            drops.idle_ttl_gap_wasted_tokens.saturating_add(wasted);
                        let entry = pattern_acc
                            .entry(("idle_ttl_gap".to_string(), format!("gap>{CACHE_IDLE_TTL_GAP_SECONDS}s")))
                            .or_insert((0, 0));
                        entry.0 += 1;
                        entry.1 = entry.1.saturating_add(wasted);
                    }
                    CacheDropReason::PrefixInvalidation => {
                        drops.prefix_invalidation_drops += 1;
                        drops.prefix_invalidation_wasted_tokens =
                            drops.prefix_invalidation_wasted_tokens.saturating_add(wasted);
                        let label = if curr_model.is_empty() {
                            "same-model prefix change".to_string()
                        } else {
                            format!("{curr_model} prefix change")
                        };
                        let entry = pattern_acc
                            .entry(("prefix_invalidation".to_string(), label))
                            .or_insert((0, 0));
                        entry.0 += 1;
                        entry.1 = entry.1.saturating_add(wasted);
                    }
                }
            } else {
                steady_delta_uncached_tokens =
                    steady_delta_uncached_tokens.saturating_add(turn_uncached);
            }
        }
    }

    let analyzed_sessions = {
        let mut unique = std::collections::HashSet::new();
        for r in records {
            let key = r
                .metadata
                .get("conversation_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|cid| format!("conv:{cid}"))
                .or_else(|| {
                    r.task_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|tid| format!("task:{tid}"))
                })
                .or_else(|| {
                    r.run_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|rid| format!("run:{rid}"))
                })
                .unwrap_or_else(|| format!("call:{}", r.id));
            unique.insert(key);
        }
        unique.len() as u64
    };

    let mut repeated_patterns: Vec<ContextPatternHotspot> = pattern_acc
        .into_iter()
        .map(|((kind, pattern), (occurrences, tokens_impact))| ContextPatternHotspot {
            kind,
            pattern,
            occurrences,
            tokens_impact,
        })
        .collect();
    repeated_patterns.sort_by(|a, b| {
        b.tokens_impact
            .cmp(&a.tokens_impact)
            .then_with(|| b.occurrences.cmp(&a.occurrences))
            .then_with(|| a.pattern.cmp(&b.pattern))
    });
    repeated_patterns.truncate(8);

    let mut recommendations = Vec::new();

    if docs.is_empty() {
        recommendations.push(ContextOptimizationRecommendation {
            code: "EMPTY_MASTER_CONTEXT".to_string(),
            severity: "high".to_string(),
            title: "Pin a compact Workspace Architecture & Hot-File Map".to_string(),
            detail: "Workspace has 0 Master Context docs; sessions repeatedly cold-scan large source files and MCP schemas. Pin a compact architecture & hot-file index doc (800-1,200 tokens).".to_string(),
            estimated_recoverable_tokens: cold_start_uncached_tokens / 3,
        });
    }

    if drops.model_switch_drops > 0 {
        recommendations.push(ContextOptimizationRecommendation {
            code: "DYNAMIC_MODEL_SWITCH_DROPS".to_string(),
            severity: "high".to_string(),
            title: "Lock sessions to a cache-stable single model".to_string(),
            detail: format!(
                "{} mid-session KV-cache drops ({} wasted uncached tokens) were caused by dynamic model switches. Enable cache-stable single-model locking (e.g., gemini-4-neon-high) instead of dynamic orchestrator routing.",
                drops.model_switch_drops, drops.model_switch_wasted_tokens
            ),
            estimated_recoverable_tokens: drops.model_switch_wasted_tokens,
        });
    }

    if drops.prefix_invalidation_drops > 0 {
        recommendations.push(ContextOptimizationRecommendation {
            code: "PREFIX_INVALIDATION_DROPS".to_string(),
            severity: "high".to_string(),
            title: "Strictly separate static prefix from volatile runtime deltas".to_string(),
            detail: format!(
                "{} same-model mid-session KV-cache invalidations ({} wasted uncached tokens) occurred within the TTL window. Keep volatile sibling status, handoffs, leases, and channel messages out of the static system prefix.",
                drops.prefix_invalidation_drops, drops.prefix_invalidation_wasted_tokens
            ),
            estimated_recoverable_tokens: drops.prefix_invalidation_wasted_tokens,
        });
    }

    if drops.idle_ttl_gap_drops > 0 {
        recommendations.push(ContextOptimizationRecommendation {
            code: "IDLE_TTL_CACHE_EXPIRY".to_string(),
            severity: "medium".to_string(),
            title: "Extend prompt cache retention or reduce inter-turn idle gaps".to_string(),
            detail: format!(
                "{} KV-cache drops ({} wasted uncached tokens) followed idle gaps >{}s. Configure extended prompt_cache_retention or batch sibling turns closer together.",
                drops.idle_ttl_gap_drops, drops.idle_ttl_gap_wasted_tokens, CACHE_IDLE_TTL_GAP_SECONDS
            ),
            estimated_recoverable_tokens: drops.idle_ttl_gap_wasted_tokens,
        });
    }

    if peak_context_tokens >= 120_000 {
        recommendations.push(ContextOptimizationRecommendation {
            code: "LONG_SESSION_COMPACTION".to_string(),
            severity: if peak_context_tokens >= 250_000 {
                "high".to_string()
            } else {
                "medium".to_string()
            },
            title: "Enable bounded history compaction for long sessions".to_string(),
            detail: format!(
                "Peak session context reached {} tokens{}. Apply bounded sliding-window turn compaction and token-budgeted context slicing to prevent quadratic input growth.",
                peak_context_tokens,
                peak_context_session_id
                    .as_deref()
                    .map(|s| format!(" ({s})"))
                    .unwrap_or_default()
            ),
            estimated_recoverable_tokens: steady_delta_uncached_tokens / 4,
        });
    }

    if single_turn_spike_count > 0 {
        recommendations.push(ContextOptimizationRecommendation {
            code: "CONTEXT_SPIKE_BURSTS".to_string(),
            severity: if single_turn_spike_count >= 3 {
                "medium".to_string()
            } else {
                "info".to_string()
            },
            title: "Curb single-turn context spikes from bulk file reads".to_string(),
            detail: format!(
                "{} turn(s) increased input context by >{} tokens (max single-turn delta: {} tokens). Use targeted line-range reads and Planner file-scope hints.",
                single_turn_spike_count, CONTEXT_SPIKE_DELTA_THRESHOLD, max_single_turn_delta
            ),
            estimated_recoverable_tokens: max_single_turn_delta.saturating_sub(CONTEXT_SPIKE_DELTA_THRESHOLD),
        });
    }

    let mid_session_drop_share_pct = (total_uncached_input_tokens > 0).then(|| {
        round_pct(
            mid_session_drop_uncached_tokens as f64 / total_uncached_input_tokens as f64 * 100.0,
        )
    });

    ContextCacheDiagnostics {
        analyzed_sessions,
        analyzed_turns,
        total_input_tokens,
        total_uncached_input_tokens,
        cold_start_uncached_tokens,
        mid_session_drop_uncached_tokens,
        steady_delta_uncached_tokens,
        mid_session_drop_share_pct,
        cache_drops: drops,
        peak_context_tokens,
        peak_context_session_id,
        single_turn_spike_count,
        single_turn_spike_threshold: CONTEXT_SPIKE_DELTA_THRESHOLD,
        max_single_turn_delta,
        repeated_patterns,
        recommendations,
    }
}

fn compute_heat_level(val: u64, max_val: u64) -> u8 {
    if val == 0 || max_val == 0 {
        return 0;
    }
    let ratio = val as f64 / max_val as f64;
    if ratio >= 0.75 {
        4
    } else if ratio >= 0.45 {
        3
    } else if ratio >= 0.20 {
        2
    } else {
        1
    }
}

fn round_pct(v: f64) -> f64 {
    if !v.is_finite() {
        0.0
    } else {
        (v * 100.0).round() / 100.0
    }
}

fn round_sec(v: f64) -> f64 {
    if !v.is_finite() {
        0.0
    } else {
        (v * 100.0).round() / 100.0
    }
}

fn round_usd(v: f64) -> f64 {
    if !v.is_finite() {
        0.0
    } else {
        (v * 1_000_000.0).round() / 1_000_000.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        ApprovalPolicy, DiscoveryPolicy, IsolationMode, TaskAuthorType,
    };
    use serde_json::json;

    #[test]
    fn pricing_and_kv_cache_savings_math() {
        let tier = lookup_model_pricing("gemini-4-neon").expect("gemini-4-neon tier");
        assert_eq!(tier.id, "gemini-4-neon");

        let (cost, savings) = estimate_usage_cost("gemini-4-neon", 200_000, 800_000, 0, 50_000);
        let cost = cost.expect("cost");
        let savings = savings.expect("savings");
        // input: 0.2M * 1.25 = 0.25; cache_read: 0.8M * 0.125 = 0.10; output: 0.05M * 10 = 0.50 -> 0.85
        assert!((cost - 0.85).abs() < 1e-6, "cost={cost}");
        // savings: 0.8M * (1.25 - 0.125) = 0.90
        assert!((savings - 0.90).abs() < 1e-6, "savings={savings}");

        assert_eq!(default_context_window("gemini-4-neon"), 1_000_000);
        assert_eq!(default_context_window("gpt-6.2-sol"), 400_000);
        assert_eq!(default_context_window("claude-sonnet-4"), 200_000);
    }

    #[test]
    fn extracts_openai_gemini_anthropic_and_codex_usage_without_double_counting() {
        // OpenAI Responses API: input_tokens includes cached_tokens
        let openai = json!({
            "response": {
                "model": "gpt-6.2-sol",
                "usage": {
                    "input_tokens": 10_000,
                    "input_tokens_details": { "cached_tokens": 7_500 },
                    "output_tokens": 1_200,
                    "output_tokens_details": { "reasoning_tokens": 400 }
                }
            }
        });
        let u1 = extract_usage_from_json(&openai).expect("openai usage");
        assert_eq!(u1.input_tokens, 2_500);
        assert_eq!(u1.cache_read_tokens, 7_500);
        assert_eq!(u1.total_input_tokens(), 10_000);
        assert_eq!(u1.output_tokens, 1_200);
        assert_eq!(u1.thinking_tokens, 400);
        assert_eq!(u1.cache_hit_pct(), Some(75.0));

        // Gemini usageMetadata: promptTokenCount includes cachedContentTokenCount
        let gemini = json!({
            "modelVersion": "gemini-2.5-flash",
            "usageMetadata": {
                "promptTokenCount": 8_000,
                "cachedContentTokenCount": 6_000,
                "candidatesTokenCount": 900,
                "thoughtsTokenCount": 300,
                "totalTokenCount": 9_200
            }
        });
        let u2 = extract_usage_from_json(&gemini).expect("gemini usage");
        assert_eq!(u2.input_tokens, 2_000);
        assert_eq!(u2.cache_read_tokens, 6_000);
        assert_eq!(u2.total_input_tokens(), 8_000);
        assert_eq!(u2.output_tokens, 1_200);
        assert_eq!(u2.thinking_tokens, 300);

        // Anthropic: input_tokens is uncached only
        let claude = json!({
            "model": "claude-sonnet-4",
            "usage": {
                "input_tokens": 1_500,
                "cache_read_input_tokens": 8_000,
                "cache_creation_input_tokens": 500,
                "output_tokens": 600
            }
        });
        let u3 = extract_usage_from_json(&claude).expect("claude usage");
        assert_eq!(u3.input_tokens, 1_500);
        assert_eq!(u3.cache_read_tokens, 8_000);
        assert_eq!(u3.cache_write_tokens, 500);
        assert_eq!(u3.total_input_tokens(), 10_000);
        assert_eq!(u3.cache_hit_pct(), Some(80.0));
    }

    #[test]
    fn builds_dashboard_snapshot_with_filters_heatmap_and_kv_cache_metrics() {
        let now = DateTime::parse_from_rfc3339("2026-11-30T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        let task = TaskNode {
            id: "task-1".to_string(),
            workspace_id: "ws-1".to_string(),
            title: "Optimize KV-cache dashboard".to_string(),
            description: "Desc".to_string(),
            status: TaskStatus::Done,
            priority: 10,
            isolation_mode: IsolationMode::GitWorktree,
            approval_policy: ApprovalPolicy::None,
            discovery_policy: DiscoveryPolicy::default(),
            write_scope: vec![],
            read_scope: vec![],
            context_doc_ids: vec![],
            assigned_agent_id: None,
            preferred_provider: Some(AgentProvider::Antigravity),
            created_by_type: TaskAuthorType::Human,
            created_by_id: "human_director".to_string(),
            parent_task_id: None,
            kanban_column: "done".to_string(),
            position_x: 0.0,
            position_y: 0.0,
            version: 1,
            metadata: json!({}),
            created_at: now,
            updated_at: now,
        };

        let docs = vec![MasterContextDoc {
            id: "doc-1".to_string(),
            workspace_id: "ws-1".to_string(),
            slug: "arch".to_string(),
            title: "Architecture".to_string(),
            content: "x".repeat(400),
            version: 1,
            pinned: true,
            tags: vec![],
            updated_by: "human".to_string(),
            created_at: now,
            updated_at: now,
        }];

        let rec1 = LlmUsageRecord {
            id: "u1".to_string(),
            workspace_id: "ws-1".to_string(),
            run_id: Some("run-1".to_string()),
            task_id: Some("task-1".to_string()),
            step_id: None,
            agent_id: Some("agent-1".to_string()),
            provider: AgentProvider::Antigravity,
            transport: AgentTransport::AntigravityConversation,
            model: "gemini-4-neon".to_string(),
            phase: "executing".to_string(),
            input_tokens: 2_000,
            cache_read_tokens: 8_000,
            cache_write_tokens: 0,
            output_tokens: 1_000,
            thinking_tokens: 300,
            context_window: Some(1_000_000),
            context_used_tokens: Some(11_000),
            ttft_ms: Some(450),
            streaming_ms: Some(2_000),
            duration_ms: 3_000,
            tool_calls_count: 4,
            tool_exec_ms: 400,
            cost_usd: None,
            cache_savings_usd: None,
            estimated: false,
            metadata: json!({}),
            created_at: now,
        };

        let rec2 = LlmUsageRecord {
            id: "u2".to_string(),
            workspace_id: "ws-1".to_string(),
            run_id: None,
            task_id: Some("task-1".to_string()),
            step_id: None,
            agent_id: Some("agent-2".to_string()),
            provider: AgentProvider::Codex,
            transport: AgentTransport::CodexApi,
            model: "gpt-6.2-sol".to_string(),
            phase: "decomposing".to_string(),
            input_tokens: 5_000,
            cache_read_tokens: 5_000,
            cache_write_tokens: 0,
            output_tokens: 1_000,
            thinking_tokens: 200,
            context_window: Some(400_000),
            context_used_tokens: Some(11_000),
            ttft_ms: Some(550),
            streaming_ms: Some(2_000),
            duration_ms: 3_000,
            tool_calls_count: 1,
            tool_exec_ms: 100,
            cost_usd: None,
            cache_savings_usd: None,
            estimated: false,
            metadata: json!({}),
            created_at: now - ChronoDuration::days(10),
        };

        let audit = vec![AuditEvent {
            seq: 1,
            id: "a1".to_string(),
            workspace_id: "ws-1".to_string(),
            run_id: Some("run-1".to_string()),
            task_id: Some("task-1".to_string()),
            agent_id: Some("agent-1".to_string()),
            event_type: "runtime.tool_call".to_string(),
            actor: "agent:1".to_string(),
            payload: json!({ "tool_name": "read_file" }),
            created_at: now,
        }];

        let snap = build_dashboard_snapshot(
            "ws-1",
            &[rec1.clone(), rec2.clone()],
            &[task.clone()],
            &[],
            &docs,
            &audit,
            &DashboardQueryOptions {
                range: "30d".to_string(),
                now: Some(now),
                ..Default::default()
            },
        );

        assert_eq!(snap.kpis.total_calls, 2);
        assert_eq!(snap.kpis.total_tokens, 22_000);
        assert_eq!(snap.kpis.cache_read_tokens, 13_000);
        assert_eq!(snap.kpis.total_input_tokens, 20_000);
        assert_eq!(snap.kpis.cache_hit_pct, Some(65.0));
        assert_eq!(snap.activity_heatmap.len(), 84);
        assert_eq!(snap.daily_series.len(), 30);
        assert_eq!(snap.model_usage.len(), 2);
        assert_eq!(snap.provider_usage.len(), 2);
        assert_eq!(snap.tool_calls_rank[0].name, "read_file");
        assert!(snap.kpis.pinned_docs_tokens >= 100);
        assert_eq!(snap.sessions.len(), 1);
        assert_eq!(snap.sessions[0].kind, "task");
        assert_eq!(snap.sessions[0].calls, 2);

        // Today filter excludes rec2 (10 days ago)
        let today_snap = build_dashboard_snapshot(
            "ws-1",
            &[rec1, rec2],
            &[task],
            &[],
            &docs,
            &audit,
            &DashboardQueryOptions {
                range: "today".to_string(),
                now: Some(now),
                ..Default::default()
            },
        );
        assert_eq!(today_snap.kpis.total_calls, 1);
        assert_eq!(today_snap.kpis.cache_hit_pct, Some(80.0));
        assert_eq!(today_snap.daily_series.len(), 1);
    }
}
