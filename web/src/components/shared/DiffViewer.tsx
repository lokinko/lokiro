import { useMemo } from "react";
import { useI18n } from "../../i18n";
import { computeLineDiff } from "../../utils/diff";

interface DiffViewerProps { before: string; after: string; beforeLabel?: string; afterLabel?: string; }

export function DiffViewer({ before, after, beforeLabel, afterLabel }: DiffViewerProps) {
  const { t } = useI18n();
  const resolvedBefore = beforeLabel ?? t("基准", "Base");
  const resolvedAfter = afterLabel ?? t("提案", "Proposed");
  const lines = useMemo(() => computeLineDiff(before, after), [before, after]);

  const stats = useMemo(() => {
    let added = 0;
    let removed = 0;
    for (const l of lines) { if (l.kind === "added") added++; if (l.kind === "removed") removed++; }
    return { added, removed };
  }, [lines]);

  return (
    <div className="overflow-hidden rounded-xl border border-zinc-200 bg-white dark:border-zinc-800 dark:bg-zinc-950">
      <div className="flex items-center justify-between border-b border-zinc-200 bg-zinc-50 px-3 py-1.5 text-[11px] dark:border-zinc-800 dark:bg-zinc-900">
        <span className="font-mono lk-tx-sub">{resolvedBefore} → {resolvedAfter}</span>
        <div className="flex items-center gap-2 lk-mono-xs"><span className="text-emerald-600 dark:text-emerald-400">+{stats.added}</span> <span className="text-rose-600 dark:text-rose-400">-{stats.removed}</span></div>
      </div>
      <div className="max-h-72 overflow-auto lk-mono-xs leading-5">
        {lines.map((line, idx) => (
          <div key={idx} className={`flex px-2.5 ${ line.kind === "added" ? "bg-emerald-500/10 text-emerald-800 dark:text-emerald-200" : line.kind === "removed" ? "bg-rose-500/10 text-rose-800 dark:text-rose-200" : "text-zinc-600 dark:text-zinc-400" }`}>
            <span className="w-7 shrink-0 select-none pr-2 text-right text-zinc-400">{line.oldLine ?? ""}</span> <span className="w-7 shrink-0 select-none pr-2 text-right text-zinc-400">{line.newLine ?? ""}</span>
            <span className="w-4 shrink-0 select-none font-semibold">{line.kind === "added" ? "+" : line.kind === "removed" ? "-" : " "}</span> <span className="whitespace-pre-wrap break-all">{line.text || " "}</span>
          </div>
        ))}
      </div>
    </div>
  );
}
