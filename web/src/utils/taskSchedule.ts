import type {
  RunMode,
  ScheduleDispatchMode,
  ScheduleKind,
  ScheduleRunStatus,
  TaskMetadata,
  TaskNode,
  TaskScheduleConfig,
  ValidateScheduleRequest,
  ValidateScheduleResponse,
} from "../types";

export const MIN_INTERVAL_SECONDS = 30;
export const DEFAULT_SCHEDULE_TIMEZONE = "UTC";

export interface CronPreset {
  id: string;
  expr: string;
  zh: string;
  en: string;
}

export const CRON_PRESETS: readonly CronPreset[] = [
  { id: "every_15m", expr: "*/15 * * * *", zh: "每 15 分钟", en: "Every 15m" },
  { id: "hourly", expr: "0 * * * *", zh: "每小时", en: "Hourly" },
  { id: "daily_09", expr: "0 9 * * *", zh: "每天 09:00 UTC", en: "Daily 09:00 UTC" },
  { id: "weekday_09", expr: "0 9 * * 1-5", zh: "工作日 09:00 UTC", en: "Weekdays 09:00 UTC" },
] as const;

export interface IntervalPreset {
  seconds: number;
  zh: string;
  en: string;
}

export const INTERVAL_PRESETS: readonly IntervalPreset[] = [
  { seconds: 300, zh: "5 分钟", en: "5m" },
  { seconds: 900, zh: "15 分钟", en: "15m" },
  { seconds: 3600, zh: "1 小时", en: "1h" },
  { seconds: 21600, zh: "6 小时", en: "6h" },
  { seconds: 86400, zh: "24 小时", en: "24h" },
] as const;

interface ParsedCronField {
  values: Set<number>;
  isWildcard: boolean;
}

interface ParsedCronExpression {
  minutes: ParsedCronField;
  hours: ParsedCronField;
  dom: ParsedCronField;
  months: ParsedCronField;
  dow: ParsedCronField;
}

const STRICT_INT_RE = /^\d+$/;

function parseCronField(
  token: string,
  min: number,
  max: number,
  fieldLabel: string,
  isDow = false
): { ok: true; field: ParsedCronField } | { ok: false; error: string } {
  const raw = token.trim();
  if (!raw) return { ok: false, error: `Empty ${fieldLabel} field` };
  const parts = raw.split(",");
  const values = new Set<number>();

  for (const part of parts) {
    if (!part) {
      return { ok: false, error: `Invalid empty list item in ${fieldLabel} field ("${raw}")` };
    }
    const stepSplit = part.split("/");
    if (stepSplit.length > 2) {
      return { ok: false, error: `Invalid step syntax "${part}" in ${fieldLabel} field` };
    }
    const base = stepSplit[0];
    let step = 1;
    if (stepSplit.length === 2) {
      if (!STRICT_INT_RE.test(stepSplit[1])) {
        return { ok: false, error: `Invalid step "${stepSplit[1]}" in ${fieldLabel} field` };
      }
      step = Number(stepSplit[1]);
      if (!Number.isInteger(step) || step <= 0) {
        return { ok: false, error: `Step must be >= 1 in ${fieldLabel} field` };
      }
    }

    let rangeStart: number;
    let rangeEnd: number;

    if (base === "*") {
      rangeStart = min;
      rangeEnd = isDow ? 6 : max;
    } else if (base.includes("-")) {
      const rangeParts = base.split("-");
      if (rangeParts.length !== 2 || !STRICT_INT_RE.test(rangeParts[0]) || !STRICT_INT_RE.test(rangeParts[1])) {
        return { ok: false, error: `Invalid range "${base}" in ${fieldLabel} field` };
      }
      rangeStart = Number(rangeParts[0]);
      rangeEnd = Number(rangeParts[1]);
      if (rangeStart < min || rangeEnd > max || rangeStart > rangeEnd) {
        return {
          ok: false,
          error: `Range "${base}" out of bounds (${min}-${max}) in ${fieldLabel} field`,
        };
      }
    } else if (STRICT_INT_RE.test(base)) {
      const val = Number(base);
      if (val < min || val > max) {
        return {
          ok: false,
          error: `Value ${val} out of bounds (${min}-${max}) in ${fieldLabel} field`,
        };
      }
      rangeStart = val;
      rangeEnd = stepSplit.length === 2 ? (isDow ? 6 : max) : val;
      if (isDow && val === 7 && stepSplit.length === 2) {
        rangeStart = 0;
        rangeEnd = 6;
      }
    } else {
      return { ok: false, error: `Unsupported token "${part}" in ${fieldLabel} field` };
    }

    for (let v = rangeStart; v <= rangeEnd; v += step) {
      values.add(isDow && v === 7 ? 0 : v);
    }
  }

  if (values.size === 0) {
    return { ok: false, error: `No valid values matched in ${fieldLabel} field` };
  }
  return { ok: true, field: { values, isWildcard: raw === "*" } };
}

export function parseCronExpression(
  expr: string
): { ok: true; parsed: ParsedCronExpression } | { ok: false; error: string } {
  const trimmed = expr.trim();
  if (!trimmed) return { ok: false, error: "Cron expression must not be empty" };
  const fields = trimmed.split(/\s+/);
  if (fields.length !== 5) {
    return {
      ok: false,
      error: `Cron expression must have exactly 5 UTC fields (min hour dom month dow), got ${fields.length}`,
    };
  }

  const minutes = parseCronField(fields[0], 0, 59, "minute");
  if (!minutes.ok) return minutes;
  const hours = parseCronField(fields[1], 0, 23, "hour");
  if (!hours.ok) return hours;
  const dom = parseCronField(fields[2], 1, 31, "day-of-month");
  if (!dom.ok) return dom;
  const months = parseCronField(fields[3], 1, 12, "month");
  if (!months.ok) return months;
  const dow = parseCronField(fields[4], 0, 7, "day-of-week", true);
  if (!dow.ok) return dow;

  return {
    ok: true,
    parsed: {
      minutes: minutes.field,
      hours: hours.field,
      dom: dom.field,
      months: months.field,
      dow: dow.field,
    },
  };
}

function cronDayMatches(parsed: ParsedCronExpression, dateUtc: Date): boolean {
  const domMatch = parsed.dom.values.has(dateUtc.getUTCDate());
  const dowMatch = parsed.dow.values.has(dateUtc.getUTCDay());
  if (!parsed.dom.isWildcard && !parsed.dow.isWildcard) {
    return domMatch || dowMatch;
  }
  return domMatch && dowMatch;
}

/**
 * Computes the next `count` UTC run timestamps strictly after `fromMs` for a parsed 5-field cron.
 */
export function computeNextCronRuns(
  expr: string,
  count = 3,
  fromMs = Date.now()
): { ok: true; nextRuns: string[] } | { ok: false; error: string } {
  const parsedRes = parseCronExpression(expr);
  if (!parsedRes.ok) return parsedRes;
  const parsed = parsedRes.parsed;
  const targetCount = Math.max(1, Math.min(20, Math.floor(count)));

  // Start at the next full UTC minute strictly after `fromMs`
  let cursor = new Date(Math.floor(fromMs / 60_000) * 60_000 + 60_000);
  const maxYear = cursor.getUTCFullYear() + 8;
  const results: string[] = [];

  while (results.length < targetCount && cursor.getUTCFullYear() <= maxYear) {
    const month = cursor.getUTCMonth() + 1;
    if (!parsed.months.values.has(month)) {
      cursor = new Date(Date.UTC(cursor.getUTCFullYear(), cursor.getUTCMonth() + 1, 1, 0, 0, 0, 0));
      continue;
    }

    if (!cronDayMatches(parsed, cursor)) {
      cursor = new Date(
        Date.UTC(cursor.getUTCFullYear(), cursor.getUTCMonth(), cursor.getUTCDate() + 1, 0, 0, 0, 0)
      );
      continue;
    }

    const hour = cursor.getUTCHours();
    if (!parsed.hours.values.has(hour)) {
      cursor = new Date(
        Date.UTC(
          cursor.getUTCFullYear(),
          cursor.getUTCMonth(),
          cursor.getUTCDate(),
          hour + 1,
          0,
          0,
          0
        )
      );
      continue;
    }

    const minute = cursor.getUTCMinutes();
    if (!parsed.minutes.values.has(minute)) {
      cursor = new Date(cursor.getTime() + 60_000);
      continue;
    }

    results.push(cursor.toISOString());
    cursor = new Date(cursor.getTime() + 60_000);
  }

  if (results.length === 0) {
    return { ok: false, error: "Cron expression never matches a valid UTC calendar date" };
  }
  return { ok: true, nextRuns: results };
}

/**
 * Local validator & next-run preview calculator for offline-demo mode and instant UI feedback.
 */
export function validateScheduleLocal(
  req: ValidateScheduleRequest,
  options: { nowMs?: number; allowPastOnce?: boolean } = {}
): ValidateScheduleResponse {
  const nowMs = options.nowMs ?? Date.now();
  const previewCount = Math.max(1, Math.min(10, Math.floor(req.preview_count ?? 3)));

  if (req.kind === "once") {
    const raw = (req.run_at ?? "").trim();
    if (!raw) {
      return { valid: false, error: "Scheduled run_at timestamp is required", next_runs: [], next_run_at: null };
    }
    const parsedMs = Date.parse(raw);
    if (!Number.isFinite(parsedMs)) {
      return { valid: false, error: "Invalid RFC3339 / ISO-8601 timestamp", next_runs: [], next_run_at: null };
    }
    if (!options.allowPastOnce && parsedMs <= nowMs) {
      return {
        valid: false,
        error: "Scheduled run_at time must be in the future",
        next_runs: [],
        next_run_at: null,
      };
    }
    const iso = new Date(parsedMs).toISOString();
    return {
      valid: true,
      error: null,
      next_runs: [iso],
      next_run_at: iso,
      summary: formatScheduleSummary({ enabled: true, kind: "once", run_at: iso }, "en"),
    };
  }

  if (req.kind === "interval") {
    const sec = Number(req.interval_seconds);
    if (!Number.isFinite(sec) || !Number.isInteger(sec) || sec < MIN_INTERVAL_SECONDS) {
      return {
        valid: false,
        error: `interval_seconds must be an integer >= ${MIN_INTERVAL_SECONDS}`,
        next_runs: [],
        next_run_at: null,
      };
    }
    const nextRuns: string[] = [];
    for (let i = 1; i <= previewCount; i += 1) {
      nextRuns.push(new Date(nowMs + sec * 1000 * i).toISOString());
    }
    return {
      valid: true,
      error: null,
      next_runs: nextRuns,
      next_run_at: nextRuns[0] ?? null,
      summary: formatScheduleSummary({ enabled: true, kind: "interval", interval_seconds: sec }, "en"),
    };
  }

  if (req.kind === "cron") {
    const expr = (req.cron_expr ?? "").trim();
    const res = computeNextCronRuns(expr, previewCount, nowMs);
    if (!res.ok) {
      return { valid: false, error: res.error, next_runs: [], next_run_at: null };
    }
    return {
      valid: true,
      error: null,
      next_runs: res.nextRuns,
      next_run_at: res.nextRuns[0] ?? null,
      summary: formatScheduleSummary({ enabled: true, kind: "cron", cron_expr: expr }, "en"),
    };
  }

  return {
    valid: false,
    error: `Unsupported schedule kind: ${String(req.kind)}`,
    next_runs: [],
    next_run_at: null,
  };
}

export function formatIntervalDuration(seconds: number, locale: "zh" | "en" = "zh"): string {
  const sec = Math.max(0, Math.round(seconds));
  if (sec < 60) {
    return locale === "zh" ? `${sec} 秒` : `${sec}s`;
  }
  if (sec % 86400 === 0) {
    const days = sec / 86400;
    return locale === "zh" ? `${days} 天` : `${days}d`;
  }
  if (sec % 3600 === 0) {
    const hours = sec / 3600;
    return locale === "zh" ? `${hours} 小时` : `${hours}h`;
  }
  if (sec % 60 === 0) {
    const mins = sec / 60;
    if (mins > 60) {
      const h = Math.floor(mins / 60);
      const m = mins % 60;
      return locale === "zh" ? `${h} 小时 ${m} 分钟` : `${h}h ${m}m`;
    }
    return locale === "zh" ? `${mins} 分钟` : `${mins}m`;
  }
  const m = Math.floor(sec / 60);
  const rem = sec % 60;
  return locale === "zh" ? `${m} 分 ${rem} 秒` : `${m}m ${rem}s`;
}

export function formatUtcTimestamp(iso?: string | null): string {
  if (!iso) return "";
  const ms = Date.parse(iso);
  if (!Number.isFinite(ms)) return iso;
  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getUTCFullYear()}-${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())} ${pad(
    d.getUTCHours()
  )}:${pad(d.getUTCMinutes())} UTC`;
}

export function formatScheduleSummary(
  schedule?: Pick<TaskScheduleConfig, "kind" | "cron_expr" | "interval_seconds" | "run_at" | "timezone"> | null,
  locale: "zh" | "en" = "zh"
): string {
  if (!schedule) return "";
  if (schedule.kind === "cron") {
    const expr = (schedule.cron_expr ?? "").trim();
    const preset = CRON_PRESETS.find((p) => p.expr === expr);
    if (preset) return locale === "zh" ? preset.zh : preset.en;
    return expr ? `Cron ${expr} (${schedule.timezone || DEFAULT_SCHEDULE_TIMEZONE})` : "Cron";
  }
  if (schedule.kind === "interval") {
    const sec = Number(schedule.interval_seconds ?? 0);
    if (!Number.isFinite(sec) || sec <= 0) {
      return locale === "zh" ? "周期执行" : "Interval";
    }
    const dur = formatIntervalDuration(sec, locale);
    return locale === "zh" ? `每 ${dur}` : `Every ${dur}`;
  }
  if (schedule.kind === "once") {
    const ts = formatUtcTimestamp(schedule.run_at);
    return locale === "zh"
      ? ts
        ? `单次 · ${ts}`
        : "单次执行"
      : ts
        ? `Once · ${ts}`
        : "Once";
  }
  return "";
}

export function formatNextRunLabel(
  iso?: string | null,
  locale: "zh" | "en" = "zh",
  nowMs = Date.now()
): string {
  if (!iso) return locale === "zh" ? "未排期" : "Unscheduled";
  const targetMs = Date.parse(iso);
  if (!Number.isFinite(targetMs)) return iso;
  const diffSec = Math.round((targetMs - nowMs) / 1000);
  if (diffSec <= 0) return locale === "zh" ? "即将触发" : "Due now";
  if (diffSec < 60) return locale === "zh" ? "<1 分钟" : "<1m";
  const diffMin = Math.round(diffSec / 60);
  if (diffMin < 60) return locale === "zh" ? `${diffMin} 分钟后` : `in ${diffMin}m`;
  const diffHours = Math.round(diffMin / 60);
  if (diffHours < 24) return locale === "zh" ? `${diffHours} 小时后` : `in ${diffHours}h`;
  const d = new Date(targetMs);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())} ${pad(d.getUTCHours())}:${pad(
    d.getUTCMinutes()
  )} UTC`;
}

export function isScheduleConfigLike(value: unknown): value is TaskScheduleConfig {
  if (!value || typeof value !== "object") return false;
  const obj = value as Record<string, unknown>;
  return (
    (obj.kind === "once" || obj.kind === "interval" || obj.kind === "cron") &&
    typeof obj.enabled === "boolean"
  );
}

export function normalizeScheduleConfig(
  raw: Partial<TaskScheduleConfig> & { kind: ScheduleKind },
  nowMs = Date.now()
): TaskScheduleConfig {
  const kind: ScheduleKind = raw.kind;
  const enabled = raw.enabled !== false;
  const timezone = (raw.timezone ?? DEFAULT_SCHEDULE_TIMEZONE).trim() || DEFAULT_SCHEDULE_TIMEZONE;
  const run_mode: RunMode = raw.run_mode === "turbo" ? "turbo" : "default";
  const dispatch_mode: ScheduleDispatchMode = raw.dispatch_mode === "mock" ? "mock" : "live";
  const cron_expr = kind === "cron" ? (raw.cron_expr ?? "").trim() || null : null;
  const interval_seconds =
    kind === "interval" && raw.interval_seconds !== undefined && raw.interval_seconds !== null
      ? Math.round(Number(raw.interval_seconds))
      : null;
  const run_at = kind === "once" ? (raw.run_at ?? "").trim() || null : null;
  const max_runs =
    raw.max_runs !== undefined && raw.max_runs !== null && Number.isFinite(Number(raw.max_runs)) && Number(raw.max_runs) > 0
      ? Math.floor(Number(raw.max_runs))
      : null;
  const run_count =
    raw.run_count !== undefined && Number.isFinite(Number(raw.run_count)) && Number(raw.run_count) >= 0
      ? Math.floor(Number(raw.run_count))
      : 0;
  const last_status: ScheduleRunStatus =
    raw.last_status === "triggered" ||
    raw.last_status === "skipped_busy" ||
    raw.last_status === "completed" ||
    raw.last_status === "failed"
      ? raw.last_status
      : "idle";

  let next_run_at = raw.next_run_at ?? null;
  if (enabled && !next_run_at) {
    const validated = validateScheduleLocal(
      { kind, cron_expr, interval_seconds, run_at, timezone, preview_count: 1 },
      { nowMs, allowPastOnce: false }
    );
    if (validated.valid) next_run_at = validated.next_run_at ?? validated.next_runs[0] ?? null;
  } else if (!enabled) {
    next_run_at = null;
  }

  return {
    enabled,
    kind,
    cron_expr,
    interval_seconds,
    run_at,
    timezone,
    run_mode,
    dispatch_mode,
    next_run_at,
    last_run_at: raw.last_run_at ?? null,
    last_run_id: raw.last_run_id ?? null,
    last_status,
    last_error: raw.last_error ?? null,
    run_count,
    max_runs,
  };
}

export function createDefaultScheduleConfig(
  kind: ScheduleKind = "cron",
  nowMs = Date.now()
): TaskScheduleConfig {
  if (kind === "interval") {
    return normalizeScheduleConfig(
      { enabled: true, kind: "interval", interval_seconds: 900, timezone: DEFAULT_SCHEDULE_TIMEZONE },
      nowMs
    );
  }
  if (kind === "once") {
    const defaultRunAt = new Date(nowMs + 30 * 60_000).toISOString();
    return normalizeScheduleConfig(
      { enabled: true, kind: "once", run_at: defaultRunAt, timezone: DEFAULT_SCHEDULE_TIMEZONE },
      nowMs
    );
  }
  return normalizeScheduleConfig(
    { enabled: true, kind: "cron", cron_expr: "0 9 * * 1-5", timezone: DEFAULT_SCHEDULE_TIMEZONE },
    nowMs
  );
}

export function extractTaskSchedule(
  task?: (Pick<TaskNode, "id"> & { metadata?: TaskMetadata | null }) | null,
  schedulesByTaskId?: Record<string, TaskScheduleConfig | null | undefined>
): TaskScheduleConfig | null {
  if (!task) return null;
  const fromMap = schedulesByTaskId?.[task.id];
  if (fromMap && isScheduleConfigLike(fromMap)) return fromMap;
  const fromMeta = task.metadata?.schedule;
  if (fromMeta && isScheduleConfigLike(fromMeta)) return fromMeta;
  return null;
}

export function schedulesEqual(
  a?: TaskScheduleConfig | null,
  b?: TaskScheduleConfig | null
): boolean {
  if (!a && !b) return true;
  if (!a || !b) return false;
  return (
    Boolean(a.enabled) === Boolean(b.enabled) &&
    a.kind === b.kind &&
    (a.cron_expr ?? null) === (b.cron_expr ?? null) &&
    (a.interval_seconds ?? null) === (b.interval_seconds ?? null) &&
    (a.run_at ?? null) === (b.run_at ?? null) &&
    (a.timezone ?? DEFAULT_SCHEDULE_TIMEZONE) === (b.timezone ?? DEFAULT_SCHEDULE_TIMEZONE) &&
    (a.run_mode ?? "default") === (b.run_mode ?? "default") &&
    (a.dispatch_mode ?? "live") === (b.dispatch_mode ?? "live") &&
    (a.max_runs ?? null) === (b.max_runs ?? null)
  );
}

/**
 * Converts an RFC3339 UTC ISO string to a `YYYY-MM-DDTHH:mm` value for `<input type="datetime-local">`
 * in UTC so UTC scheduling stays unambiguous across browser timezones.
 */
export function isoToUtcDatetimeInput(iso?: string | null): string {
  if (!iso) return "";
  const ms = Date.parse(iso);
  if (!Number.isFinite(ms)) return "";
  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getUTCFullYear()}-${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())}T${pad(
    d.getUTCHours()
  )}:${pad(d.getUTCMinutes())}`;
}

export function utcDatetimeInputToIso(value: string): string {
  const trimmed = value.trim();
  if (!trimmed) return "";
  // Expect YYYY-MM-DDTHH:mm or YYYY-MM-DDTHH:mm:ss
  const normalized = trimmed.endsWith("Z") ? trimmed : `${trimmed}${trimmed.length === 16 ? ":00" : ""}Z`;
  const ms = Date.parse(normalized);
  return Number.isFinite(ms) ? new Date(ms).toISOString() : trimmed;
}
