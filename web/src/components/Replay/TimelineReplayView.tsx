import { useEffect, useMemo, useRef, useState } from "react";
import { ArrowRight, ChevronDown, ChevronLeft, ChevronRight, Pause, Play, RotateCcw } from "lucide-react";
import { useI18n } from "../../i18n";
import { replayAuditEvents } from "../../state/auditReducer";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { AgentProvider } from "../../types";
import { buildTaskMap, formatClockTime } from "../../utils/format";
import { isEditableElement } from "../../utils/keyboardNav";
import { extractModelTelemetryFromEvent, resolveModelDisplay } from "../../utils/modelPresets";
import { resolveReadableTaskTitle } from "../../utils/taskTitle";
import { ModelTelemetryBadges, ProviderBadge, RunStatusPill, TaskStatusPill } from "../shared/StatusBadges";
import { EmptyState, StatTile } from "../shared/ui";

interface TimelineReplayViewProps { store: LokiroStore; }

export function TimelineReplayView({ store }: TimelineReplayViewProps) {
  const { t } = useI18n();
  const [selectedRunId, setSelectedRunId] = useState("all");
  const [eventFilter, setEventFilter] = useState("");
  const [cursorIdx, setCursorIdx] = useState(store.auditEvents.length === 0 ? -1 : store.auditEvents.length - 1);
  const [playing, setPlaying] = useState(false);
  const [speed, setSpeed] = useState<1 | 2 | 4>(1);
  const eventRowRefs = useRef<Map<number, HTMLButtonElement>>(new Map());

  const taskMap = useMemo(() => buildTaskMap(store.tasks), [store.tasks]);
  const taskTitleMap = useMemo(() => {
    const map = new Map<string, { displayTitle: string; fullTitle: string }>();
    for (const item of store.tasks) {
      const r = resolveReadableTaskTitle(item);
      map.set(item.id, { displayTitle: r.displayTitle, fullTitle: r.fullTitle });
    }
    return map;
  }, [store.tasks]);

  const filteredEvents = useMemo(() => {
    const q = eventFilter.trim().toLowerCase();
    return store.auditEvents.filter((ev) => {
      if (selectedRunId !== "all" && ev.run_id !== selectedRunId) return false;
      if (!q) return true;
      const title = ev.task_id ? taskTitleMap.get(ev.task_id)?.fullTitle ?? "" : "";
      return [ev.event_type, ev.actor, ev.task_id ?? "", title, JSON.stringify(ev.payload ?? {})].some((s) => s.toLowerCase().includes(q));
    });
  }, [store.auditEvents, selectedRunId, eventFilter, taskTitleMap]);

  useEffect(() => {
    setCursorIdx((prev) => filteredEvents.length === 0 ? -1 : prev < 0 ? filteredEvents.length - 1 : Math.min(prev, filteredEvents.length - 1));
  }, [filteredEvents.length]);

  useEffect(() => {
    if (!playing) return;
    if (filteredEvents.length === 0 || cursorIdx >= filteredEvents.length - 1) { setPlaying(false); return; }
    const timer = window.setTimeout(() => setCursorIdx((i) => Math.min(filteredEvents.length - 1, i + 1)), Math.round(900 / speed));
    return () => window.clearTimeout(timer);
  }, [playing, cursorIdx, filteredEvents.length, speed]);

  useEffect(() => {
    if (cursorIdx >= 0) eventRowRefs.current.get(cursorIdx)?.scrollIntoView({ behavior: "smooth", block: "nearest" });
  }, [cursorIdx]);

  const stepTo = (idx: number) => { setPlaying(false); setCursorIdx(idx); };
  const togglePlay = () => {
    if (filteredEvents.length === 0) return;
    setPlaying((was) => {
      if (!was && cursorIdx >= filteredEvents.length - 1) { setCursorIdx(0); return filteredEvents.length > 1; }
      return !was;
    });
  };

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey || e.isComposing || filteredEvents.length === 0) return;
      if (isEditableElement(e.target) || document.querySelector('[role="dialog"]')) return;
      if (e.key === " ") { e.preventDefault(); togglePlay(); }
      else if (e.key === "ArrowLeft") { e.preventDefault(); stepTo(Math.max(0, cursorIdx - 1)); }
      else if (e.key === "ArrowRight") { e.preventDefault(); stepTo(Math.min(filteredEvents.length - 1, cursorIdx + 1)); }
      else if (e.key === "Home") { e.preventDefault(); stepTo(0); }
      else if (e.key === "End") { e.preventDefault(); stepTo(filteredEvents.length - 1); }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [cursorIdx, filteredEvents.length]);

  const taskSeed = useMemo(() => store.tasks.map((i) => ({ id: i.id, title: i.title, status: "backlog" as const })), [store.tasks]);
  const snapshot = useMemo(() => replayAuditEvents(taskSeed, filteredEvents, cursorIdx), [taskSeed, filteredEvents, cursorIdx]);
  const currentEvent = cursorIdx >= 0 && cursorIdx < filteredEvents.length ? filteredEvents[cursorIdx] : null;
  const currentEventTelemetry = useMemo(() => (currentEvent ? extractModelTelemetryFromEvent(currentEvent) : null), [currentEvent]);
  const currentEventModelInfo = useMemo(() => (currentEventTelemetry ? resolveModelDisplay(currentEventTelemetry) : null), [currentEventTelemetry]);

  const resolveTaskLabel = (taskId?: string | null) => {
    if (!taskId) return null;
    const s = taskTitleMap.get(taskId);
    if (s) return { display: s.displayTitle, full: `${s.fullTitle} (${taskId})` };
    const snapTitle = snapshot.tasks[taskId]?.title;
    return snapTitle && snapTitle !== taskId ? { display: snapTitle, full: `${snapTitle} (${taskId})` } : { display: taskId, full: taskId };
  };

  return (
    <div className="flex h-full flex-col overflow-hidden bg-zinc-50 dark:bg-zinc-950">
      <div className="lk-toolbar">
        <div className="flex flex-wrap items-center gap-2">
          <select aria-label={t("按运行筛选", "Filter by Run")} value={selectedRunId} onChange={(e) => { setSelectedRunId(e.target.value); setPlaying(false); }} className="lk-input w-auto font-mono">
            <option value="all">{t("全部运行", "All Runs")}</option>
            {store.runs.map((r) => <option key={r.id} value={r.id}>{r.id}</option>)}
          </select>
          <input value={eventFilter} onChange={(e) => { setEventFilter(e.target.value); setPlaying(false); }} placeholder={t("筛选事件或任务...", "Filter events or tasks...")} className="lk-input w-48" />
        </div>

        <div className="flex flex-wrap items-center gap-1.5">
          <span className="mr-1 hidden text-[10px] text-zinc-400 xl:inline">{t("Space 播放 · ←/→ 单步 · Home/End 起止", "Space play · ←/→ step · Home/End bounds")}</span>
          <button type="button" disabled={filteredEvents.length === 0 || cursorIdx <= 0} onClick={() => stepTo(0)} aria-label={t("重置到起点", "Reset")} title={t("重置到起点 (Home)", "Reset (Home)")} className="lk-icon-btn"><RotateCcw className="h-3.5 w-3.5" /></button>
          <button type="button" disabled={filteredEvents.length === 0 || cursorIdx <= 0} onClick={() => stepTo(Math.max(0, cursorIdx - 1))} aria-label={t("上一步", "Step Back")} title={t("上一步 (←)", "Step Back (←)")} className="lk-icon-btn"><ChevronLeft className="h-3.5 w-3.5" /></button>
          <button type="button" disabled={filteredEvents.length === 0} onClick={togglePlay} title={t("播放 / 暂停 (Space)", "Play / Pause (Space)")} className="lk-btn-primary bg-zinc-900 py-1 hover:bg-zinc-800 dark:bg-zinc-100 dark:text-zinc-950 dark:hover:bg-white">
            {playing ? <Pause className="h-3 w-3" /> : <Play className="h-3 w-3" />} {playing ? t("暂停", "Pause") : t("播放", "Play")}
          </button>
          <button type="button" disabled={filteredEvents.length === 0 || cursorIdx >= filteredEvents.length - 1} onClick={() => stepTo(Math.min(filteredEvents.length - 1, cursorIdx + 1))} aria-label={t("下一步", "Step Forward")} title={t("下一步 (→)", "Step Forward (→)")} className="lk-icon-btn"><ChevronRight className="h-3.5 w-3.5" /></button>
          <select aria-label={t("播放速度", "Replay Speed")} value={speed} onChange={(e) => setSpeed(Number(e.target.value) as 1 | 2 | 4)} className="lk-input w-auto font-mono">
            <option value={1}>1x</option><option value={2}>2x</option><option value={4}>4x</option>
          </select>
        </div>
      </div>

      <div className="flex items-center gap-4 border-b border-zinc-200/80 bg-zinc-100/50 px-5 py-2 dark:border-zinc-800/80 dark:bg-zinc-900/50">
        <span className="font-mono text-[11px] font-medium text-indigo-600 dark:text-indigo-400">#{currentEvent?.seq ?? 0}</span>
        <input type="range" min={0} max={Math.max(0, filteredEvents.length - 1)} value={Math.max(0, cursorIdx)} disabled={filteredEvents.length === 0} onChange={(e) => stepTo(Number(e.target.value))} className="flex-1 accent-indigo-600" />
        <span className="font-mono text-[11px] text-zinc-400">{filteredEvents.length === 0 ? 0 : cursorIdx + 1} / {filteredEvents.length}</span>
      </div>

      <div className="grid flex-1 grid-cols-1 grid-rows-[minmax(0,1fr)_minmax(0,1fr)] overflow-hidden lg:grid-cols-12 lg:grid-rows-1">
        <div className="min-h-0 overflow-y-auto border-b border-zinc-200/80 bg-white lg:col-span-5 lg:border-b-0 lg:border-r dark:border-zinc-800/80 dark:bg-zinc-900">
          {filteredEvents.length === 0 && <div className="p-6"><EmptyState title={t("暂无匹配的审计事件。", "No matching audit events.")} /></div>}
          <div className="divide-y divide-zinc-100 dark:divide-zinc-800/70">
            {filteredEvents.map((ev, idx) => {
              const active = idx === cursorIdx;
              const evModel = resolveModelDisplay(extractModelTelemetryFromEvent(ev));
              const taskLabel = resolveTaskLabel(ev.task_id);
              return (
                <button
                  key={ev.id}
                  ref={(el) => { if (el) eventRowRefs.current.set(idx, el); else eventRowRefs.current.delete(idx); }}
                  type="button"
                  onClick={() => stepTo(idx)}
                  className={`flex w-full items-start justify-between gap-2 px-4 py-2.5 text-left text-xs transition ${active ? "bg-indigo-500/12 ring-1 ring-inset ring-indigo-500/25" : idx <= cursorIdx ? "hover:bg-zinc-50 dark:hover:bg-zinc-800/50" : "opacity-45 hover:opacity-80"}`}
                >
                  <div className="min-w-0 flex-1">
                    <div className="lk-row">
                      <span className="font-mono text-[10px] font-semibold text-indigo-500">#{ev.seq}</span>
                      <span className="truncate font-mono font-medium text-zinc-900 dark:text-zinc-100">{ev.event_type}</span>
                    </div>
                    <div className="mt-0.5 flex items-center gap-1 truncate text-[10px] text-zinc-400">
                      <span className="shrink-0 font-mono">{ev.actor}</span>
                      {taskLabel && <><span>·</span><span title={taskLabel.full} className="truncate text-zinc-600 dark:text-zinc-300">{taskLabel.display}</span></>}
                    </div>
                    {(evModel.primaryModel || evModel.fallbackUsed) && <div className="mt-1"><ModelTelemetryBadges info={evModel} compact /></div>}
                  </div>
                  <span className="shrink-0 font-mono text-[10px] text-zinc-400">{formatClockTime(ev.created_at)}</span>
                </button>
              );
            })}
          </div>
        </div>

        <div className="min-h-0 space-y-4 overflow-y-auto p-5 lg:col-span-7">
          <div className="lk-card">
            <div className="mb-3 lk-row-between">
              <h3 className="text-xs font-semibold text-zinc-900 dark:text-zinc-100">{t(`事件 #${snapshot.seq} 状态快照`, `State at #${snapshot.seq}`)}</h3>
              <RunStatusPill status={snapshot.runStatus} />
            </div>

            <div className="mb-4 grid grid-cols-3 gap-2 text-center">
              <StatTile label={t("文件租约", "Leases")} value={Object.keys(snapshot.activeLeases).length} />
              <StatTile label={t("待审批", "Approvals")} value={Object.keys(snapshot.pendingApprovals).length} tone="amber" />
              <StatTile label={t("讨论消息", "Messages")} value={snapshot.discussionCount} tone="indigo" />
            </div>

            <div className="space-y-1.5">
              {Object.values(snapshot.tasks).map((item) => {
                const taskModel = resolveModelDisplay(item);
                const liveTask = taskMap.get(item.id);
                const resolved = liveTask ? resolveReadableTaskTitle(liveTask) : null;
                const display = resolved?.displayTitle ?? item.title;
                const full = resolved?.fullTitle ?? item.title;
                return (
                  <div key={item.id} className="lk-subcard flex items-start justify-between gap-2 px-3 py-2 text-xs">
                    <div className="min-w-0 flex-1">
                      <div className="flex flex-wrap items-center gap-1.5">
                        {liveTask ? (
                          <button type="button" title={t(`点击跳转到任务「${full}」`, `Open task "${full}" in Board`)} onClick={() => store.navigateToTask(item.id, "board")} className="group/jump inline-flex max-w-full items-center gap-1 text-left font-medium text-zinc-900 transition hover:text-indigo-600 dark:text-zinc-100 dark:hover:text-indigo-400">
                            <span className="truncate">{display}</span>
                            <ArrowRight className="h-3 w-3 shrink-0 -rotate-45 opacity-0 transition group-hover/jump:opacity-100" />
                          </button>
                        ) : (
                          <span title={full} className="truncate font-medium text-zinc-900 dark:text-zinc-100">{display}</span>
                        )}
                        <ProviderBadge provider={item.provider as AgentProvider | undefined} />
                      </div>
                      {(taskModel.primaryModel || taskModel.fallbackUsed || taskModel.fallbackReason) && <div className="mt-1"><ModelTelemetryBadges info={taskModel} showReason /></div>}
                      {item.last_progress && <p className="mt-1 truncate text-[10px] text-zinc-400">{item.last_progress}</p>}
                    </div>
                    <TaskStatusPill status={item.status} />
                  </div>
                );
              })}
            </div>
          </div>

          {currentEvent && currentEventModelInfo && (currentEventModelInfo.primaryModel || currentEventModelInfo.fallbackUsed || currentEventModelInfo.fallbackReason) && (
            <div className="lk-card">
              <div className="mb-2 lk-row-between">
                <h4 className="text-xs font-semibold text-zinc-900 dark:text-zinc-100">{t("当前事件模型与回退信息", "Current Event Model & Fallback")} — #{currentEvent.seq}</h4>
                <ProviderBadge provider={currentEventTelemetry?.provider as AgentProvider | undefined} />
              </div>
              <ModelTelemetryBadges info={currentEventModelInfo} showReason />
            </div>
          )}

          {currentEvent && (
            <details className="lk-card group p-0">
              <summary className="lk-row-between cursor-pointer list-none px-4 py-3 text-xs font-medium text-zinc-600 hover:text-zinc-900 dark:text-zinc-400 dark:hover:text-zinc-100">
                <span className="font-mono">{t("事件 JSON", "Event JSON")} — #{currentEvent.seq} {currentEvent.event_type}</span>
                <ChevronDown className="h-3.5 w-3.5 text-zinc-400 transition group-open:rotate-180" />
              </summary>
              <div className="border-t border-zinc-200/80 p-3 dark:border-zinc-800">
                <pre className="overflow-x-auto rounded-xl bg-zinc-950 p-3 font-mono text-[11px] text-zinc-300">{JSON.stringify(currentEvent, null, 2)}</pre>
              </div>
            </details>
          )}
        </div>
      </div>
    </div>
  );
}
