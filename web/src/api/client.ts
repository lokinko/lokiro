import type {
  AgentInfo,
  ApprovalRequest,
  AuditEvent,
  CompileOptions,
  CompiledPlan,
  ConnectorsStatusResponse,
  ContextPatchProposal,
  CreateContextDocRequest,
  CreateEdgeRequest,
  CreateTaskRequest,
  CreateWorkspaceRequest,
  DiscussionChannel,
  DiscussionMessage,
  FileLease,
  HealthResponse,
  InitConnectorsRequest,
  InitConnectorsResponse,
  MasterContextDoc,
  MasterContextRevision,
  PostChannelMessageRequest,
  ResolveApprovalRequest,
  ResolvePatchProposalRequest,
  RunStep,
  StartRunRequest,
  TaskEdge,
  TaskNode,
  UpdateContextDocRequest,
  UpdateTaskRequest,
  WorkflowRun,
  WorkflowRunDetail,
  Workspace,
  WorkspaceContextResponse,
} from "../types";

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

async function request<T>(
  path: string,
  init: RequestInit = {},
  timeoutMs = DEFAULT_TIMEOUT_MS
): Promise<T> {
  const controller = new AbortController();
  const timer = window.setTimeout(() => controller.abort(), timeoutMs);

  try {
    const res = await fetch(path, {
      ...init,
      signal: controller.signal,
      headers: {
        "Content-Type": "application/json",
        Accept: "application/json",
        ...(init.headers ?? {}),
      },
    });

    if (res.status === 204) {
      return undefined as T;
    }

    const contentType = res.headers.get("content-type") ?? "";
    const isJson = contentType.includes("application/json");
    const body = isJson ? await res.json().catch(() => null) : await res.text().catch(() => "");

    if (!res.ok) {
      const errObj = typeof body === "object" && body !== null ? (body as Record<string, unknown>) : null;
      const msg =
        (errObj?.error as string | undefined) ??
        (errObj?.message as string | undefined) ??
        (typeof body === "string" && body.trim() ? body : `HTTP ${res.status} ${res.statusText}`);
      throw new ApiError(msg, res.status, errObj?.code as string | undefined, body);
    }

    return body as T;
  } catch (err) {
    if (err instanceof ApiError) {
      throw err;
    }
    if (err instanceof DOMException && err.name === "AbortError") {
      throw new ApiError("Request timed out connecting to Lokiro server", 0, "TIMEOUT");
    }
    throw new ApiError(
      err instanceof Error ? err.message : "Network error connecting to Lokiro server",
      0,
      "NETWORK_ERROR"
    );
  } finally {
    window.clearTimeout(timer);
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

export const lokiroApi = {
  // Health
  health: () => request<HealthResponse>("/health", { method: "GET" }, 3500),

  // Workspaces
  listWorkspaces: async (): Promise<Workspace[]> => {
    const res = await request<Workspace[] | { workspaces: Workspace[] }>("/api/v1/workspaces");
    return unwrapArray<Workspace>(res, "workspaces");
  },

  createWorkspace: (payload: CreateWorkspaceRequest) =>
    request<Workspace>("/api/v1/workspaces", {
      method: "POST",
      body: JSON.stringify(payload),
    }),

  getWorkspace: (id: string) =>
    request<Workspace>(`/api/v1/workspaces/${encodeURIComponent(id)}`),

  // Master Context
  getContext: async (workspaceId: string): Promise<WorkspaceContextResponse> => {
    const res = await request<WorkspaceContextResponse | MasterContextDoc[]>(
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/context`
    );
    if (Array.isArray(res)) {
      return { docs: res, proposals: [] };
    }
    return {
      docs: res.docs ?? [],
      proposals: res.proposals ?? [],
    };
  },

  createContextDoc: (workspaceId: string, payload: CreateContextDocRequest) =>
    request<MasterContextDoc>(
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/context/docs`,
      {
        method: "POST",
        body: JSON.stringify(payload),
      }
    ),

  getContextDoc: (docId: string) =>
    request<MasterContextDoc>(`/api/v1/context/docs/${encodeURIComponent(docId)}`),

  updateContextDoc: (docId: string, payload: UpdateContextDocRequest) =>
    request<MasterContextDoc>(`/api/v1/context/docs/${encodeURIComponent(docId)}`, {
      method: "PUT",
      body: JSON.stringify({
        ...payload,
        base_version: payload.base_version ?? payload.expected_version,
      }),
    }),

  getContextRevisions: async (docId: string): Promise<MasterContextRevision[]> => {
    const res = await request<MasterContextRevision[] | { revisions: MasterContextRevision[] }>(
      `/api/v1/context/docs/${encodeURIComponent(docId)}/revisions`
    );
    return unwrapArray<MasterContextRevision>(res, "revisions");
  },

  listContextProposals: async (workspaceId: string): Promise<ContextPatchProposal[]> => {
    const res = await request<ContextPatchProposal[] | { proposals: ContextPatchProposal[] }>(
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/context/proposals`
    );
    return unwrapArray<ContextPatchProposal>(res, "proposals");
  },

  resolveContextProposal: (proposalId: string, payload: ResolvePatchProposalRequest) =>
    request<ContextPatchProposal>(
      `/api/v1/context/proposals/${encodeURIComponent(proposalId)}/resolve`,
      {
        method: "POST",
        body: JSON.stringify(payload),
      }
    ),

  // Tasks & DAG Edges
  listTasks: async (workspaceId: string): Promise<TaskNode[]> => {
    const res = await request<TaskNode[] | { tasks: TaskNode[] }>(
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/tasks`
    );
    return unwrapArray<TaskNode>(res, "tasks");
  },

  createTask: (workspaceId: string, payload: CreateTaskRequest) =>
    request<TaskNode>(`/api/v1/workspaces/${encodeURIComponent(workspaceId)}/tasks`, {
      method: "POST",
      body: JSON.stringify(payload),
    }),

  updateTask: (taskId: string, payload: UpdateTaskRequest) =>
    request<TaskNode>(`/api/v1/tasks/${encodeURIComponent(taskId)}`, {
      method: "PATCH",
      body: JSON.stringify(payload),
    }),

  deleteTask: (taskId: string) =>
    request<void>(`/api/v1/tasks/${encodeURIComponent(taskId)}`, {
      method: "DELETE",
    }),

  listEdges: async (workspaceId: string): Promise<TaskEdge[]> => {
    const res = await request<TaskEdge[] | { edges: TaskEdge[] }>(
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/edges`
    );
    return unwrapArray<TaskEdge>(res, "edges");
  },

  createEdge: (workspaceId: string, payload: CreateEdgeRequest) =>
    request<TaskEdge>(`/api/v1/workspaces/${encodeURIComponent(workspaceId)}/edges`, {
      method: "POST",
      body: JSON.stringify(payload),
    }),

  deleteEdge: (edgeId: string) =>
    request<void>(`/api/v1/edges/${encodeURIComponent(edgeId)}`, {
      method: "DELETE",
    }),

  // Compiler & Workflow Runs
  compilePlan: (workspaceId: string, options: CompileOptions) =>
    request<CompiledPlan>(`/api/v1/workspaces/${encodeURIComponent(workspaceId)}/compile`, {
      method: "POST",
      body: JSON.stringify(options),
    }),

  startRun: (workspaceId: string, payload: StartRunRequest) =>
    request<WorkflowRunDetail | WorkflowRun>(
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/runs`,
      {
        method: "POST",
        body: JSON.stringify(payload),
      }
    ),

  listRuns: async (workspaceId: string): Promise<WorkflowRun[]> => {
    const res = await request<WorkflowRun[] | { runs: WorkflowRun[] }>(
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/runs`
    );
    return unwrapArray<WorkflowRun>(res, "runs");
  },

  getRunDetail: async (runId: string): Promise<WorkflowRunDetail> => {
    const res = await request<WorkflowRunDetail | (WorkflowRun & { steps?: RunStep[] })>(
      `/api/v1/runs/${encodeURIComponent(runId)}`
    );
    if ("run" in res && res.run) {
      return { run: res.run, steps: res.steps ?? [] };
    }
    const flat = res as WorkflowRun & { steps?: RunStep[] };
    return { run: flat, steps: flat.steps ?? [] };
  },

  pauseRun: (runId: string) =>
    request<WorkflowRun>(`/api/v1/runs/${encodeURIComponent(runId)}/pause`, {
      method: "POST",
    }),

  resumeRun: (runId: string) =>
    request<WorkflowRun>(`/api/v1/runs/${encodeURIComponent(runId)}/resume`, {
      method: "POST",
    }),

  cancelRun: (runId: string) =>
    request<WorkflowRun>(`/api/v1/runs/${encodeURIComponent(runId)}/cancel`, {
      method: "POST",
    }),

  // Agents & Leases
  listAgents: async (workspaceId: string): Promise<AgentInfo[]> => {
    const res = await request<AgentInfo[] | { agents: AgentInfo[] }>(
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/agents`
    );
    return unwrapArray<AgentInfo>(res, "agents");
  },

  listLeases: async (workspaceId: string): Promise<FileLease[]> => {
    const res = await request<FileLease[] | { leases: FileLease[] }>(
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/leases`
    );
    return unwrapArray<FileLease>(res, "leases");
  },

  releaseLease: (leaseId: string) =>
    request<void>(`/api/v1/leases/${encodeURIComponent(leaseId)}`, {
      method: "DELETE",
    }),

  // Bounded Discussions
  listChannels: async (workspaceId: string): Promise<DiscussionChannel[]> => {
    const res = await request<DiscussionChannel[] | { channels: DiscussionChannel[] }>(
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/channels`
    );
    return unwrapArray<DiscussionChannel>(res, "channels");
  },

  listChannelMessages: async (channelId: string): Promise<DiscussionMessage[]> => {
    const res = await request<DiscussionMessage[] | { messages: DiscussionMessage[] }>(
      `/api/v1/channels/${encodeURIComponent(channelId)}/messages`
    );
    return unwrapArray<DiscussionMessage>(res, "messages");
  },

  postChannelMessage: (channelId: string, payload: PostChannelMessageRequest) =>
    request<DiscussionMessage>(
      `/api/v1/channels/${encodeURIComponent(channelId)}/messages`,
      {
        method: "POST",
        body: JSON.stringify({
          sender_type: "human_director",
          sender_name: "Human Director",
          ...payload,
        }),
      }
    ),

  // Approvals
  listApprovals: async (workspaceId: string): Promise<ApprovalRequest[]> => {
    const res = await request<ApprovalRequest[] | { approvals: ApprovalRequest[] }>(
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/approvals`
    );
    return unwrapArray<ApprovalRequest>(res, "approvals");
  },

  resolveApproval: (approvalId: string, payload: ResolveApprovalRequest) =>
    request<ApprovalRequest>(
      `/api/v1/approvals/${encodeURIComponent(approvalId)}/resolve`,
      {
        method: "POST",
        body: JSON.stringify({
          ...payload,
          decision_note: payload.decision_note ?? payload.human_note,
          human_note: payload.human_note ?? payload.decision_note,
        }),
      }
    ),

  // Connectors
  getConnectorsStatus: (workspaceId: string) =>
    request<ConnectorsStatusResponse>(
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/connectors/status`
    ),

  initConnectors: (workspaceId: string, payload: InitConnectorsRequest = {}) =>
    request<InitConnectorsResponse>(
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/connectors/init`,
      {
        method: "POST",
        body: JSON.stringify(payload),
      }
    ),

  // Audit Replay
  listAuditEvents: async (
    workspaceId: string,
    params: { run_id?: string; after_seq?: number; limit?: number; event_type?: string } = {}
  ): Promise<AuditEvent[]> => {
    const qs = new URLSearchParams();
    if (params.run_id) qs.set("run_id", params.run_id);
    if (params.after_seq !== undefined) qs.set("after_seq", String(params.after_seq));
    if (params.limit !== undefined) qs.set("limit", String(params.limit));
    if (params.event_type) qs.set("event_type", params.event_type);
    const suffix = qs.toString() ? `?${qs.toString()}` : "";
    const res = await request<AuditEvent[] | { events: AuditEvent[] }>(
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/audit${suffix}`
    );
    return unwrapArray<AuditEvent>(res, "events");
  },
};
