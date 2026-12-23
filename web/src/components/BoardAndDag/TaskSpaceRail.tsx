import { useMemo, useState } from "react";
import { ChevronRight, GitBranch, ListTree, Loader2, PanelLeftClose, PanelLeftOpen, Plus, Shield } from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import { getWorkspaceAccent } from "../../state/workspaceSync";
import type { PriorityLevel, TaskNode, TaskStatus } from "../../types";
import { buildTaskMap } from "../../utils/format";
import { PRIORITY_LEVELS, compareTasksByPriority, matchesPriorityFilter, resolveTaskPriorityLevel } from "../../utils/taskPriority";
import { extractTaskSchedule } from "../../utils/taskSchedule";
import { resolveReadableTaskTitle } from "../../utils/taskTitle";
import { PriorityBadge, PriorityFilterPills } from "../shared/PriorityBadge";
import { TASK_STATUS_META } from "../shared/StatusBadges";
import { ScheduleBadge } from "../shared/TaskScheduleEditor";
import { matchesTaskSearch } from "./TaskTreeView";

interface TaskSpaceRailProps {
  store: LokiroStore;
  collapsed: boolean;
  onToggleCollapse: () => void;
  onCreateTask: () => void;
  searchQuery?: string;
  onSearchChange?: (query: string) => void;
  priorityFilter?: readonly PriorityLevel[];
  onPriorityFilterChange?: (next: PriorityLevel[]) => void;
}

type TaskFilterBucket = "all" | "active" | "done";

const STATUS_SORT_RANK: Record<TaskStatus, number> = {
  running: 0, claimed: 1, in_review: 2, ready: 3, blocked: 4, backlog: 5, failed: 6, done: 7, cancelled: 8,
};

const isDoneStatus = (status: TaskStatus) => status === "done" || status === "cancelled";

function isTaskInBucket(status: TaskStatus, bucket: TaskFilterBucket): boolean {
  return bucket === "all" ? true : bucket === "done" ? isDoneStatus(status) : !isDoneStatus(status);
}

interface OrderedTaskItem {
  task: TaskNode;
  depth: number;
  childCount: number;
}

function buildOrderedTaskItems(tasks: readonly TaskNode[]): OrderedTaskItem[] {
  const byId = buildTaskMap(tasks);
  const childrenByParent = new Map<string, TaskNode[]>();
  const roots: TaskNode[] = [];

  for (const task of tasks) {
    if (task.parent_task_id && byId.has(task.parent_task_id) && task.parent_task_id !== task.id) {
      (childrenByParent.get(task.parent_task_id) ?? (childrenByParent.set(task.parent_task_id, []), childrenByParent.get(task.parent_task_id)!)).push(task);
    } else {
      roots.push(task);
    }
  }

  const sortByRank = (list: TaskNode[]) =>
    list.sort((a, b) => compareTasksByPriority(a, b) || (STATUS_SORT_RANK[a.status] ?? 99) - (STATUS_SORT_RANK[b.status] ?? 99));

  sortByRank(roots);
  childrenByParent.forEach(sortByRank);

  const ordered: OrderedTaskItem[] = [];
  const visited = new Set<string>();
  const visit = (task: TaskNode, depth: number) => {
    if (visited.has(task.id)) return;
    visited.add(task.id);
    const children = childrenByParent.get(task.id) ?? [];
    ordered.push({ task, depth, childCount: children.length });
    children.forEach((child) => visit(child, Math.min(depth + 1, 3)));
  };

  roots.forEach((root) => visit(root, 0));
  tasks.forEach((task) => visit(task, 0));
  return ordered;
}

export function TaskSpaceRail({
  store, collapsed, onToggleCollapse, onCreateTask, searchQuery = "", onSearchChange, priorityFilter: controlledPriorityFilter, onPriorityFilterChange,
}: TaskSpaceRailProps) {
  const { t, taskStatusLabel } = useI18n();
  const [statusBucket, setStatusBucket] = useState<TaskFilterBucket>("all");
  const [localPriorityFilter, setLocalPriorityFilter] = useState<PriorityLevel[]>([]);
  const priorityFilter = controlledPriorityFilter ?? localPriorityFilter;
  const setPriorityFilter = onPriorityFilterChange ?? setLocalPriorityFilter;
  const activeAccent = getWorkspaceAccent(store.activeWorkspace?.id ?? store.activeWorkspaceId);

  const pendingApprovalsByTaskId = useMemo(() => {
    const map: Record<string, number> = {};
    for (const appr of store.approvals) {
      if (appr.status === "pending" && appr.task_id) map[appr.task_id] = (map[appr.task_id] ?? 0) + 1;
    }
    return map;
  }, [store.approvals]);

  const orderedTasks = useMemo(() => buildOrderedTaskItems(store.tasks), [store.tasks]);

  const priorityCounts = useMemo(() => {
    const counts: Record<PriorityLevel, number> = { P0: 0, P1: 0, P2: 0, P3: 0 };
    for (const task of store.tasks) {
      counts[resolveTaskPriorityLevel(task)] += 1;
    }
    return counts;
  }, [store.tasks]);

  const filteredItems = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    const hasPriority = priorityFilter.length > 0;
    if (!q && statusBucket === "all" && !hasPriority) return orderedTasks;
    const matchingIds = new Set<string>();
    const parentById = new Map(store.tasks.map((item) => [item.id, item.parent_task_id ?? null]));

    for (const { task } of orderedTasks) {
      if (
        !isTaskInBucket(task.status, statusBucket) ||
        !matchesTaskSearch(task, q) ||
        !matchesPriorityFilter(task, priorityFilter)
      ) {
        continue;
      }
      matchingIds.add(task.id);
      const guard = new Set<string>();
      for (let cur = task.parent_task_id ?? null; cur && !guard.has(cur); cur = parentById.get(cur) ?? null) {
        guard.add(cur);
        matchingIds.add(cur);
      }
    }
    return orderedTasks.filter((item) => matchingIds.has(item.task.id));
  }, [orderedTasks, store.tasks, statusBucket, searchQuery, priorityFilter]);

  const counts = useMemo(() => {
    const done = store.tasks.filter((task) => isDoneStatus(task.status)).length;
    return { all: store.tasks.length, active: store.tasks.length - done, done };
  }, [store.tasks]);

  const railBg = "hidden shrink-0 flex-col border-r border-zinc-200/80 bg-white/80 dark:border-zinc-800/80 dark:bg-zinc-950/80 lg:flex";

  return (
    <>
      <div className="flex shrink-0 items-center gap-1.5 border-b border-zinc-200/80 bg-white/85 px-3 py-1.5 backdrop-blur-xs lg:hidden dark:border-zinc-800/80 dark:bg-zinc-950/85">
        <div className="flex shrink-0 items-center gap-1 lk-muted font-medium">
          <ListTree className="h-3.5 w-3.5" />
          <span className="hidden sm:inline">{t("任务", "Tasks")}</span>
          <span className="rounded bg-zinc-100 px-1 font-mono text-[10px] text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400">
            {store.tasks.length}
          </span>
        </div>

        <div className="flex min-w-0 flex-1 items-center gap-1.5 overflow-x-auto py-0.5">
          {orderedTasks.map(({ task }) => {
            const isSelected = task.id === store.selectedTaskId;
            const meta = TASK_STATUS_META[task.status] ?? TASK_STATUS_META.backlog;
            const readable = resolveReadableTaskTitle(task);
            const pendingCount = pendingApprovalsByTaskId[task.id] ?? 0;
            return (
              <button
                key={task.id}
                type="button"
                aria-current={isSelected ? "true" : undefined}
                title={`${readable.fullTitle}\n${taskStatusLabel(task.status)}`}
                onClick={() => store.setSelectedTaskId(task.id)}
                className={`inline-flex shrink-0 items-center gap-1.5 rounded-lg border px-2 py-1 text-xs transition ${
                  isSelected
                    ? `${activeAccent.activeCardClass} font-semibold text-zinc-900 shadow-2xs dark:text-zinc-100`
                    : "border-zinc-200/70 bg-white/70 font-medium text-zinc-600 hover:bg-zinc-100 hover:text-zinc-900 dark:border-zinc-800 dark:bg-zinc-900/50 dark:text-zinc-300 dark:hover:bg-zinc-900 dark:hover:text-zinc-100"
                }`}
              >
                <span className={`h-2 w-2 shrink-0 rounded-full ${meta.dotClass}`} />
                <PriorityBadge task={task} compact />
                <span className="max-w-[140px] truncate">{readable.displayTitle}</span>
                {pendingCount > 0 && (
                  <span className="lk-badge bg-violet-500/15 px-1.5 font-mono font-semibold text-violet-700 dark:bg-violet-500/25 dark:text-violet-300">
                    {pendingCount}
                  </span>
                )}
              </button>
            );
          })}
          {orderedTasks.length === 0 && (
            <span className="text-[11px] text-zinc-400">{t("当前工作区暂无任务", "No tasks in this workspace")}</span>
          )}
        </div>

        <button
          type="button"
          onClick={onCreateTask}
          title={t("新建任务", "New Task")}
          aria-label={t("新建任务", "New Task")}
          className="lk-btn-secondary shrink-0 gap-1 px-2 py-1 text-[11px]"
        >
          <Plus className="h-3 w-3" />
          <span className="hidden sm:inline">{t("新建", "New")}</span>
        </button>
      </div>

      {collapsed ? (
        <aside aria-label={t("任务列表栏", "Tasks Rail")} className={`${railBg} w-13 items-center py-2`}>
          <button type="button" onClick={onToggleCollapse} title={t("展开任务列表", "Expand Tasks")} aria-label={t("展开任务列表", "Expand Tasks")} className="lk-icon-btn h-8 w-8">
            <PanelLeftOpen className="h-4 w-4" />
          </button>
          <div className="my-2 h-px w-7 bg-zinc-200/80 dark:bg-zinc-800" />
          <div className="flex w-full flex-1 flex-col items-center gap-2 overflow-y-auto px-1.5 py-1">
            {orderedTasks.map(({ task }, index) => {
              const isSelected = task.id === store.selectedTaskId;
              const meta = TASK_STATUS_META[task.status] ?? TASK_STATUS_META.backlog;
              const readable = resolveReadableTaskTitle(task);
              const pendingCount = pendingApprovalsByTaskId[task.id] ?? 0;
              return (
                <button
                  key={task.id}
                  type="button"
                  aria-current={isSelected ? "true" : undefined}
                  title={`${readable.fullTitle}\n${taskStatusLabel(task.status)}`}
                  onClick={() => store.setSelectedTaskId(task.id)}
                  className={`relative flex h-9 w-9 shrink-0 items-center justify-center rounded-xl text-[11px] font-semibold transition ${
                    isSelected
                      ? `${activeAccent.avatarClass} ring-2 shadow-xs`
                      : "bg-zinc-100/90 text-zinc-600 hover:bg-zinc-200/80 hover:text-zinc-900 dark:bg-zinc-900 dark:text-zinc-400 dark:hover:bg-zinc-800 dark:hover:text-zinc-100"
                  }`}
                >
                  {isSelected && <span className={`absolute -left-1.5 top-2 bottom-2 w-1 rounded-r-full ${activeAccent.barClass}`} />}
                  <span className="font-mono text-[10px]">{index + 1}</span>
                  <span className={`absolute -bottom-0.5 -left-0.5 h-2.5 w-2.5 rounded-full border-2 border-white dark:border-zinc-950 ${meta.dotClass}`} />
                  {pendingCount > 0 && (
                    <span className="absolute -bottom-1 -right-1 flex h-4 min-w-4 items-center justify-center rounded-full bg-violet-600 px-1 font-mono text-[9px] font-semibold text-white shadow-xs">
                      {pendingCount > 9 ? "9+" : pendingCount}
                    </span>
                  )}
                </button>
              );
            })}
          </div>
          <div className="mt-2 pt-1">
            <button
              type="button"
              onClick={onCreateTask}
              title={t("新建任务", "New Task")}
              aria-label={t("新建任务", "New Task")}
              className="lk-icon-btn h-8 w-8 border border-dashed border-zinc-300 hover:border-indigo-400 hover:bg-indigo-50/50 hover:text-indigo-600 dark:border-zinc-700 dark:hover:border-indigo-500/60 dark:hover:bg-indigo-500/10 dark:hover:text-indigo-300"
            >
              <Plus className="h-4 w-4" />
            </button>
          </div>
        </aside>
      ) : (
        <aside aria-label={t("任务列表栏", "Tasks Rail")} className={`${railBg} w-64`}>
          <div className="lk-row-between border-b border-zinc-200/80 px-3 py-2.5 dark:border-zinc-800/80">
            <div className="flex min-w-0 items-center gap-1.5">
              <ListTree className="h-3.5 w-3.5 shrink-0 text-zinc-500 dark:text-zinc-400" />
              <span className="truncate text-xs font-semibold text-zinc-800 dark:text-zinc-100">{t("任务列表", "Tasks")}</span>
              <span className="rounded-full bg-zinc-100 px-1.5 font-mono text-[10px] font-medium text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400">
                {store.tasks.length}
              </span>
            </div>
            <div className="flex shrink-0 items-center gap-0.5">
              <button type="button" onClick={onCreateTask} title={t("新建任务", "New Task")} aria-label={t("新建任务", "New Task")} className="lk-icon-btn h-6 w-6 rounded-md">
                <Plus className="h-3.5 w-3.5" />
              </button>
              <button type="button" onClick={onToggleCollapse} title={t("折叠任务列表", "Collapse Tasks")} aria-label={t("折叠任务列表", "Collapse Tasks")} className="lk-icon-btn h-6 w-6 rounded-md">
                <PanelLeftClose className="h-3.5 w-3.5" />
              </button>
            </div>
          </div>

          {store.tasks.length > 0 && (
            <div className="space-y-1.5 border-b border-zinc-200/70 px-2 py-1.5 dark:border-zinc-800/70">
              <div className="grid grid-cols-3 gap-0.5 rounded-lg bg-zinc-100/90 p-0.5 text-[10px] dark:bg-zinc-900">
                {(
                  [
                    ["all", `${t("全部", "All")} ${counts.all}`],
                    ["active", `${t("进行中", "Open")} ${counts.active}`],
                    ["done", `${t("已完成", "Done")} ${counts.done}`],
                  ] as const
                ).map(([id, label]) => (
                  <button
                    key={id}
                    type="button"
                    onClick={() => setStatusBucket(id)}
                    className={`rounded-md px-1 py-0.5 text-center font-medium transition ${
                      statusBucket === id
                        ? "bg-white text-zinc-900 shadow-2xs dark:bg-zinc-800 dark:text-zinc-100"
                        : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
                    }`}
                  >
                    {label}
                  </button>
                ))}
              </div>
              {PRIORITY_LEVELS.some((lvl) => priorityCounts[lvl] > 0) && (
                <PriorityFilterPills
                  selected={priorityFilter}
                  onChange={setPriorityFilter}
                  counts={priorityCounts}
                  compact
                />
              )}
            </div>
          )}

          <div className="flex-1 space-y-0.5 overflow-y-auto p-1.5">
            {store.isWorkspaceLoading ? (
              <div className="flex items-center justify-center gap-1.5 py-8 text-xs text-zinc-400">
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
                <span>{t("加载任务中...", "Loading tasks...")}</span>
              </div>
            ) : filteredItems.length === 0 ? (
              <div className="rounded-xl border border-dashed border-zinc-200 px-3 py-6 text-center text-[11px] text-zinc-400 dark:border-zinc-800">
                <div>{store.tasks.length === 0 ? t("当前工作区暂无任务", "No tasks in this workspace yet") : t("没有匹配的任务", "No matching tasks")}</div>
                {store.tasks.length === 0 ? (
                  <button type="button" onClick={onCreateTask} className="lk-btn-primary mt-2.5 px-2.5 py-1 text-[11px]">
                    <Plus className="h-3 w-3" /> {t("新建任务", "New Task")}
                  </button>
                ) : (searchQuery.trim() && onSearchChange) || priorityFilter.length > 0 ? (
                  <button
                    type="button"
                    onClick={() => {
                      onSearchChange?.("");
                      setPriorityFilter([]);
                    }}
                    className="mt-2 text-[11px] font-medium text-indigo-600 hover:underline dark:text-indigo-400"
                  >
                    {t("清空筛选", "Clear filter")}
                  </button>
                ) : null}
              </div>
            ) : (
              filteredItems.map(({ task, depth, childCount }) => {
                const isSelected = task.id === store.selectedTaskId;
                const meta = TASK_STATUS_META[task.status] ?? TASK_STATUS_META.backlog;
                const readable = resolveReadableTaskTitle(task);
                const isLiveActive = Boolean(store.taskActivityById[task.id]?.active) || Boolean(store.decomposingTaskIds[task.id]);
                const pendingCount = pendingApprovalsByTaskId[task.id] ?? 0;
                const taskSchedule = extractTaskSchedule(task, store.schedulesByTaskId);

                return (
                  <button
                    key={task.id}
                    type="button"
                    aria-current={isSelected ? "true" : undefined}
                    title={`${readable.fullTitle}\n${taskStatusLabel(task.status, false)}`}
                    onClick={() => store.setSelectedTaskId(task.id)}
                    style={depth > 0 ? { paddingLeft: `${8 + depth * 12}px` } : undefined}
                    className={`group relative flex w-full flex-col gap-1 overflow-hidden rounded-lg border px-2 py-1.5 text-left transition ${
                      isSelected ? `${activeAccent.activeCardClass} shadow-2xs` : "border-transparent hover:bg-zinc-100/80 dark:hover:bg-zinc-900/75"
                    }`}
                  >
                    <span className={`absolute bottom-1 left-0 top-1 w-0.5 rounded-r-full transition-opacity ${activeAccent.barClass} ${isSelected ? "opacity-100" : "opacity-0 group-hover:opacity-60"}`} />
                    <div className="flex w-full items-center justify-between gap-1.5">
                      <div className="flex min-w-0 flex-1 items-center gap-1.5">
                        {depth > 0 && <ChevronRight className="h-2.5 w-2.5 shrink-0 text-zinc-400" />}
                        {isLiveActive ? <Loader2 className="h-2.5 w-2.5 shrink-0 animate-spin text-indigo-500" /> : <span className={`h-2 w-2 shrink-0 rounded-full ${meta.dotClass}`} />}
                        <span className={`line-clamp-1 truncate text-xs leading-snug ${isSelected ? "font-semibold text-zinc-900 dark:text-zinc-50" : "font-medium text-zinc-700 group-hover:text-zinc-900 dark:text-zinc-200 dark:group-hover:text-zinc-50"}`}>
                          {readable.displayTitle}
                        </span>
                      </div>
                      <div className="flex shrink-0 items-center gap-1 text-[10px]">
                        <PriorityBadge task={task} compact />
                        {childCount > 0 && (
                          <span className="inline-flex items-center gap-0.5 font-mono text-zinc-400 dark:text-zinc-500">
                            <GitBranch className="h-2.5 w-2.5" /> {childCount}
                          </span>
                        )}
                        {pendingCount > 0 && (
                          <span className="lk-badge bg-violet-500/15 px-1.5 font-mono font-semibold text-violet-700 dark:bg-violet-500/25 dark:text-violet-300">
                            <Shield className="h-2.5 w-2.5" /> {pendingCount}
                          </span>
                        )}
                      </div>
                    </div>
                    {taskSchedule && (
                      <div className="pl-3.5">
                        <ScheduleBadge schedule={taskSchedule} compact />
                      </div>
                    )}
                  </button>
                );
              })
            )}
          </div>
        </aside>
      )}
    </>
  );
}
