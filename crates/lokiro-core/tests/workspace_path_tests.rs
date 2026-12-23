use chrono::Utc;
use lokiro_core::{
    AgentProvider, AntigravityProjectDescriptor, IsolationMode, ReasoningEffort,
    ResolveWorkspaceResult, RunMode, TodoItem, TodoPriority, TodoScheduleKind, TodoStatus,
    WorkflowRun, Workspace, WorkspaceAntigravityBinding, WorkspaceProjectBindingStatus,
    default_workspace_name_from_path, normalize_workspace_root_path, workspace_path_key,
};
use serde_json::json;

#[test]
fn normalizes_windows_drives_backslashes_and_extended_prefixes() {
    assert_eq!(normalize_workspace_root_path(r"  d:\Repo\App\  "), "D:/Repo/App");
    assert_eq!(normalize_workspace_root_path(r"\\?\D:\Repo\.\sub\..\App\\"), "D:/Repo/App");
    assert_eq!(normalize_workspace_root_path(r"c:\"), "C:/");
    assert_eq!(normalize_workspace_root_path("c:"), "C:/");
    assert_eq!(normalize_workspace_root_path("C:///a//b/"), "C:/a/b");
    assert_eq!(normalize_workspace_root_path("C:/../.."), "C:/");
}

#[test]
fn normalizes_unc_paths_and_extended_unc_prefixes() {
    assert_eq!(
        normalize_workspace_root_path(r"\\?\UNC\FileServer\Share\Proj\"),
        "//FileServer/Share/Proj"
    );
    assert_eq!(
        normalize_workspace_root_path(r"\\?\unc\FileServer\Share\.\a\..\b\"),
        "//FileServer/Share/b"
    );
    assert_eq!(
        normalize_workspace_root_path(r"\\FileServer\Share\\Proj\"),
        "//FileServer/Share/Proj"
    );
    // Cannot pop above //server/share
    assert_eq!(normalize_workspace_root_path("//FileServer/Share/.."), "//FileServer/Share");
}

#[test]
fn normalizes_posix_and_relative_paths_without_windows_drive_injection() {
    assert_eq!(normalize_workspace_root_path("/tmp/repo-crud"), "/tmp/repo-crud");
    assert_eq!(normalize_workspace_root_path(" /tmp//repo-crud/./sub/../ "), "/tmp/repo-crud");
    assert_eq!(normalize_workspace_root_path("/"), "/");
    assert_eq!(normalize_workspace_root_path("///tmp///app/"), "/tmp/app");
    assert_eq!(normalize_workspace_root_path("."), ".");
    assert_eq!(normalize_workspace_root_path("./a/b/.."), "a");
    assert_eq!(normalize_workspace_root_path("../sibling/repo/"), "../sibling/repo");
    assert_eq!(normalize_workspace_root_path("   "), "");
}

#[test]
fn workspace_path_key_is_case_insensitive_for_windows_and_case_sensitive_for_posix() {
    let k1 = workspace_path_key(r"D:\Repo\App\");
    let k2 = workspace_path_key("d:/repo/app");
    let k3 = workspace_path_key(r"\\?\d:\REPO\.\sub\..\App");
    assert_eq!(k1, "d:/repo/app");
    assert_eq!(k1, k2);
    assert_eq!(k1, k3);

    assert_eq!(
        workspace_path_key(r"\\Server\Share\App\"),
        workspace_path_key("//server/share/app")
    );

    assert_eq!(workspace_path_key("/tmp/repo-crud/"), "/tmp/repo-crud");
    assert_ne!(workspace_path_key("/tmp/repo-crud"), workspace_path_key("/tmp/Repo-Crud"));
}

#[test]
fn derives_default_workspace_name_from_basename() {
    assert_eq!(default_workspace_name_from_path(r"D:\Users\Desktop\lokiro\"), "lokiro");
    assert_eq!(default_workspace_name_from_path("/tmp/repo-crud/"), "repo-crud");
    assert_eq!(default_workspace_name_from_path("//server/share/my-app"), "my-app");
    assert_eq!(default_workspace_name_from_path("c:/"), "C");
    assert_eq!(default_workspace_name_from_path("/"), "workspace");
    assert_eq!(default_workspace_name_from_path("."), "workspace");
    assert_eq!(default_workspace_name_from_path(""), "workspace");
}

#[test]
fn todo_item_and_workspace_dtos_roundtrip_json_and_schema() {
    let now = Utc::now();
    let ws = Workspace {
        id: "ws-1".to_string(), name: "lokiro".to_string(), root_path: "D:/workspace/lokiro".to_string(), description: None, default_isolation: IsolationMode::GitWorktree,
        default_run_mode: RunMode::Default, antigravity_project_id: Some("proj-lokiro".to_string()), created_at: now, updated_at: now,
    };

    let todo = TodoItem {
        id: "todo-1".to_string(),
        workspace_id: Some("ws-1".to_string()),
        title: "Triage nightly webhook alert".to_string(),
        description: "Inspect failing alert payload and summarize root cause".to_string(),
        source: "webhook".to_string(),
        event_payload: json!({ "alert_id": "alrt-42", "severity": "high" }),
        status: TodoStatus::Succeeded,
        priority: TodoPriority::P0,
        auto_run: true,
        preferred_provider: Some(AgentProvider::Antigravity),
        model: Some("gemini-pro-orchestrator-neon".to_string()),
        effort: Some(ReasoningEffort::High),
        schedule_kind: Some(TodoScheduleKind::Cron),
        cron_expr: Some("0 9 * * *".to_string()),
        next_run_at: Some(now),
        last_scheduled_at: Some(now),
        result_summary: Some("Root cause identified: stale cache token.".to_string()),
        result_payload: json!({ "status": "ok", "actions_taken": ["checked logs"] }),
        error_message: None,
        conversation_id: Some("conv-todo-1".to_string()),
        started_at: Some(now),
        finished_at: Some(now),
        created_at: now,
        updated_at: now,
    };

    let raw = serde_json::to_string(&todo).unwrap();
    let decoded: TodoItem = serde_json::from_str(&raw).unwrap();
    assert_eq!(decoded, todo);

    // Defaults & priority ordering checks.
    assert_eq!(TodoStatus::default(), TodoStatus::Pending);
    assert!(!TodoStatus::Running.is_terminal());
    assert!(TodoStatus::Succeeded.is_terminal());
    assert!(TodoStatus::Failed.is_terminal());
    assert!(TodoStatus::Cancelled.is_terminal());

    assert_eq!(TodoPriority::default(), TodoPriority::P2);
    assert!(TodoPriority::P0 < TodoPriority::P1);
    assert!(TodoPriority::P1 < TodoPriority::P2);
    assert!(TodoPriority::P2 < TodoPriority::P3);
    assert_eq!(TodoPriority::P0.sort_weight(), 0);
    assert_eq!(TodoPriority::P3.sort_weight(), 3);
    assert!(TodoPriority::P0.rank_score() > TodoPriority::P2.rank_score());
    assert_eq!(serde_json::from_str::<TodoPriority>("\"P0\"").unwrap(), TodoPriority::P0);
    assert_eq!(serde_json::from_str::<TodoPriority>("\"p1\"").unwrap(), TodoPriority::P1);
    assert_eq!("p2".parse::<TodoPriority>().unwrap(), TodoPriority::P2);
    assert_eq!("cron".parse::<TodoScheduleKind>().unwrap(), TodoScheduleKind::Cron);

    let minimal: TodoItem = serde_json::from_value(json!({
        "id": "todo-min",
        "title": "Quick note",
        "created_at": now.to_rfc3339(),
        "updated_at": now.to_rfc3339()
    }))
    .unwrap();
    assert_eq!(minimal.source, "manual");
    assert_eq!(minimal.status, TodoStatus::Pending);
    assert_eq!(minimal.priority, TodoPriority::P2);
    assert!(minimal.auto_run);
    assert_eq!(minimal.workspace_id, None);

    let resolved = ResolveWorkspaceResult { workspace: ws, created: true, normalized_root_path: "D:/workspace/lokiro".to_string() };
    let res_raw = serde_json::to_string(&resolved).unwrap();
    let res_decoded: ResolveWorkspaceResult = serde_json::from_str(&res_raw).unwrap();
    assert_eq!(res_decoded, resolved);

    // Ensure JsonSchema generation works cleanly for all active DTOs.
    let _ = schemars::schema_for!(TodoItem);
    let _ = schemars::schema_for!(TodoStatus);
    let _ = schemars::schema_for!(TodoPriority);
    let _ = schemars::schema_for!(TodoScheduleKind);
    let _ = schemars::schema_for!(ResolveWorkspaceResult);
    let _ = schemars::schema_for!(AntigravityProjectDescriptor);
    let _ = schemars::schema_for!(WorkspaceAntigravityBinding);
    let _ = schemars::schema_for!(WorkspaceProjectBindingStatus);
    let _ = schemars::schema_for!(RunMode);
}

#[test]
fn run_mode_serialization_parsing_and_serde_defaults() {
    assert_eq!(RunMode::default(), RunMode::Default);
    assert_eq!(RunMode::Default.as_str(), "default");
    assert_eq!(RunMode::Turbo.as_str(), "turbo");
    assert_eq!(serde_json::to_string(&RunMode::Default).unwrap(), "\"default\"");
    assert_eq!(serde_json::to_string(&RunMode::Turbo).unwrap(), "\"turbo\"");
    assert_eq!(serde_json::from_str::<RunMode>("\"default\"").unwrap(), RunMode::Default);
    assert_eq!(serde_json::from_str::<RunMode>("\"turbo\"").unwrap(), RunMode::Turbo);
    assert_eq!("default".parse::<RunMode>().unwrap(), RunMode::Default);
    assert_eq!("turbo".parse::<RunMode>().unwrap(), RunMode::Turbo);
    assert!("fast".parse::<RunMode>().is_err());

    let now = Utc::now().to_rfc3339();
    // Legacy Workspace JSON without default_run_mode deserializes to RunMode::Default.
    let legacy_ws: Workspace = serde_json::from_value(json!({
        "id": "ws-legacy",
        "name": "legacy",
        "root_path": "/tmp/legacy",
        "default_isolation": "git_worktree",
        "created_at": now,
        "updated_at": now
    }))
    .unwrap();
    assert_eq!(legacy_ws.default_run_mode, RunMode::Default);

    // Legacy WorkflowRun JSON without run_mode deserializes to RunMode::Default.
    let legacy_run: WorkflowRun = serde_json::from_value(json!({
        "id": "run-legacy",
        "workspace_id": "ws-legacy",
        "plan_hash": "hash-1",
        "compiled_plan": {
            "plan_hash": "hash-1",
            "workspace_id": "ws-legacy",
            "entry_task_ids": [],
            "included_task_ids": [],
            "has_errors": false,
            "compiled_at": now
        },
        "status": "running",
        "triggered_by": "human_director",
        "created_at": now
    }))
    .unwrap();
    assert_eq!(legacy_run.run_mode, RunMode::Default);
}
