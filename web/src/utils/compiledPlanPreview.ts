import type {
  AgentProvider,
  CompiledPlan,
  CompilerDiagnostic,
  ConnectorProfile,
  DiagnosticSeverity,
  DiscoveryMode,
  ExecutionMode,
  IsolationMode,
  MasterContextDoc,
  PriorityLevel,
  ProviderModelPreset,
  ReasoningEffort,
  RunMode,
  TaskAuthorType,
  TaskEdge,
  TaskNode,
  TaskStatus,
  Workspace,
} from "../types";
import { DEFAULT_PROVIDER_PRESETS, findProviderPreset, readStr } from "./modelPresets";
import { normalizeExecutionMode, normalizeRunMode } from "./runMode";
import { normalizeSubagentAssist, normalizeSubagentMaxParallel } from "./taskInteraction";
import { resolveTaskPriorityLevel } from "./taskPriority";
import { resolveReadableTaskTitle } from "./taskTitle";

export type PreviewLocale = "zh" | "en";

export type DiagnosticVisibilityBucket = "blocking_error" | "actionable_warning" | "background_info";

export type TaskExecutionAction = "execute" | "resume_checkpoint" | "skip_done" | "reset_rerun" | "auto_decompose";

export type TaskRole = "leaf" | "rollup";

export type ModelConfigSource = "task" | "orchestrator" | "profile" | "preset" | "auto";

export interface WorkspacePreviewMeta {
  id: string;
  name: string;
  rootPath: string;
  defaultIsolation: IsolationMode;
  defaultRunMode: RunMode;
  defaultExecutionMode: ExecutionMode;
}

export interface RunModePreviewMeta {
  mode: RunMode;
  badgeLabel: string;
  summaryHint: string;
  autoApproveAndMerge: boolean;
}

export interface ExecutionModePreviewMeta {
  mode: ExecutionMode;
  isSequentialSingleWindow: boolean;
  badgeLabel: string;
  summaryHint: string;
  queueOrder: TaskRefSummary[];
  queuePreview: string;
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
  orderIndex: number | null;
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
  kind: "task" | "handoff" | "workspace" | "custom";
}

export interface TaskPreviewItem {
  orderIndex: number;
  sequentialPosition: number | null;
  taskId: string;
  title: string;
  shortId: string;
  status: TaskStatus;
  priority: number;
  priorityLevel: PriorityLevel;
  authorType: TaskAuthorType;
  role: TaskRole;
  action: TaskExecutionAction;
  willReset: boolean;
  willAutoDecompose: boolean;
  requiresHumanConfirmation: boolean;
  isolationMode: IsolationMode;
  writeScope: string[];
  isSharedLockEmptyScopeRisk: boolean;
  worktreeBranch: string | null;
  dependsOn: TaskRefSummary[];
  unlocks: TaskRefSummary[];
  effectiveModel: EffectiveModelConfig;
  subagentAssistEnabled: boolean;
  subagentMaxParallel: number;
  pinnedDocCount: number;
  scopedDocCount: number;
  totalContextDocCount: number;
  upstreamHandoffCount: number;
  upstreamHandoffTitles: string[];
  diagnosticSeverities: DiagnosticSeverity[];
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
  orderIndex: number | null;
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
  orderIndex: number | null;
  discoveryMode: DiscoveryMode;
  visiblePeers: TaskRefSummary[];
  visibleChannels: FormattedChannelLabel[];
}

export interface PlanKpiSummary {
  totalTasks: number;
  executeCount: number;
  directExecuteCount: number;
  resumeCheckpointCount: number;
  skipDoneCount: number;
  resetRerunCount: number;
  autoDecomposeCount: number;
  leafCount: number;
  rollupCount: number;
  humanConfirmCount: number;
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
  edges?: TaskEdge[];
  docs: MasterContextDoc[];
  workspaces?: Workspace[];
  activeWorkspace?: Workspace | null;
  profiles?: ConnectorProfile[];
  presets?: ProviderModelPreset[];
  resetDoneTasks: boolean;
  orchestratorOverride?: OrchestratorOverrideInput;
  runMode?: RunMode;
  executionMode?: ExecutionMode;
  locale?: PreviewLocale;
}

export interface CompiledPlanPreviewModel {
  workspace: WorkspacePreviewMeta;
  runMode: RunModePreviewMeta;
  executionMode: ExecutionModePreviewMeta;
  entryTasks: TaskRefSummary[];
  kpis: PlanKpiSummary;
  resettableTasksCount: number;
  unexpandedHumanLeafIds: string[];
  diagnostics: DiagnosticPreviewItem[];
  groupedDiagnostics: GroupedDiagnosticsPreview;
  defaultModelSummary: DefaultModelSummary;
  tasks: TaskPreviewItem[];
  contextPlanRows: ContextPlanPreviewItem[];
  channels: ChannelPreviewItem[];
  visibilityRows: VisibilityPreviewItem[];
}

const UUID_PATTERN = /\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b/gi;

const RESETTABLE_STATUSES = new Set<TaskStatus>(["done", "failed", "in_review", "blocked", "claimed", "running"]);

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

export function formatTaskRefPreview(
  refs: readonly Pick<TaskRefSummary, "title">[],
  separator = ", ",
  maxVisible = 2
): { label: string; overflow: number; tooltip: string } {
  const titles = refs.map((r) => r.title);
  const visible = titles.slice(0, maxVisible);
  const overflow = Math.max(0, titles.length - maxVisible);
  return {
    label: visible.join(separator),
    overflow,
    tooltip: titles.join(separator),
  };
}

function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/**
 * Formats raw task UUIDs / known task IDs and channel references embedded inside
 * diagnostics or channel topics into readable task labels while avoiding
 * double-formatting strings that already contain `Title (shortId)`.
 */
export function formatTextWithTaskTitles(text: string, taskMap: Map<string, TaskNode>): string {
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
      out = out.replace(
        re,
        (full, prefix: string, _matched: string, offset: number, source: string) => {
          const beforeMatch = source.slice(0, offset + prefix.length);
          if (
            beforeMatch.endsWith(`${title} (`) ||
            (rawTitle && beforeMatch.endsWith(`${rawTitle} (`))
          ) {
            return full;
          }
          return `${prefix}${label}`;
        }
      );
    } else {
      // Short IDs (e.g. "a", "t1") are only replaced inside quotes/brackets to avoid corrupting prose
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

export function resolveTaskExecutionAction(
  task: TaskNode | undefined,
  isLeaf: boolean,
  createdByType: TaskAuthorType | undefined,
  resetDoneTasks: boolean
): {
  action: TaskExecutionAction;
  willReset: boolean;
  willAutoDecompose: boolean;
} {
  const status = task?.status ?? "backlog";
  const author: TaskAuthorType = createdByType ?? task?.created_by_type ?? "human";
  const isUnexpandedHumanLeaf = isLeaf && author === "human";

  if (status === "done" && !resetDoneTasks) {
    return { action: "skip_done", willReset: false, willAutoDecompose: false };
  }

  if (resetDoneTasks && isResettableTaskStatus(status)) {
    return { action: "reset_rerun", willReset: true, willAutoDecompose: isUnexpandedHumanLeaf };
  }

  const hasPriorSession =
    typeof task?.metadata?.shared_conversation_id === "string" &&
    task.metadata.shared_conversation_id.trim().length > 0;
  const isResumableCheckpoint =
    !resetDoneTasks &&
    (status === "failed" ||
      status === "running" ||
      status === "claimed" ||
      (hasPriorSession && status !== "done" && status !== "cancelled"));

  if (isResumableCheckpoint) {
    return { action: "resume_checkpoint", willReset: false, willAutoDecompose: isUnexpandedHumanLeaf };
  }

  if (isUnexpandedHumanLeaf) {
    return { action: "auto_decompose", willReset: false, willAutoDecompose: true };
  }

  return { action: "execute", willReset: false, willAutoDecompose: false };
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
  const taskLabels = (diag.task_ids ?? []).map((id) => formatTaskDisplayLabel(id, taskMap, false));
  const p = taskLabels[0] ?? firstQuotedLabel(formatted);
  const s = taskLabels[1] ?? null;
  const zh = locale === "zh";
  const pick = (
    zhT: string,
    enT: string,
    zhM: string,
    enM: string,
    zhH: string | null = null,
    enH: string | null = null
  ): FriendlyDiagnosticCopy => ({
    bucket,
    friendlyTitle: zh ? zhT : enT,
    friendlyMessage: zh ? zhM : enM,
    actionHint: zh ? zhH : enH,
  });

  switch (diag.code) {
    case "DIRTY_WORKSPACE_REPO": {
      const m = diag.message.match(/has\s+(\d+)\s+uncommitted\/untracked\s+path\(s\):\s*\[([^\]]*)\]/i);
      const count = m?.[1] ?? null;
      const paths = m?.[2]?.trim() || null;
      return pick(
        "工作区存在未提交的 Git 改动",
        "Uncommitted Git changes in workspace",
        count && paths
          ? `当前仓库有 ${count} 处未提交/未跟踪改动（${paths}）。独立分支任务会基于当前 HEAD 启动，不会包含这些本地修改。`
          : "当前仓库存在未提交或未跟踪的本地改动。独立分支任务会基于当前 HEAD 启动，不会包含这些本地修改。",
        count && paths
          ? `Repository has ${count} uncommitted/untracked path(s) (${paths}). Isolated branch tasks start from HEAD and will not include these local edits.`
          : "Repository has uncommitted or untracked local changes. Isolated branch tasks start from HEAD and will not include these local edits.",
        "建议先提交或暂存本地改动，或知晓运行完成后合并分支时可能出现冲突。",
        "Commit or stash local edits first, or expect potential merge conflicts when merging results back."
      );
    }
    case "EMPTY_WRITE_SCOPE_WILDCARD":
      return pick(
        "共享锁任务未限定写入范围",
        "Shared-lock task has no write scope",
        p
          ? `「${p}」采用共享锁模式且未限定写入范围，运行时将按全仓文件锁控制并发以防止冲突。`
          : "存在共享锁任务未限定写入范围，运行时将按全仓文件锁控制并发以防止冲突。",
        p
          ? `"${p}" uses shared-lock mode with an empty write scope and will acquire a broad lock at runtime to avoid file conflicts.`
          : "A shared-lock task has an empty write scope and will acquire a broad lock at runtime to avoid file conflicts.",
        "如需并行加速，可在任务抽屉中补充写入路径或改用独立分支隔离。",
        "Specify write paths in the task inspector or switch to branch isolation to enable parallel execution."
      );
    case "WORKTREE_MERGE_OVERLAP":
      return pick(
        "并行分支存在修改范围重叠",
        "Overlapping write scopes across parallel branches",
        p && s
          ? `「${p}」与「${s}」的写入范围存在重叠，将在各自独立分支中并行运行，完成后合并时可能需要处理冲突。`
          : "多个并行分支任务的写入范围存在重叠，完成后合并时可能需要处理冲突。",
        p && s
          ? `"${p}" and "${s}" have overlapping write scopes; they will run in parallel branches and may require merge reconciliation afterward.`
          : "Parallel branch tasks have overlapping write scopes and may require merge reconciliation afterward.",
        "可直接运行并在完成后合并，也可提前细化各任务的写入范围以降低冲突概率。",
        "You can run as-is and reconcile during merge, or narrow each task's write scope beforehand."
      );
    case "HIERARCHY_MAX_CHILDREN_EXCEEDED": {
      const n =
        diag.message.match(/has\s+(\d+)\s+child\s+nodes/i)?.[1] ??
        (diag.task_ids.length > 1 ? String(diag.task_ids.length - 1) : null);
      return pick(
        "子任务数量超出每层上限",
        "Too many direct subtasks in one layer",
        p && n
          ? `「${p}」下有 ${n} 个直接子任务，超过了每层最多 3 个子任务的限制。`
          : "存在父任务包含超过 3 个直接子任务，超出了每层最多 3 个子任务的限制。",
        p && n
          ? `"${p}" has ${n} direct subtasks, exceeding the maximum of 3 per layer.`
          : "A parent task exceeds the maximum of 3 direct subtasks per layer.",
        "请合并或分组整理多余子任务，使每个父任务下不超过 3 个子任务后再启动。",
        "Merge or regroup extra subtasks so each parent has at most 3 direct children, then try again."
      );
    }
    case "AGENT_SUBTASK_DEPTH_EXCEEDED":
      return pick(
        "智能体拆解层级超出限制",
        "Agent subtask depth limit exceeded",
        p && s
          ? `智能体创建的任务「${p}」不能继续包含智能体子任务「${s}」（智能体仅允许在人工任务下向下拆解 1 层）。`
          : "检测到智能体连续向下拆解超过 1 层（智能体仅允许在人工任务下创建 1 层子任务）。",
        p && s
          ? `Agent-created task "${p}" cannot contain agent-created child "${s}" (agents may only decompose 1 layer beneath human tasks).`
          : "Agent-created subtasks exceed 1 layer beneath a human task.",
        "请移除多余的嵌套智能体子任务，或将中间节点调整为人工任务后再启动。",
        "Remove the nested agent subtask or promote the intermediate task to a human task before starting."
      );
    case "DAG_CYCLE_DETECTED": {
      const detail = formatted.replace(/^Cycle detected in DAG:\s*/i, "");
      return pick(
        "任务之间存在循环依赖",
        "Circular task dependency detected",
        `检测到循环依赖链路：${detail}，无法确定执行先后顺序。`,
        `Tasks form a dependency cycle (${detail}) and cannot be ordered.`,
        "请断开环路中的至少一条依赖连线后再运行。",
        "Remove at least one link in the cycle before launching."
      );
    }
    case "LEAF_HUMAN_CONFIRMATION_ENABLED": {
      const count = diag.message.match(/^(\d+)\s+bottom\s+leaf/i)?.[1] ?? String(diag.task_ids.length);
      return pick(
        "叶子任务完成后需人工验收",
        "Leaf tasks require human confirmation",
        `共 ${count} 个最底层子任务会优先执行，完成后需人工确认才会解锁上层汇总任务。`,
        `${count} bottom leaf task(s) will run first and wait for human confirmation before unlocking parent tasks.`
      );
    }
    case "DONE_TASK_SATISFIED":
      return pick(
        "已完成任务将自动跳过",
        "Completed task will be skipped",
        p ? `「${p}」已完成，本次运行将直接复用其结果。` : "存在已完成的下游任务，本次运行将直接跳过。",
        p ? `"${p}" is already done and will be reused without re-running.` : "A downstream task is already done and will be skipped.",
        "如需重新执行，可勾选上方的重置重跑选项。",
        "Check the reset-and-rerun option above if you want to run it again."
      );
    case "CANCELLED_DOWNSTREAM_SKIPPED":
      return pick(
        "已取消的下游任务已排除",
        "Cancelled downstream task excluded",
        p ? `已取消的任务「${p}」不会包含在本次运行中。` : "已取消的下游任务已自动从本次运行中排除。",
        p ? `Cancelled task "${p}" has been excluded from this run.` : "A cancelled downstream task has been excluded from this run."
      );
    default: {
      const title =
        bucket === "blocking_error"
          ? zh
            ? "计划检查错误"
            : "Plan check error"
          : bucket === "actionable_warning"
          ? zh
            ? "运行前注意事项"
            : "Pre-run warning"
          : zh
          ? "计划说明"
          : "Plan note";
      return { bucket, friendlyTitle: title, friendlyMessage: formatted, actionHint: null };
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

  const effective = resolveEffectiveModelConfig(undefined, orchestratorOverride, profiles, presets);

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

  return { label: `${prefix} · ${detail}`, isCustomOverride, effective };
}

export function buildCompiledPlanPreview(
  input: CompiledPlanPreviewInput
): CompiledPlanPreviewModel {
  const {
    plan,
    tasks,
    edges = [],
    docs,
    workspaces = [],
    activeWorkspace = null,
    profiles = [],
    presets = DEFAULT_PROVIDER_PRESETS,
    resetDoneTasks,
    orchestratorOverride,
    runMode: explicitRunMode,
    executionMode: explicitExecutionMode,
    locale = "zh",
  } = input;

  const taskMap = new Map(tasks.map((item) => [item.id, item]));
  const docMap = new Map(docs.map((item) => [item.id, item]));

  const matchedWorkspace =
    workspaces.find((ws) => ws.id === plan.workspace_id) ??
    (activeWorkspace && activeWorkspace.id === plan.workspace_id
      ? activeWorkspace
      : activeWorkspace);

  const workspaceDefaultRunMode = normalizeRunMode(matchedWorkspace?.default_run_mode);
  const effectiveRunMode = normalizeRunMode(explicitRunMode ?? workspaceDefaultRunMode);
  const workspaceDefaultExecutionMode = normalizeExecutionMode(matchedWorkspace?.default_execution_mode);
  const effectiveExecutionMode = normalizeExecutionMode(explicitExecutionMode ?? workspaceDefaultExecutionMode);

  const workspace: WorkspacePreviewMeta = {
    id: matchedWorkspace?.id ?? plan.workspace_id,
    name: matchedWorkspace?.name ?? plan.workspace_id,
    rootPath: matchedWorkspace?.root_path ?? "",
    defaultIsolation: matchedWorkspace?.default_isolation ?? "git_worktree",
    defaultRunMode: workspaceDefaultRunMode,
    defaultExecutionMode: workspaceDefaultExecutionMode,
  };

  const runModeMeta: RunModePreviewMeta =
    effectiveRunMode === "turbo"
      ? {
          mode: "turbo",
          badgeLabel: locale === "zh" ? "Turbo 自动评审合并" : "Turbo Auto Review & Merge",
          summaryHint:
            locale === "zh"
              ? "Turbo 模式：模型将自动评审待确认项、同意通过并整体合并子分支，解锁父任务自动汇总（遇到拒绝或致命风险时升级人工介入）。"
              : "Turbo mode: AI reviewer automatically summarizes, approves, and merges leaf worktree branches to unlock parent roll-ups (escalates to human on reject or blocking risk).",
          autoApproveAndMerge: true,
        }
      : {
          mode: "default",
          badgeLabel: locale === "zh" ? "默认模式（人工评审）" : "Default Mode (Human Review)",
          summaryHint:
            locale === "zh"
              ? "默认模式：叶子任务完成后将暂停待审批，由您自行评审确认后再合并分支并推进父任务。"
              : "Default mode: leaf tasks pause in review for your manual confirmation before merging branches and advancing parent roll-ups.",
          autoApproveAndMerge: false,
        };

  const plannedTasks = Array.isArray(plan.tasks) ? plan.tasks : [];
  const plannedTaskSet = new Set(plannedTasks.map((pt) => pt.task_id));
  const orderIndexByTask = new Map<string, number>();
  plannedTasks.forEach((pt, idx) => {
    orderIndexByTask.set(pt.task_id, idx);
  });

  const toTaskRef = (taskId: string): TaskRefSummary => ({
    id: taskId,
    title: formatTaskDisplayLabel(taskId, taskMap, false),
    shortId: shortTaskId(taskId),
    orderIndex: orderIndexByTask.get(taskId) ?? null,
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

  // Compute dependsOn & unlocks maps from PlannedTask.depends_on_task_ids (falling back to edges/parent_task_id for legacy snapshots)
  const fallbackDepsByTask = new Map<string, Set<string>>();
  for (const e of edges) {
    if (plannedTaskSet.has(e.from_task_id) && plannedTaskSet.has(e.to_task_id)) {
      let set = fallbackDepsByTask.get(e.from_task_id);
      if (!set) {
        set = new Set<string>();
        fallbackDepsByTask.set(e.from_task_id, set);
      }
      set.add(e.to_task_id);
    }
  }
  for (const t of tasks) {
    if (t.parent_task_id && plannedTaskSet.has(t.parent_task_id) && plannedTaskSet.has(t.id)) {
      let set = fallbackDepsByTask.get(t.parent_task_id);
      if (!set) {
        set = new Set<string>();
        fallbackDepsByTask.set(t.parent_task_id, set);
      }
      set.add(t.id);
    }
  }

  const dependsOnIdsByTask = new Map<string, string[]>();
  const unlocksIdsByTask = new Map<string, string[]>();
  for (const pt of plannedTasks) {
    const rawDeps = Array.isArray(pt.depends_on_task_ids)
      ? pt.depends_on_task_ids
      : Array.from(fallbackDepsByTask.get(pt.task_id) ?? []).sort();
    const dedupDeps = Array.from(new Set(rawDeps.filter((depId) => depId !== pt.task_id)));
    dependsOnIdsByTask.set(pt.task_id, dedupDeps);
    for (const depId of dedupDeps) {
      let list = unlocksIdsByTask.get(depId);
      if (!list) {
        list = [];
        unlocksIdsByTask.set(depId, list);
      }
      if (!list.includes(pt.task_id)) {
        list.push(pt.task_id);
      }
    }
  }

  const leafSet = new Set(plan.leaf_task_ids ?? []);
  const humanConfirmSet = new Set(plan.human_confirm_task_ids ?? []);
  const contextByTask = new Map((plan.context_plan ?? []).map((entry) => [entry.task_id, entry]));

  const diagnosticSeveritiesByTask = new Map<string, Set<DiagnosticSeverity>>();
  const groupedDiagnostics: GroupedDiagnosticsPreview = {
    blockingErrors: [],
    actionableWarnings: [],
    backgroundInfos: [],
  };
  const diagnostics: DiagnosticPreviewItem[] = (plan.diagnostics ?? []).map((d) => {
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
  let resumeCheckpointCount = 0;
  let skipDoneCount = 0;
  let resetRerunCount = 0;
  let autoDecomposeCount = 0;
  let leafCount = 0;
  let rollupCount = 0;
  let humanConfirmCount = 0;

  const taskItems: TaskPreviewItem[] = plannedTasks.map((pt, idx) => {
    const task = taskMap.get(pt.task_id);
    const isLeaf = typeof pt.is_leaf === "boolean" ? pt.is_leaf : leafSet.has(pt.task_id);
    const role: TaskRole = isLeaf ? "leaf" : "rollup";
    const authorType: TaskAuthorType = pt.created_by_type ?? task?.created_by_type ?? "human";
    const requiresHumanConfirmation = Boolean(
      pt.requires_human_confirmation || humanConfirmSet.has(pt.task_id)
    );
    const { action, willReset, willAutoDecompose } = resolveTaskExecutionAction(
      task,
      isLeaf,
      authorType,
      resetDoneTasks
    );

    if (action === "execute") directExecuteCount += 1;
    if (action === "resume_checkpoint") resumeCheckpointCount += 1;
    if (action === "skip_done") skipDoneCount += 1;
    if (action === "reset_rerun") resetRerunCount += 1;
    if (willAutoDecompose) autoDecomposeCount += 1;

    if (isLeaf) leafCount += 1;
    else rollupCount += 1;
    if (requiresHumanConfirmation) humanConfirmCount += 1;

    const ctx = contextByTask.get(pt.task_id);
    const pinnedDocCount = ctx?.pinned_doc_ids.length ?? 0;
    const scopedDocCount = ctx?.doc_ids.length ?? 0;
    const uniqueDocsForTask = new Set<string>([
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

    const writeScope = pt.write_scope ?? [];
    return {
      orderIndex: idx,
      sequentialPosition: null,
      taskId: pt.task_id,
      title: formatTaskDisplayLabel(pt.task_id, taskMap, false),
      shortId: shortTaskId(pt.task_id),
      status: task?.status ?? "backlog",
      priority: task?.priority ?? 0,
      priorityLevel: resolveTaskPriorityLevel(task),
      authorType,
      role,
      action,
      willReset,
      willAutoDecompose,
      requiresHumanConfirmation,
      isolationMode: pt.isolation_mode,
      writeScope,
      isSharedLockEmptyScopeRisk: pt.isolation_mode === "shared_lock" && writeScope.length === 0,
      worktreeBranch: pt.worktree_branch ?? null,
      dependsOn: (dependsOnIdsByTask.get(pt.task_id) ?? []).map(toTaskRef),
      unlocks: (unlocksIdsByTask.get(pt.task_id) ?? []).map(toTaskRef),
      effectiveModel,
      subagentAssistEnabled: normalizeSubagentAssist(task?.metadata),
      subagentMaxParallel: normalizeSubagentMaxParallel(task?.metadata),
      pinnedDocCount,
      scopedDocCount,
      totalContextDocCount: uniqueDocsForTask.size,
      upstreamHandoffCount: upstreamIds.length,
      upstreamHandoffTitles: upstreamIds.map((uid) => formatTaskDisplayLabel(uid, taskMap, false)),
      diagnosticSeverities: Array.from(diagnosticSeveritiesByTask.get(pt.task_id) ?? []),
    };
  });

  // If compilation failed with errors and produced 0 planned tasks, derive leaf/confirm counts from plan metadata
  const includedIds = plan.included_task_ids ?? [];
  if (taskItems.length === 0 && includedIds.length > 0) {
    leafCount = leafSet.size;
    rollupCount = Math.max(0, includedIds.length - leafCount);
    humanConfirmCount = humanConfirmSet.size;
  }

  const resettableTasksCount = includedIds.filter((id) =>
    isResettableTaskStatus(taskMap.get(id)?.status)
  ).length;

  const unexpandedHumanLeafIds = (plan.leaf_task_ids ?? []).filter((id) => {
    const item = taskMap.get(id);
    if (!item || (item.created_by_type ?? "human") !== "human") return false;
    return resetDoneTasks || item.status !== "done";
  });

  const uniqueContextDocs = new Set<string>();
  const uniquePinnedDocs = new Set<string>();
  const contextPlanRows: ContextPlanPreviewItem[] = (plan.context_plan ?? []).map((entry) => {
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
      orderIndex: orderIndexByTask.get(entry.task_id) ?? null,
      pinnedDocs: entry.pinned_doc_ids.map(toDocRef),
      scopedDocs: entry.doc_ids.map(toDocRef),
      upstreamHandoffs: entry.upstream_handoff_task_ids.map(toTaskRef),
    };
  });

  const channels: ChannelPreviewItem[] = (plan.channels ?? []).map((ch) => {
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

  const visibilityRows: VisibilityPreviewItem[] = (plan.visibility_matrix ?? []).map((vis) => ({
    taskId: vis.task_id,
    taskTitle: formatTaskDisplayLabel(vis.task_id, taskMap, false),
    shortId: shortTaskId(vis.task_id),
    orderIndex: orderIndexByTask.get(vis.task_id) ?? null,
    discoveryMode: vis.discovery_mode,
    visiblePeers: vis.visible_peer_task_ids.map(toTaskRef),
    visibleChannels: vis.visible_channels.map((ch) => formatChannelName(ch, taskMap, locale)),
  }));

  const errorCount = diagnostics.filter((d) => d.severity === "error").length;
  const warningCount = diagnostics.filter((d) => d.severity === "warning").length;
  const infoCount = diagnostics.filter((d) => d.severity === "info").length;

  const executeCount = Math.max(0, taskItems.length - skipDoneCount);

  let seqCounter = 0;
  for (const item of taskItems) {
    if (item.action !== "skip_done") {
      seqCounter += 1;
      item.sequentialPosition = seqCounter;
    } else {
      item.sequentialPosition = null;
    }
  }

  const queueItems = taskItems.filter((item) => item.action !== "skip_done");
  const queueOrder: TaskRefSummary[] = (queueItems.length > 0 ? queueItems : taskItems).map((item, idx) => ({
    id: item.taskId,
    title: item.title,
    shortId: item.shortId,
    orderIndex: idx,
  }));
  const queuePreview = queueOrder.map((ref, idx) => `#${idx + 1} ${ref.title}`).join(" → ");

  const executionModeMeta: ExecutionModePreviewMeta =
    effectiveExecutionMode === "parallel"
      ? {
          mode: "parallel",
          isSequentialSingleWindow: false,
          badgeLabel: locale === "zh" ? "并行多窗执行" : "Parallel Multi-Window",
          summaryHint:
            locale === "zh"
              ? "并行模式：无依赖关系的叶子任务将按隔离策略并发执行，各自维护独立对话窗口。"
              : "Parallel mode: independent leaf tasks run concurrently across separate sessions according to their isolation strategy.",
          queueOrder,
          queuePreview,
        }
      : {
          mode: "sequential_single_window",
          isSequentialSingleWindow: true,
          badgeLabel: locale === "zh" ? "顺序单窗（默认）" : "Sequential Single-Window (Default)",
          summaryHint:
            locale === "zh"
              ? "所有任务将在同一对话窗口内串行沟通，自动研判反问并增量调整下步内容。"
              : "All tasks will communicate sequentially in one shared conversation window, automatically triaging follow-up questions and incrementally adjusting subsequent steps.",
          queueOrder,
          queuePreview,
        };

  return {
    workspace,
    runMode: runModeMeta,
    executionMode: executionModeMeta,
    entryTasks: (plan.entry_task_ids ?? []).map(toTaskRef),
    kpis: {
      totalTasks: includedIds.length,
      executeCount,
      directExecuteCount,
      resumeCheckpointCount,
      skipDoneCount,
      resetRerunCount,
      autoDecomposeCount,
      leafCount,
      rollupCount,
      humanConfirmCount,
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
    tasks: taskItems,
    contextPlanRows,
    channels,
    visibilityRows,
  };
}
