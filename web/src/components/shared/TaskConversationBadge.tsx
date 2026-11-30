import { useState } from "react";
import {
  Check,
  CheckCircle2,
  Copy,
  Loader2,
  MessageSquare,
  Sparkles,
  XCircle,
} from "lucide-react";
import { useI18n } from "../../i18n";
import type { ConversationRunState, TaskLiveActivity } from "../../types";
import { resolveModelDisplay } from "../../utils/modelPresets";
import { ModelTelemetryBadges } from "./StatusBadges";

interface TaskConversationBadgeProps {
  activity: TaskLiveActivity;
  variant?: "compact" | "detailed";
  onCopied?: (conversationId: string) => void;
}

function conversationStateLabel(
  state: ConversationRunState | undefined,
  t: (zh: string, en: string) => string
): string {
  switch (state) {
    case "starting":
      return t("启动对话", "Starting");
    case "RUN_STATE_RUNNING":
      return t("对话运行中", "Conv Running");
    case "RUN_STATE_IDLE":
      return t("对话空闲", "Conv Idle");
    case "RUN_STATE_CANCELLING":
      return t("对话取消中", "Cancelling");
    case "failed":
      return t("对话失败", "Failed");
    default:
      return t("已关联", "Linked");
  }
}

export function TaskConversationBadge({
  activity,
  variant = "compact",
  onCopied,
}: TaskConversationBadgeProps) {
  const { t } = useI18n();
  const [copied, setCopied] = useState(false);

  const isDecomposing = activity.phase === "decomposing";
  const isRunning =
    activity.active &&
    (activity.conversationState === "RUN_STATE_RUNNING" ||
      activity.conversationState === "starting" ||
      !activity.conversationState);
  const isFailed =
    activity.conversationState === "failed" ||
    activity.conversationState === "RUN_STATE_CANCELLING";

  const statusText = (() => {
    if (isDecomposing && activity.active) {
      return activity.conversationState === "RUN_STATE_RUNNING"
        ? t("AI 拆解中 · 对话运行中", "Decomposing · Conv Running")
        : t("AI 拆解中 · 启动对话", "Decomposing · Starting");
    }
    if (isDecomposing && isFailed) {
      return t("AI 拆解失败", "Decompose Failed");
    }
    if (isDecomposing) {
      const count = activity.createdSubtasks ?? 0;
      return count > 0
        ? t(`已拆解 (+${count})`, `Decomposed (+${count})`)
        : t("拆解完成", "Decomposed");
    }
    if (activity.active) {
      return activity.conversationState === "RUN_STATE_RUNNING"
        ? t("执行中 · 对话运行中", "Executing · Conv Running")
        : t("执行中 · 启动对话", "Executing · Starting");
    }
    if (isFailed) {
      return conversationStateLabel(activity.conversationState, t);
    }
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

  const containerClasses = isDecomposing && activity.active
    ? "border-violet-300/70 bg-violet-500/10 text-violet-800 dark:border-violet-500/40 dark:bg-violet-500/15 dark:text-violet-200"
    : activity.active
    ? "border-indigo-300/70 bg-indigo-500/10 text-indigo-800 dark:border-indigo-500/40 dark:bg-indigo-500/15 dark:text-indigo-200"
    : isFailed
    ? "border-rose-300/70 bg-rose-500/10 text-rose-700 dark:border-rose-500/40 dark:bg-rose-500/15 dark:text-rose-200"
    : "border-zinc-200/80 bg-zinc-50 text-zinc-700 dark:border-zinc-800 dark:bg-zinc-950/70 dark:text-zinc-300";

  const detailLine = activity.error ?? activity.summary ?? activity.message;
  const shortConvId = activity.conversationId
    ? `#${activity.conversationId.slice(0, 8)}`
    : null;
  const modelInfo = resolveModelDisplay({
    actualModel: activity.actualModel,
    effectiveModel: activity.effectiveModel,
    requestedModel: activity.requestedModel,
    model: activity.model,
    fallbackUsed: activity.fallbackUsed,
    fallbackFrom: activity.fallbackFrom,
    fallbackReason: activity.fallbackReason,
  });

  if (variant === "detailed") {
    return (
      <div className={`rounded-xl border p-3 ${containerClasses}`}>
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-1.5 text-[11px] font-semibold">
            {isRunning ? (
              <Loader2 className="h-3.5 w-3.5 shrink-0 animate-spin" />
            ) : isFailed ? (
              <XCircle className="h-3.5 w-3.5 shrink-0" />
            ) : isDecomposing ? (
              <Sparkles className="h-3.5 w-3.5 shrink-0 text-violet-500" />
            ) : (
              <CheckCircle2 className="h-3.5 w-3.5 shrink-0 text-emerald-500" />
            )}
            <span>{statusText}</span>
          </div>

          <div className="flex flex-wrap items-center gap-1.5 text-[10px]">
            {activity.sharedConversation && (
              <span className="rounded-md border border-indigo-300/70 bg-indigo-500/10 px-1.5 py-0.5 font-medium text-indigo-700 dark:border-indigo-500/40 dark:text-indigo-200">
                {activity.sharedSiblingCount && activity.sharedSiblingCount > 1
                  ? t(
                      `共享对话 (${activity.sharedSiblingCount})`,
                      `Shared Conv (${activity.sharedSiblingCount})`
                    )
                  : t("共享对话", "Shared Conv")}
              </span>
            )}
            {activity.inheritedFromParent && (
              <span className="rounded-md border border-emerald-300/70 bg-emerald-500/10 px-1.5 py-0.5 font-medium text-emerald-700 dark:border-emerald-500/40 dark:text-emerald-200">
                {t("继承父上下文", "Inherited Context")}
              </span>
            )}
            {activity.conversationState && (
              <span className="rounded-md border border-current/20 bg-white/60 px-1.5 py-0.5 font-mono dark:bg-zinc-900/60">
                {activity.conversationState}
              </span>
            )}
          </div>
        </div>

        {(modelInfo.primaryModel || modelInfo.fallbackUsed || modelInfo.fallbackReason) && (
          <div className="mt-2">
            <ModelTelemetryBadges info={modelInfo} showReason />
          </div>
        )}

        {activity.conversationId && (
          <div className="mt-2 flex items-center justify-between gap-2 rounded-lg border border-current/15 bg-white/65 px-2.5 py-1.5 text-[11px] dark:bg-zinc-900/65">
            <div className="flex min-w-0 items-center gap-1.5">
              <MessageSquare className="h-3 w-3 shrink-0 opacity-75" />
              <span className="text-[10px] opacity-75">
                {t("对话 ID", "Conversation")}
              </span>
              <span
                title={activity.conversationId}
                className="truncate font-mono text-[11px]"
              >
                {activity.conversationId}
              </span>
            </div>
            <button
              type="button"
              onClick={handleCopyId}
              title={t("复制对话 ID", "Copy conversation ID")}
              className="inline-flex shrink-0 items-center gap-1 rounded px-1.5 py-0.5 text-[10px] font-medium hover:bg-black/5 dark:hover:bg-white/10"
            >
              {copied ? (
                <>
                  <Check className="h-3 w-3 text-emerald-500" />
                  {t("已复制", "Copied")}
                </>
              ) : (
                <>
                  <Copy className="h-3 w-3" />
                  {t("复制", "Copy")}
                </>
              )}
            </button>
          </div>
        )}

        {detailLine && (
          <p className="mt-2 whitespace-pre-wrap break-words text-[11px] leading-relaxed opacity-90">
            {detailLine}
          </p>
        )}
      </div>
    );
  }

  return (
    <div className={`mt-2 rounded-lg border px-2 py-1.5 text-[10px] ${containerClasses}`}>
      <div className="flex flex-wrap items-center justify-between gap-1.5">
        <span className="inline-flex min-w-0 items-center gap-1 font-medium">
          {isRunning ? (
            <Loader2 className="h-3 w-3 shrink-0 animate-spin" />
          ) : isFailed ? (
            <XCircle className="h-3 w-3 shrink-0" />
          ) : isDecomposing ? (
            <Sparkles className="h-3 w-3 shrink-0 text-violet-500" />
          ) : (
            <MessageSquare className="h-3 w-3 shrink-0 opacity-75" />
          )}
          <span className="truncate">{statusText}</span>
        </span>

        <div className="flex shrink-0 items-center gap-1">
          {activity.sharedConversation && (
            <span className="rounded bg-indigo-500/15 px-1 py-0.5 text-[9px] font-medium text-indigo-700 dark:text-indigo-200">
              {activity.sharedSiblingCount && activity.sharedSiblingCount > 1
                ? t(
                    `共享·${activity.sharedSiblingCount}`,
                    `Shared·${activity.sharedSiblingCount}`
                  )
                : t("共享", "Shared")}
            </span>
          )}
          {activity.inheritedFromParent && (
            <span className="rounded bg-emerald-500/15 px-1 py-0.5 text-[9px] font-medium text-emerald-700 dark:text-emerald-200">
              {t("继承", "Inherited")}
            </span>
          )}
          {shortConvId && (
            <button
              type="button"
              onClick={handleCopyId}
              title={t(
                `点击复制完整对话 ID: ${activity.conversationId}`,
                `Copy full conversation ID: ${activity.conversationId}`
              )}
              className="inline-flex items-center gap-0.5 rounded bg-white/75 px-1 py-0.5 font-mono text-[9px] text-zinc-700 transition hover:bg-white dark:bg-zinc-900/80 dark:text-zinc-200 dark:hover:bg-zinc-800"
            >
              {copied ? (
                <Check className="h-2.5 w-2.5 text-emerald-500" />
              ) : (
                <MessageSquare className="h-2.5 w-2.5 opacity-70" />
              )}
              <span>{copied ? t("已复制", "Copied") : shortConvId}</span>
            </button>
          )}
        </div>
      </div>

      {(modelInfo.primaryModel || modelInfo.fallbackUsed) && (
        <div className="mt-1">
          <ModelTelemetryBadges info={modelInfo} compact />
        </div>
      )}

      {detailLine && (
        <p title={detailLine} className="mt-1 line-clamp-1 text-[10px] opacity-80">
          {detailLine}
        </p>
      )}
    </div>
  );
}
