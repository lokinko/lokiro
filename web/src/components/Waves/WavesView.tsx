import {
  Bot,
  FileDiff,
  GitFork,
  Lock,
  Pause,
  Play,
  ShieldAlert,
  Square,
  Workflow,
} from "lucide-react";
import type { LokiroStore } from "../../state/useLokiroStore";
import {
  IsolationBadge,
  RunStatusPill,
  TaskStatusPill,
} from "../shared/StatusBadges";

interface WavesViewProps {
  store: LokiroStore;
}

export function WavesView({ store }: WavesViewProps) {
  const run = store.activeRun;
  const taskMap = new Map(store.tasks.map((t) => [t.id, t]));
  const stepByTask = new Map(store.runSteps.map((s) => [s.task_id, s]));

  if (!run) {
    return (
      <div className="flex h-full flex-col items-center justify-center gap-3 p-8 text-center">
        <Workflow className="h-10 w-10 text-slate-400" />
        <h2 className="text-sm font-semibold text-slate-800 dark:text-slate-100">
          No Active Workflow Run
        </h2>
        <p className="max-w-md text-xs text-slate-500 dark:text-slate-400">
          Open Board &amp; DAG and click <strong>Compile &amp; Run from Here</strong> on any task
          node to preview parallel lanes, serial barriers, and launch a run.
        </p>
        <button
          type="button"
          onClick={() => store.setActiveTab("board")}
          className="rounded-lg bg-indigo-600 px-3.5 py-1.5 text-xs font-semibold text-white hover:bg-indigo-500"
        >
          Go to Board &amp; DAG
        </button>
      </div>
    );
  }

  return (
    <div className="flex h-full flex-col overflow-hidden">
      {/* Run Control Header */}
      <div className="flex flex-wrap items-center justify-between gap-3 border-b border-slate-200 bg-white px-5 py-3 dark:border-slate-800 dark:bg-slate-950">
        <div className="flex flex-wrap items-center gap-3">
          <select
            aria-label="Select Run"
            value={run.id}
            onChange={(e) => void store.selectRun(e.target.value)}
            className="rounded-lg border border-slate-200 bg-slate-50 px-2.5 py-1 font-mono text-xs font-medium text-slate-800 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-200"
          >
            {store.runs.map((r) => (
              <option key={r.id} value={r.id}>
                {r.id} ({r.status})
              </option>
            ))}
          </select>
          <RunStatusPill status={run.status} />
          <span className="font-mono text-[11px] text-slate-500 dark:text-slate-400">
            Wave {run.current_wave} / {Math.max(0, run.compiled_plan.waves.length - 1)}
          </span>
          <span className="hidden rounded bg-slate-100 px-2 py-0.5 font-mono text-[10px] text-slate-500 sm:inline dark:bg-slate-900 dark:text-slate-400">
            {run.plan_hash}
          </span>
        </div>

        <div className="flex items-center gap-2">
          {run.status === "running" && (
            <button
              type="button"
              onClick={() => void store.controlRun(run.id, "pause")}
              className="inline-flex items-center gap-1 rounded-lg border border-amber-500/40 bg-amber-500/10 px-2.5 py-1 text-xs font-medium text-amber-700 hover:bg-amber-500/20 dark:text-amber-300"
            >
              <Pause className="h-3.5 w-3.5" />
              Pause
            </button>
          )}
          {run.status === "paused" && (
            <button
              type="button"
              onClick={() => void store.controlRun(run.id, "resume")}
              className="inline-flex items-center gap-1 rounded-lg border border-emerald-500/40 bg-emerald-500/10 px-2.5 py-1 text-xs font-medium text-emerald-700 hover:bg-emerald-500/20 dark:text-emerald-300"
            >
              <Play className="h-3.5 w-3.5" />
              Resume
            </button>
          )}
          {(run.status === "running" || run.status === "paused" || run.status === "waiting_approval") && (
            <button
              type="button"
              onClick={() => void store.controlRun(run.id, "cancel")}
              className="inline-flex items-center gap-1 rounded-lg border border-rose-500/40 bg-rose-500/10 px-2.5 py-1 text-xs font-medium text-rose-700 hover:bg-rose-500/20 dark:text-rose-300"
            >
              <Square className="h-3.5 w-3.5" />
              Cancel
            </button>
          )}
        </div>
      </div>

      {/* Wave Swimlanes */}
      <div className="flex-1 overflow-x-auto overflow-y-auto bg-slate-50 p-5 dark:bg-slate-950">
        <div className="flex min-h-full items-stretch gap-4">
          {run.compiled_plan.waves.map((wave) => {
            const isCurrent = wave.wave_index === run.current_wave && run.status === "running";
            return (
              <div key={wave.wave_index} className="flex items-stretch gap-3">
                {wave.is_serial_barrier && (
                  <div className="flex w-11 shrink-0 flex-col items-center justify-center rounded-xl border border-amber-500/40 bg-amber-500/10 px-1 py-3 text-center">
                    <ShieldAlert className="mb-1.5 h-4 w-4 text-amber-500" />
                    <span className="text-[10px] font-bold uppercase tracking-wide text-amber-700 dark:text-amber-300">
                      Barrier
                    </span>
                  </div>
                )}

                <div
                  className={`flex w-80 shrink-0 flex-col rounded-xl border p-3.5 ${
                    isCurrent
                      ? "border-indigo-500 bg-white shadow-md ring-2 ring-indigo-500/15 dark:bg-slate-900"
                      : "border-slate-200 bg-white/80 dark:border-slate-800 dark:bg-slate-900/70"
                  }`}
                >
                  <div className="mb-2 flex items-center justify-between">
                    <div className="flex items-center gap-2">
                      <span className="font-mono text-xs font-bold text-slate-900 dark:text-white">
                        Wave {wave.wave_index}
                      </span>
                      {isCurrent && (
                        <span className="rounded bg-indigo-600 px-1.5 py-0.5 text-[10px] font-semibold text-white">
                          Active
                        </span>
                      )}
                    </div>
                    <span className="text-[11px] text-slate-500 dark:text-slate-400">
                      {wave.lanes.length > 1
                        ? `${wave.lanes.length} parallel lanes`
                        : "1 serial lane"}
                    </span>
                  </div>

                  {wave.barrier_reason && (
                    <div className="mb-2.5 rounded-lg border border-amber-500/30 bg-amber-500/10 px-2.5 py-1.5 text-[11px] text-amber-800 dark:text-amber-200">
                      {wave.barrier_reason}
                    </div>
                  )}

                  <div className="space-y-3">
                    {wave.lanes.map((lane) => {
                      const task = taskMap.get(lane.task_id);
                      const step = stepByTask.get(lane.task_id);
                      const stepLeases = store.leases.filter((l) => l.task_id === lane.task_id);

                      return (
                        <div
                          key={lane.task_id}
                          className="rounded-xl border border-slate-200 bg-slate-50/70 p-3 dark:border-slate-800 dark:bg-slate-950/70"
                        >
                          <div className="mb-1.5 flex items-start justify-between gap-2">
                            <span className="text-xs font-semibold text-slate-900 dark:text-white">
                              {task?.title ?? lane.task_id}
                            </span>
                            <TaskStatusPill status={step?.status ?? task?.status ?? "backlog"} />
                          </div>

                          <div className="mb-2 flex flex-wrap items-center gap-1">
                            <IsolationBadge mode={lane.isolation_mode} />
                            {(step?.agent_id ?? lane.assigned_agent_id) && (
                              <span className="inline-flex items-center gap-1 rounded border border-indigo-500/30 bg-indigo-500/10 px-1.5 py-0.5 font-mono text-[10px] text-indigo-700 dark:text-indigo-300">
                                <Bot className="h-2.5 w-2.5" />
                                {step?.agent_id ?? lane.assigned_agent_id}
                              </span>
                            )}
                          </div>

                          {(step?.worktree_path || lane.worktree_branch) && (
                            <div className="mb-1.5 flex items-center gap-1 truncate font-mono text-[10px] text-teal-700 dark:text-teal-300">
                              <GitFork className="h-3 w-3 shrink-0" />
                              <span className="truncate">
                                {step?.worktree_path ?? lane.worktree_branch}
                              </span>
                            </div>
                          )}

                          {stepLeases.length > 0 && (
                            <div className="mb-1.5 flex flex-wrap gap-1">
                              {stepLeases.map((lease) => (
                                <span
                                  key={lease.id}
                                  className="inline-flex items-center gap-1 rounded bg-amber-500/15 px-1.5 py-0.5 font-mono text-[10px] text-amber-700 dark:text-amber-300"
                                >
                                  <Lock className="h-2.5 w-2.5" />
                                  {lease.glob_pattern}
                                </span>
                              ))}
                            </div>
                          )}

                          {step?.diff_summary && (
                            <div className="mt-2 rounded border border-slate-200 bg-white px-2 py-1 font-mono text-[10px] text-slate-600 dark:border-slate-800 dark:bg-slate-900 dark:text-slate-300">
                              <div className="mb-0.5 flex items-center gap-1 font-sans text-[10px] font-semibold text-slate-400">
                                <FileDiff className="h-3 w-3" /> Diff
                              </div>
                              {step.diff_summary}
                            </div>
                          )}

                          {step?.handoff_summary && (
                            <p className="mt-1.5 text-[11px] text-slate-600 dark:text-slate-300">
                              {step.handoff_summary}
                            </p>
                          )}

                          {step?.error_message && (
                            <p className="mt-1.5 rounded bg-rose-500/10 px-2 py-1 text-[11px] text-rose-600 dark:text-rose-300">
                              {step.error_message}
                            </p>
                          )}
                        </div>
                      );
                    })}
                  </div>
                </div>
              </div>
            );
          })}
        </div>
      </div>
    </div>
  );
}
