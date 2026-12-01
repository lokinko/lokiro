use std::collections::HashSet;
use std::sync::Arc;

use chrono::Utc;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{ClientRequest, InitializeRequestParams, PaginatedRequestParams};
use rmcp::service::{RoleServer, serve_server};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use uuid::Uuid;

use lokiro_core::compiler::compile_workflow;
use lokiro_core::{
    AgentProvider, AgentTransport, ApprovalKind, ApprovalPolicy, CompileOptions, DiscoveryMode,
    DiscoveryPolicy, EdgeKind, IsolationMode, MasterContextDoc, TaskAuthorType, TaskEdge,
    TaskNode, TaskStatus, Workspace,
};
use lokiro_mcp::tools::{
    AgentHeartbeatRequest, AgentRegisterRequest, ContextGetPacketRequest,
    ContextProposePatchRequest, ContextReadDocRequest, DiscussionPostRequest,
    DiscussionReadRequest, HumanRequestApprovalRequest, LeaseAcquireRequestParams,
    LeaseReleaseRequest, PeerDiscoverRequest, TaskClaimNextRequest, TaskClaimRequest,
    TaskCreateSubtaskRequest, TaskListReadyRequest, TaskReleaseOrFailRequest, TaskReleaseOutcome,
    TaskReportProgressRequest, TaskSubmitHandoffRequest,
};
use lokiro_mcp::{
    LokiroMcpServer, build_streamable_http_service, run_stdio_proxy_io,
};
use lokiro_runtime::{LeaseManager, WorktreeManager, resolve_git_binary};
use lokiro_store::Store;

fn make_task(
    workspace_id: &str,
    id: &str,
    title: &str,
    isolation: IsolationMode,
    approval: ApprovalPolicy,
    discovery: DiscoveryPolicy,
    write_scope: Vec<&str>,
) -> TaskNode {
    let now = Utc::now();
    TaskNode {
        id: id.to_string(),
        workspace_id: workspace_id.to_string(),
        title: title.to_string(),
        description: format!("Description for {title}"),
        status: TaskStatus::Backlog,
        priority: 10,
        isolation_mode: isolation,
        approval_policy: approval,
        discovery_policy: discovery,
        write_scope: write_scope.into_iter().map(str::to_string).collect(),
        read_scope: vec!["docs/**".to_string()],
        context_doc_ids: Vec::new(),
        assigned_agent_id: None,
        preferred_provider: None,
        created_by_type: TaskAuthorType::Human,
        created_by_id: "human_director".to_string(),
        parent_task_id: None,
        kanban_column: "backlog".to_string(),
        position_x: 0.0,
        position_y: 0.0,
        version: 1,
        metadata: json!({}),
        created_at: now,
        updated_at: now,
    }
}

async fn setup_workspace(store: &Store, root_path: &str) -> Workspace {
    let now = Utc::now();
    let ws = Workspace {
        id: format!("ws-{}", Uuid::new_v4()),
        name: "Lokiro Test Workspace".to_string(),
        root_path: root_path.to_string(),
        description: Some("Test workspace".to_string()),
        default_isolation: IsolationMode::SharedLock,
        antigravity_project_id: None,
        created_at: now,
        updated_at: now,
    };
    store.create_workspace(ws).await.expect("create workspace")
}

fn parse_tool_json(res: rmcp::model::CallToolResult) -> Value {
    assert_ne!(res.is_error, Some(true), "expected successful tool result");
    if let Some(structured) = res.structured_content {
        return structured;
    }
    let text = res
        .content
        .first()
        .and_then(|c| c.as_text())
        .map(|t| t.text.as_str())
        .expect("tool result text content");
    serde_json::from_str(text).expect("valid JSON tool response")
}

#[tokio::test]
async fn advertises_all_18_tools_and_3_resources_over_mcp() {
    let store = Store::in_memory().await.expect("in-memory store");
    let server = LokiroMcpServer::from_store(store.clone());

    // 1. Verify all 18 tools are registered in ToolRouter
    let expected_tools: HashSet<&str> = [
        "agent_register",
        "agent_heartbeat",
        "peer_discover",
        "context_get_packet",
        "context_read_doc",
        "context_propose_patch",
        "task_list_ready",
        "task_claim",
        "task_claim_next",
        "task_report_progress",
        "task_submit_handoff",
        "task_release_or_fail",
        "task_create_subtask",
        "discussion_post",
        "discussion_read",
        "human_request_approval",
        "lease_acquire",
        "lease_release",
    ]
    .into_iter()
    .collect();

    let router_tools: HashSet<String> = server
        .router()
        .list_all()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert_eq!(router_tools.len(), 18);
    for expected in &expected_tools {
        assert!(
            router_tools.contains(*expected),
            "missing tool '{expected}' from ToolRouter"
        );
    }

    // 2. Verify ServerHandler over a real rmcp duplex JSON-RPC session
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let server_clone = server.clone();
    let server_task = tokio::spawn(async move {
        let running = serve_server(server_clone, server_io)
            .await
            .expect("serve_server");
        let _ = running.waiting().await;
    });

    let (read_half, mut write_half) = tokio::io::split(client_io);
    let mut reader = BufReader::new(read_half).lines();

    async fn send_rpc(w: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>, msg: Value) {
        let line = serde_json::to_string(&msg).unwrap();
        w.write_all(line.as_bytes()).await.unwrap();
        w.write_all(b"\n").await.unwrap();
        w.flush().await.unwrap();
    }

    // Initialize handshake
    send_rpc(
        &mut write_half,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "test-client", "version": "0.1.0" }
            }
        }),
    )
    .await;
    let init_resp: Value = serde_json::from_str(&reader.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(init_resp["result"]["serverInfo"]["name"], "lokiro-mcp");
    assert!(init_resp["result"]["capabilities"]["tools"].is_object());
    assert!(init_resp["result"]["capabilities"]["resources"].is_object());

    send_rpc(
        &mut write_half,
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }),
    )
    .await;

    // tools/list
    send_rpc(
        &mut write_half,
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
    )
    .await;
    let tools_resp: Value =
        serde_json::from_str(&reader.next_line().await.unwrap().unwrap()).unwrap();
    let tools_arr = tools_resp["result"]["tools"].as_array().unwrap();
    assert_eq!(tools_arr.len(), 18);

    // resources/list (template descriptors when store is empty)
    send_rpc(
        &mut write_half,
        json!({ "jsonrpc": "2.0", "id": 3, "method": "resources/list" }),
    )
    .await;
    let res_resp: Value =
        serde_json::from_str(&reader.next_line().await.unwrap().unwrap()).unwrap();
    let res_uris: HashSet<String> = res_resp["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["uri"].as_str().unwrap().to_string())
        .collect();
    assert!(res_uris.contains("lokiro://workspaces/{id}/master-context"));
    assert!(res_uris.contains("lokiro://runs/{id}/plan"));
    assert!(res_uris.contains("lokiro://tasks/{task_id}/packet"));

    // resources/templates/list
    send_rpc(
        &mut write_half,
        json!({ "jsonrpc": "2.0", "id": 4, "method": "resources/templates/list" }),
    )
    .await;
    let tmpl_resp: Value =
        serde_json::from_str(&reader.next_line().await.unwrap().unwrap()).unwrap();
    let tmpl_uris: HashSet<String> = tmpl_resp["result"]["resourceTemplates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["uriTemplate"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(tmpl_uris.len(), 3);
    assert!(tmpl_uris.contains("lokiro://workspaces/{id}/master-context"));
    assert!(tmpl_uris.contains("lokiro://runs/{id}/plan"));
    assert!(tmpl_uris.contains("lokiro://tasks/{task_id}/packet"));

    // Seed concrete workspace/doc/task/run and read all 3 resources via resources/read
    let ws = setup_workspace(&store, "/tmp/lokiro-res-test").await;
    let now = Utc::now();
    store
        .create_context_doc(
            MasterContextDoc {
                id: "doc-pinned".to_string(),
                workspace_id: ws.id.clone(),
                slug: "architecture".to_string(),
                title: "Architecture".to_string(),
                content: "Pinned architecture rules".to_string(),
                version: 1,
                pinned: true,
                tags: vec!["arch".to_string()],
                updated_by: "human".to_string(),
                created_at: now,
                updated_at: now,
            },
            "initial",
        )
        .await
        .unwrap();
    let t1 = make_task(
        &ws.id,
        "t1",
        "Task One",
        IsolationMode::SharedLock,
        ApprovalPolicy::None,
        DiscoveryPolicy::default(),
        vec!["src/**"],
    );
    store.create_task(t1.clone()).await.unwrap();
    let plan = compile_workflow(
        &[t1],
        &[],
        &["t1".to_string()],
        &CompileOptions {
            entry_task_ids: vec!["t1".to_string()],
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )
    .unwrap();
    let (run, _, _) = store.start_run(&ws.id, plan, "human").await.unwrap();

    // Read master-context resource
    send_rpc(
        &mut write_half,
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "resources/read",
            "params": { "uri": format!("lokiro://workspaces/{}/master-context", ws.id) }
        }),
    )
    .await;
    let mc_resp: Value =
        serde_json::from_str(&reader.next_line().await.unwrap().unwrap()).unwrap();
    let mc_json: Value =
        serde_json::from_str(mc_resp["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(mc_json["docs_index"].as_array().unwrap().len(), 1);
    assert_eq!(
        mc_json["pinned_docs"][0]["content"],
        "Pinned architecture rules"
    );

    // Read run plan resource
    send_rpc(
        &mut write_half,
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "resources/read",
            "params": { "uri": format!("lokiro://runs/{}/plan", run.id) }
        }),
    )
    .await;
    let plan_resp: Value =
        serde_json::from_str(&reader.next_line().await.unwrap().unwrap()).unwrap();
    let plan_json: Value =
        serde_json::from_str(plan_resp["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(plan_json["run_id"], run.id);
    assert_eq!(plan_json["steps"].as_array().unwrap().len(), 1);

    // Read task packet resource
    send_rpc(
        &mut write_half,
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "resources/read",
            "params": { "uri": "lokiro://tasks/t1/packet" }
        }),
    )
    .await;
    let pkt_resp: Value =
        serde_json::from_str(&reader.next_line().await.unwrap().unwrap()).unwrap();
    let pkt_json: Value =
        serde_json::from_str(pkt_resp["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(pkt_json["task_id"], "t1");
    assert_eq!(pkt_json["pinned_docs"].as_array().unwrap().len(), 1);

    drop(write_half);
    drop(reader);
    let _ = server_task.await;

    // Also verify build_streamable_http_service constructs cleanly
    let _http_svc = build_streamable_http_service(store);
    let _ = (
        std::mem::size_of::<RoleServer>(),
        std::mem::size_of::<InitializeRequestParams>(),
        std::mem::size_of::<PaginatedRequestParams>(),
        std::mem::size_of::<ClientRequest>(),
    );
}

#[tokio::test]
async fn bounded_peer_discover_and_discussion_budget_enforced() {
    let store = Store::in_memory().await.expect("in-memory store");
    let server = LokiroMcpServer::from_store(store.clone());
    let ws = setup_workspace(&store, "/tmp/lokiro-policy-test").await;

    let t_a = make_task(
        &ws.id,
        "task-a",
        "Task A",
        IsolationMode::SharedLock,
        ApprovalPolicy::None,
        DiscoveryPolicy {
            mode: DiscoveryMode::UpDownOnly,
            allowed_peer_ids: vec![],
            allowed_channels: vec![],
            max_messages_per_run: 2,
            allow_direct_peer_messaging: false,
        },
        vec!["crates/a/**"],
    );
    let t_b = make_task(
        &ws.id,
        "task-b",
        "Task B",
        IsolationMode::SharedLock,
        ApprovalPolicy::None,
        DiscoveryPolicy {
            mode: DiscoveryMode::UpDownOnly,
            max_messages_per_run: 2,
            ..Default::default()
        },
        vec!["crates/b/**"],
    );
    let t_c = make_task(
        &ws.id,
        "task-c",
        "Task C (Isolated)",
        IsolationMode::SharedLock,
        ApprovalPolicy::None,
        DiscoveryPolicy {
            mode: DiscoveryMode::Isolated,
            max_messages_per_run: 1,
            ..Default::default()
        },
        vec!["crates/c/**"],
    );
    store.create_task(t_a.clone()).await.unwrap();
    store.create_task(t_b.clone()).await.unwrap();
    store.create_task(t_c.clone()).await.unwrap();

    store
        .create_edge(TaskEdge {
            id: Uuid::new_v4().to_string(),
            workspace_id: ws.id.clone(),
            from_task_id: "task-a".to_string(),
            to_task_id: "task-b".to_string(),
            kind: EdgeKind::HardDependency,
            condition: None,
            created_at: Utc::now(),
        })
        .await
        .unwrap();

    let plan = compile_workflow(
        &[t_a, t_b, t_c],
        &[TaskEdge {
            id: "e1".to_string(),
            workspace_id: ws.id.clone(),
            from_task_id: "task-a".to_string(),
            to_task_id: "task-b".to_string(),
            kind: EdgeKind::HardDependency,
            condition: None,
            created_at: Utc::now(),
        }],
        &["task-a".to_string(), "task-c".to_string()],
        &CompileOptions {
            entry_task_ids: vec!["task-a".to_string(), "task-c".to_string()],
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )
    .unwrap();
    assert!(!plan.has_errors);
    let (run, _, channels) = store.start_run(&ws.id, plan, "human").await.unwrap();

    // Register two agents
    let reg_a = parse_tool_json(
        server
            .agent_register(Parameters(AgentRegisterRequest {
                workspace_id: ws.id.clone(),
                name: "agent-a".to_string(),
                provider: AgentProvider::Codex,
                transport: AgentTransport::McpStreamableHttp,
                model: Some("codex/gpt-6.2-sol".to_string()),
                effort: Some(lokiro_core::ReasoningEffort::High),
                capabilities: vec!["rust".to_string()],
                metadata: None,
                agent_id: Some("agent-a".to_string()),
            }))
            .await
            .unwrap(),
    );
    assert_eq!(reg_a["agent"]["id"], "agent-a");
    assert_eq!(reg_a["agent"]["metadata"]["model"], "codex/gpt-6.2-sol");
    assert_eq!(reg_a["agent"]["metadata"]["effort"], "high");

    server
        .agent_register(Parameters(AgentRegisterRequest {
            workspace_id: ws.id.clone(),
            name: "agent-c".to_string(),
            provider: AgentProvider::Antigravity,
            transport: AgentTransport::McpStdio,
            model: None,
            effort: None,
            capabilities: vec![],
            metadata: None,
            agent_id: Some("agent-c".to_string()),
        }))
        .await
        .unwrap();

    // Wave 0 has leaves task-b and task-c (isolated).
    // First claim Wave 0 isolated task-c, verify 0 peers and wrong-channel rejection, then complete & approve it.
    server
        .task_claim(Parameters(TaskClaimRequest {
            workspace_id: ws.id.clone(),
            task_id: "task-c".to_string(),
            agent_id: "agent-c".to_string(),
            run_id: Some(run.id.clone()),
            lease_ttl_seconds: None,
        }))
        .await
        .unwrap();

    // Isolated task-c sees 0 peers
    let disc_c = parse_tool_json(
        server
            .peer_discover(Parameters(PeerDiscoverRequest {
                workspace_id: ws.id.clone(),
                agent_id: "agent-c".to_string(),
                run_id: Some(run.id.clone()),
                task_id: Some("task-c".to_string()),
                peer_task_id: None,
            }))
            .await
            .unwrap(),
    );
    assert_eq!(disc_c["discovery_mode"], "isolated");
    assert!(disc_c["visible_peers"].as_array().unwrap().is_empty());

    let ch_a = channels
        .iter()
        .find(|c| c.name == "task:task-a")
        .expect("task:task-a channel");

    // Out-of-scope agent-c cannot post to task:task-a
    let err_wrong_channel = server
        .discussion_post(Parameters(DiscussionPostRequest {
            workspace_id: ws.id.clone(),
            channel_id: ch_a.id.clone(),
            agent_id: "agent-c".to_string(),
            run_id: None,
            task_id: Some("task-c".to_string()),
            content: "intrusion".to_string(),
            reply_to_id: None,
        }))
        .await
        .expect_err("out-of-scope channel post must be rejected");
    assert!(err_wrong_channel.message.contains("policy violation"));

    let c_handoff = parse_tool_json(
        server
            .task_submit_handoff(Parameters(TaskSubmitHandoffRequest {
                workspace_id: ws.id.clone(),
                task_id: "task-c".to_string(),
                agent_id: "agent-c".to_string(),
                run_id: Some(run.id.clone()),
                handoff_summary: "task-c done".to_string(),
                diff_summary: None,
                requires_approval: None,
                usage: None,
            }))
            .await
            .unwrap(),
    );
    store
        .resolve_approval(
            c_handoff["approval_id"].as_str().unwrap(),
            true,
            "Director",
            None,
        )
        .await
        .unwrap();

    // Complete & approve Wave 0 leaf task-b -> now all Wave 0 leaves are done so Wave 1 task-a unlocks!
    server
        .task_claim(Parameters(TaskClaimRequest {
            workspace_id: ws.id.clone(),
            task_id: "task-b".to_string(),
            agent_id: "agent-a".to_string(),
            run_id: Some(run.id.clone()),
            lease_ttl_seconds: None,
        }))
        .await
        .unwrap();
    let b_handoff = parse_tool_json(
        server
            .task_submit_handoff(Parameters(TaskSubmitHandoffRequest {
                workspace_id: ws.id.clone(),
                task_id: "task-b".to_string(),
                agent_id: "agent-a".to_string(),
                run_id: Some(run.id.clone()),
                handoff_summary: "task-b done".to_string(),
                diff_summary: None,
                requires_approval: None,
                usage: None,
            }))
            .await
            .unwrap(),
    );
    store
        .resolve_approval(
            b_handoff["approval_id"].as_str().unwrap(),
            true,
            "Director",
            None,
        )
        .await
        .unwrap();

    // Claim Wave 1 task-a
    server
        .task_claim(Parameters(TaskClaimRequest {
            workspace_id: ws.id.clone(),
            task_id: "task-a".to_string(),
            agent_id: "agent-a".to_string(),
            run_id: Some(run.id.clone()),
            lease_ttl_seconds: None,
        }))
        .await
        .unwrap();

    // peer_discover for task-a sees only task-b, NOT isolated task-c
    let disc_a = parse_tool_json(
        server
            .peer_discover(Parameters(PeerDiscoverRequest {
                workspace_id: ws.id.clone(),
                agent_id: "agent-a".to_string(),
                run_id: Some(run.id.clone()),
                task_id: Some("task-a".to_string()),
                peer_task_id: None,
            }))
            .await
            .unwrap(),
    );
    let peer_ids: Vec<&str> = disc_a["visible_peers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["task_id"].as_str().unwrap())
        .collect();
    assert_eq!(peer_ids, vec!["task-b"]);

    // Explicitly querying out-of-scope peer task-c from task-a is rejected
    let out_of_scope_err = server
        .peer_discover(Parameters(PeerDiscoverRequest {
            workspace_id: ws.id.clone(),
            agent_id: "agent-a".to_string(),
            run_id: Some(run.id.clone()),
            task_id: Some("task-a".to_string()),
            peer_task_id: Some("task-c".to_string()),
        }))
        .await
        .expect_err("out-of-scope peer must be rejected");
    assert!(
        out_of_scope_err.message.contains("policy violation")
            || out_of_scope_err.message.contains("not permitted")
    );

    // agent-a has max_messages_per_run = 2 -> 1st and 2nd succeed, 3rd fails
    let post1 = parse_tool_json(
        server
            .discussion_post(Parameters(DiscussionPostRequest {
                workspace_id: ws.id.clone(),
                channel_id: ch_a.id.clone(),
                agent_id: "agent-a".to_string(),
                run_id: None,
                task_id: Some("task-a".to_string()),
                content: "message 1".to_string(),
                reply_to_id: None,
            }))
            .await
            .unwrap(),
    );
    assert_eq!(post1["remaining_budget"], 1);

    let post2 = parse_tool_json(
        server
            .discussion_post(Parameters(DiscussionPostRequest {
                workspace_id: ws.id.clone(),
                channel_id: ch_a.id.clone(),
                agent_id: "agent-a".to_string(),
                run_id: None,
                task_id: Some("task-a".to_string()),
                content: "message 2".to_string(),
                reply_to_id: None,
            }))
            .await
            .unwrap(),
    );
    assert_eq!(post2["remaining_budget"], 0);

    let err_budget = server
        .discussion_post(Parameters(DiscussionPostRequest {
            workspace_id: ws.id.clone(),
            channel_id: ch_a.id.clone(),
            agent_id: "agent-a".to_string(),
            run_id: None,
            task_id: Some("task-a".to_string()),
            content: "message 3 over budget".to_string(),
            reply_to_id: None,
        }))
        .await
        .expect_err("3rd message must hit budget cap");
    assert!(err_budget.message.contains("policy violation"));

    // Human Director interjection bypasses budget and is highlighted on discussion_read
    store
        .post_human_interjection(&ch_a.id, "Director", "Focus on error handling", None)
        .await
        .unwrap();

    let read_res = parse_tool_json(
        server
            .discussion_read(Parameters(DiscussionReadRequest {
                workspace_id: ws.id.clone(),
                channel_id: ch_a.id.clone(),
                agent_id: "agent-a".to_string(),
                run_id: None,
                task_id: Some("task-a".to_string()),
                since: None,
                limit: None,
            }))
            .await
            .unwrap(),
    );
    assert_eq!(read_res["human_directives_count"], 1);
    assert_eq!(read_res["messages"].as_array().unwrap().len(), 3);
    assert!(
        read_res["highlighted_directives"][0]
            .as_str()
            .unwrap()
            .contains("[HUMAN DIRECTOR]")
    );
}

#[tokio::test]
async fn e2e_task_claim_next_context_packet_and_submit_handoff() {
    let store = Store::in_memory().await.expect("in-memory store");
    let worktree_mgr = Arc::new(WorktreeManager::new());
    let lease_mgr = Arc::new(LeaseManager::new());
    let server = LokiroMcpServer::new(store.clone(), worktree_mgr, lease_mgr);

    let ws = setup_workspace(&store, "/tmp/lokiro-e2e-test").await;
    let now = Utc::now();

    let pinned_doc = store
        .create_context_doc(
            MasterContextDoc {
                id: "doc-1".to_string(),
                workspace_id: ws.id.clone(),
                slug: "master-rules".to_string(),
                title: "Master Rules".to_string(),
                content: "Always write deterministic Rust tests.".to_string(),
                version: 1,
                pinned: true,
                tags: vec!["rust".to_string()],
                updated_by: "human".to_string(),
                created_at: now,
                updated_at: now,
            },
            "initial",
        )
        .await
        .unwrap();

    let scoped_doc = store
        .create_context_doc(
            MasterContextDoc {
                id: "doc-2".to_string(),
                workspace_id: ws.id.clone(),
                slug: "mcp-guide".to_string(),
                title: "MCP Guide".to_string(),
                content: "Use rmcp 3.12 tool_router.".to_string(),
                version: 1,
                pinned: false,
                tags: vec!["mcp".to_string()],
                updated_by: "human".to_string(),
                created_at: now,
                updated_at: now,
            },
            "initial",
        )
        .await
        .unwrap();

    let t1 = make_task(
        &ws.id,
        "t1",
        "Parent Integration Roll-up",
        IsolationMode::SharedLock,
        ApprovalPolicy::None,
        DiscoveryPolicy::default(),
        vec!["crates/lokiro-server/**"],
    );

    let mut t2 = make_task(
        &ws.id,
        "t2",
        "Implement MCP Server Leaf",
        IsolationMode::SharedLock,
        ApprovalPolicy::OnComplete,
        DiscoveryPolicy::default(),
        vec!["crates/lokiro-mcp/**"],
    );
    t2.context_doc_ids = vec![scoped_doc.id.clone()];

    store.create_task(t1.clone()).await.unwrap();
    store.create_task(t2.clone()).await.unwrap();

    let edge = TaskEdge {
        id: "edge-1-2".to_string(),
        workspace_id: ws.id.clone(),
        from_task_id: "t1".to_string(),
        to_task_id: "t2".to_string(),
        kind: EdgeKind::ArtifactHandoff,
        condition: None,
        created_at: Utc::now(),
    };
    store.create_edge(edge.clone()).await.unwrap();

    let plan = compile_workflow(
        &[t1, t2],
        &[edge],
        &["t1".to_string()],
        &CompileOptions {
            entry_task_ids: vec!["t1".to_string()],
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )
    .unwrap();
    let (run, _, _) = store.start_run(&ws.id, plan, "human").await.unwrap();

    // 1. Register agent
    server
        .agent_register(Parameters(AgentRegisterRequest {
            workspace_id: ws.id.clone(),
            name: "worker-1".to_string(),
            provider: AgentProvider::Codex,
            transport: AgentTransport::McpStreamableHttp,
            model: None,
            effort: None,
            capabilities: vec!["rust".to_string()],
            metadata: None,
            agent_id: Some("worker-1".to_string()),
        }))
        .await
        .unwrap();

    // 2. List ready tasks -> Wave 0 leaf t2 only (Bottom-Up!)
    let ready = parse_tool_json(
        server
            .task_list_ready(Parameters(TaskListReadyRequest {
                workspace_id: ws.id.clone(),
                run_id: Some(run.id.clone()),
                preferred_provider: None,
                limit: None,
            }))
            .await
            .unwrap(),
    );
    assert_eq!(ready["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(ready["tasks"][0]["id"], "t2");

    // 3. task_claim_next -> claims leaf t2 & returns ContextPacket
    let claimed = parse_tool_json(
        server
            .task_claim_next(Parameters(TaskClaimNextRequest {
                workspace_id: ws.id.clone(),
                agent_id: "worker-1".to_string(),
                run_id: Some(run.id.clone()),
                preferred_provider: None,
                lease_ttl_seconds: Some(120),
            }))
            .await
            .unwrap(),
    );
    assert_eq!(claimed["claimed"], true);
    assert_eq!(claimed["task"]["id"], "t2");
    assert_eq!(claimed["context_packet"]["pinned_docs"][0]["id"], pinned_doc.id);
    assert_eq!(claimed["context_packet"]["scoped_docs"][0]["id"], scoped_doc.id);

    // 4. context_get_packet matches
    let pkt = parse_tool_json(
        server
            .context_get_packet(Parameters(ContextGetPacketRequest {
                workspace_id: ws.id.clone(),
                task_id: "t2".to_string(),
                run_id: Some(run.id.clone()),
                token_budget: None,
            }))
            .await
            .unwrap(),
    );
    assert_eq!(pkt["packet_sha256"], claimed["context_packet"]["packet_sha256"]);

    // 5. context_read_doc & context_propose_patch
    let doc_v1 = parse_tool_json(
        server
            .context_read_doc(Parameters(ContextReadDocRequest {
                workspace_id: ws.id.clone(),
                doc_id: None,
                slug: Some("mcp-guide".to_string()),
                version: Some(1),
            }))
            .await
            .unwrap(),
    );
    assert_eq!(doc_v1["version"], 1);

    let proposed = parse_tool_json(
        server
            .context_propose_patch(Parameters(ContextProposePatchRequest {
                workspace_id: ws.id.clone(),
                doc_id: scoped_doc.id.clone(),
                task_id: Some("t2".to_string()),
                agent_id: "worker-1".to_string(),
                base_version: 1,
                proposed_content: "Use rmcp 3.12 tool_router and StreamableHttpService.".to_string(),
                diff_summary: "Add StreamableHttpService guidance".to_string(),
                rationale: "Document HTTP transport".to_string(),
            }))
            .await
            .unwrap(),
    );
    assert_eq!(proposed["proposal"]["status"], "pending");
    assert_eq!(proposed["approval"]["kind"], "context_patch");

    // 6. Lease acquire (out-of-scope rejected, in-scope succeeds, release succeeds) + heartbeat
    let bad_lease = server
        .lease_acquire(Parameters(LeaseAcquireRequestParams {
            workspace_id: ws.id.clone(),
            task_id: "t2".to_string(),
            agent_id: "worker-1".to_string(),
            run_id: Some(run.id.clone()),
            glob_pattern: "crates/lokiro-core/**".to_string(),
            exclusive: Some(true),
            ttl_seconds: Some(60),
        }))
        .await
        .expect_err("lease outside write_scope must be rejected");
    assert!(bad_lease.message.contains("policy violation"));

    let good_lease = parse_tool_json(
        server
            .lease_acquire(Parameters(LeaseAcquireRequestParams {
                workspace_id: ws.id.clone(),
                task_id: "t2".to_string(),
                agent_id: "worker-1".to_string(),
                run_id: Some(run.id.clone()),
                glob_pattern: "crates/lokiro-mcp/src/**".to_string(),
                exclusive: Some(true),
                ttl_seconds: Some(60),
            }))
            .await
            .unwrap(),
    );
    let lease_id = good_lease["lease"]["id"].as_str().unwrap().to_string();

    let hb = parse_tool_json(
        server
            .agent_heartbeat(Parameters(AgentHeartbeatRequest {
                agent_id: "worker-1".to_string(),
                status: None,
                extend_lease_ids: vec![lease_id.clone()],
                ttl_seconds: Some(180),
            }))
            .await
            .unwrap(),
    );
    assert_eq!(hb["extended_leases"], json!([lease_id]));

    let rel = parse_tool_json(
        server
            .lease_release(Parameters(LeaseReleaseRequest {
                workspace_id: ws.id.clone(),
                lease_id,
                agent_id: "worker-1".to_string(),
            }))
            .await
            .unwrap(),
    );
    assert_eq!(rel["released"], true);

    // 7. Report progress, HITL request, release/reclaim, and submit handoff for leaf t2 -> InReview!
    let prog = parse_tool_json(
        server
            .task_report_progress(Parameters(TaskReportProgressRequest {
                workspace_id: ws.id.clone(),
                task_id: "t2".to_string(),
                agent_id: "worker-1".to_string(),
                run_id: Some(run.id.clone()),
                percent: Some(50),
                message: "Implemented 18 tools".to_string(),
                usage: None,
            }))
            .await
            .unwrap(),
    );
    assert_eq!(prog["recorded"], true);

    let hitl = parse_tool_json(
        server
            .human_request_approval(Parameters(HumanRequestApprovalRequest {
                workspace_id: ws.id.clone(),
                agent_id: "worker-1".to_string(),
                run_id: Some(run.id.clone()),
                task_id: Some("t2".to_string()),
                kind: ApprovalKind::Custom,
                title: "Confirm release notes".to_string(),
                description: "Please verify changelog wording".to_string(),
                payload: json!({ "section": "mcp" }),
            }))
            .await
            .unwrap(),
    );
    assert_eq!(hitl["approval"]["status"], "pending");

    let released = parse_tool_json(
        server
            .task_release_or_fail(Parameters(TaskReleaseOrFailRequest {
                workspace_id: ws.id.clone(),
                task_id: "t2".to_string(),
                agent_id: "worker-1".to_string(),
                run_id: Some(run.id.clone()),
                outcome: TaskReleaseOutcome::Release,
                reason: "handoff to another reviewer".to_string(),
            }))
            .await
            .unwrap(),
    );
    assert_eq!(released["task_status"], "ready");

    server
        .task_claim(Parameters(TaskClaimRequest {
            workspace_id: ws.id.clone(),
            task_id: "t2".to_string(),
            agent_id: "worker-1".to_string(),
            run_id: Some(run.id.clone()),
            lease_ttl_seconds: None,
        }))
        .await
        .unwrap();

    let handoff2 = parse_tool_json(
        server
            .task_submit_handoff(Parameters(TaskSubmitHandoffRequest {
                workspace_id: ws.id.clone(),
                task_id: "t2".to_string(),
                agent_id: "worker-1".to_string(),
                run_id: Some(run.id.clone()),
                handoff_summary: "All 18 MCP tools implemented".to_string(),
                diff_summary: Some("crates/lokiro-mcp/src/tools.rs | 400 +++".to_string()),
                requires_approval: None,
                usage: None,
            }))
            .await
            .unwrap(),
    );
    assert_eq!(handoff2["task_status"], "in_review");
    let leaf_approval_id = handoff2["approval_id"].as_str().unwrap().to_string();

    // 8. Human approves leaf t2 -> Wave 1 parent t1 unlocks -> claim t1 includes t2 handoff!
    store
        .resolve_approval(&leaf_approval_id, true, "human_director", Some("Leaf verified"))
        .await
        .unwrap();

    let claim1 = parse_tool_json(
        server
            .task_claim(Parameters(TaskClaimRequest {
                workspace_id: ws.id.clone(),
                task_id: "t1".to_string(),
                agent_id: "worker-1".to_string(),
                run_id: Some(run.id.clone()),
                lease_ttl_seconds: None,
            }))
            .await
            .unwrap(),
    );
    assert_eq!(
        claim1["context_packet"]["upstream_handoffs"][0]["handoff_summary"],
        "All 18 MCP tools implemented"
    );

    let handoff1 = parse_tool_json(
        server
            .task_submit_handoff(Parameters(TaskSubmitHandoffRequest {
                workspace_id: ws.id.clone(),
                task_id: "t1".to_string(),
                agent_id: "worker-1".to_string(),
                run_id: Some(run.id.clone()),
                handoff_summary: "Parent integration complete".to_string(),
                diff_summary: None,
                requires_approval: None,
                usage: None,
            }))
            .await
            .unwrap(),
    );
    assert_eq!(handoff1["task_status"], "done");
}

#[tokio::test]
async fn stdio_proxy_forwards_json_rpc_and_preserves_session_id() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server_handle = tokio::spawn(async move {
        // Request 1: initialize -> returns Mcp-Session-Id: sess-42
        let (mut sock1, _) = listener.accept().await.unwrap();
        let mut buf1 = vec![0u8; 4096];
        let n1 = tokio::io::AsyncReadExt::read(&mut sock1, &mut buf1)
            .await
            .unwrap();
        let req1 = String::from_utf8_lossy(&buf1[..n1]);
        assert!(req1.contains("POST /mcp HTTP/1.1"));
        assert!(req1.contains("\"method\":\"initialize\""));
        let body1 = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26"}}"#;
        let resp1 = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: sess-42\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body1.len(),
            body1
        );
        sock1.write_all(resp1.as_bytes()).await.unwrap();
        sock1.shutdown().await.unwrap();

        // Request 2: tools/list -> must carry Mcp-Session-Id: sess-42, returns SSE response
        let (mut sock2, _) = listener.accept().await.unwrap();
        let mut buf2 = vec![0u8; 4096];
        let n2 = tokio::io::AsyncReadExt::read(&mut sock2, &mut buf2)
            .await
            .unwrap();
        let req2 = String::from_utf8_lossy(&buf2[..n2]);
        assert!(req2.to_ascii_lowercase().contains("mcp-session-id: sess-42"));
        let sse_body = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[]}}\n\n";
        let resp2 = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            sse_body.len(),
            sse_body
        );
        sock2.write_all(resp2.as_bytes()).await.unwrap();
        sock2.shutdown().await.unwrap();
    });

    let input = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n"
    );
    let mut output = Vec::new();
    let hub_url = format!("http://{addr}");
    run_stdio_proxy_io(&hub_url, input.as_bytes(), &mut output)
        .await
        .expect("run_stdio_proxy_io");

    server_handle.await.unwrap();

    let out_str = String::from_utf8(output).unwrap();
    let out_lines: Vec<&str> = out_str.lines().collect();
    assert_eq!(out_lines.len(), 2);
    let r1: Value = serde_json::from_str(out_lines[0]).unwrap();
    let r2: Value = serde_json::from_str(out_lines[1]).unwrap();
    assert_eq!(r1["id"], 1);
    assert_eq!(r2["id"], 2);
}


#[tokio::test]
async fn task_submit_handoff_captures_git_diff_from_worktree() {
    let temp_dir = std::env::temp_dir().join(format!("lokiro-mcp-wt-{}", Uuid::new_v4()));
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    // Initialize temp git repo with an initial commit
    for args in [
        vec!["init"],
        vec!["config", "user.email", "test@lokiro.dev"],
        vec!["config", "user.name", "Lokiro Test"],
    ] {
        let out = tokio::process::Command::new(resolve_git_binary())
            .args(&args)
            .current_dir(&temp_dir)
            .output()
            .await
            .unwrap();
        assert!(out.status.success(), "git {:?} failed", args);
    }
    tokio::fs::write(temp_dir.join("README.md"), "# Temp Repo\n")
        .await
        .unwrap();
    for args in [vec!["add", "."], vec!["commit", "-m", "init"]] {
        let out = tokio::process::Command::new(resolve_git_binary())
            .args(&args)
            .current_dir(&temp_dir)
            .output()
            .await
            .unwrap();
        assert!(out.status.success(), "git {:?} failed", args);
    }

    let store = Store::in_memory().await.unwrap();
    let server = LokiroMcpServer::from_store(store.clone());
    let ws = setup_workspace(&store, &temp_dir.to_string_lossy()).await;

    let wt_task = make_task(
        &ws.id,
        "task-wt",
        "Worktree Task",
        IsolationMode::GitWorktree,
        ApprovalPolicy::None,
        DiscoveryPolicy::default(),
        vec!["src/**"],
    );
    store.create_task(wt_task.clone()).await.unwrap();
    let plan = compile_workflow(
        &[wt_task],
        &[],
        &["task-wt".to_string()],
        &CompileOptions {
            entry_task_ids: vec!["task-wt".to_string()],
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )
    .unwrap();
    let (run, _, _) = store.start_run(&ws.id, plan, "human").await.unwrap();

    server
        .agent_register(Parameters(AgentRegisterRequest {
            workspace_id: ws.id.clone(),
            name: "wt-worker".to_string(),
            provider: AgentProvider::Codex,
            transport: AgentTransport::McpStreamableHttp,
            model: None,
            effort: None,
            capabilities: vec![],
            metadata: None,
            agent_id: Some("wt-worker".to_string()),
        }))
        .await
        .unwrap();

    let claimed = parse_tool_json(
        server
            .task_claim(Parameters(TaskClaimRequest {
                workspace_id: ws.id.clone(),
                task_id: "task-wt".to_string(),
                agent_id: "wt-worker".to_string(),
                run_id: Some(run.id.clone()),
                lease_ttl_seconds: None,
            }))
            .await
            .unwrap(),
    );
    let wt_path = claimed["run_step"]["worktree_path"]
        .as_str()
        .expect("worktree_path provisioned on claim");
    tokio::fs::write(
        std::path::Path::new(wt_path).join("hello.txt"),
        "hello from worktree\n",
    )
    .await
    .unwrap();

    let handoff = parse_tool_json(
        server
            .task_submit_handoff(Parameters(TaskSubmitHandoffRequest {
                workspace_id: ws.id.clone(),
                task_id: "task-wt".to_string(),
                agent_id: "wt-worker".to_string(),
                run_id: Some(run.id.clone()),
                handoff_summary: "Added hello.txt".to_string(),
                diff_summary: None,
                requires_approval: None,
                usage: None,
            }))
            .await
            .unwrap(),
    );
    assert_eq!(handoff["task_status"], "in_review");
    assert!(handoff["approval_id"].as_str().is_some());

    let steps = store.list_run_steps(&run.id).await.unwrap();
    let captured_diff = steps[0]
        .diff_summary
        .as_deref()
        .expect("diff_summary captured from git worktree");
    assert!(captured_diff.contains("hello.txt"));
    assert!(captured_diff.contains("hello from worktree"));

    let _ = server.worktree_mgr.cleanup_run_worktrees(&temp_dir, &run.id).await;
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[tokio::test]
async fn mcp_task_create_subtask_enforces_limit_3_and_single_agent_layer() {
    let store = Store::in_memory().await.unwrap();
    let server = LokiroMcpServer::from_store(store.clone());
    let ws = setup_workspace(&store, "/tmp/lokiro-mcp-subtask").await;

    let root = make_task(
        &ws.id,
        "root-human",
        "Human Optimization Root",
        IsolationMode::SharedLock,
        ApprovalPolicy::OnComplete,
        DiscoveryPolicy::default(),
        vec!["src/**"],
    );
    store.create_task(root).await.unwrap();

    let mut child_ids = Vec::new();
    for i in 1..=3 {
        let res = parse_tool_json(
            server
                .task_create_subtask(Parameters(TaskCreateSubtaskRequest {
                    workspace_id: ws.id.clone(),
                    parent_task_id: "root-human".to_string(),
                    agent_id: "agent-decomposer".to_string(),
                    title: format!("MCP Subtask {i}"),
                    description: format!("Leaf optimization {i}"),
                    priority: Some(20),
                    isolation_mode: Some(IsolationMode::GitWorktree),
                    write_scope: vec![format!("src/sub_{i}.rs")],
                    read_scope: vec![],
                    preferred_provider: Some(AgentProvider::Antigravity),
                    edge_kind: None,
                    metadata: None,
                }))
                .await
                .unwrap(),
        );
        assert_eq!(res["task"]["created_by_type"], "agent");
        assert_eq!(res["remaining_child_slots"], 3 - i);
        child_ids.push(res["task"]["id"].as_str().unwrap().to_string());
    }

    // 4th child fails
    let err_4th = server
        .task_create_subtask(Parameters(TaskCreateSubtaskRequest {
            workspace_id: ws.id.clone(),
            parent_task_id: "root-human".to_string(),
            agent_id: "agent-decomposer".to_string(),
            title: "MCP Subtask 4".to_string(),
            description: "Overflow".to_string(),
            priority: None,
            isolation_mode: None,
            write_scope: vec![],
            read_scope: vec![],
            preferred_provider: None,
            edge_kind: None,
            metadata: None,
        }))
        .await;
    assert!(err_4th.is_err());

    // Agent cannot nest beneath agent-created subtask
    let err_nested = server
        .task_create_subtask(Parameters(TaskCreateSubtaskRequest {
            workspace_id: ws.id.clone(),
            parent_task_id: child_ids[0].clone(),
            agent_id: "agent-decomposer".to_string(),
            title: "Nested Subtask".to_string(),
            description: "Should be forbidden".to_string(),
            priority: None,
            isolation_mode: None,
            write_scope: vec![],
            read_scope: vec![],
            preferred_provider: None,
            edge_kind: None,
            metadata: None,
        }))
        .await;
    assert!(err_nested.is_err());
}

#[tokio::test]
async fn discussion_post_and_read_resolve_channel_by_visible_name_and_id() {
    let store = Store::in_memory().await.unwrap();
    let server = LokiroMcpServer::from_store(store.clone());
    let ws = setup_workspace(&store, "/tmp/lokiro-mcp-channel-name").await;

    let t = make_task(
        &ws.id,
        "task-named",
        "Task With Named Channel",
        IsolationMode::SharedLock,
        ApprovalPolicy::OnComplete,
        DiscoveryPolicy {
            mode: DiscoveryMode::SameWave,
            allowed_peer_ids: vec![],
            allowed_channels: vec![],
            max_messages_per_run: 5,
            allow_direct_peer_messaging: false,
        },
        vec!["src/**"],
    );
    store.create_task(t).await.unwrap();

    let tasks = store.list_tasks(&ws.id, None).await.unwrap();
    let edges = store.list_edges(&ws.id).await.unwrap();
    let docs = store.list_context_docs(&ws.id).await.unwrap();
    let plan = lokiro_core::compile_workflow_with_docs(
        &tasks,
        &edges,
        &docs,
        &["task-named".to_string()],
        &CompileOptions {
            entry_task_ids: vec!["task-named".to_string()],
            max_parallel_per_wave: None,
            include_pinned_context: false,
        },
    )
    .unwrap();
    let (run, _, _) = store.start_run(&ws.id, plan, "tester").await.unwrap();

    server
        .agent_register(Parameters(AgentRegisterRequest {
            agent_id: Some("agent-named".to_string()),
            workspace_id: ws.id.clone(),
            name: "Named Channel Tester".to_string(),
            provider: AgentProvider::Antigravity,
            transport: AgentTransport::McpStreamableHttp,
            model: None,
            effort: None,
            capabilities: vec![],
            metadata: None,
        }))
        .await
        .unwrap();

    server
        .task_claim(Parameters(TaskClaimRequest {
            workspace_id: ws.id.clone(),
            task_id: "task-named".to_string(),
            agent_id: "agent-named".to_string(),
            run_id: Some(run.id.clone()),
            lease_ttl_seconds: None,
        }))
        .await
        .unwrap();

    let disc = parse_tool_json(
        server
            .peer_discover(Parameters(PeerDiscoverRequest {
                workspace_id: ws.id.clone(),
                agent_id: "agent-named".to_string(),
                run_id: Some(run.id.clone()),
                task_id: Some("task-named".to_string()),
                peer_task_id: None,
            }))
            .await
            .unwrap(),
    );
    let visible_names: Vec<String> = disc["channels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap().to_string())
        .collect();
    assert!(visible_names.iter().any(|n| n == "task:task-named"));

    // Post directly using visible channel name (`task:task-named`) instead of UUID
    let posted = parse_tool_json(
        server
            .discussion_post(Parameters(DiscussionPostRequest {
                workspace_id: ws.id.clone(),
                channel_id: "task:task-named".to_string(),
                agent_id: "agent-named".to_string(),
                run_id: None,
                task_id: Some("task-named".to_string()),
                content: "Hello via visible channel name".to_string(),
                reply_to_id: None,
            }))
            .await
            .unwrap(),
    );
    let resolved_uuid = posted["message"]["channel_id"].as_str().unwrap().to_string();

    store
        .post_human_interjection(&resolved_uuid, "Director", "Check invariants", None)
        .await
        .unwrap();

    // Read by visible channel name
    let read_by_name = parse_tool_json(
        server
            .discussion_read(Parameters(DiscussionReadRequest {
                workspace_id: ws.id.clone(),
                channel_id: "task:task-named".to_string(),
                agent_id: "agent-named".to_string(),
                run_id: None,
                task_id: Some("task-named".to_string()),
                since: None,
                limit: None,
            }))
            .await
            .unwrap(),
    );
    assert_eq!(read_by_name["channel"]["id"], resolved_uuid);
    assert_eq!(read_by_name["human_directives_count"], 1);
    assert_eq!(read_by_name["messages"].as_array().unwrap().len(), 2);

    // Read by canonical channel UUID still works identically
    let read_by_uuid = parse_tool_json(
        server
            .discussion_read(Parameters(DiscussionReadRequest {
                workspace_id: ws.id.clone(),
                channel_id: resolved_uuid.clone(),
                agent_id: "agent-named".to_string(),
                run_id: None,
                task_id: Some("task-named".to_string()),
                since: None,
                limit: None,
            }))
            .await
            .unwrap(),
    );
    assert_eq!(read_by_uuid["messages"].as_array().unwrap().len(), 2);

    // Unknown channel name returns resource_not_found
    let missing_err = server
        .discussion_read(Parameters(DiscussionReadRequest {
            workspace_id: ws.id.clone(),
            channel_id: "task:nonexistent".to_string(),
            agent_id: "agent-named".to_string(),
            run_id: None,
            task_id: Some("task-named".to_string()),
            since: None,
            limit: None,
        }))
        .await
        .expect_err("nonexistent channel name must error");
    assert!(missing_err.message.contains("resource not found") || missing_err.message.contains("nonexistent"));

    // Unbound agent (no current_task_id and no task_id arg) cannot read a task-scoped channel
    server
        .agent_register(Parameters(AgentRegisterRequest {
            workspace_id: ws.id.clone(),
            name: "Unbound Snooper".to_string(),
            provider: AgentProvider::Antigravity,
            transport: AgentTransport::McpStreamableHttp,
            model: None,
            effort: None,
            capabilities: Vec::new(),
            metadata: None,
            agent_id: Some("agent-snooper".to_string()),
        }))
        .await
        .unwrap();
    let snooper_err = server
        .discussion_read(Parameters(DiscussionReadRequest {
            workspace_id: ws.id.clone(),
            channel_id: resolved_uuid.clone(),
            agent_id: "agent-snooper".to_string(),
            run_id: Some(run.id.clone()),
            task_id: None,
            since: None,
            limit: None,
        }))
        .await
        .expect_err("agent without authorized task_id must be denied scoped channel read");
    assert!(
        snooper_err.message.contains("policy violation")
            || snooper_err.message.contains("no authorized task_id")
    );
}

#[tokio::test]
async fn mcp_cross_task_context_passing_handoff_patch_discussion_and_cross_run() {
    let store = Store::in_memory().await.expect("in-memory store");
    let ws = setup_workspace(&store, "/tmp/lokiro-ctx-passing-ws").await;

    // Pinned doc v1 + Scoped doc matching "storage" write_scope
    let now = Utc::now();
    store
        .create_context_doc(
            MasterContextDoc {
                id: "doc-pinned-1".to_string(),
                workspace_id: ws.id.clone(),
                slug: "arch-guide".to_string(),
                title: "Architecture Guide".to_string(),
                content: "v1 pinned context baseline".to_string(),
                version: 1,
                pinned: true,
                tags: vec!["architecture".to_string()],
                updated_by: "human".to_string(),
                created_at: now,
                updated_at: now,
            },
            "initial",
        )
        .await
        .unwrap();

    store
        .create_context_doc(
            MasterContextDoc {
                id: "doc-scoped-1".to_string(),
                workspace_id: ws.id.clone(),
                slug: "storage-spec".to_string(),
                title: "Storage Spec".to_string(),
                content: "WAL journal rules for storage layer".to_string(),
                version: 1,
                pinned: false,
                tags: vec!["storage".to_string()],
                updated_by: "human".to_string(),
                created_at: now,
                updated_at: now,
            },
            "initial",
        )
        .await
        .unwrap();

    let disc_wide = DiscoveryPolicy {
        mode: DiscoveryMode::WorkspaceWide,
        allowed_peer_ids: Vec::new(),
        allowed_channels: vec!["global".to_string()],
        max_messages_per_run: 20,
        allow_direct_peer_messaging: true,
    };

    let root = make_task(
        &ws.id,
        "ctx-root",
        "Integrate Storage & API",
        IsolationMode::SharedLock,
        ApprovalPolicy::None,
        disc_wide.clone(),
        vec!["crates/app/**"],
    );
    let leaf1 = make_task(
        &ws.id,
        "ctx-leaf-1",
        "Build Storage Engine",
        IsolationMode::SharedLock,
        ApprovalPolicy::OnComplete,
        disc_wide.clone(),
        vec!["crates/storage/**"],
    );
    let leaf2 = make_task(
        &ws.id,
        "ctx-leaf-2",
        "Build API Layer",
        IsolationMode::SharedLock,
        ApprovalPolicy::OnComplete,
        disc_wide,
        vec!["crates/api/**"],
    );
    for t in [&root, &leaf1, &leaf2] {
        store.create_task(t.clone()).await.unwrap();
    }

    let edge1 = TaskEdge {
        id: Uuid::new_v4().to_string(),
        workspace_id: ws.id.clone(),
        from_task_id: root.id.clone(),
        to_task_id: leaf1.id.clone(),
        kind: EdgeKind::ArtifactHandoff,
        condition: None,
        created_at: Utc::now(),
    };
    let edge2 = TaskEdge {
        id: Uuid::new_v4().to_string(),
        workspace_id: ws.id.clone(),
        from_task_id: root.id.clone(),
        to_task_id: leaf2.id.clone(),
        kind: EdgeKind::HardDependency,
        condition: None,
        created_at: Utc::now(),
    };
    store.create_edge(edge1).await.unwrap();
    store.create_edge(edge2).await.unwrap();

    let tasks = store.list_tasks(&ws.id, None).await.unwrap();
    let edges = store.list_edges(&ws.id).await.unwrap();
    let docs = store.list_context_docs(&ws.id).await.unwrap();
    let plan = lokiro_core::compile_workflow_with_docs(
        &tasks,
        &edges,
        &docs,
        std::slice::from_ref(&root.id),
        &CompileOptions {
            entry_task_ids: vec![root.id.clone()],
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )
    .unwrap();
    let (run, _, channels) = store.start_run(&ws.id, plan, "human_director").await.unwrap();
    let shared_channel = channels
        .iter()
        .find(|c| c.name == "global")
        .map(|c| c.name.clone())
        .unwrap_or_else(|| format!("task:{}", leaf1.id));

    let server = LokiroMcpServer::new(
        store.clone(),
        Arc::new(WorktreeManager::new()),
        Arc::new(LeaseManager::new()),
    );

    for (aid, name) in [("agent-l1", "Leaf1"), ("agent-l2", "Leaf2"), ("agent-r", "Root")] {
        server
            .agent_register(Parameters(AgentRegisterRequest {
                workspace_id: ws.id.clone(),
                name: name.to_string(),
                provider: AgentProvider::Antigravity,
                transport: AgentTransport::McpStreamableHttp,
                model: Some("pro".to_string()),
                effort: None,
                capabilities: Vec::new(),
                metadata: None,
                agent_id: Some(aid.to_string()),
            }))
            .await
            .unwrap();
    }

    // Agent 1 claims Leaf 1 -> inspects ContextPacket -> proposes patch (approved to v2) -> posts discussion -> submits handoff
    server
        .task_claim(Parameters(TaskClaimRequest {
            workspace_id: ws.id.clone(),
            task_id: leaf1.id.clone(),
            agent_id: "agent-l1".to_string(),
            run_id: Some(run.id.clone()),
            lease_ttl_seconds: None,
        }))
        .await
        .unwrap();

    let pkt1 = parse_tool_json(
        server
            .context_get_packet(Parameters(ContextGetPacketRequest {
                workspace_id: ws.id.clone(),
                task_id: leaf1.id.clone(),
                run_id: Some(run.id.clone()),
                token_budget: None,
            }))
            .await
            .unwrap(),
    );
    assert_eq!(pkt1["pinned_docs"][0]["version"], 1);
    assert_eq!(pkt1["scoped_docs"][0]["slug"], "storage-spec");

    let prop_res = parse_tool_json(
        server
            .context_propose_patch(Parameters(ContextProposePatchRequest {
                workspace_id: ws.id.clone(),
                doc_id: "doc-pinned-1".to_string(),
                base_version: 1,
                proposed_content: "v2 pinned context updated by Leaf 1".to_string(),
                diff_summary: "Add storage invariants from Leaf 1".to_string(),
                rationale: "Downstream Root needs new storage invariants".to_string(),
                agent_id: "agent-l1".to_string(),
                task_id: Some(leaf1.id.clone()),
            }))
            .await
            .unwrap(),
    );
    let approval_id = prop_res["approval"]["id"].as_str().unwrap().to_string();
    store
        .resolve_approval(&approval_id, true, "human_director", Some("LGTM"))
        .await
        .unwrap();

    server
        .discussion_post(Parameters(DiscussionPostRequest {
            workspace_id: ws.id.clone(),
            channel_id: shared_channel.clone(),
            agent_id: "agent-l1".to_string(),
            run_id: Some(run.id.clone()),
            task_id: Some(leaf1.id.clone()),
            content: "Storage schema uses WAL v2 header".to_string(),
            reply_to_id: None,
        }))
        .await
        .unwrap();

    let h1 = parse_tool_json(
        server
            .task_submit_handoff(Parameters(TaskSubmitHandoffRequest {
                workspace_id: ws.id.clone(),
                task_id: leaf1.id.clone(),
                agent_id: "agent-l1".to_string(),
                run_id: Some(run.id.clone()),
                handoff_summary: "Leaf1 implemented WAL journal engine".to_string(),
                diff_summary: Some("crates/storage/src/wal.rs (+120)".to_string()),
                requires_approval: None,
                usage: None,
            }))
            .await
            .unwrap(),
    );
    let h1_app = h1["approval_id"].as_str().unwrap().to_string();

    // Agent 2 claims Leaf 2 and submits handoff
    server
        .task_claim(Parameters(TaskClaimRequest {
            workspace_id: ws.id.clone(),
            task_id: leaf2.id.clone(),
            agent_id: "agent-l2".to_string(),
            run_id: Some(run.id.clone()),
            lease_ttl_seconds: None,
        }))
        .await
        .unwrap();
    let h2 = parse_tool_json(
        server
            .task_submit_handoff(Parameters(TaskSubmitHandoffRequest {
                workspace_id: ws.id.clone(),
                task_id: leaf2.id.clone(),
                agent_id: "agent-l2".to_string(),
                run_id: Some(run.id.clone()),
                handoff_summary: "Leaf2 exposed HTTP endpoints".to_string(),
                diff_summary: Some("crates/api/src/routes.rs (+85)".to_string()),
                requires_approval: None,
                usage: None,
            }))
            .await
            .unwrap(),
    );
    let h2_app = h2["approval_id"].as_str().unwrap().to_string();

    // Approve both leaves -> Wave 1 unlocks Root
    store
        .resolve_approval(&h1_app, true, "human_director", Some("Verified Leaf1"))
        .await
        .unwrap();
    store
        .resolve_approval(&h2_app, true, "human_director", Some("Verified Leaf2"))
        .await
        .unwrap();

    // Agent 3 claims Root and checks ContextPacket (both with run_id and cross-run run_id=None)
    server
        .task_claim(Parameters(TaskClaimRequest {
            workspace_id: ws.id.clone(),
            task_id: root.id.clone(),
            agent_id: "agent-r".to_string(),
            run_id: Some(run.id.clone()),
            lease_ttl_seconds: None,
        }))
        .await
        .unwrap();

    for opt_run in [Some(run.id.clone()), None] {
        let root_pkt = parse_tool_json(
            server
                .context_get_packet(Parameters(ContextGetPacketRequest {
                    workspace_id: ws.id.clone(),
                    task_id: root.id.clone(),
                    run_id: opt_run.clone(),
                    token_budget: None,
                }))
                .await
                .unwrap(),
        );
        assert_eq!(root_pkt["pinned_docs"][0]["version"], 2);
        assert_eq!(
            root_pkt["pinned_docs"][0]["content"],
            "v2 pinned context updated by Leaf 1"
        );
        let handoffs = root_pkt["upstream_handoffs"].as_array().unwrap();
        assert_eq!(handoffs.len(), 2, "expected 2 upstream handoffs for {opt_run:?}: {root_pkt}");
        let uh1 = handoffs.iter().find(|u| u["task_id"] == "ctx-leaf-1").unwrap();
        let uh2 = handoffs.iter().find(|u| u["task_id"] == "ctx-leaf-2").unwrap();
        assert_eq!(uh1["edge_kind"], "artifact_handoff");
        assert_eq!(uh1["handoff_summary"], "Leaf1 implemented WAL journal engine");
        assert_eq!(uh1["diff_summary"], "crates/storage/src/wal.rs (+120)");
        assert_eq!(uh2["edge_kind"], "hard_dependency");
        assert_eq!(uh2["handoff_summary"], "Leaf2 exposed HTTP endpoints");
        assert_eq!(uh2["diff_summary"], "crates/api/src/routes.rs (+85)");
    }
}

#[tokio::test]
async fn mcp_create_subtask_enforces_git_worktree_and_conflict_channel_allows_both_parties() {
    let store = Store::in_memory().await.unwrap();
    let server = LokiroMcpServer::from_store(store.clone());
    let ws = setup_workspace(&store, "/tmp/lokiro-mcp-conflict-chan").await;

    let mut root = make_task(
        &ws.id,
        "root-human-wt",
        "Root Human Task",
        IsolationMode::SharedLock,
        ApprovalPolicy::None,
        DiscoveryPolicy::default(),
        vec!["src/**"],
    );
    root.status = TaskStatus::Ready;
    store.create_task(root).await.unwrap();

    let sub1 = parse_tool_json(
        server
            .task_create_subtask(Parameters(TaskCreateSubtaskRequest {
                workspace_id: ws.id.clone(),
                parent_task_id: "root-human-wt".to_string(),
                agent_id: "planner".to_string(),
                title: "Sub A".to_string(),
                description: "Work A".to_string(),
                priority: None,
                isolation_mode: Some(IsolationMode::SharedLock),
                write_scope: vec!["src/shared.rs".to_string()],
                read_scope: vec![],
                preferred_provider: None,
                edge_kind: None,
                metadata: None,
            }))
            .await
            .unwrap(),
    );
    assert_eq!(sub1["task"]["isolation_mode"], "git_worktree");
    let t1_id = sub1["task"]["id"].as_str().unwrap().to_string();

    let sub2 = parse_tool_json(
        server
            .task_create_subtask(Parameters(TaskCreateSubtaskRequest {
                workspace_id: ws.id.clone(),
                parent_task_id: "root-human-wt".to_string(),
                agent_id: "planner".to_string(),
                title: "Sub B".to_string(),
                description: "Work B".to_string(),
                priority: None,
                isolation_mode: None,
                write_scope: vec!["src/shared.rs".to_string()],
                read_scope: vec![],
                preferred_provider: None,
                edge_kind: None,
                metadata: None,
            }))
            .await
            .unwrap(),
    );
    assert_eq!(sub2["task"]["isolation_mode"], "git_worktree");
    let t2_id = sub2["task"]["id"].as_str().unwrap().to_string();

    let tasks = store.list_tasks(&ws.id, None).await.unwrap();
    let edges = store.list_edges(&ws.id).await.unwrap();
    let plan = compile_workflow(
        &tasks,
        &edges,
        &["root-human-wt".to_string()],
        &CompileOptions {
            entry_task_ids: vec!["root-human-wt".to_string()],
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )
    .unwrap();
    let (run, _, _) = store
        .start_run(&ws.id, plan, "human_director")
        .await
        .unwrap();

    for aid in ["ag-1", "ag-2", "ag-outsider"] {
        store
            .register_agent(lokiro_core::AgentInfo {
                id: aid.to_string(),
                workspace_id: ws.id.clone(),
                name: aid.to_string(),
                provider: AgentProvider::Mock,
                transport: AgentTransport::InProcess,
                status: lokiro_core::AgentStatus::Idle,
                capabilities: vec![],
                current_task_id: None,
                last_heartbeat_at: Utc::now(),
                metadata: json!({}),
                registered_at: Utc::now(),
            })
            .await
            .unwrap();
    }

    let conflict_ch = store
        .ensure_conflict_channel(
            &ws.id,
            &run.id,
            "conflict:sub2+sub1",
            "Joint merge conflict resolution",
            vec![t1_id.clone(), t2_id.clone()],
            40,
        )
        .await
        .unwrap();

    // Both participant tasks can post & read in the dynamic conflict:* channel
    server
        .discussion_post(Parameters(DiscussionPostRequest {
            workspace_id: ws.id.clone(),
            channel_id: conflict_ch.id.clone(),
            agent_id: "ag-1".to_string(),
            run_id: Some(run.id.clone()),
            task_id: Some(t1_id.clone()),
            content: "Keep invariant X from Sub A".to_string(),
            reply_to_id: None,
        }))
        .await
        .unwrap();

    let read_res = parse_tool_json(
        server
            .discussion_read(Parameters(DiscussionReadRequest {
                workspace_id: ws.id.clone(),
                channel_id: conflict_ch.id.clone(),
                agent_id: "ag-2".to_string(),
                run_id: Some(run.id.clone()),
                task_id: Some(t2_id.clone()),
                since: None,
                limit: None,
            }))
            .await
            .unwrap(),
    );
    assert_eq!(read_res["messages"].as_array().unwrap().len(), 1);

    // Non-participant task is still rejected
    let outsider_res = server
        .discussion_post(Parameters(DiscussionPostRequest {
            workspace_id: ws.id.clone(),
            channel_id: conflict_ch.id,
            agent_id: "ag-outsider".to_string(),
            run_id: Some(run.id),
            task_id: Some("root-human-wt".to_string()),
            content: "Should fail".to_string(),
            reply_to_id: None,
        }))
        .await;
    assert!(outsider_res.is_err());
}
