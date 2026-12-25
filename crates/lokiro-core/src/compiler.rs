//! DAG Workflow Compiler for Lokiro (deterministic Bottom-Up plans, bounded discovery, SHA-256 `plan_hash`).

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use chrono::Utc;
use globset::Glob;
use serde::Serialize;

use crate::context::select_relevant_doc_ids;
use crate::model::{
    ApprovalPolicy, CompileOptions, CompiledChannelSpec, CompiledPlan, CompilerDiagnostic, ContextPlanEntry, DiagnosticSeverity, DiscoveryMode, ExecutionOrder,
    IsolationMode, LokiroError, LokiroResult, MAX_CHILDREN_PER_PARENT, MasterContextDoc, PlannedTask, TaskAuthorType, TaskEdge, TaskNode, TaskStatus, VisibilityEntry,
};
use crate::utils::sha256_hex;

/// Normalizes a workspace-relative scope path or glob pattern.
pub fn normalize_scope_pattern(raw: &str) -> String {
    let owned = raw.trim().replace('\\', "/");
    let mut s = owned.as_str();
    while let Some(rest) = s.strip_prefix("./") { s = rest; }
    let s = s.trim_start_matches('/');
    if s.ends_with('/') { format!("{s}**") } else { s.to_string() }
}

fn literal_prefix_for_overlap(pattern: &str) -> Option<&str> {
    let prefix = match pattern.find(['*', '?', '[', '{']) {
        None => pattern,
        Some(idx) => pattern[..idx].rfind('/').map_or("", |slash| &pattern[..slash]),
    };
    let trimmed = prefix.trim_end_matches('/');
    (!trimmed.is_empty()).then_some(trimmed)
}

fn generate_probe_paths(pattern: &str) -> Vec<String> {
    if !pattern.contains(['*', '?', '[', '{']) { return vec![pattern.to_string()]; }
    let expanded_list = if let (Some(open), Some(close)) = (pattern.find('{'), pattern.find('}')) && open < close {
        let (h, body, t) = (&pattern[..open], &pattern[open + 1..close], &pattern[close + 1..]);
        let out: Vec<String> = body.split(',').take(8).map(|alt| format!("{h}{alt}{t}")).collect();
        if out.is_empty() { vec![pattern.to_string()] } else { out }
    } else { vec![pattern.to_string()] };

    let mut probes = BTreeSet::new();
    for expanded in expanded_list {
        for multi_rep in ["a/b", "a"] {
            let (mut probe, mut chars) = (String::new(), expanded.chars().peekable());
            while let Some(c) = chars.next() {
                match c {
                    '*' if chars.peek() == Some(&'*') => { chars.next(); probe.push_str(multi_rep); }
                    '*' => probe.push_str("probe"),
                    '?' => probe.push('x'),
                    '[' => { probe.push('x'); for ch in chars.by_ref() { if ch == ']' { break; } } }
                    _ => probe.push(c),
                }
            }
            let cleaned = normalize_scope_pattern(&probe.replace("//", "/"));
            if !cleaned.is_empty() { probes.insert(cleaned); }
        }
    }
    probes.into_iter().collect()
}

fn patterns_overlap_single(pa: &str, pb: &str) -> bool {
    let (a, b) = (normalize_scope_pattern(pa), normalize_scope_pattern(pb));
    if matches!(a.as_str(), "" | "*" | "**" | "**/*") || matches!(b.as_str(), "" | "*" | "**" | "**/*") { return true; }
    let matches_any = |pat: &str, probes: &[String]| Glob::new(pat).ok().map(|g| g.compile_matcher()).is_some_and(|m| probes.iter().any(|p| m.is_match(p)));
    if matches_any(&a, &generate_probe_paths(&b)) || matches_any(&b, &generate_probe_paths(&a)) { return true; }
    let is_dir_prefix = |pref: &str, path: &str| pref == path || path.strip_prefix(pref).is_some_and(|r| r.starts_with('/'));
    matches!((literal_prefix_for_overlap(&a), literal_prefix_for_overlap(&b)), (Some(la), Some(lb)) if is_dir_prefix(la, lb) || is_dir_prefix(lb, la))
}

/// Returns `true` if any pattern in `patterns_a` overlaps with any pattern in `patterns_b`.
pub fn scopes_overlap(patterns_a: &[String], patterns_b: &[String]) -> bool {
    patterns_a.iter().any(|pa| patterns_b.iter().any(|pb| patterns_overlap_single(pa, pb)))
}

fn task_priority_order_key(task: &TaskNode) -> (Reverse<i32>, chrono::DateTime<Utc>, &str) {
    (Reverse(task.priority), task.created_at, task.id.as_str())
}

fn format_task_label(task: &TaskNode) -> String {
    let short_id: String = task.id.chars().take(8).collect();
    let title = task.title.trim();
    if title.is_empty() { short_id } else { format!("{title} ({short_id})") }
}

fn preview_worktree_branch(task_id: &str) -> String {
    let sanitized: String = task_id.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(*c, '-' | '_')).take(8).collect();
    format!("lokiro/task/{}", if sanitized.is_empty() { "task" } else { &sanitized })
}

fn register_ch(topics: &mut BTreeMap<String, String>, chs: &mut BTreeSet<String>, name: String, topic: impl FnOnce() -> String) {
    topics.entry(name.clone()).or_insert_with(topic);
    chs.insert(name);
}

fn compute_descendants(ids: &[String], adj: &HashMap<String, BTreeSet<String>>) -> HashMap<String, HashSet<String>> {
    ids.iter().map(|start| {
        let (mut visited, mut q) = (HashSet::new(), VecDeque::from([start.as_str()]));
        while let Some(curr) = q.pop_front() {
            if let Some(ns) = adj.get(curr) { for next in ns { if visited.insert(next.clone()) { q.push_back(next.as_str()); } } }
        }
        (start.clone(), visited)
    }).collect()
}

fn extract_cycle_path(remaining: &BTreeSet<String>, adj: &HashMap<String, BTreeSet<String>>) -> Vec<String> {
    fn dfs<'a>(u: &'a str, remaining: &'a BTreeSet<String>, adj: &'a HashMap<String, BTreeSet<String>>, state: &mut HashMap<&'a str, u8>, stack: &mut Vec<String>) -> Option<Vec<String>> {
        state.insert(u, 1);
        stack.push(u.to_string());
        for v in adj.get(u).into_iter().flatten().filter(|v| remaining.contains(*v)) {
            match state.get(v.as_str()).copied().unwrap_or(0) {
                1 => { let mut c = stack[stack.iter().position(|x| x == v).unwrap_or(0)..].to_vec(); c.push(v.clone()); return Some(c); }
                0 => if let Some(cycle) = dfs(v, remaining, adj, state, stack) { return Some(cycle); },
                _ => {}
            }
        }
        stack.pop();
        state.insert(u, 2);
        None
    }
    let (mut state, mut stack) = (HashMap::new(), Vec::new());
    for node in remaining {
        if state.get(node.as_str()).copied().unwrap_or(0) == 0 && let Some(cycle) = dfs(node, remaining, adj, &mut state, &mut stack) { return cycle; }
    }
    remaining.iter().cloned().collect()
}

#[derive(Serialize)]
struct CanonicalPlanHashInput<'a> {
    workspace_id: &'a str, entry_task_ids: &'a [String], included_task_ids: &'a [String], execution_order: ExecutionOrder,
    leaf_task_ids: &'a [String], human_confirm_task_ids: &'a [String], tasks: &'a [PlannedTask], channels: &'a [CompiledChannelSpec],
    visibility_matrix: &'a [VisibilityEntry], context_plan: &'a [ContextPlanEntry], diagnostics: &'a [CompilerDiagnostic], has_errors: bool,
}

/// Compiles a workflow DAG starting from arbitrary `entry_task_ids` without Master Context docs.
pub fn compile_workflow(tasks: &[TaskNode], edges: &[TaskEdge], entry_task_ids: &[String], options: &CompileOptions) -> LokiroResult<CompiledPlan> {
    compile_workflow_with_docs(tasks, edges, &[], entry_task_ids, options)
}

/// Compiles a workflow DAG starting from arbitrary `entry_task_ids`, including Master Context doc planning.
pub fn compile_workflow_with_docs(tasks: &[TaskNode], edges: &[TaskEdge], docs: &[MasterContextDoc], entry_task_ids: &[String], options: &CompileOptions) -> LokiroResult<CompiledPlan> {
    let raw_entries = if entry_task_ids.is_empty() { &options.entry_task_ids } else { entry_task_ids };
    if raw_entries.is_empty() { return Err(LokiroError::Validation("entry_task_ids must not be empty".to_string())); }

    let mut task_map: HashMap<String, &TaskNode> = HashMap::with_capacity(tasks.len());
    for t in tasks {
        if task_map.insert(t.id.clone(), t).is_some() { return Err(LokiroError::Validation(format!("duplicate task id in input: '{}'", t.id))); }
    }
    let (mut entry_set, mut workspace_id): (BTreeSet<String>, Option<String>) = (BTreeSet::new(), None);
    for id in raw_entries {
        let task = task_map.get(id).ok_or_else(|| LokiroError::NotFound(format!("entry task '{id}' not found")))?;
        if task.status == TaskStatus::Cancelled { return Err(LokiroError::Validation(format!("entry task '{id}' is cancelled and cannot be executed"))); }
        match &workspace_id {
            Some(ws) if ws != &task.workspace_id => return Err(LokiroError::Validation("all entry tasks must belong to the same workspace".to_string())),
            None => workspace_id = Some(task.workspace_id.clone()),
            _ => {}
        }
        entry_set.insert(id.clone());
    }
    let (workspace_id, sorted_entries) = (workspace_id.unwrap_or_default(), entry_set.iter().cloned().collect::<Vec<_>>());

    let mut outgoing: HashMap<&str, Vec<&TaskEdge>> = HashMap::new();
    for edge in edges.iter().filter(|e| e.workspace_id == workspace_id && task_map.contains_key(&e.from_task_id) && task_map.contains_key(&e.to_task_id)) {
        outgoing.entry(edge.from_task_id.as_str()).or_default().push(edge);
    }
    for list in outgoing.values_mut() { list.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.to_task_id.cmp(&b.to_task_id)).then_with(|| a.id.cmp(&b.id))); }

    let (mut diagnostics, mut has_errors) = (Vec::new(), false);
    let mut push_diag = |code: &str, severity, message, task_ids: Vec<String>| diagnostics.push(CompilerDiagnostic { code: code.to_string(), severity, message, task_ids });

    // Step 1: Arbitrary entry-node BFS downstream slicing
    let (mut included_set, mut bfs_queue, mut skipped_cancelled) = (entry_set.clone(), VecDeque::from(sorted_entries.clone()), BTreeSet::new());
    while let Some(u) = bfs_queue.pop_front() {
        for edge in outgoing.get(u.as_str()).into_iter().flatten() {
            let target = task_map[&edge.to_task_id];
            if target.status == TaskStatus::Cancelled {
                if skipped_cancelled.insert(target.id.clone()) {
                    push_diag("CANCELLED_DOWNSTREAM_SKIPPED", DiagnosticSeverity::Info, format!("skipped cancelled downstream task '{}' reachable from '{}'", format_task_label(target), format_task_label(task_map[&u])), vec![target.id.clone()]);
                }
                continue;
            }
            if included_set.insert(target.id.clone()) { bfs_queue.push_back(target.id.clone()); }
        }
    }
    for id in included_set.iter().filter(|id| !entry_set.contains(*id) && task_map[*id].status == TaskStatus::Done) {
        push_diag("DONE_TASK_SATISFIED", DiagnosticSeverity::Info, format!("downstream task '{}' is already done and remains satisfied without re-execution", format_task_label(task_map[id])), vec![id.clone()]);
    }
    let included_task_ids: Vec<String> = included_set.iter().cloned().collect();

    // Step 2: Hierarchy & authorship guardrails + leaf identification (unified Bottom-Up strategy)
    let mut children_by_parent: BTreeMap<String, BTreeSet<String>> = included_task_ids.iter().map(|id| (id.clone(), BTreeSet::new())).collect();
    for id in &included_task_ids {
        if let Some(ref pid) = task_map[id].parent_task_id && included_set.contains(pid) { children_by_parent.entry(pid.clone()).or_default().insert(id.clone()); }
    }
    for edge in edges.iter().filter(|e| e.workspace_id == workspace_id && included_set.contains(&e.from_task_id) && included_set.contains(&e.to_task_id)) {
        children_by_parent.entry(edge.from_task_id.clone()).or_default().insert(edge.to_task_id.clone());
    }
    for (parent_id, children) in &children_by_parent {
        let parent_task = task_map[parent_id];
        if children.len() > MAX_CHILDREN_PER_PARENT {
            has_errors = true;
            let tids = std::iter::once(parent_id.clone()).chain(children.iter().cloned()).collect();
            push_diag("HIERARCHY_MAX_CHILDREN_EXCEEDED", DiagnosticSeverity::Error, format!("task '{}' has {} child nodes, exceeding max {MAX_CHILDREN_PER_PARENT} per layer", format_task_label(parent_task), children.len()), tids);
        }
        if parent_task.created_by_type == TaskAuthorType::Agent {
            for child_id in children.iter().filter(|cid| task_map[*cid].created_by_type == TaskAuthorType::Agent) {
                has_errors = true;
                push_diag("AGENT_SUBTASK_DEPTH_EXCEEDED", DiagnosticSeverity::Error, format!("agent-created task '{}' cannot have agent-created child '{}' (agents may only create 1 layer beneath human-created nodes)", format_task_label(parent_task), format_task_label(task_map[child_id])), vec![parent_id.clone(), child_id.clone()]);
            }
        }
    }

    let leaf_set: BTreeSet<String> = included_task_ids.iter().filter(|id| children_by_parent.get(*id).is_none_or(BTreeSet::is_empty)).cloned().collect();
    let leaf_task_ids: Vec<String> = leaf_set.iter().cloned().collect();
    let human_confirm_set: BTreeSet<String> = included_task_ids.iter().filter(|id| leaf_set.contains(*id) || matches!(task_map[*id].approval_policy, ApprovalPolicy::OnComplete | ApprovalPolicy::Always)).cloned().collect();
    let human_confirm_task_ids: Vec<String> = human_confirm_set.iter().cloned().collect();
    if !leaf_task_ids.is_empty() {
        push_diag("LEAF_HUMAN_CONFIRMATION_ENABLED", DiagnosticSeverity::Info, format!("{} bottom leaf case(s) scheduled first and require explicit human confirmation before parent tasks unlock", leaf_task_ids.len()), leaf_task_ids.clone());
    }

    // Step 3: Kahn topological sort & exact cycle extraction (Bottom-Up: child -> parent; preds == children_by_parent)
    let mut internal_adj: HashMap<String, BTreeSet<String>> = included_task_ids.iter().map(|id| (id.clone(), BTreeSet::new())).collect();
    let mut indeg: HashMap<String, usize> = children_by_parent.iter().map(|(p, c)| (p.clone(), c.len())).collect();
    let mut topo_depth: HashMap<String, usize> = included_task_ids.iter().map(|id| (id.clone(), 0)).collect();
    for (parent_id, children) in &children_by_parent {
        for child_id in children { internal_adj.entry(child_id.clone()).or_default().insert(parent_id.clone()); }
    }

    let mut ready_queue: BTreeSet<(Reverse<i32>, chrono::DateTime<Utc>, String)> = included_task_ids.iter()
        .filter(|id| indeg[*id] == 0).map(|id| { let (rev_prio, created_at, tid) = task_priority_order_key(task_map[id]); (rev_prio, created_at, tid.to_string()) }).collect();
    let mut visited_count = 0usize;
    let mut kahn_rank: HashMap<String, usize> = HashMap::with_capacity(included_task_ids.len());
    while let Some((_, _, u)) = ready_queue.pop_first() {
        kahn_rank.insert(u.clone(), visited_count);
        visited_count += 1;
        let u_depth = topo_depth[&u];
        for v in internal_adj.get(&u).into_iter().flatten() {
            let d = topo_depth.get_mut(v).expect("included task in topo_depth");
            *d = (*d).max(u_depth + 1);
            let deg = indeg.get_mut(v).expect("included task in indeg");
            *deg -= 1;
            if *deg == 0 { let (rev_prio, created_at, tid) = task_priority_order_key(task_map[v]); ready_queue.insert((rev_prio, created_at, tid.to_string())); }
        }
    }
    if visited_count < included_task_ids.len() {
        let remaining: BTreeSet<String> = indeg.iter().filter(|&(_, &deg)| deg > 0).map(|(id, _)| id.clone()).collect();
        return Err(LokiroError::CycleDetected(extract_cycle_path(&remaining, &internal_adj)));
    }
    for id in included_task_ids.iter().filter(|id| task_map[*id].isolation_mode == IsolationMode::SharedLock && task_map[*id].write_scope.is_empty()) {
        push_diag("EMPTY_WRITE_SCOPE_WILDCARD", DiagnosticSeverity::Warning, format!("shared_lock task '{}' has empty write_scope; conservatively treated as '**/*'", format_task_label(task_map[id])), vec![id.clone()]);
    }

    // Step 4: Detect concurrent GitWorktree write_scope overlap for incomparable DAG tasks
    let descendants = compute_descendants(&included_task_ids, &internal_adj);
    for (i, id_a) in included_task_ids.iter().enumerate() {
        let task_a = task_map[id_a];
        if task_a.isolation_mode != IsolationMode::GitWorktree { continue; }
        for id_b in included_task_ids.iter().skip(i + 1) {
            let task_b = task_map[id_b];
            if task_b.isolation_mode == IsolationMode::GitWorktree && !descendants[id_a].contains(id_b) && !descendants[id_b].contains(id_a) && scopes_overlap(&task_a.write_scope, &task_b.write_scope) {
                push_diag("WORKTREE_MERGE_OVERLAP", DiagnosticSeverity::Warning, format!("git_worktree tasks '{}' and '{}' have overlapping write_scope; plan merge reconciliation", format_task_label(task_a), format_task_label(task_b)), vec![id_a.clone(), id_b.clone()]);
            }
        }
    }

    // Step 5: Order PlannedTasks deterministically (depth ASC, priority DESC (P0 > P1 > P2 > P3), created_at ASC, id ASC, kahn_rank ASC)
    let mut ordered_tasks: Vec<&TaskNode> = included_task_ids.iter().map(|id| task_map[id]).collect();
    ordered_tasks.sort_by(|a, b| {
        topo_depth[&a.id].cmp(&topo_depth[&b.id])
            .then_with(|| task_priority_order_key(a).cmp(&task_priority_order_key(b)))
            .then_with(|| kahn_rank.get(&a.id).cmp(&kahn_rank.get(&b.id)))
    });
    let planned_tasks: Vec<PlannedTask> = ordered_tasks.into_iter().map(|t| PlannedTask {
        task_id: t.id.clone(), isolation_mode: t.isolation_mode, write_scope: t.write_scope.clone(), assigned_agent_id: t.assigned_agent_id.clone(),
        worktree_branch: (t.isolation_mode == IsolationMode::GitWorktree).then(|| preview_worktree_branch(&t.id)),
        is_leaf: leaf_set.contains(&t.id), requires_human_confirmation: human_confirm_set.contains(&t.id), created_by_type: t.created_by_type,
        depends_on_task_ids: children_by_parent.get(&t.id).map(|set| set.iter().cloned().collect()).unwrap_or_default(),
    }).collect();

    // Step 6: Compiled bounded discovery visibility matrix & channels
    let mut channel_declared_tasks: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for id in included_task_ids.iter().filter(|id| task_map[*id].discovery_policy.mode == DiscoveryMode::ChannelScoped) {
        for ch in &task_map[id].discovery_policy.allowed_channels { channel_declared_tasks.entry(ch.clone()).or_default().insert(id.clone()); }
    }
    let (mut visibility_matrix, mut channel_participants, mut channel_topics) = (Vec::with_capacity(included_task_ids.len()), BTreeMap::<String, BTreeSet<String>>::new(), BTreeMap::<String, String>::new());
    for id in &included_task_ids {
        let t = task_map[id];
        let (mut peers, mut chs) = (BTreeSet::new(), BTreeSet::new());
        match t.discovery_policy.mode {
            DiscoveryMode::Isolated => register_ch(&mut channel_topics, &mut chs, format!("task:{id}"), || format!("Isolated task channel for '{}'", t.title)),
            DiscoveryMode::UpDownOnly => {
                for (src, dst, peer) in children_by_parent[id].iter().map(|u| (u, id, u)).chain(internal_adj[id].iter().map(|v| (id, v, v))) {
                    if peer != id {
                        peers.insert(peer.clone());
                        register_ch(&mut channel_topics, &mut chs, format!("handoff:{src}->{dst}"), || format!("Handoff coordination {} -> {}", format_task_label(task_map[src]), format_task_label(task_map[dst])));
                    }
                }
                register_ch(&mut channel_topics, &mut chs, format!("task:{id}"), || format!("Task channel for '{}'", t.title));
            }
            DiscoveryMode::ChannelScoped => {
                peers.extend(t.discovery_policy.allowed_peer_ids.iter().filter(|p| *p != id && included_set.contains(*p)).cloned());
                for ch in &t.discovery_policy.allowed_channels {
                    register_ch(&mut channel_topics, &mut chs, ch.clone(), || format!("Scoped coordination channel '{ch}'"));
                    if let Some(members) = channel_declared_tasks.get(ch) { peers.extend(members.iter().filter(|m| *m != id).cloned()); }
                }
            }
            DiscoveryMode::WorkspaceWide => {
                peers.extend(included_task_ids.iter().filter(|other| *other != id).cloned());
                register_ch(&mut channel_topics, &mut chs, "workspace:run".to_string(), || "Workspace-wide run coordination".to_string());
                register_ch(&mut channel_topics, &mut chs, format!("task:{id}"), || format!("Task channel for '{}'", t.title));
            }
        }
        for ch in &chs { channel_participants.entry(ch.clone()).or_default().insert(id.clone()); }
        visibility_matrix.push(VisibilityEntry { task_id: id.clone(), visible_peer_task_ids: peers.into_iter().collect(), visible_channels: chs.into_iter().collect(), discovery_mode: t.discovery_policy.mode });
    }
    let channels: Vec<CompiledChannelSpec> = channel_participants.into_iter().map(|(name, participants)| {
        let participant_task_ids: Vec<String> = participants.into_iter().collect();
        let message_budget = participant_task_ids.iter().map(|tid| task_map[tid].discovery_policy.max_messages_per_run).max().unwrap_or(20);
        CompiledChannelSpec { topic: channel_topics.get(&name).cloned().unwrap_or_else(|| format!("Channel {name}")), name, participant_task_ids, message_budget }
    }).collect();

    // Step 7: ContextPlanEntry slicing plan
    let mut pinned_doc_ids: Vec<String> = if options.include_pinned_context {
        let mut pinned: Vec<&MasterContextDoc> = docs.iter().filter(|d| d.pinned).collect();
        pinned.sort_by(|a, b| a.slug.cmp(&b.slug).then_with(|| a.id.cmp(&b.id)));
        pinned.into_iter().map(|d| d.id.clone()).collect()
    } else { Vec::new() };
    pinned_doc_ids.dedup();
    let context_plan: Vec<ContextPlanEntry> = included_task_ids.iter().map(|id| {
        let out_ids = outgoing.get(id.as_str()).into_iter().flatten().map(|e| &e.to_task_id);
        let upstream_handoff_task_ids = out_ids.chain(children_by_parent.get(id).into_iter().flatten())
            .filter(|cid| included_set.contains(*cid) || task_map[*cid].status == TaskStatus::Done)
            .cloned().collect::<BTreeSet<_>>().into_iter().collect();
        ContextPlanEntry { task_id: id.clone(), doc_ids: select_relevant_doc_ids(docs, task_map[id]), pinned_doc_ids: pinned_doc_ids.clone(), upstream_handoff_task_ids }
    }).collect();

    // Step 8: Deterministic plan_hash (excluding volatile compiled_at)
    let canonical = CanonicalPlanHashInput {
        workspace_id: &workspace_id, entry_task_ids: &sorted_entries, included_task_ids: &included_task_ids, execution_order: ExecutionOrder::BottomUp,
        leaf_task_ids: &leaf_task_ids, human_confirm_task_ids: &human_confirm_task_ids, tasks: &planned_tasks, channels: &channels,
        visibility_matrix: &visibility_matrix, context_plan: &context_plan, diagnostics: &diagnostics, has_errors,
    };
    let canonical_bytes = serde_json::to_vec(&canonical).map_err(|e| LokiroError::Internal(format!("failed to serialize canonical plan for hashing: {e}")))?;
    Ok(CompiledPlan {
        plan_hash: format!("sha256:{}", sha256_hex(&canonical_bytes)), workspace_id, entry_task_ids: sorted_entries, included_task_ids, execution_order: ExecutionOrder::BottomUp,
        leaf_task_ids, human_confirm_task_ids, tasks: planned_tasks, channels, visibility_matrix, context_plan, diagnostics, has_errors, compiled_at: Utc::now(),
    })
}
