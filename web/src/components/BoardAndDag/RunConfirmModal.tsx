import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { AlertOctagon, AlertTriangle, ArrowRight, BookOpen as FileText, Bot, CheckCircle2, ChevronDown, CornerDownRight, Cpu, ExternalLink as ArrowUpRight, FolderGit2, GitBranch as GitFork, Info, Layers, ListOrdered, MessageSquare, Play, Play as SkipForward, RotateCcw, ShieldCheck, SlidersHorizontal, Sparkles, Workflow, X, Zap } from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { AgentProvider, CompiledPlan, ExecutionMode, ReasoningEffort, RunMode } from "../../types";
import { buildCompiledPlanPreview, formatTaskRefPreview, summarizeDefaultModelConfig, type DiagnosticPreviewItem, type ModelConfigSource, type TaskExecutionAction, type TaskPreviewItem } from "../../utils/compiledPlanPreview";
import { buildTaskMap, shortId } from "../../utils/format";
import { findProviderPreset, mergeProviderPresets } from "../../utils/modelPresets";
import { normalizeExecutionMode, normalizeRunMode } from "../../utils/runMode";
import { extractTaskSchedule } from "../../utils/taskSchedule";
import { resolveReadableTaskTitle } from "../../utils/taskTitle";
import { ModelSelector, ModelTierCorrespondenceHint } from "../shared/ModelSelector";
import { PriorityBadge } from "../shared/PriorityBadge";
import { AuthorBadge, HumanConfirmBadge, IsolationBadge, ProviderBadge, TaskStatusPill } from "../shared/StatusBadges";
import { ScheduleBadge } from "../shared/TaskScheduleEditor";
import { EmptyState, LazyFallback } from "../shared/ui";

interface RunConfirmModalProps { store: LokiroStore; entryTaskIds: string[]; onClose: () => void; }

const ACTION_CFG: Record<TaskExecutionAction, { zh: string; en: string; cls: string; Icon: typeof Play }> = {
  skip_done: { zh: "已完成跳过", en: "Skip Done", cls: "bg-zinc-100 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-400", Icon: SkipForward },
  resume_checkpoint: { zh: "续跑断点", en: "Resume", cls: "bg-sky-500/10 text-sky-800 dark:bg-sky-500/10 dark:text-sky-300", Icon: RotateCcw },
  reset_rerun: { zh: "重置重跑", en: "Reset & Rerun", cls: "bg-amber-500/10 text-amber-800 dark:bg-amber-500/10 dark:text-amber-300", Icon: RotateCcw },
  auto_decompose: { zh: "自动拆解", en: "Auto Split", cls: "bg-indigo-500/10 text-indigo-700 dark:bg-indigo-500/10 dark:text-indigo-300", Icon: Sparkles },
  execute: { zh: "将执行", en: "Run", cls: "bg-emerald-500/10 text-emerald-700 dark:bg-emerald-500/10 dark:text-emerald-300", Icon: Play },
};

const SOURCE_LABELS: Record<ModelConfigSource, [string, string]> = {
  task: ["任务覆盖", "Task"], orchestrator: ["本次自定义", "Run Override"], profile: ["连接器配置", "Profile"], preset: ["默认预设", "Preset"], auto: ["自动", "Auto"],
};

const DIAG_STYLE = {
  error: { cls: "border-rose-500/30 bg-rose-500/10 text-rose-800 dark:text-rose-200", Icon: AlertOctagon },
  warning: { cls: "border-amber-500/30 bg-amber-500/10 text-amber-900 dark:text-amber-200", Icon: AlertTriangle },
  info: { cls: "border-zinc-200 bg-zinc-50 text-zinc-700 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-300", Icon: Info },
} as const;

const EFFORTS: Array<[ReasoningEffort, string]> = [["minimal", "Minimal"], ["low", "Low"], ["medium", "Medium"], ["high", "High"], ["xhigh", "XHigh"], ["max", "Max"]];
const TH_CLS = "px-3.5 py-2 font-medium";
const TD_CLS = "px-3.5 py-2";
const MINI_TAG = "rounded px-1.5 py-0.5 text-[10px]";
const SUB_BANNER = "lk-row gap-1.5 bg-zinc-50 px-3.5 py-2 text-[11px] font-semibold text-zinc-600 dark:bg-zinc-950 dark:text-zinc-300";
const THEAD_CLS = "bg-zinc-50 text-[11px] text-zinc-500 dark:bg-zinc-950 dark:text-zinc-400";
const TBODY_CLS = "divide-y divide-zinc-200 dark:divide-zinc-800";
const TASK_LINK = "text-left hover:text-indigo-600 hover:underline dark:hover:text-indigo-400";
const SEG_IDLE = "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200";

function ChipCell({ emptyLabel, children, isEmpty }: { emptyLabel: string; isEmpty: boolean; children: ReactNode }) {
  return isEmpty ? <span className="text-[11px] text-zinc-400">{emptyLabel}</span> : <div className="flex flex-wrap gap-1">{children}</div>;
}

export function RunConfirmModal({ store, entryTaskIds, onClose }: RunConfirmModalProps) {
  const { t, locale, discoveryModeLabel } = useI18n();
  const [includePinned, setIncludePinned] = useState(true);
  const [resetDoneTasks, setResetDoneTasks] = useState(false);
  const [resetTouched, setResetTouched] = useState(false);
  const [showTechDetails, setShowTechDetails] = useState(false);
  const [showModelPicker, setShowModelPicker] = useState(false);
  const [showMoreModes, setShowMoreModes] = useState(false);
  const [override, setOverride] = useState<{ provider: AgentProvider | ""; model: string; effort: ReasoningEffort | "" }>({ provider: "", model: "", effort: "" });
  const [runMode, setRunMode] = useState<RunMode>(() => normalizeRunMode(store.activeWorkspace?.default_run_mode));
  const [executionMode, setExecutionMode] = useState<ExecutionMode>(() => normalizeExecutionMode(store.activeWorkspace?.default_execution_mode));
  const [loading, setLoading] = useState(true);
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [plan, setPlan] = useState<CompiledPlan | null>(null);
  const [highlightedTaskId, setHighlightedTaskId] = useState<string | null>(null);

  const taskRefs = useRef<Record<string, HTMLDivElement | null>>({});
  const moreMenuRef = useRef<HTMLDivElement | null>(null);
  const isOfflineDemo = store.backendMode === "offline-demo";
  const taskMap = useMemo(() => buildTaskMap(store.tasks), [store.tasks]);
  const presets = useMemo(() => mergeProviderPresets(store.connectors?.provider_presets), [store.connectors?.provider_presets]);

  const antigravityPreset = useMemo(() => findProviderPreset(presets, "antigravity"), [presets]);
  const entryKey = entryTaskIds.join(",");

  useEffect(() => {
    if (store.backendMode !== "live") return;
    void store.refreshAntigravityModels({ silent: true });
  }, [store.backendMode, store.refreshAntigravityModels]);

  useEffect(() => {
    if (!showModelPicker || store.backendMode !== "live") return;
    void store.refreshAntigravityModels({ silent: true });
  }, [showModelPicker, store.backendMode, store.refreshAntigravityModels]);
  useEffect(() => {
    let active = true;
    const runCompile = async () => {
      setLoading(true);
      setError(null);
      try {
        const compiled = await store.compileWorkflow({ entry_task_ids: entryTaskIds, include_pinned_context: includePinned });
        if (!active) return;
        setPlan(compiled);
        setHighlightedTaskId(null);
        if (!resetTouched) {
          const included = compiled.included_task_ids.map((id) => taskMap.get(id)).filter((item): item is NonNullable<typeof item> => Boolean(item));
          setResetDoneTasks(included.length > 0 && included.every((item) => item.status === "done"));
        }
      } catch (err) {
        if (active) setError(err instanceof Error ? err.message : t("准备执行计划失败", "Failed to prepare run plan"));
      } finally { if (active) setLoading(false); }
    };
    void runCompile();
    return () => { active = false; };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [entryKey, includePinned]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || document.querySelector('[data-model-selector-open="true"]')) return;
      e.preventDefault();
      if (showMoreModes) setShowMoreModes(false);
      else if (showModelPicker) setShowModelPicker(false);
      else onClose();
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [onClose, showMoreModes, showModelPicker]);

  useEffect(() => {
    if (!showMoreModes) return;
    const onPointerDown = (e: MouseEvent) => { if (moreMenuRef.current && !moreMenuRef.current.contains(e.target as Node)) setShowMoreModes(false); };
    document.addEventListener("mousedown", onPointerDown);
    return () => document.removeEventListener("mousedown", onPointerDown);
  }, [showMoreModes]);

  const preview = useMemo(() => (plan ? buildCompiledPlanPreview({
    plan, tasks: store.tasks, edges: store.edges, docs: store.docs, workspaces: store.workspaces,
    activeWorkspace: store.activeWorkspace, profiles: store.connectors?.profiles ?? [], presets, resetDoneTasks,
    orchestratorOverride: override, runMode, executionMode, locale,
  }) : null), [plan, store.tasks, store.edges, store.docs, store.workspaces, store.activeWorkspace, store.connectors?.profiles, presets, resetDoneTasks, override, runMode, executionMode, locale]);

  const fallbackModelSummary = useMemo(() => summarizeDefaultModelConfig({
    profiles: store.connectors?.profiles ?? [], presets, orchestratorOverride: override, locale,
  }), [store.connectors?.profiles, presets, override, locale]);

  const defaultModelSummary = preview?.defaultModelSummary ?? fallbackModelSummary;
  const leafTasks = useMemo(() => (preview?.tasks ?? []).filter((item) => item.role === "leaf"), [preview]);
  const rollupTasks = useMemo(() => (preview?.tasks ?? []).filter((item) => item.role === "rollup"), [preview]);

  const overlappingActiveRuns = useMemo(() => {
    const scopeIds = new Set(plan ? plan.included_task_ids : entryTaskIds);
    if (scopeIds.size === 0) return [];
    return store.runs.filter((r) => {
      if (r.status !== "running" && r.status !== "waiting_approval" && r.status !== "paused") return false;
      const ids = r.compiled_plan.included_task_ids?.length ? r.compiled_plan.included_task_ids : r.compiled_plan.entry_task_ids ?? [];
      return ids.some((tid) => scopeIds.has(tid));
    });
  }, [entryTaskIds, plan, store.runs]);

  const workspaceBadge = preview?.workspace ?? (store.activeWorkspace
    ? { id: store.activeWorkspace.id, name: store.activeWorkspace.name, rootPath: store.activeWorkspace.root_path, defaultIsolation: store.activeWorkspace.default_isolation }
    : null);

  const focusTask = (taskId: string) => {
    setHighlightedTaskId((prev) => (prev === taskId ? null : taskId));
    taskRefs.current[taskId]?.scrollIntoView({ behavior: "smooth", block: "nearest", inline: "center" });
  };

  const resetModelOverride = () => setOverride({ provider: "", model: "", effort: "" });

  const handleStart = async (mode: "pull" | "mock" | "live") => {
    if (!plan || plan.has_errors) return;
    setShowMoreModes(false);
    setStarting(true);
    try {
      await store.startWorkflowRun({
        entry_task_ids: entryTaskIds, include_pinned_context: includePinned, triggered_by: "human_director",
        dispatch_mock_agents: mode === "mock", dispatch_live_agents: mode === "live",
        reset_done_tasks: resetDoneTasks, resume_from_checkpoint: !resetDoneTasks, supersede_active_runs: true, run_mode: runMode, execution_mode: executionMode,
        ...(mode === "live" ? { default_provider: override.provider || null, default_model: override.model.trim() || null, default_effort: override.effort || null } : {}),
      });
    } catch (err) {
      store.notify("error", err instanceof Error ? err.message : t("启动运行失败", "Failed to start workflow run"));
    } finally { setStarting(false); }
  };

  const srcText = (src: ModelConfigSource) => t(...(SOURCE_LABELS[src] ?? SOURCE_LABELS.auto));
  const noneLabel = t("无", "None");

  const renderDiagnosticCard = (d: DiagnosticPreviewItem, idx: number, showCodeBadge: boolean) => {
    const { cls, Icon } = DIAG_STYLE[d.severity] ?? DIAG_STYLE.info;
    return (
      <div key={`${d.code}-${idx}`} title={showCodeBadge ? undefined : d.code} className={`flex items-start gap-2.5 rounded-xl border px-3 py-2.5 text-xs ${cls}`}>
        <Icon className="mt-0.5 lk-ico" />
        <div className="min-w-0 flex-1 space-y-1">
          <div className="flex flex-wrap items-center gap-1.5 leading-snug">
            <span className="font-semibold">{d.friendlyTitle}</span>
            {showCodeBadge && <span className="rounded bg-black/5 px-1.5 py-0.5 lk-mono-2xs font-medium opacity-75 dark:bg-white/10">{d.code}</span>}
          </div>
          <p className="leading-relaxed opacity-90">{d.friendlyMessage}</p>
          {d.actionHint && <p className="text-[11px] leading-relaxed opacity-75">{d.actionHint}</p>}
          {d.tasks.length > 0 && (
            <div className="flex flex-wrap items-center gap-1 pt-0.5">
              {d.tasks.map((ref) => {
                const active = highlightedTaskId === ref.id, canJump = ref.orderIndex !== null;
                return (
                  <button
                    key={`${d.code}-${idx}-${ref.id}`}
                    type="button"
                    disabled={!canJump}
                    onClick={() => canJump && focusTask(ref.id)}
                    title={canJump ? t("点击定位并高亮该任务", "Click to locate and highlight task") : ref.id}
                    className={`lk-pill px-1.5 transition ${active ? "border-indigo-500 bg-indigo-600 text-white" : canJump ? "border-current/20 bg-white/90 hover:bg-white dark:bg-zinc-900 dark:hover:bg-zinc-900" : "border-current/20 bg-black/5 opacity-75"}`}
                  >
                    <span className="max-w-[180px] truncate">{ref.title}</span>
                    {canJump && <span className="font-mono text-[9px] opacity-75">#{ref.orderIndex! + 1}</span>}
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
    const sep = t("、", ", ");
    const depPreview = item.dependsOn.length > 0 ? formatTaskRefPreview(item.dependsOn, sep) : null;
    const unlockPreview = item.unlocks.length > 0 ? formatTaskRefPreview(item.unlocks, sep) : null;
    const act = ACTION_CFG[item.action] ?? ACTION_CFG.execute;
    const ActionIcon = act.Icon;
    const em = item.effectiveModel;
    const modelTooltip = [
      `${t("引擎", "Provider")}: ${em.provider ?? t("自动", "Auto")} (${srcText(em.providerSource)})`,
      em.model ? `${t("模型", "Model")}: ${em.model} (${srcText(em.modelSource)})` : null,
      em.effort ? `${t("推理强度", "Effort")}: ${em.effort} (${srcText(em.effortSource)})` : null,
      em.profileName ? `${t("配置", "Profile")}: ${em.profileName}` : null,
    ].filter(Boolean).join(" | ");
    const modelCls = em.modelSource === "task" ? "bg-violet-500/10 text-violet-700 dark:text-violet-300" : em.modelSource === "orchestrator" ? "bg-indigo-500/10 text-indigo-700 dark:text-indigo-300" : "bg-zinc-100 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300";

    return (
      <div
        key={item.taskId}
        ref={(el) => { taskRefs.current[item.taskId] = el; }}
        onClick={() => isHighlighted && setHighlightedTaskId(null)}
        className={`lk-panel flex flex-col justify-between p-3 shadow-2xs transition ${
          isHighlighted ? "border-indigo-500 bg-indigo-50 ring-2 ring-indigo-500/30 dark:border-indigo-400 dark:bg-indigo-500/10"
            : item.action === "skip_done" ? "opacity-75" : "hover:border-zinc-300 dark:hover:border-zinc-700"
        }`}
      >
        <div>
          <div className="flex items-start justify-between gap-2">
            <div title={showTechDetails ? `${fullTitle} (${item.taskId})` : fullTitle} className="flex min-w-0 items-center gap-1.5 text-xs font-medium leading-snug lk-tx-strong">
              <span className={`shrink-0 lk-mono-2xs ${preview?.executionMode.isSequentialSingleWindow && item.sequentialPosition !== null ? "rounded bg-indigo-500/15 px-1.5 py-0.25 font-semibold text-indigo-700 dark:bg-indigo-500/25 dark:text-indigo-200" : "text-zinc-400"}`}>
                #{preview?.executionMode.isSequentialSingleWindow && item.sequentialPosition !== null ? item.sequentialPosition : item.orderIndex + 1}
              </span>
              <PriorityBadge level={item.priorityLevel} compact />
              <span className="truncate">{item.title}</span>
            </div>
            <span className={`inline-flex shrink-0 items-center gap-1 rounded-md px-1.5 py-0.5 text-[10px] font-medium ${act.cls}`}>
              <ActionIcon className="h-2.5 w-2.5 shrink-0" />{t(act.zh, act.en)}
              {item.willReset && item.willAutoDecompose && <span className="opacity-75">{t("·拆解", "·split")}</span>}
            </span>
          </div>

          <div title={modelTooltip} className="mt-1.5 flex flex-wrap items-center gap-1">
            {taskSchedule && <ScheduleBadge schedule={taskSchedule} compact />}
            {em.provider ? <ProviderBadge provider={em.provider} /> : <span className="lk-pill border-0 bg-zinc-100 px-1.5 text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400"><Bot className="h-2.5 w-2.5" /> {t("自动引擎", "Auto")}</span>}
            {em.model && <span className={`lk-pill max-w-[180px] border-0 px-1.5 font-mono ${modelCls}`}><Cpu className="h-2.5 w-2.5 shrink-0" /><span className="truncate">{em.model}</span></span>}
            {em.effort && <span className={`${MINI_TAG} bg-zinc-100 font-mono text-[9px] uppercase text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400`}>{em.effort}</span>}
          </div>

          {item.isSharedLockEmptyScopeRisk && (
            <div title={t("共享锁任务未限定写入范围，运行时将按全仓文件锁控制并发", "Shared-lock task has no write scope and acquires a broad lock at runtime")} className="lk-pill mt-1.5 border-amber-500/30 bg-amber-500/10 px-1.5 text-amber-800 dark:text-amber-200">
              <AlertTriangle className="h-2.5 w-2.5 shrink-0" />{t("未限定写入范围（共享锁）", "Empty write scope (shared lock)")}
            </div>
          )}

          {showTechDetails && (
            <>
              <div className="mt-2 flex flex-wrap items-center gap-1">
                <TaskStatusPill status={item.status} />
                <AuthorBadge authorType={item.authorType} />
                {item.requiresHumanConfirmation && <HumanConfirmBadge />}
                <IsolationBadge mode={item.isolationMode} />
              </div>
              {item.worktreeBranch && (
                <div title={item.worktreeBranch} className="mt-1.5 flex items-center gap-1 truncate lk-mono-2xs text-teal-600 dark:text-teal-400">
                  <GitFork className="h-2.5 w-2.5 shrink-0" /><span className="truncate">{item.worktreeBranch}</span>
                </div>
              )}
              {!item.isSharedLockEmptyScopeRisk && item.writeScope.length > 0 && (
                <div title={item.writeScope.join(", ")} className="mt-1.5 flex flex-wrap items-center gap-1">
                  {item.writeScope.slice(0, 2).map((s) => <span key={s} className={`${MINI_TAG} max-w-[190px] truncate bg-zinc-100 font-mono text-zinc-600 dark:bg-zinc-800 dark:text-zinc-400`}>{s}</span>)}
                  {item.writeScope.length > 2 && <span className="rounded bg-zinc-100 px-1 py-0.5 font-mono text-[9px] text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400">+{item.writeScope.length - 2}</span>}
                </div>
              )}
            </>
          )}
        </div>

        {(depPreview || unlockPreview || (showTechDetails && (item.upstreamHandoffCount > 0 || item.totalContextDocCount > 0))) && (
          <div className="mt-2 space-y-1 border-t border-zinc-100 pt-1.5 text-[10px] dark:border-zinc-800">
            {depPreview && (
              <div title={`${t("等待前置", "Depends on")}: ${depPreview.tooltip}`} className="flex items-center gap-1 truncate lk-tx-sub">
                <CornerDownRight className="h-2.5 w-2.5 shrink-0 text-zinc-400" />
                <span className="shrink-0 font-medium">{t("等待前置:", "Depends on:")}</span>
                <span className="truncate lk-tx">{depPreview.label}{depPreview.overflow > 0 ? ` +${depPreview.overflow}` : ""}</span>
              </div>
            )}
            {unlockPreview && (
              <div title={`${t("完成后解锁", "Unlocks")}: ${unlockPreview.tooltip}`} className="flex items-center gap-1 truncate text-indigo-600 dark:text-indigo-300">
                <ArrowUpRight className="h-2.5 w-2.5 shrink-0" />
                <span className="shrink-0 font-medium">{t("完成后解锁:", "Unlocks:")}</span>
                <span className="truncate">{unlockPreview.label}{unlockPreview.overflow > 0 ? ` +${unlockPreview.overflow}` : ""}</span>
              </div>
            )}
            {showTechDetails && (item.upstreamHandoffCount > 0 || item.totalContextDocCount > 0) && (
              <div className="flex flex-wrap items-center gap-2 lk-tx-sub">
                {item.upstreamHandoffCount > 0 && <span title={item.upstreamHandoffTitles.join(", ")} className="inline-flex items-center gap-0.5"><ArrowUpRight className="h-2.5 w-2.5 text-indigo-400" />{t(`上游交接 ${item.upstreamHandoffCount}`, `${item.upstreamHandoffCount} handoff${item.upstreamHandoffCount > 1 ? "s" : ""}`)}</span>}
                {item.totalContextDocCount > 0 && <span title={t(`置顶 ${item.pinnedDocCount} · 任务相关 ${item.scopedDocCount}`, `Pinned ${item.pinnedDocCount} · Scoped ${item.scopedDocCount}`)} className="inline-flex items-center gap-0.5"><FileText className="h-2.5 w-2.5 text-zinc-400" />{t(`文档 ${item.totalContextDocCount}`, `${item.totalContextDocCount} doc${item.totalContextDocCount > 1 ? "s" : ""}`)}</span>}
              </div>
            )}
          </div>
        )}
      </div>
    );
  };

  const resettableCount = preview?.resettableTasksCount ?? 0;
  const resumeCount = preview?.kpis.resumeCheckpointCount ?? 0;
  const autoSplitCount = Math.max(preview?.kpis.autoDecomposeCount ?? 0, preview?.unexpandedHumanLeafIds.length ?? 0);
  const blockingErrors = preview?.groupedDiagnostics.blockingErrors ?? [];
  const actionableWarnings = preview?.groupedDiagnostics.actionableWarnings ?? [];
  const backgroundInfos = preview?.groupedDiagnostics.backgroundInfos ?? [];
  const primaryMode: "live" | "mock" = isOfflineDemo ? "mock" : "live";
  const canStart = Boolean(plan && !plan.has_errors && !starting);

  type HeaderPill = { key: string; cls: string; label: string; Icon?: typeof Sparkles; title?: string };
  const headerPills: HeaderPill[] = preview ? ([
    preview.kpis.skipDoneCount > 0 ? { key: "skip", cls: "bg-zinc-100 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-400", label: t(`跳过已完成 ${preview.kpis.skipDoneCount}`, `${preview.kpis.skipDoneCount} skipped`) } : null,
    resumeCount > 0 ? { key: "resume", cls: "bg-sky-500/10 font-medium text-sky-800 dark:bg-sky-500/10 dark:text-sky-300", label: t(`续跑断点 ${resumeCount}`, `${resumeCount} resume`) } : null,
    preview.kpis.resetRerunCount > 0 ? { key: "reset", cls: "bg-amber-500/10 font-medium text-amber-800 dark:bg-amber-500/10 dark:text-amber-300", label: t(`重置重跑 ${preview.kpis.resetRerunCount}`, `${preview.kpis.resetRerunCount} reset`) } : null,
    autoSplitCount > 0 ? { key: "split", cls: "bg-indigo-500/10 font-medium text-indigo-700 dark:bg-indigo-500/10 dark:text-indigo-300", Icon: Sparkles, label: t(`自动拆解 ${autoSplitCount}`, `${autoSplitCount} auto-split`), title: t(`含 ${autoSplitCount} 个未拆解任务：启动时将自动拆分 1 层子任务（≤ 3 个），完成后需人工确认推进。`, `${autoSplitCount} unexpanded task(s): agents will auto-split 1 layer (≤ 3 subtasks) on launch with human review.`) } : null,
    blockingErrors.length > 0 ? { key: "err", cls: "bg-rose-500/10 font-medium text-rose-700 dark:text-rose-300", Icon: AlertOctagon, label: t(`${blockingErrors.length} 个错误`, `${blockingErrors.length} error${blockingErrors.length > 1 ? "s" : ""}`) } : null,
    actionableWarnings.length > 0 ? { key: "warn", cls: "bg-amber-500/10 font-medium text-amber-800 dark:text-amber-300", Icon: AlertTriangle, label: t(`${actionableWarnings.length} 个提示`, `${actionableWarnings.length} warning${actionableWarnings.length > 1 ? "s" : ""}`) } : null,
  ] as Array<HeaderPill | null>).filter((x): x is HeaderPill => x !== null) : [];

  const taskGroups = [
    { key: "leaf", tasks: leafTasks, boxCls: "border-teal-500/30 bg-teal-50 dark:bg-teal-500/10", badgeCls: "bg-teal-500/10 text-teal-700 dark:text-teal-300", Icon: Layers, title: t(`叶子任务 (${leafTasks.length})`, `Leaf Tasks (${leafTasks.length})`), hint: preview?.executionMode.isSequentialSingleWindow ? t("同一对话窗口按序串行执行 · 完成后按策略验收", "Executed sequentially in one shared conversation window") : t("优先并行执行 · 完成后按策略验收", "Executed first in parallel") },
    { key: "rollup", tasks: rollupTasks, boxCls: "border-violet-500/30 bg-violet-50 dark:bg-violet-500/10", badgeCls: "bg-violet-500/10 text-violet-700 dark:text-violet-300", Icon: ArrowUpRight, title: t(`父节点汇总任务 (${rollupTasks.length})`, `Parent Roll-up Tasks (${rollupTasks.length})`), hint: t("依赖前置全部完成后自动解锁", "Automatically unlocked when prerequisites complete") },
  ].filter((g) => g.tasks.length > 0);

  const moreModeItems = [
    { mode: "pull" as const, Icon: Play, title: t("仅入队", "Queue Only"), desc: t("仅创建任务队列，等待外部 MCP 智能体手动认领。", "Create the task queue without auto-launching; external MCP agents claim tasks manually.") },
    { mode: "mock" as const, Icon: Bot, title: t("模拟运行", "Demo Run"), desc: t("仅用 Mock 演练流程，不调用真实智能体或修改代码。", "Dry-run with mock agents to preview workflow flow without real execution.") },
  ];

  return (
    <div role="dialog" aria-modal="true" className="fixed inset-0 z-50 flex items-center justify-center bg-zinc-950/50 p-4 backdrop-blur-xs" onClick={onClose}>
      <div onClick={(e) => e.stopPropagation()} className="lk-card flex max-h-[90vh] w-full max-w-4xl flex-col p-0 shadow-2xl dark:bg-zinc-900">
        <div className="rounded-t-2xl border-b border-zinc-200 px-5 py-3.5 dark:border-zinc-800">
          <div className="flex items-start justify-between gap-3">
            <div className="flex min-w-0 items-start gap-2.5">
              <div className="mt-0.5 flex h-8 w-8 shrink-0 items-center justify-center rounded-lg bg-indigo-500/10 text-indigo-600 dark:text-indigo-400"><Workflow className="h-4 w-4" /></div>
              <div className="min-w-0 space-y-1">
                <div className="lk-row flex-wrap">
                  <h2 className="lk-heading">{t("确认运行", "Confirm Run")}</h2>
                  {workspaceBadge && (
                    <span title={workspaceBadge.rootPath || workspaceBadge.name} className="lk-pill max-w-xs bg-zinc-50 px-2 py-0.5 text-[11px] dark:bg-zinc-950">
                      <FolderGit2 className="lk-ico-xs text-indigo-500" /><span className="truncate">{workspaceBadge.name}</span>
                    </span>
                  )}
                </div>
                <p title={entryTaskIds.map((id) => { const tk = taskMap.get(id); return tk ? resolveReadableTaskTitle(tk).fullTitle : id; }).join(", ")} className="truncate text-xs text-zinc-600 dark:text-zinc-400">
                  {t("入口任务：", "Entry:")}{" "}
                  <span className="font-medium lk-tx-strong">
                    {preview ? preview.entryTasks.map((item) => item.title).join(", ") : entryTaskIds.map((id) => { const tk = taskMap.get(id); return tk ? resolveReadableTaskTitle(tk).displayTitle : id; }).join(", ")}
                  </span>
                </p>
                {!loading && preview && (
                  <div className="flex flex-wrap items-center gap-1.5 pt-0.5 text-[11px] lk-tx-sub">
                    <span className="font-medium lk-tx">
                      {preview.kpis.rollupCount > 0
                        ? t(`将执行 ${preview.kpis.executeCount} 个任务（${preview.kpis.leafCount} 叶子 · ${preview.kpis.rollupCount} 汇总）`, `${preview.kpis.executeCount} task(s) to run (${preview.kpis.leafCount} leaf · ${preview.kpis.rollupCount} rollup)`)
                        : t(`将执行 ${preview.kpis.executeCount} 个任务`, `${preview.kpis.executeCount} task(s) to run`)}
                    </span>
                    {headerPills.map(({ key, cls, label, Icon, title }) => (
                      <span key={key} title={title} className={`inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 ${cls}`}>{Icon && <Icon className="lk-ico-xs" />}{label}</span>
                    ))}
                  </div>
                )}
              </div>
            </div>
            <button type="button" onClick={onClose} aria-label={t("关闭", "Close")} className="lk-icon-btn shrink-0"><X className="h-4 w-4" /></button>
          </div>
        </div>

        <div className="min-h-0 flex-1 space-y-4 overflow-y-auto p-5">
          {loading && <LazyFallback label={t("正在整理执行任务并检查运行条件...", "Preparing execution plan and checking workspace...")} />}
          {error && <div className="rounded-xl border border-rose-500/30 bg-rose-500/10 p-3 text-xs text-rose-700 dark:text-rose-300">{error}</div>}

          {!loading && plan && preview && (
            <>
              {(blockingErrors.length > 0 || actionableWarnings.length > 0) && (
                <div className="space-y-2">
                  {blockingErrors.map((d, i) => renderDiagnosticCard(d, i, showTechDetails))}
                  {actionableWarnings.map((d, i) => renderDiagnosticCard(d, i, showTechDetails))}
                </div>
              )}

              <div className={`lk-subcard space-y-2.5 px-3 py-2.5 text-xs ${preview.executionMode.isSequentialSingleWindow ? "border-indigo-400/50 bg-indigo-500/8 text-indigo-950 dark:border-indigo-500/35 dark:bg-indigo-500/12 dark:text-indigo-100" : "lk-tx"}`}>
                <div className="lk-row-between gap-2.5">
                  <div className="min-w-0 flex-1 space-y-0.5">
                    <div className="flex items-center gap-1.5 font-semibold">
                      {preview.executionMode.isSequentialSingleWindow ? <ListOrdered className="lk-ico text-indigo-500" /> : <GitFork className="lk-ico text-teal-500" />}
                      <span>{preview.executionMode.badgeLabel}</span>
                    </div>
                    <p className="text-[11px] leading-snug opacity-85">{preview.executionMode.summaryHint}</p>
                  </div>
                  <div role="group" aria-label={t("本次执行策略", "Execution strategy for this run")} className="lk-panel inline-flex shrink-0 rounded-lg p-0.5 text-[11px]">
                    {([
                      ["sequential_single_window", ListOrdered, t("顺序单窗（默认）", "Sequential (Default)"), "bg-indigo-600 text-white shadow-2xs dark:bg-indigo-500 dark:text-white"],
                      ["parallel", GitFork, t("并行", "Parallel"), "bg-zinc-900 text-white shadow-2xs dark:bg-zinc-100 dark:text-zinc-950"],
                    ] as const).map(([mode, Icon, label, activeCls]) => (
                      <button key={mode} type="button" aria-pressed={executionMode === mode} onClick={() => setExecutionMode(mode)} className={`inline-flex items-center gap-1 rounded-md px-2.5 py-1 font-medium transition ${executionMode === mode ? activeCls : "text-zinc-500 hover:text-zinc-900 dark:text-zinc-400 dark:hover:text-zinc-100"}`}>
                        <Icon className="h-3 w-3" />{label}
                      </button>
                    ))}
                  </div>
                </div>
                {preview.executionMode.isSequentialSingleWindow && preview.executionMode.queueOrder.length > 0 && (
                  <div className="flex flex-wrap items-center gap-1.5 border-t border-indigo-300/35 pt-2 text-[11px] dark:border-indigo-500/25">
                    <span className="inline-flex shrink-0 items-center gap-1 font-medium opacity-80"><MessageSquare className="h-3 w-3" />{t("顺序队列：", "Queue:")}</span>
                    {preview.executionMode.queueOrder.map((ref, idx) => (
                      <span key={`seq-${ref.id}`} className="inline-flex items-center gap-1">
                        <button type="button" onClick={() => focusTask(ref.id)} title={t(`点击定位任务 #${idx + 1}: ${ref.title}`, `Locate task #${idx + 1}: ${ref.title}`)} className={`inline-flex max-w-[180px] items-center gap-1 rounded-md border px-1.5 py-0.5 text-[10px] font-medium transition ${highlightedTaskId === ref.id ? "border-indigo-600 bg-indigo-600 text-white" : "border-indigo-300/60 bg-white/80 text-indigo-900 hover:bg-white dark:border-indigo-500/40 dark:bg-zinc-900/70 dark:text-indigo-200 dark:hover:bg-zinc-900"}`}>
                          <span className="font-mono font-semibold">#{idx + 1}</span><span className="truncate">{ref.title}</span>
                        </button>
                        {idx < preview.executionMode.queueOrder.length - 1 && <ArrowRight className="h-3 w-3 shrink-0 opacity-60" />}
                      </span>
                    ))}
                  </div>
                )}
              </div>

              <div className={`lk-subcard lk-row-between gap-2.5 px-3 py-2.5 text-xs ${runMode === "turbo" ? "border-amber-500/30 bg-amber-500/10 text-amber-950 dark:border-amber-500/30 dark:bg-amber-500/10 dark:text-amber-100" : "lk-tx"}`}>
                <div className="min-w-0 flex-1 space-y-0.5">
                  <div className="flex items-center gap-1.5 font-semibold">
                    {runMode === "turbo" ? <Zap className="lk-ico fill-current text-amber-500" /> : <ShieldCheck className="lk-ico text-indigo-500" />}
                    <span>{preview.runMode.badgeLabel}</span>
                  </div>
                  <p className="text-[11px] leading-snug opacity-85">{preview.runMode.summaryHint}</p>
                </div>
                <div role="group" aria-label={t("本次运行模式", "Run mode for this run")} className="lk-panel inline-flex shrink-0 rounded-lg p-0.5 text-[11px]">
                  {([
                    ["default", ShieldCheck, t("默认 (人工评审)", "Default"), "bg-zinc-900 text-white shadow-2xs dark:bg-zinc-100 dark:text-zinc-950", "text-zinc-500 hover:text-zinc-900 dark:text-zinc-400 dark:hover:text-zinc-100"],
                    ["turbo", Zap, t("Turbo (自动评审合并)", "Turbo"), "bg-amber-500 text-white shadow-2xs dark:bg-amber-500 dark:text-zinc-950", "text-zinc-500 hover:text-amber-600 dark:text-zinc-400 dark:hover:text-amber-300"],
                  ] as const).map(([mode, Icon, label, activeCls, idleCls]) => (
                    <button key={mode} type="button" aria-pressed={runMode === mode} onClick={() => setRunMode(mode)} className={`inline-flex items-center gap-1 rounded-md px-2.5 py-1 font-medium transition ${runMode === mode ? activeCls : idleCls}`}>
                      <Icon className={`h-3 w-3 ${mode === "turbo" && runMode === "turbo" ? "fill-current" : ""}`} />{label}
                    </button>
                  ))}
                </div>
              </div>

              {(resettableCount > 0 || resumeCount > 0 || overlappingActiveRuns.length > 0) && (() => {
                const overlapIds = overlappingActiveRuns.map((r) => `#${shortId(r.id)}`).join(t("、", ", "));
                const hasOverlap = overlappingActiveRuns.length > 0;
                const fullTooltip = resetDoneTasks
                  ? t(`重置重跑：将清空 ${resettableCount} 个已完成、失败、卡住或阻塞任务的状态与断点并从头重新执行。${hasOverlap ? `同时将中断旧运行（${overlapIds}）。` : ""}`, `Reset & Rerun: clears checkpoints on ${resettableCount} done/failed/stalled/blocked task(s) and runs from scratch.${hasOverlap ? ` Also supersedes active run(s) (${overlapIds}).` : ""}`)
                  : t(`续跑断点：保留已完成进度与工作树改动${resumeCount > 0 ? `（${resumeCount} 项续跑）` : ""}。${hasOverlap ? `将自动中断并接管 ${overlappingActiveRuns.length} 个重叠运行（${overlapIds}）。` : ""}`, `Resume Checkpoint: preserves completed progress and worktree edits${resumeCount > 0 ? ` (${resumeCount} resumable)` : ""}.${hasOverlap ? ` Supersedes ${overlappingActiveRuns.length} overlapping run(s) (${overlapIds}).` : ""}`);
                const shortHint = resetDoneTasks
                  ? t(`清空 ${resettableCount} 项已有进度/断点并从头重跑${hasOverlap ? ` · 接管 ${overlapIds}` : ""}`, `Clears ${resettableCount} task checkpoint(s) and reruns from scratch${hasOverlap ? ` · supersedes ${overlapIds}` : ""}`)
                  : hasOverlap
                    ? t(`将接管 ${overlappingActiveRuns.length} 个重叠运行（${overlapIds}），保留已完成进度与工作树断点`, `Supersedes ${overlappingActiveRuns.length} overlapping run(s) (${overlapIds}), keeping checkpoints`)
                    : t(`保留已完成进度与工作树断点（${resumeCount} 项续跑 / ${resettableCount} 项已有状态）`, `Preserves completed progress & worktree checkpoints (${resumeCount} resumable / ${resettableCount} with state)`);
                const barCls = resetDoneTasks ? "border-amber-500/30 bg-amber-500/10 text-amber-900 dark:text-amber-200" : hasOverlap ? "border-sky-500/30 bg-sky-500/10 text-sky-900 dark:text-sky-200" : "lk-tx";

                return (
                  <div title={fullTooltip} className={`lk-subcard flex flex-wrap items-center gap-2 px-3 py-2 text-xs ${barCls}`}>
                    {resettableCount > 0 || resumeCount > 0 ? (
                      <div className="inline-flex shrink-0 rounded-lg bg-black/5 p-0.5 text-[11px] dark:bg-white/10">
                        {([
                          [false, t("续跑断点", "Resume"), "bg-white text-zinc-900 shadow-2xs dark:bg-zinc-800 dark:text-zinc-100"],
                          [true, t("重置重跑", "Reset & Rerun"), "bg-amber-600 text-white shadow-2xs"],
                        ] as const).map(([val, label, activeCls]) => (
                          <button key={String(val)} type="button" aria-pressed={resetDoneTasks === val} onClick={() => { setResetTouched(true); setResetDoneTasks(val); }} className={`rounded-md px-2 py-0.5 font-medium transition ${resetDoneTasks === val ? activeCls : SEG_IDLE}`}>{label}</button>
                        ))}
                      </div>
                    ) : (
                      <RotateCcw className="lk-ico text-sky-600 dark:text-sky-400" />
                    )}
                    <span className="min-w-0 flex-1 truncate text-[11px] opacity-90">{shortHint}</span>
                  </div>
                );
              })()}

              <div>
                <div className="lk-row-between mb-3">
                  <div className="lk-row flex-wrap">
                    <h3 className="text-xs font-semibold lk-tx">{preview.executionMode.isSequentialSingleWindow ? t("执行任务清单（顺序单窗 · Bottom-Up）", "Execution Plan (Sequential Single-Window)") : t("执行任务清单 (Bottom-Up DAG)", "Execution Plan (Bottom-Up DAG)")}</h3>
                    <span className="lk-muted">{preview.executionMode.isSequentialSingleWindow ? t("按 #1 → #2 → #3 在同一对话窗口串行沟通 · 自动研判反问并增量调整下步内容", "Tasks run #1 → #2 → #3 sequentially in one shared window · auto-triages questions & adjusts next steps") : t("叶子任务优先并行 · 前置完成后自动解锁上层父任务", "Leaves run in parallel first · Parents unlock automatically as prerequisites complete")}</span>
                    {highlightedTaskId && <button type="button" onClick={() => setHighlightedTaskId(null)} className="rounded-md bg-indigo-500/10 px-2 py-0.5 text-[10px] font-medium text-indigo-600 transition hover:bg-indigo-500/20 dark:text-indigo-300">{t("清除高亮", "Clear highlight")}</button>}
                  </div>
                  <label className="inline-flex cursor-pointer items-center gap-1.5 text-[11px] text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200">
                    <input type="checkbox" checked={showTechDetails} onChange={(e) => setShowTechDetails(e.target.checked)} className="accent-indigo-600" />
                    {t("显示技术细节", "Show technical details")}
                  </label>
                </div>

                {preview.tasks.length === 0 ? (
                  <EmptyState title={t("存在阻塞错误，请先按上方提示调整任务后再运行。", "No runnable tasks available. Resolve the blocking error(s) above first.")} />
                ) : (
                  <div className="space-y-3.5">
                    {taskGroups.map(({ key, tasks, boxCls, badgeCls, Icon, title, hint }) => (
                      <div key={key} className={`rounded-xl border p-3 ${boxCls}`}>
                        <div className="lk-row mb-2.5 flex-wrap">
                          <span className={`inline-flex items-center gap-1 rounded-md px-2 py-0.5 text-[11px] font-semibold ${badgeCls}`}><Icon className="h-3 w-3" />{title}</span>
                          <span className="lk-muted">{hint}</span>
                        </div>
                        <div className={`grid gap-2.5 ${tasks.length === 1 ? "grid-cols-1" : "grid-cols-1 sm:grid-cols-2"}`}>{tasks.map(renderTaskCard)}</div>
                      </div>
                    ))}
                  </div>
                )}
              </div>

              <details className="lk-panel group">
                <summary className="lk-row-between cursor-pointer list-none px-3.5 py-2.5 text-xs font-medium text-zinc-600 hover:text-zinc-900 dark:text-zinc-400 dark:hover:text-zinc-200">
                  <span className="inline-flex flex-wrap items-center gap-2">
                    <SlidersHorizontal className="h-3.5 w-3.5 text-zinc-400" />
                    <span>{t("高级设置与编译详情", "Advanced Settings & Technical Details")}</span>
                    {!includePinned && <span className="rounded-md bg-indigo-500/10 px-1.5 py-0.5 text-[10px] font-medium text-indigo-700 dark:text-indigo-300">{t("已调整选项", "Customized")}</span>}
                    <span className="text-[11px] font-normal text-zinc-400">{t(`上下文 · ${backgroundInfos.length} 说明 · ${preview.kpis.contextDocCount} 文档 · ${preview.channels.length} 频道`, `Context · ${backgroundInfos.length} notes · ${preview.kpis.contextDocCount} docs · ${preview.channels.length} channels`)}</span>
                  </span>
                  <ChevronDown className="lk-ico text-zinc-400 transition group-open:rotate-180" />
                </summary>

                <div className="divide-y divide-zinc-200 border-t border-zinc-200 dark:divide-zinc-800 dark:border-zinc-800">
                  <div className="lk-row-between bg-zinc-50 px-3.5 py-3 text-xs dark:bg-zinc-950">
                    <label className="flex cursor-pointer items-center gap-1.5 text-[11px] lk-tx">
                      <input type="checkbox" checked={includePinned} onChange={(e) => setIncludePinned(e.target.checked)} className="accent-indigo-600" />
                      {t("注入置顶上下文", "Include pinned context")}
                    </label>
                    <span className="lk-mono-2xs text-zinc-400">plan_hash: {plan.plan_hash}</span>
                  </div>

                  {backgroundInfos.length > 0 && (
                    <div className="space-y-2 p-3.5">
                      <div className="flex items-center gap-1.5 text-[11px] font-semibold lk-tx"><Info className="h-3.5 w-3.5 text-zinc-400" />{t(`常规编译说明 (${backgroundInfos.length})`, `Routine Plan Notes (${backgroundInfos.length})`)}</div>
                      <div className="space-y-2">{backgroundInfos.map((d, i) => renderDiagnosticCard(d, i, true))}</div>
                    </div>
                  )}

                  {preview.contextPlanRows.length > 0 && (
                    <div>
                      <div className={SUB_BANNER}><FileText className="h-3.5 w-3.5 text-indigo-500" />{t(`上下文注入计划 (${preview.contextPlanRows.length} 任务 · ${preview.kpis.contextDocCount} 文档)`, `Context Injection Plan (${preview.contextPlanRows.length} tasks · ${preview.kpis.contextDocCount} docs)`)}</div>
                      <div className="overflow-x-auto">
                        <table className="w-full text-left text-xs">
                          <thead className={THEAD_CLS}><tr><th className={TH_CLS}>{t("任务", "Task")}</th><th className={TH_CLS}>{t("置顶文档", "Pinned Docs")}</th><th className={TH_CLS}>{t("相关文档", "Scoped Docs")}</th><th className={TH_CLS}>{t("上游交接", "Upstream Handoffs")}</th></tr></thead>
                          <tbody className={TBODY_CLS}>
                            {preview.contextPlanRows.map((row) => (
                              <tr key={row.taskId}>
                                <td className={`${TD_CLS} font-medium lk-tx-strong`}><button type="button" onClick={() => focusTask(row.taskId)} className={TASK_LINK}>{row.taskTitle}</button></td>
                                <td className={TD_CLS}><ChipCell emptyLabel={noneLabel} isEmpty={row.pinnedDocs.length === 0}>{row.pinnedDocs.map((doc) => <span key={doc.id} title={doc.slug} className={`${MINI_TAG} bg-amber-500/10 font-medium text-amber-800 dark:text-amber-300`}>{doc.title}</span>)}</ChipCell></td>
                                <td className={TD_CLS}><ChipCell emptyLabel={noneLabel} isEmpty={row.scopedDocs.length === 0}>{row.scopedDocs.map((doc) => <span key={doc.id} title={doc.slug} className={`${MINI_TAG} bg-zinc-100 text-zinc-700 dark:bg-zinc-800 dark:text-zinc-300`}>{doc.title}</span>)}</ChipCell></td>
                                <td className={TD_CLS}><ChipCell emptyLabel={noneLabel} isEmpty={row.upstreamHandoffs.length === 0}>{row.upstreamHandoffs.map((up) => <button key={up.id} type="button" onClick={() => up.orderIndex !== null && focusTask(up.id)} className={`${MINI_TAG} bg-indigo-500/10 font-medium text-indigo-700 transition hover:bg-indigo-500/20 dark:text-indigo-300`}>{up.title}</button>)}</ChipCell></td>
                              </tr>
                            ))}
                          </tbody>
                        </table>
                      </div>
                    </div>
                  )}

                  {(preview.channels.length > 0 || preview.visibilityRows.length > 0) && (
                    <div>
                      <div className={SUB_BANNER}><MessageSquare className="h-3.5 w-3.5 text-indigo-500" />{t(`可见性与频道预算 (${preview.channels.length} 频道 · ${preview.visibilityRows.length} 节点)`, `Visibility & Channel Budgets (${preview.channels.length} channels · ${preview.visibilityRows.length} tasks)`)}</div>
                      {preview.channels.length > 0 && (
                        <div className="grid gap-2 p-3.5 sm:grid-cols-2">
                          {preview.channels.map((ch) => (
                            <div key={ch.rawName} className="lk-subcard p-2.5 text-xs">
                              <div className="flex items-start justify-between gap-2">
                                <span title={ch.rawName} className="min-w-0 truncate font-medium lk-tx-strong">{ch.displayName}</span>
                                <span className="lk-badge shrink-0 bg-indigo-500/10 font-mono text-indigo-700 dark:text-indigo-300">{t(`预算 ${ch.messageBudget}`, `Budget ${ch.messageBudget}`)}</span>
                              </div>
                              <p className="mt-1 lk-muted">{ch.topic}</p>
                              {ch.participants.length > 0 && (
                                <div className="mt-1.5 flex flex-wrap gap-1">{ch.participants.map((p) => <span key={`${ch.rawName}-${p.id}`} className={`${MINI_TAG} bg-white text-zinc-600 shadow-2xs dark:bg-zinc-900 dark:text-zinc-300`}>{p.title}</span>)}</div>
                              )}
                            </div>
                          ))}
                        </div>
                      )}
                      {preview.visibilityRows.length > 0 && (
                        <div className="overflow-x-auto border-t border-zinc-200 dark:border-zinc-800">
                          <table className="w-full text-left text-xs">
                            <thead className={THEAD_CLS}><tr><th className={TH_CLS}>{t("任务", "Task")}</th><th className={TH_CLS}>{t("发现模式", "Mode")}</th><th className={TH_CLS}>{t("可见同伴", "Visible Peers")}</th><th className={TH_CLS}>{t("可见频道", "Visible Channels")}</th></tr></thead>
                            <tbody className={TBODY_CLS}>
                              {preview.visibilityRows.map((vis) => (
                                <tr key={vis.taskId}>
                                  <td className={`${TD_CLS} font-medium lk-tx-strong`}><button type="button" onClick={() => focusTask(vis.taskId)} className={TASK_LINK}>{vis.taskTitle}</button></td>
                                  <td className={`${TD_CLS} text-[11px] text-zinc-600 dark:text-zinc-400`}>{discoveryModeLabel(vis.discoveryMode)}</td>
                                  <td className={`${TD_CLS} lk-muted`}>{vis.visiblePeers.length === 0 ? noneLabel : vis.visiblePeers.map((p) => p.title).join(", ")}</td>
                                  <td className={TD_CLS}><div className="flex flex-wrap gap-1">{vis.visibleChannels.map((ch) => <span key={`${vis.taskId}-${ch.rawName}`} title={ch.rawName} className={`${MINI_TAG} bg-zinc-100 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300`}>{ch.displayName}</span>)}</div></td>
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

        <div className="rounded-b-2xl border-t border-zinc-200 bg-zinc-50 px-5 py-3 dark:border-zinc-800 dark:bg-zinc-950">
          {showModelPicker && (
            <div className="lk-panel mb-3 space-y-2 p-3">
              <div className="lk-row-between">
                <span className="text-[11px] font-medium lk-tx">{t("本次运行默认引擎与模型", "Default Provider & Model for This Run")}</span>
                <div className="lk-row">
                  {defaultModelSummary.isCustomOverride && <button type="button" onClick={resetModelOverride} className="lk-btn-ghost px-1.5 py-0.5 text-[11px]">{t("恢复默认", "Reset")}</button>}
                  <button type="button" onClick={() => setShowModelPicker(false)} className="lk-icon-btn h-6 w-6" aria-label={t("收起模型选择", "Close model selector")}><X className="h-3.5 w-3.5" /></button>
                </div>
              </div>
              <div className="flex flex-wrap items-center gap-2">
                <select
                  aria-label={t("默认执行引擎", "Default Provider")}
                  value={override.provider}
                  onChange={(e) => {
                    const provider = e.target.value as AgentProvider | "";
                    setOverride((prev) => ({ ...prev, provider, model: provider ? findProviderPreset(presets, provider)?.default_model ?? "" : "" }));
                  }}
                  className="lk-input w-auto text-[11px]"
                >
                  <option value="">{t("自动选择 (Auto)", "Auto")}</option>
                  {presets.map((p) => <option key={p.provider} value={p.provider}>{p.label}</option>)}
                </select>
                <ModelSelector ariaLabel={t("默认模型", "Default Model")} value={override.model} onChange={(model) => setOverride((p) => ({ ...p, model }))} presets={presets} provider={override.provider} placement="top" allowEmpty emptyLabel={t("自动 / 跟随任务配置", "Auto / Follow task")} placeholder={t("浏览全部模型（含档位与具体模型）", "Browse all models & tiers...")} className="w-56" dropdownClassName="w-80 sm:w-96" onRefreshModels={store.refreshAntigravityModels} refreshingModels={store.antigravityModelsRefreshing} autoRefreshOnOpen />
                <select aria-label={t("默认推理强度", "Default Effort")} value={override.effort} onChange={(e) => setOverride((p) => ({ ...p, effort: e.target.value as ReasoningEffort | "" }))} className="lk-input w-auto text-[11px]">
                  <option value="">{t("推理强度：默认", "Effort: Default")}</option>
                  {EFFORTS.map(([v, l]) => <option key={v} value={v}>{l}</option>)}
                </select>
              </div>
              <ModelTierCorrespondenceHint provider={override.provider} selectedModel={override.model} onSelectModel={(model) => setOverride((p) => ({ ...p, model }))} preset={antigravityPreset} compact />
            </div>
          )}

          <div className="lk-row-between gap-2.5">
            <div className="flex min-w-0 flex-wrap items-center gap-2 text-xs">
              {loading ? (
                <span className="inline-flex items-center gap-1.5 lk-tx-sub"><span className="h-2 w-2 animate-pulse rounded-full bg-indigo-500" /><span>{t("准备中...", "Preparing...")}</span></span>
              ) : plan && !plan.has_errors ? (
                <span title={isOfflineDemo ? t("离线演示模式，点击将模拟演练流程", "Offline demo mode — runs a local simulation") : t("已就绪，可开始运行", "Ready to run")} className="inline-flex items-center text-emerald-500"><CheckCircle2 className="lk-ico" /></span>
              ) : (
                <span className="inline-flex items-center gap-1 text-rose-600 dark:text-rose-400"><AlertOctagon className="lk-ico" /><span className="font-medium">{t("存在阻塞错误", "Blocking errors")}</span></span>
              )}

              <button
                type="button"
                aria-expanded={showModelPicker}
                title={t("点击自定义本次运行的默认引擎与模型", "Customize default provider & model for this run")}
                onClick={() => setShowModelPicker((v) => !v)}
                className={`lk-btn-secondary max-w-[260px] px-2.5 py-1 text-[11px] sm:max-w-[320px] ${showModelPicker || defaultModelSummary.isCustomOverride ? "border-indigo-500/30 bg-indigo-500/10 text-indigo-700 hover:bg-indigo-500/20 hover:text-indigo-700 dark:border-indigo-500/30 dark:bg-indigo-500/10 dark:text-indigo-300" : ""}`}
              >
                <Cpu className="lk-ico-xs opacity-75" /><span className="truncate">{defaultModelSummary.label}</span><ChevronDown className={`lk-ico-xs opacity-70 transition ${showModelPicker ? "rotate-180" : ""}`} />
              </button>

              {defaultModelSummary.isCustomOverride && !showModelPicker && (
                <button type="button" onClick={resetModelOverride} className="lk-btn-ghost px-1.5 py-0.5 text-[11px]">{t("恢复默认", "Reset")}</button>
              )}
            </div>

            <div className="flex shrink-0 flex-wrap items-center gap-2">
              <button type="button" onClick={onClose} className="lk-btn-ghost">{t("取消", "Cancel")}</button>
              <div ref={moreMenuRef} className="relative">
                <button type="button" disabled={!canStart} aria-haspopup="menu" aria-expanded={showMoreModes} onClick={() => setShowMoreModes((v) => !v)} className="lk-btn-secondary gap-1">
                  {t("更多启动方式", "More Options")}<ChevronDown className={`h-3.5 w-3.5 text-zinc-400 transition ${showMoreModes ? "rotate-180" : ""}`} />
                </button>
                {showMoreModes && (
                  <div role="menu" className="lk-panel absolute right-0 bottom-full z-40 mb-2 w-72 p-1.5 shadow-xl">
                    {moreModeItems.map(({ mode, Icon, title, desc }) => (
                      <button key={mode} type="button" role="menuitem" disabled={!canStart} onClick={() => void handleStart(mode)} className="flex w-full items-start gap-2.5 rounded-lg px-2.5 py-2 text-left transition hover:bg-zinc-100 disabled:opacity-40 dark:hover:bg-zinc-800">
                        <Icon className="mt-0.5 lk-ico text-zinc-500" />
                        <span className="min-w-0"><span className="block text-xs font-medium lk-tx-strong">{title}</span><span className="mt-0.5 block text-[11px] leading-snug lk-tx-sub">{desc}</span></span>
                      </button>
                    ))}
                  </div>
                )}
              </div>
              <button type="button" disabled={!canStart} onClick={() => void handleStart(primaryMode)} className="lk-btn-primary px-4 shadow-xs">
                {isOfflineDemo ? <Bot className="h-3.5 w-3.5" /> : <Play className="h-3.5 w-3.5 fill-current" />}
                {starting ? t("启动中...", "Starting...") : isOfflineDemo ? t("开始模拟运行", "Start Demo Run") : t("开始运行", "Start Run")}
              </button>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
