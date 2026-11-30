import { useState } from "react";
import { useI18n } from "../../i18n";
import type { DashboardSettings, ModelUsageSummary } from "../../types";
import { formatCurrency, formatPct, formatTokens } from "../../utils/dashboardAggregator";
import { DonutChart } from "./DonutChart";

interface ModelUsageCardProps {
  models: ModelUsageSummary[];
  totalTokens: number;
  settings: DashboardSettings;
}

const MODEL_COLORS = [
  "#6366f1",
  "#10b981",
  "#3b82f6",
  "#f59e0b",
  "#ec4899",
  "#8b5cf6",
  "#14b8a6",
  "#f97316",
];

export function ModelUsageCard({ models, totalTokens, settings }: ModelUsageCardProps) {
  const { t } = useI18n();
  const [hoveredModel, setHoveredModel] = useState<string | null>(null);

  const slices = models.map((m, idx) => ({
    key: m.model,
    label: m.model,
    value: m.total_tokens,
    pct: m.share_pct,
    color: MODEL_COLORS[idx % MODEL_COLORS.length],
  }));

  return (
    <div className="flex h-full flex-col rounded-2xl border border-zinc-200/80 bg-white p-4 shadow-xs dark:border-zinc-800/80 dark:bg-zinc-900/60 lg:col-start-3 lg:row-span-2 lg:row-start-1">
      <div className="mb-3 flex items-center justify-between gap-2">
        <div>
          <h3 className="text-sm font-semibold text-zinc-900 dark:text-zinc-100">
            {t("分模型用量与命中率", "Per-Model Breakdown")}
          </h3>
          <p className="text-[11px] text-zinc-500 dark:text-zinc-400">
            {models.length} {t("个模型参与工作流执行", "models tracked in window")}
          </p>
        </div>
      </div>

      {models.length === 0 ? (
        <div className="flex flex-1 items-center justify-center py-12 text-xs text-zinc-500">
          {t("暂无模型调用记录", "No model usage recorded")}
        </div>
      ) : (
        <>
          <div className="my-2 flex justify-center">
            <DonutChart
              slices={slices}
              centerValue={formatTokens(totalTokens)}
              centerLabel={t("模型总计", "All Models")}
              size={156}
              strokeWidth={22}
              activeKey={hoveredModel}
              onHoverKey={setHoveredModel}
            />
          </div>

          <div className="mt-3 flex-1 space-y-2 overflow-y-auto pr-1">
            {models.map((m, idx) => {
              const color = MODEL_COLORS[idx % MODEL_COLORS.length];
              const isHovered = hoveredModel === m.model;
              return (
                <div
                  key={m.model}
                  onMouseEnter={() => setHoveredModel(m.model)}
                  onMouseLeave={() => setHoveredModel(null)}
                  className={`rounded-xl border p-2.5 transition ${
                    isHovered
                      ? "border-indigo-300 bg-indigo-50/50 dark:border-indigo-500/40 dark:bg-indigo-950/20"
                      : "border-zinc-100 bg-zinc-50/70 dark:border-zinc-800/70 dark:bg-zinc-800/40"
                  }`}
                >
                  <div className="flex items-start justify-between gap-2">
                    <div className="flex min-w-0 items-center gap-2">
                      <span
                        className="mt-0.5 h-2.5 w-2.5 shrink-0 rounded-full"
                        style={{ backgroundColor: color }}
                      />
                      <div className="min-w-0">
                        <div className="truncate font-mono text-xs font-semibold text-zinc-900 dark:text-zinc-100">
                          {m.model}
                        </div>
                        <div className="mt-0.5 flex flex-wrap items-center gap-1.5 text-[10px] text-zinc-500 dark:text-zinc-400">
                          <span className="rounded bg-zinc-200/70 px-1.5 py-0.2 uppercase dark:bg-zinc-700/70">
                            {m.provider}
                          </span>
                          <span>
                            {m.call_count} {t("次", "calls")}
                          </span>
                          {m.avg_tps != null && (
                            <span className="font-mono text-indigo-600 dark:text-indigo-400">
                              {m.avg_tps.toFixed(0)} tok/s
                            </span>
                          )}
                        </div>
                      </div>
                    </div>

                    <div className="shrink-0 text-right">
                      <div className="font-mono text-xs font-bold text-zinc-900 dark:text-zinc-100">
                        {formatTokens(m.total_tokens)}
                      </div>
                      <div className="font-mono text-[10px] text-zinc-500">
                        {m.share_pct.toFixed(1)}% ·{" "}
                        {m.priced ? formatCurrency(m.cost_usd, settings) : "—"}
                      </div>
                    </div>
                  </div>

                  {/* Cache hit bar & rate */}
                  <div className="mt-2 flex items-center gap-2 text-[10px]">
                    <div className="h-1.5 flex-1 overflow-hidden rounded-full bg-zinc-200 dark:bg-zinc-700">
                      <div
                        className="h-full rounded-full bg-emerald-500"
                        style={{
                          width: `${Math.min(100, m.cache_hit_pct ?? 0)}%`,
                        }}
                      />
                    </div>
                    <span className="font-mono font-medium text-emerald-700 dark:text-emerald-400">
                      KV {formatPct(m.cache_hit_pct)}
                    </span>
                  </div>
                </div>
              );
            })}
          </div>
        </>
      )}
    </div>
  );
}
