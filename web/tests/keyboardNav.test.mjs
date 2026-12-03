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
      if (fs.existsSync(candidate)) {
        return { url: pathToFileURL(candidate).href, shortCircuit: true };
      }
    }
    return nextResolve(specifier, context);
  },
});

const {
  CONSOLE_TABS,
  filterAndGroupCommandItems,
  isEditableElement,
  isValidConsoleTab,
  normalizeConsoleTab,
  parseNavigationParamsFromSearch,
  resolveTabForDigitShortcut,
  scoreFuzzyMatch,
} = await import("../src/utils/keyboardNav.ts");

const {
  TAB_QUERY_PARAM,
  TASK_QUERY_PARAM,
  buildConsoleUrl,
  readTabFromSearch,
  readTaskIdFromSearch,
} = await import("../src/state/workspaceSync.ts");

test("isEditableElement detects input, textarea, select, and contenteditable controls while ignoring non-editable nodes", () => {
  assert.equal(isEditableElement(null), false);
  assert.equal(isEditableElement(undefined), false);
  assert.equal(isEditableElement({ tagName: "DIV" }), false);
  assert.equal(isEditableElement({ tagName: "BUTTON" }), false);
  assert.equal(isEditableElement({ tagName: "A" }), false);

  assert.equal(isEditableElement({ tagName: "INPUT" }), true);
  assert.equal(isEditableElement({ tagName: "textarea" }), true);
  assert.equal(isEditableElement({ tagName: "SELECT" }), true);
  assert.equal(isEditableElement({ tagName: "DIV", isContentEditable: true }), true);
  assert.equal(
    isEditableElement({
      tagName: "DIV",
      getAttribute: (name) => (name === "contenteditable" ? "" : null),
    }),
    true
  );
  assert.equal(
    isEditableElement({
      tagName: "DIV",
      getAttribute: (name) => (name === "contenteditable" ? "plaintext-only" : null),
    }),
    true
  );
  assert.equal(
    isEditableElement({
      tagName: "SPAN",
      closest: (selector) => (selector.includes("textbox") ? { tagName: "DIV" } : null),
    }),
    true
  );
});

test("ConsoleTab validation, Alt+1..8 mapping, and URL tab/task query param parsing", () => {
  assert.equal(CONSOLE_TABS.length, 8);
  assert.equal(isValidConsoleTab("board"), true);
  assert.equal(isValidConsoleTab("approvals"), true);
  assert.equal(isValidConsoleTab("unknown_tab"), false);

  assert.equal(normalizeConsoleTab("  SESSIONS  "), "sessions");
  assert.equal(normalizeConsoleTab("Replay"), "replay");
  assert.equal(normalizeConsoleTab("invalid"), null);
  assert.equal(normalizeConsoleTab(""), null);
  assert.equal(normalizeConsoleTab(null), null);

  assert.equal(resolveTabForDigitShortcut(1), "board");
  assert.equal(resolveTabForDigitShortcut(2), "sessions");
  assert.equal(resolveTabForDigitShortcut(4), "approvals");
  assert.equal(resolveTabForDigitShortcut(8), "replay");
  assert.equal(resolveTabForDigitShortcut(0), null);
  assert.equal(resolveTabForDigitShortcut(9), null);
  assert.equal(resolveTabForDigitShortcut(1.5), null);

  assert.deepEqual(
    parseNavigationParamsFromSearch("?workspace=ws-1&tab=APPROVALS&task=task-42"),
    { tab: "approvals", taskId: "task-42" }
  );
  assert.deepEqual(
    parseNavigationParamsFromSearch("?tab=bogus&task=%20%20"),
    { tab: null, taskId: null }
  );
  assert.deepEqual(parseNavigationParamsFromSearch(""), { tab: null, taskId: null });
});

test("workspaceSync URL deep-link helpers read and build workspace/tab/task params while preserving other params and hash", () => {
  assert.equal(TAB_QUERY_PARAM, "tab");
  assert.equal(TASK_QUERY_PARAM, "task");

  assert.equal(readTabFromSearch("?workspace=ws-1&tab=discussions&task=t-9"), "discussions");
  assert.equal(readTabFromSearch("?tab=nope"), null);
  assert.equal(readTaskIdFromSearch("?workspace=ws-1&tab=board&task=t-9"), "t-9");
  assert.equal(readTaskIdFromSearch("?workspace=ws-1&task="), null);

  // Setting tab and task preserves workspace, extra query params, and hash
  assert.equal(
    buildConsoleUrl("http://127.0.0.1:7420/?workspace=ws-1&foo=bar#anchor", {
      tab: "sessions",
      taskId: "task-abc",
    }),
    "/?workspace=ws-1&foo=bar&tab=sessions&task=task-abc#anchor"
  );

  // Clearing taskId removes only ?task while keeping ?workspace and ?tab intact
  assert.equal(
    buildConsoleUrl("http://127.0.0.1:7420/?workspace=ws-1&tab=board&task=task-abc", {
      taskId: null,
    }),
    "/?workspace=ws-1&tab=board"
  );

  // Updating tab leaves taskId intact when taskId is omitted
  assert.equal(
    buildConsoleUrl("http://127.0.0.1:7420/?workspace=ws-1&tab=board&task=task-abc", {
      tab: "approvals",
    }),
    "/?workspace=ws-1&tab=approvals&task=task-abc"
  );
});

test("scoreFuzzyMatch ranks exact > prefix > word boundary > substring > subsequence and rejects non-matches", () => {
  const exact = scoreFuzzyMatch("approvals", "Approvals");
  const prefix = scoreFuzzyMatch("approv", "Approvals Queue");
  const boundary = scoreFuzzyMatch("queue", "Approvals Queue");
  const substring = scoreFuzzyMatch("rova", "Approvals Queue");
  const subsequence = scoreFuzzyMatch("apq", "Approvals Queue");
  const miss = scoreFuzzyMatch("xyz", "Approvals Queue");

  assert.ok(exact > prefix, `expected exact (${exact}) > prefix (${prefix})`);
  assert.ok(prefix > boundary, `expected prefix (${prefix}) > boundary (${boundary})`);
  assert.ok(boundary > substring, `expected boundary (${boundary}) > substring (${substring})`);
  assert.ok(substring > subsequence, `expected substring (${substring}) > subsequence (${subsequence})`);
  assert.ok(subsequence > 0, `expected subsequence (${subsequence}) > 0`);
  assert.equal(miss, 0);

  // CJK matching works smoothly
  assert.ok(scoreFuzzyMatch("审批", "审批队列") > 0);
  assert.ok(scoreFuzzyMatch("会话流", "增强快捷导航与审批会话流转") > 0);
});

test("filterAndGroupCommandItems supports multi-token fuzzy search, grouped ordering, and per-category limits", () => {
  const catalog = [
    { id: "task:1", category: "task", title: "增强快捷导航与审批会话流转", subtitle: "in_review · #0cdbee63", keywords: ["palette", "approvals"], priority: 20 },
    { id: "task:2", category: "task", title: "优化任务树与表单编辑交互", subtitle: "ready · #4f3b32db", keywords: ["tree", "drawer"], priority: 10 },
    { id: "ws:1", category: "workspace", title: "lokiro-workspace", subtitle: "…/coding_space/lokiro", priority: 15 },
    { id: "tab:approvals", category: "tab", title: "审批", subtitle: "Approvals queue", keywords: ["approvals", "review"], priority: 8 },
    { id: "tab:board", category: "tab", title: "任务板", subtitle: "Board view", keywords: ["board", "dag"], priority: 9 },
    { id: "action:theme", category: "action", title: "切换为浅色主题", subtitle: "Switch to Light Theme", keywords: ["theme", "light"], priority: 5 },
  ];

  // Empty query respects categoryOrder and maxPerCategory
  const browse = filterAndGroupCommandItems(catalog, "", {
    categoryOrder: ["tab", "task", "workspace", "action"],
    maxPerCategory: { task: 1 },
  });
  assert.deepEqual(
    browse.map((g) => g.category),
    ["tab", "task", "workspace", "action"]
  );
  assert.equal(browse.find((g) => g.category === "task").items.length, 1);
  assert.equal(browse.find((g) => g.category === "task").items[0].id, "task:1");

  // Multi-token search matches across title + subtitle/keywords
  const multi = filterAndGroupCommandItems(catalog, "审批 0cdbee");
  assert.equal(multi.length, 1);
  assert.equal(multi[0].category, "task");
  assert.equal(multi[0].items[0].id, "task:1");

  // Single token matching multiple categories preserves category grouping and drops empty groups
  const approvalsSearch = filterAndGroupCommandItems(catalog, "approvals");
  assert.deepEqual(
    approvalsSearch.map((g) => g.category),
    ["task", "tab"]
  );

  // Unmatched query returns empty array
  assert.deepEqual(filterAndGroupCommandItems(catalog, "nonexistent-xyz-token"), []);
});
