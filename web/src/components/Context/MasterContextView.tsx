import { useCallback, useEffect, useMemo, useState } from "react";
import { AlertTriangle, BookOpen, Check, FileCode2 as FilePlus2, GitBranch as Tag, GitPullRequest, History, Layers, Pin, Pin as PinOff, RefreshCw, RotateCcw, Save, X } from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { MasterContextRevision, WorkspaceArchMapPreview } from "../../types";
import { estimateTextTokens, formatRelativeTime, parseCsvList } from "../../utils/format";
import { isContextDocDirty } from "../../utils/taskInteraction";
import { DiffViewer } from "../shared/DiffViewer";
import { ModalShell } from "../shared/ModalShell";
import { EmptyState, Field, StatTile } from "../shared/ui";

interface MasterContextViewProps { store: LokiroStore; }

const DEFAULT_CONTEXT_BUDGET = 8192;
const INITIAL_NEW_DOC = { open: false, title: "", slug: "", slugTouched: false, tags: "", pinned: false, content: "# New Context Document\n", creating: false };
const PROPOSAL_STATUS: Record<string, { zh: string; en: string; cls: string }> = {
  pending: { zh: "待审批", en: "Pending", cls: "bg-indigo-500/10 text-indigo-600 dark:text-indigo-300" },
  approved: { zh: "已批准", en: "Approved", cls: "bg-emerald-500/10 text-emerald-600 dark:text-emerald-300" },
  applied: { zh: "已应用", en: "Applied", cls: "bg-emerald-500/10 text-emerald-600 dark:text-emerald-300" },
  rejected: { zh: "已拒绝", en: "Rejected", cls: "bg-rose-500/10 text-rose-600 dark:text-rose-300" },
  superseded: { zh: "已过时", en: "Superseded", cls: "bg-rose-500/10 text-rose-600 dark:text-rose-300" },
};

function slugify(input: string): string {
  const s = input.trim();
  if (!s) return "";
  const ascii = s.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "");
  if (ascii) return ascii;
  let h = 2166136261;
  for (let i = 0; i < s.length; i++) { h ^= s.charCodeAt(i); h = Math.imul(h, 16777619); }
  return `doc-${(h >>> 0).toString(36).slice(0, 6)}`;
}

export function MasterContextView({ store }: MasterContextViewProps) {
  const { t } = useI18n();
  const [selectedDocId, setSelectedDocId] = useState(store.docs[0]?.id ?? "");
  const [rightMode, setRightMode] = useState<"editor" | "revisions" | "proposals" | "arch_map">("editor");
  const activeDoc = store.docs.find((d) => d.id === selectedDocId) ?? store.docs[0] ?? null;

  const [draft, setDraft] = useState({ title: activeDoc?.title ?? "", content: activeDoc?.content ?? "", tags: (activeDoc?.tags ?? []).join(", "), summary: "", baseVersion: activeDoc?.version ?? 1 });
  const [saving, setSaving] = useState(false);
  const [archMap, setArchMap] = useState<{ preview: WorkspaceArchMapPreview | null; loading: boolean; error: string | null }>({ preview: null, loading: false, error: null });
  const [revisions, setRevisions] = useState<MasterContextRevision[]>([]);
  const [selectedRevision, setSelectedRevision] = useState<MasterContextRevision | null>(null);
  const [reviewComments, setReviewComments] = useState<Record<string, string>>({});
  const [newDoc, setNewDoc] = useState(INITIAL_NEW_DOC);
  const [pendingSwitch, setPendingSwitch] = useState<{ docId: string; title: string } | null>(null);

  const patchDraft = (p: Partial<typeof draft>) => setDraft((prev) => ({ ...prev, ...p }));
  const patchNewDoc = (p: Partial<typeof newDoc>) => setNewDoc((prev) => ({ ...prev, ...p }));

  const refreshArchMap = useCallback(async () => {
    if (!store.activeWorkspaceId) return;
    setArchMap((prev) => ({ ...prev, loading: true, error: null }));
    try {
      setArchMap({ preview: await store.loadWorkspaceArchMap(store.activeWorkspaceId), loading: false, error: null });
    } catch (err) {
      setArchMap((prev) => ({ ...prev, loading: false, error: err instanceof Error ? err.message : t("加载自动架构地图失败", "Failed to load architecture map") }));
    }
  }, [store.activeWorkspaceId, store.loadWorkspaceArchMap, t]);

  useEffect(() => { void refreshArchMap(); }, [refreshArchMap, store.docs.length]);

  const isDirty = useMemo(() => isContextDocDirty(activeDoc, { title: draft.title, content: draft.content, tags: parseCsvList(draft.tags) }), [activeDoc, draft.title, draft.content, draft.tags]);
  const activeDocTagsKey = activeDoc ? activeDoc.tags.join("\u0000") : "";

  useEffect(() => {
    if (!activeDoc) return;
    setSelectedDocId(activeDoc.id);
    setDraft({ title: activeDoc.title, content: activeDoc.content, tags: activeDoc.tags.join(", "), summary: "", baseVersion: activeDoc.version });
    setPendingSwitch(null);
  }, [activeDoc?.id, activeDoc?.version, activeDocTagsKey]);

  useEffect(() => { if (!isDirty && pendingSwitch) setPendingSwitch(null); }, [isDirty, pendingSwitch]);

  useEffect(() => {
    if (!activeDoc) return;
    void store.loadDocRevisions(activeDoc.id).then((list) => {
      const sorted = [...list].sort((a, b) => b.version - a.version);
      setRevisions(sorted);
      setSelectedRevision(sorted[0] ?? null);
    });
  }, [activeDoc?.id, activeDoc?.version]);

  const saveActiveDoc = useCallback(async (): Promise<boolean> => {
    if (!activeDoc || saving) return false;
    setSaving(true);
    try {
      await store.updateContextDoc(activeDoc.id, {
        title: draft.title, content: draft.content, tags: parseCsvList(draft.tags),
        expected_version: draft.baseVersion, base_version: draft.baseVersion,
        summary: draft.summary.trim() || "Manual edit from Web Console", updated_by: "human_director",
      });
      void refreshArchMap();
      return true;
    } catch { return false; } finally { setSaving(false); }
  }, [activeDoc, draft, refreshArchMap, saving, store]);

  useEffect(() => {
    if (rightMode !== "editor" || !activeDoc) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented || newDoc.open || document.querySelector('[role="dialog"]')) return;
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "s") {
        e.preventDefault();
        if (isDirty && !saving) void saveActiveDoc();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [rightMode, activeDoc, newDoc.open, isDirty, saving, saveActiveDoc]);

  const requestSelectDoc = (docId: string, title: string) => {
    if (activeDoc && docId === activeDoc.id) { if (rightMode === "proposals" || rightMode === "arch_map") setRightMode("editor"); return; }
    if (isDirty && activeDoc) { setPendingSwitch({ docId, title }); if (rightMode !== "editor") setRightMode("editor"); return; }
    setPendingSwitch(null);
    setSelectedDocId(docId);
    if (rightMode === "proposals" || rightMode === "arch_map") setRightMode("editor");
  };

  const handleTogglePinned = async (docId: string, pinned: boolean, version: number) => {
    try {
      await store.updateContextDoc(docId, { pinned: !pinned, expected_version: version, base_version: version, summary: !pinned ? "Pinned to all ContextPackets" : "Unpinned from default slice", updated_by: "human_director" });
      void refreshArchMap();
    } catch { /* notified by store */ }
  };

  const handleCreateDoc = async (e: React.FormEvent) => {
    e.preventDefault();
    const slug = (newDoc.slug.trim() || slugify(newDoc.title)).trim();
    if (!slug || !newDoc.title.trim() || newDoc.creating) return;
    patchNewDoc({ creating: true });
    try {
      const created = await store.createContextDoc({ slug, title: newDoc.title.trim(), content: newDoc.content, pinned: newDoc.pinned, tags: parseCsvList(newDoc.tags) });
      setNewDoc(INITIAL_NEW_DOC);
      setSelectedDocId(created.id);
      setRightMode("editor");
    } catch (err) {
      store.notify("error", err instanceof Error ? err.message : t("创建文档失败", "Failed to create document"));
      patchNewDoc({ creating: false });
    }
  };

  const handleResolveProposal = async (id: string, decision: "approved" | "rejected") => {
    try { await store.resolveProposal(id, { decision, review_comment: reviewComments[id] }); }
    catch (err) { store.notify("error", err instanceof Error ? err.message : t("处理提案失败", "Failed to resolve proposal")); }
  };

  const pendingProposals = store.proposals.filter((p) => p.status === "pending");
  const docTokenCounts = useMemo(() => new Map(store.docs.map((d) => [d.id, estimateTextTokens(d.title) + estimateTextTokens(d.content)])), [store.docs]);
  const localPinnedTokens = useMemo(() => store.docs.filter((d) => d.pinned).reduce((s, d) => s + (docTokenCounts.get(d.id) ?? 0), 0), [docTokenCounts, store.docs]);
  const defaultBudget = archMap.preview?.default_token_budget ?? DEFAULT_CONTEXT_BUDGET;
  const hasPinnedArchDoc = archMap.preview?.has_pinned_architecture_doc ?? store.docs.some((d) => d.pinned && /(arch|map|index|overview|architecture|hot-file|codebase map)/i.test(`${d.slug} ${d.title}`));
  const activeArchMapTokens = hasPinnedArchDoc ? 0 : (archMap.preview?.arch_map_tokens ?? 0);
  const pinnedBudgetPct = Math.round(((localPinnedTokens + activeArchMapTokens) / Math.max(1, defaultBudget)) * 100);
  const pinnedTone = pinnedBudgetPct >= 85 ? { bar: "bg-rose-500", badge: "bg-rose-500/10 text-rose-600 dark:text-rose-300" } : pinnedBudgetPct >= 50 ? { bar: "bg-amber-500", badge: "bg-amber-500/10 text-amber-700 dark:text-amber-300" } : { bar: "bg-indigo-500", badge: "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300" };
  const draftTokens = useMemo(() => estimateTextTokens(draft.title) + estimateTextTokens(draft.content), [draft.title, draft.content]);

  const modeTabs = [
    { id: "editor" as const, label: t("编辑", "Editor"), Icon: BookOpen },
    { id: "revisions" as const, label: t(`历史 (${revisions.length})`, `History (${revisions.length})`), Icon: History },
    { id: "proposals" as const, label: t("变更提案", "Proposals"), Icon: GitPullRequest, badge: pendingProposals.length || undefined },
    { id: "arch_map" as const, label: t("自动架构地图", "Arch Map"), Icon: Layers },
  ];

  return (
    <div className="flex h-full flex-col overflow-hidden md:flex-row">
      <aside className="flex w-full shrink-0 flex-col border-b border-zinc-200 bg-white md:w-72 md:border-b-0 md:border-r dark:border-zinc-800 dark:bg-zinc-900">
        <div className="lk-row-between border-b border-zinc-200 px-3.5 py-2.5 md:py-3 dark:border-zinc-800">
          <span className="lk-heading text-xs">{t("上下文文档", "Documents")}</span>
          <button type="button" onClick={() => patchNewDoc({ open: true })} className="lk-btn-primary bg-zinc-900 px-2 py-1 text-[11px] hover:bg-zinc-800 dark:bg-zinc-100 dark:text-zinc-950 dark:hover:bg-white"><FilePlus2 className="h-3 w-3" />{t("新建", "New")}</button>
        </div>

        <div className="border-b border-zinc-200 bg-zinc-50 px-3.5 py-2.5 dark:border-zinc-800 dark:bg-zinc-950">
          <div className="lk-row-between text-[11px]">
            <span className="font-medium lk-tx">{t("置顶预算水位", "Pinned Context Budget")}</span>
            <span className={`lk-pill border-transparent font-mono font-semibold ${pinnedTone.badge}`}>{pinnedBudgetPct}%</span>
          </div>
          <div className="mt-1.5 h-1.5 w-full overflow-hidden rounded-full bg-zinc-200 dark:bg-zinc-800">
            <div className={`h-full rounded-full transition-all ${pinnedTone.bar}`} style={{ width: `${Math.min(100, pinnedBudgetPct)}%` }} />
          </div>
          <div className="lk-row-between mt-1.5 lk-mono-2xs lk-tx-sub">
            <span>{activeArchMapTokens > 0 ? t(`置顶 ${localPinnedTokens} + 架构图 ${activeArchMapTokens}`, `Pinned ${localPinnedTokens} + Map ${activeArchMapTokens}`) : t(`置顶 ${localPinnedTokens} tok`, `Pinned ${localPinnedTokens} tok`)}</span>
            <span>/ {defaultBudget.toLocaleString()}</span>
          </div>
          {pinnedBudgetPct >= 85 && <div className="lk-row mt-1 gap-1 text-[10px] text-rose-600 dark:text-rose-400"><AlertTriangle className="lk-ico-xs" /><span>{t("置顶内容接近预算上限，可能挤压任务与交接上下文", "Pinned context nears budget cap and may crowd out task/handoff slices")}</span></div>}
          {pinnedBudgetPct >= 50 && pinnedBudgetPct < 85 && <div className="mt-1 text-[10px] text-amber-600 dark:text-amber-400">{t("置顶占比超过 50%，建议将非全局文档改为按标签匹配", "Pinned share > 50%; consider unpinning module docs and using tags")}</div>}
        </div>

        <div className="flex gap-1.5 overflow-x-auto p-2 md:flex-1 md:flex-col md:space-y-1 md:overflow-x-hidden md:overflow-y-auto">
          {store.docs.length === 0 && <div className="lk-muted px-2 py-2 md:py-6 md:text-center">{t("暂无文档", "No documents yet")}</div>}
          {store.docs.map((doc) => {
            const active = activeDoc?.id === doc.id && rightMode !== "proposals" && rightMode !== "arch_map";
            return (
              <div key={doc.id} onClick={() => requestSelectDoc(doc.id, doc.title)} className={`group shrink-0 cursor-pointer rounded-xl px-3 py-2 transition md:shrink md:py-2.5 ${active ? "bg-zinc-100 dark:bg-zinc-800" : "hover:bg-zinc-50 dark:hover:bg-zinc-800"}`}>
                <div className="flex items-start justify-between gap-2">
                  <div className="min-w-0 flex-1">
                    <div className="lk-row-between flex-nowrap gap-1.5">
                      <span className="lk-row min-w-0 gap-1.5">
                        <span className="truncate text-xs font-medium lk-tx-strong">{doc.title}</span>
                        {activeDoc?.id === doc.id && isDirty && <span title={t("存在未保存修改", "Unsaved edits")} className="h-1.5 w-1.5 shrink-0 rounded-full bg-amber-500" />}
                      </span>
                      <span className="shrink-0 rounded bg-zinc-200 px-1.5 py-0.5 font-mono text-[9px] text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300">~{(docTokenCounts.get(doc.id) ?? 0).toLocaleString()} tok</span>
                    </div>
                    <div className="mt-0.5 truncate lk-mono-2xs text-zinc-400">v{doc.version} · {doc.slug}</div>
                    {doc.tags.length > 0 && (
                      <div className="mt-1.5 flex flex-wrap gap-1">
                        {doc.tags.slice(0, 3).map((tag) => <span key={tag} className="rounded-md bg-indigo-500/10 px-1.5 py-0.5 font-mono text-[9px] text-indigo-700 dark:text-indigo-300">{tag}</span>)}
                        {doc.tags.length > 3 && <span className="rounded-md bg-zinc-200 px-1.5 py-0.5 font-mono text-[9px] text-zinc-500 dark:bg-zinc-800 dark:text-zinc-400">+{doc.tags.length - 3}</span>}
                      </div>
                    )}
                  </div>
                  <button type="button" aria-label={doc.pinned ? t("取消置顶", "Unpin document") : t("置顶到全部上下文包", "Pin to all agents")} title={doc.pinned ? t("取消置顶", "Unpin document") : t("置顶到全部上下文包", "Pin to all agents")} onClick={(e) => { e.stopPropagation(); void handleTogglePinned(doc.id, doc.pinned, doc.version); }} className={`rounded-md p-1 transition ${doc.pinned ? "text-indigo-600 dark:text-indigo-400" : "text-zinc-400 hover:text-zinc-600 focus-visible:opacity-100 sm:[@media(hover:hover)]:opacity-0 sm:group-hover:opacity-100 dark:text-zinc-500 dark:hover:text-zinc-300"}`}>
                    {doc.pinned ? <Pin className="h-3 w-3" /> : <PinOff className="h-3 w-3" />}
                  </button>
                </div>
              </div>
            );
          })}
        </div>
      </aside>

      <div className="flex flex-1 flex-col overflow-hidden bg-zinc-50 dark:bg-zinc-950">
        <div className="lk-toolbar py-2">
          <div className="inline-flex flex-wrap rounded-lg bg-zinc-100 p-0.5 dark:bg-zinc-900">
            {modeTabs.map(({ id, label, Icon, badge }) => (
              <button key={id} type="button" onClick={() => { setRightMode(id); if (id === "arch_map") void refreshArchMap(); }} className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 text-xs font-medium transition ${rightMode === id ? "bg-white text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-zinc-100" : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"}`}>
                <Icon className="h-3.5 w-3.5" />{label}
                {badge !== undefined && <span className="rounded-full bg-indigo-600 px-1.5 py-0.5 lk-mono-2xs font-semibold text-white">{badge}</span>}
              </button>
            ))}
          </div>
          {activeDoc && rightMode === "editor" && (
            <div className="lk-row text-[11px] text-zinc-400">
              {isDirty && <span className="lk-badge bg-amber-500/10 text-amber-700 dark:bg-amber-500/10 dark:text-amber-300"><span className="h-1.5 w-1.5 rounded-full bg-amber-500" />{t("未保存", "Unsaved")}</span>}
              <span className="lk-pill border-transparent bg-zinc-100 font-mono dark:bg-zinc-900">~{draftTokens.toLocaleString()} tok</span>
              <span>v{draft.baseVersion} · {formatRelativeTime(activeDoc.updated_at)}</span>
              {activeDoc.version !== draft.baseVersion && <span className="lk-pill border-transparent bg-amber-500/10 text-amber-600 dark:text-amber-300"><AlertTriangle className="h-3 w-3" />{t(`已有新版 v${activeDoc.version}`, `Newer v${activeDoc.version}`)}</span>}
            </div>
          )}
        </div>

        {pendingSwitch && isDirty && activeDoc && (
          <div className="lk-row-between border-b border-amber-300 bg-amber-50 px-5 py-2.5 text-xs text-amber-900 dark:border-amber-500/30 dark:bg-amber-500/10 dark:text-amber-100">
            <div className="lk-row min-w-0 font-medium">
              <AlertTriangle className="lk-ico text-amber-600 dark:text-amber-400" />
              <span className="truncate">{t(`当前文档「${activeDoc.title}」有未保存修改，切换至「${pendingSwitch.title}」前要如何处理？`, `Unsaved edits in "${activeDoc.title}". Save before switching to "${pendingSwitch.title}"?`)}</span>
            </div>
            <div className="lk-row shrink-0 gap-1.5">
              <button type="button" disabled={saving} onClick={() => setPendingSwitch(null)} className="lk-btn-ghost px-2.5 py-1 text-[11px] text-amber-800 dark:text-amber-200">{t("取消", "Cancel")}</button>
              <button type="button" disabled={saving} onClick={() => { setPendingSwitch(null); setSelectedDocId(pendingSwitch.docId); if (rightMode === "proposals") setRightMode("editor"); }} className="lk-btn-secondary border-amber-400 px-2.5 py-1 text-[11px] text-amber-900 dark:border-amber-500/30 dark:text-amber-200">{t("放弃并切换", "Discard & Switch")}</button>
              <button type="button" disabled={saving} onClick={async () => { const targetId = pendingSwitch.docId; if (await saveActiveDoc()) { setPendingSwitch(null); setSelectedDocId(targetId); if (rightMode === "proposals") setRightMode("editor"); } }} className="lk-btn-primary px-2.5 py-1 text-[11px]">{saving ? t("保存中...", "Saving...") : t("保存并切换", "Save & Switch")}</button>
            </div>
          </div>
        )}

        <div className="flex-1 overflow-y-auto p-5 md:p-6">
          {(rightMode === "editor" || rightMode === "revisions") && !activeDoc && (
            <EmptyState className="mx-auto mt-12 max-w-sm bg-white p-10 dark:bg-zinc-900" icon={<BookOpen className="h-7 w-7" />} title={t("暂无上下文文档", "No Context Documents")} description={t("创建架构规范、接口契约或开发准则，智能体将在执行任务时自动读取。", "Create architecture specs or guidelines so agents share the same source of truth.")} action={<button type="button" onClick={() => patchNewDoc({ open: true })} className="lk-btn-primary"><FilePlus2 className="h-3.5 w-3.5" />{t("新建文档", "New Document")}</button>} />
          )}

          {rightMode === "editor" && activeDoc && (
            <form onSubmit={(e) => { e.preventDefault(); if (isDirty) void saveActiveDoc(); }} className="mx-auto flex h-full max-w-3xl flex-col gap-3.5">
              <input value={draft.title} onChange={(e) => patchDraft({ title: e.target.value })} placeholder={t("文档标题", "Document title")} className="bg-transparent text-xl font-semibold tracking-tight text-zinc-900 outline-none placeholder:text-zinc-400 dark:text-zinc-100" />
              <div className="lk-panel lk-row flex-wrap px-3 py-2">
                <Tag className="lk-ico text-zinc-400" />
                <input value={draft.tags} onChange={(e) => patchDraft({ tags: e.target.value })} placeholder={t("标签（逗号分隔，用于按任务范围自动匹配，例如: core, mcp, api）", "Tags (comma-separated for scoped matching, e.g. core, mcp, api)")} className="min-w-[200px] flex-1 bg-transparent font-mono text-xs text-zinc-800 outline-none placeholder:text-zinc-400 dark:text-zinc-200" />
                <span className="shrink-0 lk-mono-2xs text-zinc-400">{t(`草稿约 ${draftTokens.toLocaleString()} tok`, `Draft ~${draftTokens.toLocaleString()} tok`)}</span>
              </div>
              <textarea value={draft.content} onChange={(e) => patchDraft({ content: e.target.value })} rows={16} placeholder={t("在此编写共享的 Markdown 上下文...", "Write markdown context for agents...")} className="lk-input min-h-[320px] flex-1 rounded-2xl p-5 font-mono leading-relaxed" />
              <div className="lk-row flex-wrap gap-2.5">
                <input value={draft.summary} onChange={(e) => patchDraft({ summary: e.target.value })} placeholder={t("本次修改说明（可选）...", "Optional note about this change...")} className="lk-input min-w-[200px] flex-1" />
                {isDirty && <button type="button" disabled={saving} onClick={() => { setDraft({ title: activeDoc.title, content: activeDoc.content, tags: activeDoc.tags.join(", "), summary: "", baseVersion: activeDoc.version }); setPendingSwitch(null); }} className="lk-btn-secondary"><RotateCcw className="h-3.5 w-3.5" />{t("放弃修改", "Discard")}</button>}
                <button type="submit" disabled={saving || !isDirty} title={isDirty ? t("保存文档 (Ctrl/⌘+S)", "Save document (Ctrl/⌘+S)") : t("当前无未保存修改", "No unsaved edits")} className="lk-btn-primary px-4"><Save className="h-3.5 w-3.5" />{saving ? t("保存中...", "Saving...") : t("保存", "Save")}</button>
              </div>
            </form>
          )}

          {rightMode === "arch_map" && (
            <div className="mx-auto max-w-4xl space-y-4">
              <div className="lk-row-between">
                <div>
                  <h3 className="lk-heading">{t("自动缓存工作区架构地图", "Auto-Cached Workspace Architecture Map")}</h3>
                  <p className="lk-muted mt-0.5 text-xs">{t("当工作区没有自定义置顶架构文档时，Lokiro 自动将此地图注入 Layer 0 静态前缀以降低冷启动探索开销。", "When no custom pinned architecture doc exists, Lokiro injects this cached map into the Layer 0 static prefix to cut cold-start exploration.")}</p>
                </div>
                <div className="lk-row">
                  <span className={`lk-badge px-2.5 py-1 text-[11px] ${archMap.preview?.has_pinned_architecture_doc ? "bg-amber-500/10 text-amber-700 dark:text-amber-300" : "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300"}`}>
                    {archMap.preview?.has_pinned_architecture_doc ? t("已被自定义置顶架构文档接管", "Overridden by pinned architecture doc") : t("自动注入生效中", "Active (Auto-Injected)")}
                  </span>
                  <button type="button" disabled={archMap.loading} onClick={() => void refreshArchMap()} className="lk-btn-secondary py-1"><RefreshCw className={`h-3 w-3 ${archMap.loading ? "animate-spin" : ""}`} />{t("刷新", "Refresh")}</button>
                </div>
              </div>
              {archMap.error && <div className="rounded-xl border border-rose-200 bg-rose-50 px-3.5 py-2.5 text-xs text-rose-700 dark:border-rose-500/30 dark:bg-rose-500/10 dark:text-rose-300">{archMap.error}</div>}
              {archMap.preview && (
                <>
                  <div className="grid grid-cols-2 gap-3 sm:grid-cols-4">
                    <StatTile label={t("架构图 Token", "Arch Map Tokens")} value={archMap.preview.arch_map_tokens.toLocaleString()} />
                    <StatTile label={t("置顶文档 Token", "Pinned Docs Tokens")} value={archMap.preview.pinned_docs_tokens.toLocaleString()} tone="indigo" />
                    <StatTile label={t("全部文档 Token", "All Docs Tokens")} value={archMap.preview.total_docs_tokens.toLocaleString()} />
                    <StatTile label={t("默认预算上限", "Default Budget")} value={archMap.preview.default_token_budget.toLocaleString()} />
                  </div>
                  <div className="lk-card overflow-hidden p-0">
                    <div className="lk-row-between border-b border-zinc-200 px-4 py-2 text-[11px] text-zinc-500 dark:border-zinc-800">
                      <span>{t("自动缓存内容预览", "Cached Map Payload")}</span>
                      <span className="font-mono">~{archMap.preview.arch_map_tokens.toLocaleString()} tok</span>
                    </div>
                    <pre className="max-h-[480px] overflow-auto whitespace-pre-wrap p-4 font-mono text-xs leading-relaxed text-zinc-800 dark:text-zinc-200">
                      {archMap.preview.arch_map || t("当前工作区目录无可索引源码文件。", "No indexable source files found in workspace root.")}
                    </pre>
                  </div>
                </>
              )}
            </div>
          )}

          {rightMode === "revisions" && activeDoc && (
            <div className="mx-auto grid max-w-5xl grid-cols-1 gap-4 lg:grid-cols-3">
              <div className="space-y-2">
                {revisions.length === 0 && <EmptyState className="py-6" title={t("暂无历史版本。", "No revisions yet.")} />}
                {revisions.map((rev) => (
                  <button key={rev.id} type="button" onClick={() => setSelectedRevision(rev)} className={`lk-panel w-full p-3 text-left transition ${selectedRevision?.id === rev.id ? "border-indigo-500 bg-indigo-500/10" : "hover:border-zinc-300"}`}>
                    <div className="lk-row-between"><span className="font-mono text-xs font-semibold text-indigo-600 dark:text-indigo-400">v{rev.version}</span><span className="text-[10px] text-zinc-400">{formatRelativeTime(rev.created_at)}</span></div>
                    <div className="mt-1 text-xs font-medium text-zinc-800 dark:text-zinc-200">{rev.summary}</div>
                    <div className="mt-0.5 lk-mono-2xs text-zinc-400">{rev.author}</div>
                  </button>
                ))}
              </div>
              <div className="lg:col-span-2">
                {selectedRevision ? <DiffViewer before={revisions.find((r) => r.version === selectedRevision.version - 1)?.content ?? ""} after={selectedRevision.content} beforeLabel={`v${Math.max(0, selectedRevision.version - 1)}`} afterLabel={`v${selectedRevision.version}`} /> : <EmptyState title={t("选择一个版本查看差异。", "Select a revision to view changes.")} />}
              </div>
            </div>
          )}

          {rightMode === "proposals" && (
            <div className="mx-auto max-w-3xl space-y-4">
              {store.proposals.length === 0 && <EmptyState className="bg-white dark:bg-zinc-900" title={t("暂无智能体提交的变更提案。", "No agent patch proposals yet.")} />}
              {store.proposals.map((prop) => {
                const targetDoc = store.docs.find((d) => d.id === prop.doc_id);
                const st = PROPOSAL_STATUS[prop.status] ?? { zh: prop.status, en: prop.status, cls: "bg-rose-500/10 text-rose-600 dark:text-rose-300" };
                return (
                  <div key={prop.id} className="lk-card">
                    <div className="lk-row-between mb-3 items-start">
                      <div>
                        <div className="lk-row"><span className="lk-heading">{targetDoc?.title ?? prop.doc_id}</span><span className={`lk-badge ${st.cls}`}>{t(st.zh, st.en)}</span></div>
                        <p className="mt-1 text-xs font-medium lk-tx">{prop.diff_summary}</p>
                        <p className="lk-muted mt-0.5">{prop.rationale} · <span className="font-mono">{prop.proposer_agent_id ?? "agent"}</span></p>
                      </div>
                      {targetDoc && targetDoc.version !== prop.base_version && prop.status === "pending" && (
                        <span className="lk-pill border-transparent bg-amber-500/10 py-1 text-[11px] text-amber-700 dark:text-amber-300"><AlertTriangle className="h-3 w-3" />{t(`基线版本已过期 v${prop.base_version}`, `Outdated base v${prop.base_version}`)}</span>
                      )}
                    </div>
                    <DiffViewer before={targetDoc?.content ?? ""} after={prop.proposed_content} beforeLabel={t(`当前 v${targetDoc?.version ?? prop.base_version}`, `Current (v${targetDoc?.version ?? prop.base_version})`)} afterLabel={t("提案内容", "Proposed")} />
                    {prop.status === "pending" && (
                      <div className="lk-row mt-3 flex-wrap">
                        <input value={reviewComments[prop.id] ?? ""} onChange={(e) => setReviewComments((prev) => ({ ...prev, [prop.id]: e.target.value }))} placeholder={t("可选审批备注...", "Optional review note...")} className="lk-input min-w-[200px] flex-1" />
                        <button type="button" onClick={() => void handleResolveProposal(prop.id, "rejected")} className="lk-btn-secondary hover:border-rose-500/30 hover:bg-rose-500/20 hover:text-rose-600"><X className="h-3.5 w-3.5" />{t("拒绝", "Reject")}</button>
                        <button type="button" onClick={() => void handleResolveProposal(prop.id, "approved")} className="lk-btn-primary bg-emerald-600 hover:bg-emerald-500"><Check className="h-3.5 w-3.5" />{t("批准并应用", "Approve & Apply")}</button>
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          )}
        </div>
      </div>

      {newDoc.open && (
        <ModalShell onClose={() => patchNewDoc({ open: false })} title={t("新建上下文文档", "New Document")} onSubmit={handleCreateDoc} footer={<><button type="button" onClick={() => patchNewDoc({ open: false })} className="lk-btn-ghost">{t("取消", "Cancel")}</button><button type="submit" disabled={newDoc.creating} className="lk-btn-primary">{newDoc.creating ? t("创建中...", "Creating...") : t("创建", "Create")}</button></>}>
          <div className="space-y-3 text-xs">
            <div className="grid grid-cols-2 gap-3">
              <Field label={t("标题", "Title")}><input required autoFocus value={newDoc.title} onChange={(e) => patchNewDoc({ title: e.target.value, ...(!newDoc.slugTouched ? { slug: slugify(e.target.value) } : {}) })} placeholder="e.g. Testing Strategy" className="lk-input" /></Field>
              <Field label={t("标识 (Slug)", "Slug")}><input required value={newDoc.slug} onChange={(e) => patchNewDoc({ slugTouched: true, slug: e.target.value })} placeholder="testing-strategy" className="lk-input font-mono" /></Field>
            </div>
            <Field label={t("标签（可选）", "Tags (optional)")}><input value={newDoc.tags} onChange={(e) => patchNewDoc({ tags: e.target.value })} placeholder="rust, security, api" className="lk-input" /></Field>
            <label className="lk-row lk-tx"><input type="checkbox" checked={newDoc.pinned} onChange={(e) => patchNewDoc({ pinned: e.target.checked })} className="accent-indigo-600" /><span>{t("置顶（自动注入到所有智能体上下文）", "Pin to every agent context packet")}</span></label>
            <Field label={t("内容", "Content")}><textarea rows={6} value={newDoc.content} onChange={(e) => patchNewDoc({ content: e.target.value })} className="lk-input p-3 font-mono" /></Field>
          </div>
        </ModalShell>
      )}
    </div>
  );
}
