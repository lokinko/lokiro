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

const { deriveTaskActivities, reconcileTaskActivity } = await import(
  "../src/state/taskActivity.ts"
);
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
