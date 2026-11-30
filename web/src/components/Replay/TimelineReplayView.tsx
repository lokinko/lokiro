import { useEffect, useMemo, useState } from "react";
import {
  ChevronLeft,
  ChevronRight,
  History,
  Pause,
  Play,
  RotateCcw,
} from "lucide-react";
import { replayAuditEvents } from "../../state/auditReducer";
import type { LokiroStore } from "../../state/useLokiroStore";
import { RunStatusPill, TaskStatusPill } from "../shared/StatusBadges";

interface TimelineReplayViewProps {
  store: LokiroStore;
}

export function TimelineReplayView({ store }: TimelineReplayViewProps) {
  const [selectedRunId, setSelectedRunId] = useState<string>("all");
  const [eventFilter, setEventFilter] = useState<string>("");
  const [cursorIdx, setCursorIdx] = useState<number>(
    Math.max(0, store.auditEvents.length - 1)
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
        !(ev.task_id ?? "").toLowerCase().includes(q)
      ) {
        return false;
      }
      return true;
    });
  }, [store.auditEvents, selectedRunId, eventFilter]);

  useEffect(() => {
    setCursorIdx((prev) =>
      filteredEvents.length === 0 ? -1 : Math.min(prev, filteredEvents.length - 1)
    );
  }, [filteredEvents.length]);

  useEffect(() => {
    if (!playing || filteredEvents.length === 0) return;
    if (cursorIdx >= filteredEvents.length - 1) {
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
      store.tasks.map((t) => ({
        id: t.id,
        title: t.title,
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

  return (
    <div className="flex h-full flex-col overflow-hidden bg-slate-50 dark:bg-slate-950">
      {/* Replay Controls Bar */}
      <div className="flex flex-wrap items-center justify-between gap-3 border-b border-slate-200 bg-white px-5 py-3 dark:border-slate-800 dark:bg-slate-950">
        <div className="flex flex-wrap items-center gap-2.5">
          <History className="h-4 w-4 text-indigo-500" />
          <span className="text-sm font-bold text-slate-900 dark:text-white">
            Audit Timeline Replay
          </span>
          <select
            aria-label="Filter by Run"
            value={selectedRunId}
            onChange={(e) => {
              setSelectedRunId(e.target.value);
              setPlaying(false);
            }}
            className="rounded-lg border border-slate-200 bg-slate-50 px-2.5 py-1 font-mono text-xs dark:border-slate-700 dark:bg-slate-900 dark:text-slate-200"
          >
            <option value="all">All Workspace Events</option>
            {store.runs.map((r) => (
              <option key={r.id} value={r.id}>
                Run: {r.id}
              </option>
            ))}
          </select>

          <input
            value={eventFilter}
            onChange={(e) => setEventFilter(e.target.value)}
            placeholder="Filter event_type, actor, task_id..."
            className="w-56 rounded-lg border border-slate-200 bg-slate-50 px-2.5 py-1 text-xs outline-none focus:border-indigo-500 dark:border-slate-700 dark:bg-slate-900 dark:text-white"
          />
        </div>

        {/* Scrubber Transport */}
        <div className="flex items-center gap-1.5">
          <button
            type="button"
            onClick={() => {
              setPlaying(false);
              setCursorIdx(0);
            }}
            title="Reset to start"
            className="rounded-lg border border-slate-200 p-1.5 text-slate-600 hover:bg-slate-100 dark:border-slate-700 dark:text-slate-300 dark:hover:bg-slate-800"
          >
            <RotateCcw className="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            disabled={cursorIdx <= 0}
            onClick={() => {
              setPlaying(false);
              setCursorIdx((i) => Math.max(0, i - 1));
            }}
            title="Step Back"
            className="rounded-lg border border-slate-200 p-1.5 text-slate-600 hover:bg-slate-100 disabled:opacity-40 dark:border-slate-700 dark:text-slate-300 dark:hover:bg-slate-800"
          >
            <ChevronLeft className="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            disabled={filteredEvents.length === 0}
            onClick={() => setPlaying((p) => !p)}
            className="inline-flex items-center gap-1 rounded-lg bg-indigo-600 px-3 py-1.5 text-xs font-semibold text-white hover:bg-indigo-500 disabled:opacity-40"
          >
            {playing ? <Pause className="h-3.5 w-3.5" /> : <Play className="h-3.5 w-3.5" />}
            {playing ? "Pause" : "Play"}
          </button>
          <button
            type="button"
            disabled={cursorIdx >= filteredEvents.length - 1}
            onClick={() => {
              setPlaying(false);
              setCursorIdx((i) => Math.min(filteredEvents.length - 1, i + 1));
            }}
            title="Step Forward"
            className="rounded-lg border border-slate-200 p-1.5 text-slate-600 hover:bg-slate-100 disabled:opacity-40 dark:border-slate-700 dark:text-slate-300 dark:hover:bg-slate-800"
          >
            <ChevronRight className="h-3.5 w-3.5" />
          </button>
          <select
            aria-label="Replay Speed"
            value={speed}
            onChange={(e) => setSpeed(Number(e.target.value) as 1 | 2 | 4)}
            className="rounded-lg border border-slate-200 bg-slate-50 px-2 py-1 font-mono text-xs dark:border-slate-700 dark:bg-slate-900 dark:text-slate-200"
          >
            <option value={1}>1x</option>
            <option value={2}>2x</option>
            <option value={4}>4x</option>
          </select>
        </div>
      </div>

      {/* Slider Row */}
      <div className="flex items-center gap-4 border-b border-slate-200 bg-slate-100/70 px-5 py-2 dark:border-slate-800 dark:bg-slate-900/70">
        <span className="font-mono text-xs font-semibold text-indigo-600 dark:text-indigo-300">
          seq #{currentEvent?.seq ?? 0}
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
        <span className="font-mono text-[11px] text-slate-500">
          {filteredEvents.length === 0 ? 0 : cursorIdx + 1} / {filteredEvents.length} events
        </span>
      </div>

      {/* Split: Event List + Reconstructed State Snapshot & Payload */}
      <div className="grid flex-1 grid-cols-1 overflow-hidden lg:grid-cols-12">
        {/* Ordered Events List */}
        <div className="overflow-y-auto border-r border-slate-200 bg-white lg:col-span-5 dark:border-slate-800 dark:bg-slate-900">
          {filteredEvents.length === 0 && (
            <div className="p-8 text-center text-xs text-slate-500">
              No audit events match this filter.
            </div>
          )}
          <div className="divide-y divide-slate-100 dark:divide-slate-800">
            {filteredEvents.map((ev, idx) => {
              const active = idx === cursorIdx;
              const passed = idx <= cursorIdx;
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
                      ? "bg-indigo-500/15"
                      : passed
                      ? "bg-white hover:bg-slate-50 dark:bg-slate-900 dark:hover:bg-slate-800/70"
                      : "opacity-50 hover:opacity-80"
                  }`}
                >
                  <div className="min-w-0">
                    <div className="flex items-center gap-2">
                      <span className="font-mono text-[10px] font-bold text-indigo-500">
                        #{ev.seq}
                      </span>
                      <span className="truncate font-mono font-semibold text-slate-900 dark:text-white">
                        {ev.event_type}
                      </span>
                    </div>
                    <div className="mt-0.5 truncate font-mono text-[10px] text-slate-500">
                      actor: {ev.actor}
                      {ev.task_id ? ` · task: ${ev.task_id}` : ""}
                    </div>
                  </div>
                  <span className="shrink-0 font-mono text-[10px] text-slate-400">
                    {new Date(ev.created_at).toLocaleTimeString()}
                  </span>
                </button>
              );
            })}
          </div>
        </div>

        {/* Reconstructed State Snapshot & Payload Inspector */}
        <div className="space-y-4 overflow-y-auto p-5 lg:col-span-7">
          {/* Reconstructed State Summary */}
          <div className="rounded-xl border border-slate-200 bg-white p-4 shadow-xs dark:border-slate-800 dark:bg-slate-900">
            <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
              <h3 className="text-xs font-bold uppercase tracking-wider text-slate-500 dark:text-slate-400">
                Reconstructed State at seq #{snapshot.seq}
              </h3>
              <div className="flex items-center gap-2">
                <RunStatusPill status={snapshot.runStatus} />
                <span className="font-mono text-[11px] text-slate-500">
                  Wave {snapshot.currentWave}
                </span>
              </div>
            </div>

            <div className="mb-3 grid grid-cols-3 gap-2 text-center text-xs">
              <div className="rounded-lg border border-slate-200 bg-slate-50 p-2 dark:border-slate-800 dark:bg-slate-950">
                <div className="font-mono text-base font-bold text-slate-900 dark:text-white">
                  {Object.keys(snapshot.activeLeases).length}
                </div>
                <div className="text-[10px] text-slate-500">Active Leases</div>
              </div>
              <div className="rounded-lg border border-slate-200 bg-slate-50 p-2 dark:border-slate-800 dark:bg-slate-950">
                <div className="font-mono text-base font-bold text-slate-900 dark:text-white">
                  {Object.keys(snapshot.pendingApprovals).length}
                </div>
                <div className="text-[10px] text-slate-500">Pending Approvals</div>
              </div>
              <div className="rounded-lg border border-slate-200 bg-slate-50 p-2 dark:border-slate-800 dark:bg-slate-950">
                <div className="font-mono text-base font-bold text-slate-900 dark:text-white">
                  {snapshot.discussionCount}
                </div>
                <div className="text-[10px] text-slate-500">Discussion Msgs</div>
              </div>
            </div>

            <div className="space-y-1.5">
              {Object.values(snapshot.tasks).map((t) => (
                <div
                  key={t.id}
                  className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-slate-100 bg-slate-50/70 px-3 py-1.5 text-xs dark:border-slate-800 dark:bg-slate-950/60"
                >
                  <div className="min-w-0">
                    <span className="font-medium text-slate-900 dark:text-white">{t.title}</span>
                    {t.last_progress && (
                      <p className="truncate text-[10px] text-slate-500">{t.last_progress}</p>
                    )}
                  </div>
                  <TaskStatusPill status={t.status} />
                </div>
              ))}
            </div>
          </div>

          {/* Selected Event Payload Inspector */}
          {currentEvent && (
            <div className="rounded-xl border border-slate-200 bg-white p-4 shadow-xs dark:border-slate-800 dark:bg-slate-900">
              <div className="mb-2 flex items-center justify-between">
                <span className="font-mono text-xs font-bold text-slate-900 dark:text-white">
                  Event Payload — #{currentEvent.seq} {currentEvent.event_type}
                </span>
                <span className="font-mono text-[10px] text-slate-400">
                  {currentEvent.created_at}
                </span>
              </div>
              <pre className="overflow-x-auto rounded-lg border border-slate-200 bg-slate-950 p-3 font-mono text-[11px] text-sky-200 dark:border-slate-800">
                {JSON.stringify(currentEvent, null, 2)}
              </pre>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
