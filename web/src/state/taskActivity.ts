import type {
  AuditEvent,
  ConversationRunState,
  TaskLiveActivity,
  TaskNode,
  WorkflowRun,
} from "../types";
import { applyAuditEventToActivity } from "../utils/modelPresets";

export interface DerivedTaskActivities {
  taskActivityById: Record<string, TaskLiveActivity>;
  runTaskActivityByKey: Record<string, TaskLiveActivity>;
}

/**
 * Reconciles a derived `TaskLiveActivity` against authoritative task & run states so stale
 * "Executing / Decomposing" or falsely-failed sibling badges cannot persist across terminal
 * transitions, run failures, or page reloads.
 */
export function reconcileTaskActivity(
  act: TaskLiveActivity,
  taskById: Map<string, Pick<TaskNode, "id" | "status">>,
  runById: Map<string, Pick<WorkflowRun, "id" | "status">>,
  decomposingTaskIds: Record<string, boolean>
): TaskLiveActivity {
  const task = taskById.get(act.taskId);

  if (!act.active) {
    if (
      act.phase === "executing" &&
      (act.conversationState === "failed" || Boolean(act.error)) &&
      task &&
      task.status !== "failed"
    ) {
      return {
        ...act,
        conversationState:
          task.status === "cancelled" ? "RUN_STATE_CANCELLING" : "RUN_STATE_IDLE",
        error: undefined,
      };
    }
    return act;
  }

  if (act.phase === "decomposing" && decomposingTaskIds[act.taskId]) {
    return act;
  }

  if (act.runId) {
    const r = runById.get(act.runId);
    if (
      r &&
      (r.status === "completed" ||
        r.status === "failed" ||
        r.status === "cancelled" ||
        r.status === "paused")
    ) {
      // Only label a task's conversation as "failed" if the task itself is failed (or unknown during execution).
      // Cleanly released/completed sibling tasks in a failed or cancelled run settle to IDLE.
      const nextConvState: ConversationRunState =
        task?.status === "done"
          ? "RUN_STATE_IDLE"
          : task?.status === "failed"
          ? "failed"
          : r.status === "cancelled" || task?.status === "cancelled"
          ? "RUN_STATE_CANCELLING"
          : r.status === "failed" && !task && act.phase === "executing"
          ? "failed"
          : "RUN_STATE_IDLE";
      return {
        ...act,
        active: false,
        conversationState: nextConvState,
        error: nextConvState === "failed" ? act.error : undefined,
      };
    }
  }

  if (act.phase === "decomposing") {
    if (task && (task.status === "done" || task.status === "cancelled" || task.status === "failed")) {
      return {
        ...act,
        active: false,
        conversationState: task.status === "failed" ? "failed" : "RUN_STATE_IDLE",
      };
    }
  }

  if (act.phase === "executing") {
    if (task && task.status !== "claimed" && task.status !== "running") {
      return {
        ...act,
        active: false,
        conversationState:
          task.status === "failed"
            ? "failed"
            : task.status === "cancelled"
            ? "RUN_STATE_CANCELLING"
            : "RUN_STATE_IDLE",
        error: task.status === "failed" ? act.error : undefined,
      };
    }
  }

  return act;
}

export function deriveTaskActivities(
  auditEvents: AuditEvent[],
  decomposingTaskIds: Record<string, boolean>,
  tasks: Array<Pick<TaskNode, "id" | "status">>,
  runs: Array<Pick<WorkflowRun, "id" | "status">>
): DerivedTaskActivities {
  const map: Record<string, TaskLiveActivity> = {};
  const runMap: Record<string, TaskLiveActivity> = {};
  const ordered = [...auditEvents].sort((a, b) => a.seq - b.seq);

  for (const ev of ordered) {
    if (ev.event_type === "run.decomposing_completed" && ev.run_id) {
      for (const [tid, act] of Object.entries(map)) {
        if (act.runId === ev.run_id && act.active && act.phase === "decomposing") {
          map[tid] = {
            ...act,
            active: false,
            conversationState: "RUN_STATE_IDLE",
            updatedAt: ev.created_at,
          };
        }
      }
      const prefix = `${ev.run_id}:`;
      for (const [key, act] of Object.entries(runMap)) {
        if (key.startsWith(prefix) && act.active && act.phase === "decomposing") {
          runMap[key] = {
            ...act,
            active: false,
            conversationState: "RUN_STATE_IDLE",
            updatedAt: ev.created_at,
          };
        }
      }
      continue;
    }

    if (
      (ev.event_type === "run.cancelled" ||
        ev.event_type === "run.failed" ||
        ev.event_type === "run.completed") &&
      ev.run_id
    ) {
      const terminalConvState = (phase: TaskLiveActivity["phase"]): ConversationRunState => {
        if (ev.event_type === "run.cancelled") return "RUN_STATE_CANCELLING";
        if (ev.event_type === "run.failed" && phase === "executing") return "failed";
        return "RUN_STATE_IDLE";
      };
      for (const [tid, act] of Object.entries(map)) {
        if (act.runId === ev.run_id && act.active) {
          map[tid] = {
            ...act,
            active: false,
            conversationState: terminalConvState(act.phase),
            updatedAt: ev.created_at,
          };
        }
      }
      const prefix = `${ev.run_id}:`;
      for (const [key, act] of Object.entries(runMap)) {
        if (key.startsWith(prefix) && act.active) {
          runMap[key] = {
            ...act,
            active: false,
            conversationState: terminalConvState(act.phase),
            updatedAt: ev.created_at,
          };
        }
      }
      continue;
    }

    const taskId = ev.task_id;
    if (!taskId) continue;

    const nextTaskAct = applyAuditEventToActivity(map[taskId], ev);
    if (nextTaskAct) {
      map[taskId] = nextTaskAct;
    }

    if (ev.run_id) {
      const key = `${ev.run_id}:${taskId}`;
      const nextRunAct = applyAuditEventToActivity(runMap[key], ev);
      if (nextRunAct) {
        runMap[key] = nextRunAct;
      }
    }
  }

  for (const [taskId, active] of Object.entries(decomposingTaskIds)) {
    if (!active) continue;
    const existing = map[taskId];
    if (!existing || !existing.active || existing.phase !== "decomposing") {
      map[taskId] = {
        taskId,
        phase: "decomposing",
        active: true,
        provider: existing?.provider,
        transport: existing?.transport,
        model: existing?.model,
        requestedModel: existing?.requestedModel,
        effectiveModel: existing?.effectiveModel,
        actualModel: existing?.actualModel,
        fallbackUsed: existing?.fallbackUsed,
        fallbackFrom: existing?.fallbackFrom,
        fallbackReason: existing?.fallbackReason,
        conversationId: existing?.conversationId,
        conversationState:
          existing?.conversationState === "RUN_STATE_RUNNING"
            ? "RUN_STATE_RUNNING"
            : "starting",
        summary: existing?.summary,
        message: existing?.message,
        createdSubtasks: existing?.createdSubtasks,
        sharedConversation: existing?.sharedConversation,
        sharedParentTaskId: existing?.sharedParentTaskId,
        sharedSiblingCount: existing?.sharedSiblingCount,
        inheritedFromParent: existing?.inheritedFromParent,
        error: undefined,
        updatedAt: existing?.updatedAt ?? new Date().toISOString(),
      };
    }
  }

  const taskById = new Map(tasks.map((t) => [t.id, t]));
  const runById = new Map(runs.map((r) => [r.id, r]));

  for (const [tid, act] of Object.entries(map)) {
    map[tid] = reconcileTaskActivity(act, taskById, runById, decomposingTaskIds);
  }
  for (const [key, act] of Object.entries(runMap)) {
    runMap[key] = reconcileTaskActivity(act, taskById, runById, decomposingTaskIds);
  }

  return { taskActivityById: map, runTaskActivityByKey: runMap };
}
