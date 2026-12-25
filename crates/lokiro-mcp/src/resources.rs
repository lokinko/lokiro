//! MCP resource advertisement and resolution for Lokiro (`master-context`, `plan`, `packet`).

use std::collections::{BTreeSet, HashMap};

use rmcp::ErrorData as McpError;
use rmcp::model::{ListResourceTemplatesResult, ListResourcesResult, ReadResourceResult, Resource, ResourceContents, ResourceTemplate};
use serde::Serialize;

use lokiro_core::compiler::scopes_overlap;
use lokiro_core::context::{AncestorContextSlice, ContextPacket, SiblingTaskSlice, UpstreamHandoffSlice, build_context_packet_with_hierarchy};
use lokiro_core::policy::can_access_channel;
use lokiro_core::utils::{read_first_nonempty_json_str, read_nonempty_json_str};
use lokiro_core::{CompiledPlan, EdgeKind, ExecutionMode, LokiroError, LokiroResult, MasterContextDoc, RunMode, RunStatus, RunStep, TaskNode, TaskStatus, WorkflowRun};
use lokiro_store::Store;

pub const URI_TEMPLATE_MASTER_CONTEXT: &str = "lokiro://workspaces/{id}/master-context";
pub const URI_TEMPLATE_RUN_PLAN: &str = "lokiro://runs/{id}/plan";
pub const URI_TEMPLATE_TASK_PACKET: &str = "lokiro://tasks/{task_id}/packet";
pub const MAX_LISTED_RUN_RESOURCES_PER_WORKSPACE: usize = 20;
pub const MAX_LISTED_TASK_RESOURCES_PER_WORKSPACE: usize = 30;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LokiroResourceUri<'a> { WorkspaceMasterContext(&'a str), RunPlan(&'a str), TaskPacket(&'a str) }

/// Parses a `lokiro://...` resource URI into one of the 3 supported Lokiro resource kinds.
pub fn parse_resource_uri(uri: &str) -> Option<LokiroResourceUri<'_>> {
    let mut parts = uri.strip_prefix("lokiro://")?.split('/');
    let (kind, id, suffix) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || id.is_empty() { return None; }
    match (kind, suffix) {
        ("workspaces", "master-context") => Some(LokiroResourceUri::WorkspaceMasterContext(id)),
        ("runs", "plan") => Some(LokiroResourceUri::RunPlan(id)),
        ("tasks", "packet") => Some(LokiroResourceUri::TaskPacket(id)),
        _ => None,
    }
}

fn json_res(uri: impl Into<String>, name: impl Into<String>, title: impl Into<String>, desc: impl Into<String>) -> Resource {
    Resource::new(uri, name).with_title(title).with_description(desc).with_mime_type("application/json")
}

/// Returns the 3 canonical MCP resource templates for `resources/templates/list`.
pub fn list_resource_templates() -> ListResourceTemplatesResult {
    ListResourceTemplatesResult::with_all_items([
        (URI_TEMPLATE_MASTER_CONTEXT, "workspace-master-context", "Workspace Master Context", "Index of all MasterContextDoc records plus full content of pinned docs"),
        (URI_TEMPLATE_RUN_PLAN, "run-plan", "Workflow Run Compiled Plan", "Immutable CompiledPlan JSON and live RunStep statuses for a workflow run"),
        (URI_TEMPLATE_TASK_PACKET, "task-context-packet", "Task Context Packet", "Live token-budgeted ContextPacket for a task including pinned/scoped docs, upstream handoffs, active leases, and visible channels"),
    ].into_iter().map(|(u, n, t, d)| ResourceTemplate::new(u, n).with_title(t).with_description(d).with_mime_type("application/json")).collect())
}

const fn run_rank(s: RunStatus) -> u8 {
    match s { RunStatus::Running => 0, RunStatus::WaitingApproval => 1, RunStatus::Paused => 2, RunStatus::Pending => 3, RunStatus::Failed => 4, RunStatus::Completed => 5, RunStatus::Cancelled => 6 }
}
const fn task_rank(s: TaskStatus) -> u8 {
    match s { TaskStatus::Running => 0, TaskStatus::Claimed => 1, TaskStatus::InReview => 2, TaskStatus::Ready => 3, TaskStatus::Blocked => 4, TaskStatus::Backlog => 5, TaskStatus::Failed => 6, TaskStatus::Done => 7, TaskStatus::Cancelled => 8 }
}

/// Lists concrete resources from `store`, bounding per-workspace runs/tasks and keeping template fallbacks.
pub async fn list_resources(store: &Store) -> LokiroResult<ListResourcesResult> {
    let workspaces = store.list_workspaces().await?;
    let (mut resources, mut has_ws, mut has_run, mut has_task) = (Vec::new(), false, false, false);
    for ws in &workspaces {
        has_ws = true;
        let desc = |tail: &str| format!("Workspace '{}' ({}) — {tail}", ws.name, ws.root_path);
        resources.push(json_res(format!("lokiro://workspaces/{}/master-context", ws.id), format!("workspace:{}:master-context", ws.name), format!("{} Master Context", ws.name), desc("Index of Master Context documents and full pinned contents")));
        let mut runs = store.list_runs(&ws.id).await?;
        runs.sort_by(|a, b| run_rank(a.status).cmp(&run_rank(b.status)).then_with(|| b.created_at.cmp(&a.created_at)).then_with(|| a.id.cmp(&b.id)));
        for run in runs.iter().take(MAX_LISTED_RUN_RESOURCES_PER_WORKSPACE) {
            has_run = true;
            resources.push(json_res(format!("lokiro://runs/{}/plan", run.id), format!("run:{}:plan", run.id), format!("[{}] Run {} Plan", ws.name, run.id), desc("Immutable CompiledPlan and live RunStep statuses")));
        }
        let mut tasks = store.list_tasks(&ws.id, None).await?;
        tasks.sort_by(|a, b| task_rank(a.status).cmp(&task_rank(b.status)).then_with(|| b.updated_at.cmp(&a.updated_at)).then_with(|| a.id.cmp(&b.id)));
        for task in tasks.iter().take(MAX_LISTED_TASK_RESOURCES_PER_WORKSPACE) {
            has_task = true;
            resources.push(json_res(format!("lokiro://tasks/{}/packet", task.id), format!("task:{}:packet", task.id), format!("[{}] Task '{}' Context Packet", ws.name, task.title), desc("Live bounded ContextPacket for task execution")));
        }
    }
    for (present, uri, name, title, desc) in [
        (has_ws, URI_TEMPLATE_MASTER_CONTEXT, "workspace-master-context", "Workspace Master Context", "Index of all MasterContextDoc records plus pinned contents"),
        (has_run, URI_TEMPLATE_RUN_PLAN, "run-plan", "Workflow Run Compiled Plan", "Immutable CompiledPlan JSON and live RunStep statuses"),
        (has_task, URI_TEMPLATE_TASK_PACKET, "task-context-packet", "Task Context Packet", "Live token-budgeted ContextPacket for a task"),
    ] { if !present { resources.push(json_res(uri, name, title, desc)); } }
    Ok(ListResourcesResult::with_all_items(resources))
}

#[derive(Serialize)]
struct MasterContextIndexEntry<'a> { id: &'a str, slug: &'a str, title: &'a str, version: i64, pinned: bool, tags: &'a [String], updated_by: &'a str, updated_at: chrono::DateTime<chrono::Utc> }
#[derive(Serialize)]
struct MasterContextResourcePayload<'a> { workspace_id: &'a str, workspace_name: &'a str, workspace_root_path: &'a str, docs_index: Vec<MasterContextIndexEntry<'a>>, pinned_docs: Vec<&'a MasterContextDoc> }
#[derive(Serialize)]
struct RunPlanResourcePayload { run_id: String, workspace_id: String, workspace_name: String, workspace_root_path: String, status: RunStatus, run_mode: RunMode, execution_mode: ExecutionMode, plan_hash: String, compiled_plan: CompiledPlan, steps: Vec<RunStep> }

pub(crate) async fn find_latest_run_for_task(store: &Store, workspace_id: &str, task_id: Option<&str>, active_only: bool) -> LokiroResult<Option<WorkflowRun>> {
    let Some(tid) = task_id else { return Ok(None); };
    Ok(store.list_runs(workspace_id).await?.into_iter()
        .filter(|r| (!active_only || matches!(r.status, RunStatus::Running | RunStatus::WaitingApproval | RunStatus::Paused)) && r.compiled_plan.included_task_ids.iter().any(|id| id == tid))
        .max_by_key(|r| (r.status == RunStatus::Running, r.created_at)))
}

fn to_pretty_json(v: &impl Serialize) -> Result<String, McpError> {
    serde_json::to_string_pretty(v).map_err(|err| McpError::internal_error(format!("failed to serialize resource JSON: {err}"), None))
}

/// Reads and serializes one of the 3 Lokiro MCP resources as `application/json`.
pub async fn read_resource(store: &Store, uri: &str) -> Result<ReadResourceResult, McpError> {
    let parsed = parse_resource_uri(uri).ok_or_else(|| McpError::resource_not_found(format!("unknown resource URI: {uri}"), None))?;
    let json_text = match parsed {
        LokiroResourceUri::WorkspaceMasterContext(ws_id) => {
            let (ws, docs) = (store.get_workspace(ws_id).await.map_err(map_err)?, store.list_context_docs(ws_id).await.map_err(map_err)?);
            let docs_index = docs.iter().map(|d| MasterContextIndexEntry { id: &d.id, slug: &d.slug, title: &d.title, version: d.version, pinned: d.pinned, tags: &d.tags, updated_by: &d.updated_by, updated_at: d.updated_at }).collect();
            to_pretty_json(&MasterContextResourcePayload { workspace_id: &ws.id, workspace_name: &ws.name, workspace_root_path: &ws.root_path, docs_index, pinned_docs: docs.iter().filter(|d| d.pinned).collect() })?
        }
        LokiroResourceUri::RunPlan(run_id) => {
            let run = store.get_run(run_id).await.map_err(map_err)?;
            let (ws, steps) = (store.get_workspace(&run.workspace_id).await.map_err(map_err)?, store.list_run_steps(run_id).await.map_err(map_err)?);
            to_pretty_json(&RunPlanResourcePayload { run_id: run.id, workspace_id: run.workspace_id, workspace_name: ws.name, workspace_root_path: ws.root_path, status: run.status, run_mode: run.run_mode, execution_mode: run.execution_mode, plan_hash: run.plan_hash, compiled_plan: run.compiled_plan, steps })?
        }
        LokiroResourceUri::TaskPacket(task_id) => {
            let task = store.get_task(task_id).await.map_err(map_err)?;
            let matched_run_id = find_latest_run_for_task(store, &task.workspace_id, Some(task_id), false).await.map_err(map_err)?.map(|r| r.id);
            to_pretty_json(&assemble_context_packet(store, &task.workspace_id, task_id, matched_run_id.as_deref(), None).await.map_err(map_err)?)?
        }
    };
    Ok(ReadResourceResult::new(vec![ResourceContents::text(json_text, uri).with_mime_type("application/json")]))
}

/// Assembles a deterministic, token-budgeted [`ContextPacket`] for `(workspace_id, task_id)`.
pub async fn assemble_context_packet(store: &Store, workspace_id: &str, task_id: &str, run_id: Option<&str>, token_budget: Option<usize>) -> LokiroResult<ContextPacket> {
    let task = store.get_task(task_id).await?;
    if task.workspace_id != workspace_id { return Err(LokiroError::NotFound(format!("task '{task_id}' in workspace '{workspace_id}'"))); }

    let (all_docs, edges, all_tasks) = (store.list_context_docs(workspace_id).await?, store.list_edges(workspace_id).await?, store.list_tasks(workspace_id, None).await?);
    let task_map: HashMap<&str, &TaskNode> = all_tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let steps = if let Some(rid) = run_id { store.list_run_steps(rid).await? } else { Vec::new() };
    let step_map: HashMap<&str, &RunStep> = steps.iter().map(|s| (s.task_id.as_str(), s)).collect();

    let (mut seen_edges, mut seen_ids, mut candidates) = (BTreeSet::new(), BTreeSet::new(), Vec::new());
    for e in edges.iter().filter(|e| e.from_task_id == task_id) { if seen_edges.insert((e.to_task_id.clone(), e.kind)) { seen_ids.insert(e.to_task_id.clone()); candidates.push((e.to_task_id.clone(), e.kind)); } }
    for t in all_tasks.iter().filter(|t| t.parent_task_id.as_deref() == Some(task_id)) { if seen_ids.insert(t.id.clone()) { candidates.push((t.id.clone(), EdgeKind::HardDependency)); } }
    let latest_handoffs = store.latest_task_handoffs(workspace_id, &candidates.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>()).await?;
    let upstream_handoffs = candidates.into_iter().filter_map(|(cid, edge_kind)| {
        let child = task_map.get(cid.as_str()).copied()?;
        let (step, fb) = (step_map.get(child.id.as_str()).copied(), latest_handoffs.get(&child.id));
        let handoff_summary = step.and_then(|s| s.handoff_summary.clone()).or_else(|| fb.and_then(|f| f.0.clone()));
        let diff_summary = step.and_then(|s| s.diff_summary.clone()).or_else(|| fb.and_then(|f| f.1.clone()));
        let is_done = child.status == TaskStatus::Done || step.is_some_and(|s| s.status == TaskStatus::Done) || handoff_summary.is_some() || diff_summary.is_some();
        is_done.then(|| UpstreamHandoffSlice { task_id: child.id.clone(), task_title: child.title.clone(), edge_kind, diff_summary, handoff_summary })
    }).collect();

    let mut active_leases = store.list_active_leases(workspace_id).await?;
    if run_id.is_some() && (!task.write_scope.is_empty() || !task.read_scope.is_empty()) {
        active_leases.retain(|l| l.task_id == task.id || l.run_id.as_deref() == run_id
            || scopes_overlap(std::slice::from_ref(&l.glob_pattern), &task.write_scope) || scopes_overlap(std::slice::from_ref(&l.glob_pattern), &task.read_scope));
    }
    let visible_channels = if let Some(rid) = run_id {
        let run = store.get_run(rid).await?;
        if run.workspace_id != workspace_id { return Err(LokiroError::NotFound(format!("workflow run '{rid}' in workspace '{workspace_id}'"))); }
        run.compiled_plan.channels.iter().filter(|ch| can_access_channel(&run.compiled_plan, task_id, &ch.name)).cloned().collect()
    } else { Vec::new() };

    let (mut ancestors_rev, mut visited, mut curr) = (Vec::new(), BTreeSet::from([task.id.clone()]), &task);
    while let Some(pid) = curr.parent_task_id.as_deref().filter(|pid| !visited.contains(*pid)).map(str::to_string).or_else(|| {
        edges.iter().filter(|e| e.to_task_id == curr.id && !visited.contains(&e.from_task_id)).map(|e| e.from_task_id.as_str()).min().map(str::to_string)
    }) {
        if !visited.insert(pid.clone()) { break; }
        let Some(p) = task_map.get(pid.as_str()).copied() else { break; };
        ancestors_rev.push(AncestorContextSlice {
            task_id: p.id.clone(), title: p.title.clone(), description: p.description.clone(),
            decomposition_summary: read_nonempty_json_str(&p.metadata, "decomposition_summary"),
            shared_conversation_id: read_first_nonempty_json_str(&p.metadata, &["shared_conversation_id", "decomposition_conversation_id"]),
        });
        curr = p;
    }
    ancestors_rev.reverse();

    let mut sibling_tasks = Vec::new();
    if let Some(ref pid) = task.parent_task_id {
        let mut sibling_ids: Vec<String> = all_tasks.iter().filter(|t| t.id != task.id && t.status != TaskStatus::Cancelled && t.parent_task_id.as_deref() == Some(pid.as_str())).map(|t| t.id.clone()).collect();
        sibling_ids.sort();
        let sib_handoffs = store.latest_task_handoffs(workspace_id, &sibling_ids).await?;
        for sid in sibling_ids {
            if let Some(sib) = task_map.get(sid.as_str()).copied() {
                let handoff_summary = step_map.get(sid.as_str()).and_then(|s| s.handoff_summary.clone()).or_else(|| sib_handoffs.get(&sid).and_then(|f| f.0.clone()));
                sibling_tasks.push(SiblingTaskSlice { task_id: sib.id.clone(), title: sib.title.clone(), status: sib.status, write_scope: sib.write_scope.clone(), handoff_summary });
            }
        }
    }

    let mut shared_conversation_id = read_first_nonempty_json_str(&task.metadata, &["single_window_conversation_id", "shared_conversation_id", "parent_conversation_id"])
        .or_else(|| ancestors_rev.last().and_then(|p| p.shared_conversation_id.clone()));
    let shared_context_group = read_nonempty_json_str(&task.metadata, "shared_context_group").or_else(|| task.parent_task_id.clone());
    if shared_conversation_id.is_none() {
        let scopes: Vec<String> = run_id.map(|rid| [format!("ws:{workspace_id}:run:{rid}"), rid.to_string()]).into_iter().flatten().chain(std::iter::once(format!("ws:{workspace_id}"))).collect();
        let run_window_key = run_id.map(|rid| format!("window:run:{rid}"));
        let ws_window_key = format!("window:ws:{workspace_id}");
        let parents: Vec<&str> = run_window_key.as_deref().into_iter()
            .chain(std::iter::once(ws_window_key.as_str()))
            .chain(shared_context_group.as_deref())
            .chain(std::iter::once(task.id.as_str()))
            .collect();
        'lookup: for scope in &scopes {
            for pkey in &parents {
                if let Ok(Some(rec)) = store.get_shared_session(scope, pkey).await && !rec.conversation_id.trim().is_empty() {
                    shared_conversation_id = Some(rec.conversation_id.trim().to_string()); break 'lookup;
                }
            }
        }
    }
    Ok(build_context_packet_with_hierarchy(&task, run_id, &all_docs, upstream_handoffs, active_leases, visible_channels, ancestors_rev, sibling_tasks, shared_conversation_id, shared_context_group, token_budget))
}

fn map_err(err: LokiroError) -> McpError {
    match err { LokiroError::NotFound(msg) => McpError::resource_not_found(msg, None), LokiroError::Validation(msg) => McpError::invalid_params(msg, None), other => McpError::internal_error(other.to_string(), None) }
}
