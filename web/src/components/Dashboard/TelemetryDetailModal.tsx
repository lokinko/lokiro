import { Activity, Sparkles } from "lucide-react";
import { useI18n } from "../../i18n";
import type { DashboardSettings, TelemetrySessionSummary } from "../../types";
import { formatCurrency, formatDurationHuman, formatDurationMs, formatPct, formatTokens } from "../../utils/dashboardAggregator";
import { ModalShell } from "../shared/ModalShell";

export function TelemetryDetailModal({ session, settings, onClose }: {
  session: TelemetrySessionSummary | null; settings: DashboardSettings; onClose: () => void;
}) {
  const { t } = useI18n();
  if (!session) return null;

  const budget = settings.customBudget ?? session.context_window ?? null;
  const fillPct = session.context_used_tokens != null && budget && budget > 0 ? Math.min(100, (session.context_used_tokens / budget) * 100) : session.context_pct;
  const denom = session.cache_read_tokens + session.uncached_input_tokens + session.cache_write_tokens + session.output_tokens || 1;
  const segments = [
    ["KV-Cache Read", session.cache_read_tokens, "bg-emerald-500"], ["Uncached Input", session.uncached_input_tokens, "bg-blue-500"],
    ["Cache Write", session.cache_write_tokens, "bg-purple-500"], ["Output", session.output_tokens, "bg-amber-500"],
  ] as const;
  const speedMetrics = [
    [t("平均生成速率", "Avg Speed"), session.avg_tps != null ? `${session.avg_tps.toFixed(1)} tok/s` : "—"],
    [t("平均 TTFT", "Avg TTFT"), formatDurationMs(session.avg_ttft_ms)],
    [t("总耗时", "Total Duration"), formatDurationHuman(session.duration_sec)],
    [t("调用 / 步骤", "Calls / Steps"), `${session.calls} / ${session.steps_count}`],
  ] as const;
  const cacheMetrics = [
    [t("综合命中率", "Overall Hit %"), formatPct(session.cache_hit_pct), true],
    [t("缓存节省费用", "Cache Savings"), formatCurrency(session.cache_savings_usd, settings), true],
    [t("总计费用", "Total Cost"), session.priced ? formatCurrency(session.cost_usd, settings) : "—", false],
    [t("最近一次命中率", "Latest Call Hit"), formatPct(session.latest_cache_hit_pct), false],
  ] as const;
  const headers = [t("阶段", "Phase"), t("模型", "Model"), t("未缓存输入", "Uncached"), "Cache Read", "Cache Write", "Output", "KV Hit", "TTFT", t("耗时", "Dur"), t("费用", "Cost")];

  return (
    <ModalShell onClose={onClose} maxWidthClass="max-w-4xl" title={session.title}>
      <div className="max-h-[75vh] space-y-4 overflow-y-auto pr-0.5">
        <div className="flex flex-wrap items-center gap-1.5">
          <span className="lk-badge rounded bg-indigo-500/10 font-mono font-semibold uppercase text-indigo-700 dark:text-indigo-300">{session.kind}</span>
          <span className="lk-badge rounded bg-emerald-500/10 font-mono text-emerald-700 dark:text-emerald-300">{session.status}</span>
          <span className="lk-badge rounded bg-zinc-100 font-mono uppercase text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300">{session.provider}</span>
          <span className="font-mono text-xs text-zinc-500">{session.model}</span>
        </div>

        <div className="lk-subcard p-4">
          <div className="lk-row-between mb-2 text-xs">
            <span className="font-semibold lk-tx-strong">{t("上下文窗口水位与 Token 构成", "Context Window Footprint & KV-Cache")}</span>
            <span className="font-mono lk-tx">{formatTokens(session.context_used_tokens ?? 0)} / {budget ? formatTokens(budget) : "—"} (<strong className="text-indigo-600 dark:text-indigo-400">{formatPct(fillPct)}</strong>)</span>
          </div>
          <div className="flex h-3 w-full overflow-hidden rounded-full bg-zinc-200 dark:bg-zinc-800">
            {segments.map(([label, val, cls]) => <div key={label} style={{ width: `${Math.max(0, (val / denom) * 100)}%` }} className={cls} title={label} />)}
          </div>
          <div className="mt-2.5 flex flex-wrap gap-x-4 gap-y-1 text-[11px] lk-tx">
            {segments.map(([label, val, cls]) => <span key={label} className="flex items-center gap-1.5"><span className={`h-2 w-2 rounded-xs ${cls}`} />{label}: <strong className="font-mono">{formatTokens(val)}</strong></span>)}
          </div>
        </div>

        <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
          <div className="lk-panel p-4">
            <div className="lk-row mb-2 gap-1.5 text-xs font-semibold lk-tx-strong"><Activity className="h-3.5 w-3.5 text-indigo-500" /> {t("生成速率与首字延迟", "Generation Speed & Latency")}</div>
            <div className="grid grid-cols-2 gap-2 text-xs">
              {speedMetrics.map(([label, val]) => <div key={label}><div className="text-[11px] text-zinc-400">{label}</div><div className="font-mono font-bold lk-tx-strong">{val}</div></div>)}
            </div>
          </div>
          <div className="rounded-xl border border-emerald-200 bg-emerald-50 p-4 dark:border-emerald-500/30 dark:bg-emerald-500/10">
            <div className="lk-row mb-2 gap-1.5 text-xs font-semibold text-emerald-800 dark:text-emerald-300"><Sparkles className="h-3.5 w-3.5" /> {t("KV-Cache 命中分析", "KV-Cache Hit Analysis")}</div>
            <div className="grid grid-cols-2 gap-2 text-xs">
              {cacheMetrics.map(([label, val, accent]) => <div key={label}><div className="text-[11px] text-zinc-500">{label}</div><div className={`font-mono ${accent ? "text-base font-bold text-emerald-700 dark:text-emerald-300" : "font-semibold lk-tx-strong"}`}>{val}</div></div>)}
            </div>
          </div>
        </div>

        <div>
          <h4 className="mb-2 text-xs font-semibold lk-tx-strong">{t("最近调用记录", "Recent LLM Calls")} ({session.recent_calls.length})</h4>
          <div className="lk-panel overflow-x-auto">
            <table className="w-full text-left text-[11px]">
              <thead className="bg-zinc-50 text-zinc-500 dark:bg-zinc-950 dark:text-zinc-400">
                <tr>{headers.map((h, i) => <th key={h} className={`px-3 py-2 font-medium ${i >= 2 ? "text-right" : ""}`}>{h}</th>)}</tr>
              </thead>
              <tbody className="divide-y divide-zinc-100 dark:divide-zinc-800">
                {session.recent_calls.map((c) => (
                  <tr key={c.id} className="hover:bg-zinc-50 dark:hover:bg-zinc-800">
                    <td className="px-3 py-2 font-mono lk-tx">{c.phase}{c.estimated && <span className="ml-1 rounded bg-amber-500/10 px-1 text-[9px] text-amber-600 dark:text-amber-400">Est</span>}</td>
                    <td className="px-3 py-2 font-mono font-medium lk-tx-strong">{c.model}</td>
                    <td className="px-3 py-2 text-right font-mono">{formatTokens(c.uncached_input_tokens)}</td>
                    <td className="px-3 py-2 text-right font-mono text-emerald-600 dark:text-emerald-400">{formatTokens(c.cache_read_tokens)}</td>
                    <td className="px-3 py-2 text-right font-mono text-purple-600 dark:text-purple-400">{formatTokens(c.cache_write_tokens)}</td>
                    <td className="px-3 py-2 text-right font-mono">{formatTokens(c.output_tokens)}</td>
                    <td className="px-3 py-2 text-right font-mono font-semibold text-emerald-600 dark:text-emerald-400">{formatPct(c.cache_hit_pct)}</td>
                    <td className="px-3 py-2 text-right font-mono text-zinc-500">{formatDurationMs(c.ttft_ms)}</td>
                    <td className="px-3 py-2 text-right font-mono text-zinc-500">{formatDurationMs(c.duration_ms)}</td>
                    <td className="px-3 py-2 text-right font-mono font-semibold">{formatCurrency(c.cost_usd, settings)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
      </div>
    </ModalShell>
  );
}
