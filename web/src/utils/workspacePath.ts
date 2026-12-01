/**
 * Cross-platform working path normalization, canonical comparison keys,
 * and workspace lookup utilities matching Lokiro's backend rules.
 *
 * Core invariant:
 *   Workspace = normalized working path (`root_path`), so tasks created for
 *   equivalent path spellings (e.g. `D:\Repo\App\`, `d:/repo/app`, `\\?\D:\Repo\App`)
 *   always map to the exact same Workspace.
 */

export function normalizeWorkingPath(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return "";

  let s = trimmed.replace(/\\/g, "/");
  let isUnc = false;

  if (s.startsWith("//?/")) {
    const rest = s.slice(4);
    if (rest.length >= 4 && rest.slice(0, 3).toLowerCase() === "unc" && rest[3] === "/") {
      isUnc = true;
      s = rest.slice(4);
    } else {
      s = rest;
    }
  } else if (s.startsWith("//") && !s.startsWith("///")) {
    isUnc = true;
    s = s.slice(2);
  }

  type RootKind =
    | { kind: "unc" }
    | { kind: "posix" }
    | { kind: "drive_rooted"; drive: string }
    | { kind: "drive_relative"; drive: string }
    | { kind: "relative" };

  let root: RootKind;
  let remainder: string;

  if (isUnc) {
    root = { kind: "unc" };
    remainder = s.replace(/^\/+/, "");
  } else if (s.startsWith("/")) {
    root = { kind: "posix" };
    remainder = s.replace(/^\/+/, "");
  } else if (/^[A-Za-z]:/.test(s)) {
    const drive = s[0].toUpperCase();
    if (s.length === 2) {
      root = { kind: "drive_rooted", drive };
      remainder = "";
    } else if (s[2] === "/") {
      root = { kind: "drive_rooted", drive };
      remainder = s.slice(3).replace(/^\/+/, "");
    } else {
      root = { kind: "drive_relative", drive };
      remainder = s.slice(2);
    }
  } else {
    root = { kind: "relative" };
    remainder = s;
  }

  const segments: string[] = [];
  for (const seg of remainder.split("/")) {
    if (!seg || seg === ".") continue;
    if (seg === "..") {
      if (root.kind === "relative" || root.kind === "drive_relative") {
        if (segments.length > 0 && segments[segments.length - 1] !== "..") {
          segments.pop();
        } else {
          segments.push("..");
        }
      } else if (root.kind === "unc") {
        if (segments.length > 2) {
          segments.pop();
        }
      } else {
        segments.pop();
      }
    } else {
      segments.push(seg);
    }
  }

  switch (root.kind) {
    case "unc":
      return `//${segments.join("/")}`;
    case "posix":
      return segments.length === 0 ? "/" : `/${segments.join("/")}`;
    case "drive_rooted":
      return segments.length === 0 ? `${root.drive}:/` : `${root.drive}:/${segments.join("/")}`;
    case "drive_relative":
      return segments.length === 0 ? `${root.drive}:` : `${root.drive}:${segments.join("/")}`;
    case "relative":
      return segments.length === 0 ? "." : segments.join("/");
  }
}

function isWindowsCaseInsensitivePath(normalized: string): boolean {
  return normalized.startsWith("//") || /^[A-Za-z]:/.test(normalized);
}

/**
 * Canonical comparison key for workspace grouping.
 * Case-insensitive for Windows drive & UNC paths; case-sensitive for POSIX paths.
 */
export function workingPathKey(raw: string): string {
  const normalized = normalizeWorkingPath(raw);
  return isWindowsCaseInsensitivePath(normalized) ? normalized.toLowerCase() : normalized;
}

/**
 * Derives a default workspace display name from a working path's directory basename.
 */
export function deriveWorkspaceNameFromPath(raw: string): string {
  const norm = normalizeWorkingPath(raw);
  if (!norm || norm === "/" || norm === "." || norm === "..") {
    return "workspace";
  }

  const trimmed = norm.replace(/\/+$/, "");
  if (/^[A-Za-z]:$/.test(trimmed)) {
    return trimmed[0].toUpperCase();
  }

  const parts = trimmed.split("/").filter((seg) => seg && seg !== "." && seg !== "..");
  const candidate = parts.length > 0 ? parts[parts.length - 1] : "";
  if (!candidate) return "workspace";
  if (/^[A-Za-z]:$/.test(candidate)) return candidate[0].toUpperCase();
  return candidate;
}

/**
 * Finds an existing workspace whose normalized `root_path` matches `rawPath`.
 */
export function findWorkspaceByWorkingPath<T extends { root_path: string }>(
  workspaces: readonly T[],
  rawPath: string
): T | undefined {
  const key = workingPathKey(rawPath);
  if (!key) return undefined;
  return workspaces.find((ws) => workingPathKey(ws.root_path) === key);
}
