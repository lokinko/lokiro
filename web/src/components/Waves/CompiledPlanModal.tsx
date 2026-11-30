import { useEffect, useState } from "react";
import {
  AlertOctagon,
  AlertTriangle,
  Bot,
  CheckCircle2,
  Eye,
  GitFork,
  Info,
  Play,
  ShieldAlert,
  Sparkles,
  Workflow,
  X,
} from "lucide-react";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { CompiledPlan, UnmetUpstreamStrategy } from "../../types";
import { IsolationBadge } from "../shared/StatusBadges";

interface CompiledPlanModalProps {
  store: LokiroStore;
  entryTaskIds: string[];
  onClose: () => void;
}

export function CompiledPlanModal({
  store,
  entryTaskIds,
  onClose,
}: CompiledPlanModalProps) {
  const [strategy, setStrategy] = useState<UnmetUpstreamStrategy>("block_and_warn");
  const [maxParallel, setMaxParallel] = useState<string>("");
  const [includePinned, setIncludePinned] = useState(true);
  const [loading, setLoading] = useState(true);
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [plan, setPlan] = useState<CompiledPlan | null>(null);

  const taskMap = new Map(store.tasks.map((t) => [t.id, t]));

  const runCompile = async (
    nextStrategy = strategy,
    nextMax = maxParallel,
    nextPinned = includePinned
  ) => {
    setLoading(true);
    setError(null);
    try {
      const parsedMax = nextMax.trim() ? Number(nextMax) : null;
      const compiled = await store.compileWorkflow({
        entry_task_ids: entryTaskIds,
        unmet_upstream_strategy: nextStrategy,
        max_parallel_per_wave:
          parsedMax && !Number.isNaN(parsedMax) && parsedMax > 0 ? parsedMax : null,
        include_pinned_context: nextPinned,
      });
      setPlan(compiled);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to compile workflow plan");
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void runCompile();
  }, [entryTaskIds.join(","), strategy, includePinned]);

  const handleStart = async (dispatchMockAgents: boolean) => {
    if (!plan || plan.has_errors) return;
    setStarting(true);
    try {
      const parsedMax = maxParallel.trim() ? Number(maxParallel) : null;
      await store.startWorkflowRun({
        entry_task_ids: entryTaskIds,
        unmet_upstream_strategy: strategy,
        max_parallel_per_wave:
          parsedMax && !Number.isNaN(parsedMax) && parsedMax > 0 ? parsedMax : null,
        include_pinned_context: includePinned,
        triggered_by: "human_director",
        dispatch_mock_agents: dispatchMockAgents,
      });
    } finally {
      setStarting(false);
    }
  };

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-slate-950/70 p-4 backdrop-blur-xs">
      <div className="flex max-h-[90vh] w-full max-w-5xl flex-col overflow-hidden rounded-2xl border border-slate-200 bg-white shadow-2xl dark:border-slate-800 dark:bg-slate-900">
        {/* Modal Header */}
        <div className="flex flex-wrap items-center justify-between gap-3 border-b border-slate-200 px-5 py-3.5 dark:border-slate-800">
          <div className="flex items-center gap-2.5">
            <div className="flex h-8 w-8 items-center justify-center rounded-lg bg-indigo-600/15 text-indigo-600 dark:text-indigo-300">
              <Workflow className="h-4 w-4" />
            </div>
            <div>
              <h2 className="text-sm font-bold text-slate-900 dark:text-white">
                Compiled Workflow Execution Plan
              </h2>
              <p className="text-[11px] text-slate-500 dark:text-slate-400">
                Entry root(s):{" "}
                <span className="font-medium text-slate-800 dark:text-slate-200">
                  {entryTaskIds.map((id) => taskMap.get(id)?.title ?? id).join(", ")}
                </span>
              </p>
            </div>
          </div>

          <div className="flex items-center gap-2">
            {plan && (
              <span className="rounded-md border border-slate-200 bg-slate-100 px-2 py-1 font-mono text-[10px] text-slate-600 dark:border-slate-700 dark:bg-slate-950 dark:text-slate-400">
                {plan.plan_hash}
              </span>
            )}
            <button
              type="button"
              onClick={onClose}
              className="rounded-lg p-1.5 text-slate-400 hover:bg-slate-100 dark:hover:bg-slate-800"
            >
              <X className="h-4 w-4" />
            </button>
          </div>
        </div>

        {/* Compiler Controls Bar */}
        <div className="flex flex-wrap items-center justify-between gap-3 border-b border-slate-200 bg-slate-50 px-5 py-2.5 text-xs dark:border-slate-800 dark:bg-slate-950/60">
          <div className="flex flex-wrap items-center gap-2">
            <span className="font-semibold text-slate-700 dark:text-slate-300">
              Unmet Upstream Strategy:
            </span>
            {(
              [
                { value: "block_and_warn", label: "BlockAndWarn" },
                { value: "include_upstream", label: "IncludeUpstream" },
                { value: "ignore_upstream", label: "IgnoreUpstream" },
              ] as const
            ).map((opt) => (
              <button
                key={opt.value}
                type="button"
                onClick={() => setStrategy(opt.value)}
                className={`rounded-md border px-2.5 py-1 text-[11px] font-medium transition ${
                  strategy === opt.value
                    ? "border-indigo-500 bg-indigo-600 text-white"
                    : "border-slate-200 bg-white text-slate-700 hover:bg-slate-100 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-300"
                }`}
              >
                {opt.label}
              </button>
            ))}
          </div>

          <div className="flex items-center gap-3">
            <label className="flex items-center gap-1.5 text-[11px] text-slate-600 dark:text-slate-300">
              <span>Max lanes/wave:</span>
              <input
                type="number"
                min={1}
                placeholder="∞"
                value={maxParallel}
                onChange={(e) => setMaxParallel(e.target.value)}
                onBlur={() => void runCompile(strategy, maxParallel, includePinned)}
                className="w-14 rounded border border-slate-300 bg-white px-2 py-0.5 font-mono text-[11px] dark:border-slate-700 dark:bg-slate-900 dark:text-white"
              />
            </label>
            <label className="flex items-center gap-1.5 text-[11px] text-slate-600 dark:text-slate-300">
              <input
                type="checkbox"
                checked={includePinned}
                onChange={(e) => setIncludePinned(e.target.checked)}
              />
              Pinned Context
            </label>
          </div>
        </div>

        {/* Body */}
        <div className="flex-1 space-y-5 overflow-y-auto p-5">
          {loading && (
            <div className="py-12 text-center text-xs text-slate-500">
              Compiling DAG slice, checking write_scope globs &amp; building wave barriers...
            </div>
          )}

          {error && (
            <div className="rounded-xl border border-rose-500/40 bg-rose-500/10 p-3 text-xs text-rose-700 dark:text-rose-300">
              {error}
            </div>
          )}

          {!loading && plan && (
            <>
              {/* Diagnostics Banner */}
              {plan.diagnostics.length > 0 && (
                <div className="space-y-2">
                  <div className="text-xs font-semibold text-slate-700 dark:text-slate-300">
                    Compiler Diagnostics ({plan.diagnostics.length})
                  </div>
                  {plan.diagnostics.map((d, idx) => {
                    const cls =
                      d.severity === "error"
                        ? "border-rose-500/40 bg-rose-500/10 text-rose-800 dark:text-rose-200"
                        : d.severity === "warning"
                        ? "border-amber-500/40 bg-amber-500/10 text-amber-800 dark:text-amber-200"
                        : "border-sky-500/40 bg-sky-500/10 text-sky-800 dark:text-sky-200";
                    const Icon =
                      d.severity === "error"
                        ? AlertOctagon
                        : d.severity === "warning"
                        ? AlertTriangle
                        : Info;

                    return (
                      <div
                        key={`${d.code}-${idx}`}
                        className={`flex flex-wrap items-center justify-between gap-2 rounded-lg border px-3 py-2 text-xs ${cls}`}
                      >
                        <div className="flex items-start gap-2">
                          <Icon className="mt-0.5 h-4 w-4 shrink-0" />
                          <div>
                            <span className="mr-2 font-mono text-[10px] font-bold uppercase">
                              [{d.code}]
                            </span>
                            <span>{d.message}</span>
                          </div>
                        </div>
                        {d.code === "UNMET_UPSTREAM_DEPENDENCY" && (
                          <div className="flex items-center gap-1.5">
                            <button
                              type="button"
                              onClick={() => setStrategy("include_upstream")}
                              className="rounded border border-current px-2 py-0.5 text-[10px] font-semibold hover:opacity-80"
                            >
                              Switch to IncludeUpstream
                            </button>
                            <button
                              type="button"
                              onClick={() => setStrategy("ignore_upstream")}
                              className="rounded border border-current px-2 py-0.5 text-[10px] font-semibold hover:opacity-80"
                            >
                              IgnoreUpstream
                            </button>
                          </div>
                        )}
                      </div>
                    );
                  })}
                </div>
              )}

              {/* Wave Swimlanes: Parallel Lanes vs Serial Barriers */}
              <div>
                <div className="mb-2.5 flex items-center justify-between">
                  <h3 className="text-xs font-bold uppercase tracking-wider text-slate-500 dark:text-slate-400">
                    Execution Waves ({plan.waves.length} waves · {plan.included_task_ids.length} tasks)
                  </h3>
                </div>

                {plan.waves.length === 0 ? (
                  <div className="rounded-xl border border-dashed border-slate-300 p-6 text-center text-xs text-slate-500 dark:border-slate-700">
                    No runnable waves produced due to compiler errors above.
                  </div>
                ) : (
                  <div className="flex gap-3 overflow-x-auto pb-2">
                    {plan.waves.map((wave) => (
                      <div key={wave.wave_index} className="flex items-stretch gap-3">
                        {wave.is_serial_barrier && (
                          <div className="flex w-10 shrink-0 flex-col items-center justify-center rounded-xl border border-amber-500/40 bg-amber-500/10 px-1 py-2 text-center">
                            <ShieldAlert className="mb-1 h-4 w-4 text-amber-500" />
                            <span className="writing-mode-vertical text-[10px] font-bold uppercase tracking-wider text-amber-600 dark:text-amber-300">
                              Serial Barrier
                            </span>
                          </div>
                        )}

                        <div
                          className={`flex w-64 shrink-0 flex-col rounded-xl border p-3 ${
                            wave.is_serial_barrier
                              ? "border-amber-400/60 bg-amber-50/40 dark:border-amber-500/40 dark:bg-amber-950/15"
                              : "border-slate-200 bg-slate-50/70 dark:border-slate-800 dark:bg-slate-950/60"
                          }`}
                        >
                          <div className="mb-2 flex items-center justify-between">
                            <span className="font-mono text-xs font-bold text-slate-900 dark:text-white">
                              Wave {wave.wave_index}
                            </span>
                            <span
                              className={`rounded-full px-2 py-0.5 text-[10px] font-semibold ${
                                wave.lanes.length > 1
                                  ? "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300"
                                  : "bg-slate-200 text-slate-700 dark:bg-slate-800 dark:text-slate-300"
                              }`}
                            >
                              {wave.lanes.length > 1
                                ? `${wave.lanes.length} Parallel Lanes`
                                : "Serial Lane"}
                            </span>
                          </div>

                          {wave.barrier_reason && (
                            <p className="mb-2 rounded border border-amber-500/30 bg-amber-500/10 px-2 py-1 text-[10px] text-amber-800 dark:text-amber-200">
                              {wave.barrier_reason}
                            </p>
                          )}

                          <div className="space-y-2">
                            {wave.lanes.map((lane) => {
                              const t = taskMap.get(lane.task_id);
                              return (
                                <div
                                  key={lane.task_id}
                                  className="rounded-lg border border-slate-200 bg-white p-2.5 shadow-xs dark:border-slate-800 dark:bg-slate-900"
                                >
                                  <div className="flex items-start justify-between gap-1.5">
                                    <span className="text-xs font-semibold text-slate-900 dark:text-white">
                                      {t?.title ?? lane.task_id}
                                    </span>
                                    <span className="font-mono text-[10px] text-slate-400">
                                      L{lane.lane_index}
                                    </span>
                                  </div>
                                  <div className="mt-1.5 flex flex-wrap gap-1">
                                    <IsolationBadge mode={lane.isolation_mode} />
                                    {lane.worktree_branch && (
                                      <span className="inline-flex items-center gap-1 rounded border border-teal-500/30 bg-teal-500/10 px-1.5 py-0.5 font-mono text-[10px] text-teal-700 dark:text-teal-300">
                                        <GitFork className="h-2.5 w-2.5" />
                                        {lane.worktree_branch}
                                      </span>
                                    )}
                                  </div>
                                  {lane.write_scope.length > 0 && (
                                    <div className="mt-1.5 truncate font-mono text-[10px] text-slate-500 dark:text-slate-400">
                                      {lane.write_scope.join(", ")}
                                    </div>
                                  )}
                                </div>
                              );
                            })}
                          </div>
                        </div>
                      </div>
                    ))}
                  </div>
                )}
              </div>

              {/* Bounded Discovery Visibility Graph / Matrix */}
              {plan.visibility_matrix.length > 0 && (
                <div>
                  <h3 className="mb-2 flex items-center gap-1.5 text-xs font-bold uppercase tracking-wider text-slate-500 dark:text-slate-400">
                    <Eye className="h-3.5 w-3.5" />
                    Bounded Discovery Visibility Matrix &amp; Channels
                  </h3>
                  <div className="overflow-hidden rounded-xl border border-slate-200 dark:border-slate-800">
                    <table className="w-full text-left text-xs">
                      <thead className="bg-slate-50 text-[11px] text-slate-500 dark:bg-slate-950 dark:text-slate-400">
                        <tr>
                          <th className="px-3 py-2 font-semibold">Task</th>
                          <th className="px-3 py-2 font-semibold">Discovery Mode</th>
                          <th className="px-3 py-2 font-semibold">Visible Peers</th>
                          <th className="px-3 py-2 font-semibold">Provisioned Channels</th>
                        </tr>
                      </thead>
                      <tbody className="divide-y divide-slate-200 dark:divide-slate-800">
                        {plan.visibility_matrix.map((vis) => (
                          <tr key={vis.task_id} className="bg-white dark:bg-slate-900">
                            <td className="px-3 py-2 font-medium text-slate-900 dark:text-white">
                              {taskMap.get(vis.task_id)?.title ?? vis.task_id}
                            </td>
                            <td className="px-3 py-2 font-mono text-[11px] text-indigo-600 dark:text-indigo-300">
                              {vis.discovery_mode}
                            </td>
                            <td className="px-3 py-2 text-[11px] text-slate-600 dark:text-slate-300">
                              {vis.visible_peer_task_ids.length === 0 ? (
                                <span className="italic text-slate-400">Isolated (none)</span>
                              ) : (
                                vis.visible_peer_task_ids
                                  .map((pid) => taskMap.get(pid)?.title ?? pid)
                                  .join(", ")
                              )}
                            </td>
                            <td className="px-3 py-2 font-mono text-[10px] text-slate-500 dark:text-slate-400">
                              {vis.visible_channels.join(", ")}
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                </div>
              )}
            </>
          )}
        </div>

        {/* Footer Actions */}
        <div className="flex flex-wrap items-center justify-between gap-3 border-t border-slate-200 bg-slate-50 px-5 py-3 dark:border-slate-800 dark:bg-slate-950/60">
          <div className="flex items-center gap-2 text-xs text-slate-500 dark:text-slate-400">
            {plan && !plan.has_errors ? (
              <>
                <CheckCircle2 className="h-4 w-4 text-emerald-500" />
                <span>Plan valid and ready for execution.</span>
              </>
            ) : (
              <>
                <AlertOctagon className="h-4 w-4 text-rose-500" />
                <span>Resolve compiler errors before starting run.</span>
              </>
            )}
          </div>

          <div className="flex flex-wrap items-center gap-2">
            <button
              type="button"
              onClick={onClose}
              className="rounded-lg border border-slate-200 bg-white px-3 py-1.5 text-xs font-medium text-slate-700 hover:bg-slate-50 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-200"
            >
              Close
            </button>
            <button
              type="button"
              disabled={!plan || plan.has_errors || starting}
              onClick={() => void handleStart(false)}
              className="inline-flex items-center gap-1.5 rounded-lg border border-indigo-500/40 bg-indigo-600/10 px-3.5 py-1.5 text-xs font-semibold text-indigo-700 transition hover:bg-indigo-600/20 disabled:opacity-40 dark:text-indigo-300"
            >
              <Play className="h-3.5 w-3.5" />
              Start Run
            </button>
            <button
              type="button"
              disabled={!plan || plan.has_errors || starting}
              onClick={() => void handleStart(true)}
              className="inline-flex items-center gap-1.5 rounded-lg bg-indigo-600 px-4 py-1.5 text-xs font-semibold text-white shadow-sm transition hover:bg-indigo-500 disabled:opacity-40"
            >
              <Sparkles className="h-3.5 w-3.5" />
              <Bot className="h-3.5 w-3.5" />
              Start &amp; Dispatch Mock Agents
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
