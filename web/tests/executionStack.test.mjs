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

const { buildExecutionStack, orderStackFrames, formatBarrierReason } = await import(
  "../src/utils/executionStack.ts"
);

function makeTask(id, title, overrides = {}) {
  return {
    id,
    workspace_id: "ws-1",
    title,
    description: "",
    status: "ready",
    priority: 5,
    isolation_mode: "git_worktree",
    approval_policy: "none",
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
    assigned_agent_id: null,
    preferred_provider: null,
    created_by_type: "human",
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

function makeEdge(fromParentId, toChildId, overrides = {}) {
  return {
    id: `edge-${fromParentId}-${toChildId}`,
    workspace_id: "ws-1",
    from_task_id: fromParentId,
    to_task_id: toChildId,
    kind: "hard_dependency",
    condition: null,
    created_at: "2026-11-30T10:00:00Z",
    ...overrides,
  };
}

function makeLane(task_id, lane_index, overrides = {}) {
  return {
    lane_index,
    task_id,
    isolation_mode: "git_worktree",
    write_scope: [],
    assigned_agent_id: null,
    worktree_branch: null,
    is_leaf: false,
    requires_human_confirmation: false,
    created_by_type: "human",
    ...overrides,
  };
}

function makePlan(waves, included_task_ids, overrides = {}) {
  return {
    plan_hash: "sha256:testplan",
    workspace_id: "ws-1",
    entry_task_ids: [included_task_ids[0]],
    included_task_ids,
    execution_order: "bottom_up",
    leaf_task_ids: [],
    human_confirm_task_ids: [],
    waves,
    channels: [],
    visibility_matrix: [],
    context_plan: [],
    diagnostics: [],
    has_errors: false,
    compiled_at: "2026-11-30T10:00:00Z",
    ...overrides,
  };
}

test("buildExecutionStack: multi-layer bottom-up DAG resolves positions, roles, causal chains, and bidirectional ordering", () => {
  // Stored hierarchy (Parent -> Child):
  //   root -> mid-a -> leaf-1, leaf-2
  //   root -> mid-b (via parent_task_id only, testing both edge & parent_task_id)
  //   root -> excluded-cancelled (outside plan.included_task_ids, must be ignored)
  const tasks = [
    makeTask("root", "根目标：发布堆栈视图"),
    makeTask("mid-a", "中层：前端堆栈组件", { parent_task_id: "root" }),
    makeTask("mid-b", "中层：实时同步适配", { parent_task_id: "root" }),
    makeTask("leaf-1", "叶子：数据模型", { parent_task_id: "mid-a" }),
    makeTask("leaf-2", "叶子：单元测试", { parent_task_id: "mid-a" }),
    makeTask("excluded-cancelled", "已取消任务", {
      status: "cancelled",
      parent_task_id: "root",
    }),
  ];

  const edges = [
    makeEdge("root", "mid-a"),
    makeEdge("mid-a", "leaf-1"),
    makeEdge("mid-a", "leaf-2"),
    makeEdge("root", "excluded-cancelled"),
  ];

  const plan = makePlan(
    [
      {
        wave_index: 0,
        is_serial_barrier: false,
        barrier_reason: null,
        lanes: [
          makeLane("leaf-1", 0, { is_leaf: true, requires_human_confirmation: true }),
          makeLane("leaf-2", 1, { is_leaf: true, requires_human_confirmation: true }),
          makeLane("mid-b", 2, { is_leaf: true, requires_human_confirmation: true }),
        ],
      },
      {
        wave_index: 1,
        is_serial_barrier: false,
        barrier_reason: null,
        lanes: [makeLane("mid-a", 0, { is_leaf: false, requires_human_confirmation: false })],
      },
      {
        wave_index: 2,
        is_serial_barrier: false,
        barrier_reason: null,
        lanes: [makeLane("root", 0, { is_leaf: false, requires_human_confirmation: true })],
      },
    ],
    ["root", "mid-a", "mid-b", "leaf-1", "leaf-2"],
    {
      entry_task_ids: ["root"],
      leaf_task_ids: ["leaf-1", "leaf-2", "mid-b"],
      human_confirm_task_ids: ["leaf-1", "leaf-2", "mid-b", "root"],
    }
  );

  const stack = buildExecutionStack({ plan, tasks, edges });

  assert.equal(stack.direction, "pop_order");
  assert.equal(stack.totalSteps, 3);
  assert.equal(stack.totalTasks, 5);
  assert.equal(stack.hasRuntime, false);
  assert.equal(stack.hasSerialBarrier, false);
  assert.deepEqual(
    stack.frames.map((f) => f.stepNumber),
    [1, 2, 3]
  );

  const [topFrame, midFrame, baseFrame] = stack.frames;

  // Frame 1: Leaf Entry (Stack Top)
  assert.equal(topFrame.stackPosition, "top");
  assert.equal(topFrame.role, "leaf_entry");
  assert.equal(topFrame.stackDepthFromBase, 2);
  assert.equal(topFrame.parallelCount, 3);
  assert.equal(topFrame.requiresHumanGate, true);
  assert.equal(topFrame.runtimeState, "planned");

  const leaf1 = topFrame.lanes.find((l) => l.taskId === "leaf-1");
  assert.ok(leaf1);
  assert.deepEqual(leaf1.dependsOn, []);
  assert.deepEqual(leaf1.unlocks, [
    { taskId: "mid-a", title: "中层：前端堆栈组件", stepNumber: 2 },
  ]);

  const midB = topFrame.lanes.find((l) => l.taskId === "mid-b");
  assert.ok(midB);
  assert.deepEqual(midB.dependsOn, []);
  assert.deepEqual(midB.unlocks, [
    { taskId: "root", title: "根目标：发布堆栈视图", stepNumber: 3 },
  ]);

  // Frame 2: Intermediate Roll-up
  assert.equal(midFrame.stackPosition, "middle");
  assert.equal(midFrame.role, "intermediate_rollup");
  assert.equal(midFrame.stackDepthFromBase, 1);
  assert.equal(midFrame.requiresHumanGate, false);
  const midA = midFrame.lanes[0];
  assert.deepEqual(
    midA.dependsOn.map((d) => d.taskId).sort(),
    ["leaf-1", "leaf-2"]
  );
  assert.ok(midA.dependsOn.every((d) => d.stepNumber === 1));
  assert.deepEqual(midA.unlocks, [
    { taskId: "root", title: "根目标：发布堆栈视图", stepNumber: 3 },
  ]);

  // Frame 3: Root Roll-up (Stack Base)
  assert.equal(baseFrame.stackPosition, "bottom");
  assert.equal(baseFrame.role, "root_rollup");
  assert.equal(baseFrame.stackDepthFromBase, 0);
  assert.equal(baseFrame.requiresHumanGate, true);
  const rootLane = baseFrame.lanes[0];
  assert.equal(rootLane.isEntryRoot, true);
  // Must deduplicate edge + parent_task_id and exclude `excluded-cancelled`
  assert.deepEqual(
    rootLane.dependsOn.map((d) => ({ id: d.taskId, step: d.stepNumber })),
    [
      { id: "mid-b", step: 1 },
      { id: "mid-a", step: 2 },
    ]
  );
  assert.deepEqual(rootLane.unlocks, []);

  // Direction ordering: bottom_up puts root (#3) first and leaves (#1) last
  const bottomUp = orderStackFrames(stack.frames, "bottom_up");
  assert.deepEqual(
    bottomUp.map((f) => f.stepNumber),
    [3, 2, 1]
  );
  // Original array is not mutated
  assert.deepEqual(
    stack.frames.map((f) => f.stepNumber),
    [1, 2, 3]
  );

  // Passing direction directly to buildExecutionStack
  const builtBottomUp = buildExecutionStack({
    plan,
    tasks,
    edges,
    direction: "bottom_up",
  });
  assert.equal(builtBottomUp.direction, "bottom_up");
  assert.deepEqual(
    builtBottomUp.frames.map((f) => f.stepNumber),
    [3, 2, 1]
  );
  assert.deepEqual(
    orderStackFrames(builtBottomUp.frames, "pop_order").map((f) => f.stepNumber),
    [1, 2, 3]
  );
});

test("buildExecutionStack & formatBarrierReason: serial barriers map role to serial_deferred and translate raw IDs to titles", () => {
  const tasks = [
    makeTask("t-1", "更新共享配置", { parent_task_id: "root" }),
    makeTask("t-10", "写入同一配置文件", { parent_task_id: "root" }),
    makeTask("root", "汇总验证"),
  ];
  const edges = [makeEdge("root", "t-1"), makeEdge("root", "t-10")];

  const plan = makePlan(
    [
      {
        wave_index: 0,
        is_serial_barrier: false,
        barrier_reason: null,
        lanes: [makeLane("t-1", 0, { is_leaf: true, isolation_mode: "shared_lock" })],
      },
      {
        wave_index: 1,
        is_serial_barrier: true,
        barrier_reason: "write_scope overlap between 't-10' and [t-1, t-unknown]",
        lanes: [makeLane("t-10", 0, { is_leaf: true, isolation_mode: "shared_lock" })],
      },
      {
        wave_index: 2,
        is_serial_barrier: false,
        barrier_reason: null,
        lanes: [makeLane("root", 0, { is_leaf: false })],
      },
    ],
    ["root", "t-1", "t-10"],
    { entry_task_ids: ["root"], leaf_task_ids: ["t-1", "t-10"] }
  );

  const stack = buildExecutionStack({ plan, tasks, edges });
  assert.equal(stack.hasSerialBarrier, true);
  assert.equal(stack.frames[0].role, "leaf_entry");
  assert.equal(stack.frames[1].role, "serial_deferred");
  assert.equal(stack.frames[1].isSerialBarrier, true);
  assert.equal(
    stack.frames[1].formattedBarrierReason,
    "write_scope overlap between 「写入同一配置文件」 and [「更新共享配置」, t-unknown]"
  );
  assert.equal(stack.frames[2].role, "root_rollup");

  // Direct formatBarrierReason checks: prefix boundary safety + max_parallel format + plain object map
  const partialMap = new Map([["t-1", { title: "短前缀任务" }]]);
  assert.equal(
    formatBarrierReason("write_scope overlap between 't-1' and [t-10]", partialMap),
    "write_scope overlap between 「短前缀任务」 and [t-10]",
    "must not corrupt t-10 when only t-1 is known"
  );
  assert.equal(
    formatBarrierReason("max_parallel_per_wave limit (1) reached; deferred 't-10'", {
      "t-10": "并发延后任务",
    }),
    "max_parallel_per_wave limit (1) reached; deferred 「并发延后任务」"
  );
  assert.equal(formatBarrierReason(null, partialMap), "");
});

test("buildExecutionStack: single-wave plan yields stackPosition=single and role=single", () => {
  const tasks = [makeTask("solo", "独立单任务")];
  const plan = makePlan(
    [
      {
        wave_index: 0,
        is_serial_barrier: false,
        barrier_reason: null,
        lanes: [makeLane("solo", 0, { is_leaf: true, requires_human_confirmation: true })],
      },
    ],
    ["solo"],
    {
      entry_task_ids: ["solo"],
      leaf_task_ids: ["solo"],
      human_confirm_task_ids: ["solo"],
    }
  );

  const stack = buildExecutionStack({ plan, tasks, edges: [] });
  assert.equal(stack.totalSteps, 1);
  assert.equal(stack.frames.length, 1);
  const only = stack.frames[0];
  assert.equal(only.stepNumber, 1);
  assert.equal(only.totalSteps, 1);
  assert.equal(only.stackDepthFromBase, 0);
  assert.equal(only.stackPosition, "single");
  assert.equal(only.role, "single");
  assert.equal(only.requiresHumanGate, true);
  assert.equal(only.runtimeState, "planned");
  assert.deepEqual(only.lanes[0].dependsOn, []);
  assert.deepEqual(only.lanes[0].unlocks, []);
});

test("buildExecutionStack: runtime lifecycle derives popped, active, waiting_approval, failed, and queued states accurately", () => {
  const tasks = [
    makeTask("w0-a", "叶子 A", { status: "done", parent_task_id: "w1-a" }),
    makeTask("w0-b", "叶子 B", { status: "done", parent_task_id: "w1-a" }),
    makeTask("w1-a", "中层汇总", { status: "running", parent_task_id: "w2-root" }),
    makeTask("w2-root", "最终目标", { status: "backlog" }),
  ];
  const edges = [
    makeEdge("w1-a", "w0-a"),
    makeEdge("w1-a", "w0-b"),
    makeEdge("w2-root", "w1-a"),
  ];
  const plan = makePlan(
    [
      {
        wave_index: 0,
        is_serial_barrier: false,
        barrier_reason: null,
        lanes: [
          makeLane("w0-a", 0, { is_leaf: true, requires_human_confirmation: true }),
          makeLane("w0-b", 1, { is_leaf: true, requires_human_confirmation: true }),
        ],
      },
      {
        wave_index: 1,
        is_serial_barrier: false,
        barrier_reason: null,
        lanes: [makeLane("w1-a", 0, { is_leaf: false })],
      },
      {
        wave_index: 2,
        is_serial_barrier: false,
        barrier_reason: null,
        lanes: [makeLane("w2-root", 0, { is_leaf: false })],
      },
    ],
    ["w2-root", "w1-a", "w0-a", "w0-b"],
    { entry_task_ids: ["w2-root"], leaf_task_ids: ["w0-a", "w0-b"] }
  );

  // Scenario 1: Wave 0 popped (2/2 done), Wave 1 active (running), Wave 2 queued
  const activeStack = buildExecutionStack({
    plan,
    tasks,
    edges,
    runId: "run-1",
    currentWave: 1,
    runStatus: "running",
    steps: [
      { id: "s1", run_id: "run-1", task_id: "w0-a", wave_index: 0, lane_index: 0, status: "done" },
      { id: "s2", run_id: "run-1", task_id: "w0-b", wave_index: 0, lane_index: 1, status: "done" },
      { id: "s3", run_id: "run-1", task_id: "w1-a", wave_index: 1, lane_index: 0, status: "running" },
    ],
  });

  assert.equal(activeStack.hasRuntime, true);
  assert.equal(activeStack.activeStepNumber, 2);
  assert.equal(activeStack.poppedFrameCount, 1);
  assert.equal(activeStack.frames[0].runtimeState, "popped");
  assert.equal(activeStack.frames[0].doneCount, 2);
  assert.equal(activeStack.frames[1].runtimeState, "active");
  assert.equal(activeStack.frames[2].runtimeState, "queued");

  // Scenario 2: Wave 1 waiting for human approval
  const approvalStack = buildExecutionStack({
    plan,
    tasks,
    edges,
    runId: "run-1",
    currentWave: 1,
    runStatus: "waiting_approval",
    steps: [
      { id: "s1", run_id: "run-1", task_id: "w0-a", wave_index: 0, lane_index: 0, status: "done" },
      { id: "s2", run_id: "run-1", task_id: "w0-b", wave_index: 0, lane_index: 1, status: "done" },
      {
        id: "s3",
        run_id: "run-1",
        task_id: "w1-a",
        wave_index: 1,
        lane_index: 0,
        status: "in_review",
      },
    ],
    approvals: [
      {
        id: "ap-1",
        workspace_id: "ws-1",
        run_id: "run-1",
        task_id: "w1-a",
        kind: "task_completion",
        title: "Review Mid",
        description: "",
        payload: {},
        status: "pending",
        created_at: "2026-11-30T10:05:00Z",
      },
    ],
  });

  assert.equal(approvalStack.frames[0].runtimeState, "popped");
  assert.equal(approvalStack.frames[1].runtimeState, "waiting_approval");
  assert.equal(approvalStack.frames[1].inReviewCount, 1);
  assert.equal(approvalStack.frames[1].pendingApprovalCount, 1);
  assert.equal(approvalStack.frames[1].lanes[0].hasPendingApproval, true);
  assert.equal(approvalStack.frames[2].runtimeState, "queued");

  // Scenario 3: Wave 1 failed -> Wave 0 remains popped, Wave 1 is failed, Wave 2 stays queued
  const failedStack = buildExecutionStack({
    plan,
    tasks,
    edges,
    runId: "run-1",
    currentWave: 1,
    runStatus: "failed",
    steps: [
      { id: "s1", run_id: "run-1", task_id: "w0-a", wave_index: 0, lane_index: 0, status: "done" },
      { id: "s2", run_id: "run-1", task_id: "w0-b", wave_index: 0, lane_index: 1, status: "done" },
      { id: "s3", run_id: "run-1", task_id: "w1-a", wave_index: 1, lane_index: 0, status: "failed" },
    ],
  });

  assert.equal(failedStack.frames[0].runtimeState, "popped");
  assert.equal(failedStack.frames[1].runtimeState, "failed");
  assert.equal(failedStack.frames[1].failedCount, 1);
  assert.equal(failedStack.frames[2].runtimeState, "queued");

  // Scenario 4: Completed run marks every wave popped
  const completedStack = buildExecutionStack({
    plan,
    tasks: tasks.map((t) => ({ ...t, status: "done" })),
    edges,
    runId: "run-1",
    currentWave: 2,
    runStatus: "completed",
  });
  assert.equal(completedStack.poppedFrameCount, 3);
  assert.ok(completedStack.frames.every((f) => f.runtimeState === "popped"));

  // Scenario 5: Pending run keeps waves queued even if tasks carry historical done status,
  // and ignores steps/approvals belonging to other runs
  const pendingStack = buildExecutionStack({
    plan,
    tasks: tasks.map((t) => ({ ...t, status: "done" })),
    edges,
    runId: "run-2",
    currentWave: 0,
    runStatus: "pending",
    steps: [
      { id: "s-other", run_id: "run-1", task_id: "w0-a", wave_index: 0, lane_index: 0, status: "failed" },
    ],
    approvals: [
      {
        id: "ap-other",
        workspace_id: "ws-1",
        run_id: "run-1",
        task_id: "w0-a",
        kind: "task_completion",
        title: "Old run approval",
        description: "",
        payload: {},
        status: "pending",
        created_at: "2026-11-30T09:00:00Z",
      },
    ],
  });
  assert.ok(pendingStack.frames.every((f) => f.runtimeState === "queued"));
  assert.equal(pendingStack.frames[0].pendingApprovalCount, 0);
});

test("buildExecutionStack: empty wave list degrades cleanly without errors", () => {
  const plan = makePlan([], [], { entry_task_ids: [], has_errors: true });
  const stack = buildExecutionStack({ plan, tasks: [], edges: [] });
  assert.equal(stack.totalSteps, 0);
  assert.equal(stack.totalTasks, 0);
  assert.deepEqual(stack.frames, []);
  assert.equal(stack.activeStepNumber, null);
  assert.equal(stack.poppedFrameCount, 0);
});

test("buildExecutionStack & formatBarrierReason: use readable titles for overly long and prefixed tasks", () => {
  const tasks = [
    makeTask(
      "t-root",
      "当前发起的任务和子任务标题过长且难读，需要复用原有的原生标题生成能力并同步到界面",
      { metadata: { conversation_generated_title: "原生标题精简与同步" } }
    ),
    makeTask("t-leaf", "[lokiro] Lokiro: 优化运行前弹窗", { parent_task_id: "t-root" }),
  ];
  const edges = [makeEdge("t-root", "t-leaf")];
  const plan = makePlan(
    [
      {
        wave_index: 0,
        is_serial_barrier: false,
        barrier_reason: null,
        lanes: [makeLane("t-leaf", 0, { is_leaf: true })],
      },
      {
        wave_index: 1,
        is_serial_barrier: true,
        barrier_reason: "write_scope overlap between 't-root' and [t-leaf]",
        lanes: [makeLane("t-root", 0, { is_leaf: false })],
      },
    ],
    ["t-root", "t-leaf"],
    { entry_task_ids: ["t-root"], leaf_task_ids: ["t-leaf"] }
  );

  const stack = buildExecutionStack({ plan, tasks, edges });
  assert.equal(stack.frames[0].lanes[0].title, "优化运行前弹窗");
  assert.equal(stack.frames[0].lanes[0].unlocks[0].title, "原生标题精简与同步");
  assert.equal(stack.frames[1].lanes[0].title, "原生标题精简与同步");
  assert.equal(stack.frames[1].lanes[0].dependsOn[0].title, "优化运行前弹窗");
  assert.equal(
    stack.frames[1].formattedBarrierReason,
    "write_scope overlap between 「原生标题精简与同步」 and [「优化运行前弹窗」]"
  );
  assert.equal(
    formatBarrierReason("blocked by 't-leaf'", new Map(tasks.map((t) => [t.id, t]))),
    "blocked by 「优化运行前弹窗」"
  );
});
