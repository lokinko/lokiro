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

fn estimate_doc_tokens(doc: &MasterContextDoc) -> usize {
    estimate_tokens(&doc.title) + estimate_tokens(&doc.content)
}

/// Scores a non-pinned [`MasterContextDoc`] against a [`TaskNode`]'s scopes, explicit doc IDs, and metadata.
pub fn score_doc_relevance(doc: &MasterContextDoc, task: &TaskNode) -> i32 {
    let mut score = 0i32;

    if task.context_doc_ids.iter().any(|id| id == &doc.id) {
        score += 100;
    }

    let metadata_text = task.metadata.to_string().to_lowercase();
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
        mut self,
        ancestor_chain: Vec<AncestorContextSlice>,
        mut sibling_tasks: Vec<SiblingTaskSlice>,
        shared_conversation_id: Option<String>,
        shared_context_group: Option<String>,
    ) -> Self {
        sibling_tasks.sort_by(|a, b| a.task_id.cmp(&b.task_id));

        for anc in &ancestor_chain {
            self.total_estimated_tokens +=
                estimate_tokens(&anc.title) + estimate_tokens(&anc.description);
            if let Some(summary) = &anc.decomposition_summary {
                self.total_estimated_tokens += estimate_tokens(summary);
            }
        }
        for sib in &sibling_tasks {
            self.total_estimated_tokens += estimate_tokens(&sib.title);
            if let Some(summary) = &sib.handoff_summary {
                self.total_estimated_tokens += estimate_tokens(summary);
            }
        }

        self.ancestor_chain = ancestor_chain;
        self.sibling_tasks = sibling_tasks;
        self.shared_conversation_id = shared_conversation_id;
        self.shared_context_group = shared_context_group;
        self.recompute_sha256();
        self
    }
}
