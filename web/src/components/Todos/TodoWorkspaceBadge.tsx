import { useMemo, type MouseEvent } from "react";
import { AlertTriangle, Globe, Link2 } from "lucide-react";
import { useI18n } from "../../i18n";
import type {
  AntigravityProjectInfo,
  TodoItemWithWorkspace,
  Workspace,
  WorkspaceAntigravityBinding,
} from "../../types";
import { resolveTodoWorkspaceBindingView } from "../../utils/todoWorkspace";

export interface TodoWorkspaceBadgeProps {
  todo: Pick<TodoItemWithWorkspace, "id" | "workspace_id" | "workspace" | "workspace_binding">;
  workspaces: readonly Workspace[];
  activeWorkspaceId?: string | null;
  antigravityProjects?: readonly AntigravityProjectInfo[];
  hostAntigravityProjectId?: string | null;
  hostWorkspaceRoot?: string | null;
  antigravityWorkspaceBindings?: Readonly<Record<string, WorkspaceAntigravityBinding>>;
  /** Called when user clicks the workspace badge to switch/jump to that workspace */
  onSelectWorkspace?: (workspaceId: string) => void;
  /** Called when user clicks to open the rebind/unbind modal */
  onRequestBind?: () => void;
  compact?: boolean;
  showPathHint?: boolean;
  className?: string;
}

export function TodoWorkspaceBadge({
  todo,
  workspaces,
  activeWorkspaceId,
  antigravityProjects,
  hostAntigravityProjectId,
  hostWorkspaceRoot,
  antigravityWorkspaceBindings,
  onSelectWorkspace,
  onRequestBind,
  compact = false,
  showPathHint = true,
  className = "",
}: TodoWorkspaceBadgeProps) {
  const { t } = useI18n();

  const view = useMemo(
    () =>
      resolveTodoWorkspaceBindingView(todo, {
        workspaces,
        activeWorkspaceId,
        projects: antigravityProjects,
        hostProjectId: hostAntigravityProjectId,
        hostWorkspaceRoot,
        workspaceBindingsById: antigravityWorkspaceBindings,
      }),
    [
      todo,
      workspaces,
      activeWorkspaceId,
      antigravityProjects,
      hostAntigravityProjectId,
      hostWorkspaceRoot,
      antigravityWorkspaceBindings,
    ]
  );

  const chipPadding = compact ? "px-1.5 py-0.5 text-[10px] leading-tight gap-1" : "px-2 py-0.5 text-[11px] leading-4 gap-1.5";
  const iconSize = compact ? "h-2.5 w-2.5" : "h-3 w-3";

  if (!view.isBound || !view.workspaceId) {
    const unboundLabel = compact ? t("全局", "Global") : t("未绑定（全局）", "Unbound (Global)");
    const unboundBaseClass = `inline-flex max-w-full min-w-0 items-center rounded-full border border-zinc-200/90 bg-zinc-100/80 font-medium text-zinc-600 dark:border-zinc-700/80 dark:bg-zinc-800/75 dark:text-zinc-300 ${chipPadding} ${className}`.trim();

    if (onRequestBind) {
      const bindHint = t("点击绑定工作区", "Click to bind a workspace");
      return (
        <button
          type="button"
          onClick={(e) => {
            e.stopPropagation();
            onRequestBind();
          }}
          title={bindHint}
          aria-label={`${unboundLabel} — ${bindHint}`}
          className={`${unboundBaseClass} cursor-pointer transition hover:border-indigo-300 hover:bg-indigo-50/70 hover:text-indigo-700 dark:hover:border-indigo-500/50 dark:hover:bg-indigo-500/15 dark:hover:text-indigo-300`}
        >
          <Globe className={`${iconSize} shrink-0 opacity-80`} />
          <span className="truncate">{unboundLabel}</span>
        </button>
      );
    }

    return (
      <span title={t(view.statusLabelZh, view.statusLabelEn)} className={unboundBaseClass}>
        <Globe className={`${iconSize} shrink-0 opacity-80`} />
        <span className="truncate">{unboundLabel}</span>
      </span>
    );
  }

  const boundWorkspaceId = view.workspaceId;
  const accent = view.accent;
  const statusLabel = t(view.statusLabelZh, view.statusLabelEn);
  const warningText = t(view.warningZh ?? "", view.warningEn ?? "").trim();
  const hasMismatch = view.projectBindingStatus === "mismatch";
  const showWarning = hasMismatch || view.hasWarning;
  const shouldShowPath = !compact && showPathHint && Boolean(view.pathSummary);

  const tooltipLines = [
    view.isActiveWorkspace
      ? `${view.workspaceName} (${t("当前工作区", "Active workspace")})`
      : view.workspaceName,
    view.normalizedRootPath || undefined,
    statusLabel,
    warningText || undefined,
  ].filter(Boolean);
  const mainTooltip = tooltipLines.join("\n");

  const warningTooltip = [
    statusLabel,
    warningText || undefined,
    onRequestBind ? t("点击改绑或修复工作区绑定", "Click to rebind or fix workspace binding") : undefined,
  ]
    .filter(Boolean)
    .join("\n");

  const accentClasses = accent
    ? `${accent.borderClass} ${accent.softBgClass} ${accent.textClass}`
    : "border-zinc-300/80 bg-zinc-100 text-zinc-700 dark:border-zinc-700 dark:bg-zinc-800 dark:text-zinc-200";
  const dotClass = accent?.dotClass ?? "bg-zinc-400";
  const activeRingClass = view.isActiveWorkspace
    ? "ring-1 ring-inset ring-current/25 shadow-2xs"
    : "";

  const isMainInteractive = Boolean(onSelectWorkspace || onRequestBind);
  const mainChipClass = `inline-flex max-w-full min-w-0 items-center rounded-full border font-medium transition ${chipPadding} ${accentClasses} ${activeRingClass} ${
    isMainInteractive
      ? "cursor-pointer hover:brightness-95 dark:hover:brightness-110"
      : ""
  }`.trim();

  const handleMainClick = (e: MouseEvent<HTMLButtonElement>) => {
    e.stopPropagation();
    if (onSelectWorkspace) {
      onSelectWorkspace(boundWorkspaceId);
    } else if (onRequestBind) {
      onRequestBind();
    }
  };

  const mainContent = (
    <>
      <span
        aria-hidden="true"
        className={`shrink-0 rounded-full ${compact ? "h-1.5 w-1.5" : "h-2 w-2"} ${dotClass} ${
          view.isActiveWorkspace
            ? "ring-2 ring-offset-1 ring-offset-white ring-current/40 dark:ring-offset-zinc-900"
            : ""
        }`}
      />
      <span className={`truncate font-medium ${compact ? "max-w-[110px]" : "max-w-[160px]"}`}>
        {view.workspaceName}
      </span>
      {shouldShowPath && (
        <span className="max-w-[130px] truncate font-mono text-[10px] font-normal opacity-75">
          {view.pathSummary}
        </span>
      )}
    </>
  );

  const rebindLabel = t("改绑或解绑工作区", "Rebind or unbind workspace");
  const warningLabel = hasMismatch ? t("项目失配", "Mismatch") : t("绑定告警", "Warning");
  const warningPillClass = `inline-flex shrink-0 items-center rounded-full border border-amber-300/80 bg-amber-500/12 font-medium text-amber-800 dark:border-amber-500/45 dark:bg-amber-500/20 dark:text-amber-300 ${
    compact ? "p-0.5 text-[10px]" : "gap-1 px-1.5 py-0.5 text-[10px] leading-tight"
  }`;

  return (
    <span className={`inline-flex max-w-full min-w-0 items-center gap-1 ${className}`.trim()}>
      {isMainInteractive ? (
        <button
          type="button"
          onClick={handleMainClick}
          title={mainTooltip}
          aria-label={
            onSelectWorkspace
              ? t(`切换到工作区 ${view.workspaceName}`, `Switch to workspace ${view.workspaceName}`)
              : `${view.workspaceName} — ${rebindLabel}`
          }
          className={mainChipClass}
        >
          {mainContent}
        </button>
      ) : (
        <span title={mainTooltip} className={mainChipClass}>
          {mainContent}
        </span>
      )}

      {showWarning &&
        (onRequestBind ? (
          <button
            type="button"
            onClick={(e) => {
              e.stopPropagation();
              onRequestBind();
            }}
            title={warningTooltip}
            aria-label={`${warningLabel}: ${warningText || statusLabel}`}
            className={`${warningPillClass} cursor-pointer transition hover:bg-amber-500/20 dark:hover:bg-amber-500/30`}
          >
            <AlertTriangle className={`${iconSize} shrink-0`} />
            {!compact && <span>{warningLabel}</span>}
          </button>
        ) : (
          <span title={warningTooltip} className={warningPillClass}>
            <AlertTriangle className={`${iconSize} shrink-0`} />
            {!compact && <span>{warningLabel}</span>}
          </span>
        ))}

      {onSelectWorkspace && onRequestBind && (
        <button
          type="button"
          onClick={(e) => {
            e.stopPropagation();
            onRequestBind();
          }}
          title={rebindLabel}
          aria-label={rebindLabel}
          className={`inline-flex shrink-0 cursor-pointer items-center justify-center rounded-full border border-zinc-200/80 bg-white/80 text-zinc-500 transition hover:border-indigo-300 hover:bg-indigo-50/70 hover:text-indigo-600 dark:border-zinc-700/80 dark:bg-zinc-900/70 dark:text-zinc-400 dark:hover:border-indigo-500/50 dark:hover:bg-indigo-500/15 dark:hover:text-indigo-300 ${
            compact ? "h-4.5 w-4.5" : "h-5.5 w-5.5"
          }`}
        >
          <Link2 className={compact ? "h-2.5 w-2.5" : "h-3 w-3"} />
        </button>
      )}
    </span>
  );
}
