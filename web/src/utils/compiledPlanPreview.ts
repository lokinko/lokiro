import type {
  AgentProvider,
  CompiledPlan,
  CompilerDiagnostic,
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
import { resolveReadableTaskTitle } from "./taskTitle";

export type PreviewLocale = "zh" | "en";

export type DiagnosticVisibilityBucket =
  | "blocking_error"
  | "actionable_warning"
  | "background_info";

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

export interface FriendlyDiagnosticCopy {
  bucket: DiagnosticVisibilityBucket;
  friendlyTitle: string;
  friendlyMessage: string;
  actionHint: string | null;
}

export interface DiagnosticPreviewItem {
  code: string;
  severity: DiagnosticSeverity;
  rawMessage: string;
  formattedMessage: string;
  taskIds: string[];
  tasks: TaskRefSummary[];
  bucket: DiagnosticVisibilityBucket;
  friendlyTitle: string;
  friendlyMessage: string;
  actionHint: string | null;
}

export interface GroupedDiagnosticsPreview {
  blockingErrors: DiagnosticPreviewItem[];
  actionableWarnings: DiagnosticPreviewItem[];
  backgroundInfos: DiagnosticPreviewItem[];
}

export interface DefaultModelSummaryInput {
  profiles?: ConnectorProfile[];
  presets?: ProviderModelPreset[];
  orchestratorOverride?: OrchestratorOverrideInput;
  locale?: PreviewLocale;
}

export interface DefaultModelSummary {
  label: string;
  isCustomOverride: boolean;
  effective: EffectiveModelConfig;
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
  groupedDiagnostics: GroupedDiagnosticsPreview;
  defaultModelSummary: DefaultModelSummary;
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

function readableTaskTitle(task: TaskNode | undefined): string {
  if (!task) return "";
  const raw = task.title?.trim() ?? "";
  const hasGenerated =
    typeof task.metadata?.conversation_generated_title === "string" &&
    task.metadata.conversation_generated_title.trim().length > 0;
  if (!raw && !hasGenerated) return "";
  return resolveReadableTaskTitle(task).displayTitle;
}

export function formatTaskDisplayLabel(
  taskId: string,
  taskMap: Map<string, TaskNode>,
  includeShortId = false
): string {
  const task = taskMap.get(taskId);
  const title = readableTaskTitle(task);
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
    const title = readableTaskTitle(task);
    if (!title) return match;
    const rawTitle = task.title.trim();
    const before = source.slice(0, offset);
    if (before.endsWith(`${title} (`) || (rawTitle && before.endsWith(`${rawTitle} (`))) {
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
    const title = readableTaskTitle(task);
    if (!title || title === id) continue;
    const rawTitle = task?.title?.trim() ?? "";
    const escaped = escapeRegExp(id);
    const label = `${title} (${shortTaskId(id)})`;

    if (id.length >= 6) {
      const re = new RegExp(`(^|[^A-Za-z0-9_-])(${escaped})(?=$|[^A-Za-z0-9_-])`, "g");
      out = out.replace(re, (full, prefix: string, _matched: string, offset: number, source: string) => {
        const beforeMatch = source.slice(0, offset + prefix.length);
        if (
          beforeMatch.endsWith(`${title} (`) ||
          (rawTitle && beforeMatch.endsWith(`${rawTitle} (`))
        ) {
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

const PROVIDER_SHORT_LABELS: Record<AgentProvider, string> = {
  antigravity: "Antigravity",
  codex: "Codex",
  gemini: "Gemini",
  claude: "Claude",
  custom: "Custom",
  mock: "Mock",
};

export function classifyDiagnostic(
  diag: Pick<CompilerDiagnostic, "code" | "severity">
): DiagnosticVisibilityBucket {
  if (diag.severity === "error") {
    return "blocking_error";
  }
  if (diag.severity === "warning") {
    return "actionable_warning";
  }
  return "background_info";
}

function firstQuotedLabel(text: string): string | null {
  const m = text.match(/'([^']+)'/);
  return m?.[1]?.trim() || null;
}

export function formatFriendlyDiagnostic(
  diag: Pick<CompilerDiagnostic, "code" | "severity" | "message" | "task_ids">,
  taskMap: Map<string, TaskNode>,
  locale: PreviewLocale = "zh"
): FriendlyDiagnosticCopy {
  const bucket = classifyDiagnostic(diag);
  const formatted = formatTextWithTaskTitles(diag.message, taskMap);
  const taskLabels = (diag.task_ids ?? []).map((id) =>
    formatTaskDisplayLabel(id, taskMap, false)
  );
  const primaryTask = taskLabels[0] ?? firstQuotedLabel(formatted);
  const secondaryTask = taskLabels[1] ?? null;

  switch (diag.code) {
    case "DIRTY_WORKSPACE_REPO": {
      const dirtyMatch = diag.message.match(
        /has\s+(\d+)\s+uncommitted\/untracked\s+path\(s\):\s*\[([^\]]*)\]/i
      );
      const count = dirtyMatch?.[1] ?? null;
      const paths = dirtyMatch?.[2]?.trim() || null;
      if (locale === "zh") {
        return {
          bucket,
          friendlyTitle: "工作区存在未提交的 Git 改动",
          friendlyMessage:
            count && paths
              ? `当前仓库有 ${count} 处未提交/未跟踪改动（${paths}）。独立分支任务会基于当前 HEAD 启动，不会包含这些本地修改。`
              : "当前仓库存在未提交或未跟踪的本地改动。独立分支任务会基于当前 HEAD 启动，不会包含这些本地修改。",
          actionHint: "建议先提交或暂存本地改动，或知晓运行完成后合并分支时可能出现冲突。",
        };
      }
      return {
        bucket,
        friendlyTitle: "Uncommitted Git changes in workspace",
        friendlyMessage:
          count && paths
            ? `Repository has ${count} uncommitted/untracked path(s) (${paths}). Isolated branch tasks start from HEAD and will not include these local edits.`
            : "Repository has uncommitted or untracked local changes. Isolated branch tasks start from HEAD and will not include these local edits.",
        actionHint:
          "Commit or stash local edits first, or expect potential merge conflicts when merging results back.",
      };
    }

    case "EMPTY_WRITE_SCOPE_WILDCARD": {
      if (locale === "zh") {
        return {
          bucket,
          friendlyTitle: "共享锁任务未限定写入范围",
          friendlyMessage: primaryTask
            ? `「${primaryTask}」采用共享锁模式且未限定写入范围，系统将串行执行以防止文件冲突。`
            : "存在共享锁任务未限定写入范围，系统将串行执行以防止文件冲突。",
          actionHint: "如需并行加速，可在任务抽屉中补充写入路径或改用独立分支隔离。",
        };
      }
      return {
        bucket,
        friendlyTitle: "Shared-lock task has no write scope",
        friendlyMessage: primaryTask
          ? `"${primaryTask}" uses shared-lock mode with an empty write scope and will run serially to avoid file conflicts.`
          : "A shared-lock task has an empty write scope and will run serially to avoid file conflicts.",
        actionHint:
          "Specify write paths in the task inspector or switch to branch isolation to enable parallel execution.",
      };
    }

    case "WORKTREE_MERGE_OVERLAP": {
      if (locale === "zh") {
        return {
          bucket,
          friendlyTitle: "并行分支存在修改范围重叠",
          friendlyMessage:
            primaryTask && secondaryTask
              ? `「${primaryTask}」与「${secondaryTask}」的写入范围存在重叠，将在各自独立分支中并行运行，完成后合并时可能需要处理冲突。`
              : "多个并行分支任务的写入范围存在重叠，完成后合并时可能需要处理冲突。",
          actionHint: "可直接运行并在完成后合并，也可提前细化各任务的写入范围以降低冲突概率。",
        };
      }
      return {
        bucket,
        friendlyTitle: "Overlapping write scopes across parallel branches",
        friendlyMessage:
          primaryTask && secondaryTask
            ? `"${primaryTask}" and "${secondaryTask}" have overlapping write scopes; they will run in parallel branches and may require merge reconciliation afterward.`
            : "Parallel branch tasks have overlapping write scopes and may require merge reconciliation afterward.",
        actionHint:
          "You can run as-is and reconcile during merge, or narrow each task's write scope beforehand.",
      };
    }

    case "HIERARCHY_MAX_CHILDREN_EXCEEDED": {
      const countMatch = diag.message.match(/has\s+(\d+)\s+child\s+nodes/i);
      const childCount =
        countMatch?.[1] ??
        (diag.task_ids.length > 1 ? String(diag.task_ids.length - 1) : null);
      if (locale === "zh") {
        return {
          bucket,
          friendlyTitle: "子任务数量超出每层上限",
          friendlyMessage:
            primaryTask && childCount
              ? `「${primaryTask}」下有 ${childCount} 个直接子任务，超过了每层最多 3 个子任务的限制。`
              : "存在父任务包含超过 3 个直接子任务，超出了每层最多 3 个子任务的限制。",
          actionHint: "请合并或分组整理多余子任务，使每个父任务下不超过 3 个子任务后再启动。",
        };
      }
      return {
        bucket,
        friendlyTitle: "Too many direct subtasks in one layer",
        friendlyMessage:
          primaryTask && childCount
            ? `"${primaryTask}" has ${childCount} direct subtasks, exceeding the maximum of 3 per layer.`
            : "A parent task exceeds the maximum of 3 direct subtasks per layer.",
        actionHint:
          "Merge or regroup extra subtasks so each parent has at most 3 direct children, then try again.",
      };
    }

    case "AGENT_SUBTASK_DEPTH_EXCEEDED": {
      if (locale === "zh") {
        return {
          bucket,
          friendlyTitle: "智能体拆解层级超出限制",
          friendlyMessage:
            primaryTask && secondaryTask
              ? `智能体创建的任务「${primaryTask}」不能继续包含智能体子任务「${secondaryTask}」（智能体仅允许在人工任务下向下拆解 1 层）。`
              : "检测到智能体连续向下拆解超过 1 层（智能体仅允许在人工任务下创建 1 层子任务）。",
          actionHint: "请移除多余的嵌套智能体子任务，或将中间节点调整为人工任务后再启动。",
        };
      }
      return {
        bucket,
        friendlyTitle: "Agent subtask depth limit exceeded",
        friendlyMessage:
          primaryTask && secondaryTask
            ? `Agent-created task "${primaryTask}" cannot contain agent-created child "${secondaryTask}" (agents may only decompose 1 layer beneath human tasks).`
            : "Agent-created subtasks exceed 1 layer beneath a human task.",
        actionHint:
          "Remove the nested agent subtask or promote the intermediate task to a human task before starting.",
      };
    }

    case "DAG_CYCLE_DETECTED": {
      const cycleDetail = formatted.replace(/^Cycle detected in DAG:\s*/i, "");
      if (locale === "zh") {
        return {
          bucket,
          friendlyTitle: "任务之间存在循环依赖",
          friendlyMessage: `检测到循环依赖链路：${cycleDetail}，无法确定执行先后顺序。`,
          actionHint: "请断开环路中的至少一条依赖连线后再运行。",
        };
      }
      return {
        bucket,
        friendlyTitle: "Circular task dependency detected",
        friendlyMessage: `Tasks form a dependency cycle (${cycleDetail}) and cannot be ordered.`,
        actionHint: "Remove at least one link in the cycle before launching.",
      };
    }

    case "LEAF_HUMAN_CONFIRMATION_ENABLED": {
      const countMatch = diag.message.match(/^(\d+)\s+bottom\s+leaf/i);
      const count = countMatch?.[1] ?? String(diag.task_ids.length);
      if (locale === "zh") {
        return {
          bucket,
          friendlyTitle: "叶子任务完成后需人工验收",
          friendlyMessage: `共 ${count} 个最底层子任务会优先执行，完成后需人工确认才会解锁上层汇总步骤。`,
          actionHint: null,
        };
      }
      return {
        bucket,
        friendlyTitle: "Leaf tasks require human confirmation",
        friendlyMessage: `${count} bottom leaf task(s) will run first and wait for human confirmation before unlocking parent steps.`,
        actionHint: null,
      };
    }

    case "DONE_TASK_SATISFIED": {
      if (locale === "zh") {
        return {
          bucket,
          friendlyTitle: "已完成任务将自动跳过",
          friendlyMessage: primaryTask
            ? `「${primaryTask}」已完成，本次运行将直接复用其结果。`
            : "存在已完成的下游任务，本次运行将直接跳过。",
          actionHint: "如需重新执行，可勾选上方的重置重跑选项。",
        };
      }
      return {
        bucket,
        friendlyTitle: "Completed task will be skipped",
        friendlyMessage: primaryTask
          ? `"${primaryTask}" is already done and will be reused without re-running.`
          : "A downstream task is already done and will be skipped.",
        actionHint: "Check the reset-and-rerun option above if you want to run it again.",
      };
    }

    case "CANCELLED_DOWNSTREAM_SKIPPED": {
      if (locale === "zh") {
        return {
          bucket,
          friendlyTitle: "已取消的下游任务已排除",
          friendlyMessage: primaryTask
            ? `已取消的任务「${primaryTask}」不会包含在本次运行中。`
            : "已取消的下游任务已自动从本次运行中排除。",
          actionHint: null,
        };
      }
      return {
        bucket,
        friendlyTitle: "Cancelled downstream task excluded",
        friendlyMessage: primaryTask
          ? `Cancelled task "${primaryTask}" has been excluded from this run.`
          : "A cancelled downstream task has been excluded from this run.",
        actionHint: null,
      };
    }

    case "SERIAL_BARRIER_INSERTED": {
      const limitMatch = diag.message.match(/max_parallel_per_wave\s+limit\s+\((\d+)\)/i);
      if (locale === "zh") {
        return {
          bucket,
          friendlyTitle: "已插入串行等待步骤",
          friendlyMessage: limitMatch
            ? primaryTask
              ? `受每步最大并行数（${limitMatch[1]}）限制，「${primaryTask}」已顺延至后续步骤执行。`
              : `受每步最大并行数（${limitMatch[1]}）限制，部分任务已顺延至后续步骤执行。`
            : primaryTask
            ? `因写入范围冲突，「${primaryTask}」将等待前置任务完成后再串行执行。`
            : formatted,
          actionHint: null,
        };
      }
      return {
        bucket,
        friendlyTitle: "Serial wait step inserted",
        friendlyMessage: limitMatch
          ? primaryTask
            ? `Deferred "${primaryTask}" to a later step due to the max-parallel limit (${limitMatch[1]}).`
            : `Deferred task(s) to a later step due to the max-parallel limit (${limitMatch[1]}).`
          : primaryTask
          ? `"${primaryTask}" will wait for conflicting tasks to finish before running serially.`
          : formatted,
        actionHint: null,
      };
    }

    default: {
      const fallbackTitle =
        bucket === "blocking_error"
          ? locale === "zh"
            ? "计划检查错误"
            : "Plan check error"
          : bucket === "actionable_warning"
          ? locale === "zh"
            ? "运行前注意事项"
            : "Pre-run warning"
          : locale === "zh"
          ? "计划说明"
          : "Plan note";
      return {
        bucket,
        friendlyTitle: fallbackTitle,
        friendlyMessage: formatted,
        actionHint: null,
      };
    }
  }
}

export function summarizeDefaultModelConfig(
  input: DefaultModelSummaryInput
): DefaultModelSummary {
  const {
    profiles = [],
    presets = DEFAULT_PROVIDER_PRESETS,
    orchestratorOverride,
    locale = "zh",
  } = input;

  const isCustomOverride = Boolean(
    readStr(orchestratorOverride?.provider) ||
      readStr(orchestratorOverride?.model) ||
      readStr(orchestratorOverride?.effort)
  );

  const effective = resolveEffectiveModelConfig(
    undefined,
    orchestratorOverride,
    profiles,
    presets
  );

  if (!effective.provider && !effective.model && !effective.effort) {
    return {
      label: locale === "zh" ? "自动选择" : "Auto",
      isCustomOverride,
      effective,
    };
  }

  const providerLabel = effective.provider
    ? PROVIDER_SHORT_LABELS[effective.provider] ?? effective.provider
    : null;
  const mainPart = [providerLabel, effective.model].filter(Boolean).join(" / ");
  const effortSuffix = effective.effort ? ` (${effective.effort})` : "";
  const detail = mainPart
    ? `${mainPart}${effortSuffix}`
    : `${locale === "zh" ? "自动" : "Auto"}${effortSuffix}`;

  const prefix = isCustomOverride
    ? locale === "zh"
      ? "自定义覆盖"
      : "Custom override"
    : effective.providerSource === "profile" || effective.modelSource === "profile"
    ? locale === "zh"
      ? "跟随配置"
      : "From profile"
    : locale === "zh"
    ? "默认预设"
    : "Default preset";

  return {
    label: `${prefix} · ${detail}`,
    isCustomOverride,
    effective,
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
  const groupedDiagnostics: GroupedDiagnosticsPreview = {
    blockingErrors: [],
    actionableWarnings: [],
    backgroundInfos: [],
  };
  const diagnostics: DiagnosticPreviewItem[] = plan.diagnostics.map((d) => {
    for (const tid of d.task_ids) {
      let set = diagnosticSeveritiesByTask.get(tid);
      if (!set) {
        set = new Set<DiagnosticSeverity>();
        diagnosticSeveritiesByTask.set(tid, set);
      }
      set.add(d.severity);
    }
    const friendly = formatFriendlyDiagnostic(d, taskMap, locale);
    const item: DiagnosticPreviewItem = {
      code: d.code,
      severity: d.severity,
      rawMessage: d.message,
      formattedMessage: formatTextWithTaskTitles(d.message, taskMap),
      taskIds: d.task_ids,
      tasks: d.task_ids.map(toTaskRef),
      bucket: friendly.bucket,
      friendlyTitle: friendly.friendlyTitle,
      friendlyMessage: friendly.friendlyMessage,
      actionHint: friendly.actionHint,
    };
    if (friendly.bucket === "blocking_error") {
      groupedDiagnostics.blockingErrors.push(item);
    } else if (friendly.bucket === "actionable_warning") {
      groupedDiagnostics.actionableWarnings.push(item);
    } else {
      groupedDiagnostics.backgroundInfos.push(item);
    }
    return item;
  });

  const defaultModelSummary = summarizeDefaultModelConfig({
    profiles,
    presets,
    orchestratorOverride,
    locale,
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
    groupedDiagnostics,
    defaultModelSummary,
    waves,
    contextPlanRows,
    channels,
    visibilityRows,
  };
}
