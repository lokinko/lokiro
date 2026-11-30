import { BoardAndDagWorkbench } from "./components/BoardAndDag/BoardAndDagWorkbench";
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
    <div className="flex h-screen w-screen flex-col overflow-hidden bg-slate-50 text-slate-900 dark:bg-slate-950 dark:text-slate-100">
      <Header store={store} />

      <main className="relative flex-1 overflow-hidden">
        {store.activeTab === "board" && <BoardAndDagWorkbench store={store} />}
        {store.activeTab === "waves" && <WavesView store={store} />}
        {store.activeTab === "context" && <MasterContextView store={store} />}
        {store.activeTab === "discussions" && <DiscussionView store={store} />}
        {store.activeTab === "approvals" && <ApprovalsView store={store} />}
        {store.activeTab === "connectors" && <ConnectorsView store={store} />}
        {store.activeTab === "replay" && <TimelineReplayView store={store} />}

        {/* Toast Notification */}
        {store.toast && (
          <div
            className={`fixed bottom-4 right-4 z-50 rounded-xl border px-4 py-2.5 text-xs font-medium shadow-xl backdrop-blur ${
              store.toast.kind === "error"
                ? "border-rose-500/40 bg-rose-950/90 text-rose-100"
                : store.toast.kind === "success"
                ? "border-emerald-500/40 bg-emerald-950/90 text-emerald-100"
                : "border-slate-700 bg-slate-900/95 text-slate-100"
            }`}
          >
            {store.toast.text}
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
