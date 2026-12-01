import type {
  ApprovalRequest,
  CompiledPlan,
  ExecutionWave,
  RunStatus,
  RunStep,
  TaskEdge,
  TaskNode,
  TaskStatus,
  WaveLane,
} from "../types";
import { resolveReadableTaskTitle } from "./taskTitle";

export type ExecutionStackDirection = "pop_order" | "bottom_up";

export type StackFramePosition = "single" | "top" | "middle" | "bottom";

export type StackFrameRole =
  | "leaf_entry"
  | "intermediate_rollup"
  | "root_rollup"
  | "serial_deferred"
  | "single";

export type StackFrameRuntimeState =
  | "planned"
  | "popped"
  | "active"
  | "waiting_approval"
  | "queued"
  | "failed";

export interface ExecutionStackTaskRef {
  taskId: string;
  title: string;
  stepNumber: number | null;
}

export interface ExecutionStackLane {
  lane: WaveLane;
  taskId: string;
  title: string;
  task?: TaskNode;
  step?: RunStep;
  effectiveStatus: TaskStatus;
  stepNumber: number;
  isLeaf: boolean;
  isEntryRoot: boolean;
  requiresHumanConfirmation: boolean;
  hasPendingApproval: boolean;
  dependsOn: ExecutionStackTaskRef[];
  unlocks: ExecutionStackTaskRef[];
}

export interface ExecutionStackFrame {
  wave: ExecutionWave;
  waveIndex: number;
  stepNumber: number;
  totalSteps: number;
  stackDepthFromBase: number;
  stackPosition: StackFramePosition;
  role: StackFrameRole;
  parallelCount: number;
  isSerialBarrier: boolean;
  barrierReason: string | null;
  formattedBarrierReason: string | null;
  requiresHumanGate: boolean;
  lanes: ExecutionStackLane[];
  runtimeState: StackFrameRuntimeState;
  doneCount: number;
  failedCount: number;
  inReviewCount: number;
  pendingApprovalCount: number;
}

export interface ExecutionStackModel {
  direction: ExecutionStackDirection;
  totalSteps: number;
  totalTasks: number;
  hasRuntime: boolean;
  hasSerialBarrier: boolean;
  activeStepNumber: number | null;
  poppedFrameCount: number;
  frames: ExecutionStackFrame[];
}

export interface BuildExecutionStackInput {
  plan: CompiledPlan;
  tasks: readonly TaskNode[];
  edges: readonly TaskEdge[];
  steps?: readonly RunStep[];
  runId?: string | null;
  currentWave?: number;
  runStatus?: RunStatus;
  approvals?: readonly ApprovalRequest[];
  direction?: ExecutionStackDirection;
}

export type TaskTitleEntry =
  | string
  | (Pick<TaskNode, "title"> & Partial<Pick<TaskNode, "description" | "metadata">>);
export type TaskTitleLookup =
  | ReadonlyMap<string, TaskTitleEntry>
  | Readonly<Record<string, TaskTitleEntry>>;

function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function extractTitle(entry: TaskTitleEntry | undefined): string | null {
  if (!entry) return null;
  if (typeof entry === "string") {
    const trimmed = entry.trim();
    return trimmed.length > 0 ? trimmed : null;
  }
  const raw = entry.title.trim();
  const hasGenerated =
    typeof entry.metadata?.conversation_generated_title === "string" &&
    entry.metadata.conversation_generated_title.trim().length > 0;
  if (!raw && !hasGenerated) return null;
  return resolveReadableTaskTitle({
    title: entry.title,
    description: entry.description ?? "",
    metadata: entry.metadata ?? {},
  }).displayTitle;
}

/**
 * Replaces raw task IDs inside a compiler `barrier_reason` with human-readable
 * titles formatted as `「title」`, while preserving any unresolvable text verbatim.
 */
export function formatBarrierReason(
  reason: string | null | undefined,
  taskMap: TaskTitleLookup
): string {
  if (!reason) return "";

  const titleById = new Map<string, string>();
  if (taskMap instanceof Map) {
    for (const [id, entry] of taskMap.entries()) {
      const title = extractTitle(entry);
      if (id.trim().length > 0 && title) {
        titleById.set(id, title);
      }
    }
  } else {
    for (const [id, entry] of Object.entries(taskMap)) {
      const title = extractTitle(entry);
      if (id.trim().length > 0 && title) {
        titleById.set(id, title);
      }
    }
  }

  if (titleById.size === 0) return reason;

  // Longest IDs first so prefix IDs (e.g. `task-1`) cannot shadow longer ones (`task-10`).
  const sortedIds = Array.from(titleById.keys()).sort((a, b) => b.length - a.length);
  const alt = sortedIds.map(escapeRegExp).join("|");
  const pattern = new RegExp(
    `'(${alt})'|"(${alt})"|(?<![A-Za-z0-9_-])(${alt})(?![A-Za-z0-9_-])`,
    "g"
  );

  return reason.replace(
    pattern,
    (match, singleQuoted?: string, doubleQuoted?: string, bare?: string) => {
      const id = singleQuoted ?? doubleQuoted ?? bare;
      if (!id) return match;
      const title = titleById.get(id);
      return title ? `「${title}」` : match;
    }
  );
}

/**
 * Orders stack frames deterministically according to the requested display direction:
 * - `"pop_order"` (default): ascending by `stepNumber` (top frame #1 executes & pops first down to #N).
 * - `"bottom_up"`: descending by `stepNumber` (root frame #N at top, leaf frame #1 at bottom pushing up).
 */
export function orderStackFrames(
  frames: readonly ExecutionStackFrame[],
  direction: ExecutionStackDirection = "pop_order"
): ExecutionStackFrame[] {
  return [...frames].sort((a, b) =>
    direction === "bottom_up"
      ? b.stepNumber - a.stepNumber || b.waveIndex - a.waveIndex
      : a.stepNumber - b.stepNumber || a.waveIndex - b.waveIndex
  );
}

function resolveStackPosition(idx: number, totalSteps: number): StackFramePosition {
  if (totalSteps <= 1) return "single";
  if (idx === 0) return "top";
  if (idx === totalSteps - 1) return "bottom";
  return "middle";
}

function resolveStackRole(
  idx: number,
  totalSteps: number,
  wave: ExecutionWave
): StackFrameRole {
  if (totalSteps <= 1) return "single";
  if (wave.is_serial_barrier) return "serial_deferred";
  if (idx === 0) return "leaf_entry";
  if (idx === totalSteps - 1) return "root_rollup";
  return "intermediate_rollup";
}

function resolveFrameRuntimeState(params: {
  hasRuntime: boolean;
  waveIndex: number;
  currentWave?: number;
  runStatus?: RunStatus;
  totalLanes: number;
  doneCount: number;
  failedCount: number;
  inReviewCount: number;
  pendingApprovalCount: number;
  activeWorkCount: number;
  unfinishedNonReviewCount: number;
}): StackFrameRuntimeState {
  const {
    hasRuntime,
    waveIndex,
    currentWave,
    runStatus,
    totalLanes,
    doneCount,
    failedCount,
    inReviewCount,
    pendingApprovalCount,
    activeWorkCount,
    unfinishedNonReviewCount,
  } = params;

  if (!hasRuntime) return "planned";

  const isCurrentWave = currentWave !== undefined && waveIndex === currentWave;
  const allDone = totalLanes > 0 && doneCount === totalLanes;

  if (failedCount > 0 || (runStatus === "failed" && isCurrentWave && !allDone)) {
    return "failed";
  }

  if (runStatus === "pending") {
    return "queued";
  }

  if (
    runStatus === "completed" ||
    allDone ||
    (currentWave !== undefined && waveIndex < currentWave)
  ) {
    return "popped";
  }

  if (isCurrentWave) {
    if (runStatus === "waiting_approval") {
      return "waiting_approval";
    }
    if (
      (pendingApprovalCount > 0 || inReviewCount > 0) &&
      activeWorkCount === 0 &&
      unfinishedNonReviewCount === 0
    ) {
      return "waiting_approval";
    }
    if (runStatus === "running" || runStatus === "paused") {
      return "active";
    }
    if (runStatus === "cancelled") {
      return "queued";
    }
    if (activeWorkCount > 0) {
      return "active";
    }
    return "queued";
  }

  if (currentWave === undefined) {
    if (pendingApprovalCount > 0 || (inReviewCount > 0 && activeWorkCount === 0)) {
      return "waiting_approval";
    }
    if (activeWorkCount > 0) {
      return "active";
    }
  }

  return "queued";
}

function compareTaskRefs(a: ExecutionStackTaskRef, b: ExecutionStackTaskRef): number {
  const stepA = a.stepNumber ?? Number.MAX_SAFE_INTEGER;
  const stepB = b.stepNumber ?? Number.MAX_SAFE_INTEGER;
  if (stepA !== stepB) return stepA - stepB;
  const titleCmp = a.title.localeCompare(b.title);
  if (titleCmp !== 0) return titleCmp;
  return a.taskId.localeCompare(b.taskId);
}

/**
 * Builds a deterministic Execution Stack model from a `CompiledPlan`, workspace tasks/edges,
 * and optional live runtime state (`steps`, `currentWave`, `runStatus`, `approvals`).
 *
 * Strictly follows Lokiro's Bottom-Up execution semantics (`crates/lokiro-core/src/compiler.rs`):
 * - Stored `TaskEdge` direction is Parent -> Child (`edge.from_task_id = parent`, `edge.to_task_id = child`),
 *   along with `task.parent_task_id = parent`.
 * - Execution flows Child -> Parent (`Wave 0` executes bottom leaves first; `Wave N-1` performs root roll-up).
 */
export function buildExecutionStack(
  input: BuildExecutionStackInput
): ExecutionStackModel {
  const {
    plan,
    tasks,
    edges,
    steps,
    runId,
    currentWave,
    runStatus,
    approvals,
    direction = "pop_order",
  } = input;

  const taskMap = new Map<string, TaskNode>();
  for (const task of tasks) {
    taskMap.set(task.id, task);
  }

  const sortedWaves = [...plan.waves].sort((a, b) => a.wave_index - b.wave_index);
  const totalSteps = sortedWaves.length;

  // Scope causal edges strictly to tasks included in the compiled plan.
  const includedSet = new Set<string>(plan.included_task_ids);
  const stepNumberByTask = new Map<string, number>();
  for (const wave of sortedWaves) {
    const stepNumber = wave.wave_index + 1;
    for (const lane of wave.lanes) {
      includedSet.add(lane.task_id);
      stepNumberByTask.set(lane.task_id, stepNumber);
    }
  }

  // Build Bottom-Up causal graph:
  // Stored Parent -> Child means execution Child -> Parent:
  //   parent.dependsOn includes child
  //   child.unlocks includes parent
  const dependsOnByTask = new Map<string, Set<string>>();
  const unlocksByTask = new Map<string, Set<string>>();
  for (const id of includedSet) {
    dependsOnByTask.set(id, new Set());
    unlocksByTask.set(id, new Set());
  }

  const recordParentChild = (parentId: string, childId: string) => {
    if (parentId === childId) return;
    if (!includedSet.has(parentId) || !includedSet.has(childId)) return;
    dependsOnByTask.get(parentId)?.add(childId);
    unlocksByTask.get(childId)?.add(parentId);
  };

  for (const edge of edges) {
    if (plan.workspace_id && edge.workspace_id && edge.workspace_id !== plan.workspace_id) {
      continue;
    }
    recordParentChild(edge.from_task_id, edge.to_task_id);
  }

  for (const id of includedSet) {
    const task = taskMap.get(id);
    if (task?.parent_task_id) {
      recordParentChild(task.parent_task_id, id);
    }
  }

  const entrySet = new Set<string>(plan.entry_task_ids);
  const leafSet = new Set<string>(plan.leaf_task_ids ?? []);
  const humanConfirmSet = new Set<string>(plan.human_confirm_task_ids ?? []);

  const stepByTask = new Map<string, RunStep>();
  if (steps) {
    for (const step of steps) {
      if (runId && step.run_id && step.run_id !== runId) continue;
      stepByTask.set(step.task_id, step);
    }
  }

  const pendingApprovalsByTask = new Map<string, number>();
  if (approvals) {
    for (const approval of approvals) {
      if (approval.status !== "pending" || !approval.task_id) continue;
      if (runId && approval.run_id && approval.run_id !== runId) continue;
      pendingApprovalsByTask.set(
        approval.task_id,
        (pendingApprovalsByTask.get(approval.task_id) ?? 0) + 1
      );
    }
  }

  const hasRuntime =
    runStatus !== undefined ||
    currentWave !== undefined ||
    (steps !== undefined && steps.length > 0);

  const toTaskRef = (taskId: string): ExecutionStackTaskRef => ({
    taskId,
    title: extractTitle(taskMap.get(taskId)) ?? taskId,
    stepNumber: stepNumberByTask.get(taskId) ?? null,
  });

  const canonicalFrames: ExecutionStackFrame[] = sortedWaves.map((wave, idx) => {
    const stepNumber = wave.wave_index + 1;
    const stackDepthFromBase = Math.max(0, totalSteps - 1 - idx);
    const stackPosition = resolveStackPosition(idx, totalSteps);
    const role = resolveStackRole(idx, totalSteps, wave);

    let doneCount = 0;
    let failedCount = 0;
    let inReviewCount = 0;
    let pendingApprovalCount = 0;
    let activeWorkCount = 0;
    let unfinishedNonReviewCount = 0;

    const stackLanes: ExecutionStackLane[] = wave.lanes.map((lane) => {
      const task = taskMap.get(lane.task_id);
      const step = stepByTask.get(lane.task_id);
      const effectiveStatus: TaskStatus = step?.status ?? task?.status ?? "backlog";
      const lanePendingCount = pendingApprovalsByTask.get(lane.task_id) ?? 0;

      if (effectiveStatus === "done") {
        doneCount += 1;
      } else if (effectiveStatus === "failed") {
        failedCount += 1;
      } else if (effectiveStatus === "in_review") {
        inReviewCount += 1;
      } else if (effectiveStatus === "running" || effectiveStatus === "claimed") {
        activeWorkCount += 1;
      } else if (effectiveStatus !== "cancelled") {
        unfinishedNonReviewCount += 1;
      }
      pendingApprovalCount += lanePendingCount;

      const dependsOn = Array.from(dependsOnByTask.get(lane.task_id) ?? [])
        .map(toTaskRef)
        .sort(compareTaskRefs);
      const unlocks = Array.from(unlocksByTask.get(lane.task_id) ?? [])
        .map(toTaskRef)
        .sort(compareTaskRefs);

      const isLeaf =
        lane.is_leaf ??
        (leafSet.size > 0 ? leafSet.has(lane.task_id) : dependsOn.length === 0);

      const requiresHumanConfirmation = Boolean(
        lane.requires_human_confirmation || humanConfirmSet.has(lane.task_id)
      );

      return {
        lane,
        taskId: lane.task_id,
        title: extractTitle(task) ?? lane.task_id,
        task,
        step,
        effectiveStatus,
        stepNumber,
        isLeaf,
        isEntryRoot: entrySet.has(lane.task_id),
        requiresHumanConfirmation,
        hasPendingApproval: lanePendingCount > 0,
        dependsOn,
        unlocks,
      };
    });

    const runtimeState = resolveFrameRuntimeState({
      hasRuntime,
      waveIndex: wave.wave_index,
      currentWave,
      runStatus,
      totalLanes: stackLanes.length,
      doneCount,
      failedCount,
      inReviewCount,
      pendingApprovalCount,
      activeWorkCount,
      unfinishedNonReviewCount,
    });

    const barrierReason = wave.barrier_reason ?? null;
    const formattedBarrierReason = barrierReason
      ? formatBarrierReason(barrierReason, taskMap)
      : null;

    return {
      wave,
      waveIndex: wave.wave_index,
      stepNumber,
      totalSteps,
      stackDepthFromBase,
      stackPosition,
      role,
      parallelCount: stackLanes.length,
      isSerialBarrier: wave.is_serial_barrier,
      barrierReason,
      formattedBarrierReason,
      requiresHumanGate: stackLanes.some((l) => l.requiresHumanConfirmation),
      lanes: stackLanes,
      runtimeState,
      doneCount,
      failedCount,
      inReviewCount,
      pendingApprovalCount,
    };
  });

  const activeFrame = canonicalFrames.find(
    (frame) =>
      frame.runtimeState === "active" ||
      frame.runtimeState === "waiting_approval" ||
      frame.runtimeState === "failed"
  );
  const poppedFrameCount = canonicalFrames.filter(
    (frame) => frame.runtimeState === "popped"
  ).length;

  return {
    direction,
    totalSteps,
    totalTasks: includedSet.size,
    hasRuntime,
    hasSerialBarrier: canonicalFrames.some((frame) => frame.isSerialBarrier),
    activeStepNumber: activeFrame?.stepNumber ?? null,
    poppedFrameCount,
    frames: orderStackFrames(canonicalFrames, direction),
  };
}
