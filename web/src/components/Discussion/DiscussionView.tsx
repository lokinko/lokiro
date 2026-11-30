import { useEffect, useState } from "react";
import { Bot, Crown, MessageSquare, Send, Shield } from "lucide-react";
import type { LokiroStore } from "../../state/useLokiroStore";
import { formatRelativeTime } from "../../utils/diff";

interface DiscussionViewProps {
  store: LokiroStore;
}

export function DiscussionView({ store }: DiscussionViewProps) {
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
  const pct = budget > 0 ? Math.min(100, Math.round((agentMsgCount / budget) * 100)) : 0;
  const taskMap = new Map(store.tasks.map((t) => [t.id, t]));

  const handleSend = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!activeChannel || !draft.trim()) return;
    setSending(true);
    try {
      await store.postHumanDirective(activeChannel.id, draft.trim());
      setDraft("");
    } finally {
      setSending(false);
    }
  };

  return (
    <div className="flex h-full overflow-hidden">
      {/* Left rail: Channels */}
      <aside className="flex w-76 shrink-0 flex-col border-r border-slate-200 bg-white dark:border-slate-800 dark:bg-slate-900">
        <div className="flex items-center gap-2 border-b border-slate-200 px-4 py-3 text-xs font-bold text-slate-900 dark:border-slate-800 dark:text-white">
          <MessageSquare className="h-4 w-4 text-indigo-500" />
          Bounded Discussion Channels
        </div>
        <div className="flex-1 space-y-2 overflow-y-auto p-3">
          {store.channels.length === 0 && (
            <div className="rounded-xl border border-dashed border-slate-300 p-4 text-center text-xs text-slate-500 dark:border-slate-800">
              No active channels. Channels are auto-provisioned when a workflow run is compiled.
            </div>
          )}
          {store.channels.map((ch) => {
            const chMsgs = store.messagesByChannel[ch.id] ?? [];
            const chAgentCount = chMsgs.filter((m) => m.sender_type === "agent").length;
            const ratio = ch.message_budget > 0 ? Math.min(100, (chAgentCount / ch.message_budget) * 100) : 0;
            const active = activeChannel?.id === ch.id;
            return (
              <button
                key={ch.id}
                type="button"
                onClick={() => setSelectedChannelId(ch.id)}
                className={`w-full rounded-xl border p-3 text-left transition ${
                  active
                    ? "border-indigo-500 bg-indigo-500/10"
                    : "border-slate-200 bg-slate-50/70 hover:border-slate-300 dark:border-slate-800 dark:bg-slate-950/60"
                }`}
              >
                <div className="flex items-center justify-between gap-2">
                  <span className="truncate font-mono text-xs font-bold text-slate-900 dark:text-white">
                    #{ch.name}
                  </span>
                  <span className="font-mono text-[10px] text-slate-500">
                    {chAgentCount}/{ch.message_budget}
                  </span>
                </div>
                <p className="mt-1 line-clamp-2 text-[11px] text-slate-600 dark:text-slate-400">
                  {ch.topic}
                </p>
                <div className="mt-2 h-1.5 w-full overflow-hidden rounded-full bg-slate-200 dark:bg-slate-800">
                  <div
                    className={`h-full rounded-full ${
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

      {/* Channel Feed & Human Director Composer */}
      <div className="flex flex-1 flex-col overflow-hidden bg-slate-50 dark:bg-slate-950">
        {activeChannel ? (
          <>
            <div className="border-b border-slate-200 bg-white px-5 py-3 dark:border-slate-800 dark:bg-slate-950">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div>
                  <div className="flex items-center gap-2">
                    <span className="font-mono text-sm font-bold text-slate-900 dark:text-white">
                      #{activeChannel.name}
                    </span>
                    <span className="rounded-full bg-indigo-500/10 px-2 py-0.5 font-mono text-[10px] font-medium text-indigo-600 dark:text-indigo-300">
                      Budget: {agentMsgCount} / {budget} agent msgs ({pct}%)
                    </span>
                  </div>
                  <p className="mt-0.5 text-xs text-slate-500 dark:text-slate-400">
                    {activeChannel.topic}
                  </p>
                </div>

                <div className="flex flex-wrap gap-1">
                  {activeChannel.participant_task_ids.map((tid) => (
                    <span
                      key={tid}
                      className="rounded border border-slate-200 bg-slate-100 px-2 py-0.5 text-[10px] font-medium text-slate-700 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-300"
                    >
                      {taskMap.get(tid)?.title ?? tid}
                    </span>
                  ))}
                </div>
              </div>
            </div>

            <div className="flex-1 space-y-3 overflow-y-auto p-5">
              {messages.map((msg) => {
                const isHuman = msg.sender_type === "human_director";
                const isSystem = msg.sender_type === "system";
                return (
                  <div
                    key={msg.id}
                    className={`rounded-xl border p-3.5 ${
                      isHuman
                        ? "border-amber-400/60 bg-amber-50/70 shadow-xs dark:border-amber-500/40 dark:bg-amber-950/20"
                        : isSystem
                        ? "border-slate-200 bg-slate-100/80 dark:border-slate-800 dark:bg-slate-900/50"
                        : "border-slate-200 bg-white dark:border-slate-800 dark:bg-slate-900"
                    }`}
                  >
                    <div className="mb-1.5 flex flex-wrap items-center justify-between gap-2">
                      <div className="flex items-center gap-2">
                        {isHuman ? (
                          <span className="inline-flex items-center gap-1 rounded bg-amber-500 px-2 py-0.5 font-mono text-[10px] font-bold tracking-wide text-slate-950">
                            <Crown className="h-3 w-3" />
                            [HUMAN DIRECTOR]
                          </span>
                        ) : isSystem ? (
                          <span className="inline-flex items-center gap-1 rounded bg-slate-200 px-2 py-0.5 font-mono text-[10px] font-semibold text-slate-700 dark:bg-slate-800 dark:text-slate-300">
                            <Shield className="h-3 w-3" />
                            SYSTEM
                          </span>
                        ) : (
                          <span className="inline-flex items-center gap-1 rounded bg-indigo-500/15 px-2 py-0.5 font-mono text-[10px] font-semibold text-indigo-700 dark:text-indigo-300">
                            <Bot className="h-3 w-3" />
                            {msg.sender_name}
                          </span>
                        )}
                        {msg.task_id && (
                          <span className="font-mono text-[10px] text-slate-400">
                            task: {taskMap.get(msg.task_id)?.title ?? msg.task_id}
                          </span>
                        )}
                      </div>
                      <span className="text-[10px] text-slate-400">
                        {formatRelativeTime(msg.created_at)}
                      </span>
                    </div>
                    <p className="whitespace-pre-wrap text-xs leading-relaxed text-slate-800 dark:text-slate-200">
                      {msg.content}
                    </p>
                  </div>
                );
              })}
            </div>

            {/* Human Director Composer */}
            <form
              onSubmit={handleSend}
              className="border-t border-slate-200 bg-white p-4 dark:border-slate-800 dark:bg-slate-900"
            >
              <div className="mb-1.5 flex items-center justify-between text-[11px]">
                <span className="inline-flex items-center gap-1 font-semibold text-amber-600 dark:text-amber-400">
                  <Crown className="h-3.5 w-3.5" />
                  [HUMAN DIRECTOR] Priority Interjection (bypasses agent message budget)
                </span>
              </div>
              <div className="flex gap-2">
                <input
                  value={draft}
                  onChange={(e) => setDraft(e.target.value)}
                  placeholder="Send a directive to steer or unblock agents in this channel..."
                  className="flex-1 rounded-lg border border-slate-300 bg-white px-3 py-2 text-xs text-slate-900 outline-none focus:border-amber-500 dark:border-slate-700 dark:bg-slate-950 dark:text-white"
                />
                <button
                  type="submit"
                  disabled={!draft.trim() || sending}
                  className="inline-flex items-center gap-1.5 rounded-lg bg-amber-500 px-4 py-2 text-xs font-bold text-slate-950 transition hover:bg-amber-400 disabled:opacity-40"
                >
                  <Send className="h-3.5 w-3.5" />
                  Send Directive
                </button>
              </div>
            </form>
          </>
        ) : (
          <div className="flex flex-1 items-center justify-center text-xs text-slate-500">
            Select a channel to view bounded agent discussions.
          </div>
        )}
      </div>
    </div>
  );
}
