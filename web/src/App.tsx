import { ReactFlow, Background, Controls, type Node, type Edge } from "@xyflow/react";
import { Layers, GitBranch, ShieldCheck } from "lucide-react";

const initialNodes: Node[] = [
  {
    id: "master-context",
    position: { x: 80, y: 80 },
    data: { label: "Master Context (Pinned)" },
  },
  {
    id: "wave-1",
    position: { x: 340, y: 80 },
    data: { label: "Wave 1 · Compile & Run" },
  },
];

const initialEdges: Edge[] = [
  { id: "e1", source: "master-context", target: "wave-1", animated: true },
];

export default function App() {
  return (
    <div className="flex h-screen w-screen flex-col bg-slate-950 text-slate-100">
      <header className="flex items-center justify-between border-b border-slate-800 px-5 py-3">
        <div className="flex items-center gap-3">
          <Layers className="h-5 w-5 text-indigo-400" />
          <span className="text-base font-semibold tracking-tight">Lokiro Working Space</span>
          <span className="rounded bg-indigo-500/15 px-2 py-0.5 text-xs text-indigo-300">
            Bootstrap
          </span>
        </div>
        <div className="flex items-center gap-4 text-xs text-slate-400">
          <span className="flex items-center gap-1.5">
            <GitBranch className="h-3.5 w-3.5 text-emerald-400" />
            Kanban + DAG
          </span>
          <span className="flex items-center gap-1.5">
            <ShieldCheck className="h-3.5 w-3.5 text-sky-400" />
            MCP Ready
          </span>
        </div>
      </header>
      <main className="flex-1">
        <ReactFlow nodes={initialNodes} edges={initialEdges} fitView>
          <Background />
          <Controls />
        </ReactFlow>
      </main>
    </div>
  );
}
