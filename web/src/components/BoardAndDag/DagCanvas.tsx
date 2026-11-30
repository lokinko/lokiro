import { useCallback, useEffect, useMemo, useState } from "react";
import {
  Background,
  Controls,
  Handle,
  MarkerType,
  MiniMap,
  Position,
  ReactFlow,
  useEdgesState,
  useNodesState,
  type Connection,
  type Edge,
  type Node,
  type NodeProps,
} from "@xyflow/react";
import { AlertTriangle, LayoutGrid, Play, Plus } from "lucide-react";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { EdgeKind, TaskNode } from "../../types";
import {
  IsolationBadge,
  ProviderBadge,
  TASK_STATUS_META,
  TaskStatusPill,
} from "../shared/StatusBadges";

interface TaskFlowNodeData extends Record<string, unknown> {
  task: TaskNode;
  isCycleNode: boolean;
  onCompileFromHere: (taskId: string) => void;
  onSelect: (taskId: string) => void;
}

function TaskFlowNode({ data, selected }: NodeProps<Node<TaskFlowNodeData>>) {
  const { task, isCycleNode, onCompileFromHere, onSelect } = data;
  const meta = TASK_STATUS_META[task.status] ?? TASK_STATUS_META.backlog;
  const roleTag = task.metadata?.role_tag ? String(task.metadata.role_tag) : null;

  return (
    <div
      onClick={() => onSelect(task.id)}
      className={`w-64 rounded-xl border-2 bg-white p-3 shadow-md transition dark:bg-slate-900 ${
        isCycleNode
          ? "border-rose-500 ring-4 ring-rose-500/25"
          : selected
          ? "border-indigo-500 ring-4 ring-indigo-500/20"
          : meta.borderClass
      }`}
    >
      <Handle
        type="target"
        position={Position.Left}
        className="!h-3 !w-3 !border-2 !border-white !bg-indigo-500 dark:!border-slate-900"
      />
      <Handle
        type="source"
        position={Position.Right}
        className="!h-3 !w-3 !border-2 !border-white !bg-teal-500 dark:!border-slate-900"
      />

      <div className="mb-1.5 flex items-start justify-between gap-2">
        <span className="text-xs font-bold leading-snug text-slate-900 dark:text-white">
          {task.title}
        </span>
        {isCycleNode && (
          <span className="inline-flex items-center gap-0.5 rounded bg-rose-500/15 px-1.5 py-0.5 text-[10px] font-semibold text-rose-500">
            <AlertTriangle className="h-3 w-3" /> Cycle
          </span>
        )}
      </div>

      <div className="mb-2 flex flex-wrap items-center gap-1">
        <TaskStatusPill status={task.status} />
        <IsolationBadge mode={task.isolation_mode} />
        <ProviderBadge provider={task.preferred_provider} />
      </div>

      {(roleTag || task.write_scope.length > 0) && (
        <div className="mb-2 space-y-1 text-[10px]">
          {roleTag && (
            <div className="font-mono text-slate-500 dark:text-slate-400">
              role: <span className="text-slate-800 dark:text-slate-200">{roleTag}</span>
            </div>
          )}
          {task.write_scope.length > 0 && (
            <div className="truncate rounded bg-slate-100 px-1.5 py-0.5 font-mono text-slate-600 dark:bg-slate-950 dark:text-slate-400">
              {task.write_scope.join(", ")}
            </div>
          )}
        </div>
      )}

      <div className="flex items-center justify-between border-t border-slate-100 pt-2 dark:border-slate-800">
        <span className="font-mono text-[10px] text-slate-400">P{task.priority}</span>
        <button
          type="button"
          onClick={(e) => {
            e.stopPropagation();
            onCompileFromHere(task.id);
          }}
          className="nodrag inline-flex items-center gap-1 rounded-md bg-indigo-600 px-2 py-1 text-[10px] font-semibold text-white shadow-xs transition hover:bg-indigo-500"
        >
          <Play className="h-2.5 w-2.5 fill-current" />
          Compile &amp; Run from Here
        </button>
      </div>
    </div>
  );
}

const nodeTypes = { lokiroTask: TaskFlowNode };

interface DagCanvasProps {
  store: LokiroStore;
  onCreateQuickTask: () => void;
}

export function DagCanvas({ store, onCreateQuickTask }: DagCanvasProps) {
  const [pendingConn, setPendingConn] = useState<Connection | null>(null);
  const [selectedEdgeKind, setSelectedEdgeKind] = useState<EdgeKind>("hard_dependency");

  const cycleTaskIds = useMemo(() => {
    const set = new Set<string>();
    const diags = store.lastCompiledPlan?.diagnostics ?? [];
    for (const d of diags) {
      if (d.code === "DAG_CYCLE_DETECTED") {
        for (const tid of d.task_ids) set.add(tid);
      }
    }
    return set;
  }, [store.lastCompiledPlan]);

  const initialFlowNodes: Node<TaskFlowNodeData>[] = useMemo(
    () =>
      store.tasks.map((t) => ({
        id: t.id,
        type: "lokiroTask",
        position: { x: t.position_x, y: t.position_y },
        selected: store.selectedTaskId === t.id,
        data: {
          task: t,
          isCycleNode: cycleTaskIds.has(t.id),
          onCompileFromHere: (tid) => store.setCompileModalEntryIds([tid]),
          onSelect: (tid) => store.setSelectedTaskId(tid),
        },
      })),
    [store.tasks, store.selectedTaskId, cycleTaskIds]
  );

  const initialFlowEdges: Edge[] = useMemo(
    () =>
      store.edges.map((e) => {
        const isCycleEdge =
          cycleTaskIds.has(e.from_task_id) && cycleTaskIds.has(e.to_task_id);
        const color = isCycleEdge
          ? "#f43f5e"
          : e.kind === "artifact_handoff"
          ? "#14b8a6"
          : e.kind === "soft_context"
          ? "#38bdf8"
          : "#6366f1";

        return {
          id: e.id,
          source: e.from_task_id,
          target: e.to_task_id,
          label:
            e.kind === "hard_dependency"
              ? "HardDep"
              : e.kind === "soft_context"
              ? "SoftContext"
              : "ArtifactHandoff",
          animated: e.kind === "artifact_handoff" || isCycleEdge,
          markerEnd: { type: MarkerType.ArrowClosed, color },
          style: {
            stroke: color,
            strokeWidth: isCycleEdge ? 2.5 : 1.8,
            strokeDasharray: e.kind === "soft_context" ? "6 4" : undefined,
          },
          labelStyle: { fontSize: 10, fontWeight: 600, fill: color },
          labelBgStyle: {
            fill: store.theme === "dark" ? "#0f172a" : "#ffffff",
            fillOpacity: 0.85,
          },
        };
      }),
    [store.edges, cycleTaskIds, store.theme]
  );

  const [nodes, setNodes, onNodesChange] = useNodesState(initialFlowNodes);
  const [edges, setEdges, onEdgesChange] = useEdgesState(initialFlowEdges);

  useEffect(() => {
    setNodes(initialFlowNodes);
  }, [initialFlowNodes, setNodes]);

  useEffect(() => {
    setEdges(initialFlowEdges);
  }, [initialFlowEdges, setEdges]);

  const handleNodeDragStop = useCallback(
    async (_: unknown, node: Node) => {
      const task = store.tasks.find((t) => t.id === node.id);
      if (!task) return;
      if (
        Math.abs(task.position_x - node.position.x) < 1 &&
        Math.abs(task.position_y - node.position.y) < 1
      ) {
        return;
      }
      await store.updateTask(task.id, {
        position_x: Math.round(node.position.x),
        position_y: Math.round(node.position.y),
        expected_version: task.version,
      });
    },
    [store]
  );

  const handleConnect = useCallback((conn: Connection) => {
    if (!conn.source || !conn.target || conn.source === conn.target) return;
    setPendingConn(conn);
  }, []);

  const confirmCreateEdge = async () => {
    if (!pendingConn?.source || !pendingConn.target) return;
    await store.createEdge({
      from_task_id: pendingConn.source,
      to_task_id: pendingConn.target,
      kind: selectedEdgeKind,
    });
    setPendingConn(null);
  };

  const handleAutoLayout = async () => {
    // Simple topological layering layout
    const depth = new Map<string, number>();
    for (const t of store.tasks) depth.set(t.id, 0);
    for (let pass = 0; pass < store.tasks.length; pass++) {
      for (const e of store.edges) {
        depth.set(
          e.to_task_id,
          Math.max(depth.get(e.to_task_id) ?? 0, (depth.get(e.from_task_id) ?? 0) + 1)
        );
      }
    }
    const colBuckets = new Map<number, TaskNode[]>();
    for (const t of store.tasks) {
      const d = depth.get(t.id) ?? 0;
      const list = colBuckets.get(d) ?? [];
      list.push(t);
      colBuckets.set(d, list);
    }
    for (const [d, list] of colBuckets.entries()) {
      for (let i = 0; i < list.length; i++) {
        const t = list[i];
        await store.updateTask(t.id, {
          position_x: 60 + d * 320,
          position_y: 60 + i * 190,
          expected_version: t.version,
        });
      }
    }
  };

  return (
    <div className="relative h-full w-full">
      {/* Floating Canvas Toolbar */}
      <div className="absolute left-4 top-4 z-10 flex flex-wrap items-center gap-2 rounded-xl border border-slate-200 bg-white/90 px-3 py-2 shadow-lg backdrop-blur dark:border-slate-800 dark:bg-slate-900/90">
        <button
          type="button"
          onClick={onCreateQuickTask}
          className="inline-flex items-center gap-1 rounded-lg bg-indigo-600 px-2.5 py-1 text-xs font-semibold text-white hover:bg-indigo-500"
        >
          <Plus className="h-3.5 w-3.5" />
          Add Task Node
        </button>
        <button
          type="button"
          onClick={() => void handleAutoLayout()}
          className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-white px-2.5 py-1 text-xs font-medium text-slate-700 hover:bg-slate-50 dark:border-slate-700 dark:bg-slate-800 dark:text-slate-200"
        >
          <LayoutGrid className="h-3.5 w-3.5" />
          Auto Layout
        </button>
        <div className="hidden items-center gap-3 pl-2 text-[11px] text-slate-500 sm:flex dark:text-slate-400">
          <span className="flex items-center gap-1">
            <span className="inline-block h-0.5 w-4 bg-indigo-500" /> HardDep
          </span>
          <span className="flex items-center gap-1">
            <span className="inline-block h-0.5 w-4 border-t-2 border-dashed border-sky-400" /> SoftContext
          </span>
          <span className="flex items-center gap-1">
            <span className="inline-block h-0.5 w-4 bg-teal-500" /> ArtifactHandoff
          </span>
        </div>
      </div>

      <ReactFlow
        nodes={nodes}
        edges={edges}
        nodeTypes={nodeTypes}
        onNodesChange={onNodesChange}
        onEdgesChange={onEdgesChange}
        onNodeDragStop={handleNodeDragStop}
        onConnect={handleConnect}
        onEdgeDoubleClick={(_, edge) => void store.deleteEdge(edge.id)}
        fitView
      >
        <Background gap={20} size={1} />
        <Controls />
        <MiniMap zoomable pannable />
      </ReactFlow>

      {/* Interactive Edge Kind Picker Modal */}
      {pendingConn && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-slate-950/50 p-4 backdrop-blur-xs">
          <div className="w-full max-w-sm rounded-xl border border-slate-200 bg-white p-4 shadow-2xl dark:border-slate-800 dark:bg-slate-900">
            <h3 className="text-sm font-semibold text-slate-900 dark:text-white">
              Create DAG Dependency Edge
            </h3>
            <p className="mt-1 text-xs text-slate-500 dark:text-slate-400">
              Select edge semantics between the connected tasks:
            </p>
            <div className="mt-3 space-y-2 text-xs">
              {(
                [
                  {
                    kind: "hard_dependency",
                    label: "HardDependency",
                    desc: "Blocks downstream execution until upstream is Done.",
                  },
                  {
                    kind: "artifact_handoff",
                    label: "ArtifactHandoff",
                    desc: "Blocks downstream and injects handoff/diff summary into ContextPacket.",
                  },
                  {
                    kind: "soft_context",
                    label: "SoftContext",
                    desc: "Non-blocking informational context link.",
                  },
                ] as const
              ).map((opt) => (
                <label
                  key={opt.kind}
                  className={`block cursor-pointer rounded-lg border p-2.5 ${
                    selectedEdgeKind === opt.kind
                      ? "border-indigo-500 bg-indigo-500/10"
                      : "border-slate-200 dark:border-slate-800"
                  }`}
                >
                  <div className="flex items-center gap-2 font-semibold text-slate-900 dark:text-white">
                    <input
                      type="radio"
                      name="edgeKind"
                      checked={selectedEdgeKind === opt.kind}
                      onChange={() => setSelectedEdgeKind(opt.kind)}
                    />
                    {opt.label}
                  </div>
                  <p className="mt-0.5 pl-5 text-[11px] text-slate-500 dark:text-slate-400">
                    {opt.desc}
                  </p>
                </label>
              ))}
            </div>
            <div className="mt-4 flex justify-end gap-2">
              <button
                type="button"
                onClick={() => setPendingConn(null)}
                className="rounded-lg border border-slate-200 px-3 py-1.5 text-xs font-medium dark:border-slate-700"
              >
                Cancel
              </button>
              <button
                type="button"
                onClick={() => void confirmCreateEdge()}
                className="rounded-lg bg-indigo-600 px-3.5 py-1.5 text-xs font-semibold text-white hover:bg-indigo-500"
              >
                Connect Edge
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
