import type { ReactNode } from "react";
import { Loader2 } from "lucide-react";

export function LazyFallback({ label }: { label?: string }) {
  return (
    <div className="flex h-full w-full items-center justify-center gap-2 p-8 text-xs text-zinc-500">
      <Loader2 className="h-4 w-4 animate-spin text-indigo-500" />
      {label && <span>{label}</span>}
    </div>
  );
}

export function EmptyState({
  icon,
  title,
  description,
  action,
  className = "",
}: {
  icon?: ReactNode;
  title: ReactNode;
  description?: ReactNode;
  action?: ReactNode;
  className?: string;
}) {
  return (
    <div className={`flex flex-col items-center justify-center rounded-2xl border border-dashed border-zinc-200/90 px-6 py-10 text-center dark:border-zinc-800 ${className}`}>
      {icon && <div className="mb-2 text-zinc-400">{icon}</div>}
      <div className="text-xs font-medium text-zinc-700 dark:text-zinc-300">{title}</div>
      {description && <div className="mt-1 max-w-md text-[11px] text-zinc-500 dark:text-zinc-400">{description}</div>}
      {action && <div className="mt-3">{action}</div>}
    </div>
  );
}

export function Field({
  label,
  hint,
  children,
  className = "",
}: {
  label: ReactNode;
  hint?: ReactNode;
  children: ReactNode;
  className?: string;
}) {
  return (
    <div className={className}>
      <label className="lk-label">
        {label}
        {hint && <span className="ml-1.5 font-normal text-zinc-400">{hint}</span>}
      </label>
      {children}
    </div>
  );
}

export function StatTile({
  label,
  value,
  sub,
  tone = "zinc",
}: {
  label: ReactNode;
  value: ReactNode;
  sub?: ReactNode;
  tone?: "zinc" | "indigo" | "emerald" | "amber" | "rose";
}) {
  const accent =
    tone === "indigo"
      ? "text-indigo-600 dark:text-indigo-400"
      : tone === "emerald"
        ? "text-emerald-600 dark:text-emerald-400"
        : tone === "amber"
          ? "text-amber-600 dark:text-amber-400"
          : tone === "rose"
            ? "text-rose-600 dark:text-rose-400"
            : "text-zinc-900 dark:text-zinc-100";
  return (
    <div className="lk-subcard px-3 py-2">
      <div className="text-[10px] font-medium uppercase tracking-wide text-zinc-500">{label}</div>
      <div className={`mt-0.5 text-base font-semibold ${accent}`}>{value}</div>
      {sub && <div className="mt-0.5 text-[10px] text-zinc-500">{sub}</div>}
    </div>
  );
}
