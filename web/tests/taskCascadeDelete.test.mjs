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

const { collectCascadeDeleteTaskIds, countCascadeDescendants } = await import(
  "../src/utils/taskHierarchy.ts"
);
const { createInitialReplaySnapshot, applyAuditEventToSnapshot } = await import(
  "../src/state/auditReducer.ts"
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
    actor: "human_director",
    payload: {},
    created_at: `2026-12-01T10:00:${String(seq).padStart(2, "0")}Z`,
    ...overrides,
  };
}

test("collectCascadeDeleteTaskIds: cascades multi-level tree including cancelled children and pure-edge branches", () => {
  const tasks = [
    { id: "root", parent_task_id: null },
    { id: "child-1", parent_task_id: "root" },
    { id: "grandchild-1", parent_task_id: "child-1" },
    { id: "cancelled-child", parent_task_id: "root" },
    { id: "edge-child", parent_task_id: null },
    { id: "edge-grandchild", parent_task_id: null },
    { id: "detached-child", parent_task_id: null },
  ];
  const edges = [
    { from_task_id: "root", to_task_id: "child-1" },
    { from_task_id: "child-1", to_task_id: "grandchild-1" },
    { from_task_id: "root", to_task_id: "cancelled-child" },
    { from_task_id: "root", to_task_id: "edge-child" },
    { from_task_id: "edge-child", to_task_id: "edge-grandchild" },
  ];

  const deleted = collectCascadeDeleteTaskIds("root", tasks, edges);
  assert.deepEqual(deleted, [
    "root",
    "child-1",
    "grandchild-1",
    "cancelled-child",
    "edge-child",
    "edge-grandchild",
  ]);
  assert.equal(countCascadeDescendants("root", tasks, edges), 5);
  assert.equal(countCascadeDescendants("detached-child", tasks, edges), 0);
});

test("collectCascadeDeleteTaskIds: protects diamond shared node on single-parent delete, cascades on common-ancestor delete", () => {
  const tasks = [
    { id: "top", parent_task_id: null },
    { id: "p1", parent_task_id: null },
    { id: "p2", parent_task_id: null },
    { id: "shared", parent_task_id: null },
  ];
  const edges = [
    { from_task_id: "top", to_task_id: "p1" },
    { from_task_id: "top", to_task_id: "p2" },
    { from_task_id: "p1", to_task_id: "shared" },
    { from_task_id: "p2", to_task_id: "shared" },
  ];

  // Deleting p1 alone leaves p2 alive -> shared must be preserved.
  assert.deepEqual(collectCascadeDeleteTaskIds("p1", tasks, edges), ["p1"]);
  assert.equal(countCascadeDescendants("p1", tasks, edges), 0);

  // Deleting top removes both p1 and p2 -> shared has no surviving parent and must cascade too.
  assert.deepEqual(collectCascadeDeleteTaskIds("top", tasks, edges), [
    "top",
    "p1",
    "p2",
    "shared",
  ]);
  assert.equal(countCascadeDescendants("top", tasks, edges), 3);
});

test("collectCascadeDeleteTaskIds: terminates safely on edge cycles, parent_task_id cycles, and self-loops", () => {
  // Mutual 2-cycle a -> b -> a
  const twoCycleTasks = [
    { id: "a", parent_task_id: null },
    { id: "b", parent_task_id: null },
  ];
  const twoCycleEdges = [
    { from_task_id: "a", to_task_id: "b" },
    { from_task_id: "b", to_task_id: "a" },
    { from_task_id: "a", to_task_id: "a" },
  ];
  assert.deepEqual(collectCascadeDeleteTaskIds("a", twoCycleTasks, twoCycleEdges), ["a", "b"]);

  // Attached cycle a -> b, b -> c, c -> b
  const attachedTasks = [
    { id: "a", parent_task_id: null },
    { id: "b", parent_task_id: null },
    { id: "c", parent_task_id: null },
  ];
  const attachedEdges = [
    { from_task_id: "a", to_task_id: "b" },
    { from_task_id: "b", to_task_id: "c" },
    { from_task_id: "c", to_task_id: "b" },
  ];
  assert.deepEqual(collectCascadeDeleteTaskIds("a", attachedTasks, attachedEdges), ["a"]);

  // parent_task_id cycle
  const parentCycleTasks = [
    { id: "p1", parent_task_id: "p2" },
    { id: "p2", parent_task_id: "p1" },
  ];
  assert.deepEqual(collectCascadeDeleteTaskIds("p1", parentCycleTasks, []), ["p1", "p2"]);
});

test("auditReducer: cascade task.deleted cleans up tasks, leases, busy agents, and approvals idempotently", () => {
  let snap = createInitialReplaySnapshot([
    { id: "parent", title: "Parent", status: "blocked" },
    { id: "child", title: "Child", status: "running" },
    { id: "grandchild", title: "Grandchild", status: "in_review" },
    { id: "keep", title: "Surviving", status: "running" },
  ]);

  // Seed active agents, leases, and pending approvals on child/grandchild and surviving task.
  snap = applyAuditEventToSnapshot(
    snap,
    makeEvent(1, "task.claimed", { task_id: "child", agent_id: "ag-child" })
  );
  snap = applyAuditEventToSnapshot(
    snap,
    makeEvent(2, "lease.acquired", {
      task_id: "child",
      agent_id: "ag-child",
      payload: { lease_id: "lease-child", glob_pattern: "src/child.ts" },
    })
  );
  snap = applyAuditEventToSnapshot(
    snap,
    makeEvent(3, "approval.requested", {
      task_id: "grandchild",
      payload: { approval_id: "app-gc", kind: "command_execution", title: "Run cmd" },
    })
  );
  snap = applyAuditEventToSnapshot(
    snap,
    makeEvent(4, "task.claimed", { task_id: "keep", agent_id: "ag-keep" })
  );
  snap = applyAuditEventToSnapshot(
    snap,
    makeEvent(5, "lease.acquired", {
      task_id: "keep",
      agent_id: "ag-keep",
      payload: { lease_id: "lease-keep", glob_pattern: "src/keep.ts" },
    })
  );
  snap = applyAuditEventToSnapshot(
    snap,
    makeEvent(6, "approval.requested", {
      task_id: "keep",
      payload: { approval_id: "app-keep", kind: "task_completion", title: "Keep approval" },
    })
  );

  // Single root event with deleted_task_ids payload cleans up the whole subtree.
  snap = applyAuditEventToSnapshot(
    snap,
    makeEvent(7, "task.deleted", {
      task_id: "parent",
      payload: {
        task_id: "parent",
        title: "Parent",
        deleted_task_ids: ["parent", "child", "grandchild"],
        cascaded_child_ids: ["child", "grandchild"],
      },
    })
  );

  assert.equal(snap.tasks["parent"], undefined);
  assert.equal(snap.tasks["child"], undefined);
  assert.equal(snap.tasks["grandchild"], undefined);
  assert.ok(snap.tasks["keep"]);

  assert.equal(snap.activeLeases["lease-child"], undefined);
  assert.ok(snap.activeLeases["lease-keep"]);

  assert.equal(snap.agents["ag-child"].status, "idle");
  assert.equal(snap.agents["ag-keep"].status, "busy");

  assert.equal(snap.pendingApprovals["app-gc"], undefined);
  assert.ok(snap.pendingApprovals["app-keep"]);

  // Replaying per-node cascaded task.deleted events afterwards must remain completely idempotent.
  snap = applyAuditEventToSnapshot(
    snap,
    makeEvent(8, "task.deleted", {
      task_id: "child",
      payload: { task_id: "child", title: "Child", cascaded_from_task_id: "parent" },
    })
  );
  snap = applyAuditEventToSnapshot(
    snap,
    makeEvent(9, "task.deleted", {
      task_id: "grandchild",
      payload: { task_id: "grandchild", title: "Grandchild", cascaded_from_task_id: "parent" },
    })
  );

  assert.equal(snap.tasks["child"], undefined);
  assert.equal(snap.tasks["grandchild"], undefined);
  assert.ok(snap.tasks["keep"]);
  assert.equal(snap.agents["ag-keep"].status, "busy");
  assert.ok(snap.activeLeases["lease-keep"]);
  assert.ok(snap.pendingApprovals["app-keep"]);
});
