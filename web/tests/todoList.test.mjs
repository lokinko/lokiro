import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { registerHooks } from "node:module";
import { fileURLToPath, pathToFileURL } from "node:url";

const I18N_STUB_URL =
  "data:text/javascript,export const getCurrentLocale=()=>'en';export const tFor=(_l,_zh,en)=>en;";

// Allow Node's native TS loader to resolve extensionless relative imports and stub TSX i18n module.
registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === "../i18n" || specifier.endsWith("/i18n")) {
      return { url: I18N_STUB_URL, shortCircuit: true };
    }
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
  countTodosByStatus,
  filterTodos,
  formatResultPayload,
  parseEventPayloadInput,
  sortTodos,
} = await import("../src/components/Todos/todoUtils.ts");

const {
  accumulateWsEventRefresh,
  createEmptyPendingWsRefreshBatch,
} = await import("../src/state/useLokiroStore.ts");

function makeTodo(overrides = {}) {
  return {
    id: "todo-1",
    workspace_id: "ws-1",
    title: "Default Todo",
    description: "Details",
    source: "manual",
    event_payload: {},
    status: "pending",
    priority: "p2",
    auto_run: true,
    preferred_provider: null,
    model: null,
    effort: null,
    schedule_kind: null,
    cron_expr: null,
    next_run_at: null,
    last_scheduled_at: null,
    result_summary: null,
    result_payload: {},
    error_message: null,
    conversation_id: null,
    started_at: null,
    finished_at: null,
    created_at: "2026-12-23T06:00:00Z",
    updated_at: "2026-12-23T06:00:00Z",
    ...overrides,
  };
}

test("countTodosByStatus accurately tallies every status plus active and in_flight totals", () => {
  const todos = [
    makeTodo({ id: "t1", status: "pending" }),
    makeTodo({ id: "t2", status: "queued" }),
    makeTodo({ id: "t3", status: "running" }),
    makeTodo({ id: "t4", status: "succeeded" }),
    makeTodo({ id: "t5", status: "failed" }),
    makeTodo({ id: "t6", status: "cancelled" }),
    makeTodo({ id: "t7", status: "pending" }),
  ];

  assert.deepEqual(countTodosByStatus(todos), {
    all: 7,
    pending: 2,
    queued: 1,
    running: 1,
    succeeded: 1,
    failed: 1,
    cancelled: 1,
    in_flight: 2,
    active: 4,
  });
});

test("filterTodos filters by status (including queued under running), search query, and workspace scope", () => {
  const todos = [
    makeTodo({ id: "t-run", status: "running", title: "Deploy canary", source: "webhook", workspace_id: "ws-1" }),
    makeTodo({ id: "t-queue", status: "queued", title: "Inspect webhook alert", source: "webhook", workspace_id: null }),
    makeTodo({
      id: "t-done",
      status: "succeeded",
      title: "Generate weekly digest",
      source: "cron",
      result_summary: "Found 2 regressions in payment flow",
      workspace_id: "ws-2",
    }),
    makeTodo({ id: "t-fail", status: "failed", title: "Sync CRM", error_message: "401 unauthorized", workspace_id: "ws-1" }),
  ];

  assert.deepEqual(
    filterTodos(todos, { status: "running" }).map((t) => t.id),
    ["t-run", "t-queue"]
  );
  assert.deepEqual(
    filterTodos(todos, { status: "running", includeQueuedInRunning: false }).map((t) => t.id),
    ["t-run"]
  );
  assert.deepEqual(
    filterTodos(todos, { status: "all", query: "payment flow" }).map((t) => t.id),
    ["t-done"]
  );
  assert.deepEqual(
    filterTodos(todos, { status: "all", query: "unauthorized" }).map((t) => t.id),
    ["t-fail"]
  );
  assert.deepEqual(
    filterTodos(todos, { workspaceId: null }).map((t) => t.id),
    ["t-queue"]
  );
  assert.deepEqual(
    filterTodos(todos, { workspaceId: "ws-1" }).map((t) => t.id),
    ["t-run", "t-fail"]
  );
});

test("sortTodos orders by lifecycle urgency, priority (p0..p3), then newest updated_at without mutating input", () => {
  const list = [
    makeTodo({ id: "done-p0", status: "succeeded", priority: "p0", updated_at: "2026-12-23T07:00:00Z" }),
    makeTodo({ id: "pend-p2-old", status: "pending", priority: "p2", updated_at: "2026-12-23T05:00:00Z" }),
    makeTodo({ id: "pend-p2-new", status: "pending", priority: "p2", updated_at: "2026-12-23T06:30:00Z" }),
    makeTodo({ id: "pend-p0", status: "pending", priority: "p0", updated_at: "2026-12-23T04:00:00Z" }),
    makeTodo({ id: "run-p3", status: "running", priority: "p3", updated_at: "2026-12-23T04:00:00Z" }),
    makeTodo({ id: "queue-p1", status: "queued", priority: "p1", updated_at: "2026-12-23T04:00:00Z" }),
    makeTodo({ id: "fail-p1", status: "failed", priority: "p1", updated_at: "2026-12-23T06:45:00Z" }),
    makeTodo({ id: "cancel-p0", status: "cancelled", priority: "p0", updated_at: "2026-12-23T07:10:00Z" }),
  ];
  const snapshotIds = list.map((t) => t.id);

  const sorted = sortTodos(list);
  assert.deepEqual(
    sorted.map((t) => t.id),
    ["run-p3", "queue-p1", "pend-p0", "pend-p2-new", "pend-p2-old", "fail-p1", "done-p0", "cancel-p0"]
  );
  assert.deepEqual(list.map((t) => t.id), snapshotIds, "sortTodos must not mutate the original array");
});

test("parseEventPayloadInput & formatResultPayload validate JSON objects and extract structured highlights", () => {
  assert.deepEqual(parseEventPayloadInput(""), { ok: true, value: {} });
  assert.deepEqual(parseEventPayloadInput("   \n "), { ok: true, value: {} });
  assert.deepEqual(parseEventPayloadInput('{"ticket": 42, "ok": true}'), {
    ok: true,
    value: { ticket: 42, ok: true },
  });

  const arrayErr = parseEventPayloadInput("[1, 2, 3]");
  assert.equal(arrayErr.ok, false);
  const primitiveErr = parseEventPayloadInput('"hello"');
  assert.equal(primitiveErr.ok, false);
  const syntaxErr = parseEventPayloadInput("{bad json}");
  assert.equal(syntaxErr.ok, false);

  const formatted = formatResultPayload({
    actions_taken: ["Checked logs", "Ran dry-run"],
    findings: ["Timeout was 250ms"],
    next_steps: ["Raise timeout to 5000ms"],
    confidence: 0.95,
  });
  assert.equal(formatted.hasContent, true);
  assert.deepEqual(formatted.actionsTaken, ["Checked logs", "Ran dry-run"]);
  assert.deepEqual(formatted.findings, ["Timeout was 250ms"]);
  assert.deepEqual(formatted.nextSteps, ["Raise timeout to 5000ms"]);
  assert.deepEqual(formatted.extraEntries, [["confidence", 0.95]]);
  assert.ok(formatted.prettyJson.includes('"confidence": 0.95'));

  assert.equal(formatResultPayload({}).hasContent, false);
});

test("accumulateWsEventRefresh marks batch.todos = true for all todo.* lifecycle events", () => {
  const todoEvents = [
    "todo.created",
    "todo.dispatched",
    "todo.completed",
    "todo.failed",
    "todo.cancelled",
  ];

  for (const eventType of todoEvents) {
    const batch = createEmptyPendingWsRefreshBatch();
    assert.equal(batch.todos, false);
    const dirty = accumulateWsEventRefresh(
      batch,
      { event_type: eventType, run_id: null, payload: { todo_id: "todo-1" } },
      { activeRunId: null, activeTab: "board" }
    );
    assert.equal(dirty, true, `expected ${eventType} to mark batch dirty`);
    assert.equal(batch.todos, true, `expected ${eventType} to set batch.todos = true`);
    assert.equal(batch.tasks, false, `expected ${eventType} not to trigger unrelated task refresh`);
  }
});
