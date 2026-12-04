import {
  AlertTriangle, Bot, CheckCircle2, Clock, Cpu, Eye, GitBranch, GitMerge, Loader2, Lock, Pause, Play, Shield, Sparkles, Terminal, User, XCircle,
} from "lucide-react";
import { useI18n } from "../../i18n";
import type { AgentProvider, IsolationMode, RunStatus, TaskAuthorType, TaskStatus } from "../../types";
import type { ModelDisplayInfo } from "../../utils/modelPresets";

export const TASK_STATUS_META: Record<
  TaskStatus,
  { label: string; shortLabel: string; badgeClass: string; dotClass: string; borderClass: string }
> = {
  backlog: { label: "Backlog", shortLabel: "Backlog", badgeClass: "bg-zinc-100 text-zinc-600 dark:bg-zinc-800/80 dark:text-zinc-400", dotClass: "bg-zinc-400", borderClass: "border-zinc-200/90 dark:border-zinc-800" },
  ready: { label: "Ready", shortLabel: "Ready", badgeClass: "bg-sky-500/10 text-sky-700 dark:text-sky-300", dotClass: "bg-sky-400", borderClass: "border-zinc-200/90 dark:border-zinc-800" },
  claimed: { label: "Claimed", shortLabel: "Claimed", badgeClass: "bg-indigo-500/10 text-indigo-700 dark:text-indigo-300", dotClass: "bg-indigo-400", borderClass: "border-indigo-300/70 dark:border-indigo-500/35" },
  running: { label: "Running", shortLabel: "Running", badgeClass: "bg-amber-500/10 text-amber-700 dark:text-amber-300", dotClass: "bg-amber-400 animate-pulse", borderClass: "border-amber-300/80 dark:border-amber-500/45" },
  in_review: { label: "In Review", shortLabel: "Review", badgeClass: "bg-violet-500/10 text-violet-700 dark:text-violet-300", dotClass: "bg-violet-400", borderClass: "border-violet-300/80 dark:border-violet-500/45" },
  done: { label: "Done", shortLabel: "Done", badgeClass: "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300", dotClass: "bg-emerald-400", borderClass: "border-emerald-300/60 dark:border-emerald-500/30" },
  blocked: { label: "Blocked", shortLabel: "Blocked", badgeClass: "bg-orange-500/10 text-orange-700 dark:text-orange-300", dotClass: "bg-orange-400", borderClass: "border-orange-300/70 dark:border-orange-500/40" },
  failed: { label: "Failed", shortLabel: "Failed", badgeClass: "bg-rose-500/10 text-rose-700 dark:text-rose-300", dotClass: "bg-rose-500", borderClass: "border-rose-300/80 dark:border-rose-500/45" },
  cancelled: { label: "Cancelled", shortLabel: "Cancelled", badgeClass: "bg-zinc-100 text-zinc-500 dark:bg-zinc-800/60 dark:text-zinc-500", dotClass: "bg-zinc-400", borderClass: "border-zinc-200 dark:border-zinc-800" },
};

export function TaskStatusPill({ status }: { status: TaskStatus }) {
  const { taskStatusLabel } = useI18n();
  const meta = TASK_STATUS_META[status] ?? TASK_STATUS_META.backlog;
  return (
    <span className={`lk-badge shrink-0 gap-1.5 whitespace-nowrap text-[11px] ${meta.badgeClass}`}>
      {status === "done" ? <CheckCircle2 className="h-3 w-3 shrink-0 text-emerald-500" /> : <span className={`h-1.5 w-1.5 rounded-full ${meta.dotClass}`} />}
      {taskStatusLabel(status, true)}
    </span>
  );
}

export type TaskPhasePillKind =
  | "decomposing" | "merging" | "conflict_resolving" | "merge_escalated" | "merge_failed" | "merged" | "optimizing" | "optimized" | "parent_rollup";

const PHASE_ICON = { spin: Loader2, merge: GitMerge, alert: AlertTriangle, error: XCircle, sparkles: Sparkles, check: CheckCircle2 } as const;

export function TaskPhasePill({ kind, progress, compact = false }: { kind: TaskPhasePillKind; progress?: { done: number; total: number } | null; compact?: boolean }) {
  const { t, taskPhaseLabel } = useI18n();
  const suf = progress && progress.total > 0 ? ` (${progress.done}/${progress.total})` : "";
  const cfg: Record<TaskPhasePillKind, { cls: string; label: string; icon: keyof typeof PHASE_ICON }> = {
    decomposing: { cls: "border-violet-300/70 bg-violet-500/10 text-violet-700 dark:border-violet-500/40 dark:bg-violet-500/15 dark:text-violet-200", label: taskPhaseLabel("decomposing"), icon: "spin" },
    merging: { cls: "border-cyan-300/80 bg-cyan-500/10 text-cyan-800 dark:border-cyan-500/45 dark:bg-cyan-500/15 dark:text-cyan-200", label: `${taskPhaseLabel("merging")}${suf}`, icon: "spin" },
    conflict_resolving: { cls: "border-amber-300/80 bg-amber-500/12 text-amber-800 dark:border-amber-500/45 dark:bg-amber-500/20 dark:text-amber-200", label: `${taskPhaseLabel("merging", "conflict_resolving")}${suf}`, icon: "spin" },
    merge_escalated: { cls: "border-rose-300/80 bg-rose-500/10 text-rose-700 dark:border-rose-500/45 dark:bg-rose-500/15 dark:text-rose-200", label: taskPhaseLabel("merging", "escalated"), icon: "alert" },
    merge_failed: { cls: "border-rose-300/80 bg-rose-500/10 text-rose-700 dark:border-rose-500/45 dark:bg-rose-500/15 dark:text-rose-200", label: taskPhaseLabel("merging", "failed"), icon: "error" },
    merged: { cls: "border-teal-300/70 bg-teal-500/10 text-teal-700 dark:border-teal-500/40 dark:bg-teal-500/15 dark:text-teal-200", label: `${taskPhaseLabel("merging", "merged")}${suf}`, icon: "merge" },
    optimizing: { cls: "border-sky-300/80 bg-sky-500/10 text-sky-800 dark:border-sky-500/45 dark:bg-sky-500/15 dark:text-sky-200", label: taskPhaseLabel("optimizing"), icon: "spin" },
    optimized: { cls: "border-emerald-300/70 bg-emerald-500/10 text-emerald-700 dark:border-emerald-500/40 dark:bg-emerald-500/15 dark:text-emerald-200", label: taskPhaseLabel("optimized"), icon: "check" },
    parent_rollup: { cls: "border-sky-300/60 bg-sky-500/8 text-sky-700 dark:border-sky-500/35 dark:bg-sky-500/12 dark:text-sky-300", label: t("父节点合并优化", "Parent Rollup"), icon: "merge" },
  };
  const meta = cfg[kind];
  const Icon = PHASE_ICON[meta.icon];
  return (
    <span className={`lk-badge shrink-0 whitespace-nowrap ${compact ? "px-1.5 text-[10px]" : "text-[11px]"} ${meta.cls}`}>
      <Icon className={`${compact ? "h-2.5 w-2.5" : "h-3 w-3"} shrink-0 ${meta.icon === "spin" ? "animate-spin" : ""}`} />
      <span>{meta.label}</span>
    </span>
  );
}

const CHIP_CLS = "inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[10px] font-medium";
const NEUTRAL_CHIP = `${CHIP_CLS} bg-zinc-100 text-zinc-600 dark:bg-zinc-800/80 dark:text-zinc-300`;

export function IsolationBadge({ mode }: { mode: IsolationMode }) {
  const { isolationLabel } = useI18n();
  const Icon = mode === "git_worktree" ? GitBranch : mode === "read_only" ? Eye : Lock;
  const cls = mode === "git_worktree" ? "text-emerald-500" : mode === "read_only" ? "text-sky-500" : "text-amber-500";
  return <span className={NEUTRAL_CHIP}><Icon className={`h-2.5 w-2.5 ${cls}`} /> {isolationLabel(mode)}</span>;
}

export function ProviderBadge({ provider }: { provider?: AgentProvider | null }) {
  if (!provider) return null;
  const Icon = provider === "codex" ? Terminal : provider === "gemini" || provider === "antigravity" ? Sparkles : provider === "mock" ? Cpu : Bot;
  return <span className={`${NEUTRAL_CHIP} capitalize`}><Icon className="h-2.5 w-2.5 text-zinc-400" /> {provider}</span>;
}

export function AuthorBadge({ authorType }: { authorType?: TaskAuthorType | null }) {
  const { authorLabel } = useI18n();
  const isAgent = authorType === "agent";
  return (
    <span className={isAgent ? `${CHIP_CLS} bg-violet-500/10 text-violet-700 dark:text-violet-300` : NEUTRAL_CHIP}>
      {isAgent ? <Bot className="h-2.5 w-2.5" /> : <User className="h-2.5 w-2.5" />}
      {authorLabel(authorType)}
    </span>
  );
}

export function HumanConfirmBadge({ label }: { label?: string }) {
  const { t } = useI18n();
  return (
    <span title={t("推进前需人工确认", "Requires human confirmation before advancing")} className={`${CHIP_CLS} bg-amber-500/10 text-amber-700 dark:text-amber-300`}>
      <Shield className="h-2.5 w-2.5" /> {label ?? t("需验收", "Confirm")}
    </span>
  );
}

const RUN_STATUS_CFG: Record<RunStatus, { cls: string; Icon: typeof Play }> = {
  pending: { cls: "bg-zinc-100 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300", Icon: Clock },
  running: { cls: "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300", Icon: Play },
  paused: { cls: "bg-amber-500/10 text-amber-700 dark:text-amber-300", Icon: Pause },
  waiting_approval: { cls: "bg-violet-500/10 text-violet-700 dark:text-violet-300", Icon: AlertTriangle },
  completed: { cls: "bg-sky-500/10 text-sky-700 dark:text-sky-300", Icon: CheckCircle2 },
  failed: { cls: "bg-rose-500/10 text-rose-700 dark:text-rose-300", Icon: XCircle },
  cancelled: { cls: "bg-zinc-100 text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400", Icon: XCircle },
};

export function RunStatusPill({ status }: { status: RunStatus }) {
  const { runStatusLabel } = useI18n();
  const { cls, Icon } = RUN_STATUS_CFG[status];
  return <span className={`lk-badge gap-1.5 px-2.5 text-[11px] ${cls}`}><Icon className="h-3 w-3" /> {runStatusLabel(status)}</span>;
}

export function ModelTelemetryBadges({ info, compact = false, showReason = false }: { info: ModelDisplayInfo; compact?: boolean; showReason?: boolean }) {
  const { t } = useI18n();
  if (!info.primaryModel && !info.fallbackUsed && !info.fallbackReason) return null;

  const target = info.effectiveModel ?? info.primaryModel;
  const fallbackRoute = info.fallbackFrom && target && info.fallbackFrom !== target ? `${info.fallbackFrom} → ${target}` : info.fallbackFrom;
  const tooltip = [
    info.requestedModel && `${t("请求模型", "Requested")}: ${info.requestedModel}`,
    info.effectiveModel && `${t("生效档位/模型", "Effective")}: ${info.effectiveModel}`,
    info.actualModel && `${t("实际模型", "Actual")}: ${info.actualModel}`,
    info.fallbackUsed && `${t("回退", "Fallback")}: ${fallbackRoute ?? t("已触发", "triggered")}`,
    info.fallbackReason && `${t("原因", "Reason")}: ${info.fallbackReason}`,
  ].filter(Boolean).join(" | ");

  const sz = compact ? "max-w-[140px] truncate text-[9px]" : "text-[10px]";

  return (
    <div className="flex flex-col gap-1" title={tooltip || undefined}>
      <div className="flex flex-wrap items-center gap-1">
        {info.primaryModel && (
          <span className={`${CHIP_CLS} bg-indigo-500/10 font-mono text-indigo-700 dark:bg-indigo-500/15 dark:text-indigo-300 ${sz}`}>
            <Cpu className="h-2.5 w-2.5 shrink-0" /> <span className="truncate">{info.primaryModel}</span>
            {!compact && info.actualModel && info.effectiveModel && info.actualModel !== info.effectiveModel && (
              <span className="font-sans text-[9px] opacity-75">({info.effectiveModel})</span>
            )}
          </span>
        )}
        {info.fallbackUsed && (
          <span className={`${CHIP_CLS} bg-amber-500/15 text-amber-800 dark:bg-amber-500/20 dark:text-amber-300 ${compact ? "max-w-[160px] truncate text-[9px]" : "text-[10px]"}`}>
            <AlertTriangle className="h-2.5 w-2.5 shrink-0" />
            <span className="truncate">{fallbackRoute ? `${t("回退", "Fallback")}: ${fallbackRoute}` : t("模型已回退", "Fallback used")}</span>
          </span>
        )}
        {!info.fallbackUsed && info.requestedModel && info.primaryModel && info.requestedModel !== info.primaryModel && (
          <span className={`${NEUTRAL_CHIP} font-mono font-normal ${sz}`}>{t("请求", "Req")}: {info.requestedModel}</span>
        )}
      </div>
      {showReason && info.fallbackReason && (
        <div className="rounded-md bg-amber-500/8 px-2 py-1 text-[10px] leading-snug text-amber-800 dark:text-amber-200">{info.fallbackReason}</div>
      )}
    </div>
  );
}
