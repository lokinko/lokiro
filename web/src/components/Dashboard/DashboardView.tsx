import { useState } from "react";
import {
  Activity,
  BarChart3,
  Coins,
  Cpu,
  Gauge,
  PiggyBank,
  RefreshCw,
  SlidersHorizontal,
  Sparkles,
  Wrench,
  X,
} from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { TelemetrySessionSummary } from "../../types";
import {
  formatCurrency,
  formatDurationMs,
  formatPct,
  formatTokens,
} from "../../utils/dashboardAggregator";
import { ActivityHeatmap } from "./ActivityHeatmap";
import { DailyUsageChart } from "./DailyUsageChart";
import { ModelUsageCard } from "./ModelUsageCard";
import { TelemetryDetailModal } from "./TelemetryDetailModal";
import { TelemetrySessionsSection } from "./TelemetrySessionsSection";
import { TimingBreakdownCard } from "./TimingBreakdownCard";
import { TokenCacheCard } from "./TokenCacheCard";

interface DashboardViewProps {
  store: LokiroStore;
}

export function DashboardView({ store }: DashboardViewProps) {
  const { t } = useI18n();
  const [showSettings, setShowSettings] = useState(false);
  const [selectedSession, setSelectedSession] =
    useState<TelemetrySessionSummary | null>(null);

  const snap = store.dashboard;
  const settings = store.dashboardSettings;

  const ranges = [
    { id: "today", label: t("今天", "Today") },
    { id: "7d", label: t("近 7 天", "7 Days") },
    { id: "30d", label: t("近 30 天", "30 Days") },
    { id: "all", label: t("全部", "All") },
  ] as const;

  const kpis = snap?.kpis;

  const maxProviderTokens = Math.max(
    1,
    ...(snap?.provider_usage.map((p) => p.total_tokens) ?? [1])
  );
  const maxToolCount = Math.max(
    1,
    ...(snap?.tool_calls_rank.map((i) => i.count) ?? [1])
  );
  const maxTaskTokens = Math.max(
    1,
    ...(snap?.task_usage_rank.map((i) => i.count) ?? [1])
  );

  return (
    <div className="h-full overflow-y-auto px-4 py-4 md:px-6">
      <div className="mx-auto max-w-[1440px] space-y-4">
        {/* Top Control Bar */}
        <div className="flex flex-col gap-3 rounded-2xl border border-zinc-200/80 bg-white px-4 py-3 shadow-xs dark:border-zinc-800/80 dark:bg-zinc-900/60 lg:flex-row lg:items-center lg:justify-between">
          <div className="flex items-center gap-3">
            <div className="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl bg-indigo-600/10 text-indigo-600 dark:bg-indigo-500/15 dark:text-indigo-400">
              <BarChart3 className="h-4.5 w-4.5" />
            </div>
            <div>
              <div className="flex items-center gap-2">
                <h2 className="text-sm font-bold text-zinc-900 dark:text-zinc-100">
                  {t("Token 与 KV-Cache 可观测看板", "Token & KV-Cache Observability Dashboard")}
                </h2>
                <span
                  className={`inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[10px] font-medium ${
                    store.backendMode === "live"
                      ? "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300"
                      : "bg-amber-500/10 text-amber-700 dark:text-amber-300"
                  }`}
                >
                  <span
                    className={`h-1.5 w-1.5 rounded-full ${
                      store.backendMode === "live"
                        ? "animate-pulse bg-emerald-500"
                        : "bg-amber-500"
                    }`}
                  />
                  {store.backendMode === "live"
                    ? t("实时遥测", "Live Telemetry")
                    : t("演示遥测", "Demo Telemetry")}
                </span>
              </div>
              <p className="text-[11px] text-zinc-500 dark:text-zinc-400">
                {store.activeWorkspace?.name ?? "lokiro"} ·{" "}
                {snap?.date_range
                  ? `${snap.date_range.start_date} ~ ${snap.date_range.end_date}`
                  : store.dashboardError
                  ? t("加载失败", "Load failed")
                  : t("加载中...", "Loading...")}
              </p>
            </div>
          </div>

          <div className="flex flex-wrap items-center gap-2">
            {store.dashboardDateFilter && (
              <button
                type="button"
                onClick={() => store.setDashboardDateFilter(null)}
                className="inline-flex items-center gap-1 rounded-lg border border-indigo-300 bg-indigo-50 px-2.5 py-1.5 text-xs font-medium text-indigo-700 transition hover:bg-indigo-100 dark:border-indigo-500/40 dark:bg-indigo-950/50 dark:text-indigo-300"
              >
                <span>
                  {t("单日筛选:", "Day:")} {store.dashboardDateFilter}
                </span>
                <X className="h-3.5 w-3.5" />
              </button>
            )}

            {/* Range Tabs */}
            <div className="inline-flex rounded-xl border border-zinc-200 bg-zinc-50 p-0.5 text-xs dark:border-zinc-800 dark:bg-zinc-950">
              {ranges.map((r) => (
                <button
                  key={r.id}
                  type="button"
                  onClick={() => {
                    store.setDashboardDateFilter(null);
                    store.setDashboardRange(r.id);
                  }}
                  className={`rounded-lg px-2.5 py-1 font-medium transition ${
                    store.dashboardRange === r.id
                      ? "bg-white text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-zinc-100"
                      : "text-zinc-500 hover:text-zinc-900 dark:text-zinc-400 dark:hover:text-zinc-200"
                  }`}
                >
                  {r.label}
                </button>
              ))}
            </div>

            {/* Settings Toggle */}
            <button
              type="button"
              onClick={() => setShowSettings((v) => !v)}
              className={`inline-flex items-center gap-1.5 rounded-xl border px-3 py-1.5 text-xs font-medium transition ${
                showSettings
                  ? "border-indigo-400 bg-indigo-50 text-indigo-700 dark:border-indigo-500/50 dark:bg-indigo-950/40 dark:text-indigo-300"
                  : "border-zinc-200 bg-white text-zinc-700 hover:bg-zinc-50 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-300 dark:hover:bg-zinc-800"
              }`}
            >
              <SlidersHorizontal className="h-3.5 w-3.5" />
              {t("设置", "Settings")}
            </button>

            {/* Refresh */}
            <button
              type="button"
              onClick={() => void store.refreshDashboard()}
              disabled={store.dashboardLoading}
              className="inline-flex items-center gap-1.5 rounded-xl border border-zinc-200 bg-white px-3 py-1.5 text-xs font-medium text-zinc-700 transition hover:bg-zinc-50 disabled:opacity-50 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-300 dark:hover:bg-zinc-800"
            >
              <RefreshCw
                className={`h-3.5 w-3.5 ${store.dashboardLoading ? "animate-spin" : ""}`}
              />
              {t("刷新", "Refresh")}
            </button>
          </div>
        </div>

        {/* Collapsible Settings Drawer */}
        {showSettings && (
          <div className="grid grid-cols-1 gap-3 rounded-2xl border border-zinc-200/80 bg-white p-4 shadow-xs dark:border-zinc-800/80 dark:bg-zinc-900/70 sm:grid-cols-2 lg:grid-cols-4">
            <label className="space-y-1 text-xs">
              <span className="font-medium text-zinc-600 dark:text-zinc-300">
                {t("费用币种", "Display Currency")}
              </span>
              <select
                value={settings.currency}
                onChange={(e) =>
                  store.updateDashboardSettings({
                    currency: e.target.value === "USD" ? "USD" : "CNY",
                  })
                }
                className="block w-full rounded-lg border border-zinc-200 bg-zinc-50 px-2.5 py-1.5 text-xs dark:border-zinc-700 dark:bg-zinc-950"
              >
                <option value="CNY">CNY (¥)</option>
                <option value="USD">USD ($)</option>
              </select>
            </label>

            <label className="space-y-1 text-xs">
              <span className="font-medium text-zinc-600 dark:text-zinc-300">
                {t("USD 兑 CNY 汇率", "USD to CNY Rate")}
              </span>
              <input
                type="number"
                step="0.01"
                min="0.1"
                value={settings.usdToCny}
                onChange={(e) => {
                  const val = parseFloat(e.target.value);
                  if (Number.isFinite(val) && val > 0) {
                    store.updateDashboardSettings({ usdToCny: val });
                  }
                }}
                className="block w-full rounded-lg border border-zinc-200 bg-zinc-50 px-2.5 py-1.5 font-mono text-xs dark:border-zinc-700 dark:bg-zinc-950"
              />
            </label>

            <label className="space-y-1 text-xs">
              <span className="font-medium text-zinc-600 dark:text-zinc-300">
                {t("自定义上下文预算 (Tokens)", "Custom Context Budget (Tokens)")}
              </span>
              <input
                type="number"
                min="1000"
                step="10000"
                placeholder={t("默认按模型窗口", "Default per model")}
                value={settings.customBudget ?? ""}
                onChange={(e) => {
                  const raw = e.target.value.trim();
                  if (!raw) {
                    store.updateDashboardSettings({ customBudget: null });
                    return;
                  }
                  const n = parseInt(raw, 10);
                  if (Number.isFinite(n) && n > 0) {
                    store.updateDashboardSettings({ customBudget: n });
                  }
                }}
                className="block w-full rounded-lg border border-zinc-200 bg-zinc-50 px-2.5 py-1.5 font-mono text-xs dark:border-zinc-700 dark:bg-zinc-950"
              />
            </label>

            <div className="flex items-end">
              <label className="flex w-full cursor-pointer items-center justify-between rounded-lg border border-zinc-200 bg-zinc-50 px-3 py-2 text-xs dark:border-zinc-700 dark:bg-zinc-950">
                <span className="font-medium text-zinc-700 dark:text-zinc-200">
                  {t("10秒自动刷新", "Auto-Refresh (10s)")}
                </span>
                <input
                  type="checkbox"
                  checked={settings.autoRefresh}
                  onChange={(e) =>
                    store.updateDashboardSettings({ autoRefresh: e.target.checked })
                  }
                  className="h-4 w-4 accent-indigo-600"
                />
              </label>
            </div>
          </div>
        )}

        {/* Loading & Error states when live dashboard has not loaded yet */}
        {!snap && store.dashboardLoading && (
          <div className="rounded-2xl border border-zinc-200/80 bg-white p-10 text-center dark:border-zinc-800/80 dark:bg-zinc-900/60">
            <RefreshCw className="mx-auto mb-3 h-6 w-6 animate-spin text-indigo-500" />
            <p className="text-xs font-medium text-zinc-600 dark:text-zinc-300">
              {t("正在加载看板遥测数据...", "Loading dashboard telemetry...")}
            </p>
          </div>
        )}

        {!snap && !store.dashboardLoading && store.dashboardError && (
          <div className="rounded-2xl border border-rose-200 bg-rose-50/70 p-8 text-center dark:border-rose-500/30 dark:bg-rose-950/20">
            <h3 className="text-sm font-semibold text-rose-700 dark:text-rose-300">
              {t("看板数据加载失败", "Failed to Load Dashboard Telemetry")}
            </h3>
            <p className="mx-auto mt-1.5 max-w-lg text-xs text-rose-600/90 dark:text-rose-300/80">
              {store.dashboardError}
            </p>
            <button
              type="button"
              onClick={() => void store.refreshDashboard()}
              className="mt-4 inline-flex items-center gap-1.5 rounded-xl bg-rose-600 px-3.5 py-1.5 text-xs font-medium text-white transition hover:bg-rose-500"
            >
              <RefreshCw className="h-3.5 w-3.5" />
              {t("重试", "Retry")}
            </button>
          </div>
        )}

        {/* Graceful empty state when live workspace has 0 usage records */}
        {snap && kpis && kpis.total_calls === 0 ? (
          <div className="rounded-2xl border border-dashed border-zinc-300 bg-white/80 p-10 text-center dark:border-zinc-800 dark:bg-zinc-900/40">
            <Sparkles className="mx-auto mb-3 h-8 w-8 text-indigo-500" />
            <h3 className="text-sm font-semibold text-zinc-900 dark:text-zinc-100">
              {t("当前时间范围内暂无 Token 遥测记录", "No LLM Usage Telemetry in This Range")}
            </h3>
            <p className="mx-auto mt-1.5 max-w-lg text-xs text-zinc-500 dark:text-zinc-400">
              {t(
                "运行工作流（Mock 或实时 Codex/Gemini/Antigravity Adapter）、执行任务拆解，或通过 MCP `task_submit_handoff` / `POST /telemetry/usage` 上报后，Token 消耗与 KV-Cache 命中指标将自动汇总于此。",
                "Launch any workflow run, decompose a task, or report usage via MCP / REST to start tracking Token & KV-Cache metrics here."
              )}
            </p>
          </div>
        ) : null}

        {snap && kpis && (
          <>
            {/* Row 1: 6 KPI Cards */}
            <div className="grid grid-cols-2 gap-3 md:grid-cols-3 xl:grid-cols-6">
              {/* KPI 1: Total Tokens */}
              <div className="rounded-2xl border border-zinc-200/80 bg-white p-3.5 shadow-xs dark:border-zinc-800/80 dark:bg-zinc-900/60">
                <div className="flex items-center justify-between text-[11px] text-zinc-500 dark:text-zinc-400">
                  <span>{t("总计 Tokens", "Total Tokens")}</span>
                  <Cpu className="h-3.5 w-3.5 text-blue-500" />
                </div>
                <div className="mt-1.5 font-mono text-xl font-bold text-zinc-900 dark:text-zinc-100">
                  {formatTokens(kpis.total_tokens)}
                </div>
                <div className="mt-1 truncate text-[10px] text-zinc-500 dark:text-zinc-400">
                  In {formatTokens(kpis.total_input_tokens)} · Out{" "}
                  {formatTokens(kpis.output_tokens)}
                </div>
              </div>

              {/* KPI 2: KV-Cache Hit Rate */}
              <div className="rounded-2xl border border-emerald-200/80 bg-emerald-50/40 p-3.5 shadow-xs dark:border-emerald-900/50 dark:bg-emerald-950/20">
                <div className="flex items-center justify-between text-[11px] text-emerald-700 dark:text-emerald-300">
                  <span>{t("KV-Cache 命中率", "KV-Cache Hit Rate")}</span>
                  <Sparkles className="h-3.5 w-3.5" />
                </div>
                <div className="mt-1.5 font-mono text-xl font-bold text-emerald-700 dark:text-emerald-300">
                  {formatPct(kpis.cache_hit_pct)}
                </div>
                <div className="mt-1 truncate text-[10px] text-emerald-700/80 dark:text-emerald-400/80">
                  Read {formatTokens(kpis.cache_read_tokens)} · Write{" "}
                  {formatTokens(kpis.cache_write_tokens)}
                </div>
              </div>

              {/* KPI 3: Estimated Cost */}
              <div className="rounded-2xl border border-zinc-200/80 bg-white p-3.5 shadow-xs dark:border-zinc-800/80 dark:bg-zinc-900/60">
                <div className="flex items-center justify-between text-[11px] text-zinc-500 dark:text-zinc-400">
                  <span>{t("预估总成本", "Estimated Cost")}</span>
                  <Coins className="h-3.5 w-3.5 text-amber-500" />
                </div>
                <div className="mt-1.5 font-mono text-xl font-bold text-zinc-900 dark:text-zinc-100">
                  {formatCurrency(kpis.total_cost_usd, settings)}
                </div>
                <div className="mt-1 truncate text-[10px] text-zinc-500 dark:text-zinc-400">
                  {kpis.priced_calls}/{kpis.total_calls}{" "}
                  {t("次已计价", "priced calls")}
                </div>
              </div>

              {/* KPI 4: KV-Cache Cost Savings */}
              <div className="rounded-2xl border border-zinc-200/80 bg-white p-3.5 shadow-xs dark:border-zinc-800/80 dark:bg-zinc-900/60">
                <div className="flex items-center justify-between text-[11px] text-zinc-500 dark:text-zinc-400">
                  <span>{t("KV-Cache 节省", "Cache Savings")}</span>
                  <PiggyBank className="h-3.5 w-3.5 text-emerald-500" />
                </div>
                <div className="mt-1.5 font-mono text-xl font-bold text-emerald-600 dark:text-emerald-400">
                  {formatCurrency(kpis.cache_savings_usd, settings)}
                </div>
                <div className="mt-1 truncate text-[10px] text-zinc-500 dark:text-zinc-400">
                  {kpis.cache_hit_calls} {t("次调用触发缓存", "calls hit cache")}
                </div>
              </div>

              {/* KPI 5: Tracked Tasks & LLM Turns */}
              <div className="rounded-2xl border border-zinc-200/80 bg-white p-3.5 shadow-xs dark:border-zinc-800/80 dark:bg-zinc-900/60">
                <div className="flex items-center justify-between text-[11px] text-zinc-500 dark:text-zinc-400">
                  <span>{t("统计任务 & 轮次", "Tasks & LLM Turns")}</span>
                  <Activity className="h-3.5 w-3.5 text-indigo-500" />
                </div>
                <div className="mt-1.5 font-mono text-xl font-bold text-zinc-900 dark:text-zinc-100">
                  {snap.sessions.length}
                  <span className="ml-1 text-xs font-normal text-zinc-400">
                    {t("任务", "tasks")} · {kpis.total_calls} {t("轮", "turns")}
                  </span>
                </div>
                <div className="mt-1 truncate text-[10px] text-zinc-500 dark:text-zinc-400">
                  {kpis.total_tool_calls} {t("次工具调用", "tool calls")} ·{" "}
                  {kpis.completed_tasks}/{kpis.total_tasks} {t("已完成", "done")}
                </div>
              </div>

              {/* KPI 6: Output Speed & TTFT */}
              <div className="rounded-2xl border border-zinc-200/80 bg-white p-3.5 shadow-xs dark:border-zinc-800/80 dark:bg-zinc-900/60">
                <div className="flex items-center justify-between text-[11px] text-zinc-500 dark:text-zinc-400">
                  <span>{t("生成速率 & TTFT", "Speed & TTFT")}</span>
                  <Gauge className="h-3.5 w-3.5 text-purple-500" />
                </div>
                <div className="mt-1.5 font-mono text-xl font-bold text-zinc-900 dark:text-zinc-100">
                  {kpis.avg_output_tps != null
                    ? `${kpis.avg_output_tps.toFixed(1)}`
                    : "—"}
                  <span className="ml-1 text-xs font-normal text-zinc-400">
                    tok/s
                  </span>
                </div>
                <div className="mt-1 truncate text-[10px] text-zinc-500 dark:text-zinc-400">
                  TTFT {formatDurationMs(kpis.avg_ttft_ms)}
                </div>
              </div>
            </div>

            {/* Rows 2-3: 3-Column Bento Analytics Grid */}
            <div className="grid grid-cols-1 gap-4 lg:grid-cols-3">
              {/* Left Top (spans 2 cols -> 2 sub-cards) */}
              <div className="grid grid-cols-1 gap-4 md:grid-cols-2 lg:col-span-2">
                <DailyUsageChart
                  series={snap.daily_series}
                  settings={settings}
                  dateFilter={store.dashboardDateFilter}
                  onSelectDate={store.setDashboardDateFilter}
                />
                <ActivityHeatmap
                  cells={snap.activity_heatmap}
                  dateFilter={store.dashboardDateFilter}
                  onSelectDate={store.setDashboardDateFilter}
                />
              </div>

              {/* Right Column spanning 2 rows on lg+ */}
              <ModelUsageCard
                models={snap.model_usage}
                totalTokens={kpis.total_tokens}
                settings={settings}
              />

              {/* Left Bottom (spans 2 cols -> 2 sub-cards) */}
              <div className="grid grid-cols-1 gap-4 md:grid-cols-2 lg:col-span-2">
                <TokenCacheCard
                  kpis={kpis}
                  breakdown={snap.token_breakdown}
                  settings={settings}
                />
                <TimingBreakdownCard timing={snap.timing_breakdown} />
              </div>
            </div>

            {/* Row 4: 3-Column Ranked Insights */}
            <div className="grid grid-cols-1 gap-4 lg:grid-cols-3">
              {/* Providers */}
              <div className="rounded-2xl border border-zinc-200/80 bg-white p-4 shadow-xs dark:border-zinc-800/80 dark:bg-zinc-900/60">
                <h3 className="mb-3 text-sm font-semibold text-zinc-900 dark:text-zinc-100">
                  {t("按 Provider 用量排行", "Usage by Provider")}
                </h3>
                {snap.provider_usage.length === 0 ? (
                  <p className="text-xs text-zinc-500">{t("暂无数据", "No data")}</p>
                ) : (
                  <div className="space-y-2.5">
                    {snap.provider_usage.map((p) => (
                      <div key={p.provider} className="space-y-1 text-xs">
                        <div className="flex items-center justify-between gap-2">
                          <span className="font-mono font-semibold uppercase text-zinc-800 dark:text-zinc-200">
                            {p.provider}
                          </span>
                          <span className="font-mono text-[11px] text-zinc-500">
                            {formatTokens(p.total_tokens)} · KV{" "}
                            <span className="text-emerald-600 dark:text-emerald-400">
                              {formatPct(p.cache_hit_pct)}
                            </span>{" "}
                            · {p.priced ? formatCurrency(p.cost_usd, settings) : "—"}
                          </span>
                        </div>
                        <div className="h-1.5 w-full overflow-hidden rounded-full bg-zinc-100 dark:bg-zinc-800">
                          <div
                            className="h-full rounded-full bg-indigo-500"
                            style={{
                              width: `${Math.max(
                                4,
                                (p.total_tokens / maxProviderTokens) * 100
                              )}%`,
                            }}
                          />
                        </div>
                      </div>
                    ))}
                  </div>
                )}
              </div>

              {/* Tool & MCP Calls */}
              <div className="rounded-2xl border border-zinc-200/80 bg-white p-4 shadow-xs dark:border-zinc-800/80 dark:bg-zinc-900/60">
                <h3 className="mb-3 flex items-center gap-1.5 text-sm font-semibold text-zinc-900 dark:text-zinc-100">
                  <Wrench className="h-3.5 w-3.5 text-amber-500" />
                  {t("工具与 MCP 调用排行", "Tool & MCP Calls")}
                </h3>
                {snap.tool_calls_rank.length === 0 ? (
                  <p className="text-xs text-zinc-500">
                    {t("时间窗内暂无工具事件", "No tool events in window")}
                  </p>
                ) : (
                  <div className="space-y-2.5">
                    {snap.tool_calls_rank.slice(0, 6).map((item) => (
                      <div key={item.name} className="space-y-1 text-xs">
                        <div className="flex items-center justify-between gap-2">
                          <span className="truncate font-mono text-zinc-800 dark:text-zinc-200">
                            {item.name}
                          </span>
                          <span className="font-mono font-semibold text-zinc-600 dark:text-zinc-300">
                            {item.count}
                          </span>
                        </div>
                        <div className="h-1.5 w-full overflow-hidden rounded-full bg-zinc-100 dark:bg-zinc-800">
                          <div
                            className="h-full rounded-full bg-amber-500"
                            style={{
                              width: `${Math.max(5, (item.count / maxToolCount) * 100)}%`,
                            }}
                          />
                        </div>
                      </div>
                    ))}
                  </div>
                )}
              </div>

              {/* Top Tasks */}
              <div className="rounded-2xl border border-zinc-200/80 bg-white p-4 shadow-xs dark:border-zinc-800/80 dark:bg-zinc-900/60">
                <h3 className="mb-3 text-sm font-semibold text-zinc-900 dark:text-zinc-100">
                  {t("高消耗任务排行", "Top Tasks by Token Usage")}
                </h3>
                {snap.task_usage_rank.length === 0 ? (
                  <p className="text-xs text-zinc-500">{t("暂无任务用量", "No task usage")}</p>
                ) : (
                  <div className="space-y-2.5">
                    {snap.task_usage_rank.slice(0, 6).map((item) => (
                      <div key={item.name} className="space-y-1 text-xs">
                        <div className="flex items-center justify-between gap-2">
                          <span className="truncate font-medium text-zinc-800 dark:text-zinc-200">
                            {item.name}
                          </span>
                          <span className="shrink-0 font-mono text-[11px] text-zinc-500">
                            {formatTokens(item.count)} · KV{" "}
                            <span className="text-emerald-600 dark:text-emerald-400">
                              {formatPct(item.secondary_value)}
                            </span>
                          </span>
                        </div>
                        <div className="h-1.5 w-full overflow-hidden rounded-full bg-zinc-100 dark:bg-zinc-800">
                          <div
                            className="h-full rounded-full bg-emerald-500"
                            style={{
                              width: `${Math.max(5, (item.count / maxTaskTokens) * 100)}%`,
                            }}
                          />
                        </div>
                      </div>
                    ))}
                  </div>
                )}
              </div>
            </div>

            {/* Row 5: Sessions Browser & Detail Modal */}
            <TelemetrySessionsSection
              sessions={snap.sessions}
              settings={settings}
              onSelectSession={setSelectedSession}
            />
          </>
        )}
      </div>

      <TelemetryDetailModal
        session={selectedSession}
        settings={settings}
        onClose={() => setSelectedSession(null)}
      />
    </div>
  );
}
