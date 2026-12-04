export { formatRelativeTime } from "./format";

export interface DiffLine {
  kind: "context" | "added" | "removed";
  oldLine?: number;
  newLine?: number;
  text: string;
}

/** Computes a clean Myers/LCS-based line diff between two text snapshots. */
export function computeLineDiff(before: string, after: string): DiffLine[] {
  const a = before.split(/\r?\n/);
  const b = after.split(/\r?\n/);
  const m = a.length;
  const n = b.length;

  // Guard against huge documents in browser UI
  if (m * n > 250_000) {
    return [
      ...a.map((text, i): DiffLine => ({ kind: "removed", oldLine: i + 1, text })),
      ...b.map((text, j): DiffLine => ({ kind: "added", newLine: j + 1, text })),
    ];
  }

  const dp: number[][] = Array.from({ length: m + 1 }, () => new Array<number>(n + 1).fill(0));
  for (let i = m - 1; i >= 0; i--) {
    for (let j = n - 1; j >= 0; j--) {
      dp[i][j] = a[i] === b[j] ? 1 + dp[i + 1][j + 1] : Math.max(dp[i + 1][j], dp[i][j + 1]);
    }
  }

  const result: DiffLine[] = [];
  let i = 0;
  let j = 0;
  while (i < m && j < n) {
    if (a[i] === b[j]) {
      result.push({ kind: "context", oldLine: ++i, newLine: ++j, text: a[i - 1] });
    } else if (dp[i + 1][j] >= dp[i][j + 1]) {
      result.push({ kind: "removed", oldLine: ++i, text: a[i - 1] });
    } else {
      result.push({ kind: "added", newLine: ++j, text: b[j - 1] });
    }
  }
  while (i < m) result.push({ kind: "removed", oldLine: ++i, text: a[i - 1] });
  while (j < n) result.push({ kind: "added", newLine: ++j, text: b[j - 1] });
  return result;
}
