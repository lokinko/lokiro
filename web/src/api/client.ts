import type {
  AgentInfo, AntigravityProjectsResponse, ApprovalRequest, ApprovalStatus, AuditEvent, CompileOptions, CompiledPlan, ConnectorProfile, ConnectorsStatusResponse, ContextPatchProposal,
  CreateConnectorProfileRequest, CreateContextDocRequest, CreateEdgeRequest, CreateSubtaskRequest, CreateSubtaskResponse, CreateTaskByPathRequest, CreateTaskByPathResponse,
  CreateTaskRequest, CreateWorkspaceRequest, DashboardRange, DashboardSnapshot, DecomposeBatchRequest, DecomposeBatchResponse, DecomposeTaskRequest, DecomposeTaskResponse,
  DiscussionChannel, DiscussionMessage, FileLease, GenerateTaskTitleRequest, GenerateTaskTitleResponse, HealthResponse, InitConnectorsRequest, InitConnectorsResponse, ListDirectoriesResponse, LlmUsageRecord,
  MasterContextDoc, MasterContextRevision, PickDirectoryRequest, PickDirectoryResponse, PostChannelMessageRequest, PostTaskSessionMessageRequest, PostTaskSessionMessageResponse, ResolveApprovalRequest, ResolvePatchProposalRequest,
  ResolveWorkspaceProjectRequest, ResolveWorkspaceProjectResponse, ResolveWorkspaceRequest, ResolveWorkspaceResult, RunStep, StartRunRequest, SummarizeApprovalRequest, SummarizeApprovalResponse, SummarizePendingApprovalsRequest, SummarizePendingApprovalsResponse, TaskContextPacketPreview, TaskEdge, TaskNode, TaskSessionDetail, UpdateConnectorProfileRequest,
  UpdateContextDocRequest, UpdateRunModeRequest, UpdateTaskRequest, UpdateWorkspaceRequest, WorkflowRun, WorkflowRunDetail, Workspace, WorkspaceArchMapPreview, WorkspaceContextResponse, WorkspaceSessionGroup, WorkspaceSessionsResponse, WorktreeMergeConflict,
} from "../types";
import { computeWorkspaceSummary, type WorkspaceSummary } from "../state/workspaceSync";

export class ApiError extends Error {
  readonly status: number;
  readonly code?: string;
  readonly details?: unknown;

  constructor(message: string, status: number, code?: string, details?: unknown) { super(message); this.name = "ApiError"; this.status = status; this.code = code; this.details = details; }
}

const DEFAULT_TIMEOUT_MS = 10_000;

export interface WorkspaceSummaryApiItem {
  workspace_id?: string;
  workspaceId?: string;
  total_tasks?: number;
  totalTasks?: number;
  running_tasks?: number;
  runningTasks?: number;
  in_review_tasks?: number;
  inReviewTasks?: number;
  done_tasks?: number;
  doneTasks?: number;
  active_runs?: number;
  activeRuns?: number;
  pending_approvals?: number;
  pendingApprovals?: number;
  updated_at?: string;
  updatedAt?: string;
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

async function request<T>(path: string, init: RequestInit = {}, timeoutMs = DEFAULT_TIMEOUT_MS): Promise<T> {
  const controller = new AbortController();
  const timer = globalThis.setTimeout(() => controller.abort(), timeoutMs);

  try {
    const res = await fetch(path, {
      ...init, signal: controller.signal, headers: { "Content-Type": "application/json", Accept: "application/json",...(init.headers ?? {}) },
    });

    if (res.status === 204) { return undefined as T; }

    const contentType = res.headers.get("content-type") ?? "";
    const isJson = contentType.includes("application/json");
    const body = isJson ? await res.json().catch(() => null) : await res.text().catch(() => "");

    if (!res.ok) {
      const errObj = typeof body === "object" && body !== null ? (body as Record<string, unknown>) : null;
      const msg =
        (errObj?.error as string | undefined) ?? (errObj?.message as string | undefined) ??
        (typeof body === "string" && body.trim() ? body : `HTTP ${res.status} ${res.statusText}`);
      throw new ApiError(msg, res.status, errObj?.code as string | undefined, body);
    }

    if (path.startsWith("/api/") && !isJson) { throw new ApiError("Unexpected non-JSON response from Lokiro API (server may need restart)", res.status, "NON_JSON_RESPONSE", body); }

    return body as T;
  } catch (err) {
    if (err instanceof ApiError) { throw err; }
    if (err instanceof DOMException && err.name === "AbortError") { throw new ApiError("Request timed out connecting to Lokiro server", 0, "TIMEOUT"); }
    throw new ApiError(err instanceof Error ? err.message : "Network error connecting to Lokiro server", 0, "NETWORK_ERROR");
  } finally { globalThis.clearTimeout(timer); }
}

function unwrapArray<T>(raw: unknown, key: string): T[] {
  if (Array.isArray(raw)) return raw as T[];
  if (raw && typeof raw === "object" && key in raw) { const candidate = (raw as Record<string, unknown>)[key]; if (Array.isArray(candidate)) return candidate as T[]; }
  return [];
}

export const lokiroApi = {
  // Health
  health: () => request<HealthResponse>("/health", { method: "GET" }, 3500),

  // Workspaces
  listWorkspaces: async (): Promise<Workspace[]> => {
    const res = await request<Workspace[] | { workspaces: Workspace[] }>("/api/v1/workspaces");
    return unwrapArray<Workspace>(res, "workspaces");
  },

  createWorkspace: (payload: CreateWorkspaceRequest) =>
    request<Workspace>("/api/v1/workspaces", { method: "POST", body: JSON.stringify(payload) }),

  getWorkspace: (id: string) =>
    request<Workspace>(`/api/v1/workspaces/${encodeURIComponent(id)}`),

  updateWorkspace: (id: string, payload: UpdateWorkspaceRequest) =>
    request<Workspace>(`/api/v1/workspaces/${encodeURIComponent(id)}`, { method: "PATCH", body: JSON.stringify(payload) }),

  listAntigravityProjects: (params: { refresh?: boolean } = {}) => {
    const suffix = params.refresh ? "?refresh=true" : "";
    return request<AntigravityProjectsResponse>(`/api/v1/antigravity/projects${suffix}`);
  },

  resolveWorkspaceAntigravityProject: (id: string, payload: ResolveWorkspaceProjectRequest = {}) =>
    request<ResolveWorkspaceProjectResponse>(
      `/api/v1/workspaces/${encodeURIComponent(id)}/antigravity-project/resolve`,
      { method: "POST", body: JSON.stringify(payload) }
    ),

  resolveWorkspaceByPath: (payload: ResolveWorkspaceRequest) =>
    request<ResolveWorkspaceResult>("/api/v1/workspaces/resolve", { method: "POST", body: JSON.stringify(payload) }),

  listDirectories: (params: { path?: string; show_hidden?: boolean } = {}) => {
    const qs = new URLSearchParams();
    if (params.path !== undefined && params.path.trim()) {
      qs.set("path", params.path.trim());
    }
    if (params.show_hidden !== undefined) {
      qs.set("show_hidden", String(params.show_hidden));
    }
    const suffix = qs.toString() ? `?${qs.toString()}` : "";
    return request<ListDirectoriesResponse>(`/api/v1/fs/directories${suffix}`);
  },

  pickDirectory: (payload: PickDirectoryRequest = {}) =>
    request<PickDirectoryResponse>(
      "/api/v1/fs/pick-directory",
      { method: "POST", body: JSON.stringify(payload) },
      120_000
    ),

  createTaskByPath: (payload: CreateTaskByPathRequest) =>
    request<CreateTaskByPathResponse>("/api/v1/tasks/by-path", { method: "POST", body: JSON.stringify(payload) }),

  listWorkspaceSessions: async (
    params: { include_done?: boolean; limit_per_workspace?: number; refresh?: boolean } = {}
  ): Promise<WorkspaceSessionGroup[]> => {
    const qs = new URLSearchParams();
    if (params.include_done !== undefined) { qs.set("include_done", String(params.include_done)); }
    if (params.limit_per_workspace !== undefined) { qs.set("limit_per_workspace", String(params.limit_per_workspace)); }
    if (params.refresh) { qs.set("refresh", "true"); }
    const suffix = qs.toString() ? `?${qs.toString()}` : "";
    const res = await request<WorkspaceSessionsResponse | WorkspaceSessionGroup[]>(`/api/v1/workspaces/sessions${suffix}`);
    return unwrapArray<WorkspaceSessionGroup>(res, "workspaces");
  },

  getTaskSession: (taskId: string) =>
    request<TaskSessionDetail>(`/api/v1/tasks/${encodeURIComponent(taskId)}/session`),

  postTaskSessionMessage: (taskId: string, payload: PostTaskSessionMessageRequest) =>
    request<PostTaskSessionMessageResponse>(`/api/v1/tasks/${encodeURIComponent(taskId)}/session/message`, { method: "POST", body: JSON.stringify(payload) }),

  listWorkspaceSummaries: async (
    options: { workspaceIds?: ReadonlyArray<string>; skipWorkspaceId?: string } = {}
  ): Promise<WorkspaceSummary[]> => {
    const nowIso = new Date().toISOString();
    try {
      const res = await request<WorkspaceSummaryApiItem[] | { summaries: WorkspaceSummaryApiItem[] }>(
        "/api/v1/workspaces/summaries"
      );
      if (!Array.isArray(res) && !(res && typeof res === "object" && "summaries" in res)) {
        throw new ApiError("Unsupported workspace summaries payload", 404, "UNSUPPORTED_ENDPOINT", res);
      }
      const rawItems = unwrapArray<WorkspaceSummaryApiItem>(res, "summaries");
      const normalized = rawItems
        .map((item) => normalizeWorkspaceSummary(item, nowIso))
        .filter((item): item is WorkspaceSummary => item !== null);
      return options.skipWorkspaceId
        ? normalized.filter((s) => s.workspaceId !== options.skipWorkspaceId)
        : normalized;
    } catch (err) {
      if (
        !(err instanceof ApiError) ||
        (err.status !== 404 && err.status !== 405 && err.status !== 501)
      ) {
        throw err;
      }
      // Graceful fallback for older servers predating GET /api/v1/workspaces/summaries
      const targetIds = options.workspaceIds
        ? Array.from(options.workspaceIds)
        : (await lokiroApi.listWorkspaces()).map((w) => w.id);
      const filteredIds = options.skipWorkspaceId
        ? targetIds.filter((id) => id !== options.skipWorkspaceId)
        : targetIds;
      const results: WorkspaceSummary[] = [];
      const concurrency = 4;
      for (let i = 0; i < filteredIds.length; i += concurrency) {
        const batch = filteredIds.slice(i, i + concurrency);
        const settled = await Promise.all(
          batch.map(async (wsId) => {
            try {
              return await lokiroApi.getWorkspaceSummary(wsId);
            } catch {
              return null;
            }
          })
        );
        for (const summary of settled) {
          if (summary) results.push(summary);
        }
      }
      return results;
    }
  },

  getWorkspaceSummary: async (workspaceId: string): Promise<WorkspaceSummary> => {
    const [tasks, runs, pendingApprovals] = await Promise.all([lokiroApi.listTasks(workspaceId), lokiroApi.listRuns(workspaceId), lokiroApi.listApprovals(workspaceId, { status: "pending" })]);
    return computeWorkspaceSummary(workspaceId, tasks, runs, pendingApprovals, new Date().toISOString());
  },
  // Master Context
  getContext: async (workspaceId: string): Promise<WorkspaceContextResponse> => {
    const res = await request<WorkspaceContextResponse | MasterContextDoc[]>(`/api/v1/workspaces/${encodeURIComponent(workspaceId)}/context`);
    if (Array.isArray(res)) { return { docs: res, proposals: [] }; }
    return { docs: res.docs ?? [], proposals: res.proposals ?? [] };
  },

  getWorkspaceArchMap: (workspaceId: string) =>
    request<WorkspaceArchMapPreview>(`/api/v1/workspaces/${encodeURIComponent(workspaceId)}/context/arch-map`),

  getTaskContextPacket: (taskId: string, opts?: { run_id?: string; token_budget?: number }) => {
    const qs = new URLSearchParams();
    if (opts?.run_id) qs.set("run_id", opts.run_id);
    if (typeof opts?.token_budget === "number" && Number.isFinite(opts.token_budget)) {
      qs.set("token_budget", String(Math.max(1, Math.floor(opts.token_budget))));
    }
    const suffix = qs.toString() ? `?${qs.toString()}` : "";
    return request<TaskContextPacketPreview>(`/api/v1/tasks/${encodeURIComponent(taskId)}/context-packet${suffix}`);
  },

  createContextDoc: (workspaceId: string, payload: CreateContextDocRequest) =>
    request<MasterContextDoc>(`/api/v1/workspaces/${encodeURIComponent(workspaceId)}/context/docs`, { method: "POST", body: JSON.stringify(payload) }),

  getContextDoc: (docId: string) =>
    request<MasterContextDoc>(`/api/v1/context/docs/${encodeURIComponent(docId)}`),

  updateContextDoc: (docId: string, payload: UpdateContextDocRequest) =>
    request<MasterContextDoc>(`/api/v1/context/docs/${encodeURIComponent(docId)}`, {
      method: "PUT", body: JSON.stringify({ ...payload, base_version: payload.base_version ?? payload.expected_version }),
    }),

  getContextRevisions: async (docId: string): Promise<MasterContextRevision[]> => {
    const res = await request<MasterContextRevision[] | { revisions: MasterContextRevision[] }>(`/api/v1/context/docs/${encodeURIComponent(docId)}/revisions`);
    return unwrapArray<MasterContextRevision>(res, "revisions");
  },

  listContextProposals: async (workspaceId: string): Promise<ContextPatchProposal[]> => {
    const res = await request<ContextPatchProposal[] | { proposals: ContextPatchProposal[] }>(
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/context/proposals`
    );
    return unwrapArray<ContextPatchProposal>(res, "proposals");
  },

  resolveContextProposal: (proposalId: string, payload: ResolvePatchProposalRequest) =>
    request<ContextPatchProposal>(`/api/v1/context/proposals/${encodeURIComponent(proposalId)}/resolve`, { method: "POST", body: JSON.stringify(payload) }),

  // Tasks & DAG Edges
  listTasks: async (workspaceId: string): Promise<TaskNode[]> => {
    const res = await request<TaskNode[] | { tasks: TaskNode[] }>(`/api/v1/workspaces/${encodeURIComponent(workspaceId)}/tasks`);
    return unwrapArray<TaskNode>(res, "tasks");
  },

  createTask: (workspaceId: string, payload: CreateTaskRequest) =>
    request<TaskNode>(`/api/v1/workspaces/${encodeURIComponent(workspaceId)}/tasks`, { method: "POST", body: JSON.stringify(payload) }),

  generateTaskTitle: (workspaceId: string, payload: GenerateTaskTitleRequest) =>
    request<GenerateTaskTitleResponse>(
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/tasks/generate-title`,
      { method: "POST", body: JSON.stringify(payload) }, 45_000
    ),

  createSubtask: (parentTaskId: string, payload: CreateSubtaskRequest) =>
    request<CreateSubtaskResponse>(`/api/v1/tasks/${encodeURIComponent(parentTaskId)}/subtasks`, { method: "POST", body: JSON.stringify(payload) }),

  decomposeTask: (taskId: string, payload: DecomposeTaskRequest) =>
    request<DecomposeTaskResponse>(`/api/v1/tasks/${encodeURIComponent(taskId)}/decompose`, { method: "POST", body: JSON.stringify(payload) }, 120_000),

  decomposeTasksBatch: (workspaceId: string, payload: DecomposeBatchRequest) =>
    request<DecomposeBatchResponse>(
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/tasks/decompose-batch`,
      { method: "POST", body: JSON.stringify(payload) }, 180_000
    ),

  updateTask: (taskId: string, payload: UpdateTaskRequest) =>
    request<TaskNode>(`/api/v1/tasks/${encodeURIComponent(taskId)}`, { method: "PATCH", body: JSON.stringify(payload) }),

  deleteTask: (taskId: string) =>
    request<void>(`/api/v1/tasks/${encodeURIComponent(taskId)}`, { method: "DELETE" }),

  listEdges: async (workspaceId: string): Promise<TaskEdge[]> => {
    const res = await request<TaskEdge[] | { edges: TaskEdge[] }>(`/api/v1/workspaces/${encodeURIComponent(workspaceId)}/edges`);
    return unwrapArray<TaskEdge>(res, "edges");
  },

  createEdge: (workspaceId: string, payload: CreateEdgeRequest) =>
    request<TaskEdge>(`/api/v1/workspaces/${encodeURIComponent(workspaceId)}/edges`, { method: "POST", body: JSON.stringify(payload) }),

  deleteEdge: (edgeId: string) =>
    request<void>(`/api/v1/edges/${encodeURIComponent(edgeId)}`, { method: "DELETE" }),

  // Compiler & Workflow Runs
  compilePlan: (workspaceId: string, options: CompileOptions) =>
    request<CompiledPlan>(`/api/v1/workspaces/${encodeURIComponent(workspaceId)}/compile`, { method: "POST", body: JSON.stringify(options) }),

  startRun: (workspaceId: string, payload: StartRunRequest) =>
    request<WorkflowRunDetail | WorkflowRun>(`/api/v1/workspaces/${encodeURIComponent(workspaceId)}/runs`, { method: "POST", body: JSON.stringify(payload) }),

  listRuns: async (workspaceId: string): Promise<WorkflowRun[]> => {
    const res = await request<WorkflowRun[] | { runs: WorkflowRun[] }>(`/api/v1/workspaces/${encodeURIComponent(workspaceId)}/runs`);
    return unwrapArray<WorkflowRun>(res, "runs");
  },

  getRunDetail: async (runId: string): Promise<WorkflowRunDetail> => {
    const res = await request<WorkflowRunDetail | (WorkflowRun & { steps?: RunStep[] })>(`/api/v1/runs/${encodeURIComponent(runId)}`);
    if ("run" in res && res.run) { return { run: res.run, steps: res.steps ?? [] }; }
    const flat = res as WorkflowRun & { steps?: RunStep[] };
    return { run: flat, steps: flat.steps ?? [] };
  },

  pauseRun: (runId: string) =>
    request<WorkflowRun>(`/api/v1/runs/${encodeURIComponent(runId)}/pause`, { method: "POST" }),

  updateRunMode: (runId: string, payload: UpdateRunModeRequest) =>
    request<WorkflowRun>(`/api/v1/runs/${encodeURIComponent(runId)}/mode`, {
      method: "PATCH",
      body: JSON.stringify(payload),
    }),

  resumeRun: (runId: string) =>
    request<WorkflowRun>(`/api/v1/runs/${encodeURIComponent(runId)}/resume`, { method: "POST" }),

  cancelRun: (runId: string) =>
    request<WorkflowRun>(`/api/v1/runs/${encodeURIComponent(runId)}/cancel`, { method: "POST" }),

  recoverRun: (runId: string, options?: { force?: boolean }) =>
    request<Record<string, number>>(
      `/api/v1/runs/${encodeURIComponent(runId)}/recover`,
      options !== undefined ? { method: "POST", body: JSON.stringify({ force: Boolean(options.force) }) } : { method: "POST" }
    ),

  // Agents & Leases
  listAgents: async (workspaceId: string): Promise<AgentInfo[]> => {
    const res = await request<AgentInfo[] | { agents: AgentInfo[] }>(`/api/v1/workspaces/${encodeURIComponent(workspaceId)}/agents`);
    return unwrapArray<AgentInfo>(res, "agents");
  },

  listLeases: async (workspaceId: string): Promise<FileLease[]> => {
    const res = await request<FileLease[] | { leases: FileLease[] }>(`/api/v1/workspaces/${encodeURIComponent(workspaceId)}/leases`);
    return unwrapArray<FileLease>(res, "leases");
  },

  releaseLease: (leaseId: string) =>
    request<void>(`/api/v1/leases/${encodeURIComponent(leaseId)}`, { method: "DELETE" }),

  // Bounded Discussions
  listChannels: async (workspaceId: string): Promise<DiscussionChannel[]> => {
    const res = await request<DiscussionChannel[] | { channels: DiscussionChannel[] }>(`/api/v1/workspaces/${encodeURIComponent(workspaceId)}/channels`);
    return unwrapArray<DiscussionChannel>(res, "channels");
  },

  listChannelMessages: async (channelId: string): Promise<DiscussionMessage[]> => {
    const res = await request<DiscussionMessage[] | { messages: DiscussionMessage[] }>(`/api/v1/channels/${encodeURIComponent(channelId)}/messages`);
    return unwrapArray<DiscussionMessage>(res, "messages");
  },

  postChannelMessage: (channelId: string, payload: PostChannelMessageRequest) =>
    request<DiscussionMessage>(
      `/api/v1/channels/${encodeURIComponent(channelId)}/messages`,
      { method: "POST", body: JSON.stringify({ sender_type: "human_director", sender_name: "Human Director", ...payload }) }
    ),

  // Approvals
  listApprovals: async (workspaceId: string, params: { status?: ApprovalStatus } = {}): Promise<ApprovalRequest[]> => {
    const qs = params.status ? `?status=${encodeURIComponent(params.status)}` : "";
    const res = await request<ApprovalRequest[] | { approvals: ApprovalRequest[] }>(`/api/v1/workspaces/${encodeURIComponent(workspaceId)}/approvals${qs}`);
    return unwrapArray<ApprovalRequest>(res, "approvals");
  },

  resolveApproval: (approvalId: string, payload: ResolveApprovalRequest) =>
    request<ApprovalRequest>(
      `/api/v1/approvals/${encodeURIComponent(approvalId)}/resolve`,
      {
        method: "POST", body: JSON.stringify({...payload, decision_note: payload.decision_note ?? payload.human_note, human_note: payload.human_note ?? payload.decision_note }),
      }
    ),

  summarizeApproval: (approvalId: string, payload: SummarizeApprovalRequest = {}) =>
    request<SummarizeApprovalResponse>(`/api/v1/approvals/${encodeURIComponent(approvalId)}/summarize`, { method: "POST", body: JSON.stringify(payload) }),

  summarizePendingApprovals: (workspaceId: string, payload: SummarizePendingApprovalsRequest = {}) =>
    request<SummarizePendingApprovalsResponse>(
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/approvals/summarize-pending`,
      { method: "POST", body: JSON.stringify(payload) }
    ),

  // Connectors
  getConnectorsStatus: (workspaceId: string, params: { refresh?: boolean } = {}) => {
    const suffix = params.refresh ? "?refresh=true" : "";
    return request<ConnectorsStatusResponse>(`/api/v1/workspaces/${encodeURIComponent(workspaceId)}/connectors/status${suffix}`);
  },

  initConnectors: (workspaceId: string, payload: InitConnectorsRequest = {}) =>
    request<InitConnectorsResponse>(`/api/v1/workspaces/${encodeURIComponent(workspaceId)}/connectors/init`, { method: "POST", body: JSON.stringify(payload) }),

  listConnectorProfiles: async (workspaceId: string): Promise<ConnectorProfile[]> => {
    const res = await request<ConnectorProfile[] | { profiles: ConnectorProfile[] }>(`/api/v1/workspaces/${encodeURIComponent(workspaceId)}/connectors/profiles`);
    return unwrapArray<ConnectorProfile>(res, "profiles");
  },

  createConnectorProfile: (workspaceId: string, payload: CreateConnectorProfileRequest) =>
    request<ConnectorProfile>(`/api/v1/workspaces/${encodeURIComponent(workspaceId)}/connectors/profiles`, { method: "POST", body: JSON.stringify(payload) }),

  updateConnectorProfile: (profileId: string, payload: UpdateConnectorProfileRequest) =>
    request<ConnectorProfile>(`/api/v1/connectors/profiles/${encodeURIComponent(profileId)}`, { method: "PATCH", body: JSON.stringify(payload) }),

  deleteConnectorProfile: (profileId: string) =>
    request<void>(`/api/v1/connectors/profiles/${encodeURIComponent(profileId)}`, { method: "DELETE" }),

  // Audit Replay
  listAuditEvents: async (
    workspaceId: string, params: { run_id?: string; after_seq?: number; limit?: number; event_type?: string; latest?: boolean; } = {}
  ): Promise<AuditEvent[]> => {
    const qs = new URLSearchParams();
    if (params.run_id) qs.set("run_id", params.run_id);
    if (params.after_seq !== undefined) qs.set("after_seq", String(params.after_seq));
    if (params.limit !== undefined) qs.set("limit", String(params.limit));
    if (params.event_type) qs.set("event_type", params.event_type);
    if (params.latest) qs.set("latest", "true");
    const suffix = qs.toString() ? `?${qs.toString()}` : "";
    const res = await request<AuditEvent[] | { events: AuditEvent[] }>(`/api/v1/workspaces/${encodeURIComponent(workspaceId)}/audit${suffix}`);
    return unwrapArray<AuditEvent>(res, "events");
  },

  // Telemetry & Dashboard
  getDashboard: (
    workspaceId: string, params: { range?: DashboardRange; date?: string; provider?: string; run_id?: string } = {}
  ) => {
    const qs = new URLSearchParams();
    if (params.range) qs.set("range", params.range);
    if (params.date) qs.set("date", params.date);
    if (params.provider) qs.set("provider", params.provider);
    if (params.run_id) qs.set("run_id", params.run_id);
    const suffix = qs.toString() ? `?${qs.toString()}` : "";
    return request<DashboardSnapshot>(`/api/v1/workspaces/${encodeURIComponent(workspaceId)}/dashboard${suffix}`);
  },

  listTelemetryUsage: async (
    workspaceId: string, params: { run_id?: string; task_id?: string; limit?: number } = {}
  ): Promise<LlmUsageRecord[]> => {
    const qs = new URLSearchParams();
    if (params.run_id) qs.set("run_id", params.run_id);
    if (params.task_id) qs.set("task_id", params.task_id);
    if (params.limit !== undefined) qs.set("limit", String(params.limit));
    const suffix = qs.toString() ? `?${qs.toString()}` : "";
    const res = await request<LlmUsageRecord[] | { records: LlmUsageRecord[] }>(`/api/v1/workspaces/${encodeURIComponent(workspaceId)}/telemetry/usage${suffix}`);
    return unwrapArray<LlmUsageRecord>(res, "records");
  },

  recordTelemetryUsage: (workspaceId: string, payload: Partial<LlmUsageRecord> & { model: string }) =>
    request<LlmUsageRecord>(`/api/v1/workspaces/${encodeURIComponent(workspaceId)}/telemetry/usage`, { method: "POST", body: JSON.stringify(payload) }),

  // Worktree Merge Conflicts
  listWorktreeConflicts: async (workspaceId: string, runId?: string): Promise<WorktreeMergeConflict[]> => {
    const qs = runId ? `?run_id=${encodeURIComponent(runId)}` : "";
    const res = await request<WorktreeMergeConflict[] | { conflicts: WorktreeMergeConflict[] }>(
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/worktree-conflicts${qs}`
    );
    return unwrapArray<WorktreeMergeConflict>(res, "conflicts");
  },

  retryWorktreeConflict: (conflictId: string, guidance?: string) =>
    request<WorktreeMergeConflict>(
      `/api/v1/worktree-conflicts/${encodeURIComponent(conflictId)}/retry`,
      { method: "POST", body: JSON.stringify(guidance ? { guidance } : {}) }
    ),
};
