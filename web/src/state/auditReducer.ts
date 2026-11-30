import type {
  AgentStatus,
  ApprovalStatus,
  AuditEvent,
  RunStatus,
  TaskStatus,
} from "../types";

export interface ReplayTaskSnapshot {
  id: string;
  title: string;
  status: TaskStatus;
  assigned_agent_id?: string | null;
  last_progress?: string;
}

export interface ReplayStateSnapshot {
  seq: number;
  timestamp: string;
  runStatus: RunStatus;
  currentWave: number;
  tasks: Record<string, ReplayTaskSnapshot>;
  activeLeases: Record<string, { id: string; task_id: string; agent_id: string; glob: string }>;
  pendingApprovals: Record<string, { id: string; title: string; kind: string }>;
  agents: Record<string, { id: string; status: AgentStatus }>;
  discussionCount: number;
  contextVersion: Record<string, number>;
  recentEventTypes: string[];
}

export function createInitialReplaySnapshot(
  taskSeed: Array<{ id: string; title: string; status?: TaskStatus }>
): ReplayStateSnapshot {
  const tasks: Record<string, ReplayTaskSnapshot> = {};
  for (const t of taskSeed) {
    tasks[t.id] = {
      id: t.id,
      title: t.title,
      status: t.status ?? "backlog",
    };
  }
  return {
    seq: 0,
    timestamp: "",
    runStatus: "pending",
    currentWave: 0,
    tasks,
    activeLeases: {},
    pendingApprovals: {},
    agents: {},
    discussionCount: 0,
    contextVersion: {},
    recentEventTypes: [],
  };
}

export function applyAuditEventToSnapshot(
  prev: ReplayStateSnapshot,
  ev: AuditEvent
): ReplayStateSnapshot {
  const next: ReplayStateSnapshot = {
    ...prev,
    seq: ev.seq,
    timestamp: ev.created_at,
    tasks: { ...prev.tasks },
    activeLeases: { ...prev.activeLeases },
    pendingApprovals: { ...prev.pendingApprovals },
    agents: { ...prev.agents },
    contextVersion: { ...prev.contextVersion },
    recentEventTypes: [...prev.recentEventTypes.slice(-5), ev.event_type],
  };

  const payload = ev.payload ?? {};
  const taskId = ev.task_id ?? (payload.task_id as string | undefined);

  switch (ev.event_type) {
    case "run.started":
    case "run.resumed":
      next.runStatus = "running";
      break;
    case "run.paused":
      next.runStatus = "paused";
      break;
    case "run.wave_started": {
      const waveIdx = Number(payload.wave_index ?? next.currentWave);
      if (!Number.isNaN(waveIdx)) next.currentWave = waveIdx;
      next.runStatus = "running";
      break;
    }
    case "run.completed":
      next.runStatus = "completed";
      break;
    case "run.failed":
      next.runStatus = "failed";
      break;
    case "run.cancelled":
      next.runStatus = "cancelled";
      break;
    case "task.created":
      if (taskId) {
        next.tasks[taskId] = {
          id: taskId,
          title: String(payload.title ?? taskId),
          status: (payload.status as TaskStatus) ?? "backlog",
        };
      }
      break;
    case "task.updated":
      if (taskId) {
        const cur = next.tasks[taskId] ?? { id: taskId, title: taskId, status: "ready" };
        next.tasks[taskId] = {
          ...cur,
          title: (payload.title as string) ?? cur.title,
          status: (payload.status as TaskStatus) ?? cur.status,
        };
      }
      break;
    case "task.claimed":
    case "run.step_started":
      if (taskId) {
        const cur = next.tasks[taskId] ?? { id: taskId, title: taskId, status: "running" };
        next.tasks[taskId] = {
          ...cur,
          status: ev.event_type === "task.claimed" ? "claimed" : "running",
          assigned_agent_id: ev.agent_id ?? (payload.agent_id as string | undefined) ?? cur.assigned_agent_id,
        };
      }
      break;
    case "task.progress":
      if (taskId) {
        const cur = next.tasks[taskId] ?? { id: taskId, title: taskId, status: "running" };
        next.tasks[taskId] = {
          ...cur,
          status: "running",
          last_progress: String(payload.message ?? ""),
        };
      }
      break;
    case "task.handoff":
    case "run.step_completed":
      if (taskId) {
        const cur = next.tasks[taskId] ?? { id: taskId, title: taskId, status: "done" };
        const st = (payload.task_status as TaskStatus) ?? "done";
        next.tasks[taskId] = {
          ...cur,
          status: st,
          last_progress: String(payload.handoff_summary ?? payload.diff_summary ?? cur.last_progress ?? ""),
        };
      }
      break;
    case "task.failed":
      if (taskId) {
        const cur = next.tasks[taskId] ?? { id: taskId, title: taskId, status: "failed" };
        next.tasks[taskId] = {
          ...cur,
          status: "failed",
          last_progress: String(payload.reason ?? payload.error ?? "Failed"),
        };
      }
      break;
    case "lease.acquired": {
      const leaseId = String(payload.lease_id ?? ev.id);
      next.activeLeases[leaseId] = {
        id: leaseId,
        task_id: taskId ?? "",
        agent_id: ev.agent_id ?? "",
        glob: String(payload.glob_pattern ?? "**/*"),
      };
      break;
    }
    case "lease.released":
    case "lease.expired": {
      const leaseId = String(payload.lease_id ?? "");
      if (leaseId) delete next.activeLeases[leaseId];
      break;
    }
    case "discussion.message_posted":
      next.discussionCount += 1;
      break;
    case "approval.requested": {
      const appId = String(payload.approval_id ?? ev.id);
      next.pendingApprovals[appId] = {
        id: appId,
        title: String(payload.title ?? "Approval Requested"),
        kind: String(payload.kind ?? "custom"),
      };
      if (taskId && next.tasks[taskId]) {
        next.tasks[taskId] = { ...next.tasks[taskId], status: "in_review" };
      }
      break;
    }
    case "approval.resolved": {
      const appId = String(payload.approval_id ?? "");
      if (appId) delete next.pendingApprovals[appId];
      const decision = payload.status as ApprovalStatus | undefined;
      if (taskId && next.tasks[taskId]) {
        next.tasks[taskId] = {
          ...next.tasks[taskId],
          status: decision === "rejected" ? "blocked" : "done",
        };
      }
      break;
    }
    case "context.doc_updated":
    case "context.patch_resolved": {
      const docId = String(payload.doc_id ?? "doc");
      next.contextVersion[docId] = Number(payload.version ?? (next.contextVersion[docId] ?? 1) + 1);
      break;
    }
    case "agent.registered":
    case "agent.heartbeat":
      if (ev.agent_id) {
        next.agents[ev.agent_id] = {
          id: ev.agent_id,
          status: (payload.status as AgentStatus) ?? "idle",
        };
      }
      break;
    case "agent.offline":
      if (ev.agent_id) {
        next.agents[ev.agent_id] = { id: ev.agent_id, status: "offline" };
      }
      break;
  }

  return next;
}

export function replayAuditEvents(
  initialTaskSeed: Array<{ id: string; title: string; status?: TaskStatus }>,
  events: AuditEvent[],
  cursorIndex: number
): ReplayStateSnapshot {
  let state = createInitialReplaySnapshot(initialTaskSeed);
  const clamped = Math.max(-1, Math.min(cursorIndex, events.length - 1));
  for (let i = 0; i <= clamped; i++) {
    state = applyAuditEventToSnapshot(state, events[i]);
  }
  return state;
}
