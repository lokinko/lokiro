//! Sequential single-window execution mode bridge and post-turn dialogue triage engine.
//!
//! Responsibilities:
//! 1. **Execution Mode Bridge** (`sequential_single_window` default | `parallel`):
//!    Provides durable workspace/run execution mode resolution backed by `AppState` caches,
//!    `shared_sessions` metadata records, and `audit_events` so `lokiro-server` compiles and
//!    operates independently before sibling task `8ae21052` merges `lokiro-core`/`lokiro-store`
//!    schema columns. Every swap point is tagged with `PARENT_ROLLUP_SWAP`.
//! 2. **Dialogue Signal Extraction & Triage Engine**:
//!    After a live step executes (and before `reconcile_task_outcome`), inspects `outcome.summary`,
//!    `raw_output["assistant_text"]`, `raw_output["waiting_for_user"]`, and `diff_summary` to
//!    detect model clarification questions or supplemental findings/constraints, then chooses
//!    among 5 structured [`DialogueTriageAction`] outcomes:
//!    - `proceed_as_is`
//!    - `answer_in_same_window` (protected by `MAX_CLARIFICATION_ROUNDS = 2`)
//!    - `append_incremental_context`
//!    - `adjust_next_task_content`
//!    - `escalate_to_human`

use super::*;

/// Maximum number of automatic same-window clarification replies per task before escalating to human.
pub const MAX_CLARIFICATION_ROUNDS: usize = 2;

const EXEC_MODE_META_PARENT_KEY: &str = "__execution_mode__";
const MAX_EXTRACTED_SIGNALS: usize = 6;
const MAX_SIGNAL_CHARS: usize = 280;
const MAX_PENDING_INCREMENTAL_NOTES: usize = 16;

// =============================================================================
// Execution Mode Resolution & Durable Persistence Bridge
// =============================================================================

fn workspace_exec_mode_scope(workspace_id: &str) -> String {
    format!("meta:ws:{workspace_id}")
}

fn run_exec_mode_scope(run_id: &str) -> String {
    format!("meta:run:{run_id}")
}

async fn save_mode_bridge_record(store: &lokiro_store::Store, scope_key: &str, mode: ExecutionMode) {
    let _ = store
        .upsert_shared_session(SharedSessionRecord {
            scope_key: scope_key.to_string(),
            parent_task_id: EXEC_MODE_META_PARENT_KEY.to_string(),
            conversation_id: mode.as_str().to_string(),
            provider: AgentProvider::Custom,
            transport: AgentTransport::InProcess,
            model: None,
            turns_json: json!({ "execution_mode": mode.as_str() }),
            updated_at: Utc::now(),
        })
        .await;
}

async fn load_mode_bridge_record(store: &lokiro_store::Store, scope_key: &str) -> Option<ExecutionMode> {
    let rec = store
        .get_shared_session(scope_key, EXEC_MODE_META_PARENT_KEY)
        .await
        .ok()
        .flatten()?;
    rec.turns_json
        .get("execution_mode")
        .and_then(Value::as_str)
        .or(Some(rec.conversation_id.as_str()))
        .and_then(|s| s.parse::<ExecutionMode>().ok())
}

/// Resolves the default [`ExecutionMode`] configured for `workspace_id`.
///
/// Defaults to [`ExecutionMode::SequentialSingleWindow`] when unset.
///
/// PARENT_ROLLUP_SWAP: Read `store.get_workspace(workspace_id)?.default_execution_mode` once `8ae21052` merges.
pub async fn resolve_workspace_execution_mode(state: &AppState, workspace_id: &str) -> ExecutionMode {
    if let Some(cached) = state.get_workspace_execution_mode_cached(workspace_id).await {
        return cached;
    }
    if let Some(persisted) = load_mode_bridge_record(&state.store, &workspace_exec_mode_scope(workspace_id)).await {
        state.set_workspace_execution_mode(workspace_id, persisted).await;
        return persisted;
    }
    if let Ok(events) = state
        .store
        .list_latest_timeline(workspace_id, None, None, Some("workspace.execution_mode_changed"), Some(10))
        .await
        && let Some(mode) = events.iter().rev().find_map(|ev| {
            ev.payload
                .get("default_execution_mode")
                .or_else(|| ev.payload.get("execution_mode"))
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<ExecutionMode>().ok())
        })
    {
        state.set_workspace_execution_mode(workspace_id, mode).await;
        return mode;
    }
    ExecutionMode::SequentialSingleWindow
}

/// Persists a workspace's default [`ExecutionMode`] in memory and durable bridge storage.
///
/// PARENT_ROLLUP_SWAP: Persist directly on `workspaces.default_execution_mode` once `8ae21052` merges.
pub async fn persist_workspace_execution_mode(
    state: &AppState,
    workspace_id: &str,
    mode: ExecutionMode,
    actor: Option<&str>,
) {
    let prev = resolve_workspace_execution_mode(state, workspace_id).await;
    state.set_workspace_execution_mode(workspace_id, mode).await;
    save_mode_bridge_record(&state.store, &workspace_exec_mode_scope(workspace_id), mode).await;
    if let Some(actor_name) = actor
        && prev != mode
    {
        let _ = state
            .store
            .append_audit_event(
                workspace_id,
                None,
                None,
                None,
                "workspace.execution_mode_changed",
                actor_name,
                json!({
                    "default_execution_mode": mode,
                    "previous_default_execution_mode": prev,
                }),
            )
            .await;
    }
}

/// Initializes a newly started run's [`ExecutionMode`] in memory and durable bridge storage.
///
/// PARENT_ROLLUP_SWAP: Pass `execution_mode` inside `StartRunOptions` once `8ae21052` merges.
pub async fn initialize_run_execution_mode(
    state: &AppState,
    workspace_id: &str,
    run_id: &str,
    mode: ExecutionMode,
) {
    let _ = workspace_id;
    state.set_run_execution_mode(run_id, mode).await;
    save_mode_bridge_record(&state.store, &run_exec_mode_scope(run_id), mode).await;
}

/// Resolves the effective [`ExecutionMode`] for `run_id`, falling back to the workspace default
/// and finally [`ExecutionMode::SequentialSingleWindow`].
///
/// PARENT_ROLLUP_SWAP: Read `run.execution_mode` directly from `workflow_runs` once `8ae21052` merges.
pub async fn resolve_run_execution_mode(
    state: &AppState,
    workspace_id: &str,
    run_id: &str,
) -> ExecutionMode {
    if let Some(cached) = state.get_run_execution_mode_cached(run_id).await {
        return cached;
    }
    if let Some(persisted) = load_mode_bridge_record(&state.store, &run_exec_mode_scope(run_id)).await {
        state.set_run_execution_mode(run_id, persisted).await;
        return persisted;
    }
    if let Ok(events) = state
        .store
        .list_latest_timeline(workspace_id, Some(run_id), None, Some("run.execution_mode_changed"), Some(10))
        .await
        && let Some(mode) = events.iter().rev().find_map(|ev| {
            ev.payload
                .get("execution_mode")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<ExecutionMode>().ok())
        })
    {
        state.set_run_execution_mode(run_id, mode).await;
        return mode;
    }
    resolve_workspace_execution_mode(state, workspace_id).await
}

/// Updates an active run's [`ExecutionMode`], persists it durably, and emits
/// `run.execution_mode_changed` (which streams immediately to WebSocket subscribers).
///
/// PARENT_ROLLUP_SWAP: Delegate to `store.update_run_execution_mode` once `8ae21052` merges.
pub async fn update_run_execution_mode_persisted(
    state: &AppState,
    run_id: &str,
    execution_mode: ExecutionMode,
    actor: &str,
) -> LokiroResult<(lokiro_core::WorkflowRun, ExecutionMode)> {
    let run = state.store.get_run(run_id).await?;
    if matches!(
        run.status,
        lokiro_core::RunStatus::Completed
            | lokiro_core::RunStatus::Failed
            | lokiro_core::RunStatus::Cancelled
    ) {
        return Err(LokiroError::Conflict(format!(
            "workflow run '{run_id}' is already {:?} and its execution_mode cannot be changed",
            run.status
        )));
    }
    let previous = resolve_run_execution_mode(state, &run.workspace_id, run_id).await;
    state.set_run_execution_mode(run_id, execution_mode).await;
    save_mode_bridge_record(&state.store, &run_exec_mode_scope(run_id), execution_mode).await;

    if previous != execution_mode {
        let _ = state
            .store
            .append_audit_event(
                &run.workspace_id,
                Some(run_id),
                None,
                None,
                "run.execution_mode_changed",
                actor,
                json!({
                    "execution_mode": execution_mode,
                    "previous_execution_mode": previous,
                }),
            )
            .await?;
    }

    Ok((run, execution_mode))
}

/// Returns `true` if `approval` is a structured HITL dialogue escalation created by [`escalate_step_dialogue_to_human`].
pub fn is_dialogue_escalation_approval(approval: &ApprovalRequest) -> bool {
    approval
        .payload
        .get("dialogue_escalation")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Returns `true` when `run_id` currently has a pending human dialogue escalation approval,
/// pausing sequential queue advancement until the human replies or resolves it.
pub async fn run_has_pending_dialogue_escalation(
    state: &AppState,
    workspace_id: &str,
    run_id: &str,
) -> bool {
    state
        .store
        .list_approvals(workspace_id, Some(ApprovalStatus::Pending))
        .await
        .unwrap_or_default()
        .iter()
        .any(|a| a.run_id.as_deref() == Some(run_id) && is_dialogue_escalation_approval(a))
}

/// Resets a task's persisted clarification round counter after human clarification arrives
/// via `continue_with_supplement`.
pub async fn reset_task_clarification_rounds(
    state: &AppState,
    workspace_id: &str,
    run_id: &str,
    task_id: &str,
) {
    if let Some(mut sess) = load_single_window_session(&state.store, workspace_id, run_id).await
        && sess.clarification_rounds_by_task.remove(task_id).is_some()
    {
        save_single_window_session(&state.store, workspace_id, run_id, &sess).await;
    }
    let task_key = format!("task:{task_id}");
    if let Some(mut task_sess) =
        load_workspace_shared_session(&state.store, workspace_id, Some(run_id), &task_key).await
        && task_sess.clarification_rounds_by_task.remove(task_id).is_some()
    {
        save_workspace_shared_session(&state.store, workspace_id, Some(run_id), &task_key, &task_sess).await;
    }
    merge_task_metadata(
        state,
        task_id,
        &[
            ("dialogue_clarification_rounds", json!(0)),
            ("dialogue_escalation_resolved", json!(true)),
        ],
    )
    .await;
}

// =============================================================================
// Dialogue Signal Extraction & Triage Types
// =============================================================================

/// Structured signals extracted from an agent turn's output before triage evaluation.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DialogueSignalExtraction {
    pub waiting_for_user: bool,
    #[serde(default)]
    pub detected_questions: Vec<String>,
    #[serde(default)]
    pub supplemental_details: Vec<String>,
    pub combined_text: String,
}

impl DialogueSignalExtraction {
    pub fn has_signals(&self) -> bool {
        self.waiting_for_user
            || !self.detected_questions.is_empty()
            || !self.supplemental_details.is_empty()
    }
}

/// Five structured post-turn dialogue triage actions.
///
/// PARENT_ROLLUP_SWAP: Replace with `lokiro_core::DialogueTriageAction` once `8ae21052` merges.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum DialogueTriageAction {
    ProceedAsIs,
    AnswerInSameWindow,
    AppendIncrementalContext,
    AdjustNextTaskContent,
    EscalateToHuman,
}

impl DialogueTriageAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ProceedAsIs => "proceed_as_is",
            Self::AnswerInSameWindow => "answer_in_same_window",
            Self::AppendIncrementalContext => "append_incremental_context",
            Self::AdjustNextTaskContent => "adjust_next_task_content",
            Self::EscalateToHuman => "escalate_to_human",
        }
    }
}

/// Structured output returned by [`evaluate_step_dialogue_triage`].
///
/// PARENT_ROLLUP_SWAP: Align with `lokiro_core::DialogueTriageDecision` once `8ae21052` merges.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DialogueTriageDecision {
    pub action: DialogueTriageAction,
    pub rationale: String,
    #[serde(default)]
    pub detected_questions: Vec<String>,
    #[serde(default)]
    pub supplemental_details: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clarification_reply: Option<String>,
    #[serde(default)]
    pub incremental_notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_next_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adjusted_next_description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escalation_reason: Option<String>,
    #[serde(default)]
    pub evaluated_by: String,
}

impl DialogueTriageDecision {
    pub fn proceed_as_is(rationale: impl Into<String>, evaluated_by: impl Into<String>) -> Self {
        Self {
            action: DialogueTriageAction::ProceedAsIs,
            rationale: rationale.into(),
            detected_questions: Vec::new(),
            supplemental_details: Vec::new(),
            clarification_reply: None,
            incremental_notes: Vec::new(),
            target_next_task_id: None,
            adjusted_next_description: None,
            escalation_reason: None,
            evaluated_by: evaluated_by.into(),
        }
    }
}

fn push_unique_bounded(out: &mut Vec<String>, raw: &str, max_items: usize, max_chars: usize) {
    if out.len() >= max_items {
        return;
    }
    let cleaned = raw
        .trim()
        .trim_start_matches(['-', '*', '•', '>', ' '])
        .trim();
    if cleaned.chars().count() < 4 {
        return;
    }
    let bounded = truncate_chars(cleaned, max_chars);
    let norm = bounded.to_ascii_lowercase();
    if !out.iter().any(|existing| existing.to_ascii_lowercase() == norm) {
        out.push(bounded);
    }
}

fn strip_urls_and_inline_code(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_backtick = false;
    for ch in line.chars() {
        if ch == '`' {
            in_backtick = !in_backtick;
            continue;
        }
        if !in_backtick {
            out.push(ch);
        }
    }
    out.split_whitespace()
        .filter(|tok| {
            let low = tok.to_ascii_lowercase();
            !(low.starts_with("http://") || low.starts_with("https://") || low.starts_with("/api/"))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn looks_like_question_line(raw_line: &str, waiting_for_user: bool) -> bool {
    let stripped = strip_urls_and_inline_code(raw_line);
    let trimmed = stripped.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();

    const EXPLICIT_CLARIFY_PHRASES: &[&str] = &[
        "please confirm",
        "please clarify",
        "need confirmation",
        "need your confirmation",
        "need your input",
        "waiting for your confirmation",
        "waiting for user",
        "awaiting confirmation",
        "before i proceed",
        "before proceeding",
        "could you confirm",
        "would you like me to",
        "do you want me to",
        "which option should",
        "question for you",
        "请确认",
        "需要确认",
        "确认一下",
        "请告知",
        "请明确",
        "等待用户输入",
        "等待确认",
        "需要您确认",
        "需要您拍板",
        "进一步确认",
        "请问",
    ];
    if EXPLICIT_CLARIFY_PHRASES.iter().any(|p| lower.contains(p)) {
        return true;
    }

    let ends_with_question = trimmed.ends_with('?') || trimmed.ends_with('？');
    let has_interior_question = trimmed.contains('？')
        || trimmed.match_indices('?').any(|(idx, _)| {
            let before = trimmed[..idx].chars().next_back();
            !matches!(before, Some(')' | ']' | '}' | '_'))
        });

    if !(ends_with_question || has_interior_question) {
        return false;
    }
    if waiting_for_user {
        return true;
    }

    const INTERROGATIVE_MARKERS: &[&str] = &[
        "should ",
        "should i",
        "should we",
        "would you",
        "do you",
        "could you",
        "can you",
        "which ",
        "what ",
        "how should",
        "whether ",
        "prefer ",
        "option ",
        "confirm",
        "clarify",
        "let me know",
        "proceed",
        "是否",
        "还是",
        "采用哪种",
        "哪种",
        "怎么处理",
        "如何处理",
        "要不要",
        "需不需要",
        "可以吗",
        "能否",
        "希望",
        "应该",
    ];
    INTERROGATIVE_MARKERS.iter().any(|m| lower.contains(m))
}

fn looks_like_supplemental_detail_line(raw_line: &str) -> bool {
    let trimmed = raw_line
        .trim()
        .trim_start_matches(['-', '*', '•', '>', ' '])
        .trim();
    if trimmed.chars().count() < 8 || trimmed.starts_with('#') {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();

    const SUPPLEMENTAL_MARKERS: &[&str] = &[
        "note:",
        "important:",
        "caveat:",
        "constraint:",
        "decision:",
        "discovery:",
        "finding:",
        "supplemental:",
        "supplemental detail",
        "for next step",
        "for the next step",
        "for next task",
        "for the next task",
        "next task should",
        "next step should",
        "adjust next task",
        "update next task",
        "follow-up:",
        "follow up:",
        "breaking change:",
        "schema note:",
        "api contract:",
        "assumption:",
        "补充细节",
        "补充说明",
        "注意事项",
        "注意：",
        "注意:",
        "关键发现",
        "发现：",
        "发现:",
        "约束：",
        "约束:",
        "决策：",
        "决策:",
        "后续任务",
        "下一步任务",
        "下步任务",
        "下一步需要",
        "下步需要",
        "建议调整",
        "需要调整",
        "接口约定",
        "前置条件",
        "附注：",
        "附注:",
    ];
    SUPPLEMENTAL_MARKERS.iter().any(|m| lower.contains(m))
}

fn is_waiting_run_state(run_state: &str) -> bool {
    matches!(
        run_state,
        "RUN_STATE_WAITING_FOR_USER"
            | "RUN_STATE_WAITING"
            | "RUN_STATE_PAUSED"
            | "RUN_STATE_AWAITING_INPUT"
            | "RUN_STATE_INPUT_REQUIRED"
    )
}

/// Extracts clarification questions and supplemental details from a step's execution outcome.
pub fn extract_dialogue_signals(
    outcome: &lokiro_runtime::ExecutionOutcome,
    diff_summary: Option<&str>,
) -> DialogueSignalExtraction {
    let raw = outcome.raw_output.as_ref();
    let waiting_flag = raw
        .and_then(|v| v.get("waiting_for_user"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let waiting_state = raw
        .and_then(|v| {
            v.get("run_state")
                .and_then(Value::as_str)
                .or_else(|| {
                    v.get("conversation")
                        .and_then(|c| c.get("state"))
                        .and_then(|s| s.get("runState"))
                        .and_then(Value::as_str)
                })
        })
        .is_some_and(is_waiting_run_state);
    let waiting_for_user = waiting_flag || waiting_state;

    let assistant_text = raw
        .and_then(|v| read_nonempty_json_str(v, "assistant_text"))
        .unwrap_or_default();
    let waiting_prompt = raw
        .and_then(|v| {
            read_nonempty_json_str(v, "waiting_for_user_prompt")
                .or_else(|| read_nonempty_json_str(v, "waiting_question"))
        })
        .unwrap_or_default();

    let mut text_blocks: Vec<String> = Vec::new();
    if !waiting_prompt.is_empty() {
        text_blocks.push(waiting_prompt.clone());
    }
    if !assistant_text.is_empty() {
        text_blocks.push(assistant_text.clone());
    }
    let summary_trimmed = outcome.summary.trim();
    if !summary_trimmed.is_empty() && !text_blocks.iter().any(|b| b.contains(summary_trimmed)) {
        text_blocks.push(summary_trimmed.to_string());
    }
    if let Some(diff) = diff_summary.map(str::trim).filter(|s| !s.is_empty())
        && !text_blocks.iter().any(|b| b.contains(diff))
    {
        // Include diff summary in combined_text for triage context, without scanning code diffs as questions.
        let _ = diff;
    }

    let combined_text = text_blocks.join("\n");
    let mut detected_questions: Vec<String> = Vec::new();
    let mut supplemental_details: Vec<String> = Vec::new();

    // 1. Honor explicit structured arrays emitted by runtime adapters if present.
    if let Some(v) = raw {
        for key in ["detected_questions", "questions"] {
            if let Some(arr) = v.get(key).and_then(Value::as_array) {
                for item in arr.iter().filter_map(Value::as_str) {
                    push_unique_bounded(&mut detected_questions, item, MAX_EXTRACTED_SIGNALS, MAX_SIGNAL_CHARS);
                }
            }
        }
        for key in ["supplemental_details", "incremental_notes"] {
            if let Some(arr) = v.get(key).and_then(Value::as_array) {
                for item in arr.iter().filter_map(Value::as_str) {
                    push_unique_bounded(&mut supplemental_details, item, MAX_EXTRACTED_SIGNALS, MAX_SIGNAL_CHARS);
                }
            }
        }
    }

    // 2. Scan natural-language text lines outside fenced code blocks.
    let mut in_fence = false;
    for raw_line in combined_text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || trimmed.is_empty() {
            continue;
        }
        let is_q = looks_like_question_line(trimmed, waiting_for_user);
        let is_supp = looks_like_supplemental_detail_line(trimmed);
        if is_q {
            push_unique_bounded(&mut detected_questions, trimmed, MAX_EXTRACTED_SIGNALS, MAX_SIGNAL_CHARS);
        }
        if is_supp {
            push_unique_bounded(&mut supplemental_details, trimmed, MAX_EXTRACTED_SIGNALS, MAX_SIGNAL_CHARS);
        }
    }

    if waiting_for_user && detected_questions.is_empty() {
        let fallback_q = if !waiting_prompt.is_empty() {
            waiting_prompt
        } else if !assistant_text.is_empty() {
            assistant_text
        } else {
            summary_trimmed.to_string()
        };
        if !fallback_q.is_empty() {
            push_unique_bounded(&mut detected_questions, &fallback_q, MAX_EXTRACTED_SIGNALS, MAX_SIGNAL_CHARS);
        }
    }

    DialogueSignalExtraction {
        waiting_for_user,
        detected_questions,
        supplemental_details,
        combined_text,
    }
}

// =============================================================================
// Next Queued Task Discovery & Deterministic / Model Triage Evaluation
// =============================================================================

/// Finds the next queued task in `run_id` after `current_task_id` following strict Bottom-Up
/// and `compare_tasks_by_priority` ordering.
///
/// Prefers the highest-priority remaining `Ready` task; if none is `Ready`, inspects `Blocked`
/// tasks whose remaining unmet prerequisites consist solely of `current_task_id` (such as a
/// chained downstream task or parent roll-up).
pub async fn find_next_queued_task(
    state: &AppState,
    workspace_id: &str,
    run_id: &str,
    compiled_plan: &CompiledPlan,
    current_task_id: &str,
) -> Option<TaskNode> {
    let steps = state.store.list_run_steps(run_id).await.ok()?;
    let all_tasks = state.store.list_tasks(workspace_id, None).await.ok()?;
    let task_map: HashMap<&str, &TaskNode> = all_tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let step_status_map: HashMap<&str, TaskStatus> =
        steps.iter().map(|s| (s.task_id.as_str(), s.status)).collect();

    let mut ready_candidates: Vec<TaskNode> = steps
        .iter()
        .filter(|s| s.task_id != current_task_id && s.status == TaskStatus::Ready)
        .filter_map(|s| task_map.get(s.task_id.as_str()).copied().cloned())
        .collect();
    if !ready_candidates.is_empty() {
        ready_candidates.sort_by(compare_tasks_by_priority);
        return ready_candidates.into_iter().next();
    }

    // Fallback: find the highest-priority Blocked task that will unlock once `current_task_id` finishes.
    let mut unlockable_candidates: Vec<TaskNode> = compiled_plan
        .tasks
        .iter()
        .filter(|planned| {
            planned.task_id != current_task_id
                && step_status_map.get(planned.task_id.as_str()) == Some(&TaskStatus::Blocked)
                && planned.depends_on_task_ids.iter().any(|d| d == current_task_id)
                && planned.depends_on_task_ids.iter().all(|dep| {
                    dep == current_task_id
                        || matches!(
                            step_status_map.get(dep.as_str()),
                            Some(TaskStatus::Done | TaskStatus::Cancelled)
                        )
                })
        })
        .filter_map(|p| task_map.get(p.task_id.as_str()).copied().cloned())
        .collect();
    if !unlockable_candidates.is_empty() {
        unlockable_candidates.sort_by(compare_tasks_by_priority);
        return unlockable_candidates.into_iter().next();
    }

    // Second fallback: any remaining Blocked sibling under the same parent or remaining Blocked step.
    let mut remaining_blocked: Vec<TaskNode> = steps
        .iter()
        .filter(|s| s.task_id != current_task_id && s.status == TaskStatus::Blocked)
        .filter_map(|s| task_map.get(s.task_id.as_str()).copied().cloned())
        .collect();
    remaining_blocked.sort_by(compare_tasks_by_priority);
    remaining_blocked.into_iter().next()
}

fn contains_business_escalation_marker(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    const ESCALATION_MARKERS: &[&str] = &[
        "business decision",
        "product decision",
        "pricing",
        "billing",
        "budget",
        "legal",
        "compliance",
        "drop table",
        "delete production",
        "production database",
        "production credential",
        "secret key",
        "api key",
        "security policy",
        "permission policy",
        "breaking api removal",
        "human decision",
        "require human approval",
        "业务拍板",
        "业务决策",
        "产品决策",
        "定价",
        "计费",
        "预算",
        "合规",
        "法务",
        "生产库",
        "生产数据库",
        "删除生产",
        "密钥",
        "凭证",
        "权限策略",
        "是否上线",
        "人工拍板",
        "需要人工拍板",
        "无法自主决定",
        "无法自行决定",
    ];
    ESCALATION_MARKERS.iter().any(|m| lower.contains(m))
}

fn indicates_next_task_adjustment(text: &str, next_task: Option<&TaskNode>) -> bool {
    let lower = text.to_ascii_lowercase();
    const ADJUST_MARKERS: &[&str] = &[
        "next task",
        "next step",
        "downstream task",
        "subsequent task",
        "adjust next",
        "update next",
        "modify next",
        "revise next",
        "change scope",
        "update description",
        "expand scope",
        "narrow scope",
        "instead of",
        "renamed to",
        "endpoint changed",
        "schema changed",
        "下一任务",
        "下一步任务",
        "下步任务",
        "后续任务",
        "建议调整",
        "需要调整",
        "调整范围",
        "调整描述",
        "修改描述",
        "更新描述",
        "变更接口",
        "改为",
        "替代",
    ];
    if ADJUST_MARKERS.iter().any(|m| lower.contains(m)) {
        return true;
    }
    if let Some(nt) = next_task {
        let title_low = nt.title.trim().to_ascii_lowercase();
        if title_low.chars().count() >= 4 && lower.contains(&title_low) {
            return true;
        }
    }
    false
}

fn extract_search_keywords(text: &str) -> Vec<String> {
    let mut keywords = Vec::new();
    let lower = text.to_ascii_lowercase();
    for tok in lower.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-' && c != '/') {
        let clean = tok.trim_matches(|c: char| matches!(c, '_' | '-' | '/'));
        if clean.len() >= 3
            && !matches!(
                clean,
                "the" | "and" | "for" | "with" | "this" | "that" | "from" | "should" | "would"
                    | "could" | "please" | "confirm" | "clarify" | "what" | "which" | "whether"
                    | "into" | "have" | "will" | "task" | "step" | "next" | "file" | "code"
            )
            && !keywords.iter().any(|k| k == clean)
        {
            keywords.push(clean.to_string());
        }
    }
    // Extract CJK bigrams/phrases (2..=4 chars) for Chinese grounding matching.
    let cjk_runs: Vec<String> = text
        .split(|c: char| !('\u{4E00}'..='\u{9FFF}').contains(&c))
        .filter(|s| s.chars().count() >= 2)
        .map(ToString::to_string)
        .collect();
    for run in cjk_runs {
        let chars: Vec<char> = run.chars().collect();
        for w in chars.windows(2) {
            let bi: String = w.iter().collect();
            if !matches!(
                bi.as_str(),
                "是否" | "需要" | "确认" | "请问" | "采用" | "使用" | "可以" | "还是" | "应该"
                    | "如何" | "怎么" | "处理" | "继续" | "我们" | "一下" | "这个" | "那个"
            ) && !keywords.iter().any(|k| k == &bi)
            {
                keywords.push(bi);
                if keywords.len() >= 24 {
                    break;
                }
            }
        }
        if keywords.len() >= 24 {
            break;
        }
    }
    keywords
}

fn collect_grounded_snippets(
    questions: &[String],
    pinned_docs: &[MasterContextDoc],
    parent_task: Option<&TaskNode>,
    current_task: &TaskNode,
) -> Vec<String> {
    let q_joined = questions.join("\n");
    let keywords = extract_search_keywords(&q_joined);
    let mut snippets: Vec<String> = Vec::new();

    for doc in pinned_docs.iter().filter(|d| d.pinned) {
        for line in doc.content.lines() {
            let trimmed = line.trim();
            if trimmed.chars().count() < 6 {
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            let matched = keywords.iter().any(|k| lower.contains(&k.to_ascii_lowercase()) || trimmed.contains(k.as_str()));
            if matched {
                push_unique_bounded(
                    &mut snippets,
                    &format!("[Master Context `{}`]: {}", doc.slug, trimmed),
                    4,
                    220,
                );
            }
        }
    }

    if let Some(parent) = parent_task {
        let p_text = format!("{} {}", parent.title, parent.description);
        let p_low = p_text.to_ascii_lowercase();
        let matched = keywords.is_empty()
            || keywords.iter().any(|k| p_low.contains(&k.to_ascii_lowercase()) || p_text.contains(k.as_str()));
        if matched && !parent.description.trim().is_empty() {
            push_unique_bounded(
                &mut snippets,
                &format!("[Parent Goal `{}`]: {}", parent.title, parent.description.trim()),
                5,
                220,
            );
        }
        if let Some(decomp) = parent
            .metadata
            .get("decomposition_summary")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            push_unique_bounded(
                &mut snippets,
                &format!("[Parent Decomposition]: {decomp}"),
                6,
                220,
            );
        }
    }

    if !current_task.description.trim().is_empty() {
        let c_low = current_task.description.to_ascii_lowercase();
        let matched = keywords
            .iter()
            .any(|k| c_low.contains(&k.to_ascii_lowercase()) || current_task.description.contains(k.as_str()));
        if matched {
            push_unique_bounded(
                &mut snippets,
                &format!("[Current Task Spec]: {}", current_task.description.trim()),
                6,
                220,
            );
        }
    }
    if !current_task.write_scope.is_empty()
        && (q_joined.to_ascii_lowercase().contains("scope")
            || q_joined.to_ascii_lowercase().contains("file")
            || q_joined.contains("范围")
            || q_joined.contains("文件"))
    {
        push_unique_bounded(
            &mut snippets,
            &format!("[Write Scope]: {}", current_task.write_scope.join(", ")),
            6,
            220,
        );
    }

    snippets
}

fn build_adjusted_description(
    next_task: &TaskNode,
    source_task: &TaskNode,
    notes: &[String],
) -> String {
    let base = next_task.description.trim();
    let bullet_lines: Vec<String> = notes
        .iter()
        .map(|n| format!("- {}", truncate_chars(n, MAX_SIGNAL_CHARS)))
        .collect();
    let appendix = format!(
        "[Adjusted from previous task '{}']\n{}",
        source_task.title,
        bullet_lines.join("\n")
    );
    if base.is_empty() {
        appendix
    } else if base.contains(&appendix) {
        base.to_string()
    } else {
        format!("{base}\n\n{appendix}")
    }
}

/// Deterministic local dialogue triage evaluator (used directly in mock/offline/deterministic
/// mode and as the resilient fallback when a live model triage response is unavailable or non-JSON).
pub fn evaluate_dialogue_triage_deterministic(
    signals: &DialogueSignalExtraction,
    pinned_docs: &[MasterContextDoc],
    parent_task: Option<&TaskNode>,
    current_task: &TaskNode,
    next_task: Option<&TaskNode>,
    prior_clarification_rounds: usize,
) -> DialogueTriageDecision {
    if !signals.has_signals() {
        return DialogueTriageDecision::proceed_as_is(
            "No blocking questions or supplemental context signals detected.",
            "deterministic_fast_path",
        );
    }

    let has_questions = signals.waiting_for_user || !signals.detected_questions.is_empty();
    let questions_joined = signals.detected_questions.join("\n");

    // 1. Handle detected questions / waiting_for_user first.
    if has_questions {
        // Hard circuit breaker: never exceed MAX_CLARIFICATION_ROUNDS.
        if prior_clarification_rounds >= MAX_CLARIFICATION_ROUNDS {
            let reason = format!(
                "Clarification round limit ({MAX_CLARIFICATION_ROUNDS}) reached for task '{}' with remaining unanswered question(s).",
                current_task.title
            );
            return DialogueTriageDecision {
                action: DialogueTriageAction::EscalateToHuman,
                rationale: reason.clone(),
                detected_questions: signals.detected_questions.clone(),
                supplemental_details: signals.supplemental_details.clone(),
                clarification_reply: None,
                incremental_notes: Vec::new(),
                target_next_task_id: None,
                adjusted_next_description: None,
                escalation_reason: Some(reason),
                evaluated_by: "deterministic_circuit_breaker".to_string(),
            };
        }

        // High-stakes / business decision questions must escalate to human immediately.
        if contains_business_escalation_marker(&questions_joined)
            || contains_business_escalation_marker(&signals.combined_text)
        {
            let reason = "Detected question requires a human business/policy decision that cannot be decided autonomously.".to_string();
            return DialogueTriageDecision {
                action: DialogueTriageAction::EscalateToHuman,
                rationale: reason.clone(),
                detected_questions: signals.detected_questions.clone(),
                supplemental_details: signals.supplemental_details.clone(),
                clarification_reply: None,
                incremental_notes: Vec::new(),
                target_next_task_id: None,
                adjusted_next_description: None,
                escalation_reason: Some(reason),
                evaluated_by: "deterministic_triage".to_string(),
            };
        }

        // Check if Master Context / parent goal / current task spec provides direct grounding.
        let grounded = collect_grounded_snippets(
            &signals.detected_questions,
            pinned_docs,
            parent_task,
            current_task,
        );
        if !grounded.is_empty() {
            let reply = format!(
                "Based on the authoritative workspace Master Context and task specification, please proceed with the following guidance:\n{}\nApply these conventions directly and finish task '{}' without pausing again.",
                grounded.iter().map(|s| format!("- {s}")).collect::<Vec<_>>().join("\n"),
                current_task.title
            );
            return DialogueTriageDecision {
                action: DialogueTriageAction::AnswerInSameWindow,
                rationale: format!(
                    "Answered {} model question(s) in the same window using {} grounded Master Context/task reference(s).",
                    signals.detected_questions.len(),
                    grounded.len()
                ),
                detected_questions: signals.detected_questions.clone(),
                supplemental_details: signals.supplemental_details.clone(),
                clarification_reply: Some(reply),
                incremental_notes: Vec::new(),
                target_next_task_id: None,
                adjusted_next_description: None,
                escalation_reason: None,
                evaluated_by: "deterministic_triage".to_string(),
            };
        }

        // No grounding available -> safely escalate to human director.
        let reason = format!(
            "Model asked {} question(s) not directly answered by pinned Master Context or parent task specifications.",
            signals.detected_questions.len().max(1)
        );
        return DialogueTriageDecision {
            action: DialogueTriageAction::EscalateToHuman,
            rationale: reason.clone(),
            detected_questions: signals.detected_questions.clone(),
            supplemental_details: signals.supplemental_details.clone(),
            clarification_reply: None,
            incremental_notes: Vec::new(),
            target_next_task_id: None,
            adjusted_next_description: None,
            escalation_reason: Some(reason),
            evaluated_by: "deterministic_triage".to_string(),
        };
    }

    // 2. No blocking questions — check supplemental details for next-task adjustment vs incremental context.
    if !signals.supplemental_details.is_empty() {
        let details_joined = signals.supplemental_details.join("\n");
        if let Some(nt) = next_task
            && indicates_next_task_adjustment(&details_joined, Some(nt))
        {
            let adjusted = build_adjusted_description(nt, current_task, &signals.supplemental_details);
            return DialogueTriageDecision {
                action: DialogueTriageAction::AdjustNextTaskContent,
                rationale: format!(
                    "Supplemental findings from '{}' indicate next task '{}' requires description/scope adjustment.",
                    current_task.title, nt.title
                ),
                detected_questions: Vec::new(),
                supplemental_details: signals.supplemental_details.clone(),
                clarification_reply: None,
                incremental_notes: signals.supplemental_details.clone(),
                target_next_task_id: Some(nt.id.clone()),
                adjusted_next_description: Some(adjusted),
                escalation_reason: None,
                evaluated_by: "deterministic_triage".to_string(),
            };
        }

        return DialogueTriageDecision {
            action: DialogueTriageAction::AppendIncrementalContext,
            rationale: format!(
                "Captured {} supplemental detail(s) from '{}' to inject incrementally into upcoming turns.",
                signals.supplemental_details.len(),
                current_task.title
            ),
            detected_questions: Vec::new(),
            supplemental_details: signals.supplemental_details.clone(),
            clarification_reply: None,
            incremental_notes: signals.supplemental_details.clone(),
            target_next_task_id: next_task.map(|nt| nt.id.clone()),
            adjusted_next_description: None,
            escalation_reason: None,
            evaluated_by: "deterministic_triage".to_string(),
        };
    }

    DialogueTriageDecision::proceed_as_is(
        "No actionable dialogue follow-up required.",
        "deterministic_triage",
    )
}

/// Parses a structured JSON [`DialogueTriageDecision`] from a live model's output while enforcing
/// hard invariants (`MAX_CLARIFICATION_ROUNDS`, non-empty reply, target next task availability).
pub fn parse_dialogue_triage_from_output(
    raw_output: &str,
    signals: &DialogueSignalExtraction,
    current_task: &TaskNode,
    next_task: Option<&TaskNode>,
    prior_clarification_rounds: usize,
    evaluated_by: &str,
) -> Option<DialogueTriageDecision> {
    let json_slice = extract_json_object_str(raw_output)?;
    let val = serde_json::from_str::<Value>(json_slice).ok()?;
    let action_str = val.get("action").and_then(Value::as_str)?.trim().to_ascii_lowercase();
    let mut action = match action_str.as_str() {
        "proceed_as_is" | "proceed" => DialogueTriageAction::ProceedAsIs,
        "answer_in_same_window" | "answer" | "clarify" => DialogueTriageAction::AnswerInSameWindow,
        "append_incremental_context" | "append_context" => DialogueTriageAction::AppendIncrementalContext,
        "adjust_next_task_content" | "adjust_next_task" => DialogueTriageAction::AdjustNextTaskContent,
        "escalate_to_human" | "escalate" => DialogueTriageAction::EscalateToHuman,
        _ => return None,
    };

    let rationale = val
        .get("rationale")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Model dialogue triage decision")
        .to_string();
    let clarification_reply = val
        .get("clarification_reply")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let mut incremental_notes: Vec<String> = val
        .get("incremental_notes")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| truncate_chars(s, MAX_SIGNAL_CHARS))
                .take(MAX_EXTRACTED_SIGNALS)
                .collect()
        })
        .unwrap_or_default();
    let mut adjusted_next_description = val
        .get("adjusted_next_description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let mut escalation_reason = val
        .get("escalation_reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    // Enforce safety invariants regardless of raw model suggestion.
    if action == DialogueTriageAction::AnswerInSameWindow {
        if prior_clarification_rounds >= MAX_CLARIFICATION_ROUNDS {
            action = DialogueTriageAction::EscalateToHuman;
            escalation_reason = Some(format!(
                "Clarification round limit ({MAX_CLARIFICATION_ROUNDS}) reached for task '{}'; escalating to human.",
                current_task.title
            ));
        } else if clarification_reply.is_none() {
            action = DialogueTriageAction::EscalateToHuman;
            escalation_reason.get_or_insert_with(|| {
                "Triage recommended same-window clarification without providing a reply; escalating to human."
                    .to_string()
            });
        }
    }

    let mut target_next_task_id = val
        .get("target_next_task_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| next_task.map(|nt| nt.id.clone()));

    if action == DialogueTriageAction::AdjustNextTaskContent {
        if let Some(nt) = next_task {
            target_next_task_id = Some(nt.id.clone());
            if adjusted_next_description.is_none() {
                let notes = if incremental_notes.is_empty() {
                    &signals.supplemental_details
                } else {
                    &incremental_notes
                };
                if !notes.is_empty() {
                    adjusted_next_description = Some(build_adjusted_description(nt, current_task, notes));
                }
            }
        } else {
            action = if incremental_notes.is_empty() && signals.supplemental_details.is_empty() {
                DialogueTriageAction::ProceedAsIs
            } else {
                DialogueTriageAction::AppendIncrementalContext
            };
        }
    }

    if action == DialogueTriageAction::AppendIncrementalContext && incremental_notes.is_empty() {
        incremental_notes = signals.supplemental_details.clone();
    }
    if action == DialogueTriageAction::EscalateToHuman && escalation_reason.is_none() {
        escalation_reason = Some(rationale.clone());
    }

    Some(DialogueTriageDecision {
        action,
        rationale,
        detected_questions: signals.detected_questions.clone(),
        supplemental_details: signals.supplemental_details.clone(),
        clarification_reply,
        incremental_notes,
        target_next_task_id,
        adjusted_next_description,
        escalation_reason,
        evaluated_by: evaluated_by.to_string(),
    })
}

/// Evaluates a completed live step's output for clarification questions and supplemental details,
/// combining fast-path skipping, optional lightweight model triage (without opening extra
/// Antigravity conversation windows), and deterministic fallback.
#[allow(clippy::too_many_arguments)]
pub(super) async fn evaluate_step_dialogue_triage(
    state: &AppState,
    workspace_id: &str,
    workspace_root: &Path,
    run_id: &str,
    compiled_plan: &CompiledPlan,
    current_task: &TaskNode,
    outcome: &lokiro_runtime::ExecutionOutcome,
    diff_summary: Option<&str>,
    binding: &ResolvedLiveBinding,
    prior_clarification_rounds: usize,
) -> (DialogueTriageDecision, Option<TaskNode>) {
    let signals = extract_dialogue_signals(outcome, diff_summary);
    if !signals.has_signals() {
        return (
            DialogueTriageDecision::proceed_as_is(
                "Clean step delivery with no questions or supplemental context signals.",
                "fast_path_clean",
            ),
            None,
        );
    }

    let docs = state.store.list_context_docs(workspace_id).await.unwrap_or_default();
    let pinned_docs: Vec<MasterContextDoc> = docs.into_iter().filter(|d| d.pinned).collect();
    let parent_task = if let Some(ref pid) = current_task.parent_task_id {
        state.store.get_task(pid).await.ok()
    } else {
        None
    };
    let next_task = find_next_queued_task(state, workspace_id, run_id, compiled_plan, &current_task.id).await;

    // Hard circuit breaker before any LLM call when clarification rounds are already exhausted.
    let has_questions = signals.waiting_for_user || !signals.detected_questions.is_empty();
    if has_questions && prior_clarification_rounds >= MAX_CLARIFICATION_ROUNDS {
        let decision = evaluate_dialogue_triage_deterministic(
            &signals,
            &pinned_docs,
            parent_task.as_ref(),
            current_task,
            next_task.as_ref(),
            prior_clarification_rounds,
        );
        return (decision, next_task);
    }

    let explicit_mode = current_task
        .metadata
        .get("dialogue_triage_mode")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let allow_ag_model_triage = current_task
        .metadata
        .get("dialogue_triage_allow_model")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    // Never open a second Antigravity conversation window just to run triage unless explicitly opted in.
    let should_try_model = !explicit_mode.eq_ignore_ascii_case("deterministic")
        && binding.provider != AgentProvider::Mock
        && (binding.transport != AgentTransport::AntigravityConversation || allow_ag_model_triage);

    if should_try_model
        && let Some(model_decision) = try_evaluate_dialogue_triage_with_model(
            state,
            workspace_id,
            workspace_root,
            run_id,
            &signals,
            &pinned_docs,
            parent_task.as_ref(),
            current_task,
            next_task.as_ref(),
            prior_clarification_rounds,
            binding,
        )
        .await
    {
        return (model_decision, next_task);
    }

    let deterministic = evaluate_dialogue_triage_deterministic(
        &signals,
        &pinned_docs,
        parent_task.as_ref(),
        current_task,
        next_task.as_ref(),
        prior_clarification_rounds,
    );
    (deterministic, next_task)
}

#[allow(clippy::too_many_arguments)]
async fn try_evaluate_dialogue_triage_with_model(
    state: &AppState,
    workspace_id: &str,
    workspace_root: &Path,
    run_id: &str,
    signals: &DialogueSignalExtraction,
    pinned_docs: &[MasterContextDoc],
    parent_task: Option<&TaskNode>,
    current_task: &TaskNode,
    next_task: Option<&TaskNode>,
    prior_clarification_rounds: usize,
    binding: &ResolvedLiveBinding,
) -> Option<DialogueTriageDecision> {
    let now = Utc::now();
    let synthetic_id = format!("triage-{}", short_id(&current_task.id));
    let mut synthetic_meta = json!({
        "runtime_hint": binding.transport.as_str(),
        "shared_conversation": false,
    });
    if let Some(cp_id) = current_task
        .metadata
        .get("connector_profile_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        && let Some(obj) = synthetic_meta.as_object_mut()
    {
        obj.insert("connector_profile_id".to_string(), json!(cp_id));
    }
    let synthetic_task = TaskNode {
        id: synthetic_id.clone(),
        workspace_id: workspace_id.to_string(),
        title: format!("Dialogue triage for {}", compact_readable_title(&current_task.title, 32)),
        description: String::new(),
        status: TaskStatus::Ready,
        priority: 0,
        isolation_mode: IsolationMode::ReadOnly,
        approval_policy: ApprovalPolicy::None,
        discovery_policy: Default::default(),
        write_scope: Vec::new(),
        read_scope: Vec::new(),
        context_doc_ids: Vec::new(),
        assigned_agent_id: None,
        preferred_provider: Some(binding.provider),
        created_by_type: TaskAuthorType::Human,
        created_by_id: "dialogue_triage".to_string(),
        parent_task_id: None,
        kanban_column: "ready".to_string(),
        position_x: 0.0,
        position_y: 0.0,
        version: 1,
        metadata: synthetic_meta,
        created_at: now,
        updated_at: now,
    };

    let triage_override = OrchestratorModelOverride {
        provider: Some(binding.provider),
        model: binding.model.clone(),
        effort: Some(ReasoningEffort::Minimal),
    };
    let triage_binding =
        resolve_live_binding(state, workspace_id, workspace_root, &synthetic_task, Some(&triage_override))
            .await;
    let adapter = triage_binding.adapter?;

    let pinned_excerpt = if pinned_docs.is_empty() {
        "(none)".to_string()
    } else {
        pinned_docs
            .iter()
            .take(4)
            .map(|d| format!("- {} ({}): {}", d.title, d.slug, truncate_chars(&d.content, 600)))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let parent_excerpt = parent_task
        .map(|p| format!("{} — {}", p.title, truncate_chars(&p.description, 400)))
        .unwrap_or_else(|| "(none)".to_string());
    let next_excerpt = next_task
        .map(|nt| {
            format!(
                "id=`{}` title=`{}` description={}",
                nt.id,
                nt.title,
                truncate_chars(&nt.description, 500)
            )
        })
        .unwrap_or_else(|| "(none)".to_string());

    let system_prompt = format!(
        "You are evaluating a Lokiro single-window agent turn to decide how to handle model questions or supplemental findings.\n\
         Do NOT modify repository files or execute tools.\n\
         Choose exactly ONE action:\n\
         - `proceed_as_is`: work is complete with no questions or important follow-up context.\n\
         - `answer_in_same_window`: model asked question(s) directly answerable from Master Context / parent goal / task spec (allowed only when prior_clarification_rounds < {MAX_CLARIFICATION_ROUNDS}).\n\
         - `append_incremental_context`: model surfaced key decisions/constraints/details that should be injected incrementally into upcoming turns.\n\
         - `adjust_next_task_content`: model findings require adjusting the next queued task's description/scope.\n\
         - `escalate_to_human`: model asked a business/policy decision or unanswerable question requiring human input.\n\n\
         Return STRICT JSON ONLY:\n\
         {{\"action\": \"...\", \"rationale\": \"...\", \"clarification_reply\": \"optional\", \"incremental_notes\": [\"...\"], \"adjusted_next_description\": \"optional\", \"escalation_reason\": \"optional\"}}"
    );

    let prompt = format!(
        "## Pinned Master Context\n{pinned_excerpt}\n\n\
         ## Parent Goal\n{parent_excerpt}\n\n\
         ## Current Task\nTitle: {}\nDescription: {}\nPrior Clarification Rounds: {prior_clarification_rounds} / {MAX_CLARIFICATION_ROUNDS}\n\n\
         ## Next Queued Task\n{next_excerpt}\n\n\
         ## Extracted Signals\nwaiting_for_user: {}\nDetected Questions: {:?}\nSupplemental Details: {:?}\n\n\
         ## Agent Turn Output\n{}",
        current_task.title,
        truncate_chars(&current_task.description, 500),
        signals.waiting_for_user,
        signals.detected_questions,
        signals.supplemental_details,
        truncate_chars(&signals.combined_text, 1_800),
    );

    let mut meta = json!({ "dialogue_triage": true });
    let resolved_ws_root =
        enrich_workspace_exec_metadata(state, &mut meta, workspace_id, workspace_root).await;
    let (events_tx, _events_rx) = mpsc::channel(16);
    let ctx = ExecutionContext {
        workspace_id: workspace_id.to_string(),
        run_id: Some(run_id.to_string()),
        step_id: synthetic_id.clone(),
        agent_id: "dialogue-triage".to_string(),
        task: synthetic_task,
        workspace_root: resolved_ws_root.clone(),
        working_dir: resolved_ws_root,
        mcp_server_url: None,
        prompt: prompt.clone(),
        system_prompt: Some(system_prompt.clone()),
        session_continuation: None,
        cache_key: Some(format!("lokiro:{}:dialogue-triage", short_id(workspace_id))),
        conversation_history: Vec::new(),
        model: triage_binding.telemetry.adapter_model.clone(),
        effort: triage_binding.effort,
        approval_handler: None,
        metadata: meta,
    };

    let outcome = adapter.execute(ctx, events_tx).await.ok()?;
    let prompt_for_usage = format!("{system_prompt}\n\n{prompt}");
    let eff_model = outcome
        .raw_output
        .as_ref()
        .and_then(|v| lokiro_core::read_first_nonempty_json_str(v, &["effective_model", "resolved_model", "model"]))
        .or_else(|| triage_binding.model.clone())
        .unwrap_or_else(|| triage_binding.provider.as_str().to_string());
    record_step_usage(
        state,
        workspace_id,
        Some(run_id),
        Some(&current_task.id),
        Some(&synthetic_id),
        Some("dialogue-triage"),
        triage_binding.provider,
        triage_binding.transport,
        Some(&eff_model),
        "dialogue_triage",
        &prompt_for_usage,
        &outcome,
    )
    .await;

    let assistant_text = outcome
        .raw_output
        .as_ref()
        .and_then(|v| read_nonempty_json_str(v, "assistant_text"));
    let raw_text = assistant_text.as_deref().unwrap_or(&outcome.summary);
    let evaluator_label = format!("model:{}:{}", triage_binding.provider.as_str(), eff_model);

    parse_dialogue_triage_from_output(
        raw_text,
        signals,
        current_task,
        next_task,
        prior_clarification_rounds,
        &evaluator_label,
    )
}

// =============================================================================
// Triage Action Persistence & Audit Event Helpers
// =============================================================================

/// Records a same-window clarification reply on session state, task metadata, and audit stream.
#[allow(clippy::too_many_arguments)]
pub(super) async fn record_clarification_reply(
    state: &AppState,
    workspace_id: &str,
    run_id: &str,
    task_id: &str,
    agent_id: &str,
    round: usize,
    conversation_id: Option<&str>,
    decision: &DialogueTriageDecision,
    reply_text: &str,
    session_opt: &mut Option<SharedConversationSession>,
    exec_mode: ExecutionMode,
) {
    if let Some(sess) = session_opt.as_mut() {
        sess.clarification_rounds_by_task
            .insert(task_id.to_string(), round as u32);
        if exec_mode.is_sequential_single_window() {
            save_single_window_session(&state.store, workspace_id, run_id, sess).await;
        }
        let task_key = format!("task:{task_id}");
        save_workspace_shared_session(&state.store, workspace_id, Some(run_id), &task_key, sess).await;
    }

    if let Ok(task) = state.store.get_task(task_id).await {
        let mut map = match task.metadata {
            Value::Object(m) => m,
            _ => serde_json::Map::new(),
        };
        map.insert("dialogue_clarification_rounds".to_string(), json!(round));
        let mut history = map
            .get("dialogue_clarification_history")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        history.push(json!({
            "round": round,
            "questions": decision.detected_questions,
            "reply": reply_text,
            "rationale": decision.rationale,
            "conversation_id": conversation_id,
            "evaluated_by": decision.evaluated_by,
            "replied_at": Utc::now().to_rfc3339(),
        }));
        map.insert("dialogue_clarification_history".to_string(), Value::Array(history));
        let _ = state
            .store
            .update_task(
                task_id,
                TaskUpdatePatch {
                    metadata: Some(Value::Object(map)),
                    expected_version: Some(task.version),
                    ..Default::default()
                },
            )
            .await;
    }

    let _ = state
        .store
        .append_audit_event(
            workspace_id,
            Some(run_id),
            Some(task_id),
            Some(agent_id),
            "dialogue.clarification_replied",
            "system:dialogue_triage",
            json!({
                "task_id": task_id,
                "round": round,
                "max_clarification_rounds": MAX_CLARIFICATION_ROUNDS,
                "conversation_id": conversation_id,
                "questions": decision.detected_questions,
                "reply": reply_text,
                "rationale": decision.rationale,
                "evaluated_by": decision.evaluated_by,
            }),
        )
        .await;
}

/// Persists incremental dialogue notes onto `SharedConversationSession` and the next task's
/// `metadata["incremental_dialogue_notes"]`, emitting `dialogue.context_appended`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn apply_incremental_context_notes(
    state: &AppState,
    workspace_id: &str,
    run_id: &str,
    source_task: &TaskNode,
    next_task: Option<&TaskNode>,
    agent_id: &str,
    conversation_id: Option<&str>,
    decision: &DialogueTriageDecision,
    session_opt: &mut Option<SharedConversationSession>,
    exec_mode: ExecutionMode,
) {
    let raw_notes = if decision.incremental_notes.is_empty() {
        &decision.supplemental_details
    } else {
        &decision.incremental_notes
    };
    if raw_notes.is_empty() {
        return;
    }

    let now_str = Utc::now().to_rfc3339();
    let new_notes: Vec<IncrementalDialogueNote> = raw_notes
        .iter()
        .map(|text| IncrementalDialogueNote {
            id: Uuid::new_v4().to_string(),
            source_task_id: source_task.id.clone(),
            source_task_title: source_task.title.clone(),
            note: truncate_chars(text, MAX_SIGNAL_CHARS),
            created_at: now_str.clone(),
        })
        .collect();

    if let Some(sess) = session_opt.as_mut() {
        for note in &new_notes {
            if !sess
                .pending_incremental_notes
                .iter()
                .any(|existing| existing.note.eq_ignore_ascii_case(&note.note))
            {
                sess.pending_incremental_notes.push(note.clone());
            }
        }
        if sess.pending_incremental_notes.len() > MAX_PENDING_INCREMENTAL_NOTES {
            let drain_count = sess.pending_incremental_notes.len() - MAX_PENDING_INCREMENTAL_NOTES;
            sess.pending_incremental_notes.drain(0..drain_count);
        }
        if exec_mode.is_sequential_single_window() {
            save_single_window_session(&state.store, workspace_id, run_id, sess).await;
        }
    }

    if let Some(nt) = next_task
        && let Ok(fresh_next) = state.store.get_task(&nt.id).await
    {
        let mut map = match fresh_next.metadata {
            Value::Object(m) => m,
            _ => serde_json::Map::new(),
        };
        let mut arr = map
            .get("incremental_dialogue_notes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for note in &new_notes {
            arr.push(serde_json::to_value(note).unwrap_or_else(|_| json!(note.note)));
        }
        map.insert("incremental_dialogue_notes".to_string(), Value::Array(arr));
        let _ = state
            .store
            .update_task(
                &fresh_next.id,
                TaskUpdatePatch {
                    metadata: Some(Value::Object(map)),
                    expected_version: Some(fresh_next.version),
                    ..Default::default()
                },
            )
            .await;
    }

    let _ = state
        .store
        .append_audit_event(
            workspace_id,
            Some(run_id),
            Some(&source_task.id),
            Some(agent_id),
            "dialogue.context_appended",
            "system:dialogue_triage",
            json!({
                "source_task_id": source_task.id,
                "source_task_title": source_task.title,
                "target_next_task_id": next_task.map(|t| t.id.as_str()),
                "conversation_id": conversation_id,
                "notes": new_notes,
                "rationale": decision.rationale,
                "evaluated_by": decision.evaluated_by,
            }),
        )
        .await;
}

/// Updates the next queued task's `description`, preserving `metadata["original_description"]`
/// before the first edit and appending an entry to `metadata["dialogue_adjustments"]`, then
/// emits `dialogue.task_adjusted`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn apply_next_task_content_adjustment(
    state: &AppState,
    workspace_id: &str,
    run_id: &str,
    source_task: &TaskNode,
    next_task: Option<&TaskNode>,
    agent_id: &str,
    conversation_id: Option<&str>,
    decision: &DialogueTriageDecision,
    session_opt: &mut Option<SharedConversationSession>,
    exec_mode: ExecutionMode,
) {
    let target_id = decision
        .target_next_task_id
        .as_deref()
        .or_else(|| next_task.map(|nt| nt.id.as_str()));
    let Some(tid) = target_id else {
        apply_incremental_context_notes(
            state,
            workspace_id,
            run_id,
            source_task,
            next_task,
            agent_id,
            conversation_id,
            decision,
            session_opt,
            exec_mode,
        )
        .await;
        return;
    };

    let Ok(fresh_target) = state.store.get_task(tid).await else {
        return;
    };
    let next_desc = decision
        .adjusted_next_description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| {
            let notes = if decision.incremental_notes.is_empty() {
                &decision.supplemental_details
            } else {
                &decision.incremental_notes
            };
            build_adjusted_description(&fresh_target, source_task, notes)
        });

    let now_str = Utc::now().to_rfc3339();
    let mut map = match fresh_target.metadata.clone() {
        Value::Object(m) => m,
        _ => serde_json::Map::new(),
    };
    let original_description = map
        .entry("original_description".to_string())
        .or_insert_with(|| json!(fresh_target.description))
        .as_str()
        .unwrap_or(&fresh_target.description)
        .to_string();

    let mut adjustments = map
        .get("dialogue_adjustments")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let adjustment_entry = json!({
        "source_task_id": source_task.id,
        "source_task_title": source_task.title,
        "previous_description": fresh_target.description,
        "adjusted_description": next_desc,
        "rationale": decision.rationale,
        "detected_questions": decision.detected_questions,
        "supplemental_details": decision.supplemental_details,
        "conversation_id": conversation_id,
        "evaluated_by": decision.evaluated_by,
        "adjusted_at": now_str,
    });
    adjustments.push(adjustment_entry.clone());
    map.insert("dialogue_adjustments".to_string(), Value::Array(adjustments));

    // Also attach incremental notes onto both the target task and single-window session.
    let extra_notes = if decision.incremental_notes.is_empty() {
        &decision.supplemental_details
    } else {
        &decision.incremental_notes
    };
    if !extra_notes.is_empty() {
        let mut inc_arr = map
            .get("incremental_dialogue_notes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for raw_note in extra_notes {
            let note_obj = IncrementalDialogueNote {
                id: Uuid::new_v4().to_string(),
                source_task_id: source_task.id.clone(),
                source_task_title: source_task.title.clone(),
                note: truncate_chars(raw_note, MAX_SIGNAL_CHARS),
                created_at: now_str.clone(),
            };
            inc_arr.push(serde_json::to_value(&note_obj).unwrap_or_else(|_| json!(note_obj.note)));
            if let Some(sess) = session_opt.as_mut()
                && !sess
                    .pending_incremental_notes
                    .iter()
                    .any(|e| e.note.eq_ignore_ascii_case(&note_obj.note))
            {
                sess.pending_incremental_notes.push(note_obj);
            }
        }
        map.insert("incremental_dialogue_notes".to_string(), Value::Array(inc_arr));
        if let Some(sess) = session_opt.as_mut()
            && exec_mode.is_sequential_single_window()
        {
            save_single_window_session(&state.store, workspace_id, run_id, sess).await;
        }
    }

    let _ = state
        .store
        .update_task(
            &fresh_target.id,
            TaskUpdatePatch {
                description: Some(next_desc.clone()),
                metadata: Some(Value::Object(map)),
                expected_version: Some(fresh_target.version),
                ..Default::default()
            },
        )
        .await;

    let _ = state
        .store
        .append_audit_event(
            workspace_id,
            Some(run_id),
            Some(&fresh_target.id),
            Some(agent_id),
            "dialogue.task_adjusted",
            "system:dialogue_triage",
            json!({
                "source_task_id": source_task.id,
                "source_task_title": source_task.title,
                "target_task_id": fresh_target.id,
                "target_task_title": fresh_target.title,
                "original_description": original_description,
                "previous_description": fresh_target.description,
                "adjusted_description": next_desc,
                "rationale": decision.rationale,
                "conversation_id": conversation_id,
                "evaluated_by": decision.evaluated_by,
            }),
        )
        .await;
}

/// Escalates an unresolved model question to the Human Director, pausing the sequential queue
/// and creating a structured HITL [`ApprovalRequest`] that seamlessly resumes in the same
/// conversation window when the human answers via `continue_with_supplement`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn escalate_step_dialogue_to_human(
    state: &AppState,
    workspace_id: &str,
    run_id: &str,
    task: &TaskNode,
    agent_id: &str,
    conversation_id: Option<&str>,
    clarification_rounds: usize,
    outcome_summary: &str,
    decision: &DialogueTriageDecision,
    worktree_pair: Option<(WorktreeInfo, String)>,
) -> LokiroResult<ApprovalRequest> {
    // 1. Preserve any worktree edits as a checkpoint so resume via `continue_with_supplement` continues cleanly.
    if let Some((wt_info, target_branch)) = worktree_pair {
        let pending = PendingWorktreeMerge {
            worktree: wt_info,
            target_branch,
            run_id: run_id.to_string(),
            task_id: task.id.clone(),
        };
        let _ = checkpoint_or_cleanup_worktree(state, &pending, &task.title, "dialogue_escalated").await;
    }

    let reason = decision
        .escalation_reason
        .as_deref()
        .unwrap_or(&decision.rationale);
    let questions_block = if decision.detected_questions.is_empty() {
        format!("- {}", truncate_chars(outcome_summary, 300))
    } else {
        decision
            .detected_questions
            .iter()
            .map(|q| format!("- {q}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let description = format!(
        "Model requested clarification while executing '{}' (rounds attempted: {clarification_rounds}/{MAX_CLARIFICATION_ROUNDS}).\n\
         Reason: {reason}\n\n\
         Questions:\n{questions_block}\n\n\
         Reply via `continue` / `continue_with_supplement` to inject your answer into the same conversation window and continue.",
        task.title
    );

    // 2. Create the structured HITL ApprovalRequest FIRST so `run_has_pending_dialogue_escalation`
    //    is already true before leases release or run status transitions.
    let approval_id = Uuid::new_v4().to_string();
    let approval_req = ApprovalRequest {
        id: approval_id.clone(),
        workspace_id: workspace_id.to_string(),
        run_id: Some(run_id.to_string()),
        task_id: Some(task.id.clone()),
        agent_id: Some(agent_id.to_string()),
        kind: ApprovalKind::TaskCompletion,
        title: format!("Dialogue Clarification Required: '{}'", compact_readable_title(&task.title, 36)),
        description: description.clone(),
        payload: json!({
            "dialogue_escalation": true,
            "questions": decision.detected_questions,
            "supplemental_details": decision.supplemental_details,
            "escalation_reason": reason,
            "conversation_id": conversation_id,
            "clarification_rounds": clarification_rounds,
            "max_clarification_rounds": MAX_CLARIFICATION_ROUNDS,
            "handoff_summary": outcome_summary,
            "evaluated_by": decision.evaluated_by,
        }),
        status: ApprovalStatus::Pending,
        decided_by: None,
        decision_note: None,
        created_at: Utc::now(),
        decided_at: None,
    };
    state.mark_turbo_approval_escalated(&approval_id).await;
    let created_approval = state.store.create_approval(approval_req).await?;

    // 3. Release SQLite file leases & agent assignment, then park task in `in_review` and run in `waiting_approval`.
    let _ = state
        .store
        .release_or_fail_task(
            workspace_id,
            Some(run_id),
            &task.id,
            agent_id,
            false,
            "paused awaiting human dialogue clarification",
        )
        .await;
    let _ = state.lease_mgr.release_for_task(&task.id);
    state.reconcile_workspace_leases(workspace_id).await;

    if let Ok(fresh_task) = state.store.get_task(&task.id).await {
        let mut map = match fresh_task.metadata {
            Value::Object(m) => m,
            _ => serde_json::Map::new(),
        };
        map.insert(
            "dialogue_escalation".to_string(),
            json!({
                "approval_id": created_approval.id,
                "questions": decision.detected_questions,
                "reason": reason,
                "conversation_id": conversation_id,
                "clarification_rounds": clarification_rounds,
                "escalated_at": Utc::now().to_rfc3339(),
            }),
        );
        let _ = state
            .store
            .update_task(
                &task.id,
                TaskUpdatePatch {
                    status: Some(TaskStatus::InReview),
                    kanban_column: Some("in_review".to_string()),
                    metadata: Some(Value::Object(map)),
                    expected_version: Some(fresh_task.version),
                    ..Default::default()
                },
            )
            .await;
    }

    let _ = state
        .store
        .update_run_status(run_id, lokiro_core::RunStatus::WaitingApproval, "system:dialogue_triage")
        .await;

    // 4. Emit `dialogue.escalated` audit event (streamed live to WebSocket clients).
    let _ = state
        .store
        .append_audit_event(
            workspace_id,
            Some(run_id),
            Some(&task.id),
            Some(agent_id),
            "dialogue.escalated",
            "system:dialogue_triage",
            json!({
                "approval_id": created_approval.id,
                "task_id": task.id,
                "task_title": task.title,
                "conversation_id": conversation_id,
                "questions": decision.detected_questions,
                "reason": reason,
                "clarification_rounds": clarification_rounds,
                "max_clarification_rounds": MAX_CLARIFICATION_ROUNDS,
                "evaluated_by": decision.evaluated_by,
            }),
        )
        .await;

    Ok(created_approval)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_outcome(summary: &str, raw_output: Option<Value>) -> lokiro_runtime::ExecutionOutcome {
        lokiro_runtime::ExecutionOutcome {
            step_id: "step-1".to_string(),
            summary: summary.to_string(),
            changed_files: Vec::new(),
            raw_output,
            usage: None,
            completed_at: Utc::now(),
        }
    }

    fn mk_task(id: &str, title: &str, desc: &str) -> TaskNode {
        let now = Utc::now();
        TaskNode {
            id: id.to_string(),
            workspace_id: "ws-triage".to_string(),
            title: title.to_string(),
            description: desc.to_string(),
            status: TaskStatus::Ready,
            priority: 40,
            isolation_mode: IsolationMode::GitWorktree,
            approval_policy: ApprovalPolicy::OnComplete,
            discovery_policy: Default::default(),
            write_scope: vec!["crates/lokiro-server/src/**".to_string()],
            read_scope: Vec::new(),
            context_doc_ids: Vec::new(),
            assigned_agent_id: None,
            preferred_provider: None,
            created_by_type: TaskAuthorType::Agent,
            created_by_id: "planner".to_string(),
            parent_task_id: None,
            kanban_column: "ready".to_string(),
            position_x: 0.0,
            position_y: 0.0,
            version: 1,
            metadata: json!({}),
            created_at: now,
            updated_at: now,
        }
    }

    fn mk_pinned_doc(slug: &str, content: &str) -> MasterContextDoc {
        let now = Utc::now();
        MasterContextDoc {
            id: format!("doc-{slug}"),
            workspace_id: "ws-triage".to_string(),
            slug: slug.to_string(),
            title: slug.to_string(),
            content: content.to_string(),
            version: 1,
            pinned: true,
            tags: Vec::new(),
            updated_by: "human_director".to_string(),
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn clean_output_with_code_and_urls_does_not_false_trigger_questions() {
        let outcome = mk_outcome(
            "Completed implementation cleanly.\nChecked endpoint http://127.0.0.1:7420/api/v1/approvals?status=pending and verified `task_id?` works.\n```rust\nlet x = foo()?;\n```",
            None,
        );
        let signals = extract_dialogue_signals(&outcome, None);
        assert!(!signals.has_signals(), "clean output must not trigger signals: {signals:?}");
    }

    #[test]
    fn grounded_question_answers_in_same_window_and_circuit_breaks_at_max_rounds() {
        let outcome = mk_outcome(
            "Before proceeding, should we serialize execution_mode using snake_case JSON?",
            Some(json!({ "waiting_for_user": true })),
        );
        let signals = extract_dialogue_signals(&outcome, None);
        assert!(signals.waiting_for_user);
        assert_eq!(signals.detected_questions.len(), 1);

        let doc = mk_pinned_doc(
            "api-conventions",
            "All REST enum fields including execution_mode MUST serialize in snake_case JSON.",
        );
        let task = mk_task("t-1", "Add execution mode", "Expose execution_mode on REST API.");

        let d0 = evaluate_dialogue_triage_deterministic(&signals, std::slice::from_ref(&doc), None, &task, None, 0);
        assert_eq!(d0.action, DialogueTriageAction::AnswerInSameWindow);
        assert!(
            d0.clarification_reply
                .as_deref()
                .unwrap_or("")
                .contains("snake_case")
        );

        let d_limit = evaluate_dialogue_triage_deterministic(
            &signals,
            &[doc],
            None,
            &task,
            None,
            MAX_CLARIFICATION_ROUNDS,
        );
        assert_eq!(d_limit.action, DialogueTriageAction::EscalateToHuman);
    }

    #[test]
    fn business_policy_question_escalates_immediately() {
        let outcome = mk_outcome(
            "请确认生产库迁移方案以及计费定价策略是否需要人工拍板？",
            Some(json!({ "waiting_for_user": true })),
        );
        let signals = extract_dialogue_signals(&outcome, None);
        let doc = mk_pinned_doc("arch", "Standard Rust architecture notes.");
        let task = mk_task("t-2", "Billing migration", "Migrate schema.");

        let decision = evaluate_dialogue_triage_deterministic(&signals, &[doc], None, &task, None, 0);
        assert_eq!(decision.action, DialogueTriageAction::EscalateToHuman);
    }

    #[test]
    fn supplemental_details_choose_append_or_adjust_next_task() {
        let cur = mk_task("t-a", "Backend API", "Build REST endpoint.");
        let next = mk_task("t-b", "Frontend UI", "Wire REST endpoint into UI panel.");

        let append_outcome = mk_outcome(
            "Implemented endpoint.\nNote: Server emits `dialogue.context_appended` on WebSocket stream.",
            None,
        );
        let sig_append = extract_dialogue_signals(&append_outcome, None);
        let dec_append =
            evaluate_dialogue_triage_deterministic(&sig_append, &[], None, &cur, Some(&next), 0);
        assert_eq!(dec_append.action, DialogueTriageAction::AppendIncrementalContext);
        assert!(!dec_append.incremental_notes.is_empty());

        let adjust_outcome = mk_outcome(
            "Implemented endpoint.\n补充说明：下一步任务需要调整接口路径为 PATCH /api/v1/runs/{run_id}/execution-mode。",
            None,
        );
        let sig_adjust = extract_dialogue_signals(&adjust_outcome, None);
        let dec_adjust =
            evaluate_dialogue_triage_deterministic(&sig_adjust, &[], None, &cur, Some(&next), 0);
        assert_eq!(dec_adjust.action, DialogueTriageAction::AdjustNextTaskContent);
        assert_eq!(dec_adjust.target_next_task_id.as_deref(), Some("t-b"));
        assert!(
            dec_adjust
                .adjusted_next_description
                .as_deref()
                .unwrap_or("")
                .contains("/execution-mode")
        );
    }
}
