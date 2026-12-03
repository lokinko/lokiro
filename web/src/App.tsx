import { useEffect, useState } from "react";
import { CheckCircle2, Info, X, XCircle } from "lucide-react";
import { BoardAndDagWorkbench } from "./components/BoardAndDag/BoardAndDagWorkbench";
import { RunConfirmModal } from "./components/BoardAndDag/RunConfirmModal";
import { WorkspaceSessionsView } from "./components/Sessions/WorkspaceSessionsView";
import { DashboardView } from "./components/Dashboard/DashboardView";
import { Header } from "./components/Layout/Header";
import { MasterContextView } from "./components/Context/MasterContextView";
import { DiscussionView } from "./components/Discussion/DiscussionView";
import { ApprovalsView } from "./components/Approvals/ApprovalsView";
import { ConnectorsView } from "./components/Connectors/ConnectorsView";
import { TimelineReplayView } from "./components/Replay/TimelineReplayView";
import { CommandPalette, type CommandPaletteMode } from "./components/shared/CommandPalette";
import { useI18n } from "./i18n";
import { useLokiroStore } from "./state/useLokiroStore";
import { isEditableElement, resolveTabForDigitShortcut } from "./utils/keyboardNav";

export default function App() {
  const store = useLokiroStore();
  const { t } = useI18n();
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [paletteMode, setPaletteMode] = useState<CommandPaletteMode>("commands");

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.isComposing) return;

      // Cmd/Ctrl+K toggles global Command Palette from anywhere
      if ((e.metaKey || e.ctrlKey) && !e.altKey && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setPaletteOpen((prev) => {
          if (prev && paletteMode === "commands") return false;
          setPaletteMode("commands");
          return true;
        });
        return;
      }

      // Skip navigation shortcuts while focused inside editable controls
      if (isEditableElement(e.target)) return;

      // Alt+1 ~ Alt+8 switches main console tabs (disabled when a modal dialog is open)
      if (e.altKey && !e.ctrlKey && !e.metaKey) {
        let digit: number | null = null;
        if (/^[1-8]$/.test(e.key)) {
          digit = Number(e.key);
        } else if (/^Digit[1-8]$/.test(e.code)) {
          digit = Number(e.code.slice(5));
        }
        if (digit !== null) {
          if (document.querySelector('[role="dialog"]')) return;
          const targetTab = resolveTabForDigitShortcut(digit);
          if (targetTab) {
            e.preventDefault();
            store.setActiveTab(targetTab);
          }
        }
        return;
      }

      // "?" opens Keyboard Shortcuts Cheatsheet when no other modal is open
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

  return (
    <div className="flex h-screen w-screen flex-col overflow-hidden bg-zinc-50 text-zinc-900 dark:bg-zinc-950 dark:text-zinc-100">
      <Header store={store} />

      <main className="relative flex-1 overflow-hidden">
        {store.activeTab === "board" && <BoardAndDagWorkbench store={store} />}
        {store.activeTab === "sessions" && <WorkspaceSessionsView store={store} />}
        {store.activeTab === "dashboard" && <DashboardView store={store} />}
        {store.activeTab === "context" && <MasterContextView store={store} />}
        {store.activeTab === "discussions" && <DiscussionView store={store} />}
        {store.activeTab === "approvals" && <ApprovalsView store={store} />}
        {store.activeTab === "connectors" && <ConnectorsView store={store} />}
        {store.activeTab === "replay" && <TimelineReplayView store={store} />}

        {/* Interactive Toast Notification — hover pauses auto-dismiss, supports CTA & manual close */}
        {store.toast && (
          <div
            role="status"
            onMouseEnter={() => store.setToastPaused(true)}
            onMouseLeave={() => store.setToastPaused(false)}
            className={`fixed left-1/2 top-15 z-50 flex max-w-[calc(100vw-2rem)] -translate-x-1/2 items-center gap-2 rounded-xl border px-3.5 py-2 text-xs font-medium shadow-lg backdrop-blur-md transition sm:max-w-lg ${
              store.toast.kind === "error"
                ? "border-rose-200 bg-white/95 text-rose-700 dark:border-rose-500/30 dark:bg-zinc-900/95 dark:text-rose-300"
                : store.toast.kind === "success"
                ? "border-emerald-200 bg-white/95 text-emerald-700 dark:border-emerald-500/30 dark:bg-zinc-900/95 dark:text-emerald-300"
                : "border-zinc-200 bg-white/95 text-zinc-700 dark:border-zinc-800 dark:bg-zinc-900/95 dark:text-zinc-200"
            }`}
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

      {/* Global Command Palette (Cmd/Ctrl+K) & Keyboard Shortcuts Cheatsheet (?) */}
      <CommandPalette
        open={paletteOpen}
        mode={paletteMode}
        onModeChange={setPaletteMode}
        onClose={() => setPaletteOpen(false)}
        store={store}
      />

      {/* Compile & Run from Here Modal */}
      {store.compileModalEntryIds && (
        <RunConfirmModal
          store={store}
          entryTaskIds={store.compileModalEntryIds}
          onClose={() => store.setCompileModalEntryIds(null)}
        />
      )}
    </div>
  );
}
