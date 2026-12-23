import { useEffect, useMemo, useRef, useState } from "react";
import { Loader2, Play, Plus, Shield } from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import { MAX_CHILDREN_PER_PARENT, type PriorityLevel, type TaskNode, type TaskStatus } from "../../types";
import { buildTaskMap, shortId } from "../../utils/format";
import { compareTasksByPriority, matchesPriorityFilter } from "../../utils/taskPriority";
import { extractTaskSchedule } from "../../utils/taskSchedule";
import { resolveReadableTaskTitle } from "../../utils/taskTitle";
import { PriorityBadge } from "../shared/PriorityBadge";
import { TASK_STATUS_META, TaskPhasePill, type TaskPhasePillKind } from "../shared/StatusBadges";
import { TaskConversationBadge, type LiveActivityView } from "../shared/TaskConversationBadge";
import { ScheduleBadge } from "../shared/TaskScheduleEditor";
import { matchesTaskSearch, resolveParentPhase } from "./TaskTreeView";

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
  { id: "running", zh: "进行中", en: "In Progress", targetStatus: "running", matchStatuses: ["claimed", "running"] },
  { id: "in_review", zh: "待验收", en: "In Review", targetStatus: "in_review", matchStatuses: ["in_review"] },
  { id: "done", zh: "已完成", en: "Done", targetStatus: "done", matchStatuses: ["done"] },
  { id: "blocked", zh: "阻塞", en: "Blocked", targetStatus: "blocked", matchStatuses: ["blocked", "failed", "cancelled"] },
];

const STAGE_RING: Partial<Record<TaskPhasePillKind, string>> = {
  conflict_resolving: "border-amber-400/90 shadow-sm ring-2 ring-amber-500/20 dark:border-amber-500/75",
  merge_escalated: "border-rose-400/90 shadow-sm ring-2 ring-rose-500/20 dark:border-rose-500/70",
  merge_failed: "border-rose-400/90 shadow-sm ring-2 ring-rose-500/20 dark:border-rose-500/70",
  merging: "border-cyan-400/90 shadow-sm ring-2 ring-cyan-500/20 dark:border-cyan-500/70",
  optimizing: "border-sky-400/90 shadow-sm ring-2 ring-sky-500/20 dark:border-sky-500/70",
  decomposing: "border-violet-400/90 shadow-sm ring-2 ring-violet-500/20 dark:border-violet-500/70",
};

interface KanbanBoardProps {
  store: LokiroStore;
  searchQuery?: string;
  priorityFilter?: readonly PriorityLevel[];
  onCreateQuickTask: (status: TaskStatus) => void;
}

export function KanbanBoard({ store, searchQuery = "", priorityFilter = [], onCreateQuickTask }: KanbanBoardProps) {
  const { t, authorLabel, taskStatusLabel } = useI18n();
  const [draggingId, setDraggingId] = useState<string | null>(null);
  const [dragOverCol, setDragOverCol] = useState<string | null>(null);
  const [updatingTaskId, setUpdatingTaskId] = useState<string | null>(null);
  const [justMovedTaskId, setJustMovedTaskId] = useState<string | null>(null);
  const moveFeedbackTimerRef = useRef<number | null>(null);

  useEffect(() => () => {
    if (moveFeedbackTimerRef.current !== null) window.clearTimeout(moveFeedbackTimerRef.current);
  }, []);

  const normalizedQuery = searchQuery.trim().toLowerCase();
  const taskMap = useMemo(() => buildTaskMap(store.tasks), [store.tasks]);
  const childrenByParent = useMemo(() => {
    const map = new Map<string, Set<string>>();
    const add = (pid: string, cid: string) => {
      const child = taskMap.get(cid);
      if (!child || child.status === "cancelled") return;
      (map.get(pid) ?? (map.set(pid, new Set()), map.get(pid)!)).add(cid);
    };
    store.tasks.forEach((item) => { if (item.parent_task_id) add(item.parent_task_id, item.id); });
    store.edges.forEach((e) => add(e.from_task_id, e.to_task_id));
    return map;
  }, [store.tasks, store.edges, taskMap]);

  const moveTaskToColumn = async (task: TaskNode, col: KanbanColumnDef) => {
    if (col.matchStatuses.includes(task.status) || updatingTaskId === task.id) return;
    setUpdatingTaskId(task.id);
    try {
      await store.updateTask(task.id, { status: col.targetStatus, kanban_column: col.id, expected_version: task.version });
      setJustMovedTaskId(task.id);
      if (moveFeedbackTimerRef.current !== null) window.clearTimeout(moveFeedbackTimerRef.current);
      moveFeedbackTimerRef.current = window.setTimeout(() => setJustMovedTaskId(null), 900);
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
    const task = taskId ? taskMap.get(taskId) : undefined;
    if (task) await moveTaskToColumn(task, col);
  };

  const draggingTask = draggingId ? taskMap.get(draggingId) ?? null : null;

  return (
    <div className="flex h-full gap-4 overflow-x-auto p-5">
      {KANBAN_COLUMNS.map((col) => {
        const colTasks = store.tasks
          .filter(
            (item) =>
              col.matchStatuses.includes(item.status) &&
              matchesTaskSearch(item, normalizedQuery) &&
              matchesPriorityFilter(item, priorityFilter)
          )
          .sort(compareTasksByPriority);
        const isOver = dragOverCol === col.id;
        const canDropHere = isOver && Boolean(draggingTask && !col.matchStatuses.includes(draggingTask.status));
        const colTitle = t(col.zh, col.en);

        return (
          <div
            key={col.id}
            onDragOver={(e) => { e.preventDefault(); e.dataTransfer.dropEffect = "move"; setDragOverCol(col.id); }}
            onDragLeave={(e) => { if (!e.currentTarget.contains(e.relatedTarget as Node | null)) setDragOverCol(null); }}
            onDrop={(e) => void handleDrop(col, e)}
            className={`flex w-72 shrink-0 flex-col rounded-2xl transition ${
              canDropHere ? "bg-indigo-500/12 ring-2 ring-indigo-500/50" : isOver ? "bg-indigo-500/8 ring-1 ring-indigo-500/40" : "bg-zinc-100/70 dark:bg-zinc-900/40"
            }`}
          >
            <div className="lk-row-between px-3.5 py-3">
              <div className="lk-row">
                <span className={`h-2 w-2 rounded-full ${TASK_STATUS_META[col.targetStatus].dotClass}`} />
                <span className="text-xs font-semibold text-zinc-800 dark:text-zinc-200">{colTitle}</span>
                <span className="font-mono text-[11px] text-zinc-400">{colTasks.length}</span>
              </div>
              <button
                type="button"
                onClick={() => onCreateQuickTask(col.targetStatus)}
                title={t(`在「${colTitle}」新建任务`, `Add task to ${colTitle}`)}
                className="lk-icon-btn h-6 w-6 rounded-md"
              >
                <Plus className="h-3.5 w-3.5" />
              </button>
            </div>

            <div className="flex-1 space-y-2 overflow-y-auto px-2.5 pb-3">
              {canDropHere && (
                <div className="rounded-xl border-2 border-dashed border-indigo-400/80 bg-indigo-500/8 px-3 py-2 text-center text-[11px] font-medium text-indigo-700 dark:border-indigo-400/60 dark:text-indigo-300">
                  {t(`松开移至「${colTitle}」`, `Drop to move to ${colTitle}`)}
                </div>
              )}
              {colTasks.length === 0 && !canDropHere && (
                <div className="rounded-xl border border-dashed border-zinc-200/80 py-8 text-center text-[11px] text-zinc-400 dark:border-zinc-800">
                  {t("暂无", "Empty")}
                </div>
              )}

              {colTasks.map((task) => {
                const selected = store.selectedTaskId === task.id;
                const activity = store.taskActivityById[task.id] as LiveActivityView | undefined;
                const isDecomposing = Boolean(store.decomposingTaskIds[task.id]) || Boolean(activity?.phase === "decomposing" && activity.active);
                const isConvRunning = Boolean(activity?.active) || isDecomposing;
                const statusMeta = TASK_STATUS_META[task.status] ?? TASK_STATUS_META.backlog;
                const isHuman = (task.created_by_type ?? "human") === "human";
                const childIds = childrenByParent.get(task.id);
                const childCount = childIds?.size ?? 0;
                const doneChildCount = childIds ? Array.from(childIds).filter((cid) => taskMap.get(cid)?.status === "done").length : 0;
                const childConflicts = childIds ? store.worktreeConflicts.filter((c) => c.status !== "resolved" && childIds.has(c.incoming_task_id)) : [];
                const { stage: parentStage, mergeProgress } = resolveParentPhase({
                  isDecomposing, activity, childCount, doneChildCount, effectiveStatus: task.status, conflicts: childConflicts, includeMerged: false,
                });
                const requiresHumanConfirm = childCount === 0 || task.approval_policy === "on_complete" || task.approval_policy === "always";
                const isUpdating = updatingTaskId === task.id;
                const isResumeState = task.status === "failed" || task.status === "running" || task.status === "claimed";
                const resolved = resolveReadableTaskTitle(task);
                const taskSchedule = extractTaskSchedule(task, store.schedulesByTaskId);
                const metaSummary = [
                  `${authorLabel(task.created_by_type)}${isHuman ? ` ${childCount}/${MAX_CHILDREN_PER_PARENT}` : ""}`,
                  task.preferred_provider ? `${task.preferred_provider[0].toUpperCase()}${task.preferred_provider.slice(1)}` : null,
                ].filter(Boolean).join(" · ");

                const borderCls = justMovedTaskId === task.id
                  ? "border-emerald-400 shadow-sm ring-2 ring-emerald-500/25 dark:border-emerald-500/70"
                  : selected
                    ? "border-indigo-500 shadow-sm ring-2 ring-indigo-500/20"
                    : (parentStage && STAGE_RING[parentStage]) ||
                      (isConvRunning
                        ? "border-indigo-400/80 shadow-sm ring-1 ring-indigo-500/20 dark:border-indigo-500/60"
                        : "shadow-2xs hover:border-zinc-300 dark:hover:border-zinc-700");

                return (
                  <div
                    key={task.id}
                    role="button"
                    tabIndex={0}
                    aria-busy={isUpdating}
                    draggable={!isUpdating}
                    onDragStart={(e) => {
                      if (isUpdating) { e.preventDefault(); return; }
                      setDraggingId(task.id);
                      e.dataTransfer.effectAllowed = "move";
                      e.dataTransfer.setData("text/plain", task.id);
                    }}
                    onDragEnd={() => { setDraggingId(null); setDragOverCol(null); }}
                    onClick={() => store.setSelectedTaskId(task.id)}
                    onKeyDown={(e) => {
                      if (e.target === e.currentTarget && (e.key === "Enter" || e.key === " ")) {
                        e.preventDefault();
                        store.setSelectedTaskId(task.id);
                      }
                    }}
                    className={`lk-panel group cursor-pointer p-3 outline-none transition focus-visible:ring-2 focus-visible:ring-indigo-500/40 dark:bg-zinc-900 ${
                      draggingId === task.id ? "scale-[0.98] opacity-50" : ""
                    } ${isUpdating ? "opacity-70" : ""} ${borderCls}`}
                  >
                    <div className="flex items-start justify-between gap-2">
                      <span title={resolved.fullTitle} className="line-clamp-2 text-[13px] font-medium leading-snug text-zinc-900 dark:text-zinc-100">
                        {resolved.displayTitle}
                      </span>
                      <div className="flex shrink-0 items-center gap-1.5">
                        {isUpdating && (
                          <span className="lk-badge bg-indigo-500/12 px-1.5 text-indigo-700 dark:text-indigo-300">
                            <Loader2 className="h-2.5 w-2.5 animate-spin" />
                            {t("更新中", "Moving")}
                          </span>
                        )}
                        {!isUpdating && task.status !== col.targetStatus && (
                          <span className={`lk-badge px-1.5 ${statusMeta.badgeClass}`}>
                            <span className={`h-1.5 w-1.5 rounded-full ${statusMeta.dotClass}`} />
                            {taskStatusLabel(task.status, true)}
                          </span>
                        )}
                        <PriorityBadge task={task} compact />
                      </div>
                    </div>

                    {(parentStage || childCount > 0 || taskSchedule) && (
                      <div className="mt-1.5 flex flex-wrap items-center gap-1.5">
                        {taskSchedule && <ScheduleBadge schedule={taskSchedule} compact />}
                        {parentStage && <TaskPhasePill kind={parentStage} progress={mergeProgress} compact />}
                        {childCount > 0 && (
                          <span className="text-[10px] font-medium text-zinc-500 dark:text-zinc-400">
                            {t(`已完成 ${doneChildCount}/${childCount}`, `Done ${doneChildCount}/${childCount}`)}
                          </span>
                        )}
                      </div>
                    )}

                    {task.description && <p className="mt-1.5 line-clamp-1 lk-muted">{task.description}</p>}

                    {activity && (
                      <TaskConversationBadge
                        activity={activity}
                        taskStatus={task.status}
                        variant="compact"
                        onCopied={(convId) => store.notify("info", t(`已复制对话 ID ${shortId(convId)}`, `Copied conversation ID ${shortId(convId)}`))}
                      />
                    )}

                    <div className="mt-2 flex items-center justify-between gap-1.5 pt-0.5">
                      <div className="flex min-w-0 items-center gap-1.5 text-[10px] text-zinc-400">
                        <span className="truncate">{metaSummary}</span>
                        {requiresHumanConfirm && task.status !== "in_review" && (
                          <span title={t("需人工验收", "Requires human confirmation")} className="shrink-0 text-amber-500/85">
                            <Shield className="h-3 w-3" />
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
                          className="lk-pill bg-zinc-50 px-1.5 outline-none transition hover:border-zinc-300 focus:border-indigo-500 disabled:opacity-45 dark:bg-zinc-950"
                        >
                          {KANBAN_COLUMNS.map((opt) => (
                            <option key={opt.id} value={opt.id}>{t(opt.zh, opt.en)}</option>
                          ))}
                        </select>

                        <button
                          type="button"
                          title={isResumeState ? t("从此任务续跑（保留已完成进度与断点）", "Resume from this task (preserving checkpoints)") : t("从此任务开始运行", "Run from this task")}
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
