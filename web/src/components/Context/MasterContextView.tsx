import { useEffect, useState } from "react";
import {
  AlertTriangle,
  BookOpen,
  Check,
  FilePlus2,
  GitPullRequest,
  History,
  Pin,
  PinOff,
  Save,
  X,
} from "lucide-react";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { MasterContextRevision } from "../../types";
import { formatRelativeTime } from "../../utils/diff";
import { DiffViewer } from "../shared/DiffViewer";

interface MasterContextViewProps {
  store: LokiroStore;
}

export function MasterContextView({ store }: MasterContextViewProps) {
  const [selectedDocId, setSelectedDocId] = useState<string>(store.docs[0]?.id ?? "");
  const [rightMode, setRightMode] = useState<"editor" | "revisions" | "proposals">("editor");

  const activeDoc =
    store.docs.find((d) => d.id === selectedDocId) ?? store.docs[0] ?? null;

  const [draftTitle, setDraftTitle] = useState(activeDoc?.title ?? "");
  const [draftContent, setDraftContent] = useState(activeDoc?.content ?? "");
  const [draftSummary, setDraftSummary] = useState("");
  const [baseVersion, setBaseVersion] = useState<number>(activeDoc?.version ?? 1);
  const [saving, setSaving] = useState(false);

  const [revisions, setRevisions] = useState<MasterContextRevision[]>([]);
  const [selectedRevision, setSelectedRevision] = useState<MasterContextRevision | null>(null);
  const [reviewComments, setReviewComments] = useState<Record<string, string>>({});

  const [showNewDoc, setShowNewDoc] = useState(false);
  const [newSlug, setNewSlug] = useState("");
  const [newTitle, setNewTitle] = useState("");
  const [newTags, setNewTags] = useState("");
  const [newPinned, setNewPinned] = useState(false);
  const [newContent, setNewContent] = useState("# New Context Document\n");

  useEffect(() => {
    if (!activeDoc) return;
    setSelectedDocId(activeDoc.id);
    setDraftTitle(activeDoc.title);
    setDraftContent(activeDoc.content);
    setBaseVersion(activeDoc.version);
    setDraftSummary("");
  }, [activeDoc?.id, activeDoc?.version]);

  useEffect(() => {
    if (!activeDoc) return;
    void store.loadDocRevisions(activeDoc.id).then((list) => {
      const sorted = [...list].sort((a, b) => b.version - a.version);
      setRevisions(sorted);
      setSelectedRevision(sorted[0] ?? null);
    });
  }, [activeDoc?.id, activeDoc?.version]);

  const handleSaveDoc = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!activeDoc) return;
    setSaving(true);
    try {
      await store.updateContextDoc(activeDoc.id, {
        title: draftTitle,
        content: draftContent,
        expected_version: baseVersion,
        base_version: baseVersion,
        summary: draftSummary.trim() || "Manual edit from Web Console",
        updated_by: "human_director",
      });
    } finally {
      setSaving(false);
    }
  };

  const handleTogglePinned = async (docId: string, currentPinned: boolean, version: number) => {
    await store.updateContextDoc(docId, {
      pinned: !currentPinned,
      expected_version: version,
      base_version: version,
      summary: !currentPinned ? "Pinned to all ContextPackets" : "Unpinned from default slice",
      updated_by: "human_director",
    });
  };

  const handleCreateDoc = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!newSlug.trim() || !newTitle.trim()) return;
    const created = await store.createContextDoc({
      slug: newSlug.trim(),
      title: newTitle.trim(),
      content: newContent,
      pinned: newPinned,
      tags: newTags
        .split(",")
        .map((t) => t.trim())
        .filter(Boolean),
    });
    setShowNewDoc(false);
    setNewSlug("");
    setNewTitle("");
    setNewTags("");
    setSelectedDocId(created.id);
  };

  const pendingProposals = store.proposals.filter((p) => p.status === "pending");

  return (
    <div className="flex h-full overflow-hidden">
      {/* Left Rail: Docs Explorer */}
      <aside className="flex w-72 shrink-0 flex-col border-r border-slate-200 bg-white dark:border-slate-800 dark:bg-slate-900">
        <div className="flex items-center justify-between border-b border-slate-200 px-3.5 py-3 dark:border-slate-800">
          <div className="flex items-center gap-2 text-xs font-bold text-slate-900 dark:text-white">
            <BookOpen className="h-4 w-4 text-indigo-500" />
            Master Context Docs
          </div>
          <button
            type="button"
            onClick={() => setShowNewDoc(true)}
            className="inline-flex items-center gap-1 rounded-md bg-indigo-600 px-2 py-1 text-[11px] font-semibold text-white hover:bg-indigo-500"
          >
            <FilePlus2 className="h-3 w-3" />
            New
          </button>
        </div>

        <div className="flex-1 space-y-1.5 overflow-y-auto p-2.5">
          {store.docs.map((doc) => {
            const active = activeDoc?.id === doc.id;
            return (
              <div
                key={doc.id}
                onClick={() => {
                  setSelectedDocId(doc.id);
                  if (rightMode === "proposals") setRightMode("editor");
                }}
                className={`cursor-pointer rounded-lg border p-2.5 transition ${
                  active
                    ? "border-indigo-500 bg-indigo-500/10"
                    : "border-slate-200 bg-slate-50/60 hover:border-slate-300 dark:border-slate-800 dark:bg-slate-950/60 dark:hover:border-slate-700"
                }`}
              >
                <div className="flex items-start justify-between gap-2">
                  <div className="min-w-0">
                    <div className="truncate text-xs font-semibold text-slate-900 dark:text-white">
                      {doc.title}
                    </div>
                    <div className="truncate font-mono text-[10px] text-slate-500">
                      {doc.slug} · v{doc.version}
                    </div>
                  </div>
                  <button
                    type="button"
                    title={doc.pinned ? "Unpin document" : "Pin to all ContextPackets"}
                    onClick={(e) => {
                      e.stopPropagation();
                      void handleTogglePinned(doc.id, doc.pinned, doc.version);
                    }}
                    className={`rounded p-1 transition ${
                      doc.pinned
                        ? "bg-indigo-600 text-white"
                        : "text-slate-400 hover:bg-slate-200 dark:hover:bg-slate-800"
                    }`}
                  >
                    {doc.pinned ? <Pin className="h-3 w-3" /> : <PinOff className="h-3 w-3" />}
                  </button>
                </div>
                {doc.tags.length > 0 && (
                  <div className="mt-1.5 flex flex-wrap gap-1">
                    {doc.tags.map((tag) => (
                      <span
                        key={tag}
                        className="rounded bg-slate-200/80 px-1.5 py-0.5 text-[10px] text-slate-700 dark:bg-slate-800 dark:text-slate-300"
                      >
                        #{tag}
                      </span>
                    ))}
                  </div>
                )}
              </div>
            );
          })}
        </div>

        <div className="border-t border-slate-200 p-2.5 dark:border-slate-800">
          <button
            type="button"
            onClick={() => setRightMode("proposals")}
            className={`flex w-full items-center justify-between rounded-lg border px-3 py-2 text-xs font-semibold transition ${
              rightMode === "proposals"
                ? "border-violet-500 bg-violet-500/15 text-violet-700 dark:text-violet-300"
                : "border-slate-200 bg-slate-50 text-slate-700 hover:bg-slate-100 dark:border-slate-800 dark:bg-slate-950 dark:text-slate-200"
            }`}
          >
            <span className="flex items-center gap-1.5">
              <GitPullRequest className="h-3.5 w-3.5" />
              Patch Proposals
            </span>
            <span className="rounded-full bg-violet-600 px-1.5 py-0.2 font-mono text-[10px] text-white">
              {pendingProposals.length}
            </span>
          </button>
        </div>
      </aside>

      {/* Main Content Area */}
      <div className="flex flex-1 flex-col overflow-hidden bg-slate-50 dark:bg-slate-950">
        {/* Sub-header */}
        <div className="flex flex-wrap items-center justify-between gap-2 border-b border-slate-200 bg-white px-5 py-2.5 dark:border-slate-800 dark:bg-slate-950">
          <div className="flex items-center gap-2">
            {(
              [
                { id: "editor", label: "Markdown Editor", Icon: BookOpen },
                { id: "revisions", label: `Revision History (${revisions.length})`, Icon: History },
                {
                  id: "proposals",
                  label: `Agent Patch Proposals (${store.proposals.length})`,
                  Icon: GitPullRequest,
                },
              ] as const
            ).map(({ id, label, Icon }) => (
              <button
                key={id}
                type="button"
                onClick={() => setRightMode(id)}
                className={`inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-medium transition ${
                  rightMode === id
                    ? "bg-indigo-600 text-white"
                    : "text-slate-600 hover:bg-slate-100 dark:text-slate-400 dark:hover:bg-slate-900"
                }`}
              >
                <Icon className="h-3.5 w-3.5" />
                {label}
              </button>
            ))}
          </div>

          {activeDoc && rightMode === "editor" && (
            <div className="flex items-center gap-2 font-mono text-[11px] text-slate-500">
              <span>base_version: v{baseVersion}</span>
              {activeDoc.version !== baseVersion && (
                <span className="inline-flex items-center gap-1 rounded bg-amber-500/15 px-2 py-0.5 text-amber-600 dark:text-amber-300">
                  <AlertTriangle className="h-3 w-3" /> Newer v{activeDoc.version} exists
                </span>
              )}
            </div>
          )}
        </div>

        {/* Views */}
        <div className="flex-1 overflow-y-auto p-5">
          {rightMode === "editor" && activeDoc && (
            <form onSubmit={handleSaveDoc} className="mx-auto flex h-full max-w-4xl flex-col gap-3">
              <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                <div>
                  <label className="mb-1 block text-xs font-semibold text-slate-700 dark:text-slate-300">
                    Document Title
                  </label>
                  <input
                    value={draftTitle}
                    onChange={(e) => setDraftTitle(e.target.value)}
                    className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-xs text-slate-900 outline-none focus:border-indigo-500 dark:border-slate-700 dark:bg-slate-900 dark:text-white"
                  />
                </div>
                <div>
                  <label className="mb-1 block text-xs font-semibold text-slate-700 dark:text-slate-300">
                    Revision Summary
                  </label>
                  <input
                    value={draftSummary}
                    onChange={(e) => setDraftSummary(e.target.value)}
                    placeholder="What changed in this revision?"
                    className="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-xs text-slate-900 outline-none focus:border-indigo-500 dark:border-slate-700 dark:bg-slate-900 dark:text-white"
                  />
                </div>
              </div>

              <div className="flex flex-1 flex-col">
                <label className="mb-1 block text-xs font-semibold text-slate-700 dark:text-slate-300">
                  Markdown Content
                </label>
                <textarea
                  value={draftContent}
                  onChange={(e) => setDraftContent(e.target.value)}
                  rows={16}
                  className="min-h-[320px] flex-1 rounded-xl border border-slate-300 bg-white p-4 font-mono text-xs leading-relaxed text-slate-900 outline-none focus:border-indigo-500 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-100"
                />
              </div>

              <div className="flex items-center justify-between">
                <span className="text-[11px] text-slate-500 dark:text-slate-400">
                  Last updated by <strong className="font-mono">{activeDoc.updated_by}</strong>{" "}
                  ({formatRelativeTime(activeDoc.updated_at)})
                </span>
                <button
                  type="submit"
                  disabled={saving}
                  className="inline-flex items-center gap-1.5 rounded-lg bg-indigo-600 px-4 py-2 text-xs font-semibold text-white hover:bg-indigo-500 disabled:opacity-50"
                >
                  <Save className="h-3.5 w-3.5" />
                  {saving ? "Committing..." : `Save Revision (base v${baseVersion})`}
                </button>
              </div>
            </form>
          )}

          {rightMode === "revisions" && activeDoc && (
            <div className="mx-auto grid max-w-5xl grid-cols-1 gap-4 lg:grid-cols-3">
              <div className="space-y-2">
                {revisions.length === 0 && (
                  <div className="rounded-xl border border-dashed border-slate-300 p-4 text-xs text-slate-500 dark:border-slate-800">
                    No historical revisions recorded yet.
                  </div>
                )}
                {revisions.map((rev) => (
                  <button
                    key={rev.id}
                    type="button"
                    onClick={() => setSelectedRevision(rev)}
                    className={`w-full rounded-xl border p-3 text-left transition ${
                      selectedRevision?.id === rev.id
                        ? "border-indigo-500 bg-indigo-500/10"
                        : "border-slate-200 bg-white hover:border-slate-300 dark:border-slate-800 dark:bg-slate-900"
                    }`}
                  >
                    <div className="flex items-center justify-between">
                      <span className="font-mono text-xs font-bold text-indigo-600 dark:text-indigo-300">
                        v{rev.version}
                      </span>
                      <span className="text-[10px] text-slate-400">
                        {formatRelativeTime(rev.created_at)}
                      </span>
                    </div>
                    <div className="mt-1 text-xs font-medium text-slate-800 dark:text-slate-100">
                      {rev.summary}
                    </div>
                    <div className="mt-0.5 font-mono text-[10px] text-slate-500">
                      by {rev.author}
                    </div>
                  </button>
                ))}
              </div>
              <div className="lg:col-span-2">
                {selectedRevision ? (
                  <DiffViewer
                    before={
                      revisions.find((r) => r.version === selectedRevision.version - 1)?.content ??
                      ""
                    }
                    after={selectedRevision.content}
                    beforeLabel={`v${Math.max(0, selectedRevision.version - 1)}`}
                    afterLabel={`v${selectedRevision.version}`}
                  />
                ) : (
                  <div className="rounded-xl border border-dashed border-slate-300 p-8 text-center text-xs text-slate-500 dark:border-slate-800">
                    Select a revision to inspect its line diff.
                  </div>
                )}
              </div>
            </div>
          )}

          {rightMode === "proposals" && (
            <div className="mx-auto max-w-4xl space-y-4">
              {store.proposals.length === 0 && (
                <div className="rounded-xl border border-dashed border-slate-300 p-8 text-center text-xs text-slate-500 dark:border-slate-800">
                  No agent context patch proposals yet. Agents propose edits via{" "}
                  <code>context_propose_patch</code>.
                </div>
              )}
              {store.proposals.map((prop) => {
                const targetDoc = store.docs.find((d) => d.id === prop.doc_id);
                const isStale = targetDoc && targetDoc.version !== prop.base_version;
                return (
                  <div
                    key={prop.id}
                    className="rounded-xl border border-slate-200 bg-white p-4 shadow-xs dark:border-slate-800 dark:bg-slate-900"
                  >
                    <div className="mb-3 flex flex-wrap items-start justify-between gap-2">
                      <div>
                        <div className="flex items-center gap-2">
                          <span className="text-sm font-semibold text-slate-900 dark:text-white">
                            {targetDoc?.title ?? prop.doc_id}
                          </span>
                          <span className="rounded bg-slate-100 px-1.5 py-0.5 font-mono text-[10px] text-slate-600 dark:bg-slate-800 dark:text-slate-300">
                            base v{prop.base_version}
                            {targetDoc ? ` (current v${targetDoc.version})` : ""}
                          </span>
                          <span
                            className={`rounded-full px-2 py-0.5 text-[10px] font-semibold uppercase ${
                              prop.status === "pending"
                                ? "bg-violet-500/15 text-violet-600 dark:text-violet-300"
                                : prop.status === "applied" || prop.status === "approved"
                                ? "bg-emerald-500/15 text-emerald-600 dark:text-emerald-300"
                                : "bg-rose-500/15 text-rose-600 dark:text-rose-300"
                            }`}
                          >
                            {prop.status}
                          </span>
                        </div>
                        <p className="mt-1 text-xs font-medium text-slate-700 dark:text-slate-200">
                          {prop.diff_summary}
                        </p>
                        <p className="mt-0.5 text-[11px] text-slate-500 dark:text-slate-400">
                          Rationale: {prop.rationale} · Proposer:{" "}
                          <span className="font-mono">{prop.proposer_agent_id ?? "agent"}</span>
                        </p>
                      </div>
                      {isStale && prop.status === "pending" && (
                        <span className="inline-flex items-center gap-1 rounded border border-amber-500/40 bg-amber-500/10 px-2 py-1 text-[11px] font-medium text-amber-700 dark:text-amber-300">
                          <AlertTriangle className="h-3.5 w-3.5" />
                          Base version superseded
                        </span>
                      )}
                    </div>

                    <DiffViewer
                      before={targetDoc?.content ?? ""}
                      after={prop.proposed_content}
                      beforeLabel={`Current (v${targetDoc?.version ?? prop.base_version})`}
                      afterLabel="Proposed Patch"
                    />

                    {prop.status === "pending" && (
                      <div className="mt-3 flex flex-wrap items-center justify-between gap-2">
                        <input
                          value={reviewComments[prop.id] ?? ""}
                          onChange={(e) =>
                            setReviewComments((prev) => ({
                              ...prev,
                              [prop.id]: e.target.value,
                            }))
                          }
                          placeholder="Optional review note..."
                          className="min-w-[220px] flex-1 rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-xs dark:border-slate-700 dark:bg-slate-950 dark:text-white"
                        />
                        <div className="flex items-center gap-2">
                          <button
                            type="button"
                            onClick={() =>
                              void store.resolveProposal(prop.id, {
                                decision: "rejected",
                                review_comment: reviewComments[prop.id],
                              })
                            }
                            className="inline-flex items-center gap-1 rounded-lg border border-rose-500/40 px-3 py-1.5 text-xs font-semibold text-rose-600 hover:bg-rose-500/10 dark:text-rose-300"
                          >
                            <X className="h-3.5 w-3.5" />
                            Reject
                          </button>
                          <button
                            type="button"
                            onClick={() =>
                              void store.resolveProposal(prop.id, {
                                decision: "approved",
                                review_comment: reviewComments[prop.id],
                              })
                            }
                            className="inline-flex items-center gap-1 rounded-lg bg-emerald-600 px-3.5 py-1.5 text-xs font-semibold text-white hover:bg-emerald-500"
                          >
                            <Check className="h-3.5 w-3.5" />
                            Approve &amp; Apply
                          </button>
                        </div>
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          )}
        </div>
      </div>

      {/* Create Context Doc Modal */}
      {showNewDoc && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-slate-950/60 p-4 backdrop-blur-xs">
          <form
            onSubmit={handleCreateDoc}
            className="w-full max-w-lg rounded-xl border border-slate-200 bg-white p-5 shadow-2xl dark:border-slate-800 dark:bg-slate-900"
          >
            <div className="mb-4 flex items-center justify-between">
              <h3 className="text-sm font-semibold text-slate-900 dark:text-white">
                New Master Context Document
              </h3>
              <button
                type="button"
                onClick={() => setShowNewDoc(false)}
                className="rounded p-1 text-slate-400 hover:bg-slate-100 dark:hover:bg-slate-800"
              >
                <X className="h-4 w-4" />
              </button>
            </div>
            <div className="space-y-3 text-xs">
              <div className="grid grid-cols-2 gap-3">
                <div>
                  <label className="mb-1 block font-medium">Slug (unique)</label>
                  <input
                    required
                    value={newSlug}
                    onChange={(e) => setNewSlug(e.target.value)}
                    placeholder="e.g. testing-strategy"
                    className="w-full rounded-lg border border-slate-300 bg-white px-3 py-1.5 font-mono dark:border-slate-700 dark:bg-slate-950 dark:text-white"
                  />
                </div>
                <div>
                  <label className="mb-1 block font-medium">Title</label>
                  <input
                    required
                    value={newTitle}
                    onChange={(e) => setNewTitle(e.target.value)}
                    placeholder="e.g. Testing Strategy"
                    className="w-full rounded-lg border border-slate-300 bg-white px-3 py-1.5 dark:border-slate-700 dark:bg-slate-950 dark:text-white"
                  />
                </div>
              </div>
              <div>
                <label className="mb-1 block font-medium">Tags (comma-separated)</label>
                <input
                  value={newTags}
                  onChange={(e) => setNewTags(e.target.value)}
                  placeholder="rust, security, api"
                  className="w-full rounded-lg border border-slate-300 bg-white px-3 py-1.5 dark:border-slate-700 dark:bg-slate-950 dark:text-white"
                />
              </div>
              <label className="flex items-center gap-2">
                <input
                  type="checkbox"
                  checked={newPinned}
                  onChange={(e) => setNewPinned(e.target.checked)}
                />
                <span>Pinned (always injected into every agent ContextPacket)</span>
              </label>
              <div>
                <label className="mb-1 block font-medium">Markdown Content</label>
                <textarea
                  rows={6}
                  value={newContent}
                  onChange={(e) => setNewContent(e.target.value)}
                  className="w-full rounded-lg border border-slate-300 bg-white p-3 font-mono dark:border-slate-700 dark:bg-slate-950 dark:text-white"
                />
              </div>
            </div>
            <div className="mt-4 flex justify-end gap-2">
              <button
                type="button"
                onClick={() => setShowNewDoc(false)}
                className="rounded-lg border border-slate-200 px-3 py-1.5 text-xs font-medium dark:border-slate-700"
              >
                Cancel
              </button>
              <button
                type="submit"
                className="rounded-lg bg-indigo-600 px-3.5 py-1.5 text-xs font-semibold text-white hover:bg-indigo-500"
              >
                Create Document
              </button>
            </div>
          </form>
        </div>
      )}
    </div>
  );
}
