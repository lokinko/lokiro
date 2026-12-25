import { useEffect, useMemo, useRef, useState } from "react";
import { Bot, MessageSquare, Send, Shield, Sparkles } from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import { buildTaskMap, formatRelativeTime } from "../../utils/format";
import { resolveReadableTaskTitle } from "../../utils/taskTitle";
import { EmptyState } from "../shared/ui";

interface DiscussionViewProps { store: LokiroStore; }

export function DiscussionView({ store }: DiscussionViewProps) {
  const { t } = useI18n();
  const [selectedChannelId, setSelectedChannelId] = useState(store.focusedChannelId ?? store.channels[0]?.id ?? "");
  const [draft, setDraft] = useState("");
  const [sending, setSending] = useState(false);
  const composerRef = useRef<HTMLTextAreaElement | null>(null);
  const messagesEndRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => { if (store.focusedChannelId) setSelectedChannelId(store.focusedChannelId); }, [store.focusedChannelId, store.channels]);
  const activeChannel = store.channels.find((c) => c.id === selectedChannelId) ?? store.channels[0] ?? null;

  useEffect(() => {
    if (!activeChannel) return;
    if (selectedChannelId !== activeChannel.id) setSelectedChannelId(activeChannel.id);
    void store.loadChannelMessages(activeChannel.id);
  }, [activeChannel?.id, store.focusedChannelId]);

  useEffect(() => {
    const el = composerRef.current;
    if (el) { el.style.height = "auto"; el.style.height = `${Math.min(el.scrollHeight, 140)}px`; }
  }, [draft]);

  const messages = activeChannel ? (store.messagesByChannel[activeChannel.id] ?? []) : [];
  const taskMap = useMemo(() => buildTaskMap(store.tasks), [store.tasks]);
  const taskLabel = (id: string) => {
    const tk = taskMap.get(id);
    if (!tk) return { display: id, full: id };
    const r = resolveReadableTaskTitle(tk);
    return { display: r.displayTitle, full: r.fullTitle };
  };

  const submitMessage = async () => {
    if (!activeChannel || !draft.trim() || sending) return;
    setSending(true);
    try {
      await store.postHumanDirective(activeChannel.id, draft.trim());
      setDraft("");
      window.setTimeout(() => messagesEndRef.current?.scrollIntoView({ behavior: "smooth", block: "end" }), 40);
    } catch (err) { store.notify("error", err instanceof Error ? err.message : t("发送消息失败", "Failed to send message")); }
    finally { setSending(false); }
  };

  return (
    <div className="flex h-full flex-col overflow-hidden md:flex-row">
      <aside className="flex w-full shrink-0 flex-col border-b border-zinc-200 bg-white md:w-64 md:border-b-0 md:border-r dark:border-zinc-800 dark:bg-zinc-900">
        <div className="lk-row-between border-b border-zinc-200 px-3.5 py-2.5 md:py-3 dark:border-zinc-800">
          <span className="lk-heading text-xs">{t("讨论频道", "Channels")}</span>
          <span className="lk-muted font-mono">{store.channels.length}</span>
        </div>
        <div className="flex gap-1.5 overflow-x-auto p-2 md:flex-1 md:flex-col md:space-y-1 md:overflow-x-hidden md:overflow-y-auto">
          {store.channels.length === 0 && <div className="lk-muted px-2 py-2 md:p-6 md:text-center">{t("启动运行后将自动创建协作频道。", "Channels appear when a workflow run starts.")}</div>}
          {store.channels.map((ch) => {
            const count = (store.messagesByChannel[ch.id] ?? []).filter((m) => m.sender_type === "agent").length;
            const ratio = ch.message_budget > 0 ? Math.min(100, (count / ch.message_budget) * 100) : 0;
            return (
              <button key={ch.id} type="button" onClick={() => { setSelectedChannelId(ch.id); store.setFocusedChannelId(ch.id); }} className={`w-48 shrink-0 rounded-xl px-3 py-2 text-left transition md:w-full md:py-2.5 ${activeChannel?.id === ch.id ? "bg-zinc-100 dark:bg-zinc-800" : "hover:bg-zinc-50 dark:hover:bg-zinc-800"}`}>
                <div className="lk-row-between flex-nowrap">
                  <span className="truncate font-mono text-xs font-medium lk-tx-strong">#{ch.name}</span>
                  <span className="lk-mono-2xs text-zinc-400">{count}/{ch.message_budget}</span>
                </div>
                <p className="lk-muted mt-0.5 line-clamp-1">{ch.topic}</p>
                <div className="mt-2 h-1 w-full overflow-hidden rounded-full bg-zinc-200 dark:bg-zinc-800">
                  <div className={`h-full rounded-full transition-all ${ratio >= 90 ? "bg-rose-500" : ratio >= 70 ? "bg-amber-500" : "bg-indigo-500"}`} style={{ width: `${ratio}%` }} />
                </div>
              </button>
            );
          })}
        </div>
      </aside>

      <div className="flex flex-1 flex-col overflow-hidden bg-zinc-50 dark:bg-zinc-950">
        {activeChannel ? (
          <>
            <div className="lk-toolbar py-3">
              <div className="min-w-0">
                <div className="lk-row">
                  <span className="lk-heading font-mono">#{activeChannel.name}</span>
                  <span className="lk-badge bg-zinc-100 font-mono text-zinc-500 dark:bg-zinc-900 dark:text-zinc-400">{messages.filter((m) => m.sender_type === "agent").length}/{activeChannel.message_budget ?? 20} {t("条消息", "msgs")}</span>
                </div>
                <p className="lk-muted mt-0.5 truncate">{activeChannel.topic}</p>
              </div>
              {activeChannel.participant_task_ids.length > 0 && (
                <div className="flex flex-wrap gap-1">
                  {activeChannel.participant_task_ids.map((tid) => {
                    const lb = taskLabel(tid);
                    return <button key={tid} type="button" title={t(`点击跳转到任务「${lb.full}」`, `Open task "${lb.full}" in Board`)} onClick={() => store.navigateToTask(tid, "board")} className="lk-pill max-w-[200px] truncate transition hover:border-indigo-300 hover:bg-indigo-500/20 hover:text-indigo-700 dark:hover:text-indigo-300">{lb.display}</button>;
                  })}
                </div>
              )}
            </div>

            <div className="flex-1 overflow-y-auto p-5">
              <div className="mx-auto max-w-3xl space-y-3">
                {messages.map((msg) => {
                  const isHuman = msg.sender_type === "human_director";
                  const isSystem = msg.sender_type === "system";
                  const lb = msg.task_id ? taskLabel(msg.task_id) : null;
                  return (
                    <div key={msg.id} className={`lk-card p-3.5 ${isHuman ? "border-amber-300 bg-amber-50 dark:border-amber-500/30 dark:bg-amber-500/10" : isSystem ? "border-zinc-200 bg-zinc-100 dark:border-zinc-800 dark:bg-zinc-900" : ""}`}>
                      <div className="lk-row-between mb-1.5 flex-nowrap">
                        <div className="lk-row min-w-0 flex-wrap">
                          {isHuman ? <span className="lk-badge bg-amber-500/10 text-[11px] font-semibold text-amber-800 dark:text-amber-300"><Sparkles className="h-3 w-3" />{t("人工主管", "Director")}</span>
                            : isSystem ? <span className="lk-badge bg-zinc-200 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-400"><Shield className="h-3 w-3" />{t("系统", "System")}</span>
                            : <span className="lk-row gap-1 text-xs font-semibold lk-tx-strong"><Bot className="h-3.5 w-3.5 text-indigo-500" />{msg.sender_name}</span>}
                          {msg.task_id && lb && <button type="button" title={t(`点击跳转到任务「${lb.full}」`, `Open task "${lb.full}" in Board`)} onClick={() => store.navigateToTask(msg.task_id!, "board")} className="lk-pill max-w-[240px] truncate border-transparent bg-transparent hover:bg-indigo-500/20 hover:text-indigo-700 dark:hover:text-indigo-300">{lb.display}</button>}
                        </div>
                        <span className="lk-muted shrink-0 text-[10px]">{formatRelativeTime(msg.created_at)}</span>
                      </div>
                      <p className="whitespace-pre-wrap break-words text-xs leading-relaxed lk-tx">{msg.content}</p>
                    </div>
                  );
                })}
                <div ref={messagesEndRef} />
              </div>
            </div>

            <form onSubmit={(e) => { e.preventDefault(); void submitMessage(); }} className="border-t border-zinc-200 bg-white px-5 py-3.5 dark:border-zinc-800 dark:bg-zinc-900">
              <div className="mx-auto max-w-3xl">
                <div className="flex items-end gap-2">
                  <textarea ref={composerRef} rows={1} value={draft} onChange={(e) => setDraft(e.target.value)} onKeyDown={(e) => { if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) { e.preventDefault(); void submitMessage(); } }} placeholder={t("发送人工指令引导或解除智能体阻塞...", "Send a director message to steer or unblock agents...")} className="lk-input max-h-[140px] min-h-[38px] flex-1 resize-none rounded-xl px-3.5 py-2 leading-relaxed" />
                  <button type="submit" disabled={!draft.trim() || sending} className="lk-btn-primary h-[38px] shrink-0 rounded-xl bg-zinc-900 px-4 hover:bg-zinc-800 dark:bg-zinc-100 dark:text-zinc-950 dark:hover:bg-white"><Send className="h-3.5 w-3.5" />{t("发送", "Send")}</button>
                </div>
                <div className="lk-row-between mt-1.5 text-[10px] text-zinc-400">
                  <span>{t("人工主管消息不受智能体消息预算限制。", "Director messages bypass agent message budgets.")}</span>
                  <span>{t("Enter 发送 · Shift+Enter 换行", "Enter to send · Shift+Enter for newline")}</span>
                </div>
              </div>
            </form>
          </>
        ) : <div className="flex flex-1 items-center justify-center p-6"><EmptyState icon={<MessageSquare className="h-6 w-6" />} title={t("选择一个频道查看协作讨论", "Select a channel to view discussions")} /></div>}
      </div>
    </div>
  );
}
