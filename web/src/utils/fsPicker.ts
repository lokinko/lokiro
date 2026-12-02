import type { FsDirectoryEntry, PickDirectoryResponse } from "../types";
import { normalizeWorkingPath } from "./workspacePath";

export interface PathBreadcrumbSegment {
  label: string;
  path: string;
}

export type PickDirectoryOutcome =
  | { action: "selected"; path: string }
  | { action: "cancelled" }
  | { action: "fallback_browser"; reason?: string };

/**
 * Splits a normalized Windows drive, UNC, POSIX, or relative path into clickable
 * breadcrumb segments with cumulative canonical paths.
 */
export function buildPathBreadcrumbs(rawPath: string): PathBreadcrumbSegment[] {
  const normalized = normalizeWorkingPath(rawPath);
  if (!normalized) return [];

  // Windows drive-rooted path: `C:/` or `C:/Users/dev/repo`
  if (/^[A-Za-z]:\//.test(normalized)) {
    const driveRoot = `${normalized[0].toUpperCase()}:/`;
    const rest = normalized.slice(3);
    const segments: PathBreadcrumbSegment[] = [{ label: driveRoot, path: driveRoot }];
    if (!rest) return segments;

    let acc = driveRoot;
    for (const part of rest.split("/").filter(Boolean)) {
      acc = acc.endsWith("/") ? `${acc}${part}` : `${acc}/${part}`;
      segments.push({ label: part, path: acc });
    }
    return segments;
  }

  // UNC path: `//server/share/sub/dir`
  if (normalized.startsWith("//")) {
    const parts = normalized.slice(2).split("/").filter(Boolean);
    if (parts.length === 0) return [];
    if (parts.length === 1) {
      const serverRoot = `//${parts[0]}`;
      return [{ label: serverRoot, path: serverRoot }];
    }
    const shareRoot = `//${parts[0]}/${parts[1]}`;
    const segments: PathBreadcrumbSegment[] = [{ label: shareRoot, path: shareRoot }];
    let acc = shareRoot;
    for (const part of parts.slice(2)) {
      acc = `${acc}/${part}`;
      segments.push({ label: part, path: acc });
    }
    return segments;
  }

  // POSIX path: `/` or `/home/dev/project`
  if (normalized.startsWith("/")) {
    const segments: PathBreadcrumbSegment[] = [{ label: "/", path: "/" }];
    const rest = normalized.slice(1);
    if (!rest) return segments;

    let acc = "";
    for (const part of rest.split("/").filter(Boolean)) {
      acc = `${acc}/${part}`;
      segments.push({ label: part, path: acc });
    }
    return segments;
  }

  // Fallback relative path
  if (normalized === ".") {
    return [{ label: ".", path: "." }];
  }
  const parts = normalized.split("/").filter(Boolean);
  const segments: PathBreadcrumbSegment[] = [];
  let acc = "";
  for (const part of parts) {
    acc = acc ? `${acc}/${part}` : part;
    segments.push({ label: part, path: acc });
  }
  return segments;
}

/**
 * Client-side case-insensitive filter over directory entries by folder name or path.
 */
export function filterDirectoryEntries(
  entries: readonly FsDirectoryEntry[],
  query: string
): FsDirectoryEntry[] {
  const q = query.trim().toLowerCase();
  if (!q) return [...entries];
  return entries.filter(
    (entry) => entry.name.toLowerCase().includes(q) || entry.path.toLowerCase().includes(q)
  );
}

/**
 * Interprets a `POST /api/v1/fs/pick-directory` response into a UI action:
 * - `selected`: user chose a directory (path normalized)
 * - `cancelled`: user dismissed the native dialog silently
 * - `fallback_browser`: native picker unavailable or errored -> open embedded directory browser
 */
export function resolvePickDirectoryResponse(
  response: PickDirectoryResponse
): PickDirectoryOutcome {
  if (!response.supported) {
    return {
      action: "fallback_browser",
      reason: response.message?.trim() || undefined,
    };
  }
  if (response.cancelled) {
    return { action: "cancelled" };
  }
  const normalized = response.path ? normalizeWorkingPath(response.path) : "";
  if (normalized) {
    return { action: "selected", path: normalized };
  }
  return { action: "cancelled" };
}

/**
 * Interprets any thrown error from `pickDirectory` (network error, timeout, 404 on old server)
 * as a clean fallback into the embedded directory browser.
 */
export function resolvePickDirectoryError(err: unknown): PickDirectoryOutcome {
  if (err instanceof Error) {
    return { action: "fallback_browser", reason: err.message.trim() || undefined };
  }
  if (typeof err === "string" && err.trim()) {
    return { action: "fallback_browser", reason: err.trim() };
  }
  return { action: "fallback_browser" };
}
