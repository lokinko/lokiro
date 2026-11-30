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
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { MasterContextRevision } from "../../types";
import { formatRelativeTime } from "../../utils/diff";
import { DiffViewer } from "../shared/DiffViewer";

interface MasterContextViewProps {
  store: LokiroStore;
}

function slugify(input: string): string {
  const trimmed = input.trim();
  if (!trimmed) return "";
  const ascii = trimmed
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "");
  if (ascii) return ascii;
  // Deterministic readable fallback for non-ASCII (e.g. Chinese) titles
  let hash = 2166136261;
  for (let i = 0; i < trimmed.length; i++) {
    hash ^= trimmed.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  return `doc-${(hash >>> 0).toString(36).slice(0, 6)}`;
}

export function MasterContextView({ store }: MasterContextViewProps) {
  const { t } = useI18n();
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
  const [newTitle, setNewTitle] = useState("");
  const [newSlug, setNewSlug] = useState("");
  const [slugTouched, setSlugTouched] = useState(false);
  const [newTags, setNewTags] = useState("");
  const [newPinned, setNewPinned] = useState(false);
  const [newContent, setNewContent] = useState("# New Context Document\n");
  const [creatingDoc, setCreatingDoc] = useState(false);

  useEffect(() => {
    if (!showNewDoc) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        setShowNewDoc(false);
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [showNewDoc]);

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
    } catch {
      // updateContextDoc already notifies on 409 conflict or API error
    } finally {
      setSaving(false);
    }
  };

  const handleTogglePinned = async (docId: string, currentPinned: boolean, version: number) => {
    try {
      await store.updateContextDoc(docId, {
        pinned: !currentPinned,
        expected_version: version,
        base_version: version,
        summary: !currentPinned ? "Pinned to all ContextPackets" : "Unpinned from default slice",
        updated_by: "human_director",
      });
    } catch {
      // updateContextDoc already displays an error toast
    }
  };

  const handleCreateDoc = async (e: React.FormEvent) => {
    e.preventDefault();
    const resolvedSlug = (newSlug.trim() || slugify(newTitle)).trim();
    if (!resolvedSlug || !newTitle.trim() || creatingDoc) return;
    setCreatingDoc(true);
    try {
      const created = await store.createContextDoc({
        slug: resolvedSlug,
        title: newTitle.trim(),
        content: newContent,
        pinned: newPinned,
        tags: newTags
          .split(",")
          .map((tag) => tag.trim())
          .filter(Boolean),
      });
      setShowNewDoc(false);
      setNewSlug("");
      setSlugTouched(false);
      setNewTitle("");
      setNewTags("");
      setNewPinned(false);
      setNewContent("# New Context Document\n");
      setSelectedDocId(created.id);
      setRightMode("editor");
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("创建文档失败", "Failed to create document")
      );
    } finally {
      setCreatingDoc(false);
    }
  };

  const handleResolveProposal = async (
    proposalId: string,
    decision: "approved" | "rejected"
  ) => {
    try {
      await store.resolveProposal(proposalId, {
        decision,
        review_comment: reviewComments[proposalId],
      });
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("处理提案失败", "Failed to resolve proposal")
      );
    }
  };

  const proposalStatusLabel = (status: string) => {
    if (status === "pending") return t("待审批", "Pending");
    if (status === "approved") return t("已批准", "Approved");
    if (status === "applied") return t("已应用", "Applied");
    if (status === "rejected") return t("已拒绝", "Rejected");
    if (status === "superseded") return t("已过时", "Superseded");
    return status;
  };

  const pendingProposals = store.proposals.filter((p) => p.status === "pending");

  return (
    <div className="flex h-full flex-col overflow-hidden md:flex-row">
      {/* Left Rail: Responsive Document List */}
      <aside className="flex w-full shrink-0 flex-col border-b border-zinc-200/80 bg-white md:w-64 md:border-b-0 md:border-r dark:border-zinc-800/80 dark:bg-zinc-900">
        <div className="flex items-center justify-between border-b border-zinc-200/80 px-3.5 py-2.5 md:py-3 dark:border-zinc-800/80">
          <span className="text-xs font-semibold text-zinc-900 dark:text-zinc-100">
            {t("上下文文档", "Documents")}
          </span>
          <button
            type="button"
            onClick={() => setShowNewDoc(true)}
            className="inline-flex items-center gap-1 rounded-lg bg-zinc-900 px-2 py-1 text-[11px] font-medium text-white transition hover:bg-zinc-800 dark:bg-zinc-100 dark:text-zinc-950 dark:hover:bg-white"
          >
            <FilePlus2 className="h-3 w-3" />
            {t("新建", "New")}
          </button>
        </div>

        <div className="flex gap-1.5 overflow-x-auto p-2 md:flex-1 md:flex-col md:space-y-1 md:overflow-x-hidden md:overflow-y-auto">
          {store.docs.length === 0 && (
            <div className="px-2 py-2 text-xs text-zinc-400 md:py-6 md:text-center">
              {t("暂无文档", "No documents yet")}
            </div>
          )}
          {store.docs.map((doc) => {
            const active = activeDoc?.id === doc.id && rightMode !== "proposals";
            return (
              <div
                key={doc.id}
                onClick={() => {
                  setSelectedDocId(doc.id);
                  if (rightMode === "proposals") setRightMode("editor");
                }}
                className={`group shrink-0 cursor-pointer rounded-xl px-3 py-2 transition md:shrink md:py-2.5 ${
                  active
                    ? "bg-zinc-100 dark:bg-zinc-800/90"
                    : "hover:bg-zinc-50 dark:hover:bg-zinc-800/40"
                }`}
              >
                <div className="flex items-start justify-between gap-2">
                  <div className="min-w-0">
                    <div className="truncate text-xs font-medium text-zinc-900 dark:text-zinc-100">
                      {doc.title}
                    </div>
                    <div className="mt-0.5 truncate font-mono text-[10px] text-zinc-400">
                      v{doc.version} · {doc.slug}
                    </div>
                  </div>
                  <button
                    type="button"
                    aria-label={
                      doc.pinned
                        ? t("取消置顶", "Unpin document")
                        : t("置顶到全部上下文包", "Pin to all agents")
                    }
                    title={
                      doc.pinned
                        ? t("取消置顶", "Unpin document")
                        : t("置顶到全部上下文包", "Pin to all agents")
                    }
                    onClick={(e) => {
                      e.stopPropagation();
                      void handleTogglePinned(doc.id, doc.pinned, doc.version);
                    }}
                    className={`rounded-md p-1 transition ${
                      doc.pinned
                        ? "text-indigo-600 dark:text-indigo-400"
                        : "text-zinc-400 hover:text-zinc-600 focus-visible:opacity-100 sm:[@media(hover:hover)]:opacity-0 sm:group-hover:opacity-100 dark:text-zinc-500 dark:hover:text-zinc-300"
                    }`}
                  >
                    {doc.pinned ? <Pin className="h-3 w-3" /> : <PinOff className="h-3 w-3" />}
                  </button>
                </div>
              </div>
            );
          })}
        </div>
      </aside>

      {/* Main Content Area */}
      <div className="flex flex-1 flex-col overflow-hidden bg-zinc-50 dark:bg-zinc-950">
        {/* Clean Sub-header */}
        <div className="flex flex-wrap items-center justify-between gap-2 border-b border-zinc-200/80 bg-white/70 px-5 py-2 backdrop-blur-xs dark:border-zinc-800/80 dark:bg-zinc-950/70">
          <div className="inline-flex rounded-lg bg-zinc-100 p-0.5 dark:bg-zinc-900">
            {(
              [
                { id: "editor", label: t("编辑", "Editor"), Icon: BookOpen },
                { id: "revisions", label: t(`历史 (${revisions.length})`, `History (${revisions.length})`), Icon: History },
                {
                  id: "proposals",
                  label: t("变更提案", "Proposals"),
                  Icon: GitPullRequest,
                  badge: pendingProposals.length > 0 ? pendingProposals.length : undefined,
                },
              ] as Array<{
                id: "editor" | "revisions" | "proposals";
                label: string;
                Icon: typeof BookOpen;
                badge?: number;
              }>
            ).map(({ id, label, Icon, badge }) => (
              <button
                key={id}
                type="button"
                onClick={() => setRightMode(id)}
                className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 text-xs font-medium transition ${
                  rightMode === id
                    ? "bg-white text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-zinc-100"
                    : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
                }`}
              >
                <Icon className="h-3.5 w-3.5" />
                {label}
                {badge !== undefined && (
                  <span className="rounded-full bg-indigo-600 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-white">
                    {badge}
                  </span>
                )}
              </button>
            ))}
          </div>

          {activeDoc && rightMode === "editor" && (
            <div className="flex items-center gap-2 text-[11px] text-zinc-400">
              <span>
                v{baseVersion} · {formatRelativeTime(activeDoc.updated_at)}
              </span>
              {activeDoc.version !== baseVersion && (
                <span className="inline-flex items-center gap-1 rounded-md bg-amber-500/10 px-2 py-0.5 text-amber-600 dark:text-amber-300">
                  <AlertTriangle className="h-3 w-3" /> {t(`已有新版 v${activeDoc.version}`, `Newer v${activeDoc.version}`)}
                </span>
              )}
            </div>
          )}
        </div>

        {/* Views */}
        <div className="flex-1 overflow-y-auto p-5 md:p-6">
          {(rightMode === "editor" || rightMode === "revisions") && !activeDoc && (
            <div className="mx-auto mt-12 flex max-w-sm flex-col items-center justify-center rounded-2xl border border-dashed border-zinc-200 bg-white p-10 text-center dark:border-zinc-800 dark:bg-zinc-900/60">
              <BookOpen className="mb-3 h-7 w-7 text-zinc-400" />
              <h3 className="text-sm font-semibold text-zinc-900 dark:text-zinc-100">
                {t("暂无上下文文档", "No Context Documents")}
              </h3>
              <p className="mt-1 text-xs leading-relaxed text-zinc-500 dark:text-zinc-400">
                {t(
                  "创建架构规范、接口契约或开发准则，智能体将在执行任务时自动读取。",
                  "Create architecture specs or guidelines so agents share the same source of truth."
                )}
              </p>
              <button
                type="button"
                onClick={() => setShowNewDoc(true)}
                className="mt-4 inline-flex items-center gap-1.5 rounded-lg bg-indigo-600 px-3.5 py-1.5 text-xs font-medium text-white transition hover:bg-indigo-500"
              >
                <FilePlus2 className="h-3.5 w-3.5" />
                {t("新建文档", "New Document")}
              </button>
            </div>
          )}

          {rightMode === "editor" && activeDoc && (
            <form
              onSubmit={handleSaveDoc}
              className="mx-auto flex h-full max-w-3xl flex-col gap-4"
            >
              <input
                value={draftTitle}
                onChange={(e) => setDraftTitle(e.target.value)}
                placeholder={t("文档标题", "Document title")}
                className="bg-transparent text-xl font-semibold tracking-tight text-zinc-900 outline-none placeholder:text-zinc-400 dark:text-zinc-100"
              />

              <textarea
                value={draftContent}
                onChange={(e) => setDraftContent(e.target.value)}
                rows={16}
                placeholder={t("在此编写共享的 Markdown 上下文...", "Write markdown context for agents...")}
                className="min-h-[340px] flex-1 rounded-2xl border border-zinc-200/80 bg-white p-5 font-mono text-xs leading-relaxed text-zinc-800 outline-none transition focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200"
              />

              <div className="flex flex-wrap items-center gap-2.5">
                <input
                  value={draftSummary}
                  onChange={(e) => setDraftSummary(e.target.value)}
                  placeholder={t("本次修改说明（可选）...", "Optional note about this change...")}
                  className="min-w-[200px] flex-1 rounded-lg border border-zinc-200 bg-white px-3 py-1.5 text-xs text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
                />
                <button
                  type="submit"
                  disabled={saving}
                  className="inline-flex items-center gap-1.5 rounded-lg bg-indigo-600 px-4 py-1.5 text-xs font-medium text-white transition hover:bg-indigo-500 disabled:opacity-50"
                >
                  <Save className="h-3.5 w-3.5" />
                  {saving ? t("保存中...", "Saving...") : t("保存", "Save")}
                </button>
              </div>
            </form>
          )}

          {rightMode === "revisions" && activeDoc && (
            <div className="mx-auto grid max-w-5xl grid-cols-1 gap-4 lg:grid-cols-3">
              <div className="space-y-2">
                {revisions.length === 0 && (
                  <div className="rounded-xl border border-dashed border-zinc-200 p-6 text-center text-xs text-zinc-400 dark:border-zinc-800">
                    {t("暂无历史版本。", "No revisions yet.")}
                  </div>
                )}
                {revisions.map((rev) => (
                  <button
                    key={rev.id}
                    type="button"
                    onClick={() => setSelectedRevision(rev)}
                    className={`w-full rounded-xl border p-3 text-left transition ${
                      selectedRevision?.id === rev.id
                        ? "border-indigo-500 bg-indigo-500/5"
                        : "border-zinc-200/80 bg-white hover:border-zinc-300 dark:border-zinc-800 dark:bg-zinc-900"
                    }`}
                  >
                    <div className="flex items-center justify-between">
                      <span className="font-mono text-xs font-semibold text-indigo-600 dark:text-indigo-400">
                        v{rev.version}
                      </span>
                      <span className="text-[10px] text-zinc-400">
                        {formatRelativeTime(rev.created_at)}
                      </span>
                    </div>
                    <div className="mt-1 text-xs font-medium text-zinc-800 dark:text-zinc-200">
                      {rev.summary}
                    </div>
                    <div className="mt-0.5 font-mono text-[10px] text-zinc-400">
                      {rev.author}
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
                  <div className="rounded-xl border border-dashed border-zinc-200 p-10 text-center text-xs text-zinc-400 dark:border-zinc-800">
                    {t("选择一个版本查看差异。", "Select a revision to view changes.")}
                  </div>
                )}
              </div>
            </div>
          )}

          {rightMode === "proposals" && (
            <div className="mx-auto max-w-3xl space-y-4">
              {store.proposals.length === 0 && (
                <div className="rounded-2xl border border-dashed border-zinc-200 bg-white p-10 text-center text-xs text-zinc-400 dark:border-zinc-800 dark:bg-zinc-900">
                  {t("暂无智能体提交的变更提案。", "No agent patch proposals yet.")}
                </div>
              )}
              {store.proposals.map((prop) => {
                const targetDoc = store.docs.find((d) => d.id === prop.doc_id);
                const isStale = targetDoc && targetDoc.version !== prop.base_version;
                return (
                  <div
                    key={prop.id}
                    className="rounded-2xl border border-zinc-200/80 bg-white p-4 shadow-2xs dark:border-zinc-800 dark:bg-zinc-900"
                  >
                    <div className="mb-3 flex flex-wrap items-start justify-between gap-2">
                      <div>
                        <div className="flex items-center gap-2">
                          <span className="text-sm font-semibold text-zinc-900 dark:text-zinc-100">
                            {targetDoc?.title ?? prop.doc_id}
                          </span>
                          <span
                            className={`rounded-full px-2 py-0.5 text-[10px] font-medium ${
                              prop.status === "pending"
                                ? "bg-indigo-500/10 text-indigo-600 dark:text-indigo-300"
                                : prop.status === "applied" || prop.status === "approved"
                                ? "bg-emerald-500/10 text-emerald-600 dark:text-emerald-300"
                                : "bg-rose-500/10 text-rose-600 dark:text-rose-300"
                            }`}
                          >
                            {proposalStatusLabel(prop.status)}
                          </span>
                        </div>
                        <p className="mt-1 text-xs font-medium text-zinc-700 dark:text-zinc-200">
                          {prop.diff_summary}
                        </p>
                        <p className="mt-0.5 text-[11px] text-zinc-500 dark:text-zinc-400">
                          {prop.rationale} ·{" "}
                          <span className="font-mono">{prop.proposer_agent_id ?? "agent"}</span>
                        </p>
                      </div>
                      {isStale && prop.status === "pending" && (
                        <span className="inline-flex items-center gap-1 rounded-lg bg-amber-500/10 px-2 py-1 text-[11px] font-medium text-amber-700 dark:text-amber-300">
                          <AlertTriangle className="h-3 w-3" />
                          {t(`基线版本已过期 v${prop.base_version}`, `Outdated base v${prop.base_version}`)}
                        </span>
                      )}
                    </div>

                    <DiffViewer
                      before={targetDoc?.content ?? ""}
                      after={prop.proposed_content}
                      beforeLabel={t(`当前 v${targetDoc?.version ?? prop.base_version}`, `Current (v${targetDoc?.version ?? prop.base_version})`)}
                      afterLabel={t("提案内容", "Proposed")}
                    />

                    {prop.status === "pending" && (
                      <div className="mt-3 flex flex-wrap items-center gap-2">
                        <input
                          value={reviewComments[prop.id] ?? ""}
                          onChange={(e) =>
                            setReviewComments((prev) => ({
                              ...prev,
                              [prop.id]: e.target.value,
                            }))
                          }
                          placeholder={t("可选审批备注...", "Optional review note...")}
                          className="min-w-[200px] flex-1 rounded-lg border border-zinc-200 bg-white px-3 py-1.5 text-xs outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100"
                        />
                        <button
                          type="button"
                          onClick={() => void handleResolveProposal(prop.id, "rejected")}
                          className="inline-flex items-center gap-1 rounded-lg border border-zinc-200 px-3 py-1.5 text-xs font-medium text-zinc-600 transition hover:border-rose-500/40 hover:bg-rose-500/10 hover:text-rose-600 dark:border-zinc-800 dark:text-zinc-300"
                        >
                          <X className="h-3.5 w-3.5" />
                          {t("拒绝", "Reject")}
                        </button>
                        <button
                          type="button"
                          onClick={() => void handleResolveProposal(prop.id, "approved")}
                          className="inline-flex items-center gap-1 rounded-lg bg-emerald-600 px-3.5 py-1.5 text-xs font-medium text-white transition hover:bg-emerald-500"
                        >
                          <Check className="h-3.5 w-3.5" />
                          {t("批准并应用", "Approve & Apply")}
                        </button>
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
        <div
          role="dialog"
          aria-modal="true"
          className="fixed inset-0 z-50 flex items-center justify-center bg-zinc-950/50 p-4 backdrop-blur-xs"
          onClick={() => setShowNewDoc(false)}
        >
          <form
            onClick={(e) => e.stopPropagation()}
            onSubmit={handleCreateDoc}
            className="w-full max-w-lg rounded-2xl border border-zinc-200 bg-white p-5 shadow-2xl dark:border-zinc-800 dark:bg-zinc-900"
          >
            <div className="mb-4 flex items-center justify-between">
              <h3 className="text-sm font-semibold text-zinc-900 dark:text-zinc-100">
                {t("新建上下文文档", "New Document")}
              </h3>
              <button
                type="button"
                onClick={() => setShowNewDoc(false)}
                className="rounded-lg p-1 text-zinc-400 hover:bg-zinc-100 dark:hover:bg-zinc-800"
              >
                <X className="h-4 w-4" />
              </button>
            </div>
            <div className="space-y-3 text-xs">
              <div className="grid grid-cols-2 gap-3">
                <div>
                  <label className="mb-1 block font-medium text-zinc-700 dark:text-zinc-300">
                    {t("标题", "Title")}
                  </label>
                  <input
                    required
                    autoFocus
                    value={newTitle}
                    onChange={(e) => {
                      setNewTitle(e.target.value);
                      if (!slugTouched) setNewSlug(slugify(e.target.value));
                    }}
                    placeholder="e.g. Testing Strategy"
                    className="w-full rounded-lg border border-zinc-200 bg-white px-3 py-1.5 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100"
                  />
                </div>
                <div>
                  <label className="mb-1 block font-medium text-zinc-700 dark:text-zinc-300">
                    {t("标识 (Slug)", "Slug")}
                  </label>
                  <input
                    required
                    value={newSlug}
                    onChange={(e) => {
                      setSlugTouched(true);
                      setNewSlug(e.target.value);
                    }}
                    placeholder="testing-strategy"
                    className="w-full rounded-lg border border-zinc-200 bg-white px-3 py-1.5 font-mono outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100"
                  />
                </div>
              </div>
              <div>
                <label className="mb-1 block font-medium text-zinc-700 dark:text-zinc-300">
                  {t("标签（可选）", "Tags (optional)")}
                </label>
                <input
                  value={newTags}
                  onChange={(e) => setNewTags(e.target.value)}
                  placeholder="rust, security, api"
                  className="w-full rounded-lg border border-zinc-200 bg-white px-3 py-1.5 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100"
                />
              </div>
              <label className="flex items-center gap-2 text-zinc-600 dark:text-zinc-300">
                <input
                  type="checkbox"
                  checked={newPinned}
                  onChange={(e) => setNewPinned(e.target.checked)}
                  className="accent-indigo-600"
                />
                <span>{t("置顶（自动注入到所有智能体上下文）", "Pin to every agent context packet")}</span>
              </label>
              <div>
                <label className="mb-1 block font-medium text-zinc-700 dark:text-zinc-300">
                  {t("内容", "Content")}
                </label>
                <textarea
                  rows={6}
                  value={newContent}
                  onChange={(e) => setNewContent(e.target.value)}
                  className="w-full rounded-lg border border-zinc-200 bg-white p-3 font-mono outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100"
                />
              </div>
            </div>
            <div className="mt-5 flex justify-end gap-2">
              <button
                type="button"
                onClick={() => setShowNewDoc(false)}
                className="rounded-lg px-3 py-1.5 text-xs font-medium text-zinc-600 hover:bg-zinc-100 dark:text-zinc-400 dark:hover:bg-zinc-800"
              >
                {t("取消", "Cancel")}
              </button>
              <button
                type="submit"
                disabled={creatingDoc}
                className="rounded-lg bg-indigo-600 px-3.5 py-1.5 text-xs font-medium text-white hover:bg-indigo-500 disabled:opacity-50"
              >
                {creatingDoc ? t("创建中...", "Creating...") : t("创建", "Create")}
              </button>
            </div>
          </form>
        </div>
      )}
    </div>
  );
}
