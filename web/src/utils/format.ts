import { getCurrentLocale } from "../i18n/locale";
import type { TaskNode } from "../types";

export function formatRelativeTime(iso?: string | null, locale?: "zh" | "en"): string {
  if (!iso) return "—";
  const ts = Date.parse(iso);
  if (Number.isNaN(ts)) return iso;
  const zh = (locale ?? getCurrentLocale()) === "zh";
  const diffSec = Math.round((Date.now() - ts) / 1000);
  if (Math.abs(diffSec) < 5) return zh ? "刚刚" : "just now";
  const abs = Math.abs(diffSec);
  const ahead = diffSec < 0;
  const fmt = (n: number, z: string, e: string) =>
    ahead ? (zh ? `${n}${z}后` : `in ${n}${e}`) : zh ? `${n}${z}前` : `${n}${e} ago`;
  if (abs < 60) return fmt(abs, "秒", "s");
  const min = Math.floor(abs / 60);
  if (min < 60) return fmt(min, "分钟", "m");
  const hr = Math.floor(min / 60);
  if (hr < 24) return fmt(hr, "小时", "h");
  return fmt(Math.floor(hr / 24), "天", "d");
}

export function formatClockTime(iso?: string | null): string {
  if (!iso) return "";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "";
  return d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" });
}

export function estimateTextTokens(text: string): number {
  return text ? Math.max(1, Math.ceil(text.length / 4)) : 0;
}

export function parseCsvList(raw: string): string[] {
  return raw.split(/[,\n]/).map((s) => s.trim()).filter(Boolean);
}

export function buildTaskMap(tasks: readonly TaskNode[]): Map<string, TaskNode> {
  return new Map(tasks.map((task) => [task.id, task]));
}

export function shortId(id: string, len = 8): string {
  return id.length <= len ? id : id.slice(0, len);
}
