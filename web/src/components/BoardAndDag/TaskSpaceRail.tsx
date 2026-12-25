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
import { EmptyState, LazyFallback } from "../shared/ui";
import { matchesTaskSearch } from "./TaskTreeView";

interface TaskSpaceRailProps {
  store: LokiroStore; collapsed: boolean; onToggleCollapse: () => void; onCreateTask: () => void;
  searchQuery?: string; onSearchChange?: (query: string) => void;
  priorityFilter?: readonly PriorityLevel[]; onPriorityFilterChange?: (next: PriorityLevel[]) => void;
}
type TaskFilterBucket = "all" | "active" | "done";
interface OrderedTaskItem { task: TaskNode; depth: number; childCount: number; }

const STATUS_RANK: Record<TaskStatus, number> = { running: 0, claimed: 1, in_review: 2, ready: 3, blocked: 4, backlog: 5, failed: 6, done: 7, cancelled: 8 };
const isDone = (s: TaskStatus) => s === "done" || s === "cancelled";
const inBucket = (s: TaskStatus, b: TaskFilterBucket) => b === "all" || (b === "done" ? isDone(s) : !isDone(s));
const RAIL_BG = "hidden shrink-0 flex-col border-r border-zinc-200 bg-white/90 dark:border-zinc-800 dark:bg-zinc-950 lg:flex";
const PENDING_BADGE = "lk-badge bg-violet-500/10 px-1.5 font-mono font-semibold text-violet-700 dark:bg-violet-500/10 dark:text-violet-300";

function buildOrderedTaskItems(tasks: readonly TaskNode[]): OrderedTaskItem[] {
  const byId = buildTaskMap(tasks), childrenByParent = new Map<string, TaskNode[]>(), roots: TaskNode[] = [];
  for (const task of tasks) {
    if (task.parent_task_id && byId.has(task.parent_task_id) && task.parent_task_id !== task.id) {
      let kids = childrenByParent.get(task.parent_task_id);
      if (!kids) childrenByParent.set(task.parent_task_id, (kids = []));
      kids.push(task);
    } else roots.push(task);
  }
  const sortRank = (list: TaskNode[]) => list.sort((a, b) => compareTasksByPriority(a, b) || (STATUS_RANK[a.status] ?? 99) - (STATUS_RANK[b.status] ?? 99));
  sortRank(roots);
  childrenByParent.forEach(sortRank);
  const ordered: OrderedTaskItem[] = [], visited = new Set<string>();
  const visit = (task: TaskNode, depth: number) => {
    if (visited.has(task.id)) return;
    visited.add(task.id);
    const children = childrenByParent.get(task.id) ?? [];
    ordered.push({ task, depth, childCount: children.length });
    children.forEach((child) => visit(child, Math.min(depth + 1, 3)));
  };
  roots.forEach((r) => visit(r, 0));
  tasks.forEach((t) => visit(t, 0));
  return ordered;
}

export function TaskSpaceRail({ store, collapsed, onToggleCollapse, onCreateTask, searchQuery = "", onSearchChange, priorityFilter: controlledPriorityFilter, onPriorityFilterChange }: TaskSpaceRailProps) {
  const { t, taskStatusLabel } = useI18n();
  const [statusBucket, setStatusBucket] = useState<TaskFilterBucket>("all");
  const [localPriorityFilter, setLocalPriorityFilter] = useState<PriorityLevel[]>([]);
  const priorityFilter = controlledPriorityFilter ?? localPriorityFilter;
  const setPriorityFilter = onPriorityFilterChange ?? setLocalPriorityFilter;
  const activeAccent = getWorkspaceAccent(store.activeWorkspace?.id ?? store.activeWorkspaceId);

  const pendingByTask = useMemo(() => {
    const map: Record<string, number> = {};
    for (const a of store.approvals) if (a.status === "pending" && a.task_id) map[a.task_id] = (map[a.task_id] ?? 0) + 1;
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
    const matching = new Set<string>(), parentById = new Map(store.tasks.map((item) => [item.id, item.parent_task_id ?? null]));
    for (const { task } of orderedTasks) {
      if (!inBucket(task.status, statusBucket) || !matchesTaskSearch(task, q) || !matchesPriorityFilter(task, priorityFilter)) continue;
      matching.add(task.id);
      const guard = new Set<string>();
      for (let cur = task.parent_task_id ?? null; cur && !guard.has(cur); cur = parentById.get(cur) ?? null) { guard.add(cur); matching.add(cur); }
    }
    return orderedTasks.filter((item) => matching.has(item.task.id));
  }, [orderedTasks, store.tasks, statusBucket, searchQuery, priorityFilter]);

  const doneCount = useMemo(() => store.tasks.filter((task) => isDone(task.status)).length, [store.tasks]);
  const taskView = (task: TaskNode, short = true) => {
    const readable = resolveReadableTaskTitle(task);
    return {
      selected: task.id === store.selectedTaskId,
      meta: TASK_STATUS_META[task.status] ?? TASK_STATUS_META.backlog,
      readable,
      pending: pendingByTask[task.id] ?? 0,
      tip: `${readable.fullTitle}\n${taskStatusLabel(task.status, short)}`,
    };
  };
  const newLabel = t("新建任务", "New Task"), railLabel = t("任务列表栏", "Tasks Rail");

  return (
    <>
      <div className="flex shrink-0 items-center gap-1.5 border-b border-zinc-200 bg-white/90 px-3 py-1.5 backdrop-blur-xs lg:hidden dark:border-zinc-800 dark:bg-zinc-950">
        <div className="flex shrink-0 items-center gap-1 lk-muted font-medium">
          <ListTree className="h-3.5 w-3.5" /><span className="hidden sm:inline">{t("任务", "Tasks")}</span>
          <span className="lk-pill px-1 font-mono">{store.tasks.length}</span>
        </div>
        <div className="flex min-w-0 flex-1 items-center gap-1.5 overflow-x-auto py-0.5">
          {orderedTasks.map(({ task }) => {
            const { selected, meta, readable, pending, tip } = taskView(task);
            return (
              <button key={task.id} type="button" aria-current={selected ? "true" : undefined} title={tip} onClick={() => store.setSelectedTaskId(task.id)} className={`inline-flex shrink-0 items-center gap-1.5 rounded-lg border px-2 py-1 text-xs transition ${selected ? `${activeAccent.activeCardClass} font-semibold text-zinc-900 shadow-2xs dark:text-zinc-100` : "border-zinc-200 bg-white/90 font-medium text-zinc-600 hover:bg-zinc-100 hover:text-zinc-900 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-300 dark:hover:bg-zinc-900"}`}>
                <span className={`h-2 w-2 shrink-0 rounded-full ${meta.dotClass}`} />
                <PriorityBadge task={task} compact />
                <span className="max-w-[140px] truncate">{readable.displayTitle}</span>
                {pending > 0 && <span className={PENDING_BADGE}>{pending}</span>}
              </button>
            );
          })}
          {orderedTasks.length === 0 && <span className="lk-muted">{t("当前工作区暂无任务", "No tasks in this workspace")}</span>}
        </div>
        <button type="button" onClick={onCreateTask} title={newLabel} aria-label={newLabel} className="lk-btn-secondary shrink-0 gap-1 px-2 py-1 text-[11px]"><Plus className="h-3 w-3" /><span className="hidden sm:inline">{t("新建", "New")}</span></button>
      </div>

      {collapsed ? (
        <aside aria-label={railLabel} className={`${RAIL_BG} w-13 items-center py-2`}>
          <button type="button" onClick={onToggleCollapse} title={t("展开任务列表", "Expand Tasks")} aria-label={t("展开任务列表", "Expand Tasks")} className="lk-icon-btn h-8 w-8"><PanelLeftOpen className="h-4 w-4" /></button>
          <div className="my-2 h-px w-7 bg-zinc-200 dark:bg-zinc-800" />
          <div className="flex w-full flex-1 flex-col items-center gap-2 overflow-y-auto px-1.5 py-1">
            {orderedTasks.map(({ task }, index) => {
              const { selected, meta, pending, tip } = taskView(task);
              return (
                <button key={task.id} type="button" aria-current={selected ? "true" : undefined} title={tip} onClick={() => store.setSelectedTaskId(task.id)} className={`relative flex h-9 w-9 shrink-0 items-center justify-center rounded-xl text-[11px] font-semibold transition ${selected ? `${activeAccent.avatarClass} ring-2 shadow-xs` : "bg-zinc-100 text-zinc-600 hover:bg-zinc-200 hover:text-zinc-900 dark:bg-zinc-900 dark:text-zinc-400 dark:hover:bg-zinc-800"}`}>
                  {selected && <span className={`absolute -left-1.5 top-2 bottom-2 w-1 rounded-r-full ${activeAccent.barClass}`} />}
                  <span className="lk-mono-2xs">{index + 1}</span>
                  <span className={`absolute -bottom-0.5 -left-0.5 h-2.5 w-2.5 rounded-full border-2 border-white dark:border-zinc-950 ${meta.dotClass}`} />
                  {pending > 0 && <span className="absolute -bottom-1 -right-1 flex h-4 min-w-4 items-center justify-center rounded-full bg-violet-600 px-1 font-mono text-[9px] font-semibold text-white shadow-xs">{pending > 9 ? "9+" : pending}</span>}
                </button>
              );
            })}
          </div>
          <div className="mt-2 pt-1">
            <button type="button" onClick={onCreateTask} title={newLabel} aria-label={newLabel} className="lk-icon-btn h-8 w-8 border border-dashed border-zinc-300 hover:border-indigo-400 hover:bg-indigo-50 hover:text-indigo-600 dark:border-zinc-700 dark:hover:border-indigo-500/30 dark:hover:bg-indigo-500/20 dark:hover:text-indigo-300"><Plus className="h-4 w-4" /></button>
          </div>
        </aside>
      ) : (
        <aside aria-label={railLabel} className={`${RAIL_BG} w-64`}>
          <div className="lk-row-between border-b border-zinc-200 px-3 py-2.5 dark:border-zinc-800">
            <div className="flex min-w-0 items-center gap-1.5">
              <ListTree className="lk-ico lk-tx-sub" />
              <span className="truncate text-xs font-semibold text-zinc-800 dark:text-zinc-100">{t("任务列表", "Tasks")}</span>
              <span className="lk-badge bg-zinc-100 px-1.5 font-mono text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400">{store.tasks.length}</span>
            </div>
            <div className="flex shrink-0 items-center gap-0.5">
              <button type="button" onClick={onCreateTask} title={newLabel} aria-label={newLabel} className="lk-icon-btn h-6 w-6 rounded-md"><Plus className="h-3.5 w-3.5" /></button>
              <button type="button" onClick={onToggleCollapse} title={t("折叠任务列表", "Collapse Tasks")} aria-label={t("折叠任务列表", "Collapse Tasks")} className="lk-icon-btn h-6 w-6 rounded-md"><PanelLeftClose className="h-3.5 w-3.5" /></button>
            </div>
          </div>

          {store.tasks.length > 0 && (
            <div className="space-y-1.5 border-b border-zinc-200 px-2 py-1.5 dark:border-zinc-800">
              <div className="grid grid-cols-3 gap-0.5 rounded-lg bg-zinc-100 p-0.5 text-[10px] dark:bg-zinc-900">
                {([["all", `${t("全部", "All")} ${store.tasks.length}`], ["active", `${t("进行中", "Open")} ${store.tasks.length - doneCount}`], ["done", `${t("已完成", "Done")} ${doneCount}`]] as const).map(([id, label]) => (
                  <button key={id} type="button" onClick={() => setStatusBucket(id)} className={`rounded-md px-1 py-0.5 text-center font-medium transition ${statusBucket === id ? "bg-white text-zinc-900 shadow-2xs dark:bg-zinc-800 dark:text-zinc-100" : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"}`}>{label}</button>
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
              <LazyFallback label={t("加载任务中...", "Loading tasks...")} />
            ) : filteredItems.length === 0 ? (
              <EmptyState
                className="px-3 py-6"
                title={store.tasks.length === 0 ? t("当前工作区暂无任务", "No tasks in this workspace yet") : t("没有匹配的任务", "No matching tasks")}
                action={store.tasks.length === 0
                  ? <button type="button" onClick={onCreateTask} className="lk-btn-primary px-2.5 py-1 text-[11px]"><Plus className="h-3 w-3" /> {newLabel}</button>
                  : (searchQuery.trim() && onSearchChange) || priorityFilter.length > 0
                    ? <button type="button" onClick={() => { onSearchChange?.(""); setPriorityFilter([]); }} className="text-[11px] font-medium text-indigo-600 hover:underline dark:text-indigo-400">{t("清空筛选", "Clear filter")}</button>
                    : undefined}
              />
            ) : (
              filteredItems.map(({ task, depth, childCount }) => {
                const { selected, meta, readable, pending, tip } = taskView(task, false);
                const isLive = Boolean(store.taskActivityById[task.id]?.active) || Boolean(store.decomposingTaskIds[task.id]);
                const taskSchedule = extractTaskSchedule(task, store.schedulesByTaskId);
                return (
                  <button key={task.id} type="button" aria-current={selected ? "true" : undefined} title={tip} onClick={() => store.setSelectedTaskId(task.id)} style={depth > 0 ? { paddingLeft: `${8 + depth * 12}px` } : undefined} className={`group relative flex w-full flex-col gap-1 overflow-hidden rounded-lg border px-2 py-1.5 text-left transition ${selected ? `${activeAccent.activeCardClass} shadow-2xs` : "border-transparent hover:bg-zinc-100 dark:hover:bg-zinc-900"}`}>
                    <span className={`absolute bottom-1 left-0 top-1 w-0.5 rounded-r-full transition-opacity ${activeAccent.barClass} ${selected ? "opacity-100" : "opacity-0 group-hover:opacity-60"}`} />
                    <div className="flex w-full items-center justify-between gap-1.5">
                      <div className="flex min-w-0 flex-1 items-center gap-1.5">
                        {depth > 0 && <ChevronRight className="h-2.5 w-2.5 shrink-0 text-zinc-400" />}
                        {isLive ? <Loader2 className="h-2.5 w-2.5 shrink-0 animate-spin text-indigo-500" /> : <span className={`h-2 w-2 shrink-0 rounded-full ${meta.dotClass}`} />}
                        <span className={`line-clamp-1 truncate text-xs leading-snug ${selected ? "font-semibold text-zinc-900 dark:text-zinc-50" : "font-medium text-zinc-700 group-hover:text-zinc-900 dark:text-zinc-200 dark:group-hover:text-zinc-50"}`}>{readable.displayTitle}</span>
                      </div>
                      <div className="flex shrink-0 items-center gap-1 text-[10px]">
                        <PriorityBadge task={task} compact />
                        {childCount > 0 && <span className="inline-flex items-center gap-0.5 font-mono text-zinc-400 dark:text-zinc-500"><GitBranch className="h-2.5 w-2.5" /> {childCount}</span>}
                        {pending > 0 && <span className={PENDING_BADGE}><Shield className="h-2.5 w-2.5" /> {pending}</span>}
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
