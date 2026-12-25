import { useCallback, useEffect, useMemo, useState } from "react";
import { createPortal } from "react-dom";
import { AlertCircle, Check, ChevronRight, ChevronUp as ArrowUp, Cpu as HardDrive, Cpu as Server, Eye, Eye as EyeOff, Folder, Folder as FolderOpen, Folder as FolderSearch, Folder as Home, FolderGit2, GitBranch, Loader2, RefreshCw, Search, X } from "lucide-react";
import { lokiroApi } from "../../api/client";
import { useI18n } from "../../i18n";
import type { BackendMode } from "../../state/useLokiroStore";
import type { FsRootEntry, ListDirectoriesResponse } from "../../types";
import { buildPathBreadcrumbs, filterDirectoryEntries, resolvePickDirectoryError, resolvePickDirectoryResponse } from "../../utils/fsPicker";
import { normalizeWorkingPath, workingPathKey } from "../../utils/workspacePath";
import { ModalShell } from "./ModalShell";
import { EmptyState } from "./ui";

export interface WorkspacePathPickerProps {
  value: string;
  onChange: (nextPath: string) => void;
  backendMode: BackendMode;
  placeholder?: string;
  required?: boolean;
  autoFocus?: boolean;
  disabled?: boolean;
  listId?: string;
  dialogTitle?: string;
  inputClassName?: string;
  initialBrowsePath?: string;
  notify?: (kind: "info" | "success" | "error", text: string) => void;
}

const ROOT_ICONS: Record<FsRootEntry["kind"], typeof HardDrive> = { host: Server, home: Home, drive: HardDrive, root: HardDrive };
const GIT_PILL = "lk-badge rounded bg-emerald-500/10 px-1.5 py-0.5 text-[9px] font-semibold text-emerald-700 dark:bg-emerald-500/10 dark:text-emerald-300";
const AMBER_BOX = "rounded-xl border border-amber-200 bg-amber-50 text-amber-900 dark:border-amber-500/30 dark:bg-amber-500/10 dark:text-amber-200";

export function WorkspacePathPicker({
  value, onChange, backendMode, placeholder = "e.g. D:/workspace/lokiro",
  required, autoFocus, disabled, listId, dialogTitle, inputClassName, initialBrowsePath, notify,
}: WorkspacePathPickerProps) {
  const { t } = useI18n();
  const [pickingNative, setPickingNative] = useState(false);
  const [browserOpen, setBrowserOpen] = useState(false);
  const [listing, setListing] = useState<ListDirectoriesResponse | null>(null);
  const [loadingDir, setLoadingDir] = useState(false);
  const [dirError, setDirError] = useState<string | null>(null);
  const [fallbackNotice, setFallbackNotice] = useState<string | null>(null);
  const [showHidden, setShowHidden] = useState(false);
  const [filterQuery, setFilterQuery] = useState("");
  const isLive = backendMode === "live";

  const loadDirectory = useCallback(async (targetPath: string | undefined, hidden: boolean, allowFallback = false) => {
    if (!isLive) { setListing(null); setDirError(null); return; }
    setLoadingDir(true); setDirError(null);
    try {
      setListing(await lokiroApi.listDirectories({ path: targetPath?.trim() || undefined, show_hidden: hidden }));
    } catch (err) {
      const errMsg = err instanceof Error ? err.message : t("无法读取本地目录列表", "Failed to list local directories");
      if (allowFallback && targetPath?.trim()) {
        try {
          setListing(await lokiroApi.listDirectories({ show_hidden: hidden }));
          setFallbackNotice(t(`路径 "${targetPath.trim()}" 暂不可访问（${errMsg}），已定位到默认目录。`, `Path "${targetPath.trim()}" is not accessible (${errMsg}); opened default directory instead.`));
          return;
        } catch { /* surface original error */ }
      }
      setDirError(errMsg);
    } finally { setLoadingDir(false); }
  }, [isLive, t]);

  const navigateTo = (targetPath?: string) => { setFilterQuery(""); void loadDirectory(targetPath, showHidden, false); };

  const openEmbeddedBrowser = useCallback((reason?: string) => {
    setFallbackNotice(reason ?? null); setFilterQuery(""); setBrowserOpen(true);
    if (isLive) void loadDirectory(value.trim() || initialBrowsePath?.trim() || undefined, showHidden, true);
    else { setListing(null); setDirError(null); }
  }, [initialBrowsePath, isLive, loadDirectory, showHidden, value]);

  const handleNativePick = async () => {
    if (disabled || pickingNative) return;
    if (!isLive) {
      notify?.("info", t("演示模式下无法调用本地系统选夹，请先连接本地 Lokiro 服务或手动输入路径。", "Native folder picker requires a live local Lokiro server; type a path manually in Demo mode."));
      openEmbeddedBrowser(); return;
    }
    setPickingNative(true);
    const openFallback = (zh: string, en: string, reason?: string) => openEmbeddedBrowser(
      reason ? t(`${zh}（${reason}），已切换为内嵌目录浏览器。`, `${en} (${reason}); switched to embedded directory browser.`)
        : t(`${zh}，已切换为内嵌目录浏览器。`, `${en}; switched to embedded directory browser.`)
    );
    try {
      const res = await lokiroApi.pickDirectory({ initial_path: value.trim() || initialBrowsePath?.trim() || undefined, title: dialogTitle || t("选择项目目录", "Select Workspace Folder") });
      const outcome = resolvePickDirectoryResponse(res);
      if (outcome.action === "selected") onChange(outcome.path);
      else if (outcome.action === "fallback_browser") openFallback("系统选夹不可用", "Native folder picker unavailable", outcome.reason);
    } catch (err) {
      const outcome = resolvePickDirectoryError(err);
      if (outcome.action === "fallback_browser") openFallback("调用系统选夹失败", "Native picker request failed", outcome.reason);
    } finally { setPickingNative(false); }
  };

  useEffect(() => {
    if (!browserOpen) return;
    const onKeyDown = (e: KeyboardEvent) => { if (e.key === "Escape") { e.preventDefault(); e.stopImmediatePropagation(); setBrowserOpen(false); } };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [browserOpen]);

  const breadcrumbs = useMemo(() => (listing?.current_path ? buildPathBreadcrumbs(listing.current_path) : []), [listing?.current_path]);
  const filteredEntries = useMemo(() => (listing ? filterDirectoryEntries(listing.entries, filterQuery) : []), [filterQuery, listing]);
  const currentKey = useMemo(() => (listing?.current_path ? workingPathKey(listing.current_path) : ""), [listing?.current_path]);

  const handleToggleHidden = () => {
    const next = !showHidden;
    setShowHidden(next);
    if (isLive) void loadDirectory(listing?.current_path || value.trim() || initialBrowsePath || undefined, next, false);
  };
  const selectDir = (selectedPath: string) => { onChange(normalizeWorkingPath(selectedPath) || selectedPath); setBrowserOpen(false); };

  return (
    <>
      <div className="flex flex-wrap items-stretch gap-1.5 sm:flex-nowrap">
        <input required={required} autoFocus={autoFocus} disabled={disabled} list={listId} value={value} onChange={(e) => onChange(e.target.value)} placeholder={placeholder} className={inputClassName ?? "lk-input min-w-0 flex-1 py-2 font-mono disabled:opacity-55"} />
        <div className="flex shrink-0 items-center gap-1">
          <button type="button" disabled={disabled || pickingNative} onClick={() => void handleNativePick()} title={t("打开系统文件夹选择对话框（不可用时自动切换内嵌浏览）", "Open native OS folder picker (auto-falls back to embedded browser)")} className="lk-btn-secondary h-full whitespace-nowrap bg-zinc-50 px-2.5 text-[11px] hover:border-indigo-300 hover:bg-indigo-50 hover:text-indigo-700 dark:hover:border-indigo-500/30 dark:hover:bg-indigo-500/20 dark:hover:text-indigo-300">
            {pickingNative ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : <FolderOpen className="h-3.5 w-3.5" />}<span>{t("选择文件夹", "Pick Folder")}</span>
          </button>
          <button type="button" disabled={disabled} onClick={() => openEmbeddedBrowser()} title={t("在控制台内嵌目录浏览器中选择本地文件夹", "Browse local directories in embedded browser")} className="lk-btn-secondary h-full whitespace-nowrap px-2.5 text-[11px]">
            <FolderSearch className="h-3.5 w-3.5" /><span>{t("浏览目录", "Browse")}</span>
          </button>
        </div>
      </div>

      {browserOpen && typeof document !== "undefined" && createPortal(
        <div onClick={(e) => e.stopPropagation()}>
          <ModalShell
            onClose={() => setBrowserOpen(false)} maxWidthClass="max-w-2xl" icon={<FolderSearch className="h-4 w-4" />}
            title={dialogTitle || t("浏览并选择项目目录", "Browse & Select Project Directory")} subtitle={listing?.current_path}
            footer={isLive ? (
              <>
                <button type="button" onClick={() => setBrowserOpen(false)} className="lk-btn-ghost">{t("取消", "Cancel")}</button>
                <button type="button" disabled={loadingDir || !listing?.current_path} onClick={() => listing?.current_path && selectDir(listing.current_path)} className="lk-btn-primary">
                  <Check className="h-3.5 w-3.5" />{t("选择当前目录", "Select Current Directory")}
                </button>
              </>
            ) : (
              <button type="button" onClick={() => setBrowserOpen(false)} className="lk-btn-primary bg-zinc-900 hover:bg-zinc-800 dark:bg-zinc-100 dark:text-zinc-950 dark:hover:bg-zinc-200">{t("知道了", "Got it")}</button>
            )}
          >
            {!isLive ? (
              <div className={`${AMBER_BOX} flex items-start gap-2 p-4 text-xs`}>
                <AlertCircle className="mt-0.5 h-4 w-4 shrink-0 text-amber-600 dark:text-amber-400" />
                <div className="space-y-1">
                  <p className="font-semibold">{t("当前处于离线演示模式，无法浏览本机文件系统", "Local directory browsing is unavailable in Demo mode")}</p>
                  <p className="text-[11px] leading-relaxed opacity-90">{t("请启动本地 Lokiro 后端（lokiro serve）并在顶部状态栏重连后使用「选择文件夹」或「浏览目录」；演示模式下可直接手动输入任意模拟工作路径。", "Start your local Lokiro server (lokiro serve) and reconnect to use Pick Folder / Browse. In Demo mode, you can type any working path manually.")}</p>
                </div>
              </div>
            ) : (
              <div className="space-y-3 text-xs">
                {fallbackNotice && (
                  <div className={`${AMBER_BOX} lk-row-between flex-nowrap items-start rounded-lg px-3 py-2 text-[11px]`}>
                    <div className="flex items-start gap-1.5"><AlertCircle className="mt-0.5 lk-ico" /><span>{fallbackNotice}</span></div>
                    <button type="button" onClick={() => setFallbackNotice(null)} className="rounded p-0.5 opacity-70 hover:opacity-100" aria-label={t("关闭提示", "Dismiss notice")}><X className="h-3 w-3" /></button>
                  </div>
                )}

                {listing && listing.roots.length > 0 && (
                  <div className="flex flex-wrap items-center gap-1.5">
                    {listing.roots.map((root) => {
                      const active = currentKey === workingPathKey(root.path);
                      const Icon = ROOT_ICONS[root.kind] ?? HardDrive;
                      const label = root.kind === "host" ? t("宿主目录", "Host") : root.kind === "home" ? t("主目录", "Home") : root.label;
                      return (
                        <button key={`${root.kind}:${root.path}`} type="button" disabled={loadingDir} title={root.path} onClick={() => navigateTo(root.path)} className={`lk-btn-secondary px-2 py-1 text-[11px] ${active ? "border-indigo-400 bg-indigo-500/10 text-indigo-700 dark:border-indigo-500/30 dark:text-indigo-300" : ""}`}>
                          <Icon className="lk-ico-xs" /><span>{label}</span>
                        </button>
                      );
                    })}
                  </div>
                )}

                <div className="lk-subcard lk-row gap-1.5 px-2 py-1.5">
                  <button type="button" disabled={loadingDir || !listing?.parent_path} onClick={() => listing?.parent_path && navigateTo(listing.parent_path)} title={t("上级目录 (..)", "Parent directory (..)")} className="lk-btn-secondary h-6.5 shrink-0 rounded-md px-2 text-[11px]">
                    <ArrowUp className="h-3 w-3" /><span className="font-mono">..</span>
                  </button>
                  <div className="flex min-w-0 flex-1 items-center gap-0.5 overflow-x-auto py-0.5 lk-mono-xs">
                    {breadcrumbs.length > 0 ? breadcrumbs.map((seg, idx) => {
                      const isLast = idx === breadcrumbs.length - 1;
                      return (
                        <span key={seg.path} className="inline-flex shrink-0 items-center gap-0.5">
                          {idx > 0 && <ChevronRight className="h-3 w-3 text-zinc-400" />}
                          <button type="button" disabled={loadingDir || isLast} onClick={() => navigateTo(seg.path)} className={`rounded px-1.5 py-0.5 transition ${isLast ? "font-semibold lk-tx-strong" : "text-zinc-500 hover:bg-zinc-200 hover:text-zinc-900 dark:text-zinc-400 dark:hover:bg-zinc-800 dark:hover:text-zinc-100"}`}>{seg.label}</button>
                        </span>
                      );
                    }) : <span className="px-1 text-zinc-400">{loadingDir ? t("正在读取目录...", "Loading directory...") : "—"}</span>}
                  </div>
                  {listing?.is_git_repo && <span className={GIT_PILL} title={t("当前目录是一个 Git 仓库", "Current directory is a Git repository")}><GitBranch className="h-2.5 w-2.5" />Git</span>}
                  <button type="button" disabled={loadingDir} onClick={() => void loadDirectory(listing?.current_path || undefined, showHidden, false)} title={t("刷新当前目录", "Refresh directory")} aria-label={t("刷新当前目录", "Refresh directory")} className="lk-icon-btn h-6.5 w-6.5 shrink-0">
                    <RefreshCw className={`h-3.5 w-3.5 ${loadingDir ? "animate-spin" : ""}`} />
                  </button>
                </div>

                <div className="lk-row">
                  <div className="relative flex-1">
                    <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-zinc-400" />
                    <input value={filterQuery} onChange={(e) => setFilterQuery(e.target.value)} placeholder={t("筛选当前子目录...", "Filter subdirectories...")} className="lk-input pl-8 pr-7" />
                    {filterQuery && <button type="button" onClick={() => setFilterQuery("")} aria-label={t("清空筛选", "Clear filter")} className="absolute right-2 top-1/2 -translate-y-1/2 rounded p-0.5 text-zinc-400 hover:text-zinc-700 dark:hover:text-zinc-200"><X className="h-3 w-3" /></button>}
                  </div>
                  <button type="button" disabled={loadingDir} onClick={handleToggleHidden} className={`lk-btn-secondary shrink-0 px-2.5 text-[11px] ${showHidden ? "border-indigo-400 bg-indigo-500/10 text-indigo-700 dark:border-indigo-500/30 dark:text-indigo-300" : ""}`}>
                    {showHidden ? <Eye className="h-3.5 w-3.5" /> : <EyeOff className="h-3.5 w-3.5" />}<span>{t("显示隐藏目录", "Show hidden")}</span>
                  </button>
                </div>

                {dirError ? (
                  <div className="space-y-2 rounded-xl border border-rose-200 bg-rose-50 p-4 text-rose-800 dark:border-rose-500/30 dark:bg-rose-500/10 dark:text-rose-200">
                    <div className="flex items-start gap-2">
                      <AlertCircle className="mt-0.5 h-4 w-4 shrink-0" />
                      <div className="min-w-0 flex-1"><div className="font-semibold">{t("无法打开目录", "Unable to open directory")}</div><div className="mt-0.5 break-all lk-mono-xs opacity-90">{dirError}</div></div>
                    </div>
                    <button type="button" onClick={() => void loadDirectory(undefined, showHidden, false)} className="lk-btn-danger py-1 text-[11px]">{t("返回默认目录", "Go to default directory")}</button>
                  </div>
                ) : (
                  <div className="lk-panel max-h-72 overflow-y-auto">
                    {loadingDir && !listing ? (
                      <div className="flex items-center justify-center gap-2 py-10 text-zinc-400"><Loader2 className="h-4 w-4 animate-spin" /><span>{t("正在加载目录...", "Loading folders...")}</span></div>
                    ) : filteredEntries.length === 0 ? (
                      <EmptyState className="border-0 py-10" title={filterQuery.trim() ? t("没有匹配的子目录", "No matching subdirectories") : t("当前目录下没有可见子目录，可直接点击「选择当前目录」", "No visible subdirectories here — click Select Current Directory to use this folder")} />
                    ) : (
                      <div className="divide-y divide-zinc-100 dark:divide-zinc-900">
                        {filteredEntries.map((entry) => (
                          <div key={entry.path} className="group lk-row-between flex-nowrap px-3 py-2 transition hover:bg-zinc-50 dark:hover:bg-zinc-900">
                            <button type="button" disabled={loadingDir} onClick={() => navigateTo(entry.path)} className="lk-row min-w-0 flex-1 text-left">
                              {entry.is_git_repo ? <FolderGit2 className="h-4 w-4 shrink-0 text-emerald-600 dark:text-emerald-400" /> : <Folder className={`h-4 w-4 shrink-0 ${entry.is_hidden ? "text-zinc-400 opacity-70" : "text-indigo-500 dark:text-indigo-400"}`} />}
                              <span className={`truncate font-mono text-xs ${entry.is_hidden ? "text-zinc-400 dark:text-zinc-500" : "font-medium text-zinc-800 group-hover:text-indigo-700 dark:text-zinc-100 dark:group-hover:text-indigo-300"}`}>{entry.name}</span>
                              {entry.is_git_repo && <span className={GIT_PILL}><GitBranch className="h-2.5 w-2.5" />Git</span>}
                            </button>
                            <button type="button" onClick={() => selectDir(entry.path)} className="lk-btn-secondary shrink-0 rounded-md px-2 py-0.5 text-[10px] opacity-80 hover:border-indigo-400 hover:bg-indigo-50 hover:text-indigo-700 group-hover:opacity-100 dark:hover:border-indigo-500/30 dark:hover:bg-indigo-500/20 dark:hover:text-indigo-300">
                              {t("选用", "Select")}
                            </button>
                          </div>
                        ))}
                      </div>
                    )}
                  </div>
                )}
              </div>
            )}
          </ModalShell>
        </div>,
        document.body
      )}
    </>
  );
}
