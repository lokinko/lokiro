import type {
  AgentProvider,
  AgentTransport,
  ApprovalRequest,
  AuditEvent,
  ConversationRunState,
  DiscussionChannel,
  DiscussionMessage,
  TaskActivityPhase,
  TaskLiveActivity,
  TaskNode,
  TaskSessionDetail,
  TaskSessionSummary,
  WorkflowRun,
  Workspace,
  WorkspaceSessionGroup,
  WorkspaceTaskCounts,
  WorktreeMergeConflict,
} from "../types";
import { deriveTaskActivities } from "../state/taskActivity";
import { resolveReadableTaskTitle } from "./taskTitle";
import { normalizeWorkingPath } from "./workspacePath";

/**
 * Returns `true` when an error indicates the connected Lokiro server predates
 * the new workspace-session REST endpoints (404 / 405 / 501 / non-JSON SPA fallback).
 */
export function isSessionEndpointUnsupported(err: unknown): boolean {
  if (!err || typeof err !== "object") return false;
  const status = (err as { status?: unknown }).status;
  const code = (err as { code?: unknown }).code;
  return (
    status === 404 ||
    status === 405 ||
    status === 501 ||
    code === "NON_JSON_RESPONSE"
  );
}

export interface WorkspaceSessionSourceData {
  workspace: Workspace;
  tasks: TaskNode[];
  runs: WorkflowRun[];
  approvals: ApprovalRequest[];
  auditEvents: AuditEvent[];
  decomposingTaskIds?: Record<string, boolean>;
  worktreeConflicts?: WorktreeMergeConflict[];
}

function asNonEmptyString(val: unknown): string | null {
  if (typeof val !== "string") return null;
  const trimmed = val.trim();
  return trimmed.length > 0 ? trimmed : null;
}

function isoMillis(ts?: string | null): number {
  if (!ts) return 0;
  const parsed = Date.parse(ts);
  return Number.isFinite(parsed) ? parsed : 0;
}

function isTaskChannel(ch: DiscussionChannel, taskId: string): boolean {
  if (ch.participant_task_ids.includes(taskId)) return true;
  if (ch.name === `task:${taskId}`) return true;
  if (ch.name.startsWith(`handoff:${taskId}->`) || ch.name.endsWith(`->${taskId}`)) {
    return true;
  }
  return false;
}

/**
 * Pure local builder for `WorkspaceSessionGroup[]` used both for offline Demo Mode
 * and for graceful degradation when the backend server does not yet expose
 * `GET /api/v1/workspaces/sessions`.
 */
export function buildFallbackWorkspaceSessionGroups(
  sources: readonly WorkspaceSessionSourceData[],
  options: { includeDone?: boolean; limitPerWorkspace?: number } = {}
): WorkspaceSessionGroup[] {
  const includeDone = options.includeDone ?? true;

  const groupsWithTs = sources.map((src) => {
    const normalizedRoot = normalizeWorkingPath(src.workspace.root_path);
    const { taskActivityById } = deriveTaskActivities(
      src.auditEvents,
      src.decomposingTaskIds ?? {},
      src.tasks,
      src.runs,
      src.worktreeConflicts ?? []
    );

    const activeRun =
      src.runs
        .filter((r) => r.status === "running" || r.status === "waiting_approval")
        .sort((a, b) => isoMillis(b.created_at) - isoMillis(a.created_at))[0] ??
      [...src.runs].sort((a, b) => isoMillis(b.created_at) - isoMillis(a.created_at))[0] ??
      null;

    const childCountByParent = new Map<string, number>();
    for (const task of src.tasks) {
      if (task.status !== "cancelled" && task.parent_task_id) {
        childCountByParent.set(
          task.parent_task_id,
          (childCountByParent.get(task.parent_task_id) ?? 0) + 1
        );
      }
    }

    const pendingApprovalsByTask = new Map<string, number>();
    for (const appr of src.approvals) {
      if (appr.status === "pending" && appr.task_id) {
        pendingApprovalsByTask.set(
          appr.task_id,
          (pendingApprovalsByTask.get(appr.task_id) ?? 0) + 1
        );
      }
    }

    const counts: WorkspaceTaskCounts = {
      total: 0,
      active: 0,
      in_review: 0,
      done: 0,
      blocked: 0,
    };

    const summaries: TaskSessionSummary[] = [];
    let wsLastActivity = src.workspace.updated_at;

    for (const task of src.tasks) {
      const act = taskActivityById[task.id];
      const meta = (task.metadata ?? {}) as Record<string, unknown>;
      const metaConvId =
        asNonEmptyString(meta.shared_conversation_id) ??
        asNonEmptyString(meta.parent_conversation_id) ??
        asNonEmptyString(meta.decomposition_conversation_id);
      const conversationId = act?.conversationId ?? metaConvId;
      const active =
        Boolean(act?.active) || task.status === "claimed" || task.status === "running";
      const phase =
        act?.phase ??
        (task.status === "claimed" || task.status === "running" ? "executing" : null);
      const conversationState =
        act?.conversationState ??
        (active ? "RUN_STATE_RUNNING" : conversationId ? "RUN_STATE_IDLE" : null);

      const lastActivityAt =
        act?.updatedAt && isoMillis(act.updatedAt) > isoMillis(task.updated_at)
          ? act.updatedAt
          : task.updated_at;

      if (isoMillis(lastActivityAt) > isoMillis(wsLastActivity)) {
        wsLastActivity = lastActivityAt;
      }

      counts.total += 1;
      if (active) counts.active += 1;
      if (task.status === "in_review") counts.in_review += 1;
      if (task.status === "done") counts.done += 1;
      if (task.status === "blocked") counts.blocked += 1;

      if (!includeDone && (task.status === "done" || task.status === "cancelled")) {
        continue;
      }

      const summary: TaskSessionSummary = {
        task,
        conversation_id: conversationId ?? null,
        conversation_state: conversationState,
        phase,
        active,
        provider:
          (act?.provider as AgentProvider | undefined) ??
          task.preferred_provider ??
          (asNonEmptyString(meta.shared_conversation_provider) as AgentProvider | null) ??
          null,
        transport:
          (act?.transport as AgentTransport | undefined) ??
          (asNonEmptyString(meta.shared_conversation_transport) as AgentTransport | null) ??
          null,
        model:
          act?.actualModel ??
          act?.effectiveModel ??
          act?.model ??
          asNonEmptyString(meta.model) ??
          null,
        shared_conversation:
          Boolean(act?.sharedConversation) ||
          Boolean(asNonEmptyString(meta.shared_conversation_id)) ||
          Boolean(asNonEmptyString(meta.parent_conversation_id)),
        shared_parent_task_id:
          act?.sharedParentTaskId ??
          asNonEmptyString(meta.shared_context_group) ??
          task.parent_task_id ??
          null,
        child_count: childCountByParent.get(task.id) ?? 0,
        pending_approvals: pendingApprovalsByTask.get(task.id) ?? 0,
        latest_summary:
          act?.summary ??
          act?.message ??
          asNonEmptyString(meta.decomposition_summary) ??
          null,
        last_activity_at: lastActivityAt,
      };
      summaries.push(summary);
    }

    summaries.sort((a, b) => {
      if (a.active !== b.active) return a.active ? -1 : 1;
      const diff = isoMillis(b.last_activity_at) - isoMillis(a.last_activity_at);
      if (diff !== 0) return diff;
      return b.task.priority - a.task.priority;
    });

    const limitedTasks =
      options.limitPerWorkspace !== undefined
        ? summaries.slice(0, options.limitPerWorkspace)
        : summaries;

    const group: WorkspaceSessionGroup = {
      workspace: src.workspace,
      normalized_root_path: normalizedRoot,
      task_counts: counts,
      active_run_id: activeRun?.id ?? null,
      tasks: limitedTasks,
    };

    return { lastTs: isoMillis(wsLastActivity), group };
  });

  groupsWithTs.sort((a, b) => b.lastTs - a.lastTs);
  return groupsWithTs.map((item) => item.group);
}

/**
 * Pure local builder for `TaskSessionDetail` used in Demo Mode and fallback mode.
 */
export function buildFallbackTaskSessionDetail(params: {
  workspace: Workspace;
  task: TaskNode;
  allTasks: readonly TaskNode[];
  channels: readonly DiscussionChannel[];
  messagesByChannel: Record<string, DiscussionMessage[]>;
  auditEvents: readonly AuditEvent[];
  approvals: readonly ApprovalRequest[];
}): TaskSessionDetail {
  const { workspace, task, allTasks, channels, messagesByChannel, auditEvents, approvals } = params;
  const parentTask = task.parent_task_id
    ? allTasks.find((t) => t.id === task.parent_task_id) ?? null
    : null;
  const childTasks = allTasks.filter(
    (t) => t.parent_task_id === task.id && t.status !== "cancelled"
  );
  const taskChannels = channels.filter((ch) => isTaskChannel(ch, task.id));
  const messages: DiscussionMessage[] = [];
  for (const ch of taskChannels) {
    messages.push(...(messagesByChannel[ch.id] ?? []));
  }
  messages.sort((a, b) => isoMillis(a.created_at) - isoMillis(b.created_at));

  const events = auditEvents
    .filter((ev) => ev.task_id === task.id)
    .sort((a, b) => a.seq - b.seq);

  const pendingApprovals = approvals.filter(
    (a) => a.status === "pending" && a.task_id === task.id
  );

  const meta = (task.metadata ?? {}) as Record<string, unknown>;
  const eventConvId = [...events]
    .reverse()
    .map((ev) => asNonEmptyString(ev.payload?.conversation_id))
    .find(Boolean);
  const activeConversationId =
    eventConvId ??
    asNonEmptyString(meta.shared_conversation_id) ??
    asNonEmptyString(meta.parent_conversation_id) ??
    asNonEmptyString(meta.decomposition_conversation_id) ??
    null;

  return {
    workspace,
    task,
    parent_task: parentTask,
    child_tasks: childTasks,
    active_conversation_id: activeConversationId,
    shared_session: null,
    channels: taskChannels,
    messages,
    events,
    pending_approvals: pendingApprovals,
  };
}

/**
 * Filters workspace session groups across workspace names, normalized working paths,
 * task titles, and task IDs.
 */
export function filterWorkspaceSessionGroups(
  groups: readonly WorkspaceSessionGroup[],
  query: string,
  includeDone = true
): WorkspaceSessionGroup[] {
  const q = query.trim().toLowerCase();

  return groups
    .map((group) => {
      const wsMatches =
        !q ||
        group.workspace.name.toLowerCase().includes(q) ||
        group.normalized_root_path.toLowerCase().includes(q) ||
        group.workspace.root_path.toLowerCase().includes(q) ||
        group.workspace.id.toLowerCase().includes(q);

      const filteredTasks = group.tasks.filter((item) => {
        if (!includeDone && (item.task.status === "done" || item.task.status === "cancelled")) {
          return false;
        }
        if (!q || wsMatches) return true;
        const resolved = resolveReadableTaskTitle(item.task);
        return (
          item.task.title.toLowerCase().includes(q) ||
          resolved.displayTitle.toLowerCase().includes(q) ||
          resolved.fullTitle.toLowerCase().includes(q) ||
          item.task.id.toLowerCase().includes(q) ||
          item.task.description.toLowerCase().includes(q) ||
          (item.conversation_id?.toLowerCase().includes(q) ?? false) ||
          (item.model?.toLowerCase().includes(q) ?? false)
        );
      });

      if (!wsMatches && filteredTasks.length === 0) {
        return null;
      }

      return {
        ...group,
        tasks: filteredTasks,
      };
    })
    .filter((g): g is WorkspaceSessionGroup => g !== null);
}

/**
 * Converts a `TaskSessionSummary` (plus optional live local `TaskLiveActivity` when viewing
 * the active workspace) into a `TaskLiveActivity` accepted by `TaskConversationBadge`.
 */
export function summaryToLiveActivity(
  summary: TaskSessionSummary,
  localActivity?: TaskLiveActivity
): TaskLiveActivity | null {
  if (localActivity) {
    return {
      ...localActivity,
      conversationId: localActivity.conversationId ?? summary.conversation_id ?? undefined,
      sharedConversation: localActivity.sharedConversation ?? summary.shared_conversation,
      sharedParentTaskId:
        localActivity.sharedParentTaskId ?? summary.shared_parent_task_id ?? undefined,
      model: localActivity.model ?? summary.model ?? undefined,
    };
  }
  if (
    !summary.conversation_id &&
    !summary.active &&
    !summary.model &&
    !summary.conversation_state &&
    summary.phase !== "merging" &&
    summary.phase !== "optimizing"
  ) {
    return null;
  }
  const convState = summary.conversation_state as ConversationRunState | undefined;
  const phase: TaskActivityPhase =
    summary.phase === "decomposing" ||
    summary.phase === "merging" ||
    summary.phase === "optimizing" ||
    summary.phase === "executing"
      ? summary.phase
      : "executing";
  return {
    taskId: summary.task.id,
    phase,
    active: summary.active,
    stepRole: phase === "optimizing" ? "parent_rollup" : undefined,
    mergeStatus:
      phase === "merging"
        ? summary.active
          ? "merging"
          : convState === "failed"
          ? "failed"
          : "merged"
        : undefined,
    provider: summary.provider ?? undefined,
    transport: summary.transport ?? undefined,
    model: summary.model ?? undefined,
    conversationId: summary.conversation_id ?? undefined,
    conversationState: convState,
    summary: summary.latest_summary ?? undefined,
    sharedConversation: summary.shared_conversation,
    sharedParentTaskId: summary.shared_parent_task_id ?? undefined,
    updatedAt: summary.last_activity_at,
  };
}
