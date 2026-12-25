import { useEffect, useMemo, useRef, useState } from "react";
import { ArrowRight, ChevronDown, ChevronLeft, ChevronRight, GitFork, HelpCircle, Link2, ListOrdered, MessageSquare, Pause, Pencil, Play, RotateCcw } from "lucide-react";
import { useI18n } from "../../i18n";
import { replayAuditEvents } from "../../state/auditReducer";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { AgentProvider, AuditEvent } from "../../types";
import { formatClockTime } from "../../utils/format";
import { isEditableElement } from "../../utils/keyboardNav";
import { extractModelTelemetryFromEvent, resolveModelDisplay } from "../../utils/modelPresets";
import { isDialogueAuditEvent, normalizeExecutionMode, parseDialogueEventSummary } from "../../utils/runMode";
import { resolveReadableTaskTitle } from "../../utils/taskTitle";
import { DiffViewer } from "../shared/DiffViewer";
import { ModelTelemetryBadges, ProviderBadge, RunStatusPill, TaskStatusPill } from "../shared/StatusBadges";
import { EmptyState, StatTile } from "../shared/ui";

interface TimelineReplayViewProps { store: LokiroStore; }
const hasModelInfo = (m: ReturnType<typeof resolveModelDisplay> | null) => Boolean(m && (m.primaryModel || m.fallbackUsed || m.fallbackReason));

function dialogueEventTone(eventType: string): string {
  switch (eventType) {
    case "run.execution_mode_changed":
      return "border-indigo-300/70 bg-indigo-500/10 text-indigo-700 dark:border-indigo-500/40 dark:text-indigo-300";
    case "dialogue.triage_evaluated":
      return "border-sky-300/70 bg-sky-500/10 text-sky-700 dark:border-sky-500/40 dark:text-sky-300";
    case "dialogue.clarification_replied":
      return "border-emerald-300/70 bg-emerald-500/10 text-emerald-700 dark:border-emerald-500/40 dark:text-emerald-300";
    case "dialogue.context_appended":
      return "border-teal-300/70 bg-teal-500/10 text-teal-700 dark:border-teal-500/40 dark:text-teal-300";
    case "dialogue.task_adjusted":
      return "border-violet-300/70 bg-violet-500/10 text-violet-700 dark:border-violet-500/40 dark:text-violet-300";
    case "dialogue.escalated":
      return "border-amber-400/80 bg-amber-500/15 text-amber-800 dark:border-amber-500/45 dark:text-amber-200";
    default:
      return "border-zinc-200 bg-zinc-100 text-zinc-700 dark:border-zinc-700 dark:bg-zinc-800 dark:text-zinc-300";
  }
}

export function TimelineReplayView({ store }: TimelineReplayViewProps) {
  const { t, executionModeLabel, dialogueActionLabel, auditEventLabel } = useI18n();
  const [ctrl, setCtrl] = useState({ runId: "all", filter: "", playing: false, speed: 1 as 1 | 2 | 4 });
  const [cursorIdx, setCursorIdx] = useState(store.auditEvents.length ? store.auditEvents.length - 1 : -1);
  const rowRefs = useRef<Map<number, HTMLButtonElement>>(new Map());
  const patchCtrl = (p: Partial<typeof ctrl>) => setCtrl((prev) => ({ ...prev, ...p }));

  const taskLookup = useMemo(() => new Map(store.tasks.map((tk) => { const r = resolveReadableTaskTitle(tk); return [tk.id, { display: r.displayTitle, full: r.fullTitle }] as const; })), [store.tasks]);
  const filteredEvents = useMemo(() => {
    const q = ctrl.filter.trim().toLowerCase();
    return store.auditEvents.filter((ev) => (ctrl.runId === "all" || ev.run_id === ctrl.runId) && (!q || [ev.event_type, auditEventLabel(ev.event_type), ev.actor, ev.task_id ?? "", ev.task_id ? (taskLookup.get(ev.task_id)?.full ?? "") : "", JSON.stringify(ev.payload ?? {})].some((s) => s.toLowerCase().includes(q))));
  }, [store.auditEvents, ctrl.runId, ctrl.filter, taskLookup, auditEventLabel]);

  useEffect(() => { setCursorIdx((p) => (!filteredEvents.length ? -1 : p < 0 ? filteredEvents.length - 1 : Math.min(p, filteredEvents.length - 1))); }, [filteredEvents.length]);
  useEffect(() => { if (cursorIdx >= 0) rowRefs.current.get(cursorIdx)?.scrollIntoView({ behavior: "smooth", block: "nearest" }); }, [cursorIdx]);
  useEffect(() => {
    if (!ctrl.playing) return;
    if (!filteredEvents.length || cursorIdx >= filteredEvents.length - 1) { patchCtrl({ playing: false }); return; }
    const timer = window.setTimeout(() => setCursorIdx((i) => Math.min(filteredEvents.length - 1, i + 1)), Math.round(900 / ctrl.speed));
    return () => window.clearTimeout(timer);
  }, [ctrl.playing, ctrl.speed, cursorIdx, filteredEvents.length]);

  const stepTo = (idx: number) => { patchCtrl({ playing: false }); setCursorIdx(idx); };
  const togglePlay = () => { if (filteredEvents.length) setCtrl((p) => (!p.playing && cursorIdx >= filteredEvents.length - 1 ? (setCursorIdx(0), { ...p, playing: filteredEvents.length > 1 }) : { ...p, playing: !p.playing })); };

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey || e.isComposing || !filteredEvents.length || isEditableElement(e.target) || document.querySelector('[role="dialog"]')) return;
      const max = filteredEvents.length - 1;
      const actions: Record<string, () => void> = { " ": togglePlay, ArrowLeft: () => stepTo(Math.max(0, cursorIdx - 1)), ArrowRight: () => stepTo(Math.min(max, cursorIdx + 1)), Home: () => stepTo(0), End: () => stepTo(max) };
      if (actions[e.key]) { e.preventDefault(); actions[e.key](); }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [cursorIdx, filteredEvents.length]);

  const snapshot = useMemo(() => replayAuditEvents(store.tasks.map((i) => ({ id: i.id, title: i.title, status: "backlog" as const })), filteredEvents, cursorIdx), [store.tasks, filteredEvents, cursorIdx]);
  const currentEvent = cursorIdx >= 0 && cursorIdx < filteredEvents.length ? filteredEvents[cursorIdx] : null;
  const currentTelemetry = currentEvent ? extractModelTelemetryFromEvent(currentEvent) : null;
  const currentModelInfo = currentTelemetry ? resolveModelDisplay(currentTelemetry) : null;
  const currentDialogueSummary = useMemo(() => (currentEvent ? parseDialogueEventSummary(currentEvent) : null), [currentEvent]);
  const resolveTaskLabel = (id?: string | null) => {
    if (!id) return null;
    const f = taskLookup.get(id);
    if (f) return { display: f.display, full: `${f.full} (${id})` };
    const snap = snapshot.tasks[id]?.title;
    return { display: snap || id, full: snap && snap !== id ? `${snap} (${id})` : id };
  };
  const empty = filteredEvents.length === 0;

  const summarizeSpecialEvent = (ev: AuditEvent): string | null => {
    if (ev.event_type === "run.execution_mode_changed") {
      const prevMode = ev.payload?.previous_execution_mode
        ? executionModeLabel(normalizeExecutionMode(ev.payload.previous_execution_mode))
        : null;
      const nextMode = executionModeLabel(normalizeExecutionMode(ev.payload?.execution_mode));
      return prevMode ? `${prevMode} → ${nextMode}` : nextMode;
    }
    const dlg = parseDialogueEventSummary(ev);
    if (!dlg) return null;
    if (dlg.event_type === "dialogue.triage_evaluated") {
      return `${dialogueActionLabel(dlg.action)}${dlg.reason ? ` · ${dlg.reason}` : ""}`;
    }
    if (dlg.event_type === "dialogue.clarification_replied") {
      return dlg.reply ?? dlg.summary ?? dlg.reason ?? t("已同窗回复模型反问", "Clarification replied in window");
    }
    if (dlg.event_type === "dialogue.context_appended") {
      return dlg.note ?? dlg.summary ?? dlg.reason ?? t("增量补充上下文至下步任务", "Appended incremental context");
    }
    if (dlg.event_type === "dialogue.task_adjusted") {
      return dlg.reason ?? dlg.summary ?? t("自动调整下步任务内容", "Auto-adjusted next task content");
    }
    if (dlg.event_type === "dialogue.escalated") {
      const qCount = dlg.questions?.length ?? 0;
      const prefix = qCount > 0 ? t(`${qCount} 个反问待答`, `${qCount} question(s)`) : t("人工澄清", "Human clarification");
      return dlg.reason ? `${prefix} · ${dlg.reason}` : dlg.summary ?? prefix;
    }
    return null;
  };

  return (
    <div className="flex h-full flex-col overflow-hidden bg-zinc-50 dark:bg-zinc-950">
      <div className="lk-toolbar">
        <div className="lk-row flex-wrap">
          <select aria-label={t("按运行筛选", "Filter by Run")} value={ctrl.runId} onChange={(e) => patchCtrl({ runId: e.target.value, playing: false })} className="lk-input w-auto font-mono">
            <option value="all">{t("全部运行", "All Runs")}</option>
            {store.runs.map((r) => <option key={r.id} value={r.id}>{r.id}</option>)}
          </select>
          <input value={ctrl.filter} onChange={(e) => patchCtrl({ filter: e.target.value, playing: false })} placeholder={t("筛选事件或任务...", "Filter events or tasks...")} className="lk-input w-48" />
        </div>
        <div className="lk-row flex-wrap gap-1.5">
          <span className="mr-1 hidden text-[10px] text-zinc-400 xl:inline">{t("Space 播放 · ←/→ 单步 · Home/End 起止", "Space play · ←/→ step · Home/End bounds")}</span>
          <button type="button" disabled={empty || cursorIdx <= 0} onClick={() => stepTo(0)} aria-label={t("重置到起点", "Reset")} title={t("重置到起点 (Home)", "Reset (Home)")} className="lk-icon-btn"><RotateCcw className="h-3.5 w-3.5" /></button>
          <button type="button" disabled={empty || cursorIdx <= 0} onClick={() => stepTo(Math.max(0, cursorIdx - 1))} aria-label={t("上一步", "Step Back")} title={t("上一步 (←)", "Step Back (←)")} className="lk-icon-btn"><ChevronLeft className="h-3.5 w-3.5" /></button>
          <button type="button" disabled={empty} onClick={togglePlay} title={t("播放 / 暂停 (Space)", "Play / Pause (Space)")} className="lk-btn-primary bg-zinc-900 py-1 hover:bg-zinc-800 dark:bg-zinc-100 dark:text-zinc-950 dark:hover:bg-white">{ctrl.playing ? <Pause className="h-3 w-3" /> : <Play className="h-3 w-3" />}{ctrl.playing ? t("暂停", "Pause") : t("播放", "Play")}</button>
          <button type="button" disabled={empty || cursorIdx >= filteredEvents.length - 1} onClick={() => stepTo(Math.min(filteredEvents.length - 1, cursorIdx + 1))} aria-label={t("下一步", "Step Forward")} title={t("下一步 (→)", "Step Forward (→)")} className="lk-icon-btn"><ChevronRight className="h-3.5 w-3.5" /></button>
          <select aria-label={t("播放速度", "Replay Speed")} value={ctrl.speed} onChange={(e) => patchCtrl({ speed: Number(e.target.value) as 1 | 2 | 4 })} className="lk-input w-auto font-mono"><option value={1}>1x</option><option value={2}>2x</option><option value={4}>4x</option></select>
        </div>
      </div>

      <div className="lk-row gap-4 border-b border-zinc-200 bg-zinc-100 px-5 py-2 dark:border-zinc-800 dark:bg-zinc-900">
        <span className="lk-mono-xs font-medium text-indigo-600 dark:text-indigo-400">#{currentEvent?.seq ?? 0}</span>
        <input type="range" min={0} max={Math.max(0, filteredEvents.length - 1)} value={Math.max(0, cursorIdx)} disabled={empty} onChange={(e) => stepTo(Number(e.target.value))} className="flex-1 accent-indigo-600" />
        <span className="lk-muted font-mono">{empty ? 0 : cursorIdx + 1} / {filteredEvents.length}</span>
      </div>

      <div className="grid flex-1 grid-cols-1 grid-rows-[minmax(0,1fr)_minmax(0,1fr)] overflow-hidden lg:grid-cols-12 lg:grid-rows-1">
        <div className="min-h-0 overflow-y-auto border-b border-zinc-200 bg-white lg:col-span-5 lg:border-b-0 lg:border-r dark:border-zinc-800 dark:bg-zinc-900">
          {empty && <div className="p-6"><EmptyState title={t("暂无匹配的审计事件。", "No matching audit events.")} /></div>}
          <div className="divide-y divide-zinc-100 dark:divide-zinc-800">
            {filteredEvents.map((ev, idx) => {
              const evModel = resolveModelDisplay(extractModelTelemetryFromEvent(ev));
              const lb = resolveTaskLabel(ev.task_id);
              const isSpecial = ev.event_type === "run.execution_mode_changed" || isDialogueAuditEvent(ev.event_type);
              const specialLine = isSpecial ? summarizeSpecialEvent(ev) : null;
              return (
                <button key={ev.id} ref={(el) => { if (el) rowRefs.current.set(idx, el); else rowRefs.current.delete(idx); }} type="button" onClick={() => stepTo(idx)} className={`flex w-full items-start justify-between gap-2 px-4 py-2.5 text-left text-xs transition ${idx === cursorIdx ? "bg-indigo-500/10 ring-1 ring-inset ring-indigo-500/30" : idx <= cursorIdx ? "hover:bg-zinc-50 dark:hover:bg-zinc-800" : "opacity-45 hover:opacity-80"}`}>
                  <div className="min-w-0 flex-1">
                    <div className="lk-row flex-wrap gap-1.5">
                      <span className="lk-mono-2xs font-semibold text-indigo-500">#{ev.seq}</span>
                      {isSpecial ? (
                        <span className={`inline-flex items-center gap-1 rounded-md border px-1.5 py-0.25 text-[10px] font-semibold ${dialogueEventTone(ev.event_type)}`}>
                          {ev.event_type === "run.execution_mode_changed" ? <ListOrdered className="h-2.5 w-2.5" /> : ev.event_type === "dialogue.escalated" ? <HelpCircle className="h-2.5 w-2.5" /> : ev.event_type === "dialogue.task_adjusted" ? <Pencil className="h-2.5 w-2.5" /> : <MessageSquare className="h-2.5 w-2.5" />}
                          <span>{auditEventLabel(ev.event_type)}</span>
                        </span>
                      ) : (
                        <span className="truncate font-mono font-medium lk-tx-strong">{ev.event_type}</span>
                      )}
                    </div>
                    {specialLine && <p className="mt-1 line-clamp-1 text-[11px] lk-tx">{specialLine}</p>}
                    <div className="lk-row mt-0.5 gap-1 truncate text-[10px] text-zinc-400"><span className="shrink-0 font-mono">{ev.actor}</span>{lb && <><span>·</span><span title={lb.full} className="truncate lk-tx">{lb.display}</span></>}</div>
                    {(evModel.primaryModel || evModel.fallbackUsed) && <div className="mt-1"><ModelTelemetryBadges info={evModel} compact /></div>}
                  </div>
                  <span className="shrink-0 lk-mono-2xs text-zinc-400">{formatClockTime(ev.created_at)}</span>
                </button>
              );
            })}
          </div>
        </div>
        <div className="min-h-0 space-y-4 overflow-y-auto p-5 lg:col-span-7">
          <div className="lk-card">
            <div className="lk-row-between mb-3">
              <h3 className="lk-heading text-xs">{t(`事件 #${snapshot.seq} 状态快照`, `State at #${snapshot.seq}`)}</h3>
              <div className="flex flex-wrap items-center gap-1.5">
                <span className={`lk-badge border ${snapshot.executionMode === "sequential_single_window" ? "border-indigo-300/70 bg-indigo-500/10 text-indigo-700 dark:border-indigo-500/40 dark:text-indigo-300" : "border-teal-300/70 bg-teal-500/10 text-teal-700 dark:border-teal-500/40 dark:text-teal-300"}`}>
                  {snapshot.executionMode === "sequential_single_window" ? <ListOrdered className="h-3 w-3" /> : <GitFork className="h-3 w-3" />}
                  <span>{executionModeLabel(snapshot.executionMode)}</span>
                </span>
                {snapshot.singleWindowConversationId && (
                  <span title={snapshot.singleWindowConversationId} className="lk-badge border border-indigo-200 bg-white font-mono text-indigo-700 dark:border-indigo-500/35 dark:bg-zinc-900 dark:text-indigo-300">
                    <Link2 className="h-2.5 w-2.5" />#{snapshot.singleWindowConversationId.slice(0, 8)}
                  </span>
                )}
                <RunStatusPill status={snapshot.runStatus} />
              </div>
            </div>
            <div className="mb-4 grid grid-cols-2 gap-2 text-center sm:grid-cols-4">
              <StatTile label={t("文件租约", "Leases")} value={Object.keys(snapshot.activeLeases).length} />
              <StatTile label={t("待审批", "Approvals")} value={Object.keys(snapshot.pendingApprovals).length} tone="amber" />
              <StatTile label={t("讨论消息", "Messages")} value={snapshot.discussionCount} tone="indigo" />
              <StatTile label={t("对话研判", "Dialogue")} value={snapshot.dialogueEvents.length} tone="indigo" />
            </div>
            <div className="space-y-1.5">
              {Object.values(snapshot.tasks).map((item) => {
                const taskModel = resolveModelDisplay(item);
                const live = taskLookup.get(item.id);
                const [display, full] = [live?.display ?? item.title, live?.full ?? item.title];
                const notesCount = item.incrementalDialogueNotes?.length ?? 0;
                const adjCount = item.dialogueAdjustments?.length ?? 0;
                const rounds = item.dialogueClarificationRounds ?? 0;
                const hasPendingQ = Boolean(item.pendingClarificationQuestions?.length);
                return (
                  <div key={item.id} className="lk-subcard flex items-start justify-between gap-2 px-3 py-2 text-xs">
                    <div className="min-w-0 flex-1">
                      <div className="lk-row flex-wrap gap-1.5">
                        {live ? <button type="button" title={t(`点击跳转到任务「${full}」`, `Open task "${full}" in Board`)} onClick={() => store.navigateToTask(item.id, "board")} className="group/jump inline-flex max-w-full items-center gap-1 text-left font-medium text-zinc-900 transition hover:text-indigo-600 dark:text-zinc-100 dark:hover:text-indigo-400"><span className="truncate">{display}</span><ArrowRight className="lk-ico-xs -rotate-45 opacity-0 transition group-hover/jump:opacity-100" /></button> : <span title={full} className="truncate font-medium lk-tx-strong">{display}</span>}
                        <ProviderBadge provider={item.provider as AgentProvider | undefined} />
                        {item.singleWindowConversationId && (
                          <span title={item.singleWindowConversationId} className="rounded bg-indigo-500/10 px-1.5 py-0.25 font-mono text-[9px] text-indigo-700 dark:text-indigo-300">
                            {t("同窗", "1-Win")} #{item.singleWindowConversationId.slice(0, 6)}
                          </span>
                        )}
                        {notesCount > 0 && (
                          <span className="rounded bg-teal-500/12 px-1.5 py-0.25 text-[9px] font-medium text-teal-700 dark:text-teal-300">
                            +{notesCount} {t("补充", "note")}
                          </span>
                        )}
                        {adjCount > 0 && (
                          <span className="rounded bg-violet-500/12 px-1.5 py-0.25 text-[9px] font-medium text-violet-700 dark:text-violet-300">
                            {t(`已调 (${adjCount})`, `Adj (${adjCount})`)}
                          </span>
                        )}
                        {rounds > 0 && (
                          <span className="rounded bg-sky-500/12 px-1.5 py-0.25 text-[9px] font-medium text-sky-700 dark:text-sky-300">
                            {t(`澄清 ${rounds} 轮`, `${rounds} clarified`)}
                          </span>
                        )}
                        {hasPendingQ && (
                          <span className="rounded bg-amber-500/15 px-1.5 py-0.25 text-[9px] font-semibold text-amber-800 dark:text-amber-200">
                            {t("反问待澄清", "Clarification")}
                          </span>
                        )}
                      </div>
                      {hasModelInfo(taskModel) && <div className="mt-1"><ModelTelemetryBadges info={taskModel} showReason /></div>}
                      {item.last_progress && <p className="mt-1 truncate text-[10px] text-zinc-400">{item.last_progress}</p>}
                    </div>
                    <TaskStatusPill status={item.status} />
                  </div>
                );
              })}
            </div>
          </div>
          {currentEvent && currentEvent.event_type === "run.execution_mode_changed" && (
            <div className="lk-card space-y-2">
              <div className="lk-row-between">
                <h4 className="inline-flex items-center gap-1.5 text-xs font-semibold text-indigo-700 dark:text-indigo-300">
                  <ListOrdered className="h-3.5 w-3.5" />{auditEventLabel(currentEvent.event_type)} — #{currentEvent.seq}
                </h4>
                <span className="lk-mono-2xs text-zinc-400">{currentEvent.actor}</span>
              </div>
              <div className="lk-row flex-wrap text-xs lk-tx">
                {Boolean(currentEvent.payload?.previous_execution_mode) && (
                  <>
                    <span className="rounded-md bg-zinc-100 px-2 py-0.5 font-medium dark:bg-zinc-800">{executionModeLabel(normalizeExecutionMode(currentEvent.payload.previous_execution_mode))}</span>
                    <ArrowRight className="h-3.5 w-3.5 text-zinc-400" />
                  </>
                )}
                <span className="rounded-md bg-indigo-500/15 px-2 py-0.5 font-semibold text-indigo-700 dark:text-indigo-300">{executionModeLabel(normalizeExecutionMode(currentEvent.payload?.execution_mode))}</span>
              </div>
            </div>
          )}

          {currentEvent && currentDialogueSummary && (
            <div className="lk-card space-y-2.5 text-xs">
              <div className="lk-row-between">
                <div className="flex flex-wrap items-center gap-1.5">
                  <span className={`inline-flex items-center gap-1 rounded-md border px-2 py-0.5 text-[11px] font-semibold ${dialogueEventTone(currentDialogueSummary.event_type)}`}>{auditEventLabel(currentDialogueSummary.event_type)}</span>
                  {currentDialogueSummary.action && <span className="rounded-md bg-zinc-100 px-2 py-0.5 text-[11px] font-medium lk-tx dark:bg-zinc-800">{dialogueActionLabel(currentDialogueSummary.action)}</span>}
                </div>
                {currentDialogueSummary.conversation_id && (
                  <span className="inline-flex items-center gap-1 lk-mono-2xs text-indigo-600 dark:text-indigo-300"><Link2 className="h-3 w-3" />{currentDialogueSummary.conversation_id}</span>
                )}
              </div>
              {(currentDialogueSummary.source_task_id || currentDialogueSummary.target_task_id) && (
                <div className="lk-row flex-wrap gap-1.5 text-[11px] lk-tx-sub">
                  {currentDialogueSummary.source_task_id && <span>{t("来源：", "Source: ")}<span className="font-medium lk-tx-strong">{resolveTaskLabel(currentDialogueSummary.source_task_id)?.display ?? currentDialogueSummary.source_task_id}</span></span>}
                  {currentDialogueSummary.source_task_id && currentDialogueSummary.target_task_id && currentDialogueSummary.source_task_id !== currentDialogueSummary.target_task_id && <ArrowRight className="h-3 w-3 text-zinc-400" />}
                  {currentDialogueSummary.target_task_id && currentDialogueSummary.target_task_id !== currentDialogueSummary.source_task_id && <span>{t("目标：", "Target: ")}<span className="font-medium lk-tx-strong">{resolveTaskLabel(currentDialogueSummary.target_task_id)?.display ?? currentDialogueSummary.target_task_id}</span></span>}
                </div>
              )}
              {currentDialogueSummary.reason && <p className="leading-relaxed lk-tx"><span className="font-semibold">{t("研判/理由：", "Rationale: ")}</span>{currentDialogueSummary.reason}</p>}
              {currentDialogueSummary.summary && currentDialogueSummary.summary !== currentDialogueSummary.reason && <p className="leading-relaxed lk-tx-sub">{currentDialogueSummary.summary}</p>}
              {currentDialogueSummary.note && (
                <div className="rounded-lg border border-teal-200/80 bg-teal-500/8 p-2.5 text-[11px] leading-relaxed text-teal-950 dark:border-teal-500/30 dark:text-teal-100">
                  <div className="mb-1 font-semibold">{t("增量上下文补充", "Appended Incremental Context")}</div>
                  <p className="whitespace-pre-wrap break-words">{currentDialogueSummary.note}</p>
                </div>
              )}
              {currentDialogueSummary.reply && (
                <div className="rounded-lg border border-emerald-200/80 bg-emerald-500/8 p-2.5 text-[11px] leading-relaxed text-emerald-950 dark:border-emerald-500/30 dark:text-emerald-100">
                  <div className="mb-1 font-semibold">{t("同窗澄清答复", "In-Window Clarification Reply")}</div>
                  <p className="whitespace-pre-wrap break-words">{currentDialogueSummary.reply}</p>
                </div>
              )}
              {currentDialogueSummary.questions && currentDialogueSummary.questions.length > 0 && (
                <div className="rounded-lg border border-amber-300/70 bg-amber-50/80 p-2.5 text-[11px] text-amber-950 dark:border-amber-500/35 dark:bg-amber-950/30 dark:text-amber-100">
                  <div className="mb-1 font-semibold">{t("模型反问清单", "Model Questions")}</div>
                  <ol className="list-decimal space-y-1 pl-4">{currentDialogueSummary.questions.map((q, idx) => <li key={idx}>{q}</li>)}</ol>
                </div>
              )}
              {currentDialogueSummary.previous_description && currentDialogueSummary.adjusted_description && (
                <DiffViewer before={currentDialogueSummary.previous_description} after={currentDialogueSummary.adjusted_description} beforeLabel={t("调整前原文", "Original")} afterLabel={t("调整后内容", "Adjusted")} />
              )}
            </div>
          )}

          {currentEvent && hasModelInfo(currentModelInfo) && currentModelInfo && (
            <div className="lk-card">
              <div className="lk-row-between mb-2"><h4 className="lk-heading text-xs">{t("当前事件模型与回退信息", "Current Event Model & Fallback")} — #{currentEvent.seq}</h4><ProviderBadge provider={currentTelemetry?.provider as AgentProvider | undefined} /></div>
              <ModelTelemetryBadges info={currentModelInfo} showReason />
            </div>
          )}
          {currentEvent && (
            <details className="lk-card group p-0">
              <summary className="lk-row-between cursor-pointer list-none px-4 py-3 text-xs font-medium text-zinc-600 hover:text-zinc-900 dark:text-zinc-400 dark:hover:text-zinc-100"><span className="font-mono">{t("事件 JSON", "Event JSON")} — #{currentEvent.seq} {currentEvent.event_type}</span><ChevronDown className="h-3.5 w-3.5 text-zinc-400 transition group-open:rotate-180" /></summary>
              <div className="border-t border-zinc-200 p-3 dark:border-zinc-800"><pre className="overflow-x-auto rounded-xl bg-zinc-950 p-3 lk-mono-xs text-zinc-300">{JSON.stringify(currentEvent, null, 2)}</pre></div>
            </details>
          )}
        </div>
      </div>
    </div>
  );
}
