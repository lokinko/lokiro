import type {
  AgentProvider, AuditEvent, DailyUsagePoint, DashboardDateRange, DashboardSettings, DashboardSnapshot, HeatmapCell,
  LlmUsageRecord, MasterContextDoc, ModelUsageSummary, ProviderUsageSummary, RankedMetricItem, TaskNode,
  TelemetryRecentCall, TelemetrySessionSummary, TimingBreakdownItem, TokenBreakdownItem, WorkflowRun,
} from "../types";
import { estimateTextTokens, formatRelativeTime } from "./format";
import {
  DASHBOARD_SETTINGS_STORAGE_KEY, DEFAULT_DASHBOARD_SETTINGS, defaultContextWindow, estimateUsageCost,
  loadDashboardSettings, lookupModelPricing, saveDashboardSettings, type ModelPricingTier,
} from "../state/pricing";

export {
  DASHBOARD_SETTINGS_STORAGE_KEY, DEFAULT_DASHBOARD_SETTINGS, defaultContextWindow, estimateTextTokens,
  estimateUsageCost, formatRelativeTime, loadDashboardSettings, lookupModelPricing, saveDashboardSettings,
  type ModelPricingTier,
};

export function formatTokens(n: number): string {
  const v = Number.isFinite(n) ? n : 0;
  if (v >= 1_000_000_000) return `${(v / 1_000_000_000).toFixed(2)}B`;
  if (v >= 1_000_000) return `${(v / 1_000_000).toFixed(2)}M`;
  if (v >= 10_000) return `${(v / 1_000).toFixed(1)}K`;
  if (v >= 1_000) return `${(v / 1_000).toFixed(2)}K`;
  return Math.round(v).toLocaleString();
}

export function formatTokensCompact(n: number): string {
  const v = Number.isFinite(n) ? n : 0;
  if (v >= 1_000_000) return `${(v / 1_000_000).toFixed(1)}M`;
  if (v >= 1_000) return `${(v / 1_000).toFixed(1)}K`;
  return `${Math.round(v)}`;
}

export function formatPct(pct: number | null | undefined, digits = 1): string {
  return pct == null || !Number.isFinite(pct) ? "—" : `${pct.toFixed(digits)}%`;
}

export function convertUsd(usd: number, settings: DashboardSettings): number {
  return settings.currency === "CNY" ? usd * settings.usdToCny : usd;
}

export function formatCurrency(usd: number | null | undefined, settings: DashboardSettings): string {
  if (usd == null || !Number.isFinite(usd)) return "—";
  const val = convertUsd(usd, settings);
  const symbol = settings.currency === "CNY" ? "¥" : "$";
  if (val === 0) return `${symbol}0.00`;
  if (Math.abs(val) < 0.0001) return `<${symbol}0.0001`;
  if (Math.abs(val) < 0.01) return `${symbol}${val.toFixed(4)}`;
  return `${symbol}${val.toFixed(2)}`;
}

export function formatDurationHuman(sec: number | null | undefined): string {
  if (sec == null || !Number.isFinite(sec) || sec <= 0) return "0s";
  if (sec < 1) return `${Math.round(sec * 1000)}ms`;
  if (sec < 60) return `${sec.toFixed(1)}s`;
  const mins = Math.floor(sec / 60);
  if (mins < 60) return `${mins}m ${Math.round(sec % 60)}s`;
  return `${Math.floor(mins / 60)}h ${mins % 60}m`;
}

export function formatDurationMs(ms: number | null | undefined): string {
  if (ms == null || !Number.isFinite(ms) || ms <= 0) return "—";
  return ms < 1000 ? `${Math.round(ms)}ms` : `${(ms / 1000).toFixed(2)}s`;
}

const round2 = (v: number) => Math.round(v * 100) / 100;
const roundUsd = (v: number) => Math.round(v * 1_000_000) / 1_000_000;
const pctOf = (num: number, den: number): number | null => (den > 0 ? round2((num / den) * 100) : null);
const tpsOf = (out: number, ms: number): number | null => (ms > 0 && out > 0 ? round2(out / (ms / 1000)) : null);
const utcDateKey = (d: Date) => d.toISOString().slice(0, 10);
const addUtcDays = (dateStr: string, delta: number) => {
  const [y, m, d] = dateStr.split("-").map(Number);
  return utcDateKey(new Date(Date.UTC(y, m - 1, d + delta)));
};
const heatLevel = (val: number, maxVal: number) =>
  val <= 0 || maxVal <= 0 ? 0 : Math.min(4, Math.ceil((val / maxVal) * 4));

const TOOL_AUDIT_EVENTS = new Set([
  "task.claimed", "task.handoff", "lease.acquired", "context.patch_proposed",
  "discussion.message_posted", "approval.requested", "worktree.created",
]);

interface UsageAcc {
  provider: AgentProvider;
  total: number; totalIn: number; uncached: number; cacheRead: number; cacheWrite: number;
  output: number; thinking: number; calls: number; cost: number; savings: number; pricedCalls: number;
  ttftSum: number; ttftCount: number; streamMs: number; streamOut: number; durationMs: number;
  toolCalls: number; toolExecMs: number; cacheHitCalls: number; evalCacheCalls: number;
}

function createAcc(provider: AgentProvider = "mock"): UsageAcc {
  return {
    provider, total: 0, totalIn: 0, uncached: 0, cacheRead: 0, cacheWrite: 0,
    output: 0, thinking: 0, calls: 0, cost: 0, savings: 0, pricedCalls: 0,
    ttftSum: 0, ttftCount: 0, streamMs: 0, streamOut: 0, durationMs: 0,
    toolCalls: 0, toolExecMs: 0, cacheHitCalls: 0, evalCacheCalls: 0,
  };
}

function addRecordToAcc(
  acc: UsageAcc, r: LlmUsageRecord, recIn: number, recTot: number,
  recCost: number | null, recSavings: number | null, effStream: number | null
): void {
  acc.total += recTot; acc.totalIn += recIn; acc.uncached += r.input_tokens;
  acc.cacheRead += r.cache_read_tokens; acc.cacheWrite += r.cache_write_tokens;
  acc.output += r.output_tokens; acc.thinking += r.thinking_tokens; acc.calls += 1;
  acc.durationMs += r.duration_ms; acc.toolCalls += r.tool_calls_count; acc.toolExecMs += r.tool_exec_ms;
  if (recIn > 0) { acc.evalCacheCalls += 1; if (r.cache_read_tokens > 0) acc.cacheHitCalls += 1; }
  if (recCost != null) { acc.cost += recCost; acc.pricedCalls += 1; }
  if (recSavings != null) acc.savings += recSavings;
  if (r.ttft_ms != null) { acc.ttftSum += r.ttft_ms; acc.ttftCount += 1; }
  if (effStream != null && effStream > 0 && r.output_tokens > 0) { acc.streamMs += effStream; acc.streamOut += r.output_tokens; }
}

function getOrCreateAcc<K>(map: Map<K, UsageAcc>, key: K, provider: AgentProvider): UsageAcc {
  let acc = map.get(key);
  if (!acc) { acc = createAcc(provider); map.set(key, acc); }
  return acc;
}

function toModelSummaries(map: Map<string, UsageAcc>, grandTotal: number, withTiming: boolean): ModelUsageSummary[] {
  return Array.from(map.entries())
    .map(([model, a]) => ({
      model, provider: a.provider, total_tokens: a.total, total_input_tokens: a.totalIn,
      uncached_input_tokens: a.uncached, cache_read_tokens: a.cacheRead, cache_write_tokens: a.cacheWrite,
      output_tokens: a.output, thinking_tokens: a.thinking, call_count: a.calls,
      cache_hit_pct: pctOf(a.cacheRead, a.totalIn), share_pct: grandTotal > 0 ? round2((a.total / grandTotal) * 100) : 0,
      cost_usd: a.pricedCalls > 0 ? roundUsd(a.cost) : null,
      cache_savings_usd: a.pricedCalls > 0 ? roundUsd(a.savings) : null,
      priced: a.pricedCalls > 0,
      avg_ttft_ms: withTiming && a.ttftCount > 0 ? round2(a.ttftSum / a.ttftCount) : null,
      avg_tps: withTiming ? tpsOf(a.streamOut, a.streamMs) : null,
    }))
    .sort((a, b) => b.total_tokens - a.total_tokens || b.call_count - a.call_count);
}

function recordMetrics(r: LlmUsageRecord) {
  const recIn = r.input_tokens + r.cache_read_tokens + r.cache_write_tokens;
  const recTot = recIn + r.output_tokens;
  const est = estimateUsageCost(r.model, r.input_tokens, r.cache_read_tokens, r.cache_write_tokens, r.output_tokens);
  const effStream = r.streaming_ms ?? (r.duration_ms > 0 ? Math.max(1, r.duration_ms - (r.ttft_ms ?? 0)) : null);
  return { recIn, recTot, recCost: r.cost_usd ?? est.costUsd, recSavings: r.cache_savings_usd ?? est.savingsUsd, effStream };
}

export function aggregateDashboardLocally(
  workspaceId: string,
  records: LlmUsageRecord[],
  tasks: TaskNode[],
  runs: WorkflowRun[],
  docs: MasterContextDoc[],
  auditEvents: AuditEvent[],
  options: { range: "today" | "7d" | "30d" | "all"; dateFilter: string | null; providerFilter?: AgentProvider | null }
): DashboardSnapshot {
  const now = new Date();
  const todayKey = utcDateKey(now);
  const { range, providerFilter } = options;
  const dateFilter = options.dateFilter && /^\d{4}-\d{2}-\d{2}$/.test(options.dateFilter) ? options.dateFilter : null;

  let earliestKey: string | null = null;
  for (const r of records) {
    const dk = r.created_at.slice(0, 10);
    if (!earliestKey || dk < earliestKey) earliestKey = dk;
  }

  const startKey =
    range === "today" ? todayKey : range === "7d" ? addUtcDays(todayKey, -6) : range === "30d" ? addUtcDays(todayKey, -29) : earliestKey;
  const dateRange: DashboardDateRange = {
    range, start_date: dateFilter ?? startKey ?? todayKey, end_date: dateFilter ?? todayKey, date_filter: dateFilter,
  };
  const matchesProvider = (r: LlmUsageRecord) => !providerFilter || r.provider === providerFilter;
  const inWindow = (dk: string) => (dateFilter ? dk === dateFilter : (!startKey || dk >= startKey) && dk <= todayKey);

  // 1. 84-day (12-week) heatmap
  const heatmapStart = addUtcDays(todayKey, -83);
  const hmMap = new Map<string, { calls: number; tokens: number; cacheRead: number; totalIn: number }>();
  for (let i = 0; i < 84; i++) hmMap.set(addUtcDays(heatmapStart, i), { calls: 0, tokens: 0, cacheRead: 0, totalIn: 0 });
  for (const r of records) {
    if (!matchesProvider(r)) continue;
    const cell = hmMap.get(r.created_at.slice(0, 10));
    if (!cell) continue;
    const totIn = r.input_tokens + r.cache_read_tokens + r.cache_write_tokens;
    cell.calls += 1; cell.tokens += totIn + r.output_tokens; cell.cacheRead += r.cache_read_tokens; cell.totalIn += totIn;
  }
  let maxHmCalls = 0;
  let maxHmTokens = 0;
  for (const v of hmMap.values()) {
    if (v.calls > maxHmCalls) maxHmCalls = v.calls;
    if (v.tokens > maxHmTokens) maxHmTokens = v.tokens;
  }
  const activity_heatmap: HeatmapCell[] = Array.from(hmMap.entries()).map(([date, v]) => {
    const [y, m, d] = date.split("-").map(Number);
    return {
      date, day_of_week: new Date(Date.UTC(y, m - 1, d)).getUTCDay(), calls: v.calls, total_tokens: v.tokens,
      cache_hit_pct: pctOf(v.cacheRead, v.totalIn),
      level_calls: heatLevel(v.calls, maxHmCalls), level_tokens: heatLevel(v.tokens, maxHmTokens),
    };
  });

  // 2. Scoped accumulation
  const scoped = records
    .filter((r) => matchesProvider(r) && inWindow(r.created_at.slice(0, 10)))
    .sort((a, b) => b.created_at.localeCompare(a.created_at));

  const totals = createAcc();
  const dailyMap = new Map<string, UsageAcc>();
  const modelMap = new Map<string, UsageAcc>();
  const providerMap = new Map<AgentProvider, UsageAcc>();
  const taskAccMap = new Map<string, UsageAcc>();
  const sessionGroups = new Map<string, LlmUsageRecord[]>();

  for (const r of scoped) {
    const { recIn, recTot, recCost, recSavings, effStream } = recordMetrics(r);
    addRecordToAcc(totals, r, recIn, recTot, recCost, recSavings, effStream);
    addRecordToAcc(getOrCreateAcc(dailyMap, r.created_at.slice(0, 10), r.provider), r, recIn, recTot, recCost, recSavings, effStream);
    addRecordToAcc(getOrCreateAcc(modelMap, r.model.trim() || "unknown", r.provider), r, recIn, recTot, recCost, recSavings, effStream);
    addRecordToAcc(getOrCreateAcc(providerMap, r.provider, r.provider), r, recIn, recTot, recCost, recSavings, effStream);
    if (r.task_id) addRecordToAcc(getOrCreateAcc(taskAccMap, r.task_id, r.provider), r, recIn, recTot, recCost, recSavings, effStream);
    const sKey = r.task_id ? `task:${r.task_id}` : r.run_id ? `run:${r.run_id}` : `call:${r.id}`;
    const list = sessionGroups.get(sKey) ?? [];
    list.push(r);
    sessionGroups.set(sKey, list);
  }

  // 3. Daily series
  const chartEnd = dateFilter ?? todayKey;
  let chartDays = dateFilter ? (range === "today" ? 1 : 7) : range === "today" ? 1 : range === "7d" ? 7 : 30;
  if (!dateFilter && range === "all" && earliestKey && earliestKey <= todayKey) {
    const diff = Math.round((Date.parse(`${todayKey}T00:00:00Z`) - Date.parse(`${earliestKey}T00:00:00Z`)) / 86_400_000);
    chartDays = Math.min(60, Math.max(7, diff + 1));
  }
  const daily_series: DailyUsagePoint[] = [];
  for (let i = chartDays - 1; i >= 0; i--) {
    const dk = addUtcDays(chartEnd, -i);
    const a = dailyMap.get(dk);
    daily_series.push(
      a
        ? {
            date: dk, total_tokens: a.total, uncached_input_tokens: a.uncached, cache_read_tokens: a.cacheRead,
            cache_write_tokens: a.cacheWrite, output_tokens: a.output, cache_hit_pct: pctOf(a.cacheRead, a.totalIn),
            cost_usd: roundUsd(a.cost), cache_savings_usd: roundUsd(a.savings), priced_calls: a.pricedCalls, call_count: a.calls,
          }
        : {
            date: dk, total_tokens: 0, uncached_input_tokens: 0, cache_read_tokens: 0, cache_write_tokens: 0,
            output_tokens: 0, cache_hit_pct: null, cost_usd: 0, cache_savings_usd: 0, priced_calls: 0, call_count: 0,
          }
    );
  }

  // 4-6. Model usage, token breakdown & timing breakdown
  const model_usage = toModelSummaries(modelMap, totals.total, true);
  const response_tokens = Math.max(0, totals.output - totals.thinking);
  const token_breakdown: TokenBreakdownItem[] = (
    [
      ["cache_read", "KV-Cache 命中读", "#10b981", totals.cacheRead],
      ["uncached_input", "未缓存新输入", "#3b82f6", totals.uncached],
      ["cache_write", "KV-Cache 写入", "#a855f7", totals.cacheWrite],
      ["thinking", "模型思考输出", "#ec4899", totals.thinking],
      ["response", "模型回复输出", "#f59e0b", response_tokens],
    ] as const
  ).map(([key, label, color, tokens]) => ({
    key, label, color, tokens, pct: totals.total > 0 ? round2((tokens / totals.total) * 100) : 0,
  }));

  const total_active_sec = round2(totals.durationMs / 1000);
  const boundedWait = Math.min(round2(totals.ttftSum / 1000), total_active_sec);
  const boundedStream = Math.min(round2(totals.streamMs / 1000), Math.max(0, total_active_sec - boundedWait));
  const boundedTool = Math.min(round2(totals.toolExecMs / 1000), Math.max(0, total_active_sec - boundedWait - boundedStream));
  const otherSec = round2(Math.max(0, total_active_sec - boundedWait - boundedStream - boundedTool));

  const timing_items: TimingBreakdownItem[] = (
    [
      ["wait_ttft", "首字等待 (TTFT)", "#3b82f6", boundedWait, totals.ttftCount],
      ["streaming", "模型生成流式", "#a855f7", boundedStream, scoped.length],
      ["tool_exec", "工具与命令执行", "#10b981", boundedTool, totals.toolCalls],
      ["other", "调度与上下文开销", "#64748b", otherSec, 0],
    ] as const
  ).map(([key, label, color, sec, count]) => ({
    key, label, color, sec, pct: total_active_sec > 0 ? round2((sec / total_active_sec) * 100) : 0, count,
  }));

  const avg_ttft_ms = totals.ttftCount > 0 ? round2(totals.ttftSum / totals.ttftCount) : null;
  const avg_output_tps = tpsOf(totals.streamOut, totals.streamMs);

  // 7. Providers breakdown
  const provider_usage: ProviderUsageSummary[] = Array.from(providerMap.entries())
    .map(([provider, a]) => ({
      provider, total_tokens: a.total, cache_read_tokens: a.cacheRead, total_input_tokens: a.totalIn,
      cache_hit_pct: pctOf(a.cacheRead, a.totalIn), call_count: a.calls,
      cost_usd: a.pricedCalls > 0 ? roundUsd(a.cost) : null, priced: a.pricedCalls > 0,
    }))
    .sort((a, b) => b.total_tokens - a.total_tokens);

  // 8. Tool calls rank
  const toolCounts = new Map<string, number>();
  let auditToolTotal = 0;
  for (const ev of auditEvents) {
    if (!inWindow(ev.created_at.slice(0, 10))) continue;
    const label =
      ev.event_type === "runtime.tool_call"
        ? (typeof ev.payload?.tool_name === "string" && ev.payload.tool_name) || null
        : TOOL_AUDIT_EVENTS.has(ev.event_type)
        ? ev.event_type
        : null;
    if (label) { toolCounts.set(label, (toolCounts.get(label) ?? 0) + 1); auditToolTotal += 1; }
  }
  for (const r of scoped) {
    const names = (r.metadata as { tool_names?: unknown } | undefined)?.tool_names;
    if (Array.isArray(names)) {
      for (const n of names) {
        if (typeof n === "string" && n.trim()) toolCounts.set(n.trim(), (toolCounts.get(n.trim()) ?? 0) + 1);
      }
    }
  }
  const tool_calls_rank: RankedMetricItem[] = Array.from(toolCounts.entries())
    .map(([name, count]) => ({ name, count }))
    .sort((a, b) => b.count - a.count || a.name.localeCompare(b.name))
    .slice(0, 10);

  // 9. Top tasks & 10. Sessions
  const taskMap = new Map(tasks.map((t) => [t.id, t]));
  const runMap = new Map(runs.map((r) => [r.id, r]));

  const task_usage_rank: RankedMetricItem[] = Array.from(taskAccMap.entries())
    .map(([tid, a]) => ({
      name: taskMap.get(tid)?.title ?? tid, count: a.total,
      secondary_value: pctOf(a.cacheRead, a.totalIn),
      detail: a.pricedCalls > 0 ? `$${roundUsd(a.cost).toFixed(4)}` : null,
    }))
    .sort((a, b) => b.count - a.count)
    .slice(0, 10);

  const sessions: TelemetrySessionSummary[] = Array.from(sessionGroups.entries())
    .map(([key, recs]) => {
      const sorted = [...recs].sort((a, b) => b.created_at.localeCompare(a.created_at));
      const latest = sorted[0];
      let kind = "call", run_id: string | null = null, status = "done", steps_count = 1;
      let title = `${latest.model} (${latest.phase})`;
      if (latest.task_id) {
        kind = "task";
        const t = taskMap.get(latest.task_id);
        title = t?.title ?? `Task ${latest.task_id.slice(0, 8)}`;
        status = t?.status ?? "done";
        run_id = latest.run_id ?? null;
        steps_count = Math.max(1, new Set(sorted.map((r) => r.run_id).filter(Boolean)).size);
      } else if (latest.run_id) {
        kind = "run";
        run_id = latest.run_id;
        const run = runMap.get(latest.run_id);
        const entryTask = run?.compiled_plan.entry_task_ids[0] ? taskMap.get(run.compiled_plan.entry_task_ids[0]) : undefined;
        title = entryTask ? `Run · ${entryTask.title}` : `Run ${latest.run_id.slice(0, 8)}`;
        status = run?.status ?? "completed";
        steps_count = run?.compiled_plan.included_task_ids.length ?? sorted.length;
      }

      const sAcc = createAcc(latest.provider);
      const sModelMap = new Map<string, UsageAcc>();
      const recent_calls: TelemetryRecentCall[] = [];
      sorted.forEach((r, idx) => {
        const { recIn, recTot, recCost, recSavings, effStream } = recordMetrics(r);
        addRecordToAcc(sAcc, r, recIn, recTot, recCost, recSavings, effStream);
        addRecordToAcc(getOrCreateAcc(sModelMap, r.model, r.provider), r, recIn, recTot, recCost, recSavings, effStream);
        if (idx < 25) {
          recent_calls.push({
            id: r.id, model: r.model, provider: r.provider, phase: r.phase,
            total_input_tokens: recIn, uncached_input_tokens: r.input_tokens,
            cache_read_tokens: r.cache_read_tokens, cache_write_tokens: r.cache_write_tokens,
            output_tokens: r.output_tokens, thinking_tokens: r.thinking_tokens,
            cache_hit_pct: pctOf(r.cache_read_tokens, recIn), ttft_ms: r.ttft_ms ?? null,
            duration_ms: r.duration_ms, tps: tpsOf(r.output_tokens, effStream ?? 0),
            cost_usd: recCost != null ? roundUsd(recCost) : null, estimated: r.estimated, created_at: r.created_at,
          });
        }
      });

      const latestIn = latest.input_tokens + latest.cache_read_tokens + latest.cache_write_tokens;
      const ctxWin = latest.context_window ?? defaultContextWindow(latest.model);
      const ctxUsed = latest.context_used_tokens ?? latestIn + latest.output_tokens;
      return {
        id: key, kind, title, run_id, task_id: latest.task_id ?? null, provider: latest.provider, model: latest.model,
        status, calls: sorted.length, steps_count, total_tokens: sAcc.total, total_input_tokens: sAcc.totalIn,
        uncached_input_tokens: sAcc.uncached, cache_read_tokens: sAcc.cacheRead, cache_write_tokens: sAcc.cacheWrite,
        output_tokens: sAcc.output, thinking_tokens: sAcc.thinking, cache_hit_pct: pctOf(sAcc.cacheRead, sAcc.totalIn),
        latest_cache_hit_pct: pctOf(latest.cache_read_tokens, latestIn), context_window: ctxWin,
        context_used_tokens: ctxUsed, context_pct: ctxWin > 0 ? round2(Math.min(100, (ctxUsed / ctxWin) * 100)) : null,
        cost_usd: sAcc.pricedCalls > 0 ? roundUsd(sAcc.cost) : null,
        cache_savings_usd: sAcc.pricedCalls > 0 ? roundUsd(sAcc.savings) : null, priced: sAcc.pricedCalls > 0,
        duration_sec: round2(sAcc.durationMs / 1000),
        avg_ttft_ms: sAcc.ttftCount > 0 ? round2(sAcc.ttftSum / sAcc.ttftCount) : null,
        avg_tps: tpsOf(sAcc.streamOut, sAcc.streamMs), last_activity_at: latest.created_at,
        date_key: latest.created_at.slice(0, 10), models: toModelSummaries(sModelMap, sAcc.total, false), recent_calls,
      };
    })
    .sort((a, b) => b.last_activity_at.localeCompare(a.last_activity_at));

  const master_context_tokens = docs.reduce((sum, d) => sum + estimateTextTokens(d.content), 0);
  const pinned_docs_tokens = docs.filter((d) => d.pinned).reduce((sum, d) => sum + estimateTextTokens(d.content), 0);

  return {
    workspace_id: workspaceId, generated_at: now.toISOString(), date_range: dateRange,
    kpis: {
      total_calls: scoped.length, total_runs: runs.length,
      active_runs: runs.filter((r) => r.status === "running" || r.status === "waiting_approval").length,
      total_tasks: tasks.length, completed_tasks: tasks.filter((t) => t.status === "done").length,
      total_tokens: totals.total, total_input_tokens: totals.totalIn, uncached_input_tokens: totals.uncached,
      cache_read_tokens: totals.cacheRead, cache_write_tokens: totals.cacheWrite, output_tokens: totals.output,
      thinking_tokens: totals.thinking, response_tokens, cache_hit_pct: pctOf(totals.cacheRead, totals.totalIn),
      cache_hit_calls: totals.cacheHitCalls, evaluated_cache_calls: totals.evalCacheCalls,
      total_cost_usd: totals.pricedCalls > 0 ? roundUsd(totals.cost) : null,
      cache_savings_usd: totals.pricedCalls > 0 ? roundUsd(totals.savings) : null,
      priced_calls: totals.pricedCalls, total_tool_calls: Math.max(totals.toolCalls, auditToolTotal),
      tool_exec_sec: round2(totals.toolExecMs / 1000), active_duration_sec: total_active_sec,
      avg_ttft_ms, avg_output_tps, master_context_tokens, master_context_docs_count: docs.length, pinned_docs_tokens,
    },
    daily_series, activity_heatmap, model_usage, token_breakdown,
    timing_breakdown: { total_sec: total_active_sec, avg_output_tps, avg_ttft_ms, items: timing_items },
    provider_usage, tool_calls_rank, task_usage_rank, sessions,
  };
}
