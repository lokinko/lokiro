import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { registerHooks } from "node:module";
import { fileURLToPath, pathToFileURL } from "node:url";

const I18N_STUB_URL =
  "data:text/javascript,export const getCurrentLocale=()=>'en';export const tFor=(_l,_zh,en)=>en;";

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
  DEFAULT_UI_PRIORITY_LEVEL,
  PRIORITY_LEVELS,
  PRIORITY_META,
  compareTasksByPriority,
  formatPriorityDisplay,
  getPriorityLabel,
  matchesPriorityFilter,
  parsePriorityLevel,
  priorityLevelToWeight,
  resolveTaskPriorityLevel,
  weightToPriorityLevel,
} = await import("../src/utils/taskPriority.ts");

const {
  CRON_PRESETS,
  MIN_INTERVAL_SECONDS,
  computeNextCronRuns,
  createDefaultScheduleConfig,
  extractTaskSchedule,
  formatIntervalDuration,
  formatNextRunLabel,
  formatScheduleSummary,
  isoToUtcDatetimeInput,
  normalizeScheduleConfig,
  parseCronExpression,
  schedulesEqual,
  utcDatetimeInputToIso,
  validateScheduleLocal,
} = await import("../src/utils/taskSchedule.ts");

const { lokiroApi } = await import("../src/api/client.ts");
const { applyAuditEventToSnapshot, createInitialReplaySnapshot } = await import(
  "../src/state/auditReducer.ts"
);
const { applyAuditEventToTasks } = await import("../src/state/taskActivity.ts");
const { accumulateWsEventRefresh, createEmptyPendingWsRefreshBatch } = await import(
  "../src/state/useLokiroStore.ts"
);
const { buildCompiledPlanPreview } = await import("../src/utils/compiledPlanPreview.ts");
const { createDemoSnapshot } = await import("../src/state/demoData.ts");

function jsonResponse(body, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

async function withMockFetch(handler, fn) {
  const originalFetch = globalThis.fetch;
  const calls = [];
  globalThis.fetch = async (url, init) => {
    const key = String(url);
    calls.push({ url: key, method: init?.method ?? "GET", body: init?.body });
    return handler(key, init);
  };
  try {
    return await fn(calls);
  } finally {
    globalThis.fetch = originalFetch;
  }
}

test("priority tier weights, bucket mapping, parsing, and labels match canonical contract", () => {
  assert.deepEqual(PRIORITY_LEVELS, ["P0", "P1", "P2", "P3"]);
  assert.equal(DEFAULT_UI_PRIORITY_LEVEL, "P2");

  // Canonical weights
  assert.equal(priorityLevelToWeight("P0"), 100);
  assert.equal(priorityLevelToWeight("P1"), 70);
  assert.equal(priorityLevelToWeight("P2"), 40);
  assert.equal(priorityLevelToWeight("P3"), 10);

  // Bucket boundaries
  assert.equal(weightToPriorityLevel(150), "P0");
  assert.equal(weightToPriorityLevel(100), "P0");
  assert.equal(weightToPriorityLevel(90), "P0");
  assert.equal(weightToPriorityLevel(89), "P1");
  assert.equal(weightToPriorityLevel(70), "P1");
  assert.equal(weightToPriorityLevel(60), "P1");
  assert.equal(weightToPriorityLevel(59), "P2");
  assert.equal(weightToPriorityLevel(40), "P2");
  assert.equal(weightToPriorityLevel(30), "P2");
  assert.equal(weightToPriorityLevel(29), "P3");
  assert.equal(weightToPriorityLevel(10), "P3");
  assert.equal(weightToPriorityLevel(0), "P3");
  assert.equal(weightToPriorityLevel(-10), "P3");
  assert.equal(weightToPriorityLevel(null), "P3");
  assert.equal(weightToPriorityLevel(Number.NaN), "P3");

  // Parsing & metadata
  assert.equal(parsePriorityLevel("p0"), "P0");
  assert.equal(parsePriorityLevel(" P2 "), "P2");
  assert.equal(parsePriorityLevel("P4"), null);
  assert.equal(parsePriorityLevel(100), null);

  assert.equal(getPriorityLabel("P0", "zh"), "紧急");
  assert.equal(getPriorityLabel("P0", "en"), "Urgent");
  assert.equal(formatPriorityDisplay("P1", "zh"), "P1 · 高");
  assert.equal(formatPriorityDisplay("P2", "en"), "P2 · Medium");
  assert.ok(PRIORITY_META.P0.badgeClass.includes("rose"));
  assert.ok(PRIORITY_META.P1.badgeClass.includes("amber"));
  assert.ok(PRIORITY_META.P2.badgeClass.includes("sky"));
  assert.ok(PRIORITY_META.P3.badgeClass.includes("zinc"));
});

test("resolveTaskPriorityLevel and compareTasksByPriority enforce strict P0..P3 ordering with numeric tie-breaks", () => {
  // Explicit metadata.priority_level takes precedence when set
  assert.equal(resolveTaskPriorityLevel({ priority: 0, metadata: { priority_level: "P1" } }), "P1");
  assert.equal(resolveTaskPriorityLevel({ priority: 95, metadata: {} }), "P0");
  assert.equal(resolveTaskPriorityLevel({ priority: 5, metadata: {} }), "P3");

  const items = [
    { id: "t-low-b", title: "Legacy 5", priority: 5, created_at: "2026-12-01T10:00:00Z", metadata: {} },
    { id: "t-med", title: "Medium", priority: 40, created_at: "2026-12-01T10:00:00Z", metadata: { priority_level: "P2" } },
    { id: "t-p0-late", title: "Urgent B", priority: 100, created_at: "2026-12-01T10:05:00Z", metadata: { priority_level: "P0" } },
    { id: "t-low-a", title: "Legacy 15", priority: 15, created_at: "2026-12-01T09:00:00Z", metadata: {} },
    { id: "t-p1", title: "High", priority: 70, created_at: "2026-12-01T10:00:00Z", metadata: { priority_level: "P1" } },
    { id: "t-p0-early", title: "Urgent A", priority: 100, created_at: "2026-12-01T09:55:00Z", metadata: { priority_level: "P0" } },
    { id: "t-p1-higher", title: "High 85", priority: 85, created_at: "2026-12-01T11:00:00Z", metadata: {} },
  ];

  const sortedIds = [...items].sort(compareTasksByPriority).map((t) => t.id);
  assert.deepEqual(sortedIds, [
    "t-p0-early",
    "t-p0-late",
    "t-p1-higher",
    "t-p1",
    "t-med",
    "t-low-a",
    "t-low-b",
  ]);

  // Priority filter helper
  assert.equal(matchesPriorityFilter(items[0], []), true);
  assert.equal(matchesPriorityFilter(items[0], null), true);
  assert.equal(matchesPriorityFilter(items[0], ["P0", "P1"]), false);
  assert.equal(matchesPriorityFilter(items[4], new Set(["P1"])), true);
});

test("cron parser and next-run preview handle *, */n, a-b, a-b/n, lists, dow 0/7=Sun, and invalid expressions", () => {
  const baseMs = Date.parse("2026-12-23T08:30:15Z"); // Wednesday

  // 1. Every 15 minutes
  const every15 = computeNextCronRuns("*/15 * * * *", 3, baseMs);
  assert.equal(every15.ok, true);
  assert.deepEqual(every15.nextRuns, [
    "2026-12-23T08:45:00.000Z",
    "2026-12-23T09:00:00.000Z",
    "2026-12-23T09:15:00.000Z",
  ]);

  // 2. Weekdays 09:00 UTC skips Saturday Dec 26 & Sunday Dec 27
  const weekdays = computeNextCronRuns("0 9 * * 1-5", 4, baseMs);
  assert.equal(weekdays.ok, true);
  assert.deepEqual(weekdays.nextRuns, [
    "2026-12-23T09:00:00.000Z",
    "2026-12-24T09:00:00.000Z",
    "2026-12-25T09:00:00.000Z",
    "2026-12-28T09:00:00.000Z",
  ]);

  // 3. dow 7 == 0 == Sunday
  const sun7 = computeNextCronRuns("0 0 * * 7", 2, baseMs);
  const sun0 = computeNextCronRuns("0 0 * * 0", 2, baseMs);
  assert.equal(sun7.ok, true);
  assert.equal(sun0.ok, true);
  assert.deepEqual(sun7.nextRuns, sun0.nextRuns);
  assert.equal(sun7.nextRuns[0], "2026-12-27T00:00:00.000Z");

  // 4. Stepped range + list syntax (10-20/5 and lists)
  const ranged = computeNextCronRuns("10-20/5,45 8,9 * * *", 4, Date.parse("2026-12-23T08:00:00Z"));
  assert.equal(ranged.ok, true);
  assert.deepEqual(ranged.nextRuns, [
    "2026-12-23T08:10:00.000Z",
    "2026-12-23T08:15:00.000Z",
    "2026-12-23T08:20:00.000Z",
    "2026-12-23T08:45:00.000Z",
  ]);

  // 5. Range crossing dow 5-7 (Fri, Sat, Sun)
  const weekend = computeNextCronRuns("0 12 * * 5-7", 3, baseMs);
  assert.equal(weekend.ok, true);
  assert.deepEqual(weekend.nextRuns, [
    "2026-12-25T12:00:00.000Z",
    "2026-12-26T12:00:00.000Z",
    "2026-12-27T12:00:00.000Z",
  ]);

  // 6. Leap day Feb 29 (fast skip across years)
  const leap = computeNextCronRuns("0 0 29 2 *", 1, baseMs);
  assert.equal(leap.ok, true);
  assert.deepEqual(leap.nextRuns, ["2028-02-29T00:00:00.000Z"]);

  // 7. Invalid cron expressions
  assert.equal(parseCronExpression("").ok, false);
  assert.equal(parseCronExpression("* * * *").ok, false);
  assert.equal(parseCronExpression("* * * * * *").ok, false);
  assert.equal(parseCronExpression("60 * * * *").ok, false);
  assert.equal(parseCronExpression("* 24 * * *").ok, false);
  assert.equal(parseCronExpression("* * 0 * *").ok, false);
  assert.equal(parseCronExpression("* * * 13 *").ok, false);
  assert.equal(parseCronExpression("* * * * 8").ok, false);
  assert.equal(parseCronExpression("*/0 * * * *").ok, false);
  assert.equal(parseCronExpression("20-10 * * * *").ok, false);
  assert.equal(computeNextCronRuns("0 0 31 2 *", 1, baseMs).ok, false);
});

test("validateScheduleLocal covers once, interval (>=30s), and cron modes accurately", () => {
  const nowMs = Date.parse("2026-12-23T10:00:00Z");

  // Once: future valid, past rejected, empty rejected
  const onceOk = validateScheduleLocal(
    { kind: "once", run_at: "2026-12-23T11:30:00Z" },
    { nowMs }
  );
  assert.equal(onceOk.valid, true);
  assert.deepEqual(onceOk.next_runs, ["2026-12-23T11:30:00.000Z"]);

  const oncePast = validateScheduleLocal(
    { kind: "once", run_at: "2026-12-23T09:00:00Z" },
    { nowMs }
  );
  assert.equal(oncePast.valid, false);
  assert.match(oncePast.error ?? "", /future/i);

  const onceBad = validateScheduleLocal({ kind: "once", run_at: "not-a-date" }, { nowMs });
  assert.equal(onceBad.valid, false);

  // Interval: >= 30s valid, < 30s rejected
  assert.equal(MIN_INTERVAL_SECONDS, 30);
  const intBad = validateScheduleLocal({ kind: "interval", interval_seconds: 29 }, { nowMs });
  assert.equal(intBad.valid, false);

  const intOk = validateScheduleLocal(
    { kind: "interval", interval_seconds: 300, preview_count: 3 },
    { nowMs }
  );
  assert.equal(intOk.valid, true);
  assert.deepEqual(intOk.next_runs, [
    "2026-12-23T10:05:00.000Z",
    "2026-12-23T10:10:00.000Z",
    "2026-12-23T10:15:00.000Z",
  ]);

  // Cron preset sanity
  assert.equal(CRON_PRESETS.length, 4);
  for (const preset of CRON_PRESETS) {
    const res = validateScheduleLocal({ kind: "cron", cron_expr: preset.expr }, { nowMs });
    assert.equal(res.valid, true, `preset ${preset.id} must validate`);
    assert.equal(res.next_runs.length, 3);
  }
});

test("schedule summary formatting, next-run labels, datetime conversion, and equality helpers", () => {
  const nowMs = Date.parse("2026-12-23T10:00:00Z");

  assert.equal(formatScheduleSummary({ kind: "cron", cron_expr: "*/15 * * * *" }, "zh"), "每 15 分钟");
  assert.equal(formatScheduleSummary({ kind: "cron", cron_expr: "0 9 * * 1-5" }, "en"), "Weekdays 09:00 UTC");
  assert.equal(formatScheduleSummary({ kind: "cron", cron_expr: "5 2 * * *" }, "en"), "Cron 5 2 * * * (UTC)");
  assert.equal(formatIntervalDuration(30, "en"), "30s");
  assert.equal(formatIntervalDuration(900, "zh"), "15 分钟");
  assert.equal(formatIntervalDuration(7200, "en"), "2h");
  assert.equal(formatScheduleSummary({ kind: "interval", interval_seconds: 3600 }, "en"), "Every 1h");
  assert.match(formatScheduleSummary({ kind: "once", run_at: "2026-12-24T09:00:00Z" }, "zh"), /单次 · 2026-12-24 09:00 UTC/);

  assert.equal(formatNextRunLabel(null, "en", nowMs), "Unscheduled");
  assert.equal(formatNextRunLabel("2026-12-23T09:59:00Z", "en", nowMs), "Due now");
  assert.equal(formatNextRunLabel("2026-12-23T10:00:20Z", "zh", nowMs), "<1 分钟");
  assert.equal(formatNextRunLabel("2026-12-23T10:15:00Z", "en", nowMs), "in 15m");
  assert.equal(formatNextRunLabel("2026-12-23T13:00:00Z", "zh", nowMs), "3 小时后");
  assert.equal(formatNextRunLabel("2026-12-25T09:00:00Z", "en", nowMs), "12-25 09:00 UTC");

  // UTC datetime-local roundtrip
  const localStr = isoToUtcDatetimeInput("2026-12-24T09:30:00.000Z");
  assert.equal(localStr, "2026-12-24T09:30");
  assert.equal(utcDatetimeInputToIso(localStr), "2026-12-24T09:30:00.000Z");

  // Default, extract, normalize, and equality
  const def = createDefaultScheduleConfig("cron", nowMs);
  assert.equal(def.enabled, true);
  assert.equal(def.timezone, "UTC");
  assert.equal(schedulesEqual(def, normalizeScheduleConfig({ ...def })), true);
  assert.equal(schedulesEqual(def, { ...def, enabled: false }), false);
  assert.equal(extractTaskSchedule({ id: "t1", metadata: { schedule: def } })?.kind, "cron");
  assert.equal(
    extractTaskSchedule({ id: "t1", metadata: {} }, { t1: { ...def, kind: "interval", interval_seconds: 60 } })?.kind,
    "interval"
  );
});

test("lokiroApi schedule endpoints call canonical REST paths and normalize responses", async () => {
  await withMockFetch(
    async (url, init) => {
      if (url === "/api/v1/workspaces/ws-1/schedules" && (!init?.method || init.method === "GET")) {
        return jsonResponse({
          schedules: [
            {
              task_id: "t-1",
              workspace_id: "ws-1",
              schedule: { enabled: true, kind: "cron", cron_expr: "0 9 * * *", timezone: "UTC", run_count: 2 },
            },
          ],
        });
      }
      if (url === "/api/v1/tasks/t-1/schedule" && init?.method === "PUT") {
        return jsonResponse({
          task_id: "t-1",
          workspace_id: "ws-1",
          schedule: JSON.parse(String(init.body)),
        });
      }
      if (url === "/api/v1/tasks/t-1/schedule" && init?.method === "DELETE") {
        return new Response(null, { status: 204 });
      }
      if (url === "/api/v1/tasks/t-1/schedule/trigger" && init?.method === "POST") {
        return jsonResponse({ task_id: "t-1", triggered: true, run_id: "run-99", status: "triggered" });
      }
      if (url === "/api/v1/schedules/validate" && init?.method === "POST") {
        return jsonResponse({
          valid: true,
          next_runs: ["2026-12-24T09:00:00Z"],
          next_run_at: "2026-12-24T09:00:00Z",
        });
      }
      throw new Error(`Unexpected call: ${init?.method ?? "GET"} ${url}`);
    },
    async (calls) => {
      const list = await lokiroApi.listWorkspaceSchedules("ws-1");
      assert.equal(list.length, 1);
      assert.equal(list[0].task_id, "t-1");

      const upserted = await lokiroApi.upsertTaskSchedule("t-1", {
        enabled: true,
        kind: "interval",
        interval_seconds: 600,
        timezone: "UTC",
      });
      assert.equal(upserted.task_id, "t-1");
      assert.equal(upserted.schedule.interval_seconds, 600);

      const triggered = await lokiroApi.triggerTaskSchedule("t-1");
      assert.equal(triggered.triggered, true);
      assert.equal(triggered.run_id, "run-99");

      const validated = await lokiroApi.validateSchedule({ kind: "cron", cron_expr: "0 9 * * *" });
      assert.equal(validated.valid, true);
      assert.equal(validated.next_runs.length, 1);

      await lokiroApi.deleteTaskSchedule("t-1");
      assert.equal(calls.length, 5);
    }
  );
});

test("WS refresh batcher, auditReducer, taskActivity, and compiledPlanPreview support schedule events & priorityLevel", () => {
  // 1. WS refresh batching for all 4 schedule audit events
  for (const eventType of [
    "task.schedule_updated",
    "task.schedule_triggered",
    "task.schedule_skipped",
    "task.schedule_failed",
  ]) {
    const batch = createEmptyPendingWsRefreshBatch();
    assert.equal(
      accumulateWsEventRefresh(
        batch,
        { event_type: eventType, run_id: null, payload: { task_id: "t-1" } },
        { activeRunId: null, activeTab: "board" }
      ),
      true
    );
    assert.equal(batch.tasks, true, `${eventType} should refresh tasks`);
    assert.equal(batch.schedules, true, `${eventType} should refresh schedules`);
  }

  // 2. auditReducer handles schedule audit events
  const snap0 = createInitialReplaySnapshot([{ id: "t-1", title: "Nightly Audit", status: "ready" }]);
  const snap1 = applyAuditEventToSnapshot(snap0, {
    seq: 1,
    id: "ev-1",
    workspace_id: "ws-1",
    run_id: "run-sched-1",
    task_id: "t-1",
    agent_id: null,
    event_type: "task.schedule_triggered",
    actor: "system:scheduler",
    payload: { run_id: "run-sched-1" },
    created_at: "2026-12-23T09:00:00Z",
  });
  assert.equal(snap1.lastScheduleEvent?.eventType, "task.schedule_triggered");
  assert.match(snap1.tasks["t-1"].last_progress ?? "", /Schedule triggered/);

  const snap2 = applyAuditEventToSnapshot(snap1, {
    seq: 2,
    id: "ev-2",
    workspace_id: "ws-1",
    run_id: null,
    task_id: "t-1",
    agent_id: null,
    event_type: "task.schedule_failed",
    actor: "system:scheduler",
    payload: { error: "Workspace locked" },
    created_at: "2026-12-23T09:15:00Z",
  });
  assert.equal(snap2.lastScheduleEvent?.eventType, "task.schedule_failed");
  assert.match(snap2.tasks["t-1"].last_progress ?? "", /Workspace locked/);

  // 3. taskActivity patches metadata.schedule on live schedule audit events
  const baseTasks = [
    {
      id: "t-1",
      workspace_id: "ws-1",
      title: "Nightly Audit",
      description: "",
      status: "ready",
      priority: 100,
      isolation_mode: "git_worktree",
      approval_policy: "none",
      discovery_policy: { mode: "up_down_only", allowed_peer_ids: [], allowed_channels: [], max_messages_per_run: 20, allow_direct_peer_messaging: false },
      write_scope: [],
      read_scope: [],
      context_doc_ids: [],
      kanban_column: "ready",
      position_x: 0,
      position_y: 0,
      version: 1,
      metadata: { priority_level: "P0" },
      created_at: "2026-12-23T08:00:00Z",
      updated_at: "2026-12-23T08:00:00Z",
    },
  ];
  const sched = { enabled: true, kind: "cron", cron_expr: "0 9 * * *", timezone: "UTC", run_count: 0 };
  const afterUpdated = applyAuditEventToTasks(baseTasks, {
    seq: 1,
    id: "ev-u",
    workspace_id: "ws-1",
    task_id: "t-1",
    event_type: "task.schedule_updated",
    actor: "human_director",
    payload: { schedule: sched },
    created_at: "2026-12-23T08:05:00Z",
  });
  assert.equal(afterUpdated[0].metadata.schedule?.cron_expr, "0 9 * * *");

  const afterTriggered = applyAuditEventToTasks(afterUpdated, {
    seq: 2,
    id: "ev-t",
    workspace_id: "ws-1",
    run_id: "run-123",
    task_id: "t-1",
    event_type: "task.schedule_triggered",
    actor: "system:scheduler",
    payload: { run_count: 1 },
    created_at: "2026-12-23T09:00:00Z",
  });
  assert.equal(afterTriggered[0].metadata.schedule?.last_status, "triggered");
  assert.equal(afterTriggered[0].metadata.schedule?.run_count, 1);

  // 4. compiledPlanPreview exposes priorityLevel on TaskPreviewItem
  const demo = createDemoSnapshot();
  const targetTaskId = demo.runs[0].compiled_plan.tasks[0].task_id;
  const boostedTasks = demo.tasks.map((task) =>
    task.id === targetTaskId
      ? { ...task, priority: 100, metadata: { ...task.metadata, priority_level: "P0" } }
      : task
  );
  const preview = buildCompiledPlanPreview({
    plan: demo.runs[0].compiled_plan,
    tasks: boostedTasks,
    edges: demo.edges,
    docs: demo.docs,
    workspaces: demo.workspaces,
    activeWorkspace: demo.workspaces[0],
    resetDoneTasks: false,
    locale: "en",
  });
  const firstTask = preview.tasks.find((item) => item.taskId === targetTaskId);
  assert.ok(firstTask);
  assert.equal(firstTask.priorityLevel, "P0");
  assert.equal(firstTask.priority, 100);
});
