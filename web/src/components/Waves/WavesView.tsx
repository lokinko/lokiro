import { useMemo, useState } from "react";
import {
  AlertOctagon,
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
import type {
  AgentProvider,
  ApprovalRequest,
  CompiledPlan,
  ExecutionWave,
  RunStatus,
  RunStep,
  TaskEdge,
  TaskNode,
  TaskStatus,
  WaveLane,
} from "../../types";
import { readStr, resolveModelDisplay } from "../../utils/modelPresets";
import {
  AuthorBadge,
  HumanConfirmBadge,
  IsolationBadge,
  ModelTelemetryBadges,
  ProviderBadge,
  RunStatusPill,
  TaskStatusPill,
} from "../shared/StatusBadges";

interface WavesViewProps {
  store: LokiroStore;
}

type WavesLayoutMode = "stack" | "swimlanes";
type ExecutionStackDirection = "pop_order" | "bottom_up";
type StackFrameRole =
  | "leaf_entry"
  | "intermediate_rollup"
  | "root_rollup"
  | "serial_deferred"
  | "single";
type StackFrameRuntimeState =
  | "popped"
  | "active"
  | "waiting_approval"
  | "queued"
  | "failed";

interface LiveStackTaskRef {
  taskId: string;
  title: string;
  stepNumber: number | null;
}

interface LiveStackLane {
  lane: WaveLane;
  taskId: string;
  title: string;
  task?: TaskNode;
  step?: RunStep;
  effectiveStatus: TaskStatus;
  requiresConfirm: boolean;
  pendingCompletionApproval?: ApprovalRequest;
  hasAnyPendingApproval: boolean;
  dependsOn: LiveStackTaskRef[];
  unlocks: LiveStackTaskRef[];
}

interface LiveStackFrame {
  wave: ExecutionWave;
  waveIndex: number;
  stepNumber: number;
  totalSteps: number;
  role: StackFrameRole;
  parallelCount: number;
  isSerialBarrier: boolean;
  formattedBarrierReason: string | null;
  requiresHumanGate: boolean;
  runtimeState: StackFrameRuntimeState;
  doneCount: number;
  failedCount: number;
  inReviewCount: number;
  pendingApprovalCount: number;
  lanes: LiveStackLane[];
}

function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function formatBarrierReason(
  reason: string | null | undefined,
  taskMap: ReadonlyMap<string, TaskNode>
): string {
  if (!reason) return "";
  const titleById = new Map<string, string>();
  for (const [id, task] of taskMap.entries()) {
    const title = task.title.trim();
    if (id.trim().length > 0 && title.length > 0) {
      titleById.set(id, title);
    }
  }
  if (titleById.size === 0) return reason;

  const sortedIds = Array.from(titleById.keys()).sort((a, b) => b.length - a.length);
  const alt = sortedIds.map(escapeRegExp).join("|");
  const pattern = new RegExp(
    `'(${alt})'|"(${alt})"|(?<![A-Za-z0-9_-])(${alt})(?![A-Za-z0-9_-])`,
    "g"
  );
  return reason.replace(
    pattern,
    (match, singleQuoted?: string, doubleQuoted?: string, bare?: string) => {
      const id = singleQuoted ?? doubleQuoted ?? bare;
      if (!id) return match;
      const title = titleById.get(id);
      return title ? `「${title}」` : match;
    }
  );
}

function compareTaskRefs(a: LiveStackTaskRef, b: LiveStackTaskRef): number {
  const stepA = a.stepNumber ?? Number.MAX_SAFE_INTEGER;
  const stepB = b.stepNumber ?? Number.MAX_SAFE_INTEGER;
  if (stepA !== stepB) return stepA - stepB;
  const titleCmp = a.title.localeCompare(b.title);
  if (titleCmp !== 0) return titleCmp;
  return a.taskId.localeCompare(b.taskId);
}

function formatTaskRefPreview(
  refs: readonly LiveStackTaskRef[],
  separator: string
): {
  label: string;
  overflow: number;
  tooltip: string;
} {
  const formatOne = (r: LiveStackTaskRef) =>
    r.stepNumber ? `#${r.stepNumber} ${r.title}` : r.title;
  return {
    label: refs.slice(0, 2).map(formatOne).join(separator),
    overflow: Math.max(0, refs.length - 2),
    tooltip: refs.map(formatOne).join(" / "),
  };
}

function resolveLiveFrameState(params: {
  waveIndex: number;
  currentWave: number;
  runStatus: RunStatus;
  totalLanes: number;
  doneCount: number;
  failedCount: number;
  inReviewCount: number;
  pendingApprovalCount: number;
  activeWorkCount: number;
  unfinishedNonReviewCount: number;
}): StackFrameRuntimeState {
  const {
    waveIndex,
    currentWave,
    runStatus,
    totalLanes,
    doneCount,
    failedCount,
    inReviewCount,
    pendingApprovalCount,
    activeWorkCount,
    unfinishedNonReviewCount,
  } = params;

  const isCurrentWave = waveIndex === currentWave;
  const allDone = totalLanes > 0 && doneCount === totalLanes;

  if (failedCount > 0 || (runStatus === "failed" && isCurrentWave && !allDone)) {
    return "failed";
  }

  if (runStatus === "pending") {
    return "queued";
  }

  if (runStatus === "completed" || allDone || waveIndex < currentWave) {
    return "popped";
  }

  if (isCurrentWave) {
    if (runStatus === "waiting_approval") {
      return "waiting_approval";
    }
    if (
      (pendingApprovalCount > 0 || inReviewCount > 0) &&
      activeWorkCount === 0 &&
      unfinishedNonReviewCount === 0
    ) {
      return "waiting_approval";
    }
    if (runStatus === "running" || runStatus === "paused") {
      return "active";
    }
  }

  return "queued";
}

function buildLiveExecutionStack(params: {
  plan: CompiledPlan;
  runId: string;
  currentWave: number;
  runStatus: RunStatus;
  taskMap: ReadonlyMap<string, TaskNode>;
  edges: readonly TaskEdge[];
  stepByTask: ReadonlyMap<string, RunStep>;
  approvals: readonly ApprovalRequest[];
}): LiveStackFrame[] {
  const {
    plan,
    runId,
    currentWave,
    runStatus,
    taskMap,
    edges,
    stepByTask,
    approvals,
  } = params;

  const sortedWaves = [...plan.waves].sort((a, b) => a.wave_index - b.wave_index);
  const totalSteps = sortedWaves.length;
  const includedSet = new Set<string>(plan.included_task_ids);
  const stepNumberByTask = new Map<string, number>();

  for (const wave of sortedWaves) {
    const stepNumber = wave.wave_index + 1;
    for (const lane of wave.lanes) {
      includedSet.add(lane.task_id);
      stepNumberByTask.set(lane.task_id, stepNumber);
    }
  }

  // Stored edge: from_task_id (parent) -> to_task_id (child).
  // Bottom-Up execution flow: child executes first and unlocks parent.
  const dependsOnByTask = new Map<string, Set<string>>();
  const unlocksByTask = new Map<string, Set<string>>();
  for (const id of includedSet) {
    dependsOnByTask.set(id, new Set());
    unlocksByTask.set(id, new Set());
  }

  const recordParentChild = (parentId: string, childId: string) => {
    if (parentId === childId) return;
    if (!includedSet.has(parentId) || !includedSet.has(childId)) return;
    dependsOnByTask.get(parentId)?.add(childId);
    unlocksByTask.get(childId)?.add(parentId);
  };

  for (const edge of edges) {
    if (plan.workspace_id && edge.workspace_id && edge.workspace_id !== plan.workspace_id) {
      continue;
    }
    recordParentChild(edge.from_task_id, edge.to_task_id);
  }

  for (const id of includedSet) {
    const task = taskMap.get(id);
    if (task?.parent_task_id) {
      recordParentChild(task.parent_task_id, id);
    }
  }

  const humanConfirmSet = new Set<string>(plan.human_confirm_task_ids ?? []);
  const pendingApprovalCountByTask = new Map<string, number>();
  const completionApprovalByTask = new Map<string, ApprovalRequest>();
  for (const a of approvals) {
    if (a.status !== "pending" || !a.task_id) continue;
    if (a.run_id && a.run_id !== runId) continue;
    pendingApprovalCountByTask.set(
      a.task_id,
      (pendingApprovalCountByTask.get(a.task_id) ?? 0) + 1
    );
    if (a.kind === "task_completion" && !completionApprovalByTask.has(a.task_id)) {
      completionApprovalByTask.set(a.task_id, a);
    }
  }

  const toRef = (taskId: string): LiveStackTaskRef => ({
    taskId,
    title: taskMap.get(taskId)?.title ?? taskId,
    stepNumber: stepNumberByTask.get(taskId) ?? null,
  });

  return sortedWaves.map((wave, idx) => {
    const stepNumber = wave.wave_index + 1;
    const role: StackFrameRole =
      totalSteps <= 1
        ? "single"
        : wave.is_serial_barrier
        ? "serial_deferred"
        : idx === 0
        ? "leaf_entry"
        : idx === totalSteps - 1
        ? "root_rollup"
        : "intermediate_rollup";

    let doneCount = 0;
    let failedCount = 0;
    let inReviewCount = 0;
    let pendingApprovalCount = 0;
    let activeWorkCount = 0;
    let unfinishedNonReviewCount = 0;

    const lanes: LiveStackLane[] = wave.lanes.map((lane) => {
      const task = taskMap.get(lane.task_id);
      const step = stepByTask.get(lane.task_id);
      const effectiveStatus: TaskStatus = step?.status ?? task?.status ?? "backlog";
      const lanePendingCount = pendingApprovalCountByTask.get(lane.task_id) ?? 0;

      if (effectiveStatus === "done") {
        doneCount += 1;
      } else if (effectiveStatus === "failed") {
        failedCount += 1;
      } else if (effectiveStatus === "in_review") {
        inReviewCount += 1;
      } else if (effectiveStatus === "running" || effectiveStatus === "claimed") {
        activeWorkCount += 1;
      } else if (effectiveStatus !== "cancelled") {
        unfinishedNonReviewCount += 1;
      }
      pendingApprovalCount += lanePendingCount;

      const dependsOn = Array.from(dependsOnByTask.get(lane.task_id) ?? [])
        .map(toRef)
        .sort(compareTaskRefs);
      const unlocks = Array.from(unlocksByTask.get(lane.task_id) ?? [])
        .map(toRef)
        .sort(compareTaskRefs);

      return {
        lane,
        taskId: lane.task_id,
        title: task?.title ?? lane.task_id,
        task,
        step,
        effectiveStatus,
        requiresConfirm:
          Boolean(lane.requires_human_confirmation) || humanConfirmSet.has(lane.task_id),
        pendingCompletionApproval: completionApprovalByTask.get(lane.task_id),
        hasAnyPendingApproval: lanePendingCount > 0,
        dependsOn,
        unlocks,
      };
    });

    const runtimeState = resolveLiveFrameState({
      waveIndex: wave.wave_index,
      currentWave,
      runStatus,
      totalLanes: lanes.length,
      doneCount,
      failedCount,
      inReviewCount,
      pendingApprovalCount,
      activeWorkCount,
      unfinishedNonReviewCount,
    });

    const formattedBarrierReason = wave.barrier_reason
      ? formatBarrierReason(wave.barrier_reason, taskMap)
      : null;

    return {
      wave,
      waveIndex: wave.wave_index,
      stepNumber,
      totalSteps,
      role,
      parallelCount: lanes.length,
      isSerialBarrier: wave.is_serial_barrier,
      formattedBarrierReason,
      requiresHumanGate: lanes.some((l) => l.requiresConfirm),
      runtimeState,
      doneCount,
      failedCount,
      inReviewCount,
      pendingApprovalCount,
      lanes,
    };
  });
}

function orderLiveStackFrames(
  frames: readonly LiveStackFrame[],
  direction: ExecutionStackDirection
): LiveStackFrame[] {
  return [...frames].sort((a, b) =>
    direction === "bottom_up"
      ? b.stepNumber - a.stepNumber || b.waveIndex - a.waveIndex
      : a.stepNumber - b.stepNumber || a.waveIndex - b.waveIndex
  );
}

export function WavesView({ store }: WavesViewProps) {
  const { t, runStatusLabel } = useI18n();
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
  const stepByTask = useMemo(
    () =>
      new Map(
        (run ? store.runSteps.filter((s) => s.run_id === run.id) : []).map((s) => [s.task_id, s])
      ),
    [run, store.runSteps]
  );
  const agentMap = useMemo(
    () => new Map(store.agents.map((a) => [a.id, a])),
    [store.agents]
  );

  const canonicalFrames = useMemo(() => {
    if (!run) return [];
    return buildLiveExecutionStack({
      plan: run.compiled_plan,
      runId: run.id,
      currentWave: run.current_wave,
      runStatus: run.status,
      taskMap,
      edges: store.edges,
      stepByTask,
      approvals: store.approvals,
    });
  }, [run, taskMap, store.edges, stepByTask, store.approvals]);

  const orderedFrames = useMemo(
    () => orderLiveStackFrames(canonicalFrames, stackDirection),
    [canonicalFrames, stackDirection]
  );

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
  const displayStepNumber = Math.min(run.current_wave + 1, totalWaves);
  const runConflicts = store.worktreeConflicts.filter((c) => c.run_id === run.id);

  const poppedFrames = canonicalFrames.filter((f) => f.runtimeState === "popped");
  const isDefaultPoppedCollapsed =
    run.status === "running" ||
    run.status === "waiting_approval" ||
    run.status === "paused";

  const isPoppedFrameCollapsed = (frame: LiveStackFrame): boolean => {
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

  const togglePoppedFrame = (frame: LiveStackFrame) => {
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

  const renderLaneCard = (laneInfo: LiveStackLane) => {
    const {
      lane,
      task,
      step,
      title,
      effectiveStatus,
      requiresConfirm,
      pendingCompletionApproval: pendingApproval,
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
    const depPreview = dependsOn.length > 0 ? formatTaskRefPreview(dependsOn, listSep) : null;
    const unlockPreview = unlocks.length > 0 ? formatTaskRefPreview(unlocks, listSep) : null;

    return (
      <div
        key={lane.task_id}
        className="flex flex-col justify-between rounded-xl border border-zinc-200/80 bg-white p-3 shadow-2xs dark:border-zinc-800 dark:bg-zinc-900"
      >
        <div>
          <div className="mb-2 flex items-start justify-between gap-2">
            <span className="text-[13px] font-medium leading-snug text-zinc-900 dark:text-zinc-100">
              {title}
            </span>
            <TaskStatusPill status={effectiveStatus} />
          </div>

          <div className="flex flex-wrap items-center gap-1.5">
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
                            {barrierBetween.formattedBarrierReason ??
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
              return (
                <div key={frame.waveIndex} className="flex items-stretch gap-3">
                  {frame.isSerialBarrier && (
                    <div
                      title={
                        frame.formattedBarrierReason ?? t("串行屏障", "Serial barrier")
                      }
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
                    <div className="mb-3 flex items-center justify-between">
                      <div className="flex items-center gap-2">
                        <span className="text-xs font-semibold text-zinc-900 dark:text-zinc-100">
                          {t(`波次 ${frame.stepNumber}`, `Wave ${frame.stepNumber}`)}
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

                    {frame.formattedBarrierReason && (
                      <div className="mb-3 rounded-lg bg-amber-500/10 px-2.5 py-1.5 text-[11px] text-amber-800 dark:text-amber-200">
                        {frame.formattedBarrierReason}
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
