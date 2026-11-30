import { useEffect, useMemo, useState } from "react";
import {
  AlertOctagon,
  AlertTriangle,
  Bot,
  CheckCircle2,
  ChevronDown,
  GitFork,
  Info,
  Play,
  ShieldAlert,
  SlidersHorizontal,
  Sparkles,
  Workflow,
  X,
} from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { AgentProvider, CompiledPlan, ReasoningEffort } from "../../types";
import { findProviderPreset, mergeProviderPresets } from "../../utils/modelPresets";
import { ModelSelector, ModelTierCorrespondenceHint } from "../shared/ModelSelector";
import { AuthorBadge, HumanConfirmBadge, IsolationBadge } from "../shared/StatusBadges";

interface CompiledPlanModalProps {
  store: LokiroStore;
  entryTaskIds: string[];
  onClose: () => void;
}

export function CompiledPlanModal({
  store,
  entryTaskIds,
  onClose,
}: CompiledPlanModalProps) {
  const { t, discoveryModeLabel } = useI18n();
  const [maxParallel, setMaxParallel] = useState<string>("");
  const [includePinned, setIncludePinned] = useState(true);
  const [resetDoneTasks, setResetDoneTasks] = useState(false);
  const [resetTouched, setResetTouched] = useState(false);
  const [showOptions, setShowOptions] = useState(false);
  const [defaultProvider, setDefaultProvider] = useState<AgentProvider | "">("");
  const [defaultModel, setDefaultModel] = useState<string>("");
  const [defaultEffort, setDefaultEffort] = useState<ReasoningEffort | "">("");
  const [loading, setLoading] = useState(true);
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [plan, setPlan] = useState<CompiledPlan | null>(null);

  const taskMap = new Map(store.tasks.map((item) => [item.id, item]));
  const presets = useMemo(
    () => mergeProviderPresets(store.connectors?.provider_presets),
    [store.connectors?.provider_presets]
  );

  const runCompile = async (
    nextMax = maxParallel,
    nextPinned = includePinned
  ) => {
    setLoading(true);
    setError(null);
    try {
      const parsedMax = nextMax.trim() ? Number(nextMax) : null;
      const compiled = await store.compileWorkflow({
        entry_task_ids: entryTaskIds,
        max_parallel_per_wave:
          parsedMax && !Number.isNaN(parsedMax) && parsedMax > 0 ? parsedMax : null,
        include_pinned_context: nextPinned,
      });
      setPlan(compiled);
      if (!resetTouched) {
        const included = compiled.included_task_ids
          .map((id) => taskMap.get(id))
          .filter((item): item is NonNullable<typeof item> => Boolean(item));
        const allDone = included.length > 0 && included.every((item) => item.status === "done");
        setResetDoneTasks(allDone);
      }
    } catch (err) {
      setError(
        err instanceof Error ? err.message : t("编译执行计划失败", "Failed to compile workflow plan")
      );
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void runCompile();
  }, [entryTaskIds.join(","), includePinned]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        if (document.querySelector('[data-model-selector-open="true"]')) {
          return;
        }
        e.preventDefault();
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [onClose]);

  const handleStart = async (mode: "pull" | "mock" | "live") => {
    if (!plan || plan.has_errors) return;
    setStarting(true);
    try {
      const parsedMax = maxParallel.trim() ? Number(maxParallel) : null;
      await store.startWorkflowRun({
        entry_task_ids: entryTaskIds,
        max_parallel_per_wave:
          parsedMax && !Number.isNaN(parsedMax) && parsedMax > 0 ? parsedMax : null,
        include_pinned_context: includePinned,
        triggered_by: "human_director",
        dispatch_mock_agents: mode === "mock",
        dispatch_live_agents: mode === "live",
        reset_done_tasks: resetDoneTasks,
        ...(mode === "live"
          ? {
              default_provider: defaultProvider || null,
              default_model: defaultModel.trim() || null,
              default_effort: defaultEffort || null,
            }
          : {}),
      });
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("启动运行失败", "Failed to start workflow run")
      );
    } finally {
      setStarting(false);
    }
  };

  const resettableTasksCount = (plan?.included_task_ids ?? []).filter((id) => {
    const st = taskMap.get(id)?.status;
    return st === "done" || st === "failed" || st === "in_review" || st === "blocked";
  }).length;

  const unexpandedHumanLeaves = (plan?.leaf_task_ids ?? []).filter((id) => {
    const item = taskMap.get(id);
    if (!item || (item.created_by_type ?? "human") !== "human") return false;
    return resetDoneTasks || item.status !== "done";
  });

  return (
    <div
      role="dialog"
      aria-modal="true"
      className="fixed inset-0 z-50 flex items-center justify-center bg-zinc-950/60 p-4 backdrop-blur-xs"
      onClick={onClose}
    >
      <div
        onClick={(e) => e.stopPropagation()}
        className="flex max-h-[88vh] w-full max-w-4xl flex-col overflow-hidden rounded-2xl border border-zinc-200 bg-white shadow-2xl dark:border-zinc-800 dark:bg-zinc-900"
      >
        {/* Clean Header */}
        <div className="flex items-center justify-between gap-3 border-b border-zinc-200/80 px-5 py-3.5 dark:border-zinc-800/80">
          <div className="flex min-w-0 items-center gap-2.5">
            <div className="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg bg-indigo-500/10 text-indigo-600 dark:text-indigo-400">
              <Workflow className="h-4 w-4" />
            </div>
            <div className="min-w-0">
              <h2 className="text-sm font-semibold text-zinc-900 dark:text-zinc-100">
                {t("执行计划预览", "Execution Plan")}
              </h2>
              <p className="truncate text-[11px] text-zinc-500 dark:text-zinc-400">
                {t("入口：", "From ")}{" "}
                <span className="font-medium text-zinc-700 dark:text-zinc-300">
                  {entryTaskIds.map((id) => taskMap.get(id)?.title ?? id).join(", ")}
                </span>
              </p>
            </div>
          </div>

          <div className="flex shrink-0 items-center gap-1.5">
            <button
              type="button"
              onClick={() => setShowOptions((v) => !v)}
              className={`inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1 text-xs font-medium transition ${
                showOptions
                  ? "border-indigo-500/40 bg-indigo-500/10 text-indigo-600 dark:text-indigo-300"
                  : "border-zinc-200 text-zinc-600 hover:bg-zinc-50 dark:border-zinc-800 dark:text-zinc-400 dark:hover:bg-zinc-800"
              }`}
            >
              <SlidersHorizontal className="h-3.5 w-3.5" />
              {t("选项", "Options")}
            </button>
            <button
              type="button"
              onClick={onClose}
              className="rounded-lg p-1.5 text-zinc-400 transition hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
            >
              <X className="h-4 w-4" />
            </button>
          </div>
        </div>

        {/* Collapsible Options Bar */}
        {showOptions && (
          <div className="flex flex-wrap items-center justify-between gap-3 border-b border-zinc-200/80 bg-zinc-50/80 px-5 py-2.5 text-xs dark:border-zinc-800/80 dark:bg-zinc-950/60">
            <div className="flex flex-wrap items-center gap-4">
              <label className="flex items-center gap-1.5 text-[11px] text-zinc-600 dark:text-zinc-300">
                <span>{t("每波次最大并行：", "Max parallel lanes:")}</span>
                <input
                  type="number"
                  min={1}
                  placeholder="∞"
                  value={maxParallel}
                  onChange={(e) => setMaxParallel(e.target.value)}
                  onBlur={() => void runCompile(maxParallel, includePinned)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault();
                      void runCompile(maxParallel, includePinned);
                    }
                  }}
                  className="w-14 rounded-md border border-zinc-200 bg-white px-2 py-0.5 font-mono text-[11px] outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
                />
              </label>
              <label className="flex items-center gap-1.5 text-[11px] text-zinc-600 dark:text-zinc-300">
                <input
                  type="checkbox"
                  checked={includePinned}
                  onChange={(e) => setIncludePinned(e.target.checked)}
                  className="accent-indigo-600"
                />
                {t("注入置顶上下文", "Include pinned context")}
              </label>
              {resettableTasksCount === 0 && (
                <label className="flex items-center gap-1.5 text-[11px] text-zinc-600 dark:text-zinc-300">
                  <input
                    type="checkbox"
                    checked={resetDoneTasks}
                    onChange={(e) => {
                      setResetTouched(true);
                      setResetDoneTasks(e.target.checked);
                    }}
                    className="accent-indigo-600"
                  />
                  {t("重置已完成/异常任务重跑", "Reset completed/failed tasks & rerun")}
                </label>
              )}
            </div>
            {plan && (
              <span className="font-mono text-[10px] text-zinc-400">
                hash: {plan.plan_hash}
              </span>
            )}
          </div>
        )}

        {/* Body */}
        <div className="flex-1 space-y-5 overflow-y-auto p-5">
          {loading && (
            <div className="py-12 text-center text-xs text-zinc-500">
              {t("正在编排执行波次并检测文件冲突...", "Compiling execution waves and checking file scopes...")}
            </div>
          )}

          {error && (
            <div className="rounded-xl border border-rose-500/30 bg-rose-500/10 p-3 text-xs text-rose-700 dark:text-rose-300">
              {error}
            </div>
          )}

          {!loading && plan && (
            <>
              {resettableTasksCount > 0 && (
                <label className="flex cursor-pointer items-start gap-2.5 rounded-xl border border-amber-500/25 bg-amber-500/8 px-3.5 py-2.5 text-xs text-amber-900 dark:text-amber-200">
                  <input
                    type="checkbox"
                    checked={resetDoneTasks}
                    onChange={(e) => {
                      setResetTouched(true);
                      setResetDoneTasks(e.target.checked);
                    }}
                    className="mt-0.5 accent-indigo-600"
                  />
                  <span>
                    <strong className="font-medium">
                      {t("重置已完成/异常子任务并重新执行", "Reset completed/failed subtasks & rerun")}
                    </strong>
                    {" — "}
                    {t(
                      `当前子图包含 ${resettableTasksCount} 个已完成/失败/阻塞节点；勾选后会在启动前全部重置为「就绪」从叶子波次重新执行，避免直接跳过。`,
                      `${resettableTasksCount} task(s) in this subgraph are already Done/Failed/Blocked. Check to reset them to Ready before starting instead of skipping them.`
                    )}
                  </span>
                </label>
              )}

              {unexpandedHumanLeaves.length > 0 && (
                <div className="flex items-start gap-2.5 rounded-xl border border-indigo-500/20 bg-indigo-500/8 px-3.5 py-2.5 text-xs text-indigo-800 dark:text-indigo-200">
                  <Sparkles className="mt-0.5 h-3.5 w-3.5 shrink-0 text-indigo-500" />
                  <span>
                    {t(
                      `检测到 ${unexpandedHumanLeaves.length} 个未展开的人工节点：启动后智能体将先自动向下拆解 1 层子任务（≤ 3 个），随后自底向上实现并经人工验收推进。`,
                      `${unexpandedHumanLeaves.length} human task(s) have no subtasks yet — agents will auto-decompose 1 layer (≤ 3 subtasks) before starting bottom-up execution with human acceptance gates.`
                    )}
                  </span>
                </div>
              )}

              {plan.diagnostics.length > 0 && (
                <div className="space-y-2">
                  {plan.diagnostics.map((d, idx) => {
                    const cls =
                      d.severity === "error"
                        ? "border-rose-500/30 bg-rose-500/10 text-rose-800 dark:text-rose-200"
                        : d.severity === "warning"
                        ? "border-amber-500/30 bg-amber-500/10 text-amber-800 dark:text-amber-200"
                        : "border-sky-500/30 bg-sky-500/10 text-sky-800 dark:text-sky-200";
                    const Icon =
                      d.severity === "error"
                        ? AlertOctagon
                        : d.severity === "warning"
                        ? AlertTriangle
                        : Info;

                    return (
                      <div
                        key={`${d.code}-${idx}`}
                        className={`flex items-start gap-2 rounded-xl border px-3 py-2 text-xs ${cls}`}
                      >
                        <Icon className="mt-0.5 h-3.5 w-3.5 shrink-0" />
                        <div>
                          <span className="mr-1.5 font-mono text-[10px] font-semibold">
                            {d.code}
                          </span>
                          <span>{d.message}</span>
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}

              <div>
                <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
                  <h3 className="text-xs font-semibold text-zinc-700 dark:text-zinc-300">
                    {t("执行波次", "Waves")}{" "}
                    <span className="font-normal text-zinc-400">
                      ·{" "}
                      {t(
                        `${plan.waves.length} 个波次，${plan.included_task_ids.length} 个任务`,
                        `${plan.waves.length} waves, ${plan.included_task_ids.length} tasks`
                      )}
                    </span>
                  </h3>
                  <span className="text-[11px] text-zinc-400">
                    {t("自顶向下拆解 → 自底向上实现 → 人工验收", "Top-down plan → Bottom-up build → Human review")}
                  </span>
                </div>

                {plan.waves.length === 0 ? (
                  <div className="rounded-xl border border-dashed border-zinc-200 py-10 text-center text-xs text-zinc-500 dark:border-zinc-800">
                    {t("存在编译错误，无法生成可执行波次。", "No runnable waves produced. Resolve errors above first.")}
                  </div>
                ) : (
                  <div className="flex gap-3 overflow-x-auto pb-2">
                    {plan.waves.map((wave) => (
                      <div key={wave.wave_index} className="flex items-stretch gap-3">
                        {wave.is_serial_barrier && (
                          <div
                            title={wave.barrier_reason ?? t("串行屏障", "Serial barrier")}
                            className="flex w-9 shrink-0 flex-col items-center justify-center rounded-xl border border-amber-500/30 bg-amber-500/10 px-1 py-2 text-center"
                          >
                            <ShieldAlert className="h-3.5 w-3.5 text-amber-500" />
                          </div>
                        )}

                        <div
                          className={`flex w-64 shrink-0 flex-col rounded-xl border p-3 ${
                            wave.is_serial_barrier
                              ? "border-amber-400/50 bg-amber-50/30 dark:border-amber-500/30 dark:bg-amber-950/10"
                              : "border-zinc-200/80 bg-zinc-50/70 dark:border-zinc-800 dark:bg-zinc-950/60"
                          }`}
                        >
                          <div className="mb-2.5 flex items-center justify-between">
                            <span className="text-xs font-semibold text-zinc-900 dark:text-zinc-100">
                              {t(`波次 ${wave.wave_index + 1}`, `Wave ${wave.wave_index + 1}`)}
                            </span>
                            <span className="text-[10px] font-medium text-zinc-400">
                              {wave.lanes.length > 1
                                ? t(`${wave.lanes.length} 并行`, `${wave.lanes.length} parallel`)
                                : t("串行", "Serial")}
                            </span>
                          </div>

                          {wave.barrier_reason && (
                            <p className="mb-2.5 rounded-lg bg-amber-500/10 px-2 py-1.5 text-[10px] text-amber-800 dark:text-amber-200">
                              {wave.barrier_reason}
                            </p>
                          )}

                          <div className="space-y-2">
                            {wave.lanes.map((lane) => {
                              const taskItem = taskMap.get(lane.task_id);
                              return (
                                <div
                                  key={lane.task_id}
                                  className="rounded-lg border border-zinc-200/80 bg-white p-2.5 dark:border-zinc-800 dark:bg-zinc-900"
                                >
                                  <div className="text-xs font-medium text-zinc-900 dark:text-zinc-100">
                                    {taskItem?.title ?? lane.task_id}
                                  </div>
                                  <div className="mt-1.5 flex flex-wrap gap-1">
                                    <AuthorBadge
                                      authorType={lane.created_by_type ?? taskItem?.created_by_type}
                                    />
                                    {lane.requires_human_confirmation && <HumanConfirmBadge />}
                                    <IsolationBadge mode={lane.isolation_mode} />
                                  </div>
                                  {lane.worktree_branch && (
                                    <div className="mt-1.5 flex items-center gap-1 truncate font-mono text-[10px] text-teal-600 dark:text-teal-400">
                                      <GitFork className="h-2.5 w-2.5 shrink-0" />
                                      <span className="truncate">{lane.worktree_branch}</span>
                                    </div>
                                  )}
                                  {lane.write_scope.length > 0 && (
                                    <div className="mt-1 truncate font-mono text-[10px] text-zinc-400">
                                      {lane.write_scope.join(", ")}
                                    </div>
                                  )}
                                </div>
                              );
                            })}
                          </div>
                        </div>
                      </div>
                    ))}
                  </div>
                )}
              </div>

              {/* Collapsible Visibility Matrix */}
              {plan.visibility_matrix.length > 0 && (
                <details className="group rounded-xl border border-zinc-200/80 dark:border-zinc-800">
                  <summary className="flex cursor-pointer list-none items-center justify-between px-3.5 py-2.5 text-xs font-medium text-zinc-600 hover:text-zinc-900 dark:text-zinc-400 dark:hover:text-zinc-200">
                    <span>
                      {t(
                        `智能体可见性与讨论频道 (${plan.visibility_matrix.length})`,
                        `Agent Visibility & Channels (${plan.visibility_matrix.length})`
                      )}
                    </span>
                    <ChevronDown className="h-3.5 w-3.5 text-zinc-400 transition group-open:rotate-180" />
                  </summary>
                  <div className="overflow-x-auto border-t border-zinc-200/80 dark:border-zinc-800">
                    <table className="w-full text-left text-xs">
                      <thead className="bg-zinc-50 text-[11px] text-zinc-500 dark:bg-zinc-950 dark:text-zinc-400">
                        <tr>
                          <th className="px-3.5 py-2 font-medium">{t("任务", "Task")}</th>
                          <th className="px-3.5 py-2 font-medium">{t("模式", "Mode")}</th>
                          <th className="px-3.5 py-2 font-medium">{t("可见同伴", "Visible Peers")}</th>
                          <th className="px-3.5 py-2 font-medium">{t("频道", "Channels")}</th>
                        </tr>
                      </thead>
                      <tbody className="divide-y divide-zinc-200/70 dark:divide-zinc-800">
                        {plan.visibility_matrix.map((vis) => (
                          <tr key={vis.task_id}>
                            <td className="px-3.5 py-2 font-medium text-zinc-900 dark:text-zinc-100">
                              {taskMap.get(vis.task_id)?.title ?? vis.task_id}
                            </td>
                            <td className="px-3.5 py-2 text-[11px] text-zinc-600 dark:text-zinc-400">
                              {discoveryModeLabel(vis.discovery_mode)}
                            </td>
                            <td className="px-3.5 py-2 text-[11px] text-zinc-500 dark:text-zinc-400">
                              {vis.visible_peer_task_ids.length === 0
                                ? t("无", "None")
                                : vis.visible_peer_task_ids
                                    .map((pid) => taskMap.get(pid)?.title ?? pid)
                                    .join(", ")}
                            </td>
                            <td className="px-3.5 py-2 font-mono text-[10px] text-zinc-400">
                              {vis.visible_channels.join(", ")}
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                </details>
              )}
            </>
          )}
        </div>

        {/* Orchestrator Default Model Selector Bar */}
        <div className="space-y-2 border-t border-zinc-200/80 bg-zinc-50/50 px-5 py-2.5 text-xs dark:border-zinc-800/80 dark:bg-zinc-950/40">
          <div className="flex flex-wrap items-center justify-between gap-2.5">
            <span className="text-[11px] font-medium text-zinc-600 dark:text-zinc-300">
              {t("编排器默认模型：", "Orchestrator Model:")}
            </span>
            <div className="flex flex-wrap items-center gap-2">
              <select
                aria-label={t("默认执行引擎", "Default Provider")}
                value={defaultProvider}
                onChange={(e) => {
                  const nextProv = e.target.value as AgentProvider | "";
                  setDefaultProvider(nextProv);
                  if (!nextProv) {
                    setDefaultModel("");
                  } else {
                    const preset = findProviderPreset(presets, nextProv);
                    setDefaultModel(preset?.default_model ?? "");
                  }
                }}
                className="rounded-lg border border-zinc-200 bg-white px-2 py-1.5 text-[11px] text-zinc-800 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200"
              >
                <option value="">{t("自动选择 (Auto)", "Auto")}</option>
                {presets.map((p) => (
                  <option key={p.provider} value={p.provider}>
                    {p.label}
                  </option>
                ))}
              </select>

              <ModelSelector
                ariaLabel={t("默认模型", "Default Model")}
                value={defaultModel}
                onChange={setDefaultModel}
                presets={presets}
                provider={defaultProvider}
                placement="top"
                allowEmpty
                emptyLabel={t("自动 / 跟随任务配置", "Auto / Follow task")}
                placeholder={t(
                  "浏览全部模型（含档位与具体模型）",
                  "Browse all models & tiers..."
                )}
                className="w-56"
                dropdownClassName="w-80 sm:w-96"
              />

              <select
                aria-label={t("默认推理强度", "Default Effort")}
                value={defaultEffort}
                onChange={(e) => setDefaultEffort(e.target.value as ReasoningEffort | "")}
                className="rounded-lg border border-zinc-200 bg-white px-2 py-1.5 text-[11px] text-zinc-800 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200"
              >
                <option value="">{t("推理强度：默认", "Effort: Default")}</option>
                <option value="minimal">Minimal</option>
                <option value="low">Low</option>
                <option value="medium">Medium</option>
                <option value="high">High</option>
                <option value="xhigh">XHigh</option>
                <option value="max">Max</option>
              </select>
            </div>
          </div>

          <ModelTierCorrespondenceHint
            provider={defaultProvider}
            selectedModel={defaultModel}
            onSelectModel={setDefaultModel}
            compact
          />
        </div>

        {/* Clean Footer */}
        <div className="flex flex-wrap items-center justify-between gap-3 border-t border-zinc-200/80 bg-zinc-50/70 px-5 py-3 dark:border-zinc-800/80 dark:bg-zinc-950/60">
          <div className="flex items-center gap-1.5 text-xs text-zinc-500 dark:text-zinc-400">
            {loading ? (
              <>
                <span className="h-2 w-2 animate-pulse rounded-full bg-indigo-500" />
                <span>{t("正在编译计划...", "Compiling plan...")}</span>
              </>
            ) : plan && !plan.has_errors ? (
              <>
                <CheckCircle2 className="h-3.5 w-3.5 text-emerald-500" />
                <span>{t("计划就绪，可启动", "Ready to launch")}</span>
              </>
            ) : (
              <>
                <AlertOctagon className="h-3.5 w-3.5 text-rose-500" />
                <span>{t("请先修复编译错误", "Fix errors before launching")}</span>
              </>
            )}
          </div>

          <div className="flex flex-wrap items-center gap-2">
            <button
              type="button"
              onClick={onClose}
              className="rounded-lg px-3 py-1.5 text-xs font-medium text-zinc-600 transition hover:bg-zinc-200/60 dark:text-zinc-400 dark:hover:bg-zinc-800"
            >
              {t("取消", "Cancel")}
            </button>
            <button
              type="button"
              disabled={!plan || plan.has_errors || starting}
              onClick={() => void handleStart("pull")}
              className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-200 bg-white px-3 py-1.5 text-xs font-medium text-zinc-700 transition hover:bg-zinc-50 disabled:opacity-40 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200 dark:hover:bg-zinc-800"
            >
              <Play className="h-3 w-3" />
              {t("仅入队", "Queue Only")}
            </button>
            <button
              type="button"
              disabled={!plan || plan.has_errors || starting}
              onClick={() => void handleStart("mock")}
              className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-200 bg-white px-3 py-1.5 text-xs font-medium text-zinc-700 transition hover:bg-zinc-50 disabled:opacity-40 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200 dark:hover:bg-zinc-800"
            >
              <Bot className="h-3.5 w-3.5" />
              {t("模拟运行", "Demo Run")}
            </button>
            <button
              type="button"
              disabled={!plan || plan.has_errors || starting}
              onClick={() => void handleStart("live")}
              className="inline-flex items-center gap-1.5 rounded-lg bg-indigo-600 px-4 py-1.5 text-xs font-medium text-white shadow-xs transition hover:bg-indigo-500 disabled:opacity-40"
            >
              <Sparkles className="h-3.5 w-3.5" />
              {t("启动智能体", "Launch Agents")}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
