import { useState } from "react";
import { GripVertical, Play, Plus } from "lucide-react";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { TaskNode, TaskStatus } from "../../types";
import {
  IsolationBadge,
  ProviderBadge,
  TASK_STATUS_META,
  TaskStatusPill,
} from "../shared/StatusBadges";

interface KanbanColumnDef {
  id: string;
  title: string;
  targetStatus: TaskStatus;
  matchStatuses: TaskStatus[];
}

const KANBAN_COLUMNS: KanbanColumnDef[] = [
  { id: "backlog", title: "Draft / Backlog", targetStatus: "backlog", matchStatuses: ["backlog"] },
  { id: "ready", title: "Ready", targetStatus: "ready", matchStatuses: ["ready"] },
  {
    id: "running",
    title: "Running / Claimed",
    targetStatus: "running",
    matchStatuses: ["claimed", "running"],
  },
  {
    id: "in_review",
    title: "Awaiting Approval",
    targetStatus: "in_review",
    matchStatuses: ["in_review"],
  },
  { id: "done", title: "Completed", targetStatus: "done", matchStatuses: ["done"] },
  {
    id: "blocked",
    title: "Blocked / Failed",
    targetStatus: "blocked",
    matchStatuses: ["blocked", "failed", "cancelled"],
  },
];

interface KanbanBoardProps {
  store: LokiroStore;
  onCreateQuickTask: (status: TaskStatus) => void;
}

export function KanbanBoard({ store, onCreateQuickTask }: KanbanBoardProps) {
  const [draggingId, setDraggingId] = useState<string | null>(null);
  const [dragOverCol, setDragOverCol] = useState<string | null>(null);

  const handleDrop = async (col: KanbanColumnDef, e: React.DragEvent) => {
    e.preventDefault();
    setDragOverCol(null);
    const taskId = e.dataTransfer.getData("text/plain") || draggingId;
    setDraggingId(null);
    if (!taskId) return;

    const task = store.tasks.find((t) => t.id === taskId);
    if (!task) return;
    if (col.matchStatuses.includes(task.status)) return;

    await store.updateTask(task.id, {
      status: col.targetStatus,
      kanban_column: col.id,
      expected_version: task.version,
    });
  };

  return (
    <div className="flex h-full gap-3 overflow-x-auto p-4">
      {KANBAN_COLUMNS.map((col) => {
        const colTasks = store.tasks
          .filter((t) => col.matchStatuses.includes(t.status))
          .sort((a, b) => b.priority - a.priority || a.title.localeCompare(b.title));

        const isOver = dragOverCol === col.id;
        return (
          <div
            key={col.id}
            onDragOver={(e) => {
              e.preventDefault();
              setDragOverCol(col.id);
            }}
            onDragLeave={() => setDragOverCol(null)}
            onDrop={(e) => void handleDrop(col, e)}
            className={`flex w-72 shrink-0 flex-col rounded-xl border transition ${
              isOver
                ? "border-indigo-500 bg-indigo-50/50 dark:border-indigo-400 dark:bg-indigo-950/30"
                : "border-slate-200 bg-slate-50/80 dark:border-slate-800 dark:bg-slate-900/50"
            }`}
          >
            <div className="flex items-center justify-between border-b border-slate-200 px-3 py-2.5 dark:border-slate-800">
              <div className="flex items-center gap-2">
                <span
                  className={`h-2 w-2 rounded-full ${TASK_STATUS_META[col.targetStatus].dotClass}`}
                />
                <span className="text-xs font-semibold text-slate-800 dark:text-slate-100">
                  {col.title}
                </span>
                <span className="rounded-full bg-slate-200 px-1.5 py-0.2 font-mono text-[10px] font-medium text-slate-700 dark:bg-slate-800 dark:text-slate-300">
                  {colTasks.length}
                </span>
              </div>
              <button
                type="button"
                onClick={() => onCreateQuickTask(col.targetStatus)}
                title={`Add task to ${col.title}`}
                className="rounded p-1 text-slate-400 hover:bg-slate-200 hover:text-slate-700 dark:hover:bg-slate-800 dark:hover:text-slate-200"
              >
                <Plus className="h-3.5 w-3.5" />
              </button>
            </div>

            <div className="flex-1 space-y-2.5 overflow-y-auto p-2.5">
              {colTasks.length === 0 && (
                <div className="rounded-lg border border-dashed border-slate-300 p-4 text-center text-[11px] text-slate-400 dark:border-slate-800">
                  Drop task here
                </div>
              )}

              {colTasks.map((task: TaskNode) => {
                const selected = store.selectedTaskId === task.id;
                const roleTag = task.metadata?.role_tag ? String(task.metadata.role_tag) : null;
                return (
                  <div
                    key={task.id}
                    draggable
                    onDragStart={(e) => {
                      setDraggingId(task.id);
                      e.dataTransfer.setData("text/plain", task.id);
                    }}
                    onDragEnd={() => {
                      setDraggingId(null);
                      setDragOverCol(null);
                    }}
                    onClick={() => store.setSelectedTaskId(task.id)}
                    className={`group cursor-pointer rounded-lg border bg-white p-3 shadow-xs transition hover:shadow-md dark:bg-slate-900 ${
                      selected
                        ? "border-indigo-500 ring-2 ring-indigo-500/20"
                        : "border-slate-200 hover:border-slate-300 dark:border-slate-800 dark:hover:border-slate-700"
                    }`}
                  >
                    <div className="mb-1.5 flex items-start justify-between gap-2">
                      <div className="flex items-center gap-1.5">
                        <GripVertical className="h-3.5 w-3.5 shrink-0 cursor-grab text-slate-300 group-hover:text-slate-500 dark:text-slate-600" />
                        <span className="text-xs font-semibold leading-snug text-slate-900 dark:text-slate-100">
                          {task.title}
                        </span>
                      </div>
                      <span className="shrink-0 rounded bg-slate-100 px-1.5 py-0.5 font-mono text-[10px] text-slate-500 dark:bg-slate-800 dark:text-slate-400">
                        P{task.priority}
                      </span>
                    </div>

                    {task.description && (
                      <p className="mb-2 line-clamp-2 text-[11px] text-slate-600 dark:text-slate-400">
                        {task.description}
                      </p>
                    )}

                    <div className="mb-2 flex flex-wrap items-center gap-1">
                      <TaskStatusPill status={task.status} />
                      <IsolationBadge mode={task.isolation_mode} />
                      <ProviderBadge provider={task.preferred_provider} />
                      {roleTag && (
                        <span className="rounded bg-slate-100 px-1.5 py-0.5 font-mono text-[10px] text-slate-600 dark:bg-slate-800 dark:text-slate-300">
                          @{roleTag}
                        </span>
                      )}
                    </div>

                    {task.write_scope.length > 0 && (
                      <div className="mb-2 flex flex-wrap gap-1">
                        {task.write_scope.slice(0, 2).map((glob) => (
                          <span
                            key={glob}
                            className="max-w-full truncate rounded border border-slate-200 bg-slate-50 px-1.5 py-0.5 font-mono text-[10px] text-slate-600 dark:border-slate-700 dark:bg-slate-950 dark:text-slate-400"
                          >
                            {glob}
                          </span>
                        ))}
                        {task.write_scope.length > 2 && (
                          <span className="font-mono text-[10px] text-slate-400">
                            +{task.write_scope.length - 2}
                          </span>
                        )}
                      </div>
                    )}

                    <div className="flex items-center justify-between border-t border-slate-100 pt-2 dark:border-slate-800/80">
                      <span className="font-mono text-[10px] text-slate-400">
                        {task.assigned_agent_id ? `agent: ${task.assigned_agent_id}` : `v${task.version}`}
                      </span>
                      <button
                        type="button"
                        onClick={(e) => {
                          e.stopPropagation();
                          store.setCompileModalEntryIds([task.id]);
                        }}
                        className="inline-flex items-center gap-1 rounded-md bg-indigo-600/10 px-2 py-1 text-[11px] font-semibold text-indigo-600 transition hover:bg-indigo-600 hover:text-white dark:bg-indigo-500/15 dark:text-indigo-300 dark:hover:bg-indigo-500 dark:hover:text-white"
                      >
                        <Play className="h-3 w-3 fill-current" />
                        Compile &amp; Run from Here
                      </button>
                    </div>
                  </div>
                );
              })}
            </div>
          </div>
        );
      })}
    </div>
  );
}
