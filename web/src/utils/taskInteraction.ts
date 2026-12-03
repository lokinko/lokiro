import type {
  AgentProvider,
  ApprovalPolicy,
  DiscoveryMode,
  IsolationMode,
  MasterContextDoc,
  ReasoningEffort,
  TaskNode,
  TaskStatus,
} from "../types";

export const CANVAS_ZOOM_MIN = 0.6;
export const CANVAS_ZOOM_MAX = 1.3;
export const CANVAS_ZOOM_DEFAULT = 1.0;
export const CANVAS_ZOOM_STEP = 0.1;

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
}

export interface ContextDocDraft {
  title: string;
  content: string;
  tags?: string[];
}

interface EditableTargetLike {
  tagName?: string;
  isContentEditable?: boolean;
  getAttribute?: (name: string) => string | null;
  closest?: (selector: string) => unknown;
}

/**
 * Returns true when keyboard events originate from an editable input/textarea/select
 * or contenteditable element so navigation shortcuts do not hijack typing.
 */
export function isEditableKeyboardTarget(target: unknown): boolean {
  if (!target || typeof target !== "object") return false;
  const el = target as EditableTargetLike;
  const tag = typeof el.tagName === "string" ? el.tagName.toUpperCase() : "";
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") {
    return true;
  }
  if (el.isContentEditable) return true;
  if (typeof el.getAttribute === "function") {
    const ce = el.getAttribute("contenteditable");
    if (ce === "" || ce === "true" || ce === "plaintext-only") return true;
  }
  if (typeof el.closest === "function") {
    if (
      el.closest(
        'input, textarea, select, [contenteditable=""], [contenteditable="true"], [contenteditable="plaintext-only"], [role="textbox"]'
      )
    ) {
      return true;
    }
  }
  return false;
}

function roundZoom(value: number): number {
  return Math.round(value * 100) / 100;
}

/**
 * Clamps a canvas zoom scale into [min, max] (default 0.6..1.3), falling back to 1.0 on invalid numbers.
 */
export function clampCanvasZoom(
  value: number,
  min = CANVAS_ZOOM_MIN,
  max = CANVAS_ZOOM_MAX
): number {
  if (!Number.isFinite(value)) return CANVAS_ZOOM_DEFAULT;
  const low = Math.min(min, max);
  const high = Math.max(min, max);
  return roundZoom(Math.min(high, Math.max(low, value)));
}

/**
 * Steps canvas zoom in/out by `step` or resets to 1.0, always clamped to valid range.
 */
export function stepCanvasZoom(
  current: number,
  direction: "in" | "out" | "reset",
  step = CANVAS_ZOOM_STEP
): number {
  if (direction === "reset") return CANVAS_ZOOM_DEFAULT;
  const base = clampCanvasZoom(current);
  const safeStep = Number.isFinite(step) && step > 0 ? step : CANVAS_ZOOM_STEP;
  const delta = direction === "in" ? safeStep : -safeStep;
  return clampCanvasZoom(base + delta);
}

/**
 * Computes a comfortable fit-to-viewport zoom ratio capped at 100% so small trees are not artificially enlarged.
 */
export function computeFitCanvasZoom(
  viewportWidth: number,
  viewportHeight: number,
  contentWidth: number,
  contentHeight: number,
  padding = 32
): number {
  if (
    !Number.isFinite(viewportWidth) ||
    !Number.isFinite(viewportHeight) ||
    !Number.isFinite(contentWidth) ||
    !Number.isFinite(contentHeight) ||
    viewportWidth <= 0 ||
    viewportHeight <= 0 ||
    contentWidth <= 0 ||
    contentHeight <= 0
  ) {
    return CANVAS_ZOOM_DEFAULT;
  }
  const availW = Math.max(1, viewportWidth - Math.max(0, padding));
  const availH = Math.max(1, viewportHeight - Math.max(0, padding));
  const ratio = Math.min(availW / contentWidth, availH / contentHeight, CANVAS_ZOOM_DEFAULT);
  return clampCanvasZoom(ratio, CANVAS_ZOOM_MIN, CANVAS_ZOOM_DEFAULT);
}

function getChildrenList(
  source: ReadonlyMap<string, ReadonlyArray<string>> | Record<string, ReadonlyArray<string>>,
  parentId: string
): ReadonlyArray<string> {
  if (source instanceof Map) {
    return source.get(parentId) ?? [];
  }
  return (source as Record<string, ReadonlyArray<string>>)[parentId] ?? [];
}

function getPrimaryParent(
  source: ReadonlyMap<string, string> | Record<string, string> | undefined,
  childId: string
): string | undefined {
  if (!source) return undefined;
  if (source instanceof Map) {
    return source.get(childId);
  }
  return (source as Record<string, string>)[childId];
}

export interface LinearTreeOrderInput {
  rootIds: ReadonlyArray<string>;
  childrenByParent: ReadonlyMap<string, ReadonlyArray<string>> | Record<string, ReadonlyArray<string>>;
  collapsedIds?: ReadonlySet<string>;
  visibleIds?: ReadonlySet<string> | null;
  primaryParentByChild?: ReadonlyMap<string, string> | Record<string, string>;
}

/**
 * Builds the flat DFS visual order of visible task nodes for ArrowUp/ArrowDown keyboard navigation.
 * Respects collapsed branches, search filters, cycles, and shared secondary DAG references.
 */
export function buildLinearTreeTaskOrder({
  rootIds,
  childrenByParent,
  collapsedIds,
  visibleIds,
  primaryParentByChild,
}: LinearTreeOrderInput): string[] {
  const ordered: string[] = [];
  const emitted = new Set<string>();

  const visit = (taskId: string, ancestors: Set<string>, isSecondaryRef: boolean) => {
    if (visibleIds && !visibleIds.has(taskId)) return;
    if (ancestors.has(taskId)) return;

    if (!emitted.has(taskId)) {
      emitted.add(taskId);
      ordered.push(taskId);
    }

    if (isSecondaryRef || collapsedIds?.has(taskId)) return;

    const nextAncestors = new Set(ancestors);
    nextAncestors.add(taskId);

    for (const childId of getChildrenList(childrenByParent, taskId)) {
      if (visibleIds && !visibleIds.has(childId)) continue;
      if (nextAncestors.has(childId)) continue;
      const primaryParent = getPrimaryParent(primaryParentByChild, childId);
      const childIsSecondaryRef = primaryParent !== undefined && primaryParent !== taskId;
      visit(childId, nextAncestors, childIsSecondaryRef);
    }
  };

  for (const rootId of rootIds) {
    visit(rootId, new Set(), false);
  }

  return ordered;
}

/**
 * Resolves the next or previous task ID in a linear visible tree sequence.
 */
export function resolveAdjacentTaskId(
  orderedIds: ReadonlyArray<string>,
  currentId: string | null | undefined,
  direction: "next" | "prev"
): string | null {
  if (orderedIds.length === 0) return null;
  const idx = currentId ? orderedIds.indexOf(currentId) : -1;
  if (idx === -1) {
    return direction === "next" ? orderedIds[0] : orderedIds[orderedIds.length - 1];
  }
  const nextIdx =
    direction === "next"
      ? Math.min(orderedIds.length - 1, idx + 1)
      : Math.max(0, idx - 1);
  return orderedIds[nextIdx];
}

function stringArraysEqual(a: ReadonlyArray<string>, b: ReadonlyArray<string>): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

function normalizedNumber(value: number, fallback = 0): number {
  const num = Number(value);
  return Number.isFinite(num) ? num : fallback;
}

/**
 * Extracts the baseline editable form state from a `TaskNode`.
 */
export function taskNodeToFormDraft(task: TaskNode): TaskFormDraft {
  const meta = task.metadata ?? {};
  return {
    title: task.title,
    description: task.description,
    acceptanceCriteria: String(meta.acceptance_criteria ?? ""),
    roleTag: String(meta.role_tag ?? ""),
    runtimeHint: String(meta.runtime_hint ?? ""),
    connectorProfileId: String(meta.connector_profile_id ?? ""),
    modelOverride: String(meta.model ?? ""),
    effortOverride: (meta.effort as ReasoningEffort | undefined) ?? "",
    status: task.status,
    priority: task.priority,
    isolationMode: task.isolation_mode,
    approvalPolicy: task.approval_policy,
    preferredProvider: task.preferred_provider ?? "",
    writeScope: [...task.write_scope],
    readScope: [...task.read_scope],
    contextDocIds: [...task.context_doc_ids],
    discMode: task.discovery_policy.mode,
    groupId: String(meta.group_id ?? ""),
    maxMessages: task.discovery_policy.max_messages_per_run,
    allowedRoles: Array.isArray(meta.allowed_roles) ? [...(meta.allowed_roles as string[])] : [],
    allowDirectPeer: task.discovery_policy.allow_direct_peer_messaging,
  };
}

/**
 * Compares the current inspector form draft against the persisted `TaskNode` baseline.
 */
export function isTaskFormDirty(task: TaskNode, draft: TaskFormDraft): boolean {
  const base = taskNodeToFormDraft(task);
  return (
    draft.title !== base.title ||
    draft.description !== base.description ||
    draft.acceptanceCriteria !== base.acceptanceCriteria ||
    draft.roleTag !== base.roleTag ||
    draft.runtimeHint !== base.runtimeHint ||
    draft.connectorProfileId !== base.connectorProfileId ||
    draft.modelOverride !== base.modelOverride ||
    draft.effortOverride !== base.effortOverride ||
    draft.status !== base.status ||
    normalizedNumber(draft.priority, 0) !== normalizedNumber(base.priority, 0) ||
    draft.isolationMode !== base.isolationMode ||
    draft.approvalPolicy !== base.approvalPolicy ||
    draft.preferredProvider !== base.preferredProvider ||
    !stringArraysEqual(draft.writeScope, base.writeScope) ||
    !stringArraysEqual(draft.readScope, base.readScope) ||
    !stringArraysEqual(draft.contextDocIds, base.contextDocIds) ||
    draft.discMode !== base.discMode ||
    draft.groupId !== base.groupId ||
    normalizedNumber(draft.maxMessages, 20) !== normalizedNumber(base.maxMessages, 20) ||
    !stringArraysEqual(draft.allowedRoles, base.allowedRoles) ||
    draft.allowDirectPeer !== base.allowDirectPeer
  );
}

/**
 * Compares draft title/content against a persisted `MasterContextDoc`.
 */
export function isContextDocDirty(
  doc: (Pick<MasterContextDoc, "title" | "content"> & { tags?: string[] }) | null | undefined,
  draft: ContextDocDraft
): boolean {
  if (!doc) return false;
  if (draft.title !== doc.title || draft.content !== doc.content) return true;
  if (draft.tags !== undefined && Array.isArray(doc.tags) && !stringArraysEqual(draft.tags, doc.tags)) {
    return true;
  }
  return false;
}
