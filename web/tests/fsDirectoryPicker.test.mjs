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
  buildPathBreadcrumbs,
  filterDirectoryEntries,
  resolvePickDirectoryResponse,
  resolvePickDirectoryError,
} = await import("../src/utils/fsPicker.ts");

test("buildPathBreadcrumbs parses Windows drives, extended prefixes, UNC shares, and POSIX paths", () => {
  // Windows drive root & nested path
  assert.deepEqual(buildPathBreadcrumbs("d:\\"), [{ label: "D:/", path: "D:/" }]);
  assert.deepEqual(buildPathBreadcrumbs("d:\\Users\\Desktop\\coding_space\\lokiro\\"), [
    { label: "D:/", path: "D:/" },
    { label: "Users", path: "D:/Users" },
    { label: "Desktop", path: "D:/Users/Desktop" },
    { label: "coding_space", path: "D:/Users/Desktop/coding_space" },
    { label: "lokiro", path: "D:/Users/Desktop/coding_space/lokiro" },
  ]);

  // Windows extended prefix \\?\
  assert.deepEqual(buildPathBreadcrumbs("\\\\?\\c:\\Projects\\My App"), [
    { label: "C:/", path: "C:/" },
    { label: "Projects", path: "C:/Projects" },
    { label: "My App", path: "C:/Projects/My App" },
  ]);

  // UNC share paths
  assert.deepEqual(buildPathBreadcrumbs("\\\\fileserver\\share\\team\\repo\\"), [
    { label: "//fileserver/share", path: "//fileserver/share" },
    { label: "team", path: "//fileserver/share/team" },
    { label: "repo", path: "//fileserver/share/team/repo" },
  ]);
  assert.deepEqual(buildPathBreadcrumbs("//fileserver/share"), [
    { label: "//fileserver/share", path: "//fileserver/share" },
  ]);

  // POSIX paths
  assert.deepEqual(buildPathBreadcrumbs("/"), [{ label: "/", path: "/" }]);
  assert.deepEqual(buildPathBreadcrumbs("/home/dev/lokiro/"), [
    { label: "/", path: "/" },
    { label: "home", path: "/home" },
    { label: "dev", path: "/home/dev" },
    { label: "lokiro", path: "/home/dev/lokiro" },
  ]);

  // Empty / whitespace
  assert.deepEqual(buildPathBreadcrumbs("   "), []);
});

test("filterDirectoryEntries performs case-insensitive filtering by name and path", () => {
  const entries = [
    { name: "Alpha", path: "D:/repos/Alpha", is_git_repo: false, is_hidden: false },
    { name: "beluga-claw", path: "D:/repos/beluga-claw", is_git_repo: true, is_hidden: false },
    { name: ".hidden-work", path: "D:/repos/.hidden-work", is_git_repo: false, is_hidden: true },
  ];

  assert.equal(filterDirectoryEntries(entries, "").length, 3);
  assert.equal(filterDirectoryEntries(entries, "   ").length, 3);

  const byName = filterDirectoryEntries(entries, "BELUGA");
  assert.deepEqual(byName.map((e) => e.name), ["beluga-claw"]);
  assert.equal(byName[0].is_git_repo, true);

  const byHidden = filterDirectoryEntries(entries, "hidden");
  assert.deepEqual(byHidden.map((e) => e.name), [".hidden-work"]);
  assert.equal(byHidden[0].is_hidden, true);

  assert.deepEqual(filterDirectoryEntries(entries, "nonexistent-xyz"), []);
});

test("resolvePickDirectoryResponse and resolvePickDirectoryError handle selection, cancel, and browser fallback", () => {
  // Selected path is normalized
  assert.deepEqual(
    resolvePickDirectoryResponse({
      supported: true,
      cancelled: false,
      path: "d:\\Users\\Desktop\\my repo\\",
      message: null,
    }),
    { action: "selected", path: "D:/Users/Desktop/my repo" }
  );

  // Explicit user cancellation stays silent
  assert.deepEqual(
    resolvePickDirectoryResponse({
      supported: true,
      cancelled: true,
      path: null,
      message: null,
    }),
    { action: "cancelled" }
  );

  // Empty path when supported also treats as cancelled
  assert.deepEqual(
    resolvePickDirectoryResponse({
      supported: true,
      cancelled: false,
      path: "   ",
      message: null,
    }),
    { action: "cancelled" }
  );

  // Unsupported native picker falls back to embedded browser with reason
  assert.deepEqual(
    resolvePickDirectoryResponse({
      supported: false,
      cancelled: false,
      path: null,
      message: "Native directory picker is disabled by LOKIRO_DISABLE_NATIVE_PICKER",
    }),
    {
      action: "fallback_browser",
      reason: "Native directory picker is disabled by LOKIRO_DISABLE_NATIVE_PICKER",
    }
  );

  // Network/API errors fall back cleanly to embedded browser
  assert.deepEqual(resolvePickDirectoryError(new Error("Request timed out")), {
    action: "fallback_browser",
    reason: "Request timed out",
  });
  assert.deepEqual(resolvePickDirectoryError("503 Service Unavailable"), {
    action: "fallback_browser",
    reason: "503 Service Unavailable",
  });
  assert.deepEqual(resolvePickDirectoryError(null), {
    action: "fallback_browser",
  });
});
