//! MCP resource advertisement and resolution for Lokiro.
//!
//! Exposes the 3 Lokiro MCP resources:
//! - `lokiro://workspaces/{id}/master-context`
//! - `lokiro://runs/{id}/plan`
//! - `lokiro://tasks/{task_id}/packet`

use std::collections::{BTreeSet, HashMap};

use rmcp::ErrorData as McpError;
use rmcp::model::{
    ListResourceTemplatesResult, ListResourcesResult, ReadResourceResult, Resource,
    ResourceContents, ResourceTemplate,
};
use serde::Serialize;

use lokiro_core::compiler::scopes_overlap;
use lokiro_core::context::{
    AncestorContextSlice, ContextPacket, SiblingTaskSlice, UpstreamHandoffSlice,
    build_context_packet,
};
use lokiro_core::policy::can_access_channel;
use lokiro_core::{
    EdgeKind, LokiroError, LokiroResult, MasterContextDoc, RunStatus, TaskNode, TaskStatus,
};
use lokiro_store::Store;

pub const URI_TEMPLATE_MASTER_CONTEXT: &str = "lokiro://workspaces/{id}/master-context";
pub const URI_TEMPLATE_RUN_PLAN: &str = "lokiro://runs/{id}/plan";
pub const URI_TEMPLATE_TASK_PACKET: &str = "lokiro://tasks/{task_id}/packet";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LokiroResourceUri<'a> {
    WorkspaceMasterContext(&'a str),
    RunPlan(&'a str),
    TaskPacket(&'a str),
}

/// Parses a `lokiro://...` resource URI into one of the 3 supported Lokiro resource kinds.
pub fn parse_resource_uri(uri: &str) -> Option<LokiroResourceUri<'_>> {
    let rest = uri.strip_prefix("lokiro://")?;
    let mut parts = rest.split('/');
    let kind = parts.next()?;
    let id = parts.next()?;
    let suffix = parts.next()?;
    if parts.next().is_some() || id.is_empty() {
        return None;
    }

    match (kind, suffix) {
        ("workspaces", "master-context") => Some(LokiroResourceUri::WorkspaceMasterContext(id)),
        ("runs", "plan") => Some(LokiroResourceUri::RunPlan(id)),
        ("tasks", "packet") => Some(LokiroResourceUri::TaskPacket(id)),
        _ => None,
    }
}

/// Returns the 3 canonical MCP resource templates for `resources/templates/list`.
pub fn list_resource_templates() -> ListResourceTemplatesResult {
    let templates = vec![
        ResourceTemplate::new(URI_TEMPLATE_MASTER_CONTEXT, "workspace-master-context")
            .with_title("Workspace Master Context")
            .with_description(
                "Index of all MasterContextDoc records plus full content of pinned docs",
            )
            .with_mime_type("application/json"),
        ResourceTemplate::new(URI_TEMPLATE_RUN_PLAN, "run-plan")
            .with_title("Workflow Run Compiled Plan")
            .with_description(
                "Immutable CompiledPlan JSON and live RunStep statuses for a workflow run",
            )
            .with_mime_type("application/json"),
        ResourceTemplate::new(URI_TEMPLATE_TASK_PACKET, "task-context-packet")
            .with_title("Task Context Packet")
            .with_description(
                "Live token-budgeted ContextPacket for a task including pinned/scoped docs, upstream handoffs, active leases, and visible channels",
            )
            .with_mime_type("application/json"),
    ];

    ListResourceTemplatesResult::with_all_items(templates)
}

/// Lists concrete resources from `store`, ensuring all 3 Lokiro resource patterns remain
/// advertised even before concrete records exist.
pub async fn list_resources(store: &Store) -> LokiroResult<ListResourcesResult> {
    let workspaces = store.list_workspaces().await?;
    let mut resources = Vec::new();
    let mut has_workspace = false;
    let mut has_run = false;
    let mut has_task = false;

    for ws in &workspaces {
        has_workspace = true;
        resources.push(
            Resource::new(
                format!("lokiro://workspaces/{}/master-context", ws.id),
                format!("workspace:{}:master-context", ws.name),
            )
            .with_title(format!("{} Master Context", ws.name))
            .with_description(format!(
                "Workspace '{}' ({}) — Index of Master Context documents and full pinned contents",
                ws.name, ws.root_path
            ))
            .with_mime_type("application/json"),
        );

        let runs = store.list_runs(&ws.id).await?;
        for run in &runs {
            has_run = true;
            resources.push(
                Resource::new(
                    format!("lokiro://runs/{}/plan", run.id),
                    format!("run:{}:plan", run.id),
                )
                .with_title(format!("[{}] Run {} Plan", ws.name, run.id))
                .with_description(format!(
                    "Workspace '{}' ({}) — Immutable CompiledPlan and live RunStep statuses",
                    ws.name, ws.root_path
                ))
                .with_mime_type("application/json"),
            );
        }

        let tasks = store.list_tasks(&ws.id, None).await?;
        for task in &tasks {
            has_task = true;
            resources.push(
                Resource::new(
                    format!("lokiro://tasks/{}/packet", task.id),
                    format!("task:{}:packet", task.id),
                )
                .with_title(format!("[{}] Task '{}' Context Packet", ws.name, task.title))
                .with_description(format!(
                    "Workspace '{}' ({}) — Live bounded ContextPacket for task execution",
                    ws.name, ws.root_path
                ))
                .with_mime_type("application/json"),
            );
        }
    }

    if !has_workspace {
        resources.push(
            Resource::new(URI_TEMPLATE_MASTER_CONTEXT, "workspace-master-context")
                .with_title("Workspace Master Context")
                .with_description("Index of all MasterContextDoc records plus pinned contents")
                .with_mime_type("application/json"),
        );
    }
    if !has_run {
        resources.push(
            Resource::new(URI_TEMPLATE_RUN_PLAN, "run-plan")
                .with_title("Workflow Run Compiled Plan")
                .with_description("Immutable CompiledPlan JSON and live RunStep statuses")
                .with_mime_type("application/json"),
        );
    }
    if !has_task {
        resources.push(
            Resource::new(URI_TEMPLATE_TASK_PACKET, "task-context-packet")
                .with_title("Task Context Packet")
                .with_description("Live token-budgeted ContextPacket for a task")
                .with_mime_type("application/json"),
        );
    }

    Ok(ListResourcesResult::with_all_items(resources))
}

#[derive(Serialize)]
struct MasterContextIndexEntry<'a> {
    id: &'a str,
    slug: &'a str,
    title: &'a str,
    version: i64,
    pinned: bool,
    tags: &'a [String],
    updated_by: &'a str,
    updated_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Serialize)]
struct MasterContextResourcePayload<'a> {
    workspace_id: &'a str,
    workspace_name: &'a str,
    workspace_root_path: &'a str,
    docs_index: Vec<MasterContextIndexEntry<'a>>,
    pinned_docs: Vec<&'a MasterContextDoc>,
}

#[derive(Serialize)]
struct RunPlanResourcePayload {
    run_id: String,
    workspace_id: String,
    workspace_name: String,
    workspace_root_path: String,
    status: RunStatus,
    current_wave: usize,
    plan_hash: String,
    compiled_plan: lokiro_core::CompiledPlan,
    steps: Vec<lokiro_core::RunStep>,
}

/// Reads and serializes one of the 3 Lokiro MCP resources as `application/json`.
pub async fn read_resource(store: &Store, uri: &str) -> Result<ReadResourceResult, McpError> {
    let parsed = parse_resource_uri(uri)
        .ok_or_else(|| McpError::resource_not_found(format!("unknown resource URI: {uri}"), None))?;

    let json_text = match parsed {
        LokiroResourceUri::WorkspaceMasterContext(ws_id) => {
            let ws = store.get_workspace(ws_id).await.map_err(map_err)?;
            let docs = store.list_context_docs(&ws.id).await.map_err(map_err)?;
            let docs_index = docs
                .iter()
                .map(|d| MasterContextIndexEntry {
                    id: &d.id,
                    slug: &d.slug,
                    title: &d.title,
                    version: d.version,
                    pinned: d.pinned,
                    tags: &d.tags,
                    updated_by: &d.updated_by,
                    updated_at: d.updated_at,
                })
                .collect();
            let pinned_docs = docs.iter().filter(|d| d.pinned).collect();
            let payload = MasterContextResourcePayload {
                workspace_id: &ws.id,
                workspace_name: &ws.name,
                workspace_root_path: &ws.root_path,
                docs_index,
                pinned_docs,
            };
            serde_json::to_string_pretty(&payload).map_err(ser_err)?
        }
        LokiroResourceUri::RunPlan(run_id) => {
            let run = store.get_run(run_id).await.map_err(map_err)?;
            let ws = store.get_workspace(&run.workspace_id).await.map_err(map_err)?;
            let steps = store.list_run_steps(run_id).await.map_err(map_err)?;
            let payload = RunPlanResourcePayload {
                run_id: run.id,
                workspace_id: run.workspace_id,
                workspace_name: ws.name,
                workspace_root_path: ws.root_path,
                status: run.status,
                current_wave: run.current_wave,
                plan_hash: run.plan_hash,
                compiled_plan: run.compiled_plan,
                steps,
            };
            serde_json::to_string_pretty(&payload).map_err(ser_err)?
        }
        LokiroResourceUri::TaskPacket(task_id) => {
            let task = store.get_task(task_id).await.map_err(map_err)?;
            let runs = store
                .list_runs(&task.workspace_id)
                .await
                .map_err(map_err)?;
            let matched_run_id = runs
                .iter()
                .filter(|r| r.compiled_plan.included_task_ids.iter().any(|id| id == task_id))
                .max_by_key(|r| (r.status == RunStatus::Running, r.created_at))
                .map(|r| r.id.clone());

            let packet = assemble_context_packet(
                store,
                &task.workspace_id,
                task_id,
                matched_run_id.as_deref(),
                None,
            )
            .await
            .map_err(map_err)?;
            serde_json::to_string_pretty(&packet).map_err(ser_err)?
        }
    };

    Ok(ReadResourceResult::new(vec![
        ResourceContents::text(json_text, uri).with_mime_type("application/json"),
    ]))
}

/// Assembles a deterministic, token-budgeted [`ContextPacket`] for `(workspace_id, task_id)`.
pub async fn assemble_context_packet(
    store: &Store,
    workspace_id: &str,
    task_id: &str,
    run_id: Option<&str>,
    token_budget: Option<usize>,
) -> LokiroResult<ContextPacket> {
    let task = store.get_task(task_id).await?;
    if task.workspace_id != workspace_id {
        return Err(LokiroError::NotFound(format!(
            "task '{task_id}' in workspace '{workspace_id}'"
        )));
    }

    let all_docs = store.list_context_docs(workspace_id).await?;
    let edges = store.list_edges(workspace_id).await?;
    let all_tasks = store.list_tasks(workspace_id, None).await?;
    let task_map: HashMap<&str, &lokiro_core::TaskNode> =
        all_tasks.iter().map(|t| (t.id.as_str(), t)).collect();

    let steps = if let Some(rid) = run_id {
        store.list_run_steps(rid).await?
    } else {
        Vec::new()
    };
    let step_map: HashMap<&str, &lokiro_core::RunStep> =
        steps.iter().map(|s| (s.task_id.as_str(), s)).collect();

    let mut seen_upstream_edges = BTreeSet::new();
    let mut seen_upstream_ids = BTreeSet::new();
    let mut candidates: Vec<(String, EdgeKind)> = Vec::new();
    for edge in edges.iter().filter(|e| e.from_task_id == task_id) {
        if seen_upstream_edges.insert((edge.to_task_id.clone(), edge.kind)) {
            seen_upstream_ids.insert(edge.to_task_id.clone());
            candidates.push((edge.to_task_id.clone(), edge.kind));
        }
    }
    for t in all_tasks
        .iter()
        .filter(|t| t.parent_task_id.as_deref() == Some(task_id))
    {
        if !seen_upstream_ids.contains(&t.id) {
            seen_upstream_ids.insert(t.id.clone());
            candidates.push((t.id.clone(), EdgeKind::HardDependency));
        }
    }

    let candidate_ids: Vec<String> = candidates.iter().map(|(id, _)| id.clone()).collect();
    let latest_handoffs = store
        .latest_task_handoffs(workspace_id, &candidate_ids)
        .await?;

    let mut upstream_handoffs = Vec::new();
    for (child_id, edge_kind) in candidates {
        if let Some(child_task) = task_map.get(child_id.as_str()) {
            let child_step = step_map.get(child_task.id.as_str()).copied();
            let fallback = latest_handoffs.get(&child_task.id);
            let handoff_summary = child_step
                .and_then(|s| s.handoff_summary.clone())
                .or_else(|| fallback.and_then(|f| f.0.clone()));
            let diff_summary = child_step
                .and_then(|s| s.diff_summary.clone())
                .or_else(|| fallback.and_then(|f| f.1.clone()));
            let is_done = child_task.status == TaskStatus::Done
                || child_step.is_some_and(|s| s.status == TaskStatus::Done)
                || handoff_summary.is_some()
                || diff_summary.is_some();
            if is_done {
                upstream_handoffs.push(UpstreamHandoffSlice {
                    task_id: child_task.id.clone(),
                    task_title: child_task.title.clone(),
                    edge_kind,
                    diff_summary,
                    handoff_summary,
                });
            }
        }
    }

    let mut active_leases = store.list_active_leases(workspace_id).await?;
    if run_id.is_some() && (!task.write_scope.is_empty() || !task.read_scope.is_empty()) {
        active_leases.retain(|lease| {
            lease.task_id == task.id
                || lease.run_id.as_deref() == run_id
                || scopes_overlap(&[lease.glob_pattern.clone()], &task.write_scope)
                || scopes_overlap(&[lease.glob_pattern.clone()], &task.read_scope)
        });
    }

    let visible_channels = if let Some(rid) = run_id {
        let run = store.get_run(rid).await?;
        if run.workspace_id != workspace_id {
            return Err(LokiroError::NotFound(format!(
                "workflow run '{rid}' in workspace '{workspace_id}'"
            )));
        }
        run.compiled_plan
            .channels
            .iter()
            .filter(|ch| can_access_channel(&run.compiled_plan, task_id, &ch.name))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };

    let packet = build_context_packet(
        &task,
        run_id,
        &all_docs,
        upstream_handoffs,
        active_leases,
        visible_channels,
        token_budget,
    );

    // Build ancestor chain (root -> ... -> parent) with cycle guard
    let mut ancestors_rev: Vec<AncestorContextSlice> = Vec::new();
    let mut visited_ancestors: BTreeSet<String> = BTreeSet::new();
    visited_ancestors.insert(task.id.clone());

    let mut curr_task: &TaskNode = &task;
    loop {
        let next_parent_id = curr_task
            .parent_task_id
            .as_deref()
            .filter(|pid| !visited_ancestors.contains(*pid))
            .map(str::to_string)
            .or_else(|| {
                let mut candidates: Vec<&str> = edges
                    .iter()
                    .filter(|e| {
                        e.to_task_id == curr_task.id && !visited_ancestors.contains(&e.from_task_id)
                    })
                    .map(|e| e.from_task_id.as_str())
                    .collect();
                candidates.sort_unstable();
                candidates.first().map(|s| (*s).to_string())
            });

        let Some(pid) = next_parent_id else {
            break;
        };
        if !visited_ancestors.insert(pid.clone()) {
            break;
        }
        let Some(parent_node) = task_map.get(pid.as_str()).copied() else {
            break;
        };

        let decomposition_summary = parent_node
            .metadata
            .get("decomposition_summary")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let shared_conv = parent_node
            .metadata
            .get("shared_conversation_id")
            .or_else(|| parent_node.metadata.get("decomposition_conversation_id"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        ancestors_rev.push(AncestorContextSlice {
            task_id: parent_node.id.clone(),
            title: parent_node.title.clone(),
            description: parent_node.description.clone(),
            decomposition_summary,
            shared_conversation_id: shared_conv,
        });
        curr_task = parent_node;
    }
    ancestors_rev.reverse();

    // Collect sibling subtasks sharing the same parent_task_id
    let mut sibling_tasks = Vec::new();
    if let Some(ref pid) = task.parent_task_id {
        let mut sibling_ids: Vec<String> = all_tasks
            .iter()
            .filter(|t| {
                t.id != task.id
                    && t.status != TaskStatus::Cancelled
                    && t.parent_task_id.as_deref() == Some(pid.as_str())
            })
            .map(|t| t.id.clone())
            .collect();
        sibling_ids.sort();
        let sibling_handoffs = store
            .latest_task_handoffs(workspace_id, &sibling_ids)
            .await?;

        for sid in sibling_ids {
            if let Some(sib) = task_map.get(sid.as_str()).copied() {
                let sib_step = step_map.get(sid.as_str()).copied();
                let handoff_summary = sib_step
                    .and_then(|s| s.handoff_summary.clone())
                    .or_else(|| sibling_handoffs.get(&sid).and_then(|f| f.0.clone()));
                sibling_tasks.push(SiblingTaskSlice {
                    task_id: sib.id.clone(),
                    title: sib.title.clone(),
                    status: sib.status,
                    write_scope: sib.write_scope.clone(),
                    handoff_summary,
                });
            }
        }
    }

    let read_nonempty_meta = |key: &str| -> Option<String> {
        task.metadata
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    };
    let mut shared_conversation_id = read_nonempty_meta("shared_conversation_id")
        .or_else(|| read_nonempty_meta("parent_conversation_id"))
        .or_else(|| {
            ancestors_rev
                .last()
                .and_then(|p| p.shared_conversation_id.clone())
        });
    let shared_context_group =
        read_nonempty_meta("shared_context_group").or_else(|| task.parent_task_id.clone());

    if shared_conversation_id.is_none() {
        let mut scope_candidates = Vec::new();
        if let Some(rid) = run_id {
            scope_candidates.push(format!("ws:{workspace_id}:run:{rid}"));
            scope_candidates.push(rid.to_string());
        }
        scope_candidates.push(format!("ws:{workspace_id}"));

        let mut parent_candidates = Vec::new();
        if let Some(ref group_id) = shared_context_group {
            parent_candidates.push(group_id.as_str());
        }
        parent_candidates.push(task.id.as_str());

        'session_lookup: for scope in &scope_candidates {
            for parent_key in &parent_candidates {
                if let Ok(Some(rec)) = store.get_shared_session(scope, parent_key).await {
                    let cid = rec.conversation_id.trim();
                    if !cid.is_empty() {
                        shared_conversation_id = Some(cid.to_string());
                        break 'session_lookup;
                    }
                }
            }
        }
    }

    Ok(packet.with_hierarchy_budgeted(
        ancestors_rev,
        sibling_tasks,
        shared_conversation_id,
        shared_context_group,
        token_budget,
    ))
}

fn map_err(err: LokiroError) -> McpError {
    match err {
        LokiroError::NotFound(msg) => McpError::resource_not_found(msg, None),
        LokiroError::Validation(msg) => McpError::invalid_params(msg, None),
        other => McpError::internal_error(other.to_string(), None),
    }
}

fn ser_err(err: serde_json::Error) -> McpError {
    McpError::internal_error(format!("failed to serialize resource JSON: {err}"), None)
}
