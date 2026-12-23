import { useEffect, useMemo, useRef, useState } from "react";
import {
  AlertOctagon,
  AlertTriangle,
  ArrowRight,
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
  ListOrdered,
  MessageSquare,
  Play,
  RotateCcw,
  ShieldCheck,
  SkipForward,
  SlidersHorizontal,
  Sparkles,
  Workflow,
  X,
  Zap,
} from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { AgentProvider, CompiledPlan, ExecutionMode, ReasoningEffort, RunMode } from "../../types";
import { normalizeExecutionMode, normalizeRunMode } from "../../utils/runMode";
import {
  buildCompiledPlanPreview,
  formatTaskRefPreview,
  summarizeDefaultModelConfig,
  type DiagnosticPreviewItem,
  type ModelConfigSource,
  type TaskExecutionAction,
  type TaskPreviewItem,
} from "../../utils/compiledPlanPreview";
import { findProviderPreset, mergeProviderPresets } from "../../utils/modelPresets";
import { extractTaskSchedule } from "../../utils/taskSchedule";
import { resolveReadableTaskTitle } from "../../utils/taskTitle";
import { ModelSelector, ModelTierCorrespondenceHint } from "../shared/ModelSelector";
import { PriorityBadge } from "../shared/PriorityBadge";
import {
  AuthorBadge,
  HumanConfirmBadge,
  IsolationBadge,
  ProviderBadge,
  TaskStatusPill,
} from "../shared/StatusBadges";
import { ScheduleBadge } from "../shared/TaskScheduleEditor";

interface RunConfirmModalProps {
  store: LokiroStore;
  entryTaskIds: string[];
  onClose: () => void;
}

export function RunConfirmModal({
  store,
  entryTaskIds,
  onClose,
}: RunConfirmModalProps) {
  const { t, locale, discoveryModeLabel } = useI18n();
  const [includePinned, setIncludePinned] = useState(true);
  const [resetDoneTasks, setResetDoneTasks] = useState(false);
  const [resetTouched, setResetTouched] = useState(false);
  const [showTechDetails, setShowTechDetails] = useState(false);
  const [showModelPicker, setShowModelPicker] = useState(false);
  const [showMoreModes, setShowMoreModes] = useState(false);
  const [defaultProvider, setDefaultProvider] = useState<AgentProvider | "">("");
  const [defaultModel, setDefaultModel] = useState<string>("");
  const [defaultEffort, setDefaultEffort] = useState<ReasoningEffort | "">("");
  const [runMode, setRunMode] = useState<RunMode>(() =>
    normalizeRunMode(store.activeWorkspace?.default_run_mode)
  );
  const [executionMode, setExecutionMode] = useState<ExecutionMode>(() =>
    normalizeExecutionMode(store.activeWorkspace?.default_execution_mode)
  );
  const [loading, setLoading] = useState(true);
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [plan, setPlan] = useState<CompiledPlan | null>(null);
  const [highlightedTaskId, setHighlightedTaskId] = useState<string | null>(null);

  const taskRefs = useRef<Record<string, HTMLDivElement | null>>({});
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
  const antigravityPreset = useMemo(
    () => findProviderPreset(presets, "antigravity"),
    [presets]
  );

  useEffect(() => {
    if (store.backendMode !== "live") return;
    void store.refreshAntigravityModels({ silent: true });
  }, [store.backendMode, store.refreshAntigravityModels]);

  useEffect(() => {
    if (!showModelPicker || store.backendMode !== "live") return;
    void store.refreshAntigravityModels({ silent: true });
  }, [showModelPicker, store.backendMode, store.refreshAntigravityModels]);

  const runCompile = async (nextPinned = includePinned) => {
    setLoading(true);
    setError(null);
    try {
      const compiled = await store.compileWorkflow({
        entry_task_ids: entryTaskIds,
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
        if (showModelPicker) {
          e.preventDefault();
          setShowModelPicker(false);
          return;
        }
        e.preventDefault();
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [onClose, showMoreModes, showModelPicker]);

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
      edges: store.edges,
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
      runMode,
      executionMode,
      locale,
    });
  }, [
    plan,
    store.tasks,
    store.edges,
    store.docs,
    store.workspaces,
    store.activeWorkspace,
    store.connectors?.profiles,
    presets,
    resetDoneTasks,
    defaultProvider,
    defaultModel,
    defaultEffort,
    runMode,
    executionMode,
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
    [store.connectors?.profiles, presets, defaultProvider, defaultModel, defaultEffort, locale]
  );

  const defaultModelSummary = preview?.defaultModelSummary ?? fallbackModelSummary;

  const leafTasks = useMemo(
    () => (preview?.tasks ?? []).filter((item) => item.role === "leaf"),
    [preview]
  );
  const rollupTasks = useMemo(
    () => (preview?.tasks ?? []).filter((item) => item.role === "rollup"),
    [preview]
  );

  const overlappingActiveRuns = useMemo(() => {
    const scopeIds = new Set(plan ? plan.included_task_ids : entryTaskIds);
    if (scopeIds.size === 0) return [];
    return store.runs.filter((r) => {
      if (r.status !== "running" && r.status !== "waiting_approval" && r.status !== "paused") {
        return false;
      }
      const runTaskIds = r.compiled_plan.included_task_ids?.length
        ? r.compiled_plan.included_task_ids
        : r.compiled_plan.entry_task_ids ?? [];
      return runTaskIds.some((tid) => scopeIds.has(tid));
    });
  }, [entryTaskIds, plan, store.runs]);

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

  const focusTask = (taskId: string) => {
    setHighlightedTaskId((prev) => (prev === taskId ? null : taskId));
    const el = taskRefs.current[taskId];
    if (el) {
      el.scrollIntoView({ behavior: "smooth", block: "nearest", inline: "center" });
    }
  };

  const handleStart = async (mode: "pull" | "mock" | "live") => {
    if (!plan || plan.has_errors) return;
    setShowMoreModes(false);
    setStarting(true);
    try {
      await store.startWorkflowRun({
        entry_task_ids: entryTaskIds,
        include_pinned_context: includePinned,
        triggered_by: "human_director",
        dispatch_mock_agents: mode === "mock",
        dispatch_live_agents: mode === "live",
        reset_done_tasks: resetDoneTasks,
        resume_from_checkpoint: !resetDoneTasks,
        supersede_active_runs: true,
        run_mode: runMode,
        execution_mode: executionMode,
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

  const actionMeta = (action: TaskExecutionAction) => {
    switch (action) {
      case "skip_done":
        return {
          label: t("已完成跳过", "Skip Done"),
          cls: "bg-zinc-100 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-400",
          Icon: SkipForward,
        };
      case "resume_checkpoint":
        return {
          label: t("续跑断点", "Resume"),
          cls: "bg-sky-500/15 text-sky-800 dark:bg-sky-500/20 dark:text-sky-300",
          Icon: RotateCcw,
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
          {d.actionHint && <p className="text-[11px] leading-relaxed opacity-75">{d.actionHint}</p>}
          {d.tasks.length > 0 && (
            <div className="flex flex-wrap items-center gap-1 pt-0.5">
              {d.tasks.map((taskRef) => {
                const isActive = highlightedTaskId === taskRef.id;
                const canJump = taskRef.orderIndex !== null;
                return (
                  <button
                    key={`${d.code}-${idx}-${taskRef.id}`}
                    type="button"
                    disabled={!canJump}
                    onClick={() => canJump && focusTask(taskRef.id)}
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
                    {taskRef.orderIndex !== null && (
                      <span className="font-mono text-[9px] opacity-75">
                        #{taskRef.orderIndex + 1}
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

  const renderTaskCard = (item: TaskPreviewItem) => {
    const taskNode = taskMap.get(item.taskId);
    const fullTitle = taskNode ? resolveReadableTaskTitle(taskNode).fullTitle : item.title;
    const taskSchedule = extractTaskSchedule(taskNode, store.schedulesByTaskId);
    const isHighlighted = highlightedTaskId === item.taskId;
    const listSep = t("、", ", ");
    const depPreview =
      item.dependsOn.length > 0 ? formatTaskRefPreview(item.dependsOn, listSep) : null;
    const unlockPreview =
      item.unlocks.length > 0 ? formatTaskRefPreview(item.unlocks, listSep) : null;

    const act = actionMeta(item.action);
    const ActionIcon = act.Icon;
    const modelTooltip = [
      `${t("引擎", "Provider")}: ${item.effectiveModel.provider ?? t("自动", "Auto")} (${sourceLabel(
        item.effectiveModel.providerSource
      )})`,
      item.effectiveModel.model
        ? `${t("模型", "Model")}: ${item.effectiveModel.model} (${sourceLabel(
            item.effectiveModel.modelSource
          )})`
        : null,
      item.effectiveModel.effort
        ? `${t("推理强度", "Effort")}: ${item.effectiveModel.effort} (${sourceLabel(
            item.effectiveModel.effortSource
          )})`
        : null,
      item.effectiveModel.profileName
        ? `${t("配置", "Profile")}: ${item.effectiveModel.profileName}`
        : null,
    ]
      .filter(Boolean)
      .join(" | ");

    return (
      <div
        key={item.taskId}
        ref={(el) => {
          taskRefs.current[item.taskId] = el;
        }}
        onClick={() => isHighlighted && setHighlightedTaskId(null)}
        className={`flex flex-col justify-between rounded-xl border p-3 shadow-2xs transition ${
          isHighlighted
            ? "border-indigo-500 bg-indigo-50/60 ring-2 ring-indigo-500/50 dark:border-indigo-400 dark:bg-indigo-950/35"
            : item.action === "skip_done"
            ? "border-zinc-200/70 bg-white/70 opacity-75 dark:border-zinc-800/80 dark:bg-zinc-900/70"
            : "border-zinc-200/80 bg-white hover:border-zinc-300 dark:border-zinc-800 dark:bg-zinc-900 dark:hover:border-zinc-700"
        }`}
      >
        <div>
          {/* Title + Role + Execution Action */}
          <div className="flex items-start justify-between gap-2">
            <div className="min-w-0">
              <div
                title={showTechDetails ? `${fullTitle} (${item.taskId})` : fullTitle}
                className="flex items-center gap-1.5 text-xs font-medium leading-snug text-zinc-900 dark:text-zinc-100"
              >
                <span
                  className={`shrink-0 font-mono text-[10px] ${
                    preview?.executionMode.isSequentialSingleWindow && item.sequentialPosition !== null
                      ? "rounded bg-indigo-500/15 px-1.5 py-0.25 font-semibold text-indigo-700 dark:bg-indigo-500/25 dark:text-indigo-200"
                      : "text-zinc-400"
                  }`}
                >
                  #{preview?.executionMode.isSequentialSingleWindow && item.sequentialPosition !== null ? item.sequentialPosition : item.orderIndex + 1}
                </span>
                <PriorityBadge level={item.priorityLevel} compact />
                <span className="truncate">{item.title}</span>
              </div>
            </div>
            <span
              className={`inline-flex shrink-0 items-center gap-1 rounded-md px-1.5 py-0.5 text-[10px] font-medium ${act.cls}`}
            >
              <ActionIcon className="h-2.5 w-2.5 shrink-0" />
              {act.label}
              {item.willReset && item.willAutoDecompose && (
                <span className="opacity-75">{t("·拆解", "·split")}</span>
              )}
            </span>
          </div>

          {/* Effective Provider / Model / Effort (role already indicated by outer group section) */}
          <div title={modelTooltip} className="mt-1.5 flex flex-wrap items-center gap-1">
            {taskSchedule && <ScheduleBadge schedule={taskSchedule} compact />}
            {item.effectiveModel.provider ? (
              <ProviderBadge provider={item.effectiveModel.provider} />
            ) : (
              <span className="inline-flex items-center gap-1 rounded-md bg-zinc-100 px-1.5 py-0.5 text-[10px] text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400">
                <Bot className="h-2.5 w-2.5" /> {t("自动引擎", "Auto")}
              </span>
            )}

            {item.effectiveModel.model && (
              <span
                className={`inline-flex max-w-[180px] items-center gap-1 rounded-md px-1.5 py-0.5 font-mono text-[10px] font-medium ${
                  item.effectiveModel.modelSource === "task"
                    ? "bg-violet-500/12 text-violet-700 dark:text-violet-300"
                    : item.effectiveModel.modelSource === "orchestrator"
                    ? "bg-indigo-500/12 text-indigo-700 dark:text-indigo-300"
                    : "bg-zinc-100 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300"
                }`}
              >
                <Cpu className="h-2.5 w-2.5 shrink-0" />
                <span className="truncate">{item.effectiveModel.model}</span>
              </span>
            )}

            {item.effectiveModel.effort && (
              <span className="rounded-md bg-zinc-100 px-1.5 py-0.5 font-mono text-[9px] uppercase text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400">
                {item.effectiveModel.effort}
              </span>
            )}
          </div>

          {/* High-priority Risk Warning (Always Visible) */}
          {item.isSharedLockEmptyScopeRisk && (
            <div
              title={t(
                "共享锁任务未限定写入范围，运行时将按全仓文件锁控制并发",
                "Shared-lock task has no write scope and acquires a broad lock at runtime"
              )}
              className="mt-1.5 inline-flex items-center gap-1 rounded-md border border-amber-500/40 bg-amber-500/12 px-1.5 py-0.5 text-[10px] font-medium text-amber-800 dark:text-amber-200"
            >
              <AlertTriangle className="h-2.5 w-2.5 shrink-0" />
              {t("未限定写入范围（共享锁）", "Empty write scope (shared lock)")}
            </div>
          )}

          {/* Technical Details (Shown Only When Toggle Enabled) */}
          {showTechDetails && (
            <>
              <div className="mt-2 flex flex-wrap items-center gap-1">
                <TaskStatusPill status={item.status} />
                <AuthorBadge authorType={item.authorType} />
                {item.requiresHumanConfirmation && <HumanConfirmBadge />}
                <IsolationBadge mode={item.isolationMode} />
              </div>

              {item.worktreeBranch && (
                <div
                  title={item.worktreeBranch}
                  className="mt-1.5 flex items-center gap-1 truncate font-mono text-[10px] text-teal-600 dark:text-teal-400"
                >
                  <GitFork className="h-2.5 w-2.5 shrink-0" />
                  <span className="truncate">{item.worktreeBranch}</span>
                </div>
              )}

              {!item.isSharedLockEmptyScopeRisk && item.writeScope.length > 0 && (
                <div
                  title={item.writeScope.join(", ")}
                  className="mt-1.5 flex flex-wrap items-center gap-1"
                >
                  {item.writeScope.slice(0, 2).map((scope) => (
                    <span
                      key={scope}
                      className="max-w-[190px] truncate rounded bg-zinc-100 px-1.5 py-0.5 font-mono text-[10px] text-zinc-600 dark:bg-zinc-800/80 dark:text-zinc-400"
                    >
                      {scope}
                    </span>
                  ))}
                  {item.writeScope.length > 2 && (
                    <span className="rounded bg-zinc-100 px-1 py-0.5 font-mono text-[9px] text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400">
                      +{item.writeScope.length - 2}
                    </span>
                  )}
                </div>
              )}
            </>
          )}
        </div>

        {/* DAG Dependencies (Always Visible when present) + Context Docs / Handoffs (Tech Details) */}
        {(depPreview ||
          unlockPreview ||
          (showTechDetails &&
            (item.upstreamHandoffCount > 0 || item.totalContextDocCount > 0))) && (
          <div className="mt-2 space-y-1 border-t border-zinc-100 pt-1.5 text-[10px] dark:border-zinc-800/80">
            {depPreview && (
              <div
                title={`${t("等待前置", "Depends on")}: ${depPreview.tooltip}`}
                className="flex items-center gap-1 truncate text-zinc-500 dark:text-zinc-400"
              >
                <CornerDownRight className="h-2.5 w-2.5 shrink-0 text-zinc-400" />
                <span className="shrink-0 font-medium">{t("等待前置:", "Depends on:")}</span>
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
                <span className="shrink-0 font-medium">{t("完成后解锁:", "Unlocks:")}</span>
                <span className="truncate">
                  {unlockPreview.label}
                  {unlockPreview.overflow > 0 ? ` +${unlockPreview.overflow}` : ""}
                </span>
              </div>
            )}
            {showTechDetails &&
              (item.upstreamHandoffCount > 0 || item.totalContextDocCount > 0) && (
                <div className="flex flex-wrap items-center gap-2 text-zinc-500 dark:text-zinc-400">
                  {item.upstreamHandoffCount > 0 && (
                    <span
                      title={item.upstreamHandoffTitles.join(", ")}
                      className="inline-flex items-center gap-0.5"
                    >
                      <ArrowUpRight className="h-2.5 w-2.5 text-indigo-400" />
                      {t(
                        `上游交接 ${item.upstreamHandoffCount}`,
                        `${item.upstreamHandoffCount} handoff${item.upstreamHandoffCount > 1 ? "s" : ""}`
                      )}
                    </span>
                  )}
                  {item.totalContextDocCount > 0 && (
                    <span
                      title={t(
                        `置顶 ${item.pinnedDocCount} · 任务相关 ${item.scopedDocCount}`,
                        `Pinned ${item.pinnedDocCount} · Scoped ${item.scopedDocCount}`
                      )}
                      className="inline-flex items-center gap-0.5"
                    >
                      <FileText className="h-2.5 w-2.5 text-zinc-400" />
                      {t(
                        `文档 ${item.totalContextDocCount}`,
                        `${item.totalContextDocCount} doc${item.totalContextDocCount > 1 ? "s" : ""}`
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
  const resumeCheckpointCount = preview?.kpis.resumeCheckpointCount ?? 0;
  const unexpandedHumanLeavesCount = preview?.unexpandedHumanLeafIds.length ?? 0;
  const blockingErrors = preview?.groupedDiagnostics.blockingErrors ?? [];
  const actionableWarnings = preview?.groupedDiagnostics.actionableWarnings ?? [];
  const backgroundInfos = preview?.groupedDiagnostics.backgroundInfos ?? [];
  const hasCustomCompileOptions = !includePinned;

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
        {/* Concise Header */}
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
                      {preview.kpis.rollupCount > 0
                        ? t(
                            `将执行 ${preview.kpis.executeCount} 个任务（${preview.kpis.leafCount} 叶子 · ${preview.kpis.rollupCount} 汇总）`,
                            `${preview.kpis.executeCount} task(s) to run (${preview.kpis.leafCount} leaf · ${preview.kpis.rollupCount} rollup)`
                          )
                        : t(
                            `将执行 ${preview.kpis.executeCount} 个任务`,
                            `${preview.kpis.executeCount} task(s) to run`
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

                    {preview.kpis.resumeCheckpointCount > 0 && (
                      <span className="rounded-md bg-sky-500/15 px-1.5 py-0.5 font-medium text-sky-800 dark:bg-sky-500/20 dark:text-sky-300">
                        {t(
                          `续跑断点 ${preview.kpis.resumeCheckpointCount}`,
                          `${preview.kpis.resumeCheckpointCount} resume`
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

                    {(preview.kpis.autoDecomposeCount > 0 || unexpandedHumanLeavesCount > 0) && (
                      <span
                        title={t(
                          `含 ${Math.max(preview.kpis.autoDecomposeCount, unexpandedHumanLeavesCount)} 个未拆解任务：启动时将自动拆分 1 层子任务（≤ 3 个），完成后需人工确认推进。`,
                          `${Math.max(preview.kpis.autoDecomposeCount, unexpandedHumanLeavesCount)} unexpanded task(s): agents will auto-split 1 layer (≤ 3 subtasks) on launch with human review.`
                        )}
                        className="inline-flex items-center gap-1 rounded-md bg-indigo-500/12 px-1.5 py-0.5 font-medium text-indigo-700 dark:bg-indigo-500/20 dark:text-indigo-300"
                      >
                        <Sparkles className="h-2.5 w-2.5 shrink-0" />
                        {t(
                          `自动拆解 ${Math.max(preview.kpis.autoDecomposeCount, unexpandedHumanLeavesCount)}`,
                          `${Math.max(preview.kpis.autoDecomposeCount, unexpandedHumanLeavesCount)} auto-split`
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
                          `${actionableWarnings.length} warning${
                            actionableWarnings.length > 1 ? "s" : ""
                          }`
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
              {t("正在整理执行任务并检查运行条件...", "Preparing execution plan and checking workspace...")}
            </div>
          )}

          {error && (
            <div className="rounded-xl border border-rose-500/30 bg-rose-500/10 p-3 text-xs text-rose-700 dark:text-rose-300">
              {error}
            </div>
          )}

          {!loading && plan && preview && (
            <>
              {/* High-Priority Diagnostics: Blocking Errors & Actionable Warnings */}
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

              {/* Execution Strategy Selector (Sequential Single-Window Default vs Parallel) */}
              <div
                className={`space-y-2.5 rounded-xl border px-3 py-2.5 text-xs ${
                  preview.executionMode.isSequentialSingleWindow
                    ? "border-indigo-400/50 bg-indigo-500/8 text-indigo-950 dark:border-indigo-500/35 dark:bg-indigo-500/12 dark:text-indigo-100"
                    : "border-zinc-200/80 bg-zinc-50/80 text-zinc-700 dark:border-zinc-800 dark:bg-zinc-950/60 dark:text-zinc-300"
                }`}
              >
                <div className="flex flex-wrap items-center justify-between gap-2.5">
                  <div className="min-w-0 flex-1 space-y-0.5">
                    <div className="flex items-center gap-1.5 font-semibold">
                      {preview.executionMode.isSequentialSingleWindow ? (
                        <ListOrdered className="h-3.5 w-3.5 shrink-0 text-indigo-500" />
                      ) : (
                        <GitFork className="h-3.5 w-3.5 shrink-0 text-teal-500" />
                      )}
                      <span>{preview.executionMode.badgeLabel}</span>
                    </div>
                    <p className="text-[11px] leading-snug opacity-85">
                      {preview.executionMode.summaryHint}
                    </p>
                  </div>

                  <div
                    role="group"
                    aria-label={t("本次执行策略", "Execution strategy for this run")}
                    className="inline-flex shrink-0 rounded-lg border border-zinc-200/80 bg-white/85 p-0.5 text-[11px] dark:border-zinc-800 dark:bg-zinc-900/90"
                  >
                    <button
                      type="button"
                      aria-pressed={executionMode === "sequential_single_window"}
                      onClick={() => setExecutionMode("sequential_single_window")}
                      className={`inline-flex items-center gap-1 rounded-md px-2.5 py-1 font-medium transition ${
                        executionMode === "sequential_single_window"
                          ? "bg-indigo-600 text-white shadow-2xs dark:bg-indigo-500 dark:text-white"
                          : "text-zinc-500 hover:text-zinc-900 dark:text-zinc-400 dark:hover:text-zinc-100"
                      }`}
                    >
                      <ListOrdered className="h-3 w-3" />
                      {t("顺序单窗（默认）", "Sequential (Default)")}
                    </button>
                    <button
                      type="button"
                      aria-pressed={executionMode === "parallel"}
                      onClick={() => setExecutionMode("parallel")}
                      className={`inline-flex items-center gap-1 rounded-md px-2.5 py-1 font-medium transition ${
                        executionMode === "parallel"
                          ? "bg-zinc-900 text-white shadow-2xs dark:bg-zinc-100 dark:text-zinc-950"
                          : "text-zinc-500 hover:text-zinc-900 dark:text-zinc-400 dark:hover:text-zinc-100"
                      }`}
                    >
                      <GitFork className="h-3 w-3" />
                      {t("并行", "Parallel")}
                    </button>
                  </div>
                </div>

                {preview.executionMode.isSequentialSingleWindow &&
                  preview.executionMode.queueOrder.length > 0 && (
                    <div className="flex flex-wrap items-center gap-1.5 border-t border-indigo-300/35 pt-2 text-[11px] dark:border-indigo-500/25">
                      <span className="inline-flex shrink-0 items-center gap-1 font-medium opacity-80">
                        <MessageSquare className="h-3 w-3" />
                        {t("顺序队列：", "Queue:")}
                      </span>
                      {preview.executionMode.queueOrder.map((ref, idx) => (
                        <span key={`seq-${ref.id}`} className="inline-flex items-center gap-1">
                          <button
                            type="button"
                            onClick={() => focusTask(ref.id)}
                            title={t(`点击定位任务 #${idx + 1}: ${ref.title}`, `Locate task #${idx + 1}: ${ref.title}`)}
                            className={`inline-flex max-w-[180px] items-center gap-1 rounded-md border px-1.5 py-0.5 text-[10px] font-medium transition ${
                              highlightedTaskId === ref.id
                                ? "border-indigo-600 bg-indigo-600 text-white"
                                : "border-indigo-300/60 bg-white/80 text-indigo-900 hover:bg-white dark:border-indigo-500/40 dark:bg-zinc-900/70 dark:text-indigo-200 dark:hover:bg-zinc-900"
                            }`}
                          >
                            <span className="font-mono font-semibold">#{idx + 1}</span>
                            <span className="truncate">{ref.title}</span>
                          </button>
                          {idx < preview.executionMode.queueOrder.length - 1 && (
                            <ArrowRight className="h-3 w-3 shrink-0 opacity-60" />
                          )}
                        </span>
                      ))}
                    </div>
                  )}
              </div>

              {/* Run Mode Selector (Default Human Review vs Turbo Auto Review & Merge) */}
              <div
                className={`flex flex-wrap items-center justify-between gap-2.5 rounded-xl border px-3 py-2.5 text-xs ${
                  runMode === "turbo"
                    ? "border-amber-400/50 bg-amber-500/8 text-amber-950 dark:border-amber-500/35 dark:bg-amber-500/12 dark:text-amber-100"
                    : "border-zinc-200/80 bg-zinc-50/80 text-zinc-700 dark:border-zinc-800 dark:bg-zinc-950/60 dark:text-zinc-300"
                }`}
              >
                <div className="min-w-0 flex-1 space-y-0.5">
                  <div className="flex items-center gap-1.5 font-semibold">
                    {runMode === "turbo" ? (
                      <Zap className="h-3.5 w-3.5 shrink-0 fill-current text-amber-500" />
                    ) : (
                      <ShieldCheck className="h-3.5 w-3.5 shrink-0 text-indigo-500" />
                    )}
                    <span>{preview.runMode.badgeLabel}</span>
                  </div>
                  <p className="text-[11px] leading-snug opacity-85">{preview.runMode.summaryHint}</p>
                </div>

                <div
                  role="group"
                  aria-label={t("本次运行模式", "Run mode for this run")}
                  className="inline-flex shrink-0 rounded-lg border border-zinc-200/80 bg-white/80 p-0.5 text-[11px] dark:border-zinc-800 dark:bg-zinc-900/90"
                >
                  <button
                    type="button"
                    aria-pressed={runMode === "default"}
                    onClick={() => setRunMode("default")}
                    className={`inline-flex items-center gap-1 rounded-md px-2.5 py-1 font-medium transition ${
                      runMode === "default"
                        ? "bg-zinc-900 text-white shadow-2xs dark:bg-zinc-100 dark:text-zinc-950"
                        : "text-zinc-500 hover:text-zinc-900 dark:text-zinc-400 dark:hover:text-zinc-100"
                    }`}
                  >
                    <ShieldCheck className="h-3 w-3" />
                    {t("默认 (人工评审)", "Default")}
                  </button>
                  <button
                    type="button"
                    aria-pressed={runMode === "turbo"}
                    onClick={() => setRunMode("turbo")}
                    className={`inline-flex items-center gap-1 rounded-md px-2.5 py-1 font-medium transition ${
                      runMode === "turbo"
                        ? "bg-amber-500 text-white shadow-2xs dark:bg-amber-500 dark:text-zinc-950"
                        : "text-zinc-500 hover:text-amber-600 dark:text-zinc-400 dark:hover:text-amber-300"
                    }`}
                  >
                    <Zap className={`h-3 w-3 ${runMode === "turbo" ? "fill-current" : ""}`} />
                    {t("Turbo (自动评审合并)", "Turbo")}
                  </button>
                </div>
              </div>

              {/* Compact 1-Line Execution Mode Switcher (Resume Checkpoint / Reset & Rerun + Overlapping Run Notice) */}
              {(resettableTasksCount > 0 || resumeCheckpointCount > 0 || overlappingActiveRuns.length > 0) && (() => {
                const overlapIds = overlappingActiveRuns
                  .map((r) => `#${r.id.slice(0, 8)}`)
                  .join(t("、", ", "));
                const fullTooltip = resetDoneTasks
                  ? t(
                      `重置重跑：将清空 ${resettableTasksCount} 个已完成、失败、卡住或阻塞任务的状态与断点并从头重新执行。${overlappingActiveRuns.length > 0 ? `同时将中断旧运行（${overlapIds}）。` : ""}`,
                      `Reset & Rerun: clears checkpoints on ${resettableTasksCount} done/failed/stalled/blocked task(s) and runs from scratch.${overlappingActiveRuns.length > 0 ? ` Also supersedes active run(s) (${overlapIds}).` : ""}`
                    )
                  : t(
                      `续跑断点：保留已完成进度与工作树改动${resumeCheckpointCount > 0 ? `（${resumeCheckpointCount} 项续跑）` : ""}。${overlappingActiveRuns.length > 0 ? `将自动中断并接管 ${overlappingActiveRuns.length} 个重叠运行（${overlapIds}）。` : ""}`,
                      `Resume Checkpoint: preserves completed progress and worktree edits${resumeCheckpointCount > 0 ? ` (${resumeCheckpointCount} resumable)` : ""}.${overlappingActiveRuns.length > 0 ? ` Supersedes ${overlappingActiveRuns.length} overlapping run(s) (${overlapIds}).` : ""}`
                    );
                const shortHint = resetDoneTasks
                  ? t(
                      `清空 ${resettableTasksCount} 项已有进度/断点并从头重跑${overlappingActiveRuns.length > 0 ? ` · 接管 ${overlapIds}` : ""}`,
                      `Clears ${resettableTasksCount} task checkpoint(s) and reruns from scratch${overlappingActiveRuns.length > 0 ? ` · supersedes ${overlapIds}` : ""}`
                    )
                  : overlappingActiveRuns.length > 0
                  ? t(
                      `将接管 ${overlappingActiveRuns.length} 个重叠运行（${overlapIds}），保留已完成进度与工作树断点`,
                      `Supersedes ${overlappingActiveRuns.length} overlapping run(s) (${overlapIds}), keeping checkpoints`
                    )
                  : t(
                      `保留已完成进度与工作树断点（${resumeCheckpointCount} 项续跑 / ${resettableTasksCount} 项已有状态）`,
                      `Preserves completed progress & worktree checkpoints (${resumeCheckpointCount} resumable / ${resettableTasksCount} with state)`
                    );

                return (
                  <div
                    title={fullTooltip}
                    className={`flex flex-wrap items-center justify-between gap-2 rounded-xl border px-3 py-2 text-xs ${
                      resetDoneTasks
                        ? "border-amber-500/30 bg-amber-500/8 text-amber-900 dark:text-amber-200"
                        : overlappingActiveRuns.length > 0
                        ? "border-sky-500/30 bg-sky-500/8 text-sky-900 dark:text-sky-200"
                        : "border-zinc-200/80 bg-zinc-50/80 text-zinc-700 dark:border-zinc-800 dark:bg-zinc-950/60 dark:text-zinc-300"
                    }`}
                  >
                    <div className="flex min-w-0 flex-1 items-center gap-2">
                      {(resettableTasksCount > 0 || resumeCheckpointCount > 0) && (
                        <div className="inline-flex shrink-0 rounded-lg bg-black/5 p-0.5 text-[11px] dark:bg-white/10">
                          <button
                            type="button"
                            aria-pressed={!resetDoneTasks}
                            onClick={() => {
                              setResetTouched(true);
                              setResetDoneTasks(false);
                            }}
                            className={`rounded-md px-2 py-0.5 font-medium transition ${
                              !resetDoneTasks
                                ? "bg-white text-zinc-900 shadow-2xs dark:bg-zinc-800 dark:text-zinc-100"
                                : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
                            }`}
                          >
                            {t("续跑断点", "Resume")}
                          </button>
                          <button
                            type="button"
                            aria-pressed={resetDoneTasks}
                            onClick={() => {
                              setResetTouched(true);
                              setResetDoneTasks(true);
                            }}
                            className={`rounded-md px-2 py-0.5 font-medium transition ${
                              resetDoneTasks
                                ? "bg-amber-600 text-white shadow-2xs"
                                : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
                            }`}
                          >
                            {t("重置重跑", "Reset & Rerun")}
                          </button>
                        </div>
                      )}
                      {resettableTasksCount === 0 && resumeCheckpointCount === 0 && (
                        <RotateCcw className="h-3.5 w-3.5 shrink-0 text-sky-600 dark:text-sky-400" />
                      )}
                      <span className="min-w-0 truncate text-[11px] opacity-90">{shortHint}</span>
                    </div>
                  </div>
                );
              })()}

              {/* Bottom-Up DAG Task Preview */}
              <div>
                <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
                  <div className="flex flex-wrap items-center gap-2">
                    <h3 className="text-xs font-semibold text-zinc-700 dark:text-zinc-300">
                      {preview.executionMode.isSequentialSingleWindow
                        ? t("执行任务清单（顺序单窗 · Bottom-Up）", "Execution Plan (Sequential Single-Window)")
                        : t("执行任务清单 (Bottom-Up DAG)", "Execution Plan (Bottom-Up DAG)")}
                    </h3>
                    <span className="text-[11px] text-zinc-400">
                      {preview.executionMode.isSequentialSingleWindow
                        ? t(
                            "按 #1 → #2 → #3 在同一对话窗口串行沟通 · 自动研判反问并增量调整下步内容",
                            "Tasks run #1 → #2 → #3 sequentially in one shared window · auto-triages questions & adjusts next steps"
                          )
                        : t(
                            "叶子任务优先并行 · 前置完成后自动解锁上层父任务",
                            "Leaves run in parallel first · Parents unlock automatically as prerequisites complete"
                          )}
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

                {preview.tasks.length === 0 ? (
                  <div className="rounded-xl border border-dashed border-zinc-200 py-10 text-center text-xs text-zinc-500 dark:border-zinc-800">
                    {t(
                      "存在阻塞错误，请先按上方提示调整任务后再运行。",
                      "No runnable tasks available. Resolve the blocking error(s) above first."
                    )}
                  </div>
                ) : (
                  <div className="space-y-3.5">
                    {leafTasks.length > 0 && (
                      <div className="rounded-xl border border-teal-500/20 bg-teal-50/30 p-3 dark:border-teal-500/20 dark:bg-teal-950/10">
                        <div className="mb-2.5 flex flex-wrap items-center justify-between gap-2">
                          <div className="flex items-center gap-2">
                            <span className="inline-flex items-center gap-1 rounded-md bg-teal-500/15 px-2 py-0.5 text-[11px] font-semibold text-teal-700 dark:text-teal-300">
                              <Layers className="h-3 w-3" />
                              {t(`叶子任务 (${leafTasks.length})`, `Leaf Tasks (${leafTasks.length})`)}
                            </span>
                            <span className="text-[11px] text-zinc-500 dark:text-zinc-400">
                              {preview.executionMode.isSequentialSingleWindow
                                ? t(
                                    "同一对话窗口按序串行执行 · 完成后按策略验收",
                                    "Executed sequentially in one shared conversation window"
                                  )
                                : t(
                                    "优先并行执行 · 完成后按策略验收",
                                    "Executed first in parallel"
                                  )}
                            </span>
                          </div>
                        </div>
                        <div
                          className={`grid gap-2.5 ${
                            leafTasks.length === 1 ? "grid-cols-1" : "grid-cols-1 sm:grid-cols-2"
                          }`}
                        >
                          {leafTasks.map((item) => renderTaskCard(item))}
                        </div>
                      </div>
                    )}

                    {rollupTasks.length > 0 && (
                      <div className="rounded-xl border border-violet-500/20 bg-violet-50/30 p-3 dark:border-violet-500/20 dark:bg-violet-950/10">
                        <div className="mb-2.5 flex flex-wrap items-center justify-between gap-2">
                          <div className="flex items-center gap-2">
                            <span className="inline-flex items-center gap-1 rounded-md bg-violet-500/15 px-2 py-0.5 text-[11px] font-semibold text-violet-700 dark:text-violet-300">
                              <ArrowUpRight className="h-3 w-3" />
                              {t(
                                `父节点汇总任务 (${rollupTasks.length})`,
                                `Parent Roll-up Tasks (${rollupTasks.length})`
                              )}
                            </span>
                            <span className="text-[11px] text-zinc-500 dark:text-zinc-400">
                              {t(
                                "依赖前置全部完成后自动解锁",
                                "Automatically unlocked when prerequisites complete"
                              )}
                            </span>
                          </div>
                        </div>
                        <div
                          className={`grid gap-2.5 ${
                            rollupTasks.length === 1 ? "grid-cols-1" : "grid-cols-1 sm:grid-cols-2"
                          }`}
                        >
                          {rollupTasks.map((item) => renderTaskCard(item))}
                        </div>
                      </div>
                    )}
                  </div>
                )}
              </div>

              {/* Collapsed Accordion: Advanced Settings & Technical / Compiler Details */}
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
                        `上下文 · ${backgroundInfos.length} 说明 · ${preview.kpis.contextDocCount} 文档 · ${preview.channels.length} 频道`,
                        `Context · ${backgroundInfos.length} notes · ${preview.kpis.contextDocCount} docs · ${preview.channels.length} channels`
                      )}
                    </span>
                  </span>
                  <ChevronDown className="h-3.5 w-3.5 shrink-0 text-zinc-400 transition group-open:rotate-180" />
                </summary>

                <div className="divide-y divide-zinc-200/80 border-t border-zinc-200/80 dark:divide-zinc-800 dark:border-zinc-800">
                  {/* Context Option + Plan Hash */}
                  <div className="flex flex-wrap items-center justify-between gap-3 bg-zinc-50/70 px-3.5 py-3 text-xs dark:bg-zinc-950/50">
                    <label className="flex cursor-pointer items-center gap-1.5 text-[11px] text-zinc-600 dark:text-zinc-300">
                      <input
                        type="checkbox"
                        checked={includePinned}
                        onChange={(e) => setIncludePinned(e.target.checked)}
                        className="accent-indigo-600"
                      />
                      {t("注入置顶上下文", "Include pinned context")}
                    </label>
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
                                    onClick={() => focusTask(row.taskId)}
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
                                          onClick={() => up.orderIndex !== null && focusTask(up.id)}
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
                                      onClick={() => focusTask(vis.taskId)}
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

        {/* Unified Footer with Inline Model Chip & Expandable Picker */}
        <div className="rounded-b-2xl border-t border-zinc-200/80 bg-zinc-50/70 px-5 py-3 dark:border-zinc-800/80 dark:bg-zinc-950/60">
          {showModelPicker && (
            <div className="mb-3 space-y-2 rounded-xl border border-zinc-200/80 bg-white/90 p-3 dark:border-zinc-800 dark:bg-zinc-900/90">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className="text-[11px] font-medium text-zinc-600 dark:text-zinc-300">
                  {t("本次运行默认引擎与模型", "Default Provider & Model for This Run")}
                </span>
                <div className="flex items-center gap-2">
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
                    onClick={() => setShowModelPicker(false)}
                    className="rounded p-0.5 text-zinc-400 hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
                    aria-label={t("收起模型选择", "Close model selector")}
                  >
                    <X className="h-3.5 w-3.5" />
                  </button>
                </div>
              </div>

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
                  className="rounded-lg border border-zinc-200 bg-white px-2 py-1.5 text-[11px] text-zinc-800 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-200"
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
                  onRefreshModels={store.refreshAntigravityModels}
                  refreshingModels={store.antigravityModelsRefreshing}
                  autoRefreshOnOpen
                />

                <select
                  aria-label={t("默认推理强度", "Default Effort")}
                  value={defaultEffort}
                  onChange={(e) => setDefaultEffort(e.target.value as ReasoningEffort | "")}
                  className="rounded-lg border border-zinc-200 bg-white px-2 py-1.5 text-[11px] text-zinc-800 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-200"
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
                preset={antigravityPreset}
                compact
              />
            </div>
          )}

          <div className="flex flex-wrap items-center justify-between gap-2.5">
            <div className="flex min-w-0 flex-wrap items-center gap-2 text-xs">
              {loading ? (
                <span className="inline-flex items-center gap-1.5 text-zinc-500 dark:text-zinc-400">
                  <span className="h-2 w-2 animate-pulse rounded-full bg-indigo-500" />
                  <span>{t("准备中...", "Preparing...")}</span>
                </span>
              ) : plan && !plan.has_errors ? (
                <span
                  title={
                    isOfflineDemo
                      ? t("离线演示模式，点击将模拟演练流程", "Offline demo mode — runs a local simulation")
                      : t("已就绪，可开始运行", "Ready to run")
                  }
                  className="inline-flex items-center text-emerald-500"
                >
                  <CheckCircle2 className="h-3.5 w-3.5 shrink-0" />
                </span>
              ) : (
                <span className="inline-flex items-center gap-1 text-rose-600 dark:text-rose-400">
                  <AlertOctagon className="h-3.5 w-3.5 shrink-0" />
                  <span className="font-medium">{t("存在阻塞错误", "Blocking errors")}</span>
                </span>
              )}

              <button
                type="button"
                aria-expanded={showModelPicker}
                title={t("点击自定义本次运行的默认引擎与模型", "Customize default provider & model for this run")}
                onClick={() => setShowModelPicker((v) => !v)}
                className={`inline-flex max-w-[260px] items-center gap-1.5 rounded-lg border px-2.5 py-1 text-[11px] font-medium transition sm:max-w-[320px] ${
                  showModelPicker || defaultModelSummary.isCustomOverride
                    ? "border-indigo-500/40 bg-indigo-500/10 text-indigo-700 hover:bg-indigo-500/15 dark:text-indigo-300"
                    : "border-zinc-200 bg-white text-zinc-700 hover:bg-zinc-50 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200 dark:hover:bg-zinc-800"
                }`}
              >
                <Cpu className="h-3 w-3 shrink-0 opacity-75" />
                <span className="truncate">{defaultModelSummary.label}</span>
                <ChevronDown
                  className={`h-3 w-3 shrink-0 opacity-70 transition ${showModelPicker ? "rotate-180" : ""}`}
                />
              </button>

              {defaultModelSummary.isCustomOverride && !showModelPicker && (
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
            </div>

            <div className="flex shrink-0 flex-wrap items-center gap-2">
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
                    className={`h-3.5 w-3.5 text-zinc-400 transition ${
                      showMoreModes ? "rotate-180" : ""
                    }`}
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
    </div>
  );
}
