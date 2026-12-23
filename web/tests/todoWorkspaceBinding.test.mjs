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
  UNBOUND_TODO_GROUP_KEY,
  applyBindTodoWorkspaceLocally,
  buildTodoWorkspaceBinding,
  countTodosByStatus,
  filterTodosByWorkspaceScope,
  groupTodosByWorkspace,
  resolveTodoWorkspaceBindingView,
  resolveTodoWorkspaceId,
  resolveTodoWorkspacePathPreview,
  todoToWorkspaceSelection,
  todoWorkspaceSelectionToRequest,
} = await import("../src/utils/todoWorkspace.ts");

const {
  ApiError,
  lokiroApi,
  normalizeBindTodoWorkspaceResponse,
  normalizeExecuteTodoResponse,
  normalizeTodoItem,
} = await import("../src/api/client.ts");

const { createDemoSnapshot } = await import("../src/state/demoData.ts");

const {
  accumulateWsEventRefresh,
  createEmptyPendingWsRefreshBatch,
} = await import("../src/state/useLokiroStore.ts");

function jsonResponse(body, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

function noContentResponse() {
  return new Response(null, { status: 204 });
}

async function withMockFetch(handler, fn) {
  const originalFetch = globalThis.fetch;
  const calls = [];
  globalThis.fetch = async (url, init) => {
    const key = String(url);
    const rawBody = typeof init?.body === "string" ? init.body : undefined;
    let parsedBody;
    if (rawBody !== undefined) {
      try {
        parsedBody = JSON.parse(rawBody);
      } catch {
        parsedBody = rawBody;
      }
    }
    calls.push({
      url: key,
      method: init?.method ?? "GET",
      body: rawBody,
      parsedBody,
      headers: init?.headers,
    });
    return handler(key, init, parsedBody);
  };
  try {
    return await fn(calls);
  } finally {
    globalThis.fetch = originalFetch;
  }
}

function makeWorkspace(overrides = {}) {
  return {
    id: "ws-lokiro",
    name: "lokiro-core",
    root_path: "D:/workspace/lokiro",
    description: null,
    default_isolation: "git_worktree",
    default_run_mode: "default",
    antigravity_project_id: null,
    created_at: "2026-12-20T00:00:00Z",
    updated_at: "2026-12-20T00:00:00Z",
    ...overrides,
  };
}

function makeTodo(overrides = {}) {
  return {
    id: "todo-1",
    workspace_id: null,
    workspace: null,
    workspace_binding: null,
    title: "Sample todo",
    description: "",
    status: "pending",
    priority: "p1",
    created_at: "2026-12-20T00:00:00Z",
    updated_at: "2026-12-20T00:00:00Z",
    ...overrides,
  };
}

// ---------------------------------------------------------------------------
// 1. Working path matching & preview (`resolveTodoWorkspacePathPreview`)
// ---------------------------------------------------------------------------

test("resolveTodoWorkspacePathPreview matches existing Windows workspaces across slash, case, and extended-prefix spellings", () => {
  const workspaces = [
    makeWorkspace({ id: "ws-lokiro", name: "lokiro-core", root_path: "D:/workspace/lokiro" }),
    makeWorkspace({ id: "ws-posix", name: "atlas-linux", root_path: "/srv/repos/atlas-payments" }),
  ];

  const empty = resolveTodoWorkspacePathPreview("   ", workspaces);
  assert.deepEqual(empty, {
    normalizedPath: "",
    pathKey: "",
    derivedName: "",
    existingWorkspace: null,
    binding: null,
  });

  const slashCase = resolveTodoWorkspacePathPreview("d:\\WORKSPACE\\lokiro\\", workspaces);
  assert.equal(slashCase.normalizedPath, "D:/WORKSPACE/lokiro");
  assert.equal(slashCase.pathKey, "d:/workspace/lokiro");
  assert.equal(slashCase.derivedName, "lokiro");
  assert.equal(slashCase.existingWorkspace?.id, "ws-lokiro");

  const extendedPrefix = resolveTodoWorkspacePathPreview("\\\\?\\D:\\workspace\\lokiro", workspaces);
  assert.equal(extendedPrefix.normalizedPath, "D:/workspace/lokiro");
  assert.equal(extendedPrefix.pathKey, "d:/workspace/lokiro");
  assert.equal(extendedPrefix.existingWorkspace?.id, "ws-lokiro");

  const dotSegments = resolveTodoWorkspacePathPreview("D:\\workspace\\.\\sub\\..\\lokiro\\", workspaces);
  assert.equal(dotSegments.normalizedPath, "D:/workspace/lokiro");
  assert.equal(dotSegments.existingWorkspace?.id, "ws-lokiro");
});

test("resolveTodoWorkspacePathPreview preserves POSIX case-sensitivity and rejects parent/child false matches", () => {
  const workspaces = [
    makeWorkspace({ id: "ws-lokiro", name: "lokiro-core", root_path: "D:/workspace/lokiro" }),
    makeWorkspace({ id: "ws-posix", name: "atlas-linux", root_path: "/srv/repos/atlas-payments" }),
  ];
  const projects = [
    {
      id: "proj-lokiro",
      name: "Lokiro",
      workspace_paths: ["file:///D:/workspace/lokiro"],
      provider: "antigravity",
    },
    {
      id: "proj-atlas-posix",
      name: "Atlas Linux",
      workspace_paths: ["/srv/repos/atlas-payments"],
      provider: "antigravity",
    },
  ];

  // Exact POSIX match succeeds
  const exactPosix = resolveTodoWorkspacePathPreview("/srv/repos/atlas-payments/", workspaces, { projects });
  assert.equal(exactPosix.existingWorkspace?.id, "ws-posix");
  assert.equal(exactPosix.binding?.matchedProject?.id, "proj-atlas-posix");

  // Differently-cased POSIX path does NOT match workspace or project
  const wrongCasePosix = resolveTodoWorkspacePathPreview("/srv/repos/Atlas-Payments", workspaces, { projects });
  assert.equal(wrongCasePosix.normalizedPath, "/srv/repos/Atlas-Payments");
  assert.equal(wrongCasePosix.pathKey, "/srv/repos/Atlas-Payments");
  assert.equal(wrongCasePosix.existingWorkspace, null);
  assert.equal(wrongCasePosix.binding?.matchedProject, null);

  // Parent directory never false-matches child workspace or project
  const parentPath = resolveTodoWorkspacePathPreview("D:/workspace", workspaces, { projects });
  assert.equal(parentPath.existingWorkspace, null);
  assert.equal(parentPath.binding?.matchedProject, null);

  // Child directory never false-matches parent workspace or project
  const childPath = resolveTodoWorkspacePathPreview("D:/workspace/lokiro/web", workspaces, { projects });
  assert.equal(childPath.existingWorkspace, null);
  assert.equal(childPath.binding?.matchedProject, null);
});

test("resolveTodoWorkspacePathPreview derives default name and Antigravity/Codex binding preview including mismatch detection", () => {
  const workspaces = [
    makeWorkspace({ id: "ws-lokiro", name: "lokiro-core", root_path: "D:/workspace/lokiro" }),
  ];
  const projects = [
    {
      id: "proj-new-service",
      name: "New Service",
      workspace_paths: ["file:///D:/repos/new-service"],
      provider: "antigravity",
    },
    {
      id: "codex:new-service",
      name: "New Service Codex",
      workspace_paths: ["D:\\repos\\new-service\\"],
      provider: "codex",
    },
    {
      id: "proj-other",
      name: "Other Repo",
      workspace_paths: ["D:/repos/other-repo"],
      provider: "antigravity",
    },
  ];

  // New path derives basename & discovers matching Antigravity + Codex projects
  const newPath = resolveTodoWorkspacePathPreview("D:\\repos\\new-service\\", workspaces, {
    projects,
    antigravityProjectId: "proj-new-service",
  });
  assert.equal(newPath.normalizedPath, "D:/repos/new-service");
  assert.equal(newPath.derivedName, "new-service");
  assert.equal(newPath.existingWorkspace, null);
  assert.equal(newPath.binding?.status, "bound");
  assert.equal(newPath.binding?.labelEn, "Bound: New Service");
  assert.equal(newPath.binding?.matchedProject?.id, "proj-new-service");
  assert.equal(newPath.binding?.matchedProjects.length, 2);

  // Explicit Codex project preview
  const codexPreview = resolveTodoWorkspacePathPreview("D:\\repos\\new-service\\", workspaces, {
    projects,
    antigravityProjectId: "codex:new-service",
  });
  assert.equal(codexPreview.binding?.status, "bound");
  assert.equal(codexPreview.binding?.labelEn, "Bound (Codex): New Service Codex");
  assert.equal(codexPreview.binding?.warningEn, null);

  // Standalone alias normalizes to outside-of-project
  const standalonePreview = resolveTodoWorkspacePathPreview("D:\\repos\\new-service\\", workspaces, {
    projects,
    antigravityProjectId: "Standalone",
  });
  assert.equal(standalonePreview.binding?.status, "bound");
  assert.equal(standalonePreview.binding?.boundProjectId, "outside-of-project");
  assert.equal(standalonePreview.binding?.labelEn, "Standalone (outside-of-project)");

  // Conflicting explicit project triggers mismatch + suggests matched project
  const conflictPreview = resolveTodoWorkspacePathPreview("D:\\repos\\new-service\\", workspaces, {
    projects,
    antigravityProjectId: "proj-other",
  });
  assert.equal(conflictPreview.binding?.status, "mismatch");
  assert.equal(conflictPreview.binding?.matchedProject?.id, "proj-new-service");
  assert.ok(conflictPreview.binding?.warningEn?.includes("proj-other"));
  assert.ok(conflictPreview.binding?.warningEn?.includes("proj-new-service"));
  assert.ok(conflictPreview.binding?.warningZh?.includes("proj-new-service"));

  // Cross-host unbound path triggers host mismatch with bilingual guidance
  const crossHostPreview = resolveTodoWorkspacePathPreview("D:\\repos\\new-service\\", workspaces, {
    projects,
    hostProjectId: "proj-host",
    hostWorkspaceRoot: "D:/workspace/lokiro",
  });
  assert.equal(crossHostPreview.binding?.status, "mismatch");
  assert.equal(crossHostPreview.binding?.labelEn, "Host Mismatch");
  assert.equal(crossHostPreview.binding?.matchedProject?.id, "proj-new-service");
  assert.ok(crossHostPreview.binding?.warningEn);
  assert.ok(crossHostPreview.binding?.warningZh);
});

// ---------------------------------------------------------------------------
// 2. Workspace scope filtering (`filterTodosByWorkspaceScope` & `resolveTodoWorkspaceId`)
// ---------------------------------------------------------------------------

test("resolveTodoWorkspaceId prefers direct workspace_id and falls back to workspace_binding or workspace", () => {
  assert.equal(resolveTodoWorkspaceId(null), null);
  assert.equal(resolveTodoWorkspaceId(undefined), null);
  assert.equal(resolveTodoWorkspaceId({ workspace_id: "   ", workspace: null, workspace_binding: null }), null);

  assert.equal(
    resolveTodoWorkspaceId({
      workspace_id: " ws-direct ",
      workspace: makeWorkspace({ id: "ws-obj" }),
      workspace_binding: {
        workspace_id: "ws-bind",
        workspace_name: "Bind",
        root_path: "D:/bind",
        normalized_root_path: "D:/bind",
      },
    }),
    "ws-direct"
  );

  assert.equal(
    resolveTodoWorkspaceId({
      workspace_id: null,
      workspace: makeWorkspace({ id: "ws-obj" }),
      workspace_binding: {
        workspace_id: " ws-bind ",
        workspace_name: "Bind",
        root_path: "D:/bind",
        normalized_root_path: "D:/bind",
      },
    }),
    "ws-bind"
  );

  assert.equal(
    resolveTodoWorkspaceId({
      workspace_id: undefined,
      workspace: makeWorkspace({ id: " ws-obj " }),
      workspace_binding: null,
    }),
    "ws-obj"
  );
});

test("filterTodosByWorkspaceScope filters all, active_workspace, workspace (object & shorthand), and unbound scopes accurately", () => {
  const wsA = makeWorkspace({ id: "ws-a", name: "alpha", root_path: "D:/workspace/alpha" });
  const wsB = makeWorkspace({ id: "ws-b", name: "beta", root_path: "D:/workspace/beta" });

  const tDirectA = makeTodo({ id: "t-a-direct", workspace_id: "ws-a" });
  const tBindingA = makeTodo({
    id: "t-a-binding",
    workspace_id: null,
    workspace_binding: buildTodoWorkspaceBinding(wsA),
  });
  const tWorkspaceB = makeTodo({
    id: "t-b-workspace",
    workspace_id: undefined,
    workspace: wsB,
  });
  const tUnbound = makeTodo({ id: "t-unbound", workspace_id: null, workspace: null, workspace_binding: null });
  const all = [tDirectA, tBindingA, tWorkspaceB, tUnbound];

  // "all" returns a copy containing every todo
  const allRes = filterTodosByWorkspaceScope(all, "all");
  assert.deepEqual(allRes.map((t) => t.id), ["t-a-direct", "t-a-binding", "t-b-workspace", "t-unbound"]);
  assert.notEqual(allRes, all);
  assert.deepEqual(
    filterTodosByWorkspaceScope(all, { mode: "all" }).map((t) => t.id),
    ["t-a-direct", "t-a-binding", "t-b-workspace", "t-unbound"]
  );

  // "active_workspace" matches activeWorkspaceId (including fallback sources) and returns [] when missing
  assert.deepEqual(
    filterTodosByWorkspaceScope(all, "active_workspace", { activeWorkspaceId: "ws-a" }).map((t) => t.id),
    ["t-a-direct", "t-a-binding"]
  );
  assert.deepEqual(
    filterTodosByWorkspaceScope(all, { mode: "active_workspace", workspaceId: "ws-b" }).map((t) => t.id),
    ["t-b-workspace"]
  );
  assert.deepEqual(filterTodosByWorkspaceScope(all, "active_workspace", { activeWorkspaceId: null }), []);
  assert.deepEqual(filterTodosByWorkspaceScope(all, "active_workspace", { activeWorkspaceId: "   " }), []);
  assert.deepEqual(filterTodosByWorkspaceScope(all, { mode: "active_workspace" }), []);

  // "workspace" works in both object form and shorthand form
  assert.deepEqual(
    filterTodosByWorkspaceScope(all, { mode: "workspace", workspaceId: "ws-b" }).map((t) => t.id),
    ["t-b-workspace"]
  );
  assert.deepEqual(
    filterTodosByWorkspaceScope(all, "workspace", { workspaceId: "ws-a" }).map((t) => t.id),
    ["t-a-direct", "t-a-binding"]
  );
  assert.deepEqual(filterTodosByWorkspaceScope(all, { mode: "workspace", workspaceId: "" }), []);

  // "unbound" returns strictly todos with no workspace_id, workspace_binding, or workspace
  assert.deepEqual(
    filterTodosByWorkspaceScope(all, "unbound").map((t) => t.id),
    ["t-unbound"]
  );
  assert.deepEqual(
    filterTodosByWorkspaceScope(all, { mode: "unbound" }).map((t) => t.id),
    ["t-unbound"]
  );
});

// ---------------------------------------------------------------------------
// 3. Workspace grouping & status counting (`groupTodosByWorkspace` & `countTodosByStatus`)
// ---------------------------------------------------------------------------

test("countTodosByStatus aggregates total, pending (pending + queued), and every individual status accurately", () => {
  assert.deepEqual(countTodosByStatus([]), {
    total: 0,
    pending: 0,
    pendingOnly: 0,
    queued: 0,
    running: 0,
    completed: 0,
    failed: 0,
    cancelled: 0,
  });

  const counts = countTodosByStatus([
    { status: "pending" },
    { status: "pending" },
    { status: "queued" },
    { status: "running" },
    { status: "completed" },
    { status: "completed" },
    { status: "completed" },
    { status: "failed" },
    { status: "cancelled" },
  ]);

  assert.deepEqual(counts, {
    total: 9,
    pending: 3,
    pendingOnly: 2,
    queued: 1,
    running: 1,
    completed: 3,
    failed: 1,
    cancelled: 1,
  });
});

test("groupTodosByWorkspace orders active first, non-empty ahead of empty, unbound last, and synthesizes unknown bound workspaces", () => {
  const wsA = makeWorkspace({ id: "ws-a", name: "alpha", root_path: "D:/workspace/alpha" });
  const wsB = makeWorkspace({ id: "ws-b", name: "beta", root_path: "D:/workspace/beta" });
  const wsEmpty = makeWorkspace({ id: "ws-empty", name: "empty-ws", root_path: "D:/workspace/empty" });
  const workspaces = [wsEmpty, wsA, wsB];

  const todos = [
    makeTodo({ id: "t1", workspace_id: "ws-a", status: "pending" }),
    makeTodo({ id: "t2", workspace_id: "ws-a", status: "queued" }),
    makeTodo({ id: "t3", workspace_id: "ws-a", status: "failed" }),
    makeTodo({ id: "t4", workspace_id: "ws-b", status: "running" }),
    makeTodo({ id: "t5", workspace_id: "ws-b", status: "completed" }),
    makeTodo({ id: "t6", workspace_id: "ws-b", status: "cancelled" }),
    // References a workspace not yet in `workspaces` catalog
    makeTodo({
      id: "t-orphan-bound",
      workspace_id: "ws-unlisted",
      workspace_binding: {
        workspace_id: "ws-unlisted",
        workspace_name: "unlisted-repo",
        root_path: "D:/repos/unlisted-repo",
        normalized_root_path: "D:/repos/unlisted-repo",
      },
      status: "pending",
    }),
    makeTodo({ id: "t-unbound-1", workspace_id: null, status: "pending" }),
    makeTodo({ id: "t-unbound-2", workspace_id: null, status: "completed" }),
  ];

  // Default: excludes empty workspaces, active workspace (ws-b) first, unbound last
  const groups = groupTodosByWorkspace(todos, workspaces, { activeWorkspaceId: "ws-b" });
  assert.deepEqual(
    groups.map((g) => g.key),
    ["ws-b", "ws-a", "ws-unlisted", UNBOUND_TODO_GROUP_KEY]
  );

  // Verify active workspace group counts & flags
  assert.equal(groups[0].isUnbound, false);
  assert.equal(groups[0].bindingView.isActiveWorkspace, true);
  assert.deepEqual(groups[0].counts, {
    total: 3,
    pending: 0,
    pendingOnly: 0,
    queued: 0,
    running: 1,
    completed: 1,
    failed: 0,
    cancelled: 1,
  });

  // Verify ws-a pending aggregates pendingOnly + queued
  assert.deepEqual(groups[1].counts, {
    total: 3,
    pending: 2,
    pendingOnly: 1,
    queued: 1,
    running: 0,
    completed: 0,
    failed: 1,
    cancelled: 0,
  });

  // Verify unlisted workspace is synthesized as a bound group (never misclassified as unbound)
  const unlistedGroup = groups[2];
  assert.equal(unlistedGroup.isUnbound, false);
  assert.equal(unlistedGroup.workspaceId, "ws-unlisted");
  assert.equal(unlistedGroup.workspaceName, "unlisted-repo");
  assert.equal(unlistedGroup.normalizedRootPath, "D:/repos/unlisted-repo");
  assert.ok(unlistedGroup.accent);
  assert.equal(unlistedGroup.counts.total, 1);

  // Verify trailing unbound group
  const unboundGroup = groups[3];
  assert.equal(unboundGroup.key, "__unbound__");
  assert.equal(unboundGroup.isUnbound, true);
  assert.equal(unboundGroup.workspaceId, null);
  assert.equal(unboundGroup.accent, null);
  assert.equal(unboundGroup.counts.total, 2);
  assert.equal(unboundGroup.counts.pending, 1);
  assert.equal(unboundGroup.counts.completed, 1);

  // includeEmptyWorkspaces: true places empty workspaces after non-empty bound groups and before __unbound__
  const withEmptyWs = groupTodosByWorkspace(todos, workspaces, {
    activeWorkspaceId: "ws-b",
    includeEmptyWorkspaces: true,
  });
  assert.deepEqual(
    withEmptyWs.map((g) => g.key),
    ["ws-b", "ws-a", "ws-unlisted", "ws-empty", UNBOUND_TODO_GROUP_KEY]
  );
  assert.equal(withEmptyWs[3].counts.total, 0);

  // When all todos are bound: unbound omitted by default, included when includeEmptyUnbound: true
  const boundOnlyTodos = todos.filter((t) => t.workspace_id !== null);
  const withoutEmptyUnbound = groupTodosByWorkspace(boundOnlyTodos, [wsA, wsB]);
  assert.equal(withoutEmptyUnbound.some((g) => g.isUnbound), false);

  const withEmptyUnbound = groupTodosByWorkspace(boundOnlyTodos, [wsA, wsB], {
    includeEmptyUnbound: true,
  });
  const trailing = withEmptyUnbound[withEmptyUnbound.length - 1];
  assert.equal(trailing.key, UNBOUND_TODO_GROUP_KEY);
  assert.equal(trailing.isUnbound, true);
  assert.equal(trailing.counts.total, 0);
});

// ---------------------------------------------------------------------------
// 4. Project binding view derivation & backend synthesis (`resolveTodoWorkspaceBindingView`)
// ---------------------------------------------------------------------------

test("resolveTodoWorkspaceBindingView handles unbound, Antigravity, Codex, standalone, and host_matched views without warnings", () => {
  // Unbound todo -> bilingual Global Event labels, no warning
  const unboundView = resolveTodoWorkspaceBindingView(makeTodo({ workspace_id: null }));
  assert.equal(unboundView.isBound, false);
  assert.equal(unboundView.workspaceId, null);
  assert.equal(unboundView.statusLabelZh, "未绑定（全局事件）");
  assert.equal(unboundView.statusLabelEn, "Unbound (Global Event)");
  assert.equal(unboundView.projectBindingStatus, "unbound");
  assert.equal(unboundView.hasWarning, false);
  assert.equal(unboundView.warningZh, null);
  assert.equal(unboundView.warningEn, null);

  const projects = [
    { id: "proj-lokiro", name: "Lokiro IDE", workspace_paths: ["D:/workspace/lokiro"], provider: "antigravity" },
    { id: "codex:atlas", name: "Atlas Codex", workspace_paths: ["D:/workspace/atlas-payments"], provider: "codex" },
  ];

  // Bound Antigravity project
  const wsAgy = makeWorkspace({
    id: "ws-lokiro",
    name: "lokiro",
    root_path: "D:/workspace/lokiro",
    antigravity_project_id: "proj-lokiro",
  });
  const agyView = resolveTodoWorkspaceBindingView(makeTodo({ workspace_id: "ws-lokiro" }), {
    workspaces: [wsAgy],
    projects,
    activeWorkspaceId: "ws-lokiro",
  });
  assert.equal(agyView.isBound, true);
  assert.equal(agyView.isActiveWorkspace, true);
  assert.equal(agyView.projectBindingStatus, "bound");
  assert.equal(agyView.statusLabelEn, "Bound: Lokiro IDE");
  assert.equal(agyView.statusLabelZh, "已绑定 Lokiro IDE");
  assert.equal(agyView.hasWarning, false);
  assert.ok(agyView.accent);
  assert.ok(agyView.pathSummary);

  // Bound Codex project (`codex:...`)
  const wsCodex = makeWorkspace({
    id: "ws-atlas",
    name: "atlas-payments",
    root_path: "D:/workspace/atlas-payments",
    antigravity_project_id: "codex:atlas",
  });
  const codexView = resolveTodoWorkspaceBindingView(makeTodo({ workspace_id: "ws-atlas" }), {
    workspaces: [wsCodex],
    projects,
  });
  assert.equal(codexView.projectBindingStatus, "bound");
  assert.equal(codexView.statusLabelEn, "Bound (Codex): Atlas Codex");
  assert.equal(codexView.statusLabelZh, "已绑定 Codex: Atlas Codex");
  assert.equal(codexView.hasWarning, false);

  // Standalone (`outside-of-project`)
  const wsStandalone = makeWorkspace({
    id: "ws-standalone",
    name: "custom-dir",
    root_path: "D:/custom/dir",
    antigravity_project_id: "outside-of-project",
  });
  const standaloneView = resolveTodoWorkspaceBindingView(makeTodo({ workspace_id: "ws-standalone" }), {
    workspaces: [wsStandalone],
    projects,
    hostProjectId: "proj-lokiro",
    hostWorkspaceRoot: "D:/workspace/lokiro",
  });
  assert.equal(standaloneView.projectBindingStatus, "bound");
  assert.equal(standaloneView.statusLabelEn, "Standalone (outside-of-project)");
  assert.equal(standaloneView.statusLabelZh, "独立工作区会话 (outside-of-project)");
  assert.equal(standaloneView.hasWarning, false);

  // host_matched
  const wsHost = makeWorkspace({
    id: "ws-host",
    name: "host-repo",
    root_path: "D:\\workspace\\lokiro\\",
    antigravity_project_id: null,
  });
  const hostMatchedView = resolveTodoWorkspaceBindingView(makeTodo({ workspace_id: "ws-host" }), {
    workspaces: [wsHost],
    projects,
    hostProjectId: "proj-lokiro",
    hostWorkspaceRoot: "D:/workspace/lokiro",
  });
  assert.equal(hostMatchedView.projectBindingStatus, "host_matched");
  assert.equal(hostMatchedView.statusLabelEn, "Host Matched");
  assert.equal(hostMatchedView.statusLabelZh, "宿主会话一致");
  assert.equal(hostMatchedView.hasWarning, false);
});

test("resolveTodoWorkspaceBindingView detects path conflicts, cross-host mismatches, and preserves backend mismatch metadata when local projects are empty", () => {
  const projects = [
    { id: "proj-lokiro", name: "Lokiro", workspace_paths: ["D:/workspace/lokiro"], provider: "antigravity" },
    { id: "proj-atlas", name: "Atlas Payments", workspace_paths: ["D:/workspace/atlas-payments"], provider: "antigravity" },
  ];

  // 1. Path conflict mismatch (workspace root is atlas-payments, but bound to proj-lokiro)
  const wsConflict = makeWorkspace({
    id: "ws-atlas",
    name: "atlas-payments",
    root_path: "D:/workspace/atlas-payments",
    antigravity_project_id: "proj-lokiro",
  });
  const conflictView = resolveTodoWorkspaceBindingView(makeTodo({ workspace_id: "ws-atlas" }), {
    workspaces: [wsConflict],
    projects,
  });
  assert.equal(conflictView.projectBindingStatus, "mismatch");
  assert.equal(conflictView.hasWarning, true);
  assert.equal(conflictView.matchedProject?.id, "proj-atlas");
  assert.ok(conflictView.warningEn?.includes("proj-atlas"));
  assert.ok(conflictView.warningZh?.includes("proj-atlas"));

  // 2. Cross-host unbound mismatch
  const wsCrossHost = makeWorkspace({
    id: "ws-atlas-unbound",
    name: "atlas-payments",
    root_path: "D:/workspace/atlas-payments",
    antigravity_project_id: null,
  });
  const crossHostView = resolveTodoWorkspaceBindingView(makeTodo({ workspace_id: "ws-atlas-unbound" }), {
    workspaces: [wsCrossHost],
    projects,
    hostProjectId: "proj-lokiro",
    hostWorkspaceRoot: "D:/workspace/lokiro",
  });
  assert.equal(crossHostView.projectBindingStatus, "mismatch");
  assert.equal(crossHostView.hasWarning, true);
  assert.equal(crossHostView.statusLabelEn, "Host Mismatch");
  assert.equal(crossHostView.statusLabelZh, "与宿主项目不匹配");
  assert.equal(crossHostView.matchedProject?.id, "proj-atlas");
  assert.ok(crossHostView.warningEn?.includes("Atlas Payments"));
  assert.ok(crossHostView.warningZh?.includes("Atlas Payments"));

  // 3. Backend mismatch & warning preserved even when local `projects` list is empty
  const todoWithBackendMismatch = makeTodo({
    id: "todo-backend-mismatch",
    workspace_id: "ws-remote",
    workspace_binding: {
      workspace_id: "ws-remote",
      workspace_name: "remote-service",
      root_path: "D:/workspace/remote-service",
      normalized_root_path: "D:/workspace/remote-service",
      matched_project_id: "proj-remote",
      matched_project_name: "Remote Service",
      project_binding_status: "mismatch",
      project_binding_warning: "Workspace path differs from host session project.",
    },
  });
  const backendSynthesized = resolveTodoWorkspaceBindingView(todoWithBackendMismatch, {
    workspaces: [],
    projects: [],
  });
  assert.equal(backendSynthesized.isBound, true);
  assert.equal(backendSynthesized.projectBindingStatus, "mismatch");
  assert.equal(backendSynthesized.hasWarning, true);
  assert.equal(backendSynthesized.warningEn, "Workspace path differs from host session project.");
  assert.ok(backendSynthesized.warningZh?.includes("remote-service"));
  assert.ok(backendSynthesized.warningZh?.includes("Workspace path differs from host session project."));
  assert.equal(backendSynthesized.matchedProject?.id, "proj-remote");
  assert.equal(backendSynthesized.matchedProject?.name, "Remote Service");
});

// ---------------------------------------------------------------------------
// 5. Selection <-> REST payload conversion (`todoWorkspaceSelectionToRequest` & `todoToWorkspaceSelection`)
// ---------------------------------------------------------------------------

test("todoWorkspaceSelectionToRequest & todoToWorkspaceSelection round-trip workspace, path, and unbound modes", () => {
  // Unbound selection
  assert.deepEqual(todoWorkspaceSelectionToRequest({ mode: "unbound" }), { workspace_id: null });

  // Workspace selection (trimmed, empty collapses to null)
  assert.deepEqual(
    todoWorkspaceSelectionToRequest({ mode: "workspace", workspaceId: "  ws-lokiro-demo  " }),
    { workspace_id: "ws-lokiro-demo" }
  );
  assert.deepEqual(
    todoWorkspaceSelectionToRequest({ mode: "workspace", workspaceId: "   " }),
    { workspace_id: null }
  );

  // Path selection normalizes path, trims workspaceName, converts "Standalone" -> "outside-of-project"
  assert.deepEqual(
    todoWorkspaceSelectionToRequest({
      mode: "path",
      workingPath: "  d:\\repos\\new-service\\  ",
      workspaceName: "  New Service  ",
      defaultIsolation: "git_worktree",
      defaultRunMode: "turbo",
      antigravityProjectId: "Standalone",
    }),
    {
      working_path: "D:/repos/new-service",
      workspace_name: "New Service",
      default_isolation: "git_worktree",
      default_run_mode: "turbo",
      antigravity_project_id: "outside-of-project",
    }
  );

  // Path selection omits unspecified optional fields and converts blank project ID to null
  assert.deepEqual(
    todoWorkspaceSelectionToRequest({
      mode: "path",
      workingPath: "/srv/apps/billing/",
      antigravityProjectId: "   ",
    }),
    {
      working_path: "/srv/apps/billing",
      antigravity_project_id: null,
    }
  );

  // todoToWorkspaceSelection from bound todo
  const boundWs = makeWorkspace({
    id: "ws-atlas",
    name: "atlas-payments",
    root_path: "D:/workspace/atlas-payments",
    antigravity_project_id: "codex:atlas",
  });
  const boundSelection = todoToWorkspaceSelection(
    makeTodo({
      workspace_id: "ws-atlas",
      workspace: boundWs,
      workspace_binding: buildTodoWorkspaceBinding(boundWs),
    }),
    "ws-fallback"
  );
  assert.deepEqual(boundSelection, {
    mode: "workspace",
    workspaceId: "ws-atlas",
    workingPath: "D:/workspace/atlas-payments",
    workspaceName: "atlas-payments",
    antigravityProjectId: "codex:atlas",
  });

  // Unbound existing todo stays unbound even if fallbackWorkspaceId is provided
  assert.deepEqual(
    todoToWorkspaceSelection(makeTodo({ workspace_id: null }), "ws-fallback"),
    { mode: "unbound", workspaceId: null }
  );

  // New creation (todo is null) uses fallbackWorkspaceId if provided, else unbound
  assert.deepEqual(todoToWorkspaceSelection(null, " ws-fallback "), {
    mode: "workspace",
    workspaceId: "ws-fallback",
  });
  assert.deepEqual(todoToWorkspaceSelection(null, null), {
    mode: "unbound",
    workspaceId: null,
  });
});

// ---------------------------------------------------------------------------
// 6. REST API client contract (`lokiroApi` Todo methods + response normalizers)
// ---------------------------------------------------------------------------

test("lokiroApi Todo list/get/create/update/delete endpoints construct exact URLs, query strings, methods, and bodies", async () => {
  const ws = makeWorkspace({ id: "ws-lokiro", name: "lokiro-core", root_path: "D:/workspace/lokiro" });
  const binding = buildTodoWorkspaceBinding(ws);
  const sampleTodo = makeTodo({
    id: "todo-1",
    workspace_id: ws.id,
    workspace: ws,
    workspace_binding: binding,
    title: "Fix lock timeout",
    description: "Inspect WAL lock",
  });

  // 1. listTodos with full query params & envelope unwrapping
  await withMockFetch(
    async () => jsonResponse({ todos: [{ todo: { ...sampleTodo, description: undefined }, workspace: ws, workspace_binding: binding }] }),
    async (calls) => {
      const items = await lokiroApi.listTodos({
        workspace_id: " ws-lokiro ",
        unbound_only: true,
        status: "pending",
        priority: "p0",
        q: " wal lock ",
        limit: 25.9,
      });
      assert.equal(calls.length, 1);
      assert.equal(calls[0].method, "GET");
      assert.equal(
        calls[0].url,
        "/api/v1/todos?workspace_id=ws-lokiro&unbound_only=true&status=pending&priority=p0&q=wal+lock&limit=25"
      );
      assert.equal(items.length, 1);
      assert.equal(items[0].id, "todo-1");
      assert.equal(items[0].description, "");
      assert.equal(items[0].workspace_id, "ws-lokiro");
      assert.equal(items[0].workspace?.id, "ws-lokiro");
    }
  );

  // 2. listWorkspaceTodos with URL-encoded workspace ID & query string
  await withMockFetch(
    async () => jsonResponse([sampleTodo]),
    async (calls) => {
      const items = await lokiroApi.listWorkspaceTodos("ws/special id", {
        status: "running",
        priority: "p1",
        q: "hook",
        limit: 10,
      });
      assert.equal(calls.length, 1);
      assert.equal(calls[0].method, "GET");
      assert.equal(
        calls[0].url,
        "/api/v1/workspaces/ws%2Fspecial%20id/todos?status=running&priority=p1&q=hook&limit=10"
      );
      assert.equal(items.length, 1);
    }
  );

  // 3. createTodo — flat response AND wrapped `{ todo, workspace, workspace_binding }` response
  const createPayload = {
    title: "Create via path",
    working_path: "D:/workspace/lokiro",
    workspace_name: "lokiro-core",
    priority: "p1",
  };
  await withMockFetch(
    async () => jsonResponse(sampleTodo, 201),
    async (calls) => {
      const createdFlat = await lokiroApi.createTodo(createPayload);
      assert.equal(calls[0].method, "POST");
      assert.equal(calls[0].url, "/api/v1/todos");
      assert.deepEqual(calls[0].parsedBody, createPayload);
      assert.equal(createdFlat.id, "todo-1");
      assert.equal(createdFlat.workspace_id, "ws-lokiro");
    }
  );
  await withMockFetch(
    async () =>
      jsonResponse(
        {
          todo: {
            id: "todo-wrapped",
            title: "Wrapped todo",
            status: "pending",
            priority: "p1",
            created_at: "2026-12-20T00:00:00Z",
            updated_at: "2026-12-20T00:00:00Z",
          },
          workspace: ws,
          workspace_binding: binding,
        },
        201
      ),
    async (calls) => {
      const createdWrapped = await lokiroApi.createTodo(createPayload);
      assert.equal(calls[0].method, "POST");
      assert.equal(calls[0].url, "/api/v1/todos");
      assert.equal(createdWrapped.id, "todo-wrapped");
      assert.equal(createdWrapped.description, "");
      assert.equal(createdWrapped.workspace_id, "ws-lokiro");
      assert.equal(createdWrapped.workspace?.id, "ws-lokiro");
      assert.equal(createdWrapped.workspace_binding?.workspace_id, "ws-lokiro");
    }
  );

  // 4. createWorkspaceTodo
  await withMockFetch(
    async () => jsonResponse(sampleTodo, 201),
    async (calls) => {
      const created = await lokiroApi.createWorkspaceTodo("ws-lokiro", { title: "Scoped todo", priority: "p2" });
      assert.equal(calls[0].method, "POST");
      assert.equal(calls[0].url, "/api/v1/workspaces/ws-lokiro/todos");
      assert.deepEqual(calls[0].parsedBody, { title: "Scoped todo", priority: "p2" });
      assert.equal(created.workspace_id, "ws-lokiro");
    }
  );

  // 5. getTodo
  await withMockFetch(
    async () => jsonResponse(sampleTodo),
    async (calls) => {
      const fetched = await lokiroApi.getTodo("todo/1");
      assert.equal(calls[0].method, "GET");
      assert.equal(calls[0].url, "/api/v1/todos/todo%2F1");
      assert.equal(fetched.id, "todo-1");
    }
  );

  // 6. updateTodo
  const patchPayload = { status: "completed", result_summary: "All tests green", workspace_id: null };
  await withMockFetch(
    async () => jsonResponse({ ...sampleTodo, status: "completed", workspace_id: null, workspace: null, workspace_binding: null }),
    async (calls) => {
      const updated = await lokiroApi.updateTodo("todo-1", patchPayload);
      assert.equal(calls[0].method, "PATCH");
      assert.equal(calls[0].url, "/api/v1/todos/todo-1");
      assert.deepEqual(calls[0].parsedBody, patchPayload);
      assert.equal(updated.status, "completed");
      assert.equal(updated.workspace_id, null);
    }
  );

  // 7. deleteTodo returning HTTP 204
  await withMockFetch(
    async () => noContentResponse(),
    async (calls) => {
      const res = await lokiroApi.deleteTodo("todo-1");
      assert.equal(calls[0].method, "DELETE");
      assert.equal(calls[0].url, "/api/v1/todos/todo-1");
      assert.equal(res, undefined);
    }
  );
});

test("lokiroApi.bindTodoWorkspace & normalizers handle wrapped and flat responses and propagate API errors", async () => {
  const ws = makeWorkspace({ id: "ws-new", name: "incident-bot", root_path: "D:/repos/incident-bot" });
  const binding = buildTodoWorkspaceBinding(ws);
  const bindPayload = {
    working_path: "D:/repos/incident-bot",
    workspace_name: "incident-bot",
    default_isolation: "git_worktree",
  };

  // Wrapped response
  await withMockFetch(
    async () =>
      jsonResponse({
        todo: makeTodo({ id: "todo-7", workspace_id: ws.id }),
        workspace: ws,
        workspace_binding: binding,
        workspace_created: true,
        normalized_root_path: "D:/repos/incident-bot",
      }),
    async (calls) => {
      const res = await lokiroApi.bindTodoWorkspace("todo-7", bindPayload);
      assert.equal(calls[0].method, "POST");
      assert.equal(calls[0].url, "/api/v1/todos/todo-7/bind-workspace");
      assert.deepEqual(calls[0].parsedBody, bindPayload);
      assert.equal(res.workspace_created, true);
      assert.equal(res.normalized_root_path, "D:/repos/incident-bot");
      assert.equal(res.workspace?.id, "ws-new");
      assert.equal(res.workspace_binding?.workspace_id, "ws-new");
      assert.equal(res.todo.workspace_id, "ws-new");
      assert.equal(res.todo.workspace?.id, "ws-new");
    }
  );

  // Flat TodoItemWithWorkspace response
  await withMockFetch(
    async () =>
      jsonResponse(
        makeTodo({
          id: "todo-7",
          workspace_id: ws.id,
          workspace: ws,
          workspace_binding: binding,
        })
      ),
    async () => {
      const res = await lokiroApi.bindTodoWorkspace("todo-7", { workspace_id: ws.id });
      assert.equal(res.workspace_created, false);
      assert.equal(res.normalized_root_path, "D:/repos/incident-bot");
      assert.equal(res.workspace?.id, "ws-new");
      assert.equal(res.todo.id, "todo-7");
    }
  );

  // Direct normalizer fallback checks
  const normTodo = normalizeTodoItem({
    id: "todo-inline",
    title: "Inline",
    status: "pending",
    priority: "p2",
    workspace: ws,
  });
  assert.equal(normTodo.workspace_id, "ws-new");
  assert.equal(normTodo.description, "");

  const normUnbound = normalizeBindTodoWorkspaceResponse({
    todo: makeTodo({ id: "todo-u", workspace_id: null }),
    workspace: null,
    workspace_binding: null,
  });
  assert.equal(normUnbound.workspace, null);
  assert.equal(normUnbound.workspace_created, false);
  assert.equal(normUnbound.normalized_root_path, null);

  // Error propagation
  await withMockFetch(
    async () => jsonResponse({ error: "Todo not found", code: "NOT_FOUND" }, 404),
    async () => {
      await assert.rejects(
        () => lokiroApi.bindTodoWorkspace("missing-todo", { workspace_id: null }),
        (err) => err instanceof ApiError && err.status === 404 && err.code === "NOT_FOUND"
      );
    }
  );
});

// ---------------------------------------------------------------------------
// 7. Demo snapshot & local rebind/unbind/create-by-path (`createDemoSnapshot` & `applyBindTodoWorkspaceLocally`)
// ---------------------------------------------------------------------------

test("createDemoSnapshot seeds bound todos for ws-lokiro-demo, ws-atlas-payments, and unbound global todos", () => {
  const snap = createDemoSnapshot();
  const lokiroTodos = snap.todos.filter((t) => resolveTodoWorkspaceId(t) === "ws-lokiro-demo");
  const atlasTodos = snap.todos.filter((t) => resolveTodoWorkspaceId(t) === "ws-atlas-payments");
  const unboundTodos = snap.todos.filter((t) => resolveTodoWorkspaceId(t) === null);

  assert.ok(lokiroTodos.length >= 1, "demo snapshot must include todos bound to ws-lokiro-demo");
  assert.ok(atlasTodos.length >= 1, "demo snapshot must include todos bound to ws-atlas-payments");
  assert.ok(unboundTodos.length >= 1, "demo snapshot must include unbound global todos");

  for (const todo of [...lokiroTodos, ...atlasTodos]) {
    assert.ok(todo.workspace, `bound demo todo ${todo.id} must include embedded workspace`);
    assert.ok(todo.workspace_binding, `bound demo todo ${todo.id} must include workspace_binding`);
    assert.equal(todo.workspace.id, todo.workspace_id);
    assert.equal(todo.workspace_binding.workspace_id, todo.workspace_id);
  }
  for (const todo of unboundTodos) {
    assert.equal(todo.workspace_id, null);
    assert.equal(todo.workspace, null);
    assert.equal(todo.workspace_binding, null);
  }
});

test("applyBindTodoWorkspaceLocally handles workspace_id rebind, equivalent working_path reuse, new-path auto-creation, and unbind", () => {
  const snap = createDemoSnapshot();
  const initialWsCount = snap.workspaces.length;
  const fixedNow = "2026-12-23T08:00:00.000Z";

  // 1. Rebind an unbound demo todo to an existing workspace via workspace_id
  const rebindById = applyBindTodoWorkspaceLocally(
    snap.todos,
    snap.workspaces,
    "todo-global-security-digest",
    { workspace_id: "ws-lokiro-demo" },
    { nowIso: fixedNow }
  );
  assert.equal(rebindById.workspaces.length, initialWsCount);
  assert.equal(rebindById.response.workspace_created, false);
  assert.equal(rebindById.response.normalized_root_path, "D:/workspace/lokiro");
  const boundByIdTodo = rebindById.todos.find((t) => t.id === "todo-global-security-digest");
  assert.equal(boundByIdTodo?.workspace_id, "ws-lokiro-demo");
  assert.equal(boundByIdTodo?.workspace?.id, "ws-lokiro-demo");
  assert.equal(boundByIdTodo?.workspace_binding?.workspace_id, "ws-lokiro-demo");
  assert.equal(boundByIdTodo?.workspace_binding?.normalized_root_path, "D:/workspace/lokiro");
  assert.equal(boundByIdTodo?.updated_at, fixedNow);

  // 2. Rebind via an equivalent working_path spelling reuses ws-atlas-payments without duplicating workspaces
  const rebindByEquivPath = applyBindTodoWorkspaceLocally(
    snap.todos,
    snap.workspaces,
    "todo-global-security-digest",
    { working_path: "d:\\WORKSPACE\\atlas-payments\\" },
    { nowIso: fixedNow }
  );
  assert.equal(rebindByEquivPath.workspaces.length, initialWsCount, "must not duplicate equivalent workspace");
  assert.equal(rebindByEquivPath.response.workspace_created, false);
  assert.equal(rebindByEquivPath.response.workspace?.id, "ws-atlas-payments");
  assert.equal(rebindByEquivPath.response.normalized_root_path, "D:/workspace/atlas-payments");
  const boundByPathTodo = rebindByEquivPath.todos.find((t) => t.id === "todo-global-security-digest");
  assert.equal(boundByPathTodo?.workspace_id, "ws-atlas-payments");
  assert.equal(boundByPathTodo?.workspace_binding?.workspace_name, "atlas-payments");

  // 3. Rebind via a brand-new working_path auto-creates a new workspace and binds the todo to it
  const createByNewPath = applyBindTodoWorkspaceLocally(
    snap.todos,
    snap.workspaces,
    "todo-global-security-digest",
    {
      working_path: "D:\\repos\\incident-bot\\",
      default_isolation: "git_worktree",
      default_run_mode: "turbo",
      antigravity_project_id: "Standalone",
    },
    {
      nowIso: fixedNow,
      createWorkspaceId: () => "ws-incident-bot",
    }
  );
  assert.equal(createByNewPath.response.workspace_created, true);
  assert.equal(createByNewPath.workspaces.length, initialWsCount + 1);
  assert.equal(createByNewPath.response.normalized_root_path, "D:/repos/incident-bot");
  const createdWs = createByNewPath.workspaces.find((w) => w.id === "ws-incident-bot");
  assert.ok(createdWs);
  assert.equal(createdWs.name, "incident-bot");
  assert.equal(createdWs.root_path, "D:/repos/incident-bot");
  assert.equal(createdWs.default_run_mode, "turbo");
  assert.equal(createdWs.antigravity_project_id, "outside-of-project");

  const newPathTodo = createByNewPath.todos.find((t) => t.id === "todo-global-security-digest");
  assert.equal(newPathTodo?.workspace_id, "ws-incident-bot");
  assert.equal(newPathTodo?.workspace?.id, "ws-incident-bot");
  assert.equal(newPathTodo?.workspace_binding?.workspace_id, "ws-incident-bot");
  assert.equal(newPathTodo?.workspace_binding?.normalized_root_path, "D:/repos/incident-bot");
  assert.equal(newPathTodo?.workspace_binding?.project_binding_status, "bound");

  // 4. Unbinding clears workspace_id, workspace, and workspace_binding while preserving other todos
  const unbindRes = applyBindTodoWorkspaceLocally(
    snap.todos,
    snap.workspaces,
    "todo-lokiro-mcp-headers",
    { workspace_id: null },
    { nowIso: fixedNow }
  );
  assert.equal(unbindRes.workspaces.length, initialWsCount);
  assert.equal(unbindRes.response.workspace_created, false);
  assert.equal(unbindRes.response.workspace, null);
  assert.equal(unbindRes.response.workspace_binding, null);
  assert.equal(unbindRes.response.normalized_root_path, null);

  const unboundTarget = unbindRes.todos.find((t) => t.id === "todo-lokiro-mcp-headers");
  assert.equal(unboundTarget?.workspace_id, null);
  assert.equal(unboundTarget?.workspace, null);
  assert.equal(unboundTarget?.workspace_binding, null);

  const untouchedSibling = unbindRes.todos.find((t) => t.id === "todo-lokiro-wal-timeout");
  assert.equal(untouchedSibling?.workspace_id, "ws-lokiro-demo");
  assert.equal(untouchedSibling?.workspace?.id, "ws-lokiro-demo");

  // 5. Missing todo or workspace throws descriptive error
  assert.throws(
    () => applyBindTodoWorkspaceLocally(snap.todos, snap.workspaces, "todo-does-not-exist", { workspace_id: null }),
    /not found/i
  );
  assert.throws(
    () => applyBindTodoWorkspaceLocally(snap.todos, snap.workspaces, "todo-lokiro-mcp-headers", { workspace_id: "ws-missing" }),
    /not found/i
  );
});

// ---------------------------------------------------------------------------
// 8. Store WS event batching regression check
// ---------------------------------------------------------------------------

test("accumulateWsEventRefresh sets batch.todos = true for todo.* WebSocket events without triggering unrelated refreshes", () => {
  const empty = createEmptyPendingWsRefreshBatch();
  assert.equal(empty.todos, false);

  for (const eventType of [
    "todo.created",
    "todo.updated",
    "todo.deleted",
    "todo.workspace_bound",
    "todo.workspace_unbound",
  ]) {
    const batch = createEmptyPendingWsRefreshBatch();
    const dirty = accumulateWsEventRefresh(
      batch,
      { event_type: eventType, run_id: null, payload: {} },
      { activeRunId: "run-1", activeTab: "todos" }
    );
    assert.equal(dirty, true, `${eventType} must mark refresh batch dirty`);
    assert.equal(batch.todos, true, `${eventType} must set batch.todos = true`);
    assert.equal(batch.tasks, false, `${eventType} must not trigger unrelated task refresh`);
    assert.equal(batch.approvals, false);
    assert.equal(batch.context, false);
    assert.equal(batch.connectors, false);
    assert.equal(batch.dashboard, false);
  }

  // Unrelated event leaves batch.todos untouched
  const otherBatch = createEmptyPendingWsRefreshBatch();
  accumulateWsEventRefresh(
    otherBatch,
    { event_type: "task.updated", run_id: "run-1", payload: {} },
    { activeRunId: "run-1", activeTab: "board" }
  );
  assert.equal(otherBatch.tasks, true);
  assert.equal(otherBatch.todos, false);
});

// ---------------------------------------------------------------------------
// 9. Cross-child backend wire contract ({ item, workspace_binding, workspace_created, execution })
// ---------------------------------------------------------------------------

test("lokiroApi Todo client normalizes canonical Rust { item, workspace_binding } envelopes, aliases, and executeTodo", async () => {
  const ws = makeWorkspace({
    id: "ws-rust-alpha",
    name: "Alpha Repo",
    root_path: "D:/repos/alpha",
    antigravity_project_id: "outside-of-project",
  });
  const rustItem = {
    id: "todo-rust-1",
    workspace_id: ws.id,
    title: "Audit alpha migrations",
    description: "Check SQLite WAL migration 0013",
    source: "webhook",
    status: "failed",
    priority: "p0",
    result_summary: "Ran migration smoke check",
    result_payload: { checked: 4 },
    last_error: "Simulated timeout",
    created_at: "2026-12-23T07:00:00Z",
    updated_at: "2026-12-23T07:05:00Z",
    executed_at: "2026-12-23T07:01:00Z",
    completed_at: "2026-12-23T07:05:00Z",
  };
  const rustBinding = {
    workspace_id: ws.id,
    workspace_name: "Alpha Repo",
    normalized_root_path: "D:/repos/alpha",
    antigravity_project_id: "outside-of-project",
    project_binding_status: "bound",
  };

  // 1. listTodos unwraps Rust Vec<TodoItemWithWorkspace> (`[{ item, workspace_binding }]`)
  await withMockFetch(
    async () => jsonResponse([{ item: rustItem, workspace_binding: rustBinding }]),
    async () => {
      const items = await lokiroApi.listTodos({ workspace_id: ws.id, priority: "p0", q: "alpha" });
      assert.equal(items.length, 1);
      assert.equal(items[0].id, "todo-rust-1");
      assert.equal(items[0].title, "Audit alpha migrations");
      assert.equal(items[0].workspace_id, ws.id);
      assert.equal(items[0].error_message, "Simulated timeout");
      assert.equal(items[0].last_error, "Simulated timeout");
      assert.equal(items[0].started_at, "2026-12-23T07:01:00Z");
      assert.equal(items[0].executed_at, "2026-12-23T07:01:00Z");
      assert.deepEqual(items[0].result_payload, { checked: 4 });
      assert.equal(items[0].workspace_binding?.workspace_id, ws.id);
      assert.equal(items[0].workspace_binding?.root_path, "D:/repos/alpha");
      assert.equal(items[0].workspace_binding?.normalized_root_path, "D:/repos/alpha");
      assert.equal(items[0].workspace_binding?.project_binding_status, "bound");
    }
  );

  // 2. bindTodoWorkspace unwraps Rust TodoWorkspaceMutationResponse (with AND without embedded `workspace`)
  const bindMinimal = normalizeBindTodoWorkspaceResponse({
    item: rustItem,
    workspace_binding: rustBinding,
    workspace_created: true,
  });
  assert.equal(bindMinimal.todo.id, "todo-rust-1");
  assert.equal(bindMinimal.todo.workspace_id, ws.id);
  assert.equal(bindMinimal.workspace_created, true);
  assert.equal(bindMinimal.normalized_root_path, "D:/repos/alpha");
  assert.equal(bindMinimal.workspace_binding?.root_path, "D:/repos/alpha");

  const bindEnriched = normalizeBindTodoWorkspaceResponse({
    item: rustItem,
    workspace_binding: rustBinding,
    workspace: ws,
    normalized_root_path: "D:/repos/alpha",
    workspace_created: false,
  });
  assert.equal(bindEnriched.workspace?.id, ws.id);
  assert.equal(bindEnriched.todo.workspace?.id, ws.id);
  assert.equal(bindEnriched.workspace_created, false);

  // 3. executeTodo posts to /api/v1/todos/:todoId/execute and unwraps ExecuteTodoResponse
  await withMockFetch(
    async () =>
      jsonResponse({
        item: { ...rustItem, status: "completed", last_error: null },
        workspace_binding: rustBinding,
        workspace: ws,
        normalized_root_path: "D:/repos/alpha",
        workspace_created: false,
        execution: {
          todo_id: "todo-rust-1",
          workspace_id: ws.id,
          workspace_created: false,
          normalized_root_path: "D:/repos/alpha",
          antigravity_project_id: "outside-of-project",
          provider: "mock",
          transport: "in_process",
          summary: "Mock execution completed",
          duration_ms: 42,
          succeeded: true,
          error: null,
        },
      }),
    async (calls) => {
      const execRes = await lokiroApi.executeTodo("todo-rust-1", { use_mock: true });
      assert.equal(calls[0].method, "POST");
      assert.equal(calls[0].url, "/api/v1/todos/todo-rust-1/execute");
      assert.deepEqual(calls[0].parsedBody, { use_mock: true });
      assert.equal(execRes.todo.id, "todo-rust-1");
      assert.equal(execRes.todo.status, "completed");
      assert.equal(execRes.todo.error_message, null);
      assert.equal(execRes.workspace?.id, ws.id);
      assert.equal(execRes.execution.succeeded, true);
      assert.equal(execRes.execution.provider, "mock");
      assert.equal(execRes.execution.duration_ms, 42);
    }
  );

  // 4. Direct normalizeExecuteTodoResponse handles unbound read-only execution
  const unboundExec = normalizeExecuteTodoResponse({
    item: { ...rustItem, workspace_id: null, status: "completed", last_error: null },
    workspace_created: false,
    execution: {
      todo_id: "todo-rust-1",
      workspace_id: null,
      workspace_created: false,
      provider: "mock",
      transport: "in_process",
      summary: "Unbound ok",
      duration_ms: 12,
      succeeded: true,
      error: null,
    },
  });
  assert.equal(unboundExec.todo.workspace_id, null);
  assert.equal(unboundExec.workspace, null);
  assert.equal(unboundExec.workspace_binding, null);
  assert.equal(unboundExec.execution.succeeded, true);
});
