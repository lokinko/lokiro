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

use lokiro_core::context::{ContextPacket, UpstreamHandoffSlice, build_context_packet};
use lokiro_core::policy::can_access_channel;
use lokiro_core::{LokiroError, LokiroResult, MasterContextDoc, RunStatus, TaskStatus};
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
            .with_description("Index of Master Context documents and full pinned contents")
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
                .with_title(format!("Run {} Plan", run.id))
                .with_description("Immutable CompiledPlan and live RunStep statuses")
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
                .with_title(format!("Task '{}' Context Packet", task.title))
                .with_description("Live bounded ContextPacket for task execution")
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
    docs_index: Vec<MasterContextIndexEntry<'a>>,
    pinned_docs: Vec<&'a MasterContextDoc>,
}

#[derive(Serialize)]
struct RunPlanResourcePayload {
    run_id: String,
    workspace_id: String,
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
                docs_index,
                pinned_docs,
            };
            serde_json::to_string_pretty(&payload).map_err(ser_err)?
        }
        LokiroResourceUri::RunPlan(run_id) => {
            let run = store.get_run(run_id).await.map_err(map_err)?;
            let steps = store.list_run_steps(run_id).await.map_err(map_err)?;
            let payload = RunPlanResourcePayload {
                run_id: run.id,
                workspace_id: run.workspace_id,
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

    let mut seen_upstream = BTreeSet::new();
    let mut upstream_handoffs = Vec::new();
    for edge in edges.iter().filter(|e| e.to_task_id == task_id) {
        if !seen_upstream.insert((edge.from_task_id.clone(), edge.kind)) {
            continue;
        }
        if let Some(pred_task) = task_map.get(edge.from_task_id.as_str()) {
            let pred_step = step_map.get(pred_task.id.as_str()).copied();
            let is_done = pred_task.status == TaskStatus::Done
                || pred_step.is_some_and(|s| s.status == TaskStatus::Done)
                || pred_step.is_some_and(|s| {
                    s.handoff_summary.is_some() || s.diff_summary.is_some()
                });
            if is_done {
                upstream_handoffs.push(UpstreamHandoffSlice {
                    task_id: pred_task.id.clone(),
                    task_title: pred_task.title.clone(),
                    edge_kind: edge.kind,
                    diff_summary: pred_step.and_then(|s| s.diff_summary.clone()),
                    handoff_summary: pred_step.and_then(|s| s.handoff_summary.clone()),
                });
            }
        }
    }

    let active_leases = store.list_active_leases(workspace_id).await?;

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

    Ok(build_context_packet(
        &task,
        run_id,
        &all_docs,
        upstream_handoffs,
        active_leases,
        visible_channels,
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
