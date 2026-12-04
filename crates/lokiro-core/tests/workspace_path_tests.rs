use chrono::Utc;
use lokiro_core::{
    AgentProvider, AgentTransport, AntigravityProjectDescriptor, ApprovalPolicy, DiscoveryPolicy,
    IsolationMode, ResolveWorkspaceResult, RunMode, TaskAuthorType, TaskNode, TaskSessionSummary, TaskStatus, WorkflowRun, Workspace, WorkspaceAntigravityBinding, WorkspaceProjectBindingStatus,
    WorkspaceSessionGroup, WorkspaceTaskCounts, default_workspace_name_from_path, normalize_workspace_root_path, workspace_path_key,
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
fn workspace_session_dtos_roundtrip_json_and_schema() {
    let now = Utc::now();
    let ws = Workspace {
        id: "ws-1".to_string(), name: "lokiro".to_string(), root_path: "D:/workspace/lokiro".to_string(), description: None, default_isolation: IsolationMode::GitWorktree,
        default_run_mode: RunMode::Default, antigravity_project_id: Some("proj-lokiro".to_string()), created_at: now, updated_at: now,
    };
    let task = TaskNode {
        id: "task-1".to_string(), workspace_id: "ws-1".to_string(), title: "Implement sessions".to_string(), description: "Desc".to_string(), status: TaskStatus::Running,
        priority: 10, isolation_mode: IsolationMode::GitWorktree, approval_policy: ApprovalPolicy::OnComplete, discovery_policy: DiscoveryPolicy::default(),
        write_scope: vec!["crates/**".to_string()], read_scope: vec![], context_doc_ids: vec![], assigned_agent_id: Some("ag-1".to_string()),
        preferred_provider: Some(AgentProvider::Antigravity), created_by_type: TaskAuthorType::Human, created_by_id: "human_director".to_string(), parent_task_id: None,
        kanban_column: "running".to_string(), position_x: 0.0, position_y: 0.0, version: 1, metadata: json!({}), created_at: now, updated_at: now,
    };

    let group = WorkspaceSessionGroup {
        workspace: ws.clone(), normalized_root_path: "D:/workspace/lokiro".to_string(), task_counts: WorkspaceTaskCounts { total: 3, active: 1, in_review: 1, done: 1, blocked: 0 }, active_run_id: Some("run-1".to_string()),
        antigravity_project_id: Some("proj-lokiro".to_string()), host_antigravity_project_id: Some("proj-lokiro".to_string()),
        host_workspace_root: Some("D:/workspace/lokiro".to_string()), project_binding_status: Some(WorkspaceProjectBindingStatus::Bound), project_binding_warning: None,
        tasks: vec![TaskSessionSummary {
            task, conversation_id: Some("conv-123".to_string()), conversation_state: Some("RUN_STATE_RUNNING".to_string()), phase: Some("executing".to_string()), active: true,
            provider: Some(AgentProvider::Antigravity), transport: Some(AgentTransport::AntigravityConversation), model: Some("gemini-pro-orchestrator-neon".to_string()),
            shared_conversation: true, shared_parent_task_id: Some("parent-1".to_string()), child_count: 2, pending_approvals: 1, latest_summary: Some("Working on path grouping".to_string()), last_activity_at: now,
        }],
    };

    let raw = serde_json::to_string(&group).unwrap();
    let decoded: WorkspaceSessionGroup = serde_json::from_str(&raw).unwrap();
    assert_eq!(decoded, group);

    let resolved = ResolveWorkspaceResult { workspace: ws, created: true, normalized_root_path: "D:/workspace/lokiro".to_string() };
    let res_raw = serde_json::to_string(&resolved).unwrap();
    let res_decoded: ResolveWorkspaceResult = serde_json::from_str(&res_raw).unwrap();
    assert_eq!(res_decoded, resolved);

    // Ensure JsonSchema generation works cleanly for all new DTOs.
    let _ = schemars::schema_for!(WorkspaceSessionGroup);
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
