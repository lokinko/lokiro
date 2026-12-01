import {
  AlertTriangle,
  Bot,
  CheckCircle2,
  Clock,
  Cpu,
  Eye,
  GitFork,
  GitMerge,
  Loader2,
  Lock,
  PauseCircle,
  PlayCircle,
  ShieldCheck,
  Sparkles,
  Terminal,
  User,
  XCircle,
} from "lucide-react";
import { useI18n } from "../../i18n";
import type {
  AgentProvider,
  IsolationMode,
  RunStatus,
  TaskAuthorType,
  TaskStatus,
} from "../../types";
import type { ModelDisplayInfo } from "../../utils/modelPresets";

export const TASK_STATUS_META: Record<
  TaskStatus,
  { label: string; shortLabel: string; badgeClass: string; dotClass: string; borderClass: string }
> = {
  backlog: {
    label: "Backlog",
    shortLabel: "Backlog",
    badgeClass: "bg-zinc-100 text-zinc-600 dark:bg-zinc-800/80 dark:text-zinc-400",
    dotClass: "bg-zinc-400",
    borderClass: "border-zinc-200/90 dark:border-zinc-800",
  },
  ready: {
    label: "Ready",
    shortLabel: "Ready",
    badgeClass: "bg-sky-500/10 text-sky-700 dark:text-sky-300",
    dotClass: "bg-sky-400",
    borderClass: "border-zinc-200/90 dark:border-zinc-800",
  },
  claimed: {
    label: "Claimed",
    shortLabel: "Claimed",
    badgeClass: "bg-indigo-500/10 text-indigo-700 dark:text-indigo-300",
    dotClass: "bg-indigo-400",
    borderClass: "border-indigo-300/70 dark:border-indigo-500/35",
  },
  running: {
    label: "Running",
    shortLabel: "Running",
    badgeClass: "bg-amber-500/10 text-amber-700 dark:text-amber-300",
    dotClass: "bg-amber-400 animate-pulse",
    borderClass: "border-amber-300/80 dark:border-amber-500/45",
  },
  in_review: {
    label: "In Review",
    shortLabel: "Review",
    badgeClass: "bg-violet-500/10 text-violet-700 dark:text-violet-300",
    dotClass: "bg-violet-400",
    borderClass: "border-violet-300/80 dark:border-violet-500/45",
  },
  done: {
    label: "Done",
    shortLabel: "Done",
    badgeClass: "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300",
    dotClass: "bg-emerald-400",
    borderClass: "border-emerald-300/60 dark:border-emerald-500/30",
  },
  blocked: {
    label: "Blocked",
    shortLabel: "Blocked",
    badgeClass: "bg-orange-500/10 text-orange-700 dark:text-orange-300",
    dotClass: "bg-orange-400",
    borderClass: "border-orange-300/70 dark:border-orange-500/40",
  },
  failed: {
    label: "Failed",
    shortLabel: "Failed",
    badgeClass: "bg-rose-500/10 text-rose-700 dark:text-rose-300",
    dotClass: "bg-rose-500",
    borderClass: "border-rose-300/80 dark:border-rose-500/45",
  },
  cancelled: {
    label: "Cancelled",
    shortLabel: "Cancelled",
    badgeClass: "bg-zinc-100 text-zinc-500 dark:bg-zinc-800/60 dark:text-zinc-500",
    dotClass: "bg-zinc-400",
    borderClass: "border-zinc-200 dark:border-zinc-800",
  },
};

export function TaskStatusPill({ status }: { status: TaskStatus }) {
  const { taskStatusLabel } = useI18n();
  const meta = TASK_STATUS_META[status] ?? TASK_STATUS_META.backlog;
  return (
    <span
      className={`inline-flex shrink-0 items-center gap-1.5 whitespace-nowrap rounded-full px-2 py-0.5 text-[11px] font-medium ${meta.badgeClass}`}
    >
      {status === "done" ? (
        <CheckCircle2 className="h-3 w-3 shrink-0 text-emerald-500" />
      ) : (
        <span className={`h-1.5 w-1.5 rounded-full ${meta.dotClass}`} />
      )}
      {taskStatusLabel(status, true)}
    </span>
  );
}

export type TaskPhasePillKind =
  | "decomposing"
  | "merging"
  | "conflict_resolving"
  | "merge_escalated"
  | "merge_failed"
  | "merged"
  | "optimizing"
  | "optimized"
  | "parent_rollup";

export function TaskPhasePill({
  kind,
  progress,
  compact = false,
}: {
  kind: TaskPhasePillKind;
  progress?: { done: number; total: number } | null;
  compact?: boolean;
}) {
  const { t, taskPhaseLabel } = useI18n();
  const progressSuffix =
    progress && progress.total > 0 ? ` (${progress.done}/${progress.total})` : "";

  const cfg: Record<
    TaskPhasePillKind,
    { cls: string; label: string; icon: "spin" | "merge" | "alert" | "error" | "sparkles" | "check" }
  > = {
    decomposing: {
      cls: "border border-violet-300/70 bg-violet-500/10 text-violet-700 dark:border-violet-500/40 dark:bg-violet-500/15 dark:text-violet-200",
      label: taskPhaseLabel("decomposing"),
      icon: "spin",
    },
    merging: {
      cls: "border border-cyan-300/80 bg-cyan-500/10 text-cyan-800 dark:border-cyan-500/45 dark:bg-cyan-500/15 dark:text-cyan-200",
      label: `${taskPhaseLabel("merging")}${progressSuffix}`,
      icon: "spin",
    },
    conflict_resolving: {
      cls: "border border-amber-300/80 bg-amber-500/12 text-amber-800 dark:border-amber-500/45 dark:bg-amber-500/20 dark:text-amber-200",
      label: `${taskPhaseLabel("merging", "conflict_resolving")}${progressSuffix}`,
      icon: "spin",
    },
    merge_escalated: {
      cls: "border border-rose-300/80 bg-rose-500/10 text-rose-700 dark:border-rose-500/45 dark:bg-rose-500/15 dark:text-rose-200",
      label: taskPhaseLabel("merging", "escalated"),
      icon: "alert",
    },
    merge_failed: {
      cls: "border border-rose-300/80 bg-rose-500/10 text-rose-700 dark:border-rose-500/45 dark:bg-rose-500/15 dark:text-rose-200",
      label: taskPhaseLabel("merging", "failed"),
      icon: "error",
    },
    merged: {
      cls: "border border-teal-300/70 bg-teal-500/10 text-teal-700 dark:border-teal-500/40 dark:bg-teal-500/15 dark:text-teal-200",
      label: `${taskPhaseLabel("merging", "merged")}${progressSuffix}`,
      icon: "merge",
    },
    optimizing: {
      cls: "border border-sky-300/80 bg-sky-500/10 text-sky-800 dark:border-sky-500/45 dark:bg-sky-500/15 dark:text-sky-200",
      label: taskPhaseLabel("optimizing"),
      icon: "spin",
    },
    optimized: {
      cls: "border border-emerald-300/70 bg-emerald-500/10 text-emerald-700 dark:border-emerald-500/40 dark:bg-emerald-500/15 dark:text-emerald-200",
      label: taskPhaseLabel("optimized"),
      icon: "check",
    },
    parent_rollup: {
      cls: "border border-sky-300/60 bg-sky-500/8 text-sky-700 dark:border-sky-500/35 dark:bg-sky-500/12 dark:text-sky-300",
      label: t("父节点合并优化", "Parent Rollup"),
      icon: "merge",
    },
  };

  const meta = cfg[kind];
  const iconCls = compact ? "h-2.5 w-2.5 shrink-0" : "h-3 w-3 shrink-0";

  return (
    <span
      className={`inline-flex shrink-0 items-center gap-1 whitespace-nowrap rounded-full font-medium ${
        compact ? "px-1.5 py-0.5 text-[10px]" : "px-2 py-0.5 text-[11px]"
      } ${meta.cls}`}
    >
      {meta.icon === "spin" ? (
        <Loader2 className={`${iconCls} animate-spin`} />
      ) : meta.icon === "merge" ? (
        <GitMerge className={iconCls} />
      ) : meta.icon === "alert" ? (
        <AlertTriangle className={iconCls} />
      ) : meta.icon === "error" ? (
        <XCircle className={iconCls} />
      ) : meta.icon === "sparkles" ? (
        <Sparkles className={iconCls} />
      ) : (
        <CheckCircle2 className={iconCls} />
      )}
      <span>{meta.label}</span>
    </span>
  );
}

export function IsolationBadge({ mode }: { mode: IsolationMode }) {
  const { isolationLabel } = useI18n();
  const Icon = mode === "git_worktree" ? GitFork : mode === "read_only" ? Eye : Lock;
  const iconCls =
    mode === "git_worktree"
      ? "text-emerald-500"
      : mode === "read_only"
      ? "text-sky-500"
      : "text-amber-500";
  return (
    <span className="inline-flex items-center gap-1 rounded-md bg-zinc-100 px-1.5 py-0.5 text-[10px] font-medium text-zinc-600 dark:bg-zinc-800/80 dark:text-zinc-300">
      <Icon className={`h-2.5 w-2.5 ${iconCls}`} />
      {isolationLabel(mode)}
    </span>
  );
}

export function ProviderBadge({ provider }: { provider?: AgentProvider | null }) {
  if (!provider) return null;
  const Icon =
    provider === "codex"
      ? Terminal
      : provider === "gemini" || provider === "antigravity"
      ? Sparkles
      : provider === "mock"
      ? Cpu
      : Bot;

  return (
    <span className="inline-flex items-center gap-1 rounded-md bg-zinc-100 px-1.5 py-0.5 text-[10px] font-medium capitalize text-zinc-600 dark:bg-zinc-800/80 dark:text-zinc-300">
      <Icon className="h-2.5 w-2.5 text-zinc-400" />
      {provider}
    </span>
  );
}

export function AuthorBadge({ authorType }: { authorType?: TaskAuthorType | null }) {
  const { authorLabel } = useI18n();
  const isAgent = authorType === "agent";
  return (
    <span
      className={`inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[10px] font-medium ${
        isAgent
          ? "bg-violet-500/10 text-violet-700 dark:text-violet-300"
          : "bg-zinc-100 text-zinc-600 dark:bg-zinc-800/80 dark:text-zinc-300"
      }`}
    >
      {isAgent ? <Bot className="h-2.5 w-2.5" /> : <User className="h-2.5 w-2.5" />}
      {authorLabel(authorType)}
    </span>
  );
}

export function HumanConfirmBadge({ label }: { label?: string }) {
  const { t } = useI18n();
  return (
    <span
      title={t("推进前需人工确认", "Requires human confirmation before advancing")}
      className="inline-flex items-center gap-1 rounded-md bg-amber-500/10 px-1.5 py-0.5 text-[10px] font-medium text-amber-700 dark:text-amber-300"
    >
      <ShieldCheck className="h-2.5 w-2.5" />
      {label ?? t("需验收", "Confirm")}
    </span>
  );
}

export function RunStatusPill({ status }: { status: RunStatus }) {
  const { runStatusLabel } = useI18n();
  const map: Record<RunStatus, { cls: string; Icon: typeof PlayCircle }> = {
    pending: {
      cls: "bg-zinc-100 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300",
      Icon: Clock,
    },
    running: {
      cls: "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300",
      Icon: PlayCircle,
    },
    paused: {
      cls: "bg-amber-500/10 text-amber-700 dark:text-amber-300",
      Icon: PauseCircle,
    },
    waiting_approval: {
      cls: "bg-violet-500/10 text-violet-700 dark:text-violet-300",
      Icon: AlertTriangle,
    },
    completed: {
      cls: "bg-sky-500/10 text-sky-700 dark:text-sky-300",
      Icon: CheckCircle2,
    },
    failed: {
      cls: "bg-rose-500/10 text-rose-700 dark:text-rose-300",
      Icon: XCircle,
    },
    cancelled: {
      cls: "bg-zinc-100 text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400",
      Icon: XCircle,
    },
  };
  const cfg = map[status];
  const Icon = cfg.Icon;
  return (
    <span
      className={`inline-flex items-center gap-1.5 rounded-full px-2.5 py-0.5 text-[11px] font-medium ${cfg.cls}`}
    >
      <Icon className="h-3 w-3" />
      {runStatusLabel(status)}
    </span>
  );
}

export function ModelTelemetryBadges({
  info,
  compact = false,
  showReason = false,
}: {
  info: ModelDisplayInfo;
  compact?: boolean;
  showReason?: boolean;
}) {
  const { t } = useI18n();
  const hasAny = Boolean(info.primaryModel || info.fallbackUsed || info.fallbackReason);
  if (!hasAny) return null;

  const targetAfterFallback = info.effectiveModel ?? info.primaryModel;
  const fallbackRoute =
    info.fallbackFrom && targetAfterFallback && info.fallbackFrom !== targetAfterFallback
      ? `${info.fallbackFrom} → ${targetAfterFallback}`
      : info.fallbackFrom;

  const tooltipParts = [
    info.requestedModel ? `${t("请求模型", "Requested")}: ${info.requestedModel}` : null,
    info.effectiveModel ? `${t("生效档位/模型", "Effective")}: ${info.effectiveModel}` : null,
    info.actualModel ? `${t("实际模型", "Actual")}: ${info.actualModel}` : null,
    info.fallbackUsed
      ? `${t("回退", "Fallback")}: ${fallbackRoute ?? t("已触发", "triggered")}`
      : null,
    info.fallbackReason ? `${t("原因", "Reason")}: ${info.fallbackReason}` : null,
  ].filter(Boolean);

  return (
    <div className="flex flex-col gap-1" title={tooltipParts.join(" | ") || undefined}>
      <div className="flex flex-wrap items-center gap-1">
        {info.primaryModel && (
          <span
            className={`inline-flex items-center gap-1 rounded-md bg-indigo-500/10 px-1.5 py-0.5 font-mono font-medium text-indigo-700 dark:bg-indigo-500/15 dark:text-indigo-300 ${
              compact ? "max-w-[140px] truncate text-[9px]" : "text-[10px]"
            }`}
          >
            <Cpu className="h-2.5 w-2.5 shrink-0" />
            <span className="truncate">{info.primaryModel}</span>
            {!compact &&
              info.actualModel &&
              info.effectiveModel &&
              info.actualModel !== info.effectiveModel && (
                <span className="font-sans text-[9px] opacity-75">
                  ({info.effectiveModel})
                </span>
              )}
          </span>
        )}

        {info.fallbackUsed && (
          <span
            className={`inline-flex items-center gap-1 rounded-md bg-amber-500/15 px-1.5 py-0.5 font-medium text-amber-800 dark:bg-amber-500/20 dark:text-amber-300 ${
              compact ? "max-w-[160px] truncate text-[9px]" : "text-[10px]"
            }`}
          >
            <AlertTriangle className="h-2.5 w-2.5 shrink-0" />
            <span className="truncate">
              {fallbackRoute
                ? `${t("回退", "Fallback")}: ${fallbackRoute}`
                : t("模型已回退", "Fallback used")}
            </span>
          </span>
        )}

        {!info.fallbackUsed &&
          info.requestedModel &&
          info.primaryModel &&
          info.requestedModel !== info.primaryModel && (
            <span
              className={`inline-flex items-center gap-1 rounded-md bg-zinc-100 px-1.5 py-0.5 font-mono text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300 ${
                compact ? "max-w-[140px] truncate text-[9px]" : "text-[10px]"
              }`}
            >
              {t("请求", "Req")}: {info.requestedModel}
            </span>
          )}
      </div>

      {showReason && info.fallbackReason && (
        <div className="rounded-md bg-amber-500/8 px-2 py-1 text-[10px] leading-snug text-amber-800 dark:text-amber-200">
          {info.fallbackReason}
        </div>
      )}
    </div>
  );
}
