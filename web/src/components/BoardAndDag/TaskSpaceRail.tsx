import { useMemo, useState } from "react";
import {
  CheckSquare, CornerDownRight, GitBranch, ListTodo, Loader2, PanelLeftClose, PanelLeftOpen, Plus, Search, X,
} from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import { getWorkspaceAccent } from "../../state/workspaceSync";
import type { TaskNode, TaskStatus } from "../../types";
import { resolveReadableTaskTitle } from "../../utils/taskTitle";
import { ProviderBadge, TASK_STATUS_META } from "../shared/StatusBadges";
import { TaskConversationBadge } from "../shared/TaskConversationBadge";

interface TaskSpaceRailProps {
  store: LokiroStore;
  collapsed: boolean;
  onToggleCollapse: () => void;
  onCreateTask: () => void;
}

type TaskFilterBucket = "all" | "active" | "done";

const STATUS_SORT_RANK: Record<TaskStatus, number> = {
  running: 0,
  claimed: 1,
  in_review: 2,
  ready: 3,
  blocked: 4,
  backlog: 5,
  failed: 6,
  done: 7,
  cancelled: 8,
};

function isTaskInBucket(status: TaskStatus, bucket: TaskFilterBucket): boolean {
  if (bucket === "all") return true;
  if (bucket === "done") return status === "done" || status === "cancelled";
  return status !== "done" && status !== "cancelled";
}

interface OrderedTaskItem {
  task: TaskNode;
  depth: number;
  childCount: number;
}

function buildOrderedTaskItems(tasks: readonly TaskNode[]): OrderedTaskItem[] {
  const byId = new Map(tasks.map((t) => [t.id, t]));
  const childrenByParent = new Map<string, TaskNode[]>();
  const roots: TaskNode[] = [];

  for (const task of tasks) {
    if (task.parent_task_id && byId.has(task.parent_task_id) && task.parent_task_id !== task.id) {
      const list = childrenByParent.get(task.parent_task_id) ?? [];
      list.push(task);
      childrenByParent.set(task.parent_task_id, list);
    } else {
      roots.push(task);
    }
  }

  const sortByRank = (list: TaskNode[]) =>
    list.sort((a, b) => {
      const ra = STATUS_SORT_RANK[a.status] ?? 99;
      const rb = STATUS_SORT_RANK[b.status] ?? 99;
      if (ra !== rb) return ra - rb;
      return b.priority - a.priority;
    });

  sortByRank(roots);
  for (const list of childrenByParent.values()) {
    sortByRank(list);
  }

  const ordered: OrderedTaskItem[] = [];
  const visited = new Set<string>();

  const visit = (task: TaskNode, depth: number) => {
    if (visited.has(task.id)) return;
    visited.add(task.id);
    const children = childrenByParent.get(task.id) ?? [];
    ordered.push({ task, depth, childCount: children.length });
    for (const child of children) {
      visit(child, Math.min(depth + 1, 3));
    }
  };

  for (const root of roots) {
    visit(root, 0);
  }
  for (const task of tasks) {
    if (!visited.has(task.id)) {
      visit(task, 0);
    }
  }

  return ordered;
}

export function TaskSpaceRail({ store, collapsed, onToggleCollapse, onCreateTask }: TaskSpaceRailProps) {
  const { t, taskStatusLabel } = useI18n();
  const [taskQuery, setTaskQuery] = useState("");
  const [statusBucket, setStatusBucket] = useState<TaskFilterBucket>("all");

  const activeAccent = getWorkspaceAccent(store.activeWorkspace?.id ?? store.activeWorkspaceId);

  const pendingApprovalsByTaskId = useMemo(() => {
    const map: Record<string, number> = {};
    for (const appr of store.approvals) {
      if (appr.status === "pending" && appr.task_id) {
        map[appr.task_id] = (map[appr.task_id] ?? 0) + 1;
      }
    }
    return map;
  }, [store.approvals]);

  const orderedTasks = useMemo(() => buildOrderedTaskItems(store.tasks), [store.tasks]);

  const filteredItems = useMemo(() => {
    const q = taskQuery.trim().toLowerCase();
    if (!q && statusBucket === "all") return orderedTasks;

    const matchingIds = new Set<string>();
    const parentById = new Map(store.tasks.map((t) => [t.id, t.parent_task_id ?? null]));

    for (const { task } of orderedTasks) {
      if (!isTaskInBucket(task.status, statusBucket)) continue;
      if (q) {
        const readable = resolveReadableTaskTitle(task);
        const hay = `${readable.displayTitle} ${readable.fullTitle} ${task.description} ${task.id}`.toLowerCase();
        if (!hay.includes(q)) continue;
      }
      matchingIds.add(task.id);
      // Include ancestor chain so matched subtasks remain nested coherently
      let curParent = task.parent_task_id ?? null;
      const guard = new Set<string>();
      while (curParent && !guard.has(curParent)) {
        guard.add(curParent);
        matchingIds.add(curParent);
        curParent = parentById.get(curParent) ?? null;
      }
    }

    return orderedTasks.filter((item) => matchingIds.has(item.task.id));
  }, [orderedTasks, store.tasks, statusBucket, taskQuery]);

  const counts = useMemo(() => {
    let active = 0;
    let done = 0;
    for (const task of store.tasks) {
      if (task.status === "done" || task.status === "cancelled") done += 1;
      else active += 1;
    }
    return { all: store.tasks.length, active, done };
  }, [store.tasks]);

  return (
    <>
      {/* Narrow-screen compact top task strip */}
      <div className="flex shrink-0 items-center gap-1.5 border-b border-zinc-200/80 bg-white/85 px-3 py-1.5 backdrop-blur-xs lg:hidden dark:border-zinc-800/80 dark:bg-zinc-950/85">
        <div className="flex shrink-0 items-center gap-1 text-[11px] font-medium text-zinc-500 dark:text-zinc-400">
          <ListTodo className="h-3.5 w-3.5" />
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
                <span className="max-w-[140px] truncate">{readable.displayTitle}</span>
                {pendingCount > 0 && (
                  <span className="inline-flex items-center rounded-full bg-violet-500/15 px-1.5 py-0.25 font-mono text-[10px] font-semibold text-violet-700 dark:bg-violet-500/25 dark:text-violet-300">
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
          className="inline-flex shrink-0 items-center gap-1 rounded-lg border border-zinc-200 bg-white px-2 py-1 text-[11px] font-medium text-zinc-700 transition hover:bg-zinc-50 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200 dark:hover:bg-zinc-800"
        >
          <Plus className="h-3 w-3" />
          <span className="hidden sm:inline">{t("新建", "New")}</span>
        </button>
      </div>

      {/* Desktop collapsible vertical task rail */}
      {collapsed ? (
        <aside aria-label={t("任务列表栏", "Tasks Rail")} className="hidden w-13 shrink-0 flex-col items-center border-r border-zinc-200/80 bg-white/80 py-2 dark:border-zinc-800/80 dark:bg-zinc-950/80 lg:flex">
          <button
            type="button"
            onClick={onToggleCollapse}
            title={t("展开任务列表", "Expand Tasks")}
            aria-label={t("展开任务列表", "Expand Tasks")}
            className="inline-flex h-8 w-8 items-center justify-center rounded-lg text-zinc-500 transition hover:bg-zinc-100 hover:text-zinc-900 dark:text-zinc-400 dark:hover:bg-zinc-900 dark:hover:text-zinc-100"
          >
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

          <div className="mt-2 flex flex-col items-center gap-1 pt-1">
            <button
              type="button"
              onClick={onCreateTask}
              title={t("新建任务", "New Task")}
              aria-label={t("新建任务", "New Task")}
              className="inline-flex h-8 w-8 items-center justify-center rounded-lg border border-dashed border-zinc-300 text-zinc-500 transition hover:border-indigo-400 hover:bg-indigo-50/50 hover:text-indigo-600 dark:border-zinc-700 dark:text-zinc-400 dark:hover:border-indigo-500/60 dark:hover:bg-indigo-500/10 dark:hover:text-indigo-300"
            >
              <Plus className="h-4 w-4" />
            </button>
          </div>
        </aside>
      ) : (
        <aside aria-label={t("任务列表栏", "Tasks Rail")} className="hidden w-64 shrink-0 flex-col border-r border-zinc-200/80 bg-white/80 dark:border-zinc-800/80 dark:bg-zinc-950/80 lg:flex">
          {/* Rail header */}
          <div className="flex items-center justify-between gap-2 border-b border-zinc-200/80 px-3 py-2.5 dark:border-zinc-800/80">
            <div className="flex min-w-0 items-center gap-1.5">
              <ListTodo className="h-3.5 w-3.5 shrink-0 text-zinc-500 dark:text-zinc-400" />
              <span className="truncate text-xs font-semibold text-zinc-800 dark:text-zinc-100">{t("任务列表", "Tasks")}</span>
              <span className="rounded-full bg-zinc-100 px-1.5 py-0.25 font-mono text-[10px] font-medium text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400">
                {store.tasks.length}
              </span>
            </div>

            <div className="flex shrink-0 items-center gap-0.5">
              <button
                type="button"
                onClick={onCreateTask}
                title={t("新建任务", "New Task")}
                aria-label={t("新建任务", "New Task")}
                className="inline-flex h-6 w-6 items-center justify-center rounded-md text-zinc-400 transition hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
              >
                <Plus className="h-3.5 w-3.5" />
              </button>
              <button
                type="button"
                onClick={onToggleCollapse}
                title={t("折叠任务列表", "Collapse Tasks")}
                aria-label={t("折叠任务列表", "Collapse Tasks")}
                className="inline-flex h-6 w-6 items-center justify-center rounded-md text-zinc-400 transition hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
              >
                <PanelLeftClose className="h-3.5 w-3.5" />
              </button>
            </div>
          </div>

          {/* Search & status bucket filter */}
          {store.tasks.length > 0 && (
            <div className="space-y-1.5 border-b border-zinc-200/70 px-2.5 py-2 dark:border-zinc-800/70">
              <div className="relative">
                <Search className="pointer-events-none absolute left-2 top-1/2 h-3 w-3 -translate-y-1/2 text-zinc-400" />
                <input
                  value={taskQuery}
                  onChange={(e) => setTaskQuery(e.target.value)}
                  placeholder={t("筛选任务...", "Filter tasks...")}
                  className="w-full rounded-lg border border-zinc-200/80 bg-zinc-50/70 py-1 pl-6.5 pr-6 text-[11px] text-zinc-800 outline-none transition focus:border-indigo-500 focus:bg-white dark:border-zinc-800 dark:bg-zinc-900/70 dark:text-zinc-100 dark:focus:bg-zinc-900"
                />
                {taskQuery && (
                  <button
                    type="button"
                    aria-label={t("清空筛选", "Clear filter")}
                    onClick={() => setTaskQuery("")}
                    className="absolute right-1.5 top-1/2 -translate-y-1/2 rounded p-0.5 text-zinc-400 hover:text-zinc-700 dark:hover:text-zinc-200"
                  >
                    <X className="h-3 w-3" />
                  </button>
                )}
              </div>

              <div className="grid grid-cols-3 gap-1 rounded-lg bg-zinc-100/90 p-0.5 text-[10px] dark:bg-zinc-900">
                {(
                  [
                    { id: "all", label: `${t("全部", "All")} ${counts.all}` },
                    { id: "active", label: `${t("进行中", "Open")} ${counts.active}` },
                    { id: "done", label: `${t("已完成", "Done")} ${counts.done}` },
                  ] as const
                ).map((tab) => (
                  <button
                    key={tab.id}
                    type="button"
                    onClick={() => setStatusBucket(tab.id)}
                    className={`rounded-md px-1.5 py-0.5 text-center font-medium transition ${
                      statusBucket === tab.id
                        ? "bg-white text-zinc-900 shadow-2xs dark:bg-zinc-800 dark:text-zinc-100"
                        : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
                    }`}
                  >
                    {tab.label}
                  </button>
                ))}
              </div>
            </div>
          )}

          {/* Task cards list */}
          <div className="flex-1 space-y-1 overflow-y-auto p-2">
            {store.isWorkspaceLoading ? (
              <div className="flex items-center justify-center gap-1.5 py-8 text-xs text-zinc-400">
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
                <span>{t("加载任务中...", "Loading tasks...")}</span>
              </div>
            ) : filteredItems.length === 0 ? (
              <div className="rounded-xl border border-dashed border-zinc-200 px-3 py-6 text-center text-[11px] text-zinc-400 dark:border-zinc-800">
                <div>
                  {store.tasks.length === 0
                    ? t("当前工作区暂无任务", "No tasks in this workspace yet")
                    : t("没有匹配的任务", "No matching tasks")}
                </div>
                {store.tasks.length === 0 && (
                  <button
                    type="button"
                    onClick={onCreateTask}
                    className="mt-2.5 inline-flex items-center gap-1 rounded-lg bg-indigo-600 px-2.5 py-1 text-[11px] font-medium text-white transition hover:bg-indigo-500"
                  >
                    <Plus className="h-3 w-3" />
                    {t("新建任务", "New Task")}
                  </button>
                )}
              </div>
            ) : (
              filteredItems.map(({ task, depth, childCount }) => {
                const isSelected = task.id === store.selectedTaskId;
                const meta = TASK_STATUS_META[task.status] ?? TASK_STATUS_META.backlog;
                const readable = resolveReadableTaskTitle(task);
                const act = store.taskActivityById[task.id];
                const pendingCount = pendingApprovalsByTaskId[task.id] ?? 0;

                return (
                  <button
                    key={task.id}
                    type="button"
                    aria-current={isSelected ? "true" : undefined}
                    title={readable.fullTitle}
                    onClick={() => store.setSelectedTaskId(task.id)}
                    style={depth > 0 ? { marginLeft: `${depth * 10}px`, width: `calc(100% - ${depth * 10}px)` } : undefined}
                    className={`group relative flex w-full flex-col gap-1 overflow-hidden rounded-xl border py-2 pl-3 pr-2.5 text-left transition ${
                      isSelected
                        ? `${activeAccent.activeCardClass} shadow-2xs`
                        : "border-transparent bg-transparent hover:border-zinc-200/80 hover:bg-zinc-50/90 dark:hover:border-zinc-800 dark:hover:bg-zinc-900/70"
                    }`}
                  >
                    <span
                      className={`absolute bottom-1.5 left-0 top-1.5 w-1 rounded-r-full transition-opacity ${activeAccent.barClass} ${
                        isSelected ? "opacity-100" : "opacity-0 group-hover:opacity-60"
                      }`}
                    />

                    <div className="flex items-start justify-between gap-1.5">
                      <div className="flex min-w-0 items-start gap-1.5">
                        {depth > 0 && <CornerDownRight className="mt-0.5 h-3 w-3 shrink-0 text-zinc-400" />}
                        <span className={`mt-1.25 h-2 w-2 shrink-0 rounded-full ${meta.dotClass}`} />
                        <span
                          className={`line-clamp-2 text-xs leading-snug ${
                            isSelected
                              ? "font-semibold text-zinc-900 dark:text-zinc-50"
                              : "font-medium text-zinc-700 group-hover:text-zinc-900 dark:text-zinc-200 dark:group-hover:text-zinc-50"
                          }`}
                        >
                          {readable.displayTitle}
                        </span>
                      </div>
                    </div>

                    <div className="flex flex-wrap items-center justify-between gap-1 pl-3.5 text-[10px]">
                      <div className="flex flex-wrap items-center gap-1">
                        <span className={`rounded px-1.5 py-0.25 font-medium ${meta.badgeClass}`}>
                          {taskStatusLabel(task.status, true)}
                        </span>
                        {childCount > 0 && (
                          <span className="inline-flex items-center gap-0.5 rounded bg-zinc-100 px-1 py-0.25 font-mono text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300">
                            <GitBranch className="h-2.5 w-2.5" />
                            {childCount}
                          </span>
                        )}
                        {pendingCount > 0 && (
                          <span className="inline-flex items-center gap-0.5 rounded bg-violet-500/12 px-1 py-0.25 font-mono font-semibold text-violet-700 dark:bg-violet-500/20 dark:text-violet-300">
                            <CheckSquare className="h-2.5 w-2.5" />
                            {pendingCount}
                          </span>
                        )}
                      </div>

                      <ProviderBadge provider={task.preferred_provider} />
                    </div>

                    {act && (
                      <div className="pl-3">
                        <TaskConversationBadge activity={act} taskStatus={task.status} variant="compact" />
                      </div>
                    )}
                  </button>
                );
              })
            )}
          </div>

          {/* Footer: Quick New Task CTA */}
          <div className="border-t border-zinc-200/80 p-2 dark:border-zinc-800/80">
            <button
              type="button"
              onClick={onCreateTask}
              className="flex w-full items-center justify-center gap-1.5 rounded-xl border border-dashed border-zinc-300/90 bg-zinc-50/70 px-2.5 py-1.5 text-xs font-medium text-zinc-600 transition hover:border-indigo-400 hover:bg-indigo-50/60 hover:text-indigo-700 dark:border-zinc-700/90 dark:bg-zinc-900/50 dark:text-zinc-300 dark:hover:border-indigo-500/60 dark:hover:bg-indigo-500/10 dark:hover:text-indigo-300"
            >
              <Plus className="h-3.5 w-3.5" />
              {t("新建任务", "New Task")}
            </button>
          </div>
        </aside>
      )}
    </>
  );
}
