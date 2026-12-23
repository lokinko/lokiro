import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { AlertTriangle, ArrowRight, ChevronDown, Clock, Copy, FileDiff, HelpCircle, Layers, Link2, Loader2, Lock, MessageSquare, Play, Plus, RefreshCw, RotateCcw, Save, Sparkles, Trash2, X } from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import {
  MAX_CHILDREN_PER_PARENT, type AgentProvider, type ApprovalPolicy, type DiscoveryMode, type IsolationMode, type PriorityLevel, type ReasoningEffort, type TaskContextPacketPreview, type TaskNode, type TaskStatus,
} from "../../types";
import { findProviderPreset, mergeProviderPresets } from "../../utils/modelPresets";
import {
  mergeDialogueAdjustments,
  mergeIncrementalDialogueNotes,
  parseTaskDialogueAdjustments,
  parseTaskIncrementalDialogueNotes,
} from "../../utils/runMode";
import { countCascadeDescendants } from "../../utils/taskHierarchy";
import {
  MAX_SUBAGENT_MAX_PARALLEL, MIN_SUBAGENT_MAX_PARALLEL, clampSubagentMaxParallel, isTaskFormDirty,
  normalizeSubagentAssist, normalizeSubagentMaxParallel, taskNodeToFormDraft, type TaskFormDraft,
} from "../../utils/taskInteraction";
import { priorityLevelToWeight, resolveTaskPriorityLevel } from "../../utils/taskPriority";
import { extractTaskSchedule } from "../../utils/taskSchedule";
import { isOverlyLongTaskTitle, resolveReadableTaskTitle } from "../../utils/taskTitle";
import { DiffViewer } from "../shared/DiffViewer";
import { ModelSelector, ModelTierCorrespondenceHint } from "../shared/ModelSelector";
import { PriorityBadge, PrioritySelector } from "../shared/PriorityBadge";
import { AuthorBadge, TaskPhasePill, TaskStatusPill, type TaskPhasePillKind } from "../shared/StatusBadges";
import { TaskConversationBadge, type LiveActivityView } from "../shared/TaskConversationBadge";
import { ScheduleBadge, TaskScheduleEditor } from "../shared/TaskScheduleEditor";

interface TaskInspectorDrawerProps { store: LokiroStore; task: TaskNode; onClose: () => void; }

export function TaskInspectorDrawer({ store, task, onClose }: TaskInspectorDrawerProps) {
  const {
    t, locale, edgeKindLabel, taskStatusLabel, isolationLabel, approvalPolicyLabel, discoveryModeLabel,
  } = useI18n();
  const [drawerTab, setDrawerTab] = useState<"overview" | "settings">("overview");

  const [title, setTitle] = useState(task.title);
  const [description, setDescription] = useState(task.description);
  const [acceptanceCriteria, setAcceptanceCriteria] = useState(
    String(task.metadata?.acceptance_criteria ?? "")
  );
  const [roleTag, setRoleTag] = useState(String(task.metadata?.role_tag ?? ""));
  const [runtimeHint, setRuntimeHint] = useState(String(task.metadata?.runtime_hint ?? ""));
  const [connectorProfileId, setConnectorProfileId] = useState(
    String(task.metadata?.connector_profile_id ?? "")
  );
  const [modelOverride, setModelOverride] = useState(String(task.metadata?.model ?? ""));
  const [effortOverride, setEffortOverride] = useState<ReasoningEffort | "">(
    (task.metadata?.effort as ReasoningEffort | undefined) ?? ""
  );
  const [status, setStatus] = useState<TaskStatus>(task.status);
  const [priority, setPriority] = useState<number>(task.priority);
  const [priorityLevel, setPriorityLevel] = useState<PriorityLevel>(() => resolveTaskPriorityLevel(task));
  const [isolationMode, setIsolationMode] = useState<IsolationMode>(task.isolation_mode);
  const [approvalPolicy, setApprovalPolicy] = useState<ApprovalPolicy>(task.approval_policy);
  const [preferredProvider, setPreferredProvider] = useState<AgentProvider | "">(task.preferred_provider ?? "");

  const [writeScope, setWriteScope] = useState<string[]>(task.write_scope);
  const [newWriteGlob, setNewWriteGlob] = useState("");
  const [readScope, setReadScope] = useState<string[]>(task.read_scope);
  const [newReadGlob, setNewReadGlob] = useState("");
  const [contextDocIds, setContextDocIds] = useState<string[]>(task.context_doc_ids);

  const [discMode, setDiscMode] = useState<DiscoveryMode>(task.discovery_policy.mode);
  const [groupId, setGroupId] = useState(String(task.metadata?.group_id ?? ""));
  const [maxMessages, setMaxMessages] = useState(task.discovery_policy.max_messages_per_run);
  const [allowedRoles, setAllowedRoles] = useState<string[]>(
    Array.isArray(task.metadata?.allowed_roles) ? (task.metadata.allowed_roles as string[]) : []
  );
  const [newAllowedRole, setNewAllowedRole] = useState("");
  const [allowDirectPeer, setAllowDirectPeer] = useState(task.discovery_policy.allow_direct_peer_messaging);
  const [subagentAssist, setSubagentAssist] = useState<boolean>(() => normalizeSubagentAssist(task.metadata));
  const [subagentMaxParallel, setSubagentMaxParallel] = useState<number>(() => normalizeSubagentMaxParallel(task.metadata));

  const [showAcceptanceCriteria, setShowAcceptanceCriteria] = useState(
    () => Boolean(String(task.metadata?.acceptance_criteria ?? "").trim())
  );
  const activeSchedule = extractTaskSchedule(task, store.schedulesByTaskId);
  const [showScheduleSection, setShowScheduleSection] = useState<boolean>(() => Boolean(activeSchedule));
  const [showDiscovery, setShowDiscovery] = useState(false);
  const [showContextPreview, setShowContextPreview] = useState(false);
  const [previewBudget, setPreviewBudget] = useState<number>(8192);
  const [contextPreview, setContextPreview] = useState<TaskContextPacketPreview | null>(null);
  const [contextPreviewLoading, setContextPreviewLoading] = useState(false);
  const [contextPreviewError, setContextPreviewError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [showAddSubtask, setShowAddSubtask] = useState(false);
  const [subTitle, setSubTitle] = useState("");
  const [subDesc, setSubDesc] = useState("");
  const [subScope, setSubScope] = useState("");
  const [subCreating, setSubCreating] = useState(false);
  const [generatingTitle, setGeneratingTitle] = useState(false);
  const [generatingSubTitle, setGeneratingSubTitle] = useState(false);
  const activity = store.taskActivityById[task.id] as LiveActivityView | undefined;
  const decomposing = Boolean(store.decomposingTaskIds[task.id]) ||
    Boolean(activity?.phase === "decomposing" && activity.active);
  const [decomposeNote, setDecomposeNote] = useState("");
  const [pendingNav, setPendingNav] = useState<
    { kind: "close" } | { kind: "select_task"; taskId: string; label?: string } | null
  >(null);

  const resetDraftToTask = useCallback((source: TaskNode) => {
    const base = taskNodeToFormDraft(source);
    setTitle(base.title);
    setDescription(base.description);
    setAcceptanceCriteria(base.acceptanceCriteria);
    if (base.acceptanceCriteria.trim()) {
      setShowAcceptanceCriteria(true);
    }
    setRoleTag(base.roleTag);
    setRuntimeHint(base.runtimeHint);
    setConnectorProfileId(base.connectorProfileId);
    setModelOverride(base.modelOverride);
    setEffortOverride(base.effortOverride);
    setStatus(base.status);
    setPriority(base.priority);
    setPriorityLevel(base.priorityLevel);
    setIsolationMode(base.isolationMode);
    setApprovalPolicy(base.approvalPolicy);
    setPreferredProvider(base.preferredProvider);
    setWriteScope(base.writeScope);
    setReadScope(base.readScope);
    setContextDocIds(base.contextDocIds);
    setDiscMode(base.discMode);
    setGroupId(base.groupId);
    setMaxMessages(base.maxMessages);
    setAllowedRoles(base.allowedRoles);
    setAllowDirectPeer(base.allowDirectPeer);
    setSubagentAssist(base.subagentAssist);
    setSubagentMaxParallel(base.subagentMaxParallel);
    setNewWriteGlob("");
    setNewReadGlob("");
    setNewAllowedRole("");
  }, []);

  const loadContextPreview = useCallback(
    async (budgetOverride?: number) => {
      const targetBudget = budgetOverride ?? previewBudget;
      setContextPreviewLoading(true);
      setContextPreviewError(null);
      try {
        const res = await store.loadTaskContextPacket(task.id, {
          run_id: store.activeRunId ?? undefined,
          token_budget: targetBudget,
        });
        setContextPreview(res);
      } catch (err) {
        setContextPreviewError(
          err instanceof Error ? err.message : t("加载上下文包预览失败", "Failed to load context packet preview")
        );
      } finally {
        setContextPreviewLoading(false);
      }
    },
    [previewBudget, store.activeRunId, store.loadTaskContextPacket, t, task.id]
  );

  useEffect(() => {
    setDecomposeNote("");
    setShowAddSubtask(false);
    setConfirmDelete(false);
    setContextPreview(null);
    setContextPreviewError(null);
    setPendingNav(null);
    setShowAcceptanceCriteria(Boolean(String(task.metadata?.acceptance_criteria ?? "").trim()));
    setShowScheduleSection(Boolean(extractTaskSchedule(task, store.schedulesByTaskId)));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [task.id]);

  useEffect(() => {
    if (!showContextPreview) return;
    void loadContextPreview(previewBudget);
  }, [loadContextPreview, previewBudget, showContextPreview, task.id, task.version]);

  useEffect(() => {
    resetDraftToTask(task);
    // Sync form fields only when the task identity or server version/timestamp actually changes,
    // so unrelated WebSocket listTasks refreshes never wipe in-progress user edits.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [task.id, task.version, task.updated_at, resetDraftToTask]);

  const currentDraft = useMemo<TaskFormDraft>(
    () => ({
      title,
      description,
      acceptanceCriteria,
      roleTag,
      runtimeHint,
      connectorProfileId,
      modelOverride,
      effortOverride,
      status,
      priority,
      priorityLevel,
      schedule: extractTaskSchedule(task),
      isolationMode,
      approvalPolicy,
      preferredProvider,
      writeScope,
      readScope,
      contextDocIds,
      discMode,
      groupId,
      maxMessages,
      allowedRoles,
      allowDirectPeer,
      subagentAssist,
      subagentMaxParallel,
    }),
    [
      title,
      description,
      acceptanceCriteria,
      roleTag,
      runtimeHint,
      connectorProfileId,
      modelOverride,
      effortOverride,
      status,
      priority,
      priorityLevel,
      task,
      isolationMode,
      approvalPolicy,
      preferredProvider,
      writeScope,
      readScope,
      contextDocIds,
      discMode,
      groupId,
      maxMessages,
      allowedRoles,
      allowDirectPeer,
      subagentAssist,
      subagentMaxParallel,
    ]
  );

  const isDirty = useMemo(() => isTaskFormDirty(task, currentDraft), [task, currentDraft]);

  useEffect(() => {
    if (!isDirty && pendingNav) {
      setPendingNav(null);
    }
  }, [isDirty, pendingNav]);

  const incomingEdges = store.edges.filter((e) => e.to_task_id === task.id);
  const outgoingEdges = store.edges.filter((e) => e.from_task_id === task.id);
  const taskLeases = store.leases.filter((l) => l.task_id === task.id);
  const taskMap = new Map(store.tasks.map((item) => [item.id, item]));
  const presets = useMemo(
    () => mergeProviderPresets(store.connectors?.provider_presets),
    [store.connectors?.provider_presets]
  );
  const antigravityPreset = useMemo(
    () => findProviderPreset(presets, "antigravity"),
    [presets]
  );

  useEffect(() => {
    if (drawerTab !== "settings" || store.backendMode !== "live") return;
    void store.refreshAntigravityModels({ silent: true });
  }, [drawerTab, store.backendMode, store.refreshAntigravityModels]);
  const childTaskIds = Array.from(
    new Set([...store.tasks .filter((item) => item.parent_task_id === task.id && item.status !== "cancelled") .map((item) => item.id), ...outgoingEdges .map((e) => e.to_task_id) .filter((tid) => { const ct = taskMap.get(tid); return ct && ct.status !== "cancelled"; })])
  );
  const childrenCount = childTaskIds.length;
  const childTasks = childTaskIds
    .map((cid) => taskMap.get(cid))
    .filter((ct): ct is TaskNode => Boolean(ct));
  const doneChildrenCount = childTasks.filter((ct) => ct.status === "done").length;
  const inReviewChildrenCount = childTasks.filter((ct) => ct.status === "in_review").length;
  const childConflicts = store.worktreeConflicts.filter(
    (c) => c.status !== "resolved" && childTaskIds.includes(c.incoming_task_id)
  );
  const parentPhaseKind: TaskPhasePillKind | null = (() => {
    if (decomposing) return "decomposing";
    if (
      (activity?.phase === "optimizing" && activity.active) ||
      (childrenCount > 0 && (task.status === "running" || task.status === "claimed"))
    ) { return "optimizing"; }
    if (
      childConflicts.some((c) => c.status === "resolving") ||
      (activity?.phase === "merging" && activity.mergeStatus === "conflict_resolving")
    ) { return "conflict_resolving"; }
    if (
      childConflicts.some((c) => c.status === "escalated") ||
      (activity?.phase === "merging" && activity.mergeStatus === "escalated")
    ) { return "merge_escalated"; }
    if (
      childConflicts.some((c) => c.status === "failed") ||
      (activity?.phase === "merging" && activity.mergeStatus === "failed")
    ) { return "merge_failed"; }
    if (activity?.phase === "merging" && (activity.active || activity.mergeStatus === "merging")) { return "merging"; }
    if (activity?.phase === "optimizing" && task.status === "done") { return "optimized"; }
    if (activity?.phase === "merging" && activity.mergeStatus === "merged" && task.status !== "done") { return "merged"; }
    return null;
  })();
  const drawerMergeProgress = typeof activity?.mergedChildCount === "number" &&
    typeof activity?.totalChildCount === "number" &&
    activity.totalChildCount > 0 ? { done: activity.mergedChildCount, total: activity.totalChildCount } : childrenCount > 0 &&
        (parentPhaseKind === "merging" ||
          parentPhaseKind === "conflict_resolving" ||
          parentPhaseKind === "merged") ? { done: doneChildrenCount, total: childrenCount } : null;
  const remainingSlots = Math.max(0, MAX_CHILDREN_PER_PARENT - childrenCount);
  const cascadeDescendantCount = useMemo(
    () => countCascadeDescendants(task.id, store.tasks, store.edges),
    [task.id, store.tasks, store.edges]
  );
  const isHumanCreated = (task.created_by_type ?? "human") === "human";
  const parentTask = task.parent_task_id ? taskMap.get(task.parent_task_id) : undefined;

  const singleWindowConvId = useMemo(() => {
    if (activity?.singleWindowConversationId) return activity.singleWindowConversationId;
    if (typeof task.metadata?.single_window_conversation_id === "string" && task.metadata.single_window_conversation_id.trim()) {
      return task.metadata.single_window_conversation_id.trim();
    }
    return null;
  }, [activity?.singleWindowConversationId, task.metadata?.single_window_conversation_id]);

  const dialogueClarificationRounds = useMemo(() => {
    const metaRounds =
      typeof task.metadata?.dialogue_clarification_rounds === "number"
        ? task.metadata.dialogue_clarification_rounds
        : 0;
    return Math.max(metaRounds, activity?.dialogueClarificationRounds ?? 0);
  }, [activity?.dialogueClarificationRounds, task.metadata?.dialogue_clarification_rounds]);

  const incrementalDialogueNotes = useMemo(
    () =>
      mergeIncrementalDialogueNotes(
        parseTaskIncrementalDialogueNotes(task.metadata),
        activity?.dialogueIncrementalNotes
      ),
    [activity?.dialogueIncrementalNotes, task.metadata]
  );

  const dialogueAdjustments = useMemo(
    () =>
      mergeDialogueAdjustments(
        parseTaskDialogueAdjustments(task.metadata),
        activity?.dialogueAdjustments
      ),
    [activity?.dialogueAdjustments, task.metadata]
  );

  const originalDescriptionText = useMemo(() => {
    if (typeof task.metadata?.original_description === "string" && task.metadata.original_description.trim()) {
      return task.metadata.original_description.trim();
    }
    const first = dialogueAdjustments[0];
    return (first?.original_description ?? first?.previous_description ?? "").trim() || null;
  }, [dialogueAdjustments, task.metadata?.original_description]);

  const hasAutoDescriptionAdjustment = Boolean(
    dialogueAdjustments.length > 0 ||
      (originalDescriptionText && originalDescriptionText !== task.description.trim())
  );
  const pendingClarificationQuestions = activity?.pendingClarificationQuestions ?? [];
  const hasSingleWindowDialogueSection = Boolean(
    singleWindowConvId ||
      dialogueClarificationRounds > 0 ||
      incrementalDialogueNotes.length > 0 ||
      hasAutoDescriptionAdjustment ||
      pendingClarificationQuestions.length > 0
  );

  const addGlob = (
    val: string, list: string[], setter: (next: string[]) => void, clearInput: () => void
  ) => { const trimmed = val.trim(); if (!trimmed || list.includes(trimmed)) return; setter([...list, trimmed]); clearInput(); };

  const saveChanges = useCallback(async (): Promise<boolean> => {
    if (saving) return false;
    setSaving(true);
    try {
      const allowedChannels = Array.from(
        new Set([
          ...task.discovery_policy.allowed_channels.filter((c) => !c.startsWith("group:")),
          ...(groupId.trim() ? [`group:${groupId.trim()}`] : []),
        ])
      );
      const nextTitle = title.trim() || task.title;
      const titleWasEdited = nextTitle !== task.title;
      const nextPriorityWeight = priorityLevelToWeight(priorityLevel);
      await store.updateTask(task.id, {
        title: nextTitle, description, status, kanban_column: status, priority: nextPriorityWeight, priority_level: priorityLevel, isolation_mode: isolationMode, approval_policy: approvalPolicy, preferred_provider: preferredProvider ? preferredProvider : null, write_scope: writeScope, read_scope: readScope, context_doc_ids: contextDocIds,
        discovery_policy: { ...task.discovery_policy, mode: discMode, allowed_channels: allowedChannels, max_messages_per_run: Number(maxMessages) || 20, allow_direct_peer_messaging: allowDirectPeer },
        metadata: {
          ...task.metadata, priority_level: priorityLevel, acceptance_criteria: acceptanceCriteria, role_tag: roleTag.trim() || undefined, runtime_hint: runtimeHint.trim() || undefined, connector_profile_id: connectorProfileId || undefined, model: modelOverride.trim() || undefined, effort: effortOverride || undefined, group_id: groupId.trim() || undefined,
          allowed_roles: allowedRoles, subagent_assist: subagentAssist, subagent_max_parallel: clampSubagentMaxParallel(subagentMaxParallel), ...(titleWasEdited ? { title_manually_edited: true } : {}),
        },
        expected_version: task.version,
      });
      store.notify("success", t(`已保存「${nextTitle}」`, `Saved "${nextTitle}"`));
      return true;
    } catch {
      // updateTask already displays error toast on 409 conflict or API failure
      return false;
    } finally { setSaving(false); }
  }, [
    acceptanceCriteria, allowDirectPeer, allowedRoles, approvalPolicy, connectorProfileId, contextDocIds, description, discMode, effortOverride, groupId, isolationMode, maxMessages, modelOverride, preferredProvider, priorityLevel, readScope, roleTag, runtimeHint, saving, status, store, subagentAssist, subagentMaxParallel, t, task, title, writeScope,
  ]);

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!isDirty) return;
    await saveChanges();
  };

  const executePendingNav = useCallback(
    (action: { kind: "close" } | { kind: "select_task"; taskId: string; label?: string }) => {
      setPendingNav(null);
      if (action.kind === "close") {
        onClose();
      } else {
        store.setSelectedTaskId(action.taskId);
      }
    },
    [onClose, store]
  );

  const requestClose = useCallback(() => {
    if (isDirty) {
      setPendingNav({ kind: "close" });
      return;
    }
    onClose();
  }, [isDirty, onClose]);

  const requestSelectTask = useCallback(
    (targetId: string, label?: string) => {
      if (targetId === task.id) return;
      if (isDirty) {
        setPendingNav({ kind: "select_task", taskId: targetId, label });
        return;
      }
      store.setSelectedTaskId(targetId);
    },
    [isDirty, store, task.id]
  );

  const saveChangesRef = useRef(saveChanges);
  saveChangesRef.current = saveChanges;
  const isDirtyRef = useRef(isDirty);
  isDirtyRef.current = isDirty;
  const savingRef = useRef(saving);
  savingRef.current = saving;
  const pendingNavRef = useRef(pendingNav);
  pendingNavRef.current = pendingNav;

  // Ctrl/Cmd+S quick save & Escape guard when unsaved edits exist
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented) return;
      if (document.querySelector('[role="dialog"]')) return;

      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "s") {
        e.preventDefault();
        if (isDirtyRef.current && !savingRef.current) {
          void saveChangesRef.current();
        }
        return;
      }

      if (e.key === "Escape") {
        if (document.querySelector('[data-model-selector-open="true"]')) return;
        if (pendingNavRef.current) {
          e.preventDefault();
          e.stopPropagation();
          setPendingNav(null);
          return;
        }
        if (isDirtyRef.current) {
          e.preventDefault();
          e.stopPropagation();
          setPendingNav({ kind: "close" });
        }
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, []);

  const handleDelete = async () => {
    setDeleting(true);
    try {
      await store.deleteTask(task.id);
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("删除任务失败", "Failed to delete task")
      );
    } finally { setDeleting(false); setConfirmDelete(false); }
  };

  const handleDeleteEdge = async (edgeId: string) => {
    try {
      await store.deleteEdge(edgeId);
    } catch (err) { store.notify( "error", err instanceof Error ? err.message : t("断开连线失败", "Failed to remove edge") ); }
  };

  const fieldCls =
    "w-full rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 text-xs text-zinc-900 outline-none transition focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100";

  return (
    <>
      {/* Mobile backdrop for overlay sheet */}
      <div aria-hidden="true" onClick={requestClose} className="fixed inset-0 z-30 bg-zinc-950/40 backdrop-blur-[1px] md:hidden" />
      <aside className="fixed inset-y-0 right-0 z-40 flex h-full w-full max-w-[420px] flex-col border-l border-zinc-200/80 bg-white shadow-2xl md:static md:z-auto md:w-[400px] md:shrink-0 md:shadow-none dark:border-zinc-800/80 dark:bg-zinc-900">
      {/* Clean Header */}
      <div className="flex items-center justify-between gap-2 border-b border-zinc-200/80 px-4 py-3 dark:border-zinc-800/80">
        <div className="flex min-w-0 flex-wrap items-center gap-1.5">
          <PriorityBadge level={priorityLevel} compact />
          <TaskStatusPill status={task.status} />
          {activeSchedule && <ScheduleBadge schedule={activeSchedule} compact />}
          <AuthorBadge authorType={task.created_by_type} />
          <span title={`${task.id} · v${task.version}`} className="truncate font-mono text-[10px] text-zinc-400">v{task.version}</span>
          {isDirty && (
            <span className="inline-flex shrink-0 items-center gap-1 rounded-full bg-amber-500/15 px-2 py-0.5 text-[10px] font-medium text-amber-700 dark:bg-amber-500/20 dark:text-amber-300">
              <span className="h-1.5 w-1.5 rounded-full bg-amber-500" />
              {t("未保存", "Unsaved")}
            </span>
          )}
        </div>

        <div className="flex shrink-0 items-center gap-1.5">
          <button
            type="button"
            title={
              task.status === "failed" || task.status === "running" || task.status === "claimed"
                ? t("从此任务续跑（保留已完成进度与断点）", "Resume from this task (preserving checkpoints)")
                : t("从此任务开始运行", "Run from this task")
            }
            onClick={() => store.setCompileModalEntryIds([task.id])}
            className={`inline-flex items-center gap-1 rounded-lg px-2.5 py-1 text-xs font-medium text-white transition ${
              task.status === "failed" || task.status === "running" || task.status === "claimed"
                ? "bg-sky-600 hover:bg-sky-500"
                : "bg-indigo-600 hover:bg-indigo-500"
            }`}
          >
            <Play className="h-3 w-3 fill-current" />
            {task.status === "failed" || task.status === "running" || task.status === "claimed"
              ? t("续跑", "Resume")
              : t("运行", "Run")}
          </button>
          <button type="button" onClick={requestClose} aria-label="Close inspector" className="rounded-lg p-1 text-zinc-400 transition hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"><X className="h-4 w-4" /></button>
        </div>
      </div>

      {/* Inline Unsaved Changes Guard Bar */}
      {pendingNav && isDirty && (
        <div className="border-b border-amber-300/80 bg-amber-50/90 px-4 py-2.5 text-[11px] text-amber-900 dark:border-amber-500/35 dark:bg-amber-950/40 dark:text-amber-100">
          <div className="flex items-start gap-1.5 font-medium">
            <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-amber-600 dark:text-amber-400" />
            <span>
              {pendingNav.kind === "close"
                ? t("当前任务有未保存修改，关闭前要如何处理？", "You have unsaved changes. Save before closing?")
                : t(
                    `当前任务有未保存修改，切换至「${pendingNav.label ?? "目标任务"}」前要如何处理？`,
                    `Unsaved changes. Save before switching to "${pendingNav.label ?? "selected task"}"?`
                  )}
            </span>
          </div>
          <div className="mt-2 flex flex-wrap items-center justify-end gap-1.5">
            <button
              type="button"
              disabled={saving}
              onClick={() => setPendingNav(null)}
              className="rounded-md px-2 py-1 font-medium text-amber-800 transition hover:bg-amber-200/60 dark:text-amber-200 dark:hover:bg-amber-500/20"
            >
              {t("取消", "Cancel")}
            </button>
            <button
              type="button"
              disabled={saving}
              onClick={() => {
                resetDraftToTask(task);
                executePendingNav(pendingNav);
              }}
              className="rounded-md border border-amber-400/70 bg-white/80 px-2 py-1 font-medium text-amber-900 transition hover:bg-white dark:border-amber-500/40 dark:bg-zinc-900/70 dark:text-amber-200"
            >
              {pendingNav.kind === "close" ? t("放弃并关闭", "Discard & Close") : t("放弃并切换", "Discard & Switch")}
            </button>
            <button
              type="button"
              disabled={saving}
              onClick={async () => {
                const ok = await saveChanges();
                if (ok) executePendingNav(pendingNav);
              }}
              className="rounded-md bg-indigo-600 px-2.5 py-1 font-medium text-white transition hover:bg-indigo-500 disabled:opacity-50"
            >
              {saving
                ? t("保存中...", "Saving...")
                : pendingNav.kind === "close"
                ? t("保存并关闭", "Save & Close")
                : t("保存并切换", "Save & Switch")}
            </button>
          </div>
        </div>
      )}

      {/* Two-tab switcher */}
      <div className="border-b border-zinc-200/80 px-4 py-2 dark:border-zinc-800/80">
        <div className="grid grid-cols-2 rounded-lg bg-zinc-100 p-0.5 text-xs dark:bg-zinc-950">
          <button type="button" onClick={() => setDrawerTab("overview")} className={`rounded-md py-1 font-medium transition ${ drawerTab === "overview" ? "bg-white text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-zinc-100" : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200" }`}>
            {t("概览", "Overview")}
          </button>
          <button type="button" onClick={() => setDrawerTab("settings")} className={`rounded-md py-1 font-medium transition ${ drawerTab === "settings" ? "bg-white text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-zinc-100" : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200" }`}>
            {t("智能体与范围", "Agent & Scope")}
          </button>
        </div>
      </div>

      {/* Form Body */}
      <form onSubmit={handleSave} className="flex flex-1 flex-col overflow-hidden">
        <div className="flex-1 space-y-4 overflow-y-auto p-4 text-xs">
          {drawerTab === "overview" ? (
            <>
              {(activity || parentPhaseKind) && (
                <div className="space-y-2">
                  <div className="flex flex-wrap items-center justify-between gap-2"><label className="block text-[11px] font-medium text-zinc-500 dark:text-zinc-400">{t("实时阶段与关联对话", "Live Phase & Linked Conversation")}</label> {parentPhaseKind && ( <TaskPhasePill kind={parentPhaseKind} progress={drawerMergeProgress} compact /> )}</div>
                  {activity && ( <TaskConversationBadge activity={activity} taskStatus={task.status} variant="detailed" onCopied={(convId) => store.notify( "info", t(`已复制对话 ID ${convId.slice(0, 8)}`, `Copied conversation ID ${convId.slice(0, 8)}`) ) } /> )}
                </div>
              )}

              {/* Single-Window Shared Session, Incremental Dialogue Notes & Automatic Content Adjustments */}
              {hasSingleWindowDialogueSection && (
                <div className="space-y-2.5 rounded-xl border border-indigo-200/80 bg-indigo-50/40 p-3 dark:border-indigo-500/30 dark:bg-indigo-950/20">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="inline-flex items-center gap-1.5 text-[11px] font-semibold text-indigo-900 dark:text-indigo-200">
                      <Link2 className="h-3.5 w-3.5 shrink-0 text-indigo-500" />
                      <span>{t("顺序单窗对话与动态调整", "Single-Window Dialogue & Adjustments")}</span>
                    </div>
                    <div className="flex flex-wrap items-center gap-1 text-[10px]">
                      {dialogueClarificationRounds > 0 && (
                        <span className="rounded-md bg-sky-500/12 px-1.5 py-0.5 font-medium text-sky-700 dark:text-sky-300">
                          {t(`已澄清 ${dialogueClarificationRounds} 轮`, `${dialogueClarificationRounds} clarified`)}
                        </span>
                      )}
                      {singleWindowConvId && (
                        <button
                          type="button"
                          title={t(`复制共享单窗会话 ID: ${singleWindowConvId}`, `Copy shared window ID: ${singleWindowConvId}`)}
                          onClick={async () => {
                            try {
                              await navigator.clipboard?.writeText(singleWindowConvId);
                              store.notify("info", t(`已复制单窗会话 ID ${singleWindowConvId.slice(0, 8)}`, `Copied single-window ID ${singleWindowConvId.slice(0, 8)}`));
                            } catch { /* ignore */ }
                          }}
                          className="inline-flex items-center gap-1 rounded-md border border-indigo-300/60 bg-white/80 px-1.5 py-0.5 font-mono text-indigo-700 transition hover:bg-white dark:border-indigo-500/40 dark:bg-zinc-900/70 dark:text-indigo-200"
                        >
                          <Copy className="h-2.5 w-2.5" />
                          <span>#{singleWindowConvId.slice(0, 8)}</span>
                        </button>
                      )}
                    </div>
                  </div>

                  {pendingClarificationQuestions.length > 0 && (
                    <div className="space-y-1.5 rounded-lg border border-amber-400/60 bg-amber-50/90 p-2.5 text-[11px] text-amber-950 dark:border-amber-500/40 dark:bg-amber-950/35 dark:text-amber-100">
                      <div className="flex items-center justify-between gap-2">
                        <span className="inline-flex items-center gap-1 font-semibold">
                          <HelpCircle className="h-3.5 w-3.5 shrink-0 text-amber-600 dark:text-amber-300" />
                          {t("模型反问待人工澄清", "Model Questions Awaiting Reply")}
                        </span>
                        <button
                          type="button"
                          onClick={() => store.setActiveTab("approvals")}
                          className="rounded-md bg-amber-600 px-2 py-0.5 text-[10px] font-medium text-white transition hover:bg-amber-500"
                        >
                          {t("前往审批答复", "Reply in Approvals")}
                        </button>
                      </div>
                      <ol className="list-decimal space-y-1 pl-4 text-[11px] leading-relaxed">
                        {pendingClarificationQuestions.map((q, idx) => (
                          <li key={idx}>{q}</li>
                        ))}
                      </ol>
                    </div>
                  )}

                  {incrementalDialogueNotes.length > 0 && (
                    <div className="space-y-1.5">
                      <div className="flex items-center gap-1 text-[11px] font-medium text-teal-800 dark:text-teal-300">
                        <MessageSquare className="h-3 w-3 shrink-0" />
                        <span>
                          {t(
                            `接收到的上游增量对话补充 (${incrementalDialogueNotes.length})`,
                            `Upstream Incremental Dialogue Notes (${incrementalDialogueNotes.length})`
                          )}
                        </span>
                      </div>
                      <div className="space-y-1.5">
                        {incrementalDialogueNotes.map((note, idx) => {
                          const srcTask = note.source_task_id ? taskMap.get(note.source_task_id) : undefined;
                          const srcLabel =
                            note.source_task_title ??
                            (srcTask ? resolveReadableTaskTitle(srcTask).displayTitle : note.source_task_id);
                          return (
                            <div
                              key={note.id ?? `note-${idx}`}
                              className="rounded-lg border border-teal-200/80 bg-white/85 p-2.5 text-[11px] dark:border-teal-500/30 dark:bg-zinc-900/75"
                            >
                              {srcLabel && (
                                <div className="mb-1 flex items-center justify-between gap-2 text-[10px] text-teal-700 dark:text-teal-300">
                                  <span className="truncate font-medium">
                                    {t("来自上游：", "From: ")}
                                    {srcLabel}
                                  </span>
                                  {note.conversation_id && (
                                    <span className="shrink-0 font-mono opacity-75">
                                      #{note.conversation_id.slice(0, 8)}
                                    </span>
                                  )}
                                </div>
                              )}
                              <p className="whitespace-pre-wrap break-words leading-relaxed text-zinc-800 dark:text-zinc-100">
                                {note.content}
                              </p>
                              {note.reason && (
                                <p className="mt-1 text-[10px] text-zinc-500 dark:text-zinc-400">
                                  <span className="font-medium">{t("补充理由：", "Reason: ")}</span>
                                  {note.reason}
                                </p>
                              )}
                            </div>
                          );
                        })}
                      </div>
                    </div>
                  )}

                  {hasAutoDescriptionAdjustment && (
                    <div className="space-y-2">
                      <div className="flex items-center gap-1 text-[11px] font-medium text-violet-800 dark:text-violet-300">
                        <FileDiff className="h-3 w-3 shrink-0" />
                        <span>
                          {t(
                            `任务内容自动调整对比（原文 vs 调整后）`,
                            `Auto-Adjusted Task Content (Original vs Adjusted)`
                          )}
                        </span>
                      </div>

                      {dialogueAdjustments.length > 0 ? (
                        <div className="space-y-2">
                          {dialogueAdjustments.map((adj, idx) => {
                            const srcTask = adj.source_task_id ? taskMap.get(adj.source_task_id) : undefined;
                            const srcLabel =
                              adj.source_task_title ??
                              (srcTask ? resolveReadableTaskTitle(srcTask).displayTitle : adj.source_task_id);
                            const beforeText = (adj.previous_description ?? adj.original_description ?? originalDescriptionText ?? "").trim();
                            const afterText = (adj.adjusted_description ?? adj.new_description ?? task.description ?? "").trim();
                            const rationale = adj.reason ?? adj.rationale ?? adj.summary;
                            return (
                              <div
                                key={adj.id ?? `adj-${idx}`}
                                className="space-y-2 rounded-lg border border-violet-200/80 bg-white/85 p-2.5 text-[11px] dark:border-violet-500/30 dark:bg-zinc-900/75"
                              >
                                {(srcLabel || rationale) && (
                                  <div className="space-y-0.5">
                                    {srcLabel && (
                                      <div className="text-[10px] font-medium text-violet-700 dark:text-violet-300">
                                        {t("触发来源：", "Triggered by: ")}
                                        {srcLabel}
                                      </div>
                                    )}
                                    {rationale && (
                                      <p className="text-[11px] leading-snug text-zinc-700 dark:text-zinc-200">
                                        <span className="font-semibold text-violet-700 dark:text-violet-300">
                                          {t("调整理由：", "Rationale: ")}
                                        </span>
                                        {rationale}
                                      </p>
                                    )}
                                  </div>
                                )}
                                {beforeText && afterText && beforeText !== afterText ? (
                                  <DiffViewer
                                    before={beforeText}
                                    after={afterText}
                                    beforeLabel={t("原文", "Original")}
                                    afterLabel={t("调整后内容", "Adjusted")}
                                  />
                                ) : (
                                  <div className="grid gap-1.5 text-[10px]">
                                    {beforeText && (
                                      <div className="rounded-md bg-rose-500/8 p-2 text-rose-900 dark:text-rose-200">
                                        <div className="mb-0.5 font-semibold opacity-80">{t("原文", "Original")}</div>
                                        <p className="whitespace-pre-wrap break-words">{beforeText}</p>
                                      </div>
                                    )}
                                    {afterText && (
                                      <div className="rounded-md bg-emerald-500/8 p-2 text-emerald-900 dark:text-emerald-200">
                                        <div className="mb-0.5 font-semibold opacity-80">{t("调整后内容", "Adjusted")}</div>
                                        <p className="whitespace-pre-wrap break-words">{afterText}</p>
                                      </div>
                                    )}
                                  </div>
                                )}
                              </div>
                            );
                          })}
                        </div>
                      ) : (
                        originalDescriptionText && (
                          <DiffViewer
                            before={originalDescriptionText}
                            after={task.description}
                            beforeLabel={t("原文", "Original")}
                            afterLabel={t("当前调整后内容", "Adjusted")}
                          />
                        )
                      )}
                    </div>
                  )}
                </div>
              )}

              <div className="space-y-1.5">
                <div className="flex items-center justify-between gap-2">
                  <label className="block text-[11px] font-medium text-zinc-500 dark:text-zinc-400">{t("标题", "Title")}</label>
                  {isOverlyLongTaskTitle(title) && (
                    <button
                      type="button"
                      disabled={generatingTitle}
                      onClick={async () => {
                        setGeneratingTitle(true);
                        try {
                          const res = await store.generateTaskTitle({ text: title, description, language: locale });
                          setTitle(res.title);
                          setDescription(res.description);
                        } finally { setGeneratingTitle(false); }
                      }}
                      className="inline-flex items-center gap-1 rounded-md bg-indigo-600 px-2 py-0.5 text-[10px] font-medium text-white transition hover:bg-indigo-500 disabled:opacity-50"
                    >
                      {generatingTitle ? (
                        <Loader2 className="h-3 w-3 animate-spin" />
                      ) : (
                        <Sparkles className="h-3 w-3" />
                      )}
                      {t("精简标题", "Auto-title")}
                    </button>
                  )}
                </div>
                <input required value={title} onChange={(e) => setTitle(e.target.value)} className="w-full rounded-lg border border-zinc-200 bg-white px-3 py-2 text-sm font-medium text-zinc-900 outline-none transition focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100" />
                {typeof task.metadata?.original_title === "string" &&
                  task.metadata.original_title.trim() &&
                  task.metadata.original_title.trim() !== title.trim() && (
                    <p title={task.metadata.original_title} className="rounded-lg border border-zinc-200/80 bg-zinc-50/80 px-2.5 py-1.5 text-[11px] leading-relaxed text-zinc-500 dark:border-zinc-800 dark:bg-zinc-950/60 dark:text-zinc-400">
                      <span className="font-medium text-zinc-600 dark:text-zinc-300">{t("原始需求：", "Original: ")}</span>
                      {task.metadata.original_title}
                    </p>
                  )}
              </div>

              <div>
                <label className="mb-1 block text-[11px] font-medium text-zinc-500 dark:text-zinc-400">{t("描述", "Description")}</label>
                <textarea rows={3} value={description} onChange={(e) => setDescription(e.target.value)} placeholder={t("补充任务目标与背景...", "Describe the goal and context...")} className={fieldCls} />
              </div>

              <div className="space-y-3">
                <div>
                  <label className="mb-1 block text-[11px] font-medium text-zinc-500 dark:text-zinc-400">{t("状态", "Status")}</label>
                  <select value={status} onChange={(e) => setStatus(e.target.value as TaskStatus)} className={fieldCls}>
                    {(
                      [
                        "backlog", "ready", "claimed", "running", "in_review", "done", "blocked", "failed", "cancelled",
                      ] as TaskStatus[]
                    ).map((s) => (
                      <option key={s} value={s}>{taskStatusLabel(s, true)}</option>
                    ))}
                  </select>
                </div>
                <div>
                  <div className="mb-1 flex items-center justify-between">
                    <label className="block text-[11px] font-medium text-zinc-500 dark:text-zinc-400">{t("优先级", "Priority")}</label>
                    <span className="font-mono text-[10px] text-zinc-400">{t("权重", "Weight")} {priorityLevelToWeight(priorityLevel)}</span>
                  </div>
                  <PrioritySelector
                    value={priorityLevel}
                    onChange={(lvl) => {
                      setPriorityLevel(lvl);
                      setPriority(priorityLevelToWeight(lvl));
                    }}
                  />
                </div>
              </div>

              {/* Collapsible Scheduled Execution Section */}
              <div className="rounded-xl border border-zinc-200/80 bg-zinc-50/50 dark:border-zinc-800 dark:bg-zinc-950/40">
                <button
                  type="button"
                  aria-expanded={showScheduleSection}
                  onClick={() => setShowScheduleSection((v) => !v)}
                  className="flex w-full items-center justify-between gap-2 px-3 py-2.5 text-left text-[11px] font-semibold text-zinc-700 dark:text-zinc-200"
                >
                  <span className="inline-flex min-w-0 items-center gap-1.5">
                    <Clock className="h-3.5 w-3.5 shrink-0 text-indigo-500" />
                    <span>{t("定时执行", "Scheduled Execution")}</span>
                    {activeSchedule ? (
                      <ScheduleBadge schedule={activeSchedule} compact />
                    ) : (
                      <span className="font-normal text-zinc-400">{t("未配置", "Not set")}</span>
                    )}
                  </span>
                  <ChevronDown className={`h-3.5 w-3.5 shrink-0 text-zinc-400 transition-transform ${showScheduleSection ? "rotate-180" : ""}`} />
                </button>
                {showScheduleSection && (
                  <div className="border-t border-zinc-200/80 p-3 dark:border-zinc-800">
                    <TaskScheduleEditor
                      schedule={activeSchedule}
                      onSave={async (cfg) => {
                        await store.upsertTaskSchedule(task.id, cfg);
                      }}
                      onDelete={async () => {
                        await store.deleteTaskSchedule(task.id);
                      }}
                      onTriggerNow={async () => {
                        await store.triggerTaskSchedule(task.id);
                      }}
                      onValidate={store.validateSchedule}
                    />
                  </div>
                )}
              </div>

              {showAcceptanceCriteria || acceptanceCriteria.trim() ? (
                <div>
                  <label className="mb-1 block text-[11px] font-medium text-zinc-500 dark:text-zinc-400">{t("验收标准", "Acceptance Criteria")}</label>
                  <textarea rows={2} value={acceptanceCriteria} onChange={(e) => setAcceptanceCriteria(e.target.value)} placeholder={t("可选：测试要求或交付标准...", "Optional tests or verification criteria...")} className={fieldCls} />
                </div>
              ) : (
                <div>
                  <button
                    type="button"
                    onClick={() => setShowAcceptanceCriteria(true)}
                    className="inline-flex items-center gap-1 rounded-lg border border-dashed border-zinc-200 px-2.5 py-1.5 text-[11px] font-medium text-zinc-500 transition hover:border-indigo-300 hover:bg-indigo-50/40 hover:text-indigo-600 dark:border-zinc-800 dark:text-zinc-400 dark:hover:border-indigo-500/40 dark:hover:bg-indigo-500/10 dark:hover:text-indigo-300"
                  >
                    <Plus className="h-3 w-3" />
                    {t("添加验收标准", "Add Acceptance Criteria")}
                  </button>
                </div>
              )}

              {/* Subtasks & Top-Down Decomposition */}
              <div className="space-y-2.5 rounded-xl border border-zinc-200/80 bg-zinc-50/70 p-3 dark:border-zinc-800 dark:bg-zinc-950/60">
                <div className="flex items-center justify-between gap-2">
                  <div className="flex flex-wrap items-center gap-1.5">
                    <span className="font-medium text-zinc-800 dark:text-zinc-200">
                      {t("子任务", "Subtasks")}{" "}
                      <span className="font-mono text-[11px] text-zinc-400">{childrenCount}/{MAX_CHILDREN_PER_PARENT}</span>
                    </span>
                    {childrenCount > 0 && ( <span className="rounded bg-emerald-500/10 px-1.5 py-0.5 text-[10px] font-medium text-emerald-700 dark:text-emerald-300">{t(`已完成 ${doneChildrenCount}/${childrenCount}`, `Done ${doneChildrenCount}/${childrenCount}`)}</span> )}
                    {inReviewChildrenCount > 0 && ( <span className="rounded bg-violet-500/10 px-1.5 py-0.5 text-[10px] font-medium text-violet-700 dark:text-violet-300">{t(`待验收 ${inReviewChildrenCount}`, `Review ${inReviewChildrenCount}`)}</span> )}
                  </div>
                  {parentTask && (() => {
                    const parentResolved = resolveReadableTaskTitle(parentTask);
                    return (
                      <button type="button" title={parentResolved.fullTitle} onClick={() => requestSelectTask(parentTask.id, parentResolved.displayTitle)} className="truncate text-[11px] font-medium text-indigo-600 hover:underline dark:text-indigo-400">
                        ↑ {parentResolved.displayTitle}
                      </button>
                    );
                  })()}
                </div>

                {childTasks.length > 0 && (
                  <div className="space-y-1.5">
                    {childTasks.map((ct) => {
                      const ctAct = store.taskActivityById[ct.id] as LiveActivityView | undefined;
                      const ctConflict = store.worktreeConflicts.find(
                        (c) => c.status !== "resolved" && c.incoming_task_id === ct.id
                      );
                      const ctResolved = resolveReadableTaskTitle(ct);
                      return (
                        <button
                          key={ct.id}
                          type="button"
                          onClick={() => requestSelectTask(ct.id, ctResolved.displayTitle)}
                          className="flex w-full items-center justify-between gap-2 rounded-lg border border-zinc-200/80 bg-white px-2.5 py-1.5 text-left transition hover:border-indigo-300 hover:bg-indigo-50/40 dark:border-zinc-800 dark:bg-zinc-900 dark:hover:border-indigo-500/50 dark:hover:bg-indigo-500/10"
                        >
                          <div className="min-w-0 flex-1">
                            <div title={ctResolved.fullTitle} className="truncate text-[11px] font-medium text-zinc-800 dark:text-zinc-100">{ctResolved.displayTitle}</div>
                            {ctConflict && ( <div className="truncate text-[10px] text-amber-600 dark:text-amber-300">{ctConflict.status === "resolving" ? t("合并冲突协同中", "Resolving merge conflict") : t("合并冲突待介入", "Conflict needs review")}</div> )}
                          </div>
                          <div className="flex shrink-0 items-center gap-1">{ctAct?.phase === "merging" && ctAct.active && ( <TaskPhasePill kind="merging" compact /> )} <TaskStatusPill status={ct.status} /></div>
                        </button>
                      );
                    })}
                  </div>
                )}

                {(Boolean(task.metadata?.decomposition_summary) ||
                  Boolean(task.metadata?.shared_conversation_id)) && (
                  <div className="space-y-1 rounded-lg border border-emerald-200/70 bg-emerald-500/5 px-2.5 py-2 text-[11px] dark:border-emerald-500/30 dark:bg-emerald-500/10">
                    <div className="flex flex-wrap items-center justify-between gap-1.5">
                      <span className="font-medium text-emerald-700 dark:text-emerald-300">{t("继承父上下文", "Inherited Context")}</span>
                      {typeof task.metadata?.shared_conversation_id === "string" &&
                        task.metadata.shared_conversation_id && (
                          <span title={task.metadata.shared_conversation_id} className="rounded bg-white/80 px-1.5 py-0.5 font-mono text-[10px] text-emerald-700 dark:bg-zinc-900/70 dark:text-emerald-200">#{task.metadata.shared_conversation_id.slice(0, 8)}</span>
                        )}
                    </div>
                    {typeof task.metadata?.decomposition_summary === "string" &&
                      task.metadata.decomposition_summary && (
                        <p className="whitespace-pre-wrap break-words text-[10px] leading-relaxed text-zinc-600 dark:text-zinc-300">{task.metadata.decomposition_summary}</p>
                      )}
                  </div>
                )}

                {!isHumanCreated ? (
                  <p className="text-[11px] text-zinc-500 dark:text-zinc-400">{t( "智能体生成的叶子节点（仅可在人工节点下扩 1 层）。", "Agent leaf node (max 1 layer below human tasks)." )}</p>
                ) : (
                  <>
                    <div className="flex flex-wrap gap-1.5">
                      <button
                        type="button"
                        disabled={remainingSlots === 0 || decomposing}
                        onClick={async () => {
                          setDecomposeNote("");
                          try {
                            const res = await store.decomposeTask(task.id, { max_subtasks: remainingSlots, use_mock: false });
                            setDecomposeNote(res.summary);
                          } catch (err) { store.notify( "error", err instanceof Error ? err.message : t("AI 拆解失败", "AI Decompose failed") ); }
                        }}
                        className="inline-flex items-center gap-1 rounded-lg bg-indigo-600 px-2.5 py-1 text-[11px] font-medium text-white transition hover:bg-indigo-500 disabled:opacity-40"
                      >
                        <Sparkles className="h-3 w-3" />
                        {decomposing ? t("拆解中...", "Decomposing...") : t("AI 拆解", "AI Decompose")}
                      </button>
                      <button
                        type="button"
                        disabled={remainingSlots === 0}
                        onClick={() => setShowAddSubtask((v) => !v)}
                        className="inline-flex items-center gap-1 rounded-lg border border-zinc-200 bg-white px-2.5 py-1 text-[11px] font-medium text-zinc-700 transition hover:bg-zinc-50 disabled:opacity-40 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200 dark:hover:bg-zinc-800"
                      >
                        <Plus className="h-3 w-3" />
                        {t("添加子任务", "Add Subtask")}
                      </button>
                    </div>

                    {decomposeNote && ( <p className="rounded-lg bg-emerald-500/10 px-2.5 py-1.5 text-[11px] text-emerald-700 dark:text-emerald-300">{decomposeNote}</p> )}

                    {showAddSubtask && remainingSlots > 0 && (
                      <div className="space-y-2 rounded-xl border border-zinc-200 bg-white p-2.5 dark:border-zinc-800 dark:bg-zinc-900">
                        <div className="space-y-1">
                          <input value={subTitle} onChange={(e) => setSubTitle(e.target.value)} placeholder={t("子任务标题...", "Subtask title...")} className={fieldCls} />
                          {isOverlyLongTaskTitle(subTitle) && (
                            <div className="flex items-center justify-between gap-2 rounded-md bg-indigo-50/80 px-2 py-1 text-[10px] text-indigo-700 dark:bg-indigo-500/10 dark:text-indigo-200">
                              <span>
                                {t("标题偏长，可一键精简", "Title is long — auto-distill")}
                              </span>
                              <button
                                type="button"
                                disabled={generatingSubTitle}
                                onClick={async () => {
                                  setGeneratingSubTitle(true);
                                  try {
                                    const res = await store.generateTaskTitle({ text: subTitle, description: subDesc, language: locale });
                                    setSubTitle(res.title);
                                    setSubDesc(res.description);
                                  } finally { setGeneratingSubTitle(false); }
                                }}
                                className="inline-flex shrink-0 items-center gap-1 rounded bg-indigo-600 px-1.5 py-0.5 text-[10px] font-medium text-white transition hover:bg-indigo-500 disabled:opacity-50"
                              >
                                {generatingSubTitle ? (
                                  <Loader2 className="h-2.5 w-2.5 animate-spin" />
                                ) : (
                                  <Sparkles className="h-2.5 w-2.5" />
                                )}
                                {t("精简标题", "Auto-title")}
                              </button>
                            </div>
                          )}
                        </div>
                        <textarea rows={2} value={subDesc} onChange={(e) => setSubDesc(e.target.value)} placeholder={t("目标说明（可选）...", "Goal / criteria (optional)...")} className={fieldCls} />
                        <input value={subScope} onChange={(e) => setSubScope(e.target.value)} placeholder={t("写入范围（可选）", "Write scope globs (optional)")} className={`${fieldCls} font-mono text-[11px]`} />
                        <div className="flex justify-end gap-1.5">
                          <button type="button" onClick={() => setShowAddSubtask(false)} className="rounded-md px-2 py-1 text-[11px] text-zinc-500 hover:bg-zinc-100 dark:hover:bg-zinc-800">
                            {t("取消", "Cancel")}
                          </button>
                          <button
                            type="button"
                            disabled={subCreating || !subTitle.trim()}
                            onClick={async () => {
                              setSubCreating(true);
                              try {
                                await store.createSubtask(task.id, { title: subTitle.trim(), description: subDesc.trim(), created_by_type: "human", created_by_id: "human_director", priority: priorityLevelToWeight(priorityLevel), priority_level: priorityLevel, metadata: { priority_level: priorityLevel }, approval_policy: "on_complete", write_scope: subScope .split(",") .map((s) => s.trim()) .filter(Boolean) });
                                setSubTitle("");
                                setSubDesc("");
                                setSubScope("");
                                setShowAddSubtask(false);
                              } catch (err) {
                                store.notify(
                                  "error",
                                  err instanceof Error ? err.message : t("添加子任务失败", "Failed to add subtask")
                                );
                              } finally { setSubCreating(false); }
                            }}
                            className="rounded-md bg-indigo-600 px-2.5 py-1 text-[11px] font-medium text-white hover:bg-indigo-500 disabled:opacity-40"
                          >
                            {subCreating ? t("添加中...", "Adding...") : t("添加", "Add")}
                          </button>
                        </div>
                      </div>
                    )}
                  </>
                )}
              </div>

              {/* Dependencies & Active Leases */}
              {(taskLeases.length > 0 || incomingEdges.length > 0 || outgoingEdges.length > 0) && (
                <div className="space-y-2.5 rounded-xl border border-zinc-200/80 p-3 dark:border-zinc-800">
                  {taskLeases.length > 0 && (
                    <div>
                      <div className="mb-1 flex items-center gap-1 text-[11px] font-medium text-amber-600 dark:text-amber-400"><Lock className="h-3 w-3" /> {t("活跃文件租约", "Active File Leases")}</div>
                      {taskLeases.map((l) => (
                        <div key={l.id} className="flex items-center justify-between font-mono text-[11px] text-zinc-600 dark:text-zinc-300"><span className="truncate">{l.glob_pattern}</span> <span className="text-[10px] text-zinc-400">{l.exclusive ? t("独占", "Exclusive") : t("共享", "Shared")}</span></div>
                      ))}
                    </div>
                  )}

                  {(incomingEdges.length > 0 || outgoingEdges.length > 0) && (
                    <div>
                      <div className="mb-1.5 text-[11px] font-medium text-zinc-500 dark:text-zinc-400">{t("依赖关系", "Dependencies")}</div>
                      <div className="space-y-1">
                        {incomingEdges.map((edge) => (
                          <div key={edge.id} className="flex items-center justify-between gap-2 rounded-lg bg-zinc-50 px-2.5 py-1 text-[11px] dark:bg-zinc-950">
                            <span className="flex min-w-0 items-center gap-1.5 truncate">
                              <span className="truncate font-medium text-zinc-700 dark:text-zinc-200">{taskMap.get(edge.from_task_id)?.title ?? edge.from_task_id}</span> <ArrowRight className="h-3 w-3 shrink-0 text-zinc-400" />
                              <span className="shrink-0 font-mono text-[10px] text-zinc-400">{edgeKindLabel(edge.kind)}</span>
                            </span>
                            <button type="button" onClick={() => void handleDeleteEdge(edge.id)} className="text-zinc-400 transition hover:text-rose-500">
                              <Trash2 className="h-3 w-3" />
                            </button>
                          </div>
                        ))}
                        {outgoingEdges.map((edge) => (
                          <div key={edge.id} className="flex items-center justify-between gap-2 rounded-lg bg-zinc-50 px-2.5 py-1 text-[11px] dark:bg-zinc-950">
                            <span className="flex min-w-0 items-center gap-1.5 truncate">
                              <span className="shrink-0 font-mono text-[10px] text-teal-600 dark:text-teal-400">{edgeKindLabel(edge.kind)}</span> <ArrowRight className="h-3 w-3 shrink-0 text-zinc-400" />
                              <span className="truncate font-medium text-zinc-700 dark:text-zinc-200">{taskMap.get(edge.to_task_id)?.title ?? edge.to_task_id}</span>
                            </span>
                            <button type="button" onClick={() => void handleDeleteEdge(edge.id)} className="text-zinc-400 transition hover:text-rose-500">
                              <Trash2 className="h-3 w-3" />
                            </button>
                          </div>
                        ))}
                      </div>
                    </div>
                  )}
                </div>
              )}
            </>
          ) : (
            <>
              {/* Agent & Model Profile */}
              <div className="space-y-3 rounded-xl border border-zinc-200/80 bg-zinc-50/60 p-3 dark:border-zinc-800 dark:bg-zinc-950/50">
                <div className="text-[11px] font-semibold text-zinc-700 dark:text-zinc-200">{t("智能体与模型", "Agent & Model")}</div>

                {(store.connectors?.profiles?.length ?? 0) > 0 && (
                  <div>
                    <label className="mb-1 block text-[11px] text-zinc-500">{t("连接器配置", "Connector Profile")}</label>
                    <select
                      value={connectorProfileId}
                      onChange={(e) => {
                        const pid = e.target.value;
                        setConnectorProfileId(pid);
                        const prof = store.connectors?.profiles?.find((p) => p.id === pid);
                        if (prof) { setPreferredProvider(prof.provider); setRuntimeHint(prof.transport); setModelOverride( prof.model ?? findProviderPreset(presets, prof.provider)?.default_model ?? "" ); setEffortOverride(prof.effort ?? ""); }
                      }}
                      className={fieldCls}
                    >
                      <option value="">{t("手动 / 默认", "Manual / Default")}</option>
                      {store.connectors?.profiles?.map((p) => (
                        <option key={p.id} value={p.id}>{p.name} ({p.provider} {p.model ? ` · ${p.model}` : ""} {p.effort ? ` · ${p.effort}` : ""})</option>
                      ))}
                    </select>
                  </div>
                )}

                <div className="grid grid-cols-2 gap-2.5">
                  <div>
                    <label className="mb-1 block text-[11px] text-zinc-500">{t("提供方", "Provider")}</label>
                    <select
                      value={preferredProvider}
                      onChange={(e) => {
                        const nextProv = e.target.value as AgentProvider | "";
                        setPreferredProvider(nextProv);
                        if (connectorProfileId) {
                          const linked = store.connectors?.profiles?.find(
                            (p) => p.id === connectorProfileId
                          );
                          if (linked && linked.provider !== nextProv) { setConnectorProfileId(""); }
                        }
                        const preset = findProviderPreset(presets, nextProv);
                        setModelOverride(preset?.default_model ?? "");
                      }}
                      className={fieldCls}
                    >
                      <option value="">{t("任意", "Any")}</option> <option value="antigravity">Antigravity</option>
                      <option value="codex">Codex</option> <option value="gemini">Gemini</option>
                      <option value="claude">Claude</option> <option value="mock">Mock</option>
                      <option value="custom">Custom</option>
                    </select>
                  </div>
                  <div>
                    <label className="mb-1 block text-[11px] text-zinc-500">{t("推理强度", "Reasoning Effort")}</label>
                    <select value={effortOverride} onChange={(e) => setEffortOverride(e.target.value as ReasoningEffort | "")} className={fieldCls}>
                      <option value="">{t("默认", "Default")}</option> <option value="minimal">Minimal</option>
                      <option value="low">Low</option> <option value="medium">Medium</option>
                      <option value="high">High</option> <option value="xhigh">XHigh</option>
                      <option value="max">Max</option>
                    </select>
                  </div>
                </div>

                <div className="space-y-1.5">
                  <label className="block text-[11px] text-zinc-500">{t("模型", "Model")}</label>
                  <ModelSelector
                    ariaLabel={t("模型", "Model")}
                    value={modelOverride}
                    onChange={setModelOverride}
                    presets={presets}
                    provider={preferredProvider}
                    placement="bottom"
                    allowEmpty
                    emptyLabel={t("默认（跟随提供方/配置）", "Default (follow provider / profile)")}
                    placeholder={t("选择预设或输入模型 ID...", "Select preset or custom model...")}
                    dropdownClassName="w-full"
                    onRefreshModels={store.refreshAntigravityModels}
                    refreshingModels={store.antigravityModelsRefreshing}
                    autoRefreshOnOpen
                  />
                  <ModelTierCorrespondenceHint
                    provider={preferredProvider}
                    selectedModel={modelOverride}
                    onSelectModel={setModelOverride}
                    preset={antigravityPreset}
                    compact
                  />
                </div>

                {/* In-Task Subagent Parallel Assistance (Default On) */}
                <div className="rounded-lg border border-zinc-200/80 bg-white/80 p-2.5 dark:border-zinc-800 dark:bg-zinc-900/60">
                  <div className="flex items-start justify-between gap-2.5">
                    <label className="flex cursor-pointer items-start gap-2 text-[11px] font-medium text-zinc-700 dark:text-zinc-200">
                      <input
                        type="checkbox"
                        checked={subagentAssist}
                        onChange={(e) => setSubagentAssist(e.target.checked)}
                        className="mt-0.5 h-3.5 w-3.5 rounded border-zinc-300 text-indigo-600 focus:ring-indigo-500 dark:border-zinc-700 dark:bg-zinc-950"
                      />
                      <span>
                        <span className="block">{t("Subagent 并行协助", "Subagent Parallel Assist")}</span>
                        <span className="mt-0.5 block text-[10px] font-normal text-zinc-500 dark:text-zinc-400">
                          {t("默认允许任务内拉起 subagents 并行检索、编辑与验证", "Default on: allow in-task subagents to parallelize research, edits, and tests")}
                        </span>
                      </span>
                    </label>
                    <div className="shrink-0 text-right">
                      <label className="mb-0.5 block text-[10px] text-zinc-500">{t("并发上限", "Max Parallel")}</label>
                      <input
                        type="number"
                        min={MIN_SUBAGENT_MAX_PARALLEL}
                        max={MAX_SUBAGENT_MAX_PARALLEL}
                        disabled={!subagentAssist}
                        value={subagentMaxParallel}
                        onChange={(e) => setSubagentMaxParallel(clampSubagentMaxParallel(e.target.value))}
                        className={`${fieldCls} w-16 py-1 text-center font-mono text-[11px] disabled:opacity-40`}
                      />
                    </div>
                  </div>
                </div>
              </div>

              {/* Isolation & File Scopes */}
              <div className="space-y-3 rounded-xl border border-zinc-200/80 bg-zinc-50/60 p-3 dark:border-zinc-800 dark:bg-zinc-950/50">
                <div className="text-[11px] font-semibold text-zinc-700 dark:text-zinc-200">{t("隔离与文件范围", "Isolation & File Scopes")}</div>

                <div className="grid grid-cols-2 gap-2.5">
                  <div>
                    <label className="mb-1 block text-[11px] text-zinc-500">{t("隔离模式", "Isolation")}</label>
                    <select value={isolationMode} onChange={(e) => setIsolationMode(e.target.value as IsolationMode)} className={fieldCls}>
                      {(["git_worktree", "shared_lock", "read_only"] as IsolationMode[]).map(
                        (m) => (<option key={m} value={m}>{isolationLabel(m)}</option>)
                      )}
                    </select>
                  </div>
                  <div>
                    <label className="mb-1 block text-[11px] text-zinc-500">{t("审批策略", "Approval Gate")}</label>
                    <select value={approvalPolicy} onChange={(e) => setApprovalPolicy(e.target.value as ApprovalPolicy)} className={fieldCls}>
                      {(
                        [
                          "none", "before_execute", "on_context_write", "on_complete", "always",
                        ] as ApprovalPolicy[]
                      ).map((p) => (
                        <option key={p} value={p}>{approvalPolicyLabel(p)}</option>
                      ))}
                    </select>
                  </div>
                </div>

                <div>
                  <label className="mb-1 block text-[11px] text-zinc-500">{t("写入范围", "Write Scope")}</label>
                  {writeScope.length > 0 && (
                    <div className="mb-1.5 flex flex-wrap gap-1">
                      {writeScope.map((g) => (
                        <span key={g} className="inline-flex items-center gap-1 rounded-md bg-amber-500/10 px-2 py-0.5 font-mono text-[11px] text-amber-800 dark:text-amber-300">
                          {g}
                          <button type="button" onClick={() => setWriteScope(writeScope.filter((x) => x !== g))} className="hover:text-rose-500">
                            <X className="h-3 w-3" />
                          </button>
                        </span>
                      ))}
                    </div>
                  )}
                  <div className="flex gap-1.5">
                    <input
                      value={newWriteGlob}
                      onChange={(e) => setNewWriteGlob(e.target.value)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter") { e.preventDefault(); addGlob(newWriteGlob, writeScope, setWriteScope, () => setNewWriteGlob("") ); }
                      }}
                      placeholder="e.g. crates/lokiro-core/**"
                      className={`${fieldCls} font-mono text-[11px]`}
                    />
                    <button type="button" onClick={() => addGlob(newWriteGlob, writeScope, setWriteScope, () => setNewWriteGlob("")) } className="rounded-lg border border-zinc-200 bg-white px-2 text-zinc-600 hover:bg-zinc-100 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-300">
                      <Plus className="h-3.5 w-3.5" />
                    </button>
                  </div>
                </div>

                <div>
                  <label className="mb-1 block text-[11px] text-zinc-500">{t("读取范围", "Read Scope")}</label>
                  {readScope.length > 0 && (
                    <div className="mb-1.5 flex flex-wrap gap-1">
                      {readScope.map((g) => (
                        <span key={g} className="inline-flex items-center gap-1 rounded-md bg-sky-500/10 px-2 py-0.5 font-mono text-[11px] text-sky-700 dark:text-sky-300">{g} <button type="button" onClick={() => setReadScope(readScope.filter((x) => x !== g))} className="hover:text-rose-500"> <X className="h-3 w-3" /> </button></span>
                      ))}
                    </div>
                  )}
                  <div className="flex gap-1.5">
                    <input
                      value={newReadGlob}
                      onChange={(e) => setNewReadGlob(e.target.value)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter") { e.preventDefault(); addGlob(newReadGlob, readScope, setReadScope, () => setNewReadGlob("")); }
                      }}
                      placeholder="e.g. docs/specs/**"
                      className={`${fieldCls} font-mono text-[11px]`}
                    />
                    <button type="button" onClick={() => addGlob(newReadGlob, readScope, setReadScope, () => setNewReadGlob("")) } className="rounded-lg border border-zinc-200 bg-white px-2 text-zinc-600 hover:bg-zinc-100 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-300">
                      <Plus className="h-3.5 w-3.5" />
                    </button>
                  </div>
                </div>
              </div>

              {/* Collapsible Advanced Settings, Discovery & Context Docs */}
              <div className="rounded-xl border border-zinc-200/80 dark:border-zinc-800">
                <button
                  type="button"
                  aria-expanded={showDiscovery}
                  onClick={() => setShowDiscovery((v) => !v)}
                  className="flex w-full items-center justify-between px-3 py-2.5 text-left text-[11px] font-semibold text-zinc-700 dark:text-zinc-300"
                >
                  <span>{t("高级配置与协同边界", "Advanced & Discovery")}</span>
                  <ChevronDown className={`h-3.5 w-3.5 text-zinc-400 transition-transform ${ showDiscovery ? "rotate-180" : "" }`} />
                </button>

                {showDiscovery && (
                  <div className="space-y-3 border-t border-zinc-200/80 p-3 dark:border-zinc-800">
                    <div className="grid grid-cols-2 gap-2.5">
                      <div>
                        <label className="mb-1 block text-[11px] text-zinc-500">{t("角色标签", "Role Tag")}</label>
                        <input value={roleTag} onChange={(e) => setRoleTag(e.target.value)} placeholder="e.g. rust-dev" className={`${fieldCls} font-mono text-[11px]`} />
                      </div>
                      <div>
                        <label className="mb-1 block text-[11px] text-zinc-500">{t("运行时提示", "Runtime Hint")}</label>
                        <input value={runtimeHint} onChange={(e) => setRuntimeHint(e.target.value)} placeholder="e.g. codex_app_server" className={`${fieldCls} font-mono text-[11px]`} />
                      </div>
                    </div>

                    <div className="grid grid-cols-2 gap-2.5">
                      <div>
                        <label className="mb-1 block text-[11px] text-zinc-500">{t("发现范围", "Discovery Mode")}</label>
                        <select value={discMode} onChange={(e) => setDiscMode(e.target.value as DiscoveryMode)} className={fieldCls}>
                          {(
                            [
                              "isolated", "up_down_only", "channel_scoped", "workspace_wide",
                            ] as DiscoveryMode[]
                          ).map((m) => (
                            <option key={m} value={m}>{discoveryModeLabel(m)}</option>
                          ))}
                        </select>
                      </div>
                      <div>
                        <label className="mb-1 block text-[11px] text-zinc-500">{t("消息上限", "Max Messages")}</label>
                        <input type="number" min={0} max={200} value={maxMessages} onChange={(e) => setMaxMessages(Number(e.target.value))} className={fieldCls} />
                      </div>
                    </div>

                    <div>
                      <label className="mb-1 block text-[11px] text-zinc-500">{t("频道 / 分组 ID", "Channel / Group ID")}</label>
                      <input value={groupId} onChange={(e) => setGroupId(e.target.value)} placeholder="e.g. backend-api" className={`${fieldCls} font-mono text-[11px]`} />
                    </div>

                    <div>
                      <label className="mb-1 block text-[11px] text-zinc-500">{t("允许通信的角色", "Allowed Roles")}</label>
                      {allowedRoles.length > 0 && (
                        <div className="mb-1.5 flex flex-wrap gap-1">
                          {allowedRoles.map((r) => (
                            <span key={r} className="inline-flex items-center gap-1 rounded-md bg-indigo-500/10 px-1.5 py-0.5 font-mono text-[10px] text-indigo-700 dark:text-indigo-300">{r} <button type="button" onClick={() => setAllowedRoles(allowedRoles.filter((x) => x !== r)) }> <X className="h-2.5 w-2.5" /> </button></span>
                          ))}
                        </div>
                      )}
                      <div className="flex gap-1.5">
                        <input
                          value={newAllowedRole}
                          onChange={(e) => setNewAllowedRole(e.target.value)}
                          onKeyDown={(e) => {
                            if (e.key === "Enter") { e.preventDefault(); addGlob(newAllowedRole, allowedRoles, setAllowedRoles, () => setNewAllowedRole("") ); }
                          }}
                          placeholder="e.g. security-reviewer"
                          className={`${fieldCls} font-mono text-[11px]`}
                        />
                        <button type="button" onClick={() => addGlob(newAllowedRole, allowedRoles, setAllowedRoles, () => setNewAllowedRole("") ) } className="rounded-lg border border-zinc-200 bg-white px-2 text-zinc-600 dark:border-zinc-800 dark:bg-zinc-900">
                          <Plus className="h-3 w-3" />
                        </button>
                      </div>
                    </div>

                    <label className="flex items-center gap-2 text-[11px] text-zinc-600 dark:text-zinc-300"><input type="checkbox" checked={allowDirectPeer} onChange={(e) => setAllowDirectPeer(e.target.checked)} className="rounded accent-indigo-600" /> {t("允许边界内直接私信协作", "Allow direct peer messaging")}</label>

                    {store.docs.length > 0 && (
                      <div className="space-y-1 pt-1">
                        <div className="text-[11px] text-zinc-500">{t("关联上下文文档", "Scoped Context Docs")}</div>
                        {store.docs.map((doc) => {
                          const checked = contextDocIds.includes(doc.id) || doc.pinned;
                          return (
                            <label key={doc.id} className="flex items-center justify-between rounded-lg border border-zinc-200/70 px-2.5 py-1.5 dark:border-zinc-800">
                              <span className="flex items-center gap-2">
                                <input type="checkbox" disabled={doc.pinned} checked={checked} onChange={(e) => { if (e.target.checked) { setContextDocIds([...contextDocIds, doc.id]); } else { setContextDocIds( contextDocIds.filter((id) => id !== doc.id) ); } }} className="accent-indigo-600" />
                                <span className="text-zinc-800 dark:text-zinc-200">{doc.title}</span>
                              </span>
                              {doc.pinned && ( <span className="text-[10px] text-indigo-500">{t("置顶", "Pinned")}</span> )}
                            </label>
                          );
                        })}
                      </div>
                    )}
                  </div>
                )}
              </div>

              {/* Collapsible On-Demand ContextPacket Preview */}
              <div className="rounded-xl border border-zinc-200/80 dark:border-zinc-800">
                <button
                  type="button"
                  onClick={() => setShowContextPreview((v) => !v)}
                  className="flex w-full items-center justify-between px-3 py-2.5 text-left text-[11px] font-semibold text-zinc-700 dark:text-zinc-300"
                >
                  <span className="inline-flex items-center gap-1.5">
                    <Layers className="h-3.5 w-3.5 text-indigo-500" />
                    {t("上下文包预览", "Context Packet Preview")}
                  </span>
                  <ChevronDown className={`h-3.5 w-3.5 text-zinc-400 transition-transform ${showContextPreview ? "rotate-180" : ""}`} />
                </button>

                {showContextPreview && (
                  <div className="space-y-3 border-t border-zinc-200/80 p-3 text-[11px] dark:border-zinc-800">
                    {/* Budget selector & Refresh */}
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="inline-flex items-center gap-1 rounded-lg bg-zinc-100 p-0.5 dark:bg-zinc-900">
                        {[4096, 8192, 16384].map((b) => (
                          <button
                            key={b}
                            type="button"
                            onClick={() => setPreviewBudget(b)}
                            className={`rounded-md px-2 py-0.5 font-mono text-[10px] font-medium transition ${
                              previewBudget === b
                                ? "bg-white text-zinc-900 shadow-2xs dark:bg-zinc-800 dark:text-zinc-100"
                                : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
                            }`}
                          >
                            {b.toLocaleString()}
                          </button>
                        ))}
                      </div>
                      <button
                        type="button"
                        disabled={contextPreviewLoading}
                        onClick={() => void loadContextPreview(previewBudget)}
                        className="inline-flex items-center gap-1 rounded-md border border-zinc-200 bg-white px-2 py-0.5 text-[10px] font-medium text-zinc-600 transition hover:bg-zinc-50 disabled:opacity-50 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-300"
                      >
                        <RefreshCw className={`h-2.5 w-2.5 ${contextPreviewLoading ? "animate-spin" : ""}`} />
                        {t("刷新", "Refresh")}
                      </button>
                    </div>

                    {contextPreviewLoading && !contextPreview && (
                      <div className="flex items-center justify-center gap-1.5 py-4 text-zinc-400">
                        <Loader2 className="h-3.5 w-3.5 animate-spin" />
                        <span>{t("正在装配上下文包...", "Assembling context packet...")}</span>
                      </div>
                    )}

                    {contextPreviewError && (
                      <div className="rounded-lg border border-rose-200 bg-rose-50 px-2.5 py-1.5 text-[11px] text-rose-700 dark:border-rose-900/60 dark:bg-rose-950/40 dark:text-rose-300">
                        {contextPreviewError}
                      </div>
                    )}

                    {contextPreview && (() => {
                      const pkt = contextPreview.packet;
                      const budget = pkt.token_budget ?? previewBudget ?? contextPreview.default_token_budget;
                      const totalTok = pkt.total_estimated_tokens;
                      const usedPct = Math.round((totalTok / Math.max(1, budget)) * 100);
                      const sec = pkt.section_tokens ?? {
                        task_core: 0,
                        pinned_docs: 0,
                        ancestor_chain: 0,
                        upstream_handoffs: 0,
                        scoped_docs: 0,
                        sibling_tasks: 0,
                        leases_and_channels: 0,
                      };
                      const sectionDefs = [
                        { key: "task_core", label: t("任务核心", "Task Core"), value: sec.task_core, color: "bg-sky-500" },
                        { key: "pinned_docs", label: t("置顶文档", "Pinned Docs"), value: sec.pinned_docs, color: "bg-indigo-500" },
                        { key: "ancestor_chain", label: t("祖先链", "Ancestors"), value: sec.ancestor_chain, color: "bg-violet-500" },
                        { key: "upstream_handoffs", label: t("上游交接", "Handoffs"), value: sec.upstream_handoffs, color: "bg-emerald-500" },
                        { key: "scoped_docs", label: t("作用域文档", "Scoped Docs"), value: sec.scoped_docs, color: "bg-amber-500" },
                        { key: "sibling_tasks", label: t("兄弟任务", "Siblings"), value: sec.sibling_tasks, color: "bg-teal-500" },
                        { key: "leases_and_channels", label: t("租约与频道", "Leases/Ch"), value: sec.leases_and_channels, color: "bg-zinc-400" },
                      ];
                      const barDenom = Math.max(1, totalTok);
                      const truncatedSections = pkt.truncated_sections ?? [];
                      const omittedDocIds = pkt.omitted_doc_ids ?? [];
                      const prefixTotal = Math.max(1, contextPreview.stable_prefix_tokens + contextPreview.volatile_delta_tokens);
                      const staticSharePct = Math.round((contextPreview.stable_prefix_tokens / prefixTotal) * 100);

                      return (
                        <div className="space-y-3">
                          {/* Total Token Budget Bar */}
                          <div>
                            <div className="mb-1 flex items-center justify-between font-mono text-[10px]">
                              <span className="text-zinc-600 dark:text-zinc-300">
                                {totalTok.toLocaleString()} / {budget.toLocaleString()} tok
                              </span>
                              <span className={usedPct >= 85 ? "font-semibold text-rose-600 dark:text-rose-400" : usedPct >= 50 ? "text-amber-600 dark:text-amber-400" : "text-emerald-600 dark:text-emerald-400"}>
                                {usedPct}%
                              </span>
                            </div>
                            {/* 7-section stacked proportional bar */}
                            <div className="flex h-2 w-full overflow-hidden rounded-full bg-zinc-200 dark:bg-zinc-800">
                              {sectionDefs.filter((s) => s.value > 0).map((s) => (
                                <div
                                  key={s.key}
                                  title={`${s.label}: ${s.value.toLocaleString()} tok`}
                                  className={`h-full ${s.color}`}
                                  style={{ width: `${Math.max(2, (s.value / barDenom) * 100)}%` }}
                                />
                              ))}
                            </div>
                            <div className="mt-2 grid grid-cols-2 gap-x-2 gap-y-1">
                              {sectionDefs.map((s) => (
                                <div key={s.key} className="flex items-center justify-between gap-1 text-[10px]">
                                  <span className="inline-flex min-w-0 items-center gap-1 text-zinc-600 dark:text-zinc-400">
                                    <span className={`h-2 w-2 shrink-0 rounded-full ${s.color}`} />
                                    <span className="truncate">{s.label}</span>
                                  </span>
                                  <span className="font-mono text-zinc-700 dark:text-zinc-300">{s.value.toLocaleString()}</span>
                                </div>
                              ))}
                            </div>
                          </div>

                          {/* Static Prefix vs Volatile Delta + Cache Key */}
                          <div className="space-y-1.5 rounded-lg bg-zinc-50 p-2.5 dark:bg-zinc-950/70">
                            <div className="flex items-center justify-between text-[10px]">
                              <span className="font-medium text-zinc-600 dark:text-zinc-300">
                                {t("静态前缀 vs 动态增量", "Static Prefix vs Volatile Delta")}
                              </span>
                              <span className="font-mono text-indigo-600 dark:text-indigo-400">
                                {t(`可缓存 ${staticSharePct}%`, `${staticSharePct}% cacheable`)}
                              </span>
                            </div>
                            <div className="flex items-center justify-between font-mono text-[10px] text-zinc-500 dark:text-zinc-400">
                              <span>{t("静态", "Prefix")}: {contextPreview.stable_prefix_tokens.toLocaleString()} tok</span>
                              <span>{t("增量", "Delta")}: {contextPreview.volatile_delta_tokens.toLocaleString()} tok</span>
                            </div>
                            {pkt.prompt_cache_key && (
                              <div className="flex items-center justify-between gap-2 pt-0.5 text-[10px]">
                                <span className="text-zinc-500">cache_key</span>
                                <code className="truncate rounded bg-zinc-200/70 px-1.5 py-0.5 font-mono text-[9px] text-zinc-700 dark:bg-zinc-800 dark:text-zinc-200">
                                  {pkt.prompt_cache_key}
                                </code>
                              </div>
                            )}
                          </div>

                          {/* Truncation / Omission warnings (optional fields, safe across branches) */}
                          {(truncatedSections.length > 0 || omittedDocIds.length > 0) && (
                            <div className="rounded-lg border border-amber-200 bg-amber-50/80 p-2 text-[10px] text-amber-800 dark:border-amber-900/60 dark:bg-amber-950/30 dark:text-amber-300">
                              <div className="flex items-center gap-1 font-medium">
                                <AlertTriangle className="h-3 w-3 shrink-0" />
                                <span>{t("预算裁剪提示", "Budget Truncation Notice")}</span>
                              </div>
                              {truncatedSections.length > 0 && (
                                <div className="mt-0.5 font-mono">
                                  {t("已裁剪分段", "Truncated")}: {truncatedSections.join(", ")}
                                </div>
                              )}
                              {omittedDocIds.length > 0 && (
                                <div className="mt-0.5 font-mono">
                                  {t("已省略文档", "Omitted docs")}: {omittedDocIds.length}
                                </div>
                              )}
                            </div>
                          )}

                          {/* Matched Pinned & Scoped Docs */}
                          <div className="space-y-1.5">
                            <div className="text-[10px] font-medium text-zinc-500">
                              {t(
                                `命中文档（置顶 ${pkt.pinned_docs.length} · 作用域 ${pkt.scoped_docs.length}）`,
                                `Matched Docs (Pinned ${pkt.pinned_docs.length} · Scoped ${pkt.scoped_docs.length})`
                              )}
                            </div>
                            {pkt.pinned_docs.length === 0 && pkt.scoped_docs.length === 0 ? (
                              <div className="text-[10px] text-zinc-400">{t("当前任务未命中任何上下文文档。", "No context docs matched for this task.")}</div>
                            ) : (
                              <div className="space-y-1">
                                {pkt.pinned_docs.map((d) => (
                                  <div key={`pin-${d.id}`} className="flex items-center justify-between gap-2 rounded-md border border-zinc-200/70 bg-white px-2 py-1 dark:border-zinc-800 dark:bg-zinc-900">
                                    <span className="min-w-0 truncate text-[10px] text-zinc-800 dark:text-zinc-200">
                                      {d.title} <span className="font-mono text-zinc-400">({d.slug} v{d.version})</span>
                                    </span>
                                    <span className="shrink-0 rounded bg-indigo-500/10 px-1.5 py-0.5 text-[9px] font-medium text-indigo-600 dark:text-indigo-300">
                                      {t("置顶", "Pinned")}
                                    </span>
                                  </div>
                                ))}
                                {pkt.scoped_docs.map((d) => (
                                  <div key={`scoped-${d.id}`} className="flex items-center justify-between gap-2 rounded-md border border-zinc-200/70 bg-white px-2 py-1 dark:border-zinc-800 dark:bg-zinc-900">
                                    <span className="min-w-0 truncate text-[10px] text-zinc-800 dark:text-zinc-200">
                                      {d.title} <span className="font-mono text-zinc-400">({d.slug} v{d.version})</span>
                                    </span>
                                    <span className="shrink-0 rounded bg-amber-500/10 px-1.5 py-0.5 text-[9px] font-medium text-amber-700 dark:text-amber-300">
                                      {t("作用域", "Scoped")}
                                    </span>
                                  </div>
                                ))}
                              </div>
                            )}
                          </div>
                        </div>
                      );
                    })()}
                  </div>
                )}
              </div>
            </>
          )}
        </div>

        {/* Sticky Minimal Footer */}
        <div className="border-t border-zinc-200/80 px-4 py-3 dark:border-zinc-800/80">
          {confirmDelete && cascadeDescendantCount > 0 && (
            <div className="mb-2.5 rounded-lg border border-rose-200 bg-rose-50 px-2.5 py-1.5 text-[11px] font-medium text-rose-700 dark:border-rose-900/60 dark:bg-rose-950/40 dark:text-rose-300">{t( `将同步删除 ${cascadeDescendantCount} 个子节点`, `Will also delete ${cascadeDescendantCount} child node(s)` )}</div>
          )}
          <div className="flex items-center justify-between gap-2">
            {confirmDelete ? (
              <div className="flex items-center gap-1.5">
                <button type="button" disabled={deleting} onClick={() => void handleDelete()} className="inline-flex items-center gap-1 rounded-lg bg-rose-600 px-2.5 py-1.5 text-xs font-medium text-white transition hover:bg-rose-500 disabled:opacity-50">
                  {deleting ? t("删除中...", "Deleting...") : cascadeDescendantCount > 0 ? t(
                        `全部删除 (${cascadeDescendantCount + 1})`,
                        `Delete All (${cascadeDescendantCount + 1})`
                      ) : t("确认删除", "Confirm")}
                </button>
                <button type="button" disabled={deleting} onClick={() => setConfirmDelete(false)} className="rounded-lg px-2 py-1.5 text-xs font-medium text-zinc-500 hover:bg-zinc-100 dark:text-zinc-400 dark:hover:bg-zinc-800">
                  {t("取消", "Cancel")}
                </button>
              </div>
            ) : (
              <button type="button" onClick={() => setConfirmDelete(true)} className="inline-flex items-center gap-1 rounded-lg px-2 py-1.5 text-xs font-medium text-zinc-500 transition hover:bg-rose-500/10 hover:text-rose-600 dark:text-zinc-400 dark:hover:text-rose-400">
                <Trash2 className="h-3.5 w-3.5" />
                {t("删除", "Delete")}
              </button>
            )}
            <div className="flex items-center gap-1.5">
              {isDirty && (
                <button
                  type="button"
                  disabled={saving}
                  onClick={() => {
                    resetDraftToTask(task);
                    setPendingNav(null);
                  }}
                  title={t("放弃未保存的修改", "Discard unsaved edits")}
                  className="inline-flex items-center gap-1 rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 text-xs font-medium text-zinc-600 transition hover:bg-zinc-100 hover:text-zinc-900 disabled:opacity-50 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-300 dark:hover:bg-zinc-800"
                >
                  <RotateCcw className="h-3.5 w-3.5" />
                  {t("放弃修改", "Discard")}
                </button>
              )}
              <button
                type="submit"
                disabled={saving || !isDirty}
                title={isDirty ? t("保存修改 (Ctrl/⌘+S)", "Save changes (Ctrl/⌘+S)") : t("当前无未保存修改", "No unsaved changes")}
                className={`inline-flex items-center gap-1.5 rounded-lg px-3.5 py-1.5 text-xs font-medium transition disabled:cursor-not-allowed ${
                  isDirty
                    ? "bg-indigo-600 text-white shadow-xs hover:bg-indigo-500 disabled:opacity-50"
                    : "bg-zinc-100 text-zinc-400 dark:bg-zinc-800/80 dark:text-zinc-500"
                }`}
              >
                <Save className="h-3.5 w-3.5" />
                {saving ? t("保存中...", "Saving...") : t("保存修改", "Save Changes")}
              </button>
            </div>
          </div>
        </div>
      </form>
      </aside>
    </>
  );
}
