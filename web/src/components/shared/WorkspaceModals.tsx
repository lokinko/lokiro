import { useEffect, useMemo, useState } from "react";
import { AlertTriangle, ChevronDown, FolderKanban, GitFork, Link2, ListOrdered, Loader2, RefreshCw, Search, Settings2, ShieldCheck, Sparkles, X, Zap } from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { AntigravityProjectInfo, ExecutionMode, IsolationMode, RunMode, Workspace } from "../../types";
import { normalizeExecutionMode, normalizeRunMode } from "../../utils/runMode";
import {
  ANTIGRAVITY_STANDALONE_PROJECT_ID, antigravityProjectPathMatches, deriveWorkspaceAntigravityBinding,
  deriveWorkspaceNameFromPath, findWorkspaceByWorkingPath, getDiscoveredProjectProvider,
  isStandaloneAntigravityProjectId, normalizeWorkingPath,
} from "../../utils/workspacePath";
import { ModalShell } from "./ModalShell";
import { Field } from "./ui";
import { WorkspacePathPicker } from "./WorkspacePathPicker";

type ProviderFilter = "all" | "antigravity" | "codex";

function DiscoveredProjectsPicker({
  projects, selectedProjectId, targetPath, loading, onSelectProject, onRefresh,
}: {
  projects: readonly AntigravityProjectInfo[];
  selectedProjectId: string;
  targetPath: string;
  loading?: boolean;
  onSelectProject: (project: AntigravityProjectInfo) => void;
  onRefresh?: () => void;
}) {
  const { t } = useI18n();
  const [providerFilter, setProviderFilter] = useState<ProviderFilter>("all");
  const [query, setQuery] = useState("");

  const counts = useMemo(() => {
    const codex = projects.filter((p) => getDiscoveredProjectProvider(p) === "codex").length;
    return { all: projects.length, antigravity: projects.length - codex, codex };
  }, [projects]);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    return projects.filter((p) =>
      (providerFilter === "all" || getDiscoveredProjectProvider(p) === providerFilter) &&
      (!q || [p.name, p.id, p.remote_host ?? "", ...p.workspace_paths].some((s) => s.toLowerCase().includes(q)))
    );
  }, [projects, providerFilter, query]);

  if (projects.length === 0) {
    return (
      <div className="lk-row-between rounded-lg border border-dashed border-zinc-200 px-2.5 py-2 text-[11px] text-zinc-500 dark:border-zinc-800 dark:text-zinc-400">
        <span>{t("暂未发现本地 Antigravity 或 Codex 项目", "No local Antigravity or Codex projects discovered yet")}</span>
        {onRefresh && (
          <button type="button" disabled={loading} onClick={onRefresh} className="lk-btn-secondary shrink-0 px-2 py-0.5 text-[10px]">
            <RefreshCw className={`h-2.5 w-2.5 ${loading ? "animate-spin" : ""}`} />{t("重新扫描", "Rescan")}
          </button>
        )}
      </div>
    );
  }

  const tabs: Array<[ProviderFilter, string]> = [
    ["all", `${t("全部", "All")} (${counts.all})`],
    ["antigravity", `Antigravity (${counts.antigravity})`],
    ["codex", `Codex (${counts.codex})`],
  ];

  return (
    <div className="space-y-1.5">
      <div className="lk-row-between gap-1.5">
        <div className="inline-flex rounded-lg bg-zinc-200 p-0.5 text-[10px] dark:bg-zinc-900">
          {tabs.map(([id, label]) => (
            <button key={id} type="button" onClick={() => setProviderFilter(id)} className={`rounded-md px-2 py-0.5 font-medium transition ${providerFilter === id ? "bg-white text-zinc-900 shadow-2xs dark:bg-zinc-800 dark:text-zinc-100" : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"}`}>
              {label}
            </button>
          ))}
        </div>
        {projects.length > 4 && (
          <div className="relative min-w-[140px] flex-1">
            <Search className="pointer-events-none absolute left-2 top-1/2 h-2.5 w-2.5 -translate-y-1/2 text-zinc-400" />
            <input value={query} onChange={(e) => setQuery(e.target.value)} placeholder={t("筛选项目名或路径...", "Filter name or path...")} className="lk-input py-1 pl-6 pr-5 text-[11px]" />
            {query && <button type="button" aria-label={t("清空筛选", "Clear filter")} onClick={() => setQuery("")} className="absolute right-1.5 top-1/2 -translate-y-1/2 text-zinc-400 hover:text-zinc-700 dark:hover:text-zinc-200"><X className="h-2.5 w-2.5" /></button>}
          </div>
        )}
      </div>

      <div className="max-h-36 space-y-1 overflow-y-auto pr-0.5">
        {filtered.map((proj) => {
          const isSelected = selectedProjectId.trim() === proj.id;
          const isCodex = getDiscoveredProjectProvider(proj) === "codex";
          const isMatch = Boolean(targetPath.trim() && !proj.remote_host && proj.workspace_paths.some((p) => antigravityProjectPathMatches(targetPath, p)));
          return (
            <button key={proj.id} type="button" onClick={() => onSelectProject(proj)} className={`lk-row-between flex-nowrap w-full rounded-lg border px-2.5 py-1.5 text-left transition ${isSelected ? "border-indigo-400 bg-indigo-500/10 text-indigo-800 dark:border-indigo-500/30 dark:text-indigo-200" : "border-zinc-200 bg-white text-zinc-700 hover:border-zinc-300 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-300 dark:hover:border-zinc-700"}`}>
              <div className="min-w-0 flex-1">
                <div className="flex flex-wrap items-center gap-1.5">
                  <span className="truncate font-medium lk-tx-strong">{proj.name}</span>
                  <span className={`shrink-0 rounded px-1.5 py-0.25 text-[9px] font-semibold ${isCodex ? "bg-emerald-500/10 text-emerald-700 dark:bg-emerald-500/10 dark:text-emerald-300" : "bg-indigo-500/10 text-indigo-700 dark:bg-indigo-500/10 dark:text-indigo-300"}`}>
                    {isCodex ? `Codex${proj.remote_host ? ` · ${proj.remote_host}` : ""}` : "Antigravity"}
                  </span>
                  {isMatch && <span className="rounded bg-emerald-500/10 px-1 py-0.25 text-[9px] font-semibold text-emerald-700 dark:text-emerald-300">{t("路径精确匹配", "Exact Path Match")}</span>}
                </div>
                <div className="mt-0.5 truncate lk-mono-2xs text-zinc-400">{proj.workspace_paths[0] ?? proj.id}</div>
              </div>
              <span className="shrink-0 lk-mono-2xs text-zinc-400">{proj.id.length > 16 ? `${proj.id.slice(0, 14)}…` : proj.id}</span>
            </button>
          );
        })}
        {filtered.length === 0 && <div className="rounded-lg border border-dashed border-zinc-200 px-3 py-3 text-center text-[11px] text-zinc-400 dark:border-zinc-800">{t("没有匹配的 Antigravity 或 Codex 项目", "No matching Antigravity or Codex projects")}</div>}
      </div>
    </div>
  );
}

function ExecutionModePicker({ value, onChange }: { value: ExecutionMode; onChange: (mode: ExecutionMode) => void }) {
  const { t } = useI18n();
  const opts = [
    ["sequential_single_window", ListOrdered, "text-indigo-500", "border-indigo-500 bg-indigo-500/10 text-zinc-900 dark:border-indigo-400 dark:bg-indigo-500/15 dark:text-zinc-100", t("顺序单窗（默认）", "Sequential Single-Window"), t("所有任务同窗串行沟通，自动研判反问并增量调整下步。", "All tasks share one window sequentially with auto follow-up triage.")],
    ["parallel", GitFork, "text-teal-500", "border-teal-500 bg-teal-500/10 text-zinc-900 dark:border-teal-400 dark:bg-teal-500/15 dark:text-zinc-100", t("并行多窗", "Parallel Multi-Window"), t("无依赖叶子任务按隔离策略并发执行。", "Independent leaf tasks execute concurrently across sessions.")],
  ] as const;
  return (
    <Field label={t("默认执行策略", "Default Execution Strategy")}>
      <div className="grid grid-cols-2 gap-2">
        {opts.map(([id, Icon, iconCls, activeCls, title, desc]) => (
          <button key={id} type="button" onClick={() => onChange(id)} className={`rounded-xl border p-2.5 text-left transition ${value === id ? activeCls : "border-zinc-200 bg-white text-zinc-600 hover:border-zinc-300 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-400"}`}>
            <div className="lk-row gap-1.5 text-xs font-semibold"><Icon className={`h-3.5 w-3.5 ${iconCls}`} /><span>{title}</span></div>
            <p className="mt-1 text-[10px] leading-snug opacity-80">{desc}</p>
          </button>
        ))}
      </div>
    </Field>
  );
}

function RunModePicker({ value, onChange }: { value: RunMode; onChange: (mode: RunMode) => void }) {
  const { t } = useI18n();
  const opts = [
    ["default", ShieldCheck, "text-indigo-500", "border-indigo-500 bg-indigo-500/10 text-zinc-900 dark:border-indigo-400 dark:bg-indigo-500/10 dark:text-zinc-100", t("默认模式 (Default)", "Default"), t("用户自行评审确认后再合并分支。", "Human reviews & approves before merging.")],
    ["turbo", Zap, "text-amber-500", "border-amber-500 bg-amber-500/10 text-zinc-900 dark:border-amber-400 dark:bg-amber-500/10 dark:text-zinc-100", t("Turbo 自动模式", "Turbo Auto"), t("模型自动同意评审并整体合并分支。", "AI auto-reviews, approves & merges branches.")],
  ] as const;
  return (
    <Field label={t("默认运行模式", "Default Run Mode")}>
      <div className="grid grid-cols-2 gap-2">
        {opts.map(([id, Icon, iconCls, activeCls, title, desc]) => (
          <button key={id} type="button" onClick={() => onChange(id)} className={`rounded-xl border p-2.5 text-left transition ${value === id ? activeCls : "border-zinc-200 bg-white text-zinc-600 hover:border-zinc-300 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-400"}`}>
            <div className="lk-row gap-1.5 text-xs font-semibold"><Icon className={`h-3.5 w-3.5 ${iconCls}`} /><span>{title}</span></div>
            <p className="mt-1 text-[10px] leading-snug opacity-80">{desc}</p>
          </button>
        ))}
      </div>
    </Field>
  );
}

function IsolationSelect({ value, onChange, detailed = false }: { value: IsolationMode; onChange: (iso: IsolationMode) => void; detailed?: boolean }) {
  const { t } = useI18n();
  return (
    <Field label={t("默认隔离模式", "Default Isolation")}>
      <select value={value} onChange={(e) => onChange(e.target.value as IsolationMode)} className="lk-input">
        <option value="git_worktree">{detailed ? t("Git 工作树（分支隔离）", "Git Worktree (isolated branches)") : t("Git 工作树", "Git Worktree")}</option>
        <option value="shared_lock">{detailed ? t("共享文件锁（Glob 租约）", "Shared Lock (file globs)") : t("共享文件锁", "Shared Lock")}</option>
        <option value="read_only">{t("只读", "Read Only")}</option>
      </select>
    </Field>
  );
}

function WorkspaceFormModal({ mode, open, workspace, onClose, store }: {
  mode: "create" | "edit";
  open: boolean;
  workspace?: Workspace | null;
  onClose: () => void;
  store: LokiroStore;
}) {
  const { t } = useI18n();
  const isEdit = mode === "edit";
  const [wsPath, setWsPath] = useState("");
  const [wsName, setWsName] = useState("");
  const [nameEdited, setNameEdited] = useState(false);
  const [wsDesc, setWsDesc] = useState("");
  const [wsIso, setWsIso] = useState<IsolationMode>("git_worktree");
  const [wsRunMode, setWsRunMode] = useState<RunMode>("default");
  const [wsExecutionMode, setWsExecutionMode] = useState<ExecutionMode>("sequential_single_window");
  const [projectId, setProjectId] = useState("");
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [syncing, setSyncing] = useState(false);

  useEffect(() => {
    if (!open) return;
    if (isEdit && workspace) {
      setWsName(workspace.name); setWsPath(workspace.root_path); setWsDesc(workspace.description ?? "");
      setWsIso(workspace.default_isolation); setWsRunMode(normalizeRunMode(workspace.default_run_mode));
      setWsExecutionMode(normalizeExecutionMode(workspace.default_execution_mode));
      setProjectId(workspace.antigravity_project_id ?? "");
    }
    void store.refreshAntigravityProjects({ silent: true });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, isEdit ? workspace?.id : null]);

  const normalizedPath = useMemo(() => normalizeWorkingPath(wsPath), [wsPath]);
  const existingSamePathWs = useMemo(() => (isEdit ? null : findWorkspaceByWorkingPath(store.workspaces, wsPath)), [isEdit, store.workspaces, wsPath]);
  const derivedName = useMemo(() => deriveWorkspaceNameFromPath(normalizedPath), [normalizedPath]);
  const targetPath = isEdit ? (wsPath || workspace?.root_path || "") : normalizedPath;

  const binding = useMemo(() => {
    if (isEdit) {
      if (!workspace) return null;
      return deriveWorkspaceAntigravityBinding(
        { name: wsName.trim() || workspace.name, root_path: wsPath.trim() || workspace.root_path, antigravity_project_id: projectId.trim() || null },
        store.antigravityProjects, store.hostAntigravityProjectId, store.hostWorkspaceRoot
      );
    }
    if (!normalizedPath) return null;
    return deriveWorkspaceAntigravityBinding(
      { name: wsName.trim() || derivedName || "workspace", root_path: normalizedPath, antigravity_project_id: projectId.trim() || existingSamePathWs?.antigravity_project_id || null },
      store.antigravityProjects, store.hostAntigravityProjectId, store.hostWorkspaceRoot
    );
  }, [isEdit, workspace, wsName, wsPath, normalizedPath, derivedName, projectId, existingSamePathWs, store.antigravityProjects, store.hostAntigravityProjectId, store.hostWorkspaceRoot]);

  if (!open || (isEdit && !workspace)) return null;

  const handlePathChange = (next: string) => {
    setWsPath(next);
    if (!isEdit && !nameEdited) { const norm = normalizeWorkingPath(next); setWsName(norm ? deriveWorkspaceNameFromPath(norm) : ""); }
  };

  const handlePickProject = (proj: AntigravityProjectInfo) => {
    setProjectId(proj.id);
    if (isEdit) return;
    if (!proj.remote_host && proj.workspace_paths[0]) {
      const candidate = normalizeWorkingPath(proj.workspace_paths[0]);
      if (candidate) { setWsPath(candidate); if (!nameEdited) setWsName(proj.name || deriveWorkspaceNameFromPath(candidate)); }
    } else if (!nameEdited && !wsName.trim() && proj.name) setWsName(proj.name);
  };

  const handleSync = async () => {
    if (!workspace || syncing) return;
    setSyncing(true);
    try {
      const normNext = normalizeWorkingPath(wsPath);
      if ((normNext && normNext !== normalizeWorkingPath(workspace.root_path)) || (wsName.trim() && wsName.trim() !== workspace.name)) {
        await store.updateWorkspace(workspace.id, { name: wsName.trim() || workspace.name, root_path: wsPath.trim() || workspace.root_path });
      }
      const res = await store.resolveWorkspaceAntigravityProject(workspace.id, { create_if_missing: true });
      setProjectId(res.workspace.antigravity_project_id ?? "");
    } catch (err) {
      store.notify("error", err instanceof Error ? err.message : t("同步对话项目失败", "Failed to sync project"));
    } finally { setSyncing(false); }
  };

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (submitting) return;
    if (isEdit) {
      if (!workspace || !wsName.trim() || !wsPath.trim()) return;
      setSubmitting(true);
      try {
        await store.updateWorkspace(workspace.id, {
          name: wsName.trim(), root_path: wsPath.trim(), description: wsDesc.trim() || null,
          default_isolation: wsIso, default_run_mode: wsRunMode, default_execution_mode: wsExecutionMode, antigravity_project_id: projectId.trim() || null,
        });
        onClose();
      } catch (err) {
        store.notify("error", err instanceof Error ? err.message : t("更新工作区失败", "Failed to update workspace"));
      } finally { setSubmitting(false); }
      return;
    }
    if (!normalizedPath) return;
    setSubmitting(true);
    try {
      await store.resolveOrCreateWorkspaceByPath({
        root_path: normalizedPath, name: wsName.trim() || undefined, description: wsDesc.trim() || undefined,
        default_isolation: wsIso, default_run_mode: wsRunMode, default_execution_mode: wsExecutionMode, antigravity_project_id: projectId.trim() || null,
      });
      setWsName(""); setNameEdited(false); setWsPath(""); setWsDesc("");
      setWsIso("git_worktree"); setWsRunMode("default"); setWsExecutionMode("sequential_single_window"); setProjectId(""); setShowAdvanced(false);
      onClose();
    } catch (err) {
      store.notify("error", err instanceof Error ? err.message : t("创建工作区失败", "Failed to create workspace"));
    } finally { setSubmitting(false); }
  };

  const matched = binding?.matchedProject;
  const showUseMatch = Boolean(matched && projectId.trim() !== matched.id);
  const showStandalone = !isStandaloneAntigravityProjectId(projectId);
  const bindTone = !binding ? ""
    : binding.status === "bound" || binding.status === "host_matched"
      ? "border-emerald-200 bg-emerald-50 text-emerald-800 dark:border-emerald-500/30 dark:bg-emerald-500/10 dark:text-emerald-200"
      : binding.status === "mismatch"
        ? "border-amber-300 bg-amber-50 text-amber-900 dark:border-amber-500/30 dark:bg-amber-500/10 dark:text-amber-200"
        : "border-zinc-200 bg-white text-zinc-600 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-300";

  const projectBindingEl = (
    <div className="lk-subcard space-y-2 p-3">
      <div className="lk-row-between">
        {isEdit ? (
          <div className="lk-row gap-1.5 font-semibold text-zinc-800 dark:text-zinc-200"><Link2 className="h-3.5 w-3.5 text-indigo-500" /><span>{t("对话项目绑定（Antigravity / Codex）", "Conversation Project Binding (Antigravity / Codex)")}</span></div>
        ) : (
          <label className="font-medium lk-tx">{t("对话项目绑定（Antigravity / Codex，可选）", "Conversation Project (Antigravity / Codex, optional)")}</label>
        )}
        <div className="flex flex-wrap items-center gap-1.5">
          {isEdit ? (
            <>
              <button type="button" disabled={store.antigravityProjectsLoading} onClick={() => void store.refreshAntigravityProjects()} className="lk-btn-secondary px-2 py-1 text-[10px]">
                <RefreshCw className={`h-2.5 w-2.5 ${store.antigravityProjectsLoading ? "animate-spin" : ""}`} />{t("刷新发现", "Refresh")}
              </button>
              <button type="button" disabled={syncing} onClick={() => void handleSync()} className="lk-btn-primary px-2.5 py-1 text-[10px]">
                {syncing ? <Loader2 className="h-2.5 w-2.5 animate-spin" /> : <Sparkles className="h-2.5 w-2.5" />}{t("一键自动匹配/同步", "Auto-Match / Sync")}
              </button>
            </>
          ) : (
            <>
              {showUseMatch && matched && <button type="button" onClick={() => setProjectId(matched.id)} className="lk-badge rounded-md bg-emerald-500/10 px-2 py-0.5 text-emerald-700 hover:bg-emerald-500/20 dark:text-emerald-300"><Sparkles className="h-2.5 w-2.5" />{t(`填充匹配项: ${matched.name}`, `Use match: ${matched.name}`)}</button>}
              {showStandalone && <button type="button" onClick={() => setProjectId(ANTIGRAVITY_STANDALONE_PROJECT_ID)} className="lk-btn-secondary px-2 py-0.5 text-[10px]">{t("独立工作区会话", "Standalone")}</button>}
            </>
          )}
        </div>
      </div>

      {isEdit && binding && (
        <div className={`rounded-lg border px-2.5 py-2 text-[11px] ${bindTone}`}>
          <div className="lk-row-between">
            <div className="font-semibold">{t(binding.labelZh, binding.labelEn)}</div>
            {showUseMatch && matched && <button type="button" onClick={() => setProjectId(matched.id)} className="lk-btn-primary bg-emerald-600 px-2 py-0.5 text-[10px] hover:bg-emerald-500"><Sparkles className="h-2.5 w-2.5" />{t(`填充匹配项: ${matched.name}`, `Use match: ${matched.name}`)}</button>}
          </div>
          {(binding.warningZh || binding.warningEn) && <div className="mt-0.5 text-[10px] opacity-90">{t(binding.warningZh ?? "", binding.warningEn ?? "")}</div>}
          {store.hostWorkspaceRoot && <div className="mt-1 lk-mono-2xs opacity-75">{t("当前宿主会话", "Host session")}: {store.hostWorkspaceRoot}{store.hostAntigravityProjectId ? ` (${store.hostAntigravityProjectId})` : ""}</div>}
        </div>
      )}

      {isEdit && <div className="text-[10px] font-medium lk-tx-sub">{t(`已发现的 Antigravity / Codex 项目 (${store.antigravityProjects.length}) — 点击选择`, `Discovered Antigravity & Codex Projects (${store.antigravityProjects.length}) — click to select`)}</div>}

      <DiscoveredProjectsPicker
        projects={store.antigravityProjects} selectedProjectId={projectId} targetPath={targetPath}
        loading={store.antigravityProjectsLoading} onSelectProject={handlePickProject} onRefresh={() => void store.refreshAntigravityProjects()}
      />

      {isEdit ? (
        <Field label="project_id (antigravity_project_id)">
          <div className="lk-row gap-1.5">
            <input value={projectId} onChange={(e) => setProjectId(e.target.value)} placeholder={t("留空表示未显式绑定，或粘贴 Antigravity / codex:... ID", "Leave blank for unbound, or paste Antigravity / codex:... ID")} className="lk-input flex-1 lk-mono-xs" />
            {showStandalone && <button type="button" onClick={() => setProjectId(ANTIGRAVITY_STANDALONE_PROJECT_ID)} title={t("使用独立工作区会话 (outside-of-project)", "Use standalone conversation mode (outside-of-project)")} className="lk-btn-secondary shrink-0 px-2 py-1.5 text-[11px]">{t("独立工作区会话", "Standalone")}</button>}
            {projectId && <button type="button" onClick={() => setProjectId("")} title={t("清除绑定", "Clear binding")} className="lk-btn-ghost shrink-0 border border-zinc-200 px-2 py-1.5 text-[11px] dark:border-zinc-800">{t("清除", "Clear")}</button>}
          </div>
        </Field>
      ) : (
        <>
          <input value={projectId} onChange={(e) => setProjectId(e.target.value)} placeholder={t("或手动输入 project_id（支持 Antigravity ID / codex:...）", "Or enter project_id manually (Antigravity ID / codex:...)")} className="lk-input lk-mono-xs" />
          {binding?.status === "mismatch" && <p className="flex items-start gap-1.5 text-[11px] text-amber-700 dark:text-amber-300"><AlertTriangle className="mt-0.5 lk-ico" /><span>{t(binding.warningZh ?? "", binding.warningEn ?? "")}</span></p>}
        </>
      )}
    </div>
  );

  const submitDisabled = submitting || (isEdit ? !wsName.trim() || !wsPath.trim() : !normalizedPath);
  const submitLabel = submitting
    ? (isEdit ? t("保存中...", "Saving...") : t("处理中...", "Working..."))
    : isEdit ? t("保存设置", "Save Settings")
    : existingSamePathWs ? t("切换到工作区", "Switch to Workspace") : t("创建", "Create");

  return (
    <ModalShell
      onClose={onClose} maxWidthClass="max-w-lg" onSubmit={handleSubmit}
      icon={isEdit ? <Settings2 className="h-4 w-4" /> : <FolderKanban className="h-4 w-4" />}
      title={isEdit ? t("工作区设置与对话项目绑定", "Workspace Settings & Project Binding") : t("新建工作区", "New Workspace")}
      subtitle={isEdit ? workspace?.id : undefined}
      footer={<><button type="button" onClick={onClose} className="lk-btn-ghost">{t("取消", "Cancel")}</button><button type="submit" disabled={submitDisabled} className="lk-btn-primary">{submitLabel}</button></>}
    >
      <div className="space-y-3.5 text-xs">
        {isEdit ? (
          <>
            <div className="grid grid-cols-2 gap-3">
              <Field label={t("工作区名称", "Workspace Name")}><input required value={wsName} onChange={(e) => setWsName(e.target.value)} className="lk-input" /></Field>
              <IsolationSelect value={wsIso} onChange={setWsIso} />
            </div>
            <ExecutionModePicker value={wsExecutionMode} onChange={setWsExecutionMode} />
            <RunModePicker value={wsRunMode} onChange={setWsRunMode} />
            <Field label={t("仓库根目录", "Repository Root Path")}>
              <WorkspacePathPicker required value={wsPath} onChange={handlePathChange} backendMode={store.backendMode} dialogTitle={t("选择仓库根目录", "Select Repository Root Folder")} inputClassName="lk-input min-w-0 flex-1 font-mono" notify={store.notify} />
            </Field>
            {projectBindingEl}
            <Field label={t("简介", "Description")}><textarea rows={2} value={wsDesc} onChange={(e) => setWsDesc(e.target.value)} className="lk-input" /></Field>
          </>
        ) : (
          <>
            <Field label={t("仓库根目录 / 工作路径", "Repository Path / Working Directory")}>
              <WorkspacePathPicker required autoFocus value={wsPath} onChange={handlePathChange} backendMode={store.backendMode} placeholder="e.g. D:/Users/Desktop/home/code/coding_space/beluga-claw" dialogTitle={t("选择工作区根目录", "Select Workspace Directory")} notify={store.notify} />
              {normalizedPath && (
                <div className={`mt-1.5 rounded-lg border px-2.5 py-1.5 text-[11px] ${existingSamePathWs ? "border-indigo-200 bg-indigo-50 text-indigo-800 dark:border-indigo-500/30 dark:bg-indigo-500/10 dark:text-indigo-200" : "border-zinc-200 bg-zinc-50 text-zinc-600 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-300"}`}>
                  {existingSamePathWs ? (
                    <><span className="font-semibold">{t(`已存在同路径工作区 "${existingSamePathWs.name}"，提交将直接复用并切换`, `Existing workspace "${existingSamePathWs.name}" matches this path — submitting will reuse & switch to it`)}</span><div className="mt-0.5 lk-mono-2xs opacity-80">{normalizedPath}</div></>
                  ) : (
                    <div className="lk-mono-2xs">{t("规范化路径: ", "Normalized: ")} {normalizedPath}</div>
                  )}
                </div>
              )}
            </Field>
            <Field label={t("名称（可选，默认取目录名）", "Name (optional, defaults to folder name)")}>
              <input value={wsName} disabled={Boolean(existingSamePathWs)} placeholder={derivedName || "e.g. beluga-claw"} onChange={(e) => { setWsName(e.target.value); setNameEdited(e.target.value.trim().length > 0); }} className="lk-input py-2 disabled:opacity-55" />
            </Field>
            {projectBindingEl}
            <ExecutionModePicker value={wsExecutionMode} onChange={setWsExecutionMode} />
            <RunModePicker value={wsRunMode} onChange={setWsRunMode} />
            <button type="button" onClick={() => setShowAdvanced((v) => !v)} className="inline-flex items-center gap-1 text-[11px] font-medium text-zinc-500 transition hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200">
              <ChevronDown className={`h-3.5 w-3.5 transition-transform ${showAdvanced ? "rotate-180" : ""}`} />{t("更多选项（隔离模式、简介）", "More options (isolation, description)")}
            </button>
            {showAdvanced && (
              <div className="lk-subcard space-y-3 p-3">
                <IsolationSelect value={wsIso} onChange={setWsIso} detailed />
                <Field label={t("简介", "Description")}><textarea rows={2} value={wsDesc} onChange={(e) => setWsDesc(e.target.value)} placeholder={t("可选描述", "Optional summary")} className="lk-input" /></Field>
              </div>
            )}
          </>
        )}
      </div>
    </ModalShell>
  );
}

export function WorkspaceCreateModal({ open, onClose, store }: { open: boolean; onClose: () => void; store: LokiroStore }) {
  return <WorkspaceFormModal mode="create" open={open} onClose={onClose} store={store} />;
}

export function WorkspaceSettingsModal({ workspace, onClose, store }: { workspace: Workspace | null; onClose: () => void; store: LokiroStore }) {
  return <WorkspaceFormModal mode="edit" open={Boolean(workspace)} workspace={workspace} onClose={onClose} store={store} />;
}
