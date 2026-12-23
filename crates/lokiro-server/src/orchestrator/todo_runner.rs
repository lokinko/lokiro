use super::*;

use lokiro_core::{TodoItem, TodoStatus};
use tokio::sync::oneshot;

const MAX_TODO_RESULT_SUMMARY_CHARS: usize = 600;
const MAX_TODO_PROMPT_PAYLOAD_CHARS: usize = 4_000;
const MAX_TODO_PINNED_DOC_CHARS: usize = 1_500;

/// Dispatches an automated execution worker for `todo_id` if not already in flight.
pub async fn dispatch_todo(state: &AppState, todo_id: &str) {
    let todo_id_owned = todo_id.to_string();
    let (ready_tx, ready_rx) = oneshot::channel::<()>();

    {
        let mut guard = state.in_flight_todos.lock().await;
        if let Some(existing) = guard.get(&todo_id_owned) {
            if !existing.is_finished() {
                tracing::debug!(todo_id = %todo_id_owned, "skipping duplicate todo dispatch while worker is in flight");
                return;
            }
            guard.remove(&todo_id_owned);
        }

        let state_c = state.clone();
        let tid = todo_id_owned.clone();
        let handle = tokio::spawn(async move {
            // Wait until our AbortHandle is inserted into `in_flight_todos` to prevent races.
            if ready_rx.await.is_err() {
                return;
            }
            if let Err(err) = execute_todo_item(&state_c, &tid).await {
                tracing::warn!(todo_id = %tid, error = %err, "todo execution failed");
                let is_cancelled = state_c
                    .store
                    .get_todo(&tid)
                    .await
                    .is_ok_and(|item| item.status == TodoStatus::Cancelled);
                if !is_cancelled {
                    let _ = state_c.store.fail_todo(&tid, &err.to_string(), None, "todo-runner").await;
                }
            }
            state_c.finish_in_flight_todo(&tid).await;
        });

        guard.insert(todo_id_owned, handle.abort_handle());
    }

    let _ = ready_tx.send(());
}

/// Aborts any in-flight worker for `todo_id` and ensures non-terminal rows are marked `cancelled`.
pub async fn cancel_todo_execution(state: &AppState, todo_id: &str) {
    let _ = state.abort_in_flight_todo(todo_id).await;
    if let Ok(item) = state.store.get_todo(todo_id).await
        && !item.status.is_terminal()
    {
        let _ = state.store.cancel_todo(todo_id, Some("cancelled"), "human_director").await;
    }
}

async fn execute_todo_item(state: &AppState, todo_id: &str) -> LokiroResult<()> {
    let initial = state.store.get_todo(todo_id).await?;
    if initial.status == TodoStatus::Cancelled {
        return Ok(());
    }

    let todo = state.store.mark_todo_running(todo_id, "todo-runner", None).await?;

    let bound_workspace = match todo.workspace_id.as_deref() {
        Some(ws_id) => state.store.get_workspace(ws_id).await.ok(),
        None => None,
    };

    let (effective_ws_id, workspace_root, workspace_label) = match bound_workspace.as_ref() {
        Some(ws) => (
            ws.id.clone(),
            PathBuf::from(crate::workspace_path::resolve_local_workspace_root_path(&ws.root_path)),
            format!("{} ({})", ws.name, ws.root_path),
        ),
        None => (
            "global".to_string(),
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            "Global (unbound)".to_string(),
        ),
    };

    let mut pinned_context_lines: Vec<String> = Vec::new();
    if let Some(ref ws) = bound_workspace
        && let Ok(docs) = state.store.list_context_docs(&ws.id).await
    {
        for doc in docs.into_iter().filter(|d| d.pinned).take(3) {
            pinned_context_lines.push(format!(
                "### {} (`{}`)\n{}",
                doc.title,
                doc.slug,
                lokiro_core::truncate_chars(&doc.content, MAX_TODO_PINNED_DOC_CHARS)
            ));
        }
    }

    let now = Utc::now();
    let synthetic_task_id = format!("todo-{}", short_id(&todo.id));
    let mut synthetic_meta = json!({ "todo_id": todo.id, "todo_source": todo.source, "todo_priority": todo.priority });
    if let Some(ref m) = todo.model
        && let Some(obj) = synthetic_meta.as_object_mut()
    {
        obj.insert("model".to_string(), json!(m));
    }
    if let Some(e) = todo.effort
        && let Some(obj) = synthetic_meta.as_object_mut()
    {
        obj.insert("effort".to_string(), json!(e.as_str()));
    }

    let synthetic_task = TaskNode {
        id: synthetic_task_id.clone(),
        workspace_id: effective_ws_id.clone(),
        title: compact_readable_title(&todo.title, 44),
        description: todo.description.clone(),
        status: TaskStatus::Ready,
        priority: todo.priority.rank_score(),
        isolation_mode: IsolationMode::SharedLock,
        approval_policy: ApprovalPolicy::None,
        discovery_policy: Default::default(),
        write_scope: Vec::new(),
        read_scope: Vec::new(),
        context_doc_ids: Vec::new(),
        assigned_agent_id: None,
        preferred_provider: todo.preferred_provider,
        created_by_type: TaskAuthorType::Human,
        created_by_id: "todo_runner".to_string(),
        parent_task_id: None,
        kanban_column: "ready".to_string(),
        position_x: 0.0,
        position_y: 0.0,
        version: 1,
        metadata: synthetic_meta,
        created_at: now,
        updated_at: now,
    };

    let override_cfg = OrchestratorModelOverride {
        provider: todo.preferred_provider,
        model: todo.model.clone(),
        effort: todo.effort,
    };

    let binding = resolve_live_binding(
        state,
        &effective_ws_id,
        &workspace_root,
        &synthetic_task,
        Some(&override_cfg),
    )
    .await;

    let Some(adapter) = binding.adapter else {
        let reason = binding.fallback_reason.unwrap_or_else(|| {
            format!(
                "No executable runtime adapter available for provider '{}' (transport '{}')",
                binding.provider.as_str(),
                binding.transport.as_str()
            )
        });
        let _ = state.store.fail_todo(todo_id, &reason, None, "todo-runner").await;
        return Ok(());
    };

    let (system_prompt, user_prompt) =
        build_todo_execution_prompts(&todo, &workspace_label, &pinned_context_lines);

    let mut exec_meta = json!({
        "todo_id": todo.id,
        "todo_source": todo.source,
        "todo_priority": todo.priority.as_str(),
    });
    let resolved_working_dir = if let Some(ref ws) = bound_workspace {
        enrich_workspace_exec_metadata(state, &mut exec_meta, &ws.id, &workspace_root).await
    } else {
        workspace_root.clone()
    };

    let agent_id = format!("todo-{}-{}", binding.provider.as_str(), short_id(&todo.id));
    let step_id = format!("todo-run-{}", short_id(&Uuid::new_v4().to_string()));

    let (events_tx, mut events_rx) = mpsc::channel::<AdapterEvent>(32);
    let captured_conv_id = Arc::new(tokio::sync::Mutex::new(None::<String>));
    let conv_capture_c = captured_conv_id.clone();
    let store_c = state.store.clone();
    let todo_id_for_ev = todo.id.clone();
    let ev_handle = tokio::spawn(async move {
        while let Some(ev) = events_rx.recv().await {
            if let AdapterEvent::ConversationState { conversation_id, .. } = ev {
                let cid = conversation_id.trim().to_string();
                if !cid.is_empty() {
                    let mut guard = conv_capture_c.lock().await;
                    let changed = guard.as_deref() != Some(cid.as_str());
                    *guard = Some(cid.clone());
                    drop(guard);
                    if changed {
                        let _ = store_c
                            .update_todo(
                                &todo_id_for_ev,
                                lokiro_store::TodoUpdatePatch {
                                    conversation_id: Some(Some(cid)),
                                    ..Default::default()
                                },
                                "todo-runner",
                            )
                            .await;
                    }
                }
            }
        }
    });

    let ctx = ExecutionContext {
        workspace_id: effective_ws_id.clone(),
        run_id: None,
        step_id: step_id.clone(),
        agent_id: agent_id.clone(),
        task: synthetic_task,
        workspace_root: resolved_working_dir.clone(),
        working_dir: resolved_working_dir,
        mcp_server_url: Some(format!("http://127.0.0.1:{}/mcp", state.http_port)),
        prompt: user_prompt.clone(),
        system_prompt: Some(system_prompt.clone()),
        session_continuation: None,
        cache_key: Some(format!("lokiro:{effective_ws_id}:todo")),
        conversation_history: Vec::new(),
        model: binding.telemetry.adapter_model.clone(),
        effort: binding.effort,
        approval_handler: None,
        metadata: exec_meta,
    };

    let exec_res = adapter.execute(ctx, events_tx).await;
    let _ = ev_handle.await;

    // Re-check cancellation before writing terminal outcome.
    if state
        .store
        .get_todo(todo_id)
        .await
        .is_ok_and(|cur| cur.status == TodoStatus::Cancelled)
    {
        return Ok(());
    }

    let captured_cid = captured_conv_id.lock().await.clone();

    match exec_res {
        Ok(outcome) => {
            let final_cid = outcome
                .raw_output
                .as_ref()
                .and_then(|v| read_nonempty_json_str(v, "conversation_id"))
                .or(captured_cid);

            let effective_model = outcome
                .raw_output
                .as_ref()
                .and_then(|v| {
                    read_nonempty_json_str(v, "actual_model")
                        .or_else(|| read_nonempty_json_str(v, "effective_model"))
                        .or_else(|| read_nonempty_json_str(v, "resolved_model"))
                })
                .or_else(|| binding.telemetry.effective_model.clone())
                .or_else(|| binding.model.clone());

            if let Some(ref ws) = bound_workspace {
                let prompt_for_usage = format!("{system_prompt}\n\n{user_prompt}");
                record_antigravity_project_outcome(
                    state,
                    &ws.id,
                    None,
                    None,
                    Some(&agent_id),
                    "todo_exec",
                    &outcome,
                )
                .await;
                record_step_usage(
                    state,
                    &ws.id,
                    None,
                    None,
                    Some(&step_id),
                    Some(&agent_id),
                    binding.provider,
                    binding.transport,
                    effective_model.as_deref(),
                    "todo_exec",
                    &prompt_for_usage,
                    &outcome,
                )
                .await;
            }

            let (result_summary, result_payload) = parse_todo_execution_result(
                &todo,
                binding.provider,
                binding.transport,
                effective_model.as_deref(),
                &outcome,
            );

            state
                .store
                .complete_todo(
                    todo_id,
                    &result_summary,
                    result_payload,
                    final_cid.as_deref(),
                    &agent_id,
                )
                .await?;
            Ok(())
        }
        Err(err) => {
            state
                .store
                .fail_todo(todo_id, &err.to_string(), captured_cid.as_deref(), &agent_id)
                .await?;
            Ok(())
        }
    }
}

fn build_todo_execution_prompts(
    todo: &TodoItem,
    workspace_label: &str,
    pinned_context: &[String],
) -> (String, String) {
    let system_prompt = "You are Lokiro's automated To-Do Event Processor.\n\
        Handle the incoming event/task thoroughly and return a concise, actionable structured result.\n\
        When responding, include a strict JSON object (optionally inside a ```json fenced block) matching:\n\
        {\"summary\": \"1-3 sentence conclusion of what was handled and the outcome\", \"status\": \"ok\", \"actions_taken\": [\"...\"], \"findings\": [\"...\"], \"next_steps\": [\"...\"], \"data\": {}}".to_string();

    let payload_str = if todo.event_payload.is_null()
        || todo.event_payload.as_object().is_some_and(|m| m.is_empty())
    {
        "{}".to_string()
    } else {
        let pretty = serde_json::to_string_pretty(&todo.event_payload).unwrap_or_else(|_| "{}".to_string());
        lokiro_core::truncate_chars(&pretty, MAX_TODO_PROMPT_PAYLOAD_CHARS)
    };

    let ctx_section = if pinned_context.is_empty() {
        String::new()
    } else {
        format!("\n\n## Workspace Master Context\n{}", pinned_context.join("\n\n"))
    };

    let desc = if todo.description.trim().is_empty() {
        "(no extra description provided)"
    } else {
        todo.description.trim()
    };

    let user_prompt = format!(
        "## To-Do Event\n\
         - **ID**: `{id}`\n\
         - **Title**: {title}\n\
         - **Priority**: `{priority}`\n\
         - **Source**: `{source}`\n\
         - **Workspace**: {workspace_label}\n\n\
         ## Details\n\
         {desc}\n\n\
         ## Event Payload\n\
         ```json\n\
         {payload_str}\n\
         ```{ctx_section}",
        id = todo.id,
        title = todo.title,
        priority = todo.priority.as_str(),
        source = todo.source,
    );

    (system_prompt, user_prompt)
}

fn extract_json_object(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(val) = serde_json::from_str::<Value>(trimmed)
        && val.is_object()
    {
        return Some(val);
    }
    // Try ```json ... ``` fenced block
    if let Some(fence_start) = trimmed.find("```json").or_else(|| trimmed.find("```")) {
        let after_open = &trimmed[fence_start..];
        if let Some(nl) = after_open.find('\n') {
            let body = &after_open[nl + 1..];
            if let Some(fence_end) = body.find("```") {
                let candidate = body[..fence_end].trim();
                if let Ok(val) = serde_json::from_str::<Value>(candidate)
                    && val.is_object()
                {
                    return Some(val);
                }
            }
        }
    }
    // Fallback to outermost {...}
    if let Some(start) = trimmed.find('{')
        && let Some(end) = trimmed.rfind('}')
        && end > start
        && let Ok(val) = serde_json::from_str::<Value>(&trimmed[start..=end])
        && val.is_object()
    {
        return Some(val);
    }
    None
}

fn parse_todo_execution_result(
    todo: &TodoItem,
    provider: AgentProvider,
    transport: AgentTransport,
    model: Option<&str>,
    outcome: &lokiro_runtime::ExecutionOutcome,
) -> (String, Value) {
    let assistant_text = outcome
        .raw_output
        .as_ref()
        .and_then(|v| read_nonempty_json_str(v, "assistant_text"))
        .or_else(|| {
            let s = outcome.summary.trim();
            (!s.is_empty()).then(|| s.to_string())
        })
        .unwrap_or_else(|| format!("Processed todo '{}'", todo.title));

    let parsed_json = extract_json_object(&assistant_text)
        .or_else(|| extract_json_object(&outcome.summary));

    let summary_from_json = parsed_json.as_ref().and_then(|obj| {
        read_nonempty_json_str(obj, "summary")
            .or_else(|| read_nonempty_json_str(obj, "conclusion"))
            .or_else(|| read_nonempty_json_str(obj, "message"))
    });

    let raw_summary = summary_from_json.unwrap_or_else(|| assistant_text.clone());
    let result_summary = lokiro_core::truncate_chars(raw_summary.trim(), MAX_TODO_RESULT_SUMMARY_CHARS);

    let mut payload = serde_json::Map::new();
    payload.insert("status".to_string(), json!("ok"));
    payload.insert("provider".to_string(), json!(provider.as_str()));
    payload.insert("transport".to_string(), json!(transport.as_str()));
    if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
        payload.insert("model".to_string(), json!(m));
    }
    payload.insert("raw_summary".to_string(), json!(outcome.summary));
    if assistant_text != outcome.summary {
        payload.insert("assistant_text".to_string(), json!(assistant_text));
    }

    if let Some(Value::Object(parsed_map)) = parsed_json {
        for (k, v) in parsed_map {
            if !matches!(k.as_str(), "provider" | "transport" | "model") {
                payload.insert(k, v);
            }
        }
    }

    if let Some(ref usage) = outcome.usage
        && let Ok(usage_val) = serde_json::to_value(usage)
    {
        payload.insert("usage".to_string(), usage_val);
    }

    (result_summary, Value::Object(payload))
}
