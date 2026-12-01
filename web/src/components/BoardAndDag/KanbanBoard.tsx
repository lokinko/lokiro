import { useState } from "react";
import { Play, Plus, ShieldCheck } from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import { MAX_CHILDREN_PER_PARENT, type TaskNode, type TaskStatus } from "../../types";
import { resolveReadableTaskTitle } from "../../utils/taskTitle";
import {
  TASK_STATUS_META,
  TaskPhasePill,
  type TaskPhasePillKind,
} from "../shared/StatusBadges";
import {
  TaskConversationBadge,
  type LiveActivityView,
} from "../shared/TaskConversationBadge";

interface KanbanColumnDef {
  id: string;
  zh: string;
  en: string;
  targetStatus: TaskStatus;
  matchStatuses: TaskStatus[];
}

const KANBAN_COLUMNS: KanbanColumnDef[] = [
  { id: "backlog", zh: "待办", en: "Backlog", targetStatus: "backlog", matchStatuses: ["backlog"] },
  { id: "ready", zh: "就绪", en: "Ready", targetStatus: "ready", matchStatuses: ["ready"] },
  {
    id: "running",
    zh: "进行中",
    en: "In Progress",
    targetStatus: "running",
    matchStatuses: ["claimed", "running"],
  },
  {
    id: "in_review",
    zh: "待验收",
    en: "In Review",
    targetStatus: "in_review",
    matchStatuses: ["in_review"],
  },
  { id: "done", zh: "已完成", en: "Done", targetStatus: "done", matchStatuses: ["done"] },
  {
    id: "blocked",
    zh: "阻塞",
    en: "Blocked",
    targetStatus: "blocked",
    matchStatuses: ["blocked", "failed", "cancelled"],
  },
];

interface KanbanBoardProps {
  store: LokiroStore;
  searchQuery?: string;
  onCreateQuickTask: (status: TaskStatus) => void;
}

export function KanbanBoard({ store, searchQuery = "", onCreateQuickTask }: KanbanBoardProps) {
  const { t, authorLabel, taskStatusLabel } = useI18n();
  const [draggingId, setDraggingId] = useState<string | null>(null);
  const [dragOverCol, setDragOverCol] = useState<string | null>(null);

  const normalizedQuery = searchQuery.trim().toLowerCase();

  const handleDrop = async (col: KanbanColumnDef, e: React.DragEvent) => {
    e.preventDefault();
    setDragOverCol(null);
    const taskId = e.dataTransfer.getData("text/plain") || draggingId;
    setDraggingId(null);
    if (!taskId) return;

    const task = store.tasks.find((item) => item.id === taskId);
    if (!task) return;
    if (col.matchStatuses.includes(task.status)) return;

    try {
      await store.updateTask(task.id, {
        status: col.targetStatus,
        kanban_column: col.id,
        expected_version: task.version,
      });
    } catch {
      // updateTask already notifies the user on conflict or API error
    }
  };

  return (
    <div className="flex h-full gap-4 overflow-x-auto p-5">
      {KANBAN_COLUMNS.map((col) => {
        const colTasks = store.tasks
          .filter((item) => {
            if (!col.matchStatuses.includes(item.status)) return false;
            if (!normalizedQuery) return true;
            const resolved = resolveReadableTaskTitle(item);
            return (
              item.title.toLowerCase().includes(normalizedQuery) ||
              resolved.displayTitle.toLowerCase().includes(normalizedQuery) ||
              resolved.fullTitle.toLowerCase().includes(normalizedQuery) ||
              item.description.toLowerCase().includes(normalizedQuery) ||
              item.id.toLowerCase().includes(normalizedQuery)
            );
          })
          .sort((a, b) => b.priority - a.priority || a.title.localeCompare(b.title));

        const isOver = dragOverCol === col.id;
        const colTitle = t(col.zh, col.en);
        return (
          <div
            key={col.id}
            onDragOver={(e) => {
              e.preventDefault();
              setDragOverCol(col.id);
            }}
            onDragLeave={(e) => {
              if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
                setDragOverCol(null);
              }
            }}
            onDrop={(e) => void handleDrop(col, e)}
            className={`flex w-72 shrink-0 flex-col rounded-2xl transition ${
              isOver
                ? "bg-indigo-500/8 ring-1 ring-indigo-500/40"
                : "bg-zinc-100/70 dark:bg-zinc-900/40"
            }`}
          >
            {/* Column header */}
            <div className="flex items-center justify-between px-3.5 py-3">
              <div className="flex items-center gap-2">
                <span
                  className={`h-2 w-2 rounded-full ${TASK_STATUS_META[col.targetStatus].dotClass}`}
                />
                <span className="text-xs font-semibold text-zinc-800 dark:text-zinc-200">
                  {colTitle}
                </span>
                <span className="font-mono text-[11px] text-zinc-400">{colTasks.length}</span>
              </div>
              <button
                type="button"
                onClick={() => onCreateQuickTask(col.targetStatus)}
                title={t(`在「${colTitle}」新建任务`, `Add task to ${colTitle}`)}
                className="rounded-md p-1 text-zinc-400 transition hover:bg-zinc-200/70 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
              >
                <Plus className="h-3.5 w-3.5" />
              </button>
            </div>

            {/* Cards */}
            <div className="flex-1 space-y-2 overflow-y-auto px-2.5 pb-3">
              {colTasks.length === 0 && (
                <div className="rounded-xl border border-dashed border-zinc-200/80 py-8 text-center text-[11px] text-zinc-400 dark:border-zinc-800">
                  {t("暂无", "Empty")}
                </div>
              )}

              {colTasks.map((task: TaskNode) => {
                const selected = store.selectedTaskId === task.id;
                const activity = store.taskActivityById[task.id] as LiveActivityView | undefined;
                const isDecomposing =
                  Boolean(store.decomposingTaskIds[task.id]) ||
                  Boolean(activity?.phase === "decomposing" && activity.active);
                const isConvRunning = Boolean(activity?.active) || isDecomposing;
                const statusMeta = TASK_STATUS_META[task.status] ?? TASK_STATUS_META.backlog;
                const showDistinctStatus = task.status !== col.targetStatus;
                const isHuman = (task.created_by_type ?? "human") === "human";
                const nonCancelledChildIds = new Set<string>([
                  ...store.tasks
                    .filter((item) => item.parent_task_id === task.id && item.status !== "cancelled")
                    .map((item) => item.id),
                  ...store.edges
                    .filter(
                      (e) =>
                        e.from_task_id === task.id &&
                        store.tasks.some((item) => item.id === e.to_task_id && item.status !== "cancelled")
                    )
                    .map((e) => e.to_task_id),
                ]);
                const childCount = nonCancelledChildIds.size;
                const doneChildCount = Array.from(nonCancelledChildIds).filter(
                  (cid) => store.tasks.find((item) => item.id === cid)?.status === "done"
                ).length;
                const childConflicts = store.worktreeConflicts.filter(
                  (c) => c.status !== "resolved" && nonCancelledChildIds.has(c.incoming_task_id)
                );
                const parentStage: TaskPhasePillKind | null = (() => {
                  if (isDecomposing) return "decomposing";
                  if (
                    (activity?.phase === "optimizing" && activity.active) ||
                    (childCount > 0 && (task.status === "running" || task.status === "claimed"))
                  ) {
                    return "optimizing";
                  }
                  if (
                    childConflicts.some((c) => c.status === "resolving") ||
                    (activity?.phase === "merging" && activity.mergeStatus === "conflict_resolving")
                  ) {
                    return "conflict_resolving";
                  }
                  if (
                    childConflicts.some((c) => c.status === "escalated") ||
                    (activity?.phase === "merging" && activity.mergeStatus === "escalated")
                  ) {
                    return "merge_escalated";
                  }
                  if (
                    childConflicts.some((c) => c.status === "failed") ||
                    (activity?.phase === "merging" && activity.mergeStatus === "failed")
                  ) {
                    return "merge_failed";
                  }
                  if (activity?.phase === "merging" && (activity.active || activity.mergeStatus === "merging")) {
                    return "merging";
                  }
                  if (activity?.phase === "optimizing" && task.status === "done") {
                    return "optimized";
                  }
                  return null;
                })();
                const mergeProgress =
                  typeof activity?.mergedChildCount === "number" &&
                  typeof activity?.totalChildCount === "number" &&
                  activity.totalChildCount > 0
                    ? { done: activity.mergedChildCount, total: activity.totalChildCount }
                    : childCount > 0 && (parentStage === "merging" || parentStage === "conflict_resolving")
                    ? { done: doneChildCount, total: childCount }
                    : null;
                const requiresHumanConfirm =
                  childCount === 0 ||
                  task.approval_policy === "on_complete" ||
                  task.approval_policy === "always";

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
                    className={`group cursor-pointer rounded-xl border bg-white p-3 transition dark:bg-zinc-900 ${
                      selected
                        ? "border-indigo-500 shadow-sm ring-2 ring-indigo-500/20"
                        : parentStage === "conflict_resolving"
                        ? "border-amber-400/90 shadow-sm ring-2 ring-amber-500/20 dark:border-amber-500/75"
                        : parentStage === "merge_escalated" || parentStage === "merge_failed"
                        ? "border-rose-400/90 shadow-sm ring-2 ring-rose-500/20 dark:border-rose-500/70"
                        : parentStage === "merging"
                        ? "border-cyan-400/90 shadow-sm ring-2 ring-cyan-500/20 dark:border-cyan-500/70"
                        : parentStage === "optimizing"
                        ? "border-sky-400/90 shadow-sm ring-2 ring-sky-500/20 dark:border-sky-500/70"
                        : isDecomposing
                        ? "border-violet-400/90 shadow-sm ring-2 ring-violet-500/20 dark:border-violet-500/70"
                        : isConvRunning
                        ? "border-indigo-400/80 shadow-sm ring-1 ring-indigo-500/20 dark:border-indigo-500/60"
                        : "border-zinc-200/80 shadow-2xs hover:border-zinc-300 dark:border-zinc-800 dark:hover:border-zinc-700"
                    }`}
                  >
                    <div className="flex items-start justify-between gap-2">
                      {(() => {
                        const resolved = resolveReadableTaskTitle(task);
                        return (
                          <span
                            title={resolved.fullTitle}
                            className="line-clamp-2 text-[13px] font-medium leading-snug text-zinc-900 dark:text-zinc-100"
                          >
                            {resolved.displayTitle}
                          </span>
                        );
                      })()}
                      <div className="flex shrink-0 items-center gap-1.5">
                        {showDistinctStatus && (
                          <span
                            className={`inline-flex items-center gap-1 rounded-full px-1.5 py-0.5 text-[10px] font-medium ${statusMeta.badgeClass}`}
                          >
                            <span className={`h-1.5 w-1.5 rounded-full ${statusMeta.dotClass}`} />
                            {taskStatusLabel(task.status, true)}
                          </span>
                        )}
                        {task.priority > 0 && (
                          <span className="font-mono text-[10px] text-zinc-400">
                            P{task.priority}
                          </span>
                        )}
                      </div>
                    </div>

                    {(parentStage || childCount > 0) && (
                      <div className="mt-1.5 flex flex-wrap items-center gap-1.5">
                        {parentStage && (
                          <TaskPhasePill kind={parentStage} progress={mergeProgress} compact />
                        )}
                        {childCount > 0 && (
                          <span className="rounded-md bg-emerald-500/10 px-1.5 py-0.5 text-[10px] font-medium text-emerald-700 dark:text-emerald-300">
                            {t(`已完成 ${doneChildCount}/${childCount}`, `Done ${doneChildCount}/${childCount}`)}
                          </span>
                        )}
                      </div>
                    )}

                    {task.description && (
                      <p className="mt-1.5 line-clamp-2 text-[11px] leading-relaxed text-zinc-500 dark:text-zinc-400">
                        {task.description}
                      </p>
                    )}

                    {activity && (
                      <TaskConversationBadge
                        activity={activity}
                        taskStatus={task.status}
                        variant="compact"
                        onCopied={(convId) =>
                          store.notify(
                            "info",
                            t(`已复制对话 ID ${convId.slice(0, 8)}`, `Copied conversation ID ${convId.slice(0, 8)}`)
                          )
                        }
                      />
                    )}

                    <div className="mt-2.5 flex items-center justify-between gap-2 pt-1">
                      <div className="flex min-w-0 items-center gap-1.5 truncate text-[11px] text-zinc-400">
                        <span>
                          {authorLabel(task.created_by_type)}
                          {isHuman ? ` · ${nonCancelledChildIds.size}/${MAX_CHILDREN_PER_PARENT}` : ""}
                        </span>
                        {task.preferred_provider && (
                          <>
                            <span>·</span>
                            <span className="capitalize">{task.preferred_provider}</span>
                          </>
                        )}
                        {requiresHumanConfirm && (
                          <span title={t("需人工验收", "Requires human confirmation")} className="text-amber-500">
                            <ShieldCheck className="h-3 w-3" />
                          </span>
                        )}
                      </div>

                      <button
                        type="button"
                        title={t("从此任务开始运行", "Run from this task")}
                        onClick={(e) => {
                          e.stopPropagation();
                          store.setCompileModalEntryIds([task.id]);
                        }}
                        className={`inline-flex shrink-0 items-center gap-1 rounded-md px-2 py-0.5 text-[11px] font-medium transition ${
                          selected
                            ? "bg-indigo-600 text-white hover:bg-indigo-500"
                            : "text-zinc-500 hover:bg-indigo-600 hover:text-white focus-visible:opacity-100 sm:[@media(hover:hover)]:opacity-0 sm:group-hover:opacity-100"
                        }`}
                      >
                        <Play className="h-2.5 w-2.5 fill-current" />
                        {t("运行", "Run")}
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
