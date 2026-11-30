import { getCurrentLocale } from "../i18n";

export interface DiffLine {
  kind: "context" | "added" | "removed";
  oldLine?: number;
  newLine?: number;
  text: string;
}

/**
 * Computes a clean Myers/LCS-based line diff between two text snapshots.
 */
export function computeLineDiff(before: string, after: string): DiffLine[] {
  const a = before.split(/\r?\n/);
  const b = after.split(/\r?\n/);

  const m = a.length;
  const n = b.length;

  // Guard against huge documents in browser UI
  if (m * n > 250_000) {
    const fallback: DiffLine[] = [];
    for (let i = 0; i < m; i++) {
      fallback.push({ kind: "removed", oldLine: i + 1, text: a[i] });
    }
    for (let j = 0; j < n; j++) {
      fallback.push({ kind: "added", newLine: j + 1, text: b[j] });
    }
    return fallback;
  }

  const dp: number[][] = Array.from({ length: m + 1 }, () =>
    new Array<number>(n + 1).fill(0)
  );

  for (let i = m - 1; i >= 0; i--) {
    for (let j = n - 1; j >= 0; j--) {
      if (a[i] === b[j]) {
        dp[i][j] = 1 + dp[i + 1][j + 1];
      } else {
        dp[i][j] = Math.max(dp[i + 1][j], dp[i][j + 1]);
      }
    }
  }

  const result: DiffLine[] = [];
  let i = 0;
  let j = 0;

  while (i < m && j < n) {
    if (a[i] === b[j]) {
      result.push({ kind: "context", oldLine: i + 1, newLine: j + 1, text: a[i] });
      i++;
      j++;
    } else if (dp[i + 1][j] >= dp[i][j + 1]) {
      result.push({ kind: "removed", oldLine: i + 1, text: a[i] });
      i++;
    } else {
      result.push({ kind: "added", newLine: j + 1, text: b[j] });
      j++;
    }
  }

  while (i < m) {
    result.push({ kind: "removed", oldLine: i + 1, text: a[i] });
    i++;
  }
  while (j < n) {
    result.push({ kind: "added", newLine: j + 1, text: b[j] });
    j++;
  }

  return result;
}

export function formatRelativeTime(iso: string): string {
  const ts = Date.parse(iso);
  if (Number.isNaN(ts)) return iso;
  const zh = getCurrentLocale() === "zh";
  const diffSec = Math.round((Date.now() - ts) / 1000);
  if (Math.abs(diffSec) < 5) return zh ? "刚刚" : "just now";
  if (diffSec > 0) {
    if (diffSec < 60) return zh ? `${diffSec}秒前` : `${diffSec}s ago`;
    const min = Math.floor(diffSec / 60);
    if (min < 60) return zh ? `${min}分钟前` : `${min}m ago`;
    const hr = Math.floor(min / 60);
    if (hr < 24) return zh ? `${hr}小时前` : `${hr}h ago`;
    const days = Math.floor(hr / 24);
    return zh ? `${days}天前` : `${days}d ago`;
  }
  const aheadSec = Math.abs(diffSec);
  if (aheadSec < 60) return zh ? `${aheadSec}秒后` : `in ${aheadSec}s`;
  const aheadMin = Math.floor(aheadSec / 60);
  return zh ? `${aheadMin}分钟后` : `in ${aheadMin}m`;
}
