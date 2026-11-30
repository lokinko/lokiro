import { useEffect, useMemo, useState } from "react";
import {
  CheckSquare,
  ChevronDown,
  Eye,
  Folder,
  FolderKanban,
  GitFork,
  ListTodo,
  Loader2,
  Lock,
  PanelLeftClose,
  PanelLeftOpen,
  Plus,
  RefreshCw,
  Search,
  X,
} from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import {
  formatWorkspacePathSummary,
  getWorkspaceAccent,
  getWorkspaceInitials,
  type WorkspaceSummary,
} from "../../state/workspaceSync";
import type { IsolationMode, Workspace } from "../../types";

interface WorkspaceSpaceRailProps {
  store: LokiroStore;
  collapsed: boolean;
  onToggleCollapse: () => void;
}

function IsolationMiniIcon({ mode }: { mode: IsolationMode }) {
  if (mode === "git_worktree") {
    return <GitFork className="h-2.5 w-2.5 shrink-0 text-emerald-500" />;
  }
  if (mode === "read_only") {
    return <Eye className="h-2.5 w-2.5 shrink-0 text-sky-500" />;
  }
  return <Lock className="h-2.5 w-2.5 shrink-0 text-amber-500" />;
}

export function WorkspaceSpaceRail({
  store,
  collapsed,
  onToggleCollapse,
}: WorkspaceSpaceRailProps) {
  const { t, isolationLabel } = useI18n();
  const [spaceQuery, setSpaceQuery] = useState("");
  const [showCreateModal, setShowCreateModal] = useState(false);
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [wsName, setWsName] = useState("");
  const [wsPath, setWsPath] = useState("");
  const [wsDesc, setWsDesc] = useState("");
  const [wsIso, setWsIso] = useState<IsolationMode>("git_worktree");
  const [creating, setCreating] = useState(false);

  const filteredWorkspaces = useMemo(() => {
    const q = spaceQuery.trim().toLowerCase();
    if (!q) return store.workspaces;
    return store.workspaces.filter(
      (ws) =>
        ws.name.toLowerCase().includes(q) ||
        ws.root_path.toLowerCase().includes(q) ||
        ws.id.toLowerCase().includes(q)
    );
  }, [spaceQuery, store.workspaces]);

  useEffect(() => {
    if (!showCreateModal) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        setShowCreateModal(false);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [showCreateModal]);

  const handleCreateWorkspace = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!wsName.trim() || !wsPath.trim() || creating) return;
    setCreating(true);
    try {
      await store.createWorkspace({
        name: wsName.trim(),
        root_path: wsPath.trim(),
        description: wsDesc.trim() || undefined,
        default_isolation: wsIso,
      });
      setShowCreateModal(false);
      setShowAdvanced(false);
      setWsName("");
      setWsPath("");
      setWsDesc("");
      setWsIso("git_worktree");
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("创建项目空间失败", "Failed to create workspace")
      );
    } finally {
      setCreating(false);
    }
  };

  const buildTooltip = (ws: Workspace, summary?: WorkspaceSummary) => {
    const lines = [
      ws.name,
      `${t("路径", "Path")}: ${ws.root_path}`,
      `${t("隔离模式", "Isolation")}: ${isolationLabel(ws.default_isolation)}`,
    ];
    if (summary) {
      lines.push(
        t(
          `任务 ${summary.totalTasks} · 进行中 ${summary.runningTasks} · 活跃运行 ${summary.activeRuns} · 待审批 ${summary.pendingApprovals}`,
          `Tasks ${summary.totalTasks} · Running ${summary.runningTasks} · Active runs ${summary.activeRuns} · Pending approvals ${summary.pendingApprovals}`
        )
      );
    }
    return lines.join("\n");
  };

  const handleRefresh = () => {
    void store.refreshWorkspaceSummaries({
      includeWorkspaceList: store.backendMode === "live",
    });
  };

  return (
    <>
      {/* Narrow-screen compact top space switcher strip */}
      <div className="flex shrink-0 items-center gap-1.5 border-b border-zinc-200/80 bg-white/85 px-3 py-1.5 backdrop-blur-xs lg:hidden dark:border-zinc-800/80 dark:bg-zinc-950/85">
        <div className="flex shrink-0 items-center gap-1 text-[11px] font-medium text-zinc-500 dark:text-zinc-400">
          <FolderKanban className="h-3.5 w-3.5" />
          <span className="hidden sm:inline">{t("空间", "Spaces")}</span>
        </div>

        <div className="flex min-w-0 flex-1 items-center gap-1.5 overflow-x-auto py-0.5">
          {store.workspaces.map((ws) => {
            const isActive = ws.id === store.activeWorkspaceId;
            const accent = getWorkspaceAccent(ws.id);
            const summary = store.workspaceSummaries[ws.id];
            const hasActivity = Boolean(
              summary && (summary.activeRuns > 0 || summary.runningTasks > 0)
            );
            const pendingCount = summary?.pendingApprovals ?? 0;

            return (
              <button
                key={ws.id}
                type="button"
                aria-current={isActive ? "true" : undefined}
                title={buildTooltip(ws, summary)}
                onClick={() => void store.selectWorkspace(ws.id)}
                className={`inline-flex shrink-0 items-center gap-1.5 rounded-lg border px-2 py-1 text-xs transition ${
                  isActive
                    ? `${accent.activeCardClass} font-semibold text-zinc-900 shadow-2xs dark:text-zinc-100`
                    : "border-zinc-200/70 bg-white/70 font-medium text-zinc-600 hover:bg-zinc-100 hover:text-zinc-900 dark:border-zinc-800 dark:bg-zinc-900/50 dark:text-zinc-300 dark:hover:bg-zinc-900 dark:hover:text-zinc-100"
                }`}
              >
                <span className={`h-2 w-2 shrink-0 rounded-full ${accent.dotClass}`} />
                <span className="max-w-[132px] truncate">{ws.name}</span>
                {summary && (
                  <span className="rounded bg-zinc-900/6 px-1 py-0.25 font-mono text-[10px] text-zinc-500 dark:bg-white/8 dark:text-zinc-400">
                    {summary.totalTasks}
                  </span>
                )}
                {hasActivity && (
                  <span
                    className="h-1.5 w-1.5 animate-pulse rounded-full bg-emerald-500"
                    title={t("存在运行中任务或活跃运行", "Active run / running tasks")}
                  />
                )}
                {pendingCount > 0 && (
                  <span
                    className="inline-flex items-center rounded-full bg-violet-500/15 px-1.5 py-0.25 font-mono text-[10px] font-semibold text-violet-700 dark:bg-violet-500/25 dark:text-violet-300"
                    title={t(`${pendingCount} 项待审批`, `${pendingCount} pending approvals`)}
                  >
                    {pendingCount}
                  </span>
                )}
              </button>
            );
          })}
        </div>

        <div className="flex shrink-0 items-center gap-1">
          <button
            type="button"
            onClick={handleRefresh}
            disabled={store.summariesRefreshing}
            title={t("刷新项目空间统计", "Refresh workspace stats")}
            aria-label={t("刷新项目空间统计", "Refresh workspace stats")}
            className="inline-flex h-6.5 w-6.5 items-center justify-center rounded-md text-zinc-400 transition hover:bg-zinc-100 hover:text-zinc-700 disabled:opacity-50 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
          >
            <RefreshCw
              className={`h-3 w-3 ${store.summariesRefreshing ? "animate-spin" : ""}`}
            />
          </button>
          <button
            type="button"
            onClick={() => setShowCreateModal(true)}
            title={t("新建项目空间", "New Project Space")}
            aria-label={t("新建项目空间", "New Project Space")}
            className="inline-flex items-center gap-1 rounded-lg border border-zinc-200 bg-white px-2 py-1 text-[11px] font-medium text-zinc-700 transition hover:bg-zinc-50 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200 dark:hover:bg-zinc-800"
          >
            <Plus className="h-3 w-3" />
            <span className="hidden sm:inline">{t("新建", "New")}</span>
          </button>
        </div>
      </div>

      {/* Desktop collapsible vertical space rail */}
      {collapsed ? (
        <aside
          aria-label={t("项目空间栏", "Project Spaces Rail")}
          className="hidden w-13 shrink-0 flex-col items-center border-r border-zinc-200/80 bg-white/80 py-2 dark:border-zinc-800/80 dark:bg-zinc-950/80 lg:flex"
        >
          <button
            type="button"
            onClick={onToggleCollapse}
            title={t("展开项目空间栏", "Expand Project Spaces")}
            aria-label={t("展开项目空间栏", "Expand Project Spaces")}
            className="inline-flex h-8 w-8 items-center justify-center rounded-lg text-zinc-500 transition hover:bg-zinc-100 hover:text-zinc-900 dark:text-zinc-400 dark:hover:bg-zinc-900 dark:hover:text-zinc-100"
          >
            <PanelLeftOpen className="h-4 w-4" />
          </button>

          <div className="my-2 h-px w-7 bg-zinc-200/80 dark:bg-zinc-800" />

          <div className="flex w-full flex-1 flex-col items-center gap-2 overflow-y-auto px-1.5 py-1">
            {store.workspaces.map((ws) => {
              const isActive = ws.id === store.activeWorkspaceId;
              const accent = getWorkspaceAccent(ws.id);
              const summary = store.workspaceSummaries[ws.id];
              const hasActivity = Boolean(
                summary && (summary.activeRuns > 0 || summary.runningTasks > 0)
              );
              const pendingCount = summary?.pendingApprovals ?? 0;

              return (
                <button
                  key={ws.id}
                  type="button"
                  aria-current={isActive ? "true" : undefined}
                  title={buildTooltip(ws, summary)}
                  onClick={() => void store.selectWorkspace(ws.id)}
                  className={`relative flex h-9 w-9 shrink-0 items-center justify-center rounded-xl text-[11px] font-bold tracking-tight transition ${
                    isActive
                      ? `${accent.avatarClass} ring-2 shadow-xs`
                      : "bg-zinc-100/90 text-zinc-600 hover:bg-zinc-200/80 hover:text-zinc-900 dark:bg-zinc-900 dark:text-zinc-400 dark:hover:bg-zinc-800 dark:hover:text-zinc-100"
                  }`}
                >
                  {isActive && (
                    <span
                      className={`absolute -left-1.5 top-2 bottom-2 w-1 rounded-r-full ${accent.barClass}`}
                    />
                  )}
                  <span>{getWorkspaceInitials(ws.name)}</span>
                  <span
                    className={`absolute -bottom-0.5 -left-0.5 h-2.5 w-2.5 rounded-full border-2 border-white dark:border-zinc-950 ${accent.dotClass}`}
                  />
                  {hasActivity && (
                    <span className="absolute -right-0.5 -top-0.5 h-2.5 w-2.5 animate-pulse rounded-full border-2 border-white bg-emerald-500 dark:border-zinc-950" />
                  )}
                  {pendingCount > 0 && (
                    <span className="absolute -bottom-1 -right-1 flex h-4 min-w-4 items-center justify-center rounded-full bg-violet-600 px-1 font-mono text-[9px] font-semibold text-white shadow-xs">
                      {pendingCount > 9 ? "9+" : pendingCount}
                    </span>
                  )}
                </button>
              );
            })}
          </div>

          <div className="mt-2 flex flex-col items-center gap-1 pt-1">
            <button
              type="button"
              onClick={() => setShowCreateModal(true)}
              title={t("新建项目空间", "New Project Space")}
              aria-label={t("新建项目空间", "New Project Space")}
              className="inline-flex h-8 w-8 items-center justify-center rounded-lg border border-dashed border-zinc-300 text-zinc-500 transition hover:border-indigo-400 hover:bg-indigo-50/50 hover:text-indigo-600 dark:border-zinc-700 dark:text-zinc-400 dark:hover:border-indigo-500/60 dark:hover:bg-indigo-500/10 dark:hover:text-indigo-300"
            >
              <Plus className="h-4 w-4" />
            </button>
          </div>
        </aside>
      ) : (
        <aside
          aria-label={t("项目空间栏", "Project Spaces Rail")}
          className="hidden w-64 shrink-0 flex-col border-r border-zinc-200/80 bg-white/80 dark:border-zinc-800/80 dark:bg-zinc-950/80 lg:flex"
        >
          {/* Rail header */}
          <div className="flex items-center justify-between gap-2 border-b border-zinc-200/80 px-3 py-2.5 dark:border-zinc-800/80">
            <div className="flex min-w-0 items-center gap-1.5">
              <FolderKanban className="h-3.5 w-3.5 shrink-0 text-zinc-500 dark:text-zinc-400" />
              <span className="truncate text-xs font-semibold text-zinc-800 dark:text-zinc-100">
                {t("项目空间", "Project Spaces")}
              </span>
              <span className="rounded-full bg-zinc-100 px-1.5 py-0.25 font-mono text-[10px] font-medium text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400">
                {store.workspaces.length}
              </span>
            </div>

            <div className="flex shrink-0 items-center gap-0.5">
              <button
                type="button"
                onClick={handleRefresh}
                disabled={store.summariesRefreshing}
                title={t("刷新空间列表与统计", "Refresh workspaces & stats")}
                aria-label={t("刷新空间列表与统计", "Refresh workspaces & stats")}
                className="inline-flex h-6 w-6 items-center justify-center rounded-md text-zinc-400 transition hover:bg-zinc-100 hover:text-zinc-700 disabled:opacity-50 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
              >
                <RefreshCw
                  className={`h-3 w-3 ${store.summariesRefreshing ? "animate-spin" : ""}`}
                />
              </button>
              <button
                type="button"
                onClick={() => setShowCreateModal(true)}
                title={t("新建项目空间", "New Project Space")}
                aria-label={t("新建项目空间", "New Project Space")}
                className="inline-flex h-6 w-6 items-center justify-center rounded-md text-zinc-400 transition hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
              >
                <Plus className="h-3.5 w-3.5" />
              </button>
              <button
                type="button"
                onClick={onToggleCollapse}
                title={t("折叠项目空间栏", "Collapse Project Spaces")}
                aria-label={t("折叠项目空间栏", "Collapse Project Spaces")}
                className="inline-flex h-6 w-6 items-center justify-center rounded-md text-zinc-400 transition hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
              >
                <PanelLeftClose className="h-3.5 w-3.5" />
              </button>
            </div>
          </div>

          {/* Optional search when workspace count grows */}
          {store.workspaces.length >= 6 && (
            <div className="border-b border-zinc-200/70 px-2.5 py-2 dark:border-zinc-800/70">
              <div className="relative">
                <Search className="pointer-events-none absolute left-2 top-1/2 h-3 w-3 -translate-y-1/2 text-zinc-400" />
                <input
                  value={spaceQuery}
                  onChange={(e) => setSpaceQuery(e.target.value)}
                  placeholder={t("筛选项目空间...", "Filter spaces...")}
                  className="w-full rounded-lg border border-zinc-200/80 bg-zinc-50/70 py-1 pl-6.5 pr-6 text-[11px] text-zinc-800 outline-none transition focus:border-indigo-500 focus:bg-white dark:border-zinc-800 dark:bg-zinc-900/70 dark:text-zinc-100 dark:focus:bg-zinc-900"
                />
                {spaceQuery && (
                  <button
                    type="button"
                    aria-label={t("清空筛选", "Clear filter")}
                    onClick={() => setSpaceQuery("")}
                    className="absolute right-1.5 top-1/2 -translate-y-1/2 rounded p-0.5 text-zinc-400 hover:text-zinc-700 dark:hover:text-zinc-200"
                  >
                    <X className="h-3 w-3" />
                  </button>
                )}
              </div>
            </div>
          )}

          {/* Workspace cards list */}
          <div className="flex-1 space-y-1.5 overflow-y-auto p-2">
            {filteredWorkspaces.map((ws) => {
              const isActive = ws.id === store.activeWorkspaceId;
              const accent = getWorkspaceAccent(ws.id);
              const summary = store.workspaceSummaries[ws.id];
              const pathSummary = formatWorkspacePathSummary(ws.root_path);
              const activeRuns = summary?.activeRuns ?? 0;
              const runningTasks = summary?.runningTasks ?? 0;
              const pendingApprovals = summary?.pendingApprovals ?? 0;
              const hasActiveRun = activeRuns > 0 || runningTasks > 0;

              return (
                <button
                  key={ws.id}
                  type="button"
                  aria-current={isActive ? "true" : undefined}
                  title={buildTooltip(ws, summary)}
                  onClick={() => void store.selectWorkspace(ws.id)}
                  className={`group relative flex w-full flex-col gap-1.5 overflow-hidden rounded-xl border py-2 pl-3 pr-2.5 text-left transition ${
                    isActive
                      ? `${accent.activeCardClass} shadow-2xs`
                      : "border-transparent bg-transparent hover:border-zinc-200/80 hover:bg-zinc-50/90 dark:hover:border-zinc-800 dark:hover:bg-zinc-900/70"
                  }`}
                >
                  {/* Stable color vertical accent bar */}
                  <span
                    className={`absolute bottom-1.5 left-0 top-1.5 w-1 rounded-r-full transition-opacity ${
                      accent.barClass
                    } ${isActive ? "opacity-100" : "opacity-35 group-hover:opacity-75"}`}
                  />

                  {/* Row 1: Space dot + Name + Live / Loading indicator */}
                  <div className="flex items-center justify-between gap-1.5">
                    <div className="flex min-w-0 items-center gap-1.5">
                      <span className={`h-2 w-2 shrink-0 rounded-full ${accent.dotClass}`} />
                      <span
                        className={`truncate text-xs ${
                          isActive
                            ? "font-semibold text-zinc-900 dark:text-zinc-50"
                            : "font-medium text-zinc-700 group-hover:text-zinc-900 dark:text-zinc-200 dark:group-hover:text-zinc-50"
                        }`}
                      >
                        {ws.name}
                      </span>
                    </div>

                    {isActive && store.isWorkspaceLoading ? (
                      <Loader2 className="h-3 w-3 shrink-0 animate-spin text-zinc-400" />
                    ) : hasActiveRun ? (
                      <span
                        className="inline-flex shrink-0 items-center gap-1 rounded-full bg-emerald-500/12 px-1.5 py-0.25 text-[10px] font-medium text-emerald-700 dark:bg-emerald-500/20 dark:text-emerald-300"
                        title={t(
                          `进行中任务 ${runningTasks} · 活跃运行 ${activeRuns}`,
                          `${runningTasks} running task(s) · ${activeRuns} active run(s)`
                        )}
                      >
                        <span className="h-1.5 w-1.5 animate-pulse rounded-full bg-emerald-500" />
                        {runningTasks > 0 ? runningTasks : activeRuns}
                      </span>
                    ) : isActive ? (
                      <span
                        className={`shrink-0 rounded-full px-1.5 py-0.25 text-[9px] font-semibold ${accent.softBgClass} ${accent.textClass}`}
                      >
                        {t("当前", "Active")}
                      </span>
                    ) : null}
                  </div>

                  {/* Row 2: root_path summary */}
                  <div className="flex items-center gap-1 text-[10px] text-zinc-500 dark:text-zinc-400">
                    <Folder className="h-2.5 w-2.5 shrink-0 opacity-70" />
                    <span className="truncate font-mono">{pathSummary}</span>
                  </div>

                  {/* Row 3: Default isolation mode + Real-time stats */}
                  <div className="flex flex-wrap items-center justify-between gap-1 pt-0.5">
                    <span className="inline-flex items-center gap-1 rounded-md bg-zinc-100/90 px-1.5 py-0.5 text-[10px] font-medium text-zinc-600 dark:bg-zinc-800/80 dark:text-zinc-300">
                      <IsolationMiniIcon mode={ws.default_isolation} />
                      <span className="truncate">{isolationLabel(ws.default_isolation)}</span>
                    </span>

                    <div className="flex items-center gap-1">
                      <span
                        className="inline-flex items-center gap-1 rounded-md bg-zinc-100/80 px-1.5 py-0.5 font-mono text-[10px] text-zinc-600 dark:bg-zinc-800/70 dark:text-zinc-300"
                        title={
                          summary
                            ? t(
                                `共 ${summary.totalTasks} 个任务（已完成 ${summary.doneTasks}）`,
                                `${summary.totalTasks} total task(s) (${summary.doneTasks} done)`
                              )
                            : t("任务数加载中", "Loading task count")
                        }
                      >
                        <ListTodo className="h-2.5 w-2.5 opacity-70" />
                        {summary ? summary.totalTasks : "—"}
                      </span>

                      {pendingApprovals > 0 && (
                        <span
                          className="inline-flex items-center gap-0.5 rounded-md bg-violet-500/12 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-violet-700 dark:bg-violet-500/20 dark:text-violet-300"
                          title={t(
                            `${pendingApprovals} 项待审批`,
                            `${pendingApprovals} pending approval(s)`
                          )}
                        >
                          <CheckSquare className="h-2.5 w-2.5" />
                          {pendingApprovals}
                        </span>
                      )}
                    </div>
                  </div>
                </button>
              );
            })}

            {filteredWorkspaces.length === 0 && (
              <div className="rounded-xl border border-dashed border-zinc-200 px-3 py-5 text-center text-[11px] text-zinc-400 dark:border-zinc-800">
                {t("没有匹配的项目空间", "No matching workspaces")}
              </div>
            )}
          </div>

          {/* Footer: Quick New Project Space CTA */}
          <div className="border-t border-zinc-200/80 p-2 dark:border-zinc-800/80">
            <button
              type="button"
              onClick={() => setShowCreateModal(true)}
              className="flex w-full items-center justify-center gap-1.5 rounded-xl border border-dashed border-zinc-300/90 bg-zinc-50/70 px-2.5 py-1.5 text-xs font-medium text-zinc-600 transition hover:border-indigo-400 hover:bg-indigo-50/60 hover:text-indigo-700 dark:border-zinc-700/90 dark:bg-zinc-900/50 dark:text-zinc-300 dark:hover:border-indigo-500/60 dark:hover:bg-indigo-500/10 dark:hover:text-indigo-300"
            >
              <Plus className="h-3.5 w-3.5" />
              {t("新建项目空间", "New Project Space")}
            </button>
          </div>
        </aside>
      )}

      {/* Quick Create Project Space Modal */}
      {showCreateModal && (
        <div
          role="dialog"
          aria-modal="true"
          className="fixed inset-0 z-50 flex items-center justify-center bg-zinc-950/50 p-4 backdrop-blur-xs"
          onClick={() => setShowCreateModal(false)}
        >
          <form
            onClick={(e) => e.stopPropagation()}
            onSubmit={handleCreateWorkspace}
            className="w-full max-w-md rounded-2xl border border-zinc-200 bg-white p-5 shadow-2xl dark:border-zinc-800 dark:bg-zinc-900"
          >
            <div className="mb-4 flex items-center justify-between">
              <div className="flex items-center gap-2">
                <span className="flex h-7 w-7 items-center justify-center rounded-lg bg-indigo-500/10 text-indigo-600 dark:bg-indigo-500/20 dark:text-indigo-300">
                  <FolderKanban className="h-4 w-4" />
                </span>
                <h2 className="text-sm font-semibold text-zinc-900 dark:text-zinc-100">
                  {t("新建项目空间", "New Project Space")}
                </h2>
              </div>
              <button
                type="button"
                onClick={() => setShowCreateModal(false)}
                className="rounded-lg p-1 text-zinc-400 transition hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
              >
                <X className="h-4 w-4" />
              </button>
            </div>

            <div className="space-y-3.5 text-xs">
              <div>
                <label className="mb-1 block font-medium text-zinc-700 dark:text-zinc-300">
                  {t("项目空间名称", "Space Name")}
                </label>
                <input
                  required
                  autoFocus
                  value={wsName}
                  onChange={(e) => setWsName(e.target.value)}
                  placeholder="e.g. lokiro-backend"
                  className="w-full rounded-lg border border-zinc-200 bg-white px-3 py-2 text-zinc-900 outline-none transition focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100"
                />
              </div>

              <div>
                <label className="mb-1 block font-medium text-zinc-700 dark:text-zinc-300">
                  {t("仓库根目录", "Repository Path")}
                </label>
                <input
                  required
                  value={wsPath}
                  onChange={(e) => setWsPath(e.target.value)}
                  placeholder="e.g. /Users/dev/repos/my-project"
                  className="w-full rounded-lg border border-zinc-200 bg-white px-3 py-2 font-mono text-zinc-900 outline-none transition focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100"
                />
              </div>

              <button
                type="button"
                onClick={() => setShowAdvanced((v) => !v)}
                className="inline-flex items-center gap-1 text-[11px] font-medium text-zinc-500 transition hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
              >
                <ChevronDown
                  className={`h-3.5 w-3.5 transition-transform ${
                    showAdvanced ? "rotate-180" : ""
                  }`}
                />
                {t("更多选项（隔离模式、简介）", "More options (isolation, description)")}
              </button>

              {showAdvanced && (
                <div className="space-y-3 rounded-xl border border-zinc-200/80 bg-zinc-50/70 p-3 dark:border-zinc-800 dark:bg-zinc-950/60">
                  <div>
                    <label className="mb-1 block font-medium text-zinc-700 dark:text-zinc-300">
                      {t("默认隔离模式", "Default Isolation")}
                    </label>
                    <select
                      value={wsIso}
                      onChange={(e) => setWsIso(e.target.value as IsolationMode)}
                      className="w-full rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
                    >
                      <option value="git_worktree">
                        {t("Git 工作树（分支隔离）", "Git Worktree (isolated branches)")}
                      </option>
                      <option value="shared_lock">
                        {t("共享文件锁（Glob 租约）", "Shared Lock (file globs)")}
                      </option>
                      <option value="read_only">{t("只读", "Read Only")}</option>
                    </select>
                  </div>

                  <div>
                    <label className="mb-1 block font-medium text-zinc-700 dark:text-zinc-300">
                      {t("简介", "Description")}
                    </label>
                    <textarea
                      rows={2}
                      value={wsDesc}
                      onChange={(e) => setWsDesc(e.target.value)}
                      placeholder={t("可选空间说明", "Optional space summary")}
                      className="w-full rounded-lg border border-zinc-200 bg-white px-3 py-2 text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
                    />
                  </div>
                </div>
              )}
            </div>

            <div className="mt-5 flex justify-end gap-2">
              <button
                type="button"
                onClick={() => setShowCreateModal(false)}
                className="rounded-lg px-3 py-1.5 text-xs font-medium text-zinc-600 transition hover:bg-zinc-100 dark:text-zinc-400 dark:hover:bg-zinc-800"
              >
                {t("取消", "Cancel")}
              </button>
              <button
                type="submit"
                disabled={creating || !wsName.trim() || !wsPath.trim()}
                className="rounded-lg bg-indigo-600 px-3.5 py-1.5 text-xs font-medium text-white transition hover:bg-indigo-500 disabled:opacity-50"
              >
                {creating ? t("创建中...", "Creating...") : t("创建空间", "Create Space")}
              </button>
            </div>
          </form>
        </div>
      )}
    </>
  );
}
