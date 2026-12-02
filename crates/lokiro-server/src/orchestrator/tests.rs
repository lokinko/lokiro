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
                id: "ws-tl".to_string(), name: "Timeline WS".to_string(), root_path: "/tmp/ws-tl".to_string(), description: None, default_isolation: IsolationMode::GitWorktree, antigravity_project_id: None, created_at: now, updated_at: now,
            }).await.unwrap();

        let t_old = store.create_task(sample_task_node("t-old", "ws-tl", "Old Task")).await.unwrap();
        let t_latest = store.create_task(sample_task_node("t-latest", "ws-tl", "Latest CP Task")).await.unwrap();
        let t_inc = store.create_task(sample_task_node("t-inc", "ws-tl", "Incoming Task")).await.unwrap();

        let plan = compile_workflow(
            &[t_old.clone(), t_latest.clone(), t_inc.clone()], &[], &[t_old.id.clone(), t_latest.id.clone(), t_inc.id.clone()],
            &CompileOptions { entry_task_ids: vec![t_old.id.clone(), t_latest.id.clone(), t_inc.id.clone()], max_parallel_per_wave: None, include_pinned_context: true },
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
            raw_output: String::new(),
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
                id: "ws-rec".to_string(), name: "Recovery WS".to_string(), root_path: "/tmp/ws-rec".to_string(), description: None, default_isolation: IsolationMode::GitWorktree, antigravity_project_id: None, created_at: now, updated_at: now,
            }).await.unwrap();
        let task = state.store.create_task(sample_task_node("t-rec", "ws-rec", "Conflict Task")).await.unwrap();
        let plan = compile_workflow(std::slice::from_ref(&task), &[], std::slice::from_ref(&task.id), &CompileOptions { entry_task_ids: vec![task.id.clone()], max_parallel_per_wave: None, include_pinned_context: true }).unwrap();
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
                default_isolation: IsolationMode::GitWorktree, antigravity_project_id: None, created_at: now, updated_at: now,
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
            &[parent.clone(), c_done.clone(), c_review.clone(), c_running.clone()], &edges, &[], &CompileOptions { entry_task_ids: vec![parent.id.clone()], max_parallel_per_wave: None, include_pinned_context: false },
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
            Some(crate::state::AntigravitySessionOverride { ls_base_url: None, csrf_token: None, host_project_id: Some("proj-lokiro-host".to_string()), host_workspace_root: Some(r"D:\Users\Desktop\home\code\coding_space\lokiro".to_string()) });

        let now = Utc::now();
        state.store.create_workspace(Workspace {
                id: "ws-beluga".to_string(), name: "beluga-claw".to_string(), root_path: r"D:\Users\Desktop\home\code\coding_space".to_string(), description: None,
                default_isolation: IsolationMode::GitWorktree, antigravity_project_id: None, created_at: now, updated_at: now,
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
            description: None, default_isolation: IsolationMode::SharedLock, antigravity_project_id: None,
            created_at: now, updated_at: now,
        }).await.unwrap();

        let task = state.store.create_task(sample_task_node("t-defer", "ws-defer", "Defer Task")).await.unwrap();
        let plan = compile_workflow(std::slice::from_ref(&task), &[], std::slice::from_ref(&task.id), &CompileOptions {
            entry_task_ids: vec![task.id.clone()], max_parallel_per_wave: None, include_pinned_context: true,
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
            description: None, default_isolation: IsolationMode::SharedLock, antigravity_project_id: None,
            created_at: now, updated_at: now,
        }).await.unwrap();

        let task = state.store.create_task(sample_task_node("t-cmd-res", "ws-cmd-res", "Resume Task")).await.unwrap();
        let plan = compile_workflow(std::slice::from_ref(&task), &[], std::slice::from_ref(&task.id), &CompileOptions {
            entry_task_ids: vec![task.id.clone()], max_parallel_per_wave: None, include_pinned_context: true,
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
