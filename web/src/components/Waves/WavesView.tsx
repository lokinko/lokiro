import { useMemo, useState } from "react";
import {
  AlertOctagon,
  AlertTriangle,
  ArrowDown,
  ArrowUp,
  ArrowUpRight,
  Bot,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  ChevronsDownUp,
  ChevronsUpDown,
  Clock,
  Columns3,
  CornerDownRight,
  FileDiff,
  FileText,
  FolderGit2,
  GitFork,
  Layers,
  Lock,
  MessageSquare,
  Pause,
  Play,
  RotateCcw,
  ShieldAlert,
  ShieldCheck,
  Square,
  Workflow,
  X,
} from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { AgentProvider, TaskNode, TaskStatus, WorkflowRun } from "../../types";
import {
  buildExecutionStack,
  orderStackFrames,
  type ExecutionStackDirection,
  type ExecutionStackFrame,
  type ExecutionStackLane,
  type ExecutionStackTaskRef,
  type StackFrameRole,
} from "../../utils/executionStack";
import { readStr, resolveModelDisplay } from "../../utils/modelPresets";
import { resolveReadableTaskTitle } from "../../utils/taskTitle";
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

type WavesLayoutMode = "stack" | "swimlanes";

const UUID_REGEX =
  /\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b/gi;

function escapeRegex(raw: string): string {
  return raw.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function readableTitleFromTask(task: TaskNode | undefined): string {
  if (!task) return "";
  const raw = task.title?.trim() ?? "";
  const hasGenerated =
    typeof task.metadata?.conversation_generated_title === "string" &&
    task.metadata.conversation_generated_title.trim().length > 0;
  if (!raw && !hasGenerated) return "";
  return resolveReadableTaskTitle(task).displayTitle;
}

function taskTitleOf(taskId: string, taskMap: Map<string, TaskNode>): string {
  const title = readableTitleFromTask(taskMap.get(taskId));
  if (title) return title;
  return taskId.length > 12 ? taskId.slice(0, 8) : taskId;
}

function formatReadableTaskText(text: string, taskMap: Map<string, TaskNode>): string {
  if (!text || taskMap.size === 0) return text;

  let out = text.replace(
    /\bhandoff:([^\s,'"\])]+)->([^\s,'"\])]+)/g,
    (full, fromId: string, toId: string) => {
      if (!taskMap.has(fromId) && !taskMap.has(toId)) return full;
      return `handoff:${taskTitleOf(fromId, taskMap)} → ${taskTitleOf(toId, taskMap)}`;
    }
  );

  out = out.replace(/\btask:([^\s,'"\])]+)/g, (full, tid: string) => {
    if (!taskMap.has(tid)) return full;
    return `task:${taskTitleOf(tid, taskMap)}`;
  });

  out = out.replace(UUID_REGEX, (match, offset: number, source: string) => {
    const task = taskMap.get(match);
    const title = readableTitleFromTask(task);
    if (!title) return match;
    const rawTitle = task?.title?.trim() ?? "";
    const before = source.slice(0, offset);
    if (before.endsWith(`${title} (`) || (rawTitle && before.endsWith(`${rawTitle} (`))) {
      return match.slice(0, 8);
    }
    return `${title} (${match.slice(0, 8)})`;
  });

  const nonUuidIds = Array.from(taskMap.keys())
    .filter((id) => !/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(id))
    .sort((a, b) => b.length - a.length);

  for (const id of nonUuidIds) {
    const task = taskMap.get(id);
    const title = readableTitleFromTask(task);
    if (!title || title === id) continue;
    const rawTitle = task?.title?.trim() ?? "";
    const escaped = escapeRegex(id);
    const label = `${title} (${id.slice(0, 8)})`;
    if (id.length >= 6) {
      const re = new RegExp(`(^|[^A-Za-z0-9_-])(${escaped})(?=$|[^A-Za-z0-9_-])`, "g");
      out = out.replace(re, (full, prefix: string, _m: string, offset: number, source: string) => {
        const before = source.slice(0, offset + prefix.length);
        if (before.endsWith(`${title} (`) || (rawTitle && before.endsWith(`${rawTitle} (`))) {
          return full;
        }
        return `${prefix}${label}`;
      });
    } else {
      const quotedRe = new RegExp(`(['"\\[])${escaped}(['"\\]])`, "g");
      out = out.replace(quotedRe, `$1${label}$2`);
    }
  }

  return out;
}

function formatReadableChannelName(
  channelName: string,
  taskMap: Map<string, TaskNode>,
  t: (zh: string, en: string) => string
): string {
  if (channelName.startsWith("handoff:")) {
    const rest = channelName.slice("handoff:".length);
    const arrowIdx = rest.indexOf("->");
    if (arrowIdx !== -1) {
      const fromId = rest.slice(0, arrowIdx);
      const toId = rest.slice(arrowIdx + 2);
      return `${t("交接：", "Handoff: ")}${taskTitleOf(fromId, taskMap)} → ${taskTitleOf(toId, taskMap)}`;
    }
  }
  if (channelName.startsWith("task:")) {
    const tid = channelName.slice("task:".length);
    return `${t("任务：", "Task: ")}${taskTitleOf(tid, taskMap)}`;
  }
  if (channelName.startsWith("wave:")) {
    const idx = Number(channelName.slice("wave:".length));
    if (!Number.isNaN(idx)) {
      return t(`波次 ${idx + 1} 协同`, `Wave ${idx + 1} Sync`);
    }
  }
  if (channelName === "workspace:run") {
    return t("工作区全局频道", "Workspace Run");
  }
  return formatReadableTaskText(channelName, taskMap);
}

function formatRunSelectorOption(
  runItem: WorkflowRun,
  taskMap: Map<string, TaskNode>,
  statusText: string
): string {
  const entryIds = runItem.compiled_plan.entry_task_ids ?? [];
  const entryTitles = entryIds.map((id) => taskTitleOf(id, taskMap));
  const summary =
    entryTitles.length === 0
      ? runItem.id.slice(0, 8)
      : entryTitles.length <= 2
      ? entryTitles.join(" / ")
      : `${entryTitles.slice(0, 2).join(" / ")} +${entryTitles.length - 2}`;
  return `${summary} · ${statusText} · #${runItem.id.slice(0, 8)}`;
}

function formatTaskRefPreview(
  refs: readonly ExecutionStackTaskRef[],
  sep: string,
  maxVisible = 2
): { label: string; overflow: number; tooltip: string } {
  const formatOne = (r: ExecutionStackTaskRef) =>
    r.stepNumber !== null ? `#${r.stepNumber} ${r.title}` : r.title;
  const visible = refs.slice(0, maxVisible).map(formatOne).join(sep);
  const overflow = Math.max(0, refs.length - maxVisible);
  const tooltip = refs.map(formatOne).join(sep);
  return { label: visible, overflow, tooltip };
}

export function WavesView({ store }: WavesViewProps) {
  const { t, runStatusLabel, discoveryModeLabel } = useI18n();
  const run = store.activeRun;

  const [notesByApproval, setNotesByApproval] = useState<Record<string, string>>({});
  const [resolvingId, setResolvingId] = useState<string | null>(null);
  const [recovering, setRecovering] = useState(false);
  const [retryingConflictId, setRetryingConflictId] = useState<string | null>(null);
  const [layoutMode, setLayoutMode] = useState<WavesLayoutMode>("stack");
  const [stackDirection, setStackDirection] = useState<ExecutionStackDirection>("pop_order");
  const [poppedCollapsedOverrides, setPoppedCollapsedOverrides] = useState<
    Record<string, boolean>
  >({});

  const taskMap = useMemo(
    () => new Map(store.tasks.map((item) => [item.id, item])),
    [store.tasks]
  );
  const docMap = useMemo(
    () => new Map(store.docs.map((item) => [item.id, item])),
    [store.docs]
  );
  const runStepsForRun = useMemo(
    () => (run ? store.runSteps.filter((s) => s.run_id === run.id) : []),
    [run, store.runSteps]
  );
  const stepByTask = useMemo(
    () => new Map(runStepsForRun.map((s) => [s.task_id, s])),
    [runStepsForRun]
  );
  const agentMap = useMemo(
    () => new Map(store.agents.map((a) => [a.id, a])),
    [store.agents]
  );

  const activeWorkspace = run
    ? store.workspaces.find((w) => w.id === run.workspace_id) ?? store.activeWorkspace
    : store.activeWorkspace;

  const stackModel = useMemo(() => {
    if (!run) return null;
    return buildExecutionStack({
      plan: run.compiled_plan,
      tasks: store.tasks,
      edges: store.edges,
      steps: runStepsForRun,
      runId: run.id,
      currentWave: run.current_wave,
      runStatus: run.status,
      approvals: store.approvals,
      direction: stackDirection,
    });
  }, [run, store.tasks, store.edges, runStepsForRun, store.approvals, stackDirection]);

  const canonicalFrames = useMemo(
    () => (stackModel ? orderStackFrames(stackModel.frames, "pop_order") : []),
    [stackModel]
  );

  const orderedFrames = stackModel?.frames ?? [];

  if (!run) {
    return (
      <div className="flex h-full flex-col items-center justify-center gap-3 p-8 text-center">
        <div className="flex h-11 w-11 items-center justify-center rounded-2xl bg-zinc-100 text-zinc-400 dark:bg-zinc-900">
          <Workflow className="h-5 w-5" />
        </div>
        {activeWorkspace && (
          <div className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-200/80 bg-white px-2.5 py-1 text-[11px] text-zinc-600 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-300">
            <FolderGit2 className="h-3.5 w-3.5 text-indigo-500" />
            <span className="font-medium">{activeWorkspace.name}</span>
          </div>
        )}
        <h2 className="text-sm font-semibold text-zinc-900 dark:text-zinc-100">
          {t("暂无活跃运行", "No Active Run")}
        </h2>
        <p className="max-w-sm text-xs leading-relaxed text-zinc-500 dark:text-zinc-400">
          {t(
            "前往任务板点击「运行任务」，即可在此查看执行进度并对完成的子任务进行人工验收。",
            "Click \"Run\" on the Board to track execution progress here and confirm completed subtasks."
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
  const displayStepNumber = Math.min(run.current_wave + 1, totalWaves);
  const runConflicts = store.worktreeConflicts.filter((c) => c.run_id === run.id);
  const contextPlanByTask = new Map(
    (run.compiled_plan.context_plan ?? []).map((entry) => [entry.task_id, entry])
  );

  const effectiveStatusForTask = (taskId: string): TaskStatus =>
    stepByTask.get(taskId)?.status ?? taskMap.get(taskId)?.status ?? "backlog";

  // Global step progress statistics across all compiled lanes in this run
  const globalStats = (() => {
    let total = 0;
    let done = 0;
    let running = 0;
    let inReview = 0;
    let failed = 0;
    for (const wave of run.compiled_plan.waves) {
      for (const lane of wave.lanes) {
        total += 1;
        const st = effectiveStatusForTask(lane.task_id);
        if (st === "done") done += 1;
        else if (st === "running" || st === "claimed") running += 1;
        else if (st === "in_review") inReview += 1;
        else if (st === "failed") failed += 1;
      }
    }
    return { total, done, running, inReview, failed };
  })();

  const contextSummaryCounts = (() => {
    const docIds = new Set<string>();
    let handoffLinks = 0;
    for (const entry of run.compiled_plan.context_plan ?? []) {
      for (const did of entry.pinned_doc_ids ?? []) docIds.add(did);
      for (const did of entry.doc_ids ?? []) docIds.add(did);
      handoffLinks += entry.upstream_handoff_task_ids?.length ?? 0;
    }
    return {
      uniqueDocs: docIds.size,
      handoffLinks,
      channelsCount: run.compiled_plan.channels?.length ?? 0,
      visibilityCount: run.compiled_plan.visibility_matrix?.length ?? 0,
    };
  })();

  const poppedFrames = canonicalFrames.filter((f) => f.runtimeState === "popped");
  const isDefaultPoppedCollapsed =
    run.status === "running" ||
    run.status === "waiting_approval" ||
    run.status === "paused";

  const isPoppedFrameCollapsed = (frame: ExecutionStackFrame): boolean => {
    if (frame.runtimeState !== "popped") return false;
    const key = `${run.id}:${frame.waveIndex}`;
    if (key in poppedCollapsedOverrides) {
      return poppedCollapsedOverrides[key];
    }
    return isDefaultPoppedCollapsed;
  };

  const allPoppedCollapsed =
    poppedFrames.length > 0 && poppedFrames.every((f) => isPoppedFrameCollapsed(f));

  const toggleAllPopped = () => {
    const nextCollapsed = !allPoppedCollapsed;
    setPoppedCollapsedOverrides((prev) => {
      const next = { ...prev };
      for (const f of poppedFrames) {
        next[`${run.id}:${f.waveIndex}`] = nextCollapsed;
      }
      return next;
    });
  };

  const togglePoppedFrame = (frame: ExecutionStackFrame) => {
    if (frame.runtimeState !== "popped") return;
    const key = `${run.id}:${frame.waveIndex}`;
    const currentlyCollapsed = isPoppedFrameCollapsed(frame);
    setPoppedCollapsedOverrides((prev) => ({
      ...prev,
      [key]: !currentlyCollapsed,
    }));
  };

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

  const roleLabel = (role: StackFrameRole): string => {
    switch (role) {
      case "single":
        return t("单层执行", "Single Frame");
      case "leaf_entry":
        return t("栈顶 · 叶子入口", "Stack Top · Leaf Entry");
      case "serial_deferred":
        return t("串行延后", "Serial Deferred");
      case "root_rollup":
        return t("栈底 · 最终汇总", "Stack Base · Final Roll-up");
      case "intermediate_rollup":
      default:
        return t("中层推进", "Mid Roll-up");
    }
  };

  const listSep = t("、", ", ");

  const formatFrameBarrier = (frame: ExecutionStackFrame): string | null => {
    if (frame.barrierReason) {
      return formatReadableTaskText(frame.barrierReason, taskMap);
    }
    return frame.formattedBarrierReason;
  };

  const renderLaneCard = (laneInfo: ExecutionStackLane) => {
    const {
      lane,
      task,
      step,
      title,
      effectiveStatus,
      isLeaf,
      requiresHumanConfirmation,
      dependsOn,
      unlocks,
    } = laneInfo;
    const agentId = step?.agent_id ?? lane.assigned_agent_id ?? undefined;
    const agent = agentId ? agentMap.get(agentId) : undefined;
    const runActivity = store.runTaskActivityByKey[`${run.id}:${lane.task_id}`];
    const taskActivity = store.taskActivityById[lane.task_id];
    const activity =
      runActivity ??
      (taskActivity && (!taskActivity.runId || taskActivity.runId === run.id)
        ? taskActivity
        : undefined);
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
    const ctxEntry = contextPlanByTask.get(lane.task_id);
    const upstreamIds = ctxEntry?.upstream_handoff_task_ids ?? [];
    const upstreamTitles = upstreamIds.map((uid) => taskTitleOf(uid, taskMap));
    const laneDocCount = new Set([
      ...(ctxEntry?.pinned_doc_ids ?? []),
      ...(ctxEntry?.doc_ids ?? []),
    ]).size;
    const isSharedLockEmptyScope =
      lane.isolation_mode === "shared_lock" && lane.write_scope.length === 0;
    const pendingApproval = store.approvals.find(
      (a) =>
        a.status === "pending" &&
        a.kind === "task_completion" &&
        a.task_id === lane.task_id &&
        (!a.run_id || a.run_id === run.id)
    );
    const depPreview = dependsOn.length > 0 ? formatTaskRefPreview(dependsOn, listSep) : null;
    const unlockPreview = unlocks.length > 0 ? formatTaskRefPreview(unlocks, listSep) : null;
    const childTasks = store.tasks.filter(
      (item) => item.parent_task_id === lane.task_id && item.status !== "cancelled"
    );
    const isParentRollup =
      (!isLeaf && childTasks.length > 0) ||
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
        (isParentRollup && (effectiveStatus === "running" || effectiveStatus === "claimed"))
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
      if (isParentRollup && effectiveStatus === "done") {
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

    return (
      <div
        key={lane.task_id}
        className="flex flex-col justify-between rounded-xl border border-zinc-200/80 bg-white p-3 shadow-2xs dark:border-zinc-800 dark:bg-zinc-900"
      >
        <div>
          <div className="mb-2 flex items-start justify-between gap-2">
            <span
              title={`${title} (${lane.task_id})`}
              className="text-[13px] font-medium leading-snug text-zinc-900 dark:text-zinc-100"
            >
              {title}
            </span>
            <TaskStatusPill status={effectiveStatus} />
          </div>

          <div className="flex flex-wrap items-center gap-1.5">
            <span
              className={`inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[10px] font-medium ${
                isLeaf
                  ? "bg-teal-500/10 text-teal-700 dark:text-teal-300"
                  : "bg-violet-500/10 text-violet-700 dark:text-violet-300"
              }`}
            >
              <Layers className="h-2.5 w-2.5" />
              {isLeaf ? t("叶子", "Leaf") : t("汇总", "Rollup")}
            </span>
            {wavePhaseKind && (
              <TaskPhasePill
                kind={wavePhaseKind}
                progress={waveMergeProgress}
                compact
              />
            )}
            <AuthorBadge authorType={lane.created_by_type ?? task?.created_by_type} />
            {requiresHumanConfirmation && <HumanConfirmBadge />}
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
              <div className="mt-2">
                <TaskConversationBadge
                  activity={activity as LiveActivityView}
                  taskStatus={effectiveStatus}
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
              </div>
            )}

          {(modelInfo.primaryModel || modelInfo.fallbackUsed || modelInfo.fallbackReason) && (
            <div className="mt-2">
              <ModelTelemetryBadges info={modelInfo} showReason />
            </div>
          )}

          {(step?.worktree_path || lane.worktree_branch) && (
            <div className="mt-2 flex items-center gap-1 truncate font-mono text-[10px] text-teal-600 dark:text-teal-400">
              <GitFork className="h-3 w-3 shrink-0" />
              <span className="truncate">{step?.worktree_path ?? lane.worktree_branch}</span>
            </div>
          )}

          {/* Declared Write Scope Hint */}
          {isSharedLockEmptyScope ? (
            <div
              title={t(
                "shared_lock 未声明 write_scope，按 **/* 全仓加锁",
                "shared_lock with empty write_scope; conservatively locks **/*"
              )}
              className="mt-1.5 inline-flex items-center gap-1 rounded-md bg-amber-500/12 px-1.5 py-0.5 text-[10px] font-medium text-amber-800 dark:text-amber-300"
            >
              <AlertTriangle className="h-2.5 w-2.5 shrink-0" />
              {t("空写入范围 (**/* 锁)", "Empty scope (**/* lock)")}
            </div>
          ) : (
            lane.write_scope.length > 0 && (
              <div
                title={lane.write_scope.join(", ")}
                className="mt-1.5 flex flex-wrap items-center gap-1"
              >
                {lane.write_scope.slice(0, 2).map((scope) => (
                  <span
                    key={scope}
                    className="max-w-[200px] truncate rounded bg-zinc-100 px-1.5 py-0.5 font-mono text-[10px] text-zinc-500 dark:bg-zinc-800/80 dark:text-zinc-400"
                  >
                    {scope}
                  </span>
                ))}
                {lane.write_scope.length > 2 && (
                  <span className="rounded bg-zinc-100 px-1 py-0.5 font-mono text-[9px] text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400">
                    +{lane.write_scope.length - 2}
                  </span>
                )}
              </div>
            )
          )}

          {/* Upstream Handoffs & Context Docs Hint */}
          {(upstreamTitles.length > 0 || laneDocCount > 0) && (
            <div className="mt-1.5 flex flex-wrap items-center gap-2 text-[10px] text-zinc-500 dark:text-zinc-400">
              {upstreamTitles.length > 0 && (
                <span
                  title={upstreamTitles.join(", ")}
                  className="inline-flex max-w-full items-center gap-1 truncate"
                >
                  <ArrowUpRight className="h-2.5 w-2.5 shrink-0 text-indigo-400" />
                  <span className="truncate">
                    {t("上游交接：", "Upstream: ")}
                    {upstreamTitles.slice(0, 2).join(", ")}
                    {upstreamTitles.length > 2 ? ` +${upstreamTitles.length - 2}` : ""}
                  </span>
                </span>
              )}
              {laneDocCount > 0 && (
                <span className="inline-flex shrink-0 items-center gap-0.5 text-zinc-400">
                  <FileText className="h-2.5 w-2.5" />
                  {t(`${laneDocCount} 文档`, `${laneDocCount} docs`)}
                </span>
              )}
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
          {effectiveStatus === "in_review" && pendingApproval && (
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
                          notesByApproval[pendingApproval.id]?.trim() || "Needs rework",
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

        {(depPreview || unlockPreview) && (
          <div className="mt-2.5 space-y-1 border-t border-zinc-100 pt-2 dark:border-zinc-800/80">
            {depPreview && (
              <div
                title={`${t("前置依赖", "Depends on")}: ${depPreview.tooltip}`}
                className="flex items-center gap-1 truncate text-[10px] text-zinc-500 dark:text-zinc-400"
              >
                <CornerDownRight className="h-2.5 w-2.5 shrink-0 text-zinc-400" />
                <span className="shrink-0 font-medium">{t("前置依赖:", "Depends on:")}</span>
                <span className="truncate text-zinc-700 dark:text-zinc-300">
                  {depPreview.label}
                  {depPreview.overflow > 0 ? ` +${depPreview.overflow}` : ""}
                </span>
              </div>
            )}
            {unlockPreview && (
              <div
                title={`${t("完成后解锁", "Unlocks")}: ${unlockPreview.tooltip}`}
                className="flex items-center gap-1 truncate text-[10px] text-indigo-600/90 dark:text-indigo-300/90"
              >
                <ArrowUpRight className="h-2.5 w-2.5 shrink-0" />
                <span className="shrink-0 font-medium">{t("完成后解锁:", "Unlocks:")}</span>
                <span className="truncate">
                  {unlockPreview.label}
                  {unlockPreview.overflow > 0 ? ` +${unlockPreview.overflow}` : ""}
                </span>
              </div>
            )}
          </div>
        )}
      </div>
    );
  };

  return (
    <div className="flex h-full flex-col overflow-hidden">
      {/* Run Control Header with Workspace Identity, Readable Run Selector, Stack Controls & Global Progress */}
      <div className="border-b border-zinc-200/80 bg-white/75 px-5 py-2.5 backdrop-blur-xs dark:border-zinc-800/80 dark:bg-zinc-950/75">
        <div className="flex flex-wrap items-center justify-between gap-2.5">
          <div className="flex min-w-0 flex-wrap items-center gap-2">
            {activeWorkspace && (
              <div
                title={
                  activeWorkspace.root_path
                    ? `${activeWorkspace.name} · ${activeWorkspace.root_path}`
                    : activeWorkspace.name
                }
                className="inline-flex max-w-[260px] items-center gap-1.5 rounded-lg border border-zinc-200/80 bg-zinc-50 px-2 py-1 text-[11px] dark:border-zinc-800 dark:bg-zinc-900"
              >
                <FolderGit2 className="h-3.5 w-3.5 shrink-0 text-indigo-500" />
                <span className="truncate font-medium text-zinc-800 dark:text-zinc-200">
                  {activeWorkspace.name}
                </span>
                <IsolationBadge mode={activeWorkspace.default_isolation} />
              </div>
            )}

            <select
              aria-label={t("选择运行", "Select Run")}
              value={run.id}
              onChange={(e) => void store.selectRun(e.target.value)}
              className="max-w-sm rounded-lg border border-zinc-200 bg-white px-2.5 py-1 text-xs font-medium text-zinc-800 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200"
            >
              {store.runs.map((r) => (
                <option key={r.id} value={r.id}>
                  {formatRunSelectorOption(r, taskMap, runStatusLabel(r.status))}
                </option>
              ))}
            </select>

            <RunStatusPill status={run.status} />

            <span
              title={`Plan hash: ${run.plan_hash}`}
              className="font-mono text-[11px] text-zinc-500 dark:text-zinc-400"
            >
              {layoutMode === "stack"
                ? t(
                    `第 ${displayStepNumber} / ${totalWaves} 栈帧`,
                    `Frame ${displayStepNumber} / ${totalWaves}`
                  )
                : t(
                    `第 ${displayStepNumber} / ${totalWaves} 波次`,
                    `Wave ${displayStepNumber} / ${totalWaves}`
                  )}
            </span>

            {layoutMode === "stack" && poppedFrames.length > 0 && (
              <span className="rounded-full bg-emerald-500/10 px-2 py-0.5 font-mono text-[10px] font-medium text-emerald-700 dark:text-emerald-300">
                {t(
                  `${poppedFrames.length}/${totalWaves} 已出栈`,
                  `${poppedFrames.length}/${totalWaves} popped`
                )}
              </span>
            )}
          </div>

          <div className="flex flex-wrap items-center gap-2">
            {/* Stack View Controls */}
            <div className="flex flex-wrap items-center gap-1.5">
              {layoutMode === "stack" && poppedFrames.length > 0 && (
                <button
                  type="button"
                  onClick={toggleAllPopped}
                  className="inline-flex items-center gap-1 rounded-lg border border-zinc-200 bg-white px-2 py-1 text-[11px] font-medium text-zinc-600 transition hover:bg-zinc-50 hover:text-zinc-900 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-300 dark:hover:bg-zinc-800"
                >
                  {allPoppedCollapsed ? (
                    <>
                      <ChevronsUpDown className="h-3 w-3" />
                      {t("展开全部", "Expand All")}
                    </>
                  ) : (
                    <>
                      <ChevronsDownUp className="h-3 w-3" />
                      {t("折叠已出栈", "Collapse Popped")}
                    </>
                  )}
                </button>
              )}

              {layoutMode === "stack" && totalWaves > 1 && (
                <div
                  role="group"
                  aria-label={t("堆栈方向", "Stack direction")}
                  className="inline-flex items-center rounded-lg border border-zinc-200/90 bg-zinc-100/70 p-0.5 text-[11px] dark:border-zinc-800 dark:bg-zinc-900"
                >
                  <button
                    type="button"
                    onClick={() => setStackDirection("pop_order")}
                    className={`rounded-md px-2 py-0.5 font-medium transition ${
                      stackDirection === "pop_order"
                        ? "bg-white text-indigo-600 shadow-2xs dark:bg-zinc-800 dark:text-indigo-300"
                        : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
                    }`}
                  >
                    {t("出栈顺序 ↓", "Pop Order ↓")}
                  </button>
                  <button
                    type="button"
                    onClick={() => setStackDirection("bottom_up")}
                    className={`rounded-md px-2 py-0.5 font-medium transition ${
                      stackDirection === "bottom_up"
                        ? "bg-white text-indigo-600 shadow-2xs dark:bg-zinc-800 dark:text-indigo-300"
                        : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
                    }`}
                  >
                    {t("自底向上 ↑", "Bottom-Up ↑")}
                  </button>
                </div>
              )}

              <div
                role="group"
                aria-label={t("视图布局", "Layout view")}
                className="inline-flex items-center rounded-lg border border-zinc-200/90 bg-zinc-100/70 p-0.5 text-[11px] dark:border-zinc-800 dark:bg-zinc-900"
              >
                <button
                  type="button"
                  onClick={() => setLayoutMode("stack")}
                  className={`inline-flex items-center gap-1 rounded-md px-2 py-0.5 font-medium transition ${
                    layoutMode === "stack"
                      ? "bg-white text-zinc-900 shadow-2xs dark:bg-zinc-800 dark:text-zinc-100"
                      : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
                  }`}
                >
                  <Layers className="h-3 w-3" />
                  {t("堆栈", "Stack")}
                </button>
                <button
                  type="button"
                  onClick={() => setLayoutMode("swimlanes")}
                  className={`inline-flex items-center gap-1 rounded-md px-2 py-0.5 font-medium transition ${
                    layoutMode === "swimlanes"
                      ? "bg-white text-zinc-900 shadow-2xs dark:bg-zinc-800 dark:text-zinc-100"
                      : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
                  }`}
                >
                  <Columns3 className="h-3 w-3" />
                  {t("泳道", "Swimlanes")}
                </button>
              </div>
            </div>

            {/* Run Lifecycle Controls */}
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
        </div>

        {/* Global Step Progress Strip */}
        <div className="mt-2 flex flex-wrap items-center gap-1.5 text-[11px]">
          <span className="inline-flex items-center gap-1 rounded-md bg-emerald-500/10 px-2 py-0.5 font-medium text-emerald-700 dark:text-emerald-300">
            {t(
              `完成 ${globalStats.done}/${globalStats.total}`,
              `Done ${globalStats.done}/${globalStats.total}`
            )}
          </span>
          <span
            className={`inline-flex items-center gap-1 rounded-md px-2 py-0.5 font-medium ${
              globalStats.running > 0
                ? "bg-amber-500/12 text-amber-800 dark:text-amber-300"
                : "bg-zinc-100 text-zinc-500 dark:bg-zinc-800/80 dark:text-zinc-400"
            }`}
          >
            {t(`执行中 ${globalStats.running}`, `Running ${globalStats.running}`)}
          </span>
          <span
            className={`inline-flex items-center gap-1 rounded-md px-2 py-0.5 font-medium ${
              globalStats.inReview > 0
                ? "bg-violet-500/12 text-violet-700 dark:text-violet-300"
                : "bg-zinc-100 text-zinc-500 dark:bg-zinc-800/80 dark:text-zinc-400"
            }`}
          >
            {t(`待验收 ${globalStats.inReview}`, `In Review ${globalStats.inReview}`)}
          </span>
          <span
            className={`inline-flex items-center gap-1 rounded-md px-2 py-0.5 font-medium ${
              globalStats.failed > 0
                ? "bg-rose-500/15 text-rose-700 dark:text-rose-300"
                : "bg-zinc-100 text-zinc-500 dark:bg-zinc-800/80 dark:text-zinc-400"
            }`}
          >
            {t(`失败 ${globalStats.failed}`, `Failed ${globalStats.failed}`)}
          </span>
          {activeWorkspace?.root_path && (
            <span
              title={activeWorkspace.root_path}
              className="ml-auto hidden max-w-xs truncate font-mono text-[10px] text-zinc-400 lg:inline"
            >
              {activeWorkspace.root_path}
            </span>
          )}
        </div>
      </div>

      {/* Collapsible Context & Channels Plan Summary */}
      {(run.compiled_plan.context_plan.length > 0 ||
        run.compiled_plan.channels.length > 0 ||
        run.compiled_plan.visibility_matrix.length > 0) && (
        <details className="group border-b border-zinc-200/80 bg-zinc-50/70 dark:border-zinc-800/80 dark:bg-zinc-900/40">
          <summary className="flex cursor-pointer list-none items-center justify-between gap-2 px-5 py-2 text-[11px] font-medium text-zinc-600 transition hover:text-zinc-900 dark:text-zinc-400 dark:hover:text-zinc-200">
            <span className="inline-flex flex-wrap items-center gap-2">
              <span className="inline-flex items-center gap-1.5 text-zinc-700 dark:text-zinc-200">
                <FileText className="h-3.5 w-3.5 text-indigo-500" />
                {t("当前运行上下文与频道计划", "Active Run Context & Channels Plan")}
              </span>
              <span className="rounded bg-zinc-200/70 px-1.5 py-0.5 text-[10px] text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300">
                {t(`${contextSummaryCounts.uniqueDocs} 文档`, `${contextSummaryCounts.uniqueDocs} docs`)}
              </span>
              <span className="rounded bg-zinc-200/70 px-1.5 py-0.5 text-[10px] text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300">
                {t(
                  `${contextSummaryCounts.handoffLinks} 上游交接`,
                  `${contextSummaryCounts.handoffLinks} handoffs`
                )}
              </span>
              <span className="rounded bg-zinc-200/70 px-1.5 py-0.5 text-[10px] text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300">
                {t(
                  `${contextSummaryCounts.channelsCount} 频道`,
                  `${contextSummaryCounts.channelsCount} channels`
                )}
              </span>
            </span>
            <ChevronDown className="h-3.5 w-3.5 shrink-0 text-zinc-400 transition group-open:rotate-180" />
          </summary>

          <div className="grid max-h-64 gap-3 overflow-y-auto border-t border-zinc-200/80 bg-white/80 px-5 py-3 text-xs dark:border-zinc-800/80 dark:bg-zinc-950/60 lg:grid-cols-2">
            {/* Context Plan Column */}
            <div className="space-y-1.5">
              <div className="text-[11px] font-semibold text-zinc-700 dark:text-zinc-300">
                {t(
                  `上下文注入计划 (${run.compiled_plan.context_plan.length})`,
                  `Context Injection Plan (${run.compiled_plan.context_plan.length})`
                )}
              </div>
              {run.compiled_plan.context_plan.length === 0 ? (
                <p className="text-[11px] text-zinc-400">
                  {t("暂无上下文注入条目", "No context plan entries")}
                </p>
              ) : (
                <div className="space-y-1.5">
                  {run.compiled_plan.context_plan.map((entry) => {
                    const pinnedTitles = (entry.pinned_doc_ids ?? []).map(
                      (did) => docMap.get(did)?.title ?? docMap.get(did)?.slug ?? did
                    );
                    const scopedTitles = (entry.doc_ids ?? []).map(
                      (did) => docMap.get(did)?.title ?? docMap.get(did)?.slug ?? did
                    );
                    const handoffTitles = (entry.upstream_handoff_task_ids ?? []).map((uid) =>
                      taskTitleOf(uid, taskMap)
                    );
                    return (
                      <div
                        key={entry.task_id}
                        className="rounded-lg border border-zinc-200/80 bg-zinc-50/70 p-2 dark:border-zinc-800 dark:bg-zinc-900/60"
                      >
                        <div className="font-medium text-zinc-900 dark:text-zinc-100">
                          {taskTitleOf(entry.task_id, taskMap)}
                        </div>
                        <div className="mt-1 flex flex-wrap gap-1 text-[10px]">
                          {pinnedTitles.map((label, i) => (
                            <span
                              key={`pin-${entry.task_id}-${i}`}
                              className="rounded bg-amber-500/10 px-1.5 py-0.5 text-amber-800 dark:text-amber-300"
                            >
                              {t("置顶", "Pin")}: {label}
                            </span>
                          ))}
                          {scopedTitles.map((label, i) => (
                            <span
                              key={`doc-${entry.task_id}-${i}`}
                              className="rounded bg-zinc-200/70 px-1.5 py-0.5 text-zinc-700 dark:bg-zinc-800 dark:text-zinc-300"
                            >
                              {label}
                            </span>
                          ))}
                          {handoffTitles.map((label, i) => (
                            <span
                              key={`up-${entry.task_id}-${i}`}
                              className="inline-flex items-center gap-0.5 rounded bg-indigo-500/10 px-1.5 py-0.5 text-indigo-700 dark:text-indigo-300"
                            >
                              <ArrowUpRight className="h-2.5 w-2.5" />
                              {label}
                            </span>
                          ))}
                          {pinnedTitles.length === 0 &&
                            scopedTitles.length === 0 &&
                            handoffTitles.length === 0 && (
                              <span className="text-zinc-400">
                                {t("仅基础任务说明", "Task description only")}
                              </span>
                            )}
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}
            </div>

            {/* Channels & Visibility Column */}
            <div className="space-y-1.5">
              <div className="text-[11px] font-semibold text-zinc-700 dark:text-zinc-300">
                {t(
                  `频道预算与可见性 (${run.compiled_plan.channels.length} 频道 · ${run.compiled_plan.visibility_matrix.length} 节点)`,
                  `Channels & Visibility (${run.compiled_plan.channels.length} channels · ${run.compiled_plan.visibility_matrix.length} nodes)`
                )}
              </div>
              {run.compiled_plan.channels.length > 0 && (
                <div className="space-y-1.5">
                  {run.compiled_plan.channels.map((ch) => (
                    <div
                      key={ch.name}
                      className="rounded-lg border border-zinc-200/80 bg-zinc-50/70 p-2 dark:border-zinc-800 dark:bg-zinc-900/60"
                    >
                      <div className="flex items-center justify-between gap-2">
                        <span
                          title={ch.name}
                          className="truncate font-medium text-zinc-900 dark:text-zinc-100"
                        >
                          {formatReadableChannelName(ch.name, taskMap, t)}
                        </span>
                        <span className="shrink-0 rounded-full bg-indigo-500/10 px-1.5 py-0.5 font-mono text-[10px] text-indigo-700 dark:text-indigo-300">
                          {t(`预算 ${ch.message_budget}`, `Budget ${ch.message_budget}`)}
                        </span>
                      </div>
                      <p className="mt-0.5 text-[10px] text-zinc-500 dark:text-zinc-400">
                        {formatReadableTaskText(ch.topic, taskMap)}
                      </p>
                      {ch.participant_task_ids.length > 0 && (
                        <div className="mt-1 flex flex-wrap gap-1 text-[10px] text-zinc-600 dark:text-zinc-300">
                          {ch.participant_task_ids.map((pid) => (
                            <span
                              key={`${ch.name}-${pid}`}
                              className="rounded bg-white px-1.5 py-0.5 shadow-2xs dark:bg-zinc-950"
                            >
                              {taskTitleOf(pid, taskMap)}
                            </span>
                          ))}
                        </div>
                      )}
                    </div>
                  ))}
                </div>
              )}

              {run.compiled_plan.visibility_matrix.length > 0 && (
                <div className="flex flex-wrap gap-1.5 pt-1">
                  {run.compiled_plan.visibility_matrix.map((vis) => (
                    <span
                      key={vis.task_id}
                      title={
                        vis.visible_peer_task_ids.length > 0
                          ? `${t("可见同伴", "Peers")}: ${vis.visible_peer_task_ids
                              .map((pid) => taskTitleOf(pid, taskMap))
                              .join(", ")}`
                          : t("无可见同伴", "No visible peers")
                      }
                      className="inline-flex items-center gap-1 rounded-md border border-zinc-200/80 bg-white px-1.5 py-0.5 text-[10px] text-zinc-600 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-300"
                    >
                      <span className="font-medium text-zinc-800 dark:text-zinc-100">
                        {taskTitleOf(vis.task_id, taskMap)}
                      </span>
                      <span className="text-zinc-400">·</span>
                      <span>{discoveryModeLabel(vis.discovery_mode)}</span>
                      <span className="text-zinc-400">
                        ({vis.visible_peer_task_ids.length})
                      </span>
                    </span>
                  ))}
                </div>
              )}
            </div>
          </div>
        </details>
      )}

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
              const incomingTitle = taskTitleOf(c.incoming_task_id, taskMap);
              const cpTitle = c.counterparty_task_id
                ? taskTitleOf(c.counterparty_task_id, taskMap)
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
                    <span
                      className={`rounded-full px-2 py-0.5 text-[10px] font-medium ${statusBadge.cls}`}
                    >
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
                        <RotateCcw
                          className={`h-3 w-3 ${retryingConflictId === c.id ? "animate-spin" : ""}`}
                        />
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

      {/* Main Content Area: Live Execution Stack (default) or Classic Swimlanes */}
      {layoutMode === "stack" ? (
        <div className="flex-1 overflow-y-auto bg-zinc-50 p-5 dark:bg-zinc-950">
          {orderedFrames.length === 0 ? (
            <div className="mx-auto max-w-2xl rounded-2xl border border-dashed border-zinc-200 py-12 text-center text-xs text-zinc-500 dark:border-zinc-800 dark:text-zinc-400">
              {t("当前运行暂无可执行栈帧。", "No execution frames in this run.")}
            </div>
          ) : (
            <div className="mx-auto max-w-6xl space-y-0">
              {orderedFrames.map((frame, visualIdx) => {
                const nextFrame =
                  visualIdx < orderedFrames.length - 1 ? orderedFrames[visualIdx + 1] : null;
                const barrierBetween = nextFrame
                  ? stackDirection === "pop_order"
                    ? nextFrame.isSerialBarrier
                      ? nextFrame
                      : null
                    : frame.isSerialBarrier
                    ? frame
                    : null
                  : null;
                const barrierReasonText = barrierBetween
                  ? formatFrameBarrier(barrierBetween)
                  : null;

                const collapsed = isPoppedFrameCollapsed(frame);
                const isPausedCurrent =
                  frame.runtimeState === "active" && run.status === "paused";
                const gridCls =
                  frame.lanes.length <= 1
                    ? "grid-cols-1"
                    : frame.lanes.length === 2
                    ? "grid-cols-1 md:grid-cols-2"
                    : "grid-cols-1 md:grid-cols-2 xl:grid-cols-3";

                const frameContainerCls =
                  frame.runtimeState === "waiting_approval"
                    ? "border-amber-500/65 bg-white shadow-sm ring-1 ring-amber-500/20 dark:border-amber-500/50 dark:bg-zinc-900"
                    : frame.runtimeState === "active"
                    ? "border-indigo-500/60 bg-white shadow-sm ring-1 ring-indigo-500/20 dark:border-indigo-500/50 dark:bg-zinc-900"
                    : frame.runtimeState === "failed"
                    ? "border-rose-500/60 bg-rose-50/40 shadow-sm ring-1 ring-rose-500/15 dark:border-rose-500/45 dark:bg-rose-950/15"
                    : frame.runtimeState === "popped"
                    ? "border-emerald-500/35 bg-emerald-50/40 dark:border-emerald-500/30 dark:bg-emerald-950/15"
                    : "border-zinc-200/80 bg-zinc-100/60 opacity-85 dark:border-zinc-800/80 dark:bg-zinc-900/40";

                const spineNodeCls =
                  frame.runtimeState === "waiting_approval"
                    ? "border-amber-500 bg-amber-500 text-white shadow-xs ring-4 ring-amber-500/15"
                    : frame.runtimeState === "active"
                    ? "border-indigo-500 bg-indigo-600 text-white shadow-xs ring-4 ring-indigo-500/15"
                    : frame.runtimeState === "failed"
                    ? "border-rose-500 bg-rose-600 text-white shadow-xs ring-4 ring-rose-500/15"
                    : frame.runtimeState === "popped"
                    ? "border-emerald-500/60 bg-emerald-500/15 text-emerald-700 dark:border-emerald-400/50 dark:bg-emerald-500/20 dark:text-emerald-300"
                    : "border-zinc-300 bg-white text-zinc-500 dark:border-zinc-700 dark:bg-zinc-900 dark:text-zinc-400";

                const railCls =
                  frame.runtimeState === "popped"
                    ? "bg-emerald-500/35 dark:bg-emerald-500/30"
                    : frame.runtimeState === "active"
                    ? "bg-indigo-400/50 dark:bg-indigo-500/40"
                    : frame.runtimeState === "waiting_approval"
                    ? "bg-amber-400/60 dark:bg-amber-500/45"
                    : frame.runtimeState === "failed"
                    ? "bg-rose-400/55 dark:bg-rose-500/45"
                    : "bg-zinc-200 dark:bg-zinc-800";

                return (
                  <div key={frame.waveIndex}>
                    <div className="flex items-stretch gap-3">
                      {/* Left Vertical Stack Step Spine */}
                      <div className="flex w-10 shrink-0 flex-col items-center">
                        <div
                          className={`w-0.5 flex-none ${
                            visualIdx === 0 ? "h-3.5 bg-transparent" : `h-3.5 ${railCls}`
                          }`}
                        />
                        <div
                          title={t(
                            `第 ${frame.stepNumber} / ${frame.totalSteps} 步`,
                            `Step ${frame.stepNumber} / ${frame.totalSteps}`
                          )}
                          className={`relative flex h-8 w-8 shrink-0 items-center justify-center rounded-full border font-mono text-[11px] font-semibold transition ${spineNodeCls}`}
                        >
                          {frame.runtimeState === "popped" ? (
                            <CheckCircle2 className="h-4 w-4" />
                          ) : frame.runtimeState === "failed" ? (
                            <AlertOctagon className="h-4 w-4" />
                          ) : (
                            `#${frame.stepNumber}`
                          )}
                        </div>
                        <div
                          className={`w-0.5 flex-1 ${
                            nextFrame ? railCls : "bg-transparent"
                          }`}
                        />
                      </div>

                      {/* Stack Frame Container */}
                      <div
                        className={`min-w-0 flex-1 rounded-2xl border transition ${
                          collapsed ? "px-3.5 py-2.5" : "p-4"
                        } ${frameContainerCls}`}
                      >
                        {/* Frame Header */}
                        <div className="flex flex-wrap items-center justify-between gap-2">
                          <div className="flex flex-wrap items-center gap-2">
                            {frame.runtimeState === "popped" ? (
                              <button
                                type="button"
                                onClick={() => togglePoppedFrame(frame)}
                                className="inline-flex items-center gap-1 text-left text-xs font-semibold text-zinc-900 transition hover:text-emerald-700 dark:text-zinc-100 dark:hover:text-emerald-300"
                              >
                                {collapsed ? (
                                  <ChevronRight className="h-3.5 w-3.5 text-emerald-600 dark:text-emerald-400" />
                                ) : (
                                  <ChevronDown className="h-3.5 w-3.5 text-emerald-600 dark:text-emerald-400" />
                                )}
                                <span>
                                  {t(
                                    `#${frame.stepNumber} · 波次 ${frame.stepNumber}`,
                                    `#${frame.stepNumber} · Wave ${frame.stepNumber}`
                                  )}
                                </span>
                              </button>
                            ) : (
                              <span className="text-xs font-semibold text-zinc-900 dark:text-zinc-100">
                                {t(
                                  `#${frame.stepNumber} · 波次 ${frame.stepNumber}`,
                                  `#${frame.stepNumber} · Wave ${frame.stepNumber}`
                                )}
                              </span>
                            )}

                            {/* Runtime State Pill */}
                            {frame.runtimeState === "popped" && (
                              <span className="inline-flex items-center gap-1 rounded-full bg-emerald-500/15 px-2 py-0.5 text-[10px] font-medium text-emerald-700 dark:text-emerald-300">
                                <Check className="h-2.5 w-2.5" />
                                {t("已出栈 · 已完成", "Popped · Done")}
                                <span className="font-mono">
                                  {frame.doneCount}/{frame.parallelCount}
                                </span>
                              </span>
                            )}

                            {frame.runtimeState === "active" && (
                              <span
                                className={`inline-flex items-center gap-1.5 rounded-full px-2.5 py-0.5 text-[10px] font-semibold ${
                                  isPausedCurrent
                                    ? "bg-amber-500/15 text-amber-800 dark:text-amber-300"
                                    : "bg-indigo-500/12 text-indigo-700 dark:bg-indigo-500/20 dark:text-indigo-300"
                                }`}
                              >
                                <span
                                  className={`h-1.5 w-1.5 rounded-full ${
                                    isPausedCurrent
                                      ? "bg-amber-500"
                                      : "animate-pulse bg-indigo-500"
                                  }`}
                                />
                                {isPausedCurrent
                                  ? t("当前栈顶 · 已暂停", "Stack Top · Paused")
                                  : t("当前栈顶 · 执行中", "Stack Top · Running")}
                              </span>
                            )}

                            {frame.runtimeState === "waiting_approval" && (
                              <span className="inline-flex items-center gap-1.5 rounded-full bg-amber-500/15 px-2.5 py-0.5 text-[10px] font-semibold text-amber-800 dark:bg-amber-500/20 dark:text-amber-200">
                                <span className="h-1.5 w-1.5 animate-pulse rounded-full bg-amber-500" />
                                {t(
                                  "当前栈顶 · 待人工验收出栈",
                                  "Stack Top · Awaiting Approval"
                                )}
                                {frame.pendingApprovalCount > 0 && (
                                  <span className="rounded bg-amber-500/20 px-1 font-mono text-[9px]">
                                    {frame.pendingApprovalCount}
                                  </span>
                                )}
                              </span>
                            )}

                            {frame.runtimeState === "failed" && (
                              <span className="inline-flex items-center gap-1 rounded-full bg-rose-500/15 px-2.5 py-0.5 text-[10px] font-semibold text-rose-700 dark:text-rose-300">
                                <AlertOctagon className="h-3 w-3" />
                                {t("执行异常", "Failed")}
                                {frame.failedCount > 0 && (
                                  <span className="font-mono">
                                    ({frame.failedCount}/{frame.parallelCount})
                                  </span>
                                )}
                              </span>
                            )}

                            {frame.runtimeState === "queued" && (
                              <span className="inline-flex items-center gap-1 rounded-full bg-zinc-200/80 px-2 py-0.5 text-[10px] font-medium text-zinc-600 dark:bg-zinc-800 dark:text-zinc-400">
                                <Clock className="h-2.5 w-2.5" />
                                {t("待解锁", "Queued")}
                              </span>
                            )}

                            {/* Stack Role Pill */}
                            <span className="rounded-md bg-zinc-200/60 px-1.5 py-0.5 text-[10px] font-medium text-zinc-600 dark:bg-zinc-800/80 dark:text-zinc-400">
                              {roleLabel(frame.role)}
                            </span>
                          </div>

                          <div className="flex flex-wrap items-center gap-1.5">
                            {frame.requiresHumanGate && frame.runtimeState !== "popped" && (
                              <span className="inline-flex items-center gap-1 rounded-full bg-amber-500/10 px-2 py-0.5 text-[10px] font-medium text-amber-700 dark:text-amber-300">
                                <ShieldCheck className="h-3 w-3" />
                                {t("含人工验收", "Human Gate")}
                              </span>
                            )}
                            <span className="text-[11px] font-medium text-zinc-400">
                              {frame.parallelCount > 1
                                ? t(`${frame.parallelCount} 并行`, `${frame.parallelCount} parallel`)
                                : t("串行", "Serial")}
                            </span>
                          </div>
                        </div>

                        {/* Waiting Unlock Hint for Queued Frames */}
                        {frame.runtimeState === "queued" && frame.stepNumber > 1 && (
                          <div className="mt-2 flex items-center gap-1.5 text-[11px] text-zinc-500 dark:text-zinc-400">
                            <Clock className="h-3 w-3 shrink-0 text-zinc-400" />
                            <span>
                              {frame.role === "root_rollup"
                                ? t(
                                    `等待上层第 ${frame.stepNumber - 1} 步出栈解锁 → 最终汇总`,
                                    `Waiting for Step ${frame.stepNumber - 1} to pop & unlock → Final Roll-up`
                                  )
                                : t(
                                    `等待上层第 ${frame.stepNumber - 1} 步出栈解锁`,
                                    `Waiting for Step ${frame.stepNumber - 1} to pop & unlock`
                                  )}
                            </span>
                          </div>
                        )}

                        {/* Collapsed Compact Summary Row for Popped Frames */}
                        {collapsed ? (
                          <div
                            onClick={() => togglePoppedFrame(frame)}
                            role="button"
                            tabIndex={0}
                            onKeyDown={(e) => {
                              if (e.key === "Enter" || e.key === " ") {
                                e.preventDefault();
                                togglePoppedFrame(frame);
                              }
                            }}
                            className="mt-2 flex cursor-pointer flex-wrap items-center gap-1.5"
                          >
                            {frame.lanes.map((laneInfo) => (
                              <span
                                key={laneInfo.taskId}
                                className="inline-flex max-w-xs items-center gap-1.5 rounded-lg border border-emerald-500/25 bg-white/80 px-2 py-1 text-[11px] text-zinc-700 dark:border-emerald-500/20 dark:bg-zinc-900/80 dark:text-zinc-200"
                              >
                                <CheckCircle2 className="h-3 w-3 shrink-0 text-emerald-500" />
                                <span className="truncate font-medium">{laneInfo.title}</span>
                                <TaskStatusPill status={laneInfo.effectiveStatus} />
                              </span>
                            ))}
                          </div>
                        ) : (
                          <div className={`mt-3 grid gap-3 ${gridCls}`}>
                            {frame.lanes.map((laneInfo) => renderLaneCard(laneInfo))}
                          </div>
                        )}
                      </div>
                    </div>

                    {/* Inter-frame Connector or Full-width Amber Serial Barrier */}
                    {nextFrame && (
                      <div className="flex items-stretch gap-3">
                        <div className="flex w-10 shrink-0 justify-center">
                          <div
                            className={`w-0.5 ${
                              barrierBetween
                                ? "bg-amber-400/70 dark:bg-amber-500/50"
                                : railCls
                            }`}
                          />
                        </div>

                        {barrierBetween ? (
                          <div className="my-2 flex min-w-0 flex-1 flex-wrap items-center gap-2 rounded-xl border border-amber-400/50 bg-amber-500/10 px-3 py-2 text-[11px] text-amber-900 dark:border-amber-500/35 dark:bg-amber-500/12 dark:text-amber-200">
                            <span className="inline-flex shrink-0 items-center gap-1 rounded-md bg-amber-500/20 px-1.5 py-0.5 text-[10px] font-semibold text-amber-800 dark:text-amber-200">
                              <ShieldAlert className="h-3 w-3" />
                              {t("串行屏障", "Serial Barrier")}
                            </span>
                            <span className="min-w-0 flex-1 leading-snug">
                              {barrierReasonText ??
                                t(
                                  "存在写范围冲突或并发上限约束，需等待前一层完成后串行进入。",
                                  "Write scope overlap or max-parallel cap; waits for previous frame to complete."
                                )}
                            </span>
                            <span className="inline-flex shrink-0 items-center gap-0.5 text-[10px] font-medium text-amber-700/80 dark:text-amber-300/80">
                              {stackDirection === "pop_order" ? (
                                <>
                                  <ArrowDown className="h-3 w-3" />
                                  {t("串行出栈", "Serial Pop")}
                                </>
                              ) : (
                                <>
                                  <ArrowUp className="h-3 w-3" />
                                  {t("串行上推", "Serial Push")}
                                </>
                              )}
                            </span>
                          </div>
                        ) : (
                          <div className="flex flex-1 items-center gap-1.5 py-1.5 pl-1 text-[10px] font-medium text-zinc-400 dark:text-zinc-500">
                            {stackDirection === "pop_order" ? (
                              <>
                                <ArrowDown
                                  className={`h-3 w-3 ${
                                    frame.runtimeState === "popped"
                                      ? "text-emerald-500"
                                      : "text-indigo-500/70"
                                  }`}
                                />
                                <span>
                                  {frame.runtimeState === "popped"
                                    ? t("已出栈，已解锁下一层", "Popped & unlocked next frame")
                                    : t(
                                        "完成后出栈，解锁下一层",
                                        "Pops on completion, unlocks next frame"
                                      )}
                                </span>
                              </>
                            ) : (
                              <>
                                <ArrowUp
                                  className={`h-3 w-3 ${
                                    nextFrame.runtimeState === "popped"
                                      ? "text-emerald-500"
                                      : "text-indigo-500/70"
                                  }`}
                                />
                                <span>
                                  {nextFrame.runtimeState === "popped"
                                    ? t("下层已出栈，已向上解锁", "Lower frame popped & unlocked up")
                                    : t(
                                        "下层完成后向上汇总解锁",
                                        "Lower frame rolls up to unlock"
                                      )}
                                </span>
                              </>
                            )}
                          </div>
                        )}
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          )}
        </div>
      ) : (
        /* Classic Horizontal Wave Swimlanes Fallback */
        <div className="flex-1 overflow-x-auto overflow-y-auto bg-zinc-50 p-5 dark:bg-zinc-950">
          <div className="flex min-h-full items-stretch gap-4">
            {canonicalFrames.map((frame) => {
              const isCurrent =
                frame.runtimeState === "active" ||
                frame.runtimeState === "waiting_approval";
              const isWaitingApproval = frame.runtimeState === "waiting_approval";
              const isFailed = frame.runtimeState === "failed";
              const isPausedCurrent =
                frame.runtimeState === "active" && run.status === "paused";
              const formattedBarrier = formatFrameBarrier(frame);

              return (
                <div key={frame.waveIndex} className="flex items-stretch gap-3">
                  {frame.isSerialBarrier && (
                    <div
                      title={formattedBarrier ?? t("串行屏障", "Serial barrier")}
                      className="flex w-9 shrink-0 flex-col items-center justify-center rounded-xl border border-amber-500/30 bg-amber-500/8 px-1 py-3 text-center"
                    >
                      <ShieldAlert className="h-3.5 w-3.5 text-amber-500" />
                    </div>
                  )}

                  <div
                    className={`flex w-80 shrink-0 flex-col rounded-2xl border p-3.5 transition ${
                      isFailed
                        ? "border-rose-500/60 bg-white shadow-sm dark:bg-zinc-900"
                        : isWaitingApproval
                        ? "border-amber-500/60 bg-white shadow-sm dark:bg-zinc-900"
                        : isCurrent
                        ? "border-indigo-500/60 bg-white shadow-sm dark:bg-zinc-900"
                        : "border-zinc-200/80 bg-zinc-100/60 dark:border-zinc-800/80 dark:bg-zinc-900/40"
                    }`}
                  >
                    <div className="mb-3 flex items-center justify-between gap-2">
                      <div className="flex items-center gap-2">
                        <span className="text-xs font-semibold text-zinc-900 dark:text-zinc-100">
                          {t(`波次 ${frame.stepNumber}`, `Wave ${frame.stepNumber}`)}
                        </span>
                        <span
                          title={t("本波次完成进度", "Wave completion progress")}
                          className={`rounded-full px-1.5 py-0.5 font-mono text-[10px] font-medium ${
                            frame.parallelCount > 0 && frame.doneCount === frame.parallelCount
                              ? "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300"
                              : frame.doneCount > 0
                              ? "bg-indigo-500/10 text-indigo-700 dark:text-indigo-300"
                              : "bg-zinc-200/70 text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400"
                          }`}
                        >
                          {frame.doneCount}/{frame.parallelCount}
                        </span>
                        {isFailed ? (
                          <span className="rounded-full bg-rose-500/15 px-2 py-0.5 text-[10px] font-medium text-rose-700 dark:text-rose-300">
                            {t("执行异常", "Failed")}
                          </span>
                        ) : isCurrent ? (
                          <span
                            className={`rounded-full px-2 py-0.5 text-[10px] font-medium ${
                              isWaitingApproval || isPausedCurrent
                                ? "bg-amber-500/15 text-amber-700 dark:text-amber-300"
                                : "bg-indigo-500/10 text-indigo-600 dark:text-indigo-300"
                            }`}
                          >
                            {isWaitingApproval
                              ? t("待验收", "Waiting Approval")
                              : isPausedCurrent
                              ? t("已暂停", "Paused")
                              : t("执行中", "Active")}
                          </span>
                        ) : null}
                      </div>
                      <span className="text-[11px] text-zinc-400">
                        {frame.parallelCount > 1
                          ? t(`${frame.parallelCount} 并行`, `${frame.parallelCount} parallel`)
                          : t("串行", "Serial")}
                      </span>
                    </div>

                    {formattedBarrier && (
                      <div className="mb-3 rounded-lg bg-amber-500/10 px-2.5 py-1.5 text-[11px] leading-relaxed text-amber-800 dark:text-amber-200">
                        {formattedBarrier}
                      </div>
                    )}

                    <div className="space-y-2.5">
                      {frame.lanes.map((laneInfo) => renderLaneCard(laneInfo))}
                    </div>
                  </div>
                </div>
              );
            })}
          </div>
        </div>
      )}
    </div>
  );
}
