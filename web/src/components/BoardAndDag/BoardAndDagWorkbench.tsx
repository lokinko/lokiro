import { useEffect, useMemo, useState } from "react";
import { AlertOctagon, AlertTriangle, CheckSquare, ChevronDown, Columns3, Folder, HelpCircle, Link2, ListTree, Loader2, MessagesSquare, Network, Pause, Play, Plus, RotateCcw, Search, Settings2, Sparkles, Square, Unlink, Workflow, X } from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import { formatWorkspacePathSummary, getWorkspaceAccent } from "../../state/workspaceSync";
import type { AgentProvider, IsolationMode, TaskStatus } from "../../types";
import { isOverlyLongTaskTitle } from "../../utils/taskTitle";
import { deriveWorkspaceAntigravityBinding } from "../../utils/workspacePath";
import { IsolationBadge } from "../shared/StatusBadges";
import { ModalShell } from "../shared/ModalShell";
import { WorkspaceSettingsModal } from "../shared/WorkspaceModals";
import { KanbanBoard } from "./KanbanBoard";
import { TaskInspectorDrawer } from "./TaskInspectorDrawer";
import { TaskTreeView } from "./TaskTreeView";
import { TaskSpaceRail } from "./TaskSpaceRail";

const SPACE_RAIL_COLLAPSED_STORAGE_KEY = "lokiro-workspace-rail-collapsed";

interface BoardAndDagWorkbenchProps { store: LokiroStore; }

export function BoardAndDagWorkbench({ store }: BoardAndDagWorkbenchProps) {
  const { t, locale, runStatusLabel } = useI18n();
  const [viewMode, setViewMode] = useState<"tree" | "outline" | "kanban">("tree");
  const [recoverMode, setRecoverMode] = useState<null | "normal" | "force">(null);
  const recoveringRun = recoverMode !== null;
  const [railCollapsed, setRailCollapsed] = useState<boolean>(() => {
    try {
      return window.localStorage.getItem(SPACE_RAIL_COLLAPSED_STORAGE_KEY) === "1";
    } catch { return false; }
  });
  const [searchQuery, setSearchQuery] = useState("");
  const [showLegend, setShowLegend] = useState(false);
  const [treeAction, setTreeAction] = useState<{ kind: "expand" | "collapse"; seq: number } | null>(null);
  const [showCreateModal, setShowCreateModal] = useState(false);
  const [showWorkspaceSettings, setShowWorkspaceSettings] = useState(false);
  const [showMoreOptions, setShowMoreOptions] = useState(false);
  const [creatingTask, setCreatingTask] = useState(false);
  const [generatingTitle, setGeneratingTitle] = useState(false);

  const [newTitle, setNewTitle] = useState("");
  const [newDesc, setNewDesc] = useState("");
  const [newStatus, setNewStatus] = useState<TaskStatus>("ready");
  const [newIso, setNewIso] = useState<IsolationMode>(store.activeWorkspace?.default_isolation ?? "git_worktree");
  const [newProvider, setNewProvider] = useState<AgentProvider | "">("antigravity");
  const [newWriteScope, setNewWriteScope] = useState("");
  const [newRoleTag, setNewRoleTag] = useState("");

  const toggleRailCollapsed = () => {
    setRailCollapsed((prev) => {
      const next = !prev;
      try {
        window.localStorage.setItem(SPACE_RAIL_COLLAPSED_STORAGE_KEY, next ? "1" : "0");
      } catch {
        // Ignore storage errors
      }
      return next;
    });
  };

  // Reset transient workbench filters & modals when switching project spaces
  useEffect(() => {
    setSearchQuery("");
    setShowCreateModal(false);
    setNewIso(store.activeWorkspace?.default_isolation ?? "git_worktree");
  }, [store.activeWorkspaceId, store.activeWorkspace?.default_isolation]);

  const activeWorkspace = store.activeWorkspace;
  const activeBinding = useMemo(() => {
    if (!activeWorkspace) return null;
    return deriveWorkspaceAntigravityBinding(
      activeWorkspace,
      store.antigravityProjects,
      store.hostAntigravityProjectId,
      store.hostWorkspaceRoot
    );
  }, [activeWorkspace, store.antigravityProjects, store.hostAntigravityProjectId, store.hostWorkspaceRoot]);
  const activeAccent = getWorkspaceAccent(activeWorkspace?.id ?? store.activeWorkspaceId);
  const activeSummary = store.activeWorkspaceId ? store.workspaceSummaries[store.activeWorkspaceId] : undefined;
  const totalTasksCount = store.isWorkspaceLoading ? (activeSummary?.totalTasks ?? store.tasks.length) : store.tasks.length;
  const runningTasksCount = store.isWorkspaceLoading ? (activeSummary?.runningTasks ?? 0) : store.tasks.filter((task) => task.status === "running" || task.status === "claimed").length;
  const activeRunsCount = store.isWorkspaceLoading ? (activeSummary?.activeRuns ?? 0) : store.runs.filter((run) => run.status === "running" || run.status === "waiting_approval")
        .length;
  const isRunActive = (status: string) =>
    status === "running" || status === "waiting_approval" || status === "paused";
  const isRunControllable = (status: string) =>
    isRunActive(status) || status === "failed" || status === "cancelled";
  const latestRun = store.runs[0] ?? null;
  const controllableRun = store.isWorkspaceLoading
    ? null
    : store.activeRun && isRunActive(store.activeRun.status)
    ? store.activeRun
    : store.runs.find((run) => isRunActive(run.status)) ??
      (store.activeRun && isRunControllable(store.activeRun.status)
        ? store.activeRun
        : !store.activeRun && latestRun && isRunControllable(latestRun.status)
        ? latestRun
        : null);
  const controllableRunIsActive = controllableRun !== null && isRunActive(controllableRun.status);
  const hasInFlightWork =
    runningTasksCount > 0 ||
    (controllableRun !== null &&
      store.runSteps.some(
        (s) =>
          s.run_id === controllableRun.id &&
          (s.status === "running" || s.status === "claimed")
      )) ||
    Object.values(store.decomposingTaskIds).some(Boolean) ||
    Object.values(store.taskActivityById).some(
      (act) => act.phase === "decomposing" && act.active
    );
  const pendingApprovalsCount = store.isWorkspaceLoading ? (activeSummary?.pendingApprovals ?? store.pendingApprovalsCount) : store.pendingApprovalsCount;
  const activePathSummary = formatWorkspacePathSummary(activeWorkspace?.root_path, 3);

  const handleControlRun = async (action: "pause" | "resume" | "cancel") => {
    if (!controllableRun) return;
    try {
      await store.controlRun(controllableRun.id, action);
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("控制运行失败", "Failed to update run state")
      );
    }
  };

  const handleRecoverRun = async (force = false) => {
    if (!controllableRun || recoveringRun) return;
    setRecoverMode(force ? "force" : "normal");
    try {
      await store.recoverRun(controllableRun.id, force ? { force: true } : undefined);
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error
          ? err.message
          : t(
              force ? "强制中断续跑失败" : "故障恢复失败",
              force ? "Failed to force-recover run" : "Failed to recover run"
            )
      );
    } finally {
      setRecoverMode(null);
    }
  };

  const selectedTask = store.tasks.find((task) => task.id === store.selectedTaskId) ?? null;

  const parallelDecomposableTaskIds = useMemo(() => {
    const parentsWithChildren = new Set<string>();
    for (const edge of store.edges) { parentsWithChildren.add(edge.from_task_id); }
    for (const task of store.tasks) {
      if (task.parent_task_id) { parentsWithChildren.add(task.parent_task_id); }
    }
    return store.tasks
      .filter(
        (task) =>
          task.status !== "cancelled" &&
          task.created_by_type === "human" &&
          !parentsWithChildren.has(task.id)
      )
      .map((task) => task.id);
  }, [store.edges, store.tasks]);

  const anyBatchDecomposing = parallelDecomposableTaskIds.some((id) => { const act = store.taskActivityById[id]; return Boolean(store.decomposingTaskIds[id]) || Boolean(act?.phase === "decomposing" && act.active); });

  // Prefer top-level root tasks (no parent & no incoming edges) as workflow compilation entries
  const rootEntryIds = useMemo(() => {
    const nonCancelled = store.tasks.filter((task) => task.status !== "cancelled");
    if (nonCancelled.length === 0) return [];
    const hasParent = new Set<string>();
    for (const edge of store.edges) { hasParent.add(edge.to_task_id); }
    for (const task of nonCancelled) { if (task.parent_task_id) hasParent.add(task.id); }
    const roots = nonCancelled.filter((task) => !hasParent.has(task.id));
    if (roots.length > 0) return roots.map((task) => task.id);
    const ready = nonCancelled.filter((task) => task.status === "ready");
    return ready.length > 0 ? ready.map((task) => task.id) : [nonCancelled[0].id];
  }, [store.tasks, store.edges]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented) return;
      if (showCreateModal) {
        e.preventDefault();
        setShowCreateModal(false);
      } else if (showLegend) {
        e.preventDefault();
        setShowLegend(false);
      } else if (
        store.selectedTaskId &&
        !store.compileModalEntryIds &&
        !document.querySelector('[role="dialog"]')
      ) { e.preventDefault(); store.setSelectedTaskId(null); }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [showCreateModal, showLegend, store]);

  const openQuickCreate = (status: TaskStatus = "ready") => { setNewStatus(status); setNewIso(store.activeWorkspace?.default_isolation ?? "git_worktree"); setShowMoreOptions(false); setShowCreateModal(true); };

  const handleCreateTask = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!newTitle.trim() || creatingTask) return;
    setCreatingTask(true);
    try {
      const created = await store.createTask({
        title: newTitle.trim(), description: newDesc.trim(), status: newStatus, kanban_column: newStatus, isolation_mode: newIso, preferred_provider: newProvider ? newProvider : null, write_scope: newWriteScope
          .split(",")
          .map((s) => s.trim())
          .filter(Boolean),
        metadata: newRoleTag.trim() ? { role_tag: newRoleTag.trim() } : {},
      });
      setShowCreateModal(false);
      setNewTitle("");
      setNewDesc("");
      setNewWriteScope("");
      setNewRoleTag("");
      store.setSelectedTaskId(created.id);
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("创建任务失败", "Failed to create task")
      );
    } finally { setCreatingTask(false); }
  };

  return (
    <div className="relative flex h-full flex-col overflow-hidden lg:flex-row">
      {/* Active Workspace Task Rail (vertical collapsible on desktop, compact top strip on narrow screens) */}
      <TaskSpaceRail
        store={store}
        collapsed={railCollapsed}
        onToggleCollapse={toggleRailCollapsed}
        onCreateTask={() => openQuickCreate("ready")}
      />

      {/* Active Workspace Main Workbench Column */}
      <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
        {/* Active Project Space Context Strip */}
        {activeWorkspace && (
          <div className="relative flex flex-wrap items-center justify-between gap-x-3 gap-y-1 border-b border-zinc-200/80 bg-zinc-50/90 px-4 py-1.5 dark:border-zinc-800/80 dark:bg-zinc-900/65">
            <span className={`absolute bottom-0 left-0 top-0 w-1 ${activeAccent.barClass}`} aria-hidden="true" />
            <div className="flex min-w-0 flex-wrap items-center gap-2">
              <div className={`inline-flex max-w-[220px] items-center gap-1.5 rounded-md border px-2 py-0.5 text-xs font-semibold ${activeAccent.softBgClass} ${activeAccent.borderClass} ${activeAccent.textClass}`} title={activeWorkspace.name}>
                <span className={`h-2 w-2 shrink-0 rounded-full ${activeAccent.dotClass}`} />
                <span className="truncate">{activeWorkspace.name}</span>
              </div>

              <span title={activeWorkspace.root_path} className="inline-flex max-w-[260px] items-center gap-1 rounded-md bg-white/80 px-2 py-0.5 font-mono text-[11px] text-zinc-600 ring-1 ring-zinc-200/70 sm:max-w-[340px] dark:bg-zinc-950/70 dark:text-zinc-300 dark:ring-zinc-800">
                <Folder className="h-3 w-3 shrink-0 text-zinc-400" /> <span className="truncate">{activePathSummary}</span>
              </span>

              <IsolationBadge mode={activeWorkspace.default_isolation} />

              {activeBinding && (
                <button
                  type="button"
                  onClick={() => setShowWorkspaceSettings(true)}
                  title={t(activeBinding.warningZh ?? activeBinding.labelZh, activeBinding.warningEn ?? activeBinding.labelEn)}
                  className={`inline-flex max-w-[240px] items-center gap-1 rounded-md px-2 py-0.5 text-[10px] font-medium transition ${
                    activeBinding.status === "bound" || activeBinding.status === "host_matched"
                      ? "bg-emerald-500/10 text-emerald-700 hover:bg-emerald-500/18 dark:bg-emerald-500/15 dark:text-emerald-300"
                      : activeBinding.status === "mismatch"
                      ? "bg-amber-500/15 text-amber-700 ring-1 ring-amber-500/30 hover:bg-amber-500/25 dark:bg-amber-500/20 dark:text-amber-300"
                      : "bg-zinc-100 text-zinc-600 hover:bg-zinc-200/70 dark:bg-zinc-800 dark:text-zinc-300"
                  }`}
                >
                  {activeBinding.status === "mismatch" ? (
                    <AlertTriangle className="h-2.5 w-2.5 shrink-0" />
                  ) : activeBinding.status === "unbound" ? (
                    <Unlink className="h-2.5 w-2.5 shrink-0" />
                  ) : (
                    <Link2 className="h-2.5 w-2.5 shrink-0" />
                  )}
                  <span className="truncate">{t(activeBinding.labelZh, activeBinding.labelEn)}</span>
                  <Settings2 className="h-2.5 w-2.5 shrink-0 opacity-70" />
                </button>
              )}

              {store.isWorkspaceLoading && (
                <span className="inline-flex items-center gap-1 text-[11px] text-zinc-400"><Loader2 className="h-3 w-3 animate-spin" /> {t("切换空间中...", "Switching space...")}</span>
              )}
            </div>

            <div className="flex shrink-0 flex-wrap items-center gap-1.5 text-[11px]">
              <span className="rounded-md bg-white/80 px-2 py-0.5 font-medium text-zinc-600 ring-1 ring-zinc-200/70 dark:bg-zinc-950/70 dark:text-zinc-300 dark:ring-zinc-800">{t(`${totalTasksCount} 个任务`, `${totalTasksCount} tasks`)}</span>

              {runningTasksCount > 0 && (
                <span className="inline-flex items-center gap-1 rounded-md bg-amber-500/10 px-2 py-0.5 font-medium text-amber-700 dark:bg-amber-500/15 dark:text-amber-300">
                  <span className="h-1.5 w-1.5 animate-pulse rounded-full bg-amber-500" />
                  {t(`${runningTasksCount} 进行中`, `${runningTasksCount} running`)}
                </span>
              )}

              {controllableRun ? (
                <div
                  className={`inline-flex items-center gap-1 rounded-md border px-1.5 py-0.5 ${
                    controllableRun.status === "failed"
                      ? "border-rose-500/30 bg-rose-500/8 dark:bg-rose-500/12"
                      : controllableRun.status === "cancelled"
                      ? "border-zinc-300/80 bg-zinc-500/8 dark:border-zinc-700 dark:bg-zinc-800/60"
                      : "border-emerald-500/25 bg-emerald-500/8 dark:bg-emerald-500/12"
                  }`}
                >
                  <button
                    type="button"
                    onClick={() => store.setActiveTab("sessions")}
                    title={t(
                      `运行 #${controllableRun.id.slice(0, 8)} · ${runStatusLabel(controllableRun.status)}（前往会话）`,
                      `Run #${controllableRun.id.slice(0, 8)} · ${runStatusLabel(controllableRun.status)} (open Sessions)`
                    )}
                    className={`inline-flex items-center gap-1 rounded px-1 py-0.5 font-medium transition ${
                      controllableRun.status === "failed"
                        ? "text-rose-700 hover:bg-rose-500/15 dark:text-rose-300 dark:hover:bg-rose-500/20"
                        : controllableRun.status === "cancelled"
                        ? "text-zinc-700 hover:bg-zinc-500/15 dark:text-zinc-300 dark:hover:bg-zinc-700/60"
                        : "text-emerald-700 hover:bg-emerald-500/15 dark:text-emerald-300 dark:hover:bg-emerald-500/20"
                    }`}
                  >
                    <Workflow className="h-3 w-3" />
                    <span>
                      {activeRunsCount > 1
                        ? t(`${activeRunsCount} 活跃运行`, `${activeRunsCount} active runs`)
                        : runStatusLabel(controllableRun.status)}
                    </span>
                  </button>
                  {controllableRun.status === "running" && (
                    <button
                      type="button"
                      onClick={() => void handleControlRun("pause")}
                      title={t("暂停运行", "Pause run")}
                      className="inline-flex items-center gap-0.5 rounded px-1.5 py-0.5 font-medium text-zinc-700 transition hover:bg-white/80 dark:text-zinc-200 dark:hover:bg-zinc-800/80"
                    >
                      <Pause className="h-3 w-3" />
                      <span className="hidden sm:inline">{t("暂停", "Pause")}</span>
                    </button>
                  )}
                  {(controllableRun.status === "paused" ||
                    controllableRun.status === "failed" ||
                    controllableRun.status === "cancelled") && (
                    <button
                      type="button"
                      onClick={() => void handleControlRun("resume")}
                      title={
                        controllableRun.status === "paused"
                          ? t("恢复已暂停的运行", "Resume paused run")
                          : t(
                              "保留已完成步骤与工作树断点并重新续跑",
                              "Reopen run preserving completed steps and worktree checkpoints"
                            )
                      }
                      className="inline-flex items-center gap-0.5 rounded bg-emerald-600 px-1.5 py-0.5 font-medium text-white transition hover:bg-emerald-500"
                    >
                      <Play className="h-3 w-3 fill-current" />
                      <span className="hidden sm:inline">
                        {controllableRun.status === "paused" ? t("恢复", "Resume") : t("续跑", "Resume")}
                      </span>
                    </button>
                  )}
                  {controllableRunIsActive && (
                    <>
                      <button
                        type="button"
                        disabled={recoveringRun}
                        onClick={() => void handleRecoverRun(false)}
                        title={t("检查并恢复卡住或中断的任务", "Recover stuck or interrupted tasks")}
                        className="inline-flex items-center gap-0.5 rounded px-1.5 py-0.5 font-medium text-amber-700 transition hover:bg-amber-500/15 disabled:opacity-50 dark:text-amber-300 dark:hover:bg-amber-500/20"
                      >
                        <RotateCcw className={`h-3 w-3 ${recoverMode === "normal" ? "animate-spin" : ""}`} />
                        <span className="hidden md:inline">{t("恢复卡住", "Recover")}</span>
                      </button>
                      {hasInFlightWork && (
                        <button
                          type="button"
                          disabled={recoveringRun}
                          onClick={() => void handleRecoverRun(true)}
                          title={t(
                            "强制中止当前卡死的执行句柄，保存工作树断点后立即续跑",
                            "Force-abort hung in-flight step handles, checkpoint worktrees, and re-dispatch"
                          )}
                          className="inline-flex items-center gap-0.5 rounded px-1.5 py-0.5 font-medium text-rose-700 transition hover:bg-rose-500/15 disabled:opacity-50 dark:text-rose-300 dark:hover:bg-rose-500/20"
                        >
                          <AlertOctagon className={`h-3 w-3 ${recoverMode === "force" ? "animate-pulse" : ""}`} />
                          <span className="hidden md:inline">{t("强制中断续跑", "Force Recover")}</span>
                        </button>
                      )}
                      <button
                        type="button"
                        onClick={() => void handleControlRun("cancel")}
                        title={t("停止运行", "Stop run")}
                        className="inline-flex items-center gap-0.5 rounded px-1.5 py-0.5 font-medium text-rose-600 transition hover:bg-rose-500/15 dark:text-rose-400 dark:hover:bg-rose-500/20"
                      >
                        <Square className="h-2.5 w-2.5 fill-current" />
                        <span className="hidden sm:inline">{t("停止", "Stop")}</span>
                      </button>
                    </>
                  )}
                </div>
              ) : activeRunsCount > 0 ? (
                <button type="button" onClick={() => store.setActiveTab("sessions")} className="inline-flex items-center gap-1 rounded-md bg-emerald-500/10 px-2 py-0.5 font-medium text-emerald-700 transition hover:bg-emerald-500/20 dark:bg-emerald-500/15 dark:text-emerald-300 dark:hover:bg-emerald-500/25">
                  <Workflow className="h-3 w-3" />
                  {t(`${activeRunsCount} 活跃运行`, `${activeRunsCount} active run`)}
                </button>
              ) : null}

              {pendingApprovalsCount > 0 && (
                <button type="button" onClick={() => store.setActiveTab("approvals")} className="inline-flex items-center gap-1 rounded-md bg-violet-500/10 px-2 py-0.5 font-medium text-violet-700 transition hover:bg-violet-500/20 dark:bg-violet-500/15 dark:text-violet-300 dark:hover:bg-violet-500/25">
                  <CheckSquare className="h-3 w-3" />
                  {t(`${pendingApprovalsCount} 待审批`, `${pendingApprovalsCount} pending`)}
                </button>
              )}
            </div>
          </div>
        )}

        {/* Unified Single Workspace Toolbar */}
        <div className="flex flex-wrap items-center justify-between gap-2 border-b border-zinc-200/80 bg-white/75 px-4 py-2 backdrop-blur-xs dark:border-zinc-800/80 dark:bg-zinc-950/75">
          <div className="flex flex-wrap items-center gap-2">
            <div className="inline-flex rounded-lg bg-zinc-100 p-0.5 dark:bg-zinc-900">
              <button
                type="button"
                onClick={() => setViewMode("tree")}
                className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 text-xs font-medium transition ${
                  viewMode === "tree"
                    ? "bg-white text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-zinc-100"
                    : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
                }`}
              >
                <Network className="h-3.5 w-3.5" />
                {t("分支树", "Tree")}
              </button>
              <button
                type="button"
                onClick={() => setViewMode("outline")}
                className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 text-xs font-medium transition ${
                  viewMode === "outline"
                    ? "bg-white text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-zinc-100"
                    : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
                }`}
              >
                <ListTree className="h-3.5 w-3.5" />
                {t("大纲", "Outline")}
              </button>
              <button
                type="button"
                onClick={() => setViewMode("kanban")}
                className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 text-xs font-medium transition ${
                  viewMode === "kanban"
                    ? "bg-white text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-zinc-100"
                    : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
                }`}
              >
                <Columns3 className="h-3.5 w-3.5" />
                {t("看板", "Board")}
              </button>
              <button type="button" onClick={() => store.setActiveTab("sessions")} className="inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 text-xs font-medium text-indigo-600 transition hover:bg-indigo-500/10 dark:text-indigo-300 dark:hover:bg-indigo-500/20">
                <MessagesSquare className="h-3.5 w-3.5" />
                {t("会话模式", "Sessions")}
              </button>
            </div>

            {viewMode !== "kanban" && (
              <div className="hidden items-center gap-0.5 sm:flex">
                <button type="button" onClick={() => setTreeAction((prev) => ({ kind: "expand", seq: (prev?.seq ?? 0) + 1 }))} className="rounded-md px-2 py-1 text-[11px] text-zinc-500 transition hover:bg-zinc-100 hover:text-zinc-900 dark:text-zinc-400 dark:hover:bg-zinc-900 dark:hover:text-zinc-100">
                  {t("展开", "Expand")}
                </button>
                <button type="button" onClick={() => setTreeAction((prev) => ({ kind: "collapse", seq: (prev?.seq ?? 0) + 1 }))} className="rounded-md px-2 py-1 text-[11px] text-zinc-500 transition hover:bg-zinc-100 hover:text-zinc-900 dark:text-zinc-400 dark:hover:bg-zinc-900 dark:hover:text-zinc-100">
                  {t("折叠", "Collapse")}
                </button>
              </div>
            )}
          </div>

          <div className="flex items-center gap-2">
            <div className="relative">
              <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3 w-3 -translate-y-1/2 text-zinc-400" />
              <input
                value={searchQuery}
                onChange={(e) => setSearchQuery(e.target.value)}
                placeholder={t("筛选任务...", "Filter tasks...")}
                className="w-32 rounded-lg border border-zinc-200/80 bg-white py-1 pl-7 pr-6 text-xs text-zinc-800 outline-none transition focus:border-indigo-500 sm:w-44 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
              />
              {searchQuery && (
                <button type="button" aria-label={t("清空筛选", "Clear filter")} onClick={() => setSearchQuery("")} className="absolute right-1.5 top-1/2 -translate-y-1/2 rounded p-0.5 text-zinc-400 hover:text-zinc-700 dark:hover:text-zinc-200">
                  <X className="h-3 w-3" />
                </button>
              )}
            </div>

            {viewMode !== "kanban" && (
              <button
                type="button"
                onClick={() => setShowLegend((v) => !v)}
                title={t("图例说明", "Legend")}
                aria-label={t("图例说明", "Legend")}
                className={`inline-flex h-7 w-7 items-center justify-center rounded-lg transition ${
                  showLegend
                    ? "bg-zinc-900 text-white dark:bg-zinc-100 dark:text-zinc-950"
                    : "text-zinc-400 hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-900"
                }`}
              >
                <HelpCircle className="h-3.5 w-3.5" />
              </button>
            )}

            {parallelDecomposableTaskIds.length >= 2 && (
              <button
                type="button"
                disabled={anyBatchDecomposing}
                title={t(
                  "提前批量生成子任务便于审阅修改；也可直接点击「运行任务」在启动时自动拆解",
                  "Pre-generate subtasks in batch to review or edit first; or click Run directly to auto-decompose on launch"
                )}
                onClick={() => {
                  void store.decomposeTasksBatch(parallelDecomposableTaskIds, { use_mock: false });
                }}
                className="inline-flex items-center gap-1.5 rounded-lg border border-violet-300/80 bg-violet-500/10 px-2.5 py-1.5 text-xs font-medium text-violet-700 transition hover:bg-violet-500/20 disabled:opacity-50 dark:border-violet-500/40 dark:text-violet-200 dark:hover:bg-violet-500/25"
              >
                {anyBatchDecomposing ? (
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                ) : (
                  <Sparkles className="h-3.5 w-3.5" />
                )}
                <span className="hidden sm:inline">{anyBatchDecomposing ? t("并行拆解中...", "Decomposing...") : t( `并行拆解 (${parallelDecomposableTaskIds.length})`, `Parallel Decompose (${parallelDecomposableTaskIds.length})` )}</span>
              </button>
            )}
            <button type="button" onClick={() => openQuickCreate("ready")} className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 text-xs font-medium text-zinc-700 transition hover:bg-zinc-50 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200 dark:hover:bg-zinc-800">
              <Plus className="h-3.5 w-3.5" /> <span className="hidden sm:inline">{t("新建任务", "New Task")}</span>
            </button>
            <button
              type="button"
              disabled={rootEntryIds.length === 0}
              title={t("预览执行步骤并启动任务", "Review steps and start run")}
              onClick={() => store.setCompileModalEntryIds(rootEntryIds)}
              className="inline-flex items-center gap-1.5 rounded-lg bg-indigo-600 px-3 py-1.5 text-xs font-medium text-white shadow-xs transition hover:bg-indigo-500 disabled:opacity-40"
            >
              <Play className="h-3 w-3 fill-current" />
              {t("运行任务", "Run")}
            </button>
          </div>
        </div>

        {/* Main Tree / Kanban + Inspector Split */}
        <div className="relative flex flex-1 overflow-hidden">
          <div className="min-w-0 flex-1 overflow-hidden bg-zinc-50 dark:bg-zinc-950">
            {viewMode !== "kanban" ? (
              <TaskTreeView
                key={store.activeWorkspaceId || "empty"}
                store={store}
                orientation={viewMode === "outline" ? "outline" : "horizontal"}
                searchQuery={searchQuery}
                onClearSearch={() => setSearchQuery("")}
                treeAction={treeAction}
                showLegend={showLegend}
                onCloseLegend={() => setShowLegend(false)}
                onCreateRootTask={() => openQuickCreate("ready")}
              />
            ) : (
              <KanbanBoard key={store.activeWorkspaceId || "empty"} store={store} searchQuery={searchQuery} onCreateQuickTask={openQuickCreate} />
            )}
          </div>

          {selectedTask && ( <TaskInspectorDrawer store={store} task={selectedTask} onClose={() => store.setSelectedTaskId(null)} /> )}
        </div>
      </div>

      {/* Frictionless Create Task Modal */}
      {showCreateModal && (
        <ModalShell
          onClose={() => setShowCreateModal(false)}
          maxWidthClass="max-w-md"
          onSubmit={handleCreateTask}
          title={
            <span className="flex min-w-0 items-center gap-2">
              <span>{t("新建任务", "New Task")}</span>
              {activeWorkspace && (
                <span className={`inline-flex max-w-[180px] items-center gap-1 rounded-md border px-1.5 py-0.5 text-[10px] font-medium ${activeAccent.softBgClass} ${activeAccent.borderClass} ${activeAccent.textClass}`} title={activeWorkspace.root_path}>
                  <span className={`h-1.5 w-1.5 shrink-0 rounded-full ${activeAccent.dotClass}`} />
                  <span className="truncate">{activeWorkspace.name}</span>
                </span>
              )}
            </span>
          }
          footer={<>
            <button type="button" onClick={() => setShowCreateModal(false)} className="rounded-lg px-3 py-1.5 text-xs font-medium text-zinc-600 transition hover:bg-zinc-100 dark:text-zinc-400 dark:hover:bg-zinc-800">{t("取消", "Cancel")}</button>
            <button type="submit" disabled={creatingTask || !newTitle.trim()} className="rounded-lg bg-indigo-600 px-3.5 py-1.5 text-xs font-medium text-white transition hover:bg-indigo-500 disabled:opacity-50">{creatingTask ? t("创建中...", "Creating...") : t("创建任务", "Create Task")}</button>
          </>}
        >
            <div className="space-y-3.5 text-xs">
              <div className="space-y-1.5">
                <input
                  required
                  autoFocus
                  value={newTitle}
                  onChange={(e) => setNewTitle(e.target.value)}
                  placeholder={t("任务标题...", "Task title...")}
                  className="w-full rounded-lg border border-zinc-200 bg-white px-3 py-2 text-sm font-medium text-zinc-900 outline-none transition placeholder:font-normal placeholder:text-zinc-400 focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100"
                />
                {isOverlyLongTaskTitle(newTitle) && (
                  <div className="flex items-center justify-between gap-2 rounded-lg border border-indigo-200/70 bg-indigo-50/70 px-2.5 py-1.5 text-[11px] text-indigo-700 dark:border-indigo-500/30 dark:bg-indigo-500/10 dark:text-indigo-200">
                    <span>
                      {t(
                        "标题较长，可一键提炼简洁标题并将原文保留到描述中",
                        "Title is long — auto-distill a concise title and keep full text in description"
                      )}
                    </span>
                    <button
                      type="button"
                      disabled={generatingTitle}
                      onClick={async () => {
                        setGeneratingTitle(true);
                        try {
                          const res = await store.generateTaskTitle({ text: newTitle, description: newDesc, language: locale });
                          setNewTitle(res.title);
                          setNewDesc(res.description);
                        } finally { setGeneratingTitle(false); }
                      }}
                      className="inline-flex shrink-0 items-center gap-1 rounded-md bg-indigo-600 px-2 py-0.5 text-[11px] font-medium text-white transition hover:bg-indigo-500 disabled:opacity-50"
                    >
                      {generatingTitle ? (
                        <Loader2 className="h-3 w-3 animate-spin" />
                      ) : (
                        <Sparkles className="h-3 w-3" />
                      )}
                      {t("精简标题", "Auto-title")}
                    </button>
                  </div>
                )}
              </div>

              <textarea
                rows={3}
                value={newDesc}
                onChange={(e) => setNewDesc(e.target.value)}
                placeholder={t("任务目标或说明（可选）...", "Add description or goals (optional)...")}
                className="w-full rounded-lg border border-zinc-200 bg-white px-3 py-2 text-xs text-zinc-900 outline-none transition placeholder:text-zinc-400 focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100"
              />

              <button type="button" onClick={() => setShowMoreOptions((v) => !v)} className="inline-flex items-center gap-1 text-[11px] font-medium text-zinc-500 transition hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200">
                <ChevronDown className={`h-3.5 w-3.5 transition-transform ${ showMoreOptions ? "rotate-180" : "" }`} />
                {t("更多选项（状态、提供方、写入范围）", "More options (status, provider, scope)")}
              </button>

              {showMoreOptions && (
                <div className="space-y-3 rounded-xl border border-zinc-200/80 bg-zinc-50/70 p-3 dark:border-zinc-800 dark:bg-zinc-950/60">
                  <div className="grid grid-cols-2 gap-2.5">
                    <div>
                      <label className="mb-1 block font-medium text-zinc-600 dark:text-zinc-400">{t("状态", "Status")}</label>
                      <select value={newStatus} onChange={(e) => setNewStatus(e.target.value as TaskStatus)} className="w-full rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100">
                        <option value="backlog">{t("待办", "Backlog")}</option> <option value="ready">{t("就绪", "Ready")}</option>
                      </select>
                    </div>
                    <div>
                      <label className="mb-1 block font-medium text-zinc-600 dark:text-zinc-400">{t("隔离模式", "Isolation")}</label>
                      <select value={newIso} onChange={(e) => setNewIso(e.target.value as IsolationMode)} className="w-full rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100">
                        <option value="git_worktree">{t("Git 工作树", "Git Worktree")}</option> <option value="shared_lock">{t("共享文件锁", "Shared Lock")}</option>
                        <option value="read_only">{t("只读", "Read Only")}</option>
                      </select>
                    </div>
                  </div>
                  <div className="grid grid-cols-2 gap-2.5">
                    <div>
                      <label className="mb-1 block font-medium text-zinc-600 dark:text-zinc-400">{t("提供方", "Provider")}</label>
                      <select value={newProvider} onChange={(e) => setNewProvider(e.target.value as AgentProvider | "")} className="w-full rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100">
                        <option value="">{t("任意", "Any")}</option> <option value="antigravity">Antigravity</option>
                        <option value="codex">Codex</option> <option value="gemini">Gemini</option>
                        <option value="claude">Claude</option> <option value="mock">Mock</option>
                      </select>
                    </div>
                    <div>
                      <label className="mb-1 block font-medium text-zinc-600 dark:text-zinc-400">{t("角色标签", "Role Tag")}</label>
                      <input
                        value={newRoleTag}
                        onChange={(e) => setNewRoleTag(e.target.value)}
                        placeholder="e.g. backend-dev"
                        className="w-full rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 font-mono text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
                      />
                    </div>
                  </div>
                  <div>
                    <label className="mb-1 block font-medium text-zinc-600 dark:text-zinc-400">{t("写入范围（留空不限）", "Write Scope (empty = unrestricted)")}</label>
                    <input
                      value={newWriteScope}
                      onChange={(e) => setNewWriteScope(e.target.value)}
                      placeholder="crates/lokiro-core/**, web/src/**"
                      className="w-full rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 font-mono text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
                    />
                  </div>
                </div>
              )}
            </div>
        </ModalShell>
      )}

      <WorkspaceSettingsModal
        workspace={showWorkspaceSettings ? activeWorkspace ?? null : null}
        onClose={() => setShowWorkspaceSettings(false)}
        store={store}
      />
    </div>
  );
}
