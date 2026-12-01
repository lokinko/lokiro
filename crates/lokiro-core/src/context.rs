//! Master Context slicing and bounded `ContextPacket` construction.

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
    pub total_estimated_tokens: usize,
    pub packet_sha256: String,
}

/// Estimates token count using the `ceil(bytes / 4)` heuristic from Spec 01.
pub fn estimate_tokens(text: &str) -> usize {
    text.len().div_ceil(4)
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
                s.contains(&tag) || tag.contains(s.trim_matches('*')) && !s.trim_matches('*').is_empty()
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

/// Builds a deterministic, token-budgeted [`ContextPacket`] for a task.
pub fn build_context_packet(
    task: &TaskNode,
    run_id: Option<&str>,
    all_docs: &[MasterContextDoc],
    mut upstream_handoffs: Vec<UpstreamHandoffSlice>,
    mut active_leases: Vec<FileLease>,
    mut visible_channels: Vec<CompiledChannelSpec>,
    token_budget: Option<usize>,
) -> ContextPacket {
    let budget = token_budget.unwrap_or(DEFAULT_CONTEXT_TOKEN_BUDGET);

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

    let mut used_tokens: usize = estimate_tokens(&task.title) + estimate_tokens(&task.description);
    for doc in &pinned_docs {
        used_tokens += estimate_doc_tokens(doc);
    }
    for h in &upstream_handoffs {
        if let Some(s) = &h.handoff_summary {
            used_tokens += estimate_tokens(s);
        }
        if let Some(d) = &h.diff_summary {
            used_tokens += estimate_tokens(d);
        }
    }

    let mut scoped_docs = Vec::new();
    for (_, doc) in candidates {
        let doc_tokens = estimate_doc_tokens(&doc);
        if used_tokens + doc_tokens <= budget {
            used_tokens += doc_tokens;
            scoped_docs.push(doc);
        }
    }

    upstream_handoffs.sort_by(|a, b| a.task_id.cmp(&b.task_id));
    active_leases.sort_by(|a, b| a.glob_pattern.cmp(&b.glob_pattern).then_with(|| a.id.cmp(&b.id)));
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
        total_estimated_tokens: used_tokens,
        packet_sha256: String::new(),
    };

    packet.recompute_sha256();
    packet
}

impl ContextPacket {
    /// Recomputes `packet_sha256` deterministically from the serialized packet payload.
    pub fn recompute_sha256(&mut self) {
        self.packet_sha256.clear();
        let bytes = serde_json::to_vec(self).unwrap_or_default();
        let digest = Sha256::digest(&bytes);
        self.packet_sha256 = format!("sha256:{digest:x}");
    }

    /// Attaches ancestor context, sibling task summaries, and shared conversation metadata,
    /// updating `total_estimated_tokens` and recomputing `packet_sha256`.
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

        self.total_estimated_tokens += estimate_hierarchy_tokens(&ancestor_chain, &sibling_tasks);
        self.ancestor_chain = ancestor_chain;
        self.sibling_tasks = sibling_tasks;
        self.shared_conversation_id = shared_conversation_id;
        self.shared_context_group = shared_context_group;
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
