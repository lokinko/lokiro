import { useEffect, useMemo, useState } from "react";
import {
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  Pause,
  Play,
  RotateCcw,
} from "lucide-react";
import { useI18n } from "../../i18n";
import { replayAuditEvents } from "../../state/auditReducer";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { AgentProvider } from "../../types";
import { extractModelTelemetryFromEvent, resolveModelDisplay } from "../../utils/modelPresets";
import {
  ModelTelemetryBadges,
  ProviderBadge,
  RunStatusPill,
  TaskStatusPill,
} from "../shared/StatusBadges";

interface TimelineReplayViewProps {
  store: LokiroStore;
}

export function TimelineReplayView({ store }: TimelineReplayViewProps) {
  const { t } = useI18n();
  const [selectedRunId, setSelectedRunId] = useState<string>("all");
  const [eventFilter, setEventFilter] = useState<string>("");
  const [cursorIdx, setCursorIdx] = useState<number>(
    store.auditEvents.length === 0 ? -1 : store.auditEvents.length - 1
  );
  const [playing, setPlaying] = useState(false);
  const [speed, setSpeed] = useState<1 | 2 | 4>(1);

  const filteredEvents = useMemo(() => {
    const q = eventFilter.trim().toLowerCase();
    return store.auditEvents.filter((ev) => {
      if (selectedRunId !== "all" && ev.run_id !== selectedRunId) return false;
      if (
        q &&
        !ev.event_type.toLowerCase().includes(q) &&
        !ev.actor.toLowerCase().includes(q) &&
        !(ev.task_id ?? "").toLowerCase().includes(q) &&
        !JSON.stringify(ev.payload ?? {}).toLowerCase().includes(q)
      ) {
        return false;
      }
      return true;
    });
  }, [store.auditEvents, selectedRunId, eventFilter]);

  useEffect(() => {
    setCursorIdx((prev) =>
      filteredEvents.length === 0
        ? -1
        : prev < 0
        ? filteredEvents.length - 1
        : Math.min(prev, filteredEvents.length - 1)
    );
  }, [filteredEvents.length]);

  useEffect(() => {
    if (!playing) return;
    if (filteredEvents.length === 0 || cursorIdx >= filteredEvents.length - 1) {
      setPlaying(false);
      return;
    }
    const timer = window.setTimeout(() => {
      setCursorIdx((i) => Math.min(filteredEvents.length - 1, i + 1));
    }, Math.round(900 / speed));
    return () => window.clearTimeout(timer);
  }, [playing, cursorIdx, filteredEvents.length, speed]);

  const taskSeed = useMemo(
    () =>
      store.tasks.map((item) => ({
        id: item.id,
        title: item.title,
        status: "backlog" as const,
      })),
    [store.tasks]
  );

  const snapshot = useMemo(
    () => replayAuditEvents(taskSeed, filteredEvents, cursorIdx),
    [taskSeed, filteredEvents, cursorIdx]
  );

  const currentEvent =
    cursorIdx >= 0 && cursorIdx < filteredEvents.length ? filteredEvents[cursorIdx] : null;
  const currentEventTelemetry = useMemo(
    () => (currentEvent ? extractModelTelemetryFromEvent(currentEvent) : null),
    [currentEvent]
  );
  const currentEventModelInfo = useMemo(
    () => (currentEventTelemetry ? resolveModelDisplay(currentEventTelemetry) : null),
    [currentEventTelemetry]
  );

  return (
    <div className="flex h-full flex-col overflow-hidden bg-zinc-50 dark:bg-zinc-950">
      {/* Unified Transport & Filter Bar */}
      <div className="flex flex-wrap items-center justify-between gap-3 border-b border-zinc-200/80 bg-white/70 px-5 py-2.5 backdrop-blur-xs dark:border-zinc-800/80 dark:bg-zinc-950/70">
        <div className="flex flex-wrap items-center gap-2">
          <select
            aria-label={t("按运行筛选", "Filter by Run")}
            value={selectedRunId}
            onChange={(e) => {
              setSelectedRunId(e.target.value);
              setPlaying(false);
            }}
            className="rounded-lg border border-zinc-200 bg-white px-2.5 py-1 font-mono text-xs text-zinc-800 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200"
          >
            <option value="all">{t("全部运行", "All Runs")}</option>
            {store.runs.map((r) => (
              <option key={r.id} value={r.id}>
                {r.id}
              </option>
            ))}
          </select>

          <input
            value={eventFilter}
            onChange={(e) => {
              setEventFilter(e.target.value);
              setPlaying(false);
            }}
            placeholder={t("筛选事件...", "Filter events...")}
            className="w-48 rounded-lg border border-zinc-200 bg-white px-2.5 py-1 text-xs outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
          />
        </div>

        {/* Scrubber Controls */}
        <div className="flex items-center gap-1.5">
          <button
            type="button"
            disabled={filteredEvents.length === 0 || cursorIdx <= 0}
            onClick={() => {
              if (filteredEvents.length === 0) return;
              setPlaying(false);
              setCursorIdx(0);
            }}
            aria-label={t("重置到起点", "Reset")}
            title={t("重置到起点", "Reset")}
            className="rounded-lg p-1.5 text-zinc-500 transition hover:bg-zinc-100 hover:text-zinc-900 disabled:opacity-35 dark:hover:bg-zinc-800 dark:hover:text-zinc-100"
          >
            <RotateCcw className="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            disabled={filteredEvents.length === 0 || cursorIdx <= 0}
            onClick={() => {
              if (filteredEvents.length === 0) return;
              setPlaying(false);
              setCursorIdx((i) => Math.max(0, i - 1));
            }}
            aria-label={t("上一步", "Step Back")}
            title={t("上一步", "Step Back")}
            className="rounded-lg p-1.5 text-zinc-500 transition hover:bg-zinc-100 hover:text-zinc-900 disabled:opacity-35 dark:hover:bg-zinc-800 dark:hover:text-zinc-100"
          >
            <ChevronLeft className="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            disabled={filteredEvents.length === 0}
            onClick={() => {
              if (filteredEvents.length === 0) return;
              if (!playing && cursorIdx >= filteredEvents.length - 1) {
                setCursorIdx(0);
                if (filteredEvents.length > 1) setPlaying(true);
                return;
              }
              setPlaying((p) => !p);
            }}
            className="inline-flex items-center gap-1 rounded-lg bg-zinc-900 px-3 py-1 text-xs font-medium text-white transition hover:bg-zinc-800 disabled:opacity-40 dark:bg-zinc-100 dark:text-zinc-950 dark:hover:bg-white"
          >
            {playing ? <Pause className="h-3 w-3" /> : <Play className="h-3 w-3" />}
            {playing ? t("暂停", "Pause") : t("播放", "Play")}
          </button>
          <button
            type="button"
            disabled={filteredEvents.length === 0 || cursorIdx >= filteredEvents.length - 1}
            onClick={() => {
              if (filteredEvents.length === 0) return;
              setPlaying(false);
              setCursorIdx((i) => Math.min(filteredEvents.length - 1, i + 1));
            }}
            aria-label={t("下一步", "Step Forward")}
            title={t("下一步", "Step Forward")}
            className="rounded-lg p-1.5 text-zinc-500 transition hover:bg-zinc-100 hover:text-zinc-900 disabled:opacity-35 dark:hover:bg-zinc-800 dark:hover:text-zinc-100"
          >
            <ChevronRight className="h-3.5 w-3.5" />
          </button>
          <select
            aria-label={t("播放速度", "Replay Speed")}
            value={speed}
            onChange={(e) => setSpeed(Number(e.target.value) as 1 | 2 | 4)}
            className="rounded-lg border border-zinc-200 bg-white px-2 py-1 font-mono text-xs dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200"
          >
            <option value={1}>1x</option>
            <option value={2}>2x</option>
            <option value={4}>4x</option>
          </select>
        </div>
      </div>

      {/* Scrubber Slider */}
      <div className="flex items-center gap-4 border-b border-zinc-200/80 bg-zinc-100/50 px-5 py-2 dark:border-zinc-800/80 dark:bg-zinc-900/50">
        <span className="font-mono text-[11px] font-medium text-indigo-600 dark:text-indigo-400">
          #{currentEvent?.seq ?? 0}
        </span>
        <input
          type="range"
          min={0}
          max={Math.max(0, filteredEvents.length - 1)}
          value={Math.max(0, cursorIdx)}
          disabled={filteredEvents.length === 0}
          onChange={(e) => {
            setPlaying(false);
            setCursorIdx(Number(e.target.value));
          }}
          className="flex-1 accent-indigo-600"
        />
        <span className="font-mono text-[11px] text-zinc-400">
          {filteredEvents.length === 0 ? 0 : cursorIdx + 1} / {filteredEvents.length}
        </span>
      </div>

      {/* Split View */}
      <div className="grid flex-1 grid-cols-1 grid-rows-[minmax(0,1fr)_minmax(0,1fr)] overflow-hidden lg:grid-cols-12 lg:grid-rows-1">
        {/* Event List */}
        <div className="min-h-0 overflow-y-auto border-b border-zinc-200/80 bg-white lg:col-span-5 lg:border-b-0 lg:border-r dark:border-zinc-800/80 dark:bg-zinc-900">
          {filteredEvents.length === 0 && (
            <div className="p-8 text-center text-xs text-zinc-400">
              {t("暂无匹配的审计事件。", "No matching audit events.")}
            </div>
          )}
          <div className="divide-y divide-zinc-100 dark:divide-zinc-800/70">
            {filteredEvents.map((ev, idx) => {
              const active = idx === cursorIdx;
              const passed = idx <= cursorIdx;
              const evTelemetry = extractModelTelemetryFromEvent(ev);
              const evModelInfo = resolveModelDisplay(evTelemetry);
              return (
                <button
                  key={ev.id}
                  type="button"
                  onClick={() => {
                    setPlaying(false);
                    setCursorIdx(idx);
                  }}
                  className={`flex w-full items-start justify-between gap-2 px-4 py-2.5 text-left text-xs transition ${
                    active
                      ? "bg-indigo-500/10"
                      : passed
                      ? "hover:bg-zinc-50 dark:hover:bg-zinc-800/50"
                      : "opacity-45 hover:opacity-80"
                  }`}
                >
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-2">
                      <span className="font-mono text-[10px] font-semibold text-indigo-500">
                        #{ev.seq}
                      </span>
                      <span className="truncate font-mono font-medium text-zinc-900 dark:text-zinc-100">
                        {ev.event_type}
                      </span>
                    </div>
                    <div className="mt-0.5 truncate font-mono text-[10px] text-zinc-400">
                      {ev.actor}
                      {ev.task_id ? ` · ${ev.task_id}` : ""}
                    </div>
                    {(evModelInfo.primaryModel || evModelInfo.fallbackUsed) && (
                      <div className="mt-1">
                        <ModelTelemetryBadges info={evModelInfo} compact />
                      </div>
                    )}
                  </div>
                  <span className="shrink-0 font-mono text-[10px] text-zinc-400">
                    {new Date(ev.created_at).toLocaleTimeString()}
                  </span>
                </button>
              );
            })}
          </div>
        </div>

        {/* State Snapshot */}
        <div className="min-h-0 space-y-4 overflow-y-auto p-5 lg:col-span-7">
          <div className="rounded-2xl border border-zinc-200/80 bg-white p-4 shadow-2xs dark:border-zinc-800 dark:bg-zinc-900">
            <div className="mb-3 flex items-center justify-between gap-2">
              <h3 className="text-xs font-semibold text-zinc-900 dark:text-zinc-100">
                {t(`事件 #${snapshot.seq} 状态快照`, `State at #${snapshot.seq}`)}
              </h3>
              <div className="flex items-center gap-2">
                <RunStatusPill status={snapshot.runStatus} />
                <span className="font-mono text-[11px] text-zinc-400">
                  {t(`波次 ${snapshot.currentWave + 1}`, `Wave ${snapshot.currentWave + 1}`)}
                </span>
              </div>
            </div>

            <div className="mb-4 grid grid-cols-3 gap-2 text-center">
              <div className="rounded-xl bg-zinc-50 py-2.5 dark:bg-zinc-950">
                <div className="font-mono text-sm font-semibold text-zinc-900 dark:text-zinc-100">
                  {Object.keys(snapshot.activeLeases).length}
                </div>
                <div className="text-[10px] text-zinc-400">{t("文件租约", "Leases")}</div>
              </div>
              <div className="rounded-xl bg-zinc-50 py-2.5 dark:bg-zinc-950">
                <div className="font-mono text-sm font-semibold text-zinc-900 dark:text-zinc-100">
                  {Object.keys(snapshot.pendingApprovals).length}
                </div>
                <div className="text-[10px] text-zinc-400">{t("待审批", "Approvals")}</div>
              </div>
              <div className="rounded-xl bg-zinc-50 py-2.5 dark:bg-zinc-950">
                <div className="font-mono text-sm font-semibold text-zinc-900 dark:text-zinc-100">
                  {snapshot.discussionCount}
                </div>
                <div className="text-[10px] text-zinc-400">{t("讨论消息", "Messages")}</div>
              </div>
            </div>

            <div className="space-y-1.5">
              {Object.values(snapshot.tasks).map((item) => {
                const taskModelInfo = resolveModelDisplay(item);
                const hasModelInfo = Boolean(
                  taskModelInfo.primaryModel ||
                    taskModelInfo.fallbackUsed ||
                    taskModelInfo.fallbackReason
                );
                return (
                  <div
                    key={item.id}
                    className="flex items-start justify-between gap-2 rounded-xl bg-zinc-50/80 px-3 py-2 text-xs dark:bg-zinc-950/60"
                  >
                    <div className="min-w-0 flex-1">
                      <div className="flex flex-wrap items-center gap-1.5">
                        <span className="font-medium text-zinc-900 dark:text-zinc-100">
                          {item.title}
                        </span>
                        <ProviderBadge provider={item.provider as AgentProvider | undefined} />
                      </div>
                      {hasModelInfo && (
                        <div className="mt-1">
                          <ModelTelemetryBadges info={taskModelInfo} showReason />
                        </div>
                      )}
                      {item.last_progress && (
                        <p className="mt-1 truncate text-[10px] text-zinc-400">
                          {item.last_progress}
                        </p>
                      )}
                    </div>
                    <TaskStatusPill status={item.status} />
                  </div>
                );
              })}
            </div>
          </div>

          {currentEvent &&
            currentEventModelInfo &&
            (currentEventModelInfo.primaryModel ||
              currentEventModelInfo.fallbackUsed ||
              currentEventModelInfo.fallbackReason) && (
              <div className="rounded-2xl border border-zinc-200/80 bg-white p-4 shadow-2xs dark:border-zinc-800 dark:bg-zinc-900">
                <div className="mb-2 flex flex-wrap items-center justify-between gap-2">
                  <h4 className="text-xs font-semibold text-zinc-900 dark:text-zinc-100">
                    {t("当前事件模型与回退信息", "Current Event Model & Fallback")} — #
                    {currentEvent.seq}
                  </h4>
                  <ProviderBadge
                    provider={currentEventTelemetry?.provider as AgentProvider | undefined}
                  />
                </div>
                <ModelTelemetryBadges info={currentEventModelInfo} showReason />
              </div>
            )}

          {currentEvent && (
            <details className="group rounded-2xl border border-zinc-200/80 bg-white dark:border-zinc-800 dark:bg-zinc-900">
              <summary className="flex cursor-pointer list-none items-center justify-between px-4 py-3 text-xs font-medium text-zinc-600 hover:text-zinc-900 dark:text-zinc-400 dark:hover:text-zinc-100">
                <span className="font-mono">
                  {t("事件 JSON", "Event JSON")} — #{currentEvent.seq} {currentEvent.event_type}
                </span>
                <ChevronDown className="h-3.5 w-3.5 text-zinc-400 transition group-open:rotate-180" />
              </summary>
              <div className="border-t border-zinc-200/80 p-3 dark:border-zinc-800">
                <pre className="overflow-x-auto rounded-xl bg-zinc-950 p-3 font-mono text-[11px] text-zinc-300">
                  {JSON.stringify(currentEvent, null, 2)}
                </pre>
              </div>
            </details>
          )}
        </div>
      </div>
    </div>
  );
}
