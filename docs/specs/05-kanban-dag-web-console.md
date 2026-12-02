# Spec 05: Kanban + DAG Web Console

**Directory Owner**: `web/` (`React 19` + `TypeScript` + `Vite` + `Tailwind CSS` + `lucide-react`)

---

## 1. Frontend Architecture & Layout

The Lokiro Web Console is a single-page application served statically by `lokiro-server` (from `web/dist`, default `http://127.0.0.1:7420`) or run in hot-reload dev mode via Vite (`web/vite.config.ts`).

### 1.1 Module Structure (`web/src/`)

- `api/client.ts` & `api/ws.ts`: Typed REST client for `/api/v1/*` and WebSocket subscriber for `/ws/events` with automatic `after_seq` reconnection.
- `i18n/index.tsx`: Full Chinese/English (`"zh"` / `"en"`) bilingual UI provider persisted in `localStorage` (`"lokiro-locale"`, default `"zh"`), syncing `document.documentElement.lang` & `document.title` and switching live via the `Header.tsx` toggle across all views, modals, status badges, and store toast notifications.
- `state/useLokiroStore.ts`, `state/auditReducer.ts`, `state/demoData.ts`: Reactive workspace state store hydrated from initial REST fetches (with offline demo fallback) and incrementally patched by incoming `AuditEvent` frames (`seq`-ordered deduplication; `ReplayStateSnapshot` reconstructs runs, steps, tasks, leases, channels, and approvals directly).
- `components/Layout/Header.tsx`: Top navigation bar, workspace selector, view switcher, active run status/controls, connection status, and replay toggle.
- `components/BoardAndDag/`:
  - `BoardAndDagWorkbench.tsx` & `KanbanBoard.tsx`: Columnar board (`Backlog`, `Ready`, `Claimed`, `Running`, `Blocked`, `InReview`, `Done`, `Failed`) with optimistic `version` checks plus inline run status bar and pause/resume/cancel/dispatch controls.
  - `TaskTreeView.tsx`: Hierarchical branching task tree & outline view with edge style differentiation (`HardDependency` solid, `SoftContext` dashed, `ArtifactHandoff` teal), inline branch/AI-decompose controls, leaf human acceptance actions, and **"Compile & Run from Here"**.
  - `TaskInspectorDrawer.tsx`: Task detail drawer for editing scopes, isolation/approval/discovery policies, and triggering compilation.
  - `RunConfirmModal.tsx`: Bottom-Up DAG task list preview (`CompiledPlan.tasks` with `depends_on_task_ids`, leaf confirmation badges, worktree branch previews, auto-decompose notice for unexpanded Human leaves, cycle path highlighting, conflict diagnostics, and `plan_hash`).
- `components/Sessions/WorkspaceSessionsView.tsx`: Live run & agent session monitor displaying active `WorkflowRun` progress, `RunStep` statuses, run controls (pause/resume/cancel/dispatch), and agent session activity.
- `components/Context/MasterContextView.tsx`: Document explorer, pinned badges, revision history, and side-by-side `ContextPatchProposal` diff editor.
- `components/Discussion/DiscussionView.tsx`: Bounded channels list, message budget meter (`used / message_budget`), and `[HUMAN DIRECTOR]` priority composer.
- `components/Approvals/ApprovalsView.tsx`: Unified HITL queue for `ContextPatch`, `TaskExecution`, `TaskCompletion`, `CommandExecution`, `FileConflictOverride`, and `Custom`.
- `components/Connectors/ConnectorsView.tsx`: Environment detector and one-click `.agents/mcp_config.json` + Codex CLI setup wizard.
- `components/Replay/TimelineReplayView.tsx`: Deterministic timeline scrubber over `audit_events`.

---

## 2. Kanban / DAG Dual View & "Compile & Run from Here"

```
+-----------------------------------------------------------------------------------+
| Lokiro  [Workspace: lokiro]   [Kanban | DAG] [Sessions] [Context] [Approvals (2)] |
|         [Connectors] [Run: Running] [Replay: OFF]             WS: Connected (#142)|
+-----------------------------------------------------------------------------------+
|                                                  |                                |
|  Hierarchical TaskTreeView (Tree / Outline)      |  Task Inspector Drawer         |
|                                                  |                                |
|   [T1: Core DTOs] ─HardDependency─▶ [T2: Store]  |  Selected: T2 (SharedLock)     |
|         │                              │         |  write_scope: crates/store/**  |
|    SoftContext                  ArtifactHandoff  |  [▶ Compile & Run from Here]   |
|         ▼                              ▼         |                                |
|   [T3: Specs]               [T4: MCP Tools]      |  Active Leases: crates/store/* |
|                                                  |  Channels: task:T2 (3/20 msgs) |
+-----------------------------------------------------------------------------------+
```

### 2.1 Dual Synchronization

- Kanban and DAG share the exact same normalized `tasks` and `task_edges` state.
- Dragging a card across Kanban columns sends `PATCH /api/v1/tasks/{task_id}` with `expected_version`, updating `status` and `kanban_column`.
- Linking two tasks in `TaskTreeView` creates a `TaskEdge` via `POST /api/v1/workspaces/{id}/edges` with an edge-kind picker (`HardDependency`, `SoftContext`, `ArtifactHandoff`), and adding child branches creates nested subtasks directly in the hierarchy.

### 2.2 "Compile & Run from Here" Workflow (Top-Down Plan -> Bottom-Up Implement -> Human Acceptance)

1. Humans plan root/parent nodes (`Human` badge), optionally expanding up to **3** child cases one layer deep via **AI Decompose (Top-Down)** or **Add Child Case** (or agents via `task_create_subtask`).
2. User selects any root node and clicks **Compile & Run from Here**.
3. **`RunConfirmModal`** previews the unified Bottom-Up `CompiledPlan.tasks` list (`Top-Down auto-decomposition -> Bottom-Up leaf implementation -> Human confirmation -> parent roll-up`), highlighting immediately ready leaf tasks (`is_leaf`, empty `depends_on_task_ids`), `Human Confirm` gates (`requires_human_confirmation`), worktree branch previews (`lokiro/task/{short_id}`), conflict diagnostics (`WORKTREE_MERGE_OVERLAP`, `EMPTY_WRITE_SCOPE_WILDCARD`), and an automatic decomposition notice if any `Human` leaf still has 0 children.
4. Once started, live run status and controls (pause / resume / cancel / dispatch) surface in `Header.tsx`, `BoardAndDagWorkbench.tsx`, and `Sessions` (`WorkspaceSessionsView.tsx`), while every `in_review` leaf case awaits explicit **Human Acceptance** (`确认完成` / `打回`) before unlocking its parent task's `depends_on_task_ids`.

---

## 3. Bottom-Up DAG Run Preview & Live Run Controls

Run preview and live execution monitoring are integrated directly into the Board/DAG workbench, top header, and Sessions view:
- **`RunConfirmModal`** (`components/BoardAndDag/RunConfirmModal.tsx`): Displays the deterministically ordered `CompiledPlan.tasks` (`PlannedTask[]`) with each task's `depends_on_task_ids` prerequisites, `IsolationMode` badge (`ReadOnly`, `SharedLock`, `GitWorktree`), `worktree_branch` preview (`lokiro/task/{short_id}`), leaf human confirmation flag, and compiler diagnostics (`WORKTREE_MERGE_OVERLAP`, `EMPTY_WRITE_SCOPE_WILDCARD`, `DAG_CYCLE_DETECTED`).
- **Live Run Status & Controls (`Header.tsx`, `BoardAndDagWorkbench.tsx`, `Sessions`)**: Shows active `WorkflowRun` status, pause/resume/cancel/dispatch controls, per-task `RunStep.status` overlays, assigned `AgentInfo` badges (`Antigravity`, `Codex`, `Gemini`, `Claude`, `Custom`, `Mock`), active `FileLease` pills (reflecting dynamic `SharedLock` protection), and `.lokiro/worktrees/<run>/<task>` indicators as independent DAG branches unlock on `prerequisites_unlocked`.

---

## 4. Master Context Diff Editor

- Left rail lists all `MasterContextDoc` items with **Pinned** (`pinned: true` badge), `version`, and `tags`.
- **Direct Edit**: Human Directors can edit markdown directly (`PUT /api/v1/context/docs/{doc_id}` with `expected_version`), immediately recording a `MasterContextRevision`.
- **Proposal Diff Queue**: Pending `ContextPatchProposal` items display:
  - Target doc, proposing agent (`proposer_agent_id`), `base_version` vs current `version` (highlighting `Superseded` patches).
  - Side-by-side or unified line diff between `base_version` content and `proposed_content`, plus `diff_summary` and `rationale`.
  - **Approve & Apply** / **Reject** actions calling `POST /api/v1/context/proposals/{proposal_id}/resolve`.

---

## 5. Bounded Discussion & `[HUMAN DIRECTOR]` Interjection

- Lists active `DiscussionChannel` entries generated by `CompiledPlan.channels` (`task:<id>`, `handoff:<u>-><v>`, `workspace:run`, and configured `ChannelScoped` channels).
- Displays each channel's participant chips (`participant_task_ids`) and budget gauge (`agent_messages_sent / message_budget`).
- Human messages sent from the composer are tagged `sender_type: "human_director"` and rendered with a distinct **`[HUMAN DIRECTOR]`** gold badge; they bypass agent message budgets so the human can always steer or unblock agents.

---

## 6. Approvals Queue

Centralized HITL inbox aggregating all `ApprovalStatus::Pending` requests from `/api/v1/workspaces/{id}/approvals`:
- **`CommandExecution`** (forwarded live from `codex app-server` `item/commandExecution/requestApproval`): Shows exact shell command, working directory, and task context; **Approve** / **Reject** unblocks the waiting Codex turn immediately.
- **`ContextPatch`**: Links directly to the Master Context diff view.
- **`TaskExecution` / `TaskCompletion`**: Shows `RunStep.diff_summary` and `handoff_summary` (including `.lokiro/worktrees/<run>/<task>` patch) before advancing or merging.
- **`FileConflictOverride` & `Custom`**: Allows reviewing scope exceptions or agent escalations.

---

## 7. Connectors & Per-MCP Model/Effort Configurator

- Calls `GET /api/v1/workspaces/{id}/connectors/status` to display readiness checks and `provider_presets` (models & supported `ReasoningEffort` tiers for Antigravity, Codex, Gemini, Claude, Custom):
  - Interactive **MCP Connector Profile** builder: select `provider`, `transport`, `model` (preset or custom ID), `effort` (`minimal | low | medium | high | xhigh | max`), MCP alias, and role tags, then save/edit/delete reusable `ConnectorProfile`s (`POST/PATCH/DELETE`).
  - Live generated snippets updated in real time: `.agents/mcp_config.json` (Antigravity), `codex mcp add` + `codex -m <model> -c 'model_reasoning_effort="<effort>"'` launch command, and copyable `agent_register` bootstrap prompt.
  - Task Inspector Drawer also exposes Connector Profile quick-select plus per-task `model` and `effort` overrides.
  - Local `lokiro-server` MCP HTTP URL (`http://127.0.0.1:7420/mcp`), `codex`/`agy`/`git` detection, and environment key presence (`OPENAI_API_KEY`, `GEMINI_API_KEY` — **never** displays secret values).
- One-click **Write `.agents/mcp_config.json`** button invokes `POST /api/v1/workspaces/{id}/connectors/init`.

---

## 8. Audit Timeline Replay Scrubber

- Accessible from the bottom replay bar on any run or workspace.
- Fetches ordered events via `GET /api/v1/workspaces/{id}/audit?run_id=<id>&after_seq=0`.
- Controls: **Play / Pause** (1x, 2x, 4x), **Step Back (`seq - 1`)**, **Step Forward (`seq + 1`)**, **Scrub Slider**, and **Exit Replay (Return to Live)**.
- Replays pure state reductions in the client (`reduceAuditEvents(initialState, events[0..cursor])` producing `ReplayStateSnapshot`) so the Kanban board, DAG node/step statuses, active file leases, approvals, and discussion feed visually rewind and step through exact historical execution without mutating server state.
