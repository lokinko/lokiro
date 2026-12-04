import type { ConsoleTab } from "../types";

export const CONSOLE_TABS: readonly ConsoleTab[] = ["board", "sessions", "dashboard", "approvals", "context", "discussions", "connectors", "replay"] as const;
const CONSOLE_TAB_SET = new Set<string>(CONSOLE_TABS);

export type CommandPaletteCategory = "task" | "workspace" | "tab" | "action";
export const DEFAULT_COMMAND_CATEGORY_ORDER: readonly CommandPaletteCategory[] = ["task", "tab", "workspace", "action"] as const;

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
export interface CommandPaletteGroup<T extends CommandPaletteItem = CommandPaletteItem> { category: CommandPaletteCategory; items: T[]; }
export interface FilterCommandItemsOptions {
  categoryOrder?: readonly CommandPaletteCategory[];
  maxPerCategory?: number | Partial<Record<CommandPaletteCategory, number>>;
}

interface EditableTargetLike { tagName?: string; isContentEditable?: boolean; getAttribute?: (name: string) => string | null; closest?: (selector: string) => unknown; }
const EDITABLE_SELECTOR = 'input, textarea, select, [contenteditable=""], [contenteditable="true"], [contenteditable="plaintext-only"], [role="textbox"]';

export function isEditableElement(target: unknown): boolean {
  if (!target || typeof target !== "object") return false;
  const el = target as EditableTargetLike;
  const tag = typeof el.tagName === "string" ? el.tagName.toUpperCase() : "";
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || el.isContentEditable) return true;
  const ce = typeof el.getAttribute === "function" ? el.getAttribute("contenteditable") : null;
  if (ce === "" || ce === "true" || ce === "plaintext-only") return true;
  return typeof el.closest === "function" && Boolean(el.closest(EDITABLE_SELECTOR));
}

export const isValidConsoleTab = (value: unknown): value is ConsoleTab => typeof value === "string" && CONSOLE_TAB_SET.has(value);
export const normalizeConsoleTab = (raw?: string | null): ConsoleTab | null => {
  if (typeof raw !== "string") return null;
  const n = raw.trim().toLowerCase();
  return isValidConsoleTab(n) ? n : null;
};
export const resolveTabForDigitShortcut = (digit: number): ConsoleTab | null =>
  Number.isInteger(digit) && digit >= 1 && digit <= CONSOLE_TABS.length ? CONSOLE_TABS[digit - 1] : null;

export function parseNavigationParamsFromSearch(search: string): { tab: ConsoleTab | null; taskId: string | null } {
  if (!search) return { tab: null, taskId: null };
  try {
    const params = new URLSearchParams(search);
    return { tab: normalizeConsoleTab(params.get("tab")), taskId: params.get("task")?.trim() || null };
  } catch { return { tab: null, taskId: null }; }
}

const isBoundary = (text: string, i: number) => i <= 0 || /[\s\-_/:.()[\]]/.test(text[i - 1]);

export function scoreFuzzyMatch(rawQuery: string, rawCandidate: string): number {
  const query = rawQuery.trim().toLowerCase(), candidate = rawCandidate.trim().toLowerCase();
  if (!query) return 1;
  if (!candidate) return 0;
  if (candidate === query) return 1000;
  if (candidate.startsWith(query)) return 820 - Math.min(candidate.length - query.length, 200);
  const subIdx = candidate.indexOf(query);
  if (subIdx >= 0) return isBoundary(candidate, subIdx) ? 660 - Math.min(subIdx, 150) : 520 - Math.min(subIdx, 180);

  let qi = 0, consecutive = 0, maxConsecutive = 0, firstMatch = -1, lastMatch = -1, boundaryHits = 0;
  for (let ci = 0; ci < candidate.length && qi < query.length; ci++) {
    if (candidate[ci] === query[qi]) {
      if (firstMatch === -1) firstMatch = ci;
      consecutive = lastMatch === ci - 1 ? consecutive + 1 : 1;
      if (consecutive > maxConsecutive) maxConsecutive = consecutive;
      if (isBoundary(candidate, ci)) boundaryHits++;
      lastMatch = ci;
      qi++;
    }
  }
  if (qi < query.length) return 0;
  return Math.max(10, 120 + Math.round((query.length / Math.max(1, lastMatch - firstMatch + 1)) * 120) + maxConsecutive * 25 + boundaryHits * 20 - Math.min(firstMatch * 2, 80));
}

function scoreCommandItem(item: CommandPaletteItem, tokens: readonly string[]): number {
  if (!tokens.length) return 100 + (item.priority ?? 0);
  let total = 0;
  for (const token of tokens) {
    let best = scoreFuzzyMatch(token, item.title) * 1.4;
    if (item.subtitle) best = Math.max(best, scoreFuzzyMatch(token, item.subtitle) * 0.9);
    for (const kw of item.keywords ?? []) best = Math.max(best, scoreFuzzyMatch(token, kw) * 0.95);
    if (best <= 0) return 0;
    total += best;
  }
  return total + (item.priority ?? 0);
}

export function filterAndGroupCommandItems<T extends CommandPaletteItem>(items: ReadonlyArray<T>, query: string, options: FilterCommandItemsOptions = {}): Array<CommandPaletteGroup<T>> {
  const tokens = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  const order = options.categoryOrder ?? DEFAULT_COMMAND_CATEGORY_ORDER;
  const buckets = new Map<CommandPaletteCategory, Array<{ item: T; score: number }>>(order.map((c) => [c, []]));
  for (const item of items) {
    const score = scoreCommandItem(item, tokens);
    if (score > 0) (buckets.get(item.category) ?? buckets.set(item.category, []).get(item.category)!).push({ item, score });
  }
  const groups: Array<CommandPaletteGroup<T>> = [];
  for (const cat of order) {
    const list = buckets.get(cat);
    if (!list?.length) continue;
    list.sort((a, b) => (b.score - a.score) || ((b.item.priority ?? 0) - (a.item.priority ?? 0)) || a.item.title.localeCompare(b.item.title));
    const limit = typeof options.maxPerCategory === "number" ? options.maxPerCategory : options.maxPerCategory?.[cat];
    groups.push({ category: cat, items: (typeof limit === "number" && limit > 0 ? list.slice(0, limit) : list).map((e) => e.item) });
  }
  return groups;
}
