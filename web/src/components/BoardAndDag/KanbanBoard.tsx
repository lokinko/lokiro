import { useEffect, useRef, useState } from "react";
import { Loader2, Play, Plus, ShieldCheck } from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import { MAX_CHILDREN_PER_PARENT, type TaskNode, type TaskStatus } from "../../types";
import { resolveReadableTaskTitle } from "../../utils/taskTitle";
import { TASK_STATUS_META, TaskPhasePill, type TaskPhasePillKind } from "../shared/StatusBadges";
import { TaskConversationBadge, type LiveActivityView } from "../shared/TaskConversationBadge";

interface KanbanColumnDef { id: string; zh: string; en: string; targetStatus: TaskStatus; matchStatuses: TaskStatus[]; }

const KANBAN_COLUMNS: KanbanColumnDef[] = [
  { id: "backlog", zh: "待办", en: "Backlog", targetStatus: "backlog", matchStatuses: ["backlog"] }, { id: "ready", zh: "就绪", en: "Ready", targetStatus: "ready", matchStatuses: ["ready"] }, { id: "running", zh: "进行中", en: "In Progress", targetStatus: "running", matchStatuses: ["claimed", "running"] },
  { id: "in_review", zh: "待验收", en: "In Review", targetStatus: "in_review", matchStatuses: ["in_review"] }, { id: "done", zh: "已完成", en: "Done", targetStatus: "done", matchStatuses: ["done"] }, { id: "blocked", zh: "阻塞", en: "Blocked", targetStatus: "blocked", matchStatuses: ["blocked", "failed", "cancelled"] },
];

interface KanbanBoardProps { store: LokiroStore; searchQuery?: string; onCreateQuickTask: (status: TaskStatus) => void; }

export function KanbanBoard({ store, searchQuery = "", onCreateQuickTask }: KanbanBoardProps) {
  const { t, authorLabel, taskStatusLabel } = useI18n();
  const [draggingId, setDraggingId] = useState<string | null>(null);
  const [dragOverCol, setDragOverCol] = useState<string | null>(null);
  const [updatingTaskId, setUpdatingTaskId] = useState<string | null>(null);
  const [justMovedTaskId, setJustMovedTaskId] = useState<string | null>(null);
  const moveFeedbackTimerRef = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      if (moveFeedbackTimerRef.current !== null) {
        window.clearTimeout(moveFeedbackTimerRef.current);
      }
    };
  }, []);

  const normalizedQuery = searchQuery.trim().toLowerCase();

  const moveTaskToColumn = async (task: TaskNode, col: KanbanColumnDef) => {
    if (col.matchStatuses.includes(task.status)) return;
    if (updatingTaskId === task.id) return;

    setUpdatingTaskId(task.id);
    try {
      await store.updateTask(task.id, {
        status: col.targetStatus,
        kanban_column: col.id,
        expected_version: task.version,
      });
      setJustMovedTaskId(task.id);
      if (moveFeedbackTimerRef.current !== null) {
        window.clearTimeout(moveFeedbackTimerRef.current);
      }
      moveFeedbackTimerRef.current = window.setTimeout(() => {
        setJustMovedTaskId(null);
      }, 900);
    } catch {
      // updateTask already notifies the user on conflict or API error
    } finally {
      setUpdatingTaskId((cur) => (cur === task.id ? null : cur));
    }
  };

  const handleDrop = async (col: KanbanColumnDef, e: React.DragEvent) => {
    e.preventDefault();
    setDragOverCol(null);
    const taskId = e.dataTransfer.getData("text/plain") || draggingId;
    setDraggingId(null);
    if (!taskId) return;

    const task = store.tasks.find((item) => item.id === taskId);
    if (!task) return;
    await moveTaskToColumn(task, col);
  };

  const draggingTask = draggingId ? store.tasks.find((item) => item.id === draggingId) : null;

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
        const canDropHere = isOver && Boolean(draggingTask && !col.matchStatuses.includes(draggingTask.status));
        const colTitle = t(col.zh, col.en);
        return (
          <div
            key={col.id}
            onDragOver={(e) => { e.preventDefault(); e.dataTransfer.dropEffect = "move"; setDragOverCol(col.id); }}
            onDragLeave={(e) => { if (!e.currentTarget.contains(e.relatedTarget as Node | null)) { setDragOverCol(null); } }}
            onDrop={(e) => void handleDrop(col, e)}
            className={`flex w-72 shrink-0 flex-col rounded-2xl transition ${
              canDropHere
                ? "bg-indigo-500/12 ring-2 ring-indigo-500/50"
                : isOver
                ? "bg-indigo-500/8 ring-1 ring-indigo-500/40"
                : "bg-zinc-100/70 dark:bg-zinc-900/40"
            }`}
          >
            {/* Column header */}
            <div className="flex items-center justify-between px-3.5 py-3">
              <div className="flex items-center gap-2"><span className={`h-2 w-2 rounded-full ${TASK_STATUS_META[col.targetStatus].dotClass}`}/> <span className="text-xs font-semibold text-zinc-800 dark:text-zinc-200">{colTitle}</span> <span className="font-mono text-[11px] text-zinc-400">{colTasks.length}</span></div>
              <button type="button" onClick={() => onCreateQuickTask(col.targetStatus)} title={t(`在「${colTitle}」新建任务`, `Add task to ${colTitle}`)} className="rounded-md p-1 text-zinc-400 transition hover:bg-zinc-200/70 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200">
                <Plus className="h-3.5 w-3.5" />
              </button>
            </div>

            {/* Cards */}
            <div className="flex-1 space-y-2 overflow-y-auto px-2.5 pb-3">
              {canDropHere && (
                <div className="rounded-xl border-2 border-dashed border-indigo-400/80 bg-indigo-500/8 px-3 py-2 text-center text-[11px] font-medium text-indigo-700 dark:border-indigo-400/60 dark:text-indigo-300">
                  {t(`松开移至「${colTitle}」`, `Drop to move to ${colTitle}`)}
                </div>
              )}
              {colTasks.length === 0 && !canDropHere && ( <div className="rounded-xl border border-dashed border-zinc-200/80 py-8 text-center text-[11px] text-zinc-400 dark:border-zinc-800">{t("暂无", "Empty")}</div> )}

              {colTasks.map((task: TaskNode) => {
                const selected = store.selectedTaskId === task.id;
                const activity = store.taskActivityById[task.id] as LiveActivityView | undefined;
                const isDecomposing = Boolean(store.decomposingTaskIds[task.id]) ||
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
                    .filter((e) => e.from_task_id === task.id && store.tasks.some((item) => item.id === e.to_task_id && item.status !== "cancelled"))
                    .map((e) => e.to_task_id),
                ]);
                const childCount = nonCancelledChildIds.size;
                const doneChildCount = Array.from(nonCancelledChildIds).filter((cid) => store.tasks.find((item) => item.id === cid)?.status === "done").length;
                const childConflicts = store.worktreeConflicts.filter((c) => c.status !== "resolved" && nonCancelledChildIds.has(c.incoming_task_id));
                const parentStage: TaskPhasePillKind | null = (() => {
                  if (isDecomposing) return "decomposing";
                  if ((activity?.phase === "optimizing" && activity.active) || (childCount > 0 && (task.status === "running" || task.status === "claimed"))) { return "optimizing"; }
                  if (
                    childConflicts.some((c) => c.status === "resolving") ||
                    (activity?.phase === "merging" && activity.mergeStatus === "conflict_resolving")
                  ) { return "conflict_resolving"; }
                  if (childConflicts.some((c) => c.status === "escalated") || (activity?.phase === "merging" && activity.mergeStatus === "escalated")) { return "merge_escalated"; }
                  if (childConflicts.some((c) => c.status === "failed") || (activity?.phase === "merging" && activity.mergeStatus === "failed")) { return "merge_failed"; }
                  if (activity?.phase === "merging" && (activity.active || activity.mergeStatus === "merging")) { return "merging"; }
                  if (activity?.phase === "optimizing" && task.status === "done") { return "optimized"; }
                  return null;
                })();
                const mergeProgress = typeof activity?.mergedChildCount === "number" &&
                  typeof activity?.totalChildCount === "number" &&
                  activity.totalChildCount > 0 ? { done: activity.mergedChildCount, total: activity.totalChildCount } : childCount > 0 && (parentStage === "merging" || parentStage === "conflict_resolving") ? { done: doneChildCount, total: childCount } : null;
                const requiresHumanConfirm = childCount === 0 ||
                  task.approval_policy === "on_complete" ||
                  task.approval_policy === "always";
                const isUpdating = updatingTaskId === task.id;
                const isDragging = draggingId === task.id;
                const isJustMoved = justMovedTaskId === task.id;
                const isResumeState = task.status === "failed" || task.status === "running" || task.status === "claimed";
                const metaSummary = [
                  `${authorLabel(task.created_by_type)}${isHuman ? ` ${childCount}/${MAX_CHILDREN_PER_PARENT}` : ""}`,
                  task.preferred_provider
                    ? `${task.preferred_provider.charAt(0).toUpperCase()}${task.preferred_provider.slice(1)}`
                    : null,
                ]
                  .filter(Boolean)
                  .join(" · ");

                return (
                  <div
                    key={task.id}
                    role="button"
                    tabIndex={0}
                    aria-busy={isUpdating}
                    draggable={!isUpdating}
                    onDragStart={(e) => {
                      if (isUpdating) {
                        e.preventDefault();
                        return;
                      }
                      setDraggingId(task.id);
                      e.dataTransfer.effectAllowed = "move";
                      e.dataTransfer.setData("text/plain", task.id);
                    }}
                    onDragEnd={() => { setDraggingId(null); setDragOverCol(null); }}
                    onClick={() => store.setSelectedTaskId(task.id)}
                    onKeyDown={(e) => {
                      if (e.target !== e.currentTarget) return;
                      if (e.key === "Enter" || e.key === " ") {
                        e.preventDefault();
                        store.setSelectedTaskId(task.id);
                      }
                    }}
                    className={`group cursor-pointer rounded-xl border bg-white p-3 outline-none transition focus-visible:ring-2 focus-visible:ring-indigo-500/40 dark:bg-zinc-900 ${
                      isDragging ? "scale-[0.98] opacity-50" : ""
                    } ${isUpdating ? "opacity-70" : ""} ${
                      isJustMoved
                        ? "border-emerald-400 shadow-sm ring-2 ring-emerald-500/25 dark:border-emerald-500/70"
                        : selected ? "border-indigo-500 shadow-sm ring-2 ring-indigo-500/20" : parentStage === "conflict_resolving"
                        ? "border-amber-400/90 shadow-sm ring-2 ring-amber-500/20 dark:border-amber-500/75"
                        : parentStage === "merge_escalated" || parentStage === "merge_failed"
                        ? "border-rose-400/90 shadow-sm ring-2 ring-rose-500/20 dark:border-rose-500/70"
                        : parentStage === "merging" ? "border-cyan-400/90 shadow-sm ring-2 ring-cyan-500/20 dark:border-cyan-500/70" : parentStage === "optimizing"
                        ? "border-sky-400/90 shadow-sm ring-2 ring-sky-500/20 dark:border-sky-500/70"
                        : isDecomposing ? "border-violet-400/90 shadow-sm ring-2 ring-violet-500/20 dark:border-violet-500/70" : isConvRunning
                        ? "border-indigo-400/80 shadow-sm ring-1 ring-indigo-500/20 dark:border-indigo-500/60"
                        : "border-zinc-200/80 shadow-2xs hover:border-zinc-300 dark:border-zinc-800 dark:hover:border-zinc-700"
                    }`}
                  >
                    <div className="flex items-start justify-between gap-2">
                      {(() => {
                        const resolved = resolveReadableTaskTitle(task);
                        return (<span title={resolved.fullTitle} className="line-clamp-2 text-[13px] font-medium leading-snug text-zinc-900 dark:text-zinc-100">{resolved.displayTitle}</span>);
                      })()}
                      <div className="flex shrink-0 items-center gap-1.5">
                        {isUpdating && (
                          <span className="inline-flex items-center gap-1 rounded-full bg-indigo-500/12 px-1.5 py-0.5 text-[10px] font-medium text-indigo-700 dark:text-indigo-300">
                            <Loader2 className="h-2.5 w-2.5 animate-spin" />
                            {t("更新中", "Moving")}
                          </span>
                        )}
                        {!isUpdating && showDistinctStatus && (
                          <span className={`inline-flex items-center gap-1 rounded-full px-1.5 py-0.5 text-[10px] font-medium ${statusMeta.badgeClass}`}>
                            <span className={`h-1.5 w-1.5 rounded-full ${statusMeta.dotClass}`} />{taskStatusLabel(task.status, true)}</span>
                        )}
                        {task.priority > 0 && (<span className="font-mono text-[10px] text-zinc-400">P{task.priority}</span>)}
                      </div>
                    </div>

                    {(parentStage || childCount > 0) && (
                      <div className="mt-1.5 flex flex-wrap items-center gap-1.5">
                        {parentStage && (<TaskPhasePill kind={parentStage} progress={mergeProgress} compact />)}
                        {childCount > 0 && (
                          <span className="text-[10px] font-medium text-zinc-500 dark:text-zinc-400">
                            {t(`已完成 ${doneChildCount}/${childCount}`, `Done ${doneChildCount}/${childCount}`)}
                          </span>
                        )}
                      </div>
                    )}

                    {task.description && (<p className="mt-1.5 line-clamp-1 text-[11px] text-zinc-500 dark:text-zinc-400">{task.description}</p>)}

                    {activity && ( <TaskConversationBadge activity={activity} taskStatus={task.status} variant="compact" onCopied={(convId) => store.notify("info", t(`已复制对话 ID ${convId.slice(0, 8)}`, `Copied conversation ID ${convId.slice(0, 8)}`)) } /> )}

                    <div className="mt-2 flex items-center justify-between gap-1.5 pt-0.5">
                      <div className="flex min-w-0 items-center gap-1.5 text-[10px] text-zinc-400">
                        <span className="truncate">{metaSummary}</span>
                        {requiresHumanConfirm && task.status !== "in_review" && (
                          <span title={t("需人工验收", "Requires human confirmation")} className="shrink-0 text-amber-500/85">
                            <ShieldCheck className="h-3 w-3" />
                          </span>
                        )}
                      </div>

                      <div className="flex shrink-0 items-center gap-1">
                        <select
                          aria-label={t(`移动「${task.title}」到状态列`, `Move "${task.title}" to column`)}
                          title={t("快速切换状态列（支持键盘操作）", "Quick status column switch (keyboard accessible)")}
                          value={col.id}
                          disabled={isUpdating}
                          onClick={(e) => e.stopPropagation()}
                          onKeyDown={(e) => e.stopPropagation()}
                          onChange={(e) => {
                            const nextCol = KANBAN_COLUMNS.find((c) => c.id === e.target.value);
                            if (nextCol) void moveTaskToColumn(task, nextCol);
                          }}
                          className="rounded-md border border-zinc-200/80 bg-zinc-50 px-1.5 py-0.5 text-[10px] font-medium text-zinc-600 outline-none transition hover:border-zinc-300 hover:bg-white focus:border-indigo-500 focus:opacity-100 disabled:opacity-45 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-300 dark:hover:border-zinc-700"
                        >
                          {KANBAN_COLUMNS.map((opt) => (
                            <option key={opt.id} value={opt.id}>{t(opt.zh, opt.en)}</option>
                          ))}
                        </select>

                        <button
                          type="button"
                          title={
                            isResumeState
                              ? t("从此任务续跑（保留已完成进度与断点）", "Resume from this task (preserving checkpoints)")
                              : t("从此任务开始运行", "Run from this task")
                          }
                          onClick={(e) => { e.stopPropagation(); store.setCompileModalEntryIds([task.id]); }}
                          className={`inline-flex shrink-0 items-center gap-1 rounded-md px-2 py-0.5 text-[11px] font-medium transition ${
                            selected
                              ? "bg-indigo-600 text-white hover:bg-indigo-500"
                              : isResumeState
                              ? "bg-sky-500/10 text-sky-700 hover:bg-sky-600 hover:text-white dark:bg-sky-500/15 dark:text-sky-300"
                              : "text-zinc-500 hover:bg-indigo-600 hover:text-white focus-visible:opacity-100 sm:[@media(hover:hover)]:opacity-0 sm:group-hover:opacity-100 sm:group-focus-within:opacity-100 dark:text-zinc-400"
                          }`}
                        >
                          <Play className="h-2.5 w-2.5 fill-current" />
                          {isResumeState ? t("续跑", "Resume") : t("运行", "Run")}
                        </button>
                      </div>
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
