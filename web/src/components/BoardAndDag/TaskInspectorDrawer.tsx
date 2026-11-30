import { useEffect, useState } from "react";
import {
  ArrowRight,
  Lock,
  Play,
  Plus,
  Save,
  Trash2,
  X,
} from "lucide-react";
import type { LokiroStore } from "../../state/useLokiroStore";
import type {
  AgentProvider,
  ApprovalPolicy,
  DiscoveryMode,
  IsolationMode,
  TaskNode,
  TaskStatus,
} from "../../types";
import { IsolationBadge, TaskStatusPill } from "../shared/StatusBadges";

interface TaskInspectorDrawerProps {
  store: LokiroStore;
  task: TaskNode;
  onClose: () => void;
}

export function TaskInspectorDrawer({ store, task, onClose }: TaskInspectorDrawerProps) {
  const [title, setTitle] = useState(task.title);
  const [description, setDescription] = useState(task.description);
  const [acceptanceCriteria, setAcceptanceCriteria] = useState(
    String(task.metadata?.acceptance_criteria ?? "")
  );
  const [roleTag, setRoleTag] = useState(String(task.metadata?.role_tag ?? ""));
  const [runtimeHint, setRuntimeHint] = useState(String(task.metadata?.runtime_hint ?? ""));
  const [status, setStatus] = useState<TaskStatus>(task.status);
  const [priority, setPriority] = useState<number>(task.priority);
  const [isolationMode, setIsolationMode] = useState<IsolationMode>(task.isolation_mode);
  const [approvalPolicy, setApprovalPolicy] = useState<ApprovalPolicy>(task.approval_policy);
  const [preferredProvider, setPreferredProvider] = useState<AgentProvider | "">(
    task.preferred_provider ?? ""
  );

  const [writeScope, setWriteScope] = useState<string[]>(task.write_scope);
  const [newWriteGlob, setNewWriteGlob] = useState("");
  const [readScope, setReadScope] = useState<string[]>(task.read_scope);
  const [newReadGlob, setNewReadGlob] = useState("");
  const [contextDocIds, setContextDocIds] = useState<string[]>(task.context_doc_ids);

  const [discMode, setDiscMode] = useState<DiscoveryMode>(task.discovery_policy.mode);
  const [groupId, setGroupId] = useState(String(task.metadata?.group_id ?? ""));
  const [maxMessages, setMaxMessages] = useState(task.discovery_policy.max_messages_per_run);
  const [allowedRoles, setAllowedRoles] = useState<string[]>(
    Array.isArray(task.metadata?.allowed_roles)
      ? (task.metadata.allowed_roles as string[])
      : []
  );
  const [newAllowedRole, setNewAllowedRole] = useState("");
  const [allowDirectPeer, setAllowDirectPeer] = useState(
    task.discovery_policy.allow_direct_peer_messaging
  );

  const [saving, setSaving] = useState(false);

  useEffect(() => {
    setTitle(task.title);
    setDescription(task.description);
    setAcceptanceCriteria(String(task.metadata?.acceptance_criteria ?? ""));
    setRoleTag(String(task.metadata?.role_tag ?? ""));
    setRuntimeHint(String(task.metadata?.runtime_hint ?? ""));
    setStatus(task.status);
    setPriority(task.priority);
    setIsolationMode(task.isolation_mode);
    setApprovalPolicy(task.approval_policy);
    setPreferredProvider(task.preferred_provider ?? "");
    setWriteScope(task.write_scope);
    setReadScope(task.read_scope);
    setContextDocIds(task.context_doc_ids);
    setDiscMode(task.discovery_policy.mode);
    setGroupId(String(task.metadata?.group_id ?? ""));
    setMaxMessages(task.discovery_policy.max_messages_per_run);
    setAllowedRoles(
      Array.isArray(task.metadata?.allowed_roles)
        ? (task.metadata.allowed_roles as string[])
        : []
    );
    setAllowDirectPeer(task.discovery_policy.allow_direct_peer_messaging);
  }, [task]);

  const incomingEdges = store.edges.filter((e) => e.to_task_id === task.id);
  const outgoingEdges = store.edges.filter((e) => e.from_task_id === task.id);
  const taskLeases = store.leases.filter((l) => l.task_id === task.id);
  const taskMap = new Map(store.tasks.map((t) => [t.id, t]));

  const addGlob = (
    val: string,
    list: string[],
    setter: (next: string[]) => void,
    clearInput: () => void
  ) => {
    const trimmed = val.trim();
    if (!trimmed || list.includes(trimmed)) return;
    setter([...list, trimmed]);
    clearInput();
  };

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    setSaving(true);
    try {
      const allowedChannels = Array.from(
        new Set([
          ...task.discovery_policy.allowed_channels.filter((c) => !c.startsWith("group:")),
          ...(groupId.trim() ? [`group:${groupId.trim()}`] : []),
        ])
      );
      await store.updateTask(task.id, {
        title: title.trim() || task.title,
        description,
        status,
        kanban_column: status,
        priority: Number(priority) || 0,
        isolation_mode: isolationMode,
        approval_policy: approvalPolicy,
        preferred_provider: preferredProvider ? preferredProvider : null,
        write_scope: writeScope,
        read_scope: readScope,
        context_doc_ids: contextDocIds,
        discovery_policy: {
          ...task.discovery_policy,
          mode: discMode,
          allowed_channels: allowedChannels,
          max_messages_per_run: Number(maxMessages) || 20,
          allow_direct_peer_messaging: allowDirectPeer,
        },
        metadata: {
          ...task.metadata,
          acceptance_criteria: acceptanceCriteria,
          role_tag: roleTag.trim() || undefined,
          runtime_hint: runtimeHint.trim() || undefined,
          group_id: groupId.trim() || undefined,
          allowed_roles: allowedRoles,
        },
        expected_version: task.version,
      });
      store.notify("success", `Saved "${title}" (v${task.version + 1})`);
    } finally {
      setSaving(false);
    }
  };

  return (
    <aside className="flex h-full w-full max-w-md flex-col border-l border-slate-200 bg-white shadow-xl dark:border-slate-800 dark:bg-slate-900">
      {/* Drawer Header */}
      <div className="flex items-center justify-between border-b border-slate-200 px-4 py-3 dark:border-slate-800">
        <div className="min-w-0">
          <div className="flex items-center gap-2">
            <TaskStatusPill status={task.status} />
            <IsolationBadge mode={task.isolation_mode} />
            <span className="font-mono text-[10px] text-slate-400">v{task.version}</span>
          </div>
          <p className="mt-1 truncate font-mono text-[11px] text-slate-500 dark:text-slate-400">
            {task.id}
          </p>
        </div>
        <div className="flex items-center gap-1.5">
          <button
            type="button"
            onClick={() => store.setCompileModalEntryIds([task.id])}
            className="inline-flex items-center gap-1 rounded-lg bg-indigo-600 px-2.5 py-1.5 text-xs font-semibold text-white shadow-xs transition hover:bg-indigo-500"
          >
            <Play className="h-3 w-3 fill-current" />
            Compile &amp; Run from Here
          </button>
          <button
            type="button"
            onClick={onClose}
            className="rounded-lg p-1.5 text-slate-400 hover:bg-slate-100 hover:text-slate-600 dark:hover:bg-slate-800 dark:hover:text-slate-200"
          >
            <X className="h-4 w-4" />
          </button>
        </div>
      </div>

      {/* Scrollable Editor Form */}
      <form onSubmit={handleSave} className="flex-1 space-y-4 overflow-y-auto p-4 text-xs">
        <div>
          <label className="mb-1 block font-semibold text-slate-700 dark:text-slate-300">
            Title
          </label>
          <input
            required
            value={title}
            onChange={(e) => setTitle(e.target.value)}
            className="w-full rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-slate-900 outline-none focus:border-indigo-500 dark:border-slate-700 dark:bg-slate-950 dark:text-white"
          />
        </div>

        <div>
          <label className="mb-1 block font-semibold text-slate-700 dark:text-slate-300">
            Description
          </label>
          <textarea
            rows={3}
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            className="w-full rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-slate-900 outline-none focus:border-indigo-500 dark:border-slate-700 dark:bg-slate-950 dark:text-white"
          />
        </div>

        <div>
          <label className="mb-1 block font-semibold text-slate-700 dark:text-slate-300">
            Acceptance Criteria
          </label>
          <textarea
            rows={2}
            value={acceptanceCriteria}
            onChange={(e) => setAcceptanceCriteria(e.target.value)}
            placeholder="Tests, invariants, or handoff expectations..."
            className="w-full rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-slate-900 outline-none focus:border-indigo-500 dark:border-slate-700 dark:bg-slate-950 dark:text-white"
          />
        </div>

        <div className="grid grid-cols-2 gap-3">
          <div>
            <label className="mb-1 block font-semibold text-slate-700 dark:text-slate-300">
              Status
            </label>
            <select
              value={status}
              onChange={(e) => setStatus(e.target.value as TaskStatus)}
              className="w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 text-slate-900 outline-none focus:border-indigo-500 dark:border-slate-700 dark:bg-slate-950 dark:text-white"
            >
              <option value="backlog">Backlog (Draft)</option>
              <option value="ready">Ready</option>
              <option value="claimed">Claimed</option>
              <option value="running">Running</option>
              <option value="in_review">In Review (Approval)</option>
              <option value="done">Done (Completed)</option>
              <option value="blocked">Blocked</option>
              <option value="failed">Failed</option>
              <option value="cancelled">Cancelled</option>
            </select>
          </div>
          <div>
            <label className="mb-1 block font-semibold text-slate-700 dark:text-slate-300">
              Priority
            </label>
            <input
              type="number"
              value={priority}
              onChange={(e) => setPriority(Number(e.target.value))}
              className="w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 text-slate-900 outline-none focus:border-indigo-500 dark:border-slate-700 dark:bg-slate-950 dark:text-white"
            />
          </div>
        </div>

        <div className="grid grid-cols-2 gap-3">
          <div>
            <label className="mb-1 block font-semibold text-slate-700 dark:text-slate-300">
              Role Tag
            </label>
            <input
              value={roleTag}
              onChange={(e) => setRoleTag(e.target.value)}
              placeholder="e.g. rust-architect"
              className="w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 font-mono text-slate-900 outline-none focus:border-indigo-500 dark:border-slate-700 dark:bg-slate-950 dark:text-white"
            />
          </div>
          <div>
            <label className="mb-1 block font-semibold text-slate-700 dark:text-slate-300">
              Runtime Hint
            </label>
            <input
              value={runtimeHint}
              onChange={(e) => setRuntimeHint(e.target.value)}
              placeholder="e.g. codex-app-server"
              className="w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 font-mono text-slate-900 outline-none focus:border-indigo-500 dark:border-slate-700 dark:bg-slate-950 dark:text-white"
            />
          </div>
        </div>

        <div className="grid grid-cols-3 gap-2">
          <div>
            <label className="mb-1 block font-semibold text-slate-700 dark:text-slate-300">
              Isolation
            </label>
            <select
              value={isolationMode}
              onChange={(e) => setIsolationMode(e.target.value as IsolationMode)}
              className="w-full rounded-lg border border-slate-300 bg-white px-2 py-1.5 text-slate-900 outline-none focus:border-indigo-500 dark:border-slate-700 dark:bg-slate-950 dark:text-white"
            >
              <option value="shared_lock">SharedLock</option>
              <option value="git_worktree">GitWorktree</option>
              <option value="read_only">ReadOnly</option>
            </select>
          </div>
          <div>
            <label className="mb-1 block font-semibold text-slate-700 dark:text-slate-300">
              Approval
            </label>
            <select
              value={approvalPolicy}
              onChange={(e) => setApprovalPolicy(e.target.value as ApprovalPolicy)}
              className="w-full rounded-lg border border-slate-300 bg-white px-2 py-1.5 text-slate-900 outline-none focus:border-indigo-500 dark:border-slate-700 dark:bg-slate-950 dark:text-white"
            >
              <option value="none">None</option>
              <option value="before_execute">BeforeExecute</option>
              <option value="on_context_write">OnContextWrite</option>
              <option value="on_complete">OnComplete</option>
              <option value="always">Always</option>
            </select>
          </div>
          <div>
            <label className="mb-1 block font-semibold text-slate-700 dark:text-slate-300">
              Provider
            </label>
            <select
              value={preferredProvider}
              onChange={(e) => setPreferredProvider(e.target.value as AgentProvider | "")}
              className="w-full rounded-lg border border-slate-300 bg-white px-2 py-1.5 text-slate-900 outline-none focus:border-indigo-500 dark:border-slate-700 dark:bg-slate-950 dark:text-white"
            >
              <option value="">Any</option>
              <option value="antigravity">Antigravity</option>
              <option value="codex">Codex</option>
              <option value="gemini">Gemini</option>
              <option value="claude">Claude</option>
              <option value="mock">Mock</option>
              <option value="custom">Custom</option>
            </select>
          </div>
        </div>

        {/* Write Scope Globs */}
        <div className="rounded-lg border border-slate-200 bg-slate-50/70 p-3 dark:border-slate-800 dark:bg-slate-950/60">
          <label className="mb-1.5 block font-semibold text-slate-700 dark:text-slate-300">
            Write Scope (Glob Tags)
          </label>
          <div className="mb-2 flex flex-wrap gap-1.5">
            {writeScope.length === 0 && (
              <span className="text-[11px] italic text-slate-400">
                No write globs (ReadOnly or wildcard warning for SharedLock)
              </span>
            )}
            {writeScope.map((g) => (
              <span
                key={g}
                className="inline-flex items-center gap-1 rounded border border-amber-500/30 bg-amber-500/10 px-2 py-0.5 font-mono text-[11px] text-amber-800 dark:text-amber-300"
              >
                {g}
                <button
                  type="button"
                  onClick={() => setWriteScope(writeScope.filter((x) => x !== g))}
                  className="hover:text-rose-500"
                >
                  <X className="h-3 w-3" />
                </button>
              </span>
            ))}
          </div>
          <div className="flex gap-1.5">
            <input
              value={newWriteGlob}
              onChange={(e) => setNewWriteGlob(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  e.preventDefault();
                  addGlob(newWriteGlob, writeScope, setWriteScope, () => setNewWriteGlob(""));
                }
              }}
              placeholder="e.g. crates/lokiro-core/**"
              className="flex-1 rounded border border-slate-300 bg-white px-2.5 py-1 font-mono text-[11px] dark:border-slate-700 dark:bg-slate-900 dark:text-white"
            />
            <button
              type="button"
              onClick={() =>
                addGlob(newWriteGlob, writeScope, setWriteScope, () => setNewWriteGlob(""))
              }
              className="rounded border border-slate-300 bg-white px-2 py-1 hover:bg-slate-100 dark:border-slate-700 dark:bg-slate-900 dark:hover:bg-slate-800"
            >
              <Plus className="h-3.5 w-3.5" />
            </button>
          </div>

          <label className="mb-1.5 mt-3 block font-semibold text-slate-700 dark:text-slate-300">
            Read Scope
          </label>
          <div className="mb-2 flex flex-wrap gap-1.5">
            {readScope.map((g) => (
              <span
                key={g}
                className="inline-flex items-center gap-1 rounded border border-sky-500/30 bg-sky-500/10 px-2 py-0.5 font-mono text-[11px] text-sky-700 dark:text-sky-300"
              >
                {g}
                <button
                  type="button"
                  onClick={() => setReadScope(readScope.filter((x) => x !== g))}
                  className="hover:text-rose-500"
                >
                  <X className="h-3 w-3" />
                </button>
              </span>
            ))}
          </div>
          <div className="flex gap-1.5">
            <input
              value={newReadGlob}
              onChange={(e) => setNewReadGlob(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  e.preventDefault();
                  addGlob(newReadGlob, readScope, setReadScope, () => setNewReadGlob(""));
                }
              }}
              placeholder="e.g. docs/specs/**"
              className="flex-1 rounded border border-slate-300 bg-white px-2.5 py-1 font-mono text-[11px] dark:border-slate-700 dark:bg-slate-900 dark:text-white"
            />
            <button
              type="button"
              onClick={() =>
                addGlob(newReadGlob, readScope, setReadScope, () => setNewReadGlob(""))
              }
              className="rounded border border-slate-300 bg-white px-2 py-1 hover:bg-slate-100 dark:border-slate-700 dark:bg-slate-900 dark:hover:bg-slate-800"
            >
              <Plus className="h-3.5 w-3.5" />
            </button>
          </div>
        </div>

        {/* Bounded Discovery Scope */}
        <div className="space-y-2.5 rounded-lg border border-slate-200 bg-slate-50/70 p-3 dark:border-slate-800 dark:bg-slate-950/60">
          <div className="font-semibold text-slate-700 dark:text-slate-300">
            Bounded Discovery Scope
          </div>
          <div className="grid grid-cols-2 gap-2">
            <div>
              <label className="mb-1 block text-[11px] text-slate-500">Mode</label>
              <select
                value={discMode}
                onChange={(e) => setDiscMode(e.target.value as DiscoveryMode)}
                className="w-full rounded border border-slate-300 bg-white px-2 py-1 dark:border-slate-700 dark:bg-slate-900 dark:text-white"
              >
                <option value="isolated">Isolated</option>
                <option value="up_down_only">UpDownOnly</option>
                <option value="same_wave">SameWave</option>
                <option value="channel_scoped">ChannelScoped</option>
                <option value="workspace_wide">WorkspaceWide</option>
              </select>
            </div>
            <div>
              <label className="mb-1 block text-[11px] text-slate-500">Max Messages</label>
              <input
                type="number"
                min={0}
                max={200}
                value={maxMessages}
                onChange={(e) => setMaxMessages(Number(e.target.value))}
                className="w-full rounded border border-slate-300 bg-white px-2 py-1 dark:border-slate-700 dark:bg-slate-900 dark:text-white"
              />
            </div>
          </div>
          <div>
            <label className="mb-1 block text-[11px] text-slate-500">Group ID / Channel</label>
            <input
              value={groupId}
              onChange={(e) => setGroupId(e.target.value)}
              placeholder="e.g. backend-api"
              className="w-full rounded border border-slate-300 bg-white px-2 py-1 font-mono text-[11px] dark:border-slate-700 dark:bg-slate-900 dark:text-white"
            />
          </div>
          <div>
            <label className="mb-1 block text-[11px] text-slate-500">Allowed Roles</label>
            <div className="mb-1.5 flex flex-wrap gap-1">
              {allowedRoles.map((r) => (
                <span
                  key={r}
                  className="inline-flex items-center gap-1 rounded border border-indigo-500/30 bg-indigo-500/10 px-1.5 py-0.5 font-mono text-[10px] text-indigo-700 dark:text-indigo-300"
                >
                  {r}
                  <button
                    type="button"
                    onClick={() => setAllowedRoles(allowedRoles.filter((x) => x !== r))}
                  >
                    <X className="h-2.5 w-2.5" />
                  </button>
                </span>
              ))}
            </div>
            <div className="flex gap-1">
              <input
                value={newAllowedRole}
                onChange={(e) => setNewAllowedRole(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    addGlob(newAllowedRole, allowedRoles, setAllowedRoles, () =>
                      setNewAllowedRole("")
                    );
                  }
                }}
                placeholder="e.g. security-reviewer"
                className="flex-1 rounded border border-slate-300 bg-white px-2 py-1 font-mono text-[11px] dark:border-slate-700 dark:bg-slate-900 dark:text-white"
              />
              <button
                type="button"
                onClick={() =>
                  addGlob(newAllowedRole, allowedRoles, setAllowedRoles, () =>
                    setNewAllowedRole("")
                  )
                }
                className="rounded border border-slate-300 bg-white px-2 py-1 dark:border-slate-700 dark:bg-slate-900"
              >
                <Plus className="h-3 w-3" />
              </button>
            </div>
          </div>
          <label className="flex items-center gap-2 text-[11px] text-slate-600 dark:text-slate-300">
            <input
              type="checkbox"
              checked={allowDirectPeer}
              onChange={(e) => setAllowDirectPeer(e.target.checked)}
              className="rounded border-slate-300"
            />
            Allow direct peer messaging inside discovery boundary
          </label>
        </div>

        {/* Scoped Context Docs */}
        {store.docs.length > 0 && (
          <div>
            <label className="mb-1.5 block font-semibold text-slate-700 dark:text-slate-300">
              Scoped Master Context Docs
            </label>
            <div className="space-y-1">
              {store.docs.map((doc) => {
                const checked = contextDocIds.includes(doc.id) || doc.pinned;
                return (
                  <label
                    key={doc.id}
                    className="flex items-center justify-between rounded border border-slate-200 px-2.5 py-1.5 dark:border-slate-800"
                  >
                    <span className="flex items-center gap-2">
                      <input
                        type="checkbox"
                        disabled={doc.pinned}
                        checked={checked}
                        onChange={(e) => {
                          if (e.target.checked) {
                            setContextDocIds([...contextDocIds, doc.id]);
                          } else {
                            setContextDocIds(contextDocIds.filter((id) => id !== doc.id));
                          }
                        }}
                      />
                      <span className="font-medium text-slate-800 dark:text-slate-200">
                        {doc.title}
                      </span>
                    </span>
                    {doc.pinned && (
                      <span className="rounded bg-indigo-500/15 px-1.5 py-0.5 text-[10px] text-indigo-600 dark:text-indigo-300">
                        Pinned
                      </span>
                    )}
                  </label>
                );
              })}
            </div>
          </div>
        )}

        {/* Active Leases & Edges */}
        {(taskLeases.length > 0 || incomingEdges.length > 0 || outgoingEdges.length > 0) && (
          <div className="space-y-2 rounded-lg border border-slate-200 p-3 dark:border-slate-800">
            {taskLeases.length > 0 && (
              <div>
                <div className="mb-1 flex items-center gap-1 font-semibold text-amber-600 dark:text-amber-400">
                  <Lock className="h-3 w-3" /> Active File Leases
                </div>
                {taskLeases.map((l) => (
                  <div
                    key={l.id}
                    className="flex items-center justify-between font-mono text-[11px] text-slate-600 dark:text-slate-300"
                  >
                    <span>{l.glob_pattern}</span>
                    <span>{l.exclusive ? "Exclusive" : "Shared"}</span>
                  </div>
                ))}
              </div>
            )}
            {(incomingEdges.length > 0 || outgoingEdges.length > 0) && (
              <div>
                <div className="mb-1 font-semibold text-slate-700 dark:text-slate-300">
                  DAG Dependencies
                </div>
                <div className="space-y-1">
                  {incomingEdges.map((edge) => (
                    <div
                      key={edge.id}
                      className="flex items-center justify-between rounded bg-slate-100 px-2 py-1 text-[11px] dark:bg-slate-800"
                    >
                      <span className="flex items-center gap-1 truncate">
                        <span className="font-medium">
                          {taskMap.get(edge.from_task_id)?.title ?? edge.from_task_id}
                        </span>
                        <ArrowRight className="h-3 w-3 shrink-0 text-slate-400" />
                        <span className="font-mono text-[10px] text-indigo-500">{edge.kind}</span>
                      </span>
                      <button
                        type="button"
                        onClick={() => void store.deleteEdge(edge.id)}
                        className="text-slate-400 hover:text-rose-500"
                      >
                        <Trash2 className="h-3 w-3" />
                      </button>
                    </div>
                  ))}
                  {outgoingEdges.map((edge) => (
                    <div
                      key={edge.id}
                      className="flex items-center justify-between rounded bg-slate-100 px-2 py-1 text-[11px] dark:bg-slate-800"
                    >
                      <span className="flex items-center gap-1 truncate">
                        <span className="font-mono text-[10px] text-teal-500">{edge.kind}</span>
                        <ArrowRight className="h-3 w-3 shrink-0 text-slate-400" />
                        <span className="font-medium">
                          {taskMap.get(edge.to_task_id)?.title ?? edge.to_task_id}
                        </span>
                      </span>
                      <button
                        type="button"
                        onClick={() => void store.deleteEdge(edge.id)}
                        className="text-slate-400 hover:text-rose-500"
                      >
                        <Trash2 className="h-3 w-3" />
                      </button>
                    </div>
                  ))}
                </div>
              </div>
            )}
          </div>
        )}

        {/* Save / Delete footer */}
        <div className="flex items-center justify-between border-t border-slate-200 pt-3 dark:border-slate-800">
          <button
            type="button"
            onClick={() => void store.deleteTask(task.id)}
            className="inline-flex items-center gap-1 rounded-lg border border-rose-500/30 px-2.5 py-1.5 text-xs font-medium text-rose-600 hover:bg-rose-500/10 dark:text-rose-400"
          >
            <Trash2 className="h-3.5 w-3.5" />
            Delete Task
          </button>
          <button
            type="submit"
            disabled={saving}
            className="inline-flex items-center gap-1.5 rounded-lg bg-slate-900 px-3.5 py-1.5 text-xs font-semibold text-white transition hover:bg-slate-800 disabled:opacity-50 dark:bg-indigo-600 dark:hover:bg-indigo-500"
          >
            <Save className="h-3.5 w-3.5" />
            {saving ? "Saving..." : "Save Changes"}
          </button>
        </div>
      </form>
    </aside>
  );
}
