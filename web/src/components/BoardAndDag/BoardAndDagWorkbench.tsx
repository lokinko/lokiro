import { lazy, Suspense, useEffect, useMemo, useRef, useState } from "react";
import { AlertOctagon, AlertTriangle, ChevronDown, Clock, Info as HelpCircle, LayoutGrid as Columns3, ListTree, Loader2, Pause, Play, Plus, RotateCcw, Search, Sparkles, Square, Workflow, Workflow as Network, X } from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import { getWorkspaceAccent } from "../../state/workspaceSync";
import type { AgentProvider, IsolationMode, PriorityLevel, TaskScheduleConfig, TaskStatus } from "../../types";
import { parseCsvList, shortId } from "../../utils/format";
import { DEFAULT_UI_PRIORITY_LEVEL, priorityLevelToWeight, resolveTaskPriorityLevel } from "../../utils/taskPriority";
import { createDefaultScheduleConfig, validateScheduleLocal } from "../../utils/taskSchedule";
import { deriveWorkspaceAntigravityBinding } from "../../utils/workspacePath";
import { ModalShell } from "../shared/ModalShell";
import { PriorityFilterPills, PrioritySelector } from "../shared/PriorityBadge";
import { TaskScheduleEditor } from "../shared/TaskScheduleEditor";
import { Field, LazyFallback } from "../shared/ui";
import { TaskSpaceRail } from "./TaskSpaceRail";
import { AutoTitleBanner, TaskTreeView } from "./TaskTreeView";

const WorkspaceSettingsModal = lazy(() => import("../shared/WorkspaceModals").then((m) => ({ default: m.WorkspaceSettingsModal })));
const KanbanBoard = lazy(() => import("./KanbanBoard").then((m) => ({ default: m.KanbanBoard })));
const TaskInspectorDrawer = lazy(() => import("./TaskInspectorDrawer").then((m) => ({ default: m.TaskInspectorDrawer })));

const SPACE_RAIL_COLLAPSED_STORAGE_KEY = "lokiro-workspace-rail-collapsed";
const VIEW_MODES = [["tree", Network, "分支树", "Tree"], ["outline", ListTree, "大纲", "Outline"], ["kanban", Columns3, "看板", "Board"]] as const;
const PROVIDERS = [["", "任意", "Any"], ["antigravity", "Antigravity", "Antigravity"], ["codex", "Codex", "Codex"], ["gemini", "Gemini", "Gemini"], ["claude", "Claude", "Claude"], ["mock", "Mock", "Mock"]] as const;
const ISOLATIONS: Array<[IsolationMode, string, string]> = [["git_worktree", "Git 工作树", "Git Worktree"], ["shared_lock", "共享文件锁", "Shared Lock"], ["read_only", "只读", "Read Only"]];
const RUN_PILL_TONE: Record<string, string> = {
  failed: "border-rose-500/30 bg-rose-500/10 text-rose-700 hover:bg-rose-500/20 dark:bg-rose-500/10 dark:text-rose-300",
  cancelled: "border-zinc-300 bg-zinc-500/10 text-zinc-700 hover:bg-zinc-500/20 dark:border-zinc-700 dark:bg-zinc-800 dark:text-zinc-300",
  paused: "border-amber-500/30 bg-amber-500/10 text-amber-700 hover:bg-amber-500/20 dark:bg-amber-500/10 dark:text-amber-300",
  waiting_approval: "border-violet-500/30 bg-violet-500/10 text-violet-700 hover:bg-violet-500/20 dark:bg-violet-500/10 dark:text-violet-300",
  default: "border-emerald-500/30 bg-emerald-500/10 text-emerald-700 hover:bg-emerald-500/20 dark:bg-emerald-500/10 dark:text-emerald-300",
};
const MENU_ITEM = "flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs font-medium transition disabled:opacity-50";
const MENU_NEUTRAL = `${MENU_ITEM} text-zinc-700 hover:bg-zinc-100 dark:text-zinc-200 dark:hover:bg-zinc-800`;
const isRunActive = (s: string) => s === "running" || s === "waiting_approval" || s === "paused";
const isRunControllable = (s: string) => isRunActive(s) || s === "failed" || s === "cancelled";

interface CreateDraft { title: string; desc: string; priorityLevel: PriorityLevel; scheduleEnabled: boolean; schedule: TaskScheduleConfig; status: TaskStatus; iso: IsolationMode; provider: AgentProvider | ""; writeScope: string; roleTag: string; }
interface BoardAndDagWorkbenchProps { store: LokiroStore; }

export function BoardAndDagWorkbench({ store }: BoardAndDagWorkbenchProps) {
  const { t, runStatusLabel } = useI18n();
  const [viewMode, setViewMode] = useState<"tree" | "outline" | "kanban">("tree");
  const [recoverMode, setRecoverMode] = useState<null | "normal" | "force">(null);
  const [runMenuOpen, setRunMenuOpen] = useState(false);
  const runMenuRef = useRef<HTMLDivElement | null>(null);
  const [railCollapsed, setRailCollapsed] = useState<boolean>(() => {
    try { return window.localStorage.getItem(SPACE_RAIL_COLLAPSED_STORAGE_KEY) === "1"; } catch { return false; }
  });
  const [searchQuery, setSearchQuery] = useState("");
  const [priorityFilter, setPriorityFilter] = useState<PriorityLevel[]>([]);
  const [showLegend, setShowLegend] = useState(false);
  const [treeAction, setTreeAction] = useState<{ kind: "expand" | "collapse"; seq: number } | null>(null);
  const [showCreateModal, setShowCreateModal] = useState(false);
  const [showWorkspaceSettings, setShowWorkspaceSettings] = useState(false);
  const [showMoreOptions, setShowMoreOptions] = useState(false);
  const [creatingTask, setCreatingTask] = useState(false);
  const [draft, setDraft] = useState<CreateDraft>(() => ({
    title: "", desc: "", priorityLevel: DEFAULT_UI_PRIORITY_LEVEL, scheduleEnabled: false, schedule: createDefaultScheduleConfig("cron"),
    status: "ready", iso: store.activeWorkspace?.default_isolation ?? "git_worktree", provider: "antigravity", writeScope: "", roleTag: "",
  }));

  const patchDraft = (p: Partial<CreateDraft>) => setDraft((prev) => ({ ...prev, ...p }));
  const recoveringRun = recoverMode !== null;

  const toggleRailCollapsed = () => setRailCollapsed((prev) => {
    const next = !prev;
    try { window.localStorage.setItem(SPACE_RAIL_COLLAPSED_STORAGE_KEY, next ? "1" : "0"); } catch { /* ignore */ }
    return next;
  });

  useEffect(() => {
    setSearchQuery("");
    setPriorityFilter([]);
    setShowCreateModal(false);
    setRunMenuOpen(false);
    patchDraft({ iso: store.activeWorkspace?.default_isolation ?? "git_worktree" });
  }, [store.activeWorkspaceId, store.activeWorkspace?.default_isolation]);

  const priorityCounts = useMemo(() => {
    const counts: Record<PriorityLevel, number> = { P0: 0, P1: 0, P2: 0, P3: 0 };
    for (const task of store.tasks) {
      counts[resolveTaskPriorityLevel(task)] += 1;
    }
    return counts;
  }, [store.tasks]);

  const activeWorkspace = store.activeWorkspace;
  const activeBinding = useMemo(
    () => (activeWorkspace ? deriveWorkspaceAntigravityBinding(activeWorkspace, store.antigravityProjects, store.hostAntigravityProjectId, store.hostWorkspaceRoot) : null),
    [activeWorkspace, store.antigravityProjects, store.hostAntigravityProjectId, store.hostWorkspaceRoot]
  );
  const activeAccent = getWorkspaceAccent(activeWorkspace?.id ?? store.activeWorkspaceId);
  const activeSummary = store.activeWorkspaceId ? store.workspaceSummaries[store.activeWorkspaceId] : undefined;
  const runningTasksCount = store.isWorkspaceLoading ? (activeSummary?.runningTasks ?? 0) : store.tasks.filter((task) => task.status === "running" || task.status === "claimed").length;
  const activeRunsCount = store.isWorkspaceLoading ? (activeSummary?.activeRuns ?? 0) : store.runs.filter((run) => run.status === "running" || run.status === "waiting_approval").length;
  const latestRun = store.runs[0] ?? null;
  const controllableRun = store.isWorkspaceLoading ? null
    : store.activeRun && isRunActive(store.activeRun.status) ? store.activeRun
      : store.runs.find((run) => isRunActive(run.status)) ??
        (store.activeRun && isRunControllable(store.activeRun.status) ? store.activeRun
          : !store.activeRun && latestRun && isRunControllable(latestRun.status) ? latestRun : null);
  const controllableRunIsActive = controllableRun !== null && isRunActive(controllableRun.status);
  const hasInFlightWork =
    runningTasksCount > 0 ||
    (controllableRun !== null && store.runSteps.some((s) => s.run_id === controllableRun.id && (s.status === "running" || s.status === "claimed"))) ||
    Object.values(store.decomposingTaskIds).some(Boolean) ||
    Object.values(store.taskActivityById).some((act) => act.phase === "decomposing" && act.active);

  useEffect(() => {
    if (!runMenuOpen) return;
    const onDown = (e: MouseEvent) => { if (runMenuRef.current && !runMenuRef.current.contains(e.target as Node)) setRunMenuOpen(false); };
    window.addEventListener("mousedown", onDown);
    return () => window.removeEventListener("mousedown", onDown);
  }, [runMenuOpen]);

  useEffect(() => { if (!controllableRun) setRunMenuOpen(false); }, [controllableRun]);

  const handleControlRun = async (action: "pause" | "resume" | "cancel") => {
    if (!controllableRun) return;
    setRunMenuOpen(false);
    try { await store.controlRun(controllableRun.id, action); }
    catch (err) { store.notify("error", err instanceof Error ? err.message : t("控制运行失败", "Failed to update run state")); }
  };

  const handleRecoverRun = async (force = false) => {
    if (!controllableRun || recoveringRun) return;
    setRunMenuOpen(false);
    setRecoverMode(force ? "force" : "normal");
    try { await store.recoverRun(controllableRun.id, force ? { force: true } : undefined); }
    catch (err) { store.notify("error", err instanceof Error ? err.message : t(force ? "强制中断续跑失败" : "故障恢复失败", force ? "Failed to force-recover run" : "Failed to recover run")); }
    finally { setRecoverMode(null); }
  };

  const selectedTask = store.tasks.find((task) => task.id === store.selectedTaskId) ?? null;

  const parallelDecomposableTaskIds = useMemo(() => {
    const parents = new Set<string>(store.edges.map((e) => e.from_task_id));
    store.tasks.forEach((task) => { if (task.parent_task_id) parents.add(task.parent_task_id); });
    return store.tasks.filter((task) => task.status !== "cancelled" && task.created_by_type === "human" && !parents.has(task.id)).map((task) => task.id);
  }, [store.edges, store.tasks]);

  const anyBatchDecomposing = parallelDecomposableTaskIds.some((id) => {
    const act = store.taskActivityById[id];
    return Boolean(store.decomposingTaskIds[id]) || Boolean(act?.phase === "decomposing" && act.active);
  });

  const rootEntryIds = useMemo(() => {
    const nonCancelled = store.tasks.filter((task) => task.status !== "cancelled");
    if (nonCancelled.length === 0) return [];
    const hasParent = new Set<string>(store.edges.map((e) => e.to_task_id));
    nonCancelled.forEach((task) => { if (task.parent_task_id) hasParent.add(task.id); });
    const roots = nonCancelled.filter((task) => !hasParent.has(task.id));
    if (roots.length > 0) return roots.map((task) => task.id);
    const ready = nonCancelled.filter((task) => task.status === "ready");
    return ready.length > 0 ? ready.map((task) => task.id) : [nonCancelled[0].id];
  }, [store.tasks, store.edges]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented) return;
      if (runMenuOpen) { e.preventDefault(); setRunMenuOpen(false); }
      else if (showCreateModal) { e.preventDefault(); setShowCreateModal(false); }
      else if (showLegend) { e.preventDefault(); setShowLegend(false); }
      else if (store.selectedTaskId && !store.compileModalEntryIds && !document.querySelector('[role="dialog"]')) { e.preventDefault(); store.setSelectedTaskId(null); }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [runMenuOpen, showCreateModal, showLegend, store]);

  const openQuickCreate = (status: TaskStatus = "ready") => {
    patchDraft({
      status, priorityLevel: DEFAULT_UI_PRIORITY_LEVEL, scheduleEnabled: false, schedule: createDefaultScheduleConfig("cron"),
      iso: store.activeWorkspace?.default_isolation ?? "git_worktree",
    });
    setShowMoreOptions(false);
    setShowCreateModal(true);
  };

  const newScheduleValid = !draft.scheduleEnabled || validateScheduleLocal({
    kind: draft.schedule.kind,
    cron_expr: draft.schedule.cron_expr,
    interval_seconds: draft.schedule.interval_seconds,
    run_at: draft.schedule.run_at,
    timezone: draft.schedule.timezone,
    preview_count: 1,
  }).valid;

  const handleCreateTask = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!draft.title.trim() || creatingTask || !newScheduleValid) return;
    setCreatingTask(true);
    try {
      const created = await store.createTask({
        title: draft.title.trim(), description: draft.desc.trim(), status: draft.status, kanban_column: draft.status,
        priority: priorityLevelToWeight(draft.priorityLevel), priority_level: draft.priorityLevel,
        isolation_mode: draft.iso, preferred_provider: draft.provider || null, write_scope: parseCsvList(draft.writeScope),
        metadata: { ...(draft.roleTag.trim() ? { role_tag: draft.roleTag.trim() } : {}), priority_level: draft.priorityLevel },
      });
      if (draft.scheduleEnabled) {
        try {
          await store.upsertTaskSchedule(created.id, draft.schedule);
        } catch {
          // upsertTaskSchedule already notifies the user on validation/API error
        }
      }
      setShowCreateModal(false);
      patchDraft({ title: "", desc: "", priorityLevel: DEFAULT_UI_PRIORITY_LEVEL, scheduleEnabled: false, schedule: createDefaultScheduleConfig("cron"), writeScope: "", roleTag: "" });
      store.setSelectedTaskId(created.id);
    } catch (err) {
      store.notify("error", err instanceof Error ? err.message : t("创建任务失败", "Failed to create task"));
    } finally { setCreatingTask(false); }
  };

  type RunMenuItem = { key: string; label: string; cls: string; icon: React.ReactNode; onClick: () => void; title?: string; disabled?: boolean; dividerBefore?: boolean };
  const runMenuItems: RunMenuItem[] = controllableRun ? [
    ...(controllableRun.status === "running" ? [{ key: "pause", label: t("暂停运行", "Pause Run"), cls: MENU_NEUTRAL, icon: <Pause className="h-3.5 w-3.5 text-amber-500" />, onClick: () => void handleControlRun("pause") }] : []),
    ...(["paused", "failed", "cancelled"].includes(controllableRun.status) ? [{
      key: "resume",
      label: controllableRun.status === "paused" ? t("恢复运行", "Resume Run") : t("续跑断点", "Resume from Checkpoint"),
      title: controllableRun.status === "paused" ? t("恢复已暂停的运行", "Resume paused run") : t("保留已完成步骤与工作树断点并重新续跑", "Reopen run preserving completed steps and worktree checkpoints"),
      cls: `${MENU_ITEM} text-emerald-700 hover:bg-emerald-500/20 dark:text-emerald-300`,
      icon: <Play className="h-3.5 w-3.5 fill-current" />,
      onClick: () => void handleControlRun("resume"),
    }] : []),
    ...(controllableRunIsActive ? [
      { key: "recover", label: t("恢复卡住", "Recover Stuck Tasks"), title: t("检查并恢复卡住或中断的任务", "Recover stuck or interrupted tasks"), disabled: recoveringRun, cls: `${MENU_ITEM} text-amber-700 hover:bg-amber-500/20 dark:text-amber-300`, icon: <RotateCcw className={`h-3.5 w-3.5 ${recoverMode === "normal" ? "animate-spin" : ""}`} />, onClick: () => void handleRecoverRun(false) },
      ...(hasInFlightWork ? [{ key: "force", label: t("强制中断续跑", "Force Recover"), title: t("强制中止当前卡死的执行句柄，保存工作树断点后立即续跑", "Force-abort hung in-flight step handles, checkpoint worktrees, and re-dispatch"), disabled: recoveringRun, cls: `${MENU_ITEM} text-rose-700 hover:bg-rose-500/20 dark:text-rose-300`, icon: <AlertOctagon className={`h-3.5 w-3.5 ${recoverMode === "force" ? "animate-pulse" : ""}`} />, onClick: () => void handleRecoverRun(true) }] : []),
      { key: "cancel", label: t("停止运行", "Stop Run"), dividerBefore: true, cls: `${MENU_ITEM} text-rose-600 hover:bg-rose-500/20 dark:text-rose-400`, icon: <Square className="h-3 w-3 fill-current" />, onClick: () => void handleControlRun("cancel") },
    ] : []),
  ] : [];

  return (
    <div className="relative flex h-full flex-col overflow-hidden lg:flex-row">
      <TaskSpaceRail store={store} collapsed={railCollapsed} onToggleCollapse={toggleRailCollapsed} onCreateTask={() => openQuickCreate("ready")} searchQuery={searchQuery} onSearchChange={setSearchQuery} priorityFilter={priorityFilter} onPriorityFilterChange={setPriorityFilter} />
      <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
        <div className="lk-toolbar px-4 py-1.5">
          <div className="lk-row flex-wrap">
            <div className="inline-flex rounded-lg bg-zinc-100 p-0.5 dark:bg-zinc-900">
              {VIEW_MODES.map(([id, Icon, zh, en]) => (
                <button key={id} type="button" onClick={() => setViewMode(id)} className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 text-xs font-medium transition ${viewMode === id ? "bg-white text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-zinc-100" : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"}`}>
                  <Icon className="h-3.5 w-3.5" />{t(zh, en)}
                </button>
              ))}
            </div>

            {viewMode !== "kanban" && (
              <div className="hidden items-center gap-0.5 sm:flex">
                {([["expand", t("展开", "Expand")], ["collapse", t("折叠", "Collapse")]] as const).map(([kind, label]) => (
                  <button key={kind} type="button" onClick={() => setTreeAction((prev) => ({ kind, seq: (prev?.seq ?? 0) + 1 }))} className="lk-btn-ghost px-2 py-1 text-[11px] font-normal">{label}</button>
                ))}
              </div>
            )}

            {store.isWorkspaceLoading && <span className="inline-flex items-center gap-1 lk-muted"><Loader2 className="h-3 w-3 animate-spin" /><span className="hidden sm:inline">{t("切换空间中...", "Switching...")}</span></span>}

            {activeBinding?.status === "mismatch" && (
              <button type="button" onClick={() => setShowWorkspaceSettings(true)} title={t(activeBinding.warningZh ?? activeBinding.labelZh, activeBinding.warningEn ?? activeBinding.labelEn)} className="lk-badge bg-amber-500/10 py-0.5 text-[11px] text-amber-700 ring-1 ring-amber-500/30 transition hover:bg-amber-500/20 dark:bg-amber-500/10 dark:text-amber-300">
                <AlertTriangle className="lk-ico-xs" /><span className="hidden sm:inline">{t("项目绑定异常", "Project Mismatch")}</span>
              </button>
            )}

            {controllableRun ? (
              <div ref={runMenuRef} className="relative">
                <button type="button" aria-haspopup="menu" aria-expanded={runMenuOpen} title={t(`运行 #${shortId(controllableRun.id)} · ${runStatusLabel(controllableRun.status)}（点击管理运行）`, `Run #${shortId(controllableRun.id)} · ${runStatusLabel(controllableRun.status)} (manage run)`)} onClick={() => setRunMenuOpen((o) => !o)} className={`lk-badge gap-1.5 px-2.5 py-1 text-[11px] transition ${RUN_PILL_TONE[controllableRun.status] ?? RUN_PILL_TONE.default}`}>
                  {recoveringRun ? <Loader2 className="h-3 w-3 animate-spin" /> : <Workflow className="h-3 w-3" />}
                  <span>{activeRunsCount > 1 ? t(`${activeRunsCount} 活跃运行`, `${activeRunsCount} active runs`) : runStatusLabel(controllableRun.status)}</span>
                  <ChevronDown className={`h-3 w-3 opacity-70 transition-transform ${runMenuOpen ? "rotate-180" : ""}`} />
                </button>
                {runMenuOpen && (
                  <div role="menu" aria-label={t("运行控制菜单", "Run Controls")} className="lk-panel absolute left-0 top-full z-40 mt-1.5 w-60 bg-white p-1 shadow-xl backdrop-blur-md dark:bg-zinc-900">
                    <div className="lk-row-between border-b border-zinc-100 px-2.5 py-1.5 text-[10px] text-zinc-500 dark:border-zinc-800 dark:text-zinc-400">
                      <span className="font-mono">#{shortId(controllableRun.id)}</span>
                      <span className="font-medium">{runStatusLabel(controllableRun.status)}</span>
                    </div>
                    <div className="space-y-0.5 pt-1">
                      {runMenuItems.map((item) => (
                        <div key={item.key}>
                          {item.dividerBefore && <div className="my-1 border-t border-zinc-100 dark:border-zinc-800" />}
                          <button type="button" role="menuitem" disabled={item.disabled} title={item.title} onClick={item.onClick} className={item.cls}>{item.icon}<span>{item.label}</span></button>
                        </div>
                      ))}
                    </div>
                  </div>
                )}
              </div>
            ) : activeRunsCount > 0 ? (
              <button type="button" onClick={() => store.setActiveTab("replay")} className="lk-badge bg-emerald-500/10 px-2.5 py-1 text-[11px] text-emerald-700 transition hover:bg-emerald-500/20 dark:bg-emerald-500/10 dark:text-emerald-300">
                <Workflow className="h-3 w-3" />{t(`${activeRunsCount} 活跃运行`, `${activeRunsCount} active run`)}
              </button>
            ) : null}
          </div>

          <div className="lk-row flex-wrap">
            {store.tasks.length > 0 && (
              <PriorityFilterPills
                selected={priorityFilter}
                onChange={setPriorityFilter}
                counts={priorityCounts}
                compact
                className="hidden md:inline-flex"
              />
            )}
            <div className="relative">
              <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3 w-3 -translate-y-1/2 text-zinc-400" />
              <input value={searchQuery} onChange={(e) => setSearchQuery(e.target.value)} placeholder={t("筛选任务...", "Filter tasks...")} className="lk-input w-32 py-1 pl-7 pr-6 sm:w-44" />
              {searchQuery && <button type="button" aria-label={t("清空筛选", "Clear filter")} onClick={() => setSearchQuery("")} className="absolute right-1.5 top-1/2 -translate-y-1/2 rounded p-0.5 text-zinc-400 hover:text-zinc-700 dark:hover:text-zinc-200"><X className="h-3 w-3" /></button>}
            </div>

            {viewMode !== "kanban" && (
              <button type="button" onClick={() => setShowLegend((v) => !v)} title={t("图例说明", "Legend")} aria-label={t("图例说明", "Legend")} className={`lk-icon-btn ${showLegend ? "bg-zinc-900 text-white hover:bg-zinc-900 hover:text-white dark:bg-zinc-100 dark:text-zinc-950" : ""}`}>
                <HelpCircle className="h-3.5 w-3.5" />
              </button>
            )}

            {parallelDecomposableTaskIds.length >= 2 && (
              <button type="button" disabled={anyBatchDecomposing} title={t("提前批量生成子任务便于审阅修改；也可直接点击「运行任务」在启动时自动拆解", "Pre-generate subtasks in batch to review or edit first; or click Run directly to auto-decompose on launch")} onClick={() => void store.decomposeTasksBatch(parallelDecomposableTaskIds, { use_mock: false })} className="lk-btn-secondary border-violet-300 bg-violet-500/10 px-2.5 text-violet-700 hover:bg-violet-500/20 hover:text-violet-700 dark:border-violet-500/30 dark:bg-violet-500/10 dark:text-violet-200 dark:hover:bg-violet-500/20">
                {anyBatchDecomposing ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : <Sparkles className="h-3.5 w-3.5" />}
                <span className="hidden sm:inline">{anyBatchDecomposing ? t("并行拆解中...", "Decomposing...") : t(`并行拆解 (${parallelDecomposableTaskIds.length})`, `Parallel Decompose (${parallelDecomposableTaskIds.length})`)}</span>
              </button>
            )}
            <button type="button" onClick={() => openQuickCreate("ready")} className="lk-btn-secondary px-2.5"><Plus className="h-3.5 w-3.5" /><span className="hidden sm:inline">{t("新建任务", "New Task")}</span></button>
            <button type="button" disabled={rootEntryIds.length === 0} title={t("预览执行步骤并启动任务", "Review steps and start run")} onClick={() => store.setCompileModalEntryIds(rootEntryIds)} className="lk-btn-primary shadow-xs"><Play className="h-3 w-3 fill-current" />{t("运行任务", "Run")}</button>
          </div>
        </div>

        <div className="relative flex flex-1 overflow-hidden">
          <div className="min-w-0 flex-1 overflow-hidden bg-zinc-50 dark:bg-zinc-950">
            {viewMode !== "kanban" ? (
              <TaskTreeView key={store.activeWorkspaceId || "empty"} store={store} orientation={viewMode === "outline" ? "outline" : "horizontal"} searchQuery={searchQuery} priorityFilter={priorityFilter} onClearSearch={() => setSearchQuery("")} onClearPriorityFilter={() => setPriorityFilter([])} treeAction={treeAction} showLegend={showLegend} onCloseLegend={() => setShowLegend(false)} onCreateRootTask={() => openQuickCreate("ready")} />
            ) : (
              <Suspense fallback={<LazyFallback />}>
                <KanbanBoard key={store.activeWorkspaceId || "empty"} store={store} searchQuery={searchQuery} priorityFilter={priorityFilter} onCreateQuickTask={openQuickCreate} />
              </Suspense>
            )}
          </div>
          {selectedTask && (
            <Suspense fallback={null}>
              <TaskInspectorDrawer store={store} task={selectedTask} onClose={() => store.setSelectedTaskId(null)} />
            </Suspense>
          )}
        </div>
      </div>

      {showCreateModal && (
        <ModalShell
          onClose={() => setShowCreateModal(false)}
          maxWidthClass="max-w-md"
          onSubmit={handleCreateTask}
          title={
            <span className="flex min-w-0 items-center gap-2">
              <span>{t("新建任务", "New Task")}</span>
              {activeWorkspace && (
                <span className={`lk-pill max-w-[180px] px-1.5 ${activeAccent.softBgClass} ${activeAccent.borderClass} ${activeAccent.textClass}`} title={activeWorkspace.root_path}>
                  <span className={`h-1.5 w-1.5 shrink-0 rounded-full ${activeAccent.dotClass}`} /><span className="truncate">{activeWorkspace.name}</span>
                </span>
              )}
            </span>
          }
          footer={<><button type="button" onClick={() => setShowCreateModal(false)} className="lk-btn-ghost">{t("取消", "Cancel")}</button><button type="submit" disabled={creatingTask || !draft.title.trim() || !newScheduleValid} className="lk-btn-primary px-3.5">{creatingTask ? t("创建中...", "Creating...") : t("创建任务", "Create Task")}</button></>}
        >
          <div className="space-y-3.5 text-xs">
            <div className="space-y-1.5">
              <input required autoFocus value={draft.title} onChange={(e) => patchDraft({ title: e.target.value })} placeholder={t("任务标题...", "Task title...")} className="lk-input px-3 py-2 text-sm font-medium placeholder:font-normal" />
              <AutoTitleBanner title={draft.title} description={draft.desc} store={store} onApply={(title, desc) => patchDraft({ title, desc })} />
            </div>
            <textarea rows={3} value={draft.desc} onChange={(e) => patchDraft({ desc: e.target.value })} placeholder={t("任务目标或说明（可选）...", "Add description or goals (optional)...")} className="lk-input px-3 py-2" />
            <div>
              <div className="mb-1 flex items-center justify-between">
                <label className="lk-label mb-0">{t("优先级", "Priority")}</label>
                <span className="lk-mono-2xs text-zinc-400">{t("权重", "Weight")} {priorityLevelToWeight(draft.priorityLevel)}</span>
              </div>
              <PrioritySelector value={draft.priorityLevel} onChange={(priorityLevel) => patchDraft({ priorityLevel })} />
            </div>
            <div className="lk-subcard p-2.5">
              <label className="flex cursor-pointer items-center justify-between gap-2 text-[11px] font-medium lk-tx">
                <span className="inline-flex items-center gap-1.5">
                  <Clock className="h-3.5 w-3.5 text-indigo-500" />
                  <span>{t("配置定时执行（可选）", "Schedule execution (optional)")}</span>
                </span>
                <input type="checkbox" checked={draft.scheduleEnabled} onChange={(e) => patchDraft({ scheduleEnabled: e.target.checked })} className="h-3.5 w-3.5 rounded accent-indigo-600" />
              </label>
              {draft.scheduleEnabled && (
                <div className="mt-2.5 border-t border-zinc-200 pt-2.5 dark:border-zinc-800">
                  <TaskScheduleEditor mode="embedded" schedule={draft.schedule} onChangeDraft={(schedule) => patchDraft({ schedule })} onValidate={store.validateSchedule} compact />
                </div>
              )}
            </div>
            <button type="button" onClick={() => setShowMoreOptions((v) => !v)} className="inline-flex items-center gap-1 text-[11px] font-medium text-zinc-500 transition hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200">
              <ChevronDown className={`h-3.5 w-3.5 transition-transform ${showMoreOptions ? "rotate-180" : ""}`} />{t("更多选项（状态、提供方、写入范围）", "More options (status, provider, scope)")}
            </button>
            {showMoreOptions && (
              <div className="lk-subcard space-y-3 p-3">
                <div className="grid grid-cols-2 gap-2.5">
                  <Field label={t("状态", "Status")}>
                    <select value={draft.status} onChange={(e) => patchDraft({ status: e.target.value as TaskStatus })} className="lk-input"><option value="backlog">{t("待办", "Backlog")}</option><option value="ready">{t("就绪", "Ready")}</option></select>
                  </Field>
                  <Field label={t("隔离模式", "Isolation")}>
                    <select value={draft.iso} onChange={(e) => patchDraft({ iso: e.target.value as IsolationMode })} className="lk-input">{ISOLATIONS.map(([v, zh, en]) => <option key={v} value={v}>{t(zh, en)}</option>)}</select>
                  </Field>
                </div>
                <div className="grid grid-cols-2 gap-2.5">
                  <Field label={t("提供方", "Provider")}>
                    <select value={draft.provider} onChange={(e) => patchDraft({ provider: e.target.value as AgentProvider | "" })} className="lk-input">{PROVIDERS.map(([v, zh, en]) => <option key={v} value={v}>{t(zh, en)}</option>)}</select>
                  </Field>
                  <Field label={t("角色标签", "Role Tag")}><input value={draft.roleTag} onChange={(e) => patchDraft({ roleTag: e.target.value })} placeholder="e.g. backend-dev" className="lk-input font-mono" /></Field>
                </div>
                <Field label={t("写入范围（留空不限）", "Write Scope (empty = unrestricted)")}><input value={draft.writeScope} onChange={(e) => patchDraft({ writeScope: e.target.value })} placeholder="crates/lokiro-core/**, web/src/**" className="lk-input font-mono" /></Field>
              </div>
            )}
          </div>
        </ModalShell>
      )}

      {showWorkspaceSettings && activeWorkspace && (
        <Suspense fallback={null}>
          <WorkspaceSettingsModal workspace={activeWorkspace} onClose={() => setShowWorkspaceSettings(false)} store={store} />
        </Suspense>
      )}
    </div>
  );
}
