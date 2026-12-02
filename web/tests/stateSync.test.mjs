import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { registerHooks } from "node:module";
import { fileURLToPath, pathToFileURL } from "node:url";

// Allow Node's native TS loader to resolve extensionless relative imports used by Vite/TS bundler.
registerHooks({
  resolve(specifier, context, nextResolve) {
    if ((specifier.startsWith("./") || specifier.startsWith("../")) && !path.extname(specifier) && context.parentURL) {
      const parentDir = path.dirname(fileURLToPath(context.parentURL));
      const candidate = path.resolve(parentDir, `${specifier}.ts`);
      if (fs.existsSync(candidate)) { return { url: pathToFileURL(candidate).href, shortCircuit: true }; }
    }
    return nextResolve(specifier, context);
  },
});

const { applyAuditEventToRunSteps, applyAuditEventToTasks, applyOfflineResumeRunState, deriveTaskActivities, reconcileTaskActivity, sumRecoveryReportActions } = await import("../src/state/taskActivity.ts");
const { createInitialReplaySnapshot, applyAuditEventToSnapshot } = await import("../src/state/auditReducer.ts");
const {
  ACTIVE_WORKSPACE_STORAGE_KEY, WORKSPACE_ACCENTS, WorkspaceSwitchCoordinator, buildWorkspaceUrl, computeWorkspaceSummary, createWorkspaceSwitchResetState, formatWorkspacePathSummary,
  getWorkspaceAccent, getWorkspaceInitials, mergeWorkspaceAuditEvents, persistActiveWorkspaceId, pruneWorkspaceSummaries, readPersistedWorkspaceId, readWorkspaceIdFromSearch, resolveInitialWorkspaceId,
} = await import("../src/state/workspaceSync.ts");

function makeEvent(seq, event_type, overrides = {}) {
  return {
    seq,
    id: `ev-${seq}`,
    workspace_id: "ws-1", run_id: null, task_id: null, agent_id: null, event_type, actor: "system", payload: {},
    created_at: `2026-11-30T10:00:${String(seq).padStart(2, "0")}Z`,
    ...overrides,
  };
}

test("reconcileTaskActivity: failed run marks failed task as failed, but released/done siblings settle to IDLE", () => {
  const events = [
    makeEvent(1, "orchestrator.step_dispatched", { run_id: "run-1", task_id: "t-failed", payload: { provider: "codex", model: "codex/gpt-6.2-sol" }, }), makeEvent(2, "orchestrator.step_dispatched", { run_id: "run-1", task_id: "t-released", payload: { provider: "codex", model: "codex/gpt-6.2-sol" } }),
    makeEvent(3, "orchestrator.step_dispatched", { run_id: "run-1", task_id: "t-done", payload: { provider: "codex", model: "codex/gpt-6.2-sol" }, }),
  ];

  // Authoritative state after run-1 fails because of t-failed:
  // t-failed -> failed, t-released -> ready (cleanly released by cleanup_terminated_run_tx), t-done -> done.
  const tasks = [{ id: "t-failed", status: "failed" }, { id: "t-released", status: "ready" }, { id: "t-done", status: "done" }];
  const runs = [{ id: "run-1", status: "failed" }];

  const { taskActivityById, runTaskActivityByKey } = deriveTaskActivities(events, {}, tasks, runs);

  assert.equal(taskActivityById["t-failed"].active, false);
  assert.equal(taskActivityById["t-failed"].conversationState, "failed");

  assert.equal(taskActivityById["t-released"].active, false);
  assert.equal(taskActivityById["t-released"].conversationState, "RUN_STATE_IDLE", "cleanly released sibling in failed run must NOT be labeled failed");
  assert.equal(taskActivityById["t-released"].error, undefined);

  assert.equal(taskActivityById["t-done"].active, false);
  assert.equal(taskActivityById["t-done"].conversationState, "RUN_STATE_IDLE", "completed sibling in failed run must NOT be labeled failed");
  assert.equal(taskActivityById["t-done"].error, undefined);

  assert.equal(runTaskActivityByKey["run-1:t-released"].conversationState, "RUN_STATE_IDLE");
  assert.equal(runTaskActivityByKey["run-1:t-done"].conversationState, "RUN_STATE_IDLE");
  assert.equal(runTaskActivityByKey["run-1:t-failed"].conversationState, "failed");
});

test("deriveTaskActivities: run.failed event + authoritative tasks keeps released sibling IDLE and does not fail active decomposing task", () => {
  const events = [makeEvent(1, "orchestrator.step_dispatched", { run_id: "run-2", task_id: "t-sibling" }), makeEvent(2, "task.decompose_dispatched", { run_id: "run-2", task_id: "t-parent" }), makeEvent(3, "run.failed", { run_id: "run-2" })];
  const tasks = [{ id: "t-sibling", status: "ready" }, { id: "t-parent", status: "ready" }];
  const runs = [{ id: "run-2", status: "failed" }];

  const { taskActivityById } = deriveTaskActivities(events, {}, tasks, runs);
  assert.equal(taskActivityById["t-sibling"].active, false);
  assert.equal(taskActivityById["t-sibling"].conversationState, "RUN_STATE_IDLE");
  assert.equal(taskActivityById["t-parent"].active, false);
  assert.equal(taskActivityById["t-parent"].conversationState, "RUN_STATE_IDLE");
});

test("reconcileTaskActivity: server-side decomposing activity is visible without local decomposingTaskIds and clears on completion", () => {
  const eventsRunning = [makeEvent(1, "task.decompose_dispatched", { task_id: "t-1", payload: { provider: "antigravity" }, })];
  const tasks = [{ id: "t-1", status: "ready" }];

  const activeDerived = deriveTaskActivities(eventsRunning, {}, tasks, []);
  assert.equal(activeDerived.taskActivityById["t-1"].phase, "decomposing");
  assert.equal(activeDerived.taskActivityById["t-1"].active, true);

  const eventsCompleted = [...eventsRunning, makeEvent(2, "task.decompose_completed", { task_id: "t-1", payload: { created_count: 2, summary: "Split into 2 subtasks" } })];
  const doneDerived = deriveTaskActivities(eventsCompleted, {}, tasks, []);
  assert.equal(doneDerived.taskActivityById["t-1"].active, false);
  assert.equal(doneDerived.taskActivityById["t-1"].createdSubtasks, 2);
});

test("reconcileTaskActivity: cancelled run transitions active tasks to RUN_STATE_CANCELLING and paused run to IDLE", () => {
  const act = { taskId: "t-1", runId: "run-x", phase: "executing", active: true, conversationState: "RUN_STATE_RUNNING", updatedAt: "2026-11-30T10:00:00Z" };
  const taskMap = new Map([["t-1", { id: "t-1", status: "ready" }]]);

  const cancelled = reconcileTaskActivity(act, taskMap, new Map([["run-x", { id: "run-x", status: "cancelled" }]]), {});
  assert.equal(cancelled.active, false);
  assert.equal(cancelled.conversationState, "RUN_STATE_CANCELLING");

  const paused = reconcileTaskActivity(act, taskMap, new Map([["run-x", { id: "run-x", status: "paused" }]]), {});
  assert.equal(paused.active, false);
  assert.equal(paused.conversationState, "RUN_STATE_IDLE");
});

test("auditReducer: task.deleted followed by task.updated unlocks standalone parent to ready", () => {
  let snap = createInitialReplaySnapshot([{ id: "p-1", title: "Parent", status: "blocked" }, { id: "c-1", title: "Child", status: "ready" }]);

  snap = applyAuditEventToSnapshot(snap, makeEvent(1, "task.deleted", { task_id: "c-1", payload: { task_id: "c-1", title: "Child" }, }));
  assert.equal(snap.tasks["c-1"], undefined);

  snap = applyAuditEventToSnapshot(
    snap,
    makeEvent(2, "task.updated", { task_id: "p-1", payload: { title: "Parent", status: "ready", previous_status: "blocked", deleted_task_id: "c-1" }, })
  );
  assert.equal(snap.tasks["p-1"].status, "ready");
});

test("reconcileTaskActivity: done task in cancelled run settles to IDLE and unknown decomposing task in failed run settles to IDLE", () => {
  const doneInCancelled = reconcileTaskActivity(
    { taskId: "t-done", runId: "run-c", phase: "executing", active: true, conversationState: "RUN_STATE_RUNNING", updatedAt: "2026-11-30T10:00:00Z" }, new Map([["t-done", { id: "t-done", status: "done" }]]), new Map([["run-c", { id: "run-c", status: "cancelled" }]]),
    {}
  );
  assert.equal(doneInCancelled.active, false);
  assert.equal(doneInCancelled.conversationState, "RUN_STATE_IDLE");

  const unknownDecomposeInFailed = reconcileTaskActivity(
    { taskId: "t-missing", runId: "run-f", phase: "decomposing", active: true, conversationState: "RUN_STATE_RUNNING", updatedAt: "2026-11-30T10:00:00Z" }, new Map(), new Map([["run-f", { id: "run-f", status: "failed" }]]),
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
  const existing = [makeEvent(10, "task.updated", { workspace_id: "ws-A" }), makeEvent(501, "task.progress", { workspace_id: "ws-B" }), makeEvent(502, "task.progress", { workspace_id: "ws-B" })];
  const incoming = [makeEvent(499, "task.progress", { workspace_id: "ws-B" }), makeEvent(500, "task.progress", { workspace_id: "ws-B" }), makeEvent(501, "task.progress", { workspace_id: "ws-B" })];

  const merged = mergeWorkspaceAuditEvents(existing, incoming, "ws-B", 3);
  assert.deepEqual(merged.map((e) => e.seq), [500, 501, 502], "must drop ws-A events, deduplicate seq 501, keep newer 502, and cap to latest 3");
  assert.ok(merged.every((e) => e.workspace_id === "ws-B"));
});

test("auditReducer: worktree conflict lifecycle events update task progress cleanly", () => {
  let snap = createInitialReplaySnapshot([{ id: "task-a", title: "Task A", status: "done" }, { id: "task-b", title: "Task B", status: "in_review" }]);

  snap = applyAuditEventToSnapshot(
    snap,
    makeEvent(1, "worktree.merge_conflict", { task_id: "task-b", payload: { incoming_task_id: "task-b", counterparty_task_id: "task-a", conflicted_files: ["shared.txt"] } })
  );
  assert.equal(snap.tasks["task-b"].last_progress, "Resolving worktree merge conflict");

  snap = applyAuditEventToSnapshot(
    snap,
    makeEvent(2, "worktree.conflict_party_responded", {
      task_id: "task-a", agent_id: "ag-a", payload: { role: "counterparty", phase: "signoff", summary: "Counterparty verified changes" },
    })
  );
  assert.equal(snap.tasks["task-a"].last_progress, "Counterparty verified changes");

  snap = applyAuditEventToSnapshot(
    snap,
    makeEvent(3, "worktree.merge_conflict_resolved", {
      task_id: "task-b", payload: { incoming_task_id: "task-b", counterparty_task_id: "task-a", summary: "Joint resolution merged cleanly" },
    })
  );
  assert.equal(snap.tasks["task-b"].last_progress, "Joint resolution merged cleanly");

  snap = applyAuditEventToSnapshot(
    snap,
    makeEvent(4, "worktree.merge_conflict_escalated", { task_id: "task-b", payload: { error: "Conflict markers remained after 2 rounds" }, })
  );
  assert.equal(snap.tasks["task-b"].last_progress, "Conflict markers remained after 2 rounds");
});

test("applyAuditEventToTasks & applyAuditEventToRunSteps: immediate child completion, approval, and prerequisite unlock sync", () => {
  let tasks = [
    {
      id: "p-1", workspace_id: "ws-1", title: "Parent", description: "", status: "blocked", priority: 10, isolation_mode: "shared_lock", approval_policy: "none", write_scope: [],
      read_scope: [], context_doc_ids: [], assigned_agent_id: null, parent_task_id: null, kanban_column: "blocked", position_x: 0, position_y: 0, version: 1, metadata: {}, created_at: "2026-11-30T10:00:00Z", updated_at: "2026-11-30T10:00:00Z",
    },
    {
      id: "c-1", workspace_id: "ws-1", title: "Child 1", description: "", status: "running", priority: 5, isolation_mode: "git_worktree", approval_policy: "on_complete",
      write_scope: ["a.ts"], read_scope: [], context_doc_ids: [], assigned_agent_id: "ag-1", parent_task_id: "p-1", kanban_column: "running", position_x: 0, position_y: 0, version: 1, metadata: {}, created_at: "2026-11-30T10:00:00Z", updated_at: "2026-11-30T10:00:00Z",
    },
  ];
  let steps = [{ id: "s-c1", run_id: "run-1", task_id: "c-1", status: "running", agent_id: "ag-1" }, { id: "s-p1", run_id: "run-1", task_id: "p-1", status: "blocked", agent_id: null }];

  // 1. Child submits handoff into in_review
  const handoffEv = makeEvent(10, "task.handoff", {
    run_id: "run-1", task_id: "c-1", agent_id: "ag-1", payload: { status: "in_review", handoff_summary: "Implemented child 1", diff_summary: "a.ts | 12 +" },
  });
  tasks = applyAuditEventToTasks(tasks, handoffEv);
  steps = applyAuditEventToRunSteps(steps, handoffEv, "run-1");
  assert.equal(tasks.find((t) => t.id === "c-1").status, "in_review");
  assert.equal(tasks.find((t) => t.id === "c-1").kanban_column, "in_review");
  assert.equal(steps.find((s) => s.task_id === "c-1").status, "in_review");
  assert.equal(steps.find((s) => s.task_id === "c-1").handoff_summary, "Implemented child 1");

  // 2. Late task.progress must NOT regress in_review back to running
  const lateProgress = makeEvent(11, "task.progress", { run_id: "run-1", task_id: "c-1", payload: { transitioned_to_running: true, message: "late" } });
  tasks = applyAuditEventToTasks(tasks, lateProgress);
  assert.equal(tasks.find((t) => t.id === "c-1").status, "in_review");

  // 3. Approval resolved -> child immediately flips to done
  const approvedEv = makeEvent(12, "approval.resolved", { run_id: "run-1", task_id: "c-1", payload: { kind: "task_completion", status: "approved", task_status: "done" } });
  tasks = applyAuditEventToTasks(tasks, approvedEv);
  steps = applyAuditEventToRunSteps(steps, approvedEv, "run-1");
  assert.equal(tasks.find((t) => t.id === "c-1").status, "done");
  assert.equal(steps.find((s) => s.task_id === "c-1").status, "done");

  // 4. Parent prerequisites unlocked via task.updated -> parent flips to ready immediately
  const unlockEv = makeEvent(13, "task.updated", {
    run_id: "run-1", task_id: "p-1", payload: { status: "ready", previous_status: "blocked", reason: "prerequisites_unlocked" },
  });
  tasks = applyAuditEventToTasks(tasks, unlockEv);
  steps = applyAuditEventToRunSteps(steps, unlockEv, "run-1");
  assert.equal(tasks.find((t) => t.id === "p-1").status, "ready");
  assert.equal(steps.find((s) => s.task_id === "p-1").status, "ready");

  // 5. Parent run.step_completed -> done immediately
  const parentDoneEv = makeEvent(14, "run.step_completed", { run_id: "run-1", task_id: "p-1", payload: { task_status: "done", handoff_summary: "Parent rolled up cleanly" } });
  tasks = applyAuditEventToTasks(tasks, parentDoneEv);
  steps = applyAuditEventToRunSteps(steps, parentDoneEv, "run-1");
  assert.equal(tasks.find((t) => t.id === "p-1").status, "done");
  assert.equal(steps.find((s) => s.task_id === "p-1").status, "done");
});

test("deriveTaskActivities: child worktree merge lifecycle drives parent merging -> conflict -> merged -> optimizing -> done", () => {
  const tasksWhileMerging = [{ id: "p-1", status: "blocked", parent_task_id: null }, { id: "c-1", status: "done", parent_task_id: "p-1" }, { id: "c-2", status: "done", parent_task_id: "p-1" }];
  const activeRuns = [{ id: "run-m1", status: "running" }];

  // Step 1: Child 1 merge_started -> parent enters phase="merging", active=true while still blocked
  const evsStart = [makeEvent(1, "worktree.merge_started", { run_id: "run-m1", task_id: "c-1", payload: { branch: "lokiro/r1/c1", target_branch: "main", parent_task_id: "p-1", merged_child_count: 0, total_child_count: 2 }, })];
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
      run_id: "run-m1", task_id: "c-1", payload: { branch: "lokiro/r1/c1", target_branch: "main", parent_task_id: "p-1", merged_child_count: 0, total_child_count: 2, conflicted_files: ["src/shared.ts"] },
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
      run_id: "run-m1", task_id: "c-1", payload: { parent_task_id: "p-1", merged_child_count: 1, total_child_count: 2, summary: "Resolved cleanly" },
    }),
    makeEvent(4, "worktree.merged", {
      run_id: "run-m1", task_id: "c-1", payload: { branch: "lokiro/r1/c1", target_branch: "main", merge_sha: "abc1234", parent_task_id: "p-1", merged_child_count: 1, total_child_count: 2 },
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
      run_id: "run-m1", task_id: "p-1", payload: { phase: "optimizing", step_role: "parent_rollup", child_task_ids: ["c-1", "c-2"], provider: "antigravity", model: "gemini-pro" },
    }),
  ];
  const tasksParentRunning = [{ id: "p-1", status: "running", parent_task_id: null }, { id: "c-1", status: "done", parent_task_id: "p-1" }, { id: "c-2", status: "done", parent_task_id: "p-1" }];
  const d4 = deriveTaskActivities(evsOptimizing, {}, tasksParentRunning, activeRuns);
  assert.equal(d4.taskActivityById["p-1"].phase, "optimizing");
  assert.equal(d4.taskActivityById["p-1"].stepRole, "parent_rollup");
  assert.equal(d4.taskActivityById["p-1"].active, true);

  // Step 5: Parent completes handoff -> converges cleanly to phase="optimizing", active=false, IDLE
  const evsParentDone = [...evsOptimizing, makeEvent(6, "task.handoff", { run_id: "run-m1", task_id: "p-1", payload: { status: "done", handoff_summary: "Integrated & optimized all children" } })];
  const tasksAllDone = [{ id: "p-1", status: "done", parent_task_id: null }, { id: "c-1", status: "done", parent_task_id: "p-1" }, { id: "c-2", status: "done", parent_task_id: "p-1" }];
  const d5 = deriveTaskActivities(evsParentDone, {}, tasksAllDone, [{ id: "run-m1", status: "completed" }]);
  assert.equal(d5.taskActivityById["p-1"].phase, "optimizing");
  assert.equal(d5.taskActivityById["p-1"].active, false);
  assert.equal(d5.taskActivityById["p-1"].conversationState, "RUN_STATE_IDLE");
});

test("deriveTaskActivities & auditReducer: live worktreeConflicts and merge_failed update parent activity and replay snapshot", () => {
  const tasks = [{ id: "p-2", status: "blocked", parent_task_id: null }, { id: "c-a", status: "done", parent_task_id: "p-2" }];
  const conflicts = [
    {
      id: "conf-1", workspace_id: "ws-1", run_id: "run-c1", incoming_task_id: "c-a", branch: "lokiro/r/ca", target_branch: "main", worktree_path: "/tmp/wt", conflicted_files: ["src/core.ts"], status: "escalated", rounds_attempted: 2, last_error: "Requires human merge guidance", created_at: "2026-11-30T10:00:00Z",
      updated_at: "2026-11-30T10:01:00Z",
    },
  ];

  const derived = deriveTaskActivities([], {}, tasks, [{ id: "run-c1", status: "running" }], conflicts);
  assert.equal(derived.taskActivityById["p-2"].phase, "merging");
  assert.equal(derived.taskActivityById["p-2"].mergeStatus, "escalated");
  assert.equal(derived.taskActivityById["p-2"].active, false);
  assert.deepEqual(derived.taskActivityById["p-2"].conflictedFiles, ["src/core.ts"]);

  // Verify auditReducer records merge_started, merged, and merge_failed onto parent snapshot too
  let snap = createInitialReplaySnapshot([{ id: "p-2", title: "Parent 2", status: "blocked" }, { id: "c-a", title: "Child A", status: "done" }]);
  snap = applyAuditEventToSnapshot(
    snap,
    makeEvent(1, "worktree.merge_started", {
      task_id: "c-a", payload: { branch: "lokiro/r/ca", target_branch: "main", parent_task_id: "p-2", merged_child_count: 0, total_child_count: 1 },
    })
  );
  assert.equal(snap.tasks["p-2"].phase, "merging");
  assert.equal(snap.tasks["p-2"].merge_status, "merging");

  snap = applyAuditEventToSnapshot(
    snap,
    makeEvent(2, "worktree.merge_failed", { task_id: "c-a", payload: { branch: "lokiro/r/ca", target_branch: "main", parent_task_id: "p-2", error: "git merge failed" } })
  );
  assert.equal(snap.tasks["p-2"].merge_status, "failed");
  assert.equal(snap.tasks["p-2"].last_progress, "git merge failed");
});

test("workspace selection persistence & URL sync: prefers URL ?workspace, then current, then localStorage, then first workspace", () => {
  const backing = new Map();
  const storage = { getItem: (k) => (backing.has(k) ? backing.get(k) : null), setItem: (k, v) => backing.set(k, String(v)), removeItem: (k) => backing.delete(k) };

  assert.equal(readPersistedWorkspaceId(storage), null);
  persistActiveWorkspaceId("ws-beta", storage);
  assert.equal(backing.get(ACTIVE_WORKSPACE_STORAGE_KEY), "ws-beta");
  assert.equal(readPersistedWorkspaceId(storage), "ws-beta");

  const workspaces = [{ id: "ws-alpha" }, { id: "ws-beta" }, { id: "ws-gamma" }];

  // URL ?workspace=<id> takes highest priority over localStorage & in-memory current
  assert.equal(readWorkspaceIdFromSearch("?tab=board&workspace=ws-gamma"), "ws-gamma");
  assert.equal(resolveInitialWorkspaceId(workspaces, { urlWorkspaceId: "ws-gamma", currentId: "ws-alpha", storedWorkspaceId: readPersistedWorkspaceId(storage) }), "ws-gamma");

  // Stale/unknown URL workspace falls back to stored workspace before first workspace
  assert.equal(resolveInitialWorkspaceId(workspaces, { urlWorkspaceId: "ws-deleted", currentId: "", storedWorkspaceId: readPersistedWorkspaceId(storage) }), "ws-beta");

  // Empty URL and missing stored workspace falls back to first workspace
  persistActiveWorkspaceId("", storage);
  assert.equal(readPersistedWorkspaceId(storage), null);
  assert.equal(resolveInitialWorkspaceId(workspaces, { urlWorkspaceId: null, currentId: "ws-missing", storedWorkspaceId: readPersistedWorkspaceId(storage) }), "ws-alpha");

  // URL builder preserves existing query params & hash while updating ?workspace
  assert.equal(
    buildWorkspaceUrl("http://127.0.0.1:7420/?tab=board#section-1", "ws-beta"),
    "/?tab=board&workspace=ws-beta#section-1"
  );
  assert.equal(
    buildWorkspaceUrl("http://127.0.0.1:7420/?workspace=ws-alpha&tab=board", "ws-gamma"),
    "/?workspace=ws-gamma&tab=board"
  );
  assert.equal(
    buildWorkspaceUrl("http://127.0.0.1:7420/?workspace=ws-alpha&tab=board", ""),
    "/?tab=board"
  );
});

test("computeWorkspaceSummary & pruneWorkspaceSummaries: computes per-workspace counts and filters cross-workspace records", () => {
  const tasks = [
    { workspace_id: "ws-A", status: "ready" }, { workspace_id: "ws-A", status: "running" }, { workspace_id: "ws-A", status: "claimed" }, { workspace_id: "ws-A", status: "in_review" }, { workspace_id: "ws-A", status: "done" },
    { workspace_id: "ws-B", status: "running" }, // must be ignored for ws-A
  ];
  const runs = [
    { workspace_id: "ws-A", status: "running" }, { workspace_id: "ws-A", status: "waiting_approval" }, { workspace_id: "ws-A", status: "completed" },
    { workspace_id: "ws-B", status: "running" }, // must be ignored for ws-A
  ];
  const approvals = [
    { workspace_id: "ws-A", status: "pending" }, { workspace_id: "ws-A", status: "approved" }, { workspace_id: "ws-A", status: "pending" },
    { workspace_id: "ws-B", status: "pending" }, // must be ignored for ws-A
  ];

  const summaryA = computeWorkspaceSummary("ws-A", tasks, runs, approvals, "2026-11-30T12:00:00Z");
  assert.deepEqual(summaryA, { workspaceId: "ws-A", totalTasks: 5, runningTasks: 2, inReviewTasks: 1, doneTasks: 1, activeRuns: 2, pendingApprovals: 2, updatedAt: "2026-11-30T12:00:00Z" });

  const summaryB = computeWorkspaceSummary("ws-B", tasks, runs, approvals);
  assert.equal(summaryB.totalTasks, 1);
  assert.equal(summaryB.runningTasks, 1);
  assert.equal(summaryB.activeRuns, 1);
  assert.equal(summaryB.pendingApprovals, 1);

  const pruned = pruneWorkspaceSummaries({ "ws-A": summaryA, "ws-B": summaryB }, ["ws-A"]);
  assert.deepEqual(Object.keys(pruned), ["ws-A"]);
});

test("workspace identity helpers: deterministic accent color, initials, and root_path summary formatting", () => {
  const a1 = getWorkspaceAccent("a22f8360-43f3-454e-83ac-7bb0b067fa7d");
  const a2 = getWorkspaceAccent("a22f8360-43f3-454e-83ac-7bb0b067fa7d");
  assert.deepEqual(a1, a2);
  assert.ok(WORKSPACE_ACCENTS.some((entry) => entry.key === a1.key));
  assert.ok(a1.dotClass.startsWith("bg-"));

  assert.equal(getWorkspaceInitials("lokiro-core"), "LC");
  assert.equal(getWorkspaceInitials("backend"), "BA");
  assert.equal(getWorkspaceInitials(""), "W");

  assert.equal(formatWorkspacePathSummary("/Users/lokinko/code_repo/lokiro"), "…/code_repo/lokiro");
  assert.equal(formatWorkspacePathSummary("D:\\workspace\\client\\web-app"), "…/client/web-app");
  assert.equal(formatWorkspacePathSummary("."), ".");
  assert.equal(formatWorkspacePathSummary("/srv/app"), "/srv/app");
});

test("createWorkspaceSwitchResetState: clears all workspace-local UI and data state without cross-space leakage", () => {
  const resetA = createWorkspaceSwitchResetState();
  const resetB = createWorkspaceSwitchResetState();

  assert.equal(resetA.hydratedWorkspaceId, "");
  assert.deepEqual(resetA.tasks, []);
  assert.deepEqual(resetA.edges, []);
  assert.deepEqual(resetA.worktreeConflicts, []);
  assert.equal(resetA.compileModalEntryIds, null);
  assert.equal(resetA.selectedTaskId, null);
  assert.equal(resetA.lastCompiledPlan, null);
  assert.deepEqual(resetA.decomposingTaskIds, {});
  assert.deepEqual(resetA.summarizingApprovalIds, {});
  assert.equal(resetA.summarizingAllApprovals, false);
  assert.equal(resetA.connectors, null);
  assert.equal(resetA.liveDashboard, null);
  assert.equal(resetA.dashboardLoading, false);
  assert.equal(resetA.dashboardError, null);

  // Fresh container instances prevent accidental mutation sharing across switches
  assert.notEqual(resetA.worktreeConflicts, resetB.worktreeConflicts);
  assert.notEqual(resetA.summarizingApprovalIds, resetB.summarizingApprovalIds);
  assert.notEqual(resetA.decomposingTaskIds, resetB.decomposingTaskIds);

  // Regression guard: ensure useLokiroStore.beginWorkspaceSwitch applies the reset for modal/conflict/summarizer states
  const storeSource = fs.readFileSync(path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../src/state/useLokiroStore.ts"), "utf8");
  const beginSwitchMatch = storeSource.match(/const beginWorkspaceSwitch = useCallback\([\s\S]*?\n  \);/);
  assert.ok(beginSwitchMatch, "beginWorkspaceSwitch should exist in useLokiroStore.ts");
  const body = beginSwitchMatch[0];
  assert.ok(body.includes("createWorkspaceSwitchResetState()"));
  assert.ok(body.includes("setCompileModalEntryIds(reset.compileModalEntryIds)"));
  assert.ok(body.includes("setWorktreeConflicts(reset.worktreeConflicts)"));
  assert.ok(body.includes("setSummarizingApprovalIds(reset.summarizingApprovalIds)"));
  assert.ok(body.includes("setSummarizingAllApprovals(reset.summarizingAllApprovals)"));
});

test("run.step_stalled syncs task, run step, and live activity immediately without stale running badges", () => {
  const tasks = [
    {
      id: "t-stalled", workspace_id: "ws-1", title: "Hung Worker", description: "", status: "running", priority: 10, isolation_mode: "git_worktree", approval_policy: "on_complete",
      write_scope: ["src/**"], read_scope: [], context_doc_ids: [], assigned_agent_id: "ag-hung", parent_task_id: null, kanban_column: "running", position_x: 0, position_y: 0, version: 1, metadata: {}, created_at: "2026-12-02T10:00:00Z", updated_at: "2026-12-02T10:00:00Z",
    },
  ];
  const steps = [{ id: "s-1", run_id: "run-1", task_id: "t-stalled", status: "running", agent_id: "ag-hung" }];
  const stallEv = makeEvent(20, "run.step_stalled", {
    run_id: "run-1", task_id: "t-stalled", payload: { reason: "No activity for 1200s; aborted and checkpointed" },
  });

  const nextTasks = applyAuditEventToTasks(tasks, stallEv);
  const nextSteps = applyAuditEventToRunSteps(steps, stallEv, "run-1");
  assert.equal(nextTasks[0].status, "ready");
  assert.equal(nextTasks[0].kanban_column, "ready");
  assert.equal(nextTasks[0].assigned_agent_id, null);
  assert.equal(nextSteps[0].status, "ready");
  assert.equal(nextSteps[0].agent_id, null);
  assert.equal(nextSteps[0].error_message, "No activity for 1200s; aborted and checkpointed");

  const events = [
    makeEvent(10, "orchestrator.step_dispatched", { run_id: "run-1", task_id: "t-stalled", payload: { provider: "antigravity" } }),
    stallEv,
  ];
  const { taskActivityById } = deriveTaskActivities(events, {}, nextTasks, [{ id: "run-1", status: "running" }]);
  assert.equal(taskActivityById["t-stalled"].active, false);
  assert.equal(taskActivityById["t-stalled"].conversationState, "RUN_STATE_IDLE");
  assert.equal(taskActivityById["t-stalled"].message, "No activity for 1200s; aborted and checkpointed");
});

test("sumRecoveryReportActions counts aborted_stalled_steps alongside standard recovery fields", () => {
  assert.equal(sumRecoveryReportActions(null), 0);
  assert.equal(
    sumRecoveryReportActions({
      aborted_stalled_steps: 2,
      reset_steps: 2,
      reattached_steps: 1,
      finalized_decomposes: 0,
      reattached_decomposes: 0,
      retried_decomposes: 0,
      completed_empty_runs: 0,
      expired_approvals: 1,
    }),
    6
  );
});

test("applyOfflineResumeRunState reopens failed and cancelled runs in DAG mode while preserving done and in_review steps/tasks", () => {
  const runs = [
    {
      id: "run-fail",
      workspace_id: "ws-1",
      plan_hash: "h1",
      compiled_plan: {
        tasks: [
          { task_id: "t-done", isolation_mode: "git_worktree", write_scope: [], is_leaf: true, depends_on_task_ids: [] },
          { task_id: "t-failed", isolation_mode: "git_worktree", write_scope: [], is_leaf: true, depends_on_task_ids: [] },
          { task_id: "t-review", isolation_mode: "git_worktree", write_scope: [], is_leaf: true, depends_on_task_ids: [] },
          { task_id: "t-parent", isolation_mode: "git_worktree", write_scope: [], is_leaf: false, depends_on_task_ids: ["t-done", "t-failed"] },
          { task_id: "t-ready-rollup", isolation_mode: "git_worktree", write_scope: [], is_leaf: false, depends_on_task_ids: ["t-done"] },
          { task_id: "t-review-parent", isolation_mode: "git_worktree", write_scope: [], is_leaf: false, depends_on_task_ids: ["t-review"] },
        ],
      },
      status: "failed",
      triggered_by: "human_director",
      started_at: "2026-12-02T10:00:00Z",
      finished_at: "2026-12-02T10:05:00Z",
      created_at: "2026-12-02T10:00:00Z",
    },
    {
      id: "run-cancel",
      workspace_id: "ws-1",
      plan_hash: "h2",
      compiled_plan: { tasks: [] },
      status: "cancelled",
      triggered_by: "human_director",
      started_at: "2026-12-02T10:00:00Z",
      finished_at: "2026-12-02T10:06:00Z",
      created_at: "2026-12-02T10:00:00Z",
    },
  ];
  const steps = [
    { id: "s1", run_id: "run-fail", task_id: "t-done", status: "done", agent_id: "ag-1", finished_at: "2026-12-02T10:01:00Z" },
    { id: "s2", run_id: "run-fail", task_id: "t-failed", status: "failed", agent_id: "ag-2", error_message: "timeout", finished_at: "2026-12-02T10:05:00Z" },
    { id: "s3", run_id: "run-fail", task_id: "t-review", status: "in_review", agent_id: "ag-3", finished_at: null },
    { id: "s4", run_id: "run-fail", task_id: "t-parent", status: "cancelled", agent_id: null, finished_at: "2026-12-02T10:05:00Z" },
    { id: "s5", run_id: "run-fail", task_id: "t-ready-rollup", status: "cancelled", agent_id: null, finished_at: "2026-12-02T10:05:00Z" },
    { id: "s6", run_id: "run-fail", task_id: "t-review-parent", status: "cancelled", agent_id: null, finished_at: "2026-12-02T10:05:00Z" },
  ];
  const tasks = [
    { id: "t-done", status: "done", kanban_column: "done", assigned_agent_id: "ag-1" },
    { id: "t-failed", status: "failed", kanban_column: "failed", assigned_agent_id: "ag-2" },
    { id: "t-review", status: "in_review", kanban_column: "in_review", assigned_agent_id: "ag-3" },
    { id: "t-parent", status: "blocked", kanban_column: "blocked", assigned_agent_id: null },
    { id: "t-ready-rollup", status: "blocked", kanban_column: "blocked", assigned_agent_id: null },
    { id: "t-review-parent", status: "blocked", kanban_column: "blocked", assigned_agent_id: null },
  ];

  const resumed = applyOfflineResumeRunState("run-fail", runs, steps, tasks);
  const targetRun = resumed.runs.find((r) => r.id === "run-fail");
  assert.equal(targetRun.status, "running");
  assert.equal("current_wave" in targetRun, false);
  assert.equal(targetRun.finished_at, undefined);
  assert.equal(resumed.runs.find((r) => r.id === "run-cancel").status, "cancelled");

  assert.equal(resumed.runSteps.find((s) => s.task_id === "t-done").status, "done");
  assert.equal(resumed.runSteps.find((s) => s.task_id === "t-failed").status, "ready");
  assert.equal(resumed.runSteps.find((s) => s.task_id === "t-failed").error_message, null);
  assert.equal(resumed.runSteps.find((s) => s.task_id === "t-review").status, "in_review");
  assert.equal(resumed.runSteps.find((s) => s.task_id === "t-parent").status, "blocked");
  assert.equal(resumed.runSteps.find((s) => s.task_id === "t-ready-rollup").status, "ready");
  assert.equal(resumed.runSteps.find((s) => s.task_id === "t-review-parent").status, "blocked");

  assert.equal(resumed.tasks.find((t) => t.id === "t-done").status, "done");
  assert.equal(resumed.tasks.find((t) => t.id === "t-failed").status, "ready");
  assert.equal(resumed.tasks.find((t) => t.id === "t-failed").assigned_agent_id, null);
  assert.equal(resumed.tasks.find((t) => t.id === "t-review").status, "in_review");
  assert.equal(resumed.tasks.find((t) => t.id === "t-parent").status, "blocked");
  assert.equal(resumed.tasks.find((t) => t.id === "t-ready-rollup").status, "ready");
  assert.equal(resumed.tasks.find((t) => t.id === "t-review-parent").status, "blocked");
});
