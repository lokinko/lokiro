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

const {
  buildCompiledPlanPreview,
  classifyDiagnostic,
  formatChannelName,
  formatFriendlyDiagnostic,
  formatTaskRefPreview,
  formatTextWithTaskTitles,
  resolveEffectiveModelConfig,
  resolveTaskExecutionAction,
  summarizeDefaultModelConfig,
} = await import("../src/utils/compiledPlanPreview.ts");
const { compilePlanLocally } = await import("../src/state/demoData.ts");

function makeTask(id, overrides = {}) {
  return {
    id,
    workspace_id: "ws-alpha",
    title: `Task ${id}`,
    description: "",
    status: "ready",
    priority: 10,
    isolation_mode: "git_worktree",
    approval_policy: "none",
    discovery_policy: {
      mode: "up_down_only",
      allowed_peer_ids: [],
      allowed_channels: [],
      max_messages_per_run: 20,
      allow_direct_peer_messaging: false,
    },
    write_scope: ["src/**"],
    read_scope: [],
    context_doc_ids: [],
    assigned_agent_id: null,
    preferred_provider: null,
    created_by_type: "agent",
    created_by_id: "agent-1",
    parent_task_id: null,
    kanban_column: "ready",
    position_x: 0,
    position_y: 0,
    version: 1,
    metadata: {},
    created_at: "2026-11-30T10:00:00Z",
    updated_at: "2026-11-30T10:00:00Z",
    ...overrides,
  };
}

function makeProfile(id, overrides = {}) {
  return {
    id,
    workspace_id: "ws-alpha",
    name: `Profile ${id}`,
    provider: "codex",
    transport: "codex_app_server",
    model: "gpt-5-codex",
    effort: "medium",
    roles: [],
    mcp_server_name: "lokiro",
    custom_mcp_url: null,
    extra_config: {},
    enabled: true,
    created_at: "2026-11-30T09:00:00Z",
    updated_at: "2026-11-30T09:00:00Z",
    ...overrides,
  };
}

test("buildCompiledPlanPreview: aggregates workspace metadata, KPIs, DAG task dependencies, roles/actions, and reset toggling", () => {
  const rootId = "11111111-1111-4111-8111-111111111111";
  const doneLeafId = "22222222-2222-4222-8222-222222222222";
  const humanLeafId = "33333333-3333-4333-8333-333333333333";
  const sharedRiskId = "44444444-4444-4444-8444-444444444444";

  const tasks = [
    makeTask(rootId, { title: "Parent Rollup", status: "backlog", isolation_mode: "read_only", write_scope: [], created_by_type: "human" }),
    makeTask(doneLeafId, { title: "Completed Agent Leaf", status: "done", isolation_mode: "git_worktree", write_scope: ["crates/a/**"], created_by_type: "agent" }),
    makeTask(humanLeafId, { title: "Unexpanded Human Leaf", status: "ready", isolation_mode: "git_worktree", write_scope: ["crates/b/**"], created_by_type: "human" }),
    makeTask(sharedRiskId, { title: "Unscoped SharedLock Leaf", status: "failed", isolation_mode: "shared_lock", write_scope: [], created_by_type: "agent" }),
  ];

  const docs = [
    { id: "doc-pin", workspace_id: "ws-alpha", slug: "invariants", title: "Core Invariants", content: "Rules", version: 1, pinned: true, tags: [], updated_by: "human", created_at: "2026-11-30T09:00:00Z", updated_at: "2026-11-30T09:00:00Z" },
    { id: "doc-api", workspace_id: "ws-alpha", slug: "api", title: "API Spec", content: "REST", version: 1, pinned: false, tags: [], updated_by: "human", created_at: "2026-11-30T09:00:00Z", updated_at: "2026-11-30T09:00:00Z" },
  ];

  const workspaces = [
    { id: "ws-alpha", name: "lokiro-main", root_path: "/repo/lokiro", description: "Main space", default_isolation: "git_worktree", created_at: "2026-11-30T08:00:00Z", updated_at: "2026-11-30T08:00:00Z" },
  ];

  const plan = {
    plan_hash: "sha256:abcdef1234",
    workspace_id: "ws-alpha",
    entry_task_ids: [rootId],
    included_task_ids: [rootId, doneLeafId, humanLeafId, sharedRiskId],
    execution_order: "bottom_up",
    leaf_task_ids: [doneLeafId, humanLeafId, sharedRiskId],
    human_confirm_task_ids: [doneLeafId, humanLeafId, sharedRiskId],
    tasks: [
      {
        task_id: doneLeafId,
        isolation_mode: "git_worktree",
        write_scope: ["crates/a/**"],
        worktree_branch: "lokiro/task/22222222",
        is_leaf: true,
        requires_human_confirmation: true,
        created_by_type: "agent",
        depends_on_task_ids: [],
      },
      {
        task_id: humanLeafId,
        isolation_mode: "git_worktree",
        write_scope: ["crates/b/**"],
        worktree_branch: "lokiro/task/33333333",
        is_leaf: true,
        requires_human_confirmation: true,
        created_by_type: "human",
        depends_on_task_ids: [],
      },
      {
        task_id: sharedRiskId,
        isolation_mode: "shared_lock",
        write_scope: [],
        worktree_branch: null,
        is_leaf: true,
        requires_human_confirmation: true,
        created_by_type: "agent",
        depends_on_task_ids: [],
      },
      {
        task_id: rootId,
        isolation_mode: "read_only",
        write_scope: [],
        worktree_branch: null,
        is_leaf: false,
        requires_human_confirmation: false,
        created_by_type: "human",
        depends_on_task_ids: [doneLeafId, humanLeafId, sharedRiskId],
      },
    ],
    channels: [
      { name: `handoff:${doneLeafId}->${rootId}`, topic: `Handoff coordination ${doneLeafId} -> ${rootId}`, participant_task_ids: [doneLeafId, rootId], message_budget: 20 },
      { name: `task:${humanLeafId}`, topic: "Task channel for 'Unexpanded Human Leaf'", participant_task_ids: [humanLeafId], message_budget: 15 },
    ],
    visibility_matrix: [
      { task_id: rootId, visible_peer_task_ids: [doneLeafId], visible_channels: [`handoff:${doneLeafId}->${rootId}`, `task:${rootId}`], discovery_mode: "up_down_only" },
    ],
    context_plan: [
      { task_id: rootId, doc_ids: ["doc-api"], pinned_doc_ids: ["doc-pin"], upstream_handoff_task_ids: [doneLeafId, humanLeafId, sharedRiskId] },
      { task_id: doneLeafId, doc_ids: [], pinned_doc_ids: ["doc-pin"], upstream_handoff_task_ids: [] },
    ],
    diagnostics: [
      { code: "DONE_TASK_SATISFIED", severity: "info", message: `downstream task '${doneLeafId}' is already done`, task_ids: [doneLeafId] },
      { code: "EMPTY_WRITE_SCOPE_WILDCARD", severity: "warning", message: `shared_lock task '${sharedRiskId}' has empty write_scope`, task_ids: [sharedRiskId] },
    ],
    has_errors: false,
    compiled_at: "2026-11-30T10:01:00Z",
  };

  // Without resetDoneTasks
  const previewNoReset = buildCompiledPlanPreview({ plan, tasks, docs, workspaces, resetDoneTasks: false, locale: "zh" });

  assert.equal(previewNoReset.workspace.name, "lokiro-main");
  assert.equal(previewNoReset.workspace.rootPath, "/repo/lokiro");
  assert.equal(previewNoReset.workspace.defaultIsolation, "git_worktree");

  assert.equal(previewNoReset.kpis.totalTasks, 4);
  assert.equal(previewNoReset.kpis.executeCount, 3);
  assert.equal(previewNoReset.kpis.skipDoneCount, 1);
  assert.equal(previewNoReset.kpis.resetRerunCount, 0);
  assert.equal(previewNoReset.kpis.autoDecomposeCount, 1);
  assert.equal(previewNoReset.kpis.leafCount, 3);
  assert.equal(previewNoReset.kpis.rollupCount, 1);
  assert.equal(previewNoReset.kpis.humanConfirmCount, 3);
  assert.equal(previewNoReset.kpis.warningCount, 1);
  assert.equal(previewNoReset.kpis.errorCount, 0);
  assert.equal(previewNoReset.kpis.infoCount, 1);
  assert.equal(previewNoReset.kpis.contextDocCount, 2);
  assert.equal(previewNoReset.kpis.pinnedDocCount, 1);
  assert.equal(previewNoReset.kpis.channelCount, 2);
  assert.equal(previewNoReset.resettableTasksCount, 2);

  // Check individual task preview properties + dependsOn / unlocks graph
  const pDone = previewNoReset.tasks[0];
  assert.equal(pDone.orderIndex, 0);
  assert.equal(pDone.action, "skip_done");
  assert.equal(pDone.role, "leaf");
  assert.equal(pDone.worktreeBranch, "lokiro/task/22222222");
  assert.deepEqual(pDone.dependsOn, []);
  assert.deepEqual(pDone.unlocks.map((u) => u.id), [rootId]);

  const pHuman = previewNoReset.tasks[1];
  assert.equal(pHuman.action, "auto_decompose");
  assert.equal(pHuman.willAutoDecompose, true);

  const pShared = previewNoReset.tasks[2];
  assert.equal(pShared.isSharedLockEmptyScopeRisk, true);
  assert.equal(pShared.action, "resume_checkpoint");
  assert.equal(previewNoReset.kpis.resumeCheckpointCount, 1);

  const pRoot = previewNoReset.tasks[3];
  assert.equal(pRoot.orderIndex, 3);
  assert.equal(pRoot.role, "rollup");
  assert.equal(pRoot.action, "execute");
  assert.equal(pRoot.upstreamHandoffCount, 3);
  assert.equal(pRoot.totalContextDocCount, 2);
  assert.deepEqual(pRoot.dependsOn.map((d) => d.id), [doneLeafId, humanLeafId, sharedRiskId]);
  assert.deepEqual(pRoot.unlocks, []);

  const depSummary = formatTaskRefPreview(pRoot.dependsOn, "、", 2);
  assert.equal(depSummary.label, "Completed Agent Leaf、Unexpanded Human Leaf");
  assert.equal(depSummary.overflow, 1);

  // Check diagnostic formatting and task reference orderIndex
  assert.match(previewNoReset.diagnostics[0].formattedMessage, /Completed Agent Leaf \(22222222\)/);
  assert.equal(previewNoReset.diagnostics[0].tasks[0].orderIndex, 0);

  // Check channels & visibility formatting
  assert.equal(previewNoReset.channels[0].displayName, "交接：Completed Agent Leaf → Parent Rollup");
  assert.match(previewNoReset.channels[0].topic, /Completed Agent Leaf \(22222222\) -> Parent Rollup \(11111111\)/);

  // With resetDoneTasks = true: done + failed tasks both flip to reset_rerun
  const previewReset = buildCompiledPlanPreview({ plan, tasks, docs, workspaces, resetDoneTasks: true, locale: "en" });
  assert.equal(previewReset.kpis.executeCount, 4);
  assert.equal(previewReset.kpis.skipDoneCount, 0);
  assert.equal(previewReset.kpis.resetRerunCount, 2);
  assert.equal(previewReset.tasks[0].action, "reset_rerun");
  assert.equal(previewReset.tasks[2].action, "reset_rerun");
  assert.equal(previewReset.channels[0].displayName, "Handoff: Completed Agent Leaf → Parent Rollup");
});

test("resolveTaskExecutionAction: marks done human leaf with resetDoneTasks as reset_rerun + willAutoDecompose", () => {
  const doneHuman = makeTask("h-1", { status: "done", created_by_type: "human" });

  const skipped = resolveTaskExecutionAction(doneHuman, true, "human", false);
  assert.deepEqual(skipped, { action: "skip_done", willReset: false, willAutoDecompose: false });

  const resetAndSplit = resolveTaskExecutionAction(doneHuman, true, "human", true);
  assert.deepEqual(resetAndSplit, { action: "reset_rerun", willReset: true, willAutoDecompose: true });
});

test("resolveEffectiveModelConfig: respects task > orchestrator > profile > preset precedence without cross-provider leakage", () => {
  const codexProfile = makeProfile("prof-codex", { name: "Codex Default", provider: "codex", model: "gpt-5-codex", effort: "medium", enabled: true });
  const agyProfile = makeProfile("prof-agy", { name: "Antigravity Neon", provider: "antigravity", model: "gemini-4-neon-xhigh", effort: "xhigh", enabled: true });
  const profiles = [codexProfile, agyProfile];

  // 1. Task-level overrides win over orchestrator & profile
  const taskOverride = makeTask("t1", { preferred_provider: "gemini", metadata: { model: "gemini-2.5-pro", effort: "max" } });
  const r1 = resolveEffectiveModelConfig(taskOverride, { provider: "codex", model: "codex/gpt-6.2-sol", effort: "low" }, profiles);
  assert.equal(r1.provider, "gemini");
  assert.equal(r1.providerSource, "task");
  assert.equal(r1.model, "gemini-2.5-pro");
  assert.equal(r1.modelSource, "task");
  assert.equal(r1.effort, "max");
  assert.equal(r1.effortSource, "task");

  // 2. Orchestrator override beats matching workspace profile
  const plainTask = makeTask("t2");
  const r2 = resolveEffectiveModelConfig(plainTask, { provider: "codex", model: "codex/gpt-6.2-sol", effort: "high" }, profiles);
  assert.equal(r2.provider, "codex");
  assert.equal(r2.providerSource, "orchestrator");
  assert.equal(r2.model, "codex/gpt-6.2-sol");
  assert.equal(r2.modelSource, "orchestrator");
  assert.equal(r2.effort, "high");
  assert.equal(r2.effortSource, "orchestrator");
  assert.equal(r2.profileName, "Codex Default");

  // 3. Explicit connector_profile_id beats orchestrator provider
  const profilePinnedTask = makeTask("t3", { metadata: { connector_profile_id: "prof-agy" } });
  const r3 = resolveEffectiveModelConfig(profilePinnedTask, { provider: "codex", model: "", effort: "" }, profiles);
  assert.equal(r3.provider, "antigravity");
  assert.equal(r3.providerSource, "profile");
  assert.equal(r3.model, "gemini-4-neon-xhigh");
  assert.equal(r3.modelSource, "profile");
  assert.equal(r3.effort, "xhigh");
  assert.equal(r3.effortSource, "profile");

  // 4. Task preferred_provider with NO matching enabled profile falls back to preset default
  const geminiTask = makeTask("t4", { preferred_provider: "gemini" });
  const r4 = resolveEffectiveModelConfig(geminiTask, {}, profiles);
  assert.equal(r4.provider, "gemini");
  assert.equal(r4.providerSource, "task");
  assert.equal(r4.model, "gemini-2.5-flash");
  assert.equal(r4.modelSource, "preset");
  assert.equal(r4.effort, "medium");
  assert.equal(r4.effortSource, "preset");
  assert.equal(r4.profileName, null);

  // 5. Completely empty config with no profiles stays auto
  const r5 = resolveEffectiveModelConfig(plainTask, {}, []);
  assert.equal(r5.provider, null);
  assert.equal(r5.providerSource, "auto");
  assert.equal(r5.model, null);
  assert.equal(r5.modelSource, "auto");
});

test("formatTextWithTaskTitles & formatChannelName: formats UUIDs, avoids double-formatting, and protects short prose words", () => {
  const uuidA = "aaaa1111-2222-4333-8444-555555555555";
  const uuidB = "bbbb1111-2222-4333-8444-666666666666";
  const taskMap = new Map([
    [uuidA, makeTask(uuidA, { title: "Build Compiler" })],
    [uuidB, makeTask(uuidB, { title: "Verify UI" })],
    ["a", makeTask("a", { title: "Alpha Node" })],
  ]);

  // Raw UUIDs replaced cleanly
  assert.equal(
    formatTextWithTaskTitles(`write_scope overlap between '${uuidA}' and [${uuidB}]`, taskMap),
    "write_scope overlap between 'Build Compiler (aaaa1111)' and [Verify UI (bbbb1111)]"
  );

  // Backend pre-formatted string is idempotent (no double formatting)
  const preformatted = "downstream task 'Build Compiler (aaaa1111)' is already done";
  assert.equal(formatTextWithTaskTitles(preformatted, taskMap), preformatted);

  // Short task ID "a" replaces quoted 'a' without corrupting article "a"
  assert.equal(formatTextWithTaskTitles("a task 'a' has empty scope", taskMap), "a task 'Alpha Node (a)' has empty scope");

  // Channel name formatting in zh & en
  assert.equal(formatChannelName(`task:${uuidA}`, taskMap, "zh").displayName, "任务：Build Compiler");
  assert.equal(formatChannelName(`task:${uuidA}`, taskMap, "en").displayName, "Task: Build Compiler");
  assert.equal(formatChannelName(`handoff:${uuidA}->${uuidB}`, taskMap, "zh").displayName, "交接：Build Compiler → Verify UI");
  assert.equal(formatChannelName(`handoff:${uuidA}->${uuidB}`, taskMap, "en").displayName, "Handoff: Build Compiler → Verify UI");
  assert.equal(formatChannelName("workspace:run", taskMap, "en").displayName, "Workspace Run");
  assert.equal(formatChannelName("group:core-infra", taskMap, "en").kind, "custom");
});

test("classifyDiagnostic: maps blocking errors, actionable warnings, and background info buckets", () => {
  assert.equal(classifyDiagnostic({ code: "HIERARCHY_MAX_CHILDREN_EXCEEDED", severity: "error" }), "blocking_error");
  assert.equal(classifyDiagnostic({ code: "AGENT_SUBTASK_DEPTH_EXCEEDED", severity: "error" }), "blocking_error");
  assert.equal(classifyDiagnostic({ code: "DAG_CYCLE_DETECTED", severity: "error" }), "blocking_error");
  assert.equal(classifyDiagnostic({ code: "DIRTY_WORKSPACE_REPO", severity: "warning" }), "actionable_warning");
  assert.equal(classifyDiagnostic({ code: "EMPTY_WRITE_SCOPE_WILDCARD", severity: "warning" }), "actionable_warning");
  assert.equal(classifyDiagnostic({ code: "WORKTREE_MERGE_OVERLAP", severity: "warning" }), "actionable_warning");
  assert.equal(classifyDiagnostic({ code: "LEAF_HUMAN_CONFIRMATION_ENABLED", severity: "info" }), "background_info");
  assert.equal(classifyDiagnostic({ code: "DONE_TASK_SATISFIED", severity: "info" }), "background_info");
  assert.equal(classifyDiagnostic({ code: "CANCELLED_DOWNSTREAM_SKIPPED", severity: "info" }), "background_info");
});

test("formatFriendlyDiagnostic: produces bilingual natural-language copy for known codes and safe fallback for unknown codes", () => {
  const tParent = "11111111-1111-4111-8111-111111111111";
  const tChildA = "22222222-2222-4222-8222-222222222222";
  const tChildB = "33333333-3333-4333-8333-333333333333";
  const taskMap = new Map([
    [tParent, makeTask(tParent, { title: "UX Polish" })],
    [tChildA, makeTask(tChildA, { title: "Modal Cleanup" })],
    [tChildB, makeTask(tChildB, { title: "Entry Copy" })],
  ]);

  // DIRTY_WORKSPACE_REPO (zh & en)
  const dirtyDiag = {
    code: "DIRTY_WORKSPACE_REPO",
    severity: "warning",
    message: "Workspace 'lokiro' (/repo/lokiro) Git repository has 3 uncommitted/untracked path(s): [web/a.tsx, web/b.ts, README.md]; git_worktree tasks branch from HEAD and will not include uncommitted edits (merge back may conflict).",
    task_ids: [tChildA],
  };
  const dirtyZh = formatFriendlyDiagnostic(dirtyDiag, taskMap, "zh");
  assert.equal(dirtyZh.bucket, "actionable_warning");
  assert.match(dirtyZh.friendlyTitle, /未提交/);
  assert.match(dirtyZh.friendlyMessage, /3 处.*web\/a\.tsx/);
  assert.ok(dirtyZh.actionHint && dirtyZh.actionHint.includes("提交"));

  const dirtyEn = formatFriendlyDiagnostic(dirtyDiag, taskMap, "en");
  assert.equal(dirtyEn.bucket, "actionable_warning");
  assert.match(dirtyEn.friendlyTitle, /Uncommitted Git changes/i);
  assert.match(dirtyEn.friendlyMessage, /3 uncommitted\/untracked.*web\/a\.tsx/i);
  assert.ok(dirtyEn.actionHint && /commit or stash/i.test(dirtyEn.actionHint));

  // WORKTREE_MERGE_OVERLAP (zh & en)
  const overlapDiag = {
    code: "WORKTREE_MERGE_OVERLAP",
    severity: "warning",
    message: `git_worktree tasks '${tChildA}' and '${tChildB}' have overlapping write_scope; plan merge reconciliation`,
    task_ids: [tChildA, tChildB],
  };
  const overlapZh = formatFriendlyDiagnostic(overlapDiag, taskMap, "zh");
  assert.equal(overlapZh.bucket, "actionable_warning");
  assert.match(overlapZh.friendlyMessage, /Modal Cleanup.*Entry Copy/);
  assert.ok(overlapZh.actionHint);

  const overlapEn = formatFriendlyDiagnostic(overlapDiag, taskMap, "en");
  assert.match(overlapEn.friendlyMessage, /"Modal Cleanup" and "Entry Copy"/);

  // HIERARCHY_MAX_CHILDREN_EXCEEDED (zh & en)
  const maxChildrenDiag = {
    code: "HIERARCHY_MAX_CHILDREN_EXCEEDED",
    severity: "error",
    message: "task 'UX Polish (11111111)' has 4 child nodes, exceeding max 3 per layer",
    task_ids: [tParent, tChildA, tChildB],
  };
  const maxChildrenZh = formatFriendlyDiagnostic(maxChildrenDiag, taskMap, "zh");
  assert.equal(maxChildrenZh.bucket, "blocking_error");
  assert.match(maxChildrenZh.friendlyMessage, /UX Polish.*4 个.*3 个/);
  assert.ok(maxChildrenZh.actionHint);

  const maxChildrenEn = formatFriendlyDiagnostic(maxChildrenDiag, taskMap, "en");
  assert.equal(maxChildrenEn.bucket, "blocking_error");
  assert.match(maxChildrenEn.friendlyMessage, /"UX Polish" has 4 direct subtasks.*3 per layer/);

  // AGENT_SUBTASK_DEPTH_EXCEEDED
  const depthDiag = {
    code: "AGENT_SUBTASK_DEPTH_EXCEEDED",
    severity: "error",
    message: `agent-created task '${tChildA}' cannot have agent-created child '${tChildB}'`,
    task_ids: [tChildA, tChildB],
  };
  const depthZh = formatFriendlyDiagnostic(depthDiag, taskMap, "zh");
  assert.equal(depthZh.bucket, "blocking_error");
  assert.match(depthZh.friendlyMessage, /Modal Cleanup.*Entry Copy.*1 层/);

  // LEAF_HUMAN_CONFIRMATION_ENABLED (background_info)
  const leafDiag = {
    code: "LEAF_HUMAN_CONFIRMATION_ENABLED",
    severity: "info",
    message: "2 bottom leaf task(s) scheduled first and require explicit human confirmation before parent tasks unlock",
    task_ids: [tChildA, tChildB],
  };
  const leafZh = formatFriendlyDiagnostic(leafDiag, taskMap, "zh");
  assert.equal(leafZh.bucket, "background_info");
  assert.match(leafZh.friendlyMessage, /2 个.*人工确认/);

  const leafEn = formatFriendlyDiagnostic(leafDiag, taskMap, "en");
  assert.equal(leafEn.bucket, "background_info");
  assert.match(leafEn.friendlyMessage, /2 bottom leaf task\(s\)/);

  // Unknown diagnostic code safely falls back to formatTextWithTaskTitles
  const unknownDiag = { code: "CUSTOM_FUTURE_CHECK", severity: "warning", message: `custom check flagged '${tChildA}'`, task_ids: [tChildA] };
  const unknownZh = formatFriendlyDiagnostic(unknownDiag, taskMap, "zh");
  assert.equal(unknownZh.bucket, "actionable_warning");
  assert.equal(unknownZh.friendlyMessage, "custom check flagged 'Modal Cleanup (22222222)'");
  assert.equal(unknownZh.actionHint, null);
});

test("summarizeDefaultModelConfig: covers auto, profile, and custom orchestrator overrides in zh/en", () => {
  const agyProfile = makeProfile("prof-agy", { name: "Antigravity Main", provider: "antigravity", model: "gemini-pro-orchestrator-neon", effort: null, enabled: true });

  const autoZh = summarizeDefaultModelConfig({ profiles: [], orchestratorOverride: {}, locale: "zh" });
  assert.equal(autoZh.isCustomOverride, false);
  assert.equal(autoZh.label, "自动选择");

  const autoEn = summarizeDefaultModelConfig({ profiles: [], orchestratorOverride: {}, locale: "en" });
  assert.equal(autoEn.isCustomOverride, false);
  assert.equal(autoEn.label, "Auto");

  const profZh = summarizeDefaultModelConfig({ profiles: [agyProfile], orchestratorOverride: {}, locale: "zh" });
  assert.equal(profZh.isCustomOverride, false);
  assert.equal(profZh.label, "跟随配置 · Antigravity / gemini-pro-orchestrator-neon (high)");

  const profEn = summarizeDefaultModelConfig({ profiles: [agyProfile], orchestratorOverride: {}, locale: "en" });
  assert.equal(profEn.isCustomOverride, false);
  assert.equal(profEn.label, "From profile · Antigravity / gemini-pro-orchestrator-neon (high)");

  const customZh = summarizeDefaultModelConfig({
    profiles: [agyProfile],
    orchestratorOverride: { provider: "codex", model: "codex/gpt-6.2-sol", effort: "high" },
    locale: "zh",
  });
  assert.equal(customZh.isCustomOverride, true);
  assert.equal(customZh.label, "自定义覆盖 · Codex / codex/gpt-6.2-sol (high)");

  const customEn = summarizeDefaultModelConfig({
    profiles: [agyProfile],
    orchestratorOverride: { provider: "codex", model: "codex/gpt-6.2-sol", effort: "high" },
    locale: "en",
  });
  assert.equal(customEn.isCustomOverride, true);
  assert.equal(customEn.label, "Custom override · Codex / codex/gpt-6.2-sol (high)");

  const effortOnlyEn = summarizeDefaultModelConfig({ profiles: [], orchestratorOverride: { effort: "xhigh" }, locale: "en" });
  assert.equal(effortOnlyEn.isCustomOverride, true);
  assert.equal(effortOnlyEn.label, "Custom override · Auto (xhigh)");
});

test("buildCompiledPlanPreview: populates groupedDiagnostics and handles historical plans missing tasks defensively", () => {
  const t1 = "aaaa1111-1111-4111-8111-111111111111";
  const t2 = "bbbb2222-2222-4222-8222-222222222222";
  const tasks = [makeTask(t1, { title: "Root Task" }), makeTask(t2, { title: "Leaf Task" })];
  const plan = {
    plan_hash: "sha256:grouped",
    workspace_id: "ws-alpha",
    entry_task_ids: [t1],
    included_task_ids: [t1, t2],
    leaf_task_ids: [t2],
    human_confirm_task_ids: [t2],
    tasks: undefined,
    channels: [],
    visibility_matrix: [],
    context_plan: [],
    diagnostics: [
      { code: "HIERARCHY_MAX_CHILDREN_EXCEEDED", severity: "error", message: `task '${t1}' has 4 child nodes, exceeding max 3 per layer`, task_ids: [t1] },
      { code: "DIRTY_WORKSPACE_REPO", severity: "warning", message: "Workspace 'alpha' (/repo) Git repository has 1 uncommitted/untracked path(s): [src/app.ts]; git_worktree tasks branch from HEAD and will not include uncommitted edits (merge back may conflict).", task_ids: [t2] },
      { code: "LEAF_HUMAN_CONFIRMATION_ENABLED", severity: "info", message: "1 bottom leaf task(s) scheduled first", task_ids: [t2] },
    ],
    has_errors: true,
    compiled_at: "2026-12-01T00:00:00Z",
  };

  const preview = buildCompiledPlanPreview({
    plan,
    tasks,
    docs: [],
    profiles: [makeProfile("p-1", { provider: "codex", model: "codex/gpt-6.2-sol", effort: "high" })],
    resetDoneTasks: false,
    locale: "zh",
  });

  assert.deepEqual(preview.tasks, []);
  assert.equal(preview.kpis.leafCount, 1);
  assert.equal(preview.kpis.rollupCount, 1);
  assert.equal(preview.diagnostics.length, 3);
  assert.equal(preview.groupedDiagnostics.blockingErrors.length, 1);
  assert.equal(preview.groupedDiagnostics.actionableWarnings.length, 1);
  assert.equal(preview.groupedDiagnostics.backgroundInfos.length, 1);
  assert.equal(preview.groupedDiagnostics.blockingErrors[0].code, "HIERARCHY_MAX_CHILDREN_EXCEEDED");
  assert.equal(preview.groupedDiagnostics.actionableWarnings[0].code, "DIRTY_WORKSPACE_REPO");
  assert.equal(preview.groupedDiagnostics.backgroundInfos[0].code, "LEAF_HUMAN_CONFIRMATION_ENABLED");
  assert.equal(preview.defaultModelSummary.isCustomOverride, false);
  assert.equal(preview.defaultModelSummary.label, "跟随配置 · Codex / codex/gpt-6.2-sol (high)");
});

test("buildCompiledPlanPreview: integrates resolveReadableTaskTitle for legacy long and prefixed titles", () => {
  const rootId = "aaaa1111-1111-4111-8111-111111111111";
  const childId = "bbbb2222-2222-4222-8222-222222222222";
  const tasks = [
    makeTask(rootId, {
      title: "当前发起的任务和子任务标题过长且难读，需要复用原有的原生标题生成能力并同步到所有任务视图与弹窗中展示",
      metadata: { conversation_generated_title: "精简任务标题与原生同步" },
    }),
    makeTask(childId, { title: "[lokiro] Lokiro: 精简运行前弹窗", status: "ready", isolation_mode: "shared_lock", write_scope: [] }),
  ];

  const plan = {
    plan_hash: "sha256:readable-titles",
    workspace_id: "ws-alpha",
    entry_task_ids: [rootId],
    included_task_ids: [rootId, childId],
    leaf_task_ids: [childId],
    human_confirm_task_ids: [childId],
    tasks: [
      { task_id: childId, isolation_mode: "shared_lock", write_scope: [], worktree_branch: null, is_leaf: true, requires_human_confirmation: true, created_by_type: "agent", depends_on_task_ids: [] },
      { task_id: rootId, isolation_mode: "read_only", write_scope: [], worktree_branch: null, is_leaf: false, requires_human_confirmation: false, created_by_type: "human", depends_on_task_ids: [childId] },
    ],
    channels: [{ name: `handoff:${childId}->${rootId}`, topic: `Handoff ${childId} -> ${rootId}`, participant_task_ids: [childId, rootId], message_budget: 20 }],
    visibility_matrix: [],
    context_plan: [],
    diagnostics: [{ code: "EMPTY_WRITE_SCOPE_WILDCARD", severity: "warning", message: `shared_lock task '${childId}' has empty write_scope`, task_ids: [childId] }],
    has_errors: false,
    compiled_at: "2026-12-01T00:00:00Z",
  };

  const preview = buildCompiledPlanPreview({ plan, tasks, docs: [], resetDoneTasks: false, locale: "zh" });

  assert.equal(preview.entryTasks[0].title, "精简任务标题与原生同步");
  assert.equal(preview.tasks[0].title, "精简运行前弹窗");
  assert.equal(preview.tasks[1].title, "精简任务标题与原生同步");
  assert.equal(preview.channels[0].displayName, "交接：精简运行前弹窗 → 精简任务标题与原生同步");
  assert.match(preview.groupedDiagnostics.actionableWarnings[0].friendlyMessage, /精简运行前弹窗/);
  assert.ok(!preview.groupedDiagnostics.actionableWarnings[0].friendlyMessage.includes("[lokiro] Lokiro:"));
});

test("resolveTaskExecutionAction & buildCompiledPlanPreview: classifies stalled/running/claimed/failed/session tasks as resume_checkpoint unless resetDoneTasks is true", () => {
  const runningLeaf = makeTask("t-run", { status: "running", created_by_type: "agent" });
  const claimedLeaf = makeTask("t-claim", { status: "claimed", created_by_type: "agent" });
  const failedLeaf = makeTask("t-fail", { status: "failed", created_by_type: "agent" });
  const priorSessionLeaf = makeTask("t-sess", { status: "ready", created_by_type: "agent", metadata: { shared_conversation_id: "conv-prev-1" } });
  const humanRunningLeaf = makeTask("t-human-run", { status: "running", created_by_type: "human" });
  const freshReadyLeaf = makeTask("t-fresh", { status: "ready", created_by_type: "agent" });

  assert.deepEqual(resolveTaskExecutionAction(runningLeaf, true, "agent", false), { action: "resume_checkpoint", willReset: false, willAutoDecompose: false });
  assert.deepEqual(resolveTaskExecutionAction(claimedLeaf, true, "agent", false), { action: "resume_checkpoint", willReset: false, willAutoDecompose: false });
  assert.deepEqual(resolveTaskExecutionAction(failedLeaf, true, "agent", false), { action: "resume_checkpoint", willReset: false, willAutoDecompose: false });
  assert.deepEqual(resolveTaskExecutionAction(priorSessionLeaf, true, "agent", false), { action: "resume_checkpoint", willReset: false, willAutoDecompose: false });
  assert.deepEqual(resolveTaskExecutionAction(humanRunningLeaf, true, "human", false), { action: "resume_checkpoint", willReset: false, willAutoDecompose: true });
  assert.deepEqual(resolveTaskExecutionAction(freshReadyLeaf, true, "agent", false), { action: "execute", willReset: false, willAutoDecompose: false });

  // When resetDoneTasks = true, running/claimed/failed all flip to reset_rerun
  assert.deepEqual(resolveTaskExecutionAction(runningLeaf, true, "agent", true), { action: "reset_rerun", willReset: true, willAutoDecompose: false });
  assert.deepEqual(resolveTaskExecutionAction(claimedLeaf, true, "agent", true), { action: "reset_rerun", willReset: true, willAutoDecompose: false });
  assert.deepEqual(resolveTaskExecutionAction(failedLeaf, true, "agent", true), { action: "reset_rerun", willReset: true, willAutoDecompose: false });

  const plan = {
    plan_hash: "sha256:resume-kpis", workspace_id: "ws-alpha", entry_task_ids: ["t-run", "t-claim", "t-fail", "t-sess", "t-fresh"],
    included_task_ids: ["t-run", "t-claim", "t-fail", "t-sess", "t-fresh"], leaf_task_ids: ["t-run", "t-claim", "t-fail", "t-sess", "t-fresh"], human_confirm_task_ids: [],
    tasks: ["t-run", "t-claim", "t-fail", "t-sess", "t-fresh"].map((tid) => ({
      task_id: tid, isolation_mode: "git_worktree", write_scope: [`src/${tid}/**`], worktree_branch: `lokiro/task/${tid}`, is_leaf: true, requires_human_confirmation: false, created_by_type: "agent", depends_on_task_ids: [],
    })),
    channels: [], visibility_matrix: [], context_plan: [], diagnostics: [], has_errors: false, compiled_at: "2026-12-02T00:00:00Z",
  };
  const tasks = [runningLeaf, claimedLeaf, failedLeaf, priorSessionLeaf, freshReadyLeaf];

  const resumePreview = buildCompiledPlanPreview({ plan, tasks, docs: [], resetDoneTasks: false, locale: "zh" });
  assert.equal(resumePreview.kpis.resumeCheckpointCount, 4);
  assert.equal(resumePreview.kpis.directExecuteCount, 1);
  assert.equal(resumePreview.kpis.resetRerunCount, 0);
  assert.equal(resumePreview.resettableTasksCount, 3);

  const resetPreview = buildCompiledPlanPreview({ plan, tasks, docs: [], resetDoneTasks: true, locale: "en" });
  assert.equal(resetPreview.kpis.resumeCheckpointCount, 0);
  assert.equal(resetPreview.kpis.resetRerunCount, 3);
  assert.equal(resetPreview.kpis.directExecuteCount, 2);
});

test("compilePlanLocally: emits flat Bottom-Up PlannedTask[] sorted by depth, priority, created_at, id with sanitized branch names", () => {
  const root = makeTask("root-main", { title: "Root", priority: 10, created_at: "2026-11-30T09:00:00Z", isolation_mode: "read_only", write_scope: [] });
  const leafHigh = makeTask("leaf_hi!@1234", { title: "Leaf High", priority: 9, created_at: "2026-11-30T10:05:00Z", isolation_mode: "git_worktree", write_scope: ["src/a/**"], parent_task_id: "root-main" });
  const leafTieEarly = makeTask("leaf-early", { title: "Leaf Early", priority: 5, created_at: "2026-11-30T10:00:00Z", isolation_mode: "git_worktree", write_scope: ["src/b/**"], parent_task_id: "root-main" });
  const leafTieLate = makeTask("leaf-late", { title: "Leaf Late", priority: 5, created_at: "2026-11-30T10:01:00Z", isolation_mode: "git_worktree", write_scope: ["src/b/**"], parent_task_id: "root-main" });

  const edges = [
    { id: "e1", workspace_id: "ws-alpha", from_task_id: "root-main", to_task_id: "leaf_hi!@1234", kind: "hard_dependency", created_at: "2026-11-30T10:00:00Z" },
    { id: "e2", workspace_id: "ws-alpha", from_task_id: "root-main", to_task_id: "leaf-early", kind: "hard_dependency", created_at: "2026-11-30T10:00:00Z" },
    { id: "e3", workspace_id: "ws-alpha", from_task_id: "root-main", to_task_id: "leaf-late", kind: "hard_dependency", created_at: "2026-11-30T10:00:00Z" },
  ];

  const plan = compilePlanLocally("ws-alpha", [root, leafHigh, leafTieLate, leafTieEarly], edges, [], {
    entry_task_ids: ["root-main"],
    include_pinned_context: true,
  });

  assert.equal(plan.has_errors, false);
  assert.deepEqual(
    plan.tasks.map((t) => t.task_id),
    ["leaf_hi!@1234", "leaf-early", "leaf-late", "root-main"]
  );
  assert.equal(plan.tasks[0].worktree_branch, "lokiro/task/leaf_hi1");
  assert.deepEqual(plan.tasks[0].depends_on_task_ids, []);
  assert.deepEqual(plan.tasks[3].depends_on_task_ids, ["leaf-early", "leaf-late", "leaf_hi!@1234"]);
  assert.ok(plan.diagnostics.some((d) => d.code === "WORKTREE_MERGE_OVERLAP"));
});

test("buildCompiledPlanPreview: exposes default-enabled subagent assist policy and clamps custom overrides", () => {
  const tDefault = makeTask("t-sub-def", { title: "Default Subagent", metadata: {} });
  const tDisabled = makeTask("t-sub-off", {
    title: "Disabled Subagent",
    metadata: { subagent_assist: false, subagent_max_parallel: 99 },
  });
  const tCustom = makeTask("t-sub-custom", {
    title: "Custom Subagent",
    metadata: { subagent_assist: true, subagent_max_parallel: 6 },
  });

  const plan = compilePlanLocally("ws-alpha", [tDefault, tDisabled, tCustom], [], [], {
    entry_task_ids: ["t-sub-def", "t-sub-off", "t-sub-custom"],
    include_pinned_context: false,
  });
  const preview = buildCompiledPlanPreview({ plan, tasks: [tDefault, tDisabled, tCustom], docs: [], locale: "en" });
  const byId = new Map(preview.tasks.map((item) => [item.taskId, item]));

  assert.equal(byId.get("t-sub-def").subagentAssistEnabled, true);
  assert.equal(byId.get("t-sub-def").subagentMaxParallel, 4);
  assert.equal(byId.get("t-sub-off").subagentAssistEnabled, false);
  assert.equal(byId.get("t-sub-off").subagentMaxParallel, 8);
  assert.equal(byId.get("t-sub-custom").subagentAssistEnabled, true);
  assert.equal(byId.get("t-sub-custom").subagentMaxParallel, 6);
});
