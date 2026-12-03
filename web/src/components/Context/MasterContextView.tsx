import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { AlertTriangle, BookOpen, Check, FilePlus2, GitPullRequest, History, Layers, Pin, PinOff, RefreshCw, RotateCcw, Save, Tag, X } from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { MasterContextRevision, WorkspaceArchMapPreview } from "../../types";
import { formatRelativeTime } from "../../utils/diff";
import { isContextDocDirty } from "../../utils/taskInteraction";
import { DiffViewer } from "../shared/DiffViewer";
import { ModalShell } from "../shared/ModalShell";

interface MasterContextViewProps { store: LokiroStore; }

const DEFAULT_CONTEXT_BUDGET = 8192;
const utf8Encoder = new TextEncoder();

function estimateTokens(text: string): number {
  if (!text) return 0;
  return Math.ceil(utf8Encoder.encode(text).length / 4);
}

function parseTagsCsv(raw: string): string[] {
  return raw
    .split(",")
    .map((tag) => tag.trim())
    .filter(Boolean);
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
  for (let i = 0; i < trimmed.length; i++) { hash ^= trimmed.charCodeAt(i); hash = Math.imul(hash, 16777619); }
  return `doc-${(hash >>> 0).toString(36).slice(0, 6)}`;
}

export function MasterContextView({ store }: MasterContextViewProps) {
  const { t } = useI18n();
  const [selectedDocId, setSelectedDocId] = useState<string>(store.docs[0]?.id ?? "");
  const [rightMode, setRightMode] = useState<"editor" | "revisions" | "proposals" | "arch_map">("editor");

  const activeDoc = store.docs.find((d) => d.id === selectedDocId) ?? store.docs[0] ?? null;

  const [draftTitle, setDraftTitle] = useState(activeDoc?.title ?? "");
  const [draftContent, setDraftContent] = useState(activeDoc?.content ?? "");
  const [draftTags, setDraftTags] = useState((activeDoc?.tags ?? []).join(", "));
  const [draftSummary, setDraftSummary] = useState("");
  const [baseVersion, setBaseVersion] = useState<number>(activeDoc?.version ?? 1);
  const [saving, setSaving] = useState(false);

  const [archMapPreview, setArchMapPreview] = useState<WorkspaceArchMapPreview | null>(null);
  const [archMapLoading, setArchMapLoading] = useState(false);
  const [archMapError, setArchMapError] = useState<string | null>(null);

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
  const [pendingDocSwitch, setPendingDocSwitch] = useState<{ docId: string; title: string } | null>(null);

  const refreshArchMap = useCallback(async () => {
    if (!store.activeWorkspaceId) return;
    setArchMapLoading(true);
    setArchMapError(null);
    try {
      const data = await store.loadWorkspaceArchMap(store.activeWorkspaceId);
      setArchMapPreview(data);
    } catch (err) {
      setArchMapError(err instanceof Error ? err.message : t("加载自动架构地图失败", "Failed to load architecture map"));
    } finally {
      setArchMapLoading(false);
    }
  }, [store.activeWorkspaceId, store.loadWorkspaceArchMap, t]);

  useEffect(() => {
    void refreshArchMap();
  }, [refreshArchMap, store.docs.length]);

  useEffect(() => {
    if (!showNewDoc) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") { e.preventDefault(); setShowNewDoc(false); }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [showNewDoc]);

  const isDirty = useMemo(
    () =>
      isContextDocDirty(activeDoc, {
        title: draftTitle,
        content: draftContent,
        tags: parseTagsCsv(draftTags),
      }),
    [activeDoc, draftTitle, draftContent, draftTags]
  );

  const activeDocTagsKey = activeDoc ? activeDoc.tags.join("\u0000") : "";
  useEffect(() => {
    if (!activeDoc) return;
    setSelectedDocId(activeDoc.id);
    setDraftTitle(activeDoc.title);
    setDraftContent(activeDoc.content);
    setDraftTags(activeDoc.tags.join(", "));
    setBaseVersion(activeDoc.version);
    setDraftSummary("");
    setPendingDocSwitch(null);
  }, [activeDoc?.id, activeDoc?.version, activeDocTagsKey]);

  useEffect(() => {
    if (!isDirty && pendingDocSwitch) {
      setPendingDocSwitch(null);
    }
  }, [isDirty, pendingDocSwitch]);

  useEffect(() => {
    if (!activeDoc) return;
    void store.loadDocRevisions(activeDoc.id).then((list) => { const sorted = [...list].sort((a, b) => b.version - a.version); setRevisions(sorted); setSelectedRevision(sorted[0] ?? null); });
  }, [activeDoc?.id, activeDoc?.version]);

  const saveActiveDoc = useCallback(async (): Promise<boolean> => {
    if (!activeDoc || saving) return false;
    setSaving(true);
    try {
      await store.updateContextDoc(activeDoc.id, {
        title: draftTitle,
        content: draftContent,
        tags: parseTagsCsv(draftTags),
        expected_version: baseVersion,
        base_version: baseVersion,
        summary: draftSummary.trim() || "Manual edit from Web Console",
        updated_by: "human_director",
      });
      void refreshArchMap();
      return true;
    } catch {
      // updateContextDoc already notifies on 409 conflict or API error
      return false;
    } finally { setSaving(false); }
  }, [activeDoc, baseVersion, draftContent, draftSummary, draftTags, draftTitle, refreshArchMap, saving, store]);

  const handleSaveDoc = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!isDirty) return;
    await saveActiveDoc();
  };

  const handleDiscardDocChanges = () => {
    if (!activeDoc) return;
    setDraftTitle(activeDoc.title);
    setDraftContent(activeDoc.content);
    setDraftTags(activeDoc.tags.join(", "));
    setDraftSummary("");
    setPendingDocSwitch(null);
  };

  const requestSelectDoc = (docId: string, docTitle: string) => {
    if (activeDoc && docId === activeDoc.id) {
      if (rightMode === "proposals" || rightMode === "arch_map") setRightMode("editor");
      return;
    }
    if (isDirty && activeDoc) {
      setPendingDocSwitch({ docId, title: docTitle });
      if (rightMode !== "editor") setRightMode("editor");
      return;
    }
    setPendingDocSwitch(null);
    setSelectedDocId(docId);
    if (rightMode === "proposals" || rightMode === "arch_map") setRightMode("editor");
  };

  const saveActiveDocRef = useRef(saveActiveDoc);
  saveActiveDocRef.current = saveActiveDoc;
  const isDirtyRef = useRef(isDirty);
  isDirtyRef.current = isDirty;
  const savingRef = useRef(saving);
  savingRef.current = saving;

  // Ctrl/Cmd+S quick save in context document editor
  useEffect(() => {
    if (rightMode !== "editor" || !activeDoc) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented) return;
      if (showNewDoc || document.querySelector('[role="dialog"]')) return;
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "s") {
        e.preventDefault();
        if (isDirtyRef.current && !savingRef.current) {
          void saveActiveDocRef.current();
        }
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [rightMode, activeDoc, showNewDoc]);

  const handleTogglePinned = async (docId: string, currentPinned: boolean, version: number) => {
    try {
      await store.updateContextDoc(docId, { pinned: !currentPinned, expected_version: version, base_version: version, summary: !currentPinned ? "Pinned to all ContextPackets" : "Unpinned from default slice", updated_by: "human_director" });
      void refreshArchMap();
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
      const created = await store.createContextDoc({ slug: resolvedSlug, title: newTitle.trim(), content: newContent, pinned: newPinned, tags: newTags .split(",") .map((tag) => tag.trim()) .filter(Boolean) });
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
    } finally { setCreatingDoc(false); }
  };

  const handleResolveProposal = async (
    proposalId: string, decision: "approved" | "rejected"
  ) => {
    try {
      await store.resolveProposal(proposalId, { decision, review_comment: reviewComments[proposalId] });
    } catch (err) { store.notify( "error", err instanceof Error ? err.message : t("处理提案失败", "Failed to resolve proposal") ); }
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

  const docTokenCounts = useMemo(() => {
    const map = new Map<string, number>();
    for (const d of store.docs) {
      map.set(d.id, estimateTokens(d.title) + estimateTokens(d.content));
    }
    return map;
  }, [store.docs]);

  const localPinnedTokens = useMemo(
    () => store.docs.filter((d) => d.pinned).reduce((sum, d) => sum + (docTokenCounts.get(d.id) ?? 0), 0),
    [docTokenCounts, store.docs]
  );
  const defaultBudget = archMapPreview?.default_token_budget ?? DEFAULT_CONTEXT_BUDGET;
  const hasPinnedArchDoc = archMapPreview?.has_pinned_architecture_doc ?? store.docs.some((d) => {
    if (!d.pinned) return false;
    const slug = d.slug.toLowerCase();
    const title = d.title.toLowerCase();
    return slug.includes("arch") || slug.includes("map") || slug.includes("index") || slug.includes("overview")
      || title.includes("architecture") || title.includes("hot-file") || title.includes("codebase map");
  });
  const activeArchMapTokens = hasPinnedArchDoc ? 0 : (archMapPreview?.arch_map_tokens ?? 0);
  const pinnedTotalWithArch = localPinnedTokens + activeArchMapTokens;
  const pinnedBudgetPct = Math.round((pinnedTotalWithArch / Math.max(1, defaultBudget)) * 100);
  const pinnedBarWidth = Math.min(100, pinnedBudgetPct);
  const pinnedTone =
    pinnedBudgetPct >= 85
      ? { bar: "bg-rose-500", text: "text-rose-600 dark:text-rose-400", badge: "bg-rose-500/10 text-rose-600 dark:text-rose-300" }
      : pinnedBudgetPct >= 50
      ? { bar: "bg-amber-500", text: "text-amber-600 dark:text-amber-400", badge: "bg-amber-500/10 text-amber-700 dark:text-amber-300" }
      : { bar: "bg-indigo-500", text: "text-emerald-600 dark:text-emerald-400", badge: "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300" };

  const draftTokens = useMemo(
    () => estimateTokens(draftTitle) + estimateTokens(draftContent),
    [draftTitle, draftContent]
  );

  return (
    <div className="flex h-full flex-col overflow-hidden md:flex-row">
      {/* Left Rail: Responsive Document List */}
      <aside className="flex w-full shrink-0 flex-col border-b border-zinc-200/80 bg-white md:w-72 md:border-b-0 md:border-r dark:border-zinc-800/80 dark:bg-zinc-900">
        <div className="flex items-center justify-between border-b border-zinc-200/80 px-3.5 py-2.5 md:py-3 dark:border-zinc-800/80">
          <span className="text-xs font-semibold text-zinc-900 dark:text-zinc-100">{t("上下文文档", "Documents")}</span>
          <button type="button" onClick={() => setShowNewDoc(true)} className="inline-flex items-center gap-1 rounded-lg bg-zinc-900 px-2 py-1 text-[11px] font-medium text-white transition hover:bg-zinc-800 dark:bg-zinc-100 dark:text-zinc-950 dark:hover:bg-white">
            <FilePlus2 className="h-3 w-3" />
            {t("新建", "New")}
          </button>
        </div>

        {/* Pinned Context Budget Waterline */}
        <div className="border-b border-zinc-200/80 bg-zinc-50/70 px-3.5 py-2.5 dark:border-zinc-800/80 dark:bg-zinc-950/50">
          <div className="flex items-center justify-between gap-2 text-[11px]">
            <span className="font-medium text-zinc-700 dark:text-zinc-300">{t("置顶预算水位", "Pinned Context Budget")}</span>
            <span className={`rounded-md px-1.5 py-0.5 font-mono text-[10px] font-semibold ${pinnedTone.badge}`}>
              {pinnedBudgetPct}%
            </span>
          </div>
          <div className="mt-1.5 h-1.5 w-full overflow-hidden rounded-full bg-zinc-200 dark:bg-zinc-800">
            <div className={`h-full rounded-full transition-all ${pinnedTone.bar}`} style={{ width: `${pinnedBarWidth}%` }} />
          </div>
          <div className="mt-1.5 flex items-center justify-between font-mono text-[10px] text-zinc-500 dark:text-zinc-400">
            <span>
              {activeArchMapTokens > 0
                ? t(`置顶 ${localPinnedTokens} + 架构图 ${activeArchMapTokens}`, `Pinned ${localPinnedTokens} + Map ${activeArchMapTokens}`)
                : t(`置顶 ${localPinnedTokens} tok`, `Pinned ${localPinnedTokens} tok`)}
            </span>
            <span>/ {defaultBudget.toLocaleString()}</span>
          </div>
          {pinnedBudgetPct >= 85 && (
            <div className="mt-1 flex items-center gap-1 text-[10px] text-rose-600 dark:text-rose-400">
              <AlertTriangle className="h-3 w-3 shrink-0" />
              <span>{t("置顶内容接近预算上限，可能挤压任务与交接上下文", "Pinned context nears budget cap and may crowd out task/handoff slices")}</span>
            </div>
          )}
          {pinnedBudgetPct >= 50 && pinnedBudgetPct < 85 && (
            <div className="mt-1 text-[10px] text-amber-600 dark:text-amber-400">
              {t("置顶占比超过 50%，建议将非全局文档改为按标签匹配", "Pinned share > 50%; consider unpinning module docs and using tags")}
            </div>
          )}
        </div>

        <div className="flex gap-1.5 overflow-x-auto p-2 md:flex-1 md:flex-col md:space-y-1 md:overflow-x-hidden md:overflow-y-auto">
          {store.docs.length === 0 && ( <div className="px-2 py-2 text-xs text-zinc-400 md:py-6 md:text-center">{t("暂无文档", "No documents yet")}</div> )}
          {store.docs.map((doc) => {
            const active = activeDoc?.id === doc.id && rightMode !== "proposals" && rightMode !== "arch_map";
            const estTok = docTokenCounts.get(doc.id) ?? 0;
            return (
              <div
                key={doc.id}
                onClick={() => requestSelectDoc(doc.id, doc.title)}
                className={`group shrink-0 cursor-pointer rounded-xl px-3 py-2 transition md:shrink md:py-2.5 ${
                  active
                    ? "bg-zinc-100 dark:bg-zinc-800/90"
                    : "hover:bg-zinc-50 dark:hover:bg-zinc-800/40"
                }`}
              >
                <div className="flex items-start justify-between gap-2">
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center justify-between gap-1.5">
                      <span className="flex min-w-0 items-center gap-1.5">
                        <span className="truncate text-xs font-medium text-zinc-900 dark:text-zinc-100">{doc.title}</span>
                        {activeDoc?.id === doc.id && isDirty && (
                          <span title={t("存在未保存修改", "Unsaved edits")} className="h-1.5 w-1.5 shrink-0 rounded-full bg-amber-500" />
                        )}
                      </span>
                      <span className="shrink-0 rounded bg-zinc-200/70 px-1.5 py-0.5 font-mono text-[9px] text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300">
                        ~{estTok.toLocaleString()} tok
                      </span>
                    </div>
                    <div className="mt-0.5 truncate font-mono text-[10px] text-zinc-400">v{doc.version} · {doc.slug}</div>
                    {doc.tags.length > 0 && (
                      <div className="mt-1.5 flex flex-wrap gap-1">
                        {doc.tags.slice(0, 3).map((tag) => (
                          <span key={tag} className="rounded-md bg-indigo-500/10 px-1.5 py-0.5 font-mono text-[9px] text-indigo-700 dark:text-indigo-300">
                            {tag}
                          </span>
                        ))}
                        {doc.tags.length > 3 && (
                          <span className="rounded-md bg-zinc-200/70 px-1.5 py-0.5 font-mono text-[9px] text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400">
                            +{doc.tags.length - 3}
                          </span>
                        )}
                      </div>
                    )}
                  </div>
                  <button
                    type="button"
                    aria-label={ doc.pinned ? t("取消置顶", "Unpin document") : t("置顶到全部上下文包", "Pin to all agents") }
                    title={ doc.pinned ? t("取消置顶", "Unpin document") : t("置顶到全部上下文包", "Pin to all agents") }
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
          <div className="inline-flex flex-wrap rounded-lg bg-zinc-100 p-0.5 dark:bg-zinc-900">
            {(
              [
                { id: "editor", label: t("编辑", "Editor"), Icon: BookOpen },
                { id: "revisions", label: t(`历史 (${revisions.length})`, `History (${revisions.length})`), Icon: History },
                { id: "proposals", label: t("变更提案", "Proposals"), Icon: GitPullRequest, badge: pendingProposals.length > 0 ? pendingProposals.length : undefined },
                { id: "arch_map", label: t("自动架构地图", "Arch Map"), Icon: Layers },
              ] as Array<{
                id: "editor" | "revisions" | "proposals" | "arch_map";
                label: string;
                Icon: typeof BookOpen;
                badge?: number;
              }>
            ).map(({ id, label, Icon, badge }) => (
              <button
                key={id}
                type="button"
                onClick={() => {
                  setRightMode(id);
                  if (id === "arch_map") void refreshArchMap();
                }}
                className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 text-xs font-medium transition ${
                  rightMode === id
                    ? "bg-white text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-zinc-100"
                    : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
                }`}
              >
                <Icon className="h-3.5 w-3.5" />
                {label}
                {badge !== undefined && ( <span className="rounded-full bg-indigo-600 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-white">{badge}</span> )}
              </button>
            ))}
          </div>

          {activeDoc && rightMode === "editor" && (
            <div className="flex items-center gap-2 text-[11px] text-zinc-400">
              {isDirty && (
                <span className="inline-flex items-center gap-1 rounded-full bg-amber-500/15 px-2 py-0.5 text-[10px] font-medium text-amber-700 dark:bg-amber-500/20 dark:text-amber-300">
                  <span className="h-1.5 w-1.5 rounded-full bg-amber-500" />
                  {t("未保存", "Unsaved")}
                </span>
              )}
              <span className="rounded-md bg-zinc-100 px-2 py-0.5 font-mono text-[10px] text-zinc-600 dark:bg-zinc-900 dark:text-zinc-300">
                ~{draftTokens.toLocaleString()} tok
              </span>
              <span>
                v{baseVersion} · {formatRelativeTime(activeDoc.updated_at)}
              </span>
              {activeDoc.version !== baseVersion && ( <span className="inline-flex items-center gap-1 rounded-md bg-amber-500/10 px-2 py-0.5 text-amber-600 dark:text-amber-300"><AlertTriangle className="h-3 w-3" /> {t(`已有新版 v${activeDoc.version}`, `Newer v${activeDoc.version}`)}</span> )}
            </div>
          )}
        </div>

        {/* Unsaved Document Switch Guard Banner */}
        {pendingDocSwitch && isDirty && activeDoc && (
          <div className="flex flex-wrap items-center justify-between gap-2 border-b border-amber-300/80 bg-amber-50/90 px-5 py-2.5 text-xs text-amber-900 dark:border-amber-500/35 dark:bg-amber-950/40 dark:text-amber-100">
            <div className="flex min-w-0 items-center gap-2 font-medium">
              <AlertTriangle className="h-3.5 w-3.5 shrink-0 text-amber-600 dark:text-amber-400" />
              <span className="truncate">
                {t(
                  `当前文档「${activeDoc.title}」有未保存修改，切换至「${pendingDocSwitch.title}」前要如何处理？`,
                  `Unsaved edits in "${activeDoc.title}". Save before switching to "${pendingDocSwitch.title}"?`
                )}
              </span>
            </div>
            <div className="flex shrink-0 items-center gap-1.5">
              <button
                type="button"
                disabled={saving}
                onClick={() => setPendingDocSwitch(null)}
                className="rounded-md px-2.5 py-1 text-[11px] font-medium text-amber-800 transition hover:bg-amber-200/60 dark:text-amber-200 dark:hover:bg-amber-500/20"
              >
                {t("取消", "Cancel")}
              </button>
              <button
                type="button"
                disabled={saving}
                onClick={() => {
                  const targetId = pendingDocSwitch.docId;
                  setPendingDocSwitch(null);
                  setSelectedDocId(targetId);
                  if (rightMode === "proposals") setRightMode("editor");
                }}
                className="rounded-md border border-amber-400/70 bg-white/80 px-2.5 py-1 text-[11px] font-medium text-amber-900 transition hover:bg-white dark:border-amber-500/40 dark:bg-zinc-900/70 dark:text-amber-200"
              >
                {t("放弃并切换", "Discard & Switch")}
              </button>
              <button
                type="button"
                disabled={saving}
                onClick={async () => {
                  const targetId = pendingDocSwitch.docId;
                  const ok = await saveActiveDoc();
                  if (ok) {
                    setPendingDocSwitch(null);
                    setSelectedDocId(targetId);
                    if (rightMode === "proposals") setRightMode("editor");
                  }
                }}
                className="rounded-md bg-indigo-600 px-2.5 py-1 text-[11px] font-medium text-white transition hover:bg-indigo-500 disabled:opacity-50"
              >
                {saving ? t("保存中...", "Saving...") : t("保存并切换", "Save & Switch")}
              </button>
            </div>
          </div>
        )}

        {/* Views */}
        <div className="flex-1 overflow-y-auto p-5 md:p-6">
          {(rightMode === "editor" || rightMode === "revisions") && !activeDoc && (
            <div className="mx-auto mt-12 flex max-w-sm flex-col items-center justify-center rounded-2xl border border-dashed border-zinc-200 bg-white p-10 text-center dark:border-zinc-800 dark:bg-zinc-900/60">
              <BookOpen className="mb-3 h-7 w-7 text-zinc-400" />
              <h3 className="text-sm font-semibold text-zinc-900 dark:text-zinc-100">{t("暂无上下文文档", "No Context Documents")}</h3>
              <p className="mt-1 text-xs leading-relaxed text-zinc-500 dark:text-zinc-400">{t( "创建架构规范、接口契约或开发准则，智能体将在执行任务时自动读取。", "Create architecture specs or guidelines so agents share the same source of truth." )}</p>
              <button type="button" onClick={() => setShowNewDoc(true)} className="mt-4 inline-flex items-center gap-1.5 rounded-lg bg-indigo-600 px-3.5 py-1.5 text-xs font-medium text-white transition hover:bg-indigo-500">
                <FilePlus2 className="h-3.5 w-3.5" />
                {t("新建文档", "New Document")}
              </button>
            </div>
          )}

          {rightMode === "editor" && activeDoc && (
            <form onSubmit={handleSaveDoc} className="mx-auto flex h-full max-w-3xl flex-col gap-3.5">
              <input value={draftTitle} onChange={(e) => setDraftTitle(e.target.value)} placeholder={t("文档标题", "Document title")} className="bg-transparent text-xl font-semibold tracking-tight text-zinc-900 outline-none placeholder:text-zinc-400 dark:text-zinc-100" />

              <div className="flex flex-wrap items-center gap-2 rounded-xl border border-zinc-200/80 bg-white px-3 py-2 dark:border-zinc-800 dark:bg-zinc-900">
                <Tag className="h-3.5 w-3.5 shrink-0 text-zinc-400" />
                <input
                  value={draftTags}
                  onChange={(e) => setDraftTags(e.target.value)}
                  placeholder={t("标签（逗号分隔，用于按任务范围自动匹配，例如: core, mcp, api）", "Tags (comma-separated for scoped matching, e.g. core, mcp, api)")}
                  className="min-w-[200px] flex-1 bg-transparent font-mono text-xs text-zinc-800 outline-none placeholder:text-zinc-400 dark:text-zinc-200"
                />
                <span className="shrink-0 font-mono text-[10px] text-zinc-400">
                  {t(`草稿约 ${draftTokens.toLocaleString()} tok`, `Draft ~${draftTokens.toLocaleString()} tok`)}
                </span>
              </div>

              <textarea
                value={draftContent}
                onChange={(e) => setDraftContent(e.target.value)}
                rows={16}
                placeholder={t("在此编写共享的 Markdown 上下文...", "Write markdown context for agents...")}
                className="min-h-[320px] flex-1 rounded-2xl border border-zinc-200/80 bg-white p-5 font-mono text-xs leading-relaxed text-zinc-800 outline-none transition focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200"
              />

              <div className="flex flex-wrap items-center gap-2.5">
                <input
                  value={draftSummary}
                  onChange={(e) => setDraftSummary(e.target.value)}
                  placeholder={t("本次修改说明（可选）...", "Optional note about this change...")}
                  className="min-w-[200px] flex-1 rounded-lg border border-zinc-200 bg-white px-3 py-1.5 text-xs text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
                />
                {isDirty && (
                  <button
                    type="button"
                    disabled={saving}
                    onClick={handleDiscardDocChanges}
                    className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-200 bg-white px-3 py-1.5 text-xs font-medium text-zinc-600 transition hover:bg-zinc-100 hover:text-zinc-900 disabled:opacity-50 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-300 dark:hover:bg-zinc-800"
                  >
                    <RotateCcw className="h-3.5 w-3.5" />
                    {t("放弃修改", "Discard")}
                  </button>
                )}
                <button
                  type="submit"
                  disabled={saving || !isDirty}
                  title={isDirty ? t("保存文档 (Ctrl/⌘+S)", "Save document (Ctrl/⌘+S)") : t("当前无未保存修改", "No unsaved edits")}
                  className={`inline-flex items-center gap-1.5 rounded-lg px-4 py-1.5 text-xs font-medium transition disabled:cursor-not-allowed ${
                    isDirty
                      ? "bg-indigo-600 text-white hover:bg-indigo-500 disabled:opacity-50"
                      : "bg-zinc-200/80 text-zinc-400 dark:bg-zinc-800 dark:text-zinc-500"
                  }`}
                >
                  <Save className="h-3.5 w-3.5" />
                  {saving ? t("保存中...", "Saving...") : t("保存", "Save")}
                </button>
              </div>
            </form>
          )}

          {rightMode === "arch_map" && (
            <div className="mx-auto max-w-4xl space-y-4">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div>
                  <h3 className="text-sm font-semibold text-zinc-900 dark:text-zinc-100">
                    {t("自动缓存工作区架构地图", "Auto-Cached Workspace Architecture Map")}
                  </h3>
                  <p className="mt-0.5 text-xs text-zinc-500 dark:text-zinc-400">
                    {t(
                      "当工作区没有自定义置顶架构文档时，Lokiro 自动将此地图注入 Layer 0 静态前缀以降低冷启动探索开销。",
                      "When no custom pinned architecture doc exists, Lokiro injects this cached map into the Layer 0 static prefix to cut cold-start exploration."
                    )}
                  </p>
                </div>
                <div className="flex items-center gap-2">
                  <span
                    className={`rounded-full px-2.5 py-1 text-[11px] font-medium ${
                      archMapPreview?.has_pinned_architecture_doc
                        ? "bg-amber-500/10 text-amber-700 dark:text-amber-300"
                        : "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300"
                    }`}
                  >
                    {archMapPreview?.has_pinned_architecture_doc
                      ? t("已被自定义置顶架构文档接管", "Overridden by pinned architecture doc")
                      : t("自动注入生效中", "Active (Auto-Injected)")}
                  </span>
                  <button
                    type="button"
                    disabled={archMapLoading}
                    onClick={() => void refreshArchMap()}
                    className="inline-flex items-center gap-1 rounded-lg border border-zinc-200 bg-white px-2.5 py-1 text-xs font-medium text-zinc-700 transition hover:bg-zinc-50 disabled:opacity-50 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200 dark:hover:bg-zinc-800"
                  >
                    <RefreshCw className={`h-3 w-3 ${archMapLoading ? "animate-spin" : ""}`} />
                    {t("刷新", "Refresh")}
                  </button>
                </div>
              </div>

              {archMapError && (
                <div className="rounded-xl border border-rose-200 bg-rose-50 px-3.5 py-2.5 text-xs text-rose-700 dark:border-rose-900/60 dark:bg-rose-950/40 dark:text-rose-300">
                  {archMapError}
                </div>
              )}

              {archMapPreview && (
                <>
                  <div className="grid grid-cols-2 gap-3 sm:grid-cols-4">
                    <div className="rounded-xl border border-zinc-200/80 bg-white p-3 dark:border-zinc-800 dark:bg-zinc-900">
                      <div className="text-[11px] text-zinc-500">{t("架构图 Token", "Arch Map Tokens")}</div>
                      <div className="mt-1 font-mono text-base font-semibold text-zinc-900 dark:text-zinc-100">
                        {archMapPreview.arch_map_tokens.toLocaleString()}
                      </div>
                    </div>
                    <div className="rounded-xl border border-zinc-200/80 bg-white p-3 dark:border-zinc-800 dark:bg-zinc-900">
                      <div className="text-[11px] text-zinc-500">{t("置顶文档 Token", "Pinned Docs Tokens")}</div>
                      <div className="mt-1 font-mono text-base font-semibold text-indigo-600 dark:text-indigo-400">
                        {archMapPreview.pinned_docs_tokens.toLocaleString()}
                      </div>
                    </div>
                    <div className="rounded-xl border border-zinc-200/80 bg-white p-3 dark:border-zinc-800 dark:bg-zinc-900">
                      <div className="text-[11px] text-zinc-500">{t("全部文档 Token", "All Docs Tokens")}</div>
                      <div className="mt-1 font-mono text-base font-semibold text-zinc-900 dark:text-zinc-100">
                        {archMapPreview.total_docs_tokens.toLocaleString()}
                      </div>
                    </div>
                    <div className="rounded-xl border border-zinc-200/80 bg-white p-3 dark:border-zinc-800 dark:bg-zinc-900">
                      <div className="text-[11px] text-zinc-500">{t("默认预算上限", "Default Budget")}</div>
                      <div className="mt-1 font-mono text-base font-semibold text-zinc-900 dark:text-zinc-100">
                        {archMapPreview.default_token_budget.toLocaleString()}
                      </div>
                    </div>
                  </div>

                  <div className="overflow-hidden rounded-2xl border border-zinc-200/80 bg-white dark:border-zinc-800 dark:bg-zinc-900">
                    <div className="flex items-center justify-between border-b border-zinc-200/80 px-4 py-2 text-[11px] text-zinc-500 dark:border-zinc-800">
                      <span>{t("自动缓存内容预览", "Cached Map Payload")}</span>
                      <span className="font-mono">~{archMapPreview.arch_map_tokens.toLocaleString()} tok</span>
                    </div>
                    <pre className="max-h-[480px] overflow-auto p-4 font-mono text-xs leading-relaxed whitespace-pre-wrap text-zinc-800 dark:text-zinc-200">
                      {archMapPreview.arch_map || t("当前工作区目录无可索引源码文件。", "No indexable source files found in workspace root.")}
                    </pre>
                  </div>
                </>
              )}
            </div>
          )}

          {rightMode === "revisions" && activeDoc && (
            <div className="mx-auto grid max-w-5xl grid-cols-1 gap-4 lg:grid-cols-3">
              <div className="space-y-2">
                {revisions.length === 0 && ( <div className="rounded-xl border border-dashed border-zinc-200 p-6 text-center text-xs text-zinc-400 dark:border-zinc-800">{t("暂无历史版本。", "No revisions yet.")}</div> )}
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
                    <div className="flex items-center justify-between"><span className="font-mono text-xs font-semibold text-indigo-600 dark:text-indigo-400">v{rev.version}</span> <span className="text-[10px] text-zinc-400">{formatRelativeTime(rev.created_at)}</span></div>
                    <div className="mt-1 text-xs font-medium text-zinc-800 dark:text-zinc-200">{rev.summary}</div>
                    <div className="mt-0.5 font-mono text-[10px] text-zinc-400">{rev.author}</div>
                  </button>
                ))}
              </div>
              <div className="lg:col-span-2">
                {selectedRevision ? (
                  <DiffViewer before={ revisions.find((r) => r.version === selectedRevision.version - 1)?.content ?? "" } after={selectedRevision.content} beforeLabel={`v${Math.max(0, selectedRevision.version - 1)}`} afterLabel={`v${selectedRevision.version}`} />
                ) : (
                  <div className="rounded-xl border border-dashed border-zinc-200 p-10 text-center text-xs text-zinc-400 dark:border-zinc-800">{t("选择一个版本查看差异。", "Select a revision to view changes.")}</div>
                )}
              </div>
            </div>
          )}

          {rightMode === "proposals" && (
            <div className="mx-auto max-w-3xl space-y-4">
              {store.proposals.length === 0 && ( <div className="rounded-2xl border border-dashed border-zinc-200 bg-white p-10 text-center text-xs text-zinc-400 dark:border-zinc-800 dark:bg-zinc-900">{t("暂无智能体提交的变更提案。", "No agent patch proposals yet.")}</div> )}
              {store.proposals.map((prop) => {
                const targetDoc = store.docs.find((d) => d.id === prop.doc_id);
                const isStale = targetDoc && targetDoc.version !== prop.base_version;
                return (
                  <div key={prop.id} className="rounded-2xl border border-zinc-200/80 bg-white p-4 shadow-2xs dark:border-zinc-800 dark:bg-zinc-900">
                    <div className="mb-3 flex flex-wrap items-start justify-between gap-2">
                      <div>
                        <div className="flex items-center gap-2">
                          <span className="text-sm font-semibold text-zinc-900 dark:text-zinc-100">{targetDoc?.title ?? prop.doc_id}</span>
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
                        <p className="mt-1 text-xs font-medium text-zinc-700 dark:text-zinc-200">{prop.diff_summary}</p>
                        <p className="mt-0.5 text-[11px] text-zinc-500 dark:text-zinc-400">{prop.rationale} ·{" "} <span className="font-mono">{prop.proposer_agent_id ?? "agent"}</span></p>
                      </div>
                      {isStale && prop.status === "pending" && (
                        <span className="inline-flex items-center gap-1 rounded-lg bg-amber-500/10 px-2 py-1 text-[11px] font-medium text-amber-700 dark:text-amber-300"><AlertTriangle className="h-3 w-3" /> {t(`基线版本已过期 v${prop.base_version}`, `Outdated base v${prop.base_version}`)}</span>
                      )}
                    </div>

                    <DiffViewer before={targetDoc?.content ?? ""} after={prop.proposed_content} beforeLabel={t(`当前 v${targetDoc?.version ?? prop.base_version}`, `Current (v${targetDoc?.version ?? prop.base_version})`)} afterLabel={t("提案内容", "Proposed")} />

                    {prop.status === "pending" && (
                      <div className="mt-3 flex flex-wrap items-center gap-2">
                        <input
                          value={reviewComments[prop.id] ?? ""}
                          onChange={(e) =>
                            setReviewComments((prev) => ({
                              ...prev, [prop.id]: e.target.value,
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
                        <button type="button" onClick={() => void handleResolveProposal(prop.id, "approved")} className="inline-flex items-center gap-1 rounded-lg bg-emerald-600 px-3.5 py-1.5 text-xs font-medium text-white transition hover:bg-emerald-500">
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
        <ModalShell
          onClose={() => setShowNewDoc(false)}
          title={t("新建上下文文档", "New Document")}
          onSubmit={handleCreateDoc}
          footer={<>
            <button type="button" onClick={() => setShowNewDoc(false)} className="rounded-lg px-3 py-1.5 text-xs font-medium text-zinc-600 hover:bg-zinc-100 dark:text-zinc-400 dark:hover:bg-zinc-800">{t("取消", "Cancel")}</button>
            <button type="submit" disabled={creatingDoc} className="rounded-lg bg-indigo-600 px-3.5 py-1.5 text-xs font-medium text-white hover:bg-indigo-500 disabled:opacity-50">{creatingDoc ? t("创建中...", "Creating...") : t("创建", "Create")}</button>
          </>}
        >
            <div className="space-y-3 text-xs">
              <div className="grid grid-cols-2 gap-3">
                <div>
                  <label className="mb-1 block font-medium text-zinc-700 dark:text-zinc-300">{t("标题", "Title")}</label>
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
                  <label className="mb-1 block font-medium text-zinc-700 dark:text-zinc-300">{t("标识 (Slug)", "Slug")}</label>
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
                <label className="mb-1 block font-medium text-zinc-700 dark:text-zinc-300">{t("标签（可选）", "Tags (optional)")}</label>
                <input value={newTags} onChange={(e) => setNewTags(e.target.value)} placeholder="rust, security, api" className="w-full rounded-lg border border-zinc-200 bg-white px-3 py-1.5 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100" />
              </div>
              <label className="flex items-center gap-2 text-zinc-600 dark:text-zinc-300"><input type="checkbox" checked={newPinned} onChange={(e) => setNewPinned(e.target.checked)} className="accent-indigo-600" /> <span>{t("置顶（自动注入到所有智能体上下文）", "Pin to every agent context packet")}</span></label>
              <div>
                <label className="mb-1 block font-medium text-zinc-700 dark:text-zinc-300">{t("内容", "Content")}</label>
                <textarea rows={6} value={newContent} onChange={(e) => setNewContent(e.target.value)} className="w-full rounded-lg border border-zinc-200 bg-white p-3 font-mono outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100" />
              </div>
            </div>
        </ModalShell>
      )}
    </div>
  );
}
