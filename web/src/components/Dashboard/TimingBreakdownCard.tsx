import { Gauge, Timer } from "lucide-react";
import { useI18n } from "../../i18n";
import type { TimingBreakdown, TimingBreakdownItem } from "../../types";
import { formatDurationHuman, formatDurationMs } from "../../utils/dashboardAggregator";
import { DonutChart } from "./DonutChart";

interface TimingBreakdownCardProps {
  timing: TimingBreakdown;
}

export function TimingBreakdownCard({ timing }: TimingBreakdownCardProps) {
  const { locale, t } = useI18n();

  const labelForKey = (item: TimingBreakdownItem): string => {
    if (locale === "zh") return item.label;
    switch (item.key) {
      case "wait_ttft":
        return "Time to First Token";
      case "streaming":
        return "Model Streaming";
      case "tool_exec":
        return "Tool & CLI Execution";
      case "other":
        return "Scheduling & Context";
      default:
        return item.label;
    }
  };

  const slices = timing.items.map((item) => ({
    key: item.key,
    label: labelForKey(item),
    value: item.sec,
    pct: item.pct,
    color: item.color,
  }));

  return (
    <div className="flex flex-col rounded-2xl border border-zinc-200/80 bg-white p-4 shadow-xs dark:border-zinc-800/80 dark:bg-zinc-900/60">
      <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
        <div>
          <h3 className="text-sm font-semibold text-zinc-900 dark:text-zinc-100">
            {t("耗时拆解与生成速率", "Latency & Timing Breakdown")}
          </h3>
          <p className="text-[11px] text-zinc-500 dark:text-zinc-400">
            {t("首字延迟、流式输出与工具调用占比", "TTFT wait, generation stream & tool execution")}
          </p>
        </div>
        <div className="flex items-center gap-1.5">
          <span className="inline-flex items-center gap-1 rounded-full bg-indigo-500/10 px-2.5 py-1 font-mono text-[11px] font-semibold text-indigo-700 dark:bg-indigo-500/15 dark:text-indigo-300">
            <Gauge className="h-3 w-3" />
            {timing.avg_output_tps != null ? `${timing.avg_output_tps.toFixed(1)} tok/s` : "—"}
          </span>
        </div>
      </div>

      <div className="flex flex-1 flex-col items-center gap-4 sm:flex-row">
        <DonutChart
          slices={slices}
          centerValue={formatDurationHuman(timing.total_sec)}
          centerLabel={t("累计执行耗时", "Active Time")}
          size={140}
          strokeWidth={20}
        />

        <div className="w-full flex-1 space-y-2">
          {timing.items.map((item) => (
            <div key={item.key} className="space-y-1">
              <div className="flex items-center justify-between gap-2 text-xs">
                <div className="flex min-w-0 items-center gap-2">
                  <span
                    className="h-2.5 w-2.5 shrink-0 rounded-xs"
                    style={{ backgroundColor: item.color }}
                  />
                  <span className="truncate text-zinc-600 dark:text-zinc-300">
                    {labelForKey(item)}
                  </span>
                </div>
                <div className="flex shrink-0 items-center gap-2 font-mono text-[11px]">
                  <span className="font-semibold text-zinc-900 dark:text-zinc-100">
                    {formatDurationHuman(item.sec)}
                  </span>
                  <span className="w-10 text-right text-zinc-400">
                    {item.pct.toFixed(1)}%
                  </span>
                </div>
              </div>
              <div className="h-1 w-full overflow-hidden rounded-full bg-zinc-100 dark:bg-zinc-800">
                <div
                  className="h-full rounded-full transition-all"
                  style={{
                    width: `${Math.min(100, item.pct)}%`,
                    backgroundColor: item.color,
                  }}
                />
              </div>
            </div>
          ))}
        </div>
      </div>

      <div className="mt-4 flex items-center justify-between rounded-lg bg-zinc-50 px-3 py-2 text-[11px] dark:bg-zinc-800/60">
        <span className="flex items-center gap-1.5 text-zinc-500 dark:text-zinc-400">
          <Timer className="h-3.5 w-3.5 text-amber-500" />
          {t("平均首字延迟 (Avg TTFT)", "Average Time-to-First-Token")}
        </span>
        <span className="font-mono font-semibold text-zinc-900 dark:text-zinc-100">
          {formatDurationMs(timing.avg_ttft_ms)}
        </span>
      </div>
    </div>
  );
}
