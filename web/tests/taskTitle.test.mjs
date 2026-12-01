import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { registerHooks } from "node:module";
import { fileURLToPath, pathToFileURL } from "node:url";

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
  compactLocalTaskTitle,
  isOverlyLongTaskTitle,
  mergePreservedTaskDescription,
  resolveReadableTaskTitle,
  stripRedundantTaskTitlePrefixes,
  titleDisplayWidth,
} = await import("../src/utils/taskTitle.ts");

const { applyAuditEventToTasks } = await import("../src/state/taskActivity.ts");

test("compactLocalTaskTitle strips redundant historical prefixes and respects CJK/ASCII display width", () => {
  assert.equal(
    stripRedundantTaskTitlePrefixes("[atlas] Lokiro: [atlas] Lokiro Shared (3 subtasks): Fix Auth"),
    "Fix Auth"
  );
  assert.equal(
    stripRedundantTaskTitlePrefixes("Summarize Approval: [ws] Lokiro: Deploy Check"),
    "Deploy Check"
  );
  // Preserve intentional domain bracket tags when not followed by Lokiro prefix
  assert.equal(stripRedundantTaskTitlePrefixes("[Auth] Fix token refresh"), "[Auth] Fix token refresh");

  const longZh =
    "当前发起的任务和子任务标题过长且难读，希望默认复用 Antigravity 原生自动标题生成能力并且不要覆盖";
  assert.equal(isOverlyLongTaskTitle(longZh), true);
  const compactZh = compactLocalTaskTitle(longZh, 40);
  assert.ok(titleDisplayWidth(compactZh) <= 40, `expected <= 40 units, got '${compactZh}'`);
  assert.equal(compactZh, "当前发起的任务和子任务标题过长且难读");

  const longEn =
    "Refactor authentication middleware across every gateway route and normalize all validation errors for mobile clients";
  assert.equal(isOverlyLongTaskTitle(longEn), true);
  const compactEn = compactLocalTaskTitle(longEn, 40);
  assert.ok(titleDisplayWidth(compactEn) <= 40, `expected <= 40 units, got '${compactEn}'`);
  assert.ok(compactEn.endsWith("…"));
  assert.ok(!compactEn.includes("middlewar…"), "should break at word boundary");

  assert.equal(isOverlyLongTaskTitle("Auth Handler"), false);
  assert.equal(isOverlyLongTaskTitle("优化任务标题展示"), false);
  assert.equal(isOverlyLongTaskTitle("第一行需求说明\n第二行补充细节"), true);
});

test("resolveReadableTaskTitle prioritizes generated title for legacy long titles and preserves fullTitle tooltip", () => {
  // 1. Concise normal task remains untouched
  const shortRes = resolveReadableTaskTitle({
    title: "Auth Handler",
    description: "JWT verification",
    metadata: {},
  });
  assert.deepEqual(shortRes, {
    displayTitle: "Auth Handler",
    fullTitle: "Auth Handler",
    originalTitle: null,
    isCompacted: false,
  });

  // 2. Backend-compacted task keeps concise title and exposes metadata.original_title in fullTitle
  const backfilledRes = resolveReadableTaskTitle({
    title: "复用原生对话标题生成",
    description: "原始长需求文本",
    metadata: {
      original_title: "当前发起的任务和子任务标题过长且难读，复用原有的标题生成能力",
      conversation_generated_title: "复用原生对话标题生成",
    },
  });
  assert.equal(backfilledRes.displayTitle, "复用原生对话标题生成");
  assert.equal(
    backfilledRes.fullTitle,
    "当前发起的任务和子任务标题过长且难读，复用原有的标题生成能力"
  );
  assert.equal(
    backfilledRes.originalTitle,
    "当前发起的任务和子任务标题过长且难读，复用原有的标题生成能力"
  );
  assert.equal(backfilledRes.isCompacted, true);

  // 3. Legacy overly-long task prefers valid metadata.conversation_generated_title
  const legacyWithGenerated = resolveReadableTaskTitle({
    title:
      "[coding_space] Lokiro: 当前发起的任务和子任务标题过长且难读，希望默认复用原生标题生成能力并支持回填",
    description: "",
    metadata: {
      conversation_generated_title: "精简任务标题显示",
    },
  });
  assert.equal(legacyWithGenerated.displayTitle, "精简任务标题显示");
  assert.ok(legacyWithGenerated.fullTitle.startsWith("[coding_space] Lokiro:"));
  assert.equal(legacyWithGenerated.isCompacted, true);

  // 4. Legacy overly-long task with generic generated title falls back to compactLocalTaskTitle
  const legacyWithGeneric = resolveReadableTaskTitle({
    title:
      "[coding_space] Lokiro Shared (3 subtasks): 当前发起的任务和子任务标题过长且难读，复用原有的标题生成能力",
    description: "",
    metadata: {
      conversation_generated_title: "New Conversation",
    },
  });
  assert.equal(legacyWithGeneric.displayTitle, "当前发起的任务和子任务标题过长且难读");
  assert.equal(legacyWithGeneric.isCompacted, true);
});

test("mergePreservedTaskDescription preserves full raw requirement text without duplication", () => {
  const raw = "当前发起的任务和子任务标题过长且难读，复用原有的标题生成能力";
  assert.equal(mergePreservedTaskDescription(raw, "", "精简任务标题"), raw);
  assert.equal(
    mergePreservedTaskDescription(raw, "已有补充说明", "精简任务标题"),
    `${raw}\n\n已有补充说明`
  );
  assert.equal(
    mergePreservedTaskDescription(raw, `${raw}\n\n已有补充说明`, "精简任务标题"),
    `${raw}\n\n已有补充说明`
  );
  assert.equal(mergePreservedTaskDescription("短标题", "补充", "短标题"), "补充");
});

test("applyAuditEventToTasks syncs title and optional description on task.updated events", () => {
  const initialTasks = [
    {
      id: "task-1",
      workspace_id: "ws-1",
      title: "非常非常长的原始任务标题需要通过后端回填精简标题实时刷新到前端界面上",
      description: "",
      status: "running",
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
      write_scope: [],
      read_scope: [],
      context_doc_ids: [],
      assigned_agent_id: "agent-1",
      preferred_provider: "antigravity",
      kanban_column: "running",
      position_x: 0,
      position_y: 0,
      version: 1,
      metadata: {},
      created_at: "2026-12-01T00:00:00Z",
      updated_at: "2026-12-01T00:00:00Z",
    },
  ];

  // Title-only update (e.g. Store::update_task audit payload)
  const afterTitle = applyAuditEventToTasks(initialTasks, {
    seq: 10,
    id: "ev-10",
    workspace_id: "ws-1",
    run_id: "run-1",
    task_id: "task-1",
    agent_id: "agent-1",
    event_type: "task.updated",
    actor: "system",
    payload: {
      title: "复用原生对话标题生成",
      status: "running",
      version: 2,
    },
    created_at: "2026-12-01T00:01:00Z",
  });
  assert.equal(afterTitle[0].title, "复用原生对话标题生成");
  assert.equal(afterTitle[0].status, "running");
  assert.equal(afterTitle[0].assigned_agent_id, "agent-1");

  // Optional description sync when present in payload
  const afterDesc = applyAuditEventToTasks(afterTitle, {
    seq: 11,
    id: "ev-11",
    workspace_id: "ws-1",
    run_id: "run-1",
    task_id: "task-1",
    agent_id: "agent-1",
    event_type: "task.updated",
    actor: "system",
    payload: {
      title: "复用原生对话标题生成",
      description: "完整原始需求文本",
    },
    created_at: "2026-12-01T00:01:05Z",
  });
  assert.equal(afterDesc[0].title, "复用原生对话标题生成");
  assert.equal(afterDesc[0].description, "完整原始需求文本");
});
