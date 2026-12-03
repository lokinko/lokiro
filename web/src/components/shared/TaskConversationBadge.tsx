import { useState } from "react";
import { AlertTriangle, Check, CheckCircle2, Copy, GitMerge, Loader2, MessageSquare, Sparkles, XCircle } from "lucide-react";
import { useI18n } from "../../i18n";
import type { ConversationRunState, TaskLiveActivity, TaskStatus } from "../../types";
import { resolveModelDisplay } from "../../utils/modelPresets";
import { ModelTelemetryBadges } from "./StatusBadges";

export type LiveActivityView = Omit<TaskLiveActivity, "phase"> & { phase: string; stepRole?: "leaf" | "parent_rollup"; mergeStatus?: "merging" | "conflict_resolving" | "escalated" | "merged" | "failed"; mergedChildCount?: number; totalChildCount?: number; activeMergeTaskIds?: string[]; conflictedFiles?: string[]; };

interface TaskConversationBadgeProps { activity: LiveActivityView; taskStatus?: TaskStatus; variant?: "compact" | "detailed"; onCopied?: (conversationId: string) => void; }

function conversationStateLabel(state: ConversationRunState | undefined, t: (zh: string, en: string) => string): string {
  switch (state) { case "starting": return t("启动对话", "Starting"); case "RUN_STATE_RUNNING": return t("对话运行中", "Conv Running"); case "RUN_STATE_IDLE": return t("对话空闲", "Conv Idle"); case "RUN_STATE_CANCELLING": return t("对话取消中", "Cancelling"); case "failed": return t("对话失败", "Failed"); default: return t("已关联", "Linked"); }
}

export function TaskConversationBadge({ activity, taskStatus, variant = "compact", onCopied }: TaskConversationBadgeProps) {
  const { t } = useI18n();
  const [copied, setCopied] = useState(false);

  const isDecomposing = activity.phase === "decomposing";
  const isMerging = activity.phase === "merging";
  const isOptimizing = activity.phase === "optimizing" || activity.stepRole === "parent_rollup";
  const mergeStatus = activity.mergeStatus;
  const isConflictResolving = isMerging && mergeStatus === "conflict_resolving";
  const isMergeEscalated = isMerging && mergeStatus === "escalated";
  const isMergeFailed = isMerging && mergeStatus === "failed";
  const isMergeActive = isMerging && (activity.active || mergeStatus === "merging" || isConflictResolving);

  const isRunning = isMergeActive ||
    (activity.active && (activity.conversationState === "RUN_STATE_RUNNING" || activity.conversationState === "starting" || !activity.conversationState));
  const isFailed = isMergeEscalated ||
    isMergeFailed ||
    activity.conversationState === "failed" ||
    activity.conversationState === "RUN_STATE_CANCELLING";

  const mergeProgressText = typeof activity.mergedChildCount === "number" &&
    typeof activity.totalChildCount === "number" &&
    activity.totalChildCount > 0 ? ` (${activity.mergedChildCount}/${activity.totalChildCount})` : "";

  const statusText = (() => {
    if (isDecomposing && activity.active) { return activity.conversationState === "RUN_STATE_RUNNING" ? t("AI 拆解中 · 对话运行中", "Decomposing · Conv Running") : t("AI 拆解中 · 启动对话", "Decomposing · Starting"); }
    if (isDecomposing && isFailed) { return t("AI 拆解失败", "Decompose Failed"); }
    if (isDecomposing) { const count = activity.createdSubtasks ?? 0; return count > 0 ? t(`已拆解 (+${count})`, `Decomposed (+${count})`) : t("拆解完成", "Decomposed"); }
    if (isMerging) {
      if (isConflictResolving) { return `${t("合并冲突协同中", "Resolving Merge Conflict")}${mergeProgressText}`; }
      if (isMergeEscalated) { return t("合并待人工介入", "Merge Escalated"); }
      if (isMergeFailed) { return t("分支合并失败", "Branch Merge Failed"); }
      if (isMergeActive) { return `${t("合并子分支中", "Merging Branches")}${mergeProgressText}`; }
      if (taskStatus === "done") { return `${t("已合并 · 已完成", "Merged · Done")}${mergeProgressText}`; }
      if (taskStatus === "in_review") { return t("已完成 · 待验收", "Completed · In Review"); }
      return `${t("子分支已合并", "Branches Merged")}${mergeProgressText}`;
    }
    if (isOptimizing) {
      if (activity.active) { return activity.conversationState === "RUN_STATE_RUNNING" ? t("合并优化中 · 对话运行中", "Optimizing · Conv Running") : t("合并优化中 · 启动对话", "Optimizing · Starting"); }
      if (isFailed) { return t("合并优化失败", "Optimization Failed"); }
      if (taskStatus === "done") { return t("优化完成", "Optimized"); }
      if (taskStatus === "in_review") { return t("优化完成 · 待验收", "Optimized · In Review"); }
      return conversationStateLabel(activity.conversationState, t);
    }
    if (activity.active) { return activity.conversationState === "RUN_STATE_RUNNING" ? t("执行中 · 对话运行中", "Executing · Conv Running") : t("执行中 · 启动对话", "Executing · Starting"); }
    if (isFailed) { return conversationStateLabel(activity.conversationState, t); }
    if (taskStatus === "done") { return t("已完成", "Completed"); }
    if (taskStatus === "in_review") { return t("已完成 · 待验收", "Completed · In Review"); }
    return conversationStateLabel(activity.conversationState, t);
  })();

  const handleCopyId = async (e: React.MouseEvent) => {
    e.stopPropagation();
    if (!activity.conversationId) return;
    try {
      await navigator.clipboard?.writeText(activity.conversationId);
      setCopied(true);
      onCopied?.(activity.conversationId);
      window.setTimeout(() => setCopied(false), 1500);
    } catch {
      // Ignore clipboard failures in restricted contexts
    }
  };

  const containerClasses = isConflictResolving ? "border-amber-300/80 bg-amber-500/10 text-amber-900 dark:border-amber-500/45 dark:bg-amber-500/15 dark:text-amber-200"
    : isMergeEscalated || isMergeFailed || isFailed ? "border-rose-300/70 bg-rose-500/10 text-rose-700 dark:border-rose-500/40 dark:bg-rose-500/15 dark:text-rose-200" : isMergeActive ? "border-cyan-300/80 bg-cyan-500/10 text-cyan-900 dark:border-cyan-500/45 dark:bg-cyan-500/15 dark:text-cyan-200"
    : isDecomposing && activity.active ? "border-violet-300/70 bg-violet-500/10 text-violet-800 dark:border-violet-500/40 dark:bg-violet-500/15 dark:text-violet-200"
    : isOptimizing && activity.active ? "border-sky-300/80 bg-sky-500/10 text-sky-900 dark:border-sky-500/45 dark:bg-sky-500/15 dark:text-sky-200" : activity.active ? "border-indigo-300/70 bg-indigo-500/10 text-indigo-800 dark:border-indigo-500/40 dark:bg-indigo-500/15 dark:text-indigo-200"
    : taskStatus === "done" ? "border-emerald-300/60 bg-emerald-500/8 text-emerald-800 dark:border-emerald-500/35 dark:bg-emerald-500/12 dark:text-emerald-200" : taskStatus === "in_review" ? "border-violet-300/60 bg-violet-500/8 text-violet-800 dark:border-violet-500/35 dark:bg-violet-500/12 dark:text-violet-200"
    : isMerging ? "border-teal-300/60 bg-teal-500/8 text-teal-800 dark:border-teal-500/35 dark:bg-teal-500/12 dark:text-teal-200" : "border-zinc-200/80 bg-zinc-50 text-zinc-700 dark:border-zinc-800 dark:bg-zinc-950/70 dark:text-zinc-300";

  const detailLine = activity.error ?? activity.summary ?? activity.message;
  const shortConvId = activity.conversationId ? `#${activity.conversationId.slice(0, 8)}` : null;
  const modelInfo = resolveModelDisplay({ actualModel: activity.actualModel, effectiveModel: activity.effectiveModel, requestedModel: activity.requestedModel, model: activity.model, fallbackUsed: activity.fallbackUsed, fallbackFrom: activity.fallbackFrom, fallbackReason: activity.fallbackReason });

  const renderPhaseIcon = (cls: string) => {
    if (isRunning) return <Loader2 className={`${cls} animate-spin`} />;
    if (isMergeEscalated) return <AlertTriangle className={cls} />;
    if (isFailed) return <XCircle className={cls} />;
    if (isMerging) return <GitMerge className={`${cls} text-teal-600 dark:text-teal-300`} />;
    if (isDecomposing) return <Sparkles className={`${cls} text-violet-500`} />;
    if (isOptimizing) { return taskStatus === "done" ? (<CheckCircle2 className={`${cls} text-emerald-500`} />) : (<Sparkles className={`${cls} text-sky-500`} />); }
    if (taskStatus === "done" || taskStatus === "in_review") { return (<CheckCircle2 className={`${cls} ${taskStatus === "done" ? "text-emerald-500" : "text-violet-500"}`} />); }
    return variant === "detailed" ? (<CheckCircle2 className={`${cls} text-emerald-500`} />) : (<MessageSquare className={`${cls} opacity-75`} />);
  };

  if (variant === "detailed") {
    return (
      <div className={`rounded-xl border p-3 ${containerClasses}`}>
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-1.5 text-[11px] font-semibold">{renderPhaseIcon("h-3.5 w-3.5 shrink-0")} <span>{statusText}</span></div>

          <div className="flex flex-wrap items-center gap-1.5 text-[10px]">
            {activity.stepRole === "parent_rollup" && ( <span className="rounded-md border border-sky-300/70 bg-sky-500/10 px-1.5 py-0.5 font-medium text-sky-700 dark:border-sky-500/40 dark:text-sky-200">{t("父节点合并优化", "Parent Rollup")}</span> )}
            {activity.sharedConversation && (
              <span className="rounded-md border border-indigo-300/70 bg-indigo-500/10 px-1.5 py-0.5 font-medium text-indigo-700 dark:border-indigo-500/40 dark:text-indigo-200">
                {activity.sharedSiblingCount && activity.sharedSiblingCount > 1 ? t(`共享对话 (${activity.sharedSiblingCount})`, `Shared Conv (${activity.sharedSiblingCount})`) : t("共享对话", "Shared Conv")}
              </span>
            )}
            {activity.inheritedFromParent && ( <span className="rounded-md border border-emerald-300/70 bg-emerald-500/10 px-1.5 py-0.5 font-medium text-emerald-700 dark:border-emerald-500/40 dark:text-emerald-200">{t("继承父上下文", "Inherited Context")}</span> )}
            {activity.conversationState && ( <span className="rounded-md border border-current/20 bg-white/60 px-1.5 py-0.5 font-mono dark:bg-zinc-900/60">{activity.conversationState}</span> )}
          </div>
        </div>

        {activity.conflictedFiles && activity.conflictedFiles.length > 0 && (
          <div className="mt-2 flex flex-wrap items-center gap-1 text-[10px]"><span className="font-medium opacity-80">{t("冲突文件:", "Conflicted:")}</span> {activity.conflictedFiles.map((file) => (<span key={file} className="rounded bg-white/75 px-1.5 py-0.5 font-mono text-[10px] dark:bg-zinc-900/75">{file}</span>))}</div>
        )}

        {(modelInfo.primaryModel || modelInfo.fallbackUsed || modelInfo.fallbackReason) && (<div className="mt-2"><ModelTelemetryBadges info={modelInfo} showReason /></div>)}

        {activity.conversationId && (
          <div className="mt-2 flex items-center justify-between gap-2 rounded-lg border border-current/15 bg-white/65 px-2.5 py-1.5 text-[11px] dark:bg-zinc-900/65">
            <div className="flex min-w-0 items-center gap-1.5"><MessageSquare className="h-3 w-3 shrink-0 opacity-75" /> <span className="text-[10px] opacity-75">{t("对话 ID", "Conversation")}</span> <span title={activity.conversationId} className="truncate font-mono text-[11px]">{activity.conversationId}</span></div>
            <button type="button" onClick={handleCopyId} title={t("复制对话 ID", "Copy conversation ID")} className="inline-flex shrink-0 items-center gap-1 rounded px-1.5 py-0.5 text-[10px] font-medium hover:bg-black/5 dark:hover:bg-white/10">
              {copied ? (<> <Check className="h-3 w-3 text-emerald-500" /> {t("已复制", "Copied")} </>) : (<> <Copy className="h-3 w-3" /> {t("复制", "Copy")} </>)}
            </button>
          </div>
        )}

        {detailLine && (<p className="mt-2 whitespace-pre-wrap break-words text-[11px] leading-relaxed opacity-90">{detailLine}</p>)}
      </div>
    );
  }

  const hasConflict =
    isConflictResolving ||
    isMergeEscalated ||
    Boolean(activity.conflictedFiles && activity.conflictedFiles.length > 0);
  const isExpandedCompact =
    Boolean(activity.active) ||
    isRunning ||
    isMergeActive ||
    hasConflict ||
    isFailed ||
    taskStatus === "failed";

  const compactTooltip = [
    statusText,
    modelInfo.primaryModel
      ? `${t("模型", "Model")}: ${modelInfo.primaryModel}${modelInfo.fallbackUsed ? ` (${t("已回退", "fallback")})` : ""}`
      : null,
    activity.sharedConversation
      ? activity.sharedSiblingCount && activity.sharedSiblingCount > 1
        ? t(`共享对话 (${activity.sharedSiblingCount})`, `Shared Conv (${activity.sharedSiblingCount})`)
        : t("共享对话", "Shared Conv")
      : null,
    activity.inheritedFromParent ? t("继承父上下文", "Inherited Context") : null,
    detailLine,
  ]
    .filter(Boolean)
    .join(" · ");

  if (!isExpandedCompact) {
    return (
      <div
        title={compactTooltip}
        className={`mt-1.5 flex items-center justify-between gap-1.5 rounded-lg border px-2 py-1 text-[10px] ${containerClasses}`}
      >
        <span className="inline-flex min-w-0 items-center gap-1 font-medium">
          {renderPhaseIcon("h-3 w-3 shrink-0")}
          <span className="truncate">{statusText}</span>
        </span>

        {shortConvId && (
          <button
            type="button"
            onClick={handleCopyId}
            title={t(`点击复制完整对话 ID: ${activity.conversationId}`, `Copy full conversation ID: ${activity.conversationId}`)}
            className="inline-flex shrink-0 items-center gap-0.5 rounded bg-white/75 px-1 py-0.5 font-mono text-[9px] text-zinc-700 transition hover:bg-white dark:bg-zinc-900/80 dark:text-zinc-200 dark:hover:bg-zinc-800"
          >
            {copied ? (<Check className="h-2.5 w-2.5 text-emerald-500" />) : (<MessageSquare className="h-2.5 w-2.5 opacity-70" />)}
            <span>{copied ? t("已复制", "Copied") : shortConvId}</span>
          </button>
        )}
      </div>
    );
  }

  return (
    <div title={compactTooltip} className={`mt-2 rounded-lg border px-2 py-1.5 text-[10px] ${containerClasses}`}>
      <div className="flex flex-wrap items-center justify-between gap-1.5">
        <span className="inline-flex min-w-0 items-center gap-1 font-medium">{renderPhaseIcon("h-3 w-3 shrink-0")} <span className="truncate">{statusText}</span></span>

        <div className="flex shrink-0 items-center gap-1">
          {activity.sharedConversation && (
            <span className="rounded bg-indigo-500/15 px-1 py-0.5 text-[9px] font-medium text-indigo-700 dark:text-indigo-200">{activity.sharedSiblingCount && activity.sharedSiblingCount > 1 ? t(`共享·${activity.sharedSiblingCount}`, `Shared·${activity.sharedSiblingCount}`) : t("共享", "Shared")}</span>
          )}
          {activity.inheritedFromParent && ( <span className="rounded bg-emerald-500/15 px-1 py-0.5 text-[9px] font-medium text-emerald-700 dark:text-emerald-200">{t("继承", "Inherited")}</span> )}
          {shortConvId && (
            <button
              type="button"
              onClick={handleCopyId}
              title={t(`点击复制完整对话 ID: ${activity.conversationId}`, `Copy full conversation ID: ${activity.conversationId}`)}
              className="inline-flex items-center gap-0.5 rounded bg-white/75 px-1 py-0.5 font-mono text-[9px] text-zinc-700 transition hover:bg-white dark:bg-zinc-900/80 dark:text-zinc-200 dark:hover:bg-zinc-800"
            >
              {copied ? (<Check className="h-2.5 w-2.5 text-emerald-500" />) : (<MessageSquare className="h-2.5 w-2.5 opacity-70" />)}
              <span>{copied ? t("已复制", "Copied") : shortConvId}</span>
            </button>
          )}
        </div>
      </div>

      {(modelInfo.primaryModel || modelInfo.fallbackUsed) && (<div className="mt-1"> <ModelTelemetryBadges info={modelInfo} compact /> </div>)}

      {detailLine && (<p title={detailLine} className="mt-1 line-clamp-1 text-[10px] opacity-80"> {detailLine} </p>)}
    </div>
  );
}
