import { useState } from "react";
import { Columns3, GitFork, Play, Plus, X } from "lucide-react";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { AgentProvider, IsolationMode, TaskStatus } from "../../types";
import { DagCanvas } from "./DagCanvas";
import { KanbanBoard } from "./KanbanBoard";
import { TaskInspectorDrawer } from "./TaskInspectorDrawer";

interface BoardAndDagWorkbenchProps {
  store: LokiroStore;
}

export function BoardAndDagWorkbench({ store }: BoardAndDagWorkbenchProps) {
  const [viewMode, setViewMode] = useState<"dag" | "kanban">("dag");
  const [showCreateModal, setShowCreateModal] = useState(false);

  const [newTitle, setNewTitle] = useState("");
  const [newDesc, setNewDesc] = useState("");
  const [newStatus, setNewStatus] = useState<TaskStatus>("ready");
  const [newIso, setNewIso] = useState<IsolationMode>("git_worktree");
  const [newProvider, setNewProvider] = useState<AgentProvider | "">("codex");
  const [newWriteScope, setNewWriteScope] = useState("src/**");
  const [newRoleTag, setNewRoleTag] = useState("");

  const selectedTask =
    store.tasks.find((t) => t.id === store.selectedTaskId) ?? null;

  const readyOrRootEntryIds =
    store.tasks.filter((t) => t.status === "ready").map((t) => t.id).length > 0
      ? store.tasks.filter((t) => t.status === "ready").map((t) => t.id)
      : store.tasks.slice(0, 1).map((t) => t.id);

  const openQuickCreate = (status: TaskStatus = "ready") => {
    setNewStatus(status);
    setShowCreateModal(true);
  };

  const handleCreateTask = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!newTitle.trim()) return;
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
    setNewRoleTag("");
    store.setSelectedTaskId(created.id);
  };

  return (
    <div className="flex h-full flex-col overflow-hidden">
      {/* Sub-toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-slate-200 bg-white px-4 py-2 dark:border-slate-800 dark:bg-slate-950">
        <div className="flex items-center gap-2">
          <div className="inline-flex rounded-lg border border-slate-200 bg-slate-100 p-0.5 dark:border-slate-800 dark:bg-slate-900">
            <button
              type="button"
              onClick={() => setViewMode("dag")}
              className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 text-xs font-medium transition ${
                viewMode === "dag"
                  ? "bg-white text-slate-900 shadow-xs dark:bg-slate-800 dark:text-white"
                  : "text-slate-600 hover:text-slate-900 dark:text-slate-400 dark:hover:text-slate-200"
              }`}
            >
              <GitFork className="h-3.5 w-3.5" />
              DAG Graph
            </button>
            <button
              type="button"
              onClick={() => setViewMode("kanban")}
              className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 text-xs font-medium transition ${
                viewMode === "kanban"
                  ? "bg-white text-slate-900 shadow-xs dark:bg-slate-800 dark:text-white"
                  : "text-slate-600 hover:text-slate-900 dark:text-slate-400 dark:hover:text-slate-200"
              }`}
            >
              <Columns3 className="h-3.5 w-3.5" />
              Kanban Board
            </button>
          </div>

          <span className="text-xs text-slate-500 dark:text-slate-400">
            {store.tasks.length} tasks · {store.edges.length} edges
          </span>
        </div>

        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => openQuickCreate("ready")}
            className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-white px-2.5 py-1.5 text-xs font-medium text-slate-700 hover:bg-slate-50 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-200 dark:hover:bg-slate-800"
          >
            <Plus className="h-3.5 w-3.5" />
            New Task
          </button>
          <button
            type="button"
            disabled={readyOrRootEntryIds.length === 0}
            onClick={() => store.setCompileModalEntryIds(readyOrRootEntryIds)}
            className="inline-flex items-center gap-1.5 rounded-lg bg-indigo-600 px-3 py-1.5 text-xs font-semibold text-white shadow-xs transition hover:bg-indigo-500 disabled:opacity-40"
          >
            <Play className="h-3.5 w-3.5 fill-current" />
            Compile Ready Wave
          </button>
        </div>
      </div>

      {/* Main Canvas + Inspector Split */}
      <div className="flex flex-1 overflow-hidden">
        <div className="flex-1 overflow-hidden bg-slate-50 dark:bg-slate-950">
          {viewMode === "dag" ? (
            <DagCanvas store={store} onCreateQuickTask={() => openQuickCreate("ready")} />
          ) : (
            <KanbanBoard store={store} onCreateQuickTask={openQuickCreate} />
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

      {/* Create Task Modal */}
      {showCreateModal && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-slate-950/60 p-4 backdrop-blur-xs">
          <form
            onSubmit={handleCreateTask}
            className="w-full max-w-md rounded-xl border border-slate-200 bg-white p-5 shadow-2xl dark:border-slate-800 dark:bg-slate-900"
          >
            <div className="mb-4 flex items-center justify-between">
              <h3 className="text-sm font-semibold text-slate-900 dark:text-white">
                Create Task Node
              </h3>
              <button
                type="button"
                onClick={() => setShowCreateModal(false)}
                className="rounded p-1 text-slate-400 hover:bg-slate-100 dark:hover:bg-slate-800"
              >
                <X className="h-4 w-4" />
              </button>
            </div>
            <div className="space-y-3 text-xs">
              <div>
                <label className="mb-1 block font-medium text-slate-700 dark:text-slate-300">
                  Task Title
                </label>
                <input
                  required
                  value={newTitle}
                  onChange={(e) => setNewTitle(e.target.value)}
                  placeholder="e.g. Implement Wave Runner"
                  className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-slate-900 outline-none focus:border-indigo-500 dark:border-slate-700 dark:bg-slate-950 dark:text-white"
                />
              </div>
              <div>
                <label className="mb-1 block font-medium text-slate-700 dark:text-slate-300">
                  Description
                </label>
                <textarea
                  rows={2}
                  value={newDesc}
                  onChange={(e) => setNewDesc(e.target.value)}
                  placeholder="Task instructions and context hints..."
                  className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-slate-900 outline-none focus:border-indigo-500 dark:border-slate-700 dark:bg-slate-950 dark:text-white"
                />
              </div>
              <div className="grid grid-cols-2 gap-3">
                <div>
                  <label className="mb-1 block font-medium text-slate-700 dark:text-slate-300">
                    Initial Status
                  </label>
                  <select
                    value={newStatus}
                    onChange={(e) => setNewStatus(e.target.value as TaskStatus)}
                    className="w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 dark:border-slate-700 dark:bg-slate-950 dark:text-white"
                  >
                    <option value="backlog">Backlog</option>
                    <option value="ready">Ready</option>
                  </select>
                </div>
                <div>
                  <label className="mb-1 block font-medium text-slate-700 dark:text-slate-300">
                    Isolation Mode
                  </label>
                  <select
                    value={newIso}
                    onChange={(e) => setNewIso(e.target.value as IsolationMode)}
                    className="w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 dark:border-slate-700 dark:bg-slate-950 dark:text-white"
                  >
                    <option value="git_worktree">GitWorktree</option>
                    <option value="shared_lock">SharedLock</option>
                    <option value="read_only">ReadOnly</option>
                  </select>
                </div>
              </div>
              <div className="grid grid-cols-2 gap-3">
                <div>
                  <label className="mb-1 block font-medium text-slate-700 dark:text-slate-300">
                    Preferred Provider
                  </label>
                  <select
                    value={newProvider}
                    onChange={(e) => setNewProvider(e.target.value as AgentProvider | "")}
                    className="w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 dark:border-slate-700 dark:bg-slate-950 dark:text-white"
                  >
                    <option value="">Any</option>
                    <option value="antigravity">Antigravity</option>
                    <option value="codex">Codex</option>
                    <option value="gemini">Gemini</option>
                    <option value="mock">Mock</option>
                  </select>
                </div>
                <div>
                  <label className="mb-1 block font-medium text-slate-700 dark:text-slate-300">
                    Role Tag
                  </label>
                  <input
                    value={newRoleTag}
                    onChange={(e) => setNewRoleTag(e.target.value)}
                    placeholder="e.g. backend-dev"
                    className="w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 font-mono dark:border-slate-700 dark:bg-slate-950 dark:text-white"
                  />
                </div>
              </div>
              <div>
                <label className="mb-1 block font-medium text-slate-700 dark:text-slate-300">
                  Write Scope Globs (comma-separated)
                </label>
                <input
                  value={newWriteScope}
                  onChange={(e) => setNewWriteScope(e.target.value)}
                  placeholder="crates/lokiro-core/**, web/src/**"
                  className="w-full rounded-lg border border-slate-300 bg-white px-3 py-1.5 font-mono dark:border-slate-700 dark:bg-slate-950 dark:text-white"
                />
              </div>
            </div>
            <div className="mt-5 flex justify-end gap-2">
              <button
                type="button"
                onClick={() => setShowCreateModal(false)}
                className="rounded-lg border border-slate-200 px-3 py-1.5 text-xs font-medium dark:border-slate-700"
              >
                Cancel
              </button>
              <button
                type="submit"
                className="rounded-lg bg-indigo-600 px-3.5 py-1.5 text-xs font-semibold text-white hover:bg-indigo-500"
              >
                Create Task
              </button>
            </div>
          </form>
        </div>
      )}
    </div>
  );
}
