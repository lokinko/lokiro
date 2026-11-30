import { useState } from "react";
import {
  Check,
  CheckCircle2,
  FileDiff,
  GitPullRequest,
  ShieldAlert,
  Terminal,
  X,
} from "lucide-react";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { ApprovalKind, ApprovalRequest } from "../../types";
import { formatRelativeTime } from "../../utils/diff";
import { DiffViewer } from "../shared/DiffViewer";

interface ApprovalsViewProps {
  store: LokiroStore;
}

const KIND_META: Record<
  ApprovalKind,
  { label: string; cls: string; Icon: typeof Terminal }
> = {
  command_execution: {
    label: "Runtime Command Approval",
    cls: "border-amber-500/40 bg-amber-500/10 text-amber-700 dark:text-amber-300",
    Icon: Terminal,
  },
  context_patch: {
    label: "Master Context Patch",
    cls: "border-violet-500/40 bg-violet-500/10 text-violet-700 dark:text-violet-300",
    Icon: GitPullRequest,
  },
  task_completion: {
    label: "Handoff & Completion",
    cls: "border-emerald-500/40 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300",
    Icon: FileDiff,
  },
  task_execution: {
    label: "Task Start Gate",
    cls: "border-sky-500/40 bg-sky-500/10 text-sky-700 dark:text-sky-300",
    Icon: ShieldAlert,
  },
  file_conflict_override: {
    label: "File Conflict Override",
    cls: "border-rose-500/40 bg-rose-500/10 text-rose-700 dark:text-rose-300",
    Icon: ShieldAlert,
  },
  custom: {
    label: "Agent Escalation",
    cls: "border-slate-500/40 bg-slate-500/10 text-slate-700 dark:text-slate-300",
    Icon: ShieldAlert,
  },
};

export function ApprovalsView({ store }: ApprovalsViewProps) {
  const [filter, setFilter] = useState<"pending" | "all">("pending");
  const [notes, setNotes] = useState<Record<string, string>>({});
  const [busyId, setBusyId] = useState<string | null>(null);

  const taskMap = new Map(store.tasks.map((t) => [t.id, t]));
  const items = store.approvals.filter((a) =>
    filter === "pending" ? a.status === "pending" : true
  );

  const handleResolve = async (
    approval: ApprovalRequest,
    decision: "approved" | "rejected"
  ) => {
    setBusyId(approval.id);
    try {
      const note = notes[approval.id]?.trim() || undefined;
      await store.resolveApproval(approval.id, {
        decision,
        decided_by: "human_director",
        decision_note: note,
        human_note: note,
      });
    } finally {
      setBusyId(null);
    }
  };

  return (
    <div className="flex h-full flex-col overflow-hidden bg-slate-50 dark:bg-slate-950">
      <div className="flex flex-wrap items-center justify-between gap-3 border-b border-slate-200 bg-white px-5 py-3 dark:border-slate-800 dark:bg-slate-950">
        <div>
          <h2 className="text-sm font-bold text-slate-900 dark:text-white">
            Human-in-the-Loop Approvals Queue
          </h2>
          <p className="text-xs text-slate-500 dark:text-slate-400">
            Review Codex App-Server command requests, Master Context patches, task start gates, and handoff diffs.
          </p>
        </div>

        <div className="inline-flex rounded-lg border border-slate-200 bg-slate-100 p-0.5 text-xs dark:border-slate-800 dark:bg-slate-900">
          <button
            type="button"
            onClick={() => setFilter("pending")}
            className={`rounded-md px-3 py-1 font-medium transition ${
              filter === "pending"
                ? "bg-white text-slate-900 shadow-xs dark:bg-slate-800 dark:text-white"
                : "text-slate-600 dark:text-slate-400"
            }`}
          >
            Pending ({store.pendingApprovalsCount})
          </button>
          <button
            type="button"
            onClick={() => setFilter("all")}
            className={`rounded-md px-3 py-1 font-medium transition ${
              filter === "all"
                ? "bg-white text-slate-900 shadow-xs dark:bg-slate-800 dark:text-white"
                : "text-slate-600 dark:text-slate-400"
            }`}
          >
            All ({store.approvals.length})
          </button>
        </div>
      </div>

      <div className="flex-1 overflow-y-auto p-5">
        <div className="mx-auto max-w-4xl space-y-4">
          {items.length === 0 && (
            <div className="flex flex-col items-center justify-center gap-2 rounded-xl border border-dashed border-slate-300 bg-white p-10 text-center dark:border-slate-800 dark:bg-slate-900">
              <CheckCircle2 className="h-8 w-8 text-emerald-500" />
              <div className="text-sm font-semibold text-slate-900 dark:text-white">
                {filter === "pending" ? "No pending approvals" : "No approval records yet"}
              </div>
              <p className="text-xs text-slate-500 dark:text-slate-400">
                Agents requesting tool execution, handoff review, or context patches will appear here in real time.
              </p>
            </div>
          )}

          {items.map((app) => {
            const meta = KIND_META[app.kind] ?? KIND_META.custom;
            const Icon = meta.Icon;
            const taskTitle = app.task_id ? taskMap.get(app.task_id)?.title ?? app.task_id : null;
            const payload = app.payload ?? {};
            const proposalId = payload.proposal_id as string | undefined;
            const linkedProposal = proposalId
              ? store.proposals.find((p) => p.id === proposalId)
              : undefined;
            const linkedDoc = linkedProposal
              ? store.docs.find((d) => d.id === linkedProposal.doc_id)
              : undefined;

            return (
              <div
                key={app.id}
                className="rounded-xl border border-slate-200 bg-white p-4 shadow-xs dark:border-slate-800 dark:bg-slate-900"
              >
                <div className="mb-3 flex flex-wrap items-start justify-between gap-2">
                  <div>
                    <div className="flex flex-wrap items-center gap-2">
                      <span
                        className={`inline-flex items-center gap-1 rounded-full border px-2.5 py-0.5 text-[11px] font-semibold ${meta.cls}`}
                      >
                        <Icon className="h-3 w-3" />
                        {meta.label}
                      </span>
                      <span
                        className={`rounded-full px-2 py-0.5 text-[10px] font-bold uppercase ${
                          app.status === "pending"
                            ? "bg-violet-500/15 text-violet-600 dark:text-violet-300"
                            : app.status === "approved"
                            ? "bg-emerald-500/15 text-emerald-600 dark:text-emerald-300"
                            : "bg-rose-500/15 text-rose-600 dark:text-rose-300"
                        }`}
                      >
                        {app.status}
                      </span>
                      <span className="text-[11px] text-slate-400">
                        {formatRelativeTime(app.created_at)}
                      </span>
                    </div>
                    <h3 className="mt-1.5 text-sm font-bold text-slate-900 dark:text-white">
                      {app.title}
                    </h3>
                    <p className="mt-0.5 text-xs text-slate-600 dark:text-slate-300">
                      {app.description}
                    </p>
                    <div className="mt-1 flex flex-wrap gap-3 font-mono text-[10px] text-slate-500">
                      {taskTitle && <span>task: {taskTitle}</span>}
                      {app.agent_id && <span>agent: {app.agent_id}</span>}
                      {app.run_id && <span>run: {app.run_id}</span>}
                    </div>
                  </div>
                </div>

                {/* Payload / Diff Previews */}
                {app.kind === "command_execution" && (
                  <div className="mb-3 rounded-lg border border-slate-200 bg-slate-950 p-3 font-mono text-[11px] text-slate-200 dark:border-slate-800">
                    {Boolean(payload.cwd) && (
                      <div className="mb-1 text-slate-400">
                        cwd: <span className="text-sky-300">{String(payload.cwd)}</span>
                      </div>
                    )}
                    <div className="text-emerald-300">
                      ${" "}
                      {Array.isArray(payload.command)
                        ? payload.command.join(" ")
                        : String(payload.command ?? payload.cmd ?? JSON.stringify(payload))}
                    </div>
                  </div>
                )}

                {app.kind === "context_patch" && linkedProposal && (
                  <div className="mb-3">
                    <DiffViewer
                      before={linkedDoc?.content ?? ""}
                      after={linkedProposal.proposed_content}
                      beforeLabel={`Current v${linkedDoc?.version ?? linkedProposal.base_version}`}
                      afterLabel="Proposed Patch"
                    />
                  </div>
                )}

                {(app.kind === "task_completion" || app.kind === "task_execution") &&
                  (Boolean(payload.diff_summary) || Boolean(payload.handoff_summary)) && (
                    <div className="mb-3 space-y-2 rounded-lg border border-slate-200 bg-slate-50 p-3 text-xs dark:border-slate-800 dark:bg-slate-950">
                      {Boolean(payload.handoff_summary) && (
                        <div>
                          <span className="font-semibold text-slate-700 dark:text-slate-300">
                            Handoff Summary:{" "}
                          </span>
                          <span className="text-slate-600 dark:text-slate-400">
                            {String(payload.handoff_summary)}
                          </span>
                        </div>
                      )}
                      {Boolean(payload.diff_summary) && (
                        <pre className="overflow-x-auto rounded bg-slate-900 p-2 font-mono text-[11px] text-emerald-300">
                          {String(payload.diff_summary)}
                        </pre>
                      )}
                    </div>
                  )}

                {Object.keys(payload).length > 0 &&
                  app.kind !== "command_execution" &&
                  !(app.kind === "context_patch" && linkedProposal) && (
                    <details className="mb-3 text-[11px]">
                      <summary className="cursor-pointer font-medium text-slate-500 hover:text-slate-700 dark:text-slate-400">
                        Inspect Raw Payload JSON
                      </summary>
                      <pre className="mt-1.5 overflow-x-auto rounded-lg border border-slate-200 bg-slate-50 p-2.5 font-mono text-[10px] text-slate-700 dark:border-slate-800 dark:bg-slate-950 dark:text-slate-300">
                        {JSON.stringify(payload, null, 2)}
                      </pre>
                    </details>
                  )}

                {app.status === "pending" ? (
                  <div className="flex flex-wrap items-center justify-between gap-2 border-t border-slate-100 pt-3 dark:border-slate-800">
                    <input
                      value={notes[app.id] ?? ""}
                      onChange={(e) =>
                        setNotes((prev) => ({ ...prev, [app.id]: e.target.value }))
                      }
                      placeholder="human_note (optional rationale or instructions)..."
                      className="min-w-[240px] flex-1 rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-xs dark:border-slate-700 dark:bg-slate-950 dark:text-white"
                    />
                    <div className="flex items-center gap-2">
                      <button
                        type="button"
                        disabled={busyId === app.id}
                        onClick={() => void handleResolve(app, "rejected")}
                        className="inline-flex items-center gap-1 rounded-lg border border-rose-500/40 px-3 py-1.5 text-xs font-semibold text-rose-600 hover:bg-rose-500/10 disabled:opacity-50 dark:text-rose-300"
                      >
                        <X className="h-3.5 w-3.5" />
                        Reject
                      </button>
                      <button
                        type="button"
                        disabled={busyId === app.id}
                        onClick={() => void handleResolve(app, "approved")}
                        className="inline-flex items-center gap-1 rounded-lg bg-emerald-600 px-3.5 py-1.5 text-xs font-semibold text-white hover:bg-emerald-500 disabled:opacity-50"
                      >
                        <Check className="h-3.5 w-3.5" />
                        Approve
                      </button>
                    </div>
                  </div>
                ) : (
                  app.decision_note && (
                    <div className="border-t border-slate-100 pt-2 text-xs text-slate-500 dark:border-slate-800 dark:text-slate-400">
                      Decision note ({app.decided_by ?? "human_director"}): {app.decision_note}
                    </div>
                  )
                )}
              </div>
            );
          })}
        </div>
      </div>
    </div>
  );
}
