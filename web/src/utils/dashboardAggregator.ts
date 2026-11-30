import type {
  AgentProvider,
  AuditEvent,
  DailyUsagePoint,
  DashboardDateRange,
  DashboardSettings,
  DashboardSnapshot,
  HeatmapCell,
  LlmUsageRecord,
  MasterContextDoc,
  ModelUsageSummary,
  ProviderUsageSummary,
  RankedMetricItem,
  TaskNode,
  TelemetryRecentCall,
  TelemetrySessionSummary,
  TimingBreakdownItem,
  TokenBreakdownItem,
  WorkflowRun,
} from "../types";

export const DASHBOARD_SETTINGS_STORAGE_KEY = "lokiro-dashboard-settings";

export const DEFAULT_DASHBOARD_SETTINGS: DashboardSettings = {
  currency: "CNY",
  usdToCny: 7.25,
  customBudget: null,
  autoRefresh: true,
};

export function loadDashboardSettings(): DashboardSettings {
  try {
    const raw = window.localStorage.getItem(DASHBOARD_SETTINGS_STORAGE_KEY);
    if (!raw) return DEFAULT_DASHBOARD_SETTINGS;
    const parsed = JSON.parse(raw) as Partial<DashboardSettings>;
    return {
      currency: parsed.currency === "USD" ? "USD" : "CNY",
      usdToCny:
        typeof parsed.usdToCny === "number" && parsed.usdToCny > 0 ? parsed.usdToCny : 7.25,
      customBudget:
        typeof parsed.customBudget === "number" && parsed.customBudget > 0
          ? Math.round(parsed.customBudget)
          : null,
      autoRefresh: typeof parsed.autoRefresh === "boolean" ? parsed.autoRefresh : true,
    };
  } catch {
    return DEFAULT_DASHBOARD_SETTINGS;
  }
}

export function saveDashboardSettings(settings: DashboardSettings): void {
  try {
    window.localStorage.setItem(DASHBOARD_SETTINGS_STORAGE_KEY, JSON.stringify(settings));
  } catch {
    // Ignore storage quota / privacy mode errors
  }
}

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
  if (pct == null || !Number.isFinite(pct)) return "—";
  return `${pct.toFixed(digits)}%`;
}

export function convertUsd(usd: number, settings: DashboardSettings): number {
  return settings.currency === "CNY" ? usd * settings.usdToCny : usd;
}

export function formatCurrency(
  usd: number | null | undefined,
  settings: DashboardSettings
): string {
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
  const remSec = Math.round(sec % 60);
  if (mins < 60) return `${mins}m ${remSec}s`;
  const hours = Math.floor(mins / 60);
  const remMins = mins % 60;
  return `${hours}h ${remMins}m`;
}

export function formatDurationMs(ms: number | null | undefined): string {
  if (ms == null || !Number.isFinite(ms) || ms <= 0) return "—";
  if (ms < 1000) return `${Math.round(ms)}ms`;
  return `${(ms / 1000).toFixed(2)}s`;
}

export function formatRelativeTime(iso: string, locale: "zh" | "en"): string {
  const ts = Date.parse(iso);
  if (!Number.isFinite(ts)) return iso;
  const diffSec = Math.max(0, Math.round((Date.now() - ts) / 1000));
  if (diffSec < 60) return locale === "zh" ? `${diffSec}秒前` : `${diffSec}s ago`;
  const diffMin = Math.floor(diffSec / 60);
  if (diffMin < 60) return locale === "zh" ? `${diffMin}分钟前` : `${diffMin}m ago`;
  const diffHr = Math.floor(diffMin / 60);
  if (diffHr < 24) return locale === "zh" ? `${diffHr}小时前` : `${diffHr}h ago`;
  const diffDay = Math.floor(diffHr / 24);
  return locale === "zh" ? `${diffDay}天前` : `${diffDay}d ago`;
}

export interface ModelPricingTier {
  id: string;
  inputPer1M: number;
  cacheReadPer1M: number;
  cacheWritePer1M: number;
  outputPer1M: number;
}

export function lookupModelPricing(model: string): ModelPricingTier | null {
  const m = model.trim().toLowerCase();
  if (!m) return null;

  if ((m.includes("claude") && m.includes("opus")) || m.includes("opus-4") || m.includes("opus-5")) {
    return {
      id: "claude-opus",
      inputPer1M: 15.0,
      cacheReadPer1M: 1.5,
      cacheWritePer1M: 18.75,
      outputPer1M: 75.0,
    };
  }
  if ((m.includes("claude") && m.includes("sonnet")) || m.includes("sonnet-")) {
    return {
      id: "claude-sonnet",
      inputPer1M: 3.0,
      cacheReadPer1M: 0.3,
      cacheWritePer1M: 3.75,
      outputPer1M: 15.0,
    };
  }
  if (m.includes("haiku")) {
    return {
      id: "claude-haiku",
      inputPer1M: 0.8,
      cacheReadPer1M: 0.08,
      cacheWritePer1M: 1.0,
      outputPer1M: 4.0,
    };
  }
  if (m.includes("neon") || (m.includes("gemini") && m.includes("pro"))) {
    return {
      id: "gemini-4-neon",
      inputPer1M: 1.25,
      cacheReadPer1M: 0.125,
      cacheWritePer1M: 1.5625,
      outputPer1M: 10.0,
    };
  }
  if (m.includes("carbon")) {
    return {
      id: "gemini-4-carbon",
      inputPer1M: 0.6,
      cacheReadPer1M: 0.06,
      cacheWritePer1M: 0.75,
      outputPer1M: 5.0,
    };
  }
  if (m.includes("argon")) {
    return {
      id: "gemini-4-argon",
      inputPer1M: 0.25,
      cacheReadPer1M: 0.025,
      cacheWritePer1M: 0.3125,
      outputPer1M: 2.0,
    };
  }
  if (m.includes("hydrogen")) {
    return {
      id: "gemini-4-hydrogen",
      inputPer1M: 2.0,
      cacheReadPer1M: 0.2,
      cacheWritePer1M: 2.5,
      outputPer1M: 12.0,
    };
  }
  if (
    (m.includes("gemini") && m.includes("flash")) ||
    m.includes("gemini-3") ||
    m.includes("gemini-2.5") ||
    m === "flash" ||
    m === "flash_lite"
  ) {
    return {
      id: "gemini-flash",
      inputPer1M: 0.3,
      cacheReadPer1M: 0.03,
      cacheWritePer1M: 0.375,
      outputPer1M: 2.5,
    };
  }
  if (m === "pro") {
    return {
      id: "gemini-4-neon",
      inputPer1M: 1.25,
      cacheReadPer1M: 0.125,
      cacheWritePer1M: 1.5625,
      outputPer1M: 10.0,
    };
  }
  if (m.includes("gpt-oss")) {
    return {
      id: "gpt-oss",
      inputPer1M: 0.2,
      cacheReadPer1M: 0.05,
      cacheWritePer1M: 0.2,
      outputPer1M: 0.8,
    };
  }
  if (m.includes("gpt-4.1")) {
    return {
      id: "gpt-4.1",
      inputPer1M: 2.0,
      cacheReadPer1M: 0.5,
      cacheWritePer1M: 2.0,
      outputPer1M: 8.0,
    };
  }
  if (m.includes("codex") || m.includes("gpt-6") || m.includes("gpt-5")) {
    return {
      id: "gpt-6-codex",
      inputPer1M: 2.5,
      cacheReadPer1M: 0.25,
      cacheWritePer1M: 2.5,
      outputPer1M: 15.0,
    };
  }
  if (m.includes("gpt-4")) {
    return {
      id: "gpt-4o",
      inputPer1M: 2.5,
      cacheReadPer1M: 1.25,
      cacheWritePer1M: 2.5,
      outputPer1M: 10.0,
    };
  }
  if (m.startsWith("o1") || m.startsWith("o3") || m.startsWith("o4")) {
    return {
      id: "openai-reasoning",
      inputPer1M: 1.1,
      cacheReadPer1M: 0.275,
      cacheWritePer1M: 1.1,
      outputPer1M: 4.4,
    };
  }
  return null;
}

export function estimateUsageCost(
  model: string,
  inputTokens: number,
  cacheReadTokens: number,
  cacheWriteTokens: number,
  outputTokens: number
): { costUsd: number | null; savingsUsd: number | null } {
  const tier = lookupModelPricing(model);
  if (!tier) return { costUsd: null, savingsUsd: null };
  const cost =
    (inputTokens * tier.inputPer1M +
      cacheReadTokens * tier.cacheReadPer1M +
      cacheWriteTokens * tier.cacheWritePer1M +
      outputTokens * tier.outputPer1M) /
    1_000_000;
  const savings =
    cacheReadTokens > 0 && tier.inputPer1M > tier.cacheReadPer1M
      ? (cacheReadTokens * (tier.inputPer1M - tier.cacheReadPer1M)) / 1_000_000
      : 0;
  return {
    costUsd: Math.round(cost * 1_000_000) / 1_000_000,
    savingsUsd: Math.round(savings * 1_000_000) / 1_000_000,
  };
}

export function defaultContextWindow(model: string): number {
  const m = model.trim().toLowerCase();
  if (
    m.includes("gemini") ||
    m.includes("neon") ||
    m.includes("carbon") ||
    m.includes("argon") ||
    m.includes("hydrogen") ||
    m === "pro" ||
    m === "flash" ||
    m === "flash_lite" ||
    m.includes("gpt-4.1")
  ) {
    return 1_000_000;
  }
  if (m.includes("codex") || m.includes("gpt-5") || m.includes("gpt-6")) {
    return 400_000;
  }
  if (
    m.includes("claude") ||
    m.includes("opus") ||
    m.includes("sonnet") ||
    m.includes("haiku") ||
    m.startsWith("o1") ||
    m.startsWith("o3") ||
    m.startsWith("o4")
  ) {
    return 200_000;
  }
  return 128_000;
}

export function estimateTextTokens(text: string): number {
  if (!text) return 0;
  return Math.max(1, Math.ceil(text.length / 4));
}

function roundPct(v: number): number {
  return Math.round(v * 100) / 100;
}

function roundUsd(v: number): number {
  return Math.round(v * 1_000_000) / 1_000_000;
}

function roundSec(v: number): number {
  return Math.round(v * 100) / 100;
}

function utcDateKey(d: Date): string {
  return d.toISOString().slice(0, 10);
}

function addUtcDays(dateStr: string, deltaDays: number): string {
  const [y, m, d] = dateStr.split("-").map(Number);
  const dt = new Date(Date.UTC(y, m - 1, d + deltaDays));
  return utcDateKey(dt);
}

function heatLevel(val: number, maxVal: number): number {
  if (val <= 0 || maxVal <= 0) return 0;
  const ratio = val / maxVal;
  if (ratio <= 0.25) return 1;
  if (ratio <= 0.5) return 2;
  if (ratio <= 0.75) return 3;
  return 4;
}

export function aggregateDashboardLocally(
  workspaceId: string,
  records: LlmUsageRecord[],
  tasks: TaskNode[],
  runs: WorkflowRun[],
  docs: MasterContextDoc[],
  auditEvents: AuditEvent[],
  options: {
    range: "today" | "7d" | "30d" | "all";
    dateFilter: string | null;
    providerFilter?: AgentProvider | null;
  }
): DashboardSnapshot {
  const now = new Date();
  const todayKey = utcDateKey(now);
  const range = options.range;
  const dateFilter =
    options.dateFilter && /^\d{4}-\d{2}-\d{2}$/.test(options.dateFilter)
      ? options.dateFilter
      : null;

  const sortedAll = [...records].sort((a, b) => a.created_at.localeCompare(b.created_at));
  const earliestKey = sortedAll.length > 0 ? sortedAll[0].created_at.slice(0, 10) : null;

  let startKey: string | null = null;
  if (range === "today") startKey = todayKey;
  else if (range === "7d") startKey = addUtcDays(todayKey, -6);
  else if (range === "30d") startKey = addUtcDays(todayKey, -29);
  else startKey = earliestKey;

  const effectiveStart = dateFilter ?? startKey ?? todayKey;
  const effectiveEnd = dateFilter ?? todayKey;
  const dateRange: DashboardDateRange = {
    range,
    start_date: effectiveStart,
    end_date: effectiveEnd,
    date_filter: dateFilter,
  };

  const matchesProvider = (r: LlmUsageRecord) =>
    !options.providerFilter || r.provider === options.providerFilter;

  // 1. 84-day (12-week) heatmap
  const heatmapStart = addUtcDays(todayKey, -83);
  const hmMap = new Map<
    string,
    { calls: number; tokens: number; cacheRead: number; totalIn: number }
  >();
  for (let i = 0; i < 84; i++) {
    hmMap.set(addUtcDays(heatmapStart, i), { calls: 0, tokens: 0, cacheRead: 0, totalIn: 0 });
  }
  for (const r of records) {
    if (!matchesProvider(r)) continue;
    const dk = r.created_at.slice(0, 10);
    const cell = hmMap.get(dk);
    if (!cell) continue;
    const totalIn = r.input_tokens + r.cache_read_tokens + r.cache_write_tokens;
    const totalTok = totalIn + r.output_tokens;
    cell.calls += 1;
    cell.tokens += totalTok;
    cell.cacheRead += r.cache_read_tokens;
    cell.totalIn += totalIn;
  }
  let maxHmCalls = 0;
  let maxHmTokens = 0;
  for (const v of hmMap.values()) {
    if (v.calls > maxHmCalls) maxHmCalls = v.calls;
    if (v.tokens > maxHmTokens) maxHmTokens = v.tokens;
  }
  const activity_heatmap: HeatmapCell[] = Array.from(hmMap.entries()).map(([date, v]) => {
    const [y, m, d] = date.split("-").map(Number);
    const dow = new Date(Date.UTC(y, m - 1, d)).getUTCDay();
    return {
      date,
      day_of_week: dow,
      calls: v.calls,
      total_tokens: v.tokens,
      cache_hit_pct: v.totalIn > 0 ? roundPct((v.cacheRead / v.totalIn) * 100) : null,
      level_calls: heatLevel(v.calls, maxHmCalls),
      level_tokens: heatLevel(v.tokens, maxHmTokens),
    };
  });

  // 2. Scoped records
  const scoped = records
    .filter((r) => {
      if (!matchesProvider(r)) return false;
      const dk = r.created_at.slice(0, 10);
      if (dateFilter) return dk === dateFilter;
      if (startKey && dk < startKey) return false;
      return dk <= todayKey;
    })
    .sort((a, b) => b.created_at.localeCompare(a.created_at));

  let total_tokens = 0;
  let total_input_tokens = 0;
  let uncached_input_tokens = 0;
  let cache_read_tokens = 0;
  let cache_write_tokens = 0;
  let output_tokens = 0;
  let thinking_tokens = 0;
  let cache_hit_calls = 0;
  let evaluated_cache_calls = 0;
  let total_cost_sum = 0;
  let cache_savings_sum = 0;
  let priced_calls = 0;
  let total_tool_calls = 0;
  let tool_exec_ms = 0;
  let active_duration_ms = 0;
  let ttftSum = 0;
  let ttftCount = 0;
  let streamMsSum = 0;
  let streamOutSum = 0;

  const dailyMap = new Map<
    string,
    {
      total: number;
      uncached: number;
      cacheRead: number;
      cacheWrite: number;
      output: number;
      cost: number;
      savings: number;
      pricedCalls: number;
      calls: number;
    }
  >();

  interface ModelAcc {
    provider: AgentProvider;
    total: number;
    totalIn: number;
    uncached: number;
    cacheRead: number;
    cacheWrite: number;
    output: number;
    thinking: number;
    calls: number;
    cost: number;
    savings: number;
    priced: boolean;
    ttftSum: number;
    ttftCount: number;
    streamMs: number;
    streamOut: number;
  }
  const modelMap = new Map<string, ModelAcc>();

  const providerMap = new Map<
    AgentProvider,
    {
      total: number;
      cacheRead: number;
      totalIn: number;
      calls: number;
      cost: number;
      priced: boolean;
    }
  >();

  const taskAccMap = new Map<
    string,
    {
      total: number;
      cacheRead: number;
      totalIn: number;
      calls: number;
      cost: number;
      priced: boolean;
    }
  >();

  const sessionGroups = new Map<string, LlmUsageRecord[]>();

  for (const r of scoped) {
    const recIn = r.input_tokens + r.cache_read_tokens + r.cache_write_tokens;
    const recTot = recIn + r.output_tokens;
    const est = estimateUsageCost(
      r.model,
      r.input_tokens,
      r.cache_read_tokens,
      r.cache_write_tokens,
      r.output_tokens
    );
    const recCost = r.cost_usd ?? est.costUsd;
    const recSavings = r.cache_savings_usd ?? est.savingsUsd;

    total_tokens += recTot;
    total_input_tokens += recIn;
    uncached_input_tokens += r.input_tokens;
    cache_read_tokens += r.cache_read_tokens;
    cache_write_tokens += r.cache_write_tokens;
    output_tokens += r.output_tokens;
    thinking_tokens += r.thinking_tokens;

    if (recIn > 0) {
      evaluated_cache_calls += 1;
      if (r.cache_read_tokens > 0) cache_hit_calls += 1;
    }
    if (recCost != null) {
      total_cost_sum += recCost;
      priced_calls += 1;
    }
    if (recSavings != null) cache_savings_sum += recSavings;

    total_tool_calls += r.tool_calls_count;
    tool_exec_ms += r.tool_exec_ms;
    active_duration_ms += r.duration_ms;

    if (r.ttft_ms != null) {
      ttftSum += r.ttft_ms;
      ttftCount += 1;
    }
    const effStream =
      r.streaming_ms ??
      (r.duration_ms > 0 ? Math.max(1, r.duration_ms - (r.ttft_ms ?? 0)) : null);
    if (effStream != null && effStream > 0 && r.output_tokens > 0) {
      streamMsSum += effStream;
      streamOutSum += r.output_tokens;
    }

    const dk = r.created_at.slice(0, 10);
    const dAcc = dailyMap.get(dk) ?? {
      total: 0,
      uncached: 0,
      cacheRead: 0,
      cacheWrite: 0,
      output: 0,
      cost: 0,
      savings: 0,
      pricedCalls: 0,
      calls: 0,
    };
    dAcc.total += recTot;
    dAcc.uncached += r.input_tokens;
    dAcc.cacheRead += r.cache_read_tokens;
    dAcc.cacheWrite += r.cache_write_tokens;
    dAcc.output += r.output_tokens;
    dAcc.calls += 1;
    if (recCost != null) {
      dAcc.cost += recCost;
      dAcc.pricedCalls += 1;
    }
    if (recSavings != null) dAcc.savings += recSavings;
    dailyMap.set(dk, dAcc);

    const mKey = r.model.trim() || "unknown";
    const mAcc = modelMap.get(mKey) ?? {
      provider: r.provider,
      total: 0,
      totalIn: 0,
      uncached: 0,
      cacheRead: 0,
      cacheWrite: 0,
      output: 0,
      thinking: 0,
      calls: 0,
      cost: 0,
      savings: 0,
      priced: false,
      ttftSum: 0,
      ttftCount: 0,
      streamMs: 0,
      streamOut: 0,
    };
    mAcc.total += recTot;
    mAcc.totalIn += recIn;
    mAcc.uncached += r.input_tokens;
    mAcc.cacheRead += r.cache_read_tokens;
    mAcc.cacheWrite += r.cache_write_tokens;
    mAcc.output += r.output_tokens;
    mAcc.thinking += r.thinking_tokens;
    mAcc.calls += 1;
    if (recCost != null) {
      mAcc.cost += recCost;
      mAcc.priced = true;
    }
    if (recSavings != null) mAcc.savings += recSavings;
    if (r.ttft_ms != null) {
      mAcc.ttftSum += r.ttft_ms;
      mAcc.ttftCount += 1;
    }
    if (effStream != null && effStream > 0 && r.output_tokens > 0) {
      mAcc.streamMs += effStream;
      mAcc.streamOut += r.output_tokens;
    }
    modelMap.set(mKey, mAcc);

    const pAcc = providerMap.get(r.provider) ?? {
      total: 0,
      cacheRead: 0,
      totalIn: 0,
      calls: 0,
      cost: 0,
      priced: false,
    };
    pAcc.total += recTot;
    pAcc.cacheRead += r.cache_read_tokens;
    pAcc.totalIn += recIn;
    pAcc.calls += 1;
    if (recCost != null) {
      pAcc.cost += recCost;
      pAcc.priced = true;
    }
    providerMap.set(r.provider, pAcc);

    if (r.task_id) {
      const tAcc = taskAccMap.get(r.task_id) ?? {
        total: 0,
        cacheRead: 0,
        totalIn: 0,
        calls: 0,
        cost: 0,
        priced: false,
      };
      tAcc.total += recTot;
      tAcc.cacheRead += r.cache_read_tokens;
      tAcc.totalIn += recIn;
      tAcc.calls += 1;
      if (recCost != null) {
        tAcc.cost += recCost;
        tAcc.priced = true;
      }
      taskAccMap.set(r.task_id, tAcc);
    }

    const sKey = r.task_id
      ? `task:${r.task_id}`
      : r.run_id
      ? `run:${r.run_id}`
      : `call:${r.id}`;
    const list = sessionGroups.get(sKey) ?? [];
    list.push(r);
    sessionGroups.set(sKey, list);
  }

  // 3. Daily series
  const chartEnd = dateFilter ?? todayKey;
  let chartDays = 30;
  if (dateFilter) {
    chartDays = range === "today" ? 1 : 7;
  } else if (range === "today") {
    chartDays = 1;
  } else if (range === "7d") {
    chartDays = 7;
  } else if (range === "30d") {
    chartDays = 30;
  } else if (earliestKey && earliestKey <= todayKey) {
    const diff = Math.round(
      (Date.parse(`${todayKey}T00:00:00Z`) - Date.parse(`${earliestKey}T00:00:00Z`)) / 86_400_000
    );
    chartDays = Math.min(60, Math.max(7, diff + 1));
  }

  const daily_series: DailyUsagePoint[] = [];
  for (let i = chartDays - 1; i >= 0; i--) {
    const dk = addUtcDays(chartEnd, -i);
    const acc = dailyMap.get(dk);
    if (acc) {
      const totIn = acc.uncached + acc.cacheRead + acc.cacheWrite;
      daily_series.push({
        date: dk,
        total_tokens: acc.total,
        uncached_input_tokens: acc.uncached,
        cache_read_tokens: acc.cacheRead,
        cache_write_tokens: acc.cacheWrite,
        output_tokens: acc.output,
        cache_hit_pct: totIn > 0 ? roundPct((acc.cacheRead / totIn) * 100) : null,
        cost_usd: roundUsd(acc.cost),
        cache_savings_usd: roundUsd(acc.savings),
        priced_calls: acc.pricedCalls,
        call_count: acc.calls,
      });
    } else {
      daily_series.push({
        date: dk,
        total_tokens: 0,
        uncached_input_tokens: 0,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        output_tokens: 0,
        cache_hit_pct: null,
        cost_usd: 0,
        cache_savings_usd: 0,
        priced_calls: 0,
        call_count: 0,
      });
    }
  }

  // 4. Model usage
  const model_usage: ModelUsageSummary[] = Array.from(modelMap.entries())
    .map(([model, acc]) => ({
      model,
      provider: acc.provider,
      total_tokens: acc.total,
      total_input_tokens: acc.totalIn,
      uncached_input_tokens: acc.uncached,
      cache_read_tokens: acc.cacheRead,
      cache_write_tokens: acc.cacheWrite,
      output_tokens: acc.output,
      thinking_tokens: acc.thinking,
      call_count: acc.calls,
      cache_hit_pct: acc.totalIn > 0 ? roundPct((acc.cacheRead / acc.totalIn) * 100) : null,
      share_pct: total_tokens > 0 ? roundPct((acc.total / total_tokens) * 100) : 0,
      cost_usd: acc.priced ? roundUsd(acc.cost) : null,
      cache_savings_usd: acc.priced ? roundUsd(acc.savings) : null,
      priced: acc.priced,
      avg_ttft_ms: acc.ttftCount > 0 ? roundPct(acc.ttftSum / acc.ttftCount) : null,
      avg_tps:
        acc.streamMs > 0 && acc.streamOut > 0
          ? roundPct(acc.streamOut / (acc.streamMs / 1000))
          : null,
    }))
    .sort((a, b) => b.total_tokens - a.total_tokens || b.call_count - a.call_count);

  // 5. Token breakdown (5 slices)
  const response_tokens = Math.max(0, output_tokens - thinking_tokens);
  const token_breakdown: TokenBreakdownItem[] = (
    [
      ["cache_read", "KV-Cache 命中读", "#10b981", cache_read_tokens],
      ["uncached_input", "未缓存新输入", "#3b82f6", uncached_input_tokens],
      ["cache_write", "KV-Cache 写入", "#a855f7", cache_write_tokens],
      ["thinking", "模型思考输出", "#ec4899", thinking_tokens],
      ["response", "模型回复输出", "#f59e0b", response_tokens],
    ] as const
  ).map(([key, label, color, tokens]) => ({
    key,
    label,
    color,
    tokens,
    pct: total_tokens > 0 ? roundPct((tokens / total_tokens) * 100) : 0,
  }));

  // 6. Timing breakdown
  const total_active_sec = roundSec(active_duration_ms / 1000);
  const boundedWait = Math.min(roundSec(ttftSum / 1000), total_active_sec);
  const boundedStream = Math.min(
    roundSec(streamMsSum / 1000),
    Math.max(0, total_active_sec - boundedWait)
  );
  const boundedTool = Math.min(
    roundSec(tool_exec_ms / 1000),
    Math.max(0, total_active_sec - boundedWait - boundedStream)
  );
  const otherSec = roundSec(
    Math.max(0, total_active_sec - boundedWait - boundedStream - boundedTool)
  );

  const timing_items: TimingBreakdownItem[] = (
    [
      ["wait_ttft", "首字等待 (TTFT)", "#3b82f6", boundedWait, ttftCount],
      ["streaming", "模型生成流式", "#a855f7", boundedStream, scoped.length],
      ["tool_exec", "工具与命令执行", "#10b981", boundedTool, total_tool_calls],
      ["other", "调度与上下文开销", "#64748b", otherSec, 0],
    ] as const
  ).map(([key, label, color, sec, count]) => ({
    key,
    label,
    color,
    sec,
    pct: total_active_sec > 0 ? roundPct((sec / total_active_sec) * 100) : 0,
    count,
  }));

  const avg_ttft_ms = ttftCount > 0 ? roundPct(ttftSum / ttftCount) : null;
  const avg_output_tps =
    streamMsSum > 0 && streamOutSum > 0 ? roundPct(streamOutSum / (streamMsSum / 1000)) : null;

  // 7. Providers breakdown
  const provider_usage: ProviderUsageSummary[] = Array.from(providerMap.entries())
    .map(([provider, acc]) => ({
      provider,
      total_tokens: acc.total,
      cache_read_tokens: acc.cacheRead,
      total_input_tokens: acc.totalIn,
      cache_hit_pct: acc.totalIn > 0 ? roundPct((acc.cacheRead / acc.totalIn) * 100) : null,
      call_count: acc.calls,
      cost_usd: acc.priced ? roundUsd(acc.cost) : null,
      priced: acc.priced,
    }))
    .sort((a, b) => b.total_tokens - a.total_tokens);

  // 8. Tool calls rank
  const toolCounts = new Map<string, number>();
  let auditToolTotal = 0;
  for (const ev of auditEvents) {
    const dk = ev.created_at.slice(0, 10);
    const inWin = dateFilter
      ? dk === dateFilter
      : (!startKey || dk >= startKey) && dk <= todayKey;
    if (!inWin) continue;
    let label: string | null = null;
    if (ev.event_type === "runtime.tool_call") {
      const tn = ev.payload?.tool_name;
      if (typeof tn === "string" && tn) label = tn;
    } else if (
      ev.event_type === "task.claimed" ||
      ev.event_type === "task.handoff" ||
      ev.event_type === "lease.acquired" ||
      ev.event_type === "context.patch_proposed" ||
      ev.event_type === "discussion.message_posted" ||
      ev.event_type === "approval.requested" ||
      ev.event_type === "worktree.created"
    ) {
      label = ev.event_type;
    }
    if (label) {
      toolCounts.set(label, (toolCounts.get(label) ?? 0) + 1);
      auditToolTotal += 1;
    }
  }
  for (const r of scoped) {
    const names = (r.metadata as { tool_names?: unknown } | undefined)?.tool_names;
    if (Array.isArray(names)) {
      for (const n of names) {
        if (typeof n === "string" && n.trim()) {
          toolCounts.set(n.trim(), (toolCounts.get(n.trim()) ?? 0) + 1);
        }
      }
    }
  }
  const tool_calls_rank: RankedMetricItem[] = Array.from(toolCounts.entries())
    .map(([name, count]) => ({ name, count }))
    .sort((a, b) => b.count - a.count || a.name.localeCompare(b.name))
    .slice(0, 10);

  // 9. Top tasks
  const taskMap = new Map(tasks.map((t) => [t.id, t]));
  const runMap = new Map(runs.map((r) => [r.id, r]));

  const task_usage_rank: RankedMetricItem[] = Array.from(taskAccMap.entries())
    .map(([tid, acc]) => {
      const task = taskMap.get(tid);
      return {
        name: task?.title ?? tid,
        count: acc.total,
        secondary_value: acc.totalIn > 0 ? roundPct((acc.cacheRead / acc.totalIn) * 100) : null,
        detail: acc.priced ? `$${roundUsd(acc.cost).toFixed(4)}` : null,
      };
    })
    .sort((a, b) => b.count - a.count)
    .slice(0, 10);

  // 10. Sessions
  const sessions: TelemetrySessionSummary[] = Array.from(sessionGroups.entries())
    .map(([key, recs]) => {
      const sorted = [...recs].sort((a, b) => b.created_at.localeCompare(a.created_at));
      const latest = sorted[0];
      let kind = "call";
      let run_id: string | null = null;
      let task_id: string | null = latest.task_id ?? null;
      let title = `${latest.model} (${latest.phase})`;
      let status = "done";
      let steps_count = 1;

      if (latest.task_id) {
        kind = "task";
        const t = taskMap.get(latest.task_id);
        title = t?.title ?? `Task ${latest.task_id.slice(0, 8)}`;
        status = t?.status ?? "done";
        run_id = latest.run_id ?? null;
        const distinctRuns = new Set(
          sorted.map((r) => r.run_id).filter((id): id is string => Boolean(id))
        );
        steps_count = Math.max(1, distinctRuns.size);
      } else if (latest.run_id) {
        kind = "run";
        run_id = latest.run_id;
        const run = runMap.get(latest.run_id);
        const entryId = run?.compiled_plan.entry_task_ids[0];
        const entryTask = entryId ? taskMap.get(entryId) : undefined;
        title = entryTask
          ? `Run · ${entryTask.title}`
          : `Run ${latest.run_id.slice(0, 8)}`;
        status = run?.status ?? "completed";
        steps_count = run?.compiled_plan.included_task_ids.length ?? sorted.length;
      }

      let sTot = 0;
      let sIn = 0;
      let sUncached = 0;
      let sCr = 0;
      let sCw = 0;
      let sOut = 0;
      let sThink = 0;
      let sCost = 0;
      let sSavings = 0;
      let sPriced = false;
      let sDurMs = 0;
      let sTtftSum = 0;
      let sTtftCnt = 0;
      let sStreamMs = 0;
      let sStreamOut = 0;
      const sModelMap = new Map<string, ModelAcc>();
      const recent_calls: TelemetryRecentCall[] = [];

      sorted.forEach((r, idx) => {
        const rIn = r.input_tokens + r.cache_read_tokens + r.cache_write_tokens;
        const rTot = rIn + r.output_tokens;
        const est = estimateUsageCost(
          r.model,
          r.input_tokens,
          r.cache_read_tokens,
          r.cache_write_tokens,
          r.output_tokens
        );
        const rCost = r.cost_usd ?? est.costUsd;
        const rSav = r.cache_savings_usd ?? est.savingsUsd;

        sTot += rTot;
        sIn += rIn;
        sUncached += r.input_tokens;
        sCr += r.cache_read_tokens;
        sCw += r.cache_write_tokens;
        sOut += r.output_tokens;
        sThink += r.thinking_tokens;
        sDurMs += r.duration_ms;
        if (rCost != null) {
          sCost += rCost;
          sPriced = true;
        }
        if (rSav != null) sSavings += rSav;
        if (r.ttft_ms != null) {
          sTtftSum += r.ttft_ms;
          sTtftCnt += 1;
        }
        const effSt =
          r.streaming_ms ??
          (r.duration_ms > 0 ? Math.max(1, r.duration_ms - (r.ttft_ms ?? 0)) : null);
        if (effSt != null && effSt > 0 && r.output_tokens > 0) {
          sStreamMs += effSt;
          sStreamOut += r.output_tokens;
        }

        const ma = sModelMap.get(r.model) ?? {
          provider: r.provider,
          total: 0,
          totalIn: 0,
          uncached: 0,
          cacheRead: 0,
          cacheWrite: 0,
          output: 0,
          thinking: 0,
          calls: 0,
          cost: 0,
          savings: 0,
          priced: false,
          ttftSum: 0,
          ttftCount: 0,
          streamMs: 0,
          streamOut: 0,
        };
        ma.total += rTot;
        ma.totalIn += rIn;
        ma.uncached += r.input_tokens;
        ma.cacheRead += r.cache_read_tokens;
        ma.cacheWrite += r.cache_write_tokens;
        ma.output += r.output_tokens;
        ma.thinking += r.thinking_tokens;
        ma.calls += 1;
        if (rCost != null) {
          ma.cost += rCost;
          ma.priced = true;
        }
        if (rSav != null) ma.savings += rSav;
        sModelMap.set(r.model, ma);

        if (idx < 25) {
          recent_calls.push({
            id: r.id,
            model: r.model,
            provider: r.provider,
            phase: r.phase,
            total_input_tokens: rIn,
            uncached_input_tokens: r.input_tokens,
            cache_read_tokens: r.cache_read_tokens,
            cache_write_tokens: r.cache_write_tokens,
            output_tokens: r.output_tokens,
            thinking_tokens: r.thinking_tokens,
            cache_hit_pct: rIn > 0 ? roundPct((r.cache_read_tokens / rIn) * 100) : null,
            ttft_ms: r.ttft_ms ?? null,
            duration_ms: r.duration_ms,
            tps:
              effSt != null && effSt > 0 && r.output_tokens > 0
                ? roundPct(r.output_tokens / (effSt / 1000))
                : null,
            cost_usd: rCost != null ? roundUsd(rCost) : null,
            estimated: r.estimated,
            created_at: r.created_at,
          });
        }
      });

      const sModels: ModelUsageSummary[] = Array.from(sModelMap.entries())
        .map(([model, acc]) => ({
          model,
          provider: acc.provider,
          total_tokens: acc.total,
          total_input_tokens: acc.totalIn,
          uncached_input_tokens: acc.uncached,
          cache_read_tokens: acc.cacheRead,
          cache_write_tokens: acc.cacheWrite,
          output_tokens: acc.output,
          thinking_tokens: acc.thinking,
          call_count: acc.calls,
          cache_hit_pct: acc.totalIn > 0 ? roundPct((acc.cacheRead / acc.totalIn) * 100) : null,
          share_pct: sTot > 0 ? roundPct((acc.total / sTot) * 100) : 0,
          cost_usd: acc.priced ? roundUsd(acc.cost) : null,
          cache_savings_usd: acc.priced ? roundUsd(acc.savings) : null,
          priced: acc.priced,
          avg_ttft_ms: null,
          avg_tps: null,
        }))
        .sort((a, b) => b.total_tokens - a.total_tokens);

      const latestIn =
        latest.input_tokens + latest.cache_read_tokens + latest.cache_write_tokens;
      const latestTot = latestIn + latest.output_tokens;
      const ctxWin = latest.context_window ?? defaultContextWindow(latest.model);
      const ctxUsed = latest.context_used_tokens ?? latestTot;
      const ctxPct = ctxWin > 0 ? roundPct(Math.min(100, (ctxUsed / ctxWin) * 100)) : null;

      return {
        id: key,
        kind,
        title,
        run_id,
        task_id,
        provider: latest.provider,
        model: latest.model,
        status,
        calls: sorted.length,
        steps_count,
        total_tokens: sTot,
        total_input_tokens: sIn,
        uncached_input_tokens: sUncached,
        cache_read_tokens: sCr,
        cache_write_tokens: sCw,
        output_tokens: sOut,
        thinking_tokens: sThink,
        cache_hit_pct: sIn > 0 ? roundPct((sCr / sIn) * 100) : null,
        latest_cache_hit_pct:
          latestIn > 0 ? roundPct((latest.cache_read_tokens / latestIn) * 100) : null,
        context_window: ctxWin,
        context_used_tokens: ctxUsed,
        context_pct: ctxPct,
        cost_usd: sPriced ? roundUsd(sCost) : null,
        cache_savings_usd: sPriced ? roundUsd(sSavings) : null,
        priced: sPriced,
        duration_sec: roundSec(sDurMs / 1000),
        avg_ttft_ms: sTtftCnt > 0 ? roundPct(sTtftSum / sTtftCnt) : null,
        avg_tps:
          sStreamMs > 0 && sStreamOut > 0
            ? roundPct(sStreamOut / (sStreamMs / 1000))
            : null,
        last_activity_at: latest.created_at,
        date_key: latest.created_at.slice(0, 10),
        models: sModels,
        recent_calls,
      };
    })
    .sort((a, b) => b.last_activity_at.localeCompare(a.last_activity_at));

  const master_context_tokens = docs.reduce(
    (sum, d) => sum + estimateTextTokens(d.content),
    0
  );
  const pinned_docs_tokens = docs
    .filter((d) => d.pinned)
    .reduce((sum, d) => sum + estimateTextTokens(d.content), 0);

  return {
    workspace_id: workspaceId,
    generated_at: now.toISOString(),
    date_range: dateRange,
    kpis: {
      total_calls: scoped.length,
      total_runs: runs.length,
      active_runs: runs.filter(
        (r) => r.status === "running" || r.status === "waiting_approval"
      ).length,
      total_tasks: tasks.length,
      completed_tasks: tasks.filter((t) => t.status === "done").length,
      total_tokens,
      total_input_tokens,
      uncached_input_tokens,
      cache_read_tokens,
      cache_write_tokens,
      output_tokens,
      thinking_tokens,
      response_tokens,
      cache_hit_pct:
        total_input_tokens > 0
          ? roundPct((cache_read_tokens / total_input_tokens) * 100)
          : null,
      cache_hit_calls,
      evaluated_cache_calls,
      total_cost_usd: priced_calls > 0 ? roundUsd(total_cost_sum) : null,
      cache_savings_usd: priced_calls > 0 ? roundUsd(cache_savings_sum) : null,
      priced_calls,
      total_tool_calls: Math.max(total_tool_calls, auditToolTotal),
      tool_exec_sec: roundSec(tool_exec_ms / 1000),
      active_duration_sec: total_active_sec,
      avg_ttft_ms,
      avg_output_tps,
      master_context_tokens,
      master_context_docs_count: docs.length,
      pinned_docs_tokens,
    },
    daily_series,
    activity_heatmap,
    model_usage,
    token_breakdown,
    timing_breakdown: {
      total_sec: total_active_sec,
      avg_output_tps,
      avg_ttft_ms,
      items: timing_items,
    },
    provider_usage,
    tool_calls_rank,
    task_usage_rank,
    sessions,
  };
}
