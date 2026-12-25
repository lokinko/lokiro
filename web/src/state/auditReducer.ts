import type {
  AgentStatus,
  ApprovalStatus,
  AuditEvent,
  DialogueAdjustmentRecord,
  DialogueTriageEventSummary,
  ExecutionMode,
  IncrementalDialogueNote,
  RunMode,
  RunStatus,
  TaskActivityPhase,
  TaskMergeStage,
  TaskStatus,
} from "../types";
import { extractModelTelemetryFromEvent, mergeTelemetryFields, readStr } from "../utils/modelPresets";
import {
  DEFAULT_EXECUTION_MODE,
  mergeDialogueAdjustments,
  mergeIncrementalDialogueNotes,
  normalizeExecutionMode,
  normalizeRunMode,
  parseDialogueEventNotes,
  parseDialogueEventSummary,
  readDialogueStringList,
} from "../utils/runMode";

export interface ReplayTaskSnapshot {
  id: string; title: string; status: TaskStatus; assigned_agent_id?: string | null; last_progress?: string;
  phase?: TaskActivityPhase; merge_status?: TaskMergeStage; provider?: string; transport?: string;
  requestedModel?: string; effectiveModel?: string; actualModel?: string; model?: string;
  fallbackUsed?: boolean; fallbackFrom?: string; fallbackReason?: string; conversationId?: string;
  singleWindowConversationId?: string; incrementalDialogueNotes?: IncrementalDialogueNote[];
  dialogueAdjustments?: DialogueAdjustmentRecord[]; dialogueClarificationRounds?: number;
  pendingClarificationQuestions?: string[]; pendingClarificationSummary?: string;
  originalDescription?: string; adjustedDescription?: string;
}

export interface ReplayDialogueEscalation {
  approvalId?: string; taskId?: string; conversationId?: string;
  questions: string[]; reason?: string; summary?: string;
}

export interface ReplayStateSnapshot {
  seq: number; timestamp: string; runStatus: RunStatus; runMode?: RunMode; executionMode: ExecutionMode;
  singleWindowConversationId?: string; dialogueEvents: DialogueTriageEventSummary[];
  lastDialogueEvent?: DialogueTriageEventSummary; pendingDialogueEscalation?: ReplayDialogueEscalation;
  lastTurboReview?: { stage: "started" | "decided" | "escalated"; approvalId?: string; decision?: string; reviewer?: string; reason?: string };
  lastScheduleEvent?: {
    eventType: "task.schedule_updated" | "task.schedule_triggered" | "task.schedule_skipped" | "task.schedule_failed";
    taskId?: string; runId?: string; reason?: string;
  };
  tasks: Record<string, ReplayTaskSnapshot>;
  activeLeases: Record<string, { id: string; task_id: string; agent_id: string; run_id?: string | null; glob: string }>;
  pendingApprovals: Record<string, { id: string; title: string; kind: string; task_id?: string | null; run_id?: string | null }>;
  agents: Record<string, { id: string; status: AgentStatus }>;
  discussionCount: number; contextVersion: Record<string, number>; recentEventTypes: string[];
}

const SIMPLE_RUN_STATUS: Record<string, RunStatus> = { "run.resumed": "running", "run.paused": "paused", "run.waiting_approval": "waiting_approval", "run.completed": "completed" };
const MERGE_STAGE: Record<string, TaskMergeStage> = { "worktree.merge_started": "merging", "worktree.merged": "merged", "worktree.merge_conflict_resolved": "merged", "worktree.merge_conflict_escalated": "escalated", "worktree.merge_failed": "failed" };
const MERGE_FALLBACK_MSG: Record<string, string> = { "worktree.merge_failed": "Worktree merge failed", "worktree.merge_conflict_resolved": "Worktree conflict resolved jointly", "worktree.merge_conflict_escalated": "Worktree conflict escalated for review" };

export function createInitialReplaySnapshot(taskSeed: Array<{ id: string; title: string; status?: TaskStatus }>): ReplayStateSnapshot {
  const tasks: Record<string, ReplayTaskSnapshot> = {};
  for (const t of taskSeed) tasks[t.id] = { id: t.id, title: t.title, status: t.status ?? "backlog" };
  return { seq: 0, timestamp: "", runStatus: "pending", runMode: "default", executionMode: DEFAULT_EXECUTION_MODE, dialogueEvents: [], tasks, activeLeases: {}, pendingApprovals: {}, agents: {}, discussionCount: 0, contextVersion: {}, recentEventTypes: [] };
}

export function applyAuditEventToSnapshot(prev: ReplayStateSnapshot, ev: AuditEvent): ReplayStateSnapshot {
  const next: ReplayStateSnapshot = {
    ...prev, seq: ev.seq, timestamp: ev.created_at, dialogueEvents: [...prev.dialogueEvents], tasks: { ...prev.tasks }, activeLeases: { ...prev.activeLeases },
    pendingApprovals: { ...prev.pendingApprovals }, agents: { ...prev.agents }, contextVersion: { ...prev.contextVersion },
    recentEventTypes: [...prev.recentEventTypes.slice(-5), ev.event_type],
  };
  if (ev.event_type in SIMPLE_RUN_STATUS) { next.runStatus = SIMPLE_RUN_STATUS[ev.event_type]; return next; }

  const p = ev.payload ?? {}, taskId = ev.task_id ?? (p.task_id as string | undefined), tel = extractModelTelemetryFromEvent(ev);
  const patchTask = (id: string, fn: (cur: ReplayTaskSnapshot) => ReplayTaskSnapshot, fb: TaskStatus = "ready") => { next.tasks[id] = fn(next.tasks[id] ?? { id, title: id, status: fb }); };
  const idleAgent = (aid?: string | null) => { if (aid && next.agents[aid]?.status === "busy") next.agents[aid] = { ...next.agents[aid], status: "idle" }; };
  const releaseTaskResources = (tid: string, explicitAid?: string | null) => {
    idleAgent(explicitAid); idleAgent(next.tasks[tid]?.assigned_agent_id);
    for (const [lid, l] of Object.entries(next.activeLeases)) if (l.task_id === tid) { idleAgent(l.agent_id); delete next.activeLeases[lid]; }
  };
  const expireTaskApprovals = (tid: string, allKinds: boolean) => {
    for (const [aid, a] of Object.entries(next.pendingApprovals)) if (a.task_id === tid && (allKinds || a.kind === "task_completion")) delete next.pendingApprovals[aid];
  };

  switch (ev.event_type) {
    case "run.started": {
      next.runStatus = "running";
      if (p.run_mode !== undefined) next.runMode = normalizeRunMode(p.run_mode);
      if (p.execution_mode !== undefined) next.executionMode = normalizeExecutionMode(p.execution_mode);
      const swConv = readStr(p.single_window_conversation_id) ?? readStr(p.conversation_id);
      if (swConv) next.singleWindowConversationId = swConv;
      break;
    }
    case "run.mode_changed": next.runMode = normalizeRunMode(p.run_mode); break;
    case "run.execution_mode_changed": {
      next.executionMode = normalizeExecutionMode(p.execution_mode);
      const swConv = readStr(p.single_window_conversation_id);
      if (swConv) next.singleWindowConversationId = swConv;
      break;
    }
    case "run.status_changed": if (p.status) next.runStatus = p.status as RunStatus; break;
    case "run.failed": case "run.cancelled":
      next.runStatus = ev.event_type === "run.failed" ? "failed" : "cancelled";
      for (const [lid, l] of Object.entries(next.activeLeases)) if (!ev.run_id || !l.run_id || l.run_id === ev.run_id) { idleAgent(l.agent_id); delete next.activeLeases[lid]; }
      for (const [aid, a] of Object.entries(next.pendingApprovals)) if (!ev.run_id || !a.run_id || a.run_id === ev.run_id) delete next.pendingApprovals[aid];
      break;
    case "task.created": case "task.subtask_created":
      if (taskId) next.tasks[taskId] = { id: taskId, title: String(p.title ?? taskId), status: (p.status as TaskStatus) ?? (ev.event_type === "task.subtask_created" ? "ready" : "backlog") };
      break;
    case "task.deleted": {
      const ids = new Set<string>(taskId ? [taskId] : []);
      if (Array.isArray(p.deleted_task_ids)) for (const x of p.deleted_task_ids) if (typeof x === "string" && x.trim()) ids.add(x);
      for (const id of ids) { releaseTaskResources(id, id === taskId ? ev.agent_id : null); expireTaskApprovals(id, true); delete next.tasks[id]; }
      break;
    }
    case "task.updated":
      if (taskId) patchTask(taskId, (cur) => {
        const st = (p.status as TaskStatus) ?? cur.status;
        if (st !== "claimed" && st !== "running") releaseTaskResources(taskId, ev.agent_id);
        if (st !== "in_review") expireTaskApprovals(taskId, st === "done" || st === "cancelled");
        const clear = st === "backlog" || st === "ready" || st === "blocked" || st === "cancelled";
        return { ...cur, title: (p.title as string) ?? cur.title, status: st, assigned_agent_id: clear ? null : cur.assigned_agent_id };
      });
      break;
    case "task.released": case "run.step_recovered":
      if (taskId) {
        releaseTaskResources(taskId, ev.agent_id);
        patchTask(taskId, (cur) => ({ ...cur, status: (p.status as TaskStatus) ?? "ready", assigned_agent_id: null, last_progress: String(p.reason ?? (ev.event_type === "run.step_recovered" ? "Recovered" : cur.last_progress ?? "")) }));
      }
      break;
    case "task.claimed": case "run.step_started":
      if (taskId) patchTask(taskId, (cur) => {
        const aid = ev.agent_id ?? (p.agent_id as string | undefined) ?? cur.assigned_agent_id;
        if (aid) next.agents[aid] = { id: aid, status: "busy" };
        return { ...cur, ...mergeTelemetryFields(cur, tel), status: ev.event_type === "task.claimed" ? "claimed" : "running", assigned_agent_id: aid };
      }, "running");
      break;
    case "task.decompose_dispatched": case "orchestrator.step_dispatched":
      if (taskId) {
        const singleWinConv = readStr(p.single_window_conversation_id) ?? (next.executionMode === "sequential_single_window" ? tel.conversationId ?? next.singleWindowConversationId : undefined);
        if (singleWinConv) next.singleWindowConversationId = singleWinConv;
        patchTask(taskId, (cur) => ({
          ...cur, status: ev.event_type === "orchestrator.step_dispatched" ? "running" : cur.status,
          phase: ev.event_type === "task.decompose_dispatched" ? "decomposing" : readStr(p.phase) === "optimizing" || readStr(p.step_role) === "parent_rollup" ? "optimizing" : "executing",
          assigned_agent_id: ev.agent_id ?? (p.agent_id as string | undefined) ?? cur.assigned_agent_id,
          provider: tel.provider ?? cur.provider, transport: tel.transport ?? cur.transport, requestedModel: tel.requestedModel,
          effectiveModel: tel.effectiveModel, actualModel: tel.actualModel, model: tel.displayModel ?? tel.requestedModel,
          fallbackUsed: tel.fallbackUsed, fallbackFrom: tel.fallbackFrom, fallbackReason: tel.fallbackReason,
          conversationId: tel.conversationId ?? singleWinConv, singleWindowConversationId: singleWinConv ?? cur.singleWindowConversationId,
        }), "running");
      }
      break;
    case "orchestrator.awaiting_mcp_agent": case "task.conversation_state": case "task.decompose_completed": case "task.decompose_failed":
      if (taskId) {
        const singleWinConv = ev.event_type === "task.conversation_state" ? readStr(p.single_window_conversation_id) ?? (next.executionMode === "sequential_single_window" ? tel.conversationId : undefined) : undefined;
        if (singleWinConv) next.singleWindowConversationId = singleWinConv;
        patchTask(taskId, (cur) => ({
          ...cur, ...mergeTelemetryFields(cur, tel),
          ...(singleWinConv ? { singleWindowConversationId: singleWinConv } : {}),
          last_progress: (ev.event_type === "orchestrator.awaiting_mcp_agent" ? tel.fallbackReason : readStr(p.summary) ?? readStr(p.error)) ?? cur.last_progress,
        }), ev.event_type === "task.conversation_state" ? "running" : "ready");
      }
      break;
    case "task.progress":
      if (taskId) patchTask(taskId, (cur) => ({
        ...cur, ...mergeTelemetryFields(cur, tel),
        status: cur.status === "done" || cur.status === "cancelled" || cur.status === "in_review" ? cur.status : "running",
        last_progress: String(p.message ?? cur.last_progress ?? ""),
      }), "running");
      break;
    case "task.handoff": case "run.step_completed": case "task.failed":
      if (taskId) {
        const isFail = ev.event_type === "task.failed";
        releaseTaskResources(taskId, ev.agent_id);
        patchTask(taskId, (cur) => ({
          ...cur, ...mergeTelemetryFields(cur, tel),
          status: isFail ? "failed" : (p.status as TaskStatus) ?? (p.task_status as TaskStatus) ?? "done",
          ...(isFail ? { assigned_agent_id: null } : {}),
          last_progress: String(isFail ? (p.reason ?? p.error ?? "Failed") : (p.handoff_summary ?? p.diff_summary ?? cur.last_progress ?? "")),
        }), isFail ? "failed" : "done");
      }
      break;
    case "task.schedule_updated":
    case "task.schedule_triggered":
    case "task.schedule_skipped":
    case "task.schedule_failed": {
      const reason = readStr(p.reason) ?? readStr(p.error) ?? readStr(p.summary);
      const triggeredRunId = ev.run_id ?? readStr(p.run_id);
      next.lastScheduleEvent = {
        eventType: ev.event_type,
        taskId: taskId ?? undefined,
        runId: triggeredRunId,
        reason,
      };
      if (taskId && next.tasks[taskId]) {
        const msg =
          ev.event_type === "task.schedule_updated"
            ? p.schedule === null
              ? "Schedule removed"
              : "Schedule updated"
            : ev.event_type === "task.schedule_triggered"
              ? triggeredRunId
                ? `Schedule triggered run #${triggeredRunId.slice(0, 8)}`
                : "Schedule triggered"
              : ev.event_type === "task.schedule_skipped"
                ? reason
                  ? `Schedule skipped: ${reason}`
                  : "Schedule skipped (busy)"
                : reason
                  ? `Schedule failed: ${reason}`
                  : "Schedule failed";
        next.tasks[taskId] = { ...next.tasks[taskId], last_progress: msg };
      }
      break;
    }
    case "lease.acquired": {
      const lid = String(p.lease_id ?? ev.id);
      next.activeLeases[lid] = { id: lid, task_id: taskId ?? "", agent_id: ev.agent_id ?? "", run_id: ev.run_id ?? null, glob: String(p.glob_pattern ?? "**/*") };
      break;
    }
    case "lease.released": case "lease.expired": { const lid = String(p.lease_id ?? ""); if (lid) delete next.activeLeases[lid]; break; }
    case "discussion.message_posted": next.discussionCount += 1; break;
    case "approval.requested": {
      const aid = String(p.approval_id ?? ev.id), kind = String(p.kind ?? "custom");
      next.pendingApprovals[aid] = { id: aid, title: String(p.title ?? "Approval Requested"), kind, task_id: taskId ?? null, run_id: ev.run_id ?? null };
      if (kind === "task_completion" && taskId && next.tasks[taskId]) next.tasks[taskId] = { ...next.tasks[taskId], status: "in_review" };
      break;
    }
    case "approval.resolved": {
      const aid = String(p.approval_id ?? ""), existing = aid ? next.pendingApprovals[aid] : undefined;
      if (aid) delete next.pendingApprovals[aid];
      if (next.pendingDialogueEscalation && ((aid && next.pendingDialogueEscalation.approvalId === aid) || (taskId && next.pendingDialogueEscalation.taskId === taskId))) {
        next.pendingDialogueEscalation = undefined;
      }
      const kind = readStr(p.kind) ?? existing?.kind, explicit = p.task_status as TaskStatus | undefined;
      if (taskId && next.tasks[taskId]) {
        const cleared = { pendingClarificationQuestions: undefined, pendingClarificationSummary: undefined };
        if (explicit || kind === "task_completion") {
          const st = explicit ?? (p.action === "continue_with_supplement" ? "ready" : (p.status as ApprovalStatus | undefined) === "rejected" ? "blocked" : "done");
          next.tasks[taskId] = { ...next.tasks[taskId], ...cleared, status: st, assigned_agent_id: st === "done" ? next.tasks[taskId].assigned_agent_id : null };
        } else if (next.tasks[taskId].pendingClarificationQuestions?.length || next.tasks[taskId].pendingClarificationSummary) {
          next.tasks[taskId] = { ...next.tasks[taskId], ...cleared };
        }
      }
      break;
    }
    case "dialogue.triage_evaluated":
    case "dialogue.clarification_replied":
    case "dialogue.context_appended":
    case "dialogue.task_adjusted":
    case "dialogue.escalated": {
      const dlg = parseDialogueEventSummary(ev);
      if (!dlg) break;
      const convId = dlg.conversation_id ?? next.singleWindowConversationId;
      if (convId) next.singleWindowConversationId = convId;
      next.dialogueEvents.push(dlg);
      next.lastDialogueEvent = dlg;

      if (ev.event_type === "dialogue.triage_evaluated") {
        const tid = dlg.task_id ?? dlg.source_task_id;
        if (tid) patchTask(tid, (cur) => ({
          ...cur, conversationId: convId ?? cur.conversationId, singleWindowConversationId: convId ?? cur.singleWindowConversationId,
          last_progress: dlg.reason ?? dlg.summary ?? `Dialogue triage: ${dlg.action ?? "evaluated"}`,
        }));
      } else if (ev.event_type === "dialogue.clarification_replied") {
        const tid = dlg.task_id ?? dlg.source_task_id;
        if (next.pendingDialogueEscalation && (!tid || next.pendingDialogueEscalation.taskId === tid)) next.pendingDialogueEscalation = undefined;
        if (tid) patchTask(tid, (cur) => ({
          ...cur, conversationId: convId ?? cur.conversationId, singleWindowConversationId: convId ?? cur.singleWindowConversationId,
          dialogueClarificationRounds: typeof dlg.clarification_round === "number" ? Math.max(dlg.clarification_round, cur.dialogueClarificationRounds ?? 0) : (cur.dialogueClarificationRounds ?? 0) + 1,
          pendingClarificationQuestions: undefined, pendingClarificationSummary: undefined,
          last_progress: dlg.reply ?? dlg.summary ?? dlg.reason ?? "Clarification replied in shared window",
        }));
      } else if (ev.event_type === "dialogue.context_appended") {
        const targetId = dlg.target_task_id ?? dlg.task_id ?? dlg.source_task_id;
        const incomingNotes = parseDialogueEventNotes(ev, dlg, targetId, convId ?? null);
        if (targetId && incomingNotes.length > 0) {
          const summaryText = incomingNotes.map((n) => n.content).join("; ");
          patchTask(targetId, (cur) => ({
            ...cur, conversationId: convId ?? cur.conversationId, singleWindowConversationId: convId ?? cur.singleWindowConversationId,
            incrementalDialogueNotes: mergeIncrementalDialogueNotes(cur.incrementalDialogueNotes, incomingNotes),
            last_progress: `Incremental context appended: ${summaryText.slice(0, 120)}`,
          }));
        }
      } else if (ev.event_type === "dialogue.task_adjusted") {
        const targetId = dlg.target_task_id ?? dlg.task_id ?? dlg.source_task_id;
        if (targetId) {
          const nextTitle = readStr(p.adjusted_title) ?? readStr(p.new_title);
          const rec: DialogueAdjustmentRecord = {
            id: ev.id, source_task_id: dlg.source_task_id, source_task_title: readStr(p.source_task_title) ?? null, target_task_id: targetId,
            conversation_id: convId ?? null, previous_title: readStr(p.previous_title) ?? readStr(p.original_title) ?? null, adjusted_title: nextTitle ?? null,
            previous_description: dlg.previous_description, adjusted_description: dlg.adjusted_description, original_description: dlg.previous_description, new_description: dlg.adjusted_description,
            reason: dlg.reason, rationale: dlg.reason, summary: dlg.summary, adjusted_fields: readDialogueStringList(p.adjusted_fields), created_at: ev.created_at, actor: ev.actor,
          };
          patchTask(targetId, (cur) => ({
            ...cur, title: nextTitle ?? cur.title, conversationId: convId ?? cur.conversationId, singleWindowConversationId: convId ?? cur.singleWindowConversationId,
            originalDescription: cur.originalDescription ?? dlg.previous_description ?? undefined, adjustedDescription: dlg.adjusted_description ?? cur.adjustedDescription,
            dialogueAdjustments: mergeDialogueAdjustments(cur.dialogueAdjustments, [rec]),
            last_progress: dlg.reason ?? dlg.summary ?? "Task content adjusted from dialogue",
          }));
        }
      } else if (ev.event_type === "dialogue.escalated") {
        const tid = dlg.task_id ?? dlg.source_task_id, questions = dlg.questions ?? [], summary = dlg.summary ?? dlg.reason ?? "Escalated for human clarification";
        next.pendingDialogueEscalation = { approvalId: dlg.approval_id ?? undefined, taskId: tid ?? undefined, conversationId: convId ?? undefined, questions, reason: dlg.reason ?? undefined, summary };
        if (tid) patchTask(tid, (cur) => ({
          ...cur, conversationId: convId ?? cur.conversationId, singleWindowConversationId: convId ?? cur.singleWindowConversationId,
          pendingClarificationQuestions: questions, pendingClarificationSummary: summary, last_progress: summary,
        }));
      }
      break;
    }
    case "turbo.review_started": case "turbo.review_decided": case "turbo.review_escalated": {
      const approvalId = readStr(p.approval_id), decision = readStr(p.decision), reviewer = readStr(p.reviewer), reason = readStr(p.reason) ?? readStr(p.conclusion);
      const stage = ev.event_type === "turbo.review_started" ? "started" : ev.event_type === "turbo.review_decided" ? "decided" : "escalated";
      next.lastTurboReview = stage === "started" ? { stage, approvalId } : stage === "decided" ? { stage, approvalId, decision, reviewer, reason } : { stage, approvalId, reason };
      if (taskId && next.tasks[taskId]) {
        const prog = stage === "started" ? "Turbo AI reviewing approval..." : stage === "decided" ? (reason ? `Turbo AI (${decision ?? "decided"}): ${reason}` : `Turbo AI ${decision ?? "decided"}`) : (reason ? `Turbo escalated: ${reason}` : "Turbo escalated for human review");
        next.tasks[taskId] = { ...next.tasks[taskId], last_progress: prog };
      }
      break;
    }
    case "context.doc_updated": case "context.patch_resolved": { const docId = String(p.doc_id ?? "doc"); next.contextVersion[docId] = Number(p.version ?? (next.contextVersion[docId] ?? 1) + 1); break; }
    case "agent.registered": case "agent.heartbeat": case "agent.offline":
      if (ev.agent_id) next.agents[ev.agent_id] = { id: ev.agent_id, status: ev.event_type === "agent.offline" ? "offline" : ((p.status as AgentStatus) ?? "idle") };
      break;
    case "worktree.merge_started": case "worktree.merged": case "worktree.merge_failed":
    case "worktree.merge_conflict": case "worktree.conflict_party_responded": case "worktree.merge_conflict_resolved": case "worktree.merge_conflict_escalated": {
      const targetId = taskId ?? readStr(p.incoming_task_id) ?? readStr(p.counterparty_task_id), parentId = readStr(p.parent_task_id);
      const b = readStr(p.branch), tb = readStr(p.target_branch), stage: TaskMergeStage = MERGE_STAGE[ev.event_type] ?? "conflict_resolving";
      const msg = readStr(p.summary) ?? readStr(p.error) ?? MERGE_FALLBACK_MSG[ev.event_type] ?? (
        ev.event_type === "worktree.merge_started" ? (b && tb ? `Merging ${b} -> ${tb}` : "Merging worktree branch") :
        ev.event_type === "worktree.merged" ? (b && tb ? `Merged ${b} -> ${tb}` : "Worktree branch merged") : "Resolving worktree merge conflict"
      );
      if (targetId && next.tasks[targetId]) next.tasks[targetId] = { ...next.tasks[targetId], phase: "merging", merge_status: stage, last_progress: msg };
      if (parentId && parentId !== targetId && next.tasks[parentId]) {
        const mc = typeof p.merged_child_count === "number" ? p.merged_child_count : undefined, tc = typeof p.total_child_count === "number" ? p.total_child_count : undefined;
        next.tasks[parentId] = { ...next.tasks[parentId], phase: "merging", merge_status: stage, last_progress: mc !== undefined && tc !== undefined && tc > 0 ? `${msg} (${mc}/${tc})` : msg };
      }
      break;
    }
  }
  return next;
}

export function replayAuditEvents(initialTaskSeed: Array<{ id: string; title: string; status?: TaskStatus }>, events: AuditEvent[], cursorIndex: number): ReplayStateSnapshot {
  let state = createInitialReplaySnapshot(initialTaskSeed);
  const clamped = Math.max(-1, Math.min(cursorIndex, events.length - 1));
  for (let i = 0; i <= clamped; i++) state = applyAuditEventToSnapshot(state, events[i]);
  return state;
}
