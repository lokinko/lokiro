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
  normalizeWorkingPath,
  workingPathKey,
  deriveWorkspaceNameFromPath,
  findWorkspaceByWorkingPath,
} = await import("../src/utils/workspacePath.ts");

const {
  buildFallbackWorkspaceSessionGroups,
  buildFallbackTaskSessionDetail,
  filterWorkspaceSessionGroups,
  summaryToLiveActivity,
  isSessionEndpointUnsupported,
} = await import("../src/utils/sessionWorkbench.ts");

const { createDemoSnapshot } = await import("../src/state/demoData.ts");

test("normalizeWorkingPath & workingPathKey handle Windows, UNC, POSIX, and relative paths", () => {
  assert.equal(normalizeWorkingPath("  d:\\Repo\\App\\  "), "D:/Repo/App");
  assert.equal(normalizeWorkingPath("\\\\?\\D:\\Repo\\.\\sub\\..\\App\\\\"), "D:/Repo/App");
  assert.equal(normalizeWorkingPath("c:\\"), "C:/");
  assert.equal(normalizeWorkingPath("c:"), "C:/");
  assert.equal(normalizeWorkingPath("\\\\?\\UNC\\FileServer\\Share\\Proj\\"), "//FileServer/Share/Proj");
  assert.equal(normalizeWorkingPath("\\\\FileServer\\Share\\..\\Proj\\"), "//FileServer/Share/Proj");
  assert.equal(normalizeWorkingPath("/tmp//repo-crud/./a/../"), "/tmp/repo-crud");
  assert.equal(normalizeWorkingPath("/"), "/");
  assert.equal(normalizeWorkingPath("."), ".");
  assert.equal(normalizeWorkingPath("   "), "");

  // Windows paths compare case-insensitively across slash / prefix variants
  const k1 = workingPathKey("D:\\Repo\\App\\");
  const k2 = workingPathKey("d:/repo/app");
  const k3 = workingPathKey("\\\\?\\d:\\REPO\\.\\sub\\..\\App");
  assert.equal(k1, "d:/repo/app");
  assert.equal(k1, k2);
  assert.equal(k1, k3);

  // POSIX paths preserve case sensitivity and do not receive a Windows drive prefix
  assert.equal(workingPathKey("/tmp/repo-crud/"), "/tmp/repo-crud");
  assert.notEqual(workingPathKey("/tmp/repo-crud"), workingPathKey("/tmp/Repo-Crud"));
});

test("deriveWorkspaceNameFromPath & findWorkspaceByWorkingPath group equivalent working paths", () => {
  assert.equal(deriveWorkspaceNameFromPath("D:\\Users\\Desktop\\lokiro\\"), "lokiro");
  assert.equal(deriveWorkspaceNameFromPath("/tmp/beta-service/"), "beta-service");
  assert.equal(deriveWorkspaceNameFromPath("c:/"), "C");
  assert.equal(deriveWorkspaceNameFromPath("/"), "workspace");
  assert.equal(deriveWorkspaceNameFromPath("."), "workspace");

  const workspaces = [
    { id: "ws-1", name: "lokiro", root_path: "D:/workspace/lokiro" },
    { id: "ws-2", name: "atlas", root_path: "/tmp/atlas-payments" },
  ];

  assert.equal(findWorkspaceByWorkingPath(workspaces, "d:\\WORKSPACE\\lokiro\\")?.id, "ws-1");
  assert.equal(findWorkspaceByWorkingPath(workspaces, "\\\\?\\D:\\workspace\\lokiro")?.id, "ws-1");
  assert.equal(findWorkspaceByWorkingPath(workspaces, "/tmp/atlas-payments/")?.id, "ws-2");
  assert.equal(findWorkspaceByWorkingPath(workspaces, "/tmp/Atlas-Payments"), undefined);
});

test("buildFallbackWorkspaceSessionGroups & filterWorkspaceSessionGroups support multi-workspace demo and degradation", () => {
  const snap = createDemoSnapshot();
  assert.ok(snap.workspaces.length >= 2, "demo snapshot must pre-seed >= 2 distinct workspaces");
  assert.notEqual(
    workingPathKey(snap.workspaces[0].root_path),
    workingPathKey(snap.workspaces[1].root_path)
  );

  const sources = snap.workspaces.map((ws) => {
    const slice = snap.workspaceSlices[ws.id];
    return {
      workspace: ws,
      tasks: slice.tasks,
      runs: slice.runs,
      approvals: slice.approvals,
      auditEvents: slice.auditEvents,
    };
  });

  const groups = buildFallbackWorkspaceSessionGroups(sources, { includeDone: true });
  assert.equal(groups.length, 2);

  const atlasGroup = groups.find((g) => g.workspace.id === "ws-atlas-payments");
  assert.ok(atlasGroup);
  assert.equal(atlasGroup.normalized_root_path, "D:/workspace/atlas-payments");
  assert.equal(atlasGroup.task_counts.total, 3);
  assert.equal(atlasGroup.task_counts.active, 1);
  assert.equal(atlasGroup.task_counts.in_review, 1);

  const runningSummary = atlasGroup.tasks.find((item) => item.task.id === "t-atlas-ledger");
  assert.ok(runningSummary);
  assert.equal(runningSummary.active, true);
  assert.equal(runningSummary.conversation_id, "conv-atlas-ledger-01");
  assert.equal(runningSummary.child_count, 1);

  const liveAct = summaryToLiveActivity(runningSummary);
  assert.ok(liveAct);
  assert.equal(liveAct.conversationId, "conv-atlas-ledger-01");
  assert.equal(liveAct.active, true);

  // Cross-workspace search matches by path and by task title
  const byPath = filterWorkspaceSessionGroups(groups, "atlas-payments");
  assert.equal(byPath.length, 1);
  assert.equal(byPath[0].workspace.id, "ws-atlas-payments");

  const byTaskTitle = filterWorkspaceSessionGroups(groups, "HMAC");
  assert.equal(byTaskTitle.length, 1);
  assert.equal(byTaskTitle[0].tasks.length, 1);
  assert.equal(byTaskTitle[0].tasks[0].task.id, "t-atlas-webhook");

  // Filtering out done tasks reduces task list while preserving total counts
  const openOnly = buildFallbackWorkspaceSessionGroups(sources, { includeDone: false });
  const lokiroOpen = openOnly.find((g) => g.workspace.id === "ws-lokiro-demo");
  assert.ok(lokiroOpen);
  assert.equal(lokiroOpen.task_counts.done, 1);
  assert.ok(lokiroOpen.tasks.every((item) => item.task.status !== "done"));
});

test("buildFallbackTaskSessionDetail & isSessionEndpointUnsupported handle graceful fallback", () => {
  const snap = createDemoSnapshot();
  const ws2 = snap.workspaces.find((w) => w.id === "ws-atlas-payments");
  const slice2 = snap.workspaceSlices["ws-atlas-payments"];
  const parentTask = slice2.tasks.find((t) => t.id === "t-atlas-ledger");

  const detail = buildFallbackTaskSessionDetail({
    workspace: ws2,
    task: parentTask,
    allTasks: slice2.tasks,
    channels: slice2.channels,
    messagesByChannel: slice2.messages,
    auditEvents: slice2.auditEvents,
    approvals: slice2.approvals,
  });

  assert.equal(detail.workspace.id, "ws-atlas-payments");
  assert.equal(detail.child_tasks.length, 1);
  assert.equal(detail.child_tasks[0].id, "t-atlas-webhook");
  assert.equal(detail.channels.length, 1);
  assert.equal(detail.messages.length, 2);
  assert.equal(detail.active_conversation_id, "conv-atlas-ledger-01");

  assert.equal(isSessionEndpointUnsupported({ status: 404 }), true);
  assert.equal(isSessionEndpointUnsupported({ status: 405 }), true);
  assert.equal(isSessionEndpointUnsupported({ status: 501 }), true);
  assert.equal(isSessionEndpointUnsupported({ status: 200, code: "NON_JSON_RESPONSE" }), true);
  assert.equal(isSessionEndpointUnsupported({ status: 409 }), false);
  assert.equal(isSessionEndpointUnsupported({ status: 500 }), false);
});

test("buildFallbackWorkspaceSessionGroups & summaryToLiveActivity preserve merging and optimizing parent phases", () => {
  const ws = {
    id: "ws-merge-opt",
    name: "MergeOpt WS",
    root_path: "/tmp/merge-opt",
    default_isolation: "git_worktree",
    created_at: "2026-11-30T10:00:00Z",
    updated_at: "2026-11-30T10:00:00Z",
  };
  const parentMerging = {
    id: "p-merge",
    workspace_id: ws.id,
    title: "Parent Merging",
    description: "",
    status: "blocked",
    priority: 10,
    isolation_mode: "shared_lock",
    approval_policy: "none",
    write_scope: [],
    read_scope: [],
    context_doc_ids: [],
    parent_task_id: null,
    kanban_column: "blocked",
    position_x: 0,
    position_y: 0,
    version: 1,
    metadata: {},
    created_at: "2026-11-30T10:00:00Z",
    updated_at: "2026-11-30T10:00:00Z",
  };
  const childMerging = {
    ...parentMerging,
    id: "c-merge",
    title: "Child Merge",
    status: "done",
    parent_task_id: "p-merge",
    isolation_mode: "git_worktree",
    kanban_column: "done",
  };
  const parentOpt = {
    ...parentMerging,
    id: "p-opt",
    title: "Parent Optimizing",
    status: "running",
    kanban_column: "running",
  };
  const childOpt = {
    ...parentMerging,
    id: "c-opt",
    title: "Child Opt",
    status: "done",
    parent_task_id: "p-opt",
    kanban_column: "done",
  };

  const groups = buildFallbackWorkspaceSessionGroups([
    {
      workspace: ws,
      tasks: [parentMerging, childMerging, parentOpt, childOpt],
      runs: [{ id: "run-1", workspace_id: ws.id, plan_hash: "h", compiled_plan: { plan_hash: "h", workspace_id: ws.id, entry_task_ids: [], included_task_ids: [], waves: [], channels: [], visibility_matrix: [], context_plan: [], diagnostics: [], has_errors: false, compiled_at: "2026-11-30T10:00:00Z" }, status: "running", current_wave: 0, triggered_by: "human", created_at: "2026-11-30T10:00:00Z" }],
      approvals: [],
      auditEvents: [
        {
          seq: 1,
          id: "ev-1",
          workspace_id: ws.id,
          run_id: "run-1",
          task_id: "c-merge",
          event_type: "worktree.merge_started",
          actor: "system",
          payload: { branch: "b1", target_branch: "main", parent_task_id: "p-merge", merged_child_count: 0, total_child_count: 1 },
          created_at: "2026-11-30T10:01:00Z",
        },
        {
          seq: 2,
          id: "ev-2",
          workspace_id: ws.id,
          run_id: "run-1",
          task_id: "p-opt",
          event_type: "orchestrator.step_dispatched",
          actor: "system",
          payload: { phase: "optimizing", step_role: "parent_rollup", child_task_ids: ["c-opt"], provider: "antigravity" },
          created_at: "2026-11-30T10:02:00Z",
        },
      ],
    },
  ]);

  assert.equal(groups.length, 1);
  const pMergeSummary = groups[0].tasks.find((s) => s.task.id === "p-merge");
  const pOptSummary = groups[0].tasks.find((s) => s.task.id === "p-opt");
  assert.equal(pMergeSummary.phase, "merging");
  assert.equal(pMergeSummary.active, true);
  assert.equal(pOptSummary.phase, "optimizing");
  assert.equal(pOptSummary.active, true);

  const mergeAct = summaryToLiveActivity(pMergeSummary);
  assert.equal(mergeAct.phase, "merging");
  assert.equal(mergeAct.mergeStatus, "merging");
  assert.equal(mergeAct.active, true);

  const optAct = summaryToLiveActivity(pOptSummary);
  assert.equal(optAct.phase, "optimizing");
  assert.equal(optAct.stepRole, "parent_rollup");
  assert.equal(optAct.active, true);
});
