import {
  Bot,
  Cpu,
  GitFork,
  Lock,
  Eye,
  Sparkles,
  Terminal,
  AlertTriangle,
  CheckCircle2,
  Clock,
  PauseCircle,
  PlayCircle,
  XCircle,
} from "lucide-react";
import type {
  AgentProvider,
  IsolationMode,
  RunStatus,
  TaskStatus,
} from "../../types";

export const TASK_STATUS_META: Record<
  TaskStatus,
  { label: string; shortLabel: string; badgeClass: string; dotClass: string; borderClass: string }
> = {
  backlog: {
    label: "Backlog (Draft)",
    shortLabel: "Backlog",
    badgeClass:
      "bg-slate-100 text-slate-700 border-slate-300 dark:bg-slate-800/80 dark:text-slate-300 dark:border-slate-700",
    dotClass: "bg-slate-400",
    borderClass: "border-slate-300 dark:border-slate-700",
  },
  ready: {
    label: "Ready",
    shortLabel: "Ready",
    badgeClass:
      "bg-sky-50 text-sky-700 border-sky-200 dark:bg-sky-500/15 dark:text-sky-300 dark:border-sky-500/30",
    dotClass: "bg-sky-400",
    borderClass: "border-sky-300 dark:border-sky-500/40",
  },
  claimed: {
    label: "Claimed",
    shortLabel: "Claimed",
    badgeClass:
      "bg-indigo-50 text-indigo-700 border-indigo-200 dark:bg-indigo-500/15 dark:text-indigo-300 dark:border-indigo-500/30",
    dotClass: "bg-indigo-400",
    borderClass: "border-indigo-300 dark:border-indigo-500/40",
  },
  running: {
    label: "Running",
    shortLabel: "Running",
    badgeClass:
      "bg-amber-50 text-amber-700 border-amber-200 dark:bg-amber-500/15 dark:text-amber-300 dark:border-amber-500/30",
    dotClass: "bg-amber-400 animate-pulse",
    borderClass: "border-amber-400 dark:border-amber-500/60",
  },
  in_review: {
    label: "In Review (Approval)",
    shortLabel: "In Review",
    badgeClass:
      "bg-violet-50 text-violet-700 border-violet-200 dark:bg-violet-500/15 dark:text-violet-300 dark:border-violet-500/30",
    dotClass: "bg-violet-400",
    borderClass: "border-violet-400 dark:border-violet-500/50",
  },
  done: {
    label: "Done (Completed)",
    shortLabel: "Done",
    badgeClass:
      "bg-emerald-50 text-emerald-700 border-emerald-200 dark:bg-emerald-500/15 dark:text-emerald-300 dark:border-emerald-500/30",
    dotClass: "bg-emerald-400",
    borderClass: "border-emerald-300 dark:border-emerald-500/40",
  },
  blocked: {
    label: "Blocked",
    shortLabel: "Blocked",
    badgeClass:
      "bg-orange-50 text-orange-700 border-orange-200 dark:bg-orange-500/15 dark:text-orange-300 dark:border-orange-500/30",
    dotClass: "bg-orange-500",
    borderClass: "border-orange-400 dark:border-orange-500/50",
  },
  failed: {
    label: "Failed",
    shortLabel: "Failed",
    badgeClass:
      "bg-rose-50 text-rose-700 border-rose-200 dark:bg-rose-500/15 dark:text-rose-300 dark:border-rose-500/30",
    dotClass: "bg-rose-500",
    borderClass: "border-rose-400 dark:border-rose-500/50",
  },
  cancelled: {
    label: "Cancelled",
    shortLabel: "Cancelled",
    badgeClass:
      "bg-zinc-100 text-zinc-600 border-zinc-300 dark:bg-zinc-800 dark:text-zinc-400 dark:border-zinc-700",
    dotClass: "bg-zinc-500",
    borderClass: "border-zinc-400 dark:border-zinc-700",
  },
};

export function TaskStatusPill({ status }: { status: TaskStatus }) {
  const meta = TASK_STATUS_META[status] ?? TASK_STATUS_META.backlog;
  return (
    <span
      className={`inline-flex items-center gap-1.5 rounded-full border px-2 py-0.5 text-[11px] font-medium ${meta.badgeClass}`}
    >
      <span className={`h-1.5 w-1.5 rounded-full ${meta.dotClass}`} />
      {meta.shortLabel}
    </span>
  );
}

export function IsolationBadge({ mode }: { mode: IsolationMode }) {
  if (mode === "git_worktree") {
    return (
      <span className="inline-flex items-center gap-1 rounded border border-emerald-500/30 bg-emerald-500/10 px-1.5 py-0.5 text-[10px] font-medium text-emerald-700 dark:text-emerald-300">
        <GitFork className="h-3 w-3" />
        GitWorktree
      </span>
    );
  }
  if (mode === "read_only") {
    return (
      <span className="inline-flex items-center gap-1 rounded border border-sky-500/30 bg-sky-500/10 px-1.5 py-0.5 text-[10px] font-medium text-sky-700 dark:text-sky-300">
        <Eye className="h-3 w-3" />
        ReadOnly
      </span>
    );
  }
  return (
    <span className="inline-flex items-center gap-1 rounded border border-amber-500/30 bg-amber-500/10 px-1.5 py-0.5 text-[10px] font-medium text-amber-700 dark:text-amber-300">
      <Lock className="h-3 w-3" />
      SharedLock
    </span>
  );
}

export function ProviderBadge({ provider }: { provider?: AgentProvider | null }) {
  if (!provider) return null;
  const styles: Record<AgentProvider, string> = {
    antigravity:
      "border-indigo-500/30 bg-indigo-500/10 text-indigo-700 dark:text-indigo-300",
    codex: "border-teal-500/30 bg-teal-500/10 text-teal-700 dark:text-teal-300",
    gemini: "border-blue-500/30 bg-blue-500/10 text-blue-700 dark:text-blue-300",
    claude: "border-orange-500/30 bg-orange-500/10 text-orange-700 dark:text-orange-300",
    custom: "border-slate-500/30 bg-slate-500/10 text-slate-700 dark:text-slate-300",
    mock: "border-fuchsia-500/30 bg-fuchsia-500/10 text-fuchsia-700 dark:text-fuchsia-300",
  };
  const Icon =
    provider === "codex"
      ? Terminal
      : provider === "gemini" || provider === "antigravity"
      ? Sparkles
      : provider === "mock"
      ? Cpu
      : Bot;

  return (
    <span
      className={`inline-flex items-center gap-1 rounded border px-1.5 py-0.5 text-[10px] font-medium capitalize ${styles[provider]}`}
    >
      <Icon className="h-2.5 w-2.5" />
      {provider}
    </span>
  );
}

export function RunStatusPill({ status }: { status: RunStatus }) {
  const map: Record<RunStatus, { cls: string; label: string; Icon: typeof PlayCircle }> = {
    pending: {
      cls: "border-slate-500/30 bg-slate-500/10 text-slate-600 dark:text-slate-300",
      label: "Pending",
      Icon: Clock,
    },
    running: {
      cls: "border-emerald-500/40 bg-emerald-500/15 text-emerald-700 dark:text-emerald-300",
      label: "Running",
      Icon: PlayCircle,
    },
    paused: {
      cls: "border-amber-500/40 bg-amber-500/15 text-amber-700 dark:text-amber-300",
      label: "Paused",
      Icon: PauseCircle,
    },
    waiting_approval: {
      cls: "border-violet-500/40 bg-violet-500/15 text-violet-700 dark:text-violet-300",
      label: "Waiting Approval",
      Icon: AlertTriangle,
    },
    completed: {
      cls: "border-sky-500/40 bg-sky-500/15 text-sky-700 dark:text-sky-300",
      label: "Completed",
      Icon: CheckCircle2,
    },
    failed: {
      cls: "border-rose-500/40 bg-rose-500/15 text-rose-700 dark:text-rose-300",
      label: "Failed",
      Icon: XCircle,
    },
    cancelled: {
      cls: "border-zinc-500/40 bg-zinc-500/15 text-zinc-600 dark:text-zinc-400",
      label: "Cancelled",
      Icon: XCircle,
    },
  };
  const cfg = map[status];
  const Icon = cfg.Icon;
  return (
    <span
      className={`inline-flex items-center gap-1.5 rounded-full border px-2.5 py-0.5 text-xs font-medium ${cfg.cls}`}
    >
      <Icon className="h-3.5 w-3.5" />
      {cfg.label}
    </span>
  );
}
