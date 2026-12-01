import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { registerHooks } from "node:module";
import { fileURLToPath, pathToFileURL } from "node:url";

// Allow Node's native TS loader to resolve extensionless relative imports used by Vite/TS bundler.
registerHooks({
  resolve(specifier, context, nextResolve) {
    if (
      (specifier.startsWith("./") || specifier.startsWith("../")) &&
      !path.extname(specifier) &&
      context.parentURL
    ) {
      const parentDir = path.dirname(fileURLToPath(context.parentURL));
      const candidate = path.resolve(parentDir, `${specifier}.ts`);
      if (fs.existsSync(candidate)) {
        return { url: pathToFileURL(candidate).href, shortCircuit: true };
      }
    }
    return nextResolve(specifier, context);
  },
});

const {
  applyAuditEventToRunSteps,
  applyAuditEventToTasks,
  deriveTaskActivities,
  reconcileTaskActivity,
} = await import("../src/state/taskActivity.ts");
const { createInitialReplaySnapshot, applyAuditEventToSnapshot } = await import(
  "../src/state/auditReducer.ts"
);
const { WorkspaceSwitchCoordinator, mergeWorkspaceAuditEvents } = await import(
  "../src/state/workspaceSync.ts"
);

function makeEvent(seq, event_type, overrides = {}) {
  return {
    seq,
    id: `ev-${seq}`,
    workspace_id: "ws-1",
    run_id: null,
    task_id: null,
    agent_id: null,
    event_type,
    actor: "system",
    payload: {},
    created_at: `2026-11-30T10:00:${String(seq).padStart(2, "0")}Z`,
    ...overrides,
  };
}

test("reconcileTaskActivity: failed run marks failed task as failed, but released/done siblings settle to IDLE", () => {
  const events = [
    makeEvent(1, "orchestrator.step_dispatched", {
      run_id: "run-1",
      task_id: "t-failed",
      payload: { provider: "codex", model: "codex/gpt-6.2-sol" },
    }),
    makeEvent(2, "orchestrator.step_dispatched", {
      run_id: "run-1",
      task_id: "t-released",
      payload: { provider: "codex", model: "codex/gpt-6.2-sol" },
    }),
    makeEvent(3, "orchestrator.step_dispatched", {
      run_id: "run-1",
      task_id: "t-done",
      payload: { provider: "codex", model: "codex/gpt-6.2-sol" },
    }),
  ];

  // Authoritative state after run-1 fails because of t-failed:
  // t-failed -> failed, t-released -> ready (cleanly released by cleanup_terminated_run_tx), t-done -> done.
  const tasks = [
    { id: "t-failed", status: "failed" },
    { id: "t-released", status: "ready" },
    { id: "t-done", status: "done" },
  ];
  const runs = [{ id: "run-1", status: "failed" }];

  const { taskActivityById, runTaskActivityByKey } = deriveTaskActivities(
    events,
    {},
    tasks,
    runs
  );

  assert.equal(taskActivityById["t-failed"].active, false);
  assert.equal(taskActivityById["t-failed"].conversationState, "failed");

  assert.equal(taskActivityById["t-released"].active, false);
  assert.equal(
    taskActivityById["t-released"].conversationState,
    "RUN_STATE_IDLE",
    "cleanly released sibling in failed run must NOT be labeled failed"
  );
  assert.equal(taskActivityById["t-released"].error, undefined);

  assert.equal(taskActivityById["t-done"].active, false);
  assert.equal(
    taskActivityById["t-done"].conversationState,
    "RUN_STATE_IDLE",
    "completed sibling in failed run must NOT be labeled failed"
  );
  assert.equal(taskActivityById["t-done"].error, undefined);

  assert.equal(runTaskActivityByKey["run-1:t-released"].conversationState, "RUN_STATE_IDLE");
  assert.equal(runTaskActivityByKey["run-1:t-done"].conversationState, "RUN_STATE_IDLE");
  assert.equal(runTaskActivityByKey["run-1:t-failed"].conversationState, "failed");
});

test("deriveTaskActivities: run.failed event + authoritative tasks keeps released sibling IDLE and does not fail active decomposing task", () => {
  const events = [
    makeEvent(1, "orchestrator.step_dispatched", {
      run_id: "run-2",
      task_id: "t-sibling",
    }),
    makeEvent(2, "task.decompose_dispatched", {
      run_id: "run-2",
      task_id: "t-parent",
    }),
    makeEvent(3, "run.failed", {
      run_id: "run-2",
    }),
  ];
  const tasks = [
    { id: "t-sibling", status: "ready" },
    { id: "t-parent", status: "ready" },
  ];
  const runs = [{ id: "run-2", status: "failed" }];

  const { taskActivityById } = deriveTaskActivities(events, {}, tasks, runs);
  assert.equal(taskActivityById["t-sibling"].active, false);
  assert.equal(taskActivityById["t-sibling"].conversationState, "RUN_STATE_IDLE");
  assert.equal(taskActivityById["t-parent"].active, false);
  assert.equal(taskActivityById["t-parent"].conversationState, "RUN_STATE_IDLE");
});

test("reconcileTaskActivity: server-side decomposing activity is visible without local decomposingTaskIds and clears on completion", () => {
  const eventsRunning = [
    makeEvent(1, "task.decompose_dispatched", {
      task_id: "t-1",
      payload: { provider: "antigravity" },
    }),
  ];
  const tasks = [{ id: "t-1", status: "ready" }];

  const activeDerived = deriveTaskActivities(eventsRunning, {}, tasks, []);
  assert.equal(activeDerived.taskActivityById["t-1"].phase, "decomposing");
  assert.equal(activeDerived.taskActivityById["t-1"].active, true);

  const eventsCompleted = [
    ...eventsRunning,
    makeEvent(2, "task.decompose_completed", {
      task_id: "t-1",
      payload: { created_count: 2, summary: "Split into 2 subtasks" },
    }),
  ];
  const doneDerived = deriveTaskActivities(eventsCompleted, {}, tasks, []);
  assert.equal(doneDerived.taskActivityById["t-1"].active, false);
  assert.equal(doneDerived.taskActivityById["t-1"].createdSubtasks, 2);
});

test("reconcileTaskActivity: cancelled run transitions active tasks to RUN_STATE_CANCELLING and paused run to IDLE", () => {
  const act = {
    taskId: "t-1",
    runId: "run-x",
    phase: "executing",
    active: true,
    conversationState: "RUN_STATE_RUNNING",
    updatedAt: "2026-11-30T10:00:00Z",
  };
  const taskMap = new Map([["t-1", { id: "t-1", status: "ready" }]]);

  const cancelled = reconcileTaskActivity(
    act,
    taskMap,
    new Map([["run-x", { id: "run-x", status: "cancelled" }]]),
    {}
  );
  assert.equal(cancelled.active, false);
  assert.equal(cancelled.conversationState, "RUN_STATE_CANCELLING");

  const paused = reconcileTaskActivity(
    act,
    taskMap,
    new Map([["run-x", { id: "run-x", status: "paused" }]]),
    {}
  );
  assert.equal(paused.active, false);
  assert.equal(paused.conversationState, "RUN_STATE_IDLE");
});

test("auditReducer: task.deleted followed by task.updated unlocks standalone parent to ready", () => {
  let snap = createInitialReplaySnapshot([
    { id: "p-1", title: "Parent", status: "blocked" },
    { id: "c-1", title: "Child", status: "ready" },
  ]);

  snap = applyAuditEventToSnapshot(
    snap,
    makeEvent(1, "task.deleted", {
      task_id: "c-1",
      payload: { task_id: "c-1", title: "Child" },
    })
  );
  assert.equal(snap.tasks["c-1"], undefined);

  snap = applyAuditEventToSnapshot(
    snap,
    makeEvent(2, "task.updated", {
      task_id: "p-1",
      payload: {
        title: "Parent",
        status: "ready",
        previous_status: "blocked",
        deleted_task_id: "c-1",
      },
    })
  );
  assert.equal(snap.tasks["p-1"].status, "ready");
});

test("reconcileTaskActivity: done task in cancelled run settles to IDLE and unknown decomposing task in failed run settles to IDLE", () => {
  const doneInCancelled = reconcileTaskActivity(
    {
      taskId: "t-done",
      runId: "run-c",
      phase: "executing",
      active: true,
      conversationState: "RUN_STATE_RUNNING",
      updatedAt: "2026-11-30T10:00:00Z",
    },
    new Map([["t-done", { id: "t-done", status: "done" }]]),
    new Map([["run-c", { id: "run-c", status: "cancelled" }]]),
    {}
  );
  assert.equal(doneInCancelled.active, false);
  assert.equal(doneInCancelled.conversationState, "RUN_STATE_IDLE");

  const unknownDecomposeInFailed = reconcileTaskActivity(
    {
      taskId: "t-missing",
      runId: "run-f",
      phase: "decomposing",
      active: true,
      conversationState: "RUN_STATE_RUNNING",
      updatedAt: "2026-11-30T10:00:00Z",
    },
    new Map(),
    new Map([["run-f", { id: "run-f", status: "failed" }]]),
    {}
  );
  assert.equal(unknownDecomposeInFailed.active, false);
  assert.equal(unknownDecomposeInFailed.conversationState, "RUN_STATE_IDLE");
});

test("WorkspaceSwitchCoordinator: stale wsA load cannot poison wsB hydration and late wsA WS frames are rejected", () => {
  const coord = new WorkspaceSwitchCoordinator();

  // Hydrate wsA to seq 450.
  const swA = coord.beginSwitch("ws-A");
  const loadA = coord.beginLoad("ws-A");
  assert.ok(loadA);
  const resA = coord.completeHydration("ws-A", loadA.loadGen, loadA.switchGen, 450);
  assert.deepEqual(resA, { applied: true, afterSeq: 450 });
  assert.equal(coord.hydratedWorkspaceId, "ws-A");

  // Switch to wsB and start loading wsB.
  const swB = coord.beginSwitch("ws-B");
  assert.equal(coord.hydratedWorkspaceId, "");
  assert.equal(coord.lastSeq, 0);
  assert.equal(coord.isWorkspaceCurrent("ws-A", swA.switchGen), false);
  assert.equal(coord.isWorkspaceCurrent("ws-B", swB.switchGen), true);

  // Late WS event from wsA arriving before WS teardown must be rejected and not mutate lastSeq.
  assert.equal(coord.acceptLiveEvent({ workspace_id: "ws-A", seq: 451 }), false);
  assert.equal(coord.lastSeq, 0);

  const loadB = coord.beginLoad("ws-B");
  assert.ok(loadB);

  // Background action from wsA finishes and calls beginLoad("ws-A") while wsB is still loading.
  // It MUST return null without advancing loadGen so wsB's in-flight hydration still succeeds!
  assert.equal(coord.beginLoad("ws-A"), null);
  assert.equal(coord.isLoadCurrent("ws-B", loadB.loadGen, loadB.switchGen), true);

  // wsB completes hydration with latest seq 820 -> WS opens with afterSeq = 820 (never 0).
  const resB = coord.completeHydration("ws-B", loadB.loadGen, loadB.switchGen, 820);
  assert.deepEqual(resB, { applied: true, afterSeq: 820 });
  assert.equal(coord.hydratedWorkspaceId, "ws-B");

  // Mid-session live WS event advances lastSeq to 825 while a reload returns up to 820 -> monotonic!
  assert.equal(coord.acceptLiveEvent({ workspace_id: "ws-B", seq: 825 }), true);
  const reloadB = coord.beginLoad("ws-B");
  assert.ok(reloadB);
  const reloadRes = coord.completeHydration("ws-B", reloadB.loadGen, reloadB.switchGen, 820);
  assert.deepEqual(reloadRes, { applied: true, afterSeq: 825 });
});

test("mergeWorkspaceAuditEvents: filters cross-workspace events, preserves newer live events, and caps tail window", () => {
  const existing = [
    makeEvent(10, "task.updated", { workspace_id: "ws-A" }),
    makeEvent(501, "task.progress", { workspace_id: "ws-B" }),
    makeEvent(502, "task.progress", { workspace_id: "ws-B" }),
  ];
  const incoming = [
    makeEvent(499, "task.progress", { workspace_id: "ws-B" }),
    makeEvent(500, "task.progress", { workspace_id: "ws-B" }),
    makeEvent(501, "task.progress", { workspace_id: "ws-B" }),
  ];

  const merged = mergeWorkspaceAuditEvents(existing, incoming, "ws-B", 3);
  assert.deepEqual(
    merged.map((e) => e.seq),
    [500, 501, 502],
    "must drop ws-A events, deduplicate seq 501, keep newer 502, and cap to latest 3"
  );
  assert.ok(merged.every((e) => e.workspace_id === "ws-B"));
});

test("auditReducer: worktree conflict lifecycle events update task progress cleanly", () => {
  let snap = createInitialReplaySnapshot([
    { id: "task-a", title: "Task A", status: "done" },
    { id: "task-b", title: "Task B", status: "in_review" },
  ]);

  snap = applyAuditEventToSnapshot(
    snap,
    makeEvent(1, "worktree.merge_conflict", {
      task_id: "task-b",
      payload: {
        incoming_task_id: "task-b",
        counterparty_task_id: "task-a",
        conflicted_files: ["shared.txt"],
      },
    })
  );
  assert.equal(snap.tasks["task-b"].last_progress, "Resolving worktree merge conflict");

  snap = applyAuditEventToSnapshot(
    snap,
    makeEvent(2, "worktree.conflict_party_responded", {
      task_id: "task-a",
      agent_id: "ag-a",
      payload: {
        role: "counterparty",
        phase: "signoff",
        summary: "Counterparty verified changes",
      },
    })
  );
  assert.equal(snap.tasks["task-a"].last_progress, "Counterparty verified changes");

  snap = applyAuditEventToSnapshot(
    snap,
    makeEvent(3, "worktree.merge_conflict_resolved", {
      task_id: "task-b",
      payload: {
        incoming_task_id: "task-b",
        counterparty_task_id: "task-a",
        summary: "Joint resolution merged cleanly",
      },
    })
  );
  assert.equal(snap.tasks["task-b"].last_progress, "Joint resolution merged cleanly");

  snap = applyAuditEventToSnapshot(
    snap,
    makeEvent(4, "worktree.merge_conflict_escalated", {
      task_id: "task-b",
      payload: {
        error: "Conflict markers remained after 2 rounds",
      },
    })
  );
  assert.equal(snap.tasks["task-b"].last_progress, "Conflict markers remained after 2 rounds");
});

test("applyAuditEventToTasks & applyAuditEventToRunSteps: immediate child completion, approval, and wave unlock sync", () => {
  let tasks = [
    {
      id: "p-1",
      workspace_id: "ws-1",
      title: "Parent",
      description: "",
      status: "blocked",
      priority: 10,
      isolation_mode: "shared_lock",
      approval_policy: "none",
      write_scope: [],
      read_scope: [],
      context_doc_ids: [],
      assigned_agent_id: null,
      parent_task_id: null,
      kanban_column: "blocked",
      position_x: 0,
      position_y: 0,
      version: 1,
      metadata: {},
      created_at: "2026-11-30T10:00:00Z",
      updated_at: "2026-11-30T10:00:00Z",
    },
    {
      id: "c-1",
      workspace_id: "ws-1",
      title: "Child 1",
      description: "",
      status: "running",
      priority: 5,
      isolation_mode: "git_worktree",
      approval_policy: "on_complete",
      write_scope: ["a.ts"],
      read_scope: [],
      context_doc_ids: [],
      assigned_agent_id: "ag-1",
      parent_task_id: "p-1",
      kanban_column: "running",
      position_x: 0,
      position_y: 0,
      version: 1,
      metadata: {},
      created_at: "2026-11-30T10:00:00Z",
      updated_at: "2026-11-30T10:00:00Z",
    },
  ];
  let steps = [
    { id: "s-c1", run_id: "run-1", task_id: "c-1", wave_index: 0, lane_index: 0, status: "running", agent_id: "ag-1" },
    { id: "s-p1", run_id: "run-1", task_id: "p-1", wave_index: 1, lane_index: 0, status: "blocked", agent_id: null },
  ];

  // 1. Child submits handoff into in_review
  const handoffEv = makeEvent(10, "task.handoff", {
    run_id: "run-1",
    task_id: "c-1",
    agent_id: "ag-1",
    payload: { status: "in_review", handoff_summary: "Implemented child 1", diff_summary: "a.ts | 12 +" },
  });
  tasks = applyAuditEventToTasks(tasks, handoffEv);
  steps = applyAuditEventToRunSteps(steps, handoffEv, "run-1");
  assert.equal(tasks.find((t) => t.id === "c-1").status, "in_review");
  assert.equal(tasks.find((t) => t.id === "c-1").kanban_column, "in_review");
  assert.equal(steps.find((s) => s.task_id === "c-1").status, "in_review");
  assert.equal(steps.find((s) => s.task_id === "c-1").handoff_summary, "Implemented child 1");

  // 2. Late task.progress must NOT regress in_review back to running
  const lateProgress = makeEvent(11, "task.progress", {
    run_id: "run-1",
    task_id: "c-1",
    payload: { transitioned_to_running: true, message: "late" },
  });
  tasks = applyAuditEventToTasks(tasks, lateProgress);
  assert.equal(tasks.find((t) => t.id === "c-1").status, "in_review");

  // 3. Approval resolved -> child immediately flips to done
  const approvedEv = makeEvent(12, "approval.resolved", {
    run_id: "run-1",
    task_id: "c-1",
    payload: { kind: "task_completion", status: "approved", task_status: "done" },
  });
  tasks = applyAuditEventToTasks(tasks, approvedEv);
  steps = applyAuditEventToRunSteps(steps, approvedEv, "run-1");
  assert.equal(tasks.find((t) => t.id === "c-1").status, "done");
  assert.equal(steps.find((s) => s.task_id === "c-1").status, "done");

  // 4. Parent wave unlocked via task.updated -> parent flips to ready immediately
  const unlockEv = makeEvent(13, "task.updated", {
    run_id: "run-1",
    task_id: "p-1",
    payload: { status: "ready", previous_status: "blocked", wave_index: 1, reason: "wave_unlocked" },
  });
  tasks = applyAuditEventToTasks(tasks, unlockEv);
  steps = applyAuditEventToRunSteps(steps, unlockEv, "run-1");
  assert.equal(tasks.find((t) => t.id === "p-1").status, "ready");
  assert.equal(steps.find((s) => s.task_id === "p-1").status, "ready");

  // 5. Parent run.step_completed -> done immediately
  const parentDoneEv = makeEvent(14, "run.step_completed", {
    run_id: "run-1",
    task_id: "p-1",
    payload: { task_status: "done", handoff_summary: "Parent rolled up cleanly" },
  });
  tasks = applyAuditEventToTasks(tasks, parentDoneEv);
  steps = applyAuditEventToRunSteps(steps, parentDoneEv, "run-1");
  assert.equal(tasks.find((t) => t.id === "p-1").status, "done");
  assert.equal(steps.find((s) => s.task_id === "p-1").status, "done");
});

test("deriveTaskActivities: child worktree merge lifecycle drives parent merging -> conflict -> merged -> optimizing -> done", () => {
  const tasksWhileMerging = [
    { id: "p-1", status: "blocked", parent_task_id: null },
    { id: "c-1", status: "done", parent_task_id: "p-1" },
    { id: "c-2", status: "done", parent_task_id: "p-1" },
  ];
  const activeRuns = [{ id: "run-m1", status: "running" }];

  // Step 1: Child 1 merge_started -> parent enters phase="merging", active=true while still blocked
  const evsStart = [
    makeEvent(1, "worktree.merge_started", {
      run_id: "run-m1",
      task_id: "c-1",
      payload: {
        branch: "lokiro/r1/c1",
        target_branch: "main",
        parent_task_id: "p-1",
        merged_child_count: 0,
        total_child_count: 2,
      },
    }),
  ];
  const d1 = deriveTaskActivities(evsStart, {}, tasksWhileMerging, activeRuns);
  assert.equal(d1.taskActivityById["p-1"].phase, "merging");
  assert.equal(d1.taskActivityById["p-1"].active, true);
  assert.equal(d1.taskActivityById["p-1"].mergeStatus, "merging");
  assert.equal(d1.taskActivityById["p-1"].mergedChildCount, 0);
  assert.equal(d1.taskActivityById["p-1"].totalChildCount, 2);

  // Step 2: Merge conflict detected -> parent transitions to mergeStatus="conflict_resolving"
  const evsConflict = [
    ...evsStart,
    makeEvent(2, "worktree.merge_conflict", {
      run_id: "run-m1",
      task_id: "c-1",
      payload: {
        branch: "lokiro/r1/c1",
        target_branch: "main",
        parent_task_id: "p-1",
        merged_child_count: 0,
        total_child_count: 2,
        conflicted_files: ["src/shared.ts"],
      },
    }),
  ];
  const d2 = deriveTaskActivities(evsConflict, {}, tasksWhileMerging, activeRuns);
  assert.equal(d2.taskActivityById["p-1"].phase, "merging");
  assert.equal(d2.taskActivityById["p-1"].active, true);
  assert.equal(d2.taskActivityById["p-1"].mergeStatus, "conflict_resolving");
  assert.deepEqual(d2.taskActivityById["p-1"].conflictedFiles, ["src/shared.ts"]);

  // Step 3: Conflict resolved + merged -> parent settles to mergeStatus="merged", active=false
  const evsMerged = [
    ...evsConflict,
    makeEvent(3, "worktree.merge_conflict_resolved", {
      run_id: "run-m1",
      task_id: "c-1",
      payload: {
        parent_task_id: "p-1",
        merged_child_count: 1,
        total_child_count: 2,
        summary: "Resolved cleanly",
      },
    }),
    makeEvent(4, "worktree.merged", {
      run_id: "run-m1",
      task_id: "c-1",
      payload: {
        branch: "lokiro/r1/c1",
        target_branch: "main",
        merge_sha: "abc1234",
        parent_task_id: "p-1",
        merged_child_count: 1,
        total_child_count: 2,
      },
    }),
  ];
  const d3 = deriveTaskActivities(evsMerged, {}, tasksWhileMerging, activeRuns);
  assert.equal(d3.taskActivityById["p-1"].phase, "merging");
  assert.equal(d3.taskActivityById["p-1"].active, false);
  assert.equal(d3.taskActivityById["p-1"].mergeStatus, "merged");
  assert.equal(d3.taskActivityById["p-1"].mergedChildCount, 1);

  // Step 4: Parent dispatched for rollup optimization -> phase="optimizing", stepRole="parent_rollup", active=true
  const evsOptimizing = [
    ...evsMerged,
    makeEvent(5, "orchestrator.step_dispatched", {
      run_id: "run-m1",
      task_id: "p-1",
      payload: {
        phase: "optimizing",
        step_role: "parent_rollup",
        child_task_ids: ["c-1", "c-2"],
        provider: "antigravity",
        model: "gemini-pro",
      },
    }),
  ];
  const tasksParentRunning = [
    { id: "p-1", status: "running", parent_task_id: null },
    { id: "c-1", status: "done", parent_task_id: "p-1" },
    { id: "c-2", status: "done", parent_task_id: "p-1" },
  ];
  const d4 = deriveTaskActivities(evsOptimizing, {}, tasksParentRunning, activeRuns);
  assert.equal(d4.taskActivityById["p-1"].phase, "optimizing");
  assert.equal(d4.taskActivityById["p-1"].stepRole, "parent_rollup");
  assert.equal(d4.taskActivityById["p-1"].active, true);

  // Step 5: Parent completes handoff -> converges cleanly to phase="optimizing", active=false, IDLE
  const evsParentDone = [
    ...evsOptimizing,
    makeEvent(6, "task.handoff", {
      run_id: "run-m1",
      task_id: "p-1",
      payload: { status: "done", handoff_summary: "Integrated & optimized all children" },
    }),
  ];
  const tasksAllDone = [
    { id: "p-1", status: "done", parent_task_id: null },
    { id: "c-1", status: "done", parent_task_id: "p-1" },
    { id: "c-2", status: "done", parent_task_id: "p-1" },
  ];
  const d5 = deriveTaskActivities(evsParentDone, {}, tasksAllDone, [{ id: "run-m1", status: "completed" }]);
  assert.equal(d5.taskActivityById["p-1"].phase, "optimizing");
  assert.equal(d5.taskActivityById["p-1"].active, false);
  assert.equal(d5.taskActivityById["p-1"].conversationState, "RUN_STATE_IDLE");
});

test("deriveTaskActivities & auditReducer: live worktreeConflicts and merge_failed update parent activity and replay snapshot", () => {
  const tasks = [
    { id: "p-2", status: "blocked", parent_task_id: null },
    { id: "c-a", status: "done", parent_task_id: "p-2" },
  ];
  const conflicts = [
    {
      id: "conf-1",
      workspace_id: "ws-1",
      run_id: "run-c1",
      incoming_task_id: "c-a",
      branch: "lokiro/r/ca",
      target_branch: "main",
      worktree_path: "/tmp/wt",
      conflicted_files: ["src/core.ts"],
      status: "escalated",
      rounds_attempted: 2,
      last_error: "Requires human merge guidance",
      created_at: "2026-11-30T10:00:00Z",
      updated_at: "2026-11-30T10:01:00Z",
    },
  ];

  const derived = deriveTaskActivities([], {}, tasks, [{ id: "run-c1", status: "running" }], conflicts);
  assert.equal(derived.taskActivityById["p-2"].phase, "merging");
  assert.equal(derived.taskActivityById["p-2"].mergeStatus, "escalated");
  assert.equal(derived.taskActivityById["p-2"].active, false);
  assert.deepEqual(derived.taskActivityById["p-2"].conflictedFiles, ["src/core.ts"]);

  // Verify auditReducer records merge_started, merged, and merge_failed onto parent snapshot too
  let snap = createInitialReplaySnapshot([
    { id: "p-2", title: "Parent 2", status: "blocked" },
    { id: "c-a", title: "Child A", status: "done" },
  ]);
  snap = applyAuditEventToSnapshot(
    snap,
    makeEvent(1, "worktree.merge_started", {
      task_id: "c-a",
      payload: {
        branch: "lokiro/r/ca",
        target_branch: "main",
        parent_task_id: "p-2",
        merged_child_count: 0,
        total_child_count: 1,
      },
    })
  );
  assert.equal(snap.tasks["p-2"].phase, "merging");
  assert.equal(snap.tasks["p-2"].merge_status, "merging");

  snap = applyAuditEventToSnapshot(
    snap,
    makeEvent(2, "worktree.merge_failed", {
      task_id: "c-a",
      payload: {
        branch: "lokiro/r/ca",
        target_branch: "main",
        parent_task_id: "p-2",
        error: "git merge failed",
      },
    })
  );
  assert.equal(snap.tasks["p-2"].merge_status, "failed");
  assert.equal(snap.tasks["p-2"].last_progress, "git merge failed");
});
