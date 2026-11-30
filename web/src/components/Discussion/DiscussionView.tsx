import { useEffect, useState } from "react";
import { Bot, Crown, MessageSquare, Send, Shield } from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import { formatRelativeTime } from "../../utils/diff";

interface DiscussionViewProps {
  store: LokiroStore;
}

export function DiscussionView({ store }: DiscussionViewProps) {
  const { t } = useI18n();
  const [selectedChannelId, setSelectedChannelId] = useState<string>(
    store.channels[0]?.id ?? ""
  );
  const [draft, setDraft] = useState("");
  const [sending, setSending] = useState(false);

  const activeChannel =
    store.channels.find((c) => c.id === selectedChannelId) ?? store.channels[0] ?? null;

  useEffect(() => {
    if (!activeChannel) return;
    setSelectedChannelId(activeChannel.id);
    void store.loadChannelMessages(activeChannel.id);
  }, [activeChannel?.id]);

  const messages = activeChannel ? store.messagesByChannel[activeChannel.id] ?? [] : [];
  const agentMsgCount = messages.filter((m) => m.sender_type === "agent").length;
  const budget = activeChannel?.message_budget ?? 20;
  const taskMap = new Map(store.tasks.map((item) => [item.id, item]));

  const handleSend = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!activeChannel || !draft.trim()) return;
    setSending(true);
    try {
      await store.postHumanDirective(activeChannel.id, draft.trim());
      setDraft("");
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("发送消息失败", "Failed to send message")
      );
    } finally {
      setSending(false);
    }
  };

  return (
    <div className="flex h-full flex-col overflow-hidden md:flex-row">
      {/* Left rail: Responsive Channels List */}
      <aside className="flex w-full shrink-0 flex-col border-b border-zinc-200/80 bg-white md:w-64 md:border-b-0 md:border-r dark:border-zinc-800/80 dark:bg-zinc-900">
        <div className="flex items-center justify-between border-b border-zinc-200/80 px-3.5 py-2.5 md:py-3 dark:border-zinc-800/80">
          <span className="text-xs font-semibold text-zinc-900 dark:text-zinc-100">
            {t("讨论频道", "Channels")}
          </span>
          <span className="font-mono text-[11px] text-zinc-400">{store.channels.length}</span>
        </div>

        <div className="flex gap-1.5 overflow-x-auto p-2 md:flex-1 md:flex-col md:space-y-1 md:overflow-x-hidden md:overflow-y-auto">
          {store.channels.length === 0 && (
            <div className="px-2 py-2 text-xs text-zinc-400 md:p-6 md:text-center">
              {t("启动运行后将自动创建协作频道。", "Channels appear when a workflow run starts.")}
            </div>
          )}
          {store.channels.map((ch) => {
            const chMsgs = store.messagesByChannel[ch.id] ?? [];
            const chAgentCount = chMsgs.filter((m) => m.sender_type === "agent").length;
            const ratio =
              ch.message_budget > 0 ? Math.min(100, (chAgentCount / ch.message_budget) * 100) : 0;
            const active = activeChannel?.id === ch.id;
            return (
              <button
                key={ch.id}
                type="button"
                onClick={() => setSelectedChannelId(ch.id)}
                className={`w-48 shrink-0 rounded-xl px-3 py-2 text-left transition md:w-full md:py-2.5 ${
                  active
                    ? "bg-zinc-100 dark:bg-zinc-800/90"
                    : "hover:bg-zinc-50 dark:hover:bg-zinc-800/40"
                }`}
              >
                <div className="flex items-center justify-between gap-2">
                  <span className="truncate font-mono text-xs font-medium text-zinc-900 dark:text-zinc-100">
                    #{ch.name}
                  </span>
                  <span className="font-mono text-[10px] text-zinc-400">
                    {chAgentCount}/{ch.message_budget}
                  </span>
                </div>
                <p className="mt-0.5 line-clamp-1 text-[11px] text-zinc-500 dark:text-zinc-400">
                  {ch.topic}
                </p>
                <div className="mt-2 h-1 w-full overflow-hidden rounded-full bg-zinc-200/80 dark:bg-zinc-800">
                  <div
                    className={`h-full rounded-full transition-all ${
                      ratio >= 90
                        ? "bg-rose-500"
                        : ratio >= 70
                        ? "bg-amber-500"
                        : "bg-indigo-500"
                    }`}
                    style={{ width: `${ratio}%` }}
                  />
                </div>
              </button>
            );
          })}
        </div>
      </aside>

      {/* Channel Feed & Composer */}
      <div className="flex flex-1 flex-col overflow-hidden bg-zinc-50 dark:bg-zinc-950">
        {activeChannel ? (
          <>
            <div className="flex flex-wrap items-center justify-between gap-2 border-b border-zinc-200/80 bg-white/70 px-5 py-3 backdrop-blur-xs dark:border-zinc-800/80 dark:bg-zinc-950/70">
              <div className="min-w-0">
                <div className="flex items-center gap-2">
                  <span className="font-mono text-sm font-semibold text-zinc-900 dark:text-zinc-100">
                    #{activeChannel.name}
                  </span>
                  <span className="rounded-full bg-zinc-100 px-2 py-0.5 font-mono text-[10px] text-zinc-500 dark:bg-zinc-900 dark:text-zinc-400">
                    {agentMsgCount}/{budget} {t("条消息", "msgs")}
                  </span>
                </div>
                <p className="mt-0.5 truncate text-xs text-zinc-500 dark:text-zinc-400">
                  {activeChannel.topic}
                </p>
              </div>

              {activeChannel.participant_task_ids.length > 0 && (
                <div className="flex flex-wrap gap-1">
                  {activeChannel.participant_task_ids.map((tid) => (
                    <span
                      key={tid}
                      className="rounded-md bg-zinc-100 px-2 py-0.5 text-[10px] font-medium text-zinc-600 dark:bg-zinc-900 dark:text-zinc-400"
                    >
                      {taskMap.get(tid)?.title ?? tid}
                    </span>
                  ))}
                </div>
              )}
            </div>

            <div className="flex-1 overflow-y-auto p-5">
              <div className="mx-auto max-w-3xl space-y-3">
                {messages.map((msg) => {
                  const isHuman = msg.sender_type === "human_director";
                  const isSystem = msg.sender_type === "system";
                  return (
                    <div
                      key={msg.id}
                      className={`rounded-2xl border p-3.5 ${
                        isHuman
                          ? "border-amber-300/70 bg-amber-50/60 dark:border-amber-500/30 dark:bg-amber-950/20"
                          : isSystem
                          ? "border-zinc-200/60 bg-zinc-100/60 dark:border-zinc-800/60 dark:bg-zinc-900/40"
                          : "border-zinc-200/80 bg-white dark:border-zinc-800 dark:bg-zinc-900"
                      }`}
                    >
                      <div className="mb-1.5 flex items-center justify-between gap-2">
                        <div className="flex items-center gap-2">
                          {isHuman ? (
                            <span className="inline-flex items-center gap-1 rounded-md bg-amber-500/15 px-2 py-0.5 text-[11px] font-semibold text-amber-800 dark:text-amber-300">
                              <Crown className="h-3 w-3" />
                              {t("人工主管", "Director")}
                            </span>
                          ) : isSystem ? (
                            <span className="inline-flex items-center gap-1 rounded-md bg-zinc-200/70 px-2 py-0.5 text-[10px] font-medium text-zinc-600 dark:bg-zinc-800 dark:text-zinc-400">
                              <Shield className="h-3 w-3" />
                              {t("系统", "System")}
                            </span>
                          ) : (
                            <span className="inline-flex items-center gap-1 text-xs font-semibold text-zinc-900 dark:text-zinc-100">
                              <Bot className="h-3.5 w-3.5 text-indigo-500" />
                              {msg.sender_name}
                            </span>
                          )}
                          {msg.task_id && (
                            <span className="text-[11px] text-zinc-400">
                              {taskMap.get(msg.task_id)?.title ?? msg.task_id}
                            </span>
                          )}
                        </div>
                        <span className="text-[10px] text-zinc-400">
                          {formatRelativeTime(msg.created_at)}
                        </span>
                      </div>
                      <p className="whitespace-pre-wrap text-xs leading-relaxed text-zinc-700 dark:text-zinc-300">
                        {msg.content}
                      </p>
                    </div>
                  );
                })}
              </div>
            </div>

            {/* Clean Composer */}
            <form
              onSubmit={handleSend}
              className="border-t border-zinc-200/80 bg-white px-5 py-3.5 dark:border-zinc-800/80 dark:bg-zinc-900"
            >
              <div className="mx-auto max-w-3xl">
                <div className="flex gap-2">
                  <input
                    value={draft}
                    onChange={(e) => setDraft(e.target.value)}
                    placeholder={t(
                      "发送人工指令引导或解除智能体阻塞...",
                      "Send a director message to steer or unblock agents..."
                    )}
                    className="flex-1 rounded-xl border border-zinc-200 bg-zinc-50 px-3.5 py-2 text-xs text-zinc-900 outline-none transition focus:border-indigo-500 focus:bg-white dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100"
                  />
                  <button
                    type="submit"
                    disabled={!draft.trim() || sending}
                    className="inline-flex items-center gap-1.5 rounded-xl bg-zinc-900 px-4 py-2 text-xs font-medium text-white transition hover:bg-zinc-800 disabled:opacity-40 dark:bg-zinc-100 dark:text-zinc-950 dark:hover:bg-white"
                  >
                    <Send className="h-3.5 w-3.5" />
                    {t("发送", "Send")}
                  </button>
                </div>
                <p className="mt-1.5 text-[10px] text-zinc-400">
                  {t("人工主管消息不受智能体消息预算限制。", "Director messages bypass agent message budgets.")}
                </p>
              </div>
            </form>
          </>
        ) : (
          <div className="flex flex-1 flex-col items-center justify-center gap-2 text-xs text-zinc-400">
            <MessageSquare className="h-6 w-6 opacity-50" />
            <span>{t("选择一个频道查看协作讨论", "Select a channel to view discussions")}</span>
          </div>
        )}
      </div>
    </div>
  );
}
