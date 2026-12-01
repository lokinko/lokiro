import { useState } from "react";
import {
  Bot,
  Check,
  FileDiff,
  GitFork,
  Lock,
  MessageSquare,
  Pause,
  Play,
  RotateCcw,
  ShieldAlert,
  Square,
  Workflow,
  X,
} from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { AgentProvider } from "../../types";
import { readStr, resolveModelDisplay } from "../../utils/modelPresets";
import {
  AuthorBadge,
  HumanConfirmBadge,
  IsolationBadge,
  ModelTelemetryBadges,
  ProviderBadge,
  RunStatusPill,
  TaskPhasePill,
  TaskStatusPill,
  type TaskPhasePillKind,
} from "../shared/StatusBadges";
import {
  TaskConversationBadge,
  type LiveActivityView,
} from "../shared/TaskConversationBadge";

interface WavesViewProps {
  store: LokiroStore;
}

export function WavesView({ store }: WavesViewProps) {
  const { t, runStatusLabel } = useI18n();
  const run = store.activeRun;
  const taskMap = new Map(store.tasks.map((item) => [item.id, item]));
  const stepByTask = new Map(
    (run ? store.runSteps.filter((s) => s.run_id === run.id) : []).map((s) => [s.task_id, s])
  );
  const agentMap = new Map(store.agents.map((a) => [a.id, a]));
  const [notesByApproval, setNotesByApproval] = useState<Record<string, string>>({});
  const [resolvingId, setResolvingId] = useState<string | null>(null);
  const [recovering, setRecovering] = useState(false);
  const [retryingConflictId, setRetryingConflictId] = useState<string | null>(null);

  if (!run) {
    return (
      <div className="flex h-full flex-col items-center justify-center gap-3 p-8 text-center">
        <div className="flex h-11 w-11 items-center justify-center rounded-2xl bg-zinc-100 text-zinc-400 dark:bg-zinc-900">
          <Workflow className="h-5 w-5" />
        </div>
        <h2 className="text-sm font-semibold text-zinc-900 dark:text-zinc-100">
          {t("暂无活跃运行", "No Active Run")}
        </h2>
        <p className="max-w-sm text-xs leading-relaxed text-zinc-500 dark:text-zinc-400">
          {t(
            "前往任务板点击「编译并运行」，即可在此查看并行波次并对完成的子任务进行人工验收。",
            "Start a workflow from the Board to watch parallel execution waves and confirm completed subtasks."
          )}
        </p>
        <button
          type="button"
          onClick={() => store.setActiveTab("board")}
          className="mt-1 rounded-lg bg-indigo-600 px-3.5 py-1.5 text-xs font-medium text-white transition hover:bg-indigo-500"
        >
          {t("前往任务板", "Open Board")}
        </button>
      </div>
    );
  }

  const isDecomposing = (() => {
    if (
      run.status === "completed" ||
      run.status === "failed" ||
      run.status === "cancelled" ||
      run.status === "paused"
    ) {
      return false;
    }
    let decomposing = false;
    const ordered = [...store.auditEvents].sort((a, b) => a.seq - b.seq);
    for (const ev of ordered) {
      if (ev.run_id !== run.id) continue;
      if (ev.event_type === "run.decomposing_started") decomposing = true;
      if (
        ev.event_type === "run.decomposing_completed" ||
        ev.event_type === "run.cancelled" ||
        ev.event_type === "run.failed" ||
        ev.event_type === "run.completed"
      ) {
        decomposing = false;
      }
    }
    return decomposing;
  })();

  const totalWaves = Math.max(1, run.compiled_plan.waves.length);
  const runConflicts = store.worktreeConflicts.filter((c) => c.run_id === run.id);

  const handleControlRun = async (action: "pause" | "resume" | "cancel") => {
    try {
      await store.controlRun(run.id, action);
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("控制运行失败", "Failed to update run state")
      );
    }
  };

  const handleRecoverRun = async () => {
    if (recovering) return;
    setRecovering(true);
    try {
      await store.recoverRun(run.id);
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("故障恢复失败", "Failed to recover run")
      );
    } finally {
      setRecovering(false);
    }
  };

  return (
    <div className="flex h-full flex-col overflow-hidden">
      {/* Slim Run Control Header */}
      <div className="flex flex-wrap items-center justify-between gap-3 border-b border-zinc-200/80 bg-white/70 px-5 py-2.5 backdrop-blur-xs dark:border-zinc-800/80 dark:bg-zinc-950/70">
        <div className="flex flex-wrap items-center gap-2.5">
          <select
            aria-label={t("选择运行", "Select Run")}
            value={run.id}
            onChange={(e) => void store.selectRun(e.target.value)}
            className="rounded-lg border border-zinc-200 bg-white px-2.5 py-1 font-mono text-xs font-medium text-zinc-800 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200"
          >
            {store.runs.map((r) => (
              <option key={r.id} value={r.id}>
                {r.id} ({runStatusLabel(r.status)})
              </option>
            ))}
          </select>
          <RunStatusPill status={run.status} />
          <span
            title={`Plan hash: ${run.plan_hash}`}
            className="font-mono text-[11px] text-zinc-400"
          >
            {t(`第 ${run.current_wave + 1} / ${totalWaves} 波次`, `Wave ${run.current_wave + 1} / ${totalWaves}`)}
          </span>
        </div>

        <div className="flex items-center gap-1.5">
          {run.status === "running" && (
            <button
              type="button"
              onClick={() => void handleControlRun("pause")}
              className="inline-flex items-center gap-1 rounded-lg border border-zinc-200 bg-white px-2.5 py-1 text-xs font-medium text-zinc-700 transition hover:bg-zinc-50 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200 dark:hover:bg-zinc-800"
            >
              <Pause className="h-3.5 w-3.5" />
              {t("暂停", "Pause")}
            </button>
          )}
          {run.status === "paused" && (
            <button
              type="button"
              onClick={() => void handleControlRun("resume")}
              className="inline-flex items-center gap-1 rounded-lg bg-emerald-600 px-2.5 py-1 text-xs font-medium text-white transition hover:bg-emerald-500"
            >
              <Play className="h-3.5 w-3.5" />
              {t("恢复", "Resume")}
            </button>
          )}
          {(run.status === "running" ||
            run.status === "paused" ||
            run.status === "waiting_approval") && (
            <>
              <button
                type="button"
                disabled={recovering}
                onClick={() => void handleRecoverRun()}
                title={t("检查并恢复卡住或中断的任务", "Recover stuck or interrupted tasks")}
                className="inline-flex items-center gap-1 rounded-lg border border-amber-500/30 bg-amber-500/10 px-2.5 py-1 text-xs font-medium text-amber-700 transition hover:bg-amber-500/20 disabled:opacity-50 dark:text-amber-300"
              >
                <RotateCcw className={`h-3.5 w-3.5 ${recovering ? "animate-spin" : ""}`} />
                {t("故障恢复", "Recover")}
              </button>
              <button
                type="button"
                onClick={() => void handleControlRun("cancel")}
                className="inline-flex items-center gap-1 rounded-lg px-2.5 py-1 text-xs font-medium text-rose-600 transition hover:bg-rose-500/10 dark:text-rose-400"
              >
                <Square className="h-3 w-3" />
                {t("停止", "Stop")}
              </button>
            </>
          )}
        </div>
      </div>

      {isDecomposing && (
        <div className="border-b border-indigo-500/20 bg-indigo-500/8 px-5 py-2 text-xs text-indigo-700 dark:text-indigo-300">
          {t(
            "智能体正在自顶向下理解并拆解任务，完成后自动启动底层叶子波次...",
            "Decomposing tasks top-down before launching leaf waves..."
          )}
        </div>
      )}

      {runConflicts.length > 0 && (
        <div className="border-b border-amber-500/25 bg-amber-500/5 px-5 py-3">
          <div className="mb-2 flex items-center justify-between gap-2">
            <div className="flex items-center gap-1.5 text-xs font-semibold text-amber-800 dark:text-amber-200">
              <GitFork className="h-3.5 w-3.5" />
              {t(
                `工作树合并冲突双 Agent 协同 (${runConflicts.length})`,
                `Worktree Merge Conflicts (${runConflicts.length})`
              )}
            </div>
          </div>
          <div className="grid gap-2 md:grid-cols-2">
            {runConflicts.map((c) => {
              const incomingTitle = taskMap.get(c.incoming_task_id)?.title ?? c.incoming_task_id;
              const cpTitle = c.counterparty_task_id
                ? taskMap.get(c.counterparty_task_id)?.title ?? c.counterparty_task_id
                : t("外部目标分支提交", "Target branch commit");
              const statusBadge =
                c.status === "resolved"
                  ? {
                      label: t("已协同解决", "Resolved"),
                      cls: "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300",
                    }
                  : c.status === "resolving"
                  ? {
                      label: t("协同解决中", "Resolving"),
                      cls: "bg-indigo-500/15 text-indigo-700 dark:text-indigo-300",
                    }
                  : {
                      label: t("待人工介入", "Needs Attention"),
                      cls: "bg-rose-500/15 text-rose-700 dark:text-rose-300",
                    };

              return (
                <div
                  key={c.id}
                  className="flex flex-col justify-between gap-2 rounded-xl border border-amber-500/25 bg-white p-2.5 text-xs dark:bg-zinc-900"
                >
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="min-w-0 font-medium text-zinc-800 dark:text-zinc-100">
                      <span className="truncate">{incomingTitle}</span>
                      <span className="mx-1.5 text-zinc-400">×</span>
                      <span className="truncate">{cpTitle}</span>
                    </div>
                    <span className={`rounded-full px-2 py-0.5 text-[10px] font-medium ${statusBadge.cls}`}>
                      {statusBadge.label}
                    </span>
                  </div>

                  <div className="flex flex-wrap items-center gap-1.5 text-[10px] text-zinc-500 dark:text-zinc-400">
                    {c.incoming_agent_id && (
                      <span className="rounded bg-zinc-100 px-1.5 py-0.5 font-mono dark:bg-zinc-800">
                        {c.incoming_agent_id}
                      </span>
                    )}
                    {c.counterparty_agent_id && (
                      <span className="rounded bg-zinc-100 px-1.5 py-0.5 font-mono dark:bg-zinc-800">
                        {c.counterparty_agent_id}
                      </span>
                    )}
                    {c.conflicted_files.map((f) => (
                      <span
                        key={f}
                        className="rounded bg-amber-500/10 px-1.5 py-0.5 font-mono text-amber-700 dark:text-amber-300"
                      >
                        {f}
                      </span>
                    ))}
                  </div>

                  {(c.resolution_summary || c.last_error) && (
                    <p className="text-[11px] text-zinc-500 dark:text-zinc-400">
                      {c.resolution_summary ?? c.last_error}
                    </p>
                  )}

                  <div className="flex flex-wrap items-center gap-1.5">
                    {c.conflict_channel_id && (
                      <button
                        type="button"
                        onClick={() => {
                          void store.loadChannelMessages(c.conflict_channel_id!);
                          store.setActiveTab("discussions");
                        }}
                        className="inline-flex items-center gap-1 rounded-lg border border-zinc-200 px-2 py-1 text-[11px] font-medium text-zinc-700 hover:bg-zinc-100 dark:border-zinc-700 dark:text-zinc-200 dark:hover:bg-zinc-800"
                      >
                        <MessageSquare className="h-3 w-3" />
                        {t("查看协同讨论", "Open Conflict Channel")}
                      </button>
                    )}
                    {(c.status === "escalated" || c.status === "failed") && (
                      <button
                        type="button"
                        disabled={retryingConflictId === c.id}
                        onClick={async () => {
                          setRetryingConflictId(c.id);
                          try {
                            await store.retryWorktreeConflict(c.id);
                          } catch (err) {
                            store.notify(
                              "error",
                              err instanceof Error
                                ? err.message
                                : t("重试协同解决失败", "Conflict retry failed")
                            );
                          } finally {
                            setRetryingConflictId(null);
                          }
                        }}
                        className="inline-flex items-center gap-1 rounded-lg bg-amber-600 px-2.5 py-1 text-[11px] font-medium text-white transition hover:bg-amber-500 disabled:opacity-50"
                      >
                        <RotateCcw className={`h-3 w-3 ${retryingConflictId === c.id ? "animate-spin" : ""}`} />
                        {t("重试协同合并", "Retry Joint Merge")}
                      </button>
                    )}
                  </div>
                </div>
              );
            })}
          </div>
        </div>
      )}

      {/* Wave Swimlanes */}
      <div className="flex-1 overflow-x-auto overflow-y-auto bg-zinc-50 p-5 dark:bg-zinc-950">
        <div className="flex min-h-full items-stretch gap-4">
          {run.compiled_plan.waves.map((wave) => {
            const isCurrent =
              wave.wave_index === run.current_wave &&
              (run.status === "running" || run.status === "waiting_approval");
            const isWaitingApproval = isCurrent && run.status === "waiting_approval";
            return (
              <div key={wave.wave_index} className="flex items-stretch gap-3">
                {wave.is_serial_barrier && (
                  <div
                    title={wave.barrier_reason ?? t("串行屏障", "Serial barrier")}
                    className="flex w-9 shrink-0 flex-col items-center justify-center rounded-xl border border-amber-500/30 bg-amber-500/8 px-1 py-3 text-center"
                  >
                    <ShieldAlert className="h-3.5 w-3.5 text-amber-500" />
                  </div>
                )}

                <div
                  className={`flex w-80 shrink-0 flex-col rounded-2xl border p-3.5 transition ${
                    isWaitingApproval
                      ? "border-amber-500/60 bg-white shadow-sm dark:bg-zinc-900"
                      : isCurrent
                      ? "border-indigo-500/60 bg-white shadow-sm dark:bg-zinc-900"
                      : "border-zinc-200/80 bg-zinc-100/60 dark:border-zinc-800/80 dark:bg-zinc-900/40"
                  }`}
                >
                  <div className="mb-3 flex items-center justify-between">
                    <div className="flex items-center gap-2">
                      <span className="text-xs font-semibold text-zinc-900 dark:text-zinc-100">
                        {t(`波次 ${wave.wave_index + 1}`, `Wave ${wave.wave_index + 1}`)}
                      </span>
                      {isCurrent && (
                        <span
                          className={`rounded-full px-2 py-0.5 text-[10px] font-medium ${
                            isWaitingApproval
                              ? "bg-amber-500/15 text-amber-700 dark:text-amber-300"
                              : "bg-indigo-500/10 text-indigo-600 dark:text-indigo-300"
                          }`}
                        >
                          {isWaitingApproval
                            ? t("待验收", "Waiting Approval")
                            : t("执行中", "Active")}
                        </span>
                      )}
                    </div>
                    <span className="text-[11px] text-zinc-400">
                      {wave.lanes.length > 1
                        ? t(`${wave.lanes.length} 并行`, `${wave.lanes.length} parallel`)
                        : t("串行", "Serial")}
                    </span>
                  </div>

                  {wave.barrier_reason && (
                    <div className="mb-3 rounded-lg bg-amber-500/10 px-2.5 py-1.5 text-[11px] text-amber-800 dark:text-amber-200">
                      {wave.barrier_reason}
                    </div>
                  )}

                  <div className="space-y-2.5">
                    {wave.lanes.map((lane) => {
                      const task = taskMap.get(lane.task_id);
                      const step = stepByTask.get(lane.task_id);
                      const agentId = step?.agent_id ?? lane.assigned_agent_id ?? undefined;
                      const agent = agentId ? agentMap.get(agentId) : undefined;
                      const runActivity = store.runTaskActivityByKey[`${run.id}:${lane.task_id}`];
                      const taskActivity = store.taskActivityById[lane.task_id];
                      const activity = (runActivity ??
                        (taskActivity && (!taskActivity.runId || taskActivity.runId === run.id)
                          ? taskActivity
                          : undefined)) as LiveActivityView | undefined;
                      const stepStatus = step?.status ?? task?.status ?? "backlog";
                      const childTasks = store.tasks.filter(
                        (item) => item.parent_task_id === lane.task_id && item.status !== "cancelled"
                      );
                      const isParentRollup =
                        (!lane.is_leaf && childTasks.length > 0) ||
                        activity?.stepRole === "parent_rollup" ||
                        activity?.phase === "optimizing";
                      const childConflicts = store.worktreeConflicts.filter(
                        (c) =>
                          c.status !== "resolved" &&
                          childTasks.some((ct) => ct.id === c.incoming_task_id)
                      );
                      const wavePhaseKind: TaskPhasePillKind | null = (() => {
                        if (
                          (activity?.phase === "optimizing" && activity.active) ||
                          (isParentRollup && (stepStatus === "running" || stepStatus === "claimed"))
                        ) {
                          return "optimizing";
                        }
                        if (
                          childConflicts.some((c) => c.status === "resolving") ||
                          (activity?.phase === "merging" &&
                            activity.mergeStatus === "conflict_resolving")
                        ) {
                          return "conflict_resolving";
                        }
                        if (
                          childConflicts.some((c) => c.status === "escalated") ||
                          (activity?.phase === "merging" && activity.mergeStatus === "escalated")
                        ) {
                          return "merge_escalated";
                        }
                        if (
                          childConflicts.some((c) => c.status === "failed") ||
                          (activity?.phase === "merging" && activity.mergeStatus === "failed")
                        ) {
                          return "merge_failed";
                        }
                        if (
                          activity?.phase === "merging" &&
                          (activity.active || activity.mergeStatus === "merging")
                        ) {
                          return "merging";
                        }
                        if (isParentRollup && stepStatus === "done") {
                          return "optimized";
                        }
                        if (isParentRollup) {
                          return "parent_rollup";
                        }
                        return null;
                      })();
                      const waveMergeProgress =
                        typeof activity?.mergedChildCount === "number" &&
                        typeof activity?.totalChildCount === "number" &&
                        activity.totalChildCount > 0
                          ? { done: activity.mergedChildCount, total: activity.totalChildCount }
                          : childTasks.length > 0 &&
                            (wavePhaseKind === "merging" ||
                              wavePhaseKind === "conflict_resolving")
                          ? {
                              done: childTasks.filter((ct) => ct.status === "done").length,
                              total: childTasks.length,
                            }
                          : null;
                      const resolvedProvider = (step?.provider ??
                        activity?.provider ??
                        agent?.provider ??
                        task?.preferred_provider) as AgentProvider | undefined;
                      const modelInfo = resolveModelDisplay({
                        actualModel:
                          step?.actual_model ??
                          activity?.actualModel ??
                          readStr(agent?.metadata?.actual_model),
                        effectiveModel:
                          step?.effective_model ??
                          activity?.effectiveModel ??
                          readStr(agent?.metadata?.effective_model) ??
                          step?.model ??
                          activity?.model ??
                          readStr(agent?.metadata?.model),
                        requestedModel:
                          step?.requested_model ??
                          activity?.requestedModel ??
                          readStr(agent?.metadata?.requested_model) ??
                          readStr(task?.metadata?.model),
                        fallbackUsed:
                          step?.fallback_used ??
                          activity?.fallbackUsed ??
                          agent?.metadata?.fallback_used === true,
                        fallbackFrom:
                          step?.fallback_from ??
                          activity?.fallbackFrom ??
                          readStr(agent?.metadata?.fallback_from),
                        fallbackReason:
                          step?.fallback_reason ??
                          activity?.fallbackReason ??
                          readStr(agent?.metadata?.fallback_reason),
                      });
                      const stepLeases = store.leases.filter(
                        (l) => l.task_id === lane.task_id && (!l.run_id || l.run_id === run.id)
                      );
                      const requiresConfirm =
                        lane.requires_human_confirmation ||
                        Boolean(run.compiled_plan.human_confirm_task_ids?.includes(lane.task_id));
                      const pendingApproval = store.approvals.find(
                        (a) =>
                          a.status === "pending" &&
                          a.kind === "task_completion" &&
                          a.task_id === lane.task_id &&
                          (!a.run_id || a.run_id === run.id)
                      );

                      return (
                        <div
                          key={lane.task_id}
                          className="rounded-xl border border-zinc-200/80 bg-white p-3 shadow-2xs dark:border-zinc-800 dark:bg-zinc-900"
                        >
                          <div className="mb-2 flex items-start justify-between gap-2">
                            <span className="text-[13px] font-medium leading-snug text-zinc-900 dark:text-zinc-100">
                              {task?.title ?? lane.task_id}
                            </span>
                            <TaskStatusPill status={stepStatus} />
                          </div>

                          <div className="flex flex-wrap items-center gap-1.5">
                            {wavePhaseKind && (
                              <TaskPhasePill
                                kind={wavePhaseKind}
                                progress={waveMergeProgress}
                                compact
                              />
                            )}
                            <AuthorBadge authorType={lane.created_by_type ?? task?.created_by_type} />
                            {requiresConfirm && <HumanConfirmBadge />}
                            <IsolationBadge mode={lane.isolation_mode} />
                            <ProviderBadge provider={resolvedProvider} />
                            {agentId && (
                              <span className="inline-flex items-center gap-1 rounded-md bg-zinc-100 px-1.5 py-0.5 font-mono text-[10px] text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300">
                                <Bot className="h-2.5 w-2.5" />
                                {agentId}
                              </span>
                            )}
                            {activity?.conversationId && (
                              <span
                                title={activity.conversationId}
                                className="inline-flex items-center gap-1 rounded-md bg-zinc-100 px-1.5 py-0.5 font-mono text-[10px] text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300"
                              >
                                <MessageSquare className="h-2.5 w-2.5" />
                                #{activity.conversationId.slice(0, 8)}
                              </span>
                            )}
                          </div>

                          {activity &&
                            (activity.phase === "merging" ||
                              activity.phase === "optimizing" ||
                              activity.active) && (
                              <TaskConversationBadge
                                activity={activity}
                                taskStatus={stepStatus}
                                variant="compact"
                                onCopied={(convId) =>
                                  store.notify(
                                    "info",
                                    t(
                                      `已复制对话 ID ${convId.slice(0, 8)}`,
                                      `Copied conversation ID ${convId.slice(0, 8)}`
                                    )
                                  )
                                }
                              />
                            )}

                          {(modelInfo.primaryModel ||
                            modelInfo.fallbackUsed ||
                            modelInfo.fallbackReason) && (
                            <div className="mt-2">
                              <ModelTelemetryBadges info={modelInfo} showReason />
                            </div>
                          )}

                          {(step?.worktree_path || lane.worktree_branch) && (
                            <div className="mt-2 flex items-center gap-1 truncate font-mono text-[10px] text-teal-600 dark:text-teal-400">
                              <GitFork className="h-3 w-3 shrink-0" />
                              <span className="truncate">
                                {step?.worktree_path ?? lane.worktree_branch}
                              </span>
                            </div>
                          )}

                          {stepLeases.length > 0 && (
                            <div className="mt-1.5 flex flex-wrap gap-1">
                              {stepLeases.map((lease) => (
                                <span
                                  key={lease.id}
                                  className="inline-flex items-center gap-1 rounded-md bg-amber-500/10 px-1.5 py-0.5 font-mono text-[10px] text-amber-700 dark:text-amber-300"
                                >
                                  <Lock className="h-2.5 w-2.5" />
                                  {lease.glob_pattern}
                                </span>
                              ))}
                            </div>
                          )}

                          {step?.diff_summary && (
                            <div className="mt-2 rounded-lg bg-zinc-50 px-2.5 py-1.5 font-mono text-[10px] text-zinc-600 dark:bg-zinc-950 dark:text-zinc-300">
                              <div className="mb-0.5 flex items-center gap-1 font-sans text-[10px] font-medium text-zinc-400">
                                <FileDiff className="h-3 w-3" /> {t("变更摘要", "Diff")}
                              </div>
                              {step.diff_summary}
                            </div>
                          )}

                          {step?.handoff_summary && (
                            <p className="mt-2 text-[11px] leading-relaxed text-zinc-500 dark:text-zinc-400">
                              {step.handoff_summary}
                            </p>
                          )}

                          {step?.error_message && (
                            <p className="mt-2 rounded-lg bg-rose-500/10 px-2.5 py-1.5 text-[11px] text-rose-600 dark:text-rose-300">
                              {step.error_message}
                            </p>
                          )}

                          {/* Inline Human Acceptance Gate */}
                          {(step?.status ?? task?.status) === "in_review" && pendingApproval && (
                            <div className="mt-3 space-y-2 rounded-xl border border-amber-400/40 bg-amber-500/8 p-2.5">
                              <div className="text-[11px] font-semibold text-amber-800 dark:text-amber-200">
                                {t("人工验收确认", "Human Acceptance Gate")}
                              </div>
                              <input
                                value={notesByApproval[pendingApproval.id] ?? ""}
                                onChange={(e) =>
                                  setNotesByApproval((prev) => ({
                                    ...prev,
                                    [pendingApproval.id]: e.target.value,
                                  }))
                                }
                                placeholder={t("可选验收备注...", "Optional review note...")}
                                className="w-full rounded-lg border border-amber-500/25 bg-white px-2.5 py-1 text-[11px] text-zinc-900 outline-none focus:border-amber-500 dark:bg-zinc-900 dark:text-zinc-100"
                              />
                              <div className="flex items-center gap-1.5">
                                <button
                                  type="button"
                                  disabled={resolvingId === pendingApproval.id}
                                  onClick={async () => {
                                    setResolvingId(pendingApproval.id);
                                    try {
                                      await store.resolveApproval(pendingApproval.id, {
                                        decision: "approved",
                                        decided_by: "human_director",
                                        decision_note:
                                          notesByApproval[pendingApproval.id]?.trim() ||
                                          "Confirmed on Waves board",
                                      });
                                    } catch (err) {
                                      store.notify(
                                        "error",
                                        err instanceof Error
                                          ? err.message
                                          : t("提交验收失败", "Failed to approve")
                                      );
                                    } finally {
                                      setResolvingId(null);
                                    }
                                  }}
                                  className="inline-flex flex-1 items-center justify-center gap-1 rounded-lg bg-emerald-600 px-2.5 py-1.5 text-[11px] font-medium text-white transition hover:bg-emerald-500 disabled:opacity-40"
                                >
                                  <Check className="h-3 w-3" />
                                  {t("确认完成", "Approve")}
                                </button>
                                <button
                                  type="button"
                                  disabled={resolvingId === pendingApproval.id}
                                  onClick={async () => {
                                    setResolvingId(pendingApproval.id);
                                    try {
                                      await store.resolveApproval(pendingApproval.id, {
                                        decision: "rejected",
                                        decided_by: "human_director",
                                        decision_note:
                                          notesByApproval[pendingApproval.id]?.trim() ||
                                          "Needs rework",
                                      });
                                    } catch (err) {
                                      store.notify(
                                        "error",
                                        err instanceof Error
                                          ? err.message
                                          : t("提交打回失败", "Failed to reject")
                                      );
                                    } finally {
                                      setResolvingId(null);
                                    }
                                  }}
                                  className="inline-flex items-center justify-center gap-1 rounded-lg border border-rose-500/30 bg-white px-2.5 py-1.5 text-[11px] font-medium text-rose-600 transition hover:bg-rose-500/10 disabled:opacity-40 dark:bg-zinc-900 dark:text-rose-400"
                                >
                                  <X className="h-3 w-3" />
                                  {t("打回", "Reject")}
                                </button>
                              </div>
                            </div>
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
