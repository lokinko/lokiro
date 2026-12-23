import { useMemo } from "react";
import { AlertTriangle, Globe, Layers, LayoutGrid } from "lucide-react";
import { useI18n } from "../../i18n";
import { getWorkspaceAccent } from "../../state/workspaceSync";
import type {
  AntigravityProjectInfo,
  TodoItemWithWorkspace,
  TodoWorkspaceFilter,
  Workspace,
  WorkspaceAntigravityBinding,
} from "../../types";
import {
  countTodosByStatus,
  groupTodosByWorkspace,
  type TodoWorkspaceGroupCounts,
} from "../../utils/todoWorkspace";

export interface TodoWorkspaceFilterBarProps {
  todos: readonly TodoItemWithWorkspace[];
  workspaces: readonly Workspace[];
  activeWorkspaceId?: string | null;
  filter: TodoWorkspaceFilter;
  onChangeFilter: (next: TodoWorkspaceFilter) => void;
  groupByWorkspace?: boolean;
  onToggleGroupByWorkspace?: (next: boolean) => void;
  antigravityProjects?: readonly AntigravityProjectInfo[];
  hostAntigravityProjectId?: string | null;
  hostWorkspaceRoot?: string | null;
  antigravityWorkspaceBindings?: Readonly<Record<string, WorkspaceAntigravityBinding>>;
  layout?: "horizontal" | "vertical";
  showEmptyWorkspaces?: boolean;
  className?: string;
}

const EMPTY_COUNTS: TodoWorkspaceGroupCounts = {
  total: 0,
  pending: 0,
  pendingOnly: 0,
  queued: 0,
  running: 0,
  completed: 0,
  failed: 0,
  cancelled: 0,
};

function formatStatusTooltip(
  counts: TodoWorkspaceGroupCounts,
  t: (zh: string, en: string) => string
): string {
  return `${t("待处理", "Pending")} ${counts.pending} / ${t("运行中", "Running")} ${counts.running} / ${t("已完成", "Completed")} ${counts.completed}`;
}

export function TodoWorkspaceFilterBar({
  todos,
  workspaces,
  activeWorkspaceId,
  filter,
  onChangeFilter,
  groupByWorkspace = false,
  onToggleGroupByWorkspace,
  antigravityProjects,
  hostAntigravityProjectId,
  hostWorkspaceRoot,
  antigravityWorkspaceBindings,
  layout = "horizontal",
  showEmptyWorkspaces = true,
  className = "",
}: TodoWorkspaceFilterBarProps) {
  const { t } = useI18n();

  const totalCounts = useMemo(() => countTodosByStatus(todos), [todos]);

  const groups = useMemo(
    () =>
      groupTodosByWorkspace(todos, workspaces, {
        activeWorkspaceId,
        includeEmptyWorkspaces: showEmptyWorkspaces,
        includeEmptyUnbound: true,
        projects: antigravityProjects,
        hostProjectId: hostAntigravityProjectId,
        hostWorkspaceRoot,
        workspaceBindingsById: antigravityWorkspaceBindings,
      }),
    [
      todos,
      workspaces,
      activeWorkspaceId,
      showEmptyWorkspaces,
      antigravityProjects,
      hostAntigravityProjectId,
      hostWorkspaceRoot,
      antigravityWorkspaceBindings,
    ]
  );

  const { boundGroups, unboundGroup, activeWorkspace, activeWorkspaceGroup } = useMemo(() => {
    const bound = groups.filter((g) => !g.isUnbound && g.workspaceId !== null);
    const unbound = groups.find((g) => g.isUnbound) ?? null;
    const activeGroup = activeWorkspaceId
      ? bound.find((g) => g.workspaceId === activeWorkspaceId) ?? null
      : null;
    const activeWs = activeWorkspaceId
      ? workspaces.find((ws) => ws.id === activeWorkspaceId) ?? activeGroup?.workspace ?? null
      : null;
    return {
      boundGroups: bound,
      unboundGroup: unbound,
      activeWorkspace: activeWs,
      activeWorkspaceGroup: activeGroup,
    };
  }, [groups, workspaces, activeWorkspaceId]);

  const unboundCounts = unboundGroup?.counts ?? EMPTY_COUNTS;
  const activeWsCounts = activeWorkspaceGroup?.counts ?? EMPTY_COUNTS;
  const activeWsAccent = activeWorkspace
    ? activeWorkspaceGroup?.accent ?? getWorkspaceAccent(activeWorkspace.id)
    : null;

  const isAllSelected = filter.mode === "all";
  const isActiveWsSelected = filter.mode === "active_workspace";
  const isUnboundSelected = filter.mode === "unbound";

  const countPillClass = (selected: boolean) =>
    `inline-flex shrink-0 items-center justify-center rounded-full px-1.5 py-[1px] font-mono text-[10px] font-medium ${
      selected
        ? "bg-white/80 text-current dark:bg-zinc-950/60"
        : "bg-zinc-100 text-zinc-500 dark:bg-zinc-800/90 dark:text-zinc-400"
    }`;

  const renderGroupToggle = (fullWidth = false) => {
    if (!onToggleGroupByWorkspace) return null;
    const active = Boolean(groupByWorkspace);
    return (
      <button
        type="button"
        aria-pressed={active}
        onClick={() => onToggleGroupByWorkspace(!active)}
        className={`inline-flex shrink-0 cursor-pointer items-center justify-center gap-1.5 rounded-lg border px-2.5 py-1 text-xs font-medium transition ${
          fullWidth ? "w-full" : ""
        } ${
          active
            ? "border-indigo-300/80 bg-indigo-500/10 text-indigo-700 shadow-2xs dark:border-indigo-500/45 dark:bg-indigo-500/15 dark:text-indigo-200"
            : "border-zinc-200/90 bg-white text-zinc-600 hover:bg-zinc-100 hover:text-zinc-900 dark:border-zinc-800 dark:bg-zinc-900/70 dark:text-zinc-300 dark:hover:bg-zinc-800 dark:hover:text-zinc-100"
        }`}
      >
        <Layers className="h-3.5 w-3.5 shrink-0" />
        <span className="truncate">{t("按工作区分组", "Group by Workspace")}</span>
      </button>
    );
  };

  if (layout === "vertical") {
    const verticalItemBase =
      "group flex w-full cursor-pointer flex-col gap-1 rounded-xl border px-2.5 py-2 text-left transition";
    const verticalNeutralInactive =
      "border-transparent bg-transparent text-zinc-700 hover:border-zinc-200/80 hover:bg-zinc-100/70 dark:text-zinc-300 dark:hover:border-zinc-800 dark:hover:bg-zinc-900/70";
    const verticalNeutralActive =
      "border-indigo-300/80 bg-indigo-50/75 text-indigo-800 shadow-2xs dark:border-indigo-500/45 dark:bg-indigo-500/12 dark:text-indigo-200";

    return (
      <nav
        aria-label={t("工作区范围筛选", "Workspace scope filter")}
        className={`flex flex-col gap-3 ${className}`.trim()}
      >
        {onToggleGroupByWorkspace && (
          <div className="flex flex-col gap-1.5">
            {renderGroupToggle(true)}
          </div>
        )}

        <div className="flex flex-col gap-1">
          <div className="px-1.5 text-[10px] font-semibold tracking-wide text-zinc-400 uppercase dark:text-zinc-500">
            {t("视图范围", "Scope")}
          </div>

          <button
            type="button"
            aria-pressed={isAllSelected}
            title={`${t("全部", "All")}\n${formatStatusTooltip(totalCounts, t)}`}
            onClick={() => onChangeFilter({ mode: "all", workspaceId: null })}
            className={`${verticalItemBase} ${isAllSelected ? verticalNeutralActive : verticalNeutralInactive}`}
          >
            <div className="flex items-center justify-between gap-2">
              <span className="flex min-w-0 items-center gap-2 text-xs font-medium">
                <LayoutGrid className="h-3.5 w-3.5 shrink-0 opacity-80" />
                <span className="truncate">{t("全部", "All")}</span>
              </span>
              <span className="flex shrink-0 items-center gap-1.5">
                {totalCounts.running > 0 && (
                  <span
                    title={t(`运行中 ${totalCounts.running}`, `${totalCounts.running} running`)}
                    className="inline-flex items-center gap-1 rounded-full bg-amber-500/12 px-1.5 py-[1px] font-mono text-[10px] font-medium text-amber-700 dark:bg-amber-500/20 dark:text-amber-300"
                  >
                    <span className="h-1.5 w-1.5 animate-pulse rounded-full bg-amber-500" />
                    {totalCounts.running}
                  </span>
                )}
                <span className={countPillClass(isAllSelected)}>{totalCounts.total}</span>
              </span>
            </div>
            <div className="flex flex-wrap items-center gap-x-2 gap-y-0.5 pl-5.5 text-[10px] text-zinc-500 dark:text-zinc-400">
              <span>{t("待处理", "Pending")} {totalCounts.pending}</span>
              <span>·</span>
              <span className={totalCounts.running > 0 ? "font-medium text-amber-600 dark:text-amber-400" : ""}>
                {t("运行中", "Running")} {totalCounts.running}
              </span>
              <span>·</span>
              <span className={totalCounts.completed > 0 ? "text-emerald-600 dark:text-emerald-400" : ""}>
                {t("已完成", "Completed")} {totalCounts.completed}
              </span>
            </div>
          </button>

          {activeWorkspace && activeWsAccent && (
            <button
              type="button"
              aria-pressed={isActiveWsSelected}
              title={[
                `${t("当前工作区", "Active Workspace")}: ${activeWorkspace.name}`,
                formatStatusTooltip(activeWsCounts, t),
                activeWorkspaceGroup?.pathSummary || undefined,
              ]
                .filter(Boolean)
                .join("\n")}
              onClick={() =>
                onChangeFilter({ mode: "active_workspace", workspaceId: activeWorkspace.id })
              }
              className={`${verticalItemBase} ${
                isActiveWsSelected
                  ? `${activeWsAccent.activeCardClass} ${activeWsAccent.textClass} shadow-2xs`
                  : verticalNeutralInactive
              }`}
            >
              <div className="flex items-center justify-between gap-2">
                <span className="flex min-w-0 items-center gap-2 text-xs font-medium">
                  <span className={`h-2 w-2 shrink-0 rounded-full ${activeWsAccent.dotClass}`} />
                  <span className="truncate">{t("当前工作区", "Active Workspace")}</span>
                </span>
                <span className={countPillClass(isActiveWsSelected)}>{activeWsCounts.total}</span>
              </div>
              <div className="truncate pl-4 text-[10px] opacity-75">{activeWorkspace.name}</div>
            </button>
          )}

          <button
            type="button"
            aria-pressed={isUnboundSelected}
            title={`${t("未绑定（全局）", "Unbound (Global)")}\n${formatStatusTooltip(unboundCounts, t)}`}
            onClick={() => onChangeFilter({ mode: "unbound", workspaceId: null })}
            className={`${verticalItemBase} ${isUnboundSelected ? verticalNeutralActive : verticalNeutralInactive}`}
          >
            <div className="flex items-center justify-between gap-2">
              <span className="flex min-w-0 items-center gap-2 text-xs font-medium">
                <Globe className="h-3.5 w-3.5 shrink-0 opacity-80" />
                <span className="truncate">{t("未绑定（全局）", "Unbound (Global)")}</span>
              </span>
              <span className={countPillClass(isUnboundSelected)}>{unboundCounts.total}</span>
            </div>
            {unboundCounts.total > 0 && (
              <div className="flex flex-wrap items-center gap-x-2 gap-y-0.5 pl-5.5 text-[10px] text-zinc-500 dark:text-zinc-400">
                <span>{t("待处理", "Pending")} {unboundCounts.pending}</span>
                <span>·</span>
                <span className={unboundCounts.running > 0 ? "font-medium text-amber-600 dark:text-amber-400" : ""}>
                  {t("运行中", "Running")} {unboundCounts.running}
                </span>
                <span>·</span>
                <span className={unboundCounts.completed > 0 ? "text-emerald-600 dark:text-emerald-400" : ""}>
                  {t("已完成", "Completed")} {unboundCounts.completed}
                </span>
              </div>
            )}
          </button>
        </div>

        <div className="flex flex-col gap-1">
          <div className="flex items-center justify-between px-1.5 text-[10px] font-semibold tracking-wide text-zinc-400 uppercase dark:text-zinc-500">
            <span>{t("工作区", "Workspaces")}</span>
            <span className="font-mono font-normal">{boundGroups.length}</span>
          </div>

          {boundGroups.length === 0 ? (
            <div className="rounded-lg border border-dashed border-zinc-200/80 px-2.5 py-2 text-[11px] text-zinc-400 dark:border-zinc-800 dark:text-zinc-500">
              {t("暂无已绑定工作区", "No bound workspaces")}
            </div>
          ) : (
            boundGroups.map((group) => {
              const wsId = group.workspaceId!;
              const isSelected = filter.mode === "workspace" && filter.workspaceId === wsId;
              const isMismatch = group.bindingView.projectBindingStatus === "mismatch";
              const warningText = t(group.bindingView.warningZh ?? "", group.bindingView.warningEn ?? "").trim();
              const tooltip = [
                group.bindingView.isActiveWorkspace
                  ? `${group.workspaceName} (${t("当前工作区", "Active")})`
                  : group.workspaceName,
                formatStatusTooltip(group.counts, t),
                group.pathSummary || undefined,
                isMismatch ? warningText || t("项目路径失配", "Project Mismatch") : undefined,
              ]
                .filter(Boolean)
                .join("\n");

              const activeClass = group.accent
                ? `${group.accent.activeCardClass} ${group.accent.textClass} shadow-2xs`
                : verticalNeutralActive;

              return (
                <button
                  key={group.key}
                  type="button"
                  aria-pressed={isSelected}
                  title={tooltip}
                  onClick={() => onChangeFilter({ mode: "workspace", workspaceId: wsId })}
                  className={`${verticalItemBase} ${isSelected ? activeClass : verticalNeutralInactive}`}
                >
                  <div className="flex items-center justify-between gap-2">
                    <span className="flex min-w-0 items-center gap-2 text-xs font-medium">
                      <span
                        className={`h-2 w-2 shrink-0 rounded-full ${group.accent?.dotClass ?? "bg-zinc-400"}`}
                      />
                      <span className="truncate">{group.workspaceName}</span>
                      {isMismatch && (
                        <AlertTriangle
                          aria-label={t("项目路径失配", "Project Mismatch")}
                          className="h-3 w-3 shrink-0 text-amber-500 dark:text-amber-400"
                        />
                      )}
                    </span>
                    <span className="flex shrink-0 items-center gap-1">
                      {group.counts.running > 0 && (
                        <span
                          aria-hidden="true"
                          className="h-1.5 w-1.5 animate-pulse rounded-full bg-amber-500"
                        />
                      )}
                      <span className={countPillClass(isSelected)}>{group.counts.total}</span>
                    </span>
                  </div>

                  {group.pathSummary && (
                    <div className="truncate pl-4 font-mono text-[10px] text-zinc-500 dark:text-zinc-400">
                      {group.pathSummary}
                    </div>
                  )}

                  <div className="flex flex-wrap items-center gap-x-2 gap-y-0.5 pl-4 text-[10px] text-zinc-500 dark:text-zinc-400">
                    <span>{t("待处理", "Pending")} {group.counts.pending}</span>
                    <span>·</span>
                    <span
                      className={
                        group.counts.running > 0 ? "font-medium text-amber-600 dark:text-amber-400" : ""
                      }
                    >
                      {t("运行中", "Running")} {group.counts.running}
                    </span>
                    <span>·</span>
                    <span
                      className={
                        group.counts.completed > 0 ? "text-emerald-600 dark:text-emerald-400" : ""
                      }
                    >
                      {t("已完成", "Completed")} {group.counts.completed}
                    </span>
                  </div>
                </button>
              );
            })
          )}
        </div>
      </nav>
    );
  }

  // Horizontal compact toolbar strip
  const chipBase =
    "inline-flex max-w-full cursor-pointer items-center gap-1.5 rounded-lg border px-2.5 py-1 text-xs font-medium transition";
  const chipInactive =
    "border-zinc-200/80 bg-white/80 text-zinc-600 hover:border-zinc-300 hover:bg-zinc-100/80 hover:text-zinc-900 dark:border-zinc-800 dark:bg-zinc-900/60 dark:text-zinc-300 dark:hover:border-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-100";
  const chipNeutralActive =
    "border-indigo-300/80 bg-indigo-500/10 text-indigo-700 shadow-2xs dark:border-indigo-500/45 dark:bg-indigo-500/15 dark:text-indigo-200";

  return (
    <div
      role="toolbar"
      aria-label={t("工作区范围筛选", "Workspace scope filter")}
      className={`flex flex-wrap items-center justify-between gap-2 ${className}`.trim()}
    >
      <div className="flex min-w-0 flex-1 flex-wrap items-center gap-1.5">
        <button
          type="button"
          aria-pressed={isAllSelected}
          title={`${t("全部", "All")}\n${formatStatusTooltip(totalCounts, t)}`}
          onClick={() => onChangeFilter({ mode: "all", workspaceId: null })}
          className={`${chipBase} ${isAllSelected ? chipNeutralActive : chipInactive}`}
        >
          <LayoutGrid className="h-3.5 w-3.5 shrink-0 opacity-80" />
          <span>{t("全部", "All")}</span>
          <span className={countPillClass(isAllSelected)}>{totalCounts.total}</span>
          {totalCounts.running > 0 && (
            <span
              title={t(`运行中 ${totalCounts.running}`, `${totalCounts.running} running`)}
              className="inline-flex items-center gap-1 rounded-full bg-amber-500/12 px-1.5 py-[1px] font-mono text-[10px] font-medium text-amber-700 dark:bg-amber-500/20 dark:text-amber-300"
            >
              <span className="h-1.5 w-1.5 animate-pulse rounded-full bg-amber-500" />
              {totalCounts.running}
            </span>
          )}
        </button>

        {activeWorkspace && activeWsAccent && (
          <button
            type="button"
            aria-pressed={isActiveWsSelected}
            title={[
              `${t("当前工作区", "Active Workspace")}: ${activeWorkspace.name}`,
              formatStatusTooltip(activeWsCounts, t),
              activeWorkspaceGroup?.pathSummary || undefined,
            ]
              .filter(Boolean)
              .join("\n")}
            onClick={() =>
              onChangeFilter({ mode: "active_workspace", workspaceId: activeWorkspace.id })
            }
            className={`${chipBase} ${
              isActiveWsSelected
                ? `${activeWsAccent.borderClass} ${activeWsAccent.softBgClass} ${activeWsAccent.textClass} shadow-2xs`
                : chipInactive
            }`}
          >
            <span className={`h-2 w-2 shrink-0 rounded-full ${activeWsAccent.dotClass}`} />
            <span>{t("当前工作区", "Active Workspace")}</span>
            <span className="max-w-[96px] truncate text-[11px] font-normal opacity-75">
              {activeWorkspace.name}
            </span>
            <span className={countPillClass(isActiveWsSelected)}>{activeWsCounts.total}</span>
          </button>
        )}

        <button
          type="button"
          aria-pressed={isUnboundSelected}
          title={`${t("未绑定（全局）", "Unbound (Global)")}\n${formatStatusTooltip(unboundCounts, t)}`}
          onClick={() => onChangeFilter({ mode: "unbound", workspaceId: null })}
          className={`${chipBase} ${isUnboundSelected ? chipNeutralActive : chipInactive}`}
        >
          <Globe className="h-3.5 w-3.5 shrink-0 opacity-80" />
          <span>{t("未绑定（全局）", "Unbound (Global)")}</span>
          <span className={countPillClass(isUnboundSelected)}>{unboundCounts.total}</span>
        </button>

        {boundGroups.length > 0 && (
          <span
            aria-hidden="true"
            className="mx-0.5 hidden h-4 w-px bg-zinc-200 sm:inline-block dark:bg-zinc-800"
          />
        )}

        {boundGroups.map((group) => {
          const wsId = group.workspaceId!;
          const isSelected = filter.mode === "workspace" && filter.workspaceId === wsId;
          const isMismatch = group.bindingView.projectBindingStatus === "mismatch";
          const warningText = t(group.bindingView.warningZh ?? "", group.bindingView.warningEn ?? "").trim();
          const tooltip = [
            group.bindingView.isActiveWorkspace
              ? `${group.workspaceName} (${t("当前工作区", "Active")})`
              : group.workspaceName,
            formatStatusTooltip(group.counts, t),
            group.pathSummary || undefined,
            isMismatch ? warningText || t("项目路径失配", "Project Mismatch") : undefined,
          ]
            .filter(Boolean)
            .join("\n");

          const selectedClass = group.accent
            ? `${group.accent.borderClass} ${group.accent.softBgClass} ${group.accent.textClass} shadow-2xs`
            : chipNeutralActive;

          return (
            <button
              key={group.key}
              type="button"
              aria-pressed={isSelected}
              title={tooltip}
              onClick={() => onChangeFilter({ mode: "workspace", workspaceId: wsId })}
              className={`${chipBase} ${isSelected ? selectedClass : chipInactive}`}
            >
              <span
                className={`h-2 w-2 shrink-0 rounded-full ${group.accent?.dotClass ?? "bg-zinc-400"}`}
              />
              <span className="max-w-[140px] truncate">{group.workspaceName}</span>
              {isMismatch && (
                <AlertTriangle
                  aria-label={t("项目路径失配", "Project Mismatch")}
                  className="h-3 w-3 shrink-0 text-amber-500 dark:text-amber-400"
                />
              )}
              <span className={countPillClass(isSelected)}>{group.counts.total}</span>
            </button>
          );
        })}
      </div>

      {onToggleGroupByWorkspace && <div className="shrink-0">{renderGroupToggle(false)}</div>}
    </div>
  );
}
