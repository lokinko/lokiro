import { useState } from "react";
import { useI18n } from "../../i18n";
import type { DailyUsagePoint, DashboardSettings } from "../../types";
import { convertUsd, formatCurrency, formatPct, formatTokens, formatTokensCompact } from "../../utils/dashboardAggregator";

interface DailyUsageChartProps {
  series: DailyUsagePoint[];
  settings: DashboardSettings;
  dateFilter: string | null;
  onSelectDate: (date: string | null) => void;
}

export function DailyUsageChart({ series, settings, dateFilter, onSelectDate }: DailyUsageChartProps) {
  const { t } = useI18n();
  const [hoverIdx, setHoverIdx] = useState<number | null>(null);
  const width = 560, height = 210, pad = { top: 18, right: 44, bottom: 26, left: 44 };
  const plotW = width - pad.left - pad.right, plotH = height - pad.top - pad.bottom;
  const maxTokens = Math.max(1000, ...series.map((d) => d.total_tokens));
  const maxCost = Math.max(0.01, ...series.map((d) => convertUsd(d.cost_usd, settings)));
  const count = Math.max(1, series.length), slotW = plotW / count, barW = Math.max(3, Math.min(18, slotW * 0.34));
  const labelEvery = count <= 7 ? 1 : count <= 14 ? 2 : count <= 31 ? 5 : 8;
  const currSymbol = settings.currency === "CNY" ? "¥" : "$";
  const hovered = hoverIdx != null ? series[hoverIdx] : null;

  return (
    <div className="lk-card flex flex-col">
      <div className="lk-row-between mb-3">
        <div>
          <h3 className="lk-heading">{t("每日 Token 与费用趋势", "Daily Tokens & Cost")}</h3>
          <p className="lk-muted">{t("点击柱条按单日下钻筛选", "Click a day bar to filter dashboard")}</p>
        </div>
        <div className="lk-muted flex items-center gap-3">
          <span className="flex items-center gap-1.5"><span className="h-2.5 w-2.5 rounded-xs bg-blue-500" />Tokens</span>
          <span className="flex items-center gap-1.5"><span className="h-2.5 w-2.5 rounded-xs bg-emerald-500" />{t("费用", "Cost")} ({settings.currency})</span>
        </div>
      </div>

      <div className="relative flex-1">
        {series.length === 0 ? (
          <div className="flex h-48 items-center justify-center text-xs text-zinc-500">{t("暂无每日用量数据", "No daily usage data")}</div>
        ) : (
          <svg viewBox={`0 0 ${width} ${height}`} className="h-52 w-full overflow-visible select-none">
            {[0, 0.25, 0.5, 0.75, 1].map((frac, idx) => {
              const y = pad.top + plotH * (1 - frac), costTick = maxCost * frac;
              return (
                <g key={idx}>
                  <line x1={pad.left} y1={y} x2={pad.left + plotW} y2={y} stroke="currentColor" strokeDasharray={frac === 0 ? undefined : "3 3"} className={frac === 0 ? "text-zinc-300 dark:text-zinc-700" : "text-zinc-200/80 dark:text-zinc-800/80"} />
                  {idx > 0 && (
                    <>
                      <text x={pad.left - 6} y={y + 3} textAnchor="end" className="fill-zinc-400 text-[9px] dark:fill-zinc-500">{formatTokensCompact(maxTokens * frac)}</text>
                      <text x={pad.left + plotW + 6} y={y + 3} textAnchor="start" className="fill-emerald-600/80 text-[9px] dark:fill-emerald-400/80">{currSymbol}{costTick < 1 ? costTick.toFixed(2) : costTick.toFixed(1)}</text>
                    </>
                  )}
                </g>
              );
            })}
            {series.map((d, i) => {
              const cx = pad.left + (i + 0.5) * slotW;
              const tokH = Math.max(d.total_tokens > 0 ? 3 : 0, (d.total_tokens / maxTokens) * plotH);
              const costVal = convertUsd(d.cost_usd, settings);
              const costH = Math.max(costVal > 0 ? 3 : 0, (costVal / maxCost) * plotH);
              const isSelected = dateFilter === d.date, dim = (dateFilter && !isSelected) || (hoverIdx != null && hoverIdx !== i);
              return (
                <g key={d.date} className="cursor-pointer" onMouseEnter={() => setHoverIdx(i)} onMouseLeave={() => setHoverIdx(null)} onClick={() => onSelectDate(isSelected ? null : d.date)}>
                  <rect x={pad.left + i * slotW} y={pad.top} width={slotW} height={plotH} fill={isSelected ? "rgba(99,102,241,0.14)" : hoverIdx === i ? "rgba(148,163,184,0.10)" : "transparent"} rx={3} />
                  <rect x={cx - barW - 1} y={pad.top + plotH - tokH} width={barW} height={tokH} rx={2} fill="#3b82f6" opacity={dim ? 0.35 : 0.92} />
                  <rect x={cx + 1} y={pad.top + plotH - costH} width={barW} height={costH} rx={2} fill="#10b981" opacity={dim ? 0.35 : 0.9} />
                  {(i % labelEvery === 0 || i === count - 1) && (
                    <text x={cx} y={height - 6} textAnchor="middle" className={`text-[9px] ${isSelected ? "fill-indigo-500 font-semibold" : "fill-zinc-400 dark:fill-zinc-500"}`}>{d.date.slice(5)}</text>
                  )}
                </g>
              );
            })}
          </svg>
        )}

        {hovered && hoverIdx != null && (
          <div className="lk-panel pointer-events-none absolute top-1 z-10 w-52 p-2.5 text-[11px] shadow-lg backdrop-blur-md" style={hoverIdx > series.length / 2 ? { left: 8 } : { right: 8 }}>
            <div className="mb-1 flex items-center justify-between font-semibold"><span>{hovered.date}</span><span className="text-[10px] font-normal text-zinc-500">{hovered.call_count} {t("次调用", "calls")}</span></div>
            <div className="space-y-0.5 text-zinc-600 dark:text-zinc-300">
              <div className="flex justify-between"><span>Total Tokens</span><span className="font-mono font-semibold text-blue-600 dark:text-blue-400">{formatTokens(hovered.total_tokens)}</span></div>
              <div className="flex justify-between"><span>KV-Cache Read</span><span className="font-mono font-semibold text-emerald-600 dark:text-emerald-400">{formatTokens(hovered.cache_read_tokens)} ({formatPct(hovered.cache_hit_pct)})</span></div>
              <div className="flex justify-between"><span>{t("预估费用", "Est. Cost")}</span><span className="font-mono font-semibold text-zinc-900 dark:text-zinc-100">{formatCurrency(hovered.cost_usd, settings)}</span></div>
              <div className="flex justify-between"><span>{t("缓存节省", "Cache Saved")}</span><span className="font-mono text-emerald-600 dark:text-emerald-400">{formatCurrency(hovered.cache_savings_usd, settings)}</span></div>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
