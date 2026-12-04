import { lazy, Suspense, useState, type ReactNode } from "react";
import { Activity, BarChart3, Cpu, RefreshCw, Settings2, SlidersHorizontal, Sparkles, X } from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { TelemetrySessionSummary } from "../../types";
import { formatCurrency, formatDurationMs, formatPct, formatTokens } from "../../utils/dashboardAggregator";
import { EmptyState, Field } from "../shared/ui";
import { ActivityHeatmap } from "./ActivityHeatmap";
import { DailyUsageChart } from "./DailyUsageChart";
import { ModelUsageCard } from "./ModelUsageCard";
import { TelemetrySessionsSection } from "./TelemetrySessionsSection";
import { TimingBreakdownCard } from "./TimingBreakdownCard";
import { TokenCacheCard } from "./TokenCacheCard";

const TelemetryDetailModal = lazy(() => import("./TelemetryDetailModal").then((m) => ({ default: m.TelemetryDetailModal })));

interface DashboardViewProps { store: LokiroStore; }

function RankCard({ title, empty, barCls, items }: {
  title: ReactNode;
  empty: string;
  barCls: string;
  items: Array<{ key: string; left: ReactNode; right: ReactNode; pct: number }>;
}) {
  return (
    <div className="lk-card">
      <h3 className="mb-3 flex items-center gap-1.5 lk-heading">{title}</h3>
      {items.length === 0 ? (
        <p className="text-xs text-zinc-500">{empty}</p>
      ) : (
        <div className="space-y-2.5">
          {items.map((it) => (
            <div key={it.key} className="space-y-1 text-xs">
              <div className="lk-row-between flex-nowrap">{it.left}{it.right}</div>
              <div className="h-1.5 w-full overflow-hidden rounded-full bg-zinc-100 dark:bg-zinc-800">
                <div className={`h-full rounded-full ${barCls}`} style={{ width: `${Math.max(4, it.pct)}%` }} />
              </div>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}

export function DashboardView({ store }: DashboardViewProps) {
  const { t } = useI18n();
  const [showSettings, setShowSettings] = useState(false);
  const [selectedSession, setSelectedSession] = useState<TelemetrySessionSummary | null>(null);

  const snap = store.dashboard;
  const settings = store.dashboardSettings;
  const kpis = snap?.kpis;
  const ranges = [
    { id: "today", label: t("今天", "Today") },
    { id: "7d", label: t("近 7 天", "7 Days") },
    { id: "30d", label: t("近 30 天", "30 Days") },
    { id: "all", label: t("全部", "All") },
  ] as const;

  const maxProv = Math.max(1, ...(snap?.provider_usage.map((p) => p.total_tokens) ?? [1]));
  const maxTool = Math.max(1, ...(snap?.tool_calls_rank.map((i) => i.count) ?? [1]));
  const maxTask = Math.max(1, ...(snap?.task_usage_rank.map((i) => i.count) ?? [1]));

  const kpiCards = kpis && snap ? [
    {
      label: t("总计 Tokens", "Total Tokens"), icon: <Cpu className="h-3.5 w-3.5 text-blue-500" />,
      value: formatTokens(kpis.total_tokens),
      sub: `In ${formatTokens(kpis.total_input_tokens)} · Out ${formatTokens(kpis.output_tokens)}`,
    },
    {
      label: t("KV-Cache 命中率", "KV-Cache Hit Rate"), icon: <Sparkles className="h-3.5 w-3.5" />,
      value: formatPct(kpis.cache_hit_pct),
      sub: `Read ${formatTokens(kpis.cache_read_tokens)} · Write ${formatTokens(kpis.cache_write_tokens)}`,
      highlight: true,
    },
    {
      label: t("预估总成本", "Estimated Cost"), icon: <BarChart3 className="h-3.5 w-3.5 text-amber-500" />,
      value: formatCurrency(kpis.total_cost_usd, settings),
      sub: `${kpis.priced_calls}/${kpis.total_calls} ${t("次已计价", "priced calls")}`,
    },
    {
      label: t("KV-Cache 节省", "Cache Savings"), icon: <Sparkles className="h-3.5 w-3.5 text-emerald-500" />,
      value: formatCurrency(kpis.cache_savings_usd, settings),
      sub: `${kpis.cache_hit_calls} ${t("次调用触发缓存", "calls hit cache")}`,
      valueCls: "text-emerald-600 dark:text-emerald-400",
    },
    {
      label: t("统计任务 & 轮次", "Tasks & LLM Turns"), icon: <Activity className="h-3.5 w-3.5 text-indigo-500" />,
      value: <>{snap.sessions.length} <span className="ml-1 text-xs font-normal text-zinc-400">{t("任务", "tasks")} · {kpis.total_calls} {t("轮", "turns")}</span></>,
      sub: `${kpis.total_tool_calls} ${t("次工具调用", "tool calls")} · ${kpis.completed_tasks}/${kpis.total_tasks} ${t("已完成", "done")}`,
    },
    {
      label: t("生成速率 & TTFT", "Speed & TTFT"), icon: <Activity className="h-3.5 w-3.5 text-purple-500" />,
      value: <>{kpis.avg_output_tps != null ? kpis.avg_output_tps.toFixed(1) : "—"} <span className="ml-1 text-xs font-normal text-zinc-400">tok/s</span></>,
      sub: `TTFT ${formatDurationMs(kpis.avg_ttft_ms)}`,
    },
  ] : [];

  return (
    <div className="h-full overflow-y-auto px-4 py-4 md:px-6">
      <div className="mx-auto max-w-[1440px] space-y-4">
        <div className="lk-card flex flex-col gap-3 py-3 lg:flex-row lg:items-center lg:justify-between">
          <div className="lk-row gap-3">
            <div className="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl bg-indigo-600/10 text-indigo-600 dark:bg-indigo-500/15 dark:text-indigo-400"><BarChart3 className="h-4.5 w-4.5" /></div>
            <div>
              <div className="lk-row">
                <h2 className="lk-heading font-bold">{t("Token 与 KV-Cache 可观测看板", "Token & KV-Cache Observability Dashboard")}</h2>
                <span className={`lk-badge ${store.backendMode === "live" ? "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300" : "bg-amber-500/10 text-amber-700 dark:text-amber-300"}`}>
                  <span className={`h-1.5 w-1.5 rounded-full ${store.backendMode === "live" ? "animate-pulse bg-emerald-500" : "bg-amber-500"}`} />
                  {store.backendMode === "live" ? t("实时遥测", "Live Telemetry") : t("演示遥测", "Demo Telemetry")}
                </span>
              </div>
              <p className="lk-muted">
                {store.activeWorkspace?.name ?? "lokiro"} · {snap?.date_range ? `${snap.date_range.start_date} ~ ${snap.date_range.end_date}` : store.dashboardError ? t("加载失败", "Load failed") : t("加载中...", "Loading...")}
              </p>
            </div>
          </div>

          <div className="flex flex-wrap items-center gap-2">
            {store.dashboardDateFilter && (
              <button type="button" onClick={() => store.setDashboardDateFilter(null)} className="lk-btn-secondary border-indigo-300 bg-indigo-50 text-indigo-700 hover:bg-indigo-100 dark:border-indigo-500/40 dark:bg-indigo-950/50 dark:text-indigo-300">
                <span>{t("单日筛选:", "Day:")} {store.dashboardDateFilter}</span><X className="h-3.5 w-3.5" />
              </button>
            )}

            <div className="inline-flex rounded-xl border border-zinc-200 bg-zinc-50 p-0.5 text-xs dark:border-zinc-800 dark:bg-zinc-950">
              {ranges.map((r) => (
                <button
                  key={r.id}
                  type="button"
                  onClick={() => { store.setDashboardDateFilter(null); store.setDashboardRange(r.id); }}
                  className={`rounded-lg px-2.5 py-1 font-medium transition ${store.dashboardRange === r.id ? "bg-white text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-zinc-100" : "text-zinc-500 hover:text-zinc-900 dark:text-zinc-400 dark:hover:text-zinc-200"}`}
                >
                  {r.label}
                </button>
              ))}
            </div>

            <button
              type="button"
              onClick={() => setShowSettings((v) => !v)}
              className={`lk-btn-secondary rounded-xl ${showSettings ? "border-indigo-400 bg-indigo-50 text-indigo-700 dark:border-indigo-500/50 dark:bg-indigo-950/40 dark:text-indigo-300" : ""}`}
            >
              <SlidersHorizontal className="h-3.5 w-3.5" /> {t("设置", "Settings")}
            </button>

            <button type="button" onClick={() => void store.refreshDashboard()} disabled={store.dashboardLoading} className="lk-btn-secondary rounded-xl">
              <RefreshCw className={`h-3.5 w-3.5 ${store.dashboardLoading ? "animate-spin" : ""}`} /> {t("刷新", "Refresh")}
            </button>
          </div>
        </div>

        {showSettings && (
          <div className="lk-card grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-4">
            <Field label={t("费用币种", "Display Currency")}>
              <select value={settings.currency} onChange={(e) => store.updateDashboardSettings({ currency: e.target.value === "USD" ? "USD" : "CNY" })} className="lk-input">
                <option value="CNY">CNY (¥)</option>
                <option value="USD">USD ($)</option>
              </select>
            </Field>
            <Field label={t("USD 兑 CNY 汇率", "USD to CNY Rate")}>
              <input
                type="number" step="0.01" min="0.1" value={settings.usdToCny}
                onChange={(e) => { const v = parseFloat(e.target.value); if (Number.isFinite(v) && v > 0) store.updateDashboardSettings({ usdToCny: v }); }}
                className="lk-input font-mono"
              />
            </Field>
            <Field label={t("自定义上下文预算 (Tokens)", "Custom Context Budget (Tokens)")}>
              <input
                type="number" min="1000" step="10000" placeholder={t("默认按模型窗口", "Default per model")} value={settings.customBudget ?? ""}
                onChange={(e) => {
                  const raw = e.target.value.trim();
                  if (!raw) { store.updateDashboardSettings({ customBudget: null }); return; }
                  const n = parseInt(raw, 10);
                  if (Number.isFinite(n) && n > 0) store.updateDashboardSettings({ customBudget: n });
                }}
                className="lk-input font-mono"
              />
            </Field>
            <div className="flex items-end">
              <label className="lk-input flex cursor-pointer items-center justify-between py-2">
                <span className="font-medium text-zinc-700 dark:text-zinc-200">{t("10秒自动刷新", "Auto-Refresh (10s)")}</span>
                <input type="checkbox" checked={settings.autoRefresh} onChange={(e) => store.updateDashboardSettings({ autoRefresh: e.target.checked })} className="h-4 w-4 accent-indigo-600" />
              </label>
            </div>
          </div>
        )}

        {!snap && store.dashboardLoading && (
          <EmptyState icon={<RefreshCw className="h-6 w-6 animate-spin text-indigo-500" />} title={t("正在加载看板遥测数据...", "Loading dashboard telemetry...")} className="bg-white dark:bg-zinc-900/60" />
        )}

        {!snap && !store.dashboardLoading && store.dashboardError && (
          <EmptyState
            title={<span className="text-sm font-semibold text-rose-700 dark:text-rose-300">{t("看板数据加载失败", "Failed to Load Dashboard Telemetry")}</span>}
            description={store.dashboardError}
            className="border-rose-200 bg-rose-50/70 dark:border-rose-500/30 dark:bg-rose-950/20"
            action={
              <button type="button" onClick={() => void store.refreshDashboard()} className="lk-btn-primary bg-rose-600 hover:bg-rose-500">
                <RefreshCw className="h-3.5 w-3.5" /> {t("重试", "Retry")}
              </button>
            }
          />
        )}

        {snap && kpis && kpis.total_calls === 0 && (
          <EmptyState
            icon={<Sparkles className="h-8 w-8 text-indigo-500" />}
            title={t("当前时间范围内暂无 Token 遥测记录", "No LLM Usage Telemetry in This Range")}
            description={t(
              "运行工作流（Mock 或实时 Codex/Gemini/Antigravity Adapter）、执行任务拆解，或通过 MCP `task_submit_handoff` / `POST /telemetry/usage` 上报后，Token 消耗与 KV-Cache 命中指标将自动汇总于此。",
              "Launch any workflow run, decompose a task, or report usage via MCP / REST to start tracking Token & KV-Cache metrics here."
            )}
            className="bg-white/80 dark:bg-zinc-900/40"
          />
        )}

        {snap && kpis && (
          <>
            <div className="grid grid-cols-2 gap-3 md:grid-cols-3 xl:grid-cols-6">
              {kpiCards.map((c) => (
                <div key={c.label} className={`lk-card p-3.5 ${c.highlight ? "border-emerald-200/80 bg-emerald-50/40 dark:border-emerald-900/50 dark:bg-emerald-950/20" : ""}`}>
                  <div className={`lk-row-between flex-nowrap text-[11px] ${c.highlight ? "text-emerald-700 dark:text-emerald-300" : "text-zinc-500 dark:text-zinc-400"}`}>
                    <span>{c.label}</span>{c.icon}
                  </div>
                  <div className={`mt-1.5 font-mono text-xl font-bold ${c.highlight ? "text-emerald-700 dark:text-emerald-300" : c.valueCls ?? "text-zinc-900 dark:text-zinc-100"}`}>{c.value}</div>
                  <div className={`mt-1 truncate text-[10px] ${c.highlight ? "text-emerald-700/80 dark:text-emerald-400/80" : "text-zinc-500 dark:text-zinc-400"}`}>{c.sub}</div>
                </div>
              ))}
            </div>

            <div className="grid grid-cols-1 gap-4 lg:grid-cols-3">
              <div className="grid grid-cols-1 gap-4 md:grid-cols-2 lg:col-span-2">
                <DailyUsageChart series={snap.daily_series} settings={settings} dateFilter={store.dashboardDateFilter} onSelectDate={store.setDashboardDateFilter} />
                <ActivityHeatmap cells={snap.activity_heatmap} dateFilter={store.dashboardDateFilter} onSelectDate={store.setDashboardDateFilter} />
              </div>
              <ModelUsageCard models={snap.model_usage} totalTokens={kpis.total_tokens} settings={settings} />
              <div className="grid grid-cols-1 gap-4 md:grid-cols-2 lg:col-span-2">
                <TokenCacheCard kpis={kpis} breakdown={snap.token_breakdown} settings={settings} />
                <TimingBreakdownCard timing={snap.timing_breakdown} />
              </div>
            </div>

            <div className="grid grid-cols-1 gap-4 lg:grid-cols-3">
              <RankCard
                title={t("按 Provider 用量排行", "Usage by Provider")}
                empty={t("暂无数据", "No data")}
                barCls="bg-indigo-500"
                items={snap.provider_usage.map((p) => ({
                  key: p.provider,
                  left: <span className="font-mono font-semibold uppercase text-zinc-800 dark:text-zinc-200">{p.provider}</span>,
                  right: <span className="font-mono text-[11px] text-zinc-500">{formatTokens(p.total_tokens)} · KV <span className="text-emerald-600 dark:text-emerald-400">{formatPct(p.cache_hit_pct)}</span> · {p.priced ? formatCurrency(p.cost_usd, settings) : "—"}</span>,
                  pct: (p.total_tokens / maxProv) * 100,
                }))}
              />
              <RankCard
                title={<><Settings2 className="h-3.5 w-3.5 text-amber-500" /> {t("工具与 MCP 调用排行", "Tool & MCP Calls")}</>}
                empty={t("时间窗内暂无工具事件", "No tool events in window")}
                barCls="bg-amber-500"
                items={snap.tool_calls_rank.slice(0, 6).map((item) => ({
                  key: item.name,
                  left: <span className="truncate font-mono text-zinc-800 dark:text-zinc-200">{item.name}</span>,
                  right: <span className="font-mono font-semibold text-zinc-600 dark:text-zinc-300">{item.count}</span>,
                  pct: (item.count / maxTool) * 100,
                }))}
              />
              <RankCard
                title={t("高消耗任务排行", "Top Tasks by Token Usage")}
                empty={t("暂无任务用量", "No task usage")}
                barCls="bg-emerald-500"
                items={snap.task_usage_rank.slice(0, 6).map((item) => ({
                  key: item.name,
                  left: <span className="truncate font-medium text-zinc-800 dark:text-zinc-200">{item.name}</span>,
                  right: <span className="shrink-0 font-mono text-[11px] text-zinc-500">{formatTokens(item.count)} · KV <span className="text-emerald-600 dark:text-emerald-400">{formatPct(item.secondary_value)}</span></span>,
                  pct: (item.count / maxTask) * 100,
                }))}
              />
            </div>

            <TelemetrySessionsSection sessions={snap.sessions} settings={settings} onSelectSession={setSelectedSession} />
          </>
        )}
      </div>

      {selectedSession && (
        <Suspense fallback={null}>
          <TelemetryDetailModal session={selectedSession} settings={settings} onClose={() => setSelectedSession(null)} />
        </Suspense>
      )}
    </div>
  );
}
