import { useState } from "react";
import { AlertTriangle, Check, CheckCircle2, Copy, GitMerge, HelpCircle, Link2, Loader2, MessageSquare, Pencil, Sparkles, XCircle } from "lucide-react";
import { useI18n } from "../../i18n";
import type { ConversationRunState, TaskLiveActivity, TaskStatus } from "../../types";
import { shortId } from "../../utils/format";
import { resolveModelDisplay } from "../../utils/modelPresets";
import { ModelTelemetryBadges } from "./StatusBadges";

export type LiveActivityView = Omit<TaskLiveActivity, "phase"> & {
  phase: string;
  stepRole?: "leaf" | "parent_rollup";
  mergeStatus?: "merging" | "conflict_resolving" | "escalated" | "merged" | "failed";
  mergedChildCount?: number;
  totalChildCount?: number;
  activeMergeTaskIds?: string[];
  conflictedFiles?: string[];
};

interface TaskConversationBadgeProps {
  activity: LiveActivityView;
  taskStatus?: TaskStatus;
  variant?: "compact" | "detailed";
  onCopied?: (conversationId: string) => void;
}

function conversationStateLabel(state: ConversationRunState | undefined, t: (zh: string, en: string) => string): string {
  if (state === "starting") return t("启动对话", "Starting");
  if (state === "RUN_STATE_RUNNING") return t("对话运行中", "Conv Running");
  if (state === "RUN_STATE_IDLE") return t("对话空闲", "Conv Idle");
  if (state === "RUN_STATE_CANCELLING") return t("对话取消中", "Cancelling");
  if (state === "failed") return t("对话失败", "Failed");
  return t("已关联", "Linked");
}

export function TaskConversationBadge({ activity, taskStatus, variant = "compact", onCopied }: TaskConversationBadgeProps) {
  const { t } = useI18n();
  const [copied, setCopied] = useState(false);

  const effectiveConversationId = activity.singleWindowConversationId ?? activity.conversationId;
  const isSingleWindow = Boolean(activity.singleWindowMode || activity.singleWindowConversationId);
  const incrementalNotesCount = activity.dialogueIncrementalNotes?.length ?? 0;
  const adjustmentsCount = activity.dialogueAdjustments?.length ?? 0;
  const clarificationRounds = activity.dialogueClarificationRounds ?? 0;
  const pendingQuestions = activity.pendingClarificationQuestions ?? [];
  const hasPendingClarification = pendingQuestions.length > 0 || Boolean(activity.pendingClarificationSummary);

  const isDecomposing = activity.phase === "decomposing";
  const isMerging = activity.phase === "merging";
  const isOptimizing = activity.phase === "optimizing" || activity.stepRole === "parent_rollup";
  const ms = activity.mergeStatus;
  const isConflictResolving = isMerging && ms === "conflict_resolving";
  const isMergeEscalated = isMerging && ms === "escalated";
  const isMergeFailed = isMerging && ms === "failed";
  const isMergeActive = isMerging && (activity.active || ms === "merging" || isConflictResolving);
  const isRunning = isMergeActive || (activity.active && (activity.conversationState === "RUN_STATE_RUNNING" || activity.conversationState === "starting" || !activity.conversationState));
  const isFailed = isMergeEscalated || isMergeFailed || activity.conversationState === "failed" || activity.conversationState === "RUN_STATE_CANCELLING";
  const mergeProg = typeof activity.mergedChildCount === "number" && typeof activity.totalChildCount === "number" && activity.totalChildCount > 0
    ? ` (${activity.mergedChildCount}/${activity.totalChildCount})`
    : "";

  const runSuffix = activity.conversationState === "RUN_STATE_RUNNING" ? t("对话运行中", "Conv Running") : t("启动对话", "Starting");
  const statusText = (() => {
    if (hasPendingClarification) return t("模型反问 · 待澄清", "Clarification Pending");
    if (isDecomposing) {
      if (activity.active) return `${t("AI 拆解中", "Decomposing")} · ${runSuffix}`;
      if (isFailed) return t("AI 拆解失败", "Decompose Failed");
      const n = activity.createdSubtasks ?? 0;
      return n > 0 ? t(`已拆解 (+${n})`, `Decomposed (+${n})`) : t("拆解完成", "Decomposed");
    }
    if (isMerging) {
      if (isConflictResolving) return `${t("合并冲突协同中", "Resolving Merge Conflict")}${mergeProg}`;
      if (isMergeEscalated) return t("合并待人工介入", "Merge Escalated");
      if (isMergeFailed) return t("分支合并失败", "Branch Merge Failed");
      if (isMergeActive) return `${t("合并子分支中", "Merging Branches")}${mergeProg}`;
      if (taskStatus === "done") return `${t("已合并 · 已完成", "Merged · Done")}${mergeProg}`;
      if (taskStatus === "in_review") return t("已完成 · 待验收", "Completed · In Review");
      return `${t("子分支已合并", "Branches Merged")}${mergeProg}`;
    }
    if (isOptimizing) {
      if (activity.active) return `${t("合并优化中", "Optimizing")} · ${runSuffix}`;
      if (isFailed) return t("合并优化失败", "Optimization Failed");
      if (taskStatus === "done") return t("优化完成", "Optimized");
      if (taskStatus === "in_review") return t("优化完成 · 待验收", "Optimized · In Review");
      return conversationStateLabel(activity.conversationState, t);
    }
    if (activity.active) return `${t("执行中", "Executing")} · ${runSuffix}`;
    if (isFailed) return conversationStateLabel(activity.conversationState, t);
    if (taskStatus === "done") return t("已完成", "Completed");
    if (taskStatus === "in_review") return t("已完成 · 待验收", "Completed · In Review");
    return conversationStateLabel(activity.conversationState, t);
  })();

  const handleCopyId = async (e: React.MouseEvent) => {
    e.stopPropagation();
    if (!effectiveConversationId) return;
    try {
      await navigator.clipboard?.writeText(effectiveConversationId);
      setCopied(true);
      onCopied?.(effectiveConversationId);
      window.setTimeout(() => setCopied(false), 1500);
    } catch { /* ignore */ }
  };

  const toneCls = hasPendingClarification ? "border-amber-400/80 bg-amber-500/12 text-amber-950 dark:border-amber-500/50 dark:bg-amber-500/18 dark:text-amber-100"
    : isConflictResolving ? "border-amber-300/80 bg-amber-500/10 text-amber-900 dark:border-amber-500/45 dark:bg-amber-500/15 dark:text-amber-200"
    : isFailed ? "border-rose-300/70 bg-rose-500/10 text-rose-700 dark:border-rose-500/40 dark:bg-rose-500/15 dark:text-rose-200"
    : isMergeActive ? "border-cyan-300/80 bg-cyan-500/10 text-cyan-900 dark:border-cyan-500/45 dark:bg-cyan-500/15 dark:text-cyan-200"
    : isDecomposing && activity.active ? "border-violet-300/70 bg-violet-500/10 text-violet-800 dark:border-violet-500/40 dark:bg-violet-500/15 dark:text-violet-200"
    : isOptimizing && activity.active ? "border-sky-300/80 bg-sky-500/10 text-sky-900 dark:border-sky-500/45 dark:bg-sky-500/15 dark:text-sky-200"
    : activity.active ? "border-indigo-300/70 bg-indigo-500/10 text-indigo-800 dark:border-indigo-500/40 dark:bg-indigo-500/15 dark:text-indigo-200"
    : taskStatus === "done" ? "border-emerald-300/60 bg-emerald-500/8 text-emerald-800 dark:border-emerald-500/35 dark:bg-emerald-500/12 dark:text-emerald-200"
    : taskStatus === "in_review" ? "border-violet-300/60 bg-violet-500/8 text-violet-800 dark:border-violet-500/35 dark:bg-violet-500/12 dark:text-violet-200"
    : isMerging ? "border-teal-300/60 bg-teal-500/8 text-teal-800 dark:border-teal-500/35 dark:bg-teal-500/12 dark:text-teal-200"
    : isSingleWindow ? "border-indigo-200/80 bg-indigo-50/60 text-indigo-900 dark:border-indigo-500/30 dark:bg-indigo-950/30 dark:text-indigo-200"
    : "border-zinc-200/80 bg-zinc-50 text-zinc-700 dark:border-zinc-800 dark:bg-zinc-950/70 dark:text-zinc-300";

  const detailLine = hasPendingClarification
    ? (activity.pendingClarificationSummary ?? pendingQuestions[0] ?? activity.message)
    : (activity.error ?? activity.summary ?? activity.message);
  const shortConvId = effectiveConversationId ? `#${shortId(effectiveConversationId)}` : null;
  const modelInfo = resolveModelDisplay(activity);

  const renderPhaseIcon = (cls: string) => {
    if (hasPendingClarification) return <HelpCircle className={`${cls} text-amber-600 dark:text-amber-300`} />;
    if (isRunning) return <Loader2 className={`${cls} animate-spin`} />;
    if (isMergeEscalated) return <AlertTriangle className={cls} />;
    if (isFailed) return <XCircle className={cls} />;
    if (isMerging) return <GitMerge className={`${cls} text-teal-600 dark:text-teal-300`} />;
    if (isDecomposing) return <Sparkles className={`${cls} text-violet-500`} />;
    if (isOptimizing) return taskStatus === "done" ? <CheckCircle2 className={`${cls} text-emerald-500`} /> : <Sparkles className={`${cls} text-sky-500`} />;
    if (taskStatus === "done" || taskStatus === "in_review") return <CheckCircle2 className={`${cls} ${taskStatus === "done" ? "text-emerald-500" : "text-violet-500"}`} />;
    return variant === "detailed" ? <CheckCircle2 className={`${cls} text-emerald-500`} /> : <MessageSquare className={`${cls} opacity-75`} />;
  };

  if (variant === "detailed") {
    return (
      <div className={`rounded-xl border p-3 ${toneCls}`}>
        <div className="lk-row-between">
          <div className="lk-row gap-1.5 text-[11px] font-semibold">{renderPhaseIcon("h-3.5 w-3.5 shrink-0")} <span>{statusText}</span></div>
          <div className="flex flex-wrap items-center gap-1.5 text-[10px]">
            {isSingleWindow && (
              <span className="inline-flex items-center gap-1 rounded-md border border-indigo-400/60 bg-indigo-600/12 px-1.5 py-0.5 font-semibold text-indigo-800 dark:border-indigo-400/40 dark:bg-indigo-500/20 dark:text-indigo-200">
                <Link2 className="h-2.5 w-2.5 shrink-0" />
                {t("顺序单窗 · 同窗共享", "Single-Window Shared")}
              </span>
            )}
            {clarificationRounds > 0 && (
              <span className="rounded-md border border-sky-300/70 bg-sky-500/10 px-1.5 py-0.5 font-medium text-sky-800 dark:border-sky-500/40 dark:text-sky-200">
                {t(`已澄清 ${clarificationRounds} 轮`, `${clarificationRounds} clarified`)}
              </span>
            )}
            {incrementalNotesCount > 0 && (
              <span className="rounded-md border border-teal-300/70 bg-teal-500/10 px-1.5 py-0.5 font-medium text-teal-800 dark:border-teal-500/40 dark:text-teal-200">
                {t(`+${incrementalNotesCount} 增量补充`, `+${incrementalNotesCount} notes`)}
              </span>
            )}
            {adjustmentsCount > 0 && (
              <span className="inline-flex items-center gap-0.5 rounded-md border border-violet-300/70 bg-violet-500/10 px-1.5 py-0.5 font-medium text-violet-800 dark:border-violet-500/40 dark:text-violet-200">
                <Pencil className="h-2.5 w-2.5" />
                {t(`已调内容 (${adjustmentsCount})`, `Adjusted (${adjustmentsCount})`)}
              </span>
            )}
            {activity.stepRole === "parent_rollup" && <span className="rounded-md border border-sky-300/70 bg-sky-500/10 px-1.5 py-0.5 font-medium text-sky-700 dark:border-sky-500/40 dark:text-sky-200">{t("父节点合并优化", "Parent Rollup")}</span>}
            {!isSingleWindow && activity.sharedConversation && (
              <span className="rounded-md border border-indigo-300/70 bg-indigo-500/10 px-1.5 py-0.5 font-medium text-indigo-700 dark:border-indigo-500/40 dark:text-indigo-200">
                {activity.sharedSiblingCount && activity.sharedSiblingCount > 1 ? t(`共享对话 (${activity.sharedSiblingCount})`, `Shared Conv (${activity.sharedSiblingCount})`) : t("共享对话", "Shared Conv")}
              </span>
            )}
            {activity.inheritedFromParent && <span className="rounded-md border border-emerald-300/70 bg-emerald-500/10 px-1.5 py-0.5 font-medium text-emerald-700 dark:border-emerald-500/40 dark:text-emerald-200">{t("继承父上下文", "Inherited Context")}</span>}
            {activity.conversationState && <span className="rounded-md border border-current/20 bg-white/60 px-1.5 py-0.5 font-mono dark:bg-zinc-900/60">{activity.conversationState}</span>}
          </div>
        </div>
        {activity.conflictedFiles && activity.conflictedFiles.length > 0 && (
          <div className="mt-2 flex flex-wrap items-center gap-1 text-[10px]">
            <span className="font-medium opacity-80">{t("冲突文件:", "Conflicted:")}</span>
            {activity.conflictedFiles.map((f) => <span key={f} className="rounded bg-white/75 px-1.5 py-0.5 font-mono dark:bg-zinc-900/75">{f}</span>)}
          </div>
        )}
        {(modelInfo.primaryModel || modelInfo.fallbackUsed || modelInfo.fallbackReason) && <div className="mt-2"><ModelTelemetryBadges info={modelInfo} showReason /></div>}
        {effectiveConversationId && (
          <div className="mt-2 lk-row-between flex-nowrap rounded-lg border border-current/15 bg-white/65 px-2.5 py-1.5 text-[11px] dark:bg-zinc-900/65">
            <div className="lk-row min-w-0 gap-1.5">
              <MessageSquare className="h-3 w-3 shrink-0 opacity-75" />
              <span className="shrink-0 text-[10px] opacity-75">
                {isSingleWindow ? t("同窗会话 ID", "Shared Window") : t("对话 ID", "Conversation")}
              </span>
              <span title={effectiveConversationId} className="truncate font-mono">{effectiveConversationId}</span>
            </div>
            <button type="button" onClick={handleCopyId} title={t("复制对话 ID", "Copy conversation ID")} className="inline-flex shrink-0 items-center gap-1 rounded px-1.5 py-0.5 text-[10px] font-medium hover:bg-black/5 dark:hover:bg-white/10">
              {copied ? <><Check className="h-3 w-3 text-emerald-500" /> {t("已复制", "Copied")}</> : <><Copy className="h-3 w-3" /> {t("复制", "Copy")}</>}
            </button>
          </div>
        )}
        {detailLine && <p className="mt-2 whitespace-pre-wrap break-words text-[11px] leading-relaxed opacity-90">{detailLine}</p>}
      </div>
    );
  }

  const expanded = Boolean(
    activity.active ||
      isRunning ||
      isMergeActive ||
      isConflictResolving ||
      isMergeEscalated ||
      hasPendingClarification ||
      adjustmentsCount > 0 ||
      incrementalNotesCount > 0 ||
      activity.conflictedFiles?.length ||
      isFailed ||
      taskStatus === "failed"
  );
  const tooltip = [
    statusText,
    isSingleWindow && `${t("顺序单窗共享会话", "Single-Window Shared")}${effectiveConversationId ? ` (${effectiveConversationId})` : ""}`,
    modelInfo.primaryModel && `${t("模型", "Model")}: ${modelInfo.primaryModel}${modelInfo.fallbackUsed ? ` (${t("已回退", "fallback")})` : ""}`,
    incrementalNotesCount > 0 && t(`接收 ${incrementalNotesCount} 条上游增量补充`, `${incrementalNotesCount} incremental note(s)`),
    adjustmentsCount > 0 && t(`任务内容已自动调整 (${adjustmentsCount} 次)`, `Task content adjusted (${adjustmentsCount})`),
    !isSingleWindow && activity.sharedConversation && (activity.sharedSiblingCount && activity.sharedSiblingCount > 1 ? t(`共享对话 (${activity.sharedSiblingCount})`, `Shared Conv (${activity.sharedSiblingCount})`) : t("共享对话", "Shared Conv")),
    activity.inheritedFromParent && t("继承父上下文", "Inherited Context"),
    detailLine,
  ].filter(Boolean).join(" · ");

  const copyPill = shortConvId && (
    <button
      type="button"
      onClick={handleCopyId}
      title={t(
        `${isSingleWindow ? "同窗共享会话" : "对话"} ID: ${effectiveConversationId}（点击复制）`,
        `${isSingleWindow ? "Shared single-window" : "Conversation"} ID: ${effectiveConversationId} (click to copy)`
      )}
      className="inline-flex shrink-0 items-center gap-0.5 rounded bg-white/75 px-1 py-0.5 font-mono text-[9px] text-zinc-700 transition hover:bg-white dark:bg-zinc-900/80 dark:text-zinc-200 dark:hover:bg-zinc-800"
    >
      {copied ? <Check className="h-2.5 w-2.5 text-emerald-500" /> : isSingleWindow ? <Link2 className="h-2.5 w-2.5 text-indigo-500" /> : <MessageSquare className="h-2.5 w-2.5 opacity-70" />}
      <span>{copied ? t("已复制", "Copied") : shortConvId}</span>
    </button>
  );

  return (
    <div title={tooltip} className={`${expanded ? "mt-2 py-1.5" : "mt-1.5 py-1"} rounded-lg border px-2 text-[10px] ${toneCls}`}>
      <div className="flex flex-wrap items-center justify-between gap-1.5">
        <span className="inline-flex min-w-0 items-center gap-1 font-medium">{renderPhaseIcon("h-3 w-3 shrink-0")} <span className="truncate">{statusText}</span></span>
        <div className="flex shrink-0 flex-wrap items-center gap-1">
          {isSingleWindow && (
            <span className="rounded bg-indigo-500/15 px-1 py-0.5 text-[9px] font-semibold text-indigo-700 dark:text-indigo-200">
              {t("同窗", "1-Win")}
            </span>
          )}
          {incrementalNotesCount > 0 && (
            <span className="rounded bg-teal-500/15 px-1 py-0.5 text-[9px] font-medium text-teal-700 dark:text-teal-200">
              +{incrementalNotesCount}
            </span>
          )}
          {adjustmentsCount > 0 && (
            <span className="rounded bg-violet-500/15 px-1 py-0.5 text-[9px] font-medium text-violet-700 dark:text-violet-200">
              {t("已调", "Adj")}
            </span>
          )}
          {expanded && !isSingleWindow && activity.sharedConversation && (
            <span className="rounded bg-indigo-500/15 px-1 py-0.5 text-[9px] font-medium text-indigo-700 dark:text-indigo-200">
              {activity.sharedSiblingCount && activity.sharedSiblingCount > 1 ? t(`共享·${activity.sharedSiblingCount}`, `Shared·${activity.sharedSiblingCount}`) : t("共享", "Shared")}
            </span>
          )}
          {expanded && activity.inheritedFromParent && <span className="rounded bg-emerald-500/15 px-1 py-0.5 text-[9px] font-medium text-emerald-700 dark:text-emerald-200">{t("继承", "Inherited")}</span>}
          {copyPill}
        </div>
      </div>
      {expanded && (modelInfo.primaryModel || modelInfo.fallbackUsed) && <div className="mt-1"><ModelTelemetryBadges info={modelInfo} compact /></div>}
      {expanded && detailLine && <p title={detailLine} className="mt-1 line-clamp-1 text-[10px] opacity-80">{detailLine}</p>}
    </div>
  );
}
