import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { AlertTriangle, ArrowRight, ChevronDown, Clock, Copy, FileDiff, HelpCircle, Layers, Link2, Loader2, Lock, MessageSquare, Play, Plus, RefreshCw, RotateCcw, Save, Sparkles, Trash2, X } from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import { MAX_CHILDREN_PER_PARENT, type AgentProvider, type ApprovalPolicy, type DiscoveryMode, type IsolationMode, type ReasoningEffort, type TaskContextPacketPreview, type TaskNode, type TaskStatus } from "../../types";
import { buildTaskMap, parseCsvList, shortId } from "../../utils/format";
import { findProviderPreset, mergeProviderPresets } from "../../utils/modelPresets";
import {
  mergeDialogueAdjustments,
  mergeIncrementalDialogueNotes,
  parseTaskDialogueAdjustments,
  parseTaskIncrementalDialogueNotes,
} from "../../utils/runMode";
import { countCascadeDescendants } from "../../utils/taskHierarchy";
import { MAX_SUBAGENT_MAX_PARALLEL, MIN_SUBAGENT_MAX_PARALLEL, clampSubagentMaxParallel, isTaskFormDirty, taskNodeToFormDraft, type TaskFormDraft } from "../../utils/taskInteraction";
import { priorityLevelToWeight } from "../../utils/taskPriority";
import { extractTaskSchedule } from "../../utils/taskSchedule";
import { resolveReadableTaskTitle } from "../../utils/taskTitle";
import { DiffViewer } from "../shared/DiffViewer";
import { ModelSelector, ModelTierCorrespondenceHint } from "../shared/ModelSelector";
import { PriorityBadge, PrioritySelector } from "../shared/PriorityBadge";
import { AuthorBadge, TaskPhasePill, TaskStatusPill } from "../shared/StatusBadges";
import { TaskConversationBadge, type LiveActivityView } from "../shared/TaskConversationBadge";
import { ScheduleBadge, TaskScheduleEditor } from "../shared/TaskScheduleEditor";
import { Field } from "../shared/ui";
import { AutoTitleBanner, resolveParentPhase } from "./TaskTreeView";

interface TaskInspectorDrawerProps { store: LokiroStore; task: TaskNode; onClose: () => void; }

const STATUSES: TaskStatus[] = ["backlog", "ready", "claimed", "running", "in_review", "done", "blocked", "failed", "cancelled"];
const ISOLATIONS: IsolationMode[] = ["git_worktree", "shared_lock", "read_only"];
const APPROVALS: ApprovalPolicy[] = ["none", "before_execute", "on_context_write", "on_complete", "always"];
const DISCOVERIES: DiscoveryMode[] = ["isolated", "up_down_only", "channel_scoped", "workspace_wide"];
const PROVIDERS: Array<[AgentProvider, string]> = [["antigravity", "Antigravity"], ["codex", "Codex"], ["gemini", "Gemini"], ["claude", "Claude"], ["mock", "Mock"], ["custom", "Custom"]];
const EFFORTS: Array<[ReasoningEffort, string]> = [["minimal", "Minimal"], ["low", "Low"], ["medium", "Medium"], ["high", "High"], ["xhigh", "XHigh"], ["max", "Max"]];
const segCls = (active: boolean) => `rounded-md font-medium transition ${active ? "bg-white text-zinc-900 shadow-2xs dark:bg-zinc-800 dark:text-zinc-100" : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"}`;
const ERR_BANNER = "rounded-lg border border-rose-200 bg-rose-50 px-2.5 py-1.5 text-[11px] text-rose-700 dark:border-rose-500/30 dark:bg-rose-500/10 dark:text-rose-300";

function TagListField({ label, items, onChange, placeholder, chipCls }: { label: string; items: string[]; onChange: (next: string[]) => void; placeholder: string; chipCls: string }) {
  const [val, setVal] = useState("");
  const add = () => { const trimmed = val.trim(); if (!trimmed || items.includes(trimmed)) return; onChange([...items, trimmed]); setVal(""); };
  return (
    <Field label={label}>
      {items.length > 0 && (
        <div className="mb-1.5 flex flex-wrap gap-1">
          {items.map((item) => (
            <span key={item} className={`inline-flex items-center gap-1 rounded-md px-2 py-0.5 lk-mono-xs ${chipCls}`}>
              {item}<button type="button" onClick={() => onChange(items.filter((x) => x !== item))} className="hover:text-rose-500"><X className="h-3 w-3" /></button>
            </span>
          ))}
        </div>
      )}
      <div className="flex gap-1.5">
        <input value={val} onChange={(e) => setVal(e.target.value)} onKeyDown={(e) => { if (e.key === "Enter") { e.preventDefault(); add(); } }} placeholder={placeholder} className="lk-input lk-mono-xs" />
        <button type="button" onClick={add} className="lk-btn-secondary shrink-0 px-2"><Plus className="h-3.5 w-3.5" /></button>
      </div>
    </Field>
  );
}

function AccordionCard({ title, icon, open, onToggle, children }: { title: string; icon?: ReactNode; open: boolean; onToggle: () => void; children: ReactNode }) {
  return (
    <div className="lk-panel">
      <button type="button" aria-expanded={open} onClick={onToggle} className="lk-row-between w-full px-3 py-2.5 text-left text-[11px] font-semibold lk-tx">
        <span className="inline-flex items-center gap-1.5">{icon}{title}</span>
        <ChevronDown className={`h-3.5 w-3.5 text-zinc-400 transition-transform ${open ? "rotate-180" : ""}`} />
      </button>
      {open && <div className="space-y-3 border-t border-zinc-200 p-3 dark:border-zinc-800">{children}</div>}
    </div>
  );
}

function ContextPacketPreviewBody({ preview, previewBudget, t }: { preview: TaskContextPacketPreview; previewBudget: number; t: (zh: string, en: string) => string }) {
  const pkt = preview.packet;
  const budget = pkt.token_budget ?? previewBudget ?? preview.default_token_budget;
  const totalTok = pkt.total_estimated_tokens;
  const usedPct = Math.round((totalTok / Math.max(1, budget)) * 100);
  const sec = pkt.section_tokens ?? { task_core: 0, pinned_docs: 0, ancestor_chain: 0, upstream_handoffs: 0, scoped_docs: 0, sibling_tasks: 0, leases_and_channels: 0 };
  const sections = [
    ["task_core", t("任务核心", "Task Core"), sec.task_core, "bg-sky-500"],
    ["pinned_docs", t("置顶文档", "Pinned Docs"), sec.pinned_docs, "bg-indigo-500"],
    ["ancestor_chain", t("祖先链", "Ancestors"), sec.ancestor_chain, "bg-violet-500"],
    ["upstream_handoffs", t("上游交接", "Handoffs"), sec.upstream_handoffs, "bg-emerald-500"],
    ["scoped_docs", t("作用域文档", "Scoped Docs"), sec.scoped_docs, "bg-amber-500"],
    ["sibling_tasks", t("兄弟任务", "Siblings"), sec.sibling_tasks, "bg-teal-500"],
    ["leases_and_channels", t("租约与频道", "Leases/Ch"), sec.leases_and_channels, "bg-zinc-400"],
  ] as const;
  const denom = Math.max(1, totalTok), truncated = pkt.truncated_sections ?? [], omitted = pkt.omitted_doc_ids ?? [];
  const staticPct = Math.round((preview.stable_prefix_tokens / Math.max(1, preview.stable_prefix_tokens + preview.volatile_delta_tokens)) * 100);
  const matchedDocs = [
    ...pkt.pinned_docs.map((doc) => ({ key: `pin-${doc.id}`, doc, badge: t("置顶", "Pinned"), cls: "bg-indigo-500/10 text-indigo-600 dark:text-indigo-300" })),
    ...pkt.scoped_docs.map((doc) => ({ key: `scoped-${doc.id}`, doc, badge: t("作用域", "Scoped"), cls: "bg-amber-500/10 text-amber-700 dark:text-amber-300" })),
  ];
  return (
    <div className="space-y-3 text-[11px]">
      <div>
        <div className="lk-row-between mb-1 lk-mono-2xs">
          <span className="lk-tx">{totalTok.toLocaleString()} / {budget.toLocaleString()} tok</span>
          <span className={usedPct >= 85 ? "font-semibold text-rose-600 dark:text-rose-400" : usedPct >= 50 ? "text-amber-600 dark:text-amber-400" : "text-emerald-600 dark:text-emerald-400"}>{usedPct}%</span>
        </div>
        <div className="flex h-2 w-full overflow-hidden rounded-full bg-zinc-200 dark:bg-zinc-800">
          {sections.filter(([, , v]) => v > 0).map(([k, lbl, v, color]) => <div key={k} title={`${lbl}: ${v.toLocaleString()} tok`} className={`h-full ${color}`} style={{ width: `${Math.max(2, (v / denom) * 100)}%` }} />)}
        </div>
        <div className="mt-2 grid grid-cols-2 gap-x-2 gap-y-1">
          {sections.map(([k, lbl, v, color]) => (
            <div key={k} className="flex items-center justify-between gap-1 text-[10px]">
              <span className="inline-flex min-w-0 items-center gap-1 text-zinc-600 dark:text-zinc-400"><span className={`h-2 w-2 shrink-0 rounded-full ${color}`} /><span className="truncate">{lbl}</span></span>
              <span className="font-mono lk-tx">{v.toLocaleString()}</span>
            </div>
          ))}
        </div>
      </div>
      <div className="space-y-1.5 rounded-lg bg-zinc-50 p-2.5 text-[10px] dark:bg-zinc-950">
        <div className="lk-row-between"><span className="font-medium lk-tx">{t("静态前缀 vs 动态增量", "Static Prefix vs Volatile Delta")}</span><span className="font-mono text-indigo-600 dark:text-indigo-400">{t(`可缓存 ${staticPct}%`, `${staticPct}% cacheable`)}</span></div>
        <div className="lk-row-between font-mono lk-tx-sub"><span>{t("静态", "Prefix")}: {preview.stable_prefix_tokens.toLocaleString()} tok</span><span>{t("增量", "Delta")}: {preview.volatile_delta_tokens.toLocaleString()} tok</span></div>
        {pkt.prompt_cache_key && <div className="lk-row-between pt-0.5"><span className="text-zinc-500">cache_key</span><code className="truncate rounded bg-zinc-200 px-1.5 py-0.5 font-mono text-[9px] text-zinc-700 dark:bg-zinc-800 dark:text-zinc-200">{pkt.prompt_cache_key}</code></div>}
      </div>
      {(truncated.length > 0 || omitted.length > 0) && (
        <div className="rounded-lg border border-amber-200 bg-amber-50 p-2 text-[10px] text-amber-800 dark:border-amber-500/30 dark:bg-amber-500/10 dark:text-amber-300">
          <div className="flex items-center gap-1 font-medium"><AlertTriangle className="lk-ico-xs" /><span>{t("预算裁剪提示", "Budget Truncation Notice")}</span></div>
          {truncated.length > 0 && <div className="mt-0.5 font-mono">{t("已裁剪分段", "Truncated")}: {truncated.join(", ")}</div>}
          {omitted.length > 0 && <div className="mt-0.5 font-mono">{t("已省略文档", "Omitted docs")}: {omitted.length}</div>}
        </div>
      )}
      <div className="space-y-1.5">
        <div className="text-[10px] font-medium text-zinc-500">{t(`命中文档（置顶 ${pkt.pinned_docs.length} · 作用域 ${pkt.scoped_docs.length}）`, `Matched Docs (Pinned ${pkt.pinned_docs.length} · Scoped ${pkt.scoped_docs.length})`)}</div>
        {matchedDocs.length === 0 ? <div className="text-[10px] text-zinc-400">{t("当前任务未命中任何上下文文档。", "No context docs matched for this task.")}</div> : (
          <div className="space-y-1">
            {matchedDocs.map(({ key, doc, badge, cls }) => (
              <div key={key} className="lk-panel lk-row-between rounded-md px-2 py-1">
                <span className="min-w-0 truncate text-[10px] text-zinc-800 dark:text-zinc-200">{doc.title} <span className="font-mono text-zinc-400">({doc.slug} v{doc.version})</span></span>
                <span className={`shrink-0 rounded px-1.5 py-0.5 text-[9px] font-medium ${cls}`}>{badge}</span>
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}

export function TaskInspectorDrawer({ store, task, onClose }: TaskInspectorDrawerProps) {
  const { t, edgeKindLabel, taskStatusLabel, isolationLabel, approvalPolicyLabel, discoveryModeLabel } = useI18n();
  const [drawerTab, setDrawerTab] = useState<"overview" | "settings">("overview");
  const [draft, setDraft] = useState<TaskFormDraft>(() => taskNodeToFormDraft(task));
  const [showAcceptanceCriteria, setShowAcceptanceCriteria] = useState(() => Boolean(String(task.metadata?.acceptance_criteria ?? "").trim()));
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
  const [subForm, setSubForm] = useState<{ title: string; desc: string; scope: string; creating: boolean } | null>(null);
  const [decomposeNote, setDecomposeNote] = useState("");
  const [pendingNav, setPendingNav] = useState<{ kind: "close" } | { kind: "select_task"; taskId: string; label?: string } | null>(null);

  const patchDraft = useCallback((patch: Partial<TaskFormDraft>) => setDraft((prev) => ({ ...prev, ...patch })), []);
  const activity = store.taskActivityById[task.id] as LiveActivityView | undefined;
  const decomposing = Boolean(store.decomposingTaskIds[task.id]) || Boolean(activity?.phase === "decomposing" && activity.active);

  const resetDraftToTask = useCallback((source: TaskNode) => {
    const base = taskNodeToFormDraft(source);
    setDraft(base);
    if (base.acceptanceCriteria.trim()) setShowAcceptanceCriteria(true);
  }, []);

  const loadContextPreview = useCallback(async (budgetOverride?: number) => {
    setContextPreviewLoading(true);
    setContextPreviewError(null);
    try { setContextPreview(await store.loadTaskContextPacket(task.id, { run_id: store.activeRunId ?? undefined, token_budget: budgetOverride ?? previewBudget })); }
    catch (err) { setContextPreviewError(err instanceof Error ? err.message : t("加载上下文包预览失败", "Failed to load context packet preview")); }
    finally { setContextPreviewLoading(false); }
  }, [previewBudget, store.activeRunId, store.loadTaskContextPacket, t, task.id]);

  useEffect(() => {
    setDecomposeNote(""); setSubForm(null); setConfirmDelete(false); setContextPreview(null); setContextPreviewError(null); setPendingNav(null);
    setShowAcceptanceCriteria(Boolean(String(task.metadata?.acceptance_criteria ?? "").trim()));
    setShowScheduleSection(Boolean(extractTaskSchedule(task, store.schedulesByTaskId)));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [task.id]);

  useEffect(() => { if (showContextPreview) void loadContextPreview(previewBudget); }, [loadContextPreview, previewBudget, showContextPreview, task.id, task.version]);
  useEffect(() => { resetDraftToTask(task); /* eslint-disable-next-line react-hooks/exhaustive-deps */ }, [task.id, task.version, task.updated_at, resetDraftToTask]);

  const isDirty = useMemo(() => isTaskFormDirty(task, { ...draft, schedule: extractTaskSchedule(task) }), [task, draft]);
  useEffect(() => { if (!isDirty && pendingNav) setPendingNav(null); }, [isDirty, pendingNav]);

  const taskMap = useMemo(() => buildTaskMap(store.tasks), [store.tasks]);
  const incomingEdges = store.edges.filter((e) => e.to_task_id === task.id);
  const outgoingEdges = store.edges.filter((e) => e.from_task_id === task.id);
  const taskLeases = store.leases.filter((l) => l.task_id === task.id);
  const presets = useMemo(() => mergeProviderPresets(store.connectors?.provider_presets), [store.connectors?.provider_presets]);
  const antigravityPreset = useMemo(() => findProviderPreset(presets, "antigravity"), [presets]);

  useEffect(() => {
    if (drawerTab !== "settings" || store.backendMode !== "live") return;
    void store.refreshAntigravityModels({ silent: true });
  }, [drawerTab, store.backendMode, store.refreshAntigravityModels]);

  const childTaskIds = Array.from(new Set([
    ...store.tasks.filter((item) => item.parent_task_id === task.id && item.status !== "cancelled").map((item) => item.id),
    ...outgoingEdges.map((e) => e.to_task_id).filter((tid) => { const ct = taskMap.get(tid); return ct && ct.status !== "cancelled"; }),
  ]));
  const childTasks = childTaskIds.map((cid) => taskMap.get(cid)).filter((ct): ct is TaskNode => Boolean(ct));
  const childrenCount = childTaskIds.length;
  const doneChildrenCount = childTasks.filter((ct) => ct.status === "done").length;
  const inReviewChildrenCount = childTasks.filter((ct) => ct.status === "in_review").length;
  const childConflicts = store.worktreeConflicts.filter((c) => c.status !== "resolved" && childTaskIds.includes(c.incoming_task_id));
  const { stage: parentPhaseKind, mergeProgress: drawerMergeProgress } = resolveParentPhase({ isDecomposing: decomposing, activity, childCount: childrenCount, doneChildCount: doneChildrenCount, effectiveStatus: task.status, conflicts: childConflicts });
  const remainingSlots = Math.max(0, MAX_CHILDREN_PER_PARENT - childrenCount);
  const cascadeDescendantCount = useMemo(() => countCascadeDescendants(task.id, store.tasks, store.edges), [task.id, store.tasks, store.edges]);
  const isHumanCreated = (task.created_by_type ?? "human") === "human";
  const parentTask = task.parent_task_id ? taskMap.get(task.parent_task_id) : undefined;
  const isResume = task.status === "failed" || task.status === "running" || task.status === "claimed";

  const singleWindowConvId = useMemo(() => {
    if (activity?.singleWindowConversationId) return activity.singleWindowConversationId;
    if (typeof task.metadata?.single_window_conversation_id === "string" && task.metadata.single_window_conversation_id.trim()) {
      return task.metadata.single_window_conversation_id.trim();
    }
    return null;
  }, [activity?.singleWindowConversationId, task.metadata?.single_window_conversation_id]);

  const dialogueClarificationRounds = useMemo(() => {
    const metaRounds = typeof task.metadata?.dialogue_clarification_rounds === "number" ? task.metadata.dialogue_clarification_rounds : 0;
    return Math.max(metaRounds, activity?.dialogueClarificationRounds ?? 0);
  }, [activity?.dialogueClarificationRounds, task.metadata?.dialogue_clarification_rounds]);

  const incrementalDialogueNotes = useMemo(
    () => mergeIncrementalDialogueNotes(parseTaskIncrementalDialogueNotes(task.metadata), activity?.dialogueIncrementalNotes),
    [activity?.dialogueIncrementalNotes, task.metadata]
  );

  const dialogueAdjustments = useMemo(
    () => mergeDialogueAdjustments(parseTaskDialogueAdjustments(task.metadata), activity?.dialogueAdjustments),
    [activity?.dialogueAdjustments, task.metadata]
  );

  const originalDescriptionText = useMemo(() => {
    if (typeof task.metadata?.original_description === "string" && task.metadata.original_description.trim()) {
      return task.metadata.original_description.trim();
    }
    const first = dialogueAdjustments[0];
    return (first?.original_description ?? first?.previous_description ?? "").trim() || null;
  }, [dialogueAdjustments, task.metadata?.original_description]);

  const hasAutoDescriptionAdjustment = Boolean(dialogueAdjustments.length > 0 || (originalDescriptionText && originalDescriptionText !== task.description.trim()));
  const pendingClarificationQuestions = activity?.pendingClarificationQuestions ?? [];
  const hasSingleWindowDialogueSection = Boolean(
    singleWindowConvId || dialogueClarificationRounds > 0 || incrementalDialogueNotes.length > 0 || hasAutoDescriptionAdjustment || pendingClarificationQuestions.length > 0
  );

  const saveChanges = useCallback(async (): Promise<boolean> => {
    if (saving) return false;
    setSaving(true);
    try {
      const allowedChannels = Array.from(new Set([...task.discovery_policy.allowed_channels.filter((c) => !c.startsWith("group:")), ...(draft.groupId.trim() ? [`group:${draft.groupId.trim()}`] : [])]));
      const nextTitle = draft.title.trim() || task.title;
      const nextPriorityWeight = priorityLevelToWeight(draft.priorityLevel);
      await store.updateTask(task.id, {
        title: nextTitle, description: draft.description, status: draft.status, kanban_column: draft.status,
        priority: nextPriorityWeight, priority_level: draft.priorityLevel, isolation_mode: draft.isolationMode, approval_policy: draft.approvalPolicy,
        preferred_provider: draft.preferredProvider || null, write_scope: draft.writeScope, read_scope: draft.readScope, context_doc_ids: draft.contextDocIds,
        discovery_policy: { ...task.discovery_policy, mode: draft.discMode, allowed_channels: allowedChannels, max_messages_per_run: Number(draft.maxMessages) || 20, allow_direct_peer_messaging: draft.allowDirectPeer },
        metadata: {
          ...task.metadata, priority_level: draft.priorityLevel, acceptance_criteria: draft.acceptanceCriteria, role_tag: draft.roleTag.trim() || undefined,
          runtime_hint: draft.runtimeHint.trim() || undefined, connector_profile_id: draft.connectorProfileId || undefined,
          model: draft.modelOverride.trim() || undefined, effort: draft.effortOverride || undefined, group_id: draft.groupId.trim() || undefined,
          allowed_roles: draft.allowedRoles, subagent_assist: draft.subagentAssist, subagent_max_parallel: clampSubagentMaxParallel(draft.subagentMaxParallel),
          ...(nextTitle !== task.title ? { title_manually_edited: true } : {}),
        },
        expected_version: task.version,
      });
      store.notify("success", t(`已保存「${nextTitle}」`, `Saved "${nextTitle}"`));
      return true;
    } catch { return false; }
    finally { setSaving(false); }
  }, [draft, saving, store, t, task]);

  const executePendingNav = useCallback((action: { kind: "close" } | { kind: "select_task"; taskId: string; label?: string }) => {
    setPendingNav(null);
    if (action.kind === "close") onClose();
    else store.setSelectedTaskId(action.taskId);
  }, [onClose, store]);

  const requestClose = useCallback(() => { isDirty ? setPendingNav({ kind: "close" }) : onClose(); }, [isDirty, onClose]);
  const requestSelectTask = useCallback((targetId: string, label?: string) => {
    if (targetId !== task.id) isDirty ? setPendingNav({ kind: "select_task", taskId: targetId, label }) : store.setSelectedTaskId(targetId);
  }, [isDirty, store, task.id]);

  const stateRef = useRef({ saveChanges, isDirty, saving, pendingNav });
  stateRef.current = { saveChanges, isDirty, saving, pendingNav };

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented || document.querySelector('[role="dialog"]')) return;
      const s = stateRef.current;
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "s") { e.preventDefault(); if (s.isDirty && !s.saving) void s.saveChanges(); return; }
      if (e.key === "Escape" && !document.querySelector('[data-model-selector-open="true"]')) {
        if (s.pendingNav) { e.preventDefault(); e.stopPropagation(); setPendingNav(null); }
        else if (s.isDirty) { e.preventDefault(); e.stopPropagation(); setPendingNav({ kind: "close" }); }
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, []);

  const handleDelete = async () => {
    setDeleting(true);
    try { await store.deleteTask(task.id); }
    catch (err) { store.notify("error", err instanceof Error ? err.message : t("删除任务失败", "Failed to delete task")); }
    finally { setDeleting(false); setConfirmDelete(false); }
  };
  const handleDeleteEdge = async (edgeId: string) => {
    try { await store.deleteEdge(edgeId); }
    catch (err) { store.notify("error", err instanceof Error ? err.message : t("断开连线失败", "Failed to remove edge")); }
  };

  return (
    <>
      <div aria-hidden="true" onClick={requestClose} className="fixed inset-0 z-30 bg-zinc-950/50 backdrop-blur-[1px] md:hidden" />
      <aside className="fixed inset-y-0 right-0 z-40 flex h-full w-full max-w-[420px] flex-col border-l border-zinc-200 bg-white shadow-2xl md:static md:z-auto md:w-[400px] md:shrink-0 md:shadow-none dark:border-zinc-800 dark:bg-zinc-900">
        <div className="lk-row-between border-b border-zinc-200 px-4 py-3 dark:border-zinc-800">
          <div className="flex min-w-0 flex-wrap items-center gap-1.5">
            <PriorityBadge level={draft.priorityLevel} compact />
            <TaskStatusPill status={task.status} />
            {activeSchedule && <ScheduleBadge schedule={activeSchedule} compact />}
            <AuthorBadge authorType={task.created_by_type} />
            <span title={`${task.id} · v${task.version}`} className="truncate lk-mono-2xs text-zinc-400">v{task.version}</span>
            {isDirty && <span className="lk-badge shrink-0 bg-amber-500/10 text-amber-700 dark:bg-amber-500/10 dark:text-amber-300"><span className="h-1.5 w-1.5 rounded-full bg-amber-500" />{t("未保存", "Unsaved")}</span>}
          </div>
          <div className="flex shrink-0 items-center gap-1.5">
            <button type="button" title={isResume ? t("从此任务续跑（保留已完成进度与断点）", "Resume from this task (preserving checkpoints)") : t("从此任务开始运行", "Run from this task")} onClick={() => store.setCompileModalEntryIds([task.id])} className={`lk-btn-primary gap-1 px-2.5 py-1 ${isResume ? "bg-sky-600 hover:bg-sky-500" : ""}`}>
              <Play className="h-3 w-3 fill-current" />{isResume ? t("续跑", "Resume") : t("运行", "Run")}
            </button>
            <button type="button" onClick={requestClose} aria-label="Close inspector" className="lk-icon-btn"><X className="h-4 w-4" /></button>
          </div>
        </div>

        {pendingNav && isDirty && (
          <div className="border-b border-amber-300 bg-amber-50 px-4 py-2.5 text-[11px] text-amber-900 dark:border-amber-500/30 dark:bg-amber-500/10 dark:text-amber-100">
            <div className="flex items-start gap-1.5 font-medium">
              <AlertTriangle className="mt-0.5 lk-ico text-amber-600 dark:text-amber-400" />
              <span>{pendingNav.kind === "close" ? t("当前任务有未保存修改，关闭前要如何处理？", "You have unsaved changes. Save before closing?") : t(`当前任务有未保存修改，切换至「${pendingNav.label ?? "目标任务"}」前要如何处理？`, `Unsaved changes. Save before switching to "${pendingNav.label ?? "selected task"}"?`)}</span>
            </div>
            <div className="mt-2 flex flex-wrap items-center justify-end gap-1.5">
              <button type="button" disabled={saving} onClick={() => setPendingNav(null)} className="rounded-md px-2 py-1 font-medium text-amber-800 transition hover:bg-amber-200 dark:text-amber-200 dark:hover:bg-amber-500/20">{t("取消", "Cancel")}</button>
              <button type="button" disabled={saving} onClick={() => { resetDraftToTask(task); executePendingNav(pendingNav); }} className="rounded-md border border-amber-400 bg-white/90 px-2 py-1 font-medium text-amber-900 transition hover:bg-white dark:border-amber-500/30 dark:bg-zinc-900 dark:text-amber-200">{pendingNav.kind === "close" ? t("放弃并关闭", "Discard & Close") : t("放弃并切换", "Discard & Switch")}</button>
              <button type="button" disabled={saving} onClick={async () => { if (await saveChanges()) executePendingNav(pendingNav); }} className="lk-btn-primary rounded-md px-2.5 py-1 text-[11px]">{saving ? t("保存中...", "Saving...") : pendingNav.kind === "close" ? t("保存并关闭", "Save & Close") : t("保存并切换", "Save & Switch")}</button>
            </div>
          </div>
        )}

        <div className="border-b border-zinc-200 px-4 py-2 dark:border-zinc-800">
          <div className="grid grid-cols-2 rounded-lg bg-zinc-100 p-0.5 text-xs dark:bg-zinc-950">
            {([["overview", t("概览", "Overview")], ["settings", t("智能体与范围", "Agent & Scope")]] as const).map(([id, label]) => (
              <button key={id} type="button" onClick={() => setDrawerTab(id)} className={`py-1 ${segCls(drawerTab === id)}`}>{label}</button>
            ))}
          </div>
        </div>

        <form onSubmit={(e) => { e.preventDefault(); if (isDirty) void saveChanges(); }} className="flex flex-1 flex-col overflow-hidden">
          <div className="flex-1 space-y-4 overflow-y-auto p-4 text-xs">
            {drawerTab === "overview" ? (
              <>
                {(activity || parentPhaseKind) && (
                  <div className="space-y-2">
                    <div className="lk-row-between"><label className="lk-label mb-0">{t("实时阶段与关联对话", "Live Phase & Linked Conversation")}</label>{parentPhaseKind && <TaskPhasePill kind={parentPhaseKind} progress={drawerMergeProgress} compact />}</div>
                    {activity && <TaskConversationBadge activity={activity} taskStatus={task.status} variant="detailed" onCopied={(cid) => store.notify("info", t(`已复制对话 ID ${shortId(cid)}`, `Copied conversation ID ${shortId(cid)}`))} />}
                  </div>
                )}

                {hasSingleWindowDialogueSection && (
                  <div className="space-y-2.5 rounded-xl border border-indigo-200/80 bg-indigo-50/40 p-3 dark:border-indigo-500/30 dark:bg-indigo-950/20">
                    <div className="lk-row-between">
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
                          <button type="button" title={t(`复制共享单窗会话 ID: ${singleWindowConvId}`, `Copy shared window ID: ${singleWindowConvId}`)} onClick={async () => {
                            try { await navigator.clipboard?.writeText(singleWindowConvId); store.notify("info", t(`已复制单窗会话 ID ${shortId(singleWindowConvId)}`, `Copied single-window ID ${shortId(singleWindowConvId)}`)); } catch { /* ignore */ }
                          }} className="inline-flex items-center gap-1 rounded-md border border-indigo-300/60 bg-white/80 px-1.5 py-0.5 font-mono text-indigo-700 transition hover:bg-white dark:border-indigo-500/40 dark:bg-zinc-900/70 dark:text-indigo-200">
                            <Copy className="h-2.5 w-2.5" /><span>#{shortId(singleWindowConvId)}</span>
                          </button>
                        )}
                      </div>
                    </div>

                    {pendingClarificationQuestions.length > 0 && (
                      <div className="space-y-1.5 rounded-lg border border-amber-400/60 bg-amber-50/90 p-2.5 text-[11px] text-amber-950 dark:border-amber-500/40 dark:bg-amber-950/35 dark:text-amber-100">
                        <div className="lk-row-between">
                          <span className="inline-flex items-center gap-1 font-semibold"><HelpCircle className="h-3.5 w-3.5 shrink-0 text-amber-600 dark:text-amber-300" />{t("模型反问待人工澄清", "Model Questions Awaiting Reply")}</span>
                          <button type="button" onClick={() => store.setActiveTab("approvals")} className="rounded-md bg-amber-600 px-2 py-0.5 text-[10px] font-medium text-white transition hover:bg-amber-500">{t("前往审批答复", "Reply in Approvals")}</button>
                        </div>
                        <ol className="list-decimal space-y-1 pl-4 text-[11px] leading-relaxed">{pendingClarificationQuestions.map((q, idx) => <li key={idx}>{q}</li>)}</ol>
                      </div>
                    )}

                    {incrementalDialogueNotes.length > 0 && (
                      <div className="space-y-1.5">
                        <div className="flex items-center gap-1 text-[11px] font-medium text-teal-800 dark:text-teal-300">
                          <MessageSquare className="h-3 w-3 shrink-0" />
                          <span>{t(`接收到的上游增量对话补充 (${incrementalDialogueNotes.length})`, `Upstream Incremental Dialogue Notes (${incrementalDialogueNotes.length})`)}</span>
                        </div>
                        <div className="space-y-1.5">
                          {incrementalDialogueNotes.map((note, idx) => {
                            const srcTask = note.source_task_id ? taskMap.get(note.source_task_id) : undefined;
                            const srcLabel = note.source_task_title ?? (srcTask ? resolveReadableTaskTitle(srcTask).displayTitle : note.source_task_id);
                            return (
                              <div key={note.id ?? `note-${idx}`} className="rounded-lg border border-teal-200/80 bg-white/85 p-2.5 text-[11px] dark:border-teal-500/30 dark:bg-zinc-900/75">
                                {srcLabel && (
                                  <div className="lk-row-between mb-1 text-[10px] text-teal-700 dark:text-teal-300">
                                    <span className="truncate font-medium">{t("来自上游：", "From: ")}{srcLabel}</span>
                                    {note.conversation_id && <span className="shrink-0 font-mono opacity-75">#{shortId(note.conversation_id)}</span>}
                                  </div>
                                )}
                                <p className="whitespace-pre-wrap break-words leading-relaxed lk-tx-strong">{note.content}</p>
                                {note.reason && <p className="mt-1 text-[10px] lk-tx-sub"><span className="font-medium">{t("补充理由：", "Reason: ")}</span>{note.reason}</p>}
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
                          <span>{t("任务内容自动调整对比（原文 vs 调整后）", "Auto-Adjusted Task Content (Original vs Adjusted)")}</span>
                        </div>
                        {dialogueAdjustments.length > 0 ? (
                          <div className="space-y-2">
                            {dialogueAdjustments.map((adj, idx) => {
                              const srcTask = adj.source_task_id ? taskMap.get(adj.source_task_id) : undefined;
                              const srcLabel = adj.source_task_title ?? (srcTask ? resolveReadableTaskTitle(srcTask).displayTitle : adj.source_task_id);
                              const beforeText = (adj.previous_description ?? adj.original_description ?? originalDescriptionText ?? "").trim();
                              const afterText = (adj.adjusted_description ?? adj.new_description ?? task.description ?? "").trim();
                              const rationale = adj.reason ?? adj.rationale ?? adj.summary;
                              return (
                                <div key={adj.id ?? `adj-${idx}`} className="space-y-2 rounded-lg border border-violet-200/80 bg-white/85 p-2.5 text-[11px] dark:border-violet-500/30 dark:bg-zinc-900/75">
                                  {(srcLabel || rationale) && (
                                    <div className="space-y-0.5">
                                      {srcLabel && <div className="text-[10px] font-medium text-violet-700 dark:text-violet-300">{t("触发来源：", "Triggered by: ")}{srcLabel}</div>}
                                      {rationale && <p className="text-[11px] leading-snug lk-tx"><span className="font-semibold text-violet-700 dark:text-violet-300">{t("调整理由：", "Rationale: ")}</span>{rationale}</p>}
                                    </div>
                                  )}
                                  {beforeText && afterText && beforeText !== afterText ? (
                                    <DiffViewer before={beforeText} after={afterText} beforeLabel={t("原文", "Original")} afterLabel={t("调整后内容", "Adjusted")} />
                                  ) : (
                                    <div className="grid gap-1.5 text-[10px]">
                                      {beforeText && <div className="rounded-md bg-rose-500/8 p-2 text-rose-900 dark:text-rose-200"><div className="mb-0.5 font-semibold opacity-80">{t("原文", "Original")}</div><p className="whitespace-pre-wrap break-words">{beforeText}</p></div>}
                                      {afterText && <div className="rounded-md bg-emerald-500/8 p-2 text-emerald-900 dark:text-emerald-200"><div className="mb-0.5 font-semibold opacity-80">{t("调整后内容", "Adjusted")}</div><p className="whitespace-pre-wrap break-words">{afterText}</p></div>}
                                    </div>
                                  )}
                                </div>
                              );
                            })}
                          </div>
                        ) : (
                          originalDescriptionText && <DiffViewer before={originalDescriptionText} after={task.description} beforeLabel={t("原文", "Original")} afterLabel={t("当前调整后内容", "Adjusted")} />
                        )}
                      </div>
                    )}
                  </div>
                )}

                <div className="space-y-1.5">
                  <div className="lk-row-between">
                    <label className="lk-label mb-0">{t("标题", "Title")}</label>
                    <AutoTitleBanner title={draft.title} description={draft.description} store={store} inline compact onApply={(title, description) => patchDraft({ title, description })} />
                  </div>
                  <input required value={draft.title} onChange={(e) => patchDraft({ title: e.target.value })} className="lk-input px-3 py-2 text-sm font-medium" />
                  {typeof task.metadata?.original_title === "string" && task.metadata.original_title.trim() && task.metadata.original_title.trim() !== draft.title.trim() && (
                    <p title={task.metadata.original_title} className="lk-subcard px-2.5 py-1.5 text-[11px] leading-relaxed lk-tx-sub"><span className="font-medium lk-tx">{t("原始需求：", "Original: ")}</span>{task.metadata.original_title}</p>
                  )}
                </div>

                <Field label={t("描述", "Description")}><textarea rows={3} value={draft.description} onChange={(e) => patchDraft({ description: e.target.value })} placeholder={t("补充任务目标与背景...", "Describe the goal and context...")} className="lk-input" /></Field>

                <div className="space-y-3">
                  <Field label={t("状态", "Status")}><select value={draft.status} onChange={(e) => patchDraft({ status: e.target.value as TaskStatus })} className="lk-input">{STATUSES.map((s) => <option key={s} value={s}>{taskStatusLabel(s, true)}</option>)}</select></Field>
                  <div>
                    <div className="mb-1 flex items-center justify-between">
                      <label className="lk-label mb-0">{t("优先级", "Priority")}</label>
                      <span className="lk-mono-2xs text-zinc-400">{t("权重", "Weight")} {priorityLevelToWeight(draft.priorityLevel)}</span>
                    </div>
                    <PrioritySelector
                      value={draft.priorityLevel}
                      onChange={(lvl) => patchDraft({ priorityLevel: lvl, priority: priorityLevelToWeight(lvl) })}
                    />
                  </div>
                </div>

                <div className="lk-subcard">
                  <button
                    type="button"
                    aria-expanded={showScheduleSection}
                    onClick={() => setShowScheduleSection((v) => !v)}
                    className="lk-row-between w-full px-3 py-2.5 text-left text-[11px] font-semibold lk-tx"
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
                    <div className="border-t border-zinc-200 p-3 dark:border-zinc-800">
                      <TaskScheduleEditor
                        schedule={activeSchedule}
                        onSave={async (cfg) => { await store.upsertTaskSchedule(task.id, cfg); }}
                        onDelete={async () => { await store.deleteTaskSchedule(task.id); }}
                        onTriggerNow={async () => { await store.triggerTaskSchedule(task.id); }}
                        onValidate={store.validateSchedule}
                      />
                    </div>
                  )}
                </div>

                {showAcceptanceCriteria || draft.acceptanceCriteria.trim() ? (
                  <Field label={t("验收标准", "Acceptance Criteria")}><textarea rows={2} value={draft.acceptanceCriteria} onChange={(e) => patchDraft({ acceptanceCriteria: e.target.value })} placeholder={t("可选：测试要求或交付标准...", "Optional tests or verification criteria...")} className="lk-input" /></Field>
                ) : (
                  <button type="button" onClick={() => setShowAcceptanceCriteria(true)} className="lk-btn-secondary border-dashed px-2.5 py-1.5 text-[11px] text-zinc-500 hover:border-indigo-300 hover:text-indigo-600 dark:text-zinc-400 dark:hover:text-indigo-300"><Plus className="h-3 w-3" />{t("添加验收标准", "Add Acceptance Criteria")}</button>
                )}

                <div className="lk-subcard space-y-2.5 p-3">
                  <div className="lk-row-between">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span className="font-medium text-zinc-800 dark:text-zinc-200">{t("子任务", "Subtasks")} <span className="lk-mono-xs text-zinc-400">{childrenCount}/{MAX_CHILDREN_PER_PARENT}</span></span>
                      {childrenCount > 0 && <span className="rounded bg-emerald-500/10 px-1.5 py-0.5 text-[10px] font-medium text-emerald-700 dark:text-emerald-300">{t(`已完成 ${doneChildrenCount}/${childrenCount}`, `Done ${doneChildrenCount}/${childrenCount}`)}</span>}
                      {inReviewChildrenCount > 0 && <span className="rounded bg-violet-500/10 px-1.5 py-0.5 text-[10px] font-medium text-violet-700 dark:text-violet-300">{t(`待验收 ${inReviewChildrenCount}`, `Review ${inReviewChildrenCount}`)}</span>}
                    </div>
                    {parentTask && (() => { const pr = resolveReadableTaskTitle(parentTask); return <button type="button" title={pr.fullTitle} onClick={() => requestSelectTask(parentTask.id, pr.displayTitle)} className="truncate text-[11px] font-medium text-indigo-600 hover:underline dark:text-indigo-400">↑ {pr.displayTitle}</button>; })()}
                  </div>

                  {childTasks.length > 0 && (
                    <div className="space-y-1.5">
                      {childTasks.map((ct) => {
                        const ctAct = store.taskActivityById[ct.id] as LiveActivityView | undefined;
                        const ctConflict = store.worktreeConflicts.find((c) => c.status !== "resolved" && c.incoming_task_id === ct.id);
                        const cr = resolveReadableTaskTitle(ct);
                        return (
                          <button key={ct.id} type="button" onClick={() => requestSelectTask(ct.id, cr.displayTitle)} className="lk-panel flex w-full items-center justify-between gap-2 rounded-lg px-2.5 py-1.5 text-left transition hover:border-indigo-300 hover:bg-indigo-50 dark:hover:border-indigo-500/30 dark:hover:bg-indigo-500/20">
                            <div className="min-w-0 flex-1">
                              <div title={cr.fullTitle} className="truncate text-[11px] font-medium text-zinc-800 dark:text-zinc-100">{cr.displayTitle}</div>
                              {ctConflict && <div className="truncate text-[10px] text-amber-600 dark:text-amber-300">{ctConflict.status === "resolving" ? t("合并冲突协同中", "Resolving merge conflict") : t("合并冲突待介入", "Conflict needs review")}</div>}
                            </div>
                            <div className="flex shrink-0 items-center gap-1">{ctAct?.phase === "merging" && ctAct.active && <TaskPhasePill kind="merging" compact />}<TaskStatusPill status={ct.status} /></div>
                          </button>
                        );
                      })}
                    </div>
                  )}

                  {(Boolean(task.metadata?.decomposition_summary) || Boolean(task.metadata?.shared_conversation_id)) && (
                    <div className="space-y-1 rounded-lg border border-emerald-200 bg-emerald-500/10 px-2.5 py-2 text-[11px] dark:border-emerald-500/30 dark:bg-emerald-500/10">
                      <div className="lk-row-between">
                        <span className="font-medium text-emerald-700 dark:text-emerald-300">{t("继承父上下文", "Inherited Context")}</span>
                        {typeof task.metadata?.shared_conversation_id === "string" && task.metadata.shared_conversation_id && <span title={task.metadata.shared_conversation_id} className="rounded bg-white/90 px-1.5 py-0.5 lk-mono-2xs text-emerald-700 dark:bg-zinc-900 dark:text-emerald-200">#{shortId(task.metadata.shared_conversation_id)}</span>}
                      </div>
                      {typeof task.metadata?.decomposition_summary === "string" && task.metadata.decomposition_summary && <p className="whitespace-pre-wrap break-words text-[10px] leading-relaxed lk-tx">{task.metadata.decomposition_summary}</p>}
                    </div>
                  )}

                  {!isHumanCreated ? (
                    <p className="lk-muted">{t("智能体生成的叶子节点（仅可在人工节点下扩 1 层）。", "Agent leaf node (max 1 layer below human tasks).")}</p>
                  ) : (
                    <>
                      <div className="flex flex-wrap gap-1.5">
                        <button type="button" disabled={remainingSlots === 0 || decomposing} onClick={async () => { setDecomposeNote(""); try { setDecomposeNote((await store.decomposeTask(task.id, { max_subtasks: remainingSlots, use_mock: false })).summary); } catch (err) { store.notify("error", err instanceof Error ? err.message : t("AI 拆解失败", "AI Decompose failed")); } }} className="lk-btn-primary gap-1 px-2.5 py-1 text-[11px]">
                          <Sparkles className="h-3 w-3" />{decomposing ? t("拆解中...", "Decomposing...") : t("AI 拆解", "AI Decompose")}
                        </button>
                        <button type="button" disabled={remainingSlots === 0} onClick={() => setSubForm((cur) => (cur ? null : { title: "", desc: "", scope: "", creating: false }))} className="lk-btn-secondary gap-1 px-2.5 py-1 text-[11px]"><Plus className="h-3 w-3" />{t("添加子任务", "Add Subtask")}</button>
                      </div>
                      {decomposeNote && <p className="rounded-lg bg-emerald-500/10 px-2.5 py-1.5 text-[11px] text-emerald-700 dark:text-emerald-300">{decomposeNote}</p>}
                      {subForm && remainingSlots > 0 && (
                        <div className="lk-panel space-y-2 p-2.5">
                          <div className="space-y-1">
                            <input value={subForm.title} onChange={(e) => setSubForm({ ...subForm, title: e.target.value })} placeholder={t("子任务标题...", "Subtask title...")} className="lk-input" />
                            <AutoTitleBanner title={subForm.title} description={subForm.desc} store={store} compact message={t("标题偏长，可一键精简", "Title is long — auto-distill")} onApply={(title, desc) => setSubForm((s) => (s ? { ...s, title, desc } : null))} />
                          </div>
                          <textarea rows={2} value={subForm.desc} onChange={(e) => setSubForm({ ...subForm, desc: e.target.value })} placeholder={t("目标说明（可选）...", "Goal / criteria (optional)...")} className="lk-input" />
                          <input value={subForm.scope} onChange={(e) => setSubForm({ ...subForm, scope: e.target.value })} placeholder={t("写入范围（可选）", "Write scope globs (optional)")} className="lk-input lk-mono-xs" />
                          <div className="flex justify-end gap-1.5">
                            <button type="button" onClick={() => setSubForm(null)} className="lk-btn-ghost px-2 py-1 text-[11px]">{t("取消", "Cancel")}</button>
                            <button type="button" disabled={subForm.creating || !subForm.title.trim()} onClick={async () => {
                              setSubForm((s) => (s ? { ...s, creating: true } : null));
                              try {
                                await store.createSubtask(task.id, { title: subForm.title.trim(), description: subForm.desc.trim(), created_by_type: "human", created_by_id: "human_director", priority: priorityLevelToWeight(draft.priorityLevel), priority_level: draft.priorityLevel, metadata: { priority_level: draft.priorityLevel }, approval_policy: "on_complete", write_scope: parseCsvList(subForm.scope) });
                                setSubForm(null);
                              } catch (err) { store.notify("error", err instanceof Error ? err.message : t("添加子任务失败", "Failed to add subtask")); setSubForm((s) => (s ? { ...s, creating: false } : null)); }
                            }} className="lk-btn-primary rounded-md px-2.5 py-1 text-[11px]">{subForm.creating ? t("添加中...", "Adding...") : t("添加", "Add")}</button>
                          </div>
                        </div>
                      )}
                    </>
                  )}
                </div>

                {(taskLeases.length > 0 || incomingEdges.length > 0 || outgoingEdges.length > 0) && (
                  <div className="lk-panel space-y-2.5 p-3">
                    {taskLeases.length > 0 && (
                      <div>
                        <div className="mb-1 flex items-center gap-1 text-[11px] font-medium text-amber-600 dark:text-amber-400"><Lock className="h-3 w-3" /> {t("活跃文件租约", "Active File Leases")}</div>
                        {taskLeases.map((l) => <div key={l.id} className="lk-row-between lk-mono-xs lk-tx"><span className="truncate">{l.glob_pattern}</span><span className="text-[10px] text-zinc-400">{l.exclusive ? t("独占", "Exclusive") : t("共享", "Shared")}</span></div>)}
                      </div>
                    )}
                    {(incomingEdges.length > 0 || outgoingEdges.length > 0) && (
                      <div>
                        <div className="lk-label mb-1.5">{t("依赖关系", "Dependencies")}</div>
                        <div className="space-y-1">
                          {[...incomingEdges.map((edge) => ({ edge, isIn: true })), ...outgoingEdges.map((edge) => ({ edge, isIn: false }))].map(({ edge, isIn }) => (
                            <div key={edge.id} className="lk-row-between rounded-lg bg-zinc-50 px-2.5 py-1 text-[11px] dark:bg-zinc-950">
                              <span className="flex min-w-0 items-center gap-1.5 truncate">
                                {isIn
                                  ? <><span className="truncate font-medium lk-tx">{taskMap.get(edge.from_task_id)?.title ?? edge.from_task_id}</span><ArrowRight className="lk-ico-xs text-zinc-400" /><span className="shrink-0 lk-mono-2xs text-zinc-400">{edgeKindLabel(edge.kind)}</span></>
                                  : <><span className="shrink-0 lk-mono-2xs text-teal-600 dark:text-teal-400">{edgeKindLabel(edge.kind)}</span><ArrowRight className="lk-ico-xs text-zinc-400" /><span className="truncate font-medium lk-tx">{taskMap.get(edge.to_task_id)?.title ?? edge.to_task_id}</span></>}
                              </span>
                              <button type="button" onClick={() => void handleDeleteEdge(edge.id)} className="text-zinc-400 transition hover:text-rose-500"><Trash2 className="h-3 w-3" /></button>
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
                <div className="lk-subcard space-y-3 p-3">
                  <div className="text-[11px] font-semibold lk-tx">{t("智能体与模型", "Agent & Model")}</div>
                  {(store.connectors?.profiles?.length ?? 0) > 0 && (
                    <Field label={t("连接器配置", "Connector Profile")}>
                      <select value={draft.connectorProfileId} onChange={(e) => {
                        const pid = e.target.value, prof = store.connectors?.profiles?.find((p) => p.id === pid);
                        patchDraft(prof ? { connectorProfileId: pid, preferredProvider: prof.provider, runtimeHint: prof.transport, modelOverride: prof.model ?? findProviderPreset(presets, prof.provider)?.default_model ?? "", effortOverride: prof.effort ?? "" } : { connectorProfileId: pid });
                      }} className="lk-input">
                        <option value="">{t("手动 / 默认", "Manual / Default")}</option>
                        {store.connectors?.profiles?.map((p) => <option key={p.id} value={p.id}>{p.name} ({p.provider}{p.model ? ` · ${p.model}` : ""}{p.effort ? ` · ${p.effort}` : ""})</option>)}
                      </select>
                    </Field>
                  )}
                  <div className="grid grid-cols-2 gap-2.5">
                    <Field label={t("提供方", "Provider")}>
                      <select value={draft.preferredProvider} onChange={(e) => {
                        const nextProv = e.target.value as AgentProvider | "";
                        const linked = draft.connectorProfileId ? store.connectors?.profiles?.find((p) => p.id === draft.connectorProfileId) : undefined;
                        patchDraft({ preferredProvider: nextProv, ...(linked && linked.provider !== nextProv ? { connectorProfileId: "" } : {}), modelOverride: findProviderPreset(presets, nextProv)?.default_model ?? "" });
                      }} className="lk-input">
                        <option value="">{t("任意", "Any")}</option>{PROVIDERS.map(([v, l]) => <option key={v} value={v}>{l}</option>)}
                      </select>
                    </Field>
                    <Field label={t("推理强度", "Reasoning Effort")}>
                      <select value={draft.effortOverride} onChange={(e) => patchDraft({ effortOverride: e.target.value as ReasoningEffort | "" })} className="lk-input">
                        <option value="">{t("默认", "Default")}</option>{EFFORTS.map(([v, l]) => <option key={v} value={v}>{l}</option>)}
                      </select>
                    </Field>
                  </div>
                  <div className="space-y-1.5">
                    <label className="lk-label mb-0">{t("模型", "Model")}</label>
                    <ModelSelector ariaLabel={t("模型", "Model")} value={draft.modelOverride} onChange={(modelOverride) => patchDraft({ modelOverride })} presets={presets} provider={draft.preferredProvider} placement="bottom" allowEmpty emptyLabel={t("默认（跟随提供方/配置）", "Default (follow provider / profile)")} placeholder={t("选择预设或输入模型 ID...", "Select preset or custom model...")} dropdownClassName="w-full" onRefreshModels={store.refreshAntigravityModels} refreshingModels={store.antigravityModelsRefreshing} autoRefreshOnOpen />
                    <ModelTierCorrespondenceHint provider={draft.preferredProvider} selectedModel={draft.modelOverride} onSelectModel={(modelOverride) => patchDraft({ modelOverride })} preset={antigravityPreset} compact />
                  </div>
                  <div className="lk-panel flex items-start justify-between gap-2.5 rounded-lg p-2.5">
                    <label className="flex cursor-pointer items-start gap-2 text-[11px] font-medium lk-tx">
                      <input type="checkbox" checked={draft.subagentAssist} onChange={(e) => patchDraft({ subagentAssist: e.target.checked })} className="mt-0.5 h-3.5 w-3.5 rounded border-zinc-300 text-indigo-600 focus:ring-indigo-500 dark:border-zinc-700 dark:bg-zinc-950" />
                      <span><span className="block">{t("Subagent 并行协助", "Subagent Parallel Assist")}</span><span className="mt-0.5 block text-[10px] font-normal lk-tx-sub">{t("默认允许任务内拉起 subagents 并行检索、编辑与验证", "Default on: allow in-task subagents to parallelize research, edits, and tests")}</span></span>
                    </label>
                    <div className="shrink-0 text-right">
                      <label className="mb-0.5 block text-[10px] text-zinc-500">{t("并发上限", "Max Parallel")}</label>
                      <input type="number" min={MIN_SUBAGENT_MAX_PARALLEL} max={MAX_SUBAGENT_MAX_PARALLEL} disabled={!draft.subagentAssist} value={draft.subagentMaxParallel} onChange={(e) => patchDraft({ subagentMaxParallel: clampSubagentMaxParallel(e.target.value) })} className="lk-input w-16 py-1 text-center lk-mono-xs disabled:opacity-40" />
                    </div>
                  </div>
                </div>

                <div className="lk-subcard space-y-3 p-3">
                  <div className="text-[11px] font-semibold lk-tx">{t("隔离与文件范围", "Isolation & File Scopes")}</div>
                  <div className="grid grid-cols-2 gap-2.5">
                    <Field label={t("隔离模式", "Isolation")}><select value={draft.isolationMode} onChange={(e) => patchDraft({ isolationMode: e.target.value as IsolationMode })} className="lk-input">{ISOLATIONS.map((m) => <option key={m} value={m}>{isolationLabel(m)}</option>)}</select></Field>
                    <Field label={t("审批策略", "Approval Gate")}><select value={draft.approvalPolicy} onChange={(e) => patchDraft({ approvalPolicy: e.target.value as ApprovalPolicy })} className="lk-input">{APPROVALS.map((p) => <option key={p} value={p}>{approvalPolicyLabel(p)}</option>)}</select></Field>
                  </div>
                  <TagListField label={t("写入范围", "Write Scope")} items={draft.writeScope} onChange={(writeScope) => patchDraft({ writeScope })} placeholder="e.g. crates/lokiro-core/**" chipCls="bg-amber-500/10 text-amber-800 dark:text-amber-300" />
                  <TagListField label={t("读取范围", "Read Scope")} items={draft.readScope} onChange={(readScope) => patchDraft({ readScope })} placeholder="e.g. docs/specs/**" chipCls="bg-sky-500/10 text-sky-700 dark:text-sky-300" />
                </div>

                <AccordionCard title={t("高级配置与协同边界", "Advanced & Discovery")} open={showDiscovery} onToggle={() => setShowDiscovery((v) => !v)}>
                  <div className="grid grid-cols-2 gap-2.5">
                    <Field label={t("角色标签", "Role Tag")}><input value={draft.roleTag} onChange={(e) => patchDraft({ roleTag: e.target.value })} placeholder="e.g. rust-dev" className="lk-input lk-mono-xs" /></Field>
                    <Field label={t("运行时提示", "Runtime Hint")}><input value={draft.runtimeHint} onChange={(e) => patchDraft({ runtimeHint: e.target.value })} placeholder="e.g. codex_app_server" className="lk-input lk-mono-xs" /></Field>
                  </div>
                  <div className="grid grid-cols-2 gap-2.5">
                    <Field label={t("发现范围", "Discovery Mode")}><select value={draft.discMode} onChange={(e) => patchDraft({ discMode: e.target.value as DiscoveryMode })} className="lk-input">{DISCOVERIES.map((m) => <option key={m} value={m}>{discoveryModeLabel(m)}</option>)}</select></Field>
                    <Field label={t("消息上限", "Max Messages")}><input type="number" min={0} max={200} value={draft.maxMessages} onChange={(e) => patchDraft({ maxMessages: Number(e.target.value) })} className="lk-input" /></Field>
                  </div>
                  <Field label={t("频道 / 分组 ID", "Channel / Group ID")}><input value={draft.groupId} onChange={(e) => patchDraft({ groupId: e.target.value })} placeholder="e.g. backend-api" className="lk-input lk-mono-xs" /></Field>
                  <TagListField label={t("允许通信的角色", "Allowed Roles")} items={draft.allowedRoles} onChange={(allowedRoles) => patchDraft({ allowedRoles })} placeholder="e.g. security-reviewer" chipCls="bg-indigo-500/10 text-indigo-700 dark:text-indigo-300 text-[10px]" />
                  <label className="flex items-center gap-2 text-[11px] lk-tx"><input type="checkbox" checked={draft.allowDirectPeer} onChange={(e) => patchDraft({ allowDirectPeer: e.target.checked })} className="rounded accent-indigo-600" />{t("允许边界内直接私信协作", "Allow direct peer messaging")}</label>
                  {store.docs.length > 0 && (
                    <div className="space-y-1 pt-1">
                      <div className="lk-label">{t("关联上下文文档", "Scoped Context Docs")}</div>
                      {store.docs.map((doc) => {
                        const checked = draft.contextDocIds.includes(doc.id) || doc.pinned;
                        return (
                          <label key={doc.id} className="lk-row-between rounded-lg border border-zinc-200 px-2.5 py-1.5 dark:border-zinc-800">
                            <span className="lk-row"><input type="checkbox" disabled={doc.pinned} checked={checked} onChange={(e) => patchDraft({ contextDocIds: e.target.checked ? [...draft.contextDocIds, doc.id] : draft.contextDocIds.filter((id) => id !== doc.id) })} className="accent-indigo-600" /><span className="text-zinc-800 dark:text-zinc-200">{doc.title}</span></span>
                            {doc.pinned && <span className="text-[10px] text-indigo-500">{t("置顶", "Pinned")}</span>}
                          </label>
                        );
                      })}
                    </div>
                  )}
                </AccordionCard>

                <AccordionCard title={t("上下文包预览", "Context Packet Preview")} icon={<Layers className="h-3.5 w-3.5 text-indigo-500" />} open={showContextPreview} onToggle={() => setShowContextPreview((v) => !v)}>
                  <div className="lk-row-between">
                    <div className="inline-flex items-center gap-1 rounded-lg bg-zinc-100 p-0.5 dark:bg-zinc-900">
                      {[4096, 8192, 16384].map((b) => <button key={b} type="button" onClick={() => setPreviewBudget(b)} className={`px-2 py-0.5 lk-mono-2xs ${segCls(previewBudget === b)}`}>{b.toLocaleString()}</button>)}
                    </div>
                    <button type="button" disabled={contextPreviewLoading} onClick={() => void loadContextPreview(previewBudget)} className="lk-btn-secondary gap-1 rounded-md px-2 py-0.5 text-[10px]"><RefreshCw className={`h-2.5 w-2.5 ${contextPreviewLoading ? "animate-spin" : ""}`} />{t("刷新", "Refresh")}</button>
                  </div>
                  {contextPreviewLoading && !contextPreview && <div className="flex items-center justify-center gap-1.5 py-4 text-zinc-400"><Loader2 className="h-3.5 w-3.5 animate-spin" /><span>{t("正在装配上下文包...", "Assembling context packet...")}</span></div>}
                  {contextPreviewError && <div className={ERR_BANNER}>{contextPreviewError}</div>}
                  {contextPreview && <ContextPacketPreviewBody preview={contextPreview} previewBudget={previewBudget} t={t} />}
                </AccordionCard>
              </>
            )}
          </div>

          <div className="border-t border-zinc-200 px-4 py-3 dark:border-zinc-800">
            {confirmDelete && cascadeDescendantCount > 0 && <div className={`${ERR_BANNER} mb-2.5 font-medium`}>{t(`将同步删除 ${cascadeDescendantCount} 个子节点`, `Will also delete ${cascadeDescendantCount} child node(s)`)}</div>}
            <div className="lk-row-between">
              {confirmDelete ? (
                <div className="flex items-center gap-1.5">
                  <button type="button" disabled={deleting} onClick={() => void handleDelete()} className="lk-btn-primary bg-rose-600 px-2.5 hover:bg-rose-500">{deleting ? t("删除中...", "Deleting...") : cascadeDescendantCount > 0 ? t(`全部删除 (${cascadeDescendantCount + 1})`, `Delete All (${cascadeDescendantCount + 1})`) : t("确认删除", "Confirm")}</button>
                  <button type="button" disabled={deleting} onClick={() => setConfirmDelete(false)} className="lk-btn-ghost px-2">{t("取消", "Cancel")}</button>
                </div>
              ) : (
                <button type="button" onClick={() => setConfirmDelete(true)} className="lk-btn-ghost gap-1 px-2 hover:bg-rose-500/20 hover:text-rose-600 dark:hover:text-rose-400"><Trash2 className="h-3.5 w-3.5" />{t("删除", "Delete")}</button>
              )}
              <div className="flex items-center gap-1.5">
                {isDirty && <button type="button" disabled={saving} onClick={() => { resetDraftToTask(task); setPendingNav(null); }} title={t("放弃未保存的修改", "Discard unsaved edits")} className="lk-btn-secondary gap-1 px-2.5"><RotateCcw className="h-3.5 w-3.5" />{t("放弃修改", "Discard")}</button>}
                <button type="submit" disabled={saving || !isDirty} title={isDirty ? t("保存修改 (Ctrl/⌘+S)", "Save changes (Ctrl/⌘+S)") : t("当前无未保存修改", "No unsaved changes")} className={isDirty ? "lk-btn-primary px-3.5 shadow-xs" : "inline-flex cursor-not-allowed items-center gap-1.5 rounded-lg bg-zinc-100 px-3.5 py-1.5 text-xs font-medium text-zinc-400 dark:bg-zinc-800 dark:text-zinc-500"}><Save className="h-3.5 w-3.5" />{saving ? t("保存中...", "Saving...") : t("保存修改", "Save Changes")}</button>
              </div>
            </div>
          </div>
        </form>
      </aside>
    </>
  );
}
