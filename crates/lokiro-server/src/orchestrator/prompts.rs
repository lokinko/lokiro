use super::*;

pub(super) fn collect_ancestor_chain(task: &TaskNode, all_tasks: &[TaskNode], all_edges: &[TaskEdge]) -> Vec<AncestorContextSlice> {
    let task_map: HashMap<&str, &TaskNode> =
        all_tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let mut ancestors_rev: Vec<AncestorContextSlice> = Vec::new();
    let mut visited: BTreeSet<String> = BTreeSet::new();
    visited.insert(task.id.clone());

    let mut curr = task;
    loop {
        let next_parent_id = curr.parent_task_id.as_deref().filter(|pid| !visited.contains(*pid)).map(str::to_string).or_else(|| {
                let mut candidates: Vec<&str> = all_edges.iter().filter(|e| e.to_task_id == curr.id && !visited.contains(&e.from_task_id)).map(|e| e.from_task_id.as_str()).collect();
                candidates.sort_unstable();
                candidates.first().map(|s| (*s).to_string())
            });

        let Some(pid) = next_parent_id else { break; };
        if !visited.insert(pid.clone()) { break; }
        let Some(parent_node) = task_map.get(pid.as_str()).copied() else { break; };
        let decomposition_summary = parent_node.metadata.get("decomposition_summary").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string);
        let shared_conversation_id = parent_node.metadata.get("shared_conversation_id").or_else(|| parent_node.metadata.get("decomposition_conversation_id")).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string);

        ancestors_rev.push(AncestorContextSlice { task_id: parent_node.id.clone(), title: parent_node.title.clone(), description: parent_node.description.clone(), decomposition_summary, shared_conversation_id });
        curr = parent_node;
    }

    ancestors_rev.reverse();
    ancestors_rev
}

pub(super) fn collect_sibling_slices(
    parent_id: &str, exclude_task_id: Option<&str>, all_tasks: &[TaskNode], step_map: &HashMap<&str, &lokiro_core::RunStep>, fallback_handoffs: &HashMap<String, (Option<String>, Option<String>)>,
) -> Vec<SiblingTaskSlice> {
    let mut siblings: Vec<SiblingTaskSlice> = all_tasks.iter().filter(|t| {
            t.status != TaskStatus::Cancelled
                && t.parent_task_id.as_deref() == Some(parent_id)
                && exclude_task_id.is_none_or(|ex| t.id != ex)
        }).map(|t| {
            let step = step_map.get(t.id.as_str()).copied();
            let handoff_summary = step.and_then(|s| s.handoff_summary.clone()).or_else(|| fallback_handoffs.get(&t.id).and_then(|f| f.0.clone()));
            SiblingTaskSlice { task_id: t.id.clone(), title: t.title.clone(), status: t.status, write_scope: t.write_scope.clone(), handoff_summary }
        }).collect();
    siblings.sort_by(|a, b| a.task_id.cmp(&b.task_id));
    siblings
}

pub(super) fn has_pinned_architecture_doc(pinned_docs: &[&MasterContextDoc]) -> bool {
    pinned_docs.iter().any(|d| {
        let slug = d.slug.to_ascii_lowercase();
        let title = d.title.to_ascii_lowercase();
        slug.contains("arch")
            || slug.contains("map")
            || slug.contains("index")
            || slug.contains("overview")
            || title.contains("architecture")
            || title.contains("hot-file")
            || title.contains("codebase map")
    })
}

/// Maximum token budget allocated to Layer 0 pinned Master Context docs + architecture map in static prefix.
pub const STATIC_PREFIX_PINNED_MAX_TOKENS: usize = 6_000;

/// Maximum token budget allocated to Layer 1 ancestor chain in static prefix.
pub const STATIC_PREFIX_ANCESTOR_MAX_TOKENS: usize = 2_048;

/// Builds the strictly static, byte-stable KV-cache prefix shared across sibling tasks and DAG stages.
///
/// Includes ONLY:
/// - Workspace header & MCP URL & execution order
/// - Sorted pinned Master Context docs (+ auto-cached Workspace Architecture & Hot-File Map when missing)
/// - Immutable ancestor goal chain & sanitized parent decomposition understanding
///
/// Strictly EXCLUDES volatile runtime state (`Shared Sibling Plan` statuses/handoffs,
/// task-specific `scoped_docs`, single-call `extra_parent_hint`, and `Recent Visible Channel Messages`).
pub fn build_cacheable_context_prefix(
    workspace_id: &str, port: u16, workspace_root: Option<&Path>, docs: &[MasterContextDoc], anchor_task: &TaskNode, all_tasks: &[TaskNode], all_edges: &[TaskEdge],
) -> String { build_static_context_prefix(workspace_id, None, port, workspace_root, docs, anchor_task, all_tasks, all_edges, None).system_prefix }

#[allow(dead_code)]
pub(super) fn render_scoped_docs_section(scoped_docs: &[MasterContextDoc]) -> String {
    if scoped_docs.is_empty() { return String::new(); }
    let body = scoped_docs.iter().map(|d| format!("### {} ({})\n{}", d.title, d.slug, d.content)).collect::<Vec<_>>().join("\n\n");
    format!("## Task-Scoped Context\n{body}")
}

#[allow(dead_code)]
pub(super) fn render_sibling_plan_section(
    parent_id: &str, all_tasks: &[TaskNode], step_map: &HashMap<&str, &lokiro_core::RunStep>, fallback_handoffs: &HashMap<String, (Option<String>, Option<String>)>,
) -> String {
    let siblings = collect_sibling_slices(parent_id, None, all_tasks, step_map, fallback_handoffs);
    if siblings.is_empty() { return String::new(); }
    let lines: Vec<String> = siblings.iter().map(|s| {
            let scope = if s.write_scope.is_empty() { "unrestricted".to_string() } else { s.write_scope.join(", ") };
            let mut line = format!("- `{}` **{}** [{:?}] (scope: {})", s.task_id, s.title, s.status, scope);
            if let Some(ref raw_h) = s.handoff_summary {
                let clean = sanitize_context_summary(raw_h, 128);
                if !clean.is_empty() { line.push_str(&format!(" — Handoff: {clean}")); }
            }
            line
        }).collect();
    format!("## Shared Sibling Plan (Parent `{parent_id}`)\n{}", lines.join("\n"))
}

pub(super) fn doc_versions_map(docs: &[MasterContextDoc]) -> BTreeMap<String, i64> { docs.iter().map(|d| (d.id.clone(), d.version)).collect() }

pub(super) struct CacheablePrefixBundle {
    pub(super) system_prefix: String,
    pub(super) prefix_sha256: String,
    pub(super) pinned_doc_versions: BTreeMap<String, i64>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_static_context_prefix(
    workspace_id: &str, workspace_name: Option<&str>, port: u16, workspace_root: Option<&Path>, docs: &[MasterContextDoc], anchor_task: &TaskNode, all_tasks: &[TaskNode],
    all_edges: &[TaskEdge], include_siblings_for_parent: Option<&str>,
) -> CacheablePrefixBundle {
    // Layer 0 (Workspace Immutable Prefix): pinned Master Context docs ONLY (no per-task scoped docs or one-off hints).
    let mut pinned_docs: Vec<&MasterContextDoc> = docs.iter().filter(|d| d.pinned).collect();
    pinned_docs.sort_by(|a, b| a.slug.cmp(&b.slug).then_with(|| a.id.cmp(&b.id)));
    let pinned_doc_versions: BTreeMap<String, i64> =
        pinned_docs.iter().map(|d| (d.id.clone(), d.version)).collect();

    let arch_map_opt = if !has_pinned_architecture_doc(&pinned_docs)
        && let Some(root) = workspace_root
    {
        let map = build_or_get_workspace_arch_map(root);
        (!map.is_empty()).then_some(map)
    } else {
        None
    };

    let arch_tokens = arch_map_opt.as_deref().map(estimate_tokens).unwrap_or(0);
    let mut pinned_remaining = STATIC_PREFIX_PINNED_MAX_TOKENS.saturating_sub(arch_tokens);
    let mut master_blocks: Vec<String> = Vec::new();
    let pinned_len = pinned_docs.len();
    for (idx, d) in pinned_docs.iter().enumerate() {
        if pinned_remaining == 0 { break; }
        let block = format!("### {} ({})\n{}", d.title, d.slug, d.content);
        let tok = estimate_tokens(&block);
        let rem_docs = pinned_len - idx;
        let doc_cap = if rem_docs > 1 && tok > pinned_remaining {
            (pinned_remaining / rem_docs).max(256.min(pinned_remaining))
        } else {
            pinned_remaining
        };
        if tok <= doc_cap {
            pinned_remaining = pinned_remaining.saturating_sub(tok);
            master_blocks.push(block);
        } else {
            let trimmed = truncate_to_token_budget(&block, doc_cap);
            let used = estimate_tokens(&trimmed);
            if used > 0 {
                pinned_remaining = pinned_remaining.saturating_sub(used);
                master_blocks.push(trimmed);
            }
        }
    }
    if let Some(arch_map) = arch_map_opt { master_blocks.push(arch_map); }

    let ctx_section = if master_blocks.is_empty() { "(No pinned context docs)".to_string() } else { master_blocks.join("\n\n") };
    let execution_order_label =
        "Unified Bottom-Up (Leaf cases implemented & human-verified first, then parent roll-up)";
    let resolved_root_str = workspace_root.map(|r| crate::workspace_path::resolve_local_workspace_root_path(&r.to_string_lossy())).filter(|s| !s.is_empty());
    let ws_name_clean = workspace_name.map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string).or_else(|| { resolved_root_str.as_deref().map(crate::workspace_path::default_workspace_name_from_path) });
    let workspace_identity_line = match (ws_name_clean.as_deref(), resolved_root_str.as_deref()) {
        (Some(name), Some(root)) => { format!("Workspace Name: `{name}` | Workspace Root Path: `{root}`\n") }
        (Some(name), None) => format!("Workspace Name: `{name}`\n"), (None, Some(root)) => format!("Workspace Root Path: `{root}`\n"), (None, None) => String::new(),
    };
    let layer0 = format!("Lokiro Workspace `{workspace_id}` | MCP Server URL: `http://127.0.0.1:{port}/mcp`\n{workspace_identity_line}Workflow Execution Order: {execution_order_label}\n\n## Master Context\n{ctx_section}");

    // Layer 1: Inherited Ancestor & Parent Context (bounded, sanitized decomposition summaries; never includes one-off Director Hint).
    let ancestors = collect_ancestor_chain(anchor_task, all_tasks, all_edges);
    let mut ancestor_lines = Vec::new();
    let mut seen_summaries: HashSet<String> = HashSet::new();
    for anc in &ancestors {
        let bounded_desc = truncate_to_token_budget(&anc.description, 256);
        let mut line = format!("- `{}` **{}**: {}", anc.task_id, anc.title, bounded_desc);
        if let Some(ref raw_sum) = anc.decomposition_summary {
            let clean = sanitize_context_summary(raw_sum, 256);
            if !clean.is_empty() { seen_summaries.insert(clean.clone()); line.push_str(&format!("\n  - Decomposition Understanding: {clean}")); }
        }
        ancestor_lines.push(line);
    }
    if let Some(raw_self_sum) = anchor_task.metadata.get("decomposition_summary").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
    {
        let clean_self = sanitize_context_summary(raw_self_sum, 256);
        if !clean_self.is_empty() && !seen_summaries.contains(&clean_self) {
            ancestor_lines.push(format!("- Inherited Parent Understanding: {clean_self}"));
        }
    }
    let ancestor_section = if ancestor_lines.is_empty() {
        String::new()
    } else {
        let bounded_anc = truncate_to_token_budget(&ancestor_lines.join("\n"), STATIC_PREFIX_ANCESTOR_MAX_TOKENS);
        format!("\n\n## Inherited Ancestor & Parent Context\n{bounded_anc}")
    };

    // Layer 2: Static Shared Sibling Plan (task IDs, titles, write scopes ONLY — no volatile status/handoffs).
    let sibling_section = if let Some(pid) = include_siblings_for_parent {
        let mut siblings: Vec<&TaskNode> = all_tasks.iter().filter(|t| { t.status != TaskStatus::Cancelled && t.parent_task_id.as_deref() == Some(pid) }).collect();
        siblings.sort_by(|a, b| a.id.cmp(&b.id));
        if siblings.is_empty() { String::new() } else {
            let lines: Vec<String> = siblings.iter().map(|s| {
                    let scope = if s.write_scope.is_empty() { "unrestricted".to_string() } else { s.write_scope.join(", ") };
                    format!("- `{}` **{}** (scope: {})", s.id, s.title, scope)
                }).collect();
            format!("\n\n## Shared Sibling Plan (Parent `{pid}`)\n{}", lines.join("\n"))
        }
    } else { String::new() };

    let system_prefix = format!("{layer0}{ancestor_section}{sibling_section}");
    let prefix_sha256 = short_sha256(&system_prefix);

    CacheablePrefixBundle { system_prefix, prefix_sha256, pinned_doc_versions }
}

pub(super) struct LiveTaskPromptBundle {
    pub(super) effective_system_prefix: String,
    pub(super) prefix_sha256: String,
    pub(super) full_prompt: String,
    pub(super) delta_prompt: String,
    pub(super) fallback_full_prompt: String,
    pub(super) delivered_doc_versions: BTreeMap<String, i64>,
    pub(super) delivered_message_ids: Vec<String>,
    pub(super) delivered_handoff_fingerprints: BTreeMap<String, String>,
    pub(super) delivered_incremental_note_ids: Vec<String>,
    pub(super) total_supplement_count: usize,
}

/// Renders the per-task Subagent Parallel Assistance protocol section when enabled.
///
/// Always injected into dynamic Layer 3 prompt bodies (never into the byte-stable static prefix).
pub(super) fn render_subagent_parallel_guidance(
    policy: &SubagentAssistPolicy,
    task: &TaskNode,
    working_dir: &Path,
) -> String {
    if !policy.enabled {
        return String::new();
    }
    let write_scope = if task.write_scope.is_empty() {
        "unrestricted (within working directory)".to_string()
    } else {
        task.write_scope.join(", ")
    };
    let delegation_activities = if policy.allow_write_delegation {
        "read-only exploration, disjoint-file implementation edits, parallel tests, and code review"
    } else {
        "read-only exploration, analysis, parallel tests, and code review only (do NOT delegate file writes to subagents)"
    };
    let preferred_model_line = policy
        .preferred_model
        .as_deref()
        .map(|m| format!("\n- Preferred Subagent Model: `{m}`"))
        .unwrap_or_default();
    format!(
        "\n\n## In-Task Subagent Parallel Assistance (Enabled by Default)\n\
         - Max Parallel Subagents: up to `{max}` concurrent subagents (`allow_write_delegation = {allow_write}`){preferred_model_line}\n\
         - Actively use your runtime's native subagent capabilities (e.g., `invoke_subagent` in Antigravity or multi-agent threads in Codex) to parallelize {delegation_activities}.\n\
         - Every subagent MUST operate strictly inside `{workdir}` (your isolated Git worktree) and stay within Write Scope (`{write_scope}`). When delegating write edits to multiple subagents, assign strictly disjoint file ownership per subagent so no two subagents edit the same file concurrently.\n\
         - Only this primary task agent may perform final integration verification, call `context_propose_patch`, and submit `task_submit_handoff` — subagents must NEVER submit task handoffs or directly mutate Master Context.",
        max = policy.max_parallel_subagents,
        allow_write = policy.allow_write_delegation,
        workdir = working_dir.display(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn build_live_task_prompt_parts(
    state: &AppState, workspace_id: &str, workspace_root: &Path, run_id: &str, agent_id: &str, task: &TaskNode, compiled_plan: &CompiledPlan, working_dir: &Path, prior_session: Option<&SharedConversationSession>,
) -> LiveTaskPromptBundle {
    let docs = state.store.list_context_docs(workspace_id).await.unwrap_or_default();
    let steps = state.store.list_run_steps(run_id).await.unwrap_or_default();
    let all_tasks = state.store.list_tasks(workspace_id, None).await.unwrap_or_default();
    let all_edges = state.store.list_edges(workspace_id).await.unwrap_or_default();
    let title_map: std::collections::HashMap<&str, &str> = all_tasks.iter().map(|t| (t.id.as_str(), t.title.as_str())).collect();
    let edge_kind_map: std::collections::HashMap<(&str, &str), EdgeKind> = all_edges.iter().map(|e| ((e.from_task_id.as_str(), e.to_task_id.as_str()), e.kind)).collect();
    let step_map: std::collections::HashMap<&str, &lokiro_core::RunStep> =
        steps.iter().map(|s| (s.task_id.as_str(), s)).collect();

    let upstream_ids: Vec<String> = compiled_plan.context_plan.iter().find(|entry| entry.task_id == task.id).map(|entry| entry.upstream_handoff_task_ids.clone()).unwrap_or_default();
    let child_tasks: Vec<&TaskNode> = all_tasks.iter().filter(|t| { t.parent_task_id.as_deref() == Some(task.id.as_str()) && t.status != TaskStatus::Cancelled }).collect();
    let is_parent_rollup = !child_tasks.is_empty();
    let child_id_set: HashSet<&str> = child_tasks.iter().map(|c| c.id.as_str()).collect();

    let mut handoff_lookup_ids = upstream_ids.clone();
    if let Some(ref pid) = task.parent_task_id {
        for t in &all_tasks {
            if t.parent_task_id.as_deref() == Some(pid.as_str())
                && !handoff_lookup_ids.contains(&t.id)
            { handoff_lookup_ids.push(t.id.clone()); }
        }
    }
    for child in &child_tasks { if !handoff_lookup_ids.contains(&child.id) { handoff_lookup_ids.push(child.id.clone()); } }
    let fallback_handoffs = state.store.latest_task_handoffs(workspace_id, &handoff_lookup_ids).await.unwrap_or_default();

    // In parent roll-up mode, child handoffs & diffs are presented exclusively in `parent_rollup_section`
    // (sanitized and bounded) to prevent duplicate injection in `## Upstream Handoffs`.
    let upstream_handoffs: Vec<UpstreamHandoffSlice> = upstream_ids.iter().filter(|uid| !(is_parent_rollup && child_id_set.contains(uid.as_str()))).filter_map(|uid| {
            let step = step_map.get(uid.as_str()).copied();
            let fallback = fallback_handoffs.get(uid);
            let handoff_summary = step.and_then(|s| s.handoff_summary.clone()).or_else(|| fallback.and_then(|f| f.0.clone()));
            let diff_summary = step.and_then(|s| s.diff_summary.clone()).or_else(|| fallback.and_then(|f| f.1.clone()));
            if handoff_summary.is_none() && diff_summary.is_none() && step.is_none() { return None; }
            let edge_kind = edge_kind_map.get(&(task.id.as_str(), uid.as_str())).copied().unwrap_or(EdgeKind::HardDependency);
            Some(UpstreamHandoffSlice { task_id: uid.clone(), task_title: title_map.get(uid.as_str()).copied().unwrap_or(uid.as_str()).to_string(), edge_kind, diff_summary, handoff_summary })
        }).collect();
    let visible_ch_names = allowed_channels(compiled_plan, &task.id);
    let visible_channels_spec: Vec<_> = compiled_plan.channels.iter().filter(|ch| visible_ch_names.iter().any(|n| n == &ch.name)).cloned().collect();

    // Single build_context_packet call (active leases omitted here; only needed by MCP agents claiming leases).
    let packet = build_context_packet(task, Some(run_id), &docs, upstream_handoffs, Vec::new(), visible_channels_spec, None);

    let ws_name_opt = state.store.get_workspace(workspace_id).await.ok().map(|w| w.name);
    let prefix_bundle = build_static_context_prefix(workspace_id, ws_name_opt.as_deref(), state.http_port, Some(workspace_root), &docs, task, &all_tasks, &all_edges, task.parent_task_id.as_deref());

    let (effective_system_prefix, effective_prefix_sha256) =
        match prior_session.and_then(|s| { s.frozen_system_prompt.as_ref().map(|p| (p, s.prefix_sha256.as_ref())) }) {
            Some((frozen, sha)) => (frozen.clone(), sha.cloned().unwrap_or_else(|| short_sha256(frozen))),
            None => (prefix_bundle.system_prefix.clone(), prefix_bundle.prefix_sha256.clone()),
        };

    // Track which docs are delivered (either in fresh Layer 0 or as deltas in Layer 3).
    let mut delivered_doc_versions = prior_session.map(|s| s.seen_doc_versions.clone()).unwrap_or_default();
    if prior_session.and_then(|s| s.frozen_system_prompt.as_ref()).is_none() {
        for (doc_id, ver) in &prefix_bundle.pinned_doc_versions { delivered_doc_versions.insert(doc_id.clone(), *ver); }
    }

    // Updated or newly pinned Master Context docs when resuming a frozen system prompt.
    let updated_pinned_section = if let Some(prior) = prior_session
        && prior.frozen_system_prompt.is_some()
    {
        let updated_docs: Vec<&MasterContextDoc> = packet.pinned_docs.iter().filter(|d| prior.seen_doc_versions.get(&d.id).copied() != Some(d.version)).collect();
        if updated_docs.is_empty() { String::new() } else {
            let rendered: Vec<String> = updated_docs.iter().map(|d| {
                    delivered_doc_versions.insert(d.id.clone(), d.version);
                    format!("### {} ({}, v{})\n{}", d.title, d.slug, d.version, d.content)
                }).collect();
            format!("\n\n## Updated Master Context Docs\n{}", rendered.join("\n\n"))
        }
    } else { String::new() };

    // Scoped docs live in Layer 3 (task delta), never inside the shared system prefix.
    let build_scoped_docs_section = |filter_seen: bool, versions_out: &mut BTreeMap<String, i64>| {
        let selected: Vec<&MasterContextDoc> = packet.scoped_docs.iter().filter(|d| {
                if !filter_seen { return true; }
                prior_session.is_none_or(|p| p.seen_doc_versions.get(&d.id).copied() != Some(d.version))
            }).collect();
        if selected.is_empty() { String::new() } else {
            let rendered: Vec<String> = selected.iter().map(|d| {
                    versions_out.insert(d.id.clone(), d.version);
                    format!("### {} ({})\n{}", d.title, d.slug, d.content)
                }).collect();
            format!("\n\n## Scoped Context Docs\n{}", rendered.join("\n\n"))
        }
    };
    let scoped_docs_delta_section = build_scoped_docs_section(true, &mut delivered_doc_versions);
    let mut full_fallback_versions = doc_versions_map(&packet.pinned_docs);
    let scoped_docs_full_section = build_scoped_docs_section(false, &mut full_fallback_versions);

    // Upstream handoffs & non-overlapping completed sibling handoffs (deduplicated by task_id & fingerprint).
    let mut delivered_handoff_fingerprints = prior_session.map(|s| s.seen_handoff_fingerprints.clone()).unwrap_or_default();

    let mut upstream_lines_delta = Vec::new();
    let mut upstream_lines_full = Vec::new();
    let mut seen_upstream_ids: HashSet<String> = HashSet::new();
    for u in packet.upstream_handoffs.iter().filter(|u| u.handoff_summary.is_some() || u.diff_summary.is_some())
    {
        seen_upstream_ids.insert(u.task_id.clone());
        let h_raw = u.handoff_summary.as_deref().unwrap_or("");
        let d_raw = u.diff_summary.as_deref().unwrap_or("");
        let fp = short_sha256(&format!("{h_raw}|{d_raw}"));

        let mut parts = Vec::new();
        if let Some(s) = u.handoff_summary.as_deref() { parts.push(format!("Handoff: {}", truncate_text_bounded(s, MAX_HANDOFF_PROMPT_CHARS))); }
        if let Some(d) = u.diff_summary.as_deref() { parts.push(format!("Diff: {}", truncate_text_bounded(d, MAX_HANDOFF_PROMPT_CHARS))); }
        let line = format!("- Task '{}' (`{}`, {:?}): {}", u.task_title, u.task_id, u.edge_kind, parts.join(" | "));
        upstream_lines_full.push(line.clone());

        let already_seen = prior_session.is_some_and(|p| p.seen_handoff_fingerprints.get(&u.task_id).map(String::as_str) == Some(fp.as_str()));
        if !already_seen { delivered_handoff_fingerprints.insert(u.task_id.clone(), fp); upstream_lines_delta.push(line); }
    }

    let mut sibling_handoff_lines_delta = Vec::new();
    let mut sibling_handoff_lines_full = Vec::new();
    if let Some(ref pid) = task.parent_task_id {
        let siblings = collect_sibling_slices(pid, Some(&task.id), &all_tasks, &step_map, &fallback_handoffs);
        for sib in siblings {
            if seen_upstream_ids.contains(&sib.task_id) { continue; }
            if let Some(ref h_raw) = sib.handoff_summary
                && !h_raw.trim().is_empty()
            {
                let fp = short_sha256(h_raw);
                let line = format!("- Sibling '{}' (`{}`): {}", sib.title, sib.task_id, truncate_text_bounded(h_raw, MAX_HANDOFF_PROMPT_CHARS));
                sibling_handoff_lines_full.push(line.clone());
                let already_seen = prior_session.is_some_and(|p| { p.seen_handoff_fingerprints.get(&sib.task_id).map(String::as_str) == Some(fp.as_str()) });
                if !already_seen { delivered_handoff_fingerprints.insert(sib.task_id, fp); sibling_handoff_lines_delta.push(line); }
            }
        }
    }

    let format_handoff_sections = |up: &[String], sib: &[String]| -> String {
        let mut out = String::new();
        if !up.is_empty() { out.push_str(&format!("\n## Upstream Handoffs\n{}", up.join("\n"))); }
        if !sib.is_empty() { out.push_str(&format!("\n\n## Completed Sibling Handoffs\n{}", sib.join("\n"))); }
        out
    };
    let handoff_delta_section =
        format_handoff_sections(&upstream_lines_delta, &sibling_handoff_lines_delta);
    let handoff_full_section =
        format_handoff_sections(&upstream_lines_full, &sibling_handoff_lines_full);

    // Recent visible channel messages (deduplicated by message ID against prior_session).
    let mut delivered_message_ids = prior_session.map(|s| s.seen_message_ids.clone()).unwrap_or_default();
    let prior_msg_id_set: HashSet<&str> = prior_session.map(|s| s.seen_message_ids.iter().map(String::as_str).collect()).unwrap_or_default();

    let mut recent_messages_delta_lines = Vec::new();
    let mut recent_messages_full_lines = Vec::new();
    if let Ok(run_channels) = state.store.list_channels(workspace_id, Some(run_id)).await {
        for ch in run_channels.into_iter().filter(|ch| visible_ch_names.iter().any(|n| n == &ch.name))
        {
            if let Ok(msgs) = state.store.list_discussion_messages(&ch.id, None, Some(10)).await {
                for m in msgs {
                    let line = format!("- [#{}] {}: {}", ch.name, m.sender_name, truncate_text_bounded(&m.content, MAX_CHANNEL_MSG_CHARS));
                    if recent_messages_full_lines.len() < 15 { recent_messages_full_lines.push(line.clone()); }
                    if !prior_msg_id_set.contains(m.id.as_str())
                        && recent_messages_delta_lines.len() < 15
                    {
                        recent_messages_delta_lines.push(line);
                        if !delivered_message_ids.iter().any(|id| id == &m.id) { delivered_message_ids.push(m.id); }
                    }
                }
            }
            if recent_messages_full_lines.len() >= 15 && recent_messages_delta_lines.len() >= 15 { break; }
        }
    }
    let recent_messages_delta_section = if recent_messages_delta_lines.is_empty() { String::new() } else { format!("\n\n## Recent Visible Channel Messages\n{}", recent_messages_delta_lines.join("\n")) };
    let recent_messages_full_section = if recent_messages_full_lines.is_empty() { String::new() } else { format!("\n\n## Recent Visible Channel Messages\n{}", recent_messages_full_lines.join("\n")) };

    let visible_peers = allowed_peers(compiled_plan, &task.id);
    let visible_channels = allowed_channels(compiled_plan, &task.id);
    let confirm_note = if compiled_plan.human_confirm_task_ids.iter().any(|id| id == &task.id)
    {
        "\n   - **Human Acceptance Gate**: This is a leaf / reviewed case. Submitting handoff places it in `in_review` until the Human Director confirms completion before parent tasks unlock."
    } else { "" };

    let mut supplement_lines = Vec::new();
    if let Some(arr) = task.metadata.get("human_supplements").and_then(Value::as_array)
    {
        for (idx, item) in arr.iter().enumerate() {
            if let Some(note) = item.get("note").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
            {
                let by = item.get("decided_by").and_then(Value::as_str).unwrap_or("human_director");
                supplement_lines.push(format!("{}. [{}] {}", idx + 1, by, note));
            }
        }
    }
    if supplement_lines.is_empty()
        && let Some(latest) = task.metadata.get("latest_human_supplement").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
    { supplement_lines.push(format!("1. [human_director] {latest}")); }
    let total_supplement_count = supplement_lines.len();

    let build_revision_section = |lines: &[String], include_prior_handoff: bool| -> String {
        if lines.is_empty() { return String::new(); }
        let prior_handoff = if include_prior_handoff {
            step_map.get(task.id.as_str()).and_then(|s| s.handoff_summary.as_deref()).map(str::trim).filter(|s| !s.is_empty()).map(|h| format!("Previous Handoff Summary: {h}\n")).unwrap_or_default()
        } else { String::new() };
        format!(
            "\n\n## Human Director Revision Feedback (Must Address)\n{prior_handoff}Feedback History:\n{}\nIMPORTANT: Continue from the current working directory state, address every item in the Human Director's feedback above, verify your changes, and submit an updated handoff via `task_submit_handoff`.",
            lines.join("\n")
        )
    };
    let full_revision_section = build_revision_section(&supplement_lines, true);

    let parent_rollup_section = if is_parent_rollup {
        let child_lines: Vec<String> = child_tasks.iter().map(|c| {
                let step = step_map.get(c.id.as_str()).copied();
                let fallback = fallback_handoffs.get(&c.id);
                let handoff = step.and_then(|s| s.handoff_summary.as_deref()).or_else(|| fallback.and_then(|f| f.0.as_deref())).map(str::trim).filter(|s| !s.is_empty());
                let diff = step.and_then(|s| s.diff_summary.as_deref()).or_else(|| fallback.and_then(|f| f.1.as_deref())).map(str::trim).filter(|s| !s.is_empty());
                let scope = if c.write_scope.is_empty() { "unrestricted".to_string() } else { c.write_scope.join(", ") };
                let mut details = vec![format!("status: {:?}", c.status), format!("scope: {scope}")];
                if let Some(h) = handoff {
                    let clean_h = sanitize_context_summary(h, MAX_HANDOFF_PROMPT_CHARS);
                    if !clean_h.is_empty() {
                        details.push(format!("handoff: {}", truncate_text_bounded(&clean_h, MAX_HANDOFF_PROMPT_CHARS)));
                    }
                }
                if let Some(d) = diff {
                    details.push(format!("diff: {}", truncate_text_bounded(d, MAX_HANDOFF_PROMPT_CHARS)));
                }
                format!("- `{}` **{}** ({})", c.id, c.title, details.join(" | "))
            }).collect();

        let run_conflicts = state.store.list_worktree_merge_conflicts(workspace_id, Some(run_id)).await.unwrap_or_default();
        let conflict_lines: Vec<String> = run_conflicts.iter().filter(|c| {
                child_id_set.contains(c.incoming_task_id.as_str())
                    || c.counterparty_task_id.as_deref().is_some_and(|cid| child_id_set.contains(cid))
            }).map(|c| {
                let mut parts = vec![format!("status: {:?}", c.status), format!("incoming: `{}`", c.incoming_task_id)];
                if let Some(ref cp) = c.counterparty_task_id { parts.push(format!("counterparty: `{cp}`")); }
                if !c.conflicted_files.is_empty() { parts.push(format!("files: [{}]", c.conflicted_files.join(", "))); }
                if let Some(ref sha) = c.resolved_merge_sha { parts.push(format!("merge_sha: `{sha}`")); }
                if let Some(ref summary) = c.resolution_summary { parts.push(format!("resolution: {}", truncate_text_bounded(summary, MAX_CHANNEL_MSG_CHARS))); }
                if let Some(ref err) = c.last_error { parts.push(format!("last_error: {}", truncate_text_bounded(err, MAX_CHANNEL_MSG_CHARS))); }
                format!("- Conflict `{}` ({})", c.id, parts.join(" | "))
            }).collect();

        let conflicts_block = if conflict_lines.is_empty() { String::new() } else { format!("\n### Child Worktree Merge Conflicts\n{}", conflict_lines.join("\n")) };
        format!("\n\n## Parent Roll-Up & Conflict Integration Context\nAll child subtasks below have completed and been merged into the base branch for this roll-up pass:\n{}{conflicts_block}", child_lines.join("\n"))
    } else { String::new() };

    let instructions_section = if is_parent_rollup {
        format!(
            "## Instructions\n\
             1. This is a **Parent Roll-Up & Conflict Integration** step. Verify that all child changes integrate cleanly and directly resolve any remaining cross-child merge, conflict, compile, or test issues inside `{workdir}` in a single autonomous pass (respecting your Write Scope).\n\
             2. **DO NOT pause to ask the user questions, request confirmation, or wait for follow-up in chat.** Complete verification and any needed conflict fixes autonomously in this turn.\n\
             3. **ALWAYS call `task_submit_handoff(workspace_id=\"{workspace_id}\", run_id=\"{run_id}\", task_id=\"{task_id}\", agent_id=\"{agent_id}\", handoff_summary=...)`** before finishing — even when all child changes already integrated cleanly and zero additional code edits are required.{confirm_note}\n\
             4. Summarize integration verification, any conflict fixes applied, and test results in your final response.",
            workdir = working_dir.display(), task_id = task.id, confirm_note = confirm_note,
        )
    } else {
        format!(
            "## Instructions\n\
             1. Complete this task within `{workdir}` respecting your Write Scope.\n\
             2. If the `lokiro` MCP tools are available in this session, you may use `peer_discover`, `discussion_read`/`discussion_post`, `context_propose_patch`, and call `task_submit_handoff(workspace_id=\"{workspace_id}\", run_id=\"{run_id}\", task_id=\"{task_id}\", agent_id=\"{agent_id}\", handoff_summary=...)` when finished.{confirm_note}\n\
             3. Summarize concrete changes and test results in your final response.",
            workdir = working_dir.display(), task_id = task.id, confirm_note = confirm_note,
        )
    };

    let is_compact_revision = prior_session.is_some_and(|s| s.seen_task_ids.iter().any(|id| id == &task.id))
        && !supplement_lines.is_empty();

    let resume_checkpoint_section = build_resume_checkpoint_section(
        state, workspace_id, workspace_root, run_id, task, working_dir, step_map.get(task.id.as_str()).copied(),
    ).await;

    // Collect undelivered incremental context notes from prior turns in the shared window + task metadata.
    let mut delivered_incremental_note_ids = prior_session
        .map(|s| s.delivered_incremental_note_ids.clone())
        .unwrap_or_default();
    let prior_delivered_note_set: HashSet<&str> = prior_session
        .map(|s| s.delivered_incremental_note_ids.iter().map(String::as_str).collect())
        .unwrap_or_default();
    let mut incremental_note_lines: Vec<String> = Vec::new();
    let mut seen_note_texts: HashSet<String> = HashSet::new();

    if let Some(prior) = prior_session {
        for note in &prior.pending_incremental_notes {
            if prior_delivered_note_set.contains(note.id.as_str()) {
                continue;
            }
            let text_clean = note.note.trim();
            if text_clean.is_empty() {
                continue;
            }
            let norm = text_clean.to_ascii_lowercase();
            if seen_note_texts.insert(norm) {
                incremental_note_lines.push(format!(
                    "- [From '{}' (`{}`)]: {}",
                    note.source_task_title,
                    short_id(&note.source_task_id),
                    truncate_text_bounded(text_clean, MAX_CHANNEL_MSG_CHARS)
                ));
            }
            if !delivered_incremental_note_ids.iter().any(|id| id == &note.id) {
                delivered_incremental_note_ids.push(note.id.clone());
            }
        }
    }
    if let Some(arr) = task.metadata.get("incremental_dialogue_notes").and_then(Value::as_array) {
        for item in arr {
            let (note_id_opt, source_label, text_opt) = match item {
                Value::String(s) => (None, "previous turn".to_string(), Some(s.as_str())),
                Value::Object(obj) => {
                    let nid = obj.get("id").and_then(Value::as_str).map(ToString::to_string);
                    let src = obj
                        .get("source_task_title")
                        .or_else(|| obj.get("source_task_id"))
                        .and_then(Value::as_str)
                        .unwrap_or("previous turn")
                        .to_string();
                    let txt = obj
                        .get("note")
                        .or_else(|| obj.get("content"))
                        .and_then(Value::as_str);
                    (nid, src, txt)
                }
                _ => (None, String::new(), None),
            };
            if let Some(ref nid) = note_id_opt
                && prior_delivered_note_set.contains(nid.as_str())
            {
                continue;
            }
            if let Some(text_raw) = text_opt.map(str::trim).filter(|s| !s.is_empty()) {
                let norm = text_raw.to_ascii_lowercase();
                if seen_note_texts.insert(norm) {
                    incremental_note_lines.push(format!(
                        "- [From '{source_label}']: {}",
                        truncate_text_bounded(text_raw, MAX_CHANNEL_MSG_CHARS)
                    ));
                }
                if let Some(nid) = note_id_opt
                    && !delivered_incremental_note_ids.iter().any(|id| id == &nid)
                {
                    delivered_incremental_note_ids.push(nid);
                }
            }
        }
    }
    let incremental_context_section = if incremental_note_lines.is_empty() {
        String::new()
    } else {
        let capped: Vec<String> = incremental_note_lines.into_iter().take(12).collect();
        format!(
            "\n\n## Incremental Context From Previous Turns\n{}",
            capped.join("\n")
        )
    };

    // Collect structured adjustment notes when earlier turns revised this task's description/scope.
    let mut adjusted_task_lines: Vec<String> = Vec::new();
    if let Some(arr) = task.metadata.get("dialogue_adjustments").and_then(Value::as_array) {
        for item in arr {
            let src = item
                .get("source_task_title")
                .or_else(|| item.get("source_task_id"))
                .and_then(Value::as_str)
                .unwrap_or("previous turn");
            let rationale = item
                .get("rationale")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(r) = rationale {
                adjusted_task_lines.push(format!(
                    "- [From '{src}']: {}",
                    truncate_text_bounded(r, MAX_CHANNEL_MSG_CHARS)
                ));
            }
        }
    }
    let adjusted_task_notes_section = if adjusted_task_lines.is_empty() {
        String::new()
    } else {
        let capped: Vec<String> = adjusted_task_lines.into_iter().take(8).collect();
        format!(
            "\n\n## Adjusted Task Content Notes\nThis task description was updated based on earlier findings in the shared conversation window (original description preserved in metadata):\n{}",
            capped.join("\n")
        )
    };

    let hints_root = if working_dir.is_dir() { working_dir } else { workspace_root };
    let scoped_hints_raw = build_scoped_file_hints(hints_root, &task.write_scope, &task.read_scope, SCOPED_FILE_HINTS_MAX_TOKENS);
    let scoped_file_hints_section = if scoped_hints_raw.is_empty() { String::new() } else { format!("\n\n{scoped_hints_raw}") };
    let subagent_policy = SubagentAssistPolicy::from_task_metadata(&task.metadata);
    let subagent_guidance_section = render_subagent_parallel_guidance(&subagent_policy, task, working_dir);

    let full_delta_prompt = format!(
        "You are executing Lokiro workflow task `{task_id}` (Run `{run_id}`, Agent `{agent_id}`, Workspace `{workspace_id}`).\n\
         Working directory: `{workdir}`\n\n\
         ## Task\n\
         Title: {title}\n\
         Description: {desc}\n\
         Write Scope: {write_scope}\n\
         Visible Peers: {peers}\n\
         Visible Channels: {chans}{scoped_file_hints_section}{scoped_docs_section}\n\
         {upstream_section}{parent_rollup_section}{recent_messages_section}{resume_checkpoint_section}{incremental_context_section}{adjusted_task_notes_section}{revision_section}{subagent_guidance_section}\n\n\
         {instructions_section}",
        task_id = task.id, workdir = working_dir.display(), title = task.title, desc = task.description,
        write_scope = if task.write_scope.is_empty() { "unrestricted".to_string() } else { task.write_scope.join(", ") }, peers = if visible_peers.is_empty() { "none".to_string() } else { visible_peers.join(", ") },
        chans = if visible_channels.is_empty() { "none".to_string() } else { visible_channels.join(", ") }, scoped_file_hints_section = scoped_file_hints_section, scoped_docs_section = scoped_docs_full_section,
        upstream_section = handoff_full_section, parent_rollup_section = parent_rollup_section, recent_messages_section = recent_messages_full_section, resume_checkpoint_section = resume_checkpoint_section,
        incremental_context_section = incremental_context_section, adjusted_task_notes_section = adjusted_task_notes_section,
        revision_section = full_revision_section, subagent_guidance_section = subagent_guidance_section, instructions_section = instructions_section,
    );

    let delta_prompt = if is_compact_revision {
        let seen_count = prior_session.map_or(0, |s| s.seen_supplement_count);
        let new_supplements: &[String] = if seen_count < supplement_lines.len() { &supplement_lines[seen_count..] } else { &supplement_lines[supplement_lines.len() - 1..] };
        let compact_revision_section = build_revision_section(new_supplements, false);
        format!(
            "Continue Lokiro workflow task `{task_id}` (Run `{run_id}`, Agent `{agent_id}`, Workspace `{workspace_id}`).\n\
             Working directory: `{workdir}`\
             {updated_pinned_section}{scoped_docs_delta_section}{handoff_delta_section}{recent_messages_delta_section}{resume_checkpoint_section}{incremental_context_section}{adjusted_task_notes_section}{compact_revision_section}\n\n\
             ## Instructions\n\
             1. Update your changes inside `{workdir}` addressing the feedback above and verify them.\n\
             2. Call `task_submit_handoff(workspace_id=\"{workspace_id}\", run_id=\"{run_id}\", task_id=\"{task_id}\", agent_id=\"{agent_id}\", handoff_summary=...)` when finished.{confirm_note}",
            task_id = task.id, workdir = working_dir.display(), confirm_note = confirm_note,
        )
    } else if prior_session.is_some() {
        format!(
            "You are executing Lokiro workflow task `{task_id}` (Run `{run_id}`, Agent `{agent_id}`, Workspace `{workspace_id}`).\n\
             Working directory: `{workdir}`\n\n\
             ## Task\n\
             Title: {title}\n\
             Description: {desc}\n\
             Write Scope: {write_scope}\n\
             Visible Peers: {peers}\n\
             Visible Channels: {chans}{scoped_file_hints_section}{updated_pinned_section}{scoped_docs_delta_section}\n\
             {handoff_delta_section}{parent_rollup_section}{recent_messages_delta_section}{resume_checkpoint_section}{incremental_context_section}{adjusted_task_notes_section}{full_revision_section}{subagent_guidance_section}\n\n\
             {instructions_section}",
            task_id = task.id, workdir = working_dir.display(), title = task.title, desc = task.description, write_scope = if task.write_scope.is_empty() { "unrestricted".to_string() } else { task.write_scope.join(", ") },
            peers = if visible_peers.is_empty() { "none".to_string() } else { visible_peers.join(", ") }, chans = if visible_channels.is_empty() { "none".to_string() } else { visible_channels.join(", ") },
        )
    } else { full_delta_prompt.clone() };

    let full_prompt = format!("{effective_system_prefix}\n\n{delta_prompt}");
    let fallback_full_prompt = format!("{}\n\n{}", prefix_bundle.system_prefix, full_delta_prompt);

    LiveTaskPromptBundle {
        effective_system_prefix, prefix_sha256: effective_prefix_sha256, full_prompt, delta_prompt, fallback_full_prompt,
        delivered_doc_versions, delivered_message_ids, delivered_handoff_fingerprints, delivered_incremental_note_ids, total_supplement_count,
    }
}

async fn build_resume_checkpoint_section(
    state: &AppState, workspace_id: &str, workspace_root: &Path, run_id: &str, task: &TaskNode, working_dir: &Path, current_step: Option<&lokiro_core::RunStep>,
) -> String {
    let mut bullets: Vec<String> = Vec::new();

    // 1. Inspect isolated worktree commits ahead & local edits vs base branch.
    if working_dir != workspace_root && working_dir.join(".git").exists() {
        let target_branch = current_git_branch(workspace_root).await.unwrap_or_else(|| "main".to_string());
        if let Ok(rs) = state.worktree_mgr.describe_resume_state(working_dir, &target_branch).await {
            if !rs.recent_commit_subjects.is_empty() {
                let count = rs.commits_ahead.max(rs.recent_commit_subjects.len() as u64);
                let subjects = rs.recent_commit_subjects.iter().take(5).cloned().collect::<Vec<_>>().join("; ");
                bullets.push(format!("- Prior checkpoint commits ahead of `{target_branch}` ({count}): {subjects}"));
            }
            let stat = rs.diff_stat.trim();
            if !stat.is_empty() {
                bullets.push(format!("- Existing worktree diff vs `{target_branch}`:\n```text\n{}\n```", truncate_text_bounded(stat, 800)));
            }
            if rs.has_uncommitted_changes && !rs.changed_files.is_empty() {
                bullets.push(format!("- Uncommitted/changed files in working directory: {}", rs.changed_files.join(", ")));
            } else if !rs.changed_files.is_empty() && stat.is_empty() {
                bullets.push(format!("- Changed files vs `{target_branch}`: {}", rs.changed_files.join(", ")));
            }
        }
    }

    // 2. Inspect prior failed/stalled error from step or recent audit events.
    if let Some(err) = current_step.and_then(|s| s.error_message.as_deref()).map(str::trim).filter(|s| !s.is_empty()) {
        bullets.push(format!("- Prior step interruption/error: {}", truncate_text_bounded(err, 400)));
    }

    if let Ok(events) = state.store.list_latest_timeline(workspace_id, None, Some(0), None, Some(120)).await {
        let mut prior_progress: Vec<String> = Vec::new();
        let mut prior_error: Option<String> = None;
        for ev in events.iter().filter(|e| e.task_id.as_deref() == Some(task.id.as_str())) {
            match ev.event_type.as_str() {
                "task.progress" => {
                    if let Some(msg) = ev.payload.get("message").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                        let is_generic_start = matches!(msg, "Worker started execution" | "Shared worker started execution" | "Parent rollup optimization started");
                        if !is_generic_start && ev.run_id.as_deref() != Some(run_id) {
                            prior_progress.push(truncate_text_bounded(msg, 200));
                        }
                    }
                }
                "task.failed" | "run.step_recovered" | "run.step_stalled" => {
                    if let Some(err) = ev.payload.get("error").or_else(|| ev.payload.get("reason")).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                        prior_error = Some(truncate_text_bounded(err, 300));
                    }
                }
                _ => {}
            }
        }
        if let Some(err) = prior_error
            && !bullets.iter().any(|b| b.contains(&err))
        {
            bullets.push(format!("- Prior attempt diagnostic: {err}"));
        }
        if !prior_progress.is_empty() {
            let tail: Vec<String> = prior_progress.into_iter().rev().take(3).collect::<Vec<_>>().into_iter().rev().collect();
            bullets.push(format!("- Recent progress from prior attempt: {}", tail.join(" -> ")));
        }
    }

    if bullets.is_empty() {
        return String::new();
    }

    let body = truncate_text_bounded(&bullets.join("\n"), 1_800);
    format!(
        "\n\n## Resume Checkpoint (Prior Interrupted Attempt)\n\
         This task is resuming from an interrupted or stalled previous attempt.\n\
         {body}\n\
         IMPORTANT: Inspect existing files and git history inside `{}` first, and continue from this checkpoint without redoing already-completed work.",
        working_dir.display()
    )
}

pub(super) struct SharedGroupPromptBundle {
    pub(super) system_prefix: String,
    pub(super) dynamic_body: String,
    pub(super) prefix_sha256: String,
    pub(super) delivered_doc_versions: BTreeMap<String, i64>,
    pub(super) delivered_message_ids: Vec<String>,
    pub(super) delivered_handoff_fingerprints: BTreeMap<String, String>,
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn build_shared_group_prompt(
    state: &AppState, workspace_id: &str, workspace_root: &Path, run_id: &str, parent_task_id: &str, parent_title: &str, compiled_plan: &CompiledPlan, entries: &[(&TaskNode, &str, &Path)],
) -> SharedGroupPromptBundle {
    let docs = state.store.list_context_docs(workspace_id).await.unwrap_or_default();
    let steps = state.store.list_run_steps(run_id).await.unwrap_or_default();
    let all_tasks = state.store.list_tasks(workspace_id, None).await.unwrap_or_default();
    let all_edges = state.store.list_edges(workspace_id).await.unwrap_or_default();

    let title_map: HashMap<&str, &str> = all_tasks.iter().map(|t| (t.id.as_str(), t.title.as_str())).collect();
    let edge_kind_map: HashMap<(&str, &str), EdgeKind> = all_edges.iter().map(|e| ((e.from_task_id.as_str(), e.to_task_id.as_str()), e.kind)).collect();
    let step_map: HashMap<&str, &lokiro_core::RunStep> =
        steps.iter().map(|s| (s.task_id.as_str(), s)).collect();

    let mut upstream_ref_counts: HashMap<String, usize> = HashMap::new();
    let mut all_lookup_ids = Vec::new();
    for (task, _, _) in entries {
        if let Some(entry) = compiled_plan.context_plan.iter().find(|e| e.task_id == task.id) {
            for uid in &entry.upstream_handoff_task_ids {
                *upstream_ref_counts.entry(uid.clone()).or_insert(0) += 1;
                if !all_lookup_ids.contains(uid) { all_lookup_ids.push(uid.clone()); }
            }
        }
    }
    for t in &all_tasks {
        if t.parent_task_id.as_deref() == Some(parent_task_id) && !all_lookup_ids.contains(&t.id) { all_lookup_ids.push(t.id.clone()); }
    }
    let fallback_handoffs = state.store.latest_task_handoffs(workspace_id, &all_lookup_ids).await.unwrap_or_default();

    let anchor = all_tasks.iter().find(|t| t.id == parent_task_id).unwrap_or(entries[0].0);
    let ws_name_opt = state.store.get_workspace(workspace_id).await.ok().map(|w| w.name);
    let prefix_bundle = build_static_context_prefix(workspace_id, ws_name_opt.as_deref(), state.http_port, Some(workspace_root), &docs, anchor, &all_tasks, &all_edges, Some(parent_task_id));
    let system_prefix = prefix_bundle.system_prefix;
    let prefix_sha256 = prefix_bundle.prefix_sha256;

    // Collect deduplicated union of non-pinned scoped docs across anchor and sibling entries.
    let mut delivered_doc_versions = prefix_bundle.pinned_doc_versions;
    let mut scoped_docs_by_id: BTreeMap<String, MasterContextDoc> = BTreeMap::new();
    let anchor_pkt = build_context_packet(anchor, Some(run_id), &docs, Vec::new(), Vec::new(), Vec::new(), None);
    for d in anchor_pkt.scoped_docs { scoped_docs_by_id.entry(d.id.clone()).or_insert(d); }
    for (task, _, _) in entries {
        let pkt = build_context_packet(task, Some(run_id), &docs, Vec::new(), Vec::new(), Vec::new(), None);
        for d in pkt.scoped_docs { scoped_docs_by_id.entry(d.id.clone()).or_insert(d); }
    }
    let mut scoped_docs_list: Vec<MasterContextDoc> = scoped_docs_by_id.into_values().collect();
    scoped_docs_list.sort_by(|a, b| a.slug.cmp(&b.slug).then_with(|| a.id.cmp(&b.id)));
    for d in &scoped_docs_list { delivered_doc_versions.insert(d.id.clone(), d.version); }
    let scoped_docs_section = if scoped_docs_list.is_empty() { String::new() } else {
        let rendered: Vec<String> = scoped_docs_list.iter().map(|d| format!("### {} ({})\n{}", d.title, d.slug, d.content)).collect();
        format!("## Scoped Context Docs\n{}\n\n", rendered.join("\n\n"))
    };

    // Lift upstream handoffs referenced by >= 2 siblings once into `## Shared Upstream Handoffs`,
    // recording delivered handoff fingerprints for incremental session tracking.
    let mut delivered_handoff_fingerprints: BTreeMap<String, String> = BTreeMap::new();
    let format_upstream_line = |uid: &str, edge_kind: EdgeKind, fp_out: &mut BTreeMap<String, String>| -> Option<String> {
        let step = step_map.get(uid).copied();
        let fallback = fallback_handoffs.get(uid);
        let handoff_summary = step.and_then(|s| s.handoff_summary.clone()).or_else(|| fallback.and_then(|f| f.0.clone()));
        let diff_summary = step.and_then(|s| s.diff_summary.clone()).or_else(|| fallback.and_then(|f| f.1.clone()));
        if handoff_summary.is_none() && diff_summary.is_none() { return None; }
        let h_raw = handoff_summary.as_deref().unwrap_or("");
        let d_raw = diff_summary.as_deref().unwrap_or("");
        fp_out.insert(uid.to_string(), short_sha256(&format!("{h_raw}|{d_raw}")));
        let mut parts = Vec::new();
        if let Some(s) = handoff_summary { parts.push(format!("Handoff: {}", truncate_text_bounded(&s, MAX_HANDOFF_PROMPT_CHARS))); }
        if let Some(d) = diff_summary { parts.push(format!("Diff: {}", truncate_text_bounded(&d, MAX_HANDOFF_PROMPT_CHARS))); }
        let title = title_map.get(uid).copied().unwrap_or(uid);
        Some(format!("- Task '{title}' (`{uid}`, {edge_kind:?}): {}", parts.join(" | ")))
    };

    let mut shared_upstream_ids: Vec<String> = upstream_ref_counts.iter().filter(|&(_, count)| *count >= 2).map(|(uid, _)| uid.clone()).collect();
    shared_upstream_ids.sort();
    let shared_upstream_set: HashSet<String> = shared_upstream_ids.iter().cloned().collect();
    let shared_upstream_lines: Vec<String> = shared_upstream_ids.iter().filter_map(|uid| format_upstream_line(uid, EdgeKind::HardDependency, &mut delivered_handoff_fingerprints)).collect();
    let shared_upstream_section = if shared_upstream_lines.is_empty() { String::new() } else { format!("## Shared Upstream Handoffs\n{}\n\n", shared_upstream_lines.join("\n")) };

    let mut visible_ch_union: BTreeSet<String> = BTreeSet::new();
    for (task, _, _) in entries { for ch in allowed_channels(compiled_plan, &task.id) { visible_ch_union.insert(ch); } }
    let mut recent_messages_lines = Vec::new();
    let mut delivered_message_ids: Vec<String> = Vec::new();
    if let Ok(run_channels) = state.store.list_channels(workspace_id, Some(run_id)).await {
        for ch in run_channels.into_iter().filter(|ch| visible_ch_union.contains(&ch.name))
        {
            if let Ok(msgs) = state.store.list_discussion_messages(&ch.id, None, Some(10)).await {
                for m in msgs {
                    recent_messages_lines.push(format!("- [#{}] {}: {}", ch.name, m.sender_name, truncate_text_bounded(&m.content, MAX_CHANNEL_MSG_CHARS)));
                    if !delivered_message_ids.iter().any(|id| id == &m.id) { delivered_message_ids.push(m.id); }
                    if recent_messages_lines.len() >= 15 { break; }
                }
            }
            if recent_messages_lines.len() >= 15 { break; }
        }
    }
    let recent_messages_section = if recent_messages_lines.is_empty() { String::new() } else { format!("## Recent Visible Channel Messages\n{}\n\n", recent_messages_lines.join("\n")) };

    let mut subtask_blocks = Vec::with_capacity(entries.len());
    for (idx, (task, agent_id, working_dir)) in entries.iter().enumerate() {
        let visible_peers = allowed_peers(compiled_plan, &task.id);
        let visible_channels = allowed_channels(compiled_plan, &task.id);
        let upstream_ids: Vec<String> = compiled_plan.context_plan.iter().find(|e| e.task_id == task.id).map(|e| e.upstream_handoff_task_ids.clone()).unwrap_or_default();
        let upstream_lines: Vec<String> = upstream_ids.iter().filter(|uid| !shared_upstream_set.contains(*uid)).filter_map(|uid| {
                let kind = edge_kind_map.get(&(task.id.as_str(), uid.as_str())).copied().unwrap_or(EdgeKind::HardDependency);
                format_upstream_line(uid, kind, &mut delivered_handoff_fingerprints)
            }).collect();

        let confirm_note = if compiled_plan.human_confirm_task_ids.iter().any(|id| id == &task.id)
        { " (Human Acceptance Gate: handoff places it in `in_review`)" } else { "" };
        let upstream_block = if upstream_lines.is_empty() { String::new() } else { format!("\nUpstream Handoffs:\n{}", upstream_lines.join("\n")) };

        let hints_root = if working_dir.is_dir() { *working_dir } else { workspace_root };
        let hints_raw = build_scoped_file_hints(hints_root, &task.write_scope, &task.read_scope, 160);
        let hints_block = if hints_raw.is_empty() {
            String::new()
        } else {
            let body = hints_raw.strip_prefix("## Scoped File Hints\n").unwrap_or(&hints_raw);
            format!("\nScoped File Hints:\n{body}")
        };

        let mut supplement_lines = Vec::new();
        if let Some(arr) = task.metadata.get("human_supplements").and_then(Value::as_array)
        {
            for (s_idx, item) in arr.iter().enumerate() {
                if let Some(note) = item.get("note").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
                {
                    let by = item.get("decided_by").and_then(Value::as_str).unwrap_or("human_director");
                    supplement_lines.push(format!("{}. [{}] {}", s_idx + 1, by, note));
                }
            }
        }
        if supplement_lines.is_empty()
            && let Some(latest) = task.metadata.get("latest_human_supplement").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
        { supplement_lines.push(format!("1. [human_director] {latest}")); }
        let revision_block = if supplement_lines.is_empty() { String::new() } else { format!("\nHuman Director Revision Feedback (Must Address):\n{}", supplement_lines.join("\n")) };

        subtask_blocks.push(format!(
            "### Sibling Subtask {num}: `{task_id}`\n\
             Task `{task_id}` (Run `{run_id}`, Agent `{agent_id}`, Workspace `{workspace_id}`)\n\
             Working directory: `{workdir}`\n\
             Title: {title}\n\
             Description: {desc}\n\
             Write Scope: {write_scope}\n\
             Visible Peers: {peers}\n\
             Visible Channels: {chans}{confirm_note}{hints_block}{upstream_block}{revision_block}\n\
             Required Handoff Call: `task_submit_handoff(workspace_id=\"{workspace_id}\", run_id=\"{run_id}\", task_id=\"{task_id}\", agent_id=\"{agent_id}\", handoff_summary=...)`",
            num = idx + 1, task_id = task.id, workdir = working_dir.display(), title = task.title, desc = task.description, write_scope = if task.write_scope.is_empty() { "unrestricted".to_string() } else { task.write_scope.join(", ") },
            peers = if visible_peers.is_empty() { "none".to_string() } else { visible_peers.join(", ") }, chans = if visible_channels.is_empty() { "none".to_string() } else { visible_channels.join(", ") },
        ));
    }

    let batch_subagent_policies: Vec<SubagentAssistPolicy> = entries
        .iter()
        .map(|(task, _, _)| SubagentAssistPolicy::from_task_metadata(&task.metadata))
        .filter(|p| p.enabled)
        .collect();
    let batch_subagent_section = if batch_subagent_policies.is_empty() {
        String::new()
    } else {
        let max_p = batch_subagent_policies.iter().map(|p| p.max_parallel_subagents).max().unwrap_or(lokiro_core::DEFAULT_SUBAGENT_MAX_PARALLEL);
        let allow_write = batch_subagent_policies.iter().any(|p| p.allow_write_delegation);
        let synthetic_policy = SubagentAssistPolicy {
            enabled: true,
            max_parallel_subagents: max_p,
            allow_write_delegation: allow_write,
            preferred_model: batch_subagent_policies.iter().find_map(|p| p.preferred_model.clone()),
        };
        render_subagent_parallel_guidance(&synthetic_policy, anchor, workspace_root)
    };

    let dynamic_body = format!(
        "{scoped_docs_section}{shared_upstream_section}{recent_messages_section}\
         ## Shared Sibling Execution Batch (Parent `{parent_task_id}`: {parent_title})\n\
         You are executing {count} sibling subtasks of parent `{parent_task_id}` inside ONE shared conversation context to maximize cache sharing and cross-subtask consistency.\n\n\
         {subtasks}{batch_subagent_section}\n\n\
         ## Shared Batch Instructions\n\
         1. Execute EACH sibling subtask above within its own `Working directory` and declared `Write Scope`.\n\
         2. Call `task_submit_handoff` separately for EACH `task_id` using its matching `agent_id` once its changes are verified.\n\
         3. Summarize concrete changes and test results for every sibling subtask in your final response.",
        count = entries.len(), subtasks = subtask_blocks.join("\n\n"),
    );

    SharedGroupPromptBundle {
        system_prefix,
        dynamic_body,
        prefix_sha256,
        delivered_doc_versions,
        delivered_message_ids,
        delivered_handoff_fingerprints,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lokiro_core::{Workspace, compile_workflow};

    fn make_prompt_task(id: &str, metadata: Value) -> TaskNode {
        let now = Utc::now();
        TaskNode {
            id: id.to_string(),
            workspace_id: "ws-prompt".to_string(),
            title: format!("Task {id}"),
            description: "Implement subagent guidance".to_string(),
            status: TaskStatus::Ready,
            priority: 10,
            isolation_mode: IsolationMode::GitWorktree,
            approval_policy: ApprovalPolicy::OnComplete,
            discovery_policy: Default::default(),
            write_scope: vec!["crates/lokiro-server/**".to_string()],
            read_scope: vec![],
            context_doc_ids: vec![],
            assigned_agent_id: None,
            preferred_provider: None,
            created_by_type: TaskAuthorType::Agent,
            created_by_id: "planner".to_string(),
            parent_task_id: None,
            kanban_column: "ready".to_string(),
            position_x: 0.0,
            position_y: 0.0,
            version: 1,
            metadata,
            created_at: now,
            updated_at: now,
        }
    }

    #[tokio::test]
    async fn subagent_guidance_defaults_enabled_respects_disable_and_keeps_static_prefix_byte_stable() {
        let store = lokiro_store::Store::in_memory().await.unwrap();
        let (state, _rx) = AppState::new(store);
        let now = Utc::now();
        state.store.create_workspace(Workspace {
            id: "ws-prompt".into(),
            name: "Prompt WS".into(),
            root_path: "/tmp/ws-prompt".into(),
            description: None,
            default_isolation: IsolationMode::GitWorktree,
            default_run_mode: lokiro_core::RunMode::Default,
            default_execution_mode: lokiro_core::ExecutionMode::default(),
            antigravity_project_id: None,
            created_at: now,
            updated_at: now,
        }).await.unwrap();

        let t_default = state.store.create_task(make_prompt_task("t-default", json!({}))).await.unwrap();
        let t_disabled = state.store.create_task(make_prompt_task("t-disabled", json!({ "subagent_assist": false }))).await.unwrap();
        let t_custom = state.store.create_task(make_prompt_task("t-custom", json!({
            "subagent_assist": true,
            "subagent_max_parallel": 6,
            "subagent_allow_write": false,
            "subagent_model": "flash"
        }))).await.unwrap();

        let all = vec![t_default.clone(), t_disabled.clone(), t_custom.clone()];
        let ids: Vec<String> = all.iter().map(|t| t.id.clone()).collect();
        let plan = compile_workflow(&all, &[], &ids, &CompileOptions {
            entry_task_ids: ids.clone(),
            include_pinned_context: true,
        }).unwrap();
        let (run, _, _) = state.store.start_run("ws-prompt", plan.clone(), "human_director").await.unwrap();

        let b_default = build_live_task_prompt_parts(
            &state, "ws-prompt", Path::new("/tmp/ws-prompt"), &run.id, "ag-1", &t_default, &plan, Path::new("/tmp/wt-default"), None,
        ).await;
        let b_disabled = build_live_task_prompt_parts(
            &state, "ws-prompt", Path::new("/tmp/ws-prompt"), &run.id, "ag-2", &t_disabled, &plan, Path::new("/tmp/wt-disabled"), None,
        ).await;
        let b_custom = build_live_task_prompt_parts(
            &state, "ws-prompt", Path::new("/tmp/ws-prompt"), &run.id, "ag-3", &t_custom, &plan, Path::new("/tmp/wt-custom"), None,
        ).await;

        assert!(b_default.delta_prompt.contains("## In-Task Subagent Parallel Assistance (Enabled by Default)"));
        assert!(b_default.delta_prompt.contains("up to `4` concurrent subagents"));
        assert!(b_default.delta_prompt.contains("/tmp/wt-default"));
        assert!(b_default.delta_prompt.contains("NEVER submit task handoffs"));

        assert!(!b_disabled.delta_prompt.contains("In-Task Subagent Parallel Assistance"));

        assert!(b_custom.delta_prompt.contains("up to `6` concurrent subagents"));
        assert!(b_custom.delta_prompt.contains("do NOT delegate file writes to subagents"));
        assert!(b_custom.delta_prompt.contains("Preferred Subagent Model: `flash`"));

        // Static prefix must stay 100% byte-identical regardless of subagent policy toggles!
        assert_eq!(b_default.effective_system_prefix, b_disabled.effective_system_prefix);
        assert_eq!(b_default.effective_system_prefix, b_custom.effective_system_prefix);
        assert_eq!(b_default.prefix_sha256, b_disabled.prefix_sha256);
        assert_eq!(b_default.prefix_sha256, b_custom.prefix_sha256);
    }

    #[tokio::test]
    async fn incremental_dialogue_notes_and_adjusted_task_notes_inject_into_delta_without_mutating_prefix() {
        let store = lokiro_store::Store::in_memory().await.unwrap();
        let (state, _rx) = AppState::new(store);
        let now = Utc::now();
        state.store.create_workspace(Workspace {
            id: "ws-prompt".into(),
            name: "Prompt WS".into(),
            root_path: "/tmp/ws-prompt".into(),
            description: None,
            default_isolation: IsolationMode::GitWorktree,
            default_run_mode: lokiro_core::RunMode::Default,
            default_execution_mode: lokiro_core::ExecutionMode::default(),
            antigravity_project_id: None,
            created_at: now,
            updated_at: now,
        }).await.unwrap();

        let t1 = state.store.create_task(make_prompt_task("t-inc-1", json!({}))).await.unwrap();
        let t2 = state.store.create_task(make_prompt_task("t-inc-2", json!({
            "original_description": "Original step 2",
            "dialogue_adjustments": [{
                "source_task_id": "t-inc-1",
                "source_task_title": "Task t-inc-1",
                "rationale": "Updated endpoint path to /execution-mode"
            }],
            "incremental_dialogue_notes": [{
                "id": "note-meta-1",
                "source_task_id": "t-inc-1",
                "source_task_title": "Task t-inc-1",
                "note": "Keep snake_case JSON across routes",
                "created_at": "2026-12-23T00:00:00Z"
            }]
        }))).await.unwrap();

        let all = vec![t1.clone(), t2.clone()];
        let ids: Vec<String> = all.iter().map(|t| t.id.clone()).collect();
        let plan = compile_workflow(&all, &[], &ids, &CompileOptions {
            entry_task_ids: ids.clone(),
            include_pinned_context: true,
        }).unwrap();
        let (run, _, _) = state.store.start_run("ws-prompt", plan.clone(), "human_director").await.unwrap();

        let b1 = build_live_task_prompt_parts(
            &state, "ws-prompt", Path::new("/tmp/ws-prompt"), &run.id, "ag-1", &t1, &plan, Path::new("/tmp/wt-1"), None,
        ).await;

        let prior_sess = SharedConversationSession {
            conversation_id: "conv-win-1".into(),
            provider: AgentProvider::Codex,
            transport: AgentTransport::CodexApi,
            model: Some("gpt-4.1".into()),
            turns: Vec::new(),
            frozen_system_prompt: Some(b1.effective_system_prefix.clone()),
            prefix_sha256: Some(b1.prefix_sha256.clone()),
            seen_doc_versions: b1.delivered_doc_versions.clone(),
            seen_message_ids: Vec::new(),
            seen_handoff_fingerprints: BTreeMap::new(),
            seen_supplement_count: 0,
            seen_task_ids: vec![t1.id.clone()],
            pending_incremental_notes: vec![IncrementalDialogueNote {
                id: "note-sess-1".into(),
                source_task_id: t1.id.clone(),
                source_task_title: t1.title.clone(),
                note: "Session-level invariant from step 1".into(),
                created_at: "2026-12-23T00:00:00Z".into(),
            }],
            delivered_incremental_note_ids: Vec::new(),
            window_task_sequence: vec![t1.id.clone()],
            clarification_rounds_by_task: BTreeMap::new(),
        };

        let b2 = build_live_task_prompt_parts(
            &state, "ws-prompt", Path::new("/tmp/ws-prompt"), &run.id, "ag-2", &t2, &plan, Path::new("/tmp/wt-2"), Some(&prior_sess),
        ).await;

        assert!(b2.delta_prompt.contains("## Incremental Context From Previous Turns"));
        assert!(b2.delta_prompt.contains("Session-level invariant from step 1"));
        assert!(b2.delta_prompt.contains("Keep snake_case JSON across routes"));
        assert!(b2.delta_prompt.contains("## Adjusted Task Content Notes"));
        assert!(b2.delta_prompt.contains("Updated endpoint path to /execution-mode"));
        assert!(b2.delivered_incremental_note_ids.contains(&"note-sess-1".to_string()));
        assert!(b2.delivered_incremental_note_ids.contains(&"note-meta-1".to_string()));

        // Static prefix remains byte-identical across turns!
        assert_eq!(b1.effective_system_prefix, b2.effective_system_prefix);
        assert_eq!(b1.prefix_sha256, b2.prefix_sha256);
    }
}
