import { useCallback, useEffect, useMemo, useState } from "react";
import { createPortal } from "react-dom";
import {
  AlertCircle, ArrowUp, Check, ChevronRight, Eye, EyeOff, Folder, FolderGit2, FolderOpen, FolderSearch, GitBranch, HardDrive, Home, Loader2, RefreshCw, Search, Server, X,
} from "lucide-react";
import { lokiroApi } from "../../api/client";
import { useI18n } from "../../i18n";
import type { BackendMode } from "../../state/useLokiroStore";
import type { FsRootEntry, ListDirectoriesResponse } from "../../types";
import {
  buildPathBreadcrumbs, filterDirectoryEntries, resolvePickDirectoryError, resolvePickDirectoryResponse,
} from "../../utils/fsPicker";
import { normalizeWorkingPath, workingPathKey } from "../../utils/workspacePath";
import { ModalShell } from "./ModalShell";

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

function RootKindIcon({ kind }: { kind: FsRootEntry["kind"] }) {
  if (kind === "host") return <Server className="h-3 w-3 shrink-0" />;
  if (kind === "home") return <Home className="h-3 w-3 shrink-0" />;
  return <HardDrive className="h-3 w-3 shrink-0" />;
}

export function WorkspacePathPicker({
  value,
  onChange,
  backendMode,
  placeholder = "e.g. D:/workspace/lokiro",
  required,
  autoFocus,
  disabled,
  listId,
  dialogTitle,
  inputClassName,
  initialBrowsePath,
  notify,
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

  const loadDirectory = useCallback(
    async (targetPath: string | undefined, hidden: boolean, allowDefaultFallback = false) => {
      if (!isLive) {
        setListing(null);
        setDirError(null);
        return;
      }
      setLoadingDir(true);
      setDirError(null);
      try {
        const res = await lokiroApi.listDirectories({
          path: targetPath?.trim() || undefined,
          show_hidden: hidden,
        });
        setListing(res);
      } catch (err) {
        const errMsg =
          err instanceof Error
            ? err.message
            : t("无法读取本地目录列表", "Failed to list local directories");
        if (allowDefaultFallback && targetPath?.trim()) {
          try {
            const fallback = await lokiroApi.listDirectories({ show_hidden: hidden });
            setListing(fallback);
            setFallbackNotice(
              t(
                `路径 "${targetPath.trim()}" 暂不可访问（${errMsg}），已定位到默认目录。`,
                `Path "${targetPath.trim()}" is not accessible (${errMsg}); opened default directory instead.`
              )
            );
            return;
          } catch {
            // Fall through and surface original error
          }
        }
        setDirError(errMsg);
      } finally {
        setLoadingDir(false);
      }
    },
    [isLive, t]
  );

  const openEmbeddedBrowser = useCallback(
    (reason?: string) => {
      setFallbackNotice(reason ?? null);
      setFilterQuery("");
      setBrowserOpen(true);
      if (isLive) {
        const startPath = value.trim() || initialBrowsePath?.trim() || undefined;
        void loadDirectory(startPath, showHidden, true);
      } else {
        setListing(null);
        setDirError(null);
      }
    },
    [initialBrowsePath, isLive, loadDirectory, showHidden, value]
  );

  const handleNativePick = async () => {
    if (disabled || pickingNative) return;
    if (!isLive) {
      notify?.(
        "info",
        t(
          "演示模式下无法调用本地系统选夹，请先连接本地 Lokiro 服务或手动输入路径。",
          "Native folder picker requires a live local Lokiro server; type a path manually in Demo mode."
        )
      );
      openEmbeddedBrowser();
      return;
    }

    setPickingNative(true);
    try {
      const res = await lokiroApi.pickDirectory({
        initial_path: value.trim() || initialBrowsePath?.trim() || undefined,
        title: dialogTitle || t("选择项目目录", "Select Workspace Folder"),
      });
      const outcome = resolvePickDirectoryResponse(res);
      if (outcome.action === "selected") {
        onChange(outcome.path);
      } else if (outcome.action === "fallback_browser") {
        openEmbeddedBrowser(
          outcome.reason
            ? t(
                `系统选夹不可用（${outcome.reason}），已切换为内嵌目录浏览器。`,
                `Native folder picker unavailable (${outcome.reason}); switched to embedded directory browser.`
              )
            : t(
                "当前环境不支持系统选夹弹窗，已切换为内嵌目录浏览器。",
                "Native folder picker is unavailable here; switched to embedded directory browser."
              )
        );
      }
    } catch (err) {
      const outcome = resolvePickDirectoryError(err);
      if (outcome.action === "fallback_browser") {
        openEmbeddedBrowser(
          outcome.reason
            ? t(
                `调用系统选夹失败（${outcome.reason}），已切换为内嵌目录浏览器。`,
                `Native picker request failed (${outcome.reason}); switched to embedded directory browser.`
              )
            : t(
                "调用系统选夹失败，已切换为内嵌目录浏览器。",
                "Native picker request failed; switched to embedded directory browser."
              )
        );
      }
    } finally {
      setPickingNative(false);
    }
  };

  // Capture-phase Escape so closing the directory browser never dismisses an outer modal
  useEffect(() => {
    if (!browserOpen) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopImmediatePropagation();
        setBrowserOpen(false);
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [browserOpen]);

  const breadcrumbs = useMemo(
    () => (listing?.current_path ? buildPathBreadcrumbs(listing.current_path) : []),
    [listing?.current_path]
  );

  const filteredEntries = useMemo(
    () => (listing ? filterDirectoryEntries(listing.entries, filterQuery) : []),
    [filterQuery, listing]
  );

  const currentKey = useMemo(
    () => (listing?.current_path ? workingPathKey(listing.current_path) : ""),
    [listing?.current_path]
  );

  const handleToggleHidden = () => {
    const nextHidden = !showHidden;
    setShowHidden(nextHidden);
    if (isLive) {
      void loadDirectory(listing?.current_path || value.trim() || initialBrowsePath || undefined, nextHidden, false);
    }
  };

  const handleSelectDirectory = (selectedPath: string) => {
    const normalized = normalizeWorkingPath(selectedPath) || selectedPath;
    onChange(normalized);
    setBrowserOpen(false);
  };

  const baseInputCls =
    inputClassName ??
    "w-full min-w-0 flex-1 rounded-lg border border-zinc-200 bg-white px-3 py-2 font-mono text-xs text-zinc-900 outline-none transition focus:border-indigo-500 disabled:opacity-55 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100";

  return (
    <>
      <div className="flex flex-wrap items-stretch gap-1.5 sm:flex-nowrap">
        <input
          required={required}
          autoFocus={autoFocus}
          disabled={disabled}
          list={listId}
          value={value}
          onChange={(e) => onChange(e.target.value)}
          placeholder={placeholder}
          className={baseInputCls}
        />

        <div className="flex shrink-0 items-center gap-1">
          <button
            type="button"
            disabled={disabled || pickingNative}
            onClick={() => void handleNativePick()}
            title={t(
              "打开系统文件夹选择对话框（不可用时自动切换内嵌浏览）",
              "Open native OS folder picker (auto-falls back to embedded browser)"
            )}
            className="inline-flex h-full items-center gap-1 whitespace-nowrap rounded-lg border border-zinc-200 bg-zinc-50 px-2.5 py-1.5 text-[11px] font-medium text-zinc-700 transition hover:border-indigo-300 hover:bg-indigo-50/70 hover:text-indigo-700 disabled:opacity-50 dark:border-zinc-700 dark:bg-zinc-900 dark:text-zinc-200 dark:hover:border-indigo-500/50 dark:hover:bg-indigo-500/10 dark:hover:text-indigo-300"
          >
            {pickingNative ? (
              <Loader2 className="h-3.5 w-3.5 animate-spin" />
            ) : (
              <FolderOpen className="h-3.5 w-3.5" />
            )}
            <span>{t("选择文件夹", "Pick Folder")}</span>
          </button>

          <button
            type="button"
            disabled={disabled}
            onClick={() => openEmbeddedBrowser()}
            title={t("在控制台内嵌目录浏览器中选择本地文件夹", "Browse local directories in embedded browser")}
            className="inline-flex h-full items-center gap-1 whitespace-nowrap rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 text-[11px] font-medium text-zinc-600 transition hover:bg-zinc-100 hover:text-zinc-900 disabled:opacity-50 dark:border-zinc-700 dark:bg-zinc-900 dark:text-zinc-300 dark:hover:bg-zinc-800 dark:hover:text-zinc-100"
          >
            <FolderSearch className="h-3.5 w-3.5" />
            <span>{t("浏览目录", "Browse")}</span>
          </button>
        </div>
      </div>

      {browserOpen &&
        typeof document !== "undefined" &&
        createPortal(
          <div onClick={(e) => e.stopPropagation()}>
            <ModalShell
              onClose={() => setBrowserOpen(false)}
              maxWidthClass="max-w-2xl"
              icon={<FolderSearch className="h-4 w-4" />}
              title={dialogTitle || t("浏览并选择项目目录", "Browse & Select Project Directory")}
              subtitle={listing?.current_path}
              footer={
                isLive ? (
                  <>
                    <button
                      type="button"
                      onClick={() => setBrowserOpen(false)}
                      className="rounded-lg px-3 py-1.5 text-xs font-medium text-zinc-600 transition hover:bg-zinc-100 dark:text-zinc-400 dark:hover:bg-zinc-800"
                    >
                      {t("取消", "Cancel")}
                    </button>
                    <button
                      type="button"
                      disabled={loadingDir || !listing?.current_path}
                      onClick={() => listing?.current_path && handleSelectDirectory(listing.current_path)}
                      className="inline-flex items-center gap-1.5 rounded-lg bg-indigo-600 px-3.5 py-1.5 text-xs font-medium text-white transition hover:bg-indigo-500 disabled:opacity-50"
                    >
                      <Check className="h-3.5 w-3.5" />
                      {t("选择当前目录", "Select Current Directory")}
                    </button>
                  </>
                ) : (
                  <button
                    type="button"
                    onClick={() => setBrowserOpen(false)}
                    className="rounded-lg bg-zinc-900 px-3.5 py-1.5 text-xs font-medium text-white transition hover:bg-zinc-800 dark:bg-zinc-100 dark:text-zinc-950 dark:hover:bg-zinc-200"
                  >
                    {t("知道了", "Got it")}
                  </button>
                )
              }
            >
              {!isLive ? (
                <div className="space-y-3 rounded-xl border border-amber-200/80 bg-amber-50/70 p-4 text-xs text-amber-900 dark:border-amber-500/30 dark:bg-amber-950/30 dark:text-amber-200">
                  <div className="flex items-start gap-2">
                    <AlertCircle className="mt-0.5 h-4 w-4 shrink-0 text-amber-600 dark:text-amber-400" />
                    <div className="space-y-1">
                      <p className="font-semibold">
                        {t("当前处于离线演示模式，无法浏览本机文件系统", "Local directory browsing is unavailable in Demo mode")}
                      </p>
                      <p className="text-[11px] leading-relaxed opacity-90">
                        {t(
                          "请启动本地 Lokiro 后端（lokiro serve）并在顶部状态栏重连后使用「选择文件夹」或「浏览目录」；演示模式下可直接手动输入任意模拟工作路径。",
                          "Start your local Lokiro server (lokiro serve) and reconnect to use Pick Folder / Browse. In Demo mode, you can type any working path manually."
                        )}
                      </p>
                    </div>
                  </div>
                </div>
              ) : (
                <div className="space-y-3 text-xs">
                  {fallbackNotice && (
                    <div className="flex items-start justify-between gap-2 rounded-lg border border-amber-200/80 bg-amber-50/70 px-3 py-2 text-[11px] text-amber-800 dark:border-amber-500/30 dark:bg-amber-950/30 dark:text-amber-200">
                      <div className="flex items-start gap-1.5">
                        <AlertCircle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
                        <span>{fallbackNotice}</span>
                      </div>
                      <button
                        type="button"
                        onClick={() => setFallbackNotice(null)}
                        className="rounded p-0.5 opacity-70 hover:opacity-100"
                        aria-label={t("关闭提示", "Dismiss notice")}
                      >
                        <X className="h-3 w-3" />
                      </button>
                    </div>
                  )}

                  {/* Quick-access roots */}
                  {listing && listing.roots.length > 0 && (
                    <div className="flex flex-wrap items-center gap-1.5">
                      {listing.roots.map((root) => {
                        const rootKey = workingPathKey(root.path);
                        const isRootActive = currentKey === rootKey;
                        const label =
                          root.kind === "host"
                            ? t("宿主目录", "Host")
                            : root.kind === "home"
                            ? t("主目录", "Home")
                            : root.label;
                        return (
                          <button
                            key={`${root.kind}:${root.path}`}
                            type="button"
                            disabled={loadingDir}
                            title={root.path}
                            onClick={() => {
                              setFilterQuery("");
                              void loadDirectory(root.path, showHidden, false);
                            }}
                            className={`inline-flex items-center gap-1 rounded-lg border px-2 py-1 text-[11px] font-medium transition ${
                              isRootActive
                                ? "border-indigo-400 bg-indigo-500/12 text-indigo-700 dark:border-indigo-500/60 dark:text-indigo-300"
                                : "border-zinc-200 bg-zinc-50 text-zinc-600 hover:border-zinc-300 hover:bg-zinc-100 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-300 dark:hover:bg-zinc-800"
                            }`}
                          >
                            <RootKindIcon kind={root.kind} />
                            <span>{label}</span>
                          </button>
                        );
                      })}
                    </div>
                  )}

                  {/* Breadcrumbs + Up + Refresh + Current Git indicator */}
                  <div className="flex items-center gap-1.5 rounded-xl border border-zinc-200/90 bg-zinc-50/80 px-2 py-1.5 dark:border-zinc-800 dark:bg-zinc-950/80">
                    <button
                      type="button"
                      disabled={loadingDir || !listing?.parent_path}
                      onClick={() => {
                        if (listing?.parent_path) {
                          setFilterQuery("");
                          void loadDirectory(listing.parent_path, showHidden, false);
                        }
                      }}
                      title={t("上级目录 (..)", "Parent directory (..)")}
                      className="inline-flex h-6.5 shrink-0 items-center gap-1 rounded-md border border-zinc-200 bg-white px-2 text-[11px] font-medium text-zinc-600 transition hover:bg-zinc-100 disabled:opacity-40 dark:border-zinc-700 dark:bg-zinc-900 dark:text-zinc-300 dark:hover:bg-zinc-800"
                    >
                      <ArrowUp className="h-3 w-3" />
                      <span className="font-mono">..</span>
                    </button>

                    <div className="flex min-w-0 flex-1 items-center gap-0.5 overflow-x-auto py-0.5 font-mono text-[11px]">
                      {breadcrumbs.length > 0 ? (
                        breadcrumbs.map((seg, idx) => {
                          const isLast = idx === breadcrumbs.length - 1;
                          return (
                            <span key={seg.path} className="inline-flex shrink-0 items-center gap-0.5">
                              {idx > 0 && <ChevronRight className="h-3 w-3 text-zinc-400" />}
                              <button
                                type="button"
                                disabled={loadingDir || isLast}
                                onClick={() => {
                                  setFilterQuery("");
                                  void loadDirectory(seg.path, showHidden, false);
                                }}
                                className={`rounded px-1.5 py-0.5 transition ${
                                  isLast
                                    ? "font-semibold text-zinc-900 dark:text-zinc-100"
                                    : "text-zinc-500 hover:bg-zinc-200/70 hover:text-zinc-900 dark:text-zinc-400 dark:hover:bg-zinc-800 dark:hover:text-zinc-100"
                                }`}
                              >
                                {seg.label}
                              </button>
                            </span>
                          );
                        })
                      ) : (
                        <span className="px-1 text-zinc-400">
                          {loadingDir ? t("正在读取目录...", "Loading directory...") : "—"}
                        </span>
                      )}
                    </div>

                    {listing?.is_git_repo && (
                      <span
                        className="inline-flex shrink-0 items-center gap-1 rounded-md bg-emerald-500/12 px-1.5 py-0.5 text-[10px] font-semibold text-emerald-700 dark:bg-emerald-500/20 dark:text-emerald-300"
                        title={t("当前目录是一个 Git 仓库", "Current directory is a Git repository")}
                      >
                        <GitBranch className="h-2.5 w-2.5" />
                        Git
                      </span>
                    )}

                    <button
                      type="button"
                      disabled={loadingDir}
                      onClick={() => void loadDirectory(listing?.current_path || undefined, showHidden, false)}
                      title={t("刷新当前目录", "Refresh directory")}
                      aria-label={t("刷新当前目录", "Refresh directory")}
                      className="inline-flex h-6.5 w-6.5 shrink-0 items-center justify-center rounded-md text-zinc-500 transition hover:bg-zinc-200/70 hover:text-zinc-900 disabled:opacity-40 dark:text-zinc-400 dark:hover:bg-zinc-800 dark:hover:text-zinc-100"
                    >
                      <RefreshCw className={`h-3.5 w-3.5 ${loadingDir ? "animate-spin" : ""}`} />
                    </button>
                  </div>

                  {/* Filter input & Show Hidden toggle */}
                  <div className="flex items-center gap-2">
                    <div className="relative flex-1">
                      <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-zinc-400" />
                      <input
                        value={filterQuery}
                        onChange={(e) => setFilterQuery(e.target.value)}
                        placeholder={t("筛选当前子目录...", "Filter subdirectories...")}
                        className="w-full rounded-lg border border-zinc-200 bg-white py-1.5 pl-8 pr-7 text-xs text-zinc-900 outline-none transition focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100"
                      />
                      {filterQuery && (
                        <button
                          type="button"
                          onClick={() => setFilterQuery("")}
                          aria-label={t("清空筛选", "Clear filter")}
                          className="absolute right-2 top-1/2 -translate-y-1/2 rounded p-0.5 text-zinc-400 hover:text-zinc-700 dark:hover:text-zinc-200"
                        >
                          <X className="h-3 w-3" />
                        </button>
                      )}
                    </div>

                    <button
                      type="button"
                      disabled={loadingDir}
                      onClick={handleToggleHidden}
                      className={`inline-flex shrink-0 items-center gap-1.5 rounded-lg border px-2.5 py-1.5 text-[11px] font-medium transition ${
                        showHidden
                          ? "border-indigo-400 bg-indigo-500/10 text-indigo-700 dark:border-indigo-500/60 dark:text-indigo-300"
                          : "border-zinc-200 bg-white text-zinc-600 hover:bg-zinc-50 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-400 dark:hover:bg-zinc-900"
                      }`}
                    >
                      {showHidden ? <Eye className="h-3.5 w-3.5" /> : <EyeOff className="h-3.5 w-3.5" />}
                      <span>{t("显示隐藏目录", "Show hidden")}</span>
                    </button>
                  </div>

                  {/* Directory listing body */}
                  {dirError ? (
                    <div className="space-y-2 rounded-xl border border-rose-200 bg-rose-50/70 p-4 text-rose-800 dark:border-rose-500/30 dark:bg-rose-950/30 dark:text-rose-200">
                      <div className="flex items-start gap-2">
                        <AlertCircle className="mt-0.5 h-4 w-4 shrink-0" />
                        <div className="min-w-0 flex-1">
                          <div className="font-semibold">{t("无法打开目录", "Unable to open directory")}</div>
                          <div className="mt-0.5 break-all font-mono text-[11px] opacity-90">{dirError}</div>
                        </div>
                      </div>
                      <button
                        type="button"
                        onClick={() => void loadDirectory(undefined, showHidden, false)}
                        className="rounded-lg border border-rose-300 bg-white px-2.5 py-1 text-[11px] font-medium text-rose-700 hover:bg-rose-50 dark:border-rose-500/40 dark:bg-zinc-900 dark:text-rose-300"
                      >
                        {t("返回默认目录", "Go to default directory")}
                      </button>
                    </div>
                  ) : (
                    <div className="max-h-72 overflow-y-auto rounded-xl border border-zinc-200/90 bg-white dark:border-zinc-800 dark:bg-zinc-950">
                      {loadingDir && !listing ? (
                        <div className="flex items-center justify-center gap-2 py-10 text-zinc-400">
                          <Loader2 className="h-4 w-4 animate-spin" />
                          <span>{t("正在加载目录...", "Loading folders...")}</span>
                        </div>
                      ) : filteredEntries.length === 0 ? (
                        <div className="py-10 text-center text-[11px] text-zinc-400">
                          {filterQuery.trim()
                            ? t("没有匹配的子目录", "No matching subdirectories")
                            : t("当前目录下没有可见子目录，可直接点击「选择当前目录」", "No visible subdirectories here — click Select Current Directory to use this folder")}
                        </div>
                      ) : (
                        <div className="divide-y divide-zinc-100 dark:divide-zinc-900">
                          {filteredEntries.map((entry) => (
                            <div
                              key={entry.path}
                              className="group flex items-center justify-between gap-2 px-3 py-2 transition hover:bg-zinc-50 dark:hover:bg-zinc-900/70"
                            >
                              <button
                                type="button"
                                disabled={loadingDir}
                                onClick={() => {
                                  setFilterQuery("");
                                  void loadDirectory(entry.path, showHidden, false);
                                }}
                                className="flex min-w-0 flex-1 items-center gap-2 text-left"
                              >
                                {entry.is_git_repo ? (
                                  <FolderGit2 className="h-4 w-4 shrink-0 text-emerald-600 dark:text-emerald-400" />
                                ) : (
                                  <Folder
                                    className={`h-4 w-4 shrink-0 ${
                                      entry.is_hidden
                                        ? "text-zinc-400 opacity-70"
                                        : "text-indigo-500/80 dark:text-indigo-400/80"
                                    }`}
                                  />
                                )}
                                <span
                                  className={`truncate font-mono text-xs ${
                                    entry.is_hidden
                                      ? "text-zinc-400 dark:text-zinc-500"
                                      : "font-medium text-zinc-800 group-hover:text-indigo-700 dark:text-zinc-100 dark:group-hover:text-indigo-300"
                                  }`}
                                >
                                  {entry.name}
                                </span>
                                {entry.is_git_repo && (
                                  <span className="inline-flex shrink-0 items-center gap-0.5 rounded bg-emerald-500/12 px-1.5 py-0.5 text-[9px] font-semibold text-emerald-700 dark:bg-emerald-500/20 dark:text-emerald-300">
                                    <GitBranch className="h-2.5 w-2.5" />
                                    Git
                                  </span>
                                )}
                              </button>

                              <button
                                type="button"
                                onClick={() => handleSelectDirectory(entry.path)}
                                className="shrink-0 rounded-md border border-zinc-200 bg-white px-2 py-0.5 text-[10px] font-medium text-zinc-600 opacity-80 transition hover:border-indigo-400 hover:bg-indigo-50 hover:text-indigo-700 group-hover:opacity-100 dark:border-zinc-700 dark:bg-zinc-900 dark:text-zinc-300 dark:hover:border-indigo-500/60 dark:hover:bg-indigo-500/15 dark:hover:text-indigo-300"
                              >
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
