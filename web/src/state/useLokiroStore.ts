import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ApiError, lokiroApi } from "../api/client";
import { LokiroEventStream, type WsConnectionState } from "../api/ws";
import {
  MAX_CHILDREN_PER_PARENT, type AgentInfo, type AntigravityModelsResponse, type AntigravityProjectInfo, type ApprovalAiSummary, type ApprovalRequest, type AuditEvent, type BindTodoWorkspaceRequest, type BindTodoWorkspaceResponse, type CompileOptions, type CompiledPlan, type ConnectorProfile, type ConnectorsStatusResponse, type ConsoleTab, type ContextPatchProposal, type CreateConnectorProfileRequest, type CreateContextDocRequest,
  type CreateEdgeRequest,
  type CreateSubtaskRequest,
  type CreateTaskByPathRequest,
  type CreateTaskByPathResponse,
  type CreateTaskRequest,
  type CreateTodoRequest,
  type CreateWorkspaceRequest,
  type DashboardSettings,
  type DashboardSnapshot,
  type DecomposeBatchRequest,
  type DecomposeTaskRequest,
  type DiscussionChannel,
  type DiscussionMessage,
  type ExecuteTodoRequest,
  type ExecuteTodoResponse,
  type ExecutionMode,
  type FileLease,
  type GenerateTaskTitleRequest,
  type GenerateTaskTitleResponse,
  type InitConnectorsRequest,
  type InitConnectorsResponse,
  type ListTodosQuery,
  type LlmUsageRecord,
  type MasterContextDoc,
  type MasterContextRevision,
  type PostChannelMessageRequest,
  type RecoverRunOptions,
  type ResolveApprovalRequest,
  type ResolvePatchProposalRequest,
  type ResolveWorkspaceProjectRequest,
  type ResolveWorkspaceProjectResponse,
  type ResolveWorkspaceRequest,
  type ResolveWorkspaceResult,
  type RunMode,
  type RunStep,
  type RunTodoRequest,
  type StartRunRequest,
  type SummarizeApprovalRequest,
  type SummarizePendingApprovalsRequest,
  type TaskContextPacketPreview,
  type TaskEdge,
  type TaskNode,
  type TaskScheduleConfig,
  type TaskScheduleView,
  type TodoItemWithWorkspace,
  type TodoPriority,
  type TodoStatus,
  type TodoWorkspaceFilter,
  type TriggerScheduleResponse,
  type UpdateConnectorProfileRequest,
  type UpdateContextDocRequest,
  type UpdateTaskRequest,
  type UpdateTodoRequest,
  type UpdateWorkspaceRequest,
  type ValidateScheduleRequest,
  type ValidateScheduleResponse,
  type WorkflowRun,
  type Workspace,
  type WorkspaceAntigravityBinding,
  type WorkspaceArchMapPreview,
  type WorktreeMergeConflict,
} from "../types";
import { compilePlanLocally, createDemoSnapshot, makeUsageRecord, type DemoWorkspaceSlice } from "./demoData";
import { aggregateDashboardLocally, estimateUsageCost, loadDashboardSettings, saveDashboardSettings } from "../utils/dashboardAggregator";
import {
  applyBindTodoWorkspaceLocally, buildTodoWorkspaceBinding, resolveTodoWorkspaceId,
} from "../utils/todoWorkspace";
import {
  ANTIGRAVITY_STANDALONE_PROJECT_ID, antigravityProjectPathMatches, deriveWorkspaceAntigravityBinding, deriveWorkspaceNameFromPath, findWorkspaceByWorkingPath, isStandaloneAntigravityProjectId, normalizeWorkingPath, workingPathKey,
} from "../utils/workspacePath";
import { collectCascadeDeleteTaskIds } from "../utils/taskHierarchy";
import { compactLocalTaskTitle, mergePreservedTaskDescription } from "../utils/taskTitle";
import { extractDialogueEscalationInfo, normalizeExecutionMode, normalizeRunMode } from "../utils/runMode";
import { priorityLevelToWeight } from "../utils/taskPriority";
import { isScheduleConfigLike, normalizeScheduleConfig, validateScheduleLocal } from "../utils/taskSchedule";
import { applyAntigravityModelsToPresets } from "../utils/modelPresets";
import {
  applyAuditEventToRunSteps,
  applyAuditEventToTasks,
  applyOfflineResumeRunState,
  applyOfflineUpdateRunExecutionMode,
  deriveTaskActivities,
  sumRecoveryReportActions,
} from "./taskActivity";
import {
  computeWorkspaceSummary, createWorkspaceSwitchResetState, DEFAULT_MAX_CACHED_AUDIT_EVENTS, mergeWorkspaceAuditEvents, persistActiveWorkspaceId, pruneWorkspaceSummaries, readPersistedWorkspaceId, readTabFromSearch, readTaskIdFromSearch, readWorkspaceIdFromSearch, resolveInitialWorkspaceId, syncNavigationStateToUrl, syncWorkspaceIdToUrl, WorkspaceSwitchCoordinator, type WorkspaceSummary,
} from "./workspaceSync";
import { getCurrentLocale, tFor } from "../i18n";

const tr = (zh: string, en: string) => tFor(getCurrentLocale(), zh, en);
const MAX_CACHED_AUDIT_EVENTS = DEFAULT_MAX_CACHED_AUDIT_EVENTS;

function normalizeProjectIdInput(raw?: string | null): string | null {
  const trimmed = raw?.trim() || "";
  if (!trimmed) return null;
  return isStandaloneAntigravityProjectId(trimmed) ? ANTIGRAVITY_STANDALONE_PROJECT_ID : trimmed;
}

export type BackendMode = "connecting" | "live" | "offline-demo";
export type ThemeMode = "dark" | "light";
export interface ToastAction { label: string; onClick: () => void; }
export interface ToastMessage { id: number; kind: "info" | "error" | "success"; text: string; action?: ToastAction; durationMs?: number; }
export interface NotifyOptions { action?: ToastAction; durationMs?: number; }

function isServerUnreachable(err: unknown): boolean {
  if (err instanceof ApiError) { return (err.status === 0 || err.status === 502 || err.status === 503 || err.status === 504); }
  return true;
}

function isEndpointUnsupported(err: unknown): boolean {
  if (!err || typeof err !== "object") return false;
  const status = (err as { status?: unknown }).status;
  const code = (err as { code?: unknown }).code;
  return status === 404 || status === 405 || status === 501 || code === "NON_JSON_RESPONSE";
}

function makeId(prefix: string): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") { return `${prefix}-${crypto.randomUUID().slice(0, 8)}`; }
  return `${prefix}-${Math.random().toString(36).slice(2, 10)}`;
}

/** Upsert incoming records by `id`, preserving order of existing rows and appending new ones. */
function upsertById<T extends { id: string }>(prev: T[], incoming: readonly T[]): T[] {
  if (incoming.length === 0) return prev;
  const incomingById = new Map(incoming.map((item) => [item.id, item]));
  const updated = prev.map((item) => incomingById.get(item.id) ?? item);
  const existingIds = new Set(prev.map((item) => item.id));
  const appended = incoming.filter((item) => !existingIds.has(item.id));
  return appended.length > 0 ? [...updated, ...appended] : updated;
}

const TASK_REFRESH_EVENTS = new Set([
  "orchestrator.step_dispatched", "task.created", "task.subtask_created", "task.updated", "task.deleted", "task.edge_deleted", "task.claimed", "task.handoff", "task.completed", "task.released", "task.failed", "task.decompose_completed", "task.decompose_failed", "task.schedule_updated", "task.schedule_triggered", "task.schedule_skipped", "task.schedule_failed", "approval.requested", "approval.resolved",
  "approval.summarized", "approval.continued", "turbo.review_started", "turbo.review_decided", "turbo.review_escalated", "run.execution_mode_changed", "dialogue.triage_evaluated", "dialogue.clarification_replied", "dialogue.context_appended", "dialogue.task_adjusted", "dialogue.escalated", "worktree.merge_started", "worktree.merged", "worktree.merge_conflict", "worktree.merge_conflict_resolved", "worktree.merge_conflict_escalated", "worktree.merge_failed", "worktree.removed",
]);
const SCHEDULE_REFRESH_EVENTS = new Set(["task.schedule_updated", "task.schedule_triggered", "task.schedule_skipped", "task.schedule_failed", "task.deleted"]);
const APPROVAL_REFRESH_EVENTS = new Set(["worktree.merge_conflict_escalated", "worktree.merge_conflict_resolved", "task.updated", "task.deleted", "run.started", "run.mode_changed", "run.execution_mode_changed", "run.cancelled", "run.failed", "turbo.review_started", "turbo.review_decided", "turbo.review_escalated", "dialogue.escalated", "dialogue.clarification_replied"]);
const LEASE_AGENT_REFRESH_EVENTS = new Set(["task.claimed", "task.handoff", "task.completed", "task.released", "task.failed", "task.updated", "task.deleted", "run.step_recovered", "run.started", "run.cancelled", "run.failed", "run.completed"]);
const DASHBOARD_REFRESH_EVENTS = new Set(["telemetry.usage_recorded", "run.completed", "task.handoff", "task.completed"]);

export interface PendingWsRefreshBatch {
  tasks: boolean;
  schedules: boolean;
  approvals: boolean;
  leases: boolean;
  agents: boolean;
  worktreeConflicts: boolean;
  channels: boolean;
  channelIds: Set<string>;
  context: boolean;
  connectors: boolean;
  dashboard: boolean;
  todos: boolean;
  runId: string | null;
}

export function createEmptyPendingWsRefreshBatch(): PendingWsRefreshBatch {
  return {
    tasks: false,
    schedules: false,
    approvals: false,
    leases: false,
    agents: false,
    worktreeConflicts: false,
    channels: false,
    channelIds: new Set<string>(),
    context: false,
    connectors: false,
    dashboard: false,
    todos: false,
    runId: null,
  };
}

export function accumulateWsEventRefresh(
  batch: PendingWsRefreshBatch,
  ev: Pick<AuditEvent, "event_type" | "run_id" | "payload">,
  options: { activeRunId: string | null; activeTab: ConsoleTab }
): boolean {
  const et = ev.event_type;
  const progressTransitioned =
    et === "task.progress" &&
    (ev.payload?.transitioned_to_running === true || ev.payload?.status === "running");
  const shouldRefreshTasks = et.startsWith("run.") || et.startsWith("dialogue.") || TASK_REFRESH_EVENTS.has(et) || progressTransitioned;
  const shouldRefreshSchedules = SCHEDULE_REFRESH_EVENTS.has(et);
  const shouldRefreshApprovals = et.startsWith("approval.") || APPROVAL_REFRESH_EVENTS.has(et);
  const shouldRefreshLeases = et.startsWith("lease.") || LEASE_AGENT_REFRESH_EVENTS.has(et);
  const shouldRefreshAgents = et.startsWith("agent.") || LEASE_AGENT_REFRESH_EVENTS.has(et);
  const shouldRefreshWorktreeConflicts = et.startsWith("worktree.");
  const shouldRefreshChannels = et.startsWith("worktree.merge_conflict") || et === "discussion.message_posted";
  const channelId =
    et === "discussion.message_posted" && typeof ev.payload?.channel_id === "string"
      ? ev.payload.channel_id.trim()
      : "";
  const shouldRefreshContext = et.startsWith("context.");
  const shouldRefreshConnectors =
    et.startsWith("connector_profile.") || et === "connectors.models_refreshed";
  const shouldRefreshDashboard =
    options.activeTab === "dashboard" && DASHBOARD_REFRESH_EVENTS.has(et);
  const shouldRefreshTodos = et.startsWith("todo.");

  let dirty = false;
  if (shouldRefreshTasks) {
    batch.tasks = true;
    const viewedRunId = options.activeRunId;
    const targetRunId =
      viewedRunId && (!ev.run_id || ev.run_id === viewedRunId)
        ? viewedRunId
        : !viewedRunId && ev.run_id
        ? ev.run_id
        : null;
    if (targetRunId) batch.runId = targetRunId;
    dirty = true;
  }
  if (shouldRefreshSchedules) { batch.schedules = true; dirty = true; }
  if (shouldRefreshApprovals) { batch.approvals = true; dirty = true; }
  if (shouldRefreshLeases) { batch.leases = true; dirty = true; }
  if (shouldRefreshAgents) { batch.agents = true; dirty = true; }
  if (shouldRefreshWorktreeConflicts) { batch.worktreeConflicts = true; dirty = true; }
  if (shouldRefreshChannels) { batch.channels = true; dirty = true; }
  if (channelId) { batch.channelIds.add(channelId); dirty = true; }
  if (shouldRefreshContext) { batch.context = true; dirty = true; }
  if (shouldRefreshConnectors) { batch.connectors = true; dirty = true; }
  if (shouldRefreshDashboard) { batch.dashboard = true; dirty = true; }
  if (shouldRefreshTodos) { batch.todos = true; dirty = true; }
  return dirty;
}

/**
 * Deduplicates overlapping in-flight refreshes by resource key and coalesces
 * burst arrivals while a request is in flight into at most one trailing refresh.
 */
export class SingleFlightRefreshQueue {
  private readonly inFlight = new Set<string>();
  private readonly pendingNext = new Map<string, () => Promise<unknown>>();
  private generation = 0;

  reset(): void {
    this.generation += 1;
    this.inFlight.clear();
    this.pendingNext.clear();
  }

  isInFlight(key: string): boolean {
    return this.inFlight.has(key);
  }

  schedule(key: string, fn: () => Promise<unknown>): boolean {
    if (this.inFlight.has(key)) {
      this.pendingNext.set(key, fn);
      return false;
    }
    const gen = this.generation;
    this.inFlight.add(key);
    void Promise.resolve()
      .then(fn)
      .catch(() => {})
      .finally(() => {
        if (this.generation !== gen) return;
        this.inFlight.delete(key);
        const nextFn = this.pendingNext.get(key);
        if (nextFn) {
          this.pendingNext.delete(key);
          this.schedule(key, nextFn);
        }
      });
    return true;
  }
}

/** Only trigger full WS reconnect state resync on a genuine `reconnecting -> connected` recovery. */
export function shouldResyncOnWsStatusTransition(
  prevState: WsConnectionState,
  nextState: WsConnectionState
): boolean {
  return prevState === "reconnecting" && nextState === "connected";
}

export const ANTIGRAVITY_MODELS_REFRESH_COOLDOWN_MS = 15_000;
export const ANTIGRAVITY_MODELS_POLL_INTERVAL_MS = 60_000;

export function isAntigravityModelsEndpointUnsupported(err: unknown): boolean {
  return (
    err instanceof ApiError &&
    (err.status === 404 || err.status === 405 || err.status === 501)
  );
}

export interface RefreshAntigravityModelsOptions {
  silent?: boolean;
  force?: boolean;
  refresh?: boolean;
}

export interface AntigravityModelsRefreshOutcome {
  skipped?: boolean;
  source: "endpoint" | "connectors_fallback" | "skipped";
  models?: AntigravityModelsResponse;
  connectors?: ConnectorsStatusResponse;
}

export async function fetchAntigravityModelsWithFallback(params: {
  refresh: boolean;
  workspaceId?: string | null;
  listModels?: (p: { refresh?: boolean }) => Promise<AntigravityModelsResponse>;
  getConnectorsStatus?: (wsId: string, p: { refresh?: boolean }) => Promise<ConnectorsStatusResponse>;
}): Promise<AntigravityModelsRefreshOutcome> {
  const listModels = params.listModels ?? lokiroApi.listAntigravityModels;
  const getConnectorsStatus = params.getConnectorsStatus ?? lokiroApi.getConnectorsStatus;
  try {
    const models = await listModels({ refresh: params.refresh });
    return { source: "endpoint", models };
  } catch (err) {
    if (isAntigravityModelsEndpointUnsupported(err)) {
      const wsId = params.workspaceId?.trim();
      if (wsId) {
        const connectors = await getConnectorsStatus(wsId, { refresh: true });
        return { source: "connectors_fallback", connectors };
      }
      return { skipped: true, source: "skipped" };
    }
    throw err;
  }
}

/**
 * Single-flight coalescing + cooldown throttling controller for Antigravity model catalog refreshes.
 * Silent auto-triggers honor `cooldownMs` (~15s); `force: true` (or non-silent manual refresh)
 * bypasses cooldown and upgrades/queues behind any in-flight non-forced request.
 */
export class AntigravityModelsRefreshCoordinator {
  private readonly cooldownMs: number;
  private readonly now: () => number;
  private lastCompletedAt = 0;
  private inFlight: Promise<AntigravityModelsRefreshOutcome> | null = null;
  private inFlightForced = false;
  private pendingForcePromise: Promise<AntigravityModelsRefreshOutcome> | null = null;

  constructor(options: { cooldownMs?: number; now?: () => number } = {}) {
    this.cooldownMs = options.cooldownMs ?? ANTIGRAVITY_MODELS_REFRESH_COOLDOWN_MS;
    this.now = options.now ?? (() => Date.now());
  }

  reset(): void {
    this.lastCompletedAt = 0;
    this.pendingForcePromise = null;
  }

  isCoolingDown(nowTs = this.now()): boolean {
    return this.lastCompletedAt > 0 && nowTs - this.lastCompletedAt < this.cooldownMs;
  }

  markRefreshed(nowTs = this.now()): void {
    this.lastCompletedAt = nowTs;
  }

  run(
    opts: { silent?: boolean; force?: boolean },
    executor: (effectiveRefresh: boolean) => Promise<AntigravityModelsRefreshOutcome>
  ): Promise<AntigravityModelsRefreshOutcome> {
    const silent = Boolean(opts.silent);
    const force = Boolean(opts.force);
    const bypassCooldown = force || !silent;

    if (this.inFlight) {
      if (bypassCooldown && !this.inFlightForced) {
        if (!this.pendingForcePromise) {
          this.pendingForcePromise = this.inFlight
            .catch(() => ({ skipped: true as const, source: "skipped" as const }))
            .then(() => {
              this.pendingForcePromise = null;
              return this.start(true, () => executor(true));
            });
        }
        return this.pendingForcePromise;
      }
      return this.inFlight;
    }

    if (!bypassCooldown && this.isCoolingDown()) {
      return Promise.resolve({ skipped: true, source: "skipped" });
    }

    return this.start(bypassCooldown, () => executor(bypassCooldown));
  }

  private start(
    forced: boolean,
    fn: () => Promise<AntigravityModelsRefreshOutcome>
  ): Promise<AntigravityModelsRefreshOutcome> {
    this.inFlightForced = forced;
    let raw: Promise<AntigravityModelsRefreshOutcome>;
    try {
      raw = Promise.resolve(fn());
    } catch (err) {
      raw = Promise.reject(err);
    }
    const p = raw
      .then((res) => {
        if (!res.skipped) {
          this.lastCompletedAt = this.now();
        }
        return res;
      })
      .finally(() => {
        if (this.inFlight === p) {
          this.inFlight = null;
          this.inFlightForced = false;
        }
      });
    this.inFlight = p;
    return p;
  }
}

/**
 * Returns `false` when the already-fetched workspace audit tail (`windowLimit` latest events)
 * already covers the active run's events, avoiding a redundant per-run audit request.
 */
export function needsAdditionalRunAuditFetch(
  workspaceAudit: readonly Pick<AuditEvent, "run_id" | "event_type">[],
  runId: string,
  windowLimit = 300
): boolean {
  if (!runId) return false;
  if (workspaceAudit.length < windowLimit) return false;
  let matchingCount = 0;
  for (const ev of workspaceAudit) {
    if (ev.run_id === runId) {
      matchingCount += 1;
      if (ev.event_type === "run.started") return false;
    }
  }
  return matchingCount < windowLimit;
}

function buildSchedulesMap(
  taskList: ReadonlyArray<TaskNode>,
  views: ReadonlyArray<TaskScheduleView> = []
): Record<string, TaskScheduleConfig> {
  const map: Record<string, TaskScheduleConfig> = {};
  for (const t of taskList) {
    if (isScheduleConfigLike(t.metadata?.schedule)) {
      map[t.id] = t.metadata.schedule;
    }
  }
  for (const view of views) {
    if (view.task_id && isScheduleConfigLike(view.schedule)) {
      map[view.task_id] = view.schedule;
    }
  }
  return map;
}

function buildDemoTask(
  wsId: string,
  req: Partial<CreateTaskRequest> & { title: string; kanban_column?: TaskNode["kanban_column"] },
  nowIso: string, taskCount: number,
  defaults?: { status?: TaskNode["status"]; isolation?: TaskNode["isolation_mode"]; approval?: TaskNode["approval_policy"]; priority?: number; discovery?: TaskNode["discovery_policy"]; contextDocs?: string[]; provider?: TaskNode["preferred_provider"]; parentId?: string | null; px?: number; py?: number; }
): TaskNode {
  const status = req.status ?? defaults?.status ?? "backlog";
  const authorType = req.created_by_type ?? "human";
  const resolvedPriority =
    req.priority ??
    (req.priority_level ? priorityLevelToWeight(req.priority_level) : defaults?.priority ?? 40);
  const metadata = {
    ...(req.metadata ?? {}),
    ...(req.priority_level ? { priority_level: req.priority_level } : {}),
    ...(req.schedule ? { schedule: normalizeScheduleConfig(req.schedule) } : {}),
  };
  return {
    id: makeId("task"), workspace_id: wsId, title: req.title, description: req.description ?? "", status, priority: resolvedPriority, isolation_mode: req.isolation_mode ?? defaults?.isolation ?? "git_worktree", approval_policy: req.approval_policy ?? defaults?.approval ?? "none",
    discovery_policy: req.discovery_policy ?? defaults?.discovery ?? { mode: "up_down_only", allowed_peer_ids: [], allowed_channels: [], max_messages_per_run: 20, allow_direct_peer_messaging: false }, write_scope: req.write_scope ?? [], read_scope: req.read_scope ?? [], context_doc_ids: req.context_doc_ids ?? defaults?.contextDocs ?? [],
    assigned_agent_id: null, preferred_provider: req.preferred_provider ?? defaults?.provider ?? null, created_by_type: authorType, created_by_id: req.created_by_id ?? (authorType === "agent" ? "agent_worker" : "human_director"), parent_task_id: req.parent_task_id ?? defaults?.parentId ?? null, kanban_column: req.kanban_column ?? status,
    position_x: req.position_x ?? defaults?.px ?? 180 + (taskCount % 4) * 260, position_y: req.position_y ?? defaults?.py ?? 120 + Math.floor(taskCount / 4) * 160, version: 1, metadata, created_at: nowIso, updated_at: nowIso,
  };
}

export function useLokiroStore() {
  const demoSeedRef = useRef<ReturnType<typeof createDemoSnapshot> | null>(null);
  const getDemoSeed = useCallback(() => { if (!demoSeedRef.current) demoSeedRef.current = createDemoSnapshot(); return demoSeedRef.current; }, []);

  const [theme, setTheme] = useState<ThemeMode>(() => { const saved = window.localStorage.getItem("lokiro-theme"); return saved === "light" ? "light" : "dark"; });

  const [backendMode, setBackendMode] = useState<BackendMode>("connecting");
  const [wsState, setWsState] = useState<WsConnectionState>("offline");
  const [bannerError, setBannerError] = useState<string | null>(null);
  const [toast, setToast] = useState<ToastMessage | null>(null);
  const [toastPaused, setToastPaused] = useState(false);
  const toastIdRef = useRef(0);
  const [activeTab, setActiveTab] = useState<ConsoleTab>(() => {
    if (typeof window === "undefined") return "board";
    return readTabFromSearch(window.location.search) ?? "board";
  });

  const [workspaces, setWorkspaces] = useState<Workspace[]>([]);
  const [activeWorkspaceId, setActiveWorkspaceId] = useState<string>(() => { if (typeof window === "undefined") return ""; return (readWorkspaceIdFromSearch(window.location.search) ?? readPersistedWorkspaceId() ?? ""); });
  // Tracks which workspace has completed initial HTTP hydration so the WebSocket only opens
  // after `auditLastSeqRef` reflects the latest hydrated audit window (never replaying from 0).
  const [hydratedWorkspaceId, setHydratedWorkspaceId] = useState<string>("");
  const [workspaceSummaries, setWorkspaceSummaries] = useState<Record<string, WorkspaceSummary>>({});
  const [summariesRefreshing, setSummariesRefreshing] = useState(false);

  const [tasks, setTasks] = useState<TaskNode[]>([]);
  const [schedulesByTaskId, setSchedulesByTaskId] = useState<Record<string, TaskScheduleConfig>>({});
  const [edges, setEdges] = useState<TaskEdge[]>([]);
  const [docs, setDocs] = useState<MasterContextDoc[]>([]);
  const [revisionsByDoc, setRevisionsByDoc] = useState<Record<string, MasterContextRevision[]>>({});
  const [proposals, setProposals] = useState<ContextPatchProposal[]>([]);
  const [runs, setRuns] = useState<WorkflowRun[]>([]);
  const [activeRunId, setActiveRunId] = useState<string | null>(null);
  const [runSteps, setRunSteps] = useState<RunStep[]>([]);
  const [agents, setAgents] = useState<AgentInfo[]>([]);
  const [leases, setLeases] = useState<FileLease[]>([]);
  const [channels, setChannels] = useState<DiscussionChannel[]>([]);
  const [messagesByChannel, setMessagesByChannel] = useState<Record<string, DiscussionMessage[]>>({});
  const [approvals, setApprovals] = useState<ApprovalRequest[]>([]);
  const [worktreeConflicts, setWorktreeConflicts] = useState<WorktreeMergeConflict[]>([]);
  const [auditEvents, setAuditEvents] = useState<AuditEvent[]>([]);
  const [connectors, setConnectors] = useState<ConnectorsStatusResponse | null>(null);

  // Antigravity Conversation Project discovery & workspace binding state
  const [antigravityProjects, setAntigravityProjects] = useState<AntigravityProjectInfo[]>([]);
  const [hostAntigravityProjectId, setHostAntigravityProjectId] = useState<string | null>(null);
  const [hostWorkspaceRoot, setHostWorkspaceRoot] = useState<string | null>(null);
  const [antigravityProjectsAvailable, setAntigravityProjectsAvailable] = useState(false);
  const [antigravityWorkspaceBindings, setAntigravityWorkspaceBindings] = useState<
    Record<string, WorkspaceAntigravityBinding>
  >({});
  const [antigravityProjectsLoading, setAntigravityProjectsLoading] = useState(false);
  const [antigravityModelsRefreshing, setAntigravityModelsRefreshing] = useState(false);

  // Dashboard / Telemetry & KV-Cache observability state
  const [demoUsageRecords, setDemoUsageRecords] = useState<LlmUsageRecord[]>([]);
  const [liveDashboard, setLiveDashboard] = useState<DashboardSnapshot | null>(null);
  const [dashboardLoading, setDashboardLoading] = useState(false);
  const [dashboardError, setDashboardError] = useState<string | null>(null);
  const [dashboardRange, setDashboardRange] = useState<"today" | "7d" | "30d" | "all">("30d");
  const [dashboardDateFilter, setDashboardDateFilter] = useState<string | null>(null);
  const [dashboardSettings, setDashboardSettings] = useState<DashboardSettings>(() => loadDashboardSettings());

  const [selectedTaskId, setSelectedTaskId] = useState<string | null>(() => {
    if (typeof window === "undefined") return null;
    return readTaskIdFromSearch(window.location.search);
  });
  const [focusedChannelId, setFocusedChannelId] = useState<string | null>(null);
  const [compileModalEntryIds, setCompileModalEntryIds] = useState<string[] | null>(null);
  const [lastCompiledPlan, setLastCompiledPlan] = useState<CompiledPlan | null>(null);
  const [decomposingTaskIds, setDecomposingTaskIds] = useState<Record<string, boolean>>({});
  const [summarizingApprovalIds, setSummarizingApprovalIds] = useState<Record<string, boolean>>({});
  const [summarizingAllApprovals, setSummarizingAllApprovals] = useState(false);

  // Automated To-Do List, Event Inbox & Workspace Binding state
  const [todos, setTodos] = useState<TodoItemWithWorkspace[]>([]);
  const [todosLoading, setTodosLoading] = useState(false);
  const [todoWorkspaceFilter, setTodoWorkspaceFilter] = useState<TodoWorkspaceFilter>({
    mode: "all",
    workspaceId: null,
  });
  const todosRef = useRef<TodoItemWithWorkspace[]>(todos);
  todosRef.current = todos;

  const [demoSlicesByWorkspace, setDemoSlicesByWorkspace] = useState<
    Record<string, DemoWorkspaceSlice>
  >({});
  const demoSlicesRef = useRef<Record<string, DemoWorkspaceSlice>>({});
  demoSlicesRef.current = demoSlicesByWorkspace;

  const wsRef = useRef<LokiroEventStream | null>(null);
  const mockTimersRef = useRef<number[]>([]);
  const demoTodoTimersRef = useRef<Map<string, number[]>>(new Map());
  const wsSyncRef = useRef<WorkspaceSwitchCoordinator>(new WorkspaceSwitchCoordinator());
  const activeWorkspaceIdRef = useRef<string>(activeWorkspaceId);
  activeWorkspaceIdRef.current = activeWorkspaceId;
  const workspacesRef = useRef<Workspace[]>(workspaces);
  workspacesRef.current = workspaces;
  const backendModeRef = useRef<BackendMode>(backendMode);
  backendModeRef.current = backendMode;
  const summaryRefreshGenRef = useRef<number>(0);
  const demoActiveStateRef = useRef<{ tasks: TaskNode[]; runs: WorkflowRun[]; approvals: ApprovalRequest[]; }>({ tasks: [], runs: [], approvals: [] });
  demoActiveStateRef.current = { tasks, runs, approvals };
  const activeRunIdRef = useRef<string | null>(activeRunId);
  activeRunIdRef.current = activeRunId;
  const runsRef = useRef<WorkflowRun[]>(runs);
  runsRef.current = runs;
  const tasksRef = useRef<TaskNode[]>(tasks);
  tasksRef.current = tasks;
  const edgesRef = useRef<TaskEdge[]>(edges);
  edgesRef.current = edges;
  const taskMutationGenRef = useRef<number>(0);
  const activeTabRef = useRef<ConsoleTab>(activeTab);
  activeTabRef.current = activeTab;
  const liveDashboardRef = useRef<DashboardSnapshot | null>(liveDashboard);
  liveDashboardRef.current = liveDashboard;
  const dashboardRangeRef = useRef<"today" | "7d" | "30d" | "all">(dashboardRange);
  dashboardRangeRef.current = dashboardRange;
  const dashboardDateFilterRef = useRef<string | null>(dashboardDateFilter);
  dashboardDateFilterRef.current = dashboardDateFilter;
  const dashboardReqGenRef = useRef<number>(0);
  const dashboardVisibleInFlightRef = useRef<number>(0);
  const wsRefreshTimerRef = useRef<number | null>(null);
  const staleTaskResyncTimerRef = useRef<number | null>(null);
  const pendingWsRefreshRef = useRef<PendingWsRefreshBatch>(createEmptyPendingWsRefreshBatch());
  const wsRefreshQueueRef = useRef<SingleFlightRefreshQueue>(new SingleFlightRefreshQueue());
  const prevWsStateRef = useRef<WsConnectionState>("offline");
  const agModelsRefreshCoordRef = useRef<AntigravityModelsRefreshCoordinator>(
    new AntigravityModelsRefreshCoordinator()
  );
  const agModelsInFlightCountRef = useRef<number>(0);

  const cancelPendingWsRefresh = useCallback(() => {
    if (wsRefreshTimerRef.current !== null) { window.clearTimeout(wsRefreshTimerRef.current); wsRefreshTimerRef.current = null; }
    if (staleTaskResyncTimerRef.current !== null) { window.clearTimeout(staleTaskResyncTimerRef.current); staleTaskResyncTimerRef.current = null; }
    pendingWsRefreshRef.current = createEmptyPendingWsRefreshBatch();
    wsRefreshQueueRef.current.reset();
  }, []);

  const clearDemoTodoTimers = useCallback((todoId: string) => {
    const timers = demoTodoTimersRef.current.get(todoId);
    if (!timers) return;
    for (const timer of timers) {
      window.clearTimeout(timer);
    }
    const timerSet = new Set(timers);
    mockTimersRef.current = mockTimersRef.current.filter((id) => !timerSet.has(id));
    demoTodoTimersRef.current.delete(todoId);
  }, []);

  const clearMockTimers = useCallback(() => {
    for (const timer of mockTimersRef.current) { window.clearTimeout(timer); }
    mockTimersRef.current = [];
    demoTodoTimersRef.current.clear();
  }, []);

  const beginWorkspaceSwitch = useCallback(
    (
      wsId: string,
      options: { syncPersistence?: boolean; preserveTaskId?: string | null } = {}
    ) => {
      cancelPendingWsRefresh();
      clearMockTimers();
      wsRef.current?.disconnect();
      wsRef.current = null;
      prevWsStateRef.current = "offline";
      setWsState("offline");
      wsSyncRef.current.beginSwitch(wsId);
      activeRunIdRef.current = null;
      activeWorkspaceIdRef.current = wsId;
      const reset = createWorkspaceSwitchResetState();
      setHydratedWorkspaceId(reset.hydratedWorkspaceId);
      setActiveWorkspaceId(wsId);
      setTasks(reset.tasks);
      setSchedulesByTaskId(reset.schedulesByTaskId);
      setEdges(reset.edges);
      setDocs(reset.docs);
      setRevisionsByDoc(reset.revisionsByDoc);
      setProposals(reset.proposals);
      setRuns(reset.runs);
      setActiveRunId(reset.activeRunId);
      setRunSteps(reset.runSteps);
      setAgents(reset.agents);
      setLeases(reset.leases);
      setChannels(reset.channels);
      setMessagesByChannel(reset.messagesByChannel);
      setApprovals(reset.approvals);
      setWorktreeConflicts(reset.worktreeConflicts);
      setAuditEvents(reset.auditEvents);
      setConnectors(reset.connectors);
      setSelectedTaskId(options.preserveTaskId ?? reset.selectedTaskId);
      setFocusedChannelId(reset.focusedChannelId);
      setCompileModalEntryIds(reset.compileModalEntryIds);
      setLastCompiledPlan(reset.lastCompiledPlan);
      setDecomposingTaskIds(reset.decomposingTaskIds);
      setSummarizingApprovalIds(reset.summarizingApprovalIds);
      setSummarizingAllApprovals(reset.summarizingAllApprovals);
      dashboardReqGenRef.current += 1;
      dashboardVisibleInFlightRef.current = 0;
      setLiveDashboard(reset.liveDashboard);
      setDashboardLoading(reset.dashboardLoading);
      setDashboardError(reset.dashboardError);
      if (options.syncPersistence !== false) {
        persistActiveWorkspaceId(wsId);
        syncWorkspaceIdToUrl(wsId);
      }
    },
    [cancelPendingWsRefresh, clearMockTimers]
  );

  const refreshWorkspaceSummaries = useCallback(
    async (options?: {
      targetWorkspaces?: Workspace[];
      skipWorkspaceId?: string;
      includeWorkspaceList?: boolean;
    }) => {
      const isOfflineDemo = () => backendModeRef.current === "offline-demo";
      if (isOfflineDemo()) {
        const wsList = options?.targetWorkspaces ?? workspacesRef.current;
        const curId = activeWorkspaceIdRef.current;
        const cur = demoActiveStateRef.current;
        const nowIso = new Date().toISOString();
        const next: Record<string, WorkspaceSummary> = {};
        for (const ws of wsList) {
          if (ws.id === curId) { next[ws.id] = computeWorkspaceSummary(ws.id, cur.tasks, cur.runs, cur.approvals, nowIso); } else { const cached = demoSlicesRef.current[ws.id]; next[ws.id] = computeWorkspaceSummary(ws.id, cached?.tasks ?? [], cached?.runs ?? [], cached?.approvals ?? [], nowIso); }
        }
        setWorkspaceSummaries(next);
        return;
      }

      const gen = ++summaryRefreshGenRef.current;
      setSummariesRefreshing(true);
      try {
        let wsList = options?.targetWorkspaces ?? workspacesRef.current;
        if (options?.includeWorkspaceList) {
          const freshList = await lokiroApi.listWorkspaces();
          if (summaryRefreshGenRef.current !== gen || isOfflineDemo()) { return; }
          wsList = freshList;
          setWorkspaces(freshList);
          setWorkspaceSummaries((prev) => pruneWorkspaceSummaries(prev, freshList.map((w) => w.id)));
        }

        const validSummaries = await lokiroApi.listWorkspaceSummaries({
          workspaceIds: wsList.map((w) => w.id),
          skipWorkspaceId: options?.skipWorkspaceId,
        });
        if (summaryRefreshGenRef.current !== gen || isOfflineDemo()) { return; }
        if (validSummaries.length > 0) {
          setWorkspaceSummaries((prev) => {
            const next = { ...prev };
            for (const summary of validSummaries) {
              if (options?.skipWorkspaceId && summary.workspaceId === activeWorkspaceIdRef.current && summary.workspaceId === wsSyncRef.current.hydratedWorkspaceId) { continue; }
              next[summary.workspaceId] = summary;
            }
            return next;
          });
        }
      } catch {
        // Ignore transient background summary refresh errors
      } finally {
        if (summaryRefreshGenRef.current === gen) { setSummariesRefreshing(false); }
      }
    },
    []
  );

  // Apply theme class to <html>
  useEffect(() => {
    const root = document.documentElement;
    if (theme === "dark") { root.classList.add("dark"); } else { root.classList.remove("dark"); }
    window.localStorage.setItem("lokiro-theme", theme);
  }, [theme]);

  const notify = useCallback(
    (kind: "info" | "error" | "success", text: string, options?: NotifyOptions) => {
      toastIdRef.current += 1;
      setToastPaused(false);
      setToast({
        id: toastIdRef.current,
        kind,
        text,
        action: options?.action,
        durationMs: options?.durationMs,
      });
    },
    []
  );

  const dismissToast = useCallback(() => {
    setToastPaused(false);
    setToast(null);
  }, []);

  useEffect(() => {
    if (!toast || toastPaused) return;
    const ms = toast.durationMs ?? (toast.action ? 6500 : 4500);
    const t = window.setTimeout(() => setToast(null), ms);
    return () => window.clearTimeout(t);
  }, [toast, toastPaused]);

  // Persist activeTab and selectedTaskId into URL query parameters (`?tab=...&task=...`)
  useEffect(() => {
    syncNavigationStateToUrl({ tab: activeTab, taskId: selectedTaskId });
  }, [activeTab, selectedTaskId]);

  const applyWorkspaceSnapshot = useCallback((wsId: string, d: {
    tasks: TaskNode[]; edges: TaskEdge[]; docs: MasterContextDoc[]; revisions: Record<string, MasterContextRevision[]>;
    proposals: ContextPatchProposal[]; runs: WorkflowRun[]; runSteps: Record<string, RunStep[]>;
    agents: AgentInfo[]; leases: FileLease[]; channels: DiscussionChannel[]; messages: Record<string, DiscussionMessage[]>;
    approvals: ApprovalRequest[]; auditEvents: AuditEvent[]; usageRecords: LlmUsageRecord[];
  }, opts: { preserveTaskId?: string | null; resetUi?: boolean } = {}) => {
    const reset = createWorkspaceSwitchResetState();
    wsSyncRef.current.beginSwitch(wsId);
    activeWorkspaceIdRef.current = wsId;
    setHydratedWorkspaceId(reset.hydratedWorkspaceId);
    setActiveWorkspaceId(wsId);
    setSelectedTaskId(opts.preserveTaskId ?? reset.selectedTaskId);
    setFocusedChannelId(reset.focusedChannelId);
    setCompileModalEntryIds(reset.compileModalEntryIds);
    setLastCompiledPlan(reset.lastCompiledPlan);
    setDecomposingTaskIds(reset.decomposingTaskIds);
    setSummarizingApprovalIds(reset.summarizingApprovalIds);
    setSummarizingAllApprovals(reset.summarizingAllApprovals);
    dashboardReqGenRef.current += 1;
    dashboardVisibleInFlightRef.current = 0;
    setLiveDashboard(reset.liveDashboard);
    setDashboardLoading(reset.dashboardLoading);
    setDashboardError(reset.dashboardError);
    setTasks(d.tasks); setSchedulesByTaskId(buildSchedulesMap(d.tasks)); setEdges(d.edges); setDocs(d.docs); setRevisionsByDoc(d.revisions); setProposals(d.proposals);
    setRuns(d.runs);
    const latestRun = d.runs[0] ?? null;
    activeRunIdRef.current = latestRun?.id ?? null;
    setActiveRunId(latestRun?.id ?? null);
    setRunSteps(latestRun ? d.runSteps[latestRun.id] ?? [] : []);
    setAgents(d.agents); setLeases(d.leases); setChannels(d.channels); setMessagesByChannel(d.messages);
    setApprovals(d.approvals); setWorktreeConflicts([]); setAuditEvents(d.auditEvents); setDemoUsageRecords(d.usageRecords);
    if (opts.resetUi) { persistActiveWorkspaceId(wsId); syncWorkspaceIdToUrl(wsId); }
  }, []);

  const hydrateDemoWorkspace = useCallback(
    (reason?: string) => {
      cancelPendingWsRefresh();
      clearMockTimers();
      wsRef.current?.disconnect();
      wsRef.current = null;
      backendModeRef.current = "offline-demo";
      setBackendMode("offline-demo");
      setWsState("offline");
      setBannerError(reason ?? tr("Lokiro 后端服务尚未连接 —— 已切换为可交互的本地演示模式。", "Lokiro server is not reachable yet — interactive Demo Mode is active."));
      const demoSeed = getDemoSeed();
      setWorkspaces(demoSeed.workspaces);
      setTodos(demoSeed.todos);
      setDemoSlicesByWorkspace(demoSeed.workspaceSlices);
      demoSlicesRef.current = demoSeed.workspaceSlices;
      const wsId =
        resolveInitialWorkspaceId(demoSeed.workspaces, {
          urlWorkspaceId: typeof window !== "undefined" ? readWorkspaceIdFromSearch(window.location.search) : null, currentId: activeWorkspaceIdRef.current, storedWorkspaceId: readPersistedWorkspaceId(),
        }) ||
        demoSeed.workspaces[0]?.id ||
        "ws-lokiro-demo";
      const fs0 = demoSeed.workspaceSlices[wsId];
      const urlTaskId = typeof window !== "undefined" ? readTaskIdFromSearch(window.location.search) : null;
      const demoTasksForWs = fs0?.tasks ?? demoSeed.tasks;
      const preservedDemoTaskId =
        urlTaskId && demoTasksForWs.some((t) => t.id === urlTaskId)
          ? urlTaskId
          : null;
      applyWorkspaceSnapshot(wsId, {
        tasks: fs0?.tasks ?? demoSeed.tasks, edges: fs0?.edges ?? demoSeed.edges, docs: fs0?.docs ?? demoSeed.docs, revisions: fs0?.revisions ?? demoSeed.revisions, proposals: fs0?.proposals ?? demoSeed.proposals, runs: fs0?.runs ?? demoSeed.runs, runSteps: fs0?.runSteps ?? demoSeed.runSteps, agents: fs0?.agents ?? demoSeed.agents,
        leases: fs0?.leases ?? demoSeed.leases, channels: fs0?.channels ?? demoSeed.channels, messages: fs0?.messages ?? demoSeed.messages, approvals: fs0?.approvals ?? demoSeed.approvals, auditEvents: fs0?.auditEvents ?? demoSeed.auditEvents, usageRecords: fs0?.usageRecords ?? demoSeed.usageRecords,
      }, { preserveTaskId: preservedDemoTaskId });
      const nowIso = new Date().toISOString();
      const demoSummaries: Record<string, WorkspaceSummary> = {};
      for (const w of demoSeed.workspaces) { const s = demoSeed.workspaceSlices[w.id]; demoSummaries[w.id] = computeWorkspaceSummary( w.id, s?.tasks ?? (w.id === wsId ? demoSeed.tasks : []), s?.runs ?? (w.id === wsId ? demoSeed.runs : []), s?.approvals ?? (w.id === wsId ? demoSeed.approvals : []), nowIso ); }
      setWorkspaceSummaries(demoSummaries);
    },
    [cancelPendingWsRefresh, clearMockTimers, getDemoSeed]
  );

  const updateDashboardSettings = useCallback(
    (patch: Partial<DashboardSettings>) => { setDashboardSettings((prev) => { const next: DashboardSettings = { ...prev, ...patch }; saveDashboardSettings(next); return next; }); },
    []
  );

  const refreshDashboard = useCallback(
    async (overrides?: {
      range?: "today" | "7d" | "30d" | "all";
      dateFilter?: string | null;
      silent?: boolean;
    }) => {
      if (backendMode !== "live" || !activeWorkspaceId) return;
      const reqWsId = activeWorkspaceId;
      const reqSwitchGen = wsSyncRef.current.switchGen;
      const reqGen = ++dashboardReqGenRef.current;
      const isCurrentWs = () => wsSyncRef.current.isWorkspaceCurrent(reqWsId, reqSwitchGen);
      const isLatest = () => isCurrentWs() && dashboardReqGenRef.current === reqGen;
      const effRange = overrides?.range ?? dashboardRange;
      const effDate = overrides && "dateFilter" in overrides ? overrides.dateFilter : dashboardDateFilter;
      if (!overrides?.silent) { dashboardVisibleInFlightRef.current += 1; setDashboardLoading(true); setDashboardError(null); }
      try {
        const snap = await lokiroApi.getDashboard(reqWsId, { range: effRange, date: effDate ?? undefined });
        if (!isLatest()) return;
        if (!snap || typeof snap !== "object" || !("kpis" in snap) || !("date_range" in snap)) { throw new Error(tr("看板接口返回数据格式异常，请重启后端服务。", "Invalid dashboard payload returned (restart Lokiro server).")); }
        setLiveDashboard(snap);
        setDashboardError(null);
      } catch (err) {
        if (!isLatest()) return;
        if (!overrides?.silent || liveDashboardRef.current === null) { setDashboardError(err instanceof Error ? err.message : tr("无法加载看板数据（请确认后端服务已更新重启）", "Failed to load dashboard data (ensure Lokiro server is restarted)")); }
      } finally {
        if (!overrides?.silent) {
          dashboardVisibleInFlightRef.current = Math.max(0, dashboardVisibleInFlightRef.current - 1);
          if (isCurrentWs() && dashboardVisibleInFlightRef.current === 0) { setDashboardLoading(false); }
        }
      }
    },
    [activeWorkspaceId, backendMode, dashboardDateFilter, dashboardRange]
  );

  const loadWorkspaceData = useCallback(
    async (wsId: string) => {
      const token = wsSyncRef.current.beginLoad(wsId);
      if (!token) return;
      const { loadGen, switchGen } = token;
      const isStale = () => !wsSyncRef.current.isLoadCurrent(wsId, loadGen, switchGen);
      try {
        const [
          taskList, edgeList, ctxRes, runList, agentList, leaseList, channelList, approvalList, auditList, connectorStatus, conflictList, scheduleList,
        ] = await Promise.all([
          lokiroApi.listTasks(wsId), lokiroApi.listEdges(wsId), lokiroApi.getContext(wsId), lokiroApi.listRuns(wsId), lokiroApi.listAgents(wsId), lokiroApi.listLeases(wsId), lokiroApi.listChannels(wsId), lokiroApi.listApprovals(wsId), lokiroApi.listAuditEvents(wsId, { latest: true, limit: 300 }),
          lokiroApi.getConnectorsStatus(wsId).catch(() => null), lokiroApi.listWorktreeConflicts(wsId).catch(() => []), lokiroApi.listWorkspaceSchedules(wsId).catch(() => []),
        ]);

        if (isStale()) return;

        const mergedSchedules = buildSchedulesMap(taskList, scheduleList);
        setSchedulesByTaskId(mergedSchedules);
        setTasks(taskList);
        const validTaskIds = new Set(taskList.map((t) => t.id));
        setSelectedTaskId((prev) => (prev && !validTaskIds.has(prev) ? null : prev));
        setEdges(edgeList);
        setDocs(ctxRes.docs);
        setProposals(ctxRes.proposals);
        setRuns(runList);

        const currentSelectedRun = activeRunIdRef.current ? runList.find((r) => r.id === activeRunIdRef.current) ?? null : null;
        const preferredRun = currentSelectedRun ?? runList.find((r) => r.status === "running" || r.status === "waiting_approval") ?? runList[0] ?? null;
        activeRunIdRef.current = preferredRun?.id ?? null;
        setActiveRunId(preferredRun?.id ?? null);

        let mergedAudit = mergeWorkspaceAuditEvents([], auditList, wsId, MAX_CACHED_AUDIT_EVENTS);
        if (preferredRun) {
          const fetchRunAudit = needsAdditionalRunAuditFetch(auditList, preferredRun.id, 300);
          const [detail, runAudit] = await Promise.all([
            lokiroApi.getRunDetail(preferredRun.id).catch(() => null),
            fetchRunAudit
              ? lokiroApi
                  .listAuditEvents(wsId, { run_id: preferredRun.id, latest: true, limit: 300 })
                  .catch(() => [])
              : Promise.resolve<AuditEvent[]>([]),
          ]);
          if (isStale()) return;
          setRunSteps(detail?.steps ?? []);
          if (runAudit.length > 0) { mergedAudit = mergeWorkspaceAuditEvents(mergedAudit, runAudit, wsId, MAX_CACHED_AUDIT_EVENTS); }
        } else { setRunSteps([]); }

        const latestSeq = mergedAudit.length > 0 ? mergedAudit[mergedAudit.length - 1].seq : 0;
        const hydration = wsSyncRef.current.completeHydration(wsId, loadGen, switchGen, latestSeq);
        if (!hydration.applied) return;
        wsRef.current?.updateLastSeq(hydration.afterSeq);

        setAgents(agentList);
        setLeases(leaseList);
        setChannels(channelList);
        setApprovals(approvalList);
        setWorktreeConflicts(conflictList);
        setAuditEvents((prev) => mergeWorkspaceAuditEvents(prev, mergedAudit, wsId, MAX_CACHED_AUDIT_EVENTS));
        if (connectorStatus) {
          setConnectors(connectorStatus);
          if (connectorStatus.host_antigravity_project_id) { setHostAntigravityProjectId((prev) => prev ?? connectorStatus.host_antigravity_project_id ?? null); }
          if (connectorStatus.host_workspace_root) { setHostWorkspaceRoot((prev) => prev ?? connectorStatus.host_workspace_root ?? null); }
        }
        demoSeedRef.current = null;
        demoSlicesRef.current = {};
        setDemoSlicesByWorkspace({});
        setDemoUsageRecords([]);
        backendModeRef.current = "live";
        setBackendMode("live");
        setBannerError(null);
        setHydratedWorkspaceId(wsId);

        // Hydrate initial channel messages in the background without blocking workspace/task readiness
        void Promise.all(
          channelList.slice(0, 8).map(async (ch) => { const msgs = await lokiroApi.listChannelMessages(ch.id).catch(() => []); return [ch.id, msgs] as const; })
        ).then((msgPairs) => {
          if (isStale()) return;
          setMessagesByChannel(() => { const next: Record<string, DiscussionMessage[]> = {}; for (const [cid, msgs] of msgPairs) { next[cid] = msgs; } return next; });
        });
      } catch (err) {
        if (isStale()) return;
        if (isServerUnreachable(err)) {
          hydrateDemoWorkspace(tr("无法连接 /api/v1 上的 Lokiro 服务 —— 当前运行于本地演示模式。", "Unable to reach Lokiro server at /api/v1 — running in interactive Demo Mode."));
        } else { notify("error", err instanceof Error ? err.message : tr("加载工作区失败", "Failed to load workspace")); }
      }
    },
    [hydrateDemoWorkspace, notify]
  );

  const connectOrRetry = useCallback(async () => {
    backendModeRef.current = "connecting";
    setBackendMode("connecting");
    setHydratedWorkspaceId("");
    agModelsRefreshCoordRef.current.reset();
    cancelPendingWsRefresh();
    wsRef.current?.disconnect();
    wsRef.current = null;
    try {
      await lokiroApi.health();
      let wsList = await lokiroApi.listWorkspaces();
      if (wsList.length === 0) {
        const created = await lokiroApi.createWorkspace({ name: "lokiro-workspace", root_path: ".", description: "Default Lokiro collaborative working space", default_isolation: "git_worktree" });
        wsList = [created];
      }
      setWorkspaces(wsList);
      setWorkspaceSummaries((prev) => pruneWorkspaceSummaries(prev, wsList.map((w) => w.id)));
      const targetId = resolveInitialWorkspaceId(wsList, { urlWorkspaceId: typeof window !== "undefined" ? readWorkspaceIdFromSearch(window.location.search) : null, currentId: activeWorkspaceIdRef.current, storedWorkspaceId: readPersistedWorkspaceId() });
      const urlTaskId = typeof window !== "undefined" ? readTaskIdFromSearch(window.location.search) : null;
      beginWorkspaceSwitch(targetId, { syncPersistence: true, preserveTaskId: urlTaskId });
      if (wsList.length > 1) { void refreshWorkspaceSummaries({ targetWorkspaces: wsList, skipWorkspaceId: targetId }); }
      await loadWorkspaceData(targetId);
      void refreshAntigravityModelsRef.current({ silent: true });
      void lokiroApi
        .listAntigravityProjects()
        .then((res) => {
          setAntigravityProjectsAvailable(Boolean(res.available));
          setHostAntigravityProjectId(res.host_project_id ?? null);
          setHostWorkspaceRoot(res.host_workspace_root ?? null);
          setAntigravityProjects(res.projects ?? []);
          const byWs: Record<string, WorkspaceAntigravityBinding> = {};
          for (const b of res.workspace_bindings ?? []) { byWs[b.workspace_id] = b; }
          setAntigravityWorkspaceBindings(byWs);
        })
        .catch(() => {
          // Older backend without /api/v1/antigravity/projects — fail silently
        });
      void lokiroApi
        .listTodos()
        .then((todoList) => {
          if (backendModeRef.current !== "live") return;
          setTodos(todoList);
          const embeddedWorkspaces = todoList
            .map((item) => item.workspace)
            .filter((ws): ws is Workspace => Boolean(ws));
          if (embeddedWorkspaces.length > 0) {
            setWorkspaces((prev) => upsertById(prev, embeddedWorkspaces));
          }
        })
        .catch(() => {
          // Older backend without /api/v1/todos — fail silently
        });
    } catch (err) {
      if (isServerUnreachable(err)) {
        hydrateDemoWorkspace(
          tr("Lokiro 本地服务未启动（请运行 `lokiro serve --port 7420`），已进入可交互演示模式。", "Lokiro server is offline (start `lokiro serve --port 7420`). Interactive Demo Mode active.")
        );
      } else { hydrateDemoWorkspace(err instanceof Error ? err.message : tr("服务异常 —— 已切换至演示模式。", "Server error — switched to Demo Mode.")); }
    }
  }, [beginWorkspaceSwitch, cancelPendingWsRefresh, hydrateDemoWorkspace, loadWorkspaceData, refreshWorkspaceSummaries]);

  useEffect(() => {
    void connectOrRetry();
    return () => {
      for (const t of mockTimersRef.current) { window.clearTimeout(t); }
      if (wsRefreshTimerRef.current !== null) { window.clearTimeout(wsRefreshTimerRef.current); }
      if (staleTaskResyncTimerRef.current !== null) { window.clearTimeout(staleTaskResyncTimerRef.current); }
    };
  }, []);

  // Incremental live WebSocket event handling
  const handleIncomingAuditEvent = useCallback(
    (ev: AuditEvent) => {
      if (!wsSyncRef.current.acceptLiveEvent(ev)) return;

      const reqWsId = wsSyncRef.current.activeWorkspaceId;
      const reqSwitchGen = wsSyncRef.current.switchGen;
      setAuditEvents((prev) => mergeWorkspaceAuditEvents(prev, [ev], reqWsId, MAX_CACHED_AUDIT_EVENTS));

      const isCurrentWs = () =>
        wsSyncRef.current.isWorkspaceCurrent(reqWsId, reqSwitchGen);

      const et = ev.event_type;

      // Switch viewed run when a fresh workflow run starts and the currently viewed run is absent or finished
      if (et === "run.started" && ev.run_id) {
        const curRunId = activeRunIdRef.current;
        const curRun = curRunId ? runsRef.current.find((r) => r.id === curRunId) : undefined;
        const curRunFinished = !curRunId ||
          (curRun !== undefined && (curRun.status === "completed" || curRun.status === "failed" || curRun.status === "cancelled"));
        if (curRunFinished && curRunId !== ev.run_id) { activeRunIdRef.current = ev.run_id; setActiveRunId(ev.run_id); }
      }

      if (et === "run.mode_changed" && ev.run_id) {
        const nextMode = normalizeRunMode(ev.payload?.run_mode);
        setRuns((prev) => prev.map((r) => (r.id === ev.run_id ? { ...r, run_mode: nextMode } : r)));
        notify(
          "info",
          nextMode === "turbo"
            ? tr(`运行 #${ev.run_id.slice(0, 8)} 已切换为 Turbo 自动评审合并模式。`, `Run #${ev.run_id.slice(0, 8)} switched to Turbo auto-review & merge mode.`)
            : tr(`运行 #${ev.run_id.slice(0, 8)} 已切回默认人工评审模式。`, `Run #${ev.run_id.slice(0, 8)} switched to Default human-review mode.`)
        );
      } else if (et === "workspace.execution_mode_changed" && ev.workspace_id) {
        const nextWsExecMode = normalizeExecutionMode(
          ev.payload?.default_execution_mode ?? ev.payload?.execution_mode
        );
        setWorkspaces((prev) =>
          prev.map((w) =>
            w.id === ev.workspace_id ? { ...w, default_execution_mode: nextWsExecMode } : w
          )
        );
      } else if (et === "run.execution_mode_changed" && ev.run_id) {
        const nextExecMode = normalizeExecutionMode(ev.payload?.execution_mode);
        setRuns((prev) => prev.map((r) => (r.id === ev.run_id ? { ...r, execution_mode: nextExecMode } : r)));
        notify(
          "info",
          nextExecMode === "sequential_single_window"
            ? tr(`运行 #${ev.run_id.slice(0, 8)} 已切换为顺序单窗串行模式。`, `Run #${ev.run_id.slice(0, 8)} switched to Sequential Single-Window mode.`)
            : tr(`运行 #${ev.run_id.slice(0, 8)} 已切换为并行多窗模式。`, `Run #${ev.run_id.slice(0, 8)} switched to Parallel mode.`)
        );
      } else if (et === "dialogue.escalated") {
        const reason = typeof ev.payload?.reason === "string" ? ev.payload.reason : typeof ev.payload?.summary === "string" ? ev.payload.summary : "";
        notify(
          "error",
          tr(
            `单窗对话反问已升级为人工澄清${reason ? `：${reason.slice(0, 80)}` : "，请前往审批队列答复并继续同窗执行。"}`,
            `Single-window clarification escalated to human${reason ? `: ${reason.slice(0, 80)}` : " — reply in Approvals to continue."}`
          )
        );
      } else if (et === "dialogue.task_adjusted") {
        const reason =
          typeof ev.payload?.reason === "string"
            ? ev.payload.reason
            : typeof ev.payload?.rationale === "string"
            ? ev.payload.rationale
            : "";
        notify(
          "info",
          tr(
            `已根据单窗对话自动调整下步任务内容${reason ? `：${reason.slice(0, 60)}` : "。"}`,
            `Next task content auto-adjusted from dialogue${reason ? `: ${reason.slice(0, 60)}` : "."}`
          )
        );
      } else if (et === "dialogue.context_appended") {
        notify(
          "info",
          tr("已将本步对话细节增量补充至下步任务。", "Incremental dialogue context appended to next task.")
        );
      } else if (et === "dialogue.clarification_replied") {
        notify(
          "info",
          tr("已在同一对话窗口内自动答复模型反问。", "Model follow-up question answered in the same window.")
        );
      } else if (et === "turbo.review_decided") {
        const decision = typeof ev.payload?.decision === "string" ? ev.payload.decision : "approve";
        const conclusion = typeof ev.payload?.conclusion === "string" ? ev.payload.conclusion : "";
        notify(
          decision === "approve" ? "success" : "info",
          decision === "approve"
            ? tr(
                `Turbo AI 已自动同意评审并触发合并${conclusion ? `：${conclusion.slice(0, 60)}` : "。"}`,
                `Turbo AI auto-approved and triggered merge${conclusion ? `: ${conclusion.slice(0, 60)}` : "."}`
              )
            : tr("Turbo AI 已提交补充修正意见，任务将自动重跑。", "Turbo AI requested a supplemental revision pass.")
        );
      } else if (et === "turbo.review_escalated") {
        const reason = typeof ev.payload?.reason === "string" ? ev.payload.reason : "";
        notify(
          "error",
          tr(
            `Turbo 自动评审已升级为人工处理${reason ? `：${reason.slice(0, 80)}` : "，请前往审批队列查看。"}`,
            `Turbo review escalated to human approval${reason ? `: ${reason.slice(0, 80)}` : " — check Approvals queue."}`
          )
        );
      } else if (et === "task.schedule_updated") {
        const tid = ev.task_id ?? (typeof ev.payload?.task_id === "string" ? ev.payload.task_id : null);
        if (tid) {
          if (ev.payload?.schedule === null) {
            setSchedulesByTaskId((prev) => { const next = { ...prev }; delete next[tid]; return next; });
          } else if (isScheduleConfigLike(ev.payload?.schedule)) {
            const incomingSchedule = ev.payload.schedule;
            setSchedulesByTaskId((prev) => ({ ...prev, [tid]: incomingSchedule }));
          }
        }
      } else if (et === "task.schedule_triggered") {
        const tid = ev.task_id ?? (typeof ev.payload?.task_id === "string" ? ev.payload.task_id : null);
        const taskTitle = tid ? tasksRef.current.find((t) => t.id === tid)?.title : undefined;
        notify(
          "info",
          tr(
            `定时任务已触发${taskTitle ? `：「${taskTitle}」` : "。"}`,
            `Scheduled task triggered${taskTitle ? `: "${taskTitle}"` : "."}`
          )
        );
      } else if (et === "task.schedule_skipped") {
        const reason = typeof ev.payload?.reason === "string" ? ev.payload.reason : "";
        notify(
          "info",
          tr(
            `定时任务本次已跳过${reason ? `（${reason}）` : "（任务仍在执行中）。"}`,
            `Scheduled run skipped${reason ? ` (${reason})` : " (task busy)."}`
          )
        );
      } else if (et === "task.schedule_failed") {
        const reason = typeof ev.payload?.error === "string" ? ev.payload.error : typeof ev.payload?.reason === "string" ? ev.payload.reason : "";
        notify(
          "error",
          tr(
            `定时任务触发失败${reason ? `：${reason}` : "。"}`,
            `Scheduled task failed${reason ? `: ${reason}` : "."}`
          )
        );
      }

      // Immediately patch task & runStep state from authoritative lifecycle events so the DAG
      // updates synchronously without waiting for the debounced REST refresh.
      setTasks((prev) => applyAuditEventToTasks(prev, ev));
      setRunSteps((prev) => applyAuditEventToRunSteps(prev, ev, activeRunIdRef.current));

      const hasRefreshWork = accumulateWsEventRefresh(pendingWsRefreshRef.current, ev, {
        activeRunId: activeRunIdRef.current,
        activeTab: activeTabRef.current,
      });

      if (hasRefreshWork) {
        const scheduleStaleTaskResync = () => {
          if (!isCurrentWs() || staleTaskResyncTimerRef.current !== null) return;
          staleTaskResyncTimerRef.current = window.setTimeout(() => {
            staleTaskResyncTimerRef.current = null;
            if (!isCurrentWs()) return;
            const retryGen = taskMutationGenRef.current;
            wsRefreshQueueRef.current.schedule("tasks", async () => {
              const rows = await lokiroApi.listTasks(reqWsId);
              if (!isCurrentWs()) return;
              if (taskMutationGenRef.current === retryGen) { setTasks(rows); } else { scheduleStaleTaskResync(); }
            });
            wsRefreshQueueRef.current.schedule("edges", async () => {
              const rows = await lokiroApi.listEdges(reqWsId);
              if (!isCurrentWs()) return;
              if (taskMutationGenRef.current === retryGen) { setEdges(rows); }
            });
          }, 220);
        };

        if (wsRefreshTimerRef.current === null) {
          wsRefreshTimerRef.current = window.setTimeout(() => {
            wsRefreshTimerRef.current = null;
            if (!isCurrentWs()) return;
            const snap = pendingWsRefreshRef.current;
            const channelIds = Array.from(snap.channelIds);
            pendingWsRefreshRef.current = createEmptyPendingWsRefreshBatch();
            const queue = wsRefreshQueueRef.current;

            if (snap.tasks) {
              const reqGen = taskMutationGenRef.current;
              queue.schedule("tasks", async () => {
                const rows = await lokiroApi.listTasks(reqWsId);
                if (!isCurrentWs()) return;
                if (taskMutationGenRef.current === reqGen) {
                  setTasks(rows);
                  const liveTaskIds = new Set(rows.map((t) => t.id));
                  setSelectedTaskId((prev) => (prev && !liveTaskIds.has(prev) ? null : prev));
                } else { scheduleStaleTaskResync(); }
              });
              queue.schedule("edges", async () => {
                const rows = await lokiroApi.listEdges(reqWsId);
                if (!isCurrentWs()) return;
                if (taskMutationGenRef.current === reqGen) { setEdges(rows); } else { scheduleStaleTaskResync(); }
              });
              queue.schedule("runs", async () => {
                const rows = await lokiroApi.listRuns(reqWsId);
                if (isCurrentWs()) setRuns(rows);
              });
              if (snap.runId) {
                const targetRunId = snap.runId;
                queue.schedule(`runDetail:${targetRunId}`, async () => {
                  const d = await lokiroApi.getRunDetail(targetRunId);
                  if (isCurrentWs() && (!activeRunIdRef.current || activeRunIdRef.current === d.run.id)) { setRunSteps(d.steps); }
                });
              }
            }
            if (snap.schedules) {
              queue.schedule("schedules", async () => {
                const rows = await lokiroApi.listWorkspaceSchedules(reqWsId).catch(() => null);
                if (isCurrentWs() && rows) {
                  setSchedulesByTaskId((prev) => {
                    const next = buildSchedulesMap(tasksRef.current, rows);
                    return Object.keys(next).length > 0 || Object.keys(prev).length > 0 ? next : prev;
                  });
                }
              });
            }
            if (snap.approvals) {
              queue.schedule("approvals", async () => {
                const rows = await lokiroApi.listApprovals(reqWsId);
                if (isCurrentWs()) setApprovals(rows);
              });
            }
            if (snap.leases) {
              queue.schedule("leases", async () => {
                const rows = await lokiroApi.listLeases(reqWsId);
                if (isCurrentWs()) setLeases(rows);
              });
            }
            if (snap.agents) {
              queue.schedule("agents", async () => {
                const rows = await lokiroApi.listAgents(reqWsId);
                if (isCurrentWs()) setAgents(rows);
              });
            }
            if (snap.worktreeConflicts) {
              queue.schedule("worktreeConflicts", async () => {
                const rows = await lokiroApi.listWorktreeConflicts(reqWsId);
                if (isCurrentWs()) setWorktreeConflicts(rows);
              });
            }
            if (snap.context) {
              queue.schedule("context", async () => {
                const ctx = await lokiroApi.getContext(reqWsId);
                if (!isCurrentWs()) return;
                setDocs(ctx.docs);
                setProposals(ctx.proposals);
              });
            }
            if (snap.connectors) {
              queue.schedule("connectors", async () => {
                const status = await lokiroApi.getConnectorsStatus(reqWsId);
                if (isCurrentWs()) {
                  setConnectors(status);
                  agModelsRefreshCoordRef.current.markRefreshed();
                }
              });
            }
            if (snap.todos) {
              queue.schedule("todos", async () => {
                const rows = await lokiroApi.listTodos().catch(() => null);
                if (rows && backendModeRef.current === "live") {
                  setTodos(rows);
                }
              });
            }
            if (snap.channels) {
              queue.schedule("channels", async () => {
                const rows = await lokiroApi.listChannels(reqWsId);
                if (isCurrentWs()) setChannels(rows);
              });
            }
            for (const chId of channelIds) {
              queue.schedule(`channelMessages:${chId}`, async () => {
                const msgs = await lokiroApi.listChannelMessages(chId);
                if (isCurrentWs()) setMessagesByChannel((prev) => ({ ...prev, [chId]: msgs }));
              });
            }
            if (snap.dashboard && activeTabRef.current === "dashboard") {
              queue.schedule("dashboard", async () => {
                const range = dashboardRangeRef.current;
                const dateFilter = dashboardDateFilterRef.current;
                const dash = await lokiroApi.getDashboard(reqWsId, { range, date: dateFilter ?? undefined });
                if (isCurrentWs() && dash && typeof dash === "object" && "kpis" in dash && "date_range" in dash) {
                  setLiveDashboard(dash);
                  setDashboardError(null);
                }
              });
            }
          }, 150);
        }
      }
    },
    []
  );

  const handleIncomingAuditEventRef = useRef(handleIncomingAuditEvent);
  handleIncomingAuditEventRef.current = handleIncomingAuditEvent;

  // Fetch dashboard when live workspace / range / filter / active tab changes
  useEffect(() => {
    if (backendMode !== "live" || !activeWorkspaceId) return;
    if (activeTab !== "dashboard" && liveDashboardRef.current !== null) return;
    void refreshDashboard();
  }, [backendMode, activeWorkspaceId, activeTab, dashboardRange, dashboardDateFilter, refreshDashboard]);

  // 10s auto-refresh while on Dashboard tab in live mode
  useEffect(() => {
    if (backendMode !== "live" || !activeWorkspaceId || activeTab !== "dashboard" || !dashboardSettings.autoRefresh) { return; }
    const timer = window.setInterval(() => { void refreshDashboard({ silent: true }); }, 10_000);
    return () => window.clearInterval(timer);
  }, [backendMode, activeWorkspaceId, activeTab, dashboardSettings.autoRefresh, refreshDashboard]);

  // Manage live WebSocket lifecycle — only connect once initial hydration for `activeWorkspaceId`
  // finishes so `after_seq` starts at the latest hydrated audit seq instead of replaying from 0.
  useEffect(() => {
    if (backendMode !== "live" || !activeWorkspaceId || hydratedWorkspaceId !== activeWorkspaceId) { wsRef.current?.disconnect(); wsRef.current = null; return; }

    const reqWsId = activeWorkspaceId;
    const reqSwitchGen = wsSyncRef.current.switchGen;
    const isCurrentWs = () =>
      wsSyncRef.current.isWorkspaceCurrent(reqWsId, reqSwitchGen);

    const lastSeq = wsSyncRef.current.lastSeq;
    prevWsStateRef.current = "offline";
    const stream = new LokiroEventStream(reqWsId, lastSeq, {
      onEvent: (ev) => handleIncomingAuditEventRef.current(ev),
      onStatusChange: (nextState) => {
        const prevState = prevWsStateRef.current;
        prevWsStateRef.current = nextState;
        setWsState(nextState);
        if (shouldResyncOnWsStatusTransition(prevState, nextState) && isCurrentWs()) {
          const queue = wsRefreshQueueRef.current;
          queue.schedule("tasks", async () => {
            const rows = await lokiroApi.listTasks(reqWsId);
            if (isCurrentWs()) setTasks(rows);
          });
          queue.schedule("edges", async () => {
            const rows = await lokiroApi.listEdges(reqWsId);
            if (isCurrentWs()) setEdges(rows);
          });
          queue.schedule("runs", async () => {
            const rows = await lokiroApi.listRuns(reqWsId);
            if (isCurrentWs()) setRuns(rows);
          });
          queue.schedule("approvals", async () => {
            const rows = await lokiroApi.listApprovals(reqWsId);
            if (isCurrentWs()) setApprovals(rows);
          });
          queue.schedule("agents", async () => {
            const rows = await lokiroApi.listAgents(reqWsId);
            if (isCurrentWs()) setAgents(rows);
          });
          queue.schedule("leases", async () => {
            const rows = await lokiroApi.listLeases(reqWsId);
            if (isCurrentWs()) setLeases(rows);
          });
          queue.schedule("worktreeConflicts", async () => {
            const rows = await lokiroApi.listWorktreeConflicts(reqWsId);
            if (isCurrentWs()) setWorktreeConflicts(rows);
          });
          queue.schedule("todos", async () => {
            const rows = await lokiroApi.listTodos().catch(() => null);
            if (rows && backendModeRef.current === "live") setTodos(rows);
          });
          queue.schedule("schedules", async () => {
            const rows = await lokiroApi.listWorkspaceSchedules(reqWsId).catch(() => null);
            if (isCurrentWs() && rows) setSchedulesByTaskId(buildSchedulesMap(tasksRef.current, rows));
          });
          const viewedRunId = activeRunIdRef.current;
          if (viewedRunId) {
            queue.schedule(`runDetail:${viewedRunId}`, async () => {
              const d = await lokiroApi.getRunDetail(viewedRunId);
              if (isCurrentWs() && activeRunIdRef.current === d.run.id) { setRunSteps(d.steps); }
            });
          }
          void refreshAntigravityModelsRef.current({ silent: true });
        }
      },
    });
    wsRef.current = stream;
    stream.connect();

    return () => { cancelPendingWsRefresh(); stream.disconnect(); wsRef.current = null; };
  }, [backendMode, activeWorkspaceId, hydratedWorkspaceId, cancelPendingWsRefresh]);

  const appendLocalAudit = useCallback(
    (
      event_type: string, actor: string,
      payload: Record<string, unknown>,
      opts: { run_id?: string | null; task_id?: string | null; agent_id?: string | null } = {}
    ) => {
      setAuditEvents((prev) => {
        const nextSeq = (prev[prev.length - 1]?.seq ?? 0) + 1;
        const ev: AuditEvent = { seq: nextSeq, id: makeId("evt"), workspace_id: activeWorkspaceId, run_id: opts.run_id ?? activeRunId, task_id: opts.task_id ?? null, agent_id: opts.agent_id ?? null, event_type, actor, payload, created_at: new Date().toISOString() };
        const next = [...prev, ev];
        return next.length > MAX_CACHED_AUDIT_EVENTS ? next.slice(next.length - MAX_CACHED_AUDIT_EVENTS) : next;
      });
    },
    [activeWorkspaceId, activeRunId]
  );

  const emptyDemoSlice = useCallback(
    (): DemoWorkspaceSlice => ({
      tasks: [], edges: [], docs: [], revisions: {}, proposals: [], runs: [], runSteps: {}, agents: [], leases: [], channels: [], messages: {}, approvals: [], auditEvents: [], usageRecords: [],
    }),
    []
  );

  const snapshotActiveDemoSlice = useCallback(() => {
    if (backendMode === "live" || !activeWorkspaceId) return;
    const currentRunStepsMap: Record<string, RunStep[]> = {...(demoSlicesRef.current[activeWorkspaceId]?.runSteps ?? {}) };
    if (activeRunId) { currentRunStepsMap[activeRunId] = runSteps; }
    const updatedSlice: DemoWorkspaceSlice = { tasks, edges, docs, revisions: revisionsByDoc, proposals, runs, runSteps: currentRunStepsMap, agents, leases, channels, messages: messagesByChannel, approvals, auditEvents, usageRecords: demoUsageRecords };
    const nextMap = { ...demoSlicesRef.current, [activeWorkspaceId]: updatedSlice };
    demoSlicesRef.current = nextMap;
    setDemoSlicesByWorkspace(nextMap);
  }, [activeRunId, activeWorkspaceId, agents, approvals, auditEvents, backendMode, channels, demoUsageRecords, docs, edges, leases, messagesByChannel, proposals, revisionsByDoc, runSteps, runs, tasks]);

  // Workspace actions
  const hydrateDemoSliceById = useCallback((wsId: string, preserveTaskId: string | null = null) => {
      applyWorkspaceSnapshot(wsId, demoSlicesRef.current[wsId] ?? emptyDemoSlice(), { preserveTaskId, resetUi: true });
    }, [applyWorkspaceSnapshot, emptyDemoSlice]);

  const selectWorkspace = useCallback(
    async (wsId: string, opts: { preserveTaskId?: string | null } = {}) => {
      const targetTaskId = opts.preserveTaskId ?? null;
      if (!wsId || wsId === activeWorkspaceIdRef.current) { if (targetTaskId !== null) setSelectedTaskId(targetTaskId); return; }
      if (backendMode === "live") { beginWorkspaceSwitch(wsId, { syncPersistence: true, preserveTaskId: targetTaskId }); await loadWorkspaceData(wsId); return; }
      snapshotActiveDemoSlice();
      hydrateDemoSliceById(wsId, targetTaskId);
    },
    [activeWorkspaceId, backendMode, beginWorkspaceSwitch, hydrateDemoSliceById, loadWorkspaceData, snapshotActiveDemoSlice]
  );

  const scheduleDemoTodoExecution = useCallback(
    (todoId: string, opts?: RunTodoRequest) => {
      clearDemoTodoTimers(todoId);
      const runTimer = window.setTimeout(() => {
        const startedIso = new Date().toISOString();
        const convId = makeId("conv");
        setTodos((prev) =>
          prev.map((item) =>
            item.id === todoId && item.status === "queued"
              ? {
                  ...item,
                  status: "running",
                  started_at: startedIso,
                  executed_at: startedIso,
                  conversation_id: convId,
                  updated_at: startedIso,
                }
              : item
          )
        );
      }, 450);

      const finishTimer = window.setTimeout(() => {
        const finishedIso = new Date().toISOString();
        let completedTitle = "";
        setTodos((prev) =>
          prev.map((item) => {
            if (item.id !== todoId || (item.status !== "queued" && item.status !== "running")) return item;
            completedTitle = item.title;
            const effectiveProvider = opts?.preferred_provider ?? item.preferred_provider ?? "mock";
            const summary = tr(
              `演示 Agent (${effectiveProvider}) 已自动处理「${item.title}」并生成结构化回传结果。`,
              `Demo agent (${effectiveProvider}) automatically processed "${item.title}" and returned structured results.`
            );
            return {
              ...item,
              status: "completed",
              error_message: null,
              last_error: null,
              completed_at: finishedIso,
              finished_at: finishedIso,
              updated_at: finishedIso,
              result_summary: summary,
              result_payload: {
                actions_taken: [
                  tr("解析待办描述与附带事件负载", "Parsed to-do description and attached event payload"),
                  tr(`使用 ${effectiveProvider} 执行模拟分析与处理流程`, `Executed simulated analysis via ${effectiveProvider}`),
                ],
                findings: [
                  item.description.trim()
                    ? tr(`已覆盖核心输入：${item.description.trim().slice(0, 120)}`, `Addressed input: ${item.description.trim().slice(0, 120)}`)
                    : tr("待办内容清晰，无阻塞异常", "To-do input clear with no blocking errors"),
                ],
                next_steps: [
                  tr("可审阅下方完整回传 JSON 或按需点击「重试」再次触发", "Review the returned JSON below or click Retry to run again"),
                ],
                source: item.source ?? "manual",
                provider: effectiveProvider,
                mode: "offline-demo",
                handled_at: finishedIso,
              },
            };
          })
        );
        demoTodoTimersRef.current.delete(todoId);
        const timerSet = new Set([runTimer, finishTimer]);
        mockTimersRef.current = mockTimersRef.current.filter((id) => !timerSet.has(id));
        if (completedTitle) {
          notify("success", tr(`待办「${completedTitle}」已执行完成。`, `To-do "${completedTitle}" completed.`));
        }
      }, 1900);

      demoTodoTimersRef.current.set(todoId, [runTimer, finishTimer]);
      mockTimersRef.current.push(runTimer, finishTimer);
    },
    [clearDemoTodoTimers, notify]
  );

  const createWorkspace = useCallback(
    async (req: CreateWorkspaceRequest) => {
      const normalized = normalizeWorkingPath(req.root_path);
      if (backendMode === "live") {
        const ws = await lokiroApi.createWorkspace({ ...req, root_path: normalized || req.root_path });
        setWorkspaces((prev) => upsertById(prev, [ws]));
        beginWorkspaceSwitch(ws.id, { syncPersistence: true });
        await loadWorkspaceData(ws.id);
        void lokiroApi
          .listAntigravityProjects()
          .then((res) => {
            setAntigravityProjectsAvailable(Boolean(res.available));
            setHostAntigravityProjectId(res.host_project_id ?? null);
            setHostWorkspaceRoot(res.host_workspace_root ?? null);
            setAntigravityProjects(res.projects ?? []);
            const byWs: Record<string, WorkspaceAntigravityBinding> = {};
            for (const b of res.workspace_bindings ?? []) { byWs[b.workspace_id] = b; }
            setAntigravityWorkspaceBindings(byWs);
          })
          .catch(() => {});
        notify("success", tr(`已创建工作区 "${ws.name}"。`, `Workspace "${ws.name}" created.`));
        return ws;
      }
      const normalizedProjectId = normalizeProjectIdInput(req.antigravity_project_id);
      const existing = findWorkspaceByWorkingPath(workspaces, req.root_path);
      if (existing) {
        let resolvedExisting = existing;
        if (!existing.antigravity_project_id && normalizedProjectId) {
          resolvedExisting = { ...existing, antigravity_project_id: normalizedProjectId, updated_at: new Date().toISOString() };
          setWorkspaces((prev) => prev.map((w) => (w.id === existing.id ? resolvedExisting : w)));
        }
        snapshotActiveDemoSlice();
        hydrateDemoSliceById(resolvedExisting.id);
        notify(
          "info",
          tr(
            `已复用同路径工作区 "${resolvedExisting.name}" (${normalizeWorkingPath(resolvedExisting.root_path)})。`,
            `Reused existing workspace "${resolvedExisting.name}" (${normalizeWorkingPath(resolvedExisting.root_path)}).`
          )
        );
        return resolvedExisting;
      }
      snapshotActiveDemoSlice();
      const nowIso = new Date().toISOString();
      const ws: Workspace = {
        id: makeId("ws"), name: req.name.trim() || deriveWorkspaceNameFromPath(normalized), root_path: normalized || req.root_path.trim(), description: req.description ?? null,
        default_isolation: req.default_isolation ?? "git_worktree", default_run_mode: normalizeRunMode(req.default_run_mode), default_execution_mode: normalizeExecutionMode(req.default_execution_mode), antigravity_project_id: normalizedProjectId, created_at: nowIso, updated_at: nowIso,
      };
      const nextSlices = { ...demoSlicesRef.current, [ws.id]: emptyDemoSlice() };
      demoSlicesRef.current = nextSlices;
      setDemoSlicesByWorkspace(nextSlices);
      setWorkspaces((prev) => [...prev, ws]);
      hydrateDemoSliceById(ws.id);
      setWorkspaceSummaries((prev) => ({ ...prev, [ws.id]: computeWorkspaceSummary(ws.id, [], [], [], nowIso) }));
      notify("success", tr(`已创建演示工作区 "${ws.name}"。`, `Demo workspace "${ws.name}" created.`));
      return ws;
    },
    [backendMode, beginWorkspaceSwitch, emptyDemoSlice, hydrateDemoSliceById, loadWorkspaceData, notify, snapshotActiveDemoSlice, workspaces]
  );

  const refreshAntigravityModels = useCallback(
    async (opts: RefreshAntigravityModelsOptions = {}): Promise<AntigravityModelsRefreshOutcome> => {
      if (backendModeRef.current !== "live") {
        return { skipped: true, source: "skipped" };
      }
      const silent = Boolean(opts.silent);
      const force = Boolean(opts.force);
      const explicitRefresh = opts.refresh;

      try {
        return await agModelsRefreshCoordRef.current.run(
          { silent, force },
          async (effectiveRefresh) => {
            const reqWsId = activeWorkspaceIdRef.current;
            const reqSwitchGen = wsSyncRef.current.switchGen;
            const isCurrentWs = () =>
              Boolean(reqWsId) && wsSyncRef.current.isWorkspaceCurrent(reqWsId, reqSwitchGen);

            agModelsInFlightCountRef.current += 1;
            setAntigravityModelsRefreshing(true);
            try {
              const outcome = await fetchAntigravityModelsWithFallback({
                refresh: explicitRefresh ?? effectiveRefresh,
                workspaceId: reqWsId,
              });
              if (outcome.source === "endpoint" && outcome.models) {
                const res = outcome.models;
                setConnectors((prev) => {
                  if (!prev) {
                    return {
                      mcp_http_url: "http://127.0.0.1:7420/mcp",
                      antigravity_configured: false,
                      runtimes: [],
                      provider_presets: applyAntigravityModelsToPresets(undefined, res),
                    };
                  }
                  return {
                    ...prev,
                    provider_presets: applyAntigravityModelsToPresets(prev.provider_presets, res),
                  };
                });
              } else if (outcome.source === "connectors_fallback" && outcome.connectors) {
                if (isCurrentWs()) {
                  setConnectors(outcome.connectors);
                }
              }
              return outcome;
            } finally {
              agModelsInFlightCountRef.current = Math.max(0, agModelsInFlightCountRef.current - 1);
              if (agModelsInFlightCountRef.current === 0) {
                setAntigravityModelsRefreshing(false);
              }
            }
          }
        );
      } catch (err) {
        if (!silent) {
          notify(
            "error",
            err instanceof Error
              ? err.message
              : tr("刷新 Antigravity 模型列表失败。", "Failed to refresh Antigravity models.")
          );
        }
        return { skipped: true, source: "skipped" };
      }
    },
    [notify]
  );

  const refreshAntigravityModelsRef = useRef(refreshAntigravityModels);
  refreshAntigravityModelsRef.current = refreshAntigravityModels;

  // Auto-refresh live Antigravity model catalog on window focus / tab visibility return
  useEffect(() => {
    if (backendMode !== "live" || !activeWorkspaceId) return;
    const onFocus = () => {
      if (typeof document === "undefined" || document.visibilityState === "visible") {
        void refreshAntigravityModels({ silent: true });
      }
    };
    const onVisibilityChange = () => {
      if (document.visibilityState === "visible") {
        void refreshAntigravityModels({ silent: true });
      }
    };
    window.addEventListener("focus", onFocus);
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => {
      window.removeEventListener("focus", onFocus);
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, [backendMode, activeWorkspaceId, refreshAntigravityModels]);

  // Periodic 60s background refresh of Antigravity models while tab is visible in live mode
  useEffect(() => {
    if (backendMode !== "live" || !activeWorkspaceId) return;
    const timer = window.setInterval(() => {
      if (typeof document === "undefined" || document.visibilityState === "visible") {
        void refreshAntigravityModels({ silent: true });
      }
    }, ANTIGRAVITY_MODELS_POLL_INTERVAL_MS);
    return () => window.clearInterval(timer);
  }, [backendMode, activeWorkspaceId, refreshAntigravityModels]);

  const refreshAntigravityProjects = useCallback(
    async (opts: { silent?: boolean; refresh?: boolean } = {}) => {
      if (backendMode !== "live") { return; }
      if (!opts.silent) setAntigravityProjectsLoading(true);
      try {
        const res = await lokiroApi.listAntigravityProjects({ refresh: opts.refresh ?? !opts.silent });
        setAntigravityProjectsAvailable(Boolean(res.available));
        setHostAntigravityProjectId(res.host_project_id ?? null);
        setHostWorkspaceRoot(res.host_workspace_root ?? null);
        setAntigravityProjects(res.projects ?? []);
        const byWs: Record<string, WorkspaceAntigravityBinding> = {};
        for (const b of res.workspace_bindings ?? []) { byWs[b.workspace_id] = b; }
        setAntigravityWorkspaceBindings(byWs);
      } catch (err) {
        if (!opts.silent) { notify("error", err instanceof Error ? err.message : tr("刷新 Antigravity 项目列表失败。", "Failed to load Antigravity projects.")); }
      } finally { if (!opts.silent) setAntigravityProjectsLoading(false); }
    },
    [backendMode, notify]
  );

  const syncTodosForWorkspaceUpdate = useCallback(
    (updatedWorkspace: Workspace) => {
      setTodos((prev) =>
        prev.map((todo) => {
          if (resolveTodoWorkspaceId(todo) !== updatedWorkspace.id) return todo;
          return {
            ...todo,
            workspace_id: updatedWorkspace.id,
            workspace: updatedWorkspace,
            workspace_binding: buildTodoWorkspaceBinding(updatedWorkspace, {
              projects: antigravityProjects,
              hostProjectId: hostAntigravityProjectId,
              hostWorkspaceRoot,
            }),
          };
        })
      );
    },
    [antigravityProjects, hostAntigravityProjectId, hostWorkspaceRoot]
  );

  const updateWorkspace = useCallback(
    async (id: string, payload: UpdateWorkspaceRequest): Promise<Workspace> => {
      const normalizedRoot = payload.root_path !== undefined ? normalizeWorkingPath(payload.root_path) : undefined;
      if (backendMode === "live") {
        const updated = await lokiroApi.updateWorkspace(id, { ...payload, ...(normalizedRoot !== undefined ? { root_path: normalizedRoot } : {}), });
        setWorkspaces((prev) => upsertById(prev, [updated]));
        syncTodosForWorkspaceUpdate(updated);
        void refreshAntigravityProjects({ silent: true });
        if (id === activeWorkspaceId) { void lokiroApi.getConnectorsStatus(id).then((status) => setConnectors(status)).catch(() => {}); }
        notify("success", tr(`已更新工作区 "${updated.name}"。`, `Workspace "${updated.name}" updated.`));
        return updated;
      }

      const target = workspaces.find((w) => w.id === id);
      if (!target) { throw new ApiError(tr("未找到目标工作区。", "Workspace not found."), 404, "NOT_FOUND"); }
      if (normalizedRoot !== undefined) {
        const nextKey = workingPathKey(normalizedRoot);
        const conflict = workspaces.find((w) => w.id !== id && workingPathKey(w.root_path) === nextKey);
        if (conflict) {
          throw new ApiError(tr(`工作路径 "${normalizedRoot}" 已被工作区 "${conflict.name}" 占用。`, `Working path "${normalizedRoot}" is already used by "${conflict.name}".`), 409, "CONFLICT");
        }
      }
      const rootPathChanged = normalizedRoot !== undefined && workingPathKey(normalizedRoot) !== workingPathKey(target.root_path);
      const nextProjectId =
        payload.antigravity_project_id !== undefined
          ? normalizeProjectIdInput(payload.antigravity_project_id)
          : rootPathChanged
          ? isStandaloneAntigravityProjectId(target.antigravity_project_id)
            ? ANTIGRAVITY_STANDALONE_PROJECT_ID
            : null
          : target.antigravity_project_id ?? null;
      const updated: Workspace = {
        ...target, name: payload.name !== undefined ? payload.name.trim() || target.name : target.name, root_path: normalizedRoot ?? target.root_path, description: payload.description !== undefined ? payload.description : target.description, default_isolation: payload.default_isolation ?? target.default_isolation,
        default_run_mode: payload.default_run_mode !== undefined ? normalizeRunMode(payload.default_run_mode) : normalizeRunMode(target.default_run_mode),
        default_execution_mode: payload.default_execution_mode !== undefined ? normalizeExecutionMode(payload.default_execution_mode) : normalizeExecutionMode(target.default_execution_mode),
        antigravity_project_id: nextProjectId, updated_at: new Date().toISOString(),
      };
      setWorkspaces((prev) => prev.map((w) => (w.id === id ? updated : w)));
      syncTodosForWorkspaceUpdate(updated);
      notify("success", tr(`已更新演示工作区 "${updated.name}"。`, `Demo workspace "${updated.name}" updated.`));
      return updated;
    },
    [activeWorkspaceId, backendMode, notify, refreshAntigravityProjects, syncTodosForWorkspaceUpdate, workspaces]
  );

  const resolveWorkspaceAntigravityProject = useCallback(
    async (id: string, payload: ResolveWorkspaceProjectRequest = {}): Promise<ResolveWorkspaceProjectResponse> => {
      if (backendMode === "live") {
        const res = await lokiroApi.resolveWorkspaceAntigravityProject(id, payload);
        setWorkspaces((prev) => upsertById(prev, [res.workspace]));
        syncTodosForWorkspaceUpdate(res.workspace);
        setAntigravityWorkspaceBindings((prev) => ({ ...prev, [res.workspace.id]: res.binding }));
        void refreshAntigravityProjects({ silent: true });
        if (id === activeWorkspaceId) { void lokiroApi.getConnectorsStatus(id).then((status) => setConnectors(status)).catch(() => {}); }
        notify(
          res.resolved ? "success" : "info",
          res.message ||
            (res.resolved ? tr(
                  `已将工作区 "${res.workspace.name}" 绑定到 Antigravity 项目 ${res.workspace.antigravity_project_id ?? ""}。`,
                  `Bound workspace "${res.workspace.name}" to Antigravity project ${res.workspace.antigravity_project_id ?? ""}.`
                ) : tr(`未找到与工作区 "${res.workspace.name}" 匹配的 Antigravity 项目。`, `No matching Antigravity project found for "${res.workspace.name}".`))
        );
        return res;
      }

      const target = workspaces.find((w) => w.id === id);
      if (!target) { throw new ApiError(tr("未找到目标工作区。", "Workspace not found."), 404, "NOT_FOUND"); }
      const normRoot = normalizeWorkingPath(target.root_path);
      let nextProjects = antigravityProjects;
      let boundId: string | null = null;
      let source = "unresolved";
      let createdProject = false;

      if (payload.antigravity_project_id !== undefined) {
        boundId = normalizeProjectIdInput(payload.antigravity_project_id);
        source = !boundId
          ? "cleared"
          : isStandaloneAntigravityProjectId(boundId)
          ? "standalone_binding"
          : "explicit_binding";
      } else {
        const matched = antigravityProjects.find((p) => p.workspace_paths.some((cand) => antigravityProjectPathMatches(normRoot, cand)));
        if (matched) {
          boundId = matched.id;
          source = "ls_project_match";
        } else if (payload.create_if_missing !== false) {
          const created: AntigravityProjectInfo = { id: `demo-proj-${target.id.slice(0, 8)}`, name: target.name, workspace_paths: [normRoot] };
          nextProjects = [...antigravityProjects, created];
          setAntigravityProjects(nextProjects);
          boundId = created.id;
          source = "ls_project_created";
          createdProject = true;
        }
      }

      const updated: Workspace = { ...target, antigravity_project_id: boundId, updated_at: new Date().toISOString() };
      setWorkspaces((prev) => prev.map((w) => (w.id === id ? updated : w)));
      syncTodosForWorkspaceUpdate(updated);
      const derived = deriveWorkspaceAntigravityBinding(updated, nextProjects, hostAntigravityProjectId, hostWorkspaceRoot);
      const binding: WorkspaceAntigravityBinding = {
        workspace_id: updated.id, workspace_name: updated.name, normalized_root_path: derived.normalizedRootPath, antigravity_project_id: updated.antigravity_project_id, host_antigravity_project_id: hostAntigravityProjectId, host_workspace_root: hostWorkspaceRoot, matched_project_id: derived.matchedProject?.id ?? null,
        matched_project_name: derived.matchedProject?.name ?? null, status: derived.status, warning: derived.warningEn,
      };
      const resolved = Boolean(boundId);
      notify(
        resolved ? "success" : "info", resolved ? tr(`已绑定工作区 "${updated.name}" -> ${boundId}。`, `Bound workspace "${updated.name}" -> ${boundId}.`) : tr(`已清除工作区 "${updated.name}" 的项目绑定。`, `Cleared project binding for "${updated.name}".`)
      );
      return { workspace: updated, binding, resolved, created_project: createdProject, source, message: null };
    },
    [activeWorkspaceId, antigravityProjects, backendMode, hostAntigravityProjectId, hostWorkspaceRoot, notify, refreshAntigravityProjects, syncTodosForWorkspaceUpdate, workspaces]
  );

  // To-Do List, Auto-Execution & Workspace Binding Actions
  const refreshTodos = useCallback(
    async (
      opts: {
        silent?: boolean;
        query?: ListTodosQuery;
        workspaceId?: string;
        status?: TodoStatus;
        priority?: TodoPriority;
        limit?: number;
      } = {}
    ): Promise<TodoItemWithWorkspace[]> => {
      const mergedQuery: ListTodosQuery = {
        ...(opts.query ?? {}),
        ...(opts.status !== undefined ? { status: opts.status } : {}),
        ...(opts.priority !== undefined ? { priority: opts.priority } : {}),
        ...(opts.limit !== undefined ? { limit: opts.limit } : {}),
      };

      if (backendModeRef.current !== "live") {
        const q = mergedQuery.q?.trim().toLowerCase() ?? "";
        const targetWsId = opts.workspaceId?.trim() || mergedQuery.workspace_id?.trim() || "";
        return todosRef.current.filter((todo) => {
          const boundId = resolveTodoWorkspaceId(todo);
          if (mergedQuery.unbound_only && boundId !== null) return false;
          if (targetWsId && boundId !== targetWsId) return false;
          if (mergedQuery.status && todo.status !== mergedQuery.status) return false;
          if (mergedQuery.priority && todo.priority !== mergedQuery.priority) return false;
          if (q && !`${todo.title} ${todo.description} ${(todo.tags ?? []).join(" ")}`.toLowerCase().includes(q)) return false;
          return true;
        });
      }

      if (!opts.silent) setTodosLoading(true);
      try {
        const rows = opts.workspaceId
          ? await lokiroApi.listWorkspaceTodos(opts.workspaceId, mergedQuery)
          : await lokiroApi.listTodos(mergedQuery);
        if (backendModeRef.current !== "live") return todosRef.current;

        const embeddedWorkspaces = rows
          .map((item) => item.workspace)
          .filter((ws): ws is Workspace => Boolean(ws));
        if (embeddedWorkspaces.length > 0) {
          setWorkspaces((prev) => upsertById(prev, embeddedWorkspaces));
        }

        const isFullRefresh =
          !opts.workspaceId &&
          !mergedQuery.workspace_id &&
          !mergedQuery.unbound_only &&
          !mergedQuery.status &&
          !mergedQuery.priority &&
          !mergedQuery.q &&
          !mergedQuery.limit;
        if (isFullRefresh) {
          setTodos(rows);
        } else if (opts.workspaceId && !mergedQuery.status && !mergedQuery.priority && !mergedQuery.q && !mergedQuery.limit) {
          const targetId = opts.workspaceId;
          setTodos((prev) => [...prev.filter((item) => resolveTodoWorkspaceId(item) !== targetId), ...rows]);
        } else if (rows.length > 0) {
          setTodos((prev) => upsertById(prev, rows));
        }
        return rows;
      } catch (err) {
        if (!opts.silent && !isEndpointUnsupported(err)) {
          notify("error", err instanceof Error ? err.message : tr("加载待办列表失败。", "Failed to load to-do items."));
        }
        return todosRef.current;
      } finally {
        if (!opts.silent) setTodosLoading(false);
      }
    },
    [notify]
  );

  const createTodo = useCallback(
    async (req: CreateTodoRequest): Promise<TodoItemWithWorkspace> => {
      const title = req.title.trim();
      if (!title) {
        throw new ApiError(tr("待办标题不能为空。", "Todo title must not be empty."), 400, "VALIDATION_ERROR");
      }
      const normalizedPath = req.working_path?.trim() ? normalizeWorkingPath(req.working_path) : undefined;
      const normalizedProjectId =
        req.antigravity_project_id !== undefined ? normalizeProjectIdInput(req.antigravity_project_id) : undefined;
      const payload: CreateTodoRequest = {
        ...req,
        title,
        ...(normalizedPath !== undefined ? { working_path: normalizedPath } : {}),
        ...(normalizedProjectId !== undefined ? { antigravity_project_id: normalizedProjectId } : {}),
      };

      if (backendModeRef.current === "live") {
        const created =
          payload.workspace_id && !payload.working_path
            ? await lokiroApi.createWorkspaceTodo(payload.workspace_id, payload)
            : await lokiroApi.createTodo(payload);
        setTodos((prev) => [created, ...prev.filter((item) => item.id !== created.id)]);

        const boundWsId = resolveTodoWorkspaceId(created);
        if (created.workspace) {
          const isNewWs = !workspacesRef.current.some((ws) => ws.id === created.workspace!.id);
          setWorkspaces((prev) => upsertById(prev, [created.workspace!]));
          if (isNewWs) {
            void refreshWorkspaceSummaries({ skipWorkspaceId: activeWorkspaceIdRef.current });
            void refreshAntigravityProjects({ silent: true });
          }
        } else if (boundWsId && !workspacesRef.current.some((ws) => ws.id === boundWsId)) {
          void lokiroApi
            .listWorkspaces()
            .then((wsList) => {
              setWorkspaces(wsList);
              void refreshAntigravityProjects({ silent: true });
            })
            .catch(() => {});
        }
        notify(
          "success",
          payload.auto_run
            ? tr(`已创建待办「${created.title}」并触发自动执行。`, `Created todo "${created.title}" and queued auto-run.`)
            : tr(`已创建待办 "${created.title}"。`, `Created todo "${created.title}".`)
        );
        return created;
      }

      // Offline Demo Mode
      const nowIso = new Date().toISOString();
      const autoRun = Boolean(payload.auto_run);
      const baseTodo: TodoItemWithWorkspace = {
        id: makeId("todo"),
        workspace_id: null,
        workspace: null,
        workspace_binding: null,
        title,
        description: payload.description ?? "",
        status: payload.status ?? (autoRun ? "queued" : "pending"),
        priority: payload.priority ?? "p2",
        source: payload.source ?? "manual",
        event_payload: payload.event_payload ?? {},
        auto_run: autoRun,
        tags: payload.tags ?? [],
        preferred_provider: payload.preferred_provider ?? null,
        model: payload.model ?? null,
        effort: payload.effort ?? null,
        isolation_mode: payload.isolation_mode ?? null,
        cron_expr: payload.cron_expr ?? null,
        scheduled_at: payload.scheduled_at ?? null,
        due_at: payload.due_at ?? null,
        linked_task_id: null,
        linked_run_id: null,
        result_summary: null,
        result_payload: {},
        error_message: null,
        last_error: null,
        metadata: {
          ...(payload.metadata ?? {}),
          ...(payload.auto_run !== undefined ? { auto_run: payload.auto_run } : {}),
        },
        created_at: nowIso,
        updated_at: nowIso,
        started_at: null,
        executed_at: null,
        completed_at: null,
      };

      const seedTodos = [baseTodo, ...todosRef.current];
      let finalCreated = baseTodo;
      if (payload.working_path || payload.workspace_id) {
        const boundResult = applyBindTodoWorkspaceLocally(
          seedTodos,
          workspacesRef.current,
          baseTodo.id,
          {
            workspace_id: payload.workspace_id,
            working_path: payload.working_path,
            workspace_name: payload.workspace_name,
            default_isolation: payload.default_isolation,
            default_run_mode: payload.default_run_mode,
            antigravity_project_id: payload.antigravity_project_id,
          },
          {
            projects: antigravityProjects,
            hostProjectId: hostAntigravityProjectId,
            hostWorkspaceRoot,
            nowIso,
            createWorkspaceId: () => makeId("ws"),
          }
        );
        setTodos(boundResult.todos);
        if (boundResult.response.workspace_created && boundResult.response.workspace) {
          const newWs = boundResult.response.workspace;
          const nextSlices = { ...demoSlicesRef.current, [newWs.id]: emptyDemoSlice() };
          demoSlicesRef.current = nextSlices;
          setDemoSlicesByWorkspace(nextSlices);
          setWorkspaces(boundResult.workspaces);
          setWorkspaceSummaries((prev) => ({ ...prev, [newWs.id]: computeWorkspaceSummary(newWs.id, [], [], [], nowIso) }));
          notify(
            "success",
            tr(
              `已创建演示工作区 "${newWs.name}" 并添加待办 "${boundResult.response.todo.title}"。`,
              `Created demo workspace "${newWs.name}" and added todo "${boundResult.response.todo.title}".`
            )
          );
        } else {
          setWorkspaces(boundResult.workspaces);
          notify("success", tr(`已创建演示待办 "${boundResult.response.todo.title}"。`, `Created demo todo "${boundResult.response.todo.title}".`));
        }
        finalCreated = boundResult.response.todo;
      } else {
        setTodos(seedTodos);
        notify("success", tr(`已创建全局演示待办 "${baseTodo.title}"。`, `Created global demo todo "${baseTodo.title}".`));
      }

      if (autoRun) {
        scheduleDemoTodoExecution(finalCreated.id, {
          preferred_provider: finalCreated.preferred_provider,
          model: finalCreated.model,
          effort: finalCreated.effort,
        });
      }
      return finalCreated;
    },
    [antigravityProjects, emptyDemoSlice, hostAntigravityProjectId, hostWorkspaceRoot, notify, refreshAntigravityProjects, refreshWorkspaceSummaries, scheduleDemoTodoExecution]
  );

  const updateTodo = useCallback(
    async (todoId: string, patch: UpdateTodoRequest): Promise<TodoItemWithWorkspace> => {
      const normalizedPath = patch.working_path?.trim() ? normalizeWorkingPath(patch.working_path) : undefined;
      const normalizedProjectId =
        patch.antigravity_project_id !== undefined ? normalizeProjectIdInput(patch.antigravity_project_id) : undefined;
      const payload: UpdateTodoRequest = {
        ...patch,
        ...(patch.title !== undefined ? { title: patch.title.trim() } : {}),
        ...(normalizedPath !== undefined ? { working_path: normalizedPath } : {}),
        ...(normalizedProjectId !== undefined ? { antigravity_project_id: normalizedProjectId } : {}),
      };

      if (backendModeRef.current === "live") {
        const updated = await lokiroApi.updateTodo(todoId, payload);
        setTodos((prev) => upsertById(prev, [updated]));
        const boundWsId = resolveTodoWorkspaceId(updated);
        if (updated.workspace) {
          const isNewWs = !workspacesRef.current.some((ws) => ws.id === updated.workspace!.id);
          setWorkspaces((prev) => upsertById(prev, [updated.workspace!]));
          if (isNewWs) {
            void refreshWorkspaceSummaries({ skipWorkspaceId: activeWorkspaceIdRef.current });
            void refreshAntigravityProjects({ silent: true });
          }
        } else if (boundWsId && !workspacesRef.current.some((ws) => ws.id === boundWsId)) {
          void lokiroApi
            .listWorkspaces()
            .then((wsList) => {
              setWorkspaces(wsList);
              void refreshAntigravityProjects({ silent: true });
            })
            .catch(() => {});
        }
        return updated;
      }

      const existing = todosRef.current.find((item) => item.id === todoId);
      if (!existing) {
        throw new ApiError(tr("未找到目标待办。", "Todo not found."), 404, "NOT_FOUND");
      }
      const nowIso = new Date().toISOString();
      const patched: TodoItemWithWorkspace = {
        ...existing,
        ...(payload.title !== undefined && payload.title ? { title: payload.title } : {}),
        ...(payload.description !== undefined ? { description: payload.description } : {}),
        ...(payload.status !== undefined ? { status: payload.status } : {}),
        ...(payload.priority !== undefined ? { priority: payload.priority } : {}),
        ...(payload.source !== undefined ? { source: payload.source } : {}),
        ...(payload.tags !== undefined ? { tags: payload.tags } : {}),
        ...(payload.preferred_provider !== undefined ? { preferred_provider: payload.preferred_provider } : {}),
        ...(payload.model !== undefined ? { model: payload.model } : {}),
        ...(payload.effort !== undefined ? { effort: payload.effort } : {}),
        ...(payload.isolation_mode !== undefined ? { isolation_mode: payload.isolation_mode } : {}),
        ...(payload.cron_expr !== undefined ? { cron_expr: payload.cron_expr } : {}),
        ...(payload.scheduled_at !== undefined ? { scheduled_at: payload.scheduled_at } : {}),
        ...(payload.due_at !== undefined ? { due_at: payload.due_at } : {}),
        ...(payload.result_summary !== undefined ? { result_summary: payload.result_summary } : {}),
        ...(payload.result_payload !== undefined ? { result_payload: payload.result_payload } : {}),
        ...(payload.error_message !== undefined ? { error_message: payload.error_message, last_error: payload.error_message } : {}),
        ...(payload.metadata !== undefined ? { metadata: payload.metadata } : {}),
        updated_at: nowIso,
        ...(payload.status === "completed" && !existing.completed_at ? { completed_at: nowIso } : {}),
        ...(payload.status === "running" && !existing.started_at ? { started_at: nowIso, executed_at: nowIso } : {}),
      };

      const nextTodosBase = todosRef.current.map((item) => (item.id === todoId ? patched : item));
      const hasWorkspacePatch = payload.working_path !== undefined || payload.workspace_id !== undefined;
      if (hasWorkspacePatch) {
        const boundResult = applyBindTodoWorkspaceLocally(
          nextTodosBase,
          workspacesRef.current,
          todoId,
          {
            workspace_id: payload.workspace_id,
            working_path: payload.working_path,
            workspace_name: payload.workspace_name,
            default_isolation: payload.default_isolation,
            default_run_mode: payload.default_run_mode,
            antigravity_project_id: payload.antigravity_project_id,
          },
          {
            projects: antigravityProjects,
            hostProjectId: hostAntigravityProjectId,
            hostWorkspaceRoot,
            nowIso,
            createWorkspaceId: () => makeId("ws"),
          }
        );
        setTodos(boundResult.todos);
        if (boundResult.response.workspace_created && boundResult.response.workspace) {
          const newWs = boundResult.response.workspace;
          const nextSlices = { ...demoSlicesRef.current, [newWs.id]: emptyDemoSlice() };
          demoSlicesRef.current = nextSlices;
          setDemoSlicesByWorkspace(nextSlices);
          setWorkspaceSummaries((prev) => ({ ...prev, [newWs.id]: computeWorkspaceSummary(newWs.id, [], [], [], nowIso) }));
        }
        setWorkspaces(boundResult.workspaces);
        return boundResult.response.todo;
      }

      setTodos(nextTodosBase);
      return patched;
    },
    [antigravityProjects, emptyDemoSlice, hostAntigravityProjectId, hostWorkspaceRoot, refreshAntigravityProjects, refreshWorkspaceSummaries]
  );

  const deleteTodo = useCallback(
    async (todoId: string): Promise<void> => {
      clearDemoTodoTimers(todoId);
      if (backendModeRef.current === "live") {
        await lokiroApi.deleteTodo(todoId);
      }
      setTodos((prev) => prev.filter((item) => item.id !== todoId));
      notify("info", tr("已删除待办事项。", "Todo item deleted."));
    },
    [clearDemoTodoTimers, notify]
  );

  const runTodo = useCallback(
    async (todoId: string, req?: RunTodoRequest): Promise<TodoItemWithWorkspace> => {
      if (backendModeRef.current === "live") {
        const updated = await lokiroApi.runTodo(todoId, req);
        setTodos((prev) => upsertById(prev, [updated]));
        notify("info", tr(`已触发待办「${updated.title}」执行。`, `Dispatched to-do "${updated.title}".`));
        return updated;
      }
      const existing = todosRef.current.find((item) => item.id === todoId);
      if (!existing) {
        throw new ApiError(`To-do ${todoId} not found`, 404, "NOT_FOUND");
      }
      const nowIso = new Date().toISOString();
      const updated: TodoItemWithWorkspace = {
        ...existing,
        status: "queued",
        error_message: null,
        last_error: null,
        completed_at: null,
        preferred_provider: req?.preferred_provider !== undefined ? req.preferred_provider : existing.preferred_provider,
        model: req?.model !== undefined ? req.model : existing.model,
        effort: req?.effort !== undefined ? req.effort : existing.effort,
        updated_at: nowIso,
      };
      setTodos((prev) => prev.map((item) => (item.id === todoId ? updated : item)));
      scheduleDemoTodoExecution(todoId, req);
      notify("info", tr(`正在执行演示待办「${updated.title}」...`, `Running demo to-do "${updated.title}"...`));
      return updated;
    },
    [notify, scheduleDemoTodoExecution]
  );

  const cancelTodo = useCallback(
    async (todoId: string, reason?: string): Promise<TodoItemWithWorkspace> => {
      if (backendModeRef.current === "live") {
        const updated = await lokiroApi.cancelTodo(todoId, reason);
        setTodos((prev) => upsertById(prev, [updated]));
        notify("info", tr(`已取消待办「${updated.title}」。`, `Cancelled to-do "${updated.title}".`));
        return updated;
      }
      clearDemoTodoTimers(todoId);
      const existing = todosRef.current.find((item) => item.id === todoId);
      if (!existing) {
        throw new ApiError(`To-do ${todoId} not found`, 404, "NOT_FOUND");
      }
      const nowIso = new Date().toISOString();
      const errText = reason?.trim() || existing.error_message || null;
      const updated: TodoItemWithWorkspace = {
        ...existing,
        status: "cancelled",
        error_message: errText,
        last_error: errText,
        completed_at: nowIso,
        updated_at: nowIso,
      };
      setTodos((prev) => prev.map((item) => (item.id === todoId ? updated : item)));
      notify("info", tr(`已取消演示待办「${updated.title}」。`, `Cancelled demo to-do "${updated.title}".`));
      return updated;
    },
    [clearDemoTodoTimers, notify]
  );

  const executeTodo = useCallback(
    async (todoId: string, req: ExecuteTodoRequest = {}): Promise<ExecuteTodoResponse> => {
      if (backendModeRef.current === "live") {
        const res = await lokiroApi.executeTodo(todoId, req);
        setTodos((prev) => upsertById(prev, [res.todo]));
        if (res.workspace) {
          const isNewWs = Boolean(res.workspace_created) || !workspacesRef.current.some((ws) => ws.id === res.workspace!.id);
          setWorkspaces((prev) => upsertById(prev, [res.workspace!]));
          if (isNewWs) {
            void refreshWorkspaceSummaries({ skipWorkspaceId: activeWorkspaceIdRef.current });
            void refreshAntigravityProjects({ silent: true });
          }
        }
        return res;
      }
      const updated = await runTodo(todoId, {
        preferred_provider: req.provider,
        model: req.model,
        effort: req.effort,
      });
      return {
        todo: updated,
        workspace: updated.workspace ?? null,
        workspace_binding: updated.workspace_binding ?? null,
        workspace_created: false,
        normalized_root_path: updated.workspace_binding?.normalized_root_path ?? null,
        execution: {
          todo_id: updated.id,
          workspace_id: updated.workspace_id ?? null,
          workspace_created: false,
          normalized_root_path: updated.workspace_binding?.normalized_root_path ?? null,
          antigravity_project_id: updated.workspace_binding?.antigravity_project_id ?? null,
          conversation_id: null,
          provider: req.provider ?? updated.preferred_provider ?? "mock",
          transport: "in_process",
          model: req.model ?? updated.model ?? null,
          summary: tr("已加入演示执行队列。", "Queued demo execution."),
          raw_output: null,
          duration_ms: 0,
          succeeded: true,
          error: null,
        },
      };
    },
    [refreshAntigravityProjects, refreshWorkspaceSummaries, runTodo]
  );

  const bindTodoWorkspace = useCallback(
    async (todoId: string, req: BindTodoWorkspaceRequest): Promise<BindTodoWorkspaceResponse> => {
      const normalizedPath = req.working_path?.trim() ? normalizeWorkingPath(req.working_path) : undefined;
      const normalizedProjectId =
        req.antigravity_project_id !== undefined ? normalizeProjectIdInput(req.antigravity_project_id) : undefined;
      const payload: BindTodoWorkspaceRequest = {
        ...req,
        ...(normalizedPath !== undefined ? { working_path: normalizedPath } : {}),
        ...(normalizedProjectId !== undefined ? { antigravity_project_id: normalizedProjectId } : {}),
      };

      if (backendModeRef.current === "live") {
        const res = await lokiroApi.bindTodoWorkspace(todoId, payload);
        setTodos((prev) => upsertById(prev, [res.todo]));

        const boundWsId = resolveTodoWorkspaceId(res.todo);
        if (res.workspace) {
          const isNewWs = Boolean(res.workspace_created) || !workspacesRef.current.some((ws) => ws.id === res.workspace!.id);
          setWorkspaces((prev) => upsertById(prev, [res.workspace!]));
          if (isNewWs) {
            void refreshWorkspaceSummaries({ skipWorkspaceId: activeWorkspaceIdRef.current });
            void refreshAntigravityProjects({ silent: true });
          }
        } else if (boundWsId && (res.workspace_created || !workspacesRef.current.some((ws) => ws.id === boundWsId))) {
          void lokiroApi
            .listWorkspaces()
            .then((wsList) => {
              setWorkspaces(wsList);
              void refreshWorkspaceSummaries({ skipWorkspaceId: activeWorkspaceIdRef.current });
              void refreshAntigravityProjects({ silent: true });
            })
            .catch(() => {});
        }

        if (boundWsId) {
          const wsDisplayName =
            res.workspace?.name ??
            res.workspace_binding?.workspace_name ??
            workspacesRef.current.find((ws) => ws.id === boundWsId)?.name ??
            boundWsId;
          notify(
            "success",
            res.workspace_created
              ? tr(
                  `已创建工作区 "${wsDisplayName}" 并绑定到待办 "${res.todo.title}"。`,
                  `Created workspace "${wsDisplayName}" and bound todo "${res.todo.title}".`
                )
              : tr(
                  `已将待办 "${res.todo.title}" 绑定到工作区 "${wsDisplayName}"。`,
                  `Bound todo "${res.todo.title}" to workspace "${wsDisplayName}".`
                )
          );
        } else {
          notify("info", tr(`已解绑待办 "${res.todo.title}" 的工作区（转为全局事件）。`, `Unbound todo "${res.todo.title}" from workspace (now a global event).`));
        }
        return res;
      }

      // Offline Demo Mode
      const nowIso = new Date().toISOString();
      const result = applyBindTodoWorkspaceLocally(
        todosRef.current,
        workspacesRef.current,
        todoId,
        payload,
        {
          projects: antigravityProjects,
          hostProjectId: hostAntigravityProjectId,
          hostWorkspaceRoot,
          nowIso,
          createWorkspaceId: () => makeId("ws"),
        }
      );
      setTodos(result.todos);
      if (result.response.workspace_created && result.response.workspace) {
        const newWs = result.response.workspace;
        const nextSlices = { ...demoSlicesRef.current, [newWs.id]: emptyDemoSlice() };
        demoSlicesRef.current = nextSlices;
        setDemoSlicesByWorkspace(nextSlices);
        setWorkspaceSummaries((prev) => ({ ...prev, [newWs.id]: computeWorkspaceSummary(newWs.id, [], [], [], nowIso) }));
      }
      setWorkspaces(result.workspaces);

      if (result.response.workspace) {
        notify(
          "success",
          result.response.workspace_created
            ? tr(
                `已按路径创建演示工作区 "${result.response.workspace.name}" 并绑定待办。`,
                `Created demo workspace "${result.response.workspace.name}" and bound todo.`
              )
            : tr(
                `已将待办绑定到工作区 "${result.response.workspace.name}"。`,
                `Bound todo to workspace "${result.response.workspace.name}".`
              )
        );
      } else {
        notify("info", tr("已解绑待办工作区（转为全局事件）。", "Unbound todo workspace (now a global event)."));
      }
      return result.response;
    },
    [antigravityProjects, emptyDemoSlice, hostAntigravityProjectId, hostWorkspaceRoot, notify, refreshAntigravityProjects, refreshWorkspaceSummaries]
  );

  const resolveOrCreateWorkspaceByPath = useCallback(
    async (req: ResolveWorkspaceRequest): Promise<ResolveWorkspaceResult> => {
      const normalized = normalizeWorkingPath(req.root_path);
      if (!normalized) { throw new ApiError(tr("工作路径不能为空。", "Working path must not be empty."), 400, "VALIDATION_ERROR"); }
      const normalizedProjectId = normalizeProjectIdInput(req.antigravity_project_id);

      if (backendMode === "live") {
        let res: ResolveWorkspaceResult;
        try {
          res = await lokiroApi.resolveWorkspaceByPath({
            ...req,
            root_path: normalized,
            ...(req.antigravity_project_id !== undefined ? { antigravity_project_id: normalizedProjectId } : {}),
          });
        } catch (err) {
          if (!isEndpointUnsupported(err)) throw err;
          // Fallback for backends predating POST /api/v1/workspaces/resolve
          const existing = findWorkspaceByWorkingPath(workspaces, normalized);
          if (existing) {
            let resolvedExisting = existing;
            if (!existing.antigravity_project_id && normalizedProjectId) {
              try {
                resolvedExisting = await lokiroApi.updateWorkspace(existing.id, { antigravity_project_id: normalizedProjectId });
              } catch {
                // Keep existing workspace if legacy backend lacks PATCH project binding
              }
            }
            res = { workspace: resolvedExisting, created: false, normalized_root_path: normalizeWorkingPath(resolvedExisting.root_path) };
          } else {
            const created = await lokiroApi.createWorkspace({
              name: req.name?.trim() || deriveWorkspaceNameFromPath(normalized),
              root_path: normalized,
              description: req.description,
              default_isolation: req.default_isolation ?? "git_worktree",
              default_run_mode: req.default_run_mode,
              default_execution_mode: req.default_execution_mode,
              antigravity_project_id: normalizedProjectId,
              resolve_existing: true,
            });
            res = { workspace: created, created: true, normalized_root_path: normalizeWorkingPath(created.root_path) };
          }
        }
        setWorkspaces((prev) => upsertById(prev, [res.workspace]));
        if (res.workspace.id !== activeWorkspaceId) { beginWorkspaceSwitch(res.workspace.id); await loadWorkspaceData(res.workspace.id); }
        void refreshAntigravityProjects({ silent: true });
        notify(
          res.created ? "success" : "info",
          res.created ? tr(`已按路径创建工作区 "${res.workspace.name}" (${res.normalized_root_path})。`, `Created workspace "${res.workspace.name}" (${res.normalized_root_path}).`)
            : tr(`已切换到同路径工作区 "${res.workspace.name}" (${res.normalized_root_path})。`, `Switched to existing workspace "${res.workspace.name}" (${res.normalized_root_path}).`)
        );
        return res;
      }

      const existing = findWorkspaceByWorkingPath(workspaces, normalized);
      if (existing) {
        let resolvedExisting = existing;
        if (!existing.antigravity_project_id && normalizedProjectId) {
          resolvedExisting = { ...existing, antigravity_project_id: normalizedProjectId, updated_at: new Date().toISOString() };
          setWorkspaces((prev) => prev.map((w) => (w.id === existing.id ? resolvedExisting : w)));
        }
        if (resolvedExisting.id !== activeWorkspaceId) { snapshotActiveDemoSlice(); hydrateDemoSliceById(resolvedExisting.id); }
        notify(
          "info",
          tr(
            `已切换到同路径工作区 "${resolvedExisting.name}" (${normalizeWorkingPath(resolvedExisting.root_path)})。`,
            `Switched to existing workspace "${resolvedExisting.name}" (${normalizeWorkingPath(resolvedExisting.root_path)}).`
          )
        );
        return { workspace: resolvedExisting, created: false, normalized_root_path: normalizeWorkingPath(resolvedExisting.root_path) };
      }

      snapshotActiveDemoSlice();
      const nowIso = new Date().toISOString();
      const ws: Workspace = {
        id: makeId("ws"),
        name: req.name?.trim() || deriveWorkspaceNameFromPath(normalized),
        root_path: normalized,
        description: req.description ?? null,
        default_isolation: req.default_isolation ?? "git_worktree",
        default_run_mode: normalizeRunMode(req.default_run_mode),
        default_execution_mode: normalizeExecutionMode(req.default_execution_mode),
        antigravity_project_id: normalizedProjectId,
        created_at: nowIso,
        updated_at: nowIso,
      };
      const nextSlices = { ...demoSlicesRef.current, [ws.id]: emptyDemoSlice() };
      demoSlicesRef.current = nextSlices;
      setDemoSlicesByWorkspace(nextSlices);
      setWorkspaces((prev) => [...prev, ws]);
      hydrateDemoSliceById(ws.id);
      notify("success", tr(`已按路径创建演示工作区 "${ws.name}" (${normalized})。`, `Created demo workspace "${ws.name}" (${normalized}).`));
      return { workspace: ws, created: true, normalized_root_path: normalized };
    },
    [activeWorkspaceId, backendMode, beginWorkspaceSwitch, emptyDemoSlice, hydrateDemoSliceById, loadWorkspaceData, notify, refreshAntigravityProjects, snapshotActiveDemoSlice, workspaces]
  );

  const createTaskByWorkingPath = useCallback(
    async (req: CreateTaskByPathRequest): Promise<CreateTaskByPathResponse> => {
      const normalized = normalizeWorkingPath(req.working_path);
      if (!normalized) { throw new ApiError(tr("工作路径不能为空。", "Working path must not be empty."), 400, "VALIDATION_ERROR"); }
      const normalizedProjectId = normalizeProjectIdInput(req.antigravity_project_id);

      if (backendMode === "live") {
        let res: CreateTaskByPathResponse;
        try {
          res = await lokiroApi.createTaskByPath({
            ...req,
            working_path: normalized,
            ...(req.antigravity_project_id !== undefined ? { antigravity_project_id: normalizedProjectId } : {}),
          });
        } catch (err) {
          if (!isEndpointUnsupported(err)) throw err;
          // Graceful fallback: resolve/create workspace then POST /api/v1/workspaces/{id}/tasks
          const resolved = await resolveOrCreateWorkspaceByPath({
            root_path: normalized,
            name: req.workspace_name,
            description: req.workspace_description,
            default_isolation: req.default_isolation,
            antigravity_project_id: normalizedProjectId,
          });
          const {
            working_path: _wp,
            workspace_name: _wn,
            workspace_description: _wd,
            default_isolation: _di,
            antigravity_project_id: _ap,
            ...taskPayload
          } = req;
          const task = await lokiroApi.createTask(resolved.workspace.id, taskPayload);
          res = { workspace: resolved.workspace, workspace_created: resolved.created, normalized_root_path: resolved.normalized_root_path, task };
        }

        setWorkspaces((prev) => upsertById(prev, [res.workspace]));
        if (res.workspace.id === activeWorkspaceId) {
          taskMutationGenRef.current += 1;
          setTasks((prev) => upsertById(prev, [res.task]));
          setSelectedTaskId(res.task.id);
        } else {
          beginWorkspaceSwitch(res.workspace.id, { syncPersistence: true, preserveTaskId: res.task.id });
          await loadWorkspaceData(res.workspace.id);
        }
        void refreshAntigravityProjects({ silent: true });
        notify(
          "success",
          res.workspace_created ? tr(`已创建工作区 "${res.workspace.name}" 并新建任务 "${res.task.title}"。`, `Created workspace "${res.workspace.name}" and task "${res.task.title}".`) : tr(`任务 "${res.task.title}" 已自动归入工作区 "${res.workspace.name}"。`, `Task "${res.task.title}" grouped into workspace "${res.workspace.name}".`)
        );
        return res;
      }

      // Offline Demo Mode
      snapshotActiveDemoSlice();
      const existing = findWorkspaceByWorkingPath(workspaces, normalized);
      const nowIso = new Date().toISOString();
      const workspaceCreated = !existing;
      let targetWs: Workspace;
      if (existing) {
        if (!existing.antigravity_project_id && normalizedProjectId) {
          targetWs = { ...existing, antigravity_project_id: normalizedProjectId, updated_at: nowIso };
          setWorkspaces((prev) => prev.map((w) => (w.id === existing.id ? targetWs : w)));
        } else {
          targetWs = existing;
        }
      } else {
        targetWs = {
          id: makeId("ws"),
          name: req.workspace_name?.trim() || deriveWorkspaceNameFromPath(normalized),
          root_path: normalized,
          description: req.workspace_description ?? null,
          default_isolation: req.default_isolation ?? "git_worktree",
          antigravity_project_id: normalizedProjectId,
          created_at: nowIso,
          updated_at: nowIso,
        };
      }
      const baseSlice = demoSlicesRef.current[targetWs.id] ?? emptyDemoSlice();
      const createdTask = buildDemoTask(targetWs.id, { ...req, title: req.title.trim() }, nowIso, baseSlice.tasks.length, { status: "ready", isolation: targetWs.default_isolation });
      const nextSeq = (baseSlice.auditEvents[baseSlice.auditEvents.length - 1]?.seq ?? 0) + 1;
      const createdEv: AuditEvent = { seq: nextSeq, id: makeId("evt"), workspace_id: targetWs.id, run_id: null, task_id: createdTask.id, agent_id: null, event_type: "task.created", actor: "human_director", payload: { task_id: createdTask.id, title: createdTask.title, status: createdTask.status, working_path: normalized }, created_at: nowIso };
      const updatedSlice: DemoWorkspaceSlice = { ...baseSlice, tasks: [...baseSlice.tasks, createdTask], auditEvents: [...baseSlice.auditEvents, createdEv] };
      const nextSlices = { ...demoSlicesRef.current, [targetWs.id]: updatedSlice };
      demoSlicesRef.current = nextSlices;
      setDemoSlicesByWorkspace(nextSlices);
      if (workspaceCreated) { setWorkspaces((prev) => [...prev, targetWs]); }
      hydrateDemoSliceById(targetWs.id, createdTask.id);
      notify(
        "success", workspaceCreated ? tr(`已创建演示工作区 "${targetWs.name}" 并新建任务 "${createdTask.title}"。`, `Created demo workspace "${targetWs.name}" and task "${createdTask.title}".`) : tr(`任务 "${createdTask.title}" 已自动归入工作区 "${targetWs.name}"。`, `Task "${createdTask.title}" grouped into workspace "${targetWs.name}".`)
      );
      return { workspace: targetWs, workspace_created: workspaceCreated, normalized_root_path: normalized, task: createdTask };
    },
    [activeWorkspaceId, backendMode, beginWorkspaceSwitch, emptyDemoSlice, hydrateDemoSliceById, loadWorkspaceData, notify, refreshAntigravityProjects, resolveOrCreateWorkspaceByPath, snapshotActiveDemoSlice, workspaces]
  );

  // Immediately keep active workspace's summary in sync once hydrated (or in offline-demo)
  useEffect(() => {
    if (!activeWorkspaceId || backendMode === "connecting") return;
    if (backendMode === "live" && hydratedWorkspaceId !== activeWorkspaceId) return;
    const summary = computeWorkspaceSummary(activeWorkspaceId, tasks, runs, approvals, new Date().toISOString());
    setWorkspaceSummaries((prev) => {
      const existing = prev[activeWorkspaceId];
      if (
        existing &&
        existing.totalTasks === summary.totalTasks &&
        existing.runningTasks === summary.runningTasks &&
        existing.inReviewTasks === summary.inReviewTasks &&
        existing.doneTasks === summary.doneTasks &&
        existing.activeRuns === summary.activeRuns &&
        existing.pendingApprovals === summary.pendingApprovals
      ) { return prev; }
      return { ...prev, [activeWorkspaceId]: summary };
    });
  }, [activeWorkspaceId, approvals, backendMode, hydratedWorkspaceId, runs, tasks]);

  // Periodically refresh summaries for non-active workspaces in live mode
  useEffect(() => {
    if (backendMode !== "live" || workspaces.length <= 1) return;
    const timer = window.setInterval(() => {
      if (document.visibilityState === "hidden") return;
      void refreshWorkspaceSummaries({ targetWorkspaces: workspacesRef.current, skipWorkspaceId: activeWorkspaceIdRef.current });
    }, 30_000);
    return () => window.clearInterval(timer);
  }, [backendMode, workspaces.length, refreshWorkspaceSummaries]);

  // Sync active workspace, tab, and selected task when user navigates browser history
  useEffect(() => {
    const onPopState = () => {
      const urlTab = readTabFromSearch(window.location.search);
      if (urlTab && urlTab !== activeTabRef.current) {
        setActiveTab(urlTab);
      }
      const urlTaskId = readTaskIdFromSearch(window.location.search);
      const urlWsId = readWorkspaceIdFromSearch(window.location.search);
      if (urlWsId && urlWsId !== activeWorkspaceIdRef.current) {
        if (workspacesRef.current.some((w) => w.id === urlWsId)) {
          void selectWorkspace(urlWsId, { preserveTaskId: urlTaskId });
        }
      } else {
        setSelectedTaskId(urlTaskId);
      }
    };
    window.addEventListener("popstate", onPopState);
    return () => window.removeEventListener("popstate", onPopState);
  }, [selectWorkspace]);

  // Task & Edge actions
  const createTask = useCallback(
    async (req: CreateTaskRequest) => {
      if (backendMode === "live") {
        const created = await lokiroApi.createTask(activeWorkspaceId, req);
        taskMutationGenRef.current += 1;
        setTasks((prev) => upsertById(prev, [created]));
        notify("success", tr(`已创建任务 "${created.title}"。`, `Task "${created.title}" created.`));
        return created;
      }
      const created = buildDemoTask(activeWorkspaceId, req, new Date().toISOString(), tasks.length);
      setTasks((prev) => [...prev, created]);
      if (isScheduleConfigLike(created.metadata?.schedule)) {
        const sched = created.metadata.schedule;
        setSchedulesByTaskId((prev) => ({ ...prev, [created.id]: sched }));
      }
      appendLocalAudit("task.created", "human_director", { task_id: created.id, title: created.title, status: created.status });
      notify("success", tr(`已创建任务 "${created.title}"。`, `Task "${created.title}" created.`));
      return created;
    },
    [activeWorkspaceId, appendLocalAudit, backendMode, notify, tasks.length]
  );

  const createSubtask = useCallback(
    async (parentTaskId: string, req: CreateSubtaskRequest) => {
      if (backendMode === "live") {
        const res = await lokiroApi.createSubtask(parentTaskId, req);
        taskMutationGenRef.current += 1;
        setTasks((prev) => upsertById(prev, [res.task]));
        setEdges((prev) => upsertById(prev, [res.edge]));
        notify(
          "success",
          tr(
            `已添加子任务 "${res.task.title}" (${MAX_CHILDREN_PER_PARENT - res.remaining_child_slots}/${MAX_CHILDREN_PER_PARENT})。`,
            `Child case "${res.task.title}" added (${MAX_CHILDREN_PER_PARENT - res.remaining_child_slots}/${MAX_CHILDREN_PER_PARENT}).`
          )
        );
        return res;
      }

      const parent = tasks.find((t) => t.id === parentTaskId);
      if (!parent) { throw new ApiError(`Parent task ${parentTaskId} not found`, 404); }
      const authorType = req.created_by_type ?? "human";
      if (authorType === "agent" && (parent.created_by_type ?? "human") !== "human") { throw new ApiError("Agents can only create child nodes one layer beneath human-created tasks.", 403, "POLICY_VIOLATION"); }
      const childIds = new Set<string>([...tasks.filter((t) => t.parent_task_id === parentTaskId && t.status !== "cancelled").map((t) => t.id), ...edges .filter((e) => e.from_task_id === parentTaskId && tasks.some((t) => t.id === e.to_task_id && t.status !== "cancelled")) .map((e) => e.to_task_id)]);
      if (childIds.size >= MAX_CHILDREN_PER_PARENT) { throw new ApiError(`Parent task already has ${MAX_CHILDREN_PER_PARENT} child nodes.`, 403, "POLICY_VIOLATION"); }
      const nowIso = new Date().toISOString();
      const child = buildDemoTask(activeWorkspaceId, { ...req, status: "ready" }, nowIso, childIds.size, {
        priority: parent.priority, isolation: parent.isolation_mode === "read_only" ? "read_only" : "git_worktree", approval: "on_complete", discovery: parent.discovery_policy, contextDocs: parent.context_doc_ids, provider: parent.preferred_provider ?? null, parentId: parent.id,
        px: parent.position_x + (childIds.size - 1) * 260, py: parent.position_y + 180,
      });
      const edge: TaskEdge = { id: makeId("edge"), workspace_id: activeWorkspaceId, from_task_id: parent.id, to_task_id: child.id, kind: req.edge_kind ?? "hard_dependency", condition: null, created_at: nowIso };
      setTasks((prev) => [...prev, child]);
      setEdges((prev) => [...prev, edge]);
      const remaining = Math.max(0, MAX_CHILDREN_PER_PARENT - (childIds.size + 1));
      notify("success", tr(`已创建演示子任务 "${child.title}"。`, `Demo child case "${child.title}" created.`));
      return { task: child, edge, remaining_child_slots: remaining, max_children_per_parent: MAX_CHILDREN_PER_PARENT };
    },
    [activeWorkspaceId, backendMode, edges, notify, tasks]
  );

  const generateTaskTitle = useCallback(
    async (req: GenerateTaskTitleRequest, workspaceIdOverride?: string): Promise<GenerateTaskTitleResponse> => {
      const rawText = req.text.trim();
      const existingDesc = req.description?.trim() ?? "";
      const localFallback = (): GenerateTaskTitleResponse => {
        const title = compactLocalTaskTitle(rawText, 40);
        return { title, description: mergePreservedTaskDescription(rawText, existingDesc, title), generated_by: "local_compactor", compacted: title !== rawText };
      };
      if (!rawText) { return { title: "", description: existingDesc, generated_by: "local_compactor", compacted: false }; }
      const targetWsId = workspaceIdOverride || activeWorkspaceId;
      if (backendMode === "live" && targetWsId) { try { return await lokiroApi.generateTaskTitle(targetWsId, req); } catch { return localFallback(); } }
      return localFallback();
    },
    [activeWorkspaceId, backendMode]
  );

  const decomposeTask = useCallback(
    async (taskId: string, req: DecomposeTaskRequest = {}) => {
      const reqWsId = activeWorkspaceId;
      const reqSwitchGen = wsSyncRef.current.switchGen;
      const isCurrentWs = () => wsSyncRef.current.isWorkspaceCurrent(reqWsId, reqSwitchGen);
      setDecomposingTaskIds((prev) => ({ ...prev, [taskId]: true }));
      try {
        if (backendMode === "live") {
          const res = await lokiroApi.decomposeTask(taskId, req);
          if (!isCurrentWs()) return res;
          taskMutationGenRef.current += 1;
          setTasks((prev) => upsertById(prev, res.created_tasks));
          setEdges((prev) => upsertById(prev, res.created_edges));
          notify("success", res.summary || tr(`已自动拆解创建 ${res.created_tasks.length} 个子任务。`, `Created ${res.created_tasks.length} child case(s).`));
          return res;
        }
        const parent = tasks.find((t) => t.id === taskId);
        if (!parent) { throw new ApiError(`Task ${taskId} not found`, 404); }
        appendLocalAudit("task.decompose_dispatched", "system", { provider: parent.preferred_provider ?? "mock", model: parent.metadata?.model ?? "mock-planner" }, { task_id: taskId });
        const compactParentTitle = compactLocalTaskTitle(parent.title, 28);
        const res1 = await createSubtask(taskId, {
          title: `${compactParentTitle} — Case 1`,
          description: "Demo top-down decomposed leaf optimization case.", created_by_type: "agent", created_by_id: "demo-planner", isolation_mode: "git_worktree", approval_policy: "on_complete", write_scope: parent.write_scope,
        });
        const summary = `Demo decomposed 1 child case under "${parent.title}".`;
        appendLocalAudit("task.decompose_completed", "agent:demo-planner", { provider: parent.preferred_provider ?? "mock", model: parent.metadata?.model ?? "mock-planner", created_count: 1, summary }, { task_id: taskId });
        return { parent_task_id: taskId, created_tasks: [res1.task], created_edges: [res1.edge], remaining_child_slots: res1.remaining_child_slots, summary };
      } finally {
        if (isCurrentWs()) { setDecomposingTaskIds((prev) => { const next = { ...prev }; delete next[taskId]; return next; }); }
      }
    },
    [activeWorkspaceId, appendLocalAudit, backendMode, createSubtask, notify, tasks]
  );

  const decomposeTasksBatch = useCallback(
    async (taskIds: string[], req: Omit<DecomposeBatchRequest, "task_ids"> = {}) => {
      const uniqueIds = Array.from(new Set(taskIds.map((id) => id.trim()).filter(Boolean)));
      if (uniqueIds.length === 0) return null;
      const reqWsId = activeWorkspaceId;
      const reqSwitchGen = wsSyncRef.current.switchGen;
      const isCurrentWs = () => wsSyncRef.current.isWorkspaceCurrent(reqWsId, reqSwitchGen);
      setDecomposingTaskIds((prev) => { const next = { ...prev }; for (const id of uniqueIds) next[id] = true; return next; });
      try {
        if (backendMode === "live") {
          const res = await lokiroApi.decomposeTasksBatch(reqWsId, { ...req, task_ids: uniqueIds });
          if (!isCurrentWs()) return res;
          await loadWorkspaceData(reqWsId);
          notify(
            res.failed > 0 ? "info" : "success",
            res.failed > 0 ? tr(
                  `并行拆解完成：${res.succeeded}/${res.total_requested} 成功，${res.failed} 失败。`,
                  `Parallel decompose finished: ${res.succeeded}/${res.total_requested} succeeded, ${res.failed} failed.`
                ) : tr(`已并行拆解 ${res.succeeded} 个任务。`, `Decomposed ${res.succeeded} task(s) in parallel.`)
          );
          return res;
        }
        const results = await Promise.all(
          uniqueIds.map(async (id) => {
            try {
              const outcome = await decomposeTask(id, req);
              return { task_id: id, ok: true, outcome };
            } catch (err) {
              return { task_id: id, ok: false, error: err instanceof Error ? err.message : String(err) };
            }
          })
        );
        const succeeded = results.filter((r) => r.ok).length;
        const failed = results.length - succeeded;
        return { workspace_id: reqWsId, total_requested: results.length, succeeded, failed, results };
      } catch (err) {
        if (isCurrentWs()) { notify("error", err instanceof Error ? err.message : tr("并行拆解失败", "Parallel decompose failed")); }
        throw err;
      } finally {
        if (isCurrentWs()) { setDecomposingTaskIds((prev) => { const next = { ...prev }; for (const id of uniqueIds) delete next[id]; return next; }); }
      }
    },
    [activeWorkspaceId, backendMode, decomposeTask, loadWorkspaceData, notify]
  );

  const updateTask = useCallback(
    async (taskId: string, patch: UpdateTaskRequest) => {
      if (backendMode === "live") {
        try {
          const updated = await lokiroApi.updateTask(taskId, patch);
          taskMutationGenRef.current += 1;
          setTasks((prev) => prev.map((t) => (t.id === taskId ? updated : t)));
          return updated;
        } catch (err) {
          if (err instanceof ApiError && err.status === 409) {
            notify("error", tr("乐观锁冲突：任务已被并发修改，正在刷新。", "Optimistic lock conflict: task was modified concurrently. Refreshing."));
            await loadWorkspaceData(activeWorkspaceId);
          } else { notify("error", err instanceof Error ? err.message : tr("更新任务失败", "Failed to update task")); }
          throw err;
        }
      }

      const currentTask = tasks.find((t) => t.id === taskId);
      if (!currentTask) { throw new ApiError(`Task ${taskId} not found`, 404); }
      if (patch.expected_version !== undefined && currentTask.version !== patch.expected_version) { throw new ApiError("Version conflict on task", 409); }
      const nextStatus = patch.status ?? currentTask.status;
      const clearAssignment = patch.assigned_agent_id === undefined &&
        nextStatus !== currentTask.status &&
        (nextStatus === "backlog" || nextStatus === "ready" || nextStatus === "blocked" || nextStatus === "cancelled");
      const resolvedPriority =
        patch.priority ??
        (patch.priority_level ? priorityLevelToWeight(patch.priority_level) : currentTask.priority);
      const mergedMetadata = {
        ...(patch.metadata ?? currentTask.metadata),
        ...(patch.priority_level ? { priority_level: patch.priority_level } : {}),
      };
      const result: TaskNode = {
        ...currentTask, title: patch.title ?? currentTask.title, description: patch.description ?? currentTask.description, status: nextStatus, priority: resolvedPriority, isolation_mode: patch.isolation_mode ?? currentTask.isolation_mode,
        approval_policy: patch.approval_policy ?? currentTask.approval_policy, discovery_policy: patch.discovery_policy ?? currentTask.discovery_policy, write_scope: patch.write_scope ?? currentTask.write_scope, read_scope: patch.read_scope ?? currentTask.read_scope,
        context_doc_ids: patch.context_doc_ids ?? currentTask.context_doc_ids, assigned_agent_id: patch.assigned_agent_id !== undefined ? patch.assigned_agent_id : clearAssignment ? null : currentTask.assigned_agent_id, preferred_provider: patch.preferred_provider !== undefined ? patch.preferred_provider : currentTask.preferred_provider,
        kanban_column: patch.kanban_column ?? patch.status ?? currentTask.kanban_column, position_x: patch.position_x ?? currentTask.position_x, position_y: patch.position_y ?? currentTask.position_y, metadata: mergedMetadata, version: currentTask.version + 1, updated_at: new Date().toISOString(),
      };
      setTasks((prev) => prev.map((t) => (t.id === taskId ? result : t)));
      if (nextStatus !== currentTask.status) {
        setRunSteps((prev) => prev.map((s) => s.task_id === taskId ? { ...s, status: nextStatus, agent_id: clearAssignment ? null : s.agent_id } : s));
        if (nextStatus !== "claimed" && nextStatus !== "running") {
          setLeases((prev) => prev.filter((l) => l.task_id !== taskId));
          setAgents((prev) => prev.map((a) => a.current_task_id === taskId ? { ...a, status: "idle", current_task_id: null } : a));
        }
        if (nextStatus !== "in_review") {
          setApprovals((prev) =>
            prev.map((a) =>
              a.task_id === taskId && a.kind === "task_completion" && a.status === "pending" ? { ...a, status: "expired", decided_by: "system", decided_at: result.updated_at } : a
            )
          );
        }
      }
      if (patch.status || patch.title) {
        appendLocalAudit("task.updated", "human_director", { title: result.title, status: result.status, previous_status: currentTask.status, version: result.version }, { task_id: taskId });
      }
      return result;
    },
    [activeWorkspaceId, appendLocalAudit, backendMode, loadWorkspaceData, notify, tasks]
  );

  const deleteTask = useCallback(
    async (taskId: string) => {
      const preTasks = tasksRef.current;
      const preEdges = edgesRef.current;
      const preDeletedIds = collectCascadeDeleteTaskIds(taskId, preTasks, preEdges);

      if (backendMode === "live") { await lokiroApi.deleteTask(taskId); taskMutationGenRef.current += 1; }

      const currentTasks = tasksRef.current;
      const currentEdges = edgesRef.current;
      const postDeletedIds = collectCascadeDeleteTaskIds(taskId, currentTasks, currentEdges);
      const deletedIds = Array.from(new Set([...preDeletedIds, ...postDeletedIds]));
      const deletedSet = new Set(deletedIds);
      const cascadedChildIds = deletedIds.filter((id) => id !== taskId);
      const descendantCount = cascadedChildIds.length;
      const taskById = new Map<string, TaskNode>();
      for (const item of preTasks) taskById.set(item.id, item);
      for (const item of currentTasks) taskById.set(item.id, item);
      const nowIso = new Date().toISOString();

      setTasks((prev) => prev.filter((t) => !deletedSet.has(t.id)));
      setSchedulesByTaskId((prev) => {
        let changed = false;
        for (const id of deletedIds) { if (id in prev) { changed = true; break; } }
        if (!changed) return prev;
        const next = { ...prev };
        for (const id of deletedIds) delete next[id];
        return next;
      });
      setEdges((prev) => prev.filter((e) => !deletedSet.has(e.from_task_id) && !deletedSet.has(e.to_task_id)));
      setRunSteps((prev) => prev.filter((s) => !deletedSet.has(s.task_id)));
      setLeases((prev) => prev.filter((l) => !deletedSet.has(l.task_id)));
      setDecomposingTaskIds((prev) => {
        let changed = false;
        for (const id of deletedIds) { if (id in prev) { changed = true; break; } }
        if (!changed) return prev;
        const next = { ...prev };
        for (const id of deletedIds) { delete next[id]; }
        return next;
      });
      setAgents((prev) => prev.map((a) => a.current_task_id && deletedSet.has(a.current_task_id) ? { ...a, status: "idle", current_task_id: null } : a));
      setApprovals((prev) =>
        prev.map((a) => a.task_id && deletedSet.has(a.task_id) && a.status === "pending" ? { ...a, status: "expired", decided_by: "human_director", decided_at: nowIso } : a)
      );
      if (backendMode !== "live") {
        for (const childId of cascadedChildIds) {
          const childTask = taskById.get(childId);
          appendLocalAudit("task.deleted", "human_director", { task_id: childId, title: childTask?.title ?? childId, parent_task_id: childTask?.parent_task_id ?? null, cascaded_from_task_id: taskId }, { task_id: childId });
        }
        const rootTask = taskById.get(taskId);
        appendLocalAudit("task.deleted", "human_director", { task_id: taskId, title: rootTask?.title ?? taskId, parent_task_id: rootTask?.parent_task_id ?? null, deleted_task_ids: deletedIds, cascaded_child_ids: cascadedChildIds }, { task_id: taskId });
      }
      setSelectedTaskId((prev) => (prev && deletedSet.has(prev) ? null : prev));
      notify("info", descendantCount > 0 ? tr(`已删除任务及 ${descendantCount} 个子节点。`, `Deleted task and ${descendantCount} child node(s).`) : tr("已删除任务。", "Task deleted."));
    },
    [appendLocalAudit, backendMode, edges, notify, tasks]
  );

  const createEdge = useCallback(
    async (req: CreateEdgeRequest) => {
      if (req.from_task_id === req.to_task_id) { notify("error", tr("不能将任务连接到自身。", "Cannot connect a task to itself.")); return null; }
      const duplicate = edges.some((e) => e.from_task_id === req.from_task_id && e.to_task_id === req.to_task_id && e.kind === req.kind);
      if (duplicate) { notify("info", tr("这两个任务之间已存在相同的依赖连线。", "Edge already exists between these tasks.")); return null; }
      if (backendMode === "live") { const edge = await lokiroApi.createEdge(activeWorkspaceId, req); taskMutationGenRef.current += 1; setEdges((prev) => upsertById(prev, [edge])); return edge; }
      const edge: TaskEdge = { id: makeId("edge"), workspace_id: activeWorkspaceId, from_task_id: req.from_task_id, to_task_id: req.to_task_id, kind: req.kind, condition: req.condition ?? null, created_at: new Date().toISOString() };
      setEdges((prev) => [...prev, edge]);
      return edge;
    },
    [activeWorkspaceId, backendMode, edges, notify]
  );

  const deleteEdge = useCallback(
    async (edgeId: string) => {
      const targetEdge = edges.find((e) => e.id === edgeId);
      if (backendMode === "live") { await lokiroApi.deleteEdge(edgeId); taskMutationGenRef.current += 1; }
      const nextEdges = edges.filter((e) => e.id !== edgeId);
      setEdges(nextEdges);
      if (targetEdge) {
        const stillLinked = nextEdges.some((e) => e.from_task_id === targetEdge.from_task_id && e.to_task_id === targetEdge.to_task_id);
        if (!stillLinked) { setTasks((prev) => prev.map((t) => t.id === targetEdge.to_task_id && t.parent_task_id === targetEdge.from_task_id ? { ...t, parent_task_id: null } : t)); }
      }
    },
    [backendMode, edges]
  );

  // Compiler & Workflow Runs
  const compileWorkflow = useCallback(
    async (options: CompileOptions): Promise<CompiledPlan> => {
      if (backendMode === "live") { const plan = await lokiroApi.compilePlan(activeWorkspaceId, options); setLastCompiledPlan(plan); return plan; }
      const plan = compilePlanLocally(activeWorkspaceId, tasks, edges, docs, options);
      setLastCompiledPlan(plan);
      return plan;
    },
    [activeWorkspaceId, backendMode, docs, edges, tasks]
  );

  const startWorkflowRun = useCallback(
    async (req: StartRunRequest) => {
      if (backendMode === "live") {
        const res = await lokiroApi.startRun(activeWorkspaceId, req);
        const run = "run" in res ? res.run : res;
        const steps = "steps" in res ? res.steps : [];
        setRuns((prev) => [run, ...prev.filter((r) => r.id !== run.id)]);
        setActiveRunId(run.id);
        setRunSteps(steps);
        setCompileModalEntryIds(null);
        notify("success", tr(`工作流运行 ${run.id.slice(0, 10)} 已启动。`, `Workflow run ${run.id.slice(0, 10)} started.`));
        await loadWorkspaceData(activeWorkspaceId);
        return run;
      }

      // Offline Demo Run + Optional Mock Agent DAG Simulation
      let effectiveTasks = tasks;
      let plan = compilePlanLocally(activeWorkspaceId, effectiveTasks, edges, docs, {
        entry_task_ids: req.entry_task_ids,
        include_pinned_context: req.include_pinned_context ?? true,
      });
      if (req.reset_done_tasks && !plan.has_errors) {
        const inc = new Set(plan.included_task_ids);
        effectiveTasks = tasks.map((task) =>
          inc.has(task.id) &&
          (task.status === "done" || task.status === "failed" || task.status === "in_review" || task.status === "blocked" || task.status === "claimed" || task.status === "running")
            ? { ...task, status: "ready", kanban_column: "ready", assigned_agent_id: null }
            : task
        );
        setTasks(effectiveTasks);
        plan = compilePlanLocally(activeWorkspaceId, effectiveTasks, edges, docs, {
          entry_task_ids: req.entry_task_ids,
          include_pinned_context: req.include_pinned_context ?? true,
        });
      }

      const runId = makeId("run");
      const nowIso = new Date().toISOString();
      const shouldSupersede = req.supersede_active_runs !== false;
      const includedSet = new Set(plan.included_task_ids);
      const supersededRunIds = shouldSupersede
        ? runs
            .filter(
              (r) =>
                (r.status === "running" || r.status === "waiting_approval" || r.status === "paused") &&
                (r.compiled_plan.included_task_ids?.length ? r.compiled_plan.included_task_ids : r.compiled_plan.entry_task_ids ?? []).some((tid) => includedSet.has(tid))
            )
            .map((r) => r.id)
        : [];
      if (supersededRunIds.length > 0) {
        for (const t of mockTimersRef.current) { window.clearTimeout(t); }
        mockTimersRef.current = [];
      }
      const supersededSet = new Set(supersededRunIds);

      const plannedTasks = plan.tasks ?? [];
      const effectiveTaskById = new Map(effectiveTasks.map((t) => [t.id, t]));
      const doneTaskIds = new Set(effectiveTasks.filter((t) => t.status === "done").map((t) => t.id));
      const preservedInReviewIds = new Set(
        !req.reset_done_tasks
          ? effectiveTasks.filter((t) => t.status === "in_review").map((t) => t.id)
          : []
      );
      const plannedIdSet = new Set(plannedTasks.map((pt) => pt.task_id));
      const isDepsSatisfied = (pt: (typeof plannedTasks)[number], completed: Set<string>) =>
        (pt.depends_on_task_ids ?? []).every((depId) => completed.has(depId) || !plannedIdSet.has(depId));

      const activeWsObj = workspaces.find((w) => w.id === activeWorkspaceId);
      const effectiveRunMode: RunMode = normalizeRunMode(req.run_mode ?? activeWsObj?.default_run_mode);
      const effectiveExecutionMode: ExecutionMode = normalizeExecutionMode(
        req.execution_mode ?? activeWsObj?.default_execution_mode
      );
      const singleWindowConvId =
        effectiveExecutionMode === "sequential_single_window" ? makeId("conv-sw") : null;

      const newRun: WorkflowRun = {
        id: runId,
        workspace_id: activeWorkspaceId,
        plan_hash: plan.plan_hash,
        compiled_plan: plan,
        status: "running",
        run_mode: effectiveRunMode,
        execution_mode: effectiveExecutionMode,
        single_window_conversation_id: singleWindowConvId,
        triggered_by: req.triggered_by ?? "human_director",
        started_at: nowIso,
        created_at: nowIso,
      };
      const steps: RunStep[] = plannedTasks.map((pt) => {
        const taskNode = effectiveTaskById.get(pt.task_id);
        const preservedStatus =
          !req.reset_done_tasks && (taskNode?.status === "done" || taskNode?.status === "in_review")
            ? taskNode.status
            : null;
        return {
          id: makeId("step"),
          run_id: runId,
          task_id: pt.task_id,
          agent_id: req.dispatch_mock_agents ? "agent-mock-1" : pt.assigned_agent_id ?? null,
          status: preservedStatus ?? (isDepsSatisfied(pt, doneTaskIds) ? "ready" : "blocked"),
          worktree_path: pt.isolation_mode === "git_worktree" ? `.lokiro/worktrees/${runId}/${pt.task_id}` : null,
        };
      });

      const initialReadyIds = new Set(
        plannedTasks
          .filter((pt) => !doneTaskIds.has(pt.task_id) && !preservedInReviewIds.has(pt.task_id) && isDepsSatisfied(pt, doneTaskIds))
          .map((pt) => pt.task_id)
      );
      const initialBlockedIds = new Set(
        plannedTasks
          .filter((pt) => !doneTaskIds.has(pt.task_id) && !preservedInReviewIds.has(pt.task_id) && !isDepsSatisfied(pt, doneTaskIds))
          .map((pt) => pt.task_id)
      );
      setTasks((prev) =>
        prev.map((t) =>
          t.status === "done" || t.status === "cancelled" || preservedInReviewIds.has(t.id)
            ? t
            : initialReadyIds.has(t.id)
            ? { ...t, status: "ready", kanban_column: "ready", assigned_agent_id: null }
            : initialBlockedIds.has(t.id)
            ? { ...t, status: "blocked", kanban_column: "blocked", assigned_agent_id: null }
            : t
        )
      );
      setRuns((prev) => [
        newRun,
        ...prev.map((r) => (supersededSet.has(r.id) ? { ...r, status: "cancelled" as const, finished_at: nowIso } : r)),
      ]);
      setActiveRunId(runId);
      setRunSteps(steps);
      setCompileModalEntryIds(null);
      appendLocalAudit(
        "run.started",
        "human_director",
        {
          entry_task_ids: req.entry_task_ids,
          plan_hash: plan.plan_hash,
          run_mode: effectiveRunMode,
          execution_mode: effectiveExecutionMode,
          ...(singleWindowConvId ? { single_window_conversation_id: singleWindowConvId } : {}),
          superseded_run_ids: supersededRunIds,
        },
        { run_id: runId }
      );

      if (effectiveRunMode === "turbo") {
        // Offline Turbo mode: auto-review and approve pending workspace approvals linked to included tasks.
        const demoReviewer = "turbo_reviewer:demo/auto";
        const turboNowIso = new Date().toISOString();
        const matchingPending = approvals.filter(
          (a) =>
            a.status === "pending" &&
            (a.kind === "task_completion" || a.kind === "context_patch" || a.kind === "command_execution") &&
            (!a.task_id || includedSet.has(a.task_id))
        );
        if (matchingPending.length > 0) {
          const approvedTaskIds = new Set<string>();
          setApprovals((prev) =>
            prev.map((a) => {
              if (!matchingPending.some((m) => m.id === a.id)) return a;
              if (a.kind === "task_completion" && a.task_id) approvedTaskIds.add(a.task_id);
              const aiSummary: ApprovalAiSummary = {
                conclusion: tr("Turbo 演示评审通过，已自动合并并推进下游任务。", "Turbo demo review passed; auto-merged and advanced downstream tasks."),
                highlights: [a.title],
                verification: tr("演示校验通过", "Demo verification passed"),
                risks: [],
                recommendation: "approve",
                recommendation_reason: tr("交付清晰且无阻塞风险，Turbo 自动同意。", "Deliverable clear with no blockers; Turbo auto-approved."),
                provider: "demo",
                model: "auto",
                generated_at: turboNowIso,
              };
              return {
                ...a,
                run_id: runId,
                status: "approved" as const,
                decided_by: demoReviewer,
                decision_note: `[Turbo AI Review] ${aiSummary.conclusion}`,
                decided_at: turboNowIso,
                payload: { ...(a.payload ?? {}), ai_summary: aiSummary },
              };
            })
          );
          if (approvedTaskIds.size > 0) {
            for (const tid of approvedTaskIds) doneTaskIds.add(tid);
            setTasks((prev) =>
              prev.map((t) => (approvedTaskIds.has(t.id) ? { ...t, status: "done", kanban_column: "done" } : t))
            );
            setRunSteps((prev) =>
              prev.map((s) =>
                s.run_id === runId && approvedTaskIds.has(s.task_id)
                  ? { ...s, status: "done", finished_at: turboNowIso }
                  : s
              )
            );
          }
          for (const app of matchingPending) {
            appendLocalAudit("turbo.review_started", "system:turbo_reviewer", { approval_id: app.id, kind: app.kind, task_id: app.task_id }, { run_id: runId, task_id: app.task_id, agent_id: app.agent_id });
            appendLocalAudit(
              "turbo.review_decided",
              demoReviewer,
              {
                approval_id: app.id,
                decision: "approve",
                reviewer: demoReviewer,
                model: "auto",
                conclusion: tr("Turbo 演示评审通过，已自动合并并推进下游任务。", "Turbo demo review passed; auto-merged and advanced downstream tasks."),
                reason: "auto-approved in demo turbo mode",
              },
              { run_id: runId, task_id: app.task_id, agent_id: app.agent_id }
            );
          }
        }
      }

      if (req.dispatch_mock_agents) {
        notify("info", tr("演示运行已启动 —— 正在按 DAG 依赖调度模拟 Agent...", "Demo run started — dispatching simulated Mock Agents along the DAG..."));
        setAgents((prev) =>
          prev.some((a) => a.provider === "mock")
            ? prev
            : [
                ...prev,
                {
                  id: "agent-mock-1",
                  workspace_id: activeWorkspaceId,
                  name: "mock-dag-runner",
                  provider: "mock",
                  transport: "in_process",
                  status: "busy",
                  capabilities: ["mock-runner", "worktree", "handoff"],
                  last_heartbeat_at: nowIso,
                  metadata: { mode: "deterministic-demo" },
                  registered_at: nowIso,
                },
              ]
        );

        const demoChildIdsByParent = new Map<string, string[]>();
        for (const t of effectiveTasks) {
          if (t.parent_task_id && t.status !== "cancelled") {
            const list = demoChildIdsByParent.get(t.parent_task_id) ?? [];
            list.push(t.id);
            demoChildIdsByParent.set(t.parent_task_id, list);
          }
        }
        const mergedCountByParent = new Map<string, number>();
        const resolveTaskMeta = (pt: (typeof plannedTasks)[number]) => {
          const taskNode = effectiveTasks.find((t) => t.id === pt.task_id);
          const childIds = demoChildIdsByParent.get(pt.task_id) ?? [];
          const isParentRollup = !pt.is_leaf && childIds.length > 0;
          return {
            taskNode,
            childIds,
            isParentRollup,
            model: taskNode?.metadata?.model ?? req.default_model ?? "mock-dag-runner",
            provider: taskNode?.preferred_provider ?? req.default_provider ?? "mock",
          };
        };

        const simDone = new Set<string>(doneTaskIds);
        const simPending = new Set<string>(
          plannedTasks.filter((pt) => !simDone.has(pt.task_id)).map((pt) => pt.task_id)
        );
        const unlockedNotified = new Set<string>(initialReadyIds);

        const finishRun = () => {
          setRuns((prev) =>
            prev.map((r) => (r.id === runId ? { ...r, status: "completed", finished_at: new Date().toISOString() } : r))
          );
          appendLocalAudit("run.completed", "system", { plan_hash: plan.plan_hash }, { run_id: runId });
          notify("success", tr("模拟 Agent DAG 执行已完成。", "Mock agent DAG execution completed."));
        };

        const scheduleReadyBatch = (batchIndex: number) => {
          const allReady = plannedTasks.filter(
            (pt) => simPending.has(pt.task_id) && isDepsSatisfied(pt, simDone)
          );
          const readyBatch =
            effectiveExecutionMode === "sequential_single_window" ? allReady.slice(0, 1) : allReady;
          if (readyBatch.length === 0) {
            finishRun();
            return;
          }
          for (const pt of readyBatch) {
            simPending.delete(pt.task_id);
          }

          mockTimersRef.current.push(
            window.setTimeout(() => {
              for (const pt of readyBatch) {
                const { childIds, isParentRollup, model, provider } = resolveTaskMeta(pt);
                const stepPhase = isParentRollup ? "optimizing" : "executing";
                const stepRole = isParentRollup ? "parent_rollup" : "leaf";
                setRunSteps((prev) =>
                  prev.map((s) =>
                    s.run_id === runId && s.task_id === pt.task_id
                      ? { ...s, status: "running", agent_id: "agent-mock-1", provider, model, started_at: new Date().toISOString() }
                      : s
                  )
                );
                setTasks((prev) =>
                  prev.map((t) =>
                    t.id === pt.task_id
                      ? {
                          ...t,
                          status: "running",
                          kanban_column: "running",
                          assigned_agent_id: "agent-mock-1",
                          ...(singleWindowConvId
                            ? { metadata: { ...(t.metadata ?? {}), single_window_conversation_id: singleWindowConvId } }
                            : {}),
                        }
                      : t
                  )
                );
                const evMeta = {
                  phase: stepPhase,
                  step_role: stepRole,
                  provider,
                  requested_model: model,
                  model,
                  execution_mode: effectiveExecutionMode,
                  ...(singleWindowConvId
                    ? {
                        conversation_id: singleWindowConvId,
                        single_window_conversation_id: singleWindowConvId,
                        shared_conversation: true,
                      }
                    : {}),
                };
                appendLocalAudit("orchestrator.step_dispatched", "system", { ...evMeta, child_task_ids: childIds }, { run_id: runId, task_id: pt.task_id, agent_id: "agent-mock-1" });
                appendLocalAudit("run.step_started", "agent:agent-mock-1", evMeta, { run_id: runId, task_id: pt.task_id, agent_id: "agent-mock-1" });
              }

              mockTimersRef.current.push(
                window.setTimeout(() => {
                  const mergeableItems: typeof readyBatch = [];
                  readyBatch.forEach((pt, itemIdx) => {
                    const { taskNode, isParentRollup, model, provider } = resolveTaskMeta(pt);
                    simDone.add(pt.task_id);
                    const handoffSummary = isParentRollup
                      ? "Parent roll-up optimization completed."
                      : `Mock agent completed task ${pt.task_id.slice(0, 8)}.`;
                    setRunSteps((prev) =>
                      prev.map((s) =>
                        s.run_id === runId && s.task_id === pt.task_id
                          ? {
                              ...s,
                              status: "done",
                              provider,
                              effective_model: model,
                              actual_model: model,
                              diff_summary: `${pt.write_scope[0] ?? "workspace"} | 42 +++`,
                              handoff_summary: handoffSummary,
                              finished_at: new Date().toISOString(),
                            }
                          : s
                      )
                    );
                    setTasks((prev) =>
                      prev.map((t) => (t.id === pt.task_id ? { ...t, status: "done", kanban_column: "done" } : t))
                    );
                    appendLocalAudit(
                      "run.step_completed",
                      "agent:agent-mock-1",
                      { task_status: "done", provider, actual_model: model, effective_model: model, handoff_summary: handoffSummary },
                      { run_id: runId, task_id: pt.task_id, agent_id: "agent-mock-1" }
                    );
                    if (effectiveRunMode === "turbo" && pt.is_leaf) {
                      const autoAppId = makeId("app");
                      const autoNow = new Date().toISOString();
                      const autoSummary: ApprovalAiSummary = {
                        conclusion: handoffSummary,
                        highlights: [`${pt.write_scope[0] ?? "workspace"} | 42 +++`],
                        verification: tr("Turbo 演示自动验证通过", "Demo Turbo verification passed"),
                        risks: [],
                        recommendation: "approve",
                        recommendation_reason: tr("模型自动审查通过并合并分支。", "Auto-approved and merged by Turbo reviewer."),
                        provider: "demo",
                        model: "auto",
                        generated_at: autoNow,
                      };
                      setApprovals((prev) => [
                        {
                          id: autoAppId,
                          workspace_id: activeWorkspaceId,
                          run_id: runId,
                          task_id: pt.task_id,
                          agent_id: "agent-mock-1",
                          kind: "task_completion",
                          title: `Handoff Review: ${taskNode?.title ?? pt.task_id}`,
                          description: handoffSummary,
                          payload: { handoff_summary: handoffSummary, diff_summary: `${pt.write_scope[0] ?? "workspace"} | 42 +++`, ai_summary: autoSummary },
                          status: "approved",
                          decided_by: "turbo_reviewer:demo/auto",
                          decision_note: `[Turbo AI Review] ${autoSummary.conclusion}`,
                          created_at: autoNow,
                          decided_at: autoNow,
                        },
                        ...prev,
                      ]);
                      appendLocalAudit(
                        "turbo.review_decided",
                        "turbo_reviewer:demo/auto",
                        { approval_id: autoAppId, decision: "approve", reviewer: "turbo_reviewer:demo/auto", model: "auto", conclusion: autoSummary.conclusion, reason: autoSummary.recommendation_reason },
                        { run_id: runId, task_id: pt.task_id, agent_id: "agent-mock-1" }
                      );
                    }
                    if (taskNode?.parent_task_id) {
                      mergeableItems.push(pt);
                      const pid = taskNode.parent_task_id;
                      appendLocalAudit(
                        "worktree.merge_started",
                        "system",
                        {
                          branch: `lokiro/${runId.slice(0, 8)}/${pt.task_id.slice(0, 8)}`,
                          target_branch: "main",
                          parent_task_id: pid,
                          merged_child_count: mergedCountByParent.get(pid) ?? 0,
                          total_child_count: (demoChildIdsByParent.get(pid) ?? []).length,
                          agent_id: "agent-mock-1",
                        },
                        { run_id: runId, task_id: pt.task_id, agent_id: "agent-mock-1" }
                      );
                    }
                    const synthIn = 1800 + ((batchIndex + itemIdx) % 4) * 420;
                    const synthCacheRead = 11200 + batchIndex * 3600 + itemIdx * 1100;
                    const synthCacheWrite = batchIndex === 0 ? 1200 : 400;
                    const synthOut = 1350 + itemIdx * 260;
                    const synthCost = estimateUsageCost(model, synthIn, synthCacheRead, synthCacheWrite, synthOut);
                    setDemoUsageRecords((prev) => [
                      makeUsageRecord(activeWorkspaceId, [
                        makeId("use"),
                        runId,
                        pt.task_id,
                        "agent-mock-1",
                        provider,
                        "in_process",
                        model,
                        isParentRollup ? "optimizing" : "executing",
                        synthIn,
                        synthCacheRead,
                        synthCacheWrite,
                        synthOut,
                        Math.round(synthOut * 0.25),
                        8400,
                        480 + itemIdx * 65,
                        3,
                        synthCost.costUsd,
                        synthCost.savingsUsd,
                        0,
                        true,
                      ]),
                      ...prev,
                    ]);
                  });

                  // Unlock dependent tasks whose prerequisites are now satisfied
                  const newlyUnlockedIds = plannedTasks
                    .filter(
                      (pt) =>
                        simPending.has(pt.task_id) &&
                        !unlockedNotified.has(pt.task_id) &&
                        isDepsSatisfied(pt, simDone)
                    )
                    .map((pt) => pt.task_id);
                  if (newlyUnlockedIds.length > 0) {
                    const unlockedSet = new Set(newlyUnlockedIds);
                    for (const uid of newlyUnlockedIds) unlockedNotified.add(uid);
                    setTasks((prev) =>
                      prev.map((t) =>
                        unlockedSet.has(t.id) && t.status === "blocked"
                          ? { ...t, status: "ready", kanban_column: "ready", assigned_agent_id: null }
                          : t
                      )
                    );
                    setRunSteps((prev) =>
                      prev.map((s) =>
                        s.run_id === runId && unlockedSet.has(s.task_id) && s.status === "blocked"
                          ? { ...s, status: "ready" }
                          : s
                      )
                    );
                    for (const uid of newlyUnlockedIds) {
                      appendLocalAudit(
                        "task.updated",
                        "system",
                        { status: "ready", previous_status: "blocked", reason: "prerequisites_unlocked" },
                        { run_id: runId, task_id: uid }
                      );
                    }
                  }

                  if (simPending.size === 0) {
                    finishRun();
                    return;
                  }

                  if (mergeableItems.length > 0) {
                    mockTimersRef.current.push(
                      window.setTimeout(() => {
                        for (const pt of mergeableItems) {
                          const pid = effectiveTasks.find((t) => t.id === pt.task_id)?.parent_task_id;
                          if (!pid) continue;
                          const nextMerged = (mergedCountByParent.get(pid) ?? 0) + 1;
                          mergedCountByParent.set(pid, nextMerged);
                          appendLocalAudit(
                            "worktree.merged",
                            "system",
                            {
                              branch: `lokiro/${runId.slice(0, 8)}/${pt.task_id.slice(0, 8)}`,
                              target_branch: "main",
                              merge_sha: makeId("sha"),
                              parent_task_id: pid,
                              merged_child_count: nextMerged,
                              total_child_count: (demoChildIdsByParent.get(pid) ?? []).length,
                              changed_files: pt.write_scope,
                            },
                            { run_id: runId, task_id: pt.task_id, agent_id: "agent-mock-1" }
                          );
                        }
                        scheduleReadyBatch(batchIndex + 1);
                      }, 450)
                    );
                  } else {
                    mockTimersRef.current.push(
                      window.setTimeout(() => scheduleReadyBatch(batchIndex + 1), 500)
                    );
                  }
                }, 1400)
              );
            }, 650)
          );
        };

        scheduleReadyBatch(0);
      }

      return newRun;
    },
    [activeWorkspaceId, appendLocalAudit, approvals, backendMode, docs, edges, loadWorkspaceData, notify, runs, tasks, workspaces]
  );

  const updateRunMode = useCallback(
    async (runId: string, runMode: RunMode): Promise<WorkflowRun> => {
      const normalized = normalizeRunMode(runMode);
      if (backendMode === "live") {
        const reqWsId = activeWorkspaceId;
        const reqSwitchGen = wsSyncRef.current.switchGen;
        const isCurrentWs = () => wsSyncRef.current.isWorkspaceCurrent(reqWsId, reqSwitchGen);
        const updated = await lokiroApi.updateRunMode(runId, { run_mode: normalized, actor: "human_director" });
        if (!isCurrentWs()) return updated;
        setRuns((prev) => prev.map((r) => (r.id === runId ? updated : r)));
        notify(
          "success",
          normalized === "turbo"
            ? tr("已切换为 Turbo 模式，模型将自动评审并整体合并。", "Switched to Turbo mode — AI will auto-review and merge.")
            : tr("已切回默认模式（用户自行评审）。", "Switched to Default mode (manual review).")
        );
        if (normalized === "turbo" && reqWsId) {
          void loadWorkspaceData(reqWsId);
        }
        return updated;
      }

      const targetRun = runs.find((r) => r.id === runId);
      if (!targetRun) {
        throw new ApiError(tr("未找到目标工作流运行。", "Workflow run not found."), 404, "NOT_FOUND");
      }
      if (targetRun.status === "completed" || targetRun.status === "failed" || targetRun.status === "cancelled") {
        throw new ApiError(tr("已结束的运行无法修改运行模式。", "Cannot change run mode on a finished run."), 409, "CONFLICT");
      }

      const prevMode = normalizeRunMode(targetRun.run_mode);
      const updatedRun: WorkflowRun = { ...targetRun, run_mode: normalized };
      setRuns((prev) => prev.map((r) => (r.id === runId ? updatedRun : r)));
      appendLocalAudit(
        "run.mode_changed",
        "human_director",
        { run_mode: normalized, previous_run_mode: prevMode },
        { run_id: runId }
      );

      if (normalized === "turbo") {
        const nowIso = new Date().toISOString();
        const demoReviewer = "turbo_reviewer:demo/auto";
        const pendingForRun = approvals.filter(
          (a) =>
            a.status === "pending" &&
            (!a.run_id || a.run_id === runId) &&
            (a.kind === "task_completion" || a.kind === "context_patch" || a.kind === "command_execution")
        );
        if (pendingForRun.length > 0) {
          const pendingIds = new Set(pendingForRun.map((a) => a.id));
          const approvedTaskIds = new Set(
            pendingForRun
              .filter((a) => a.kind === "task_completion" && a.task_id)
              .map((a) => a.task_id as string)
          );
          setApprovals((prev) =>
            prev.map((a) => {
              if (!pendingIds.has(a.id)) return a;
              const aiSummary: ApprovalAiSummary = {
                conclusion: tr("Turbo 模式自动审查通过，已触发合并与父任务推进。", "Turbo auto-review approved; merging and advancing parent task."),
                highlights: [a.title],
                verification: tr("演示自动校验通过", "Demo auto-verification passed"),
                risks: [],
                recommendation: "approve",
                recommendation_reason: tr("无明显阻塞风险，自动同意并合并。", "No blockers detected; auto-approved and merged."),
                provider: "demo",
                model: "auto",
                generated_at: nowIso,
              };
              return {
                ...a,
                status: "approved" as const,
                decided_by: demoReviewer,
                decision_note: `[Turbo AI Review] ${aiSummary.conclusion}`,
                decided_at: nowIso,
                payload: { ...(a.payload ?? {}), ai_summary: aiSummary },
              };
            })
          );

          if (approvedTaskIds.size > 0) {
            const nextTasksSnapshot = tasks.map((t) =>
              approvedTaskIds.has(t.id) ? { ...t, status: "done" as const, kanban_column: "done" } : t
            );
            const doneSet = new Set(nextTasksSnapshot.filter((t) => t.status === "done" || t.status === "cancelled").map((t) => t.id));
            const unlockedParentIds = new Set<string>();
            for (const t of nextTasksSnapshot) {
              if (t.status === "blocked" || t.status === "backlog") {
                const children = nextTasksSnapshot.filter((c) => c.parent_task_id === t.id && c.status !== "cancelled");
                if (children.length > 0 && children.some((c) => approvedTaskIds.has(c.id)) && children.every((c) => doneSet.has(c.id))) {
                  unlockedParentIds.add(t.id);
                }
              }
            }
            setTasks(
              nextTasksSnapshot.map((t) =>
                unlockedParentIds.has(t.id)
                  ? { ...t, status: "ready" as const, kanban_column: "ready", assigned_agent_id: null }
                  : t
              )
            );
            setRunSteps((prev) =>
              prev.map((s) =>
                s.run_id === runId && approvedTaskIds.has(s.task_id)
                  ? { ...s, status: "done" as const, finished_at: nowIso }
                  : s.run_id === runId && unlockedParentIds.has(s.task_id)
                  ? { ...s, status: "ready" as const }
                  : s
              )
            );
            setRuns((prev) =>
              prev.map((r) => (r.id === runId && r.status === "waiting_approval" ? { ...r, status: "running" } : r))
            );
          }

          for (const app of pendingForRun) {
            appendLocalAudit("turbo.review_started", "system:turbo_reviewer", { approval_id: app.id, kind: app.kind, task_id: app.task_id }, { run_id: runId, task_id: app.task_id, agent_id: app.agent_id });
            appendLocalAudit(
              "turbo.review_decided",
              demoReviewer,
              {
                approval_id: app.id,
                decision: "approve",
                reviewer: demoReviewer,
                model: "auto",
                conclusion: tr("Turbo 模式自动审查通过，已触发合并与父任务推进。", "Turbo auto-review approved; merging and advancing parent task."),
                reason: "auto-approved on switch to turbo",
              },
              { run_id: runId, task_id: app.task_id, agent_id: app.agent_id }
            );
            appendLocalAudit(
              "approval.resolved",
              demoReviewer,
              { approval_id: app.id, kind: app.kind, status: "approved", task_status: app.kind === "task_completion" ? "done" : undefined },
              { run_id: runId, task_id: app.task_id, agent_id: app.agent_id }
            );
          }
        }
      }

      notify(
        "success",
        normalized === "turbo"
          ? tr("演示运行已切换为 Turbo 自动评审合并模式。", "Demo run switched to Turbo auto-review & merge mode.")
          : tr("演示运行已切回默认人工评审模式。", "Demo run switched to Default human-review mode.")
      );
      return updatedRun;
    },
    [activeWorkspaceId, appendLocalAudit, approvals, backendMode, loadWorkspaceData, notify, runs, tasks]
  );

  const setWorkspaceRunMode = useCallback(
    async (runMode: RunMode, options: { syncActiveRun?: boolean } = {}) => {
      const normalized = normalizeRunMode(runMode);
      if (!activeWorkspaceId) return;
      await updateWorkspace(activeWorkspaceId, { default_run_mode: normalized });
      if (options.syncActiveRun !== false) {
        const isControllable = (status: string) =>
          status === "running" || status === "waiting_approval" || status === "paused";
        const currentRun = activeRunId ? runs.find((r) => r.id === activeRunId) ?? null : null;
        const targetRun =
          currentRun && isControllable(currentRun.status)
            ? currentRun
            : runs.find((r) => isControllable(r.status)) ?? null;
        if (targetRun && normalizeRunMode(targetRun.run_mode) !== normalized) {
          await updateRunMode(targetRun.id, normalized);
        }
      }
    },
    [activeRunId, activeWorkspaceId, runs, updateRunMode, updateWorkspace]
  );

  const updateRunExecutionMode = useCallback(
    async (runId: string, executionMode: ExecutionMode): Promise<WorkflowRun> => {
      const normalized = normalizeExecutionMode(executionMode);
      if (backendMode === "live") {
        const reqWsId = activeWorkspaceId;
        const reqSwitchGen = wsSyncRef.current.switchGen;
        const isCurrentWs = () => wsSyncRef.current.isWorkspaceCurrent(reqWsId, reqSwitchGen);
        const updated = await lokiroApi.updateRunExecutionMode(runId, {
          execution_mode: normalized,
          actor: "human_director",
        });
        if (!isCurrentWs()) return updated;
        setRuns((prev) => prev.map((r) => (r.id === runId ? updated : r)));
        notify(
          "success",
          normalized === "sequential_single_window"
            ? tr("已切换为顺序单窗执行模式（串行同窗沟通）。", "Switched to Sequential Single-Window mode.")
            : tr("已切换为并行执行模式。", "Switched to Parallel execution mode.")
        );
        return updated;
      }

      const targetRun = runs.find((r) => r.id === runId);
      if (!targetRun) {
        throw new ApiError(tr("未找到目标工作流运行。", "Workflow run not found."), 404, "NOT_FOUND");
      }
      if (targetRun.status === "completed" || targetRun.status === "failed" || targetRun.status === "cancelled") {
        throw new ApiError(tr("已结束的运行无法修改执行策略。", "Cannot change execution mode on a finished run."), 409, "CONFLICT");
      }

      const res = applyOfflineUpdateRunExecutionMode(runId, normalized, runs);
      setRuns(res.runs);
      appendLocalAudit(
        "run.execution_mode_changed",
        "human_director",
        {
          execution_mode: res.nextMode,
          previous_execution_mode: res.previousMode,
          ...(res.updatedRun.single_window_conversation_id
            ? { single_window_conversation_id: res.updatedRun.single_window_conversation_id }
            : {}),
        },
        { run_id: runId }
      );
      notify(
        "success",
        normalized === "sequential_single_window"
          ? tr("演示运行已切换为顺序单窗执行模式。", "Demo run switched to Sequential Single-Window mode.")
          : tr("演示运行已切换为并行执行模式。", "Demo run switched to Parallel execution mode.")
      );
      return res.updatedRun;
    },
    [activeWorkspaceId, appendLocalAudit, backendMode, notify, runs]
  );

  const setWorkspaceExecutionMode = useCallback(
    async (executionMode: ExecutionMode, options: { syncActiveRun?: boolean } = {}) => {
      const normalized = normalizeExecutionMode(executionMode);
      if (!activeWorkspaceId) return;
      await updateWorkspace(activeWorkspaceId, { default_execution_mode: normalized });
      if (options.syncActiveRun !== false) {
        const isControllable = (status: string) =>
          status === "running" || status === "waiting_approval" || status === "paused";
        const currentRun = activeRunId ? runs.find((r) => r.id === activeRunId) ?? null : null;
        const targetRun =
          currentRun && isControllable(currentRun.status)
            ? currentRun
            : runs.find((r) => isControllable(r.status)) ?? null;
        if (targetRun && normalizeExecutionMode(targetRun.execution_mode) !== normalized) {
          await updateRunExecutionMode(targetRun.id, normalized);
        }
      }
    },
    [activeRunId, activeWorkspaceId, runs, updateRunExecutionMode, updateWorkspace]
  );

  const controlRun = useCallback(
    async (runId: string, action: "pause" | "resume" | "cancel") => {
      if (backendMode === "live") {
        const reqWsId = activeWorkspaceId;
        const reqSwitchGen = wsSyncRef.current.switchGen;
        const isCurrentWs = () => wsSyncRef.current.isWorkspaceCurrent(reqWsId, reqSwitchGen);
        const updated = action === "pause" ? await lokiroApi.pauseRun(runId) : action === "resume" ? await lokiroApi.resumeRun(runId) : await lokiroApi.cancelRun(runId);
        if (!isCurrentWs()) return;
        setRuns((prev) => prev.map((r) => (r.id === runId ? updated : r)));
        if (action === "resume" && reqWsId) {
          const [nextRuns, nextTasks, nextApprovals, nextLeases, detail] = await Promise.all([
            lokiroApi.listRuns(reqWsId).catch(() => null),
            lokiroApi.listTasks(reqWsId).catch(() => null),
            lokiroApi.listApprovals(reqWsId).catch(() => null),
            lokiroApi.listLeases(reqWsId).catch(() => null),
            lokiroApi.getRunDetail(runId).catch(() => null),
          ]);
          if (!isCurrentWs()) return;
          if (nextRuns) setRuns(nextRuns);
          if (nextTasks) setTasks(nextTasks);
          if (nextApprovals) setApprovals(nextApprovals);
          if (nextLeases) setLeases(nextLeases);
          if (detail && (!activeRunIdRef.current || activeRunIdRef.current === detail.run.id)) { setRunSteps(detail.steps); }
        }
        return;
      }
      const statusMap = { pause: "paused", resume: "running", cancel: "cancelled" } as const;
      if (action === "pause" || action === "cancel") { for (const t of mockTimersRef.current) { window.clearTimeout(t); } mockTimersRef.current = []; }
      if (action === "resume") {
        const next = applyOfflineResumeRunState(runId, runs, runSteps, tasks);
        setRuns(next.runs);
        setRunSteps(next.runSteps);
        setTasks(next.tasks);
        appendLocalAudit("run.resumed", "human_director", {}, { run_id: runId });
        return;
      }
      setRuns((prev) => prev.map((r) => (r.id === runId ? { ...r, status: statusMap[action] } : r)));
      if (action === "cancel") {
        const nowIso = new Date().toISOString();
        const affectedTaskIds = new Set<string>(
          runSteps
            .filter((s) => s.run_id === runId && s.status !== "done" && s.status !== "failed" && s.status !== "cancelled")
            .map((s) => s.task_id)
        );
        setRunSteps((prev) =>
          prev.map((s) => s.run_id === runId && s.status !== "done" && s.status !== "failed" && s.status !== "cancelled" ? { ...s, status: "cancelled", finished_at: nowIso } : s)
        );
        setLeases((prev) => prev.filter((l) => l.run_id !== runId && !affectedTaskIds.has(l.task_id)));
        setApprovals((prev) => prev.map((a) => a.run_id === runId && a.status === "pending" ? { ...a, status: "expired", decided_by: "human_director", decided_at: nowIso } : a));
        if (affectedTaskIds.size > 0) {
          setAgents((prev) => prev.map((a) => a.current_task_id && affectedTaskIds.has(a.current_task_id) ? { ...a, status: "idle", current_task_id: null } : a));
          setTasks((prev) =>
            prev.map((t) =>
              affectedTaskIds.has(t.id) &&
              (t.status === "claimed" || t.status === "running" || t.status === "in_review" || t.status === "blocked") ? { ...t, status: "ready", kanban_column: "ready", assigned_agent_id: null } : t
            )
          );
        }
      }
      appendLocalAudit(`run.${action === "cancel" ? "cancelled" : `${action}d`}`, "human_director", {}, { run_id: runId });
    },
    [activeWorkspaceId, appendLocalAudit, backendMode, runSteps, runs, tasks]
  );

  const recoverRun = useCallback(
    async (runId: string, options?: RecoverRunOptions) => {
      if (backendMode !== "live") { notify("info", tr("演示模式无需故障恢复。", "Demo mode does not require recovery.")); return null; }
      const reqWsId = activeWorkspaceId;
      const reqSwitchGen = wsSyncRef.current.switchGen;
      const isCurrentWs = () => wsSyncRef.current.isWorkspaceCurrent(reqWsId, reqSwitchGen);
      const report = await lokiroApi.recoverRun(runId, options);
      if (reqWsId && isCurrentWs()) {
        const [nextRuns, nextTasks, nextEdges, nextApprovals, nextLeases, nextAgents, detail, nextAudit] = await Promise.all([
          lokiroApi.listRuns(reqWsId).catch(() => null), lokiroApi.listTasks(reqWsId).catch(() => null), lokiroApi.listEdges(reqWsId).catch(() => null), lokiroApi.listApprovals(reqWsId).catch(() => null), lokiroApi.listLeases(reqWsId).catch(() => null), lokiroApi.listAgents(reqWsId).catch(() => null),
          lokiroApi.getRunDetail(runId).catch(() => null), lokiroApi
            .listAuditEvents(reqWsId, { latest: true, limit: 500 })
            .catch(() => null),
        ]);
        if (!isCurrentWs()) return report;
        if (nextRuns) setRuns(nextRuns);
        if (nextTasks) setTasks(nextTasks);
        if (nextEdges) setEdges(nextEdges);
        if (nextApprovals) setApprovals(nextApprovals);
        if (nextLeases) setLeases(nextLeases);
        if (nextAgents) setAgents(nextAgents);
        if (detail && (!activeRunIdRef.current || activeRunIdRef.current === detail.run.id)) { setRunSteps(detail.steps); }
        if (nextAudit) {
          const latestSeq = nextAudit.length > 0 ? nextAudit[nextAudit.length - 1].seq : wsSyncRef.current.lastSeq;
          if (latestSeq > wsSyncRef.current.lastSeq) { wsSyncRef.current.lastSeq = latestSeq; wsRef.current?.updateLastSeq(latestSeq); }
          setAuditEvents((prev) => mergeWorkspaceAuditEvents(prev, nextAudit, reqWsId, MAX_CACHED_AUDIT_EVENTS));
        }
      }
      const abortedCount = report.aborted_stalled_steps ?? 0;
      const totalActions = sumRecoveryReportActions(report);
      notify(
        "success",
        options?.force && abortedCount > 0
          ? tr(`已强制中断 ${abortedCount} 个卡死步骤并重新续跑（共处理 ${totalActions} 项）。`, `Force-aborted ${abortedCount} stalled step(s) and resumed (${totalActions} item(s) handled).`)
          : totalActions > 0
          ? tr(`已恢复运行状态（处理 ${totalActions} 项中断任务）。`, `Recovered run (${totalActions} item(s) handled).`)
          : options?.force
          ? tr("已触发强制恢复检查，未发现卡死或中断项。", "Force recovery finished; no stalled or interrupted items found.")
          : tr("已触发故障检查，未发现中断项。", "Recovery check finished; no interrupted items found.")
      );
      return report;
    },
    [activeWorkspaceId, backendMode, notify]
  );

  const selectRun = useCallback(
    async (runId: string) => {
      activeRunIdRef.current = runId;
      setActiveRunId(runId);
      if (backendMode === "live") {
        const reqWsId = activeWorkspaceId;
        const reqSwitchGen = wsSyncRef.current.switchGen;
        const isCurrentWs = () => wsSyncRef.current.isWorkspaceCurrent(reqWsId, reqSwitchGen);
        const [detail, runAudit] = await Promise.all([
          lokiroApi.getRunDetail(runId), reqWsId ? lokiroApi
                .listAuditEvents(reqWsId, { run_id: runId, latest: true, limit: 300 })
                .catch(() => []) : Promise.resolve([]),
        ]);
        if (!isCurrentWs()) return;
        if (activeRunIdRef.current === runId) { setRunSteps(detail.steps); }
        if (runAudit.length > 0 && reqWsId) { setAuditEvents((prev) => mergeWorkspaceAuditEvents(prev, runAudit, reqWsId, MAX_CACHED_AUDIT_EVENTS)); }
      } else { setRunSteps(getDemoSeed().runSteps[runId] ?? []); }
    },
    [activeWorkspaceId, backendMode, getDemoSeed]
  );

  // Master Context Actions
  const createContextDoc = useCallback(
    async (req: CreateContextDocRequest) => {
      if (backendMode === "live") {
        const created = await lokiroApi.createContextDoc(activeWorkspaceId, req);
        setDocs((prev) => [...prev, created]);
        notify("success", tr(`已创建上下文文档 "${created.slug}"。`, `Context doc "${created.slug}" created.`));
        return created;
      }
      const nowIso = new Date().toISOString();
      const doc: MasterContextDoc = { id: makeId("doc"), workspace_id: activeWorkspaceId, slug: req.slug, title: req.title, content: req.content, version: 1, pinned: req.pinned ?? false, tags: req.tags ?? [], updated_by: req.updated_by ?? "human_director", created_at: nowIso, updated_at: nowIso };
      setDocs((prev) => [...prev, doc]);
      setRevisionsByDoc((prev) => ({
        ...prev, [doc.id]: [{ id: makeId("rev"), doc_id: doc.id, workspace_id: activeWorkspaceId, version: 1, content: doc.content, summary: "Initial document creation", author: "human_director", created_at: nowIso }],
      }));
      notify("success", tr(`已创建上下文文档 "${doc.slug}"。`, `Context doc "${doc.slug}" created.`));
      return doc;
    },
    [activeWorkspaceId, backendMode, notify]
  );

  const updateContextDoc = useCallback(
    async (docId: string, req: UpdateContextDocRequest) => {
      if (backendMode === "live") {
        try {
          const updated = await lokiroApi.updateContextDoc(docId, req);
          setDocs((prev) => prev.map((d) => (d.id === docId ? updated : d)));
          const revs = await lokiroApi.getContextRevisions(docId).catch(() => []);
          if (revs.length > 0) { setRevisionsByDoc((prev) => ({ ...prev, [docId]: revs })); }
          notify("success", tr(`已保存 "${updated.slug}" (v${updated.version})。`, `Saved "${updated.slug}" (v${updated.version}).`));
          return updated;
        } catch (err) {
          if (err instanceof ApiError && err.status === 409) { notify("error", tr("乐观版本冲突：自加载后文档已被修改。", "Optimistic version conflict: document changed since you loaded it.")); } else { notify("error", err instanceof Error ? err.message : tr("保存文档失败", "Failed to save doc")); }
          throw err;
        }
      }

      const target = docs.find((d) => d.id === docId);
      if (!target) throw new Error(tr("未找到文档", "Document not found"));
      if (target.version !== req.expected_version) {
        notify("error", tr(`版本冲突：预期 v${req.expected_version}，当前为 v${target.version}`, `Version conflict: expected v${req.expected_version}, current is v${target.version}`));
        throw new ApiError("Optimistic version conflict", 409);
      }

      const nowIso = new Date().toISOString();
      const updated: MasterContextDoc = { ...target, title: req.title ?? target.title, content: req.content ?? target.content, pinned: req.pinned ?? target.pinned, tags: req.tags ?? target.tags, version: target.version + 1, updated_by: req.updated_by ?? "human_director", updated_at: nowIso };
      setDocs((prev) => prev.map((d) => (d.id === docId ? updated : d)));
      setRevisionsByDoc((prev) => ({
        ...prev,
        [docId]: [
          ...(prev[docId] ?? []), { id: makeId("rev"), doc_id: docId, workspace_id: activeWorkspaceId, version: updated.version, content: updated.content, summary: req.summary ?? "Direct human edit", author: "human_director", created_at: nowIso },
        ],
      }));
      appendLocalAudit("context.doc_updated", "human_director", { doc_id: docId, version: updated.version });
      notify("success", tr(`已保存 "${updated.slug}" (v${updated.version})。`, `Saved "${updated.slug}" (v${updated.version}).`));
      return updated;
    },
    [activeWorkspaceId, appendLocalAudit, backendMode, docs, notify]
  );

  const loadDocRevisions = useCallback(
    async (docId: string): Promise<MasterContextRevision[]> => {
      if (backendMode === "live") { const revs = await lokiroApi.getContextRevisions(docId); setRevisionsByDoc((prev) => ({ ...prev, [docId]: revs })); return revs; }
      return revisionsByDoc[docId] ?? [];
    },
    [backendMode, revisionsByDoc]
  );

  const loadWorkspaceArchMap = useCallback(
    async (workspaceId?: string): Promise<WorkspaceArchMapPreview> => {
      const targetWsId = workspaceId || activeWorkspaceId;
      if (backendMode === "live") {
        return lokiroApi.getWorkspaceArchMap(targetWsId);
      }
      const enc = new TextEncoder();
      const est = (s: string) => Math.ceil(enc.encode(s).length / 4);
      const pinnedDocs = docs.filter((d) => d.pinned);
      const hasPinnedArch = pinnedDocs.some((d) => {
        const slug = d.slug.toLowerCase();
        const title = d.title.toLowerCase();
        return slug.includes("arch") || slug.includes("map") || slug.includes("index") || slug.includes("overview")
          || title.includes("architecture") || title.includes("hot-file") || title.includes("codebase map");
      });
      const pinnedTok = pinnedDocs.reduce((sum, d) => sum + est(d.title) + est(d.content), 0);
      const totalTok = docs.reduce((sum, d) => sum + est(d.title) + est(d.content), 0);
      const demoArchMap = `### Workspace Architecture & Hot-File Map (Demo Preview)\n\nModules:\n- Workspace \`${targetWsId}\` (${docs.length} context docs)`;
      return {
        workspace_id: targetWsId,
        arch_map: demoArchMap,
        arch_map_tokens: est(demoArchMap),
        has_pinned_architecture_doc: hasPinnedArch,
        pinned_docs_tokens: pinnedTok,
        total_docs_tokens: totalTok,
        default_token_budget: 8192,
      };
    },
    [activeWorkspaceId, backendMode, docs]
  );

  const loadTaskContextPacket = useCallback(
    async (taskId: string, opts?: { run_id?: string; token_budget?: number }): Promise<TaskContextPacketPreview> => {
      if (backendMode === "live") {
        return lokiroApi.getTaskContextPacket(taskId, opts);
      }
      const enc = new TextEncoder();
      const est = (s: string) => Math.ceil(enc.encode(s).length / 4);
      const targetTask = tasks.find((t) => t.id === taskId);
      if (!targetTask) throw new Error(tr("未找到任务", "Task not found"));
      const pinnedDocs = docs.filter((d) => d.pinned);
      const scopedDocs = docs.filter((d) => !d.pinned && (targetTask.context_doc_ids.includes(d.id) || d.tags.some((tag) => targetTask.write_scope.some((s) => s.toLowerCase().includes(tag.toLowerCase())))));
      const taskCoreTok = est(targetTask.title) + est(targetTask.description);
      const pinnedTok = pinnedDocs.reduce((s, d) => s + est(d.title) + est(d.content), 0);
      const scopedTok = scopedDocs.reduce((s, d) => s + est(d.title) + est(d.content), 0);
      const activeLeases = leases.filter((l) => l.task_id === taskId);
      const leaseTok = activeLeases.reduce((s, l) => s + est(l.glob_pattern) + est(l.task_id) + est(l.agent_id), 0);
      const stablePrefix = `Lokiro Workspace \`${activeWorkspaceId}\`\n\n## Master Context\n${pinnedDocs.map((d) => `### ${d.title} (${d.slug})\n${d.content}`).join("\n\n") || "(No pinned context docs)"}`;
      const volatileDelta = `## Task\nID: \`${targetTask.id}\`\nTitle: ${targetTask.title}\nDescription: ${targetTask.description}`;
      const sectionTokens = {
        task_core: taskCoreTok,
        pinned_docs: pinnedTok,
        ancestor_chain: 0,
        upstream_handoffs: 0,
        scoped_docs: scopedTok,
        sibling_tasks: 0,
        leases_and_channels: leaseTok,
      };
      const totalEstimated = taskCoreTok + pinnedTok + scopedTok + leaseTok;
      const budget = opts?.token_budget ?? 8192;
      return {
        packet: {
          workspace_id: activeWorkspaceId,
          run_id: opts?.run_id ?? activeRunId ?? null,
          task_id: targetTask.id,
          task_title: targetTask.title,
          task_description: targetTask.description,
          isolation_mode: targetTask.isolation_mode,
          write_scope: targetTask.write_scope,
          read_scope: targetTask.read_scope,
          pinned_docs: pinnedDocs,
          scoped_docs: scopedDocs,
          upstream_handoffs: [],
          active_leases: activeLeases,
          visible_channels: [],
          ancestor_chain: [],
          sibling_tasks: [],
          token_budget: opts?.token_budget ?? null,
          stable_prefix_sha256: "sha256:demo000000000000",
          prompt_cache_key: `lokiro:${activeWorkspaceId.slice(0, 8)}:demo000000000000`,
          section_tokens: sectionTokens,
          truncated_sections: totalEstimated > budget ? ["scoped_docs"] : [],
          omitted_doc_ids: [],
          total_estimated_tokens: Math.min(totalEstimated, budget),
          packet_sha256: "sha256:demo000000000000",
        },
        stable_prefix: stablePrefix,
        volatile_delta: volatileDelta,
        stable_prefix_tokens: est(stablePrefix),
        volatile_delta_tokens: est(volatileDelta),
        default_token_budget: 8192,
      };
    },
    [activeRunId, activeWorkspaceId, backendMode, docs, leases, tasks]
  );

  const resolveProposal = useCallback(
    async (proposalId: string, req: ResolvePatchProposalRequest) => {
      if (backendMode === "live") {
        const resolved = await lokiroApi.resolveContextProposal(proposalId, req);
        setProposals((prev) => prev.map((p) => (p.id === proposalId ? resolved : p)));
        const ctx = await lokiroApi.getContext(activeWorkspaceId);
        setDocs(ctx.docs);
        setProposals(ctx.proposals);
        notify("success", req.decision === "approved" ? tr("提案已批准并应用。", "Proposal approved.") : tr("提案已拒绝。", "Proposal rejected."));
        return resolved;
      }

      const prop = proposals.find((p) => p.id === proposalId);
      if (!prop) throw new Error(tr("未找到提案", "Proposal not found"));
      const nowIso = new Date().toISOString();

      if (req.decision === "approved") {
        const doc = docs.find((d) => d.id === prop.doc_id);
        if (doc && doc.version !== prop.base_version) {
          const superseded: ContextPatchProposal = { ...prop, status: "superseded", reviewed_by: "human_director", review_comment: "Superseded by newer doc version", reviewed_at: nowIso };
          setProposals((prev) => prev.map((p) => (p.id === proposalId ? superseded : p)));
          notify("error", tr("基线版本已被更新，提案已标记为已过时。", "Base version superseded; proposal marked Superseded."));
          return superseded;
        }
        if (doc) {
          await updateContextDoc(doc.id, {
            content: prop.proposed_content, expected_version: doc.version,
            summary: `Applied proposal: ${prop.diff_summary}`,
            updated_by: prop.proposer_agent_id ?? "agent",
          });
        }
      }

      const resolved: ContextPatchProposal = { ...prop, status: req.decision === "approved" ? "applied" : "rejected", reviewed_by: req.reviewed_by ?? "human_director", review_comment: req.review_comment ?? null, reviewed_at: nowIso };
      setProposals((prev) => prev.map((p) => (p.id === proposalId ? resolved : p)));
      setApprovals((prev) =>
        prev.map((a) =>
          a.kind === "context_patch" && a.payload?.proposal_id === proposalId ? {...a, status: req.decision === "approved" ? "approved" : "rejected", decided_by: "human_director", decision_note: req.review_comment ?? null, decided_at: nowIso } : a
        )
      );
      appendLocalAudit("context.patch_resolved", "human_director", { proposal_id: proposalId, decision: req.decision });
      notify("success", req.decision === "approved" ? tr("补丁提案已批准并应用。", "Patch proposal approved.") : tr("补丁提案已拒绝。", "Patch proposal rejected."));
      return resolved;
    },
    [activeWorkspaceId, appendLocalAudit, backendMode, docs, notify, proposals, updateContextDoc]
  );

  // Discussions
  const loadChannelMessages = useCallback(
    async (channelId: string) => {
      if (backendMode === "live") { const msgs = await lokiroApi.listChannelMessages(channelId); setMessagesByChannel((prev) => ({ ...prev, [channelId]: msgs })); return msgs; }
      return messagesByChannel[channelId] ?? [];
    },
    [backendMode, messagesByChannel]
  );

  const postHumanDirective = useCallback(
    async (channelId: string, content: string, replyToId?: string | null) => {
      const payload: PostChannelMessageRequest = { content, sender_id: "human_director", sender_name: "Human Director", sender_type: "human_director", reply_to_id: replyToId ?? null };
      if (backendMode === "live") {
        const msg = await lokiroApi.postChannelMessage(channelId, payload);
        setMessagesByChannel((prev) => ({ ...prev, [channelId]: [...(prev[channelId] ?? []), msg] }));
        return msg;
      }
      const msg: DiscussionMessage = { id: makeId("msg"), channel_id: channelId, workspace_id: activeWorkspaceId, sender_id: "human_director", sender_name: "Human Director", sender_type: "human_director", content, reply_to_id: replyToId ?? null, created_at: new Date().toISOString() };
      setMessagesByChannel((prev) => ({ ...prev, [channelId]: [...(prev[channelId] ?? []), msg] }));
      appendLocalAudit("discussion.message_posted", "human_director", { channel_id: channelId, sender_type: "human_director" });
      return msg;
    },
    [activeWorkspaceId, appendLocalAudit, backendMode]
  );

  // Approvals
  const summarizeApproval = useCallback(
    async (approvalId: string, req: SummarizeApprovalRequest = {}) => {
      const reqWsId = activeWorkspaceId;
      const reqSwitchGen = wsSyncRef.current.switchGen;
      const isCurrentWs = () => wsSyncRef.current.isWorkspaceCurrent(reqWsId, reqSwitchGen);
      setSummarizingApprovalIds((prev) => ({ ...prev, [approvalId]: true }));
      const lang = req.language ?? getCurrentLocale();
      try {
        if (backendMode === "live") {
          const res = await lokiroApi.summarizeApproval(approvalId, { ...req, language: lang });
          if (isCurrentWs()) { setApprovals((prev) => prev.map((a) => (a.id === approvalId ? res.approval : a))); }
          return res.summary;
        }

        const target = approvals.find((a) => a.id === approvalId);
        const baseText =
          (typeof target?.payload?.handoff_summary === "string" && target.payload.handoff_summary) ||
          target?.description ||
          target?.title ||
          "";
        const demoSummary: ApprovalAiSummary = {
          conclusion: baseText.slice(0, 180) || tr("已完成演示任务交付。", "Demo deliverable ready."),
          highlights: [
            target?.title ?? approvalId, ...(typeof target?.payload?.diff_summary === "string" && target.payload.diff_summary ? [tr("包含代码变更摘要", "Includes diff summary")] : []),
          ],
          verification: tr("演示模式本地摘要，未检测到失败项。", "Demo local summary; no failures detected."), risks: [], recommendation: "approve", recommendation_reason: tr("交付清晰，可批准通过。", "Deliverable looks clean and ready to approve."), provider: req.provider ?? "mock", model: req.model ?? "demo-summarizer", generated_at: new Date().toISOString(),
        };
        if (isCurrentWs()) { setApprovals((prev) => prev.map((a) => a.id === approvalId ? { ...a, payload: { ...(a.payload ?? {}), ai_summary: demoSummary } } : a)); }
        return demoSummary;
      } finally {
        if (isCurrentWs()) { setSummarizingApprovalIds((prev) => { const next = { ...prev }; delete next[approvalId]; return next; }); }
      }
    },
    [activeWorkspaceId, approvals, backendMode]
  );

  const summarizePendingApprovals = useCallback(
    async (req: SummarizePendingApprovalsRequest = {}) => {
      const reqWsId = activeWorkspaceId;
      const reqSwitchGen = wsSyncRef.current.switchGen;
      const isCurrentWs = () => wsSyncRef.current.isWorkspaceCurrent(reqWsId, reqSwitchGen);
      setSummarizingAllApprovals(true);
      const lang = req.language ?? getCurrentLocale();
      try {
        if (backendMode === "live") {
          const res = await lokiroApi.summarizePendingApprovals(reqWsId, { ...req, language: lang });
          if (!isCurrentWs()) return res;
          if (res.summarized.length > 0) { const byId = new Map(res.summarized.map((a) => [a.id, a])); setApprovals((prev) => prev.map((a) => byId.get(a.id) ?? a)); }
          notify(
            res.failed_count > 0 ? "info" : "success",
            tr(
              `AI 已总结 ${res.summarized.length} 项待审批（跳过 ${res.skipped_count} 项${res.failed_count > 0 ? `，失败 ${res.failed_count} 项` : ""}）。`,
              `AI summarized ${res.summarized.length} pending item(s) (skipped ${res.skipped_count}${res.failed_count > 0 ? `, failed ${res.failed_count}` : ""}).`
            )
          );
          return res;
        }

        const pendingIds = approvals.filter((a) => a.status === "pending").map((a) => a.id);
        const summarized: ApprovalRequest[] = [];
        for (const id of pendingIds) { if (!isCurrentWs()) break; await summarizeApproval(id, req); }
        if (isCurrentWs()) { notify("success", tr(`AI 已总结 ${pendingIds.length} 项演示审批。`, `AI summarized ${pendingIds.length} demo pending item(s).`)); }
        return { workspace_id: reqWsId, summarized, skipped_count: 0, failed_count: 0 };
      } finally {
        if (isCurrentWs()) { setSummarizingAllApprovals(false); }
      }
    },
    [activeWorkspaceId, approvals, backendMode, notify, summarizeApproval]
  );

  const resolveApproval = useCallback(
    async (approvalId: string, req: ResolveApprovalRequest) => {
      if (backendMode === "live") {
        const updated = await lokiroApi.resolveApproval(approvalId, req);
        setApprovals((prev) => prev.map((a) => (a.id === approvalId ? updated : a)));
        await loadWorkspaceData(activeWorkspaceId);
        notify(
          "success",
          req.decision === "approved" ? tr("审批已通过。", "Approval approved.") : req.decision === "continue" ? tr("已补充要求，任务正在继续推进。", "Supplement sent — task re-dispatched.") : tr("审批已拒绝。", "Approval rejected.")
        );
        return updated;
      }
      const nowIso = new Date().toISOString();
      const supplementText = req.supplement ?? req.decision_note ?? req.human_note ?? "";
      const isContinue = req.decision === "continue";
      const nextApprovalStatus: ApprovalRequest["status"] = req.decision === "continue" ? "rejected" : req.decision;
      const targetApp = approvals.find((a) => a.id === approvalId);
      if (!targetApp) { throw new ApiError(`Approval ${approvalId} not found`, 404); }
      const escalationInfo = extractDialogueEscalationInfo(targetApp);
      const resolved: ApprovalRequest = {
        ...targetApp, status: nextApprovalStatus, decided_by: req.decided_by ?? "human_director", decision_note: supplementText || null, decided_at: nowIso, payload: isContinue ? {...(targetApp.payload ?? {}), resolution_action: "continue_with_supplement", supplement: supplementText } : targetApp.payload,
      };
      setApprovals((prev) => prev.map((a) => (a.id === approvalId ? resolved : a)));
      let resolvedTaskStatus: TaskNode["status"] | undefined;
      if (resolved.task_id && (resolved.kind === "task_completion" || escalationInfo.isDialogueEscalation)) {
        const tid = resolved.task_id;
        const nextTaskStatus = escalationInfo.isDialogueEscalation
          ? req.decision === "rejected"
            ? "blocked"
            : "ready"
          : req.decision === "approved"
          ? "done"
          : isContinue
          ? "ready"
          : "blocked";
        resolvedTaskStatus = nextTaskStatus;
        setTasks((prev) =>
          prev.map((t) => {
            if (t.id !== tid) return t;
            const prevRounds = typeof t.metadata?.dialogue_clarification_rounds === "number" ? t.metadata.dialogue_clarification_rounds : 0;
            const nextMeta = escalationInfo.isDialogueEscalation && req.decision !== "rejected"
              ? {
                  ...(t.metadata ?? {}),
                  ...(escalationInfo.conversationId ? { single_window_conversation_id: escalationInfo.conversationId } : {}),
                  dialogue_clarification_rounds: prevRounds + 1,
                }
              : t.metadata;
            return {
              ...t,
              status: nextTaskStatus,
              kanban_column: nextTaskStatus,
              assigned_agent_id: nextTaskStatus === "done" ? t.assigned_agent_id : null,
              metadata: nextMeta,
            };
          })
        );
        if (resolved.run_id) {
          setRunSteps((prev) =>
            prev.map((s) =>
              s.run_id === resolved.run_id && s.task_id === tid ? {...s, status: nextTaskStatus, agent_id: nextTaskStatus === "done" ? s.agent_id : null, finished_at: nextTaskStatus === "done" ? nowIso : null } : s
            )
          );
          if (isContinue || req.decision === "approved" || req.decision === "rejected") {
            setRuns((prev) => prev.map((r) => r.id === resolved.run_id && r.status === "waiting_approval" ? { ...r, status: "running" } : r));
          }
        }
      }
      if (escalationInfo.isDialogueEscalation && req.decision !== "rejected" && supplementText) {
        appendLocalAudit(
          "dialogue.clarification_replied",
          "human_director",
          {
            approval_id: approvalId,
            conversation_id: escalationInfo.conversationId,
            single_window_conversation_id: escalationInfo.conversationId,
            reply: supplementText,
            summary: tr("人工已补充澄清，继续同一对话窗口执行", "Human clarification supplied; resuming in same window"),
            clarification_round: (escalationInfo.clarificationRound ?? 0) + 1,
          },
          { run_id: resolved.run_id, task_id: resolved.task_id, agent_id: resolved.agent_id }
        );
      }
      appendLocalAudit("approval.resolved", "human_director", { approval_id: approvalId, kind: resolved.kind, status: nextApprovalStatus, task_status: resolvedTaskStatus, action: isContinue ? "continue_with_supplement" : undefined }, { run_id: resolved.run_id, task_id: resolved.task_id, agent_id: resolved.agent_id });
      notify(
        "success",
        req.decision === "approved" ? tr("审批已通过。", "Approval approved.") : isContinue ? tr("已补充要求，任务正在继续推进。", "Supplement sent — task re-dispatched.") : tr("审批已拒绝。", "Approval rejected.")
      );
      return resolved;
    },
    [activeWorkspaceId, appendLocalAudit, approvals, backendMode, loadWorkspaceData, notify]
  );

  // Leases & Connectors
  const retryWorktreeConflict = useCallback(
    async (conflictId: string, guidance?: string) => {
      if (backendMode !== "live") { notify("info", tr("演示模式暂不支持协同冲突重试。", "Conflict retry requires live server mode.")); return null; }
      const reqWsId = activeWorkspaceId;
      const reqSwitchGen = wsSyncRef.current.switchGen;
      const isCurrentWs = () => wsSyncRef.current.isWorkspaceCurrent(reqWsId, reqSwitchGen);
      const res = await lokiroApi.retryWorktreeConflict(conflictId, guidance);
      if (reqWsId && isCurrentWs()) { void lokiroApi.listWorktreeConflicts(reqWsId).then((rows) => { if (isCurrentWs()) setWorktreeConflicts(rows); }).catch(() => {}); }
      if (isCurrentWs()) { notify("info", tr("已触发两方 Agent 重新协同解决冲突。", "Triggered joint two-agent conflict retry.")); }
      return res;
    },
    [activeWorkspaceId, backendMode, notify]
  );

  const releaseLease = useCallback(
    async (leaseId: string) => {
      if (backendMode === "live") { await lokiroApi.releaseLease(leaseId); }
      setLeases((prev) => prev.filter((l) => l.id !== leaseId));
      appendLocalAudit("lease.released", "human_director", { lease_id: leaseId });
      notify("info", tr("已强制释放文件租约。", "File lease force-released."));
    },
    [appendLocalAudit, backendMode, notify]
  );

  const initConnectors = useCallback(
    async (payload: InitConnectorsRequest = {}): Promise<InitConnectorsResponse> => {
      if (backendMode === "live") {
        const res = await lokiroApi.initConnectors(activeWorkspaceId, payload);
        const status = await lokiroApi.getConnectorsStatus(activeWorkspaceId).catch(() => null);
        if (status) setConnectors(status);
        if (res.written) { notify("success", tr(`已写入 ${res.config_path}`, `Written ${res.config_path}`)); }
        return res;
      }
      const alias = payload.mcp_server_name?.trim() || "lokiro";
      const mcpUrl = payload.mcp_url?.trim() || "http://127.0.0.1:7420/mcp";
      const configJson = JSON.stringify({ mcpServers: { [alias]: { serverUrl: mcpUrl }, }, }, null, 2);
      const codexLaunch = ["codex",...(payload.model ? ["-m", payload.model] : []),...(payload.effort ? ["-c", `'model_reasoning_effort="${payload.effort}"'`] : [])].join(" ");
      const res: InitConnectorsResponse = {
        config_path: ".agents/mcp_config.json", antigravity_config_json: configJson, generic_mcp_config_json: configJson,
        codex_mcp_add_command: `codex mcp add ${alias} --url ${mcpUrl}`,
        codex_launch_command: codexLaunch,
        agent_bootstrap_prompt: `Connect to Lokiro MCP at ${mcpUrl} (${payload.provider ?? "antigravity"}, model=${payload.model ?? "default"}, effort=${payload.effort ?? "default"})`,
        written: payload.write ?? true,
      };
      if (res.written) {
        setConnectors((prev) => prev ? { ...prev, antigravity_configured: true, antigravity_config_json: configJson } : prev);
        notify("success", tr("已生成 .agents/mcp_config.json（演示预览）。", "Generated .agents/mcp_config.json (Demo preview)."));
      }
      return res;
    },
    [activeWorkspaceId, backendMode, notify]
  );

  const createConnectorProfile = useCallback(
    async (req: CreateConnectorProfileRequest): Promise<ConnectorProfile> => {
      if (backendMode === "live") {
        const created = await lokiroApi.createConnectorProfile(activeWorkspaceId, req);
        const status = await lokiroApi.getConnectorsStatus(activeWorkspaceId).catch(() => null);
        if (status) setConnectors(status);
        notify("success", tr(`已保存连接器配置 "${created.name}"。`, `Saved connector profile "${created.name}".`));
        return created;
      }
      const nowIso = new Date().toISOString();
      const created: ConnectorProfile = {
        id: makeId("prof"), workspace_id: activeWorkspaceId, name: req.name, provider: req.provider, transport: req.transport, model: req.model ?? null, effort: req.effort ?? null, roles: req.roles ?? [], mcp_server_name: req.mcp_server_name || "lokiro", custom_mcp_url: req.custom_mcp_url ?? null, extra_config: req.extra_config ?? {},
        enabled: req.enabled ?? true, created_at: nowIso, updated_at: nowIso,
      };
      setConnectors((prev) => prev ? { ...prev, profiles: [...(prev.profiles ?? []), created] } : prev);
      notify("success", tr(`已保存演示配置 "${created.name}"。`, `Saved demo profile "${created.name}".`));
      return created;
    },
    [activeWorkspaceId, backendMode, notify]
  );

  const updateConnectorProfile = useCallback(
    async (profileId: string, patch: UpdateConnectorProfileRequest): Promise<ConnectorProfile> => {
      if (backendMode === "live") {
        const updated = await lokiroApi.updateConnectorProfile(profileId, patch);
        const status = await lokiroApi.getConnectorsStatus(activeWorkspaceId).catch(() => null);
        if (status) setConnectors(status);
        notify("success", tr(`已更新配置 "${updated.name}"。`, `Updated profile "${updated.name}".`));
        return updated;
      }
      let updatedProfile: ConnectorProfile | null = null;
      setConnectors((prev) => {
        if (!prev) return prev;
        const nextProfiles = (prev.profiles ?? []).map((p) => {
          if (p.id !== profileId) return p;
          updatedProfile = { ...p, ...patch, updated_at: new Date().toISOString() };
          return updatedProfile;
        });
        return { ...prev, profiles: nextProfiles };
      });
      notify("success", tr("已更新演示连接器配置。", "Updated demo connector profile."));
      return updatedProfile!;
    },
    [activeWorkspaceId, backendMode, notify]
  );

  const deleteConnectorProfile = useCallback(
    async (profileId: string) => {
      if (backendMode === "live") {
        await lokiroApi.deleteConnectorProfile(profileId);
        const status = await lokiroApi.getConnectorsStatus(activeWorkspaceId).catch(() => null);
        if (status) setConnectors(status);
      } else {
        setConnectors((prev) => prev ? { ...prev, profiles: (prev.profiles ?? []).filter((p) => p.id !== profileId) } : prev);
      }
      notify("info", tr("已删除连接器配置。", "Connector profile deleted."));
    },
    [activeWorkspaceId, backendMode, notify]
  );

  // Task Schedule actions
  const refreshSchedules = useCallback(
    async (wsIdOverride?: string): Promise<TaskScheduleView[]> => {
      const targetWsId = wsIdOverride || activeWorkspaceId;
      if (!targetWsId) return [];
      if (backendMode === "live") {
        const views = await lokiroApi.listWorkspaceSchedules(targetWsId).catch(() => []);
        if (targetWsId === activeWorkspaceIdRef.current) {
          setSchedulesByTaskId(buildSchedulesMap(tasksRef.current, views));
        }
        return views;
      }
      return tasksRef.current
        .filter((t) => isScheduleConfigLike(t.metadata?.schedule) || Boolean(schedulesByTaskId[t.id]))
        .map((t) => ({
          task_id: t.id,
          workspace_id: t.workspace_id,
          task_title: t.title,
          task_status: t.status,
          priority: t.priority,
          priority_level: t.metadata?.priority_level,
          schedule: schedulesByTaskId[t.id] ?? (t.metadata.schedule as TaskScheduleConfig),
          updated_at: t.updated_at,
        }));
    },
    [activeWorkspaceId, backendMode, schedulesByTaskId]
  );

  const validateSchedule = useCallback(
    async (req: ValidateScheduleRequest): Promise<ValidateScheduleResponse> => {
      const local = validateScheduleLocal(req);
      if (backendMode !== "live") return local;
      try {
        return await lokiroApi.validateSchedule(req);
      } catch (err) {
        if (err instanceof ApiError && (err.status === 0 || err.status === 404 || err.status === 405 || err.status === 501)) {
          return local;
        }
        return local;
      }
    },
    [backendMode]
  );

  const upsertTaskSchedule = useCallback(
    async (taskId: string, config: TaskScheduleConfig): Promise<TaskScheduleView> => {
      const normalized = normalizeScheduleConfig(config);
      if (backendMode === "live") {
        try {
          const view = await lokiroApi.upsertTaskSchedule(taskId, normalized);
          const savedSchedule = isScheduleConfigLike(view.schedule) ? view.schedule : normalized;
          setSchedulesByTaskId((prev) => ({ ...prev, [taskId]: savedSchedule }));
          setTasks((prev) =>
            prev.map((t) =>
              t.id === taskId ? { ...t, metadata: { ...(t.metadata ?? {}), schedule: savedSchedule } } : t
            )
          );
          notify("success", tr("已保存定时配置。", "Task schedule saved."));
          return { ...view, task_id: view.task_id || taskId, workspace_id: view.workspace_id || activeWorkspaceId, schedule: savedSchedule };
        } catch (err) {
          notify("error", err instanceof Error ? err.message : tr("保存定时配置失败。", "Failed to save schedule."));
          throw err;
        }
      }

      const validation = validateScheduleLocal({
        kind: normalized.kind,
        cron_expr: normalized.cron_expr,
        interval_seconds: normalized.interval_seconds,
        run_at: normalized.run_at,
        timezone: normalized.timezone,
        preview_count: 1,
      });
      if (!validation.valid) {
        const msg = validation.error ?? tr("定时配置无效。", "Invalid schedule configuration.");
        notify("error", msg);
        throw new ApiError(msg, 400, "VALIDATION_ERROR");
      }

      const savedSchedule: TaskScheduleConfig = {
        ...normalized,
        next_run_at: normalized.enabled ? validation.next_run_at ?? validation.next_runs[0] ?? null : null,
      };
      const targetTask = tasksRef.current.find((t) => t.id === taskId);
      setSchedulesByTaskId((prev) => ({ ...prev, [taskId]: savedSchedule }));
      setTasks((prev) =>
        prev.map((t) =>
          t.id === taskId
            ? { ...t, metadata: { ...(t.metadata ?? {}), schedule: savedSchedule }, updated_at: new Date().toISOString() }
            : t
        )
      );
      appendLocalAudit("task.schedule_updated", "human_director", { task_id: taskId, schedule: savedSchedule }, { task_id: taskId });
      notify("success", tr("已保存定时配置（演示模式）。", "Task schedule saved (Demo Mode)."));
      return {
        task_id: taskId,
        workspace_id: activeWorkspaceId,
        task_title: targetTask?.title,
        task_status: targetTask?.status,
        priority: targetTask?.priority,
        priority_level: targetTask?.metadata?.priority_level,
        schedule: savedSchedule,
        updated_at: new Date().toISOString(),
      };
    },
    [activeWorkspaceId, appendLocalAudit, backendMode, notify]
  );

  const deleteTaskSchedule = useCallback(
    async (taskId: string): Promise<void> => {
      if (backendMode === "live") {
        try {
          await lokiroApi.deleteTaskSchedule(taskId);
        } catch (err) {
          notify("error", err instanceof Error ? err.message : tr("移除定时配置失败。", "Failed to remove schedule."));
          throw err;
        }
      }
      setSchedulesByTaskId((prev) => {
        if (!(taskId in prev)) return prev;
        const next = { ...prev };
        delete next[taskId];
        return next;
      });
      setTasks((prev) =>
        prev.map((t) => {
          if (t.id !== taskId) return t;
          const nextMeta = { ...(t.metadata ?? {}) };
          delete nextMeta.schedule;
          return { ...t, metadata: nextMeta, updated_at: new Date().toISOString() };
        })
      );
      if (backendMode !== "live") {
        appendLocalAudit("task.schedule_updated", "human_director", { task_id: taskId, schedule: null }, { task_id: taskId });
      }
      notify("info", tr("已移除定时配置。", "Task schedule removed."));
    },
    [appendLocalAudit, backendMode, notify]
  );

  const triggerTaskSchedule = useCallback(
    async (taskId: string): Promise<TriggerScheduleResponse> => {
      if (backendMode === "live") {
        try {
          const res = await lokiroApi.triggerTaskSchedule(taskId);
          if (res.schedule && isScheduleConfigLike(res.schedule)) {
            const sched = res.schedule;
            setSchedulesByTaskId((prev) => ({ ...prev, [taskId]: sched }));
            setTasks((prev) =>
              prev.map((t) =>
                t.id === taskId ? { ...t, metadata: { ...(t.metadata ?? {}), schedule: sched } } : t
              )
            );
          }
          if (res.run) {
            setRuns((prev) => upsertById(prev, [res.run!]));
            activeRunIdRef.current = res.run.id;
            setActiveRunId(res.run.id);
          }
          if (res.triggered) {
            notify("success", tr("已手动触发定时任务执行。", "Scheduled task triggered."));
          } else {
            notify("info", res.reason || tr("任务仍在执行中，本次触发已跳过。", "Task is busy; scheduled trigger skipped."));
          }
          return res;
        } catch (err) {
          notify("error", err instanceof Error ? err.message : tr("手动触发定时任务失败。", "Failed to trigger scheduled task."));
          throw err;
        }
      }

      const nowIso = new Date().toISOString();
      const targetTask = tasksRef.current.find((t) => t.id === taskId);
      const currentSchedule =
        schedulesByTaskId[taskId] ??
        (isScheduleConfigLike(targetTask?.metadata?.schedule) ? targetTask!.metadata.schedule : null);

      if (targetTask && (targetTask.status === "running" || targetTask.status === "claimed")) {
        const skippedSchedule: TaskScheduleConfig | null = currentSchedule
          ? { ...currentSchedule, last_status: "skipped_busy" }
          : null;
        if (skippedSchedule) {
          setSchedulesByTaskId((prev) => ({ ...prev, [taskId]: skippedSchedule }));
          setTasks((prev) =>
            prev.map((t) =>
              t.id === taskId ? { ...t, metadata: { ...(t.metadata ?? {}), schedule: skippedSchedule } } : t
            )
          );
        }
        appendLocalAudit(
          "task.schedule_skipped",
          "human_director",
          { task_id: taskId, reason: "Task is currently active" },
          { task_id: taskId }
        );
        notify("info", tr("任务正在执行中，本次定时触发已跳过。", "Task is already running; trigger skipped."));
        return {
          task_id: taskId,
          triggered: false,
          skipped: true,
          reason: "Task is currently active",
          schedule: skippedSchedule,
          status: "skipped_busy",
        };
      }

      const demoRunId = makeId("run");
      const nextCount = (currentSchedule?.run_count ?? 0) + 1;
      const reachedMax = Boolean(currentSchedule?.max_runs && nextCount >= currentSchedule.max_runs);
      const nextEnabled = currentSchedule
        ? currentSchedule.kind === "once" || reachedMax
          ? false
          : currentSchedule.enabled
        : false;
      let nextRunAt: string | null = null;
      if (currentSchedule && nextEnabled) {
        const v = validateScheduleLocal({
          kind: currentSchedule.kind,
          cron_expr: currentSchedule.cron_expr,
          interval_seconds: currentSchedule.interval_seconds,
          run_at: currentSchedule.run_at,
          timezone: currentSchedule.timezone,
          preview_count: 1,
        });
        if (v.valid) nextRunAt = v.next_run_at ?? v.next_runs[0] ?? null;
      }
      const updatedSchedule: TaskScheduleConfig | null = currentSchedule
        ? {
            ...currentSchedule,
            enabled: nextEnabled,
            run_count: nextCount,
            last_run_at: nowIso,
            last_run_id: demoRunId,
            last_status: "triggered",
            last_error: null,
            next_run_at: nextRunAt,
          }
        : null;
      if (updatedSchedule) {
        setSchedulesByTaskId((prev) => ({ ...prev, [taskId]: updatedSchedule }));
        setTasks((prev) =>
          prev.map((t) =>
            t.id === taskId ? { ...t, metadata: { ...(t.metadata ?? {}), schedule: updatedSchedule }, updated_at: nowIso } : t
          )
        );
      }
      appendLocalAudit(
        "task.schedule_triggered",
        "human_director",
        { task_id: taskId, run_id: demoRunId, run_count: nextCount, next_run_at: nextRunAt, schedule: updatedSchedule },
        { task_id: taskId, run_id: demoRunId }
      );
      notify("success", tr("已手动触发定时任务（演示模式）。", "Scheduled task triggered (Demo Mode)."));
      return {
        task_id: taskId,
        triggered: true,
        skipped: false,
        run_id: demoRunId,
        schedule: updatedSchedule,
        status: "triggered",
      };
    },
    [appendLocalAudit, backendMode, notify, schedulesByTaskId]
  );

  const activeWorkspace = useMemo(() => workspaces.find((w) => w.id === activeWorkspaceId) ?? workspaces[0] ?? null, [workspaces, activeWorkspaceId]);

  const activeRun = useMemo(() => runs.find((r) => r.id === activeRunId) ?? runs[0] ?? null, [runs, activeRunId]);

  const pendingApprovalsCount = useMemo(() => approvals.filter((a) => a.status === "pending").length, [approvals]);

  const pendingProposalsCount = useMemo(() => proposals.filter((p) => p.status === "pending").length, [proposals]);

  const { taskActivityById, runTaskActivityByKey, singleWindowConversationByRunId } = useMemo(
    () => deriveTaskActivities(auditEvents, decomposingTaskIds, tasks, runs, worktreeConflicts),
    [auditEvents, decomposingTaskIds, runs, tasks, worktreeConflicts]
  );

  const demoDashboard = useMemo(() => {
    if (backendMode !== "offline-demo") return null;
    const wsId = activeWorkspaceId || workspaces[0]?.id || "ws-lokiro-demo";
    return aggregateDashboardLocally(wsId, demoUsageRecords, tasks, runs, docs, auditEvents, { range: dashboardRange, dateFilter: dashboardDateFilter });
  }, [activeWorkspaceId, auditEvents, backendMode, dashboardDateFilter, dashboardRange, demoUsageRecords, docs, runs, tasks, workspaces]);

  const dashboard = backendMode === "live" ? liveDashboard : demoDashboard;
  const isWorkspaceLoading = backendMode === "live" &&
    Boolean(activeWorkspaceId) &&
    hydratedWorkspaceId !== activeWorkspaceId;

  const activeTodosCount = useMemo(
    () => todos.filter((item) => item.status === "pending" || item.status === "queued" || item.status === "running").length,
    [todos]
  );

  const hasInFlightTodo = useMemo(
    () => todos.some((item) => item.status === "queued" || item.status === "running"),
    [todos]
  );

  // Hydrate todos when switching to the To-Do tab in live mode.
  useEffect(() => {
    if (backendMode !== "live" || activeTab !== "todos") return;
    void refreshTodos();
  }, [activeTab, backendMode, refreshTodos]);

  // Lightweight 2s polling while viewing To-Do tab with queued/running items (also keeps global workspace_id=null todos live).
  useEffect(() => {
    if (backendMode !== "live" || activeTab !== "todos" || !hasInFlightTodo) return;
    const timer = window.setInterval(() => {
      if (typeof document !== "undefined" && document.visibilityState === "hidden") return;
      void refreshTodos({ silent: true });
    }, 2000);
    return () => window.clearInterval(timer);
  }, [activeTab, backendMode, hasInFlightTodo, refreshTodos]);

  const navigateToTask = useCallback(
    (taskId: string, tab: "board" = "board", workspaceId?: string) => {
      if (!taskId) return;
      if (workspaceId && workspaceId !== activeWorkspaceIdRef.current) {
        void selectWorkspace(workspaceId, { preserveTaskId: taskId });
      } else {
        setSelectedTaskId(taskId);
      }
      setActiveTab(tab);
    },
    [selectWorkspace]
  );

  const openDiscussionChannel = useCallback(
    (channelId: string) => {
      if (!channelId) return;
      setFocusedChannelId(channelId);
      setActiveTab("discussions");
      void loadChannelMessages(channelId);
    },
    [loadChannelMessages]
  );

  return {
    theme, setTheme, toggleTheme: () => setTheme((t) => (t === "dark" ? "light" : "dark")), backendMode, wsState, bannerError, toast, notify, dismissToast, setToastPaused, activeTab, setActiveTab, dashboard,
    dashboardLoading, dashboardError, dashboardRange, setDashboardRange, dashboardDateFilter, setDashboardDateFilter, dashboardSettings, updateDashboardSettings, refreshDashboard,
    workspaces, workspaceSummaries, summariesRefreshing, refreshWorkspaceSummaries, isWorkspaceLoading, activeWorkspace, activeWorkspaceId, selectWorkspace, createWorkspace,
    updateWorkspace, antigravityProjects, hostAntigravityProjectId, hostWorkspaceRoot, antigravityProjectsAvailable, antigravityWorkspaceBindings, antigravityProjectsLoading,
    antigravityModelsRefreshing, refreshAntigravityModels,
    refreshAntigravityProjects, resolveWorkspaceAntigravityProject, resolveOrCreateWorkspaceByPath, createTaskByWorkingPath,
    todos, todosLoading, activeTodosCount, todoWorkspaceFilter, setTodoWorkspaceFilter, refreshTodos, createTodo, updateTodo, deleteTodo, bindTodoWorkspace, executeTodo, runTodo, cancelTodo,
    tasks, schedulesByTaskId, refreshSchedules, upsertTaskSchedule, deleteTaskSchedule, triggerTaskSchedule, validateSchedule, edges, docs, revisionsByDoc, proposals, runs, activeRun, activeRunId, selectRun, runSteps, agents, leases,
    channels, messagesByChannel, focusedChannelId, setFocusedChannelId, approvals, worktreeConflicts, pendingApprovalsCount, pendingProposalsCount, auditEvents, taskActivityById, runTaskActivityByKey, singleWindowConversationByRunId, decomposingTaskIds,
    connectors, selectedTaskId, setSelectedTaskId, navigateToTask, openDiscussionChannel, compileModalEntryIds, setCompileModalEntryIds, lastCompiledPlan, connectOrRetry, createTask, createSubtask, generateTaskTitle,
    decomposeTask, decomposeTasksBatch, updateTask, deleteTask, createEdge, deleteEdge, compileWorkflow, startWorkflowRun, controlRun, updateRunMode, setWorkspaceRunMode, updateRunExecutionMode, setWorkspaceExecutionMode, recoverRun, createContextDoc, updateContextDoc,
    loadDocRevisions, loadWorkspaceArchMap, loadTaskContextPacket, resolveProposal, loadChannelMessages, postHumanDirective, resolveApproval, summarizeApproval, summarizePendingApprovals, summarizingApprovalIds, summarizingAllApprovals, retryWorktreeConflict, releaseLease, initConnectors, createConnectorProfile, updateConnectorProfile, deleteConnectorProfile,
  };
}

export type LokiroStore = ReturnType<typeof useLokiroStore>;
