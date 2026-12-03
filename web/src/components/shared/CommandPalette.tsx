import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import {
  BarChart3,
  BookOpen,
  Check,
  CheckSquare,
  Command,
  CornerDownLeft,
  FolderKanban,
  GitBranch,
  History,
  Keyboard,
  Languages,
  MessageSquare,
  MessagesSquare,
  Moon,
  Plug,
  RefreshCw,
  Search,
  Sparkles,
  Sun,
  X,
} from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import { formatWorkspacePathSummary, getWorkspaceAccent } from "../../state/workspaceSync";
import type { ConsoleTab } from "../../types";
import {
  CONSOLE_TABS,
  filterAndGroupCommandItems,
  type CommandPaletteCategory,
  type CommandPaletteItem,
} from "../../utils/keyboardNav";
import { resolveReadableTaskTitle } from "../../utils/taskTitle";
import { TASK_STATUS_META } from "./StatusBadges";

export type CommandPaletteMode = "commands" | "shortcuts";

interface CommandPaletteProps {
  open: boolean;
  mode: CommandPaletteMode;
  onModeChange: (mode: CommandPaletteMode) => void;
  onClose: () => void;
  store: LokiroStore;
}

interface ActionableCommandItem extends CommandPaletteItem {
  icon: ReactNode;
  secondaryLabel?: string;
  onSelect: (opts?: { shiftKey?: boolean }) => void;
  onSecondary?: () => void;
}

const TAB_META: Record<
  ConsoleTab,
  { zh: string; en: string; Icon: typeof GitBranch; keywords: string[] }
> = {
  board: { zh: "任务板", en: "Board", Icon: GitBranch, keywords: ["dag", "tree", "kanban", "tasks", "任务树", "看板"] },
  sessions: { zh: "会话", en: "Sessions", Icon: MessagesSquare, keywords: ["chat", "workbench", "workspace", "对话", "工作台"] },
  dashboard: { zh: "看板", en: "Dashboard", Icon: BarChart3, keywords: ["telemetry", "tokens", "cost", "cache", "统计", "仪表盘"] },
  approvals: { zh: "审批", en: "Approvals", Icon: CheckSquare, keywords: ["review", "gate", "handoff", "验收", "队列"] },
  context: { zh: "上下文", en: "Context", Icon: BookOpen, keywords: ["docs", "master", "proposals", "文档", "规范"] },
  discussions: { zh: "讨论", en: "Discussions", Icon: MessageSquare, keywords: ["channels", "conflict", "messages", "频道", "协同"] },
  connectors: { zh: "连接器", en: "Connectors", Icon: Plug, keywords: ["mcp", "runtime", "provider", "profile", "配置"] },
  replay: { zh: "回放", en: "Replay", Icon: History, keywords: ["timeline", "audit", "events", "时间轴", "审计"] },
};

export function CommandPalette({ open, mode, onModeChange, onClose, store }: CommandPaletteProps) {
  const { t, locale, toggleLocale, taskStatusLabel } = useI18n();
  const [query, setQuery] = useState("");
  const [activeIndex, setActiveIndex] = useState(0);
  const inputRef = useRef<HTMLInputElement | null>(null);
  const itemRefs = useRef<Map<string, HTMLDivElement>>(new Map());

  useEffect(() => {
    if (!open) return;
    setQuery("");
    setActiveIndex(0);
    if (mode === "commands") {
      const timer = window.setTimeout(() => inputRef.current?.focus(), 0);
      return () => window.clearTimeout(timer);
    }
  }, [open, mode]);

  const allItems = useMemo<ActionableCommandItem[]>(() => {
    const items: ActionableCommandItem[] = [];

    // 1. Tasks in active workspace
    for (const task of store.tasks) {
      const resolved = resolveReadableTaskTitle(task);
      const statusMeta = TASK_STATUS_META[task.status] ?? TASK_STATUS_META.backlog;
      const statusText = taskStatusLabel(task.status, true);
      const urgencyBoost =
        task.status === "in_review"
          ? 25
          : task.status === "running" || task.status === "claimed"
          ? 18
          : task.status === "failed" || task.status === "blocked"
          ? 12
          : 0;
      items.push({
        id: `task:${task.id}`,
        category: "task",
        title: resolved.displayTitle,
        subtitle: `${statusText} · #${task.id.slice(0, 8)}${task.description ? ` · ${task.description.slice(0, 60)}` : ""}`,
        keywords: [
          task.id,
          task.title,
          resolved.fullTitle,
          task.status,
          statusText,
          task.preferred_provider ?? "",
          ...(task.write_scope ?? []),
        ].filter(Boolean),
        badge: statusText,
        priority: (task.priority ?? 0) + urgencyBoost,
        icon: <span className={`h-2 w-2 rounded-full ${statusMeta.dotClass}`} />,
        secondaryLabel: t("会话", "Session"),
        onSelect: (opts) => {
          store.navigateToTask(task.id, opts?.shiftKey ? "sessions" : "board");
          onClose();
        },
        onSecondary: () => {
          store.navigateToTask(task.id, "sessions");
          onClose();
        },
      });
    }

    // 2. Navigation Tabs (Alt+1..Alt+8)
    CONSOLE_TABS.forEach((tabId, index) => {
      const meta = TAB_META[tabId];
      const Icon = meta.Icon;
      const badge =
        tabId === "approvals" && store.pendingApprovalsCount > 0
          ? String(store.pendingApprovalsCount)
          : tabId === "context" && store.pendingProposalsCount > 0
          ? String(store.pendingProposalsCount)
          : undefined;
      items.push({
        id: `tab:${tabId}`,
        category: "tab",
        title: `${t(meta.zh, meta.en)}`,
        subtitle: t(`切换到「${meta.zh}」视图`, `Switch to ${meta.en} view`),
        keywords: [tabId, meta.zh, meta.en, ...meta.keywords],
        shortcut: `Alt+${index + 1}`,
        badge,
        priority: store.activeTab === tabId ? 10 : 8 - index,
        icon: <Icon className="h-3.5 w-3.5 text-zinc-500 dark:text-zinc-400" />,
        onSelect: () => {
          store.setActiveTab(tabId);
          onClose();
        },
      });
    });

    // 3. Workspaces
    for (const ws of store.workspaces) {
      const isActive = ws.id === store.activeWorkspaceId;
      const accent = getWorkspaceAccent(ws.id);
      const summary = store.workspaceSummaries[ws.id];
      const pathSummary = formatWorkspacePathSummary(ws.root_path, 3);
      items.push({
        id: `ws:${ws.id}`,
        category: "workspace",
        title: ws.name,
        subtitle: `${pathSummary}${summary ? ` · ${t(`${summary.totalTasks} 任务`, `${summary.totalTasks} tasks`)}` : ""}`,
        keywords: [ws.id, ws.name, ws.root_path, ws.description ?? ""].filter(Boolean),
        badge: isActive ? t("当前", "Active") : undefined,
        priority: isActive ? 20 : 5,
        icon: isActive ? (
          <Check className={`h-3.5 w-3.5 ${accent.textClass}`} />
        ) : (
          <span className={`h-2 w-2 rounded-full ${accent.dotClass}`} />
        ),
        onSelect: () => {
          void store.selectWorkspace(ws.id);
          onClose();
        },
      });
    }

    // 4. Quick Actions
    items.push({
      id: "action:pending-approvals",
      category: "action",
      title: t("查看待审批队列", "Review Pending Approvals"),
      subtitle:
        store.pendingApprovalsCount > 0
          ? t(`当前有 ${store.pendingApprovalsCount} 项待人工审批`, `${store.pendingApprovalsCount} pending approval(s) waiting`)
          : t("打开审批队列查看全部历史", "Open approvals queue"),
      keywords: ["approvals", "review", "pending", "审批", "验收", "待处理"],
      badge: store.pendingApprovalsCount > 0 ? String(store.pendingApprovalsCount) : undefined,
      priority: store.pendingApprovalsCount > 0 ? 30 : 12,
      icon: <CheckSquare className="h-3.5 w-3.5 text-violet-500" />,
      onSelect: () => {
        store.setActiveTab("approvals");
        onClose();
      },
    });

    items.push({
      id: "action:toggle-theme",
      category: "action",
      title: store.theme === "dark" ? t("切换为浅色主题", "Switch to Light Theme") : t("切换为深色主题", "Switch to Dark Theme"),
      subtitle: t("立即切换控制台明暗外观", "Toggle console appearance"),
      keywords: ["theme", "dark", "light", "appearance", "主题", "深色", "浅色"],
      priority: 10,
      icon: store.theme === "dark" ? <Sun className="h-3.5 w-3.5 text-amber-500" /> : <Moon className="h-3.5 w-3.5 text-indigo-500" />,
      onSelect: () => {
        store.toggleTheme();
        onClose();
      },
    });

    items.push({
      id: "action:toggle-locale",
      category: "action",
      title: locale === "zh" ? "Switch Language to English" : "切换界面语言为中文",
      subtitle: locale === "zh" ? "当前：简体中文" : "Current: English",
      keywords: ["language", "locale", "chinese", "english", "语言", "中文", "英文", "i18n"],
      priority: 9,
      icon: <Languages className="h-3.5 w-3.5 text-sky-500" />,
      onSelect: () => {
        toggleLocale();
        onClose();
      },
    });

    items.push({
      id: "action:shortcuts",
      category: "action",
      title: t("打开快捷键速查", "Open Keyboard Shortcuts"),
      subtitle: t("查看全局导航、编辑保存、任务树与回放快捷键", "View all navigation, editor, tree, and replay shortcuts"),
      keywords: ["shortcuts", "keyboard", "help", "hotkeys", "快捷键", "帮助"],
      shortcut: "?",
      priority: 8,
      icon: <Keyboard className="h-3.5 w-3.5 text-indigo-500" />,
      onSelect: () => {
        onModeChange("shortcuts");
      },
    });

    if (store.backendMode === "offline-demo") {
      items.push({
        id: "action:reconnect",
        category: "action",
        title: t("重新连接 Lokiro 后端服务", "Reconnect to Lokiro Server"),
        subtitle: t("尝试退出本地演示模式并连接实时服务", "Retry connecting to local /api/v1 backend"),
        keywords: ["reconnect", "connect", "server", "retry", "重连", "服务"],
        priority: 15,
        icon: <RefreshCw className="h-3.5 w-3.5 text-amber-500" />,
        onSelect: () => {
          void store.connectOrRetry();
          onClose();
        },
      });
    } else {
      items.push({
        id: "action:refresh-summaries",
        category: "action",
        title: t("刷新所有工作区状态摘要", "Refresh Workspace Summaries"),
        subtitle: t("重新同步各工作区的任务与待审批计数", "Re-sync task and pending approval counters"),
        keywords: ["refresh", "sync", "workspaces", "刷新", "同步"],
        priority: 6,
        icon: <RefreshCw className="h-3.5 w-3.5 text-zinc-500" />,
        onSelect: () => {
          void store.refreshWorkspaceSummaries({ includeWorkspaceList: true });
          onClose();
        },
      });
    }

    return items;
  }, [locale, onClose, onModeChange, store, t, taskStatusLabel, toggleLocale]);

  const groups = useMemo(() => {
    const hasQuery = query.trim().length > 0;
    return filterAndGroupCommandItems(allItems, query, {
      categoryOrder: hasQuery ? ["task", "workspace", "tab", "action"] : ["tab", "action", "task", "workspace"],
      maxPerCategory: hasQuery ? undefined : { task: 8, workspace: 6 },
    });
  }, [allItems, query]);

  const flatItems = useMemo(() => groups.flatMap((g) => g.items), [groups]);

  useEffect(() => {
    setActiveIndex(0);
  }, [query, mode]);

  useEffect(() => {
    if (flatItems.length === 0) return;
    if (activeIndex >= flatItems.length) {
      setActiveIndex(flatItems.length - 1);
    }
  }, [activeIndex, flatItems.length]);

  useEffect(() => {
    const active = flatItems[activeIndex];
    if (!active) return;
    itemRefs.current.get(active.id)?.scrollIntoView({ block: "nearest" });
  }, [activeIndex, flatItems]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        onClose();
        return;
      }
      if (mode !== "commands") return;
      if (e.key === "ArrowDown") {
        e.preventDefault();
        if (flatItems.length > 0) {
          setActiveIndex((idx) => (idx + 1) % flatItems.length);
        }
        return;
      }
      if (e.key === "ArrowUp") {
        e.preventDefault();
        if (flatItems.length > 0) {
          setActiveIndex((idx) => (idx - 1 + flatItems.length) % flatItems.length);
        }
        return;
      }
      if (e.key === "Enter" && !e.isComposing) {
        const targetItem = flatItems[activeIndex];
        if (!targetItem) return;
        e.preventDefault();
        targetItem.onSelect({ shiftKey: e.shiftKey });
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [activeIndex, flatItems, mode, onClose, open]);

  if (!open) return null;

  const categoryLabel = (cat: CommandPaletteCategory) => {
    switch (cat) {
      case "task":
        return t("任务", "Tasks");
      case "workspace":
        return t("工作区", "Workspaces");
      case "tab":
        return t("页面标签", "Pages");
      case "action":
        return t("快捷操作", "Quick Actions");
    }
  };

  const shortcutSections = [
    {
      title: t("全局导航", "Global Navigation"),
      rows: [
        { keys: ["Ctrl/⌘", "K"], desc: t("打开 / 关闭命令面板", "Toggle Command Palette") },
        { keys: ["Alt", "1–8"], desc: t("快速切换 8 个主标签页", "Switch across 8 main tabs") },
        { keys: ["?"], desc: t("打开快捷键速查表", "Open Shortcuts Cheatsheet") },
        { keys: ["Esc"], desc: t("关闭当前弹窗、下拉或面板", "Close modal, dropdown, or drawer") },
      ],
    },
    {
      title: t("表单、审批与对话", "Forms, Approvals & Chat"),
      rows: [
        { keys: ["Ctrl/⌘", "S"], desc: t("保存任务详情或上下文文档", "Save task drawer or context doc") },
        { keys: ["Ctrl/⌘", "Enter"], desc: t("弹窗提交 / 审批快捷批准", "Submit modal / quick approve") },
        { keys: ["Shift", "Enter"], desc: t("命令面板会话打开 / 讨论换行", "Open task in Sessions / newline") },
      ],
    },
    {
      title: t("任务树与画布", "Task Tree & Canvas"),
      rows: [
        { keys: ["↑", "↓"], desc: t("按可见树序切换选中任务", "Traverse visible tree nodes") },
        { keys: ["Ctrl/⌘", "滚轮"], desc: t("水平分支树画布缩放 (60%–130%)", "Zoom horizontal tree (60%–130%)") },
        { keys: [t("拖拽空白", "Drag Canvas")], desc: t("平移分支树画布视口", "Pan horizontal tree canvas") },
      ],
    },
    {
      title: t("时间轴回放", "Timeline Replay"),
      rows: [
        { keys: ["Space"], desc: t("播放 / 暂停事件回放", "Play / pause timeline replay") },
        { keys: ["←", "→"], desc: t("单步后退 / 前进", "Step backward / forward") },
        { keys: ["Home", "End"], desc: t("跳转到起点 / 最新事件", "Jump to start / latest event") },
      ],
    },
  ];

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-label={mode === "commands" ? t("命令面板", "Command Palette") : t("快捷键速查", "Keyboard Shortcuts")}
      className="fixed inset-0 z-50 flex items-start justify-center bg-zinc-950/55 px-4 pt-[10vh] backdrop-blur-xs"
      onClick={onClose}
    >
      <div
        onClick={(e) => e.stopPropagation()}
        className="flex max-h-[76vh] w-full max-w-xl flex-col overflow-hidden rounded-2xl border border-zinc-200/90 bg-white shadow-2xl dark:border-zinc-800 dark:bg-zinc-900"
      >
        {mode === "commands" ? (
          <>
            {/* Search Header */}
            <div className="flex items-center gap-2.5 border-b border-zinc-200/80 px-4 py-3 dark:border-zinc-800">
              <Search className="h-4 w-4 shrink-0 text-zinc-400" />
              <input
                ref={inputRef}
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                placeholder={t(
                  "搜索任务、工作区、标签页或快捷操作...",
                  "Search tasks, workspaces, pages, or quick actions..."
                )}
                className="flex-1 bg-transparent text-sm text-zinc-900 outline-none placeholder:text-zinc-400 dark:text-zinc-100"
              />
              {query && (
                <button
                  type="button"
                  onClick={() => setQuery("")}
                  aria-label={t("清空搜索", "Clear search")}
                  className="rounded-md p-1 text-zinc-400 transition hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
                >
                  <X className="h-3.5 w-3.5" />
                </button>
              )}
              <button
                type="button"
                onClick={() => onModeChange("shortcuts")}
                title={t("查看快捷键速查 (?)", "Keyboard shortcuts (?)")}
                className="inline-flex items-center gap-1 rounded-lg border border-zinc-200 px-2 py-1 text-[11px] font-medium text-zinc-500 transition hover:bg-zinc-100 hover:text-zinc-800 dark:border-zinc-800 dark:text-zinc-400 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
              >
                <Keyboard className="h-3 w-3" />
                <span>?</span>
              </button>
            </div>

            {/* Grouped Results */}
            <div className="flex-1 overflow-y-auto p-2">
              {groups.length === 0 ? (
                <div className="flex flex-col items-center justify-center py-12 text-center">
                  <Sparkles className="mb-2 h-6 w-6 text-zinc-300 dark:text-zinc-700" />
                  <p className="text-xs font-medium text-zinc-600 dark:text-zinc-300">
                    {t("没有匹配的命令或任务", "No matching commands or tasks")}
                  </p>
                  <p className="mt-1 text-[11px] text-zinc-400">
                    {t("尝试输入任务关键词、工作区名称或页面英文名", "Try another task keyword, workspace name, or tab name")}
                  </p>
                </div>
              ) : (
                <div className="space-y-3">
                  {groups.map((group) => (
                    <div key={group.category}>
                      <div className="flex items-center justify-between px-2.5 pb-1 text-[10px] font-semibold uppercase tracking-wider text-zinc-400">
                        <span>{categoryLabel(group.category)}</span>
                        <span className="font-mono">{group.items.length}</span>
                      </div>
                      <div className="space-y-0.5">
                        {group.items.map((item) => {
                          const flatIdx = flatItems.indexOf(item);
                          const isActive = flatIdx === activeIndex;
                          return (
                            <div
                              key={item.id}
                              ref={(el) => {
                                if (el) itemRefs.current.set(item.id, el);
                                else itemRefs.current.delete(item.id);
                              }}
                              role="option"
                              aria-selected={isActive}
                              onMouseEnter={() => setActiveIndex(flatIdx)}
                              onClick={() => item.onSelect({ shiftKey: false })}
                              className={`flex cursor-pointer items-center justify-between gap-2.5 rounded-xl px-2.5 py-2 transition ${
                                isActive
                                  ? "bg-indigo-500/12 text-zinc-900 dark:bg-indigo-500/20 dark:text-zinc-50"
                                  : "text-zinc-700 hover:bg-zinc-100/80 dark:text-zinc-200 dark:hover:bg-zinc-800/70"
                              }`}
                            >
                              <div className="flex min-w-0 flex-1 items-center gap-2.5">
                                <span className="flex h-6 w-6 shrink-0 items-center justify-center rounded-lg bg-zinc-100/90 dark:bg-zinc-800/90">
                                  {item.icon}
                                </span>
                                <div className="min-w-0 flex-1">
                                  <div className="flex items-center gap-1.5">
                                    <span className="truncate text-xs font-medium">{item.title}</span>
                                    {item.badge && (
                                      <span className="shrink-0 rounded-full bg-zinc-200/80 px-1.5 py-0.25 text-[10px] font-medium text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300">
                                        {item.badge}
                                      </span>
                                    )}
                                  </div>
                                  {item.subtitle && (
                                    <p className="truncate text-[11px] text-zinc-400 dark:text-zinc-400">{item.subtitle}</p>
                                  )}
                                </div>
                              </div>

                              <div className="flex shrink-0 items-center gap-1.5">
                                {item.secondaryLabel && item.onSecondary && (
                                  <button
                                    type="button"
                                    onClick={(e) => {
                                      e.stopPropagation();
                                      item.onSecondary?.();
                                    }}
                                    title={t("在会话工作台打开 (Shift+Enter)", "Open in Sessions (Shift+Enter)")}
                                    className={`rounded-md border px-1.5 py-0.5 text-[10px] font-medium transition ${
                                      isActive
                                        ? "border-indigo-300/80 bg-white/80 text-indigo-700 hover:bg-white dark:border-indigo-500/40 dark:bg-zinc-900 dark:text-indigo-300"
                                        : "border-zinc-200/80 text-zinc-500 hover:border-zinc-300 hover:text-zinc-800 dark:border-zinc-700 dark:text-zinc-400"
                                    }`}
                                  >
                                    {item.secondaryLabel}
                                  </button>
                                )}
                                {item.shortcut && (
                                  <kbd className="rounded-md border border-zinc-200 bg-zinc-50 px-1.5 py-0.5 font-mono text-[10px] text-zinc-500 dark:border-zinc-700 dark:bg-zinc-800 dark:text-zinc-300">
                                    {item.shortcut}
                                  </kbd>
                                )}
                                {isActive && (
                                  <CornerDownLeft className="h-3.5 w-3.5 text-indigo-500" />
                                )}
                              </div>
                            </div>
                          );
                        })}
                      </div>
                    </div>
                  ))}
                </div>
              )}
            </div>

            {/* Footer Hints */}
            <div className="flex flex-wrap items-center justify-between gap-2 border-t border-zinc-200/80 bg-zinc-50/80 px-4 py-2 text-[10px] text-zinc-500 dark:border-zinc-800 dark:bg-zinc-950/60 dark:text-zinc-400">
              <div className="flex flex-wrap items-center gap-3">
                <span className="inline-flex items-center gap-1">
                  <kbd className="rounded border border-zinc-200 bg-white px-1 font-mono dark:border-zinc-700 dark:bg-zinc-900">↑↓</kbd>
                  {t("选择", "Navigate")}
                </span>
                <span className="inline-flex items-center gap-1">
                  <kbd className="rounded border border-zinc-200 bg-white px-1 font-mono dark:border-zinc-700 dark:bg-zinc-900">Enter</kbd>
                  {t("打开", "Open")}
                </span>
                <span className="inline-flex items-center gap-1">
                  <kbd className="rounded border border-zinc-200 bg-white px-1 font-mono dark:border-zinc-700 dark:bg-zinc-900">Shift+Enter</kbd>
                  {t("任务会话", "Task Session")}
                </span>
              </div>
              <span className="inline-flex items-center gap-1 font-mono text-zinc-400">
                <FolderKanban className="h-3 w-3" />
                {store.activeWorkspace?.name ?? "Lokiro"}
              </span>
            </div>
          </>
        ) : (
          <>
            {/* Shortcuts Cheatsheet Header */}
            <div className="flex items-center justify-between border-b border-zinc-200/80 px-4 py-3 dark:border-zinc-800">
              <div className="flex items-center gap-2">
                <span className="flex h-7 w-7 items-center justify-center rounded-lg bg-indigo-500/12 text-indigo-600 dark:text-indigo-300">
                  <Keyboard className="h-4 w-4" />
                </span>
                <div>
                  <h2 className="text-sm font-semibold text-zinc-900 dark:text-zinc-100">
                    {t("键盘快捷键速查", "Keyboard Shortcuts")}
                  </h2>
                  <p className="text-[11px] text-zinc-400">
                    {t("输入框聚焦时自动禁用单键与 Alt+数字快捷键，避免误触发", "Single-key and Alt+digit shortcuts pause automatically while typing")}
                  </p>
                </div>
              </div>
              <button
                type="button"
                onClick={onClose}
                aria-label={t("关闭快捷键速查", "Close shortcuts")}
                className="rounded-lg p-1 text-zinc-400 transition hover:bg-zinc-100 hover:text-zinc-700 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
              >
                <X className="h-4 w-4" />
              </button>
            </div>

            <div className="grid flex-1 grid-cols-1 gap-4 overflow-y-auto p-4 sm:grid-cols-2">
              {shortcutSections.map((section) => (
                <div
                  key={section.title}
                  className="rounded-xl border border-zinc-200/80 bg-zinc-50/70 p-3 dark:border-zinc-800 dark:bg-zinc-950/60"
                >
                  <h3 className="mb-2 text-[11px] font-semibold text-zinc-700 dark:text-zinc-200">{section.title}</h3>
                  <div className="space-y-2">
                    {section.rows.map((row) => (
                      <div key={row.desc} className="flex items-center justify-between gap-2 text-[11px]">
                        <span className="text-zinc-600 dark:text-zinc-400">{row.desc}</span>
                        <div className="flex shrink-0 items-center gap-1">
                          {row.keys.map((k) => (
                            <kbd
                              key={k}
                              className="rounded-md border border-zinc-200 bg-white px-1.5 py-0.5 font-mono text-[10px] font-medium text-zinc-700 shadow-2xs dark:border-zinc-700 dark:bg-zinc-900 dark:text-zinc-200"
                            >
                              {k}
                            </kbd>
                          ))}
                        </div>
                      </div>
                    ))}
                  </div>
                </div>
              ))}
            </div>

            <div className="flex items-center justify-between border-t border-zinc-200/80 bg-zinc-50/80 px-4 py-2.5 text-[11px] dark:border-zinc-800 dark:bg-zinc-950/60">
              <button
                type="button"
                onClick={() => onModeChange("commands")}
                className="inline-flex items-center gap-1.5 rounded-lg bg-indigo-600 px-2.5 py-1 text-xs font-medium text-white transition hover:bg-indigo-500"
              >
                <Command className="h-3 w-3" />
                {t("打开命令面板 (Ctrl/⌘+K)", "Open Command Palette (Ctrl/⌘+K)")}
              </button>
              <button
                type="button"
                onClick={onClose}
                className="rounded-lg px-2.5 py-1 text-xs font-medium text-zinc-500 hover:bg-zinc-200/60 hover:text-zinc-800 dark:text-zinc-400 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
              >
                {t("关闭 (Esc)", "Close (Esc)")}
              </button>
            </div>
          </>
        )}
      </div>
    </div>
  );
}
