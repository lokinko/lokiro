import { useEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle, BarChart3, BookOpen, Check, CheckSquare, ChevronDown, Folder, FolderKanban, GitBranch, History, Layers, Link2, ListTodo, MessageSquare, MessagesSquare, Moon, Pause, Play, Plug, Plus, RefreshCw, Settings2, Square, Sun,
} from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import { formatWorkspacePathSummary, getWorkspaceAccent } from "../../state/workspaceSync";
import type { ConsoleTab, Workspace } from "../../types";
import { deriveWorkspaceAntigravityBinding, normalizeWorkingPath, type DerivedWorkspaceAntigravityBinding } from "../../utils/workspacePath";
import { WorkspaceCreateModal, WorkspaceSettingsModal } from "../shared/WorkspaceModals";

interface HeaderProps { store: LokiroStore; }

export function Header({ store }: HeaderProps) {
  const { locale, toggleLocale, t, wsStateLabel, isolationLabel, runStatusLabel } = useI18n();
  const [wsMenuOpen, setWsMenuOpen] = useState(false);
  const wsMenuRef = useRef<HTMLDivElement | null>(null);
  const [showNewWs, setShowNewWs] = useState(false);
  const [editingWsId, setEditingWsId] = useState<string | null>(null);

  const activeAccent = getWorkspaceAccent(store.activeWorkspace?.id ?? store.activeWorkspaceId);
  const activePathSummary = formatWorkspacePathSummary(store.activeWorkspace?.root_path, 2);

  const lastSeq = store.auditEvents.length > 0 ? store.auditEvents[store.auditEvents.length - 1].seq : 0;

  const bindingByWsId = useMemo(() => {
    const map: Record<string, DerivedWorkspaceAntigravityBinding> = {};
    for (const ws of store.workspaces) {
      map[ws.id] = deriveWorkspaceAntigravityBinding(
        ws,
        store.antigravityProjects,
        store.hostAntigravityProjectId,
        store.hostWorkspaceRoot
      );
    }
    return map;
  }, [store.workspaces, store.antigravityProjects, store.hostAntigravityProjectId, store.hostWorkspaceRoot]);

  const activeBinding = store.activeWorkspace ? bindingByWsId[store.activeWorkspace.id] : undefined;
  const editingWorkspace: Workspace | null = useMemo(
    () => (editingWsId ? store.workspaces.find((w) => w.id === editingWsId) ?? null : null),
    [editingWsId, store.workspaces]
  );

  const navItems: Array<{
    id: ConsoleTab;
    label: string;
    Icon: typeof GitBranch;
    badge?: number;
  }> = [
    { id: "board", label: t("任务板", "Board"), Icon: GitBranch }, { id: "sessions", label: t("会话", "Sessions"), Icon: MessagesSquare }, { id: "dashboard", label: t("看板", "Dashboard"), Icon: BarChart3 },
    { id: "approvals", label: t("审批", "Approvals"), Icon: CheckSquare, badge: store.pendingApprovalsCount > 0 ? store.pendingApprovalsCount : undefined }, { id: "context", label: t("上下文", "Context"), Icon: BookOpen, badge: store.pendingProposalsCount > 0 ? store.pendingProposalsCount : undefined },
    { id: "discussions", label: t("讨论", "Discussions"), Icon: MessageSquare }, { id: "connectors", label: t("连接器", "Connectors"), Icon: Plug }, { id: "replay", label: t("回放", "Replay"), Icon: History },
  ];

  useEffect(() => {
    if (!wsMenuOpen) return;
    const onPointerDown = (e: MouseEvent) => {
      if (wsMenuRef.current && !wsMenuRef.current.contains(e.target as Node)) { setWsMenuOpen(false); }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") { e.preventDefault(); setWsMenuOpen(false); }
    };
    window.addEventListener("mousedown", onPointerDown);
    window.addEventListener("keydown", onKeyDown);
    return () => { window.removeEventListener("mousedown", onPointerDown); window.removeEventListener("keydown", onKeyDown); };
  }, [wsMenuOpen]);

  const openNewWsModal = () => {
    setShowNewWs(true);
    void store.refreshAntigravityProjects({ silent: true });
  };

  const handleToggleWsMenu = () => {
    setWsMenuOpen((open) => {
      const next = !open;
      if (next && store.antigravityProjects.length === 0) {
        void store.refreshAntigravityProjects({ silent: true });
      }
      return next;
    });
  };

  const handleRefreshWorkspaces = () => {
    void store.refreshWorkspaceSummaries({ includeWorkspaceList: store.backendMode === "live" });
    void store.refreshAntigravityProjects({ silent: true });
  };

  const isControllableStatus = (status: string) =>
    status === "running" || status === "waiting_approval" || status === "paused";
  const liveOrPausedRun =
    store.activeRun && isControllableStatus(store.activeRun.status)
      ? store.activeRun
      : store.runs.find((r) => isControllableStatus(r.status)) ?? null;

  const handleQuickControlRun = async (action: "pause" | "resume" | "cancel") => {
    if (!liveOrPausedRun) return;
    try {
      await store.controlRun(liveOrPausedRun.id, action);
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("控制运行失败", "Failed to update run state")
      );
    }
  };

  return (
    <>
      <header className="z-20 border-b border-zinc-200/80 bg-white/90 backdrop-blur-md dark:border-zinc-800/80 dark:bg-zinc-950/90">
        <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1.5 px-4 py-2 lg:h-13 lg:flex-nowrap lg:py-0">
          {/* Left: Brand & Workspace */}
          <div className="order-1 flex min-w-0 shrink-0 items-center gap-2">
            <button type="button" onClick={() => store.setActiveTab("board")} className="flex items-center gap-2 rounded-lg pr-1 transition hover:opacity-85">
              <div className="flex h-7 w-7 items-center justify-center rounded-lg bg-indigo-600 text-white shadow-xs"><Layers className="h-3.5 w-3.5" /></div>
              <span className="text-sm font-semibold tracking-tight text-zinc-900 dark:text-zinc-100">Lokiro</span>
            </button>

            <span className="text-zinc-300 dark:text-zinc-700">/</span>

            <div ref={wsMenuRef} className="relative flex min-w-0 items-center gap-1">
              <button
                type="button"
                aria-label={t("当前工作区", "Active Workspace")}
                aria-haspopup="listbox"
                aria-expanded={wsMenuOpen}
                title={
                  store.activeWorkspace ? `${store.activeWorkspace.name} · ${normalizeWorkingPath(store.activeWorkspace.root_path)} (${isolationLabel(store.activeWorkspace.default_isolation)})` : t("选择工作区", "Select workspace")
                }
                onClick={handleToggleWsMenu}
                className={`inline-flex max-w-[180px] items-center gap-1.5 rounded-lg border px-2 py-1 text-xs font-medium text-zinc-800 outline-none transition sm:max-w-[230px] 2xl:max-w-[320px] dark:text-zinc-100 ${
                  wsMenuOpen
                    ? `${activeAccent.activeCardClass} shadow-2xs`
                    : `${activeAccent.borderClass} bg-white/80 hover:bg-zinc-100/80 dark:bg-zinc-900/70 dark:hover:bg-zinc-900`
                }`}
              >
                <span className={`h-2 w-2 shrink-0 rounded-full ${activeAccent.dotClass}`} />
                <span className="truncate">{store.activeWorkspace?.name ?? t("选择工作区", "Select workspace")}</span>
                {activeBinding?.status === "mismatch" && (
                  <AlertTriangle className="h-3 w-3 shrink-0 text-amber-500" aria-label={t("项目绑定不匹配", "Project binding mismatch")} />
                )}
                {store.activeWorkspace && ( <span className="hidden max-w-[110px] shrink-0 truncate font-mono text-[10px] font-normal text-zinc-400 2xl:inline dark:text-zinc-500">{activePathSummary}</span> )}
                <ChevronDown className={`h-3.5 w-3.5 shrink-0 text-zinc-400 transition-transform ${ wsMenuOpen ? "rotate-180" : "" }`} />
              </button>

              {wsMenuOpen && (
                <div role="listbox" aria-label={t("项目空间列表", "Project Spaces")} className="absolute left-0 top-full z-40 mt-1.5 w-76 max-w-[calc(100vw-4rem)] overflow-hidden rounded-xl border border-zinc-200/90 bg-white/98 shadow-xl backdrop-blur-md sm:w-84 dark:border-zinc-800 dark:bg-zinc-900/98">
                  <div className="flex items-center justify-between border-b border-zinc-200/70 px-3 py-2 text-[11px] font-medium text-zinc-500 dark:border-zinc-800 dark:text-zinc-400">
                    <span className="inline-flex items-center gap-1.5"><FolderKanban className="h-3.5 w-3.5" /> {t("切换工作区", "Switch Workspace")}</span>
                    <div className="flex items-center gap-1.5">
                      <span className="font-mono text-[10px]">{store.workspaces.length}</span>
                      <button
                        type="button"
                        disabled={store.summariesRefreshing}
                        onClick={handleRefreshWorkspaces}
                        title={t("刷新工作区与项目发现", "Refresh workspaces & discovered projects")}
                        aria-label={t("刷新工作区与项目发现", "Refresh workspaces & discovered projects")}
                        className="inline-flex h-5 w-5 items-center justify-center rounded text-zinc-400 transition hover:bg-zinc-100 hover:text-zinc-700 disabled:opacity-50 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
                      >
                        <RefreshCw className={`h-3 w-3 ${store.summariesRefreshing ? "animate-spin" : ""}`} />
                      </button>
                    </div>
                  </div>

                  <div className="max-h-80 space-y-1 overflow-y-auto p-1.5">
                    {store.workspaces.map((ws) => {
                      const isActive = ws.id === store.activeWorkspaceId;
                      const accent = getWorkspaceAccent(ws.id);
                      const summary = store.workspaceSummaries[ws.id];
                      const pathSummary = formatWorkspacePathSummary(ws.root_path, 2);
                      const hasActivity = Boolean(
                        summary && (summary.activeRuns > 0 || summary.runningTasks > 0)
                      );
                      const pendingCount = summary?.pendingApprovals ?? 0;
                      const binding = bindingByWsId[ws.id];

                      return (
                        <div
                          key={ws.id}
                          role="option"
                          tabIndex={0}
                          aria-selected={isActive}
                          title={`${ws.name}\n${normalizeWorkingPath(ws.root_path)}\n${isolationLabel(ws.default_isolation)}${binding ? `\n${t(binding.labelZh, binding.labelEn)}` : ""}`}
                          onClick={() => {
                            setWsMenuOpen(false);
                            void store.selectWorkspace(ws.id);
                          }}
                          onKeyDown={(e) => {
                            if (e.key === "Enter" || e.key === " ") {
                              e.preventDefault();
                              setWsMenuOpen(false);
                              void store.selectWorkspace(ws.id);
                            }
                          }}
                          className={`group relative flex w-full cursor-pointer flex-col gap-1 rounded-lg border px-2.5 py-2 text-left transition ${
                            isActive
                              ? accent.activeCardClass
                              : "border-transparent hover:bg-zinc-100/80 dark:hover:bg-zinc-800/70"
                          }`}
                        >
                          <div className="flex items-center justify-between gap-2">
                            <div className="flex min-w-0 items-center gap-1.5">
                              <span className={`h-2 w-2 shrink-0 rounded-full ${accent.dotClass}`} />
                              <span className={`truncate text-xs ${isActive ? "font-semibold text-zinc-900 dark:text-zinc-50" : "font-medium text-zinc-700 dark:text-zinc-200"}`}>{ws.name}</span>
                            </div>

                            <div className="flex shrink-0 items-center gap-1">
                              {hasActivity && <span className="h-1.5 w-1.5 animate-pulse rounded-full bg-emerald-500" title={t("运行中", "Active")} />}
                              {summary && (
                                <span className="inline-flex items-center gap-0.5 font-mono text-[10px] text-zinc-500 dark:text-zinc-400">
                                  <ListTodo className="h-2.5 w-2.5 opacity-70" /> {summary.totalTasks}
                                </span>
                              )}
                              {pendingCount > 0 && (
                                <span className="inline-flex items-center rounded-full bg-violet-500/15 px-1.5 py-0.25 font-mono text-[10px] font-semibold text-violet-700 dark:bg-violet-500/25 dark:text-violet-300">{pendingCount}</span>
                              )}
                              {isActive && <Check className={`h-3.5 w-3.5 ${accent.textClass}`} />}
                              <button
                                type="button"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  setWsMenuOpen(false);
                                  setEditingWsId(ws.id);
                                }}
                                title={t("工作区设置与项目绑定", "Workspace settings & project binding")}
                                aria-label={t(`设置 ${ws.name}`, `Configure ${ws.name}`)}
                                className={`inline-flex h-5 w-5 items-center justify-center rounded-md transition ${
                                  binding?.status === "mismatch"
                                    ? "bg-amber-500/15 text-amber-600 hover:bg-amber-500/25 dark:text-amber-300"
                                    : "text-zinc-400 opacity-75 hover:bg-zinc-200/70 hover:text-zinc-800 hover:opacity-100 sm:opacity-0 sm:group-hover:opacity-100 dark:hover:bg-zinc-700 dark:hover:text-zinc-100"
                                }`}
                              >
                                <Settings2 className="h-3 w-3" />
                              </button>
                            </div>
                          </div>

                          <div className="flex items-center justify-between gap-2 pl-3.5 text-[10px] text-zinc-500 dark:text-zinc-400">
                            <span className="inline-flex min-w-0 items-center gap-1 font-mono">
                              <Folder className="h-2.5 w-2.5 shrink-0 opacity-70" /> <span className="truncate">{pathSummary}</span>
                            </span>
                            <span className="shrink-0 text-[10px] opacity-80">{isolationLabel(ws.default_isolation)}</span>
                          </div>

                          {binding && (
                            <div className="flex items-center gap-1.5 pl-3.5 text-[10px]">
                              <span
                                className={`inline-flex max-w-full items-center gap-1 rounded px-1.5 py-0.25 font-medium ${
                                  binding.status === "bound" || binding.status === "host_matched"
                                    ? "bg-emerald-500/10 text-emerald-700 dark:bg-emerald-500/15 dark:text-emerald-300"
                                    : binding.status === "mismatch"
                                    ? "bg-amber-500/15 text-amber-700 dark:bg-amber-500/20 dark:text-amber-300"
                                    : "bg-zinc-100 text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400"
                                }`}
                              >
                                {binding.status === "mismatch" ? (
                                  <AlertTriangle className="h-2.5 w-2.5 shrink-0" />
                                ) : (
                                  <Link2 className="h-2.5 w-2.5 shrink-0" />
                                )}
                                <span className="truncate">{t(binding.labelZh, binding.labelEn)}</span>
                              </span>
                            </div>
                          )}
                        </div>
                      );
                    })}
                  </div>

                  <div className="border-t border-zinc-200/70 p-1.5 dark:border-zinc-800">
                    <button type="button" onClick={() => { setWsMenuOpen(false); openNewWsModal(); }} className="flex w-full items-center justify-center gap-1.5 rounded-lg px-2.5 py-1.5 text-xs font-medium text-indigo-600 transition hover:bg-indigo-50 dark:text-indigo-400 dark:hover:bg-indigo-500/10">
                      <Plus className="h-3.5 w-3.5" />
                      {t("新建工作区", "New Workspace")}
                    </button>
                  </div>
                </div>
              )}
              <button
                type="button"
                onClick={openNewWsModal}
                title={t("新建工作区", "New Workspace")}
                aria-label={t("新建工作区", "New Workspace")}
                className="inline-flex h-6 w-6 items-center justify-center rounded-md text-zinc-400 transition hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
              >
                <Plus className="h-3.5 w-3.5" />
              </button>
              {store.activeWorkspace && (
                <button
                  type="button"
                  onClick={() => setEditingWsId(store.activeWorkspace!.id)}
                  title={t("当前工作区设置与项目绑定", "Active workspace settings & project binding")}
                  aria-label={t("当前工作区设置与项目绑定", "Active workspace settings & project binding")}
                  className={`inline-flex h-6 w-6 items-center justify-center rounded-md transition ${
                    activeBinding?.status === "mismatch"
                      ? "bg-amber-500/15 text-amber-600 hover:bg-amber-500/25 dark:text-amber-300"
                      : "text-zinc-400 hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
                  }`}
                >
                  <Settings2 className="h-3.5 w-3.5" />
                </button>
              )}
            </div>
          </div>

          {/* Center: Minimal Navigation */}
          <nav aria-label="Primary" className="order-3 flex w-full items-center gap-0.5 overflow-x-auto pb-0.5 lg:order-2 lg:w-auto lg:min-w-0 lg:py-1">
            {navItems.map(({ id, label, Icon, badge }) => {
              const active = store.activeTab === id;
              return (
                <button
                  key={id}
                  type="button"
                  onClick={() => store.setActiveTab(id)}
                  className={`inline-flex items-center gap-1.5 whitespace-nowrap rounded-lg px-2.5 py-1.5 text-xs font-medium transition ${
                    active
                      ? "bg-zinc-900 text-white shadow-xs dark:bg-zinc-100 dark:text-zinc-950"
                      : "text-zinc-500 hover:bg-zinc-100 hover:text-zinc-900 dark:text-zinc-400 dark:hover:bg-zinc-900 dark:hover:text-zinc-100"
                  }`}
                >
                  <Icon className="h-3.5 w-3.5 shrink-0" /> <span>{label}</span>
                  {badge !== undefined && ( <span className={`rounded-full px-1.5 py-0.5 font-mono text-[10px] font-semibold ${ active ? "bg-white/20 text-white dark:bg-zinc-900/20 dark:text-zinc-950" : "bg-indigo-600 text-white" }`}>{badge}</span> )}
                </button>
              );
            })}
          </nav>

          {/* Right: Active run, connection, language & theme */}
          <div className="order-2 flex shrink-0 items-center gap-1.5 lg:order-3">
            {liveOrPausedRun && (
              <div
                className={`hidden items-center gap-0.5 rounded-full border px-1.5 py-0.5 text-[11px] font-medium lg:inline-flex ${
                  liveOrPausedRun.status === "waiting_approval"
                    ? "border-violet-500/25 bg-violet-500/10 text-violet-700 dark:text-violet-300"
                    : liveOrPausedRun.status === "paused"
                    ? "border-amber-500/25 bg-amber-500/10 text-amber-700 dark:text-amber-300"
                    : "border-indigo-500/25 bg-indigo-500/10 text-indigo-600 dark:text-indigo-300"
                }`}
              >
                <button
                  type="button"
                  onClick={() => store.setActiveTab("sessions")}
                  title={t(
                    `当前运行 #${liveOrPausedRun.id.slice(0, 8)} · ${runStatusLabel(liveOrPausedRun.status)}（点击查看会话）`,
                    `Active run #${liveOrPausedRun.id.slice(0, 8)} · ${runStatusLabel(liveOrPausedRun.status)} (open Sessions)`
                  )}
                  className="inline-flex items-center gap-1.5 rounded-full px-1.5 py-0.5 transition hover:bg-black/5 dark:hover:bg-white/10"
                >
                  <span
                    className={`h-1.5 w-1.5 rounded-full ${
                      liveOrPausedRun.status === "waiting_approval"
                        ? "animate-pulse bg-violet-500"
                        : liveOrPausedRun.status === "paused"
                        ? "bg-amber-500"
                        : "animate-pulse bg-indigo-500"
                    }`}
                  />
                  <span>{runStatusLabel(liveOrPausedRun.status)}</span>
                </button>
                {liveOrPausedRun.status === "running" && (
                  <button
                    type="button"
                    onClick={() => void handleQuickControlRun("pause")}
                    title={t("暂停运行", "Pause run")}
                    aria-label={t("暂停运行", "Pause run")}
                    className="inline-flex h-5 w-5 items-center justify-center rounded-full transition hover:bg-black/10 dark:hover:bg-white/15"
                  >
                    <Pause className="h-3 w-3" />
                  </button>
                )}
                {liveOrPausedRun.status === "paused" && (
                  <button
                    type="button"
                    onClick={() => void handleQuickControlRun("resume")}
                    title={t("恢复运行", "Resume run")}
                    aria-label={t("恢复运行", "Resume run")}
                    className="inline-flex h-5 w-5 items-center justify-center rounded-full text-emerald-600 transition hover:bg-emerald-500/15 dark:text-emerald-300"
                  >
                    <Play className="h-3 w-3 fill-current" />
                  </button>
                )}
                <button
                  type="button"
                  onClick={() => void handleQuickControlRun("cancel")}
                  title={t("停止运行", "Stop run")}
                  aria-label={t("停止运行", "Stop run")}
                  className="inline-flex h-5 w-5 items-center justify-center rounded-full text-rose-600 transition hover:bg-rose-500/15 dark:text-rose-400"
                >
                  <Square className="h-2.5 w-2.5 fill-current" />
                </button>
              </div>
            )}

            {store.backendMode === "live" ? (
              <div title={`WebSocket ${store.wsState} · #${lastSeq}`} className="hidden items-center gap-1.5 rounded-full px-2 py-1 text-[11px] font-medium text-zinc-500 sm:inline-flex dark:text-zinc-400">
                <span className={`h-2 w-2 rounded-full ${ store.wsState === "connected" ? "bg-emerald-500" : "bg-amber-400 animate-pulse" }`} />
                <span>{wsStateLabel(store.wsState)}</span>
              </div>
            ) : store.backendMode === "connecting" ? (
              <div className="hidden items-center gap-1.5 rounded-full px-2 py-1 text-[11px] font-medium text-zinc-400 sm:inline-flex"><span className="h-1.5 w-1.5 animate-pulse rounded-full bg-zinc-400" /> <span>{t("连接中...", "Connecting...")}</span></div>
            ) : (
              <button
                type="button"
                onClick={() => void store.connectOrRetry()}
                title={ store.bannerError ?? t("演示模式 — 点击重试连接本地服务", "Demo mode — click to reconnect") }
                className="inline-flex items-center gap-1.5 rounded-full border border-amber-300/70 bg-amber-50 px-2.5 py-1 text-[11px] font-medium text-amber-800 transition hover:bg-amber-100 dark:border-amber-500/30 dark:bg-amber-500/10 dark:text-amber-300 dark:hover:bg-amber-500/20"
              >
                <span className="h-1.5 w-1.5 rounded-full bg-amber-500" />
                <span>{t("演示", "Demo")}</span> <RefreshCw className="h-3 w-3 opacity-70" />
              </button>
            )}

            <button
              type="button"
              onClick={toggleLocale}
              title={locale === "zh" ? "Switch to English" : "切换为中文"}
              aria-label="Toggle language"
              className="inline-flex h-7 items-center justify-center rounded-lg px-2 text-[11px] font-medium text-zinc-500 transition hover:bg-zinc-100 hover:text-zinc-900 dark:text-zinc-400 dark:hover:bg-zinc-900 dark:hover:text-zinc-100"
            >
              {locale === "zh" ? "EN" : "中"}
            </button>

            <button
              type="button"
              onClick={store.toggleTheme}
              title={ store.theme === "dark" ? t("切换浅色主题", "Light mode") : t("切换深色主题", "Dark mode") }
              aria-label="Toggle theme"
              className="inline-flex h-7 w-7 items-center justify-center rounded-lg text-zinc-500 transition hover:bg-zinc-100 hover:text-zinc-900 dark:text-zinc-400 dark:hover:bg-zinc-900 dark:hover:text-zinc-100"
            >
              {store.theme === "dark" ? (
                <Sun className="h-4 w-4" />
              ) : (
                <Moon className="h-4 w-4" />
              )}
            </button>
          </div>
        </div>
      </header>

      <WorkspaceCreateModal open={showNewWs} onClose={() => setShowNewWs(false)} store={store} />
      <WorkspaceSettingsModal workspace={editingWorkspace} onClose={() => setEditingWsId(null)} store={store} />
    </>
  );
}
