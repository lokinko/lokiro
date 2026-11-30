import { useState } from "react";
import {
  Bot,
  Check,
  CheckCircle2,
  Copy,
  KeyRound,
  Lock,
  Plug,
  ShieldCheck,
  Terminal,
  Trash2,
  XCircle,
} from "lucide-react";
import type { LokiroStore } from "../../state/useLokiroStore";
import { formatRelativeTime } from "../../utils/diff";
import { ProviderBadge } from "../shared/StatusBadges";

interface ConnectorsViewProps {
  store: LokiroStore;
}

export function ConnectorsView({ store }: ConnectorsViewProps) {
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [initializing, setInitializing] = useState(false);

  const taskMap = new Map(store.tasks.map((t) => [t.id, t]));
  const mcpUrl = store.connectors?.mcp_http_url ?? "http://127.0.0.1:8787/mcp";

  const antigravityJson =
    store.connectors?.antigravity_config_json ??
    JSON.stringify(
      {
        mcpServers: {
          lokiro: {
            serverUrl: mcpUrl,
          },
        },
      },
      null,
      2
    );

  const codexCmd =
    store.connectors?.codex_mcp_add_command ?? `codex mcp add lokiro --url ${mcpUrl}`;

  const copyText = async (key: string, text: string) => {
    await navigator.clipboard.writeText(text);
    setCopiedKey(key);
    window.setTimeout(() => setCopiedKey(null), 2000);
  };

  const handleInit = async () => {
    setInitializing(true);
    try {
      await store.initConnectors();
    } finally {
      setInitializing(false);
    }
  };

  return (
    <div className="flex-1 overflow-y-auto bg-slate-50 p-5 dark:bg-slate-950">
      <div className="mx-auto max-w-6xl space-y-6">
        {/* Registered Live Agents Table */}
        <section className="rounded-xl border border-slate-200 bg-white shadow-xs dark:border-slate-800 dark:bg-slate-900">
          <div className="flex items-center justify-between border-b border-slate-200 px-4 py-3 dark:border-slate-800">
            <div className="flex items-center gap-2">
              <Bot className="h-4 w-4 text-indigo-500" />
              <h2 className="text-sm font-bold text-slate-900 dark:text-white">
                Registered Agents ({store.agents.length})
              </h2>
            </div>
            <span className="text-[11px] text-slate-500 dark:text-slate-400">
              MCP Streamable HTTP: <code className="font-mono">{mcpUrl}</code>
            </span>
          </div>

          <div className="overflow-x-auto">
            <table className="w-full text-left text-xs">
              <thead className="bg-slate-50 text-[11px] text-slate-500 dark:bg-slate-950 dark:text-slate-400">
                <tr>
                  <th className="px-4 py-2.5 font-semibold">Agent</th>
                  <th className="px-4 py-2.5 font-semibold">Provider &amp; Transport</th>
                  <th className="px-4 py-2.5 font-semibold">Status</th>
                  <th className="px-4 py-2.5 font-semibold">Roles / Capabilities</th>
                  <th className="px-4 py-2.5 font-semibold">Current Task</th>
                  <th className="px-4 py-2.5 font-semibold">Last Heartbeat</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-200 dark:divide-slate-800">
                {store.agents.length === 0 && (
                  <tr>
                    <td colSpan={6} className="px-4 py-6 text-center text-slate-500">
                      No agents registered in this workspace yet. Connect Antigravity or Codex below.
                    </td>
                  </tr>
                )}
                {store.agents.map((agent) => (
                  <tr key={agent.id} className="hover:bg-slate-50/70 dark:hover:bg-slate-950/50">
                    <td className="px-4 py-2.5">
                      <div className="font-semibold text-slate-900 dark:text-white">
                        {agent.name}
                      </div>
                      <div className="font-mono text-[10px] text-slate-400">{agent.id}</div>
                    </td>
                    <td className="px-4 py-2.5">
                      <div className="flex flex-wrap items-center gap-1.5">
                        <ProviderBadge provider={agent.provider} />
                        <span className="rounded bg-slate-100 px-1.5 py-0.5 font-mono text-[10px] text-slate-600 dark:bg-slate-800 dark:text-slate-300">
                          {agent.transport}
                        </span>
                      </div>
                    </td>
                    <td className="px-4 py-2.5">
                      <span
                        className={`inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[10px] font-semibold uppercase ${
                          agent.status === "busy"
                            ? "bg-amber-500/15 text-amber-600 dark:text-amber-300"
                            : agent.status === "idle"
                            ? "bg-emerald-500/15 text-emerald-600 dark:text-emerald-300"
                            : "bg-rose-500/15 text-rose-600 dark:text-rose-300"
                        }`}
                      >
                        <span
                          className={`h-1.5 w-1.5 rounded-full ${
                            agent.status === "busy"
                              ? "bg-amber-400 animate-pulse"
                              : agent.status === "idle"
                              ? "bg-emerald-400"
                              : "bg-rose-500"
                          }`}
                        />
                        {agent.status}
                      </span>
                    </td>
                    <td className="px-4 py-2.5">
                      <div className="flex flex-wrap gap-1">
                        {agent.capabilities.map((cap) => (
                          <span
                            key={cap}
                            className="rounded border border-slate-200 bg-slate-50 px-1.5 py-0.5 font-mono text-[10px] text-slate-600 dark:border-slate-700 dark:bg-slate-950 dark:text-slate-300"
                          >
                            {cap}
                          </span>
                        ))}
                      </div>
                    </td>
                    <td className="px-4 py-2.5 text-[11px] text-slate-700 dark:text-slate-300">
                      {agent.current_task_id
                        ? taskMap.get(agent.current_task_id)?.title ?? agent.current_task_id
                        : "—"}
                    </td>
                    <td className="px-4 py-2.5 font-mono text-[11px] text-slate-500">
                      {formatRelativeTime(agent.last_heartbeat_at)}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </section>

        {/* Local Runtimes & ToS-Compliant Subscription Setup */}
        <div className="grid grid-cols-1 gap-6 lg:grid-cols-2">
          {/* Runtime Health */}
          <section className="rounded-xl border border-slate-200 bg-white p-4 shadow-xs dark:border-slate-800 dark:bg-slate-900">
            <div className="mb-3 flex items-center justify-between">
              <div className="flex items-center gap-2">
                <ShieldCheck className="h-4 w-4 text-emerald-500" />
                <h3 className="text-sm font-bold text-slate-900 dark:text-white">
                  Local Runtime Health &amp; Compliance
                </h3>
              </div>
              <span className="rounded-full bg-emerald-500/15 px-2 py-0.5 text-[10px] font-semibold text-emerald-700 dark:text-emerald-300">
                Zero OAuth Token Extraction
              </span>
            </div>

            <div className="space-y-2">
              {(store.connectors?.runtimes ?? []).map((rt) => (
                <div
                  key={rt.name}
                  className="flex items-center justify-between rounded-lg border border-slate-200 bg-slate-50/70 px-3 py-2 text-xs dark:border-slate-800 dark:bg-slate-950"
                >
                  <div className="flex items-center gap-2">
                    {rt.available ? (
                      <CheckCircle2 className="h-4 w-4 text-emerald-500" />
                    ) : (
                      <XCircle className="h-4 w-4 text-slate-400" />
                    )}
                    <span className="font-mono font-semibold text-slate-900 dark:text-white">
                      {rt.name}
                    </span>
                    {rt.version && (
                      <span className="font-mono text-[10px] text-slate-500">{rt.version}</span>
                    )}
                  </div>
                  <span
                    className={`text-[11px] font-medium ${
                      rt.available ? "text-emerald-600 dark:text-emerald-400" : "text-slate-400"
                    }`}
                  >
                    {rt.available ? "Detected" : "Not on PATH"}
                  </span>
                </div>
              ))}
            </div>

            {store.connectors?.env_keys && (
              <div className="mt-4">
                <div className="mb-2 flex items-center gap-1.5 text-xs font-semibold text-slate-700 dark:text-slate-300">
                  <KeyRound className="h-3.5 w-3.5" />
                  Optional BYO API Keys (Presence Only)
                </div>
                <div className="flex flex-wrap gap-2">
                  {Object.entries(store.connectors.env_keys).map(([k, present]) => (
                    <span
                      key={k}
                      className={`inline-flex items-center gap-1.5 rounded-md border px-2.5 py-1 font-mono text-[11px] ${
                        present
                          ? "border-emerald-500/40 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300"
                          : "border-slate-200 bg-slate-50 text-slate-500 dark:border-slate-800 dark:bg-slate-950"
                      }`}
                    >
                      {k}: {present ? "SET" : "UNSET"}
                    </span>
                  ))}
                </div>
              </div>
            )}
          </section>

          {/* Antigravity & Codex MCP Connector Snippets */}
          <section className="rounded-xl border border-slate-200 bg-white p-4 shadow-xs dark:border-slate-800 dark:bg-slate-900">
            <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-2">
                <Plug className="h-4 w-4 text-indigo-500" />
                <h3 className="text-sm font-bold text-slate-900 dark:text-white">
                  Antigravity &amp; Codex Connectors
                </h3>
              </div>
              <button
                type="button"
                disabled={initializing}
                onClick={() => void handleInit()}
                className="inline-flex items-center gap-1.5 rounded-lg bg-indigo-600 px-3 py-1.5 text-xs font-semibold text-white hover:bg-indigo-500 disabled:opacity-50"
              >
                <Plug className="h-3.5 w-3.5" />
                {initializing ? "Generating..." : "Write .agents/mcp_config.json"}
              </button>
            </div>

            <div className="space-y-3 text-xs">
              <div>
                <div className="mb-1 flex items-center justify-between">
                  <span className="font-semibold text-slate-700 dark:text-slate-300">
                    Antigravity IDE (<code>.agents/mcp_config.json</code>)
                  </span>
                  <button
                    type="button"
                    onClick={() => void copyText("agy-json", antigravityJson)}
                    className="inline-flex items-center gap-1 rounded border border-slate-200 px-2 py-0.5 text-[10px] font-medium hover:bg-slate-50 dark:border-slate-700 dark:hover:bg-slate-800"
                  >
                    {copiedKey === "agy-json" ? (
                      <>
                        <Check className="h-3 w-3 text-emerald-500" /> Copied
                      </>
                    ) : (
                      <>
                        <Copy className="h-3 w-3" /> Copy JSON
                      </>
                    )}
                  </button>
                </div>
                <pre className="overflow-x-auto rounded-lg border border-slate-200 bg-slate-950 p-3 font-mono text-[11px] text-indigo-200 dark:border-slate-800">
                  {antigravityJson}
                </pre>
              </div>

              <div>
                <div className="mb-1 flex items-center justify-between">
                  <span className="flex items-center gap-1 font-semibold text-slate-700 dark:text-slate-300">
                    <Terminal className="h-3.5 w-3.5" /> Codex CLI MCP Registration
                  </span>
                  <button
                    type="button"
                    onClick={() => void copyText("codex-cmd", codexCmd)}
                    className="inline-flex items-center gap-1 rounded border border-slate-200 px-2 py-0.5 text-[10px] font-medium hover:bg-slate-50 dark:border-slate-700 dark:hover:bg-slate-800"
                  >
                    {copiedKey === "codex-cmd" ? (
                      <>
                        <Check className="h-3 w-3 text-emerald-500" /> Copied
                      </>
                    ) : (
                      <>
                        <Copy className="h-3 w-3" /> Copy Command
                      </>
                    )}
                  </button>
                </div>
                <pre className="overflow-x-auto rounded-lg border border-slate-200 bg-slate-950 p-3 font-mono text-[11px] text-emerald-300 dark:border-slate-800">
                  {codexCmd}
                </pre>
              </div>
            </div>
          </section>
        </div>

        {/* Active File Leases */}
        <section className="rounded-xl border border-slate-200 bg-white shadow-xs dark:border-slate-800 dark:bg-slate-900">
          <div className="flex items-center gap-2 border-b border-slate-200 px-4 py-3 dark:border-slate-800">
            <Lock className="h-4 w-4 text-amber-500" />
            <h3 className="text-sm font-bold text-slate-900 dark:text-white">
              Active Glob File Leases ({store.leases.length})
            </h3>
          </div>
          <div className="divide-y divide-slate-200 dark:divide-slate-800">
            {store.leases.length === 0 && (
              <div className="px-4 py-5 text-center text-xs text-slate-500">
                No active file leases.
              </div>
            )}
            {store.leases.map((lease) => (
              <div
                key={lease.id}
                className="flex flex-wrap items-center justify-between gap-2 px-4 py-2.5 text-xs"
              >
                <div className="flex flex-wrap items-center gap-2">
                  <span className="rounded bg-amber-500/15 px-2 py-0.5 font-mono text-[11px] font-semibold text-amber-700 dark:text-amber-300">
                    {lease.glob_pattern}
                  </span>
                  <span className="text-slate-600 dark:text-slate-300">
                    task: <strong>{taskMap.get(lease.task_id)?.title ?? lease.task_id}</strong>
                  </span>
                  <span className="font-mono text-[11px] text-slate-400">
                    agent: {lease.agent_id} · expires {formatRelativeTime(lease.expires_at)}
                  </span>
                </div>
                <button
                  type="button"
                  onClick={() => void store.releaseLease(lease.id)}
                  className="inline-flex items-center gap-1 rounded border border-rose-500/40 px-2 py-1 text-[11px] font-medium text-rose-600 hover:bg-rose-500/10 dark:text-rose-300"
                >
                  <Trash2 className="h-3 w-3" />
                  Force Release
                </button>
              </div>
            ))}
          </div>
        </section>
      </div>
    </div>
  );
}
