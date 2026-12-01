import { useEffect, useMemo, useRef, useState } from "react";
import {
  AlertOctagon,
  AlertTriangle,
  ArrowUpRight,
  Bot,
  CheckCircle2,
  ChevronDown,
  CornerDownRight,
  Cpu,
  FileText,
  FolderGit2,
  GitFork,
  Info,
  Layers,
  MessageSquare,
  Play,
  RotateCcw,
  ShieldAlert,
  ShieldCheck,
  SkipForward,
  SlidersHorizontal,
  Sparkles,
  Workflow,
  X,
} from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { AgentProvider, CompiledPlan, ReasoningEffort } from "../../types";
import {
  buildCompiledPlanPreview,
  summarizeDefaultModelConfig,
  type DiagnosticPreviewItem,
  type LaneExecutionAction,
  type LanePreviewItem,
  type ModelConfigSource,
} from "../../utils/compiledPlanPreview";
import {
  buildExecutionStack,
  type ExecutionStackFrame,
  type ExecutionStackLane,
  type ExecutionStackTaskRef,
} from "../../utils/executionStack";
import { findProviderPreset, mergeProviderPresets } from "../../utils/modelPresets";
import { resolveReadableTaskTitle } from "../../utils/taskTitle";
import { ModelSelector, ModelTierCorrespondenceHint } from "../shared/ModelSelector";
import {
  AuthorBadge,
  HumanConfirmBadge,
  IsolationBadge,
  ProviderBadge,
  TaskStatusPill,
} from "../shared/StatusBadges";

interface CompiledPlanModalProps {
  store: LokiroStore;
  entryTaskIds: string[];
  onClose: () => void;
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

export function CompiledPlanModal({
  store,
  entryTaskIds,
  onClose,
}: CompiledPlanModalProps) {
  const { t, locale, discoveryModeLabel } = useI18n();
  const [maxParallel, setMaxParallel] = useState<string>("");
  const [includePinned, setIncludePinned] = useState(true);
  const [resetDoneTasks, setResetDoneTasks] = useState(false);
  const [resetTouched, setResetTouched] = useState(false);
  const [showTechDetails, setShowTechDetails] = useState(false);
  const [showModelPicker, setShowModelPicker] = useState(false);
  const [showMoreModes, setShowMoreModes] = useState(false);
  const [defaultProvider, setDefaultProvider] = useState<AgentProvider | "">("");
  const [defaultModel, setDefaultModel] = useState<string>("");
  const [defaultEffort, setDefaultEffort] = useState<ReasoningEffort | "">("");
  const [loading, setLoading] = useState(true);
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [plan, setPlan] = useState<CompiledPlan | null>(null);
  const [highlightedTaskId, setHighlightedTaskId] = useState<string | null>(null);

  const laneRefs = useRef<Record<string, HTMLDivElement | null>>({});
  const moreMenuRef = useRef<HTMLDivElement | null>(null);

  const isOfflineDemo = store.backendMode === "offline-demo";

  const taskMap = useMemo(
    () => new Map(store.tasks.map((item) => [item.id, item])),
    [store.tasks]
  );
  const presets = useMemo(
    () => mergeProviderPresets(store.connectors?.provider_presets),
    [store.connectors?.provider_presets]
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
      setHighlightedTaskId(null);
      if (!resetTouched) {
        const included = compiled.included_task_ids
          .map((id) => taskMap.get(id))
          .filter((item): item is NonNullable<typeof item> => Boolean(item));
        const allDone = included.length > 0 && included.every((item) => item.status === "done");
        setResetDoneTasks(allDone);
      }
    } catch (err) {
      setError(
        err instanceof Error ? err.message : t("准备执行计划失败", "Failed to prepare run plan")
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
        if (showMoreModes) {
          e.preventDefault();
          setShowMoreModes(false);
          return;
        }
        e.preventDefault();
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [onClose, showMoreModes]);

  useEffect(() => {
    if (!showMoreModes) return;
    const onPointerDown = (e: MouseEvent) => {
      if (moreMenuRef.current && !moreMenuRef.current.contains(e.target as Node)) {
        setShowMoreModes(false);
      }
    };
    document.addEventListener("mousedown", onPointerDown);
    return () => document.removeEventListener("mousedown", onPointerDown);
  }, [showMoreModes]);

  const preview = useMemo(() => {
    if (!plan) return null;
    return buildCompiledPlanPreview({
      plan,
      tasks: store.tasks,
      docs: store.docs,
      workspaces: store.workspaces,
      activeWorkspace: store.activeWorkspace,
      profiles: store.connectors?.profiles ?? [],
      presets,
      resetDoneTasks,
      orchestratorOverride: {
        provider: defaultProvider,
        model: defaultModel,
        effort: defaultEffort,
      },
      locale,
    });
  }, [
    plan,
    store.tasks,
    store.docs,
    store.workspaces,
    store.activeWorkspace,
    store.connectors?.profiles,
    presets,
    resetDoneTasks,
    defaultProvider,
    defaultModel,
    defaultEffort,
    locale,
  ]);

  const fallbackModelSummary = useMemo(
    () =>
      summarizeDefaultModelConfig({
        profiles: store.connectors?.profiles ?? [],
        presets,
        orchestratorOverride: {
          provider: defaultProvider,
          model: defaultModel,
          effort: defaultEffort,
        },
        locale,
      }),
    [
      store.connectors?.profiles,
      presets,
      defaultProvider,
      defaultModel,
      defaultEffort,
      locale,
    ]
  );

  const defaultModelSummary = preview?.defaultModelSummary ?? fallbackModelSummary;

  const stackModel = useMemo(() => {
    if (!plan) return null;
    return buildExecutionStack({
      plan,
      tasks: store.tasks,
      edges: store.edges,
      direction: "pop_order",
    });
  }, [plan, store.tasks, store.edges]);

  const orderedStackFrames = stackModel?.frames ?? [];

  const lanePreviewByTaskId = useMemo(() => {
    const map = new Map<string, LanePreviewItem>();
    if (!preview) return map;
    for (const wave of preview.waves) {
      for (const lane of wave.lanes) {
        map.set(lane.taskId, lane);
      }
    }
    return map;
  }, [preview]);

  const wavePreviewByIndex = useMemo(() => {
    const map = new Map<
      number,
      NonNullable<typeof preview>["waves"][number]
    >();
    if (!preview) return map;
    for (const wave of preview.waves) {
      map.set(wave.waveIndex, wave);
    }
    return map;
  }, [preview]);

  const workspaceBadge =
    preview?.workspace ??
    (store.activeWorkspace
      ? {
          id: store.activeWorkspace.id,
          name: store.activeWorkspace.name,
          rootPath: store.activeWorkspace.root_path,
          defaultIsolation: store.activeWorkspace.default_isolation,
        }
      : null);

  const focusLane = (taskId: string) => {
    setHighlightedTaskId((prev) => (prev === taskId ? null : taskId));
    const el = laneRefs.current[taskId];
    if (el) {
      el.scrollIntoView({ behavior: "smooth", block: "nearest", inline: "center" });
    }
  };

  const handleStart = async (mode: "pull" | "mock" | "live") => {
    if (!plan || plan.has_errors) return;
    setShowMoreModes(false);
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

  const actionMeta = (action: LaneExecutionAction) => {
    switch (action) {
      case "skip_done":
        return {
          label: t("已完成跳过", "Skip Done"),
          cls: "bg-zinc-100 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-400",
          Icon: SkipForward,
        };
      case "reset_rerun":
        return {
          label: t("重置重跑", "Reset & Rerun"),
          cls: "bg-amber-500/15 text-amber-800 dark:bg-amber-500/20 dark:text-amber-300",
          Icon: RotateCcw,
        };
      case "auto_decompose":
        return {
          label: t("自动拆解", "Auto Split"),
          cls: "bg-indigo-500/12 text-indigo-700 dark:bg-indigo-500/20 dark:text-indigo-300",
          Icon: Sparkles,
        };
      default:
        return {
          label: t("将执行", "Run"),
          cls: "bg-emerald-500/12 text-emerald-700 dark:bg-emerald-500/20 dark:text-emerald-300",
          Icon: Play,
        };
    }
  };

  const sourceLabel = (src: ModelConfigSource) => {
    switch (src) {
      case "task":
        return t("任务覆盖", "Task");
      case "orchestrator":
        return t("本次自定义", "Run Override");
      case "profile":
        return t("连接器配置", "Profile");
      case "preset":
        return t("默认预设", "Preset");
      default:
        return t("自动", "Auto");
    }
  };

  const renderDiagnosticCard = (
    d: DiagnosticPreviewItem,
    idx: number,
    showCodeBadge: boolean
  ) => {
    const cls =
      d.severity === "error"
        ? "border-rose-500/30 bg-rose-500/10 text-rose-800 dark:text-rose-200"
        : d.severity === "warning"
        ? "border-amber-500/30 bg-amber-500/10 text-amber-900 dark:text-amber-200"
        : "border-zinc-200/80 bg-zinc-50 text-zinc-700 dark:border-zinc-800 dark:bg-zinc-950/60 dark:text-zinc-300";
    const Icon =
      d.severity === "error"
        ? AlertOctagon
        : d.severity === "warning"
        ? AlertTriangle
        : Info;

    return (
      <div
        key={`${d.code}-${idx}`}
        title={showCodeBadge ? undefined : d.code}
        className={`flex items-start gap-2.5 rounded-xl border px-3 py-2.5 text-xs ${cls}`}
      >
        <Icon className="mt-0.5 h-3.5 w-3.5 shrink-0" />
        <div className="min-w-0 flex-1 space-y-1">
          <div className="flex flex-wrap items-center gap-1.5 leading-snug">
            <span className="font-semibold">{d.friendlyTitle}</span>
            {showCodeBadge && (
              <span className="rounded bg-black/5 px-1.5 py-0.5 font-mono text-[10px] font-medium opacity-75 dark:bg-white/10">
                {d.code}
              </span>
            )}
          </div>
          <p className="leading-relaxed opacity-90">{d.friendlyMessage}</p>
          {d.actionHint && (
            <p className="text-[11px] leading-relaxed opacity-75">{d.actionHint}</p>
          )}
          {d.tasks.length > 0 && (
            <div className="flex flex-wrap items-center gap-1 pt-0.5">
              {d.tasks.map((taskRef) => {
                const isActive = highlightedTaskId === taskRef.id;
                const canJump = taskRef.waveIndex !== null;
                return (
                  <button
                    key={`${d.code}-${idx}-${taskRef.id}`}
                    type="button"
                    disabled={!canJump}
                    onClick={() => canJump && focusLane(taskRef.id)}
                    title={
                      canJump
                        ? t("点击定位并高亮该任务", "Click to locate and highlight task")
                        : taskRef.id
                    }
                    className={`inline-flex items-center gap-1 rounded-md border px-1.5 py-0.5 text-[10px] font-medium transition ${
                      isActive
                        ? "border-indigo-500 bg-indigo-600 text-white"
                        : canJump
                        ? "border-current/20 bg-white/75 hover:bg-white dark:bg-zinc-900/60 dark:hover:bg-zinc-900"
                        : "border-current/15 bg-black/5 opacity-75"
                    }`}
                  >
                    <span className="max-w-[180px] truncate">{taskRef.title}</span>
                    {taskRef.waveIndex !== null && (
                      <span className="font-mono text-[9px] opacity-75">
                        #{taskRef.waveIndex + 1}
                      </span>
                    )}
                  </button>
                );
              })}
            </div>
          )}
        </div>
      </div>
    );
  };

  const renderLaneCard = (laneInfo: ExecutionStackLane) => {
    const lanePreview = lanePreviewByTaskId.get(laneInfo.taskId);
    const title = lanePreview?.title ?? laneInfo.title;
    const fullTitle = laneInfo.task ? resolveReadableTaskTitle(laneInfo.task).fullTitle : title;
    const status = lanePreview?.status ?? laneInfo.effectiveStatus;
    const isHighlighted = highlightedTaskId === laneInfo.taskId;
    const listSep = t("、", ", ");
    const depPreview =
      laneInfo.dependsOn.length > 0
        ? formatTaskRefPreview(laneInfo.dependsOn, listSep)
        : null;
    const unlockPreview =
      laneInfo.unlocks.length > 0
        ? formatTaskRefPreview(laneInfo.unlocks, listSep)
        : null;

    const act = lanePreview ? actionMeta(lanePreview.action) : null;
    const ActionIcon = act?.Icon ?? null;
    const modelTooltip = lanePreview
      ? [
          `${t("引擎", "Provider")}: ${lanePreview.effectiveModel.provider ?? t("自动", "Auto")} (${sourceLabel(lanePreview.effectiveModel.providerSource)})`,
          lanePreview.effectiveModel.model
            ? `${t("模型", "Model")}: ${lanePreview.effectiveModel.model} (${sourceLabel(lanePreview.effectiveModel.modelSource)})`
            : null,
          lanePreview.effectiveModel.effort
            ? `${t("推理强度", "Effort")}: ${lanePreview.effectiveModel.effort} (${sourceLabel(lanePreview.effectiveModel.effortSource)})`
            : null,
          lanePreview.effectiveModel.profileName
            ? `${t("配置", "Profile")}: ${lanePreview.effectiveModel.profileName}`
            : null,
        ]
          .filter(Boolean)
          .join(" | ")
      : undefined;

    const writeScope = lanePreview?.writeScope ?? laneInfo.lane.write_scope;
    const worktreeBranch = lanePreview?.worktreeBranch ?? laneInfo.lane.worktree_branch;

    return (
      <div
        key={laneInfo.taskId}
        ref={(el) => {
          laneRefs.current[laneInfo.taskId] = el;
        }}
        onClick={() => isHighlighted && setHighlightedTaskId(null)}
        className={`flex flex-col justify-between rounded-lg border p-2.5 shadow-2xs transition ${
          isHighlighted
            ? "border-indigo-500 bg-indigo-50/60 ring-2 ring-indigo-500/50 dark:border-indigo-400 dark:bg-indigo-950/35"
            : lanePreview?.action === "skip_done"
            ? "border-zinc-200/70 bg-white/70 opacity-75 dark:border-zinc-800/80 dark:bg-zinc-900/70"
            : "border-zinc-200/80 bg-white hover:border-zinc-300 dark:border-zinc-800 dark:bg-zinc-900 dark:hover:border-zinc-700"
        }`}
      >
        <div>
          {/* Title + Execution Action */}
          <div className="flex items-start justify-between gap-2">
            <div
              title={showTechDetails ? `${fullTitle} (${laneInfo.taskId})` : fullTitle}
              className="min-w-0 text-xs font-medium leading-snug text-zinc-900 dark:text-zinc-100"
            >
              {title}
            </div>
            {act && ActionIcon && lanePreview && (
              <span
                className={`inline-flex shrink-0 items-center gap-1 rounded-md px-1.5 py-0.5 text-[10px] font-medium ${act.cls}`}
              >
                <ActionIcon className="h-2.5 w-2.5 shrink-0" />
                {act.label}
                {lanePreview.willReset && lanePreview.willAutoDecompose && (
                  <span className="opacity-75">{t("·拆解", "·split")}</span>
                )}
              </span>
            )}
          </div>

          {/* Effective Provider / Model / Effort */}
          {lanePreview && (
            <div title={modelTooltip} className="mt-1.5 flex flex-wrap items-center gap-1">
              {lanePreview.effectiveModel.provider ? (
                <ProviderBadge provider={lanePreview.effectiveModel.provider} />
              ) : (
                <span className="inline-flex items-center gap-1 rounded-md bg-zinc-100 px-1.5 py-0.5 text-[10px] text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400">
                  <Bot className="h-2.5 w-2.5" />
                  {t("自动引擎", "Auto")}
                </span>
              )}

              {lanePreview.effectiveModel.model && (
                <span
                  className={`inline-flex max-w-[180px] items-center gap-1 rounded-md px-1.5 py-0.5 font-mono text-[10px] font-medium ${
                    lanePreview.effectiveModel.modelSource === "task"
                      ? "bg-violet-500/12 text-violet-700 dark:text-violet-300"
                      : lanePreview.effectiveModel.modelSource === "orchestrator"
                      ? "bg-indigo-500/12 text-indigo-700 dark:text-indigo-300"
                      : "bg-zinc-100 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300"
                  }`}
                >
                  <Cpu className="h-2.5 w-2.5 shrink-0" />
                  <span className="truncate">{lanePreview.effectiveModel.model}</span>
                </span>
              )}

              {lanePreview.effectiveModel.effort && (
                <span className="rounded-md bg-zinc-100 px-1.5 py-0.5 font-mono text-[9px] uppercase text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400">
                  {lanePreview.effectiveModel.effort}
                </span>
              )}
            </div>
          )}

          {/* High-priority Risk Warning (Always Visible) */}
          {lanePreview?.isSharedLockEmptyScopeRisk && (
            <div
              title={t(
                "共享锁任务未限定写入范围，将串行执行以防冲突",
                "Shared-lock task has no write scope and will run serially to avoid conflicts"
              )}
              className="mt-1.5 inline-flex items-center gap-1 rounded-md border border-amber-500/40 bg-amber-500/12 px-1.5 py-0.5 text-[10px] font-medium text-amber-800 dark:text-amber-200"
            >
              <AlertTriangle className="h-2.5 w-2.5 shrink-0" />
              {t("未限定写入范围（将串行执行）", "Empty write scope (serial lock)")}
            </div>
          )}

          {/* Technical Details (Shown Only When Toggle Enabled) */}
          {showTechDetails && (
            <>
              <div className="mt-2 flex flex-wrap items-center gap-1">
                <TaskStatusPill status={status} />
                <span
                  className={`inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[10px] font-medium ${
                    (lanePreview?.role ?? (laneInfo.isLeaf ? "leaf" : "rollup")) === "leaf"
                      ? "bg-teal-500/10 text-teal-700 dark:text-teal-300"
                      : "bg-violet-500/10 text-violet-700 dark:text-violet-300"
                  }`}
                >
                  <Layers className="h-2.5 w-2.5 shrink-0" />
                  {(lanePreview?.role ?? (laneInfo.isLeaf ? "leaf" : "rollup")) === "leaf"
                    ? t("叶子", "Leaf")
                    : t("汇总", "Rollup")}
                </span>

                <AuthorBadge
                  authorType={
                    lanePreview?.authorType ??
                    laneInfo.lane.created_by_type ??
                    laneInfo.task?.created_by_type
                  }
                />
                {(lanePreview?.requiresHumanConfirmation ??
                  laneInfo.requiresHumanConfirmation) && <HumanConfirmBadge />}
                <IsolationBadge
                  mode={lanePreview?.isolationMode ?? laneInfo.lane.isolation_mode}
                />
              </div>

              {worktreeBranch && (
                <div
                  title={worktreeBranch}
                  className="mt-1.5 flex items-center gap-1 truncate font-mono text-[10px] text-teal-600 dark:text-teal-400"
                >
                  <GitFork className="h-2.5 w-2.5 shrink-0" />
                  <span className="truncate">{worktreeBranch}</span>
                </div>
              )}

              {!lanePreview?.isSharedLockEmptyScopeRisk && writeScope.length > 0 && (
                <div
                  title={writeScope.join(", ")}
                  className="mt-1.5 flex flex-wrap items-center gap-1"
                >
                  {writeScope.slice(0, 2).map((scope) => (
                    <span
                      key={scope}
                      className="max-w-[190px] truncate rounded bg-zinc-100 px-1.5 py-0.5 font-mono text-[10px] text-zinc-600 dark:bg-zinc-800/80 dark:text-zinc-400"
                    >
                      {scope}
                    </span>
                  ))}
                  {writeScope.length > 2 && (
                    <span className="rounded bg-zinc-100 px-1 py-0.5 font-mono text-[9px] text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400">
                      +{writeScope.length - 2}
                    </span>
                  )}
                </div>
              )}
            </>
          )}
        </div>

        {/* Causal Dependencies + Upstream Handoffs & Context Docs (Tech Details Only) */}
        {showTechDetails &&
          (depPreview ||
            unlockPreview ||
            (lanePreview &&
              (lanePreview.upstreamHandoffCount > 0 ||
                lanePreview.totalContextDocCount > 0))) && (
            <div className="mt-2 space-y-1 border-t border-zinc-100 pt-1.5 text-[10px] dark:border-zinc-800/80">
              {depPreview && (
                <div
                  title={`${t("等待前置", "Waits on")}: ${depPreview.tooltip}`}
                  className="flex items-center gap-1 truncate text-zinc-500 dark:text-zinc-400"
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
                  className="flex items-center gap-1 truncate text-indigo-600/90 dark:text-indigo-300/90"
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
              {lanePreview &&
                (lanePreview.upstreamHandoffCount > 0 ||
                  lanePreview.totalContextDocCount > 0) && (
                  <div className="flex flex-wrap items-center gap-2 text-zinc-500 dark:text-zinc-400">
                    {lanePreview.upstreamHandoffCount > 0 && (
                      <span
                        title={lanePreview.upstreamHandoffTitles.join(", ")}
                        className="inline-flex items-center gap-0.5"
                      >
                        <ArrowUpRight className="h-2.5 w-2.5 text-indigo-400" />
                        {t(
                          `上游交接 ${lanePreview.upstreamHandoffCount}`,
                          `${lanePreview.upstreamHandoffCount} handoff${lanePreview.upstreamHandoffCount > 1 ? "s" : ""}`
                        )}
                      </span>
                    )}
                    {lanePreview.totalContextDocCount > 0 && (
                      <span
                        title={t(
                          `置顶 ${lanePreview.pinnedDocCount} · 任务相关 ${lanePreview.scopedDocCount}`,
                          `Pinned ${lanePreview.pinnedDocCount} · Scoped ${lanePreview.scopedDocCount}`
                        )}
                        className="inline-flex items-center gap-0.5"
                      >
                        <FileText className="h-2.5 w-2.5 text-zinc-400" />
                        {t(
                          `文档 ${lanePreview.totalContextDocCount}`,
                          `${lanePreview.totalContextDocCount} doc${lanePreview.totalContextDocCount > 1 ? "s" : ""}`
                        )}
                      </span>
                    )}
                  </div>
                )}
            </div>
          )}
      </div>
    );
  };

  const resettableTasksCount = preview?.resettableTasksCount ?? 0;
  const unexpandedHumanLeavesCount = preview?.unexpandedHumanLeafIds.length ?? 0;
  const blockingErrors = preview?.groupedDiagnostics.blockingErrors ?? [];
  const actionableWarnings = preview?.groupedDiagnostics.actionableWarnings ?? [];
  const backgroundInfos = preview?.groupedDiagnostics.backgroundInfos ?? [];
  const hasCustomCompileOptions = maxParallel.trim().length > 0 || !includePinned;

  const primaryMode: "live" | "mock" = isOfflineDemo ? "mock" : "live";

  return (
    <div
      role="dialog"
      aria-modal="true"
      className="fixed inset-0 z-50 flex items-center justify-center bg-zinc-950/60 p-4 backdrop-blur-xs"
      onClick={onClose}
    >
      <div
        onClick={(e) => e.stopPropagation()}
        className="flex max-h-[90vh] w-full max-w-4xl flex-col rounded-2xl border border-zinc-200 bg-white shadow-2xl dark:border-zinc-800 dark:bg-zinc-900"
      >
        {/* Concise Header: Title, Workspace Name, Entry Task & 1-Line Summary */}
        <div className="rounded-t-2xl border-b border-zinc-200/80 px-5 py-3.5 dark:border-zinc-800/80">
          <div className="flex items-start justify-between gap-3">
            <div className="flex min-w-0 items-start gap-2.5">
              <div className="mt-0.5 flex h-8 w-8 shrink-0 items-center justify-center rounded-lg bg-indigo-500/10 text-indigo-600 dark:text-indigo-400">
                <Workflow className="h-4 w-4" />
              </div>
              <div className="min-w-0 space-y-1">
                <div className="flex flex-wrap items-center gap-2">
                  <h2 className="text-sm font-semibold text-zinc-900 dark:text-zinc-100">
                    {t("确认运行", "Confirm Run")}
                  </h2>
                  {workspaceBadge && (
                    <span
                      title={workspaceBadge.rootPath || workspaceBadge.name}
                      className="inline-flex max-w-xs items-center gap-1 rounded-md border border-zinc-200/80 bg-zinc-50 px-2 py-0.5 text-[11px] font-medium text-zinc-700 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-300"
                    >
                      <FolderGit2 className="h-3 w-3 shrink-0 text-indigo-500" />
                      <span className="truncate">{workspaceBadge.name}</span>
                    </span>
                  )}
                </div>

                <p
                  title={entryTaskIds
                    .map((id) => {
                      const task = taskMap.get(id);
                      return task ? resolveReadableTaskTitle(task).fullTitle : id;
                    })
                    .join(", ")}
                  className="truncate text-xs text-zinc-600 dark:text-zinc-400"
                >
                  {t("入口任务：", "Entry:")}{" "}
                  <span className="font-medium text-zinc-900 dark:text-zinc-100">
                    {preview
                      ? preview.entryTasks.map((item) => item.title).join(", ")
                      : entryTaskIds
                          .map((id) => {
                            const task = taskMap.get(id);
                            return task ? resolveReadableTaskTitle(task).displayTitle : id;
                          })
                          .join(", ")}
                  </span>
                </p>

                {!loading && preview && (
                  <div className="flex flex-wrap items-center gap-1.5 pt-0.5 text-[11px] text-zinc-500 dark:text-zinc-400">
                    <span className="font-medium text-zinc-700 dark:text-zinc-200">
                      {t(
                        `将执行 ${preview.kpis.executeCount} 个任务 · ${preview.kpis.waveCount} 步`,
                        `${preview.kpis.executeCount} task(s) to run · ${preview.kpis.waveCount} step(s)`
                      )}
                    </span>

                    {preview.kpis.skipDoneCount > 0 && (
                      <span className="rounded-md bg-zinc-100 px-1.5 py-0.5 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-400">
                        {t(
                          `跳过已完成 ${preview.kpis.skipDoneCount}`,
                          `${preview.kpis.skipDoneCount} skipped`
                        )}
                      </span>
                    )}

                    {preview.kpis.resetRerunCount > 0 && (
                      <span className="rounded-md bg-amber-500/15 px-1.5 py-0.5 font-medium text-amber-800 dark:bg-amber-500/20 dark:text-amber-300">
                        {t(
                          `重置重跑 ${preview.kpis.resetRerunCount}`,
                          `${preview.kpis.resetRerunCount} reset`
                        )}
                      </span>
                    )}

                    {preview.kpis.autoDecomposeCount > 0 && (
                      <span className="rounded-md bg-indigo-500/12 px-1.5 py-0.5 font-medium text-indigo-700 dark:bg-indigo-500/20 dark:text-indigo-300">
                        {t(
                          `自动拆解 ${preview.kpis.autoDecomposeCount}`,
                          `${preview.kpis.autoDecomposeCount} auto-split`
                        )}
                      </span>
                    )}

                    {blockingErrors.length > 0 && (
                      <span className="inline-flex items-center gap-1 rounded-md bg-rose-500/15 px-1.5 py-0.5 font-medium text-rose-700 dark:text-rose-300">
                        <AlertOctagon className="h-3 w-3" />
                        {t(
                          `${blockingErrors.length} 个错误`,
                          `${blockingErrors.length} error${blockingErrors.length > 1 ? "s" : ""}`
                        )}
                      </span>
                    )}

                    {actionableWarnings.length > 0 && (
                      <span className="inline-flex items-center gap-1 rounded-md bg-amber-500/15 px-1.5 py-0.5 font-medium text-amber-800 dark:text-amber-300">
                        <AlertTriangle className="h-3 w-3" />
                        {t(
                          `${actionableWarnings.length} 个提示`,
                          `${actionableWarnings.length} warning${actionableWarnings.length > 1 ? "s" : ""}`
                        )}
                      </span>
                    )}
                  </div>
                )}
              </div>
            </div>

            <button
              type="button"
              onClick={onClose}
              aria-label={t("关闭", "Close")}
              className="shrink-0 rounded-lg p-1.5 text-zinc-400 transition hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
            >
              <X className="h-4 w-4" />
            </button>
          </div>
        </div>

        {/* Body */}
        <div className="min-h-0 flex-1 space-y-4 overflow-y-auto p-5">
          {loading && (
            <div className="py-12 text-center text-xs text-zinc-500">
              {t("正在整理执行步骤并检查运行条件...", "Preparing execution steps and checking workspace...")}
            </div>
          )}

          {error && (
            <div className="rounded-xl border border-rose-500/30 bg-rose-500/10 p-3 text-xs text-rose-700 dark:text-rose-300">
              {error}
            </div>
          )}

          {!loading && plan && preview && (
            <>
              {/* High-Priority Diagnostics: Blocking Errors & Actionable Warnings Only */}
              {(blockingErrors.length > 0 || actionableWarnings.length > 0) && (
                <div className="space-y-2">
                  {blockingErrors.map((d, idx) =>
                    renderDiagnosticCard(d, idx, showTechDetails)
                  )}
                  {actionableWarnings.map((d, idx) =>
                    renderDiagnosticCard(d, idx, showTechDetails)
                  )}
                </div>
              )}

              {/* Reset Completed/Failed Tasks Prompt (Only when applicable) */}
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
                      {t("重置已完成/异常任务并重新运行", "Reset completed/failed tasks & rerun")}
                    </strong>
                    {" — "}
                    {t(
                      `包含 ${resettableTasksCount} 个已完成、失败或阻塞的任务；勾选后将全部重置并重新执行，否则自动跳过已完成项。`,
                      `${resettableTasksCount} task(s) are already done, failed, or blocked. Check to reset and rerun them instead of skipping.`
                    )}
                  </span>
                </label>
              )}

              {/* Concise 1-Line Auto-Decompose Hint (Only when applicable) */}
              {unexpandedHumanLeavesCount > 0 && (
                <div className="flex items-center gap-2 rounded-xl border border-indigo-500/20 bg-indigo-500/8 px-3.5 py-2 text-xs text-indigo-800 dark:text-indigo-200">
                  <Sparkles className="h-3.5 w-3.5 shrink-0 text-indigo-500" />
                  <span>
                    {t(
                      `含 ${unexpandedHumanLeavesCount} 个未拆解任务：启动时将自动拆分 1 层子任务（≤ 3 个），完成后需人工确认推进。`,
                      `${unexpandedHumanLeavesCount} task(s) have no subtasks yet — agents will auto-split them (≤ 3 subtasks) on launch.`
                    )}
                  </span>
                </div>
              )}

              {/* Natural Top-to-Bottom Execution Steps */}
              <div>
                <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
                  <div className="flex flex-wrap items-center gap-2">
                    <h3 className="text-xs font-semibold text-zinc-700 dark:text-zinc-300">
                      {t("执行步骤", "Execution Steps")}
                    </h3>
                    <span className="text-[11px] text-zinc-400">
                      {t("按顺序从上到下执行 · 同一步内可并行", "Runs top to bottom · Tasks in one step run in parallel")}
                    </span>
                    {highlightedTaskId && (
                      <button
                        type="button"
                        onClick={() => setHighlightedTaskId(null)}
                        className="rounded-md bg-indigo-500/10 px-2 py-0.5 text-[10px] font-medium text-indigo-600 transition hover:bg-indigo-500/20 dark:text-indigo-300"
                      >
                        {t("清除高亮", "Clear highlight")}
                      </button>
                    )}
                  </div>

                  <label className="inline-flex cursor-pointer items-center gap-1.5 text-[11px] text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200">
                    <input
                      type="checkbox"
                      checked={showTechDetails}
                      onChange={(e) => setShowTechDetails(e.target.checked)}
                      className="accent-indigo-600"
                    />
                    {t("显示技术细节", "Show technical details")}
                  </label>
                </div>

                {orderedStackFrames.length === 0 ? (
                  <div className="rounded-xl border border-dashed border-zinc-200 py-10 text-center text-xs text-zinc-500 dark:border-zinc-800">
                    {t(
                      "存在阻塞错误，请先按上方提示调整任务后再运行。",
                      "No runnable steps available. Resolve the blocking error(s) above first."
                    )}
                  </div>
                ) : (
                  <div className="space-y-0">
                    {orderedStackFrames.map((frame: ExecutionStackFrame, visualIdx: number) => {
                      const nextFrame =
                        visualIdx < orderedStackFrames.length - 1
                          ? orderedStackFrames[visualIdx + 1]
                          : null;
                      const barrierBetween = nextFrame?.isSerialBarrier ? nextFrame : null;
                      const barrierReasonText = barrierBetween
                        ? wavePreviewByIndex.get(barrierBetween.waveIndex)?.barrierReason ??
                          barrierBetween.formattedBarrierReason
                        : null;
                      const gridCls =
                        frame.lanes.length <= 1
                          ? "grid-cols-1"
                          : frame.lanes.length === 2
                          ? "grid-cols-1 sm:grid-cols-2"
                          : "grid-cols-1 sm:grid-cols-2 lg:grid-cols-3";

                      return (
                        <div key={frame.waveIndex}>
                          <div className="flex items-stretch gap-3">
                            {/* Left Vertical Step Number Spine */}
                            <div className="flex w-7 shrink-0 flex-col items-center">
                              <div
                                className={`w-px flex-none ${
                                  visualIdx === 0
                                    ? "h-3 bg-transparent"
                                    : "h-3 bg-zinc-200 dark:bg-zinc-800"
                                }`}
                              />
                              <div
                                className={`flex h-6 w-6 shrink-0 items-center justify-center rounded-full border font-mono text-[11px] font-semibold ${
                                  frame.isSerialBarrier
                                    ? "border-amber-500/50 bg-amber-500/15 text-amber-800 dark:border-amber-400/45 dark:bg-amber-500/20 dark:text-amber-200"
                                    : visualIdx === 0
                                    ? "border-indigo-500/50 bg-indigo-600 text-white dark:border-indigo-400/50 dark:bg-indigo-500"
                                    : "border-zinc-300 bg-white text-zinc-700 dark:border-zinc-700 dark:bg-zinc-900 dark:text-zinc-200"
                                }`}
                              >
                                {frame.stepNumber}
                              </div>
                              <div
                                className={`w-px flex-1 ${
                                  nextFrame
                                    ? "bg-zinc-200 dark:bg-zinc-800"
                                    : "bg-transparent"
                                }`}
                              />
                            </div>

                            {/* Step Container */}
                            <div
                              className={`min-w-0 flex-1 rounded-xl border p-3 transition ${
                                frame.isSerialBarrier
                                  ? "border-amber-400/50 bg-amber-50/30 dark:border-amber-500/35 dark:bg-amber-950/15"
                                  : "border-zinc-200/80 bg-zinc-50/60 dark:border-zinc-800 dark:bg-zinc-950/50"
                              }`}
                            >
                              <div className="mb-2 flex flex-wrap items-center justify-between gap-2">
                                <div className="flex flex-wrap items-center gap-1.5">
                                  <span className="text-xs font-semibold text-zinc-900 dark:text-zinc-100">
                                    {t(`第 ${frame.stepNumber} 步`, `Step ${frame.stepNumber}`)}
                                  </span>
                                  {frame.parallelCount > 1 && (
                                    <span className="rounded-full bg-sky-500/10 px-2 py-0.5 text-[10px] font-medium text-sky-700 dark:bg-sky-500/15 dark:text-sky-300">
                                      {t(`${frame.parallelCount} 项并行`, `${frame.parallelCount} parallel`)}
                                    </span>
                                  )}
                                  {frame.isSerialBarrier && (
                                    <span className="inline-flex items-center gap-1 rounded-full bg-amber-500/15 px-2 py-0.5 text-[10px] font-medium text-amber-800 dark:bg-amber-500/20 dark:text-amber-300">
                                      <ShieldAlert className="h-3 w-3" />
                                      {t("串行等待", "Serial wait")}
                                    </span>
                                  )}
                                </div>

                                {showTechDetails && frame.requiresHumanGate && (
                                  <span className="inline-flex items-center gap-1 rounded-full bg-amber-500/12 px-2 py-0.5 text-[10px] font-medium text-amber-700 dark:bg-amber-500/20 dark:text-amber-300">
                                    <ShieldCheck className="h-3 w-3" />
                                    {t("含人工验收", "Human gate")}
                                  </span>
                                )}
                              </div>

                              <div className={`grid gap-2 ${gridCls}`}>
                                {frame.lanes.map((laneInfo) => renderLaneCard(laneInfo))}
                              </div>
                            </div>
                          </div>

                          {/* Inter-Step Connector: Only show banner for serial barriers */}
                          {nextFrame && (
                            <div className="flex items-stretch gap-3">
                              <div className="flex w-7 shrink-0 justify-center">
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
                                    {t("串行等待", "Serial Wait")}
                                  </span>
                                  <span className="min-w-0 flex-1 leading-snug">
                                    {barrierReasonText ??
                                      t(
                                        "存在写入范围冲突或并发上限约束，将等待上一步完成后再继续。",
                                        "Write scope overlap or max-parallel cap; waits for the previous step to finish."
                                      )}
                                  </span>
                                </div>
                              ) : (
                                <div className="h-3 flex-1" />
                              )}
                            </div>
                          )}
                        </div>
                      );
                    })}
                  </div>
                )}
              </div>

              {/* Single Collapsed Accordion: Advanced Settings & Technical / Compiler Details */}
              <details className="group rounded-xl border border-zinc-200/80 dark:border-zinc-800">
                <summary className="flex cursor-pointer list-none items-center justify-between gap-2 px-3.5 py-2.5 text-xs font-medium text-zinc-600 hover:text-zinc-900 dark:text-zinc-400 dark:hover:text-zinc-200">
                  <span className="inline-flex flex-wrap items-center gap-2">
                    <SlidersHorizontal className="h-3.5 w-3.5 text-zinc-400" />
                    <span>{t("高级设置与编译详情", "Advanced Settings & Technical Details")}</span>
                    {hasCustomCompileOptions && (
                      <span className="rounded-md bg-indigo-500/12 px-1.5 py-0.5 text-[10px] font-medium text-indigo-700 dark:text-indigo-300">
                        {t("已调整选项", "Customized")}
                      </span>
                    )}
                    <span className="text-[11px] font-normal text-zinc-400">
                      {t(
                        `并发/上下文 · ${backgroundInfos.length} 说明 · ${preview.kpis.contextDocCount} 文档 · ${preview.channels.length} 频道`,
                        `Limits · ${backgroundInfos.length} notes · ${preview.kpis.contextDocCount} docs · ${preview.channels.length} channels`
                      )}
                    </span>
                  </span>
                  <ChevronDown className="h-3.5 w-3.5 shrink-0 text-zinc-400 transition group-open:rotate-180" />
                </summary>

                <div className="divide-y divide-zinc-200/80 border-t border-zinc-200/80 dark:divide-zinc-800 dark:border-zinc-800">
                  {/* Compilation & Concurrency Controls + Plan Hash */}
                  <div className="flex flex-wrap items-center justify-between gap-3 bg-zinc-50/70 px-3.5 py-3 text-xs dark:bg-zinc-950/50">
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
                          className="w-16 rounded-md border border-zinc-200 bg-white px-2 py-0.5 font-mono text-[11px] outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
                        />
                      </label>
                      <label className="flex cursor-pointer items-center gap-1.5 text-[11px] text-zinc-600 dark:text-zinc-300">
                        <input
                          type="checkbox"
                          checked={includePinned}
                          onChange={(e) => setIncludePinned(e.target.checked)}
                          className="accent-indigo-600"
                        />
                        {t("注入置顶上下文", "Include pinned context")}
                      </label>
                    </div>
                    <span className="font-mono text-[10px] text-zinc-400">
                      plan_hash: {plan.plan_hash}
                    </span>
                  </div>

                  {/* Background Info Diagnostics */}
                  {backgroundInfos.length > 0 && (
                    <div className="space-y-2 p-3.5">
                      <div className="flex items-center gap-1.5 text-[11px] font-semibold text-zinc-600 dark:text-zinc-300">
                        <Info className="h-3.5 w-3.5 text-zinc-400" />
                        {t(
                          `常规编译说明 (${backgroundInfos.length})`,
                          `Routine Plan Notes (${backgroundInfos.length})`
                        )}
                      </div>
                      <div className="space-y-2">
                        {backgroundInfos.map((d, idx) => renderDiagnosticCard(d, idx, true))}
                      </div>
                    </div>
                  )}

                  {/* Context Injection Plan */}
                  {preview.contextPlanRows.length > 0 && (
                    <div>
                      <div className="flex items-center gap-1.5 bg-zinc-50/60 px-3.5 py-2 text-[11px] font-semibold text-zinc-600 dark:bg-zinc-950/40 dark:text-zinc-300">
                        <FileText className="h-3.5 w-3.5 text-indigo-500" />
                        {t(
                          `上下文注入计划 (${preview.contextPlanRows.length} 任务 · ${preview.kpis.contextDocCount} 文档)`,
                          `Context Injection Plan (${preview.contextPlanRows.length} tasks · ${preview.kpis.contextDocCount} docs)`
                        )}
                      </div>
                      <div className="overflow-x-auto">
                        <table className="w-full text-left text-xs">
                          <thead className="bg-zinc-50 text-[11px] text-zinc-500 dark:bg-zinc-950 dark:text-zinc-400">
                            <tr>
                              <th className="px-3.5 py-2 font-medium">{t("任务", "Task")}</th>
                              <th className="px-3.5 py-2 font-medium">{t("置顶文档", "Pinned Docs")}</th>
                              <th className="px-3.5 py-2 font-medium">{t("相关文档", "Scoped Docs")}</th>
                              <th className="px-3.5 py-2 font-medium">{t("上游交接", "Upstream Handoffs")}</th>
                            </tr>
                          </thead>
                          <tbody className="divide-y divide-zinc-200/70 dark:divide-zinc-800">
                            {preview.contextPlanRows.map((row) => (
                              <tr key={row.taskId}>
                                <td className="px-3.5 py-2 font-medium text-zinc-900 dark:text-zinc-100">
                                  <button
                                    type="button"
                                    onClick={() => focusLane(row.taskId)}
                                    className="text-left hover:text-indigo-600 hover:underline dark:hover:text-indigo-400"
                                  >
                                    {row.taskTitle}
                                  </button>
                                </td>
                                <td className="px-3.5 py-2">
                                  {row.pinnedDocs.length === 0 ? (
                                    <span className="text-[11px] text-zinc-400">{t("无", "None")}</span>
                                  ) : (
                                    <div className="flex flex-wrap gap-1">
                                      {row.pinnedDocs.map((doc) => (
                                        <span
                                          key={doc.id}
                                          title={doc.slug}
                                          className="rounded bg-amber-500/10 px-1.5 py-0.5 text-[10px] font-medium text-amber-800 dark:text-amber-300"
                                        >
                                          {doc.title}
                                        </span>
                                      ))}
                                    </div>
                                  )}
                                </td>
                                <td className="px-3.5 py-2">
                                  {row.scopedDocs.length === 0 ? (
                                    <span className="text-[11px] text-zinc-400">{t("无", "None")}</span>
                                  ) : (
                                    <div className="flex flex-wrap gap-1">
                                      {row.scopedDocs.map((doc) => (
                                        <span
                                          key={doc.id}
                                          title={doc.slug}
                                          className="rounded bg-zinc-100 px-1.5 py-0.5 text-[10px] text-zinc-700 dark:bg-zinc-800 dark:text-zinc-300"
                                        >
                                          {doc.title}
                                        </span>
                                      ))}
                                    </div>
                                  )}
                                </td>
                                <td className="px-3.5 py-2">
                                  {row.upstreamHandoffs.length === 0 ? (
                                    <span className="text-[11px] text-zinc-400">{t("无", "None")}</span>
                                  ) : (
                                    <div className="flex flex-wrap gap-1">
                                      {row.upstreamHandoffs.map((up) => (
                                        <button
                                          key={up.id}
                                          type="button"
                                          onClick={() => up.waveIndex !== null && focusLane(up.id)}
                                          className="rounded bg-indigo-500/10 px-1.5 py-0.5 text-[10px] font-medium text-indigo-700 transition hover:bg-indigo-500/20 dark:text-indigo-300"
                                        >
                                          {up.title}
                                        </button>
                                      ))}
                                    </div>
                                  )}
                                </td>
                              </tr>
                            ))}
                          </tbody>
                        </table>
                      </div>
                    </div>
                  )}

                  {/* Visibility Matrix & Channel Budgets */}
                  {(preview.channels.length > 0 || preview.visibilityRows.length > 0) && (
                    <div>
                      <div className="flex items-center gap-1.5 bg-zinc-50/60 px-3.5 py-2 text-[11px] font-semibold text-zinc-600 dark:bg-zinc-950/40 dark:text-zinc-300">
                        <MessageSquare className="h-3.5 w-3.5 text-indigo-500" />
                        {t(
                          `可见性与频道预算 (${preview.channels.length} 频道 · ${preview.visibilityRows.length} 节点)`,
                          `Visibility & Channel Budgets (${preview.channels.length} channels · ${preview.visibilityRows.length} tasks)`
                        )}
                      </div>

                      {preview.channels.length > 0 && (
                        <div className="grid gap-2 p-3.5 sm:grid-cols-2">
                          {preview.channels.map((ch) => (
                            <div
                              key={ch.rawName}
                              className="rounded-lg border border-zinc-200/80 bg-zinc-50/70 p-2.5 text-xs dark:border-zinc-800 dark:bg-zinc-950/60"
                            >
                              <div className="flex items-start justify-between gap-2">
                                <span
                                  title={ch.rawName}
                                  className="min-w-0 truncate font-medium text-zinc-900 dark:text-zinc-100"
                                >
                                  {ch.displayName}
                                </span>
                                <span className="shrink-0 rounded-full bg-indigo-500/10 px-2 py-0.5 font-mono text-[10px] font-medium text-indigo-700 dark:text-indigo-300">
                                  {t(`预算 ${ch.messageBudget}`, `Budget ${ch.messageBudget}`)}
                                </span>
                              </div>
                              <p className="mt-1 text-[11px] text-zinc-500 dark:text-zinc-400">
                                {ch.topic}
                              </p>
                              {ch.participants.length > 0 && (
                                <div className="mt-1.5 flex flex-wrap gap-1">
                                  {ch.participants.map((p) => (
                                    <span
                                      key={`${ch.rawName}-${p.id}`}
                                      className="rounded bg-white px-1.5 py-0.5 text-[10px] text-zinc-600 shadow-2xs dark:bg-zinc-900 dark:text-zinc-300"
                                    >
                                      {p.title}
                                    </span>
                                  ))}
                                </div>
                              )}
                            </div>
                          ))}
                        </div>
                      )}

                      {preview.visibilityRows.length > 0 && (
                        <div className="overflow-x-auto border-t border-zinc-200/70 dark:border-zinc-800">
                          <table className="w-full text-left text-xs">
                            <thead className="bg-zinc-50 text-[11px] text-zinc-500 dark:bg-zinc-950 dark:text-zinc-400">
                              <tr>
                                <th className="px-3.5 py-2 font-medium">{t("任务", "Task")}</th>
                                <th className="px-3.5 py-2 font-medium">{t("发现模式", "Mode")}</th>
                                <th className="px-3.5 py-2 font-medium">{t("可见同伴", "Visible Peers")}</th>
                                <th className="px-3.5 py-2 font-medium">{t("可见频道", "Visible Channels")}</th>
                              </tr>
                            </thead>
                            <tbody className="divide-y divide-zinc-200/70 dark:divide-zinc-800">
                              {preview.visibilityRows.map((vis) => (
                                <tr key={vis.taskId}>
                                  <td className="px-3.5 py-2 font-medium text-zinc-900 dark:text-zinc-100">
                                    <button
                                      type="button"
                                      onClick={() => focusLane(vis.taskId)}
                                      className="text-left hover:text-indigo-600 hover:underline dark:hover:text-indigo-400"
                                    >
                                      {vis.taskTitle}
                                    </button>
                                  </td>
                                  <td className="px-3.5 py-2 text-[11px] text-zinc-600 dark:text-zinc-400">
                                    {discoveryModeLabel(vis.discoveryMode)}
                                  </td>
                                  <td className="px-3.5 py-2 text-[11px] text-zinc-500 dark:text-zinc-400">
                                    {vis.visiblePeers.length === 0
                                      ? t("无", "None")
                                      : vis.visiblePeers.map((peer) => peer.title).join(", ")}
                                  </td>
                                  <td className="px-3.5 py-2">
                                    <div className="flex flex-wrap gap-1">
                                      {vis.visibleChannels.map((ch) => (
                                        <span
                                          key={`${vis.taskId}-${ch.rawName}`}
                                          title={ch.rawName}
                                          className="rounded bg-zinc-100 px-1.5 py-0.5 text-[10px] text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300"
                                        >
                                          {ch.displayName}
                                        </span>
                                      ))}
                                    </div>
                                  </td>
                                </tr>
                              ))}
                            </tbody>
                          </table>
                        </div>
                      )}
                    </div>
                  )}
                </div>
              </details>
            </>
          )}
        </div>

        {/* Collapsible 1-Line Default Model Bar */}
        <div className="border-t border-zinc-200/80 bg-zinc-50/50 px-5 py-2.5 text-xs dark:border-zinc-800/80 dark:bg-zinc-950/40">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex min-w-0 items-center gap-1.5 text-[11px]">
              <Cpu className="h-3.5 w-3.5 shrink-0 text-zinc-400" />
              <span className="shrink-0 text-zinc-500 dark:text-zinc-400">
                {t("默认模型：", "Default Model:")}
              </span>
              <span
                className={`truncate font-medium ${
                  defaultModelSummary.isCustomOverride
                    ? "text-indigo-700 dark:text-indigo-300"
                    : "text-zinc-800 dark:text-zinc-200"
                }`}
              >
                {defaultModelSummary.label}
              </span>
            </div>

            <div className="flex shrink-0 items-center gap-2">
              {defaultModelSummary.isCustomOverride && (
                <button
                  type="button"
                  onClick={() => {
                    setDefaultProvider("");
                    setDefaultModel("");
                    setDefaultEffort("");
                  }}
                  className="text-[11px] text-zinc-500 transition hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
                >
                  {t("恢复默认", "Reset")}
                </button>
              )}
              <button
                type="button"
                aria-expanded={showModelPicker}
                onClick={() => setShowModelPicker((v) => !v)}
                className={`inline-flex items-center gap-1 rounded-md border px-2 py-1 text-[11px] font-medium transition ${
                  showModelPicker
                    ? "border-indigo-500/40 bg-indigo-500/10 text-indigo-700 dark:text-indigo-300"
                    : "border-zinc-200 bg-white text-zinc-600 hover:bg-zinc-50 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-300 dark:hover:bg-zinc-800"
                }`}
              >
                {t("自定义模型", "Customize Model")}
                <ChevronDown
                  className={`h-3 w-3 transition ${showModelPicker ? "rotate-180" : ""}`}
                />
              </button>
            </div>
          </div>

          {showModelPicker && (
            <div className="mt-2.5 space-y-2 border-t border-zinc-200/70 pt-2.5 dark:border-zinc-800/70">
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

              <ModelTierCorrespondenceHint
                provider={defaultProvider}
                selectedModel={defaultModel}
                onSelectModel={setDefaultModel}
                compact
              />
            </div>
          )}
        </div>

        {/* Footer: Single Primary Start Button + Secondary Modes Menu */}
        <div className="flex flex-wrap items-center justify-between gap-3 rounded-b-2xl border-t border-zinc-200/80 bg-zinc-50/70 px-5 py-3 dark:border-zinc-800/80 dark:bg-zinc-950/60">
          <div className="flex items-center gap-1.5 text-xs text-zinc-500 dark:text-zinc-400">
            {loading ? (
              <>
                <span className="h-2 w-2 animate-pulse rounded-full bg-indigo-500" />
                <span>{t("正在准备运行计划...", "Preparing run plan...")}</span>
              </>
            ) : plan && !plan.has_errors ? (
              <>
                <CheckCircle2 className="h-3.5 w-3.5 text-emerald-500" />
                <span>
                  {isOfflineDemo
                    ? t("离线演示模式，点击将模拟演练流程", "Offline demo mode — runs a local simulation")
                    : t("已就绪，可开始运行", "Ready to run")}
                </span>
              </>
            ) : (
              <>
                <AlertOctagon className="h-3.5 w-3.5 text-rose-500" />
                <span>{t("请先处理上方阻塞错误", "Resolve blocking errors before running")}</span>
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

            <div ref={moreMenuRef} className="relative">
              <button
                type="button"
                disabled={!plan || plan.has_errors || starting}
                aria-haspopup="menu"
                aria-expanded={showMoreModes}
                onClick={() => setShowMoreModes((v) => !v)}
                className="inline-flex items-center gap-1 rounded-lg border border-zinc-200 bg-white px-3 py-1.5 text-xs font-medium text-zinc-700 transition hover:bg-zinc-50 disabled:opacity-40 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200 dark:hover:bg-zinc-800"
              >
                {t("更多启动方式", "More Options")}
                <ChevronDown
                  className={`h-3.5 w-3.5 text-zinc-400 transition ${showMoreModes ? "rotate-180" : ""}`}
                />
              </button>

              {showMoreModes && (
                <div
                  role="menu"
                  className="absolute right-0 bottom-full z-40 mb-2 w-72 rounded-xl border border-zinc-200 bg-white p-1.5 shadow-xl dark:border-zinc-800 dark:bg-zinc-900"
                >
                  <button
                    type="button"
                    role="menuitem"
                    disabled={!plan || plan.has_errors || starting}
                    onClick={() => void handleStart("pull")}
                    className="flex w-full items-start gap-2.5 rounded-lg px-2.5 py-2 text-left transition hover:bg-zinc-100 disabled:opacity-40 dark:hover:bg-zinc-800"
                  >
                    <Play className="mt-0.5 h-3.5 w-3.5 shrink-0 text-zinc-500" />
                    <span className="min-w-0">
                      <span className="block text-xs font-medium text-zinc-900 dark:text-zinc-100">
                        {t("仅入队", "Queue Only")}
                      </span>
                      <span className="mt-0.5 block text-[11px] leading-snug text-zinc-500 dark:text-zinc-400">
                        {t(
                          "仅创建任务队列，等待外部 MCP 智能体手动认领。",
                          "Create the task queue without auto-launching; external MCP agents claim tasks manually."
                        )}
                      </span>
                    </span>
                  </button>

                  <button
                    type="button"
                    role="menuitem"
                    disabled={!plan || plan.has_errors || starting}
                    onClick={() => void handleStart("mock")}
                    className="flex w-full items-start gap-2.5 rounded-lg px-2.5 py-2 text-left transition hover:bg-zinc-100 disabled:opacity-40 dark:hover:bg-zinc-800"
                  >
                    <Bot className="mt-0.5 h-3.5 w-3.5 shrink-0 text-zinc-500" />
                    <span className="min-w-0">
                      <span className="block text-xs font-medium text-zinc-900 dark:text-zinc-100">
                        {t("模拟运行", "Demo Run")}
                      </span>
                      <span className="mt-0.5 block text-[11px] leading-snug text-zinc-500 dark:text-zinc-400">
                        {t(
                          "仅用 Mock 演练流程，不调用真实智能体或修改代码。",
                          "Dry-run with mock agents to preview workflow flow without real execution."
                        )}
                      </span>
                    </span>
                  </button>
                </div>
              )}
            </div>

            <button
              type="button"
              disabled={!plan || plan.has_errors || starting}
              onClick={() => void handleStart(primaryMode)}
              className="inline-flex items-center gap-1.5 rounded-lg bg-indigo-600 px-4 py-1.5 text-xs font-medium text-white shadow-xs transition hover:bg-indigo-500 disabled:opacity-40"
            >
              {isOfflineDemo ? (
                <Bot className="h-3.5 w-3.5" />
              ) : (
                <Play className="h-3.5 w-3.5 fill-current" />
              )}
              {starting
                ? t("启动中...", "Starting...")
                : isOfflineDemo
                ? t("开始模拟运行", "Start Demo Run")
                : t("开始运行", "Start Run")}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
