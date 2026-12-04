import { lazy, Suspense, useEffect, useState } from "react";
import { CheckCircle2, Info, X, XCircle } from "lucide-react";
import { BoardAndDagWorkbench } from "./components/BoardAndDag/BoardAndDagWorkbench";
import { Header } from "./components/Layout/Header";
import { LazyFallback } from "./components/shared/ui";
import type { CommandPaletteMode } from "./components/shared/CommandPalette";
import { useI18n } from "./i18n";
import { useLokiroStore } from "./state/useLokiroStore";
import { isEditableElement, resolveTabForDigitShortcut } from "./utils/keyboardNav";

const RunConfirmModal = lazy(() => import("./components/BoardAndDag/RunConfirmModal").then((m) => ({ default: m.RunConfirmModal })));
const WorkspaceSessionsView = lazy(() => import("./components/Sessions/WorkspaceSessionsView").then((m) => ({ default: m.WorkspaceSessionsView })));
const DashboardView = lazy(() => import("./components/Dashboard/DashboardView").then((m) => ({ default: m.DashboardView })));
const MasterContextView = lazy(() => import("./components/Context/MasterContextView").then((m) => ({ default: m.MasterContextView })));
const DiscussionView = lazy(() => import("./components/Discussion/DiscussionView").then((m) => ({ default: m.DiscussionView })));
const ApprovalsView = lazy(() => import("./components/Approvals/ApprovalsView").then((m) => ({ default: m.ApprovalsView })));
const ConnectorsView = lazy(() => import("./components/Connectors/ConnectorsView").then((m) => ({ default: m.ConnectorsView })));
const TimelineReplayView = lazy(() => import("./components/Replay/TimelineReplayView").then((m) => ({ default: m.TimelineReplayView })));
const CommandPalette = lazy(() => import("./components/shared/CommandPalette").then((m) => ({ default: m.CommandPalette })));

export default function App() {
  const store = useLokiroStore();
  const { t } = useI18n();
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [paletteMode, setPaletteMode] = useState<CommandPaletteMode>("commands");

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.isComposing) return;

      if ((e.metaKey || e.ctrlKey) && !e.altKey && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setPaletteOpen((prev) => {
          if (prev && paletteMode === "commands") return false;
          setPaletteMode("commands");
          return true;
        });
        return;
      }

      if (isEditableElement(e.target)) return;

      if (e.altKey && !e.ctrlKey && !e.metaKey) {
        const digit = /^[1-8]$/.test(e.key) ? Number(e.key) : /^Digit[1-8]$/.test(e.code) ? Number(e.code.slice(5)) : null;
        if (digit !== null && !document.querySelector('[role="dialog"]')) {
          const targetTab = resolveTabForDigitShortcut(digit);
          if (targetTab) {
            e.preventDefault();
            store.setActiveTab(targetTab);
          }
        }
        return;
      }

      if (e.key === "?" && !e.ctrlKey && !e.metaKey && !e.altKey) {
        if (!paletteOpen && document.querySelector('[role="dialog"]')) return;
        e.preventDefault();
        setPaletteOpen((prev) => {
          if (prev && paletteMode === "shortcuts") return false;
          setPaletteMode("shortcuts");
          return true;
        });
      }
    };

    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [paletteMode, paletteOpen, store]);

  const toastTone =
    store.toast?.kind === "error"
      ? "border-rose-200 text-rose-700 dark:border-rose-500/30 dark:text-rose-300"
      : store.toast?.kind === "success"
        ? "border-emerald-200 text-emerald-700 dark:border-emerald-500/30 dark:text-emerald-300"
        : "border-zinc-200 text-zinc-700 dark:border-zinc-800 dark:text-zinc-200";

  return (
    <div className="flex h-screen w-screen flex-col overflow-hidden bg-zinc-50 text-zinc-900 dark:bg-zinc-950 dark:text-zinc-100">
      <Header store={store} />

      <main className="relative flex-1 overflow-hidden">
        {store.activeTab === "board" ? (
          <BoardAndDagWorkbench store={store} />
        ) : (
          <Suspense fallback={<LazyFallback label={t("加载视图中...", "Loading view...")} />}>
            {store.activeTab === "sessions" && <WorkspaceSessionsView store={store} />}
            {store.activeTab === "dashboard" && <DashboardView store={store} />}
            {store.activeTab === "context" && <MasterContextView store={store} />}
            {store.activeTab === "discussions" && <DiscussionView store={store} />}
            {store.activeTab === "approvals" && <ApprovalsView store={store} />}
            {store.activeTab === "connectors" && <ConnectorsView store={store} />}
            {store.activeTab === "replay" && <TimelineReplayView store={store} />}
          </Suspense>
        )}

        {store.toast && (
          <div
            role="status"
            onMouseEnter={() => store.setToastPaused(true)}
            onMouseLeave={() => store.setToastPaused(false)}
            className={`fixed left-1/2 top-15 z-50 flex max-w-[calc(100vw-2rem)] -translate-x-1/2 items-center gap-2 rounded-xl border bg-white/95 px-3.5 py-2 text-xs font-medium shadow-lg backdrop-blur-md transition dark:bg-zinc-900/95 sm:max-w-lg ${toastTone}`}
          >
            {store.toast.kind === "error" ? (
              <XCircle className="h-3.5 w-3.5 shrink-0 text-rose-500" />
            ) : store.toast.kind === "success" ? (
              <CheckCircle2 className="h-3.5 w-3.5 shrink-0 text-emerald-500" />
            ) : (
              <Info className="h-3.5 w-3.5 shrink-0 text-indigo-500" />
            )}
            <span className="min-w-0 flex-1">{store.toast.text}</span>
            {store.toast.action && (
              <button
                type="button"
                onClick={() => {
                  const action = store.toast?.action;
                  store.dismissToast();
                  action?.onClick();
                }}
                className="shrink-0 rounded-md bg-indigo-600 px-2 py-0.5 text-[11px] font-medium text-white transition hover:bg-indigo-500"
              >
                {store.toast.action.label}
              </button>
            )}
            <button
              type="button"
              onClick={store.dismissToast}
              aria-label={t("关闭通知", "Dismiss notification")}
              title={t("关闭", "Dismiss")}
              className="shrink-0 rounded-md p-0.5 text-zinc-400 transition hover:bg-black/5 hover:text-zinc-700 dark:hover:bg-white/10 dark:hover:text-zinc-200"
            >
              <X className="h-3.5 w-3.5" />
            </button>
          </div>
        )}
      </main>

      {paletteOpen && (
        <Suspense fallback={null}>
          <CommandPalette open={paletteOpen} mode={paletteMode} onModeChange={setPaletteMode} onClose={() => setPaletteOpen(false)} store={store} />
        </Suspense>
      )}

      {store.compileModalEntryIds && (
        <Suspense fallback={null}>
          <RunConfirmModal store={store} entryTaskIds={store.compileModalEntryIds} onClose={() => store.setCompileModalEntryIds(null)} />
        </Suspense>
      )}
    </div>
  );
}
