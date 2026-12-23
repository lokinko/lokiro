import type {
  AgentInfo, ApprovalRequest, AuditEvent, CompiledPlan, ConnectorsStatusResponse, ConsoleTab, ContextPatchProposal, DiscussionChannel, DiscussionMessage, FileLease, MasterContextDoc, MasterContextRevision, RunStep, TaskEdge, TaskNode, TaskScheduleConfig, WorkflowRun, WorktreeMergeConflict,
} from "../types";
import { normalizeConsoleTab } from "../utils/keyboardNav";

export const DEFAULT_MAX_CACHED_AUDIT_EVENTS = 500;
export const ACTIVE_WORKSPACE_STORAGE_KEY = "lokiro-active-workspace-id";
export const WORKSPACE_QUERY_PARAM = "workspace";
export const TAB_QUERY_PARAM = "tab";
export const TASK_QUERY_PARAM = "task";

export interface StorageLike { getItem(key: string): string | null; setItem(key: string, value: string): void; removeItem?(key: string): void; }

export interface WorkspaceAccent { key: "indigo" | "emerald" | "amber" | "rose" | "cyan" | "violet" | "teal" | "orange"; dotClass: string; barClass: string; softBgClass: string; textClass: string; borderClass: string; activeCardClass: string; avatarClass: string; }

export const WORKSPACE_ACCENTS: readonly WorkspaceAccent[] = [
  {
    key: "indigo", dotClass: "bg-indigo-500", barClass: "bg-indigo-500 dark:bg-indigo-400", softBgClass: "bg-indigo-500/10 dark:bg-indigo-500/15", textClass: "text-indigo-700 dark:text-indigo-300", borderClass: "border-indigo-300/70 dark:border-indigo-500/40",
    activeCardClass: "border-indigo-300/80 bg-indigo-50/70 dark:border-indigo-500/40 dark:bg-indigo-500/12", avatarClass: "bg-indigo-500/12 text-indigo-700 ring-indigo-500/30 dark:bg-indigo-500/20 dark:text-indigo-300 dark:ring-indigo-400/35",
  },
  {
    key: "emerald", dotClass: "bg-emerald-500", barClass: "bg-emerald-500 dark:bg-emerald-400", softBgClass: "bg-emerald-500/10 dark:bg-emerald-500/15", textClass: "text-emerald-700 dark:text-emerald-300", borderClass: "border-emerald-300/70 dark:border-emerald-500/40",
    activeCardClass: "border-emerald-300/80 bg-emerald-50/70 dark:border-emerald-500/40 dark:bg-emerald-500/12", avatarClass: "bg-emerald-500/12 text-emerald-700 ring-emerald-500/30 dark:bg-emerald-500/20 dark:text-emerald-300 dark:ring-emerald-400/35",
  },
  {
    key: "amber", dotClass: "bg-amber-500", barClass: "bg-amber-500 dark:bg-amber-400", softBgClass: "bg-amber-500/10 dark:bg-amber-500/15", textClass: "text-amber-700 dark:text-amber-300", borderClass: "border-amber-300/70 dark:border-amber-500/40",
    activeCardClass: "border-amber-300/80 bg-amber-50/70 dark:border-amber-500/40 dark:bg-amber-500/12", avatarClass: "bg-amber-500/12 text-amber-700 ring-amber-500/30 dark:bg-amber-500/20 dark:text-amber-300 dark:ring-amber-400/35",
  },
  {
    key: "cyan", dotClass: "bg-cyan-500", barClass: "bg-cyan-500 dark:bg-cyan-400", softBgClass: "bg-cyan-500/10 dark:bg-cyan-500/15", textClass: "text-cyan-700 dark:text-cyan-300", borderClass: "border-cyan-300/70 dark:border-cyan-500/40", activeCardClass: "border-cyan-300/80 bg-cyan-50/70 dark:border-cyan-500/40 dark:bg-cyan-500/12",
    avatarClass: "bg-cyan-500/12 text-cyan-700 ring-cyan-500/30 dark:bg-cyan-500/20 dark:text-cyan-300 dark:ring-cyan-400/35",
  },
  {
    key: "violet", dotClass: "bg-violet-500", barClass: "bg-violet-500 dark:bg-violet-400", softBgClass: "bg-violet-500/10 dark:bg-violet-500/15", textClass: "text-violet-700 dark:text-violet-300", borderClass: "border-violet-300/70 dark:border-violet-500/40",
    activeCardClass: "border-violet-300/80 bg-violet-50/70 dark:border-violet-500/40 dark:bg-violet-500/12", avatarClass: "bg-violet-500/12 text-violet-700 ring-violet-500/30 dark:bg-violet-500/20 dark:text-violet-300 dark:ring-violet-400/35",
  },
  {
    key: "rose", dotClass: "bg-rose-500", barClass: "bg-rose-500 dark:bg-rose-400", softBgClass: "bg-rose-500/10 dark:bg-rose-500/15", textClass: "text-rose-700 dark:text-rose-300", borderClass: "border-rose-300/70 dark:border-rose-500/40", activeCardClass: "border-rose-300/80 bg-rose-50/70 dark:border-rose-500/40 dark:bg-rose-500/12",
    avatarClass: "bg-rose-500/12 text-rose-700 ring-rose-500/30 dark:bg-rose-500/20 dark:text-rose-300 dark:ring-rose-400/35",
  },
  {
    key: "teal", dotClass: "bg-teal-500", barClass: "bg-teal-500 dark:bg-teal-400", softBgClass: "bg-teal-500/10 dark:bg-teal-500/15", textClass: "text-teal-700 dark:text-teal-300", borderClass: "border-teal-300/70 dark:border-teal-500/40", activeCardClass: "border-teal-300/80 bg-teal-50/70 dark:border-teal-500/40 dark:bg-teal-500/12",
    avatarClass: "bg-teal-500/12 text-teal-700 ring-teal-500/30 dark:bg-teal-500/20 dark:text-teal-300 dark:ring-teal-400/35",
  },
  {
    key: "orange", dotClass: "bg-orange-500", barClass: "bg-orange-500 dark:bg-orange-400", softBgClass: "bg-orange-500/10 dark:bg-orange-500/15", textClass: "text-orange-700 dark:text-orange-300", borderClass: "border-orange-300/70 dark:border-orange-500/40",
    activeCardClass: "border-orange-300/80 bg-orange-50/70 dark:border-orange-500/40 dark:bg-orange-500/12", avatarClass: "bg-orange-500/12 text-orange-700 ring-orange-500/30 dark:bg-orange-500/20 dark:text-orange-300 dark:ring-orange-400/35",
  },
];

/**
 * Deterministic color accent derived from workspace ID so the same project space always gets
 * the same color badge across the space rail, toolbar context bar, and header selector.
 */
export function getWorkspaceAccent(workspaceId?: string | null): WorkspaceAccent {
  const seed = (workspaceId ?? "").trim();
  if (!seed) return WORKSPACE_ACCENTS[0];
  let hash = 2166136261;
  for (let i = 0; i < seed.length; i += 1) { hash ^= seed.charCodeAt(i); hash = Math.imul(hash, 16777619); }
  const index = (hash >>> 0) % WORKSPACE_ACCENTS.length;
  return WORKSPACE_ACCENTS[index];
}

/**
 * Returns a short 1-2 character label for compact collapsed workspace rail tiles.
 */
export function getWorkspaceInitials(name?: string | null): string {
  const trimmed = (name ?? "").trim();
  if (!trimmed) return "W";
  const parts = trimmed.split(/[\s\-_/]+/).filter(Boolean);
  if (parts.length >= 2) { return `${Array.from(parts[0])[0] ?? ""}${Array.from(parts[1])[0] ?? ""}`.toUpperCase(); }
  const chars = Array.from(trimmed);
  return chars.slice(0, 2).join("").toUpperCase();
}

/**
 * Formats a workspace `root_path` into a compact, readable summary (preserving trailing segments).
 */
export function formatWorkspacePathSummary(rootPath?: string | null, maxSegments = 2): string {
  const raw = (rootPath ?? "").trim();
  if (!raw) return ".";
  const normalized = raw.replace(/\\/g, "/");
  if (normalized === "/" || normalized === "." || normalized === "./") { return normalized; }
  const trimmed = normalized.replace(/\/+$/, "");
  if (/^[a-zA-Z]:$/.test(trimmed)) { return `${trimmed}/`; }
  const segments = trimmed.split("/").filter(Boolean);
  if (segments.length <= maxSegments) { return trimmed; }
  const tail = segments.slice(-Math.max(1, maxSegments)).join("/");
  return `…/${tail}`;
}

export function readWorkspaceIdFromSearch(search: string): string | null {
  if (!search) return null;
  try { const params = new URLSearchParams(search); const val = params.get(WORKSPACE_QUERY_PARAM)?.trim(); return val ? val : null; } catch { return null; }
}

export function readTabFromSearch(search: string): ConsoleTab | null {
  if (!search) return null;
  try { const params = new URLSearchParams(search); return normalizeConsoleTab(params.get(TAB_QUERY_PARAM)); } catch { return null; }
}

export function readTaskIdFromSearch(search: string): string | null {
  if (!search) return null;
  try { const params = new URLSearchParams(search); const val = params.get(TASK_QUERY_PARAM)?.trim(); return val ? val : null; } catch { return null; }
}

function getDefaultStorage(): StorageLike | null { if (typeof window === "undefined") return null; try { return window.localStorage; } catch { return null; } }

export function readPersistedWorkspaceId(storage?: StorageLike | null): string | null {
  const target = storage === undefined ? getDefaultStorage() : storage;
  if (!target) return null;
  try { const val = target.getItem(ACTIVE_WORKSPACE_STORAGE_KEY)?.trim(); return val ? val : null; } catch { return null; }
}

export function persistActiveWorkspaceId(workspaceId: string, storage?: StorageLike | null): void {
  const target = storage === undefined ? getDefaultStorage() : storage;
  if (!target) return;
  const trimmed = workspaceId.trim();
  try {
    if (trimmed) { target.setItem(ACTIVE_WORKSPACE_STORAGE_KEY, trimmed); } else if (typeof target.removeItem === "function") { target.removeItem(ACTIVE_WORKSPACE_STORAGE_KEY); }
  } catch {
    // Ignore storage quota or privacy-mode errors
  }
}

/**
 * Updates the `?workspace=<id>` query parameter on `currentHref` while preserving pathname,
 * other query parameters, and hash. Returns a relative URL suitable for `history.replaceState`.
 */
export function buildWorkspaceUrl(currentHref: string, workspaceId: string): string {
  return buildConsoleUrl(currentHref, { workspaceId });
}

export interface ConsoleUrlParams {
  workspaceId?: string | null;
  tab?: ConsoleTab | null;
  taskId?: string | null;
}

/**
 * Updates any provided `workspace`, `tab`, and `task` query parameters on `currentHref` while
 * preserving pathname, unspecified query parameters, and hash.
 */
export function buildConsoleUrl(currentHref: string, params: ConsoleUrlParams): string {
  const url = new URL(currentHref, "http://localhost");
  if ("workspaceId" in params) {
    const trimmed = params.workspaceId?.trim() ?? "";
    if (trimmed) { url.searchParams.set(WORKSPACE_QUERY_PARAM, trimmed); } else { url.searchParams.delete(WORKSPACE_QUERY_PARAM); }
  }
  if ("tab" in params) {
    const normalized = normalizeConsoleTab(params.tab ?? null);
    if (normalized) { url.searchParams.set(TAB_QUERY_PARAM, normalized); } else { url.searchParams.delete(TAB_QUERY_PARAM); }
  }
  if ("taskId" in params) {
    const trimmed = params.taskId?.trim() ?? "";
    if (trimmed) { url.searchParams.set(TASK_QUERY_PARAM, trimmed); } else { url.searchParams.delete(TASK_QUERY_PARAM); }
  }
  return `${url.pathname}${url.search}${url.hash}`;
}

export function syncNavigationStateToUrl(params: ConsoleUrlParams): void {
  if (typeof window === "undefined" || typeof window.history?.replaceState !== "function") { return; }
  try {
    const currentRelative = `${window.location.pathname}${window.location.search}${window.location.hash}`;
    const nextRelative = buildConsoleUrl(window.location.href, params);
    if (nextRelative !== currentRelative) { window.history.replaceState(window.history.state, "", nextRelative); }
  } catch {
    // Ignore restricted history API contexts
  }
}

export function syncWorkspaceIdToUrl(workspaceId: string): void {
  syncNavigationStateToUrl({ workspaceId });
}

/**
 * Resolves the target workspace ID among available `workspaces`.
 * Priority: explicit URL `?workspace=<id>` -> in-memory `currentId` -> `localStorage` -> first workspace.
 */
export function resolveInitialWorkspaceId(
  workspaces: ReadonlyArray<{ id: string }>,
  options: { urlWorkspaceId?: string | null; currentId?: string | null; storedWorkspaceId?: string | null; } = {}
): string {
  if (workspaces.length === 0) return "";
  const validIds = new Set(workspaces.map((w) => w.id));
  const candidates = [options.urlWorkspaceId, options.currentId, options.storedWorkspaceId];
  for (const candidate of candidates) { const trimmed = candidate?.trim(); if (trimmed && validIds.has(trimmed)) { return trimmed; } }
  return workspaces[0].id;
}

export interface WorkspaceSummary { workspaceId: string; totalTasks: number; runningTasks: number; inReviewTasks: number; doneTasks: number; activeRuns: number; pendingApprovals: number; updatedAt?: string; }

/**
 * Computes lightweight workspace counters (tasks, running/active runs, pending approvals),
 * ignoring any items tagged with a different `workspace_id` to prevent cross-space leakage.
 */
export function computeWorkspaceSummary(
  workspaceId: string,
  tasks: ReadonlyArray<Pick<TaskNode, "status"> & { workspace_id?: string }>,
  runs: ReadonlyArray<Pick<WorkflowRun, "status"> & { workspace_id?: string }>,
  approvals: ReadonlyArray<Pick<ApprovalRequest, "status"> & { workspace_id?: string }>,
  updatedAt?: string
): WorkspaceSummary {
  let totalTasks = 0;
  let runningTasks = 0;
  let inReviewTasks = 0;
  let doneTasks = 0;

  for (const task of tasks) {
    if (task.workspace_id && task.workspace_id !== workspaceId) continue;
    totalTasks += 1;
    if (task.status === "running" || task.status === "claimed") { runningTasks += 1; } else if (task.status === "in_review") { inReviewTasks += 1; } else if (task.status === "done") { doneTasks += 1; }
  }

  let activeRuns = 0;
  for (const run of runs) {
    if (run.workspace_id && run.workspace_id !== workspaceId) continue;
    if (run.status === "running" || run.status === "waiting_approval") { activeRuns += 1; }
  }

  let pendingApprovals = 0;
  for (const approval of approvals) {
    if (approval.workspace_id && approval.workspace_id !== workspaceId) continue;
    if (approval.status === "pending") { pendingApprovals += 1; }
  }

  return { workspaceId, totalTasks, runningTasks, inReviewTasks, doneTasks, activeRuns, pendingApprovals, updatedAt };
}

export function pruneWorkspaceSummaries(summaries: Record<string, WorkspaceSummary>, validWorkspaceIds: ReadonlyArray<string>): Record<string, WorkspaceSummary> {
  const validSet = new Set(validWorkspaceIds);
  const next: Record<string, WorkspaceSummary> = {};
  for (const [id, summary] of Object.entries(summaries)) { if (validSet.has(id)) { next[id] = summary; } }
  return next;
}

export interface WorkspaceSwitchResetState {
  hydratedWorkspaceId: string;
  tasks: TaskNode[];
  schedulesByTaskId: Record<string, TaskScheduleConfig>;
  edges: TaskEdge[];
  docs: MasterContextDoc[];
  revisionsByDoc: Record<string, MasterContextRevision[]>;
  proposals: ContextPatchProposal[];
  runs: WorkflowRun[];
  activeRunId: string | null;
  runSteps: RunStep[];
  agents: AgentInfo[];
  leases: FileLease[];
  channels: DiscussionChannel[];
  messagesByChannel: Record<string, DiscussionMessage[]>;
  approvals: ApprovalRequest[];
  worktreeConflicts: WorktreeMergeConflict[];
  auditEvents: AuditEvent[];
  connectors: ConnectorsStatusResponse | null;
  selectedTaskId: string | null;
  focusedChannelId: string | null;
  compileModalEntryIds: string[] | null;
  lastCompiledPlan: CompiledPlan | null;
  decomposingTaskIds: Record<string, boolean>;
  summarizingApprovalIds: Record<string, boolean>;
  summarizingAllApprovals: boolean;
  liveDashboard: null;
  dashboardLoading: boolean;
  dashboardError: string | null;
}

/**
 * Canonical empty state applied on every workspace switch so workspace-local data and UI
 * modals/loaders (compile modal, worktree conflicts, approval summarizers, etc.) never leak
 * across workspaces.
 */
export function createWorkspaceSwitchResetState(): WorkspaceSwitchResetState {
  return {
    hydratedWorkspaceId: "", tasks: [], schedulesByTaskId: {}, edges: [], docs: [], revisionsByDoc: {}, proposals: [], runs: [], activeRunId: null, runSteps: [], agents: [], leases: [], channels: [],
    messagesByChannel: {}, approvals: [], worktreeConflicts: [], auditEvents: [], connectors: null, selectedTaskId: null, focusedChannelId: null, compileModalEntryIds: null, lastCompiledPlan: null, decomposingTaskIds: {}, summarizingApprovalIds: {}, summarizingAllApprovals: false, liveDashboard: null, dashboardLoading: false, dashboardError: null,
  };
}

/**
 * Merges incoming audit events for `workspaceId` with existing cached events for the same
 * workspace, deduplicating by `seq`, sorting chronologically, and keeping the latest tail window.
 * Events from other workspaces are always filtered out so workspace switches never cross-contaminate.
 */
export function mergeWorkspaceAuditEvents(
  existing: AuditEvent[], incoming: AuditEvent[], workspaceId: string,
  maxCached = DEFAULT_MAX_CACHED_AUDIT_EVENTS
): AuditEvent[] {
  const bySeq = new Map<number, AuditEvent>();
  for (const ev of existing) { if (ev.workspace_id === workspaceId) { bySeq.set(ev.seq, ev); } }
  for (const ev of incoming) { if (ev.workspace_id === workspaceId) { bySeq.set(ev.seq, ev); } }
  const sorted = Array.from(bySeq.values()).sort((a, b) => a.seq - b.seq);
  return sorted.length > maxCached ? sorted.slice(sorted.length - maxCached) : sorted;
}

/**
 * Coordinates workspace switches, in-flight HTTP hydration generations, and monotonic audit
 * sequence tracking so stale callbacks from a previous workspace can never poison the load
 * generation, roll back `lastSeq`, or overwrite the newly selected workspace.
 */
export class WorkspaceSwitchCoordinator {
  activeWorkspaceId = "";
  hydratedWorkspaceId = "";
  switchGen = 0;
  loadGen = 0;
  lastSeq = 0;

  beginSwitch(wsId: string): { switchGen: number } {
    this.switchGen += 1;
    this.loadGen += 1;
    this.activeWorkspaceId = wsId;
    this.hydratedWorkspaceId = "";
    this.lastSeq = 0;
    return { switchGen: this.switchGen };
  }

  /**
   * Begins a workspace hydration load ONLY if `wsId` is still the active workspace.
   * Returns `null` without advancing `loadGen` when called for an already-abandoned workspace,
   * preventing a stale background action from invalidating the new workspace's in-flight load.
   */
  beginLoad(wsId: string): { loadGen: number; switchGen: number } | null {
    if (!wsId || this.activeWorkspaceId !== wsId) { return null; }
    this.loadGen += 1;
    return { loadGen: this.loadGen, switchGen: this.switchGen };
  }

  isLoadCurrent(wsId: string, loadGen: number, switchGen: number): boolean { return (this.activeWorkspaceId === wsId && this.loadGen === loadGen && this.switchGen === switchGen); }

  isWorkspaceCurrent(wsId: string, switchGen: number): boolean { return this.activeWorkspaceId === wsId && this.switchGen === switchGen; }

  /**
   * Records hydrated audit tail seq monotonically and marks `wsId` hydrated so the WebSocket
   * may connect using the returned `afterSeq` (never replaying from 0 on populated workspaces).
   */
  completeHydration(wsId: string, loadGen: number, switchGen: number, hydratedTailSeq: number): { applied: boolean; afterSeq: number } {
    if (!this.isLoadCurrent(wsId, loadGen, switchGen)) { return { applied: false, afterSeq: this.lastSeq }; }
    if (hydratedTailSeq > this.lastSeq) { this.lastSeq = hydratedTailSeq; }
    this.hydratedWorkspaceId = wsId;
    return { applied: true, afterSeq: this.lastSeq };
  }

  /**
   * Accepts an incoming live WS audit event only if it belongs to the currently active workspace.
   */
  acceptLiveEvent(ev: Pick<AuditEvent, "workspace_id" | "seq">): boolean {
    if (!this.activeWorkspaceId || ev.workspace_id !== this.activeWorkspaceId) { return false; }
    if (ev.seq > this.lastSeq) { this.lastSeq = ev.seq; }
    return true;
  }
}
