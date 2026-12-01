import { useEffect, useMemo, useState } from "react";
import {
  ChevronDown,
  Columns3,
  HelpCircle,
  ListTree,
  Loader2,
  MessagesSquare,
  Network,
  Play,
  Plus,
  Search,
  Sparkles,
  X,
} from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { AgentProvider, IsolationMode, TaskStatus } from "../../types";
import { KanbanBoard } from "./KanbanBoard";
import { TaskInspectorDrawer } from "./TaskInspectorDrawer";
import { TaskTreeView } from "./TaskTreeView";

interface BoardAndDagWorkbenchProps {
  store: LokiroStore;
}

export function BoardAndDagWorkbench({ store }: BoardAndDagWorkbenchProps) {
  const { t } = useI18n();
  const [viewMode, setViewMode] = useState<"tree" | "outline" | "kanban">("tree");
  const [searchQuery, setSearchQuery] = useState("");
  const [showLegend, setShowLegend] = useState(false);
  const [treeAction, setTreeAction] = useState<{ kind: "expand" | "collapse"; seq: number } | null>(
    null
  );
  const [showCreateModal, setShowCreateModal] = useState(false);
  const [showMoreOptions, setShowMoreOptions] = useState(false);
  const [creatingTask, setCreatingTask] = useState(false);

  const [newTitle, setNewTitle] = useState("");
  const [newDesc, setNewDesc] = useState("");
  const [newStatus, setNewStatus] = useState<TaskStatus>("ready");
  const [newIso, setNewIso] = useState<IsolationMode>("git_worktree");
  const [newProvider, setNewProvider] = useState<AgentProvider | "">("antigravity");
  const [newWriteScope, setNewWriteScope] = useState("");
  const [newRoleTag, setNewRoleTag] = useState("");

  const selectedTask =
    store.tasks.find((task) => task.id === store.selectedTaskId) ?? null;

  const parallelDecomposableTaskIds = useMemo(() => {
    const parentsWithChildren = new Set<string>();
    for (const edge of store.edges) {
      parentsWithChildren.add(edge.from_task_id);
    }
    for (const task of store.tasks) {
      if (task.parent_task_id) {
        parentsWithChildren.add(task.parent_task_id);
      }
    }
    return store.tasks
      .filter(
        (task) =>
          task.status !== "cancelled" &&
          task.created_by_type === "human" &&
          !parentsWithChildren.has(task.id)
      )
      .map((task) => task.id);
  }, [store.edges, store.tasks]);

  const anyBatchDecomposing = parallelDecomposableTaskIds.some((id) => {
    const act = store.taskActivityById[id];
    return Boolean(store.decomposingTaskIds[id]) || Boolean(act?.phase === "decomposing" && act.active);
  });

  // Prefer top-level root tasks (no parent & no incoming edges) as workflow compilation entries
  const rootEntryIds = useMemo(() => {
    const nonCancelled = store.tasks.filter((task) => task.status !== "cancelled");
    if (nonCancelled.length === 0) return [];
    const hasParent = new Set<string>();
    for (const edge of store.edges) {
      hasParent.add(edge.to_task_id);
    }
    for (const task of nonCancelled) {
      if (task.parent_task_id) hasParent.add(task.id);
    }
    const roots = nonCancelled.filter((task) => !hasParent.has(task.id));
    if (roots.length > 0) return roots.map((task) => task.id);
    const ready = nonCancelled.filter((task) => task.status === "ready");
    return ready.length > 0 ? ready.map((task) => task.id) : [nonCancelled[0].id];
  }, [store.tasks, store.edges]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented) return;
      if (showCreateModal) {
        e.preventDefault();
        setShowCreateModal(false);
      } else if (showLegend) {
        e.preventDefault();
        setShowLegend(false);
      } else if (
        store.selectedTaskId &&
        !store.compileModalEntryIds &&
        !document.querySelector('[role="dialog"]')
      ) {
        e.preventDefault();
        store.setSelectedTaskId(null);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [showCreateModal, showLegend, store]);

  const openQuickCreate = (status: TaskStatus = "ready") => {
    setNewStatus(status);
    setShowMoreOptions(false);
    setShowCreateModal(true);
  };

  const handleCreateTask = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!newTitle.trim() || creatingTask) return;
    setCreatingTask(true);
    try {
      const created = await store.createTask({
        title: newTitle.trim(),
        description: newDesc.trim(),
        status: newStatus,
        kanban_column: newStatus,
        isolation_mode: newIso,
        preferred_provider: newProvider ? newProvider : null,
        write_scope: newWriteScope
          .split(",")
          .map((s) => s.trim())
          .filter(Boolean),
        metadata: newRoleTag.trim() ? { role_tag: newRoleTag.trim() } : {},
      });
      setShowCreateModal(false);
      setNewTitle("");
      setNewDesc("");
      setNewWriteScope("");
      setNewRoleTag("");
      store.setSelectedTaskId(created.id);
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("创建任务失败", "Failed to create task")
      );
    } finally {
      setCreatingTask(false);
    }
  };

  return (
    <div className="relative flex h-full flex-col overflow-hidden">
      {/* Unified Single Workspace Toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-zinc-200/80 bg-white/75 px-4 py-2 backdrop-blur-xs dark:border-zinc-800/80 dark:bg-zinc-950/75">
        <div className="flex flex-wrap items-center gap-2">
          <div className="inline-flex rounded-lg bg-zinc-100 p-0.5 dark:bg-zinc-900">
            <button
              type="button"
              onClick={() => setViewMode("tree")}
              className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 text-xs font-medium transition ${
                viewMode === "tree"
                  ? "bg-white text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-zinc-100"
                  : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
              }`}
            >
              <Network className="h-3.5 w-3.5" />
              {t("分支树", "Tree")}
            </button>
            <button
              type="button"
              onClick={() => setViewMode("outline")}
              className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 text-xs font-medium transition ${
                viewMode === "outline"
                  ? "bg-white text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-zinc-100"
                  : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
              }`}
            >
              <ListTree className="h-3.5 w-3.5" />
              {t("大纲", "Outline")}
            </button>
            <button
              type="button"
              onClick={() => setViewMode("kanban")}
              className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 text-xs font-medium transition ${
                viewMode === "kanban"
                  ? "bg-white text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-zinc-100"
                  : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
              }`}
            >
              <Columns3 className="h-3.5 w-3.5" />
              {t("看板", "Board")}
            </button>
            <button
              type="button"
              onClick={() => store.setActiveTab("sessions")}
              className="inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 text-xs font-medium text-indigo-600 transition hover:bg-indigo-500/10 dark:text-indigo-300 dark:hover:bg-indigo-500/20"
            >
              <MessagesSquare className="h-3.5 w-3.5" />
              {t("会话模式", "Sessions")}
            </button>
          </div>

          {viewMode !== "kanban" && (
            <div className="hidden items-center gap-0.5 sm:flex">
              <button
                type="button"
                onClick={() => setTreeAction((prev) => ({ kind: "expand", seq: (prev?.seq ?? 0) + 1 }))}
                className="rounded-md px-2 py-1 text-[11px] text-zinc-500 transition hover:bg-zinc-100 hover:text-zinc-900 dark:text-zinc-400 dark:hover:bg-zinc-900 dark:hover:text-zinc-100"
              >
                {t("展开", "Expand")}
              </button>
              <button
                type="button"
                onClick={() => setTreeAction((prev) => ({ kind: "collapse", seq: (prev?.seq ?? 0) + 1 }))}
                className="rounded-md px-2 py-1 text-[11px] text-zinc-500 transition hover:bg-zinc-100 hover:text-zinc-900 dark:text-zinc-400 dark:hover:bg-zinc-900 dark:hover:text-zinc-100"
              >
                {t("折叠", "Collapse")}
              </button>
            </div>
          )}

          <span className="hidden text-xs text-zinc-400 md:inline">
            {t(`${store.tasks.length} 个任务`, `${store.tasks.length} tasks`)}
          </span>
        </div>

        <div className="flex items-center gap-2">
          <div className="relative">
            <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3 w-3 -translate-y-1/2 text-zinc-400" />
            <input
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
              placeholder={t("筛选任务...", "Filter tasks...")}
              className="w-32 rounded-lg border border-zinc-200/80 bg-white py-1 pl-7 pr-6 text-xs text-zinc-800 outline-none transition focus:border-indigo-500 sm:w-44 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
            />
            {searchQuery && (
              <button
                type="button"
                aria-label={t("清空筛选", "Clear filter")}
                onClick={() => setSearchQuery("")}
                className="absolute right-1.5 top-1/2 -translate-y-1/2 rounded p-0.5 text-zinc-400 hover:text-zinc-700 dark:hover:text-zinc-200"
              >
                <X className="h-3 w-3" />
              </button>
            )}
          </div>

          {viewMode !== "kanban" && (
            <button
              type="button"
              onClick={() => setShowLegend((v) => !v)}
              title={t("图例说明", "Legend")}
              aria-label={t("图例说明", "Legend")}
              className={`inline-flex h-7 w-7 items-center justify-center rounded-lg transition ${
                showLegend
                  ? "bg-zinc-900 text-white dark:bg-zinc-100 dark:text-zinc-950"
                  : "text-zinc-400 hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-900"
              }`}
            >
              <HelpCircle className="h-3.5 w-3.5" />
            </button>
          )}

          {parallelDecomposableTaskIds.length >= 2 && (
            <button
              type="button"
              disabled={anyBatchDecomposing}
              onClick={() => {
                void store.decomposeTasksBatch(parallelDecomposableTaskIds, {
                  use_mock: false,
                });
              }}
              className="inline-flex items-center gap-1.5 rounded-lg border border-violet-300/80 bg-violet-500/10 px-2.5 py-1.5 text-xs font-medium text-violet-700 transition hover:bg-violet-500/20 disabled:opacity-50 dark:border-violet-500/40 dark:text-violet-200 dark:hover:bg-violet-500/25"
            >
              {anyBatchDecomposing ? (
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
              ) : (
                <Sparkles className="h-3.5 w-3.5" />
              )}
              <span className="hidden sm:inline">
                {anyBatchDecomposing
                  ? t("并行拆解中...", "Decomposing...")
                  : t(
                      `并行拆解 (${parallelDecomposableTaskIds.length})`,
                      `Parallel Decompose (${parallelDecomposableTaskIds.length})`
                    )}
              </span>
            </button>
          )}
          <button
            type="button"
            onClick={() => openQuickCreate("ready")}
            className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 text-xs font-medium text-zinc-700 transition hover:bg-zinc-50 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200 dark:hover:bg-zinc-800"
          >
            <Plus className="h-3.5 w-3.5" />
            <span className="hidden sm:inline">{t("新建任务", "New Task")}</span>
          </button>
          <button
            type="button"
            disabled={rootEntryIds.length === 0}
            onClick={() => store.setCompileModalEntryIds(rootEntryIds)}
            className="inline-flex items-center gap-1.5 rounded-lg bg-indigo-600 px-3 py-1.5 text-xs font-medium text-white shadow-xs transition hover:bg-indigo-500 disabled:opacity-40"
          >
            <Play className="h-3 w-3 fill-current" />
            {t("编译并运行", "Compile & Run")}
          </button>
        </div>
      </div>

      {/* Main Tree / Kanban + Inspector Split */}
      <div className="relative flex flex-1 overflow-hidden">
        <div className="min-w-0 flex-1 overflow-hidden bg-zinc-50 dark:bg-zinc-950">
          {viewMode !== "kanban" ? (
            <TaskTreeView
              store={store}
              orientation={viewMode === "outline" ? "outline" : "horizontal"}
              searchQuery={searchQuery}
              onClearSearch={() => setSearchQuery("")}
              treeAction={treeAction}
              showLegend={showLegend}
              onCloseLegend={() => setShowLegend(false)}
              onCreateRootTask={() => openQuickCreate("ready")}
            />
          ) : (
            <KanbanBoard
              store={store}
              searchQuery={searchQuery}
              onCreateQuickTask={openQuickCreate}
            />
          )}
        </div>

        {selectedTask && (
          <TaskInspectorDrawer
            store={store}
            task={selectedTask}
            onClose={() => store.setSelectedTaskId(null)}
          />
        )}
      </div>

      {/* Frictionless Create Task Modal */}
      {showCreateModal && (
        <div
          role="dialog"
          aria-modal="true"
          className="fixed inset-0 z-50 flex items-center justify-center bg-zinc-950/50 p-4 backdrop-blur-xs"
          onClick={() => setShowCreateModal(false)}
        >
          <form
            onClick={(e) => e.stopPropagation()}
            onSubmit={handleCreateTask}
            className="w-full max-w-md rounded-2xl border border-zinc-200 bg-white p-5 shadow-2xl dark:border-zinc-800 dark:bg-zinc-900"
          >
            <div className="mb-4 flex items-center justify-between">
              <h3 className="text-sm font-semibold text-zinc-900 dark:text-zinc-100">
                {t("新建任务", "New Task")}
              </h3>
              <button
                type="button"
                onClick={() => setShowCreateModal(false)}
                className="rounded-lg p-1 text-zinc-400 transition hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
              >
                <X className="h-4 w-4" />
              </button>
            </div>

            <div className="space-y-3.5 text-xs">
              <input
                required
                autoFocus
                value={newTitle}
                onChange={(e) => setNewTitle(e.target.value)}
                placeholder={t("任务标题...", "Task title...")}
                className="w-full rounded-lg border border-zinc-200 bg-white px-3 py-2 text-sm font-medium text-zinc-900 outline-none transition placeholder:font-normal placeholder:text-zinc-400 focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100"
              />

              <textarea
                rows={3}
                value={newDesc}
                onChange={(e) => setNewDesc(e.target.value)}
                placeholder={t("任务目标或说明（可选）...", "Add description or goals (optional)...")}
                className="w-full rounded-lg border border-zinc-200 bg-white px-3 py-2 text-xs text-zinc-900 outline-none transition placeholder:text-zinc-400 focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100"
              />

              <button
                type="button"
                onClick={() => setShowMoreOptions((v) => !v)}
                className="inline-flex items-center gap-1 text-[11px] font-medium text-zinc-500 transition hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
              >
                <ChevronDown
                  className={`h-3.5 w-3.5 transition-transform ${
                    showMoreOptions ? "rotate-180" : ""
                  }`}
                />
                {t("更多选项（状态、提供方、写入范围）", "More options (status, provider, scope)")}
              </button>

              {showMoreOptions && (
                <div className="space-y-3 rounded-xl border border-zinc-200/80 bg-zinc-50/70 p-3 dark:border-zinc-800 dark:bg-zinc-950/60">
                  <div className="grid grid-cols-2 gap-2.5">
                    <div>
                      <label className="mb-1 block font-medium text-zinc-600 dark:text-zinc-400">
                        {t("状态", "Status")}
                      </label>
                      <select
                        value={newStatus}
                        onChange={(e) => setNewStatus(e.target.value as TaskStatus)}
                        className="w-full rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
                      >
                        <option value="backlog">{t("待办", "Backlog")}</option>
                        <option value="ready">{t("就绪", "Ready")}</option>
                      </select>
                    </div>
                    <div>
                      <label className="mb-1 block font-medium text-zinc-600 dark:text-zinc-400">
                        {t("隔离模式", "Isolation")}
                      </label>
                      <select
                        value={newIso}
                        onChange={(e) => setNewIso(e.target.value as IsolationMode)}
                        className="w-full rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
                      >
                        <option value="git_worktree">{t("Git 工作树", "Git Worktree")}</option>
                        <option value="shared_lock">{t("共享文件锁", "Shared Lock")}</option>
                        <option value="read_only">{t("只读", "Read Only")}</option>
                      </select>
                    </div>
                  </div>
                  <div className="grid grid-cols-2 gap-2.5">
                    <div>
                      <label className="mb-1 block font-medium text-zinc-600 dark:text-zinc-400">
                        {t("提供方", "Provider")}
                      </label>
                      <select
                        value={newProvider}
                        onChange={(e) => setNewProvider(e.target.value as AgentProvider | "")}
                        className="w-full rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
                      >
                        <option value="">{t("任意", "Any")}</option>
                        <option value="antigravity">Antigravity</option>
                        <option value="codex">Codex</option>
                        <option value="gemini">Gemini</option>
                        <option value="claude">Claude</option>
                        <option value="mock">Mock</option>
                      </select>
                    </div>
                    <div>
                      <label className="mb-1 block font-medium text-zinc-600 dark:text-zinc-400">
                        {t("角色标签", "Role Tag")}
                      </label>
                      <input
                        value={newRoleTag}
                        onChange={(e) => setNewRoleTag(e.target.value)}
                        placeholder="e.g. backend-dev"
                        className="w-full rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 font-mono text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
                      />
                    </div>
                  </div>
                  <div>
                    <label className="mb-1 block font-medium text-zinc-600 dark:text-zinc-400">
                      {t("写入范围（留空不限）", "Write Scope (empty = unrestricted)")}
                    </label>
                    <input
                      value={newWriteScope}
                      onChange={(e) => setNewWriteScope(e.target.value)}
                      placeholder="crates/lokiro-core/**, web/src/**"
                      className="w-full rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 font-mono text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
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
                disabled={creatingTask || !newTitle.trim()}
                className="rounded-lg bg-indigo-600 px-3.5 py-1.5 text-xs font-medium text-white transition hover:bg-indigo-500 disabled:opacity-50"
              >
                {creatingTask ? t("创建中...", "Creating...") : t("创建任务", "Create Task")}
              </button>
            </div>
          </form>
        </div>
      )}
    </div>
  );
}
