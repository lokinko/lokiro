//! DAG-to-Wave Workflow Compiler for Lokiro.
//!
//! Compiles an arbitrary entry-node subgraph into deterministic parallel execution waves
//! and serial conflict barriers, computes bounded peer discovery matrices, slices Master Context,
//! and produces a canonical SHA-256 `plan_hash`.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use chrono::Utc;
use globset::Glob;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::context::select_relevant_doc_ids;
use crate::model::{
    ApprovalPolicy, CompileOptions, CompiledChannelSpec, CompiledPlan, CompilerDiagnostic,
    ContextPlanEntry, DiagnosticSeverity, DiscoveryMode, ExecutionOrder, ExecutionWave,
    IsolationMode, LokiroError, LokiroResult, MAX_CHILDREN_PER_PARENT, MasterContextDoc,
    TaskAuthorType, TaskEdge, TaskNode, TaskStatus, VisibilityEntry, WaveLane,
};

/// Normalizes a workspace-relative scope path or glob pattern.
pub fn normalize_scope_pattern(raw: &str) -> String {
    let mut s = raw.trim().replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_string();
    }
    while let Some(rest) = s.strip_prefix('/') {
        s = rest.to_string();
    }
    if s.ends_with('/') {
        format!("{s}**")
    } else {
        s
    }
}

fn has_glob_meta(pattern: &str) -> bool {
    pattern
        .chars()
        .any(|c| matches!(c, '*' | '?' | '[' | '{'))
}

fn is_universal_wildcard(pattern: &str) -> bool {
    matches!(pattern, "" | "*" | "**" | "**/*")
}

/// Extracts the structural literal prefix before the first glob metacharacter.
///
/// For exact paths (no glob metacharacters), returns the full normalized path.
/// For glob patterns, returns the directory prefix preceding the first metacharacter.
fn literal_prefix_for_overlap(pattern: &str) -> Option<&str> {
    let first_meta = pattern.find(['*', '?', '[', '{']);
    let prefix = match first_meta {
        None => pattern,
        Some(idx) => {
            let head = &pattern[..idx];
            match head.rfind('/') {
                Some(slash_idx) => &head[..slash_idx],
                None => "",
            }
        }
    };
    let trimmed = prefix.trim_end_matches('/');
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn is_dir_prefix(prefix: &str, path: &str) -> bool {
    if prefix == path {
        return true;
    }
    path.strip_prefix(prefix)
        .is_some_and(|rest| rest.starts_with('/'))
}

fn expand_braces_once(pattern: &str) -> Vec<String> {
    if let (Some(open), Some(close)) = (pattern.find('{'), pattern.find('}'))
        && open < close
    {
        let head = &pattern[..open];
        let body = &pattern[open + 1..close];
        let tail = &pattern[close + 1..];
        let mut out = Vec::new();
        for alt in body.split(',').take(8) {
            out.push(format!("{head}{alt}{tail}"));
        }
        if !out.is_empty() {
            return out;
        }
    }
    vec![pattern.to_string()]
}

fn generate_probe_paths(pattern: &str) -> Vec<String> {
    if !has_glob_meta(pattern) {
        return vec![pattern.to_string()];
    }

    let mut probes = BTreeSet::new();
    for expanded in expand_braces_once(pattern) {
        for multi_rep in ["a/b", "a"] {
            let mut probe = String::new();
            let chars: Vec<char> = expanded.chars().collect();
            let mut i = 0;
            while i < chars.len() {
                if chars[i] == '*' {
                    if i + 1 < chars.len() && chars[i + 1] == '*' {
                        probe.push_str(multi_rep);
                        i += 2;
                        continue;
                    }
                    probe.push_str("probe");
                    i += 1;
                } else if chars[i] == '?' {
                    probe.push('x');
                    i += 1;
                } else if chars[i] == '[' {
                    probe.push('x');
                    while i < chars.len() && chars[i] != ']' {
                        i += 1;
                    }
                    i += 1;
                } else {
                    probe.push(chars[i]);
                    i += 1;
                }
            }
            let cleaned = normalize_scope_pattern(&probe.replace("//", "/"));
            if !cleaned.is_empty() {
                probes.insert(cleaned);
            }
        }
    }
    probes.into_iter().collect()
}

fn patterns_overlap_single(pa: &str, pb: &str) -> bool {
    let a = normalize_scope_pattern(pa);
    let b = normalize_scope_pattern(pb);

    // Rule A: Universal wildcards
    if is_universal_wildcard(&a) || is_universal_wildcard(&b) {
        return true;
    }

    // Rule B: Anchor path / probe matching via globset
    let matcher_a = Glob::new(&a).ok().map(|g| g.compile_matcher());
    let matcher_b = Glob::new(&b).ok().map(|g| g.compile_matcher());

    let probes_a = generate_probe_paths(&a);
    let probes_b = generate_probe_paths(&b);

    if let Some(ref ma) = matcher_a
        && probes_b.iter().any(|p| ma.is_match(p))
    {
        return true;
    }
    if let Some(ref mb) = matcher_b
        && probes_a.iter().any(|p| mb.is_match(p))
    {
        return true;
    }

    // Rule C: Structural prefix overlap
    if let (Some(pref_a), Some(pref_b)) = (
        literal_prefix_for_overlap(&a),
        literal_prefix_for_overlap(&b),
    ) && (is_dir_prefix(pref_a, pref_b) || is_dir_prefix(pref_b, pref_a))
    {
        return true;
    }

    false
}

/// Returns `true` if any pattern in `patterns_a` overlaps with any pattern in `patterns_b`.
///
/// Implements the three-rule predicate from Spec 01 §2.5:
/// 1. Universal wildcards (`*`, `**`, `**/*`)
/// 2. `globset` matcher against normalized literal/probe paths
/// 3. Structural directory prefix overlap before the first glob metacharacter
pub fn scopes_overlap(patterns_a: &[String], patterns_b: &[String]) -> bool {
    for pa in patterns_a {
        for pb in patterns_b {
            if patterns_overlap_single(pa, pb) {
                return true;
            }
        }
    }
    false
}

fn effective_write_scope(task: &TaskNode) -> Vec<String> {
    if task.isolation_mode == IsolationMode::SharedLock && task.write_scope.is_empty() {
        vec!["**/*".to_string()]
    } else {
        task.write_scope.clone()
    }
}

fn short_task_id(id: &str) -> String {
    id.chars().take(8).collect()
}

fn format_task_label(task: &TaskNode) -> String {
    let short_id = short_task_id(&task.id);
    let title = task.title.trim();
    if title.is_empty() {
        short_id
    } else {
        format!("{title} ({short_id})")
    }
}

fn preview_worktree_branch(wave_index: usize, task_id: &str) -> String {
    let sanitized: String = task_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(8)
        .collect();
    let short_id = if sanitized.is_empty() {
        "task".to_string()
    } else {
        sanitized
    };
    format!("lokiro/w{wave_index}/{short_id}")
}

fn extract_cycle_path(
    remaining: &BTreeSet<String>,
    adj: &HashMap<String, BTreeSet<String>>,
) -> Vec<String> {
    let mut state: HashMap<&str, u8> = HashMap::new(); // 0 = unvisited, 1 = visiting, 2 = visited
    let mut stack: Vec<String> = Vec::new();

    fn dfs<'a>(
        u: &'a str,
        remaining: &'a BTreeSet<String>,
        adj: &'a HashMap<String, BTreeSet<String>>,
        state: &mut HashMap<&'a str, u8>,
        stack: &mut Vec<String>,
    ) -> Option<Vec<String>> {
        state.insert(u, 1);
        stack.push(u.to_string());

        if let Some(neighbors) = adj.get(u) {
            for v in neighbors {
                if !remaining.contains(v) {
                    continue;
                }
                match state.get(v.as_str()).copied().unwrap_or(0) {
                    1 => {
                        let start_idx = stack.iter().position(|x| x == v).unwrap_or(0);
                        let mut cycle = stack[start_idx..].to_vec();
                        cycle.push(v.clone());
                        return Some(cycle);
                    }
                    0 => {
                        if let Some(cycle) = dfs(v, remaining, adj, state, stack) {
                            return Some(cycle);
                        }
                    }
                    _ => {}
                }
            }
        }

        stack.pop();
        state.insert(u, 2);
        None
    }

    for node in remaining {
        if state.get(node.as_str()).copied().unwrap_or(0) == 0
            && let Some(cycle) = dfs(node, remaining, adj, &mut state, &mut stack)
        {
            return cycle;
        }
    }

    remaining.iter().cloned().collect()
}

#[derive(Serialize)]
struct CanonicalPlanHashInput<'a> {
    workspace_id: &'a str,
    entry_task_ids: &'a [String],
    included_task_ids: &'a [String],
    execution_order: ExecutionOrder,
    leaf_task_ids: &'a [String],
    human_confirm_task_ids: &'a [String],
    waves: &'a [ExecutionWave],
    channels: &'a [CompiledChannelSpec],
    visibility_matrix: &'a [VisibilityEntry],
    context_plan: &'a [ContextPlanEntry],
    diagnostics: &'a [CompilerDiagnostic],
    has_errors: bool,
}

/// Compiles a workflow DAG starting from arbitrary `entry_task_ids`.
///
/// Delegates to [`compile_workflow_with_docs`] with an empty Master Context document slice.
pub fn compile_workflow(
    tasks: &[TaskNode],
    edges: &[TaskEdge],
    entry_task_ids: &[String],
    options: &CompileOptions,
) -> LokiroResult<CompiledPlan> {
    compile_workflow_with_docs(tasks, edges, &[], entry_task_ids, options)
}

/// Compiles a workflow DAG starting from arbitrary `entry_task_ids`, including Master Context
/// document relevance and pinned document planning.
pub fn compile_workflow_with_docs(
    tasks: &[TaskNode],
    edges: &[TaskEdge],
    docs: &[MasterContextDoc],
    entry_task_ids: &[String],
    options: &CompileOptions,
) -> LokiroResult<CompiledPlan> {
    let raw_entries = if entry_task_ids.is_empty() {
        &options.entry_task_ids
    } else {
        entry_task_ids
    };

    if raw_entries.is_empty() {
        return Err(LokiroError::Validation(
            "entry_task_ids must not be empty".to_string(),
        ));
    }

    if let Some(0) = options.max_parallel_per_wave {
        return Err(LokiroError::Validation(
            "max_parallel_per_wave must be at least 1".to_string(),
        ));
    }

    let mut task_map: HashMap<String, &TaskNode> = HashMap::with_capacity(tasks.len());
    for t in tasks {
        if task_map.insert(t.id.clone(), t).is_some() {
            return Err(LokiroError::Validation(format!(
                "duplicate task id in input: '{}'",
                t.id
            )));
        }
    }

    let mut entry_set: BTreeSet<String> = BTreeSet::new();
    let mut workspace_id: Option<String> = None;
    for id in raw_entries {
        let task = task_map
            .get(id)
            .ok_or_else(|| LokiroError::NotFound(format!("entry task '{id}' not found")))?;
        if task.status == TaskStatus::Cancelled {
            return Err(LokiroError::Validation(format!(
                "entry task '{id}' is cancelled and cannot be executed"
            )));
        }
        match &workspace_id {
            Some(ws) if ws != &task.workspace_id => {
                return Err(LokiroError::Validation(
                    "all entry tasks must belong to the same workspace".to_string(),
                ));
            }
            None => workspace_id = Some(task.workspace_id.clone()),
            _ => {}
        }
        entry_set.insert(id.clone());
    }
    let workspace_id = workspace_id.unwrap_or_default();
    let sorted_entries: Vec<String> = entry_set.iter().cloned().collect();

    // Build deterministic outgoing adjacency list for workspace decomposition edges (Parent -> Child).
    let mut outgoing: HashMap<&str, Vec<&TaskEdge>> = HashMap::new();
    for edge in edges {
        if edge.workspace_id != workspace_id {
            continue;
        }
        if !task_map.contains_key(&edge.from_task_id) || !task_map.contains_key(&edge.to_task_id) {
            continue;
        }
        outgoing
            .entry(edge.from_task_id.as_str())
            .or_default()
            .push(edge);
    }
    for list in outgoing.values_mut() {
        list.sort_by(|a, b| {
            a.kind
                .cmp(&b.kind)
                .then_with(|| a.to_task_id.cmp(&b.to_task_id))
                .then_with(|| a.id.cmp(&b.id))
        });
    }

    let mut diagnostics: Vec<CompilerDiagnostic> = Vec::new();
    let mut has_errors = false;

    // Step 1: Arbitrary entry-node BFS downstream slicing
    let mut included_set: BTreeSet<String> = entry_set.clone();
    let mut bfs_queue: VecDeque<String> = sorted_entries.iter().cloned().collect();
    let mut skipped_cancelled: BTreeSet<String> = BTreeSet::new();

    while let Some(u) = bfs_queue.pop_front() {
        if let Some(out_edges) = outgoing.get(u.as_str()) {
            for edge in out_edges {
                let target = task_map[&edge.to_task_id];
                if target.status == TaskStatus::Cancelled {
                    if skipped_cancelled.insert(target.id.clone()) {
                        diagnostics.push(CompilerDiagnostic {
                            code: "CANCELLED_DOWNSTREAM_SKIPPED".to_string(),
                            severity: DiagnosticSeverity::Info,
                            message: format!(
                                "skipped cancelled downstream task '{}' reachable from '{}'",
                                format_task_label(target),
                                format_task_label(task_map[&u])
                            ),
                            task_ids: vec![target.id.clone()],
                        });
                    }
                    continue;
                }
                if included_set.insert(target.id.clone()) {
                    bfs_queue.push_back(target.id.clone());
                }
            }
        }
    }

    for id in &included_set {
        if !entry_set.contains(id) && task_map[id].status == TaskStatus::Done {
            diagnostics.push(CompilerDiagnostic {
                code: "DONE_TASK_SATISFIED".to_string(),
                severity: DiagnosticSeverity::Info,
                message: format!(
                    "downstream task '{}' is already done and remains satisfied without re-execution",
                    format_task_label(task_map[id])
                ),
                task_ids: vec![id.clone()],
            });
        }
    }

    let included_task_ids: Vec<String> = included_set.iter().cloned().collect();

    // Step 2: Hierarchy & authorship guardrails + leaf identification (unified Bottom-Up strategy)
    let mut children_by_parent: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for id in &included_task_ids {
        children_by_parent.entry(id.clone()).or_default();
        if let Some(ref pid) = task_map[id].parent_task_id
            && included_set.contains(pid)
        {
            children_by_parent
                .entry(pid.clone())
                .or_default()
                .insert(id.clone());
        }
    }
    for edge in edges {
        if edge.workspace_id != workspace_id {
            continue;
        }
        if included_set.contains(&edge.from_task_id) && included_set.contains(&edge.to_task_id) {
            children_by_parent
                .entry(edge.from_task_id.clone())
                .or_default()
                .insert(edge.to_task_id.clone());
        }
    }

    for (parent_id, children) in &children_by_parent {
        let parent_task = task_map[parent_id];
        if children.len() > MAX_CHILDREN_PER_PARENT {
            has_errors = true;
            let mut tids = vec![parent_id.clone()];
            tids.extend(children.iter().cloned());
            diagnostics.push(CompilerDiagnostic {
                code: "HIERARCHY_MAX_CHILDREN_EXCEEDED".to_string(),
                severity: DiagnosticSeverity::Error,
                message: format!(
                    "task '{}' has {} child nodes, exceeding max {MAX_CHILDREN_PER_PARENT} per layer",
                    format_task_label(parent_task),
                    children.len()
                ),
                task_ids: tids,
            });
        }
        if parent_task.created_by_type == TaskAuthorType::Agent {
            for child_id in children {
                let child_task = task_map[child_id];
                if child_task.created_by_type == TaskAuthorType::Agent {
                    has_errors = true;
                    diagnostics.push(CompilerDiagnostic {
                        code: "AGENT_SUBTASK_DEPTH_EXCEEDED".to_string(),
                        severity: DiagnosticSeverity::Error,
                        message: format!(
                            "agent-created task '{}' cannot have agent-created child '{}' (agents may only create 1 layer beneath human-created nodes)",
                            format_task_label(parent_task),
                            format_task_label(child_task)
                        ),
                        task_ids: vec![parent_id.clone(), child_id.clone()],
                    });
                }
            }
        }
    }

    let mut leaf_task_ids: Vec<String> = Vec::new();
    let mut leaf_set: BTreeSet<String> = BTreeSet::new();
    for id in &included_task_ids {
        let has_included_child = children_by_parent
            .get(id)
            .is_some_and(|set| !set.is_empty());
        if !has_included_child {
            leaf_task_ids.push(id.clone());
            leaf_set.insert(id.clone());
        }
    }

    // Every leaf node ALWAYS requires explicit human acceptance, in addition to explicit ApprovalPolicy.
    let mut human_confirm_task_ids: Vec<String> = Vec::new();
    let mut human_confirm_set: BTreeSet<String> = BTreeSet::new();
    for id in &included_task_ids {
        let t = task_map[id];
        let is_leaf = leaf_set.contains(id);
        let policy_requires = matches!(
            t.approval_policy,
            ApprovalPolicy::OnComplete | ApprovalPolicy::Always
        );
        if is_leaf || policy_requires {
            human_confirm_task_ids.push(id.clone());
            human_confirm_set.insert(id.clone());
        }
    }

    if !leaf_task_ids.is_empty() {
        diagnostics.push(CompilerDiagnostic {
            code: "LEAF_HUMAN_CONFIRMATION_ENABLED".to_string(),
            severity: DiagnosticSeverity::Info,
            message: format!(
                "{} bottom leaf case(s) scheduled first (Wave 0+) and require explicit human confirmation before parent waves unlock",
                leaf_task_ids.len()
            ),
            task_ids: leaf_task_ids.clone(),
        });
    }

    // Step 3: Kahn topological sort & exact cycle extraction (always Bottom-Up: child -> parent)
    let mut internal_adj: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut internal_preds: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut indeg: HashMap<String, usize> = HashMap::new();
    let mut topo_depth: HashMap<String, usize> = HashMap::new();

    for id in &included_task_ids {
        internal_adj.insert(id.clone(), BTreeSet::new());
        internal_preds.insert(id.clone(), BTreeSet::new());
        indeg.insert(id.clone(), 0);
        topo_depth.insert(id.clone(), 0);
    }

    for edge in edges {
        if edge.workspace_id != workspace_id {
            continue;
        }
        if included_set.contains(&edge.from_task_id) && included_set.contains(&edge.to_task_id) {
            let (exec_from, exec_to) = (&edge.to_task_id, &edge.from_task_id);
            if internal_adj
                .get_mut(exec_from)
                .is_some_and(|set| set.insert(exec_to.clone()))
            {
                internal_preds
                    .entry(exec_to.clone())
                    .or_default()
                    .insert(exec_from.clone());
                *indeg.entry(exec_to.clone()).or_insert(0) += 1;
            }
        }
    }

    let mut ready_queue: BTreeSet<(Reverse<i32>, chrono::DateTime<Utc>, String)> = BTreeSet::new();
    for id in &included_task_ids {
        if indeg[id] == 0 {
            let t = task_map[id];
            ready_queue.insert((Reverse(t.priority), t.created_at, id.clone()));
        }
    }

    let mut visited_count = 0usize;
    while let Some((_, _, u)) = ready_queue.pop_first() {
        visited_count += 1;
        let u_depth = topo_depth[&u];
        if let Some(neighbors) = internal_adj.get(&u) {
            for v in neighbors {
                let d_entry = topo_depth.get_mut(v).expect("included task in topo_depth");
                *d_entry = (*d_entry).max(u_depth + 1);
                let deg = indeg.get_mut(v).expect("included task in indeg");
                *deg -= 1;
                if *deg == 0 {
                    let tv = task_map[v];
                    ready_queue.insert((Reverse(tv.priority), tv.created_at, v.clone()));
                }
            }
        }
    }

    if visited_count < included_task_ids.len() {
        let remaining: BTreeSet<String> = indeg
            .iter()
            .filter_map(|(id, &deg)| if deg > 0 { Some(id.clone()) } else { None })
            .collect();
        let cycle_path = extract_cycle_path(&remaining, &internal_adj);
        return Err(LokiroError::CycleDetected(cycle_path));
    }

    // Warn on empty write_scope for SharedLock tasks
    for id in &included_task_ids {
        let task = task_map[id];
        if task.isolation_mode == IsolationMode::SharedLock && task.write_scope.is_empty() {
            diagnostics.push(CompilerDiagnostic {
                code: "EMPTY_WRITE_SCOPE_WILDCARD".to_string(),
                severity: DiagnosticSeverity::Warning,
                message: format!(
                    "shared_lock task '{}' has empty write_scope; conservatively treated as '**/*'",
                    format_task_label(task)
                ),
                task_ids: vec![id.clone()],
            });
        }
    }

    // Step 4 & 5: Group by topological depth & split into parallel waves / serial barriers
    let mut by_depth: BTreeMap<usize, Vec<&TaskNode>> = BTreeMap::new();
    for id in &included_task_ids {
        let d = topo_depth[id];
        by_depth.entry(d).or_default().push(task_map[id]);
    }

    let max_parallel = options.max_parallel_per_wave.unwrap_or(usize::MAX);
    let mut waves: Vec<ExecutionWave> = Vec::new();
    let mut task_wave_index: HashMap<String, usize> = HashMap::new();

    for (_depth, mut depth_tasks) in by_depth {
        depth_tasks.sort_by(|a, b| {
            Reverse(a.priority)
                .cmp(&Reverse(b.priority))
                .then_with(|| a.created_at.cmp(&b.created_at))
                .then_with(|| a.id.cmp(&b.id))
        });

        let mut depth_waves: Vec<(Vec<&TaskNode>, bool, Option<String>)> = Vec::new();
        let mut worktree_overlap_pairs: HashSet<(String, String)> = HashSet::new();

        for task in depth_tasks {
            let task_eff_scope = effective_write_scope(task);
            let mut placed = false;

            for (wave_tasks, _, _) in &mut depth_waves {
                if wave_tasks.len() >= max_parallel {
                    continue;
                }

                let mut conflicts = false;
                for &existing in wave_tasks.iter() {
                    if task.isolation_mode == IsolationMode::ReadOnly
                        || existing.isolation_mode == IsolationMode::ReadOnly
                    {
                        continue;
                    }
                    let existing_eff_scope = effective_write_scope(existing);
                    let overlap = scopes_overlap(&task_eff_scope, &existing_eff_scope);
                    if task.isolation_mode == IsolationMode::GitWorktree
                        && existing.isolation_mode == IsolationMode::GitWorktree
                    {
                        if overlap {
                            let pair = if existing.id < task.id {
                                (existing.id.clone(), task.id.clone())
                            } else {
                                (task.id.clone(), existing.id.clone())
                            };
                            if worktree_overlap_pairs.insert(pair.clone()) {
                                diagnostics.push(CompilerDiagnostic {
                                    code: "WORKTREE_MERGE_OVERLAP".to_string(),
                                    severity: DiagnosticSeverity::Warning,
                                    message: format!(
                                        "git_worktree tasks '{}' and '{}' have overlapping write_scope; plan merge reconciliation",
                                        format_task_label(task_map[&pair.0]),
                                        format_task_label(task_map[&pair.1])
                                    ),
                                    task_ids: vec![pair.0, pair.1],
                                });
                            }
                        }
                        continue;
                    }
                    // At least one task is SharedLock and both mutate files
                    if overlap {
                        conflicts = true;
                        break;
                    }
                }

                if !conflicts {
                    wave_tasks.push(task);
                    placed = true;
                    break;
                }
            }

            if !placed {
                let (is_barrier, reason) = if depth_waves.is_empty() {
                    (false, None)
                } else {
                    let mut conflict_ids = Vec::new();
                    for (prev_tasks, _, _) in &depth_waves {
                        for &prev in prev_tasks {
                            if task.isolation_mode != IsolationMode::ReadOnly
                                && prev.isolation_mode != IsolationMode::ReadOnly
                                && !(task.isolation_mode == IsolationMode::GitWorktree
                                    && prev.isolation_mode == IsolationMode::GitWorktree)
                                && scopes_overlap(&task_eff_scope, &effective_write_scope(prev))
                            {
                                conflict_ids.push(prev.id.clone());
                            }
                        }
                    }
                    let reason = if conflict_ids.is_empty() {
                        format!(
                            "max_parallel_per_wave limit ({max_parallel}) reached; deferred '{}'",
                            format_task_label(task)
                        )
                    } else {
                        let conflict_labels: Vec<String> = conflict_ids
                            .iter()
                            .map(|cid| format_task_label(task_map[cid]))
                            .collect();
                        format!(
                            "write_scope overlap between '{}' and [{}]",
                            format_task_label(task),
                            conflict_labels.join(", ")
                        )
                    };
                    diagnostics.push(CompilerDiagnostic {
                        code: "SERIAL_BARRIER_INSERTED".to_string(),
                        severity: DiagnosticSeverity::Info,
                        message: reason.clone(),
                        task_ids: std::iter::once(task.id.clone())
                            .chain(conflict_ids)
                            .collect(),
                    });
                    (true, Some(reason))
                };
                depth_waves.push((vec![task], is_barrier, reason));
            }
        }

        for (wave_tasks, is_serial_barrier, barrier_reason) in depth_waves {
            let wave_index = waves.len();
            let lanes = wave_tasks
                .into_iter()
                .enumerate()
                .map(|(lane_index, t)| {
                    task_wave_index.insert(t.id.clone(), wave_index);
                    let worktree_branch = if t.isolation_mode == IsolationMode::GitWorktree {
                        Some(preview_worktree_branch(wave_index, &t.id))
                    } else {
                        None
                    };
                    WaveLane {
                        lane_index,
                        task_id: t.id.clone(),
                        isolation_mode: t.isolation_mode,
                        write_scope: t.write_scope.clone(),
                        assigned_agent_id: t.assigned_agent_id.clone(),
                        worktree_branch,
                        is_leaf: leaf_set.contains(&t.id),
                        requires_human_confirmation: human_confirm_set.contains(&t.id),
                        created_by_type: t.created_by_type,
                    }
                })
                .collect();

            waves.push(ExecutionWave {
                wave_index,
                lanes,
                is_serial_barrier,
                barrier_reason,
            });
        }
    }

    // Step 6: Compiled bounded discovery visibility matrix & channels
    let mut wave_tasks_map: HashMap<usize, BTreeSet<String>> = HashMap::new();
    for wave in &waves {
        let set = wave_tasks_map.entry(wave.wave_index).or_default();
        for lane in &wave.lanes {
            set.insert(lane.task_id.clone());
        }
    }

    // Map explicit channel names declared on ChannelScoped tasks for peer matching
    let mut channel_declared_tasks: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for id in &included_task_ids {
        let t = task_map[id];
        if t.discovery_policy.mode == DiscoveryMode::ChannelScoped {
            for ch in &t.discovery_policy.allowed_channels {
                channel_declared_tasks
                    .entry(ch.clone())
                    .or_default()
                    .insert(id.clone());
            }
        }
    }

    let mut visibility_matrix: Vec<VisibilityEntry> = Vec::with_capacity(included_task_ids.len());
    let mut channel_participants: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut channel_topics: BTreeMap<String, String> = BTreeMap::new();

    for id in &included_task_ids {
        let t = task_map[id];
        let wave_idx = task_wave_index[id];
        let up = &internal_preds[id];
        let down = &internal_adj[id];

        let mut peers: BTreeSet<String> = BTreeSet::new();
        let mut chs: BTreeSet<String> = BTreeSet::new();

        match t.discovery_policy.mode {
            DiscoveryMode::Isolated => {
                let task_ch = format!("task:{id}");
                channel_topics
                    .entry(task_ch.clone())
                    .or_insert_with(|| format!("Isolated task channel for '{}'", t.title));
                chs.insert(task_ch);
            }
            DiscoveryMode::UpDownOnly => {
                for u in up {
                    if u != id {
                        peers.insert(u.clone());
                        let h = format!("handoff:{u}->{id}");
                        channel_topics.entry(h.clone()).or_insert_with(|| {
                            format!(
                                "Handoff coordination {} -> {}",
                                format_task_label(task_map[u]),
                                format_task_label(t)
                            )
                        });
                        chs.insert(h);
                    }
                }
                for v in down {
                    if v != id {
                        peers.insert(v.clone());
                        let h = format!("handoff:{id}->{v}");
                        channel_topics.entry(h.clone()).or_insert_with(|| {
                            format!(
                                "Handoff coordination {} -> {}",
                                format_task_label(t),
                                format_task_label(task_map[v])
                            )
                        });
                        chs.insert(h);
                    }
                }
                let task_ch = format!("task:{id}");
                channel_topics
                    .entry(task_ch.clone())
                    .or_insert_with(|| format!("Task channel for '{}'", t.title));
                chs.insert(task_ch);
            }
            DiscoveryMode::SameWave => {
                if let Some(same_wave) = wave_tasks_map.get(&wave_idx) {
                    for p in same_wave {
                        if p != id {
                            peers.insert(p.clone());
                        }
                    }
                }
                for u in up {
                    if u != id {
                        peers.insert(u.clone());
                        let h = format!("handoff:{u}->{id}");
                        channel_topics.entry(h.clone()).or_insert_with(|| {
                            format!(
                                "Handoff coordination {} -> {}",
                                format_task_label(task_map[u]),
                                format_task_label(t)
                            )
                        });
                        chs.insert(h);
                    }
                }
                for v in down {
                    if v != id {
                        peers.insert(v.clone());
                        let h = format!("handoff:{id}->{v}");
                        channel_topics.entry(h.clone()).or_insert_with(|| {
                            format!(
                                "Handoff coordination {} -> {}",
                                format_task_label(t),
                                format_task_label(task_map[v])
                            )
                        });
                        chs.insert(h);
                    }
                }
                let wave_ch = format!("wave:{wave_idx}");
                channel_topics
                    .entry(wave_ch.clone())
                    .or_insert_with(|| format!("Wave {wave_idx} parallel coordination"));
                chs.insert(wave_ch);

                let task_ch = format!("task:{id}");
                channel_topics
                    .entry(task_ch.clone())
                    .or_insert_with(|| format!("Task channel for '{}'", t.title));
                chs.insert(task_ch);
            }
            DiscoveryMode::ChannelScoped => {
                for peer_id in &t.discovery_policy.allowed_peer_ids {
                    if peer_id != id && included_set.contains(peer_id) {
                        peers.insert(peer_id.clone());
                    }
                }
                for ch in &t.discovery_policy.allowed_channels {
                    channel_topics
                        .entry(ch.clone())
                        .or_insert_with(|| format!("Scoped coordination channel '{ch}'"));
                    chs.insert(ch.clone());
                    if let Some(members) = channel_declared_tasks.get(ch) {
                        for m in members {
                            if m != id {
                                peers.insert(m.clone());
                            }
                        }
                    }
                }
            }
            DiscoveryMode::WorkspaceWide => {
                for other in &included_task_ids {
                    if other != id {
                        peers.insert(other.clone());
                    }
                }
                let ws_ch = "workspace:run".to_string();
                channel_topics
                    .entry(ws_ch.clone())
                    .or_insert_with(|| "Workspace-wide run coordination".to_string());
                chs.insert(ws_ch);

                let wave_ch = format!("wave:{wave_idx}");
                channel_topics
                    .entry(wave_ch.clone())
                    .or_insert_with(|| format!("Wave {wave_idx} coordination"));
                chs.insert(wave_ch);

                let task_ch = format!("task:{id}");
                channel_topics
                    .entry(task_ch.clone())
                    .or_insert_with(|| format!("Task channel for '{}'", t.title));
                chs.insert(task_ch);
            }
        }

        for ch in &chs {
            channel_participants
                .entry(ch.clone())
                .or_default()
                .insert(id.clone());
        }

        visibility_matrix.push(VisibilityEntry {
            task_id: id.clone(),
            visible_peer_task_ids: peers.into_iter().collect(),
            visible_channels: chs.into_iter().collect(),
            discovery_mode: t.discovery_policy.mode,
        });
    }

    let channels: Vec<CompiledChannelSpec> = channel_participants
        .into_iter()
        .map(|(name, participants)| {
            let participant_task_ids: Vec<String> = participants.into_iter().collect();
            let message_budget = participant_task_ids
                .iter()
                .map(|tid| task_map[tid].discovery_policy.max_messages_per_run)
                .max()
                .unwrap_or(20);
            let topic = channel_topics
                .get(&name)
                .cloned()
                .unwrap_or_else(|| format!("Channel {name}"));
            CompiledChannelSpec {
                name,
                topic,
                participant_task_ids,
                message_budget,
            }
        })
        .collect();

    // Step 7: ContextPlanEntry slicing plan
    let mut pinned_doc_ids: Vec<String> = if options.include_pinned_context {
        let mut pinned: Vec<&MasterContextDoc> = docs.iter().filter(|d| d.pinned).collect();
        pinned.sort_by(|a, b| a.slug.cmp(&b.slug).then_with(|| a.id.cmp(&b.id)));
        pinned.into_iter().map(|d| d.id.clone()).collect()
    } else {
        Vec::new()
    };
    pinned_doc_ids.dedup();

    let context_plan: Vec<ContextPlanEntry> = included_task_ids
        .iter()
        .map(|id| {
            let task = task_map[id];
            let doc_ids = select_relevant_doc_ids(docs, task);
            let mut upstream_handoff_task_ids: BTreeSet<String> = BTreeSet::new();
            if let Some(out_edges) = outgoing.get(id.as_str()) {
                for e in out_edges {
                    if included_set.contains(&e.to_task_id)
                        || task_map[&e.to_task_id].status == TaskStatus::Done
                    {
                        upstream_handoff_task_ids.insert(e.to_task_id.clone());
                    }
                }
            }
            if let Some(children) = children_by_parent.get(id) {
                for cid in children {
                    if included_set.contains(cid) || task_map[cid].status == TaskStatus::Done {
                        upstream_handoff_task_ids.insert(cid.clone());
                    }
                }
            }
            ContextPlanEntry {
                task_id: id.clone(),
                doc_ids,
                pinned_doc_ids: pinned_doc_ids.clone(),
                upstream_handoff_task_ids: upstream_handoff_task_ids.into_iter().collect(),
            }
        })
        .collect();

    // Step 8: Deterministic plan_hash (excluding volatile compiled_at)
    let canonical = CanonicalPlanHashInput {
        workspace_id: &workspace_id,
        entry_task_ids: &sorted_entries,
        included_task_ids: &included_task_ids,
        execution_order: ExecutionOrder::BottomUp,
        leaf_task_ids: &leaf_task_ids,
        human_confirm_task_ids: &human_confirm_task_ids,
        waves: &waves,
        channels: &channels,
        visibility_matrix: &visibility_matrix,
        context_plan: &context_plan,
        diagnostics: &diagnostics,
        has_errors,
    };
    let canonical_bytes = serde_json::to_vec(&canonical).map_err(|e| {
        LokiroError::Internal(format!("failed to serialize canonical plan for hashing: {e}"))
    })?;
    let digest = Sha256::digest(&canonical_bytes);
    let plan_hash = format!("sha256:{digest:x}");

    Ok(CompiledPlan {
        plan_hash,
        workspace_id,
        entry_task_ids: sorted_entries,
        included_task_ids,
        execution_order: ExecutionOrder::BottomUp,
        leaf_task_ids,
        human_confirm_task_ids,
        waves,
        channels,
        visibility_matrix,
        context_plan,
        diagnostics,
        has_errors,
        compiled_at: Utc::now(),
    })
}
