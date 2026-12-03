import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle, CheckCircle2, ChevronDown, ChevronRight, CornerDownRight, GitBranch, Link2, Loader2, Maximize2, Minus, Play, Plus, ShieldCheck, Sparkles, Trash2, Unlink,
} from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import {
  MAX_CHILDREN_PER_PARENT, type ApprovalRequest, type EdgeKind, type RunStep, type TaskEdge, type TaskNode, type TaskStatus, type WorktreeMergeConflict,
} from "../../types";
import { ModalShell } from "../shared/ModalShell";
import { TASK_STATUS_META, TaskPhasePill, TaskStatusPill, type TaskPhasePillKind } from "../shared/StatusBadges";
import { TaskConversationBadge, type LiveActivityView } from "../shared/TaskConversationBadge";
import {
  CANVAS_ZOOM_DEFAULT, CANVAS_ZOOM_MAX, CANVAS_ZOOM_MIN, buildLinearTreeTaskOrder, computeFitCanvasZoom, isEditableKeyboardTarget, resolveAdjacentTaskId, stepCanvasZoom,
} from "../../utils/taskInteraction";
import { isOverlyLongTaskTitle, resolveReadableTaskTitle } from "../../utils/taskTitle";

type TreeOrientation = "horizontal" | "outline";

interface TaskTreeViewProps {
  store: LokiroStore;
  orientation: TreeOrientation;
  searchQuery: string;
  onClearSearch: () => void;
  treeAction: { kind: "expand" | "collapse"; seq: number } | null;
  showLegend: boolean;
  onCloseLegend: () => void;
  onCreateRootTask: () => void;
}

interface ChildLink { childId: string; edge?: TaskEdge; kind: EdgeKind; }

function edgeColorClasses(kind: EdgeKind, isCycle: boolean) {
  if (isCycle) {
    return { line: "bg-rose-500", pill: "bg-rose-500/10 text-rose-600 dark:text-rose-400" };
  }
  if (kind === "artifact_handoff") {
    return { line: "bg-teal-500/70 dark:bg-teal-400/60", pill: "bg-teal-500/10 text-teal-700 dark:text-teal-300" };
  }
  if (kind === "soft_context") {
    return { line: "bg-sky-400/70", pill: "bg-sky-500/10 text-sky-700 dark:text-sky-300" };
  }
  return { line: "bg-zinc-300 dark:bg-zinc-700", pill: "bg-zinc-100 text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400" };
}

export function TaskTreeView({
  store, orientation, searchQuery, onClearSearch, treeAction, showLegend, onCloseLegend, onCreateRootTask,
}: TaskTreeViewProps) {
  const { t, locale, edgeKindLabel, taskStatusLabel, authorLabel } = useI18n();
  const [collapsedIds, setCollapsedIds] = useState<Set<string>>(() => new Set());

  // Quick Add Child Branch Modal
  const [addingParentId, setAddingParentId] = useState<string | null>(null);
  const [showBranchAdvanced, setShowBranchAdvanced] = useState(false);
  const [branchTitle, setBranchTitle] = useState("");
  const [branchDesc, setBranchDesc] = useState("");
  const [branchScope, setBranchScope] = useState("");
  const [branchEdgeKind, setBranchEdgeKind] = useState<EdgeKind>("hard_dependency");
  const [branchSubmitting, setBranchSubmitting] = useState(false);
  const [generatingBranchTitle, setGeneratingBranchTitle] = useState(false);

  // Link Existing Task as Child Modal
  const [linkingParentId, setLinkingParentId] = useState<string | null>(null);
  const [linkTargetId, setLinkTargetId] = useState("");
  const [linkEdgeKind, setLinkEdgeKind] = useState<EdgeKind>("hard_dependency");
  const [linkSubmitting, setLinkSubmitting] = useState(false);

  // Selected node auto-scroll & horizontal canvas pan/zoom state
  const nodeRefs = useRef<Map<string, HTMLDivElement>>(new Map());
  const scrollContainerRef = useRef<HTMLDivElement | null>(null);
  const canvasContentRef = useRef<HTMLDivElement | null>(null);
  const panStateRef = useRef<{
    pointerId: number;
    startX: number;
    startY: number;
    scrollLeft: number;
    scrollTop: number;
    moved: boolean;
  } | null>(null);
  const suppressCanvasClickRef = useRef(false);
  const [isPanning, setIsPanning] = useState(false);
  const [canvasZoom, setCanvasZoom] = useState<number>(CANVAS_ZOOM_DEFAULT);
  const [contentSize, setContentSize] = useState<{ width: number; height: number } | null>(null);

  const taskMap = useMemo(
    () => new Map(store.tasks.map((task) => [task.id, task])),
    [store.tasks]
  );

  const activeLiveRun = useMemo(() => {
    const selected = store.activeRunId ? store.runs.find((r) => r.id === store.activeRunId) : undefined;
    if (selected && (selected.status === "running" || selected.status === "waiting_approval")) { return selected; }
    return store.runs.find(
      (r) => r.status === "running" || r.status === "waiting_approval"
    );
  }, [store.activeRunId, store.runs]);

  const runStepByTaskId = useMemo(() => {
    const map = new Map<string, RunStep>();
    if (!activeLiveRun) return map;
    for (const step of store.runSteps) {
      if (step.run_id === activeLiveRun.id) { map.set(step.task_id, step); }
    }
    return map;
  }, [activeLiveRun, store.runSteps]);

  const pendingApprovalByTaskId = useMemo(() => {
    const map = new Map<string, ApprovalRequest>();
    for (const appr of store.approvals) {
      if (
        appr.status === "pending" &&
        appr.kind === "task_completion" &&
        appr.task_id &&
        (!activeLiveRun || !appr.run_id || appr.run_id === activeLiveRun.id)
      ) { map.set(appr.task_id, appr); }
    }
    return map;
  }, [activeLiveRun, store.approvals]);

  const { activeConflictsByTaskId, childConflictsByParentId } = useMemo(() => {
    const byTask = new Map<string, WorktreeMergeConflict[]>();
    const byParent = new Map<string, WorktreeMergeConflict[]>();
    for (const conflict of store.worktreeConflicts) {
      if (conflict.status === "resolved") continue;
      const list = byTask.get(conflict.incoming_task_id) ?? [];
      list.push(conflict);
      byTask.set(conflict.incoming_task_id, list);

      const childTask = taskMap.get(conflict.incoming_task_id);
      if (childTask?.parent_task_id) { const pList = byParent.get(childTask.parent_task_id) ?? []; pList.push(conflict); byParent.set(childTask.parent_task_id, pList); }
    }
    return { activeConflictsByTaskId: byTask, childConflictsByParentId: byParent };
  }, [store.worktreeConflicts, taskMap]);

  const resolveEffectiveStatus = (task: TaskNode): TaskStatus => {
    let st: TaskStatus = task.status;
    if (activeLiveRun) {
      const step = runStepByTaskId.get(task.id);
      if (step && step.status !== st) {
        const progressRank: Record<TaskStatus, number> = { backlog: 0, blocked: 1, ready: 2, claimed: 3, running: 4, in_review: 5, done: 6, failed: 6, cancelled: 6 };
        // Smoothly align when active runStep transitioned ahead of task list refresh
        if (
          step.status === "in_review" ||
          step.status === "done" ||
          step.status === "failed" ||
          (step.status === "running" && progressRank[st] < progressRank.running) ||
          (step.status === "claimed" && progressRank[st] < progressRank.claimed) ||
          (step.status === "ready" && (st === "blocked" || st === "backlog"))
        ) {
          if (progressRank[step.status] >= progressRank[st]) { st = step.status; }
        }
      }
    }
    if (
      pendingApprovalByTaskId.has(task.id) &&
      (st === "claimed" || st === "running" || st === "ready")
    ) { st = "in_review"; }
    return st;
  };

  const cycleTaskIds = useMemo(() => {
    const set = new Set<string>();
    const diags = store.lastCompiledPlan?.diagnostics ?? [];
    for (const d of diags) {
      if (d.code === "DAG_CYCLE_DETECTED") { for (const tid of d.task_ids) set.add(tid); }
    }
    return set;
  }, [store.lastCompiledPlan]);

  // Build parent -> ordered children map and identify root tasks
  const { childrenMap, rootTasks, primaryParentMap } = useMemo(() => {
    const map = new Map<string, ChildLink[]>();
    const incomingCount = new Map<string, number>();
    const primaryParent = new Map<string, string>();

    for (const task of store.tasks) { map.set(task.id, []); incomingCount.set(task.id, 0); }

    const addLink = (parentId: string, childId: string, edge?: TaskEdge) => {
      if (!taskMap.has(parentId) || !taskMap.has(childId) || parentId === childId) return;
      const list = map.get(parentId)!;
      const existing = list.find((item) => item.childId === childId);
      if (existing) {
        if (!existing.edge && edge) { existing.edge = edge; existing.kind = edge.kind; }
        return;
      }
      list.push({ childId, edge, kind: edge?.kind ?? "hard_dependency" });
      incomingCount.set(childId, (incomingCount.get(childId) ?? 0) + 1);
      if (!primaryParent.has(childId)) { primaryParent.set(childId, parentId); }
    };

    for (const edge of store.edges) { addLink(edge.from_task_id, edge.to_task_id, edge); }
    for (const task of store.tasks) {
      if (task.parent_task_id) { addLink(task.parent_task_id, task.id, undefined); }
    }

    for (const list of map.values()) {
      list.sort((a, b) => { const ta = taskMap.get(a.childId); const tb = taskMap.get(b.childId); if (!ta || !tb) return 0; return ( tb.priority - ta.priority || ta.created_at.localeCompare(tb.created_at) || ta.title.localeCompare(tb.title) ); });
    }

    const roots = store.tasks
      .filter((task) => (incomingCount.get(task.id) ?? 0) === 0)
      .sort(
        (a, b) =>
          b.priority - a.priority ||
          a.created_at.localeCompare(b.created_at) ||
          a.title.localeCompare(b.title)
      );

    // Ensure disconnected cyclic components (where every node has incomingCount > 0)
    // still appear as roots instead of vanishing silently from the tree view.
    const reachable = new Set<string>();
    const markReachable = (startId: string) => {
      const queue = [startId];
      while (queue.length > 0) {
        const cur = queue.shift()!;
        if (reachable.has(cur)) continue;
        reachable.add(cur);
        for (const link of map.get(cur) ?? []) { if (!reachable.has(link.childId)) queue.push(link.childId); }
      }
    };
    for (const r of roots) markReachable(r.id);

    const finalRoots = [...roots];
    const remainingTasks = [...store.tasks]
      .filter((task) => !reachable.has(task.id))
      .sort(
        (a, b) =>
          b.priority - a.priority ||
          a.created_at.localeCompare(b.created_at) ||
          a.title.localeCompare(b.title)
      );
    for (const task of remainingTasks) {
      if (!reachable.has(task.id)) { finalRoots.push(task); markReachable(task.id); }
    }

    return { childrenMap: map, rootTasks: finalRoots, primaryParentMap: primaryParent };
  }, [store.tasks, store.edges, taskMap]);

  const visibleTaskIds = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    if (!q) return null;
    const matched = new Set<string>();
    const visit = (id: string, stack: Set<string>): boolean => {
      if (stack.has(id)) return false;
      const task = taskMap.get(id);
      if (!task) return false;
      const nextStack = new Set(stack);
      nextStack.add(id);
      const resolved = resolveReadableTaskTitle(task);
      const selfHit = task.title.toLowerCase().includes(q) ||
        resolved.displayTitle.toLowerCase().includes(q) ||
        resolved.fullTitle.toLowerCase().includes(q) ||
        task.description.toLowerCase().includes(q) ||
        task.id.toLowerCase().includes(q);
      let childHit = false;
      for (const link of childrenMap.get(id) ?? []) {
        if (visit(link.childId, nextStack)) { childHit = true; }
      }
      if (selfHit || childHit) { matched.add(id); return true; }
      return false;
    };
    for (const root of rootTasks) { visit(root.id, new Set()); }
    return matched;
  }, [searchQuery, taskMap, childrenMap, rootTasks]);

  const visibleRoots = useMemo(
    () => rootTasks.filter((root) => !visibleTaskIds || visibleTaskIds.has(root.id)),
    [rootTasks, visibleTaskIds]
  );

  const linearVisibleTaskIds = useMemo(() => {
    const childIdsByParent = new Map<string, string[]>();
    for (const [parentId, links] of childrenMap.entries()) {
      childIdsByParent.set(parentId, links.map((l) => l.childId));
    }
    return buildLinearTreeTaskOrder({
      rootIds: visibleRoots.map((root) => root.id),
      childrenByParent: childIdsByParent,
      collapsedIds,
      visibleIds: visibleTaskIds,
      primaryParentByChild: primaryParentMap,
    });
  }, [childrenMap, collapsedIds, primaryParentMap, visibleRoots, visibleTaskIds]);

  const toggleCollapse = (taskId: string) => {
    setCollapsedIds((prev) => { const next = new Set(prev); if (next.has(taskId)) next.delete(taskId); else next.add(taskId); return next; });
  };

  useEffect(() => {
    if (!treeAction) return;
    if (treeAction.kind === "expand") { setCollapsedIds(new Set()); } else {
      const next = new Set<string>();
      for (const [id, kids] of childrenMap.entries()) { if (kids.length > 0) next.add(id); }
      setCollapsedIds(next);
    }
  }, [treeAction, childrenMap]);

  // Expand collapsed ancestors & smoothly scroll the selected node card into view whenever selection changes
  useEffect(() => {
    const selectedId = store.selectedTaskId;
    if (!selectedId) return;

    const ancestorsToExpand: string[] = [];
    const seen = new Set<string>([selectedId]);
    let cursor = primaryParentMap.get(selectedId);
    while (cursor && !seen.has(cursor)) {
      seen.add(cursor);
      ancestorsToExpand.push(cursor);
      cursor = primaryParentMap.get(cursor);
    }

    if (ancestorsToExpand.length > 0) {
      setCollapsedIds((prev) => {
        let changed = false;
        for (const aid of ancestorsToExpand) {
          if (prev.has(aid)) {
            changed = true;
            break;
          }
        }
        if (!changed) return prev;
        const next = new Set(prev);
        for (const aid of ancestorsToExpand) next.delete(aid);
        return next;
      });
    }

    let raf2 = 0;
    const raf1 = window.requestAnimationFrame(() => {
      const el = nodeRefs.current.get(selectedId);
      if (el) {
        el.scrollIntoView({ behavior: "smooth", block: "nearest", inline: "nearest" });
      } else {
        raf2 = window.requestAnimationFrame(() => {
          nodeRefs.current.get(selectedId)?.scrollIntoView({ behavior: "smooth", block: "nearest", inline: "nearest" });
        });
      }
    });
    return () => {
      window.cancelAnimationFrame(raf1);
      if (raf2) window.cancelAnimationFrame(raf2);
    };
  }, [store.selectedTaskId, orientation, primaryParentMap]);

  // Track natural canvas content size in horizontal mode so scrollbars accurately match CSS scale
  useEffect(() => {
    if (orientation !== "horizontal") {
      setContentSize(null);
      return;
    }
    const el = canvasContentRef.current;
    if (!el) return;
    const updateSize = () => {
      setContentSize({ width: el.offsetWidth, height: el.offsetHeight });
    };
    updateSize();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(updateSize);
    observer.observe(el);
    return () => observer.disconnect();
  }, [orientation, visibleRoots.length, store.tasks.length, store.edges.length, collapsedIds]);

  // Ctrl/Cmd + Wheel zoom on horizontal canvas (non-passive so browser page zoom is prevented)
  useEffect(() => {
    if (orientation !== "horizontal") return;
    const container = scrollContainerRef.current;
    if (!container) return;
    const onWheel = (e: WheelEvent) => {
      if (!(e.ctrlKey || e.metaKey)) return;
      e.preventDefault();
      const direction = e.deltaY < 0 ? "in" : "out";
      setCanvasZoom((prev) => stepCanvasZoom(prev, direction));
    };
    container.addEventListener("wheel", onWheel, { passive: false });
    return () => container.removeEventListener("wheel", onWheel);
  }, [orientation]);

  // Keyboard ArrowUp / ArrowDown traversal across visible tree order
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey) return;
      if (e.key !== "ArrowUp" && e.key !== "ArrowDown") return;
      if (addingParentId || linkingParentId || store.compileModalEntryIds) return;
      if (document.querySelector('[role="dialog"]')) return;
      if (isEditableKeyboardTarget(e.target)) return;
      if (linearVisibleTaskIds.length === 0) return;

      const nextId = resolveAdjacentTaskId(
        linearVisibleTaskIds,
        store.selectedTaskId,
        e.key === "ArrowDown" ? "next" : "prev"
      );
      if (!nextId) return;
      e.preventDefault();
      if (nextId !== store.selectedTaskId) {
        store.setSelectedTaskId(nextId);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [addingParentId, linkingParentId, linearVisibleTaskIds, store]);

  const handleFitCanvas = useCallback(() => {
    const container = scrollContainerRef.current;
    const content = canvasContentRef.current;
    if (!container || !content) {
      setCanvasZoom(CANVAS_ZOOM_DEFAULT);
      return;
    }
    const fit = computeFitCanvasZoom(
      container.clientWidth,
      container.clientHeight,
      content.offsetWidth,
      content.offsetHeight,
      48
    );
    setCanvasZoom(fit);
    container.scrollTo({ left: 0, top: 0, behavior: "smooth" });
  }, []);

  const handleCanvasPointerDown = (e: React.PointerEvent<HTMLDivElement>) => {
    if (orientation !== "horizontal" || e.button !== 0) return;
    const target = e.target as HTMLElement | null;
    if (
      target?.closest(
        '[data-task-card="true"], [data-canvas-control="true"], button, a, input, textarea, select, [role="button"]'
      )
    ) {
      return;
    }
    const container = scrollContainerRef.current;
    if (!container) return;
    panStateRef.current = {
      pointerId: e.pointerId,
      startX: e.clientX,
      startY: e.clientY,
      scrollLeft: container.scrollLeft,
      scrollTop: container.scrollTop,
      moved: false,
    };
    try {
      e.currentTarget.setPointerCapture(e.pointerId);
    } catch {
      // Ignore synthetic pointer events without capture support
    }
    setIsPanning(true);
  };

  const handleCanvasPointerMove = (e: React.PointerEvent<HTMLDivElement>) => {
    const pan = panStateRef.current;
    if (!pan || pan.pointerId !== e.pointerId) return;
    const container = scrollContainerRef.current;
    if (!container) return;
    const dx = e.clientX - pan.startX;
    const dy = e.clientY - pan.startY;
    if (Math.abs(dx) > 3 || Math.abs(dy) > 3) {
      pan.moved = true;
    }
    container.scrollLeft = pan.scrollLeft - dx;
    container.scrollTop = pan.scrollTop - dy;
  };

  const handleCanvasPointerEnd = (e: React.PointerEvent<HTMLDivElement>) => {
    const pan = panStateRef.current;
    if (!pan || pan.pointerId !== e.pointerId) return;
    if (pan.moved) {
      suppressCanvasClickRef.current = true;
      window.setTimeout(() => {
        suppressCanvasClickRef.current = false;
      }, 0);
    }
    panStateRef.current = null;
    setIsPanning(false);
    try {
      if (e.currentTarget.hasPointerCapture(e.pointerId)) {
        e.currentTarget.releasePointerCapture(e.pointerId);
      }
    } catch {
      // Ignore pointer capture release errors
    }
  };

  const handleDeleteEdge = async (edgeId: string) => {
    try {
      await store.deleteEdge(edgeId);
    } catch (err) { store.notify( "error", err instanceof Error ? err.message : t("断开连线失败", "Failed to remove edge") ); }
  };

  const openAddBranch = (parentId: string) => { setAddingParentId(parentId); setShowBranchAdvanced(false); setBranchTitle(""); setBranchDesc(""); setBranchScope(""); setBranchEdgeKind("hard_dependency"); };

  const handleAddBranchSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!addingParentId || !branchTitle.trim() || branchSubmitting) return;
    setBranchSubmitting(true);
    try {
      const parentTask = taskMap.get(addingParentId);
      const res = await store.createSubtask(addingParentId, {
        title: branchTitle.trim(), description: branchDesc.trim(), created_by_type: "human", created_by_id: "human_director", isolation_mode: parentTask?.isolation_mode === "read_only" ? "read_only" : "git_worktree", edge_kind: branchEdgeKind, write_scope: branchScope
          .split(",")
          .map((s) => s.trim())
          .filter(Boolean),
      });
      setCollapsedIds((prev) => { const next = new Set(prev); next.delete(addingParentId); return next; });
      setAddingParentId(null);
      store.setSelectedTaskId(res.task.id);
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("创建分支任务失败", "Failed to create branch")
      );
    } finally { setBranchSubmitting(false); }
  };

  const handleDecompose = async (task: TaskNode, remainingSlots: number) => {
    if (remainingSlots <= 0) return;
    try {
      await store.decomposeTask(task.id, { max_subtasks: remainingSlots, use_mock: false });
      setCollapsedIds((prev) => { const next = new Set(prev); next.delete(task.id); return next; });
    } catch (err) { store.notify( "error", err instanceof Error ? err.message : t("AI 拆解失败", "AI decompose failed") ); }
  };

  const openLinkExisting = (parentId: string) => { setLinkingParentId(parentId); setLinkTargetId(""); setLinkEdgeKind("hard_dependency"); };

  const handleLinkSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!linkingParentId || !linkTargetId) return;
    setLinkSubmitting(true);
    try {
      await store.createEdge({ from_task_id: linkingParentId, to_task_id: linkTargetId, kind: linkEdgeKind });
      setCollapsedIds((prev) => { const next = new Set(prev); next.delete(linkingParentId); return next; });
      setLinkingParentId(null);
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("关联分支失败", "Failed to link child branch")
      );
    } finally { setLinkSubmitting(false); }
  };

  const linkCandidates = useMemo(() => {
    if (!linkingParentId) return [];
    const existingChildren = new Set(
      (childrenMap.get(linkingParentId) ?? []).map((c) => c.childId)
    );
    // Build reverse adjacency to exclude ancestors of linkingParentId (prevents accidental cycles)
    const parentsMap = new Map<string, string[]>();
    for (const [pid, links] of childrenMap.entries()) {
      for (const link of links) { const list = parentsMap.get(link.childId) ?? []; list.push(pid); parentsMap.set(link.childId, list); }
    }
    const ancestors = new Set<string>([linkingParentId]);
    const queue = [linkingParentId];
    while (queue.length > 0) {
      const cur = queue.shift()!;
      for (const pid of parentsMap.get(cur) ?? []) {
        if (!ancestors.has(pid)) { ancestors.add(pid); queue.push(pid); }
      }
    }
    return store.tasks.filter(
      (task) =>
        task.status !== "cancelled" &&
        !ancestors.has(task.id) &&
        !existingChildren.has(task.id)
    );
  }, [linkingParentId, childrenMap, store.tasks]);

  const renderNodeCard = (task: TaskNode, isReferenceCopy = false) => {
    const effectiveStatus = resolveEffectiveStatus(task);
    const meta = TASK_STATUS_META[effectiveStatus] ?? TASK_STATUS_META.backlog;
    const selected = store.selectedTaskId === task.id;
    const isCycleNode = cycleTaskIds.has(task.id);
    const links = childrenMap.get(task.id) ?? [];
    const nonCancelledKids = links.filter((l) => { const child = taskMap.get(l.childId); return child && resolveEffectiveStatus(child) !== "cancelled"; });
    const doneKidsCount = nonCancelledKids.filter((l) => {
      const child = taskMap.get(l.childId);
      return child && resolveEffectiveStatus(child) === "done";
    }).length;
    const inReviewKidsCount = nonCancelledKids.filter((l) => {
      const child = taskMap.get(l.childId);
      return child && resolveEffectiveStatus(child) === "in_review";
    }).length;
    const childCount = nonCancelledKids.length;
    const isHuman = (task.created_by_type ?? "human") === "human";
    const remainingSlots = Math.max(0, MAX_CHILDREN_PER_PARENT - childCount);
    const isCollapsed = collapsedIds.has(task.id);
    const hasPendingApproval = pendingApprovalByTaskId.has(task.id);
    const isLeaf = childCount === 0;
    const requiresHumanConfirm = isLeaf ||
      task.approval_policy === "on_complete" ||
      task.approval_policy === "always";
    const rawActivity = store.taskActivityById[task.id];
    const activity = rawActivity as LiveActivityView | undefined;
    const taskConflicts = activeConflictsByTaskId.get(task.id) ?? [];
    const childConflicts = childConflictsByParentId.get(task.id) ?? [];
    const relevantConflicts = childCount > 0 ? [...childConflicts, ...taskConflicts] : taskConflicts;
    const hasResolvingConflict = relevantConflicts.some((c) => c.status === "resolving");
    const hasEscalatedConflict = relevantConflicts.some((c) => c.status === "escalated");
    const hasFailedConflict = relevantConflicts.some((c) => c.status === "failed");

    const isDecomposing = Boolean(store.decomposingTaskIds[task.id]) ||
      Boolean(activity?.phase === "decomposing" && activity.active);

    const parentStage: TaskPhasePillKind | null = (() => {
      if (isDecomposing) return "decomposing";
      if (
        (activity?.phase === "optimizing" && activity.active) ||
        (childCount > 0 && (effectiveStatus === "running" || effectiveStatus === "claimed"))
      ) { return "optimizing"; }
      if (hasResolvingConflict || (activity?.phase === "merging" && activity.mergeStatus === "conflict_resolving")) { return "conflict_resolving"; }
      if (hasEscalatedConflict || (activity?.phase === "merging" && activity.mergeStatus === "escalated")) { return "merge_escalated"; }
      if (hasFailedConflict || (activity?.phase === "merging" && activity.mergeStatus === "failed")) { return "merge_failed"; }
      if (activity?.phase === "merging" && (activity.active || activity.mergeStatus === "merging")) { return "merging"; }
      if (activity?.phase === "optimizing" && effectiveStatus === "done") { return "optimized"; }
      if (activity?.phase === "merging" && activity.mergeStatus === "merged" && effectiveStatus !== "done") { return "merged"; }
      return null;
    })();

    const mergeProgress = typeof activity?.mergedChildCount === "number" &&
      typeof activity?.totalChildCount === "number" &&
      activity.totalChildCount > 0 ? { done: activity.mergedChildCount, total: activity.totalChildCount } : childCount > 0 && (parentStage === "merging" || parentStage === "conflict_resolving" || parentStage === "merged") ? { done: doneKidsCount, total: childCount } : null;

    const isConvRunning = Boolean(activity?.active) || isDecomposing;
    const isResumeState = effectiveStatus === "failed" || effectiveStatus === "running" || effectiveStatus === "claimed";
    const metaSummary = [
      `${authorLabel(task.created_by_type)}${isHuman ? ` ${childCount}/${MAX_CHILDREN_PER_PARENT}` : ""}`,
      task.preferred_provider
        ? `${task.preferred_provider.charAt(0).toUpperCase()}${task.preferred_provider.slice(1)}`
        : null,
    ]
      .filter(Boolean)
      .join(" · ");

    const cardFrameClass = isCycleNode ? "border-rose-500 shadow-sm ring-2 ring-rose-500/20" : selected ? "border-indigo-500 shadow-sm ring-2 ring-indigo-500/20" : parentStage === "conflict_resolving" ? "border-amber-400/90 shadow-sm ring-2 ring-amber-500/25 dark:border-amber-500/75"
      : parentStage === "merge_escalated" || parentStage === "merge_failed" ? "border-rose-400/90 shadow-sm ring-2 ring-rose-500/20 dark:border-rose-500/70" : parentStage === "merging" ? "border-cyan-400/90 shadow-sm ring-2 ring-cyan-500/25 dark:border-cyan-500/70" : parentStage === "optimizing"
      ? "border-sky-400/90 shadow-sm ring-2 ring-sky-500/25 dark:border-sky-500/70" : isDecomposing ? "border-violet-400/90 shadow-sm ring-2 ring-violet-500/20 dark:border-violet-500/70" : isConvRunning ? "border-indigo-400/80 shadow-sm ring-1 ring-indigo-500/20 dark:border-indigo-500/60" : effectiveStatus === "done"
      ? "border-emerald-300/80 shadow-2xs hover:border-emerald-400 hover:shadow-sm dark:border-emerald-500/40 dark:hover:border-emerald-500/60" : effectiveStatus === "in_review" ? "border-violet-300/80 shadow-2xs hover:border-violet-400 hover:shadow-sm dark:border-violet-500/45"
      : `${meta.borderClass} shadow-2xs hover:border-zinc-300 hover:shadow-sm dark:hover:border-zinc-700`;

    return (
      <div
        ref={
          !isReferenceCopy
            ? (el) => {
                if (el) nodeRefs.current.set(task.id, el);
                else nodeRefs.current.delete(task.id);
              }
            : undefined
        }
        data-task-card="true"
        data-task-id={task.id}
        onClick={() => store.setSelectedTaskId(task.id)}
        className={`group relative cursor-pointer rounded-2xl border bg-white p-3.5 transition dark:bg-zinc-900 ${ orientation === "horizontal" ? "w-72 shrink-0" : "w-full max-w-2xl" } ${cardFrameClass} ${isReferenceCopy ? "border-dashed opacity-80" : ""}`}
      >
        {/* Top row: status dot/check + title + collapse toggle */}
        <div className="flex items-start justify-between gap-2">
          <div className="flex min-w-0 flex-1 items-start gap-2">
            {effectiveStatus === "done" ? (
              <span title={taskStatusLabel(effectiveStatus, false)} className="mt-0.5 inline-flex shrink-0"><CheckCircle2 className="h-3.5 w-3.5 text-emerald-500" /></span>
            ) : (
              <span
                title={taskStatusLabel(effectiveStatus, false)}
                className={`mt-1.5 h-2 w-2 shrink-0 rounded-full ${
                  parentStage === "merging"
                    ? "bg-cyan-400 animate-pulse"
                    : parentStage === "conflict_resolving"
                    ? "bg-amber-400 animate-pulse"
                    : parentStage === "optimizing"
                    ? "bg-sky-400 animate-pulse"
                    : meta.dotClass
                }`}
              />
            )}
            <div className="min-w-0 flex-1">{(() => { const resolved = resolveReadableTaskTitle(task); return (<h4 title={resolved.fullTitle} className="line-clamp-2 text-[13px] font-medium leading-snug text-zinc-900 dark:text-zinc-100">{resolved.displayTitle}</h4>); })()}</div>
          </div>

          <div className="flex shrink-0 items-center gap-1">
            {isCycleNode && ( <span title={t("检测到循环依赖", "Cycle detected")} className="inline-flex rounded-md bg-rose-500/10 p-1 text-rose-500"><AlertTriangle className="h-3 w-3" /></span> )}
            {!isReferenceCopy && childCount > 0 && (
              <button
                type="button"
                onClick={(e) => {
                  e.stopPropagation();
                  toggleCollapse(task.id);
                }}
                title={ isCollapsed ? t("展开子分支", "Expand branches") : t("折叠子分支", "Collapse branches") }
                className="inline-flex items-center gap-0.5 rounded-lg bg-zinc-100 px-1.5 py-0.5 font-mono text-[10px] font-medium text-zinc-500 transition hover:bg-zinc-200/80 hover:text-zinc-900 dark:bg-zinc-800 dark:text-zinc-400 dark:hover:bg-zinc-700 dark:hover:text-zinc-100"
              >
                {isCollapsed ? (
                  <ChevronRight className="h-3 w-3" />
                ) : (
                  <ChevronDown className="h-3 w-3" />
                )}
                <span>{childCount}</span>
              </button>
            )}
          </div>
        </div>

        {/* Concise 1-line description */}
        {task.description && ( <p className="mt-1.5 line-clamp-1 pl-4 text-[11px] text-zinc-500 dark:text-zinc-400">{task.description}</p> )}

        {/* Status pill + parent phase pill + understated single-line metadata */}
        <div className="mt-2 flex flex-wrap items-center gap-1.5 pl-4">
          <TaskStatusPill status={effectiveStatus} />
          {parentStage && ( <TaskPhasePill kind={parentStage} progress={mergeProgress} compact /> )}
          {effectiveStatus === "in_review" && (
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                store.setSelectedTaskId(task.id);
                store.setActiveTab("approvals");
              }}
              title={
                hasPendingApproval
                  ? t("点击前往审批队列进行验收", "Click to open Approvals and review")
                  : t("前往审批队列查看", "Open Approvals queue")
              }
              className="inline-flex items-center gap-0.5 rounded-full bg-amber-500/15 px-1.5 py-0.5 text-[10px] font-medium text-amber-700 ring-1 ring-amber-500/25 transition hover:bg-amber-500/25 hover:text-amber-800 dark:bg-amber-500/20 dark:text-amber-300 dark:hover:bg-amber-500/30"
            >
              <ShieldCheck className="h-2.5 w-2.5" />
              {t("待验收", "Needs Review")}
            </button>
          )}
          <span className="truncate text-[10px] text-zinc-400">{metaSummary}</span>
          {requiresHumanConfirm && effectiveStatus !== "in_review" && ( <span title={t("叶子节点完成后需人工验收", "Requires human confirmation")} className="inline-flex items-center text-amber-500/85"><ShieldCheck className="h-3 w-3" /></span> )}
          {isReferenceCopy && ( <span className="rounded bg-sky-500/10 px-1.5 py-0.5 text-[10px] text-sky-600 dark:text-sky-300">{t("引用", "Ref")}</span> )}
        </div>

        {/* Child completion roll-up summary + segmented progress bar for parents */}
        {childCount > 0 && (
          <div className="mt-2 space-y-1 pl-4">
            <div className="flex flex-wrap items-center justify-between gap-1 text-[10px]">
              <span className="font-medium text-zinc-500 dark:text-zinc-400">{t(`已完成 ${doneKidsCount}/${childCount}`, `Done ${doneKidsCount}/${childCount}`)}</span>
              <div className="flex items-center gap-1.5">
                {inReviewKidsCount > 0 && ( <span className="font-medium text-violet-600 dark:text-violet-300">{t(`待验收 ${inReviewKidsCount}`, `Review ${inReviewKidsCount}`)}</span> )}
                {childConflicts.length > 0 && ( <span className="font-medium text-amber-600 dark:text-amber-300">{t(`冲突 ${childConflicts.length}`, `Conflicts ${childConflicts.length}`)}</span> )}
              </div>
            </div>
            <div className="flex h-1.5 w-full overflow-hidden rounded-full bg-zinc-100 dark:bg-zinc-800">
              <div className="h-full bg-emerald-500 transition-all duration-300" style={{ width: `${Math.round((doneKidsCount / childCount) * 100)}%` }} />
              {inReviewKidsCount > 0 && ( <div className="h-full bg-violet-400/80 transition-all duration-300" style={{ width: `${Math.round((inReviewKidsCount / childCount) * 100)}%` }} /> )}
            </div>
          </div>
        )}

        {/* Linked Agent Decomposition, Merge & Conversation State */}
        {activity && ( <div className="pl-4"><TaskConversationBadge activity={activity} taskStatus={effectiveStatus} variant="compact" onCopied={(convId) => store.notify( "info", t(`已复制对话 ID ${convId.slice(0, 8)}`, `Copied conversation ID ${convId.slice(0, 8)}`) ) } /></div> )}

        {/* Calm Action Footer — revealed on hover/focus/selection on desktop, always accessible on touch */}
        <div className="mt-2.5 flex items-center justify-between gap-1.5 border-t border-zinc-100/80 pt-2 dark:border-zinc-800/60">
          <div
            className={`flex items-center gap-1 transition-opacity ${
              selected || isDecomposing
                ? "opacity-100"
                : "sm:[@media(hover:hover)]:opacity-0 sm:group-hover:opacity-100 sm:group-focus-within:opacity-100"
            }`}
          >
            {isHuman && remainingSlots > 0 && !isReferenceCopy && (
              <>
                <button
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation();
                    openAddBranch(task.id);
                  }}
                  title={t("添加子分支", "Add child branch")}
                  className="inline-flex items-center gap-0.5 rounded-md px-1.5 py-1 text-[11px] font-medium text-zinc-500 transition hover:bg-zinc-100 hover:text-zinc-900 dark:text-zinc-400 dark:hover:bg-zinc-800 dark:hover:text-zinc-100"
                >
                  <Plus className="h-3 w-3" />
                  {t("分支", "Branch")}
                </button>
                <button
                  type="button"
                  disabled={isDecomposing}
                  onClick={(e) => {
                    e.stopPropagation();
                    void handleDecompose(task, remainingSlots);
                  }}
                  title={t("AI 自动拆解子任务", "AI decompose")}
                  className="inline-flex items-center gap-0.5 rounded-md px-1.5 py-1 text-[11px] font-medium text-zinc-500 transition hover:bg-violet-500/10 hover:text-violet-600 disabled:opacity-40 dark:text-zinc-400 dark:hover:text-violet-300"
                >
                  <Sparkles className="h-3 w-3" />
                  {isDecomposing ? t("拆解中", "AI...") : t("拆解", "AI")}
                </button>
                <button type="button" onClick={(e) => { e.stopPropagation(); openLinkExisting(task.id); }} title={t("关联已有任务", "Link existing task")} className="inline-flex items-center rounded-md p-1 text-zinc-400 transition hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200">
                  <Link2 className="h-3 w-3" />
                </button>
              </>
            )}
          </div>

          <button
            type="button"
            title={
              isResumeState
                ? t("从此任务续跑（保留已完成进度与断点）", "Resume from this task (preserving checkpoints)")
                : t("从此任务开始运行", "Run from this task")
            }
            onClick={(e) => {
              e.stopPropagation();
              store.setCompileModalEntryIds([task.id]);
            }}
            className={`inline-flex items-center gap-1 rounded-md px-2 py-1 text-[11px] font-medium transition ${
              selected
                ? "bg-indigo-600 text-white hover:bg-indigo-500"
                : isResumeState
                ? "bg-sky-500/10 text-sky-700 hover:bg-sky-600 hover:text-white dark:bg-sky-500/15 dark:text-sky-300"
                : "text-zinc-500 hover:bg-indigo-600 hover:text-white group-hover:bg-indigo-500/10 group-hover:text-indigo-600 sm:[@media(hover:hover)]:opacity-0 sm:group-hover:opacity-100 sm:group-focus-within:opacity-100 dark:text-zinc-400 dark:group-hover:text-indigo-300"
            }`}
          >
            <Play className="h-2.5 w-2.5 fill-current" />
            {isResumeState
              ? t("续跑", "Resume")
              : t("运行", "Run")}
          </button>
        </div>
      </div>
    );
  };

  // Recursive Horizontal Branching Tree Renderer
  const renderHorizontalBranch = (
    taskId: string, depth: number,
    ancestors: Set<string>,
    isSecondaryRef = false
  ) => {
    const task = taskMap.get(taskId);
    if (!task) return null;
    if (visibleTaskIds && !visibleTaskIds.has(taskId)) return null;

    const rawLinks = (childrenMap.get(taskId) ?? []).filter(
      (link) => !visibleTaskIds || visibleTaskIds.has(link.childId)
    );
    const isCollapsed = collapsedIds.has(taskId);
    const showChildren = !isSecondaryRef && !isCollapsed && rawLinks.length > 0;
    const nextAncestors = new Set(ancestors);
    nextAncestors.add(taskId);

    return (
      <div className="flex items-center">
        {renderNodeCard(task, isSecondaryRef)}

        {showChildren && (
          <div className="flex items-center">
            <div className="h-px w-6 shrink-0 bg-zinc-300 dark:bg-zinc-700" />

            <div className="flex flex-col">
              {rawLinks.map((link, idx) => {
                const isFirst = idx === 0;
                const isLast = idx === rawLinks.length - 1;
                const isSingle = rawLinks.length === 1;
                const isCycle = nextAncestors.has(link.childId);
                const isSharedSecondary = !isCycle &&
                  primaryParentMap.get(link.childId) !== undefined &&
                  primaryParentMap.get(link.childId) !== taskId;
                const colors = edgeColorClasses(link.kind, isCycle);
                const childTask = taskMap.get(link.childId);
                const childEffectiveStatus = childTask ? resolveEffectiveStatus(childTask) : undefined;
                const parentAct = store.taskActivityById[taskId] as LiveActivityView | undefined;
                const childAct = store.taskActivityById[link.childId] as LiveActivityView | undefined;
                const isChildMerging = Boolean(parentAct?.activeMergeTaskIds?.includes(link.childId)) ||
                  (childAct?.phase === "merging" && Boolean(childAct.active));
                const hasChildConflict = (activeConflictsByTaskId.get(link.childId)?.length ?? 0) > 0;
                const branchLineClass = isCycle ? colors.line : hasChildConflict ? "bg-amber-400/90 dark:bg-amber-400/80" : isChildMerging ? "bg-cyan-400/90 dark:bg-cyan-400/80 animate-pulse" : childEffectiveStatus === "done" ? "bg-emerald-400/80 dark:bg-emerald-500/65" : childEffectiveStatus === "in_review"
                  ? "bg-violet-400/75 dark:bg-violet-500/60" : colors.line;
                const showEdgePill = link.kind !== "hard_dependency" || isCycle;

                return (
                  <div key={`${taskId}-${link.childId}-${link.edge?.id ?? idx}`} className="relative flex items-center py-2 pl-20">
                    {!isSingle && ( <div className={`absolute left-0 w-px bg-zinc-300 dark:bg-zinc-700 ${ isFirst ? "top-1/2 bottom-0" : isLast ? "top-0 bottom-1/2" : "top-0 bottom-0" }`} /> )}

                    <div className={`absolute left-0 top-1/2 h-px w-20 -translate-y-1/2 ${ link.kind === "soft_context" ? "border-t border-dashed border-sky-400 bg-transparent" : branchLineClass }`} />

                    {/* Subtle edge label (full-segment hover zone; unlink revealed on hover/focus/touch) */}
                    <div className="group/edge absolute left-0 top-1/2 z-10 flex h-7 w-20 -translate-y-1/2 items-center justify-center">
                      {showEdgePill ? (
                        <span title={edgeKindLabel(link.kind)} className={`inline-flex items-center whitespace-nowrap rounded-full px-1.5 py-0.5 text-[9px] font-medium backdrop-blur ${colors.pill}`}>
                          <span>
                            {isCycle ? t("循环", "Cycle") : link.kind === "artifact_handoff" ? t("交接", "Handoff") : link.kind === "soft_context" ? t("上下文", "Context") : edgeKindLabel(link.kind)}
                          </span>
                          {link.edge && (
                            <button
                              type="button"
                              onClick={(e) => {
                                e.stopPropagation();
                                void handleDeleteEdge(link.edge!.id);
                              }}
                              aria-label={t("断开连线", "Remove edge")}
                              title={t("断开连线", "Remove edge")}
                              className="ml-0.5 inline-flex items-center rounded-full p-0.5 transition hover:bg-rose-500/20 hover:text-rose-600 focus-visible:ml-0.5 focus-visible:w-auto focus-visible:overflow-visible focus-visible:p-0.5 focus-visible:opacity-100 sm:[@media(hover:hover)]:ml-0 sm:[@media(hover:hover)]:w-0 sm:[@media(hover:hover)]:overflow-hidden sm:[@media(hover:hover)]:p-0 sm:[@media(hover:hover)]:opacity-0 sm:group-hover/edge:ml-0.5 sm:group-hover/edge:w-auto sm:group-hover/edge:overflow-visible sm:group-hover/edge:p-0.5 sm:group-hover/edge:opacity-100"
                            >
                              <Unlink className="h-2.5 w-2.5 shrink-0" />
                            </button>
                          )}
                        </span>
                      ) : (
                        link.edge && (
                          <button
                            type="button"
                            onClick={(e) => {
                              e.stopPropagation();
                              void handleDeleteEdge(link.edge!.id);
                            }}
                            aria-label={t("断开连线", "Remove edge")}
                            title={t("断开连线", "Remove edge")}
                            className="rounded-full bg-white/90 p-1 text-zinc-400 shadow-xs transition hover:text-rose-500 focus-visible:opacity-100 sm:[@media(hover:hover)]:opacity-0 sm:group-hover/edge:opacity-100 dark:bg-zinc-900/90"
                          >
                            <Unlink className="h-2.5 w-2.5" />
                          </button>
                        )
                      )}
                    </div>

                    {isCycle ? (
                      <div className="inline-flex items-center gap-1.5 rounded-xl border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs font-medium text-rose-600 dark:text-rose-300"><AlertTriangle className="h-3.5 w-3.5" /> <span> {t("循环:", "Cycle:")}{" "} {taskMap.get(link.childId)?.title ?? link.childId} </span></div>
                    ) : (
                      renderHorizontalBranch(link.childId, depth + 1, nextAncestors, isSharedSecondary)
                    )}
                  </div>
                );
              })}
            </div>
          </div>
        )}
      </div>
    );
  };

  // Recursive Vertical Outline Tree Renderer
  const renderOutlineBranch = (
    taskId: string, depth: number,
    ancestors: Set<string>,
    incomingLink?: ChildLink,
    isSecondaryRef = false
  ) => {
    const task = taskMap.get(taskId);
    if (!task) return null;
    if (visibleTaskIds && !visibleTaskIds.has(taskId)) return null;

    const rawLinks = (childrenMap.get(taskId) ?? []).filter(
      (link) => !visibleTaskIds || visibleTaskIds.has(link.childId)
    );
    const isCollapsed = collapsedIds.has(taskId);
    const showChildren = !isSecondaryRef && !isCollapsed && rawLinks.length > 0;
    const nextAncestors = new Set(ancestors);
    nextAncestors.add(taskId);

    return (
      <div className="space-y-2">
        {incomingLink && (
          <div className="flex items-center gap-1.5 text-[10px] text-zinc-400">
            <CornerDownRight className="h-3 w-3" /> <span className={`rounded-full px-1.5 py-0.5 font-medium ${ edgeColorClasses(incomingLink.kind, false).pill }`}>{edgeKindLabel(incomingLink.kind)}</span>
            {incomingLink.edge && (
              <button type="button" onClick={() => void handleDeleteEdge(incomingLink.edge!.id)} title={t("断开连线", "Remove edge")} className="rounded p-0.5 text-zinc-400 hover:text-rose-500">
                <Trash2 className="h-3 w-3" />
              </button>
            )}
          </div>
        )}

        {renderNodeCard(task, isSecondaryRef)}

        {showChildren && (
          <div className="ml-5 space-y-2.5 border-l border-zinc-200 pl-5 pt-1 dark:border-zinc-800">
            {rawLinks.map((link, idx) => {
              const isCycle = nextAncestors.has(link.childId);
              const isSharedSecondary = !isCycle &&
                primaryParentMap.get(link.childId) !== undefined &&
                primaryParentMap.get(link.childId) !== taskId;

              if (isCycle) {
                return (
                  <div key={`${taskId}-cycle-${link.childId}-${idx}`} className="inline-flex items-center gap-1.5 rounded-xl border border-rose-500/30 bg-rose-500/10 px-3 py-1.5 text-xs font-medium text-rose-600 dark:text-rose-300">
                    <AlertTriangle className="h-3.5 w-3.5" />
                    {t("循环:", "Cycle:")} {taskMap.get(link.childId)?.title ?? link.childId}
                  </div>
                );
              }
              return (<div key={`${taskId}-${link.childId}-${link.edge?.id ?? idx}`}>{renderOutlineBranch( link.childId, depth + 1, nextAncestors, link, isSharedSecondary )}</div>);
            })}
          </div>
        )}
      </div>
    );
  };

  const addingParentTask = addingParentId ? taskMap.get(addingParentId) : null;
  const linkingParentTask = linkingParentId ? taskMap.get(linkingParentId) : null;
  const addingParentResolved = addingParentTask ? resolveReadableTaskTitle(addingParentTask) : null;
  const linkingParentResolved = linkingParentTask ? resolveReadableTaskTitle(linkingParentTask) : null;
  const scaledWrapperStyle =
    orientation === "horizontal" && canvasZoom !== 1 && contentSize
      ? {
          width: Math.ceil(contentSize.width * canvasZoom),
          height: Math.ceil(contentSize.height * canvasZoom),
        }
      : undefined;

  return (
    <div className="relative flex h-full flex-col overflow-hidden bg-zinc-50 dark:bg-zinc-950">
      {/* On-demand Legend Popover */}
      {showLegend && (
        <div data-canvas-control="true" className="absolute right-4 top-3 z-20 w-56 rounded-xl border border-zinc-200 bg-white/95 p-3 text-[11px] shadow-lg backdrop-blur-md dark:border-zinc-800 dark:bg-zinc-900/95">
          <div className="mb-2 font-medium text-zinc-700 dark:text-zinc-200">{t("依赖连线说明", "Edge Types")}</div>
          <div className="space-y-1.5 text-zinc-500 dark:text-zinc-400">
            <div className="flex items-center gap-2"><span className="inline-block h-0.5 w-5 bg-zinc-400" /> <span>{t("硬依赖", "Hard Dependency")}</span></div>
            <div className="flex items-center gap-2"><span className="inline-block h-0.5 w-5 bg-teal-500" /> <span>{t("产物交接", "Artifact Handoff")}</span></div>
            <div className="flex items-center gap-2"><span className="inline-block h-0.5 w-5 border-t-2 border-dashed border-sky-400" /> <span>{t("软上下文", "Soft Context")}</span></div>
            <div className="flex items-center gap-2"><span className="inline-block h-0.5 w-5 bg-emerald-500" /> <span>{t("已完成子分支", "Completed Branch")}</span></div>
            <div className="flex items-center gap-2"><span className="inline-block h-0.5 w-5 bg-cyan-400" /> <span>{t("正在合并子分支", "Active Merge Flow")}</span></div>
          </div>
          <div className="mt-2.5 border-t border-zinc-100 pt-2 dark:border-zinc-800">
            <div className="mb-1.5 font-medium text-zinc-700 dark:text-zinc-200">{t("父节点阶段边框", "Parent Phase Rings")}</div>
            <div className="space-y-1 text-zinc-500 dark:text-zinc-400">
              <div className="flex items-center gap-2"><span className="inline-block h-2.5 w-2.5 rounded-full border-2 border-cyan-400" /> <span>{t("青色：合并子分支中", "Cyan: Merging Branches")}</span></div>
              <div className="flex items-center gap-2"><span className="inline-block h-2.5 w-2.5 rounded-full border-2 border-amber-400" /> <span>{t("琥珀：合并冲突协同中", "Amber: Resolving Conflict")}</span></div>
              <div className="flex items-center gap-2"><span className="inline-block h-2.5 w-2.5 rounded-full border-2 border-sky-400" /> <span>{t("天蓝：父节点合并优化中", "Sky: Optimizing Rollup")}</span></div>
            </div>
          </div>
          <p className="mt-2 border-t border-zinc-100 pt-2 text-[10px] text-zinc-400 dark:border-zinc-800">{t("自顶向下拆解（每层 ≤ 3），自底向上执行并人工验收。支持拖拽画布、Ctrl/⌘+滚轮缩放与 ↑/↓ 切换节点。", "Top-down plan (≤ 3/layer), bottom-up build with human review. Drag canvas to pan, Ctrl/⌘+wheel to zoom, ↑/↓ to navigate.")}</p>
        </div>
      )}

      {/* Horizontal Branch Canvas Zoom & Fit Controls */}
      {orientation === "horizontal" && visibleRoots.length > 0 && (
        <div
          data-canvas-control="true"
          className="absolute bottom-4 right-4 z-20 inline-flex items-center gap-0.5 rounded-xl border border-zinc-200/90 bg-white/92 p-1 text-[11px] shadow-md backdrop-blur-md dark:border-zinc-800 dark:bg-zinc-900/92"
        >
          <button
            type="button"
            disabled={canvasZoom <= CANVAS_ZOOM_MIN}
            onClick={() => setCanvasZoom((prev) => stepCanvasZoom(prev, "out"))}
            title={t("缩小画布 (Ctrl/⌘ + 滚轮)", "Zoom out (Ctrl/⌘ + Wheel)")}
            aria-label={t("缩小画布", "Zoom out")}
            className="inline-flex h-6 w-6 items-center justify-center rounded-lg text-zinc-600 transition hover:bg-zinc-100 hover:text-zinc-900 disabled:opacity-35 dark:text-zinc-300 dark:hover:bg-zinc-800 dark:hover:text-zinc-100"
          >
            <Minus className="h-3 w-3" />
          </button>
          <button
            type="button"
            onClick={() => setCanvasZoom(CANVAS_ZOOM_DEFAULT)}
            title={t("重置为 100%", "Reset zoom to 100%")}
            className="min-w-[44px] rounded-lg px-1.5 py-0.5 text-center font-mono text-[11px] font-medium text-zinc-700 transition hover:bg-zinc-100 hover:text-zinc-900 dark:text-zinc-200 dark:hover:bg-zinc-800"
          >
            {Math.round(canvasZoom * 100)}%
          </button>
          <button
            type="button"
            disabled={canvasZoom >= CANVAS_ZOOM_MAX}
            onClick={() => setCanvasZoom((prev) => stepCanvasZoom(prev, "in"))}
            title={t("放大画布 (Ctrl/⌘ + 滚轮)", "Zoom in (Ctrl/⌘ + Wheel)")}
            aria-label={t("放大画布", "Zoom in")}
            className="inline-flex h-6 w-6 items-center justify-center rounded-lg text-zinc-600 transition hover:bg-zinc-100 hover:text-zinc-900 disabled:opacity-35 dark:text-zinc-300 dark:hover:bg-zinc-800 dark:hover:text-zinc-100"
          >
            <Plus className="h-3 w-3" />
          </button>
          <span className="mx-0.5 h-3.5 w-px bg-zinc-200 dark:bg-zinc-700" aria-hidden="true" />
          <button
            type="button"
            onClick={handleFitCanvas}
            title={t("复位适配画布", "Fit & reset view")}
            aria-label={t("复位适配画布", "Fit & reset view")}
            className="inline-flex h-6 items-center gap-1 rounded-lg px-1.5 text-[10px] font-medium text-zinc-600 transition hover:bg-zinc-100 hover:text-zinc-900 dark:text-zinc-300 dark:hover:bg-zinc-800 dark:hover:text-zinc-100"
          >
            <Maximize2 className="h-3 w-3" />
            <span className="hidden sm:inline">{t("适配", "Fit")}</span>
          </button>
        </div>
      )}

      {/* Scrollable Tree Container */}
      <div
        ref={scrollContainerRef}
        onPointerDown={handleCanvasPointerDown}
        onPointerMove={handleCanvasPointerMove}
        onPointerUp={handleCanvasPointerEnd}
        onPointerCancel={handleCanvasPointerEnd}
        className={`flex-1 overflow-auto p-6 ${
          orientation === "horizontal" && visibleRoots.length > 0
            ? isPanning
              ? "cursor-grabbing select-none"
              : "cursor-grab"
            : ""
        }`}
        onClick={() => {
          if (suppressCanvasClickRef.current) return;
          if (showLegend) onCloseLegend();
        }}
      >
        {visibleRoots.length === 0 ? (
          <div className="mx-auto mt-16 flex max-w-sm flex-col items-center justify-center rounded-2xl border border-dashed border-zinc-200 bg-white p-10 text-center dark:border-zinc-800 dark:bg-zinc-900/60">
            <GitBranch className="mb-3 h-7 w-7 text-zinc-400" />
            <h3 className="text-sm font-semibold text-zinc-900 dark:text-zinc-100">{store.tasks.length === 0 ? t("暂无任务", "No Tasks Yet") : t("没有匹配的任务", "No Matching Tasks")}</h3>
            <p className="mt-1 text-xs text-zinc-500 dark:text-zinc-400">{store.tasks.length === 0 ? t("创建一个根任务，然后逐层拆解子分支开始协同执行。", "Create a root task and decompose it into branches.") : t("尝试清空筛选词查看全部任务。", "Clear the search filter to see all tasks.")}</p>
            {store.tasks.length === 0 ? (
              <button type="button" onClick={onCreateRootTask} className="mt-4 inline-flex items-center gap-1.5 rounded-lg bg-indigo-600 px-3.5 py-1.5 text-xs font-medium text-white hover:bg-indigo-500"><Plus className="h-3.5 w-3.5" /> {t("新建任务", "New Task")}</button>
            ) : (
              <button type="button" onClick={onClearSearch} className="mt-4 inline-flex items-center gap-1.5 rounded-lg border border-zinc-200 bg-white px-3 py-1.5 text-xs font-medium text-zinc-700 hover:bg-zinc-50 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200">{t("清空筛选", "Clear Filter")}</button>
            )}
          </div>
        ) : orientation === "horizontal" ? (
          <div style={scaledWrapperStyle} className="min-w-full">
            <div
              ref={canvasContentRef}
              style={{
                transform: canvasZoom === 1 ? undefined : `scale(${canvasZoom})`,
                transformOrigin: "top left",
              }}
              className="inline-flex min-w-full flex-col gap-8 pb-12"
            >
              {visibleRoots.map((root) => (
                <div key={root.id}>{renderHorizontalBranch(root.id, 0, new Set())}</div>
              ))}
            </div>
          </div>
        ) : (
          <div className="mx-auto max-w-3xl space-y-6 pb-8">
            {visibleRoots.map((root) => (
              <div key={root.id}>{renderOutlineBranch(root.id, 0, new Set())}</div>
            ))}
          </div>
        )}
      </div>

      {/* Add Child Branch Modal */}
      {addingParentTask && (
        <ModalShell
          onClose={() => setAddingParentId(null)}
          onSubmit={handleAddBranchSubmit}
          maxWidthClass="max-w-md"
          title={t("添加子分支", "Add Subtask Branch")}
          subtitle={addingParentResolved?.displayTitle}
          footer={
            <>
              <button type="button" onClick={() => setAddingParentId(null)} className="rounded-lg px-3 py-1.5 text-xs font-medium text-zinc-600 hover:bg-zinc-100 dark:text-zinc-400 dark:hover:bg-zinc-800">
                {t("取消", "Cancel")}
              </button>
              <button
                type="submit"
                disabled={branchSubmitting || !branchTitle.trim()}
                title={t("支持 Ctrl/⌘+Enter 快捷提交", "Press Ctrl/⌘+Enter to submit")}
                className="rounded-lg bg-indigo-600 px-3.5 py-1.5 text-xs font-medium text-white hover:bg-indigo-500 disabled:opacity-40"
              >
                {branchSubmitting ? t("创建中...", "Creating...") : t("添加分支", "Add Branch")}
              </button>
            </>
          }
        >
          <div className="space-y-3 text-xs">
            <div className="space-y-1.5">
              <input
                required
                autoFocus
                value={branchTitle}
                onChange={(e) => setBranchTitle(e.target.value)}
                placeholder={t("子分支标题...", "Branch title...")}
                className="w-full rounded-lg border border-zinc-200 bg-white px-3 py-2 text-sm font-medium text-zinc-900 outline-none placeholder:font-normal focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100"
              />
              {isOverlyLongTaskTitle(branchTitle) && (
                <div className="flex items-center justify-between gap-2 rounded-lg border border-indigo-200/70 bg-indigo-50/70 px-2.5 py-1.5 text-[11px] text-indigo-700 dark:border-indigo-500/30 dark:bg-indigo-500/10 dark:text-indigo-200">
                  <span>
                    {t(
                      "子标题较长，可一键精简并将原文保留至描述",
                      "Title is long — auto-distill and keep full text in description"
                    )}
                  </span>
                  <button
                    type="button"
                    disabled={generatingBranchTitle}
                    onClick={async () => {
                      setGeneratingBranchTitle(true);
                      try {
                        const res = await store.generateTaskTitle({ text: branchTitle, description: branchDesc, language: locale });
                        setBranchTitle(res.title);
                        setBranchDesc(res.description);
                      } finally { setGeneratingBranchTitle(false); }
                    }}
                    className="inline-flex shrink-0 items-center gap-1 rounded-md bg-indigo-600 px-2 py-0.5 text-[11px] font-medium text-white transition hover:bg-indigo-500 disabled:opacity-50"
                  >
                    {generatingBranchTitle ? (
                      <Loader2 className="h-3 w-3 animate-spin" />
                    ) : (
                      <Sparkles className="h-3 w-3" />
                    )}
                    {t("精简标题", "Auto-title")}
                  </button>
                </div>
              )}
            </div>
            <textarea
              rows={2}
              value={branchDesc}
              onChange={(e) => setBranchDesc(e.target.value)}
              placeholder={t("目标说明或验收标准（可选）...", "Goal or criteria (optional)...")}
              className="w-full rounded-lg border border-zinc-200 bg-white px-3 py-2 text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100"
            />

            <button type="button" onClick={() => setShowBranchAdvanced((v) => !v)} className="inline-flex items-center gap-1 text-[11px] font-medium text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200">
              <ChevronDown className={`h-3.5 w-3.5 transition-transform ${ showBranchAdvanced ? "rotate-180" : "" }`} />
              {t("更多选项（依赖类型、写入范围）", "More options (dependency, scope)")}
            </button>

            {showBranchAdvanced && (
              <div className="grid grid-cols-2 gap-2.5 rounded-xl border border-zinc-200/80 bg-zinc-50/70 p-3 dark:border-zinc-800 dark:bg-zinc-950/60">
                <div>
                  <label className="mb-1 block font-medium text-zinc-600 dark:text-zinc-400">{t("依赖类型", "Dependency")}</label>
                  <select value={branchEdgeKind} onChange={(e) => setBranchEdgeKind(e.target.value as EdgeKind)} className="w-full rounded-lg border border-zinc-200 bg-white px-2 py-1.5 text-zinc-900 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100">
                    <option value="hard_dependency">{t("硬依赖", "Hard Dependency")}</option> <option value="artifact_handoff">{t("产物交接", "Artifact Handoff")}</option>
                    <option value="soft_context">{t("软上下文", "Soft Context")}</option>
                  </select>
                </div>
                <div>
                  <label className="mb-1 block font-medium text-zinc-600 dark:text-zinc-400">{t("写入范围", "Write Scope")}</label>
                  <input value={branchScope} onChange={(e) => setBranchScope(e.target.value)} placeholder="web/src/**" className="w-full rounded-lg border border-zinc-200 bg-white px-2 py-1.5 font-mono text-[11px] text-zinc-900 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100" />
                </div>
              </div>
            )}
          </div>
        </ModalShell>
      )}

      {/* Link Existing Task as Child Modal */}
      {linkingParentTask && (
        <ModalShell
          onClose={() => setLinkingParentId(null)}
          onSubmit={handleLinkSubmit}
          maxWidthClass="max-w-md"
          title={t("关联已有任务", "Link Existing Task")}
          subtitle={linkingParentResolved?.displayTitle}
          footer={
            <>
              <button type="button" onClick={() => setLinkingParentId(null)} className="rounded-lg px-3 py-1.5 text-xs font-medium text-zinc-600 hover:bg-zinc-100 dark:text-zinc-400 dark:hover:bg-zinc-800">
                {t("取消", "Cancel")}
              </button>
              {linkCandidates.length > 0 && (
                <button
                  type="submit"
                  disabled={linkSubmitting || !linkTargetId}
                  title={t("支持 Ctrl/⌘+Enter 快捷提交", "Press Ctrl/⌘+Enter to submit")}
                  className="rounded-lg bg-indigo-600 px-3.5 py-1.5 text-xs font-medium text-white hover:bg-indigo-500 disabled:opacity-40"
                >
                  {linkSubmitting ? t("关联中...", "Linking...") : t("确认关联", "Link")}
                </button>
              )}
            </>
          }
        >
          {linkCandidates.length === 0 ? (
            <p className="rounded-xl border border-dashed border-zinc-200 p-6 text-center text-xs text-zinc-400 dark:border-zinc-800">{t("暂无其他可关联的任务。", "No other tasks available to link.")}</p>
          ) : (
            <div className="space-y-3 text-xs">
              <div>
                <label className="mb-1 block font-medium text-zinc-700 dark:text-zinc-300">{t("选择任务", "Task")}</label>
                <select autoFocus required value={linkTargetId} onChange={(e) => setLinkTargetId(e.target.value)} className="w-full rounded-lg border border-zinc-200 bg-white px-2.5 py-2 text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100">
                  <option value="">{t("请选择...", "Choose a task...")}</option>
                  {linkCandidates.map((cand) => {
                    const candResolved = resolveReadableTaskTitle(cand);
                    return (<option key={cand.id} value={cand.id} title={candResolved.fullTitle}> {candResolved.displayTitle} </option>);
                  })}
                </select>
              </div>
              <div>
                <label className="mb-1 block font-medium text-zinc-700 dark:text-zinc-300">{t("依赖类型", "Dependency")}</label>
                <select value={linkEdgeKind} onChange={(e) => setLinkEdgeKind(e.target.value as EdgeKind)} className="w-full rounded-lg border border-zinc-200 bg-white px-2.5 py-2 text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100">
                  <option value="hard_dependency">{t("硬依赖", "Hard Dependency")}</option> <option value="artifact_handoff">{t("产物交接", "Artifact Handoff")}</option>
                  <option value="soft_context">{t("软上下文", "Soft Context")}</option>
                </select>
              </div>
            </div>
          )}
        </ModalShell>
      )}
    </div>
  );
}
