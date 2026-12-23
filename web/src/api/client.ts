import type {
  AgentInfo, AntigravityModelsResponse, AntigravityProjectsResponse, ApprovalRequest, ApprovalStatus, AuditEvent, BindTodoWorkspaceRequest,
  BindTodoWorkspaceResponse, CompileOptions, CompiledPlan, ConnectorProfile, ConnectorsStatusResponse,
  ContextPatchProposal, CreateConnectorProfileRequest, CreateContextDocRequest, CreateEdgeRequest,
  CreateSubtaskRequest, CreateSubtaskResponse, CreateTaskByPathRequest, CreateTaskByPathResponse, CreateTaskRequest,
  CreateTodoRequest, CreateWorkspaceRequest, DashboardRange, DashboardSnapshot, DecomposeBatchRequest,
  DecomposeBatchResponse, DecomposeTaskRequest, DecomposeTaskResponse, DiscussionChannel, DiscussionMessage,
  ExecuteTodoRequest, ExecuteTodoResponse, FileLease, GenerateTaskTitleRequest, GenerateTaskTitleResponse, HealthResponse, InitConnectorsRequest,
  InitConnectorsResponse, ListDirectoriesResponse, ListTodosQuery, LlmUsageRecord, MasterContextDoc,
  MasterContextRevision, PickDirectoryRequest, PickDirectoryResponse, PostChannelMessageRequest, ReasoningEffort,
  ResolveApprovalRequest, ResolvePatchProposalRequest, ResolveWorkspaceProjectRequest, ResolveWorkspaceProjectResponse,
  ResolveWorkspaceRequest, ResolveWorkspaceResult, RunStep, RunTodoRequest, StartRunRequest, SummarizeApprovalRequest,
  SummarizeApprovalResponse, SummarizePendingApprovalsRequest, SummarizePendingApprovalsResponse,
  TaskContextPacketPreview, TaskEdge, TaskNode, TaskScheduleConfig, TaskScheduleView, TodoExecResult,
  TodoItemWithWorkspace, TodoScheduleKind, TodoWorkspaceBinding, TriggerScheduleResponse, UpdateConnectorProfileRequest,
  UpdateContextDocRequest, UpdateRunExecutionModeRequest, UpdateRunModeRequest, UpdateTaskRequest, UpdateTodoRequest, UpdateWorkspaceRequest,
  ValidateScheduleRequest, ValidateScheduleResponse, WorkflowRun, WorkflowRunDetail, Workspace,
  WorkspaceArchMapPreview, WorkspaceContextResponse, WorktreeMergeConflict,
} from "../types";
import { computeWorkspaceSummary, type WorkspaceSummary } from "../state/workspaceSync";

export class ApiError extends Error {
  readonly status: number;
  readonly code?: string;
  readonly details?: unknown;
  constructor(message: string, status: number, code?: string, details?: unknown) {
    super(message);
    this.name = "ApiError";
    this.status = status;
    this.code = code;
    this.details = details;
  }
}

const DEFAULT_TIMEOUT_MS = 10_000;
const enc = encodeURIComponent;
const wsUrl = (id: string, suffix = "") => `/api/v1/workspaces/${enc(id)}${suffix}`;

export interface WorkspaceSummaryApiItem {
  workspace_id?: string; workspaceId?: string;
  total_tasks?: number; totalTasks?: number;
  running_tasks?: number; runningTasks?: number;
  in_review_tasks?: number; inReviewTasks?: number;
  done_tasks?: number; doneTasks?: number;
  active_runs?: number; activeRuns?: number;
  pending_approvals?: number; pendingApprovals?: number;
  updated_at?: string; updatedAt?: string;
}

export function normalizeWorkspaceSummary(
  item: WorkspaceSummaryApiItem,
  fallbackUpdatedAt?: string
): WorkspaceSummary | null {
  const workspaceId = (item.workspace_id ?? item.workspaceId ?? "").trim();
  if (!workspaceId) return null;
  return {
    workspaceId,
    totalTasks: Number(item.total_tasks ?? item.totalTasks ?? 0),
    runningTasks: Number(item.running_tasks ?? item.runningTasks ?? 0),
    inReviewTasks: Number(item.in_review_tasks ?? item.inReviewTasks ?? 0),
    doneTasks: Number(item.done_tasks ?? item.doneTasks ?? 0),
    activeRuns: Number(item.active_runs ?? item.activeRuns ?? 0),
    pendingApprovals: Number(item.pending_approvals ?? item.pendingApprovals ?? 0),
    updatedAt: item.updated_at ?? item.updatedAt ?? fallbackUpdatedAt,
  };
}

function qsOf(params: Record<string, string | number | boolean | undefined | null>): string {
  const qs = new URLSearchParams();
  for (const [k, v] of Object.entries(params)) {
    if (v !== undefined && v !== null && v !== "") qs.set(k, String(v));
  }
  const s = qs.toString();
  return s ? `?${s}` : "";
}

async function request<T>(path: string, init: RequestInit = {}, timeoutMs = DEFAULT_TIMEOUT_MS): Promise<T> {
  const controller = new AbortController();
  const timer = globalThis.setTimeout(() => controller.abort(), timeoutMs);
  try {
    const res = await fetch(path, {
      ...init,
      signal: controller.signal,
      headers: { "Content-Type": "application/json", Accept: "application/json", ...(init.headers ?? {}) },
    });
    if (res.status === 204) return undefined as T;
    const isJson = (res.headers.get("content-type") ?? "").includes("application/json");
    const body = isJson ? await res.json().catch(() => null) : await res.text().catch(() => "");
    if (!res.ok) {
      const errObj = typeof body === "object" && body !== null ? (body as Record<string, unknown>) : null;
      const msg =
        (errObj?.error as string | undefined) ??
        (errObj?.message as string | undefined) ??
        (typeof body === "string" && body.trim() ? body : `HTTP ${res.status} ${res.statusText}`);
      throw new ApiError(msg, res.status, errObj?.code as string | undefined, body);
    }
    if (path.startsWith("/api/") && !isJson) {
      throw new ApiError("Unexpected non-JSON response from Lokiro API (server may need restart)", res.status, "NON_JSON_RESPONSE", body);
    }
    return body as T;
  } catch (err) {
    if (err instanceof ApiError) throw err;
    if (err instanceof DOMException && err.name === "AbortError") throw new ApiError("Request timed out connecting to Lokiro server", 0, "TIMEOUT");
    throw new ApiError(err instanceof Error ? err.message : "Network error connecting to Lokiro server", 0, "NETWORK_ERROR");
  } finally {
    globalThis.clearTimeout(timer);
  }
}

function unwrapArray<T>(raw: unknown, key: string): T[] {
  if (Array.isArray(raw)) return raw as T[];
  if (raw && typeof raw === "object" && key in raw) {
    const candidate = (raw as Record<string, unknown>)[key];
    if (Array.isArray(candidate)) return candidate as T[];
  }
  return [];
}

function normalizeTodoWorkspaceBinding(
  rawBinding: unknown,
  workspace: Workspace | null,
  fallbackWorkspaceId: string | null
): TodoWorkspaceBinding | null {
  if (!rawBinding || typeof rawBinding !== "object") return null;
  const b = rawBinding as Record<string, unknown>;
  const workspaceId =
    (typeof b.workspace_id === "string" && b.workspace_id.trim() ? b.workspace_id : null) ??
    workspace?.id ??
    fallbackWorkspaceId ??
    "";
  const normalizedRootPath =
    (typeof b.normalized_root_path === "string" && b.normalized_root_path.trim()
      ? b.normalized_root_path
      : null) ??
    (typeof b.root_path === "string" && b.root_path.trim() ? b.root_path : null) ??
    workspace?.root_path ??
    "";
  const rootPath =
    (typeof b.root_path === "string" && b.root_path.trim() ? b.root_path : null) ??
    workspace?.root_path ??
    normalizedRootPath;
  const workspaceName =
    (typeof b.workspace_name === "string" && b.workspace_name.trim() ? b.workspace_name : null) ??
    workspace?.name ??
    workspaceId;

  return {
    ...(b as unknown as TodoWorkspaceBinding),
    workspace_id: workspaceId,
    workspace_name: workspaceName,
    root_path: rootPath,
    normalized_root_path: normalizedRootPath,
    default_isolation: (b.default_isolation as TodoWorkspaceBinding["default_isolation"]) ?? workspace?.default_isolation,
    default_run_mode: (b.default_run_mode as TodoWorkspaceBinding["default_run_mode"]) ?? workspace?.default_run_mode,
    default_execution_mode: (b.default_execution_mode as TodoWorkspaceBinding["default_execution_mode"]) ?? workspace?.default_execution_mode,
    antigravity_project_id:
      b.antigravity_project_id !== undefined
        ? (b.antigravity_project_id as string | null)
        : workspace?.antigravity_project_id ?? null,
  };
}

/**
 * Normalizes a Todo response from:
 * 1. Canonical Rust `TodoItemWithWorkspace` / `TodoWorkspaceMutationResponse` (`{ item, workspace_binding, workspace? }`),
 * 2. Wrapped `{ todo, workspace, workspace_binding }` envelopes (including `{ todo: { item, workspace_binding } }`), or
 * 3. Flat `TodoItemWithWorkspace` objects
 * into a single canonical `TodoItemWithWorkspace`.
 */
export function normalizeTodoItem(raw: unknown): TodoItemWithWorkspace {
  const obj = (raw && typeof raw === "object" ? raw : {}) as Record<string, unknown>;
  const nestedItem =
    obj.item && typeof obj.item === "object" ? (obj.item as Record<string, unknown>) : null;
  const nestedTodo =
    !nestedItem && obj.todo && typeof obj.todo === "object"
      ? (obj.todo as Record<string, unknown>)
      : null;
  const deeplyNestedItem =
    nestedTodo && nestedTodo.item && typeof nestedTodo.item === "object"
      ? (nestedTodo.item as Record<string, unknown>)
      : null;

  const base = (deeplyNestedItem ?? nestedItem ?? nestedTodo ?? obj) as unknown as TodoItemWithWorkspace;
  const workspace =
    (obj.workspace as Workspace | null | undefined) ??
    (nestedTodo?.workspace as Workspace | null | undefined) ??
    (nestedItem?.workspace as Workspace | null | undefined) ??
    base.workspace ??
    null;
  const rawBinding =
    obj.workspace_binding ??
    nestedTodo?.workspace_binding ??
    nestedItem?.workspace_binding ??
    base.workspace_binding ??
    null;
  const rawBindingWsId =
    rawBinding && typeof rawBinding === "object" && typeof (rawBinding as Record<string, unknown>).workspace_id === "string"
      ? ((rawBinding as Record<string, unknown>).workspace_id as string)
      : null;
  const resolvedWorkspaceId =
    base.workspace_id ?? rawBindingWsId ?? workspace?.id ?? null;
  const workspaceBinding = normalizeTodoWorkspaceBinding(rawBinding, workspace, resolvedWorkspaceId);
  const errorMessage = base.error_message ?? base.last_error ?? null;
  const startedAt = base.started_at ?? base.executed_at ?? null;
  const completedAt = base.completed_at ?? base.finished_at ?? null;
  const metaObj =
    base.metadata && typeof base.metadata === "object" && !Array.isArray(base.metadata)
      ? (base.metadata as Record<string, unknown>)
      : null;
  const resultObj =
    base.result_payload && typeof base.result_payload === "object" && !Array.isArray(base.result_payload)
      ? (base.result_payload as Record<string, unknown>)
      : null;
  const eventPayload =
    base.event_payload ??
    (metaObj?.event_payload && typeof metaObj.event_payload === "object" && !Array.isArray(metaObj.event_payload)
      ? (metaObj.event_payload as Record<string, unknown>)
      : {});
  const autoRun =
    base.auto_run !== undefined
      ? base.auto_run
      : typeof metaObj?.auto_run === "boolean"
      ? metaObj.auto_run
      : undefined;
  const model =
    base.model !== undefined
      ? base.model
      : typeof metaObj?.model === "string"
      ? metaObj.model
      : null;
  const effort =
    base.effort !== undefined
      ? base.effort
      : typeof metaObj?.effort === "string"
      ? (metaObj.effort as ReasoningEffort)
      : null;
  const scheduleKind =
    base.schedule_kind !== undefined
      ? base.schedule_kind
      : typeof metaObj?.schedule_kind === "string"
      ? (metaObj.schedule_kind as TodoScheduleKind)
      : null;
  const scheduledAt = base.scheduled_at ?? base.next_run_at ?? null;
  const lastScheduledAt =
    base.last_scheduled_at !== undefined
      ? base.last_scheduled_at
      : typeof metaObj?.last_scheduled_at === "string"
      ? metaObj.last_scheduled_at
      : null;
  const conversationId =
    base.conversation_id !== undefined
      ? base.conversation_id
      : typeof resultObj?.conversation_id === "string"
      ? resultObj.conversation_id
      : null;

  return {
    ...base,
    description: base.description ?? "",
    workspace_id: resolvedWorkspaceId,
    workspace,
    workspace_binding: workspaceBinding,
    event_payload: eventPayload,
    ...(autoRun !== undefined ? { auto_run: autoRun } : {}),
    ...(model !== null || base.model !== undefined ? { model } : {}),
    ...(effort !== null || base.effort !== undefined ? { effort } : {}),
    ...(scheduleKind !== null || base.schedule_kind !== undefined ? { schedule_kind: scheduleKind } : {}),
    ...(scheduledAt !== null || base.scheduled_at !== undefined ? { scheduled_at: scheduledAt } : {}),
    ...(scheduledAt !== null || base.next_run_at !== undefined ? { next_run_at: scheduledAt } : {}),
    ...(lastScheduledAt !== null || base.last_scheduled_at !== undefined ? { last_scheduled_at: lastScheduledAt } : {}),
    ...(conversationId !== null || base.conversation_id !== undefined ? { conversation_id: conversationId } : {}),
    error_message: errorMessage,
    last_error: errorMessage,
    started_at: startedAt,
    executed_at: startedAt,
    ...(completedAt !== null || base.completed_at !== undefined ? { completed_at: completedAt } : {}),
    ...(completedAt !== null || base.finished_at !== undefined ? { finished_at: completedAt } : {}),
  };
}

/**
 * Normalizes `POST /api/v1/todos/:todoId/bind-workspace` responses across Rust `{ item, workspace_binding, workspace_created }`
 * and wrapped/flat `{ todo, workspace, workspace_binding }` forms.
 */
export function normalizeBindTodoWorkspaceResponse(raw: unknown): BindTodoWorkspaceResponse {
  const obj = (raw && typeof raw === "object" ? raw : {}) as Record<string, unknown>;
  const todo = normalizeTodoItem(raw);
  const workspace = (obj.workspace as Workspace | null | undefined) ?? todo.workspace ?? null;
  const workspaceBinding =
    normalizeTodoWorkspaceBinding(obj.workspace_binding, workspace, todo.workspace_id ?? null) ??
    todo.workspace_binding ??
    null;
  const normalizedRootPath =
    (typeof obj.normalized_root_path === "string" ? obj.normalized_root_path : null) ??
    workspaceBinding?.normalized_root_path ??
    workspace?.root_path ??
    null;

  return {
    todo,
    workspace,
    workspace_binding: workspaceBinding,
    workspace_created: Boolean(obj.workspace_created),
    normalized_root_path: normalizedRootPath,
  };
}

/**
 * Normalizes `POST /api/v1/todos/:todoId/execute` responses into a canonical `ExecuteTodoResponse`.
 */
export function normalizeExecuteTodoResponse(raw: unknown): ExecuteTodoResponse {
  const obj = (raw && typeof raw === "object" ? raw : {}) as Record<string, unknown>;
  const bound = normalizeBindTodoWorkspaceResponse(raw);
  return {
    todo: bound.todo,
    workspace: bound.workspace ?? null,
    workspace_binding: bound.workspace_binding ?? null,
    workspace_created: Boolean(bound.workspace_created),
    normalized_root_path: bound.normalized_root_path ?? null,
    execution: (obj.execution ?? {}) as TodoExecResult,
  };
}

function unwrapTodoArray(raw: unknown): TodoItemWithWorkspace[] {
  const rows = Array.isArray(raw)
    ? raw
    : raw && typeof raw === "object" && "todos" in raw && Array.isArray((raw as Record<string, unknown>).todos)
    ? ((raw as Record<string, unknown>).todos as unknown[])
    : raw && typeof raw === "object" && "items" in raw && Array.isArray((raw as Record<string, unknown>).items)
    ? ((raw as Record<string, unknown>).items as unknown[])
    : [];
  return rows.map((entry) => normalizeTodoItem(entry));
}

const get = <T>(path: string, timeoutMs?: number) => request<T>(path, {}, timeoutMs);
const getList = async <T>(path: string, key: string): Promise<T[]> => unwrapArray<T>(await request<unknown>(path), key);
const send = <T>(method: "POST" | "PATCH" | "PUT" | "DELETE", path: string, body?: unknown, timeoutMs?: number) =>
  request<T>(path, body !== undefined ? { method, body: JSON.stringify(body) } : { method }, timeoutMs);
const post = <T>(path: string, body?: unknown, timeoutMs?: number) => send<T>("POST", path, body, timeoutMs);
const patch = <T>(path: string, body: unknown) => send<T>("PATCH", path, body);
const put = <T>(path: string, body: unknown) => send<T>("PUT", path, body);
const del = (path: string) => send<void>("DELETE", path);

export const lokiroApi = {
  // Health & Workspaces
  health: () => request<HealthResponse>("/health", { method: "GET" }, 3500),
  listWorkspaces: () => getList<Workspace>("/api/v1/workspaces", "workspaces"),
  createWorkspace: (payload: CreateWorkspaceRequest) => post<Workspace>("/api/v1/workspaces", payload),
  getWorkspace: (id: string) => get<Workspace>(wsUrl(id)),
  updateWorkspace: (id: string, payload: UpdateWorkspaceRequest) => patch<Workspace>(wsUrl(id), payload),
  listAntigravityProjects: (params: { refresh?: boolean } = {}) =>
    get<AntigravityProjectsResponse>(`/api/v1/antigravity/projects${params.refresh ? "?refresh=true" : ""}`),
  listAntigravityModels: (params: { refresh?: boolean } = {}) =>
    get<AntigravityModelsResponse>(`/api/v1/antigravity/models${params.refresh ? "?refresh=true" : ""}`),
  resolveWorkspaceAntigravityProject: (id: string, payload: ResolveWorkspaceProjectRequest = {}) =>
    post<ResolveWorkspaceProjectResponse>(wsUrl(id, "/antigravity-project/resolve"), payload),
  resolveWorkspaceByPath: (payload: ResolveWorkspaceRequest) => post<ResolveWorkspaceResult>("/api/v1/workspaces/resolve", payload),
  listDirectories: (params: { path?: string; show_hidden?: boolean } = {}) =>
    get<ListDirectoriesResponse>(`/api/v1/fs/directories${qsOf({ path: params.path?.trim() || undefined, show_hidden: params.show_hidden })}`),
  pickDirectory: (payload: PickDirectoryRequest = {}) => post<PickDirectoryResponse>("/api/v1/fs/pick-directory", payload, 120_000),
  createTaskByPath: (payload: CreateTaskByPathRequest) => post<CreateTaskByPathResponse>("/api/v1/tasks/by-path", payload),

  listWorkspaceSummaries: async (
    options: { workspaceIds?: ReadonlyArray<string>; skipWorkspaceId?: string } = {}
  ): Promise<WorkspaceSummary[]> => {
    const nowIso = new Date().toISOString();
    try {
      const res = await get<WorkspaceSummaryApiItem[] | { summaries: WorkspaceSummaryApiItem[] }>("/api/v1/workspaces/summaries");
      if (!Array.isArray(res) && !(res && typeof res === "object" && "summaries" in res)) {
        throw new ApiError("Unsupported workspace summaries payload", 404, "UNSUPPORTED_ENDPOINT", res);
      }
      const normalized = unwrapArray<WorkspaceSummaryApiItem>(res, "summaries")
        .map((item) => normalizeWorkspaceSummary(item, nowIso))
        .filter((item): item is WorkspaceSummary => item !== null);
      return options.skipWorkspaceId ? normalized.filter((s) => s.workspaceId !== options.skipWorkspaceId) : normalized;
    } catch (err) {
      if (!(err instanceof ApiError) || (err.status !== 404 && err.status !== 405 && err.status !== 501)) throw err;
      const targetIds = options.workspaceIds ? Array.from(options.workspaceIds) : (await lokiroApi.listWorkspaces()).map((w) => w.id);
      const filteredIds = options.skipWorkspaceId ? targetIds.filter((id) => id !== options.skipWorkspaceId) : targetIds;
      const results: WorkspaceSummary[] = [];
      for (let i = 0; i < filteredIds.length; i += 4) {
        const settled = await Promise.all(filteredIds.slice(i, i + 4).map((wsId) => lokiroApi.getWorkspaceSummary(wsId).catch(() => null)));
        for (const s of settled) if (s) results.push(s);
      }
      return results;
    }
  },

  getWorkspaceSummary: async (workspaceId: string): Promise<WorkspaceSummary> => {
    const [tasks, runs, pendingApprovals] = await Promise.all([
      lokiroApi.listTasks(workspaceId),
      lokiroApi.listRuns(workspaceId),
      lokiroApi.listApprovals(workspaceId, { status: "pending" }),
    ]);
    return computeWorkspaceSummary(workspaceId, tasks, runs, pendingApprovals, new Date().toISOString());
  },

  // Master Context
  getContext: async (workspaceId: string): Promise<WorkspaceContextResponse> => {
    const res = await get<WorkspaceContextResponse | MasterContextDoc[]>(wsUrl(workspaceId, "/context"));
    return Array.isArray(res) ? { docs: res, proposals: [] } : { docs: res.docs ?? [], proposals: res.proposals ?? [] };
  },
  getWorkspaceArchMap: (workspaceId: string) => get<WorkspaceArchMapPreview>(wsUrl(workspaceId, "/context/arch-map")),
  getTaskContextPacket: (taskId: string, opts?: { run_id?: string; token_budget?: number }) =>
    get<TaskContextPacketPreview>(
      `/api/v1/tasks/${enc(taskId)}/context-packet${qsOf({
        run_id: opts?.run_id,
        token_budget: typeof opts?.token_budget === "number" && Number.isFinite(opts.token_budget) ? Math.max(1, Math.floor(opts.token_budget)) : undefined,
      })}`
    ),
  createContextDoc: (workspaceId: string, payload: CreateContextDocRequest) => post<MasterContextDoc>(wsUrl(workspaceId, "/context/docs"), payload),
  getContextDoc: (docId: string) => get<MasterContextDoc>(`/api/v1/context/docs/${enc(docId)}`),
  updateContextDoc: (docId: string, payload: UpdateContextDocRequest) =>
    put<MasterContextDoc>(`/api/v1/context/docs/${enc(docId)}`, { ...payload, base_version: payload.base_version ?? payload.expected_version }),
  getContextRevisions: (docId: string) => getList<MasterContextRevision>(`/api/v1/context/docs/${enc(docId)}/revisions`, "revisions"),
  listContextProposals: (workspaceId: string) => getList<ContextPatchProposal>(wsUrl(workspaceId, "/context/proposals"), "proposals"),
  resolveContextProposal: (proposalId: string, payload: ResolvePatchProposalRequest) =>
    post<ContextPatchProposal>(`/api/v1/context/proposals/${enc(proposalId)}/resolve`, payload),

  // Tasks & DAG Edges
  listTasks: (workspaceId: string) => getList<TaskNode>(wsUrl(workspaceId, "/tasks"), "tasks"),
  createTask: (workspaceId: string, payload: CreateTaskRequest) => post<TaskNode>(wsUrl(workspaceId, "/tasks"), payload),
  generateTaskTitle: (workspaceId: string, payload: GenerateTaskTitleRequest) =>
    post<GenerateTaskTitleResponse>(wsUrl(workspaceId, "/tasks/generate-title"), payload, 45_000),
  createSubtask: (parentTaskId: string, payload: CreateSubtaskRequest) => post<CreateSubtaskResponse>(`/api/v1/tasks/${enc(parentTaskId)}/subtasks`, payload),
  decomposeTask: (taskId: string, payload: DecomposeTaskRequest) => post<DecomposeTaskResponse>(`/api/v1/tasks/${enc(taskId)}/decompose`, payload, 120_000),
  decomposeTasksBatch: (workspaceId: string, payload: DecomposeBatchRequest) =>
    post<DecomposeBatchResponse>(wsUrl(workspaceId, "/tasks/decompose-batch"), payload, 180_000),
  updateTask: (taskId: string, payload: UpdateTaskRequest) => patch<TaskNode>(`/api/v1/tasks/${enc(taskId)}`, payload),
  deleteTask: (taskId: string) => del(`/api/v1/tasks/${enc(taskId)}`),

  // Task Schedules
  listWorkspaceSchedules: (workspaceId: string) =>
    getList<TaskScheduleView>(wsUrl(workspaceId, "/schedules"), "schedules"),
  upsertTaskSchedule: async (taskId: string, payload: TaskScheduleConfig): Promise<TaskScheduleView> => {
    const raw = await put<TaskScheduleView | { task?: TaskNode; schedule?: TaskScheduleConfig } | TaskScheduleConfig>(
      `/api/v1/tasks/${enc(taskId)}/schedule`,
      payload
    );
    if (raw && typeof raw === "object" && "schedule" in raw && raw.schedule) {
      const view = raw as Partial<TaskScheduleView> & { task?: TaskNode; schedule: TaskScheduleConfig };
      return {
        task_id: view.task_id ?? view.task?.id ?? taskId,
        workspace_id: view.workspace_id ?? view.task?.workspace_id ?? "",
        task_title: view.task_title ?? view.task?.title,
        task_status: view.task_status ?? view.task?.status,
        priority: view.priority ?? view.task?.priority,
        priority_level: view.priority_level ?? view.task?.metadata?.priority_level,
        schedule: view.schedule,
        updated_at: view.updated_at ?? view.task?.updated_at,
      };
    }
    return {
      task_id: taskId,
      workspace_id: "",
      schedule: (raw as TaskScheduleConfig) ?? payload,
    };
  },
  deleteTaskSchedule: (taskId: string) => del(`/api/v1/tasks/${enc(taskId)}/schedule`),
  triggerTaskSchedule: (taskId: string) =>
    post<TriggerScheduleResponse>(`/api/v1/tasks/${enc(taskId)}/schedule/trigger`),
  validateSchedule: async (payload: ValidateScheduleRequest): Promise<ValidateScheduleResponse> => {
    const res = await post<ValidateScheduleResponse & { next_run_ats?: string[] }>(
      "/api/v1/schedules/validate",
      payload
    );
    const nextRuns = Array.isArray(res?.next_runs)
      ? res.next_runs
      : Array.isArray(res?.next_run_ats)
        ? res.next_run_ats
        : [];
    return {
      valid: Boolean(res?.valid),
      error: res?.error ?? null,
      next_runs: nextRuns,
      next_run_at: res?.next_run_at ?? nextRuns[0] ?? null,
      summary: res?.summary ?? null,
    };
  },

  listEdges: (workspaceId: string) => getList<TaskEdge>(wsUrl(workspaceId, "/edges"), "edges"),
  createEdge: (workspaceId: string, payload: CreateEdgeRequest) => post<TaskEdge>(wsUrl(workspaceId, "/edges"), payload),
  deleteEdge: (edgeId: string) => del(`/api/v1/edges/${enc(edgeId)}`),

  // Compiler & Workflow Runs
  compilePlan: (workspaceId: string, options: CompileOptions) => post<CompiledPlan>(wsUrl(workspaceId, "/compile"), options),
  startRun: (workspaceId: string, payload: StartRunRequest) => post<WorkflowRunDetail | WorkflowRun>(wsUrl(workspaceId, "/runs"), payload),
  listRuns: (workspaceId: string) => getList<WorkflowRun>(wsUrl(workspaceId, "/runs"), "runs"),
  getRunDetail: async (runId: string): Promise<WorkflowRunDetail> => {
    const res = await get<WorkflowRunDetail | (WorkflowRun & { steps?: RunStep[] })>(`/api/v1/runs/${enc(runId)}`);
    if ("run" in res && res.run) return { run: res.run, steps: res.steps ?? [] };
    const flat = res as WorkflowRun & { steps?: RunStep[] };
    return { run: flat, steps: flat.steps ?? [] };
  },
  pauseRun: (runId: string) => post<WorkflowRun>(`/api/v1/runs/${enc(runId)}/pause`),
  updateRunMode: (runId: string, payload: UpdateRunModeRequest) => patch<WorkflowRun>(`/api/v1/runs/${enc(runId)}/mode`, payload),
  updateRunExecutionMode: (runId: string, payload: UpdateRunExecutionModeRequest) =>
    patch<WorkflowRun>(`/api/v1/runs/${enc(runId)}/execution-mode`, payload),
  resumeRun: (runId: string) => post<WorkflowRun>(`/api/v1/runs/${enc(runId)}/resume`),
  cancelRun: (runId: string) => post<WorkflowRun>(`/api/v1/runs/${enc(runId)}/cancel`),
  recoverRun: (runId: string, options?: { force?: boolean }) =>
    post<Record<string, number>>(`/api/v1/runs/${enc(runId)}/recover`, options !== undefined ? { force: Boolean(options.force) } : undefined),

  // Agents, Leases & Discussions
  listAgents: (workspaceId: string) => getList<AgentInfo>(wsUrl(workspaceId, "/agents"), "agents"),
  listLeases: (workspaceId: string) => getList<FileLease>(wsUrl(workspaceId, "/leases"), "leases"),
  releaseLease: (leaseId: string) => del(`/api/v1/leases/${enc(leaseId)}`),
  listChannels: (workspaceId: string) => getList<DiscussionChannel>(wsUrl(workspaceId, "/channels"), "channels"),
  listChannelMessages: (channelId: string) => getList<DiscussionMessage>(`/api/v1/channels/${enc(channelId)}/messages`, "messages"),
  postChannelMessage: (channelId: string, payload: PostChannelMessageRequest) =>
    post<DiscussionMessage>(`/api/v1/channels/${enc(channelId)}/messages`, { sender_type: "human_director", sender_name: "Human Director", ...payload }),

  // Approvals
  listApprovals: (workspaceId: string, params: { status?: ApprovalStatus } = {}) =>
    getList<ApprovalRequest>(wsUrl(workspaceId, `/approvals${qsOf({ status: params.status })}`), "approvals"),
  resolveApproval: (approvalId: string, payload: ResolveApprovalRequest) =>
    post<ApprovalRequest>(`/api/v1/approvals/${enc(approvalId)}/resolve`, {
      ...payload, decision_note: payload.decision_note ?? payload.human_note, human_note: payload.human_note ?? payload.decision_note,
    }),
  summarizeApproval: (approvalId: string, payload: SummarizeApprovalRequest = {}) =>
    post<SummarizeApprovalResponse>(`/api/v1/approvals/${enc(approvalId)}/summarize`, payload),
  summarizePendingApprovals: (workspaceId: string, payload: SummarizePendingApprovalsRequest = {}) =>
    post<SummarizePendingApprovalsResponse>(wsUrl(workspaceId, "/approvals/summarize-pending"), payload),

  // Connectors
  getConnectorsStatus: (workspaceId: string, params: { refresh?: boolean } = {}) =>
    get<ConnectorsStatusResponse>(wsUrl(workspaceId, `/connectors/status${params.refresh ? "?refresh=true" : ""}`)),
  initConnectors: (workspaceId: string, payload: InitConnectorsRequest = {}) =>
    post<InitConnectorsResponse>(wsUrl(workspaceId, "/connectors/init"), payload),
  listConnectorProfiles: (workspaceId: string) => getList<ConnectorProfile>(wsUrl(workspaceId, "/connectors/profiles"), "profiles"),
  createConnectorProfile: (workspaceId: string, payload: CreateConnectorProfileRequest) =>
    post<ConnectorProfile>(wsUrl(workspaceId, "/connectors/profiles"), payload),
  updateConnectorProfile: (profileId: string, payload: UpdateConnectorProfileRequest) =>
    patch<ConnectorProfile>(`/api/v1/connectors/profiles/${enc(profileId)}`, payload),
  deleteConnectorProfile: (profileId: string) => del(`/api/v1/connectors/profiles/${enc(profileId)}`),

  // Audit, Telemetry & Worktree Conflicts
  listAuditEvents: (workspaceId: string, params: { run_id?: string; after_seq?: number; limit?: number; event_type?: string; latest?: boolean } = {}) =>
    getList<AuditEvent>(wsUrl(workspaceId, `/audit${qsOf({ ...params, latest: params.latest ? true : undefined })}`), "events"),
  getDashboard: (workspaceId: string, params: { range?: DashboardRange; date?: string; provider?: string; run_id?: string } = {}) =>
    get<DashboardSnapshot>(wsUrl(workspaceId, `/dashboard${qsOf(params)}`)),
  listTelemetryUsage: (workspaceId: string, params: { run_id?: string; task_id?: string; limit?: number } = {}) =>
    getList<LlmUsageRecord>(wsUrl(workspaceId, `/telemetry/usage${qsOf(params)}`), "records"),
  recordTelemetryUsage: (workspaceId: string, payload: Partial<LlmUsageRecord> & { model: string }) =>
    post<LlmUsageRecord>(wsUrl(workspaceId, "/telemetry/usage"), payload),
  listWorktreeConflicts: (workspaceId: string, runId?: string) =>
    getList<WorktreeMergeConflict>(wsUrl(workspaceId, `/worktree-conflicts${qsOf({ run_id: runId })}`), "conflicts"),
  retryWorktreeConflict: (conflictId: string, guidance?: string) =>
    post<WorktreeMergeConflict>(`/api/v1/worktree-conflicts/${enc(conflictId)}/retry`, guidance ? { guidance } : {}),

  // To-Do List & Workspace Binding
  listTodos: async (params: ListTodosQuery = {}): Promise<TodoItemWithWorkspace[]> => {
    const raw = await get<unknown>(
      `/api/v1/todos${qsOf({
        workspace_id: params.workspace_id?.trim() || undefined,
        unbound_only: params.unbound_only ? true : undefined,
        status: params.status,
        priority: params.priority,
        q: params.q?.trim() || undefined,
        limit: typeof params.limit === "number" && Number.isFinite(params.limit) ? Math.max(1, Math.floor(params.limit)) : undefined,
      })}`
    );
    return unwrapTodoArray(raw);
  },
  listWorkspaceTodos: async (
    workspaceId: string,
    params: Omit<ListTodosQuery, "workspace_id" | "unbound_only"> = {}
  ): Promise<TodoItemWithWorkspace[]> => {
    const raw = await get<unknown>(
      wsUrl(
        workspaceId,
        `/todos${qsOf({
          status: params.status,
          priority: params.priority,
          q: params.q?.trim() || undefined,
          limit: typeof params.limit === "number" && Number.isFinite(params.limit) ? Math.max(1, Math.floor(params.limit)) : undefined,
        })}`
      )
    );
    return unwrapTodoArray(raw);
  },
  createTodo: async (payload: CreateTodoRequest): Promise<TodoItemWithWorkspace> =>
    normalizeTodoItem(await post<unknown>("/api/v1/todos", payload)),
  createWorkspaceTodo: async (workspaceId: string, payload: CreateTodoRequest): Promise<TodoItemWithWorkspace> =>
    normalizeTodoItem(await post<unknown>(wsUrl(workspaceId, "/todos"), payload)),
  getTodo: async (todoId: string): Promise<TodoItemWithWorkspace> =>
    normalizeTodoItem(await get<unknown>(`/api/v1/todos/${enc(todoId)}`)),
  updateTodo: async (todoId: string, payload: UpdateTodoRequest): Promise<TodoItemWithWorkspace> =>
    normalizeTodoItem(await patch<unknown>(`/api/v1/todos/${enc(todoId)}`, payload)),
  deleteTodo: (todoId: string) => del(`/api/v1/todos/${enc(todoId)}`),
  bindTodoWorkspace: async (
    todoId: string,
    payload: BindTodoWorkspaceRequest
  ): Promise<BindTodoWorkspaceResponse> =>
    normalizeBindTodoWorkspaceResponse(
      await post<unknown>(`/api/v1/todos/${enc(todoId)}/bind-workspace`, payload)
    ),
  executeTodo: async (
    todoId: string,
    payload: ExecuteTodoRequest = {}
  ): Promise<ExecuteTodoResponse> =>
    normalizeExecuteTodoResponse(
      await post<unknown>(`/api/v1/todos/${enc(todoId)}/execute`, payload, 180_000)
    ),
  runTodo: async (todoId: string, payload?: RunTodoRequest): Promise<TodoItemWithWorkspace> =>
    normalizeTodoItem(await post<unknown>(`/api/v1/todos/${enc(todoId)}/run`, payload)),
  cancelTodo: async (todoId: string, reason?: string): Promise<TodoItemWithWorkspace> =>
    normalizeTodoItem(await post<unknown>(`/api/v1/todos/${enc(todoId)}/cancel`, reason ? { reason } : {})),
};
