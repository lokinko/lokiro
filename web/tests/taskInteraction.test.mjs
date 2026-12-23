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
      if (fs.existsSync(candidate)) {
        return { url: pathToFileURL(candidate).href, shortCircuit: true };
      }
    }
    return nextResolve(specifier, context);
  },
});

const {
  CANVAS_ZOOM_DEFAULT,
  CANVAS_ZOOM_MAX,
  CANVAS_ZOOM_MIN,
  buildLinearTreeTaskOrder,
  clampCanvasZoom,
  computeFitCanvasZoom,
  isContextDocDirty,
  isEditableKeyboardTarget,
  isTaskFormDirty,
  resolveAdjacentTaskId,
  stepCanvasZoom,
  taskNodeToFormDraft,
} = await import("../src/utils/taskInteraction.ts");

function makeTask(overrides = {}) {
  return {
    id: "task-1",
    workspace_id: "ws-1",
    title: "Optimize Tree Interaction",
    description: "Add pan/zoom and dirty state checks",
    status: "ready",
    priority: 10,
    isolation_mode: "git_worktree",
    approval_policy: "on_complete",
    discovery_policy: {
      mode: "up_down_only",
      allowed_peer_ids: [],
      allowed_channels: ["group:ui"],
      max_messages_per_run: 25,
      allow_direct_peer_messaging: false,
    },
    write_scope: ["web/src/**"],
    read_scope: ["docs/**"],
    context_doc_ids: ["doc-1"],
    assigned_agent_id: null,
    preferred_provider: "antigravity",
    created_by_type: "human",
    created_by_id: "human_director",
    parent_task_id: null,
    kanban_column: "ready",
    position_x: 0,
    position_y: 0,
    version: 3,
    metadata: {
      acceptance_criteria: "All unit tests green",
      role_tag: "frontend",
      runtime_hint: "antigravity_conversation",
      connector_profile_id: "prof-1",
      model: "gemini-pro-orchestrator-neon",
      effort: "high",
      group_id: "ui",
      allowed_roles: ["reviewer"],
    },
    created_at: "2026-12-01T10:00:00Z",
    updated_at: "2026-12-01T10:00:00Z",
    ...overrides,
  };
}

test("canvas zoom clamp, step, and fit helpers enforce [0.6, 1.3] bounds without float drift", () => {
  assert.equal(clampCanvasZoom(0.2), CANVAS_ZOOM_MIN);
  assert.equal(clampCanvasZoom(2.5), CANVAS_ZOOM_MAX);
  assert.equal(clampCanvasZoom(Number.NaN), CANVAS_ZOOM_DEFAULT);
  assert.equal(clampCanvasZoom(Number.POSITIVE_INFINITY), CANVAS_ZOOM_DEFAULT);
  assert.equal(clampCanvasZoom(0.954), 0.95);

  // Repeated stepping must not drift to 1.2000000000000002 or exceed max
  let zoom = CANVAS_ZOOM_DEFAULT;
  zoom = stepCanvasZoom(zoom, "in");
  assert.equal(zoom, 1.1);
  zoom = stepCanvasZoom(zoom, "in");
  assert.equal(zoom, 1.2);
  zoom = stepCanvasZoom(zoom, "in");
  assert.equal(zoom, 1.3);
  zoom = stepCanvasZoom(zoom, "in");
  assert.equal(zoom, 1.3);

  zoom = stepCanvasZoom(zoom, "reset");
  assert.equal(zoom, 1.0);

  for (let i = 0; i < 10; i += 1) {
    zoom = stepCanvasZoom(zoom, "out");
  }
  assert.equal(zoom, CANVAS_ZOOM_MIN);

  // Fit-to-viewport caps at 100% for small content, scales down for wide content, clamps at 60% for huge content
  assert.equal(computeFitCanvasZoom(1000, 800, 400, 300), 1.0);
  assert.equal(computeFitCanvasZoom(1000, 800, 1200, 500, 40), 0.8);
  assert.equal(computeFitCanvasZoom(800, 600, 4000, 2000, 40), CANVAS_ZOOM_MIN);
  assert.equal(computeFitCanvasZoom(0, 600, 1000, 500), CANVAS_ZOOM_DEFAULT);
});

test("buildLinearTreeTaskOrder handles DFS order, collapse, search filter, cycles, and shared references", () => {
  const childrenByParent = new Map([
    ["root-a", ["a-1", "a-2"]],
    ["a-1", ["a-1-1"]],
    ["a-2", ["shared-leaf"]],
    ["root-b", ["shared-leaf", "b-1"]],
    ["shared-leaf", ["shared-child"]],
  ]);
  const primaryParentByChild = new Map([
    ["a-1", "root-a"],
    ["a-2", "root-a"],
    ["a-1-1", "a-1"],
    ["shared-leaf", "a-2"],
    ["shared-child", "shared-leaf"],
    ["b-1", "root-b"],
  ]);

  // Full expanded order: shared-leaf appears once under its primary parent (a-2), not duplicated under root-b
  const full = buildLinearTreeTaskOrder({
    rootIds: ["root-a", "root-b"],
    childrenByParent,
    primaryParentByChild,
  });
  assert.deepEqual(full, ["root-a", "a-1", "a-1-1", "a-2", "shared-leaf", "shared-child", "root-b", "b-1"]);

  // Collapsing a-1 hides a-1-1
  const collapsed = buildLinearTreeTaskOrder({
    rootIds: ["root-a", "root-b"],
    childrenByParent,
    collapsedIds: new Set(["a-1", "a-2"]),
    primaryParentByChild,
  });
  assert.deepEqual(collapsed, ["root-a", "a-1", "a-2", "root-b", "shared-leaf", "b-1"]);

  // Search filter restricts visible nodes cleanly
  const filtered = buildLinearTreeTaskOrder({
    rootIds: ["root-a", "root-b"],
    childrenByParent,
    visibleIds: new Set(["root-a", "a-1", "a-1-1"]),
    primaryParentByChild,
  });
  assert.deepEqual(filtered, ["root-a", "a-1", "a-1-1"]);

  // Cycle protection prevents infinite traversal
  const cyclic = buildLinearTreeTaskOrder({
    rootIds: ["c-1"],
    childrenByParent: {
      "c-1": ["c-2"],
      "c-2": ["c-1", "c-3"],
      "c-3": [],
    },
  });
  assert.deepEqual(cyclic, ["c-1", "c-2", "c-3"]);
});

test("resolveAdjacentTaskId navigates cleanly and handles empty/unselected/boundary states", () => {
  const order = ["t1", "t2", "t3"];
  assert.equal(resolveAdjacentTaskId([], "t1", "next"), null);
  assert.equal(resolveAdjacentTaskId(order, null, "next"), "t1");
  assert.equal(resolveAdjacentTaskId(order, null, "prev"), "t3");
  assert.equal(resolveAdjacentTaskId(order, "missing", "next"), "t1");
  assert.equal(resolveAdjacentTaskId(order, "t1", "prev"), "t1");
  assert.equal(resolveAdjacentTaskId(order, "t1", "next"), "t2");
  assert.equal(resolveAdjacentTaskId(order, "t2", "next"), "t3");
  assert.equal(resolveAdjacentTaskId(order, "t3", "next"), "t3");
  assert.equal(resolveAdjacentTaskId(order, "t3", "prev"), "t2");
});

test("isTaskFormDirty detects edits across scalar, metadata, discovery, and array fields accurately", () => {
  const task = makeTask();
  const baseDraft = taskNodeToFormDraft(task);

  assert.equal(isTaskFormDirty(task, baseDraft), false);
  assert.equal(isTaskFormDirty(task, { ...baseDraft, title: "Updated Title" }), true);
  assert.equal(isTaskFormDirty(task, { ...baseDraft, description: "New description" }), true);
  assert.equal(isTaskFormDirty(task, { ...baseDraft, status: "in_review" }), true);
  assert.equal(baseDraft.priorityLevel, "P3");
  assert.equal(baseDraft.schedule, null);
  assert.equal(isTaskFormDirty(task, { ...baseDraft, priority: 20 }), true);
  assert.equal(isTaskFormDirty(task, { ...baseDraft, priorityLevel: "P0" }), true);
  assert.equal(
    isTaskFormDirty(task, {
      ...baseDraft,
      schedule: { enabled: true, kind: "cron", cron_expr: "0 9 * * *", timezone: "UTC" },
    }),
    true
  );
  assert.equal(isTaskFormDirty(task, { ...baseDraft, isolationMode: "shared_lock" }), true);
  assert.equal(isTaskFormDirty(task, { ...baseDraft, approvalPolicy: "always" }), true);
  assert.equal(isTaskFormDirty(task, { ...baseDraft, preferredProvider: "codex" }), true);
  assert.equal(isTaskFormDirty(task, { ...baseDraft, acceptanceCriteria: "Updated AC" }), true);
  assert.equal(isTaskFormDirty(task, { ...baseDraft, roleTag: "fullstack" }), true);
  assert.equal(isTaskFormDirty(task, { ...baseDraft, modelOverride: "codex/gpt-6.2-sol" }), true);
  assert.equal(isTaskFormDirty(task, { ...baseDraft, effortOverride: "medium" }), true);
  assert.equal(isTaskFormDirty(task, { ...baseDraft, writeScope: ["web/src/**", "web/tests/**"] }), true);
  assert.equal(isTaskFormDirty(task, { ...baseDraft, readScope: [] }), true);
  assert.equal(isTaskFormDirty(task, { ...baseDraft, contextDocIds: ["doc-1", "doc-2"] }), true);
  assert.equal(isTaskFormDirty(task, { ...baseDraft, discMode: "workspace_wide" }), true);
  assert.equal(isTaskFormDirty(task, { ...baseDraft, groupId: "core" }), true);
  assert.equal(isTaskFormDirty(task, { ...baseDraft, maxMessages: 50 }), true);
  assert.equal(isTaskFormDirty(task, { ...baseDraft, allowedRoles: ["reviewer", "qa"] }), true);
  assert.equal(isTaskFormDirty(task, { ...baseDraft, allowDirectPeer: true }), true);
  assert.equal(baseDraft.subagentAssist, true);
  assert.equal(baseDraft.subagentMaxParallel, 4);
  assert.equal(isTaskFormDirty(task, { ...baseDraft, subagentAssist: false }), true);
  assert.equal(isTaskFormDirty(task, { ...baseDraft, subagentMaxParallel: 6 }), true);

  // Restoring to baseline clears dirty state
  assert.equal(
    isTaskFormDirty(task, { ...baseDraft, writeScope: ["web/src/**"], allowedRoles: ["reviewer"] }),
    false
  );
});

test("isContextDocDirty compares doc title and content safely", () => {
  const doc = { title: "Architecture Spec", content: "# Overview\nDetails" };
  assert.equal(isContextDocDirty(null, { title: "Any", content: "Any" }), false);
  assert.equal(isContextDocDirty(doc, { title: "Architecture Spec", content: "# Overview\nDetails" }), false);
  assert.equal(isContextDocDirty(doc, { title: "Architecture Spec v2", content: "# Overview\nDetails" }), true);
  assert.equal(isContextDocDirty(doc, { title: "Architecture Spec", content: "# Overview\nUpdated" }), true);
});

test("isEditableKeyboardTarget identifies editable controls and ignores non-editable nodes", () => {
  assert.equal(isEditableKeyboardTarget(null), false);
  assert.equal(isEditableKeyboardTarget({ tagName: "DIV" }), false);
  assert.equal(isEditableKeyboardTarget({ tagName: "BUTTON" }), false);
  assert.equal(isEditableKeyboardTarget({ tagName: "INPUT" }), true);
  assert.equal(isEditableKeyboardTarget({ tagName: "textarea" }), true);
  assert.equal(isEditableKeyboardTarget({ tagName: "SELECT" }), true);
  assert.equal(isEditableKeyboardTarget({ tagName: "DIV", isContentEditable: true }), true);
  assert.equal(
    isEditableKeyboardTarget({ tagName: "SPAN", getAttribute: (k) => (k === "contenteditable" ? "true" : null) }),
    true
  );
  assert.equal(
    isEditableKeyboardTarget({ tagName: "SPAN", closest: () => ({ tagName: "DIV" }) }),
    true
  );
});
