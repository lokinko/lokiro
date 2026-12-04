import type { TaskNode } from "../types";

export const OVERLY_LONG_TITLE_THRESHOLD_UNITS = 44;
export interface ReadableTaskTitle { displayTitle: string; fullTitle: string; originalTitle: string | null; isCompacted: boolean; }

const WIDE_RANGES: ReadonlyArray<[number, number]> = [[0x1100, 0x115f], [0x2e80, 0xa4cf], [0xac00, 0xd7a3], [0xf900, 0xfaff], [0xfe10, 0xfe6f], [0xff00, 0xff60], [0xffe0, 0xffe6], [0x20000, 0x2fa1f]];
export const charDisplayWidth = (ch: string): number => { const cp = ch.codePointAt(0) ?? 0; return WIDE_RANGES.some(([a, b]) => cp >= a && cp <= b) ? 2 : 1; };
export const titleDisplayWidth = (text: string): number => Array.from(text).reduce((sum, ch) => sum + charDisplayWidth(ch), 0);

const PLACEHOLDER_TITLES = new Set([
  "new conversation", "untitled", "untitled conversation", "untitled task", "conversation", "antigravity conversation",
  "done", "completed", "complete", "decomposed", "finished", "success", "ok", "running", "starting", "idle", "error", "failed",
]);
const REJECTED_TITLE_RE = /^(?:lokiro|\[|\{|```|https?:\/\/|error:|failed:|summarize approval:)|lokiro[:：]|lokiro shared/i;

export function stripRedundantTaskTitlePrefixes(raw: string): string {
  let cur = raw.trim();
  while (cur) {
    const lower = cur.toLowerCase();
    let next: string | null = null;
    if (cur.startsWith("[")) {
      const close = cur.indexOf("]");
      if (close > 0) {
        const tail = cur.slice(close + 1).trimStart();
        if (/^(?:lokiro[:：]|lokiro shared|summarize approval:)/i.test(tail)) next = tail;
      }
    } else if (lower.startsWith("lokiro shared")) {
      const colon = cur.search(/[:：]/);
      if (colon > 0 && colon <= 48) next = cur.slice(colon + 1).trimStart();
    } else {
      const m = cur.match(/^(?:lokiro[:：]|summarize approval:)\s*/i);
      if (m) next = cur.slice(m[0].length);
    }
    if (next !== null && next !== cur) cur = next;
    else break;
  }
  return cur;
}

const stripQuotes = (s: string) => s.replace(/^["'`“”「」]+|["'`“”「」]+$/g, "").trim();
const trimEndPunct = (s: string) => s.trim().replace(/[,.;:\-—–，。；：、]+$/g, "").trim();

function isUsableGeneratedTitle(candidate: unknown): candidate is string {
  if (typeof candidate !== "string") return false;
  const trimmed = candidate.trim();
  if (!trimmed || /[\r\n]/.test(trimmed)) return false;
  const cleaned = stripQuotes(trimmed), width = titleDisplayWidth(cleaned), lower = cleaned.toLowerCase();
  return width >= 4 && width <= 56 && !PLACEHOLDER_TITLES.has(lower) && !REJECTED_TITLE_RE.test(lower);
}

export function isOverlyLongTaskTitle(raw: string): boolean {
  const trimmed = raw.trim();
  if (!trimmed) return false;
  if (trimmed.split(/\r?\n/).filter((l) => l.trim()).length > 1) return true;
  const width = titleDisplayWidth(trimmed);
  if (width > OVERLY_LONG_TITLE_THRESHOLD_UNITS) return true;
  if (width > 30) {
    const chars = Array.from(trimmed);
    for (let i = 0; i < chars.length; i++) {
      const ch = chars[i];
      if ((ch === "。" || ch === "！" || ch === "？" || ((ch === "." || ch === "!" || ch === "?") && /\s/.test(chars[i + 1] ?? ""))) && chars.slice(i + 1).join("").trim()) return true;
    }
  }
  return false;
}

export function compactLocalTaskTitle(raw: string, maxUnits = 40): string {
  const limit = Math.max(8, maxUnits);
  const firstLine = (raw.split(/\r?\n/).map((l) => l.trim()).find(Boolean) ?? "").replace(/\s+/g, " ").trim();
  const stripped = stripQuotes(stripRedundantTaskTitlePrefixes(firstLine).trimStart().replace(/^(?:[-*•]\s+|\d{1,3}(?:[.)]\s+|、))/, "").trimStart());
  if (!stripped) return "Untitled Task";
  if (titleDisplayWidth(stripped) <= limit) return stripped;

  const chars = Array.from(stripped), minSent = Math.floor(limit * 0.38), minPause = Math.floor(limit * 0.45);
  let units = 0, sentCut = -1, pauseCut = -1, wordCut = -1, budgetEnd = 0;
  for (let i = 0; i < chars.length; i++) {
    const ch = chars[i], w = charDisplayWidth(ch);
    if (units + w > limit) break;
    units += w;
    if (units <= limit - 1) budgetEnd = i + 1;
    if (units >= minSent && (/[。！？；;]/.test(ch) || (/[.!?]/.test(ch) && /\s/.test(chars[i + 1] ?? "")))) sentCut = i;
    else if (units >= minPause && /[，、,：:—–]/.test(ch)) pauseCut = i;
    else if (units >= minSent && /\s/.test(ch) && i > 0 && !/\s/.test(chars[i - 1])) wordCut = i;
  }
  const preferred = sentCut >= 0 ? sentCut : pauseCut;
  if (preferred >= 0) { const c = trimEndPunct(chars.slice(0, preferred).join("")); if (c) return c; }
  const cutEnd = /[A-Za-z0-9]/.test(chars[budgetEnd] ?? "") && wordCut >= 0 && wordCut <= budgetEnd ? wordCut : budgetEnd;
  const out = trimEndPunct(chars.slice(0, cutEnd).join(""));
  return out ? `${out}…` : "Untitled Task";
}

export function mergePreservedTaskDescription(rawText: string, existingDescription: string, nextTitle: string): string {
  const txt = rawText.trim(), desc = existingDescription.trim();
  if (nextTitle.trim() === txt) return desc;
  if (!desc) return txt;
  return desc.includes(txt) ? desc : `${txt}\n\n${desc}`;
}

export function resolveReadableTaskTitle(task: Pick<TaskNode, "title" | "description" | "metadata">): ReadableTaskTitle {
  const raw = (task.title ?? "").trim();
  const meta = (task.metadata ?? {}) as Record<string, unknown>;
  const metaOrig = typeof meta.original_title === "string" && meta.original_title.trim() ? meta.original_title.trim() : null;
  const gen = isUsableGeneratedTitle(meta.conversation_generated_title) ? stripQuotes(meta.conversation_generated_title.trim()) : null;
  if (!raw || isOverlyLongTaskTitle(raw) || stripRedundantTaskTitlePrefixes(raw) !== raw) {
    const displayTitle = gen && !isOverlyLongTaskTitle(gen) ? gen : compactLocalTaskTitle(raw || gen || "", 40);
    const fullTitle = metaOrig ?? (raw || displayTitle);
    return { displayTitle, fullTitle, originalTitle: metaOrig ?? (raw && raw !== displayTitle ? raw : null), isCompacted: displayTitle !== fullTitle };
  }
  const fullTitle = metaOrig ?? raw;
  const originalTitle = metaOrig && metaOrig !== raw ? metaOrig : null;
  return { displayTitle: raw, fullTitle, originalTitle, isCompacted: Boolean(originalTitle) };
}
