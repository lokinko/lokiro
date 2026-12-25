import { lazy, Suspense, useEffect, useState, type ComponentType } from "react";
import { CheckCircle2, Info, X, XCircle } from "lucide-react";
import { BoardAndDagWorkbench } from "./components/BoardAndDag/BoardAndDagWorkbench";
import { Header } from "./components/Layout/Header";
import type { CommandPaletteMode } from "./components/shared/CommandPalette";
import { LazyFallback } from "./components/shared/ui";
import { useI18n } from "./i18n";
import { useLokiroStore, type LokiroStore } from "./state/useLokiroStore";
import type { ConsoleTab } from "./types";
import { isEditableElement, resolveTabForDigitShortcut } from "./utils/keyboardNav";

const RunConfirmModal = lazy(() => import("./components/BoardAndDag/RunConfirmModal").then((m) => ({ default: m.RunConfirmModal })));
const CommandPalette = lazy(() => import("./components/shared/CommandPalette").then((m) => ({ default: m.CommandPalette })));

const LAZY_TAB_VIEWS: Record<Exclude<ConsoleTab, "board">, ComponentType<{ store: LokiroStore }>> = {
  todos: lazy(() => import("./components/Todos/TodoListView").then((m) => ({ default: m.TodoListView }))),
  dashboard: lazy(() => import("./components/Dashboard/DashboardView").then((m) => ({ default: m.DashboardView }))),
  context: lazy(() => import("./components/Context/MasterContextView").then((m) => ({ default: m.MasterContextView }))),
  discussions: lazy(() => import("./components/Discussion/DiscussionView").then((m) => ({ default: m.DiscussionView }))),
  approvals: lazy(() => import("./components/Approvals/ApprovalsView").then((m) => ({ default: m.ApprovalsView }))),
  connectors: lazy(() => import("./components/Connectors/ConnectorsView").then((m) => ({ default: m.ConnectorsView }))),
  replay: lazy(() => import("./components/Replay/TimelineReplayView").then((m) => ({ default: m.TimelineReplayView }))),
};

const TOAST_META = {
  error: ["border-rose-200 text-rose-700 dark:border-rose-500/30 dark:text-rose-300", XCircle, "text-rose-500"],
  success: ["border-emerald-200 text-emerald-700 dark:border-emerald-500/30 dark:text-emerald-300", CheckCircle2, "text-emerald-500"],
  info: ["border-zinc-200 text-zinc-700 dark:border-zinc-800 dark:text-zinc-200", Info, "text-indigo-500"],
} as const;

export default function App() {
  const store = useLokiroStore();
  const { t } = useI18n();
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [paletteMode, setPaletteMode] = useState<CommandPaletteMode>("commands");

  useEffect(() => {
    const togglePalette = (target: CommandPaletteMode) =>
      setPaletteOpen((prev) => { if (prev && paletteMode === target) return false; setPaletteMode(target); return true; });

    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.isComposing) return;
      if ((e.metaKey || e.ctrlKey) && !e.altKey && e.key.toLowerCase() === "k") { e.preventDefault(); togglePalette("commands"); return; }
      if (isEditableElement(e.target)) return;
      if (e.altKey && !e.ctrlKey && !e.metaKey) {
        const digit = /^[1-8]$/.test(e.key) ? Number(e.key) : /^Digit[1-8]$/.test(e.code) ? Number(e.code.slice(5)) : null;
        const tab = digit !== null && !document.querySelector('[role="dialog"]') ? resolveTabForDigitShortcut(digit) : null;
        if (tab) { e.preventDefault(); store.setActiveTab(tab); }
        return;
      }
      if (e.key === "?" && !e.ctrlKey && !e.metaKey && !e.altKey && (paletteOpen || !document.querySelector('[role="dialog"]'))) {
        e.preventDefault(); togglePalette("shortcuts");
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [paletteMode, paletteOpen, store]);

  const ActiveLazyView = store.activeTab === "board" ? null : LAZY_TAB_VIEWS[store.activeTab];
  const toastCfg = store.toast ? TOAST_META[store.toast.kind] : null;
  const ToastIcon = toastCfg?.[1];

  return (
    <div className="flex h-screen w-screen flex-col overflow-hidden bg-zinc-50 text-zinc-900 dark:bg-zinc-950 dark:text-zinc-100">
      <Header store={store} />

      <main className="relative flex-1 overflow-hidden">
        {ActiveLazyView ? (
          <Suspense fallback={<LazyFallback label={t("加载视图中...", "Loading view...")} />}><ActiveLazyView store={store} /></Suspense>
        ) : <BoardAndDagWorkbench store={store} />}

        {store.toast && toastCfg && ToastIcon && (
          <div
            role="status" onMouseEnter={() => store.setToastPaused(true)} onMouseLeave={() => store.setToastPaused(false)}
            className={`lk-panel fixed left-1/2 top-15 z-50 flex max-w-[calc(100vw-2rem)] -translate-x-1/2 items-center gap-2 bg-white px-3.5 py-2 text-xs font-medium shadow-lg backdrop-blur-md transition dark:bg-zinc-900 sm:max-w-lg ${toastCfg[0]}`}
          >
            <ToastIcon className={`lk-ico ${toastCfg[2]}`} />
            <span className="min-w-0 flex-1">{store.toast.text}</span>
            {store.toast.action && (
              <button type="button" onClick={() => { const act = store.toast?.action; store.dismissToast(); act?.onClick(); }} className="lk-btn-primary shrink-0 rounded-md px-2 py-0.5 text-[11px]">
                {store.toast.action.label}
              </button>
            )}
            <button type="button" onClick={store.dismissToast} aria-label={t("关闭通知", "Dismiss notification")} title={t("关闭", "Dismiss")} className="lk-icon-btn h-5 w-5 shrink-0"><X className="h-3.5 w-3.5" /></button>
          </div>
        )}
      </main>

      {paletteOpen && <Suspense fallback={null}><CommandPalette open={paletteOpen} mode={paletteMode} onModeChange={setPaletteMode} onClose={() => setPaletteOpen(false)} store={store} /></Suspense>}
      {store.compileModalEntryIds && <Suspense fallback={null}><RunConfirmModal store={store} entryTaskIds={store.compileModalEntryIds} onClose={() => store.setCompileModalEntryIds(null)} /></Suspense>}
    </div>
  );
}
