import { useEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  Check,
  CheckCircle2,
  ChevronDown,
  Folder,
  FolderKanban,
  FolderOpen,
  FolderPlus,
  Globe,
  Link2,
  Search,
  ShieldCheck,
  Sparkles,
  X,
  Zap,
} from "lucide-react";
import { useI18n } from "../../i18n";
import type { BackendMode } from "../../state/useLokiroStore";
import { formatWorkspacePathSummary, getWorkspaceAccent } from "../../state/workspaceSync";
import type {
  AntigravityProjectInfo,
  IsolationMode,
  RunMode,
  Workspace,
  WorkspaceAntigravityBinding,
  WorkspaceProjectBindingStatus,
} from "../../types";
import {
  resolveTodoWorkspaceBindingView,
  resolveTodoWorkspacePathPreview,
  todoToWorkspaceSelection,
  todoWorkspaceSelectionToRequest,
  type TodoWorkspaceBindingView,
  type TodoWorkspaceSelectionMode,
  type TodoWorkspaceSelectionValue,
} from "../../utils/todoWorkspace";
import {
  ANTIGRAVITY_STANDALONE_PROJECT_ID,
  isStandaloneAntigravityProjectId,
  normalizeWorkingPath,
} from "../../utils/workspacePath";
import { WorkspacePathPicker } from "../shared/WorkspacePathPicker";

export {
  todoToWorkspaceSelection,
  todoWorkspaceSelectionToRequest,
  type TodoWorkspaceSelectionMode,
  type TodoWorkspaceSelectionValue,
};

export interface TodoWorkspaceSelectorProps {
  value: TodoWorkspaceSelectionValue;
  onChange: (next: TodoWorkspaceSelectionValue) => void;
  workspaces: readonly Workspace[];
  activeWorkspaceId?: string | null;
  backendMode: BackendMode;
  antigravityProjects?: readonly AntigravityProjectInfo[];
  hostAntigravityProjectId?: string | null;
  hostWorkspaceRoot?: string | null;
  antigravityWorkspaceBindings?: Readonly<Record<string, WorkspaceAntigravityBinding>>;
  notify?: (kind: "info" | "error" | "success", text: string) => void;
  disabled?: boolean;
  compact?: boolean;
  showAdvancedPathOptions?: boolean;
}

function ProjectBindingStatusBadge({
  status,
  label,
  compact = false,
}: {
  status: WorkspaceProjectBindingStatus;
  label: string;
  compact?: boolean;
}) {
  const sizeCls = compact ? "px-1.5 py-0.5 text-[9px]" : "px-1.5 py-0.5 text-[10px]";

  if (status === "bound" || status === "host_matched") {
    return (
      <span
        className={`inline-flex max-w-full items-center gap-1 rounded-md bg-emerald-500/12 font-medium text-emerald-700 dark:bg-emerald-500/20 dark:text-emerald-300 ${sizeCls}`}
      >
        <CheckCircle2 className="h-2.5 w-2.5 shrink-0" />
        <span className="truncate">{label}</span>
      </span>
    );
  }

  if (status === "mismatch") {
    return (
      <span
        className={`inline-flex max-w-full items-center gap-1 rounded-md bg-amber-500/15 font-medium text-amber-700 dark:bg-amber-500/20 dark:text-amber-300 ${sizeCls}`}
      >
        <AlertTriangle className="h-2.5 w-2.5 shrink-0" />
        <span className="truncate">{label}</span>
      </span>
    );
  }

  return (
    <span
      className={`inline-flex max-w-full items-center gap-1 rounded-md bg-zinc-100 font-medium text-zinc-600 dark:bg-zinc-800 dark:text-zinc-400 ${sizeCls}`}
    >
      <Link2 className="h-2.5 w-2.5 shrink-0 opacity-70" />
      <span className="truncate">{label}</span>
    </span>
  );
}

export function TodoWorkspaceSelector({
  value,
  onChange,
  workspaces,
  activeWorkspaceId,
  backendMode,
  antigravityProjects,
  hostAntigravityProjectId,
  hostWorkspaceRoot,
  antigravityWorkspaceBindings,
  notify,
  disabled = false,
  compact = false,
  showAdvancedPathOptions = true,
}: TodoWorkspaceSelectorProps) {
  const { t, isolationLabel } = useI18n();
  const [dropdownOpen, setDropdownOpen] = useState(false);
  const [searchQuery, setSearchQuery] = useState("");
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const dropdownRef = useRef<HTMLDivElement | null>(null);
  const searchInputRef = useRef<HTMLInputElement | null>(null);

  const activeWorkspace = useMemo(
    () => (activeWorkspaceId ? workspaces.find((ws) => ws.id === activeWorkspaceId) ?? null : null),
    [activeWorkspaceId, workspaces]
  );

  const bindingContext = useMemo(
    () => ({
      workspaces,
      projects: antigravityProjects,
      hostProjectId: hostAntigravityProjectId,
      hostWorkspaceRoot,
      workspaceBindingsById: antigravityWorkspaceBindings,
      activeWorkspaceId,
    }),
    [
      workspaces,
      antigravityProjects,
      hostAntigravityProjectId,
      hostWorkspaceRoot,
      antigravityWorkspaceBindings,
      activeWorkspaceId,
    ]
  );

  const bindingViewByWsId = useMemo(() => {
    const map: Record<string, TodoWorkspaceBindingView> = {};
    for (const ws of workspaces) {
      map[ws.id] = resolveTodoWorkspaceBindingView(
        { workspace_id: ws.id, workspace: ws, workspace_binding: null },
        bindingContext
      );
    }
    return map;
  }, [workspaces, bindingContext]);

  const selectedWorkspace = useMemo(
    () => (value.workspaceId ? workspaces.find((ws) => ws.id === value.workspaceId) ?? null : null),
    [value.workspaceId, workspaces]
  );

  const selectedBindingView = useMemo<TodoWorkspaceBindingView | null>(() => {
    if (selectedWorkspace) {
      return bindingViewByWsId[selectedWorkspace.id] ?? null;
    }
    if (value.workspaceId?.trim()) {
      return resolveTodoWorkspaceBindingView(
        { workspace_id: value.workspaceId.trim(), workspace: null, workspace_binding: null },
        bindingContext
      );
    }
    return null;
  }, [selectedWorkspace, bindingViewByWsId, value.workspaceId, bindingContext]);

  const pathPreview = useMemo(() => {
    if (value.mode !== "path") return null;
    return resolveTodoWorkspacePathPreview(value.workingPath ?? "", workspaces, {
      workspaceName: value.workspaceName,
      antigravityProjectId: value.antigravityProjectId,
      projects: antigravityProjects,
      hostProjectId: hostAntigravityProjectId,
      hostWorkspaceRoot,
    });
  }, [
    value.mode,
    value.workingPath,
    value.workspaceName,
    value.antigravityProjectId,
    workspaces,
    antigravityProjects,
    hostAntigravityProjectId,
    hostWorkspaceRoot,
  ]);

  const showSearch = workspaces.length > 5;

  const filteredWorkspaces = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    if (!q) return workspaces;
    return workspaces.filter((ws) => {
      const view = bindingViewByWsId[ws.id];
      const normPath = normalizeWorkingPath(ws.root_path).toLowerCase();
      return (
        ws.name.toLowerCase().includes(q) ||
        ws.root_path.toLowerCase().includes(q) ||
        normPath.includes(q) ||
        (ws.antigravity_project_id ?? "").toLowerCase().includes(q) ||
        (view?.statusLabelZh.toLowerCase().includes(q) ?? false) ||
        (view?.statusLabelEn.toLowerCase().includes(q) ?? false)
      );
    });
  }, [workspaces, searchQuery, bindingViewByWsId]);

  // Close dropdown when disabled or switched away from workspace mode
  useEffect(() => {
    if (disabled || value.mode !== "workspace") {
      setDropdownOpen(false);
    }
  }, [disabled, value.mode]);

  // Click-outside & Escape close for custom workspace listbox
  useEffect(() => {
    if (!dropdownOpen) return;
    setSearchQuery("");
    const timer = showSearch ? window.setTimeout(() => searchInputRef.current?.focus(), 0) : null;
    const onPointerDown = (e: MouseEvent) => {
      if (dropdownRef.current && !dropdownRef.current.contains(e.target as Node)) {
        setDropdownOpen(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        setDropdownOpen(false);
      }
    };
    document.addEventListener("mousedown", onPointerDown);
    window.addEventListener("keydown", onKeyDown, true);
    return () => {
      if (timer !== null) window.clearTimeout(timer);
      document.removeEventListener("mousedown", onPointerDown);
      window.removeEventListener("keydown", onKeyDown, true);
    };
  }, [dropdownOpen, showSearch]);

  const showQuickBindActive = Boolean(
    activeWorkspace && (value.mode !== "workspace" || value.workspaceId !== activeWorkspace.id)
  );

  const handleQuickBindActive = () => {
    if (disabled || !activeWorkspace) return;
    setDropdownOpen(false);
    onChange({
      ...value,
      mode: "workspace",
      workspaceId: activeWorkspace.id,
    });
  };

  const handleSwitchMode = (nextMode: TodoWorkspaceSelectionMode) => {
    if (disabled || nextMode === value.mode) return;
    setDropdownOpen(false);
    if (nextMode === "workspace") {
      const hasValidCurrent = Boolean(
        value.workspaceId && workspaces.some((ws) => ws.id === value.workspaceId)
      );
      const fallbackId = hasValidCurrent
        ? value.workspaceId!
        : activeWorkspace?.id ?? workspaces[0]?.id ?? null;
      onChange({
        ...value,
        mode: "workspace",
        workspaceId: fallbackId,
      });
      return;
    }
    if (nextMode === "path") {
      onChange({
        ...value,
        mode: "path",
        workingPath: value.workingPath ?? "",
      });
      return;
    }
    onChange({
      ...value,
      mode: "unbound",
      workspaceId: null,
    });
  };

  const handleSelectWorkspace = (ws: Workspace) => {
    if (disabled) return;
    setDropdownOpen(false);
    onChange({
      ...value,
      mode: "workspace",
      workspaceId: ws.id,
    });
  };

  const activeWsAccent = activeWorkspace ? getWorkspaceAccent(activeWorkspace.id) : null;
  const selectedWsAccent = selectedWorkspace
    ? getWorkspaceAccent(selectedWorkspace.id)
    : selectedBindingView?.accent ?? null;
  const effectiveIsolation: IsolationMode = value.defaultIsolation ?? "git_worktree";
  const effectiveRunMode: RunMode = value.defaultRunMode ?? "default";
  const hasCustomizedAdvanced = Boolean(
    (value.defaultIsolation && value.defaultIsolation !== "git_worktree") ||
      (value.defaultRunMode && value.defaultRunMode !== "default") ||
      (value.antigravityProjectId ?? "").trim()
  );

  const modeTabs: ReadonlyArray<{
    id: TodoWorkspaceSelectionMode;
    label: string;
    Icon: typeof FolderKanban;
  }> = [
    { id: "workspace", label: t("已有工作区", "Workspace"), Icon: FolderKanban },
    { id: "path", label: t("本地目录路径", "Local Path"), Icon: FolderOpen },
    { id: "unbound", label: t("未绑定（全局事件）", "Unbound (Global)"), Icon: Globe },
  ];

  return (
    <div className={compact ? "space-y-2 text-xs" : "space-y-3 text-xs"}>
      {/* Header bar + Quick 1-click Bind Active Workspace */}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-1.5 font-medium text-zinc-700 dark:text-zinc-300">
          <FolderKanban className="h-3.5 w-3.5 text-indigo-500 dark:text-indigo-400" />
          <span className={compact ? "text-[11px]" : "text-xs"}>
            {t("所属工作区", "Workspace Binding")}
          </span>
        </div>

        {showQuickBindActive && activeWorkspace && activeWsAccent && (
          <button
            type="button"
            disabled={disabled}
            onClick={handleQuickBindActive}
            title={`${activeWorkspace.name} · ${normalizeWorkingPath(activeWorkspace.root_path) || activeWorkspace.root_path}`}
            className="inline-flex max-w-[240px] items-center gap-1.5 rounded-lg border border-indigo-200/90 bg-indigo-50/80 px-2 py-1 text-[11px] font-medium text-indigo-700 transition hover:border-indigo-300 hover:bg-indigo-100/80 disabled:opacity-50 dark:border-indigo-500/35 dark:bg-indigo-500/12 dark:text-indigo-300 dark:hover:border-indigo-500/55 dark:hover:bg-indigo-500/20"
          >
            <span className={`h-2 w-2 shrink-0 rounded-full ${activeWsAccent.dotClass}`} />
            <span className="truncate">
              {t(`绑定当前：${activeWorkspace.name}`, `Bind Active: ${activeWorkspace.name}`)}
            </span>
          </button>
        )}
      </div>

      {/* 3-mode segmented switcher */}
      <div
        role="tablist"
        aria-label={t("工作区绑定方式", "Workspace binding mode")}
        className="grid grid-cols-3 gap-1 rounded-xl border border-zinc-200/80 bg-zinc-100/80 p-1 dark:border-zinc-800 dark:bg-zinc-900/80"
      >
        {modeTabs.map(({ id, label, Icon }) => {
          const active = value.mode === id;
          return (
            <button
              key={id}
              type="button"
              role="tab"
              aria-selected={active}
              disabled={disabled}
              onClick={() => handleSwitchMode(id)}
              className={`inline-flex min-w-0 items-center justify-center gap-1.5 rounded-lg font-medium transition disabled:opacity-50 ${
                compact ? "px-2 py-1 text-[11px]" : "px-2.5 py-1.5 text-[11px]"
              } ${
                active
                  ? "bg-white text-zinc-900 shadow-2xs ring-1 ring-zinc-200/80 dark:bg-zinc-800 dark:text-zinc-100 dark:ring-zinc-700/70"
                  : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
              }`}
            >
              <Icon className={`h-3.5 w-3.5 shrink-0 ${active ? "text-indigo-500 dark:text-indigo-400" : "opacity-75"}`} />
              <span className="truncate">{label}</span>
            </button>
          );
        })}
      </div>

      {/* Mode 1: Existing Workspace selector */}
      {value.mode === "workspace" && (
        <div className="space-y-2">
          {workspaces.length === 0 ? (
            <div
              className={`rounded-xl border border-dashed border-zinc-200 bg-zinc-50/70 text-center dark:border-zinc-800 dark:bg-zinc-950/60 ${
                compact ? "p-3" : "p-4"
              }`}
            >
              <FolderKanban className="mx-auto h-5 w-5 text-zinc-400 dark:text-zinc-500" />
              <p className="mt-1.5 font-medium text-zinc-700 dark:text-zinc-300">
                {t("暂无可选工作区", "No workspaces available yet")}
              </p>
              <p className="mt-0.5 text-[11px] text-zinc-500 dark:text-zinc-400">
                {t(
                  "可直接选择或输入一个本地目录路径，提交时将自动创建工作区并绑定。",
                  "Pick or enter a local directory path to automatically create and bind a workspace."
                )}
              </p>
              <button
                type="button"
                disabled={disabled}
                onClick={() => handleSwitchMode("path")}
                className="mt-2.5 inline-flex items-center gap-1.5 rounded-lg border border-indigo-200 bg-indigo-50/80 px-3 py-1.5 text-[11px] font-medium text-indigo-700 transition hover:bg-indigo-100/80 disabled:opacity-50 dark:border-indigo-500/40 dark:bg-indigo-500/15 dark:text-indigo-300 dark:hover:bg-indigo-500/25"
              >
                <FolderPlus className="h-3.5 w-3.5" />
                {t("切换到本地目录路径", "Switch to Local Path")}
              </button>
            </div>
          ) : (
            <>
              <div
                ref={dropdownRef}
                data-model-selector-open={dropdownOpen ? "true" : "false"}
                className="relative"
              >
                <button
                  type="button"
                  disabled={disabled}
                  aria-haspopup="listbox"
                  aria-expanded={dropdownOpen}
                  aria-label={t("选择已有工作区", "Select existing workspace")}
                  onClick={() => setDropdownOpen((open) => !open)}
                  className={`flex w-full items-center justify-between gap-2 rounded-xl border text-left transition outline-none disabled:opacity-55 ${
                    compact ? "px-2.5 py-2" : "px-3 py-2.5"
                  } ${
                    dropdownOpen
                      ? "border-indigo-400 bg-white ring-2 ring-indigo-500/15 dark:border-indigo-500/70 dark:bg-zinc-950"
                      : "border-zinc-200 bg-white hover:border-zinc-300 dark:border-zinc-800 dark:bg-zinc-950 dark:hover:border-zinc-700"
                  }`}
                >
                  {selectedWorkspace || selectedBindingView ? (
                    <div className="min-w-0 flex-1 space-y-1">
                      <div className="flex flex-wrap items-center gap-1.5">
                        <span
                          className={`h-2 w-2 shrink-0 rounded-full ${
                            selectedWsAccent?.dotClass ?? "bg-indigo-500"
                          }`}
                        />
                        <span className="truncate font-semibold text-zinc-900 dark:text-zinc-100">
                          {selectedWorkspace?.name ?? selectedBindingView?.workspaceName}
                        </span>
                        {selectedWorkspace && selectedWorkspace.id === activeWorkspaceId && (
                          <span className="inline-flex shrink-0 items-center rounded-md bg-indigo-500/12 px-1.5 py-0.25 text-[9px] font-semibold text-indigo-700 dark:bg-indigo-500/20 dark:text-indigo-300">
                            {t("当前", "Active")}
                          </span>
                        )}
                        {selectedBindingView && (
                          <ProjectBindingStatusBadge
                            compact
                            status={selectedBindingView.projectBindingStatus}
                            label={t(
                              selectedBindingView.statusLabelZh,
                              selectedBindingView.statusLabelEn
                            )}
                          />
                        )}
                      </div>
                      {(selectedWorkspace?.root_path || selectedBindingView?.normalizedRootPath) && (
                        <div
                          title={
                            normalizeWorkingPath(
                              selectedWorkspace?.root_path ??
                                selectedBindingView?.normalizedRootPath ??
                                ""
                            ) ||
                            selectedWorkspace?.root_path ||
                            selectedBindingView?.normalizedRootPath ||
                            ""
                          }
                          className="flex items-center gap-1 pl-3.5 font-mono text-[10px] text-zinc-500 dark:text-zinc-400"
                        >
                          <Folder className="h-3 w-3 shrink-0 opacity-65" />
                          <span className="truncate">
                            {formatWorkspacePathSummary(
                              selectedWorkspace?.root_path ??
                                selectedBindingView?.normalizedRootPath
                            )}
                          </span>
                        </div>
                      )}
                    </div>
                  ) : (
                    <span className="text-zinc-400 dark:text-zinc-500">
                      {t("请选择一个工作区...", "Select a workspace...")}
                    </span>
                  )}
                  <ChevronDown
                    className={`h-4 w-4 shrink-0 text-zinc-400 transition-transform ${
                      dropdownOpen ? "rotate-180" : ""
                    }`}
                  />
                </button>

                {dropdownOpen && (
                  <div
                    role="listbox"
                    aria-label={t("可选工作区列表", "Available workspaces")}
                    className="absolute left-0 right-0 top-full z-40 mt-1.5 overflow-hidden rounded-xl border border-zinc-200/90 bg-white shadow-xl dark:border-zinc-800 dark:bg-zinc-900"
                  >
                    {showSearch && (
                      <div className="border-b border-zinc-200/70 p-2 dark:border-zinc-800">
                        <div className="relative">
                          <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-zinc-400" />
                          <input
                            ref={searchInputRef}
                            value={searchQuery}
                            onChange={(e) => setSearchQuery(e.target.value)}
                            placeholder={t("搜索工作区名称、路径或绑定项目...", "Search workspace name, path, or project...")}
                            className="w-full rounded-lg border border-zinc-200 bg-zinc-50/70 py-1.5 pl-8 pr-7 text-[11px] text-zinc-900 outline-none transition focus:border-indigo-500 focus:bg-white dark:border-zinc-700 dark:bg-zinc-950 dark:text-zinc-100"
                          />
                          {searchQuery && (
                            <button
                              type="button"
                              aria-label={t("清空搜索", "Clear search")}
                              onClick={() => setSearchQuery("")}
                              className="absolute right-2 top-1/2 -translate-y-1/2 rounded p-0.5 text-zinc-400 hover:text-zinc-700 dark:hover:text-zinc-200"
                            >
                              <X className="h-3 w-3" />
                            </button>
                          )}
                        </div>
                      </div>
                    )}

                    <div className="max-h-64 space-y-1 overflow-y-auto p-1.5">
                      {filteredWorkspaces.length === 0 ? (
                        <div className="px-3 py-5 text-center text-[11px] text-zinc-400 dark:text-zinc-500">
                          {t("没有匹配的工作区", "No matching workspaces")}
                        </div>
                      ) : (
                        filteredWorkspaces.map((ws) => {
                          const isSelected = ws.id === value.workspaceId;
                          const isActive = ws.id === activeWorkspaceId;
                          const accent = getWorkspaceAccent(ws.id);
                          const view = bindingViewByWsId[ws.id];
                          const normalizedPath = normalizeWorkingPath(ws.root_path) || ws.root_path;
                          const pathSummary = formatWorkspacePathSummary(ws.root_path);

                          return (
                            <button
                              key={ws.id}
                              type="button"
                              role="option"
                              aria-selected={isSelected}
                              onClick={() => handleSelectWorkspace(ws)}
                              className={`flex w-full flex-col gap-1 rounded-lg border px-2.5 py-2 text-left transition ${
                                isSelected
                                  ? accent.activeCardClass
                                  : "border-transparent hover:bg-zinc-100/80 dark:hover:bg-zinc-800/75"
                              }`}
                            >
                              <div className="flex items-center justify-between gap-2">
                                <div className="flex min-w-0 items-center gap-1.5">
                                  <span className={`h-2 w-2 shrink-0 rounded-full ${accent.dotClass}`} />
                                  <span
                                    className={`truncate text-xs ${
                                      isSelected
                                        ? "font-semibold text-zinc-900 dark:text-zinc-50"
                                        : "font-medium text-zinc-800 dark:text-zinc-200"
                                    }`}
                                  >
                                    {ws.name}
                                  </span>
                                  {isActive && (
                                    <span className="inline-flex shrink-0 items-center rounded-md bg-indigo-500/12 px-1.5 py-0.25 text-[9px] font-semibold text-indigo-700 dark:bg-indigo-500/20 dark:text-indigo-300">
                                      {t("当前", "Active")}
                                    </span>
                                  )}
                                </div>
                                {isSelected && (
                                  <Check className={`h-3.5 w-3.5 shrink-0 ${accent.textClass}`} />
                                )}
                              </div>

                              <div className="flex flex-wrap items-center justify-between gap-x-2 gap-y-1 pl-3.5">
                                <span
                                  title={normalizedPath}
                                  className="inline-flex min-w-0 max-w-full items-center gap-1 font-mono text-[10px] text-zinc-500 dark:text-zinc-400"
                                >
                                  <Folder className="h-2.5 w-2.5 shrink-0 opacity-65" />
                                  <span className="truncate">{pathSummary}</span>
                                </span>

                                {view && (
                                  <ProjectBindingStatusBadge
                                    compact
                                    status={view.projectBindingStatus}
                                    label={t(view.statusLabelZh, view.statusLabelEn)}
                                  />
                                )}
                              </div>
                            </button>
                          );
                        })
                      )}
                    </div>
                  </div>
                )}
              </div>

              {selectedBindingView?.hasWarning && (
                <div className="flex items-start gap-2 rounded-xl border border-amber-200/90 bg-amber-50/80 px-3 py-2 text-[11px] text-amber-800 dark:border-amber-500/35 dark:bg-amber-950/30 dark:text-amber-200">
                  <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-amber-600 dark:text-amber-400" />
                  <span className="leading-relaxed">
                    {t(selectedBindingView.warningZh ?? "", selectedBindingView.warningEn ?? "")}
                  </span>
                </div>
              )}
            </>
          )}
        </div>
      )}

      {/* Mode 2: Local Directory Path (resolve existing or auto-create) */}
      {value.mode === "path" && (
        <div className={compact ? "space-y-2" : "space-y-2.5"}>
          <WorkspacePathPicker
            value={value.workingPath ?? ""}
            onChange={(nextPath) =>
              onChange({
                ...value,
                mode: "path",
                workingPath: nextPath,
              })
            }
            backendMode={backendMode}
            initialBrowsePath={activeWorkspace?.root_path}
            placeholder={t(
              "输入或选择本地目录路径，例如 D:/workspace/project",
              "Enter or pick a local directory path, e.g. D:/workspace/project"
            )}
            dialogTitle={t("选择 Todo 绑定的工作目录", "Select Working Directory for Todo")}
            notify={notify}
            disabled={disabled}
          />

          {/* Existing workspace match callout */}
          {pathPreview?.existingWorkspace && (
            <div className="rounded-xl border border-indigo-200/90 bg-indigo-50/75 px-3 py-2 text-[11px] text-indigo-900 dark:border-indigo-500/35 dark:bg-indigo-950/35 dark:text-indigo-200">
              <div className="flex items-start gap-2">
                <span
                  className={`mt-1 h-2 w-2 shrink-0 rounded-full ${
                    getWorkspaceAccent(pathPreview.existingWorkspace.id).dotClass
                  }`}
                />
                <div className="min-w-0 flex-1 space-y-0.5">
                  <p className="font-semibold">
                    {t(
                      `已匹配已有工作区「${pathPreview.existingWorkspace.name}」，提交将直接复用并绑定。`,
                      `Existing workspace "${pathPreview.existingWorkspace.name}" matches this path — submitting will reuse & bind it.`
                    )}
                  </p>
                  <p className="truncate font-mono text-[10px] opacity-80" title={pathPreview.normalizedPath}>
                    {pathPreview.normalizedPath}
                  </p>
                </div>
              </div>
            </div>
          )}

          {/* New workspace preview + optional name & collapsible advanced options */}
          {pathPreview?.normalizedPath && !pathPreview.existingWorkspace && (
            <div
              className={`space-y-2.5 rounded-xl border border-zinc-200/80 bg-zinc-50/75 dark:border-zinc-800 dark:bg-zinc-950/60 ${
                compact ? "p-2.5" : "p-3"
              }`}
            >
              <div className="flex flex-wrap items-center justify-between gap-1.5">
                <span className="inline-flex items-center gap-1 rounded-md bg-emerald-500/12 px-1.5 py-0.5 text-[10px] font-semibold text-emerald-700 dark:bg-emerald-500/20 dark:text-emerald-300">
                  <FolderPlus className="h-3 w-3" />
                  {t("将自动创建新工作区", "Will create new workspace")}
                </span>
                <span
                  title={pathPreview.normalizedPath}
                  className="max-w-full truncate rounded-md border border-zinc-200/80 bg-white px-2 py-0.5 font-mono text-[10px] text-zinc-600 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-300"
                >
                  {pathPreview.normalizedPath}
                </span>
              </div>

              <div>
                <label className="mb-1 block text-[11px] font-medium text-zinc-700 dark:text-zinc-300">
                  {t("工作区名称（可选，默认取目录名）", "Workspace Name (optional, defaults to folder name)")}
                </label>
                <input
                  type="text"
                  disabled={disabled}
                  value={value.workspaceName ?? ""}
                  onChange={(e) =>
                    onChange({
                      ...value,
                      workspaceName: e.target.value,
                    })
                  }
                  placeholder={pathPreview.derivedName || "workspace"}
                  className="w-full rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 text-xs text-zinc-900 outline-none transition focus:border-indigo-500 disabled:opacity-55 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
                />
              </div>

              {showAdvancedPathOptions && (
                <div className="space-y-2 border-t border-zinc-200/70 pt-2 dark:border-zinc-800/80">
                  <button
                    type="button"
                    disabled={disabled}
                    onClick={() => setAdvancedOpen((open) => !open)}
                    className="inline-flex items-center gap-1.5 text-[11px] font-medium text-zinc-500 transition hover:text-zinc-800 disabled:opacity-50 dark:text-zinc-400 dark:hover:text-zinc-200"
                  >
                    <ChevronDown
                      className={`h-3.5 w-3.5 transition-transform ${advancedOpen ? "rotate-180" : ""}`}
                    />
                    <span>
                      {t(
                        "高级选项（隔离模式、运行模式、对话项目 ID）",
                        "Advanced options (isolation, run mode, project ID)"
                      )}
                    </span>
                    {hasCustomizedAdvanced && (
                      <span className="h-1.5 w-1.5 rounded-full bg-indigo-500" />
                    )}
                  </button>

                  {advancedOpen && (
                    <div className="space-y-2.5 pt-1">
                      <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                        <div>
                          <label className="mb-1 block text-[11px] font-medium text-zinc-700 dark:text-zinc-300">
                            {t("默认隔离模式", "Default Isolation")}
                          </label>
                          <select
                            disabled={disabled}
                            value={effectiveIsolation}
                            onChange={(e) =>
                              onChange({
                                ...value,
                                defaultIsolation: e.target.value as IsolationMode,
                              })
                            }
                            className="w-full rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 text-xs text-zinc-900 outline-none transition focus:border-indigo-500 disabled:opacity-55 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
                          >
                            <option value="git_worktree">
                              {t("Git 工作树（分支隔离）", "Git Worktree (isolated branches)")}
                            </option>
                            <option value="shared_lock">
                              {t("共享文件锁（Glob 租约）", "Shared Lock (file globs)")}
                            </option>
                            <option value="read_only">
                              {isolationLabel("read_only")}
                            </option>
                          </select>
                        </div>

                        <div>
                          <label className="mb-1 block text-[11px] font-medium text-zinc-700 dark:text-zinc-300">
                            {t("默认运行模式", "Default Run Mode")}
                          </label>
                          <div className="grid grid-cols-2 gap-1.5">
                            <button
                              type="button"
                              disabled={disabled}
                              onClick={() =>
                                onChange({
                                  ...value,
                                  defaultRunMode: "default",
                                })
                              }
                              className={`inline-flex items-center justify-center gap-1 rounded-lg border px-2 py-1.5 text-[11px] font-medium transition disabled:opacity-50 ${
                                effectiveRunMode === "default"
                                  ? "border-indigo-500 bg-indigo-500/10 text-indigo-700 dark:border-indigo-400 dark:bg-indigo-500/15 dark:text-indigo-300"
                                  : "border-zinc-200 bg-white text-zinc-600 hover:border-zinc-300 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-400"
                              }`}
                            >
                              <ShieldCheck className="h-3 w-3 shrink-0" />
                              <span>{t("默认", "Default")}</span>
                            </button>
                            <button
                              type="button"
                              disabled={disabled}
                              onClick={() =>
                                onChange({
                                  ...value,
                                  defaultRunMode: "turbo",
                                })
                              }
                              className={`inline-flex items-center justify-center gap-1 rounded-lg border px-2 py-1.5 text-[11px] font-medium transition disabled:opacity-50 ${
                                effectiveRunMode === "turbo"
                                  ? "border-amber-500 bg-amber-500/12 text-amber-800 dark:border-amber-400 dark:bg-amber-500/15 dark:text-amber-300"
                                  : "border-zinc-200 bg-white text-zinc-600 hover:border-zinc-300 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-400"
                              }`}
                            >
                              <Zap className="h-3 w-3 shrink-0" />
                              <span>Turbo</span>
                            </button>
                          </div>
                        </div>
                      </div>

                      <div className="space-y-1.5">
                        <div className="flex flex-wrap items-center justify-between gap-1.5">
                          <label className="text-[11px] font-medium text-zinc-700 dark:text-zinc-300">
                            {t(
                              "对话项目 ID（Antigravity / Codex，可选）",
                              "Conversation Project ID (Antigravity / Codex, optional)"
                            )}
                          </label>
                          <div className="flex flex-wrap items-center gap-1">
                            {pathPreview.binding?.matchedProject &&
                              (value.antigravityProjectId ?? "").trim() !==
                                pathPreview.binding.matchedProject.id && (
                                <button
                                  type="button"
                                  disabled={disabled}
                                  onClick={() =>
                                    onChange({
                                      ...value,
                                      antigravityProjectId:
                                        pathPreview.binding?.matchedProject?.id ?? null,
                                    })
                                  }
                                  className="inline-flex items-center gap-1 rounded-md bg-emerald-500/12 px-2 py-0.5 text-[10px] font-medium text-emerald-700 transition hover:bg-emerald-500/20 disabled:opacity-50 dark:bg-emerald-500/20 dark:text-emerald-300"
                                >
                                  <Sparkles className="h-2.5 w-2.5" />
                                  {t(
                                    `使用匹配项: ${pathPreview.binding.matchedProject.name}`,
                                    `Use match: ${pathPreview.binding.matchedProject.name}`
                                  )}
                                </button>
                              )}
                            {!isStandaloneAntigravityProjectId(value.antigravityProjectId) && (
                              <button
                                type="button"
                                disabled={disabled}
                                onClick={() =>
                                  onChange({
                                    ...value,
                                    antigravityProjectId: ANTIGRAVITY_STANDALONE_PROJECT_ID,
                                  })
                                }
                                className="inline-flex items-center gap-1 rounded-md border border-zinc-200 bg-white px-2 py-0.5 text-[10px] font-medium text-zinc-700 transition hover:bg-zinc-100 disabled:opacity-50 dark:border-zinc-700 dark:bg-zinc-900 dark:text-zinc-200 dark:hover:bg-zinc-800"
                              >
                                {t("独立工作区 (outside-of-project)", "Standalone (outside-of-project)")}
                              </button>
                            )}
                            {(value.antigravityProjectId ?? "").trim() && (
                              <button
                                type="button"
                                disabled={disabled}
                                onClick={() =>
                                  onChange({
                                    ...value,
                                    antigravityProjectId: null,
                                  })
                                }
                                className="inline-flex items-center gap-0.5 rounded-md px-1.5 py-0.5 text-[10px] font-medium text-zinc-500 transition hover:bg-zinc-200/70 hover:text-zinc-800 disabled:opacity-50 dark:text-zinc-400 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
                              >
                                <X className="h-2.5 w-2.5" />
                                {t("清除", "Clear")}
                              </button>
                            )}
                          </div>
                        </div>
                        <input
                          type="text"
                          disabled={disabled}
                          value={value.antigravityProjectId ?? ""}
                          onChange={(e) =>
                            onChange({
                              ...value,
                              antigravityProjectId: e.target.value,
                            })
                          }
                          placeholder={t(
                            "留空自动匹配，或输入 Antigravity ID / codex:... / outside-of-project",
                            "Leave blank to auto-match, or enter Antigravity ID / codex:... / outside-of-project"
                          )}
                          className="w-full rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 font-mono text-[11px] text-zinc-900 outline-none transition focus:border-indigo-500 disabled:opacity-55 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
                        />
                      </div>
                    </div>
                  )}
                </div>
              )}
            </div>
          )}

          {/* Mismatch warning for path mode */}
          {pathPreview?.binding?.status === "mismatch" && (
            <div className="flex items-start gap-2 rounded-xl border border-amber-200/90 bg-amber-50/80 px-3 py-2 text-[11px] text-amber-800 dark:border-amber-500/35 dark:bg-amber-950/30 dark:text-amber-200">
              <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-amber-600 dark:text-amber-400" />
              <span className="leading-relaxed">
                {t(pathPreview.binding.warningZh ?? "", pathPreview.binding.warningEn ?? "")}
              </span>
            </div>
          )}
        </div>
      )}

      {/* Mode 3: Unbound (Global Event) */}
      {value.mode === "unbound" && (
        <div
          className={`flex items-start gap-2.5 rounded-xl border border-zinc-200/80 bg-zinc-50/75 text-zinc-600 dark:border-zinc-800 dark:bg-zinc-950/60 dark:text-zinc-300 ${
            compact ? "p-2.5" : "p-3"
          }`}
        >
          <span className="mt-0.5 flex h-6 w-6 shrink-0 items-center justify-center rounded-lg bg-zinc-200/75 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300">
            <Globe className="h-3.5 w-3.5" />
          </span>
          <div className="min-w-0 space-y-0.5">
            <p className="font-semibold text-zinc-800 dark:text-zinc-100">
              {t("作为全局事件运行（不绑定代码目录）", "Runs as a Global Event (Unbound)")}
            </p>
            <p className="text-[11px] leading-relaxed text-zinc-500 dark:text-zinc-400">
              {t(
                "未绑定工作区的 Todo 不会关联到特定仓库目录，适合全局提醒、跨项目调研或暂未确定目录的事项；后续可随时重新绑定到工作区。",
                "Unbound todos execute as global events without attaching to a repository directory — ideal for cross-project items or reminders, and can be bound to a workspace later."
              )}
            </p>
          </div>
        </div>
      )}
    </div>
  );
}
