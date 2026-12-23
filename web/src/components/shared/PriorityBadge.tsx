import { X } from "lucide-react";
import { useI18n } from "../../i18n";
import type { PriorityLevel, TaskMetadata, TaskNode } from "../../types";
import {
  PRIORITY_LEVELS,
  PRIORITY_META,
  resolveTaskPriorityLevel,
  weightToPriorityLevel,
} from "../../utils/taskPriority";

export interface PriorityBadgeProps {
  level?: PriorityLevel | null;
  priority?: number | null;
  task?: (Pick<TaskNode, "priority"> & { metadata?: TaskMetadata | null }) | null;
  showLabel?: boolean;
  compact?: boolean;
  className?: string;
}

export function PriorityBadge({
  level,
  priority,
  task,
  showLabel = false,
  compact = false,
  className = "",
}: PriorityBadgeProps) {
  const { locale, priorityLabel } = useI18n();
  const resolved: PriorityLevel =
    level ?? (task ? resolveTaskPriorityLevel(task) : weightToPriorityLevel(priority));
  const meta = PRIORITY_META[resolved] ?? PRIORITY_META.P3;
  const label = priorityLabel(resolved, false);
  const tooltip = `${resolved} · ${label} (${locale === "zh" ? meta.descriptionZh : meta.descriptionEn})`;

  return (
    <span
      title={tooltip}
      data-priority-level={resolved}
      className={`inline-flex shrink-0 items-center gap-1 rounded-md border font-mono font-semibold leading-none whitespace-nowrap ${
        compact ? "px-1.5 py-0.5 text-[10px]" : "px-2 py-0.5 text-[11px]"
      } ${meta.badgeClass} ${className}`}
    >
      <span className={`h-1.5 w-1.5 shrink-0 rounded-full ${meta.dotClass}`} />
      <span>{resolved}</span>
      {showLabel && <span className="font-sans font-medium">{label}</span>}
    </span>
  );
}

export interface PrioritySelectorProps {
  value: PriorityLevel;
  onChange: (level: PriorityLevel) => void;
  disabled?: boolean;
  size?: "sm" | "md";
  showLabels?: boolean;
  ariaLabel?: string;
  className?: string;
}

export function PrioritySelector({
  value,
  onChange,
  disabled = false,
  size = "sm",
  showLabels = true,
  ariaLabel,
  className = "",
}: PrioritySelectorProps) {
  const { t, locale, priorityLabel } = useI18n();

  return (
    <div
      role="group"
      aria-label={ariaLabel ?? t("任务优先级", "Task Priority")}
      className={`grid grid-cols-4 gap-1 rounded-lg border border-zinc-200/80 bg-zinc-100/75 p-0.5 dark:border-zinc-800 dark:bg-zinc-950/70 ${className}`}
    >
      {PRIORITY_LEVELS.map((level) => {
        const meta = PRIORITY_META[level];
        const active = value === level;
        const text = priorityLabel(level, false);
        return (
          <button
            key={level}
            type="button"
            disabled={disabled}
            aria-pressed={active}
            title={`${level} · ${text} (${locale === "zh" ? meta.descriptionZh : meta.descriptionEn})`}
            onClick={() => onChange(level)}
            className={`inline-flex items-center justify-center gap-1 rounded-md border transition disabled:opacity-45 ${
              size === "sm" ? "px-1.5 py-1 text-[11px]" : "px-2 py-1.5 text-xs"
            } ${
              active
                ? `${meta.activeButtonClass} font-semibold`
                : "border-transparent text-zinc-500 hover:bg-white/70 hover:text-zinc-800 dark:text-zinc-400 dark:hover:bg-zinc-800/80 dark:hover:text-zinc-100"
            }`}
          >
            <span className={`h-1.5 w-1.5 shrink-0 rounded-full ${meta.dotClass}`} />
            <span className="font-mono font-semibold">{level}</span>
            {showLabels && <span className="truncate font-sans font-medium">{text}</span>}
          </button>
        );
      })}
    </div>
  );
}

export interface PriorityFilterPillsProps {
  selected: readonly PriorityLevel[];
  onChange: (next: PriorityLevel[]) => void;
  counts?: Partial<Record<PriorityLevel, number>>;
  compact?: boolean;
  className?: string;
}

export function PriorityFilterPills({
  selected,
  onChange,
  counts,
  compact = false,
  className = "",
}: PriorityFilterPillsProps) {
  const { t, priorityLabel } = useI18n();

  const toggle = (level: PriorityLevel) => {
    if (selected.includes(level)) {
      onChange(selected.filter((item) => item !== level));
    } else {
      onChange([...selected, level]);
    }
  };

  return (
    <div
      role="group"
      aria-label={t("按优先级筛选", "Filter by priority")}
      className={`inline-flex flex-wrap items-center gap-1 ${className}`}
    >
      {PRIORITY_LEVELS.map((level) => {
        const meta = PRIORITY_META[level];
        const active = selected.includes(level);
        const count = counts?.[level];
        return (
          <button
            key={level}
            type="button"
            aria-pressed={active}
            title={`${t("筛选", "Filter")} ${level} · ${priorityLabel(level, false)}`}
            onClick={() => toggle(level)}
            className={`inline-flex items-center gap-1 rounded-md border font-mono transition ${
              compact ? "px-1.5 py-0.5 text-[10px]" : "px-2 py-0.5 text-[11px]"
            } ${
              active
                ? `${meta.filterActiveClass} font-semibold shadow-2xs`
                : "border-zinc-200/80 bg-white/80 font-medium text-zinc-500 hover:border-zinc-300 hover:text-zinc-800 dark:border-zinc-800 dark:bg-zinc-900/70 dark:text-zinc-400 dark:hover:border-zinc-700 dark:hover:text-zinc-200"
            }`}
          >
            <span className={`h-1.5 w-1.5 shrink-0 rounded-full ${meta.dotClass}`} />
            <span>{level}</span>
            {typeof count === "number" && (
              <span className="opacity-70">{count}</span>
            )}
          </button>
        );
      })}
      {selected.length > 0 && (
        <button
          type="button"
          onClick={() => onChange([])}
          title={t("清空优先级筛选", "Clear priority filter")}
          aria-label={t("清空优先级筛选", "Clear priority filter")}
          className="inline-flex h-5 w-5 items-center justify-center rounded-md text-zinc-400 transition hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
        >
          <X className="h-3 w-3" />
        </button>
      )}
    </div>
  );
}
