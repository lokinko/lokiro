//! Master Context slicing, layered static/volatile packing, and bounded `ContextPacket` construction.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::model::{
    CompiledChannelSpec, EdgeKind, FileLease, IsolationMode, MasterContextDoc, TaskNode, TaskStatus,
};
use crate::utils::sha256_hex;

/// Default token budget enforced when assembling a bounded [`ContextPacket`].
pub const DEFAULT_CONTEXT_TOKEN_BUDGET: usize = 8_192;

const MAX_SIBLING_HANDOFF_TOKENS: usize = 160;
const MIN_ADDITIONAL_SCOPED_DOC_SLICE_TOKENS: usize = 48;
const MIN_PINNED_DOC_FAIR_SHARE_TOKENS: usize = 32;

/// Per-section estimated token breakdown for a [`ContextPacket`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ContextSectionTokens {
    #[serde(default)] pub task_core: usize,
    #[serde(default)] pub pinned_docs: usize,
    #[serde(default)] pub ancestor_chain: usize,
    #[serde(default)] pub upstream_handoffs: usize,
    #[serde(default)] pub scoped_docs: usize,
    #[serde(default)] pub sibling_tasks: usize,
    #[serde(default)] pub leases_and_channels: usize,
}

impl ContextSectionTokens {
    pub fn is_zero(&self) -> bool { self.total() == 0 }

    pub fn total(&self) -> usize {
        [
            self.task_core, self.pinned_docs, self.ancestor_chain, self.upstream_handoffs,
            self.scoped_docs, self.sibling_tasks, self.leases_and_channels,
        ]
        .into_iter()
        .fold(0usize, usize::saturating_add)
    }
}

/// Summary of an ancestor task node in the hierarchy leading down to the current task.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AncestorContextSlice {
    pub task_id: String,
    pub title: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub decomposition_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub shared_conversation_id: Option<String>,
}

/// Summary of a sibling subtask sharing the same parent task.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct SiblingTaskSlice {
    pub task_id: String,
    pub title: String,
    pub status: TaskStatus,
    #[serde(default)] pub write_scope: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub handoff_summary: Option<String>,
}

/// Summary of a completed upstream predecessor task attached to a [`ContextPacket`].
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct UpstreamHandoffSlice {
    pub task_id: String,
    pub task_title: String,
    pub edge_kind: EdgeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub diff_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub handoff_summary: Option<String>,
}

/// Bounded Master Context and coordination slice delivered to an agent claiming a task.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ContextPacket {
    pub workspace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub run_id: Option<String>,
    pub task_id: String,
    pub task_title: String,
    pub task_description: String,
    pub isolation_mode: IsolationMode,
    #[serde(default)] pub write_scope: Vec<String>,
    #[serde(default)] pub read_scope: Vec<String>,
    #[serde(default)] pub pinned_docs: Vec<MasterContextDoc>,
    #[serde(default)] pub scoped_docs: Vec<MasterContextDoc>,
    #[serde(default)] pub upstream_handoffs: Vec<UpstreamHandoffSlice>,
    #[serde(default)] pub active_leases: Vec<FileLease>,
    #[serde(default)] pub visible_channels: Vec<CompiledChannelSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub ancestor_chain: Vec<AncestorContextSlice>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub sibling_tasks: Vec<SiblingTaskSlice>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub shared_conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub shared_context_group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub token_budget: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub stable_prefix_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub prompt_cache_key: Option<String>,
    #[serde(default, skip_serializing_if = "ContextSectionTokens::is_zero")] pub section_tokens: ContextSectionTokens,
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub truncated_sections: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub omitted_doc_ids: Vec<String>,
    pub total_estimated_tokens: usize,
    pub packet_sha256: String,
}

/// Estimates token count using the `ceil(bytes / 4)` heuristic from Spec 01.
pub fn estimate_tokens(text: &str) -> usize { text.len().div_ceil(4) }

/// Deterministically truncates `text` along valid UTF-8 boundaries so `estimate_tokens(&res) <= max_tokens`.
pub fn truncate_to_token_budget(text: &str, max_tokens: usize) -> String {
    if max_tokens == 0 || text.is_empty() { return String::new(); }
    let max_bytes = max_tokens.saturating_mul(4);
    if text.len() <= max_bytes { return text.to_string(); }
    if max_bytes <= 3 {
        return text[..text.floor_char_boundary(max_bytes)].to_string();
    }
    let end = text.floor_char_boundary(max_bytes - 3);
    let prefix = text[..end].trim_end();
    if prefix.is_empty() { text[..end].to_string() } else { format!("{prefix}...") }
}

fn update_fence_state(trimmed: &str, in_fence: &mut Option<(char, usize)>) -> bool {
    if let Some((fc, flen)) = *in_fence {
        let count = trimmed.chars().take_while(|&c| c == fc).count();
        if count >= flen && trimmed[count..].trim().is_empty() {
            *in_fence = None;
            return true;
        }
        false
    } else if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
        let fc = trimmed.as_bytes()[0] as char;
        let count = trimmed.chars().take_while(|&c| c == fc).count();
        *in_fence = Some((fc, count));
        true
    } else {
        false
    }
}

/// Deterministically slices Markdown `text` to fit within `max_tokens`, preferring heading,
/// paragraph, line, and sentence boundaries while avoiding unclosed fenced code blocks.
pub fn slice_markdown_to_token_budget(text: &str, max_tokens: usize) -> String {
    if max_tokens == 0 || text.is_empty() { return String::new(); }
    let max_bytes = max_tokens.saturating_mul(4);
    if text.len() <= max_bytes { return text.to_string(); }

    const SUFFIX: &str = "\n\n...[truncated]";
    if max_bytes <= SUFFIX.len() + 8 {
        return truncate_to_token_budget(text, max_tokens);
    }

    let content_limit = max_bytes - SUFFIX.len();
    let mut in_fence: Option<(char, usize)> = None;
    let (mut best_section, mut best_line) = (None, None);
    let mut best_fence_line: Option<(usize, String)> = None;
    let mut offset = 0usize;

    for segment in text.split_inclusive('\n') {
        let (line_start, line_end) = (offset, offset + segment.len());
        let trimmed = segment.trim_end_matches(['\r', '\n']).trim_start();
        let was_in_fence = in_fence.is_some();
        let toggled = update_fence_state(trimmed, &mut in_fence);

        if !was_in_fence && !toggled && line_start > 0 && line_start <= content_limit && trimmed.starts_with('#') {
            let hashes = trimmed.chars().take_while(|&c| c == '#').count();
            if (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ') {
                let prev = text[..line_start].trim_end();
                if !prev.is_empty() { best_section = Some(prev.len()); }
            }
        }

        if line_end > content_limit { break; }
        if let Some((fc, flen)) = in_fence {
            let closing = fc.to_string().repeat(flen);
            if line_end + 1 + closing.len() <= content_limit {
                best_fence_line = Some((line_end, closing));
            }
        } else {
            let prefix = text[..line_end].trim_end();
            if !prefix.is_empty() {
                best_line = Some(prefix.len());
                if trimmed.is_empty() || toggled { best_section = Some(prefix.len()); }
            }
        }
        offset = line_end;
    }

    let min_preferred = (content_limit * 35) / 100;
    let try_suffix = |src: &str, cut: usize| -> Option<String> {
        let p = src[..cut].trim_end();
        (!p.is_empty()).then(|| format!("{p}{SUFFIX}")).filter(|o| o.len() <= max_bytes)
    };

    for candidate in [best_section, best_line].into_iter().flatten() {
        if (candidate >= min_preferred || in_fence.is_some())
            && let Some(out) = try_suffix(text, candidate)
        {
            return out;
        }
    }

    if in_fence.is_some()
        && let Some((cut, closing)) = best_fence_line
    {
        let prefix = text[..cut].trim_end_matches(['\r', '\n']);
        if !prefix.is_empty() {
            let out = format!("{prefix}\n{closing}{SUFFIX}");
            if out.len() <= max_bytes { return out; }
        }
    }

    let window = &text[..text.floor_char_boundary(content_limit)];
    let sentence_cut = window.char_indices().filter_map(|(idx, ch)| {
        let end = idx + ch.len_utf8();
        let is_punct = matches!(ch, '。' | '！' | '？' | '；')
            || (matches!(ch, '.' | '!' | '?' | ';') && window[end..].chars().next().is_none_or(char::is_whitespace));
        (is_punct && end >= min_preferred).then_some(end)
    }).next_back();

    for cut in [sentence_cut, window.rfind(char::is_whitespace).filter(|&i| i >= min_preferred)].into_iter().flatten() {
        if let Some(out) = try_suffix(window, cut) { return out; }
    }

    truncate_to_token_budget(text, max_tokens)
}

const ECHO_PREFIXES: &[&str] = &[
    "lokiro workspace ", "you are executing lokiro", "you are performing top-down planning",
    "you are collaborating inside lokiro", "workflow execution order:", "lokiro mcp server url:",
    "mcp server url:", "working directory:", "required handoff call:",
    "inherited parent understanding: lokiro workspace", "- inherited parent understanding: lokiro workspace",
    "inherited parent understanding: you are executing lokiro", "- inherited parent understanding: you are executing lokiro",
];

const ECHO_HEADINGS: &[&str] = &[
    "## master context", "## inherited ancestor", "## shared sibling plan",
    "## shared sibling execution batch", "## shared batch instructions", "## workspace architecture",
    "## task", "## task-scoped context", "## instructions", "## upstream handoffs",
    "## recent visible channel messages", "### sibling subtask",
];

/// Strips echoed Lokiro prompt boilerplate from persisted summaries and bounds to `max_tokens`.
pub fn sanitize_context_summary(raw: &str, max_tokens: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || max_tokens == 0 { return String::new(); }

    let mut kept: Vec<&str> = Vec::new();
    let (mut skipping, mut prev_blank) = (false, false);

    for line in trimmed.lines() {
        let t = line.trim();
        if t.is_empty() {
            if !skipping && !kept.is_empty() && !prev_blank {
                kept.push("");
                prev_blank = true;
            }
            continue;
        }
        let lower = t.to_ascii_lowercase();
        if ECHO_PREFIXES.iter().any(|p| lower.starts_with(p)) { continue; }
        if ECHO_HEADINGS.iter().any(|h| lower.starts_with(h)) { skipping = true; continue; }
        if skipping {
            if t.starts_with("## ") { skipping = false; } else { continue; }
        }
        kept.push(t);
        prev_blank = false;
    }

    while kept.last().is_some_and(|l| l.is_empty()) { kept.pop(); }
    let cleaned = kept.join("\n");
    if cleaned.trim().is_empty() { String::new() } else { truncate_to_token_budget(cleaned.trim(), max_tokens) }
}

/// Derives a deterministic `<= 64`-character `prompt_cache_key` (`lokiro:<ws8>:<prefix16>`).
pub fn derive_prompt_cache_key(workspace_id: &str, stable_prefix_sha256: &str) -> String {
    let ws8: String = workspace_id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(8).collect();
    let ws_tag = if ws8.is_empty() { "ws" } else { ws8.as_str() };
    let hex_source = stable_prefix_sha256.strip_prefix("sha256:").unwrap_or(stable_prefix_sha256);
    let prefix16: String = hex_source.chars().filter(|c| c.is_ascii_hexdigit()).take(16).collect();
    let prefix_tag = if prefix16.len() == 16 {
        prefix16
    } else {
        sha256_hex(format!("{workspace_id}\n{stable_prefix_sha256}").as_bytes())[..16].to_string()
    };
    format!("lokiro:{ws_tag}:{prefix_tag}")
}

fn render_docs_md(docs: &[MasterContextDoc]) -> String {
    docs.iter().map(|d| format!("### {} ({})\n{}", d.title, d.slug, d.content)).collect::<Vec<_>>().join("\n\n")
}

fn format_scope_list(scope: &[String]) -> String {
    if scope.is_empty() { "unrestricted".to_string() } else { scope.join(", ") }
}

/// Renders a [`ContextPacket`] into `(stable_prefix, volatile_delta)` for KV-cache prefix reuse.
pub fn render_layered_context_sections(packet: &ContextPacket) -> (String, String) {
    let mut stable_parts = vec![format!("Lokiro Workspace `{}`", packet.workspace_id)];
    let mut pinned_sorted = packet.pinned_docs.clone();
    pinned_sorted.sort_by(|a, b| a.slug.cmp(&b.slug).then_with(|| a.id.cmp(&b.id)));
    let master_body = if pinned_sorted.is_empty() { "(No pinned context docs)".to_string() } else { render_docs_md(&pinned_sorted) };
    stable_parts.push(format!("## Master Context\n{master_body}"));

    if !packet.ancestor_chain.is_empty() {
        let lines: Vec<String> = packet.ancestor_chain.iter().map(|a| format!("- `{}` **{}**: {}", a.task_id, a.title, a.description)).collect();
        stable_parts.push(format!("## Inherited Ancestor Context\n{}", lines.join("\n")));
    }

    let mut volatile_parts = Vec::new();
    let anc_summaries: Vec<String> = packet.ancestor_chain.iter().filter_map(|a| {
        let clean = a.decomposition_summary.as_deref().map(|s| sanitize_context_summary(s, 256)).filter(|s| !s.is_empty())?;
        Some(format!("- `{}` Understanding: {clean}", a.task_id))
    }).collect();
    if !anc_summaries.is_empty() {
        volatile_parts.push(format!("## Ancestor Planning Notes\n{}", anc_summaries.join("\n")));
    }

    if !packet.scoped_docs.is_empty() {
        volatile_parts.push(format!("## Task-Scoped Context\n{}", render_docs_md(&packet.scoped_docs)));
    }

    if !packet.sibling_tasks.is_empty() {
        let lines: Vec<String> = packet.sibling_tasks.iter().map(|s| {
            let mut line = format!("- `{}` **{}** [{:?}] (scope: {})", s.task_id, s.title, s.status, format_scope_list(&s.write_scope));
            if let Some(clean) = s.handoff_summary.as_deref().map(|h| sanitize_context_summary(h, MAX_SIBLING_HANDOFF_TOKENS)).filter(|c| !c.is_empty()) {
                line.push_str(&format!(" — Handoff: {clean}"));
            }
            line
        }).collect();
        volatile_parts.push(format!("## Shared Sibling Plan\n{}", lines.join("\n")));
    }

    if !packet.upstream_handoffs.is_empty() {
        let lines: Vec<String> = packet.upstream_handoffs.iter().map(|u| {
            let mut details = Vec::new();
            if let Some(ref h) = u.handoff_summary { details.push(format!("Handoff: {h}")); }
            if let Some(ref d) = u.diff_summary { details.push(format!("Diff: {d}")); }
            if details.is_empty() {
                format!("- `{}` **{}** ({:?})", u.task_id, u.task_title, u.edge_kind)
            } else {
                format!("- `{}` **{}** ({:?}): {}", u.task_id, u.task_title, u.edge_kind, details.join(" | "))
            }
        }).collect();
        volatile_parts.push(format!("## Upstream Handoffs\n{}", lines.join("\n")));
    }

    if !packet.active_leases.is_empty() || !packet.visible_channels.is_empty() {
        let mut lines: Vec<String> = packet.active_leases.iter()
            .map(|l| format!("- Lease `{}` (task `{}`, exclusive={})", l.glob_pattern, l.task_id, l.exclusive))
            .collect();
        lines.extend(packet.visible_channels.iter().map(|c| format!("- Channel `#{}`: {}", c.name, c.topic)));
        volatile_parts.push(format!("## Active Leases & Channels\n{}", lines.join("\n")));
    }

    let run_line = packet.run_id.as_deref().map(|r| format!("\nRun: `{r}`")).unwrap_or_default();
    volatile_parts.push(format!(
        "## Task\nID: `{}`{run_line}\nTitle: {}\nDescription: {}\nWrite Scope: {}",
        packet.task_id, packet.task_title, packet.task_description, format_scope_list(&packet.write_scope),
    ));

    (stable_parts.join("\n\n"), volatile_parts.join("\n\n"))
}

/// Computes a deterministic 12-character hex SHA-256 prefix for cache keys and fingerprints.
pub fn short_sha256(text: &str) -> String {
    sha256_hex(text.as_bytes())[..12].to_string()
}

/// Truncates `text` to at most `max_chars` Unicode scalar values while preserving head and tail context.
pub fn truncate_text_bounded(text: &str, max_chars: usize) -> String {
    let char_count = text.chars().count();
    if char_count <= max_chars { return text.to_string(); }
    const MARKER: &str = "\n...[truncated]...\n";
    let marker_chars = MARKER.chars().count();
    if max_chars <= 32.max(marker_chars + 4) {
        return text.chars().take(max_chars).collect();
    }
    let usable = max_chars - marker_chars;
    let head_chars = ((usable * 70) / 100).max(1);
    let tail_chars = usable.saturating_sub(head_chars);
    let head: String = text.chars().take(head_chars).collect();
    if tail_chars == 0 { return format!("{head}{MARKER}"); }
    let tail: String = text.chars().skip(char_count.saturating_sub(tail_chars)).collect();
    format!("{head}{MARKER}{tail}")
}

fn opt_tokens(opt: &Option<String>) -> usize { opt.as_deref().map_or(0, estimate_tokens) }
fn estimate_doc_tokens(doc: &MasterContextDoc) -> usize { estimate_tokens(&doc.title) + estimate_tokens(&doc.content) }
fn estimate_ancestor_tokens(anc: &AncestorContextSlice) -> usize {
    estimate_tokens(&anc.title) + estimate_tokens(&anc.description) + opt_tokens(&anc.decomposition_summary)
}
fn estimate_handoff_tokens(h: &UpstreamHandoffSlice) -> usize {
    estimate_tokens(&h.task_title) + opt_tokens(&h.handoff_summary) + opt_tokens(&h.diff_summary)
}
fn estimate_sibling_tokens(sib: &SiblingTaskSlice) -> usize {
    estimate_tokens(&sib.title) + sib.write_scope.iter().map(|s| estimate_tokens(s)).sum::<usize>() + opt_tokens(&sib.handoff_summary)
}
fn estimate_lease_tokens(l: &FileLease) -> usize {
    estimate_tokens(&l.glob_pattern) + estimate_tokens(&l.task_id) + estimate_tokens(&l.agent_id)
}
fn estimate_channel_tokens(ch: &CompiledChannelSpec) -> usize { estimate_tokens(&ch.name) + estimate_tokens(&ch.topic) }

const VOLATILE_METADATA_KEYS: &[&str] = &[
    "decomposition_summary", "inherited_parent_title", "inherited_parent_description", "human_supplements",
    "latest_human_supplement", "shared_conversation_id", "single_window_conversation_id", "parent_conversation_id",
    "decomposition_conversation_id", "shared_conversation_provider", "shared_conversation_transport",
    "shared_context_group", "sibling_task_ids", "fallback_full_prompt", "model", "effort", "connector_profile_id",
    "runtime_hint", "decomposed_by", "case_index", "shared_conversation", "shared_conversation_mode",
    "conversation_title", "conversation_tags", "subagent_assist", "subagent_max_parallel", "subagent_allow_write",
    "subagent_model", "subagent_policy", "priority_level", "schedule", "capture_waiting_for_user",
    "dialogue_clarification_rounds", "dialogue_clarification_history", "dialogue_escalation",
    "dialogue_escalation_resolved", "previous_working_dir",
];

fn semantic_metadata_text(metadata: &serde_json::Value) -> String {
    match metadata {
        serde_json::Value::Object(map) => {
            let filtered: serde_json::Map<_, _> = map.iter()
                .filter(|(k, _)| !VOLATILE_METADATA_KEYS.contains(&k.as_str()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            if filtered.is_empty() { String::new() } else { serde_json::Value::Object(filtered).to_string().to_lowercase() }
        }
        serde_json::Value::Null => String::new(),
        other => other.to_string().to_lowercase(),
    }
}

const GENERIC_RELEVANCE_STOPWORDS: &[&str] = &[
    "src", "lib", "mod", "main", "crates", "crate", "web", "app", "apps", "pkg", "pkgs", "packages",
    "test", "tests", "spec", "specs", "doc", "docs", "readme", "index", "guide", "overview", "notes",
    "note", "rules", "rule", "task", "tasks", "the", "and", "for", "with", "from", "into", "that", "this",
];

fn is_cjk_char(c: char) -> bool {
    matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF)
}

fn normalize_scope_prefix(scope: &str) -> String {
    let replaced = scope.trim().replace('\\', "/").to_ascii_lowercase();
    let mut s = replaced.as_str();
    while let Some(stripped) = s.strip_prefix("./") { s = stripped; }
    s.trim_start_matches('/').trim_end_matches(['/', '*']).to_string()
}

fn extract_semantic_tokens(text: &str) -> Vec<String> {
    let (mut out, mut buf, mut cur_cjk) = (Vec::new(), String::new(), false);
    let flush = |buf: &mut String, is_cjk: bool, dest: &mut Vec<String>| {
        if buf.is_empty() { return; }
        let tok = buf.to_lowercase();
        buf.clear();
        let clen = tok.chars().count();
        let valid = !GENERIC_RELEVANCE_STOPWORDS.contains(&tok.as_str())
            && ((is_cjk && clen >= 2) || (!is_cjk && clen >= 3 && !tok.chars().all(|c| c.is_ascii_digit())));
        if valid && !dest.contains(&tok) { dest.push(tok); }
    };
    for ch in text.chars() {
        if is_cjk_char(ch) {
            if !buf.is_empty() && !cur_cjk { flush(&mut buf, false, &mut out); }
            cur_cjk = true;
            buf.push(ch);
        } else if ch.is_ascii_alphanumeric() {
            if !buf.is_empty() && cur_cjk { flush(&mut buf, true, &mut out); }
            cur_cjk = false;
            buf.push(ch);
        } else {
            flush(&mut buf, cur_cjk, &mut out);
        }
    }
    flush(&mut buf, cur_cjk, &mut out);
    out
}

fn extract_markdown_heading_keywords(content: &str) -> Vec<String> {
    let mut keywords = Vec::new();
    let mut in_fence: Option<(char, usize)> = None;
    for line in content.lines() {
        let trimmed = line.trim();
        if update_fence_state(trimmed, &mut in_fence) || in_fence.is_some() { continue; }
        let Some(heading) = trimmed.strip_prefix("## ").or_else(|| trimmed.strip_prefix("# ")) else { continue; };
        for tok in extract_semantic_tokens(heading) {
            if !keywords.contains(&tok) { keywords.push(tok); }
        }
    }
    keywords
}

fn token_matches_scopes(tok: &str, scope_tokens: &[String], normalized_scopes: &[String]) -> bool {
    scope_tokens.iter().any(|st| st == tok)
        || normalized_scopes.iter().any(|sc| sc.split('/').any(|part| part == tok || part.contains(tok)))
}

/// Scores a non-pinned [`MasterContextDoc`] against a [`TaskNode`]'s scopes, explicit doc IDs,
/// tags, slug path segments, Markdown headings, and semantic metadata.
pub fn score_doc_relevance(doc: &MasterContextDoc, task: &TaskNode) -> i32 {
    let mut score = if task.context_doc_ids.iter().any(|id| id == &doc.id) { 100 } else { 0 };
    let metadata_text = semantic_metadata_text(&task.metadata);
    let title_desc_lower = format!("{} {}", task.title, task.description).to_lowercase();

    for raw_tag in &doc.tags {
        let tag = raw_tag.trim().to_lowercase();
        if tag.is_empty() { continue; }
        let matches_scope = task.write_scope.iter().chain(&task.read_scope).any(|scope| {
            let s = scope.trim().to_lowercase();
            let stripped = s.trim_matches('*');
            s.contains(&tag) || (!stripped.is_empty() && tag.contains(stripped))
        });
        if matches_scope || metadata_text.contains(&tag) || title_desc_lower.contains(&tag) {
            score += 50;
        }
    }

    let normalized_scopes: Vec<String> = task.write_scope.iter().chain(&task.read_scope)
        .map(|s| normalize_scope_prefix(s)).filter(|s| !s.is_empty()).collect();
    let scope_tokens: Vec<String> = normalized_scopes.iter().flat_map(|s| extract_semantic_tokens(s)).collect();

    if !normalized_scopes.is_empty() {
        let slug_norm = normalize_scope_prefix(&doc.slug);
        let slug_prefix_match = !slug_norm.is_empty()
            && !GENERIC_RELEVANCE_STOPWORDS.contains(&slug_norm.as_str())
            && normalized_scopes.iter().any(|sc| sc.starts_with(&slug_norm) || sc.ends_with(&slug_norm) || slug_norm.starts_with(sc));
        if slug_prefix_match || extract_semantic_tokens(&doc.slug).iter().any(|seg| token_matches_scopes(seg, &scope_tokens, &normalized_scopes)) {
            score += 25;
        }
    }

    let heading_keywords = extract_markdown_heading_keywords(&doc.content);
    if !heading_keywords.is_empty() {
        let title_lower = task.title.to_lowercase();
        let title_tokens = extract_semantic_tokens(&task.title);
        let heading_matches = heading_keywords.iter().any(|kw| {
            let matches_title = if kw.chars().any(is_cjk_char) {
                title_lower.contains(kw) || title_tokens.iter().any(|tt| tt.chars().any(is_cjk_char) && kw.contains(tt))
            } else {
                title_tokens.iter().any(|tt| tt == kw)
            };
            matches_title || token_matches_scopes(kw, &scope_tokens, &normalized_scopes)
        });
        if heading_matches { score += 15; }
    }

    score
}

/// Returns sorted doc IDs for a task's scoped (non-pinned) relevant docs.
pub fn select_relevant_doc_ids(docs: &[MasterContextDoc], task: &TaskNode) -> Vec<String> {
    let mut ids: BTreeSet<String> = task.context_doc_ids.iter().cloned().collect();
    for doc in docs {
        if !doc.pinned && score_doc_relevance(doc, task) > 0 { ids.insert(doc.id.clone()); }
    }
    ids.into_iter().collect()
}

/// Builds a deterministic, full-section token-budgeted [`ContextPacket`] for a task.
pub fn build_context_packet(
    task: &TaskNode, run_id: Option<&str>, all_docs: &[MasterContextDoc],
    upstream_handoffs: Vec<UpstreamHandoffSlice>, active_leases: Vec<FileLease>,
    visible_channels: Vec<CompiledChannelSpec>, token_budget: Option<usize>,
) -> ContextPacket {
    build_context_packet_with_hierarchy(
        task, run_id, all_docs, upstream_handoffs, active_leases, visible_channels,
        Vec::new(), Vec::new(), None, None, token_budget,
    )
}

/// Builds a deterministic, single-pass full-section token-budgeted [`ContextPacket`] with
/// `ancestor_chain` and `sibling_tasks` already attached before enforcing priority budgets.
#[allow(clippy::too_many_arguments)]
pub fn build_context_packet_with_hierarchy(
    task: &TaskNode, run_id: Option<&str>, all_docs: &[MasterContextDoc],
    mut upstream_handoffs: Vec<UpstreamHandoffSlice>, mut active_leases: Vec<FileLease>,
    mut visible_channels: Vec<CompiledChannelSpec>, ancestor_chain: Vec<AncestorContextSlice>,
    mut sibling_tasks: Vec<SiblingTaskSlice>, shared_conversation_id: Option<String>,
    shared_context_group: Option<String>, token_budget: Option<usize>,
) -> ContextPacket {
    let mut pinned_docs: Vec<MasterContextDoc> = all_docs.iter().filter(|d| d.pinned).cloned().collect();
    pinned_docs.sort_by(|a, b| a.slug.cmp(&b.slug).then_with(|| a.id.cmp(&b.id)));

    let mut candidates: Vec<(i32, MasterContextDoc)> = all_docs.iter()
        .filter(|d| !d.pinned)
        .filter_map(|d| { let s = score_doc_relevance(d, task); (s > 0).then(|| (s, d.clone())) })
        .collect();
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.slug.cmp(&b.1.slug)).then_with(|| a.1.id.cmp(&b.1.id)));
    let scoped_docs: Vec<MasterContextDoc> = candidates.into_iter().map(|(_, doc)| doc).collect();

    upstream_handoffs.sort_by(|a, b| a.task_id.cmp(&b.task_id));
    active_leases.sort_by(|a, b| a.glob_pattern.cmp(&b.glob_pattern).then_with(|| a.id.cmp(&b.id)));
    visible_channels.sort_by(|a, b| a.name.cmp(&b.name));
    sibling_tasks.sort_by(|a, b| a.task_id.cmp(&b.task_id));
    deduplicate_sibling_handoffs(&upstream_handoffs, &mut sibling_tasks);

    let mut packet = ContextPacket {
        workspace_id: task.workspace_id.clone(), run_id: run_id.map(ToOwned::to_owned),
        task_id: task.id.clone(), task_title: task.title.clone(), task_description: task.description.clone(),
        isolation_mode: task.isolation_mode, write_scope: task.write_scope.clone(), read_scope: task.read_scope.clone(),
        pinned_docs, scoped_docs, upstream_handoffs, active_leases, visible_channels,
        ancestor_chain, sibling_tasks, shared_conversation_id, shared_context_group, token_budget,
        stable_prefix_sha256: None, prompt_cache_key: None, section_tokens: ContextSectionTokens::default(),
        truncated_sections: Vec::new(), omitted_doc_ids: Vec::new(), total_estimated_tokens: 0, packet_sha256: String::new(),
    };
    packet.finalize_budgeted(token_budget.unwrap_or(DEFAULT_CONTEXT_TOKEN_BUDGET));
    packet
}

fn push_unique_str(list: &mut Vec<String>, item: &str) {
    if !list.iter().any(|existing| existing == item) { list.push(item.to_string()); }
}

fn deduplicate_sibling_handoffs(upstream_handoffs: &[UpstreamHandoffSlice], sibling_tasks: &mut [SiblingTaskSlice]) {
    for sib in sibling_tasks {
        if upstream_handoffs.iter().any(|u| u.task_id == sib.task_id && u.handoff_summary.is_some()) {
            sib.handoff_summary = None;
        }
    }
}

fn compute_pinned_budget(remaining_after_core: usize, anc_need: usize, up_need: usize) -> usize {
    let anc_reserve = anc_need.min(remaining_after_core * 25 / 100);
    let up_reserve = up_need.min(remaining_after_core * 20 / 100);
    remaining_after_core.saturating_sub(anc_reserve.saturating_add(up_reserve))
}

fn clamp_str(s: &mut String, avail: &mut usize) -> (usize, bool) {
    let truncated = estimate_tokens(s) > *avail;
    if truncated { *s = truncate_to_token_budget(s, *avail); }
    let tok = estimate_tokens(s);
    *avail = avail.saturating_sub(tok);
    (tok, truncated)
}

fn clamp_opt(opt: &mut Option<String>, avail: &mut usize) -> usize {
    *opt = opt.take().and_then(|s| (*avail > 0).then(|| truncate_to_token_budget(&s, *avail)).filter(|t| !t.is_empty()));
    let tok = opt_tokens(opt);
    *avail = avail.saturating_sub(tok);
    tok
}

fn keep_within_budget<T>(
    items: Vec<T>, rem: &mut usize, used: &mut usize, trunc: &mut Vec<String>, label: &str, est: impl Fn(&T) -> usize,
) -> Vec<T> {
    let mut kept = Vec::new();
    for item in items {
        let tok = est(&item);
        if tok <= *rem { *rem -= tok; *used += tok; kept.push(item); } else { push_unique_str(trunc, label); }
    }
    kept
}

#[derive(Serialize)]
struct StablePrefixHashPayload<'a> {
    workspace_id: &'a str,
    pinned_docs: Vec<(&'a str, &'a str, &'a str, &'a str)>,
    ancestors: Vec<(&'a str, &'a str, &'a str)>,
}

impl ContextPacket {
    /// Computes the deterministic SHA-256 hash of the cache-stable prefix ONLY.
    pub fn compute_stable_prefix_sha256(&self) -> String {
        let mut pinned_refs: Vec<&MasterContextDoc> = self.pinned_docs.iter().collect();
        pinned_refs.sort_by(|a, b| a.slug.cmp(&b.slug).then_with(|| a.id.cmp(&b.id)));
        let payload = StablePrefixHashPayload {
            workspace_id: &self.workspace_id,
            pinned_docs: pinned_refs.into_iter().map(|d| (d.id.as_str(), d.slug.as_str(), d.title.as_str(), d.content.as_str())).collect(),
            ancestors: self.ancestor_chain.iter().map(|a| (a.task_id.as_str(), a.title.as_str(), a.description.as_str())).collect(),
        };
        let digest = Sha256::digest(serde_json::to_vec(&payload).unwrap_or_default());
        format!("sha256:{digest:x}")
    }

    /// Recomputes `stable_prefix_sha256`, `prompt_cache_key`, and `packet_sha256` deterministically.
    pub fn recompute_sha256(&mut self) {
        let stable_sha = self.compute_stable_prefix_sha256();
        let cache_key = derive_prompt_cache_key(&self.workspace_id, &stable_sha);
        self.stable_prefix_sha256 = Some(stable_sha);
        self.prompt_cache_key = Some(cache_key);
        self.packet_sha256.clear();
        let digest = Sha256::digest(serde_json::to_vec(self).unwrap_or_default());
        self.packet_sha256 = format!("sha256:{digest:x}");
    }

    fn finalize_budgeted(&mut self, effective_budget: usize) {
        let (mut pre_anc, mut pre_sib) = (false, false);
        let raw_hierarchy = estimate_hierarchy_tokens(&self.ancestor_chain, &self.sibling_tasks);
        if raw_hierarchy > 0 {
            let after_core = effective_budget.saturating_sub(estimate_tokens(&self.task_title) + estimate_tokens(&self.task_description));
            let pinned_est: usize = self.pinned_docs.iter().map(estimate_doc_tokens).sum();
            let anc_need: usize = self.ancestor_chain.iter().map(estimate_ancestor_tokens).sum();
            let up_need: usize = self.upstream_handoffs.iter().map(estimate_handoff_tokens).sum();
            let pinned_used_est = pinned_est.min(compute_pinned_budget(after_core, anc_need, up_need));
            let after_pinned = after_core.saturating_sub(pinned_used_est);
            let hierarchy_budget = after_pinned.saturating_sub(up_need.min(after_pinned * 25 / 100));
            if raw_hierarchy > hierarchy_budget {
                (pre_anc, pre_sib) = compact_hierarchy_to_budget(&mut self.ancestor_chain, &mut self.sibling_tasks, hierarchy_budget);
            }
        }
        self.enforce_section_budget(effective_budget);
        if pre_anc { push_unique_str(&mut self.truncated_sections, "ancestor_chain"); }
        if pre_sib { push_unique_str(&mut self.truncated_sections, "sibling_tasks"); }
        self.recompute_sha256();
    }

    fn enforce_section_budget(&mut self, budget: usize) {
        let mut remaining = budget;
        let mut sections = ContextSectionTokens::default();
        self.truncated_sections.clear();
        self.omitted_doc_ids.clear();

        // 0. Task core (title + description)
        let (t_tok, t_tr) = clamp_str(&mut self.task_title, &mut remaining);
        let (d_tok, d_tr) = clamp_str(&mut self.task_description, &mut remaining);
        if t_tr || d_tr { push_unique_str(&mut self.truncated_sections, "task_core"); }
        sections.task_core = t_tok + d_tok;

        // 1. Pinned docs (reserving room for ancestors & handoffs)
        self.pinned_docs.sort_by(|a, b| a.slug.cmp(&b.slug).then_with(|| a.id.cmp(&b.id)));
        let anc_need: usize = self.ancestor_chain.iter().map(estimate_ancestor_tokens).sum();
        let up_need: usize = self.upstream_handoffs.iter().map(estimate_handoff_tokens).sum();
        let mut pinned_rem = compute_pinned_budget(remaining, anc_need, up_need);
        let pinned_input = std::mem::take(&mut self.pinned_docs);
        let pinned_tokens: Vec<usize> = pinned_input.iter().map(estimate_doc_tokens).collect();
        let mut rem_pinned_need: usize = pinned_tokens.iter().sum();
        let mut kept_pinned = Vec::new();

        for (idx, mut doc) in pinned_input.into_iter().enumerate() {
            let full_tok = pinned_tokens[idx];
            let rem_docs = pinned_tokens.len() - idx;
            let need_including_cur = rem_pinned_need;
            rem_pinned_need = rem_pinned_need.saturating_sub(full_tok);
            if pinned_rem == 0 {
                push_unique_str(&mut self.truncated_sections, "pinned_docs");
                push_unique_str(&mut self.omitted_doc_ids, &doc.id);
                continue;
            }
            let doc_cap = if rem_docs > 1 && need_including_cur > pinned_rem {
                let share = pinned_rem / rem_docs;
                if share >= MIN_PINNED_DOC_FAIR_SHARE_TOKENS { share } else { pinned_rem }
            } else {
                pinned_rem
            };
            if full_tok <= doc_cap {
                pinned_rem -= full_tok;
                sections.pinned_docs += full_tok;
                kept_pinned.push(doc);
            } else {
                push_unique_str(&mut self.truncated_sections, "pinned_docs");
                let mut cap = doc_cap;
                let (title_tok, _) = clamp_str(&mut doc.title, &mut cap);
                doc.content = slice_markdown_to_token_budget(&doc.content, cap);
                let used = title_tok + estimate_tokens(&doc.content);
                if used > 0 && used <= pinned_rem {
                    pinned_rem -= used;
                    sections.pinned_docs += used;
                    kept_pinned.push(doc);
                } else {
                    push_unique_str(&mut self.omitted_doc_ids, &doc.id);
                }
            }
        }
        remaining = remaining.saturating_sub(sections.pinned_docs);
        self.pinned_docs = kept_pinned;

        // 2. Immutable ancestor chain
        let (mut kept_ancestors, mut anc_exhausted) = (Vec::new(), false);
        for mut anc in std::mem::take(&mut self.ancestor_chain) {
            if remaining == 0 || anc_exhausted {
                push_unique_str(&mut self.truncated_sections, "ancestor_chain");
                continue;
            }
            anc.decomposition_summary = anc.decomposition_summary.as_deref().map(|s| sanitize_context_summary(s, remaining)).filter(|s| !s.is_empty());
            let full_tok = estimate_ancestor_tokens(&anc);
            if full_tok <= remaining {
                remaining -= full_tok;
                sections.ancestor_chain += full_tok;
                kept_ancestors.push(anc);
            } else {
                push_unique_str(&mut self.truncated_sections, "ancestor_chain");
                let mut avail = remaining;
                let used = clamp_str(&mut anc.title, &mut avail).0
                    + clamp_str(&mut anc.description, &mut avail).0
                    + clamp_opt(&mut anc.decomposition_summary, &mut avail);
                if used > 0 && used <= remaining { remaining -= used; sections.ancestor_chain += used; kept_ancestors.push(anc); }
                anc_exhausted = true;
            }
        }
        self.ancestor_chain = kept_ancestors;

        // 3. Upstream handoffs
        self.upstream_handoffs.sort_by(|a, b| a.task_id.cmp(&b.task_id));
        let (mut kept_handoffs, mut handoffs_exhausted) = (Vec::new(), false);
        for mut h in std::mem::take(&mut self.upstream_handoffs) {
            if remaining == 0 || handoffs_exhausted {
                push_unique_str(&mut self.truncated_sections, "upstream_handoffs");
                continue;
            }
            h.handoff_summary = h.handoff_summary.as_deref().map(|s| sanitize_context_summary(s, remaining)).filter(|s| !s.is_empty());
            let full_tok = estimate_handoff_tokens(&h);
            if full_tok <= remaining {
                remaining -= full_tok;
                sections.upstream_handoffs += full_tok;
                kept_handoffs.push(h);
            } else {
                push_unique_str(&mut self.truncated_sections, "upstream_handoffs");
                let mut avail = remaining;
                let used = clamp_str(&mut h.task_title, &mut avail).0
                    + clamp_opt(&mut h.handoff_summary, &mut avail)
                    + clamp_opt(&mut h.diff_summary, &mut avail);
                if used > 0 && used <= remaining { remaining -= used; sections.upstream_handoffs += used; kept_handoffs.push(h); }
                handoffs_exhausted = true;
            }
        }
        self.upstream_handoffs = kept_handoffs;

        // 4. Scoped docs (pre-sorted by relevance desc, slug asc, id asc)
        let scoped_input = std::mem::take(&mut self.scoped_docs);
        let scoped_len = scoped_input.len();
        let mut kept_scoped = Vec::new();
        for (idx, mut doc) in scoped_input.into_iter().enumerate() {
            if remaining == 0 {
                push_unique_str(&mut self.truncated_sections, "scoped_docs");
                push_unique_str(&mut self.omitted_doc_ids, &doc.id);
                continue;
            }
            let full_tok = estimate_doc_tokens(&doc);
            if full_tok <= remaining {
                remaining -= full_tok;
                sections.scoped_docs += full_tok;
                kept_scoped.push(doc);
                continue;
            }
            push_unique_str(&mut self.truncated_sections, "scoped_docs");
            let t_tok = estimate_tokens(&doc.title);
            let min_content = if kept_scoped.is_empty() { 4 } else { MIN_ADDITIONAL_SCOPED_DOC_SLICE_TOKENS };
            if remaining >= t_tok.saturating_add(min_content) {
                let rem_docs = scoped_len - idx;
                let slice_cap = if rem_docs > 1 && remaining >= (t_tok + MIN_ADDITIONAL_SCOPED_DOC_SLICE_TOKENS) * 2 {
                    (remaining / rem_docs).max(t_tok + MIN_ADDITIONAL_SCOPED_DOC_SLICE_TOKENS).min(remaining)
                } else {
                    remaining
                };
                doc.content = slice_markdown_to_token_budget(&doc.content, slice_cap.saturating_sub(t_tok));
                let used = t_tok + estimate_tokens(&doc.content);
                if used > 0 && used <= remaining {
                    remaining -= used;
                    sections.scoped_docs += used;
                    kept_scoped.push(doc);
                    continue;
                }
            }
            push_unique_str(&mut self.omitted_doc_ids, &doc.id);
        }
        self.scoped_docs = kept_scoped;

        // 5. Compact sibling task summaries
        self.sibling_tasks.sort_by(|a, b| a.task_id.cmp(&b.task_id));
        let (mut kept_siblings, mut sib_exhausted) = (Vec::new(), false);
        for mut sib in std::mem::take(&mut self.sibling_tasks) {
            if remaining == 0 || sib_exhausted {
                push_unique_str(&mut self.truncated_sections, "sibling_tasks");
                continue;
            }
            let raw_tok = opt_tokens(&sib.handoff_summary);
            sib.handoff_summary = sib.handoff_summary.as_deref()
                .map(|s| sanitize_context_summary(s, MAX_SIBLING_HANDOFF_TOKENS.min(remaining)))
                .filter(|s| !s.is_empty());
            if opt_tokens(&sib.handoff_summary) < raw_tok {
                push_unique_str(&mut self.truncated_sections, "sibling_tasks");
            }
            let full_tok = estimate_sibling_tokens(&sib);
            if full_tok <= remaining {
                remaining -= full_tok;
                sections.sibling_tasks += full_tok;
                kept_siblings.push(sib);
            } else {
                push_unique_str(&mut self.truncated_sections, "sibling_tasks");
                let title_tok = estimate_tokens(&sib.title);
                if title_tok > remaining { sib_exhausted = true; continue; }
                let mut avail = remaining - title_tok;
                sib.write_scope = std::mem::take(&mut sib.write_scope).into_iter().filter(|sc| {
                    let tok = estimate_tokens(sc);
                    if tok <= avail { avail -= tok; true } else { false }
                }).collect();
                let _ = clamp_opt(&mut sib.handoff_summary, &mut avail);
                let used = estimate_sibling_tokens(&sib);
                if used <= remaining { remaining -= used; sections.sibling_tasks += used; kept_siblings.push(sib); }
                if remaining == 0 { sib_exhausted = true; }
            }
        }
        self.sibling_tasks = kept_siblings;

        // 6. Active leases & visible channels
        self.active_leases.sort_by(|a, b| a.glob_pattern.cmp(&b.glob_pattern).then_with(|| a.id.cmp(&b.id)));
        self.active_leases = keep_within_budget(
            std::mem::take(&mut self.active_leases), &mut remaining, &mut sections.leases_and_channels,
            &mut self.truncated_sections, "leases_and_channels", estimate_lease_tokens,
        );
        self.visible_channels.sort_by(|a, b| a.name.cmp(&b.name));
        self.visible_channels = keep_within_budget(
            std::mem::take(&mut self.visible_channels), &mut remaining, &mut sections.leases_and_channels,
            &mut self.truncated_sections, "leases_and_channels", estimate_channel_tokens,
        );

        self.section_tokens = sections;
        self.total_estimated_tokens = self.section_tokens.total();
    }

    /// Attaches ancestor context, sibling task summaries, and shared conversation metadata.
    pub fn with_hierarchy(
        self, ancestor_chain: Vec<AncestorContextSlice>, sibling_tasks: Vec<SiblingTaskSlice>,
        shared_conversation_id: Option<String>, shared_context_group: Option<String>,
    ) -> Self {
        self.with_hierarchy_internal(ancestor_chain, sibling_tasks, shared_conversation_id, shared_context_group, None)
    }

    /// Attaches hierarchy metadata while deduplicating handoffs and enforcing `token_budget`.
    pub fn with_hierarchy_budgeted(
        self, ancestor_chain: Vec<AncestorContextSlice>, sibling_tasks: Vec<SiblingTaskSlice>,
        shared_conversation_id: Option<String>, shared_context_group: Option<String>, token_budget: Option<usize>,
    ) -> Self {
        let budget = token_budget.unwrap_or(DEFAULT_CONTEXT_TOKEN_BUDGET);
        self.with_hierarchy_internal(ancestor_chain, sibling_tasks, shared_conversation_id, shared_context_group, Some(budget))
    }

    fn with_hierarchy_internal(
        mut self, ancestor_chain: Vec<AncestorContextSlice>, mut sibling_tasks: Vec<SiblingTaskSlice>,
        shared_conversation_id: Option<String>, shared_context_group: Option<String>, budget: Option<usize>,
    ) -> Self {
        sibling_tasks.sort_by(|a, b| a.task_id.cmp(&b.task_id));
        deduplicate_sibling_handoffs(&self.upstream_handoffs, &mut sibling_tasks);
        if budget.is_some() { self.token_budget = budget; }
        let effective_budget = budget.or(self.token_budget).unwrap_or(DEFAULT_CONTEXT_TOKEN_BUDGET);
        self.ancestor_chain = ancestor_chain;
        self.sibling_tasks = sibling_tasks;
        self.shared_conversation_id = shared_conversation_id;
        self.shared_context_group = shared_context_group;
        self.finalize_budgeted(effective_budget);
        self
    }
}

fn estimate_hierarchy_tokens(ancestor_chain: &[AncestorContextSlice], sibling_tasks: &[SiblingTaskSlice]) -> usize {
    ancestor_chain.iter().map(estimate_ancestor_tokens).sum::<usize>()
        + sibling_tasks.iter().map(estimate_sibling_tokens).sum::<usize>()
}

fn compact_opt_field(field: &mut Option<String>, cap: usize) -> bool {
    let Some(s) = field.as_mut() else { return false; };
    if cap == 0 { *field = None; true }
    else if estimate_tokens(s) > cap { *s = truncate_to_token_budget(s, cap); true }
    else { false }
}

fn compact_ancestor(anc: &mut AncestorContextSlice, budget: usize, min_desc: usize) -> (usize, bool) {
    let mut compacted = false;
    let desc_budget = if anc.decomposition_summary.is_some() { (budget / 2).max(min_desc.min(budget)) } else { budget };
    if estimate_tokens(&anc.description) > desc_budget {
        anc.description = truncate_to_token_budget(&anc.description, desc_budget);
        compacted = true;
    }
    let desc_used = estimate_tokens(&anc.description);
    compacted |= compact_opt_field(&mut anc.decomposition_summary, budget.saturating_sub(desc_used));
    (desc_used + opt_tokens(&anc.decomposition_summary), compacted)
}

fn compact_hierarchy_to_budget(
    ancestor_chain: &mut [AncestorContextSlice], sibling_tasks: &mut [SiblingTaskSlice], remaining_tokens: usize,
) -> (bool, bool) {
    let (mut ancestors_compacted, mut siblings_compacted) = (false, false);
    let fixed_tokens: usize = ancestor_chain.iter().map(|a| estimate_tokens(&a.title)).sum::<usize>()
        + sibling_tasks.iter().map(|s| estimate_tokens(&s.title) + s.write_scope.iter().map(|w| estimate_tokens(w)).sum::<usize>()).sum::<usize>();
    let mut flex_tokens = remaining_tokens.saturating_sub(fixed_tokens);
    let anc_len = ancestor_chain.len();
    let sib_with_handoff = sibling_tasks.iter().filter(|s| s.handoff_summary.is_some()).count();

    if anc_len > 0 {
        let immediate_idx = anc_len - 1;
        let immediate_budget = if anc_len > 1 || sib_with_handoff > 0 {
            (flex_tokens / 2).max(flex_tokens.min(128)).min((flex_tokens * 60) / 100)
        } else {
            flex_tokens
        };
        let (used, c) = compact_ancestor(&mut ancestor_chain[immediate_idx], immediate_budget, 16);
        ancestors_compacted |= c;
        flex_tokens = flex_tokens.saturating_sub(used);

        if anc_len > 1 {
            let older_pool = if sib_with_handoff > 0 { flex_tokens / 2 } else { flex_tokens };
            let per_older = older_pool / (anc_len - 1);
            for old_anc in &mut ancestor_chain[..immediate_idx] {
                let (old_used, oc) = compact_ancestor(old_anc, per_older, 8);
                ancestors_compacted |= oc;
                flex_tokens = flex_tokens.saturating_sub(old_used);
            }
        }
    }

    if let Some(per_sib) = flex_tokens.checked_div(sib_with_handoff) {
        let sib_cap = per_sib.min(MAX_SIBLING_HANDOFF_TOKENS);
        for sib in sibling_tasks {
            siblings_compacted |= compact_opt_field(&mut sib.handoff_summary, sib_cap);
        }
    }

    (ancestors_compacted, siblings_compacted)
}
