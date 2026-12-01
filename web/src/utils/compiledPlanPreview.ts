import type {
  AgentProvider,
  CompiledPlan,
  ConnectorProfile,
  DiagnosticSeverity,
  DiscoveryMode,
  IsolationMode,
  MasterContextDoc,
  ProviderModelPreset,
  ReasoningEffort,
  TaskAuthorType,
  TaskNode,
  TaskStatus,
  Workspace,
} from "../types";
import { DEFAULT_PROVIDER_PRESETS, findProviderPreset, readStr } from "./modelPresets";

export type PreviewLocale = "zh" | "en";

export type LaneExecutionAction =
  | "execute"
  | "skip_done"
  | "reset_rerun"
  | "auto_decompose";

export type LaneRole = "leaf" | "rollup";

export type ModelConfigSource =
  | "task"
  | "orchestrator"
  | "profile"
  | "preset"
  | "auto";

export interface WorkspacePreviewMeta {
  id: string;
  name: string;
  rootPath: string;
  defaultIsolation: IsolationMode;
}

export interface OrchestratorOverrideInput {
  provider?: AgentProvider | "" | null;
  model?: string | null;
  effort?: ReasoningEffort | "" | null;
}

export interface EffectiveModelConfig {
  provider: AgentProvider | null;
  providerSource: ModelConfigSource;
  model: string | null;
  modelSource: ModelConfigSource;
  effort: ReasoningEffort | null;
  effortSource: ModelConfigSource;
  profileName: string | null;
}

export interface TaskRefSummary {
  id: string;
  title: string;
  shortId: string;
  waveIndex: number | null;
}

export interface DocRefSummary {
  id: string;
  title: string;
  slug: string;
  pinned: boolean;
}

export interface FormattedChannelLabel {
  rawName: string;
  displayName: string;
  kind: "task" | "handoff" | "wave" | "workspace" | "custom";
}

export interface LanePreviewItem {
  laneIndex: number;
  waveIndex: number;
  taskId: string;
  title: string;
  shortId: string;
  status: TaskStatus;
  authorType: TaskAuthorType;
  role: LaneRole;
  action: LaneExecutionAction;
  willReset: boolean;
  willAutoDecompose: boolean;
  requiresHumanConfirmation: boolean;
  isolationMode: IsolationMode;
  writeScope: string[];
  isSharedLockEmptyScopeRisk: boolean;
  worktreeBranch: string | null;
  effectiveModel: EffectiveModelConfig;
  pinnedDocCount: number;
  scopedDocCount: number;
  totalContextDocCount: number;
  upstreamHandoffCount: number;
  upstreamHandoffTitles: string[];
  diagnosticSeverities: DiagnosticSeverity[];
}

export interface WavePreviewItem {
  waveIndex: number;
  isSerialBarrier: boolean;
  rawBarrierReason: string | null;
  barrierReason: string | null;
  lanes: LanePreviewItem[];
}

export interface DiagnosticPreviewItem {
  code: string;
  severity: DiagnosticSeverity;
  rawMessage: string;
  formattedMessage: string;
  taskIds: string[];
  tasks: TaskRefSummary[];
}

export interface ContextPlanPreviewItem {
  taskId: string;
  taskTitle: string;
  shortId: string;
  waveIndex: number | null;
  pinnedDocs: DocRefSummary[];
  scopedDocs: DocRefSummary[];
  upstreamHandoffs: TaskRefSummary[];
}

export interface ChannelPreviewItem {
  rawName: string;
  displayName: string;
  kind: FormattedChannelLabel["kind"];
  topic: string;
  messageBudget: number;
  participants: TaskRefSummary[];
}

export interface VisibilityPreviewItem {
  taskId: string;
  taskTitle: string;
  shortId: string;
  waveIndex: number | null;
  discoveryMode: DiscoveryMode;
  visiblePeers: TaskRefSummary[];
  visibleChannels: FormattedChannelLabel[];
}

export interface PlanKpiSummary {
  waveCount: number;
  totalTasks: number;
  executeCount: number;
  directExecuteCount: number;
  skipDoneCount: number;
  resetRerunCount: number;
  autoDecomposeCount: number;
  leafCount: number;
  rollupCount: number;
  humanConfirmCount: number;
  serialBarrierCount: number;
  errorCount: number;
  warningCount: number;
  infoCount: number;
  contextDocCount: number;
  pinnedDocCount: number;
  channelCount: number;
}

export interface CompiledPlanPreviewInput {
  plan: CompiledPlan;
  tasks: TaskNode[];
  docs: MasterContextDoc[];
  workspaces?: Workspace[];
  activeWorkspace?: Workspace | null;
  profiles?: ConnectorProfile[];
  presets?: ProviderModelPreset[];
  resetDoneTasks: boolean;
  orchestratorOverride?: OrchestratorOverrideInput;
  locale?: PreviewLocale;
}

export interface CompiledPlanPreviewModel {
  workspace: WorkspacePreviewMeta;
  entryTasks: TaskRefSummary[];
  kpis: PlanKpiSummary;
  resettableTasksCount: number;
  unexpandedHumanLeafIds: string[];
  diagnostics: DiagnosticPreviewItem[];
  waves: WavePreviewItem[];
  contextPlanRows: ContextPlanPreviewItem[];
  channels: ChannelPreviewItem[];
  visibilityRows: VisibilityPreviewItem[];
}

const UUID_PATTERN =
  /\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b/gi;

const RESETTABLE_STATUSES = new Set<TaskStatus>([
  "done",
  "failed",
  "in_review",
  "blocked",
]);

export function shortTaskId(id: string): string {
  return id.slice(0, 8);
}

export function isResettableTaskStatus(status?: TaskStatus | null): boolean {
  return Boolean(status && RESETTABLE_STATUSES.has(status));
}

export function formatTaskDisplayLabel(
  taskId: string,
  taskMap: Map<string, TaskNode>,
  includeShortId = false
): string {
  const task = taskMap.get(taskId);
  const title = task?.title?.trim();
  const short = shortTaskId(taskId);
  if (title) {
    return includeShortId ? `${title} (${short})` : title;
  }
  return taskId.length > 12 ? short : taskId;
}

function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/**
 * Formats raw task UUIDs / known task IDs and channel references embedded inside
 * diagnostics, barrier reasons, or channel topics into readable task labels while
 * avoiding double-formatting strings that already contain `Title (shortId)`.
 */
export function formatTextWithTaskTitles(
  text: string,
  taskMap: Map<string, TaskNode>
): string {
  if (!text || taskMap.size === 0) return text;

  // 1. Replace handoff:<a>-><b> references first
  let out = text.replace(
    /\bhandoff:([^\s,'"\])]+)->([^\s,'"\])]+)/g,
    (full, fromId: string, toId: string) => {
      if (!taskMap.has(fromId) && !taskMap.has(toId)) return full;
      const fromLabel = formatTaskDisplayLabel(fromId, taskMap, false);
      const toLabel = formatTaskDisplayLabel(toId, taskMap, false);
      return `handoff:${fromLabel} → ${toLabel}`;
    }
  );

  // 2. Replace task:<id> references
  out = out.replace(/\btask:([^\s,'"\])]+)/g, (full, taskId: string) => {
    if (!taskMap.has(taskId)) return full;
    return `task:${formatTaskDisplayLabel(taskId, taskMap, false)}`;
  });

  // 3. Replace full UUIDs matching known tasks
  out = out.replace(UUID_PATTERN, (match, offset: number, source: string) => {
    const task = taskMap.get(match);
    if (!task) return match;
    const title = task.title.trim();
    if (!title) return match;
    const before = source.slice(0, offset);
    if (before.endsWith(`${title} (`)) {
      return shortTaskId(match);
    }
    return `${title} (${shortTaskId(match)})`;
  });

  // 4. Replace known non-UUID task IDs safely (longest first to avoid partial hits)
  const nonUuidIds = Array.from(taskMap.keys())
    .filter((id) => !/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(id))
    .sort((a, b) => b.length - a.length);

  for (const id of nonUuidIds) {
    const task = taskMap.get(id);
    const title = task?.title?.trim();
    if (!title || title === id) continue;
    const escaped = escapeRegExp(id);
    const label = `${title} (${shortTaskId(id)})`;

    if (id.length >= 6) {
      const re = new RegExp(`(^|[^A-Za-z0-9_-])(${escaped})(?=$|[^A-Za-z0-9_-])`, "g");
      out = out.replace(re, (full, prefix: string, _matched: string, offset: number, source: string) => {
        const beforeMatch = source.slice(0, offset + prefix.length);
        if (beforeMatch.endsWith(`${title} (`)) {
          return full;
        }
        return `${prefix}${label}`;
      });
    } else {
      // Short IDs (e.g. "a", "t1") are only replaced inside quotes/brackets/arrows to avoid corrupting prose
      const quotedRe = new RegExp(`(['"\\[])${escaped}(['"\\]])`, "g");
      out = out.replace(quotedRe, `$1${label}$2`);
    }
  }

  return out;
}

export function formatChannelName(
  channelName: string,
  taskMap: Map<string, TaskNode>,
  locale: PreviewLocale = "zh"
): FormattedChannelLabel {
  if (channelName.startsWith("handoff:")) {
    const rest = channelName.slice("handoff:".length);
    const arrowIdx = rest.indexOf("->");
    if (arrowIdx !== -1) {
      const fromId = rest.slice(0, arrowIdx);
      const toId = rest.slice(arrowIdx + 2);
      const fromLabel = formatTaskDisplayLabel(fromId, taskMap, false);
      const toLabel = formatTaskDisplayLabel(toId, taskMap, false);
      return {
        rawName: channelName,
        displayName:
          locale === "zh"
            ? `交接：${fromLabel} → ${toLabel}`
            : `Handoff: ${fromLabel} → ${toLabel}`,
        kind: "handoff",
      };
    }
  }

  if (channelName.startsWith("task:")) {
    const taskId = channelName.slice("task:".length);
    const label = formatTaskDisplayLabel(taskId, taskMap, false);
    return {
      rawName: channelName,
      displayName: locale === "zh" ? `任务：${label}` : `Task: ${label}`,
      kind: "task",
    };
  }

  if (channelName.startsWith("wave:")) {
    const num = Number(channelName.slice("wave:".length));
    if (!Number.isNaN(num)) {
      return {
        rawName: channelName,
        displayName:
          locale === "zh" ? `波次 ${num + 1} 协同` : `Wave ${num + 1} Sync`,
        kind: "wave",
      };
    }
  }

  if (channelName === "workspace:run") {
    return {
      rawName: channelName,
      displayName: locale === "zh" ? "工作区全局频道" : "Workspace Run",
      kind: "workspace",
    };
  }

  return {
    rawName: channelName,
    displayName: formatTextWithTaskTitles(channelName, taskMap),
    kind: "custom",
  };
}

export function resolveLaneExecutionAction(
  task: TaskNode | undefined,
  isLeaf: boolean,
  createdByType: TaskAuthorType | undefined,
  resetDoneTasks: boolean
): {
  action: LaneExecutionAction;
  willReset: boolean;
  willAutoDecompose: boolean;
} {
  const status = task?.status ?? "backlog";
  const author: TaskAuthorType = createdByType ?? task?.created_by_type ?? "human";
  const isUnexpandedHumanLeaf = isLeaf && author === "human";

  if (status === "done" && !resetDoneTasks) {
    return {
      action: "skip_done",
      willReset: false,
      willAutoDecompose: false,
    };
  }

  if (resetDoneTasks && isResettableTaskStatus(status)) {
    return {
      action: "reset_rerun",
      willReset: true,
      willAutoDecompose: isUnexpandedHumanLeaf,
    };
  }

  if (isUnexpandedHumanLeaf) {
    return {
      action: "auto_decompose",
      willReset: false,
      willAutoDecompose: true,
    };
  }

  return {
    action: "execute",
    willReset: false,
    willAutoDecompose: false,
  };
}

export function resolveEffectiveModelConfig(
  task: TaskNode | undefined,
  orchestratorOverride: OrchestratorOverrideInput | undefined,
  profiles: ConnectorProfile[] = [],
  presets: ProviderModelPreset[] = DEFAULT_PROVIDER_PRESETS
): EffectiveModelConfig {
  const explicitProfileId = readStr(task?.metadata?.connector_profile_id);
  const explicitProfile = explicitProfileId
    ? profiles.find((p) => p.id === explicitProfileId)
    : undefined;

  const taskProvider = task?.preferred_provider ?? null;
  const overrideProvider =
    orchestratorOverride?.provider && orchestratorOverride.provider.length > 0
      ? orchestratorOverride.provider
      : null;

  let provider: AgentProvider | null = null;
  let providerSource: ModelConfigSource = "auto";
  if (taskProvider) {
    provider = taskProvider;
    providerSource = "task";
  } else if (explicitProfile?.provider) {
    provider = explicitProfile.provider;
    providerSource = "profile";
  } else if (overrideProvider) {
    provider = overrideProvider;
    providerSource = "orchestrator";
  } else {
    const firstEnabled = profiles.find((p) => p.enabled);
    if (firstEnabled) {
      provider = firstEnabled.provider;
      providerSource = "profile";
    }
  }

  const matchingProfile =
    explicitProfile ??
    (provider ? profiles.find((p) => p.enabled && p.provider === provider) : undefined);

  const preset = provider ? findProviderPreset(presets, provider) : undefined;

  const taskModel = readStr(task?.metadata?.model);
  const overrideModel = readStr(orchestratorOverride?.model);
  const profileModel = readStr(matchingProfile?.model);
  const presetModel = readStr(preset?.default_model);

  let model: string | null = null;
  let modelSource: ModelConfigSource = "auto";
  if (taskModel) {
    model = taskModel;
    modelSource = "task";
  } else if (overrideModel) {
    model = overrideModel;
    modelSource = "orchestrator";
  } else if (profileModel) {
    model = profileModel;
    modelSource = "profile";
  } else if (presetModel) {
    model = presetModel;
    modelSource = "preset";
  }

  const taskEffort = readStr(task?.metadata?.effort) as ReasoningEffort | undefined;
  const overrideEffort = readStr(orchestratorOverride?.effort) as ReasoningEffort | undefined;
  const profileEffort = readStr(matchingProfile?.effort) as ReasoningEffort | undefined;
  const presetEffort = readStr(preset?.default_effort) as ReasoningEffort | undefined;

  let effort: ReasoningEffort | null = null;
  let effortSource: ModelConfigSource = "auto";
  if (taskEffort) {
    effort = taskEffort;
    effortSource = "task";
  } else if (overrideEffort) {
    effort = overrideEffort;
    effortSource = "orchestrator";
  } else if (profileEffort) {
    effort = profileEffort;
    effortSource = "profile";
  } else if (presetEffort) {
    effort = presetEffort;
    effortSource = "preset";
  }

  return {
    provider,
    providerSource,
    model,
    modelSource,
    effort,
    effortSource,
    profileName: matchingProfile?.name ?? null,
  };
}

export function buildCompiledPlanPreview(
  input: CompiledPlanPreviewInput
): CompiledPlanPreviewModel {
  const {
    plan,
    tasks,
    docs,
    workspaces = [],
    activeWorkspace = null,
    profiles = [],
    presets = DEFAULT_PROVIDER_PRESETS,
    resetDoneTasks,
    orchestratorOverride,
    locale = "zh",
  } = input;

  const taskMap = new Map(tasks.map((item) => [item.id, item]));
  const docMap = new Map(docs.map((item) => [item.id, item]));

  const matchedWorkspace =
    workspaces.find((ws) => ws.id === plan.workspace_id) ??
    (activeWorkspace && activeWorkspace.id === plan.workspace_id
      ? activeWorkspace
      : activeWorkspace);

  const workspace: WorkspacePreviewMeta = {
    id: matchedWorkspace?.id ?? plan.workspace_id,
    name: matchedWorkspace?.name ?? plan.workspace_id,
    rootPath: matchedWorkspace?.root_path ?? "",
    defaultIsolation: matchedWorkspace?.default_isolation ?? "git_worktree",
  };

  const waveIndexByTask = new Map<string, number>();
  for (const wave of plan.waves) {
    for (const lane of wave.lanes) {
      waveIndexByTask.set(lane.task_id, wave.wave_index);
    }
  }

  const toTaskRef = (taskId: string): TaskRefSummary => ({
    id: taskId,
    title: formatTaskDisplayLabel(taskId, taskMap, false),
    shortId: shortTaskId(taskId),
    waveIndex: waveIndexByTask.get(taskId) ?? null,
  });

  const toDocRef = (docId: string): DocRefSummary => {
    const doc = docMap.get(docId);
    return {
      id: docId,
      title: doc?.title ?? doc?.slug ?? docId,
      slug: doc?.slug ?? docId,
      pinned: Boolean(doc?.pinned),
    };
  };

  const leafSet = new Set(plan.leaf_task_ids ?? []);
  const humanConfirmSet = new Set(plan.human_confirm_task_ids ?? []);
  const contextByTask = new Map(plan.context_plan.map((entry) => [entry.task_id, entry]));

  const diagnosticSeveritiesByTask = new Map<string, Set<DiagnosticSeverity>>();
  const diagnostics: DiagnosticPreviewItem[] = plan.diagnostics.map((d) => {
    for (const tid of d.task_ids) {
      let set = diagnosticSeveritiesByTask.get(tid);
      if (!set) {
        set = new Set<DiagnosticSeverity>();
        diagnosticSeveritiesByTask.set(tid, set);
      }
      set.add(d.severity);
    }
    return {
      code: d.code,
      severity: d.severity,
      rawMessage: d.message,
      formattedMessage: formatTextWithTaskTitles(d.message, taskMap),
      taskIds: d.task_ids,
      tasks: d.task_ids.map(toTaskRef),
    };
  });

  let directExecuteCount = 0;
  let skipDoneCount = 0;
  let resetRerunCount = 0;
  let autoDecomposeCount = 0;
  let leafCount = 0;
  let rollupCount = 0;
  let humanConfirmCount = 0;
  let serialBarrierCount = 0;

  const waves: WavePreviewItem[] = plan.waves.map((wave) => {
    if (wave.is_serial_barrier) {
      serialBarrierCount += 1;
    }
    const lanes: LanePreviewItem[] = wave.lanes.map((lane) => {
      const task = taskMap.get(lane.task_id);
      const isLeaf =
        typeof lane.is_leaf === "boolean" ? lane.is_leaf : leafSet.has(lane.task_id);
      const role: LaneRole = isLeaf ? "leaf" : "rollup";
      const authorType: TaskAuthorType =
        lane.created_by_type ?? task?.created_by_type ?? "human";
      const requiresHumanConfirmation = Boolean(
        lane.requires_human_confirmation || humanConfirmSet.has(lane.task_id)
      );
      const { action, willReset, willAutoDecompose } = resolveLaneExecutionAction(
        task,
        isLeaf,
        authorType,
        resetDoneTasks
      );

      if (action === "execute") directExecuteCount += 1;
      if (action === "skip_done") skipDoneCount += 1;
      if (action === "reset_rerun") resetRerunCount += 1;
      if (willAutoDecompose) autoDecomposeCount += 1;

      if (isLeaf) leafCount += 1;
      else rollupCount += 1;
      if (requiresHumanConfirmation) humanConfirmCount += 1;

      const ctx = contextByTask.get(lane.task_id);
      const pinnedDocCount = ctx?.pinned_doc_ids.length ?? 0;
      const scopedDocCount = ctx?.doc_ids.length ?? 0;
      const uniqueDocsForLane = new Set<string>([
        ...(ctx?.pinned_doc_ids ?? []),
        ...(ctx?.doc_ids ?? []),
      ]);
      const upstreamIds = ctx?.upstream_handoff_task_ids ?? [];
      const effectiveModel = resolveEffectiveModelConfig(
        task,
        orchestratorOverride,
        profiles,
        presets
      );

      return {
        laneIndex: lane.lane_index,
        waveIndex: wave.wave_index,
        taskId: lane.task_id,
        title: formatTaskDisplayLabel(lane.task_id, taskMap, false),
        shortId: shortTaskId(lane.task_id),
        status: task?.status ?? "backlog",
        authorType,
        role,
        action,
        willReset,
        willAutoDecompose,
        requiresHumanConfirmation,
        isolationMode: lane.isolation_mode,
        writeScope: lane.write_scope,
        isSharedLockEmptyScopeRisk:
          lane.isolation_mode === "shared_lock" && lane.write_scope.length === 0,
        worktreeBranch: lane.worktree_branch ?? null,
        effectiveModel,
        pinnedDocCount,
        scopedDocCount,
        totalContextDocCount: uniqueDocsForLane.size,
        upstreamHandoffCount: upstreamIds.length,
        upstreamHandoffTitles: upstreamIds.map((uid) =>
          formatTaskDisplayLabel(uid, taskMap, false)
        ),
        diagnosticSeverities: Array.from(
          diagnosticSeveritiesByTask.get(lane.task_id) ?? []
        ),
      };
    });

    return {
      waveIndex: wave.wave_index,
      isSerialBarrier: wave.is_serial_barrier,
      rawBarrierReason: wave.barrier_reason ?? null,
      barrierReason: wave.barrier_reason
        ? formatTextWithTaskTitles(wave.barrier_reason, taskMap)
        : null,
      lanes,
    };
  });

  // If compilation failed with errors and produced 0 waves, derive leaf/confirm counts from plan metadata
  if (waves.length === 0 && plan.included_task_ids.length > 0) {
    leafCount = leafSet.size;
    rollupCount = Math.max(0, plan.included_task_ids.length - leafCount);
    humanConfirmCount = humanConfirmSet.size;
  }

  const resettableTasksCount = plan.included_task_ids.filter((id) =>
    isResettableTaskStatus(taskMap.get(id)?.status)
  ).length;

  const unexpandedHumanLeafIds = (plan.leaf_task_ids ?? []).filter((id) => {
    const item = taskMap.get(id);
    if (!item || (item.created_by_type ?? "human") !== "human") return false;
    return resetDoneTasks || item.status !== "done";
  });

  const uniqueContextDocs = new Set<string>();
  const uniquePinnedDocs = new Set<string>();
  const contextPlanRows: ContextPlanPreviewItem[] = plan.context_plan.map((entry) => {
    for (const did of entry.pinned_doc_ids) {
      uniquePinnedDocs.add(did);
      uniqueContextDocs.add(did);
    }
    for (const did of entry.doc_ids) {
      uniqueContextDocs.add(did);
    }
    return {
      taskId: entry.task_id,
      taskTitle: formatTaskDisplayLabel(entry.task_id, taskMap, false),
      shortId: shortTaskId(entry.task_id),
      waveIndex: waveIndexByTask.get(entry.task_id) ?? null,
      pinnedDocs: entry.pinned_doc_ids.map(toDocRef),
      scopedDocs: entry.doc_ids.map(toDocRef),
      upstreamHandoffs: entry.upstream_handoff_task_ids.map(toTaskRef),
    };
  });

  const channels: ChannelPreviewItem[] = plan.channels.map((ch) => {
    const formatted = formatChannelName(ch.name, taskMap, locale);
    return {
      rawName: ch.name,
      displayName: formatted.displayName,
      kind: formatted.kind,
      topic: formatTextWithTaskTitles(ch.topic, taskMap),
      messageBudget: ch.message_budget,
      participants: ch.participant_task_ids.map(toTaskRef),
    };
  });

  const visibilityRows: VisibilityPreviewItem[] = plan.visibility_matrix.map((vis) => ({
    taskId: vis.task_id,
    taskTitle: formatTaskDisplayLabel(vis.task_id, taskMap, false),
    shortId: shortTaskId(vis.task_id),
    waveIndex: waveIndexByTask.get(vis.task_id) ?? null,
    discoveryMode: vis.discovery_mode,
    visiblePeers: vis.visible_peer_task_ids.map(toTaskRef),
    visibleChannels: vis.visible_channels.map((ch) =>
      formatChannelName(ch, taskMap, locale)
    ),
  }));

  const errorCount = diagnostics.filter((d) => d.severity === "error").length;
  const warningCount = diagnostics.filter((d) => d.severity === "warning").length;
  const infoCount = diagnostics.filter((d) => d.severity === "info").length;

  const totalLanes = waves.reduce((acc, w) => acc + w.lanes.length, 0);
  const executeCount = Math.max(0, totalLanes - skipDoneCount);

  return {
    workspace,
    entryTasks: plan.entry_task_ids.map(toTaskRef),
    kpis: {
      waveCount: waves.length,
      totalTasks: plan.included_task_ids.length,
      executeCount,
      directExecuteCount,
      skipDoneCount,
      resetRerunCount,
      autoDecomposeCount,
      leafCount,
      rollupCount,
      humanConfirmCount,
      serialBarrierCount,
      errorCount,
      warningCount,
      infoCount,
      contextDocCount: uniqueContextDocs.size,
      pinnedDocCount: uniquePinnedDocs.size,
      channelCount: channels.length,
    },
    resettableTasksCount,
    unexpandedHumanLeafIds,
    diagnostics,
    waves,
    contextPlanRows,
    channels,
    visibilityRows,
  };
}
