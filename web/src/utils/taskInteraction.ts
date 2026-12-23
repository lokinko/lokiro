import type {
  AgentProvider, ApprovalPolicy, DiscoveryMode, IsolationMode, MasterContextDoc, PriorityLevel,
  ReasoningEffort, TaskMetadata, TaskNode, TaskScheduleConfig, TaskStatus,
} from "../types";
import { resolveTaskPriorityLevel } from "./taskPriority";
import { extractTaskSchedule, schedulesEqual } from "./taskSchedule";
export { isEditableElement as isEditableKeyboardTarget } from "./keyboardNav";

export const CANVAS_ZOOM_MIN = 0.6;
export const CANVAS_ZOOM_MAX = 1.3;
export const CANVAS_ZOOM_DEFAULT = 1.0;
export const CANVAS_ZOOM_STEP = 0.1;

export const DEFAULT_SUBAGENT_MAX_PARALLEL = 4;
export const MIN_SUBAGENT_MAX_PARALLEL = 1;
export const MAX_SUBAGENT_MAX_PARALLEL = 8;

export function normalizeSubagentAssist(meta?: TaskMetadata | null): boolean {
  if (!meta) return true;
  const raw: unknown = meta.subagent_assist;
  if (typeof raw === "boolean") return raw;
  if (typeof raw === "string") {
    const v = raw.trim().toLowerCase();
    if (["false", "0", "no", "off", "disabled"].includes(v)) return false;
    if (["true", "1", "yes", "on", "enabled"].includes(v)) return true;
  }
  const nested = meta.subagent_policy;
  if (nested && typeof nested === "object" && typeof nested.enabled === "boolean") {
    return nested.enabled;
  }
  return true;
}

export function clampSubagentMaxParallel(value: unknown): number {
  const num = Number(value);
  if (!Number.isFinite(num)) return DEFAULT_SUBAGENT_MAX_PARALLEL;
  return Math.min(MAX_SUBAGENT_MAX_PARALLEL, Math.max(MIN_SUBAGENT_MAX_PARALLEL, Math.round(num)));
}

export function normalizeSubagentMaxParallel(meta?: TaskMetadata | null): number {
  if (!meta) return DEFAULT_SUBAGENT_MAX_PARALLEL;
  if (meta.subagent_max_parallel !== undefined && meta.subagent_max_parallel !== null) {
    return clampSubagentMaxParallel(meta.subagent_max_parallel);
  }
  const nested = meta.subagent_policy;
  if (nested && typeof nested === "object" && nested.max_parallel_subagents !== undefined && nested.max_parallel_subagents !== null) {
    return clampSubagentMaxParallel(nested.max_parallel_subagents);
  }
  return DEFAULT_SUBAGENT_MAX_PARALLEL;
}

export interface TaskFormDraft {
  title: string;
  description: string;
  acceptanceCriteria: string;
  roleTag: string;
  runtimeHint: string;
  connectorProfileId: string;
  modelOverride: string;
  effortOverride: ReasoningEffort | "";
  status: TaskStatus;
  priority: number;
  priorityLevel: PriorityLevel;
  schedule: TaskScheduleConfig | null;
  isolationMode: IsolationMode;
  approvalPolicy: ApprovalPolicy;
  preferredProvider: AgentProvider | "";
  writeScope: string[];
  readScope: string[];
  contextDocIds: string[];
  discMode: DiscoveryMode;
  groupId: string;
  maxMessages: number;
  allowedRoles: string[];
  allowDirectPeer: boolean;
  subagentAssist: boolean;
  subagentMaxParallel: number;
}

export interface ContextDocDraft { title: string; content: string; tags?: string[]; }

const roundZoom = (v: number) => Math.round(v * 100) / 100;

export function clampCanvasZoom(value: number, min = CANVAS_ZOOM_MIN, max = CANVAS_ZOOM_MAX): number {
  if (!Number.isFinite(value)) return CANVAS_ZOOM_DEFAULT;
  return roundZoom(Math.min(Math.max(min, max), Math.max(Math.min(min, max), value)));
}

export function stepCanvasZoom(current: number, direction: "in" | "out" | "reset", step = CANVAS_ZOOM_STEP): number {
  if (direction === "reset") return CANVAS_ZOOM_DEFAULT;
  const safeStep = Number.isFinite(step) && step > 0 ? step : CANVAS_ZOOM_STEP;
  return clampCanvasZoom(clampCanvasZoom(current) + (direction === "in" ? safeStep : -safeStep));
}

export function computeFitCanvasZoom(vw: number, vh: number, cw: number, ch: number, padding = 32): number {
  if (![vw, vh, cw, ch].every((n) => Number.isFinite(n) && n > 0)) return CANVAS_ZOOM_DEFAULT;
  const p = Math.max(0, padding);
  return clampCanvasZoom(Math.min(Math.max(1, vw - p) / cw, Math.max(1, vh - p) / ch, CANVAS_ZOOM_DEFAULT), CANVAS_ZOOM_MIN, CANVAS_ZOOM_DEFAULT);
}

const lookup = <T,>(src: ReadonlyMap<string, T> | Record<string, T> | undefined, k: string): T | undefined =>
  !src ? undefined : src instanceof Map ? src.get(k) : (src as Record<string, T>)[k];

export interface LinearTreeOrderInput {
  rootIds: ReadonlyArray<string>;
  childrenByParent: ReadonlyMap<string, ReadonlyArray<string>> | Record<string, ReadonlyArray<string>>;
  collapsedIds?: ReadonlySet<string>;
  visibleIds?: ReadonlySet<string> | null;
  primaryParentByChild?: ReadonlyMap<string, string> | Record<string, string>;
}

export function buildLinearTreeTaskOrder({ rootIds, childrenByParent, collapsedIds, visibleIds, primaryParentByChild }: LinearTreeOrderInput): string[] {
  const ordered: string[] = [], emitted = new Set<string>();
  const visit = (taskId: string, ancestors: Set<string>, isSecondaryRef: boolean) => {
    if ((visibleIds && !visibleIds.has(taskId)) || ancestors.has(taskId)) return;
    if (!emitted.has(taskId)) { emitted.add(taskId); ordered.push(taskId); }
    if (isSecondaryRef || collapsedIds?.has(taskId)) return;
    const nextAncestors = new Set(ancestors).add(taskId);
    for (const childId of lookup(childrenByParent, taskId) ?? []) {
      if ((visibleIds && !visibleIds.has(childId)) || nextAncestors.has(childId)) continue;
      const primaryParent = lookup(primaryParentByChild, childId);
      visit(childId, nextAncestors, primaryParent !== undefined && primaryParent !== taskId);
    }
  };
  for (const rootId of rootIds) visit(rootId, new Set(), false);
  return ordered;
}

export function resolveAdjacentTaskId(orderedIds: ReadonlyArray<string>, currentId: string | null | undefined, direction: "next" | "prev"): string | null {
  if (!orderedIds.length) return null;
  const idx = currentId ? orderedIds.indexOf(currentId) : -1;
  if (idx === -1) return direction === "next" ? orderedIds[0] : orderedIds[orderedIds.length - 1];
  return orderedIds[direction === "next" ? Math.min(orderedIds.length - 1, idx + 1) : Math.max(0, idx - 1)];
}

const strArrEq = (a: ReadonlyArray<string>, b: ReadonlyArray<string>) => a.length === b.length && a.every((v, i) => v === b[i]);
const normNum = (v: number, fb = 0) => (Number.isFinite(Number(v)) ? Number(v) : fb);

export function taskNodeToFormDraft(task: TaskNode): TaskFormDraft {
  const meta = task.metadata ?? {};
  return {
    title: task.title, description: task.description, acceptanceCriteria: String(meta.acceptance_criteria ?? ""), roleTag: String(meta.role_tag ?? ""),
    runtimeHint: String(meta.runtime_hint ?? ""), connectorProfileId: String(meta.connector_profile_id ?? ""), modelOverride: String(meta.model ?? ""),
    effortOverride: (meta.effort as ReasoningEffort | undefined) ?? "", status: task.status, priority: task.priority,
    priorityLevel: resolveTaskPriorityLevel(task), schedule: extractTaskSchedule(task), isolationMode: task.isolation_mode,
    approvalPolicy: task.approval_policy, preferredProvider: task.preferred_provider ?? "", writeScope: [...task.write_scope], readScope: [...task.read_scope],
    contextDocIds: [...task.context_doc_ids], discMode: task.discovery_policy.mode, groupId: String(meta.group_id ?? ""),
    maxMessages: task.discovery_policy.max_messages_per_run, allowedRoles: Array.isArray(meta.allowed_roles) ? [...(meta.allowed_roles as string[])] : [],
    allowDirectPeer: task.discovery_policy.allow_direct_peer_messaging,
    subagentAssist: normalizeSubagentAssist(meta),
    subagentMaxParallel: normalizeSubagentMaxParallel(meta),
  };
}

export function isTaskFormDirty(task: TaskNode, draft: TaskFormDraft): boolean {
  const base = taskNodeToFormDraft(task);
  const scalars: Array<keyof TaskFormDraft> = [
    "title", "description", "acceptanceCriteria", "roleTag", "runtimeHint", "connectorProfileId", "modelOverride", "effortOverride",
    "status", "priorityLevel", "isolationMode", "approvalPolicy", "preferredProvider", "discMode", "groupId", "allowDirectPeer", "subagentAssist",
  ];
  return scalars.some((k) => draft[k] !== base[k]) ||
    normNum(draft.priority, 0) !== normNum(base.priority, 0) ||
    !schedulesEqual(draft.schedule, base.schedule) ||
    normNum(draft.maxMessages, 20) !== normNum(base.maxMessages, 20) ||
    clampSubagentMaxParallel(draft.subagentMaxParallel) !== clampSubagentMaxParallel(base.subagentMaxParallel) ||
    !strArrEq(draft.writeScope, base.writeScope) || !strArrEq(draft.readScope, base.readScope) ||
    !strArrEq(draft.contextDocIds, base.contextDocIds) || !strArrEq(draft.allowedRoles, base.allowedRoles);
}

export function isContextDocDirty(doc: (Pick<MasterContextDoc, "title" | "content"> & { tags?: string[] }) | null | undefined, draft: ContextDocDraft): boolean {
  if (!doc) return false;
  return draft.title !== doc.title || draft.content !== doc.content || (draft.tags !== undefined && Array.isArray(doc.tags) && !strArrEq(draft.tags, doc.tags));
}
