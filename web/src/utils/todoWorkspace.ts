import type {
  AntigravityProjectInfo,
  BindTodoWorkspaceRequest,
  BindTodoWorkspaceResponse,
  IsolationMode,
  RunMode,
  TodoItemWithWorkspace,
  TodoWorkspaceBinding,
  TodoWorkspaceFilter,
  TodoWorkspaceFilterMode,
  Workspace,
  WorkspaceAntigravityBinding,
  WorkspaceProjectBindingStatus,
} from "../types";
import { formatWorkspacePathSummary, getWorkspaceAccent, type WorkspaceAccent } from "../state/workspaceSync";
import {
  ANTIGRAVITY_STANDALONE_PROJECT_ID,
  CODEX_PROJECT_ID_PREFIX,
  deriveWorkspaceAntigravityBinding,
  deriveWorkspaceNameFromPath,
  findWorkspaceByWorkingPath,
  isCodexProjectId,
  isStandaloneAntigravityProjectId,
  normalizeWorkingPath,
  workingPathKey,
  type DerivedWorkspaceAntigravityBinding,
} from "./workspacePath";

export const UNBOUND_TODO_GROUP_KEY = "__unbound__";

export type TodoWorkspaceSelectionMode = "workspace" | "path" | "unbound";

export interface TodoWorkspaceSelectionValue {
  mode: TodoWorkspaceSelectionMode;
  workspaceId?: string | null;
  workingPath?: string;
  workspaceName?: string;
  defaultIsolation?: IsolationMode;
  defaultRunMode?: RunMode;
  antigravityProjectId?: string | null;
}

export interface TodoWorkspaceGroupCounts {
  total: number;
  /** Pending execution (`pending` + `queued`) */
  pending: number;
  /** Strictly `pending` status */
  pendingOnly: number;
  /** Strictly `queued` status */
  queued: number;
  /** Currently executing (`running`) */
  running: number;
  /** Completed (`completed`) */
  completed: number;
  /** Failed (`failed`) */
  failed: number;
  /** Cancelled (`cancelled`) */
  cancelled: number;
}

export interface TodoWorkspaceBindingContext {
  workspaces?: readonly Workspace[];
  projects?: readonly AntigravityProjectInfo[];
  hostProjectId?: string | null;
  hostWorkspaceRoot?: string | null;
  workspaceBindingsById?: Readonly<Record<string, WorkspaceAntigravityBinding>>;
  activeWorkspaceId?: string | null;
}

export interface TodoWorkspaceBindingView {
  isBound: boolean;
  workspaceId: string | null;
  workspace: Workspace | null;
  workspaceName: string;
  rootPath: string | null;
  normalizedRootPath: string | null;
  pathSummary: string | null;
  accent: WorkspaceAccent | null;
  isActiveWorkspace: boolean;
  projectBindingStatus: WorkspaceProjectBindingStatus;
  antigravityProjectId: string | null;
  matchedProject: AntigravityProjectInfo | null;
  matchedProjects: AntigravityProjectInfo[];
  statusLabelZh: string;
  statusLabelEn: string;
  warningZh: string | null;
  warningEn: string | null;
  hasWarning: boolean;
}

export interface TodoWorkspaceGroup {
  key: string;
  workspaceId: string | null;
  isUnbound: boolean;
  workspace: Workspace | null;
  workspaceName: string;
  normalizedRootPath: string | null;
  pathSummary: string | null;
  accent: WorkspaceAccent | null;
  bindingView: TodoWorkspaceBindingView;
  todos: TodoItemWithWorkspace[];
  counts: TodoWorkspaceGroupCounts;
}

export interface GroupTodosByWorkspaceOptions extends TodoWorkspaceBindingContext {
  includeEmptyWorkspaces?: boolean;
  includeEmptyUnbound?: boolean;
}

export interface TodoWorkspacePathPreview {
  normalizedPath: string;
  pathKey: string;
  derivedName: string;
  existingWorkspace: Workspace | null;
  binding: DerivedWorkspaceAntigravityBinding | null;
}

export interface ApplyBindTodoWorkspaceLocallyOptions {
  projects?: readonly AntigravityProjectInfo[];
  hostProjectId?: string | null;
  hostWorkspaceRoot?: string | null;
  nowIso?: string;
  createWorkspaceId?: () => string;
}

export interface ApplyBindTodoWorkspaceLocallyResult {
  todos: TodoItemWithWorkspace[];
  workspaces: Workspace[];
  response: BindTodoWorkspaceResponse;
}

function normalizeProjectIdInput(raw?: string | null): string | null {
  const trimmed = raw?.trim() || "";
  if (!trimmed) return null;
  return isStandaloneAntigravityProjectId(trimmed) ? ANTIGRAVITY_STANDALONE_PROJECT_ID : trimmed;
}

/**
 * Extracts the canonical bound workspace ID from a todo item (preferring direct `workspace_id`,
 * then falling back to embedded `workspace_binding.workspace_id` or `workspace.id`).
 */
export function resolveTodoWorkspaceId(
  todo: Pick<TodoItemWithWorkspace, "workspace_id" | "workspace" | "workspace_binding"> | null | undefined
): string | null {
  if (!todo) return null;
  const direct = todo.workspace_id?.trim();
  if (direct) return direct;
  const fromBinding = todo.workspace_binding?.workspace_id?.trim();
  if (fromBinding) return fromBinding;
  const fromWorkspace = todo.workspace?.id?.trim();
  if (fromWorkspace) return fromWorkspace;
  return null;
}

/**
 * Aggregates status counts for a list of todos, matching the headline pending/running/completed
 * breakdown while preserving exact per-status numbers.
 */
export function countTodosByStatus(
  todos: ReadonlyArray<Pick<TodoItemWithWorkspace, "status">>
): TodoWorkspaceGroupCounts {
  let pendingOnly = 0;
  let queued = 0;
  let running = 0;
  let completed = 0;
  let failed = 0;
  let cancelled = 0;

  for (const todo of todos) {
    switch (todo.status) {
      case "pending":
        pendingOnly += 1;
        break;
      case "queued":
        queued += 1;
        break;
      case "running":
        running += 1;
        break;
      case "completed":
        completed += 1;
        break;
      case "failed":
        failed += 1;
        break;
      case "cancelled":
        cancelled += 1;
        break;
    }
  }

  return {
    total: todos.length,
    pending: pendingOnly + queued,
    pendingOnly,
    queued,
    running,
    completed,
    failed,
    cancelled,
  };
}

/**
 * Filters todos by workspace scope:
 * - `"all"`: returns all todos.
 * - `"active_workspace"`: returns todos bound to `options.activeWorkspaceId` (or `filter.workspaceId` fallback).
 * - `"workspace"`: returns todos bound to `filter.workspaceId` (or `options.workspaceId`).
 * - `"unbound"`: returns todos with no bound workspace.
 */
export function filterTodosByWorkspaceScope<
  T extends Pick<TodoItemWithWorkspace, "workspace_id" | "workspace" | "workspace_binding">,
>(
  todos: readonly T[],
  filter: TodoWorkspaceFilter | TodoWorkspaceFilterMode,
  options: { activeWorkspaceId?: string | null; workspaceId?: string | null } = {}
): T[] {
  const mode: TodoWorkspaceFilterMode = typeof filter === "string" ? filter : filter.mode;
  const filterWsId = typeof filter === "string" ? null : filter.workspaceId ?? null;

  if (mode === "all") {
    return todos.slice();
  }

  if (mode === "unbound") {
    return todos.filter((todo) => resolveTodoWorkspaceId(todo) === null);
  }

  if (mode === "active_workspace") {
    const targetId = options.activeWorkspaceId?.trim() || filterWsId?.trim() || "";
    if (!targetId) return [];
    return todos.filter((todo) => resolveTodoWorkspaceId(todo) === targetId);
  }

  const targetId = filterWsId?.trim() || options.workspaceId?.trim() || "";
  if (!targetId) return [];
  return todos.filter((todo) => resolveTodoWorkspaceId(todo) === targetId);
}

/**
 * Builds a canonical `TodoWorkspaceBinding` payload from a `Workspace` and optional discovered
 * Antigravity/Codex projects & host session metadata.
 */
export function buildTodoWorkspaceBinding(
  workspace: Workspace,
  options: {
    projects?: readonly AntigravityProjectInfo[];
    hostProjectId?: string | null;
    hostWorkspaceRoot?: string | null;
  } = {}
): TodoWorkspaceBinding {
  const normalizedRootPath = normalizeWorkingPath(workspace.root_path) || workspace.root_path;
  const derived = deriveWorkspaceAntigravityBinding(
    workspace,
    options.projects ?? [],
    options.hostProjectId ?? null,
    options.hostWorkspaceRoot ?? null
  );

  return {
    workspace_id: workspace.id,
    workspace_name: workspace.name,
    root_path: workspace.root_path,
    normalized_root_path: derived.normalizedRootPath || normalizedRootPath,
    default_isolation: workspace.default_isolation,
    default_run_mode: workspace.default_run_mode,
    antigravity_project_id: workspace.antigravity_project_id ?? null,
    host_antigravity_project_id: derived.hostProjectId,
    host_workspace_root: derived.hostWorkspaceRoot,
    matched_project_id: derived.matchedProject?.id ?? null,
    matched_project_name: derived.matchedProject?.name ?? null,
    project_binding_status: derived.status,
    project_binding_warning: derived.warningEn,
  };
}

function buildStatusLabelsFromBackend(
  status: WorkspaceProjectBindingStatus,
  antigravityProjectId: string | null,
  matchedProjectName?: string | null
): { labelZh: string; labelEn: string } {
  if (status === "bound") {
    if (antigravityProjectId && isStandaloneAntigravityProjectId(antigravityProjectId)) {
      return {
        labelZh: "独立工作区会话 (outside-of-project)",
        labelEn: "Standalone (outside-of-project)",
      };
    }
    if (antigravityProjectId && isCodexProjectId(antigravityProjectId)) {
      const display = matchedProjectName || antigravityProjectId.slice(CODEX_PROJECT_ID_PREFIX.length);
      return {
        labelZh: `已绑定 Codex: ${display}`,
        labelEn: `Bound (Codex): ${display}`,
      };
    }
    const display = matchedProjectName || antigravityProjectId || "Project";
    return {
      labelZh: `已绑定 ${display}`,
      labelEn: `Bound: ${display}`,
    };
  }
  if (status === "host_matched") {
    return { labelZh: "宿主会话一致", labelEn: "Host Matched" };
  }
  if (status === "mismatch") {
    return { labelZh: "项目路径失配", labelEn: "Project Mismatch" };
  }
  return { labelZh: "未绑定项目", labelEn: "Unbound" };
}

/**
 * Resolves a comprehensive, bilingual workspace-binding view for a todo item by synthesizing:
 * 1. Backend `todo.workspace_binding` & `workspaceBindingsById` metadata,
 * 2. Live `workspaces` catalog (accent color, normalized path, path summary),
 * 3. Locally discovered Antigravity / Codex projects via `deriveWorkspaceAntigravityBinding`.
 */
export function resolveTodoWorkspaceBindingView(
  todo: Pick<TodoItemWithWorkspace, "workspace_id" | "workspace" | "workspace_binding"> | null | undefined,
  context: TodoWorkspaceBindingContext = {}
): TodoWorkspaceBindingView {
  const workspaceId = resolveTodoWorkspaceId(todo);
  if (!workspaceId) {
    return {
      isBound: false,
      workspaceId: null,
      workspace: null,
      workspaceName: "",
      rootPath: null,
      normalizedRootPath: null,
      pathSummary: null,
      accent: null,
      isActiveWorkspace: false,
      projectBindingStatus: "unbound",
      antigravityProjectId: null,
      matchedProject: null,
      matchedProjects: [],
      statusLabelZh: "未绑定（全局事件）",
      statusLabelEn: "Unbound (Global Event)",
      warningZh: null,
      warningEn: null,
      hasWarning: false,
    };
  }

  const workspaces = context.workspaces ?? [];
  const projects = context.projects ?? [];
  const serverWsBinding = context.workspaceBindingsById?.[workspaceId] ?? null;
  const todoBinding = todo?.workspace_binding ?? null;

  const matchedWorkspace = workspaces.find((ws) => ws.id === workspaceId) ?? todo?.workspace ?? null;
  const workspaceName =
    matchedWorkspace?.name ||
    todoBinding?.workspace_name ||
    serverWsBinding?.workspace_name ||
    workspaceId;

  const rawRootPath =
    matchedWorkspace?.root_path ||
    todoBinding?.root_path ||
    todoBinding?.normalized_root_path ||
    serverWsBinding?.normalized_root_path ||
    "";
  const normalizedRootPath =
    normalizeWorkingPath(rawRootPath) ||
    todoBinding?.normalized_root_path ||
    serverWsBinding?.normalized_root_path ||
    "";
  const pathSummary = normalizedRootPath ? formatWorkspacePathSummary(normalizedRootPath) : null;

  const antigravityProjectId =
    matchedWorkspace?.antigravity_project_id ??
    todoBinding?.antigravity_project_id ??
    serverWsBinding?.antigravity_project_id ??
    null;

  const effectiveHostProjectId =
    context.hostProjectId ??
    todoBinding?.host_antigravity_project_id ??
    serverWsBinding?.host_antigravity_project_id ??
    null;
  const effectiveHostRoot =
    context.hostWorkspaceRoot ??
    todoBinding?.host_workspace_root ??
    serverWsBinding?.host_workspace_root ??
    null;

  const derived = deriveWorkspaceAntigravityBinding(
    {
      name: workspaceName,
      root_path: normalizedRootPath || rawRootPath || ".",
      antigravity_project_id: antigravityProjectId,
    },
    projects,
    effectiveHostProjectId,
    effectiveHostRoot
  );

  const backendStatus = todoBinding?.project_binding_status ?? serverWsBinding?.status ?? null;
  const backendWarning = todoBinding?.project_binding_warning?.trim() || serverWsBinding?.warning?.trim() || null;

  let projectBindingStatus: WorkspaceProjectBindingStatus = derived.status;
  let statusLabelZh = derived.labelZh;
  let statusLabelEn = derived.labelEn;
  let warningZh = derived.warningZh;
  let warningEn = derived.warningEn;

  const hasLocalDiscoveryContext =
    projects.length > 0 || Boolean(effectiveHostProjectId) || Boolean(effectiveHostRoot);

  // Preserve backend mismatch warnings even before local project discovery completes,
  // or when backend has richer host/project mismatch evidence than local state.
  if (backendStatus === "mismatch" && projectBindingStatus !== "mismatch") {
    if (!hasLocalDiscoveryContext || (!antigravityProjectId && !derived.matchedProject)) {
      projectBindingStatus = "mismatch";
      const labels = buildStatusLabelsFromBackend("mismatch", antigravityProjectId, todoBinding?.matched_project_name);
      statusLabelZh = labels.labelZh;
      statusLabelEn = labels.labelEn;
    }
  } else if (!hasLocalDiscoveryContext && backendStatus && backendStatus !== "unbound") {
    projectBindingStatus = backendStatus;
    const labels = buildStatusLabelsFromBackend(
      backendStatus,
      antigravityProjectId,
      todoBinding?.matched_project_name ?? serverWsBinding?.matched_project_name
    );
    statusLabelZh = labels.labelZh;
    statusLabelEn = labels.labelEn;
  }

  if (projectBindingStatus === "mismatch") {
    if (!warningEn && backendWarning) {
      warningEn = backendWarning;
    }
    if (!warningZh && backendWarning) {
      warningZh = `工作区「${workspaceName}」存在对话项目绑定告警：${backendWarning}`;
    }
    if (!warningEn) {
      warningEn = `Workspace "${workspaceName}" has a mismatched Antigravity / Codex project binding.`;
    }
    if (!warningZh) {
      warningZh = `工作区「${workspaceName}」的 Antigravity / Codex 对话项目绑定存在路径失配。`;
    }
  } else if (backendWarning && !warningEn && !hasLocalDiscoveryContext) {
    warningEn = backendWarning;
    warningZh = `工作区「${workspaceName}」存在对话项目绑定提示：${backendWarning}`;
  }

  const matchedProject: AntigravityProjectInfo | null =
    derived.matchedProject ??
    (todoBinding?.matched_project_id
      ? {
          id: todoBinding.matched_project_id,
          name: todoBinding.matched_project_name || todoBinding.matched_project_id,
          workspace_paths: normalizedRootPath ? [normalizedRootPath] : [],
          provider: isCodexProjectId(todoBinding.matched_project_id) ? "codex" : "antigravity",
        }
      : serverWsBinding?.matched_project_id
      ? {
          id: serverWsBinding.matched_project_id,
          name: serverWsBinding.matched_project_name || serverWsBinding.matched_project_id,
          workspace_paths: normalizedRootPath ? [normalizedRootPath] : [],
          provider: isCodexProjectId(serverWsBinding.matched_project_id) ? "codex" : "antigravity",
        }
      : null);

  return {
    isBound: true,
    workspaceId,
    workspace: matchedWorkspace,
    workspaceName,
    rootPath: rawRootPath || null,
    normalizedRootPath: normalizedRootPath || null,
    pathSummary,
    accent: getWorkspaceAccent(workspaceId),
    isActiveWorkspace: Boolean(context.activeWorkspaceId && context.activeWorkspaceId === workspaceId),
    projectBindingStatus,
    antigravityProjectId,
    matchedProject,
    matchedProjects: derived.matchedProjects,
    statusLabelZh,
    statusLabelEn,
    warningZh,
    warningEn,
    hasWarning: projectBindingStatus === "mismatch" || Boolean(warningZh || warningEn),
  };
}

/**
 * Groups todos by bound workspace and an unbound bucket, aggregating pending/running/completed
 * counts and resolving workspace accent, path summary, and Antigravity/Codex binding status.
 */
export function groupTodosByWorkspace(
  todos: readonly TodoItemWithWorkspace[],
  workspaces: readonly Workspace[],
  options: GroupTodosByWorkspaceOptions = {}
): TodoWorkspaceGroup[] {
  const byWorkspaceId = new Map<string, TodoItemWithWorkspace[]>();
  const unboundTodos: TodoItemWithWorkspace[] = [];

  for (const todo of todos) {
    const wsId = resolveTodoWorkspaceId(todo);
    if (!wsId) {
      unboundTodos.push(todo);
    } else {
      const bucket = byWorkspaceId.get(wsId);
      if (bucket) bucket.push(todo);
      else byWorkspaceId.set(wsId, [todo]);
    }
  }

  const orderedWorkspaceIds: string[] = [];
  const seenWsIds = new Set<string>();

  for (const ws of workspaces) {
    if (options.includeEmptyWorkspaces || byWorkspaceId.has(ws.id)) {
      orderedWorkspaceIds.push(ws.id);
      seenWsIds.add(ws.id);
    }
  }

  // Include bound todos referencing a workspace not yet present in `workspaces`
  for (const wsId of byWorkspaceId.keys()) {
    if (!seenWsIds.has(wsId)) {
      orderedWorkspaceIds.push(wsId);
      seenWsIds.add(wsId);
    }
  }

  const wsIndexMap = new Map(workspaces.map((ws, idx) => [ws.id, idx]));

  const boundGroups: TodoWorkspaceGroup[] = orderedWorkspaceIds.map((wsId) => {
    const groupTodos = byWorkspaceId.get(wsId) ?? [];
    const sampleTodo = groupTodos[0];
    const ws = workspaces.find((item) => item.id === wsId) ?? sampleTodo?.workspace ?? null;
    const bindingView = resolveTodoWorkspaceBindingView(
      sampleTodo ?? { workspace_id: wsId, workspace: ws, workspace_binding: null },
      { ...options, workspaces }
    );
    return {
      key: wsId,
      workspaceId: wsId,
      isUnbound: false,
      workspace: ws,
      workspaceName: bindingView.workspaceName,
      normalizedRootPath: bindingView.normalizedRootPath,
      pathSummary: bindingView.pathSummary,
      accent: bindingView.accent,
      bindingView,
      todos: groupTodos,
      counts: countTodosByStatus(groupTodos),
    };
  });

  boundGroups.sort((a, b) => {
    const aActive = a.workspaceId === options.activeWorkspaceId ? 0 : 1;
    const bActive = b.workspaceId === options.activeWorkspaceId ? 0 : 1;
    if (aActive !== bActive) return aActive - bActive;

    const aNonEmpty = a.counts.total > 0 ? 0 : 1;
    const bNonEmpty = b.counts.total > 0 ? 0 : 1;
    if (aNonEmpty !== bNonEmpty) return aNonEmpty - bNonEmpty;

    const aIdx = a.workspaceId !== null ? (wsIndexMap.get(a.workspaceId) ?? Number.MAX_SAFE_INTEGER) : Number.MAX_SAFE_INTEGER;
    const bIdx = b.workspaceId !== null ? (wsIndexMap.get(b.workspaceId) ?? Number.MAX_SAFE_INTEGER) : Number.MAX_SAFE_INTEGER;
    if (aIdx !== bIdx) return aIdx - bIdx;

    return a.workspaceName.localeCompare(b.workspaceName);
  });

  const groups: TodoWorkspaceGroup[] = [...boundGroups];

  if (unboundTodos.length > 0 || options.includeEmptyUnbound) {
    const unboundView = resolveTodoWorkspaceBindingView(
      { workspace_id: null, workspace: null, workspace_binding: null },
      { ...options, workspaces }
    );
    groups.push({
      key: UNBOUND_TODO_GROUP_KEY,
      workspaceId: null,
      isUnbound: true,
      workspace: null,
      workspaceName: unboundView.statusLabelEn,
      normalizedRootPath: null,
      pathSummary: null,
      accent: null,
      bindingView: unboundView,
      todos: unboundTodos,
      counts: countTodosByStatus(unboundTodos),
    });
  }

  return groups;
}

/**
 * Computes a live preview for a working path typed or picked in `TodoWorkspaceSelector` /
 * `TodoWorkspaceBindModal`, resolving whether it matches an existing workspace or will create one.
 */
export function resolveTodoWorkspacePathPreview(
  rawPath: string,
  workspaces: readonly Workspace[],
  options: {
    workspaceName?: string;
    antigravityProjectId?: string | null;
    projects?: readonly AntigravityProjectInfo[];
    hostProjectId?: string | null;
    hostWorkspaceRoot?: string | null;
  } = {}
): TodoWorkspacePathPreview {
  const normalizedPath = normalizeWorkingPath(rawPath);
  const pathKey = normalizedPath ? workingPathKey(normalizedPath) : "";
  const existingWorkspace = normalizedPath ? findWorkspaceByWorkingPath(workspaces, normalizedPath) ?? null : null;
  const derivedName = normalizedPath ? deriveWorkspaceNameFromPath(normalizedPath) : "";

  if (!normalizedPath) {
    return {
      normalizedPath: "",
      pathKey: "",
      derivedName: "",
      existingWorkspace: null,
      binding: null,
    };
  }

  const effectiveName = existingWorkspace?.name || options.workspaceName?.trim() || derivedName || "workspace";
  const effectiveProjectId =
    normalizeProjectIdInput(options.antigravityProjectId) ?? existingWorkspace?.antigravity_project_id ?? null;

  const binding = deriveWorkspaceAntigravityBinding(
    {
      name: effectiveName,
      root_path: normalizedPath,
      antigravity_project_id: effectiveProjectId,
    },
    options.projects ?? [],
    options.hostProjectId ?? null,
    options.hostWorkspaceRoot ?? null
  );

  return {
    normalizedPath,
    pathKey,
    derivedName,
    existingWorkspace,
    binding,
  };
}

/**
 * Converts a UI `TodoWorkspaceSelectionValue` into REST payload fields shared by
 * `CreateTodoRequest`, `UpdateTodoRequest`, and `BindTodoWorkspaceRequest`.
 */
export function todoWorkspaceSelectionToRequest(
  selection: TodoWorkspaceSelectionValue
): BindTodoWorkspaceRequest {
  if (selection.mode === "unbound") {
    return { workspace_id: null };
  }
  if (selection.mode === "path") {
    const normalized = normalizeWorkingPath(selection.workingPath ?? "");
    const projectId = normalizeProjectIdInput(selection.antigravityProjectId);
    return {
      working_path: normalized || (selection.workingPath ?? "").trim(),
      ...(selection.workspaceName?.trim() ? { workspace_name: selection.workspaceName.trim() } : {}),
      ...(selection.defaultIsolation ? { default_isolation: selection.defaultIsolation } : {}),
      ...(selection.defaultRunMode ? { default_run_mode: selection.defaultRunMode } : {}),
      ...(selection.antigravityProjectId !== undefined ? { antigravity_project_id: projectId } : {}),
    };
  }
  const wsId = selection.workspaceId?.trim() || null;
  return { workspace_id: wsId };
}

/**
 * Initializes a `TodoWorkspaceSelectionValue` from an existing todo item (or an optional fallback workspace).
 */
export function todoToWorkspaceSelection(
  todo: Pick<TodoItemWithWorkspace, "workspace_id" | "workspace" | "workspace_binding"> | null | undefined,
  fallbackWorkspaceId?: string | null
): TodoWorkspaceSelectionValue {
  const boundId = resolveTodoWorkspaceId(todo);
  if (boundId) {
    return {
      mode: "workspace",
      workspaceId: boundId,
      workingPath: todo?.workspace_binding?.normalized_root_path ?? todo?.workspace?.root_path ?? "",
      workspaceName: todo?.workspace_binding?.workspace_name ?? todo?.workspace?.name ?? "",
      antigravityProjectId: todo?.workspace_binding?.antigravity_project_id ?? todo?.workspace?.antigravity_project_id ?? null,
    };
  }
  if (!todo && fallbackWorkspaceId?.trim()) {
    return {
      mode: "workspace",
      workspaceId: fallbackWorkspaceId.trim(),
    };
  }
  return {
    mode: "unbound",
    workspaceId: null,
  };
}

function defaultWorkspaceIdFactory(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return `ws-${crypto.randomUUID().slice(0, 8)}`;
  }
  return `ws-${Math.random().toString(36).slice(2, 10)}`;
}

/**
 * Pure local/demo-mode state transition for `POST /api/v1/todos/:todoId/bind-workspace`.
 * Handles:
 * 1. Binding by `working_path` (reusing matching workspace via `findWorkspaceByWorkingPath` or auto-creating one),
 * 2. Binding by existing `workspace_id`,
 * 3. Unbinding (`workspace_id: null` with no `working_path`).
 */
export function applyBindTodoWorkspaceLocally(
  todos: readonly TodoItemWithWorkspace[],
  workspaces: readonly Workspace[],
  todoId: string,
  req: BindTodoWorkspaceRequest,
  options: ApplyBindTodoWorkspaceLocallyOptions = {}
): ApplyBindTodoWorkspaceLocallyResult {
  const targetTodo = todos.find((item) => item.id === todoId);
  if (!targetTodo) {
    throw new Error(`Todo '${todoId}' not found`);
  }

  const nowIso = options.nowIso ?? new Date().toISOString();
  const normalizedProjectId = normalizeProjectIdInput(req.antigravity_project_id);
  const rawWorkingPath = req.working_path?.trim() ?? "";

  let nextWorkspaces = workspaces.slice();
  let resolvedWorkspace: Workspace | null = null;
  let workspaceCreated = false;
  let normalizedRootPath: string | null = null;

  if (rawWorkingPath) {
    const normalized = normalizeWorkingPath(rawWorkingPath);
    if (!normalized) {
      throw new Error("Working path must not be empty");
    }
    normalizedRootPath = normalized;
    const existing = findWorkspaceByWorkingPath(nextWorkspaces, normalized);
    if (existing) {
      if (!existing.antigravity_project_id && normalizedProjectId) {
        resolvedWorkspace = { ...existing, antigravity_project_id: normalizedProjectId, updated_at: nowIso };
        nextWorkspaces = nextWorkspaces.map((ws) => (ws.id === existing.id ? resolvedWorkspace! : ws));
      } else {
        resolvedWorkspace = existing;
      }
      normalizedRootPath = normalizeWorkingPath(resolvedWorkspace.root_path) || normalized;
    } else {
      const wsId = (options.createWorkspaceId ?? defaultWorkspaceIdFactory)();
      resolvedWorkspace = {
        id: wsId,
        name: req.workspace_name?.trim() || deriveWorkspaceNameFromPath(normalized),
        root_path: normalized,
        description: null,
        default_isolation: req.default_isolation ?? "git_worktree",
        default_run_mode: req.default_run_mode ?? "default",
        antigravity_project_id: normalizedProjectId,
        created_at: nowIso,
        updated_at: nowIso,
      };
      nextWorkspaces = [...nextWorkspaces, resolvedWorkspace];
      workspaceCreated = true;
    }
  } else if (req.workspace_id && req.workspace_id.trim()) {
    const targetWsId = req.workspace_id.trim();
    const found = nextWorkspaces.find((ws) => ws.id === targetWsId);
    if (!found) {
      throw new Error(`Workspace '${targetWsId}' not found`);
    }
    resolvedWorkspace = found;
    normalizedRootPath = normalizeWorkingPath(found.root_path) || found.root_path;
  }

  const workspaceBinding: TodoWorkspaceBinding | null = resolvedWorkspace
    ? buildTodoWorkspaceBinding(resolvedWorkspace, {
        projects: options.projects,
        hostProjectId: options.hostProjectId,
        hostWorkspaceRoot: options.hostWorkspaceRoot,
      })
    : null;

  const updatedTodo: TodoItemWithWorkspace = {
    ...targetTodo,
    workspace_id: resolvedWorkspace ? resolvedWorkspace.id : null,
    workspace: resolvedWorkspace,
    workspace_binding: workspaceBinding,
    updated_at: nowIso,
  };

  const nextTodos = todos.map((item) => (item.id === todoId ? updatedTodo : item));

  return {
    todos: nextTodos,
    workspaces: nextWorkspaces,
    response: {
      todo: updatedTodo,
      workspace: resolvedWorkspace,
      workspace_binding: workspaceBinding,
      workspace_created: workspaceCreated,
      normalized_root_path: normalizedRootPath,
    },
  };
}
