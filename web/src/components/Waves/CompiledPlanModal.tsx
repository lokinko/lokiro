import { useEffect, useMemo, useState } from "react";
import {
  AlertOctagon,
  AlertTriangle,
  ArrowDown,
  ArrowUp,
  ArrowUpRight,
  Bot,
  CheckCircle2,
  ChevronDown,
  Columns3,
  CornerDownRight,
  GitFork,
  Info,
  Layers,
  Play,
  ShieldAlert,
  ShieldCheck,
  SlidersHorizontal,
  Sparkles,
  Workflow,
  X,
} from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import type {
  AgentProvider,
  CompiledPlan,
  ExecutionWave,
  ReasoningEffort,
  TaskEdge,
  TaskNode,
  WaveLane,
} from "../../types";
import { findProviderPreset, mergeProviderPresets } from "../../utils/modelPresets";
import { ModelSelector, ModelTierCorrespondenceHint } from "../shared/ModelSelector";
import { AuthorBadge, HumanConfirmBadge, IsolationBadge } from "../shared/StatusBadges";

interface CompiledPlanModalProps {
  store: LokiroStore;
  entryTaskIds: string[];
  onClose: () => void;
}

type PlanLayoutMode = "stack" | "swimlanes";
type ExecutionStackDirection = "pop_order" | "bottom_up";
type StackFramePosition = "single" | "top" | "middle" | "bottom";
type StackFrameRole =
  | "leaf_entry"
  | "intermediate_rollup"
  | "root_rollup"
  | "serial_deferred"
  | "single";

interface PlanStackTaskRef {
  taskId: string;
  title: string;
  stepNumber: number | null;
}

interface PlanStackLane {
  lane: WaveLane;
  taskId: string;
  title: string;
  task?: TaskNode;
  stepNumber: number;
  requiresHumanConfirmation: boolean;
  dependsOn: PlanStackTaskRef[];
  unlocks: PlanStackTaskRef[];
}

interface PlanStackFrame {
  wave: ExecutionWave;
  waveIndex: number;
  stepNumber: number;
  totalSteps: number;
  stackDepthFromBase: number;
  stackPosition: StackFramePosition;
  role: StackFrameRole;
  parallelCount: number;
  isSerialBarrier: boolean;
  formattedBarrierReason: string | null;
  requiresHumanGate: boolean;
  lanes: PlanStackLane[];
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

function compareTaskRefs(a: PlanStackTaskRef, b: PlanStackTaskRef): number {
  const stepA = a.stepNumber ?? Number.MAX_SAFE_INTEGER;
  const stepB = b.stepNumber ?? Number.MAX_SAFE_INTEGER;
  if (stepA !== stepB) return stepA - stepB;
  const titleCmp = a.title.localeCompare(b.title);
  if (titleCmp !== 0) return titleCmp;
  return a.taskId.localeCompare(b.taskId);
}

function buildPlanStackFrames(
  plan: CompiledPlan,
  taskMap: ReadonlyMap<string, TaskNode>,
  edges: readonly TaskEdge[]
): PlanStackFrame[] {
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
  // Bottom-Up execution flow: child executes first, unlocking parent.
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
  const toRef = (taskId: string): PlanStackTaskRef => ({
    taskId,
    title: taskMap.get(taskId)?.title ?? taskId,
    stepNumber: stepNumberByTask.get(taskId) ?? null,
  });

  return sortedWaves.map((wave, idx) => {
    const stepNumber = wave.wave_index + 1;
    const stackDepthFromBase = Math.max(0, totalSteps - 1 - idx);
    const stackPosition: StackFramePosition =
      totalSteps <= 1
        ? "single"
        : idx === 0
        ? "top"
        : idx === totalSteps - 1
        ? "bottom"
        : "middle";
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

    const lanes: PlanStackLane[] = wave.lanes.map((lane) => {
      const task = taskMap.get(lane.task_id);
      const dependsOn = Array.from(dependsOnByTask.get(lane.task_id) ?? [])
        .map(toRef)
        .sort(compareTaskRefs);
      const unlocks = Array.from(unlocksByTask.get(lane.task_id) ?? [])
        .map(toRef)
        .sort(compareTaskRefs);
      const requiresHumanConfirmation = Boolean(
        lane.requires_human_confirmation || humanConfirmSet.has(lane.task_id)
      );
      return {
        lane,
        taskId: lane.task_id,
        title: task?.title ?? lane.task_id,
        task,
        stepNumber,
        requiresHumanConfirmation,
        dependsOn,
        unlocks,
      };
    });

    const formattedBarrierReason = wave.barrier_reason
      ? formatBarrierReason(wave.barrier_reason, taskMap)
      : null;

    return {
      wave,
      waveIndex: wave.wave_index,
      stepNumber,
      totalSteps,
      stackDepthFromBase,
      stackPosition,
      role,
      parallelCount: lanes.length,
      isSerialBarrier: wave.is_serial_barrier,
      formattedBarrierReason,
      requiresHumanGate: lanes.some((l) => l.requiresHumanConfirmation),
      lanes,
    };
  });
}

function orderPlanStackFrames(
  frames: readonly PlanStackFrame[],
  direction: ExecutionStackDirection
): PlanStackFrame[] {
  return [...frames].sort((a, b) =>
    direction === "bottom_up"
      ? b.stepNumber - a.stepNumber || b.waveIndex - a.waveIndex
      : a.stepNumber - b.stepNumber || a.waveIndex - b.waveIndex
  );
}

function formatTaskRefPreview(
  refs: readonly PlanStackTaskRef[],
  separator: string
): {
  label: string;
  overflow: number;
  tooltip: string;
} {
  const formatOne = (r: PlanStackTaskRef) =>
    r.stepNumber ? `#${r.stepNumber} ${r.title}` : r.title;
  const visible = refs.slice(0, 2).map(formatOne).join(separator);
  return {
    label: visible,
    overflow: Math.max(0, refs.length - 2),
    tooltip: refs.map(formatOne).join(" / "),
  };
}

export function CompiledPlanModal({
  store,
  entryTaskIds,
  onClose,
}: CompiledPlanModalProps) {
  const { t, discoveryModeLabel } = useI18n();
  const [maxParallel, setMaxParallel] = useState<string>("");
  const [includePinned, setIncludePinned] = useState(true);
  const [resetDoneTasks, setResetDoneTasks] = useState(false);
  const [resetTouched, setResetTouched] = useState(false);
  const [showOptions, setShowOptions] = useState(false);
  const [layoutMode, setLayoutMode] = useState<PlanLayoutMode>("stack");
  const [stackDirection, setStackDirection] = useState<ExecutionStackDirection>("pop_order");
  const [defaultProvider, setDefaultProvider] = useState<AgentProvider | "">("");
  const [defaultModel, setDefaultModel] = useState<string>("");
  const [defaultEffort, setDefaultEffort] = useState<ReasoningEffort | "">("");
  const [loading, setLoading] = useState(true);
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [plan, setPlan] = useState<CompiledPlan | null>(null);

  const taskMap = useMemo(
    () => new Map(store.tasks.map((item) => [item.id, item])),
    [store.tasks]
  );
  const presets = useMemo(
    () => mergeProviderPresets(store.connectors?.provider_presets),
    [store.connectors?.provider_presets]
  );

  const canonicalStackFrames = useMemo(
    () => (plan ? buildPlanStackFrames(plan, taskMap, store.edges) : []),
    [plan, taskMap, store.edges]
  );
  const orderedStackFrames = useMemo(
    () => orderPlanStackFrames(canonicalStackFrames, stackDirection),
    [canonicalStackFrames, stackDirection]
  );

  const runCompile = async (
    nextMax = maxParallel,
    nextPinned = includePinned
  ) => {
    setLoading(true);
    setError(null);
    try {
      const parsedMax = nextMax.trim() ? Number(nextMax) : null;
      const compiled = await store.compileWorkflow({
        entry_task_ids: entryTaskIds,
        max_parallel_per_wave:
          parsedMax && !Number.isNaN(parsedMax) && parsedMax > 0 ? parsedMax : null,
        include_pinned_context: nextPinned,
      });
      setPlan(compiled);
      if (!resetTouched) {
        const included = compiled.included_task_ids
          .map((id) => taskMap.get(id))
          .filter((item): item is NonNullable<typeof item> => Boolean(item));
        const allDone = included.length > 0 && included.every((item) => item.status === "done");
        setResetDoneTasks(allDone);
      }
    } catch (err) {
      setError(
        err instanceof Error ? err.message : t("编译执行计划失败", "Failed to compile workflow plan")
      );
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void runCompile();
  }, [entryTaskIds.join(","), includePinned]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        if (document.querySelector('[data-model-selector-open="true"]')) {
          return;
        }
        e.preventDefault();
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [onClose]);

  const handleStart = async (mode: "pull" | "mock" | "live") => {
    if (!plan || plan.has_errors) return;
    setStarting(true);
    try {
      const parsedMax = maxParallel.trim() ? Number(maxParallel) : null;
      await store.startWorkflowRun({
        entry_task_ids: entryTaskIds,
        max_parallel_per_wave:
          parsedMax && !Number.isNaN(parsedMax) && parsedMax > 0 ? parsedMax : null,
        include_pinned_context: includePinned,
        triggered_by: "human_director",
        dispatch_mock_agents: mode === "mock",
        dispatch_live_agents: mode === "live",
        reset_done_tasks: resetDoneTasks,
        ...(mode === "live"
          ? {
              default_provider: defaultProvider || null,
              default_model: defaultModel.trim() || null,
              default_effort: defaultEffort || null,
            }
          : {}),
      });
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("启动运行失败", "Failed to start workflow run")
      );
    } finally {
      setStarting(false);
    }
  };

  const resettableTasksCount = (plan?.included_task_ids ?? []).filter((id) => {
    const st = taskMap.get(id)?.status;
    return st === "done" || st === "failed" || st === "in_review" || st === "blocked";
  }).length;

  const unexpandedHumanLeaves = (plan?.leaf_task_ids ?? []).filter((id) => {
    const item = taskMap.get(id);
    if (!item || (item.created_by_type ?? "human") !== "human") return false;
    return resetDoneTasks || item.status !== "done";
  });

  const roleBadgeMeta = (role: StackFrameRole) => {
    switch (role) {
      case "single":
        return {
          label: t("单层执行", "Single Frame"),
          cls: "bg-indigo-500/12 text-indigo-700 dark:bg-indigo-500/20 dark:text-indigo-300",
          spineCls:
            "border-indigo-500/45 bg-indigo-500/12 text-indigo-700 dark:border-indigo-400/40 dark:bg-indigo-500/20 dark:text-indigo-300",
        };
      case "leaf_entry":
        return {
          label: t("栈顶 · 最先执行", "Stack Top · Runs First"),
          cls: "bg-indigo-500/12 text-indigo-700 dark:bg-indigo-500/20 dark:text-indigo-300",
          spineCls:
            "border-indigo-500/50 bg-indigo-600 text-white shadow-xs dark:border-indigo-400/50 dark:bg-indigo-500",
        };
      case "serial_deferred":
        return {
          label: t("串行延后", "Serial Deferred"),
          cls: "bg-amber-500/15 text-amber-800 dark:bg-amber-500/20 dark:text-amber-300",
          spineCls:
            "border-amber-500/50 bg-amber-500/15 text-amber-800 dark:border-amber-400/45 dark:bg-amber-500/20 dark:text-amber-200",
        };
      case "root_rollup":
        return {
          label: t("栈底 · 最终汇总", "Stack Base · Final Roll-up"),
          cls: "bg-emerald-500/12 text-emerald-700 dark:bg-emerald-500/20 dark:text-emerald-300",
          spineCls:
            "border-emerald-500/45 bg-emerald-500/12 text-emerald-700 dark:border-emerald-400/45 dark:bg-emerald-500/20 dark:text-emerald-300",
        };
      case "intermediate_rollup":
      default:
        return {
          label: t("中层推进", "Mid Roll-up"),
          cls: "bg-zinc-200/80 text-zinc-700 dark:bg-zinc-800 dark:text-zinc-300",
          spineCls:
            "border-zinc-300 bg-white text-zinc-700 dark:border-zinc-700 dark:bg-zinc-900 dark:text-zinc-200",
        };
    }
  };

  const renderLaneCard = (laneInfo: PlanStackLane) => {
    const { lane, task, title, requiresHumanConfirmation, dependsOn, unlocks } = laneInfo;
    const listSep = t("、", ", ");
    const depPreview = dependsOn.length > 0 ? formatTaskRefPreview(dependsOn, listSep) : null;
    const unlockPreview = unlocks.length > 0 ? formatTaskRefPreview(unlocks, listSep) : null;

    return (
      <div
        key={lane.task_id}
        className="flex flex-col justify-between rounded-lg border border-zinc-200/80 bg-white p-2.5 shadow-2xs transition hover:border-zinc-300 dark:border-zinc-800 dark:bg-zinc-900 dark:hover:border-zinc-700"
      >
        <div>
          <div className="text-xs font-medium leading-snug text-zinc-900 dark:text-zinc-100">
            {title}
          </div>
          <div className="mt-1.5 flex flex-wrap gap-1">
            <AuthorBadge authorType={lane.created_by_type ?? task?.created_by_type} />
            {requiresHumanConfirmation && <HumanConfirmBadge />}
            <IsolationBadge mode={lane.isolation_mode} />
          </div>
          {lane.worktree_branch && (
            <div className="mt-1.5 flex items-center gap-1 truncate font-mono text-[10px] text-teal-600 dark:text-teal-400">
              <GitFork className="h-2.5 w-2.5 shrink-0" />
              <span className="truncate">{lane.worktree_branch}</span>
            </div>
          )}
          {lane.write_scope.length > 0 && (
            <div className="mt-1 truncate font-mono text-[10px] text-zinc-400">
              {lane.write_scope.join(", ")}
            </div>
          )}
        </div>

        {(depPreview || unlockPreview) && (
          <div className="mt-2 space-y-1 border-t border-zinc-100 pt-1.5 dark:border-zinc-800/80">
            {depPreview && (
              <div
                title={`${t("等待前置", "Waits on")}: ${depPreview.tooltip}`}
                className="flex items-center gap-1 truncate text-[10px] text-zinc-500 dark:text-zinc-400"
              >
                <CornerDownRight className="h-2.5 w-2.5 shrink-0 text-zinc-400" />
                <span className="shrink-0 font-medium text-zinc-500 dark:text-zinc-400">
                  {t("等待前置:", "Waits on:")}
                </span>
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
                <span className="shrink-0 font-medium">
                  {t("完成后解锁:", "Unlocks:")}
                </span>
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
    <div
      role="dialog"
      aria-modal="true"
      className="fixed inset-0 z-50 flex items-center justify-center bg-zinc-950/60 p-4 backdrop-blur-xs"
      onClick={onClose}
    >
      <div
        onClick={(e) => e.stopPropagation()}
        className="flex max-h-[88vh] w-full max-w-4xl flex-col overflow-hidden rounded-2xl border border-zinc-200 bg-white shadow-2xl dark:border-zinc-800 dark:bg-zinc-900"
      >
        {/* Clean Header */}
        <div className="flex items-center justify-between gap-3 border-b border-zinc-200/80 px-5 py-3.5 dark:border-zinc-800/80">
          <div className="flex min-w-0 items-center gap-2.5">
            <div className="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg bg-indigo-500/10 text-indigo-600 dark:text-indigo-400">
              <Workflow className="h-4 w-4" />
            </div>
            <div className="min-w-0">
              <h2 className="text-sm font-semibold text-zinc-900 dark:text-zinc-100">
                {t("执行计划预览", "Execution Plan")}
              </h2>
              <p className="truncate text-[11px] text-zinc-500 dark:text-zinc-400">
                {t("入口：", "From ")}{" "}
                <span className="font-medium text-zinc-700 dark:text-zinc-300">
                  {entryTaskIds.map((id) => taskMap.get(id)?.title ?? id).join(", ")}
                </span>
              </p>
            </div>
          </div>

          <div className="flex shrink-0 items-center gap-1.5">
            <button
              type="button"
              onClick={() => setShowOptions((v) => !v)}
              className={`inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1 text-xs font-medium transition ${
                showOptions
                  ? "border-indigo-500/40 bg-indigo-500/10 text-indigo-600 dark:text-indigo-300"
                  : "border-zinc-200 text-zinc-600 hover:bg-zinc-50 dark:border-zinc-800 dark:text-zinc-400 dark:hover:bg-zinc-800"
              }`}
            >
              <SlidersHorizontal className="h-3.5 w-3.5" />
              {t("选项", "Options")}
            </button>
            <button
              type="button"
              onClick={onClose}
              className="rounded-lg p-1.5 text-zinc-400 transition hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
            >
              <X className="h-4 w-4" />
            </button>
          </div>
        </div>

        {/* Collapsible Options Bar */}
        {showOptions && (
          <div className="flex flex-wrap items-center justify-between gap-3 border-b border-zinc-200/80 bg-zinc-50/80 px-5 py-2.5 text-xs dark:border-zinc-800/80 dark:bg-zinc-950/60">
            <div className="flex flex-wrap items-center gap-4">
              <label className="flex items-center gap-1.5 text-[11px] text-zinc-600 dark:text-zinc-300">
                <span>{t("每波次最大并行：", "Max parallel lanes:")}</span>
                <input
                  type="number"
                  min={1}
                  placeholder="∞"
                  value={maxParallel}
                  onChange={(e) => setMaxParallel(e.target.value)}
                  onBlur={() => void runCompile(maxParallel, includePinned)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault();
                      void runCompile(maxParallel, includePinned);
                    }
                  }}
                  className="w-14 rounded-md border border-zinc-200 bg-white px-2 py-0.5 font-mono text-[11px] outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
                />
              </label>
              <label className="flex items-center gap-1.5 text-[11px] text-zinc-600 dark:text-zinc-300">
                <input
                  type="checkbox"
                  checked={includePinned}
                  onChange={(e) => setIncludePinned(e.target.checked)}
                  className="accent-indigo-600"
                />
                {t("注入置顶上下文", "Include pinned context")}
              </label>
              {resettableTasksCount === 0 && (
                <label className="flex items-center gap-1.5 text-[11px] text-zinc-600 dark:text-zinc-300">
                  <input
                    type="checkbox"
                    checked={resetDoneTasks}
                    onChange={(e) => {
                      setResetTouched(true);
                      setResetDoneTasks(e.target.checked);
                    }}
                    className="accent-indigo-600"
                  />
                  {t("重置已完成/异常任务重跑", "Reset completed/failed tasks & rerun")}
                </label>
              )}
            </div>
            {plan && (
              <span className="font-mono text-[10px] text-zinc-400">
                hash: {plan.plan_hash}
              </span>
            )}
          </div>
        )}

        {/* Body */}
        <div className="flex-1 space-y-5 overflow-y-auto p-5">
          {loading && (
            <div className="py-12 text-center text-xs text-zinc-500">
              {t("正在编排执行波次并检测文件冲突...", "Compiling execution waves and checking file scopes...")}
            </div>
          )}

          {error && (
            <div className="rounded-xl border border-rose-500/30 bg-rose-500/10 p-3 text-xs text-rose-700 dark:text-rose-300">
              {error}
            </div>
          )}

          {!loading && plan && (
            <>
              {resettableTasksCount > 0 && (
                <label className="flex cursor-pointer items-start gap-2.5 rounded-xl border border-amber-500/25 bg-amber-500/8 px-3.5 py-2.5 text-xs text-amber-900 dark:text-amber-200">
                  <input
                    type="checkbox"
                    checked={resetDoneTasks}
                    onChange={(e) => {
                      setResetTouched(true);
                      setResetDoneTasks(e.target.checked);
                    }}
                    className="mt-0.5 accent-indigo-600"
                  />
                  <span>
                    <strong className="font-medium">
                      {t("重置已完成/异常子任务并重新执行", "Reset completed/failed subtasks & rerun")}
                    </strong>
                    {" — "}
                    {t(
                      `当前子图包含 ${resettableTasksCount} 个已完成/失败/阻塞节点；勾选后会在启动前全部重置为「就绪」从叶子波次重新执行，避免直接跳过。`,
                      `${resettableTasksCount} task(s) in this subgraph are already Done/Failed/Blocked. Check to reset them to Ready before starting instead of skipping them.`
                    )}
                  </span>
                </label>
              )}

              {unexpandedHumanLeaves.length > 0 && (
                <div className="flex items-start gap-2.5 rounded-xl border border-indigo-500/20 bg-indigo-500/8 px-3.5 py-2.5 text-xs text-indigo-800 dark:text-indigo-200">
                  <Sparkles className="mt-0.5 h-3.5 w-3.5 shrink-0 text-indigo-500" />
                  <span>
                    {t(
                      `检测到 ${unexpandedHumanLeaves.length} 个未展开的人工节点：启动后智能体将先自动向下拆解 1 层子任务（≤ 3 个），随后自底向上实现并经人工验收推进。`,
                      `${unexpandedHumanLeaves.length} human task(s) have no subtasks yet — agents will auto-decompose 1 layer (≤ 3 subtasks) before starting bottom-up execution with human acceptance gates.`
                    )}
                  </span>
                </div>
              )}

              {plan.diagnostics.length > 0 && (
                <div className="space-y-2">
                  {plan.diagnostics.map((d, idx) => {
                    const cls =
                      d.severity === "error"
                        ? "border-rose-500/30 bg-rose-500/10 text-rose-800 dark:text-rose-200"
                        : d.severity === "warning"
                        ? "border-amber-500/30 bg-amber-500/10 text-amber-800 dark:text-amber-200"
                        : "border-sky-500/30 bg-sky-500/10 text-sky-800 dark:text-sky-200";
                    const Icon =
                      d.severity === "error"
                        ? AlertOctagon
                        : d.severity === "warning"
                        ? AlertTriangle
                        : Info;

                    return (
                      <div
                        key={`${d.code}-${idx}`}
                        className={`flex items-start gap-2 rounded-xl border px-3 py-2 text-xs ${cls}`}
                      >
                        <Icon className="mt-0.5 h-3.5 w-3.5 shrink-0" />
                        <div>
                          <span className="mr-1.5 font-mono text-[10px] font-semibold">
                            {d.code}
                          </span>
                          <span>{d.message}</span>
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}

              <div>
                <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
                  <div className="flex flex-wrap items-center gap-2">
                    <h3 className="text-xs font-semibold text-zinc-700 dark:text-zinc-300">
                      {layoutMode === "stack"
                        ? t("执行堆栈", "Execution Stack")
                        : t("执行波次", "Waves")}{" "}
                      <span className="font-normal text-zinc-400">
                        ·{" "}
                        {layoutMode === "stack"
                          ? t(
                              `${plan.waves.length} 个栈帧，${plan.included_task_ids.length} 个任务`,
                              `${plan.waves.length} frames, ${plan.included_task_ids.length} tasks`
                            )
                          : t(
                              `${plan.waves.length} 个波次，${plan.included_task_ids.length} 个任务`,
                              `${plan.waves.length} waves, ${plan.included_task_ids.length} tasks`
                            )}
                      </span>
                    </h3>
                    <span className="hidden text-[11px] text-zinc-400 sm:inline">
                      {t("纵向按顺序推进 · 横向同层并行", "Vertical = order · Horizontal = parallel")}
                    </span>
                  </div>

                  <div className="flex flex-wrap items-center gap-1.5">
                    {layoutMode === "stack" && plan.waves.length > 1 && (
                      <div
                        role="group"
                        aria-label={t("堆栈方向", "Stack direction")}
                        className="inline-flex items-center rounded-lg border border-zinc-200/90 bg-zinc-100/70 p-0.5 text-[11px] dark:border-zinc-800 dark:bg-zinc-950"
                      >
                        <button
                          type="button"
                          onClick={() => setStackDirection("pop_order")}
                          className={`inline-flex items-center gap-1 rounded-md px-2 py-0.5 font-medium transition ${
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
                          className={`inline-flex items-center gap-1 rounded-md px-2 py-0.5 font-medium transition ${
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
                      className="inline-flex items-center rounded-lg border border-zinc-200/90 bg-zinc-100/70 p-0.5 text-[11px] dark:border-zinc-800 dark:bg-zinc-950"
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
                </div>

                {plan.waves.length === 0 ? (
                  <div className="rounded-xl border border-dashed border-zinc-200 py-10 text-center text-xs text-zinc-500 dark:border-zinc-800">
                    {t("存在编译错误，无法生成可执行波次。", "No runnable waves produced. Resolve errors above first.")}
                  </div>
                ) : layoutMode === "stack" ? (
                  <div className="space-y-0">
                    {orderedStackFrames.map((frame, visualIdx) => {
                      const nextFrame =
                        visualIdx < orderedStackFrames.length - 1
                          ? orderedStackFrames[visualIdx + 1]
                          : null;
                      const barrierBetween = nextFrame
                        ? stackDirection === "pop_order"
                          ? nextFrame.isSerialBarrier
                            ? nextFrame
                            : null
                          : frame.isSerialBarrier
                          ? frame
                          : null
                        : null;
                      const roleMeta = roleBadgeMeta(frame.role);
                      const gridCls =
                        frame.lanes.length <= 1
                          ? "grid-cols-1"
                          : frame.lanes.length === 2
                          ? "grid-cols-1 sm:grid-cols-2"
                          : "grid-cols-1 sm:grid-cols-2 lg:grid-cols-3";

                      return (
                        <div key={frame.waveIndex}>
                          <div className="flex items-stretch gap-3">
                            {/* Left Vertical Stack Index Spine */}
                            <div className="flex w-9 shrink-0 flex-col items-center">
                              <div
                                className={`w-px flex-none ${
                                  visualIdx === 0
                                    ? "h-3 bg-transparent"
                                    : "h-3 bg-zinc-200 dark:bg-zinc-800"
                                }`}
                              />
                              <div
                                title={t(
                                  `第 ${frame.stepNumber} / ${frame.totalSteps} 步`,
                                  `Step ${frame.stepNumber} / ${frame.totalSteps}`
                                )}
                                className={`flex h-7 w-7 shrink-0 items-center justify-center rounded-full border font-mono text-[11px] font-semibold ${roleMeta.spineCls}`}
                              >
                                #{frame.stepNumber}
                              </div>
                              <div
                                className={`w-px flex-1 ${
                                  nextFrame
                                    ? "bg-zinc-200 dark:bg-zinc-800"
                                    : "bg-transparent"
                                }`}
                              />
                            </div>

                            {/* Stack Frame Card */}
                            <div
                              className={`min-w-0 flex-1 rounded-xl border p-3 transition ${
                                frame.isSerialBarrier
                                  ? "border-amber-400/50 bg-amber-50/35 dark:border-amber-500/35 dark:bg-amber-950/15"
                                  : frame.role === "leaf_entry" || frame.role === "single"
                                  ? "border-indigo-300/60 bg-indigo-50/25 dark:border-indigo-500/30 dark:bg-indigo-950/15"
                                  : frame.role === "root_rollup"
                                  ? "border-emerald-300/60 bg-emerald-50/20 dark:border-emerald-500/30 dark:bg-emerald-950/15"
                                  : "border-zinc-200/80 bg-zinc-50/70 dark:border-zinc-800 dark:bg-zinc-950/60"
                              }`}
                            >
                              <div className="mb-2.5 flex flex-wrap items-center justify-between gap-2">
                                <div className="flex flex-wrap items-center gap-1.5">
                                  <span className="text-xs font-semibold text-zinc-900 dark:text-zinc-100">
                                    {t(
                                      `第 ${frame.stepNumber} / ${frame.totalSteps} 步`,
                                      `Step ${frame.stepNumber} / ${frame.totalSteps}`
                                    )}
                                  </span>
                                  <span
                                    className={`rounded-full px-2 py-0.5 text-[10px] font-medium ${roleMeta.cls}`}
                                  >
                                    {roleMeta.label}
                                  </span>
                                  <span className="rounded-md bg-zinc-200/60 px-1.5 py-0.5 font-mono text-[10px] text-zinc-500 dark:bg-zinc-800/80 dark:text-zinc-400">
                                    {t(`波次 ${frame.stepNumber}`, `Wave ${frame.stepNumber}`)}
                                  </span>
                                </div>

                                <div className="flex flex-wrap items-center gap-1.5">
                                  {frame.requiresHumanGate && (
                                    <span className="inline-flex items-center gap-1 rounded-full bg-amber-500/12 px-2 py-0.5 text-[10px] font-medium text-amber-700 dark:bg-amber-500/20 dark:text-amber-300">
                                      <ShieldCheck className="h-3 w-3" />
                                      {t("含人工验收闸门", "Human Gate")}
                                    </span>
                                  )}
                                  <span
                                    className={`rounded-full px-2 py-0.5 text-[10px] font-medium ${
                                      frame.parallelCount > 1
                                        ? "bg-sky-500/10 text-sky-700 dark:bg-sky-500/15 dark:text-sky-300"
                                        : "bg-zinc-200/70 text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400"
                                    }`}
                                  >
                                    {frame.parallelCount > 1
                                      ? t(`${frame.parallelCount} 并行`, `${frame.parallelCount} parallel`)
                                      : t("串行", "Serial")}
                                  </span>
                                </div>
                              </div>

                              <div className={`grid gap-2.5 ${gridCls}`}>
                                {frame.lanes.map((laneInfo) => renderLaneCard(laneInfo))}
                              </div>
                            </div>
                          </div>

                          {/* Inter-frame Connector or Full-width Amber Serial Barrier */}
                          {nextFrame && (
                            <div className="flex items-stretch gap-3">
                              <div className="flex w-9 shrink-0 justify-center">
                                <div
                                  className={`w-px ${
                                    barrierBetween
                                      ? "bg-amber-400/70 dark:bg-amber-500/50"
                                      : "bg-zinc-200 dark:bg-zinc-800"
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
                                        "Write scope overlap or max-parallel cap; waits for previous frame to finish."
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
                                      <ArrowDown className="h-3 w-3 text-indigo-500/70" />
                                      <span>
                                        {t(
                                          "完成后出栈，解锁下一层",
                                          "Pops on completion, unlocks next layer"
                                        )}
                                      </span>
                                    </>
                                  ) : (
                                    <>
                                      <ArrowUp className="h-3 w-3 text-emerald-500/70" />
                                      <span>
                                        {t(
                                          "完成后向上汇总解锁",
                                          "Rolls up on completion, unlocks parent layer"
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
                ) : (
                  /* Classic Horizontal Swimlane Fallback View */
                  <div className="flex gap-3 overflow-x-auto pb-2">
                    {canonicalStackFrames.map((frame) => (
                      <div key={frame.waveIndex} className="flex items-stretch gap-3">
                        {frame.isSerialBarrier && (
                          <div
                            title={
                              frame.formattedBarrierReason ?? t("串行屏障", "Serial barrier")
                            }
                            className="flex w-9 shrink-0 flex-col items-center justify-center rounded-xl border border-amber-500/30 bg-amber-500/10 px-1 py-2 text-center"
                          >
                            <ShieldAlert className="h-3.5 w-3.5 text-amber-500" />
                          </div>
                        )}

                        <div
                          className={`flex w-64 shrink-0 flex-col rounded-xl border p-3 ${
                            frame.isSerialBarrier
                              ? "border-amber-400/50 bg-amber-50/30 dark:border-amber-500/30 dark:bg-amber-950/10"
                              : "border-zinc-200/80 bg-zinc-50/70 dark:border-zinc-800 dark:bg-zinc-950/60"
                          }`}
                        >
                          <div className="mb-2.5 flex items-center justify-between">
                            <span className="text-xs font-semibold text-zinc-900 dark:text-zinc-100">
                              {t(`波次 ${frame.stepNumber}`, `Wave ${frame.stepNumber}`)}
                            </span>
                            <span className="text-[10px] font-medium text-zinc-400">
                              {frame.parallelCount > 1
                                ? t(`${frame.parallelCount} 并行`, `${frame.parallelCount} parallel`)
                                : t("串行", "Serial")}
                            </span>
                          </div>

                          {frame.formattedBarrierReason && (
                            <p className="mb-2.5 rounded-lg bg-amber-500/10 px-2 py-1.5 text-[10px] text-amber-800 dark:text-amber-200">
                              {frame.formattedBarrierReason}
                            </p>
                          )}

                          <div className="space-y-2">
                            {frame.lanes.map((laneInfo) => renderLaneCard(laneInfo))}
                          </div>
                        </div>
                      </div>
                    ))}
                  </div>
                )}
              </div>

              {/* Collapsible Visibility Matrix */}
              {plan.visibility_matrix.length > 0 && (
                <details className="group rounded-xl border border-zinc-200/80 dark:border-zinc-800">
                  <summary className="flex cursor-pointer list-none items-center justify-between px-3.5 py-2.5 text-xs font-medium text-zinc-600 hover:text-zinc-900 dark:text-zinc-400 dark:hover:text-zinc-200">
                    <span>
                      {t(
                        `智能体可见性与讨论频道 (${plan.visibility_matrix.length})`,
                        `Agent Visibility & Channels (${plan.visibility_matrix.length})`
                      )}
                    </span>
                    <ChevronDown className="h-3.5 w-3.5 text-zinc-400 transition group-open:rotate-180" />
                  </summary>
                  <div className="overflow-x-auto border-t border-zinc-200/80 dark:border-zinc-800">
                    <table className="w-full text-left text-xs">
                      <thead className="bg-zinc-50 text-[11px] text-zinc-500 dark:bg-zinc-950 dark:text-zinc-400">
                        <tr>
                          <th className="px-3.5 py-2 font-medium">{t("任务", "Task")}</th>
                          <th className="px-3.5 py-2 font-medium">{t("模式", "Mode")}</th>
                          <th className="px-3.5 py-2 font-medium">{t("可见同伴", "Visible Peers")}</th>
                          <th className="px-3.5 py-2 font-medium">{t("频道", "Channels")}</th>
                        </tr>
                      </thead>
                      <tbody className="divide-y divide-zinc-200/70 dark:divide-zinc-800">
                        {plan.visibility_matrix.map((vis) => (
                          <tr key={vis.task_id}>
                            <td className="px-3.5 py-2 font-medium text-zinc-900 dark:text-zinc-100">
                              {taskMap.get(vis.task_id)?.title ?? vis.task_id}
                            </td>
                            <td className="px-3.5 py-2 text-[11px] text-zinc-600 dark:text-zinc-400">
                              {discoveryModeLabel(vis.discovery_mode)}
                            </td>
                            <td className="px-3.5 py-2 text-[11px] text-zinc-500 dark:text-zinc-400">
                              {vis.visible_peer_task_ids.length === 0
                                ? t("无", "None")
                                : vis.visible_peer_task_ids
                                    .map((pid) => taskMap.get(pid)?.title ?? pid)
                                    .join(", ")}
                            </td>
                            <td className="px-3.5 py-2 font-mono text-[10px] text-zinc-400">
                              {vis.visible_channels.join(", ")}
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                </details>
              )}
            </>
          )}
        </div>

        {/* Orchestrator Default Model Selector Bar */}
        <div className="space-y-2 border-t border-zinc-200/80 bg-zinc-50/50 px-5 py-2.5 text-xs dark:border-zinc-800/80 dark:bg-zinc-950/40">
          <div className="flex flex-wrap items-center justify-between gap-2.5">
            <span className="text-[11px] font-medium text-zinc-600 dark:text-zinc-300">
              {t("编排器默认模型：", "Orchestrator Model:")}
            </span>
            <div className="flex flex-wrap items-center gap-2">
              <select
                aria-label={t("默认执行引擎", "Default Provider")}
                value={defaultProvider}
                onChange={(e) => {
                  const nextProv = e.target.value as AgentProvider | "";
                  setDefaultProvider(nextProv);
                  if (!nextProv) {
                    setDefaultModel("");
                  } else {
                    const preset = findProviderPreset(presets, nextProv);
                    setDefaultModel(preset?.default_model ?? "");
                  }
                }}
                className="rounded-lg border border-zinc-200 bg-white px-2 py-1.5 text-[11px] text-zinc-800 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200"
              >
                <option value="">{t("自动选择 (Auto)", "Auto")}</option>
                {presets.map((p) => (
                  <option key={p.provider} value={p.provider}>
                    {p.label}
                  </option>
                ))}
              </select>

              <ModelSelector
                ariaLabel={t("默认模型", "Default Model")}
                value={defaultModel}
                onChange={setDefaultModel}
                presets={presets}
                provider={defaultProvider}
                placement="top"
                allowEmpty
                emptyLabel={t("自动 / 跟随任务配置", "Auto / Follow task")}
                placeholder={t(
                  "浏览全部模型（含档位与具体模型）",
                  "Browse all models & tiers..."
                )}
                className="w-56"
                dropdownClassName="w-80 sm:w-96"
              />

              <select
                aria-label={t("默认推理强度", "Default Effort")}
                value={defaultEffort}
                onChange={(e) => setDefaultEffort(e.target.value as ReasoningEffort | "")}
                className="rounded-lg border border-zinc-200 bg-white px-2 py-1.5 text-[11px] text-zinc-800 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200"
              >
                <option value="">{t("推理强度：默认", "Effort: Default")}</option>
                <option value="minimal">Minimal</option>
                <option value="low">Low</option>
                <option value="medium">Medium</option>
                <option value="high">High</option>
                <option value="xhigh">XHigh</option>
                <option value="max">Max</option>
              </select>
            </div>
          </div>

          <ModelTierCorrespondenceHint
            provider={defaultProvider}
            selectedModel={defaultModel}
            onSelectModel={setDefaultModel}
            compact
          />
        </div>

        {/* Clean Footer */}
        <div className="flex flex-wrap items-center justify-between gap-3 border-t border-zinc-200/80 bg-zinc-50/70 px-5 py-3 dark:border-zinc-800/80 dark:bg-zinc-950/60">
          <div className="flex items-center gap-1.5 text-xs text-zinc-500 dark:text-zinc-400">
            {loading ? (
              <>
                <span className="h-2 w-2 animate-pulse rounded-full bg-indigo-500" />
                <span>{t("正在编译计划...", "Compiling plan...")}</span>
              </>
            ) : plan && !plan.has_errors ? (
              <>
                <CheckCircle2 className="h-3.5 w-3.5 text-emerald-500" />
                <span>{t("计划就绪，可启动", "Ready to launch")}</span>
              </>
            ) : (
              <>
                <AlertOctagon className="h-3.5 w-3.5 text-rose-500" />
                <span>{t("请先修复编译错误", "Fix errors before launching")}</span>
              </>
            )}
          </div>

          <div className="flex flex-wrap items-center gap-2">
            <button
              type="button"
              onClick={onClose}
              className="rounded-lg px-3 py-1.5 text-xs font-medium text-zinc-600 transition hover:bg-zinc-200/60 dark:text-zinc-400 dark:hover:bg-zinc-800"
            >
              {t("取消", "Cancel")}
            </button>
            <button
              type="button"
              disabled={!plan || plan.has_errors || starting}
              onClick={() => void handleStart("pull")}
              className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-200 bg-white px-3 py-1.5 text-xs font-medium text-zinc-700 transition hover:bg-zinc-50 disabled:opacity-40 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200 dark:hover:bg-zinc-800"
            >
              <Play className="h-3 w-3" />
              {t("仅入队", "Queue Only")}
            </button>
            <button
              type="button"
              disabled={!plan || plan.has_errors || starting}
              onClick={() => void handleStart("mock")}
              className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-200 bg-white px-3 py-1.5 text-xs font-medium text-zinc-700 transition hover:bg-zinc-50 disabled:opacity-40 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200 dark:hover:bg-zinc-800"
            >
              <Bot className="h-3.5 w-3.5" />
              {t("模拟运行", "Demo Run")}
            </button>
            <button
              type="button"
              disabled={!plan || plan.has_errors || starting}
              onClick={() => void handleStart("live")}
              className="inline-flex items-center gap-1.5 rounded-lg bg-indigo-600 px-4 py-1.5 text-xs font-medium text-white shadow-xs transition hover:bg-indigo-500 disabled:opacity-40"
            >
              <Sparkles className="h-3.5 w-3.5" />
              {t("启动智能体", "Launch Agents")}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
