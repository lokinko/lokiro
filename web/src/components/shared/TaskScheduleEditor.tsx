import { useEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  CalendarClock,
  CheckCircle2,
  Clock,
  Loader2,
  Play,
  Save,
  ShieldCheck,
  Trash2,
  Zap,
} from "lucide-react";
import { useI18n } from "../../i18n";
import type {
  RunMode,
  ScheduleDispatchMode,
  ScheduleKind,
  TaskScheduleConfig,
  ValidateScheduleRequest,
  ValidateScheduleResponse,
} from "../../types";
import {
  CRON_PRESETS,
  DEFAULT_SCHEDULE_TIMEZONE,
  INTERVAL_PRESETS,
  MIN_INTERVAL_SECONDS,
  createDefaultScheduleConfig,
  formatNextRunLabel,
  formatScheduleSummary,
  formatUtcTimestamp,
  isoToUtcDatetimeInput,
  normalizeScheduleConfig,
  utcDatetimeInputToIso,
  validateScheduleLocal,
} from "../../utils/taskSchedule";

export interface ScheduleBadgeProps {
  schedule?: TaskScheduleConfig | null;
  compact?: boolean;
  showNextRun?: boolean;
  className?: string;
}

export function ScheduleBadge({
  schedule,
  compact = false,
  showNextRun = true,
  className = "",
}: ScheduleBadgeProps) {
  const { t, locale, scheduleStatusLabel } = useI18n();
  if (!schedule) return null;

  const summary = formatScheduleSummary(schedule, locale);
  const nextLabel = schedule.enabled && schedule.next_run_at
    ? formatNextRunLabel(schedule.next_run_at, locale)
    : null;
  const isFailed = schedule.last_status === "failed";
  const dotClass = !schedule.enabled
    ? "bg-zinc-400"
    : isFailed
      ? "bg-rose-500"
      : "bg-emerald-500";
  const chipClass = !schedule.enabled
    ? "border-zinc-200/80 bg-zinc-100/90 text-zinc-500 dark:border-zinc-700/80 dark:bg-zinc-800/80 dark:text-zinc-400"
    : isFailed
      ? "border-rose-300/75 bg-rose-500/10 text-rose-700 dark:border-rose-500/40 dark:bg-rose-500/15 dark:text-rose-300"
      : "border-indigo-300/70 bg-indigo-500/10 text-indigo-700 dark:border-indigo-500/40 dark:bg-indigo-500/15 dark:text-indigo-300";

  const tooltipLines = [
    `${t("定时任务", "Scheduled")}: ${summary}`,
    `${t("状态", "State")}: ${schedule.enabled ? t("已启用", "Active") : t("已暂停", "Paused")} · ${scheduleStatusLabel(schedule.last_status)}`,
    schedule.enabled && schedule.next_run_at
      ? `${t("下次执行", "Next run")}: ${formatUtcTimestamp(schedule.next_run_at)}`
      : null,
    schedule.last_run_at
      ? `${t("上次执行", "Last run")}: ${formatUtcTimestamp(schedule.last_run_at)}`
      : null,
    typeof schedule.run_count === "number" && schedule.run_count > 0
      ? `${t("累计执行", "Runs")}: ${schedule.run_count}${schedule.max_runs ? `/${schedule.max_runs}` : ""}`
      : null,
    schedule.last_error ? `${t("最近错误", "Last error")}: ${schedule.last_error}` : null,
  ].filter(Boolean);

  return (
    <span
      title={tooltipLines.join("\n")}
      data-schedule-enabled={schedule.enabled ? "true" : "false"}
      className={`inline-flex shrink-0 items-center gap-1 rounded-md border font-medium leading-none whitespace-nowrap ${
        compact ? "px-1.5 py-0.5 text-[10px]" : "px-2 py-0.5 text-[11px]"
      } ${chipClass} ${className}`}
    >
      <span className={`h-1.5 w-1.5 shrink-0 rounded-full ${dotClass}`} />
      <Clock className={compact ? "h-2.5 w-2.5 shrink-0" : "h-3 w-3 shrink-0"} />
      <span className="max-w-[110px] truncate">
        {!schedule.enabled
          ? t("已暂停", "Paused")
          : showNextRun && nextLabel
            ? nextLabel
            : summary}
      </span>
    </span>
  );
}

export interface TaskScheduleEditorProps {
  schedule?: TaskScheduleConfig | null;
  onSave?: (config: TaskScheduleConfig) => Promise<void> | void;
  onDelete?: () => Promise<void> | void;
  onTriggerNow?: () => Promise<void> | void;
  onValidate?: (req: ValidateScheduleRequest) => Promise<ValidateScheduleResponse>;
  /** "standalone" includes Save/Remove/Run Now buttons; "embedded" emits live draft changes for create modals. */
  mode?: "standalone" | "embedded";
  onChangeDraft?: (config: TaskScheduleConfig) => void;
  disabled?: boolean;
  compact?: boolean;
  className?: string;
}

export function TaskScheduleEditor({
  schedule,
  onSave,
  onDelete,
  onTriggerNow,
  onValidate,
  mode = "standalone",
  onChangeDraft,
  disabled = false,
  compact = false,
  className = "",
}: TaskScheduleEditorProps) {
  const { t, locale, scheduleKindLabel, scheduleStatusLabel } = useI18n();

  const initial = useMemo(
    () => (schedule ? normalizeScheduleConfig(schedule) : createDefaultScheduleConfig("cron")),
    // Only recompute seed when schedule identity/content changes meaningfully
    [
      schedule?.enabled,
      schedule?.kind,
      schedule?.cron_expr,
      schedule?.interval_seconds,
      schedule?.run_at,
      schedule?.timezone,
      schedule?.run_mode,
      schedule?.dispatch_mode,
      schedule?.max_runs,
    ]
  );

  const [enabled, setEnabled] = useState<boolean>(initial.enabled);
  const [kind, setKind] = useState<ScheduleKind>(initial.kind);
  const [cronExpr, setCronExpr] = useState<string>(initial.cron_expr ?? "0 9 * * 1-5");
  const [intervalSeconds, setIntervalSeconds] = useState<number>(
    initial.interval_seconds ?? 900
  );
  const [runAtInput, setRunAtInput] = useState<string>(() =>
    isoToUtcDatetimeInput(initial.run_at ?? new Date(Date.now() + 30 * 60_000).toISOString())
  );
  const [runMode, setRunMode] = useState<RunMode>(initial.run_mode ?? "default");
  const [dispatchMode, setDispatchMode] = useState<ScheduleDispatchMode>(
    initial.dispatch_mode ?? "live"
  );
  const [maxRunsInput, setMaxRunsInput] = useState<string>(
    initial.max_runs ? String(initial.max_runs) : ""
  );

  const [saving, setSaving] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [triggering, setTriggering] = useState(false);
  const [remoteValidation, setRemoteValidation] = useState<ValidateScheduleResponse | null>(null);
  const [validatingRemote, setValidatingRemote] = useState(false);
  const validateSeqRef = useRef(0);

  // Sync when switching to another task or receiving updated schedule from server
  useEffect(() => {
    setEnabled(initial.enabled);
    setKind(initial.kind);
    setCronExpr(initial.cron_expr ?? "0 9 * * 1-5");
    setIntervalSeconds(initial.interval_seconds ?? 900);
    setRunAtInput(
      isoToUtcDatetimeInput(initial.run_at ?? new Date(Date.now() + 30 * 60_000).toISOString())
    );
    setRunMode(initial.run_mode ?? "default");
    setDispatchMode(initial.dispatch_mode ?? "live");
    setMaxRunsInput(initial.max_runs ? String(initial.max_runs) : "");
    setRemoteValidation(null);
  }, [initial]);

  const parsedRunAtIso = useMemo(
    () => (kind === "once" ? utcDatetimeInputToIso(runAtInput) : null),
    [kind, runAtInput]
  );

  const validationRequest = useMemo<ValidateScheduleRequest>(
    () => ({
      kind,
      cron_expr: kind === "cron" ? cronExpr.trim() : null,
      interval_seconds: kind === "interval" ? Number(intervalSeconds) : null,
      run_at: kind === "once" ? parsedRunAtIso : null,
      timezone: DEFAULT_SCHEDULE_TIMEZONE,
      preview_count: 3,
    }),
    [cronExpr, intervalSeconds, kind, parsedRunAtIso]
  );

  const localValidation = useMemo(
    () => validateScheduleLocal(validationRequest),
    [validationRequest]
  );

  // Debounced server-side validation when `onValidate` is supplied (falls back cleanly to localValidation)
  useEffect(() => {
    if (!onValidate) {
      setRemoteValidation(null);
      return;
    }
    const seq = ++validateSeqRef.current;
    const timer = window.setTimeout(() => {
      setValidatingRemote(true);
      void onValidate(validationRequest)
        .then((res) => {
          if (validateSeqRef.current === seq) setRemoteValidation(res);
        })
        .catch(() => {
          if (validateSeqRef.current === seq) setRemoteValidation(null);
        })
        .finally(() => {
          if (validateSeqRef.current === seq) setValidatingRemote(false);
        });
    }, 280);
    return () => window.clearTimeout(timer);
  }, [onValidate, validationRequest]);

  const validation = remoteValidation ?? localValidation;

  const builtConfig = useMemo<TaskScheduleConfig>(() => {
    const parsedMaxRuns = maxRunsInput.trim() ? Number(maxRunsInput.trim()) : null;
    return normalizeScheduleConfig({
      enabled,
      kind,
      cron_expr: kind === "cron" ? cronExpr.trim() : null,
      interval_seconds: kind === "interval" ? Math.round(Number(intervalSeconds) || 0) : null,
      run_at: kind === "once" ? parsedRunAtIso : null,
      timezone: DEFAULT_SCHEDULE_TIMEZONE,
      run_mode: runMode,
      dispatch_mode: dispatchMode,
      next_run_at: enabled && validation.valid ? validation.next_run_at ?? validation.next_runs[0] ?? null : null,
      last_run_at: schedule?.last_run_at ?? null,
      last_run_id: schedule?.last_run_id ?? null,
      last_status: schedule?.last_status ?? "idle",
      last_error: schedule?.last_error ?? null,
      run_count: schedule?.run_count ?? 0,
      max_runs: parsedMaxRuns && Number.isFinite(parsedMaxRuns) && parsedMaxRuns > 0 ? Math.floor(parsedMaxRuns) : null,
    });
  }, [
    cronExpr,
    dispatchMode,
    enabled,
    intervalSeconds,
    kind,
    maxRunsInput,
    parsedRunAtIso,
    runMode,
    schedule?.last_error,
    schedule?.last_run_at,
    schedule?.last_run_id,
    schedule?.last_status,
    schedule?.run_count,
    validation.next_run_at,
    validation.next_runs,
    validation.valid,
  ]);

  useEffect(() => {
    if (mode === "embedded" && onChangeDraft) {
      onChangeDraft(builtConfig);
    }
  }, [builtConfig, mode, onChangeDraft]);

  const handleSave = async () => {
    if (!onSave || !validation.valid || saving || disabled) return;
    setSaving(true);
    try {
      await onSave(builtConfig);
    } finally {
      setSaving(false);
    }
  };

  const handleDelete = async () => {
    if (!onDelete || deleting || disabled) return;
    setDeleting(true);
    try {
      await onDelete();
    } finally {
      setDeleting(false);
    }
  };

  const handleTriggerNow = async () => {
    if (!onTriggerNow || triggering || disabled) return;
    setTriggering(true);
    try {
      await onTriggerNow();
    } finally {
      setTriggering(false);
    }
  };

  const inputCls =
    "w-full rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 text-xs text-zinc-900 outline-none transition focus:border-indigo-500 disabled:opacity-50 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100";

  return (
    <div className={`space-y-3 text-xs ${compact ? "" : ""} ${className}`}>
      {/* Enable toggle + Kind switcher */}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <label className="inline-flex cursor-pointer items-center gap-2 text-[11px] font-medium text-zinc-700 dark:text-zinc-200">
          <input
            type="checkbox"
            disabled={disabled}
            checked={enabled}
            onChange={(e) => setEnabled(e.target.checked)}
            className="h-3.5 w-3.5 rounded border-zinc-300 accent-indigo-600 dark:border-zinc-700"
          />
          <span>{enabled ? t("定时已启用", "Schedule Active") : t("定时已暂停", "Schedule Paused")}</span>
        </label>

        <div
          role="group"
          aria-label={t("定时类型", "Schedule Kind")}
          className="inline-flex rounded-lg bg-zinc-100 p-0.5 text-[11px] dark:bg-zinc-950"
        >
          {(["cron", "interval", "once"] as ScheduleKind[]).map((k) => (
            <button
              key={k}
              type="button"
              disabled={disabled}
              aria-pressed={kind === k}
              onClick={() => setKind(k)}
              className={`rounded-md px-2 py-0.5 font-medium transition ${
                kind === k
                  ? "bg-white text-zinc-900 shadow-2xs dark:bg-zinc-800 dark:text-zinc-100"
                  : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
              }`}
            >
              {scheduleKindLabel(k)}
            </button>
          ))}
        </div>
      </div>

      {/* Mode-specific configuration */}
      {kind === "cron" && (
        <div className="space-y-2">
          <div className="flex flex-wrap gap-1">
            {CRON_PRESETS.map((preset) => {
              const selected = cronExpr.trim() === preset.expr;
              return (
                <button
                  key={preset.id}
                  type="button"
                  disabled={disabled}
                  onClick={() => setCronExpr(preset.expr)}
                  className={`rounded-md border px-2 py-0.5 text-[10px] font-medium transition ${
                    selected
                      ? "border-indigo-400 bg-indigo-500/12 text-indigo-700 dark:border-indigo-500/60 dark:text-indigo-200"
                      : "border-zinc-200/80 bg-white text-zinc-600 hover:border-zinc-300 hover:text-zinc-900 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-400 dark:hover:text-zinc-200"
                  }`}
                >
                  {locale === "zh" ? preset.zh : preset.en}
                </button>
              );
            })}
          </div>
          <div>
            <div className="mb-1 flex items-center justify-between text-[10px] text-zinc-500">
              <span>{t("5 段 Cron 表达式 (UTC)", "5-Field Cron Expression (UTC)")}</span>
              <span className="font-mono text-zinc-400">min hour dom month dow</span>
            </div>
            <input
              type="text"
              disabled={disabled}
              value={cronExpr}
              onChange={(e) => setCronExpr(e.target.value)}
              placeholder="0 9 * * 1-5"
              className={`${inputCls} font-mono`}
            />
          </div>
        </div>
      )}

      {kind === "interval" && (
        <div className="space-y-2">
          <div className="flex flex-wrap gap-1">
            {INTERVAL_PRESETS.map((preset) => {
              const selected = Number(intervalSeconds) === preset.seconds;
              return (
                <button
                  key={preset.seconds}
                  type="button"
                  disabled={disabled}
                  onClick={() => setIntervalSeconds(preset.seconds)}
                  className={`rounded-md border px-2 py-0.5 text-[10px] font-medium transition ${
                    selected
                      ? "border-indigo-400 bg-indigo-500/12 text-indigo-700 dark:border-indigo-500/60 dark:text-indigo-200"
                      : "border-zinc-200/80 bg-white text-zinc-600 hover:border-zinc-300 hover:text-zinc-900 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-400 dark:hover:text-zinc-200"
                  }`}
                >
                  {locale === "zh" ? preset.zh : preset.en}
                </button>
              );
            })}
          </div>
          <div>
            <div className="mb-1 flex items-center justify-between text-[10px] text-zinc-500">
              <span>{t("间隔秒数（≥ 30 秒）", "Interval Seconds (≥ 30s)")}</span>
              <span className="font-mono text-zinc-400">
                {formatScheduleSummary({ kind: "interval", interval_seconds: intervalSeconds }, locale)}
              </span>
            </div>
            <input
              type="number"
              min={MIN_INTERVAL_SECONDS}
              step={30}
              disabled={disabled}
              value={intervalSeconds}
              onChange={(e) => setIntervalSeconds(Number(e.target.value))}
              className={`${inputCls} font-mono`}
            />
          </div>
        </div>
      )}

      {kind === "once" && (
        <div>
          <div className="mb-1 flex items-center justify-between text-[10px] text-zinc-500">
            <span>{t("计划触发时间 (UTC)", "Scheduled Run Time (UTC)")}</span>
            {parsedRunAtIso && <span className="font-mono text-zinc-400">{parsedRunAtIso}</span>}
          </div>
          <input
            type="datetime-local"
            disabled={disabled}
            value={runAtInput}
            onChange={(e) => setRunAtInput(e.target.value)}
            className={`${inputCls} font-mono`}
          />
        </div>
      )}

      {/* Run Mode, Dispatch Mode & Max Runs */}
      <div className="grid grid-cols-3 gap-2">
        <div>
          <label className="mb-1 block text-[10px] font-medium text-zinc-500">
            {t("运行模式", "Run Mode")}
          </label>
          <div className="grid grid-cols-2 rounded-lg border border-zinc-200/80 bg-zinc-100/70 p-0.5 text-[10px] dark:border-zinc-800 dark:bg-zinc-950">
            <button
              type="button"
              disabled={disabled}
              aria-pressed={runMode === "default"}
              onClick={() => setRunMode("default")}
              className={`inline-flex items-center justify-center gap-0.5 rounded-md py-1 font-medium transition ${
                runMode === "default"
                  ? "bg-white text-zinc-900 shadow-2xs dark:bg-zinc-800 dark:text-zinc-100"
                  : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400"
              }`}
            >
              <ShieldCheck className="h-2.5 w-2.5" />
              {t("默认", "Default")}
            </button>
            <button
              type="button"
              disabled={disabled}
              aria-pressed={runMode === "turbo"}
              onClick={() => setRunMode("turbo")}
              className={`inline-flex items-center justify-center gap-0.5 rounded-md py-1 font-medium transition ${
                runMode === "turbo"
                  ? "bg-amber-500 text-white shadow-2xs dark:text-zinc-950"
                  : "text-zinc-500 hover:text-amber-600 dark:text-zinc-400"
              }`}
            >
              <Zap className="h-2.5 w-2.5" />
              Turbo
            </button>
          </div>
        </div>

        <div>
          <label className="mb-1 block text-[10px] font-medium text-zinc-500">
            {t("派发方式", "Dispatch")}
          </label>
          <select
            disabled={disabled}
            value={dispatchMode}
            onChange={(e) => setDispatchMode(e.target.value as ScheduleDispatchMode)}
            className={inputCls}
          >
            <option value="live">{t("实时智能体", "Live")}</option>
            <option value="mock">{t("模拟演练", "Mock")}</option>
          </select>
        </div>

        <div>
          <label className="mb-1 block text-[10px] font-medium text-zinc-500">
            {t("次数上限", "Max Runs")}
          </label>
          <input
            type="number"
            min={1}
            disabled={disabled}
            value={maxRunsInput}
            onChange={(e) => setMaxRunsInput(e.target.value)}
            placeholder={t("不限", "∞")}
            className={`${inputCls} font-mono`}
          />
        </div>
      </div>

      {/* Live Validation & Upcoming Runs Preview */}
      <div
        className={`rounded-lg border px-2.5 py-2 text-[11px] ${
          validation.valid
            ? "border-emerald-200/80 bg-emerald-500/6 text-emerald-800 dark:border-emerald-500/30 dark:bg-emerald-500/10 dark:text-emerald-200"
            : "border-rose-200/80 bg-rose-500/8 text-rose-700 dark:border-rose-500/35 dark:bg-rose-500/12 dark:text-rose-200"
        }`}
      >
        <div className="flex items-center justify-between gap-2 font-medium">
          <span className="inline-flex items-center gap-1.5">
            {validatingRemote ? (
              <Loader2 className="h-3 w-3 animate-spin" />
            ) : validation.valid ? (
              <CheckCircle2 className="h-3 w-3 shrink-0" />
            ) : (
              <AlertTriangle className="h-3 w-3 shrink-0" />
            )}
            <span>
              {validation.valid
                ? t("规则校验通过 · 即将触发预览 (UTC)", "Valid schedule · Upcoming runs (UTC)")
                : t("配置无效", "Invalid schedule")}
            </span>
          </span>
          <span className="font-mono text-[10px] opacity-75">UTC</span>
        </div>

        {!validation.valid && validation.error && (
          <p className="mt-1 text-[10px] leading-snug">{validation.error}</p>
        )}

        {validation.valid && validation.next_runs.length > 0 && (
          <div className="mt-1.5 space-y-0.5 font-mono text-[10px] opacity-90">
            {validation.next_runs.slice(0, 3).map((iso, idx) => (
              <div key={`${iso}-${idx}`} className="flex items-center justify-between gap-2">
                <span>
                  #{idx + 1} {formatUtcTimestamp(iso)}
                </span>
                <span className="font-sans text-[9px] opacity-75">
                  {formatNextRunLabel(iso, locale)}
                </span>
              </div>
            ))}
          </div>
        )}
      </div>

      {/* Persisted Runtime Telemetry Strip (standalone mode when schedule exists) */}
      {mode === "standalone" && schedule && (
        <div className="space-y-1.5 rounded-lg border border-zinc-200/80 bg-zinc-50/80 px-2.5 py-2 text-[10px] text-zinc-600 dark:border-zinc-800 dark:bg-zinc-950/60 dark:text-zinc-400">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="inline-flex items-center gap-1 font-medium text-zinc-700 dark:text-zinc-200">
              <CalendarClock className="h-3 w-3 text-indigo-500" />
              {t("调度状态", "Runtime Status")}: {scheduleStatusLabel(schedule.last_status)}
            </span>
            <span className="font-mono">
              {t("已执行", "Runs")}: {schedule.run_count ?? 0}
              {schedule.max_runs ? `/${schedule.max_runs}` : ""}
            </span>
          </div>
          <div className="grid grid-cols-2 gap-1.5 font-mono text-[10px]">
            <div>
              <span className="font-sans text-zinc-400">{t("下次：", "Next: ")}</span>
              {schedule.enabled && schedule.next_run_at
                ? formatUtcTimestamp(schedule.next_run_at)
                : t("未排期", "—")}
            </div>
            <div>
              <span className="font-sans text-zinc-400">{t("上次：", "Last: ")}</span>
              {schedule.last_run_at ? formatUtcTimestamp(schedule.last_run_at) : t("尚未触发", "Never")}
            </div>
          </div>
          {schedule.last_error && (
            <div className="rounded bg-rose-500/10 px-2 py-1 text-[10px] text-rose-700 dark:text-rose-300">
              {schedule.last_error}
            </div>
          )}
        </div>
      )}

      {/* Standalone Action Buttons */}
      {mode === "standalone" && (
        <div className="flex flex-wrap items-center justify-between gap-2 pt-0.5">
          <div>
            {schedule && onDelete && (
              <button
                type="button"
                disabled={disabled || deleting}
                onClick={() => void handleDelete()}
                className="inline-flex items-center gap-1 rounded-lg px-2 py-1 text-[11px] font-medium text-zinc-500 transition hover:bg-rose-500/10 hover:text-rose-600 disabled:opacity-40 dark:text-zinc-400 dark:hover:text-rose-400"
              >
                {deleting ? <Loader2 className="h-3 w-3 animate-spin" /> : <Trash2 className="h-3 w-3" />}
                {t("移除定时", "Remove")}
              </button>
            )}
          </div>

          <div className="flex items-center gap-1.5">
            {onTriggerNow && (
              <button
                type="button"
                disabled={disabled || triggering}
                onClick={() => void handleTriggerNow()}
                title={t("立即按定时配置触发一次执行", "Trigger scheduled execution immediately")}
                className="inline-flex items-center gap-1 rounded-lg border border-zinc-200 bg-white px-2.5 py-1 text-[11px] font-medium text-zinc-700 transition hover:bg-zinc-50 disabled:opacity-40 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200 dark:hover:bg-zinc-800"
              >
                {triggering ? (
                  <Loader2 className="h-3 w-3 animate-spin" />
                ) : (
                  <Play className="h-3 w-3 fill-current text-indigo-500" />
                )}
                {t("立即执行", "Run Now")}
              </button>
            )}
            {onSave && (
              <button
                type="button"
                disabled={disabled || saving || !validation.valid}
                onClick={() => void handleSave()}
                className="inline-flex items-center gap-1 rounded-lg bg-indigo-600 px-2.5 py-1 text-[11px] font-medium text-white shadow-2xs transition hover:bg-indigo-500 disabled:opacity-40"
              >
                {saving ? <Loader2 className="h-3 w-3 animate-spin" /> : <Save className="h-3 w-3" />}
                {saving ? t("保存中...", "Saving...") : t("保存定时", "Save Schedule")}
              </button>
            )}
          </div>
        </div>
      )}
    </div>
  );
}
