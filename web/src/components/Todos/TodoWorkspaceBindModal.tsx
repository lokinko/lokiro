import { useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import {
  AlertCircle,
  AlertTriangle,
  CheckCircle2,
  Folder,
  FolderPlus,
  Globe,
  Link2,
  Loader2,
  Unlink,
} from "lucide-react";
import { useI18n } from "../../i18n";
import type { BackendMode, LokiroStore } from "../../state/useLokiroStore";
import type {
  AntigravityProjectInfo,
  BindTodoWorkspaceRequest,
  BindTodoWorkspaceResponse,
  TodoItemWithWorkspace,
  Workspace,
  WorkspaceAntigravityBinding,
} from "../../types";
import {
  resolveTodoWorkspaceBindingView,
  resolveTodoWorkspaceId,
  resolveTodoWorkspacePathPreview,
  todoToWorkspaceSelection,
  todoWorkspaceSelectionToRequest,
  type TodoWorkspaceSelectionValue,
} from "../../utils/todoWorkspace";
import { normalizeWorkingPath } from "../../utils/workspacePath";
import { ModalShell } from "../shared/ModalShell";
import { TodoWorkspaceSelector } from "./TodoWorkspaceSelector";

export interface TodoWorkspaceBindModalProps {
  open: boolean;
  todo: TodoItemWithWorkspace | null;
  onClose: () => void;
  store?: LokiroStore;
  workspaces?: readonly Workspace[];
  activeWorkspaceId?: string | null;
  backendMode?: BackendMode;
  antigravityProjects?: readonly AntigravityProjectInfo[];
  hostAntigravityProjectId?: string | null;
  hostWorkspaceRoot?: string | null;
  antigravityWorkspaceBindings?: Readonly<Record<string, WorkspaceAntigravityBinding>>;
  onBind?: (todoId: string, req: BindTodoWorkspaceRequest) => Promise<BindTodoWorkspaceResponse | void>;
  onBound?: (res: BindTodoWorkspaceResponse) => void;
  notify?: (kind: "info" | "error" | "success", text: string) => void;
}

export function TodoWorkspaceBindModal({
  open,
  todo,
  onClose,
  store,
  workspaces,
  activeWorkspaceId,
  backendMode,
  antigravityProjects,
  hostAntigravityProjectId,
  hostWorkspaceRoot,
  antigravityWorkspaceBindings,
  onBind,
  onBound,
  notify,
}: TodoWorkspaceBindModalProps) {
  const { t } = useI18n();
  const [selection, setSelection] = useState<TodoWorkspaceSelectionValue>(() =>
    todoToWorkspaceSelection(todo)
  );
  const [submittingAction, setSubmittingAction] = useState<"submit" | "unbind" | null>(null);
  const [error, setError] = useState<string | null>(null);

  const effectiveWorkspaces = workspaces ?? store?.workspaces ?? [];
  const effectiveActiveWorkspaceId =
    activeWorkspaceId !== undefined ? activeWorkspaceId : store?.activeWorkspaceId ?? null;
  const effectiveBackendMode: BackendMode = backendMode ?? store?.backendMode ?? "offline-demo";
  const effectiveAntigravityProjects = antigravityProjects ?? store?.antigravityProjects ?? [];
  const effectiveHostProjectId =
    hostAntigravityProjectId !== undefined
      ? hostAntigravityProjectId
      : store?.hostAntigravityProjectId ?? null;
  const effectiveHostWorkspaceRoot =
    hostWorkspaceRoot !== undefined ? hostWorkspaceRoot : store?.hostWorkspaceRoot ?? null;
  const effectiveWorkspaceBindings =
    antigravityWorkspaceBindings ?? store?.antigravityWorkspaceBindings;
  const effectiveNotify = notify ?? store?.notify;
  const effectiveBindHandler = onBind ?? store?.bindTodoWorkspace;

  const storeRef = useRef(store);
  storeRef.current = store;
  const todoRef = useRef(todo);
  todoRef.current = todo;

  const todoId = todo?.id ?? null;
  const boundWorkspaceId = resolveTodoWorkspaceId(todo);

  const effectiveWorkspacesRef = useRef(effectiveWorkspaces);
  effectiveWorkspacesRef.current = effectiveWorkspaces;
  const effectiveActiveWorkspaceIdRef = useRef(effectiveActiveWorkspaceId);
  effectiveActiveWorkspaceIdRef.current = effectiveActiveWorkspaceId;

  // Initialize selection and reset error whenever modal opens or target todo / binding changes.
  // When opening the bind modal for an currently-unbound todo, default to the active/first workspace
  // (or local path mode if no workspaces exist yet) so binding takes one click.
  useEffect(() => {
    if (!open || !todoId) return;
    const initial = todoToWorkspaceSelection(todoRef.current);
    if (initial.mode === "unbound") {
      const wsList = effectiveWorkspacesRef.current;
      const activeId = effectiveActiveWorkspaceIdRef.current;
      const defaultWsId =
        (activeId && wsList.some((ws) => ws.id === activeId) ? activeId : wsList[0]?.id) ?? null;
      setSelection(
        defaultWsId
          ? { mode: "workspace", workspaceId: defaultWsId }
          : { mode: "path", workingPath: "" }
      );
    } else {
      setSelection(initial);
    }
    setError(null);
    setSubmittingAction(null);
    if (storeRef.current?.backendMode === "live") {
      void storeRef.current.refreshAntigravityProjects({ silent: true });
    }
  }, [open, todoId, boundWorkspaceId]);

  const currentBindingView = useMemo(
    () =>
      resolveTodoWorkspaceBindingView(todo, {
        workspaces: effectiveWorkspaces,
        projects: effectiveAntigravityProjects,
        hostProjectId: effectiveHostProjectId,
        hostWorkspaceRoot: effectiveHostWorkspaceRoot,
        workspaceBindingsById: effectiveWorkspaceBindings,
        activeWorkspaceId: effectiveActiveWorkspaceId,
      }),
    [
      todo,
      effectiveWorkspaces,
      effectiveAntigravityProjects,
      effectiveHostProjectId,
      effectiveHostWorkspaceRoot,
      effectiveWorkspaceBindings,
      effectiveActiveWorkspaceId,
    ]
  );

  const normalizedSelectedPath = useMemo(
    () => (selection.mode === "path" ? normalizeWorkingPath(selection.workingPath ?? "") : ""),
    [selection.mode, selection.workingPath]
  );

  const pathPreview = useMemo(() => {
    if (selection.mode !== "path" || !normalizedSelectedPath) return null;
    return resolveTodoWorkspacePathPreview(selection.workingPath ?? "", effectiveWorkspaces, {
      workspaceName: selection.workspaceName,
      antigravityProjectId: selection.antigravityProjectId,
      projects: effectiveAntigravityProjects,
      hostProjectId: effectiveHostProjectId,
      hostWorkspaceRoot: effectiveHostWorkspaceRoot,
    });
  }, [
    selection.mode,
    selection.workingPath,
    selection.workspaceName,
    selection.antigravityProjectId,
    normalizedSelectedPath,
    effectiveWorkspaces,
    effectiveAntigravityProjects,
    effectiveHostProjectId,
    effectiveHostWorkspaceRoot,
  ]);

  if (!open || !todo) return null;

  const submitting = submittingAction !== null;
  const isNewPathWorkspace =
    selection.mode === "path" && Boolean(normalizedSelectedPath) && !pathPreview?.existingWorkspace;

  const isSelectionValid =
    selection.mode === "unbound"
      ? true
      : selection.mode === "workspace"
      ? Boolean(selection.workspaceId?.trim())
      : Boolean(normalizedSelectedPath);

  const canSubmit = isSelectionValid && Boolean(effectiveBindHandler) && !submitting;

  const executeBind = async (req: BindTodoWorkspaceRequest, action: "submit" | "unbind") => {
    if (submitting) return;
    if (!effectiveBindHandler) {
      setError(t("未配置工作区绑定处理器。", "No workspace binding handler is configured."));
      return;
    }

    setSubmittingAction(action);
    setError(null);
    try {
      const res = await effectiveBindHandler(todo.id, req);
      if (res && typeof res === "object" && "todo" in res) {
        onBound?.(res);
      }
      onClose();
    } catch (err) {
      setError(
        err instanceof Error
          ? err.message
          : action === "unbind"
          ? t("解绑工作区失败", "Failed to unbind workspace")
          : t("保存工作区绑定失败", "Failed to save workspace binding")
      );
    } finally {
      setSubmittingAction(null);
    }
  };

  const handleSubmit = (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    if (!canSubmit) return;
    const req = todoWorkspaceSelectionToRequest(selection);
    void executeBind(req, "submit");
  };

  const handleQuickUnbind = () => {
    if (!currentBindingView.isBound || submitting) return;
    void executeBind({ workspace_id: null }, "unbind");
  };

  const submitLabel =
    selection.mode === "unbound"
      ? t("确认解绑", "Confirm Unbind")
      : isNewPathWorkspace
      ? t("创建工作区并绑定", "Create Workspace & Bind")
      : t("保存绑定", "Save Binding");

  return (
    <ModalShell
      onClose={() => {
        if (!submitting) onClose();
      }}
      maxWidthClass="max-w-xl"
      icon={<Link2 className="h-4 w-4" />}
      title={
        currentBindingView.isBound
          ? t("调整工作区绑定", "Manage Workspace Binding")
          : t("绑定工作区", "Bind Workspace")
      }
      subtitle={todo.title}
      onSubmit={handleSubmit}
      footer={
        <div className="flex w-full flex-wrap items-center justify-between gap-2">
          <div>
            {currentBindingView.isBound && (
              <button
                type="button"
                disabled={submitting || !effectiveBindHandler}
                onClick={handleQuickUnbind}
                className="lk-btn-danger"
              >
                {submittingAction === "unbind" ? (
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                ) : (
                  <Unlink className="h-3.5 w-3.5" />
                )}
                <span>{t("解绑工作区", "Unbind")}</span>
              </button>
            )}
          </div>

          <div className="ml-auto flex items-center gap-2">
            <button
              type="button"
              disabled={submitting}
              onClick={onClose}
              className="rounded-lg px-3 py-1.5 text-xs font-medium text-zinc-600 transition hover:bg-zinc-100 disabled:opacity-50 dark:text-zinc-400 dark:hover:bg-zinc-800"
            >
              {t("取消", "Cancel")}
            </button>

            <button
              type="submit"
              disabled={!canSubmit}
              className={`inline-flex items-center gap-1.5 rounded-lg px-3.5 py-1.5 text-xs font-medium text-white transition disabled:opacity-50 ${
                selection.mode === "unbound"
                  ? "bg-rose-600 hover:bg-rose-500"
                  : "bg-indigo-600 hover:bg-indigo-500"
              }`}
            >
              {submittingAction === "submit" ? (
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
              ) : selection.mode === "unbound" ? (
                <Unlink className="h-3.5 w-3.5" />
              ) : isNewPathWorkspace ? (
                <FolderPlus className="h-3.5 w-3.5" />
              ) : (
                <Link2 className="h-3.5 w-3.5" />
              )}
              <span>{submitLabel}</span>
            </button>
          </div>
        </div>
      }
    >
      <div className="space-y-4 text-xs">
        {/* Current binding summary banner */}
        {currentBindingView.isBound ? (
          <div className="space-y-1.5 rounded-xl border border-zinc-200/85 bg-zinc-50/80 p-3 dark:border-zinc-800 dark:bg-zinc-950/65">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <span className="text-[10px] font-semibold uppercase tracking-wider text-zinc-400 dark:text-zinc-500">
                {t("当前绑定状态", "Current Binding")}
              </span>
              <span
                className={`inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[10px] font-medium ${
                  currentBindingView.projectBindingStatus === "bound" ||
                  currentBindingView.projectBindingStatus === "host_matched"
                    ? "bg-emerald-500/12 text-emerald-700 dark:bg-emerald-500/20 dark:text-emerald-300"
                    : currentBindingView.projectBindingStatus === "mismatch"
                    ? "bg-amber-500/15 text-amber-700 dark:bg-amber-500/20 dark:text-amber-300"
                    : "bg-zinc-200/70 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-400"
                }`}
              >
                {currentBindingView.projectBindingStatus === "mismatch" ? (
                  <AlertTriangle className="h-2.5 w-2.5 shrink-0" />
                ) : currentBindingView.projectBindingStatus === "bound" ||
                  currentBindingView.projectBindingStatus === "host_matched" ? (
                  <CheckCircle2 className="h-2.5 w-2.5 shrink-0" />
                ) : (
                  <Link2 className="h-2.5 w-2.5 shrink-0 opacity-70" />
                )}
                <span>
                  {t(currentBindingView.statusLabelZh, currentBindingView.statusLabelEn)}
                </span>
              </span>
            </div>

            <div className="flex flex-wrap items-center gap-1.5">
              <span
                className={`h-2.5 w-2.5 shrink-0 rounded-full ${
                  currentBindingView.accent?.dotClass ?? "bg-indigo-500"
                }`}
              />
              <span className="font-semibold text-zinc-900 dark:text-zinc-100">
                {currentBindingView.workspaceName}
              </span>
              {currentBindingView.isActiveWorkspace && (
                <span className="inline-flex items-center rounded-md bg-indigo-500/12 px-1.5 py-0.25 text-[9px] font-semibold text-indigo-700 dark:bg-indigo-500/20 dark:text-indigo-300">
                  {t("当前", "Active")}
                </span>
              )}
              {currentBindingView.pathSummary && (
                <span
                  title={currentBindingView.normalizedRootPath ?? currentBindingView.rootPath ?? ""}
                  className="inline-flex min-w-0 max-w-full items-center gap-1 font-mono text-[10px] text-zinc-500 dark:text-zinc-400"
                >
                  <Folder className="h-3 w-3 shrink-0 opacity-65" />
                  <span className="truncate">{currentBindingView.pathSummary}</span>
                </span>
              )}
            </div>

            {currentBindingView.hasWarning && (
              <div className="flex items-start gap-1.5 rounded-lg border border-amber-200/80 bg-amber-50/75 px-2.5 py-1.5 text-[11px] text-amber-800 dark:border-amber-500/30 dark:bg-amber-950/30 dark:text-amber-200">
                <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-amber-600 dark:text-amber-400" />
                <span className="leading-snug">
                  {t(currentBindingView.warningZh ?? "", currentBindingView.warningEn ?? "")}
                </span>
              </div>
            )}
          </div>
        ) : (
          <div className="flex items-center gap-2.5 rounded-xl border border-zinc-200/85 bg-zinc-50/80 px-3 py-2.5 text-zinc-600 dark:border-zinc-800 dark:bg-zinc-950/65 dark:text-zinc-300">
            <span className="flex h-6 w-6 shrink-0 items-center justify-center rounded-lg bg-zinc-200/75 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300">
              <Globe className="h-3.5 w-3.5" />
            </span>
            <div className="min-w-0">
              <div className="font-semibold text-zinc-800 dark:text-zinc-100">
                {t("当前未绑定（全局事件）", "Currently unbound (Global Event)")}
              </div>
              <div className="text-[11px] text-zinc-500 dark:text-zinc-400">
                {t(
                  "可从下方选择已有工作区，或指定本地目录自动匹配/创建工作区。",
                  "Choose an existing workspace below, or pick a local directory to match or create one."
                )}
              </div>
            </div>
          </div>
        )}

        {/* Workspace Selector */}
        <TodoWorkspaceSelector
          value={selection}
          onChange={(next) => {
            setSelection(next);
            if (error) setError(null);
          }}
          workspaces={effectiveWorkspaces}
          activeWorkspaceId={effectiveActiveWorkspaceId}
          backendMode={effectiveBackendMode}
          antigravityProjects={effectiveAntigravityProjects}
          hostAntigravityProjectId={effectiveHostProjectId}
          hostWorkspaceRoot={effectiveHostWorkspaceRoot}
          antigravityWorkspaceBindings={effectiveWorkspaceBindings}
          notify={effectiveNotify}
          disabled={submitting}
        />

        {/* Inline submission error */}
        {error && (
          <div
            role="alert"
            className="flex items-start gap-2 rounded-xl border border-rose-200 bg-rose-50/80 px-3 py-2 text-[11px] text-rose-800 dark:border-rose-500/35 dark:bg-rose-950/35 dark:text-rose-200"
          >
            <AlertCircle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-rose-600 dark:text-rose-400" />
            <span className="min-w-0 flex-1 break-words leading-relaxed">{error}</span>
          </div>
        )}
      </div>
    </ModalShell>
  );
}
