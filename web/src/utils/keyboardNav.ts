import type { ConsoleTab } from "../types";

export const CONSOLE_TABS: readonly ConsoleTab[] = [
  "board",
  "sessions",
  "dashboard",
  "approvals",
  "context",
  "discussions",
  "connectors",
  "replay",
] as const;

const CONSOLE_TAB_SET = new Set<string>(CONSOLE_TABS);

export type CommandPaletteCategory = "task" | "workspace" | "tab" | "action";

export const DEFAULT_COMMAND_CATEGORY_ORDER: readonly CommandPaletteCategory[] = [
  "task",
  "tab",
  "workspace",
  "action",
] as const;

export interface CommandPaletteItem {
  id: string;
  category: CommandPaletteCategory;
  title: string;
  subtitle?: string;
  keywords?: string[];
  shortcut?: string;
  badge?: string;
  priority?: number;
}

export interface CommandPaletteGroup<T extends CommandPaletteItem = CommandPaletteItem> {
  category: CommandPaletteCategory;
  items: T[];
}

interface EditableTargetLike {
  tagName?: string;
  isContentEditable?: boolean;
  getAttribute?: (name: string) => string | null;
  closest?: (selector: string) => unknown;
}

/**
 * Returns true if the event target is an editable form control or contenteditable region,
 * preventing single-key / Alt+digit shortcuts from firing while typing.
 */
export function isEditableElement(target: unknown): boolean {
  if (!target || typeof target !== "object") return false;
  const el = target as EditableTargetLike;
  const tag = typeof el.tagName === "string" ? el.tagName.toUpperCase() : "";
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") {
    return true;
  }
  if (el.isContentEditable) return true;
  if (typeof el.getAttribute === "function") {
    const attr = el.getAttribute("contenteditable");
    if (attr === "" || attr === "true" || attr === "plaintext-only") {
      return true;
    }
  }
  if (typeof el.closest === "function") {
    if (
      el.closest(
        'input, textarea, select, [contenteditable=""], [contenteditable="true"], [contenteditable="plaintext-only"], [role="textbox"]'
      )
    ) {
      return true;
    }
  }
  return false;
}

export function isValidConsoleTab(value: unknown): value is ConsoleTab {
  return typeof value === "string" && CONSOLE_TAB_SET.has(value);
}

/**
 * Normalizes and validates a raw tab string against allowed `ConsoleTab` identifiers.
 */
export function normalizeConsoleTab(raw?: string | null): ConsoleTab | null {
  if (typeof raw !== "string") return null;
  const normalized = raw.trim().toLowerCase();
  return isValidConsoleTab(normalized) ? normalized : null;
}

/**
 * Maps 1-based Alt+1..Alt+8 shortcuts to the corresponding `ConsoleTab`.
 */
export function resolveTabForDigitShortcut(digit: number): ConsoleTab | null {
  if (!Number.isInteger(digit) || digit < 1 || digit > CONSOLE_TABS.length) {
    return null;
  }
  return CONSOLE_TABS[digit - 1];
}

/**
 * Parses and normalizes `tab` and `task` query parameters from a URL search string.
 */
export function parseNavigationParamsFromSearch(search: string): {
  tab: ConsoleTab | null;
  taskId: string | null;
} {
  if (!search) return { tab: null, taskId: null };
  try {
    const params = new URLSearchParams(search);
    const tab = normalizeConsoleTab(params.get("tab"));
    const rawTask = params.get("task")?.trim() ?? "";
    const taskId = rawTask ? rawTask : null;
    return { tab, taskId };
  } catch {
    return { tab: null, taskId: null };
  }
}

function isWordBoundaryBefore(text: string, index: number): boolean {
  if (index <= 0) return true;
  const prev = text[index - 1];
  return /[\s\-_/:.()[\]]/.test(prev);
}

/**
 * Scores a single lowercase search token against a candidate string.
 * Returns 0 when unmatched; higher scores indicate stronger matches
 * (exact > prefix > word boundary > substring > ordered fuzzy subsequence).
 */
export function scoreFuzzyMatch(rawQuery: string, rawCandidate: string): number {
  const query = rawQuery.trim().toLowerCase();
  if (!query) return 1;
  const candidate = rawCandidate.trim().toLowerCase();
  if (!candidate) return 0;

  if (candidate === query) return 1000;
  if (candidate.startsWith(query)) {
    return 820 - Math.min(candidate.length - query.length, 200);
  }

  const subIdx = candidate.indexOf(query);
  if (subIdx >= 0) {
    if (isWordBoundaryBefore(candidate, subIdx)) {
      return 660 - Math.min(subIdx, 150);
    }
    return 520 - Math.min(subIdx, 180);
  }

  // Ordered subsequence fuzzy match
  let qi = 0;
  let consecutive = 0;
  let maxConsecutive = 0;
  let firstMatch = -1;
  let lastMatch = -1;
  let boundaryHits = 0;

  for (let ci = 0; ci < candidate.length && qi < query.length; ci += 1) {
    if (candidate[ci] === query[qi]) {
      if (firstMatch === -1) firstMatch = ci;
      if (lastMatch === ci - 1) {
        consecutive += 1;
      } else {
        consecutive = 1;
      }
      if (consecutive > maxConsecutive) maxConsecutive = consecutive;
      if (isWordBoundaryBefore(candidate, ci)) boundaryHits += 1;
      lastMatch = ci;
      qi += 1;
    }
  }

  if (qi < query.length) return 0;

  const span = Math.max(1, lastMatch - firstMatch + 1);
  const tightnessBonus = Math.round((query.length / span) * 120);
  return Math.max(
    10,
    120 + tightnessBonus + maxConsecutive * 25 + boundaryHits * 20 - Math.min(firstMatch * 2, 80)
  );
}

function scoreCommandItem(item: CommandPaletteItem, tokens: readonly string[]): number {
  if (tokens.length === 0) {
    return 100 + (item.priority ?? 0);
  }

  let total = 0;
  for (const token of tokens) {
    let bestTokenScore = 0;

    const titleScore = scoreFuzzyMatch(token, item.title);
    if (titleScore > 0) {
      bestTokenScore = Math.max(bestTokenScore, titleScore * 1.4);
    }

    if (item.subtitle) {
      const subScore = scoreFuzzyMatch(token, item.subtitle);
      if (subScore > 0) {
        bestTokenScore = Math.max(bestTokenScore, subScore * 0.9);
      }
    }

    if (item.keywords && item.keywords.length > 0) {
      for (const kw of item.keywords) {
        const kwScore = scoreFuzzyMatch(token, kw);
        if (kwScore > 0) {
          bestTokenScore = Math.max(bestTokenScore, kwScore * 0.95);
        }
      }
    }

    if (bestTokenScore <= 0) {
      return 0;
    }
    total += bestTokenScore;
  }

  return total + (item.priority ?? 0);
}

export interface FilterCommandItemsOptions {
  categoryOrder?: readonly CommandPaletteCategory[];
  maxPerCategory?: number | Partial<Record<CommandPaletteCategory, number>>;
}

/**
 * Filters command palette items with multi-token fuzzy search, sorts by relevance/priority,
 * and returns non-empty grouped sections in deterministic category order.
 */
export function filterAndGroupCommandItems<T extends CommandPaletteItem>(
  items: ReadonlyArray<T>,
  query: string,
  options: FilterCommandItemsOptions = {}
): Array<CommandPaletteGroup<T>> {
  const tokens = query
    .trim()
    .toLowerCase()
    .split(/\s+/)
    .filter(Boolean);
  const categoryOrder = options.categoryOrder ?? DEFAULT_COMMAND_CATEGORY_ORDER;

  const buckets = new Map<CommandPaletteCategory, Array<{ item: T; score: number }>>();
  for (const cat of categoryOrder) {
    buckets.set(cat, []);
  }

  for (const item of items) {
    const score = scoreCommandItem(item, tokens);
    if (score <= 0) continue;
    const list = buckets.get(item.category);
    if (list) {
      list.push({ item, score });
    } else {
      buckets.set(item.category, [{ item, score }]);
    }
  }

  const groups: Array<CommandPaletteGroup<T>> = [];
  for (const cat of categoryOrder) {
    const list = buckets.get(cat);
    if (!list || list.length === 0) continue;
    list.sort((a, b) => {
      if (b.score !== a.score) return b.score - a.score;
      const pDiff = (b.item.priority ?? 0) - (a.item.priority ?? 0);
      if (pDiff !== 0) return pDiff;
      return a.item.title.localeCompare(b.item.title);
    });
    const limit =
      typeof options.maxPerCategory === "number"
        ? options.maxPerCategory
        : options.maxPerCategory?.[cat];
    const sliced = typeof limit === "number" && limit > 0 ? list.slice(0, limit) : list;
    groups.push({ category: cat, items: sliced.map((entry) => entry.item) });
  }

  return groups;
}
