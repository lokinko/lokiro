import { useEffect, useMemo, useState } from "react";
import {
  BarChart3,
  BookOpen,
  CheckSquare,
  ChevronDown,
  GitBranch,
  History,
  Layers,
  MessageSquare,
  MessagesSquare,
  Moon,
  Plug,
  Plus,
  RefreshCw,
  Sun,
  Workflow,
  X,
} from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { ConsoleTab, IsolationMode } from "../../types";
import {
  deriveWorkspaceNameFromPath,
  findWorkspaceByWorkingPath,
  normalizeWorkingPath,
} from "../../utils/workspacePath";

interface HeaderProps {
  store: LokiroStore;
}

export function Header({ store }: HeaderProps) {
  const { locale, toggleLocale, t, wsStateLabel } = useI18n();
  const [showNewWs, setShowNewWs] = useState(false);
  const [showAdvancedWs, setShowAdvancedWs] = useState(false);
  const [wsName, setWsName] = useState("");
  const [wsPath, setWsPath] = useState("");
  const [wsDesc, setWsDesc] = useState("");
  const [wsIso, setWsIso] = useState<IsolationMode>("git_worktree");
  const [creating, setCreating] = useState(false);

  const lastSeq =
    store.auditEvents.length > 0
      ? store.auditEvents[store.auditEvents.length - 1].seq
      : 0;

  const navItems: Array<{
    id: ConsoleTab;
    label: string;
    Icon: typeof GitBranch;
    badge?: number;
  }> = [
    { id: "board", label: t("任务板", "Board"), Icon: GitBranch },
    { id: "sessions", label: t("会话", "Sessions"), Icon: MessagesSquare },
    { id: "dashboard", label: t("看板", "Dashboard"), Icon: BarChart3 },
    { id: "waves", label: t("波次", "Waves"), Icon: Workflow },
    {
      id: "approvals",
      label: t("审批", "Approvals"),
      Icon: CheckSquare,
      badge: store.pendingApprovalsCount > 0 ? store.pendingApprovalsCount : undefined,
    },
    {
      id: "context",
      label: t("上下文", "Context"),
      Icon: BookOpen,
      badge: store.pendingProposalsCount > 0 ? store.pendingProposalsCount : undefined,
    },
    { id: "discussions", label: t("讨论", "Discussions"), Icon: MessageSquare },
    { id: "connectors", label: t("连接器", "Connectors"), Icon: Plug },
    { id: "replay", label: t("回放", "Replay"), Icon: History },
  ];

  useEffect(() => {
    if (!showNewWs) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        setShowNewWs(false);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [showNewWs]);

  const normalizedWsPath = useMemo(() => normalizeWorkingPath(wsPath), [wsPath]);
  const existingSamePathWs = useMemo(
    () => findWorkspaceByWorkingPath(store.workspaces, wsPath),
    [store.workspaces, wsPath]
  );
  const derivedWsName = useMemo(
    () => deriveWorkspaceNameFromPath(normalizedWsPath),
    [normalizedWsPath]
  );

  const handleCreateWorkspace = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!normalizedWsPath) return;
    setCreating(true);
    try {
      await store.resolveOrCreateWorkspaceByPath({
        root_path: normalizedWsPath,
        name: wsName.trim() || undefined,
        description: wsDesc.trim() || undefined,
        default_isolation: wsIso,
      });
      setShowNewWs(false);
      setShowAdvancedWs(false);
      setWsName("");
      setWsPath("");
      setWsDesc("");
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("创建工作区失败", "Failed to create workspace")
      );
    } finally {
      setCreating(false);
    }
  };

  const isRunLive =
    store.activeRun &&
    (store.activeRun.status === "running" || store.activeRun.status === "waiting_approval");

  return (
    <>
      <header className="z-20 border-b border-zinc-200/80 bg-white/90 backdrop-blur-md dark:border-zinc-800/80 dark:bg-zinc-950/90">
        <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1.5 px-4 py-2 lg:h-13 lg:flex-nowrap lg:py-0">
          {/* Left: Brand & Workspace */}
          <div className="order-1 flex min-w-0 shrink-0 items-center gap-2">
            <button
              type="button"
              onClick={() => store.setActiveTab("board")}
              className="flex items-center gap-2 rounded-lg pr-1 transition hover:opacity-85"
            >
              <div className="flex h-7 w-7 items-center justify-center rounded-lg bg-indigo-600 text-white shadow-xs">
                <Layers className="h-3.5 w-3.5" />
              </div>
              <span className="text-sm font-semibold tracking-tight text-zinc-900 dark:text-zinc-100">
                Lokiro
              </span>
            </button>

            <span className="text-zinc-300 dark:text-zinc-700">/</span>

            <div className="flex min-w-0 items-center gap-1">
              <div className="relative flex items-center">
                <select
                  aria-label={t("当前工作区", "Active Workspace")}
                  title={
                    store.activeWorkspace
                      ? `${store.activeWorkspace.name} (${normalizeWorkingPath(store.activeWorkspace.root_path)})`
                      : t("选择工作区", "Select workspace")
                  }
                  value={store.activeWorkspaceId}
                  onChange={(e) => void store.selectWorkspace(e.target.value)}
                  className="max-w-[140px] appearance-none truncate rounded-lg border border-transparent bg-transparent py-1 pl-2 pr-6 text-xs font-medium text-zinc-700 outline-none transition hover:bg-zinc-100 focus:border-zinc-300 sm:max-w-[200px] dark:text-zinc-200 dark:hover:bg-zinc-900 dark:focus:border-zinc-700"
                >
                  {store.workspaces.map((ws) => (
                    <option key={ws.id} value={ws.id} className="bg-white dark:bg-zinc-900">
                      {ws.name} — {normalizeWorkingPath(ws.root_path)}
                    </option>
                  ))}
                </select>
                <ChevronDown className="pointer-events-none absolute right-1.5 h-3.5 w-3.5 text-zinc-400" />
              </div>
              <button
                type="button"
                onClick={() => setShowNewWs(true)}
                title={t("新建工作区", "New Workspace")}
                aria-label={t("新建工作区", "New Workspace")}
                className="inline-flex h-6 w-6 items-center justify-center rounded-md text-zinc-400 transition hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
              >
                <Plus className="h-3.5 w-3.5" />
              </button>
            </div>
          </div>

          {/* Center: Minimal Navigation */}
          <nav
            aria-label="Primary"
            className="order-3 flex w-full items-center gap-0.5 overflow-x-auto pb-0.5 lg:order-2 lg:w-auto lg:min-w-0 lg:py-1"
          >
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
                  <Icon className="h-3.5 w-3.5 shrink-0" />
                  <span>{label}</span>
                  {badge !== undefined && (
                    <span
                      className={`rounded-full px-1.5 py-0.5 font-mono text-[10px] font-semibold ${
                        active
                          ? "bg-white/20 text-white dark:bg-zinc-900/20 dark:text-zinc-950"
                          : "bg-indigo-600 text-white"
                      }`}
                    >
                      {badge}
                    </span>
                  )}
                </button>
              );
            })}
          </nav>

          {/* Right: Active run, connection, language & theme */}
          <div className="order-2 flex shrink-0 items-center gap-1.5 lg:order-3">
            {isRunLive && store.activeRun && (
              <button
                type="button"
                onClick={() => store.setActiveTab("waves")}
                title={t(
                  `当前运行 · 第 ${store.activeRun.current_wave + 1} 波次`,
                  `Active run · Wave ${store.activeRun.current_wave + 1}`
                )}
                className="hidden items-center gap-1.5 rounded-full bg-indigo-500/10 px-2.5 py-1 text-[11px] font-medium text-indigo-600 transition hover:bg-indigo-500/15 lg:inline-flex dark:text-indigo-300"
              >
                <span className="h-1.5 w-1.5 animate-pulse rounded-full bg-indigo-500" />
                {t(`波次 ${store.activeRun.current_wave + 1}`, `Wave ${store.activeRun.current_wave + 1}`)}
              </button>
            )}

            {store.backendMode === "live" ? (
              <div
                title={`WebSocket ${store.wsState} · #${lastSeq}`}
                className="hidden items-center gap-1.5 rounded-full px-2 py-1 text-[11px] font-medium text-zinc-500 sm:inline-flex dark:text-zinc-400"
              >
                <span
                  className={`h-2 w-2 rounded-full ${
                    store.wsState === "connected"
                      ? "bg-emerald-500"
                      : "bg-amber-400 animate-pulse"
                  }`}
                />
                <span>{wsStateLabel(store.wsState)}</span>
              </div>
            ) : store.backendMode === "connecting" ? (
              <div className="hidden items-center gap-1.5 rounded-full px-2 py-1 text-[11px] font-medium text-zinc-400 sm:inline-flex">
                <span className="h-1.5 w-1.5 animate-pulse rounded-full bg-zinc-400" />
                <span>{t("连接中...", "Connecting...")}</span>
              </div>
            ) : (
              <button
                type="button"
                onClick={() => void store.connectOrRetry()}
                title={
                  store.bannerError ??
                  t("演示模式 — 点击重试连接本地服务", "Demo mode — click to reconnect")
                }
                className="inline-flex items-center gap-1.5 rounded-full border border-amber-300/70 bg-amber-50 px-2.5 py-1 text-[11px] font-medium text-amber-800 transition hover:bg-amber-100 dark:border-amber-500/30 dark:bg-amber-500/10 dark:text-amber-300 dark:hover:bg-amber-500/20"
              >
                <span className="h-1.5 w-1.5 rounded-full bg-amber-500" />
                <span>{t("演示", "Demo")}</span>
                <RefreshCw className="h-3 w-3 opacity-70" />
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
              title={
                store.theme === "dark"
                  ? t("切换浅色主题", "Light mode")
                  : t("切换深色主题", "Dark mode")
              }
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

      {/* Create Workspace Modal */}
      {showNewWs && (
        <div
          role="dialog"
          aria-modal="true"
          className="fixed inset-0 z-50 flex items-center justify-center bg-zinc-950/50 p-4 backdrop-blur-xs"
          onClick={() => setShowNewWs(false)}
        >
          <form
            onClick={(e) => e.stopPropagation()}
            onSubmit={handleCreateWorkspace}
            className="w-full max-w-md rounded-2xl border border-zinc-200 bg-white p-5 shadow-2xl dark:border-zinc-800 dark:bg-zinc-900"
          >
            <div className="mb-4 flex items-center justify-between">
              <h2 className="text-sm font-semibold text-zinc-900 dark:text-zinc-100">
                {t("新建工作区", "New Workspace")}
              </h2>
              <button
                type="button"
                onClick={() => setShowNewWs(false)}
                className="rounded-lg p-1 text-zinc-400 transition hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
              >
                <X className="h-4 w-4" />
              </button>
            </div>

            <div className="space-y-3.5 text-xs">
              <div>
                <label className="mb-1 block font-medium text-zinc-700 dark:text-zinc-300">
                  {t("仓库根目录 / 工作路径", "Repository Path / Working Directory")}
                </label>
                <input
                  required
                  autoFocus
                  value={wsPath}
                  onChange={(e) => setWsPath(e.target.value)}
                  placeholder="e.g. D:/workspace/lokiro"
                  className="w-full rounded-lg border border-zinc-200 bg-white px-3 py-2 font-mono text-zinc-900 outline-none transition focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100"
                />
                {normalizedWsPath && (
                  <div
                    className={`mt-1.5 rounded-lg border px-2.5 py-1.5 text-[11px] ${
                      existingSamePathWs
                        ? "border-indigo-200 bg-indigo-50/70 text-indigo-800 dark:border-indigo-500/35 dark:bg-indigo-950/30 dark:text-indigo-200"
                        : "border-zinc-200/80 bg-zinc-50 text-zinc-600 dark:border-zinc-800 dark:bg-zinc-950/60 dark:text-zinc-300"
                    }`}
                  >
                    {existingSamePathWs ? (
                      <>
                        <span className="font-semibold">
                          {t(
                            `已存在同路径工作区 "${existingSamePathWs.name}"，提交将直接复用并切换`,
                            `Existing workspace "${existingSamePathWs.name}" matches this path — submitting will reuse & switch to it`
                          )}
                        </span>
                        <div className="mt-0.5 font-mono text-[10px] opacity-80">
                          {normalizedWsPath}
                        </div>
                      </>
                    ) : (
                      <div className="font-mono text-[10px]">
                        {t("规范化路径: ", "Normalized: ")}
                        {normalizedWsPath}
                      </div>
                    )}
                  </div>
                )}
              </div>

              <div>
                <label className="mb-1 block font-medium text-zinc-700 dark:text-zinc-300">
                  {t("名称（可选，默认取目录名）", "Name (optional, defaults to folder name)")}
                </label>
                <input
                  value={wsName}
                  onChange={(e) => setWsName(e.target.value)}
                  placeholder={derivedWsName || "e.g. lokiro-backend"}
                  disabled={Boolean(existingSamePathWs)}
                  className="w-full rounded-lg border border-zinc-200 bg-white px-3 py-2 text-zinc-900 outline-none transition focus:border-indigo-500 disabled:opacity-55 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100"
                />
              </div>

              <button
                type="button"
                onClick={() => setShowAdvancedWs((v) => !v)}
                className="inline-flex items-center gap-1 text-[11px] font-medium text-zinc-500 transition hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
              >
                <ChevronDown
                  className={`h-3.5 w-3.5 transition-transform ${
                    showAdvancedWs ? "rotate-180" : ""
                  }`}
                />
                {t("更多选项", "More options")}
              </button>

              {showAdvancedWs && (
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
                      placeholder={t("可选描述", "Optional summary")}
                      className="w-full rounded-lg border border-zinc-200 bg-white px-3 py-2 text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
                    />
                  </div>
                </div>
              )}
            </div>

            <div className="mt-5 flex justify-end gap-2">
              <button
                type="button"
                onClick={() => setShowNewWs(false)}
                className="rounded-lg px-3 py-1.5 text-xs font-medium text-zinc-600 transition hover:bg-zinc-100 dark:text-zinc-400 dark:hover:bg-zinc-800"
              >
                {t("取消", "Cancel")}
              </button>
              <button
                type="submit"
                disabled={creating || !normalizedWsPath}
                className="rounded-lg bg-indigo-600 px-3.5 py-1.5 text-xs font-medium text-white transition hover:bg-indigo-500 disabled:opacity-50"
              >
                {creating
                  ? t("处理中...", "Working...")
                  : existingSamePathWs
                  ? t("切换到工作区", "Switch to Workspace")
                  : t("创建", "Create")}
              </button>
            </div>
          </form>
        </div>
      )}
    </>
  );
}
