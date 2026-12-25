import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { BarChart3, BookOpen, Check, CheckSquare, Command, FolderKanban, GitBranch, History, Keyboard, Languages, ListTodo, MessageSquare, Moon, Plug, RefreshCw, Search, Send as CornerDownLeft, Sparkles, Sun, X } from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import { formatWorkspacePathSummary, getWorkspaceAccent } from "../../state/workspaceSync";
import type { ConsoleTab } from "../../types";
import { shortId } from "../../utils/format";
import { CONSOLE_TABS, filterAndGroupCommandItems, type CommandPaletteCategory, type CommandPaletteItem } from "../../utils/keyboardNav";
import { resolveReadableTaskTitle } from "../../utils/taskTitle";
import { TASK_STATUS_META } from "./StatusBadges";
import { EmptyState } from "./ui";

export type CommandPaletteMode = "commands" | "shortcuts";

interface ActionableCommandItem extends CommandPaletteItem {
  icon: ReactNode;
  onSelect: () => void;
}

const TAB_META: Record<ConsoleTab, [string, string, typeof GitBranch, string[]]> = {
  board: ["任务板", "Board", GitBranch, ["dag", "tree", "kanban", "tasks", "任务树", "看板"]],
  todos: ["待办", "To-Do", ListTodo, ["todo", "todos", "events", "automation", "inbox", "待办", "事件", "自动处理"]],
  dashboard: ["看板", "Dashboard", BarChart3, ["telemetry", "tokens", "cost", "cache", "统计", "仪表盘"]],
  approvals: ["审批", "Approvals", CheckSquare, ["review", "gate", "handoff", "验收", "队列"]],
  context: ["上下文", "Context", BookOpen, ["docs", "master", "proposals", "文档", "规范"]],
  discussions: ["讨论", "Discussions", MessageSquare, ["channels", "conflict", "messages", "频道", "协同"]],
  connectors: ["连接器", "Connectors", Plug, ["mcp", "runtime", "provider", "profile", "配置"]],
  replay: ["回放", "Replay", History, ["timeline", "audit", "events", "时间轴", "审计"]],
};

const CAT_LABELS: Record<CommandPaletteCategory, [string, string]> = { task: ["任务", "Tasks"], workspace: ["工作区", "Workspaces"], tab: ["页面标签", "Pages"], action: ["快捷操作", "Quick Actions"] };
const URGENCY: Record<string, number> = { in_review: 25, running: 18, claimed: 18, failed: 12, blocked: 12 };
const KBD = "rounded border border-zinc-200 bg-white px-1.5 py-0.5 lk-mono-2xs font-medium text-zinc-600 dark:border-zinc-700 dark:bg-zinc-900 dark:text-zinc-300";

const SHORTCUTS: Array<[string, string, Array<[Array<[string, string] | string>, string, string]>]> = [
  ["全局导航", "Global Navigation", [
    [["Ctrl/⌘", "K"], "打开 / 关闭命令面板", "Toggle Command Palette"],
    [["Alt", "1–8"], "快速切换 8 个主标签页", "Switch across 8 main tabs"],
    [["?"], "打开快捷键速查表", "Open Shortcuts Cheatsheet"],
    [["Esc"], "关闭当前弹窗、下拉或面板", "Close modal, dropdown, or drawer"],
  ]],
  ["表单、审批与对话", "Forms, Approvals & Chat", [
    [["Ctrl/⌘", "S"], "保存任务详情或上下文文档", "Save task drawer or context doc"],
    [["Ctrl/⌘", "Enter"], "弹窗提交 / 审批快捷批准", "Submit modal / quick approve"],
    [["Shift", "Enter"], "讨论输入框换行 / 审批补充推进", "Newline in discussions / supplement approval"],
  ]],
  ["任务树与画布", "Task Tree & Canvas", [
    [["↑", "↓"], "按可见树序切换选中任务", "Traverse visible tree nodes"],
    [["Ctrl/⌘", ["滚轮", "Scroll"]], "水平分支树画布缩放 (60%–130%)", "Zoom horizontal tree (60%–130%)"],
    [[["拖拽空白", "Drag Canvas"]], "平移分支树画布视口", "Pan horizontal tree canvas"],
  ]],
  ["时间轴回放", "Timeline Replay", [
    [["Space"], "播放 / 暂停事件回放", "Play / pause timeline replay"],
    [["←", "→"], "单步后退 / 前进", "Step backward / forward"],
    [["Home", "End"], "跳转到起点 / 最新事件", "Jump to start / latest event"],
  ]],
];

export function CommandPalette({ open, mode, onModeChange, onClose, store }: {
  open: boolean; mode: CommandPaletteMode; onModeChange: (mode: CommandPaletteMode) => void; onClose: () => void; store: LokiroStore;
}) {
  const { t, locale, toggleLocale, taskStatusLabel } = useI18n();
  const [query, setQuery] = useState("");
  const [activeIndex, setActiveIndex] = useState(0);
  const inputRef = useRef<HTMLInputElement | null>(null);
  const itemRefs = useRef<Map<string, HTMLDivElement>>(new Map());

  useEffect(() => {
    if (!open) return;
    setQuery(""); setActiveIndex(0);
    if (mode !== "commands") return;
    const timer = window.setTimeout(() => inputRef.current?.focus(), 0);
    return () => window.clearTimeout(timer);
  }, [open, mode]);

  const allItems = useMemo<ActionableCommandItem[]>(() => {
    const closeAfter = (fn: () => void) => () => { fn(); onClose(); };
    const tasks: ActionableCommandItem[] = store.tasks.map((task) => {
      const { displayTitle, fullTitle } = resolveReadableTaskTitle(task);
      const statusText = taskStatusLabel(task.status, true);
      const dot = (TASK_STATUS_META[task.status] ?? TASK_STATUS_META.backlog).dotClass;
      return {
        id: `task:${task.id}`, category: "task", title: displayTitle, badge: statusText,
        subtitle: `${statusText} · #${shortId(task.id)}${task.description ? ` · ${task.description.slice(0, 60)}` : ""}`,
        keywords: [task.id, task.title, fullTitle, task.status, statusText, task.preferred_provider ?? "", ...(task.write_scope ?? [])].filter(Boolean),
        priority: (task.priority ?? 0) + (URGENCY[task.status] ?? 0),
        icon: <span className={`h-2 w-2 rounded-full ${dot}`} />,
        onSelect: closeAfter(() => store.navigateToTask(task.id, "board")),
      };
    });

    const tabs: ActionableCommandItem[] = CONSOLE_TABS.map((tabId, i) => {
      const [zh, en, Icon, kw] = TAB_META[tabId];
      const badge = tabId === "todos" && store.activeTodosCount > 0 ? String(store.activeTodosCount)
        : tabId === "approvals" && store.pendingApprovalsCount > 0 ? String(store.pendingApprovalsCount)
        : tabId === "context" && store.pendingProposalsCount > 0 ? String(store.pendingProposalsCount) : undefined;
      return {
        id: `tab:${tabId}`, category: "tab", title: t(zh, en), subtitle: t(`切换到「${zh}」视图`, `Switch to ${en} view`),
        keywords: [tabId, zh, en, ...kw], shortcut: `Alt+${i + 1}`, badge, priority: store.activeTab === tabId ? 10 : 8 - i,
        icon: <Icon className="h-3.5 w-3.5 lk-tx-sub" />, onSelect: closeAfter(() => store.setActiveTab(tabId)),
      };
    });

    const workspaces: ActionableCommandItem[] = store.workspaces.map((ws) => {
      const isActive = ws.id === store.activeWorkspaceId;
      const accent = getWorkspaceAccent(ws.id);
      const sum = store.workspaceSummaries[ws.id];
      return {
        id: `ws:${ws.id}`, category: "workspace", title: ws.name, badge: isActive ? t("当前", "Active") : undefined,
        subtitle: `${formatWorkspacePathSummary(ws.root_path, 3)}${sum ? ` · ${t(`${sum.totalTasks} 任务`, `${sum.totalTasks} tasks`)}` : ""}`,
        keywords: [ws.id, ws.name, ws.root_path, ws.description ?? ""].filter(Boolean), priority: isActive ? 20 : 5,
        icon: isActive ? <Check className={`h-3.5 w-3.5 ${accent.textClass}`} /> : <span className={`h-2 w-2 rounded-full ${accent.dotClass}`} />,
        onSelect: closeAfter(() => void store.selectWorkspace(ws.id)),
      };
    });

    const pCount = store.pendingApprovalsCount;
    const actions: ActionableCommandItem[] = [
      {
        id: "action:pending-approvals", category: "action", title: t("查看待审批队列", "Review Pending Approvals"),
        subtitle: pCount > 0 ? t(`当前有 ${pCount} 项待人工审批`, `${pCount} pending approval(s) waiting`) : t("打开审批队列查看全部历史", "Open approvals queue"),
        keywords: ["approvals", "review", "pending", "审批", "验收", "待处理"], badge: pCount > 0 ? String(pCount) : undefined, priority: pCount > 0 ? 30 : 12,
        icon: <CheckSquare className="h-3.5 w-3.5 text-violet-500" />, onSelect: closeAfter(() => store.setActiveTab("approvals")),
      },
      {
        id: "action:toggle-theme", category: "action",
        title: store.theme === "dark" ? t("切换为浅色主题", "Switch to Light Theme") : t("切换为深色主题", "Switch to Dark Theme"),
        subtitle: t("立即切换控制台明暗外观", "Toggle console appearance"), keywords: ["theme", "dark", "light", "appearance", "主题", "深色", "浅色"], priority: 10,
        icon: store.theme === "dark" ? <Sun className="h-3.5 w-3.5 text-amber-500" /> : <Moon className="h-3.5 w-3.5 text-indigo-500" />, onSelect: closeAfter(store.toggleTheme),
      },
      {
        id: "action:toggle-locale", category: "action", title: locale === "zh" ? "Switch Language to English" : "切换界面语言为中文",
        subtitle: locale === "zh" ? "当前：简体中文" : "Current: English", keywords: ["language", "locale", "chinese", "english", "语言", "中文", "英文", "i18n"], priority: 9,
        icon: <Languages className="h-3.5 w-3.5 text-sky-500" />, onSelect: closeAfter(toggleLocale),
      },
      {
        id: "action:shortcuts", category: "action", title: t("打开快捷键速查", "Open Keyboard Shortcuts"),
        subtitle: t("查看全局导航、编辑保存、任务树与回放快捷键", "View all navigation, editor, tree, and replay shortcuts"),
        keywords: ["shortcuts", "keyboard", "help", "hotkeys", "快捷键", "帮助"], shortcut: "?", priority: 8,
        icon: <Keyboard className="h-3.5 w-3.5 text-indigo-500" />, onSelect: () => onModeChange("shortcuts"),
      },
      store.backendMode === "offline-demo"
        ? {
            id: "action:reconnect", category: "action", title: t("重新连接 Lokiro 后端服务", "Reconnect to Lokiro Server"),
            subtitle: t("尝试退出本地演示模式并连接实时服务", "Retry connecting to local /api/v1 backend"),
            keywords: ["reconnect", "connect", "server", "retry", "重连", "服务"], priority: 15,
            icon: <RefreshCw className="h-3.5 w-3.5 text-amber-500" />, onSelect: closeAfter(() => void store.connectOrRetry()),
          }
        : {
            id: "action:refresh-summaries", category: "action", title: t("刷新所有工作区状态摘要", "Refresh Workspace Summaries"),
            subtitle: t("重新同步各工作区的任务与待审批计数", "Re-sync task and pending approval counters"),
            keywords: ["refresh", "sync", "workspaces", "刷新", "同步"], priority: 6,
            icon: <RefreshCw className="h-3.5 w-3.5 text-zinc-500" />, onSelect: closeAfter(() => void store.refreshWorkspaceSummaries({ includeWorkspaceList: true })),
          },
    ];
    return [...tasks, ...tabs, ...workspaces, ...actions];
  }, [locale, onClose, onModeChange, store, t, taskStatusLabel, toggleLocale]);

  const groups = useMemo(() => {
    const hasQ = query.trim().length > 0;
    return filterAndGroupCommandItems(allItems, query, {
      categoryOrder: hasQ ? ["task", "workspace", "tab", "action"] : ["tab", "action", "task", "workspace"],
      maxPerCategory: hasQ ? undefined : { task: 8, workspace: 6 },
    });
  }, [allItems, query]);

  const flatItems = useMemo(() => groups.flatMap((g) => g.items), [groups]);

  useEffect(() => { setActiveIndex(0); }, [query, mode]);
  useEffect(() => { if (flatItems.length > 0 && activeIndex >= flatItems.length) setActiveIndex(flatItems.length - 1); }, [activeIndex, flatItems.length]);
  useEffect(() => { const a = flatItems[activeIndex]; if (a) itemRefs.current.get(a.id)?.scrollIntoView({ block: "nearest" }); }, [activeIndex, flatItems]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); onClose(); return; }
      if (mode !== "commands") return;
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        if (flatItems.length > 0) setActiveIndex((i) => (i + (e.key === "ArrowDown" ? 1 : flatItems.length - 1)) % flatItems.length);
      } else if (e.key === "Enter" && !e.isComposing && flatItems[activeIndex]) {
        e.preventDefault(); flatItems[activeIndex].onSelect();
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [activeIndex, flatItems, mode, onClose, open]);

  if (!open) return null;

  return (
    <div role="dialog" aria-modal="true" aria-label={mode === "commands" ? t("命令面板", "Command Palette") : t("快捷键速查", "Keyboard Shortcuts")} className="fixed inset-0 z-50 flex items-start justify-center bg-zinc-950/50 px-4 pt-[10vh] backdrop-blur-xs" onClick={onClose}>
      <div onClick={(e) => e.stopPropagation()} className="lk-card flex max-h-[76vh] w-full max-w-xl flex-col overflow-hidden p-0 shadow-2xl">
        {mode === "commands" ? (
          <>
            <div className="lk-row gap-2.5 border-b border-zinc-200 px-4 py-3 dark:border-zinc-800">
              <Search className="h-4 w-4 shrink-0 text-zinc-400" />
              <input ref={inputRef} value={query} onChange={(e) => setQuery(e.target.value)} placeholder={t("搜索任务、工作区、标签页或快捷操作...", "Search tasks, workspaces, pages, or quick actions...")} className="flex-1 bg-transparent text-sm text-zinc-900 outline-none placeholder:text-zinc-400 dark:text-zinc-100" />
              {query && <button type="button" onClick={() => setQuery("")} aria-label={t("清空搜索", "Clear search")} className="lk-icon-btn h-6 w-6"><X className="h-3.5 w-3.5" /></button>}
              <button type="button" onClick={() => onModeChange("shortcuts")} title={t("查看快捷键速查 (?)", "Keyboard shortcuts (?)")} className="lk-btn-secondary px-2 py-1 text-[11px]"><Keyboard className="h-3 w-3" /><span>?</span></button>
            </div>

            <div className="flex-1 overflow-y-auto p-2">
              {groups.length === 0 ? (
                <EmptyState className="border-0 py-12" icon={<Sparkles className="h-6 w-6 text-zinc-300 dark:text-zinc-700" />} title={t("没有匹配的命令或任务", "No matching commands or tasks")} description={t("尝试输入任务关键词、工作区名称或页面英文名", "Try another task keyword, workspace name, or tab name")} />
              ) : (
                <div className="space-y-3">
                  {groups.map((group) => (
                    <div key={group.category}>
                      <div className="lk-row-between px-2.5 pb-1 text-[10px] font-semibold uppercase tracking-wider text-zinc-400">
                        <span>{t(...CAT_LABELS[group.category])}</span><span className="font-mono">{group.items.length}</span>
                      </div>
                      <div className="space-y-0.5">
                        {group.items.map((item) => {
                          const flatIdx = flatItems.indexOf(item);
                          const isActive = flatIdx === activeIndex;
                          return (
                            <div
                              key={item.id} role="option" aria-selected={isActive}
                              ref={(el) => { if (el) itemRefs.current.set(item.id, el); else itemRefs.current.delete(item.id); }}
                              onMouseEnter={() => setActiveIndex(flatIdx)} onClick={() => item.onSelect()}
                              className={`lk-row-between flex-nowrap cursor-pointer gap-2.5 rounded-xl px-2.5 py-2 transition ${isActive ? "bg-indigo-500/10 text-zinc-900 dark:bg-indigo-500/10 dark:text-zinc-50" : "text-zinc-700 hover:bg-zinc-100 dark:text-zinc-200 dark:hover:bg-zinc-800"}`}
                            >
                              <div className="lk-row min-w-0 flex-1 gap-2.5">
                                <span className="flex h-6 w-6 shrink-0 items-center justify-center rounded-lg bg-zinc-100 dark:bg-zinc-800">{item.icon}</span>
                                <div className="min-w-0 flex-1">
                                  <div className="lk-row gap-1.5">
                                    <span className="truncate text-xs font-medium">{item.title}</span>
                                    {item.badge && <span className="lk-badge shrink-0 bg-zinc-200 px-1.5 py-0.25 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300">{item.badge}</span>}
                                  </div>
                                  {item.subtitle && <p className="truncate text-[11px] text-zinc-400">{item.subtitle}</p>}
                                </div>
                              </div>
                              <div className="flex shrink-0 items-center gap-1.5">
                                {item.shortcut && <kbd className={KBD}>{item.shortcut}</kbd>}
                                {isActive && <CornerDownLeft className="h-3.5 w-3.5 text-indigo-500" />}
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

            <div className="lk-row-between border-t border-zinc-200 bg-zinc-50 px-4 py-2 text-[10px] text-zinc-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-400">
              <div className="flex flex-wrap items-center gap-3">
                {[["↑↓", t("选择", "Navigate")], ["Enter", t("打开", "Open")]].map(([k, lbl]) => <span key={k} className="inline-flex items-center gap-1"><kbd className={KBD}>{k}</kbd>{lbl}</span>)}
              </div>
              <span className="inline-flex items-center gap-1 font-mono text-zinc-400"><FolderKanban className="h-3 w-3" />{store.activeWorkspace?.name ?? "Lokiro"}</span>
            </div>
          </>
        ) : (
          <>
            <div className="lk-row-between border-b border-zinc-200 px-4 py-3 dark:border-zinc-800">
              <div className="lk-row">
                <span className="flex h-7 w-7 items-center justify-center rounded-lg bg-indigo-500/10 text-indigo-600 dark:text-indigo-300"><Keyboard className="h-4 w-4" /></span>
                <div>
                  <h2 className="lk-heading">{t("键盘快捷键速查", "Keyboard Shortcuts")}</h2>
                  <p className="lk-muted">{t("输入框聚焦时自动禁用单键与 Alt+数字快捷键，避免误触发", "Single-key and Alt+digit shortcuts pause automatically while typing")}</p>
                </div>
              </div>
              <button type="button" onClick={onClose} aria-label={t("关闭快捷键速查", "Close shortcuts")} className="lk-icon-btn"><X className="h-4 w-4" /></button>
            </div>

            <div className="grid flex-1 grid-cols-1 gap-4 overflow-y-auto p-4 sm:grid-cols-2">
              {SHORTCUTS.map(([zh, en, rows]) => (
                <div key={en} className="lk-subcard p-3">
                  <h3 className="mb-2 text-[11px] font-semibold lk-tx">{t(zh, en)}</h3>
                  <div className="space-y-2">
                    {rows.map(([keys, dZh, dEn]) => (
                      <div key={dEn} className="lk-row-between flex-nowrap text-[11px]">
                        <span className="text-zinc-600 dark:text-zinc-400">{t(dZh, dEn)}</span>
                        <div className="flex shrink-0 items-center gap-1">
                          {keys.map((k) => { const lbl = typeof k === "string" ? k : t(k[0], k[1]); return <kbd key={lbl} className={`${KBD} shadow-2xs`}>{lbl}</kbd>; })}
                        </div>
                      </div>
                    ))}
                  </div>
                </div>
              ))}
            </div>

            <div className="lk-row-between border-t border-zinc-200 bg-zinc-50 px-4 py-2.5 text-[11px] dark:border-zinc-800 dark:bg-zinc-950">
              <button type="button" onClick={() => onModeChange("commands")} className="lk-btn-primary py-1"><Command className="h-3 w-3" />{t("打开命令面板 (Ctrl/⌘+K)", "Open Command Palette (Ctrl/⌘+K)")}</button>
              <button type="button" onClick={onClose} className="lk-btn-ghost py-1">{t("关闭 (Esc)", "Close (Esc)")}</button>
            </div>
          </>
        )}
      </div>
    </div>
  );
}
