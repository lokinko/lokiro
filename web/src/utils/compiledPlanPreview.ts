import type {
  AgentProvider, CompiledPlan, CompilerDiagnostic, ConnectorProfile, DiagnosticSeverity, DiscoveryMode, ExecutionMode,
  IsolationMode, MasterContextDoc, PriorityLevel, ProviderModelPreset, ReasoningEffort, RunMode, TaskAuthorType, TaskEdge,
  TaskNode, TaskStatus, Workspace,
} from "../types";
import { buildTaskMap, shortId } from "./format";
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

export interface WorkspacePreviewMeta { id: string; name: string; rootPath: string; defaultIsolation: IsolationMode; defaultRunMode: RunMode; defaultExecutionMode: ExecutionMode; }
export interface RunModePreviewMeta { mode: RunMode; badgeLabel: string; summaryHint: string; autoApproveAndMerge: boolean; }
export interface ExecutionModePreviewMeta { mode: ExecutionMode; isSequentialSingleWindow: boolean; badgeLabel: string; summaryHint: string; queueOrder: TaskRefSummary[]; queuePreview: string; }
export interface OrchestratorOverrideInput { provider?: AgentProvider | "" | null; model?: string | null; effort?: ReasoningEffort | "" | null; }
export interface EffectiveModelConfig { provider: AgentProvider | null; providerSource: ModelConfigSource; model: string | null; modelSource: ModelConfigSource; effort: ReasoningEffort | null; effortSource: ModelConfigSource; profileName: string | null; }
export interface TaskRefSummary { id: string; title: string; shortId: string; orderIndex: number | null; }
export interface DocRefSummary { id: string; title: string; slug: string; pinned: boolean; }
export interface FormattedChannelLabel { rawName: string; displayName: string; kind: "task" | "handoff" | "workspace" | "custom"; }
export interface FriendlyDiagnosticCopy { bucket: DiagnosticVisibilityBucket; friendlyTitle: string; friendlyMessage: string; actionHint: string | null; }
export interface DefaultModelSummaryInput { profiles?: ConnectorProfile[]; presets?: ProviderModelPreset[]; orchestratorOverride?: OrchestratorOverrideInput; locale?: PreviewLocale; }
export interface DefaultModelSummary { label: string; isCustomOverride: boolean; effective: EffectiveModelConfig; }
export interface ContextPlanPreviewItem { taskId: string; taskTitle: string; shortId: string; orderIndex: number | null; pinnedDocs: DocRefSummary[]; scopedDocs: DocRefSummary[]; upstreamHandoffs: TaskRefSummary[]; }
export interface ChannelPreviewItem { rawName: string; displayName: string; kind: FormattedChannelLabel["kind"]; topic: string; messageBudget: number; participants: TaskRefSummary[]; }
export interface VisibilityPreviewItem { taskId: string; taskTitle: string; shortId: string; orderIndex: number | null; discoveryMode: DiscoveryMode; visiblePeers: TaskRefSummary[]; visibleChannels: FormattedChannelLabel[]; }

export interface TaskPreviewItem {
  orderIndex: number; sequentialPosition: number | null; taskId: string; title: string; shortId: string; status: TaskStatus; priority: number;
  priorityLevel: PriorityLevel; authorType: TaskAuthorType;
  role: TaskRole; action: TaskExecutionAction; willReset: boolean; willAutoDecompose: boolean;
  requiresHumanConfirmation: boolean; isolationMode: IsolationMode; writeScope: string[];
  isSharedLockEmptyScopeRisk: boolean; worktreeBranch: string | null; dependsOn: TaskRefSummary[];
  unlocks: TaskRefSummary[]; effectiveModel: EffectiveModelConfig; subagentAssistEnabled: boolean;
  subagentMaxParallel: number; pinnedDocCount: number; scopedDocCount: number; totalContextDocCount: number;
  upstreamHandoffCount: number; upstreamHandoffTitles: string[]; diagnosticSeverities: DiagnosticSeverity[];
}

export interface DiagnosticPreviewItem extends FriendlyDiagnosticCopy {
  code: string; severity: DiagnosticSeverity; rawMessage: string; formattedMessage: string; taskIds: string[]; tasks: TaskRefSummary[];
}

export interface GroupedDiagnosticsPreview {
  blockingErrors: DiagnosticPreviewItem[]; actionableWarnings: DiagnosticPreviewItem[]; backgroundInfos: DiagnosticPreviewItem[];
}

export interface PlanKpiSummary {
  totalTasks: number; executeCount: number; directExecuteCount: number; resumeCheckpointCount: number;
  skipDoneCount: number; resetRerunCount: number; autoDecomposeCount: number; leafCount: number; rollupCount: number;
  humanConfirmCount: number; errorCount: number; warningCount: number; infoCount: number;
  contextDocCount: number; pinnedDocCount: number; channelCount: number;
}

export interface CompiledPlanPreviewInput {
  plan: CompiledPlan; tasks: TaskNode[]; edges?: TaskEdge[]; docs: MasterContextDoc[]; workspaces?: Workspace[];
  activeWorkspace?: Workspace | null; profiles?: ConnectorProfile[]; presets?: ProviderModelPreset[];
  resetDoneTasks: boolean; orchestratorOverride?: OrchestratorOverrideInput; runMode?: RunMode;
  executionMode?: ExecutionMode; locale?: PreviewLocale;
}

export interface CompiledPlanPreviewModel {
  workspace: WorkspacePreviewMeta; runMode: RunModePreviewMeta; executionMode: ExecutionModePreviewMeta;
  entryTasks: TaskRefSummary[]; kpis: PlanKpiSummary;
  resettableTasksCount: number; unexpandedHumanLeafIds: string[]; diagnostics: DiagnosticPreviewItem[];
  groupedDiagnostics: GroupedDiagnosticsPreview; defaultModelSummary: DefaultModelSummary; tasks: TaskPreviewItem[];
  contextPlanRows: ContextPlanPreviewItem[]; channels: ChannelPreviewItem[]; visibilityRows: VisibilityPreviewItem[];
}

const UUID_RE = /\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b/gi;
const UUID_EXACT_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const RESETTABLE_STATUSES = new Set<TaskStatus>(["done", "failed", "in_review", "blocked", "claimed", "running"]);
const PROVIDER_LABELS: Record<AgentProvider, string> = { antigravity: "Antigravity", codex: "Codex", gemini: "Gemini", claude: "Claude", custom: "Custom", mock: "Mock" };

export const shortTaskId = (id: string): string => shortId(id, 8);
export const isResettableTaskStatus = (status?: TaskStatus | null): boolean => Boolean(status && RESETTABLE_STATUSES.has(status));

function readableTaskTitle(task: TaskNode | undefined): string {
  if (!task) return "";
  const raw = task.title?.trim() ?? "";
  const hasGen = typeof task.metadata?.conversation_generated_title === "string" && task.metadata.conversation_generated_title.trim().length > 0;
  return raw || hasGen ? resolveReadableTaskTitle(task).displayTitle : "";
}

export function formatTaskDisplayLabel(taskId: string, taskMap: Map<string, TaskNode>, includeShortId = false): string {
  const title = readableTaskTitle(taskMap.get(taskId));
  const short = shortTaskId(taskId);
  return title ? (includeShortId ? `${title} (${short})` : title) : taskId.length > 12 ? short : taskId;
}

export function formatTaskRefPreview(refs: readonly Pick<TaskRefSummary, "title">[], separator = ", ", maxVisible = 2) {
  const titles = refs.map((r) => r.title);
  return { label: titles.slice(0, maxVisible).join(separator), overflow: Math.max(0, titles.length - maxVisible), tooltip: titles.join(separator) };
}

const escapeRegExp = (value: string) => value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
const isAlreadyLabeled = (before: string, title: string, rawTitle: string) =>
  before.endsWith(`${title} (`) || Boolean(rawTitle && before.endsWith(`${rawTitle} (`));

export function formatTextWithTaskTitles(text: string, taskMap: Map<string, TaskNode>): string {
  if (!text || taskMap.size === 0) return text;
  let out = text.replace(/\bhandoff:([^\s,'"\])]+)->([^\s,'"\])]+)/g, (full, fromId: string, toId: string) =>
    !taskMap.has(fromId) && !taskMap.has(toId) ? full : `handoff:${formatTaskDisplayLabel(fromId, taskMap)} → ${formatTaskDisplayLabel(toId, taskMap)}`
  );
  out = out.replace(/\btask:([^\s,'"\])]+)/g, (full, id: string) => (taskMap.has(id) ? `task:${formatTaskDisplayLabel(id, taskMap)}` : full));
  out = out.replace(UUID_RE, (match, offset: number, source: string) => {
    const task = taskMap.get(match), title = readableTaskTitle(task);
    if (!task || !title) return match;
    return isAlreadyLabeled(source.slice(0, offset), title, task.title.trim()) ? shortTaskId(match) : `${title} (${shortTaskId(match)})`;
  });

  const nonUuids = Array.from(taskMap.keys()).filter((id) => !UUID_EXACT_RE.test(id)).sort((a, b) => b.length - a.length);
  for (const id of nonUuids) {
    const task = taskMap.get(id), title = readableTaskTitle(task);
    if (!title || title === id) continue;
    const rawTitle = task?.title?.trim() ?? "", escaped = escapeRegExp(id), label = `${title} (${shortTaskId(id)})`;
    if (id.length >= 6) {
      out = out.replace(new RegExp(`(^|[^A-Za-z0-9_-])(${escaped})(?=$|[^A-Za-z0-9_-])`, "g"), (full, prefix: string, _m: string, offset: number, source: string) =>
        isAlreadyLabeled(source.slice(0, offset + prefix.length), title, rawTitle) ? full : `${prefix}${label}`
      );
    } else {
      out = out.replace(new RegExp(`(['"\\[])${escaped}(['"\\]])`, "g"), `$1${label}$2`);
    }
  }
  return out;
}

export function formatChannelName(channelName: string, taskMap: Map<string, TaskNode>, locale: PreviewLocale = "zh"): FormattedChannelLabel {
  const zh = locale === "zh";
  if (channelName.startsWith("handoff:")) {
    const rest = channelName.slice(8), arrow = rest.indexOf("->");
    if (arrow !== -1) {
      const from = formatTaskDisplayLabel(rest.slice(0, arrow), taskMap), to = formatTaskDisplayLabel(rest.slice(arrow + 2), taskMap);
      return { rawName: channelName, displayName: `${zh ? "交接：" : "Handoff: "}${from} → ${to}`, kind: "handoff" };
    }
  }
  if (channelName.startsWith("task:")) {
    const label = formatTaskDisplayLabel(channelName.slice(5), taskMap);
    return { rawName: channelName, displayName: `${zh ? "任务：" : "Task: "}${label}`, kind: "task" };
  }
  if (channelName === "workspace:run") return { rawName: channelName, displayName: zh ? "工作区全局频道" : "Workspace Run", kind: "workspace" };
  return { rawName: channelName, displayName: formatTextWithTaskTitles(channelName, taskMap), kind: "custom" };
}

export function resolveTaskExecutionAction(
  task: TaskNode | undefined, isLeaf: boolean, createdByType: TaskAuthorType | undefined, resetDoneTasks: boolean
): { action: TaskExecutionAction; willReset: boolean; willAutoDecompose: boolean } {
  const status = task?.status ?? "backlog", author = createdByType ?? task?.created_by_type ?? "human";
  const humanLeaf = isLeaf && author === "human";
  if (status === "done" && !resetDoneTasks) return { action: "skip_done", willReset: false, willAutoDecompose: false };
  if (resetDoneTasks && isResettableTaskStatus(status)) return { action: "reset_rerun", willReset: true, willAutoDecompose: humanLeaf };
  const hasSession = typeof task?.metadata?.shared_conversation_id === "string" && task.metadata.shared_conversation_id.trim().length > 0;
  if (!resetDoneTasks && (status === "failed" || status === "running" || status === "claimed" || (hasSession && status !== "done" && status !== "cancelled"))) {
    return { action: "resume_checkpoint", willReset: false, willAutoDecompose: humanLeaf };
  }
  return humanLeaf ? { action: "auto_decompose", willReset: false, willAutoDecompose: true } : { action: "execute", willReset: false, willAutoDecompose: false };
}

function pickWithSource<T>(entries: ReadonlyArray<[T | null | undefined, ModelConfigSource]>): [T | null, ModelConfigSource] {
  for (const [val, src] of entries) if (val) return [val, src];
  return [null, "auto"];
}

export function resolveEffectiveModelConfig(
  task: TaskNode | undefined, orchestratorOverride: OrchestratorOverrideInput | undefined,
  profiles: ConnectorProfile[] = [], presets: ProviderModelPreset[] = DEFAULT_PROVIDER_PRESETS
): EffectiveModelConfig {
  const explicitId = readStr(task?.metadata?.connector_profile_id);
  const explicitProfile = explicitId ? profiles.find((p) => p.id === explicitId) : undefined;
  const overrideProvider = orchestratorOverride?.provider ? orchestratorOverride.provider : null;
  const [provider, providerSource] = pickWithSource<AgentProvider>([
    [task?.preferred_provider, "task"], [explicitProfile?.provider, "profile"], [overrideProvider, "orchestrator"], [profiles.find((p) => p.enabled)?.provider, "profile"],
  ]);
  const matchingProfile = explicitProfile ?? (provider ? profiles.find((p) => p.enabled && p.provider === provider) : undefined);
  const preset = provider ? findProviderPreset(presets, provider) : undefined;

  const [model, modelSource] = pickWithSource<string>([
    [readStr(task?.metadata?.model), "task"], [readStr(orchestratorOverride?.model), "orchestrator"],
    [readStr(matchingProfile?.model), "profile"], [readStr(preset?.default_model), "preset"],
  ]);
  const [effort, effortSource] = pickWithSource<ReasoningEffort>([
    [readStr(task?.metadata?.effort) as ReasoningEffort | undefined, "task"],
    [readStr(orchestratorOverride?.effort) as ReasoningEffort | undefined, "orchestrator"],
    [readStr(matchingProfile?.effort) as ReasoningEffort | undefined, "profile"],
    [readStr(preset?.default_effort) as ReasoningEffort | undefined, "preset"],
  ]);
  return { provider, providerSource, model, modelSource, effort, effortSource, profileName: matchingProfile?.name ?? null };
}

export const classifyDiagnostic = (diag: Pick<CompilerDiagnostic, "code" | "severity">): DiagnosticVisibilityBucket =>
  diag.severity === "error" ? "blocking_error" : diag.severity === "warning" ? "actionable_warning" : "background_info";

type DiagContext = { msg: string; formatted: string; p: string | null; s: string | null; taskIds: string[]; zh: boolean };
type DiagTuple = [string, string, string, string, (string | null)?, (string | null)?];

const DIAG_BUILDERS: Record<string, (c: DiagContext) => DiagTuple> = {
  DIRTY_WORKSPACE_REPO: ({ msg }) => {
    const m = msg.match(/has\s+(\d+)\s+uncommitted\/untracked\s+path\(s\):\s*\[([^\]]*)\]/i);
    const count = m?.[1] ?? null, paths = m?.[2]?.trim() || null;
    return [
      "工作区存在未提交的 Git 改动", "Uncommitted Git changes in workspace",
      count && paths ? `当前仓库有 ${count} 处未提交/未跟踪改动（${paths}）。独立分支任务会基于当前 HEAD 启动，不会包含这些本地修改。` : "当前仓库存在未提交或未跟踪的本地改动。独立分支任务会基于当前 HEAD 启动，不会包含这些本地修改。",
      count && paths ? `Repository has ${count} uncommitted/untracked path(s) (${paths}). Isolated branch tasks start from HEAD and will not include these local edits.` : "Repository has uncommitted or untracked local changes. Isolated branch tasks start from HEAD and will not include these local edits.",
      "建议先提交或暂存本地改动，或知晓运行完成后合并分支时可能出现冲突。", "Commit or stash local edits first, or expect potential merge conflicts when merging results back.",
    ];
  },
  EMPTY_WRITE_SCOPE_WILDCARD: ({ p }) => [
    "共享锁任务未限定写入范围", "Shared-lock task has no write scope",
    p ? `「${p}」采用共享锁模式且未限定写入范围，运行时将按全仓文件锁控制并发以防止冲突。` : "存在共享锁任务未限定写入范围，运行时将按全仓文件锁控制并发以防止冲突。",
    p ? `"${p}" uses shared-lock mode with an empty write scope and will acquire a broad lock at runtime to avoid file conflicts.` : "A shared-lock task has an empty write scope and will acquire a broad lock at runtime to avoid file conflicts.",
    "如需并行加速，可在任务抽屉中补充写入路径或改用独立分支隔离。", "Specify write paths in the task inspector or switch to branch isolation to enable parallel execution.",
  ],
  WORKTREE_MERGE_OVERLAP: ({ p, s }) => [
    "并行分支存在修改范围重叠", "Overlapping write scopes across parallel branches",
    p && s ? `「${p}」与「${s}」的写入范围存在重叠，将在各自独立分支中并行运行，完成后合并时可能需要处理冲突。` : "多个并行分支任务的写入范围存在重叠，完成后合并时可能需要处理冲突。",
    p && s ? `"${p}" and "${s}" have overlapping write scopes; they will run in parallel branches and may require merge reconciliation afterward.` : "Parallel branch tasks have overlapping write scopes and may require merge reconciliation afterward.",
    "可直接运行并在完成后合并，也可提前细化各任务的写入范围以降低冲突概率。", "You can run as-is and reconcile during merge, or narrow each task's write scope beforehand.",
  ],
  HIERARCHY_MAX_CHILDREN_EXCEEDED: ({ msg, p, taskIds }) => {
    const n = msg.match(/has\s+(\d+)\s+child\s+nodes/i)?.[1] ?? (taskIds.length > 1 ? String(taskIds.length - 1) : null);
    return [
      "子任务数量超出每层上限", "Too many direct subtasks in one layer",
      p && n ? `「${p}」下有 ${n} 个直接子任务，超过了每层最多 3 个子任务的限制。` : "存在父任务包含超过 3 个直接子任务，超出了每层最多 3 个子任务的限制。",
      p && n ? `"${p}" has ${n} direct subtasks, exceeding the maximum of 3 per layer.` : "A parent task exceeds the maximum of 3 direct subtasks per layer.",
      "请合并或分组整理多余子任务，使每个父任务下不超过 3 个子任务后再启动。", "Merge or regroup extra subtasks so each parent has at most 3 direct children, then try again.",
    ];
  },
  AGENT_SUBTASK_DEPTH_EXCEEDED: ({ p, s }) => [
    "智能体拆解层级超出限制", "Agent subtask depth limit exceeded",
    p && s ? `智能体创建的任务「${p}」不能继续包含智能体子任务「${s}」（智能体仅允许在人工任务下向下拆解 1 层）。` : "检测到智能体连续向下拆解超过 1 层（智能体仅允许在人工任务下创建 1 层子任务）。",
    p && s ? `Agent-created task "${p}" cannot contain agent-created child "${s}" (agents may only decompose 1 layer beneath human tasks).` : "Agent-created subtasks exceed 1 layer beneath a human task.",
    "请移除多余的嵌套智能体子任务，或将中间节点调整为人工任务后再启动。", "Remove the nested agent subtask or promote the intermediate task to a human task before starting.",
  ],
  DAG_CYCLE_DETECTED: ({ formatted }) => {
    const detail = formatted.replace(/^Cycle detected in DAG:\s*/i, "");
    return [
      "任务之间存在循环依赖", "Circular task dependency detected",
      `检测到循环依赖链路：${detail}，无法确定执行先后顺序。`, `Tasks form a dependency cycle (${detail}) and cannot be ordered.`,
      "请断开环路中的至少一条依赖连线后再运行。", "Remove at least one link in the cycle before launching.",
    ];
  },
  LEAF_HUMAN_CONFIRMATION_ENABLED: ({ msg, taskIds }) => {
    const count = msg.match(/^(\d+)\s+bottom\s+leaf/i)?.[1] ?? String(taskIds.length);
    return [
      "叶子任务完成后需人工验收", "Leaf tasks require human confirmation",
      `共 ${count} 个最底层子任务会优先执行，完成后需人工确认才会解锁上层汇总任务。`,
      `${count} bottom leaf task(s) will run first and wait for human confirmation before unlocking parent tasks.`,
    ];
  },
  DONE_TASK_SATISFIED: ({ p }) => [
    "已完成任务将自动跳过", "Completed task will be skipped",
    p ? `「${p}」已完成，本次运行将直接复用其结果。` : "存在已完成的下游任务，本次运行将直接跳过。",
    p ? `"${p}" is already done and will be reused without re-running.` : "A downstream task is already done and will be skipped.",
    "如需重新执行，可勾选上方的重置重跑选项。", "Check the reset-and-rerun option above if you want to run it again.",
  ],
  CANCELLED_DOWNSTREAM_SKIPPED: ({ p }) => [
    "已取消的下游任务已排除", "Cancelled downstream task excluded",
    p ? `已取消的任务「${p}」不会包含在本次运行中。` : "已取消的下游任务已自动从本次运行中排除。",
    p ? `Cancelled task "${p}" has been excluded from this run.` : "A cancelled downstream task has been excluded from this run.",
  ],
};

const DEFAULT_DIAG_TITLES: Record<DiagnosticVisibilityBucket, [string, string]> = {
  blocking_error: ["计划检查错误", "Plan check error"],
  actionable_warning: ["运行前注意事项", "Pre-run warning"],
  background_info: ["计划说明", "Plan note"],
};

export function formatFriendlyDiagnostic(
  diag: Pick<CompilerDiagnostic, "code" | "severity" | "message" | "task_ids">,
  taskMap: Map<string, TaskNode>,
  locale: PreviewLocale = "zh"
): FriendlyDiagnosticCopy {
  const bucket = classifyDiagnostic(diag), zh = locale === "zh";
  const formatted = formatTextWithTaskTitles(diag.message, taskMap);
  const builder = DIAG_BUILDERS[diag.code];
  if (!builder) return { bucket, friendlyTitle: DEFAULT_DIAG_TITLES[bucket][zh ? 0 : 1], friendlyMessage: formatted, actionHint: null };
  const labels = (diag.task_ids ?? []).map((id) => formatTaskDisplayLabel(id, taskMap));
  const [zhT, enT, zhM, enM, zhH = null, enH = null] = builder({
    msg: diag.message, formatted, p: labels[0] ?? formatted.match(/'([^']+)'/)?.[1]?.trim() ?? null, s: labels[1] ?? null, taskIds: diag.task_ids ?? [], zh,
  });
  return { bucket, friendlyTitle: zh ? zhT : enT, friendlyMessage: zh ? zhM : enM, actionHint: zh ? zhH : enH };
}

export function summarizeDefaultModelConfig(input: DefaultModelSummaryInput): DefaultModelSummary {
  const { profiles = [], presets = DEFAULT_PROVIDER_PRESETS, orchestratorOverride, locale = "zh" } = input;
  const zh = locale === "zh";
  const isCustomOverride = Boolean(readStr(orchestratorOverride?.provider) || readStr(orchestratorOverride?.model) || readStr(orchestratorOverride?.effort));
  const effective = resolveEffectiveModelConfig(undefined, orchestratorOverride, profiles, presets);
  if (!effective.provider && !effective.model && !effective.effort) return { label: zh ? "自动选择" : "Auto", isCustomOverride, effective };

  const providerLabel = effective.provider ? PROVIDER_LABELS[effective.provider] ?? effective.provider : null;
  const mainPart = [providerLabel, effective.model].filter(Boolean).join(" / ");
  const suffix = effective.effort ? ` (${effective.effort})` : "";
  const detail = mainPart ? `${mainPart}${suffix}` : `${zh ? "自动" : "Auto"}${suffix}`;
  const prefix = isCustomOverride ? (zh ? "自定义覆盖" : "Custom override")
    : effective.providerSource === "profile" || effective.modelSource === "profile" ? (zh ? "跟随配置" : "From profile")
    : (zh ? "默认预设" : "Default preset");
  return { label: `${prefix} · ${detail}`, isCustomOverride, effective };
}

const addToSetMap = <K, V>(map: Map<K, Set<V>>, key: K, val: V) => { let s = map.get(key); if (!s) { s = new Set(); map.set(key, s); } s.add(val); };

export function buildCompiledPlanPreview(input: CompiledPlanPreviewInput): CompiledPlanPreviewModel {
  const { plan, tasks, edges = [], docs, workspaces = [], activeWorkspace = null, profiles = [], presets = DEFAULT_PROVIDER_PRESETS, resetDoneTasks, orchestratorOverride, runMode: explicitRunMode, executionMode: explicitExecutionMode, locale = "zh" } = input;
  const zh = locale === "zh", taskMap = buildTaskMap(tasks), docMap = new Map(docs.map((d) => [d.id, d]));
  const matchedWs = workspaces.find((ws) => ws.id === plan.workspace_id) ?? activeWorkspace;
  const workspaceDefaultRunMode = normalizeRunMode(matchedWs?.default_run_mode);
  const effectiveRunMode = normalizeRunMode(explicitRunMode ?? workspaceDefaultRunMode);
  const workspaceDefaultExecutionMode = normalizeExecutionMode(matchedWs?.default_execution_mode);
  const effectiveExecutionMode = normalizeExecutionMode(explicitExecutionMode ?? workspaceDefaultExecutionMode);

  const workspace: WorkspacePreviewMeta = {
    id: matchedWs?.id ?? plan.workspace_id, name: matchedWs?.name ?? plan.workspace_id,
    rootPath: matchedWs?.root_path ?? "", defaultIsolation: matchedWs?.default_isolation ?? "git_worktree",
    defaultRunMode: workspaceDefaultRunMode, defaultExecutionMode: workspaceDefaultExecutionMode,
  };
  const runModeMeta: RunModePreviewMeta = effectiveRunMode === "turbo"
    ? { mode: "turbo", badgeLabel: zh ? "Turbo 自动评审合并" : "Turbo Auto Review & Merge", summaryHint: zh ? "Turbo 模式：模型将自动评审待确认项、同意通过并整体合并子分支，解锁父任务自动汇总（遇到拒绝或致命风险时升级人工介入）。" : "Turbo mode: AI reviewer automatically summarizes, approves, and merges leaf worktree branches to unlock parent roll-ups (escalates to human on reject or blocking risk).", autoApproveAndMerge: true }
    : { mode: "default", badgeLabel: zh ? "默认模式（人工评审）" : "Default Mode (Human Review)", summaryHint: zh ? "默认模式：叶子任务完成后将暂停待审批，由您自行评审确认后再合并分支并推进父任务。" : "Default mode: leaf tasks pause in review for your manual confirmation before merging branches and advancing parent roll-ups.", autoApproveAndMerge: false };

  const plannedTasks = Array.isArray(plan.tasks) ? plan.tasks : [];
  const plannedTaskSet = new Set(plannedTasks.map((pt) => pt.task_id));
  const orderIndexByTask = new Map(plannedTasks.map((pt, idx) => [pt.task_id, idx]));
  const toTaskRef = (id: string): TaskRefSummary => ({ id, title: formatTaskDisplayLabel(id, taskMap), shortId: shortTaskId(id), orderIndex: orderIndexByTask.get(id) ?? null });
  const toDocRef = (id: string): DocRefSummary => { const d = docMap.get(id); return { id, title: d?.title ?? d?.slug ?? id, slug: d?.slug ?? id, pinned: Boolean(d?.pinned) }; };

  const fallbackDeps = new Map<string, Set<string>>();
  for (const e of edges) if (plannedTaskSet.has(e.from_task_id) && plannedTaskSet.has(e.to_task_id)) addToSetMap(fallbackDeps, e.from_task_id, e.to_task_id);
  for (const t of tasks) if (t.parent_task_id && plannedTaskSet.has(t.parent_task_id) && plannedTaskSet.has(t.id)) addToSetMap(fallbackDeps, t.parent_task_id, t.id);

  const dependsOnByTask = new Map<string, string[]>(), unlocksByTask = new Map<string, string[]>();
  for (const pt of plannedTasks) {
    const raw = Array.isArray(pt.depends_on_task_ids) ? pt.depends_on_task_ids : Array.from(fallbackDeps.get(pt.task_id) ?? []).sort();
    const deps = Array.from(new Set(raw.filter((d) => d !== pt.task_id)));
    dependsOnByTask.set(pt.task_id, deps);
    for (const depId of deps) {
      let list = unlocksByTask.get(depId);
      if (!list) { list = []; unlocksByTask.set(depId, list); }
      if (!list.includes(pt.task_id)) list.push(pt.task_id);
    }
  }

  const leafSet = new Set(plan.leaf_task_ids ?? []), humanConfirmSet = new Set(plan.human_confirm_task_ids ?? []);
  const contextByTask = new Map((plan.context_plan ?? []).map((e) => [e.task_id, e]));
  const diagSevByTask = new Map<string, Set<DiagnosticSeverity>>();
  const groupedDiagnostics: GroupedDiagnosticsPreview = { blockingErrors: [], actionableWarnings: [], backgroundInfos: [] };
  const bucketKey: Record<DiagnosticVisibilityBucket, keyof GroupedDiagnosticsPreview> = { blocking_error: "blockingErrors", actionable_warning: "actionableWarnings", background_info: "backgroundInfos" };

  const diagnostics: DiagnosticPreviewItem[] = (plan.diagnostics ?? []).map((d) => {
    for (const tid of d.task_ids) addToSetMap(diagSevByTask, tid, d.severity);
    const friendly = formatFriendlyDiagnostic(d, taskMap, locale);
    const item: DiagnosticPreviewItem = {
      code: d.code, severity: d.severity, rawMessage: d.message, formattedMessage: formatTextWithTaskTitles(d.message, taskMap),
      taskIds: d.task_ids, tasks: d.task_ids.map(toTaskRef), ...friendly,
    };
    groupedDiagnostics[bucketKey[friendly.bucket]].push(item);
    return item;
  });

  let directExecuteCount = 0, resumeCheckpointCount = 0, skipDoneCount = 0, resetRerunCount = 0, autoDecomposeCount = 0, leafCount = 0, rollupCount = 0, humanConfirmCount = 0;

  const taskItems: TaskPreviewItem[] = plannedTasks.map((pt, idx) => {
    const task = taskMap.get(pt.task_id);
    const isLeaf = typeof pt.is_leaf === "boolean" ? pt.is_leaf : leafSet.has(pt.task_id);
    const authorType: TaskAuthorType = pt.created_by_type ?? task?.created_by_type ?? "human";
    const requiresHumanConfirmation = Boolean(pt.requires_human_confirmation || humanConfirmSet.has(pt.task_id));
    const { action, willReset, willAutoDecompose } = resolveTaskExecutionAction(task, isLeaf, authorType, resetDoneTasks);

    if (action === "execute") directExecuteCount += 1;
    else if (action === "resume_checkpoint") resumeCheckpointCount += 1;
    else if (action === "skip_done") skipDoneCount += 1;
    else if (action === "reset_rerun") resetRerunCount += 1;
    if (willAutoDecompose) autoDecomposeCount += 1;
    if (isLeaf) leafCount += 1; else rollupCount += 1;
    if (requiresHumanConfirmation) humanConfirmCount += 1;

    const ctx = contextByTask.get(pt.task_id), writeScope = pt.write_scope ?? [], upstreamIds = ctx?.upstream_handoff_task_ids ?? [];
    const uniqueDocs = new Set([...(ctx?.pinned_doc_ids ?? []), ...(ctx?.doc_ids ?? [])]);
    return {
      orderIndex: idx, sequentialPosition: null, taskId: pt.task_id, title: formatTaskDisplayLabel(pt.task_id, taskMap), shortId: shortTaskId(pt.task_id),
      status: task?.status ?? "backlog", priority: task?.priority ?? 0, priorityLevel: resolveTaskPriorityLevel(task),
      authorType, role: isLeaf ? "leaf" : "rollup", action, willReset, willAutoDecompose,
      requiresHumanConfirmation, isolationMode: pt.isolation_mode, writeScope,
      isSharedLockEmptyScopeRisk: pt.isolation_mode === "shared_lock" && writeScope.length === 0, worktreeBranch: pt.worktree_branch ?? null,
      dependsOn: (dependsOnByTask.get(pt.task_id) ?? []).map(toTaskRef), unlocks: (unlocksByTask.get(pt.task_id) ?? []).map(toTaskRef),
      effectiveModel: resolveEffectiveModelConfig(task, orchestratorOverride, profiles, presets),
      subagentAssistEnabled: normalizeSubagentAssist(task?.metadata), subagentMaxParallel: normalizeSubagentMaxParallel(task?.metadata),
      pinnedDocCount: ctx?.pinned_doc_ids.length ?? 0, scopedDocCount: ctx?.doc_ids.length ?? 0, totalContextDocCount: uniqueDocs.size,
      upstreamHandoffCount: upstreamIds.length, upstreamHandoffTitles: upstreamIds.map((u) => formatTaskDisplayLabel(u, taskMap)),
      diagnosticSeverities: Array.from(diagSevByTask.get(pt.task_id) ?? []),
    };
  });

  const includedIds = plan.included_task_ids ?? [];
  if (taskItems.length === 0 && includedIds.length > 0) {
    leafCount = leafSet.size; rollupCount = Math.max(0, includedIds.length - leafCount); humanConfirmCount = humanConfirmSet.size;
  }

  const uniqueContextDocs = new Set<string>(), uniquePinnedDocs = new Set<string>();
  const contextPlanRows: ContextPlanPreviewItem[] = (plan.context_plan ?? []).map((entry) => {
    for (const d of entry.pinned_doc_ids) { uniquePinnedDocs.add(d); uniqueContextDocs.add(d); }
    for (const d of entry.doc_ids) uniqueContextDocs.add(d);
    return {
      taskId: entry.task_id, taskTitle: formatTaskDisplayLabel(entry.task_id, taskMap), shortId: shortTaskId(entry.task_id),
      orderIndex: orderIndexByTask.get(entry.task_id) ?? null, pinnedDocs: entry.pinned_doc_ids.map(toDocRef),
      scopedDocs: entry.doc_ids.map(toDocRef), upstreamHandoffs: entry.upstream_handoff_task_ids.map(toTaskRef),
    };
  });
  const channels: ChannelPreviewItem[] = (plan.channels ?? []).map((ch) => {
    const f = formatChannelName(ch.name, taskMap, locale);
    return { rawName: ch.name, displayName: f.displayName, kind: f.kind, topic: formatTextWithTaskTitles(ch.topic, taskMap), messageBudget: ch.message_budget, participants: ch.participant_task_ids.map(toTaskRef) };
  });
  const visibilityRows: VisibilityPreviewItem[] = (plan.visibility_matrix ?? []).map((v) => ({
    taskId: v.task_id, taskTitle: formatTaskDisplayLabel(v.task_id, taskMap), shortId: shortTaskId(v.task_id),
    orderIndex: orderIndexByTask.get(v.task_id) ?? null, discoveryMode: v.discovery_mode,
    visiblePeers: v.visible_peer_task_ids.map(toTaskRef), visibleChannels: v.visible_channels.map((ch) => formatChannelName(ch, taskMap, locale)),
  }));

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
    id: item.taskId, title: item.title, shortId: item.shortId, orderIndex: idx,
  }));
  const queuePreview = queueOrder.map((ref, idx) => `#${idx + 1} ${ref.title}`).join(" → ");
  const executionModeMeta: ExecutionModePreviewMeta = effectiveExecutionMode === "parallel"
    ? {
        mode: "parallel", isSequentialSingleWindow: false,
        badgeLabel: zh ? "并行多窗执行" : "Parallel Multi-Window",
        summaryHint: zh ? "并行模式：无依赖关系的叶子任务将按隔离策略并发执行，各自维护独立对话窗口。" : "Parallel mode: independent leaf tasks run concurrently across separate sessions according to their isolation strategy.",
        queueOrder, queuePreview,
      }
    : {
        mode: "sequential_single_window", isSequentialSingleWindow: true,
        badgeLabel: zh ? "顺序单窗（默认）" : "Sequential Single-Window (Default)",
        summaryHint: zh ? "所有任务将在同一对话窗口内串行沟通，自动研判反问并增量调整下步内容。" : "All tasks will communicate sequentially in one shared conversation window, automatically triaging follow-up questions and incrementally adjusting subsequent steps.",
        queueOrder, queuePreview,
      };

  return {
    workspace, runMode: runModeMeta, executionMode: executionModeMeta, entryTasks: (plan.entry_task_ids ?? []).map(toTaskRef),
    kpis: {
      totalTasks: includedIds.length, executeCount: Math.max(0, taskItems.length - skipDoneCount), directExecuteCount,
      resumeCheckpointCount, skipDoneCount, resetRerunCount, autoDecomposeCount, leafCount, rollupCount, humanConfirmCount,
      errorCount: groupedDiagnostics.blockingErrors.length, warningCount: groupedDiagnostics.actionableWarnings.length,
      infoCount: groupedDiagnostics.backgroundInfos.length, contextDocCount: uniqueContextDocs.size,
      pinnedDocCount: uniquePinnedDocs.size, channelCount: channels.length,
    },
    resettableTasksCount: includedIds.filter((id) => isResettableTaskStatus(taskMap.get(id)?.status)).length,
    unexpandedHumanLeafIds: (plan.leaf_task_ids ?? []).filter((id) => {
      const t = taskMap.get(id);
      return Boolean(t && (t.created_by_type ?? "human") === "human" && (resetDoneTasks || t.status !== "done"));
    }),
    diagnostics, groupedDiagnostics,
    defaultModelSummary: summarizeDefaultModelConfig({ profiles, presets, orchestratorOverride, locale }),
    tasks: taskItems, contextPlanRows, channels, visibilityRows,
  };
}
