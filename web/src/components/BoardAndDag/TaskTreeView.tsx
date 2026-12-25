import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { AlertTriangle, ArrowRight, CheckCircle2, ChevronDown, ChevronRight, ExternalLink as Maximize2, GitBranch, GitMerge, Loader2, Play, Plus, Shield, Sparkles, Trash2, X } from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import { MAX_CHILDREN_PER_PARENT, type ApprovalRequest, type EdgeKind, type PriorityLevel, type RunStep, type TaskEdge, type TaskNode, type TaskStatus, type WorktreeMergeConflict } from "../../types";
import { buildTaskMap, parseCsvList, shortId } from "../../utils/format";
import { CANVAS_ZOOM_DEFAULT, CANVAS_ZOOM_MAX, CANVAS_ZOOM_MIN, buildLinearTreeTaskOrder, computeFitCanvasZoom, isEditableKeyboardTarget, resolveAdjacentTaskId, stepCanvasZoom } from "../../utils/taskInteraction";
import { compareTasksByPriority, matchesPriorityFilter, priorityLevelToWeight, resolveTaskPriorityLevel } from "../../utils/taskPriority";
import { extractTaskSchedule } from "../../utils/taskSchedule";
import { isOverlyLongTaskTitle, resolveReadableTaskTitle } from "../../utils/taskTitle";
import { ModalShell } from "../shared/ModalShell";
import { PriorityBadge, PrioritySelector } from "../shared/PriorityBadge";
import { TASK_STATUS_META, TaskPhasePill, TaskStatusPill, type TaskPhasePillKind } from "../shared/StatusBadges";
import { TaskConversationBadge, type LiveActivityView } from "../shared/TaskConversationBadge";
import { ScheduleBadge } from "../shared/TaskScheduleEditor";
import { EmptyState, Field } from "../shared/ui";

export const isResumeTaskStatus = (s: TaskStatus) => s === "failed" || s === "running" || s === "claimed";

const RING = "shadow-sm ring-2 ";
export const STAGE_FRAME: Partial<Record<TaskPhasePillKind, string>> = {
  conflict_resolving: `${RING}border-amber-400 ring-amber-500/30 dark:border-amber-500`,
  merge_escalated: `${RING}border-rose-400 ring-rose-500/30 dark:border-rose-500`,
  merge_failed: `${RING}border-rose-400 ring-rose-500/30 dark:border-rose-500`,
  merging: `${RING}border-cyan-400 ring-cyan-500/30 dark:border-cyan-500`,
  optimizing: `${RING}border-sky-400 ring-sky-500/30 dark:border-sky-500`,
  decomposing: `${RING}border-violet-400 ring-violet-500/30 dark:border-violet-500`,
};

const HOVER_REVEAL = "sm:[@media(hover:hover)]:opacity-0 sm:group-hover:opacity-100 sm:group-focus-within:opacity-100";

export function TaskRunButton({ status, selected, onRun, compact = false }: { status: TaskStatus; selected: boolean; onRun: () => void; compact?: boolean }) {
  const { t } = useI18n();
  const isResume = isResumeTaskStatus(status);
  const cls = selected
    ? "bg-indigo-600 text-white hover:bg-indigo-500"
    : isResume
      ? "bg-sky-500/10 text-sky-700 hover:bg-sky-600 hover:text-white dark:bg-sky-500/10 dark:text-sky-300"
      : `text-zinc-500 hover:bg-indigo-600 hover:text-white focus-visible:opacity-100 ${compact ? "" : "group-hover:bg-indigo-500/20 group-hover:text-indigo-600 dark:group-hover:text-indigo-300"} ${HOVER_REVEAL} dark:text-zinc-400`;
  return (
    <button
      type="button"
      title={isResume ? t("从此任务续跑（保留已完成进度与断点）", "Resume from this task (preserving checkpoints)") : t("从此任务开始运行", "Run from this task")}
      onClick={(e) => { e.stopPropagation(); onRun(); }}
      className={`inline-flex shrink-0 items-center gap-1 rounded-md px-2 ${compact ? "py-0.5" : "py-1"} text-[11px] font-medium transition ${cls}`}
    >
      <Play className="h-2.5 w-2.5 fill-current" />{isResume ? t("续跑", "Resume") : t("运行", "Run")}
    </button>
  );
}

export function matchesTaskSearch(task: TaskNode, normalizedQuery: string): boolean {
  if (!normalizedQuery) return true;
  const { displayTitle, fullTitle } = resolveReadableTaskTitle(task);
  return `${task.title} ${displayTitle} ${fullTitle} ${task.description} ${task.id}`.toLowerCase().includes(normalizedQuery);
}

export function resolveParentPhase({ isDecomposing, activity, childCount, doneChildCount, effectiveStatus, conflicts, includeMerged = true }: {
  isDecomposing: boolean; activity?: LiveActivityView; childCount: number; doneChildCount: number;
  effectiveStatus: TaskStatus; conflicts: readonly WorktreeMergeConflict[]; includeMerged?: boolean;
}): { stage: TaskPhasePillKind | null; mergeProgress: { done: number; total: number } | null } {
  let stage: TaskPhasePillKind | null = null;
  if (isDecomposing) stage = "decomposing";
  else if ((activity?.phase === "optimizing" && activity.active) || (childCount > 0 && (effectiveStatus === "running" || effectiveStatus === "claimed"))) stage = "optimizing";
  else if (conflicts.some((c) => c.status === "resolving") || (activity?.phase === "merging" && activity.mergeStatus === "conflict_resolving")) stage = "conflict_resolving";
  else if (conflicts.some((c) => c.status === "escalated") || (activity?.phase === "merging" && activity.mergeStatus === "escalated")) stage = "merge_escalated";
  else if (conflicts.some((c) => c.status === "failed") || (activity?.phase === "merging" && activity.mergeStatus === "failed")) stage = "merge_failed";
  else if (activity?.phase === "merging" && (activity.active || activity.mergeStatus === "merging")) stage = "merging";
  else if (activity?.phase === "optimizing" && effectiveStatus === "done") stage = "optimized";
  else if (includeMerged && activity?.phase === "merging" && activity.mergeStatus === "merged" && effectiveStatus !== "done") stage = "merged";

  const mergeProgress =
    typeof activity?.mergedChildCount === "number" && typeof activity?.totalChildCount === "number" && activity.totalChildCount > 0
      ? { done: activity.mergedChildCount, total: activity.totalChildCount }
      : childCount > 0 && (stage === "merging" || stage === "conflict_resolving" || (includeMerged && stage === "merged"))
        ? { done: doneChildCount, total: childCount }
        : null;
  return { stage, mergeProgress };
}

export function AutoTitleBanner({ title, description, store, onApply, message, inline = false, compact = false }: {
  title: string; description: string; store: LokiroStore; onApply: (title: string, description: string) => void;
  message?: string; inline?: boolean; compact?: boolean;
}) {
  const { t, locale } = useI18n();
  const [loading, setLoading] = useState(false);
  if (!isOverlyLongTaskTitle(title)) return null;
  const trigger = async () => {
    setLoading(true);
    try { const res = await store.generateTaskTitle({ text: title, description, language: locale }); onApply(res.title, res.description); }
    finally { setLoading(false); }
  };
  const ico = compact ? "h-2.5 w-2.5" : "h-3 w-3";
  const btn = (
    <button type="button" disabled={loading} onClick={() => void trigger()} className={`lk-btn-primary shrink-0 rounded-md ${compact ? "px-1.5 py-0.5 text-[10px]" : "px-2 py-0.5 text-[11px]"}`}>
      {loading ? <Loader2 className={`${ico} animate-spin`} /> : <Sparkles className={ico} />}{t("精简标题", "Auto-title")}
    </button>
  );
  if (inline) return btn;
  return (
    <div className={`lk-row-between rounded-lg border border-indigo-200 bg-indigo-50 text-indigo-700 dark:border-indigo-500/30 dark:bg-indigo-500/10 dark:text-indigo-200 ${compact ? "px-2 py-1 text-[10px]" : "px-2.5 py-1.5 text-[11px]"}`}>
      <span>{message ?? t("标题较长，可一键提炼简洁标题并将原文保留到描述中", "Title is long — auto-distill a concise title and keep full text in description")}</span>
      {btn}
    </div>
  );
}

type TreeOrientation = "horizontal" | "outline";
interface TaskTreeViewProps {
  store: LokiroStore; orientation: TreeOrientation; searchQuery: string; priorityFilter?: readonly PriorityLevel[];
  onClearSearch: () => void; onClearPriorityFilter?: () => void;
  treeAction: { kind: "expand" | "collapse"; seq: number } | null; showLegend: boolean; onCloseLegend: () => void; onCreateRootTask: () => void;
}
interface ChildLink { childId: string; edge?: TaskEdge; kind: EdgeKind; }

const PROGRESS_RANK: Record<TaskStatus, number> = { backlog: 0, blocked: 1, ready: 2, claimed: 3, running: 4, in_review: 5, done: 6, failed: 6, cancelled: 6 };
const EDGE_COLORS: Record<EdgeKind | "cycle", { line: string; pill: string }> = {
  cycle: { line: "bg-rose-500", pill: "bg-rose-500/10 text-rose-600 dark:text-rose-400" },
  artifact_handoff: { line: "bg-teal-500 dark:bg-teal-400", pill: "bg-teal-500/10 text-teal-700 dark:text-teal-300" },
  soft_context: { line: "bg-sky-400", pill: "bg-sky-500/10 text-sky-700 dark:text-sky-300" },
  hard_dependency: { line: "bg-zinc-300 dark:bg-zinc-700", pill: "bg-zinc-100 text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400" },
};
const STAGE_DOT: Partial<Record<TaskPhasePillKind, string>> = { merging: "bg-cyan-400 animate-pulse", conflict_resolving: "bg-amber-400 animate-pulse", optimizing: "bg-sky-400 animate-pulse" };
const EDGE_DEL_PILL = "ml-0.5 inline-flex items-center rounded-full p-0.5 transition hover:bg-rose-500/20 hover:text-rose-600 focus-visible:ml-0.5 focus-visible:w-auto focus-visible:overflow-visible focus-visible:p-0.5 focus-visible:opacity-100 sm:[@media(hover:hover)]:ml-0 sm:[@media(hover:hover)]:w-0 sm:[@media(hover:hover)]:overflow-hidden sm:[@media(hover:hover)]:p-0 sm:[@media(hover:hover)]:opacity-0 sm:group-hover/edge:ml-0.5 sm:group-hover/edge:w-auto sm:group-hover/edge:overflow-visible sm:group-hover/edge:p-0.5 sm:group-hover/edge:opacity-100";
const EDGE_OPTS: Array<[EdgeKind, string, string]> = [["hard_dependency", "硬依赖", "Hard Dependency"], ["artifact_handoff", "产物交接", "Artifact Handoff"], ["soft_context", "软上下文", "Soft Context"]];

const compareTasks = (a: TaskNode, b: TaskNode) => compareTasksByPriority(a, b);
function pushList<T>(map: Map<string, T[]>, key: string, item: T) {
  let list = map.get(key);
  if (!list) map.set(key, (list = []));
  list.push(item);
}

export function TaskTreeView({ store, orientation, searchQuery, priorityFilter = [], onClearSearch, onClearPriorityFilter, treeAction, showLegend, onCloseLegend, onCreateRootTask }: TaskTreeViewProps) {
  const { t, edgeKindLabel, taskStatusLabel, authorLabel } = useI18n();
  const [collapsedIds, setCollapsedIds] = useState<Set<string>>(() => new Set());
  const [branchModal, setBranchModal] = useState<{ parentId: string; title: string; desc: string; scope: string; edgeKind: EdgeKind; priorityLevel: PriorityLevel; advanced: boolean; submitting: boolean } | null>(null);
  const [linkModal, setLinkModal] = useState<{ parentId: string; targetId: string; edgeKind: EdgeKind; submitting: boolean } | null>(null);
  const [isPanning, setIsPanning] = useState(false);
  const [canvasZoom, setCanvasZoom] = useState<number>(CANVAS_ZOOM_DEFAULT);
  const [contentSize, setContentSize] = useState<{ width: number; height: number } | null>(null);

  const nodeRefs = useRef<Map<string, HTMLDivElement>>(new Map());
  const scrollContainerRef = useRef<HTMLDivElement | null>(null);
  const canvasContentRef = useRef<HTMLDivElement | null>(null);
  const panRef = useRef<{ pointerId: number; startX: number; startY: number; scrollLeft: number; scrollTop: number; moved: boolean } | null>(null);
  const suppressClickRef = useRef(false);

  const taskMap = useMemo(() => buildTaskMap(store.tasks), [store.tasks]);
  const activeLiveRun = useMemo(() => {
    const sel = store.activeRunId ? store.runs.find((r) => r.id === store.activeRunId) : undefined;
    return sel && (sel.status === "running" || sel.status === "waiting_approval") ? sel : store.runs.find((r) => r.status === "running" || r.status === "waiting_approval");
  }, [store.activeRunId, store.runs]);

  const { runStepByTaskId, pendingApprovalByTaskId } = useMemo(() => {
    const steps = new Map<string, RunStep>(), approvals = new Map<string, ApprovalRequest>();
    if (activeLiveRun) for (const s of store.runSteps) if (s.run_id === activeLiveRun.id) steps.set(s.task_id, s);
    for (const a of store.approvals) if (a.status === "pending" && a.kind === "task_completion" && a.task_id && (!activeLiveRun || !a.run_id || a.run_id === activeLiveRun.id)) approvals.set(a.task_id, a);
    return { runStepByTaskId: steps, pendingApprovalByTaskId: approvals };
  }, [activeLiveRun, store.runSteps, store.approvals]);

  const { activeConflictsByTaskId, childConflictsByParentId } = useMemo(() => {
    const byTask = new Map<string, WorktreeMergeConflict[]>(), byParent = new Map<string, WorktreeMergeConflict[]>();
    for (const c of store.worktreeConflicts) {
      if (c.status === "resolved") continue;
      pushList(byTask, c.incoming_task_id, c);
      const pid = taskMap.get(c.incoming_task_id)?.parent_task_id;
      if (pid) pushList(byParent, pid, c);
    }
    return { activeConflictsByTaskId: byTask, childConflictsByParentId: byParent };
  }, [store.worktreeConflicts, taskMap]);

  const resolveEffectiveStatus = (task: TaskNode): TaskStatus => {
    let st: TaskStatus = task.status;
    const step = activeLiveRun ? runStepByTaskId.get(task.id) : undefined;
    if (step && step.status !== st && PROGRESS_RANK[step.status] >= PROGRESS_RANK[st]) {
      if (step.status === "in_review" || step.status === "done" || step.status === "failed" ||
        (step.status === "running" && PROGRESS_RANK[st] < PROGRESS_RANK.running) ||
        (step.status === "claimed" && PROGRESS_RANK[st] < PROGRESS_RANK.claimed) ||
        (step.status === "ready" && (st === "blocked" || st === "backlog"))) st = step.status;
    }
    return pendingApprovalByTaskId.has(task.id) && (st === "claimed" || st === "running" || st === "ready") ? "in_review" : st;
  };

  const cycleTaskIds = useMemo(() => {
    const set = new Set<string>();
    for (const d of store.lastCompiledPlan?.diagnostics ?? []) if (d.code === "DAG_CYCLE_DETECTED") d.task_ids.forEach((tid) => set.add(tid));
    return set;
  }, [store.lastCompiledPlan]);

  const { childrenMap, rootTasks, primaryParentMap } = useMemo(() => {
    const map = new Map<string, ChildLink[]>(), incoming = new Map<string, number>(), primaryParent = new Map<string, string>();
    store.tasks.forEach((task) => { map.set(task.id, []); incoming.set(task.id, 0); });
    const addLink = (pid: string, cid: string, edge?: TaskEdge) => {
      if (!taskMap.has(pid) || !taskMap.has(cid) || pid === cid) return;
      const list = map.get(pid)!, existing = list.find((item) => item.childId === cid);
      if (existing) { if (!existing.edge && edge) { existing.edge = edge; existing.kind = edge.kind; } return; }
      list.push({ childId: cid, edge, kind: edge?.kind ?? "hard_dependency" });
      incoming.set(cid, (incoming.get(cid) ?? 0) + 1);
      if (!primaryParent.has(cid)) primaryParent.set(cid, pid);
    };
    store.edges.forEach((e) => addLink(e.from_task_id, e.to_task_id, e));
    store.tasks.forEach((task) => { if (task.parent_task_id) addLink(task.parent_task_id, task.id); });
    for (const list of map.values()) list.sort((a, b) => { const ta = taskMap.get(a.childId), tb = taskMap.get(b.childId); return ta && tb ? compareTasks(ta, tb) : 0; });

    const roots = store.tasks.filter((task) => (incoming.get(task.id) ?? 0) === 0).sort(compareTasks);
    const reachable = new Set<string>();
    const markReachable = (startId: string) => {
      for (const q = [startId]; q.length > 0; ) {
        const cur = q.shift()!;
        if (reachable.has(cur)) continue;
        reachable.add(cur);
        for (const l of map.get(cur) ?? []) if (!reachable.has(l.childId)) q.push(l.childId);
      }
    };
    roots.forEach((r) => markReachable(r.id));
    const finalRoots = [...roots];
    for (const task of store.tasks.filter((item) => !reachable.has(item.id)).sort(compareTasks)) {
      if (!reachable.has(task.id)) { finalRoots.push(task); markReachable(task.id); }
    }
    return { childrenMap: map, rootTasks: finalRoots, primaryParentMap: primaryParent };
  }, [store.tasks, store.edges, taskMap]);

  const visibleTaskIds = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    const hasPriorityFilter = priorityFilter.length > 0;
    if (!q && !hasPriorityFilter) return null;
    const matched = new Set<string>();
    const visit = (id: string, stack: Set<string>): boolean => {
      if (stack.has(id)) return false;
      const task = taskMap.get(id);
      if (!task) return false;
      const next = new Set(stack).add(id);
      let hit = matchesTaskSearch(task, q) && matchesPriorityFilter(task, priorityFilter);
      for (const l of childrenMap.get(id) ?? []) if (visit(l.childId, next)) hit = true;
      if (hit) matched.add(id);
      return hit;
    };
    rootTasks.forEach((r) => visit(r.id, new Set()));
    return matched;
  }, [searchQuery, priorityFilter, taskMap, childrenMap, rootTasks]);

  const visibleRoots = useMemo(() => rootTasks.filter((r) => !visibleTaskIds || visibleTaskIds.has(r.id)), [rootTasks, visibleTaskIds]);

  const linearVisibleTaskIds = useMemo(() => {
    const byParent = new Map<string, string[]>();
    for (const [pid, links] of childrenMap.entries()) byParent.set(pid, links.map((l) => l.childId));
    return buildLinearTreeTaskOrder({ rootIds: visibleRoots.map((r) => r.id), childrenByParent: byParent, collapsedIds, visibleIds: visibleTaskIds, primaryParentByChild: primaryParentMap });
  }, [childrenMap, collapsedIds, primaryParentMap, visibleRoots, visibleTaskIds]);

  const uncollapse = (id: string) => setCollapsedIds((prev) => { if (!prev.has(id)) return prev; const n = new Set(prev); n.delete(id); return n; });
  const toggleCollapse = (id: string) => setCollapsedIds((prev) => { const n = new Set(prev); n.has(id) ? n.delete(id) : n.add(id); return n; });

  useEffect(() => {
    if (treeAction) setCollapsedIds(treeAction.kind === "expand" ? new Set() : new Set([...childrenMap.entries()].filter(([, k]) => k.length > 0).map(([id]) => id)));
  }, [treeAction, childrenMap]);

  useEffect(() => {
    const sel = store.selectedTaskId;
    if (!sel) return;
    const ancestors: string[] = [], seen = new Set<string>([sel]);
    for (let cur = primaryParentMap.get(sel); cur && !seen.has(cur); cur = primaryParentMap.get(cur)) { seen.add(cur); ancestors.push(cur); }
    if (ancestors.length > 0) setCollapsedIds((prev) => { if (!ancestors.some((id) => prev.has(id))) return prev; const n = new Set(prev); ancestors.forEach((id) => n.delete(id)); return n; });
    let raf2 = 0;
    const scroll = () => nodeRefs.current.get(sel)?.scrollIntoView({ behavior: "smooth", block: "nearest", inline: "nearest" });
    const raf1 = window.requestAnimationFrame(() => { if (nodeRefs.current.has(sel)) scroll(); else raf2 = window.requestAnimationFrame(scroll); });
    return () => { window.cancelAnimationFrame(raf1); if (raf2) window.cancelAnimationFrame(raf2); };
  }, [store.selectedTaskId, orientation, primaryParentMap]);

  useEffect(() => {
    if (orientation !== "horizontal") { setContentSize(null); return; }
    const el = canvasContentRef.current;
    if (!el) return;
    const update = () => setContentSize({ width: el.offsetWidth, height: el.offsetHeight });
    update();
    if (typeof ResizeObserver === "undefined") return;
    const obs = new ResizeObserver(update);
    obs.observe(el);
    return () => obs.disconnect();
  }, [orientation, visibleRoots.length, store.tasks.length, store.edges.length, collapsedIds]);

  useEffect(() => {
    if (orientation !== "horizontal") return;
    const c = scrollContainerRef.current;
    if (!c) return;
    const onWheel = (e: WheelEvent) => { if (e.ctrlKey || e.metaKey) { e.preventDefault(); setCanvasZoom((p) => stepCanvasZoom(p, e.deltaY < 0 ? "in" : "out")); } };
    c.addEventListener("wheel", onWheel, { passive: false });
    return () => c.removeEventListener("wheel", onWheel);
  }, [orientation]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey || (e.key !== "ArrowUp" && e.key !== "ArrowDown")) return;
      if (branchModal || linkModal || store.compileModalEntryIds || document.querySelector('[role="dialog"]') || isEditableKeyboardTarget(e.target) || linearVisibleTaskIds.length === 0) return;
      const nextId = resolveAdjacentTaskId(linearVisibleTaskIds, store.selectedTaskId, e.key === "ArrowDown" ? "next" : "prev");
      if (!nextId) return;
      e.preventDefault();
      if (nextId !== store.selectedTaskId) store.setSelectedTaskId(nextId);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [branchModal, linkModal, linearVisibleTaskIds, store]);

  const handleFitCanvas = useCallback(() => {
    const c = scrollContainerRef.current, content = canvasContentRef.current;
    if (!c || !content) { setCanvasZoom(CANVAS_ZOOM_DEFAULT); return; }
    setCanvasZoom(computeFitCanvasZoom(c.clientWidth, c.clientHeight, content.offsetWidth, content.offsetHeight, 48));
    c.scrollTo({ left: 0, top: 0, behavior: "smooth" });
  }, []);

  const onCanvasPointerDown = (e: React.PointerEvent<HTMLDivElement>) => {
    if (orientation !== "horizontal" || e.button !== 0 || (e.target as HTMLElement | null)?.closest('[data-task-card="true"], [data-canvas-control="true"], button, a, input, textarea, select, [role="button"]')) return;
    const c = scrollContainerRef.current;
    if (!c) return;
    panRef.current = { pointerId: e.pointerId, startX: e.clientX, startY: e.clientY, scrollLeft: c.scrollLeft, scrollTop: c.scrollTop, moved: false };
    try { e.currentTarget.setPointerCapture(e.pointerId); } catch { /* ignore */ }
    setIsPanning(true);
  };
  const onCanvasPointerMove = (e: React.PointerEvent<HTMLDivElement>) => {
    const pan = panRef.current, c = scrollContainerRef.current;
    if (!pan || pan.pointerId !== e.pointerId || !c) return;
    const dx = e.clientX - pan.startX, dy = e.clientY - pan.startY;
    if (Math.abs(dx) > 3 || Math.abs(dy) > 3) pan.moved = true;
    c.scrollLeft = pan.scrollLeft - dx;
    c.scrollTop = pan.scrollTop - dy;
  };
  const onCanvasPointerEnd = (e: React.PointerEvent<HTMLDivElement>) => {
    const pan = panRef.current;
    if (!pan || pan.pointerId !== e.pointerId) return;
    if (pan.moved) { suppressClickRef.current = true; window.setTimeout(() => { suppressClickRef.current = false; }, 0); }
    panRef.current = null;
    setIsPanning(false);
    try { if (e.currentTarget.hasPointerCapture(e.pointerId)) e.currentTarget.releasePointerCapture(e.pointerId); } catch { /* ignore */ }
  };

  const handleDeleteEdge = async (edgeId: string) => {
    try { await store.deleteEdge(edgeId); } catch (err) { store.notify("error", err instanceof Error ? err.message : t("断开连线失败", "Failed to remove edge")); }
  };

  const handleAddBranchSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!branchModal || !branchModal.title.trim() || branchModal.submitting) return;
    const cur = branchModal;
    setBranchModal({ ...cur, submitting: true });
    try {
      const parentTask = taskMap.get(cur.parentId);
      const res = await store.createSubtask(cur.parentId, {
        title: cur.title.trim(), description: cur.desc.trim(), created_by_type: "human", created_by_id: "human_director",
        priority: priorityLevelToWeight(cur.priorityLevel), priority_level: cur.priorityLevel,
        isolation_mode: parentTask?.isolation_mode === "read_only" ? "read_only" : "git_worktree", edge_kind: cur.edgeKind, write_scope: parseCsvList(cur.scope),
        metadata: { priority_level: cur.priorityLevel },
      });
      uncollapse(cur.parentId);
      setBranchModal(null);
      store.setSelectedTaskId(res.task.id);
    } catch (err) {
      store.notify("error", err instanceof Error ? err.message : t("创建分支任务失败", "Failed to create branch"));
      setBranchModal((prev) => (prev ? { ...prev, submitting: false } : null));
    }
  };

  const handleDecompose = async (task: TaskNode, remainingSlots: number) => {
    if (remainingSlots <= 0) return;
    try { await store.decomposeTask(task.id, { max_subtasks: remainingSlots, use_mock: false }); uncollapse(task.id); }
    catch (err) { store.notify("error", err instanceof Error ? err.message : t("AI 拆解失败", "AI decompose failed")); }
  };

  const handleLinkSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!linkModal || !linkModal.targetId || linkModal.submitting) return;
    const cur = linkModal;
    setLinkModal({ ...cur, submitting: true });
    try {
      await store.createEdge({ from_task_id: cur.parentId, to_task_id: cur.targetId, kind: cur.edgeKind });
      uncollapse(cur.parentId);
      setLinkModal(null);
    } catch (err) {
      store.notify("error", err instanceof Error ? err.message : t("关联分支失败", "Failed to link child branch"));
      setLinkModal((prev) => (prev ? { ...prev, submitting: false } : null));
    }
  };

  const linkCandidates = useMemo(() => {
    const pid = linkModal?.parentId;
    if (!pid) return [];
    const existing = new Set((childrenMap.get(pid) ?? []).map((c) => c.childId)), parentsMap = new Map<string, string[]>();
    for (const [fromId, links] of childrenMap.entries()) for (const l of links) pushList(parentsMap, l.childId, fromId);
    const ancestors = new Set<string>([pid]);
    for (const q = [pid]; q.length > 0; ) for (const p of parentsMap.get(q.shift()!) ?? []) if (!ancestors.has(p)) { ancestors.add(p); q.push(p); }
    return store.tasks.filter((task) => task.status !== "cancelled" && !ancestors.has(task.id) && !existing.has(task.id));
  }, [linkModal?.parentId, childrenMap, store.tasks]);

  const renderNodeCard = (task: TaskNode, isReferenceCopy = false) => {
    const effectiveStatus = resolveEffectiveStatus(task);
    const meta = TASK_STATUS_META[effectiveStatus] ?? TASK_STATUS_META.backlog;
    const selected = store.selectedTaskId === task.id;
    const isCycleNode = cycleTaskIds.has(task.id);
    const nonCancelledKids = (childrenMap.get(task.id) ?? []).filter((l) => { const c = taskMap.get(l.childId); return c && resolveEffectiveStatus(c) !== "cancelled"; });
    const childCount = nonCancelledKids.length;
    const doneKidsCount = nonCancelledKids.filter((l) => resolveEffectiveStatus(taskMap.get(l.childId)!) === "done").length;
    const inReviewKidsCount = nonCancelledKids.filter((l) => resolveEffectiveStatus(taskMap.get(l.childId)!) === "in_review").length;
    const isHuman = (task.created_by_type ?? "human") === "human";
    const remainingSlots = Math.max(0, MAX_CHILDREN_PER_PARENT - childCount);
    const isCollapsed = collapsedIds.has(task.id);
    const requiresConfirm = (childCount === 0 || task.approval_policy === "on_complete" || task.approval_policy === "always") && effectiveStatus !== "in_review";
    const activity = store.taskActivityById[task.id] as LiveActivityView | undefined;
    const childConflicts = childConflictsByParentId.get(task.id) ?? [];
    const relevantConflicts = childCount > 0 ? [...childConflicts, ...(activeConflictsByTaskId.get(task.id) ?? [])] : (activeConflictsByTaskId.get(task.id) ?? []);
    const isDecomposing = Boolean(store.decomposingTaskIds[task.id]) || Boolean(activity?.phase === "decomposing" && activity.active);
    const { stage: parentStage, mergeProgress } = resolveParentPhase({ isDecomposing, activity, childCount, doneChildCount: doneKidsCount, effectiveStatus, conflicts: relevantConflicts });
    const resolved = resolveReadableTaskTitle(task);
    const taskSchedule = extractTaskSchedule(task, store.schedulesByTaskId);
    const metaSummary = [`${authorLabel(task.created_by_type)}${isHuman ? ` ${childCount}/${MAX_CHILDREN_PER_PARENT}` : ""}`, task.preferred_provider ? `${task.preferred_provider[0].toUpperCase()}${task.preferred_provider.slice(1)}` : null].filter(Boolean).join(" · ");

    const frameCls = isCycleNode ? `${RING}border-rose-500 ring-rose-500/30`
      : selected ? `${RING}border-indigo-500 ring-indigo-500/30`
        : (parentStage && STAGE_FRAME[parentStage]) || ((Boolean(activity?.active) || isDecomposing) ? "border-indigo-400 shadow-sm ring-1 ring-indigo-500/30 dark:border-indigo-500/30"
          : effectiveStatus === "done" ? "border-emerald-300 shadow-2xs hover:border-emerald-400 hover:shadow-sm dark:border-emerald-500/30 dark:hover:border-emerald-500/30"
            : effectiveStatus === "in_review" ? "border-violet-300 shadow-2xs hover:border-violet-400 hover:shadow-sm dark:border-violet-500/30"
              : `${meta.borderClass} shadow-2xs hover:border-zinc-300 hover:shadow-sm dark:hover:border-zinc-700`);

    return (
      <div
        ref={!isReferenceCopy ? (el) => { el ? nodeRefs.current.set(task.id, el) : nodeRefs.current.delete(task.id); } : undefined}
        data-task-card="true"
        data-task-id={task.id}
        onClick={() => store.setSelectedTaskId(task.id)}
        className={`lk-card group relative cursor-pointer p-3.5 transition dark:bg-zinc-900 ${orientation === "horizontal" ? "w-72 shrink-0" : "w-full max-w-2xl"} ${frameCls} ${isReferenceCopy ? "border-dashed opacity-80" : ""}`}
      >
        <div className="flex items-start justify-between gap-2">
          <div className="flex min-w-0 flex-1 items-start gap-2">
            {effectiveStatus === "done"
              ? <span title={taskStatusLabel(effectiveStatus, false)} className="mt-0.5 inline-flex shrink-0"><CheckCircle2 className="h-3.5 w-3.5 text-emerald-500" /></span>
              : <span title={taskStatusLabel(effectiveStatus, false)} className={`mt-1.5 h-2 w-2 shrink-0 rounded-full ${(parentStage && STAGE_DOT[parentStage]) || meta.dotClass}`} />}
            <h4 title={resolved.fullTitle} className="line-clamp-2 min-w-0 flex-1 text-[13px] font-medium leading-snug lk-tx-strong">{resolved.displayTitle}</h4>
          </div>
          <div className="flex shrink-0 items-center gap-1">
            {isCycleNode && <span title={t("检测到循环依赖", "Cycle detected")} className="inline-flex rounded-md bg-rose-500/10 p-1 text-rose-500"><AlertTriangle className="h-3 w-3" /></span>}
            {!isReferenceCopy && childCount > 0 && (
              <button type="button" onClick={(e) => { e.stopPropagation(); toggleCollapse(task.id); }} title={isCollapsed ? t("展开子分支", "Expand branches") : t("折叠子分支", "Collapse branches")} className="lk-pill gap-0.5 border-transparent bg-zinc-100 px-1.5 font-mono text-zinc-500 hover:bg-zinc-200 hover:text-zinc-900 dark:bg-zinc-800 dark:text-zinc-400 dark:hover:bg-zinc-700">
                {isCollapsed ? <ChevronRight className="h-3 w-3" /> : <ChevronDown className="h-3 w-3" />}<span>{childCount}</span>
              </button>
            )}
          </div>
        </div>

        {task.description && <p className="mt-1.5 line-clamp-1 pl-4 lk-muted">{task.description}</p>}

        <div className="mt-2 flex flex-wrap items-center gap-1.5 pl-4">
          <PriorityBadge task={task} compact />
          <TaskStatusPill status={effectiveStatus} />
          {taskSchedule && <ScheduleBadge schedule={taskSchedule} compact />}
          {parentStage && <TaskPhasePill kind={parentStage} progress={mergeProgress} compact />}
          {effectiveStatus === "in_review" && (
            <button type="button" onClick={(e) => { e.stopPropagation(); store.setSelectedTaskId(task.id); store.setActiveTab("approvals"); }} title={pendingApprovalByTaskId.has(task.id) ? t("点击前往审批队列进行验收", "Click to open Approvals and review") : t("前往审批队列查看", "Open Approvals queue")} className="lk-badge bg-amber-500/10 px-1.5 text-amber-700 ring-1 ring-amber-500/30 transition hover:bg-amber-500/20 dark:bg-amber-500/10 dark:text-amber-300">
              <Shield className="h-2.5 w-2.5" />{t("待验收", "Needs Review")}
            </button>
          )}
          <span className="truncate text-[10px] text-zinc-400">{metaSummary}</span>
          {requiresConfirm && <span title={t("叶子节点完成后需人工验收", "Requires human confirmation")} className="inline-flex items-center text-amber-500"><Shield className="h-3 w-3" /></span>}
          {isReferenceCopy && <span className="rounded bg-sky-500/10 px-1.5 py-0.5 text-[10px] text-sky-600 dark:text-sky-300">{t("引用", "Ref")}</span>}
        </div>

        {childCount > 0 && (
          <div className="mt-2 space-y-1 pl-4">
            <div className="lk-row-between text-[10px]">
              <span className="font-medium lk-tx-sub">{t(`已完成 ${doneKidsCount}/${childCount}`, `Done ${doneKidsCount}/${childCount}`)}</span>
              <div className="flex items-center gap-1.5">
                {inReviewKidsCount > 0 && <span className="font-medium text-violet-600 dark:text-violet-300">{t(`待验收 ${inReviewKidsCount}`, `Review ${inReviewKidsCount}`)}</span>}
                {childConflicts.length > 0 && <span className="font-medium text-amber-600 dark:text-amber-300">{t(`冲突 ${childConflicts.length}`, `Conflicts ${childConflicts.length}`)}</span>}
              </div>
            </div>
            <div className="flex h-1.5 w-full overflow-hidden rounded-full bg-zinc-100 dark:bg-zinc-800">
              <div className="h-full bg-emerald-500 transition-all duration-300" style={{ width: `${Math.round((doneKidsCount / childCount) * 100)}%` }} />
              {inReviewKidsCount > 0 && <div className="h-full bg-violet-400 transition-all duration-300" style={{ width: `${Math.round((inReviewKidsCount / childCount) * 100)}%` }} />}
            </div>
          </div>
        )}

        {activity && <div className="pl-4"><TaskConversationBadge activity={activity} taskStatus={effectiveStatus} variant="compact" onCopied={(cid) => store.notify("info", t(`已复制对话 ID ${shortId(cid)}`, `Copied conversation ID ${shortId(cid)}`))} /></div>}

        <div className="mt-2.5 flex items-center justify-between gap-1.5 border-t border-zinc-100 pt-2 dark:border-zinc-800">
          <div className={`flex items-center gap-1 transition-opacity ${selected || isDecomposing ? "opacity-100" : HOVER_REVEAL}`}>
            {isHuman && remainingSlots > 0 && !isReferenceCopy && (
              <>
                <button type="button" onClick={(e) => { e.stopPropagation(); setBranchModal({ parentId: task.id, title: "", desc: "", scope: "", edgeKind: "hard_dependency", priorityLevel: resolveTaskPriorityLevel(task), advanced: false, submitting: false }); }} title={t("添加子分支", "Add child branch")} className="lk-btn-ghost gap-0.5 rounded-md px-1.5 py-1 text-[11px]"><Plus className="h-3 w-3" />{t("分支", "Branch")}</button>
                <button type="button" disabled={isDecomposing} onClick={(e) => { e.stopPropagation(); void handleDecompose(task, remainingSlots); }} title={t("AI 自动拆解子任务", "AI decompose")} className="inline-flex items-center gap-0.5 rounded-md px-1.5 py-1 text-[11px] font-medium text-zinc-500 transition hover:bg-violet-500/20 hover:text-violet-600 disabled:opacity-40 dark:text-zinc-400 dark:hover:text-violet-300"><Sparkles className="h-3 w-3" />{isDecomposing ? t("拆解中", "AI...") : t("拆解", "AI")}</button>
                <button type="button" onClick={(e) => { e.stopPropagation(); setLinkModal({ parentId: task.id, targetId: "", edgeKind: "hard_dependency", submitting: false }); }} title={t("关联已有任务", "Link existing task")} className="lk-icon-btn h-6 w-6 rounded-md"><GitMerge className="h-3 w-3" /></button>
              </>
            )}
          </div>
          <TaskRunButton status={effectiveStatus} selected={selected} onRun={() => store.setCompileModalEntryIds([task.id])} />
        </div>
      </div>
    );
  };

  const renderCycleChip = (childId: string) => (
    <div className="inline-flex items-center gap-1.5 rounded-xl border border-rose-500/30 bg-rose-500/10 px-3 py-1.5 text-xs font-medium text-rose-600 dark:text-rose-300">
      <AlertTriangle className="h-3.5 w-3.5" /><span>{t("循环:", "Cycle:")} {taskMap.get(childId)?.title ?? childId}</span>
    </div>
  );

  const renderBranch = (taskId: string, depth: number, ancestors: Set<string>, isSecondaryRef = false, incomingLink?: ChildLink) => {
    const task = taskMap.get(taskId);
    if (!task || (visibleTaskIds && !visibleTaskIds.has(taskId))) return null;
    const rawLinks = (childrenMap.get(taskId) ?? []).filter((l) => !visibleTaskIds || visibleTaskIds.has(l.childId));
    const showChildren = !isSecondaryRef && !collapsedIds.has(taskId) && rawLinks.length > 0;
    const nextAncestors = new Set(ancestors).add(taskId);
    const parentAct = store.taskActivityById[taskId] as LiveActivityView | undefined;

    if (orientation === "outline") {
      return (
        <div className="space-y-2">
          {incomingLink && (
            <div className="flex items-center gap-1.5 text-[10px] text-zinc-400">
              <ArrowRight className="h-3 w-3" />
              <span className={`rounded-full px-1.5 py-0.5 font-medium ${EDGE_COLORS[incomingLink.kind].pill}`}>{edgeKindLabel(incomingLink.kind)}</span>
              {incomingLink.edge && <button type="button" onClick={() => void handleDeleteEdge(incomingLink.edge!.id)} title={t("断开连线", "Remove edge")} className="rounded p-0.5 text-zinc-400 hover:text-rose-500"><Trash2 className="h-3 w-3" /></button>}
            </div>
          )}
          {renderNodeCard(task, isSecondaryRef)}
          {showChildren && (
            <div className="ml-5 space-y-2.5 border-l border-zinc-200 pl-5 pt-1 dark:border-zinc-800">
              {rawLinks.map((link, idx) => {
                const isCycle = nextAncestors.has(link.childId);
                const isShared = !isCycle && primaryParentMap.get(link.childId) !== undefined && primaryParentMap.get(link.childId) !== taskId;
                return <div key={`${taskId}-${link.childId}-${link.edge?.id ?? idx}`}>{isCycle ? renderCycleChip(link.childId) : renderBranch(link.childId, depth + 1, nextAncestors, isShared, link)}</div>;
              })}
            </div>
          )}
        </div>
      );
    }

    return (
      <div className="flex items-center">
        {renderNodeCard(task, isSecondaryRef)}
        {showChildren && (
          <div className="flex items-center">
            <div className="h-px w-6 shrink-0 bg-zinc-300 dark:bg-zinc-700" />
            <div className="flex flex-col">
              {rawLinks.map((link, idx) => {
                const isCycle = nextAncestors.has(link.childId);
                const isShared = !isCycle && primaryParentMap.get(link.childId) !== undefined && primaryParentMap.get(link.childId) !== taskId;
                const colors = EDGE_COLORS[isCycle ? "cycle" : link.kind];
                const childTask = taskMap.get(link.childId), childStatus = childTask ? resolveEffectiveStatus(childTask) : undefined;
                const childAct = store.taskActivityById[link.childId] as LiveActivityView | undefined;
                const isMerging = Boolean(parentAct?.activeMergeTaskIds?.includes(link.childId)) || (childAct?.phase === "merging" && Boolean(childAct.active));
                const lineCls = isCycle ? colors.line : (activeConflictsByTaskId.get(link.childId)?.length ?? 0) > 0 ? "bg-amber-400 dark:bg-amber-400" : isMerging ? "bg-cyan-400 dark:bg-cyan-400 animate-pulse" : childStatus === "done" ? "bg-emerald-400 dark:bg-emerald-500" : childStatus === "in_review" ? "bg-violet-400 dark:bg-violet-500" : colors.line;
                const showPill = link.kind !== "hard_dependency" || isCycle;
                const edgeLabel = isCycle ? t("循环", "Cycle") : link.kind === "artifact_handoff" ? t("交接", "Handoff") : link.kind === "soft_context" ? t("上下文", "Context") : edgeKindLabel(link.kind);
                return (
                  <div key={`${taskId}-${link.childId}-${link.edge?.id ?? idx}`} className="relative flex items-center py-2 pl-20">
                    {rawLinks.length > 1 && <div className={`absolute left-0 w-px bg-zinc-300 dark:bg-zinc-700 ${idx === 0 ? "top-1/2 bottom-0" : idx === rawLinks.length - 1 ? "top-0 bottom-1/2" : "top-0 bottom-0"}`} />}
                    <div className={`absolute left-0 top-1/2 h-px w-20 -translate-y-1/2 ${link.kind === "soft_context" ? "border-t border-dashed border-sky-400 bg-transparent" : lineCls}`} />
                    <div className="group/edge absolute left-0 top-1/2 z-10 flex h-7 w-20 -translate-y-1/2 items-center justify-center">
                      {showPill ? (
                        <span title={edgeKindLabel(link.kind)} className={`inline-flex items-center whitespace-nowrap rounded-full px-1.5 py-0.5 text-[9px] font-medium backdrop-blur ${colors.pill}`}>
                          <span>{edgeLabel}</span>
                          {link.edge && <button type="button" onClick={(e) => { e.stopPropagation(); void handleDeleteEdge(link.edge!.id); }} aria-label={t("断开连线", "Remove edge")} title={t("断开连线", "Remove edge")} className={EDGE_DEL_PILL}><X className="h-2.5 w-2.5 shrink-0" /></button>}
                        </span>
                      ) : link.edge && (
                        <button type="button" onClick={(e) => { e.stopPropagation(); void handleDeleteEdge(link.edge!.id); }} aria-label={t("断开连线", "Remove edge")} title={t("断开连线", "Remove edge")} className="rounded-full bg-white/90 p-1 text-zinc-400 shadow-xs transition hover:text-rose-500 focus-visible:opacity-100 sm:[@media(hover:hover)]:opacity-0 sm:group-hover/edge:opacity-100 dark:bg-zinc-900"><X className="h-2.5 w-2.5" /></button>
                      )}
                    </div>
                    {isCycle ? renderCycleChip(link.childId) : renderBranch(link.childId, depth + 1, nextAncestors, isShared)}
                  </div>
                );
              })}
            </div>
          </div>
        )}
      </div>
    );
  };

  const branchParent = branchModal ? taskMap.get(branchModal.parentId) : null;
  const linkParent = linkModal ? taskMap.get(linkModal.parentId) : null;
  const scaledWrapperStyle = orientation === "horizontal" && canvasZoom !== 1 && contentSize ? { width: Math.ceil(contentSize.width * canvasZoom), height: Math.ceil(contentSize.height * canvasZoom) } : undefined;
  const edgeKindOptions = EDGE_OPTS.map(([v, zh, en]) => <option key={v} value={v}>{t(zh, en)}</option>);

  return (
    <div className="relative flex h-full flex-col overflow-hidden bg-zinc-50 dark:bg-zinc-950">
      {showLegend && (
        <div data-canvas-control="true" className="lk-panel absolute right-4 top-3 z-20 w-56 bg-white p-3 text-[11px] shadow-lg backdrop-blur-md dark:bg-zinc-900">
          <div className="mb-2 font-medium lk-tx">{t("依赖连线说明", "Edge Types")}</div>
          <div className="space-y-1.5 lk-tx-sub">
            {([["h-0.5 w-5 bg-zinc-400", t("硬依赖", "Hard Dependency")], ["h-0.5 w-5 bg-teal-500", t("产物交接", "Artifact Handoff")], ["h-0.5 w-5 border-t-2 border-dashed border-sky-400", t("软上下文", "Soft Context")], ["h-0.5 w-5 bg-emerald-500", t("已完成子分支", "Completed Branch")], ["h-0.5 w-5 bg-cyan-400", t("正在合并子分支", "Active Merge Flow")]] as const).map(([cls, label]) => (
              <div key={label} className="lk-row"><span className={`inline-block ${cls}`} /><span>{label}</span></div>
            ))}
          </div>
          <div className="mt-2.5 border-t border-zinc-100 pt-2 dark:border-zinc-800">
            <div className="mb-1.5 font-medium lk-tx">{t("父节点阶段边框", "Parent Phase Rings")}</div>
            <div className="space-y-1 lk-tx-sub">
              {([["border-cyan-400", t("青色：合并子分支中", "Cyan: Merging Branches")], ["border-amber-400", t("琥珀：合并冲突协同中", "Amber: Resolving Conflict")], ["border-sky-400", t("天蓝：父节点合并优化中", "Sky: Optimizing Rollup")]] as const).map(([cls, label]) => (
                <div key={label} className="lk-row"><span className={`inline-block h-2.5 w-2.5 rounded-full border-2 ${cls}`} /><span>{label}</span></div>
              ))}
            </div>
          </div>
          <p className="mt-2 border-t border-zinc-100 pt-2 text-[10px] text-zinc-400 dark:border-zinc-800">
            {t("自顶向下拆解（每层 ≤ 3），自底向上执行并人工验收。支持拖拽画布、Ctrl/⌘+滚轮缩放与 ↑/↓ 切换节点。", "Top-down plan (≤ 3/layer), bottom-up build with human review. Drag canvas to pan, Ctrl/⌘+wheel to zoom, ↑/↓ to navigate.")}
          </p>
        </div>
      )}

      {orientation === "horizontal" && visibleRoots.length > 0 && (
        <div data-canvas-control="true" className="lk-panel absolute bottom-4 right-4 z-20 inline-flex items-center gap-0.5 bg-white p-1 text-[11px] shadow-md backdrop-blur-md dark:bg-zinc-900">
          <button type="button" disabled={canvasZoom <= CANVAS_ZOOM_MIN} onClick={() => setCanvasZoom((p) => stepCanvasZoom(p, "out"))} title={t("缩小画布 (Ctrl/⌘ + 滚轮)", "Zoom out (Ctrl/⌘ + Wheel)")} aria-label={t("缩小画布", "Zoom out")} className="lk-icon-btn h-6 w-6 text-sm leading-none">−</button>
          <button type="button" onClick={() => setCanvasZoom(CANVAS_ZOOM_DEFAULT)} title={t("重置为 100%", "Reset zoom to 100%")} className="min-w-[44px] rounded-lg px-1.5 py-0.5 text-center lk-mono-xs font-medium text-zinc-700 transition hover:bg-zinc-100 dark:text-zinc-200 dark:hover:bg-zinc-800">{Math.round(canvasZoom * 100)}%</button>
          <button type="button" disabled={canvasZoom >= CANVAS_ZOOM_MAX} onClick={() => setCanvasZoom((p) => stepCanvasZoom(p, "in"))} title={t("放大画布 (Ctrl/⌘ + 滚轮)", "Zoom in (Ctrl/⌘ + Wheel)")} aria-label={t("放大画布", "Zoom in")} className="lk-icon-btn h-6 w-6"><Plus className="h-3 w-3" /></button>
          <span className="mx-0.5 h-3.5 w-px bg-zinc-200 dark:bg-zinc-700" aria-hidden="true" />
          <button type="button" onClick={handleFitCanvas} title={t("复位适配画布", "Fit & reset view")} aria-label={t("复位适配画布", "Fit & reset view")} className="lk-btn-ghost h-6 gap-1 px-1.5 text-[10px]"><Maximize2 className="h-3 w-3" /><span className="hidden sm:inline">{t("适配", "Fit")}</span></button>
        </div>
      )}

      <div
        ref={scrollContainerRef}
        onPointerDown={onCanvasPointerDown}
        onPointerMove={onCanvasPointerMove}
        onPointerUp={onCanvasPointerEnd}
        onPointerCancel={onCanvasPointerEnd}
        onClick={() => { if (!suppressClickRef.current && showLegend) onCloseLegend(); }}
        className={`flex-1 overflow-auto p-6 ${orientation === "horizontal" && visibleRoots.length > 0 ? (isPanning ? "cursor-grabbing select-none" : "cursor-grab") : ""}`}
      >
        {visibleRoots.length === 0 ? (
          <EmptyState
            className="mx-auto mt-16 max-w-sm bg-white dark:bg-zinc-900"
            icon={<GitBranch className="h-7 w-7" />}
            title={store.tasks.length === 0 ? t("暂无任务", "No Tasks Yet") : t("没有匹配的任务", "No Matching Tasks")}
            description={store.tasks.length === 0 ? t("创建一个根任务，然后逐层拆解子分支开始协同执行。", "Create a root task and decompose it into branches.") : t("尝试清空筛选词查看全部任务。", "Clear the search filter to see all tasks.")}
            action={store.tasks.length === 0 ? <button type="button" onClick={onCreateRootTask} className="lk-btn-primary"><Plus className="h-3.5 w-3.5" /> {t("新建任务", "New Task")}</button> : <button type="button" onClick={() => { onClearSearch(); onClearPriorityFilter?.(); }} className="lk-btn-secondary">{t("清空筛选", "Clear Filter")}</button>}
          />
        ) : orientation === "horizontal" ? (
          <div style={scaledWrapperStyle} className="min-w-full">
            <div ref={canvasContentRef} style={{ transform: canvasZoom === 1 ? undefined : `scale(${canvasZoom})`, transformOrigin: "top left" }} className="inline-flex min-w-full flex-col gap-8 pb-12">
              {visibleRoots.map((root) => <div key={root.id}>{renderBranch(root.id, 0, new Set())}</div>)}
            </div>
          </div>
        ) : (
          <div className="mx-auto max-w-3xl space-y-6 pb-8">
            {visibleRoots.map((root) => <div key={root.id}>{renderBranch(root.id, 0, new Set())}</div>)}
          </div>
        )}
      </div>

      {branchModal && branchParent && (
        <ModalShell
          onClose={() => setBranchModal(null)}
          onSubmit={handleAddBranchSubmit}
          maxWidthClass="max-w-md"
          title={t("添加子分支", "Add Subtask Branch")}
          subtitle={resolveReadableTaskTitle(branchParent).displayTitle}
          footer={<><button type="button" onClick={() => setBranchModal(null)} className="lk-btn-ghost">{t("取消", "Cancel")}</button><button type="submit" disabled={branchModal.submitting || !branchModal.title.trim()} title={t("支持 Ctrl/⌘+Enter 快捷提交", "Press Ctrl/⌘+Enter to submit")} className="lk-btn-primary">{branchModal.submitting ? t("创建中...", "Creating...") : t("添加分支", "Add Branch")}</button></>}
        >
          <div className="space-y-3 text-xs">
            <div className="space-y-1.5">
              <input required autoFocus value={branchModal.title} onChange={(e) => setBranchModal({ ...branchModal, title: e.target.value })} placeholder={t("子分支标题...", "Branch title...")} className="lk-input px-3 py-2 text-sm font-medium placeholder:font-normal" />
              <AutoTitleBanner title={branchModal.title} description={branchModal.desc} store={store} message={t("子标题较长，可一键精简并将原文保留至描述", "Title is long — auto-distill and keep full text in description")} onApply={(title, desc) => setBranchModal((m) => (m ? { ...m, title, desc } : null))} />
            </div>
            <textarea rows={2} value={branchModal.desc} onChange={(e) => setBranchModal({ ...branchModal, desc: e.target.value })} placeholder={t("目标说明或验收标准（可选）...", "Goal or criteria (optional)...")} className="lk-input px-3 py-2" />
            <Field label={t("优先级", "Priority")}>
              <PrioritySelector value={branchModal.priorityLevel} onChange={(lvl) => setBranchModal({ ...branchModal, priorityLevel: lvl })} />
            </Field>
            <button type="button" onClick={() => setBranchModal({ ...branchModal, advanced: !branchModal.advanced })} className="inline-flex items-center gap-1 text-[11px] font-medium text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200">
              <ChevronDown className={`h-3.5 w-3.5 transition-transform ${branchModal.advanced ? "rotate-180" : ""}`} />{t("更多选项（依赖类型、写入范围）", "More options (dependency, scope)")}
            </button>
            {branchModal.advanced && (
              <div className="lk-subcard grid grid-cols-2 gap-2.5 p-3">
                <Field label={t("依赖类型", "Dependency")}><select value={branchModal.edgeKind} onChange={(e) => setBranchModal({ ...branchModal, edgeKind: e.target.value as EdgeKind })} className="lk-input">{edgeKindOptions}</select></Field>
                <Field label={t("写入范围", "Write Scope")}><input value={branchModal.scope} onChange={(e) => setBranchModal({ ...branchModal, scope: e.target.value })} placeholder="web/src/**" className="lk-input lk-mono-xs" /></Field>
              </div>
            )}
          </div>
        </ModalShell>
      )}

      {linkModal && linkParent && (
        <ModalShell
          onClose={() => setLinkModal(null)}
          onSubmit={handleLinkSubmit}
          maxWidthClass="max-w-md"
          title={t("关联已有任务", "Link Existing Task")}
          subtitle={resolveReadableTaskTitle(linkParent).displayTitle}
          footer={<><button type="button" onClick={() => setLinkModal(null)} className="lk-btn-ghost">{t("取消", "Cancel")}</button>{linkCandidates.length > 0 && <button type="submit" disabled={linkModal.submitting || !linkModal.targetId} title={t("支持 Ctrl/⌘+Enter 快捷提交", "Press Ctrl/⌘+Enter to submit")} className="lk-btn-primary">{linkModal.submitting ? t("关联中...", "Linking...") : t("确认关联", "Link")}</button>}</>}
        >
          {linkCandidates.length === 0 ? (
            <EmptyState className="py-6" title={t("暂无其他可关联的任务。", "No other tasks available to link.")} />
          ) : (
            <div className="space-y-3 text-xs">
              <Field label={t("选择任务", "Task")}>
                <select autoFocus required value={linkModal.targetId} onChange={(e) => setLinkModal({ ...linkModal, targetId: e.target.value })} className="lk-input py-2">
                  <option value="">{t("请选择...", "Choose a task...")}</option>
                  {linkCandidates.map((cand) => { const r = resolveReadableTaskTitle(cand); return <option key={cand.id} value={cand.id} title={r.fullTitle}>{r.displayTitle}</option>; })}
                </select>
              </Field>
              <Field label={t("依赖类型", "Dependency")}><select value={linkModal.edgeKind} onChange={(e) => setLinkModal({ ...linkModal, edgeKind: e.target.value as EdgeKind })} className="lk-input py-2">{edgeKindOptions}</select></Field>
            </div>
          )}
        </ModalShell>
      )}
    </div>
  );
}
