import { useEffect, useMemo, useState } from "react";
import {
  AlertCircle,
  ArrowRight,
  CalendarClock,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronUp,
  Clock,
  Copy,
  FileJson,
  Folder,
  Globe,
  Inbox,
  ListTodo,
  Loader2,
  Play,
  Plus,
  RefreshCw,
  RotateCcw,
  Search,
  Sparkles,
  Square,
  Tag,
  Trash2,
  X,
  Zap,
} from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import type { AgentProvider, TodoItem, TodoPriority } from "../../types";
import { formatRelativeTime } from "../../utils/diff";
import {
  TODO_PRIORITY_META,
  TODO_SOURCE_PRESETS,
  TODO_STATUS_META,
  countTodosByStatus,
  filterTodos,
  formatResultPayload,
  parseEventPayloadInput,
  sortTodos,
  type TodoStatusFilter,
} from "./todoUtils";

interface TodoListViewProps {
  store: LokiroStore;
}

const FILTER_TABS: Array<{ id: TodoStatusFilter; zh: string; en: string }> = [
  { id: "all", zh: "全部", en: "All" },
  { id: "pending", zh: "待处理", en: "Pending" },
  { id: "running", zh: "进行中", en: "Running" },
  { id: "completed", zh: "已完成", en: "Completed" },
  { id: "failed", zh: "失败", en: "Failed" },
  { id: "cancelled", zh: "已取消", en: "Cancelled" },
];

function formatDurationLabel(startedAt?: string | null, finishedAt?: string | null): string | null {
  if (!startedAt || !finishedAt) return null;
  const startMs = Date.parse(startedAt);
  const endMs = Date.parse(finishedAt);
  if (!Number.isFinite(startMs) || !Number.isFinite(endMs) || endMs < startMs) return null;
  const sec = (endMs - startMs) / 1000;
  if (sec < 1) return `${Math.round(endMs - startMs)}ms`;
  if (sec < 60) return `${sec.toFixed(1)}s`;
  const mins = Math.floor(sec / 60);
  const rem = Math.round(sec % 60);
  return `${mins}m ${rem}s`;
}

function formatDateTime(ts?: string | null): string | null {
  if (!ts) return null;
  const parsed = Date.parse(ts);
  if (!Number.isFinite(parsed)) return ts;
  return new Date(parsed).toLocaleString();
}

export function TodoListView({ store }: TodoListViewProps) {
  const { t } = useI18n();

  // Filter & selection state
  const [statusFilter, setStatusFilter] = useState<TodoStatusFilter>("all");
  const [searchQuery, setSearchQuery] = useState("");
  const [selectedTodoId, setSelectedTodoId] = useState<string | null>(null);

  // Quick intake form state
  const [intakeOpen, setIntakeOpen] = useState(true);
  const [showPayloadEditor, setShowPayloadEditor] = useState(false);
  const [title, setTitle] = useState("");
  const [description, setDescription] = useState("");
  const [sourcePreset, setSourcePreset] = useState<string>("manual");
  const [customSource, setCustomSource] = useState("");
  const [priority, setPriority] = useState<TodoPriority>("p2");
  const [provider, setProvider] = useState<AgentProvider | "">("");
  const [bindWorkspace, setBindWorkspace] = useState<boolean>(Boolean(store.activeWorkspaceId));
  const [autoRun, setAutoRun] = useState(true);
  const [eventPayloadText, setEventPayloadText] = useState("");
  const [submitting, setSubmitting] = useState(false);

  // Detail action states
  const [busyTodoId, setBusyTodoId] = useState<string | null>(null);
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  const workspaceMap = useMemo(
    () => new Map(store.workspaces.map((ws) => [ws.id, ws])),
    [store.workspaces]
  );

  const statusCounts = useMemo(() => countTodosByStatus(store.todos), [store.todos]);

  const filteredTodos = useMemo(() => {
    const filtered = filterTodos(store.todos, { status: statusFilter, query: searchQuery });
    return sortTodos(filtered);
  }, [searchQuery, statusFilter, store.todos]);

  const selectedTodo: TodoItem | null = useMemo(() => {
    if (selectedTodoId) {
      const exact = store.todos.find((item) => item.id === selectedTodoId);
      if (exact) return exact;
    }
    return filteredTodos[0] ?? store.todos[0] ?? null;
  }, [filteredTodos, selectedTodoId, store.todos]);

  useEffect(() => {
    setConfirmDeleteId(null);
  }, [selectedTodo?.id]);

  const payloadParse = useMemo(() => parseEventPayloadInput(eventPayloadText), [eventPayloadText]);

  const effectiveSource =
    sourcePreset === "custom" ? customSource.trim() || "custom" : sourcePreset;

  const handleCopy = (key: string, text: string) => {
    if (!text) return;
    void navigator.clipboard?.writeText(text).then(() => {
      setCopiedKey(key);
      window.setTimeout(() => {
        setCopiedKey((prev) => (prev === key ? null : prev));
      }, 1500);
    });
  };

  const handleCreateTodo = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!title.trim() || submitting) return;
    if (!payloadParse.ok) {
      store.notify("error", payloadParse.error);
      return;
    }
    setSubmitting(true);
    try {
      const created = await store.createTodo({
        title: title.trim(),
        description: description.trim(),
        workspace_id: bindWorkspace && store.activeWorkspace ? store.activeWorkspace.id : null,
        source: effectiveSource,
        event_payload: payloadParse.value,
        priority,
        auto_run: autoRun,
        preferred_provider: provider ? provider : null,
      });
      setTitle("");
      setDescription("");
      setEventPayloadText("");
      setShowPayloadEditor(false);
      setSelectedTodoId(created.id);
      if (statusFilter !== "all" && statusFilter !== created.status) {
        if (!(statusFilter === "running" && created.status === "queued")) {
          setStatusFilter("all");
        }
      }
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("创建待办失败", "Failed to create to-do")
      );
    } finally {
      setSubmitting(false);
    }
  };

  const handleRunTodo = async (todo: TodoItem) => {
    setBusyTodoId(todo.id);
    try {
      await store.runTodo(todo.id);
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("触发待办执行失败", "Failed to run to-do")
      );
    } finally {
      setBusyTodoId(null);
    }
  };

  const handleCancelTodo = async (todo: TodoItem) => {
    setBusyTodoId(todo.id);
    try {
      await store.cancelTodo(todo.id);
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("取消待办失败", "Failed to cancel to-do")
      );
    } finally {
      setBusyTodoId(null);
    }
  };

  const handleDeleteTodo = async (todo: TodoItem) => {
    setBusyTodoId(todo.id);
    try {
      await store.deleteTodo(todo.id);
      setConfirmDeleteId(null);
      if (selectedTodoId === todo.id) {
        setSelectedTodoId(null);
      }
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("删除待办失败", "Failed to delete to-do")
      );
    } finally {
      setBusyTodoId(null);
    }
  };

  const handlePriorityChange = async (todo: TodoItem, nextPriority: TodoPriority) => {
    if (todo.priority === nextPriority) return;
    setBusyTodoId(todo.id);
    try {
      await store.updateTodo(todo.id, { priority: nextPriority });
    } catch (err) {
      store.notify(
        "error",
        err instanceof Error ? err.message : t("更新优先级失败", "Failed to update priority")
      );
    } finally {
      setBusyTodoId(null);
    }
  };

  const getFilterCount = (id: TodoStatusFilter): number => {
    switch (id) {
      case "all":
        return statusCounts.all;
      case "pending":
        return statusCounts.pending;
      case "running":
        return statusCounts.in_flight;
      case "completed":
        return statusCounts.completed;
      case "failed":
        return statusCounts.failed;
      case "cancelled":
        return statusCounts.cancelled;
      case "queued":
        return statusCounts.queued;
      case "active":
        return statusCounts.active;
    }
  };

  const formattedResult = useMemo(
    () => formatResultPayload(selectedTodo?.result_payload),
    [selectedTodo?.result_payload]
  );

  const eventPayloadJson = useMemo(() => {
    if (!selectedTodo?.event_payload || Object.keys(selectedTodo.event_payload).length === 0) {
      return "";
    }
    try {
      return JSON.stringify(selectedTodo.event_payload, null, 2);
    } catch {
      return String(selectedTodo.event_payload);
    }
  }, [selectedTodo?.event_payload]);

  return (
    <div className="flex h-full flex-col overflow-hidden bg-zinc-50 dark:bg-zinc-950">
      {/* Top Toolbar */}
      <div className="lk-toolbar">
        <div className="flex flex-wrap items-center gap-2">
          <div className="flex items-center gap-2">
            <ListTodo className="h-4 w-4 text-indigo-500" />
            <h2 className="lk-heading">{t("待办与事件收件箱", "To-Do & Event Inbox")}</h2>
            {store.activeTodosCount > 0 && (
              <span className="lk-badge border-indigo-300/60 bg-indigo-500/10 text-indigo-700 dark:border-indigo-500/35 dark:bg-indigo-500/15 dark:text-indigo-300">
                {t(`${store.activeTodosCount} 活跃`, `${store.activeTodosCount} active`)}
              </span>
            )}
          </div>

          <div className="hidden h-4 w-px bg-zinc-200 sm:block dark:bg-zinc-800" />

          {/* Status Filter Pills */}
          <div className="flex flex-wrap items-center gap-1">
            {FILTER_TABS.map((tab) => {
              const count = getFilterCount(tab.id);
              const active = statusFilter === tab.id;
              return (
                <button
                  key={tab.id}
                  type="button"
                  onClick={() => setStatusFilter(tab.id)}
                  className={`inline-flex items-center gap-1 rounded-full px-2.5 py-1 text-[11px] font-medium transition ${
                    active
                      ? "bg-zinc-900 text-white shadow-2xs dark:bg-zinc-100 dark:text-zinc-950"
                      : "bg-zinc-100/80 text-zinc-600 hover:bg-zinc-200/70 dark:bg-zinc-900 dark:text-zinc-400 dark:hover:bg-zinc-800 dark:hover:text-zinc-200"
                  }`}
                >
                  {tab.id === "running" && statusCounts.in_flight > 0 && (
                    <Loader2 className="h-3 w-3 animate-spin" />
                  )}
                  <span>{t(tab.zh, tab.en)}</span>
                  <span className={`font-mono text-[10px] ${active ? "opacity-80" : "opacity-65"}`}>
                    {count}
                  </span>
                </button>
              );
            })}
          </div>
        </div>

        {/* Right Controls: Search + Quick Intake toggle + Refresh */}
        <div className="flex items-center gap-2">
          <div className="relative">
            <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3 w-3 -translate-y-1/2 text-zinc-400" />
            <input
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
              placeholder={t("搜索待办、来源或结果...", "Search to-dos, source, results...")}
              className="w-40 rounded-lg border border-zinc-200/80 bg-white py-1 pl-7 pr-6 text-xs text-zinc-800 outline-none transition focus:border-indigo-500 sm:w-52 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
            />
            {searchQuery && (
              <button
                type="button"
                aria-label={t("清空搜索", "Clear search")}
                onClick={() => setSearchQuery("")}
                className="absolute right-1.5 top-1/2 -translate-y-1/2 rounded p-0.5 text-zinc-400 hover:text-zinc-700 dark:hover:text-zinc-200"
              >
                <X className="h-3 w-3" />
              </button>
            )}
          </div>

          <button
            type="button"
            onClick={() => setIntakeOpen((v) => !v)}
            className="lk-btn-secondary"
          >
            <Plus className="h-3.5 w-3.5" />
            <span className="hidden sm:inline">{t("新建待办", "New To-Do")}</span>
          </button>

          <button
            type="button"
            disabled={store.todosLoading || store.backendMode !== "live"}
            onClick={() => void store.refreshTodos()}
            title={t("刷新待办列表", "Refresh to-do list")}
            aria-label={t("刷新待办列表", "Refresh to-do list")}
            className="lk-icon-btn border border-zinc-200/80 bg-white dark:border-zinc-800 dark:bg-zinc-900"
          >
            <RefreshCw className={`h-3.5 w-3.5 ${store.todosLoading ? "animate-spin" : ""}`} />
          </button>
        </div>
      </div>

      {/* Responsive 2-Pane Split */}
      <div className="flex min-h-0 flex-1 flex-col overflow-hidden lg:flex-row">
        {/* Left Column: Quick Intake Form + Todo List */}
        <div className="flex min-h-0 w-full flex-col border-b border-zinc-200/80 bg-white/60 lg:w-[440px] lg:shrink-0 lg:border-b-0 lg:border-r xl:w-[470px] dark:border-zinc-800/80 dark:bg-zinc-950/60">
          {/* Collapsible Quick Intake Card */}
          <div className="border-b border-zinc-200/80 bg-white/80 dark:border-zinc-800/80 dark:bg-zinc-900/50">
            <button
              type="button"
              onClick={() => setIntakeOpen((v) => !v)}
              className="flex w-full items-center justify-between gap-2 px-4 py-2.5 text-left text-xs font-semibold text-zinc-800 transition hover:bg-zinc-50 dark:text-zinc-100 dark:hover:bg-zinc-900/80"
            >
              <span className="inline-flex items-center gap-1.5">
                <Sparkles className="h-3.5 w-3.5 text-indigo-500" />
                {t("快速录入待办 / 外部事件", "Quick Intake / Event Trigger")}
              </span>
              <span className="inline-flex items-center gap-1.5 text-[11px] font-normal text-zinc-400">
                {autoRun && (
                  <span className="inline-flex items-center gap-0.5 rounded-full bg-indigo-500/10 px-1.5 py-0.25 text-[10px] font-medium text-indigo-600 dark:text-indigo-300">
                    <Zap className="h-2.5 w-2.5" />
                    {t("自动执行", "Auto-Run")}
                  </span>
                )}
                {intakeOpen ? <ChevronUp className="h-3.5 w-3.5" /> : <ChevronDown className="h-3.5 w-3.5" />}
              </span>
            </button>

            {intakeOpen && (
              <form onSubmit={(e) => void handleCreateTodo(e)} className="space-y-2.5 px-4 pb-3.5 pt-0.5">
                <input
                  required
                  value={title}
                  onChange={(e) => setTitle(e.target.value)}
                  placeholder={t("输入待办事项或事件标题（必填）...", "To-do or incoming event title (required)...")}
                  className="lk-input text-xs font-medium"
                />

                <textarea
                  rows={2}
                  value={description}
                  onChange={(e) => setDescription(e.target.value)}
                  placeholder={t(
                    "补充上下文、目标要求或事件正文（可选）...",
                    "Add event details, instructions, or expected output (optional)..."
                  )}
                  className="lk-input resize-none"
                />

                {/* Compact Controls Grid */}
                <div className="grid grid-cols-3 gap-2">
                  <div>
                    <label className="lk-label">{t("来源标签", "Source")}</label>
                    <select
                      value={sourcePreset}
                      onChange={(e) => setSourcePreset(e.target.value)}
                      className="lk-input py-1"
                    >
                      {TODO_SOURCE_PRESETS.map((src) => (
                        <option key={src} value={src}>
                          {src}
                        </option>
                      ))}
                      <option value="custom">{t("自定义...", "Custom...")}</option>
                    </select>
                  </div>

                  <div>
                    <label className="lk-label">{t("优先级", "Priority")}</label>
                    <select
                      value={priority}
                      onChange={(e) => setPriority(e.target.value as TodoPriority)}
                      className="lk-input py-1"
                    >
                      {(["p0", "p1", "p2", "p3"] as TodoPriority[]).map((p) => (
                        <option key={p} value={p}>
                          {TODO_PRIORITY_META[p].short} · {t(TODO_PRIORITY_META[p].zh, TODO_PRIORITY_META[p].en)}
                        </option>
                      ))}
                    </select>
                  </div>

                  <div>
                    <label className="lk-label">{t("执行提供方", "Provider")}</label>
                    <select
                      value={provider}
                      onChange={(e) => setProvider(e.target.value as AgentProvider | "")}
                      className="lk-input py-1"
                    >
                      <option value="">{t("自动 (Auto)", "Auto")}</option>
                      <option value="antigravity">Antigravity</option>
                      <option value="codex">Codex</option>
                      <option value="gemini">Gemini</option>
                      <option value="mock">Mock</option>
                    </select>
                  </div>
                </div>

                {sourcePreset === "custom" && (
                  <input
                    value={customSource}
                    onChange={(e) => setCustomSource(e.target.value)}
                    placeholder={t("输入自定义来源标签，如 sentry / slack / cron", "Custom source tag, e.g. sentry / slack / cron")}
                    className="lk-input font-mono"
                  />
                )}

                {/* Workspace Scope & Auto-Run Toggle */}
                <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-zinc-200/70 bg-zinc-50/80 px-2.5 py-1.5 text-[11px] dark:border-zinc-800 dark:bg-zinc-950/60">
                  <label className="inline-flex min-w-0 cursor-pointer items-center gap-1.5 text-zinc-700 dark:text-zinc-300">
                    <input
                      type="checkbox"
                      checked={bindWorkspace && Boolean(store.activeWorkspace)}
                      disabled={!store.activeWorkspace}
                      onChange={(e) => setBindWorkspace(e.target.checked)}
                      className="h-3.5 w-3.5 rounded border-zinc-300 accent-indigo-600"
                    />
                    {bindWorkspace && store.activeWorkspace ? (
                      <span className="inline-flex min-w-0 items-center gap-1">
                        <Folder className="h-3 w-3 shrink-0 text-indigo-500" />
                        <span className="truncate font-medium" title={store.activeWorkspace.root_path}>
                          {store.activeWorkspace.name}
                        </span>
                      </span>
                    ) : (
                      <span className="inline-flex items-center gap-1 text-zinc-500 dark:text-zinc-400">
                        <Globe className="h-3 w-3 shrink-0" />
                        <span>{t("全局（不绑定工作区）", "Global (no workspace)")}</span>
                      </span>
                    )}
                  </label>

                  <label className="inline-flex shrink-0 cursor-pointer items-center gap-1.5 font-medium text-zinc-700 dark:text-zinc-200">
                    <input
                      type="checkbox"
                      checked={autoRun}
                      onChange={(e) => setAutoRun(e.target.checked)}
                      className="h-3.5 w-3.5 rounded border-zinc-300 accent-indigo-600"
                    />
                    <Zap className={`h-3 w-3 ${autoRun ? "text-indigo-500" : "text-zinc-400"}`} />
                    <span>{t("创建后自动执行", "Auto-run")}</span>
                  </label>
                </div>

                {/* Optional Event Payload JSON */}
                <div>
                  <button
                    type="button"
                    onClick={() => setShowPayloadEditor((v) => !v)}
                    className="inline-flex items-center gap-1 text-[11px] font-medium text-zinc-500 transition hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
                  >
                    <FileJson className="h-3 w-3" />
                    <span>{t("附带事件负载 JSON（可选）", "Attach event_payload JSON (optional)")}</span>
                    {!payloadParse.ok && (
                      <span className="rounded bg-rose-500/15 px-1 text-[10px] text-rose-600 dark:text-rose-300">
                        {t("格式错误", "Invalid")}
                      </span>
                    )}
                  </button>

                  {showPayloadEditor && (
                    <div className="mt-1.5 space-y-1">
                      <textarea
                        rows={3}
                        value={eventPayloadText}
                        onChange={(e) => setEventPayloadText(e.target.value)}
                        placeholder='{"event_id": "evt_102", "severity": "high"}'
                        className={`lk-input resize-y font-mono text-[11px] ${
                          !payloadParse.ok ? "border-rose-400 focus:border-rose-500 dark:border-rose-500/60" : ""
                        }`}
                      />
                      {!payloadParse.ok && (
                        <p className="flex items-center gap-1 text-[11px] text-rose-600 dark:text-rose-400">
                          <AlertCircle className="h-3 w-3 shrink-0" />
                          <span>{payloadParse.error}</span>
                        </p>
                      )}
                    </div>
                  )}
                </div>

                <div className="flex items-center justify-end gap-2 pt-0.5">
                  <button
                    type="submit"
                    disabled={submitting || !title.trim() || !payloadParse.ok}
                    className="lk-btn-primary w-full justify-center py-2"
                  >
                    {submitting ? (
                      <Loader2 className="h-3.5 w-3.5 animate-spin" />
                    ) : autoRun ? (
                      <Zap className="h-3.5 w-3.5" />
                    ) : (
                      <Plus className="h-3.5 w-3.5" />
                    )}
                    <span>
                      {submitting
                        ? t("提交中...", "Submitting...")
                        : autoRun
                        ? t("创建并自动执行", "Create & Auto-Run")
                        : t("添加到待办列表", "Add to To-Do List")}
                    </span>
                  </button>
                </div>
              </form>
            )}
          </div>

          {/* Todo Items List */}
          <div className="flex-1 overflow-y-auto p-2.5">
            {filteredTodos.length === 0 ? (
              <div className="flex flex-col items-center justify-center gap-2 rounded-2xl border border-dashed border-zinc-200 bg-white/80 px-4 py-12 text-center dark:border-zinc-800 dark:bg-zinc-900/40">
                <Inbox className="h-7 w-7 text-zinc-300 dark:text-zinc-700" />
                <div className="text-xs font-medium text-zinc-700 dark:text-zinc-300">
                  {store.todos.length === 0
                    ? t("还没有待办事项", "No to-do items yet")
                    : t("当前筛选条件下无匹配待办", "No to-dos match this filter")}
                </div>
                <p className="max-w-xs text-[11px] text-zinc-400">
                  {t(
                    "在上方录入待办或外部事件，Agent 会自动处理并将结构化结果回传至此。",
                    "Create a to-do or event above; an agent will process it and return structured results here."
                  )}
                </p>
              </div>
            ) : (
              <div className="space-y-1.5">
                {filteredTodos.map((item) => {
                  const isSelected = selectedTodo?.id === item.id;
                  const statusMeta = TODO_STATUS_META[item.status] ?? TODO_STATUS_META.pending;
                  const prioMeta = TODO_PRIORITY_META[item.priority] ?? TODO_PRIORITY_META.p2;
                  const boundWs = item.workspace_id ? workspaceMap.get(item.workspace_id) : undefined;
                  const isBusy = busyTodoId === item.id;
                  const canQuickRun = item.status === "pending" || item.status === "failed" || item.status === "cancelled";
                  const canQuickCancel = item.status === "queued" || item.status === "running";

                  return (
                    <div
                      key={item.id}
                      role="button"
                      tabIndex={0}
                      onClick={() => setSelectedTodoId(item.id)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter" || e.key === " ") {
                          e.preventDefault();
                          setSelectedTodoId(item.id);
                        }
                      }}
                      className={`group cursor-pointer rounded-xl border p-3 transition ${
                        isSelected
                          ? "border-indigo-400/70 bg-indigo-50/70 shadow-2xs dark:border-indigo-500/50 dark:bg-indigo-500/12"
                          : "border-zinc-200/80 bg-white hover:border-zinc-300 hover:bg-zinc-50/80 dark:border-zinc-800/80 dark:bg-zinc-900/60 dark:hover:border-zinc-700 dark:hover:bg-zinc-900"
                      }`}
                    >
                      <div className="flex items-start justify-between gap-2">
                        <div className="flex flex-wrap items-center gap-1.5">
                          <span className={`lk-badge font-mono ${prioMeta.badgeClass}`}>
                            {prioMeta.short}
                          </span>
                          <span className={`lk-badge ${statusMeta.badgeClass}`}>
                            {statusMeta.isInFlight ? (
                              <Loader2 className="h-2.5 w-2.5 animate-spin" />
                            ) : (
                              <span className={`h-1.5 w-1.5 rounded-full ${statusMeta.dotClass}`} />
                            )}
                            <span>{t(statusMeta.zh, statusMeta.en)}</span>
                          </span>
                          <span className="lk-pill font-mono">
                            <Tag className="h-2.5 w-2.5 opacity-60" />
                            {item.source || "manual"}
                          </span>
                        </div>

                        <div className="flex shrink-0 items-center gap-1">
                          {canQuickRun && (
                            <button
                              type="button"
                              disabled={isBusy}
                              onClick={(e) => {
                                e.stopPropagation();
                                void handleRunTodo(item);
                              }}
                              title={item.status === "pending" ? t("立即执行", "Run now") : t("重试执行", "Retry")}
                              aria-label={item.status === "pending" ? t("立即执行", "Run now") : t("重试执行", "Retry")}
                              className="inline-flex h-6 items-center gap-1 rounded-md border border-indigo-300/70 bg-indigo-500/10 px-1.5 text-[10px] font-medium text-indigo-700 transition hover:bg-indigo-500/20 disabled:opacity-50 dark:border-indigo-500/40 dark:text-indigo-300"
                            >
                              {isBusy ? (
                                <Loader2 className="h-2.5 w-2.5 animate-spin" />
                              ) : item.status === "pending" ? (
                                <Play className="h-2.5 w-2.5 fill-current" />
                              ) : (
                                <RotateCcw className="h-2.5 w-2.5" />
                              )}
                              <span>{item.status === "pending" ? t("执行", "Run") : t("重试", "Retry")}</span>
                            </button>
                          )}
                          {canQuickCancel && (
                            <button
                              type="button"
                              disabled={isBusy}
                              onClick={(e) => {
                                e.stopPropagation();
                                void handleCancelTodo(item);
                              }}
                              title={t("取消执行", "Cancel")}
                              aria-label={t("取消执行", "Cancel")}
                              className="inline-flex h-6 items-center gap-1 rounded-md border border-rose-300/70 bg-rose-500/10 px-1.5 text-[10px] font-medium text-rose-700 transition hover:bg-rose-500/20 disabled:opacity-50 dark:border-rose-500/40 dark:text-rose-300"
                            >
                              <Square className="h-2.5 w-2.5 fill-current" />
                              <span>{t("取消", "Cancel")}</span>
                            </button>
                          )}
                        </div>
                      </div>

                      <h3 className="mt-2 line-clamp-2 text-xs font-semibold leading-snug text-zinc-900 dark:text-zinc-100">
                        {item.title}
                      </h3>

                      {(item.result_summary || item.error_message || item.description) && (
                        <p
                          className={`mt-1 line-clamp-2 text-[11px] leading-relaxed ${
                            item.error_message && item.status === "failed"
                              ? "text-rose-600 dark:text-rose-400"
                              : item.result_summary
                              ? "text-emerald-700 dark:text-emerald-300/90"
                              : "text-zinc-500 dark:text-zinc-400"
                          }`}
                        >
                          {item.error_message && item.status === "failed"
                            ? item.error_message
                            : item.result_summary || item.description}
                        </p>
                      )}

                      <div className="mt-2 flex flex-wrap items-center justify-between gap-2 text-[10px] text-zinc-400">
                        <div className="flex flex-wrap items-center gap-1.5">
                          {item.workspace_id ? (
                            <span className="inline-flex max-w-[140px] items-center gap-1 rounded bg-zinc-100 px-1.5 py-0.25 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300">
                              <Folder className="h-2.5 w-2.5 shrink-0 opacity-70" />
                              <span className="truncate">{boundWs?.name ?? item.workspace_id.slice(0, 8)}</span>
                            </span>
                          ) : (
                            <span className="inline-flex items-center gap-1 rounded bg-zinc-100/80 px-1.5 py-0.25 text-zinc-500 dark:bg-zinc-800/80 dark:text-zinc-400">
                              <Globe className="h-2.5 w-2.5 shrink-0 opacity-70" />
                              <span>{t("全局", "Global")}</span>
                            </span>
                          )}
                          {item.preferred_provider && (
                            <span className="rounded bg-zinc-100 px-1.5 py-0.25 font-mono text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300">
                              {item.preferred_provider}
                            </span>
                          )}
                        </div>
                        <span className="inline-flex items-center gap-1">
                          <Clock className="h-2.5 w-2.5" />
                          {formatRelativeTime(item.updated_at || item.created_at)}
                        </span>
                      </div>
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        </div>

        {/* Right Pane: Detail & Result Return Panel */}
        <div className="flex-1 overflow-y-auto p-5">
          {!selectedTodo ? (
            <div className="mx-auto flex max-w-2xl flex-col items-center justify-center gap-2.5 rounded-2xl border border-dashed border-zinc-200 bg-white/80 py-20 text-center dark:border-zinc-800 dark:bg-zinc-900/40">
              <ListTodo className="h-8 w-8 text-zinc-300 dark:text-zinc-700" />
              <div className="text-sm font-medium text-zinc-700 dark:text-zinc-300">
                {t("选择一条待办查看详情与回传结果", "Select a to-do to inspect details & returned results")}
              </div>
              <p className="max-w-sm text-xs text-zinc-400">
                {t(
                  "支持手动录入、Webhook/事件接入、自动触发 Agent 处理以及结构化结果回传。",
                  "Supports manual intake, webhook/event triggers, automated agent runs, and structured result return."
                )}
              </p>
            </div>
          ) : (
            <div className="mx-auto max-w-3xl space-y-4">
              {/* Primary Detail Card */}
              <div className="lk-card space-y-4">
                <div className="flex flex-wrap items-start justify-between gap-3">
                  <div className="min-w-0 flex-1 space-y-2">
                    <div className="flex flex-wrap items-center gap-1.5">
                      {(() => {
                        const statusMeta = TODO_STATUS_META[selectedTodo.status] ?? TODO_STATUS_META.pending;
                        return (
                          <span className={`lk-badge ${statusMeta.badgeClass}`}>
                            {statusMeta.isInFlight ? (
                              <Loader2 className="h-3 w-3 animate-spin" />
                            ) : (
                              <span className={`h-1.5 w-1.5 rounded-full ${statusMeta.dotClass}`} />
                            )}
                            <span>{t(statusMeta.zh, statusMeta.en)}</span>
                          </span>
                        );
                      })()}

                      {/* Inline Priority Quick-Edit */}
                      <select
                        aria-label={t("优先级", "Priority")}
                        disabled={busyTodoId === selectedTodo.id}
                        value={selectedTodo.priority}
                        onChange={(e) => void handlePriorityChange(selectedTodo, e.target.value as TodoPriority)}
                        className={`cursor-pointer rounded-full border px-2 py-0.5 font-mono text-[10px] font-semibold outline-none transition ${
                          (TODO_PRIORITY_META[selectedTodo.priority] ?? TODO_PRIORITY_META.p2).badgeClass
                        }`}
                      >
                        {(["p0", "p1", "p2", "p3"] as TodoPriority[]).map((p) => (
                          <option key={p} value={p} className="bg-white text-zinc-900 dark:bg-zinc-900 dark:text-zinc-100">
                            {TODO_PRIORITY_META[p].short} · {t(TODO_PRIORITY_META[p].zh, TODO_PRIORITY_META[p].en)}
                          </option>
                        ))}
                      </select>

                      <span className="lk-pill font-mono">
                        <Tag className="h-2.5 w-2.5 opacity-60" />
                        {selectedTodo.source || "manual"}
                      </span>

                      {selectedTodo.workspace_id ? (
                        <span className="lk-pill">
                          <Folder className="h-2.5 w-2.5 text-indigo-500" />
                          <span>
                            {workspaceMap.get(selectedTodo.workspace_id)?.name ?? selectedTodo.workspace_id}
                          </span>
                        </span>
                      ) : (
                        <span className="lk-pill">
                          <Globe className="h-2.5 w-2.5 opacity-70" />
                          <span>{t("全局作用域", "Global Scope")}</span>
                        </span>
                      )}

                      {selectedTodo.auto_run && (
                        <span className="lk-badge border-indigo-200/80 bg-indigo-500/10 text-indigo-700 dark:border-indigo-500/30 dark:text-indigo-300">
                          <Zap className="h-2.5 w-2.5" />
                          {t("自动执行", "Auto-run")}
                        </span>
                      )}

                      {selectedTodo.preferred_provider && (
                        <span className="lk-pill font-mono">
                          {selectedTodo.preferred_provider}
                          {selectedTodo.model ? ` / ${selectedTodo.model}` : ""}
                          {selectedTodo.effort ? ` (${selectedTodo.effort})` : ""}
                        </span>
                      )}
                    </div>

                    <h2 className="text-base font-semibold leading-snug text-zinc-900 dark:text-zinc-50">
                      {selectedTodo.title}
                    </h2>
                  </div>

                  {/* Execution & Lifecycle Controls */}
                  <div className="flex shrink-0 flex-wrap items-center gap-1.5">
                    {(selectedTodo.status === "pending" ||
                      selectedTodo.status === "failed" ||
                      selectedTodo.status === "cancelled" ||
                      selectedTodo.status === "completed") && (
                      <button
                        type="button"
                        disabled={busyTodoId === selectedTodo.id}
                        onClick={() => void handleRunTodo(selectedTodo)}
                        className="lk-btn-primary"
                      >
                        {busyTodoId === selectedTodo.id ? (
                          <Loader2 className="h-3.5 w-3.5 animate-spin" />
                        ) : selectedTodo.status === "pending" ? (
                          <Play className="h-3.5 w-3.5 fill-current" />
                        ) : (
                          <RotateCcw className="h-3.5 w-3.5" />
                        )}
                        <span>
                          {selectedTodo.status === "pending"
                            ? t("立即执行", "Run Now")
                            : t("重新执行", "Retry")}
                        </span>
                      </button>
                    )}

                    {(selectedTodo.status === "queued" ||
                      selectedTodo.status === "running" ||
                      selectedTodo.status === "pending") && (
                      <button
                        type="button"
                        disabled={busyTodoId === selectedTodo.id}
                        onClick={() => void handleCancelTodo(selectedTodo)}
                        className="lk-btn-secondary"
                      >
                        <Square className="h-3 w-3 fill-current text-rose-500" />
                        <span>{t("取消", "Cancel")}</span>
                      </button>
                    )}

                    {confirmDeleteId === selectedTodo.id ? (
                      <div className="inline-flex items-center gap-1">
                        <button
                          type="button"
                          disabled={busyTodoId === selectedTodo.id}
                          onClick={() => void handleDeleteTodo(selectedTodo)}
                          className="lk-btn-danger"
                        >
                          <Trash2 className="h-3.5 w-3.5" />
                          <span>{t("确认删除", "Confirm Delete")}</span>
                        </button>
                        <button
                          type="button"
                          onClick={() => setConfirmDeleteId(null)}
                          className="lk-btn-ghost px-2"
                        >
                          {t("取消", "Cancel")}
                        </button>
                      </div>
                    ) : (
                      <button
                        type="button"
                        disabled={busyTodoId === selectedTodo.id}
                        onClick={() => setConfirmDeleteId(selectedTodo.id)}
                        title={t("删除待办", "Delete to-do")}
                        aria-label={t("删除待办", "Delete to-do")}
                        className="lk-icon-btn text-zinc-400 hover:bg-rose-500/10 hover:text-rose-600 dark:hover:text-rose-400"
                      >
                        <Trash2 className="h-3.5 w-3.5" />
                      </button>
                    )}
                  </div>
                </div>

                {/* Full Description */}
                {selectedTodo.description ? (
                  <p className="whitespace-pre-wrap break-words rounded-xl border border-zinc-200/70 bg-zinc-50/70 p-3 text-xs leading-relaxed text-zinc-700 dark:border-zinc-800/80 dark:bg-zinc-950/60 dark:text-zinc-300">
                    {selectedTodo.description}
                  </p>
                ) : (
                  <p className="text-xs italic text-zinc-400">
                    {t("无详细描述", "No additional description provided")}
                  </p>
                )}

                {/* Schedule Metadata (if scheduled) */}
                {(selectedTodo.schedule_kind || selectedTodo.cron_expr || selectedTodo.next_run_at || selectedTodo.scheduled_at) && (
                  <div className="flex flex-wrap items-center gap-3 rounded-xl border border-zinc-200/70 bg-zinc-50/70 px-3 py-2 text-[11px] text-zinc-600 dark:border-zinc-800 dark:bg-zinc-950/50 dark:text-zinc-300">
                    <span className="inline-flex items-center gap-1 font-medium">
                      <CalendarClock className="h-3.5 w-3.5 text-indigo-500" />
                      {t("调度计划", "Schedule")}:
                    </span>
                    {selectedTodo.schedule_kind && (
                      <span className="font-mono">{selectedTodo.schedule_kind}</span>
                    )}
                    {selectedTodo.cron_expr && (
                      <span className="rounded bg-zinc-200/70 px-1.5 py-0.25 font-mono text-[10px] dark:bg-zinc-800">
                        {selectedTodo.cron_expr}
                      </span>
                    )}
                    {(selectedTodo.next_run_at || selectedTodo.scheduled_at) && (
                      <span className="text-zinc-500 dark:text-zinc-400">
                        {t("下次运行：", "Next run: ")}
                        {formatDateTime(selectedTodo.next_run_at ?? selectedTodo.scheduled_at)}
                      </span>
                    )}
                  </div>
                )}

                {/* Execution Timestamps & Conversation ID */}
                <div className="flex flex-wrap items-center gap-x-4 gap-y-1.5 border-t border-zinc-100 pt-3 text-[11px] text-zinc-500 dark:border-zinc-800/80 dark:text-zinc-400">
                  <span className="font-mono text-[10px] text-zinc-400">ID: {selectedTodo.id}</span>
                  <span>
                    {t("创建：", "Created: ")}
                    {formatDateTime(selectedTodo.created_at)}
                  </span>
                  {(selectedTodo.started_at || selectedTodo.executed_at) && (
                    <span>
                      {t("开始：", "Started: ")}
                      {formatDateTime(selectedTodo.started_at ?? selectedTodo.executed_at)}
                    </span>
                  )}
                  {(selectedTodo.finished_at || selectedTodo.completed_at) && (
                    <span>
                      {t("结束：", "Finished: ")}
                      {formatDateTime(selectedTodo.finished_at ?? selectedTodo.completed_at)}
                    </span>
                  )}
                  {(() => {
                    const dur = formatDurationLabel(
                      selectedTodo.started_at ?? selectedTodo.executed_at,
                      selectedTodo.finished_at ?? selectedTodo.completed_at
                    );
                    return dur ? (
                      <span className="rounded bg-zinc-100 px-1.5 py-0.25 font-mono text-[10px] text-zinc-700 dark:bg-zinc-800 dark:text-zinc-200">
                        {dur}
                      </span>
                    ) : null;
                  })()}
                  {selectedTodo.conversation_id && (
                    <button
                      type="button"
                      onClick={() => handleCopy("conv", selectedTodo.conversation_id!)}
                      title={t("复制会话 ID", "Copy conversation_id")}
                      className="inline-flex items-center gap-1 rounded bg-zinc-100 px-1.5 py-0.25 font-mono text-[10px] text-zinc-600 transition hover:bg-zinc-200/80 dark:bg-zinc-800 dark:text-zinc-300 dark:hover:bg-zinc-700"
                    >
                      <span>conv: {selectedTodo.conversation_id}</span>
                      {copiedKey === "conv" ? (
                        <Check className="h-2.5 w-2.5 text-emerald-500" />
                      ) : (
                        <Copy className="h-2.5 w-2.5 opacity-60" />
                      )}
                    </button>
                  )}
                </div>
              </div>

              {/* Prominent Result Return Card */}
              <div
                className={`lk-card space-y-3 ${
                  selectedTodo.status === "completed"
                    ? "border-emerald-300/70 dark:border-emerald-500/35"
                    : selectedTodo.status === "failed"
                    ? "border-rose-300/70 dark:border-rose-500/35"
                    : selectedTodo.status === "running" || selectedTodo.status === "queued"
                    ? "border-indigo-300/70 dark:border-indigo-500/35"
                    : ""
                }`}
              >
                <div className="lk-row-between">
                  <div className="flex items-center gap-2">
                    {selectedTodo.status === "completed" ? (
                      <CheckCircle2 className="h-4 w-4 text-emerald-500" />
                    ) : selectedTodo.status === "failed" ? (
                      <AlertCircle className="h-4 w-4 text-rose-500" />
                    ) : selectedTodo.status === "running" || selectedTodo.status === "queued" ? (
                      <Loader2 className="h-4 w-4 animate-spin text-indigo-500" />
                    ) : (
                      <Sparkles className="h-4 w-4 text-zinc-400" />
                    )}
                    <h3 className="text-sm font-semibold text-zinc-900 dark:text-zinc-100">
                      {t("执行结果回传", "Result Return")}
                    </h3>
                  </div>

                  {formattedResult.prettyJson && (
                    <button
                      type="button"
                      onClick={() => handleCopy("result_json", formattedResult.prettyJson)}
                      className="lk-btn-ghost px-2 py-1 text-[11px]"
                    >
                      {copiedKey === "result_json" ? (
                        <Check className="h-3 w-3 text-emerald-500" />
                      ) : (
                        <Copy className="h-3 w-3" />
                      )}
                      <span>{copiedKey === "result_json" ? t("已复制", "Copied") : t("复制 JSON", "Copy JSON")}</span>
                    </button>
                  )}
                </div>

                {/* Live In-Flight Banner */}
                {(selectedTodo.status === "queued" || selectedTodo.status === "running") && (
                  <div className="flex items-center gap-2.5 rounded-xl border border-indigo-200/80 bg-indigo-50/70 px-3.5 py-3 text-xs text-indigo-800 dark:border-indigo-500/30 dark:bg-indigo-500/12 dark:text-indigo-200">
                    <Loader2 className="h-4 w-4 shrink-0 animate-spin text-indigo-500" />
                    <div>
                      <div className="font-medium">
                        {selectedTodo.status === "queued"
                          ? t("已进入执行队列，等待 Agent 接单...", "Queued and waiting for an agent...")
                          : t("Agent 正在自动处理中，完成后结果将自动回传...", "Agent is actively processing this item; results will appear automatically...")}
                      </div>
                      {selectedTodo.conversation_id && (
                        <div className="mt-0.5 font-mono text-[10px] opacity-80">
                          conversation_id: {selectedTodo.conversation_id}
                        </div>
                      )}
                    </div>
                  </div>
                )}

                {/* Error Callout */}
                {selectedTodo.error_message && (
                  <div className="rounded-xl border border-rose-300/70 bg-rose-50/80 p-3 text-xs text-rose-800 dark:border-rose-500/35 dark:bg-rose-500/12 dark:text-rose-200">
                    <div className="mb-1 flex items-center gap-1.5 font-semibold">
                      <AlertCircle className="h-3.5 w-3.5 shrink-0" />
                      <span>{t("错误信息", "Error Message")}</span>
                    </div>
                    <p className="whitespace-pre-wrap break-words leading-relaxed">
                      {selectedTodo.error_message}
                    </p>
                  </div>
                )}

                {/* Result Summary */}
                {selectedTodo.result_summary && (
                  <div className="rounded-xl border border-emerald-200/80 bg-emerald-50/60 p-3.5 dark:border-emerald-500/25 dark:bg-emerald-500/10">
                    <div className="mb-1 text-[11px] font-semibold uppercase tracking-wide text-emerald-700 dark:text-emerald-300">
                      {t("结论摘要", "Summary")}
                    </div>
                    <p className="whitespace-pre-wrap break-words text-xs font-medium leading-relaxed text-zinc-900 dark:text-zinc-100">
                      {selectedTodo.result_summary}
                    </p>
                  </div>
                )}

                {/* Structured Highlights (actions_taken / findings / next_steps) */}
                {(formattedResult.actionsTaken.length > 0 ||
                  formattedResult.findings.length > 0 ||
                  formattedResult.nextSteps.length > 0) && (
                  <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                    {formattedResult.actionsTaken.length > 0 && (
                      <div className="lk-subcard p-3">
                        <div className="mb-1.5 text-[11px] font-semibold text-zinc-700 dark:text-zinc-200">
                          {t("已执行动作", "Actions Taken")}
                        </div>
                        <ul className="space-y-1 text-[11px] text-zinc-600 dark:text-zinc-300">
                          {formattedResult.actionsTaken.map((step, idx) => (
                            <li key={idx} className="flex items-start gap-1.5">
                              <Check className="mt-0.5 h-3 w-3 shrink-0 text-emerald-500" />
                              <span className="break-words">{step}</span>
                            </li>
                          ))}
                        </ul>
                      </div>
                    )}

                    {formattedResult.findings.length > 0 && (
                      <div className="lk-subcard p-3">
                        <div className="mb-1.5 text-[11px] font-semibold text-zinc-700 dark:text-zinc-200">
                          {t("关键发现", "Findings")}
                        </div>
                        <ul className="space-y-1 text-[11px] text-zinc-600 dark:text-zinc-300">
                          {formattedResult.findings.map((finding, idx) => (
                            <li key={idx} className="flex items-start gap-1.5">
                              <span className="mt-1.5 h-1.5 w-1.5 shrink-0 rounded-full bg-indigo-500" />
                              <span className="break-words">{finding}</span>
                            </li>
                          ))}
                        </ul>
                      </div>
                    )}

                    {formattedResult.nextSteps.length > 0 && (
                      <div className="lk-subcard p-3 sm:col-span-2">
                        <div className="mb-1.5 text-[11px] font-semibold text-zinc-700 dark:text-zinc-200">
                          {t("后续建议", "Next Steps")}
                        </div>
                        <ul className="space-y-1 text-[11px] text-zinc-600 dark:text-zinc-300">
                          {formattedResult.nextSteps.map((step, idx) => (
                            <li key={idx} className="flex items-start gap-1.5">
                              <ArrowRight className="mt-0.5 h-3 w-3 shrink-0 text-amber-500" />
                              <span className="break-words">{step}</span>
                            </li>
                          ))}
                        </ul>
                      </div>
                    )}
                  </div>
                )}

                {/* Full Result Payload JSON */}
                {formattedResult.prettyJson && (
                  <div>
                    <div className="mb-1.5 flex items-center gap-1.5 text-[11px] font-medium text-zinc-500 dark:text-zinc-400">
                      <FileJson className="h-3.5 w-3.5" />
                      <span>{t("完整回传负载 (result_payload)", "Full Result Payload (result_payload)")}</span>
                    </div>
                    <pre className="max-h-80 overflow-auto rounded-xl border border-zinc-200/80 bg-zinc-950 p-3 font-mono text-[11px] leading-relaxed text-emerald-300 dark:border-zinc-800">
                      {formattedResult.prettyJson}
                    </pre>
                  </div>
                )}

                {/* Empty Result Placeholder */}
                {!selectedTodo.result_summary &&
                  !formattedResult.hasContent &&
                  !selectedTodo.error_message &&
                  selectedTodo.status !== "queued" &&
                  selectedTodo.status !== "running" && (
                    <div className="rounded-xl border border-dashed border-zinc-200 bg-zinc-50/70 px-4 py-6 text-center text-xs text-zinc-500 dark:border-zinc-800 dark:bg-zinc-950/50 dark:text-zinc-400">
                      {selectedTodo.status === "pending"
                        ? t(
                            "尚未执行，点击右上角「立即执行」让 Agent 自动处理并回传结果。",
                            'Not executed yet. Click "Run Now" above to dispatch an agent and populate results.'
                          )
                        : t("暂无回传结果内容。", "No returned result payload recorded.")}
                    </div>
                  )}
              </div>

              {/* Event Payload Card */}
              <div className="lk-card space-y-2">
                <div className="lk-row-between">
                  <div className="flex items-center gap-1.5 text-xs font-semibold text-zinc-800 dark:text-zinc-200">
                    <FileJson className="h-3.5 w-3.5 text-zinc-400" />
                    <span>{t("输入事件负载 (event_payload)", "Incoming Event Payload (event_payload)")}</span>
                  </div>
                  {eventPayloadJson && (
                    <button
                      type="button"
                      onClick={() => handleCopy("event_json", eventPayloadJson)}
                      className="lk-btn-ghost px-2 py-1 text-[11px]"
                    >
                      {copiedKey === "event_json" ? (
                        <Check className="h-3 w-3 text-emerald-500" />
                      ) : (
                        <Copy className="h-3 w-3" />
                      )}
                      <span>{copiedKey === "event_json" ? t("已复制", "Copied") : t("复制", "Copy")}</span>
                    </button>
                  )}
                </div>

                {eventPayloadJson ? (
                  <pre className="max-h-64 overflow-auto rounded-xl border border-zinc-200/80 bg-zinc-100/80 p-3 font-mono text-[11px] leading-relaxed text-zinc-700 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-300">
                    {eventPayloadJson}
                  </pre>
                ) : (
                  <p className="text-[11px] text-zinc-400">
                    {t("此待办未附带结构化事件负载。", "No structured event payload attached to this to-do.")}
                  </p>
                )}
              </div>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
