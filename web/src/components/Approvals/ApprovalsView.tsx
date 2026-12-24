import { useEffect, useMemo, useRef, useState } from "react";
import { AlertTriangle, Check, CheckCheck, CheckCircle2, FileDiff, GitBranch, GitPullRequest, HelpCircle, Link2, Loader2, MessageSquare, RefreshCw, Send, ShieldAlert, ShieldCheck, Sparkles, Terminal, X, Zap } from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { AgentProvider, ApprovalAiSummary, ApprovalKind, ApprovalRequest, RunMode } from "../../types";
import { formatRelativeTime } from "../../utils/diff";
import { getAntigravityDefaultModel, mergeProviderPresets, normalizeModelOptions } from "../../utils/modelPresets";
import { extractDialogueEscalationInfo, isTurboReviewer, normalizeRunMode, parseTurboReviewerLabel } from "../../utils/runMode";
import { resolveReadableTaskTitle } from "../../utils/taskTitle";
import { DiffViewer } from "../shared/DiffViewer";

interface ApprovalsViewProps { store: LokiroStore; }

const KIND_STYLE: Record<
  ApprovalKind,
  { zh: string; en: string; cls: string; Icon: typeof Terminal }
> = {
  command_execution: { zh: "命令审批", en: "Command", cls: "bg-amber-500/10 text-amber-700 dark:text-amber-300", Icon: Terminal }, context_patch: { zh: "上下文提案", en: "Context Patch", cls: "bg-violet-500/10 text-violet-700 dark:text-violet-300", Icon: GitPullRequest },
  task_completion: { zh: "完成验收", en: "Completion", cls: "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300", Icon: FileDiff }, task_execution: { zh: "启动闸门", en: "Start Gate", cls: "bg-sky-500/10 text-sky-700 dark:text-sky-300", Icon: ShieldAlert },
  file_conflict_override: { zh: "冲突覆盖", en: "Conflict Override", cls: "bg-rose-500/10 text-rose-700 dark:text-rose-300", Icon: ShieldAlert }, custom: { zh: "人工介入", en: "Escalation", cls: "bg-zinc-100 text-zinc-700 dark:bg-zinc-800 dark:text-zinc-300", Icon: ShieldAlert },
};

function readAiSummary(app: ApprovalRequest): ApprovalAiSummary | null {
  const raw = app.payload?.ai_summary;
  if (!raw || typeof raw !== "object") return null;
  const candidate = raw as Partial<ApprovalAiSummary>;
  if (!candidate.conclusion || typeof candidate.conclusion !== "string") return null;
  return {
    conclusion: candidate.conclusion, highlights: Array.isArray(candidate.highlights) ? candidate.highlights : [], verification: typeof candidate.verification === "string" ? candidate.verification : "", risks: Array.isArray(candidate.risks) ? candidate.risks : [],
    recommendation: typeof candidate.recommendation === "string" ? candidate.recommendation : "approve", recommendation_reason: typeof candidate.recommendation_reason === "string" ? candidate.recommendation_reason : "",
    provider: typeof candidate.provider === "string" ? candidate.provider : "", model: typeof candidate.model === "string" ? candidate.model : "", generated_at: typeof candidate.generated_at === "string" ? candidate.generated_at : "",
  };
}

function recommendationBadge(
  rec: string, t: (zh: string, en: string) => string
): { label: string; cls: string } {
  switch (rec) {
    case "approve": return { label: t("建议批准", "Recommend Approve"), cls: "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300" };
    case "reject": return { label: t("建议拒绝", "Recommend Reject"), cls: "bg-rose-500/15 text-rose-700 dark:text-rose-300" };
    default: return { label: t("建议补充推进", "Recommend Revise"), cls: "bg-amber-500/15 text-amber-700 dark:text-amber-300" };
  }
}

type ApprovalKindFilter = "all" | "dialogue_clarification" | "task_completion" | "command_execution" | "context_patch" | "file_conflict_override";

export function ApprovalsView({ store }: ApprovalsViewProps) {
  const { t } = useI18n();
  const [filter, setFilter] = useState<"pending" | "all">("pending");
  const [kindFilter, setKindFilter] = useState<ApprovalKindFilter>("all");
  const [notes, setNotes] = useState<Record<string, string>>({});
  const [busyId, setBusyId] = useState<string | null>(null);
  const [confirmBatchApprove, setConfirmBatchApprove] = useState(false);
  const [batchApproving, setBatchApproving] = useState(false);
  const [switchingMode, setSwitchingMode] = useState(false);
  const presets = useMemo(
    () => mergeProviderPresets(store.connectors?.provider_presets),
    [store.connectors?.provider_presets]
  );
  const defaultSummaryModelKey = useMemo(() => {
    const defModel = getAntigravityDefaultModel(presets);
    return defModel ? `antigravity:${defModel}` : "auto";
  }, [presets]);
  const [summaryModelKey, setSummaryModelKey] = useState<string>(() => {
    const defModel = getAntigravityDefaultModel(store.connectors?.provider_presets);
    return defModel ? `antigravity:${defModel}` : "auto";
  });
  const [summaryModelTouched, setSummaryModelTouched] = useState(false);
  const inputRefs = useRef<Record<string, HTMLTextAreaElement | null>>({});

  useEffect(() => {
    if (store.backendMode !== "live") return;
    void store.refreshAntigravityModels({ silent: true });
  }, [store.backendMode, store.refreshAntigravityModels]);

  useEffect(() => {
    if (!summaryModelTouched && summaryModelKey !== defaultSummaryModelKey) {
      setSummaryModelKey(defaultSummaryModelKey);
    }
  }, [defaultSummaryModelKey, summaryModelKey, summaryModelTouched]);

  const modelChoices = useMemo(() => {
    const out: Array<{ key: string; label: string; provider?: AgentProvider; model?: string }> = [
      { key: "auto", label: t("默认模型", "Workspace Default") },
    ];
    const seen = new Set<string>(["auto"]);
    const orderedPresets = [...presets].sort((a, b) => {
      if (a.provider === "antigravity" && b.provider !== "antigravity") return -1;
      if (b.provider === "antigravity" && a.provider !== "antigravity") return 1;
      return 0;
    });

    for (const preset of orderedPresets) {
      const prefix = preset.provider === "antigravity" ? "Antigravity" : preset.label;
      for (const opt of normalizeModelOptions(preset)) {
        const key = `${preset.provider}:${opt.id}`;
        if (seen.has(key)) continue;
        seen.add(key);
        const optDisplay =
          opt.label && opt.label !== opt.id ? `${opt.label} — ${opt.id}` : opt.id;
        out.push({
          key,
          label: `${prefix} · ${optDisplay}`,
          provider: preset.provider,
          model: opt.id,
        });
      }
    }
    return out;
  }, [presets, t]);

  const activeModelChoice = useMemo(
    () => modelChoices.find((c) => c.key === summaryModelKey) ?? modelChoices[0],
    [modelChoices, summaryModelKey]
  );

  const taskMap = useMemo(
    () => new Map(store.tasks.map((item) => [item.id, item])),
    [store.tasks]
  );
  const statusFilteredItems = useMemo(
    () => store.approvals.filter((a) => (filter === "pending" ? a.status === "pending" : true)),
    [filter, store.approvals]
  );
  const items = useMemo(
    () =>
      kindFilter === "all"
        ? statusFilteredItems
        : kindFilter === "dialogue_clarification"
        ? statusFilteredItems.filter((a) => extractDialogueEscalationInfo(a).isDialogueEscalation)
        : statusFilteredItems.filter((a) => a.kind === kindFilter),
    [kindFilter, statusFilteredItems]
  );
  const pendingCompletionItems = useMemo(
    () => items.filter((a) => a.status === "pending" && a.kind === "task_completion"),
    [items]
  );

  const controllableRun = useMemo(() => {
    const isActive = (st: string) => st === "running" || st === "waiting_approval" || st === "paused";
    if (store.activeRun && isActive(store.activeRun.status)) return store.activeRun;
    return store.runs.find((r) => isActive(r.status)) ?? null;
  }, [store.activeRun, store.runs]);

  const activeRunMode: RunMode = controllableRun
    ? normalizeRunMode(controllableRun.run_mode ?? store.activeWorkspace?.default_run_mode)
    : normalizeRunMode(store.activeWorkspace?.default_run_mode);

  const handleToggleActiveRunMode = async (nextMode: RunMode) => {
    if (!controllableRun || switchingMode) return;
    setSwitchingMode(true);
    try {
      await store.updateRunMode(controllableRun.id, nextMode);
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("切换运行模式失败", "Failed to switch run mode")
      );
    } finally {
      setSwitchingMode(false);
    }
  };

  useEffect(() => {
    if (pendingCompletionItems.length < 2 && confirmBatchApprove) {
      setConfirmBatchApprove(false);
    }
  }, [confirmBatchApprove, pendingCompletionItems.length]);

  const handleBatchApprove = async () => {
    if (batchApproving || pendingCompletionItems.length < 2) return;
    setBatchApproving(true);
    let succeeded = 0;
    let failed = 0;
    try {
      for (const app of pendingCompletionItems) {
        const rawNote = notes[app.id]?.trim() || "";
        try {
          await store.resolveApproval(app.id, {
            decision: "approved",
            decided_by: "human_director",
            decision_note: rawNote || undefined,
            human_note: rawNote || undefined,
          });
          succeeded += 1;
        } catch {
          failed += 1;
        }
      }
      if (failed === 0) {
        store.notify(
          "success",
          t(`已批量批准 ${succeeded} 项待验收任务。`, `Batch approved ${succeeded} completion approval(s).`)
        );
      } else {
        store.notify(
          "info",
          t(
            `批量批准完成：成功 ${succeeded} 项，失败 ${failed} 项。`,
            `Batch approve finished: ${succeeded} succeeded, ${failed} failed.`
          )
        );
      }
    } finally {
      setBatchApproving(false);
      setConfirmBatchApprove(false);
    }
  };

  const handleResolve = async (
    approval: ApprovalRequest, decision: "approved" | "rejected" | "continue"
  ) => {
    const rawNote = notes[approval.id]?.trim() || "";
    if (decision === "continue" && !rawNote) { store.notify( "info", t("请先在下方输入框补充要求或修改意见，再点击继续推进。", "Please enter supplemental instructions before continuing.") ); inputRefs.current[approval.id]?.focus(); return; }

    setBusyId(approval.id);
    try {
      await store.resolveApproval(approval.id, { decision, decided_by: "human_director", decision_note: rawNote || undefined, human_note: rawNote || undefined, supplement: decision === "continue" ? rawNote : undefined, auto_redispatch: decision === "continue" ? true : undefined });
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("审批操作失败", "Failed to resolve approval")
      );
    } finally { setBusyId(null); }
  };

  const handleSummarizeOne = async (approvalId: string) => {
    try {
      await store.summarizeApproval(approvalId, { provider: activeModelChoice?.provider ?? null, model: activeModelChoice?.model ?? null });
      store.notify("success", t("已生成 AI 结论摘要。", "AI conclusion ready."));
    } catch (err) { store.notify( "error", err instanceof Error ? err.message : t("AI 总结失败", "Failed to summarize approval") ); }
  };

  const handleSummarizeAll = async () => {
    try {
      await store.summarizePendingApprovals({ provider: activeModelChoice?.provider ?? null, model: activeModelChoice?.model ?? null });
    } catch (err) { store.notify( "error", err instanceof Error ? err.message : t("批量 AI 总结失败", "Failed to summarize pending approvals") ); }
  };

  return (
    <div className="flex h-full flex-col overflow-hidden bg-zinc-50 dark:bg-zinc-950">
      {/* Slim Header */}
      <div className="flex flex-wrap items-center justify-between gap-3 border-b border-zinc-200/80 bg-white/70 px-5 py-2.5 backdrop-blur-xs dark:border-zinc-800/80 dark:bg-zinc-950/70">
        <div className="flex items-center gap-2">
          <h2 className="text-sm font-semibold text-zinc-900 dark:text-zinc-100">{t("审批队列", "Approvals")}</h2>
          {store.pendingApprovalsCount > 0 && ( <span className="rounded-full bg-indigo-500/10 px-2 py-0.5 text-[11px] font-medium text-indigo-600 dark:text-indigo-300">{t(`${store.pendingApprovalsCount} 待处理`, `${store.pendingApprovalsCount} pending`)}</span> )}
        </div>

        <div className="flex flex-wrap items-center gap-2">
          {store.pendingApprovalsCount > 0 && (
            <div className="flex items-center gap-1.5">
              <select
                value={activeModelChoice?.key ?? "auto"}
                onFocus={() => {
                  if (store.backendMode === "live") {
                    void store.refreshAntigravityModels({ silent: true });
                  }
                }}
                onChange={(e) => {
                  setSummaryModelTouched(true);
                  setSummaryModelKey(e.target.value);
                }}
                title={t("选择总结模型", "Select model for AI summary")}
                className="max-w-[180px] rounded-lg border border-zinc-200 bg-white px-2 py-1 text-[11px] text-zinc-700 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200"
              >
                {modelChoices.map((opt) => (
                  <option key={opt.key} value={opt.key}>{opt.label}</option>
                ))}
              </select>
              <button
                type="button"
                disabled={store.antigravityModelsRefreshing}
                onClick={() => void store.refreshAntigravityModels({ force: true })}
                title={t("刷新 Antigravity 可用模型列表", "Refresh live Antigravity models")}
                aria-label={t("刷新 Antigravity 可用模型列表", "Refresh live Antigravity models")}
                className="rounded-lg border border-zinc-200 bg-white p-1 text-zinc-500 transition hover:bg-zinc-50 hover:text-zinc-800 disabled:opacity-50 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-400 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
              >
                <RefreshCw className={`h-3 w-3 ${store.antigravityModelsRefreshing ? "animate-spin" : ""}`} />
              </button>
              <button type="button" disabled={store.summarizingAllApprovals} onClick={() => void handleSummarizeAll()} className="inline-flex items-center gap-1.5 rounded-lg bg-violet-600 px-2.5 py-1 text-[11px] font-medium text-white transition hover:bg-violet-500 disabled:opacity-60">
                {store.summarizingAllApprovals ? (
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                ) : (
                  <Sparkles className="h-3.5 w-3.5" />
                )}
                {store.summarizingAllApprovals ? t("总结中...", "Summarizing...") : t("AI 总结待审批", "AI Summarize Pending")}
              </button>
            </div>
          )}

          <div className="inline-flex rounded-lg bg-zinc-100 p-0.5 text-xs dark:bg-zinc-900">
            <button type="button" onClick={() => setFilter("pending")} className={`rounded-md px-2.5 py-1 font-medium transition ${ filter === "pending" ? "bg-white text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-zinc-100" : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400" }`}>
              {t(`待处理 (${store.pendingApprovalsCount})`, `Pending (${store.pendingApprovalsCount})`)}
            </button>
            <button type="button" onClick={() => setFilter("all")} className={`rounded-md px-2.5 py-1 font-medium transition ${ filter === "all" ? "bg-white text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-zinc-100" : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400" }`}>
              {t(`全部 (${store.approvals.length})`, `All (${store.approvals.length})`)}
            </button>
          </div>
        </div>
      </div>

      {/* Turbo / Default Mode Banner */}
      {controllableRun && activeRunMode === "turbo" && (
        <div className="flex flex-wrap items-center justify-between gap-2 border-b border-amber-400/35 bg-amber-500/10 px-5 py-2 text-xs text-amber-950 dark:border-amber-500/30 dark:bg-amber-500/15 dark:text-amber-100">
          <div className="flex items-center gap-2">
            <Zap className="h-3.5 w-3.5 shrink-0 fill-current text-amber-500" />
            <span>
              <span className="font-semibold">{t("Turbo 自动评审合并模式运行中", "Turbo Auto-Review & Merge Active")}</span>
              {" · "}
              {t(
                "模型将自动审查待审批项、同意通过并整体合并子分支（遇到拒绝或高风险项会保留在此等待您处理）。",
                "AI automatically reviews, approves, and merges branches (rejected or risky items remain here for manual review)."
              )}
            </span>
          </div>
          <button
            type="button"
            disabled={switchingMode}
            onClick={() => void handleToggleActiveRunMode("default")}
            className="inline-flex shrink-0 items-center gap-1 rounded-lg border border-amber-500/40 bg-white/90 px-2.5 py-1 text-[11px] font-medium text-amber-900 transition hover:bg-white disabled:opacity-50 dark:border-amber-400/40 dark:bg-zinc-900 dark:text-amber-200 dark:hover:bg-zinc-800"
          >
            {switchingMode ? <Loader2 className="h-3 w-3 animate-spin" /> : <ShieldCheck className="h-3 w-3" />}
            {t("切回默认模式", "Switch to Default")}
          </button>
        </div>
      )}

      {controllableRun && activeRunMode === "default" && store.pendingApprovalsCount > 0 && (
        <div className="flex flex-wrap items-center justify-between gap-2 border-b border-indigo-200/70 bg-indigo-50/60 px-5 py-2 text-xs text-indigo-950 dark:border-indigo-500/25 dark:bg-indigo-950/30 dark:text-indigo-100">
          <div className="flex items-center gap-2">
            <ShieldCheck className="h-3.5 w-3.5 shrink-0 text-indigo-500" />
            <span>
              {t(
                "当前为默认人工评审模式，可逐项确认，或一键切换为 Turbo 由模型自动评审并整体合并。",
                "Running in Default manual-review mode. Review below or switch to Turbo for AI auto-review and branch merge."
              )}
            </span>
          </div>
          <button
            type="button"
            disabled={switchingMode}
            onClick={() => void handleToggleActiveRunMode("turbo")}
            className="inline-flex shrink-0 items-center gap-1 rounded-lg bg-amber-500 px-2.5 py-1 text-[11px] font-semibold text-white shadow-2xs transition hover:bg-amber-400 disabled:opacity-50 dark:text-zinc-950"
          >
            {switchingMode ? <Loader2 className="h-3 w-3 animate-spin" /> : <Zap className="h-3 w-3 fill-current" />}
            {t("切换为 Turbo 自动评审并合并", "Switch to Turbo Auto-Review & Merge")}
          </button>
        </div>
      )}

      {/* Approval Kind Filter & Batch Approve Sub-bar */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-zinc-200/70 bg-white/50 px-5 py-2 dark:border-zinc-800/70 dark:bg-zinc-950/50">
        <div className="flex flex-wrap items-center gap-1">
          {(
            [
              { id: "all", zh: "全部类型", en: "All Kinds" },
              { id: "dialogue_clarification", zh: "反问澄清", en: "Clarification" },
              { id: "task_completion", zh: "完成验收", en: "Completion" },
              { id: "command_execution", zh: "命令审批", en: "Command" },
              { id: "context_patch", zh: "上下文提案", en: "Context Patch" },
              { id: "file_conflict_override", zh: "冲突覆盖", en: "Conflict Override" },
            ] as Array<{ id: ApprovalKindFilter; zh: string; en: string }>
          ).map((opt) => {
            const count =
              opt.id === "all"
                ? statusFilteredItems.length
                : opt.id === "dialogue_clarification"
                ? statusFilteredItems.filter((a) => extractDialogueEscalationInfo(a).isDialogueEscalation).length
                : statusFilteredItems.filter((a) => a.kind === opt.id).length;
            const active = kindFilter === opt.id;
            return (
              <button
                key={opt.id}
                type="button"
                onClick={() => setKindFilter(opt.id)}
                className={`inline-flex items-center gap-1 rounded-full px-2.5 py-1 text-[11px] font-medium transition ${
                  active
                    ? "bg-zinc-900 text-white shadow-2xs dark:bg-zinc-100 dark:text-zinc-950"
                    : "bg-zinc-100/80 text-zinc-600 hover:bg-zinc-200/70 dark:bg-zinc-900 dark:text-zinc-400 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
                }`}
              >
                <span>{t(opt.zh, opt.en)}</span>
                <span className={`font-mono text-[10px] ${active ? "opacity-80" : "opacity-65"}`}>{count}</span>
              </button>
            );
          })}
        </div>

        {pendingCompletionItems.length >= 2 && (
          <div className="flex items-center gap-1.5">
            {confirmBatchApprove ? (
              <>
                <span className="text-[11px] font-medium text-emerald-700 dark:text-emerald-300">
                  {t(
                    `确认一次批准 ${pendingCompletionItems.length} 项待验收？`,
                    `Approve all ${pendingCompletionItems.length} pending completions?`
                  )}
                </span>
                <button
                  type="button"
                  disabled={batchApproving}
                  onClick={() => void handleBatchApprove()}
                  className="inline-flex items-center gap-1 rounded-lg bg-emerald-600 px-2.5 py-1 text-[11px] font-medium text-white transition hover:bg-emerald-500 disabled:opacity-50"
                >
                  {batchApproving ? <Loader2 className="h-3 w-3 animate-spin" /> : <CheckCheck className="h-3.5 w-3.5" />}
                  {batchApproving ? t("批准中...", "Approving...") : t("确认批量批准", "Confirm Batch Approve")}
                </button>
                <button
                  type="button"
                  disabled={batchApproving}
                  onClick={() => setConfirmBatchApprove(false)}
                  className="rounded-lg px-2 py-1 text-[11px] font-medium text-zinc-500 hover:bg-zinc-100 dark:text-zinc-400 dark:hover:bg-zinc-800"
                >
                  {t("取消", "Cancel")}
                </button>
              </>
            ) : (
              <button
                type="button"
                onClick={() => setConfirmBatchApprove(true)}
                className="inline-flex items-center gap-1 rounded-lg border border-emerald-300/80 bg-emerald-500/10 px-2.5 py-1 text-[11px] font-medium text-emerald-700 transition hover:bg-emerald-500/20 dark:border-emerald-500/40 dark:text-emerald-300"
              >
                <CheckCheck className="h-3.5 w-3.5" />
                {t(`批量批准 (${pendingCompletionItems.length})`, `Batch Approve (${pendingCompletionItems.length})`)}
              </button>
            )}
          </div>
        )}
      </div>

      {/* Inbox List */}
      <div className="flex-1 overflow-y-auto p-5">
        <div className="mx-auto max-w-3xl space-y-3">
          {items.length === 0 && (
            <div className="flex flex-col items-center justify-center gap-2 rounded-2xl border border-dashed border-zinc-200 bg-white py-14 text-center dark:border-zinc-800 dark:bg-zinc-900/50">
              <CheckCircle2 className="h-7 w-7 text-emerald-500" />
              <div className="text-sm font-medium text-zinc-900 dark:text-zinc-100">{filter === "pending" ? t("已全部处理完毕", "All caught up") : t("暂无审批记录", "No approval history yet")}</div>
              <p className="max-w-xs text-xs text-zinc-500 dark:text-zinc-400">{t( "智能体需要您确认的命令、交付或文档变更会实时出现在这里。", "Agent requests needing your review will appear here automatically." )}</p>
            </div>
          )}

          {items.map((app) => {
            const meta = KIND_STYLE[app.kind] ?? KIND_STYLE.custom;
            const Icon = meta.Icon;
            const linkedTask = app.task_id ? taskMap.get(app.task_id) : undefined;
            const resolvedTaskTitle = linkedTask ? resolveReadableTaskTitle(linkedTask) : null;
            const taskTitle = app.task_id ? resolvedTaskTitle?.displayTitle ?? app.task_id : null;
            const payload = app.payload ?? {};
            const proposalId = payload.proposal_id as string | undefined;
            const linkedProposal = proposalId ? store.proposals.find((p) => p.id === proposalId) : undefined;
            const linkedDoc = linkedProposal ? store.docs.find((d) => d.id === linkedProposal.doc_id) : undefined;

            const aiSummary = readAiSummary(app);
            const isSummarizing = Boolean(store.summarizingApprovalIds[app.id]);
            const recInfo = aiSummary ? recommendationBadge(aiSummary.recommendation, t) : null;
            const isContinued = payload.resolution_action === "continue_with_supplement";
            const turboReviewed = isTurboReviewer(app.decided_by);
            const turboReviewerLabel = parseTurboReviewerLabel(app.decided_by);
            const dialogueEscalation = extractDialogueEscalationInfo(app);

            const descTrimmed = app.description?.trim() ?? "";
            const handoffTrimmed = typeof payload.handoff_summary === "string" ? payload.handoff_summary.trim() : "";
            const diffTrimmed = typeof payload.diff_summary === "string" ? payload.diff_summary.trim() : "";
            const primaryText = handoffTrimmed && handoffTrimmed.length >= descTrimmed.length ? handoffTrimmed : descTrimmed;
            const hasDifferentExtra = Boolean(descTrimmed) && Boolean(handoffTrimmed) && descTrimmed !== handoffTrimmed;

            return (
              <div
                key={app.id}
                className={`rounded-2xl border p-4 shadow-2xs ${
                  dialogueEscalation.isDialogueEscalation && app.status === "pending"
                    ? "border-amber-300/90 bg-white ring-1 ring-amber-400/25 dark:border-amber-500/45 dark:bg-zinc-900"
                    : "border-zinc-200/80 bg-white dark:border-zinc-800 dark:bg-zinc-900"
                }`}
              >
                {/* Top Metadata + Title */}
                <div className="mb-3 flex flex-wrap items-start justify-between gap-2">
                  <div className="min-w-0 flex-1">
                    <div className="flex flex-wrap items-center gap-2">
                      {dialogueEscalation.isDialogueEscalation ? (
                        <span className="inline-flex items-center gap-1 rounded-full bg-amber-500/15 px-2 py-0.5 text-[11px] font-semibold text-amber-800 dark:bg-amber-500/20 dark:text-amber-200">
                          <HelpCircle className="h-3 w-3" />
                          {t("反问澄清升级", "Dialogue Clarification")}
                        </span>
                      ) : (
                        <span className={`inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[11px] font-medium ${meta.cls}`}><Icon className="h-3 w-3" /> {t(meta.zh, meta.en)}</span>
                      )}
                      {dialogueEscalation.conversationId && (
                        <span
                          title={dialogueEscalation.conversationId}
                          className="inline-flex items-center gap-1 rounded-full border border-indigo-300/70 bg-indigo-500/10 px-2 py-0.5 font-mono text-[10px] font-medium text-indigo-700 dark:border-indigo-500/40 dark:text-indigo-300"
                        >
                          <Link2 className="h-2.5 w-2.5" />
                          {t("同窗", "1-Win")} #{dialogueEscalation.conversationId.slice(0, 8)}
                        </span>
                      )}
                      {dialogueEscalation.clarificationRound !== null && (
                        <span className="rounded-full bg-sky-500/10 px-2 py-0.5 text-[10px] font-medium text-sky-700 dark:text-sky-300">
                          {t(`第 ${dialogueEscalation.clarificationRound} 轮`, `Round ${dialogueEscalation.clarificationRound}`)}
                        </span>
                      )}
                      {app.status !== "pending" && (
                        <span className={`rounded-full px-2 py-0.5 text-[10px] font-medium ${ app.status === "approved" ? "bg-emerald-500/10 text-emerald-600 dark:text-emerald-300" : isContinued ? "bg-indigo-500/10 text-indigo-600 dark:text-indigo-300" : "bg-rose-500/10 text-rose-600 dark:text-rose-300" }`}>
                          {app.status === "approved" ? t("已批准", "Approved") : isContinued ? t("已补充继续推进", "Continued with Feedback") : app.status === "expired" ? t("已过期", "Expired") : t("已拒绝", "Rejected")}
                        </span>
                      )}
                      {turboReviewed && (
                        <span
                          title={app.decided_by ?? undefined}
                          className="inline-flex items-center gap-1 rounded-full border border-amber-400/50 bg-amber-500/12 px-2 py-0.5 text-[10px] font-semibold text-amber-800 dark:border-amber-500/40 dark:bg-amber-500/20 dark:text-amber-200"
                        >
                          <Zap className="h-2.5 w-2.5 shrink-0 fill-current" />
                          <span>
                            {app.status === "approved"
                              ? t("Turbo AI 自动同意", "Turbo AI Auto-Approved")
                              : t("Turbo AI 自动评审", "Turbo AI Reviewed")}
                          </span>
                          {turboReviewerLabel && (
                            <span className="font-mono text-[9px] font-normal opacity-80">
                              {turboReviewerLabel}
                            </span>
                          )}
                        </span>
                      )}
                      <span className="text-[11px] text-zinc-400">{formatRelativeTime(app.created_at)}</span>
                    </div>

                    <h3 className="mt-2 text-sm font-semibold text-zinc-900 dark:text-zinc-100">{app.title}</h3>

                    {(taskTitle || app.agent_id) && (
                      <div className="mt-1 flex flex-wrap items-center gap-1.5 text-[11px] text-zinc-400">
                        {taskTitle && app.task_id && (
                          <div className="inline-flex flex-wrap items-center gap-1">
                            <button
                              type="button"
                              title={t(
                                `跳转到任务板查看「${resolvedTaskTitle?.fullTitle ?? taskTitle}」`,
                                `Open "${resolvedTaskTitle?.fullTitle ?? taskTitle}" in Board`
                              )}
                              onClick={() => store.navigateToTask(app.task_id!, "board")}
                              className="inline-flex items-center gap-1 rounded-md bg-zinc-100 px-1.5 py-0.5 font-medium text-zinc-700 transition hover:bg-indigo-500/12 hover:text-indigo-700 dark:bg-zinc-800 dark:text-zinc-200 dark:hover:bg-indigo-500/20 dark:hover:text-indigo-300"
                            >
                              <GitBranch className="h-3 w-3 shrink-0 text-indigo-500" />
                              <span className="max-w-[260px] truncate">
                                {t("任务：", "Task: ")}
                                {taskTitle}
                              </span>
                            </button>
                          </div>
                        )}
                        {taskTitle && app.agent_id && <span>·</span>}
                        {app.agent_id && <span className="font-mono">{app.agent_id}</span>}
                      </div>
                    )}
                  </div>

                  {app.status === "pending" && !aiSummary && (
                    <button
                      type="button"
                      disabled={isSummarizing}
                      onClick={() => void handleSummarizeOne(app.id)}
                      className="inline-flex shrink-0 items-center gap-1 rounded-lg border border-violet-300/80 bg-violet-500/10 px-2.5 py-1 text-[11px] font-medium text-violet-700 transition hover:bg-violet-500/20 disabled:opacity-50 dark:border-violet-500/40 dark:text-violet-300"
                    >
                      {isSummarizing ? (
                        <Loader2 className="h-3 w-3 animate-spin" />
                      ) : (
                        <Sparkles className="h-3 w-3" />
                      )}
                      {isSummarizing ? t("总结中...", "Summarizing...") : t("AI 总结结论", "Summarize")}
                    </button>
                  )}
                </div>

                {/* Highlighted AI Conclusion Panel */}
                {aiSummary ? (
                  <div className="mb-3 rounded-xl border border-violet-300/70 bg-violet-500/5 p-3 dark:border-violet-500/35 dark:bg-violet-500/10">
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="flex flex-wrap items-center gap-1.5 text-[11px] font-semibold text-violet-800 dark:text-violet-200">
                        <Sparkles className="h-3.5 w-3.5 text-violet-500" /> <span>{t("AI 最终结论摘要", "AI Conclusion Summary")}</span>
                        {recInfo && ( <span className={`rounded-full px-2 py-0.5 text-[10px] font-medium ${recInfo.cls}`}>{recInfo.label}</span> )}
                      </div>

                      <div className="flex items-center gap-1.5 text-[10px] text-zinc-400">
                        {aiSummary.model && (
                          <span className="rounded bg-white/70 px-1.5 py-0.5 font-mono text-zinc-600 dark:bg-zinc-900/70 dark:text-zinc-300">{aiSummary.provider ? `${aiSummary.provider}/` : ""} {aiSummary.model}</span>
                        )}
                        <button type="button" disabled={isSummarizing} onClick={() => void handleSummarizeOne(app.id)} title={t("重新生成总结", "Refresh AI summary")} className="rounded p-1 text-zinc-400 hover:bg-black/5 hover:text-zinc-700 disabled:opacity-40 dark:hover:bg-white/10 dark:hover:text-zinc-200">
                          <RefreshCw className={`h-3 w-3 ${isSummarizing ? "animate-spin" : ""}`} />
                        </button>
                      </div>
                    </div>

                    <p className="mt-1.5 text-xs font-medium leading-relaxed text-zinc-800 dark:text-zinc-100">{aiSummary.conclusion}</p>

                    {aiSummary.highlights.length > 0 && (
                      <ul className="mt-2 space-y-1 text-[11px] text-zinc-600 dark:text-zinc-300">
                        {aiSummary.highlights.map((item, idx) => (
                          <li key={idx} className="flex items-start gap-1.5"><span className="mt-1 h-1 w-1 shrink-0 rounded-full bg-violet-500" /> <span>{item}</span></li>
                        ))}
                      </ul>
                    )}

                    {(aiSummary.verification || aiSummary.recommendation_reason) && (
                      <div className="mt-2 space-y-1 border-t border-violet-200/60 pt-2 text-[11px] text-zinc-600 dark:border-violet-500/20 dark:text-zinc-300">
                        {aiSummary.verification && (
                          <div>
                            <span className="font-medium text-zinc-700 dark:text-zinc-200">{t("验证状态：", "Verification: ")}</span>
                            {aiSummary.verification}
                          </div>
                        )}
                        {aiSummary.recommendation_reason && (
                          <div>
                            <span className="font-medium text-zinc-700 dark:text-zinc-200">{t("建议依据：", "Rationale: ")}</span>
                            {aiSummary.recommendation_reason}
                          </div>
                        )}
                      </div>
                    )}

                    {aiSummary.risks.length > 0 && (
                      <div className="mt-2 flex flex-wrap gap-1.5">{aiSummary.risks.map((risk, idx) => ( <span key={idx} className="inline-flex items-center gap-1 rounded-md bg-amber-500/10 px-2 py-0.5 text-[10px] text-amber-700 dark:text-amber-300"><AlertTriangle className="h-3 w-3 shrink-0" /> {risk}</span> ))}</div>
                    )}
                  </div>
                ) : (
                  primaryText && (<p className="mb-3 line-clamp-2 text-xs leading-relaxed text-zinc-600 dark:text-zinc-400"> {primaryText} </p>)
                )}

                {/* Dialogue Escalation Clarification Card */}
                {dialogueEscalation.isDialogueEscalation && (
                  <div className="mb-3 space-y-2.5 rounded-xl border border-amber-300/80 bg-amber-50/70 p-3 text-xs dark:border-amber-500/35 dark:bg-amber-950/25">
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <span className="inline-flex items-center gap-1.5 font-semibold text-amber-900 dark:text-amber-200">
                        <MessageSquare className="h-3.5 w-3.5 text-amber-600 dark:text-amber-300" />
                        {t("模型反问清单与上下文摘要", "Model Questions & Dialogue Context")}
                      </span>
                      {app.status === "pending" && (dialogueEscalation.suggestedReply || dialogueEscalation.questions.length > 0) && (
                        <div className="flex flex-wrap items-center gap-1.5">
                          {dialogueEscalation.suggestedReply && (
                            <button
                              type="button"
                              onClick={() => {
                                setNotes((prev) => ({ ...prev, [app.id]: dialogueEscalation.suggestedReply! }));
                                inputRefs.current[app.id]?.focus();
                              }}
                              className="inline-flex items-center gap-1 rounded-md border border-indigo-300/80 bg-white px-2 py-0.5 text-[10px] font-medium text-indigo-700 transition hover:bg-indigo-50 dark:border-indigo-500/40 dark:bg-zinc-900 dark:text-indigo-300"
                            >
                              <Sparkles className="h-2.5 w-2.5" />
                              {t("填入建议答复", "Use Suggested Reply")}
                            </button>
                          )}
                          {dialogueEscalation.questions.length > 0 && (
                            <button
                              type="button"
                              onClick={() => {
                                const replyPrefix = t("答复：", "Reply: ");
                                const template = dialogueEscalation.questions
                                  .map((q, idx) => `${idx + 1}. [${q}]\n${replyPrefix}`)
                                  .join("\n");
                                setNotes((prev) => ({ ...prev, [app.id]: prev[app.id]?.trim() ? prev[app.id] : template }));
                                inputRefs.current[app.id]?.focus();
                              }}
                              className="rounded-md border border-amber-400/60 bg-white/85 px-2 py-0.5 text-[10px] font-medium text-amber-800 transition hover:bg-white dark:border-amber-500/40 dark:bg-zinc-900 dark:text-amber-200"
                            >
                              {t("插入逐项答复模板", "Insert Reply Template")}
                            </button>
                          )}
                        </div>
                      )}
                    </div>

                    {dialogueEscalation.contextSummary && (
                      <div className="rounded-lg bg-white/80 px-2.5 py-2 text-[11px] leading-relaxed text-zinc-700 dark:bg-zinc-900/75 dark:text-zinc-200">
                        <span className="font-semibold text-zinc-800 dark:text-zinc-100">{t("上下文摘要：", "Context: ")}</span>
                        {dialogueEscalation.contextSummary}
                      </div>
                    )}

                    {dialogueEscalation.reason && (
                      <p className="text-[11px] text-amber-900/90 dark:text-amber-200/90">
                        <span className="font-semibold">{t("升级原因：", "Escalation Reason: ")}</span>
                        {dialogueEscalation.reason}
                      </p>
                    )}

                    {dialogueEscalation.questions.length > 0 && (
                      <div className="space-y-1.5">
                        <div className="text-[11px] font-semibold text-amber-900 dark:text-amber-200">
                          {t(`模型反问 (${dialogueEscalation.questions.length})`, `Model Questions (${dialogueEscalation.questions.length})`)}
                        </div>
                        <ol className="space-y-1.5">
                          {dialogueEscalation.questions.map((q, idx) => (
                            <li
                              key={idx}
                              className="flex items-start gap-2 rounded-lg border border-amber-200/80 bg-white/90 px-2.5 py-1.5 text-[11px] leading-relaxed text-zinc-800 dark:border-amber-500/25 dark:bg-zinc-900/80 dark:text-zinc-100"
                            >
                              <span className="mt-0.5 inline-flex h-4 w-4 shrink-0 items-center justify-center rounded-full bg-amber-500/15 font-mono text-[10px] font-semibold text-amber-800 dark:text-amber-200">
                                {idx + 1}
                              </span>
                              <span className="min-w-0 flex-1">{q}</span>
                            </li>
                          ))}
                        </ol>
                      </div>
                    )}
                  </div>
                )}

                {/* Specific Previews */}
                {app.kind === "file_conflict_override" && (
                  <div className="mb-3 space-y-2 rounded-xl border border-rose-400/35 bg-rose-500/5 p-3 text-xs">
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <span className="font-semibold text-rose-700 dark:text-rose-300">{t("Git Worktree 双方冲突详情", "Git Worktree Conflict Parties")}</span>
                      {typeof payload.conflict_channel_id === "string" && payload.conflict_channel_id && (
                        <button
                          type="button"
                          onClick={() => store.openDiscussionChannel(String(payload.conflict_channel_id))}
                          className="inline-flex items-center gap-1 rounded-lg border border-rose-300/60 bg-white px-2 py-1 text-[11px] font-medium text-rose-700 hover:bg-rose-500/10 dark:border-rose-500/30 dark:bg-zinc-900 dark:text-rose-300"
                        >
                          <MessageSquare className="h-3 w-3" />
                          {t("查看协同频道", "Open Conflict Channel")}
                        </button>
                      )}
                    </div>
                    <div className="flex flex-wrap items-center gap-2 text-[11px] text-zinc-600 dark:text-zinc-300">
                      <span>
                        {t("合入方：", "Incoming: ")}
                        <span className="font-mono">{typeof payload.incoming_agent_id === "string" ? payload.incoming_agent_id : app.agent_id ?? app.task_id ?? "-"}</span>
                      </span>
                      <span>·</span>
                      <span>
                        {t("对手方：", "Counterparty: ")}
                        <span className="font-mono">{typeof payload.counterparty_agent_id === "string" ? payload.counterparty_agent_id : typeof payload.counterparty_task_id === "string" ? payload.counterparty_task_id : t("外部提交", "External")}</span>
                      </span>
                    </div>
                    {Array.isArray(payload.conflicted_files) && payload.conflicted_files.length > 0 && (
                      <div className="flex flex-wrap gap-1.5">{payload.conflicted_files.map((f, idx) => ( <span key={idx} className="rounded bg-amber-500/10 px-1.5 py-0.5 font-mono text-[10px] text-amber-700 dark:text-amber-300">{String(f)}</span> ))}</div>
                    )}
                  </div>
                )}

                {app.kind === "command_execution" && (
                  <div className="mb-3 rounded-xl border border-zinc-200/80 bg-zinc-950 p-3 font-mono text-[11px] text-zinc-200 dark:border-zinc-800">
                    {Boolean(payload.cwd) && ( <div className="mb-1 text-zinc-500">{String(payload.cwd)}</div> )}
                    <div className="text-emerald-300">${" "} {Array.isArray(payload.command) ? payload.command.join(" ") : String(payload.command ?? payload.cmd ?? JSON.stringify(payload))}</div>
                  </div>
                )}

                {app.kind === "context_patch" && linkedProposal && (
                  <details open={!aiSummary} className="mb-3">
                    <summary className="cursor-pointer text-[11px] text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200">
                      {t("查看上下文文档变更对比 (Diff)", "View Context Patch Diff")}
                    </summary>
                    <div className="mt-2"><DiffViewer before={linkedDoc?.content ?? ""} after={linkedProposal.proposed_content} beforeLabel={t( `当前 v${linkedDoc?.version ?? linkedProposal.base_version}`, `Current v${linkedDoc?.version ?? linkedProposal.base_version}` )} afterLabel={t("提案内容", "Proposed")} /></div>
                  </details>
                )}

                {/* Collapsible Original Deliverable / Diff / JSON */}
                {(primaryText || diffTrimmed || Object.keys(payload).length > 0) &&
                  app.kind !== "command_execution" && (
                    <details className="mb-3 rounded-xl border border-zinc-200/70 bg-zinc-50/70 px-3 py-2 text-[11px] dark:border-zinc-800 dark:bg-zinc-950/60">
                      <summary className="cursor-pointer font-medium text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200">
                        {t(
                          "查看原始交付内容 / Diff / JSON 详情",
                          "View Original Deliverable / Diff / JSON Details"
                        )}
                      </summary>
                      <div className="mt-2 space-y-2">
                        {primaryText && ( <p className="whitespace-pre-wrap break-words leading-relaxed text-zinc-700 dark:text-zinc-300">{primaryText}</p> )}
                        {hasDifferentExtra && ( <p className="whitespace-pre-wrap break-words border-t border-zinc-200/70 pt-2 text-zinc-500 dark:border-zinc-800 dark:text-zinc-400">{descTrimmed}</p> )}
                        {diffTrimmed && (
                          <pre className="overflow-x-auto rounded-lg bg-zinc-900 p-2.5 font-mono text-[11px] text-emerald-300">
                            {diffTrimmed}
                          </pre>
                        )}
                        {Object.keys(payload).length > 0 && (
                          <pre className="overflow-x-auto rounded-lg bg-zinc-100 p-2 font-mono text-[10px] text-zinc-600 dark:bg-zinc-900 dark:text-zinc-400">
                            {JSON.stringify(payload, null, 2)}
                          </pre>
                        )}
                      </div>
                    </details>
                  )}

                {/* Decision Footer */}
                {app.status === "pending" ? (
                  <div className="space-y-2 border-t border-zinc-100 pt-3 dark:border-zinc-800/80">
                    <textarea
                      ref={(el) => { inputRefs.current[app.id] = el; }}
                      rows={2}
                      value={notes[app.id] ?? ""}
                      onChange={(e) =>
                        setNotes((prev) => ({ ...prev, [app.id]: e.target.value }))
                      }
                      onKeyDown={(e) => {
                        if ((e.metaKey || e.ctrlKey) && e.key === "Enter" && !e.nativeEvent.isComposing) {
                          if (busyId === app.id || batchApproving) return;
                          e.preventDefault();
                          const defaultAction =
                            dialogueEscalation.isDialogueEscalation && (notes[app.id]?.trim().length ?? 0) > 0
                              ? "continue"
                              : e.shiftKey
                              ? "continue"
                              : "approved";
                          void handleResolve(app, defaultAction);
                        }
                      }}
                      placeholder={
                        dialogueEscalation.isDialogueEscalation
                          ? t(
                              "输入对以上模型反问的澄清答复，点击「补充并继续同窗执行」将增量送回同一对话窗口...",
                              "Enter your clarification reply to resume execution in the same conversation window..."
                            )
                          : t(
                              "输入审批备注；若需继续修改，在此填写补充要求并点击「补充内容继续推进」...",
                              "Optional note, or enter supplemental instructions to continue..."
                            )
                      }
                      className="w-full rounded-lg border border-zinc-200 bg-white px-3 py-1.5 text-xs outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100"
                    />
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <span className="text-[10px] text-zinc-400">
                        {dialogueEscalation.isDialogueEscalation
                          ? t("填写答复后按 Ctrl/⌘+Enter 补充并继续同窗执行", "Press Ctrl/⌘+Enter after replying to resume in the same window")
                          : t("Ctrl/⌘+Enter 快捷批准 · Ctrl/⌘+Shift+Enter 补充推进", "Ctrl/⌘+Enter approve · Ctrl/⌘+Shift+Enter continue")}
                      </span>
                      <div className="flex flex-wrap items-center justify-end gap-2">
                        <button
                          type="button"
                          disabled={busyId === app.id || batchApproving}
                          onClick={() => void handleResolve(app, "rejected")}
                          className="inline-flex items-center gap-1 rounded-lg border border-zinc-200 px-3 py-1.5 text-xs font-medium text-zinc-600 transition hover:border-rose-500/40 hover:bg-rose-500/10 hover:text-rose-600 disabled:opacity-50 dark:border-zinc-800 dark:text-zinc-300"
                        >
                          <X className="h-3.5 w-3.5" />
                          {t("拒绝", "Reject")}
                        </button>
                        <button
                          type="button"
                          disabled={busyId === app.id || batchApproving}
                          onClick={() => void handleResolve(app, "continue")}
                          className={
                            dialogueEscalation.isDialogueEscalation
                              ? "inline-flex items-center gap-1.5 rounded-lg bg-indigo-600 px-3.5 py-1.5 text-xs font-medium text-white shadow-xs transition hover:bg-indigo-500 disabled:opacity-50"
                              : "inline-flex items-center gap-1 rounded-lg border border-indigo-300 bg-indigo-500/10 px-3 py-1.5 text-xs font-medium text-indigo-700 transition hover:bg-indigo-500/20 disabled:opacity-50 dark:border-indigo-500/40 dark:text-indigo-300"
                          }
                        >
                          {busyId === app.id ? (
                            <Loader2 className="h-3.5 w-3.5 animate-spin" />
                          ) : (
                            <Send className="h-3.5 w-3.5" />
                          )}
                          {dialogueEscalation.isDialogueEscalation
                            ? t("补充并继续同窗执行", "Reply & Continue in Same Window")
                            : t("补充内容继续推进", "Supplement & Continue")}
                        </button>
                        <button
                          type="button"
                          disabled={busyId === app.id || batchApproving}
                          onClick={() => void handleResolve(app, "approved")}
                          className={
                            dialogueEscalation.isDialogueEscalation
                              ? "inline-flex items-center gap-1 rounded-lg border border-emerald-300 bg-emerald-500/10 px-3 py-1.5 text-xs font-medium text-emerald-700 transition hover:bg-emerald-500/20 disabled:opacity-50 dark:border-emerald-500/40 dark:text-emerald-300"
                              : "inline-flex items-center gap-1 rounded-lg bg-emerald-600 px-3.5 py-1.5 text-xs font-medium text-white transition hover:bg-emerald-500 disabled:opacity-50"
                          }
                        >
                          <Check className="h-3.5 w-3.5" />
                          {t("批准", "Approve")}
                        </button>
                      </div>
                    </div>
                  </div>
                ) : (
                  app.decision_note && (
                    <div className="border-t border-zinc-100 pt-2.5 text-xs text-zinc-500 dark:border-zinc-800/80 dark:text-zinc-400">{isContinued ? t("补充指令：", "Supplement: ") : t("备注：", "Note: ")} {app.decision_note}</div>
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
