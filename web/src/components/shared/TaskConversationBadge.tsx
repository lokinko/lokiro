import { useState } from "react";
import { AlertTriangle, Check, CheckCircle2, Copy, GitMerge, HelpCircle, Link2, Loader2, MessageSquare, Pencil, Sparkles, XCircle } from "lucide-react";
import { useI18n } from "../../i18n";
import type { ConversationRunState, TaskLiveActivity, TaskStatus } from "../../types";
import { shortId } from "../../utils/format";
import { resolveModelDisplay } from "../../utils/modelPresets";
import { ModelTelemetryBadges } from "./StatusBadges";

export type LiveActivityView = Omit<TaskLiveActivity, "phase"> & {
  phase: string; stepRole?: "leaf" | "parent_rollup";
  mergeStatus?: "merging" | "conflict_resolving" | "escalated" | "merged" | "failed";
  mergedChildCount?: number; totalChildCount?: number; activeMergeTaskIds?: string[]; conflictedFiles?: string[];
};

const CONV_STATES: Record<string, [string, string]> = {
  starting: ["启动对话", "Starting"], RUN_STATE_RUNNING: ["对话运行中", "Conv Running"],
  RUN_STATE_IDLE: ["对话空闲", "Conv Idle"], RUN_STATE_CANCELLING: ["对话取消中", "Cancelling"], failed: ["对话失败", "Failed"],
};
const TAG = "rounded-md border px-1.5 py-0.5 font-medium";

export function TaskConversationBadge({ activity, taskStatus, variant = "compact", onCopied }: {
  activity: LiveActivityView; taskStatus?: TaskStatus; variant?: "compact" | "detailed"; onCopied?: (conversationId: string) => void;
}) {
  const { t } = useI18n();
  const [copied, setCopied] = useState(false);

  const effectiveConversationId = activity.singleWindowConversationId ?? activity.conversationId;
  const isSingleWindow = Boolean(activity.singleWindowMode || activity.singleWindowConversationId);
  const incrementalNotesCount = activity.dialogueIncrementalNotes?.length ?? 0;
  const adjustmentsCount = activity.dialogueAdjustments?.length ?? 0;
  const clarificationRounds = activity.dialogueClarificationRounds ?? 0;
  const pendingQuestions = activity.pendingClarificationQuestions ?? [];
  const hasPendingClarification = pendingQuestions.length > 0 || Boolean(activity.pendingClarificationSummary);

  const isDec = activity.phase === "decomposing";
  const isMrg = activity.phase === "merging";
  const isOpt = activity.phase === "optimizing" || activity.stepRole === "parent_rollup";
  const ms = activity.mergeStatus;
  const isConflict = isMrg && ms === "conflict_resolving";
  const isEscalated = isMrg && ms === "escalated";
  const isMrgActive = isMrg && (activity.active || ms === "merging" || isConflict);
  const isRunning = isMrgActive || (activity.active && (activity.conversationState === "RUN_STATE_RUNNING" || activity.conversationState === "starting" || !activity.conversationState));
  const isFailed = isEscalated || (isMrg && ms === "failed") || activity.conversationState === "failed" || activity.conversationState === "RUN_STATE_CANCELLING";
  const prog = typeof activity.mergedChildCount === "number" && typeof activity.totalChildCount === "number" && activity.totalChildCount > 0 ? ` (${activity.mergedChildCount}/${activity.totalChildCount})` : "";

  const stateLabel = (s: ConversationRunState | undefined) => { const p = s && CONV_STATES[s]; return p ? t(p[0], p[1]) : t("已关联", "Linked"); };
  const runSuf = activity.conversationState === "RUN_STATE_RUNNING" ? t("对话运行中", "Conv Running") : t("启动对话", "Starting");
  const statusText = hasPendingClarification
    ? t("模型反问 · 待澄清", "Clarification Pending")
    : isDec
      ? activity.active ? `${t("AI 拆解中", "Decomposing")} · ${runSuf}` : isFailed ? t("AI 拆解失败", "Decompose Failed") : (activity.createdSubtasks ?? 0) > 0 ? t(`已拆解 (+${activity.createdSubtasks})`, `Decomposed (+${activity.createdSubtasks})`) : t("拆解完成", "Decomposed")
    : isMrg
      ? isConflict ? `${t("合并冲突协同中", "Resolving Merge Conflict")}${prog}` : isEscalated ? t("合并待人工介入", "Merge Escalated") : ms === "failed" ? t("分支合并失败", "Branch Merge Failed") : isMrgActive ? `${t("合并子分支中", "Merging Branches")}${prog}` : taskStatus === "done" ? `${t("已合并 · 已完成", "Merged · Done")}${prog}` : taskStatus === "in_review" ? t("已完成 · 待验收", "Completed · In Review") : `${t("子分支已合并", "Branches Merged")}${prog}`
    : isOpt
      ? activity.active ? `${t("合并优化中", "Optimizing")} · ${runSuf}` : isFailed ? t("合并优化失败", "Optimization Failed") : taskStatus === "done" ? t("优化完成", "Optimized") : taskStatus === "in_review" ? t("优化完成 · 待验收", "Optimized · In Review") : stateLabel(activity.conversationState)
    : activity.active ? `${t("执行中", "Executing")} · ${runSuf}` : isFailed ? stateLabel(activity.conversationState) : taskStatus === "done" ? t("已完成", "Completed") : taskStatus === "in_review" ? t("已完成 · 待验收", "Completed · In Review") : stateLabel(activity.conversationState);

  const toneCls = hasPendingClarification ? "border-amber-400/80 bg-amber-500/12 text-amber-950 dark:border-amber-500/50 dark:bg-amber-500/18 dark:text-amber-100"
    : isConflict ? "border-amber-300 bg-amber-500/10 text-amber-900 dark:border-amber-500/30 dark:bg-amber-500/10 dark:text-amber-200"
    : isFailed ? "border-rose-300 bg-rose-500/10 text-rose-700 dark:border-rose-500/30 dark:bg-rose-500/10 dark:text-rose-200"
    : isMrgActive ? "border-cyan-300 bg-cyan-500/10 text-cyan-900 dark:border-cyan-500/30 dark:bg-cyan-500/10 dark:text-cyan-200"
    : isDec && activity.active ? "border-violet-300 bg-violet-500/10 text-violet-800 dark:border-violet-500/30 dark:bg-violet-500/10 dark:text-violet-200"
    : isOpt && activity.active ? "border-sky-300 bg-sky-500/10 text-sky-900 dark:border-sky-500/30 dark:bg-sky-500/10 dark:text-sky-200"
    : activity.active ? "border-indigo-300 bg-indigo-500/10 text-indigo-800 dark:border-indigo-500/30 dark:bg-indigo-500/10 dark:text-indigo-200"
    : taskStatus === "done" ? "border-emerald-300 bg-emerald-500/10 text-emerald-800 dark:border-emerald-500/30 dark:bg-emerald-500/10 dark:text-emerald-200"
    : taskStatus === "in_review" ? "border-violet-300 bg-violet-500/10 text-violet-800 dark:border-violet-500/30 dark:bg-violet-500/10 dark:text-violet-200"
    : isMrg ? "border-teal-300 bg-teal-500/10 text-teal-800 dark:border-teal-500/30 dark:bg-teal-500/10 dark:text-teal-200"
    : isSingleWindow ? "border-indigo-200/80 bg-indigo-50/60 text-indigo-900 dark:border-indigo-500/30 dark:bg-indigo-950/30 dark:text-indigo-200"
    : "border-zinc-200 bg-zinc-50 text-zinc-700 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-300";

  const copyId = async (e: React.MouseEvent) => {
    e.stopPropagation();
    if (!effectiveConversationId) return;
    try { await navigator.clipboard?.writeText(effectiveConversationId); setCopied(true); onCopied?.(effectiveConversationId); window.setTimeout(() => setCopied(false), 1500); } catch { /* ignore */ }
  };

  const detail = hasPendingClarification ? (activity.pendingClarificationSummary ?? pendingQuestions[0] ?? activity.message) : (activity.error ?? activity.summary ?? activity.message);
  const modelInfo = resolveModelDisplay(activity);
  const sharedFull = activity.sharedSiblingCount && activity.sharedSiblingCount > 1 ? t(`共享对话 (${activity.sharedSiblingCount})`, `Shared Conv (${activity.sharedSiblingCount})`) : t("共享对话", "Shared Conv");
  const icon = (cls: string) =>
    hasPendingClarification ? <HelpCircle className={`${cls} text-amber-600 dark:text-amber-300`} />
    : isRunning ? <Loader2 className={`${cls} animate-spin`} /> : isEscalated ? <AlertTriangle className={cls} /> : isFailed ? <XCircle className={cls} />
    : isMrg ? <GitMerge className={`${cls} text-teal-600 dark:text-teal-300`} /> : isDec ? <Sparkles className={`${cls} text-violet-500`} />
    : isOpt ? (taskStatus === "done" ? <CheckCircle2 className={`${cls} text-emerald-500`} /> : <Sparkles className={`${cls} text-sky-500`} />)
    : taskStatus === "done" || taskStatus === "in_review" ? <CheckCircle2 className={`${cls} ${taskStatus === "done" ? "text-emerald-500" : "text-violet-500"}`} />
    : variant === "detailed" ? <CheckCircle2 className={`${cls} text-emerald-500`} /> : <MessageSquare className={`${cls} opacity-75`} />;

  if (variant === "detailed") {
    return (
      <div className={`rounded-xl border p-3 ${toneCls}`}>
        <div className="lk-row-between">
          <div className="lk-row gap-1.5 text-[11px] font-semibold">{icon("lk-ico")} <span>{statusText}</span></div>
          <div className="flex flex-wrap items-center gap-1.5 text-[10px]">
            {isSingleWindow && <span className={`${TAG} inline-flex items-center gap-1 border-indigo-400/60 bg-indigo-600/12 font-semibold text-indigo-800 dark:border-indigo-400/40 dark:bg-indigo-500/20 dark:text-indigo-200`}><Link2 className="h-2.5 w-2.5 shrink-0" />{t("顺序单窗 · 同窗共享", "Single-Window Shared")}</span>}
            {clarificationRounds > 0 && <span className={`${TAG} border-sky-300 bg-sky-500/10 text-sky-800 dark:border-sky-500/40 dark:text-sky-200`}>{t(`已澄清 ${clarificationRounds} 轮`, `${clarificationRounds} clarified`)}</span>}
            {incrementalNotesCount > 0 && <span className={`${TAG} border-teal-300 bg-teal-500/10 text-teal-800 dark:border-teal-500/40 dark:text-teal-200`}>{t(`+${incrementalNotesCount} 增量补充`, `+${incrementalNotesCount} notes`)}</span>}
            {adjustmentsCount > 0 && <span className={`${TAG} inline-flex items-center gap-0.5 border-violet-300 bg-violet-500/10 text-violet-800 dark:border-violet-500/40 dark:text-violet-200`}><Pencil className="h-2.5 w-2.5" />{t(`已调内容 (${adjustmentsCount})`, `Adjusted (${adjustmentsCount})`)}</span>}
            {activity.stepRole === "parent_rollup" && <span className={`${TAG} border-sky-300 bg-sky-500/10 text-sky-700 dark:border-sky-500/30 dark:text-sky-200`}>{t("父节点合并优化", "Parent Rollup")}</span>}
            {!isSingleWindow && activity.sharedConversation && <span className={`${TAG} border-indigo-300 bg-indigo-500/10 text-indigo-700 dark:border-indigo-500/30 dark:text-indigo-200`}>{sharedFull}</span>}
            {activity.inheritedFromParent && <span className={`${TAG} border-emerald-300 bg-emerald-500/10 text-emerald-700 dark:border-emerald-500/30 dark:text-emerald-200`}>{t("继承父上下文", "Inherited Context")}</span>}
            {activity.conversationState && <span className="rounded-md border border-current/20 bg-white/90 px-1.5 py-0.5 font-mono dark:bg-zinc-900">{activity.conversationState}</span>}
          </div>
        </div>
        {activity.conflictedFiles && activity.conflictedFiles.length > 0 && (
          <div className="mt-2 flex flex-wrap items-center gap-1 text-[10px]"><span className="font-medium opacity-80">{t("冲突文件:", "Conflicted:")}</span>{activity.conflictedFiles.map((f) => <span key={f} className="rounded bg-white/90 px-1.5 py-0.5 font-mono dark:bg-zinc-900">{f}</span>)}</div>
        )}
        {(modelInfo.primaryModel || modelInfo.fallbackUsed || modelInfo.fallbackReason) && <div className="mt-2"><ModelTelemetryBadges info={modelInfo} showReason /></div>}
        {effectiveConversationId && (
          <div className="lk-row-between mt-2 flex-nowrap rounded-lg border border-current/20 bg-white/90 px-2.5 py-1.5 text-[11px] dark:bg-zinc-900">
            <div className="lk-row min-w-0 gap-1.5">
              <MessageSquare className="lk-ico-xs opacity-75" />
              <span className="shrink-0 text-[10px] opacity-75">{isSingleWindow ? t("同窗会话 ID", "Shared Window") : t("对话 ID", "Conversation")}</span>
              <span title={effectiveConversationId} className="truncate font-mono">{effectiveConversationId}</span>
            </div>
            <button type="button" onClick={copyId} title={t("复制对话 ID", "Copy conversation ID")} className="inline-flex shrink-0 items-center gap-1 rounded px-1.5 py-0.5 text-[10px] font-medium hover:bg-black/5 dark:hover:bg-white/10">
              {copied ? <><Check className="h-3 w-3 text-emerald-500" /> {t("已复制", "Copied")}</> : <><Copy className="h-3 w-3" /> {t("复制", "Copy")}</>}
            </button>
          </div>
        )}
        {detail && <p className="mt-2 whitespace-pre-wrap break-words text-[11px] leading-relaxed opacity-90">{detail}</p>}
      </div>
    );
  }

  const expanded = Boolean(activity.active || isRunning || isMrgActive || isConflict || isEscalated || hasPendingClarification || adjustmentsCount > 0 || incrementalNotesCount > 0 || activity.conflictedFiles?.length || isFailed || taskStatus === "failed");
  const tooltip = [
    statusText,
    isSingleWindow && `${t("顺序单窗共享会话", "Single-Window Shared")}${effectiveConversationId ? ` (${effectiveConversationId})` : ""}`,
    modelInfo.primaryModel && `${t("模型", "Model")}: ${modelInfo.primaryModel}${modelInfo.fallbackUsed ? ` (${t("已回退", "fallback")})` : ""}`,
    incrementalNotesCount > 0 && t(`接收 ${incrementalNotesCount} 条上游增量补充`, `${incrementalNotesCount} incremental note(s)`),
    adjustmentsCount > 0 && t(`任务内容已自动调整 (${adjustmentsCount} 次)`, `Task content adjusted (${adjustmentsCount})`),
    !isSingleWindow && activity.sharedConversation && sharedFull,
    activity.inheritedFromParent && t("继承父上下文", "Inherited Context"),
    detail,
  ].filter(Boolean).join(" · ");

  return (
    <div title={tooltip} className={`${expanded ? "mt-2 py-1.5" : "mt-1.5 py-1"} rounded-lg border px-2 text-[10px] ${toneCls}`}>
      <div className="lk-row-between gap-1.5">
        <span className="inline-flex min-w-0 items-center gap-1 font-medium">{icon("lk-ico-xs")} <span className="truncate">{statusText}</span></span>
        <div className="flex shrink-0 flex-wrap items-center gap-1">
          {isSingleWindow && <span className="rounded bg-indigo-500/15 px-1 py-0.5 text-[9px] font-semibold text-indigo-700 dark:text-indigo-200">{t("同窗", "1-Win")}</span>}
          {incrementalNotesCount > 0 && <span className="rounded bg-teal-500/15 px-1 py-0.5 text-[9px] font-medium text-teal-700 dark:text-teal-200">+{incrementalNotesCount}</span>}
          {adjustmentsCount > 0 && <span className="rounded bg-violet-500/15 px-1 py-0.5 text-[9px] font-medium text-violet-700 dark:text-violet-200">{t("已调", "Adj")}</span>}
          {expanded && !isSingleWindow && activity.sharedConversation && <span className="rounded bg-indigo-500/10 px-1 py-0.5 text-[9px] font-medium text-indigo-700 dark:text-indigo-200">{activity.sharedSiblingCount && activity.sharedSiblingCount > 1 ? t(`共享·${activity.sharedSiblingCount}`, `Shared·${activity.sharedSiblingCount}`) : t("共享", "Shared")}</span>}
          {expanded && activity.inheritedFromParent && <span className="rounded bg-emerald-500/10 px-1 py-0.5 text-[9px] font-medium text-emerald-700 dark:text-emerald-200">{t("继承", "Inherited")}</span>}
          {effectiveConversationId && (
            <button type="button" onClick={copyId} title={t(`${isSingleWindow ? "同窗共享会话" : "对话"} ID: ${effectiveConversationId}（点击复制）`, `${isSingleWindow ? "Shared single-window" : "Conversation"} ID: ${effectiveConversationId} (click to copy)`)} className="inline-flex shrink-0 items-center gap-0.5 rounded bg-white/90 px-1 py-0.5 font-mono text-[9px] text-zinc-700 transition hover:bg-white dark:bg-zinc-900 dark:text-zinc-200 dark:hover:bg-zinc-800">
              {copied ? <Check className="h-2.5 w-2.5 text-emerald-500" /> : isSingleWindow ? <Link2 className="h-2.5 w-2.5 text-indigo-500" /> : <MessageSquare className="h-2.5 w-2.5 opacity-70" />}<span>{copied ? t("已复制", "Copied") : `#${shortId(effectiveConversationId)}`}</span>
            </button>
          )}
        </div>
      </div>
      {expanded && (modelInfo.primaryModel || modelInfo.fallbackUsed) && <div className="mt-1"><ModelTelemetryBadges info={modelInfo} compact /></div>}
      {expanded && detail && <p title={detail} className="mt-1 line-clamp-1 text-[10px] opacity-80">{detail}</p>}
    </div>
  );
}
