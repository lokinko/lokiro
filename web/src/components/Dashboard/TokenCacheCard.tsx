import { Database, Sparkles } from "lucide-react";
import { useI18n } from "../../i18n";
import type { DashboardKpis, DashboardSettings, TokenBreakdownItem } from "../../types";
import { formatCurrency, formatPct, formatTokens } from "../../utils/dashboardAggregator";
import { DonutChart } from "./DonutChart";

const EN_LABELS: Record<string, string> = {
  cache_read: "KV-Cache Read",
  uncached_input: "Uncached Input",
  cache_write: "KV-Cache Write",
  thinking: "Thinking Output",
  response: "Response Output",
};

export function TokenCacheCard({ kpis, breakdown, settings }: { kpis: DashboardKpis; breakdown: TokenBreakdownItem[]; settings: DashboardSettings }) {
  const { locale, t } = useI18n();
  const slices = breakdown.map((item) => ({ key: item.key, label: locale === "zh" ? item.label : EN_LABELS[item.key] ?? item.label, value: item.tokens, pct: item.pct, color: item.color }));
  const denom = kpis.cache_read_tokens + kpis.uncached_input_tokens + kpis.cache_write_tokens + kpis.output_tokens || 1;
  const bars = [
    ["KV-Cache Read", kpis.cache_read_tokens, "bg-emerald-500"],
    ["Uncached Input", kpis.uncached_input_tokens, "bg-blue-500"],
    ["KV-Cache Write", kpis.cache_write_tokens, "bg-purple-500"],
    ["Output", kpis.output_tokens, "bg-amber-500"],
  ] as const;

  return (
    <div className="lk-card flex flex-col">
      <div className="lk-row-between mb-3">
        <div>
          <h3 className="lk-heading">{t("Token 构成与 KV-Cache 分布", "Token & KV-Cache Breakdown")}</h3>
          <p className="lk-muted">{t("标准化缓存命中读、写入、新输入与输出配比", "Normalized cache reads, writes, uncached input & outputs")}</p>
        </div>
        <span className="inline-flex items-center gap-1 rounded-full bg-emerald-500/10 px-2.5 py-1 text-[11px] font-semibold text-emerald-700 dark:text-emerald-300">
          <Sparkles className="h-3 w-3" /> {t("命中率", "Hit")} {formatPct(kpis.cache_hit_pct)}
        </span>
      </div>

      <div className="mb-4 flex h-2.5 w-full overflow-hidden rounded-full bg-zinc-100 dark:bg-zinc-800">
        {bars.map(([label, val, cls]) => (
          <div key={label} style={{ width: `${Math.max(0, (val / denom) * 100)}%` }} className={`${cls} transition-all`} title={`${label}: ${formatTokens(val)}`} />
        ))}
      </div>

      <div className="flex flex-1 flex-col items-center gap-4 sm:flex-row">
        <DonutChart slices={slices} centerValue={formatTokens(kpis.total_tokens)} centerLabel={t("总计 Tokens", "Total Tokens")} size={140} strokeWidth={20} />
        <div className="w-full flex-1 space-y-1.5">
          {slices.map((s) => (
            <div key={s.key} className="flex items-center justify-between gap-2 text-xs">
              <div className="flex min-w-0 items-center gap-2"><span className="h-2.5 w-2.5 shrink-0 rounded-xs" style={{ backgroundColor: s.color }} /><span className="truncate text-zinc-600 dark:text-zinc-300">{s.label}</span></div>
              <div className="flex shrink-0 items-center gap-2 font-mono text-[11px]"><span className="font-semibold">{formatTokens(s.value)}</span><span className="w-11 text-right text-zinc-400">{s.pct.toFixed(1)}%</span></div>
            </div>
          ))}
        </div>
      </div>

      <div className="mt-4 grid grid-cols-2 gap-2 border-t border-zinc-100 pt-3 text-[11px] dark:border-zinc-800/80">
        <div className="rounded-lg bg-emerald-50/70 px-2.5 py-1.5 dark:bg-emerald-950/30">
          <div className="lk-muted">{t("KV-Cache 节省成本", "Cache Cost Saved")}</div>
          <div className="font-mono text-xs font-semibold text-emerald-700 dark:text-emerald-300">{formatCurrency(kpis.cache_savings_usd, settings)} ({kpis.cache_hit_calls}/{kpis.evaluated_cache_calls} {t("次命中", "hits")})</div>
        </div>
        <div className="rounded-lg bg-zinc-50 px-2.5 py-1.5 dark:bg-zinc-800/60">
          <div className="lk-muted flex items-center gap-1"><Database className="h-3 w-3" /><span>{t("Master Context 基线", "Master Context Prefix")}</span></div>
          <div className="font-mono text-xs font-semibold">{formatTokens(kpis.pinned_docs_tokens)} / {formatTokens(kpis.master_context_tokens)} <span className="font-normal text-zinc-400">({kpis.master_context_docs_count} docs)</span></div>
        </div>
      </div>
    </div>
  );
}
