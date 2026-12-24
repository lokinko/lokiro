import type {
  AuditEvent,
  ConversationRunState,
  DialogueAdjustmentRecord,
  ExecutionMode,
  IncrementalDialogueNote,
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

function parseTaskStatus(v: unknown): TaskStatus | undefined {
  const s = readStr(v);
  if (s && VALID_TASK_STATUSES.has(s as TaskStatus)) { return s as TaskStatus; }
  return undefined;
}

const WORKTREE_MERGE_EVENT_TYPES = new Set(["worktree.merge_started", "worktree.merged", "worktree.merge_conflict", "worktree.conflict_party_responded", "worktree.merge_conflict_resolved", "worktree.merge_conflict_escalated", "worktree.merge_failed"]);

/**
 * Pure incremental task state patcher applied immediately on incoming WebSocket audit events
 * so completed/in_review/running/unlocked nodes synchronize in the DAG without waiting for
 * debounced REST polling.
 */
export function applyAuditEventToTasks(tasks: TaskNode[], ev: AuditEvent): TaskNode[] {
  const payload = (ev.payload ?? {}) as Record<string, unknown>;
  const targetTaskId =
    ev.event_type === "dialogue.context_appended" || ev.event_type === "dialogue.task_adjusted"
      ? readStr(payload.target_task_id) ?? readStr(payload.next_task_id) ?? ev.task_id ?? readStr(payload.task_id)
      : ev.task_id ?? readStr(payload.task_id);
  const taskId = targetTaskId;
  if (!taskId) return tasks;

  const idx = tasks.findIndex((t) => t.id === taskId);
  if (idx === -1) return tasks;
  const cur = tasks[idx];

  const patchTask = (patch: Partial<TaskNode>): TaskNode[] => {
    let changed = false;
    for (const [k, v] of Object.entries(patch)) { if ((cur as unknown as Record<string, unknown>)[k] !== v) { changed = true; break; } }
    if (!changed) return tasks;
    const next = [...tasks];
    next[idx] = { ...cur, ...patch };
    return next;
  };

  switch (ev.event_type) {
    case "task.handoff": case "run.step_completed":
    case "task.completed": {
      const nextStatus = parseTaskStatus(payload.status) ?? parseTaskStatus(payload.task_status) ?? "done";
      return patchTask({ status: nextStatus, kanban_column: nextStatus, updated_at: ev.created_at });
    }
    case "approval.requested": {
      if (readStr(payload.kind) === "task_completion") { return patchTask({ status: "in_review", kanban_column: "in_review", updated_at: ev.created_at }); }
      return tasks;
    }
    case "approval.resolved": {
      const explicitStatus = parseTaskStatus(payload.task_status);
      const kind = readStr(payload.kind);
      if (!explicitStatus && kind !== "task_completion") return tasks;
      const decision = readStr(payload.status);
      const isSupplement = payload.action === "continue_with_supplement";
      const resolvedStatus: TaskStatus = explicitStatus ?? (isSupplement ? "ready" : decision === "rejected" ? "blocked" : "done");
      return patchTask({ status: resolvedStatus, kanban_column: resolvedStatus, assigned_agent_id: resolvedStatus === "done" ? cur.assigned_agent_id : null, updated_at: ev.created_at });
    }
    case "task.claimed": {
      const assignedAgentId = ev.agent_id ?? readStr(payload.agent_id) ?? cur.assigned_agent_id ?? null;
      return patchTask({ status: "claimed", kanban_column: "claimed", assigned_agent_id: assignedAgentId, updated_at: ev.created_at });
    }
    case "task.progress": {
      const transitioned = payload.transitioned_to_running === true || payload.status === "running";
      if (!transitioned) return tasks;
      if (cur.status !== "claimed" && cur.status !== "ready") return tasks;
      return patchTask({ status: "running", kanban_column: "running", updated_at: ev.created_at });
    }
    case "task.updated": {
      const nextStatus = parseTaskStatus(payload.status);
      const nextTitle = readStr(payload.title);
      const nextDescription = typeof payload.description === "string" ? payload.description : undefined;
      if (!nextStatus && !nextTitle && nextDescription === undefined) return tasks;
      const status = nextStatus ?? cur.status;
      const clearAgent = status === "backlog" ||
        status === "ready" ||
        status === "blocked" ||
        status === "cancelled";
      return patchTask({
        title: nextTitle ?? cur.title, ...(nextDescription !== undefined ? { description: nextDescription } : {}), status, kanban_column: status, assigned_agent_id: clearAgent ? null : cur.assigned_agent_id, updated_at: ev.created_at,
      });
    }
    case "task.failed": { return patchTask({ status: "failed", kanban_column: "failed", assigned_agent_id: null, updated_at: ev.created_at }); }
    case "task.released":
    case "run.step_recovered": {
      const nextStatus = parseTaskStatus(payload.status) ?? "ready";
      return patchTask({ status: nextStatus, kanban_column: nextStatus, assigned_agent_id: null, updated_at: ev.created_at });
    }
    case "run.step_stalled": {
      return patchTask({ status: "ready", kanban_column: "ready", assigned_agent_id: null, updated_at: ev.created_at });
    }
    case "task.schedule_updated": {
      if (payload.schedule === null) {
        const nextMeta = { ...(cur.metadata ?? {}) };
        delete nextMeta.schedule;
        return patchTask({ metadata: nextMeta, updated_at: ev.created_at });
      }
      if (isScheduleConfigLike(payload.schedule)) {
        return patchTask({
          metadata: { ...(cur.metadata ?? {}), schedule: payload.schedule },
          updated_at: ev.created_at,
        });
      }
      return tasks;
    }
    case "task.schedule_triggered":
    case "task.schedule_skipped":
    case "task.schedule_failed": {
      const existing = isScheduleConfigLike(cur.metadata?.schedule) ? cur.metadata.schedule : null;
      const incoming = isScheduleConfigLike(payload.schedule) ? payload.schedule : null;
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
        last_run_at: readStr(payload.last_run_at) ?? (ev.event_type === "task.schedule_triggered" ? ev.created_at : base.last_run_at ?? null),
        last_run_id: ev.run_id ?? readStr(payload.run_id) ?? base.last_run_id ?? null,
        next_run_at: readStr(payload.next_run_at) ?? base.next_run_at ?? null,
        last_error:
          ev.event_type === "task.schedule_failed"
            ? readStr(payload.error) ?? readStr(payload.reason) ?? base.last_error ?? null
            : ev.event_type === "task.schedule_triggered"
              ? null
              : base.last_error ?? null,
        run_count:
          typeof payload.run_count === "number"
            ? payload.run_count
            : ev.event_type === "task.schedule_triggered" && !incoming
              ? (base.run_count ?? 0) + 1
              : base.run_count ?? 0,
      };
      return patchTask({
        metadata: { ...(cur.metadata ?? {}), schedule: nextSchedule },
        updated_at: ev.created_at,
      });
    }
    case "dialogue.clarification_replied": {
      const dlg = parseDialogueEventSummary(ev);
      if (!dlg) return tasks;
      const curRounds = typeof cur.metadata?.dialogue_clarification_rounds === "number" ? cur.metadata.dialogue_clarification_rounds : 0;
      const nextRounds =
        typeof dlg.clarification_round === "number"
          ? Math.max(dlg.clarification_round, curRounds)
          : curRounds + 1;
      return patchTask({
        metadata: {
          ...(cur.metadata ?? {}),
          ...(dlg.conversation_id ? { single_window_conversation_id: dlg.conversation_id } : {}),
          dialogue_clarification_rounds: nextRounds,
        },
        updated_at: ev.created_at,
      });
    }
    case "dialogue.context_appended": {
      const dlg = parseDialogueEventSummary(ev);
      if (!dlg) return tasks;
      const content = dlg.note ?? dlg.summary ?? dlg.reason ?? "";
      if (!content) return tasks;
      const existingNotes = parseTaskIncrementalDialogueNotes(cur.metadata);
      const note: IncrementalDialogueNote = {
        id: ev.id,
        source_task_id: dlg.source_task_id,
        source_task_title: readStr(payload.source_task_title) ?? null,
        target_task_id: cur.id,
        conversation_id: dlg.conversation_id ?? cur.metadata?.single_window_conversation_id ?? null,
        content,
        reason: dlg.reason,
        summary: dlg.summary,
        questions: dlg.questions,
        created_at: ev.created_at,
        actor: ev.actor,
      };
      const mergedNotes = mergeIncrementalDialogueNotes(existingNotes, [note]);
      return patchTask({
        metadata: {
          ...(cur.metadata ?? {}),
          ...(dlg.conversation_id ? { single_window_conversation_id: dlg.conversation_id } : {}),
          incremental_dialogue_notes: mergedNotes,
        },
        updated_at: ev.created_at,
      });
    }
    case "dialogue.task_adjusted": {
      const dlg = parseDialogueEventSummary(ev);
      if (!dlg) return tasks;
      const nextTitle = readStr(payload.adjusted_title) ?? readStr(payload.new_title);
      const nextDesc =
        typeof payload.adjusted_description === "string"
          ? payload.adjusted_description
          : typeof payload.new_description === "string"
          ? payload.new_description
          : typeof payload.after_description === "string"
          ? payload.after_description
          : typeof payload.description === "string"
          ? payload.description
          : undefined;
      const originalDesc =
        (typeof cur.metadata?.original_description === "string" && cur.metadata.original_description.trim().length > 0
          ? cur.metadata.original_description
          : undefined) ??
        dlg.previous_description ??
        cur.description;
      const existingAdj = parseTaskDialogueAdjustments(cur.metadata);
      const rec: DialogueAdjustmentRecord = {
        id: ev.id,
        source_task_id: dlg.source_task_id,
        source_task_title: readStr(payload.source_task_title) ?? null,
        target_task_id: cur.id,
        conversation_id: dlg.conversation_id ?? cur.metadata?.single_window_conversation_id ?? null,
        previous_title: readStr(payload.previous_title) ?? readStr(payload.original_title) ?? (nextTitle ? cur.title : null),
        adjusted_title: nextTitle ?? null,
        previous_description: dlg.previous_description ?? cur.description,
        adjusted_description: nextDesc ?? dlg.adjusted_description ?? null,
        original_description: originalDesc,
        new_description: nextDesc ?? dlg.adjusted_description ?? null,
        reason: dlg.reason,
        rationale: dlg.reason,
        summary: dlg.summary,
        adjusted_fields: readDialogueStringList(payload.adjusted_fields),
        created_at: ev.created_at,
        actor: ev.actor,
      };
      const mergedAdj = mergeDialogueAdjustments(existingAdj, [rec]);
      return patchTask({
        ...(nextTitle ? { title: nextTitle } : {}),
        ...(nextDesc !== undefined ? { description: nextDesc } : {}),
        metadata: {
          ...(cur.metadata ?? {}),
          ...(dlg.conversation_id ? { single_window_conversation_id: dlg.conversation_id } : {}),
          original_description: originalDesc,
          dialogue_adjustments: mergedAdj,
        },
        updated_at: ev.created_at,
      });
    }
    default: return tasks;
  }
}

/**
 * Pure incremental run step patcher applied immediately on incoming WebSocket audit events.
 */
export function applyAuditEventToRunSteps(steps: RunStep[], ev: AuditEvent, activeRunId: string | null): RunStep[] {
  const payload = (ev.payload ?? {}) as Record<string, unknown>;
  const taskId = ev.task_id ?? readStr(payload.task_id);
  if (!taskId) return steps;
  if (activeRunId && ev.run_id && ev.run_id !== activeRunId) return steps;

  const idx = steps.findIndex((s) => s.task_id === taskId && (!ev.run_id || s.run_id === ev.run_id));
  if (idx === -1) return steps;
  const cur = steps[idx];

  const patchStep = (patch: Partial<RunStep>): RunStep[] => {
    let changed = false;
    for (const [k, v] of Object.entries(patch)) { if ((cur as unknown as Record<string, unknown>)[k] !== v) { changed = true; break; } }
    if (!changed) return steps;
    const next = [...steps];
    next[idx] = { ...cur, ...patch };
    return next;
  };

  switch (ev.event_type) {
    case "task.handoff": case "run.step_completed":
    case "task.completed": {
      const nextStatus = parseTaskStatus(payload.status) ?? parseTaskStatus(payload.task_status) ?? "done";
      return patchStep({ status: nextStatus, handoff_summary: readStr(payload.handoff_summary) ?? cur.handoff_summary, diff_summary: readStr(payload.diff_summary) ?? cur.diff_summary, finished_at: nextStatus === "done" ? ev.created_at : cur.finished_at });
    }
    case "approval.requested": { if (readStr(payload.kind) === "task_completion") { return patchStep({ status: "in_review" }); } return steps; }
    case "approval.resolved": {
      const explicitStatus = parseTaskStatus(payload.task_status);
      const kind = readStr(payload.kind);
      if (!explicitStatus && kind !== "task_completion") return steps;
      const decision = readStr(payload.status);
      const isSupplement = payload.action === "continue_with_supplement";
      const resolvedStatus: TaskStatus = explicitStatus ?? (isSupplement ? "ready" : decision === "rejected" ? "blocked" : "done");
      return patchStep({ status: resolvedStatus, agent_id: resolvedStatus === "done" ? cur.agent_id : null, finished_at: resolvedStatus === "done" ? ev.created_at : null });
    }
    case "task.claimed": { return patchStep({ status: "claimed", agent_id: ev.agent_id ?? readStr(payload.agent_id) ?? cur.agent_id }); }
    case "task.progress": {
      const transitioned = payload.transitioned_to_running === true || payload.status === "running";
      if (!transitioned) return steps;
      if (cur.status !== "claimed" && cur.status !== "ready") return steps;
      return patchStep({ status: "running", started_at: cur.started_at ?? ev.created_at });
    }
    case "task.updated": {
      const nextStatus = parseTaskStatus(payload.status);
      if (!nextStatus) return steps;
      return patchStep({ status: nextStatus, finished_at: nextStatus === "done" || nextStatus === "cancelled" ? cur.finished_at ?? ev.created_at : cur.finished_at });
    }
    case "task.failed": {
      return patchStep({ status: "failed", error_message: readStr(payload.reason) ?? readStr(payload.error) ?? cur.error_message, finished_at: ev.created_at });
    }
    case "task.released":
    case "run.step_recovered": {
      const nextStatus = parseTaskStatus(payload.status) ?? "ready";
      return patchStep({ status: nextStatus, agent_id: null, finished_at: null });
    }
    case "run.step_stalled": {
      return patchStep({ status: "ready", agent_id: null, error_message: readStr(payload.reason) ?? cur.error_message, finished_at: null });
    }
    default: return steps;
  }
}

/**
 * Reconciles a derived `TaskLiveActivity` against authoritative task & run states so stale
 * "Executing / Optimizing / Merging / Decomposing" or falsely-failed sibling badges cannot
 * persist across terminal transitions, run failures, or page reloads.
 */
export function reconcileTaskActivity(
  act: TaskLiveActivity,
  taskById: Map<string, Pick<TaskNode, "id" | "status">>,
  runById: Map<string, Pick<WorkflowRun, "id" | "status">>,
  decomposingTaskIds: Record<string, boolean>
): TaskLiveActivity {
  const task = taskById.get(act.taskId);
  const isStepExecPhase = act.phase === "executing" || act.phase === "optimizing";

  if (!act.active) {
    if (isStepExecPhase && (act.conversationState === "failed" || Boolean(act.error)) && task && task.status !== "failed") {
      return { ...act, conversationState: task.status === "cancelled" ? "RUN_STATE_CANCELLING" : "RUN_STATE_IDLE", error: undefined };
    }
    return act;
  }

  if (act.phase === "decomposing" && decomposingTaskIds[act.taskId]) { return act; }

  if (act.runId) {
    const r = runById.get(act.runId);
    if (r && (r.status === "completed" || r.status === "failed" || r.status === "cancelled" || r.status === "paused")) {
      // Only label a task's conversation as "failed" if the task itself is failed (or unknown during execution).
      // Cleanly released/completed sibling tasks in a failed or cancelled run settle to IDLE.
      const nextConvState: ConversationRunState = task?.status === "done" ? "RUN_STATE_IDLE" : task?.status === "failed" ? "failed" : r.status === "cancelled" || task?.status === "cancelled" ? "RUN_STATE_CANCELLING" : r.status === "failed" && !task && isStepExecPhase ? "failed" : act.phase === "merging" &&
            (act.mergeStatus === "failed" || act.mergeStatus === "escalated") ? "failed" : "RUN_STATE_IDLE";
      return { ...act, active: false, conversationState: nextConvState, error: nextConvState === "failed" ? act.error : undefined };
    }
  }

  if (act.phase === "decomposing") {
    if (task && (task.status === "done" || task.status === "cancelled" || task.status === "failed")) {
      return { ...act, active: false, conversationState: task.status === "failed" ? "failed" : "RUN_STATE_IDLE" };
    }
  }

  if (act.phase === "merging") {
    if (task && (task.status === "done" || task.status === "cancelled" || task.status === "failed")) {
      const nextConvState: ConversationRunState = task.status === "failed" ? "failed" : task.status === "cancelled" ? "RUN_STATE_CANCELLING" : "RUN_STATE_IDLE";
      return { ...act, active: false, mergeStatus: task.status === "done" ? act.mergeStatus === "failed" || act.mergeStatus === "escalated" ? act.mergeStatus : "merged" : act.mergeStatus, conversationState: nextConvState, error: nextConvState === "failed" ? act.error : undefined };
    }
  }

  if (isStepExecPhase) {
    if (task && task.status !== "claimed" && task.status !== "running") {
      return { ...act, active: false, conversationState: task.status === "failed" ? "failed" : task.status === "cancelled" ? "RUN_STATE_CANCELLING" : "RUN_STATE_IDLE", error: task.status === "failed" ? act.error : undefined };
    }
  }

  return act;
}

export function deriveTaskActivities(
  auditEvents: AuditEvent[],
  decomposingTaskIds: Record<string, boolean>,
  tasks: Array<Pick<TaskNode, "id" | "status"> & { parent_task_id?: string | null; metadata?: TaskMetadata }>,
  runs: Array<Pick<WorkflowRun, "id" | "status"> & { execution_mode?: ExecutionMode; single_window_conversation_id?: string | null }>,
  worktreeConflicts: WorktreeMergeConflict[] = []
): DerivedTaskActivities {
  const map: Record<string, TaskLiveActivity> = {};
  const runMap: Record<string, TaskLiveActivity> = {};
  const singleWindowConversationByRunId: Record<string, string> = {};
  const runExecutionModeById = new Map<string, ExecutionMode>();
  for (const r of runs) {
    if (r.execution_mode) {
      runExecutionModeById.set(r.id, normalizeExecutionMode(r.execution_mode));
    }
    if (typeof r.single_window_conversation_id === "string" && r.single_window_conversation_id.trim()) {
      singleWindowConversationByRunId[r.id] = r.single_window_conversation_id.trim();
    }
  }
  const ordered = [...auditEvents].sort((a, b) => a.seq - b.seq);

  const taskById = new Map(tasks.map((t) => [t.id, t]));
  const childCountByParent = new Map<string, number>();
  for (const t of tasks) {
    if (t.status !== "cancelled" && t.parent_task_id) { childCountByParent.set(t.parent_task_id, (childCountByParent.get(t.parent_task_id) ?? 0) + 1); }
  }
  const isParentTask = (tid: string) => (childCountByParent.get(tid) ?? 0) > 0;

  for (const ev of ordered) {
    const payload = (ev.payload ?? {}) as Record<string, unknown>;
    if (ev.run_id) {
      if (ev.event_type === "run.started" && payload.execution_mode !== undefined) {
        runExecutionModeById.set(ev.run_id, normalizeExecutionMode(payload.execution_mode));
      } else if (ev.event_type === "run.execution_mode_changed") {
        runExecutionModeById.set(ev.run_id, normalizeExecutionMode(payload.execution_mode));
      }
      const evSingleWinConv =
        readStr(payload.single_window_conversation_id) ??
        (runExecutionModeById.get(ev.run_id) === "sequential_single_window" ? readStr(payload.conversation_id) : undefined);
      if (evSingleWinConv) {
        singleWindowConversationByRunId[ev.run_id] = evSingleWinConv;
      }
    }

    if (ev.event_type === "run.decomposing_completed" && ev.run_id) {
      for (const [tid, act] of Object.entries(map)) {
        if (act.runId === ev.run_id && act.active && act.phase === "decomposing") {
          map[tid] = { ...act, active: false, conversationState: "RUN_STATE_IDLE", updatedAt: ev.created_at };
        }
      }
      const prefix = `${ev.run_id}:`;
      for (const [key, act] of Object.entries(runMap)) {
        if (key.startsWith(prefix) && act.active && act.phase === "decomposing") {
          runMap[key] = { ...act, active: false, conversationState: "RUN_STATE_IDLE", updatedAt: ev.created_at };
        }
      }
      continue;
    }

    if ((ev.event_type === "run.cancelled" || ev.event_type === "run.failed" || ev.event_type === "run.completed") && ev.run_id) {
      const terminalConvState = (phase: TaskLiveActivity["phase"]): ConversationRunState => {
        if (ev.event_type === "run.cancelled") return "RUN_STATE_CANCELLING";
        if (ev.event_type === "run.failed" && (phase === "executing" || phase === "optimizing")) { return "failed"; }
        return "RUN_STATE_IDLE";
      };
      for (const [tid, act] of Object.entries(map)) {
        if (act.runId === ev.run_id && act.active) {
          map[tid] = { ...act, active: false, conversationState: terminalConvState(act.phase), updatedAt: ev.created_at };
        }
      }
      const prefix = `${ev.run_id}:`;
      for (const [key, act] of Object.entries(runMap)) {
        if (key.startsWith(prefix) && act.active) {
          runMap[key] = { ...act, active: false, conversationState: terminalConvState(act.phase), updatedAt: ev.created_at };
        }
      }
      continue;
    }

    const dialogueTargetId =
      ev.event_type === "dialogue.context_appended" || ev.event_type === "dialogue.task_adjusted"
        ? readStr(payload.target_task_id) ?? readStr(payload.next_task_id)
        : undefined;
    const primaryTaskId = dialogueTargetId ?? ev.task_id ?? readStr(payload.task_id);
    if (primaryTaskId) {
      const nextTaskAct = applyAuditEventToActivity(map[primaryTaskId], ev, {
        isParentTask: isParentTask(primaryTaskId),
        targetTaskId: primaryTaskId,
        fallbackTotalChildCount: childCountByParent.get(primaryTaskId),
      });
      if (nextTaskAct) {
        const runSingleConv = ev.run_id ? singleWindowConversationByRunId[ev.run_id] : undefined;
        const enrichedAct =
          runSingleConv && !nextTaskAct.singleWindowConversationId && runExecutionModeById.get(ev.run_id!) === "sequential_single_window"
            ? {
                ...nextTaskAct,
                singleWindowMode: true,
                singleWindowConversationId: runSingleConv,
                conversationId: nextTaskAct.conversationId ?? runSingleConv,
                sharedConversation: true,
              }
            : nextTaskAct;
        map[primaryTaskId] = enrichedAct;
      }

      if (ev.run_id) {
        const key = `${ev.run_id}:${primaryTaskId}`;
        const nextRunAct = applyAuditEventToActivity(runMap[key], ev, {
          isParentTask: isParentTask(primaryTaskId),
          targetTaskId: primaryTaskId,
          fallbackTotalChildCount: childCountByParent.get(primaryTaskId),
        });
        if (nextRunAct) {
          const runSingleConv = singleWindowConversationByRunId[ev.run_id];
          runMap[key] =
            runSingleConv && !nextRunAct.singleWindowConversationId && runExecutionModeById.get(ev.run_id) === "sequential_single_window"
              ? {
                  ...nextRunAct,
                  singleWindowMode: true,
                  singleWindowConversationId: runSingleConv,
                  conversationId: nextRunAct.conversationId ?? runSingleConv,
                  sharedConversation: true,
                }
              : nextRunAct;
        }
      }
    }

    // Project child worktree merge lifecycle events onto parent task activity
    if (WORKTREE_MERGE_EVENT_TYPES.has(ev.event_type)) {
      const sourceChildId = ev.task_id ?? readStr(payload.incoming_task_id);
      const parentTaskId = readStr(payload.parent_task_id) ?? (sourceChildId ? taskById.get(sourceChildId)?.parent_task_id ?? undefined : undefined);

      if (parentTaskId && parentTaskId !== ev.task_id) {
        const parentTotal = childCountByParent.get(parentTaskId);
        const nextParentAct = applyAuditEventToActivity(map[parentTaskId], ev, { isParentTask: true, targetTaskId: parentTaskId, fallbackTotalChildCount: parentTotal });
        if (nextParentAct) { map[parentTaskId] = nextParentAct; }
        if (ev.run_id) {
          const pKey = `${ev.run_id}:${parentTaskId}`;
          const nextParentRunAct = applyAuditEventToActivity(runMap[pKey], ev, { isParentTask: true, targetTaskId: parentTaskId, fallbackTotalChildCount: parentTotal });
          if (nextParentRunAct) { runMap[pKey] = nextParentRunAct; }
        }
      }
    }
  }

  // Overlay live WorktreeMergeConflict records onto incoming child and its parent
  const applyConflictOverlay = (
    targetMap: Record<string, TaskLiveActivity>,
    key: string, targetTaskId: string, conflict: WorktreeMergeConflict, isParentTarget: boolean
  ) => {
    if (conflict.status !== "resolving" && conflict.status !== "escalated" && conflict.status !== "failed") { return; }
    const task = taskById.get(targetTaskId);
    if (task && (task.status === "done" || task.status === "cancelled")) { return; }
    const existing = targetMap[key];
    // Do not downgrade an active parent optimization step back to merging
    if (existing?.phase === "optimizing" && existing.active) { return; }
    const prevIds = existing?.activeMergeTaskIds ?? [];
    const activeMergeTaskIds = conflict.status === "resolving" ? prevIds.includes(conflict.incoming_task_id) ? prevIds : [...prevIds, conflict.incoming_task_id] : prevIds.filter((id) => id !== conflict.incoming_task_id);
    const mergeStatus = conflict.status === "resolving" ? "conflict_resolving" : conflict.status === "escalated" ? "escalated" : "failed";
    const isResolving = conflict.status === "resolving";
    const errText = conflict.last_error ?? (conflict.status === "escalated" ? "Merge conflict escalated for human review" : conflict.status === "failed" ? "Worktree merge failed" : undefined);
    targetMap[key] = {
      ...existing, taskId: targetTaskId, runId: conflict.run_id ?? existing?.runId, phase: "merging", active: isResolving, stepRole: isParentTarget ? "parent_rollup" : existing?.stepRole, mergeStatus, mergedChildCount: existing?.mergedChildCount,
      totalChildCount: existing?.totalChildCount ?? childCountByParent.get(targetTaskId), activeMergeTaskIds: activeMergeTaskIds.length > 0 ? activeMergeTaskIds : undefined, conflictedFiles: conflict.conflicted_files.length > 0 ? conflict.conflicted_files : existing?.conflictedFiles,
      conversationState: isResolving ? "RUN_STATE_RUNNING" : "failed", message: errText ??
        (conflict.conflicted_files.length > 0 ? `Resolving merge conflict: ${conflict.conflicted_files.join(", ")}` : "Resolving worktree merge conflict"),
      error: isResolving ? undefined : errText, updatedAt: conflict.updated_at ?? existing?.updatedAt,
    };
  };

  for (const conflict of worktreeConflicts) {
    applyConflictOverlay(map, conflict.incoming_task_id, conflict.incoming_task_id, conflict, false);
    if (conflict.run_id) { applyConflictOverlay(runMap, `${conflict.run_id}:${conflict.incoming_task_id}`, conflict.incoming_task_id, conflict, false); }
    const parentId = taskById.get(conflict.incoming_task_id)?.parent_task_id;
    if (parentId && parentId !== conflict.incoming_task_id) {
      applyConflictOverlay(map, parentId, parentId, conflict, true);
      if (conflict.run_id) { applyConflictOverlay(runMap, `${conflict.run_id}:${parentId}`, parentId, conflict, true); }
    }
  }

  for (const [taskId, active] of Object.entries(decomposingTaskIds)) {
    if (!active) continue;
    const existing = map[taskId];
    if (!existing || !existing.active || existing.phase !== "decomposing") {
      map[taskId] = {
        taskId, phase: "decomposing", active: true, provider: existing?.provider, transport: existing?.transport, model: existing?.model, requestedModel: existing?.requestedModel, effectiveModel: existing?.effectiveModel, actualModel: existing?.actualModel, fallbackUsed: existing?.fallbackUsed, fallbackFrom: existing?.fallbackFrom,
        fallbackReason: existing?.fallbackReason, conversationId: existing?.conversationId, conversationState: existing?.conversationState === "RUN_STATE_RUNNING" ? "RUN_STATE_RUNNING" : "starting",
        summary: existing?.summary, message: existing?.message, createdSubtasks: existing?.createdSubtasks, sharedConversation: existing?.sharedConversation, sharedParentTaskId: existing?.sharedParentTaskId, sharedSiblingCount: existing?.sharedSiblingCount, inheritedFromParent: existing?.inheritedFromParent, error: undefined,
        updatedAt: existing?.updatedAt ?? new Date().toISOString(),
      };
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

  for (const [tid, act] of Object.entries(map)) { map[tid] = reconcileTaskActivity(act, taskById, runById, decomposingTaskIds); }
  for (const [key, act] of Object.entries(runMap)) { runMap[key] = reconcileTaskActivity(act, taskById, runById, decomposingTaskIds); }

  return { taskActivityById: map, runTaskActivityByKey: runMap, singleWindowConversationByRunId };
}

/**
 * Computes total handled recovery items from a backend RecoveryReport payload,
 * including force-aborted stalled steps.
 */
export function sumRecoveryReportActions(report: Record<string, number> | null | undefined): number {
  if (!report) return 0;
  return (
    (report.aborted_stalled_steps ?? 0) +
    (report.finalized_decomposes ?? 0) +
    (report.reattached_decomposes ?? 0) +
    (report.retried_decomposes ?? 0) +
    (report.reattached_steps ?? 0) +
    (report.reset_steps ?? 0) +
    (report.completed_empty_runs ?? 0) +
    (report.expired_approvals ?? 0)
  );
}

/**
 * Pure offline-demo state transition for resuming a paused, failed, or cancelled run:
 * reopens the run to `running` (clearing `finished_at`), preserves `done` and `in_review`
 * steps/tasks, and recomputes incomplete steps to `ready` vs `blocked` from the run's
 * DAG `compiled_plan.tasks` and `depends_on_task_ids`.
 */
export function applyOfflineResumeRunState(
  runId: string,
  runs: WorkflowRun[],
  runSteps: RunStep[],
  tasks: TaskNode[]
): { runs: WorkflowRun[]; runSteps: RunStep[]; tasks: TaskNode[] } {
  const targetRun = runs.find((r) => r.id === runId);
  const targetSteps = runSteps.filter((s) => s.run_id === runId);
  const plannedTasks = Array.isArray(targetRun?.compiled_plan?.tasks)
    ? targetRun.compiled_plan.tasks
    : [];
  const plannedByTaskId = new Map(plannedTasks.map((pt) => [pt.task_id, pt]));
  const runTaskIdSet = new Set<string>([
    ...plannedTasks.map((pt) => pt.task_id),
    ...targetSteps.map((s) => s.task_id),
  ]);
  const doneTaskIds = new Set<string>();
  for (const s of targetSteps) {
    if (s.status === "done") doneTaskIds.add(s.task_id);
  }
  for (const t of tasks) {
    if (t.status === "done") doneTaskIds.add(t.id);
  }

  const isDepsSatisfied = (taskId: string): boolean => {
    const deps = plannedByTaskId.get(taskId)?.depends_on_task_ids ?? [];
    return deps.every((depId) => doneTaskIds.has(depId) || !runTaskIdSet.has(depId));
  };

  const nextRuns = runs.map((r) =>
    r.id === runId ? { ...r, status: "running" as const, finished_at: undefined } : r
  );

  const taskStatusOverride = new Map<string, TaskStatus>();
  const nextRunSteps = runSteps.map((s) => {
    if (s.run_id !== runId || s.status === "done" || s.status === "in_review") {
      return s;
    }
    const nextStatus: TaskStatus = isDepsSatisfied(s.task_id) ? "ready" : "blocked";
    taskStatusOverride.set(s.task_id, nextStatus);
    return { ...s, status: nextStatus, agent_id: null, finished_at: null, error_message: null };
  });

  const nextTasks = tasks.map((t) => {
    const nextStatus = taskStatusOverride.get(t.id);
    if (!nextStatus || t.status === "done" || t.status === "in_review" || t.status === "cancelled") {
      return t;
    }
    return { ...t, status: nextStatus, kanban_column: nextStatus, assigned_agent_id: null };
  });

  return { runs: nextRuns, runSteps: nextRunSteps, tasks: nextTasks };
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
