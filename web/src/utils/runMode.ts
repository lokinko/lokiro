import type { RunMode } from "../types";

export const TURBO_REVIEWER_PREFIX = "turbo_reviewer:";

export function normalizeRunMode(raw?: unknown): RunMode {
  return raw === "turbo" ? "turbo" : "default";
}

export function isTurboReviewer(decidedBy?: string | null): boolean {
  return typeof decidedBy === "string" && decidedBy.startsWith(TURBO_REVIEWER_PREFIX);
}

export function parseTurboReviewerLabel(decidedBy?: string | null): string | null {
  if (!isTurboReviewer(decidedBy)) return null;
  const label = decidedBy!.slice(TURBO_REVIEWER_PREFIX.length).trim();
  return label || "ai";
}
