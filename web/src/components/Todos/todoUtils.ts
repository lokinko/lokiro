import type { TodoItem, TodoPriority, TodoStatus } from "../../types";

export type TodoStatusFilter = "all" | "pending" | "running" | "completed" | "failed" | "cancelled" | "queued" | "active";

export interface TodoStatusMeta {
  zh: string;
  en: string;
  badgeClass: string;
  dotClass: string;
  isInFlight: boolean;
}

export const TODO_STATUS_META: Record<TodoStatus, TodoStatusMeta> = {
  pending: {
    zh: "待处理",
    en: "Pending",
    badgeClass: "border-amber-300/60 bg-amber-500/10 text-amber-700 dark:border-amber-500/30 dark:bg-amber-500/15 dark:text-amber-300",
    dotClass: "bg-amber-500",
    isInFlight: false,
  },
  queued: {
    zh: "排队中",
    en: "Queued",
    badgeClass: "border-sky-300/60 bg-sky-500/10 text-sky-700 dark:border-sky-500/30 dark:bg-sky-500/15 dark:text-sky-300",
    dotClass: "bg-sky-500",
    isInFlight: true,
  },
  running: {
    zh: "执行中",
    en: "Running",
    badgeClass: "border-indigo-300/70 bg-indigo-500/12 text-indigo-700 dark:border-indigo-500/35 dark:bg-indigo-500/20 dark:text-indigo-300",
    dotClass: "bg-indigo-500",
    isInFlight: true,
  },
  completed: {
    zh: "已完成",
    en: "Completed",
    badgeClass: "border-emerald-300/60 bg-emerald-500/10 text-emerald-700 dark:border-emerald-500/30 dark:bg-emerald-500/15 dark:text-emerald-300",
    dotClass: "bg-emerald-500",
    isInFlight: false,
  },
  failed: {
    zh: "失败",
    en: "Failed",
    badgeClass: "border-rose-300/60 bg-rose-500/10 text-rose-700 dark:border-rose-500/30 dark:bg-rose-500/15 dark:text-rose-300",
    dotClass: "bg-rose-500",
    isInFlight: false,
  },
  cancelled: {
    zh: "已取消",
    en: "Cancelled",
    badgeClass: "border-zinc-300/70 bg-zinc-500/10 text-zinc-600 dark:border-zinc-700 dark:bg-zinc-800/70 dark:text-zinc-400",
    dotClass: "bg-zinc-400",
    isInFlight: false,
  },
};

export interface TodoPriorityMeta {
  short: string;
  zh: string;
  en: string;
  rank: number;
  badgeClass: string;
}

export const TODO_PRIORITY_META: Record<TodoPriority, TodoPriorityMeta> = {
  p0: {
    short: "P0",
    zh: "紧急",
    en: "Urgent",
    rank: 0,
    badgeClass: "border-rose-300/70 bg-rose-500/12 text-rose-700 dark:border-rose-500/35 dark:bg-rose-500/20 dark:text-rose-300",
  },
  p1: {
    short: "P1",
    zh: "高",
    en: "High",
    rank: 1,
    badgeClass: "border-amber-300/70 bg-amber-500/12 text-amber-700 dark:border-amber-500/35 dark:bg-amber-500/20 dark:text-amber-300",
  },
  p2: {
    short: "P2",
    zh: "中",
    en: "Normal",
    rank: 2,
    badgeClass: "border-indigo-300/60 bg-indigo-500/10 text-indigo-700 dark:border-indigo-500/30 dark:bg-indigo-500/15 dark:text-indigo-300",
  },
  p3: {
    short: "P3",
    zh: "低",
    en: "Low",
    rank: 3,
    badgeClass: "border-zinc-300/70 bg-zinc-100 text-zinc-600 dark:border-zinc-700 dark:bg-zinc-800/80 dark:text-zinc-400",
  },
};

export const TODO_SOURCE_PRESETS = ["manual", "event", "webhook"] as const;

const STATUS_SORT_RANK: Record<TodoStatus, number> = {
  running: 0,
  queued: 1,
  pending: 2,
  failed: 3,
  completed: 4,
  cancelled: 5,
};

function parseIsoMillis(ts?: string | null): number {
  if (!ts) return 0;
  const parsed = Date.parse(ts);
  return Number.isFinite(parsed) ? parsed : 0;
}

export interface TodoStatusCounts {
  all: number;
  pending: number;
  queued: number;
  running: number;
  completed: number;
  failed: number;
  cancelled: number;
  in_flight: number;
  active: number;
}

export function countTodosByStatus(todos: readonly Pick<TodoItem, "status">[]): TodoStatusCounts {
  const counts: TodoStatusCounts = {
    all: todos.length,
    pending: 0,
    queued: 0,
    running: 0,
    completed: 0,
    failed: 0,
    cancelled: 0,
    in_flight: 0,
    active: 0,
  };
  for (const item of todos) {
    switch (item.status) {
      case "pending":
        counts.pending += 1;
        counts.active += 1;
        break;
      case "queued":
        counts.queued += 1;
        counts.in_flight += 1;
        counts.active += 1;
        break;
      case "running":
        counts.running += 1;
        counts.in_flight += 1;
        counts.active += 1;
        break;
      case "completed":
        counts.completed += 1;
        break;
      case "failed":
        counts.failed += 1;
        break;
      case "cancelled":
        counts.cancelled += 1;
        break;
    }
  }
  return counts;
}

export interface FilterTodosOptions {
  status?: TodoStatusFilter;
  query?: string;
  workspaceId?: string | null;
  includeQueuedInRunning?: boolean;
}

export function filterTodos(
  todos: readonly TodoItem[],
  options: FilterTodosOptions = {}
): TodoItem[] {
  const status = options.status ?? "all";
  const includeQueuedInRunning = options.includeQueuedInRunning ?? true;
  const q = (options.query ?? "").trim().toLowerCase();

  return todos.filter((item) => {
    if (status === "active") {
      if (item.status !== "pending" && item.status !== "queued" && item.status !== "running") return false;
    } else if (status === "running") {
      if (item.status !== "running" && !(includeQueuedInRunning && item.status === "queued")) return false;
    } else if (status !== "all") {
      if (item.status !== status) return false;
    }

    if (options.workspaceId !== undefined) {
      if (options.workspaceId === null) {
        if (item.workspace_id) return false;
      } else if (item.workspace_id !== options.workspaceId) {
        return false;
      }
    }

    if (!q) return true;
    return (
      item.title.toLowerCase().includes(q) ||
      item.description.toLowerCase().includes(q) ||
      (item.source?.toLowerCase().includes(q) ?? false) ||
      item.id.toLowerCase().includes(q) ||
      item.priority.toLowerCase().includes(q) ||
      (item.preferred_provider?.toLowerCase().includes(q) ?? false) ||
      (item.result_summary?.toLowerCase().includes(q) ?? false) ||
      (item.error_message?.toLowerCase().includes(q) ?? false) ||
      (item.last_error?.toLowerCase().includes(q) ?? false) ||
      (item.conversation_id?.toLowerCase().includes(q) ?? false)
    );
  });
}

export function sortTodos(todos: readonly TodoItem[]): TodoItem[] {
  return [...todos].sort((a, b) => {
    const statusDiff = (STATUS_SORT_RANK[a.status] ?? 99) - (STATUS_SORT_RANK[b.status] ?? 99);
    if (statusDiff !== 0) return statusDiff;
    const prioDiff = (TODO_PRIORITY_META[a.priority]?.rank ?? 9) - (TODO_PRIORITY_META[b.priority]?.rank ?? 9);
    if (prioDiff !== 0) return prioDiff;
    const timeDiff = parseIsoMillis(b.updated_at || b.created_at) - parseIsoMillis(a.updated_at || a.created_at);
    if (timeDiff !== 0) return timeDiff;
    return a.id.localeCompare(b.id);
  });
}

export type ParseEventPayloadResult =
  | { ok: true; value: Record<string, unknown> }
  | { ok: false; error: string };

export function parseEventPayloadInput(raw: string): ParseEventPayloadResult {
  const trimmed = raw.trim();
  if (!trimmed) {
    return { ok: true, value: {} };
  }
  try {
    const parsed: unknown = JSON.parse(trimmed);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      return {
        ok: false,
        error: 'Event payload must be a JSON object (e.g. {"key": "value"}).',
      };
    }
    return { ok: true, value: parsed as Record<string, unknown> };
  } catch (err) {
    return {
      ok: false,
      error: err instanceof Error ? err.message : "Invalid JSON payload",
    };
  }
}

export interface FormattedResultPayload {
  hasContent: boolean;
  actionsTaken: string[];
  findings: string[];
  nextSteps: string[];
  extraEntries: Array<[string, unknown]>;
  prettyJson: string;
}

function toStringList(value: unknown): string[] {
  if (!Array.isArray(value)) return [];
  return value
    .map((entry) => {
      if (typeof entry === "string") return entry.trim();
      if (entry === null || entry === undefined) return "";
      try {
        return JSON.stringify(entry);
      } catch {
        return String(entry);
      }
    })
    .filter(Boolean);
}

export function formatResultPayload(payload: Record<string, unknown> | null | undefined): FormattedResultPayload {
  if (!payload || typeof payload !== "object" || Array.isArray(payload)) {
    return {
      hasContent: false,
      actionsTaken: [],
      findings: [],
      nextSteps: [],
      extraEntries: [],
      prettyJson: "",
    };
  }
  const keys = Object.keys(payload);
  if (keys.length === 0) {
    return {
      hasContent: false,
      actionsTaken: [],
      findings: [],
      nextSteps: [],
      extraEntries: [],
      prettyJson: "",
    };
  }

  const actionsTaken = toStringList(payload.actions_taken);
  const findings = toStringList(payload.findings);
  const nextSteps = toStringList(payload.next_steps);
  const highlightedKeys = new Set(["actions_taken", "findings", "next_steps"]);
  const extraEntries: Array<[string, unknown]> = Object.entries(payload).filter(
    ([key]) => !highlightedKeys.has(key)
  );

  let prettyJson = "";
  try {
    prettyJson = JSON.stringify(payload, null, 2);
  } catch {
    prettyJson = String(payload);
  }

  return {
    hasContent: true,
    actionsTaken,
    findings,
    nextSteps,
    extraEntries,
    prettyJson,
  };
}
