//! Sequential single-window dialogue triage and incremental context DTOs for Lokiro.

use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::context::{estimate_tokens, truncate_to_token_budget};
use crate::model::{LokiroError, LokiroResult};

/// Maximum number of autonomous same-window clarification rounds before escalating to a human.
pub const MAX_CLARIFICATION_ROUNDS: u32 = 2;

/// `ExecutionContext.metadata` boolean key opting in to capturing waiting-for-user states
/// (`RUN_STATE_WAITING_FOR_USER` / `RUN_STATE_AWAITING_INPUT` / `RUN_STATE_INPUT_REQUIRED`)
/// as structured `ExecutionOutcome` payloads instead of failing the step.
pub const METADATA_CAPTURE_WAITING_FOR_USER: &str = "capture_waiting_for_user";

/// `TaskNode.metadata` / `ExecutionContext.metadata` key storing incremental dialogue notes.
pub const METADATA_INCREMENTAL_DIALOGUE_NOTES: &str = "incremental_dialogue_notes";

/// `TaskNode.metadata` / `ExecutionContext.metadata` key storing dialogue adjustment history.
pub const METADATA_DIALOGUE_ADJUSTMENTS: &str = "dialogue_adjustments";

/// `ExecutionContext.metadata` key communicating the previous task's working directory when
/// resuming a shared single-window conversation across different Git worktrees.
pub const METADATA_PREVIOUS_WORKING_DIR: &str = "previous_working_dir";

fn default_json_object() -> Value {
    Value::Object(Map::new())
}

/// Orchestrator decision produced after triaging a model turn's follow-up question or
/// supplemental details inside a sequential single-window run.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[serde(rename_all = "snake_case")]
pub enum DialogueTriageAction {
    /// Output is self-contained; continue to the next scheduled task without edits.
    #[default]
    ProceedAsIs,
    /// Answer the model's clarifying question directly inside the same conversation window.
    AnswerInSameWindow,
    /// Carry newly surfaced details forward as incremental context in the next dialogue turn.
    AppendIncrementalContext,
    /// Adjust the next task's title/description/scope prompt content before dispatching it.
    AdjustNextTaskContent,
    /// Pause and escalate the ambiguity or decision to the Human Director.
    EscalateToHuman,
}

impl DialogueTriageAction {
    /// Returns the canonical `snake_case` string representation of this action.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::ProceedAsIs => "proceed_as_is",
            Self::AnswerInSameWindow => "answer_in_same_window",
            Self::AppendIncrementalContext => "append_incremental_context",
            Self::AdjustNextTaskContent => "adjust_next_task_content",
            Self::EscalateToHuman => "escalate_to_human",
        }
    }
}

impl fmt::Display for DialogueTriageAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DialogueTriageAction {
    type Err = LokiroError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "proceed_as_is" => Ok(Self::ProceedAsIs),
            "answer_in_same_window" => Ok(Self::AnswerInSameWindow),
            "append_incremental_context" => Ok(Self::AppendIncrementalContext),
            "adjust_next_task_content" => Ok(Self::AdjustNextTaskContent),
            "escalate_to_human" => Ok(Self::EscalateToHuman),
            other => Err(LokiroError::Validation(format!(
                "invalid DialogueTriageAction value: '{other}'"
            ))),
        }
    }
}

/// Structured evaluation returned when deciding whether a model's follow-up question or
/// supplemental details should be answered in-window, folded into the next step's dialogue,
/// applied as a next-task adjustment, or escalated to a human.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct DialogueTriageDecision {
    #[serde(default)]
    pub action: DialogueTriageAction,
    #[serde(default)]
    pub has_follow_up_question: bool,
    #[serde(default)]
    pub has_supplemental_details: bool,
    #[serde(default)]
    pub rationale: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_question: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub same_window_reply: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incremental_context_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adjusted_next_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adjusted_next_description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escalation_reason: Option<String>,
    #[serde(default)]
    pub clarification_round: u32,
    #[serde(default = "default_json_object")]
    pub metadata: Value,
}

impl Default for DialogueTriageDecision {
    fn default() -> Self {
        Self {
            action: DialogueTriageAction::ProceedAsIs,
            has_follow_up_question: false,
            has_supplemental_details: false,
            rationale: String::new(),
            detected_question: None,
            same_window_reply: None,
            incremental_context_note: None,
            next_task_id: None,
            adjusted_next_title: None,
            adjusted_next_description: None,
            escalation_reason: None,
            clarification_round: 0,
            metadata: default_json_object(),
        }
    }
}

impl DialogueTriageDecision {
    /// Returns `true` when `clarification_round` has reached or exceeded [`MAX_CLARIFICATION_ROUNDS`].
    pub const fn exceeds_clarification_limit(&self) -> bool {
        self.clarification_round >= MAX_CLARIFICATION_ROUNDS
    }

    /// Returns the effective triage action after enforcing [`MAX_CLARIFICATION_ROUNDS`].
    pub const fn effective_action(&self) -> DialogueTriageAction {
        if matches!(self.action, DialogueTriageAction::AnswerInSameWindow)
            && self.clarification_round >= MAX_CLARIFICATION_ROUNDS
        {
            DialogueTriageAction::EscalateToHuman
        } else {
            self.action
        }
    }
}

/// An incremental context note carried forward into subsequent turns of a sequential
/// single-window conversation.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct IncrementalDialogueNote {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(default)]
    pub action: DialogueTriageAction,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub applied: bool,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_at: Option<DateTime<Utc>>,
}

/// Auditable record of a dialogue triage evaluation and its applied adjustment inside a run.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct DialogueAdjustmentRecord {
    pub id: String,
    pub workspace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub source_task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(default)]
    pub round: u32,
    #[serde(default)]
    pub action: DialogueTriageAction,
    pub decision: DialogueTriageDecision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adjusted_content: Option<String>,
    #[serde(default)]
    pub applied: bool,
    #[serde(default)]
    pub actor: String,
    pub created_at: DateTime<Utc>,
}

/// Renders incremental dialogue notes into a bounded markdown bullet list that fits within
/// `max_tokens`, prioritizing the most recent notes when truncation is necessary.
pub fn render_incremental_dialogue_notes(
    notes: &[IncrementalDialogueNote],
    max_tokens: usize,
) -> String {
    if notes.is_empty() || max_tokens == 0 {
        return String::new();
    }

    let formatted: Vec<String> = notes
        .iter()
        .filter_map(|note| {
            let content = note.content.trim();
            if content.is_empty() {
                return None;
            }
            let mut line = format!("- [{}] {}", note.action.as_str(), content);
            if let Some(rationale) = note.rationale.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                line.push_str(&format!(" (reason: {rationale})"));
            }
            Some(line)
        })
        .collect();

    if formatted.is_empty() {
        return String::new();
    }

    let mut remaining = max_tokens;
    let mut kept_rev: Vec<String> = Vec::with_capacity(formatted.len());
    for entry in formatted.iter().rev() {
        if remaining == 0 {
            break;
        }
        let tokens = estimate_tokens(entry);
        if tokens <= remaining {
            remaining = remaining.saturating_sub(tokens);
            kept_rev.push(entry.clone());
        } else if kept_rev.is_empty() {
            let truncated = truncate_to_token_budget(entry, remaining);
            if !truncated.trim().is_empty() {
                kept_rev.push(truncated);
            }
            break;
        } else {
            break;
        }
    }

    kept_rev.reverse();
    let joined = kept_rev.join("\n");
    if estimate_tokens(&joined) <= max_tokens {
        joined
    } else {
        truncate_to_token_budget(&joined, max_tokens)
    }
}

/// Validates that a [`DialogueTriageDecision`] is internally consistent when serialized or applied.
pub fn validate_dialogue_triage_decision(decision: &DialogueTriageDecision) -> LokiroResult<()> {
    if decision.clarification_round > MAX_CLARIFICATION_ROUNDS + 1 {
        return Err(LokiroError::Validation(format!(
            "clarification_round {} exceeds bounded safety ceiling",
            decision.clarification_round
        )));
    }
    Ok(())
}
