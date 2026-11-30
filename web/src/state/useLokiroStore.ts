import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ApiError, lokiroApi } from "../api/client";
import { LokiroEventStream, type WsConnectionState } from "../api/ws";
import type {
  AgentInfo,
  ApprovalRequest,
  AuditEvent,
  CompileOptions,
  CompiledPlan,
  ConnectorsStatusResponse,
  ConsoleTab,
  ContextPatchProposal,
  CreateContextDocRequest,
  CreateEdgeRequest,
  CreateTaskRequest,
  CreateWorkspaceRequest,
  DiscussionChannel,
  DiscussionMessage,
  FileLease,
  InitConnectorsResponse,
  MasterContextDoc,
  MasterContextRevision,
  PostChannelMessageRequest,
  ResolveApprovalRequest,
  ResolvePatchProposalRequest,
  RunStep,
  StartRunRequest,
  TaskEdge,
  TaskNode,
  UpdateContextDocRequest,
  UpdateTaskRequest,
  WorkflowRun,
  Workspace,
} from "../types";
import { compilePlanLocally, createDemoSnapshot } from "./demoData";

export type BackendMode = "connecting" | "live" | "offline-demo";
export type ThemeMode = "dark" | "light";

function isServerUnreachable(err: unknown): boolean {
  if (err instanceof ApiError) {
    return (
      err.status === 0 ||
      err.status === 502 ||
      err.status === 503 ||
      err.status === 504
    );
  }
  return true;
}

function makeId(prefix: string): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return `${prefix}-${crypto.randomUUID().slice(0, 8)}`;
  }
  return `${prefix}-${Math.random().toString(36).slice(2, 10)}`;
}

export function useLokiroStore() {
  const demoSeed = useMemo(() => createDemoSnapshot(), []);

  const [theme, setTheme] = useState<ThemeMode>(() => {
    const saved = window.localStorage.getItem("lokiro-theme");
    return saved === "light" ? "light" : "dark";
  });

  const [backendMode, setBackendMode] = useState<BackendMode>("connecting");
  const [wsState, setWsState] = useState<WsConnectionState>("offline");
  const [bannerError, setBannerError] = useState<string | null>(null);
  const [toast, setToast] = useState<{ kind: "info" | "error" | "success"; text: string } | null>(
    null
  );
  const [activeTab, setActiveTab] = useState<ConsoleTab>("board");

  const [workspaces, setWorkspaces] = useState<Workspace[]>([]);
  const [activeWorkspaceId, setActiveWorkspaceId] = useState<string>("");

  const [tasks, setTasks] = useState<TaskNode[]>([]);
  const [edges, setEdges] = useState<TaskEdge[]>([]);
  const [docs, setDocs] = useState<MasterContextDoc[]>([]);
  const [revisionsByDoc, setRevisionsByDoc] = useState<Record<string, MasterContextRevision[]>>({});
  const [proposals, setProposals] = useState<ContextPatchProposal[]>([]);
  const [runs, setRuns] = useState<WorkflowRun[]>([]);
  const [activeRunId, setActiveRunId] = useState<string | null>(null);
  const [runSteps, setRunSteps] = useState<RunStep[]>([]);
  const [agents, setAgents] = useState<AgentInfo[]>([]);
  const [leases, setLeases] = useState<FileLease[]>([]);
  const [channels, setChannels] = useState<DiscussionChannel[]>([]);
  const [messagesByChannel, setMessagesByChannel] = useState<Record<string, DiscussionMessage[]>>(
    {}
  );
  const [approvals, setApprovals] = useState<ApprovalRequest[]>([]);
  const [auditEvents, setAuditEvents] = useState<AuditEvent[]>([]);
  const [connectors, setConnectors] = useState<ConnectorsStatusResponse | null>(null);

  const [selectedTaskId, setSelectedTaskId] = useState<string | null>(null);
  const [compileModalEntryIds, setCompileModalEntryIds] = useState<string[] | null>(null);
  const [lastCompiledPlan, setLastCompiledPlan] = useState<CompiledPlan | null>(null);

  const wsRef = useRef<LokiroEventStream | null>(null);
  const mockTimersRef = useRef<number[]>([]);

  // Apply theme class to <html>
  useEffect(() => {
    const root = document.documentElement;
    if (theme === "dark") {
      root.classList.add("dark");
    } else {
      root.classList.remove("dark");
    }
    window.localStorage.setItem("lokiro-theme", theme);
  }, [theme]);

  const notify = useCallback((kind: "info" | "error" | "success", text: string) => {
    setToast({ kind, text });
  }, []);

  useEffect(() => {
    if (!toast) return;
    const t = window.setTimeout(() => setToast(null), 4500);
    return () => window.clearTimeout(t);
  }, [toast]);

  const hydrateDemoWorkspace = useCallback(
    (reason?: string) => {
      setBackendMode("offline-demo");
      setWsState("offline");
      setBannerError(
        reason ??
          "Lokiro server (127.0.0.1:8787) is not running yet — interactive Demo Mode is active."
      );
      setWorkspaces(demoSeed.workspaces);
      const wsId = demoSeed.workspaces[0]?.id ?? "ws-lokiro-demo";
      setActiveWorkspaceId(wsId);
      setTasks(demoSeed.tasks);
      setEdges(demoSeed.edges);
      setDocs(demoSeed.docs);
      setRevisionsByDoc(demoSeed.revisions);
      setProposals(demoSeed.proposals);
      setRuns(demoSeed.runs);
      const latestRun = demoSeed.runs[0];
      setActiveRunId(latestRun?.id ?? null);
      setRunSteps(latestRun ? demoSeed.runSteps[latestRun.id] ?? [] : []);
      setAgents(demoSeed.agents);
      setLeases(demoSeed.leases);
      setChannels(demoSeed.channels);
      setMessagesByChannel(demoSeed.messages);
      setApprovals(demoSeed.approvals);
      setAuditEvents(demoSeed.auditEvents);
      setConnectors(demoSeed.connectors);
    },
    [demoSeed]
  );

  const loadWorkspaceData = useCallback(
    async (wsId: string) => {
      try {
        const [
          taskList,
          edgeList,
          ctxRes,
          runList,
          agentList,
          leaseList,
          channelList,
          approvalList,
          auditList,
          connectorStatus,
        ] = await Promise.all([
          lokiroApi.listTasks(wsId),
          lokiroApi.listEdges(wsId),
          lokiroApi.getContext(wsId),
          lokiroApi.listRuns(wsId),
          lokiroApi.listAgents(wsId),
          lokiroApi.listLeases(wsId),
          lokiroApi.listChannels(wsId),
          lokiroApi.listApprovals(wsId),
          lokiroApi.listAuditEvents(wsId, { after_seq: 0, limit: 300 }),
          lokiroApi.getConnectorsStatus(wsId).catch(() => null),
        ]);

        setTasks(taskList);
        setEdges(edgeList);
        setDocs(ctxRes.docs);
        setProposals(ctxRes.proposals);
        setRuns(runList);

        const preferredRun =
          runList.find((r) => r.status === "running" || r.status === "waiting_approval") ??
          runList[0] ??
          null;
        setActiveRunId(preferredRun?.id ?? null);

        if (preferredRun) {
          const detail = await lokiroApi.getRunDetail(preferredRun.id).catch(() => null);
          setRunSteps(detail?.steps ?? []);
        } else {
          setRunSteps([]);
        }

        setAgents(agentList);
        setLeases(leaseList);
        setChannels(channelList);
        setApprovals(approvalList);
        setAuditEvents(auditList);
        if (connectorStatus) setConnectors(connectorStatus);

        // Hydrate messages for initial channels
        const msgPairs = await Promise.all(
          channelList.slice(0, 8).map(async (ch) => {
            const msgs = await lokiroApi.listChannelMessages(ch.id).catch(() => []);
            return [ch.id, msgs] as const;
          })
        );
        setMessagesByChannel((prev) => {
          const next = { ...prev };
          for (const [cid, msgs] of msgPairs) {
            next[cid] = msgs;
          }
          return next;
        });

        setBackendMode("live");
        setBannerError(null);
      } catch (err) {
        if (isServerUnreachable(err)) {
          hydrateDemoWorkspace(
            "Unable to reach Lokiro server at /api/v1 — running in interactive Demo Mode."
          );
        } else {
          notify("error", err instanceof Error ? err.message : "Failed to load workspace");
        }
      }
    },
    [hydrateDemoWorkspace, notify]
  );

  const connectOrRetry = useCallback(async () => {
    setBackendMode("connecting");
    try {
      await lokiroApi.health();
      let wsList = await lokiroApi.listWorkspaces();
      if (wsList.length === 0) {
        const created = await lokiroApi.createWorkspace({
          name: "lokiro-workspace",
          root_path: ".",
          description: "Default Lokiro collaborative working space",
          default_isolation: "git_worktree",
        });
        wsList = [created];
      }
      setWorkspaces(wsList);
      const targetId =
        wsList.find((w) => w.id === activeWorkspaceId)?.id ?? wsList[0].id;
      setActiveWorkspaceId(targetId);
      await loadWorkspaceData(targetId);
    } catch (err) {
      if (isServerUnreachable(err)) {
        hydrateDemoWorkspace(
          "Lokiro server is offline (start `lokiro serve` on :8787). Interactive Demo Mode active."
        );
      } else {
        hydrateDemoWorkspace(
          err instanceof Error ? err.message : "Server error — switched to Demo Mode."
        );
      }
    }
  }, [activeWorkspaceId, hydrateDemoWorkspace, loadWorkspaceData]);

  useEffect(() => {
    void connectOrRetry();
    return () => {
      for (const t of mockTimersRef.current) {
        window.clearTimeout(t);
      }
    };
  }, []);

  // Incremental live WebSocket event handling
  const handleIncomingAuditEvent = useCallback(
    (ev: AuditEvent) => {
      setAuditEvents((prev) => {
        if (prev.some((e) => e.seq === ev.seq)) return prev;
        const next = [...prev, ev].sort((a, b) => a.seq - b.seq);
        return next;
      });

      if (!activeWorkspaceId || ev.workspace_id !== activeWorkspaceId) return;

      const et = ev.event_type;
      if (et.startsWith("task.") || et.startsWith("run.")) {
        void lokiroApi.listTasks(activeWorkspaceId).then(setTasks).catch(() => {});
        void lokiroApi.listRuns(activeWorkspaceId).then(setRuns).catch(() => {});
        if (ev.run_id) {
          void lokiroApi
            .getRunDetail(ev.run_id)
            .then((d) => setRunSteps(d.steps))
            .catch(() => {});
        }
      }
      if (et.startsWith("approval.")) {
        void lokiroApi.listApprovals(activeWorkspaceId).then(setApprovals).catch(() => {});
      }
      if (et.startsWith("context.")) {
        void lokiroApi
          .getContext(activeWorkspaceId)
          .then((ctx) => {
            setDocs(ctx.docs);
            setProposals(ctx.proposals);
          })
          .catch(() => {});
      }
      if (et.startsWith("lease.")) {
        void lokiroApi.listLeases(activeWorkspaceId).then(setLeases).catch(() => {});
      }
      if (et.startsWith("agent.")) {
        void lokiroApi.listAgents(activeWorkspaceId).then(setAgents).catch(() => {});
      }
      if (et === "discussion.message_posted") {
        void lokiroApi.listChannels(activeWorkspaceId).then(setChannels).catch(() => {});
        const chId = ev.payload?.channel_id as string | undefined;
        if (chId) {
          void lokiroApi
            .listChannelMessages(chId)
            .then((msgs) => setMessagesByChannel((prev) => ({ ...prev, [chId]: msgs })))
            .catch(() => {});
        }
      }
    },
    [activeWorkspaceId]
  );

  // Manage live WebSocket lifecycle
  useEffect(() => {
    if (backendMode !== "live" || !activeWorkspaceId) {
      wsRef.current?.disconnect();
      wsRef.current = null;
      return;
    }

    const lastSeq = auditEvents.length > 0 ? auditEvents[auditEvents.length - 1].seq : 0;
    const stream = new LokiroEventStream(activeWorkspaceId, lastSeq, {
      onEvent: handleIncomingAuditEvent,
      onStatusChange: setWsState,
    });
    wsRef.current = stream;
    stream.connect();

    return () => {
      stream.disconnect();
      wsRef.current = null;
    };
  }, [backendMode, activeWorkspaceId]);

  const appendLocalAudit = useCallback(
    (
      event_type: string,
      actor: string,
      payload: Record<string, unknown>,
      opts: { run_id?: string | null; task_id?: string | null; agent_id?: string | null } = {}
    ) => {
      setAuditEvents((prev) => {
        const nextSeq = (prev[prev.length - 1]?.seq ?? 0) + 1;
        const ev: AuditEvent = {
          seq: nextSeq,
          id: makeId("evt"),
          workspace_id: activeWorkspaceId,
          run_id: opts.run_id ?? activeRunId,
          task_id: opts.task_id ?? null,
          agent_id: opts.agent_id ?? null,
          event_type,
          actor,
          payload,
          created_at: new Date().toISOString(),
        };
        return [...prev, ev];
      });
    },
    [activeWorkspaceId, activeRunId]
  );

  // Workspace actions
  const selectWorkspace = useCallback(
    async (wsId: string) => {
      setActiveWorkspaceId(wsId);
      setSelectedTaskId(null);
      if (backendMode === "live") {
        await loadWorkspaceData(wsId);
      }
    },
    [backendMode, loadWorkspaceData]
  );

  const createWorkspace = useCallback(
    async (req: CreateWorkspaceRequest) => {
      if (backendMode === "live") {
        const ws = await lokiroApi.createWorkspace(req);
        setWorkspaces((prev) => [...prev, ws]);
        setActiveWorkspaceId(ws.id);
        await loadWorkspaceData(ws.id);
        notify("success", `Workspace "${ws.name}" created.`);
        return ws;
      }
      const nowIso = new Date().toISOString();
      const ws: Workspace = {
        id: makeId("ws"),
        name: req.name,
        root_path: req.root_path,
        description: req.description ?? null,
        default_isolation: req.default_isolation ?? "git_worktree",
        created_at: nowIso,
        updated_at: nowIso,
      };
      setWorkspaces((prev) => [...prev, ws]);
      setActiveWorkspaceId(ws.id);
      notify("success", `Demo workspace "${ws.name}" created.`);
      return ws;
    },
    [backendMode, loadWorkspaceData, notify]
  );

  // Task & Edge actions
  const createTask = useCallback(
    async (req: CreateTaskRequest) => {
      if (backendMode === "live") {
        const created = await lokiroApi.createTask(activeWorkspaceId, req);
        setTasks((prev) => [...prev, created]);
        notify("success", `Task "${created.title}" created.`);
        return created;
      }
      const nowIso = new Date().toISOString();
      const created: TaskNode = {
        id: makeId("task"),
        workspace_id: activeWorkspaceId,
        title: req.title,
        description: req.description ?? "",
        status: req.status ?? "backlog",
        priority: req.priority ?? 5,
        isolation_mode: req.isolation_mode ?? "shared_lock",
        approval_policy: req.approval_policy ?? "none",
        discovery_policy: req.discovery_policy ?? {
          mode: "up_down_only",
          allowed_peer_ids: [],
          allowed_channels: [],
          max_messages_per_run: 20,
          allow_direct_peer_messaging: false,
        },
        write_scope: req.write_scope ?? [],
        read_scope: req.read_scope ?? [],
        context_doc_ids: req.context_doc_ids ?? [],
        assigned_agent_id: null,
        preferred_provider: req.preferred_provider ?? null,
        kanban_column: req.kanban_column ?? (req.status ?? "backlog"),
        position_x: req.position_x ?? 180 + (tasks.length % 4) * 260,
        position_y: req.position_y ?? 120 + Math.floor(tasks.length / 4) * 160,
        version: 1,
        metadata: req.metadata ?? {},
        created_at: nowIso,
        updated_at: nowIso,
      };
      setTasks((prev) => [...prev, created]);
      appendLocalAudit("task.created", "human_director", {
        task_id: created.id,
        title: created.title,
        status: created.status,
      });
      notify("success", `Task "${created.title}" created.`);
      return created;
    },
    [activeWorkspaceId, appendLocalAudit, backendMode, notify, tasks.length]
  );

  const updateTask = useCallback(
    async (taskId: string, patch: UpdateTaskRequest) => {
      if (backendMode === "live") {
        try {
          const updated = await lokiroApi.updateTask(taskId, patch);
          setTasks((prev) => prev.map((t) => (t.id === taskId ? updated : t)));
          return updated;
        } catch (err) {
          if (err instanceof ApiError && err.status === 409) {
            notify("error", "Optimistic lock conflict: task was modified concurrently. Refreshing.");
            await loadWorkspaceData(activeWorkspaceId);
          } else {
            notify("error", err instanceof Error ? err.message : "Failed to update task");
          }
          throw err;
        }
      }

      let result: TaskNode | null = null;
      setTasks((prev) =>
        prev.map((t) => {
          if (t.id !== taskId) return t;
          if (t.version !== patch.expected_version) {
            throw new ApiError("Version conflict on task", 409);
          }
          result = {
            ...t,
            title: patch.title ?? t.title,
            description: patch.description ?? t.description,
            status: patch.status ?? t.status,
            priority: patch.priority ?? t.priority,
            isolation_mode: patch.isolation_mode ?? t.isolation_mode,
            approval_policy: patch.approval_policy ?? t.approval_policy,
            discovery_policy: patch.discovery_policy ?? t.discovery_policy,
            write_scope: patch.write_scope ?? t.write_scope,
            read_scope: patch.read_scope ?? t.read_scope,
            context_doc_ids: patch.context_doc_ids ?? t.context_doc_ids,
            assigned_agent_id:
              patch.assigned_agent_id !== undefined ? patch.assigned_agent_id : t.assigned_agent_id,
            preferred_provider:
              patch.preferred_provider !== undefined
                ? patch.preferred_provider
                : t.preferred_provider,
            kanban_column: patch.kanban_column ?? patch.status ?? t.kanban_column,
            position_x: patch.position_x ?? t.position_x,
            position_y: patch.position_y ?? t.position_y,
            metadata: patch.metadata ?? t.metadata,
            version: t.version + 1,
            updated_at: new Date().toISOString(),
          };
          return result;
        })
      );
      if (result && (patch.status || patch.title)) {
        appendLocalAudit(
          "task.updated",
          "human_director",
          { title: (result as TaskNode).title, status: (result as TaskNode).status },
          { task_id: taskId }
        );
      }
      return result!;
    },
    [activeWorkspaceId, appendLocalAudit, backendMode, loadWorkspaceData, notify]
  );

  const deleteTask = useCallback(
    async (taskId: string) => {
      if (backendMode === "live") {
        await lokiroApi.deleteTask(taskId);
      }
      setTasks((prev) => prev.filter((t) => t.id !== taskId));
      setEdges((prev) => prev.filter((e) => e.from_task_id !== taskId && e.to_task_id !== taskId));
      if (selectedTaskId === taskId) setSelectedTaskId(null);
      notify("info", "Task deleted.");
    },
    [backendMode, notify, selectedTaskId]
  );

  const createEdge = useCallback(
    async (req: CreateEdgeRequest) => {
      if (req.from_task_id === req.to_task_id) {
        notify("error", "Cannot connect a task to itself.");
        return null;
      }
      const duplicate = edges.some(
        (e) =>
          e.from_task_id === req.from_task_id &&
          e.to_task_id === req.to_task_id &&
          e.kind === req.kind
      );
      if (duplicate) {
        notify("info", "Edge already exists between these tasks.");
        return null;
      }
      if (backendMode === "live") {
        const edge = await lokiroApi.createEdge(activeWorkspaceId, req);
        setEdges((prev) => [...prev, edge]);
        return edge;
      }
      const edge: TaskEdge = {
        id: makeId("edge"),
        workspace_id: activeWorkspaceId,
        from_task_id: req.from_task_id,
        to_task_id: req.to_task_id,
        kind: req.kind,
        condition: req.condition ?? null,
        created_at: new Date().toISOString(),
      };
      setEdges((prev) => [...prev, edge]);
      return edge;
    },
    [activeWorkspaceId, backendMode, edges, notify]
  );

  const deleteEdge = useCallback(
    async (edgeId: string) => {
      if (backendMode === "live") {
        await lokiroApi.deleteEdge(edgeId);
      }
      setEdges((prev) => prev.filter((e) => e.id !== edgeId));
    },
    [backendMode]
  );

  // Compiler & Workflow Runs
  const compileWorkflow = useCallback(
    async (options: CompileOptions): Promise<CompiledPlan> => {
      if (backendMode === "live") {
        const plan = await lokiroApi.compilePlan(activeWorkspaceId, options);
        setLastCompiledPlan(plan);
        return plan;
      }
      const plan = compilePlanLocally(activeWorkspaceId, tasks, edges, docs, options);
      setLastCompiledPlan(plan);
      return plan;
    },
    [activeWorkspaceId, backendMode, docs, edges, tasks]
  );

  const startWorkflowRun = useCallback(
    async (req: StartRunRequest) => {
      if (backendMode === "live") {
        const res = await lokiroApi.startRun(activeWorkspaceId, req);
        const run = "run" in res ? res.run : res;
        const steps = "steps" in res ? res.steps : [];
        setRuns((prev) => [run, ...prev.filter((r) => r.id !== run.id)]);
        setActiveRunId(run.id);
        setRunSteps(steps);
        setCompileModalEntryIds(null);
        setActiveTab("waves");
        notify("success", `Workflow run ${run.id.slice(0, 10)} started.`);
        await loadWorkspaceData(activeWorkspaceId);
        return run;
      }

      // Offline Demo Run + Optional Mock Agent Simulation
      const plan = compilePlanLocally(activeWorkspaceId, tasks, edges, docs, {
        entry_task_ids: req.entry_task_ids,
        unmet_upstream_strategy: req.unmet_upstream_strategy,
        max_parallel_per_wave: req.max_parallel_per_wave,
        include_pinned_context: req.include_pinned_context ?? true,
      });

      const runId = makeId("run");
      const nowIso = new Date().toISOString();
      const newRun: WorkflowRun = {
        id: runId,
        workspace_id: activeWorkspaceId,
        plan_hash: plan.plan_hash,
        compiled_plan: plan,
        status: "running",
        current_wave: 0,
        triggered_by: req.triggered_by ?? "human_director",
        started_at: nowIso,
        created_at: nowIso,
      };

      const steps: RunStep[] = plan.waves.flatMap((w) =>
        w.lanes.map((lane) => ({
          id: makeId("step"),
          run_id: runId,
          task_id: lane.task_id,
          wave_index: w.wave_index,
          lane_index: lane.lane_index,
          agent_id: req.dispatch_mock_agents ? "agent-mock-1" : lane.assigned_agent_id ?? null,
          status: w.wave_index === 0 ? "ready" : "backlog",
          worktree_path:
            lane.isolation_mode === "git_worktree"
              ? `.lokiro/worktrees/${runId}/${lane.task_id}`
              : null,
        }))
      );

      setRuns((prev) => [newRun, ...prev]);
      setActiveRunId(runId);
      setRunSteps(steps);
      setCompileModalEntryIds(null);
      setActiveTab("waves");
      appendLocalAudit(
        "run.started",
        "human_director",
        { entry_task_ids: req.entry_task_ids, plan_hash: plan.plan_hash },
        { run_id: runId }
      );

      if (req.dispatch_mock_agents) {
        notify("info", "Demo run started — dispatching simulated Mock Agents across waves...");
        // Ensure a mock agent appears in Agents view
        setAgents((prev) =>
          prev.some((a) => a.provider === "mock")
            ? prev
            : [
                ...prev,
                {
                  id: "agent-mock-1",
                  workspace_id: activeWorkspaceId,
                  name: "mock-wave-runner",
                  provider: "mock",
                  transport: "in_process",
                  status: "busy",
                  capabilities: ["mock-runner", "worktree", "handoff"],
                  last_heartbeat_at: nowIso,
                  metadata: { mode: "deterministic-demo" },
                  registered_at: nowIso,
                },
              ]
        );

        // Step wave-by-wave simulation
        let delay = 700;
        plan.waves.forEach((wave, wIdx) => {
          const waveStartTimer = window.setTimeout(() => {
            setRuns((prev) =>
              prev.map((r) => (r.id === runId ? { ...r, current_wave: wave.wave_index } : r))
            );
            appendLocalAudit(
              "run.wave_started",
              "system",
              { wave_index: wave.wave_index, parallel_lanes: wave.lanes.length },
              { run_id: runId }
            );
            for (const lane of wave.lanes) {
              setRunSteps((prev) =>
                prev.map((s) =>
                  s.run_id === runId && s.task_id === lane.task_id
                    ? { ...s, status: "running", agent_id: "agent-mock-1", started_at: new Date().toISOString() }
                    : s
                )
              );
              setTasks((prev) =>
                prev.map((t) =>
                  t.id === lane.task_id
                    ? { ...t, status: "running", kanban_column: "running", assigned_agent_id: "agent-mock-1" }
                    : t
                )
              );
              appendLocalAudit(
                "run.step_started",
                "agent:agent-mock-1",
                { wave_index: wave.wave_index, lane_index: lane.lane_index },
                { run_id: runId, task_id: lane.task_id, agent_id: "agent-mock-1" }
              );
            }
          }, delay);
          mockTimersRef.current.push(waveStartTimer);

          delay += 1400;

          const waveDoneTimer = window.setTimeout(() => {
            for (const lane of wave.lanes) {
              setRunSteps((prev) =>
                prev.map((s) =>
                  s.run_id === runId && s.task_id === lane.task_id
                    ? {
                        ...s,
                        status: "done",
                        diff_summary: `${lane.write_scope[0] ?? "src/**"} | 42 +++`,
                        handoff_summary: `Mock agent completed Wave ${wave.wave_index} Lane ${lane.lane_index}.`,
                        finished_at: new Date().toISOString(),
                      }
                    : s
                )
              );
              setTasks((prev) =>
                prev.map((t) =>
                  t.id === lane.task_id ? { ...t, status: "done", kanban_column: "done" } : t
                )
              );
              appendLocalAudit(
                "run.step_completed",
                "agent:agent-mock-1",
                {
                  wave_index: wave.wave_index,
                  lane_index: lane.lane_index,
                  task_status: "done",
                  handoff_summary: `Completed Wave ${wave.wave_index} Lane ${lane.lane_index}`,
                },
                { run_id: runId, task_id: lane.task_id, agent_id: "agent-mock-1" }
              );
            }
            if (wIdx === plan.waves.length - 1) {
              setRuns((prev) =>
                prev.map((r) =>
                  r.id === runId
                    ? { ...r, status: "completed", finished_at: new Date().toISOString() }
                    : r
                )
              );
              appendLocalAudit("run.completed", "system", { plan_hash: plan.plan_hash }, { run_id: runId });
              notify("success", "Mock agent wave execution completed.");
            }
          }, delay);
          mockTimersRef.current.push(waveDoneTimer);

          delay += 500;
        });
      }

      return newRun;
    },
    [activeWorkspaceId, appendLocalAudit, backendMode, docs, edges, loadWorkspaceData, notify, tasks]
  );

  const controlRun = useCallback(
    async (runId: string, action: "pause" | "resume" | "cancel") => {
      if (backendMode === "live") {
        const updated =
          action === "pause"
            ? await lokiroApi.pauseRun(runId)
            : action === "resume"
            ? await lokiroApi.resumeRun(runId)
            : await lokiroApi.cancelRun(runId);
        setRuns((prev) => prev.map((r) => (r.id === runId ? updated : r)));
        return;
      }
      const statusMap = {
        pause: "paused",
        resume: "running",
        cancel: "cancelled",
      } as const;
      setRuns((prev) =>
        prev.map((r) => (r.id === runId ? { ...r, status: statusMap[action] } : r))
      );
      appendLocalAudit(`run.${action === "cancel" ? "cancelled" : `${action}d`}`, "human_director", {}, { run_id: runId });
    },
    [appendLocalAudit, backendMode]
  );

  const selectRun = useCallback(
    async (runId: string) => {
      setActiveRunId(runId);
      if (backendMode === "live") {
        const detail = await lokiroApi.getRunDetail(runId);
        setRunSteps(detail.steps);
      } else {
        setRunSteps(demoSeed.runSteps[runId] ?? []);
      }
    },
    [backendMode, demoSeed.runSteps]
  );

  // Master Context Actions
  const createContextDoc = useCallback(
    async (req: CreateContextDocRequest) => {
      if (backendMode === "live") {
        const created = await lokiroApi.createContextDoc(activeWorkspaceId, req);
        setDocs((prev) => [...prev, created]);
        notify("success", `Context doc "${created.slug}" created.`);
        return created;
      }
      const nowIso = new Date().toISOString();
      const doc: MasterContextDoc = {
        id: makeId("doc"),
        workspace_id: activeWorkspaceId,
        slug: req.slug,
        title: req.title,
        content: req.content,
        version: 1,
        pinned: req.pinned ?? false,
        tags: req.tags ?? [],
        updated_by: req.updated_by ?? "human_director",
        created_at: nowIso,
        updated_at: nowIso,
      };
      setDocs((prev) => [...prev, doc]);
      setRevisionsByDoc((prev) => ({
        ...prev,
        [doc.id]: [
          {
            id: makeId("rev"),
            doc_id: doc.id,
            workspace_id: activeWorkspaceId,
            version: 1,
            content: doc.content,
            summary: "Initial document creation",
            author: "human_director",
            created_at: nowIso,
          },
        ],
      }));
      notify("success", `Context doc "${doc.slug}" created.`);
      return doc;
    },
    [activeWorkspaceId, backendMode, notify]
  );

  const updateContextDoc = useCallback(
    async (docId: string, req: UpdateContextDocRequest) => {
      if (backendMode === "live") {
        try {
          const updated = await lokiroApi.updateContextDoc(docId, req);
          setDocs((prev) => prev.map((d) => (d.id === docId ? updated : d)));
          const revs = await lokiroApi.getContextRevisions(docId).catch(() => []);
          if (revs.length > 0) {
            setRevisionsByDoc((prev) => ({ ...prev, [docId]: revs }));
          }
          notify("success", `Saved "${updated.slug}" (v${updated.version}).`);
          return updated;
        } catch (err) {
          if (err instanceof ApiError && err.status === 409) {
            notify("error", "Optimistic version conflict: document changed since you loaded it.");
          } else {
            notify("error", err instanceof Error ? err.message : "Failed to save doc");
          }
          throw err;
        }
      }

      const target = docs.find((d) => d.id === docId);
      if (!target) throw new Error("Document not found");
      if (target.version !== req.expected_version) {
        notify("error", `Version conflict: expected v${req.expected_version}, current is v${target.version}`);
        throw new ApiError("Optimistic version conflict", 409);
      }

      const nowIso = new Date().toISOString();
      const updated: MasterContextDoc = {
        ...target,
        title: req.title ?? target.title,
        content: req.content ?? target.content,
        pinned: req.pinned ?? target.pinned,
        tags: req.tags ?? target.tags,
        version: target.version + 1,
        updated_by: req.updated_by ?? "human_director",
        updated_at: nowIso,
      };
      setDocs((prev) => prev.map((d) => (d.id === docId ? updated : d)));
      setRevisionsByDoc((prev) => ({
        ...prev,
        [docId]: [
          ...(prev[docId] ?? []),
          {
            id: makeId("rev"),
            doc_id: docId,
            workspace_id: activeWorkspaceId,
            version: updated.version,
            content: updated.content,
            summary: req.summary ?? "Direct human edit",
            author: "human_director",
            created_at: nowIso,
          },
        ],
      }));
      appendLocalAudit("context.doc_updated", "human_director", {
        doc_id: docId,
        version: updated.version,
      });
      notify("success", `Saved "${updated.slug}" (v${updated.version}).`);
      return updated;
    },
    [activeWorkspaceId, appendLocalAudit, backendMode, docs, notify]
  );

  const loadDocRevisions = useCallback(
    async (docId: string): Promise<MasterContextRevision[]> => {
      if (backendMode === "live") {
        const revs = await lokiroApi.getContextRevisions(docId);
        setRevisionsByDoc((prev) => ({ ...prev, [docId]: revs }));
        return revs;
      }
      return revisionsByDoc[docId] ?? [];
    },
    [backendMode, revisionsByDoc]
  );

  const resolveProposal = useCallback(
    async (proposalId: string, req: ResolvePatchProposalRequest) => {
      if (backendMode === "live") {
        const resolved = await lokiroApi.resolveContextProposal(proposalId, req);
        setProposals((prev) => prev.map((p) => (p.id === proposalId ? resolved : p)));
        const ctx = await lokiroApi.getContext(activeWorkspaceId);
        setDocs(ctx.docs);
        setProposals(ctx.proposals);
        notify("success", `Proposal ${req.decision}.`);
        return resolved;
      }

      const prop = proposals.find((p) => p.id === proposalId);
      if (!prop) throw new Error("Proposal not found");
      const nowIso = new Date().toISOString();

      if (req.decision === "approved") {
        const doc = docs.find((d) => d.id === prop.doc_id);
        if (doc && doc.version !== prop.base_version) {
          const superseded: ContextPatchProposal = {
            ...prop,
            status: "superseded",
            reviewed_by: "human_director",
            review_comment: "Superseded by newer doc version",
            reviewed_at: nowIso,
          };
          setProposals((prev) => prev.map((p) => (p.id === proposalId ? superseded : p)));
          notify("error", "Base version superseded; proposal marked Superseded.");
          return superseded;
        }
        if (doc) {
          await updateContextDoc(doc.id, {
            content: prop.proposed_content,
            expected_version: doc.version,
            summary: `Applied proposal: ${prop.diff_summary}`,
            updated_by: prop.proposer_agent_id ?? "agent",
          });
        }
      }

      const resolved: ContextPatchProposal = {
        ...prop,
        status: req.decision === "approved" ? "applied" : "rejected",
        reviewed_by: req.reviewed_by ?? "human_director",
        review_comment: req.review_comment ?? null,
        reviewed_at: nowIso,
      };
      setProposals((prev) => prev.map((p) => (p.id === proposalId ? resolved : p)));
      setApprovals((prev) =>
        prev.map((a) =>
          a.kind === "context_patch" && a.payload?.proposal_id === proposalId
            ? {
                ...a,
                status: req.decision === "approved" ? "approved" : "rejected",
                decided_by: "human_director",
                decision_note: req.review_comment ?? null,
                decided_at: nowIso,
              }
            : a
        )
      );
      appendLocalAudit("context.patch_resolved", "human_director", {
        proposal_id: proposalId,
        decision: req.decision,
      });
      notify("success", `Patch proposal ${req.decision}.`);
      return resolved;
    },
    [activeWorkspaceId, appendLocalAudit, backendMode, docs, notify, proposals, updateContextDoc]
  );

  // Discussions
  const loadChannelMessages = useCallback(
    async (channelId: string) => {
      if (backendMode === "live") {
        const msgs = await lokiroApi.listChannelMessages(channelId);
        setMessagesByChannel((prev) => ({ ...prev, [channelId]: msgs }));
        return msgs;
      }
      return messagesByChannel[channelId] ?? [];
    },
    [backendMode, messagesByChannel]
  );

  const postHumanDirective = useCallback(
    async (channelId: string, content: string, replyToId?: string | null) => {
      const payload: PostChannelMessageRequest = {
        content,
        sender_id: "human_director",
        sender_name: "Human Director",
        sender_type: "human_director",
        reply_to_id: replyToId ?? null,
      };
      if (backendMode === "live") {
        const msg = await lokiroApi.postChannelMessage(channelId, payload);
        setMessagesByChannel((prev) => ({
          ...prev,
          [channelId]: [...(prev[channelId] ?? []), msg],
        }));
        return msg;
      }
      const msg: DiscussionMessage = {
        id: makeId("msg"),
        channel_id: channelId,
        workspace_id: activeWorkspaceId,
        sender_id: "human_director",
        sender_name: "Human Director",
        sender_type: "human_director",
        content,
        reply_to_id: replyToId ?? null,
        created_at: new Date().toISOString(),
      };
      setMessagesByChannel((prev) => ({
        ...prev,
        [channelId]: [...(prev[channelId] ?? []), msg],
      }));
      appendLocalAudit("discussion.message_posted", "human_director", {
        channel_id: channelId,
        sender_type: "human_director",
      });
      return msg;
    },
    [activeWorkspaceId, appendLocalAudit, backendMode]
  );

  // Approvals
  const resolveApproval = useCallback(
    async (approvalId: string, req: ResolveApprovalRequest) => {
      if (backendMode === "live") {
        const updated = await lokiroApi.resolveApproval(approvalId, req);
        setApprovals((prev) => prev.map((a) => (a.id === approvalId ? updated : a)));
        await loadWorkspaceData(activeWorkspaceId);
        notify("success", `Approval ${req.decision}.`);
        return updated;
      }
      const nowIso = new Date().toISOString();
      let resolved: ApprovalRequest | null = null;
      setApprovals((prev) =>
        prev.map((a) => {
          if (a.id !== approvalId) return a;
          resolved = {
            ...a,
            status: req.decision,
            decided_by: req.decided_by ?? "human_director",
            decision_note: req.decision_note ?? req.human_note ?? null,
            decided_at: nowIso,
          };
          return resolved;
        })
      );
      if (resolved && (resolved as ApprovalRequest).task_id) {
        const tid = (resolved as ApprovalRequest).task_id!;
        const kind = (resolved as ApprovalRequest).kind;
        if (kind === "task_completion") {
          setTasks((prev) =>
            prev.map((t) =>
              t.id === tid
                ? {
                    ...t,
                    status: req.decision === "approved" ? "done" : "blocked",
                    kanban_column: req.decision === "approved" ? "done" : "blocked",
                  }
                : t
            )
          );
        }
      }
      appendLocalAudit("approval.resolved", "human_director", {
        approval_id: approvalId,
        status: req.decision,
      });
      notify("success", `Approval ${req.decision}.`);
      return resolved!;
    },
    [activeWorkspaceId, appendLocalAudit, backendMode, loadWorkspaceData, notify]
  );

  // Leases & Connectors
  const releaseLease = useCallback(
    async (leaseId: string) => {
      if (backendMode === "live") {
        await lokiroApi.releaseLease(leaseId);
      }
      setLeases((prev) => prev.filter((l) => l.id !== leaseId));
      appendLocalAudit("lease.released", "human_director", { lease_id: leaseId });
      notify("info", "File lease force-released.");
    },
    [appendLocalAudit, backendMode, notify]
  );

  const initConnectors = useCallback(async (): Promise<InitConnectorsResponse> => {
    if (backendMode === "live") {
      const res = await lokiroApi.initConnectors(activeWorkspaceId);
      const status = await lokiroApi.getConnectorsStatus(activeWorkspaceId).catch(() => null);
      if (status) setConnectors(status);
      notify("success", `Written ${res.config_path}`);
      return res;
    }
    const configJson = JSON.stringify(
      {
        mcpServers: {
          lokiro: {
            serverUrl: "http://127.0.0.1:8787/mcp",
          },
        },
      },
      null,
      2
    );
    const res: InitConnectorsResponse = {
      config_path: ".agents/mcp_config.json",
      antigravity_config_json: configJson,
      codex_mcp_add_command: "codex mcp add lokiro --url http://127.0.0.1:8787/mcp",
      written: true,
    };
    setConnectors((prev) =>
      prev
        ? {
            ...prev,
            antigravity_configured: true,
            antigravity_config_json: configJson,
          }
        : prev
    );
    notify("success", "Generated .agents/mcp_config.json (Demo preview).");
    return res;
  }, [activeWorkspaceId, backendMode, notify]);

  const activeWorkspace = useMemo(
    () => workspaces.find((w) => w.id === activeWorkspaceId) ?? workspaces[0] ?? null,
    [workspaces, activeWorkspaceId]
  );

  const activeRun = useMemo(
    () => runs.find((r) => r.id === activeRunId) ?? runs[0] ?? null,
    [runs, activeRunId]
  );

  const pendingApprovalsCount = useMemo(
    () => approvals.filter((a) => a.status === "pending").length,
    [approvals]
  );

  const pendingProposalsCount = useMemo(
    () => proposals.filter((p) => p.status === "pending").length,
    [proposals]
  );

  return {
    theme,
    setTheme,
    toggleTheme: () => setTheme((t) => (t === "dark" ? "light" : "dark")),
    backendMode,
    wsState,
    bannerError,
    toast,
    notify,
    activeTab,
    setActiveTab,
    workspaces,
    activeWorkspace,
    activeWorkspaceId,
    selectWorkspace,
    createWorkspace,
    tasks,
    edges,
    docs,
    revisionsByDoc,
    proposals,
    runs,
    activeRun,
    activeRunId,
    selectRun,
    runSteps,
    agents,
    leases,
    channels,
    messagesByChannel,
    approvals,
    pendingApprovalsCount,
    pendingProposalsCount,
    auditEvents,
    connectors,
    selectedTaskId,
    setSelectedTaskId,
    compileModalEntryIds,
    setCompileModalEntryIds,
    lastCompiledPlan,
    connectOrRetry,
    createTask,
    updateTask,
    deleteTask,
    createEdge,
    deleteEdge,
    compileWorkflow,
    startWorkflowRun,
    controlRun,
    createContextDoc,
    updateContextDoc,
    loadDocRevisions,
    resolveProposal,
    loadChannelMessages,
    postHumanDirective,
    resolveApproval,
    releaseLease,
    initConnectors,
  };
}

export type LokiroStore = ReturnType<typeof useLokiroStore>;
