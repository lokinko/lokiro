import { useMemo, useState } from "react";
import { Clock, Cpu, Search, Sparkles } from "lucide-react";
import { useI18n } from "../../i18n";
import type { AgentProvider, DashboardSettings, TelemetrySessionSummary } from "../../types";
import { formatCurrency, formatDurationHuman, formatPct, formatTokens } from "../../utils/dashboardAggregator";
import { formatRelativeTime } from "../../utils/format";
import { EmptyState } from "../shared/ui";

interface TelemetrySessionsSectionProps {
  sessions: TelemetrySessionSummary[];
  settings: DashboardSettings;
  onSelectSession: (session: TelemetrySessionSummary) => void;
}

type SortMode = "recent" | "tokens" | "cache" | "cost";

const STATUS_BADGE: Record<string, string> = {
  done: "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300",
  in_review: "bg-amber-500/10 text-amber-700 dark:text-amber-300",
  running: "bg-blue-500/10 text-blue-700 dark:text-blue-300",
  blocked: "bg-rose-500/10 text-rose-700 dark:text-rose-300",
  failed: "bg-rose-500/10 text-rose-700 dark:text-rose-300",
};

function SessionRingGauge({ pct }: { pct: number | null | undefined }) {
  const safe = Math.min(100, Math.max(0, pct ?? 0));
  const r = 25.5;
  const circ = 2 * Math.PI * r;
  const strokeColor = safe >= 80 ? "#f43f5e" : safe >= 50 ? "#f59e0b" : "#10b981";
  return (
    <div className="relative h-14 w-14 shrink-0">
      <svg width={56} height={56} viewBox="0 0 56 56" className="-rotate-90">
        <circle cx={28} cy={28} r={r} fill="none" stroke="currentColor" strokeWidth={5} className="text-zinc-200 dark:text-zinc-800" />
        <circle cx={28} cy={28} r={r} fill="none" stroke={strokeColor} strokeWidth={5} strokeDasharray={`${(safe / 100) * circ} ${circ}`} strokeLinecap="round" />
      </svg>
      <div className="pointer-events-none absolute inset-0 flex items-center justify-center font-mono text-[11px] font-bold text-zinc-900 dark:text-zinc-100">
        {pct != null ? `${Math.round(safe)}%` : "—"}
      </div>
    </div>
  );
}

export function TelemetrySessionsSection({ sessions, settings, onSelectSession }: TelemetrySessionsSectionProps) {
  const { locale, t } = useI18n();
  const [query, setQuery] = useState("");
  const [providerFilter, setProviderFilter] = useState<AgentProvider | "all">("all");
  const [sortBy, setSortBy] = useState<SortMode>("recent");

  const availableProviders = useMemo(() => {
    const set = new Set<AgentProvider>();
    for (const s of sessions) { set.add(s.provider); for (const m of s.models) set.add(m.provider); }
    return Array.from(set);
  }, [sessions]);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    const list = sessions.filter((s) => {
      if (providerFilter !== "all" && s.provider !== providerFilter && !s.models.some((m) => m.provider === providerFilter)) return false;
      if (!q) return true;
      return [s.title, s.model, s.provider, s.run_id ?? "", s.task_id ?? "", ...s.models.map((m) => m.model)].some((v) => v.toLowerCase().includes(q));
    });
    return [...list].sort((a, b) =>
      sortBy === "tokens" ? b.total_tokens - a.total_tokens
      : sortBy === "cache" ? (b.cache_hit_pct ?? -1) - (a.cache_hit_pct ?? -1)
      : sortBy === "cost" ? (b.cost_usd ?? -1) - (a.cost_usd ?? -1)
      : b.last_activity_at.localeCompare(a.last_activity_at)
    );
  }, [sessions, query, providerFilter, sortBy]);

  const sortOpts = [["recent", t("最近", "Recent")], ["tokens", "Tokens"], ["cache", t("缓存", "Cache")], ["cost", t("费用", "Cost")]] as const;

  return (
    <div className="lk-card">
      <div className="mb-4 flex flex-col gap-3 lg:flex-row lg:items-center lg:justify-between">
        <div>
          <h3 className="lk-heading">{t("按任务 Token 与 KV-Cache 统计", "Task-Level Token & KV-Cache Breakdown")}</h3>
          <p className="lk-muted">
            {filtered.length} / {sessions.length} {t("个已产生遥测的任务 · 点击任务卡片下钻查看 KV-Cache 与每轮调用明细", "tracked tasks · click a task card to inspect KV-cache & turn-by-turn calls")}
          </p>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <div className="relative">
            <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-zinc-400" />
            <input value={query} onChange={(e) => setQuery(e.target.value)} placeholder={t("搜索任务、Run 或模型...", "Search task, run, model...")} className="lk-input h-8 w-52 pl-8" />
          </div>
          <div className="inline-flex rounded-lg border border-zinc-200 bg-zinc-50 p-0.5 text-[11px] dark:border-zinc-800 dark:bg-zinc-950">
            {sortOpts.map(([k, label]) => (
              <button key={k} type="button" onClick={() => setSortBy(k)} className={`rounded-md px-2 py-1 font-medium transition ${sortBy === k ? "bg-white text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-zinc-100" : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"}`}>
                {label}
              </button>
            ))}
          </div>
        </div>
      </div>

      {availableProviders.length > 0 && (
        <div className="mb-4 flex flex-wrap items-center gap-1.5">
          {(["all", ...availableProviders] as const).map((prov) => (
            <button
              key={prov}
              type="button"
              onClick={() => setProviderFilter(prov)}
              className={`rounded-full px-2.5 py-1 text-[11px] font-medium transition ${prov !== "all" ? "uppercase" : ""} ${providerFilter === prov ? "bg-indigo-600 text-white" : "bg-zinc-100 text-zinc-600 hover:bg-zinc-200 dark:bg-zinc-800 dark:text-zinc-300 dark:hover:bg-zinc-700"}`}
            >
              {prov === "all" ? t("全部来源", "All Providers") : prov}
            </button>
          ))}
        </div>
      )}

      {filtered.length === 0 ? (
        <EmptyState title={t("没有匹配的会话记录", "No matching telemetry sessions")} />
      ) : (
        <div className="grid grid-cols-1 gap-3 md:grid-cols-2 xl:grid-cols-3">
          {filtered.map((s) => {
            const budget = settings.customBudget ?? s.context_window ?? null;
            const effectivePct = s.context_used_tokens != null && budget && budget > 0 ? Math.min(100, (s.context_used_tokens / budget) * 100) : s.context_pct;
            return (
              <button
                key={s.id}
                type="button"
                onClick={() => onSelectSession(s)}
                className="lk-subcard group flex flex-col justify-between p-3.5 text-left transition hover:border-indigo-400 hover:bg-white hover:shadow-sm dark:hover:border-indigo-500/60 dark:hover:bg-zinc-900"
              >
                <div className="flex items-start gap-3">
                  <SessionRingGauge pct={effectivePct} />
                  <div className="min-w-0 flex-1">
                    <div className="lk-row-between flex-nowrap">
                      <div className="lk-row gap-1.5">
                        <span className="rounded bg-indigo-500/10 px-1.5 py-0.5 font-mono text-[10px] font-semibold uppercase text-indigo-700 dark:text-indigo-300">{s.kind}</span>
                        <span className={`rounded px-1.5 py-0.5 font-mono text-[10px] font-medium ${STATUS_BADGE[s.status] ?? "bg-zinc-200/70 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300"}`}>{s.status}</span>
                      </div>
                      <span className="text-[10px] text-zinc-400">{formatRelativeTime(s.last_activity_at, locale)}</span>
                    </div>
                    <h4 className="mt-1 truncate text-xs font-semibold text-zinc-900 group-hover:text-indigo-600 dark:text-zinc-100 dark:group-hover:text-indigo-400">{s.title}</h4>
                    <div className="mt-1 flex flex-wrap items-center gap-1.5 text-[10px] text-zinc-500 dark:text-zinc-400">
                      <span className="inline-flex items-center gap-1 font-mono"><Cpu className="h-3 w-3" /> {s.model}</span>
                      <span>·</span><span>{s.calls} {t("轮调用", "turns")}</span>
                      <span>·</span><span className="inline-flex items-center gap-0.5"><Clock className="h-3 w-3" /> {formatDurationHuman(s.duration_sec)}</span>
                    </div>
                  </div>
                </div>

                <div className="mt-2.5 lk-row-between flex-nowrap rounded-lg bg-zinc-100/80 px-2.5 py-1 font-mono text-[10px] text-zinc-600 dark:bg-zinc-900 dark:text-zinc-400">
                  <span>In {formatTokens(s.uncached_input_tokens)}</span>
                  <span className="text-emerald-600 dark:text-emerald-400">Cache {formatTokens(s.cache_read_tokens)}</span>
                  <span>Out {formatTokens(s.output_tokens)}</span>
                </div>

                <div className="mt-3 lk-row-between flex-nowrap border-t border-zinc-200/70 pt-2.5 text-[11px] dark:border-zinc-800/80">
                  <div><span className="text-zinc-400">Tokens </span><span className="font-mono font-semibold text-zinc-900 dark:text-zinc-100">{formatTokens(s.total_tokens)}</span></div>
                  <div className="lk-badge bg-emerald-500/10 font-mono font-semibold text-emerald-700 dark:text-emerald-300"><Sparkles className="h-2.5 w-2.5" /> KV {formatPct(s.cache_hit_pct)}</div>
                  <div className="font-mono font-semibold text-zinc-800 dark:text-zinc-200">{s.priced ? formatCurrency(s.cost_usd, settings) : "—"}</div>
                </div>
              </button>
            );
          })}
        </div>
      )}
    </div>
  );
}
