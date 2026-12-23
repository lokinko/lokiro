import type { AgentStatus, ApprovalStatus, AuditEvent, RunMode, RunStatus, TaskActivityPhase, TaskMergeStage, TaskStatus } from "../types";
import { extractModelTelemetryFromEvent, mergeTelemetryFields, readStr } from "../utils/modelPresets";
import { normalizeRunMode } from "../utils/runMode";

export interface ReplayTaskSnapshot {
  id: string;
  title: string;
  status: TaskStatus;
  assigned_agent_id?: string | null;
  last_progress?: string;
  phase?: TaskActivityPhase;
  merge_status?: TaskMergeStage;
  provider?: string;
  transport?: string;
  requestedModel?: string;
  effectiveModel?: string;
  actualModel?: string;
  model?: string;
  fallbackUsed?: boolean;
  fallbackFrom?: string;
  fallbackReason?: string;
  conversationId?: string;
}

export interface ReplayStateSnapshot {
  seq: number;
  timestamp: string;
  runStatus: RunStatus;
  runMode?: RunMode;
  lastTurboReview?: {
    stage: "started" | "decided" | "escalated";
    approvalId?: string;
    decision?: string;
    reviewer?: string;
    reason?: string;
  };
  lastScheduleEvent?: {
    eventType: "task.schedule_updated" | "task.schedule_triggered" | "task.schedule_skipped" | "task.schedule_failed";
    taskId?: string;
    runId?: string;
    reason?: string;
  };
  tasks: Record<string, ReplayTaskSnapshot>;
  activeLeases: Record<
    string,
    { id: string; task_id: string; agent_id: string; run_id?: string | null; glob: string }
  >;
  pendingApprovals: Record<
    string,
    { id: string; title: string; kind: string; task_id?: string | null; run_id?: string | null }
  >;
  agents: Record<string, { id: string; status: AgentStatus }>;
  discussionCount: number;
  contextVersion: Record<string, number>;
  recentEventTypes: string[];
}

export function createInitialReplaySnapshot(
  taskSeed: Array<{ id: string; title: string; status?: TaskStatus }>
): ReplayStateSnapshot {
  const tasks: Record<string, ReplayTaskSnapshot> = {};
  for (const t of taskSeed) { tasks[t.id] = { id: t.id, title: t.title, status: t.status ?? "backlog" }; }
  return {
    seq: 0, timestamp: "", runStatus: "pending", runMode: "default", tasks, activeLeases: {}, pendingApprovals: {}, agents: {}, discussionCount: 0, contextVersion: {}, recentEventTypes: [],
  };
}

export function applyAuditEventToSnapshot(prev: ReplayStateSnapshot, ev: AuditEvent): ReplayStateSnapshot {
  const next: ReplayStateSnapshot = {
    ...prev, seq: ev.seq, timestamp: ev.created_at, tasks: { ...prev.tasks }, activeLeases: { ...prev.activeLeases }, pendingApprovals: { ...prev.pendingApprovals }, agents: { ...prev.agents }, contextVersion: { ...prev.contextVersion }, recentEventTypes: [...prev.recentEventTypes.slice(-5), ev.event_type],
  };

  const payload = ev.payload ?? {};
  const taskId = ev.task_id ?? (payload.task_id as string | undefined);
  const tel = extractModelTelemetryFromEvent(ev);

  const mergeModelFields = (cur: ReplayTaskSnapshot): Partial<ReplayTaskSnapshot> =>
    mergeTelemetryFields(cur, tel);

  const releaseTaskResources = (tid: string, explicitAgentId?: string | null) => {
    const freedAgents = new Set<string>();
    if (explicitAgentId) freedAgents.add(explicitAgentId);
    const assigned = next.tasks[tid]?.assigned_agent_id;
    if (assigned) freedAgents.add(assigned);
    for (const [lid, lease] of Object.entries(next.activeLeases)) {
      if (lease.task_id === tid) { if (lease.agent_id) freedAgents.add(lease.agent_id); delete next.activeLeases[lid]; }
    }
    for (const aid of freedAgents) { if (next.agents[aid] && next.agents[aid].status === "busy") { next.agents[aid] = { ...next.agents[aid], status: "idle" }; } }
  };

  const expireTaskApprovals = (tid: string, allKinds: boolean) => {
    for (const [aid, app] of Object.entries(next.pendingApprovals)) {
      if (app.task_id === tid && (allKinds || app.kind === "task_completion")) { delete next.pendingApprovals[aid]; }
    }
  };

  const clearRunResources = (rid?: string | null) => {
    for (const [lid, lease] of Object.entries(next.activeLeases)) {
      if (!rid || !lease.run_id || lease.run_id === rid) {
        if (lease.agent_id && next.agents[lease.agent_id]?.status === "busy") { next.agents[lease.agent_id] = { ...next.agents[lease.agent_id], status: "idle" }; }
        delete next.activeLeases[lid];
      }
    }
    for (const [aid, app] of Object.entries(next.pendingApprovals)) { if (!rid || !app.run_id || app.run_id === rid) { delete next.pendingApprovals[aid]; } }
  };

  switch (ev.event_type) {
    case "run.started":
      next.runStatus = "running";
      if (payload.run_mode !== undefined) {
        next.runMode = normalizeRunMode(payload.run_mode);
      }
      break;
    case "run.mode_changed":
      next.runMode = normalizeRunMode(payload.run_mode);
      break;
    case "run.resumed": next.runStatus = "running";
      break;
    case "run.paused": next.runStatus = "paused";
      break;
    case "run.waiting_approval": next.runStatus = "waiting_approval";
      break;
    case "run.status_changed": { const status = payload.status as RunStatus | undefined; if (status) next.runStatus = status; break; }
    case "run.completed": next.runStatus = "completed";
      break;
    case "run.failed": next.runStatus = "failed";
      clearRunResources(ev.run_id);
      break;
    case "run.cancelled": next.runStatus = "cancelled";
      clearRunResources(ev.run_id);
      break;
    case "task.created": case "task.subtask_created":
      if (taskId) {
        next.tasks[taskId] = { id: taskId, title: String(payload.title ?? taskId), status: (payload.status as TaskStatus) ?? (ev.event_type === "task.subtask_created" ? "ready" : "backlog") };
      }
      break;
    case "task.deleted": {
      const idsToDelete = new Set<string>();
      if (taskId) idsToDelete.add(taskId);
      if (Array.isArray(payload.deleted_task_ids)) {
        for (const item of payload.deleted_task_ids) { if (typeof item === "string" && item.trim().length > 0) { idsToDelete.add(item); } }
      }
      for (const id of idsToDelete) { releaseTaskResources(id, id === taskId ? ev.agent_id : null); expireTaskApprovals(id, true); delete next.tasks[id]; }
      break;
    }
    case "task.updated":
      if (taskId) {
        const cur = next.tasks[taskId] ?? { id: taskId, title: taskId, status: "ready" };
        const nextStatus = (payload.status as TaskStatus) ?? cur.status;
        if (nextStatus !== "claimed" && nextStatus !== "running") { releaseTaskResources(taskId, ev.agent_id); }
        if (nextStatus !== "in_review") { expireTaskApprovals(taskId, nextStatus === "done" || nextStatus === "cancelled"); }
        const clearAssignment = nextStatus === "backlog" ||
          nextStatus === "ready" ||
          nextStatus === "blocked" ||
          nextStatus === "cancelled";
        next.tasks[taskId] = { ...cur, title: (payload.title as string) ?? cur.title, status: nextStatus, assigned_agent_id: clearAssignment ? null : cur.assigned_agent_id };
      }
      break;
    case "task.released": case "run.step_recovered":
      if (taskId) {
        const cur = next.tasks[taskId] ?? { id: taskId, title: taskId, status: "ready" };
        releaseTaskResources(taskId, ev.agent_id);
        next.tasks[taskId] = { ...cur, status: (payload.status as TaskStatus) ?? "ready", assigned_agent_id: null, last_progress: String(payload.reason ?? (ev.event_type === "run.step_recovered" ? "Recovered" : cur.last_progress ?? "")) };
      }
      break;
    case "task.claimed": case "run.step_started":
      if (taskId) {
        const cur = next.tasks[taskId] ?? { id: taskId, title: taskId, status: "running" };
        const assignedAgentId = ev.agent_id ?? (payload.agent_id as string | undefined) ?? cur.assigned_agent_id;
        if (assignedAgentId) { next.agents[assignedAgentId] = { id: assignedAgentId, status: "busy" }; }
        next.tasks[taskId] = { ...cur, ...mergeModelFields(cur), status: ev.event_type === "task.claimed" ? "claimed" : "running", assigned_agent_id: assignedAgentId };
      }
      break;
    case "task.decompose_dispatched": case "orchestrator.step_dispatched":
      if (taskId) {
        const cur = next.tasks[taskId] ?? { id: taskId, title: taskId, status: "running" };
        const requestedModel = tel.requestedModel;
        const rawPhase = readStr(payload.phase);
        const stepPhase: TaskActivityPhase = ev.event_type === "task.decompose_dispatched" ? "decomposing" : rawPhase === "optimizing" || readStr(payload.step_role) === "parent_rollup" ? "optimizing" : "executing";
        next.tasks[taskId] = {
          ...cur, status: ev.event_type === "orchestrator.step_dispatched" ? "running" : cur.status, phase: stepPhase, assigned_agent_id: ev.agent_id ?? (payload.agent_id as string | undefined) ?? cur.assigned_agent_id, provider: tel.provider ?? cur.provider,
          transport: tel.transport ?? cur.transport, requestedModel, effectiveModel: tel.effectiveModel, actualModel: tel.actualModel, model: tel.displayModel ?? requestedModel, fallbackUsed: tel.fallbackUsed, fallbackFrom: tel.fallbackFrom, fallbackReason: tel.fallbackReason, conversationId: undefined,
        };
      }
      break;
    case "orchestrator.awaiting_mcp_agent":
      if (taskId) {
        const cur = next.tasks[taskId] ?? { id: taskId, title: taskId, status: "ready" };
        next.tasks[taskId] = { ...cur, ...mergeModelFields(cur), last_progress: tel.fallbackReason ?? cur.last_progress };
      }
      break;
    case "task.conversation_state":
      if (taskId) {
        const cur = next.tasks[taskId] ?? { id: taskId, title: taskId, status: "running" };
        const summary = readStr(payload.summary);
        next.tasks[taskId] = { ...cur, ...mergeModelFields(cur), last_progress: summary ?? cur.last_progress };
      }
      break;
    case "task.decompose_completed": case "task.decompose_failed":
      if (taskId) {
        const cur = next.tasks[taskId] ?? { id: taskId, title: taskId, status: "ready" };
        const detail = readStr(payload.summary) ?? readStr(payload.error);
        next.tasks[taskId] = { ...cur, ...mergeModelFields(cur), last_progress: detail ?? cur.last_progress };
      }
      break;
    case "task.progress":
      if (taskId) {
        const cur = next.tasks[taskId] ?? { id: taskId, title: taskId, status: "running" };
        const nextStatus = cur.status === "done" || cur.status === "cancelled" || cur.status === "in_review" ? cur.status : "running";
        next.tasks[taskId] = {...cur,...mergeModelFields(cur), status: nextStatus, last_progress: String(payload.message ?? cur.last_progress ?? "") };
      }
      break;
    case "task.handoff": case "run.step_completed":
      if (taskId) {
        const cur = next.tasks[taskId] ?? { id: taskId, title: taskId, status: "done" };
        const st =
          (payload.status as TaskStatus) ?? (payload.task_status as TaskStatus) ?? "done";
        releaseTaskResources(taskId, ev.agent_id);
        next.tasks[taskId] = { ...cur, ...mergeModelFields(cur), status: st, last_progress: String(payload.handoff_summary ?? payload.diff_summary ?? cur.last_progress ?? "") };
      }
      break;
    case "task.failed":
      if (taskId) {
        const cur = next.tasks[taskId] ?? { id: taskId, title: taskId, status: "failed" };
        releaseTaskResources(taskId, ev.agent_id);
        next.tasks[taskId] = { ...cur, ...mergeModelFields(cur), status: "failed", assigned_agent_id: null, last_progress: String(payload.reason ?? payload.error ?? "Failed") };
      }
      break;
    case "task.schedule_updated":
    case "task.schedule_triggered":
    case "task.schedule_skipped":
    case "task.schedule_failed": {
      const reason = readStr(payload.reason) ?? readStr(payload.error) ?? readStr(payload.summary);
      const triggeredRunId = ev.run_id ?? readStr(payload.run_id);
      next.lastScheduleEvent = {
        eventType: ev.event_type,
        taskId: taskId ?? undefined,
        runId: triggeredRunId,
        reason,
      };
      if (taskId && next.tasks[taskId]) {
        const msg =
          ev.event_type === "task.schedule_updated"
            ? payload.schedule === null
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
      const leaseId = String(payload.lease_id ?? ev.id);
      next.activeLeases[leaseId] = {
        id: leaseId, task_id: taskId ?? "", agent_id: ev.agent_id ?? "", run_id: ev.run_id ?? null, glob: String(payload.glob_pattern ?? "**/*"),
      };
      break;
    }
    case "lease.released": case "lease.expired": { const leaseId = String(payload.lease_id ?? ""); if (leaseId) delete next.activeLeases[leaseId]; break; }
    case "discussion.message_posted": next.discussionCount += 1;
      break;
    case "approval.requested": {
      const appId = String(payload.approval_id ?? ev.id);
      const kind = String(payload.kind ?? "custom");
      next.pendingApprovals[appId] = { id: appId, title: String(payload.title ?? "Approval Requested"), kind, task_id: taskId ?? null, run_id: ev.run_id ?? null };
      if (kind === "task_completion" && taskId && next.tasks[taskId]) { next.tasks[taskId] = { ...next.tasks[taskId], status: "in_review" }; }
      break;
    }
    case "approval.resolved": {
      const appId = String(payload.approval_id ?? "");
      const existingPending = appId ? next.pendingApprovals[appId] : undefined;
      if (appId) delete next.pendingApprovals[appId];
      const decision = payload.status as ApprovalStatus | undefined;
      const kind = readStr(payload.kind) ?? existingPending?.kind;
      const explicitTaskStatus = payload.task_status as TaskStatus | undefined;
      const isSupplement = payload.action === "continue_with_supplement";
      if (taskId && next.tasks[taskId] && (explicitTaskStatus || kind === "task_completion")) {
        const resolvedStatus = explicitTaskStatus ?? (isSupplement ? "ready" : decision === "rejected" ? "blocked" : "done");
        next.tasks[taskId] = { ...next.tasks[taskId], status: resolvedStatus, assigned_agent_id: resolvedStatus === "done" ? next.tasks[taskId].assigned_agent_id : null };
      }
      break;
    }
    case "turbo.review_started": {
      const appId = readStr(payload.approval_id);
      next.lastTurboReview = { stage: "started", approvalId: appId };
      if (taskId && next.tasks[taskId]) {
        next.tasks[taskId] = { ...next.tasks[taskId], last_progress: "Turbo AI reviewing approval..." };
      }
      break;
    }
    case "turbo.review_decided": {
      const appId = readStr(payload.approval_id);
      const decision = readStr(payload.decision);
      const reviewer = readStr(payload.reviewer);
      const reason = readStr(payload.reason) ?? readStr(payload.conclusion);
      next.lastTurboReview = { stage: "decided", approvalId: appId, decision, reviewer, reason };
      if (taskId && next.tasks[taskId]) {
        next.tasks[taskId] = {
          ...next.tasks[taskId],
          last_progress: reason
            ? `Turbo AI (${decision ?? "decided"}): ${reason}`
            : `Turbo AI ${decision ?? "decided"}`,
        };
      }
      break;
    }
    case "turbo.review_escalated": {
      const appId = readStr(payload.approval_id);
      const reason = readStr(payload.reason);
      next.lastTurboReview = { stage: "escalated", approvalId: appId, reason };
      if (taskId && next.tasks[taskId]) {
        next.tasks[taskId] = {
          ...next.tasks[taskId],
          last_progress: reason ? `Turbo escalated: ${reason}` : "Turbo escalated for human review",
        };
      }
      break;
    }
    case "context.doc_updated": case "context.patch_resolved": { const docId = String(payload.doc_id ?? "doc"); next.contextVersion[docId] = Number(payload.version ?? (next.contextVersion[docId] ?? 1) + 1); break; }
    case "agent.registered": case "agent.heartbeat": if (ev.agent_id) { next.agents[ev.agent_id] = { id: ev.agent_id, status: (payload.status as AgentStatus) ?? "idle" }; }
      break;
    case "agent.offline": if (ev.agent_id) { next.agents[ev.agent_id] = { id: ev.agent_id, status: "offline" }; }
      break;
    case "worktree.merge_started": case "worktree.merged": case "worktree.merge_failed": case "worktree.merge_conflict": case "worktree.conflict_party_responded": case "worktree.merge_conflict_resolved":
    case "worktree.merge_conflict_escalated": {
      const targetTaskId = taskId ?? readStr(payload.incoming_task_id) ?? readStr(payload.counterparty_task_id);
      const parentTaskId = readStr(payload.parent_task_id);
      const branch = readStr(payload.branch);
      const targetBranch = readStr(payload.target_branch);
      const mergeStage: TaskMergeStage = ev.event_type === "worktree.merge_started" ? "merging" : ev.event_type === "worktree.merged" || ev.event_type === "worktree.merge_conflict_resolved" ? "merged" : ev.event_type === "worktree.merge_conflict_escalated" ? "escalated" : ev.event_type === "worktree.merge_failed"
          ? "failed" : "conflict_resolving";
      const msg = readStr(payload.summary) ?? readStr(payload.error) ?? (ev.event_type === "worktree.merge_started" ? branch && targetBranch ? `Merging ${branch} -> ${targetBranch}` : "Merging worktree branch" : ev.event_type === "worktree.merged" ? branch && targetBranch ? `Merged ${branch} -> ${targetBranch}`
            : "Worktree branch merged" : ev.event_type === "worktree.merge_failed" ? "Worktree merge failed" : ev.event_type === "worktree.merge_conflict_resolved" ? "Worktree conflict resolved jointly" : ev.event_type === "worktree.merge_conflict_escalated" ? "Worktree conflict escalated for review"
          : "Resolving worktree merge conflict");
      if (targetTaskId && next.tasks[targetTaskId]) {
        const cur = next.tasks[targetTaskId];
        next.tasks[targetTaskId] = { ...cur, phase: "merging", merge_status: mergeStage, last_progress: msg };
      }
      if (parentTaskId && parentTaskId !== targetTaskId && next.tasks[parentTaskId]) {
        const curParent = next.tasks[parentTaskId];
        const mergedCount = typeof payload.merged_child_count === "number" ? payload.merged_child_count : undefined;
        const totalCount = typeof payload.total_child_count === "number" ? payload.total_child_count : undefined;
        const parentMsg = mergedCount !== undefined && totalCount !== undefined && totalCount > 0 ? `${msg} (${mergedCount}/${totalCount})` : msg;
        next.tasks[parentTaskId] = { ...curParent, phase: "merging", merge_status: mergeStage, last_progress: parentMsg };
      }
      break;
    }
  }

  return next;
}

export function replayAuditEvents(
  initialTaskSeed: Array<{ id: string; title: string; status?: TaskStatus }>,
  events: AuditEvent[], cursorIndex: number
): ReplayStateSnapshot {
  let state = createInitialReplaySnapshot(initialTaskSeed);
  const clamped = Math.max(-1, Math.min(cursorIndex, events.length - 1));
  for (let i = 0; i <= clamped; i++) { state = applyAuditEventToSnapshot(state, events[i]); }
  return state;
}
