import type { PriorityLevel, TaskMetadata, TaskNode } from "../types";

export const PRIORITY_LEVELS: readonly PriorityLevel[] = ["P0", "P1", "P2", "P3"] as const;

export const DEFAULT_UI_PRIORITY_LEVEL: PriorityLevel = "P2";

export const PRIORITY_WEIGHTS: Record<PriorityLevel, number> = {
  P0: 100,
  P1: 70,
  P2: 40,
  P3: 10,
};

export interface PriorityLevelMeta {
  level: PriorityLevel;
  weight: number;
  rank: number;
  zh: string;
  en: string;
  descriptionZh: string;
  descriptionEn: string;
  badgeClass: string;
  dotClass: string;
  activeButtonClass: string;
  filterActiveClass: string;
}

export const PRIORITY_META: Record<PriorityLevel, PriorityLevelMeta> = {
  P0: {
    level: "P0",
    weight: 100,
    rank: 0,
    zh: "紧急",
    en: "Urgent",
    descriptionZh: "最高优先级，立即优先调度执行",
    descriptionEn: "Critical priority, scheduled first immediately",
    badgeClass:
      "border-rose-300/75 bg-rose-500/12 text-rose-700 dark:border-rose-500/40 dark:bg-rose-500/15 dark:text-rose-300",
    dotClass: "bg-rose-500",
    activeButtonClass:
      "border-rose-500/70 bg-rose-500/15 text-rose-700 shadow-2xs dark:border-rose-400/70 dark:bg-rose-500/25 dark:text-rose-200",
    filterActiveClass:
      "border-rose-400/80 bg-rose-500/15 text-rose-700 dark:border-rose-500/50 dark:bg-rose-500/20 dark:text-rose-200",
  },
  P1: {
    level: "P1",
    weight: 70,
    rank: 1,
    zh: "高",
    en: "High",
    descriptionZh: "高优先级，在 P0 之后优先处理",
    descriptionEn: "High priority, executed ahead of normal work",
    badgeClass:
      "border-amber-300/80 bg-amber-500/12 text-amber-800 dark:border-amber-500/40 dark:bg-amber-500/15 dark:text-amber-300",
    dotClass: "bg-amber-500",
    activeButtonClass:
      "border-amber-500/70 bg-amber-500/15 text-amber-800 shadow-2xs dark:border-amber-400/70 dark:bg-amber-500/25 dark:text-amber-200",
    filterActiveClass:
      "border-amber-400/80 bg-amber-500/15 text-amber-800 dark:border-amber-500/50 dark:bg-amber-500/20 dark:text-amber-200",
  },
  P2: {
    level: "P2",
    weight: 40,
    rank: 2,
    zh: "中",
    en: "Medium",
    descriptionZh: "标准默认优先级",
    descriptionEn: "Standard default priority",
    badgeClass:
      "border-sky-300/75 bg-sky-500/12 text-sky-700 dark:border-sky-500/40 dark:bg-sky-500/15 dark:text-sky-300",
    dotClass: "bg-sky-500",
    activeButtonClass:
      "border-sky-500/70 bg-sky-500/15 text-sky-700 shadow-2xs dark:border-sky-400/70 dark:bg-sky-500/25 dark:text-sky-200",
    filterActiveClass:
      "border-sky-400/80 bg-sky-500/15 text-sky-700 dark:border-sky-500/50 dark:bg-sky-500/20 dark:text-sky-200",
  },
  P3: {
    level: "P3",
    weight: 10,
    rank: 3,
    zh: "低",
    en: "Low",
    descriptionZh: "低优先级 / 常规延后项（兼容历史权重 < 30）",
    descriptionEn: "Low priority / deferred work (legacy weight < 30)",
    badgeClass:
      "border-zinc-300/75 bg-zinc-100 text-zinc-600 dark:border-zinc-700 dark:bg-zinc-800/80 dark:text-zinc-400",
    dotClass: "bg-zinc-400",
    activeButtonClass:
      "border-zinc-400 bg-zinc-200/80 text-zinc-900 shadow-2xs dark:border-zinc-600 dark:bg-zinc-800 dark:text-zinc-100",
    filterActiveClass:
      "border-zinc-400/80 bg-zinc-200/75 text-zinc-800 dark:border-zinc-600 dark:bg-zinc-800 dark:text-zinc-200",
  },
};

export function isPriorityLevel(value: unknown): value is PriorityLevel {
  return value === "P0" || value === "P1" || value === "P2" || value === "P3";
}

export function parsePriorityLevel(value: unknown): PriorityLevel | null {
  if (typeof value !== "string") return null;
  const normalized = value.trim().toUpperCase();
  return isPriorityLevel(normalized) ? normalized : null;
}

/**
 * Canonical weight mapping (higher weight executes first):
 * P0 = 100, P1 = 70, P2 = 40, P3 = 10.
 */
export function priorityLevelToWeight(level: PriorityLevel): number {
  return PRIORITY_WEIGHTS[level] ?? PRIORITY_WEIGHTS.P3;
}

/**
 * Maps any integer TaskNode.priority into canonical P0..P3 buckets:
 * >= 90 -> P0, 60..=89 -> P1, 30..=59 -> P2, < 30 (incl. legacy 0) -> P3.
 */
export function weightToPriorityLevel(priority?: number | null): PriorityLevel {
  const numeric = Number(priority);
  if (!Number.isFinite(numeric)) return "P3";
  if (numeric >= 90) return "P0";
  if (numeric >= 60) return "P1";
  if (numeric >= 30) return "P2";
  return "P3";
}

export type PriorityResolvableTask = Pick<TaskNode, "priority"> & {
  metadata?: TaskMetadata | null;
};

/**
 * Resolves a task's canonical priority tier. Respects explicit `metadata.priority_level`
 * when present, falling back to `weightToPriorityLevel(task.priority)`.
 */
export function resolveTaskPriorityLevel(task?: PriorityResolvableTask | null): PriorityLevel {
  if (!task) return "P3";
  const explicit = parsePriorityLevel(task.metadata?.priority_level);
  if (explicit) return explicit;
  return weightToPriorityLevel(task.priority);
}

export function getPriorityMeta(level: PriorityLevel): PriorityLevelMeta {
  return PRIORITY_META[level] ?? PRIORITY_META.P3;
}

export function getPriorityLabel(level: PriorityLevel, locale: "zh" | "en" = "zh"): string {
  const meta = getPriorityMeta(level);
  return locale === "zh" ? meta.zh : meta.en;
}

export function formatPriorityDisplay(level: PriorityLevel, locale: "zh" | "en" = "zh"): string {
  return `${level} · ${getPriorityLabel(level, locale)}`;
}

export type PrioritySortableTask = PriorityResolvableTask & {
  id?: string;
  title?: string;
  created_at?: string;
};

/**
 * Strict P0 -> P1 -> P2 -> P3 descending priority comparator, breaking ties within
 * the same tier by numeric priority DESC, then `created_at` ASC, `title` ASC, `id` ASC.
 */
export function compareTasksByPriority(a: PrioritySortableTask, b: PrioritySortableTask): number {
  const tierDiff =
    PRIORITY_META[resolveTaskPriorityLevel(a)].rank -
    PRIORITY_META[resolveTaskPriorityLevel(b)].rank;
  if (tierDiff !== 0) return tierDiff;

  const weightA = Number.isFinite(Number(a.priority)) ? Number(a.priority) : 0;
  const weightB = Number.isFinite(Number(b.priority)) ? Number(b.priority) : 0;
  if (weightB !== weightA) return weightB - weightA;

  if (a.created_at && b.created_at && a.created_at !== b.created_at) {
    return a.created_at.localeCompare(b.created_at);
  }
  if (a.title && b.title && a.title !== b.title) {
    return a.title.localeCompare(b.title);
  }
  if (a.id && b.id && a.id !== b.id) {
    return a.id.localeCompare(b.id);
  }
  return 0;
}

export function matchesPriorityFilter(
  task: PriorityResolvableTask,
  selectedLevels?: ReadonlySet<PriorityLevel> | readonly PriorityLevel[] | null
): boolean {
  if (!selectedLevels) return true;
  if (Array.isArray(selectedLevels)) {
    if (selectedLevels.length === 0) return true;
    return selectedLevels.includes(resolveTaskPriorityLevel(task));
  }
  const set = selectedLevels as ReadonlySet<PriorityLevel>;
  if (set.size === 0) return true;
  return set.has(resolveTaskPriorityLevel(task));
}
