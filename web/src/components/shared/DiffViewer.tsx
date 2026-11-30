import { useMemo } from "react";
import { computeLineDiff } from "../../utils/diff";

interface DiffViewerProps {
  before: string;
  after: string;
  beforeLabel?: string;
  afterLabel?: string;
}

export function DiffViewer({
  before,
  after,
  beforeLabel = "Base",
  afterLabel = "Proposed",
}: DiffViewerProps) {
  const lines = useMemo(() => computeLineDiff(before, after), [before, after]);

  const stats = useMemo(() => {
    let added = 0;
    let removed = 0;
    for (const l of lines) {
      if (l.kind === "added") added++;
      if (l.kind === "removed") removed++;
    }
    return { added, removed };
  }, [lines]);

  return (
    <div className="overflow-hidden rounded-lg border border-slate-200 bg-white dark:border-slate-800 dark:bg-slate-950">
      <div className="flex items-center justify-between border-b border-slate-200 bg-slate-50 px-3 py-1.5 text-[11px] dark:border-slate-800 dark:bg-slate-900">
        <span className="font-mono text-slate-600 dark:text-slate-300">
          {beforeLabel} → {afterLabel}
        </span>
        <div className="flex items-center gap-2 font-mono">
          <span className="text-emerald-600 dark:text-emerald-400">+{stats.added}</span>
          <span className="text-rose-600 dark:text-rose-400">-{stats.removed}</span>
        </div>
      </div>
      <div className="max-h-72 overflow-auto font-mono text-[11px] leading-5">
        {lines.map((line, idx) => (
          <div
            key={idx}
            className={`flex px-2 ${
              line.kind === "added"
                ? "bg-emerald-500/12 text-emerald-800 dark:text-emerald-200"
                : line.kind === "removed"
                ? "bg-rose-500/12 text-rose-800 dark:text-rose-200"
                : "text-slate-700 dark:text-slate-300"
            }`}
          >
            <span className="w-8 shrink-0 select-none pr-2 text-right text-slate-400">
              {line.oldLine ?? ""}
            </span>
            <span className="w-8 shrink-0 select-none pr-2 text-right text-slate-400">
              {line.newLine ?? ""}
            </span>
            <span className="w-4 shrink-0 select-none font-bold">
              {line.kind === "added" ? "+" : line.kind === "removed" ? "-" : " "}
            </span>
            <span className="whitespace-pre-wrap break-all">{line.text || " "}</span>
          </div>
        ))}
      </div>
    </div>
  );
}
