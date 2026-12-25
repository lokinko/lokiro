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

function appendBreadcrumbParts(
  segments: PathBreadcrumbSegment[],
  startAcc: string,
  parts: string[]
): PathBreadcrumbSegment[] {
  let acc = startAcc;
  for (const part of parts) {
    acc = acc ? (acc.endsWith("/") ? `${acc}${part}` : `${acc}/${part}`) : part;
    segments.push({ label: part, path: acc });
  }
  return segments;
}

export function buildPathBreadcrumbs(rawPath: string): PathBreadcrumbSegment[] {
  const norm = normalizeWorkingPath(rawPath);
  if (!norm) return [];

  if (/^[A-Za-z]:\//.test(norm)) {
    const root = `${norm[0].toUpperCase()}:/`;
    return appendBreadcrumbParts([{ label: root, path: root }], root, norm.slice(3).split("/").filter(Boolean));
  }
  if (norm.startsWith("//")) {
    const parts = norm.slice(2).split("/").filter(Boolean);
    if (parts.length === 0) return [];
    const root = parts.length === 1 ? `//${parts[0]}` : `//${parts[0]}/${parts[1]}`;
    return appendBreadcrumbParts([{ label: root, path: root }], root, parts.slice(2));
  }
  if (norm.startsWith("/")) {
    return appendBreadcrumbParts([{ label: "/", path: "/" }], "/", norm.slice(1).split("/").filter(Boolean));
  }
  if (norm === ".") return [{ label: ".", path: "." }];
  return appendBreadcrumbParts([], "", norm.split("/").filter(Boolean));
}

export function filterDirectoryEntries(entries: readonly FsDirectoryEntry[], query: string): FsDirectoryEntry[] {
  const q = query.trim().toLowerCase();
  if (!q) return [...entries];
  return entries.filter((e) => e.name.toLowerCase().includes(q) || e.path.toLowerCase().includes(q));
}

export function resolvePickDirectoryResponse(response: PickDirectoryResponse): PickDirectoryOutcome {
  if (!response.supported) return { action: "fallback_browser", reason: response.message?.trim() || undefined };
  if (response.cancelled) return { action: "cancelled" };
  const normalized = response.path ? normalizeWorkingPath(response.path) : "";
  return normalized ? { action: "selected", path: normalized } : { action: "cancelled" };
}

export function resolvePickDirectoryError(err: unknown): PickDirectoryOutcome {
  const reason = err instanceof Error ? err.message.trim() : typeof err === "string" ? err.trim() : "";
  return reason ? { action: "fallback_browser", reason } : { action: "fallback_browser" };
}
