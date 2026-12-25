use super::*;

/// Maximum token budget allocated to Layer 0 pinned Master Context docs + architecture map in static prefix.
pub const STATIC_PREFIX_PINNED_MAX_TOKENS: usize = 6_000;
/// Maximum token budget allocated to Layer 1 ancestor chain in static prefix.
pub const STATIC_PREFIX_ANCESTOR_MAX_TOKENS: usize = 2_048;

pub(super) struct CacheablePrefixBundle { pub(super) system_prefix: String, pub(super) prefix_sha256: String, pub(super) pinned_doc_versions: BTreeMap<String, i64> }

pub(super) struct LiveTaskPromptBundle {
    pub(super) effective_system_prefix: String, pub(super) prefix_sha256: String, pub(super) full_prompt: String, pub(super) delta_prompt: String, pub(super) fallback_full_prompt: String,
    pub(super) delivered_doc_versions: BTreeMap<String, i64>, pub(super) delivered_message_ids: Vec<String>, pub(super) delivered_handoff_fingerprints: BTreeMap<String, String>,
    pub(super) delivered_incremental_note_ids: Vec<String>, pub(super) total_supplement_count: usize,
}

pub(super) struct SharedGroupPromptBundle {
    pub(super) system_prefix: String, pub(super) dynamic_body: String, pub(super) prefix_sha256: String,
    pub(super) delivered_doc_versions: BTreeMap<String, i64>, pub(super) delivered_message_ids: Vec<String>, pub(super) delivered_handoff_fingerprints: BTreeMap<String, String>,
}

struct PromptWorkspaceData { docs: Vec<MasterContextDoc>, steps: Vec<lokiro_core::RunStep>, all_tasks: Vec<TaskNode>, all_edges: Vec<TaskEdge>, ws_name: Option<String> }

impl PromptWorkspaceData {
    async fn load(state: &AppState, workspace_id: &str, run_id: &str) -> Self {
        Self {
            docs: state.store.list_context_docs(workspace_id).await.unwrap_or_default(),
            steps: state.store.list_run_steps(run_id).await.unwrap_or_default(),
            all_tasks: state.store.list_tasks(workspace_id, None).await.unwrap_or_default(),
            all_edges: state.store.list_edges(workspace_id).await.unwrap_or_default(),
            ws_name: state.store.get_workspace(workspace_id).await.ok().map(|w| w.name),
        }
    }
}

fn collect_ancestor_chain(task: &TaskNode, all_tasks: &[TaskNode], all_edges: &[TaskEdge]) -> Vec<AncestorContextSlice> {
    let task_map: HashMap<&str, &TaskNode> = all_tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let (mut ancestors_rev, mut visited, mut curr) = (Vec::new(), BTreeSet::from([task.id.clone()]), task);
    loop {
        let next_pid = curr.parent_task_id.as_deref().filter(|pid| !visited.contains(*pid)).map(str::to_string).or_else(|| {
            let mut cands: Vec<&str> = all_edges.iter().filter(|e| e.to_task_id == curr.id && !visited.contains(&e.from_task_id)).map(|e| e.from_task_id.as_str()).collect();
            cands.sort_unstable();
            cands.first().map(|s| (*s).to_string())
        });
        let Some(pid) = next_pid else { break; };
        if !visited.insert(pid.clone()) { break; }
        let Some(&p) = task_map.get(pid.as_str()) else { break; };
        ancestors_rev.push(AncestorContextSlice {
            task_id: p.id.clone(), title: p.title.clone(), description: p.description.clone(),
            decomposition_summary: read_nonempty_json_str(&p.metadata, "decomposition_summary"),
            shared_conversation_id: read_nonempty_json_str(&p.metadata, "shared_conversation_id").or_else(|| read_nonempty_json_str(&p.metadata, "decomposition_conversation_id")),
        });
        curr = p;
    }
    ancestors_rev.reverse();
    ancestors_rev
}

fn collect_sibling_slices(parent_id: &str, exclude_task_id: Option<&str>, all_tasks: &[TaskNode], step_map: &HashMap<&str, &lokiro_core::RunStep>, fallback_handoffs: &HashMap<String, (Option<String>, Option<String>)>) -> Vec<SiblingTaskSlice> {
    let mut siblings: Vec<_> = all_tasks.iter()
        .filter(|t| t.status != TaskStatus::Cancelled && t.parent_task_id.as_deref() == Some(parent_id) && exclude_task_id.is_none_or(|ex| t.id != ex))
        .map(|t| SiblingTaskSlice {
            task_id: t.id.clone(), title: t.title.clone(), status: t.status, write_scope: t.write_scope.clone(),
            handoff_summary: step_map.get(t.id.as_str()).and_then(|s| s.handoff_summary.clone()).or_else(|| fallback_handoffs.get(&t.id).and_then(|f| f.0.clone())),
        }).collect();
    siblings.sort_by(|a, b| a.task_id.cmp(&b.task_id));
    siblings
}

fn has_pinned_architecture_doc(pinned_docs: &[&MasterContextDoc]) -> bool {
    pinned_docs.iter().any(|d| {
        let (slug, title) = (d.slug.to_ascii_lowercase(), d.title.to_ascii_lowercase());
        ["arch", "map", "index", "overview"].iter().any(|k| slug.contains(k)) || ["architecture", "hot-file", "codebase map"].iter().any(|k| title.contains(k))
    })
}

fn collect_human_supplements(meta: &Value) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(arr) = meta.get("human_supplements").and_then(Value::as_array) {
        for (idx, item) in arr.iter().enumerate() {
            if let Some(note) = read_nonempty_json_str(item, "note") {
                lines.push(format!("{}. [{}] {note}", idx + 1, item.get("decided_by").and_then(Value::as_str).unwrap_or("human_director")));
            }
        }
    }
    if lines.is_empty() && let Some(latest) = read_nonempty_json_str(meta, "latest_human_supplement") { lines.push(format!("1. [human_director] {latest}")); }
    lines
}

fn format_upstream_line_and_fp(uid: &str, title: &str, edge_kind: EdgeKind, handoff: Option<&str>, diff: Option<&str>) -> Option<(String, String)> {
    if handoff.is_none() && diff.is_none() { return None; }
    let fp = short_sha256(&format!("{}|{}", handoff.unwrap_or(""), diff.unwrap_or("")));
    let mut parts = Vec::new();
    if let Some(s) = handoff { parts.push(format!("Handoff: {}", truncate_text_bounded(s, MAX_HANDOFF_PROMPT_CHARS))); }
    if let Some(d) = diff { parts.push(format!("Diff: {}", truncate_text_bounded(d, MAX_HANDOFF_PROMPT_CHARS))); }
    Some((format!("- Task '{title}' (`{uid}`, {edge_kind:?}): {}", parts.join(" | ")), fp))
}

async fn collect_visible_channel_messages(state: &AppState, workspace_id: &str, run_id: &str, visible_ch_names: &HashSet<&str>, prior_msg_ids: Option<&HashSet<&str>>, delivered_ids: &mut Vec<String>) -> (Vec<String>, Vec<String>) {
    let (mut full_lines, mut delta_lines) = (Vec::new(), Vec::new());
    if let Ok(run_channels) = state.store.list_channels(workspace_id, Some(run_id)).await {
        for ch in run_channels.into_iter().filter(|ch| visible_ch_names.contains(ch.name.as_str())) {
            if let Ok(msgs) = state.store.list_discussion_messages(&ch.id, None, Some(10)).await {
                for m in msgs {
                    let line = format!("- [#{}] {}: {}", ch.name, m.sender_name, truncate_text_bounded(&m.content, MAX_CHANNEL_MSG_CHARS));
                    if full_lines.len() < 15 { full_lines.push(line.clone()); }
                    if !prior_msg_ids.is_some_and(|set| set.contains(m.id.as_str())) && delta_lines.len() < 15 {
                        delta_lines.push(line);
                        if !delivered_ids.iter().any(|id| id == &m.id) { delivered_ids.push(m.id); }
                    }
                }
            }
            if full_lines.len() >= 15 && delta_lines.len() >= 15 { break; }
        }
    }
    (full_lines, delta_lines)
}

fn format_scope_or(items: &[String], empty_label: &str) -> String { if items.is_empty() { empty_label.into() } else { items.join(", ") } }

fn render_docs_section<'a, I: Iterator<Item = &'a MasterContextDoc>>(docs: I, prefix: &str, suffix: &str, with_ver: bool, versions_out: Option<&mut BTreeMap<String, i64>>) -> String {
    let mut ver_out = versions_out;
    let rendered: Vec<String> = docs.map(|d| {
        if let Some(ref mut vmap) = ver_out { vmap.insert(d.id.clone(), d.version); }
        if with_ver { format!("### {} ({}, v{})\n{}", d.title, d.slug, d.version, d.content) } else { format!("### {} ({})\n{}", d.title, d.slug, d.content) }
    }).collect();
    if rendered.is_empty() { String::new() } else { format!("{prefix}{}{suffix}", rendered.join("\n\n")) }
}

/// Builds the strictly static, byte-stable KV-cache prefix shared across sibling tasks and DAG stages.
pub fn build_cacheable_context_prefix(workspace_id: &str, port: u16, workspace_root: Option<&Path>, docs: &[MasterContextDoc], anchor_task: &TaskNode, all_tasks: &[TaskNode], all_edges: &[TaskEdge]) -> String {
    build_static_context_prefix(workspace_id, None, port, workspace_root, docs, anchor_task, all_tasks, all_edges, None).system_prefix
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_static_context_prefix(
    workspace_id: &str, workspace_name: Option<&str>, port: u16, workspace_root: Option<&Path>, docs: &[MasterContextDoc],
    anchor_task: &TaskNode, all_tasks: &[TaskNode], all_edges: &[TaskEdge], include_siblings_for_parent: Option<&str>,
) -> CacheablePrefixBundle {
    // Layer 0 (Workspace Immutable Prefix): pinned Master Context docs ONLY.
    let mut pinned_docs: Vec<&MasterContextDoc> = docs.iter().filter(|d| d.pinned).collect();
    pinned_docs.sort_by(|a, b| a.slug.cmp(&b.slug).then_with(|| a.id.cmp(&b.id)));
    let pinned_doc_versions: BTreeMap<String, i64> = pinned_docs.iter().map(|d| (d.id.clone(), d.version)).collect();
    let arch_map_opt = if !has_pinned_architecture_doc(&pinned_docs) && let Some(root) = workspace_root {
        let map = build_or_get_workspace_arch_map(root);
        (!map.is_empty()).then_some(map)
    } else { None };

    let mut pinned_rem = STATIC_PREFIX_PINNED_MAX_TOKENS.saturating_sub(arch_map_opt.as_deref().map(estimate_tokens).unwrap_or(0));
    let mut master_blocks = Vec::new();
    for (idx, d) in pinned_docs.iter().enumerate() {
        if pinned_rem == 0 { break; }
        let block = format!("### {} ({})\n{}", d.title, d.slug, d.content);
        let (tok, rem) = (estimate_tokens(&block), pinned_docs.len() - idx);
        let cap = if rem > 1 && tok > pinned_rem { (pinned_rem / rem).max(256.min(pinned_rem)) } else { pinned_rem };
        if tok <= cap { pinned_rem = pinned_rem.saturating_sub(tok); master_blocks.push(block); }
        else { let trimmed = truncate_to_token_budget(&block, cap); let used = estimate_tokens(&trimmed); if used > 0 { pinned_rem = pinned_rem.saturating_sub(used); master_blocks.push(trimmed); } }
    }
    if let Some(arch_map) = arch_map_opt { master_blocks.push(arch_map); }

    let ctx_section = if master_blocks.is_empty() { "(No pinned context docs)".into() } else { master_blocks.join("\n\n") };
    let resolved_root_str = workspace_root.map(|r| crate::workspace_path::resolve_local_workspace_root_path(&r.to_string_lossy())).filter(|s| !s.is_empty());
    let ws_name_clean = clean_non_empty_str(workspace_name).or_else(|| resolved_root_str.as_deref().map(crate::workspace_path::default_workspace_name_from_path));
    let workspace_identity_line = match (ws_name_clean.as_deref(), resolved_root_str.as_deref()) {
        (Some(name), Some(root)) => format!("Workspace Name: `{name}` | Workspace Root Path: `{root}`\n"),
        (Some(name), None) => format!("Workspace Name: `{name}`\n"),
        (None, Some(root)) => format!("Workspace Root Path: `{root}`\n"),
        (None, None) => String::new(),
    };
    let layer0 = format!("Lokiro Workspace `{workspace_id}` | MCP Server URL: `http://127.0.0.1:{port}/mcp`\n{workspace_identity_line}Workflow Execution Order: Unified Bottom-Up (Leaf cases implemented & human-verified first, then parent roll-up)\n\n## Master Context\n{ctx_section}");

    // Layer 1: Inherited Ancestor & Parent Context (bounded, sanitized decomposition summaries).
    let (mut ancestor_lines, mut seen_summaries) = (Vec::new(), HashSet::new());
    for anc in collect_ancestor_chain(anchor_task, all_tasks, all_edges) {
        let mut line = format!("- `{}` **{}**: {}", anc.task_id, anc.title, truncate_to_token_budget(&anc.description, 256));
        if let Some(ref raw_sum) = anc.decomposition_summary {
            let clean = sanitize_context_summary(raw_sum, 256);
            if !clean.is_empty() { seen_summaries.insert(clean.clone()); line.push_str(&format!("\n  - Decomposition Understanding: {clean}")); }
        }
        ancestor_lines.push(line);
    }
    if let Some(raw_self) = read_nonempty_json_str(&anchor_task.metadata, "decomposition_summary") {
        let clean_self = sanitize_context_summary(&raw_self, 256);
        if !clean_self.is_empty() && !seen_summaries.contains(&clean_self) { ancestor_lines.push(format!("- Inherited Parent Understanding: {clean_self}")); }
    }
    let ancestor_section = if ancestor_lines.is_empty() { String::new() } else { format!("\n\n## Inherited Ancestor & Parent Context\n{}", truncate_to_token_budget(&ancestor_lines.join("\n"), STATIC_PREFIX_ANCESTOR_MAX_TOKENS)) };

    // Layer 2: Static Shared Sibling Plan (task IDs, titles, write scopes ONLY).
    let sibling_section = if let Some(pid) = include_siblings_for_parent {
        let mut sibs: Vec<&TaskNode> = all_tasks.iter().filter(|t| t.status != TaskStatus::Cancelled && t.parent_task_id.as_deref() == Some(pid)).collect();
        sibs.sort_by(|a, b| a.id.cmp(&b.id));
        if sibs.is_empty() { String::new() } else {
            format!("\n\n## Shared Sibling Plan (Parent `{pid}`)\n{}", sibs.iter().map(|s| format!("- `{}` **{}** (scope: {})", s.id, s.title, format_scope_or(&s.write_scope, "unrestricted"))).collect::<Vec<_>>().join("\n"))
        }
    } else { String::new() };

    let system_prefix = format!("{layer0}{ancestor_section}{sibling_section}");
    let prefix_sha256 = short_sha256(&system_prefix);
    CacheablePrefixBundle { system_prefix, prefix_sha256, pinned_doc_versions }
}

/// Renders the per-task Subagent Parallel Assistance protocol section when enabled (always dynamic Layer 3).
pub(super) fn render_subagent_parallel_guidance(policy: &SubagentAssistPolicy, task: &TaskNode, working_dir: &Path) -> String {
    if !policy.enabled { return String::new(); }
    let write_scope = format_scope_or(&task.write_scope, "unrestricted (within working directory)");
    let delegation_activities = if policy.allow_write_delegation {
        "read-only exploration, disjoint-file implementation edits, parallel tests, and code review"
    } else { "read-only exploration, analysis, parallel tests, and code review only (do NOT delegate file writes to subagents)" };
    let preferred_model_line = policy.preferred_model.as_deref().map(|m| format!("\n- Preferred Subagent Model: `{m}`")).unwrap_or_default();
    format!(
        "\n\n## In-Task Subagent Parallel Assistance (Enabled by Default)\n\
         - Max Parallel Subagents: up to `{max}` concurrent subagents (`allow_write_delegation = {allow_write}`){preferred_model_line}\n\
         - Actively use your runtime's native subagent capabilities (e.g., `invoke_subagent` in Antigravity or multi-agent threads in Codex) to parallelize {delegation_activities}.\n\
         - Every subagent MUST operate strictly inside `{workdir}` (your isolated Git worktree) and stay within Write Scope (`{write_scope}`). When delegating write edits to multiple subagents, assign strictly disjoint file ownership per subagent so no two subagents edit the same file concurrently.\n\
         - Only this primary task agent may perform final integration verification, call `context_propose_patch`, and submit `task_submit_handoff` — subagents must NEVER submit task handoffs or directly mutate Master Context.",
        max = policy.max_parallel_subagents, allow_write = policy.allow_write_delegation, workdir = working_dir.display(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn build_live_task_prompt_parts(
    state: &AppState, workspace_id: &str, workspace_root: &Path, run_id: &str, agent_id: &str, task: &TaskNode, compiled_plan: &CompiledPlan, working_dir: &Path, prior_session: Option<&SharedConversationSession>,
) -> LiveTaskPromptBundle {
    let data = PromptWorkspaceData::load(state, workspace_id, run_id).await;
    let title_map: HashMap<&str, &str> = data.all_tasks.iter().map(|t| (t.id.as_str(), t.title.as_str())).collect();
    let edge_kind_map: HashMap<(&str, &str), EdgeKind> = data.all_edges.iter().map(|e| ((e.from_task_id.as_str(), e.to_task_id.as_str()), e.kind)).collect();
    let step_map: HashMap<&str, &lokiro_core::RunStep> = data.steps.iter().map(|s| (s.task_id.as_str(), s)).collect();

    let upstream_ids: Vec<String> = compiled_plan.context_plan.iter().find(|e| e.task_id == task.id).map(|e| e.upstream_handoff_task_ids.clone()).unwrap_or_default();
    let child_tasks: Vec<&TaskNode> = data.all_tasks.iter().filter(|t| t.parent_task_id.as_deref() == Some(task.id.as_str()) && t.status != TaskStatus::Cancelled).collect();
    let (is_parent_rollup, child_id_set): (bool, HashSet<&str>) = (!child_tasks.is_empty(), child_tasks.iter().map(|c| c.id.as_str()).collect());

    let mut handoff_lookup_ids = upstream_ids.clone();
    if let Some(ref pid) = task.parent_task_id {
        for t in &data.all_tasks { if t.parent_task_id.as_deref() == Some(pid.as_str()) && !handoff_lookup_ids.contains(&t.id) { handoff_lookup_ids.push(t.id.clone()); } }
    }
    for child in &child_tasks { if !handoff_lookup_ids.contains(&child.id) { handoff_lookup_ids.push(child.id.clone()); } }
    let fallback_handoffs = state.store.latest_task_handoffs(workspace_id, &handoff_lookup_ids).await.unwrap_or_default();

    let upstream_handoffs: Vec<_> = upstream_ids.iter().filter(|uid| !(is_parent_rollup && child_id_set.contains(uid.as_str()))).filter_map(|uid| {
        let (step, fb) = (step_map.get(uid.as_str()).copied(), fallback_handoffs.get(uid));
        let handoff_summary = step.and_then(|s| s.handoff_summary.clone()).or_else(|| fb.and_then(|f| f.0.clone()));
        let diff_summary = step.and_then(|s| s.diff_summary.clone()).or_else(|| fb.and_then(|f| f.1.clone()));
        if handoff_summary.is_none() && diff_summary.is_none() && step.is_none() { return None; }
        let edge_kind = edge_kind_map.get(&(task.id.as_str(), uid.as_str())).copied().unwrap_or(EdgeKind::HardDependency);
        Some(UpstreamHandoffSlice { task_id: uid.clone(), task_title: title_map.get(uid.as_str()).copied().unwrap_or(uid.as_str()).into(), edge_kind, diff_summary, handoff_summary })
    }).collect();

    let visible_channels = allowed_channels(compiled_plan, &task.id);
    let visible_ch_set: HashSet<&str> = visible_channels.iter().map(String::as_str).collect();
    let visible_channels_spec: Vec<_> = compiled_plan.channels.iter().filter(|ch| visible_ch_set.contains(ch.name.as_str())).cloned().collect();
    let packet = build_context_packet(task, Some(run_id), &data.docs, upstream_handoffs, Vec::new(), visible_channels_spec, None);

    let prefix_bundle = build_static_context_prefix(workspace_id, data.ws_name.as_deref(), state.http_port, Some(workspace_root), &data.docs, task, &data.all_tasks, &data.all_edges, task.parent_task_id.as_deref());
    let (effective_system_prefix, effective_prefix_sha256) = match prior_session.and_then(|s| s.frozen_system_prompt.as_ref().map(|p| (p, s.prefix_sha256.as_ref()))) {
        Some((frozen, sha)) => (frozen.clone(), sha.cloned().unwrap_or_else(|| short_sha256(frozen))),
        None => (prefix_bundle.system_prefix.clone(), prefix_bundle.prefix_sha256.clone()),
    };

    let mut delivered_doc_versions = prior_session.map(|s| s.seen_doc_versions.clone()).unwrap_or_default();
    if prior_session.and_then(|s| s.frozen_system_prompt.as_ref()).is_none() { delivered_doc_versions.extend(prefix_bundle.pinned_doc_versions.iter().map(|(k, v)| (k.clone(), *v))); }
    let updated_pinned_section = if let Some(prior) = prior_session && prior.frozen_system_prompt.is_some() {
        render_docs_section(packet.pinned_docs.iter().filter(|d| prior.seen_doc_versions.get(&d.id).copied() != Some(d.version)), "\n\n## Updated Master Context Docs\n", "", true, Some(&mut delivered_doc_versions))
    } else { String::new() };
    let scoped_docs_delta_section = render_docs_section(packet.scoped_docs.iter().filter(|d| prior_session.is_none_or(|p| p.seen_doc_versions.get(&d.id).copied() != Some(d.version))), "\n\n## Scoped Context Docs\n", "", false, Some(&mut delivered_doc_versions));
    let scoped_docs_full_section = render_docs_section(packet.scoped_docs.iter(), "\n\n## Scoped Context Docs\n", "", false, None);

    let mut delivered_handoff_fingerprints = prior_session.map(|s| s.seen_handoff_fingerprints.clone()).unwrap_or_default();
    let (mut up_delta, mut up_full, mut seen_up) = (Vec::new(), Vec::new(), HashSet::new());
    for u in &packet.upstream_handoffs {
        if let Some((line, fp)) = format_upstream_line_and_fp(&u.task_id, &u.task_title, u.edge_kind, u.handoff_summary.as_deref(), u.diff_summary.as_deref()) {
            seen_up.insert(u.task_id.clone());
            up_full.push(line.clone());
            if prior_session.is_none_or(|p| p.seen_handoff_fingerprints.get(&u.task_id).map(String::as_str) != Some(fp.as_str())) { delivered_handoff_fingerprints.insert(u.task_id.clone(), fp); up_delta.push(line); }
        }
    }
    let (mut sib_delta, mut sib_full) = (Vec::new(), Vec::new());
    if let Some(ref pid) = task.parent_task_id {
        for sib in collect_sibling_slices(pid, Some(&task.id), &data.all_tasks, &step_map, &fallback_handoffs) {
            if seen_up.contains(&sib.task_id) { continue; }
            if let Some(ref h_raw) = sib.handoff_summary && !h_raw.trim().is_empty() {
                let (fp, line) = (short_sha256(h_raw), format!("- Sibling '{}' (`{}`): {}", sib.title, sib.task_id, truncate_text_bounded(h_raw, MAX_HANDOFF_PROMPT_CHARS)));
                sib_full.push(line.clone());
                if prior_session.is_none_or(|p| p.seen_handoff_fingerprints.get(&sib.task_id).map(String::as_str) != Some(fp.as_str())) { delivered_handoff_fingerprints.insert(sib.task_id, fp); sib_delta.push(line); }
            }
        }
    }
    let fmt_handoffs = |up: &[String], sib: &[String]| format!("{}{}", if up.is_empty() { String::new() } else { format!("\n## Upstream Handoffs\n{}", up.join("\n")) }, if sib.is_empty() { String::new() } else { format!("\n\n## Completed Sibling Handoffs\n{}", sib.join("\n")) });
    let (handoff_delta_section, handoff_full_section) = (fmt_handoffs(&up_delta, &sib_delta), fmt_handoffs(&up_full, &sib_full));

    let mut delivered_message_ids = prior_session.map(|s| s.seen_message_ids.clone()).unwrap_or_default();
    let prior_msg_id_set: HashSet<&str> = prior_session.map(|s| s.seen_message_ids.iter().map(String::as_str).collect()).unwrap_or_default();
    let (full_msgs, delta_msgs) = collect_visible_channel_messages(state, workspace_id, run_id, &visible_ch_set, Some(&prior_msg_id_set), &mut delivered_message_ids).await;
    let fmt_msgs = |lines: &[String]| if lines.is_empty() { String::new() } else { format!("\n\n## Recent Visible Channel Messages\n{}", lines.join("\n")) };
    let (recent_messages_full_section, recent_messages_delta_section) = (fmt_msgs(&full_msgs), fmt_msgs(&delta_msgs));

    let confirm_note = if compiled_plan.human_confirm_task_ids.iter().any(|id| id == &task.id) {
        "\n   - **Human Acceptance Gate**: This is a leaf / reviewed case. Submitting handoff places it in `in_review` until the Human Director confirms completion before parent tasks unlock."
    } else { "" };
    let supplement_lines = collect_human_supplements(&task.metadata);
    let total_supplement_count = supplement_lines.len();
    let build_revision_section = |lines: &[String], include_prior_handoff: bool| -> String {
        if lines.is_empty() { return String::new(); }
        let prior_h = if include_prior_handoff { step_map.get(task.id.as_str()).and_then(|s| s.handoff_summary.as_deref()).map(str::trim).filter(|s| !s.is_empty()).map(|h| format!("Previous Handoff Summary: {h}\n")).unwrap_or_default() } else { String::new() };
        format!("\n\n## Human Director Revision Feedback (Must Address)\n{prior_h}Feedback History:\n{}\nIMPORTANT: Continue from the current working directory state, address every item in the Human Director's feedback above, verify your changes, and submit an updated handoff via `task_submit_handoff`.", lines.join("\n"))
    };
    let full_revision_section = build_revision_section(&supplement_lines, true);

    let parent_rollup_section = if is_parent_rollup {
        let child_lines: Vec<String> = child_tasks.iter().map(|c| {
            let (step, fb) = (step_map.get(c.id.as_str()).copied(), fallback_handoffs.get(&c.id));
            let mut details = vec![format!("status: {:?}", c.status), format!("scope: {}", format_scope_or(&c.write_scope, "unrestricted"))];
            if let Some(h) = step.and_then(|s| s.handoff_summary.as_deref()).or_else(|| fb.and_then(|f| f.0.as_deref())).map(str::trim).filter(|s| !s.is_empty()) {
                let clean = sanitize_context_summary(h, MAX_HANDOFF_PROMPT_CHARS);
                if !clean.is_empty() { details.push(format!("handoff: {}", truncate_text_bounded(&clean, MAX_HANDOFF_PROMPT_CHARS))); }
            }
            if let Some(d) = step.and_then(|s| s.diff_summary.as_deref()).or_else(|| fb.and_then(|f| f.1.as_deref())).map(str::trim).filter(|s| !s.is_empty()) {
                details.push(format!("diff: {}", truncate_text_bounded(d, MAX_HANDOFF_PROMPT_CHARS)));
            }
            format!("- `{}` **{}** ({})", c.id, c.title, details.join(" | "))
        }).collect();
        let conflict_lines: Vec<String> = state.store.list_worktree_merge_conflicts(workspace_id, Some(run_id)).await.unwrap_or_default().into_iter()
            .filter(|c| child_id_set.contains(c.incoming_task_id.as_str()) || c.counterparty_task_id.as_deref().is_some_and(|cid| child_id_set.contains(cid)))
            .map(|c| {
                let mut p = vec![format!("status: {:?}", c.status), format!("incoming: `{}`", c.incoming_task_id)];
                if let Some(ref cp) = c.counterparty_task_id { p.push(format!("counterparty: `{cp}`")); }
                if !c.conflicted_files.is_empty() { p.push(format!("files: [{}]", c.conflicted_files.join(", "))); }
                if let Some(ref sha) = c.resolved_merge_sha { p.push(format!("merge_sha: `{sha}`")); }
                if let Some(ref s) = c.resolution_summary { p.push(format!("resolution: {}", truncate_text_bounded(s, MAX_CHANNEL_MSG_CHARS))); }
                if let Some(ref e) = c.last_error { p.push(format!("last_error: {}", truncate_text_bounded(e, MAX_CHANNEL_MSG_CHARS))); }
                format!("- Conflict `{}` ({})", c.id, p.join(" | "))
            }).collect();
        let conflicts_block = if conflict_lines.is_empty() { String::new() } else { format!("\n### Child Worktree Merge Conflicts\n{}", conflict_lines.join("\n")) };
        format!("\n\n## Parent Roll-Up & Conflict Integration Context\nAll child subtasks below have completed and been merged into the base branch for this roll-up pass:\n{}{conflicts_block}", child_lines.join("\n"))
    } else { String::new() };

    let instructions_section = if is_parent_rollup {
        format!("## Instructions\n1. This is a **Parent Roll-Up & Conflict Integration** step. Verify that all child changes integrate cleanly and directly resolve any remaining cross-child merge, conflict, compile, or test issues inside `{wd}` in a single autonomous pass (respecting your Write Scope).\n2. **DO NOT pause to ask the user questions, request confirmation, or wait for follow-up in chat.** Complete verification and any needed conflict fixes autonomously in this turn.\n3. **ALWAYS call `task_submit_handoff(workspace_id=\"{workspace_id}\", run_id=\"{run_id}\", task_id=\"{tid}\", agent_id=\"{agent_id}\", handoff_summary=...)`** before finishing — even when all child changes already integrated cleanly and zero additional code edits are required.{confirm_note}\n4. Summarize integration verification, any conflict fixes applied, and test results in your final response.", wd = working_dir.display(), tid = task.id)
    } else {
        format!("## Instructions\n1. Complete this task within `{wd}` respecting your Write Scope.\n2. If the `lokiro` MCP tools are available in this session, you may use `peer_discover`, `discussion_read`/`discussion_post`, `context_propose_patch`, and call `task_submit_handoff(workspace_id=\"{workspace_id}\", run_id=\"{run_id}\", task_id=\"{tid}\", agent_id=\"{agent_id}\", handoff_summary=...)` when finished.{confirm_note}\n3. Summarize concrete changes and test results in your final response.", wd = working_dir.display(), tid = task.id)
    };

    let resume_ckpt = build_resume_checkpoint_section(state, workspace_id, workspace_root, run_id, task, working_dir, step_map.get(task.id.as_str()).copied()).await;

    // Collect undelivered incremental context notes from prior turns in the shared window + task metadata.
    let mut delivered_incremental_note_ids = prior_session.map(|s| s.delivered_incremental_note_ids.clone()).unwrap_or_default();
    let prior_delivered_note_set: HashSet<&str> = prior_session.map(|s| s.delivered_incremental_note_ids.iter().map(String::as_str).collect()).unwrap_or_default();
    let (mut incremental_note_lines, mut seen_note_texts) = (Vec::new(), HashSet::new());

    if let Some(prior) = prior_session {
        for note in &prior.pending_incremental_notes {
            if prior_delivered_note_set.contains(note.id.as_str()) { continue; }
            let text_clean = note.note.trim();
            if text_clean.is_empty() { continue; }
            if seen_note_texts.insert(text_clean.to_ascii_lowercase()) {
                incremental_note_lines.push(format!("- [From '{}' (`{}`)]: {}", note.source_task_title, short_id(&note.source_task_id), truncate_text_bounded(text_clean, MAX_CHANNEL_MSG_CHARS)));
            }
            if !delivered_incremental_note_ids.iter().any(|id| id == &note.id) { delivered_incremental_note_ids.push(note.id.clone()); }
        }
    }
    if let Some(arr) = task.metadata.get("incremental_dialogue_notes").and_then(Value::as_array) {
        for item in arr {
            let (note_id_opt, source_label, text_opt) = match item {
                Value::String(s) => (None, "previous turn".to_string(), Some(s.as_str())),
                Value::Object(obj) => (
                    obj.get("id").and_then(Value::as_str).map(ToString::to_string),
                    obj.get("source_task_title").or_else(|| obj.get("source_task_id")).and_then(Value::as_str).unwrap_or("previous turn").to_string(),
                    obj.get("note").or_else(|| obj.get("content")).and_then(Value::as_str),
                ),
                _ => (None, String::new(), None),
            };
            if let Some(ref nid) = note_id_opt && prior_delivered_note_set.contains(nid.as_str()) { continue; }
            if let Some(text_raw) = text_opt.map(str::trim).filter(|s| !s.is_empty()) {
                if seen_note_texts.insert(text_raw.to_ascii_lowercase()) {
                    incremental_note_lines.push(format!("- [From '{source_label}']: {}", truncate_text_bounded(text_raw, MAX_CHANNEL_MSG_CHARS)));
                }
                if let Some(nid) = note_id_opt && !delivered_incremental_note_ids.iter().any(|id| id == &nid) { delivered_incremental_note_ids.push(nid); }
            }
        }
    }
    let incremental_context_section = if incremental_note_lines.is_empty() { String::new() } else {
        format!("\n\n## Incremental Context From Previous Turns\n{}", incremental_note_lines.into_iter().take(12).collect::<Vec<_>>().join("\n"))
    };

    let adjusted_task_lines: Vec<String> = task.metadata.get("dialogue_adjustments").and_then(Value::as_array).into_iter().flatten().filter_map(|item| {
        let src = item.get("source_task_title").or_else(|| item.get("source_task_id")).and_then(Value::as_str).unwrap_or("previous turn");
        let r = item.get("rationale").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())?;
        Some(format!("- [From '{src}']: {}", truncate_text_bounded(r, MAX_CHANNEL_MSG_CHARS)))
    }).take(8).collect();
    let adjusted_task_notes_section = if adjusted_task_lines.is_empty() { String::new() } else {
        format!("\n\n## Adjusted Task Content Notes\nThis task description was updated based on earlier findings in the shared conversation window (original description preserved in metadata):\n{}", adjusted_task_lines.join("\n"))
    };

    let hints_raw = build_scoped_file_hints(if working_dir.is_dir() { working_dir } else { workspace_root }, &task.write_scope, &task.read_scope, SCOPED_FILE_HINTS_MAX_TOKENS);
    let scoped_file_hints = if hints_raw.is_empty() { String::new() } else { format!("\n\n{hints_raw}") };
    let subagent_guidance = render_subagent_parallel_guidance(&SubagentAssistPolicy::from_task_metadata(&task.metadata), task, working_dir);
    let (write_scope, peers, chans) = (format_scope_or(&task.write_scope, "unrestricted"), format_scope_or(&allowed_peers(compiled_plan, &task.id), "none"), format_scope_or(&visible_channels, "none"));

    let render_body = |upd: &str, scoped: &str, handoffs: &str, msgs: &str| format!(
        "You are executing Lokiro workflow task `{tid}` (Run `{run_id}`, Agent `{agent_id}`, Workspace `{workspace_id}`).\nWorking directory: `{wd}`\n\n## Task\nTitle: {title}\nDescription: {desc}\nWrite Scope: {write_scope}\nVisible Peers: {peers}\nVisible Channels: {chans}{scoped_file_hints}{upd}{scoped}\n{handoffs}{parent_rollup_section}{msgs}{resume_ckpt}{incremental_context_section}{adjusted_task_notes_section}{full_revision_section}{subagent_guidance}\n\n{instructions_section}",
        tid = task.id, wd = working_dir.display(), title = task.title, desc = task.description,
    );
    let full_delta_prompt = render_body("", &scoped_docs_full_section, &handoff_full_section, &recent_messages_full_section);
    let delta_prompt = if prior_session.is_some_and(|s| s.seen_task_ids.iter().any(|id| id == &task.id)) && !supplement_lines.is_empty() {
        let seen = prior_session.map_or(0, |s| s.seen_supplement_count);
        let new_sup = if seen < supplement_lines.len() { &supplement_lines[seen..] } else { &supplement_lines[supplement_lines.len() - 1..] };
        let compact_rev = build_revision_section(new_sup, false);
        format!("Continue Lokiro workflow task `{tid}` (Run `{run_id}`, Agent `{agent_id}`, Workspace `{workspace_id}`).\nWorking directory: `{wd}`{updated_pinned_section}{scoped_docs_delta_section}{handoff_delta_section}{recent_messages_delta_section}{resume_ckpt}{incremental_context_section}{adjusted_task_notes_section}{compact_rev}\n\n## Instructions\n1. Update your changes inside `{wd}` addressing the feedback above and verify them.\n2. Call `task_submit_handoff(workspace_id=\"{workspace_id}\", run_id=\"{run_id}\", task_id=\"{tid}\", agent_id=\"{agent_id}\", handoff_summary=...)` when finished.{confirm_note}", tid = task.id, wd = working_dir.display())
    } else if prior_session.is_some() {
        render_body(&updated_pinned_section, &scoped_docs_delta_section, &handoff_delta_section, &recent_messages_delta_section)
    } else { full_delta_prompt.clone() };

    let full_prompt = format!("{effective_system_prefix}\n\n{delta_prompt}");
    let fallback_full_prompt = format!("{}\n\n{}", prefix_bundle.system_prefix, full_delta_prompt);
    LiveTaskPromptBundle {
        effective_system_prefix, prefix_sha256: effective_prefix_sha256, full_prompt, delta_prompt, fallback_full_prompt,
        delivered_doc_versions, delivered_message_ids, delivered_handoff_fingerprints, delivered_incremental_note_ids, total_supplement_count,
    }
}

async fn build_resume_checkpoint_section(state: &AppState, workspace_id: &str, workspace_root: &Path, run_id: &str, task: &TaskNode, working_dir: &Path, current_step: Option<&lokiro_core::RunStep>) -> String {
    let mut bullets = Vec::new();
    if working_dir != workspace_root && working_dir.join(".git").exists() {
        let target_branch = current_git_branch(workspace_root).await.unwrap_or_else(|| "main".into());
        if let Ok(rs) = state.worktree_mgr.describe_resume_state(working_dir, &target_branch).await {
            if !rs.recent_commit_subjects.is_empty() {
                bullets.push(format!("- Prior checkpoint commits ahead of `{target_branch}` ({}): {}", rs.commits_ahead.max(rs.recent_commit_subjects.len() as u64), rs.recent_commit_subjects.iter().take(5).cloned().collect::<Vec<_>>().join("; ")));
            }
            let stat = rs.diff_stat.trim();
            if !stat.is_empty() { bullets.push(format!("- Existing worktree diff vs `{target_branch}`:\n```text\n{}\n```", truncate_text_bounded(stat, 800))); }
            if rs.has_uncommitted_changes && !rs.changed_files.is_empty() { bullets.push(format!("- Uncommitted/changed files in working directory: {}", rs.changed_files.join(", "))); }
            else if !rs.changed_files.is_empty() && stat.is_empty() { bullets.push(format!("- Changed files vs `{target_branch}`: {}", rs.changed_files.join(", "))); }
        }
    }
    if let Some(err) = current_step.and_then(|s| s.error_message.as_deref()).map(str::trim).filter(|s| !s.is_empty()) { bullets.push(format!("- Prior step interruption/error: {}", truncate_text_bounded(err, 400))); }
    if let Ok(events) = state.store.list_latest_timeline(workspace_id, None, Some(0), None, Some(120)).await {
        let (mut prior_progress, mut prior_error) = (Vec::new(), None);
        for ev in events.iter().filter(|e| e.task_id.as_deref() == Some(task.id.as_str())) {
            match ev.event_type.as_str() {
                "task.progress" if ev.run_id.as_deref() != Some(run_id) => {
                    if let Some(msg) = read_nonempty_json_str(&ev.payload, "message") && !matches!(msg.as_str(), "Worker started execution" | "Shared worker started execution" | "Parent rollup optimization started") { prior_progress.push(truncate_text_bounded(&msg, 200)); }
                }
                "task.failed" | "run.step_recovered" | "run.step_stalled" => {
                    if let Some(err) = read_nonempty_json_str(&ev.payload, "error").or_else(|| read_nonempty_json_str(&ev.payload, "reason")) { prior_error = Some(truncate_text_bounded(&err, 300)); }
                }
                _ => {}
            }
        }
        if let Some(err) = prior_error && !bullets.iter().any(|b| b.contains(&err)) { bullets.push(format!("- Prior attempt diagnostic: {err}")); }
        if !prior_progress.is_empty() { bullets.push(format!("- Recent progress from prior attempt: {}", prior_progress[prior_progress.len().saturating_sub(3)..].join(" -> "))); }
    }
    if bullets.is_empty() { return String::new(); }
    format!("\n\n## Resume Checkpoint (Prior Interrupted Attempt)\nThis task is resuming from an interrupted or stalled previous attempt.\n{}\nIMPORTANT: Inspect existing files and git history inside `{}` first, and continue from this checkpoint without redoing already-completed work.", truncate_text_bounded(&bullets.join("\n"), 1_800), working_dir.display())
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn build_shared_group_prompt(
    state: &AppState, workspace_id: &str, workspace_root: &Path, run_id: &str, parent_task_id: &str, parent_title: &str, compiled_plan: &CompiledPlan, entries: &[(&TaskNode, &str, &Path)],
) -> SharedGroupPromptBundle {
    let data = PromptWorkspaceData::load(state, workspace_id, run_id).await;
    let title_map: HashMap<&str, &str> = data.all_tasks.iter().map(|t| (t.id.as_str(), t.title.as_str())).collect();
    let edge_kind_map: HashMap<(&str, &str), EdgeKind> = data.all_edges.iter().map(|e| ((e.from_task_id.as_str(), e.to_task_id.as_str()), e.kind)).collect();
    let step_map: HashMap<&str, &lokiro_core::RunStep> = data.steps.iter().map(|s| (s.task_id.as_str(), s)).collect();

    let (mut upstream_ref_counts, mut all_lookup_ids) = (HashMap::new(), Vec::new());
    for (task, _, _) in entries {
        if let Some(entry) = compiled_plan.context_plan.iter().find(|e| e.task_id == task.id) {
            for uid in &entry.upstream_handoff_task_ids {
                *upstream_ref_counts.entry(uid.clone()).or_insert(0usize) += 1;
                if !all_lookup_ids.contains(uid) { all_lookup_ids.push(uid.clone()); }
            }
        }
    }
    for t in &data.all_tasks { if t.parent_task_id.as_deref() == Some(parent_task_id) && !all_lookup_ids.contains(&t.id) { all_lookup_ids.push(t.id.clone()); } }
    let fallback_handoffs = state.store.latest_task_handoffs(workspace_id, &all_lookup_ids).await.unwrap_or_default();

    let anchor = data.all_tasks.iter().find(|t| t.id == parent_task_id).unwrap_or(entries[0].0);
    let prefix_bundle = build_static_context_prefix(workspace_id, data.ws_name.as_deref(), state.http_port, Some(workspace_root), &data.docs, anchor, &data.all_tasks, &data.all_edges, Some(parent_task_id));
    let mut delivered_doc_versions = prefix_bundle.pinned_doc_versions;

    let mut scoped_by_id: BTreeMap<String, MasterContextDoc> = BTreeMap::new();
    for task in std::iter::once(anchor).chain(entries.iter().map(|(t, _, _)| *t)) {
        for d in build_context_packet(task, Some(run_id), &data.docs, Vec::new(), Vec::new(), Vec::new(), None).scoped_docs { scoped_by_id.entry(d.id.clone()).or_insert(d); }
    }
    let mut scoped_list: Vec<MasterContextDoc> = scoped_by_id.into_values().collect();
    scoped_list.sort_by(|a, b| a.slug.cmp(&b.slug).then_with(|| a.id.cmp(&b.id)));
    let scoped_docs_section = render_docs_section(scoped_list.iter(), "## Scoped Context Docs\n", "\n\n", false, Some(&mut delivered_doc_versions));

    let mut delivered_handoff_fingerprints = BTreeMap::new();
    let format_up = |uid: &str, edge_kind: EdgeKind, fp_out: &mut BTreeMap<String, String>| -> Option<String> {
        let (step, fb) = (step_map.get(uid).copied(), fallback_handoffs.get(uid));
        let (line, fp) = format_upstream_line_and_fp(uid, title_map.get(uid).copied().unwrap_or(uid), edge_kind, step.and_then(|s| s.handoff_summary.as_deref()).or_else(|| fb.and_then(|f| f.0.as_deref())), step.and_then(|s| s.diff_summary.as_deref()).or_else(|| fb.and_then(|f| f.1.as_deref())))?;
        fp_out.insert(uid.to_string(), fp);
        Some(line)
    };
    let mut shared_up_ids: Vec<String> = upstream_ref_counts.iter().filter(|&(_, c)| *c >= 2).map(|(u, _)| u.clone()).collect();
    shared_up_ids.sort();
    let shared_up_set: HashSet<String> = shared_up_ids.iter().cloned().collect();
    let shared_up_lines: Vec<String> = shared_up_ids.iter().filter_map(|uid| format_up(uid, EdgeKind::HardDependency, &mut delivered_handoff_fingerprints)).collect();
    let shared_upstream_section = if shared_up_lines.is_empty() { String::new() } else { format!("## Shared Upstream Handoffs\n{}\n\n", shared_up_lines.join("\n")) };

    let visible_ch_union: BTreeSet<String> = entries.iter().flat_map(|(t, _, _)| allowed_channels(compiled_plan, &t.id)).collect();
    let visible_ch_refs: HashSet<&str> = visible_ch_union.iter().map(String::as_str).collect();
    let mut delivered_message_ids = Vec::new();
    let (recent_msgs, _) = collect_visible_channel_messages(state, workspace_id, run_id, &visible_ch_refs, None, &mut delivered_message_ids).await;
    let recent_messages_section = if recent_msgs.is_empty() { String::new() } else { format!("## Recent Visible Channel Messages\n{}\n\n", recent_msgs.join("\n")) };

    let mut subtask_blocks = Vec::with_capacity(entries.len());
    for (idx, (task, agent_id, working_dir)) in entries.iter().enumerate() {
        let up_ids = compiled_plan.context_plan.iter().find(|e| e.task_id == task.id).map(|e| e.upstream_handoff_task_ids.as_slice()).unwrap_or(&[]);
        let up_lines: Vec<String> = up_ids.iter().filter(|u| !shared_up_set.contains(*u)).filter_map(|u| format_up(u, edge_kind_map.get(&(task.id.as_str(), u.as_str())).copied().unwrap_or(EdgeKind::HardDependency), &mut delivered_handoff_fingerprints)).collect();
        let confirm = if compiled_plan.human_confirm_task_ids.iter().any(|id| id == &task.id) { " (Human Acceptance Gate: handoff places it in `in_review`)" } else { "" };
        let up_block = if up_lines.is_empty() { String::new() } else { format!("\nUpstream Handoffs:\n{}", up_lines.join("\n")) };
        let hints_raw = build_scoped_file_hints(if working_dir.is_dir() { working_dir } else { workspace_root }, &task.write_scope, &task.read_scope, 160);
        let hints_block = if hints_raw.is_empty() { String::new() } else { format!("\nScoped File Hints:\n{}", hints_raw.strip_prefix("## Scoped File Hints\n").unwrap_or(&hints_raw)) };
        let sups = collect_human_supplements(&task.metadata);
        let rev_block = if sups.is_empty() { String::new() } else { format!("\nHuman Director Revision Feedback (Must Address):\n{}", sups.join("\n")) };
        subtask_blocks.push(format!(
            "### Sibling Subtask {num}: `{tid}`\nTask `{tid}` (Run `{run_id}`, Agent `{agent_id}`, Workspace `{workspace_id}`)\nWorking directory: `{wd}`\nTitle: {title}\nDescription: {desc}\nWrite Scope: {ws}\nVisible Peers: {peers}\nVisible Channels: {chans}{confirm}{hints_block}{up_block}{rev_block}\nRequired Handoff Call: `task_submit_handoff(workspace_id=\"{workspace_id}\", run_id=\"{run_id}\", task_id=\"{tid}\", agent_id=\"{agent_id}\", handoff_summary=...)`",
            num = idx + 1, tid = task.id, wd = working_dir.display(), title = task.title, desc = task.description, ws = format_scope_or(&task.write_scope, "unrestricted"),
            peers = format_scope_or(&allowed_peers(compiled_plan, &task.id), "none"), chans = format_scope_or(&allowed_channels(compiled_plan, &task.id), "none"),
        ));
    }

    let enabled_policies: Vec<_> = entries.iter().map(|(t, _, _)| SubagentAssistPolicy::from_task_metadata(&t.metadata)).filter(|p| p.enabled).collect();
    let batch_subagent_section = if enabled_policies.is_empty() { String::new() } else {
        let synthetic = SubagentAssistPolicy {
            enabled: true, max_parallel_subagents: enabled_policies.iter().map(|p| p.max_parallel_subagents).max().unwrap_or(lokiro_core::DEFAULT_SUBAGENT_MAX_PARALLEL),
            allow_write_delegation: enabled_policies.iter().any(|p| p.allow_write_delegation), preferred_model: enabled_policies.iter().find_map(|p| p.preferred_model.clone()),
        };
        render_subagent_parallel_guidance(&synthetic, anchor, workspace_root)
    };
    let dynamic_body = format!(
        "{scoped_docs_section}{shared_upstream_section}{recent_messages_section}## Shared Sibling Execution Batch (Parent `{parent_task_id}`: {parent_title})\nYou are executing {count} sibling subtasks of parent `{parent_task_id}` inside ONE shared conversation context to maximize cache sharing and cross-subtask consistency.\n\n{subtasks}{batch_subagent_section}\n\n## Shared Batch Instructions\n1. Execute EACH sibling subtask above within its own `Working directory` and declared `Write Scope`.\n2. Call `task_submit_handoff` separately for EACH `task_id` using its matching `agent_id` once its changes are verified.\n3. Summarize concrete changes and test results for every sibling subtask in your final response.",
        count = entries.len(), subtasks = subtask_blocks.join("\n\n"),
    );
    SharedGroupPromptBundle { system_prefix: prefix_bundle.system_prefix, dynamic_body, prefix_sha256: prefix_bundle.prefix_sha256, delivered_doc_versions, delivered_message_ids, delivered_handoff_fingerprints }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lokiro_core::{Workspace, compile_workflow};

    fn make_prompt_task(id: &str, metadata: Value) -> TaskNode {
        let now = Utc::now();
        TaskNode {
            id: id.into(), workspace_id: "ws-prompt".into(), title: format!("Task {id}"), description: "Implement subagent guidance".into(), status: TaskStatus::Ready, priority: 10,
            isolation_mode: IsolationMode::GitWorktree, approval_policy: ApprovalPolicy::OnComplete, discovery_policy: Default::default(), write_scope: vec!["crates/lokiro-server/**".into()],
            read_scope: vec![], context_doc_ids: vec![], assigned_agent_id: None, preferred_provider: None, created_by_type: TaskAuthorType::Agent, created_by_id: "planner".into(),
            parent_task_id: None, kanban_column: "ready".into(), position_x: 0.0, position_y: 0.0, version: 1, metadata, created_at: now, updated_at: now,
        }
    }

    #[tokio::test]
    async fn subagent_guidance_defaults_enabled_respects_disable_and_keeps_static_prefix_byte_stable() {
        let (state, _rx) = AppState::new(lokiro_store::Store::in_memory().await.unwrap());
        let now = Utc::now();
        state.store.create_workspace(Workspace { id: "ws-prompt".into(), name: "Prompt WS".into(), root_path: "/tmp/ws-prompt".into(), description: None, default_isolation: IsolationMode::GitWorktree, default_run_mode: lokiro_core::RunMode::Default, default_execution_mode: lokiro_core::ExecutionMode::default(), antigravity_project_id: None, created_at: now, updated_at: now }).await.unwrap();
        let t_default = state.store.create_task(make_prompt_task("t-default", json!({}))).await.unwrap();
        let t_disabled = state.store.create_task(make_prompt_task("t-disabled", json!({ "subagent_assist": false }))).await.unwrap();
        let t_custom = state.store.create_task(make_prompt_task("t-custom", json!({ "subagent_assist": true, "subagent_max_parallel": 6, "subagent_allow_write": false, "subagent_model": "flash" }))).await.unwrap();
        let all = vec![t_default.clone(), t_disabled.clone(), t_custom.clone()];
        let ids: Vec<String> = all.iter().map(|t| t.id.clone()).collect();
        let plan = compile_workflow(&all, &[], &ids, &CompileOptions { entry_task_ids: ids.clone(), include_pinned_context: true }).unwrap();
        let (run, _, _) = state.store.start_run("ws-prompt", plan.clone(), "human_director").await.unwrap();

        let b_default = build_live_task_prompt_parts(&state, "ws-prompt", Path::new("/tmp/ws-prompt"), &run.id, "ag-1", &t_default, &plan, Path::new("/tmp/wt-default"), None).await;
        let b_disabled = build_live_task_prompt_parts(&state, "ws-prompt", Path::new("/tmp/ws-prompt"), &run.id, "ag-2", &t_disabled, &plan, Path::new("/tmp/wt-disabled"), None).await;
        let b_custom = build_live_task_prompt_parts(&state, "ws-prompt", Path::new("/tmp/ws-prompt"), &run.id, "ag-3", &t_custom, &plan, Path::new("/tmp/wt-custom"), None).await;

        assert!(b_default.delta_prompt.contains("## In-Task Subagent Parallel Assistance (Enabled by Default)"));
        assert!(b_default.delta_prompt.contains("up to `4` concurrent subagents"));
        assert!(b_default.delta_prompt.contains("/tmp/wt-default"));
        assert!(b_default.delta_prompt.contains("NEVER submit task handoffs"));
        assert!(!b_disabled.delta_prompt.contains("In-Task Subagent Parallel Assistance"));
        assert!(b_custom.delta_prompt.contains("up to `6` concurrent subagents"));
        assert!(b_custom.delta_prompt.contains("do NOT delegate file writes to subagents"));
        assert!(b_custom.delta_prompt.contains("Preferred Subagent Model: `flash`"));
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
