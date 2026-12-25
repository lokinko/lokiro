import type {
  AuditEvent,
  ConversationRunState,
  DialogueAdjustmentRecord,
  ExecutionMode,
  RunStep,
  TaskLiveActivity,
  TaskMetadata,
  TaskNode,
  TaskScheduleConfig,
  TaskStatus,
  WorkflowRun,
  Workspace,
  WorktreeMergeConflict,
} from "../types";
import { applyAuditEventToActivity, readStr } from "../utils/modelPresets";
import {
  mergeDialogueAdjustments,
  mergeIncrementalDialogueNotes,
  normalizeExecutionMode,
  parseDialogueEventNotes,
  parseDialogueEventSummary,
  parseTaskDialogueAdjustments,
  parseTaskIncrementalDialogueNotes,
  readDialogueStringList,
} from "../utils/runMode";
import { isScheduleConfigLike } from "../utils/taskSchedule";

export interface DerivedTaskActivities {
  taskActivityById: Record<string, TaskLiveActivity>;
  runTaskActivityByKey: Record<string, TaskLiveActivity>;
  singleWindowConversationByRunId: Record<string, string>;
}

const VALID_TASK_STATUSES = new Set<TaskStatus>(["backlog", "ready", "claimed", "running", "in_review", "done", "blocked", "failed", "cancelled"]);
const WORKTREE_MERGE_EVENTS = new Set(["worktree.merge_started", "worktree.merged", "worktree.merge_conflict", "worktree.conflict_party_responded", "worktree.merge_conflict_resolved", "worktree.merge_conflict_escalated", "worktree.merge_failed"]);
const RECOVERY_KEYS = ["aborted_stalled_steps", "finalized_decomposes", "reattached_decomposes", "retried_decomposes", "reattached_steps", "reset_steps", "completed_empty_runs", "expired_approvals"] as const;

const parseTaskStatus = (v: unknown): TaskStatus | undefined => { const s = readStr(v); return s && VALID_TASK_STATUSES.has(s as TaskStatus) ? (s as TaskStatus) : undefined; };
const statusToConv = (st?: TaskStatus): ConversationRunState => (st === "failed" ? "failed" : st === "cancelled" ? "RUN_STATE_CANCELLING" : "RUN_STATE_IDLE");

function patchAt<T extends object>(items: T[], idx: number, patch: Partial<T>): T[] {
  const cur = items[idx] as Record<string, unknown>;
  if (!Object.entries(patch).some(([k, v]) => cur[k] !== v)) return items;
  const next = [...items];
  next[idx] = { ...items[idx], ...patch };
  return next;
}

/** Shared status transition resolver for both TaskNode and RunStep incremental event patches. */
function resolveEventTransition(ev: AuditEvent, curStatus: TaskStatus, p: Record<string, unknown>): { status: TaskStatus; clearAgent?: boolean; assignAgent?: string | null } | null {
  switch (ev.event_type) {
    case "task.handoff": case "run.step_completed": case "task.completed":
      return { status: parseTaskStatus(p.status) ?? parseTaskStatus(p.task_status) ?? "done" };
    case "approval.requested":
      return readStr(p.kind) === "task_completion" ? { status: "in_review" } : null;
    case "approval.resolved": {
      const explicit = parseTaskStatus(p.task_status);
      if (!explicit && readStr(p.kind) !== "task_completion") return null;
      const status: TaskStatus = explicit ?? (p.action === "continue_with_supplement" ? "ready" : readStr(p.status) === "rejected" ? "blocked" : "done");
      return { status, clearAgent: status !== "done" };
    }
    case "task.claimed":
      return { status: "claimed", assignAgent: ev.agent_id ?? readStr(p.agent_id) ?? null };
    case "task.progress":
      return (p.transitioned_to_running === true || p.status === "running") && (curStatus === "claimed" || curStatus === "ready") ? { status: "running" } : null;
    case "task.updated": {
      const status = parseTaskStatus(p.status);
      return status ? { status, clearAgent: status === "backlog" || status === "ready" || status === "blocked" || status === "cancelled" } : null;
    }
    case "task.failed": return { status: "failed", clearAgent: true };
    case "task.released": case "run.step_recovered": return { status: parseTaskStatus(p.status) ?? "ready", clearAgent: true };
    case "run.step_stalled": return { status: "ready", clearAgent: true };
    default: return null;
  }
}

export function applyAuditEventToTasks(tasks: TaskNode[], ev: AuditEvent): TaskNode[] {
  const p = (ev.payload ?? {}) as Record<string, unknown>;
  const taskId =
    ev.event_type === "dialogue.context_appended" || ev.event_type === "dialogue.task_adjusted"
      ? readStr(p.target_task_id) ?? readStr(p.target_next_task_id) ?? readStr(p.next_task_id) ?? ev.task_id ?? readStr(p.task_id)
      : ev.task_id ?? readStr(p.task_id);
  const idx = taskId ? tasks.findIndex((t) => t.id === taskId) : -1;
  if (idx === -1) return tasks;
  const cur = tasks[idx];

  if (ev.event_type === "task.schedule_updated") {
    if (p.schedule === null) {
      const nextMeta = { ...(cur.metadata ?? {}) };
      delete nextMeta.schedule;
      return patchAt(tasks, idx, { metadata: nextMeta, updated_at: ev.created_at });
    }
    if (isScheduleConfigLike(p.schedule)) {
      return patchAt(tasks, idx, { metadata: { ...(cur.metadata ?? {}), schedule: p.schedule }, updated_at: ev.created_at });
    }
    return tasks;
  }
  if (ev.event_type === "task.schedule_triggered" || ev.event_type === "task.schedule_skipped" || ev.event_type === "task.schedule_failed") {
    const existing = isScheduleConfigLike(cur.metadata?.schedule) ? cur.metadata.schedule : null;
    const incoming = isScheduleConfigLike(p.schedule) ? p.schedule : null;
    if (!existing && !incoming) return tasks;
    const base: TaskScheduleConfig = incoming ?? existing!;
    const nextSchedule: TaskScheduleConfig = {
      ...base,
      last_status:
        ev.event_type === "task.schedule_triggered"
          ? "triggered"
          : ev.event_type === "task.schedule_skipped"
            ? "skipped_busy"
            : "failed",
      last_run_at: readStr(p.last_run_at) ?? (ev.event_type === "task.schedule_triggered" ? ev.created_at : base.last_run_at ?? null),
      last_run_id: ev.run_id ?? readStr(p.run_id) ?? base.last_run_id ?? null,
      next_run_at: readStr(p.next_run_at) ?? base.next_run_at ?? null,
      last_error:
        ev.event_type === "task.schedule_failed"
          ? readStr(p.error) ?? readStr(p.reason) ?? base.last_error ?? null
          : ev.event_type === "task.schedule_triggered"
            ? null
            : base.last_error ?? null,
      run_count:
        typeof p.run_count === "number"
          ? p.run_count
          : ev.event_type === "task.schedule_triggered" && !incoming
            ? (base.run_count ?? 0) + 1
            : base.run_count ?? 0,
    };
    return patchAt(tasks, idx, { metadata: { ...(cur.metadata ?? {}), schedule: nextSchedule }, updated_at: ev.created_at });
  }
  if (ev.event_type === "dialogue.clarification_replied") {
    const dlg = parseDialogueEventSummary(ev);
    if (!dlg) return tasks;
    const curRounds = typeof cur.metadata?.dialogue_clarification_rounds === "number" ? cur.metadata.dialogue_clarification_rounds : 0;
    const nextRounds = typeof dlg.clarification_round === "number" ? Math.max(dlg.clarification_round, curRounds) : curRounds + 1;
    return patchAt(tasks, idx, {
      metadata: { ...(cur.metadata ?? {}), ...(dlg.conversation_id ? { single_window_conversation_id: dlg.conversation_id } : {}), dialogue_clarification_rounds: nextRounds },
      updated_at: ev.created_at,
    });
  }
  if (ev.event_type === "dialogue.context_appended") {
    const dlg = parseDialogueEventSummary(ev);
    if (!dlg) return tasks;
    const incomingNotes = parseDialogueEventNotes(
      ev,
      dlg,
      cur.id,
      cur.metadata?.single_window_conversation_id ?? null
    );
    if (incomingNotes.length === 0) return tasks;
    return patchAt(tasks, idx, {
      metadata: {
        ...(cur.metadata ?? {}),
        ...(dlg.conversation_id ? { single_window_conversation_id: dlg.conversation_id } : {}),
        incremental_dialogue_notes: mergeIncrementalDialogueNotes(parseTaskIncrementalDialogueNotes(cur.metadata), incomingNotes),
      },
      updated_at: ev.created_at,
    });
  }
  if (ev.event_type === "dialogue.task_adjusted") {
    const dlg = parseDialogueEventSummary(ev);
    if (!dlg) return tasks;
    const nextTitle = readStr(p.adjusted_title) ?? readStr(p.new_title);
    const nextDesc =
      typeof p.adjusted_description === "string" ? p.adjusted_description
      : typeof p.new_description === "string" ? p.new_description
      : typeof p.after_description === "string" ? p.after_description
      : typeof p.description === "string" ? p.description
      : undefined;
    const originalDesc =
      (typeof cur.metadata?.original_description === "string" && cur.metadata.original_description.trim().length > 0 ? cur.metadata.original_description : undefined)
      ?? dlg.previous_description ?? cur.description;
    const rec: DialogueAdjustmentRecord = {
      id: ev.id, source_task_id: dlg.source_task_id, source_task_title: readStr(p.source_task_title) ?? null, target_task_id: cur.id,
      conversation_id: dlg.conversation_id ?? cur.metadata?.single_window_conversation_id ?? null,
      previous_title: readStr(p.previous_title) ?? readStr(p.original_title) ?? (nextTitle ? cur.title : null), adjusted_title: nextTitle ?? null,
      previous_description: dlg.previous_description ?? cur.description, adjusted_description: nextDesc ?? dlg.adjusted_description ?? null,
      original_description: originalDesc, new_description: nextDesc ?? dlg.adjusted_description ?? null,
      reason: dlg.reason, rationale: dlg.reason, summary: dlg.summary, adjusted_fields: readDialogueStringList(p.adjusted_fields), created_at: ev.created_at, actor: ev.actor,
    };
    return patchAt(tasks, idx, {
      ...(nextTitle ? { title: nextTitle } : {}),
      ...(nextDesc !== undefined ? { description: nextDesc } : {}),
      metadata: {
        ...(cur.metadata ?? {}),
        ...(dlg.conversation_id ? { single_window_conversation_id: dlg.conversation_id } : {}),
        original_description: originalDesc,
        dialogue_adjustments: mergeDialogueAdjustments(parseTaskDialogueAdjustments(cur.metadata), [rec]),
      },
      updated_at: ev.created_at,
    });
  }

  const tr = resolveEventTransition(ev, cur.status, p);

  if (ev.event_type === "task.updated") {
    const nextTitle = readStr(p.title), nextDesc = typeof p.description === "string" ? p.description : undefined;
    if (!tr && !nextTitle && nextDesc === undefined) return tasks;
    const status = tr?.status ?? cur.status;
    return patchAt(tasks, idx, {
      title: nextTitle ?? cur.title, ...(nextDesc !== undefined ? { description: nextDesc } : {}),
      status, kanban_column: status, assigned_agent_id: tr?.clearAgent ? null : cur.assigned_agent_id, updated_at: ev.created_at,
    });
  }
  if (!tr) return tasks;
  return patchAt(tasks, idx, {
    status: tr.status, kanban_column: tr.status, updated_at: ev.created_at,
    assigned_agent_id: tr.clearAgent ? null : tr.assignAgent !== undefined ? (tr.assignAgent ?? cur.assigned_agent_id ?? null) : cur.assigned_agent_id,
  });
}

export function applyAuditEventToRunSteps(steps: RunStep[], ev: AuditEvent, activeRunId: string | null): RunStep[] {
  const p = (ev.payload ?? {}) as Record<string, unknown>;
  const taskId = ev.task_id ?? readStr(p.task_id);
  if (!taskId || (activeRunId && ev.run_id && ev.run_id !== activeRunId)) return steps;
  const idx = steps.findIndex((s) => s.task_id === taskId && (!ev.run_id || s.run_id === ev.run_id));
  if (idx === -1) return steps;
  const cur = steps[idx], tr = resolveEventTransition(ev, cur.status, p);
  if (!tr) return steps;

  const extra: Partial<RunStep> = {};
  if (ev.event_type === "task.handoff" || ev.event_type === "run.step_completed" || ev.event_type === "task.completed") {
    extra.handoff_summary = readStr(p.handoff_summary) ?? cur.handoff_summary;
    extra.diff_summary = readStr(p.diff_summary) ?? cur.diff_summary;
    extra.finished_at = tr.status === "done" ? ev.created_at : cur.finished_at;
  } else if (ev.event_type === "approval.resolved") {
    extra.agent_id = tr.status === "done" ? cur.agent_id : null;
    extra.finished_at = tr.status === "done" ? ev.created_at : null;
  } else if (ev.event_type === "task.claimed") {
    extra.agent_id = tr.assignAgent ?? cur.agent_id;
  } else if (ev.event_type === "task.progress") {
    extra.started_at = cur.started_at ?? ev.created_at;
  } else if (ev.event_type === "task.updated") {
    extra.finished_at = tr.status === "done" || tr.status === "cancelled" ? cur.finished_at ?? ev.created_at : cur.finished_at;
  } else if (ev.event_type === "task.failed") {
    extra.error_message = readStr(p.reason) ?? readStr(p.error) ?? cur.error_message;
    extra.finished_at = ev.created_at;
  } else if (ev.event_type === "task.released" || ev.event_type === "run.step_recovered" || ev.event_type === "run.step_stalled") {
    extra.agent_id = null; extra.finished_at = null;
    if (ev.event_type === "run.step_stalled") extra.error_message = readStr(p.reason) ?? cur.error_message;
  }
  return patchAt(steps, idx, { status: tr.status, ...extra });
}

export function reconcileTaskActivity(
  act: TaskLiveActivity, taskById: Map<string, Pick<TaskNode, "id" | "status">>,
  runById: Map<string, Pick<WorkflowRun, "id" | "status">>, decomposingTaskIds: Record<string, boolean>
): TaskLiveActivity {
  const task = taskById.get(act.taskId), isStepExec = act.phase === "executing" || act.phase === "optimizing";
  if (!act.active) {
    return isStepExec && (act.conversationState === "failed" || Boolean(act.error)) && task && task.status !== "failed"
      ? { ...act, conversationState: task.status === "cancelled" ? "RUN_STATE_CANCELLING" : "RUN_STATE_IDLE", error: undefined } : act;
  }
  if (act.phase === "decomposing" && decomposingTaskIds[act.taskId]) return act;

  if (act.runId) {
    const r = runById.get(act.runId);
    if (r && (r.status === "completed" || r.status === "failed" || r.status === "cancelled" || r.status === "paused")) {
      const nextState: ConversationRunState =
        task?.status === "done" ? "RUN_STATE_IDLE" : task?.status === "failed" ? "failed" :
        r.status === "cancelled" || task?.status === "cancelled" ? "RUN_STATE_CANCELLING" :
        (r.status === "failed" && !task && isStepExec) || (act.phase === "merging" && (act.mergeStatus === "failed" || act.mergeStatus === "escalated")) ? "failed" : "RUN_STATE_IDLE";
      return { ...act, active: false, conversationState: nextState, error: nextState === "failed" ? act.error : undefined };
    }
  }

  const isTerminal = task && (task.status === "done" || task.status === "cancelled" || task.status === "failed");
  if (act.phase === "decomposing" && isTerminal) return { ...act, active: false, conversationState: task.status === "failed" ? "failed" : "RUN_STATE_IDLE" };
  if (act.phase === "merging" && isTerminal) {
    const nextState = statusToConv(task.status);
    const mergeStatus = task.status === "done" ? (act.mergeStatus === "failed" || act.mergeStatus === "escalated" ? act.mergeStatus : "merged") : act.mergeStatus;
    return { ...act, active: false, mergeStatus, conversationState: nextState, error: nextState === "failed" ? act.error : undefined };
  }
  if (isStepExec && task && task.status !== "claimed" && task.status !== "running") {
    return { ...act, active: false, conversationState: statusToConv(task.status), error: task.status === "failed" ? act.error : undefined };
  }
  return act;
}

export function deriveTaskActivities(
  auditEvents: AuditEvent[], decomposingTaskIds: Record<string, boolean>,
  tasks: Array<Pick<TaskNode, "id" | "status"> & { parent_task_id?: string | null; metadata?: TaskMetadata }>,
  runs: Array<Pick<WorkflowRun, "id" | "status"> & { execution_mode?: ExecutionMode; single_window_conversation_id?: string | null }>,
  worktreeConflicts: WorktreeMergeConflict[] = []
): DerivedTaskActivities {
  const map: Record<string, TaskLiveActivity> = {}, runMap: Record<string, TaskLiveActivity> = {};
  const singleWindowConversationByRunId: Record<string, string> = {};
  const runExecutionModeById = new Map<string, ExecutionMode>();
  for (const r of runs) {
    if (r.execution_mode) runExecutionModeById.set(r.id, normalizeExecutionMode(r.execution_mode));
    if (typeof r.single_window_conversation_id === "string" && r.single_window_conversation_id.trim()) singleWindowConversationByRunId[r.id] = r.single_window_conversation_id.trim();
  }
  const taskById = new Map(tasks.map((t) => [t.id, t])), childCount = new Map<string, number>();
  for (const t of tasks) if (t.status !== "cancelled" && t.parent_task_id) childCount.set(t.parent_task_id, (childCount.get(t.parent_task_id) ?? 0) + 1);
  const isParentTask = (tid: string) => (childCount.get(tid) ?? 0) > 0;

  const settleRun = (runId: string, createdAt: string, onlyPhase: TaskLiveActivity["phase"] | null, stateFor: (p: TaskLiveActivity["phase"]) => ConversationRunState) => {
    const prefix = `${runId}:`;
    for (const [target, byKey] of [[map, false], [runMap, true]] as const) {
      for (const [k, act] of Object.entries(target)) {
        if (act.active && (!onlyPhase || act.phase === onlyPhase) && (byKey ? k.startsWith(prefix) : act.runId === runId)) {
          target[k] = { ...act, active: false, conversationState: stateFor(act.phase), updatedAt: createdAt };
        }
      }
    }
  };
  const enrichSingleWin = (act: TaskLiveActivity, runId?: string | null): TaskLiveActivity => {
    const conv = runId ? singleWindowConversationByRunId[runId] : undefined;
    return conv && !act.singleWindowConversationId && runExecutionModeById.get(runId!) === "sequential_single_window"
      ? { ...act, singleWindowMode: true, singleWindowConversationId: conv, conversationId: act.conversationId ?? conv, sharedConversation: true }
      : act;
  };
  const applyBoth = (tid: string, ev: AuditEvent, isParent: boolean, targetTaskId?: string, enrich = false) => {
    const opts = { isParentTask: isParent, targetTaskId, fallbackTotalChildCount: childCount.get(tid) };
    const nextAct = applyAuditEventToActivity(map[tid], ev, opts);
    if (nextAct) map[tid] = enrich ? enrichSingleWin(nextAct, ev.run_id) : nextAct;
    if (ev.run_id) {
      const k = `${ev.run_id}:${tid}`, rAct = applyAuditEventToActivity(runMap[k], ev, opts);
      if (rAct) runMap[k] = enrich ? enrichSingleWin(rAct, ev.run_id) : rAct;
    }
  };

  for (const ev of [...auditEvents].sort((a, b) => a.seq - b.seq)) {
    const p = (ev.payload ?? {}) as Record<string, unknown>;
    if (ev.run_id) {
      if (ev.event_type === "run.started" && p.execution_mode !== undefined) runExecutionModeById.set(ev.run_id, normalizeExecutionMode(p.execution_mode));
      else if (ev.event_type === "run.execution_mode_changed") runExecutionModeById.set(ev.run_id, normalizeExecutionMode(p.execution_mode));
      const evSwConv = readStr(p.single_window_conversation_id) ?? (runExecutionModeById.get(ev.run_id) === "sequential_single_window" ? readStr(p.conversation_id) : undefined);
      if (evSwConv) singleWindowConversationByRunId[ev.run_id] = evSwConv;
    }
    if (ev.event_type === "run.decomposing_completed" && ev.run_id) { settleRun(ev.run_id, ev.created_at, "decomposing", () => "RUN_STATE_IDLE"); continue; }
    if ((ev.event_type === "run.cancelled" || ev.event_type === "run.failed" || ev.event_type === "run.completed") && ev.run_id) {
      settleRun(ev.run_id, ev.created_at, null, (phase) => ev.event_type === "run.cancelled" ? "RUN_STATE_CANCELLING" : ev.event_type === "run.failed" && (phase === "executing" || phase === "optimizing") ? "failed" : "RUN_STATE_IDLE");
      continue;
    }
    const dialogueTargetId = ev.event_type === "dialogue.context_appended" || ev.event_type === "dialogue.task_adjusted" ? readStr(p.target_task_id) ?? readStr(p.target_next_task_id) ?? readStr(p.next_task_id) : undefined;
    const primaryTaskId = dialogueTargetId ?? ev.task_id ?? readStr(p.task_id);
    if (primaryTaskId) applyBoth(primaryTaskId, ev, isParentTask(primaryTaskId), primaryTaskId, true);
    if (WORKTREE_MERGE_EVENTS.has(ev.event_type)) {
      const childId = ev.task_id ?? readStr(p.incoming_task_id);
      const parentId = readStr(p.parent_task_id) ?? (childId ? taskById.get(childId)?.parent_task_id ?? undefined : undefined);
      if (parentId && parentId !== ev.task_id) applyBoth(parentId, ev, true, parentId);
    }
  }

  const overlayConflict = (target: Record<string, TaskLiveActivity>, key: string, tid: string, c: WorktreeMergeConflict, isParent: boolean) => {
    if (c.status !== "resolving" && c.status !== "escalated" && c.status !== "failed") return;
    const task = taskById.get(tid);
    if (task && (task.status === "done" || task.status === "cancelled")) return;
    const ex = target[key];
    if (ex?.phase === "optimizing" && ex.active) return;
    const prevIds = ex?.activeMergeTaskIds ?? [], isRes = c.status === "resolving";
    const activeIds = isRes ? (prevIds.includes(c.incoming_task_id) ? prevIds : [...prevIds, c.incoming_task_id]) : prevIds.filter((id) => id !== c.incoming_task_id);
    const errText = c.last_error ?? (c.status === "escalated" ? "Merge conflict escalated for human review" : c.status === "failed" ? "Worktree merge failed" : undefined);
    target[key] = {
      ...ex, taskId: tid, runId: c.run_id ?? ex?.runId, phase: "merging", active: isRes,
      stepRole: isParent ? "parent_rollup" : ex?.stepRole, mergeStatus: c.status === "resolving" ? "conflict_resolving" : c.status,
      mergedChildCount: ex?.mergedChildCount, totalChildCount: ex?.totalChildCount ?? childCount.get(tid),
      activeMergeTaskIds: activeIds.length ? activeIds : undefined, conflictedFiles: c.conflicted_files.length ? c.conflicted_files : ex?.conflictedFiles,
      conversationState: isRes ? "RUN_STATE_RUNNING" : "failed",
      message: errText ?? (c.conflicted_files.length ? `Resolving merge conflict: ${c.conflicted_files.join(", ")}` : "Resolving worktree merge conflict"),
      error: isRes ? undefined : errText, updatedAt: c.updated_at ?? ex?.updatedAt,
    };
  };

  for (const c of worktreeConflicts) {
    overlayConflict(map, c.incoming_task_id, c.incoming_task_id, c, false);
    if (c.run_id) overlayConflict(runMap, `${c.run_id}:${c.incoming_task_id}`, c.incoming_task_id, c, false);
    const pid = taskById.get(c.incoming_task_id)?.parent_task_id;
    if (pid && pid !== c.incoming_task_id) {
      overlayConflict(map, pid, pid, c, true);
      if (c.run_id) overlayConflict(runMap, `${c.run_id}:${pid}`, pid, c, true);
    }
  }
  for (const [taskId, active] of Object.entries(decomposingTaskIds)) {
    if (!active) continue;
    const ex = map[taskId];
    if (!ex || !ex.active || ex.phase !== "decomposing") {
      map[taskId] = { ...ex, taskId, runId: undefined, phase: "decomposing", active: true, conversationState: ex?.conversationState === "RUN_STATE_RUNNING" ? "RUN_STATE_RUNNING" : "starting", error: undefined, updatedAt: ex?.updatedAt ?? new Date().toISOString() };
    }
  }

  // Hydrate persistent single-window conversation & dialogue triage metadata from TaskNode.metadata
  // so page reloads / truncated audit tails retain shared session, notes, and adjustment badges.
  for (const t of tasks) {
    const meta = t.metadata;
    if (!meta) continue;
    const metaConvId = readStr(meta.single_window_conversation_id);
    const metaNotes = parseTaskIncrementalDialogueNotes(meta);
    const metaAdjustments = parseTaskDialogueAdjustments(meta);
    const metaRounds = typeof meta.dialogue_clarification_rounds === "number" && meta.dialogue_clarification_rounds > 0
      ? meta.dialogue_clarification_rounds
      : undefined;
    if (!metaConvId && metaNotes.length === 0 && metaAdjustments.length === 0 && !metaRounds) {
      continue;
    }
    const existing = map[t.id];
    const mergedNotes = mergeIncrementalDialogueNotes(metaNotes, existing?.dialogueIncrementalNotes);
    const mergedAdj = mergeDialogueAdjustments(metaAdjustments, existing?.dialogueAdjustments);
    const mergedRounds = Math.max(metaRounds ?? 0, existing?.dialogueClarificationRounds ?? 0) || undefined;
    const convId = existing?.singleWindowConversationId ?? existing?.conversationId ?? metaConvId;
    if (existing) {
      map[t.id] = {
        ...existing,
        conversationId: existing.conversationId ?? convId,
        singleWindowMode: existing.singleWindowMode ?? Boolean(metaConvId),
        singleWindowConversationId: existing.singleWindowConversationId ?? metaConvId,
        sharedConversation: existing.sharedConversation ?? Boolean(metaConvId),
        dialogueIncrementalNotes: mergedNotes.length > 0 ? mergedNotes : existing.dialogueIncrementalNotes,
        dialogueAdjustments: mergedAdj.length > 0 ? mergedAdj : existing.dialogueAdjustments,
        dialogueClarificationRounds: mergedRounds,
      };
    } else {
      map[t.id] = {
        taskId: t.id,
        phase: isParentTask(t.id) ? "optimizing" : "executing",
        active: t.status === "running" || t.status === "claimed",
        conversationId: convId,
        conversationState:
          t.status === "running" || t.status === "claimed"
            ? "RUN_STATE_RUNNING"
            : t.status === "failed"
            ? "failed"
            : "RUN_STATE_IDLE",
        sharedConversation: Boolean(metaConvId),
        singleWindowMode: Boolean(metaConvId),
        singleWindowConversationId: metaConvId,
        dialogueIncrementalNotes: mergedNotes.length > 0 ? mergedNotes : undefined,
        dialogueAdjustments: mergedAdj.length > 0 ? mergedAdj : undefined,
        dialogueClarificationRounds: mergedRounds,
      };
    }
  }

  const runById = new Map(runs.map((r) => [r.id, r]));
  for (const [tid, act] of Object.entries(map)) map[tid] = reconcileTaskActivity(act, taskById, runById, decomposingTaskIds);
  for (const [key, act] of Object.entries(runMap)) runMap[key] = reconcileTaskActivity(act, taskById, runById, decomposingTaskIds);
  return { taskActivityById: map, runTaskActivityByKey: runMap, singleWindowConversationByRunId };
}

export const sumRecoveryReportActions = (report: Record<string, number> | null | undefined): number =>
  report ? RECOVERY_KEYS.reduce((sum, k) => sum + (report[k] ?? 0), 0) : 0;

export function applyOfflineResumeRunState(
  runId: string, runs: WorkflowRun[], runSteps: RunStep[], tasks: TaskNode[]
): { runs: WorkflowRun[]; runSteps: RunStep[]; tasks: TaskNode[] } {
  const targetRun = runs.find((r) => r.id === runId), targetSteps = runSteps.filter((s) => s.run_id === runId);
  const planned = Array.isArray(targetRun?.compiled_plan?.tasks) ? targetRun.compiled_plan.tasks : [];
  const plannedById = new Map(planned.map((pt) => [pt.task_id, pt]));
  const runTaskIds = new Set([...planned.map((pt) => pt.task_id), ...targetSteps.map((s) => s.task_id)]);
  const doneIds = new Set<string>([...targetSteps.filter((s) => s.status === "done").map((s) => s.task_id), ...tasks.filter((t) => t.status === "done").map((t) => t.id)]);
  const depsOk = (tid: string) => (plannedById.get(tid)?.depends_on_task_ids ?? []).every((dep) => doneIds.has(dep) || !runTaskIds.has(dep));

  const override = new Map<string, TaskStatus>();
  const nextRunSteps = runSteps.map((s) => {
    if (s.run_id !== runId || s.status === "done" || s.status === "in_review") return s;
    const status: TaskStatus = depsOk(s.task_id) ? "ready" : "blocked";
    override.set(s.task_id, status);
    return { ...s, status, agent_id: null, finished_at: null, error_message: null };
  });
  return {
    runs: runs.map((r) => (r.id === runId ? { ...r, status: "running" as const, finished_at: undefined } : r)),
    runSteps: nextRunSteps,
    tasks: tasks.map((t) => {
      const status = override.get(t.id);
      return !status || t.status === "done" || t.status === "in_review" || t.status === "cancelled" ? t : { ...t, status, kanban_column: status, assigned_agent_id: null };
    }),
  };
}

export interface OfflineExecutionModeResult {
  runs: WorkflowRun[];
  updatedRun: WorkflowRun;
  previousMode: ExecutionMode;
  nextMode: ExecutionMode;
}

/**
 * Pure offline-demo state transition for updating a run's execution mode
 * (`sequential_single_window` <-> `parallel`). Throws on missing or terminal runs.
 */
export function applyOfflineUpdateRunExecutionMode(
  runId: string,
  executionMode: ExecutionMode,
  runs: WorkflowRun[]
): OfflineExecutionModeResult {
  const normalized = normalizeExecutionMode(executionMode);
  const targetRun = runs.find((r) => r.id === runId);
  if (!targetRun) {
    throw new Error(`Workflow run ${runId} not found`);
  }
  if (targetRun.status === "completed" || targetRun.status === "failed" || targetRun.status === "cancelled") {
    throw new Error("Cannot change execution mode on a finished run");
  }
  const previousMode = normalizeExecutionMode(targetRun.execution_mode);
  const updatedRun: WorkflowRun = { ...targetRun, execution_mode: normalized };
  const nextRuns = runs.map((r) => (r.id === runId ? updatedRun : r));
  return { runs: nextRuns, updatedRun, previousMode, nextMode: normalized };
}

/**
 * Pure offline-demo state transition for updating a workspace's default execution mode
 * and optionally syncing the active controllable workflow run.
 */
export function applyOfflineSetWorkspaceExecutionMode(
  workspaceId: string,
  executionMode: ExecutionMode,
  workspaces: Workspace[],
  runs: WorkflowRun[],
  options: { activeRunId?: string | null; syncActiveRun?: boolean; nowIso?: string } = {}
): {
  workspaces: Workspace[];
  runs: WorkflowRun[];
  syncedRunChange: OfflineExecutionModeResult | null;
} {
  const normalized = normalizeExecutionMode(executionMode);
  const nowIso = options.nowIso ?? new Date().toISOString();
  const nextWorkspaces = workspaces.map((w) =>
    w.id === workspaceId ? { ...w, default_execution_mode: normalized, updated_at: nowIso } : w
  );
  if (options.syncActiveRun === false) {
    return { workspaces: nextWorkspaces, runs, syncedRunChange: null };
  }
  const isControllable = (st: string) => st === "running" || st === "waiting_approval" || st === "paused";
  const currentRun = options.activeRunId ? runs.find((r) => r.id === options.activeRunId && r.workspace_id === workspaceId) ?? null : null;
  const targetRun =
    currentRun && isControllable(currentRun.status)
      ? currentRun
      : runs.find((r) => r.workspace_id === workspaceId && isControllable(r.status)) ?? null;
  if (!targetRun || normalizeExecutionMode(targetRun.execution_mode) === normalized) {
    return { workspaces: nextWorkspaces, runs, syncedRunChange: null };
  }
  const syncedRunChange = applyOfflineUpdateRunExecutionMode(targetRun.id, normalized, runs);
  return { workspaces: nextWorkspaces, runs: syncedRunChange.runs, syncedRunChange };
}
