import type { FormEventHandler, ReactNode } from "react";
import { X } from "lucide-react";

interface ModalShellProps { onClose: () => void; title: ReactNode; subtitle?: ReactNode; icon?: ReactNode; maxWidthClass?: string; onSubmit?: FormEventHandler<HTMLFormElement>; children: ReactNode; footer?: ReactNode; }

export function ModalShell({ onClose, title, subtitle, icon, maxWidthClass = "max-w-lg", onSubmit, children, footer }: ModalShellProps) {
  const inner = (
    <>
      <div className="mb-4 flex items-center justify-between gap-2">
        <div className="flex items-center gap-2">
          {icon && <span className="flex h-7 w-7 items-center justify-center rounded-lg bg-indigo-500/10 text-indigo-600 dark:bg-indigo-500/20 dark:text-indigo-300">{icon}</span>}
          <div>
            <h2 className="text-sm font-semibold text-zinc-900 dark:text-zinc-100">{title}</h2>
            {subtitle && <p className="font-mono text-[10px] text-zinc-400">{subtitle}</p>}
          </div>
        </div>
        <button type="button" onClick={onClose} className="rounded-lg p-1 text-zinc-400 transition hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"><X className="h-4 w-4" /></button>
      </div>
      {children}
      {footer && <div className="mt-5 flex justify-end gap-2">{footer}</div>}
    </>
  );
  const panelCls = `w-full ${maxWidthClass} rounded-2xl border border-zinc-200 bg-white p-5 shadow-2xl dark:border-zinc-800 dark:bg-zinc-900`;
  return (
    <div role="dialog" aria-modal="true" className="fixed inset-0 z-50 flex items-center justify-center bg-zinc-950/50 p-4 backdrop-blur-xs" onClick={onClose}>
      {onSubmit ? (
        <form onClick={(e) => e.stopPropagation()} onSubmit={onSubmit} className={panelCls}>{inner}</form>
      ) : (
        <div onClick={(e) => e.stopPropagation()} className={panelCls}>{inner}</div>
      )}
    </div>
  );
}
