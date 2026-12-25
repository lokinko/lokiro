import type {
  AgentInfo, ApprovalRequest, AuditEvent, CompiledPlan, ConnectorsStatusResponse, ConsoleTab, ContextPatchProposal,
  DiscussionChannel, DiscussionMessage, FileLease, MasterContextDoc, MasterContextRevision, RunStep, TaskEdge,
  TaskNode, TaskScheduleConfig, WorkflowRun, WorktreeMergeConflict,
} from "../types";
import { normalizeConsoleTab } from "../utils/keyboardNav";

export const DEFAULT_MAX_CACHED_AUDIT_EVENTS = 500;
export const ACTIVE_WORKSPACE_STORAGE_KEY = "lokiro-active-workspace-id";
export const WORKSPACE_QUERY_PARAM = "workspace";
export const TAB_QUERY_PARAM = "tab";
export const TASK_QUERY_PARAM = "task";

export interface StorageLike { getItem(key: string): string | null; setItem(key: string, value: string): void; removeItem?(key: string): void; }
export interface WorkspaceAccent { key: "indigo" | "emerald" | "amber" | "rose" | "cyan" | "violet" | "teal" | "orange"; dotClass: string; barClass: string; softBgClass: string; textClass: string; borderClass: string; activeCardClass: string; avatarClass: string; }
export interface ConsoleUrlParams { workspaceId?: string | null; tab?: ConsoleTab | null; taskId?: string | null; }
export interface WorkspaceSummary { workspaceId: string; totalTasks: number; runningTasks: number; inReviewTasks: number; doneTasks: number; activeRuns: number; pendingApprovals: number; updatedAt?: string; }

type AccentTuple = [WorkspaceAccent["key"], string, string, string, string, string, string, string];
const mkAccent = ([key, dotClass, barClass, softBgClass, textClass, borderClass, activeCardClass, avatarClass]: AccentTuple): WorkspaceAccent =>
  ({ key, dotClass, barClass, softBgClass, textClass, borderClass, activeCardClass, avatarClass });

// Keep literal Tailwind utility classes statically scannable by Tailwind v4.
export const WORKSPACE_ACCENTS: readonly WorkspaceAccent[] = ([
  ["indigo", "bg-indigo-500", "bg-indigo-500 dark:bg-indigo-400", "bg-indigo-500/10 dark:bg-indigo-500/10", "text-indigo-700 dark:text-indigo-300", "border-indigo-300 dark:border-indigo-500/30", "border-indigo-300 bg-indigo-50 dark:border-indigo-500/30 dark:bg-indigo-500/10", "bg-indigo-500/10 text-indigo-700 ring-indigo-500/30 dark:bg-indigo-500/10 dark:text-indigo-300 dark:ring-indigo-500/30"],
  ["emerald", "bg-emerald-500", "bg-emerald-500 dark:bg-emerald-400", "bg-emerald-500/10 dark:bg-emerald-500/10", "text-emerald-700 dark:text-emerald-300", "border-emerald-300 dark:border-emerald-500/30", "border-emerald-300 bg-emerald-50 dark:border-emerald-500/30 dark:bg-emerald-500/10", "bg-emerald-500/10 text-emerald-700 ring-emerald-500/30 dark:bg-emerald-500/10 dark:text-emerald-300 dark:ring-emerald-500/30"],
  ["amber", "bg-amber-500", "bg-amber-500 dark:bg-amber-400", "bg-amber-500/10 dark:bg-amber-500/10", "text-amber-700 dark:text-amber-300", "border-amber-300 dark:border-amber-500/30", "border-amber-300 bg-amber-50 dark:border-amber-500/30 dark:bg-amber-500/10", "bg-amber-500/10 text-amber-700 ring-amber-500/30 dark:bg-amber-500/10 dark:text-amber-300 dark:ring-amber-500/30"],
  ["cyan", "bg-cyan-500", "bg-cyan-500 dark:bg-cyan-400", "bg-cyan-500/10 dark:bg-cyan-500/10", "text-cyan-700 dark:text-cyan-300", "border-cyan-300 dark:border-cyan-500/30", "border-cyan-300 bg-cyan-50 dark:border-cyan-500/30 dark:bg-cyan-500/10", "bg-cyan-500/10 text-cyan-700 ring-cyan-500/30 dark:bg-cyan-500/10 dark:text-cyan-300 dark:ring-cyan-500/30"],
  ["violet", "bg-violet-500", "bg-violet-500 dark:bg-violet-400", "bg-violet-500/10 dark:bg-violet-500/10", "text-violet-700 dark:text-violet-300", "border-violet-300 dark:border-violet-500/30", "border-violet-300 bg-violet-50 dark:border-violet-500/30 dark:bg-violet-500/10", "bg-violet-500/10 text-violet-700 ring-violet-500/30 dark:bg-violet-500/10 dark:text-violet-300 dark:ring-violet-500/30"],
  ["rose", "bg-rose-500", "bg-rose-500 dark:bg-rose-400", "bg-rose-500/10 dark:bg-rose-500/10", "text-rose-700 dark:text-rose-300", "border-rose-300 dark:border-rose-500/30", "border-rose-300 bg-rose-50 dark:border-rose-500/30 dark:bg-rose-500/10", "bg-rose-500/10 text-rose-700 ring-rose-500/30 dark:bg-rose-500/10 dark:text-rose-300 dark:ring-rose-500/30"],
  ["teal", "bg-teal-500", "bg-teal-500 dark:bg-teal-400", "bg-teal-500/10 dark:bg-teal-500/10", "text-teal-700 dark:text-teal-300", "border-teal-300 dark:border-teal-500/30", "border-teal-300 bg-teal-50 dark:border-teal-500/30 dark:bg-teal-500/10", "bg-teal-500/10 text-teal-700 ring-teal-500/30 dark:bg-teal-500/10 dark:text-teal-300 dark:ring-teal-500/30"],
  ["orange", "bg-orange-500", "bg-orange-500 dark:bg-orange-400", "bg-orange-500/10 dark:bg-orange-500/10", "text-orange-700 dark:text-orange-300", "border-orange-300 dark:border-orange-500/30", "border-orange-300 bg-orange-50 dark:border-orange-500/30 dark:bg-orange-500/10", "bg-orange-500/10 text-orange-700 ring-orange-500/30 dark:bg-orange-500/10 dark:text-orange-300 dark:ring-orange-500/30"],
] as AccentTuple[]).map(mkAccent);

export function getWorkspaceAccent(workspaceId?: string | null): WorkspaceAccent {
  const seed = (workspaceId ?? "").trim();
  if (!seed) return WORKSPACE_ACCENTS[0];
  let hash = 2166136261;
  for (let i = 0; i < seed.length; i += 1) { hash ^= seed.charCodeAt(i); hash = Math.imul(hash, 16777619); }
  return WORKSPACE_ACCENTS[(hash >>> 0) % WORKSPACE_ACCENTS.length];
}

export function getWorkspaceInitials(name?: string | null): string {
  const t = (name ?? "").trim();
  if (!t) return "W";
  const parts = t.split(/[\s\-_/]+/).filter(Boolean);
  return (parts.length >= 2 ? `${Array.from(parts[0])[0] ?? ""}${Array.from(parts[1])[0] ?? ""}` : Array.from(t).slice(0, 2).join("")).toUpperCase();
}

export function formatWorkspacePathSummary(rootPath?: string | null, maxSegments = 2): string {
  const raw = (rootPath ?? "").trim();
  if (!raw) return ".";
  const norm = raw.replace(/\\/g, "/");
  if (norm === "/" || norm === "." || norm === "./") return norm;
  const trimmed = norm.replace(/\/+$/, "");
  if (/^[a-zA-Z]:$/.test(trimmed)) return `${trimmed}/`;
  const segs = trimmed.split("/").filter(Boolean);
  return segs.length <= maxSegments ? trimmed : `…/${segs.slice(-Math.max(1, maxSegments)).join("/")}`;
}

const readParam = (search: string, key: string): string | null => {
  if (!search) return null;
  try { return new URLSearchParams(search).get(key)?.trim() || null; } catch { return null; }
};
export const readWorkspaceIdFromSearch = (search: string) => readParam(search, WORKSPACE_QUERY_PARAM);
export const readTabFromSearch = (search: string): ConsoleTab | null => normalizeConsoleTab(readParam(search, TAB_QUERY_PARAM));
export const readTaskIdFromSearch = (search: string) => readParam(search, TASK_QUERY_PARAM);

const getStorage = (s?: StorageLike | null): StorageLike | null => {
  if (s !== undefined) return s;
  if (typeof window === "undefined") return null;
  try { return window.localStorage; } catch { return null; }
};

export function readPersistedWorkspaceId(storage?: StorageLike | null): string | null {
  try { return getStorage(storage)?.getItem(ACTIVE_WORKSPACE_STORAGE_KEY)?.trim() || null; } catch { return null; }
}

export function persistActiveWorkspaceId(workspaceId: string, storage?: StorageLike | null): void {
  const target = getStorage(storage);
  if (!target) return;
  try {
    const trimmed = workspaceId.trim();
    if (trimmed) target.setItem(ACTIVE_WORKSPACE_STORAGE_KEY, trimmed);
    else target.removeItem?.(ACTIVE_WORKSPACE_STORAGE_KEY);
  } catch { /* ignore storage errors */ }
}

export const buildWorkspaceUrl = (currentHref: string, workspaceId: string) => buildConsoleUrl(currentHref, { workspaceId });

export function buildConsoleUrl(currentHref: string, params: ConsoleUrlParams): string {
  const url = new URL(currentHref, "http://localhost");
  const setOrDel = (k: string, v: string | null) => (v ? url.searchParams.set(k, v) : url.searchParams.delete(k));
  if ("workspaceId" in params) setOrDel(WORKSPACE_QUERY_PARAM, params.workspaceId?.trim() || null);
  if ("tab" in params) setOrDel(TAB_QUERY_PARAM, normalizeConsoleTab(params.tab ?? null));
  if ("taskId" in params) setOrDel(TASK_QUERY_PARAM, params.taskId?.trim() || null);
  return `${url.pathname}${url.search}${url.hash}`;
}

export function syncNavigationStateToUrl(params: ConsoleUrlParams): void {
  if (typeof window === "undefined" || typeof window.history?.replaceState !== "function") return;
  try {
    const cur = `${window.location.pathname}${window.location.search}${window.location.hash}`;
    const next = buildConsoleUrl(window.location.href, params);
    if (next !== cur) window.history.replaceState(window.history.state, "", next);
  } catch { /* ignore restricted history API contexts */ }
}

export const syncWorkspaceIdToUrl = (workspaceId: string) => syncNavigationStateToUrl({ workspaceId });

export function resolveInitialWorkspaceId(
  workspaces: ReadonlyArray<{ id: string }>,
  options: { urlWorkspaceId?: string | null; currentId?: string | null; storedWorkspaceId?: string | null } = {}
): string {
  if (!workspaces.length) return "";
  const valid = new Set(workspaces.map((w) => w.id));
  for (const c of [options.urlWorkspaceId, options.currentId, options.storedWorkspaceId]) {
    const t = c?.trim();
    if (t && valid.has(t)) return t;
  }
  return workspaces[0].id;
}

export function computeWorkspaceSummary(
  workspaceId: string,
  tasks: ReadonlyArray<Pick<TaskNode, "status"> & { workspace_id?: string }>,
  runs: ReadonlyArray<Pick<WorkflowRun, "status"> & { workspace_id?: string }>,
  approvals: ReadonlyArray<Pick<ApprovalRequest, "status"> & { workspace_id?: string }>,
  updatedAt?: string
): WorkspaceSummary {
  let totalTasks = 0, runningTasks = 0, inReviewTasks = 0, doneTasks = 0, activeRuns = 0, pendingApprovals = 0;
  for (const t of tasks) {
    if (t.workspace_id && t.workspace_id !== workspaceId) continue;
    totalTasks += 1;
    if (t.status === "running" || t.status === "claimed") runningTasks += 1;
    else if (t.status === "in_review") inReviewTasks += 1;
    else if (t.status === "done") doneTasks += 1;
  }
  for (const r of runs) if ((!r.workspace_id || r.workspace_id === workspaceId) && (r.status === "running" || r.status === "waiting_approval")) activeRuns += 1;
  for (const a of approvals) if ((!a.workspace_id || a.workspace_id === workspaceId) && a.status === "pending") pendingApprovals += 1;
  return { workspaceId, totalTasks, runningTasks, inReviewTasks, doneTasks, activeRuns, pendingApprovals, updatedAt };
}

export function pruneWorkspaceSummaries(summaries: Record<string, WorkspaceSummary>, validWorkspaceIds: ReadonlyArray<string>): Record<string, WorkspaceSummary> {
  const valid = new Set(validWorkspaceIds), next: Record<string, WorkspaceSummary> = {};
  for (const [id, s] of Object.entries(summaries)) if (valid.has(id)) next[id] = s;
  return next;
}

export interface WorkspaceSwitchResetState {
  hydratedWorkspaceId: string; tasks: TaskNode[]; schedulesByTaskId: Record<string, TaskScheduleConfig>; edges: TaskEdge[]; docs: MasterContextDoc[];
  revisionsByDoc: Record<string, MasterContextRevision[]>; proposals: ContextPatchProposal[];
  runs: WorkflowRun[]; activeRunId: string | null; runSteps: RunStep[]; agents: AgentInfo[]; leases: FileLease[];
  channels: DiscussionChannel[]; messagesByChannel: Record<string, DiscussionMessage[]>; approvals: ApprovalRequest[];
  worktreeConflicts: WorktreeMergeConflict[]; auditEvents: AuditEvent[]; connectors: ConnectorsStatusResponse | null;
  selectedTaskId: string | null; focusedChannelId: string | null; compileModalEntryIds: string[] | null;
  lastCompiledPlan: CompiledPlan | null; decomposingTaskIds: Record<string, boolean>;
  summarizingApprovalIds: Record<string, boolean>; summarizingAllApprovals: boolean;
  liveDashboard: null; dashboardLoading: boolean; dashboardError: string | null;
}

export function createWorkspaceSwitchResetState(): WorkspaceSwitchResetState {
  return {
    hydratedWorkspaceId: "", tasks: [], schedulesByTaskId: {}, edges: [], docs: [], revisionsByDoc: {}, proposals: [], runs: [], activeRunId: null,
    runSteps: [], agents: [], leases: [], channels: [], messagesByChannel: {}, approvals: [], worktreeConflicts: [],
    auditEvents: [], connectors: null, selectedTaskId: null, focusedChannelId: null, compileModalEntryIds: null,
    lastCompiledPlan: null, decomposingTaskIds: {}, summarizingApprovalIds: {}, summarizingAllApprovals: false,
    liveDashboard: null, dashboardLoading: false, dashboardError: null,
  };
}

export function mergeWorkspaceAuditEvents(existing: AuditEvent[], incoming: AuditEvent[], workspaceId: string, maxCached = DEFAULT_MAX_CACHED_AUDIT_EVENTS): AuditEvent[] {
  const bySeq = new Map<number, AuditEvent>();
  for (const ev of existing) if (ev.workspace_id === workspaceId) bySeq.set(ev.seq, ev);
  for (const ev of incoming) if (ev.workspace_id === workspaceId) bySeq.set(ev.seq, ev);
  const sorted = Array.from(bySeq.values()).sort((a, b) => a.seq - b.seq);
  return sorted.length > maxCached ? sorted.slice(sorted.length - maxCached) : sorted;
}

export class WorkspaceSwitchCoordinator {
  activeWorkspaceId = ""; hydratedWorkspaceId = ""; switchGen = 0; loadGen = 0; lastSeq = 0;

  beginSwitch(wsId: string): { switchGen: number } {
    this.switchGen += 1; this.loadGen += 1; this.activeWorkspaceId = wsId; this.hydratedWorkspaceId = ""; this.lastSeq = 0;
    return { switchGen: this.switchGen };
  }
  beginLoad(wsId: string): { loadGen: number; switchGen: number } | null {
    if (!wsId || this.activeWorkspaceId !== wsId) return null;
    return { loadGen: ++this.loadGen, switchGen: this.switchGen };
  }
  isLoadCurrent(wsId: string, loadGen: number, switchGen: number): boolean {
    return this.activeWorkspaceId === wsId && this.loadGen === loadGen && this.switchGen === switchGen;
  }
  isWorkspaceCurrent(wsId: string, switchGen: number): boolean {
    return this.activeWorkspaceId === wsId && this.switchGen === switchGen;
  }
  completeHydration(wsId: string, loadGen: number, switchGen: number, hydratedTailSeq: number): { applied: boolean; afterSeq: number } {
    if (!this.isLoadCurrent(wsId, loadGen, switchGen)) return { applied: false, afterSeq: this.lastSeq };
    if (hydratedTailSeq > this.lastSeq) this.lastSeq = hydratedTailSeq;
    this.hydratedWorkspaceId = wsId;
    return { applied: true, afterSeq: this.lastSeq };
  }
  acceptLiveEvent(ev: Pick<AuditEvent, "workspace_id" | "seq">): boolean {
    if (!this.activeWorkspaceId || ev.workspace_id !== this.activeWorkspaceId) return false;
    if (ev.seq > this.lastSeq) this.lastSeq = ev.seq;
    return true;
  }
}
