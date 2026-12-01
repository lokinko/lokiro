import type { TaskNode } from "../types";

export const OVERLY_LONG_TITLE_THRESHOLD_UNITS = 44;

export interface ReadableTaskTitle {
  displayTitle: string;
  fullTitle: string;
  originalTitle: string | null;
  isCompacted: boolean;
}

export function charDisplayWidth(ch: string): number {
  const cp = ch.codePointAt(0) ?? 0;
  if (
    (cp >= 0x1100 && cp <= 0x115f) ||
    (cp >= 0x2e80 && cp <= 0xa4cf) ||
    (cp >= 0xac00 && cp <= 0xd7a3) ||
    (cp >= 0xf900 && cp <= 0xfaff) ||
    (cp >= 0xfe10 && cp <= 0xfe6f) ||
    (cp >= 0xff00 && cp <= 0xff60) ||
    (cp >= 0xffe0 && cp <= 0xffe6) ||
    (cp >= 0x20000 && cp <= 0x2fa1f)
  ) {
    return 2;
  }
  return 1;
}

export function titleDisplayWidth(text: string): number {
  let width = 0;
  for (const ch of text) {
    width += charDisplayWidth(ch);
  }
  return width;
}

export function stripRedundantTaskTitlePrefixes(raw: string): string {
  let current = raw.trim();
  while (current.length > 0) {
    const lower = current.toLowerCase();
    let next: string | null = null;

    if (current.startsWith("[")) {
      const closeIdx = current.indexOf("]");
      if (closeIdx > 0) {
        const tail = current.slice(closeIdx + 1).trimStart();
        const tailLower = tail.toLowerCase();
        if (
          tailLower.startsWith("lokiro:") ||
          tailLower.startsWith("lokiro：") ||
          tailLower.startsWith("lokiro shared") ||
          tailLower.startsWith("summarize approval:")
        ) {
          next = tail;
        }
      }
    } else if (lower.startsWith("lokiro shared")) {
      const colonIdx = current.search(/[:：]/);
      if (colonIdx > 0 && colonIdx <= 48) {
        next = current.slice(colonIdx + 1).trimStart();
      }
    } else if (lower.startsWith("lokiro:")) {
      next = current.slice("lokiro:".length).trimStart();
    } else if (lower.startsWith("lokiro：")) {
      next = current.slice("lokiro：".length).trimStart();
    } else if (lower.startsWith("summarize approval:")) {
      next = current.slice("summarize approval:".length).trimStart();
    }

    if (next !== null && next !== current) {
      current = next;
    } else {
      break;
    }
  }
  return current;
}

function stripLeadingListMarker(text: string): string {
  return text
    .trimStart()
    .replace(/^(?:[-*•]\s+|\d{1,3}(?:[.)]\s+|、))/, "")
    .trimStart();
}

function stripWrappingQuotes(text: string): string {
  return text.replace(/^["'`“”「」]+|["'`“”「」]+$/g, "").trim();
}

function trimTrailingPunctuation(text: string): string {
  return text.trim().replace(/[,.;:\-—–，。；：、]+$/g, "").trim();
}

function isAsciiAlphanumeric(ch: string | undefined): boolean {
  return Boolean(ch && /^[A-Za-z0-9]$/.test(ch));
}

function isWhitespace(ch: string | undefined): boolean {
  return Boolean(ch && /\s/.test(ch));
}

function isUsableGeneratedTitle(candidate: unknown): candidate is string {
  if (typeof candidate !== "string") return false;
  const trimmed = candidate.trim();
  if (!trimmed || /[\r\n]/.test(trimmed)) return false;
  const cleaned = stripWrappingQuotes(trimmed);
  const width = titleDisplayWidth(cleaned);
  if (width < 4 || width > 56) return false;
  const lower = cleaned.toLowerCase();
  if (
    lower === "new conversation" ||
    lower === "untitled" ||
    lower === "untitled conversation" ||
    lower === "untitled task" ||
    lower === "conversation" ||
    lower === "antigravity conversation" ||
    lower === "done" ||
    lower === "completed" ||
    lower === "complete" ||
    lower === "decomposed" ||
    lower === "finished" ||
    lower === "success" ||
    lower === "ok" ||
    lower === "running" ||
    lower === "starting" ||
    lower === "idle" ||
    lower === "error" ||
    lower === "failed"
  ) {
    return false;
  }
  if (
    lower.startsWith("lokiro") ||
    lower.startsWith("[") ||
    lower.startsWith("{") ||
    lower.startsWith("```") ||
    lower.startsWith("http://") ||
    lower.startsWith("https://") ||
    lower.startsWith("error:") ||
    lower.startsWith("failed:") ||
    lower.startsWith("summarize approval:") ||
    lower.includes("lokiro:") ||
    lower.includes("lokiro：") ||
    lower.includes("lokiro shared")
  ) {
    return false;
  }
  return true;
}

export function isOverlyLongTaskTitle(raw: string): boolean {
  const trimmed = raw.trim();
  if (!trimmed) return false;
  const nonEmptyLines = trimmed
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);
  if (nonEmptyLines.length > 1) return true;
  const width = titleDisplayWidth(trimmed);
  if (width > OVERLY_LONG_TITLE_THRESHOLD_UNITS) return true;
  if (width > 30) {
    const chars = Array.from(trimmed);
    for (let i = 0; i < chars.length; i += 1) {
      const ch = chars[i];
      const next = chars[i + 1];
      const isSentenceBreak =
        ch === "。" ||
        ch === "！" ||
        ch === "？" ||
        ((ch === "." || ch === "!" || ch === "?") && isWhitespace(next));
      if (isSentenceBreak) {
        const rest = chars.slice(i + 1).join("").trim();
        if (rest.length > 0) return true;
      }
    }
  }
  return false;
}

export function compactLocalTaskTitle(raw: string, maxUnits = 40): string {
  const limit = Math.max(8, maxUnits);
  const firstLine =
    raw
      .split(/\r?\n/)
      .map((line) => line.trim())
      .find(Boolean) ?? "";
  const collapsed = firstLine.replace(/\s+/g, " ").trim();
  const stripped = stripWrappingQuotes(
    stripLeadingListMarker(stripRedundantTaskTitlePrefixes(collapsed))
  );
  if (!stripped) return "Untitled Task";
  if (titleDisplayWidth(stripped) <= limit) {
    return stripped;
  }

  const chars = Array.from(stripped);
  const minSentenceUnits = Math.floor(limit * 0.38);
  const minPauseUnits = Math.floor(limit * 0.45);
  let units = 0;
  let sentenceCut = -1;
  let pauseCut = -1;
  let wordCut = -1;
  let budgetEnd = 0;
  let prevChar: string | undefined;

  for (let i = 0; i < chars.length; i += 1) {
    const ch = chars[i];
    const w = charDisplayWidth(ch);
    if (units + w > limit) break;
    units += w;
    if (units <= limit - 1) {
      budgetEnd = i + 1;
    }
    const nextCh = chars[i + 1];
    if (
      units >= minSentenceUnits &&
      (ch === "。" ||
        ch === "！" ||
        ch === "？" ||
        ch === "；" ||
        ch === ";" ||
        ((ch === "." || ch === "!" || ch === "?") && isWhitespace(nextCh)))
    ) {
      sentenceCut = i;
    } else if (
      units >= minPauseUnits &&
      (ch === "，" ||
        ch === "、" ||
        ch === "," ||
        ch === "：" ||
        ch === ":" ||
        ch === "—" ||
        ch === "–")
    ) {
      pauseCut = i;
    } else if (
      units >= minSentenceUnits &&
      isWhitespace(ch) &&
      prevChar &&
      !isWhitespace(prevChar)
    ) {
      wordCut = i;
    }
    prevChar = ch;
  }

  const preferredCut = sentenceCut >= 0 ? sentenceCut : pauseCut;
  if (preferredCut >= 0) {
    const candidate = trimTrailingPunctuation(chars.slice(0, preferredCut).join(""));
    if (candidate) return candidate;
  }

  let cutEnd = budgetEnd;
  if (isAsciiAlphanumeric(chars[budgetEnd]) && wordCut >= 0 && wordCut <= budgetEnd) {
    cutEnd = wordCut;
  }
  const trimmed = trimTrailingPunctuation(chars.slice(0, cutEnd).join(""));
  return trimmed ? `${trimmed}…` : "Untitled Task";
}

export function mergePreservedTaskDescription(
  rawText: string,
  existingDescription: string,
  nextTitle: string
): string {
  const trimmedText = rawText.trim();
  const trimmedDesc = existingDescription.trim();
  if (nextTitle.trim() === trimmedText) {
    return trimmedDesc;
  }
  if (!trimmedDesc) {
    return trimmedText;
  }
  if (trimmedDesc.includes(trimmedText)) {
    return trimmedDesc;
  }
  return `${trimmedText}\n\n${trimmedDesc}`;
}

export function resolveReadableTaskTitle(
  task: Pick<TaskNode, "title" | "description" | "metadata">
): ReadableTaskTitle {
  const rawTitle = (task.title ?? "").trim();
  const meta = (task.metadata ?? {}) as Record<string, unknown>;
  const metaOriginal =
    typeof meta.original_title === "string" && meta.original_title.trim()
      ? meta.original_title.trim()
      : null;
  const generatedTitle = isUsableGeneratedTitle(meta.conversation_generated_title)
    ? stripWrappingQuotes(meta.conversation_generated_title.trim())
    : null;

  const cleanedRaw = stripRedundantTaskTitlePrefixes(rawTitle);
  const needsCompactDisplay =
    !rawTitle || isOverlyLongTaskTitle(rawTitle) || cleanedRaw !== rawTitle;

  if (needsCompactDisplay) {
    const displayTitle =
      generatedTitle && !isOverlyLongTaskTitle(generatedTitle)
        ? generatedTitle
        : compactLocalTaskTitle(rawTitle || generatedTitle || "", 40);
    const fullTitle = metaOriginal ?? (rawTitle || displayTitle);
    const originalTitle =
      metaOriginal ?? (rawTitle && rawTitle !== displayTitle ? rawTitle : null);
    return {
      displayTitle,
      fullTitle,
      originalTitle,
      isCompacted: displayTitle !== fullTitle,
    };
  }

  const displayTitle = rawTitle;
  const fullTitle = metaOriginal ?? rawTitle;
  const originalTitle = metaOriginal && metaOriginal !== displayTitle ? metaOriginal : null;
  return {
    displayTitle,
    fullTitle,
    originalTitle,
    isCompacted: Boolean(originalTitle),
  };
}
