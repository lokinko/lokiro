//! Master Context slicing, layered static/volatile packing, and bounded `ContextPacket` construction.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::model::{
    CompiledChannelSpec, EdgeKind, FileLease, IsolationMode, MasterContextDoc, TaskNode,
    TaskStatus,
};

/// Default token budget enforced when assembling a bounded [`ContextPacket`].
pub const DEFAULT_CONTEXT_TOKEN_BUDGET: usize = 8_192;

/// Maximum tokens kept per sibling `handoff_summary` during context packing.
const MAX_SIBLING_HANDOFF_TOKENS: usize = 160;

/// Per-section estimated token breakdown for a [`ContextPacket`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ContextSectionTokens {
    #[serde(default)]
    pub task_core: usize,
    #[serde(default)]
    pub pinned_docs: usize,
    #[serde(default)]
    pub ancestor_chain: usize,
    #[serde(default)]
    pub upstream_handoffs: usize,
    #[serde(default)]
    pub scoped_docs: usize,
    #[serde(default)]
    pub sibling_tasks: usize,
    #[serde(default)]
    pub leases_and_channels: usize,
}

impl ContextSectionTokens {
    /// Returns `true` when all section token counts are zero.
    pub fn is_zero(&self) -> bool {
        self.total() == 0
    }

    /// Returns the sum of estimated tokens across all context sections.
    pub fn total(&self) -> usize {
        self.task_core
            .saturating_add(self.pinned_docs)
            .saturating_add(self.ancestor_chain)
            .saturating_add(self.upstream_handoffs)
            .saturating_add(self.scoped_docs)
            .saturating_add(self.sibling_tasks)
            .saturating_add(self.leases_and_channels)
    }
}

/// Summary of an ancestor task node in the hierarchy leading down to the current task.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct AncestorContextSlice {
    pub task_id: String,
    pub title: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decomposition_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_conversation_id: Option<String>,
}

/// Summary of a sibling subtask sharing the same parent task.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct SiblingTaskSlice {
    pub task_id: String,
    pub title: String,
    pub status: TaskStatus,
    #[serde(default)]
    pub write_scope: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_summary: Option<String>,
}

/// Summary of a completed upstream predecessor task attached to a [`ContextPacket`].
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct UpstreamHandoffSlice {
    pub task_id: String,
    pub task_title: String,
    pub edge_kind: EdgeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_summary: Option<String>,
}

/// Bounded Master Context and coordination slice delivered to an agent claiming a task.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
pub struct ContextPacket {
    pub workspace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub task_id: String,
    pub task_title: String,
    pub task_description: String,
    pub isolation_mode: IsolationMode,
    #[serde(default)]
    pub write_scope: Vec<String>,
    #[serde(default)]
    pub read_scope: Vec<String>,
    #[serde(default)]
    pub pinned_docs: Vec<MasterContextDoc>,
    #[serde(default)]
    pub scoped_docs: Vec<MasterContextDoc>,
    #[serde(default)]
    pub upstream_handoffs: Vec<UpstreamHandoffSlice>,
    #[serde(default)]
    pub active_leases: Vec<FileLease>,
    #[serde(default)]
    pub visible_channels: Vec<CompiledChannelSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ancestor_chain: Vec<AncestorContextSlice>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sibling_tasks: Vec<SiblingTaskSlice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_context_group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_budget: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stable_prefix_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache_key: Option<String>,
    #[serde(default, skip_serializing_if = "ContextSectionTokens::is_zero")]
    pub section_tokens: ContextSectionTokens,
    pub total_estimated_tokens: usize,
    pub packet_sha256: String,
}

/// Estimates token count using the `ceil(bytes / 4)` heuristic from Spec 01.
pub fn estimate_tokens(text: &str) -> usize {
    text.len().div_ceil(4)
}

/// Deterministically truncates `text` along valid UTF-8 character boundaries so that
/// `estimate_tokens(&result) <= max_tokens`.
pub fn truncate_to_token_budget(text: &str, max_tokens: usize) -> String {
    if max_tokens == 0 || text.is_empty() {
        return String::new();
    }
    let max_bytes = max_tokens.saturating_mul(4);
    if text.len() <= max_bytes {
        return text.to_string();
    }
    if max_bytes <= 3 {
        let mut end = max_bytes.min(text.len());
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        return text[..end].to_string();
    }
    let target = (max_bytes - 3).min(text.len());
    let mut end = target;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let prefix = text[..end].trim_end();
    if prefix.is_empty() {
        text[..end].to_string()
    } else {
        format!("{prefix}...")
    }
}

fn is_prompt_echo_line(lower: &str) -> bool {
    const ECHO_PREFIXES: &[&str] = &[
        "lokiro workspace ",
        "you are executing lokiro",
        "you are performing top-down planning",
        "you are collaborating inside lokiro",
        "workflow execution order:",
        "lokiro mcp server url:",
        "mcp server url:",
        "working directory:",
        "required handoff call:",
        "inherited parent understanding: lokiro workspace",
        "- inherited parent understanding: lokiro workspace",
        "inherited parent understanding: you are executing lokiro",
        "- inherited parent understanding: you are executing lokiro",
    ];
    ECHO_PREFIXES.iter().any(|p| lower.starts_with(p))
}

fn is_prompt_echo_heading(lower: &str) -> bool {
    const ECHO_HEADINGS: &[&str] = &[
        "## master context",
        "## inherited ancestor",
        "## shared sibling plan",
        "## shared sibling execution batch",
        "## shared batch instructions",
        "## workspace architecture",
        "## task",
        "## task-scoped context",
        "## instructions",
        "## upstream handoffs",
        "## recent visible channel messages",
        "### sibling subtask",
    ];
    ECHO_HEADINGS.iter().any(|h| lower.starts_with(h))
}

/// Strips echoed Lokiro prompt boilerplate (such as `"Lokiro Workspace "` or
/// `"You are executing Lokiro"`) from persisted summaries and bounds the cleaned result
/// to at most `max_tokens` (UTF-8 safe).
pub fn sanitize_context_summary(raw: &str, max_tokens: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || max_tokens == 0 {
        return String::new();
    }

    let mut kept_lines: Vec<&str> = Vec::new();
    let mut skipping_echo_section = false;
    let mut prev_blank = false;

    for line in trimmed.lines() {
        let t = line.trim();
        let lower = t.to_ascii_lowercase();

        if t.is_empty() {
            if !skipping_echo_section && !kept_lines.is_empty() && !prev_blank {
                kept_lines.push("");
                prev_blank = true;
            }
            continue;
        }

        if is_prompt_echo_line(&lower) {
            continue;
        }

        if is_prompt_echo_heading(&lower) {
            skipping_echo_section = true;
            continue;
        }

        if skipping_echo_section {
            if t.starts_with("## ") {
                skipping_echo_section = false;
            } else {
                continue;
            }
        }

        kept_lines.push(t);
        prev_blank = false;
    }

    while kept_lines.last().is_some_and(|l| l.is_empty()) {
        kept_lines.pop();
    }

    let cleaned = kept_lines.join("\n");
    if cleaned.trim().is_empty() {
        return String::new();
    }

    truncate_to_token_budget(cleaned.trim(), max_tokens)
}

/// Derives a deterministic `<= 64`-character `prompt_cache_key` (`lokiro:<ws8>:<prefix16>`)
/// from `workspace_id` and `stable_prefix_sha256`.
pub fn derive_prompt_cache_key(workspace_id: &str, stable_prefix_sha256: &str) -> String {
    let ws8: String = workspace_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(8)
        .collect();
    let ws_tag = if ws8.is_empty() { "ws" } else { ws8.as_str() };

    let hex_source = stable_prefix_sha256
        .strip_prefix("sha256:")
        .unwrap_or(stable_prefix_sha256);
    let prefix16: String = hex_source
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(16)
        .collect();
    let prefix_tag = if prefix16.len() == 16 {
        prefix16
    } else {
        let digest = Sha256::digest(format!("{workspace_id}\n{stable_prefix_sha256}").as_bytes());
        format!("{digest:x}")[..16].to_string()
    };

    format!("lokiro:{ws_tag}:{prefix_tag}")
}

/// Renders a [`ContextPacket`] into `(stable_prefix, volatile_delta)` so upstream
/// orchestrators can keep KV-cache prefixes byte-identical while isolating volatile updates.
pub fn render_layered_context_sections(packet: &ContextPacket) -> (String, String) {
    let mut stable_parts = Vec::new();
    stable_parts.push(format!("Lokiro Workspace `{}`", packet.workspace_id));

    let mut pinned_sorted = packet.pinned_docs.clone();
    pinned_sorted.sort_by(|a, b| a.slug.cmp(&b.slug).then_with(|| a.id.cmp(&b.id)));
    let master_body = if pinned_sorted.is_empty() {
        "(No pinned context docs)".to_string()
    } else {
        pinned_sorted
            .iter()
            .map(|d| format!("### {} ({})\n{}", d.title, d.slug, d.content))
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    stable_parts.push(format!("## Master Context\n{master_body}"));

    if !packet.ancestor_chain.is_empty() {
        let anc_lines: Vec<String> = packet
            .ancestor_chain
            .iter()
            .map(|a| format!("- `{}` **{}**: {}", a.task_id, a.title, a.description))
            .collect();
        stable_parts.push(format!(
            "## Inherited Ancestor Context\n{}",
            anc_lines.join("\n")
        ));
    }

    let stable_prefix = stable_parts.join("\n\n");

    let mut volatile_parts = Vec::new();

    let anc_summaries: Vec<String> = packet
        .ancestor_chain
        .iter()
        .filter_map(|a| {
            let clean = a
                .decomposition_summary
                .as_deref()
                .map(|s| sanitize_context_summary(s, 256))
                .filter(|s| !s.is_empty())?;
            Some(format!("- `{}` Understanding: {clean}", a.task_id))
        })
        .collect();
    if !anc_summaries.is_empty() {
        volatile_parts.push(format!(
            "## Ancestor Planning Notes\n{}",
            anc_summaries.join("\n")
        ));
    }

    if !packet.scoped_docs.is_empty() {
        let scoped_body = packet
            .scoped_docs
            .iter()
            .map(|d| format!("### {} ({})\n{}", d.title, d.slug, d.content))
            .collect::<Vec<_>>()
            .join("\n\n");
        volatile_parts.push(format!("## Task-Scoped Context\n{scoped_body}"));
    }

    if !packet.sibling_tasks.is_empty() {
        let sib_lines: Vec<String> = packet
            .sibling_tasks
            .iter()
            .map(|s| {
                let scope = if s.write_scope.is_empty() {
                    "unrestricted".to_string()
                } else {
                    s.write_scope.join(", ")
                };
                let mut line = format!(
                    "- `{}` **{}** [{:?}] (scope: {})",
                    s.task_id, s.title, s.status, scope
                );
                if let Some(ref h) = s.handoff_summary {
                    let clean = sanitize_context_summary(h, MAX_SIBLING_HANDOFF_TOKENS);
                    if !clean.is_empty() {
                        line.push_str(&format!(" — Handoff: {clean}"));
                    }
                }
                line
            })
            .collect();
        volatile_parts.push(format!("## Shared Sibling Plan\n{}", sib_lines.join("\n")));
    }

    if !packet.upstream_handoffs.is_empty() {
        let up_lines: Vec<String> = packet
            .upstream_handoffs
            .iter()
            .map(|u| {
                let mut details = Vec::new();
                if let Some(ref h) = u.handoff_summary {
                    details.push(format!("Handoff: {h}"));
                }
                if let Some(ref d) = u.diff_summary {
                    details.push(format!("Diff: {d}"));
                }
                if details.is_empty() {
                    format!("- `{}` **{}** ({:?})", u.task_id, u.task_title, u.edge_kind)
                } else {
                    format!(
                        "- `{}` **{}** ({:?}): {}",
                        u.task_id,
                        u.task_title,
                        u.edge_kind,
                        details.join(" | ")
                    )
                }
            })
            .collect();
        volatile_parts.push(format!("## Upstream Handoffs\n{}", up_lines.join("\n")));
    }

    if !packet.active_leases.is_empty() || !packet.visible_channels.is_empty() {
        let mut coord_lines = Vec::new();
        for lease in &packet.active_leases {
            coord_lines.push(format!(
                "- Lease `{}` (task `{}`, exclusive={})",
                lease.glob_pattern, lease.task_id, lease.exclusive
            ));
        }
        for ch in &packet.visible_channels {
            coord_lines.push(format!("- Channel `#{}`: {}", ch.name, ch.topic));
        }
        volatile_parts.push(format!(
            "## Active Leases & Channels\n{}",
            coord_lines.join("\n")
        ));
    }

    let run_line = packet
        .run_id
        .as_deref()
        .map(|r| format!("\nRun: `{r}`"))
        .unwrap_or_default();
    let scope_line = if packet.write_scope.is_empty() {
        "unrestricted".to_string()
    } else {
        packet.write_scope.join(", ")
    };
    volatile_parts.push(format!(
        "## Task\nID: `{}`{run_line}\nTitle: {}\nDescription: {}\nWrite Scope: {scope_line}",
        packet.task_id, packet.task_title, packet.task_description
    ));

    (stable_prefix, volatile_parts.join("\n\n"))
}

/// Computes a deterministic 12-character hex SHA-256 prefix for cache keys and fingerprints.
pub fn short_sha256(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    let hex = format!("{digest:x}");
    hex.chars().take(12).collect()
}

/// Truncates `text` to at most `max_chars` Unicode scalar values while preserving head and tail context.
pub fn truncate_text_bounded(text: &str, max_chars: usize) -> String {
    let char_count = text.chars().count();
    if char_count <= max_chars {
        return text.to_string();
    }
    if max_chars <= 32 {
        return text.chars().take(max_chars).collect();
    }

    const MARKER: &str = "\n...[truncated]...\n";
    let marker_chars = MARKER.chars().count();
    if max_chars <= marker_chars + 4 {
        return text.chars().take(max_chars).collect();
    }

    let usable = max_chars - marker_chars;
    let head_chars = ((usable * 70) / 100).max(1);
    let tail_chars = usable.saturating_sub(head_chars);

    let head: String = text.chars().take(head_chars).collect();
    if tail_chars == 0 {
        return format!("{head}{MARKER}");
    }

    let tail_start_char = char_count.saturating_sub(tail_chars);
    let tail: String = text.chars().skip(tail_start_char).collect();
    format!("{head}{MARKER}{tail}")
}

fn estimate_doc_tokens(doc: &MasterContextDoc) -> usize {
    estimate_tokens(&doc.title) + estimate_tokens(&doc.content)
}

fn estimate_ancestor_tokens(anc: &AncestorContextSlice) -> usize {
    estimate_tokens(&anc.title)
        + estimate_tokens(&anc.description)
        + anc
            .decomposition_summary
            .as_deref()
            .map(estimate_tokens)
            .unwrap_or(0)
}

fn estimate_handoff_tokens(h: &UpstreamHandoffSlice) -> usize {
    estimate_tokens(&h.task_title)
        + h.handoff_summary.as_deref().map(estimate_tokens).unwrap_or(0)
        + h.diff_summary.as_deref().map(estimate_tokens).unwrap_or(0)
}

fn estimate_sibling_tokens(sib: &SiblingTaskSlice) -> usize {
    estimate_tokens(&sib.title)
        + sib
            .write_scope
            .iter()
            .map(|s| estimate_tokens(s))
            .sum::<usize>()
        + sib
            .handoff_summary
            .as_deref()
            .map(estimate_tokens)
            .unwrap_or(0)
}

fn estimate_lease_tokens(lease: &FileLease) -> usize {
    estimate_tokens(&lease.glob_pattern)
        + estimate_tokens(&lease.task_id)
        + estimate_tokens(&lease.agent_id)
}

fn estimate_channel_tokens(ch: &CompiledChannelSpec) -> usize {
    estimate_tokens(&ch.name) + estimate_tokens(&ch.topic)
}

const VOLATILE_METADATA_KEYS: &[&str] = &[
    "decomposition_summary",
    "inherited_parent_title",
    "inherited_parent_description",
    "human_supplements",
    "latest_human_supplement",
    "shared_conversation_id",
    "parent_conversation_id",
    "decomposition_conversation_id",
    "shared_conversation_provider",
    "shared_conversation_transport",
    "shared_context_group",
    "sibling_task_ids",
    "fallback_full_prompt",
    "model",
    "effort",
    "connector_profile_id",
    "runtime_hint",
    "decomposed_by",
    "case_index",
    "shared_conversation",
    "shared_conversation_mode",
    "conversation_title",
    "conversation_tags",
];

fn semantic_metadata_text(metadata: &serde_json::Value) -> String {
    match metadata {
        serde_json::Value::Object(map) => {
            let filtered: serde_json::Map<String, serde_json::Value> = map
                .iter()
                .filter(|(k, _)| !VOLATILE_METADATA_KEYS.contains(&k.as_str()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            if filtered.is_empty() {
                String::new()
            } else {
                serde_json::Value::Object(filtered).to_string().to_lowercase()
            }
        }
        serde_json::Value::Null => String::new(),
        other => other.to_string().to_lowercase(),
    }
}

/// Scores a non-pinned [`MasterContextDoc`] against a [`TaskNode`]'s scopes, explicit doc IDs, and metadata.
pub fn score_doc_relevance(doc: &MasterContextDoc, task: &TaskNode) -> i32 {
    let mut score = 0i32;

    if task.context_doc_ids.iter().any(|id| id == &doc.id) {
        score += 100;
    }

    let metadata_text = semantic_metadata_text(&task.metadata);
    let title_desc_lower = format!("{} {}", task.title, task.description).to_lowercase();

    for raw_tag in &doc.tags {
        let tag = raw_tag.trim().to_lowercase();
        if tag.is_empty() {
            continue;
        }
        let matches_scope = task
            .write_scope
            .iter()
            .chain(task.read_scope.iter())
            .any(|scope| {
                let s = scope.trim().to_lowercase();
                s.contains(&tag)
                    || tag.contains(s.trim_matches('*')) && !s.trim_matches('*').is_empty()
            });
        let matches_meta = metadata_text.contains(&tag) || title_desc_lower.contains(&tag);
        if matches_scope || matches_meta {
            score += 50;
        }
    }

    score
}

/// Returns sorted doc IDs for a task's scoped (non-pinned) relevant docs.
pub fn select_relevant_doc_ids(docs: &[MasterContextDoc], task: &TaskNode) -> Vec<String> {
    let mut ids: BTreeSet<String> = task.context_doc_ids.iter().cloned().collect();
    for doc in docs {
        if !doc.pinned && score_doc_relevance(doc, task) > 0 {
            ids.insert(doc.id.clone());
        }
    }
    ids.into_iter().collect()
}

/// Builds a deterministic, full-section token-budgeted [`ContextPacket`] for a task.
pub fn build_context_packet(
    task: &TaskNode,
    run_id: Option<&str>,
    all_docs: &[MasterContextDoc],
    mut upstream_handoffs: Vec<UpstreamHandoffSlice>,
    mut active_leases: Vec<FileLease>,
    mut visible_channels: Vec<CompiledChannelSpec>,
    token_budget: Option<usize>,
) -> ContextPacket {
    let mut pinned_docs: Vec<MasterContextDoc> = all_docs
        .iter()
        .filter(|d| d.pinned)
        .cloned()
        .collect();
    pinned_docs.sort_by(|a, b| a.slug.cmp(&b.slug).then_with(|| a.id.cmp(&b.id)));

    let mut candidates: Vec<(i32, MasterContextDoc)> = all_docs
        .iter()
        .filter(|d| !d.pinned)
        .filter_map(|d| {
            let score = score_doc_relevance(d, task);
            if score > 0 {
                Some((score, d.clone()))
            } else {
                None
            }
        })
        .collect();
    candidates.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.slug.cmp(&b.1.slug))
            .then_with(|| a.1.id.cmp(&b.1.id))
    });
    let scoped_docs: Vec<MasterContextDoc> = candidates.into_iter().map(|(_, doc)| doc).collect();

    upstream_handoffs.sort_by(|a, b| a.task_id.cmp(&b.task_id));
    active_leases
        .sort_by(|a, b| a.glob_pattern.cmp(&b.glob_pattern).then_with(|| a.id.cmp(&b.id)));
    visible_channels.sort_by(|a, b| a.name.cmp(&b.name));

    let mut packet = ContextPacket {
        workspace_id: task.workspace_id.clone(),
        run_id: run_id.map(ToOwned::to_owned),
        task_id: task.id.clone(),
        task_title: task.title.clone(),
        task_description: task.description.clone(),
        isolation_mode: task.isolation_mode,
        write_scope: task.write_scope.clone(),
        read_scope: task.read_scope.clone(),
        pinned_docs,
        scoped_docs,
        upstream_handoffs,
        active_leases,
        visible_channels,
        ancestor_chain: Vec::new(),
        sibling_tasks: Vec::new(),
        shared_conversation_id: None,
        shared_context_group: None,
        token_budget,
        stable_prefix_sha256: None,
        prompt_cache_key: None,
        section_tokens: ContextSectionTokens::default(),
        total_estimated_tokens: 0,
        packet_sha256: String::new(),
    };

    packet.enforce_section_budget(token_budget.unwrap_or(DEFAULT_CONTEXT_TOKEN_BUDGET));
    packet.recompute_sha256();
    packet
}

#[derive(Serialize)]
struct StablePrefixHashPayload<'a> {
    workspace_id: &'a str,
    pinned_docs: Vec<(&'a str, &'a str, &'a str, &'a str)>,
    ancestors: Vec<(&'a str, &'a str, &'a str)>,
}

impl ContextPacket {
    /// Computes the deterministic SHA-256 hash of the cache-stable prefix ONLY:
    /// `workspace_id`, sorted `pinned_docs`, and immutable ancestor `task_id/title/description`.
    /// Excludes `run_id`, `active_leases`, `visible_channels`, `scoped_docs`, `upstream_handoffs`,
    /// and real-time `sibling_tasks` status/handoff summaries.
    pub fn compute_stable_prefix_sha256(&self) -> String {
        let mut pinned_refs: Vec<&MasterContextDoc> = self.pinned_docs.iter().collect();
        pinned_refs.sort_by(|a, b| a.slug.cmp(&b.slug).then_with(|| a.id.cmp(&b.id)));

        let payload = StablePrefixHashPayload {
            workspace_id: &self.workspace_id,
            pinned_docs: pinned_refs
                .into_iter()
                .map(|d| (d.id.as_str(), d.slug.as_str(), d.title.as_str(), d.content.as_str()))
                .collect(),
            ancestors: self
                .ancestor_chain
                .iter()
                .map(|a| (a.task_id.as_str(), a.title.as_str(), a.description.as_str()))
                .collect(),
        };
        let bytes = serde_json::to_vec(&payload).unwrap_or_default();
        let digest = Sha256::digest(&bytes);
        format!("sha256:{digest:x}")
    }

    /// Recomputes `stable_prefix_sha256`, `prompt_cache_key`, and `packet_sha256` deterministically.
    pub fn recompute_sha256(&mut self) {
        let stable_sha = self.compute_stable_prefix_sha256();
        let cache_key = derive_prompt_cache_key(&self.workspace_id, &stable_sha);
        self.stable_prefix_sha256 = Some(stable_sha);
        self.prompt_cache_key = Some(cache_key);

        self.packet_sha256.clear();
        let bytes = serde_json::to_vec(self).unwrap_or_default();
        let digest = Sha256::digest(&bytes);
        self.packet_sha256 = format!("sha256:{digest:x}");
    }

    /// Enforces the hard token budget across all context sections in priority order:
    /// Task Core -> Pinned Docs -> Immutable Ancestors -> Upstream Handoffs ->
    /// Scoped Docs -> Compact Sibling Summaries -> Active Leases & Channels.
    fn enforce_section_budget(&mut self, budget: usize) {
        let mut remaining = budget;
        let mut sections = ContextSectionTokens::default();

        // 0. Task core (title + description)
        if estimate_tokens(&self.task_title) > remaining {
            self.task_title = truncate_to_token_budget(&self.task_title, remaining);
        }
        let title_tok = estimate_tokens(&self.task_title);
        remaining = remaining.saturating_sub(title_tok);

        if estimate_tokens(&self.task_description) > remaining {
            self.task_description = truncate_to_token_budget(&self.task_description, remaining);
        }
        let desc_tok = estimate_tokens(&self.task_description);
        remaining = remaining.saturating_sub(desc_tok);
        sections.task_core = title_tok + desc_tok;

        // 1. Pinned docs (sorted by slug, id)
        self.pinned_docs
            .sort_by(|a, b| a.slug.cmp(&b.slug).then_with(|| a.id.cmp(&b.id)));
        let mut kept_pinned = Vec::new();
        for mut doc in std::mem::take(&mut self.pinned_docs) {
            if remaining == 0 {
                break;
            }
            let full_tok = estimate_doc_tokens(&doc);
            if full_tok <= remaining {
                remaining -= full_tok;
                sections.pinned_docs += full_tok;
                kept_pinned.push(doc);
            } else {
                if estimate_tokens(&doc.title) > remaining {
                    doc.title = truncate_to_token_budget(&doc.title, remaining);
                }
                let t_tok = estimate_tokens(&doc.title);
                let content_budget = remaining.saturating_sub(t_tok);
                doc.content = truncate_to_token_budget(&doc.content, content_budget);
                let used = t_tok + estimate_tokens(&doc.content);
                if used > 0 && used <= remaining {
                    remaining -= used;
                    sections.pinned_docs += used;
                    kept_pinned.push(doc);
                }
                break;
            }
        }
        self.pinned_docs = kept_pinned;

        // 2. Immutable ancestor chain (preserves task_id/title/description before summary)
        let mut kept_ancestors = Vec::new();
        for mut anc in std::mem::take(&mut self.ancestor_chain) {
            if remaining == 0 {
                break;
            }
            anc.decomposition_summary = anc
                .decomposition_summary
                .as_deref()
                .map(|s| sanitize_context_summary(s, remaining))
                .filter(|s| !s.is_empty());

            let full_tok = estimate_ancestor_tokens(&anc);
            if full_tok <= remaining {
                remaining -= full_tok;
                sections.ancestor_chain += full_tok;
                kept_ancestors.push(anc);
            } else {
                if estimate_tokens(&anc.title) > remaining {
                    anc.title = truncate_to_token_budget(&anc.title, remaining);
                }
                let t_tok = estimate_tokens(&anc.title);
                let mut avail = remaining.saturating_sub(t_tok);
                if estimate_tokens(&anc.description) > avail {
                    anc.description = truncate_to_token_budget(&anc.description, avail);
                }
                let d_tok = estimate_tokens(&anc.description);
                avail = avail.saturating_sub(d_tok);
                anc.decomposition_summary = anc.decomposition_summary.and_then(|s| {
                    if avail == 0 {
                        None
                    } else {
                        let t = truncate_to_token_budget(&s, avail);
                        (!t.is_empty()).then_some(t)
                    }
                });
                let s_tok = anc
                    .decomposition_summary
                    .as_deref()
                    .map(estimate_tokens)
                    .unwrap_or(0);
                let used = t_tok + d_tok + s_tok;
                if used > 0 && used <= remaining {
                    remaining -= used;
                    sections.ancestor_chain += used;
                    kept_ancestors.push(anc);
                }
                break;
            }
        }
        self.ancestor_chain = kept_ancestors;

        // 3. Upstream handoffs (sorted by task_id)
        self.upstream_handoffs.sort_by(|a, b| a.task_id.cmp(&b.task_id));
        let mut kept_handoffs = Vec::new();
        for mut h in std::mem::take(&mut self.upstream_handoffs) {
            if remaining == 0 {
                break;
            }
            h.handoff_summary = h
                .handoff_summary
                .as_deref()
                .map(|s| sanitize_context_summary(s, remaining))
                .filter(|s| !s.is_empty());

            let full_tok = estimate_handoff_tokens(&h);
            if full_tok <= remaining {
                remaining -= full_tok;
                sections.upstream_handoffs += full_tok;
                kept_handoffs.push(h);
            } else {
                if estimate_tokens(&h.task_title) > remaining {
                    h.task_title = truncate_to_token_budget(&h.task_title, remaining);
                }
                let t_tok = estimate_tokens(&h.task_title);
                let mut avail = remaining.saturating_sub(t_tok);
                h.handoff_summary = h.handoff_summary.and_then(|s| {
                    if avail == 0 {
                        None
                    } else {
                        let t = truncate_to_token_budget(&s, avail);
                        (!t.is_empty()).then_some(t)
                    }
                });
                let hs_tok = h
                    .handoff_summary
                    .as_deref()
                    .map(estimate_tokens)
                    .unwrap_or(0);
                avail = avail.saturating_sub(hs_tok);
                h.diff_summary = h.diff_summary.and_then(|d| {
                    if avail == 0 {
                        None
                    } else {
                        let t = truncate_to_token_budget(&d, avail);
                        (!t.is_empty()).then_some(t)
                    }
                });
                let ds_tok = h.diff_summary.as_deref().map(estimate_tokens).unwrap_or(0);
                let used = t_tok + hs_tok + ds_tok;
                if used > 0 && used <= remaining {
                    remaining -= used;
                    sections.upstream_handoffs += used;
                    kept_handoffs.push(h);
                }
                break;
            }
        }
        self.upstream_handoffs = kept_handoffs;

        // 4. Scoped docs (already sorted by relevance score desc, slug asc, id asc)
        let mut kept_scoped = Vec::new();
        for mut doc in std::mem::take(&mut self.scoped_docs) {
            if remaining == 0 {
                break;
            }
            let full_tok = estimate_doc_tokens(&doc);
            if full_tok <= remaining {
                remaining -= full_tok;
                sections.scoped_docs += full_tok;
                kept_scoped.push(doc);
            } else if kept_scoped.is_empty() {
                let t_tok = estimate_tokens(&doc.title);
                if remaining > t_tok + 4 {
                    let content_budget = remaining - t_tok;
                    doc.content = truncate_to_token_budget(&doc.content, content_budget);
                    let used = t_tok + estimate_tokens(&doc.content);
                    if used > 0 && used <= remaining {
                        remaining -= used;
                        sections.scoped_docs += used;
                        kept_scoped.push(doc);
                    }
                }
            }
        }
        self.scoped_docs = kept_scoped;

        // 5. Compact sibling task summaries (sorted by task_id)
        self.sibling_tasks.sort_by(|a, b| a.task_id.cmp(&b.task_id));
        let mut kept_siblings = Vec::new();
        for mut sib in std::mem::take(&mut self.sibling_tasks) {
            if remaining == 0 {
                break;
            }
            sib.handoff_summary = sib
                .handoff_summary
                .as_deref()
                .map(|s| sanitize_context_summary(s, MAX_SIBLING_HANDOFF_TOKENS.min(remaining)))
                .filter(|s| !s.is_empty());

            let full_tok = estimate_sibling_tokens(&sib);
            if full_tok <= remaining {
                remaining -= full_tok;
                sections.sibling_tasks += full_tok;
                kept_siblings.push(sib);
            } else {
                let title_tok = estimate_tokens(&sib.title);
                if title_tok > remaining {
                    break;
                }
                let mut avail = remaining - title_tok;
                let mut kept_scopes = Vec::new();
                for sc in std::mem::take(&mut sib.write_scope) {
                    let sc_tok = estimate_tokens(&sc);
                    if sc_tok <= avail {
                        avail -= sc_tok;
                        kept_scopes.push(sc);
                    }
                }
                sib.write_scope = kept_scopes;
                sib.handoff_summary = sib.handoff_summary.and_then(|s| {
                    if avail == 0 {
                        None
                    } else {
                        let t = truncate_to_token_budget(&s, avail);
                        (!t.is_empty()).then_some(t)
                    }
                });
                let used = estimate_sibling_tokens(&sib);
                if used <= remaining {
                    remaining -= used;
                    sections.sibling_tasks += used;
                    kept_siblings.push(sib);
                }
                if remaining == 0 {
                    break;
                }
            }
        }
        self.sibling_tasks = kept_siblings;

        // 6. Active leases & visible channels
        self.active_leases
            .sort_by(|a, b| a.glob_pattern.cmp(&b.glob_pattern).then_with(|| a.id.cmp(&b.id)));
        let mut kept_leases = Vec::new();
        for lease in std::mem::take(&mut self.active_leases) {
            let tok = estimate_lease_tokens(&lease);
            if tok <= remaining {
                remaining -= tok;
                sections.leases_and_channels += tok;
                kept_leases.push(lease);
            }
        }
        self.active_leases = kept_leases;

        self.visible_channels.sort_by(|a, b| a.name.cmp(&b.name));
        let mut kept_channels = Vec::new();
        for ch in std::mem::take(&mut self.visible_channels) {
            let tok = estimate_channel_tokens(&ch);
            if tok <= remaining {
                remaining -= tok;
                sections.leases_and_channels += tok;
                kept_channels.push(ch);
            }
        }
        self.visible_channels = kept_channels;

        self.section_tokens = sections;
        self.total_estimated_tokens = self.section_tokens.total();
    }

    /// Attaches ancestor context, sibling task summaries, and shared conversation metadata,
    /// enforcing the full-section token budget and recomputing hashes and cache keys.
    pub fn with_hierarchy(
        self,
        ancestor_chain: Vec<AncestorContextSlice>,
        sibling_tasks: Vec<SiblingTaskSlice>,
        shared_conversation_id: Option<String>,
        shared_context_group: Option<String>,
    ) -> Self {
        self.with_hierarchy_internal(
            ancestor_chain,
            sibling_tasks,
            shared_conversation_id,
            shared_context_group,
            None,
        )
    }

    /// Attaches ancestor context, sibling task summaries, and shared conversation metadata
    /// while deduplicating handoffs and compacting verbose fields to stay within `token_budget`.
    pub fn with_hierarchy_budgeted(
        self,
        ancestor_chain: Vec<AncestorContextSlice>,
        sibling_tasks: Vec<SiblingTaskSlice>,
        shared_conversation_id: Option<String>,
        shared_context_group: Option<String>,
        token_budget: Option<usize>,
    ) -> Self {
        let budget = token_budget.unwrap_or(DEFAULT_CONTEXT_TOKEN_BUDGET);
        self.with_hierarchy_internal(
            ancestor_chain,
            sibling_tasks,
            shared_conversation_id,
            shared_context_group,
            Some(budget),
        )
    }

    fn with_hierarchy_internal(
        mut self,
        mut ancestor_chain: Vec<AncestorContextSlice>,
        mut sibling_tasks: Vec<SiblingTaskSlice>,
        shared_conversation_id: Option<String>,
        shared_context_group: Option<String>,
        budget: Option<usize>,
    ) -> Self {
        sibling_tasks.sort_by(|a, b| a.task_id.cmp(&b.task_id));

        for sib in &mut sibling_tasks {
            let already_in_upstream = self
                .upstream_handoffs
                .iter()
                .any(|u| u.task_id == sib.task_id && u.handoff_summary.is_some());
            if already_in_upstream {
                sib.handoff_summary = None;
            }
        }

        if let Some(max_budget) = budget {
            let raw_hierarchy_tokens = estimate_hierarchy_tokens(&ancestor_chain, &sibling_tasks);
            if self.total_estimated_tokens.saturating_add(raw_hierarchy_tokens) > max_budget {
                let remaining = max_budget.saturating_sub(self.total_estimated_tokens);
                compact_hierarchy_to_budget(&mut ancestor_chain, &mut sibling_tasks, remaining);
            }
        }

        self.ancestor_chain = ancestor_chain;
        self.sibling_tasks = sibling_tasks;
        self.shared_conversation_id = shared_conversation_id;
        self.shared_context_group = shared_context_group;

        let effective_budget = budget
            .or(self.token_budget)
            .unwrap_or(DEFAULT_CONTEXT_TOKEN_BUDGET);
        self.enforce_section_budget(effective_budget);
        self.recompute_sha256();
        self
    }
}

fn estimate_hierarchy_tokens(
    ancestor_chain: &[AncestorContextSlice],
    sibling_tasks: &[SiblingTaskSlice],
) -> usize {
    let mut total = 0usize;
    for anc in ancestor_chain {
        total += estimate_tokens(&anc.title) + estimate_tokens(&anc.description);
        if let Some(summary) = &anc.decomposition_summary {
            total += estimate_tokens(summary);
        }
    }
    for sib in sibling_tasks {
        total += estimate_tokens(&sib.title);
        if let Some(summary) = &sib.handoff_summary {
            total += estimate_tokens(summary);
        }
    }
    total
}

fn compact_hierarchy_to_budget(
    ancestor_chain: &mut [AncestorContextSlice],
    sibling_tasks: &mut [SiblingTaskSlice],
    remaining_tokens: usize,
) {
    let title_tokens: usize = ancestor_chain
        .iter()
        .map(|a| estimate_tokens(&a.title))
        .sum::<usize>()
        + sibling_tasks
            .iter()
            .map(|s| estimate_tokens(&s.title))
            .sum::<usize>();

    let mut flex_tokens = remaining_tokens.saturating_sub(title_tokens);
    let anc_len = ancestor_chain.len();

    // Reserve budget preferentially for the immediate parent (last ancestor).
    if anc_len > 0 {
        let immediate_idx = anc_len - 1;
        let immediate_budget = (flex_tokens / 2).max(flex_tokens.min(256));
        let immediate_chars = immediate_budget.saturating_mul(4);
        let anc = &mut ancestor_chain[immediate_idx];
        let desc_chars = (immediate_chars / 2).max(64.min(immediate_chars));
        if anc.description.chars().count() > desc_chars {
            anc.description = truncate_text_bounded(&anc.description, desc_chars);
        }
        if let Some(ref mut sum) = anc.decomposition_summary {
            let sum_chars = immediate_chars.saturating_sub(anc.description.chars().count());
            if sum.chars().count() > sum_chars {
                *sum = truncate_text_bounded(sum, sum_chars);
            }
        }
        let used = estimate_tokens(&anc.description)
            + anc
                .decomposition_summary
                .as_deref()
                .map_or(0, estimate_tokens);
        flex_tokens = flex_tokens.saturating_sub(used);

        // Older ancestors get tighter slices.
        if anc_len > 1 {
            let per_older_tokens = (flex_tokens / 2) / (anc_len - 1);
            let per_older_chars = per_older_tokens.saturating_mul(4);
            for old_anc in &mut ancestor_chain[..immediate_idx] {
                let d_chars = (per_older_chars / 2).max(32.min(per_older_chars));
                if old_anc.description.chars().count() > d_chars {
                    old_anc.description = truncate_text_bounded(&old_anc.description, d_chars);
                }
                if let Some(ref mut sum) = old_anc.decomposition_summary {
                    let s_chars = per_older_chars.saturating_sub(old_anc.description.chars().count());
                    if s_chars == 0 {
                        old_anc.decomposition_summary = None;
                    } else if sum.chars().count() > s_chars {
                        *sum = truncate_text_bounded(sum, s_chars);
                    }
                }
                let old_used = estimate_tokens(&old_anc.description)
                    + old_anc
                        .decomposition_summary
                        .as_deref()
                        .map_or(0, estimate_tokens);
                flex_tokens = flex_tokens.saturating_sub(old_used);
            }
        }
    }

    let sib_with_handoff: usize = sibling_tasks
        .iter()
        .filter(|s| s.handoff_summary.is_some())
        .count();
    if sib_with_handoff > 0 {
        let per_sib_chars = (flex_tokens / sib_with_handoff).saturating_mul(4);
        for sib in sibling_tasks {
            if let Some(ref mut sum) = sib.handoff_summary {
                if per_sib_chars == 0 {
                    sib.handoff_summary = None;
                } else if sum.chars().count() > per_sib_chars {
                    *sum = truncate_text_bounded(sum, per_sib_chars);
                }
            }
        }
    }
}
