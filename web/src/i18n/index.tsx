import { createContext, useContext, useEffect, useState, type ReactNode } from "react";
import type {
  ApprovalKind, ApprovalPolicy, DialogueTriageAction, DiscoveryMode, EdgeKind, ExecutionMode, IsolationMode, PriorityLevel, RunMode, RunStatus,
  ScheduleKind, ScheduleRunStatus, TaskAuthorType, TaskStatus,
} from "../types";
import { detectInitialLocale, getCurrentLocale, setActiveLocale, tFor, type Locale } from "./locale";

export { getCurrentLocale, tFor, type Locale };

interface I18nContextValue {
  locale: Locale;
  setLocale: (next: Locale) => void;
  toggleLocale: () => void;
  t: (zh: string, en: string) => string;
  tr: (zh: string, en: string) => string;
  taskStatusLabel: (status: TaskStatus, short?: boolean) => string;
  taskPhaseLabel: (phase: string, mergeStatus?: string) => string;
  runStatusLabel: (status: RunStatus) => string;
  runModeLabel: (mode?: RunMode | null) => string;
  runModeDescription: (mode?: RunMode | null) => string;
  executionModeLabel: (mode?: ExecutionMode | null) => string;
  executionModeDescription: (mode?: ExecutionMode | null) => string;
  dialogueActionLabel: (action?: DialogueTriageAction | null) => string;
  auditEventLabel: (eventType: string) => string;
  priorityLabel: (level: PriorityLevel, includeCode?: boolean) => string;
  scheduleKindLabel: (kind: ScheduleKind) => string;
  scheduleStatusLabel: (status?: ScheduleRunStatus | null) => string;
  isolationLabel: (mode: IsolationMode) => string;
  edgeKindLabel: (kind: EdgeKind) => string;
  discoveryModeLabel: (mode: DiscoveryMode) => string;
  approvalPolicyLabel: (policy: ApprovalPolicy) => string;
  approvalKindLabel: (kind: ApprovalKind) => string;
  authorLabel: (author?: TaskAuthorType | null) => string;
  wsStateLabel: (state: string) => string;
}

const I18nContext = createContext<I18nContextValue | null>(null);

export function I18nProvider({ children }: { children: ReactNode }) {
  const [locale, setLocaleState] = useState<Locale>(detectInitialLocale);

  useEffect(() => {
    setActiveLocale(locale);
    window.localStorage.setItem("lokiro-locale", locale);
    document.documentElement.lang = locale === "zh" ? "zh-CN" : "en";
    document.title = locale === "zh" ? "Lokiro — 多智能体协同工作空间" : "Lokiro — Multi-Agent Collaborative Working Space";
  }, [locale]);

  const setLocale = (next: Locale) => setLocaleState(next);
  const toggleLocale = () => setLocaleState((prev) => (prev === "zh" ? "en" : "zh"));
  const t = (zh: string, en: string) => (locale === "zh" ? zh : en);

  const taskStatusLabel = (status: TaskStatus, short = true): string => {
    const map: Record<TaskStatus, [string, string, string, string]> = {
      backlog: ["待办", "待办（草稿）", "Backlog", "Backlog (Draft)"], ready: ["就绪", "就绪", "Ready", "Ready"], claimed: ["已认领", "已认领", "Claimed", "Claimed"], running: ["执行中", "执行中", "Running", "Running"], in_review: ["待审批", "待审批（验收）", "In Review", "In Review (Approval)"], done: ["已完成", "已完成", "Done", "Done (Completed)"],
      blocked: ["已阻塞", "已阻塞", "Blocked", "Blocked"], failed: ["失败", "失败", "Failed", "Failed"], cancelled: ["已取消", "已取消", "Cancelled", "Cancelled"],
    };
    const entry = map[status] ?? map.backlog;
    if (locale === "zh") return short ? entry[0] : entry[1];
    return short ? entry[2] : entry[3];
  };

  const taskPhaseLabel = (phase: string, mergeStatus?: string): string => {
    if (phase === "decomposing") return t("拆解中", "Decomposing");
    if (phase === "merging") {
      if (mergeStatus === "conflict_resolving") return t("合并冲突协同中", "Resolving Conflict");
      if (mergeStatus === "escalated") return t("合并待介入", "Merge Escalated");
      if (mergeStatus === "failed") return t("合并失败", "Merge Failed");
      if (mergeStatus === "merged") return t("子分支已合并", "Branches Merged");
      return t("合并中", "Merging");
    }
    if (phase === "optimizing") return t("合并优化中", "Optimizing & Rolling Up");
    if (phase === "optimized") return t("优化完成", "Optimized");
    if (phase === "parent_rollup") return t("父节点合并优化", "Parent Rollup");
    return t("执行中", "Executing");
  };

  const runStatusLabel = (status: RunStatus): string => {
    const map: Record<RunStatus, [string, string]> = { pending: ["待启动", "Pending"], running: ["运行中", "Running"], paused: ["已暂停", "Paused"], waiting_approval: ["等待审批", "Waiting Approval"], completed: ["已完成", "Completed"], failed: ["已失败", "Failed"], cancelled: ["已取消", "Cancelled"] };
    const pair = map[status] ?? map.pending;
    return locale === "zh" ? pair[0] : pair[1];
  };

  const runModeLabel = (mode?: RunMode | null): string =>
    mode === "turbo" ? t("Turbo 模式", "Turbo") : t("默认模式", "Default");

  const runModeDescription = (mode?: RunMode | null): string =>
    mode === "turbo"
      ? t("模型自动同意评审并整体合并", "AI auto-reviews, approves & merges branches")
      : t("用户自行评审确认", "Human review before merging");

  const executionModeLabel = (mode?: ExecutionMode | null): string =>
    mode === "parallel" ? t("并行模式", "Parallel") : t("顺序单窗", "Sequential Single-Window");

  const executionModeDescription = (mode?: ExecutionMode | null): string =>
    mode === "parallel"
      ? t("无依赖任务可并发执行于独立会话", "Independent tasks run concurrently in separate sessions")
      : t(
          "所有任务在同一对话窗口内串行沟通，自动研判反问并增量调整下步内容",
          "All tasks execute sequentially in one shared conversation window, auto-triaging questions and incrementally adjusting next steps"
        );

  const dialogueActionLabel = (action?: DialogueTriageAction | null): string => {
    const norm = typeof action === "string" ? action.trim().toLowerCase() : "";
    switch (norm) {
      case "answer_in_same_window":
      case "reply_in_window":
      case "reply_clarification":
        return t("同窗自动答复", "Auto-Reply in Window");
      case "append_incremental_context":
      case "append_context":
      case "append_context_next":
      case "append_next_context":
        return t("增量补充至下步", "Append Context to Next");
      case "adjust_next_task_content":
      case "adjust_next_task":
      case "adjust_task":
      case "adjust_content":
        return t("调整下步任务内容", "Adjust Next Task");
      case "escalate_to_human":
      case "escalate_human":
      case "escalate":
        return t("升级人工澄清", "Escalate to Human");
      case "proceed_as_is":
      case "continue":
      case "continue_next":
      case "proceed":
      case "none":
        return t("直接推进下步", "Proceed to Next");
      default:
        return action ? String(action) : t("对话研判", "Dialogue Triage");
    }
  };

  const auditEventLabel = (eventType: string): string => {
    const map: Record<string, [string, string]> = {
      "run.execution_mode_changed": ["执行策略切换", "Execution Mode Changed"],
      "run.mode_changed": ["评审模式切换", "Run Mode Changed"],
      "dialogue.triage_evaluated": ["对话研判评估", "Dialogue Triage Evaluated"],
      "dialogue.clarification_replied": ["同窗反问已答复", "Clarification Replied"],
      "dialogue.context_appended": ["增量上下文补充", "Incremental Context Appended"],
      "dialogue.task_adjusted": ["下步任务内容调整", "Next Task Adjusted"],
      "dialogue.escalated": ["反问升级人工澄清", "Clarification Escalated"],
    };
    const pair = map[eventType];
    return pair ? (locale === "zh" ? pair[0] : pair[1]) : eventType;
  };

  const priorityLabel = (level: PriorityLevel, includeCode = false): string => {
    const map: Record<PriorityLevel, [string, string]> = {
      P0: ["紧急", "Urgent"],
      P1: ["高", "High"],
      P2: ["中", "Medium"],
      P3: ["低", "Low"],
    };
    const pair = map[level] ?? map.P3;
    const text = locale === "zh" ? pair[0] : pair[1];
    return includeCode ? `${level} · ${text}` : text;
  };

  const scheduleKindLabel = (kind: ScheduleKind): string => {
    const map: Record<ScheduleKind, [string, string]> = {
      once: ["单次定时", "Once"],
      interval: ["固定周期", "Interval"],
      cron: ["Cron 表达式", "Cron"],
    };
    const pair = map[kind] ?? map.cron;
    return locale === "zh" ? pair[0] : pair[1];
  };

  const scheduleStatusLabel = (status?: ScheduleRunStatus | null): string => {
    const map: Record<ScheduleRunStatus, [string, string]> = {
      idle: ["等待触发", "Idle"],
      triggered: ["已触发", "Triggered"],
      skipped_busy: ["忙碌跳过", "Skipped (Busy)"],
      completed: ["已完成", "Completed"],
      failed: ["触发失败", "Failed"],
    };
    const pair = (status ? map[status] : undefined) ?? map.idle;
    return locale === "zh" ? pair[0] : pair[1];
  };

  const isolationLabel = (mode: IsolationMode): string => { if (mode === "git_worktree") return t("Git 工作树", "GitWorktree"); if (mode === "read_only") return t("只读", "ReadOnly"); return t("共享文件锁", "SharedLock"); };

  const edgeKindLabel = (kind: EdgeKind): string => { if (kind === "artifact_handoff") return t("产物交接", "ArtifactHandoff"); if (kind === "soft_context") return t("软上下文", "SoftContext"); return t("硬依赖", "HardDep"); };

  const discoveryModeLabel = (mode: DiscoveryMode): string => {
    const map: Record<DiscoveryMode, [string, string]> = { isolated: ["完全隔离", "Isolated"], up_down_only: ["仅上下游", "UpDownOnly"], channel_scoped: ["频道限定", "ChannelScoped"], workspace_wide: ["工作区全局", "WorkspaceWide"] };
    const pair = map[mode] ?? map.up_down_only;
    return locale === "zh" ? pair[0] : pair[1];
  };

  const approvalPolicyLabel = (policy: ApprovalPolicy): string => {
    const map: Record<ApprovalPolicy, [string, string]> = { none: ["无（叶子默认验收）", "None"], before_execute: ["执行前审批", "BeforeExecute"], on_context_write: ["写上下文审批", "OnContextWrite"], on_complete: ["完成后验收", "OnComplete"], always: ["始终审批", "Always"] };
    const pair = map[policy] ?? map.none;
    return locale === "zh" ? pair[0] : pair[1];
  };

  const approvalKindLabel = (kind: ApprovalKind): string => {
    const map: Record<ApprovalKind, [string, string]> = {
      command_execution: ["运行时命令审批", "Runtime Command Approval"], context_patch: ["主上下文变更提案", "Master Context Patch"], task_completion: ["任务交付与验收", "Handoff & Completion"], task_execution: ["任务启动闸门", "Task Start Gate"], file_conflict_override: ["文件冲突覆盖", "File Conflict Override"], custom: ["智能体升级审批", "Agent Escalation"],
    };
    const pair = map[kind] ?? map.custom;
    return locale === "zh" ? pair[0] : pair[1];
  };

  const authorLabel = (author?: TaskAuthorType | null): string => { if (author === "agent") return "Agent"; return t("人工", "Human"); };

  const wsStateLabel = (state: string): string => { if (state === "connected") return t("实时", "Live"); if (state === "connecting") return t("连接中...", "Connecting..."); if (state === "reconnecting") return t("重连中...", "Reconnecting..."); return t("已断开", "Disconnected"); };

  return (<I18nContext.Provider value={{ locale, setLocale, toggleLocale, t, tr: t, taskStatusLabel, taskPhaseLabel, runStatusLabel, runModeLabel, runModeDescription, executionModeLabel, executionModeDescription, dialogueActionLabel, auditEventLabel, priorityLabel, scheduleKindLabel, scheduleStatusLabel, isolationLabel, edgeKindLabel, discoveryModeLabel, approvalPolicyLabel, approvalKindLabel, authorLabel, wsStateLabel, }} > {children} </I18nContext.Provider>);
}

export function useI18n(): I18nContextValue {
  const ctx = useContext(I18nContext);
  if (!ctx) { throw new Error("useI18n must be used within an I18nProvider"); }
  return ctx;
}
