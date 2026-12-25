//! Token consumption, KV-cache telemetry, pricing estimation, and Dashboard aggregation.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Datelike, Duration as ChronoDuration, NaiveDate, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::context::estimate_tokens;
use crate::model::{AgentProvider, AgentTransport, AuditEvent, MasterContextDoc, RunStatus, TaskNode, TaskStatus, WorkflowRun};
use crate::utils::{lokiro_dto, read_first_nonempty_json_str, trim_nonempty};

lokiro_dto!(
    /// Normalized per-call LLM token, KV-cache, context window, and timing telemetry.
    [Default] struct LlmUsageStats {
        ?model: String, @input_tokens: u64, @cache_read_tokens: u64, @cache_write_tokens: u64, @output_tokens: u64, @thinking_tokens: u64,
        ?context_window: u64, ?context_used_tokens: u64, ?ttft_ms: u64, ?streaming_ms: u64, @duration_ms: u64, @tool_calls_count: u64, @tool_exec_ms: u64, @estimated: bool,
    }
);
lokiro_dto!(
    /// Persisted telemetry record for a single runtime/LLM execution or MCP-reported usage event.
    struct LlmUsageRecord {
        id: String, workspace_id: String, ?run_id: String, ?task_id: String, ?step_id: String, ?agent_id: String,
        provider: AgentProvider, transport: AgentTransport, model: String, phase: String,
        input_tokens: u64, cache_read_tokens: u64, cache_write_tokens: u64, output_tokens: u64, thinking_tokens: u64,
        ?context_window: u64, ?context_used_tokens: u64, ?ttft_ms: u64, ?streaming_ms: u64,
        duration_ms: u64, tool_calls_count: u64, tool_exec_ms: u64, ?cost_usd: f64, ?cache_savings_usd: f64,
        estimated: bool, @metadata: Value, created_at: DateTime<Utc>,
    }
);

macro_rules! impl_usage_token_methods {
    ($($ty:ty),+ $(,)?) => {$(
        impl $ty {
            pub fn total_input_tokens(&self) -> u64 { self.input_tokens.saturating_add(self.cache_read_tokens).saturating_add(self.cache_write_tokens) }
            pub fn total_tokens(&self) -> u64 { self.total_input_tokens().saturating_add(self.output_tokens) }
            pub fn response_tokens(&self) -> u64 { self.output_tokens.saturating_sub(self.thinking_tokens) }
            pub fn cache_hit_pct(&self) -> Option<f64> { pct_opt(self.cache_read_tokens, self.total_input_tokens()) }
        }
    )+};
}
impl_usage_token_methods!(LlmUsageStats, LlmUsageRecord);

lokiro_dto!([Eq] struct DashboardDateRange { range: String, start_date: String, end_date: String, ?date_filter: String, });
lokiro_dto!(struct DashboardKpis {
    total_calls: u64, total_runs: u64, active_runs: u64, total_tasks: u64, completed_tasks: u64, total_tokens: u64,
    total_input_tokens: u64, uncached_input_tokens: u64, cache_read_tokens: u64, cache_write_tokens: u64, output_tokens: u64,
    thinking_tokens: u64, response_tokens: u64, ?cache_hit_pct: f64, cache_hit_calls: u64, evaluated_cache_calls: u64,
    ?total_cost_usd: f64, ?cache_savings_usd: f64, priced_calls: u64, total_tool_calls: u64, tool_exec_sec: f64,
    active_duration_sec: f64, ?avg_ttft_ms: f64, ?avg_output_tps: f64, master_context_tokens: u64, master_context_docs_count: u64, pinned_docs_tokens: u64,
});
lokiro_dto!(struct DailyUsagePoint {
    date: String, total_tokens: u64, uncached_input_tokens: u64, cache_read_tokens: u64, cache_write_tokens: u64, output_tokens: u64,
    ?cache_hit_pct: f64, cost_usd: f64, cache_savings_usd: f64, priced_calls: u64, call_count: u64,
});
lokiro_dto!(struct HeatmapCell { date: String, day_of_week: u32, calls: u64, total_tokens: u64, ?cache_hit_pct: f64, level_calls: u8, level_tokens: u8, });
lokiro_dto!(struct ModelUsageSummary {
    model: String, provider: AgentProvider, total_tokens: u64, total_input_tokens: u64, uncached_input_tokens: u64,
    cache_read_tokens: u64, cache_write_tokens: u64, output_tokens: u64, thinking_tokens: u64, call_count: u64,
    ?cache_hit_pct: f64, share_pct: f64, ?cost_usd: f64, ?cache_savings_usd: f64, priced: bool, ?avg_ttft_ms: f64, ?avg_tps: f64,
});
lokiro_dto!(struct TokenBreakdownItem { key: String, label: String, color: String, tokens: u64, pct: f64, });
lokiro_dto!(struct TimingBreakdownItem { key: String, label: String, color: String, sec: f64, pct: f64, count: u64, });
lokiro_dto!(struct TimingBreakdown { total_sec: f64, ?avg_output_tps: f64, ?avg_ttft_ms: f64, items: Vec<TimingBreakdownItem>, });
lokiro_dto!(struct RankedMetricItem { name: String, count: u64, ?secondary_value: f64, ?detail: String, });
lokiro_dto!(struct ProviderUsageSummary { provider: AgentProvider, total_tokens: u64, cache_read_tokens: u64, total_input_tokens: u64, ?cache_hit_pct: f64, call_count: u64, ?cost_usd: f64, priced: bool, });
lokiro_dto!(struct TaskUsageSummary { task_id: String, task_title: String, ?status: TaskStatus, total_tokens: u64, ?cache_hit_pct: f64, call_count: u64, ?cost_usd: f64, priced: bool, });
lokiro_dto!(struct TelemetryRecentCall {
    id: String, model: String, provider: AgentProvider, phase: String, total_input_tokens: u64, uncached_input_tokens: u64,
    cache_read_tokens: u64, cache_write_tokens: u64, output_tokens: u64, thinking_tokens: u64, ?cache_hit_pct: f64,
    ?ttft_ms: u64, duration_ms: u64, ?tps: f64, ?cost_usd: f64, estimated: bool, created_at: DateTime<Utc>,
});
lokiro_dto!(struct TelemetrySessionSummary {
    id: String, kind: String, title: String, ?run_id: String, ?task_id: String, provider: AgentProvider, model: String, status: String,
    calls: u64, steps_count: u64, total_tokens: u64, total_input_tokens: u64, uncached_input_tokens: u64, cache_read_tokens: u64,
    cache_write_tokens: u64, output_tokens: u64, thinking_tokens: u64, ?cache_hit_pct: f64, ?latest_cache_hit_pct: f64,
    ?context_window: u64, ?context_used_tokens: u64, ?context_pct: f64, ?cost_usd: f64, ?cache_savings_usd: f64,
    priced: bool, duration_sec: f64, ?avg_ttft_ms: f64, ?avg_tps: f64, last_activity_at: DateTime<Utc>, date_key: String,
    @models: Vec<ModelUsageSummary>, @recent_calls: Vec<TelemetryRecentCall>,
});

pub const CONTEXT_SPIKE_DELTA_THRESHOLD: u64 = 12_000;
pub const CACHE_IDLE_TTL_GAP_SECONDS: i64 = 240;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum CacheDropReason { ModelSwitch, IdleTtlGap, PrefixInvalidation }
impl CacheDropReason {
    pub const fn as_str(self) -> &'static str {
        match self { Self::ModelSwitch => "model_switch", Self::IdleTtlGap => "idle_ttl_gap", Self::PrefixInvalidation => "prefix_invalidation" }
    }
}

lokiro_dto!([Default, Eq] struct CacheDropBreakdown {
    model_switch_drops: u64, model_switch_wasted_tokens: u64, idle_ttl_gap_drops: u64, idle_ttl_gap_wasted_tokens: u64,
    prefix_invalidation_drops: u64, prefix_invalidation_wasted_tokens: u64, total_drops: u64, total_wasted_tokens: u64,
});
impl CacheDropBreakdown {
    fn record(&mut self, reason: CacheDropReason, wasted: u64) {
        self.total_drops += 1;
        sat_add(&mut self.total_wasted_tokens, wasted);
        let (drops, tokens) = match reason {
            CacheDropReason::ModelSwitch => (&mut self.model_switch_drops, &mut self.model_switch_wasted_tokens),
            CacheDropReason::IdleTtlGap => (&mut self.idle_ttl_gap_drops, &mut self.idle_ttl_gap_wasted_tokens),
            CacheDropReason::PrefixInvalidation => (&mut self.prefix_invalidation_drops, &mut self.prefix_invalidation_wasted_tokens),
        };
        *drops += 1;
        sat_add(tokens, wasted);
    }
}

lokiro_dto!([Eq] struct ContextPatternHotspot { kind: String, pattern: String, occurrences: u64, tokens_impact: u64, });
lokiro_dto!([Eq] struct ContextOptimizationRecommendation { code: String, severity: String, title: String, detail: String, estimated_recoverable_tokens: u64, });
lokiro_dto!([Default] struct ContextCacheDiagnostics {
    analyzed_sessions: u64, analyzed_turns: u64, total_input_tokens: u64, total_uncached_input_tokens: u64,
    cold_start_uncached_tokens: u64, mid_session_drop_uncached_tokens: u64, steady_delta_uncached_tokens: u64,
    ?mid_session_drop_share_pct: f64, cache_drops: CacheDropBreakdown, peak_context_tokens: u64, ?peak_context_session_id: String,
    single_turn_spike_count: u64, single_turn_spike_threshold: u64, max_single_turn_delta: u64,
    @repeated_patterns: Vec<ContextPatternHotspot>, @recommendations: Vec<ContextOptimizationRecommendation>,
});
lokiro_dto!(struct DashboardSnapshot {
    workspace_id: String, generated_at: DateTime<Utc>, date_range: DashboardDateRange, kpis: DashboardKpis,
    @daily_series: Vec<DailyUsagePoint>, @activity_heatmap: Vec<HeatmapCell>, @model_usage: Vec<ModelUsageSummary>,
    @token_breakdown: Vec<TokenBreakdownItem>, timing_breakdown: TimingBreakdown, @provider_usage: Vec<ProviderUsageSummary>,
    @tool_calls_rank: Vec<RankedMetricItem>, @task_usage_rank: Vec<RankedMetricItem>, @sessions: Vec<TelemetrySessionSummary>,
    ?context_diagnostics: ContextCacheDiagnostics,
});

#[derive(Debug, Clone, Default)]
pub struct DashboardQueryOptions {
    pub range: String, pub date_filter: Option<String>, pub provider_filter: Option<AgentProvider>,
    pub run_id_filter: Option<String>, pub now: Option<DateTime<Utc>>,
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelPricingTier {
    pub id: &'static str, pub input_per_1m: f64, pub cache_read_per_1m: f64, pub cache_write_per_1m: f64, pub output_per_1m: f64,
}

const fn tier(id: &'static str, input_per_1m: f64, cache_read_per_1m: f64, cache_write_per_1m: f64, output_per_1m: f64) -> ModelPricingTier {
    ModelPricingTier { id, input_per_1m, cache_read_per_1m, cache_write_per_1m, output_per_1m }
}
fn sat_add(dst: &mut u64, v: u64) { *dst = dst.saturating_add(v); }
fn contains_any(s: &str, needles: &[&str]) -> bool { needles.iter().any(|n| s.contains(n)) }
fn starts_with_any(s: &str, prefixes: &[&str]) -> bool { prefixes.iter().any(|p| s.starts_with(p)) }

pub fn lookup_model_pricing(model: &str) -> Option<ModelPricingTier> {
    let m = model.trim().to_ascii_lowercase();
    if m.is_empty() { return None; }
    Some(match m.as_str() {
        _ if (m.contains("claude") && m.contains("opus")) || contains_any(&m, &["opus-4", "opus-5"]) => tier("claude-opus", 15.0, 1.5, 18.75, 75.0),
        _ if (m.contains("claude") && m.contains("sonnet")) || m.contains("sonnet-") => tier("claude-sonnet", 3.0, 0.3, 3.75, 15.0),
        _ if m.contains("haiku") => tier("claude-haiku", 0.8, 0.08, 1.0, 4.0),
        s if m.contains("neon") || (m.contains("gemini") && m.contains("pro")) || s == "pro" => tier("gemini-4-neon", 1.25, 0.125, 1.5625, 10.0),
        _ if m.contains("carbon") => tier("gemini-4-carbon", 0.6, 0.06, 0.75, 5.0),
        _ if m.contains("argon") => tier("gemini-4-argon", 0.25, 0.025, 0.3125, 2.0),
        _ if m.contains("hydrogen") => tier("gemini-4-hydrogen", 2.0, 0.2, 2.5, 12.0),
        s if (m.contains("gemini") && m.contains("flash")) || contains_any(&m, &["gemini-3", "gemini-2.5"]) || matches!(s, "flash" | "flash_lite") => tier("gemini-flash", 0.3, 0.03, 0.375, 2.5),
        _ if m.contains("gpt-oss") => tier("gpt-oss", 0.2, 0.05, 0.2, 0.8),
        _ if m.contains("gpt-4.1") => tier("gpt-4.1", 2.0, 0.5, 2.0, 8.0),
        _ if contains_any(&m, &["codex", "gpt-6", "gpt-5"]) => tier("gpt-6-codex", 2.5, 0.25, 2.5, 15.0),
        _ if m.contains("gpt-4") => tier("gpt-4o", 2.5, 1.25, 2.5, 10.0),
        _ if starts_with_any(&m, &["o1", "o3", "o4"]) => tier("openai-reasoning", 1.1, 0.275, 1.1, 4.4),
        _ => return None,
    })
}

pub fn estimate_usage_cost(model: &str, input_tokens: u64, cache_read_tokens: u64, cache_write_tokens: u64, output_tokens: u64) -> (Option<f64>, Option<f64>) {
    let Some(t) = lookup_model_pricing(model) else { return (None, None); };
    let cost = (input_tokens as f64 * t.input_per_1m + cache_read_tokens as f64 * t.cache_read_per_1m
        + cache_write_tokens as f64 * t.cache_write_per_1m + output_tokens as f64 * t.output_per_1m) / 1_000_000.0;
    let savings = if cache_read_tokens > 0 && t.input_per_1m > t.cache_read_per_1m { (cache_read_tokens as f64 * (t.input_per_1m - t.cache_read_per_1m)) / 1_000_000.0 } else { 0.0 };
    (Some(round_usd(cost)), Some(round_usd(savings)))
}

pub fn default_context_window(model: &str) -> u64 {
    let m = model.trim().to_ascii_lowercase();
    if contains_any(&m, &["gemini", "neon", "carbon", "argon", "hydrogen", "gpt-4.1"]) || matches!(m.as_str(), "pro" | "flash" | "flash_lite") { 1_000_000 }
    else if contains_any(&m, &["codex", "gpt-5", "gpt-6"]) { 400_000 }
    else if contains_any(&m, &["claude", "opus", "sonnet", "haiku"]) || starts_with_any(&m, &["o1", "o3", "o4"]) { 200_000 }
    else { 128_000 }
}

fn first_u64(obj: &Value, keys: &[&str]) -> u64 { keys.iter().find_map(|k| obj.get(*k).and_then(Value::as_u64)).unwrap_or(0) }
fn nested_or_flat_u64(obj: &Value, parents: &[&str], child: &str, fallback: &[&str]) -> u64 {
    parents.iter().find_map(|p| obj.get(*p).and_then(|d| d.get(child)).and_then(Value::as_u64)).unwrap_or_else(|| first_u64(obj, fallback))
}

pub fn extract_usage_from_json(val: &Value) -> Option<LlmUsageStats> {
    if val.is_null() { return None; }
    let model = read_first_nonempty_json_str(val, &["model", "effective_model", "modelVersion"])
        .or_else(|| val.get("response").and_then(|r| read_first_nonempty_json_str(r, &["model"])));
    let make = |input: u64, cr: u64, cw: u64, out: u64, think: u64, ctx_win: Option<u64>, ctx_in: u64| LlmUsageStats {
        model: model.clone(), input_tokens: input, cache_read_tokens: cr, cache_write_tokens: cw, output_tokens: out,
        thinking_tokens: think, context_window: ctx_win, context_used_tokens: Some(ctx_in.saturating_add(out)), ..Default::default()
    };

    if let Some(meta) = val.get("usageMetadata").or_else(|| val.get("usage_metadata")) {
        let (prompt, cr) = (first_u64(meta, &["promptTokenCount"]), first_u64(meta, &["cachedContentTokenCount"]));
        let (thoughts, cand, total) = (first_u64(meta, &["thoughtsTokenCount"]), first_u64(meta, &["candidatesTokenCount"]), first_u64(meta, &["totalTokenCount"]));
        let out = if cand > 0 { if total >= prompt + cand + thoughts && thoughts > 0 { cand.saturating_add(thoughts) } else { cand } } else { total.saturating_sub(prompt) };
        if prompt > 0 || out > 0 || cr > 0 { return Some(make(prompt.saturating_sub(cr), cr, 0, out, thoughts, None, prompt)); }
    }

    const PATHS: &[&[&str]] = &[&["response", "usage"], &["usage"], &["tokenUsage"], &["conversation", "state", "usage"]];
    let usage = PATHS.iter().find_map(|p| p.iter().try_fold(val, |cur, k| cur.get(*k))).filter(|v| v.is_object())?;
    const ANTHROPIC_KEYS: &[&str] = &["cache_read_input_tokens", "cache_creation_input_tokens", "cacheReadTokens", "cacheWriteTokens", "cacheWriteInputTokens"];
    if ANTHROPIC_KEYS.iter().any(|k| usage.get(*k).is_some()) {
        let (inp, cr) = (first_u64(usage, &["input_tokens", "inputTokens"]), first_u64(usage, &["cache_read_input_tokens", "cacheReadTokens"]));
        let cw = first_u64(usage, &["cache_creation_input_tokens", "cacheWriteTokens", "cacheWriteInputTokens"]);
        let (out, think) = (first_u64(usage, &["output_tokens", "outputTokens"]), first_u64(usage, &["thinking_output_tokens", "thinkingOutputTokens"]));
        let total_in = inp.saturating_add(cr).saturating_add(cw);
        if total_in > 0 || out > 0 { return Some(make(inp, cr, cw, out, think, None, total_in)); }
    }

    let total_in = first_u64(usage, &["input_tokens", "prompt_tokens", "inputTokens"]);
    let cr = nested_or_flat_u64(usage, &["input_tokens_details", "prompt_tokens_details"], "cached_tokens", &["cached_input_tokens", "cachedInputTokens"]);
    let out = first_u64(usage, &["output_tokens", "completion_tokens", "outputTokens"]);
    let think = nested_or_flat_u64(usage, &["output_tokens_details", "completion_tokens_details"], "reasoning_tokens", &["reasoning_output_tokens", "reasoningOutputTokens"]);
    if total_in == 0 && out == 0 && cr == 0 { return None; }
    let ctx_win = usage.get("model_context_window").or_else(|| usage.get("context_window")).and_then(Value::as_u64);
    Some(make(total_in.saturating_sub(cr), cr, 0, out, think, ctx_win, total_in))
}

#[derive(Default)]
struct UsageAcc {
    provider: Option<AgentProvider>, total_tokens: u64, total_input: u64, uncached: u64, cache_read: u64, cache_write: u64,
    output: u64, thinking: u64, call_count: u64, cost_usd: f64, cache_savings_usd: f64, priced_calls: u64, duration_ms: u64,
    ttft_sum_ms: u64, ttft_count: u64, stream_ms: u64, stream_out: u64,
}
impl UsageAcc {
    fn add(&mut self, r: &LlmUsageRecord, cost: Option<f64>, savings: Option<f64>, eff_st_ms: Option<u64>) {
        self.provider.get_or_insert(r.provider);
        sat_add(&mut self.total_tokens, r.total_tokens()); sat_add(&mut self.total_input, r.total_input_tokens());
        sat_add(&mut self.uncached, r.input_tokens); sat_add(&mut self.cache_read, r.cache_read_tokens);
        sat_add(&mut self.cache_write, r.cache_write_tokens); sat_add(&mut self.output, r.output_tokens);
        sat_add(&mut self.thinking, r.thinking_tokens); sat_add(&mut self.duration_ms, r.duration_ms);
        self.call_count += 1;
        if let Some(c) = cost { self.cost_usd += c; self.priced_calls += 1; }
        if let Some(s) = savings { self.cache_savings_usd += s; }
        if let Some(ttft) = r.ttft_ms { sat_add(&mut self.ttft_sum_ms, ttft); self.ttft_count += 1; }
        if let Some(st_ms) = eff_st_ms && st_ms > 0 && r.output_tokens > 0 { sat_add(&mut self.stream_ms, st_ms); sat_add(&mut self.stream_out, r.output_tokens); }
    }
    fn priced(&self) -> bool { self.priced_calls > 0 }
    fn cache_hit_pct(&self) -> Option<f64> { pct_opt(self.cache_read, self.total_input) }
    fn cost_opt(&self) -> Option<f64> { self.priced().then(|| round_usd(self.cost_usd)) }
    fn savings_opt(&self) -> Option<f64> { self.priced().then(|| round_usd(self.cache_savings_usd)) }
    fn avg_ttft_ms(&self) -> Option<f64> { (self.ttft_count > 0).then(|| round_pct(self.ttft_sum_ms as f64 / self.ttft_count as f64)) }
    fn avg_tps(&self) -> Option<f64> { (self.stream_ms > 0 && self.stream_out > 0).then(|| round_pct(self.stream_out as f64 / (self.stream_ms as f64 / 1000.0))) }
    fn into_model_summary(self, model: String, grand_total: u64, fallback_provider: AgentProvider, include_timing: bool) -> ModelUsageSummary {
        let (cache_hit_pct, cost_usd, cache_savings_usd, priced) = (self.cache_hit_pct(), self.cost_opt(), self.savings_opt(), self.priced());
        let (avg_ttft_ms, avg_tps) = if include_timing { (self.avg_ttft_ms(), self.avg_tps()) } else { (None, None) };
        ModelUsageSummary {
            model, provider: self.provider.unwrap_or(fallback_provider), total_tokens: self.total_tokens, total_input_tokens: self.total_input,
            uncached_input_tokens: self.uncached, cache_read_tokens: self.cache_read, cache_write_tokens: self.cache_write, output_tokens: self.output,
            thinking_tokens: self.thinking, call_count: self.call_count, cache_hit_pct, share_pct: pct_of(self.total_tokens as f64, grand_total as f64),
            cost_usd, cache_savings_usd, priced, avg_ttft_ms, avg_tps,
        }
    }
}

fn effective_streaming_ms(r: &LlmUsageRecord) -> Option<u64> {
    r.streaming_ms.filter(|&ms| ms > 0).or_else(|| (r.duration_ms > 0).then(|| r.duration_ms.saturating_sub(r.ttft_ms.unwrap_or(0)).max(1)))
}
fn record_cost_and_savings(r: &LlmUsageRecord) -> (Option<f64>, Option<f64>) {
    if r.cost_usd.is_some() && r.cache_savings_usd.is_some() { return (r.cost_usd, r.cache_savings_usd); }
    let (est_cost, est_sav) = estimate_usage_cost(&r.model, r.input_tokens, r.cache_read_tokens, r.cache_write_tokens, r.output_tokens);
    (r.cost_usd.or(est_cost), r.cache_savings_usd.or(est_sav))
}
fn extract_tool_names(meta: &Value) -> impl Iterator<Item = &str> {
    meta.get("tool_names").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}
fn fmt_date(d: NaiveDate) -> String { d.format("%Y-%m-%d").to_string() }
fn ms_to_sec(ms: u64) -> f64 { round_pct(ms as f64 / 1000.0) }
fn pct_of(val: f64, total: f64) -> f64 { if total > 0.0 { round_pct(val / total * 100.0) } else { 0.0 } }
fn pct_opt(num: u64, den: u64) -> Option<f64> { (den > 0).then(|| round_pct(num as f64 / den as f64 * 100.0)) }

type SessionUsageGroup<'a> = Vec<(&'a LlmUsageRecord, Option<f64>, Option<f64>)>;
type PatternAcc = HashMap<(String, String), (u64, u64)>;

pub fn build_dashboard_snapshot(
    workspace_id: &str, records: &[LlmUsageRecord], tasks: &[TaskNode], runs: &[WorkflowRun],
    docs: &[MasterContextDoc], audit_events: &[AuditEvent], options: &DashboardQueryOptions,
) -> DashboardSnapshot {
    let now = options.now.unwrap_or_else(Utc::now);
    let (today, today_key) = (now.date_naive(), fmt_date(now.date_naive()));
    let range = match options.range.trim() { r @ ("today" | "7d" | "30d" | "all") => r.to_string(), _ => "30d".to_string() };
    let parsed_df = trim_nonempty(options.date_filter.as_deref()).and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok().map(|d| (s.to_string(), d)));
    let (date_filter, date_filter_naive) = (parsed_df.as_ref().map(|(s, _)| s.clone()), parsed_df.as_ref().map(|(_, d)| *d));
    let earliest_date = records.iter().map(|r| r.created_at.date_naive()).min();
    let start_date_naive = match range.as_str() { "today" => Some(today), "7d" => Some(today - ChronoDuration::days(6)), "30d" => Some(today - ChronoDuration::days(29)), _ => earliest_date };
    let effective_start = date_filter.clone().or_else(|| start_date_naive.map(fmt_date)).unwrap_or_else(|| today_key.clone());
    let effective_end = date_filter.clone().unwrap_or(today_key);
    let in_date_window = |d: NaiveDate| date_filter_naive.map_or_else(|| start_date_naive.is_none_or(|sd| d >= sd) && d <= today, |df| d == df);

    // 1. 84-day Activity Heatmap & record filtering
    let hm_start = today - ChronoDuration::days(83);
    let mut hm: BTreeMap<NaiveDate, (u64, u64, u64, u64)> = (0..84).map(|i| (hm_start + ChronoDuration::days(i), (0, 0, 0, 0))).collect();
    let mut scoped_records: Vec<&LlmUsageRecord> = Vec::new();
    for r in records {
        if options.provider_filter.is_some_and(|p| r.provider != p) || options.run_id_filter.as_deref().is_some_and(|rid| r.run_id.as_deref() != Some(rid)) { continue; }
        let d = r.created_at.date_naive();
        if let Some(e) = hm.get_mut(&d) { e.0 += 1; sat_add(&mut e.1, r.total_tokens()); sat_add(&mut e.2, r.cache_read_tokens); sat_add(&mut e.3, r.total_input_tokens()); }
        if in_date_window(d) { scoped_records.push(r); }
    }
    let (max_hm_calls, max_hm_tokens) = (hm.values().map(|v| v.0).max().unwrap_or(0), hm.values().map(|v| v.1).max().unwrap_or(0));
    let activity_heatmap: Vec<HeatmapCell> = hm.into_iter().map(|(d, (calls, tok, cr, tin))| HeatmapCell {
        date: fmt_date(d), day_of_week: d.weekday().num_days_from_sunday(), calls, total_tokens: tok,
        cache_hit_pct: pct_opt(cr, tin), level_calls: compute_heat_level(calls, max_hm_calls), level_tokens: compute_heat_level(tok, max_hm_tokens),
    }).collect();
    scoped_records.sort_by_key(|a| Reverse(a.created_at));

    // 2. Single-pass accumulation across KPIs, Daily, Model, Provider, Task, and Sessions
    let (mut kpi, mut cache_hit_calls, mut evaluated_cache_calls, mut total_tool_calls, mut tool_exec_ms) = (UsageAcc::default(), 0u64, 0u64, 0u64, 0u64);
    let (mut daily_acc, mut model_acc, mut provider_acc, mut task_acc) = (HashMap::<NaiveDate, UsageAcc>::new(), HashMap::<String, UsageAcc>::new(), HashMap::<AgentProvider, UsageAcc>::new(), HashMap::<String, UsageAcc>::new());
    let mut session_groups: HashMap<String, SessionUsageGroup<'_>> = HashMap::new();
    for &r in &scoped_records {
        let ((cost, sav), eff_st) = (record_cost_and_savings(r), effective_streaming_ms(r));
        kpi.add(r, cost, sav, eff_st);
        if r.total_input_tokens() > 0 { evaluated_cache_calls += 1; if r.cache_read_tokens > 0 { cache_hit_calls += 1; } }
        sat_add(&mut total_tool_calls, r.tool_calls_count); sat_add(&mut tool_exec_ms, r.tool_exec_ms);
        daily_acc.entry(r.created_at.date_naive()).or_default().add(r, cost, sav, eff_st);
        model_acc.entry(trim_nonempty(Some(&r.model)).unwrap_or("unknown").to_string()).or_default().add(r, cost, sav, eff_st);
        provider_acc.entry(r.provider).or_default().add(r, cost, sav, eff_st);
        if let Some(ref tid) = r.task_id { task_acc.entry(tid.clone()).or_default().add(r, cost, sav, eff_st); }
        let skey = r.task_id.as_deref().map(|t| format!("task:{t}")).or_else(|| r.run_id.as_deref().map(|id| format!("run:{id}"))).unwrap_or_else(|| format!("call:{}", r.id));
        session_groups.entry(skey).or_default().push((r, cost, sav));
    }

    // 3. Daily series
    let chart_end = date_filter_naive.unwrap_or(today);
    let chart_days: i64 = if date_filter_naive.is_some() { if range == "today" { 1 } else { 7 } } else {
        match range.as_str() { "today" => 1, "7d" => 7, "30d" => 30, _ => earliest_date.filter(|ed| *ed <= today).map(|ed| ((today - ed).num_days() + 1).clamp(7, 60)).unwrap_or(30) }
    };
    let empty_acc = UsageAcc::default();
    let daily_series: Vec<DailyUsagePoint> = (0..chart_days).rev().map(|i| {
        let day = chart_end - ChronoDuration::days(i);
        let a = daily_acc.get(&day).unwrap_or(&empty_acc);
        DailyUsagePoint {
            date: fmt_date(day), total_tokens: a.total_tokens, uncached_input_tokens: a.uncached, cache_read_tokens: a.cache_read,
            cache_write_tokens: a.cache_write, output_tokens: a.output, cache_hit_pct: a.cache_hit_pct(),
            cost_usd: round_usd(a.cost_usd), cache_savings_usd: round_usd(a.cache_savings_usd), priced_calls: a.priced_calls, call_count: a.call_count,
        }
    }).collect();

    // 4. Model Usage, Breakdowns, Provider Usage
    let mut model_usage: Vec<ModelUsageSummary> = model_acc.into_iter().map(|(m, a)| a.into_model_summary(m, kpi.total_tokens, AgentProvider::Custom, true)).collect();
    model_usage.sort_by(|a, b| b.total_tokens.cmp(&a.total_tokens).then_with(|| b.call_count.cmp(&a.call_count)));

    let response_tokens = kpi.output.saturating_sub(kpi.thinking);
    let token_breakdown = [
        ("cache_read", "KV-Cache 命中读", "#10b981", kpi.cache_read), ("uncached_input", "未缓存新输入", "#3b82f6", kpi.uncached),
        ("cache_write", "KV-Cache 写入", "#a855f7", kpi.cache_write), ("thinking", "模型思考输出", "#ec4899", kpi.thinking), ("response", "模型回复输出", "#f59e0b", response_tokens),
    ].into_iter().map(|(k, l, c, tokens)| TokenBreakdownItem { key: k.into(), label: l.into(), color: c.into(), tokens, pct: pct_of(tokens as f64, kpi.total_tokens as f64) }).collect();

    let total_active_sec = ms_to_sec(kpi.duration_ms);
    let b_wait = ms_to_sec(kpi.ttft_sum_ms).min(total_active_sec);
    let b_stream = ms_to_sec(kpi.stream_ms).min((total_active_sec - b_wait).max(0.0));
    let b_tool = ms_to_sec(tool_exec_ms).min((total_active_sec - b_wait - b_stream).max(0.0));
    let other_sec = round_pct((total_active_sec - b_wait - b_stream - b_tool).max(0.0));
    let (avg_ttft_ms, avg_output_tps) = (kpi.avg_ttft_ms(), kpi.avg_tps());
    let timing_breakdown = TimingBreakdown {
        total_sec: total_active_sec, avg_output_tps, avg_ttft_ms,
        items: [
            ("wait_ttft", "首字等待 (TTFT)", "#3b82f6", b_wait, kpi.ttft_count), ("streaming", "模型生成流式", "#a855f7", b_stream, scoped_records.len() as u64),
            ("tool_exec", "工具与命令执行", "#10b981", b_tool, total_tool_calls), ("other", "调度与上下文开销", "#64748b", other_sec, 0),
        ].into_iter().map(|(k, l, c, sec, count)| TimingBreakdownItem { key: k.into(), label: l.into(), color: c.into(), sec, pct: pct_of(sec, total_active_sec), count }).collect(),
    };
    let mut provider_usage: Vec<ProviderUsageSummary> = provider_acc.into_iter().map(|(provider, a)| ProviderUsageSummary {
        provider, total_tokens: a.total_tokens, cache_read_tokens: a.cache_read, total_input_tokens: a.total_input,
        cache_hit_pct: a.cache_hit_pct(), call_count: a.call_count, cost_usd: a.cost_opt(), priced: a.priced(),
    }).collect();
    provider_usage.sort_by_key(|a| Reverse(a.total_tokens));

    // 5. Tool & Task Rankings
    let (mut tool_counts, mut audit_tool_total) = (HashMap::<String, u64>::new(), 0u64);
    for ev in audit_events.iter().filter(|e| options.run_id_filter.as_deref().is_none_or(|rid| e.run_id.as_deref() == Some(rid)) && in_date_window(e.created_at.date_naive())) {
        let label = if ev.event_type == "runtime.tool_call" { ev.payload.get("tool_name").and_then(Value::as_str).map(ToString::to_string) }
        else if matches!(ev.event_type.as_str(), "task.claimed" | "task.handoff" | "lease.acquired" | "context.patch_proposed" | "discussion.message_posted" | "approval.requested" | "worktree.created") { Some(ev.event_type.clone()) }
        else { None };
        if let Some(name) = label { *tool_counts.entry(name).or_insert(0) += 1; audit_tool_total += 1; }
    }
    for r in &scoped_records { for name in extract_tool_names(&r.metadata) { *tool_counts.entry(name.to_string()).or_insert(0) += 1; } }
    let mut tool_calls_rank: Vec<RankedMetricItem> = tool_counts.into_iter().map(|(name, count)| RankedMetricItem { name, count, secondary_value: None, detail: None }).collect();
    tool_calls_rank.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
    tool_calls_rank.truncate(10);

    let (task_map, run_map): (HashMap<&str, &TaskNode>, HashMap<&str, &WorkflowRun>) = (tasks.iter().map(|t| (t.id.as_str(), t)).collect(), runs.iter().map(|r| (r.id.as_str(), r)).collect());
    let mut task_entries: Vec<(String, UsageAcc)> = task_acc.into_iter().collect();
    task_entries.sort_by_key(|(_, a)| Reverse(a.total_tokens));
    let task_usage_rank = task_entries.into_iter().take(10).map(|(tid, a)| RankedMetricItem {
        name: if let Some(n) = task_map.get(tid.as_str()) { n.title.clone() } else { tid },
        count: a.total_tokens, secondary_value: a.cache_hit_pct(), detail: a.cost_opt().map(|c| format!("${c:.4}")),
    }).collect();

    // 6. Sessions browser
    let mut sessions: Vec<TelemetrySessionSummary> = session_groups.into_iter().map(|(key, mut recs)| {
        recs.sort_by_key(|a| Reverse(a.0.created_at));
        let latest = recs[0].0;
        let (kind, run_id, task_id, title, status, steps_count) = if let Some(ref tid) = latest.task_id {
            let t_opt = task_map.get(tid.as_str()).copied();
            let distinct_runs: HashSet<&str> = recs.iter().filter_map(|(r, _, _)| trim_nonempty(r.run_id.as_deref())).collect();
            ("task", latest.run_id.clone(), Some(tid.clone()), t_opt.map(|t| t.title.clone()).unwrap_or_else(|| format!("Task {}", &tid[..tid.len().min(8)])), t_opt.map_or("done", |t| t.status.as_str()), (distinct_runs.len() as u64).max(1))
        } else if let Some(ref rid) = latest.run_id {
            let run_opt = run_map.get(rid.as_str()).copied();
            let title = run_opt.and_then(|r| r.compiled_plan.entry_task_ids.first()).and_then(|tid| task_map.get(tid.as_str())).map(|t| format!("Run · {}", t.title)).unwrap_or_else(|| format!("Run {}", &rid[..rid.len().min(8)]));
            ("run", Some(rid.clone()), None, title, run_opt.map_or("completed", |r| r.status.as_str()), run_opt.map_or(recs.len() as u64, |r| r.compiled_plan.included_task_ids.len() as u64))
        } else { ("call", None, None, format!("{} ({})", latest.model, latest.phase), "done", 1) };

        let (mut sess, mut s_model_acc, mut recent_calls) = (UsageAcc::default(), HashMap::<String, UsageAcc>::new(), Vec::with_capacity(recs.len().min(25)));
        for (idx, &(r, r_cost, r_sav)) in recs.iter().enumerate() {
            let eff_st = effective_streaming_ms(r);
            sess.add(r, r_cost, r_sav, eff_st);
            s_model_acc.entry(r.model.clone()).or_default().add(r, r_cost, r_sav, eff_st);
            if idx < 25 {
                recent_calls.push(TelemetryRecentCall {
                    id: r.id.clone(), model: r.model.clone(), provider: r.provider, phase: r.phase.clone(), total_input_tokens: r.total_input_tokens(),
                    uncached_input_tokens: r.input_tokens, cache_read_tokens: r.cache_read_tokens, cache_write_tokens: r.cache_write_tokens,
                    output_tokens: r.output_tokens, thinking_tokens: r.thinking_tokens, cache_hit_pct: r.cache_hit_pct(), ttft_ms: r.ttft_ms,
                    duration_ms: r.duration_ms, tps: eff_st.filter(|&ms| ms > 0 && r.output_tokens > 0).map(|ms| round_pct(r.output_tokens as f64 / (ms as f64 / 1000.0))),
                    cost_usd: r_cost.map(round_usd), estimated: r.estimated, created_at: r.created_at,
                });
            }
        }
        let mut s_models: Vec<ModelUsageSummary> = s_model_acc.into_iter().map(|(m, a)| a.into_model_summary(m, sess.total_tokens, latest.provider, false)).collect();
        s_models.sort_by_key(|a| Reverse(a.total_tokens));
        let (ctx_win, ctx_used) = (latest.context_window.or_else(|| Some(default_context_window(&latest.model))), latest.context_used_tokens.or_else(|| Some(latest.total_tokens())));
        let ctx_pct = match (ctx_used, ctx_win) { (Some(u), Some(w)) if w > 0 => Some(round_pct((u as f64 / w as f64 * 100.0).min(100.0))), _ => None };
        TelemetrySessionSummary {
            id: key, kind: kind.into(), title, run_id, task_id, provider: latest.provider, model: latest.model.clone(), status: status.into(),
            calls: recs.len() as u64, steps_count, total_tokens: sess.total_tokens, total_input_tokens: sess.total_input, uncached_input_tokens: sess.uncached,
            cache_read_tokens: sess.cache_read, cache_write_tokens: sess.cache_write, output_tokens: sess.output, thinking_tokens: sess.thinking,
            cache_hit_pct: sess.cache_hit_pct(), latest_cache_hit_pct: latest.cache_hit_pct(), context_window: ctx_win, context_used_tokens: ctx_used,
            context_pct: ctx_pct, cost_usd: sess.cost_opt(), cache_savings_usd: sess.savings_opt(), priced: sess.priced(), duration_sec: ms_to_sec(sess.duration_ms),
            avg_ttft_ms: sess.avg_ttft_ms(), avg_tps: sess.avg_tps(), last_activity_at: latest.created_at, date_key: fmt_date(latest.created_at.date_naive()), models: s_models, recent_calls,
        }
    }).collect();
    sessions.sort_by_key(|a| Reverse(a.last_activity_at));

    let (master_context_tokens, pinned_docs_tokens) = docs.iter().fold((0u64, 0u64), |(tot, pin), d| {
        let dt = (estimate_tokens(&d.title) + estimate_tokens(&d.content)) as u64;
        (tot.saturating_add(dt), if d.pinned { pin.saturating_add(dt) } else { pin })
    });
    let kpis = DashboardKpis {
        total_calls: scoped_records.len() as u64, total_runs: runs.len() as u64,
        active_runs: runs.iter().filter(|r| matches!(r.status, RunStatus::Running | RunStatus::WaitingApproval)).count() as u64,
        total_tasks: tasks.len() as u64, completed_tasks: tasks.iter().filter(|t| t.status == TaskStatus::Done).count() as u64,
        total_tokens: kpi.total_tokens, total_input_tokens: kpi.total_input, uncached_input_tokens: kpi.uncached, cache_read_tokens: kpi.cache_read,
        cache_write_tokens: kpi.cache_write, output_tokens: kpi.output, thinking_tokens: kpi.thinking, response_tokens, cache_hit_pct: kpi.cache_hit_pct(),
        cache_hit_calls, evaluated_cache_calls, total_cost_usd: kpi.cost_opt(), cache_savings_usd: kpi.savings_opt(), priced_calls: kpi.priced_calls,
        total_tool_calls: total_tool_calls.max(audit_tool_total), tool_exec_sec: ms_to_sec(tool_exec_ms), active_duration_sec: total_active_sec,
        avg_ttft_ms, avg_output_tps, master_context_tokens, master_context_docs_count: docs.len() as u64, pinned_docs_tokens,
    };
    DashboardSnapshot {
        workspace_id: workspace_id.to_string(), generated_at: now, date_range: DashboardDateRange { range, start_date: effective_start, end_date: effective_end, date_filter },
        kpis, daily_series, activity_heatmap, model_usage, token_breakdown, timing_breakdown, provider_usage, tool_calls_rank, task_usage_rank, sessions,
        context_diagnostics: Some(analyze_context_cache_diagnostics_refs(&scoped_records, docs)),
    }
}

pub fn analyze_context_cache_diagnostics(records: &[LlmUsageRecord], docs: &[MasterContextDoc]) -> ContextCacheDiagnostics {
    analyze_context_cache_diagnostics_refs(&records.iter().collect::<Vec<_>>(), docs)
}

fn add_hotspot(acc: &mut PatternAcc, kind: &str, pattern: String, impact: u64) {
    let e = acc.entry((kind.to_string(), pattern)).or_insert((0, 0));
    e.0 += 1; sat_add(&mut e.1, impact);
}

fn analyze_context_cache_diagnostics_refs(records: &[&LlmUsageRecord], docs: &[MasterContextDoc]) -> ContextCacheDiagnostics {
    let mut sessions: BTreeMap<String, Vec<&LlmUsageRecord>> = BTreeMap::new();
    for &r in records {
        let key = read_first_nonempty_json_str(&r.metadata, &["conversation_id"]).map(|c| format!("conv:{c}"))
            .or_else(|| trim_nonempty(r.task_id.as_deref()).map(|t| format!("task:{t}")))
            .or_else(|| trim_nonempty(r.run_id.as_deref()).map(|rid| format!("run:{rid}")))
            .unwrap_or_else(|| format!("call:{}", r.id));
        sessions.entry(key).or_default().push(r);
    }

    let mut diag = ContextCacheDiagnostics { analyzed_sessions: sessions.len() as u64, single_turn_spike_threshold: CONTEXT_SPIKE_DELTA_THRESHOLD, ..Default::default() };
    let mut pattern_acc: PatternAcc = HashMap::new();
    for (session_id, mut turns) in sessions {
        turns.sort_by(|a, b| match (a.metadata.get("step_index").and_then(Value::as_u64), b.metadata.get("step_index").and_then(Value::as_u64)) {
            (Some(ia), Some(ib)) => ia.cmp(&ib).then_with(|| a.created_at.cmp(&b.created_at)),
            _ => a.created_at.cmp(&b.created_at),
        }.then_with(|| a.id.cmp(&b.id)));

        for (idx, turn) in turns.iter().enumerate() {
            diag.analyzed_turns += 1;
            let (turn_in, turn_uncached) = (turn.total_input_tokens(), turn.input_tokens);
            sat_add(&mut diag.total_input_tokens, turn_in); sat_add(&mut diag.total_uncached_input_tokens, turn_uncached);
            let ctx_len = turn.context_used_tokens.unwrap_or_else(|| turn.total_tokens()).max(turn_in);
            if ctx_len > diag.peak_context_tokens { diag.peak_context_tokens = ctx_len; diag.peak_context_session_id = Some(session_id.clone()); }
            if idx == 0 { sat_add(&mut diag.cold_start_uncached_tokens, turn_uncached); continue; }

            let (prev, prev_in) = (turns[idx - 1], turns[idx - 1].total_input_tokens());
            let delta_in = turn_in.saturating_sub(prev_in);
            diag.max_single_turn_delta = diag.max_single_turn_delta.max(delta_in);
            if delta_in > CONTEXT_SPIKE_DELTA_THRESHOLD {
                diag.single_turn_spike_count += 1;
                let mut seen = HashSet::new();
                for name in extract_tool_names(&turn.metadata) { if seen.insert(name) { add_hotspot(&mut pattern_acc, "context_spike_tool", name.to_string(), delta_in); } }
                if seen.is_empty() { add_hotspot(&mut pattern_acc, "context_spike_phase", trim_nonempty(Some(&turn.phase)).unwrap_or("unknown").to_string(), delta_in); }
            }

            let recomputed = turn_uncached.saturating_sub(delta_in);
            let explicit = match trim_nonempty(turn.metadata.get("cache_drop_reason").and_then(Value::as_str)) {
                Some("model_switch") => Some(CacheDropReason::ModelSwitch), Some("idle_ttl_gap") => Some(CacheDropReason::IdleTtlGap),
                Some("prefix_invalidation") => Some(CacheDropReason::PrefixInvalidation), _ => None,
            };
            let is_drop = (explicit.is_some() && recomputed > 0) || (prev_in > 0 && recomputed >= 500 && (turn.cache_read_tokens == 0 || recomputed.saturating_mul(5) >= prev_in));
            if is_drop {
                let wasted = recomputed.min(turn_uncached);
                sat_add(&mut diag.mid_session_drop_uncached_tokens, wasted); sat_add(&mut diag.steady_delta_uncached_tokens, turn_uncached.saturating_sub(wasted));
                let (pm, cm) = (prev.model.trim(), turn.model.trim());
                let switched = turn.metadata.get("model_switched").and_then(Value::as_bool).unwrap_or(false) || (!pm.is_empty() && !cm.is_empty() && !pm.eq_ignore_ascii_case(cm));
                let gap = turn.metadata.get("prev_turn_gap_sec").and_then(Value::as_i64).unwrap_or_else(|| (turn.created_at - prev.created_at).num_seconds().max(0));
                let reason = if explicit == Some(CacheDropReason::ModelSwitch) || switched { CacheDropReason::ModelSwitch }
                else if explicit == Some(CacheDropReason::IdleTtlGap) || gap > CACHE_IDLE_TTL_GAP_SECONDS { CacheDropReason::IdleTtlGap }
                else { CacheDropReason::PrefixInvalidation };
                diag.cache_drops.record(reason, wasted);
                let pattern = match reason {
                    CacheDropReason::ModelSwitch => format!("{} -> {}", if pm.is_empty() { "unknown" } else { pm }, if cm.is_empty() { "unknown" } else { cm }),
                    CacheDropReason::IdleTtlGap => format!("gap>{CACHE_IDLE_TTL_GAP_SECONDS}s"),
                    CacheDropReason::PrefixInvalidation => if cm.is_empty() { "same-model prefix change".into() } else { format!("{cm} prefix change") },
                };
                add_hotspot(&mut pattern_acc, reason.as_str(), pattern, wasted);
            } else { sat_add(&mut diag.steady_delta_uncached_tokens, turn_uncached); }
        }
    }

    diag.mid_session_drop_share_pct = pct_opt(diag.mid_session_drop_uncached_tokens, diag.total_uncached_input_tokens);
    diag.repeated_patterns = pattern_acc.into_iter().map(|((kind, pattern), (occurrences, tokens_impact))| ContextPatternHotspot { kind, pattern, occurrences, tokens_impact }).collect();
    diag.repeated_patterns.sort_by(|a, b| b.tokens_impact.cmp(&a.tokens_impact).then_with(|| b.occurrences.cmp(&a.occurrences)).then_with(|| a.pattern.cmp(&b.pattern)));
    diag.repeated_patterns.truncate(8);

    let mut push_rec = |code: &str, severity: &str, title: &str, detail: String, recoverable: u64| {
        diag.recommendations.push(ContextOptimizationRecommendation { code: code.into(), severity: severity.into(), title: title.into(), detail, estimated_recoverable_tokens: recoverable });
    };
    let d = &diag.cache_drops;
    if docs.is_empty() { push_rec("EMPTY_MASTER_CONTEXT", "high", "Pin a compact Workspace Architecture & Hot-File Map", "Workspace has 0 Master Context docs; sessions repeatedly cold-scan large source files and MCP schemas. Pin a compact architecture & hot-file index doc (800-1,200 tokens).".into(), diag.cold_start_uncached_tokens / 3); }
    if d.model_switch_drops > 0 { push_rec("DYNAMIC_MODEL_SWITCH_DROPS", "high", "Lock sessions to a cache-stable single model", format!("{} mid-session KV-cache drops ({} wasted uncached tokens) were caused by dynamic model switches. Enable cache-stable single-model locking (e.g., gemini-4-neon-high) instead of dynamic orchestrator routing.", d.model_switch_drops, d.model_switch_wasted_tokens), d.model_switch_wasted_tokens); }
    if d.prefix_invalidation_drops > 0 { push_rec("PREFIX_INVALIDATION_DROPS", "high", "Strictly separate static prefix from volatile runtime deltas", format!("{} same-model mid-session KV-cache invalidations ({} wasted uncached tokens) occurred within the TTL window. Keep volatile sibling status, handoffs, leases, and channel messages out of the static system prefix.", d.prefix_invalidation_drops, d.prefix_invalidation_wasted_tokens), d.prefix_invalidation_wasted_tokens); }
    if d.idle_ttl_gap_drops > 0 { push_rec("IDLE_TTL_CACHE_EXPIRY", "medium", "Extend prompt cache retention or reduce inter-turn idle gaps", format!("{} KV-cache drops ({} wasted uncached tokens) followed idle gaps >{}s. Configure extended prompt_cache_retention or batch sibling turns closer together.", d.idle_ttl_gap_drops, d.idle_ttl_gap_wasted_tokens, CACHE_IDLE_TTL_GAP_SECONDS), d.idle_ttl_gap_wasted_tokens); }
    if diag.peak_context_tokens >= 120_000 { push_rec("LONG_SESSION_COMPACTION", if diag.peak_context_tokens >= 250_000 { "high" } else { "medium" }, "Enable bounded history compaction for long sessions", format!("Peak session context reached {} tokens{}. Apply bounded sliding-window turn compaction and token-budgeted context slicing to prevent quadratic input growth.", diag.peak_context_tokens, diag.peak_context_session_id.as_deref().map(|s| format!(" ({s})")).unwrap_or_default()), diag.steady_delta_uncached_tokens / 4); }
    if diag.single_turn_spike_count > 0 { push_rec("CONTEXT_SPIKE_BURSTS", if diag.single_turn_spike_count >= 3 { "medium" } else { "info" }, "Curb single-turn context spikes from bulk file reads", format!("{} turn(s) increased input context by >{CONTEXT_SPIKE_DELTA_THRESHOLD} tokens (max single-turn delta: {} tokens). Use targeted line-range reads and Planner file-scope hints.", diag.single_turn_spike_count, diag.max_single_turn_delta), diag.max_single_turn_delta.saturating_sub(CONTEXT_SPIKE_DELTA_THRESHOLD)); }
    diag
}

fn compute_heat_level(val: u64, max_val: u64) -> u8 {
    if val == 0 || max_val == 0 { return 0; }
    let r = val as f64 / max_val as f64;
    if r >= 0.75 { 4 } else if r >= 0.45 { 3 } else if r >= 0.20 { 2 } else { 1 }
}
fn round_pct(v: f64) -> f64 { if !v.is_finite() { 0.0 } else { (v * 100.0).round() / 100.0 } }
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
