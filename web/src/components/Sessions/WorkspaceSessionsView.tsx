import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  AlertCircle, AlertTriangle, ArrowDown, Bot, CheckCircle2, ChevronDown, ChevronRight, Clock, CornerDownRight, FolderGit2, FolderPlus, GitBranch, Layers, Link2, Loader2, MessageSquare, PanelLeftClose, PanelLeftOpen, PanelRightOpen, Play, Plus, RefreshCw, Search, Send, ShieldCheck, Sparkles, User, Wrench, X, XCircle,
} from "lucide-react";
import { useI18n } from "../../i18n";
import type { LokiroStore } from "../../state/useLokiroStore";
import { formatWorkspacePathSummary } from "../../state/workspaceSync";
import type { AgentProvider, AuditEvent, DiscussionMessage, IsolationMode, TaskNode, TaskSessionDetail, TaskSessionSummary, TaskStatus } from "../../types";
import { filterWorkspaceSessionGroups, summaryToLiveActivity } from "../../utils/sessionWorkbench";
import {
  ANTIGRAVITY_STANDALONE_PROJECT_ID, antigravityProjectPathMatches, deriveWorkspaceAntigravityBinding, deriveWorkspaceNameFromPath, findWorkspaceByWorkingPath, getDiscoveredProjectProvider, isStandaloneAntigravityProjectId, normalizeWorkingPath,
} from "../../utils/workspacePath";
import { isOverlyLongTaskTitle, resolveReadableTaskTitle } from "../../utils/taskTitle";
import { TaskInspectorDrawer } from "../BoardAndDag/TaskInspectorDrawer";
import { ModalShell } from "../shared/ModalShell";
import { ProviderBadge, TASK_STATUS_META, TaskStatusPill } from "../shared/StatusBadges";
import { TaskConversationBadge } from "../shared/TaskConversationBadge";
import { WorkspacePathPicker } from "../shared/WorkspacePathPicker";

interface WorkspaceSessionsViewProps { store: LokiroStore; }

type TimelineEntry = | { kind: "message"; id: string; timestamp: string; message: DiscussionMessage }
  | { kind: "event"; id: string; timestamp: string; event: AuditEvent };

function formatRelativeTime(isoStr: string | undefined | null, t: (zh: string, en: string) => string): string {
  if (!isoStr) return "";
  const ms = Date.parse(isoStr);
  if (!Number.isFinite(ms)) return "";
  const diffSec = Math.max(0, Math.floor((Date.now() - ms) / 1000));
  if (diffSec < 60) return t("刚刚", "just now");
  const diffMin = Math.floor(diffSec / 60);
  if (diffMin < 60) return t(`${diffMin} 分钟前`, `${diffMin}m ago`);
  const diffHr = Math.floor(diffMin / 60);
  if (diffHr < 24) return t(`${diffHr} 小时前`, `${diffHr}h ago`);
  const diffDay = Math.floor(diffHr / 24);
  return t(`${diffDay} 天前`, `${diffDay}d ago`);
}

function formatClockTime(isoStr: string): string {
  const d = new Date(isoStr);
  if (Number.isNaN(d.getTime())) return "";
  return d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" });
}

function describeAuditEvent(ev: AuditEvent, t: (zh: string, en: string) => string): { title: string; detail?: string; tone: "neutral" | "info" | "success" | "warning" | "error" } {
  const p = (ev.payload ?? {}) as Record<string, unknown>;
  const str = (key: string) => (typeof p[key] === "string" && (p[key] as string).trim() ? (p[key] as string).trim() : undefined);

  switch (ev.event_type) {
    case "task.created":
      return { title: t("创建任务", "Task created"), detail: str("working_path") ? `${t("工作路径", "Path")}: ${str("working_path")}` : str("title"), tone: "neutral" };
    case "orchestrator.step_dispatched": {
      const isRollup = str("step_role") === "parent_rollup" || str("phase") === "optimizing";
      return {
        title: isRollup ? t("已调度父节点合并优化", "Parent rollup optimization dispatched") : t("已调度执行", "Execution dispatched"),
        detail: [str("provider"), str("model"), str("conversation_id") ? `#${str("conversation_id")!.slice(0, 8)}` : undefined]
          .filter(Boolean)
          .join(" · "),
        tone: "info",
      };
    }
    case "task.decompose_dispatched": return { title: t("启动 AI 拆解", "AI decomposition started"), detail: [str("provider"), str("model")].filter(Boolean).join(" · "), tone: "info" };
    case "task.decompose_completed":
      return {
        title: t("AI 拆解完成", "AI decomposition completed"),
        detail: str("summary") ?? (typeof p.created_count === "number" ? t(`生成 ${p.created_count} 个子任务`, `Created ${p.created_count} subtasks`) : undefined),
        tone: "success",
      };
    case "task.decompose_failed": case "task.failed": return { title: ev.event_type === "task.decompose_failed" ? t("AI 拆解失败", "Decomposition failed") : t("任务执行失败", "Task failed"), detail: str("error") ?? str("reason") ?? str("message"), tone: "error" };
    case "agent.conversation_state": case "task.conversation_state":
      return {
        title: `${t("对话状态", "Conversation")}: ${str("run_state") ?? str("state") ?? "update"}`,
        detail: str("summary") ?? str("model"), tone: str("run_state") === "RUN_STATE_RUNNING" ? "info" : "neutral",
      };
    case "task.progress":
      return {
        title:
          typeof p.percent === "number" ? `${t("执行进度", "Progress")} (${p.percent}%)` : t("执行进度", "Progress update"),
        detail: str("message") ?? str("summary"), tone: "info",
      };
    case "agent.tool_call":
      return { title: `${t("工具调用", "Tool call")}: ${str("tool_name") ?? str("tool") ?? "tool"}`, detail: str("summary") ?? str("message"), tone: "neutral" };
    case "task.handoff": return { title: t("提交交接摘要", "Handoff submitted"), detail: str("handoff_summary") ?? str("diff_summary") ?? str("summary"), tone: "success" };
    case "approval.requested": return { title: t("请求人工审批", "Approval requested"), detail: str("title") ?? str("kind"), tone: "warning" };
    case "approval.resolved": return { title: t("审批已处理", "Approval resolved"), detail: str("decision") ?? str("decision_note"), tone: str("decision") === "rejected" ? "error" : "success" };
    case "worktree.created": return { title: t("工作树已创建", "Worktree created"), detail: str("branch") ?? str("worktree_path"), tone: "info" };
    case "worktree.merge_started": {
      const merged = typeof p.merged_child_count === "number" ? p.merged_child_count : undefined;
      const total = typeof p.total_child_count === "number" ? p.total_child_count : undefined;
      const progress =
        merged !== undefined && total !== undefined && total > 0 ? ` (${merged}/${total})` : "";
      const route =
        str("branch") && str("target_branch") ? `${str("branch")} → ${str("target_branch")}` : str("branch");
      return { title: `${t("开始合并子分支", "Worktree merge started")}${progress}`, detail: route, tone: "info" };
    }
    case "worktree.merged": {
      const merged = typeof p.merged_child_count === "number" ? p.merged_child_count : undefined;
      const total = typeof p.total_child_count === "number" ? p.total_child_count : undefined;
      const progress =
        merged !== undefined && total !== undefined && total > 0 ? ` (${merged}/${total})` : "";
      const route =
        str("branch") && str("target_branch") ? `${str("branch")} → ${str("target_branch")}` : str("branch");
      return {
        title: `${t("子分支合并完成", "Worktree merged")}${progress}`,
        detail: [route, str("merge_sha") ? `#${str("merge_sha")!.slice(0, 8)}` : undefined]
          .filter(Boolean)
          .join(" · "),
        tone: "success",
      };
    }
    case "worktree.merge_conflict": return { title: t("检测到合并冲突", "Merge conflict detected"), detail: (Array.isArray(p.conflicted_files) && p.conflicted_files.length > 0 ? (p.conflicted_files as string[]).join(", ") : undefined) ?? str("branch"), tone: "warning" };
    case "worktree.conflict_party_responded": return { title: t("冲突协同响应", "Conflict party responded"), detail: str("summary") ?? str("role"), tone: "info" };
    case "worktree.merge_conflict_resolved": return { title: t("合并冲突已解决", "Merge conflict resolved"), detail: str("summary") ?? str("merge_sha"), tone: "success" };
    case "worktree.merge_conflict_escalated": return { title: t("合并冲突升级人工介入", "Merge conflict escalated"), detail: str("error") ?? str("summary"), tone: "error" };
    case "worktree.merge_failed": return { title: t("分支合并失败", "Worktree merge failed"), detail: str("error") ?? str("branch"), tone: "error" };
    case "discussion.message_posted": return { title: t("频道新消息", "Channel message posted"), detail: str("channel_name") ?? str("channel"), tone: "neutral" };
    default: return { title: ev.event_type, detail: str("message") ?? str("summary") ?? str("error"), tone: "neutral" };
  }
}

const SESSIONS_SIDEBAR_COLLAPSED_KEY = "lokiro-sessions-sidebar-collapsed";
const STICKY_BOTTOM_THRESHOLD_PX = 80;

export function WorkspaceSessionsView({ store }: WorkspaceSessionsViewProps) {
  const { t, locale } = useI18n();
  const [searchQuery, setSearchQuery] = useState("");
  const [includeDone, setIncludeDone] = useState(true);
  const [sidebarCollapsed, setSidebarCollapsed] = useState<boolean>(() => {
    try {
      return window.localStorage.getItem(SESSIONS_SIDEBAR_COLLAPSED_KEY) === "1";
    } catch {
      return false;
    }
  });
  const [collapsedWorkspaces, setCollapsedWorkspaces] = useState<Record<string, boolean>>({});
  const [timelineFilter, setTimelineFilter] = useState<"all" | "messages" | "events">("all");
  const [showInspectorDrawer, setShowInspectorDrawer] = useState(false);
  const [showTaskSummary, setShowTaskSummary] = useState(false);
  const [showIdleConvDetail, setShowIdleConvDetail] = useState(false);

  // Task session detail state
  const [focusedTaskId, setFocusedTaskId] = useState<string | null>(store.selectedTaskId);
  const [sessionDetail, setSessionDetail] = useState<TaskSessionDetail | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [detailError, setDetailError] = useState<string | null>(null);
  const [composerText, setComposerText] = useState("");
  const [sendingMsg, setSendingMsg] = useState(false);
  const [resolvingApprovalId, setResolvingApprovalId] = useState<string | null>(null);
  const [approvalFeedbackMode, setApprovalFeedbackMode] = useState<null | "continue" | "rejected">(null);
  const [approvalFeedbackText, setApprovalFeedbackText] = useState("");
  const approvalFeedbackInputRef = useRef<HTMLTextAreaElement | null>(null);

  // Create task by working path modal state
  const [showCreateByPath, setShowCreateByPath] = useState(false);
  const [showCreateMore, setShowCreateMore] = useState(false);
  const [workingPathInput, setWorkingPathInput] = useState("");
  const [workspaceNameInput, setWorkspaceNameInput] = useState("");
  const [workspaceProjectIdInput, setWorkspaceProjectIdInput] = useState("");
  const [taskTitleInput, setTaskTitleInput] = useState("");
  const [taskDescInput, setTaskDescInput] = useState("");
  const [taskStatusInput, setTaskStatusInput] = useState<TaskStatus>("ready");
  const [taskIsoInput, setTaskIsoInput] = useState<IsolationMode>("git_worktree");
  const [taskProviderInput, setTaskProviderInput] = useState<AgentProvider | "">("antigravity");
  const [syncingProjectWsId, setSyncingProjectWsId] = useState<string | null>(null);
  const [manualBindOpen, setManualBindOpen] = useState(false);
  const [manualBindProjectId, setManualBindProjectId] = useState("");
  const [taskWriteScopeInput, setTaskWriteScopeInput] = useState("");
  const [creatingByPath, setCreatingByPath] = useState(false);
  const [generatingSessionTitle, setGeneratingSessionTitle] = useState(false);

  const timelineScrollRef = useRef<HTMLDivElement | null>(null);
  const timelineEndRef = useRef<HTMLDivElement | null>(null);
  const isNearBottomRef = useRef(true);
  const prevTimelineMetaRef = useRef<{ taskId: string | null; count: number }>({ taskId: null, count: 0 });
  const [showJumpToLatest, setShowJumpToLatest] = useState(false);
  const [unseenTimelineCount, setUnseenTimelineCount] = useState(0);

  const toggleSidebarCollapsed = () => {
    setSidebarCollapsed((prev) => {
      const next = !prev;
      try {
        window.localStorage.setItem(SESSIONS_SIDEBAR_COLLAPSED_KEY, next ? "1" : "0");
      } catch {
        // Ignore storage quota / privacy errors
      }
      return next;
    });
  };

  const scrollTimelineToBottom = useCallback((behavior: ScrollBehavior = "smooth") => {
    isNearBottomRef.current = true;
    setShowJumpToLatest(false);
    setUnseenTimelineCount(0);
    timelineEndRef.current?.scrollIntoView({ behavior, block: "end" });
  }, []);

  const handleTimelineScroll = useCallback(() => {
    const el = timelineScrollRef.current;
    if (!el) return;
    const distance = el.scrollHeight - el.scrollTop - el.clientHeight;
    const nearBottom = distance <= STICKY_BOTTOM_THRESHOLD_PX;
    isNearBottomRef.current = nearBottom;
    if (nearBottom) {
      setShowJumpToLatest(false);
      setUnseenTimelineCount(0);
    } else if (el.scrollHeight > el.clientHeight + STICKY_BOTTOM_THRESHOLD_PX) {
      setShowJumpToLatest(true);
    }
  }, []);

  const filteredGroups = useMemo(() => filterWorkspaceSessionGroups(store.workspaceSessionGroups, searchQuery, includeDone), [includeDone, searchQuery, store.workspaceSessionGroups]);

  // Flatten task summaries for fast lookup
  const summaryByTaskId = useMemo(() => {
    const map = new Map<string, { workspaceId: string; normalizedPath: string; summary: TaskSessionSummary }>();
    for (const grp of store.workspaceSessionGroups) {
      for (const item of grp.tasks) { map.set(item.task.id, { workspaceId: grp.workspace.id, normalizedPath: grp.normalized_root_path, summary: item }); }
    }
    return map;
  }, [store.workspaceSessionGroups]);

  // Keep focusedTaskId initialized to either store.selectedTaskId or the most active task
  useEffect(() => {
    if (store.selectedTaskId && store.selectedTaskId !== focusedTaskId) { setFocusedTaskId(store.selectedTaskId); return; }
    if (!focusedTaskId && store.workspaceSessionGroups.length > 0) {
      const firstActiveGroup = store.workspaceSessionGroups.find((g) => g.workspace.id === store.activeWorkspaceId && g.tasks.length > 0) ?? store.workspaceSessionGroups.find((g) => g.tasks.length > 0);
      if (firstActiveGroup?.tasks[0]) { setFocusedTaskId(firstActiveGroup.tasks[0].task.id); }
    }
  }, [focusedTaskId, store.activeWorkspaceId, store.selectedTaskId, store.workspaceSessionGroups]);

  const fetchSessionDetail = useCallback(
    async (taskId: string, silent = false) => {
      if (!silent) { setDetailLoading(true); setDetailError(null); }
      try {
        const detail = await store.loadTaskSession(taskId);
        setSessionDetail(detail);
        setDetailError(null);
      } catch (err) {
        if (!silent) { setDetailError(err instanceof Error ? err.message : t("加载任务会话失败", "Failed to load task session")); }
      } finally { if (!silent) setDetailLoading(false); }
    },
    [store, t]
  );

  useEffect(() => {
    setShowTaskSummary(false);
    setShowIdleConvDetail(false);
    if (!focusedTaskId) { setSessionDetail(null); return; }
    void fetchSessionDetail(focusedTaskId);
  }, [focusedTaskId, fetchSessionDetail]);

  const latestAuditSeq = store.auditEvents.length > 0 ? store.auditEvents[store.auditEvents.length - 1].seq : 0;

  // Quietly refresh detail when live audit events / channels / approvals update in active workspace
  useEffect(() => {
    if (!focusedTaskId) return;
    const timer = window.setTimeout(() => { void fetchSessionDetail(focusedTaskId, true); }, 300);
    return () => window.clearTimeout(timer);
  }, [focusedTaskId, fetchSessionDetail, latestAuditSeq, store.approvals, store.tasks, store.worktreeConflicts, store.messagesByChannel]);

  useEffect(() => {
    if (!showCreateByPath) return;
    const onKeyDown = (e: KeyboardEvent) => { if (e.key === "Escape") { e.preventDefault(); setShowCreateByPath(false); } };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [showCreateByPath]);

  const handleSelectTask = async (workspaceId: string, taskId: string) => {
    setFocusedTaskId(taskId);
    if (workspaceId !== store.activeWorkspaceId) { await store.selectWorkspace(workspaceId, { preserveTaskId: taskId }); } else { store.setSelectedTaskId(taskId); }
  };

  const openCreateModalForPath = (prefillPath?: string) => {
    const fallbackPath = prefillPath ?? store.activeWorkspace?.root_path ?? store.workspaceSessionGroups[0]?.normalized_root_path ?? "";
    setWorkingPathInput(normalizeWorkingPath(fallbackPath) || fallbackPath);
    setWorkspaceNameInput("");
    setWorkspaceProjectIdInput("");
    setTaskTitleInput("");
    setTaskDescInput("");
    setTaskStatusInput("ready");
    setTaskWriteScopeInput("");
    setShowCreateMore(false);
    setShowCreateByPath(true);
    void store.refreshAntigravityProjects({ silent: true });
  };

  const handleSyncWorkspaceProject = async (workspaceId: string, explicitProjectId?: string) => {
    if (syncingProjectWsId) return;
    setSyncingProjectWsId(workspaceId);
    try {
      await store.resolveWorkspaceAntigravityProject(
        workspaceId,
        explicitProjectId !== undefined ? { antigravity_project_id: explicitProjectId.trim() || null } : { create_if_missing: true }
      );
      setManualBindOpen(false);
      setManualBindProjectId("");
      if (focusedTaskId) { void fetchSessionDetail(focusedTaskId, true); }
    } catch (err) {
      store.notify("error", err instanceof Error ? err.message : t("同步 Antigravity 项目失败", "Failed to sync Antigravity project"));
    } finally { setSyncingProjectWsId(null); }
  };

  const matchedExistingWorkspace = useMemo(() => findWorkspaceByWorkingPath(store.workspaces, workingPathInput), [store.workspaces, workingPathInput]);
  const normalizedPathPreview = useMemo(() => normalizeWorkingPath(workingPathInput), [workingPathInput]);
  const derivedNewWsName = useMemo(() => deriveWorkspaceNameFromPath(normalizedPathPreview), [normalizedPathPreview]);
  const createByPathDraftBinding = useMemo(() => {
    if (!normalizedPathPreview) return null;
    const effectiveProjectId =
      workspaceProjectIdInput.trim() || matchedExistingWorkspace?.antigravity_project_id || null;
    return deriveWorkspaceAntigravityBinding(
      {
        name: matchedExistingWorkspace?.name || workspaceNameInput.trim() || derivedNewWsName || "workspace",
        root_path: normalizedPathPreview,
        antigravity_project_id: effectiveProjectId,
      },
      store.antigravityProjects,
      store.hostAntigravityProjectId,
      store.hostWorkspaceRoot
    );
  }, [normalizedPathPreview, workspaceProjectIdInput, matchedExistingWorkspace, workspaceNameInput, derivedNewWsName, store.antigravityProjects, store.hostAntigravityProjectId, store.hostWorkspaceRoot]);

  useEffect(() => {
    if (showCreateByPath && createByPathDraftBinding?.status === "mismatch") {
      setShowCreateMore(true);
    }
  }, [showCreateByPath, createByPathDraftBinding?.status]);

  const handleCreateTaskByPath = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!normalizedPathPreview || !taskTitleInput.trim() || creatingByPath) return;
    setCreatingByPath(true);
    try {
      const res = await store.createTaskByWorkingPath({
        working_path: normalizedPathPreview, workspace_name: !matchedExistingWorkspace && workspaceNameInput.trim() ? workspaceNameInput.trim() : undefined, antigravity_project_id: workspaceProjectIdInput.trim() || undefined, title: taskTitleInput.trim(), description: taskDescInput.trim(), status: taskStatusInput,
        kanban_column: taskStatusInput, isolation_mode: taskIsoInput, preferred_provider: taskProviderInput ? taskProviderInput : null, write_scope: taskWriteScopeInput
          .split(",")
          .map((s) => s.trim())
          .filter(Boolean),
      });
      setShowCreateByPath(false);
      setCollapsedWorkspaces((prev) => ({ ...prev, [res.workspace.id]: false }));
      setFocusedTaskId(res.task.id);
      void fetchSessionDetail(res.task.id);
    } catch (err) {
      store.notify("error", err instanceof Error ? err.message : t("按路径创建任务失败", "Failed to create task by path"));
    } finally { setCreatingByPath(false); }
  };

  const handleSendMessage = async (e?: React.FormEvent) => {
    e?.preventDefault();
    if (!focusedTaskId || !composerText.trim() || sendingMsg) return;
    setSendingMsg(true);
    try {
      const primaryChannelId = sessionDetail?.channels[0]?.id;
      await store.postTaskSessionMessage(focusedTaskId, { content: composerText.trim(), sender_name: "Human Director", channel_id: primaryChannelId });
      setComposerText("");
      await fetchSessionDetail(focusedTaskId, true);
      window.setTimeout(() => { scrollTimelineToBottom("smooth"); }, 60);
    } catch (err) {
      store.notify("error", err instanceof Error ? err.message : t("发送指令失败", "Failed to send message"));
    } finally { setSendingMsg(false); }
  };

  const handleQuickApproval = async (
    approvalId: string,
    decision: "approved" | "rejected" | "continue",
    note?: string
  ) => {
    const trimmed = note?.trim() ?? "";
    if (decision === "continue" && !trimmed) {
      store.notify(
        "info",
        t("请先填写补充要求或修改意见，再点击继续推进。", "Please enter supplemental instructions before continuing.")
      );
      approvalFeedbackInputRef.current?.focus();
      return;
    }

    setResolvingApprovalId(approvalId);
    try {
      await store.resolveApproval(approvalId, {
        decision,
        decided_by: "human_director",
        decision_note:
          trimmed ||
          (decision === "approved"
            ? t("已在多任务会话工作台快捷验收通过", "Approved from Workspace Sessions workbench")
            : undefined),
        human_note: trimmed || undefined,
        supplement: decision === "continue" ? trimmed : undefined,
        auto_redispatch: decision === "continue" ? true : undefined,
      });
      setApprovalFeedbackMode(null);
      setApprovalFeedbackText("");
      if (focusedTaskId) { await fetchSessionDetail(focusedTaskId, true); }
      void store.refreshWorkspaceSessions({ silent: true });
    } catch (err) {
      store.notify("error", err instanceof Error ? err.message : t("审批操作失败", "Approval action failed"));
    } finally { setResolvingApprovalId(null); }
  };

  const focusedSummaryEntry = focusedTaskId ? summaryByTaskId.get(focusedTaskId) : undefined;
  const focusedTask: TaskNode | null = sessionDetail?.task ?? focusedSummaryEntry?.summary.task ?? store.tasks.find((task) => task.id === focusedTaskId) ?? null;

  const focusedActivity = useMemo(() => {
    if (!focusedTask) return null;
    const localAct = focusedTask.workspace_id === store.activeWorkspaceId ? store.taskActivityById[focusedTask.id] : undefined;
    if (focusedSummaryEntry) { return summaryToLiveActivity(focusedSummaryEntry.summary, localAct); }
    if (localAct) return localAct;
    if (sessionDetail?.active_conversation_id) {
      return {
        taskId: focusedTask.id, phase: "executing" as const, active: focusedTask.status === "running" || focusedTask.status === "claimed", conversationId: sessionDetail.active_conversation_id,
        conversationState: focusedTask.status === "running" || focusedTask.status === "claimed" ? ("RUN_STATE_RUNNING" as const) : ("RUN_STATE_IDLE" as const), provider: sessionDetail.shared_session?.provider ?? focusedTask.preferred_provider ?? undefined, model: sessionDetail.shared_session?.model ?? undefined,
        sharedConversation: Boolean(sessionDetail.shared_session), sharedParentTaskId: sessionDetail.shared_session?.parent_task_id,
      };
    }
    return null;
  }, [focusedSummaryEntry, focusedTask, sessionDetail, store.activeWorkspaceId, store.taskActivityById]);

  const timelineEntries = useMemo<TimelineEntry[]>(() => {
    if (!sessionDetail) return [];
    const items: TimelineEntry[] = [];
    if (timelineFilter !== "events") {
      for (const message of sessionDetail.messages) { items.push({ kind: "message", id: `msg-${message.id}`, timestamp: message.created_at, message }); }
    }
    if (timelineFilter !== "messages") {
      for (const event of sessionDetail.events) {
        // Avoid duplicating raw discussion.message_posted entries when messages are already shown
        if (timelineFilter === "all" && event.event_type === "discussion.message_posted") { continue; }
        items.push({ kind: "event", id: `evt-${event.id}-${event.seq}`, timestamp: event.created_at, event, });
      }
    }
    items.sort((a, b) => Date.parse(a.timestamp) - Date.parse(b.timestamp));
    return items;
  }, [sessionDetail, timelineFilter]);

  const primaryPendingApprovalId = sessionDetail?.pending_approvals[0]?.id ?? null;

  useEffect(() => {
    setApprovalFeedbackMode(null);
    setApprovalFeedbackText("");
  }, [focusedTaskId, primaryPendingApprovalId]);

  // Smart sticky-bottom scrolling: follow new timeline items only when user is near bottom
  useEffect(() => {
    const prev = prevTimelineMetaRef.current;
    const count = timelineEntries.length;

    if (prev.taskId !== focusedTaskId) {
      prevTimelineMetaRef.current = { taskId: focusedTaskId, count };
      isNearBottomRef.current = true;
      setShowJumpToLatest(false);
      setUnseenTimelineCount(0);
      if (count > 0) {
        const timer = window.setTimeout(() => {
          timelineEndRef.current?.scrollIntoView({ behavior: "auto", block: "end" });
        }, 40);
        return () => window.clearTimeout(timer);
      }
      return;
    }

    if (count > prev.count) {
      const delta = count - prev.count;
      prevTimelineMetaRef.current = { taskId: focusedTaskId, count };
      if (isNearBottomRef.current) {
        const timer = window.setTimeout(() => {
          timelineEndRef.current?.scrollIntoView({ behavior: "smooth", block: "end" });
        }, 40);
        return () => window.clearTimeout(timer);
      } else {
        setUnseenTimelineCount((u) => u + delta);
        setShowJumpToLatest(true);
      }
      return;
    }

    prevTimelineMetaRef.current = { taskId: focusedTaskId, count };
  }, [focusedTaskId, timelineEntries.length]);

  const totalTasksCount = useMemo(() => store.workspaceSessionGroups.reduce((acc, g) => acc + g.task_counts.total, 0), [store.workspaceSessionGroups]);

  const isDecomposingFocused = Boolean(focusedTask && (store.decomposingTaskIds[focusedTask.id] || (focusedActivity?.phase === "decomposing" && focusedActivity.active)));

  const focusedTaskInActiveWorkspace = focusedTask ? store.tasks.find((task) => task.id === focusedTask.id) ?? focusedTask : null;

  const focusedWorkspace = useMemo(() => {
    if (sessionDetail?.workspace) { return (store.workspaces.find((w) => w.id === sessionDetail.workspace.id) ?? sessionDetail.workspace); }
    if (focusedTask) { return store.workspaces.find((w) => w.id === focusedTask.workspace_id) ?? null; }
    return store.activeWorkspace ?? null;
  }, [sessionDetail?.workspace, focusedTask, store.workspaces, store.activeWorkspace]);

  const focusedWorkspaceGroup = useMemo(
    () =>
      focusedWorkspace ? store.workspaceSessionGroups.find((g) => g.workspace.id === focusedWorkspace.id) ?? null : null,
    [focusedWorkspace, store.workspaceSessionGroups]
  );

  const focusedWorkspaceBinding = useMemo(() => {
    if (!focusedWorkspace) return null;
    return deriveWorkspaceAntigravityBinding(focusedWorkspace, store.antigravityProjects, store.hostAntigravityProjectId ?? focusedWorkspaceGroup?.host_antigravity_project_id, store.hostWorkspaceRoot ?? focusedWorkspaceGroup?.host_workspace_root);
  }, [focusedWorkspace, focusedWorkspaceGroup, store.antigravityProjects, store.hostAntigravityProjectId, store.hostWorkspaceRoot]);

  const isFocusedActivityUrgent = Boolean(
    focusedActivity &&
      (focusedActivity.active ||
        focusedActivity.phase === "merging" ||
        focusedActivity.conversationState === "failed" ||
        focusedActivity.conversationState === "RUN_STATE_CANCELLING" ||
        focusedTask?.status === "failed")
  );

  const focusedWorkspacePathRaw = normalizeWorkingPath(
    sessionDetail?.workspace.root_path ??
      store.workspaces.find((w) => w.id === focusedTask?.workspace_id)?.root_path ??
      ""
  );
  const focusedWorkspacePathShort = formatWorkspacePathSummary(focusedWorkspacePathRaw, 2);

  return (
    <div className="relative flex h-full overflow-hidden bg-zinc-50 dark:bg-zinc-950">
      {/* Left Pane: Collapsible Workspace-Grouped Multi-Task Sessions Sidebar */}
      {sidebarCollapsed ? (
        <aside className="flex w-11 shrink-0 flex-col items-center gap-2 border-r border-zinc-200/80 bg-white/95 py-2.5 dark:border-zinc-800/80 dark:bg-zinc-950/95">
          <button
            type="button"
            onClick={toggleSidebarCollapsed}
            title={t("展开工作区会话侧栏", "Expand workspace sessions sidebar")}
            aria-label={t("展开工作区会话侧栏", "Expand workspace sessions sidebar")}
            className="inline-flex h-7 w-7 items-center justify-center rounded-lg text-zinc-500 transition hover:bg-zinc-100 hover:text-zinc-900 dark:text-zinc-400 dark:hover:bg-zinc-900 dark:hover:text-zinc-100"
          >
            <PanelLeftOpen className="h-4 w-4" />
          </button>
          <button
            type="button"
            onClick={() => openCreateModalForPath()}
            title={t("按工作路径新建任务", "New task by working path")}
            aria-label={t("按工作路径新建任务", "New task by working path")}
            className="inline-flex h-7 w-7 items-center justify-center rounded-lg bg-indigo-600 text-white shadow-xs transition hover:bg-indigo-500"
          >
            <FolderPlus className="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            onClick={() => void store.refreshWorkspaceSessions()}
            title={t("刷新所有工作区会话", "Refresh all workspace sessions")}
            aria-label={t("刷新所有工作区会话", "Refresh all workspace sessions")}
            className="inline-flex h-7 w-7 items-center justify-center rounded-lg text-zinc-400 transition hover:bg-zinc-100 hover:text-zinc-900 dark:hover:bg-zinc-900 dark:hover:text-zinc-100"
          >
            <RefreshCw className={`h-3.5 w-3.5 ${store.workspaceSessionsLoading ? "animate-spin" : ""}`} />
          </button>
          <div className="mt-auto flex flex-col items-center gap-1 text-[10px] font-mono text-zinc-400" title={t(`共 ${totalTasksCount} 个任务`, `${totalTasksCount} tasks`)}>
            <Layers className="h-3.5 w-3.5 text-indigo-500" />
            <span>{totalTasksCount}</span>
          </div>
        </aside>
      ) : (
      <aside className="flex w-72 shrink-0 flex-col border-r border-zinc-200/80 bg-white/95 sm:w-80 dark:border-zinc-800/80 dark:bg-zinc-950/95">
        {/* Sidebar Header */}
        <div className="border-b border-zinc-200/80 px-3 py-2.5 dark:border-zinc-800/80">
          <div className="flex items-center justify-between gap-2">
            <div className="min-w-0">
              <div className="flex items-center gap-1.5"><Layers className="h-3.5 w-3.5 text-indigo-500" /> <h2 className="truncate text-xs font-semibold text-zinc-900 dark:text-zinc-100">{t("工作区会话", "Workspace Sessions")}</h2></div>
              <p className="mt-0.5 text-[10px] text-zinc-500 dark:text-zinc-400">{t(`${store.workspaceSessionGroups.length} 个工作路径 · ${totalTasksCount} 个任务`, `${store.workspaceSessionGroups.length} paths · ${totalTasksCount} tasks`)}</p>
            </div>

            <div className="flex shrink-0 items-center gap-1">
              <button
                type="button"
                onClick={toggleSidebarCollapsed}
                title={t("折叠会话列表栏", "Collapse sessions sidebar")}
                aria-label={t("折叠会话列表栏", "Collapse sessions sidebar")}
                className="inline-flex h-7 w-7 items-center justify-center rounded-lg text-zinc-500 transition hover:bg-zinc-100 hover:text-zinc-900 dark:text-zinc-400 dark:hover:bg-zinc-900 dark:hover:text-zinc-100"
              >
                <PanelLeftClose className="h-3.5 w-3.5" />
              </button>
              <button
                type="button"
                onClick={() => void store.refreshWorkspaceSessions()}
                title={t("刷新所有工作区会话", "Refresh all workspace sessions")}
                className="inline-flex h-7 w-7 items-center justify-center rounded-lg text-zinc-500 transition hover:bg-zinc-100 hover:text-zinc-900 dark:text-zinc-400 dark:hover:bg-zinc-900 dark:hover:text-zinc-100"
              >
                <RefreshCw className={`h-3.5 w-3.5 ${store.workspaceSessionsLoading ? "animate-spin" : ""}`}/>
              </button>
              <button type="button" onClick={() => openCreateModalForPath()} className="inline-flex items-center gap-1 rounded-lg bg-indigo-600 px-2 py-1.5 text-[11px] font-medium text-white shadow-xs transition hover:bg-indigo-500">
                <FolderPlus className="h-3.5 w-3.5" /> <span>{t("按路径新建", "New by Path")}</span>
              </button>
            </div>
          </div>

          {/* Cross-workspace search + includeDone toggle */}
          <div className="mt-2 flex items-center gap-1.5">
            <div className="relative flex-1">
              <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-zinc-400" />
              <input
                value={searchQuery}
                onChange={(e) => setSearchQuery(e.target.value)}
                placeholder={t("搜索路径、工作区、任务...", "Search path, workspace, task...")}
                className="w-full rounded-lg border border-zinc-200/90 bg-zinc-50 py-1 pl-8 pr-6 text-xs text-zinc-800 outline-none transition focus:border-indigo-500 focus:bg-white dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100 dark:focus:bg-zinc-950"
              />
              {searchQuery && (
                <button type="button" onClick={() => setSearchQuery("")} aria-label={t("清空搜索", "Clear search")} className="absolute right-1.5 top-1/2 -translate-y-1/2 rounded p-0.5 text-zinc-400 hover:text-zinc-700 dark:hover:text-zinc-200">
                  <X className="h-3 w-3" />
                </button>
              )}
            </div>
            <button
              type="button"
              onClick={() => setIncludeDone((v) => !v)}
              title={ includeDone ? t("当前显示已完成任务，点击隐藏", "Showing done tasks — click to hide") : t("已隐藏已完成任务，点击显示", "Hiding done tasks — click to show") }
              className={`shrink-0 rounded-lg border px-2 py-1 text-[11px] font-medium transition ${
                includeDone
                  ? "border-zinc-200 bg-white text-zinc-600 hover:bg-zinc-50 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-300"
                  : "border-indigo-300 bg-indigo-500/10 text-indigo-700 dark:border-indigo-500/40 dark:text-indigo-300"
              }`}
            >
              {includeDone ? t("全部", "All") : t("进行中", "Open")}
            </button>
          </div>
        </div>

        {/* Workspace Groups Tree */}
        <div className="flex-1 overflow-y-auto px-2 py-2">
          {filteredGroups.length === 0 ? (
            <div className="flex flex-col items-center justify-center rounded-xl border border-dashed border-zinc-200 px-4 py-10 text-center dark:border-zinc-800">
              <FolderGit2 className="h-7 w-7 text-zinc-300 dark:text-zinc-700" />
              <p className="mt-2 text-xs font-medium text-zinc-600 dark:text-zinc-400">{ searchQuery ? t("没有匹配的工作区或任务", "No matching workspaces or tasks") : t("暂无工作区会话", "No workspace sessions yet") }</p>
              <button type="button" onClick={() => openCreateModalForPath()} className="mt-3 inline-flex items-center gap-1 rounded-lg bg-indigo-600 px-3 py-1.5 text-xs font-medium text-white transition hover:bg-indigo-500">
                <Plus className="h-3.5 w-3.5" />
                {t("按工作路径新建任务", "Create Task by Working Path")}
              </button>
            </div>
          ) : (
            <div className="space-y-2">
              {filteredGroups.map((group) => {
                const ws = store.workspaces.find((w) => w.id === group.workspace.id) ?? group.workspace;
                const isCollapsed = Boolean(collapsedWorkspaces[ws.id]);
                const isActiveWs = ws.id === store.activeWorkspaceId;
                const groupBinding = deriveWorkspaceAntigravityBinding(ws, store.antigravityProjects, store.hostAntigravityProjectId ?? group.host_antigravity_project_id, store.hostWorkspaceRoot ?? group.host_workspace_root);
                const effectiveStatus =
                  ws.antigravity_project_id || store.antigravityProjects.length > 0 ? groupBinding.status : group.project_binding_status ?? groupBinding.status;
                const isSyncingGroup = syncingProjectWsId === ws.id;
                const shortPath = formatWorkspacePathSummary(group.normalized_root_path, 2);

                return (
                  <div key={ws.id} className={`rounded-xl border transition ${ isActiveWs ? "border-indigo-200/90 bg-indigo-50/30 dark:border-indigo-500/30 dark:bg-indigo-950/15" : "border-zinc-200/80 bg-zinc-50/50 dark:border-zinc-800/80 dark:bg-zinc-900/35" }`}>
                    {/* Compact 2-Line Workspace Group Header */}
                    <div className="flex items-start justify-between gap-1.5 px-2 py-1.5">
                      <button type="button" onClick={() => setCollapsedWorkspaces((prev) => ({ ...prev, [ws.id]: !prev[ws.id] })) } className="flex min-w-0 flex-1 items-start gap-1.5 text-left">
                        <span className="mt-0.5 text-zinc-400">{isCollapsed ? (<ChevronRight className="h-3.5 w-3.5" />) : (<ChevronDown className="h-3.5 w-3.5" />)}</span>
                        <div className="min-w-0 flex-1">
                          <div className="flex items-center justify-between gap-1.5">
                            <span className="inline-flex min-w-0 items-center gap-1.5">
                              <FolderGit2 className={`h-3.5 w-3.5 shrink-0 ${ isActiveWs ? "text-indigo-500" : "text-zinc-400" }`}/>
                              <span className="truncate text-xs font-semibold text-zinc-900 dark:text-zinc-100">{ws.name}</span>
                            </span>
                            <span className="inline-flex shrink-0 items-center gap-1 text-[10px]">
                              {group.task_counts.active > 0 && (
                                <span className="inline-flex items-center gap-0.5 font-mono font-medium text-amber-600 dark:text-amber-300" title={t(`${group.task_counts.active} 运行中`, `${group.task_counts.active} active`)}>
                                  <span className="h-1.5 w-1.5 animate-pulse rounded-full bg-amber-500" />
                                  {group.task_counts.active}
                                </span>
                              )}
                              {group.task_counts.in_review > 0 && (
                                <span className="rounded-full bg-violet-500/15 px-1 font-mono font-medium text-violet-700 dark:text-violet-300" title={t(`${group.task_counts.in_review} 待验收`, `${group.task_counts.in_review} review`)}>
                                  {group.task_counts.in_review}
                                </span>
                              )}
                              <span className="font-mono text-zinc-400">{group.task_counts.total}</span>
                            </span>
                          </div>

                          <div className="mt-0.5 flex items-center gap-1.5 text-[10px] text-zinc-500 dark:text-zinc-400">
                            <span title={group.normalized_root_path} className="min-w-0 truncate font-mono">{shortPath}</span>
                            {effectiveStatus === "mismatch" && (
                              <span
                                title={t(groupBinding.warningZh ?? groupBinding.labelZh, group.project_binding_warning ?? groupBinding.warningEn ?? groupBinding.labelEn)}
                                className="inline-flex shrink-0 items-center gap-0.5 rounded bg-amber-500/15 px-1 py-0.25 font-medium text-amber-700 dark:bg-amber-500/20 dark:text-amber-300"
                              >
                                <AlertTriangle className="h-2.5 w-2.5 shrink-0" />
                                <span>{t("未匹配", "Mismatch")}</span>
                              </span>
                            )}
                          </div>
                        </div>
                      </button>

                      <div className="flex shrink-0 items-center gap-0.5">
                        {effectiveStatus === "mismatch" && (
                          <button
                            type="button"
                            disabled={isSyncingGroup}
                            onClick={() => void handleSyncWorkspaceProject(ws.id)}
                            title={t("一键同步/绑定 Antigravity 项目", "Auto-match & sync Antigravity project")}
                            className="inline-flex h-5 items-center gap-0.5 rounded-md bg-amber-500/15 px-1.5 text-[10px] font-medium text-amber-700 transition hover:bg-amber-500/25 disabled:opacity-50 dark:bg-amber-500/20 dark:text-amber-300"
                          >
                            {isSyncingGroup ? (<Loader2 className="h-2.5 w-2.5 animate-spin" />) : (<Sparkles className="h-2.5 w-2.5" />)}
                            <span>{t("同步", "Sync")}</span>
                          </button>
                        )}
                        <button
                          type="button"
                          onClick={() => openCreateModalForPath(group.normalized_root_path)}
                          title={t(`在 ${group.normalized_root_path} 下新建任务`, `New task in ${group.normalized_root_path}`)}
                          aria-label={t(`在 ${ws.name} 下新建任务`, `New task in ${ws.name}`)}
                          className="inline-flex h-5 w-5 shrink-0 items-center justify-center rounded-md text-zinc-400 transition hover:bg-white hover:text-indigo-600 dark:hover:bg-zinc-800 dark:hover:text-indigo-300"
                        >
                          <Plus className="h-3 w-3" />
                        </button>
                      </div>
                    </div>

                    {/* Task Session Rows */}
                    {!isCollapsed && (
                      <div className="border-t border-zinc-200/60 px-1.5 py-1 dark:border-zinc-800/60">
                        {group.tasks.length === 0 ? (
                          <div className="px-2 py-2.5 text-center text-[11px] text-zinc-400">{t("该工作路径下暂无任务", "No tasks in this working path")}</div>
                        ) : (
                          <div className="space-y-0.5">
                            {group.tasks.map((item) => {
                              const selected = focusedTaskId === item.task.id;
                              const meta = TASK_STATUS_META[item.task.status] ?? TASK_STATUS_META.backlog;
                              const liveAct = summaryToLiveActivity(item, ws.id === store.activeWorkspaceId ? store.taskActivityById[item.task.id] : undefined);
                              const isRowActive = Boolean(
                                liveAct &&
                                  (liveAct.active ||
                                    liveAct.phase === "merging" ||
                                    liveAct.conversationState === "failed" ||
                                    liveAct.conversationState === "RUN_STATE_CANCELLING" ||
                                    item.task.status === "failed" ||
                                    item.task.status === "running" ||
                                    item.task.status === "claimed")
                              );
                              const itemTitle = resolveReadableTaskTitle(item.task);

                              return (
                                <button
                                  key={item.task.id}
                                  type="button"
                                  onClick={() => void handleSelectTask(ws.id, item.task.id)}
                                  className={`w-full rounded-lg border px-2 py-1.5 text-left transition ${
                                    selected
                                      ? "border-indigo-400/80 bg-white shadow-xs ring-1 ring-indigo-500/20 dark:border-indigo-500/60 dark:bg-zinc-900"
                                      : "border-transparent bg-transparent hover:border-zinc-200/80 hover:bg-white/80 dark:hover:border-zinc-800 dark:hover:bg-zinc-900/70"
                                  }`}
                                >
                                  <div className="flex items-center justify-between gap-1.5">
                                    <div className="flex min-w-0 flex-1 items-center gap-1.5">
                                      {item.active || liveAct?.active ? (
                                        <Loader2 className="h-2.5 w-2.5 shrink-0 animate-spin text-indigo-500" />
                                      ) : (
                                        <span className={`h-2 w-2 shrink-0 rounded-full ${meta.dotClass}`}/>
                                      )}
                                      <p title={itemTitle.fullTitle} className="truncate text-xs font-medium leading-snug text-zinc-900 dark:text-zinc-100">
                                        {itemTitle.displayTitle}
                                      </p>
                                    </div>
                                    <div className="flex shrink-0 items-center gap-1 text-[10px]">
                                      {item.pending_approvals > 0 && (
                                        <span title={t(`${item.pending_approvals} 待审`, `${item.pending_approvals} pending`)} className="inline-flex items-center gap-0.5 rounded-full bg-violet-500/15 px-1.5 py-0.25 font-medium text-violet-700 dark:text-violet-300">
                                          <ShieldCheck className="h-2.5 w-2.5" />
                                          {item.pending_approvals}
                                        </span>
                                      )}
                                      {item.child_count > 0 && (
                                        <span className="inline-flex items-center gap-0.5 font-mono text-zinc-400">
                                          <GitBranch className="h-2.5 w-2.5" />
                                          {item.child_count}
                                        </span>
                                      )}
                                      <span className="text-zinc-400">{formatRelativeTime(item.last_activity_at, t)}</span>
                                    </div>
                                  </div>

                                  {isRowActive && liveAct && (
                                    <div className="pl-3.5">
                                      <TaskConversationBadge activity={liveAct} taskStatus={item.task.status} variant="compact" />
                                    </div>
                                  )}
                                </button>
                              );
                            })}
                          </div>
                        )}
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          )}
        </div>
      </aside>
      )}

      {/* Right Pane: Unified Single-Task Session Interaction Panel */}
      <section className="relative flex min-w-0 flex-1 flex-col overflow-hidden">
        {!focusedTask ? (
          <div className="flex flex-1 flex-col items-center justify-center p-8 text-center">
            <div className="flex h-12 w-12 items-center justify-center rounded-2xl bg-indigo-500/10 text-indigo-500"><MessageSquare className="h-6 w-6" /></div>
            <h3 className="mt-3 text-sm font-semibold text-zinc-900 dark:text-zinc-100">{t("选择一个任务会话，或按工作路径新建任务", "Select a task session or create one by working path")}</h3>
            <p className="mt-1 max-w-md text-xs text-zinc-500 dark:text-zinc-400">{t( "相同工作路径下的任务会自动归属到同一个 Workspace，不同项目的对话上下文与协作频道严格隔离。", "Tasks with the same working path automatically group under one Workspace, keeping conversations and channels strictly isolated across repositories." )}</p>
            <button type="button" onClick={() => openCreateModalForPath()} className="mt-4 inline-flex items-center gap-1.5 rounded-lg bg-indigo-600 px-3.5 py-2 text-xs font-medium text-white shadow-xs transition hover:bg-indigo-500">
              <FolderPlus className="h-3.5 w-3.5" />
              {t("按工作路径新建任务", "New Task by Working Path")}
            </button>
          </div>
        ) : (
          <>
            {/* Compact Task Session Header */}
            <div className="border-b border-zinc-200/80 bg-white/90 px-5 py-2.5 backdrop-blur-xs dark:border-zinc-800/80 dark:bg-zinc-950/90">
              <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-2">
                <div className="min-w-0 flex-1">
                  {/* Line 1: Compact Workspace Breadcrumb */}
                  <div className="flex flex-wrap items-center gap-1.5 text-[11px] text-zinc-500 dark:text-zinc-400">
                    <span className="inline-flex items-center gap-1 font-medium text-indigo-600 dark:text-indigo-400">
                      <FolderGit2 className="h-3 w-3 shrink-0" />
                      {sessionDetail?.workspace.name ?? store.workspaces.find((w) => w.id === focusedTask.workspace_id)?.name ?? "Workspace"}
                    </span>
                    <span className="text-zinc-300 dark:text-zinc-700">/</span>
                    <span title={focusedWorkspacePathRaw} className="max-w-[220px] truncate font-mono text-[10px] text-zinc-500 dark:text-zinc-400">
                      {focusedWorkspacePathShort}
                    </span>
                    <span className="font-mono text-[10px] text-zinc-400">#{focusedTask.id.slice(0, 8)}</span>
                    {focusedWorkspaceBinding?.status === "mismatch" && (
                      <span
                        title={t(focusedWorkspaceBinding.warningZh ?? focusedWorkspaceBinding.labelZh, focusedWorkspaceBinding.warningEn ?? focusedWorkspaceBinding.labelEn)}
                        className="inline-flex items-center gap-1 rounded bg-amber-500/15 px-1.5 py-0.25 text-[10px] font-medium text-amber-700 ring-1 ring-amber-500/30 dark:bg-amber-500/20 dark:text-amber-300"
                      >
                        <AlertTriangle className="h-2.5 w-2.5" />
                        <span>{t(focusedWorkspaceBinding.labelZh, focusedWorkspaceBinding.labelEn)}</span>
                      </span>
                    )}
                  </div>

                  {/* Line 2: Title & Core Status */}
                  <div className="mt-1 flex flex-wrap items-center gap-2">
                    {(() => {
                      const focusedTitle = resolveReadableTaskTitle(focusedTask);
                      return (<h1 title={focusedTitle.fullTitle} className="truncate text-sm font-semibold tracking-tight text-zinc-900 sm:text-base dark:text-zinc-100">{focusedTitle.displayTitle}</h1>);
                    })()}
                    <TaskStatusPill status={focusedTask.status} />
                    <ProviderBadge provider={focusedTask.preferred_provider} />
                  </div>
                </div>

                {/* Core One-click Action Toolbar */}
                <div className="flex shrink-0 flex-wrap items-center gap-1.5">
                  <button
                    type="button"
                    disabled={isDecomposingFocused}
                    onClick={() => { void store.decomposeTask(focusedTask.id, { use_mock: false }).then(() => { void fetchSessionDetail(focusedTask.id, true); }); }}
                    className="inline-flex items-center gap-1.5 rounded-lg border border-violet-300/80 bg-violet-500/10 px-2.5 py-1.5 text-xs font-medium text-violet-700 transition hover:bg-violet-500/20 disabled:opacity-50 dark:border-violet-500/40 dark:text-violet-200"
                  >
                    {isDecomposingFocused ? (<Loader2 className="h-3.5 w-3.5 animate-spin" />) : (<Sparkles className="h-3.5 w-3.5" />)}
                    { isDecomposingFocused ? t("拆解中...", "Decomposing...") : t("AI 拆解", "AI Decompose") }
                  </button>

                  <button type="button" title={t("确认步骤并运行当前任务", "Review steps and run this task")} onClick={() => store.setCompileModalEntryIds([focusedTask.id])} className="inline-flex items-center gap-1.5 rounded-lg bg-indigo-600 px-3 py-1.5 text-xs font-medium text-white shadow-xs transition hover:bg-indigo-500">
                    <Play className="h-3 w-3 fill-current" />
                    {t("运行任务", "Run")}
                  </button>

                  <button
                    type="button"
                    onClick={() => { store.setSelectedTaskId(focusedTask.id); setShowInspectorDrawer(true); }}
                    className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 text-xs font-medium text-zinc-700 transition hover:bg-zinc-50 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-200 dark:hover:bg-zinc-800"
                  >
                    <PanelRightOpen className="h-3.5 w-3.5" />
                    {t("任务抽屉", "Inspector")}
                  </button>
                </div>
              </div>

              {/* Actionable Antigravity Project mismatch / unbound banner */}
              {focusedWorkspace &&
                focusedWorkspaceBinding &&
                (focusedWorkspaceBinding.status === "mismatch" ||
                  (focusedWorkspaceBinding.status === "unbound" && Boolean(focusedWorkspaceBinding.warningEn))) && (
                  <div className="mt-3 rounded-xl border border-amber-300/80 bg-amber-50/90 px-3.5 py-2.5 text-xs text-amber-900 dark:border-amber-500/35 dark:bg-amber-950/35 dark:text-amber-100">
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="flex min-w-0 flex-1 items-start gap-2">
                        <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0 text-amber-600 dark:text-amber-400" />
                        <div className="min-w-0">
                          <div className="font-semibold">{t("Antigravity 对话项目与当前工作空间路径不匹配", "Antigravity Project Mismatch for Workspace")}</div>
                          <p className="mt-0.5 text-[11px] opacity-90">{t(focusedWorkspaceBinding.warningZh ?? "", focusedWorkspaceBinding.warningEn ?? "")}</p>
                        </div>
                      </div>
                      <div className="flex shrink-0 items-center gap-1.5">
                        <button
                          type="button"
                          disabled={syncingProjectWsId === focusedWorkspace.id}
                          onClick={() => void handleSyncWorkspaceProject(focusedWorkspace.id)}
                          className="inline-flex items-center gap-1 rounded-lg bg-amber-600 px-2.5 py-1 text-[11px] font-medium text-white shadow-xs transition hover:bg-amber-500 disabled:opacity-50"
                        >
                          {syncingProjectWsId === focusedWorkspace.id ? (<Loader2 className="h-3 w-3 animate-spin" />) : (<Sparkles className="h-3 w-3" />)}
                          {t("一键同步/绑定", "Auto-Match & Sync")}
                        </button>
                        <button
                          type="button"
                          disabled={syncingProjectWsId === focusedWorkspace.id}
                          onClick={ () => void handleSyncWorkspaceProject(focusedWorkspace.id, ANTIGRAVITY_STANDALONE_PROJECT_ID) }
                          className="rounded-lg border border-amber-400/70 bg-white/80 px-2.5 py-1 text-[11px] font-medium text-amber-900 transition hover:bg-white disabled:opacity-50 dark:border-amber-500/40 dark:bg-zinc-900/70 dark:text-amber-200"
                        >
                          {t("独立工作区会话 (outside-of-project)", "Standalone (outside-of-project)")}
                        </button>
                        <button
                          type="button"
                          onClick={() => { setManualBindOpen((v) => !v); setManualBindProjectId(focusedWorkspace.antigravity_project_id ?? ""); }}
                          className="rounded-lg border border-amber-400/70 bg-white/80 px-2.5 py-1 text-[11px] font-medium text-amber-900 transition hover:bg-white dark:border-amber-500/40 dark:bg-zinc-900/70 dark:text-amber-200"
                        >
                          {t("手动绑定", "Manual Bind")}
                        </button>
                      </div>
                    </div>

                    {manualBindOpen && (
                      <div className="mt-2.5 flex flex-wrap items-center gap-2 border-t border-amber-300/60 pt-2 dark:border-amber-500/25">
                        {store.antigravityProjects.length > 0 && (
                          <select
                            value={ store.antigravityProjects.some((p) => p.id === manualBindProjectId) ? manualBindProjectId : "" }
                            onChange={(e) => setManualBindProjectId(e.target.value)}
                            className="rounded-lg border border-amber-300 bg-white px-2 py-1 text-[11px] text-zinc-900 outline-none dark:border-amber-500/40 dark:bg-zinc-950 dark:text-zinc-100"
                          >
                            <option value="">{t("选择已发现项目 (Antigravity / Codex)...", "Select discovered project (Antigravity / Codex)...")}</option>
                            <optgroup label={t("Antigravity 项目", "Antigravity Projects")}>
                              {store.antigravityProjects
                                .filter((p) => getDiscoveredProjectProvider(p) === "antigravity")
                                .map((p) => (
                                  <option key={p.id} value={p.id}>
                                    [Antigravity] {p.name} ({p.id})
                                  </option>
                                ))}
                            </optgroup>
                            <optgroup label={t("Codex 本地项目", "Codex Local Projects")}>
                              {store.antigravityProjects
                                .filter((p) => getDiscoveredProjectProvider(p) === "codex" && !p.remote_host)
                                .map((p) => (
                                  <option key={p.id} value={p.id}>
                                    [Codex] {p.name}{p.workspace_paths[0] ? ` · ${p.workspace_paths[0]}` : ""}
                                  </option>
                                ))}
                            </optgroup>
                            <optgroup label={t("Codex 远程项目", "Codex Remote Projects")}>
                              {store.antigravityProjects
                                .filter((p) => getDiscoveredProjectProvider(p) === "codex" && Boolean(p.remote_host))
                                .map((p) => (
                                  <option key={p.id} value={p.id}>
                                    [Codex SSH:{p.remote_host}] {p.name}{p.workspace_paths[0] ? ` · ${p.workspace_paths[0]}` : ""}
                                  </option>
                                ))}
                            </optgroup>
                          </select>
                        )}
                        <input
                          value={manualBindProjectId}
                          onChange={(e) => setManualBindProjectId(e.target.value)}
                          placeholder={t("project_id (Antigravity ID 或 codex:...)", "project_id (Antigravity ID or codex:...)")}
                          className="min-w-[180px] flex-1 rounded-lg border border-amber-300 bg-white px-2.5 py-1 font-mono text-[11px] text-zinc-900 outline-none dark:border-amber-500/40 dark:bg-zinc-950 dark:text-zinc-100"
                        />
                        <button
                          type="button"
                          disabled={ !manualBindProjectId.trim() || syncingProjectWsId === focusedWorkspace.id }
                          onClick={ () => void handleSyncWorkspaceProject(focusedWorkspace.id, manualBindProjectId) }
                          className="rounded-lg bg-zinc-900 px-2.5 py-1 text-[11px] font-medium text-white hover:bg-zinc-800 disabled:opacity-50 dark:bg-zinc-100 dark:text-zinc-950"
                        >
                          {t("保存绑定", "Save Binding")}
                        </button>
                      </div>
                    )}
                  </div>
                )}

              {/* Quick Approval Banner when task is in_review or has pending approvals */}
              {sessionDetail &&
                (focusedTask.status === "in_review" || sessionDetail.pending_approvals.length > 0) && (() => {
                  const primaryApproval = sessionDetail.pending_approvals[0];
                  const isResolving = Boolean(primaryApproval && resolvingApprovalId === primaryApproval.id);
                  return (
                  <div className="mt-3 rounded-xl border border-violet-300/70 bg-violet-50/80 px-3.5 py-2.5 dark:border-violet-500/35 dark:bg-violet-950/30">
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="flex min-w-0 flex-1 items-center gap-2 text-xs text-violet-900 dark:text-violet-100">
                        <ShieldCheck className="h-4 w-4 shrink-0 text-violet-600 dark:text-violet-300" />
                        <div className="min-w-0">
                          <span className="font-semibold">{ primaryApproval?.title ?? t("当前任务处于待验收状态", "Task is awaiting human review") }</span>
                          {primaryApproval?.description && ( <p className="line-clamp-2 text-[11px] text-violet-700/80 dark:text-violet-200/80">{primaryApproval.description}</p> )}
                        </div>
                      </div>

                      {primaryApproval ? (
                        <div className="flex flex-wrap items-center gap-1.5">
                          <button
                            type="button"
                            disabled={isResolving}
                            onClick={() => void handleQuickApproval(primaryApproval.id, "approved", approvalFeedbackText)}
                            className="inline-flex items-center gap-1 rounded-lg bg-emerald-600 px-2.5 py-1.5 text-xs font-medium text-white transition hover:bg-emerald-500 disabled:opacity-50"
                          >
                            <CheckCircle2 className="h-3.5 w-3.5" />
                            {t("通过验收", "Approve")}
                          </button>
                          <button
                            type="button"
                            disabled={isResolving}
                            onClick={() => {
                              setApprovalFeedbackMode((cur) => (cur === "continue" ? null : "continue"));
                              window.setTimeout(() => approvalFeedbackInputRef.current?.focus(), 20);
                            }}
                            className={`inline-flex items-center gap-1 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition disabled:opacity-50 ${
                              approvalFeedbackMode === "continue"
                                ? "border-indigo-500 bg-indigo-600 text-white"
                                : "border-indigo-300 bg-white text-indigo-700 hover:bg-indigo-50 dark:border-indigo-500/40 dark:bg-zinc-900 dark:text-indigo-300 dark:hover:bg-indigo-950/40"
                            }`}
                          >
                            <Send className="h-3.5 w-3.5" />
                            {t("补充推进", "Supplement")}
                          </button>
                          <button
                            type="button"
                            disabled={isResolving}
                            onClick={() => {
                              setApprovalFeedbackMode((cur) => (cur === "rejected" ? null : "rejected"));
                              window.setTimeout(() => approvalFeedbackInputRef.current?.focus(), 20);
                            }}
                            className={`inline-flex items-center gap-1 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition disabled:opacity-50 ${
                              approvalFeedbackMode === "rejected"
                                ? "border-rose-500 bg-rose-600 text-white"
                                : "border-rose-300 bg-white text-rose-700 hover:bg-rose-50 dark:border-rose-500/40 dark:bg-zinc-900 dark:text-rose-300 dark:hover:bg-rose-950/40"
                            }`}
                          >
                            <XCircle className="h-3.5 w-3.5" />
                            {t("附原因打回", "Reject")}
                          </button>
                        </div>
                      ) : (
                        <button type="button" onClick={() => store.setActiveTab("approvals")} className="rounded-lg border border-violet-300 bg-white px-2.5 py-1 text-xs font-medium text-violet-700 hover:bg-violet-50 dark:border-violet-500/40 dark:bg-zinc-900 dark:text-violet-200">
                          {t("前往审批队列", "Open Approvals")}
                        </button>
                      )}
                    </div>

                    {primaryApproval && approvalFeedbackMode && (
                      <div className="mt-2.5 space-y-2 border-t border-violet-200/80 pt-2.5 dark:border-violet-500/25">
                        <textarea
                          ref={approvalFeedbackInputRef}
                          rows={2}
                          value={approvalFeedbackText}
                          onChange={(e) => setApprovalFeedbackText(e.target.value)}
                          onKeyDown={(e) => {
                            if (e.key === "Escape") {
                              e.preventDefault();
                              setApprovalFeedbackMode(null);
                              return;
                            }
                            if ((e.metaKey || e.ctrlKey) && e.key === "Enter" && !e.nativeEvent.isComposing) {
                              e.preventDefault();
                              void handleQuickApproval(primaryApproval.id, approvalFeedbackMode, approvalFeedbackText);
                            }
                          }}
                          placeholder={
                            approvalFeedbackMode === "continue"
                              ? t("填写补充要求或修改建议，智能体将据此继续推进 (Ctrl/⌘+Enter 发送)...", "Enter supplemental instructions to continue (Ctrl/⌘+Enter)...")
                              : t("填写打回原因或需修复的问题（可选，Ctrl/⌘+Enter 确认）...", "Enter rejection reason or issues to fix (optional, Ctrl/⌘+Enter)...")
                          }
                          className="w-full rounded-lg border border-violet-300/80 bg-white px-3 py-1.5 text-xs text-zinc-900 outline-none focus:border-indigo-500 dark:border-violet-500/40 dark:bg-zinc-950 dark:text-zinc-100"
                        />
                        <div className="flex flex-wrap items-center justify-between gap-2">
                          <span className="text-[10px] text-violet-700/75 dark:text-violet-300/75">
                            {approvalFeedbackMode === "continue"
                              ? t("补充内容将继续推进当前任务并自动重新调度", "Supplement will re-dispatch this task with your feedback")
                              : t("打回原因会记录到审批历史并通知智能体", "Reason will be recorded in approval history")}
                          </span>
                          <div className="flex items-center gap-1.5">
                            <button
                              type="button"
                              disabled={isResolving}
                              onClick={() => setApprovalFeedbackMode(null)}
                              className="rounded-lg px-2.5 py-1 text-[11px] font-medium text-zinc-600 hover:bg-white/70 dark:text-zinc-300 dark:hover:bg-zinc-900/60"
                            >
                              {t("取消", "Cancel")}
                            </button>
                            <button
                              type="button"
                              disabled={isResolving || (approvalFeedbackMode === "continue" && !approvalFeedbackText.trim())}
                              onClick={() => void handleQuickApproval(primaryApproval.id, approvalFeedbackMode, approvalFeedbackText)}
                              className={`inline-flex items-center gap-1 rounded-lg px-3 py-1 text-[11px] font-medium text-white transition disabled:opacity-50 ${
                                approvalFeedbackMode === "continue"
                                  ? "bg-indigo-600 hover:bg-indigo-500"
                                  : "bg-rose-600 hover:bg-rose-500"
                              }`}
                            >
                              {isResolving ? (
                                <Loader2 className="h-3 w-3 animate-spin" />
                              ) : approvalFeedbackMode === "continue" ? (
                                <Send className="h-3 w-3" />
                              ) : (
                                <XCircle className="h-3 w-3" />
                              )}
                              {approvalFeedbackMode === "continue"
                                ? t("补充内容继续推进", "Supplement & Continue")
                                : t("确认附原因打回", "Confirm Reject")}
                            </button>
                          </div>
                        </div>
                      </div>
                    )}
                  </div>
                  );
                })()}

              {/* Conversation Status: detailed when active/merging/failed, collapsible 1-line strip when idle */}
              {focusedActivity && (
                isFocusedActivityUrgent ? (
                  <div className="mt-2.5">
                    <TaskConversationBadge
                      activity={focusedActivity}
                      taskStatus={focusedTask.status}
                      variant="detailed"
                      onCopied={(cid) => store.notify("info", t(`已复制对话 ID: ${cid}`, `Copied conversation ID: ${cid}`))}
                    />
                  </div>
                ) : (
                  <div className="mt-2">
                    {showIdleConvDetail ? (
                      <div className="space-y-1">
                        <TaskConversationBadge
                          activity={focusedActivity}
                          taskStatus={focusedTask.status}
                          variant="detailed"
                          onCopied={(cid) => store.notify("info", t(`已复制对话 ID: ${cid}`, `Copied conversation ID: ${cid}`))}
                        />
                        <button
                          type="button"
                          onClick={() => setShowIdleConvDetail(false)}
                          className="inline-flex items-center gap-1 text-[10px] font-medium text-zinc-400 transition hover:text-zinc-700 dark:hover:text-zinc-200"
                        >
                          <ChevronDown className="h-3 w-3 rotate-180" />
                          {t("收起对话详情", "Hide conversation details")}
                        </button>
                      </div>
                    ) : (
                      <div className="flex items-center justify-between gap-2 rounded-lg border border-zinc-200/70 bg-zinc-50/70 px-2.5 py-1 text-[11px] text-zinc-600 dark:border-zinc-800 dark:bg-zinc-900/50 dark:text-zinc-300">
                        <div className="flex min-w-0 items-center gap-2">
                          <MessageSquare className="h-3 w-3 shrink-0 text-zinc-400" />
                          <span className="truncate font-medium">
                            {focusedActivity.conversationId
                              ? `${t("已关联对话", "Linked conversation")} #${focusedActivity.conversationId.slice(0, 8)}`
                              : t("对话空闲", "Conversation idle")}
                          </span>
                          {focusedActivity.model && (
                            <span className="hidden truncate font-mono text-[10px] text-zinc-400 sm:inline">
                              · {focusedActivity.model}
                            </span>
                          )}
                        </div>
                        <button
                          type="button"
                          onClick={() => setShowIdleConvDetail(true)}
                          className="inline-flex shrink-0 items-center gap-0.5 text-[10px] font-medium text-indigo-600 hover:underline dark:text-indigo-400"
                        >
                          <span>{t("详情", "Details")}</span>
                          <ChevronDown className="h-3 w-3" />
                        </button>
                      </div>
                    )}
                  </div>
                )
              )}
            </div>

            {/* Scrollable Session Body */}
            <div ref={timelineScrollRef} onScroll={handleTimelineScroll} className="flex-1 overflow-y-auto px-5 py-3.5">
              <div className="mx-auto max-w-4xl space-y-3.5">
                {detailError && (
                  <div className="flex items-center gap-2 rounded-xl border border-rose-200 bg-rose-50 px-3.5 py-2.5 text-xs text-rose-700 dark:border-rose-500/30 dark:bg-rose-950/30 dark:text-rose-300"><AlertCircle className="h-4 w-4 shrink-0" /> <span>{detailError}</span></div>
                )}

                {/* Collapsible Unified Task Summary & Hierarchy Bar */}
                {(() => {
                  const hasDesc = Boolean(focusedTask.description.trim());
                  const hasCriteria =
                    typeof focusedTask.metadata?.acceptance_criteria === "string" &&
                    Boolean(focusedTask.metadata.acceptance_criteria.trim());
                  const parentTask = sessionDetail?.parent_task ?? null;
                  const childTasks = sessionDetail?.child_tasks ?? [];
                  const hasExtraContext =
                    hasDesc ||
                    focusedTask.write_scope.length > 0 ||
                    hasCriteria ||
                    Boolean(parentTask) ||
                    childTasks.length > 0 ||
                    Boolean(sessionDetail?.shared_session);

                  return (
                    <div className="rounded-xl border border-zinc-200/80 bg-white shadow-2xs dark:border-zinc-800/80 dark:bg-zinc-900/60">
                      <button
                        type="button"
                        aria-expanded={showTaskSummary}
                        onClick={() => setShowTaskSummary((v) => !v)}
                        className="flex w-full items-center justify-between gap-2.5 px-3.5 py-2 text-left transition hover:bg-zinc-50/70 dark:hover:bg-zinc-800/40"
                      >
                        <div className="flex min-w-0 flex-1 items-center gap-2">
                          <span className="shrink-0 text-[11px] font-semibold text-zinc-500 dark:text-zinc-400">
                            {t("任务摘要", "Task Brief")}
                          </span>
                          <span className="min-w-0 flex-1 truncate text-xs text-zinc-700 dark:text-zinc-300">
                            {hasDesc
                              ? focusedTask.description.trim()
                              : t("暂无描述，点击展开或前往任务抽屉补充", "No description yet")}
                          </span>
                        </div>

                        <div className="flex shrink-0 items-center gap-1.5 text-[10px] text-zinc-400">
                          {detailLoading && <Loader2 className="h-3 w-3 animate-spin" />}
                          {focusedTask.write_scope.length > 0 && (
                            <span className="hidden rounded bg-zinc-100 px-1.5 py-0.5 font-mono text-zinc-600 sm:inline dark:bg-zinc-800 dark:text-zinc-300">
                              {t(`${focusedTask.write_scope.length} 范围`, `${focusedTask.write_scope.length} scope`)}
                            </span>
                          )}
                          {parentTask && (
                            <span className="hidden rounded bg-indigo-500/10 px-1.5 py-0.5 font-medium text-indigo-700 sm:inline dark:text-indigo-300">
                              {t("含父上下文", "Has Parent")}
                            </span>
                          )}
                          {childTasks.length > 0 && (
                            <span className="inline-flex items-center gap-0.5 rounded bg-zinc-100 px-1.5 py-0.5 font-mono text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300">
                              <GitBranch className="h-2.5 w-2.5" />
                              {childTasks.length}
                            </span>
                          )}
                          {hasExtraContext && (
                            <span className="inline-flex items-center gap-0.5 font-medium text-zinc-500 dark:text-zinc-400">
                              <span className="hidden sm:inline">{showTaskSummary ? t("收起", "Hide") : t("展开", "Expand")}</span>
                              <ChevronDown className={`h-3.5 w-3.5 transition-transform ${showTaskSummary ? "rotate-180" : ""}`} />
                            </span>
                          )}
                        </div>
                      </button>

                      {showTaskSummary && (
                        <div className="space-y-3 border-t border-zinc-200/70 px-3.5 py-3 dark:border-zinc-800">
                          <p className="whitespace-pre-wrap text-xs leading-relaxed text-zinc-700 dark:text-zinc-200">
                            {hasDesc
                              ? focusedTask.description.trim()
                              : t("暂无详细描述，可在任务抽屉中补充说明。", "No detailed description yet. Edit in Task Inspector.")}
                          </p>

                          {focusedTask.write_scope.length > 0 && (
                            <div className="flex flex-wrap items-center gap-1.5">
                              <span className="text-[11px] font-medium text-zinc-500 dark:text-zinc-400">{t("写入范围:", "Write scope:")}</span>
                              {focusedTask.write_scope.map((glob) => (
                                <span key={glob} className="rounded-md bg-zinc-100 px-2 py-0.5 font-mono text-[11px] text-zinc-700 dark:bg-zinc-800 dark:text-zinc-300">{glob}</span>
                              ))}
                            </div>
                          )}

                          {hasCriteria && (
                            <div className="rounded-lg bg-emerald-500/5 px-3 py-2 text-[11px] text-emerald-800 dark:text-emerald-200">
                              <span className="font-semibold">{t("验收标准: ", "Acceptance: ")}</span>
                              {String(focusedTask.metadata?.acceptance_criteria)}
                            </div>
                          )}

                          {(parentTask || childTasks.length > 0 || sessionDetail?.shared_session) && (
                            <div className="space-y-2 border-t border-zinc-200/70 pt-2.5 dark:border-zinc-800">
                              {parentTask && (() => {
                                const parentResolved = resolveReadableTaskTitle(parentTask);
                                return (
                                  <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
                                    <div className="flex items-center gap-1.5 text-zinc-500 dark:text-zinc-400">
                                      <CornerDownRight className="h-3.5 w-3.5" />
                                      <span>{t("继承自父任务:", "Inherited from parent:")}</span>
                                      <button
                                        type="button"
                                        title={parentResolved.fullTitle}
                                        onClick={() => void handleSelectTask(parentTask.workspace_id, parentTask.id)}
                                        className="max-w-[320px] truncate font-medium text-indigo-600 hover:underline dark:text-indigo-400"
                                      >
                                        {parentResolved.displayTitle}
                                      </button>
                                    </div>
                                    {sessionDetail?.shared_session && (
                                      <span className="rounded-md bg-indigo-500/10 px-2 py-0.5 font-mono text-[10px] text-indigo-700 dark:text-indigo-300">
                                        {t("共享作用域", "Shared scope")}: {sessionDetail.shared_session.scope_key}
                                      </span>
                                    )}
                                  </div>
                                );
                              })()}

                              {childTasks.length > 0 && (
                                <div>
                                  <div className="mb-1.5 text-[11px] font-medium text-zinc-500 dark:text-zinc-400">
                                    {t(`子任务快捷跳转 (${childTasks.length})`, `Child Tasks (${childTasks.length})`)}
                                  </div>
                                  <div className="flex flex-wrap gap-1.5">
                                    {childTasks.map((child) => {
                                      const cMeta = TASK_STATUS_META[child.status] ?? TASK_STATUS_META.backlog;
                                      const childResolved = resolveReadableTaskTitle(child);
                                      return (
                                        <button
                                          key={child.id}
                                          type="button"
                                          title={childResolved.fullTitle}
                                          onClick={() => void handleSelectTask(child.workspace_id, child.id)}
                                          className="inline-flex items-center gap-1.5 rounded-lg border border-zinc-200/80 bg-zinc-50 px-2.5 py-1 text-xs text-zinc-700 transition hover:border-indigo-300 hover:bg-white dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-200 dark:hover:border-indigo-500/50"
                                        >
                                          <span className={`h-1.5 w-1.5 rounded-full ${cMeta.dotClass}`} />
                                          <span className="max-w-[220px] truncate">{childResolved.displayTitle}</span>
                                        </button>
                                      );
                                    })}
                                  </div>
                                </div>
                              )}
                            </div>
                          )}
                        </div>
                      )}
                    </div>
                  );
                })()}

                {/* Unified Chronological Session Timeline */}
                <div className="space-y-2.5">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <h3 className="text-xs font-semibold uppercase tracking-wide text-zinc-500 dark:text-zinc-400">{t("会话动态与协作消息", "Session Activity & Messages")}</h3>
                    <div className="inline-flex rounded-lg bg-zinc-200/60 p-0.5 text-[11px] dark:bg-zinc-900">
                      {(["all", "messages", "events"] as const).map((tab) => (
                        <button
                          key={tab}
                          type="button"
                          onClick={() => setTimelineFilter(tab)}
                          className={`rounded-md px-2.5 py-0.5 font-medium transition ${
                            timelineFilter === tab
                              ? "bg-white text-zinc-900 shadow-2xs dark:bg-zinc-800 dark:text-zinc-100"
                              : "text-zinc-500 hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
                          }`}
                        >
                          {tab === "all" ? t("全部", "All") : tab === "messages" ? t(`消息 (${sessionDetail?.messages.length ?? 0})`, `Messages (${sessionDetail?.messages.length ?? 0})`) : t(`事件 (${sessionDetail?.events.length ?? 0})`, `Events (${sessionDetail?.events.length ?? 0})`)}
                        </button>
                      ))}
                    </div>
                  </div>

                  {timelineEntries.length === 0 ? (
                    <div className="rounded-xl border border-dashed border-zinc-200 bg-white/60 px-4 py-8 text-center text-xs text-zinc-500 dark:border-zinc-800 dark:bg-zinc-900/40 dark:text-zinc-400">{t("暂无会话消息或事件记录。可在下方直接发送人工主管指令启动协作。", "No messages or events yet. Send a Human Director directive below to start collaborating.")}</div>
                  ) : (
                    <div className="space-y-2">
                      {timelineEntries.map((entry) => {
                        if (entry.kind === "message") {
                          const msg = entry.message;
                          const isHuman = msg.sender_type === "human_director";
                          const isAgent = msg.sender_type === "agent";
                          return (
                            <div key={entry.id} className={`flex gap-2.5 rounded-xl border p-3 ${ isHuman ? "border-indigo-200/80 bg-indigo-50/70 dark:border-indigo-500/30 dark:bg-indigo-950/25" : "border-zinc-200/80 bg-white dark:border-zinc-800/80 dark:bg-zinc-900/70" }`}>
                              <div className={`mt-0.5 flex h-6 w-6 shrink-0 items-center justify-center rounded-lg ${ isHuman ? "bg-indigo-600 text-white" : isAgent ? "bg-violet-500/15 text-violet-600 dark:text-violet-300" : "bg-zinc-200 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-300" }`}>
                                {isHuman ? (<User className="h-3.5 w-3.5" />) : isAgent ? (<Bot className="h-3.5 w-3.5" />) : (<Wrench className="h-3.5 w-3.5" />)}
                              </div>
                              <div className="min-w-0 flex-1">
                                <div className="flex flex-wrap items-center justify-between gap-2 text-[11px]">
                                  <div className="flex items-center gap-1.5">
                                    <span className="font-semibold text-zinc-900 dark:text-zinc-100">{msg.sender_name}</span>
                                    {isHuman && ( <span className="rounded bg-indigo-600/15 px-1.5 py-0.5 text-[10px] font-medium text-indigo-700 dark:text-indigo-300">{t("人工主管", "Human Director")}</span> )}
                                  </div>
                                  <span className="inline-flex items-center gap-1 font-mono text-[10px] text-zinc-400"><Clock className="h-2.5 w-2.5" /> {formatClockTime(msg.created_at)}</span>
                                </div>
                                <p className="mt-1 whitespace-pre-wrap break-words text-xs leading-relaxed text-zinc-800 dark:text-zinc-200">{msg.content}</p>
                              </div>
                            </div>
                          );
                        }

                        const info = describeAuditEvent(entry.event, t);
                        const toneCls =
                          info.tone === "error" ? "border-rose-200/80 bg-rose-50/60 text-rose-800 dark:border-rose-500/30 dark:bg-rose-950/20 dark:text-rose-200" : info.tone === "warning" ? "border-amber-200/80 bg-amber-50/60 text-amber-800 dark:border-amber-500/30 dark:bg-amber-950/20 dark:text-amber-200"
                            : info.tone === "success" ? "border-emerald-200/80 bg-emerald-50/60 text-emerald-800 dark:border-emerald-500/30 dark:bg-emerald-950/20 dark:text-emerald-200" : info.tone === "info" ? "border-sky-200/70 bg-sky-50/50 text-sky-900 dark:border-sky-500/25 dark:bg-sky-950/20 dark:text-sky-200"
                            : "border-zinc-200/70 bg-zinc-100/60 text-zinc-700 dark:border-zinc-800 dark:bg-zinc-900/50 dark:text-zinc-300";

                        return (
                          <div key={entry.id} className={`flex items-start justify-between gap-3 rounded-lg border px-3 py-2 text-xs ${toneCls}`}>
                            <div className="min-w-0 flex-1">
                              <div className="flex flex-wrap items-center gap-1.5"><span className="font-medium">{info.title}</span> <span className="font-mono text-[10px] opacity-65">#{entry.event.seq}</span></div>
                              {info.detail && (<p className="mt-0.5 whitespace-pre-wrap break-words text-[11px] opacity-85">{info.detail}</p>)}
                            </div>
                            <span className="shrink-0 font-mono text-[10px] opacity-65">{formatClockTime(entry.event.created_at)}</span>
                          </div>
                        );
                      })}
                      <div ref={timelineEndRef} />
                    </div>
                  )}
                </div>
              </div>
            </div>

            {/* Floating "Jump to Latest" button when scrolled up inspecting history */}
            {showJumpToLatest && (
              <button
                type="button"
                onClick={() => scrollTimelineToBottom("smooth")}
                className="absolute bottom-24 right-6 z-20 inline-flex items-center gap-1.5 rounded-full border border-indigo-300/80 bg-white/95 px-3 py-1.5 text-xs font-medium text-indigo-700 shadow-lg backdrop-blur-md transition hover:bg-indigo-50 dark:border-indigo-500/45 dark:bg-zinc-900/95 dark:text-indigo-300 dark:hover:bg-zinc-800"
              >
                <ArrowDown className="h-3.5 w-3.5" />
                <span>{t("跳到最新", "Jump to latest")}</span>
                {unseenTimelineCount > 0 && (
                  <span className="rounded-full bg-indigo-600 px-1.5 py-0.25 font-mono text-[10px] font-semibold text-white">
                    +{unseenTimelineCount}
                  </span>
                )}
              </button>
            )}

            {/* Bottom Human Director Message Composer */}
            <form onSubmit={(e) => void handleSendMessage(e)} className="border-t border-zinc-200/80 bg-white/95 px-5 py-3 dark:border-zinc-800/80 dark:bg-zinc-950/95">
              <div className="mx-auto max-w-4xl">
                <div className="mb-1.5 flex items-center justify-between text-[11px] text-zinc-500 dark:text-zinc-400">
                  <span className="inline-flex items-center gap-1.5"><MessageSquare className="h-3 w-3 text-indigo-500" /> {sessionDetail?.channels[0] ? `${t("频道", "Channel")}: ${sessionDetail.channels[0].name}` : `${t("将自动创建任务频道", "Will auto-create channel")}: task:${focusedTask.id.slice(0, 8)}`}</span>
                  <span className="text-[10px]">{t("Enter 发送 · Shift+Enter 换行", "Enter to send · Shift+Enter for newline")}</span>
                </div>
                <div className="flex items-end gap-2">
                  <textarea
                    rows={2}
                    value={composerText}
                    onChange={(e) => setComposerText(e.target.value)}
                    onKeyDown={(e) => { if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); void handleSendMessage(); } }}
                    placeholder={t(`向 "${focusedTask.title}" 发送人工主管指令...`, `Send a Human Director directive to "${focusedTask.title}"...`)}
                    className="min-h-[42px] flex-1 resize-none rounded-xl border border-zinc-200 bg-zinc-50 px-3.5 py-2 text-xs text-zinc-900 outline-none transition placeholder:text-zinc-400 focus:border-indigo-500 focus:bg-white dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100 dark:focus:bg-zinc-950"
                  />
                  <button type="submit" disabled={sendingMsg || !composerText.trim()} className="inline-flex h-[42px] shrink-0 items-center gap-1.5 rounded-xl bg-indigo-600 px-4 text-xs font-medium text-white shadow-xs transition hover:bg-indigo-500 disabled:opacity-45">
                    {sendingMsg ? (<Loader2 className="h-3.5 w-3.5 animate-spin" />) : (<Send className="h-3.5 w-3.5" />)}
                    {t("发送", "Send")}
                  </button>
                </div>
              </div>
            </form>
          </>
        )}
      </section>

      {/* Optional TaskInspectorDrawer slide-over */}
      {showInspectorDrawer && focusedTaskInActiveWorkspace && (<TaskInspectorDrawer store={store} task={focusedTaskInActiveWorkspace} onClose={() => setShowInspectorDrawer(false)}/>)}

      {/* Create Task by Working Path Modal */}
      {showCreateByPath && (
        <ModalShell
          onClose={() => setShowCreateByPath(false)}
          maxWidthClass="max-w-lg"
          icon={<FolderPlus className="h-4 w-4" />}
          title={t("按工作路径新建任务", "New Task by Working Path")}
          onSubmit={(e) => void handleCreateTaskByPath(e)}
          footer={
            <>
              <button type="button" onClick={() => setShowCreateByPath(false)} className="rounded-lg px-3 py-1.5 text-xs font-medium text-zinc-600 transition hover:bg-zinc-100 dark:text-zinc-400 dark:hover:bg-zinc-800">
                {t("取消", "Cancel")}
              </button>
              <button type="submit" disabled={creatingByPath || !normalizedPathPreview || !taskTitleInput.trim()} className="rounded-lg bg-indigo-600 px-3.5 py-1.5 text-xs font-medium text-white transition hover:bg-indigo-500 disabled:opacity-50">
                {creatingByPath ? t("创建中...", "Creating...") : matchedExistingWorkspace ? t("创建并归入工作区", "Create in Workspace") : t("创建工作区并建任务", "Create Workspace & Task")}
              </button>
            </>
          }
        >
          <div className="max-h-[70vh] space-y-3.5 overflow-y-auto pr-0.5 text-xs">
            <div>
              <label className="mb-1 block font-medium text-zinc-700 dark:text-zinc-300">{t("工作路径 (Workspace Root Path)", "Working Path (Workspace Root)")}</label>
              <WorkspacePathPicker
                required
                listId="lokiro-known-workspace-paths"
                value={workingPathInput}
                onChange={setWorkingPathInput}
                backendMode={store.backendMode}
                placeholder="e.g. D:/workspace/lokiro"
                dialogTitle={t("选择任务工作路径", "Select Task Working Directory")}
                notify={store.notify}
              />
              <datalist id="lokiro-known-workspace-paths">{store.workspaces.map((ws) => (<option key={ws.id} value={normalizeWorkingPath(ws.root_path)}>{ws.name}</option>))}</datalist>

              {/* Quick-pick existing workspace paths */}
              {store.workspaces.length > 0 && (
                <div className="mt-1.5 flex flex-wrap gap-1">
                  {store.workspaces.slice(0, 5).map((ws) => {
                    const norm = normalizeWorkingPath(ws.root_path);
                    const isPicked = matchedExistingWorkspace?.id === ws.id;
                    return (
                      <button
                        key={ws.id}
                        type="button"
                        onClick={() => setWorkingPathInput(norm)}
                        className={`inline-flex items-center gap-1 rounded-md border px-2 py-0.5 text-[10px] transition ${
                          isPicked
                            ? "border-indigo-400 bg-indigo-500/10 font-medium text-indigo-700 dark:text-indigo-300"
                            : "border-zinc-200 bg-zinc-50 text-zinc-600 hover:border-zinc-300 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-400"
                        }`}
                      >
                        <FolderGit2 className="h-2.5 w-2.5" /> <span>{ws.name}</span>
                      </button>
                    );
                  })}
                </div>
              )}

              {/* Real-time path grouping feedback */}
              {normalizedPathPreview && (
                <div
                  className={`mt-2 rounded-lg border px-3 py-1.5 text-[11px] ${
                    matchedExistingWorkspace
                      ? "border-indigo-200 bg-indigo-50/70 text-indigo-800 dark:border-indigo-500/35 dark:bg-indigo-950/30 dark:text-indigo-200"
                      : "border-emerald-200 bg-emerald-50/70 text-emerald-800 dark:border-emerald-500/35 dark:bg-emerald-950/30 dark:text-emerald-200"
                  }`}
                >
                  {matchedExistingWorkspace ? (
                    <span className="font-medium">{t(`将归入已有工作区 "${matchedExistingWorkspace.name}"`, `Will group into "${matchedExistingWorkspace.name}"`)}</span>
                  ) : (
                    <span className="font-medium">{t(`将自动创建新工作区 "${workspaceNameInput.trim() || derivedNewWsName}"`, `Will create workspace "${workspaceNameInput.trim() || derivedNewWsName}"`)}</span>
                  )}
                </div>
              )}
            </div>

            {normalizedPathPreview && !matchedExistingWorkspace && (
              <div>
                <label className="mb-1 block font-medium text-zinc-700 dark:text-zinc-300">{t("新工作区名称（可选，默认取目录名）", "New Workspace Name (optional, defaults to folder name)")}</label>
                <input
                  value={workspaceNameInput}
                  onChange={(e) => setWorkspaceNameInput(e.target.value)}
                  placeholder={derivedNewWsName}
                  className="w-full rounded-lg border border-zinc-200 bg-white px-3 py-1.5 text-xs text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100"
                />
              </div>
            )}

            <div className="space-y-1.5">
              <div className="flex items-center justify-between gap-2">
                <label className="block font-medium text-zinc-700 dark:text-zinc-300">{t("任务标题", "Task Title")}</label>
                {isOverlyLongTaskTitle(taskTitleInput) && (
                  <button
                    type="button"
                    disabled={generatingSessionTitle}
                    onClick={async () => {
                      setGeneratingSessionTitle(true);
                      try {
                        const res = await store.generateTaskTitle({ text: taskTitleInput, description: taskDescInput, language: locale }, matchedExistingWorkspace?.id);
                        setTaskTitleInput(res.title);
                        setTaskDescInput(res.description);
                      } finally { setGeneratingSessionTitle(false); }
                    }}
                    className="inline-flex items-center gap-1 rounded-md bg-indigo-600 px-2 py-0.5 text-[11px] font-medium text-white transition hover:bg-indigo-500 disabled:opacity-50"
                  >
                    {generatingSessionTitle ? (<Loader2 className="h-3 w-3 animate-spin" />) : (<Sparkles className="h-3 w-3" />)}
                    {t("精简标题", "Auto-title")}
                  </button>
                )}
              </div>
              <input
                required
                autoFocus
                value={taskTitleInput}
                onChange={(e) => setTaskTitleInput(e.target.value)}
                placeholder={t("输入任务标题...", "Enter task title...")}
                className="w-full rounded-lg border border-zinc-200 bg-white px-3 py-2 text-sm font-medium text-zinc-900 outline-none transition placeholder:font-normal placeholder:text-zinc-400 focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100"
              />
            </div>

            <textarea
              rows={3}
              value={taskDescInput}
              onChange={(e) => setTaskDescInput(e.target.value)}
              placeholder={t("任务目标或说明（可选）...", "Task objective or details (optional)...")}
              className="w-full rounded-lg border border-zinc-200 bg-white px-3 py-2 text-xs text-zinc-900 outline-none transition placeholder:text-zinc-400 focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-950 dark:text-zinc-100"
            />

            <button
              type="button"
              aria-expanded={showCreateMore}
              onClick={() => setShowCreateMore((v) => !v)}
              className="inline-flex items-center gap-1.5 text-[11px] font-medium text-zinc-500 transition hover:text-zinc-800 dark:text-zinc-400 dark:hover:text-zinc-200"
            >
              <ChevronDown className={`h-3.5 w-3.5 transition-transform ${showCreateMore ? "rotate-180" : ""}`}/>
              <span>{t("更多选项（状态、提供方、写入范围、项目绑定）", "More options (status, provider, scope, project binding)")}</span>
              {createByPathDraftBinding?.status === "mismatch" && (
                <AlertTriangle className="h-3 w-3 text-amber-500" />
              )}
            </button>

            {showCreateMore && (
              <div className="space-y-3 rounded-xl border border-zinc-200/80 bg-zinc-50/70 p-3 dark:border-zinc-800 dark:bg-zinc-950/60">
                <div className="grid grid-cols-3 gap-2">
                  <div>
                    <label className="mb-1 block font-medium text-zinc-600 dark:text-zinc-400">{t("状态", "Status")}</label>
                    <select value={taskStatusInput} onChange={(e) => setTaskStatusInput(e.target.value as TaskStatus)} className="w-full rounded-lg border border-zinc-200 bg-white px-2 py-1.5 text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100">
                      <option value="ready">{t("就绪", "Ready")}</option> <option value="backlog">{t("待办", "Backlog")}</option>
                    </select>
                  </div>
                  <div>
                    <label className="mb-1 block font-medium text-zinc-600 dark:text-zinc-400">{t("隔离模式", "Isolation")}</label>
                    <select value={taskIsoInput} onChange={(e) => setTaskIsoInput(e.target.value as IsolationMode)} className="w-full rounded-lg border border-zinc-200 bg-white px-2 py-1.5 text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100">
                      <option value="git_worktree">{t("Git 工作树", "Git Worktree")}</option> <option value="shared_lock">{t("共享文件锁", "Shared Lock")}</option>
                      <option value="read_only">{t("只读", "Read Only")}</option>
                    </select>
                  </div>
                  <div>
                    <label className="mb-1 block font-medium text-zinc-600 dark:text-zinc-400">{t("提供方", "Provider")}</label>
                    <select value={taskProviderInput} onChange={(e) => setTaskProviderInput(e.target.value as AgentProvider | "")} className="w-full rounded-lg border border-zinc-200 bg-white px-2 py-1.5 text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100">
                      <option value="">{t("任意", "Any")}</option> <option value="antigravity">Antigravity</option>
                      <option value="codex">Codex</option> <option value="gemini">Gemini</option>
                      <option value="claude">Claude</option> <option value="mock">Mock</option>
                    </select>
                  </div>
                </div>

                <div>
                  <label className="mb-1 block font-medium text-zinc-600 dark:text-zinc-400">{t("写入范围（逗号分隔，留空不限）", "Write Scope (comma-separated, optional)")}</label>
                  <input
                    value={taskWriteScopeInput}
                    onChange={(e) => setTaskWriteScopeInput(e.target.value)}
                    placeholder="crates/**, web/src/**"
                    className="w-full rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 font-mono text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
                  />
                </div>

                {normalizedPathPreview &&
                  (!matchedExistingWorkspace || !matchedExistingWorkspace.antigravity_project_id ? (
                    <div className="space-y-1.5 border-t border-zinc-200/70 pt-2.5 dark:border-zinc-800">
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <div className="flex flex-wrap items-center gap-1.5">
                          <label className="block font-medium text-zinc-700 dark:text-zinc-300">{t("Antigravity 对话项目 ID（可选）", "Antigravity Project ID (optional)")}</label>
                          {createByPathDraftBinding && (
                            <span
                              className={`inline-flex items-center rounded-md px-1.5 py-0.5 text-[10px] font-medium ${
                                createByPathDraftBinding.status === "bound" || createByPathDraftBinding.status === "host_matched"
                                  ? "bg-emerald-500/12 text-emerald-700 dark:text-emerald-300"
                                  : createByPathDraftBinding.status === "mismatch"
                                  ? "bg-amber-500/15 text-amber-700 dark:text-amber-300"
                                  : "bg-zinc-200/70 text-zinc-600 dark:bg-zinc-800 dark:text-zinc-400"
                              }`}
                            >
                              {t(createByPathDraftBinding.labelZh, createByPathDraftBinding.labelEn)}
                            </span>
                          )}
                        </div>
                        <div className="flex flex-wrap items-center gap-1.5">
                          {createByPathDraftBinding?.matchedProject &&
                            workspaceProjectIdInput.trim() !== createByPathDraftBinding.matchedProject.id && (
                              <button
                                type="button"
                                onClick={() => setWorkspaceProjectIdInput(createByPathDraftBinding.matchedProject?.id ?? "")}
                                className="inline-flex items-center gap-1 rounded-md bg-emerald-500/12 px-2 py-0.5 text-[10px] font-medium text-emerald-700 hover:bg-emerald-500/20 dark:text-emerald-300"
                              >
                                <Sparkles className="h-2.5 w-2.5" />
                                {t(`填充匹配项: ${createByPathDraftBinding.matchedProject.name}`, `Use match: ${createByPathDraftBinding.matchedProject.name}`)}
                              </button>
                            )}
                          {!isStandaloneAntigravityProjectId(workspaceProjectIdInput) && (
                            <button
                              type="button"
                              onClick={() => setWorkspaceProjectIdInput(ANTIGRAVITY_STANDALONE_PROJECT_ID)}
                              className="rounded-md border border-zinc-200 bg-white px-2 py-0.5 text-[10px] font-medium text-zinc-700 hover:bg-zinc-100 dark:border-zinc-700 dark:bg-zinc-900 dark:text-zinc-200 dark:hover:bg-zinc-800"
                            >
                              {t("独立工作区会话 (outside-of-project)", "Standalone (outside-of-project)")}
                            </button>
                          )}
                        </div>
                      </div>
                      {store.antigravityProjects.length > 0 && (
                        <select
                          value={store.antigravityProjects.some((p) => p.id === workspaceProjectIdInput) ? workspaceProjectIdInput : ""}
                          onChange={(e) => setWorkspaceProjectIdInput(e.target.value)}
                          className="w-full rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 text-xs text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
                        >
                          <option value="">{t("— 选择已发现的 Antigravity / Codex 项目 —", "— Select discovered Antigravity / Codex project —")}</option>
                          <optgroup label={t("Antigravity 项目", "Antigravity Projects")}>
                            {store.antigravityProjects
                              .filter((proj) => getDiscoveredProjectProvider(proj) === "antigravity")
                              .map((proj) => {
                                const exact = proj.workspace_paths.some((p) => antigravityProjectPathMatches(normalizedPathPreview, p));
                                return (
                                  <option key={proj.id} value={proj.id}>
                                    {exact ? "★ " : ""}[Antigravity] {proj.name} ({proj.id}){proj.workspace_paths[0] ? ` · ${proj.workspace_paths[0]}` : ""}
                                  </option>
                                );
                              })}
                          </optgroup>
                          <optgroup label={t("Codex 本地项目", "Codex Local Projects")}>
                            {store.antigravityProjects
                              .filter((proj) => getDiscoveredProjectProvider(proj) === "codex" && !proj.remote_host)
                              .map((proj) => {
                                const exact = proj.workspace_paths.some((p) => antigravityProjectPathMatches(normalizedPathPreview, p));
                                return (
                                  <option key={proj.id} value={proj.id}>
                                    {exact ? "★ " : ""}[Codex] {proj.name}{proj.workspace_paths[0] ? ` · ${proj.workspace_paths[0]}` : ""}
                                  </option>
                                );
                              })}
                          </optgroup>
                          <optgroup label={t("Codex 远程项目", "Codex Remote Projects")}>
                            {store.antigravityProjects
                              .filter((proj) => getDiscoveredProjectProvider(proj) === "codex" && Boolean(proj.remote_host))
                              .map((proj) => (
                                <option key={proj.id} value={proj.id}>
                                  [Codex SSH:{proj.remote_host}] {proj.name}{proj.workspace_paths[0] ? ` · ${proj.workspace_paths[0]}` : ""}
                                </option>
                              ))}
                          </optgroup>
                        </select>
                      )}
                      <input
                        value={workspaceProjectIdInput}
                        onChange={(e) => setWorkspaceProjectIdInput(e.target.value)}
                        placeholder={t("或手动输入 project_id（Antigravity ID / codex:...）绑定对应对话空间...", "Or enter project_id (Antigravity ID / codex:...) to bind conversation project...")}
                        className="w-full rounded-lg border border-zinc-200 bg-white px-2.5 py-1.5 font-mono text-[11px] text-zinc-900 outline-none focus:border-indigo-500 dark:border-zinc-800 dark:bg-zinc-900 dark:text-zinc-100"
                      />
                      {createByPathDraftBinding?.status === "mismatch" && (
                        <p className="flex items-start gap-1.5 text-[11px] text-amber-700 dark:text-amber-300">
                          <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
                          <span>{t(createByPathDraftBinding.warningZh ?? "", createByPathDraftBinding.warningEn ?? "")}</span>
                        </p>
                      )}
                    </div>
                  ) : createByPathDraftBinding ? (
                    <div
                      className={`rounded-lg border px-2.5 py-2 text-[11px] ${
                        createByPathDraftBinding.status === "mismatch"
                          ? "border-amber-300/80 bg-amber-50/80 text-amber-900 dark:border-amber-500/35 dark:bg-amber-950/35 dark:text-amber-200"
                          : "border-emerald-200/80 bg-emerald-50/60 text-emerald-800 dark:border-emerald-500/30 dark:bg-emerald-950/30 dark:text-emerald-200"
                      }`}
                    >
                      <div className="flex items-center gap-1.5 font-medium">
                        {createByPathDraftBinding.status === "mismatch" ? (
                          <AlertTriangle className="h-3.5 w-3.5 shrink-0" />
                        ) : (
                          <Link2 className="h-3.5 w-3.5 shrink-0" />
                        )}
                        <span>
                          {t("Antigravity 绑定状态", "Antigravity Binding")}: {t(createByPathDraftBinding.labelZh, createByPathDraftBinding.labelEn)}
                        </span>
                      </div>
                      {(createByPathDraftBinding.warningZh || createByPathDraftBinding.warningEn) && (
                        <div className="mt-0.5 text-[10px] opacity-90">
                          {t(createByPathDraftBinding.warningZh ?? "", createByPathDraftBinding.warningEn ?? "")}
                        </div>
                      )}
                    </div>
                  ) : null)}
              </div>
            )}
          </div>
        </ModalShell>
      )}
    </div>
  );
}
