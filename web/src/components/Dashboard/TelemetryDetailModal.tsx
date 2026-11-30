import { useEffect } from "react";
import { Gauge, Sparkles, X } from "lucide-react";
import { useI18n } from "../../i18n";
import type { DashboardSettings, TelemetrySessionSummary } from "../../types";
import {
  formatCurrency,
  formatDurationHuman,
  formatDurationMs,
  formatPct,
  formatTokens,
} from "../../utils/dashboardAggregator";

interface TelemetryDetailModalProps {
  session: TelemetrySessionSummary | null;
  settings: DashboardSettings;
  onClose: () => void;
}

export function TelemetryDetailModal({
  session,
  settings,
  onClose,
}: TelemetryDetailModalProps) {
  const { t } = useI18n();

  useEffect(() => {
    if (!session) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [session, onClose]);

  if (!session) return null;

  const budget = settings.customBudget ?? session.context_window ?? null;
  const effectiveFillPct =
    session.context_used_tokens != null && budget && budget > 0
      ? Math.min(100, (session.context_used_tokens / budget) * 100)
      : session.context_pct;

  const barDenom =
    session.cache_read_tokens +
      session.uncached_input_tokens +
      session.cache_write_tokens +
      session.output_tokens || 1;
  const seg = (v: number) => Math.max(0, (v / barDenom) * 100);

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/55 p-4 backdrop-blur-xs"
      onClick={onClose}
    >
      <div
        className="flex max-h-[88vh] w-full max-w-4xl flex-col overflow-hidden rounded-2xl border border-zinc-200 bg-white shadow-2xl dark:border-zinc-800 dark:bg-zinc-900"
        onClick={(e) => e.stopPropagation()}
      >
        {/* Header */}
        <div className="flex items-start justify-between gap-3 border-b border-zinc-200 px-5 py-4 dark:border-zinc-800">
          <div className="min-w-0">
            <div className="flex flex-wrap items-center gap-2">
              <span className="rounded bg-indigo-500/10 px-2 py-0.5 font-mono text-[11px] font-semibold uppercase text-indigo-700 dark:text-indigo-300">
                {session.kind}
              </span>
              <span className="rounded bg-emerald-500/10 px-2 py-0.5 font-mono text-[11px] text-emerald-700 dark:text-emerald-300">
                {session.status}
              </span>
              <span className="rounded bg-zinc-100 px-2 py-0.5 font-mono text-[11px] uppercase text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300">
                {session.provider}
              </span>
              <span className="font-mono text-xs text-zinc-500">{session.model}</span>
            </div>
            <h3 className="mt-1 truncate text-base font-bold text-zinc-900 dark:text-zinc-100">
              {session.title}
            </h3>
          </div>
          <button
            type="button"
            onClick={onClose}
            className="rounded-lg p-1.5 text-zinc-400 transition hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        <div className="flex-1 space-y-4 overflow-y-auto p-5">
          {/* Context Window & 4-segment KV-Cache bar */}
          <div className="rounded-xl border border-zinc-200/80 bg-zinc-50/70 p-4 dark:border-zinc-800 dark:bg-zinc-950/60">
            <div className="mb-2 flex flex-wrap items-center justify-between gap-2 text-xs">
              <span className="font-semibold text-zinc-900 dark:text-zinc-100">
                {t("上下文窗口水位与 Token 构成", "Context Window Footprint & KV-Cache")}
              </span>
              <span className="font-mono text-zinc-600 dark:text-zinc-300">
                {formatTokens(session.context_used_tokens ?? 0)} /{" "}
                {budget ? formatTokens(budget) : "—"} (
                <strong className="text-indigo-600 dark:text-indigo-400">
                  {formatPct(effectiveFillPct)}
                </strong>
                )
              </span>
            </div>

            <div className="flex h-3 w-full overflow-hidden rounded-full bg-zinc-200 dark:bg-zinc-800">
              <div
                style={{ width: `${seg(session.cache_read_tokens)}%` }}
                className="bg-emerald-500"
                title="KV-Cache Read"
              />
              <div
                style={{ width: `${seg(session.uncached_input_tokens)}%` }}
                className="bg-blue-500"
                title="Uncached Input"
              />
              <div
                style={{ width: `${seg(session.cache_write_tokens)}%` }}
                className="bg-purple-500"
                title="KV-Cache Write"
              />
              <div
                style={{ width: `${seg(session.output_tokens)}%` }}
                className="bg-amber-500"
                title="Output"
              />
            </div>

            <div className="mt-2.5 flex flex-wrap gap-x-4 gap-y-1 text-[11px] text-zinc-600 dark:text-zinc-300">
              <span className="flex items-center gap-1.5">
                <span className="h-2 w-2 rounded-xs bg-emerald-500" />
                KV-Cache Read: <strong className="font-mono">{formatTokens(session.cache_read_tokens)}</strong>
              </span>
              <span className="flex items-center gap-1.5">
                <span className="h-2 w-2 rounded-xs bg-blue-500" />
                Uncached Input: <strong className="font-mono">{formatTokens(session.uncached_input_tokens)}</strong>
              </span>
              <span className="flex items-center gap-1.5">
                <span className="h-2 w-2 rounded-xs bg-purple-500" />
                Cache Write: <strong className="font-mono">{formatTokens(session.cache_write_tokens)}</strong>
              </span>
              <span className="flex items-center gap-1.5">
                <span className="h-2 w-2 rounded-xs bg-amber-500" />
                Output: <strong className="font-mono">{formatTokens(session.output_tokens)}</strong>
              </span>
            </div>
          </div>

          {/* 2-col Speed/Latency & KV-Cache Analysis */}
          <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
            <div className="rounded-xl border border-zinc-200/80 p-4 dark:border-zinc-800">
              <div className="mb-2 flex items-center gap-1.5 text-xs font-semibold text-zinc-900 dark:text-zinc-100">
                <Gauge className="h-3.5 w-3.5 text-indigo-500" />
                {t("生成速率与首字延迟", "Generation Speed & Latency")}
              </div>
              <div className="grid grid-cols-2 gap-2 text-xs">
                <div>
                  <div className="text-[11px] text-zinc-400">{t("平均生成速率", "Avg Speed")}</div>
                  <div className="font-mono font-bold text-zinc-900 dark:text-zinc-100">
                    {session.avg_tps != null ? `${session.avg_tps.toFixed(1)} tok/s` : "—"}
                  </div>
                </div>
                <div>
                  <div className="text-[11px] text-zinc-400">{t("平均 TTFT", "Avg TTFT")}</div>
                  <div className="font-mono font-bold text-zinc-900 dark:text-zinc-100">
                    {formatDurationMs(session.avg_ttft_ms)}
                  </div>
                </div>
                <div>
                  <div className="text-[11px] text-zinc-400">{t("总耗时", "Total Duration")}</div>
                  <div className="font-mono font-semibold text-zinc-800 dark:text-zinc-200">
                    {formatDurationHuman(session.duration_sec)}
                  </div>
                </div>
                <div>
                  <div className="text-[11px] text-zinc-400">{t("调用 / 步骤", "Calls / Steps")}</div>
                  <div className="font-mono font-semibold text-zinc-800 dark:text-zinc-200">
                    {session.calls} / {session.steps_count}
                  </div>
                </div>
              </div>
            </div>

            <div className="rounded-xl border border-emerald-200/80 bg-emerald-50/40 p-4 dark:border-emerald-900/60 dark:bg-emerald-950/20">
              <div className="mb-2 flex items-center gap-1.5 text-xs font-semibold text-emerald-800 dark:text-emerald-300">
                <Sparkles className="h-3.5 w-3.5" />
                {t("KV-Cache 命中分析", "KV-Cache Hit Analysis")}
              </div>
              <div className="grid grid-cols-2 gap-2 text-xs">
                <div>
                  <div className="text-[11px] text-zinc-500">{t("综合命中率", "Overall Hit %")}</div>
                  <div className="font-mono text-base font-bold text-emerald-700 dark:text-emerald-300">
                    {formatPct(session.cache_hit_pct)}
                  </div>
                </div>
                <div>
                  <div className="text-[11px] text-zinc-500">{t("缓存节省费用", "Cache Savings")}</div>
                  <div className="font-mono text-base font-bold text-emerald-700 dark:text-emerald-300">
                    {formatCurrency(session.cache_savings_usd, settings)}
                  </div>
                </div>
                <div>
                  <div className="text-[11px] text-zinc-500">{t("总计费用", "Total Cost")}</div>
                  <div className="font-mono font-semibold text-zinc-900 dark:text-zinc-100">
                    {session.priced ? formatCurrency(session.cost_usd, settings) : "—"}
                  </div>
                </div>
                <div>
                  <div className="text-[11px] text-zinc-500">{t("最近一次命中率", "Latest Call Hit")}</div>
                  <div className="font-mono font-semibold text-zinc-900 dark:text-zinc-100">
                    {formatPct(session.latest_cache_hit_pct)}
                  </div>
                </div>
              </div>
            </div>
          </div>

          {/* Recent calls table */}
          <div>
            <h4 className="mb-2 text-xs font-semibold text-zinc-900 dark:text-zinc-100">
              {t("最近调用记录", "Recent LLM Calls")} ({session.recent_calls.length})
            </h4>
            <div className="overflow-x-auto rounded-xl border border-zinc-200 dark:border-zinc-800">
              <table className="w-full text-left text-[11px]">
                <thead className="bg-zinc-50 text-zinc-500 dark:bg-zinc-950 dark:text-zinc-400">
                  <tr>
                    <th className="px-3 py-2 font-medium">{t("阶段", "Phase")}</th>
                    <th className="px-3 py-2 font-medium">{t("模型", "Model")}</th>
                    <th className="px-3 py-2 font-medium text-right">{t("未缓存输入", "Uncached")}</th>
                    <th className="px-3 py-2 font-medium text-right">Cache Read</th>
                    <th className="px-3 py-2 font-medium text-right">Cache Write</th>
                    <th className="px-3 py-2 font-medium text-right">Output</th>
                    <th className="px-3 py-2 font-medium text-right">KV Hit</th>
                    <th className="px-3 py-2 font-medium text-right">TTFT</th>
                    <th className="px-3 py-2 font-medium text-right">{t("耗时", "Dur")}</th>
                    <th className="px-3 py-2 font-medium text-right">{t("费用", "Cost")}</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-zinc-100 dark:divide-zinc-800/80">
                  {session.recent_calls.map((c) => (
                    <tr key={c.id} className="hover:bg-zinc-50/80 dark:hover:bg-zinc-800/40">
                      <td className="px-3 py-2 font-mono text-zinc-600 dark:text-zinc-300">
                        {c.phase}
                        {c.estimated && (
                          <span className="ml-1 rounded bg-amber-500/15 px-1 text-[9px] text-amber-600 dark:text-amber-400">
                            Est
                          </span>
                        )}
                      </td>
                      <td className="px-3 py-2 font-mono font-medium text-zinc-900 dark:text-zinc-100">
                        {c.model}
                      </td>
                      <td className="px-3 py-2 text-right font-mono">
                        {formatTokens(c.uncached_input_tokens)}
                      </td>
                      <td className="px-3 py-2 text-right font-mono text-emerald-600 dark:text-emerald-400">
                        {formatTokens(c.cache_read_tokens)}
                      </td>
                      <td className="px-3 py-2 text-right font-mono text-purple-600 dark:text-purple-400">
                        {formatTokens(c.cache_write_tokens)}
                      </td>
                      <td className="px-3 py-2 text-right font-mono">
                        {formatTokens(c.output_tokens)}
                      </td>
                      <td className="px-3 py-2 text-right font-mono font-semibold text-emerald-600 dark:text-emerald-400">
                        {formatPct(c.cache_hit_pct)}
                      </td>
                      <td className="px-3 py-2 text-right font-mono text-zinc-500">
                        {formatDurationMs(c.ttft_ms)}
                      </td>
                      <td className="px-3 py-2 text-right font-mono text-zinc-500">
                        {formatDurationMs(c.duration_ms)}
                      </td>
                      <td className="px-3 py-2 text-right font-mono font-semibold">
                        {formatCurrency(c.cost_usd, settings)}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
