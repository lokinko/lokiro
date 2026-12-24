import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { registerHooks } from "node:module";
import { fileURLToPath, pathToFileURL } from "node:url";

const I18N_STUB_URL =
  "data:text/javascript,export const getCurrentLocale=()=>'en';export const tFor=(_l,_zh,en)=>en;";

// Resolve extensionless relative TS imports and stub TSX i18n for Node's native TS test runner.
registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === "../i18n" || specifier.endsWith("/i18n")) {
      return { url: I18N_STUB_URL, shortCircuit: true };
    }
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
  DEFAULT_EXECUTION_MODE,
  extractDialogueEscalationInfo,
  isDialogueAuditEvent,
  isSequentialSingleWindow,
  normalizeExecutionMode,
  parseTaskDialogueAdjustments,
  parseTaskIncrementalDialogueNotes,
} = await import("../src/utils/runMode.ts");
const { lokiroApi } = await import("../src/api/client.ts");
const { buildCompiledPlanPreview } = await import("../src/utils/compiledPlanPreview.ts");
const {
  applyAuditEventToSnapshot,
  createInitialReplaySnapshot,
  replayAuditEvents,
} = await import("../src/state/auditReducer.ts");
const {
  applyAuditEventToTasks,
  applyOfflineSetWorkspaceExecutionMode,
  applyOfflineUpdateRunExecutionMode,
  deriveTaskActivities,
} = await import("../src/state/taskActivity.ts");
const {
  accumulateWsEventRefresh,
  createEmptyPendingWsRefreshBatch,
} = await import("../src/state/useLokiroStore.ts");
const { createDemoSnapshot } = await import("../src/state/demoData.ts");

function makeEvent(seq, event_type, overrides = {}) {
  return {
    seq,
    id: `ev-${seq}`,
    workspace_id: "ws-sw",
    run_id: "run-sw-1",
    task_id: null,
    agent_id: null,
    event_type,
    actor: "system:dialogue_triage",
    payload: {},
    created_at: `2026-12-23T10:00:${String(seq).padStart(2, "0")}Z`,
    ...overrides,
  };
}

function makeTask(id, overrides = {}) {
  return {
    id,
    workspace_id: "ws-sw",
    title: `Task ${id}`,
    description: `Initial description for ${id}`,
    status: "ready",
    priority: 10,
    isolation_mode: "git_worktree",
    approval_policy: "on_complete",
    discovery_policy: {
      mode: "up_down_only",
      allowed_peer_ids: [],
      allowed_channels: [],
      max_messages_per_run: 20,
      allow_direct_peer_messaging: false,
    },
    write_scope: ["web/src/**"],
    read_scope: [],
    context_doc_ids: [],
    assigned_agent_id: null,
    preferred_provider: "codex",
    created_by_type: "agent",
    created_by_id: "agent-1",
    parent_task_id: null,
    kanban_column: "ready",
    position_x: 0,
    position_y: 0,
    version: 1,
    metadata: {},
    created_at: "2026-12-23T09:00:00Z",
    updated_at: "2026-12-23T09:00:00Z",
    ...overrides,
  };
}

async function withMockFetch(handler, fn) {
  const originalFetch = globalThis.fetch;
  const calls = [];
  globalThis.fetch = async (url, init) => {
    const body = typeof init?.body === "string" ? JSON.parse(init.body) : undefined;
    calls.push({ url: String(url), method: init?.method ?? "GET", body });
    return handler(String(url), init, body);
  };
  try {
    return await fn(calls);
  } finally {
    globalThis.fetch = originalFetch;
  }
}

function jsonResponse(body, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

test("normalizeExecutionMode defaults safely to sequential_single_window and dialogue helpers parse metadata", () => {
  assert.equal(DEFAULT_EXECUTION_MODE, "sequential_single_window");
  assert.equal(normalizeExecutionMode(undefined), "sequential_single_window");
  assert.equal(normalizeExecutionMode(null), "sequential_single_window");
  assert.equal(normalizeExecutionMode(""), "sequential_single_window");
  assert.equal(normalizeExecutionMode("unknown_mode"), "sequential_single_window");
  assert.equal(normalizeExecutionMode("sequential_single_window"), "sequential_single_window");
  assert.equal(normalizeExecutionMode("parallel"), "parallel");
  assert.equal(normalizeExecutionMode(" PARALLEL "), "parallel");

  assert.equal(isSequentialSingleWindow(undefined), true);
  assert.equal(isSequentialSingleWindow("sequential_single_window"), true);
  assert.equal(isSequentialSingleWindow("parallel"), false);

  assert.equal(isDialogueAuditEvent("dialogue.triage_evaluated"), true);
  assert.equal(isDialogueAuditEvent("dialogue.clarification_replied"), true);
  assert.equal(isDialogueAuditEvent("dialogue.context_appended"), true);
  assert.equal(isDialogueAuditEvent("dialogue.task_adjusted"), true);
  assert.equal(isDialogueAuditEvent("dialogue.escalated"), true);
  assert.equal(isDialogueAuditEvent("run.execution_mode_changed"), false);

  // Supports both plain string entries and structured note objects
  const notes = parseTaskIncrementalDialogueNotes({
    incremental_dialogue_notes: [
      "Keep REST payload snake_case",
      {
        id: "n-2",
        source_task_id: "t-1",
        content: "Reuse shared conversation_id across turns",
        reason: "Upstream model clarified session reuse",
      },
    ],
  });
  assert.equal(notes.length, 2);
  assert.equal(notes[0].content, "Keep REST payload snake_case");
  assert.equal(notes[1].source_task_id, "t-1");
  assert.equal(notes[1].reason, "Upstream model clarified session reuse");

  const adjustments = parseTaskDialogueAdjustments({
    dialogue_adjustments: [
      {
        id: "adj-1",
        previous_description: "Old spec",
        adjusted_description: "New spec with edge cases",
        reason: "Model flagged missing error handling",
      },
    ],
  });
  assert.equal(adjustments.length, 1);
  assert.equal(adjustments[0].previous_description, "Old spec");
  assert.equal(adjustments[0].adjusted_description, "New spec with edge cases");

  const esc = extractDialogueEscalationInfo({
    kind: "custom",
    title: "Clarification Required",
    description: "Waiting for human reply",
    payload: {
      source: "dialogue_triage",
      event_type: "dialogue.escalated",
      single_window_conversation_id: "conv-sw-99",
      clarification_round: 2,
      context_summary: "Need decision on migration fallback",
      reason: "Ambiguous requirement",
      questions: ["Keep v14 compatibility?", "Auto-migrate legacy rows?"],
      suggested_reply: "Yes to both.",
    },
  });
  assert.equal(esc.isDialogueEscalation, true);
  assert.equal(esc.conversationId, "conv-sw-99");
  assert.equal(esc.clarificationRound, 2);
  assert.deepEqual(esc.questions, ["Keep v14 compatibility?", "Auto-migrate legacy rows?"]);
  assert.equal(esc.suggestedReply, "Yes to both.");
});

test("lokiroApi forwards execution_mode and default_execution_mode across REST endpoints", async () => {
  await withMockFetch(
    async () => jsonResponse({ id: "run-1", execution_mode: "parallel", status: "running" }),
    async (calls) => {
      await lokiroApi.updateRunExecutionMode("run-1", {
        execution_mode: "parallel",
        actor: "human_director",
      });
      await lokiroApi.startRun("ws-1", {
        entry_task_ids: ["t-1"],
        execution_mode: "sequential_single_window",
      });
      await lokiroApi.createWorkspace({
        name: "demo",
        root_path: "/repo/demo",
        default_execution_mode: "sequential_single_window",
      });
      await lokiroApi.updateWorkspace("ws-1", {
        default_execution_mode: "parallel",
      });

      assert.equal(calls.length, 4);
      assert.equal(calls[0].method, "PATCH");
      assert.equal(calls[0].url, "/api/v1/runs/run-1/execution-mode");
      assert.deepEqual(calls[0].body, { execution_mode: "parallel", actor: "human_director" });

      assert.equal(calls[1].method, "POST");
      assert.equal(calls[1].url, "/api/v1/workspaces/ws-1/runs");
      assert.equal(calls[1].body.execution_mode, "sequential_single_window");

      assert.equal(calls[2].method, "POST");
      assert.equal(calls[2].url, "/api/v1/workspaces");
      assert.equal(calls[2].body.default_execution_mode, "sequential_single_window");

      assert.equal(calls[3].method, "PATCH");
      assert.equal(calls[3].url, "/api/v1/workspaces/ws-1");
      assert.equal(calls[3].body.default_execution_mode, "parallel");
    }
  );
});

test("buildCompiledPlanPreview renders sequential single-window queue order (#1 -> #2 -> #3) by default and supports parallel override", () => {
  const t1 = makeTask("t-1", { title: "Core Model", status: "ready" });
  const t2 = makeTask("t-2", { title: "Server Scheduler", status: "ready" });
  const t3 = makeTask("t-3", { title: "Web Console", status: "ready" });
  const tDone = makeTask("t-done", { title: "Already Done", status: "done" });

  const plan = {
    plan_hash: "sha256:seq-preview",
    workspace_id: "ws-sw",
    entry_task_ids: ["t-3"],
    included_task_ids: ["t-done", "t-1", "t-2", "t-3"],
    execution_order: "bottom_up",
    leaf_task_ids: ["t-done", "t-1", "t-2"],
    human_confirm_task_ids: ["t-1", "t-2"],
    tasks: [
      { task_id: "t-done", isolation_mode: "git_worktree", write_scope: [], is_leaf: true, depends_on_task_ids: [] },
      { task_id: "t-1", isolation_mode: "git_worktree", write_scope: [], is_leaf: true, depends_on_task_ids: [] },
      { task_id: "t-2", isolation_mode: "git_worktree", write_scope: [], is_leaf: true, depends_on_task_ids: [] },
      { task_id: "t-3", isolation_mode: "git_worktree", write_scope: [], is_leaf: false, depends_on_task_ids: ["t-1", "t-2"] },
    ],
    channels: [],
    visibility_matrix: [],
    context_plan: [],
    diagnostics: [],
    has_errors: false,
    compiled_at: "2026-12-23T10:00:00Z",
  };

  const wsDefault = {
    id: "ws-sw",
    name: "lokiro",
    root_path: "/repo/lokiro",
    default_isolation: "git_worktree",
    default_run_mode: "default",
    created_at: "2026-12-23T08:00:00Z",
    updated_at: "2026-12-23T08:00:00Z",
  };

  // Default (omitted executionMode & workspace.default_execution_mode -> sequential_single_window)
  const previewZh = buildCompiledPlanPreview({
    plan,
    tasks: [tDone, t1, t2, t3],
    docs: [],
    workspaces: [wsDefault],
    activeWorkspace: wsDefault,
    resetDoneTasks: false,
    locale: "zh",
  });

  assert.equal(previewZh.workspace.defaultExecutionMode, "sequential_single_window");
  assert.equal(previewZh.executionMode.mode, "sequential_single_window");
  assert.equal(previewZh.executionMode.isSequentialSingleWindow, true);
  assert.match(previewZh.executionMode.badgeLabel, /顺序单窗/);
  assert.match(previewZh.executionMode.summaryHint, /同一对话窗口内串行沟通.*增量调整下步内容/);
  assert.equal(
    previewZh.executionMode.queuePreview,
    "#1 Core Model → #2 Server Scheduler → #3 Web Console"
  );
  assert.deepEqual(
    previewZh.tasks.map((item) => [item.taskId, item.sequentialPosition]),
    [
      ["t-done", null],
      ["t-1", 1],
      ["t-2", 2],
      ["t-3", 3],
    ]
  );

  // Explicit parallel override (en)
  const previewParallelEn = buildCompiledPlanPreview({
    plan,
    tasks: [tDone, t1, t2, t3],
    docs: [],
    workspaces: [wsDefault],
    activeWorkspace: wsDefault,
    resetDoneTasks: false,
    executionMode: "parallel",
    locale: "en",
  });
  assert.equal(previewParallelEn.executionMode.mode, "parallel");
  assert.equal(previewParallelEn.executionMode.isSequentialSingleWindow, false);
  assert.match(previewParallelEn.executionMode.badgeLabel, /Parallel/i);
  assert.match(previewParallelEn.executionMode.summaryHint, /concurrently/i);
});

test("auditReducer tracks run.execution_mode_changed and all 5 dialogue.* lifecycle events", () => {
  const events = [
    makeEvent(1, "run.started", {
      actor: "human_director",
      payload: {
        run_mode: "default",
        execution_mode: "sequential_single_window",
        single_window_conversation_id: "conv-sw-42",
      },
    }),
    makeEvent(2, "dialogue.triage_evaluated", {
      task_id: "t-1",
      payload: {
        action: "reply_in_window",
        conversation_id: "conv-sw-42",
        reason: "Clarified edge case directly in the shared window.",
      },
    }),
    makeEvent(3, "dialogue.clarification_replied", {
      task_id: "t-1",
      payload: {
        conversation_id: "conv-sw-42",
        reply: "Use snake_case for all REST fields.",
        clarification_round: 1,
      },
    }),
    makeEvent(4, "dialogue.context_appended", {
      task_id: "t-1",
      payload: {
        source_task_id: "t-1",
        source_task_title: "Core DTOs",
        target_task_id: "t-2",
        conversation_id: "conv-sw-42",
        note: "ExecutionMode defaults to sequential_single_window.",
        reason: "Propagate default enum contract to frontend task.",
      },
    }),
    makeEvent(5, "dialogue.task_adjusted", {
      task_id: "t-1",
      payload: {
        source_task_id: "t-1",
        target_task_id: "t-2",
        conversation_id: "conv-sw-42",
        previous_description: "Implement frontend toggle",
        adjusted_description: "Implement frontend toggle with sequential_single_window default and #1 -> #2 queue preview",
        reason: "Aligned UI copy with sequential single-window contract.",
      },
    }),
    makeEvent(6, "dialogue.escalated", {
      task_id: "t-2",
      payload: {
        approval_id: "app-dlg-1",
        conversation_id: "conv-sw-42",
        summary: "Model requires human policy confirmation before editing shared config.",
        reason: "High-impact policy decision",
        questions: ["Allow switching mid-run?", "Auto-sync workspace default?"],
      },
    }),
    makeEvent(7, "approval.resolved", {
      task_id: "t-2",
      actor: "human_director",
      payload: {
        approval_id: "app-dlg-1",
        kind: "custom",
        status: "rejected",
        action: "continue_with_supplement",
      },
    }),
    makeEvent(8, "run.execution_mode_changed", {
      actor: "human_director",
      payload: {
        execution_mode: "parallel",
        previous_execution_mode: "sequential_single_window",
      },
    }),
  ];

  const seed = [
    { id: "t-1", title: "Core DTOs", status: "running" },
    { id: "t-2", title: "Frontend UI", status: "ready" },
  ];

  // Snapshot right after escalation (index 5 = seq 6)
  const atEscalation = replayAuditEvents(seed, events, 5);
  assert.equal(atEscalation.executionMode, "sequential_single_window");
  assert.equal(atEscalation.singleWindowConversationId, "conv-sw-42");
  assert.equal(atEscalation.dialogueEvents.length, 5);
  assert.equal(atEscalation.tasks["t-1"].dialogueClarificationRounds, 1);
  assert.equal(atEscalation.tasks["t-2"].incrementalDialogueNotes?.length, 1);
  assert.equal(
    atEscalation.tasks["t-2"].incrementalDialogueNotes?.[0].content,
    "ExecutionMode defaults to sequential_single_window."
  );
  assert.equal(atEscalation.tasks["t-2"].dialogueAdjustments?.length, 1);
  assert.equal(atEscalation.tasks["t-2"].originalDescription, "Implement frontend toggle");
  assert.match(atEscalation.tasks["t-2"].adjustedDescription ?? "", /queue preview/);
  assert.equal(atEscalation.pendingDialogueEscalation?.approvalId, "app-dlg-1");
  assert.deepEqual(atEscalation.tasks["t-2"].pendingClarificationQuestions, [
    "Allow switching mid-run?",
    "Auto-sync workspace default?",
  ]);

  // Snapshot at end (after approval resolved + execution mode changed to parallel)
  const atEnd = replayAuditEvents(seed, events, events.length - 1);
  assert.equal(atEnd.pendingDialogueEscalation, undefined);
  assert.equal(atEnd.tasks["t-2"].pendingClarificationQuestions, undefined);
  assert.equal(atEnd.executionMode, "parallel");

  // Also check single-step initial default
  const fresh = createInitialReplaySnapshot(seed);
  assert.equal(fresh.executionMode, "sequential_single_window");
  const afterBack = applyAuditEventToSnapshot(
    atEnd,
    makeEvent(9, "run.execution_mode_changed", {
      payload: { execution_mode: "sequential_single_window", previous_execution_mode: "parallel" },
    })
  );
  assert.equal(afterBack.executionMode, "sequential_single_window");
});

test("taskActivity maps single-window conversationId, incremental notes, task adjustments, and escalations onto tasks & activities", () => {
  let tasks = [
    makeTask("t-1", { title: "Step 1", status: "running" }),
    makeTask("t-2", { title: "Step 2", description: "Original step 2 body", status: "ready" }),
  ];

  const evReply = makeEvent(1, "dialogue.clarification_replied", {
    task_id: "t-1",
    payload: {
      single_window_conversation_id: "conv-sw-77",
      reply: "Proceed with SQLite migration v15.",
      clarification_round: 1,
    },
  });
  const evAppend = makeEvent(2, "dialogue.context_appended", {
    task_id: "t-1",
    payload: {
      source_task_id: "t-1",
      target_task_id: "t-2",
      single_window_conversation_id: "conv-sw-77",
      note: "Step 1 added PATCH /execution-mode route.",
      reason: "Frontend client must target new route.",
    },
  });
  const evAdjust = makeEvent(3, "dialogue.task_adjusted", {
    task_id: "t-1",
    payload: {
      source_task_id: "t-1",
      target_task_id: "t-2",
      single_window_conversation_id: "conv-sw-77",
      previous_description: "Original step 2 body",
      adjusted_description: "Updated step 2 body including PATCH /execution-mode wiring.",
      reason: "Sync with Step 1 endpoint contract.",
    },
  });
  const evEscalate = makeEvent(4, "dialogue.escalated", {
    task_id: "t-2",
    payload: {
      approval_id: "app-esc-77",
      single_window_conversation_id: "conv-sw-77",
      summary: "Need UX confirmation for Header layout",
      questions: ["Keep toggle compact on narrow viewports?"],
    },
  });

  tasks = applyAuditEventToTasks(tasks, evReply);
  tasks = applyAuditEventToTasks(tasks, evAppend);
  tasks = applyAuditEventToTasks(tasks, evAdjust);

  const patchedT1 = tasks.find((t) => t.id === "t-1");
  const patchedT2 = tasks.find((t) => t.id === "t-2");
  assert.equal(patchedT1.metadata.single_window_conversation_id, "conv-sw-77");
  assert.equal(patchedT1.metadata.dialogue_clarification_rounds, 1);
  assert.equal(patchedT2.metadata.single_window_conversation_id, "conv-sw-77");
  assert.equal(patchedT2.metadata.original_description, "Original step 2 body");
  assert.equal(patchedT2.description, "Updated step 2 body including PATCH /execution-mode wiring.");
  assert.equal(patchedT2.metadata.incremental_dialogue_notes.length, 1);
  assert.equal(patchedT2.metadata.dialogue_adjustments.length, 1);

  const derived = deriveTaskActivities(
    [
      makeEvent(0, "run.started", {
        payload: { execution_mode: "sequential_single_window", single_window_conversation_id: "conv-sw-77" },
      }),
      evReply,
      evAppend,
      evAdjust,
      evEscalate,
    ],
    {},
    tasks,
    [{ id: "run-sw-1", status: "running", execution_mode: "sequential_single_window" }]
  );

  assert.equal(derived.singleWindowConversationByRunId["run-sw-1"], "conv-sw-77");
  assert.equal(derived.taskActivityById["t-1"].singleWindowConversationId, "conv-sw-77");
  assert.equal(derived.taskActivityById["t-1"].dialogueClarificationRounds, 1);
  assert.equal(derived.taskActivityById["t-2"].singleWindowConversationId, "conv-sw-77");
  assert.equal(derived.taskActivityById["t-2"].dialogueIncrementalNotes?.length, 1);
  assert.equal(derived.taskActivityById["t-2"].dialogueAdjustments?.length, 1);
  assert.deepEqual(derived.taskActivityById["t-2"].pendingClarificationQuestions, [
    "Keep toggle compact on narrow viewports?",
  ]);

  // Reload resilience: even with empty auditEvents, metadata hydrates taskActivityById cleanly
  const fromMetadataOnly = deriveTaskActivities([], {}, tasks, []);
  assert.equal(fromMetadataOnly.taskActivityById["t-2"].singleWindowMode, true);
  assert.equal(fromMetadataOnly.taskActivityById["t-2"].singleWindowConversationId, "conv-sw-77");
  assert.equal(fromMetadataOnly.taskActivityById["t-2"].dialogueIncrementalNotes?.length, 1);
  assert.equal(fromMetadataOnly.taskActivityById["t-2"].dialogueAdjustments?.length, 1);
});

test("accumulateWsEventRefresh batches run.execution_mode_changed and dialogue.* events", () => {
  const batch1 = createEmptyPendingWsRefreshBatch();
  assert.equal(
    accumulateWsEventRefresh(
      batch1,
      { event_type: "run.execution_mode_changed", run_id: "run-1", payload: { execution_mode: "parallel" } },
      { activeRunId: "run-1", activeTab: "board" }
    ),
    true
  );
  assert.equal(batch1.tasks, true);
  assert.equal(batch1.approvals, true);
  assert.equal(batch1.runId, "run-1");

  const batch2 = createEmptyPendingWsRefreshBatch();
  assert.equal(
    accumulateWsEventRefresh(
      batch2,
      { event_type: "dialogue.context_appended", run_id: "run-1", payload: {} },
      { activeRunId: "run-1", activeTab: "board" }
    ),
    true
  );
  assert.equal(batch2.tasks, true);
  assert.equal(batch2.approvals, false);

  const batch3 = createEmptyPendingWsRefreshBatch();
  assert.equal(
    accumulateWsEventRefresh(
      batch3,
      { event_type: "dialogue.escalated", run_id: "run-1", payload: {} },
      { activeRunId: "run-1", activeTab: "board" }
    ),
    true
  );
  assert.equal(batch3.tasks, true);
  assert.equal(batch3.approvals, true);
});

test("offline demo snapshot & execution mode switching helpers update workspace and active run cleanly", () => {
  const demo = createDemoSnapshot();
  assert.equal(demo.workspaces[0].default_execution_mode, "sequential_single_window");
  assert.equal(demo.runs[0].execution_mode, "sequential_single_window");
  assert.equal(demo.runs[0].single_window_conversation_id, "conv-sw-demo-01");
  assert.ok(
    demo.approvals.some((a) => extractDialogueEscalationInfo(a).isDialogueEscalation),
    "demo snapshot should include a dialogue.escalated clarification approval card"
  );

  // Switch active workspace & running demo run from sequential_single_window -> parallel
  const switched = applyOfflineSetWorkspaceExecutionMode(
    demo.workspaces[0].id,
    "parallel",
    demo.workspaces,
    demo.runs,
    { activeRunId: demo.runs[0].id, syncActiveRun: true, nowIso: "2026-12-23T12:00:00Z" }
  );
  assert.equal(switched.workspaces[0].default_execution_mode, "parallel");
  assert.equal(switched.syncedRunChange?.previousMode, "sequential_single_window");
  assert.equal(switched.syncedRunChange?.nextMode, "parallel");
  assert.equal(switched.runs[0].execution_mode, "parallel");

  // Switch workspace back without syncing active run when syncActiveRun = false
  const wsOnly = applyOfflineSetWorkspaceExecutionMode(
    demo.workspaces[0].id,
    "sequential_single_window",
    switched.workspaces,
    switched.runs,
    { activeRunId: demo.runs[0].id, syncActiveRun: false }
  );
  assert.equal(wsOnly.workspaces[0].default_execution_mode, "sequential_single_window");
  assert.equal(wsOnly.syncedRunChange, null);
  assert.equal(wsOnly.runs[0].execution_mode, "parallel");

  // Direct run switch back to sequential_single_window succeeds
  const runSwitched = applyOfflineUpdateRunExecutionMode(
    demo.runs[0].id,
    "sequential_single_window",
    wsOnly.runs
  );
  assert.equal(runSwitched.previousMode, "parallel");
  assert.equal(runSwitched.nextMode, "sequential_single_window");
  assert.equal(runSwitched.updatedRun.execution_mode, "sequential_single_window");

  // Terminal (completed) run rejects execution mode mutation
  assert.throws(
    () => applyOfflineUpdateRunExecutionMode(demo.runs[1].id, "parallel", demo.runs),
    /finished run/i
  );
});

test("cross-stack backend payload contracts: dialogue_escalation, clarification_rounds, target_next_task_id, notes[], adjusted_at", () => {
  // 1. Exact legacy/canonical backend approval payload from dialogue_triage.rs (kind=task_completion, dialogue_escalation=true, clarification_rounds plural)
  const esc = extractDialogueEscalationInfo({
    kind: "task_completion",
    title: "Dialogue Clarification Required: 'Backend API'",
    description: "Model requested clarification...",
    payload: {
      dialogue_escalation: true,
      questions: ["Should migration 0015 keep strict CHECK constraint?"],
      supplemental_details: ["Default is sequential_single_window"],
      escalation_reason: "Requires policy confirmation",
      conversation_id: "resp-123",
      clarification_rounds: 2,
      max_clarification_rounds: 2,
      handoff_summary: "Paused waiting for schema decision",
      evaluated_by: "deterministic_circuit_breaker",
    },
  });
  assert.equal(esc.isDialogueEscalation, true);
  assert.equal(esc.conversationId, "resp-123");
  assert.equal(esc.clarificationRound, 2);
  assert.equal(esc.reason, "Requires policy confirmation");
  assert.equal(esc.contextSummary, "Paused waiting for schema decision");
  assert.deepEqual(esc.questions, ["Should migration 0015 keep strict CHECK constraint?"]);

  // 2. Backend dialogue_adjustments metadata uses `adjusted_at` timestamp
  const adj = parseTaskDialogueAdjustments({
    dialogue_adjustments: [
      {
        source_task_id: "t-1",
        source_task_title: "Step 1",
        previous_description: "Old desc",
        adjusted_description: "New desc with /execution-mode",
        rationale: "Updated endpoint contract",
        adjusted_at: "2026-12-23T12:34:56Z",
      },
    ],
  });
  assert.equal(adj.length, 1);
  assert.equal(adj[0].created_at, "2026-12-23T12:34:56Z");
  assert.equal(adj[0].reason, "Updated endpoint contract");

  // 3. Backend dialogue.context_appended uses `target_next_task_id` and `notes: [{ id, source_task_id, note, created_at }]`
  const t1 = makeTask("t-src", { title: "Step 1" });
  const t2 = makeTask("t-dst", { title: "Step 2" });
  const ctxEv = makeEvent(10, "dialogue.context_appended", {
    task_id: "t-src",
    payload: {
      source_task_id: "t-src",
      source_task_title: "Step 1",
      target_next_task_id: "t-dst",
      conversation_id: "resp-123",
      notes: [
        { id: "n-a", source_task_id: "t-src", source_task_title: "Step 1", note: "Keep snake_case JSON", created_at: "2026-12-23T10:00:10Z" },
        { id: "n-b", source_task_id: "t-src", source_task_title: "Step 1", note: "Use migration 0015 columns", created_at: "2026-12-23T10:00:10Z" },
      ],
      rationale: "Propagate backend findings",
    },
  });
  const escEv = makeEvent(11, "dialogue.escalated", {
    task_id: "t-src",
    payload: {
      approval_id: "app-esc-1",
      task_id: "t-src",
      conversation_id: "resp-123",
      questions: ["Confirm schema constraint?"],
      reason: "Policy decision",
      clarification_rounds: 2,
    },
  });

  const patched = applyAuditEventToTasks([t1, t2], ctxEv);
  const dstTask = patched.find((t) => t.id === "t-dst");
  const srcTask = patched.find((t) => t.id === "t-src");
  assert.equal(parseTaskIncrementalDialogueNotes(srcTask?.metadata).length, 0, "notes must attach to target_next_task_id, not source task");
  const dstNotes = parseTaskIncrementalDialogueNotes(dstTask?.metadata);
  assert.equal(dstNotes.length, 2);
  assert.equal(dstNotes[0].content, "Keep snake_case JSON");
  assert.equal(dstNotes[1].content, "Use migration 0015 columns");

  const derived = deriveTaskActivities([ctxEv, escEv], {}, [t1, t2], [{ id: "run-sw-1", status: "running", execution_mode: "sequential_single_window" }]);
  assert.equal(derived.taskActivityById["t-dst"]?.dialogueIncrementalNotes?.length, 2);
  assert.equal(derived.taskActivityById["t-src"]?.lastDialogueEvent?.clarification_round, 2);

  const snap = replayAuditEvents(
    [{ id: "t-src", title: "Step 1" }, { id: "t-dst", title: "Step 2" }],
    [ctxEv, escEv],
    1
  );
  assert.equal(snap.tasks["t-dst"].incrementalDialogueNotes?.length, 2);
  assert.equal(snap.lastDialogueEvent?.clarification_round, 2);
});
