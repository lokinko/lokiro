import { useState } from "react";
import {
  BookOpen,
  CheckSquare,
  FolderGit2,
  GitBranch,
  History,
  Layers,
  MessageSquare,
  Moon,
  Plug,
  Plus,
  RefreshCw,
  Sun,
  Wifi,
  WifiOff,
  Workflow,
  X,
} from "lucide-react";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { ConsoleTab, IsolationMode } from "../../types";
import { RunStatusPill } from "../shared/StatusBadges";

interface HeaderProps {
  store: LokiroStore;
}

export function Header({ store }: HeaderProps) {
  const [showNewWs, setShowNewWs] = useState(false);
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
    { id: "board", label: "Board & DAG", Icon: GitBranch },
    { id: "waves", label: "Waves", Icon: Workflow },
    {
      id: "context",
      label: "Master Context",
      Icon: BookOpen,
      badge: store.pendingProposalsCount > 0 ? store.pendingProposalsCount : undefined,
    },
    { id: "discussions", label: "Discussions", Icon: MessageSquare },
    {
      id: "approvals",
      label: "Approvals",
      Icon: CheckSquare,
      badge: store.pendingApprovalsCount > 0 ? store.pendingApprovalsCount : undefined,
    },
    { id: "connectors", label: "Agents & Connectors", Icon: Plug },
    { id: "replay", label: "Timeline Replay", Icon: History },
  ];

  const handleCreateWorkspace = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!wsName.trim() || !wsPath.trim()) return;
    setCreating(true);
    try {
      await store.createWorkspace({
        name: wsName.trim(),
        root_path: wsPath.trim(),
        description: wsDesc.trim() || undefined,
        default_isolation: wsIso,
      });
      setShowNewWs(false);
      setWsName("");
      setWsPath("");
      setWsDesc("");
    } finally {
      setCreating(false);
    }
  };

  return (
    <>
      <header className="flex flex-col border-b border-slate-200 bg-white/95 backdrop-blur dark:border-slate-800 dark:bg-slate-950/95">
        {/* Top bar */}
        <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-2.5">
          <div className="flex items-center gap-3">
            <div className="flex items-center gap-2">
              <div className="flex h-8 w-8 items-center justify-center rounded-lg bg-indigo-600 text-white shadow-sm shadow-indigo-600/30">
                <Layers className="h-4 w-4" />
              </div>
              <div>
                <div className="flex items-center gap-2">
                  <span className="text-sm font-bold tracking-tight text-slate-900 dark:text-white">
                    Lokiro
                  </span>
                  <span className="rounded bg-indigo-500/10 px-1.5 py-0.5 font-mono text-[10px] font-medium text-indigo-600 dark:text-indigo-300">
                    Control Plane
                  </span>
                </div>
              </div>
            </div>

            <div className="h-5 w-px bg-slate-200 dark:bg-slate-800" />

            {/* Workspace selector + creator */}
            <div className="flex items-center gap-1.5">
              <FolderGit2 className="h-4 w-4 text-slate-400" />
              <select
                aria-label="Active Workspace"
                value={store.activeWorkspaceId}
                onChange={(e) => void store.selectWorkspace(e.target.value)}
                className="rounded-md border border-slate-200 bg-slate-50 px-2.5 py-1 text-xs font-medium text-slate-800 outline-none transition hover:border-slate-300 focus:border-indigo-500 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-100"
              >
                {store.workspaces.map((ws) => (
                  <option key={ws.id} value={ws.id}>
                    {ws.name} ({ws.root_path})
                  </option>
                ))}
              </select>
              <button
                type="button"
                onClick={() => setShowNewWs(true)}
                title="Create Workspace"
                className="inline-flex items-center gap-1 rounded-md border border-slate-200 bg-white px-2 py-1 text-xs font-medium text-slate-700 transition hover:bg-slate-50 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-300 dark:hover:bg-slate-800"
              >
                <Plus className="h-3.5 w-3.5" />
                New
              </button>
            </div>

            {/* Active Run status pill */}
            {store.activeRun && (
              <div className="hidden items-center gap-2 sm:flex">
                <span className="text-[11px] text-slate-400">Run:</span>
                <button
                  type="button"
                  onClick={() => store.setActiveTab("waves")}
                  className="flex items-center gap-1.5 rounded-full transition hover:opacity-85"
                >
                  <RunStatusPill status={store.activeRun.status} />
                  <span className="font-mono text-[11px] text-slate-500 dark:text-slate-400">
                    Wave {store.activeRun.current_wave}
                  </span>
                </button>
              </div>
            )}
          </div>

          {/* Right status badges + Theme toggle */}
          <div className="flex items-center gap-2.5">
            {/* Pending approvals quick pill */}
            <button
              type="button"
              onClick={() => store.setActiveTab("approvals")}
              className={`inline-flex items-center gap-1.5 rounded-full border px-2.5 py-1 text-xs font-medium transition ${
                store.pendingApprovalsCount > 0
                  ? "border-violet-400/50 bg-violet-500/15 text-violet-700 hover:bg-violet-500/25 dark:text-violet-300"
                  : "border-slate-200 bg-slate-50 text-slate-600 hover:bg-slate-100 dark:border-slate-800 dark:bg-slate-900 dark:text-slate-400"
              }`}
            >
              <CheckSquare className="h-3.5 w-3.5" />
              Approvals
              <span
                className={`rounded-full px-1.5 py-0.2 font-mono text-[10px] font-semibold ${
                  store.pendingApprovalsCount > 0
                    ? "bg-violet-600 text-white"
                    : "bg-slate-200 text-slate-700 dark:bg-slate-800 dark:text-slate-300"
                }`}
              >
                {store.pendingApprovalsCount}
              </span>
            </button>

            {/* Live WebSocket Badge */}
            <div
              title={
                store.backendMode === "live"
                  ? `WebSocket ${store.wsState} (#${lastSeq})`
                  : "Offline / Demo Mode"
              }
              className={`inline-flex items-center gap-1.5 rounded-full border px-2.5 py-1 text-xs font-medium ${
                store.wsState === "connected"
                  ? "border-emerald-500/40 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300"
                  : store.wsState === "connecting" || store.wsState === "reconnecting"
                  ? "border-amber-500/40 bg-amber-500/10 text-amber-700 dark:text-amber-300"
                  : "border-slate-300 bg-slate-100 text-slate-600 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-400"
              }`}
            >
              {store.wsState === "connected" ? (
                <Wifi className="h-3.5 w-3.5" />
              ) : (
                <WifiOff className="h-3.5 w-3.5" />
              )}
              <span>
                {store.backendMode === "live"
                  ? store.wsState === "connected"
                    ? "WS Live"
                    : store.wsState
                  : "Demo Mode"}
              </span>
              <span className="font-mono text-[10px] opacity-80">#{lastSeq}</span>
            </div>

            {/* Theme toggle */}
            <button
              type="button"
              onClick={store.toggleTheme}
              title={store.theme === "dark" ? "Switch to Light Theme" : "Switch to Dark Theme"}
              className="inline-flex h-8 w-8 items-center justify-center rounded-lg border border-slate-200 bg-white text-slate-600 transition hover:bg-slate-50 dark:border-slate-800 dark:bg-slate-900 dark:text-slate-300 dark:hover:bg-slate-800"
            >
              {store.theme === "dark" ? (
                <Sun className="h-4 w-4 text-amber-400" />
              ) : (
                <Moon className="h-4 w-4 text-slate-700" />
              )}
            </button>
          </div>
        </div>

        {/* Navigation tabs */}
        <nav className="flex items-center gap-1 overflow-x-auto px-4 pb-0">
          {navItems.map(({ id, label, Icon, badge }) => {
            const active = store.activeTab === id;
            return (
              <button
                key={id}
                type="button"
                onClick={() => store.setActiveTab(id)}
                className={`relative inline-flex items-center gap-1.5 whitespace-nowrap border-b-2 px-3 py-2 text-xs font-medium transition ${
                  active
                    ? "border-indigo-500 text-indigo-600 dark:text-indigo-300"
                    : "border-transparent text-slate-600 hover:border-slate-300 hover:text-slate-900 dark:text-slate-400 dark:hover:border-slate-700 dark:hover:text-slate-200"
                }`}
              >
                <Icon className="h-3.5 w-3.5" />
                {label}
                {badge !== undefined && (
                  <span className="rounded-full bg-violet-600 px-1.5 py-0.2 font-mono text-[10px] font-semibold text-white">
                    {badge}
                  </span>
                )}
              </button>
            );
          })}
        </nav>

        {/* Graceful offline / demo banner */}
        {store.bannerError && (
          <div className="flex flex-wrap items-center justify-between gap-2 border-t border-amber-300/60 bg-amber-50 px-4 py-1.5 text-xs text-amber-900 dark:border-amber-500/30 dark:bg-amber-950/50 dark:text-amber-200">
            <div className="flex items-center gap-2">
              <span className="inline-block h-2 w-2 rounded-full bg-amber-500" />
              <span>{store.bannerError}</span>
            </div>
            <button
              type="button"
              onClick={() => void store.connectOrRetry()}
              className="inline-flex items-center gap-1 rounded border border-amber-400/50 bg-white/70 px-2 py-0.5 text-[11px] font-medium text-amber-900 transition hover:bg-white dark:bg-amber-900/40 dark:text-amber-100 dark:hover:bg-amber-900/70"
            >
              <RefreshCw className="h-3 w-3" />
              Retry Backend
            </button>
          </div>
        )}
      </header>

      {/* Create Workspace Modal */}
      {showNewWs && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-slate-950/60 p-4 backdrop-blur-xs">
          <form
            onSubmit={handleCreateWorkspace}
            className="w-full max-w-md rounded-xl border border-slate-200 bg-white p-5 shadow-2xl dark:border-slate-800 dark:bg-slate-900"
          >
            <div className="mb-4 flex items-center justify-between">
              <h2 className="text-sm font-semibold text-slate-900 dark:text-white">
                Register / Create Workspace
              </h2>
              <button
                type="button"
                onClick={() => setShowNewWs(false)}
                className="rounded p-1 text-slate-400 hover:bg-slate-100 dark:hover:bg-slate-800"
              >
                <X className="h-4 w-4" />
              </button>
            </div>
            <div className="space-y-3 text-xs">
              <div>
                <label className="mb-1 block font-medium text-slate-700 dark:text-slate-300">
                  Workspace Name
                </label>
                <input
                  required
                  value={wsName}
                  onChange={(e) => setWsName(e.target.value)}
                  placeholder="e.g. lokiro-backend"
                  className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-slate-900 outline-none focus:border-indigo-500 dark:border-slate-700 dark:bg-slate-950 dark:text-white"
                />
              </div>
              <div>
                <label className="mb-1 block font-medium text-slate-700 dark:text-slate-300">
                  Repository Root Path
                </label>
                <input
                  required
                  value={wsPath}
                  onChange={(e) => setWsPath(e.target.value)}
                  placeholder="e.g. D:/workspace/lokiro"
                  className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 font-mono text-slate-900 outline-none focus:border-indigo-500 dark:border-slate-700 dark:bg-slate-950 dark:text-white"
                />
              </div>
              <div>
                <label className="mb-1 block font-medium text-slate-700 dark:text-slate-300">
                  Default Isolation Mode
                </label>
                <select
                  value={wsIso}
                  onChange={(e) => setWsIso(e.target.value as IsolationMode)}
                  className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-slate-900 outline-none focus:border-indigo-500 dark:border-slate-700 dark:bg-slate-950 dark:text-white"
                >
                  <option value="git_worktree">GitWorktree (isolated branch/worktree)</option>
                  <option value="shared_lock">SharedLock (glob file leases)</option>
                  <option value="read_only">ReadOnly</option>
                </select>
              </div>
              <div>
                <label className="mb-1 block font-medium text-slate-700 dark:text-slate-300">
                  Description
                </label>
                <textarea
                  rows={2}
                  value={wsDesc}
                  onChange={(e) => setWsDesc(e.target.value)}
                  placeholder="Optional workspace summary"
                  className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-slate-900 outline-none focus:border-indigo-500 dark:border-slate-700 dark:bg-slate-950 dark:text-white"
                />
              </div>
            </div>
            <div className="mt-5 flex justify-end gap-2">
              <button
                type="button"
                onClick={() => setShowNewWs(false)}
                className="rounded-lg border border-slate-200 px-3 py-1.5 text-xs font-medium text-slate-600 hover:bg-slate-50 dark:border-slate-700 dark:text-slate-300 dark:hover:bg-slate-800"
              >
                Cancel
              </button>
              <button
                type="submit"
                disabled={creating}
                className="rounded-lg bg-indigo-600 px-3.5 py-1.5 text-xs font-semibold text-white hover:bg-indigo-500 disabled:opacity-50"
              >
                {creating ? "Creating..." : "Create Workspace"}
              </button>
            </div>
          </form>
        </div>
      )}
    </>
  );
}
