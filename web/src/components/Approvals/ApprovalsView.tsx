import { useEffect, useMemo, useRef, useState } from "react";
import { AlertTriangle, AlertTriangle as ShieldAlert, Check, CheckCircle2, CheckCircle2 as CheckCheck, GitBranch, GitMerge as FileDiff, GitPullRequest, HelpCircle, Link2, Loader2, MessageSquare, RefreshCw, Send, ShieldCheck, Sparkles, Terminal, X, Zap } from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { AgentProvider, ApprovalAiSummary, ApprovalKind, ApprovalRequest, RunMode } from "../../types";
import { buildTaskMap, formatRelativeTime } from "../../utils/format";
import { getAntigravityDefaultModel, mergeProviderPresets, normalizeModelOptions } from "../../utils/modelPresets";
import { extractDialogueEscalationInfo, isTurboReviewer, normalizeRunMode, parseTurboReviewerLabel } from "../../utils/runMode";
import { resolveReadableTaskTitle } from "../../utils/taskTitle";
import { DiffViewer } from "../shared/DiffViewer";
import { EmptyState } from "../shared/ui";

interface ApprovalsViewProps { store: LokiroStore; }
type TFunc = (zh: string, en: string) => string;
type ApprovalKindFilter = "all" | "dialogue_clarification" | "task_completion" | "command_execution" | "context_patch" | "file_conflict_override";

const KIND_STYLE: Record<ApprovalKind, { zh: string; en: string; cls: string; Icon: typeof Terminal }> = {
  command_execution: { zh: "命令审批", en: "Command", cls: "bg-amber-500/10 text-amber-700 dark:text-amber-300", Icon: Terminal },
  context_patch: { zh: "上下文提案", en: "Context Patch", cls: "bg-violet-500/10 text-violet-700 dark:text-violet-300", Icon: GitPullRequest },
  task_completion: { zh: "完成验收", en: "Completion", cls: "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300", Icon: FileDiff },
  task_execution: { zh: "启动闸门", en: "Start Gate", cls: "bg-sky-500/10 text-sky-700 dark:text-sky-300", Icon: ShieldAlert },
  file_conflict_override: { zh: "冲突覆盖", en: "Conflict Override", cls: "bg-rose-500/10 text-rose-700 dark:text-rose-300", Icon: ShieldAlert },
  custom: { zh: "人工介入", en: "Escalation", cls: "bg-zinc-100 text-zinc-700 dark:bg-zinc-800 dark:text-zinc-300", Icon: ShieldAlert },
};
const KIND_FILTERS: ApprovalKindFilter[] = ["all", "dialogue_clarification", "task_completion", "command_execution", "context_patch", "file_conflict_override"];

function readAiSummary(app: ApprovalRequest): ApprovalAiSummary | null {
  const c = app.payload?.ai_summary as Partial<ApprovalAiSummary> | undefined;
  if (!c || typeof c !== "object" || typeof c.conclusion !== "string" || !c.conclusion) return null;
  const s = (v: unknown, fb = "") => (typeof v === "string" ? v : fb);
  return {
    conclusion: c.conclusion, highlights: Array.isArray(c.highlights) ? c.highlights : [], verification: s(c.verification), risks: Array.isArray(c.risks) ? c.risks : [],
    recommendation: s(c.recommendation, "approve"), recommendation_reason: s(c.recommendation_reason), provider: s(c.provider), model: s(c.model), generated_at: s(c.generated_at),
  };
}

function AiSummaryPanel({ summary, isSummarizing, onRefresh, t }: { summary: ApprovalAiSummary; isSummarizing: boolean; onRefresh: () => void; t: TFunc }) {
  const rec = summary.recommendation === "approve" ? { label: t("建议批准", "Recommend Approve"), cls: "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300" }
    : summary.recommendation === "reject" ? { label: t("建议拒绝", "Recommend Reject"), cls: "bg-rose-500/10 text-rose-700 dark:text-rose-300" }
    : { label: t("建议补充推进", "Recommend Revise"), cls: "bg-amber-500/10 text-amber-700 dark:text-amber-300" };
  return (
    <div className="mb-3 rounded-xl border border-violet-300 bg-violet-500/10 p-3 dark:border-violet-500/30 dark:bg-violet-500/10">
      <div className="lk-row-between">
        <div className="lk-row flex-wrap gap-1.5 text-[11px] font-semibold text-violet-800 dark:text-violet-200">
          <Sparkles className="h-3.5 w-3.5 text-violet-500" /><span>{t("AI 最终结论摘要", "AI Conclusion Summary")}</span>
          <span className={`lk-badge ${rec.cls}`}>{rec.label}</span>
        </div>
        <div className="lk-row gap-1.5 text-[10px] text-zinc-400">
          {summary.model && <span className="lk-pill border-transparent bg-white/90 font-mono dark:bg-zinc-900">{summary.provider ? `${summary.provider}/` : ""}{summary.model}</span>}
          <button type="button" disabled={isSummarizing} onClick={onRefresh} title={t("重新生成总结", "Refresh AI summary")} className="lk-icon-btn h-5 w-5"><RefreshCw className={`h-3 w-3 ${isSummarizing ? "animate-spin" : ""}`} /></button>
        </div>
      </div>
      <p className="mt-1.5 text-xs font-medium leading-relaxed text-zinc-800 dark:text-zinc-100">{summary.conclusion}</p>
      {summary.highlights.length > 0 && (
        <ul className="mt-2 space-y-1 text-[11px] lk-tx">
          {summary.highlights.map((item, idx) => <li key={idx} className="flex items-start gap-1.5"><span className="mt-1 h-1 w-1 shrink-0 rounded-full bg-violet-500" /><span>{item}</span></li>)}
        </ul>
      )}
      {(summary.verification || summary.recommendation_reason) && (
        <div className="mt-2 space-y-1 border-t border-violet-200 pt-2 text-[11px] text-zinc-600 dark:border-violet-500/30 dark:text-zinc-300">
          {summary.verification && <div><span className="font-medium lk-tx">{t("验证状态：", "Verification: ")}</span>{summary.verification}</div>}
          {summary.recommendation_reason && <div><span className="font-medium lk-tx">{t("建议依据：", "Rationale: ")}</span>{summary.recommendation_reason}</div>}
        </div>
      )}
      {summary.risks.length > 0 && (
        <div className="mt-2 flex flex-wrap gap-1.5">{summary.risks.map((risk, idx) => <span key={idx} className="lk-pill border-transparent bg-amber-500/10 text-amber-700 dark:text-amber-300"><AlertTriangle className="lk-ico-xs" />{risk}</span>)}</div>
      )}
    </div>
  );
}

export function ApprovalsView({ store }: ApprovalsViewProps) {
  const { t } = useI18n();
  const presets = useMemo(
    () => mergeProviderPresets(store.connectors?.provider_presets),
    [store.connectors?.provider_presets]
  );
  const defaultSummaryModelKey = useMemo(() => {
    const defModel = getAntigravityDefaultModel(presets);
    return defModel ? `antigravity:${defModel}` : "auto";
  }, [presets]);
  const [ui, setUi] = useState(() => {
    const defModel = getAntigravityDefaultModel(store.connectors?.provider_presets);
    return {
      filter: "pending" as "pending" | "all",
      kind: "all" as ApprovalKindFilter,
      busyId: null as string | null,
      confirmBatch: false,
      batching: false,
      switchingMode: false,
      modelKey: defModel ? `antigravity:${defModel}` : "auto",
      modelTouched: false,
    };
  });
  const [notes, setNotes] = useState<Record<string, string>>({});
  const inputRefs = useRef<Record<string, HTMLTextAreaElement | null>>({});
  const patchUi = (p: Partial<typeof ui>) => setUi((prev) => ({ ...prev, ...p }));

  useEffect(() => {
    if (store.backendMode !== "live") return;
    void store.refreshAntigravityModels({ silent: true });
  }, [store.backendMode, store.refreshAntigravityModels]);

  useEffect(() => {
    if (!ui.modelTouched && ui.modelKey !== defaultSummaryModelKey) {
      patchUi({ modelKey: defaultSummaryModelKey });
    }
  }, [defaultSummaryModelKey, ui.modelKey, ui.modelTouched]);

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
        const optDisplay = opt.label && opt.label !== opt.id ? `${opt.label} — ${opt.id}` : opt.id;
        out.push({ key, label: `${prefix} · ${optDisplay}`, provider: preset.provider, model: opt.id });
      }
    }
    return out;
  }, [presets, t]);

  const activeModel = useMemo(() => modelChoices.find((c) => c.key === ui.modelKey) ?? modelChoices[0], [modelChoices, ui.modelKey]);
  const taskMap = useMemo(() => buildTaskMap(store.tasks), [store.tasks]);
  const statusFiltered = useMemo(() => store.approvals.filter((a) => ui.filter === "all" || a.status === "pending"), [ui.filter, store.approvals]);
  const items = useMemo(
    () =>
      ui.kind === "all"
        ? statusFiltered
        : ui.kind === "dialogue_clarification"
        ? statusFiltered.filter((a) => extractDialogueEscalationInfo(a).isDialogueEscalation)
        : statusFiltered.filter((a) => a.kind === ui.kind),
    [ui.kind, statusFiltered]
  );
  const pendingCompletions = useMemo(
    () =>
      items.filter(
        (a) =>
          a.status === "pending" &&
          a.kind === "task_completion" &&
          !extractDialogueEscalationInfo(a).isDialogueEscalation
      ),
    [items]
  );

  const controllableRun = useMemo(() => {
    const active = (st: string) => st === "running" || st === "waiting_approval" || st === "paused";
    return store.activeRun && active(store.activeRun.status) ? store.activeRun : (store.runs.find((r) => active(r.status)) ?? null);
  }, [store.activeRun, store.runs]);
  const activeRunMode: RunMode = normalizeRunMode(controllableRun?.run_mode ?? store.activeWorkspace?.default_run_mode);

  useEffect(() => { if (pendingCompletions.length < 2 && ui.confirmBatch) patchUi({ confirmBatch: false }); }, [ui.confirmBatch, pendingCompletions.length]);

  const handleToggleRunMode = async (next: RunMode) => {
    if (!controllableRun || ui.switchingMode) return;
    patchUi({ switchingMode: true });
    try { await store.updateRunMode(controllableRun.id, next); }
    catch (err) { store.notify("error", err instanceof Error ? err.message : t("切换运行模式失败", "Failed to switch run mode")); }
    finally { patchUi({ switchingMode: false }); }
  };

  const handleBatchApprove = async () => {
    if (ui.batching || pendingCompletions.length < 2) return;
    patchUi({ batching: true });
    let ok = 0; let fail = 0;
    try {
      for (const app of pendingCompletions) {
        const note = notes[app.id]?.trim() || undefined;
        try { await store.resolveApproval(app.id, { decision: "approved", decided_by: "human_director", decision_note: note, human_note: note }); ok += 1; }
        catch { fail += 1; }
      }
      store.notify(fail === 0 ? "success" : "info", fail === 0 ? t(`已批量批准 ${ok} 项待验收任务。`, `Batch approved ${ok} completion approval(s).`) : t(`批量批准完成：成功 ${ok} 项，失败 ${fail} 项。`, `Batch approve finished: ${ok} succeeded, ${fail} failed.`));
    } finally { patchUi({ batching: false, confirmBatch: false }); }
  };

  const handleResolve = async (approval: ApprovalRequest, decision: "approved" | "rejected" | "continue") => {
    const note = notes[approval.id]?.trim() || "";
    if (decision === "continue" && !note) {
      store.notify("info", t("请先在下方输入框补充要求或修改意见，再点击继续推进。", "Please enter supplemental instructions before continuing."));
      inputRefs.current[approval.id]?.focus();
      return;
    }
    patchUi({ busyId: approval.id });
    try {
      await store.resolveApproval(approval.id, {
        decision, decided_by: "human_director", decision_note: note || undefined, human_note: note || undefined,
        supplement: decision === "continue" ? note : undefined, auto_redispatch: decision === "continue" ? true : undefined,
      });
    } catch (err) { store.notify("error", err instanceof Error ? err.message : t("审批操作失败", "Failed to resolve approval")); }
    finally { patchUi({ busyId: null }); }
  };

  const handleSummarize = async (approvalId?: string) => {
    const opts = { provider: activeModel?.provider ?? null, model: activeModel?.model ?? null };
    try {
      if (approvalId) { await store.summarizeApproval(approvalId, opts); store.notify("success", t("已生成 AI 结论摘要。", "AI conclusion ready.")); }
      else await store.summarizePendingApprovals(opts);
    } catch (err) {
      store.notify("error", err instanceof Error ? err.message : approvalId ? t("AI 总结失败", "Failed to summarize approval") : t("批量 AI 总结失败", "Failed to summarize pending approvals"));
    }
  };

  const isTurbo = activeRunMode === "turbo";

  return (
    <div className="flex h-full flex-col overflow-hidden bg-zinc-50 dark:bg-zinc-950">
      <div className="lk-toolbar">
        <div className="lk-row">
          <h2 className="lk-heading">{t("审批队列", "Approvals")}</h2>
          {store.pendingApprovalsCount > 0 && <span className="lk-badge bg-indigo-500/10 text-[11px] text-indigo-600 dark:text-indigo-300">{t(`${store.pendingApprovalsCount} 待处理`, `${store.pendingApprovalsCount} pending`)}</span>}
        </div>
        <div className="lk-row flex-wrap">
          {store.pendingApprovalsCount > 0 && (
            <div className="lk-row gap-1.5">
              <select
                value={activeModel?.key ?? "auto"}
                onFocus={() => { if (store.backendMode === "live") void store.refreshAntigravityModels({ silent: true }); }}
                onChange={(e) => patchUi({ modelKey: e.target.value, modelTouched: true })}
                title={t("选择总结模型", "Select model for AI summary")}
                className="lk-input max-w-[180px] py-1 text-[11px]"
              >
                {modelChoices.map((opt) => <option key={opt.key} value={opt.key}>{opt.label}</option>)}
              </select>
              <button
                type="button"
                disabled={store.antigravityModelsRefreshing}
                onClick={() => void store.refreshAntigravityModels({ force: true })}
                title={t("刷新 Antigravity 可用模型列表", "Refresh live Antigravity models")}
                aria-label={t("刷新 Antigravity 可用模型列表", "Refresh live Antigravity models")}
                className="lk-btn-secondary p-1"
              >
                <RefreshCw className={`h-3 w-3 ${store.antigravityModelsRefreshing ? "animate-spin" : ""}`} />
              </button>
              <button type="button" disabled={store.summarizingAllApprovals} onClick={() => void handleSummarize()} className="lk-btn-primary bg-violet-600 px-2.5 py-1 text-[11px] hover:bg-violet-500">
                {store.summarizingAllApprovals ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : <Sparkles className="h-3.5 w-3.5" />}
                {store.summarizingAllApprovals ? t("总结中...", "Summarizing...") : t("AI 总结待审批", "AI Summarize Pending")}
              </button>
            </div>
          )}
          <div className="inline-flex rounded-lg bg-zinc-100 p-0.5 text-xs dark:bg-zinc-900">
            {([["pending", t(`待处理 (${store.pendingApprovalsCount})`, `Pending (${store.pendingApprovalsCount})`)], ["all", t(`全部 (${store.approvals.length})`, `All (${store.approvals.length})`)]] as const).map(([id, label]) => (
              <button key={id} type="button" onClick={() => patchUi({ filter: id })} className={`rounded-md px-2.5 py-1 font-medium transition ${ui.filter === id ? "bg-white text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-zinc-100" : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400"}`}>{label}</button>
            ))}
          </div>
        </div>
      </div>

      {controllableRun && (isTurbo || store.pendingApprovalsCount > 0) && (
        <div className={`lk-row-between border-b px-5 py-2 text-xs ${isTurbo ? "border-amber-500/30 bg-amber-500/10 text-amber-950 dark:border-amber-500/30 dark:bg-amber-500/10 dark:text-amber-100" : "border-indigo-200 bg-indigo-50 text-indigo-950 dark:border-indigo-500/30 dark:bg-indigo-500/10 dark:text-indigo-100"}`}>
          <div className="lk-row">
            {isTurbo ? <Zap className="lk-ico fill-current text-amber-500" /> : <ShieldCheck className="lk-ico text-indigo-500" />}
            <span>
              {isTurbo ? <><span className="font-semibold">{t("Turbo 自动评审合并模式运行中", "Turbo Auto-Review & Merge Active")}</span>{" · "}{t("模型将自动审查待审批项、同意通过并整体合并子分支（遇到拒绝或高风险项会保留在此等待您处理）。", "AI automatically reviews, approves, and merges branches (rejected or risky items remain here for manual review).")}</>
                : t("当前为默认人工评审模式，可逐项确认，或一键切换为 Turbo 由模型自动评审并整体合并。", "Running in Default manual-review mode. Review below or switch to Turbo for AI auto-review and branch merge.")}
            </span>
          </div>
          <button type="button" disabled={ui.switchingMode} onClick={() => void handleToggleRunMode(isTurbo ? "default" : "turbo")} className={isTurbo ? "lk-btn-secondary shrink-0 border-amber-500/30 px-2.5 py-1 text-[11px] text-amber-900 dark:border-amber-500/30 dark:text-amber-200" : "lk-btn-primary shrink-0 bg-amber-500 px-2.5 py-1 text-[11px] font-semibold hover:bg-amber-400 dark:text-zinc-950"}>
            {ui.switchingMode ? <Loader2 className="h-3 w-3 animate-spin" /> : isTurbo ? <ShieldCheck className="h-3 w-3" /> : <Zap className="h-3 w-3 fill-current" />}
            {isTurbo ? t("切回默认模式", "Switch to Default") : t("切换为 Turbo 自动评审并合并", "Switch to Turbo Auto-Review & Merge")}
          </button>
        </div>
      )}

      <div className="lk-row-between border-b border-zinc-200 bg-white/90 px-5 py-2 dark:border-zinc-800 dark:bg-zinc-950">
        <div className="lk-row flex-wrap gap-1">
          {KIND_FILTERS.map((id) => {
            const count =
              id === "all"
                ? statusFiltered.length
                : id === "dialogue_clarification"
                ? statusFiltered.filter((a) => extractDialogueEscalationInfo(a).isDialogueEscalation).length
                : statusFiltered.filter((a) => a.kind === id).length;
            const active = ui.kind === id;
            const label =
              id === "all"
                ? t("全部类型", "All Kinds")
                : id === "dialogue_clarification"
                ? t("反问澄清", "Clarification")
                : t(KIND_STYLE[id].zh, KIND_STYLE[id].en);
            return (
              <button key={id} type="button" onClick={() => patchUi({ kind: id })} className={`lk-badge cursor-pointer px-2.5 py-1 text-[11px] transition ${active ? "bg-zinc-900 text-white dark:bg-zinc-100 dark:text-zinc-950" : "bg-zinc-100 text-zinc-600 hover:bg-zinc-200 dark:bg-zinc-900 dark:text-zinc-400 dark:hover:bg-zinc-800"}`}>
                <span>{label}</span>
                <span className={`lk-mono-2xs ${active ? "opacity-80" : "opacity-65"}`}>{count}</span>
              </button>
            );
          })}
        </div>

        {pendingCompletions.length >= 2 && (
          <div className="lk-row gap-1.5">
            {ui.confirmBatch ? (
              <>
                <span className="text-[11px] font-medium text-emerald-700 dark:text-emerald-300">{t(`确认一次批准 ${pendingCompletions.length} 项待验收？`, `Approve all ${pendingCompletions.length} pending completions?`)}</span>
                <button type="button" disabled={ui.batching} onClick={() => void handleBatchApprove()} className="lk-btn-primary bg-emerald-600 px-2.5 py-1 text-[11px] hover:bg-emerald-500">
                  {ui.batching ? <Loader2 className="h-3 w-3 animate-spin" /> : <CheckCheck className="h-3.5 w-3.5" />}{ui.batching ? t("批准中...", "Approving...") : t("确认批量批准", "Confirm Batch Approve")}
                </button>
                <button type="button" disabled={ui.batching} onClick={() => patchUi({ confirmBatch: false })} className="lk-btn-ghost px-2 py-1 text-[11px]">{t("取消", "Cancel")}</button>
              </>
            ) : (
              <button type="button" onClick={() => patchUi({ confirmBatch: true })} className="lk-btn-secondary border-emerald-300 bg-emerald-500/10 px-2.5 py-1 text-[11px] text-emerald-700 hover:bg-emerald-500/20 dark:border-emerald-500/30 dark:text-emerald-300">
                <CheckCheck className="h-3.5 w-3.5" />{t(`批量批准 (${pendingCompletions.length})`, `Batch Approve (${pendingCompletions.length})`)}
              </button>
            )}
          </div>
        )}
      </div>

      <div className="flex-1 overflow-y-auto p-5">
        <div className="mx-auto max-w-3xl space-y-3">
          {items.length === 0 && (
            <EmptyState className="bg-white py-14 dark:bg-zinc-900" icon={<CheckCircle2 className="h-7 w-7 text-emerald-500" />} title={ui.filter === "pending" ? t("已全部处理完毕", "All caught up") : t("暂无审批记录", "No approval history yet")} description={t("智能体需要您确认的命令、交付或文档变更会实时出现在这里。", "Agent requests needing your review will appear here automatically.")} />
          )}

          {items.map((app) => {
            const meta = KIND_STYLE[app.kind] ?? KIND_STYLE.custom;
            const Icon = meta.Icon;
            const linkedTask = app.task_id ? taskMap.get(app.task_id) : undefined;
            const resolvedTitle = linkedTask ? resolveReadableTaskTitle(linkedTask) : null;
            const taskTitle = app.task_id ? (resolvedTitle?.displayTitle ?? app.task_id) : null;
            const payload = app.payload ?? {};
            const linkedProposal = typeof payload.proposal_id === "string" ? store.proposals.find((p) => p.id === payload.proposal_id) : undefined;
            const linkedDoc = linkedProposal ? store.docs.find((d) => d.id === linkedProposal.doc_id) : undefined;
            const aiSummary = readAiSummary(app);
            const isSummarizing = Boolean(store.summarizingApprovalIds[app.id]);
            const isContinued = payload.resolution_action === "continue_with_supplement";
            const turboLabel = parseTurboReviewerLabel(app.decided_by);
            const dialogueEscalation = extractDialogueEscalationInfo(app);
            const descTrimmed = app.description?.trim() ?? "";
            const handoffTrimmed = typeof payload.handoff_summary === "string" ? payload.handoff_summary.trim() : "";
            const diffTrimmed = typeof payload.diff_summary === "string" ? payload.diff_summary.trim() : "";
            const primaryText = handoffTrimmed && handoffTrimmed.length >= descTrimmed.length ? handoffTrimmed : descTrimmed;
            const busy = ui.busyId === app.id || ui.batching;

            return (
              <div key={app.id} className={`lk-card ${dialogueEscalation.isDialogueEscalation && app.status === "pending" ? "border-amber-300/90 ring-1 ring-amber-400/25 dark:border-amber-500/45" : ""}`}>
                <div className="lk-row-between mb-3 items-start">
                  <div className="min-w-0 flex-1">
                    <div className="lk-row flex-wrap">
                      {dialogueEscalation.isDialogueEscalation ? (
                        <span className="lk-badge bg-amber-500/15 text-[11px] font-semibold text-amber-800 dark:bg-amber-500/20 dark:text-amber-200">
                          <HelpCircle className="h-3 w-3" />{t("反问澄清升级", "Dialogue Clarification")}
                        </span>
                      ) : (
                        <span className={`lk-badge text-[11px] ${meta.cls}`}><Icon className="h-3 w-3" />{t(meta.zh, meta.en)}</span>
                      )}
                      {dialogueEscalation.conversationId && (
                        <span title={dialogueEscalation.conversationId} className="lk-badge border-indigo-300/70 bg-indigo-500/10 font-mono text-[10px] text-indigo-700 dark:border-indigo-500/40 dark:text-indigo-300">
                          <Link2 className="h-2.5 w-2.5" />{t("同窗", "1-Win")} #{dialogueEscalation.conversationId.slice(0, 8)}
                        </span>
                      )}
                      {dialogueEscalation.clarificationRound !== null && (
                        <span className="lk-badge bg-sky-500/10 text-[10px] text-sky-700 dark:text-sky-300">
                          {t(`第 ${dialogueEscalation.clarificationRound} 轮`, `Round ${dialogueEscalation.clarificationRound}`)}
                        </span>
                      )}
                      {app.status !== "pending" && (
                        <span className={`lk-badge ${app.status === "approved" ? "bg-emerald-500/10 text-emerald-600 dark:text-emerald-300" : isContinued ? "bg-indigo-500/10 text-indigo-600 dark:text-indigo-300" : "bg-rose-500/10 text-rose-600 dark:text-rose-300"}`}>
                          {app.status === "approved" ? t("已批准", "Approved") : isContinued ? t("已补充继续推进", "Continued with Feedback") : app.status === "expired" ? t("已过期", "Expired") : t("已拒绝", "Rejected")}
                        </span>
                      )}
                      {isTurboReviewer(app.decided_by) && (
                        <span title={app.decided_by ?? undefined} className="lk-badge border-amber-500/30 bg-amber-500/10 font-semibold text-amber-800 dark:border-amber-500/30 dark:bg-amber-500/10 dark:text-amber-200">
                          <Zap className="h-2.5 w-2.5 shrink-0 fill-current" />
                          <span>{app.status === "approved" ? t("Turbo AI 自动同意", "Turbo AI Auto-Approved") : t("Turbo AI 自动评审", "Turbo AI Reviewed")}</span>
                          {turboLabel && <span className="font-mono text-[9px] font-normal opacity-80">{turboLabel}</span>}
                        </span>
                      )}
                      <span className="lk-muted">{formatRelativeTime(app.created_at)}</span>
                    </div>
                    <h3 className="lk-heading mt-2">{app.title}</h3>
                    {(taskTitle || app.agent_id) && (
                      <div className="lk-row mt-1 flex-wrap gap-1.5 text-[11px] text-zinc-400">
                        {taskTitle && app.task_id && (
                          <button type="button" title={t(`跳转到任务板查看「${resolvedTitle?.fullTitle ?? taskTitle}」`, `Open "${resolvedTitle?.fullTitle ?? taskTitle}" in Board`)} onClick={() => store.navigateToTask(app.task_id!, "board")} className="lk-pill border-transparent bg-zinc-100 text-[11px] hover:bg-indigo-500/20 hover:text-indigo-700 dark:bg-zinc-800 dark:hover:text-indigo-300">
                            <GitBranch className="lk-ico-xs text-indigo-500" /><span className="max-w-[260px] truncate">{t("任务：", "Task: ")}{taskTitle}</span>
                          </button>
                        )}
                        {taskTitle && app.agent_id && <span>·</span>}
                        {app.agent_id && <span className="font-mono">{app.agent_id}</span>}
                      </div>
                    )}
                  </div>
                  {app.status === "pending" && !aiSummary && (
                    <button type="button" disabled={isSummarizing} onClick={() => void handleSummarize(app.id)} className="lk-btn-secondary shrink-0 border-violet-300 bg-violet-500/10 px-2.5 py-1 text-[11px] text-violet-700 hover:bg-violet-500/20 dark:border-violet-500/30 dark:text-violet-300">
                      {isSummarizing ? <Loader2 className="h-3 w-3 animate-spin" /> : <Sparkles className="h-3 w-3" />}{isSummarizing ? t("总结中...", "Summarizing...") : t("AI 总结结论", "Summarize")}
                    </button>
                  )}
                </div>

                {aiSummary ? <AiSummaryPanel summary={aiSummary} isSummarizing={isSummarizing} onRefresh={() => void handleSummarize(app.id)} t={t} /> : primaryText && <p className="mb-3 line-clamp-2 text-xs leading-relaxed text-zinc-600 dark:text-zinc-400">{primaryText}</p>}

                {dialogueEscalation.isDialogueEscalation && (
                  <div className="mb-3 space-y-2.5 rounded-xl border border-amber-300/80 bg-amber-50/70 p-3 text-xs dark:border-amber-500/35 dark:bg-amber-950/25">
                    <div className="lk-row-between">
                      <span className="inline-flex items-center gap-1.5 font-semibold text-amber-900 dark:text-amber-200">
                        <MessageSquare className="h-3.5 w-3.5 text-amber-600 dark:text-amber-300" />
                        {t("模型反问清单与上下文摘要", "Model Questions & Dialogue Context")}
                      </span>
                      {app.status === "pending" && (dialogueEscalation.suggestedReply || dialogueEscalation.questions.length > 0) && (
                        <div className="flex flex-wrap items-center gap-1.5">
                          {dialogueEscalation.suggestedReply && (
                            <button type="button" onClick={() => { setNotes((prev) => ({ ...prev, [app.id]: dialogueEscalation.suggestedReply! })); inputRefs.current[app.id]?.focus(); }} className="lk-btn-secondary border-indigo-300/80 px-2 py-0.5 text-[10px] text-indigo-700 hover:bg-indigo-50 dark:border-indigo-500/40 dark:text-indigo-300">
                              <Sparkles className="h-2.5 w-2.5" />{t("填入建议答复", "Use Suggested Reply")}
                            </button>
                          )}
                          {dialogueEscalation.questions.length > 0 && (
                            <button type="button" onClick={() => {
                              const replyPrefix = t("答复：", "Reply: ");
                              const template = dialogueEscalation.questions.map((q, idx) => `${idx + 1}. [${q}]\n${replyPrefix}`).join("\n");
                              setNotes((prev) => ({ ...prev, [app.id]: prev[app.id]?.trim() ? prev[app.id] : template }));
                              inputRefs.current[app.id]?.focus();
                            }} className="lk-btn-secondary border-amber-400/60 px-2 py-0.5 text-[10px] text-amber-800 dark:border-amber-500/40 dark:text-amber-200">
                              {t("插入逐项答复模板", "Insert Reply Template")}
                            </button>
                          )}
                        </div>
                      )}
                    </div>
                    {dialogueEscalation.contextSummary && (
                      <div className="rounded-lg bg-white/80 px-2.5 py-2 text-[11px] leading-relaxed lk-tx dark:bg-zinc-900/75">
                        <span className="font-semibold lk-tx-strong">{t("上下文摘要：", "Context: ")}</span>{dialogueEscalation.contextSummary}
                      </div>
                    )}
                    {dialogueEscalation.reason && (
                      <p className="text-[11px] text-amber-900/90 dark:text-amber-200/90"><span className="font-semibold">{t("升级原因：", "Escalation Reason: ")}</span>{dialogueEscalation.reason}</p>
                    )}
                    {dialogueEscalation.questions.length > 0 && (
                      <div className="space-y-1.5">
                        <div className="text-[11px] font-semibold text-amber-900 dark:text-amber-200">{t(`模型反问 (${dialogueEscalation.questions.length})`, `Model Questions (${dialogueEscalation.questions.length})`)}</div>
                        <ol className="space-y-1.5">
                          {dialogueEscalation.questions.map((q, idx) => (
                            <li key={idx} className="flex items-start gap-2 rounded-lg border border-amber-200/80 bg-white/90 px-2.5 py-1.5 text-[11px] leading-relaxed lk-tx-strong dark:border-amber-500/25 dark:bg-zinc-900/80">
                              <span className="mt-0.5 inline-flex h-4 w-4 shrink-0 items-center justify-center rounded-full bg-amber-500/15 font-mono text-[10px] font-semibold text-amber-800 dark:text-amber-200">{idx + 1}</span>
                              <span className="min-w-0 flex-1">{q}</span>
                            </li>
                          ))}
                        </ol>
                      </div>
                    )}
                  </div>
                )}
                {app.kind === "file_conflict_override" && (
                  <div className="mb-3 space-y-2 rounded-xl border border-rose-500/30 bg-rose-500/10 p-3 text-xs">
                    <div className="lk-row-between">
                      <span className="font-semibold text-rose-700 dark:text-rose-300">{t("Git Worktree 双方冲突详情", "Git Worktree Conflict Parties")}</span>
                      {typeof payload.conflict_channel_id === "string" && payload.conflict_channel_id && <button type="button" onClick={() => store.openDiscussionChannel(String(payload.conflict_channel_id))} className="lk-btn-danger px-2 py-1 text-[11px]"><MessageSquare className="h-3 w-3" />{t("查看协同频道", "Open Conflict Channel")}</button>}
                    </div>
                    <div className="lk-row flex-wrap text-[11px] lk-tx">
                      <span>{t("合入方：", "Incoming: ")}<span className="font-mono">{typeof payload.incoming_agent_id === "string" ? payload.incoming_agent_id : app.agent_id ?? app.task_id ?? "-"}</span></span>
                      <span>·</span>
                      <span>{t("对手方：", "Counterparty: ")}<span className="font-mono">{typeof payload.counterparty_agent_id === "string" ? payload.counterparty_agent_id : typeof payload.counterparty_task_id === "string" ? payload.counterparty_task_id : t("外部提交", "External")}</span></span>
                    </div>
                    {Array.isArray(payload.conflicted_files) && payload.conflicted_files.length > 0 && (
                      <div className="flex flex-wrap gap-1.5">{payload.conflicted_files.map((f, idx) => <span key={idx} className="lk-pill border-transparent bg-amber-500/10 font-mono text-amber-700 dark:text-amber-300">{String(f)}</span>)}</div>
                    )}
                  </div>
                )}

                {app.kind === "command_execution" && (
                  <div className="mb-3 rounded-xl border border-zinc-200 bg-zinc-950 p-3 lk-mono-xs text-zinc-200 dark:border-zinc-800">
                    {Boolean(payload.cwd) && <div className="mb-1 text-zinc-500">{String(payload.cwd)}</div>}
                    <div className="text-emerald-300">$ {Array.isArray(payload.command) ? payload.command.join(" ") : String(payload.command ?? payload.cmd ?? JSON.stringify(payload))}</div>
                  </div>
                )}

                {app.kind === "context_patch" && linkedProposal && (
                  <details open={!aiSummary} className="mb-3">
                    <summary className="cursor-pointer text-[11px] text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200">{t("查看上下文文档变更对比 (Diff)", "View Context Patch Diff")}</summary>
                    <div className="mt-2"><DiffViewer before={linkedDoc?.content ?? ""} after={linkedProposal.proposed_content} beforeLabel={t(`当前 v${linkedDoc?.version ?? linkedProposal.base_version}`, `Current v${linkedDoc?.version ?? linkedProposal.base_version}`)} afterLabel={t("提案内容", "Proposed")} /></div>
                  </details>
                )}

                {app.kind !== "command_execution" && (primaryText || diffTrimmed || Object.keys(payload).length > 0) && (
                  <details className="lk-subcard mb-3 px-3 py-2 text-[11px]">
                    <summary className="cursor-pointer font-medium text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200">{t("查看原始交付内容 / Diff / JSON 详情", "View Original Deliverable / Diff / JSON Details")}</summary>
                    <div className="mt-2 space-y-2">
                      {primaryText && <p className="whitespace-pre-wrap break-words leading-relaxed lk-tx">{primaryText}</p>}
                      {Boolean(descTrimmed && handoffTrimmed && descTrimmed !== handoffTrimmed) && <p className="whitespace-pre-wrap break-words border-t border-zinc-200 pt-2 text-zinc-500 dark:border-zinc-800 dark:text-zinc-400">{descTrimmed}</p>}
                      {diffTrimmed && <pre className="overflow-x-auto rounded-lg bg-zinc-900 p-2.5 lk-mono-xs text-emerald-300">{diffTrimmed}</pre>}
                      {Object.keys(payload).length > 0 && <pre className="overflow-x-auto rounded-lg bg-zinc-100 p-2 lk-mono-2xs text-zinc-600 dark:bg-zinc-900 dark:text-zinc-400">{JSON.stringify(payload, null, 2)}</pre>}
                    </div>
                  </details>
                )}

                {app.status === "pending" ? (
                  <div className="space-y-2 border-t border-zinc-100 pt-3 dark:border-zinc-800">
                    <textarea
                      ref={(el) => { inputRefs.current[app.id] = el; }}
                      rows={2}
                      value={notes[app.id] ?? ""}
                      onChange={(e) => setNotes((prev) => ({ ...prev, [app.id]: e.target.value }))}
                      onKeyDown={(e) => {
                        if ((e.metaKey || e.ctrlKey) && e.key === "Enter" && !e.nativeEvent.isComposing && !busy) {
                          e.preventDefault();
                          const defaultAction = dialogueEscalation.isDialogueEscalation ? "continue" : e.shiftKey ? "continue" : "approved";
                          void handleResolve(app, defaultAction);
                        }
                      }}
                      placeholder={
                        dialogueEscalation.isDialogueEscalation
                          ? t("输入对以上模型反问的澄清答复，点击「补充并继续同窗执行」将增量送回同一对话窗口...", "Enter your clarification reply to resume execution in the same conversation window...")
                          : t("输入审批备注；若需继续修改，在此填写补充要求并点击「补充内容继续推进」...", "Optional note, or enter supplemental instructions to continue...")
                      }
                      className="lk-input"
                    />
                    <div className="lk-row-between">
                      <span className="text-[10px] text-zinc-400">
                        {dialogueEscalation.isDialogueEscalation
                          ? t("填写答复后按 Ctrl/⌘+Enter 补充并继续同窗执行", "Press Ctrl/⌘+Enter after replying to resume in the same window")
                          : t("Ctrl/⌘+Enter 快捷批准 · Ctrl/⌘+Shift+Enter 补充推进", "Ctrl/⌘+Enter approve · Ctrl/⌘+Shift+Enter continue")}
                      </span>
                      <div className="lk-row flex-wrap justify-end">
                        <button type="button" disabled={busy} onClick={() => void handleResolve(app, "rejected")} className="lk-btn-secondary hover:border-rose-500/30 hover:bg-rose-500/20 hover:text-rose-600"><X className="h-3.5 w-3.5" />{t("拒绝", "Reject")}</button>
                        <button type="button" disabled={busy} onClick={() => void handleResolve(app, "continue")} className={dialogueEscalation.isDialogueEscalation ? "lk-btn-primary bg-indigo-600 hover:bg-indigo-500" : "lk-btn-secondary border-indigo-300 bg-indigo-500/10 text-indigo-700 hover:bg-indigo-500/20 dark:border-indigo-500/30 dark:text-indigo-300"}>
                          {ui.busyId === app.id ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : <Send className="h-3.5 w-3.5" />}
                          {dialogueEscalation.isDialogueEscalation ? t("补充并继续同窗执行", "Reply & Continue in Same Window") : t("补充内容继续推进", "Supplement & Continue")}
                        </button>
                        {!dialogueEscalation.isDialogueEscalation && (
                          <button type="button" disabled={busy} onClick={() => void handleResolve(app, "approved")} className="lk-btn-primary bg-emerald-600 hover:bg-emerald-500">
                            <Check className="h-3.5 w-3.5" />{t("批准", "Approve")}
                          </button>
                        )}
                      </div>
                    </div>
                  </div>
                ) : (
                  app.decision_note && <div className="border-t border-zinc-100 pt-2.5 text-xs text-zinc-500 dark:border-zinc-800 dark:text-zinc-400">{isContinued ? t("补充指令：", "Supplement: ") : t("备注：", "Note: ")}{app.decision_note}</div>
                )}
              </div>
            );
          })}
        </div>
      </div>
    </div>
  );
}
