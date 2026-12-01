import { CheckCircle2, Info, XCircle } from "lucide-react";
import { BoardAndDagWorkbench } from "./components/BoardAndDag/BoardAndDagWorkbench";
import { WorkspaceSessionsView } from "./components/Sessions/WorkspaceSessionsView";
import { DashboardView } from "./components/Dashboard/DashboardView";
import { Header } from "./components/Layout/Header";
import { CompiledPlanModal } from "./components/Waves/CompiledPlanModal";
import { WavesView } from "./components/Waves/WavesView";
import { MasterContextView } from "./components/Context/MasterContextView";
import { DiscussionView } from "./components/Discussion/DiscussionView";
import { ApprovalsView } from "./components/Approvals/ApprovalsView";
import { ConnectorsView } from "./components/Connectors/ConnectorsView";
import { TimelineReplayView } from "./components/Replay/TimelineReplayView";
import { useLokiroStore } from "./state/useLokiroStore";

export default function App() {
  const store = useLokiroStore();

  return (
    <div className="flex h-screen w-screen flex-col overflow-hidden bg-zinc-50 text-zinc-900 dark:bg-zinc-950 dark:text-zinc-100">
      <Header store={store} />

      <main className="relative flex-1 overflow-hidden">
        {store.activeTab === "board" && <BoardAndDagWorkbench store={store} />}
        {store.activeTab === "sessions" && <WorkspaceSessionsView store={store} />}
        {store.activeTab === "dashboard" && <DashboardView store={store} />}
        {store.activeTab === "waves" && <WavesView store={store} />}
        {store.activeTab === "context" && <MasterContextView store={store} />}
        {store.activeTab === "discussions" && <DiscussionView store={store} />}
        {store.activeTab === "approvals" && <ApprovalsView store={store} />}
        {store.activeTab === "connectors" && <ConnectorsView store={store} />}
        {store.activeTab === "replay" && <TimelineReplayView store={store} />}

        {/* Toast Notification — top-center so it never covers bottom-right Save/Send buttons */}
        {store.toast && (
          <div
            role="status"
            className={`fixed left-1/2 top-15 z-50 flex max-w-[calc(100vw-2rem)] -translate-x-1/2 items-center gap-2 rounded-xl border px-3.5 py-2 text-xs font-medium shadow-lg backdrop-blur-md transition sm:max-w-md ${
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
            <span>{store.toast.text}</span>
          </div>
        )}
      </main>

      {/* Compile & Run from Here Modal */}
      {store.compileModalEntryIds && (
        <CompiledPlanModal
          store={store}
          entryTaskIds={store.compileModalEntryIds}
          onClose={() => store.setCompileModalEntryIds(null)}
        />
      )}
    </div>
  );
}
