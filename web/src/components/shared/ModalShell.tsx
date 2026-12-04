import { useEffect, useRef, type FormEventHandler, type ReactNode } from "react";
import { X } from "lucide-react";

interface ModalShellProps {
  onClose: () => void;
  title: ReactNode;
  subtitle?: ReactNode;
  icon?: ReactNode;
  maxWidthClass?: string;
  onSubmit?: FormEventHandler<HTMLFormElement>;
  children: ReactNode;
  footer?: ReactNode;
}

export function ModalShell({ onClose, title, subtitle, icon, maxWidthClass = "max-w-lg", onSubmit, children, footer }: ModalShellProps) {
  const dialogRef = useRef<HTMLDivElement | null>(null);
  const formRef = useRef<HTMLFormElement | null>(null);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  const hasSubmit = Boolean(onSubmit);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented) return;
      const dialogs = document.querySelectorAll('[role="dialog"][aria-modal="true"]');
      if (dialogs.length > 0 && dialogs[dialogs.length - 1] !== dialogRef.current) return;
      if (document.querySelector('[data-model-selector-open="true"]')) return;

      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        onCloseRef.current();
        return;
      }
      if (hasSubmit && (e.metaKey || e.ctrlKey) && e.key === "Enter" && !e.isComposing) {
        const form = formRef.current;
        const submitBtn = form?.querySelector<HTMLButtonElement>('button[type="submit"]');
        if (!form || submitBtn?.disabled) return;
        e.preventDefault();
        e.stopPropagation();
        if (typeof form.requestSubmit === "function") form.requestSubmit(submitBtn ?? undefined);
        else submitBtn?.click();
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [hasSubmit]);

  const inner = (
    <>
      <div className="mb-4 flex items-center justify-between gap-2">
        <div className="flex min-w-0 items-center gap-2">
          {icon && <span className="flex h-7 w-7 shrink-0 items-center justify-center rounded-lg bg-indigo-500/10 text-indigo-600 dark:bg-indigo-500/20 dark:text-indigo-300">{icon}</span>}
          <div className="min-w-0">
            <h2 className="lk-heading">{title}</h2>
            {subtitle && <p className="truncate font-mono text-[10px] text-zinc-400">{subtitle}</p>}
          </div>
        </div>
        <button type="button" onClick={onClose} className="lk-icon-btn"><X className="h-4 w-4" /></button>
      </div>
      {children}
      {footer && <div className="mt-5 flex justify-end gap-2">{footer}</div>}
    </>
  );

  const panelCls = `lk-card w-full ${maxWidthClass} p-5 shadow-2xl`;
  return (
    <div ref={dialogRef} role="dialog" aria-modal="true" className="fixed inset-0 z-50 flex items-center justify-center bg-zinc-950/50 p-4 backdrop-blur-xs" onClick={onClose}>
      {onSubmit ? (
        <form ref={formRef} onClick={(e) => e.stopPropagation()} onSubmit={onSubmit} className={panelCls}>{inner}</form>
      ) : (
        <div onClick={(e) => e.stopPropagation()} className={panelCls}>{inner}</div>
      )}
    </div>
  );
}
