import { useEffect, useMemo, useState } from "react";
import {
  AlertTriangle, ChevronDown, FolderKanban, GitFork, Link2, ListOrdered, Loader2, RefreshCw, Search, Settings2, ShieldCheck, Sparkles, X, Zap,
} from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { AntigravityProjectInfo, ExecutionMode, IsolationMode, RunMode, Workspace } from "../../types";
import { normalizeExecutionMode, normalizeRunMode } from "../../utils/runMode";
import {
  ANTIGRAVITY_STANDALONE_PROJECT_ID,
  antigravityProjectPathMatches,
  deriveWorkspaceAntigravityBinding,
  deriveWorkspaceNameFromPath,
  findWorkspaceByWorkingPath,
  getDiscoveredProjectProvider,
  isStandaloneAntigravityProjectId,
  normalizeWorkingPath,
} from "../../utils/workspacePath";
import { ModalShell } from "./ModalShell";
import { WorkspacePathPicker } from "./WorkspacePathPicker";

type ProviderFilter = "all" | "antigravity" | "codex";

function ProjectProviderTag({ project }: { project: AntigravityProjectInfo }) {
  const provider = getDiscoveredProjectProvider(project);
  if (provider === "codex") {
    return (
      <span className="inline-flex shrink-0 items-center gap-1 rounded bg-emerald-500/12 px-1.5 py-0.25 text-[9px] font-semibold text-emerald-700 dark:bg-emerald-500/20 dark:text-emerald-300">
        Codex{project.remote_host ? ` · ${project.remote_host}` : ""}
      </span>
    );
  }
  return (
    <span className="inline-flex shrink-0 items-center rounded bg-indigo-500/12 px-1.5 py-0.25 text-[9px] font-semibold text-indigo-700 dark:bg-indigo-500/20 dark:text-indigo-300">
      Antigravity
    </span>
  );
}

interface DiscoveredProjectsPickerProps {
  projects: readonly AntigravityProjectInfo[];
  selectedProjectId: string;
  targetPath: string;
  loading?: boolean;
  onSelectProject: (project: AntigravityProjectInfo) => void;
  onRefresh?: () => void;
  compactListClassName?: string;
}

function DiscoveredProjectsPicker({
  projects,
  selectedProjectId,
  targetPath,
  loading,
  onSelectProject,
  onRefresh,
  compactListClassName = "max-h-36",
}: DiscoveredProjectsPickerProps) {
  const { t } = useI18n();
  const [providerFilter, setProviderFilter] = useState<ProviderFilter>("all");
  const [query, setQuery] = useState("");

  const counts = useMemo(() => {
    let ag = 0;
    let codex = 0;
    for (const p of projects) {
      if (getDiscoveredProjectProvider(p) === "codex") codex += 1;
      else ag += 1;
    }
    return { all: projects.length, antigravity: ag, codex };
  }, [projects]);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    return projects.filter((proj) => {
      const prov = getDiscoveredProjectProvider(proj);
      if (providerFilter !== "all" && prov !== providerFilter) return false;
      if (!q) return true;
      return (
        proj.name.toLowerCase().includes(q) ||
        proj.id.toLowerCase().includes(q) ||
        (proj.remote_host ?? "").toLowerCase().includes(q) ||
        proj.workspace_paths.some((p) => p.toLowerCase().includes(q))
      );
    });
  }, [projects, providerFilter, query]);

  if (projects.length === 0) {
    return (
      <div className="flex items-center justify-between gap-2 rounded-lg border border-dashed border-zinc-200 px-2.5 py-2 text-[11px] text-zinc-500 dark:border-zinc-800 dark:text-zinc-400">
        <span>{t("暂未发现本地 Antigravity 或 Codex 项目", "No local Antigravity or Codex projects discovered yet")}</span>
        {onRefresh && (
          <button
            type="button"
            disabled={loading}
            onClick={onRefresh}
            className="inline-flex shrink-0 items-center gap-1 rounded border border-zinc-200 bg-white px-2 py-0.5 text-[10px] font-medium text-zinc-700 hover:bg-zinc-50 disabled:opacity-50 dark:border-zinc-700 dark:bg-zinc-900 dark:text-zinc-200"
          >
            <RefreshCw className={`h-2.5 w-2.5 ${loading ? "animate-spin" : ""}`} />
            {t("重新扫描", "Rescan")}
          </button>
        )}
      </div>
    );
  }

  return (
    <div className="space-y-1.5">
      <div className="flex flex-wrap items-center justify-between gap-1.5">
        <div className="inline-flex rounded-lg bg-zinc-200/70 p-0.5 text-[10px] dark:bg-zinc-900">
          {(
            [
              { id: "all", label: `${t("全部", "All")} (${counts.all})` },
              { id: "antigravity", label: `Antigravity (${counts.antigravity})` },
              { id: "codex", label: `Codex (${counts.codex})` },
            ] as const
          ).map((tab) => (
            <button
              key={tab.id}
              type="button"
              onClick={() => setProviderFilter(tab.id)}
              className={`rounded-md px-2 py-0.5 font-medium transition ${
                providerFilter === tab.id
                  ? "bg-white text-zinc-900 shadow-2xs dark:bg-zinc-800 dark:text-zinc-100"
                  : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
              }`}
            >
              {tab.label}
            </button>
          ))}
        </div>

        {projects.length > 4 && (
          <div className="relative min-w-[140px] flex-1">
            <Search className="pointer-events-none absolute left-2 top-1/2 h-2.5 w-2.5 -translate-y-1/2 text-zinc-400" />
            <input
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder={t("筛选项目名或路径...", "Filter name or path...")}
              className="w-full rounded-md border border-zinc-200 bg-white py-1 pl-6 pr-5 text-[11px] text-zinc-800 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
            />
            {query && (
              <button
                type="button"
                aria-label={t("清空筛选", "Clear filter")}
                onClick={() => setQuery("")}
                className="absolute right-1.5 top-1/2 -translate-y-1/2 text-zinc-400 hover:text-zinc-700 dark:hover:text-zinc-200"
              >
                <X className="h-2.5 w-2.5" />
              </button>
            )}
          </div>
        )}
      </div>

      <div className={`${compactListClassName} space-y-1 overflow-y-auto pr-0.5`}>
        {filtered.map((proj) => {
          const isSelected = selectedProjectId.trim() === proj.id;
          const isPathMatch = Boolean(
            targetPath.trim() &&
              !proj.remote_host &&
              proj.workspace_paths.some((p) => antigravityProjectPathMatches(targetPath, p))
          );

          return (
            <button
              key={proj.id}
              type="button"
              onClick={() => onSelectProject(proj)}
              className={`flex w-full items-center justify-between gap-2 rounded-lg border px-2.5 py-1.5 text-left transition ${
                isSelected
                  ? "border-indigo-400 bg-indigo-500/10 text-indigo-800 dark:border-indigo-500/60 dark:text-indigo-200"
                  : "border-zinc-200 bg-white text-zinc-700 hover:border-zinc-300 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-300 dark:hover:border-zinc-700"
              }`}
            >
              <div className="min-w-0 flex-1">
                <div className="flex flex-wrap items-center gap-1.5">
                  <span className="truncate font-medium text-zinc-900 dark:text-zinc-100">{proj.name}</span>
                  <ProjectProviderTag project={proj} />
                  {isPathMatch && (
                    <span className="rounded bg-emerald-500/15 px-1 py-0.25 text-[9px] font-semibold text-emerald-700 dark:text-emerald-300">
                      {t("路径精确匹配", "Exact Path Match")}
                    </span>
                  )}
                </div>
                <div className="mt-0.5 truncate font-mono text-[10px] text-zinc-400">
                  {proj.workspace_paths[0] ?? proj.id}
                </div>
              </div>
              <span className="shrink-0 font-mono text-[10px] text-zinc-400">
                {proj.id.length > 16 ? `${proj.id.slice(0, 14)}…` : proj.id}
              </span>
            </button>
          );
        })}
        {filtered.length === 0 && (
          <div className="rounded-lg border border-dashed border-zinc-200 px-3 py-3 text-center text-[11px] text-zinc-400 dark:border-zinc-800">
            {t("没有匹配的 Antigravity 或 Codex 项目", "No matching Antigravity or Codex projects")}
          </div>
        )}
      </div>
    </div>
  );
}

interface WorkspaceCreateModalProps {
  open: boolean;
  onClose: () => void;
  store: LokiroStore;
}

export function WorkspaceCreateModal({ open, onClose, store }: WorkspaceCreateModalProps) {
  const { t } = useI18n();
  const [wsPath, setWsPath] = useState("");
  const [wsName, setWsName] = useState("");
  const [wsNameManuallyEdited, setWsNameManuallyEdited] = useState(false);
  const [wsDesc, setWsDesc] = useState("");
  const [wsIso, setWsIso] = useState<IsolationMode>("git_worktree");
  const [wsRunMode, setWsRunMode] = useState<RunMode>("default");
  const [wsExecutionMode, setWsExecutionMode] = useState<ExecutionMode>("sequential_single_window");
  const [wsProjectId, setWsProjectId] = useState("");
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [creating, setCreating] = useState(false);

  useEffect(() => {
    if (!open) return;
    void store.refreshAntigravityProjects({ silent: true });
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, onClose]);

  const normalizedWsPath = useMemo(() => normalizeWorkingPath(wsPath), [wsPath]);
  const existingSamePathWs = useMemo(() => findWorkspaceByWorkingPath(store.workspaces, wsPath), [store.workspaces, wsPath]);
  const derivedWsName = useMemo(() => deriveWorkspaceNameFromPath(normalizedWsPath), [normalizedWsPath]);

  const createDraftBinding = useMemo(() => {
    if (!normalizedWsPath) return null;
    return deriveWorkspaceAntigravityBinding(
      {
        name: wsName.trim() || derivedWsName || "workspace",
        root_path: normalizedWsPath,
        antigravity_project_id: wsProjectId.trim() || existingSamePathWs?.antigravity_project_id || null,
      },
      store.antigravityProjects,
      store.hostAntigravityProjectId,
      store.hostWorkspaceRoot
    );
  }, [normalizedWsPath, wsName, derivedWsName, wsProjectId, existingSamePathWs, store.antigravityProjects, store.hostAntigravityProjectId, store.hostWorkspaceRoot]);

  if (!open) return null;

  const handlePathChange = (nextPath: string) => {
    setWsPath(nextPath);
    if (!wsNameManuallyEdited) {
      const norm = normalizeWorkingPath(nextPath);
      setWsName(norm ? deriveWorkspaceNameFromPath(norm) : "");
    }
  };

  const handlePickDiscoveredProject = (proj: AntigravityProjectInfo) => {
    setWsProjectId(proj.id);
    if (!proj.remote_host && proj.workspace_paths[0]) {
      const candidatePath = normalizeWorkingPath(proj.workspace_paths[0]);
      if (candidatePath) {
        setWsPath(candidatePath);
        if (!wsNameManuallyEdited) {
          setWsName(proj.name || deriveWorkspaceNameFromPath(candidatePath));
        }
      }
    } else if (!wsNameManuallyEdited && !wsName.trim() && proj.name) {
      setWsName(proj.name);
    }
  };

  const handleCreateWorkspace = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!normalizedWsPath || creating) return;
    setCreating(true);
    try {
      await store.resolveOrCreateWorkspaceByPath({
        root_path: normalizedWsPath,
        name: wsName.trim() || undefined,
        description: wsDesc.trim() || undefined,
        default_isolation: wsIso,
        default_run_mode: wsRunMode,
        default_execution_mode: wsExecutionMode,
        antigravity_project_id: wsProjectId.trim() || null,
      });
      setWsName("");
      setWsNameManuallyEdited(false);
      setWsPath("");
      setWsDesc("");
      setWsIso("git_worktree");
      setWsRunMode("default");
      setWsExecutionMode("sequential_single_window");
      setWsProjectId("");
      setShowAdvanced(false);
      onClose();
    } catch (err) {
      store.notify("error", err instanceof Error ? err.message : t("创建工作区失败", "Failed to create workspace"));
    } finally {
      setCreating(false);
    }
  };

  return (
    <ModalShell
      onClose={onClose}
      maxWidthClass="max-w-lg"
      icon={<FolderKanban className="h-4 w-4" />}
      title={t("新建工作区", "New Workspace")}
      onSubmit={handleCreateWorkspace}
      footer={
        <>
          <button type="button" onClick={onClose} className="rounded-lg px-3 py-1.5 text-xs font-medium text-zinc-600 transition hover:bg-zinc-100 dark:text-zinc-400 dark:hover:bg-zinc-800">
            {t("取消", "Cancel")}
          </button>
          <button type="submit" disabled={creating || !normalizedWsPath} className="rounded-lg bg-indigo-600 px-3.5 py-1.5 text-xs font-medium text-white transition hover:bg-indigo-500 disabled:opacity-50">
            {creating ? t("处理中...", "Working...") : existingSamePathWs ? t("切换到工作区", "Switch to Workspace") : t("创建", "Create")}
          </button>
        </>
      }
    >
      <div className="space-y-3.5 text-xs">
        <div>
          <label className="mb-1 block font-medium text-zinc-700 dark:text-zinc-300">{t("仓库根目录 / 工作路径", "Repository Path / Working Directory")}</label>
          <WorkspacePathPicker
            required
            autoFocus
            value={wsPath}
            onChange={handlePathChange}
            backendMode={store.backendMode}
            placeholder="e.g. D:/Users/Desktop/home/code/coding_space/beluga-claw"
            dialogTitle={t("选择工作区根目录", "Select Workspace Directory")}
            notify={store.notify}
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
                  <span className="font-semibold">{t(`已存在同路径工作区 "${existingSamePathWs.name}"，提交将直接复用并切换`, `Existing workspace "${existingSamePathWs.name}" matches this path — submitting will reuse & switch to it`)}</span>
                  <div className="mt-0.5 font-mono text-[10px] opacity-80">{normalizedWsPath}</div>
                </>
              ) : (
                <div className="font-mono text-[10px]">{t("规范化路径: ", "Normalized: ")} {normalizedWsPath}</div>
              )}
            </div>
          )}
        </div>

        <div>
          <label className="mb-1 block font-medium text-zinc-700 dark:text-zinc-300">{t("名称（可选，默认取目录名）", "Name (optional, defaults to folder name)")}</label>
          <input
            value={wsName}
            onChange={(e) => {
              setWsName(e.target.value);
              setWsNameManuallyEdited(e.target.value.trim().length > 0);
            }}
            placeholder={derivedWsName || "e.g. beluga-claw"}
            disabled={Boolean(existingSamePathWs)}
            className="w-full rounded-lg border border-zinc-200 bg-white px-3 py-2 text-zinc-900 outline-none transition focus:border-indigo-500 disabled:opacity-55 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100"
          />
        </div>

        {/* Antigravity & Codex Project binding */}
        <div className="space-y-2 rounded-xl border border-zinc-200/80 bg-zinc-50/70 p-3 dark:border-zinc-800 dark:bg-zinc-950/60">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <label className="font-medium text-zinc-700 dark:text-zinc-300">
              {t("对话项目绑定（Antigravity / Codex，可选）", "Conversation Project (Antigravity / Codex, optional)")}
            </label>
            <div className="flex flex-wrap items-center gap-1.5">
              {createDraftBinding?.matchedProject &&
                wsProjectId.trim() !== createDraftBinding.matchedProject.id && (
                  <button
                    type="button"
                    onClick={() => setWsProjectId(createDraftBinding.matchedProject?.id ?? "")}
                    className="inline-flex items-center gap-1 rounded-md bg-emerald-500/12 px-2 py-0.5 text-[10px] font-medium text-emerald-700 hover:bg-emerald-500/20 dark:text-emerald-300"
                  >
                    <Sparkles className="h-2.5 w-2.5" />
                    {t(`填充匹配项: ${createDraftBinding.matchedProject.name}`, `Use match: ${createDraftBinding.matchedProject.name}`)}
                  </button>
                )}
              {!isStandaloneAntigravityProjectId(wsProjectId) && (
                <button
                  type="button"
                  onClick={() => setWsProjectId(ANTIGRAVITY_STANDALONE_PROJECT_ID)}
                  className="inline-flex items-center gap-1 rounded-md border border-zinc-200 bg-white px-2 py-0.5 text-[10px] font-medium text-zinc-700 hover:bg-zinc-100 dark:border-zinc-700 dark:bg-zinc-900 dark:text-zinc-200 dark:hover:bg-zinc-800"
                >
                  {t("独立工作区会话", "Standalone")}
                </button>
              )}
            </div>
          </div>

          <DiscoveredProjectsPicker
            projects={store.antigravityProjects}
            selectedProjectId={wsProjectId}
            targetPath={normalizedWsPath}
            loading={store.antigravityProjectsLoading}
            onSelectProject={handlePickDiscoveredProject}
            onRefresh={() => void store.refreshAntigravityProjects()}
          />

          <input
            value={wsProjectId}
            onChange={(e) => setWsProjectId(e.target.value)}
            placeholder={t("或手动输入 project_id（支持 Antigravity ID / codex:...）", "Or enter project_id manually (Antigravity ID / codex:...)")}
            className="w-full rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 font-mono text-[11px] text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
          />

          {createDraftBinding?.status === "mismatch" && (
            <p className="flex items-start gap-1.5 text-[11px] text-amber-700 dark:text-amber-300">
              <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
              <span>{t(createDraftBinding.warningZh ?? "", createDraftBinding.warningEn ?? "")}</span>
            </p>
          )}
        </div>

        <div>
          <label className="mb-1.5 block font-medium text-zinc-700 dark:text-zinc-300">
            {t("默认执行策略", "Default Execution Strategy")}
          </label>
          <div className="grid grid-cols-2 gap-2">
            <button
              type="button"
              onClick={() => setWsExecutionMode("sequential_single_window")}
              className={`rounded-xl border p-2.5 text-left transition ${
                wsExecutionMode === "sequential_single_window"
                  ? "border-indigo-500 bg-indigo-500/8 text-zinc-900 dark:border-indigo-400 dark:bg-indigo-500/15 dark:text-zinc-100"
                  : "border-zinc-200 bg-white text-zinc-600 hover:border-zinc-300 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-400"
              }`}
            >
              <div className="flex items-center gap-1.5 text-xs font-semibold">
                <ListOrdered className="h-3.5 w-3.5 text-indigo-500" />
                <span>{t("顺序单窗（默认）", "Sequential Single-Window")}</span>
              </div>
              <p className="mt-1 text-[10px] leading-snug opacity-80">
                {t("所有任务同窗串行沟通，自动研判反问并增量调整下步。", "All tasks share one window sequentially with auto follow-up triage.")}
              </p>
            </button>
            <button
              type="button"
              onClick={() => setWsExecutionMode("parallel")}
              className={`rounded-xl border p-2.5 text-left transition ${
                wsExecutionMode === "parallel"
                  ? "border-teal-500 bg-teal-500/10 text-zinc-900 dark:border-teal-400 dark:bg-teal-500/15 dark:text-zinc-100"
                  : "border-zinc-200 bg-white text-zinc-600 hover:border-zinc-300 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-400"
              }`}
            >
              <div className="flex items-center gap-1.5 text-xs font-semibold">
                <GitFork className="h-3.5 w-3.5 text-teal-500" />
                <span>{t("并行多窗", "Parallel Multi-Window")}</span>
              </div>
              <p className="mt-1 text-[10px] leading-snug opacity-80">
                {t("无依赖叶子任务按隔离策略并发执行。", "Independent leaf tasks execute concurrently across sessions.")}
              </p>
            </button>
          </div>
        </div>

        <div>
          <label className="mb-1.5 block font-medium text-zinc-700 dark:text-zinc-300">
            {t("默认运行模式", "Default Run Mode")}
          </label>
          <div className="grid grid-cols-2 gap-2">
            <button
              type="button"
              onClick={() => setWsRunMode("default")}
              className={`rounded-xl border p-2.5 text-left transition ${
                wsRunMode === "default"
                  ? "border-indigo-500 bg-indigo-500/8 text-zinc-900 dark:border-indigo-400 dark:bg-indigo-500/15 dark:text-zinc-100"
                  : "border-zinc-200 bg-white text-zinc-600 hover:border-zinc-300 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-400"
              }`}
            >
              <div className="flex items-center gap-1.5 text-xs font-semibold">
                <ShieldCheck className="h-3.5 w-3.5 text-indigo-500" />
                <span>{t("默认模式 (Default)", "Default")}</span>
              </div>
              <p className="mt-1 text-[10px] leading-snug opacity-80">
                {t("用户自行评审确认后再合并分支。", "Human reviews & approves before merging.")}
              </p>
            </button>
            <button
              type="button"
              onClick={() => setWsRunMode("turbo")}
              className={`rounded-xl border p-2.5 text-left transition ${
                wsRunMode === "turbo"
                  ? "border-amber-500 bg-amber-500/10 text-zinc-900 dark:border-amber-400 dark:bg-amber-500/15 dark:text-zinc-100"
                  : "border-zinc-200 bg-white text-zinc-600 hover:border-zinc-300 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-400"
              }`}
            >
              <div className="flex items-center gap-1.5 text-xs font-semibold">
                <Zap className="h-3.5 w-3.5 text-amber-500" />
                <span>{t("Turbo 自动模式", "Turbo Auto")}</span>
              </div>
              <p className="mt-1 text-[10px] leading-snug opacity-80">
                {t("模型自动同意评审并整体合并分支。", "AI auto-reviews, approves & merges branches.")}
              </p>
            </button>
          </div>
        </div>

        <button type="button" onClick={() => setShowAdvanced((v) => !v)} className="inline-flex items-center gap-1 text-[11px] font-medium text-zinc-500 transition hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200">
          <ChevronDown className={`h-3.5 w-3.5 transition-transform ${showAdvanced ? "rotate-180" : ""}`} />
          {t("更多选项（隔离模式、简介）", "More options (isolation, description)")}
        </button>

        {showAdvanced && (
          <div className="space-y-3 rounded-xl border border-zinc-200/80 bg-zinc-50/70 p-3 dark:border-zinc-800 dark:bg-zinc-950/60">
            <div>
              <label className="mb-1 block font-medium text-zinc-700 dark:text-zinc-300">{t("默认隔离模式", "Default Isolation")}</label>
              <select value={wsIso} onChange={(e) => setWsIso(e.target.value as IsolationMode)} className="w-full rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100">
                <option value="git_worktree">{t("Git 工作树（分支隔离）", "Git Worktree (isolated branches)")}</option>
                <option value="shared_lock">{t("共享文件锁（Glob 租约）", "Shared Lock (file globs)")}</option>
                <option value="read_only">{t("只读", "Read Only")}</option>
              </select>
            </div>
            <div>
              <label className="mb-1 block font-medium text-zinc-700 dark:text-zinc-300">{t("简介", "Description")}</label>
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
    </ModalShell>
  );
}

interface WorkspaceSettingsModalProps {
  workspace: Workspace | null;
  onClose: () => void;
  store: LokiroStore;
}

export function WorkspaceSettingsModal({ workspace, onClose, store }: WorkspaceSettingsModalProps) {
  const { t } = useI18n();
  const [editName, setEditName] = useState("");
  const [editPath, setEditPath] = useState("");
  const [editDesc, setEditDesc] = useState("");
  const [editIso, setEditIso] = useState<IsolationMode>("git_worktree");
  const [editRunMode, setEditRunMode] = useState<RunMode>("default");
  const [editExecutionMode, setEditExecutionMode] = useState<ExecutionMode>("sequential_single_window");
  const [editProjectId, setEditProjectId] = useState("");
  const [savingEdit, setSavingEdit] = useState(false);
  const [syncingEdit, setSyncingEdit] = useState(false);

  useEffect(() => {
    if (!workspace) return;
    setEditName(workspace.name);
    setEditPath(workspace.root_path);
    setEditDesc(workspace.description ?? "");
    setEditIso(workspace.default_isolation);
    setEditRunMode(normalizeRunMode(workspace.default_run_mode));
    setEditExecutionMode(normalizeExecutionMode(workspace.default_execution_mode));
    setEditProjectId(workspace.antigravity_project_id ?? "");
    void store.refreshAntigravityProjects({ silent: true });

    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [workspace?.id, onClose]);

  const editDraftBinding = useMemo(() => {
    if (!workspace) return null;
    return deriveWorkspaceAntigravityBinding(
      {
        name: editName.trim() || workspace.name,
        root_path: editPath.trim() || workspace.root_path,
        antigravity_project_id: editProjectId.trim() || null,
      },
      store.antigravityProjects,
      store.hostAntigravityProjectId,
      store.hostWorkspaceRoot
    );
  }, [workspace, editName, editPath, editProjectId, store.antigravityProjects, store.hostAntigravityProjectId, store.hostWorkspaceRoot]);

  if (!workspace) return null;

  const handleSaveWorkspaceEdit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!editName.trim() || !editPath.trim() || savingEdit) return;
    setSavingEdit(true);
    try {
      await store.updateWorkspace(workspace.id, {
        name: editName.trim(),
        root_path: editPath.trim(),
        description: editDesc.trim() || null,
        default_isolation: editIso,
        default_run_mode: editRunMode,
        default_execution_mode: editExecutionMode,
        antigravity_project_id: editProjectId.trim() || null,
      });
      onClose();
    } catch (err) {
      store.notify("error", err instanceof Error ? err.message : t("更新工作区失败", "Failed to update workspace"));
    } finally {
      setSavingEdit(false);
    }
  };

  const handleSyncEditWorkspaceProject = async () => {
    if (syncingEdit) return;
    setSyncingEdit(true);
    try {
      const normCurrent = normalizeWorkingPath(workspace.root_path);
      const normNext = normalizeWorkingPath(editPath);
      if ((normNext && normNext !== normCurrent) || (editName.trim() && editName.trim() !== workspace.name)) {
        await store.updateWorkspace(workspace.id, {
          name: editName.trim() || workspace.name,
          root_path: editPath.trim() || workspace.root_path,
        });
      }
      const res = await store.resolveWorkspaceAntigravityProject(workspace.id, { create_if_missing: true });
      setEditProjectId(res.workspace.antigravity_project_id ?? "");
    } catch (err) {
      store.notify("error", err instanceof Error ? err.message : t("同步对话项目失败", "Failed to sync project"));
    } finally {
      setSyncingEdit(false);
    }
  };

  return (
    <ModalShell
      onClose={onClose}
      icon={<Settings2 className="h-4 w-4" />}
      title={t("工作区设置与对话项目绑定", "Workspace Settings & Project Binding")}
      subtitle={workspace.id}
      onSubmit={handleSaveWorkspaceEdit}
      footer={
        <>
          <button type="button" onClick={onClose} className="rounded-lg px-3 py-1.5 text-xs font-medium text-zinc-600 transition hover:bg-zinc-100 dark:text-zinc-400 dark:hover:bg-zinc-800">
            {t("取消", "Cancel")}
          </button>
          <button type="submit" disabled={savingEdit || !editName.trim() || !editPath.trim()} className="rounded-lg bg-indigo-600 px-3.5 py-1.5 text-xs font-medium text-white transition hover:bg-indigo-500 disabled:opacity-50">
            {savingEdit ? t("保存中...", "Saving...") : t("保存设置", "Save Settings")}
          </button>
        </>
      }
    >
      <div className="space-y-3.5 text-xs">
        <div className="grid grid-cols-2 gap-3">
          <div>
            <label className="mb-1 block font-medium text-zinc-700 dark:text-zinc-300">{t("工作区名称", "Workspace Name")}</label>
            <input required value={editName} onChange={(e) => setEditName(e.target.value)} className="w-full rounded-lg border border-zinc-200 bg-white px-3 py-1.5 text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100" />
          </div>
          <div>
            <label className="mb-1 block font-medium text-zinc-700 dark:text-zinc-300">{t("默认隔离模式", "Default Isolation")}</label>
            <select value={editIso} onChange={(e) => setEditIso(e.target.value as IsolationMode)} className="w-full rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100">
              <option value="git_worktree">{t("Git 工作树", "Git Worktree")}</option>
              <option value="shared_lock">{t("共享文件锁", "Shared Lock")}</option>
              <option value="read_only">{t("只读", "Read Only")}</option>
            </select>
          </div>
        </div>

        <div>
          <label className="mb-1.5 block font-medium text-zinc-700 dark:text-zinc-300">
            {t("默认执行策略", "Default Execution Strategy")}
          </label>
          <div className="grid grid-cols-2 gap-2">
            <button
              type="button"
              onClick={() => setEditExecutionMode("sequential_single_window")}
              className={`rounded-xl border p-2.5 text-left transition ${
                editExecutionMode === "sequential_single_window"
                  ? "border-indigo-500 bg-indigo-500/8 text-zinc-900 dark:border-indigo-400 dark:bg-indigo-500/15 dark:text-zinc-100"
                  : "border-zinc-200 bg-white text-zinc-600 hover:border-zinc-300 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-400"
              }`}
            >
              <div className="flex items-center gap-1.5 text-xs font-semibold">
                <ListOrdered className="h-3.5 w-3.5 text-indigo-500" />
                <span>{t("顺序单窗（默认）", "Sequential Single-Window")}</span>
              </div>
              <p className="mt-1 text-[10px] leading-snug opacity-80">
                {t("所有任务同窗串行沟通，自动研判反问并增量调整下步。", "All tasks share one window sequentially with auto follow-up triage.")}
              </p>
            </button>
            <button
              type="button"
              onClick={() => setEditExecutionMode("parallel")}
              className={`rounded-xl border p-2.5 text-left transition ${
                editExecutionMode === "parallel"
                  ? "border-teal-500 bg-teal-500/10 text-zinc-900 dark:border-teal-400 dark:bg-teal-500/15 dark:text-zinc-100"
                  : "border-zinc-200 bg-white text-zinc-600 hover:border-zinc-300 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-400"
              }`}
            >
              <div className="flex items-center gap-1.5 text-xs font-semibold">
                <GitFork className="h-3.5 w-3.5 text-teal-500" />
                <span>{t("并行多窗", "Parallel Multi-Window")}</span>
              </div>
              <p className="mt-1 text-[10px] leading-snug opacity-80">
                {t("无依赖叶子任务按隔离策略并发执行。", "Independent leaf tasks execute concurrently across sessions.")}
              </p>
            </button>
          </div>
        </div>

        <div>
          <label className="mb-1.5 block font-medium text-zinc-700 dark:text-zinc-300">
            {t("默认运行模式", "Default Run Mode")}
          </label>
          <div className="grid grid-cols-2 gap-2">
            <button
              type="button"
              onClick={() => setEditRunMode("default")}
              className={`rounded-xl border p-2.5 text-left transition ${
                editRunMode === "default"
                  ? "border-indigo-500 bg-indigo-500/8 text-zinc-900 dark:border-indigo-400 dark:bg-indigo-500/15 dark:text-zinc-100"
                  : "border-zinc-200 bg-white text-zinc-600 hover:border-zinc-300 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-400"
              }`}
            >
              <div className="flex items-center gap-1.5 text-xs font-semibold">
                <ShieldCheck className="h-3.5 w-3.5 text-indigo-500" />
                <span>{t("默认模式 (Default)", "Default")}</span>
              </div>
              <p className="mt-1 text-[10px] leading-snug opacity-80">
                {t("用户自行评审确认后再合并分支。", "Human reviews & approves before merging.")}
              </p>
            </button>
            <button
              type="button"
              onClick={() => setEditRunMode("turbo")}
              className={`rounded-xl border p-2.5 text-left transition ${
                editRunMode === "turbo"
                  ? "border-amber-500 bg-amber-500/10 text-zinc-900 dark:border-amber-400 dark:bg-amber-500/15 dark:text-zinc-100"
                  : "border-zinc-200 bg-white text-zinc-600 hover:border-zinc-300 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-400"
              }`}
            >
              <div className="flex items-center gap-1.5 text-xs font-semibold">
                <Zap className="h-3.5 w-3.5 text-amber-500" />
                <span>{t("Turbo 自动模式", "Turbo Auto")}</span>
              </div>
              <p className="mt-1 text-[10px] leading-snug opacity-80">
                {t("模型自动同意评审并整体合并分支。", "AI auto-reviews, approves & merges branches.")}
              </p>
            </button>
          </div>
        </div>

        <div>
          <label className="mb-1 block font-medium text-zinc-700 dark:text-zinc-300">{t("仓库根目录", "Repository Root Path")}</label>
          <WorkspacePathPicker
            required
            value={editPath}
            onChange={setEditPath}
            backendMode={store.backendMode}
            dialogTitle={t("选择仓库根目录", "Select Repository Root Folder")}
            inputClassName="w-full min-w-0 flex-1 rounded-lg border border-zinc-200 bg-white px-3 py-1.5 font-mono text-xs text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100"
            notify={store.notify}
          />
        </div>

        {/* Antigravity & Codex Project binding panel */}
        <div className="space-y-2.5 rounded-xl border border-zinc-200/80 bg-zinc-50/80 p-3.5 dark:border-zinc-800 dark:bg-zinc-950/70">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-center gap-1.5">
              <Link2 className="h-3.5 w-3.5 text-indigo-500" />
              <span className="font-semibold text-zinc-800 dark:text-zinc-200">
                {t("对话项目绑定（Antigravity / Codex）", "Conversation Project Binding (Antigravity / Codex)")}
              </span>
            </div>
            <div className="flex items-center gap-1.5">
              <button
                type="button"
                disabled={store.antigravityProjectsLoading}
                onClick={() => void store.refreshAntigravityProjects()}
                className="inline-flex items-center gap-1 rounded-md border border-zinc-200 bg-white px-2 py-1 text-[10px] font-medium text-zinc-600 transition hover:bg-zinc-50 disabled:opacity-50 dark:border-zinc-700 dark:bg-zinc-900 dark:text-zinc-300"
              >
                <RefreshCw className={`h-2.5 w-2.5 ${store.antigravityProjectsLoading ? "animate-spin" : ""}`} />
                {t("刷新发现", "Refresh")}
              </button>
              <button
                type="button"
                disabled={syncingEdit}
                onClick={() => void handleSyncEditWorkspaceProject()}
                className="inline-flex items-center gap-1 rounded-md bg-indigo-600 px-2.5 py-1 text-[10px] font-medium text-white transition hover:bg-indigo-500 disabled:opacity-50"
              >
                {syncingEdit ? <Loader2 className="h-2.5 w-2.5 animate-spin" /> : <Sparkles className="h-2.5 w-2.5" />}
                {t("一键自动匹配/同步", "Auto-Match / Sync")}
              </button>
            </div>
          </div>

          {editDraftBinding && (
            <div
              className={`rounded-lg border px-2.5 py-2 text-[11px] ${
                editDraftBinding.status === "bound" || editDraftBinding.status === "host_matched"
                  ? "border-emerald-200 bg-emerald-50/70 text-emerald-800 dark:border-emerald-500/30 dark:bg-emerald-950/30 dark:text-emerald-200"
                  : editDraftBinding.status === "mismatch"
                  ? "border-amber-300/80 bg-amber-50/80 text-amber-900 dark:border-amber-500/35 dark:bg-amber-950/35 dark:text-amber-200"
                  : "border-zinc-200 bg-white text-zinc-600 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-300"
              }`}
            >
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="font-semibold">{t(editDraftBinding.labelZh, editDraftBinding.labelEn)}</div>
                {editDraftBinding.matchedProject && editProjectId.trim() !== editDraftBinding.matchedProject.id && (
                  <button
                    type="button"
                    onClick={() => setEditProjectId(editDraftBinding.matchedProject?.id ?? "")}
                    className="inline-flex items-center gap-1 rounded-md bg-emerald-600 px-2 py-0.5 text-[10px] font-medium text-white transition hover:bg-emerald-500"
                  >
                    <Sparkles className="h-2.5 w-2.5" />
                    {t(`填充匹配项: ${editDraftBinding.matchedProject.name}`, `Use match: ${editDraftBinding.matchedProject.name}`)}
                  </button>
                )}
              </div>
              {(editDraftBinding.warningZh || editDraftBinding.warningEn) && (
                <div className="mt-0.5 text-[10px] opacity-90">{t(editDraftBinding.warningZh ?? "", editDraftBinding.warningEn ?? "")}</div>
              )}
              {store.hostWorkspaceRoot && (
                <div className="mt-1 font-mono text-[10px] opacity-75">
                  {t("当前宿主会话", "Host session")}: {store.hostWorkspaceRoot}{" "}
                  {store.hostAntigravityProjectId ? ` (${store.hostAntigravityProjectId})` : ""}
                </div>
              )}
            </div>
          )}

          <div className="space-y-1">
            <div className="text-[10px] font-medium text-zinc-500 dark:text-zinc-400">
              {t(`已发现的 Antigravity / Codex 项目 (${store.antigravityProjects.length}) — 点击选择`, `Discovered Antigravity & Codex Projects (${store.antigravityProjects.length}) — click to select`)}
            </div>
            <DiscoveredProjectsPicker
              projects={store.antigravityProjects}
              selectedProjectId={editProjectId}
              targetPath={editPath || workspace.root_path}
              loading={store.antigravityProjectsLoading}
              onSelectProject={(proj) => setEditProjectId(proj.id)}
              onRefresh={() => void store.refreshAntigravityProjects()}
              compactListClassName="max-h-36"
            />
          </div>

          <div>
            <label className="mb-1 block text-[11px] font-medium text-zinc-600 dark:text-zinc-400">project_id (antigravity_project_id)</label>
            <div className="flex items-center gap-1.5">
              <input
                value={editProjectId}
                onChange={(e) => setEditProjectId(e.target.value)}
                placeholder={t("留空表示未显式绑定，或粘贴 Antigravity / codex:... ID", "Leave blank for unbound, or paste Antigravity / codex:... ID")}
                className="flex-1 rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 font-mono text-[11px] text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
              />
              {!isStandaloneAntigravityProjectId(editProjectId) && (
                <button
                  type="button"
                  onClick={() => setEditProjectId(ANTIGRAVITY_STANDALONE_PROJECT_ID)}
                  title={t("使用独立工作区会话 (outside-of-project)", "Use standalone conversation mode (outside-of-project)")}
                  className="rounded-lg border border-zinc-200 bg-white px-2 py-1.5 text-[11px] font-medium text-zinc-700 hover:bg-zinc-100 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200 dark:hover:bg-zinc-800"
                >
                  {t("独立工作区会话", "Standalone")}
                </button>
              )}
              {editProjectId && (
                <button
                  type="button"
                  onClick={() => setEditProjectId("")}
                  title={t("清除绑定", "Clear binding")}
                  className="rounded-lg border border-zinc-200 px-2 py-1.5 text-[11px] text-zinc-500 hover:bg-zinc-100 dark:border-zinc-800 dark:text-zinc-400 dark:hover:bg-zinc-800"
                >
                  {t("清除", "Clear")}
                </button>
              )}
            </div>
          </div>
        </div>

        <div>
          <label className="mb-1 block font-medium text-zinc-700 dark:text-zinc-300">{t("简介", "Description")}</label>
          <textarea rows={2} value={editDesc} onChange={(e) => setEditDesc(e.target.value)} className="w-full rounded-lg border border-zinc-200 bg-white px-3 py-1.5 text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100" />
        </div>
      </div>
    </ModalShell>
  );
}
