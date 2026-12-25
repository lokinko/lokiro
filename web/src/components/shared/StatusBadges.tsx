import { AlertTriangle, Bot, CheckCircle2, Clock, Cpu, Eye, GitBranch, GitMerge, Loader2, Lock, Pause, Play, Shield, Sparkles, Terminal, User, XCircle } from "lucide-react";
import { useI18n } from "../../i18n";
import type { AgentProvider, IsolationMode, RunStatus, TaskAuthorType, TaskStatus } from "../../types";
import type { ModelDisplayInfo } from "../../utils/modelPresets";

const BASE_BORDER = "border-zinc-200 dark:border-zinc-800";
const st = (label: string, badgeClass: string, dotClass: string, borderClass = BASE_BORDER, shortLabel = label) => ({ label, shortLabel, badgeClass, dotClass, borderClass });
const CHIP = "inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[10px] font-medium";
const NEUTRAL = `${CHIP} bg-zinc-100 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300`;

export const TASK_STATUS_META: Record<TaskStatus, { label: string; shortLabel: string; badgeClass: string; dotClass: string; borderClass: string }> = {
  backlog: st("Backlog", "bg-zinc-100 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-400", "bg-zinc-400"),
  ready: st("Ready", "bg-sky-500/10 text-sky-700 dark:text-sky-300", "bg-sky-400"),
  claimed: st("Claimed", "bg-indigo-500/10 text-indigo-700 dark:text-indigo-300", "bg-indigo-400", "border-indigo-300 dark:border-indigo-500/30"),
  running: st("Running", "bg-amber-500/10 text-amber-700 dark:text-amber-300", "bg-amber-400 animate-pulse", "border-amber-300 dark:border-amber-500/30"),
  in_review: st("In Review", "bg-violet-500/10 text-violet-700 dark:text-violet-300", "bg-violet-400", "border-violet-300 dark:border-violet-500/30", "Review"),
  done: st("Done", "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300", "bg-emerald-400", "border-emerald-300 dark:border-emerald-500/30"),
  blocked: st("Blocked", "bg-orange-500/10 text-orange-700 dark:text-orange-300", "bg-orange-400", "border-orange-300 dark:border-orange-500/30"),
  failed: st("Failed", "bg-rose-500/10 text-rose-700 dark:text-rose-300", "bg-rose-500", "border-rose-300 dark:border-rose-500/30"),
  cancelled: st("Cancelled", "bg-zinc-100 text-zinc-500 dark:bg-zinc-800 dark:text-zinc-500", "bg-zinc-400", "border-zinc-200 dark:border-zinc-800"),
};

export function TaskStatusPill({ status }: { status: TaskStatus }) {
  const { taskStatusLabel } = useI18n();
  const meta = TASK_STATUS_META[status] ?? TASK_STATUS_META.backlog;
  return <span className={`lk-badge shrink-0 gap-1.5 whitespace-nowrap text-[11px] ${meta.badgeClass}`}>{status === "done" ? <CheckCircle2 className="lk-ico-xs text-emerald-500" /> : <span className={`h-1.5 w-1.5 rounded-full ${meta.dotClass}`} />}{taskStatusLabel(status, true)}</span>;
}

export type TaskPhasePillKind = "decomposing" | "merging" | "conflict_resolving" | "merge_escalated" | "merge_failed" | "merged" | "optimizing" | "optimized" | "parent_rollup";

const PHASE_CFG: Record<TaskPhasePillKind, [string, typeof Loader2, boolean, string?, string?, boolean?]> = {
  decomposing: ["border-violet-300 bg-violet-500/10 text-violet-700 dark:border-violet-500/30 dark:bg-violet-500/10 dark:text-violet-200", Loader2, true, "decomposing"],
  merging: ["border-cyan-300 bg-cyan-500/10 text-cyan-800 dark:border-cyan-500/30 dark:bg-cyan-500/10 dark:text-cyan-200", Loader2, true, "merging", undefined, true],
  conflict_resolving: ["border-amber-300 bg-amber-500/10 text-amber-800 dark:border-amber-500/30 dark:bg-amber-500/10 dark:text-amber-200", Loader2, true, "merging", "conflict_resolving", true],
  merge_escalated: ["border-rose-300 bg-rose-500/10 text-rose-700 dark:border-rose-500/30 dark:bg-rose-500/10 dark:text-rose-200", AlertTriangle, false, "merging", "escalated"],
  merge_failed: ["border-rose-300 bg-rose-500/10 text-rose-700 dark:border-rose-500/30 dark:bg-rose-500/10 dark:text-rose-200", XCircle, false, "merging", "failed"],
  merged: ["border-teal-300 bg-teal-500/10 text-teal-700 dark:border-teal-500/30 dark:bg-teal-500/10 dark:text-teal-200", GitMerge, false, "merging", "merged", true],
  optimizing: ["border-sky-300 bg-sky-500/10 text-sky-800 dark:border-sky-500/30 dark:bg-sky-500/10 dark:text-sky-200", Loader2, true, "optimizing"],
  optimized: ["border-emerald-300 bg-emerald-500/10 text-emerald-700 dark:border-emerald-500/30 dark:bg-emerald-500/10 dark:text-emerald-200", CheckCircle2, false, "optimized"],
  parent_rollup: ["border-sky-300 bg-sky-500/10 text-sky-700 dark:border-sky-500/30 dark:bg-sky-500/10 dark:text-sky-300", GitMerge, false],
};

export function TaskPhasePill({ kind, progress, compact = false }: { kind: TaskPhasePillKind; progress?: { done: number; total: number } | null; compact?: boolean }) {
  const { t, taskPhaseLabel } = useI18n();
  const [cls, Icon, spin, phase, sub, prog] = PHASE_CFG[kind];
  const label = phase ? `${taskPhaseLabel(phase, sub)}${prog && progress && progress.total > 0 ? ` (${progress.done}/${progress.total})` : ""}` : t("父节点合并优化", "Parent Rollup");
  return <span className={`lk-badge shrink-0 whitespace-nowrap ${compact ? "px-1.5 text-[10px]" : "text-[11px]"} ${cls}`}><Icon className={`${compact ? "h-2.5 w-2.5" : "h-3 w-3"} shrink-0 ${spin ? "animate-spin" : ""}`} /><span>{label}</span></span>;
}

export function IsolationBadge({ mode }: { mode: IsolationMode }) {
  const { isolationLabel } = useI18n();
  const Icon = mode === "git_worktree" ? GitBranch : mode === "read_only" ? Eye : Lock;
  return <span className={NEUTRAL}><Icon className={`h-2.5 w-2.5 ${mode === "git_worktree" ? "text-emerald-500" : mode === "read_only" ? "text-sky-500" : "text-amber-500"}`} /> {isolationLabel(mode)}</span>;
}

export function ProviderBadge({ provider }: { provider?: AgentProvider | null }) {
  if (!provider) return null;
  const Icon = provider === "codex" ? Terminal : provider === "gemini" || provider === "antigravity" ? Sparkles : provider === "mock" ? Cpu : Bot;
  return <span className={`${NEUTRAL} capitalize`}><Icon className="h-2.5 w-2.5 text-zinc-400" /> {provider}</span>;
}

export function AuthorBadge({ authorType }: { authorType?: TaskAuthorType | null }) {
  const { authorLabel } = useI18n();
  const isAgent = authorType === "agent";
  return <span className={isAgent ? `${CHIP} bg-violet-500/10 text-violet-700 dark:text-violet-300` : NEUTRAL}>{isAgent ? <Bot className="h-2.5 w-2.5" /> : <User className="h-2.5 w-2.5" />}{authorLabel(authorType)}</span>;
}

export function HumanConfirmBadge({ label }: { label?: string }) {
  const { t } = useI18n();
  return <span title={t("推进前需人工确认", "Requires human confirmation before advancing")} className={`${CHIP} bg-amber-500/10 text-amber-700 dark:text-amber-300`}><Shield className="h-2.5 w-2.5" /> {label ?? t("需验收", "Confirm")}</span>;
}

const RUN_CFG: Record<RunStatus, [string, typeof Play]> = {
  pending: ["bg-zinc-100 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300", Clock],
  running: ["bg-emerald-500/10 text-emerald-700 dark:text-emerald-300", Play],
  paused: ["bg-amber-500/10 text-amber-700 dark:text-amber-300", Pause],
  waiting_approval: ["bg-violet-500/10 text-violet-700 dark:text-violet-300", AlertTriangle],
  completed: ["bg-sky-500/10 text-sky-700 dark:text-sky-300", CheckCircle2],
  failed: ["bg-rose-500/10 text-rose-700 dark:text-rose-300", XCircle],
  cancelled: ["bg-zinc-100 text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400", XCircle],
};

export function RunStatusPill({ status }: { status: RunStatus }) {
  const { runStatusLabel } = useI18n();
  const [cls, Icon] = RUN_CFG[status];
  return <span className={`lk-badge gap-1.5 px-2.5 text-[11px] ${cls}`}><Icon className="h-3 w-3" /> {runStatusLabel(status)}</span>;
}

export function ModelTelemetryBadges({ info, compact = false, showReason = false }: { info: ModelDisplayInfo; compact?: boolean; showReason?: boolean }) {
  const { t } = useI18n();
  if (!info.primaryModel && !info.fallbackUsed && !info.fallbackReason) return null;
  const target = info.effectiveModel ?? info.primaryModel;
  const route = info.fallbackFrom && target && info.fallbackFrom !== target ? `${info.fallbackFrom} → ${target}` : info.fallbackFrom;
  const tooltip = [
    info.requestedModel && `${t("请求模型", "Requested")}: ${info.requestedModel}`, info.effectiveModel && `${t("生效档位/模型", "Effective")}: ${info.effectiveModel}`,
    info.actualModel && `${t("实际模型", "Actual")}: ${info.actualModel}`, info.fallbackUsed && `${t("回退", "Fallback")}: ${route ?? t("已触发", "triggered")}`,
    info.fallbackReason && `${t("原因", "Reason")}: ${info.fallbackReason}`,
  ].filter(Boolean).join(" | ");
  const sz = compact ? "max-w-[140px] truncate text-[9px]" : "text-[10px]";

  return (
    <div className="flex flex-col gap-1" title={tooltip || undefined}>
      <div className="flex flex-wrap items-center gap-1">
        {info.primaryModel && <span className={`${CHIP} bg-indigo-500/10 font-mono text-indigo-700 dark:bg-indigo-500/10 dark:text-indigo-300 ${sz}`}><Cpu className="h-2.5 w-2.5 shrink-0" /> <span className="truncate">{info.primaryModel}</span>{!compact && info.actualModel && info.effectiveModel && info.actualModel !== info.effectiveModel && <span className="font-sans text-[9px] opacity-75">({info.effectiveModel})</span>}</span>}
        {info.fallbackUsed && <span className={`${CHIP} bg-amber-500/10 text-amber-800 dark:bg-amber-500/10 dark:text-amber-300 ${compact ? "max-w-[160px] truncate text-[9px]" : "text-[10px]"}`}><AlertTriangle className="h-2.5 w-2.5 shrink-0" /><span className="truncate">{route ? `${t("回退", "Fallback")}: ${route}` : t("模型已回退", "Fallback used")}</span></span>}
        {!info.fallbackUsed && info.requestedModel && info.primaryModel && info.requestedModel !== info.primaryModel && <span className={`${NEUTRAL} font-mono font-normal ${sz}`}>{t("请求", "Req")}: {info.requestedModel}</span>}
      </div>
      {showReason && info.fallbackReason && <div className="rounded-md bg-amber-500/10 px-2 py-1 text-[10px] leading-snug text-amber-800 dark:text-amber-200">{info.fallbackReason}</div>}
    </div>
  );
}
