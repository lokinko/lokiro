import { Database, Sparkles } from "lucide-react";
import { useI18n } from "../../i18n";
import type { DashboardKpis, DashboardSettings, TokenBreakdownItem } from "../../types";
import { formatCurrency, formatPct, formatTokens } from "../../utils/dashboardAggregator";
import { DonutChart } from "./DonutChart";

interface TokenCacheCardProps {
  kpis: DashboardKpis;
  breakdown: TokenBreakdownItem[];
  settings: DashboardSettings;
}

export function TokenCacheCard({ kpis, breakdown, settings }: TokenCacheCardProps) {
  const { locale, t } = useI18n();

  const labelForKey = (item: TokenBreakdownItem): string => {
    if (locale === "zh") return item.label;
    switch (item.key) {
      case "cache_read":
        return "KV-Cache Read";
      case "uncached_input":
        return "Uncached Input";
      case "cache_write":
        return "KV-Cache Write";
      case "thinking":
        return "Thinking Output";
      case "response":
        return "Response Output";
      default:
        return item.label;
    }
  };

  const slices = breakdown.map((item) => ({
    key: item.key,
    label: labelForKey(item),
    value: item.tokens,
    pct: item.pct,
    color: item.color,
  }));

  const barDenom =
    kpis.cache_read_tokens +
      kpis.uncached_input_tokens +
      kpis.cache_write_tokens +
      kpis.output_tokens || 1;

  const segPct = (v: number) => Math.max(0, (v / barDenom) * 100);

  return (
    <div className="flex flex-col rounded-2xl border border-zinc-200/80 bg-white p-4 shadow-xs dark:border-zinc-800/80 dark:bg-zinc-900/60">
      <div className="mb-3 flex items-center justify-between gap-2">
        <div>
          <h3 className="text-sm font-semibold text-zinc-900 dark:text-zinc-100">
            {t("Token 构成与 KV-Cache 分布", "Token & KV-Cache Breakdown")}
          </h3>
          <p className="text-[11px] text-zinc-500 dark:text-zinc-400">
            {t(
              "标准化缓存命中读、写入、新输入与输出配比",
              "Normalized cache reads, writes, uncached input & outputs"
            )}
          </p>
        </div>
        <span className="inline-flex items-center gap-1 rounded-full bg-emerald-500/10 px-2.5 py-1 text-[11px] font-semibold text-emerald-700 dark:bg-emerald-500/15 dark:text-emerald-300">
          <Sparkles className="h-3 w-3" />
          {t("命中率", "Hit")} {formatPct(kpis.cache_hit_pct)}
        </span>
      </div>

      {/* 4-segment KV-Cache horizontal composition bar */}
      <div className="mb-4">
        <div className="flex h-2.5 w-full overflow-hidden rounded-full bg-zinc-100 dark:bg-zinc-800">
          <div
            style={{ width: `${segPct(kpis.cache_read_tokens)}%` }}
            className="bg-emerald-500 transition-all"
            title={`KV-Cache Read: ${formatTokens(kpis.cache_read_tokens)}`}
          />
          <div
            style={{ width: `${segPct(kpis.uncached_input_tokens)}%` }}
            className="bg-blue-500 transition-all"
            title={`Uncached Input: ${formatTokens(kpis.uncached_input_tokens)}`}
          />
          <div
            style={{ width: `${segPct(kpis.cache_write_tokens)}%` }}
            className="bg-purple-500 transition-all"
            title={`KV-Cache Write: ${formatTokens(kpis.cache_write_tokens)}`}
          />
          <div
            style={{ width: `${segPct(kpis.output_tokens)}%` }}
            className="bg-amber-500 transition-all"
            title={`Output: ${formatTokens(kpis.output_tokens)}`}
          />
        </div>
      </div>

      {/* Donut + Legend */}
      <div className="flex flex-1 flex-col items-center gap-4 sm:flex-row">
        <DonutChart
          slices={slices}
          centerValue={formatTokens(kpis.total_tokens)}
          centerLabel={t("总计 Tokens", "Total Tokens")}
          size={140}
          strokeWidth={20}
        />
        <div className="w-full flex-1 space-y-1.5">
          {slices.map((s) => (
            <div
              key={s.key}
              className="flex items-center justify-between gap-2 text-xs"
            >
              <div className="flex min-w-0 items-center gap-2">
                <span
                  className="h-2.5 w-2.5 shrink-0 rounded-xs"
                  style={{ backgroundColor: s.color }}
                />
                <span className="truncate text-zinc-600 dark:text-zinc-300">
                  {s.label}
                </span>
              </div>
              <div className="flex shrink-0 items-center gap-2 font-mono text-[11px]">
                <span className="font-semibold text-zinc-900 dark:text-zinc-100">
                  {formatTokens(s.value)}
                </span>
                <span className="w-11 text-right text-zinc-400">
                  {s.pct.toFixed(1)}%
                </span>
              </div>
            </div>
          ))}
        </div>
      </div>

      {/* Footer: KV-Cache savings & Master Context footprint */}
      <div className="mt-4 grid grid-cols-2 gap-2 border-t border-zinc-100 pt-3 text-[11px] dark:border-zinc-800/80">
        <div className="rounded-lg bg-emerald-50/70 px-2.5 py-1.5 dark:bg-emerald-950/30">
          <div className="text-zinc-500 dark:text-zinc-400">
            {t("KV-Cache 节省成本", "Cache Cost Saved")}
          </div>
          <div className="font-mono text-xs font-semibold text-emerald-700 dark:text-emerald-300">
            {formatCurrency(kpis.cache_savings_usd, settings)} ({kpis.cache_hit_calls}/
            {kpis.evaluated_cache_calls} {t("次命中", "hits")})
          </div>
        </div>
        <div className="rounded-lg bg-zinc-50 px-2.5 py-1.5 dark:bg-zinc-800/60">
          <div className="flex items-center gap-1 text-zinc-500 dark:text-zinc-400">
            <Database className="h-3 w-3" />
            <span>{t("Master Context 基线", "Master Context Prefix")}</span>
          </div>
          <div className="font-mono text-xs font-semibold text-zinc-900 dark:text-zinc-100">
            {formatTokens(kpis.pinned_docs_tokens)} / {formatTokens(kpis.master_context_tokens)}{" "}
            <span className="font-normal text-zinc-400">
              ({kpis.master_context_docs_count} docs)
            </span>
          </div>
        </div>
      </div>
    </div>
  );
}
