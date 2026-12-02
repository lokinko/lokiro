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
  ANTIGRAVITY_STANDALONE_PROJECT_ID, isCodexProjectId, isStandaloneAntigravityProjectId, normalizeAntigravityProjectPath, antigravityProjectPathMatches, deriveWorkspaceAntigravityBinding,
} = await import("../src/utils/workspacePath.ts");

test("normalizeAntigravityProjectPath decodes file:/// URIs, percent-encoding, Windows drives, and UNC paths", () => {
  assert.equal(
    normalizeAntigravityProjectPath("file:///D:/Users/Desktop/home/code/coding_space/"), "D:/Users/Desktop/home/code/coding_space"
  );
  assert.equal(
    normalizeAntigravityProjectPath("file:///d%3A/Users/Desktop/home/code/coding_space"), "D:/Users/Desktop/home/code/coding_space"
  );
  assert.equal(
    normalizeAntigravityProjectPath("file://localhost/D:/Users/My%20Project/"), "D:/Users/My Project"
  );
  assert.equal(
    normalizeAntigravityProjectPath("file:///home/dev/beluga-claw/"),
    "/home/dev/beluga-claw"
  );
  assert.equal(
    normalizeAntigravityProjectPath("file://fileserver/share/repo/"),
    "//fileserver/share/repo"
  );
  assert.equal(normalizeAntigravityProjectPath("\\\\?\\d:\\Users\\Desktop\\home\\code\\coding_space\\"), "D:/Users/Desktop/home/code/coding_space");
});

test("antigravityProjectPathMatches enforces strict parent/child path isolation", () => {
  const belugaRoot = "D:\\Users\\Desktop\\home\\code\\coding_space";
  const lokiroRoot = "D:\\Users\\Desktop\\home\\code\\coding_space\\lokiro";

  // Same directory under different encodings/casing matches
  assert.equal(
    antigravityProjectPathMatches(
      belugaRoot, "file:///d%3A/Users/Desktop/home/code/coding_space/"
    ),
    true
  );

  // Parent directory (beluga-claw) vs child directory (lokiro) MUST NOT match!
  assert.equal(antigravityProjectPathMatches(belugaRoot, lokiroRoot), false);
  assert.equal(
    antigravityProjectPathMatches(lokiroRoot, "file:///D:/Users/Desktop/home/code/coding_space"), false
  );
});

test("deriveWorkspaceAntigravityBinding accurately derives bound, host_matched, mismatch, and unbound states", () => {
  const hostRoot = "D:\\Users\\Desktop\\home\\code\\coding_space\\lokiro";
  const hostProjectId = "proj-lokiro";
  const projects = [
    { id: "proj-lokiro", name: "lokiro", workspace_paths: ["D:/Users/Desktop/home/code/coding_space/lokiro"] },
    {
      id: "proj-beluga", name: "beluga-claw", workspace_paths: ["file:///d%3A/Users/Desktop/home/code/coding_space/"],
    },
  ];

  // 1. host_matched: lokiro workspace (including legacy "." relative root) matches host session
  const hostMatched = deriveWorkspaceAntigravityBinding({ name: "lokiro", root_path: "d:/users/desktop/home/code/coding_space/lokiro/", antigravity_project_id: null }, projects, hostProjectId, hostRoot);
  assert.equal(hostMatched.status, "host_matched");
  assert.equal(hostMatched.matchedProject?.id, "proj-lokiro");
  assert.equal(hostMatched.warningEn, null);

  const dotHostMatched = deriveWorkspaceAntigravityBinding({ name: "lokiro-workspace", root_path: ".", antigravity_project_id: null }, projects, hostProjectId, hostRoot);
  assert.equal(dotHostMatched.status, "host_matched");

  // 2. mismatch: beluga-claw (parent dir) differs from host lokiro (child dir) and is unbound!
  const mismatch = deriveWorkspaceAntigravityBinding({ name: "beluga-claw", root_path: "D:\\Users\\Desktop\\home\\code\\coding_space", antigravity_project_id: null }, projects, hostProjectId, hostRoot);
  assert.equal(mismatch.status, "mismatch");
  assert.equal(mismatch.matchedProject?.id, "proj-beluga");
  assert.ok(mismatch.warningZh && mismatch.warningZh.includes("beluga-claw"));
  assert.ok(mismatch.warningEn && mismatch.warningEn.includes("beluga-claw"));

  // 3. bound: beluga-claw explicitly bound to proj-beluga
  const bound = deriveWorkspaceAntigravityBinding({ name: "beluga-claw", root_path: "D:\\Users\\Desktop\\home\\code\\coding_space", antigravity_project_id: "proj-beluga" }, projects, hostProjectId, hostRoot);
  assert.equal(bound.status, "bound");
  assert.equal(bound.boundProjectId, "proj-beluga");
  assert.equal(bound.warningEn, null);

  // 3b. mismatch when explicitly bound to wrong project (e.g., accidentally bound to host lokiro project)
  const wrongBound = deriveWorkspaceAntigravityBinding({ name: "beluga-claw", root_path: "D:\\Users\\Desktop\\home\\code\\coding_space", antigravity_project_id: "proj-lokiro" }, projects, hostProjectId, hostRoot);
  assert.equal(wrongBound.status, "mismatch");
  assert.equal(wrongBound.matchedProject?.id, "proj-beluga");

  // 4. unbound: no bound project and no host Antigravity project active
  const unbound = deriveWorkspaceAntigravityBinding({ name: "beluga-claw", root_path: "D:\\Users\\Desktop\\home\\code\\coding_space", antigravity_project_id: null }, [], null, null);
  assert.equal(unbound.status, "unbound");
  assert.equal(unbound.matchedProject, null);

  // 5. standalone outside-of-project binding treats custom workspace as cleanly bound (including aliases/casing)
  assert.equal(isStandaloneAntigravityProjectId("outside-of-project"), true);
  assert.equal(isStandaloneAntigravityProjectId("OUTSIDE-OF-PROJECT"), true);
  assert.equal(isStandaloneAntigravityProjectId("standalone"), true);
  assert.equal(isStandaloneAntigravityProjectId("Standalone"), true);
  assert.equal(isStandaloneAntigravityProjectId("proj-beluga"), false);
  const standaloneBound = deriveWorkspaceAntigravityBinding({ name: "beluga-claw", root_path: "D:\\Users\\Desktop\\home\\code\\coding_space\\beluga-claw", antigravity_project_id: ANTIGRAVITY_STANDALONE_PROJECT_ID }, projects, hostProjectId, hostRoot);
  assert.equal(standaloneBound.status, "bound");
  assert.equal(standaloneBound.warningEn, null);
  assert.equal(standaloneBound.warningZh, null);
  const standaloneAliasBound = deriveWorkspaceAntigravityBinding({ name: "beluga-claw", root_path: "D:\\Users\\Desktop\\home\\code\\coding_space\\beluga-claw", antigravity_project_id: "Standalone" }, projects, hostProjectId, hostRoot);
  assert.equal(standaloneAliasBound.status, "bound");
  assert.equal(standaloneAliasBound.warningEn, null);

  // 6. non-host workspace bound to a different non-host LS project detects mismatch and suggests matching project
  const extraProjects = [
    ...projects,
    { id: "proj-gamma", name: "gamma", workspace_paths: ["D:/repos/gamma"] },
  ];
  const nonHostConflict = deriveWorkspaceAntigravityBinding(
    { name: "gamma", root_path: "D:\\repos\\gamma", antigravity_project_id: "proj-beluga" },
    extraProjects,
    hostProjectId,
    hostRoot
  );
  assert.equal(nonHostConflict.status, "mismatch");
  assert.equal(nonHostConflict.matchedProject?.id, "proj-gamma");

  // 7. Codex project ID detection, dual-provider priority (Antigravity preferred), Codex fallback & binding
  assert.equal(isCodexProjectId("codex:e70dfc1e-aceb-4e73-bef7-2ea6c2c4620a"), true);
  assert.equal(isCodexProjectId("CODEX:path:D:/repos/mario"), true);
  assert.equal(isCodexProjectId("codex:"), false);
  assert.equal(isCodexProjectId("proj-lokiro"), false);

  const multiProjects = [
    ...projects,
    { id: "proj-mario-ag", name: "mario", workspace_paths: ["D:/repos/mario"], provider: "antigravity" },
    { id: "codex:mario-1", name: "mario", workspace_paths: ["D:/repos/mario"], provider: "codex" },
    { id: "codex:dsh-1", name: "dsh-knowledge-base", workspace_paths: ["D:/repos/dsh-knowledge-base"], provider: "codex" },
    { id: "codex:remote:r1", name: "starcli-research", workspace_paths: ["/home/research"], provider: "codex", remote_host: "starcli-lokinko" },
  ];

  // Dual match prefers Antigravity as primary matchedProject while listing both in matchedProjects
  const dualUnbound = deriveWorkspaceAntigravityBinding(
    { name: "mario", root_path: "D:\\repos\\mario", antigravity_project_id: null },
    multiProjects,
    hostProjectId,
    hostRoot
  );
  assert.equal(dualUnbound.matchedProject?.id, "proj-mario-ag");
  assert.equal(dualUnbound.matchedProjects.length, 2);

  // Codex-only match
  const codexOnly = deriveWorkspaceAntigravityBinding(
    { name: "dsh", root_path: "D:\\repos\\dsh-knowledge-base", antigravity_project_id: null },
    multiProjects,
    hostProjectId,
    hostRoot
  );
  assert.equal(codexOnly.matchedProject?.id, "codex:dsh-1");

  // Explicit Codex local binding
  const codexBound = deriveWorkspaceAntigravityBinding(
    { name: "dsh", root_path: "D:\\repos\\dsh-knowledge-base", antigravity_project_id: "codex:dsh-1" },
    multiProjects,
    hostProjectId,
    hostRoot
  );
  assert.equal(codexBound.status, "bound");
  assert.ok(codexBound.labelEn.includes("Codex"));
  assert.equal(codexBound.warningEn, null);

  // Explicit Codex remote binding does not false-flag path mismatch against local path
  const codexRemoteBound = deriveWorkspaceAntigravityBinding(
    { name: "research", root_path: "D:\\repos\\research", antigravity_project_id: "codex:remote:r1" },
    multiProjects,
    hostProjectId,
    hostRoot
  );
  assert.equal(codexRemoteBound.status, "bound");
  assert.equal(codexRemoteBound.warningEn, null);
});
