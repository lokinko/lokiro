import { useMemo, useState } from "react";
import { useI18n } from "../../i18n";
import type { HeatmapCell } from "../../types";
import { formatPct, formatTokens } from "../../utils/dashboardAggregator";

interface ActivityHeatmapProps {
  cells: HeatmapCell[];
  dateFilter: string | null;
  onSelectDate: (date: string | null) => void;
}

const LEVEL_CLASSES = [
  "bg-zinc-100 dark:bg-zinc-800/70",
  "bg-emerald-200 dark:bg-emerald-950/90",
  "bg-emerald-400/80 dark:bg-emerald-800",
  "bg-emerald-500 dark:bg-emerald-600",
  "bg-emerald-600 dark:bg-emerald-400",
];

export function ActivityHeatmap({
  cells,
  dateFilter,
  onSelectDate,
}: ActivityHeatmapProps) {
  const { t } = useI18n();
  const [metric, setMetric] = useState<"tokens" | "calls">("tokens");
  const [hovered, setHovered] = useState<HeatmapCell | null>(null);

  // Organize 84 cells into 12 columns (weeks) x 7 rows (days of week)
  const columns = useMemo(() => {
    const padded = cells.slice(-84);
    const cols: HeatmapCell[][] = [];
    for (let i = 0; i < padded.length; i += 7) {
      cols.push(padded.slice(i, i + 7));
    }
    return cols;
  }, [cells]);

  const activeDays = useMemo(
    () => cells.filter((c) => c.calls > 0).length,
    [cells]
  );

  return (
    <div className="flex flex-col rounded-2xl border border-zinc-200/80 bg-white p-4 shadow-xs dark:border-zinc-800/80 dark:bg-zinc-900/60">
      <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
        <div>
          <h3 className="text-sm font-semibold text-zinc-900 dark:text-zinc-100">
            {t("近 12 周活跃热力图", "12-Week Activity Heatmap")}
          </h3>
          <p className="text-[11px] text-zinc-500 dark:text-zinc-400">
            {activeDays} {t("个活跃日 · 点击格子筛选", "active days · click cell to filter")}
          </p>
        </div>

        <div className="inline-flex rounded-lg border border-zinc-200 bg-zinc-50 p-0.5 text-[11px] dark:border-zinc-800 dark:bg-zinc-950">
          <button
            type="button"
            onClick={() => setMetric("tokens")}
            className={`rounded-md px-2 py-0.5 font-medium transition ${
              metric === "tokens"
                ? "bg-white text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-zinc-100"
                : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
            }`}
          >
            Tokens
          </button>
          <button
            type="button"
            onClick={() => setMetric("calls")}
            className={`rounded-md px-2 py-0.5 font-medium transition ${
              metric === "calls"
                ? "bg-white text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-zinc-100"
                : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
            }`}
          >
            {t("调用数", "Calls")}
          </button>
        </div>
      </div>

      {/* 12x7 grid */}
      <div className="flex flex-1 flex-col justify-between gap-3">
        <div className="flex items-center justify-between gap-1 overflow-x-auto py-1">
          <div className="mr-1.5 flex shrink-0 flex-col justify-between gap-1 text-[9px] text-zinc-400 dark:text-zinc-500">
            <span className="h-3.5 leading-3.5">S</span>
            <span className="h-3.5 leading-3.5">M</span>
            <span className="h-3.5 leading-3.5">T</span>
            <span className="h-3.5 leading-3.5">W</span>
            <span className="h-3.5 leading-3.5">T</span>
            <span className="h-3.5 leading-3.5">F</span>
            <span className="h-3.5 leading-3.5">S</span>
          </div>

          <div className="grid flex-1 grid-cols-12 gap-1.5">
            {columns.map((col, cIdx) => (
              <div key={cIdx} className="flex flex-col gap-1.5">
                {col.map((cell) => {
                  const lvl = metric === "tokens" ? cell.level_tokens : cell.level_calls;
                  const isSelected = dateFilter === cell.date;
                  return (
                    <button
                      key={cell.date}
                      type="button"
                      onMouseEnter={() => setHovered(cell)}
                      onMouseLeave={() => setHovered(null)}
                      onClick={() => onSelectDate(isSelected ? null : cell.date)}
                      title={`${cell.date}: ${cell.calls} calls, ${formatTokens(
                        cell.total_tokens
                      )} tokens`}
                      className={`aspect-square w-full min-h-[12px] max-h-[18px] rounded-[4px] transition ${
                        LEVEL_CLASSES[Math.min(4, Math.max(0, lvl))]
                      } ${
                        isSelected
                          ? "ring-2 ring-indigo-500 ring-offset-1 dark:ring-offset-zinc-900"
                          : "hover:ring-1 hover:ring-zinc-400 dark:hover:ring-zinc-500"
                      }`}
                    />
                  );
                })}
              </div>
            ))}
          </div>
        </div>

        {/* Footer legend + live hover inspection */}
        <div className="flex flex-wrap items-center justify-between gap-2 border-t border-zinc-100 pt-2 text-[11px] dark:border-zinc-800/80">
          <div className="min-h-[16px] text-zinc-500 dark:text-zinc-400">
            {hovered ? (
              <span>
                <strong className="font-mono text-zinc-900 dark:text-zinc-100">
                  {hovered.date}
                </strong>{" "}
                · {hovered.calls} {t("次", "calls")} ·{" "}
                {formatTokens(hovered.total_tokens)} tok · KV{" "}
                <span className="font-medium text-emerald-600 dark:text-emerald-400">
                  {formatPct(hovered.cache_hit_pct)}
                </span>
              </span>
            ) : (
              <span>{t("悬停查看单日指标", "Hover a cell to inspect day metrics")}</span>
            )}
          </div>
          <div className="flex items-center gap-1 text-[10px] text-zinc-400">
            <span>{t("少", "Less")}</span>
            {LEVEL_CLASSES.map((cls, i) => (
              <span key={i} className={`h-2.5 w-2.5 rounded-[2px] ${cls}`} />
            ))}
            <span>{t("多", "More")}</span>
          </div>
        </div>
      </div>
    </div>
  );
}
