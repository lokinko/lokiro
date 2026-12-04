import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { registerHooks } from "node:module";
import { fileURLToPath, pathToFileURL } from "node:url";

// Resolve extensionless relative TS imports for Node's native TypeScript test runner.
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

const { isTurboReviewer, normalizeRunMode, parseTurboReviewerLabel } = await import(
  "../src/utils/runMode.ts"
);
const { applyAuditEventToSnapshot, createInitialReplaySnapshot } = await import(
  "../src/state/auditReducer.ts"
);
const { buildCompiledPlanPreview } = await import("../src/utils/compiledPlanPreview.ts");
const { createDemoSnapshot } = await import("../src/state/demoData.ts");

test("normalizeRunMode falls back safely to default and turbo reviewer helpers parse labels", () => {
  assert.equal(normalizeRunMode(undefined), "default");
  assert.equal(normalizeRunMode(null), "default");
  assert.equal(normalizeRunMode(""), "default");
  assert.equal(normalizeRunMode("fast"), "default");
  assert.equal(normalizeRunMode("default"), "default");
  assert.equal(normalizeRunMode("turbo"), "turbo");

  assert.equal(isTurboReviewer(null), false);
  assert.equal(isTurboReviewer("human_director"), false);
  assert.equal(isTurboReviewer("turbo_reviewer:antigravity/gemini-4-neon"), true);
  assert.equal(
    parseTurboReviewerLabel("turbo_reviewer:antigravity/gemini-4-neon"),
    "antigravity/gemini-4-neon"
  );
  assert.equal(parseTurboReviewerLabel("turbo_reviewer:"), "ai");
  assert.equal(parseTurboReviewerLabel("human_director"), null);
});

test("auditReducer tracks run.started run_mode, run.mode_changed, and turbo.review_* events", () => {
  const initial = createInitialReplaySnapshot([
    { id: "task-leaf-1", title: "Implement feature", status: "in_review" },
  ]);
  assert.equal(initial.runMode, "default");

  const afterStart = applyAuditEventToSnapshot(initial, {
    seq: 1,
    id: "ev-1",
    workspace_id: "ws-1",
    run_id: "run-1",
    task_id: null,
    agent_id: null,
    event_type: "run.started",
    actor: "human_director",
    payload: { run_mode: "default" },
    created_at: "2026-12-04T10:00:00Z",
  });
  assert.equal(afterStart.runStatus, "running");
  assert.equal(afterStart.runMode, "default");

  const afterModeSwitch = applyAuditEventToSnapshot(afterStart, {
    seq: 2,
    id: "ev-2",
    workspace_id: "ws-1",
    run_id: "run-1",
    task_id: null,
    agent_id: null,
    event_type: "run.mode_changed",
    actor: "human_director",
    payload: { run_mode: "turbo", previous_run_mode: "default" },
    created_at: "2026-12-04T10:01:00Z",
  });
  assert.equal(afterModeSwitch.runMode, "turbo");

  const afterStarted = applyAuditEventToSnapshot(afterModeSwitch, {
    seq: 3,
    id: "ev-3",
    workspace_id: "ws-1",
    run_id: "run-1",
    task_id: "task-leaf-1",
    agent_id: "ag-1",
    event_type: "turbo.review_started",
    actor: "system:turbo_reviewer",
    payload: { approval_id: "app-1", kind: "task_completion", task_id: "task-leaf-1" },
    created_at: "2026-12-04T10:01:05Z",
  });
  assert.equal(afterStarted.lastTurboReview?.stage, "started");
  assert.equal(afterStarted.lastTurboReview?.approvalId, "app-1");
  assert.match(afterStarted.tasks["task-leaf-1"].last_progress ?? "", /Turbo AI reviewing/i);

  const afterDecided = applyAuditEventToSnapshot(afterStarted, {
    seq: 4,
    id: "ev-4",
    workspace_id: "ws-1",
    run_id: "run-1",
    task_id: "task-leaf-1",
    agent_id: "ag-1",
    event_type: "turbo.review_decided",
    actor: "turbo_reviewer:mock/local-summarizer",
    payload: {
      approval_id: "app-1",
      decision: "approve",
      reviewer: "turbo_reviewer:mock/local-summarizer",
      model: "local-summarizer",
      conclusion: "All checks green",
      reason: "Clean diff with passing tests",
    },
    created_at: "2026-12-04T10:01:10Z",
  });
  assert.equal(afterDecided.lastTurboReview?.stage, "decided");
  assert.equal(afterDecided.lastTurboReview?.decision, "approve");
  assert.equal(afterDecided.lastTurboReview?.reviewer, "turbo_reviewer:mock/local-summarizer");
  assert.match(afterDecided.tasks["task-leaf-1"].last_progress ?? "", /Clean diff with passing tests/);

  const afterEscalated = applyAuditEventToSnapshot(afterDecided, {
    seq: 5,
    id: "ev-5",
    workspace_id: "ws-1",
    run_id: "run-1",
    task_id: "task-leaf-1",
    agent_id: "ag-1",
    event_type: "turbo.review_escalated",
    actor: "system:turbo_reviewer",
    payload: {
      approval_id: "app-2",
      reason: "Model recommended reject",
      risks: ["Breaks API contract"],
    },
    created_at: "2026-12-04T10:01:20Z",
  });
  assert.equal(afterEscalated.lastTurboReview?.stage, "escalated");
  assert.equal(afterEscalated.lastTurboReview?.approvalId, "app-2");
  assert.match(afterEscalated.tasks["task-leaf-1"].last_progress ?? "", /Turbo escalated/);

  const afterBackToDefault = applyAuditEventToSnapshot(afterEscalated, {
    seq: 6,
    id: "ev-6",
    workspace_id: "ws-1",
    run_id: "run-1",
    task_id: null,
    agent_id: null,
    event_type: "run.mode_changed",
    actor: "human_director",
    payload: { run_mode: "default", previous_run_mode: "turbo" },
    created_at: "2026-12-04T10:02:00Z",
  });
  assert.equal(afterBackToDefault.runMode, "default");
});

test("buildCompiledPlanPreview differentiates default human review vs turbo auto-merge guidance", () => {
  const demo = createDemoSnapshot();
  assert.equal(demo.workspaces[0].default_run_mode, "default");

  const plan = demo.runs[0].compiled_plan;
  const wsDefault = { ...demo.workspaces[0], default_run_mode: "default" };
  const wsTurbo = { ...demo.workspaces[0], default_run_mode: "turbo" };

  // Default mode (zh)
  const previewDefaultZh = buildCompiledPlanPreview({
    plan,
    tasks: demo.tasks,
    edges: demo.edges,
    docs: demo.docs,
    workspaces: [wsDefault],
    activeWorkspace: wsDefault,
    resetDoneTasks: false,
    locale: "zh",
  });
  assert.equal(previewDefaultZh.workspace.defaultRunMode, "default");
  assert.equal(previewDefaultZh.runMode.mode, "default");
  assert.equal(previewDefaultZh.runMode.autoApproveAndMerge, false);
  assert.match(previewDefaultZh.runMode.badgeLabel, /人工评审/);
  assert.match(previewDefaultZh.runMode.summaryHint, /暂停待审批/);

  // Inherited workspace turbo mode (en)
  const previewTurboInheritedEn = buildCompiledPlanPreview({
    plan,
    tasks: demo.tasks,
    edges: demo.edges,
    docs: demo.docs,
    workspaces: [wsTurbo],
    activeWorkspace: wsTurbo,
    resetDoneTasks: false,
    locale: "en",
  });
  assert.equal(previewTurboInheritedEn.workspace.defaultRunMode, "turbo");
  assert.equal(previewTurboInheritedEn.runMode.mode, "turbo");
  assert.equal(previewTurboInheritedEn.runMode.autoApproveAndMerge, true);
  assert.match(previewTurboInheritedEn.runMode.badgeLabel, /Turbo Auto Review/i);
  assert.match(previewTurboInheritedEn.runMode.summaryHint, /automatically summarizes, approves, and merges/i);

  // Explicit runMode override (workspace default -> run turbo)
  const previewOverride = buildCompiledPlanPreview({
    plan,
    tasks: demo.tasks,
    edges: demo.edges,
    docs: demo.docs,
    workspaces: [wsDefault],
    activeWorkspace: wsDefault,
    resetDoneTasks: false,
    runMode: "turbo",
    locale: "zh",
  });
  assert.equal(previewOverride.workspace.defaultRunMode, "default");
  assert.equal(previewOverride.runMode.mode, "turbo");
  assert.equal(previewOverride.runMode.autoApproveAndMerge, true);
  assert.match(previewOverride.runMode.summaryHint, /自动评审/);
});
