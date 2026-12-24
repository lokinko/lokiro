use chrono::Utc;
use serde_json::json;

use lokiro_core::{
    DialogueAdjustmentRecord, DialogueTriageAction, DialogueTriageDecision, ExecutionMode,
    IncrementalDialogueNote, IsolationMode, MAX_CLARIFICATION_ROUNDS, RunMode, WorkflowRun,
    Workspace, estimate_tokens, render_incremental_dialogue_notes,
    validate_dialogue_triage_decision,
};

#[test]
fn execution_mode_defaults_serialization_parsing_and_legacy_json_compat() {
    assert_eq!(ExecutionMode::default(), ExecutionMode::SequentialSingleWindow);
    assert!(ExecutionMode::SequentialSingleWindow.is_sequential_single_window());
    assert!(!ExecutionMode::SequentialSingleWindow.is_parallel());
    assert!(ExecutionMode::Parallel.is_parallel());
    assert!(!ExecutionMode::Parallel.is_sequential_single_window());

    assert_eq!(ExecutionMode::SequentialSingleWindow.as_str(), "sequential_single_window");
    assert_eq!(ExecutionMode::Parallel.as_str(), "parallel");
    assert_eq!(ExecutionMode::SequentialSingleWindow.to_string(), "sequential_single_window");
    assert_eq!(ExecutionMode::Parallel.to_string(), "parallel");

    assert_eq!(
        serde_json::to_string(&ExecutionMode::SequentialSingleWindow).unwrap(),
        "\"sequential_single_window\""
    );
    assert_eq!(serde_json::to_string(&ExecutionMode::Parallel).unwrap(), "\"parallel\"");
    assert_eq!(
        serde_json::from_str::<ExecutionMode>("\"sequential_single_window\"").unwrap(),
        ExecutionMode::SequentialSingleWindow
    );
    assert_eq!(
        serde_json::from_str::<ExecutionMode>("\"parallel\"").unwrap(),
        ExecutionMode::Parallel
    );
    assert_eq!(
        "sequential_single_window".parse::<ExecutionMode>().unwrap(),
        ExecutionMode::SequentialSingleWindow
    );
    assert_eq!("parallel".parse::<ExecutionMode>().unwrap(), ExecutionMode::Parallel);
    assert!("concurrent".parse::<ExecutionMode>().is_err());

    let now = Utc::now().to_rfc3339();
    // Legacy Workspace JSON without `default_execution_mode` deserializes to SequentialSingleWindow.
    let legacy_ws: Workspace = serde_json::from_value(json!({
        "id": "ws-legacy-exec",
        "name": "legacy-exec",
        "root_path": "/tmp/legacy-exec",
        "default_isolation": "git_worktree",
        "default_run_mode": "turbo",
        "created_at": now,
        "updated_at": now
    }))
    .unwrap();
    assert_eq!(legacy_ws.default_run_mode, RunMode::Turbo);
    assert_eq!(legacy_ws.default_execution_mode, ExecutionMode::SequentialSingleWindow);
    assert_eq!(legacy_ws.default_isolation, IsolationMode::GitWorktree);

    // Legacy WorkflowRun JSON without `execution_mode` deserializes to SequentialSingleWindow.
    let legacy_run: WorkflowRun = serde_json::from_value(json!({
        "id": "run-legacy-exec",
        "workspace_id": "ws-legacy-exec",
        "plan_hash": "hash-exec-1",
        "compiled_plan": {
            "plan_hash": "hash-exec-1",
            "workspace_id": "ws-legacy-exec",
            "entry_task_ids": [],
            "included_task_ids": [],
            "has_errors": false,
            "compiled_at": now
        },
        "status": "running",
        "run_mode": "default",
        "triggered_by": "human_director",
        "created_at": now
    }))
    .unwrap();
    assert_eq!(legacy_run.execution_mode, ExecutionMode::SequentialSingleWindow);

    let _ = schemars::schema_for!(ExecutionMode);
    let _ = schemars::schema_for!(Workspace);
    let _ = schemars::schema_for!(WorkflowRun);
}

#[test]
fn dialogue_triage_dtos_roundtrip_clarification_cap_and_bounded_note_rendering() {
    assert_eq!(MAX_CLARIFICATION_ROUNDS, 2);
    assert_eq!(DialogueTriageAction::default(), DialogueTriageAction::ProceedAsIs);

    let actions = [
        (DialogueTriageAction::ProceedAsIs, "proceed_as_is"),
        (DialogueTriageAction::AnswerInSameWindow, "answer_in_same_window"),
        (DialogueTriageAction::AppendIncrementalContext, "append_incremental_context"),
        (DialogueTriageAction::AdjustNextTaskContent, "adjust_next_task_content"),
        (DialogueTriageAction::EscalateToHuman, "escalate_to_human"),
    ];
    for (action, expected) in actions {
        assert_eq!(action.as_str(), expected);
        assert_eq!(action.to_string(), expected);
        assert_eq!(expected.parse::<DialogueTriageAction>().unwrap(), action);
        assert_eq!(serde_json::to_string(&action).unwrap(), format!("\"{expected}\""));
        assert_eq!(
            serde_json::from_str::<DialogueTriageAction>(&format!("\"{expected}\"")).unwrap(),
            action
        );
    }
    assert!("unknown_action".parse::<DialogueTriageAction>().is_err());

    // Minimal decision JSON defaults cleanly.
    let minimal: DialogueTriageDecision = serde_json::from_value(json!({})).unwrap();
    assert_eq!(minimal.action, DialogueTriageAction::ProceedAsIs);
    assert!(!minimal.has_follow_up_question);
    assert!(!minimal.has_supplemental_details);
    assert_eq!(minimal.clarification_round, 0);
    assert_eq!(minimal.effective_action(), DialogueTriageAction::ProceedAsIs);

    // Clarification limit enforcement escalates once `MAX_CLARIFICATION_ROUNDS` is reached.
    let round_1 = DialogueTriageDecision {
        action: DialogueTriageAction::AnswerInSameWindow,
        has_follow_up_question: true,
        rationale: "Answer schema choice from Master Context".to_string(),
        detected_question: Some("Should execution_mode default to sequential?".to_string()),
        same_window_reply: Some("Yes, default to sequential_single_window.".to_string()),
        clarification_round: 1,
        ..Default::default()
    };
    assert!(!round_1.exceeds_clarification_limit());
    assert_eq!(round_1.effective_action(), DialogueTriageAction::AnswerInSameWindow);
    validate_dialogue_triage_decision(&round_1).unwrap();

    let round_2 = DialogueTriageDecision { clarification_round: MAX_CLARIFICATION_ROUNDS, ..round_1.clone() };
    assert!(round_2.exceeds_clarification_limit());
    assert_eq!(round_2.effective_action(), DialogueTriageAction::EscalateToHuman);

    let now = Utc::now();
    let note1 = IncrementalDialogueNote {
        id: "note-1".to_string(),
        run_id: Some("run-1".to_string()),
        source_task_id: Some("t-1".to_string()),
        target_task_id: Some("t-2".to_string()),
        conversation_id: Some("conv-1".to_string()),
        action: DialogueTriageAction::AppendIncrementalContext,
        content: format!("Older verbose note: {}", "a".repeat(600)),
        rationale: Some("Initial discovery".to_string()),
        author: "orchestrator".to_string(),
        applied: false,
        created_at: now,
        applied_at: None,
    };
    let note2 = IncrementalDialogueNote {
        id: "note-2".to_string(),
        run_id: Some("run-1".to_string()),
        source_task_id: Some("t-1".to_string()),
        target_task_id: Some("t-2".to_string()),
        conversation_id: Some("conv-1".to_string()),
        action: DialogueTriageAction::AdjustNextTaskContent,
        content: "Keep migration version at 15 and reuse existing CHECK pattern.".to_string(),
        rationale: Some("Migration 14 already registered".to_string()),
        author: "orchestrator".to_string(),
        applied: true,
        created_at: now,
        applied_at: Some(now),
    };

    let note_roundtrip: IncrementalDialogueNote =
        serde_json::from_str(&serde_json::to_string(&note2).unwrap()).unwrap();
    assert_eq!(note_roundtrip, note2);

    // Bounded rendering keeps newest note while respecting max_tokens.
    let rendered = render_incremental_dialogue_notes(&[note1, note2], 64);
    assert!(rendered.contains("Keep migration version at 15"), "rendered={rendered}");
    assert!(estimate_tokens(&rendered) <= 64, "tokens={} > 64", estimate_tokens(&rendered));

    let adj = DialogueAdjustmentRecord {
        id: "adj-1".to_string(),
        workspace_id: "ws-1".to_string(),
        run_id: Some("run-1".to_string()),
        source_task_id: "t-1".to_string(),
        target_task_id: Some("t-2".to_string()),
        conversation_id: Some("conv-1".to_string()),
        round: 1,
        action: DialogueTriageAction::AdjustNextTaskContent,
        decision: round_1,
        previous_content: Some("Old next task description".to_string()),
        adjusted_content: Some("Updated next task description with SQLite v15 constraint".to_string()),
        applied: true,
        actor: "orchestrator".to_string(),
        created_at: now,
    };
    let adj_roundtrip: DialogueAdjustmentRecord =
        serde_json::from_str(&serde_json::to_string(&adj).unwrap()).unwrap();
    assert_eq!(adj_roundtrip, adj);

    // JsonSchema generation succeeds cleanly for all new dialogue DTOs.
    let _ = schemars::schema_for!(DialogueTriageAction);
    let _ = schemars::schema_for!(DialogueTriageDecision);
    let _ = schemars::schema_for!(IncrementalDialogueNote);
    let _ = schemars::schema_for!(DialogueAdjustmentRecord);
}
