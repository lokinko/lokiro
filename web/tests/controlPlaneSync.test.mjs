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

const { ApiError, lokiroApi, normalizeWorkspaceSummary } = await import("../src/api/client.ts");
const {
  SingleFlightRefreshQueue,
  accumulateWsEventRefresh,
  createEmptyPendingWsRefreshBatch,
  needsAdditionalRunAuditFetch,
  shouldResyncOnWsStatusTransition,
} = await import("../src/state/useLokiroStore.ts");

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
    calls.push({ url: key, method: init?.method ?? "GET" });
    return handler(key, init);
  };
  try {
    return await fn(calls);
  } finally {
    globalThis.fetch = originalFetch;
  }
}

test("lokiroApi.listWorkspaceSummaries uses single GET /api/v1/workspaces/summaries request and normalizes payload", async () => {
  await withMockFetch(
    async (url) => {
      assert.equal(url, "/api/v1/workspaces/summaries");
      return jsonResponse([
        {
          workspace_id: "ws-1",
          total_tasks: 12,
          running_tasks: 3,
          in_review_tasks: 2,
          done_tasks: 5,
          active_runs: 1,
          pending_approvals: 2,
          updated_at: "2026-12-02T12:00:00Z",
        },
        {
          workspace_id: "ws-2",
          total_tasks: 4,
          running_tasks: 0,
          in_review_tasks: 1,
          done_tasks: 3,
          active_runs: 0,
          pending_approvals: 0,
          updated_at: "2026-12-02T12:00:00Z",
        },
      ]);
    },
    async (calls) => {
      const summaries = await lokiroApi.listWorkspaceSummaries({ skipWorkspaceId: "ws-2" });
      assert.equal(calls.length, 1, "must fetch all workspace summaries in a single HTTP request");
      assert.deepEqual(summaries, [
        {
          workspaceId: "ws-1",
          totalTasks: 12,
          runningTasks: 3,
          inReviewTasks: 2,
          doneTasks: 5,
          activeRuns: 1,
          pendingApprovals: 2,
          updatedAt: "2026-12-02T12:00:00Z",
        },
      ]);
    }
  );

  // Also verify normalizeWorkspaceSummary drops blank IDs and handles camelCase variants
  assert.equal(normalizeWorkspaceSummary({ workspace_id: "   " }), null);
  assert.deepEqual(
    normalizeWorkspaceSummary({ workspaceId: "ws-c", totalTasks: 2, runningTasks: 1, inReviewTasks: 0, doneTasks: 1, activeRuns: 1, pendingApprovals: 0 }, "2026-12-02T00:00:00Z"),
    { workspaceId: "ws-c", totalTasks: 2, runningTasks: 1, inReviewTasks: 0, doneTasks: 1, activeRuns: 1, pendingApprovals: 0, updatedAt: "2026-12-02T00:00:00Z" }
  );
});

test("lokiroApi.listWorkspaceSummaries falls back gracefully to legacy per-workspace requests on 404/501 and rethrows 500", async () => {
  // 1. Legacy server where /api/v1/workspaces/{id} catches "summaries" and returns 404 NOT_FOUND
  await withMockFetch(
    async (url) => {
      if (url === "/api/v1/workspaces/summaries") {
        return jsonResponse({ error: "workspace 'summaries' not found", code: "NOT_FOUND" }, 404);
      }
      if (url === "/api/v1/workspaces/ws-b/tasks") {
        return jsonResponse([
          { id: "t1", workspace_id: "ws-b", status: "running" },
          { id: "t2", workspace_id: "ws-b", status: "in_review" },
          { id: "t3", workspace_id: "ws-b", status: "done" },
        ]);
      }
      if (url === "/api/v1/workspaces/ws-b/runs") {
        return jsonResponse([
          { id: "r1", workspace_id: "ws-b", status: "waiting_approval" },
          { id: "r2", workspace_id: "ws-b", status: "completed" },
        ]);
      }
      if (url === "/api/v1/workspaces/ws-b/approvals?status=pending") {
        return jsonResponse([{ id: "a1", workspace_id: "ws-b", status: "pending" }]);
      }
      throw new Error(`unexpected URL in fallback test: ${url}`);
    },
    async (calls) => {
      const summaries = await lokiroApi.listWorkspaceSummaries({
        workspaceIds: ["ws-a", "ws-b"],
        skipWorkspaceId: "ws-a",
      });
      assert.equal(summaries.length, 1);
      assert.equal(summaries[0].workspaceId, "ws-b");
      assert.equal(summaries[0].totalTasks, 3);
      assert.equal(summaries[0].runningTasks, 1);
      assert.equal(summaries[0].inReviewTasks, 1);
      assert.equal(summaries[0].doneTasks, 1);
      assert.equal(summaries[0].activeRuns, 1);
      assert.equal(summaries[0].pendingApprovals, 1);
      assert.equal(calls.length, 4, "1 failed /summaries + 3 legacy requests for non-skipped ws-b");
    }
  );

  // 2. Non-fallback server errors (500) must propagate rather than silently masking failures
  await withMockFetch(
    async () => jsonResponse({ error: "internal db error", code: "STORAGE_ERROR" }, 500),
    async () => {
      await assert.rejects(
        () => lokiroApi.listWorkspaceSummaries({ workspaceIds: ["ws-a"] }),
        (err) => err instanceof ApiError && err.status === 500
      );
    }
  );
});

test("lokiroApi.listAntigravityProjects forwards ?refresh=true only when requested", async () => {
  await withMockFetch(
    async () => jsonResponse({ available: true, projects: [], workspace_bindings: [] }),
    async (calls) => {
      await lokiroApi.listAntigravityProjects();
      await lokiroApi.listAntigravityProjects({ refresh: false });
      await lokiroApi.listAntigravityProjects({ refresh: true });
      assert.deepEqual(
        calls.map((c) => c.url),
        [
          "/api/v1/antigravity/projects",
          "/api/v1/antigravity/projects",
          "/api/v1/antigravity/projects?refresh=true",
        ]
      );
    }
  );
});

test("lokiroApi.listAntigravityModels forwards ?refresh=true only when requested", async () => {
  await withMockFetch(
    async () =>
      jsonResponse({
        available: true,
        source: "live",
        refreshed_at: "2026-12-23T08:00:00Z",
        default_model: "gemini-5-neon-high",
        models: ["gemini-5-neon-high"],
        model_options: [],
        efforts: ["high"],
      }),
    async (calls) => {
      await lokiroApi.listAntigravityModels();
      await lokiroApi.listAntigravityModels({ refresh: false });
      await lokiroApi.listAntigravityModels({ refresh: true });
      assert.deepEqual(
        calls.map((c) => c.url),
        [
          "/api/v1/antigravity/models",
          "/api/v1/antigravity/models",
          "/api/v1/antigravity/models?refresh=true",
        ]
      );
    }
  );
});

test("accumulateWsEventRefresh batches worktree, context, connector, discussion, and dashboard events without immediate storms", () => {
  const batch = createEmptyPendingWsRefreshBatch();

  // Burst of events across all domains while on board tab (dashboard should remain false)
  assert.equal(
    accumulateWsEventRefresh(batch, { event_type: "worktree.merge_conflict", run_id: "run-1", payload: {} }, { activeRunId: "run-1", activeTab: "board" }),
    true
  );
  assert.equal(
    accumulateWsEventRefresh(batch, { event_type: "context.doc_updated", run_id: null, payload: {} }, { activeRunId: "run-1", activeTab: "board" }),
    true
  );
  assert.equal(
    accumulateWsEventRefresh(batch, { event_type: "connector_profile.updated", run_id: null, payload: {} }, { activeRunId: "run-1", activeTab: "board" }),
    true
  );
  assert.equal(
    accumulateWsEventRefresh(batch, { event_type: "discussion.message_posted", run_id: "run-1", payload: { channel_id: "ch-1" } }, { activeRunId: "run-1", activeTab: "board" }),
    true
  );
  assert.equal(
    accumulateWsEventRefresh(batch, { event_type: "discussion.message_posted", run_id: "run-1", payload: { channel_id: "ch-1" } }, { activeRunId: "run-1", activeTab: "board" }),
    true
  );
  assert.equal(
    accumulateWsEventRefresh(batch, { event_type: "discussion.message_posted", run_id: "run-1", payload: { channel_id: "ch-2" } }, { activeRunId: "run-1", activeTab: "board" }),
    true
  );
  assert.equal(
    accumulateWsEventRefresh(batch, { event_type: "telemetry.usage_recorded", run_id: "run-1", payload: {} }, { activeRunId: "run-1", activeTab: "board" }),
    false,
    "telemetry event outside dashboard tab should not trigger dashboard refresh"
  );

  assert.equal(batch.tasks, true);
  assert.equal(batch.runId, "run-1");
  assert.equal(batch.worktreeConflicts, true);
  assert.equal(batch.channels, true);
  assert.deepEqual(Array.from(batch.channelIds).sort(), ["ch-1", "ch-2"]);
  assert.equal(batch.context, true);
  assert.equal(batch.connectors, true);
  assert.equal(batch.dashboard, false);

  // When on dashboard tab, telemetry/handoff/completed events batch into batch.dashboard
  assert.equal(
    accumulateWsEventRefresh(batch, { event_type: "telemetry.usage_recorded", run_id: "run-1", payload: {} }, { activeRunId: "run-1", activeTab: "dashboard" }),
    true
  );
  assert.equal(batch.dashboard, true);

  // connectors.models_refreshed marks batch.connectors = true on a fresh batch
  const modelsBatch = createEmptyPendingWsRefreshBatch();
  assert.equal(
    accumulateWsEventRefresh(modelsBatch, { event_type: "connectors.models_refreshed", run_id: null, payload: {} }, { activeRunId: "run-1", activeTab: "board" }),
    true
  );
  assert.equal(modelsBatch.connectors, true);
  assert.equal(modelsBatch.tasks, false);
});

test("SingleFlightRefreshQueue deduplicates in-flight requests, coalesces bursts into 1 trailing run, and cancels on reset", async () => {
  const queue = new SingleFlightRefreshQueue();
  let started = 0;
  let concurrent = 0;
  let maxConcurrent = 0;
  const resolvers = [];
  const executedTags = [];

  const makeTask = (tag) => () =>
    new Promise((resolve) => {
      started += 1;
      concurrent += 1;
      maxConcurrent = Math.max(maxConcurrent, concurrent);
      executedTags.push(tag);
      resolvers.push(() => {
        concurrent -= 1;
        resolve();
      });
    });

  // First call starts immediately; subsequent 3 calls while in-flight coalesce to only the latest ("v4")
  assert.equal(queue.schedule("dashboard", makeTask("v1")), true);
  assert.equal(queue.isInFlight("dashboard"), true);
  assert.equal(queue.schedule("dashboard", makeTask("v2")), false);
  assert.equal(queue.schedule("dashboard", makeTask("v3")), false);
  assert.equal(queue.schedule("dashboard", makeTask("v4")), false);

  // A different key runs concurrently without waiting on "dashboard"
  assert.equal(queue.schedule("context", makeTask("ctx-1")), true);

  await new Promise((r) => setTimeout(r, 0));
  assert.equal(started, 2, "only 1 dashboard + 1 context call should be active concurrently");
  assert.deepEqual(executedTags, ["v1", "ctx-1"]);

  // Finish "v1" -> exactly ONE trailing call ("v4") should launch; "v2" & "v3" were coalesced away!
  resolvers[0]();
  await new Promise((r) => setTimeout(r, 10));
  assert.deepEqual(executedTags, ["v1", "ctx-1", "v4"]);
  assert.equal(maxConcurrent, 2);

  // Queue another pending call while "v4" is in-flight, then reset (simulating workspace switch)
  assert.equal(queue.schedule("dashboard", makeTask("v5-stale")), false);
  queue.reset();
  assert.equal(queue.isInFlight("dashboard"), false);

  // Resolving in-flight promises after reset must NOT launch "v5-stale"
  resolvers[1]();
  resolvers[2]();
  await new Promise((r) => setTimeout(r, 10));
  assert.deepEqual(executedTags, ["v1", "ctx-1", "v4"]);
});

test("shouldResyncOnWsStatusTransition triggers full resync ONLY on reconnecting -> connected", () => {
  assert.equal(shouldResyncOnWsStatusTransition("offline", "connecting"), false);
  assert.equal(shouldResyncOnWsStatusTransition("connecting", "connected"), false);
  assert.equal(shouldResyncOnWsStatusTransition("offline", "connected"), false);
  assert.equal(shouldResyncOnWsStatusTransition("connected", "reconnecting"), false);
  assert.equal(shouldResyncOnWsStatusTransition("reconnecting", "offline"), false);
  assert.equal(shouldResyncOnWsStatusTransition("reconnecting", "connected"), true);
});

test("needsAdditionalRunAuditFetch reuses workspace audit tail whenever active run is already covered", () => {
  const mkEv = (run_id, event_type = "task.progress") => ({ run_id, event_type });

  // 1. Small workspace (< 300 events total) -> complete history already present
  assert.equal(needsAdditionalRunAuditFetch([mkEv("run-1", "task.progress")], "run-1", 300), false);

  // 2. Full 300-event tail containing run.started for active run -> complete run history already present
  const withStart = [
    ...Array.from({ length: 250 }, () => mkEv("run-old")),
    mkEv("run-active", "run.started"),
    ...Array.from({ length: 49 }, () => mkEv("run-active")),
  ];
  assert.equal(needsAdditionalRunAuditFetch(withStart, "run-active", 300), false);

  // 3. Full 300-event tail where all 300 events already belong to run-active -> per-run latest 300 would be identical!
  const allActive = Array.from({ length: 300 }, () => mkEv("run-active"));
  assert.equal(needsAdditionalRunAuditFetch(allActive, "run-active", 300), false);

  // 4. Full 300-event tail dominated by another run while viewing run-older without run.started -> fetch needed
  const pushedOut = [
    ...Array.from({ length: 295 }, () => mkEv("run-newer")),
    ...Array.from({ length: 5 }, () => mkEv("run-older")),
  ];
  assert.equal(needsAdditionalRunAuditFetch(pushedOut, "run-older", 300), true);
});

test("regression guard: useLokiroStore wires batch summaries, debounced WS refresh queue, reconnect guard, and audit reuse", () => {
  const storePath = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../src/state/useLokiroStore.ts");
  const source = fs.readFileSync(storePath, "utf8");

  assert.ok(source.includes("lokiroApi.listWorkspaceSummaries("), "refreshWorkspaceSummaries must call listWorkspaceSummaries");
  assert.ok(source.includes("accumulateWsEventRefresh("), "handleIncomingAuditEvent must batch events via accumulateWsEventRefresh");
  assert.ok(source.includes("wsRefreshQueueRef.current"), "WS refresh must deduplicate in-flight requests via SingleFlightRefreshQueue");
  assert.ok(source.includes("shouldResyncOnWsStatusTransition(prevState, nextState)"), "WS reconnect resync must guard on reconnecting -> connected");
  assert.ok(source.includes("needsAdditionalRunAuditFetch(auditList, preferredRun.id, 300)"), "loadWorkspaceData must reuse already-fetched active run audit events");
  assert.ok(source.includes("refreshAntigravityModels"), "useLokiroStore must wire live Antigravity model catalog refresh");
  assert.ok(source.includes('"connectors.models_refreshed"'), "accumulateWsEventRefresh must handle connectors.models_refreshed");
});
