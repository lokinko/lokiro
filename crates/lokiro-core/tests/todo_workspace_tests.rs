use chrono::Utc;
use lokiro_core::{
    AgentProvider, ExecutionMode, IsolationMode, RunMode, TodoItem, TodoItemWithWorkspace,
    TodoPriority, TodoStatus, TodoWorkspaceBinding, Workspace, WorkspaceAntigravityBinding,
    WorkspaceProjectBindingStatus,
};
use serde_json::json;

#[test]
fn todo_status_serialization_parsing_and_terminal_checks() {
    assert_eq!(TodoStatus::default(), TodoStatus::Pending);

    let cases = [
        (TodoStatus::Pending, "pending", false),
        (TodoStatus::Queued, "queued", false),
        (TodoStatus::Running, "running", false),
        (TodoStatus::Completed, "completed", true),
        (TodoStatus::Failed, "failed", true),
        (TodoStatus::Cancelled, "cancelled", true),
    ];

    for (status, expected_str, is_terminal) in cases {
        assert_eq!(status.as_str(), expected_str);
        assert_eq!(status.to_string(), expected_str);
        assert_eq!(status.is_terminal(), is_terminal);
        assert_eq!(serde_json::to_string(&status).unwrap(), format!("\"{expected_str}\""));
        assert_eq!(
            serde_json::from_str::<TodoStatus>(&format!("\"{expected_str}\"")).unwrap(),
            status
        );
        assert_eq!(expected_str.parse::<TodoStatus>().unwrap(), status);
    }

    assert!("RUNNING".parse::<TodoStatus>().unwrap() == TodoStatus::Running);
    assert!("archived".parse::<TodoStatus>().is_err());
}

#[test]
fn todo_priority_defaults_ordering_and_aliases() {
    assert_eq!(TodoPriority::default(), TodoPriority::P2);
    assert!(TodoPriority::P0 < TodoPriority::P1);
    assert!(TodoPriority::P1 < TodoPriority::P2);
    assert!(TodoPriority::P2 < TodoPriority::P3);

    let cases = [
        (TodoPriority::P0, "p0", "P0", 0),
        (TodoPriority::P1, "p1", "P1", 1),
        (TodoPriority::P2, "p2", "P2", 2),
        (TodoPriority::P3, "p3", "P3", 3),
    ];

    for (prio, lower, upper, rank) in cases {
        assert_eq!(prio.as_str(), lower);
        assert_eq!(prio.to_string(), lower);
        assert_eq!(prio.rank(), rank);
        assert_eq!(serde_json::to_string(&prio).unwrap(), format!("\"{lower}\""));
        assert_eq!(serde_json::from_str::<TodoPriority>(&format!("\"{lower}\"")).unwrap(), prio);
        assert_eq!(serde_json::from_str::<TodoPriority>(&format!("\"{upper}\"")).unwrap(), prio);
        assert_eq!(lower.parse::<TodoPriority>().unwrap(), prio);
        assert_eq!(upper.parse::<TodoPriority>().unwrap(), prio);
    }

    assert!("p4".parse::<TodoPriority>().is_err());
    assert!("urgent".parse::<TodoPriority>().is_err());
}

#[test]
fn todo_workspace_binding_conversions_and_json_roundtrip() {
    let now = Utc::now();
    let ws = Workspace {
        id: "ws-1".to_string(),
        name: "lokiro".to_string(),
        root_path: r"d:\Workspace\Lokiro\".to_string(),
        description: None,
        default_isolation: IsolationMode::GitWorktree,
        default_run_mode: RunMode::Default,
        default_execution_mode: ExecutionMode::SequentialSingleWindow,
        antigravity_project_id: Some("proj-lokiro".to_string()),
        created_at: now,
        updated_at: now,
    };

    let basic = TodoWorkspaceBinding::from_workspace(&ws);
    assert_eq!(basic.workspace_id.as_deref(), Some("ws-1"));
    assert_eq!(basic.workspace_name.as_deref(), Some("lokiro"));
    assert_eq!(basic.normalized_root_path.as_deref(), Some("D:/Workspace/Lokiro"));
    assert_eq!(basic.antigravity_project_id.as_deref(), Some("proj-lokiro"));
    assert_eq!(basic.project_binding_status, None);
    assert_eq!(basic.project_binding_warning, None);

    let evaluated = WorkspaceAntigravityBinding {
        workspace_id: "ws-2".to_string(),
        workspace_name: "beluga".to_string(),
        normalized_root_path: "D:/Workspace/Beluga".to_string(),
        antigravity_project_id: None,
        host_antigravity_project_id: Some("proj-lokiro".to_string()),
        host_workspace_root: Some("D:/Workspace/Lokiro".to_string()),
        matched_project_id: Some("proj-beluga".to_string()),
        matched_project_name: Some("Beluga".to_string()),
        status: WorkspaceProjectBindingStatus::Mismatch,
        warning: Some("Workspace differs from host session".to_string()),
    };

    let enriched = TodoWorkspaceBinding::from_workspace_binding(&evaluated);
    assert_eq!(enriched.workspace_id.as_deref(), Some("ws-2"));
    assert_eq!(enriched.workspace_name.as_deref(), Some("beluga"));
    assert_eq!(enriched.normalized_root_path.as_deref(), Some("D:/Workspace/Beluga"));
    assert_eq!(enriched.antigravity_project_id, None);
    assert_eq!(
        enriched.project_binding_status,
        Some(WorkspaceProjectBindingStatus::Mismatch)
    );
    assert_eq!(
        enriched.project_binding_warning.as_deref(),
        Some("Workspace differs from host session")
    );

    let raw = serde_json::to_string(&enriched).unwrap();
    let decoded: TodoWorkspaceBinding = serde_json::from_str(&raw).unwrap();
    assert_eq!(decoded, enriched);
}

#[test]
fn todo_item_and_wrapper_roundtrip_defaults_and_schemas() {
    let now = Utc::now();

    // Minimal JSON payload uses defaults (source="manual", status="pending", priority="p2", empty objects).
    let minimal: TodoItem = serde_json::from_value(json!({
        "id": "todo-min",
        "title": "Follow up on CI flake",
        "created_at": now.to_rfc3339(),
        "updated_at": now.to_rfc3339(),
    }))
    .unwrap();
    assert_eq!(minimal.workspace_id, None);
    assert_eq!(minimal.description, "");
    assert_eq!(minimal.source, "manual");
    assert_eq!(minimal.status, TodoStatus::Pending);
    assert_eq!(minimal.priority, TodoPriority::P2);
    assert_eq!(minimal.result_payload, json!({}));
    assert_eq!(minimal.metadata, json!({}));

    let unbound_wrapped = TodoItemWithWorkspace::unbound(minimal.clone());
    let unbound_json = serde_json::to_value(&unbound_wrapped).unwrap();
    assert!(unbound_json.get("workspace_binding").is_none());
    assert_eq!(
        serde_json::from_value::<TodoItemWithWorkspace>(unbound_json).unwrap(),
        unbound_wrapped
    );

    let full_item = TodoItem {
        id: "todo-full".to_string(),
        workspace_id: Some("ws-1".to_string()),
        title: "Nightly benchmark sweep".to_string(),
        description: "Run benchmark suite and archive metrics".to_string(),
        source: "cron".to_string(),
        status: TodoStatus::Queued,
        priority: TodoPriority::P0,
        scheduled_at: Some(now),
        cron_expr: Some("0 2 * * *".to_string()),
        preferred_provider: Some(AgentProvider::Codex),
        result_summary: Some("Pending dispatch".to_string()),
        result_payload: json!({ "attempt": 1 }),
        last_error: None,
        linked_task_id: Some("task-42".to_string()),
        linked_run_id: Some("run-99".to_string()),
        metadata: json!({ "origin": "scheduler" }),
        created_at: now,
        updated_at: now,
        executed_at: None,
        completed_at: None,
    };

    let bound_wrapped = TodoItemWithWorkspace::with_binding(
        full_item,
        TodoWorkspaceBinding {
            workspace_id: Some("ws-1".to_string()),
            workspace_name: Some("lokiro".to_string()),
            normalized_root_path: Some("D:/workspace/lokiro".to_string()),
            antigravity_project_id: Some("proj-lokiro".to_string()),
            project_binding_status: Some(WorkspaceProjectBindingStatus::Bound),
            project_binding_warning: None,
        },
    );

    let encoded = serde_json::to_string(&bound_wrapped).unwrap();
    let decoded: TodoItemWithWorkspace = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, bound_wrapped);

    // Ensure JsonSchema generation works cleanly for all To-Do DTOs.
    let _ = schemars::schema_for!(TodoStatus);
    let _ = schemars::schema_for!(TodoPriority);
    let _ = schemars::schema_for!(TodoWorkspaceBinding);
    let _ = schemars::schema_for!(TodoItem);
    let _ = schemars::schema_for!(TodoItemWithWorkspace);
}
