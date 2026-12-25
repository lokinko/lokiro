use super::*;
    use crate::state::{MAX_CONCURRENT_CONFLICT_RESOLUTIONS, MAX_HANDLED_APPROVALS};
    use lokiro_core::{Workspace, compile_workflow};
    use lokiro_runtime::ConflictedFileInfo;
    use std::path::PathBuf;

    fn sample_task_node(id: &str, ws_id: &str, title: &str) -> TaskNode {
        let now = Utc::now();
        TaskNode {
            id: id.to_string(), workspace_id: ws_id.to_string(), title: title.to_string(), description: "unit test task".to_string(), status: TaskStatus::Ready, priority: 10,
            isolation_mode: IsolationMode::GitWorktree, approval_policy: ApprovalPolicy::None, discovery_policy: Default::default(), write_scope: vec!["src/**".to_string()],
            read_scope: vec![], context_doc_ids: vec![], assigned_agent_id: None, preferred_provider: None, created_by_type: TaskAuthorType::Human,
            created_by_id: "human_director".to_string(), parent_task_id: None, kanban_column: "ready".to_string(), position_x: 0.0, position_y: 0.0, version: 1, metadata: json!({}), created_at: now, updated_at: now,
        }
    }

    #[test]
    fn resolve_conflict_markers_combined_dedup_semantics_and_linear_perf() {
        // 1. Cross-block preservation: lines appearing before the conflict (e.g. `return Ok(());`
        //    and `earlier_only();`) must NOT be falsely dropped from `ours`; only lines identical
        //    to current `theirs` within the same conflict block are deduplicated.
        let raw = "\
fn earlier() -> Result<(), ()> {
    earlier_only();
    return Ok(());
}
<<<<<<< HEAD
    shared_in_block();
    earlier_only();
    return Ok(());
=======
    shared_in_block();
    theirs_only();
>>>>>>> main
";
        let resolved = resolve_conflict_markers_combined(raw).expect("valid conflict markers");
        assert!(resolved.contains("theirs_only();"));
        assert_eq!(resolved.matches("shared_in_block();").count(), 1, "duplicate line inside the same conflict block should be deduplicated once");
        assert_eq!(resolved.matches("return Ok(());").count(), 2, "line appearing in an earlier unrelated block must NOT be dropped from ours: {resolved}");
        assert_eq!(resolved.matches("earlier_only();").count(), 2, "lines from earlier blocks must not suppress matching lines in ours: {resolved}");
        assert!(!resolved.contains("<<<<<<<"));
        assert!(!resolved.contains("======="));
        assert!(!resolved.contains(">>>>>>>"));

        // 2. Malformed markers are rejected cleanly.
        assert!(resolve_conflict_markers_combined("<<<<<<< HEAD\nno closing").is_none());
        assert!(resolve_conflict_markers_combined("stray\n=======\nline\n").is_none());
        assert!(resolve_conflict_markers_combined("<<<<<<< A\n<<<<<<< B\n=======\n>>>>>>> C\n").is_none());

        // 3. Large input performance check (20,000+ lines with a 10,000-line conflict block).
        let mut big = String::with_capacity(600_000);
        for i in 0..10_000 { big.push_str(&format!("prefix_line_{i}\n")); }
        big.push_str("<<<<<<< HEAD\n");
        for i in 0..5_000 { big.push_str(&format!("ours_line_{i}\n")); }
        big.push_str("shared_hunk_line\n");
        big.push_str("=======\n");
        for i in 0..5_000 { big.push_str(&format!("theirs_line_{i}\n")); }
        big.push_str("shared_hunk_line\n");
        big.push_str(">>>>>>> main\n");

        let started = std::time::Instant::now();
        let big_resolved = resolve_conflict_markers_combined(&big).expect("resolve big conflict");
        assert!(started.elapsed() < Duration::from_secs(2), "O(N) conflict merge took too long: {:?}", started.elapsed());
        assert_eq!(big_resolved.matches("shared_hunk_line").count(), 1);
        assert!(big_resolved.contains("ours_line_4999"));
        assert!(big_resolved.contains("theirs_line_4999"));
        assert!(!big_resolved.contains("<<<<<<<"));
    }

    #[test]
    fn bounded_conflict_transcript_caps_messages_bytes_and_preserves_utf8() {
        let now = Utc::now();
        let mut msgs = Vec::new();
        for i in 1..=30 {
            msgs.push(DiscussionMessage {
                id: format!("m-{i}"), channel_id: "ch-1".to_string(), workspace_id: "ws-1".to_string(), sender_id: format!("agent-{i}"), sender_name: format!("Agent{i}"),
                sender_type: SenderType::Agent, task_id: None, content: format!("消息{i:02}-{}", "中文约束内容测试".repeat(200)), reply_to_id: None, created_at: now,
            });
        }

        let transcript = format_bounded_conflict_transcript(&msgs, CONFLICT_TRANSCRIPT_MAX_MESSAGES, CONFLICT_TRANSCRIPT_MAX_TOTAL_BYTES, CONFLICT_TRANSCRIPT_MAX_MSG_BYTES);
        assert!(transcript.len() <= CONFLICT_TRANSCRIPT_MAX_TOTAL_BYTES, "transcript exceeded 12 KiB: {} bytes", transcript.len());
        assert!(transcript.contains("消息30-"), "must keep newest message");
        assert!(!transcript.contains("消息01-"), "must drop oldest messages");
        assert!(transcript.contains("... [truncated]"));
        assert!(transcript.lines().count() <= CONFLICT_TRANSCRIPT_MAX_MESSAGES);

        // Single huge message exceeding total budget still fits cleanly within max_total_bytes.
        let single_huge = vec![DiscussionMessage {
            id: "huge".to_string(), channel_id: "ch-1".to_string(), workspace_id: "ws-1".to_string(), sender_id: "ag".to_string(), sender_name: "HugeAgent".to_string(),
            sender_type: SenderType::Agent, task_id: None, content: "超大消息内容".repeat(5000), reply_to_id: None, created_at: now,
        }];
        let clipped = format_bounded_conflict_transcript(&single_huge, 12, 1024, 2048);
        assert!(clipped.len() <= 1024);
        assert!(clipped.ends_with("... [truncated]"));
    }

    #[test]
    fn synthesize_counterparty_advisory_uses_handoff_or_diff_only_when_present() {
        let task = sample_task_node("t-cp", "ws-1", "Counterparty Task");
        let files = vec!["src/lib.rs".to_string()];

        assert!(synthesize_counterparty_advisory_from_step(&task, "ag-cp", &files, None, None, None).is_none());
        assert!(synthesize_counterparty_advisory_from_step(&task, "ag-cp", &files, Some("   "), Some("\n"), Some("human hint")).is_none());

        let advisory = synthesize_counterparty_advisory_from_step(
            &task, "ag-cp", &files, Some("Keep validation check in parse()"), Some("diff --git a/src/lib.rs b/src/lib.rs"), Some("Prefer strict validation"),
        ).expect("should synthesize structured advisory");
        assert!(advisory.contains("Structured Preservation Constraints"));
        assert!(advisory.contains("Keep validation check in parse()"));
        assert!(advisory.contains("diff --git a/src/lib.rs"));
        assert!(advisory.contains("Prefer strict validation"));
    }

    #[tokio::test]
    async fn identify_counterparty_and_agent_find_latest_events_past_oldest_300() {
        let store = lokiro_store::Store::in_memory().await.unwrap();
        let now = Utc::now();
        store.create_workspace(Workspace {
                id: "ws-tl".to_string(), name: "Timeline WS".to_string(), root_path: "/tmp/ws-tl".to_string(), description: None, default_isolation: IsolationMode::GitWorktree, default_run_mode: lokiro_core::RunMode::Default, default_execution_mode: ExecutionMode::default(), antigravity_project_id: None, created_at: now, updated_at: now,
            }).await.unwrap();

        let t_old = store.create_task(sample_task_node("t-old", "ws-tl", "Old Task")).await.unwrap();
        let t_latest = store.create_task(sample_task_node("t-latest", "ws-tl", "Latest CP Task")).await.unwrap();
        let t_inc = store.create_task(sample_task_node("t-inc", "ws-tl", "Incoming Task")).await.unwrap();

        let plan = compile_workflow(
            &[t_old.clone(), t_latest.clone(), t_inc.clone()], &[], &[t_old.id.clone(), t_latest.id.clone(), t_inc.id.clone()],
            &CompileOptions { entry_task_ids: vec![t_old.id.clone(), t_latest.id.clone(), t_inc.id.clone()], include_pinned_context: true },
        ).unwrap();
        let (run, _, _) = store.start_run("ws-tl", plan, "human_director").await.unwrap();

        // Emit 310 older `worktree.merged` events so naive `list_timeline(..., Some(300))` ASC would miss #311.
        for i in 0..310 {
            store.append_audit_event("ws-tl", Some(&run.id), Some(&t_old.id), Some("ag-old"), "worktree.merged", "system", json!({ "merge_sha": format!("old-sha-{i:04}"), "changed_files": ["unrelated.rs"], })).await.unwrap();
        }

        // Emit latest task.claimed + worktree.merged past event #310.
        store.append_audit_event("ws-tl", Some(&run.id), Some(&t_latest.id), Some("ag-latest-cp"), "task.claimed", "agent:ag-latest-cp", json!({})).await.unwrap();
        store.append_audit_event("ws-tl", Some(&run.id), Some(&t_latest.id), None, "worktree.merged", "system", json!({ "merge_sha": "sha-latest-311", "changed_files": ["src/shared.rs"] })).await.unwrap();

        let details = MergeConflictDetails {
            branch: "lokiro/r/inc".to_string(), target_branch: "main".to_string(), merge_base_sha: None, target_head_sha: Some("sha-latest-311".to_string()), branch_head_sha: None,
            conflicted_files: vec![ConflictedFileInfo {
                path: "src/shared.rs".to_string(), target_commits: vec!["sha-latest-311".to_string()], conflict_excerpt: String::new(),
            }],
            raw_output: String::new(), conflict_kind: MergeConflictKind::BranchConflict, local_diff_excerpt: None,
        };

        let found = identify_conflicting_counterparty(&store, "ws-tl", &run.id, &t_inc.id, &details).await.expect("should identify latest counterparty beyond 300 older events");

        assert_eq!(found.0, t_latest.id);
        assert_eq!(found.1.as_deref(), Some("ag-latest-cp"));
        assert_eq!(found.2.as_deref(), Some("sha-latest-311"));
    }

    #[tokio::test]
    async fn in_flight_conflict_guard_key_matches_recover_run_and_caches_prune() {
        let store = lokiro_store::Store::in_memory().await.unwrap();
        let (state, _rx) = AppState::new(store);
        assert_eq!(state.conflict_resolution_semaphore.available_permits(), MAX_CONCURRENT_CONFLICT_RESOLUTIONS);

        let now = Utc::now();
        state.store.create_workspace(Workspace {
                id: "ws-rec".to_string(), name: "Recovery WS".to_string(), root_path: "/tmp/ws-rec".to_string(), description: None, default_isolation: IsolationMode::GitWorktree, default_run_mode: lokiro_core::RunMode::Default, default_execution_mode: ExecutionMode::default(), antigravity_project_id: None, created_at: now, updated_at: now,
            }).await.unwrap();
        let task = state.store.create_task(sample_task_node("t-rec", "ws-rec", "Conflict Task")).await.unwrap();
        let plan = compile_workflow(std::slice::from_ref(&task), &[], std::slice::from_ref(&task.id), &CompileOptions { entry_task_ids: vec![task.id.clone()], include_pinned_context: true }).unwrap();
        let (run, _, _) = state.store.start_run("ws-rec", plan, "human_director").await.unwrap();

        let conflict_id = "conf-active-1".to_string();
        state.store.upsert_worktree_merge_conflict(WorktreeMergeConflictRecord {
                id: conflict_id.clone(), workspace_id: "ws-rec".to_string(), run_id: run.id.clone(), incoming_task_id: task.id.clone(),
                incoming_agent_id: Some("ag-1".to_string()), counterparty_task_id: None, counterparty_agent_id: None, branch: "lokiro/r/t".to_string(),
                target_branch: "main".to_string(), worktree_path: "/tmp/wt/t".to_string(), conflicted_files: vec!["src/lib.rs".to_string()], conflict_channel_id: None,
                status: WorktreeConflictStatus::Resolving, rounds_attempted: 1, resolved_merge_sha: None, resolution_summary: None, last_error: None, created_at: now, updated_at: now, resolved_at: None,
            }).await.unwrap();

        // Mark conflict as actively in flight using canonical guard key.
        let guard_key = AppState::conflict_guard_key(&run.id, &task.id);
        state.in_flight_conflicts.lock().await.insert(guard_key.clone());

        recover_run(&state, &run.id).await.unwrap();
        let still_resolving = state.store.get_worktree_merge_conflict(&conflict_id).await.unwrap();
        assert_eq!(still_resolving.status, WorktreeConflictStatus::Resolving, "active in-flight conflict must NOT be downgraded to Escalated by recover_run");

        // Once no longer in flight, recover_run escalates the interrupted conflict for retry.
        state.in_flight_conflicts.lock().await.remove(&guard_key);
        recover_run(&state, &run.id).await.unwrap();
        let escalated = state.store.get_worktree_merge_conflict(&conflict_id).await.unwrap();
        assert_eq!(escalated.status, WorktreeConflictStatus::Escalated);

        // Verify AppState cache pruning cleans idle locks while keeping active ones and caps handled_approvals.
        let active_repo_lock = state.repo_lock(PathBuf::from("/tmp/active-repo")).await;
        let _idle_repo_lock = state.repo_lock(PathBuf::from("/tmp/idle-repo")).await;
        drop(_idle_repo_lock);

        let active_sess_lock = state.parent_session_lock("run-1".to_string(), "p-active".to_string()).await;
        let _idle_sess_lock = state.parent_session_lock("run-1".to_string(), "p-idle".to_string()).await;
        drop(_idle_sess_lock);

        for i in 0..(MAX_HANDLED_APPROVALS + 50) { assert!(state.mark_approval_handled(&format!("app-{i}")).await); }
        state.prune_idle_caches().await;

        assert_eq!(state.git_repo_locks.lock().await.len(), 1);
        assert_eq!(state.parent_session_locks.lock().await.len(), 1);
        assert_eq!(state.handled_approvals.lock().await.len(), MAX_HANDLED_APPROVALS);
        // Oldest approvals evicted; newest retained.
        assert!(!state.handled_approvals.lock().await.contains("app-0"));
        assert!(state.handled_approvals.lock().await.contains(&format!("app-{}", MAX_HANDLED_APPROVALS + 49)));
        drop(active_repo_lock);
        drop(active_sess_lock);
    }

    #[tokio::test]
    async fn shared_group_event_relay_skips_in_review_and_done_siblings() {
        let store = lokiro_store::Store::in_memory().await.unwrap();
        let now = Utc::now();
        store.create_workspace(Workspace {
                id: "ws-shared-relay".to_string(), name: "Shared Relay WS".to_string(), root_path: "/tmp/ws-shared-relay".to_string(), description: None,
                default_isolation: IsolationMode::GitWorktree, default_run_mode: lokiro_core::RunMode::Default, default_execution_mode: ExecutionMode::default(), antigravity_project_id: None, created_at: now, updated_at: now,
            }).await.unwrap();

        let make_node = |id: &str, status: TaskStatus, parent: Option<&str>| TaskNode {
            id: id.to_string(), workspace_id: "ws-shared-relay".to_string(), title: id.to_string(), description: String::new(), status, priority: 1,
            isolation_mode: IsolationMode::GitWorktree, approval_policy: ApprovalPolicy::OnComplete, discovery_policy: lokiro_core::DiscoveryPolicy::default(),
            write_scope: vec![], read_scope: vec![], context_doc_ids: vec![], assigned_agent_id: None, preferred_provider: Some(AgentProvider::Antigravity), created_by_type: if parent.is_none() { TaskAuthorType::Human } else { TaskAuthorType::Agent },
            created_by_id: if parent.is_none() { "human_director".to_string() } else { "agent".to_string() }, parent_task_id: parent.map(ToString::to_string),
            kanban_column: status.as_str().to_string(), position_x: 0.0, position_y: 0.0, version: 1, metadata: json!({}), created_at: now, updated_at: now,
        };

        let parent = store.create_task(make_node("p-shared", TaskStatus::Blocked, None)).await.unwrap();
        let c_done = store.create_task(make_node("c-done", TaskStatus::Done, Some(&parent.id))).await.unwrap();
        let c_review = store.create_task(make_node("c-review", TaskStatus::InReview, Some(&parent.id))).await.unwrap();
        let c_running = store.create_task(make_node("c-running", TaskStatus::Running, Some(&parent.id))).await.unwrap();

        let edges = vec![
            TaskEdge { id: "e-p-done".to_string(), workspace_id: "ws-shared-relay".to_string(), from_task_id: parent.id.clone(), to_task_id: c_done.id.clone(), kind: EdgeKind::HardDependency, condition: None, created_at: now },
            TaskEdge { id: "e-p-review".to_string(), workspace_id: "ws-shared-relay".to_string(), from_task_id: parent.id.clone(), to_task_id: c_review.id.clone(), kind: EdgeKind::HardDependency, condition: None, created_at: now },
            TaskEdge { id: "e-p-running".to_string(), workspace_id: "ws-shared-relay".to_string(), from_task_id: parent.id.clone(), to_task_id: c_running.id.clone(), kind: EdgeKind::HardDependency, condition: None, created_at: now },
        ];
        let plan = lokiro_core::compile_workflow(
            &[parent.clone(), c_done.clone(), c_review.clone(), c_running.clone()], &edges, &[], &CompileOptions { entry_task_ids: vec![parent.id.clone()], include_pinned_context: false },
        ).unwrap();
        assert!(is_parent_rollup_task(&plan, &parent, &[parent.clone(), c_done.clone(), c_review.clone(), c_running.clone()]));
        assert!(!is_parent_rollup_task(&plan, &c_running, &[parent.clone(), c_done.clone(), c_review.clone(), c_running.clone()]));

        let (events_tx, events_rx) = mpsc::channel(16);
        let shared_tel = Arc::new(tokio::sync::Mutex::new(RuntimeTelemetryState::new(resolve_model_telemetry(AgentProvider::Antigravity, AgentTransport::AntigravityConversation, None, None))));
        let handle = spawn_shared_group_event_relay(
            store.clone(), "ws-shared-relay".to_string(), "run-shared-1".to_string(), parent.id.clone(), vec![(c_done.id.clone(), "ag-done".to_string()), (c_review.id.clone(), "ag-review".to_string()), (c_running.id.clone(), "ag-running".to_string())],
            TelemetryRelayContext { transport: AgentTransport::AntigravityConversation, shared: shared_tel, sync_agent_metadata: false, job_ids: vec![] }, events_rx,
        );

        events_tx.send(AdapterEvent::Progress { step_id: "step-shared-1".to_string(), percent: Some(50), message: "Sibling still executing".to_string() }).await.unwrap();
        events_tx.send(AdapterEvent::ConversationState {
                step_id: "step-shared-1".to_string(), conversation_id: "conv-shared-1".to_string(), provider: AgentProvider::Antigravity,
                model: Some("gemini-pro".to_string()), run_state: "RUN_STATE_RUNNING".to_string(), summary: Some("Working on c-running".to_string()),
            }).await.unwrap();
        drop(events_tx);
        handle.await.unwrap();

        let timeline = store.list_timeline("ws-shared-relay", None, None, None, Some(100)).await.unwrap();
        let has_event_for = |tid: &str, et: &str| { timeline.iter().any(|ev| ev.task_id.as_deref() == Some(tid) && ev.event_type == et) };

        assert!(has_event_for("c-running", "task.progress"));
        assert!(has_event_for("c-running", "task.conversation_state"));
        assert!(!has_event_for("c-done", "task.progress") && !has_event_for("c-done", "task.conversation_state"), "done sibling must not be overwritten by shared group events");
        assert!(!has_event_for("c-review", "task.progress") && !has_event_for("c-review", "task.conversation_state"), "in_review sibling must not be overwritten by shared group events");
    }

    #[tokio::test]
    async fn enrich_workspace_exec_metadata_and_auto_writeback_project_id() {
        let store = lokiro_store::Store::in_memory().await.unwrap();
        let (state, _rx) = AppState::new(store);
        *state.antigravity_session_override.write().await =
            Some(crate::state::AntigravitySessionOverride { ls_base_url: None, csrf_token: None, host_project_id: Some("proj-lokiro-host".to_string()), host_workspace_root: Some(r"D:\Users\Desktop\home\code\coding_space\lokiro".to_string()), local_discovery_paths: None });

        let now = Utc::now();
        state.store.create_workspace(Workspace {
                id: "ws-beluga".to_string(), name: "beluga-claw".to_string(), root_path: r"D:\Users\Desktop\home\code\coding_space".to_string(), description: None,
                default_isolation: IsolationMode::GitWorktree, default_run_mode: lokiro_core::RunMode::Default, default_execution_mode: ExecutionMode::default(), antigravity_project_id: None, created_at: now, updated_at: now,
            }).await.unwrap();

        // Connector profile fallback when workspace.antigravity_project_id is None
        state.store.create_connector_profile(lokiro_core::ConnectorProfile {
                id: "prof-agy-1".to_string(), workspace_id: "ws-beluga".to_string(), name: "AGY Beluga".to_string(), provider: AgentProvider::Antigravity,
                transport: AgentTransport::AntigravityConversation, model: None, effort: None, roles: vec![], mcp_server_name: "lokiro".to_string(), custom_mcp_url: None,
                extra_config: json!({ "antigravity_project_id": "proj-from-profile" }), enabled: true, created_at: now, updated_at: now,
            }).await.unwrap();

        let mut meta = json!({});
        let resolved = enrich_workspace_exec_metadata(&state, &mut meta, "ws-beluga", Path::new(r"D:\Users\Desktop\home\code\coding_space")).await;
        assert_eq!(resolved, PathBuf::from("D:/Users/Desktop/home/code/coding_space"));
        assert_eq!(meta["workspace_name"], "beluga-claw");
        assert_eq!(meta["workspace_root"], "D:/Users/Desktop/home/code/coding_space");
        assert_eq!(meta["host_workspace_root"], "D:/Users/Desktop/home/code/coding_space/lokiro");
        assert_eq!(meta["antigravity_project_id"], "proj-from-profile");

        // Record auto-resolved LS match outcome -> writes back to workspaces.antigravity_project_id
        let outcome = lokiro_runtime::ExecutionOutcome {
            step_id: "step-1".to_string(), summary: "Done".to_string(), changed_files: vec![],
            raw_output: Some(json!({
                "conversation_id": "conv-auto-1", "project_id": "proj-beluga-ls", "project_resolution_source": "ls_project_match", "returned_project_id": "proj-beluga-ls",
                "project_mismatch": false, "workspace_root": "D:/Users/Desktop/home/code/coding_space", "host_workspace_root": "D:/Users/Desktop/home/code/coding_space/lokiro",
            })),
            usage: None, completed_at: Utc::now(),
        };
        record_antigravity_project_outcome(&state, "ws-beluga", None, None, Some("ag-1"), "executing", &outcome).await;

        let updated_ws = state.store.get_workspace("ws-beluga").await.unwrap();
        assert_eq!(updated_ws.antigravity_project_id.as_deref(), Some("proj-beluga-ls"));

        // Now workspace.antigravity_project_id takes priority over profile fallback
        let mut meta2 = json!({});
        let _ = enrich_workspace_exec_metadata(&state, &mut meta2, "ws-beluga", Path::new(r"D:\Users\Desktop\home\code\coding_space")).await;
        assert_eq!(meta2["antigravity_project_id"], "proj-beluga-ls");

        // Verify audit events were recorded
        let timeline = state.store.list_timeline("ws-beluga", None, None, None, Some(50)).await.unwrap();
        assert!(timeline.iter().any(|ev| ev.event_type == "antigravity.project_resolved"));
        assert!(timeline.iter().any(|ev| ev.event_type == "workspace.antigravity_project_bound"));
    }

    #[tokio::test]
    async fn deferred_redispatch_triggers_run_resumed_only_when_in_flight() {
        let store = lokiro_store::Store::in_memory().await.unwrap();
        let (state, mut cmd_rx) = AppState::new(store);
        assert!(!state.mark_step_deferred_if_in_flight("run-1", "task-a").await);
        state.in_flight_steps.lock().await.insert(("run-1".to_string(), "task-a".to_string()));
        state.in_flight_steps.lock().await.insert(("run-1".to_string(), "task-b".to_string()));
        assert!(state.mark_step_deferred_if_in_flight("run-1", "task-a").await);
        assert!(state.mark_step_deferred_if_in_flight("run-1", "task-b").await);
        state.finish_in_flight_steps(&[("run-1".to_string(), "task-a".to_string()), ("run-1".to_string(), "task-b".to_string())]).await;
        assert!(state.in_flight_steps.lock().await.is_empty());
        assert!(state.deferred_redispatch_steps.lock().await.is_empty());
        match cmd_rx.try_recv() {
            Ok(OrchestratorCommand::RunResumed { run_id }) => assert_eq!(run_id, "run-1"),
            other => panic!("expected single RunResumed for run-1, got {other:?}"),
        }
        assert!(cmd_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn handle_audit_event_defers_in_flight_step_on_task_updated_ready_and_run_resumed() {
        let store = lokiro_store::Store::in_memory().await.unwrap();
        let (state, mut cmd_rx) = AppState::new(store);
        let now = Utc::now();

        state.store.create_workspace(Workspace {
            id: "ws-defer".into(), name: "Defer WS".into(), root_path: "/tmp/defer-ws".into(),
            description: None, default_isolation: IsolationMode::SharedLock, default_run_mode: lokiro_core::RunMode::Default, default_execution_mode: ExecutionMode::default(), antigravity_project_id: None,
            created_at: now, updated_at: now,
        }).await.unwrap();

        let task = state.store.create_task(sample_task_node("t-defer", "ws-defer", "Defer Task")).await.unwrap();
        let plan = compile_workflow(std::slice::from_ref(&task), &[], std::slice::from_ref(&task.id), &CompileOptions {
            entry_task_ids: vec![task.id.clone()], include_pinned_context: true,
        }).unwrap();
        let (run, _, _) = state.store.start_run("ws-defer", plan, "human_director").await.unwrap();
        ensure_run_runtime_state(&state.store, &run.id, "ws-defer", RunDispatchMode::Mock).await.unwrap();

        // 1. task.updated -> status=ready while step is still in_flight_steps must defer & trigger RunResumed on finish.
        let key = (run.id.clone(), task.id.clone());
        state.in_flight_steps.lock().await.insert(key.clone());

        handle_audit_event(&state, AuditEvent {
            seq: 1, id: "ev-1".into(), workspace_id: "ws-defer".into(), run_id: Some(run.id.clone()), task_id: Some(task.id.clone()),
            agent_id: None, event_type: "task.updated".into(), actor: "system".into(),
            payload: json!({ "status": "ready" }), created_at: now,
        }).await;

        assert!(state.deferred_redispatch_steps.lock().await.contains(&key));
        state.finish_in_flight_steps(std::slice::from_ref(&key)).await;
        match cmd_rx.try_recv() {
            Ok(OrchestratorCommand::RunResumed { run_id }) => assert_eq!(run_id, run.id),
            other => panic!("expected RunResumed after task.updated ready, got {other:?}"),
        }

        // 2. run.resumed (without task_id) while step is Ready & in_flight_steps must also defer & trigger RunResumed.
        state.in_flight_steps.lock().await.insert(key.clone());
        handle_audit_event(&state, AuditEvent {
            seq: 2, id: "ev-2".into(), workspace_id: "ws-defer".into(), run_id: Some(run.id.clone()), task_id: None,
            agent_id: None, event_type: "run.resumed".into(), actor: "human_director".into(),
            payload: json!({ "status": "running" }), created_at: now,
        }).await;

        assert!(state.deferred_redispatch_steps.lock().await.contains(&key));
        state.finish_in_flight_steps(std::slice::from_ref(&key)).await;
        match cmd_rx.try_recv() {
            Ok(OrchestratorCommand::RunResumed { run_id }) => assert_eq!(run_id, run.id),
            other => panic!("expected RunResumed after run.resumed, got {other:?}"),
        }

        // 3. run.resumed (with task_id, e.g. continue_with_supplement) & command RunResumed helper also defer.
        state.in_flight_steps.lock().await.insert(key.clone());
        handle_audit_event(&state, AuditEvent {
            seq: 3, id: "ev-3".into(), workspace_id: "ws-defer".into(), run_id: Some(run.id.clone()), task_id: Some(task.id.clone()),
            agent_id: None, event_type: "run.resumed".into(), actor: "human_director".into(),
            payload: json!({ "status": "running", "reason": "continue_with_supplement" }), created_at: now,
        }).await;
        assert!(state.deferred_redispatch_steps.lock().await.contains(&key));
        state.finish_in_flight_steps(std::slice::from_ref(&key)).await;
        match cmd_rx.try_recv() {
            Ok(OrchestratorCommand::RunResumed { run_id }) => assert_eq!(run_id, run.id),
            other => panic!("expected RunResumed after run.resumed with task_id, got {other:?}"),
        }

        // 4. When dispatch mode is None, task.updated must not mark deferred.
        state.store.upsert_run_runtime_state(RunRuntimeState {
            run_id: run.id.clone(), workspace_id: "ws-defer".into(), dispatch_mode: RunDispatchMode::None,
            decomposing: false, override_provider: None, override_model: None, override_effort: None,
            recovery_attempts: 0, last_error: None, updated_at: Utc::now(),
        }).await.unwrap();
        state.in_flight_steps.lock().await.insert(key.clone());
        handle_audit_event(&state, AuditEvent {
            seq: 4, id: "ev-4".into(), workspace_id: "ws-defer".into(), run_id: Some(run.id.clone()), task_id: Some(task.id.clone()),
            agent_id: None, event_type: "task.updated".into(), actor: "system".into(),
            payload: json!({ "status": "ready" }), created_at: now,
        }).await;
        assert!(!state.deferred_redispatch_steps.lock().await.contains(&key));
        state.finish_in_flight_steps(std::slice::from_ref(&key)).await;
        assert!(cmd_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn spawn_orchestrator_run_resumed_defers_in_flight_step_and_redispatches() {
        let store = lokiro_store::Store::in_memory().await.unwrap();
        let (state, cmd_rx) = AppState::new(store);
        let orch = spawn_orchestrator(state.clone(), cmd_rx);
        let now = Utc::now();

        state.store.create_workspace(Workspace {
            id: "ws-cmd-res".into(), name: "Cmd Resume WS".into(), root_path: "/tmp/cmd-res-ws".into(),
            description: None, default_isolation: IsolationMode::SharedLock, default_run_mode: lokiro_core::RunMode::Default, default_execution_mode: ExecutionMode::default(), antigravity_project_id: None,
            created_at: now, updated_at: now,
        }).await.unwrap();

        let task = state.store.create_task(sample_task_node("t-cmd-res", "ws-cmd-res", "Resume Task")).await.unwrap();
        let plan = compile_workflow(std::slice::from_ref(&task), &[], std::slice::from_ref(&task.id), &CompileOptions {
            entry_task_ids: vec![task.id.clone()], include_pinned_context: true,
        }).unwrap();
        let (run, _, _) = state.store.start_run("ws-cmd-res", plan, "human_director").await.unwrap();
        ensure_run_runtime_state(&state.store, &run.id, "ws-cmd-res", RunDispatchMode::Mock).await.unwrap();

        let key = (run.id.clone(), task.id.clone());
        state.in_flight_steps.lock().await.insert(key.clone());

        state.orchestrator_tx.send(OrchestratorCommand::RunResumed { run_id: run.id.clone() }).await.unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !state.deferred_redispatch_steps.lock().await.contains(&key) {
            assert!(tokio::time::Instant::now() < deadline, "timed out waiting for OrchestratorCommand::RunResumed to mark deferred");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // Release the simulated in-flight step -> triggers deferred RunResumed -> mock worker executes leaf into WaitingApproval.
        state.finish_in_flight_steps(std::slice::from_ref(&key)).await;
        let deadline2 = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let cur_run = state.store.get_run(&run.id).await.unwrap();
            if cur_run.status == lokiro_core::RunStatus::WaitingApproval { break; }
            assert!(tokio::time::Instant::now() < deadline2, "timed out waiting for deferred RunResumed dispatch (status={:?})", cur_run.status);
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(state.store.get_task(&task.id).await.unwrap().status, TaskStatus::InReview);
        orch.abort();
    }

    #[tokio::test]
    async fn coalesced_dispatch_single_flight_merges_bursts_without_dropping_triggers() {
        let store = lokiro_store::Store::in_memory().await.unwrap();
        let (state, mut cmd_rx) = AppState::new(store);

        // 1. First caller owns the single-flight slot; 15 concurrent burst triggers coalesce into a single trailing rerun.
        let mut owner = state
            .try_begin_coalesced_dispatch("run-sf", false, None, "initial")
            .expect("first caller must acquire single-flight guard");

        for i in 0..15 {
            let needs_advance = i == 7;
            let ws = (i == 7).then_some("ws-sf");
            assert!(
                state.try_begin_coalesced_dispatch("run-sf", needs_advance, ws, &format!("burst-{i}")).is_none(),
                "concurrent trigger {i} must coalesce while pass 1 is active"
            );
        }

        // First finish_or_take_next yields ONE coalesced trailing pass preserving advance=true & ws-sf.
        let next = owner.finish_or_take_next().expect("coalesced rerun must not be dropped");
        assert!(next.0, "pending_advance must be OR-preserved across coalesced burst");
        assert_eq!(next.1.as_deref(), Some("ws-sf"));
        assert_eq!(next.2, "burst-14");

        // Second finish_or_take_next releases the slot and cleans up the map entry.
        assert!(owner.finish_or_take_next().is_none());
        assert!(state.run_dispatch_coalesce.lock().unwrap().is_empty());

        // 2. Cancellation/drop safety: dropping an active guard while a trigger coalesced re-queues RunResumed.
        {
            let _aborted_owner = state
                .try_begin_coalesced_dispatch("run-drop", false, None, "pass-1")
                .expect("acquire guard");
            assert!(state.try_begin_coalesced_dispatch("run-drop", true, Some("ws-drop"), "pass-2").is_none());
        }
        assert!(state.run_dispatch_coalesce.lock().unwrap().is_empty());
        match cmd_rx.try_recv() {
            Ok(OrchestratorCommand::RunResumed { run_id }) => assert_eq!(run_id, "run-drop"),
            other => panic!("expected RunResumed recovery on dropped coalesced guard, got {other:?}"),
        }

        // 3. prune_idle_caches cleans up non-active entries without touching active ones.
        {
            let mut map = state.run_dispatch_coalesce.lock().unwrap();
            map.insert("stale-run".to_string(), crate::state::RunDispatchCoalesceEntry::default());
        }
        state.prune_idle_caches().await;
        assert!(!state.run_dispatch_coalesce.lock().unwrap().contains_key("stale-run"));
    }

    #[tokio::test]
    async fn spawn_orchestrator_stays_responsive_and_guards_watchdog_reentrancy() {
        let store = lokiro_store::Store::in_memory().await.unwrap();
        let (state, cmd_rx) = AppState::new(store);

        // Watchdog anti-reentrancy guard prevents overlapping ticks and releases cleanly.
        assert!(state.try_begin_watchdog_tick());
        assert!(!state.try_begin_watchdog_tick(), "overlapping watchdog tick must be rejected");
        state.end_watchdog_tick();
        assert!(state.try_begin_watchdog_tick());
        state.end_watchdog_tick();

        let orch = spawn_orchestrator(state.clone(), cmd_rx);
        let now = Utc::now();
        state.store.create_workspace(Workspace {
            id: "ws-resp".into(), name: "Resp WS".into(), root_path: "/tmp/resp-ws".into(),
            description: None, default_isolation: IsolationMode::SharedLock, default_run_mode: lokiro_core::RunMode::Default, default_execution_mode: ExecutionMode::default(), antigravity_project_id: None,
            created_at: now, updated_at: now,
        }).await.unwrap();

        let task = state.store.create_task(sample_task_node("t-resp", "ws-resp", "Responsive Task")).await.unwrap();
        let plan = compile_workflow(std::slice::from_ref(&task), &[], std::slice::from_ref(&task.id), &CompileOptions {
            entry_task_ids: vec![task.id.clone()], include_pinned_context: true,
        }).unwrap();
        let (run, _, _) = state.store.start_run("ws-resp", plan, "human_director").await.unwrap();
        ensure_run_runtime_state(&state.store, &run.id, "ws-resp", RunDispatchMode::Mock).await.unwrap();

        // Emit a burst of non-actionable progress events alongside a RunResumed command; the main
        // select! loop must stay responsive and dispatch the run cleanly without lagging/blocking.
        for i in 0..40 {
            let _ = state.store.append_audit_event(
                "ws-resp", Some(&run.id), Some(&task.id), None, "task.progress", "system",
                json!({ "percent": i, "message": format!("progress {i}") }),
            ).await;
        }
        state.orchestrator_tx.send(OrchestratorCommand::RunResumed { run_id: run.id.clone() }).await.unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let cur = state.store.get_run(&run.id).await.unwrap();
            if cur.status == lokiro_core::RunStatus::WaitingApproval { break; }
            assert!(tokio::time::Instant::now() < deadline, "orchestrator failed to process command promptly (status={:?})", cur.status);
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        orch.abort();
    }

    #[tokio::test]
    async fn leaf_detection_skips_list_tasks_and_relay_dedups_job_updates_and_drops_terminal_siblings() {
        let store = lokiro_store::Store::in_memory().await.unwrap();
        let now = Utc::now();
        store.create_workspace(Workspace {
            id: "ws-relay".into(), name: "Relay WS".into(), root_path: "/tmp/relay-ws".into(),
            description: None, default_isolation: IsolationMode::SharedLock, default_run_mode: lokiro_core::RunMode::Default, default_execution_mode: ExecutionMode::default(), antigravity_project_id: None,
            created_at: now, updated_at: now,
        }).await.unwrap();

        let parent = store.create_task(sample_task_node("p-rel", "ws-relay", "Parent")).await.unwrap();
        let mut child1 = sample_task_node("c1-rel", "ws-relay", "Child 1");
        child1.parent_task_id = Some("p-rel".into());
        let mut child2 = sample_task_node("c2-rel", "ws-relay", "Child 2");
        child2.parent_task_id = Some("p-rel".into());
        let child1 = store.create_task(child1).await.unwrap();
        let child2 = store.create_task(child2).await.unwrap();
        for cid in ["c1-rel", "c2-rel"] {
            store.create_edge(lokiro_core::TaskEdge {
                id: format!("e-{cid}"), workspace_id: "ws-relay".into(), from_task_id: "p-rel".into(),
                to_task_id: cid.into(), kind: EdgeKind::HardDependency, condition: None, created_at: now,
            }).await.unwrap();
        }
        let tasks = store.list_tasks("ws-relay", None).await.unwrap();
        let edges = store.list_edges("ws-relay").await.unwrap();
        let plan = compile_workflow(&tasks, &edges, &["p-rel".into()], &CompileOptions {
            entry_task_ids: vec!["p-rel".into()], include_pinned_context: true,
        }).unwrap();

        // 1. Leaf fast-path predicate identifies leaves directly from compiled_plan without needing list_tasks.
        assert!(is_known_leaf_in_plan(&plan, "c1-rel"));
        assert!(is_known_leaf_in_plan(&plan, "c2-rel"));
        assert!(!is_known_leaf_in_plan(&plan, "p-rel"));
        assert!(is_parent_rollup_task(&plan, &parent, &tasks));
        assert!(!is_parent_rollup_task(&plan, &child1, &[]));

        // 2. relay_conversation_state_updates skips redundant runtime_jobs UPDATE when (conversation_id, effective_model) is unchanged.
        let (run, _, _) = store.start_run("ws-relay", plan, "human_director").await.unwrap();
        let job = store.create_runtime_job(RuntimeJob {
            id: String::new(), workspace_id: "ws-relay".into(), run_id: Some(run.id.clone()), task_id: "c1-rel".into(),
            job_kind: RuntimeJobKind::Step, status: RuntimeJobStatus::Running, provider: Some(AgentProvider::Antigravity),
            transport: Some(AgentTransport::AntigravityConversation), agent_id: Some("ag-c1".into()),
            conversation_id: None, model: Some("pro".into()), effort: None, attempt_count: 1, last_error: None,
            payload_json: json!({}), started_at: now, updated_at: now, finished_at: None,
        }).await.unwrap();

        let tel_spec = resolve_model_telemetry(AgentProvider::Antigravity, AgentTransport::AntigravityConversation, Some("pro".into()), None);
        let shared_tel = Arc::new(tokio::sync::Mutex::new(RuntimeTelemetryState::new(tel_spec)));
        let relay_ctx = TelemetryRelayContext {
            transport: AgentTransport::AntigravityConversation,
            shared: shared_tel,
            sync_agent_metadata: false,
            job_ids: vec![job.id.clone()],
        };

        // First call sets conversation_id -> updates runtime_jobs.
        relay_conversation_state_updates(
            &store, "ws-relay", Some(&run.id), &[], &relay_ctx, &[], "conv-dedup-1", AgentProvider::Antigravity, Some("pro"),
        ).await;
        let after_first = store.find_latest_runtime_job_for_task("ws-relay", "c1-rel", Some(RuntimeJobKind::Step)).await.unwrap().unwrap();
        assert_eq!(after_first.conversation_id.as_deref(), Some("conv-dedup-1"));
        let ts_after_first = after_first.updated_at;

        tokio::time::sleep(Duration::from_millis(20)).await;
        // Second call with identical (conversation_id, model) -> must NOT rewrite runtime_jobs.updated_at!
        relay_conversation_state_updates(
            &store, "ws-relay", Some(&run.id), &[], &relay_ctx, &[], "conv-dedup-1", AgentProvider::Antigravity, Some("pro"),
        ).await;
        let after_same = store.find_latest_runtime_job_for_task("ws-relay", "c1-rel", Some(RuntimeJobKind::Step)).await.unwrap().unwrap();
        assert_eq!(after_same.updated_at, ts_after_first, "unchanged (conversation_id, model) must skip runtime_jobs UPDATE");

        tokio::time::sleep(Duration::from_millis(20)).await;
        // Third call with resolved model change -> MUST update runtime_jobs.
        relay_conversation_state_updates(
            &store, "ws-relay", Some(&run.id), &[], &relay_ctx, &[], "conv-dedup-1", AgentProvider::Antigravity, Some("gemini-pro-orchestrator-neon"),
        ).await;
        let after_model_change = store.find_latest_runtime_job_for_task("ws-relay", "c1-rel", Some(RuntimeJobKind::Step)).await.unwrap().unwrap();
        assert_eq!(after_model_change.model.as_deref(), Some("gemini-pro-orchestrator-neon"));
        assert!(after_model_change.updated_at > ts_after_first);

        // 3. Shared-group relay drops a sibling locally once it reaches a terminal state (Conflict) while continuing active siblings.
        for (aid, tid) in [("ag-c1", "c1-rel"), ("ag-c2", "c2-rel")] {
            store.register_agent(AgentInfo {
                id: aid.into(), workspace_id: "ws-relay".into(), name: aid.into(), provider: AgentProvider::Antigravity,
                transport: AgentTransport::AntigravityConversation, status: AgentStatus::Idle, capabilities: vec![],
                current_task_id: None, last_heartbeat_at: now, metadata: json!({}), registered_at: now,
            }).await.unwrap();
            store.claim_task_atomic("ws-relay", Some(&run.id), tid, aid, Some(120)).await.unwrap();
        }
        // Hand off c1-rel to InReview so progress updates return Conflict and evict c1-rel from active_siblings.
        store.submit_task_handoff("ws-relay", Some(&run.id), "c1-rel", "ag-c1", "done c1", None, true).await.unwrap();

        let (tx, rx) = mpsc::channel(16);
        let relay_handle = spawn_shared_group_event_relay(
            store.clone(), "ws-relay".into(), run.id.clone(), "p-rel".into(),
            vec![("c1-rel".into(), "ag-c1".into()), ("c2-rel".into(), "ag-c2".into())],
            relay_ctx, rx,
        );
        tx.send(AdapterEvent::Progress { step_id: "s".into(), percent: Some(30), message: "tick 1".into() }).await.unwrap();
        tx.send(AdapterEvent::Progress { step_id: "s".into(), percent: Some(60), message: "tick 2".into() }).await.unwrap();
        drop(tx);
        relay_handle.await.unwrap();

        let all_events = store.list_timeline("ws-relay", Some(&run.id), None, None, Some(200)).await.unwrap();
        let c1_progress = all_events.iter().filter(|e| e.event_type == "task.progress" && e.task_id.as_deref() == Some("c1-rel")).count();
        let c2_progress = all_events.iter().filter(|e| e.event_type == "task.progress" && e.task_id.as_deref() == Some("c2-rel")).count();
        assert_eq!(c1_progress, 0);
        assert_eq!(c2_progress, 2);
        let _ = child2;
    }

    #[tokio::test]
    async fn max_parallel_steps_caps_concurrent_live_dispatch_and_auto_resumes_on_release() {
        let store = lokiro_store::Store::in_memory().await.unwrap();
        let (state_raw, mut cmd_rx) = AppState::new(store);
        let state = state_raw.with_max_parallel_steps(2);
        let now = Utc::now();

        state.store.create_workspace(Workspace {
            id: "ws-cap".into(), name: "Cap WS".into(), root_path: "/tmp/cap-ws".into(),
            description: None, default_isolation: IsolationMode::SharedLock, default_run_mode: lokiro_core::RunMode::Default, default_execution_mode: ExecutionMode::default(), antigravity_project_id: None,
            created_at: now, updated_at: now,
        }).await.unwrap();

        let mut tasks = Vec::new();
        for i in 1..=4 {
            let mut t = sample_task_node(&format!("t-cap-{i}"), "ws-cap", &format!("Cap Task {i}"));
            // Claude provider uses MCP pull fallback in dispatch_live_run, keeping step fast & deterministic,
            // while pre-populating 2 occupied slots tests throttling cleanly before spawning workers.
            t.preferred_provider = Some(AgentProvider::Mock);
            t.write_scope = vec![format!("src/cap_{i}.rs")];
            tasks.push(state.store.create_task(t).await.unwrap());
        }
        let ids: Vec<String> = tasks.iter().map(|t| t.id.clone()).collect();
        let plan = compile_workflow(&tasks, &[], &ids, &CompileOptions {
            entry_task_ids: ids.clone(), include_pinned_context: true,
        }).unwrap();
        let (run, _, _) = state.store.start_run("ws-cap", plan, "human_director").await.unwrap();
        ensure_run_runtime_state(&state.store, &run.id, "ws-cap", RunDispatchMode::Live).await.unwrap();

        // Pre-occupy 2 in-flight slots (matching max_parallel_steps=2): dispatch_live_run must NOT spawn any more
        // and must mark `run.id` as capacity-throttled.
        let hold1 = (run.id.clone(), "t-cap-1".to_string());
        let hold2 = (run.id.clone(), "t-cap-2".to_string());
        {
            let mut in_flight = state.in_flight_steps.lock().await;
            in_flight.insert(hold1.clone());
            in_flight.insert(hold2.clone());
        }
        dispatch_live_run(&state, &run.id).await.unwrap();
        assert_eq!(state.in_flight_steps.lock().await.len(), 2, "dispatch_live_run must respect max_parallel_steps=2");
        assert!(state.throttled_dispatch_runs.lock().await.contains(&run.id), "run must be recorded as throttled");

        // Releasing one slot drops in_flight below max_parallel_steps and automatically emits RunResumed.
        state.finish_in_flight_steps(std::slice::from_ref(&hold1)).await;
        assert!(!state.throttled_dispatch_runs.lock().await.contains(&run.id));
        match cmd_rx.try_recv() {
            Ok(OrchestratorCommand::RunResumed { run_id }) => assert_eq!(run_id, run.id),
            other => panic!("expected automatic RunResumed upon releasing capacity slot, got {other:?}"),
        }

        // Release remaining held slot and verify end-to-end auto-redispatch completes all 4 tasks under cap=2.
        state.finish_in_flight_steps(std::slice::from_ref(&hold2)).await;
        let orch = spawn_orchestrator(state.clone(), cmd_rx);
        state.orchestrator_tx.send(OrchestratorCommand::RunResumed { run_id: run.id.clone() }).await.unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let steps = state.store.list_run_steps(&run.id).await.unwrap();
            if steps.iter().all(|s| s.status == TaskStatus::InReview) { break; }
            assert!(tokio::time::Instant::now() < deadline, "timed out waiting for all 4 throttled tasks to finish: {steps:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        orch.abort();
    }

    #[test]
    fn arch_map_prioritizes_production_files_fixes_mcp_quick_ref_and_builds_scoped_hints() {
        let tmp_dir = std::env::temp_dir().join(format!("lokiro-arch-hints-{}", Uuid::new_v4()));
        let prod_dir = tmp_dir.join("crates/demo/src/sub");
        let test_dir = tmp_dir.join("crates/demo/tests");
        std::fs::create_dir_all(&prod_dir).unwrap();
        std::fs::create_dir_all(&test_dir).unwrap();

        std::fs::write(tmp_dir.join("crates/demo/src/lib.rs"), "//! Demo core library.\npub mod sub;\n").unwrap();
        let prod_body = format!(
            "pub struct BudgetEngine {{}}\npub fn compute_slice() {{}}\n{}\n",
            "// prod line\n".repeat(120)
        );
        std::fs::write(prod_dir.join("engine.rs"), &prod_body).unwrap();
        // Huge 4000-line test file must NOT crowd out production source files in primary Hot Files list
        std::fs::write(test_dir.join("giant_integration.rs"), "// test line\n".repeat(4000)).unwrap();

        let map1 = build_or_get_workspace_arch_map(&tmp_dir);
        assert!(map1.contains("crates/demo/src/sub/engine.rs"));
        // Production file must appear BEFORE the Test Suites summary
        let prod_pos = map1.find("crates/demo/src/sub/engine.rs").expect("prod file in arch map");
        let test_pos = map1.find("Test Suites:").expect("test suites summary line");
        assert!(prod_pos < test_pos, "production files must be listed before test suites:\n{map1}");

        // Verify corrected MCP Quick-Ref parameter signatures aligned with `lokiro-mcp/src/tools.rs`
        assert!(map1.contains("context_propose_patch(workspace_id, doc_id, base_version, proposed_content, diff_summary, rationale, agent_id, task_id?)"));
        assert!(map1.contains("peer_discover(workspace_id, agent_id, task_id?, run_id?)"));
        assert!(map1.contains("discussion_read(workspace_id, channel_id, agent_id, run_id?, task_id?)"));
        assert!(map1.contains("discussion_post(workspace_id, channel_id, agent_id, content, run_id?, task_id?)"));

        // Nested subdir modification invalidates cache fingerprint
        std::fs::write(prod_dir.join("new_module.rs"), "pub fn newly_added() {}\n".repeat(250)).unwrap();
        let map2 = build_or_get_workspace_arch_map(&tmp_dir);
        assert!(map2.contains("crates/demo/src/sub/new_module.rs"), "nested file creation must invalidate arch-map cache:\n{map2}");

        // Scoped file hints extract line counts and top-level symbol anchors
        let hints = build_scoped_file_hints(
            &tmp_dir,
            &["crates/demo/src/sub/engine.rs".to_string()],
            &["crates/demo/src/lib.rs".to_string()],
            320,
        );
        assert!(hints.contains("## Scoped File Hints"));
        assert!(hints.contains("crates/demo/src/sub/engine.rs"));
        assert!(hints.contains("struct BudgetEngine (L1)"));
        assert!(hints.contains("fn compute_slice (L2)"));
        assert!(hints.contains("crates/demo/src/lib.rs"));
        assert!(estimate_tokens(&hints) <= 320);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn parent_rollup_prompt_deduplicates_child_handoffs_bounds_output_and_omits_duplicate_mcp_url() {
        let store = lokiro_store::Store::in_memory().await.unwrap();
        let (state, _rx) = AppState::new(store);
        let now = Utc::now();
        let ws_id = "44b13fa6-6df1-46a7-8768-0955d21c8f7d";

        state.store.create_workspace(Workspace {
            id: ws_id.to_string(), name: "Rollup WS".to_string(), root_path: "/tmp/rollup-ws".to_string(),
            description: None, default_isolation: IsolationMode::GitWorktree, default_run_mode: lokiro_core::RunMode::Default, default_execution_mode: ExecutionMode::default(), antigravity_project_id: None, created_at: now, updated_at: now,
        }).await.unwrap();

        let parent = state.store.create_task(sample_task_node("parent-rollup", ws_id, "Parent Rollup")).await.unwrap();
        let mut child = sample_task_node("child-1", ws_id, "Child Leaf");
        child.parent_task_id = Some(parent.id.clone());
        child.created_by_type = TaskAuthorType::Agent;
        child.status = TaskStatus::Ready;
        let child = state.store.create_task(child).await.unwrap();

        let edge = TaskEdge {
            id: "edge-p-c".to_string(), workspace_id: ws_id.to_string(),
            from_task_id: parent.id.clone(), to_task_id: child.id.clone(),
            kind: EdgeKind::HardDependency, condition: None, created_at: now,
        };
        state.store.create_edge(edge.clone()).await.unwrap();

        let plan = compile_workflow(
            &[parent.clone(), child.clone()], &[edge], std::slice::from_ref(&parent.id),
            &CompileOptions { entry_task_ids: vec![parent.id.clone()], include_pinned_context: true },
        ).unwrap();
        let (run, _, _) = state.store.start_run(ws_id, plan.clone(), "human_director").await.unwrap();

        // Seed huge handoff & diff on child step
        let huge_handoff = format!("Lokiro Workspace `{ws_id}` | MCP Server URL: `http://127.0.0.1:7420/mcp`\nUNIQUE_CHILD_SUMMARY_TOKEN {}", "detail ".repeat(1200));
        let huge_diff = format!("UNIQUE_CHILD_DIFF_TOKEN {}", "+line\n".repeat(1200));
        state.store.register_agent(AgentInfo {
            id: "ag-child".to_string(), workspace_id: ws_id.to_string(), name: "Child Worker".to_string(),
            provider: AgentProvider::Mock, transport: AgentTransport::InProcess, status: AgentStatus::Idle,
            capabilities: vec![], current_task_id: None, last_heartbeat_at: now, metadata: json!({}), registered_at: now,
        }).await.unwrap();
        state.store.claim_task_atomic(ws_id, Some(&run.id), &child.id, "ag-child", Some(300)).await.unwrap();
        state.store.submit_task_handoff(ws_id, Some(&run.id), &child.id, "ag-child", &huge_handoff, Some(&huge_diff), false).await.unwrap();

        let bundle = build_live_task_prompt_parts(
            &state, ws_id, Path::new("/tmp/rollup-ws"), &run.id, "ag-parent", &parent, &plan, Path::new("/tmp/rollup-ws"), None,
        ).await;

        assert!(!bundle.delta_prompt.contains("Lokiro MCP Server URL:"), "delta_prompt must not repeat Layer 0 MCP URL");
        assert!(!bundle.delta_prompt.contains("## Upstream Handoffs"), "child handoffs must not be double-injected under Upstream Handoffs in parent roll-up mode");
        assert!(bundle.delta_prompt.contains("## Parent Roll-Up & Conflict Integration Context"));
        assert_eq!(bundle.delta_prompt.matches("UNIQUE_CHILD_SUMMARY_TOKEN").count(), 1, "child handoff summary must appear exactly once");
        assert_eq!(bundle.delta_prompt.matches("UNIQUE_CHILD_DIFF_TOKEN").count(), 1, "child diff summary must appear exactly once");
        assert!(bundle.delta_prompt.contains("...[truncated]..."), "huge child handoff/diff must be bounded in parent roll-up prompt");
    }

    #[tokio::test]
    async fn unified_cache_key_bounded_prefix_and_shared_group_incremental_tracking() {
        let store = lokiro_store::Store::in_memory().await.unwrap();
        let (state, _rx) = AppState::new(store);
        let now = Utc::now();
        let ws_id = "44b13fa6-6df1-46a7-8768-0955d21c8f7d";

        state.store.create_workspace(Workspace {
            id: ws_id.to_string(), name: "Cache Key WS".to_string(), root_path: "/tmp/cache-ws".to_string(),
            description: None, default_isolation: IsolationMode::GitWorktree, default_run_mode: lokiro_core::RunMode::Default, default_execution_mode: ExecutionMode::default(), antigravity_project_id: None, created_at: now, updated_at: now,
        }).await.unwrap();

        // 1. Verify giant pinned doc & deep ancestor are bounded in Layer 0 / Layer 1 static prefix
        let giant_pinned = MasterContextDoc {
            id: "doc-giant".to_string(), workspace_id: ws_id.to_string(), slug: "00-giant".to_string(), title: "Giant Pinned".to_string(),
            content: "Pinned specification rule line.\n".repeat(4000), version: 1, pinned: true, tags: vec![], updated_by: "human".to_string(), created_at: now, updated_at: now,
        };
        let parent_for_cap = sample_task_node("parent-cap", ws_id, "Parent Cap");
        let capped_prefix = build_static_context_prefix(
            ws_id, Some("Cache Key WS"), 7420, None, &[giant_pinned], &parent_for_cap, std::slice::from_ref(&parent_for_cap), &[], None,
        );
        assert!(
            estimate_tokens(&capped_prefix.system_prefix) <= STATIC_PREFIX_PINNED_MAX_TOKENS + 256,
            "Layer 0 pinned docs must stay bounded: {} tokens",
            estimate_tokens(&capped_prefix.system_prefix)
        );

        // 2. Normal pinned doc + scoped doc for shared group incremental tracking
        state.store.create_context_doc(
            MasterContextDoc {
                id: "doc-pin-1".to_string(), workspace_id: ws_id.to_string(), slug: "01-rules".to_string(), title: "Core Rules".to_string(),
                content: "Pinned specification rule line.\n".repeat(20), version: 3, pinned: true, tags: vec![], updated_by: "human".to_string(), created_at: now, updated_at: now,
            },
            "init",
        ).await.unwrap();
        state.store.create_context_doc(
            MasterContextDoc {
                id: "doc-scoped-1".to_string(), workspace_id: ws_id.to_string(), slug: "core-guide".to_string(), title: "Core Guide".to_string(),
                content: "Scoped rules".to_string(), version: 2, pinned: false, tags: vec!["core".to_string()], updated_by: "human".to_string(), created_at: now, updated_at: now,
            },
            "init",
        ).await.unwrap();

        let parent = state.store.create_task(sample_task_node("11111111-2222-3333-4444-555555555555", ws_id, "Parent Goal")).await.unwrap();
        let mut s1 = sample_task_node("aaaaaaaa-2222-3333-4444-555555555555", ws_id, "Sib 1");
        s1.parent_task_id = Some(parent.id.clone());
        s1.write_scope = vec!["crates/core/**".to_string()];
        s1.created_by_type = TaskAuthorType::Agent;
        let s1 = state.store.create_task(s1).await.unwrap();
        let mut s2 = sample_task_node("bbbbbbbb-2222-3333-4444-555555555555", ws_id, "Sib 2");
        s2.parent_task_id = Some(parent.id.clone());
        s2.write_scope = vec!["crates/mcp/**".to_string()];
        s2.created_by_type = TaskAuthorType::Agent;
        let s2 = state.store.create_task(s2).await.unwrap();

        let e1 = TaskEdge { id: "e1".to_string(), workspace_id: ws_id.to_string(), from_task_id: parent.id.clone(), to_task_id: s1.id.clone(), kind: EdgeKind::HardDependency, condition: None, created_at: now };
        let e2 = TaskEdge { id: "e2".to_string(), workspace_id: ws_id.to_string(), from_task_id: parent.id.clone(), to_task_id: s2.id.clone(), kind: EdgeKind::HardDependency, condition: None, created_at: now };
        state.store.create_edge(e1.clone()).await.unwrap();
        state.store.create_edge(e2.clone()).await.unwrap();

        let plan = compile_workflow(
            &[parent.clone(), s1.clone(), s2.clone()], &[e1, e2], std::slice::from_ref(&parent.id),
            &CompileOptions { entry_task_ids: vec![parent.id.clone()], include_pinned_context: true },
        ).unwrap();
        let (run, _, channels) = state.store.start_run(ws_id, plan.clone(), "human_director").await.unwrap();
        let ch = channels.iter().find(|c| c.name == format!("task:{}", s1.id)).expect("task channel");
        let msg = state.store.post_human_interjection(&ch.id, "Director", "Keep prefix static", None).await.unwrap();

        // Shared group prompt captures delivered_doc_versions + delivered_message_ids and bounds Layer 0
        let entries = vec![(&s1, "ag-s1", Path::new("/tmp/wt1")), (&s2, "ag-s2", Path::new("/tmp/wt2"))];
        let group = build_shared_group_prompt(&state, ws_id, Path::new("/tmp/cache-ws"), &run.id, &parent.id, &parent.title, &plan, &entries).await;
        assert!(estimate_tokens(&group.system_prefix) <= STATIC_PREFIX_PINNED_MAX_TOKENS + STATIC_PREFIX_ANCESTOR_MAX_TOKENS + 512);
        assert_eq!(group.delivered_doc_versions.get("doc-pin-1").copied(), Some(3));
        assert_eq!(group.delivered_doc_versions.get("doc-scoped-1").copied(), Some(2));
        assert!(group.delivered_message_ids.contains(&msg.id));

        // Unified prompt_cache_key is <= 64 chars and matches across prefix, shared group, and conflict resolution
        let group_key = lokiro_core::derive_prompt_cache_key(ws_id, &group.prefix_sha256);
        assert!(group_key.len() <= 64, "prompt_cache_key too long: {group_key}");
        assert_eq!(group_key, derive_prefix_cache_key(ws_id, &group.system_prefix));

        let saved_codex_session = SharedConversationSession {
            conversation_id: "conv-shared-42".to_string(), provider: AgentProvider::Codex, transport: AgentTransport::CodexApi,
            model: Some("codex/gpt-6.2-sol".to_string()), turns: vec![], frozen_system_prompt: Some(group.system_prefix.clone()), prefix_sha256: Some(group.prefix_sha256.clone()),
            seen_doc_versions: group.delivered_doc_versions.clone(), seen_message_ids: group.delivered_message_ids.clone(),
            seen_handoff_fingerprints: group.delivered_handoff_fingerprints.clone(), seen_supplement_count: 0, seen_task_ids: vec![s1.id.clone(), s2.id.clone()],
            pending_incremental_notes: Vec::new(), delivered_incremental_note_ids: Vec::new(), window_task_sequence: Vec::new(), clarification_rounds_by_task: BTreeMap::new(),
        };
        save_workspace_shared_session(&state.store, ws_id, Some(&run.id), &parent.id, &saved_codex_session).await;

        let codex_binding = ResolvedLiveBinding {
            provider: AgentProvider::Codex, transport: AgentTransport::CodexApi,
            model: Some("codex/gpt-6.2-sol".to_string()), effort: None, adapter: None,
            telemetry: resolve_model_telemetry(AgentProvider::Codex, AgentTransport::CodexApi, Some("codex/gpt-6.2-sol".to_string()), None),
            fallback_reason: None,
        };
        let (conflict_cid, conflict_key) = resolve_conflict_session_and_cache_key(&state, ws_id, &run.id, &s1, &codex_binding).await;
        assert_eq!(conflict_cid.as_deref(), Some("conv-shared-42"));
        assert_eq!(conflict_key.as_deref(), Some(group_key.as_str()));
        assert!(conflict_key.as_deref().unwrap().len() <= 64);

        // Non-resumable conflict transport still receives the exact same <= 64-char unified prompt_cache_key
        let ag_binding = ResolvedLiveBinding {
            provider: AgentProvider::Antigravity, transport: AgentTransport::AntigravityConversation,
            model: Some("pro".to_string()), effort: None, adapter: None,
            telemetry: resolve_model_telemetry(AgentProvider::Antigravity, AgentTransport::AntigravityConversation, Some("pro".to_string()), None),
            fallback_reason: None,
        };
        let (_, ag_conflict_key) = resolve_conflict_session_and_cache_key(&state, ws_id, &run.id, &s1, &ag_binding).await;
        assert_eq!(ag_conflict_key.as_deref(), Some(group_key.as_str()));

        // Persisted Antigravity session round-trips incremental tracking and omits already-delivered docs & messages on resume
        let saved_ag_session = SharedConversationSession {
            conversation_id: "conv-ag-99".to_string(), provider: AgentProvider::Antigravity, transport: AgentTransport::AntigravityConversation,
            model: Some("pro".to_string()), turns: vec![], frozen_system_prompt: Some(group.system_prefix.clone()), prefix_sha256: Some(group.prefix_sha256.clone()),
            seen_doc_versions: group.delivered_doc_versions.clone(), seen_message_ids: group.delivered_message_ids.clone(),
            seen_handoff_fingerprints: group.delivered_handoff_fingerprints.clone(), seen_supplement_count: 0, seen_task_ids: vec![s1.id.clone()],
            pending_incremental_notes: Vec::new(), delivered_incremental_note_ids: Vec::new(), window_task_sequence: Vec::new(), clarification_rounds_by_task: BTreeMap::new(),
        };
        save_workspace_shared_session(&state.store, ws_id, Some(&run.id), &format!("task:{}", s1.id), &saved_ag_session).await;
        let reloaded_ag = load_workspace_shared_session(&state.store, ws_id, Some(&run.id), &format!("task:{}", s1.id)).await.expect("reloaded Antigravity session");
        assert_eq!(reloaded_ag.seen_doc_versions.get("doc-scoped-1").copied(), Some(2));
        assert!(reloaded_ag.seen_message_ids.contains(&msg.id));

        let resumed_bundle = build_live_task_prompt_parts(
            &state, ws_id, Path::new("/tmp/cache-ws"), &run.id, "ag-s1", &s1, &plan, Path::new("/tmp/wt1"), Some(&reloaded_ag),
        ).await;
        assert!(!resumed_bundle.delta_prompt.contains("## Scoped Context Docs"), "unchanged scoped doc must not be re-sent on resume");
        assert!(!resumed_bundle.delta_prompt.contains("Keep prefix static"), "already-seen channel message must not be re-sent on resume");
        assert_eq!(resumed_bundle.prefix_sha256, group.prefix_sha256);
    }

    #[tokio::test]
    async fn parallel_defaults_shared_batch_slot_accounting_and_nonblocking_merge_dispatch() {
        use crate::state::DEFAULT_MAX_PARALLEL_STEPS;

        // 1. Verify elevated concurrency defaults remain strictly < 16.
        assert_eq!(DEFAULT_MAX_PARALLEL_STEPS, 12);
        assert_eq!(MAX_PARALLEL_DECOMPOSES, 12);
        assert_eq!(MAX_CONCURRENT_CONFLICT_RESOLUTIONS, 4);
        const { assert!(DEFAULT_MAX_PARALLEL_STEPS < 16) };
        const { assert!(MAX_PARALLEL_DECOMPOSES < 16) };

        // 2. Verify shared_batch secondary slot accounting counts a multi-sibling batch as 1 slot
        //    and immediately wakes throttled runs upon completion.
        let store = lokiro_store::Store::in_memory().await.unwrap();
        let (state_raw, mut cmd_rx) = AppState::new(store);
        let state = state_raw.with_max_parallel_steps(2);
        let now = Utc::now();

        state.store.create_workspace(Workspace {
            id: "ws-par".into(), name: "Parallel WS".into(), root_path: "/tmp/par-ws".into(),
            description: None, default_isolation: IsolationMode::SharedLock, default_run_mode: lokiro_core::RunMode::Default, default_execution_mode: ExecutionMode::default(), antigravity_project_id: None,
            created_at: now, updated_at: now,
        }).await.unwrap();

        {
            let mut in_flight = state.in_flight_steps.lock().await;
            let mut batch_extra = state.shared_batch_extra_steps.lock().await;
            in_flight.insert(("r1".into(), "sb-1".into()));
            in_flight.insert(("r1".into(), "sb-2".into()));
            in_flight.insert(("r1".into(), "sb-3".into()));
            batch_extra.insert(("r1".into(), "sb-2".into()));
            batch_extra.insert(("r1".into(), "sb-3".into()));
            assert_eq!(AppState::effective_in_flight_slot_count_locked(&in_flight, &batch_extra), 1);
            in_flight.insert(("r1".into(), "ind-1".into()));
            assert_eq!(AppState::effective_in_flight_slot_count_locked(&in_flight, &batch_extra), 2);
        }
        state.mark_run_throttled("r-wait").await;
        // Releasing ind-1 drops effective slots from 2 -> 1 (< max_parallel_steps=2), waking r-wait even though 3 batch keys remain in `in_flight_steps`!
        state.finish_in_flight_steps(&[("r1".into(), "ind-1".into())]).await;
        match cmd_rx.try_recv() {
            Ok(OrchestratorCommand::RunResumed { run_id }) => assert_eq!(run_id, "r-wait"),
            other => panic!("expected throttled run wakeup after freeing 1 slot alongside 3-task shared batch, got {other:?}"),
        }
        state.finish_in_flight_steps(&[("r1".into(), "sb-1".into()), ("r1".into(), "sb-2".into()), ("r1".into(), "sb-3".into())]).await;
        assert!(state.shared_batch_extra_steps.lock().await.is_empty());

        // 3. Verify an in-flight merge on branch A does NOT block dispatching independent Ready branch B!
        let mut t_branch_a = sample_task_node("t-merge-a", "ws-par", "Merging Branch A");
        t_branch_a.isolation_mode = IsolationMode::SharedLock;
        t_branch_a.preferred_provider = Some(AgentProvider::Mock);
        t_branch_a.write_scope = vec!["src/a.rs".into()];
        let mut t_branch_b = sample_task_node("t-ready-b", "ws-par", "Independent Ready Branch B");
        t_branch_b.isolation_mode = IsolationMode::SharedLock;
        t_branch_b.preferred_provider = Some(AgentProvider::Mock);
        t_branch_b.write_scope = vec!["src/b.rs".into()];
        let t_a = state.store.create_task(t_branch_a).await.unwrap();
        let t_b = state.store.create_task(t_branch_b).await.unwrap();

        let plan = compile_workflow(
            &[t_a.clone(), t_b.clone()], &[], &[t_a.id.clone(), t_b.id.clone()],
            &CompileOptions { entry_task_ids: vec![t_a.id.clone(), t_b.id.clone()], include_pinned_context: false },
        ).unwrap();
        let (run, _, _) = state.store.start_run("ws-par", plan, "human_director").await.unwrap();
        ensure_run_runtime_state(&state.store, &run.id, "ws-par", RunDispatchMode::Live).await.unwrap();

        // Simulate branch A already done with an in-flight worktree merge.
        state.store.register_agent(AgentInfo {
            id: "ag-a".into(), workspace_id: "ws-par".into(), name: "A".into(), provider: AgentProvider::Mock,
            transport: AgentTransport::InProcess, status: AgentStatus::Idle, capabilities: vec![],
            current_task_id: None, last_heartbeat_at: now, metadata: json!({}), registered_at: now,
        }).await.unwrap();
        state.store.claim_task_atomic("ws-par", Some(&run.id), &t_a.id, "ag-a", Some(120)).await.unwrap();
        state.store.submit_task_handoff("ws-par", Some(&run.id), &t_a.id, "ag-a", "done A", None, false).await.unwrap();
        mark_approval_merge_pending(&run.id, &t_a.id).await;
        assert!(run_has_in_flight_merges(&state, &run.id).await);

        // In default SequentialSingleWindow mode, branch A's in-flight merge holds branch B strictly serial.
        coalesced_advance_and_dispatch(&state, &run.id, true, Some("ws-par".into()), "test_seq_merge_blocks").await;
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(
            state.store.get_task(&t_b.id).await.unwrap().status,
            TaskStatus::Ready,
            "sequential_single_window mode must hold branch B while branch A has an in-flight merge"
        );

        // Switch explicitly to Parallel mode -> branch B must dispatch immediately while branch A merges!
        let _ = update_run_execution_mode_persisted(&state, &run.id, ExecutionMode::Parallel, "test").await.unwrap();
        coalesced_advance_and_dispatch(&state, &run.id, true, Some("ws-par".into()), "test_merge_nonblocking").await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let b_now = state.store.get_task(&t_b.id).await.unwrap();
            if matches!(b_now.status, TaskStatus::Claimed | TaskStatus::Running | TaskStatus::InReview | TaskStatus::Done) {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "independent Ready branch B was blocked by branch A's in-flight merge (status={:?})", b_now.status);
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        clear_approval_merge_pending(&run.id, &t_a.id).await;

        // 4. Verify decompose propagates shared_conversation_mode & subagent_* metadata keys onto child subtasks.
        let mut parent = sample_task_node("p-inherit", "ws-par", "Parent With Subagent Meta");
        parent.metadata = json!({
            "shared_conversation_mode": "shared_batch",
            "subagent_assist": true,
            "subagent_max_parallel": 6,
            "subagent_allow_write": false,
            "subagent_model": "flash"
        });
        state.store.create_task(parent).await.unwrap();
        let dec = decompose_task_top_down(&state, "ws-par", "p-inherit", Some(2), None, true, None).await.unwrap();
        assert_eq!(dec.created_tasks.len(), 2);
        for ct in &dec.created_tasks {
            assert_eq!(ct.metadata["shared_conversation_mode"], "shared_batch");
            assert_eq!(ct.metadata["subagent_assist"], true);
            assert_eq!(ct.metadata["subagent_max_parallel"], 6);
            assert_eq!(ct.metadata["subagent_allow_write"], false);
            assert_eq!(ct.metadata["subagent_model"], "flash");
        }
    }

    #[tokio::test]
    async fn live_exec_priority_ordering_preempts_across_shared_batch_and_individuals() {
        let store = lokiro_store::Store::in_memory().await.unwrap();
        let (state_raw, _cmd_rx) = AppState::new(store);
        let state = state_raw.with_max_parallel_steps(1);
        let now = Utc::now();

        state.store.create_workspace(Workspace {
            id: "ws-live-prio".into(), name: "Live Priority WS".into(), root_path: "/tmp/live-prio-ws".into(),
            description: None, default_isolation: IsolationMode::SharedLock, default_run_mode: lokiro_core::RunMode::Default, default_execution_mode: ExecutionMode::default(), antigravity_project_id: None,
            created_at: now, updated_at: now,
        }).await.unwrap();

        // Create a P3 parent with 2 explicit shared_batch agent siblings (priority=10 / P3)
        let mut parent = sample_task_node("p-low-batch", "ws-live-prio", "Low Batch Parent");
        parent.priority = 10;
        parent.metadata = json!({ "priority_level": "P3" });
        let parent = state.store.create_task(parent).await.unwrap();

        let make_sibling = |id: &str, title: &str, scope: &str| {
            let mut t = sample_task_node(id, "ws-live-prio", title);
            t.parent_task_id = Some(parent.id.clone());
            t.created_by_type = TaskAuthorType::Agent;
            t.priority = 10;
            t.isolation_mode = IsolationMode::SharedLock;
            t.preferred_provider = Some(AgentProvider::Mock);
            t.write_scope = vec![scope.to_string()];
            t.metadata = json!({ "priority_level": "P3", "shared_conversation_mode": "shared_batch" });
            t
        };
        let sb1 = state.store.create_task(make_sibling("sb-1", "Low Sibling 1", "src/sb1.rs")).await.unwrap();
        let sb2 = state.store.create_task(make_sibling("sb-2", "Low Sibling 2", "src/sb2.rs")).await.unwrap();

        // Create a P0 individual task (using metadata priority_level="P0" over legacy priority=0!)
        let mut p0_ind = sample_task_node("ind-p0", "ws-live-prio", "Urgent P0 Individual");
        p0_ind.priority = 0;
        p0_ind.isolation_mode = IsolationMode::SharedLock;
        p0_ind.preferred_provider = Some(AgentProvider::Mock);
        p0_ind.write_scope = vec!["src/p0.rs".to_string()];
        p0_ind.metadata = json!({ "priority_level": "P0" });
        let p0_ind = state.store.create_task(p0_ind).await.unwrap();
        assert_eq!(effective_task_priority(&p0_ind), 100);

        let plan = compile_workflow(
            &[sb1.clone(), sb2.clone(), p0_ind.clone()],
            &[],
            &[sb1.id.clone(), sb2.id.clone(), p0_ind.id.clone()],
            &CompileOptions {
                entry_task_ids: vec![sb1.id.clone(), sb2.id.clone(), p0_ind.id.clone()],
                include_pinned_context: false,
            },
        ).unwrap();
        let (run, _, _) = state.store.start_run("ws-live-prio", plan, "human_director").await.unwrap();
        ensure_run_runtime_state(&state.store, &run.id, "ws-live-prio", RunDispatchMode::Live).await.unwrap();

        // Dispatch with max_parallel_steps=1: ONLY ind-p0 must occupy the single slot first!
        dispatch_live_run(&state, &run.id).await.unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let timeline = state.store.list_timeline("ws-live-prio", Some(&run.id), None, None, Some(50)).await.unwrap();
            let first_dispatched = timeline
                .iter()
                .find(|e| e.event_type == "orchestrator.step_dispatched")
                .and_then(|e| e.task_id.as_deref());
            if let Some(tid) = first_dispatched {
                assert_eq!(tid, "ind-p0", "P0 individual must preempt P3 siblings under max_parallel_steps=1");
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "timed out waiting for first live step dispatch");
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert!(state.throttled_dispatch_runs.lock().await.contains(&run.id));
    }

    #[tokio::test]
    async fn scheduler_busy_guard_detects_active_waiting_approval_workflow_run() {
        let store = lokiro_store::Store::in_memory().await.unwrap();
        let (state, _cmd_rx) = AppState::new(store);
        let now = Utc::now();

        state.store.create_workspace(Workspace {
            id: "ws-busy-run".into(), name: "Busy Run WS".into(), root_path: "/tmp/busy-run-ws".into(),
            description: None, default_isolation: IsolationMode::SharedLock, default_run_mode: lokiro_core::RunMode::Default, default_execution_mode: ExecutionMode::default(), antigravity_project_id: None,
            created_at: now, updated_at: now,
        }).await.unwrap();

        let mut task = sample_task_node("t-in-run", "ws-busy-run", "Task In Active Run");
        task.status = TaskStatus::Ready;
        task.priority = 100;
        let task = state.store.create_task(task).await.unwrap();

        // Start an active run containing this task (run.status == Running)
        let plan = compile_workflow(
            std::slice::from_ref(&task), &[], std::slice::from_ref(&task.id),
            &CompileOptions { entry_task_ids: vec![task.id.clone()], include_pinned_context: false },
        ).unwrap();
        let (run, _, _) = state.store.start_run("ws-busy-run", plan, "human_director").await.unwrap();
        assert_eq!(run.status, lokiro_core::RunStatus::Running);

        // Attach a due interval schedule to the task
        let _ = upsert_task_schedule(
            &state,
            &task.id,
            ScheduleSpecInput {
                enabled: true,
                kind: ScheduleKind::Interval,
                cron_expr: None,
                interval_seconds: Some(60),
                run_at: None,
                timezone: Some("UTC".to_string()),
                run_mode: None,
                dispatch_mode: Some(ScheduleDispatchMode::Mock),
                max_runs: None,
                reset_stats: false,
            },
            "human_director",
            now,
        ).await.unwrap();

        // Tick at now + 120s: task.status is Ready, but it belongs to active Running workflow run -> MUST skip!
        let tick_time = now + chrono::Duration::seconds(120);
        let report = run_due_schedules_tick(&state, tick_time).await;
        assert_eq!(report.due_count, 1);
        assert_eq!(report.triggered, 0);
        assert_eq!(report.skipped_busy, 1);
        assert_eq!(report.skipped_task_ids, vec![task.id.clone()]);

        let updated = state.store.get_task(&task.id).await.unwrap();
        let sched = read_task_schedule(&updated).unwrap();
        assert_eq!(sched.last_status, ScheduleLastStatus::SkippedBusy);
        assert_eq!(sched.next_run_at, Some(tick_time + chrono::Duration::seconds(60)));
    }

    #[tokio::test]
    async fn single_window_session_persists_v2_fields_and_resolves_resume_never_fork() {
        let store = lokiro_store::Store::in_memory().await.unwrap();
        let (state, _cmd_rx) = AppState::new(store);
        let now = Utc::now();
        let ws_id = "ws-sw-unit";
        let run_id = "run-sw-unit";

        state.store.create_workspace(Workspace {
            id: ws_id.into(), name: "Single Window Unit".into(), root_path: "/tmp/sw-unit".into(),
            description: None, default_isolation: IsolationMode::SharedLock, default_run_mode: lokiro_core::RunMode::Default,
            default_execution_mode: ExecutionMode::default(),
            antigravity_project_id: None, created_at: now, updated_at: now,
        }).await.unwrap();

        let mut parent = sample_task_node("p-sw", ws_id, "Parent SW");
        parent.preferred_provider = Some(AgentProvider::Codex);
        let parent = state.store.create_task(parent).await.unwrap();

        let mut leaf = sample_task_node("l-sw", ws_id, "Leaf SW");
        leaf.parent_task_id = Some(parent.id.clone());
        leaf.created_by_type = TaskAuthorType::Agent;
        leaf.preferred_provider = Some(AgentProvider::Codex);
        let leaf = state.store.create_task(leaf).await.unwrap();

        let note = IncrementalDialogueNote {
            id: "note-1".into(),
            source_task_id: parent.id.clone(),
            source_task_title: parent.title.clone(),
            note: "Preserve exact wire format v2".into(),
            created_at: now.to_rfc3339(),
        };
        let mut rounds = BTreeMap::new();
        rounds.insert(leaf.id.clone(), 1);
        let session = SharedConversationSession {
            conversation_id: "conv-win-1".into(),
            provider: AgentProvider::Codex,
            transport: AgentTransport::CodexApi,
            model: Some("gpt-4.1".into()),
            turns: vec![],
            frozen_system_prompt: Some("STATIC PREFIX".into()),
            prefix_sha256: Some("abc123".into()),
            seen_doc_versions: BTreeMap::new(),
            seen_message_ids: vec![],
            seen_handoff_fingerprints: BTreeMap::new(),
            seen_supplement_count: 0,
            seen_task_ids: vec![parent.id.clone()],
            pending_incremental_notes: vec![note.clone()],
            delivered_incremental_note_ids: vec!["old-note".into()],
            window_task_sequence: vec![parent.id.clone()],
            clarification_rounds_by_task: rounds,
        };
        save_single_window_session(&state.store, ws_id, run_id, &session).await;

        let reloaded = load_single_window_session(&state.store, ws_id, run_id)
            .await
            .expect("single-window session must persist and reload");
        assert_eq!(reloaded.conversation_id, "conv-win-1");
        assert_eq!(reloaded.pending_incremental_notes.len(), 1);
        assert_eq!(reloaded.pending_incremental_notes[0].note, note.note);
        assert_eq!(reloaded.delivered_incremental_note_ids, vec!["old-note"]);
        assert_eq!(reloaded.window_task_sequence, vec![parent.id.clone()]);
        assert_eq!(reloaded.clarification_rounds_by_task.get(&leaf.id).copied(), Some(1));

        let codex_binding = ResolvedLiveBinding {
            provider: AgentProvider::Codex,
            transport: AgentTransport::CodexApi,
            model: Some("gpt-4.1".into()),
            effort: None,
            adapter: None,
            telemetry: resolve_model_telemetry(AgentProvider::Codex, AgentTransport::CodexApi, Some("gpt-4.1".into()), None),
            fallback_reason: None,
        };

        // SequentialSingleWindow MUST resolve `SessionContinuation::Resume` (never Fork)!
        let seq_res = resolve_step_session(
            &state, ws_id, run_id, &leaf, &codex_binding, None, ExecutionMode::SequentialSingleWindow,
        ).await;
        assert_eq!(seq_res.session_strategy, "single_window_resume");
        assert!(matches!(
            seq_res.session_continuation,
            Some(SessionContinuation::Resume { ref session_id }) if session_id == "conv-win-1"
        ));

        // Parallel mode with parent session saved under parent_id resolves `parent_fork`.
        save_workspace_shared_session(&state.store, ws_id, Some(run_id), &parent.id, &session).await;
        let par_res = resolve_step_session(
            &state, ws_id, run_id, &leaf, &codex_binding, None, ExecutionMode::Parallel,
        ).await;
        assert_eq!(par_res.session_strategy, "parent_fork");
        assert!(matches!(
            par_res.session_continuation,
            Some(SessionContinuation::Fork { ref session_id }) if session_id == "conv-win-1"
        ));

        // AntigravityConversation also connects to the unified single-window session in sequential mode.
        let ag_session = SharedConversationSession {
            conversation_id: "conv-ag-win".into(),
            provider: AgentProvider::Antigravity,
            transport: AgentTransport::AntigravityConversation,
            model: Some("pro".into()),
            ..session
        };
        save_single_window_session(&state.store, ws_id, "run-ag-win", &ag_session).await;
        let ag_binding = ResolvedLiveBinding {
            provider: AgentProvider::Antigravity,
            transport: AgentTransport::AntigravityConversation,
            model: Some("pro".into()),
            effort: None,
            adapter: None,
            telemetry: resolve_model_telemetry(AgentProvider::Antigravity, AgentTransport::AntigravityConversation, Some("pro".into()), None),
            fallback_reason: None,
        };
        let ag_res = resolve_step_session(
            &state, ws_id, "run-ag-win", &leaf, &ag_binding, None, ExecutionMode::SequentialSingleWindow,
        ).await;
        assert_eq!(ag_res.session_strategy, "single_window_resume");
        assert!(matches!(
            ag_res.session_continuation,
            Some(SessionContinuation::Resume { ref session_id }) if session_id == "conv-ag-win"
        ));
    }

    #[tokio::test]
    async fn sequential_single_window_mock_and_live_dispatch_strictly_one_task_at_a_time() {
        let store = lokiro_store::Store::in_memory().await.unwrap();
        let (state, _cmd_rx) = AppState::new(store);
        let now = Utc::now();
        let ws_id = "ws-single-slot";

        state.store.create_workspace(Workspace {
            id: ws_id.into(), name: "Single Slot WS".into(), root_path: "/tmp/single-slot".into(),
            description: None, default_isolation: IsolationMode::SharedLock, default_run_mode: lokiro_core::RunMode::Default,
            default_execution_mode: ExecutionMode::default(),
            antigravity_project_id: None, created_at: now, updated_at: now,
        }).await.unwrap();

        let mut t1 = sample_task_node("slot-p2", ws_id, "Slot P2");
        t1.priority = 40;
        t1.preferred_provider = Some(AgentProvider::Mock);
        t1.write_scope = vec!["src/a.rs".into()];
        let t1 = state.store.create_task(t1).await.unwrap();

        let mut t2 = sample_task_node("slot-p0", ws_id, "Slot P0");
        t2.priority = 100;
        t2.preferred_provider = Some(AgentProvider::Mock);
        t2.write_scope = vec!["src/b.rs".into()];
        let t2 = state.store.create_task(t2).await.unwrap();

        let plan = compile_workflow(
            &[t1.clone(), t2.clone()], &[], &[t1.id.clone(), t2.id.clone()],
            &CompileOptions { entry_task_ids: vec![t1.id.clone(), t2.id.clone()], include_pinned_context: false },
        ).unwrap();
        let (run, _, _) = state.store.start_run(ws_id, plan, "human_director").await.unwrap();
        ensure_run_runtime_state(&state.store, &run.id, ws_id, RunDispatchMode::Mock).await.unwrap();

        // Default mode is SequentialSingleWindow: calling dispatch_mock_run dispatches ONLY the P0 task!
        assert_eq!(resolve_run_execution_mode(&state, ws_id, &run.id).await, ExecutionMode::SequentialSingleWindow);
        dispatch_mock_run(&state, &run.id).await.unwrap();
        assert_eq!(
            state.in_flight_steps.lock().await.len(),
            1,
            "sequential_single_window must never dispatch more than 1 task simultaneously"
        );
        assert!(
            state.in_flight_steps.lock().await.contains(&(run.id.clone(), t2.id.clone())),
            "highest-priority P0 task must claim the single slot first"
        );
        // Calling dispatch_mock_run again while P0 is in-flight must NOT dispatch P2!
        dispatch_mock_run(&state, &run.id).await.unwrap();
        assert_eq!(state.in_flight_steps.lock().await.len(), 1);
    }

    #[test]
    fn sanitize_antigravity_fallback_history_strips_raw_task_prompts_and_keeps_clarifications() {
        let turns = vec![
            ConversationTurn {
                role: "user".into(),
                text: "You are performing Top-Down planning & decomposition in Lokiro for human-created task `parent-1`.".into(),
            },
            ConversationTurn {
                role: "assistant".into(),
                text: "Created 2 subtasks: Child Alpha and Child Beta.".into(),
            },
            ConversationTurn {
                role: "user".into(),
                text: "You are executing Lokiro workflow task `child-a` (Run `run-1`).\nWorking directory: `/tmp/wt-a`\n## Task\nTitle: Child Alpha".into(),
            },
            ConversationTurn {
                role: "user".into(),
                text: "## Clarification Reply (Same Window — Round 1/2)\nUse migration version 15 and preserve SQLite defaults.".into(),
            },
            ConversationTurn {
                role: "assistant".into(),
                text: "Implemented migration 15 and verified store tests.".into(),
            },
        ];

        let sanitized = sanitize_antigravity_fallback_history(&turns);
        assert_eq!(sanitized.len(), 3, "raw decompose & workflow task user prompts must be filtered out");
        assert_eq!(sanitized[0].role, "assistant");
        assert!(sanitized[0].text.contains("Child Alpha"));
        assert_eq!(sanitized[1].role, "user");
        assert!(sanitized[1].text.contains("Clarification Reply"));
        assert!(sanitized[1].text.contains("migration version 15"));
        assert_eq!(sanitized[2].role, "assistant");
        assert!(sanitized[2].text.contains("Implemented migration 15"));
        assert!(
            !sanitized.iter().any(|t| t.text.contains("Top-Down planning") || t.text.contains("Lokiro workflow task `")),
            "no raw Lokiro workflow/planning prompt boilerplate may leak into Antigravity fallback context"
        );
    }
