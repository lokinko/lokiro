//! Background orchestrator loop, lease TTL reaper, approval bridge relay, and mock worker dispatcher.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::sync::{Semaphore, broadcast, mpsc};
use tokio::task::{JoinHandle, JoinSet};
use uuid::Uuid;

use lokiro_core::{
    AgentInfo, AgentProvider, AgentStatus, AgentTransport, AncestorContextSlice, ApprovalKind,
    ApprovalPolicy, ApprovalRequest, ApprovalStatus, AuditEvent, CompileOptions, CompiledPlan,
    DiscussionChannel, DiscussionMessage, EdgeKind, IsolationMode, LlmUsageRecord, LlmUsageStats,
    LokiroError, LokiroResult, MAX_CHILDREN_PER_PARENT, MasterContextDoc, PatchStatus,
    ReasoningEffort, SenderType, SiblingTaskSlice, TaskAuthorType, TaskEdge, TaskNode, TaskStatus,
    UpstreamHandoffSlice, build_context_packet, compile_workflow_with_docs,
    compiler::scopes_overlap, default_context_window, estimate_tokens,
    policy::{allowed_channels, allowed_peers}, short_sha256, truncate_text_bounded,
};
use lokiro_store::{
    CreateSubtaskInput, PendingWorktreeMergeRecord, RunDispatchMode, RunRuntimeState, RuntimeJob,
    RuntimeJobKind, RuntimeJobStatus, SharedSessionRecord, TaskUpdatePatch,
    WorktreeConflictStatus, WorktreeMergeConflictRecord,
};
use lokiro_runtime::{
    AdapterEvent, AntigravityCliAdapter, AntigravityConnector, AntigravityConversationAdapter,
    ApprovalBridge, BoxFuture, CodexApiAdapter, CodexAppServerAdapter, CodexExecAdapter,
    ConversationTurn, DEFAULT_ANTIGRAVITY_MODEL, DEFAULT_CODEX_API_MODEL, DEFAULT_GEMINI_MODEL,
    ExecutionContext, GeminiApiAdapter, MergeConflictDetails, MergeWorktreeOutcome,
    MockAgentAdapter, MockAgentConfig, MockRuntimeCallbacks, RuntimeAdapter, SessionContinuation,
    WorktreeInfo, find_antigravity_model_preset, find_binary_in_path, resolve_git_binary,
    short_id,
};

use crate::state::{
    AppState, OrchestratorCommand, OrchestratorModelOverride, PendingWorktreeMerge,
    SharedConversationSession,
};

/// Default interval for sweeping expired file leases and running the recovery watchdog (15 seconds).
pub const LEASE_REAPER_INTERVAL: Duration = Duration::from_secs(15);

/// Maximum number of concurrent top-down task decompositions across branches/batches (`< 16`).
pub const MAX_PARALLEL_DECOMPOSES: usize = 8;

/// Maximum automatic crash/error recovery attempts per task/job before failing cleanly.
pub const MAX_RECOVERY_ATTEMPTS: u32 = 2;

const MAX_STORED_TURN_CHARS: usize = 6_000;
const MAX_SESSION_HISTORY_TOKENS: usize = 24_000;
#[allow(dead_code)]
const MAX_ANCESTOR_SUMMARY_CHARS: usize = 1_500;
const MAX_HANDOFF_PROMPT_CHARS: usize = 2_000;
const MAX_CHANNEL_MSG_CHARS: usize = 800;

/// Summary returned by startup and on-demand crash/error recovery.
#[derive(Debug, Clone, Default, Serialize)]
pub struct RecoveryReport {
    pub recovered_runs: usize,
    pub reattached_decomposes: usize,
    pub finalized_decomposes: usize,
    pub retried_decomposes: usize,
    pub failed_decomposes: usize,
    pub reattached_steps: usize,
    pub reset_steps: usize,
    pub completed_empty_runs: usize,
    pub expired_approvals: usize,
}

impl RecoveryReport {
    fn has_activity(&self) -> bool {
        self.reattached_decomposes > 0
            || self.finalized_decomposes > 0
            || self.retried_decomposes > 0
            || self.failed_decomposes > 0
            || self.reattached_steps > 0
            || self.reset_steps > 0
            || self.completed_empty_runs > 0
            || self.expired_approvals > 0
    }
}

async fn ensure_run_runtime_state(
    store: &lokiro_store::Store,
    run_id: &str,
    workspace_id: &str,
    dispatch_mode: RunDispatchMode,
) -> LokiroResult<RunRuntimeState> {
    if let Some(mut existing) = store.get_run_runtime_state(run_id).await? {
        if existing.dispatch_mode != dispatch_mode && dispatch_mode != RunDispatchMode::None {
            existing.dispatch_mode = dispatch_mode;
            existing.updated_at = Utc::now();
            return store.upsert_run_runtime_state(existing).await;
        }
        return Ok(existing);
    }
    store
        .upsert_run_runtime_state(RunRuntimeState {
            run_id: run_id.to_string(),
            workspace_id: workspace_id.to_string(),
            dispatch_mode,
            decomposing: false,
            override_provider: None,
            override_model: None,
            override_effort: None,
            recovery_attempts: 0,
            last_error: None,
            updated_at: Utc::now(),
        })
        .await
}

async fn run_dispatch_mode(store: &lokiro_store::Store, run_id: &str) -> RunDispatchMode {
    store
        .get_run_runtime_state(run_id)
        .await
        .ok()
        .flatten()
        .map(|s| s.dispatch_mode)
        .unwrap_or(RunDispatchMode::None)
}

async fn run_model_override(
    store: &lokiro_store::Store,
    run_id: &str,
) -> Option<OrchestratorModelOverride> {
    let rt = store.get_run_runtime_state(run_id).await.ok().flatten()?;
    if rt.override_provider.is_some()
        || rt.override_model.is_some()
        || rt.override_effort.is_some()
    {
        Some(OrchestratorModelOverride {
            provider: rt.override_provider,
            model: rt.override_model,
            effort: rt.override_effort,
        })
    } else {
        None
    }
}

async fn is_run_decomposing(store: &lokiro_store::Store, run_id: &str) -> bool {
    store
        .get_run_runtime_state(run_id)
        .await
        .ok()
        .flatten()
        .is_some_and(|s| s.decomposing)
}

async fn persist_pending_worktree_merge(
    store: &lokiro_store::Store,
    item: &PendingWorktreeMerge,
) -> LokiroResult<()> {
    store
        .upsert_pending_worktree_merge(PendingWorktreeMergeRecord {
            run_id: item.run_id.clone(),
            task_id: item.task_id.clone(),
            repo_root: item.worktree.repo_root.to_string_lossy().to_string(),
            worktree_path: item.worktree.worktree_path.to_string_lossy().to_string(),
            branch: item.worktree.branch.clone(),
            target_branch: item.target_branch.clone(),
            created_at: Utc::now(),
        })
        .await
}

fn record_to_pending_merge(rec: PendingWorktreeMergeRecord) -> PendingWorktreeMerge {
    PendingWorktreeMerge {
        worktree: WorktreeInfo {
            repo_root: std::path::PathBuf::from(rec.repo_root),
            worktree_path: std::path::PathBuf::from(rec.worktree_path),
            branch: rec.branch,
            base_ref: rec.target_branch.clone(),
        },
        target_branch: rec.target_branch,
        run_id: rec.run_id,
        task_id: rec.task_id,
    }
}

async fn take_pending_worktree_merge_item(
    store: &lokiro_store::Store,
    run_id: &str,
    task_id: &str,
) -> Option<PendingWorktreeMerge> {
    store
        .take_pending_worktree_merge(run_id, task_id)
        .await
        .ok()
        .flatten()
        .map(record_to_pending_merge)
}

async fn take_all_pending_worktree_merges_items(
    store: &lokiro_store::Store,
    run_id: &str,
) -> Vec<PendingWorktreeMerge> {
    store
        .take_all_pending_worktree_merges_for_run(run_id)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(record_to_pending_merge)
        .collect()
}

fn workspace_shared_scope(workspace_id: &str, run_id: Option<&str>) -> String {
    AppState::workspace_session_scope(workspace_id, run_id)
}

async fn load_workspace_shared_session(
    store: &lokiro_store::Store,
    workspace_id: &str,
    run_id: Option<&str>,
    parent_task_id: &str,
) -> Option<SharedConversationSession> {
    if let Some(rid) = run_id {
        let namespaced = workspace_shared_scope(workspace_id, Some(rid));
        if let Some(session) = load_shared_session(store, &namespaced, parent_task_id).await {
            return Some(session);
        }
        // Backward compatibility for runs persisted under un-namespaced `run_id`
        if let Some(session) = load_shared_session(store, rid, parent_task_id).await {
            return Some(session);
        }
    }
    load_shared_session(store, &workspace_shared_scope(workspace_id, None), parent_task_id).await
}

#[allow(dead_code)]
async fn has_workspace_shared_session(
    store: &lokiro_store::Store,
    workspace_id: &str,
    run_id: &str,
    parent_task_id: &str,
) -> bool {
    let namespaced = workspace_shared_scope(workspace_id, Some(run_id));
    if store
        .has_shared_session(&namespaced, parent_task_id)
        .await
        .unwrap_or(false)
    {
        return true;
    }
    if store
        .has_shared_session(run_id, parent_task_id)
        .await
        .unwrap_or(false)
    {
        return true;
    }
    store
        .has_shared_session(&workspace_shared_scope(workspace_id, None), parent_task_id)
        .await
        .unwrap_or(false)
}

async fn save_workspace_shared_session(
    store: &lokiro_store::Store,
    workspace_id: &str,
    run_id: Option<&str>,
    parent_task_id: &str,
    session: &SharedConversationSession,
) {
    let ws_scope = workspace_shared_scope(workspace_id, None);
    save_shared_session(store, &ws_scope, parent_task_id, session).await;
    if let Some(rid) = run_id {
        let run_scope = workspace_shared_scope(workspace_id, Some(rid));
        save_shared_session(store, &run_scope, parent_task_id, session).await;
    }
}

fn clear_exec_conversation_title_override(meta: &mut Value) {
    if let Some(obj) = meta.as_object_mut() {
        obj.remove("conversation_title");
        obj.remove("force_conversation_title");
    }
}

async fn resolve_effective_host_workspace_root(state: &AppState) -> Option<String> {
    if let Some(ov) = state.antigravity_session_override.read().await.clone()
        && let Some(root) = ov
            .host_workspace_root
            .as_deref()
            .map(crate::workspace_path::resolve_local_workspace_root_path)
            .filter(|s| !s.is_empty())
    {
        return Some(root);
    }
    if let Some(adapter) = state.antigravity_conversation_override.read().await.clone() {
        return adapter
            .host_workspace_root()
            .map(|p| crate::workspace_path::resolve_local_workspace_root_path(&p.to_string_lossy()))
            .filter(|s| !s.is_empty());
    }
    crate::workspace_path::resolve_host_workspace_root()
}

fn read_nonempty_json_str(val: &Value, key: &str) -> Option<String> {
    val.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

async fn enrich_workspace_exec_metadata(
    state: &AppState,
    meta: &mut Value,
    workspace_id: &str,
    workspace_root: &Path,
) -> PathBuf {
    if !meta.is_object() {
        *meta = json!({});
    }
    clear_exec_conversation_title_override(meta);
    let workspace = state.store.get_workspace(workspace_id).await.ok();
    let raw_root_str = workspace_root.to_string_lossy();
    let effective_raw_root = if raw_root_str.trim().is_empty() {
        workspace
            .as_ref()
            .map(|w| w.root_path.as_str())
            .unwrap_or("")
    } else {
        raw_root_str.as_ref()
    };
    let resolved_root = crate::workspace_path::resolve_local_workspace_root_path(effective_raw_root);
    let resolved_root_buf = if resolved_root.is_empty() {
        workspace_root.to_path_buf()
    } else {
        PathBuf::from(&resolved_root)
    };

    let workspace_name = workspace
        .as_ref()
        .map(|w| w.name.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| crate::workspace_path::default_workspace_name_from_path(&resolved_root));

    let mut bound_project_id = workspace
        .as_ref()
        .and_then(|w| w.antigravity_project_id.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    if bound_project_id.is_none()
        && let Ok(profiles) = state.store.list_connector_profiles(workspace_id).await
    {
        for prof in profiles {
            if prof.enabled && prof.provider == AgentProvider::Antigravity {
                if let Some(pid) = read_nonempty_json_str(&prof.extra_config, "antigravity_project_id")
                    .or_else(|| read_nonempty_json_str(&prof.extra_config, "project_id"))
                {
                    bound_project_id = Some(pid);
                    break;
                }
            }
        }
    }

    let host_workspace_root = resolve_effective_host_workspace_root(state).await;
    let ws_tag = format!("workspace:{}", short_id(workspace_id));
    if let Some(obj) = meta.as_object_mut() {
        obj.insert("workspace_id".to_string(), json!(workspace_id));
        obj.insert("workspace_name".to_string(), json!(workspace_name));
        obj.insert("workspace_root".to_string(), json!(resolved_root));
        if let Some(ref host_root) = host_workspace_root {
            obj.insert("host_workspace_root".to_string(), json!(host_root));
        }
        if let Some(ref pid) = bound_project_id {
            obj.insert("antigravity_project_id".to_string(), json!(pid));
        }
        let entry = obj
            .entry("conversation_tags".to_string())
            .or_insert_with(|| json!([]));
        if let Some(arr) = entry.as_array_mut() {
            if !arr.iter().any(|v| v.as_str() == Some(ws_tag.as_str())) {
                arr.push(json!(ws_tag));
            }
        } else {
            *entry = json!([ws_tag]);
        }
    }

    resolved_root_buf
}

#[allow(clippy::too_many_arguments)]
async fn record_antigravity_project_outcome(
    state: &AppState,
    workspace_id: &str,
    run_id: Option<&str>,
    task_id: Option<&str>,
    agent_id: Option<&str>,
    phase: &str,
    outcome: &lokiro_runtime::ExecutionOutcome,
) {
    let Some(ref raw) = outcome.raw_output else {
        return;
    };
    let project_id = read_nonempty_json_str(raw, "project_id");
    let resolution_source = read_nonempty_json_str(raw, "project_resolution_source");
    let returned_project_id = read_nonempty_json_str(raw, "returned_project_id");
    let project_mismatch = raw
        .get("project_mismatch")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let conversation_id = read_nonempty_json_str(raw, "conversation_id");
    let workspace_root = read_nonempty_json_str(raw, "workspace_root");
    let host_workspace_root = read_nonempty_json_str(raw, "host_workspace_root");

    if project_id.is_none()
        && resolution_source.is_none()
        && returned_project_id.is_none()
        && !project_mismatch
    {
        return;
    }

    let event_type = if project_mismatch {
        "antigravity.project_mismatch"
    } else {
        "antigravity.project_resolved"
    };
    let _ = state
        .store
        .append_audit_event(
            workspace_id,
            run_id,
            task_id,
            agent_id,
            event_type,
            "system",
            json!({
                "phase": phase,
                "conversation_id": conversation_id,
                "project_id": project_id,
                "project_resolution_source": resolution_source,
                "returned_project_id": returned_project_id,
                "project_mismatch": project_mismatch,
                "workspace_root": workspace_root,
                "host_workspace_root": host_workspace_root,
            }),
        )
        .await;

    if !project_mismatch
        && matches!(
            resolution_source.as_deref(),
            Some("ls_project_match" | "ls_project_created")
        )
        && let Some(ref resolved_pid) = project_id
        && let Ok(ws) = state.store.get_workspace(workspace_id).await
        && ws.antigravity_project_id.is_none()
        && state
            .store
            .set_workspace_antigravity_project_id(workspace_id, Some(resolved_pid))
            .await
            .is_ok()
    {
        let _ = state
            .store
            .append_audit_event(
                workspace_id,
                run_id,
                task_id,
                agent_id,
                "workspace.antigravity_project_bound",
                "system",
                json!({
                    "workspace_id": workspace_id,
                    "antigravity_project_id": resolved_pid,
                    "source": resolution_source,
                    "auto_writeback": true,
                }),
            )
            .await;
    }
}

const OVERLY_LONG_TITLE_THRESHOLD_UNITS: usize = 44;

fn title_char_display_width(ch: char) -> usize {
    match ch as u32 {
        0x1100..=0x115F
        | 0x2E80..=0xA4CF
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE10..=0xFE6F
        | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x20000..=0x2FA1F => 2,
        _ => 1,
    }
}

fn title_display_width(s: &str) -> usize {
    s.chars().map(title_char_display_width).sum()
}

fn strip_redundant_task_title_prefixes(raw: &str) -> String {
    let mut current = raw.trim().to_string();
    loop {
        let lower = current.to_ascii_lowercase();
        let next = if let Some(rest_after_open) = current.strip_prefix('[')
            && let Some(close_idx) = rest_after_open.find(']')
        {
            let tail = rest_after_open[close_idx + 1..].trim_start();
            let tail_lower = tail.to_ascii_lowercase();
            if tail_lower.starts_with("lokiro:")
                || tail_lower.starts_with("lokiro：")
                || tail_lower.starts_with("lokiro shared")
                || tail_lower.starts_with("summarize approval:")
            {
                Some(tail.to_string())
            } else {
                None
            }
        } else if lower.starts_with("lokiro shared")
            && let Some(colon_idx) = current.find([':', '：'])
        {
            if colon_idx <= 48 {
                let delim_len = current[colon_idx..]
                    .chars()
                    .next()
                    .map(char::len_utf8)
                    .unwrap_or(1);
                Some(current[colon_idx + delim_len..].trim_start().to_string())
            } else {
                None
            }
        } else if lower.starts_with("lokiro:") {
            Some(current["lokiro:".len()..].trim_start().to_string())
        } else if lower.starts_with("lokiro：") {
            Some(current["lokiro：".len()..].trim_start().to_string())
        } else if lower.starts_with("summarize approval:") {
            Some(
                current["summarize approval:".len()..]
                    .trim_start()
                    .to_string(),
            )
        } else {
            None
        };

        match next {
            Some(stripped) if stripped != current => current = stripped,
            _ => break,
        }
    }
    current
}

fn strip_leading_list_marker(raw: &str) -> &str {
    let s = raw.trim_start();
    if let Some(rest) = s
        .strip_prefix("- ")
        .or_else(|| s.strip_prefix("* "))
        .or_else(|| s.strip_prefix("• "))
    {
        return rest.trim_start();
    }
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i > 0 && i <= 3 && i < bytes.len() {
        let rest = &s[i..];
        if let Some(tail) = rest
            .strip_prefix(". ")
            .or_else(|| rest.strip_prefix(") "))
            .or_else(|| rest.strip_prefix("、"))
        {
            return tail.trim_start();
        }
    }
    s
}

/// Returns `true` when a task title exceeds the concise readability threshold (`> 44` visual
/// width units where CJK/fullwidth = 2 and ASCII = 1) or contains multiline / multi-sentence
/// long prose that should be summarized.
pub fn is_overly_long_task_title(title: &str) -> bool {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.lines().filter(|l| !l.trim().is_empty()).count() > 1 {
        return true;
    }
    let width = title_display_width(trimmed);
    if width > OVERLY_LONG_TITLE_THRESHOLD_UNITS {
        return true;
    }
    if width > 30 {
        for (idx, ch) in trimmed.char_indices() {
            let next = idx + ch.len_utf8();
            let is_sentence_break = matches!(ch, '。' | '！' | '？')
                || (matches!(ch, '.' | '!' | '?')
                    && trimmed[next..].starts_with(char::is_whitespace));
            if is_sentence_break && !trimmed[next..].trim().is_empty() {
                return true;
            }
        }
    }
    false
}

/// Compacts a raw task title or requirement text to fit cleanly within `max_units` display width
/// units (CJK/fullwidth = 2, ASCII = 1), preferring sentence/punctuation/word boundaries.
pub fn compact_readable_title(raw: &str, max_units: usize) -> String {
    let max_units = max_units.max(8);
    let first_line = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let collapsed = first_line
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let no_prefix = strip_redundant_task_title_prefixes(&collapsed);
    let cleaned = strip_leading_list_marker(&no_prefix)
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '“' | '”' | '「' | '」'))
        .trim();
    if cleaned.is_empty() {
        return "Untitled Task".to_string();
    }
    if title_display_width(cleaned) <= max_units {
        return cleaned.to_string();
    }

    let min_sentence_units = max_units * 38 / 100;
    let min_pause_units = max_units * 45 / 100;
    let mut units = 0usize;
    let mut sentence_cut: Option<usize> = None;
    let mut pause_cut: Option<usize> = None;
    let mut word_cut: Option<usize> = None;
    let mut budget_end = 0usize;
    let mut prev_char: Option<char> = None;

    for (idx, ch) in cleaned.char_indices() {
        let w = title_char_display_width(ch);
        if units + w > max_units {
            break;
        }
        units += w;
        let next_idx = idx + ch.len_utf8();
        if units <= max_units.saturating_sub(1) {
            budget_end = next_idx;
        }
        if units >= min_sentence_units
            && (matches!(ch, '。' | '！' | '？' | '；' | ';')
                || (matches!(ch, '.' | '!' | '?')
                    && cleaned[next_idx..].starts_with(char::is_whitespace)))
        {
            sentence_cut = Some(idx);
        } else if units >= min_pause_units
            && matches!(ch, '，' | '、' | ',' | '：' | ':' | '—' | '–')
        {
            pause_cut = Some(idx);
        } else if units >= min_sentence_units
            && ch.is_whitespace()
            && prev_char.is_some_and(|p| !p.is_whitespace())
        {
            word_cut = Some(idx);
        }
        prev_char = Some(ch);
    }

    fn trim_trailing_punct(s: &str) -> &str {
        s.trim()
            .trim_end_matches(|c: char| {
                matches!(
                    c,
                    ',' | '.' | ';' | ':' | '-' | '—' | '–' | '，' | '。' | '；' | '：' | '、'
                )
            })
            .trim()
    }

    if let Some(cut) = sentence_cut.or(pause_cut) {
        let candidate = trim_trailing_punct(&cleaned[..cut]);
        if !candidate.is_empty() {
            return candidate.to_string();
        }
    }

    let mut slice = &cleaned[..budget_end];
    if let Some(next_ch) = cleaned[budget_end..].chars().next()
        && next_ch.is_ascii_alphanumeric()
        && let Some(wc) = word_cut
        && wc <= budget_end
    {
        slice = &cleaned[..wc];
    }
    let trimmed = trim_trailing_punct(slice);
    if trimmed.is_empty() {
        "Untitled Task".to_string()
    } else {
        format!("{trimmed}…")
    }
}

fn validate_generated_title_candidate(candidate: &str) -> Option<String> {
    let raw = candidate.trim();
    if raw.is_empty() || raw.contains('\n') || raw.contains('\r') {
        return None;
    }
    let cleaned = raw
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '“' | '”' | '「' | '」'))
        .trim();
    let width = title_display_width(cleaned);
    if !(4..=56).contains(&width) {
        return None;
    }
    let lower = cleaned.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "new conversation"
            | "untitled"
            | "untitled conversation"
            | "untitled task"
            | "conversation"
            | "antigravity conversation"
            | "done"
            | "completed"
            | "complete"
            | "decomposed"
            | "finished"
            | "success"
            | "succeeded"
            | "ok"
            | "running"
            | "starting"
            | "idle"
            | "error"
            | "failed"
            | "cancelled"
            | "canceled"
            | "none"
            | "n/a"
            | "pending"
    ) {
        return None;
    }
    if lower.starts_with("lokiro")
        || lower.starts_with('[')
        || lower.starts_with('{')
        || lower.starts_with("```")
        || lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("error:")
        || lower.starts_with("failed:")
        || lower.starts_with("antigravity conversation ")
        || lower.starts_with("summarize approval:")
        || lower.starts_with("you are ")
        || lower.starts_with("parent title:")
        || lower.starts_with("task ")
        || lower.starts_with("## ")
        || lower.starts_with("### ")
        || lower.starts_with("created ")
        || lower.contains("lokiro:")
        || lower.contains("lokiro：")
        || lower.contains("lokiro shared")
        || lower.contains("{\"subtasks\"")
    {
        return None;
    }
    Some(cleaned.to_string())
}

fn extract_generated_title_from_raw_output(raw: &Value) -> Option<String> {
    for candidate in [
        raw.get("generated_title").and_then(Value::as_str),
        raw.get("conversation")
            .and_then(|c| c.get("title"))
            .and_then(Value::as_str),
        raw.get("conversation")
            .and_then(|c| c.get("state"))
            .and_then(|s| s.get("title"))
            .and_then(Value::as_str),
        raw.get("conversation")
            .and_then(|c| c.get("state"))
            .and_then(|s| s.get("summary"))
            .and_then(Value::as_str),
    ] {
        if let Some(valid) = candidate.and_then(validate_generated_title_candidate) {
            return Some(valid);
        }
    }
    None
}

fn extract_generated_title_from_outcome(
    outcome: &lokiro_runtime::ExecutionOutcome,
) -> Option<String> {
    outcome
        .raw_output
        .as_ref()
        .and_then(extract_generated_title_from_raw_output)
}

fn extract_generated_title_from_conversation(payload: &Value) -> Option<String> {
    let conv = payload.get("conversation").unwrap_or(payload);
    for candidate in [
        conv.get("title").and_then(Value::as_str),
        conv.get("state")
            .and_then(|s| s.get("title"))
            .and_then(Value::as_str),
        conv.get("state")
            .and_then(|s| s.get("summary"))
            .and_then(Value::as_str),
    ] {
        if let Some(valid) = candidate.and_then(validate_generated_title_candidate) {
            return Some(valid);
        }
    }
    None
}

/// Non-destructively records a valid native generated conversation title on a task node, and
/// replaces `task.title` only when the current title is overly long, has not been manually edited,
/// and has not already been auto-compacted. Original text is preserved in `metadata.original_title`
/// (and copied into `task.description` if empty).
async fn maybe_sync_generated_task_title(
    store: &lokiro_store::Store,
    task_id: &str,
    candidate: &str,
    source: &str,
) -> bool {
    let Some(clean_title) = validate_generated_title_candidate(candidate) else {
        return false;
    };
    let Ok(task) = store.get_task(task_id).await else {
        return false;
    };
    let mut map = match task.metadata {
        Value::Object(m) => m,
        _ => serde_json::Map::new(),
    };
    let prev_generated = map
        .get("conversation_generated_title")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let manually_edited = map
        .get("title_manually_edited")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let already_compacted = map
        .get("title_auto_compacted")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let prev_source = map
        .get("conversation_generated_title_source")
        .and_then(Value::as_str)
        .unwrap_or("");
    let is_authoritative_source = matches!(
        source,
        "conversation_completed"
            | "shared_conversation_completed"
            | "execution_outcome"
            | "shared_execution_outcome"
            | "decompose_outcome"
    );
    let can_upgrade_provisional = already_compacted
        && !manually_edited
        && is_authoritative_source
        && matches!(
            prev_source,
            "conversation_state" | "shared_conversation_state"
        );
    let should_replace_title = !manually_edited
        && task.title.trim() != clean_title
        && ((!already_compacted && is_overly_long_task_title(&task.title))
            || can_upgrade_provisional);

    if prev_generated.as_deref() == Some(clean_title.as_str()) && !should_replace_title {
        return false;
    }

    map.insert(
        "conversation_generated_title".to_string(),
        json!(clean_title),
    );
    map.insert(
        "conversation_generated_title_source".to_string(),
        json!(source),
    );

    let (next_title, next_description) = if should_replace_title {
        map.entry("original_title".to_string())
            .or_insert_with(|| json!(task.title));
        map.insert("title_auto_compacted".to_string(), json!(true));
        let desc = if task.description.trim().is_empty() {
            Some(task.title.clone())
        } else {
            None
        };
        (Some(clean_title), desc)
    } else {
        (None, None)
    };

    store
        .update_task(
            task_id,
            TaskUpdatePatch {
                title: next_title,
                description: next_description,
                metadata: Some(Value::Object(map)),
                expected_version: None,
                ..Default::default()
            },
        )
        .await
        .is_ok()
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct PersistedSharedSessionV2 {
    #[serde(default = "default_session_schema_version")]
    version: u32,
    #[serde(default)]
    frozen_system_prompt: Option<String>,
    #[serde(default)]
    prefix_sha256: Option<String>,
    #[serde(default)]
    seen_doc_versions: BTreeMap<String, i64>,
    #[serde(default)]
    seen_message_ids: Vec<String>,
    #[serde(default)]
    seen_handoff_fingerprints: BTreeMap<String, String>,
    #[serde(default)]
    seen_supplement_count: usize,
    #[serde(default)]
    seen_task_ids: Vec<String>,
    #[serde(default)]
    turns: Vec<ConversationTurn>,
}

const fn default_session_schema_version() -> u32 {
    2
}

async fn load_shared_session(
    store: &lokiro_store::Store,
    scope_key: &str,
    parent_task_id: &str,
) -> Option<SharedConversationSession> {
    let rec = store
        .get_shared_session(scope_key, parent_task_id)
        .await
        .ok()
        .flatten()?;
    if rec.turns_json.is_object() {
        let v2 = serde_json::from_value::<PersistedSharedSessionV2>(rec.turns_json)
            .unwrap_or_default();
        return Some(SharedConversationSession {
            conversation_id: rec.conversation_id,
            provider: rec.provider,
            transport: rec.transport,
            model: rec.model,
            turns: v2.turns,
            frozen_system_prompt: v2.frozen_system_prompt,
            prefix_sha256: v2.prefix_sha256,
            seen_doc_versions: v2.seen_doc_versions,
            seen_message_ids: v2.seen_message_ids,
            seen_handoff_fingerprints: v2.seen_handoff_fingerprints,
            seen_supplement_count: v2.seen_supplement_count,
            seen_task_ids: v2.seen_task_ids,
        });
    }
    let turns = serde_json::from_value::<Vec<ConversationTurn>>(rec.turns_json).unwrap_or_default();
    Some(SharedConversationSession {
        conversation_id: rec.conversation_id,
        provider: rec.provider,
        transport: rec.transport,
        model: rec.model,
        turns,
        frozen_system_prompt: None,
        prefix_sha256: None,
        seen_doc_versions: BTreeMap::new(),
        seen_message_ids: Vec::new(),
        seen_handoff_fingerprints: BTreeMap::new(),
        seen_supplement_count: 0,
        seen_task_ids: Vec::new(),
    })
}

/// Default number of most-recent turns preserved verbatim during shared session compaction.
pub const DEFAULT_SHARED_SESSION_RECENT_TURNS: usize = 6;

/// Default total token ceiling enforced on persisted `SharedConversationSession.turns`.
pub const DEFAULT_SHARED_SESSION_MAX_TOKENS: usize = 4_096;

/// Maximum tokens kept for the auto-cached Workspace Architecture & Hot-File Map.
pub const WORKSPACE_ARCH_MAP_MAX_TOKENS: usize = 1_050;

/// Truncates `text` safely along UTF-8 boundaries so `estimate_tokens(&result) <= max_tokens`.
fn truncate_to_token_cap(text: &str, max_tokens: usize) -> String {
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
    let mut end = (max_bytes - 3).min(text.len());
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

/// Standard FIPS 180-4 SHA-256 lowercase hex digest (zero external crate change to keep Cargo.lock untouched).
fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in w.iter_mut().take(16).enumerate() {
            let b = i * 4;
            *word = u32::from_be_bytes([chunk[b], chunk[b + 1], chunk[b + 2], chunk[b + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

/// Derives a deterministic `<= 64`-character KV-cache routing key (`lokiro:<ws8>:<prefix16>`)
/// from `(workspace_id, sha256(system_prefix))`.
pub fn derive_prefix_cache_key(workspace_id: &str, system_prefix: &str) -> String {
    let ws8: String = workspace_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(8)
        .collect();
    let ws_tag = if ws8.is_empty() { "ws" } else { ws8.as_str() };
    let hex = sha256_hex(format!("{workspace_id}\n{system_prefix}").as_bytes());
    let prefix16 = &hex[..16];
    format!("lokiro:{ws_tag}:{prefix16}")
}

fn is_echo_boilerplate_line(lower: &str) -> bool {
    const PREFIXES: &[&str] = &[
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
    PREFIXES.iter().any(|p| lower.starts_with(p))
}

fn is_echo_boilerplate_heading(lower: &str) -> bool {
    const HEADINGS: &[&str] = &[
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
    HEADINGS.iter().any(|h| lower.starts_with(h))
}

/// Filters echoed Lokiro prompt headers/sections from summaries and bounds output to `max_tokens`.
pub fn sanitize_context_summary(raw: &str, max_tokens: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || max_tokens == 0 {
        return String::new();
    }
    let mut kept: Vec<&str> = Vec::new();
    let mut skipping_section = false;
    let mut prev_blank = false;

    for line in trimmed.lines() {
        let t = line.trim();
        let lower = t.to_ascii_lowercase();
        if t.is_empty() {
            if !skipping_section && !kept.is_empty() && !prev_blank {
                kept.push("");
                prev_blank = true;
            }
            continue;
        }
        if is_echo_boilerplate_line(&lower) {
            continue;
        }
        if is_echo_boilerplate_heading(&lower) {
            skipping_section = true;
            continue;
        }
        if skipping_section {
            if t.starts_with("## ") {
                skipping_section = false;
            } else {
                continue;
            }
        }
        kept.push(t);
        prev_blank = false;
    }

    while kept.last().is_some_and(|l| l.is_empty()) {
        kept.pop();
    }
    let cleaned = kept.join("\n");
    if cleaned.trim().is_empty() {
        return String::new();
    }
    truncate_to_token_cap(cleaned.trim(), max_tokens)
}

/// Cleans a Planner `decomposition_summary`, falling back to a compact structured overview
/// of created subtasks when the runtime summary only echoed the initial Lokiro prompt.
pub fn sanitize_decomposition_summary(
    raw_summary: &str,
    parent_title: &str,
    created_tasks: &[TaskNode],
) -> String {
    let cleaned = sanitize_context_summary(raw_summary, 256);
    if !cleaned.is_empty() {
        return cleaned;
    }
    if created_tasks.is_empty() {
        return String::new();
    }
    let items: Vec<String> = created_tasks
        .iter()
        .map(|t| {
            let scope = if t.write_scope.is_empty() {
                "unrestricted".to_string()
            } else {
                t.write_scope.join(", ")
            };
            format!("{} [{}]", t.title, scope)
        })
        .collect();
    let fallback = format!(
        "Decomposed '{}' into {} subtask(s): {}",
        parent_title,
        created_tasks.len(),
        items.join("; ")
    );
    truncate_to_token_cap(&fallback, 256)
}

/// Deterministically compacts `SharedConversationSession.turns` before persistence so
/// multi-turn session recovery stays bounded (retaining the latest `max_recent_turns`
/// and summarizing older turns within `max_total_tokens`).
pub fn compact_shared_session_turns(
    turns: &[ConversationTurn],
    max_recent_turns: usize,
    max_total_tokens: usize,
) -> Vec<ConversationTurn> {
    if turns.is_empty() || max_total_tokens == 0 {
        return Vec::new();
    }
    let total_tokens: usize = turns.iter().map(|t| estimate_tokens(&t.text)).sum();
    if turns.len() <= max_recent_turns && total_tokens <= max_total_tokens {
        return turns.to_vec();
    }

    let split_idx = turns.len().saturating_sub(max_recent_turns.max(1));
    let older = &turns[..split_idx];
    let recent = &turns[split_idx..];

    let mut remaining = max_total_tokens;
    let mut compacted_older_turn: Option<ConversationTurn> = None;

    if !older.is_empty() && max_total_tokens >= 64 {
        let summary_budget = (max_total_tokens / 4).clamp(48, (max_total_tokens / 2).max(48));
        let per_turn_cap = (summary_budget / older.len().max(1)).clamp(12, 48);
        let mut digest_lines = vec![format!(
            "[Compacted {} earlier session turn(s)]:",
            older.len()
        )];
        for (idx, t) in older.iter().enumerate() {
            let first_line = t
                .text
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("");
            let snippet = truncate_to_token_cap(first_line, per_turn_cap);
            if !snippet.is_empty() {
                digest_lines.push(format!("- #{}: [{}] {}", idx + 1, t.role, snippet));
            }
        }
        let summary_text = truncate_to_token_cap(&digest_lines.join("\n"), summary_budget);
        let used = estimate_tokens(&summary_text);
        if used > 0 && used < remaining {
            remaining -= used;
            compacted_older_turn = Some(ConversationTurn {
                role: "user".to_string(),
                text: summary_text,
            });
        }
    }

    let mut kept_recent_rev: Vec<ConversationTurn> = Vec::with_capacity(recent.len());
    let per_recent_soft_cap = (remaining / recent.len().max(1)).max(64);
    for turn in recent.iter().rev() {
        if remaining == 0 {
            break;
        }
        let tok = estimate_tokens(&turn.text);
        if tok <= remaining {
            remaining -= tok;
            kept_recent_rev.push(turn.clone());
        } else {
            let cap = remaining.min(per_recent_soft_cap.max(remaining));
            let truncated = truncate_to_token_cap(&turn.text, cap);
            let used = estimate_tokens(&truncated);
            if used > 0 && used <= remaining {
                kept_recent_rev.push(ConversationTurn {
                    role: turn.role.clone(),
                    text: truncated,
                });
            }
            break;
        }
    }
    kept_recent_rev.reverse();

    let mut out = Vec::with_capacity(kept_recent_rev.len() + 1);
    if let Some(summary_turn) = compacted_older_turn {
        out.push(summary_turn);
    }
    out.extend(kept_recent_rev);
    out
}

fn workspace_arch_map_cache() -> &'static StdMutex<HashMap<PathBuf, (String, String)>> {
    static CACHE: OnceLock<StdMutex<HashMap<PathBuf, (String, String)>>> = OnceLock::new();
    CACHE.get_or_init(|| StdMutex::new(HashMap::new()))
}

fn path_mtime_stamp(path: &Path) -> Option<(u64, u128)> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some((meta.len(), mtime))
}

fn compute_workspace_arch_fingerprint(workspace_root: &Path) -> String {
    let mut parts = Vec::new();
    if let Some((len, mt)) = path_mtime_stamp(workspace_root) {
        parts.push(format!("root:{len}:{mt}"));
    }
    for rel in [
        "Cargo.toml",
        "package.json",
        "pyproject.toml",
        "go.mod",
        "crates",
        "src",
        "web",
        "web/src",
        "packages",
        "apps",
    ] {
        let p = workspace_root.join(rel);
        if let Some((len, mt)) = path_mtime_stamp(&p) {
            parts.push(format!("{rel}:{len}:{mt}"));
        }
    }
    let crates_dir = workspace_root.join("crates");
    if let Ok(entries) = std::fs::read_dir(&crates_dir) {
        let mut names: Vec<String> = entries
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().ok().is_some_and(|ft| ft.is_dir()))
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        names.sort();
        for name in names {
            let cdir = crates_dir.join(&name);
            if let Some((len, mt)) = path_mtime_stamp(&cdir.join("Cargo.toml")) {
                parts.push(format!("c/{name}/Cargo.toml:{len}:{mt}"));
            }
            if let Some((len, mt)) = path_mtime_stamp(&cdir.join("src")) {
                parts.push(format!("c/{name}/src:{len}:{mt}"));
            }
        }
    }
    sha256_hex(parts.join("|").as_bytes())
}

fn read_first_rust_doc_line(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    for line in raw.lines().take(8) {
        let trimmed = line.trim();
        if let Some(doc) = trimmed.strip_prefix("//!") {
            let clean = doc.trim();
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
    }
    None
}

fn collect_hot_source_files(
    workspace_root: &Path,
    dir: &Path,
    depth: usize,
    out: &mut Vec<(String, usize)>,
) {
    if depth > 5 || out.len() >= 256 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|x| x.path())).collect();
    paths.sort();

    for path in paths {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if matches!(
            name,
            "target" | "node_modules" | ".git" | ".lokiro" | "dist" | "build" | ".next" | ".agents"
        ) || name.starts_with('.')
        {
            continue;
        }
        if path.is_dir() {
            collect_hot_source_files(workspace_root, &path, depth + 1, out);
        } else if path.is_file() {
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            if matches!(ext, "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "sql")
                && let Ok(meta) = std::fs::metadata(&path)
                && meta.len() <= 2 * 1024 * 1024
                && let Ok(content) = std::fs::read_to_string(&path)
            {
                let line_count = content.lines().count();
                let rel = path
                    .strip_prefix(workspace_root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((rel, line_count));
            }
        }
    }
}

/// Builds and caches (by directory/manifest mtime fingerprint) a compact, deterministic
/// Workspace Architecture & Hot-File Map + `lokiro` MCP tool signature quick-reference
/// bounded to `WORKSPACE_ARCH_MAP_MAX_TOKENS` (~800-1,050 tokens).
pub fn build_or_get_workspace_arch_map(workspace_root: &Path) -> String {
    if !workspace_root.is_dir() {
        return String::new();
    }
    let key = workspace_root.to_path_buf();
    let fingerprint = compute_workspace_arch_fingerprint(workspace_root);

    if let Ok(guard) = workspace_arch_map_cache().lock()
        && let Some((cached_fp, cached_map)) = guard.get(&key)
        && cached_fp == &fingerprint
    {
        return cached_map.clone();
    }

    let mut sections: Vec<String> = Vec::new();
    sections.push("### Workspace Architecture & Hot-File Map (Auto-Cached)".to_string());

    // 1. Crate / module responsibilities
    let mut module_lines: Vec<String> = Vec::new();
    let crates_dir = workspace_root.join("crates");
    if crates_dir.is_dir()
        && let Ok(entries) = std::fs::read_dir(&crates_dir)
    {
        let mut crate_names: Vec<String> = entries
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().ok().is_some_and(|ft| ft.is_dir()))
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        crate_names.sort();
        for cname in crate_names {
            let cdir = crates_dir.join(&cname);
            let doc = read_first_rust_doc_line(&cdir.join("src/lib.rs"))
                .or_else(|| read_first_rust_doc_line(&cdir.join("src/main.rs")))
                .unwrap_or_else(|| "Workspace crate".to_string());
            module_lines.push(format!("- `crates/{cname}`: {}", truncate_to_token_cap(&doc, 24)));
        }
    }
    let web_pkg = workspace_root.join("web/package.json");
    if web_pkg.is_file() {
        let desc = std::fs::read_to_string(&web_pkg)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| {
                v.get("description")
                    .or_else(|| v.get("name"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
            })
            .unwrap_or_else(|| "Web frontend".to_string());
        module_lines.push(format!("- `web/`: {}", truncate_to_token_cap(&desc, 20)));
    }
    if module_lines.is_empty() && workspace_root.join("src").is_dir() {
        let doc = read_first_rust_doc_line(&workspace_root.join("src/lib.rs"))
            .or_else(|| read_first_rust_doc_line(&workspace_root.join("src/main.rs")))
            .unwrap_or_else(|| "Primary source directory".to_string());
        module_lines.push(format!("- `src/`: {}", truncate_to_token_cap(&doc, 24)));
    }
    if !module_lines.is_empty() {
        sections.push(format!("Modules:\n{}", module_lines.join("\n")));
    }

    // 2. Hot source files with line counts (helps agents target line ranges instead of blind full-file scans)
    let mut files = Vec::new();
    collect_hot_source_files(workspace_root, workspace_root, 0, &mut files);
    files.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    if !files.is_empty() {
        let hot_lines: Vec<String> = files
            .into_iter()
            .take(16)
            .map(|(rel, lines)| format!("- `{rel}` ({lines} lines)"))
            .collect();
        sections.push(format!(
            "Hot Files (prefer targeted line-range reads):\n{}",
            hot_lines.join("\n")
        ));
    }

    // 3. Compact `lokiro` MCP tool quick-reference (avoids repeatedly reading schema JSONs)
    sections.push(
        "Lokiro MCP Quick-Ref:\n\
         - `task_create_subtask(workspace_id, parent_task_id, title, description, agent_id, write_scope?, read_scope?, isolation_mode?)`\n\
         - `task_report_progress(workspace_id, task_id, agent_id, percent?, message, run_id?)`\n\
         - `task_submit_handoff(workspace_id, task_id, agent_id, handoff_summary, run_id?, diff_summary?)`\n\
         - `context_get_packet(workspace_id, task_id, run_id?)` | `context_propose_patch(workspace_id, doc_id, proposed_content, rationale, agent_id)`\n\
         - `peer_discover(workspace_id, task_id, run_id?)` | `discussion_read(channel_id)` | `discussion_post(channel_id, sender_id, content)`"
            .to_string(),
    );

    let rendered = truncate_to_token_cap(&sections.join("\n\n"), WORKSPACE_ARCH_MAP_MAX_TOKENS);

    if let Ok(mut guard) = workspace_arch_map_cache().lock() {
        if guard.len() >= 64 {
            guard.clear();
        }
        guard.insert(key, (fingerprint, rendered.clone()));
    }

    rendered
}

async fn save_shared_session(
    store: &lokiro_store::Store,
    scope_key: &str,
    parent_task_id: &str,
    session: &SharedConversationSession,
) {
    let compacted_turns = compact_shared_session_turns(
        &session.turns,
        DEFAULT_SHARED_SESSION_RECENT_TURNS,
        DEFAULT_SHARED_SESSION_MAX_TOKENS,
    );
    let v2 = PersistedSharedSessionV2 {
        version: 2,
        frozen_system_prompt: session.frozen_system_prompt.clone(),
        prefix_sha256: session.prefix_sha256.clone(),
        seen_doc_versions: session.seen_doc_versions.clone(),
        seen_message_ids: session.seen_message_ids.clone(),
        seen_handoff_fingerprints: session.seen_handoff_fingerprints.clone(),
        seen_supplement_count: session.seen_supplement_count,
        seen_task_ids: session.seen_task_ids.clone(),
        turns: compacted_turns,
    };
    let turns_json = serde_json::to_value(&v2).unwrap_or_else(|_| json!({ "version": 2, "turns": [] }));
    let _ = store
        .upsert_shared_session(SharedSessionRecord {
            scope_key: scope_key.to_string(),
            parent_task_id: parent_task_id.to_string(),
            conversation_id: session.conversation_id.clone(),
            provider: session.provider,
            transport: session.transport,
            model: session.model.clone(),
            turns_json,
            updated_at: Utc::now(),
        })
        .await;
}

fn append_session_turn_bounded(
    turns: &mut Vec<ConversationTurn>,
    user_text: String,
    assistant_text: String,
) {
    let bounded_user = if user_text.chars().count() > MAX_STORED_TURN_CHARS * 2 {
        truncate_text_bounded(&user_text, MAX_STORED_TURN_CHARS * 2)
    } else {
        user_text
    };
    let bounded_assistant = truncate_text_bounded(&assistant_text, MAX_STORED_TURN_CHARS);

    turns.push(ConversationTurn {
        role: "user".to_string(),
        text: bounded_user,
    });
    turns.push(ConversationTurn {
        role: "assistant".to_string(),
        text: bounded_assistant,
    });

    let total_tokens: usize = turns.iter().map(|t| estimate_tokens(&t.text)).sum();
    if total_tokens > MAX_SESSION_HISTORY_TOKENS && turns.len() > 6 {
        // Keep Turn 0 (indices 0..2: decompose/anchor pair) and the last 4 turns intact;
        // compact middle turns [2..turns.len()-4] into a single concise summary pair.
        let split_end = turns.len().saturating_sub(4);
        let middle = &turns[2..split_end];
        let compacted_snippets: Vec<String> = middle
            .iter()
            .map(|t| {
                let single_line = t.text.lines().next().unwrap_or("").trim();
                format!("[{}]: {}", t.role, truncate_text_bounded(single_line, 240))
            })
            .collect();
        let summary_user = format!(
            "[Compacted {} intermediate conversation turns]\n{}",
            middle.len(),
            truncate_text_bounded(&compacted_snippets.join("\n"), 2_000)
        );
        let summary_assistant =
            "Acknowledged prior intermediate turns; continuing with latest context.".to_string();

        let mut next = Vec::with_capacity(8);
        next.extend_from_slice(&turns[..2]);
        next.push(ConversationTurn {
            role: "user".to_string(),
            text: summary_user,
        });
        next.push(ConversationTurn {
            role: "assistant".to_string(),
            text: summary_assistant,
        });
        next.extend_from_slice(&turns[split_end..]);
        *turns = next;
    }
}

/// Best-effort compaction of the OS process heap (and optional startup working set trim) on Windows.
fn trim_process_memory(trim_working_set: bool) {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut std::ffi::c_void;
            fn SetProcessWorkingSetSize(
                process: *mut std::ffi::c_void,
                min_size: usize,
                max_size: usize,
            ) -> i32;
            fn GetProcessHeap() -> *mut std::ffi::c_void;
            fn HeapCompact(heap: *mut std::ffi::c_void, flags: u32) -> usize;
        }
        // SAFETY: Standard Win32 calls using the current process pseudo-handle and default heap handle.
        unsafe {
            let heap = GetProcessHeap();
            if !heap.is_null() {
                let _ = HeapCompact(heap, 0);
            }
            if trim_working_set {
                let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = trim_working_set;
    }
}

/// Spawns the background orchestrator loop listening to `store.subscribe_audit()`,
/// orchestrator commands, and the periodic lease TTL + recovery watchdog reaper.
pub fn spawn_orchestrator(
    state: AppState,
    mut cmd_rx: mpsc::Receiver<OrchestratorCommand>,
) -> JoinHandle<()> {
    let mut audit_rx = state.store.subscribe_audit();
    tokio::spawn(async move {
        if let Err(err) = recover_orchestrator_state(&state).await {
            tracing::warn!(error = %err, "startup orchestrator recovery failed");
        }
        state.reconcile_all_leases().await;
        state.store.compact_memory().await;
        trim_process_memory(true);

        let mut reaper = tokio::time::interval(LEASE_REAPER_INTERVAL);
        // Consume the immediate first tick so startup doesn't run a redundant sweep.
        reaper.tick().await;
        let mut reaper_ticks: u64 = 0;

        loop {
            tokio::select! {
                cmd = cmd_rx.recv() => {
                    match cmd {
                        Some(OrchestratorCommand::DispatchMock { run_id }) => {
                            if let Err(err) = dispatch_mock_workers(&state, &run_id).await {
                                tracing::warn!(%run_id, error = %err, "failed to dispatch mock workers");
                            }
                        }
                        Some(OrchestratorCommand::DispatchLive { run_id }) => {
                            if let Err(err) = dispatch_live_workers(&state, &run_id).await {
                                tracing::warn!(%run_id, error = %err, "failed to dispatch live workers");
                            }
                        }
                        Some(OrchestratorCommand::RunResumed { run_id }) => {
                            match run_dispatch_mode(&state.store, &run_id).await {
                                RunDispatchMode::Mock => {
                                    if let Err(err) = dispatch_mock_wave(&state, &run_id).await {
                                        tracing::warn!(%run_id, error = %err, "failed to dispatch resumed mock wave");
                                    }
                                }
                                RunDispatchMode::Live => {
                                    if let Err(err) = dispatch_live_wave(&state, &run_id).await {
                                        tracing::warn!(%run_id, error = %err, "failed to dispatch resumed live wave");
                                    }
                                }
                                RunDispatchMode::None => {}
                            }
                        }
                        Some(OrchestratorCommand::RunCancelled { run_id }) => {
                            cleanup_run_orchestrator_state(&state, &run_id, true).await;
                        }
                        Some(OrchestratorCommand::RecoverRun { run_id }) => {
                            if let Err(err) = recover_run(&state, &run_id).await {
                                tracing::warn!(%run_id, error = %err, "on-demand run recovery failed");
                            }
                        }
                        Some(OrchestratorCommand::ApprovalResolved {
                            approval_id,
                            approved,
                            continue_with_supplement,
                            auto_redispatch,
                        }) => {
                            let state_c = state.clone();
                            tokio::spawn(async move {
                                handle_approval_resolved(
                                    &state_c,
                                    &approval_id,
                                    approved,
                                    continue_with_supplement,
                                    auto_redispatch,
                                )
                                .await;
                            });
                        }
                        Some(OrchestratorCommand::RetryConflictResolution {
                            conflict_id,
                            human_guidance,
                        }) => {
                            let state_c = state.clone();
                            tokio::spawn(async move {
                                if let Err(err) = retry_conflict_resolution(
                                    &state_c,
                                    &conflict_id,
                                    human_guidance.as_deref(),
                                )
                                .await
                                {
                                    tracing::warn!(
                                        %conflict_id,
                                        error = %err,
                                        "retry_conflict_resolution failed"
                                    );
                                }
                            });
                        }
                        None => break,
                    }
                }
                ev_res = audit_rx.recv() => {
                    match ev_res {
                        Ok(ev) => handle_audit_event(&state, ev).await,
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::debug!(skipped, "orchestrator audit subscriber lagged");
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
                _ = reaper.tick() => {
                    reaper_ticks = reaper_ticks.wrapping_add(1);
                    if let Err(err) = state.store.expire_stale_leases().await {
                        tracing::debug!(error = %err, "lease TTL reaper failed");
                    }
                    let _ = state.lease_mgr.sweep_expired(Utc::now());
                    state.reconcile_all_leases().await;
                    state.prune_idle_caches().await;
                    run_watchdog_tick(&state).await;
                    if reaper_ticks.is_multiple_of(20) {
                        state.store.compact_memory().await;
                        trim_process_memory(false);
                    }
                }
            }
        }
    })
}

async fn resolve_antigravity_adapter_for_recovery(
    state: &AppState,
) -> Option<AntigravityConversationAdapter> {
    if let Some(ov) = state
        .antigravity_conversation_override
        .read()
        .await
        .as_ref()
    {
        return Some(ov.clone());
    }
    AntigravityConversationAdapter::from_env()
}

fn parse_provider_str(s: &str) -> Option<AgentProvider> {
    serde_json::from_value(Value::String(s.to_string())).ok()
}

fn parse_transport_str(s: &str) -> Option<AgentTransport> {
    serde_json::from_value(Value::String(s.to_string())).ok()
}

fn extract_conversation_state_and_summary(payload: &Value) -> (&str, String, Option<String>) {
    let conv = payload.get("conversation").unwrap_or(payload);
    let conv_state = conv.get("state");
    let run_state = conv_state
        .and_then(|s| s.get("runState"))
        .and_then(Value::as_str)
        .unwrap_or("RUN_STATE_IDLE");
    let summary = conv_state
        .and_then(|s| s.get("summary"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let resolved_model = AntigravityConversationAdapter::extract_conversation_model(payload);
    (run_state, summary, resolved_model)
}

async fn reconstruct_legacy_run_state_if_needed(
    state: &AppState,
    run: &lokiro_core::WorkflowRun,
) -> LokiroResult<RunRuntimeState> {
    if let Some(existing) = state.store.get_run_runtime_state(&run.id).await? {
        return Ok(existing);
    }

    let events = state
        .store
        .list_timeline(&run.workspace_id, Some(&run.id), None, None, Some(500))
        .await?;
    let mut dispatch_mode = RunDispatchMode::None;
    let mut decomposing = false;

    #[derive(Default)]
    struct LegacyDecomposeTrack {
        provider: Option<AgentProvider>,
        transport: Option<AgentTransport>,
        agent_id: Option<String>,
        conversation_id: Option<String>,
        model: Option<String>,
    }

    let mut open_decomposes: HashMap<String, LegacyDecomposeTrack> = HashMap::new();
    let mut step_conversations: HashMap<String, (Option<AgentProvider>, Option<AgentTransport>, String, Option<String>)> =
        HashMap::new();

    for ev in &events {
        match ev.event_type.as_str() {
            "orchestrator.mock_dispatched" => {
                dispatch_mode = RunDispatchMode::Mock;
            }
            "orchestrator.step_dispatched" => {
                dispatch_mode = RunDispatchMode::Live;
            }
            "run.decomposing_started" => {
                decomposing = true;
                match ev.payload.get("mode").and_then(Value::as_str) {
                    Some("mock") => dispatch_mode = RunDispatchMode::Mock,
                    Some("live") => dispatch_mode = RunDispatchMode::Live,
                    _ if dispatch_mode == RunDispatchMode::None => {
                        dispatch_mode = RunDispatchMode::Live;
                    }
                    _ => {}
                }
            }
            "run.decomposing_completed" | "run.cancelled" | "run.failed" | "run.completed" => {
                decomposing = false;
            }
            "task.decompose_dispatched" => {
                let provider = ev
                    .payload
                    .get("provider")
                    .and_then(Value::as_str)
                    .and_then(parse_provider_str);
                let transport = ev
                    .payload
                    .get("transport")
                    .and_then(Value::as_str)
                    .and_then(parse_transport_str);
                let model = ev
                    .payload
                    .get("effective_model")
                    .or_else(|| ev.payload.get("requested_model"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                if provider == Some(AgentProvider::Mock) {
                    dispatch_mode = RunDispatchMode::Mock;
                } else if dispatch_mode == RunDispatchMode::None {
                    dispatch_mode = RunDispatchMode::Live;
                }
                if let Some(tid) = ev.task_id.as_ref() {
                    open_decomposes.insert(
                        tid.clone(),
                        LegacyDecomposeTrack {
                            provider,
                            transport,
                            agent_id: ev.agent_id.clone(),
                            conversation_id: None,
                            model,
                        },
                    );
                }
            }
            "task.conversation_state" => {
                let Some(tid) = ev.task_id.as_ref() else {
                    continue;
                };
                let Some(cid) = ev
                    .payload
                    .get("conversation_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                else {
                    continue;
                };
                let phase = ev.payload.get("phase").and_then(Value::as_str);
                let provider = ev
                    .payload
                    .get("provider")
                    .and_then(Value::as_str)
                    .and_then(parse_provider_str);
                let transport = ev
                    .payload
                    .get("transport")
                    .and_then(Value::as_str)
                    .and_then(parse_transport_str);
                let model = ev
                    .payload
                    .get("resolved_model")
                    .or_else(|| ev.payload.get("effective_model"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                if phase == Some("decomposing") || open_decomposes.contains_key(tid) {
                    let entry = open_decomposes.entry(tid.clone()).or_default();
                    entry.conversation_id = Some(cid);
                    if entry.provider.is_none() {
                        entry.provider = provider;
                    }
                    if entry.transport.is_none() {
                        entry.transport = transport;
                    }
                    if entry.model.is_none() {
                        entry.model = model;
                    }
                    if entry.agent_id.is_none() {
                        entry.agent_id = ev.agent_id.clone();
                    }
                } else {
                    step_conversations.insert(tid.clone(), (provider, transport, cid, model));
                }
            }
            "task.decompose_completed" | "task.decompose_failed" => {
                if let Some(tid) = ev.task_id.as_ref() {
                    open_decomposes.remove(tid);
                }
            }
            _ => {}
        }
    }

    let persisted = state
        .store
        .upsert_run_runtime_state(RunRuntimeState {
            run_id: run.id.clone(),
            workspace_id: run.workspace_id.clone(),
            dispatch_mode,
            decomposing,
            override_provider: None,
            override_model: None,
            override_effort: None,
            recovery_attempts: 0,
            last_error: None,
            updated_at: Utc::now(),
        })
        .await?;

    if decomposing {
        for (tid, track) in open_decomposes {
            if !state
                .store
                .has_active_runtime_job_for_task(&tid, RuntimeJobKind::Decompose)
                .await?
            {
                let _ = state
                    .store
                    .create_runtime_job(RuntimeJob {
                        id: String::new(),
                        workspace_id: run.workspace_id.clone(),
                        run_id: Some(run.id.clone()),
                        task_id: tid,
                        job_kind: RuntimeJobKind::Decompose,
                        status: RuntimeJobStatus::Running,
                        provider: track.provider,
                        transport: track.transport,
                        agent_id: track.agent_id,
                        conversation_id: track.conversation_id,
                        model: track.model,
                        effort: None,
                        attempt_count: 1,
                        last_error: None,
                        payload_json: json!({ "legacy_reconstructed": true }),
                        started_at: Utc::now(),
                        updated_at: Utc::now(),
                        finished_at: None,
                    })
                    .await;
            }
        }
    }

    let steps = state.store.list_run_steps(&run.id).await?;
    for step in steps {
        if matches!(
            step.status,
            TaskStatus::Claimed | TaskStatus::Running
        ) && !state
            .store
            .has_active_runtime_job_for_task(&step.task_id, RuntimeJobKind::Step)
            .await?
            && let Some((provider, transport, cid, model)) = step_conversations.remove(&step.task_id)
        {
            let _ = state
                .store
                .create_runtime_job(RuntimeJob {
                    id: String::new(),
                    workspace_id: run.workspace_id.clone(),
                    run_id: Some(run.id.clone()),
                    task_id: step.task_id,
                    job_kind: RuntimeJobKind::Step,
                    status: RuntimeJobStatus::Running,
                    provider,
                    transport,
                    agent_id: step.agent_id,
                    conversation_id: Some(cid),
                    model,
                    effort: None,
                    attempt_count: 1,
                    last_error: None,
                    payload_json: json!({ "legacy_reconstructed": true }),
                    started_at: Utc::now(),
                    updated_at: Utc::now(),
                    finished_at: None,
                })
                .await;
        }
    }

    Ok(persisted)
}

async fn recompile_and_replan_run(
    state: &AppState,
    run_id: &str,
    blocked_task_ids: &HashSet<String>,
) -> LokiroResult<()> {
    let run = state.store.get_run(run_id).await?;
    let ws_id = run.workspace_id.as_str();
    let tasks = state.store.list_tasks(ws_id, None).await?;
    let edges = state.store.list_edges(ws_id).await?;
    let docs = state.store.list_context_docs(ws_id).await?;
    let new_plan = compile_workflow_with_docs(
        &tasks,
        &edges,
        &docs,
        &run.compiled_plan.entry_task_ids,
        &CompileOptions {
            entry_task_ids: run.compiled_plan.entry_task_ids.clone(),
            max_parallel_per_wave: None,
            include_pinned_context: true,
        },
    )?;
    state
        .store
        .replan_run_preserving_progress(run_id, new_plan, blocked_task_ids)
        .await?;
    Ok(())
}

async fn recover_decomposing_job_sync_or_queue(
    state: &AppState,
    job: &RuntimeJob,
    workspace_id: &str,
    run_id: Option<&str>,
    ag_adapter: Option<&AntigravityConversationAdapter>,
) -> LokiroResult<(Option<(RuntimeJob, TaskNode, String, HashSet<String>, usize)>, Option<RuntimeJob>, usize, bool, bool)> {
    // Returns: (reattach_item, retry_item_job, finalized_count, finalized_flag, failed_flag)
    let parent = match state.store.get_task(&job.task_id).await {
        Ok(t) => t,
        Err(err) => {
            let _ = state
                .store
                .finish_runtime_job(&job.id, RuntimeJobStatus::Failed, Some(&err.to_string()))
                .await;
            return Ok((None, None, 0, false, true));
        }
    };

    let existing_children_ids: HashSet<String> = job
        .payload_json
        .get("existing_children_ids")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    let current_child_count = state
        .store
        .count_task_children(workspace_id, &job.task_id)
        .await
        .unwrap_or(0);

    let provider = job.provider.unwrap_or(AgentProvider::Antigravity);
    let transport = job
        .transport
        .unwrap_or(AgentTransport::AntigravityConversation);
    let agent_id = job
        .agent_id
        .clone()
        .unwrap_or_else(|| format!("planner-{}-{}", provider.as_str(), short_id(&job.task_id)));

    // Case A: Children already exist (all slots filled or grew since dispatch).
    if current_child_count >= MAX_CHILDREN_PER_PARENT
        || (!existing_children_ids.is_empty() && current_child_count > existing_children_ids.len())
        || (job
            .payload_json
            .get("legacy_reconstructed")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            && current_child_count > 0)
    {
        let mut summary = parent
            .metadata
            .get("decomposition_summary")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let mut resolved_model = job.model.clone();
        if let (Some(ag), Some(cid)) = (ag_adapter, job.conversation_id.as_deref())
            && let Ok(conv) = ag.get_conversation(cid).await
        {
            let (_, conv_summary, conv_model) = extract_conversation_state_and_summary(&conv);
            if summary.is_empty() && !conv_summary.is_empty() {
                summary = conv_summary;
            }
            if conv_model.is_some() {
                resolved_model = conv_model;
            }
        }
        if summary.is_empty() {
            summary = format!(
                "Recovered completed decomposition for '{}' with {} existing child task(s).",
                parent.title, current_child_count
            );
        }
        let telemetry = resolve_model_telemetry(provider, transport, resolved_model, job.effort);
        let effective_existing = if existing_children_ids.is_empty() {
            // Avoid counting human-created children as newly created by planner if unknown.
            state
                .store
                .list_tasks(workspace_id, None)
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|t| {
                    t.parent_task_id.as_deref() == Some(parent.id.as_str())
                        && t.created_by_type == TaskAuthorType::Human
                })
                .map(|t| t.id)
                .collect()
        } else {
            existing_children_ids
        };
        let outcome = finalize_decompose_outcome(FinalizeDecomposeParams {
            state,
            workspace_id,
            run_id,
            parent: &parent,
            agent_id: &agent_id,
            provider,
            transport,
            telemetry: &telemetry,
            conversation_id: job.conversation_id.clone(),
            generated_title: None,
            summary,
            prompt_text: None,
            system_prefix: None,
            prefix_sha256: None,
            seen_doc_versions: BTreeMap::new(),
            existing_children_ids: effective_existing,
            target_count: 0,
            recovered: true,
        })
        .await?;
        let _ = state
            .store
            .finish_runtime_job(&job.id, RuntimeJobStatus::Completed, None)
            .await;
        return Ok((None, None, outcome.created_tasks.len(), true, false));
    }

    // Case B: Antigravity ConversationService re-attach check.
    let is_ag_conv = job.transport == Some(AgentTransport::AntigravityConversation)
        || (job.transport.is_none() && job.conversation_id.is_some());
    if is_ag_conv
        && let (Some(ag), Some(cid)) = (ag_adapter, job.conversation_id.as_deref())
        && let Ok(conv) = ag.get_conversation(cid).await
    {
        let (run_state, summary, resolved_model) = extract_conversation_state_and_summary(&conv);
        if run_state == "RUN_STATE_IDLE" {
            let telemetry =
                resolve_model_telemetry(provider, transport, resolved_model.or(job.model.clone()), job.effort);
            let remaining = MAX_CHILDREN_PER_PARENT.saturating_sub(current_child_count);
            let target_count = job
                .payload_json
                .get("target_count")
                .and_then(Value::as_u64)
                .map(|v| (v as usize).min(remaining))
                .unwrap_or(remaining);
            let generated_title = extract_generated_title_from_conversation(&conv);
            let outcome = finalize_decompose_outcome(FinalizeDecomposeParams {
                state,
                workspace_id,
                run_id,
                parent: &parent,
                agent_id: &agent_id,
                provider,
                transport,
                telemetry: &telemetry,
                conversation_id: Some(cid.to_string()),
                generated_title,
                summary,
                prompt_text: None,
                system_prefix: None,
                prefix_sha256: None,
                seen_doc_versions: BTreeMap::new(),
                existing_children_ids,
                target_count,
                recovered: true,
            })
            .await?;
            let _ = state
                .store
                .finish_runtime_job(&job.id, RuntimeJobStatus::Completed, None)
                .await;
            return Ok((None, None, outcome.created_tasks.len(), true, false));
        }
        if run_state == "RUN_STATE_RUNNING" {
            let remaining = MAX_CHILDREN_PER_PARENT.saturating_sub(current_child_count);
            let target_count = job
                .payload_json
                .get("target_count")
                .and_then(Value::as_u64)
                .map(|v| (v as usize).min(remaining))
                .unwrap_or(remaining);
            return Ok((
                Some((
                    job.clone(),
                    parent,
                    cid.to_string(),
                    existing_children_ids,
                    target_count,
                )),
                None,
                0,
                false,
                false,
            ));
        }
    }

    // Case C: Interrupted without re-attachable live conversation -> mark Failed and check retry cap.
    let _ = state
        .store
        .finish_runtime_job(
            &job.id,
            RuntimeJobStatus::Failed,
            Some("interrupted by server restart"),
        )
        .await;
    let attempts = state
        .store
        .count_runtime_jobs_for_task(run_id, &job.task_id, RuntimeJobKind::Decompose)
        .await?;
    if attempts < MAX_RECOVERY_ATTEMPTS {
        Ok((None, Some(job.clone()), 0, false, false))
    } else {
        let _ = state
            .store
            .append_audit_event(
                workspace_id,
                run_id,
                Some(&job.task_id),
                Some(&agent_id),
                "task.decompose_failed",
                "system:recovery",
                json!({
                    "provider": provider,
                    "transport": transport,
                    "conversation_id": job.conversation_id,
                    "error": "recovery attempt limit exceeded",
                    "recovered": true,
                }),
            )
            .await;
        Ok((None, None, 0, false, true))
    }
}

/// Triggers idempotent crash/error recovery for a single workflow `run_id`.
pub async fn recover_run(state: &AppState, run_id: &str) -> LokiroResult<RecoveryReport> {
    let recover_lock = state
        .parent_session_lock("__recover_run__".to_string(), run_id.to_string())
        .await;
    let _recover_guard = recover_lock.lock_owned().await;

    {
        let mut active = state.active_runs.write().await;
        active.retain(|_, handle| !handle.is_finished());
        if active.contains_key(run_id) {
            return Ok(RecoveryReport::default());
        }
    }

    let run = state.store.get_run(run_id).await?;
    if !matches!(
        run.status,
        lokiro_core::RunStatus::Running | lokiro_core::RunStatus::WaitingApproval
    ) {
        return Ok(RecoveryReport::default());
    }

    let mut report = RecoveryReport::default();
    let rt_state = reconstruct_legacy_run_state_if_needed(state, &run).await?;
    report.expired_approvals = state
        .store
        .expire_orphaned_command_approvals(run_id, "server restarted while awaiting command approval")
        .await?;

    let active_jobs = state.store.list_active_runtime_jobs(Some(run_id)).await?;
    let mut decompose_jobs = Vec::new();
    let mut step_jobs = Vec::new();
    for job in active_jobs {
        match job.job_kind {
            RuntimeJobKind::Decompose => decompose_jobs.push(job),
            RuntimeJobKind::Step | RuntimeJobKind::SharedGroup => step_jobs.push(job),
        }
    }

    let run_steps = state.store.list_run_steps(run_id).await?;
    if run.status == lokiro_core::RunStatus::Running
        && !rt_state.decomposing
        && decompose_jobs.is_empty()
        && run_steps.is_empty()
    {
        let _ = state
            .store
            .update_run_status(run_id, lokiro_core::RunStatus::Completed, "system:recovery")
            .await?;
        report.completed_empty_runs += 1;
        report.recovered_runs = 1;
        let _ = state
            .store
            .append_audit_event(
                &run.workspace_id,
                Some(run_id),
                None,
                None,
                "run.recovered",
                "system:recovery",
                serde_json::to_value(&report).unwrap_or_else(|_| json!({})),
            )
            .await;
        return Ok(report);
    }

    let ag_adapter = resolve_antigravity_adapter_for_recovery(state).await;
    let run_override = run_model_override(&state.store, run_id).await;
    let use_mock = rt_state.dispatch_mode == RunDispatchMode::Mock;

    // 1. Recover interrupted Decompose jobs.
    let mut bg_reattach_decomposes = Vec::new();
    let mut bg_retry_decomposes = Vec::new();
    let mut finalized_created_total = 0usize;

    for job in &decompose_jobs {
        match recover_decomposing_job_sync_or_queue(
            state,
            job,
            &run.workspace_id,
            Some(run_id),
            ag_adapter.as_ref(),
        )
        .await
        {
            Ok((reattach_opt, retry_opt, created, finalized, failed)) => {
                finalized_created_total += created;
                if finalized {
                    report.finalized_decomposes += 1;
                }
                if failed {
                    report.failed_decomposes += 1;
                }
                if let Some(item) = reattach_opt {
                    report.reattached_decomposes += 1;
                    bg_reattach_decomposes.push(item);
                }
                if let Some(item) = retry_opt {
                    report.retried_decomposes += 1;
                    bg_retry_decomposes.push(item);
                }
            }
            Err(err) => {
                tracing::warn!(%run_id, job_id = %job.id, error = %err, "failed to recover decompose job");
                let _ = state
                    .store
                    .finish_runtime_job(&job.id, RuntimeJobStatus::Failed, Some(&err.to_string()))
                    .await;
                report.failed_decomposes += 1;
            }
        }
    }

    let mut spawned_bg_decompose = false;
    if !bg_reattach_decomposes.is_empty() || !bg_retry_decomposes.is_empty() {
        spawned_bg_decompose = true;
        let _ = state.store.set_run_decomposing(run_id, true).await;
        let mut still_decomposing: HashSet<String> = HashSet::new();
        for (j, _, _, _, _) in &bg_reattach_decomposes {
            still_decomposing.insert(j.task_id.clone());
        }
        for j in &bg_retry_decomposes {
            still_decomposing.insert(j.task_id.clone());
        }
        let _ = recompile_and_replan_run(state, run_id, &still_decomposing).await;

        let state_c = state.clone();
        let ws_id_c = run.workspace_id.clone();
        let run_id_c = run.id.clone();
        let override_c = run_override.clone();
        let ag_bg = ag_adapter.clone();
        let handle = tokio::spawn(async move {
            let sem = Arc::new(Semaphore::new(MAX_PARALLEL_DECOMPOSES));
            let mut join_set: JoinSet<(String, usize)> = JoinSet::new();

            if let Some(ag) = ag_bg {
                for (job, parent, cid, existing_ids, target_count) in bg_reattach_decomposes {
                    let sem_c = Arc::clone(&sem);
                    let st = state_c.clone();
                    let ws = ws_id_c.clone();
                    let rid = run_id_c.clone();
                    let ag_c = ag.clone();
                    join_set.spawn(async move {
                        let _permit = sem_c.acquire_owned().await;
                        let provider = job.provider.unwrap_or(AgentProvider::Antigravity);
                        let transport = job
                            .transport
                            .unwrap_or(AgentTransport::AntigravityConversation);
                        let agent_id = job.agent_id.clone().unwrap_or_else(|| {
                            format!("planner-{}-{}", provider.as_str(), short_id(&job.task_id))
                        });
                        let (events_tx, mut events_rx) = mpsc::channel(32);
                        let relay = tokio::spawn(async move {
                            while events_rx.recv().await.is_some() {}
                        });
                        let step_id = format!("decompose-{}", short_id(&job.task_id));
                        let outcome_res = ag_c
                            .attach_and_wait(
                                step_id,
                                job.task_id.clone(),
                                cid.clone(),
                                job.model.clone(),
                                events_tx,
                            )
                            .await;
                        let _ = relay.await;
                        let mut created = 0usize;
                        match outcome_res {
                            Ok(outcome) => {
                                let eff_model = outcome
                                    .raw_output
                                    .as_ref()
                                    .and_then(|v| {
                                        v.get("effective_model")
                                            .or_else(|| v.get("resolved_model"))
                                            .and_then(Value::as_str)
                                    })
                                    .map(ToString::to_string)
                                    .or_else(|| job.model.clone());
                                let telemetry = resolve_model_telemetry(
                                    provider,
                                    transport,
                                    eff_model,
                                    job.effort,
                                );
                                let generated_title =
                                    extract_generated_title_from_outcome(&outcome);
                                match finalize_decompose_outcome(FinalizeDecomposeParams {
                                    state: &st,
                                    workspace_id: &ws,
                                    run_id: Some(&rid),
                                    parent: &parent,
                                    agent_id: &agent_id,
                                    provider,
                                    transport,
                                    telemetry: &telemetry,
                                    conversation_id: Some(cid),
                                    generated_title,
                                    summary: outcome.summary,
                                    prompt_text: None,
                                    system_prefix: None,
                                    prefix_sha256: None,
                                    seen_doc_versions: BTreeMap::new(),
                                    existing_children_ids: existing_ids,
                                    target_count,
                                    recovered: true,
                                })
                                .await
                                {
                                    Ok(dec) => {
                                        created = dec.created_tasks.len();
                                        let _ = st
                                            .store
                                            .finish_runtime_job(
                                                &job.id,
                                                RuntimeJobStatus::Completed,
                                                None,
                                            )
                                            .await;
                                    }
                                    Err(err) => {
                                        let _ = st
                                            .store
                                            .finish_runtime_job(
                                                &job.id,
                                                RuntimeJobStatus::Failed,
                                                Some(&err.to_string()),
                                            )
                                            .await;
                                    }
                                }
                            }
                            Err(err) => {
                                let _ = st
                                    .store
                                    .finish_runtime_job(
                                        &job.id,
                                        RuntimeJobStatus::Failed,
                                        Some(&err.to_string()),
                                    )
                                    .await;
                            }
                        }
                        (job.task_id, created)
                    });
                }
            }

            for job in bg_retry_decomposes {
                let sem_c = Arc::clone(&sem);
                let st = state_c.clone();
                let ws = ws_id_c.clone();
                let rid = run_id_c.clone();
                let ov = override_c.clone();
                join_set.spawn(async move {
                    let _permit = sem_c.acquire_owned().await;
                    let requested = job
                        .payload_json
                        .get("requested_count")
                        .and_then(Value::as_u64)
                        .map(|v| v as usize);
                    let hint = job
                        .payload_json
                        .get("hint")
                        .and_then(Value::as_str)
                        .map(ToString::to_string);
                    let job_mock = job
                        .payload_json
                        .get("use_mock")
                        .and_then(Value::as_bool)
                        .unwrap_or(use_mock);
                    let created = decompose_task_top_down_in_run(
                        &st,
                        &ws,
                        Some(&rid),
                        &job.task_id,
                        requested,
                        hint.as_deref(),
                        job_mock,
                        ov.as_ref(),
                        None,
                    )
                    .await
                    .map(|o| o.created_tasks.len())
                    .unwrap_or(0);
                    (job.task_id, created)
                });
            }

            let mut total_created = finalized_created_total;
            while let Some(joined) = join_set.join_next().await {
                if let Ok((tid, created)) = joined {
                    still_decomposing.remove(&tid);
                    total_created += created;
                    if let Ok(latest) = state_c.store.get_run(&run_id_c).await
                        && !matches!(
                            latest.status,
                            lokiro_core::RunStatus::Running | lokiro_core::RunStatus::WaitingApproval
                        )
                    {
                        join_set.abort_all();
                        break;
                    }
                    let _ = recompile_and_replan_run(&state_c, &run_id_c, &still_decomposing).await;
                    if use_mock {
                        let _ = dispatch_mock_wave(&state_c, &run_id_c).await;
                    } else {
                        let _ = dispatch_live_wave(&state_c, &run_id_c).await;
                    }
                }
            }

            let _ = state_c.store.set_run_decomposing(&run_id_c, false).await;
            let _ = state_c.store.advance_run_waves(&run_id_c).await;
            let _ = state_c
                .store
                .append_audit_event(
                    &ws_id_c,
                    Some(&run_id_c),
                    None,
                    None,
                    "run.decomposing_completed",
                    "system:recovery",
                    json!({ "created_subtasks": total_created, "recovered": true }),
                )
                .await;
            if use_mock {
                let _ = dispatch_mock_wave(&state_c, &run_id_c).await;
            } else {
                let _ = dispatch_live_wave(&state_c, &run_id_c).await;
            }
            state_c.active_runs.write().await.remove(&run_id_c);
        });
        state
            .active_runs
            .write()
            .await
            .insert(run_id.to_string(), handle);
    } else if rt_state.decomposing || !decompose_jobs.is_empty() {
        let _ = recompile_and_replan_run(state, run_id, &HashSet::new()).await;
        let _ = state.store.set_run_decomposing(run_id, false).await;
        let _ = state.store.advance_run_waves(run_id).await;
        let _ = state
            .store
            .append_audit_event(
                &run.workspace_id,
                Some(run_id),
                None,
                None,
                "run.decomposing_completed",
                "system:recovery",
                json!({
                    "created_subtasks": finalized_created_total,
                    "recovered": true,
                }),
            )
            .await;
    }

    // 2. Recover interrupted Step / SharedGroup jobs & stuck claimed/running steps.
    let mut step_job_by_task: HashMap<String, RuntimeJob> = HashMap::new();
    for job in step_jobs {
        step_job_by_task.insert(job.task_id.clone(), job);
    }
    let mut interrupted_task_ids: BTreeSet<String> = step_job_by_task.keys().cloned().collect();
    for step in &run_steps {
        if matches!(
            step.status,
            TaskStatus::Claimed | TaskStatus::Running
        ) {
            interrupted_task_ids.insert(step.task_id.clone());
        }
    }

    let latest_run = state.store.get_run(run_id).await.unwrap_or(run);
    for task_id in interrupted_task_ids {
        {
            let in_flight = state.in_flight_steps.lock().await;
            if in_flight.contains(&(run_id.to_string(), task_id.clone())) {
                continue;
            }
        }
        let job_opt = step_job_by_task.remove(&task_id);
        let task_opt = state.store.get_task(&task_id).await.ok();
        let step_opt = run_steps.iter().find(|s| s.task_id == task_id);

        if let Some(ref task) = task_opt
            && !matches!(task.status, TaskStatus::Claimed | TaskStatus::Running)
        {
            if let Some(ref job) = job_opt {
                let _ = state
                    .store
                    .finish_runtime_job(&job.id, RuntimeJobStatus::Completed, None)
                    .await;
            }
            continue;
        }

        if let Some(ref job) = job_opt
            && (job.transport == Some(AgentTransport::AntigravityConversation)
                || (job.transport.is_none() && job.conversation_id.is_some()))
            && let (Some(ag), Some(cid), Some(task)) = (
                ag_adapter.as_ref(),
                job.conversation_id.as_deref(),
                task_opt.as_ref(),
            )
            && let Ok(conv) = ag.get_conversation(cid).await
        {
            let (conv_state, summary, _) = extract_conversation_state_and_summary(&conv);
            let agent_id = job
                .agent_id
                .clone()
                .or_else(|| step_opt.and_then(|s| s.agent_id.clone()))
                .unwrap_or_else(|| format!("live-recovered-{}", short_id(&task_id)));
            if conv_state == "RUN_STATE_IDLE" {
                let worktree_pair = take_pending_worktree_merge_item(&state.store, run_id, &task_id)
                    .await
                    .map(|p| (p.worktree, p.target_branch));
                match reconcile_task_outcome(
                    state,
                    &latest_run.workspace_id,
                    run_id,
                    &latest_run.compiled_plan,
                    task,
                    &agent_id,
                    &summary,
                    worktree_pair,
                )
                .await
                {
                    Ok(()) => {
                        let _ = state
                            .store
                            .finish_runtime_job(&job.id, RuntimeJobStatus::Completed, None)
                            .await;
                    }
                    Err(err) => {
                        let _ = state
                            .store
                            .finish_runtime_job(
                                &job.id,
                                RuntimeJobStatus::Failed,
                                Some(&err.to_string()),
                            )
                            .await;
                    }
                }
                report.reattached_steps += 1;
                continue;
            } else if conv_state == "RUN_STATE_RUNNING" {
                let can_claim = {
                    let mut in_flight = state.in_flight_steps.lock().await;
                    in_flight.insert((run_id.to_string(), task_id.clone()))
                };
                if can_claim {
                    let st = state.clone();
                    let ag_c = ag.clone();
                    let job_c = job.clone();
                    let task_c = task.clone();
                    let plan_c = latest_run.compiled_plan.clone();
                    let ws_c = latest_run.workspace_id.clone();
                    let rid_c = latest_run.id.clone();
                    let step_id_c = step_opt
                        .map(|s| s.id.clone())
                        .unwrap_or_else(|| format!("step-{}", short_id(&task_id)));
                    let cid_c = cid.to_string();
                    tokio::spawn(async move {
                        let (events_tx, mut events_rx) = mpsc::channel(32);
                        let relay = tokio::spawn(async move {
                            while events_rx.recv().await.is_some() {}
                        });
                        let res = ag_c
                            .attach_and_wait(
                                step_id_c,
                                task_c.id.clone(),
                                cid_c,
                                job_c.model.clone(),
                                events_tx,
                            )
                            .await;
                        let _ = relay.await;
                        match res {
                            Ok(outcome) => {
                                let wt_pair =
                                    take_pending_worktree_merge_item(&st.store, &rid_c, &task_c.id)
                                        .await
                                        .map(|p| (p.worktree, p.target_branch));
                                match reconcile_task_outcome(
                                    &st,
                                    &ws_c,
                                    &rid_c,
                                    &plan_c,
                                    &task_c,
                                    &agent_id,
                                    &outcome.summary,
                                    wt_pair,
                                )
                                .await
                                {
                                    Ok(()) => {
                                        let _ = st
                                            .store
                                            .finish_runtime_job(
                                                &job_c.id,
                                                RuntimeJobStatus::Completed,
                                                None,
                                            )
                                            .await;
                                    }
                                    Err(err) => {
                                        let _ = st
                                            .store
                                            .finish_runtime_job(
                                                &job_c.id,
                                                RuntimeJobStatus::Failed,
                                                Some(&err.to_string()),
                                            )
                                            .await;
                                    }
                                }
                            }
                            Err(err) => {
                                let _ = st
                                    .store
                                    .finish_runtime_job(
                                        &job_c.id,
                                        RuntimeJobStatus::Failed,
                                        Some(&err.to_string()),
                                    )
                                    .await;
                                handle_worker_step_error(
                                    &st,
                                    &ws_c,
                                    &rid_c,
                                    &task_c.id,
                                    &agent_id,
                                    &err,
                                )
                                .await;
                            }
                        }
                        st.in_flight_steps
                            .lock()
                            .await
                            .remove(&(rid_c, task_c.id));
                    });
                    report.reattached_steps += 1;
                    continue;
                }
            }
        }

        if let Some(ref job) = job_opt {
            let _ = state
                .store
                .finish_runtime_job(
                    &job.id,
                    RuntimeJobStatus::Failed,
                    Some("interrupted by server restart"),
                )
                .await;
        }
        let step_attempts = state
            .store
            .count_runtime_jobs_for_task(Some(run_id), &task_id, RuntimeJobKind::Step)
            .await?
            + state
                .store
                .count_runtime_jobs_for_task(Some(run_id), &task_id, RuntimeJobKind::SharedGroup)
                .await?;
        let agent_id = job_opt
            .as_ref()
            .and_then(|j| j.agent_id.clone())
            .or_else(|| step_opt.and_then(|s| s.agent_id.clone()))
            .unwrap_or_else(|| "system:recovery".to_string());

        if step_attempts < MAX_RECOVERY_ATTEMPTS {
            if state
                .store
                .reset_interrupted_step_to_ready(
                    &latest_run.workspace_id,
                    run_id,
                    &task_id,
                    "recovered after server restart",
                )
                .await?
            {
                let _ = state.lease_mgr.release_for_task(&task_id);
                report.reset_steps += 1;
            }
        } else {
            let _ = state
                .store
                .release_or_fail_task(
                    &latest_run.workspace_id,
                    Some(run_id),
                    &task_id,
                    &agent_id,
                    true,
                    "recovery attempt limit exceeded after server restart",
                )
                .await;
            let _ = state.lease_mgr.release_for_task(&task_id);
            report.reset_steps += 1;
        }
    }

    let _ = state.store.advance_run_waves(run_id).await;
    state.reconcile_workspace_leases(&latest_run.workspace_id).await;

    // Reset any worktree conflict left in `resolving` across server restart so it can be retried.
    for rec in state
        .store
        .list_worktree_merge_conflicts(&latest_run.workspace_id, Some(run_id))
        .await
        .unwrap_or_default()
    {
        let guard_key = AppState::conflict_guard_key(&rec.run_id, &rec.incoming_task_id);
        let is_in_flight = state.in_flight_conflicts.lock().await.contains(&guard_key);
        if rec.status == WorktreeConflictStatus::Resolving && !is_in_flight {
            let _ = state
                .store
                .update_worktree_merge_conflict_status(
                    &rec.id,
                    WorktreeConflictStatus::Escalated,
                    None,
                    None,
                    None,
                    Some("conflict resolution interrupted by server restart; ready for retry"),
                )
                .await;
        }
    }
    if report.has_activity() {
        report.recovered_runs = 1;
        let _ = state
            .store
            .increment_run_recovery_attempts(run_id, None)
            .await;
        let _ = state
            .store
            .append_audit_event(
                &latest_run.workspace_id,
                Some(run_id),
                None,
                None,
                "run.recovered",
                "system:recovery",
                serde_json::to_value(&report).unwrap_or_else(|_| json!({})),
            )
            .await;
    }

    if !spawned_bg_decompose
        && let Ok(refreshed_run) = state.store.get_run(run_id).await
        && refreshed_run.status == lokiro_core::RunStatus::Running
    {
        match rt_state.dispatch_mode {
            RunDispatchMode::Mock => {
                let _ = dispatch_mock_wave(state, run_id).await;
            }
            RunDispatchMode::Live => {
                let _ = dispatch_live_wave(state, run_id).await;
            }
            RunDispatchMode::None => {}
        }
    }

    Ok(report)
}

/// Recovers all interrupted runs and standalone decompose jobs at orchestrator startup.
pub async fn recover_orchestrator_state(state: &AppState) -> LokiroResult<RecoveryReport> {
    let mut aggregate = RecoveryReport::default();
    let active_runs = state.store.list_active_runs_all_workspaces().await?;
    for run in active_runs {
        match recover_run(state, &run.id).await {
            Ok(rep) => {
                aggregate.recovered_runs += rep.recovered_runs;
                aggregate.reattached_decomposes += rep.reattached_decomposes;
                aggregate.finalized_decomposes += rep.finalized_decomposes;
                aggregate.retried_decomposes += rep.retried_decomposes;
                aggregate.failed_decomposes += rep.failed_decomposes;
                aggregate.reattached_steps += rep.reattached_steps;
                aggregate.reset_steps += rep.reset_steps;
                aggregate.completed_empty_runs += rep.completed_empty_runs;
                aggregate.expired_approvals += rep.expired_approvals;
            }
            Err(err) => {
                tracing::warn!(run_id = %run.id, error = %err, "startup run recovery failed");
            }
        }
    }

    // Recover standalone (run_id IS NULL) interrupted Decompose jobs.
    let remaining_jobs = state.store.list_active_runtime_jobs(None).await?;
    let standalone_decomposes: Vec<RuntimeJob> = remaining_jobs
        .into_iter()
        .filter(|j| j.run_id.is_none() && j.job_kind == RuntimeJobKind::Decompose)
        .collect();
    if !standalone_decomposes.is_empty() {
        let ag_adapter = resolve_antigravity_adapter_for_recovery(state).await;
        for job in standalone_decomposes {
            let ws_id = job.workspace_id.clone();
            match recover_decomposing_job_sync_or_queue(
                state,
                &job,
                &ws_id,
                None,
                ag_adapter.as_ref(),
            )
            .await
            {
                Ok((Some((re_job, parent, cid, existing_ids, target_count)), _, _, _, _)) => {
                    if let Some(ag) = ag_adapter.clone() {
                        aggregate.reattached_decomposes += 1;
                        let st = state.clone();
                        tokio::spawn(async move {
                            let provider = re_job.provider.unwrap_or(AgentProvider::Antigravity);
                            let transport = re_job
                                .transport
                                .unwrap_or(AgentTransport::AntigravityConversation);
                            let agent_id = re_job.agent_id.clone().unwrap_or_else(|| {
                                format!("planner-{}-{}", provider.as_str(), short_id(&re_job.task_id))
                            });
                            let (events_tx, mut events_rx) = mpsc::channel(16);
                            let relay = tokio::spawn(async move {
                                while events_rx.recv().await.is_some() {}
                            });
                            let step_id = format!("decompose-{}", short_id(&re_job.task_id));
                            match ag
                                .attach_and_wait(
                                    step_id,
                                    re_job.task_id.clone(),
                                    cid.clone(),
                                    re_job.model.clone(),
                                    events_tx,
                                )
                                .await
                            {
                                Ok(outcome) => {
                                    let _ = relay.await;
                                    let telemetry = resolve_model_telemetry(
                                        provider,
                                        transport,
                                        re_job.model.clone(),
                                        re_job.effort,
                                    );
                                    let generated_title =
                                        extract_generated_title_from_outcome(&outcome);
                                    match finalize_decompose_outcome(FinalizeDecomposeParams {
                                        state: &st,
                                        workspace_id: &ws_id,
                                        run_id: None,
                                        parent: &parent,
                                        agent_id: &agent_id,
                                        provider,
                                        transport,
                                        telemetry: &telemetry,
                                        conversation_id: Some(cid),
                                        generated_title,
                                        summary: outcome.summary,
                                        prompt_text: None,
                                        system_prefix: None,
                                        prefix_sha256: None,
                                        seen_doc_versions: BTreeMap::new(),
                                        existing_children_ids: existing_ids,
                                        target_count,
                                        recovered: true,
                                    })
                                    .await
                                    {
                                        Ok(_) => {
                                            let _ = st
                                                .store
                                                .finish_runtime_job(
                                                    &re_job.id,
                                                    RuntimeJobStatus::Completed,
                                                    None,
                                                )
                                                .await;
                                        }
                                        Err(err) => {
                                            let _ = st
                                                .store
                                                .finish_runtime_job(
                                                    &re_job.id,
                                                    RuntimeJobStatus::Failed,
                                                    Some(&err.to_string()),
                                                )
                                                .await;
                                        }
                                    }
                                }
                                Err(err) => {
                                    let _ = relay.await;
                                    let _ = st
                                        .store
                                        .finish_runtime_job(
                                            &re_job.id,
                                            RuntimeJobStatus::Failed,
                                            Some(&err.to_string()),
                                        )
                                        .await;
                                }
                            }
                        });
                    } else {
                        let _ = state
                            .store
                            .finish_runtime_job(
                                &re_job.id,
                                RuntimeJobStatus::Failed,
                                Some("interrupted by server restart"),
                            )
                            .await;
                    }
                }
                Ok((_, Some(retry_job), _, _, _)) => {
                    let _ = state
                        .store
                        .finish_runtime_job(
                            &retry_job.id,
                            RuntimeJobStatus::Failed,
                            Some("interrupted by server restart"),
                        )
                        .await;
                    aggregate.failed_decomposes += 1;
                }
                Ok((_, _, _, finalized, failed)) => {
                    if finalized {
                        aggregate.finalized_decomposes += 1;
                    }
                    if failed {
                        aggregate.failed_decomposes += 1;
                    }
                }
                Err(_) => {
                    let _ = state
                        .store
                        .finish_runtime_job(
                            &job.id,
                            RuntimeJobStatus::Failed,
                            Some("interrupted by server restart"),
                        )
                        .await;
                }
            }
        }
    }

    Ok(aggregate)
}

async fn run_watchdog_tick(state: &AppState) {
    let Ok(active_runs) = state.store.list_active_runs_all_workspaces().await else {
        return;
    };

    {
        let mut guard = state.active_runs.write().await;
        guard.retain(|_, h| !h.is_finished());
    }

    for run in active_runs {
        if state.active_runs.read().await.contains_key(&run.id) {
            continue;
        }
        let rt = state.store.get_run_runtime_state(&run.id).await.ok().flatten();
        let active_jobs = state
            .store
            .list_active_runtime_jobs(Some(&run.id))
            .await
            .unwrap_or_default();
        let steps = state
            .store
            .list_run_steps(&run.id)
            .await
            .unwrap_or_default();

        let has_stuck_step = {
            let in_flight = state.in_flight_steps.lock().await;
            run.status == lokiro_core::RunStatus::Running
                && steps.iter().any(|s| {
                    matches!(
                        s.status,
                        TaskStatus::Claimed | TaskStatus::Running
                    ) && !in_flight.contains(&(run.id.clone(), s.task_id.clone()))
                })
        };
        let is_legacy = rt.is_none();
        let is_stuck_decomposing = rt.as_ref().is_some_and(|s| s.decomposing);
        let is_empty_zombie = run.status == lokiro_core::RunStatus::Running
            && steps.is_empty()
            && !is_stuck_decomposing
            && active_jobs.is_empty();

        if is_legacy || is_stuck_decomposing || !active_jobs.is_empty() || has_stuck_step || is_empty_zombie {
            if let Err(err) = recover_run(state, &run.id).await {
                tracing::debug!(run_id = %run.id, error = %err, "watchdog run recovery skipped/failed");
            }
            continue;
        }

        // Self-healing safeguard: if an active run (`Running` or `WaitingApproval`) has all
        // current-wave steps in `Done`/`Cancelled` with zero in-flight workers, zero active
        // conflicts, and zero pending approvals, advance and dispatch the next wave (or complete).
        if matches!(
            run.status,
            lokiro_core::RunStatus::Running | lokiro_core::RunStatus::WaitingApproval
        ) {
            let wave_steps: Vec<&lokiro_core::RunStep> = steps
                .iter()
                .filter(|s| s.wave_index == run.current_wave)
                .collect();
            let wave_all_done = !wave_steps.is_empty()
                && wave_steps
                    .iter()
                    .all(|s| matches!(s.status, TaskStatus::Done | TaskStatus::Cancelled));
            if wave_all_done {
                let any_in_flight = {
                    let in_flight = state.in_flight_steps.lock().await;
                    wave_steps
                        .iter()
                        .any(|s| in_flight.contains(&(run.id.clone(), s.task_id.clone())))
                };
                if !any_in_flight
                    && !run_has_merge_or_conflict_blockers(state, &run.workspace_id, &run.id).await
                {
                    let has_pending_run_approval = state
                        .store
                        .list_approvals(&run.workspace_id, Some(ApprovalStatus::Pending))
                        .await
                        .unwrap_or_default()
                        .iter()
                        .any(|a| {
                            a.run_id.as_deref() == Some(run.id.as_str())
                                && matches!(
                                    a.kind,
                                    ApprovalKind::TaskCompletion
                                        | ApprovalKind::FileConflictOverride
                                )
                        });
                    if !has_pending_run_approval {
                        advance_and_dispatch_run(state, &run.workspace_id, &run.id).await;
                    }
                }
            }
        }
    }
}

/// Creates an [`ApprovalBridge`] whose incoming runtime approval prompts (e.g., from
/// `CodexAppServerAdapter`) are persisted in Lokiro's `approvals` table and resolved via
/// `AppState::pending_runtime_approvals` when `/api/v1/approvals/{id}/resolve` is called.
pub fn spawn_approval_bridge_relay(
    state: AppState,
    workspace_id: String,
    run_id: Option<String>,
    task_id: Option<String>,
    agent_id: Option<String>,
) -> ApprovalBridge {
    let (bridge, mut rx) = ApprovalBridge::channel(32);
    tokio::spawn(async move {
        while let Some(prompt) = rx.recv().await {
            let approval_id = Uuid::new_v4().to_string();
            let req = ApprovalRequest {
                id: approval_id.clone(),
                workspace_id: workspace_id.clone(),
                run_id: run_id.clone(),
                task_id: task_id.clone(),
                agent_id: agent_id.clone(),
                kind: prompt.request.kind,
                title: prompt.request.title,
                description: prompt.request.description,
                payload: json!({
                    "runtime_request_id": prompt.request.request_id,
                    "details": prompt.request.payload,
                }),
                status: ApprovalStatus::Pending,
                decided_by: None,
                decision_note: None,
                created_at: Utc::now(),
                decided_at: None,
            };

            state
                .register_runtime_approval(approval_id.clone(), prompt.responder)
                .await;

            if let Err(err) = state.store.create_approval(req).await {
                tracing::warn!(%approval_id, error = %err, "failed to persist runtime approval");
                state.relay_runtime_approval(&approval_id, false).await;
            }
        }
    });
    bridge
}

/// Enables mock worker execution for `run_id`: runs Stage 1 Top-Down decomposition across
/// unexpanded human nodes, re-compiles Bottom-Up, and dispatches Wave 0 leaf tasks.
pub async fn dispatch_mock_workers(state: &AppState, run_id: &str) -> LokiroResult<()> {
    let run = state.store.get_run(run_id).await?;
    if !matches!(
        run.status,
        lokiro_core::RunStatus::Running | lokiro_core::RunStatus::Pending
    ) {
        return Ok(());
    }

    let _ = ensure_run_runtime_state(
        &state.store,
        run_id,
        &run.workspace_id,
        RunDispatchMode::Mock,
    )
    .await?;
    let _ = state.store.set_run_decomposing(run_id, true).await;

    let state_c = state.clone();
    let run_id_c = run_id.to_string();
    let handle = tokio::spawn(async move {
        if let Err(err) = run_top_down_decompose_phase(&state_c, &run_id_c, true).await {
            tracing::warn!(run_id = %run_id_c, error = %err, "stage 1 mock decompose phase failed");
        }
        let _ = state_c.store.set_run_decomposing(&run_id_c, false).await;
        if let Err(err) = dispatch_mock_wave(&state_c, &run_id_c).await {
            tracing::warn!(run_id = %run_id_c, error = %err, "dispatch_mock_wave failed after decompose");
        }
    });
    if let Some(prev) = state
        .active_runs
        .write()
        .await
        .insert(run_id.to_string(), handle)
    {
        prev.abort();
    }
    Ok(())
}

/// Enables live runtime execution for `run_id`: runs Stage 1 Top-Down decomposition across
/// unexpanded human nodes, re-compiles Bottom-Up, and dispatches Wave 0 leaf tasks.
pub async fn dispatch_live_workers(state: &AppState, run_id: &str) -> LokiroResult<()> {
    let run = state.store.get_run(run_id).await?;
    if !matches!(
        run.status,
        lokiro_core::RunStatus::Running | lokiro_core::RunStatus::Pending
    ) {
        return Ok(());
    }

    let _ = ensure_run_runtime_state(
        &state.store,
        run_id,
        &run.workspace_id,
        RunDispatchMode::Live,
    )
    .await?;
    let _ = state.store.set_run_decomposing(run_id, true).await;

    let state_c = state.clone();
    let run_id_c = run_id.to_string();
    let handle = tokio::spawn(async move {
        if let Err(err) = run_top_down_decompose_phase(&state_c, &run_id_c, false).await {
            tracing::warn!(run_id = %run_id_c, error = %err, "stage 1 live decompose phase failed");
        }
        let _ = state_c.store.set_run_decomposing(&run_id_c, false).await;
        if let Err(err) = dispatch_live_wave(&state_c, &run_id_c).await {
            tracing::warn!(run_id = %run_id_c, error = %err, "dispatch_live_wave failed after decompose");
        }
    });
    if let Some(prev) = state
        .active_runs
        .write()
        .await
        .insert(run_id.to_string(), handle)
    {
        prev.abort();
    }
    Ok(())
}

async fn cleanup_run_orchestrator_state(
    state: &AppState,
    run_id: &str,
    abort_workers: bool,
) {
    let _ = state.store.set_run_decomposing(run_id, false).await;
    let _ = state.store.delete_shared_sessions_for_scope(run_id).await;
    let _ = state.lease_mgr.release_for_run(run_id);
    if let Ok(run) = state.store.get_run(run_id).await {
        let ws_run_scope = workspace_shared_scope(&run.workspace_id, Some(run_id));
        let _ = state
            .store
            .delete_shared_sessions_for_scope(&ws_run_scope)
            .await;
        state.reconcile_workspace_leases(&run.workspace_id).await;
    }
    if abort_workers {
        let _ = state
            .store
            .cancel_runtime_jobs_for_run(run_id, "workflow run terminated")
            .await;
        if let Some(handle) = state.active_runs.write().await.remove(run_id) {
            handle.abort();
        }
        let orphaned_worktrees = take_all_pending_worktree_merges_items(&state.store, run_id).await;
        for item in orphaned_worktrees {
            let _ = cleanup_worktree_only(state, &item).await;
        }
    }
}

async fn handle_worker_step_error(
    state: &AppState,
    workspace_id: &str,
    run_id: &str,
    task_id: &str,
    fallback_agent_id: &str,
    err: &LokiroError,
) {
    let run = state.store.get_run(run_id).await.ok();
    let task = state.store.get_task(task_id).await.ok();
    let step_agent_id = state
        .store
        .list_run_steps(run_id)
        .await
        .ok()
        .and_then(|steps| steps.into_iter().find(|s| s.task_id == task_id))
        .and_then(|s| s.agent_id);

    if run.as_ref().is_some_and(|r| {
        matches!(
            r.status,
            lokiro_core::RunStatus::Cancelled
                | lokiro_core::RunStatus::Completed
                | lokiro_core::RunStatus::Failed
        )
    }) {
        return;
    }

    if task.as_ref().is_some_and(|t| {
        matches!(
            t.status,
            TaskStatus::Done | TaskStatus::InReview | TaskStatus::Cancelled | TaskStatus::Failed
        )
    }) {
        return;
    }

    // Never clobber a task owned by a different run or external agent.
    if let Some(owner) = task.as_ref().and_then(|t| t.assigned_agent_id.as_deref()) {
        let owned_by_this_step =
            owner == fallback_agent_id || step_agent_id.as_deref() == Some(owner);
        if !owned_by_this_step {
            return;
        }
    }

    let agent_id = task
        .as_ref()
        .and_then(|t| t.assigned_agent_id.clone())
        .or(step_agent_id)
        .unwrap_or_else(|| fallback_agent_id.to_string());

    if run
        .as_ref()
        .is_some_and(|r| r.status == lokiro_core::RunStatus::Paused)
    {
        if task.as_ref().is_some_and(|t| {
            matches!(t.status, TaskStatus::Claimed | TaskStatus::Running)
                && t.assigned_agent_id.as_deref() == Some(agent_id.as_str())
        }) {
            let _ = state
                .store
                .release_or_fail_task(
                    workspace_id,
                    Some(run_id),
                    task_id,
                    &agent_id,
                    false,
                    "workflow run paused",
                )
                .await;
            let _ = state.lease_mgr.release_for_task(task_id);
            state.reconcile_workspace_leases(workspace_id).await;
        }
        return;
    }

    // Conflict errors (e.g., concurrent claim race, already-handed-off task, non-running run)
    // must never fail a task or clobber another worker's active execution.
    if matches!(err, LokiroError::Conflict(_)) {
        return;
    }

    let _ = state
        .store
        .release_or_fail_task(
            workspace_id,
            Some(run_id),
            task_id,
            &agent_id,
            true,
            &err.to_string(),
        )
        .await;
    let _ = state.lease_mgr.release_for_task(task_id);
    state.reconcile_workspace_leases(workspace_id).await;
}

fn in_flight_approval_merges() -> &'static tokio::sync::Mutex<HashMap<(String, String), usize>> {
    static MAP: std::sync::OnceLock<tokio::sync::Mutex<HashMap<(String, String), usize>>> =
        std::sync::OnceLock::new();
    MAP.get_or_init(|| tokio::sync::Mutex::new(HashMap::new()))
}

pub(crate) async fn mark_approval_merge_pending(run_id: &str, task_id: &str) {
    let mut guard = in_flight_approval_merges().lock().await;
    *guard
        .entry((run_id.to_string(), task_id.to_string()))
        .or_insert(0) += 1;
}

pub(crate) async fn clear_approval_merge_pending(run_id: &str, task_id: &str) {
    let mut guard = in_flight_approval_merges().lock().await;
    let key = (run_id.to_string(), task_id.to_string());
    if let Some(count) = guard.get_mut(&key) {
        if *count <= 1 {
            guard.remove(&key);
        } else {
            *count -= 1;
        }
    }
}

fn is_merge_already_in_flight_err(err: &LokiroError) -> bool {
    matches!(err, LokiroError::Conflict(msg) if msg.contains("already in flight"))
}

async fn run_has_merge_or_conflict_blockers(
    state: &AppState,
    workspace_id: &str,
    run_id: &str,
) -> bool {
    let Ok(run) = state.store.get_run(run_id).await else {
        return false;
    };
    let steps = state.store.list_run_steps(run_id).await.unwrap_or_default();
    let wave_task_ids: std::collections::HashSet<&str> = steps
        .iter()
        .filter(|s| s.wave_index == run.current_wave)
        .map(|s| s.task_id.as_str())
        .collect();
    {
        let pending_approvals = in_flight_approval_merges().lock().await;
        if wave_task_ids
            .iter()
            .any(|tid| pending_approvals.contains_key(&(run_id.to_string(), (*tid).to_string())))
        {
            return true;
        }
    }
    {
        let in_flight_conf = state.in_flight_conflicts.lock().await;
        if wave_task_ids
            .iter()
            .any(|tid| in_flight_conf.contains(&AppState::conflict_guard_key(run_id, tid)))
        {
            return true;
        }
    }
    if let Ok(conflicts) = state
        .store
        .list_worktree_merge_conflicts(workspace_id, Some(run_id))
        .await
        && conflicts.iter().any(|c| {
            wave_task_ids.contains(c.incoming_task_id.as_str())
                && matches!(
                    c.status,
                    WorktreeConflictStatus::Resolving | WorktreeConflictStatus::Escalated
                )
        })
    {
        return true;
    }
    if let Ok(approvals) = state
        .store
        .list_approvals(workspace_id, Some(ApprovalStatus::Pending))
        .await
        && approvals.iter().any(|a| {
            a.run_id.as_deref() == Some(run_id) && a.kind == ApprovalKind::FileConflictOverride
        })
    {
        return true;
    }
    false
}

async fn advance_run_waves_for_in_review_task(
    state: &AppState,
    workspace_id: &str,
    run_id: &str,
    task_id: &str,
) {
    // Only synchronize `Running -> WaitingApproval` if the task is STILL `InReview`.
    // If a human already approved it, `handle_approval_resolved` owns advancing waves strictly
    // AFTER the deferred worktree merge / conflict resolution finishes.
    if let Ok(latest) = state.store.get_task(task_id).await
        && latest.status == TaskStatus::InReview
        && !run_has_merge_or_conflict_blockers(state, workspace_id, run_id).await
    {
        let _ = state.store.advance_run_waves(run_id).await;
    }
}

fn advance_and_dispatch_run<'a>(
    state: &'a AppState,
    workspace_id: &'a str,
    run_id: &'a str,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
    Box::pin(async move {
        if is_run_decomposing(&state.store, run_id).await {
            return;
        }
        if run_has_merge_or_conflict_blockers(state, workspace_id, run_id).await {
            return;
        }
        if let Err(err) = state.store.advance_run_waves(run_id).await {
            tracing::debug!(run_id = %run_id, error = %err, "advance_run_waves after merge/cleanup failed");
        }
        state.reconcile_workspace_leases(workspace_id).await;
        match run_dispatch_mode(&state.store, run_id).await {
            RunDispatchMode::Mock => {
                if let Err(err) = dispatch_mock_wave(state, run_id).await {
                    tracing::warn!(run_id = %run_id, error = %err, "dispatch_mock_wave after merge/cleanup failed");
                }
            }
            RunDispatchMode::Live => {
                if let Err(err) = dispatch_live_wave(state, run_id).await {
                    tracing::warn!(run_id = %run_id, error = %err, "dispatch_live_wave after merge/cleanup failed");
                }
            }
            RunDispatchMode::None => {}
        }
    })
}

async fn handle_audit_event(state: &AppState, ev: AuditEvent) {
    match ev.event_type.as_str() {
        "task.handoff" | "run.step_completed" => {
            if let Some(ref rid) = ev.run_id {
                let is_decomposing = is_run_decomposing(&state.store, rid).await;
                let is_in_review = ev
                    .payload
                    .get("task_status")
                    .and_then(Value::as_str)
                    == Some("in_review");
                if is_in_review {
                    if !is_decomposing
                        && let Some(ref tid) = ev.task_id
                    {
                        advance_run_waves_for_in_review_task(state, &ev.workspace_id, rid, tid)
                            .await;
                    }
                    return;
                }
                let defer_to_in_flight_worker = if let Some(ref tid) = ev.task_id {
                    state
                        .in_flight_steps
                        .lock()
                        .await
                        .contains(&(rid.clone(), tid.clone()))
                } else {
                    false
                };
                if defer_to_in_flight_worker {
                    return;
                }
                if run_has_merge_or_conflict_blockers(state, &ev.workspace_id, rid).await {
                    return;
                }
                if !is_decomposing
                    && let Err(err) = state.store.advance_run_waves(rid).await
                {
                    tracing::debug!(run_id = %rid, error = %err, "advance_run_waves on handoff");
                }
                match run_dispatch_mode(&state.store, rid).await {
                    RunDispatchMode::Mock => {
                        if let Err(err) = dispatch_mock_wave(state, rid).await {
                            tracing::warn!(run_id = %rid, error = %err, "dispatch_mock_wave failed");
                        }
                    }
                    RunDispatchMode::Live => {
                        if let Err(err) = dispatch_live_wave(state, rid).await {
                            tracing::warn!(run_id = %rid, error = %err, "dispatch_live_wave failed");
                        }
                    }
                    RunDispatchMode::None => {}
                }
            }
        }
        "task.updated" => {
            if ev.payload.get("status").and_then(Value::as_str) == Some("ready")
                && let Some(ref rid) = ev.run_id
            {
                match run_dispatch_mode(&state.store, rid).await {
                    RunDispatchMode::Mock => {
                        if let Err(err) = dispatch_mock_wave(state, rid).await {
                            tracing::warn!(run_id = %rid, error = %err, "dispatch_mock_wave on task.updated failed");
                        }
                    }
                    RunDispatchMode::Live => {
                        if let Err(err) = dispatch_live_wave(state, rid).await {
                            tracing::warn!(run_id = %rid, error = %err, "dispatch_live_wave on task.updated failed");
                        }
                    }
                    RunDispatchMode::None => {}
                }
            }
        }
        "run.wave_started" | "run.resumed" => {
            if let Some(ref rid) = ev.run_id {
                match run_dispatch_mode(&state.store, rid).await {
                    RunDispatchMode::Mock => {
                        if let Err(err) = dispatch_mock_wave(state, rid).await {
                            tracing::warn!(run_id = %rid, event_type = %ev.event_type, error = %err, "dispatch_mock_wave failed");
                        }
                    }
                    RunDispatchMode::Live => {
                        if let Err(err) = dispatch_live_wave(state, rid).await {
                            tracing::warn!(run_id = %rid, event_type = %ev.event_type, error = %err, "dispatch_live_wave failed");
                        }
                    }
                    RunDispatchMode::None => {}
                }
            }
        }
        "approval.resolved" => {
            if let Some(approval_id) = ev.payload.get("approval_id").and_then(Value::as_str) {
                let approved = ev
                    .payload
                    .get("status")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s == "approved");
                let continue_with_supplement = ev
                    .payload
                    .get("action")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s == "continue_with_supplement");
                if !continue_with_supplement {
                    let state_c = state.clone();
                    let aid = approval_id.to_string();
                    tokio::spawn(async move {
                        handle_approval_resolved(&state_c, &aid, approved, false, false).await;
                    });
                }
            }
        }
        "context.patch_resolved" => {
            let approved = ev
                .payload
                .get("approved")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if approved
                && let Some(proposal_id) = ev.payload.get("proposal_id").and_then(Value::as_str)
            {
                auto_apply_approved_proposal(state, proposal_id).await;
            }
        }
        "run.completed" => {
            if let Some(ref rid) = ev.run_id {
                cleanup_run_orchestrator_state(state, rid, false).await;
            }
        }
        "run.failed" | "run.cancelled" => {
            if let Some(ref rid) = ev.run_id {
                cleanup_run_orchestrator_state(state, rid, true).await;
            }
        }
        _ => {}
    }
}

async fn handle_approval_resolved(
    state: &AppState,
    approval_id: &str,
    approved: bool,
    continue_with_supplement: bool,
    auto_redispatch: bool,
) {
    if !continue_with_supplement && !state.mark_approval_handled(approval_id).await {
        return;
    }

    // 1. Relay to any CodexAppServerAdapter waiting on a oneshot channel.
    state.relay_runtime_approval(approval_id, approved).await;

    let Ok(approval) = state.store.get_approval(approval_id).await else {
        return;
    };

    // 2. Ensure approved ContextPatch proposals are applied to Master Context.
    if approved
        && approval.kind == ApprovalKind::ContextPatch
        && let Some(proposal_id) = approval.payload.get("proposal_id").and_then(Value::as_str)
    {
        auto_apply_approved_proposal(state, proposal_id).await;
    }

    // 3. Complete any deferred Git worktree merge/cleanup and advance waves on TaskCompletion.
    if approval.kind == ApprovalKind::TaskCompletion
        && let (Some(rid), Some(tid)) = (&approval.run_id, &approval.task_id)
    {
        if continue_with_supplement {
            // Ensure run transitions out of waiting_approval if needed before re-dispatching.
            let _ = state.store.advance_run_waves(rid).await;
            let mut mode = run_dispatch_mode(&state.store, rid).await;
            if mode == RunDispatchMode::None && auto_redispatch {
                let _ = ensure_run_runtime_state(
                    &state.store,
                    rid,
                    &approval.workspace_id,
                    RunDispatchMode::Live,
                )
                .await;
                mode = RunDispatchMode::Live;
            }
            // Keep existing worktree & branch so re-dispatch continues from prior changes.
            match mode {
                RunDispatchMode::Mock => {
                    if let Err(err) = dispatch_mock_wave(state, rid).await {
                        tracing::warn!(run_id = %rid, error = %err, "dispatch_mock_wave after supplement failed");
                    }
                }
                RunDispatchMode::Live => {
                    if let Err(err) = dispatch_live_wave(state, rid).await {
                        tracing::warn!(run_id = %rid, error = %err, "dispatch_live_wave after supplement failed");
                    }
                }
                RunDispatchMode::None => {}
            }
            return;
        }

        let pending = take_pending_worktree_merge_item(&state.store, rid, tid).await;
        if let Some(merge_item) = pending {
            if approved {
                let task_title = state
                    .store
                    .get_task(tid)
                    .await
                    .map(|t| t.title)
                    .unwrap_or_else(|_| tid.to_string());
                let worktree_exists = merge_item.worktree.worktree_path.exists();
                let has_commits = if worktree_exists {
                    let (_diff_opt, has_commits) = commit_worktree_and_check_ahead(
                        state,
                        &merge_item.worktree,
                        &merge_item.target_branch,
                        tid,
                        &task_title,
                    )
                    .await;
                    has_commits
                } else {
                    state
                        .worktree_mgr
                        .has_commits_ahead(
                            &merge_item.worktree.repo_root,
                            &merge_item.worktree.branch,
                            &merge_item.target_branch,
                        )
                        .await
                };
                if worktree_exists && !has_commits {
                    let _ = cleanup_worktree_only(state, &merge_item).await;
                } else {
                    match finalize_worktree_merge_or_resolve_conflict(
                        state,
                        &merge_item,
                        approval.agent_id.as_deref(),
                        Some(&approval),
                        None,
                    )
                    .await
                    {
                        Ok(MergeFinalization::Escalated { .. }) => {
                            // Hold wave advancement until the escalated conflict override is resolved.
                            clear_approval_merge_pending(rid, tid).await;
                            return;
                        }
                        Ok(MergeFinalization::Merged { .. }) => {}
                        Err(err) => {
                            if !is_merge_already_in_flight_err(&err) {
                                let _ = persist_pending_worktree_merge(&state.store, &merge_item)
                                    .await;
                                emit_worktree_merge_failed(
                                    state,
                                    &approval.workspace_id,
                                    &merge_item,
                                    approval.agent_id.as_deref(),
                                    &err.to_string(),
                                )
                                .await;
                            }
                            clear_approval_merge_pending(rid, tid).await;
                            tracing::warn!(run_id = %rid, task_id = %tid, error = %err, "deferred worktree merge failed");
                            return;
                        }
                    }
                }
            } else {
                let _ = cleanup_worktree_only(state, &merge_item).await;
            }
        }

        if approved {
            clear_approval_merge_pending(rid, tid).await;
        }

        // Advance waves strictly AFTER deferred worktree merge/cleanup so Wave N+1 sees merged commits
        // and rejected approvals transition the run out of waiting_approval cleanly.
        if !run_has_merge_or_conflict_blockers(state, &approval.workspace_id, rid).await {
            let _ = state.store.advance_run_waves(rid).await;
            state.reconcile_workspace_leases(&approval.workspace_id).await;

            if approved {
                match run_dispatch_mode(&state.store, rid).await {
                    RunDispatchMode::Mock => {
                        if let Err(err) = dispatch_mock_wave(state, rid).await {
                            tracing::warn!(run_id = %rid, error = %err, "dispatch_mock_wave after approval failed");
                        }
                    }
                    RunDispatchMode::Live => {
                        if let Err(err) = dispatch_live_wave(state, rid).await {
                            tracing::warn!(run_id = %rid, error = %err, "dispatch_live_wave after approval failed");
                        }
                    }
                    RunDispatchMode::None => {}
                }
            }
        } else {
            state.reconcile_workspace_leases(&approval.workspace_id).await;
        }
    } else if approval.kind == ApprovalKind::FileConflictOverride
        && let Some(conflict_id) = approval.payload.get("conflict_id").and_then(Value::as_str)
    {
        if approved || continue_with_supplement {
            // `retry_conflict_resolution` handles settling any remaining pending approvals for
            // `conflict_id`, advancing waves, reconciling leases, and dispatching the next wave once.
            if let Err(err) =
                retry_conflict_resolution(state, conflict_id, approval.decision_note.as_deref())
                    .await
            {
                tracing::warn!(
                    %conflict_id,
                    error = %err,
                    "retry_conflict_resolution on FileConflictOverride failed"
                );
                if let Ok(rec) = state.store.get_worktree_merge_conflict(conflict_id).await {
                    let progress = resolve_parent_merge_progress(
                        &state.store,
                        &rec.workspace_id,
                        &rec.run_id,
                        &rec.incoming_task_id,
                        false,
                    )
                    .await;
                    let _ = state
                        .store
                        .append_audit_event(
                            &rec.workspace_id,
                            Some(&rec.run_id),
                            Some(&rec.incoming_task_id),
                            rec.incoming_agent_id.as_deref(),
                            "worktree.merge_failed",
                            "system",
                            json!({
                                "branch": rec.branch,
                                "target_branch": rec.target_branch,
                                "parent_task_id": progress.parent_task_id,
                                "merged_child_count": progress.merged_child_count,
                                "total_child_count": progress.total_child_count,
                                "error": err.to_string(),
                            }),
                        )
                        .await;
                }
            }
        } else {
            let _ = state
                .store
                .update_worktree_merge_conflict_status(
                    conflict_id,
                    WorktreeConflictStatus::Failed,
                    None,
                    None,
                    None,
                    Some("Rejected by human director"),
                )
                .await;
            if let (Some(rid), Some(tid)) = (&approval.run_id, &approval.task_id)
                && let Some(merge_item) = take_pending_worktree_merge_item(&state.store, rid, tid).await
            {
                let _ = cleanup_worktree_only(state, &merge_item).await;
            }
        }
    }
}

async fn auto_apply_approved_proposal(state: &AppState, proposal_id: &str) {
    let Ok(proposal) = state.store.get_context_proposal(proposal_id).await else {
        return;
    };
    if proposal.status != PatchStatus::Approved {
        return;
    }
    let reviewer = proposal
        .reviewed_by
        .as_deref()
        .unwrap_or("orchestrator");
    if let Err(err) = state
        .store
        .apply_context_revision(
            &proposal.doc_id,
            proposal.base_version,
            &proposal.proposed_content,
            &proposal.diff_summary,
            reviewer,
            Some(&proposal.id),
        )
        .await
    {
        tracing::warn!(%proposal_id, error = %err, "failed to auto-apply approved context patch");
    }
}

async fn dispatch_mock_wave(state: &AppState, run_id: &str) -> LokiroResult<()> {
    let run = state.store.get_run(run_id).await?;
    if run.status != lokiro_core::RunStatus::Running {
        return Ok(());
    }

    let workspace = state.store.get_workspace(&run.workspace_id).await?;
    let steps = state.store.list_run_steps(run_id).await?;
    let channels = state
        .store
        .list_channels(&run.workspace_id, Some(run_id))
        .await?;

    let decomposing_tasks_for_run = state
        .store
        .get_active_decomposing_task_ids(run_id)
        .await
        .unwrap_or_default();

    let ready_steps: Vec<_> = steps
        .into_iter()
        .filter(|s| {
            s.wave_index == run.current_wave
                && s.status == TaskStatus::Ready
                && !decomposing_tasks_for_run.contains(&s.task_id)
        })
        .collect();

    for step in ready_steps {
        let key = (run_id.to_string(), step.task_id.clone());
        {
            let mut in_flight = state.in_flight_steps.lock().await;
            if !in_flight.insert(key.clone()) {
                continue;
            }
        }

        let state_cloned = state.clone();
        let workspace_cloned = workspace.clone();
        let plan_cloned = run.compiled_plan.clone();
        let channels_cloned = channels.clone();
        let run_id_owned = run_id.to_string();

        tokio::spawn(async move {
            let res = execute_mock_step(
                &state_cloned,
                &workspace_cloned.id,
                Path::new(&workspace_cloned.root_path),
                &run_id_owned,
                &plan_cloned,
                &channels_cloned,
                &step.id,
                &step.task_id,
                step.lane_index,
            )
            .await;

            state_cloned.in_flight_steps.lock().await.remove(&key);

            if let Err(err) = res {
                tracing::warn!(
                    run_id = %run_id_owned,
                    task_id = %step.task_id,
                    error = %err,
                    "mock worker step execution failed"
                );
                let agent_id = format!(
                    "mock-{}-{}",
                    short_id(&run_id_owned),
                    short_id(&step.task_id)
                );
                handle_worker_step_error(
                    &state_cloned,
                    &workspace_cloned.id,
                    &run_id_owned,
                    &step.task_id,
                    &agent_id,
                    &err,
                )
                .await;
            }
        });
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn execute_mock_step(
    state: &AppState,
    workspace_id: &str,
    workspace_root: &Path,
    run_id: &str,
    compiled_plan: &CompiledPlan,
    channels: &[DiscussionChannel],
    step_id: &str,
    task_id: &str,
    lane_index: usize,
) -> LokiroResult<()> {
    let task = state.store.get_task(task_id).await?;
    let all_tasks = state
        .store
        .list_tasks(workspace_id, None)
        .await
        .unwrap_or_default();
    let is_parent_rollup = is_parent_rollup_task(compiled_plan, &task, &all_tasks);
    let step_phase: &'static str = if is_parent_rollup {
        "optimizing"
    } else {
        "executing"
    };
    let step_role: &'static str = if is_parent_rollup {
        "parent_rollup"
    } else {
        "leaf"
    };
    let child_task_ids = if is_parent_rollup {
        collect_rollup_child_task_ids(compiled_plan, &task, &all_tasks)
    } else {
        Vec::new()
    };

    let agent_id = format!("mock-{}-{}", short_id(run_id), short_id(task_id));
    let agent_name = format!("Mock Worker ({} / lane {})", task.title, lane_index);

    let (working_dir, worktree_pair) = provision_step_worktree(
        state,
        workspace_id,
        workspace_root,
        run_id,
        &task,
        &agent_id,
    )
    .await?;

    let callbacks = Arc::new(StoreMockCallbacks {
        state: state.clone(),
        workspace_id: workspace_id.to_string(),
        run_id: run_id.to_string(),
        task: task.clone(),
        agent_name: agent_name.clone(),
        compiled_plan: compiled_plan.clone(),
        channels: channels.to_vec(),
        worktree: worktree_pair,
    });

    let config = MockAgentConfig {
        step_delay: Duration::from_millis(10),
        file_write: None,
        discussion_message: None,
        handoff_summary: None,
        simulate_failure: task
            .metadata
            .get("mock_simulate_failure")
            .and_then(Value::as_str)
            .map(ToString::to_string),
    };

    let adapter = MockAgentAdapter::new(config).with_callbacks(callbacks);
    let (events_tx, mut events_rx) = mpsc::channel(64);

    let store_for_events = state.store.clone();
    let ws_id_owned = workspace_id.to_string();
    let run_id_owned = run_id.to_string();
    let task_id_owned = task_id.to_string();
    let agent_id_owned = agent_id.clone();

    let events_handle = tokio::spawn(async move {
        while let Some(evt) = events_rx.recv().await {
            if let AdapterEvent::Progress {
                percent: Some(pct),
                message,
                ..
            } = evt
                && (25..100).contains(&pct)
            {
                let _ = store_for_events
                    .report_task_progress(
                        &ws_id_owned,
                        Some(&run_id_owned),
                        &task_id_owned,
                        &agent_id_owned,
                        Some(pct),
                        &message,
                    )
                    .await;
            }
        }
    });

    let task_model = task
        .metadata
        .get("model")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let task_effort = task
        .metadata
        .get("effort")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<lokiro_core::ReasoningEffort>().ok());

    let prompt = format!("Execute task '{}': {}", task.title, task.description);
    let model_hint = task_model.clone();
    let agent_id_for_usage = agent_id.clone();

    let mut dispatch_payload = json!({
        "provider": AgentProvider::Mock,
        "transport": AgentTransport::InProcess,
        "agent_id": agent_id,
        "phase": step_phase,
        "step_role": step_role,
        "child_task_ids": child_task_ids,
        "workspace_id": workspace_id,
        "workspace_root": crate::workspace_path::normalize_workspace_root_path(
            &workspace_root.to_string_lossy()
        ),
    });
    if let Some(ref m) = model_hint
        && let Some(obj) = dispatch_payload.as_object_mut()
    {
        obj.insert("model".to_string(), json!(m));
        obj.insert("requested_model".to_string(), json!(m));
        obj.insert("effective_model".to_string(), json!(m));
    }
    let _ = state
        .store
        .append_audit_event(
            workspace_id,
            Some(run_id),
            Some(task_id),
            Some(&agent_id),
            "orchestrator.step_dispatched",
            "system",
            dispatch_payload,
        )
        .await;

    let mut mock_meta = task.metadata.clone();
    let resolved_ws_root =
        enrich_workspace_exec_metadata(state, &mut mock_meta, workspace_id, workspace_root).await;
    let ctx = ExecutionContext {
        workspace_id: workspace_id.to_string(),
        run_id: Some(run_id.to_string()),
        step_id: step_id.to_string(),
        agent_id,
        task: task.clone(),
        workspace_root: resolved_ws_root,
        working_dir,
        mcp_server_url: Some(format!("http://127.0.0.1:{}/mcp", state.http_port)),
        prompt: prompt.clone(),
        system_prompt: None,
        session_continuation: None,
        cache_key: Some(format!("lokiro:{workspace_id}:{task_id}")),
        conversation_history: Vec::new(),
        model: task_model,
        effort: task_effort,
        approval_handler: None,
        metadata: mock_meta,
    };

    let exec_res = adapter.execute(ctx, events_tx).await;
    let _ = events_handle.await;
    if exec_res.is_err() {
        let task_status = state.store.get_task(task_id).await.ok().map(|t| t.status);
        if !matches!(task_status, Some(TaskStatus::InReview | TaskStatus::Done))
            && let Some(item) = take_pending_worktree_merge_item(&state.store, run_id, task_id).await
        {
            let _ = cleanup_worktree_only(state, &item).await;
        }
    }
    if let Ok(ref outcome) = exec_res {
        record_step_usage(
            state,
            workspace_id,
            Some(run_id),
            Some(task_id),
            Some(step_id),
            Some(&agent_id_for_usage),
            AgentProvider::Mock,
            AgentTransport::InProcess,
            model_hint.as_deref(),
            step_phase,
            &prompt,
            outcome,
        )
        .await;
    }
    exec_res.map(|_| ())
}

struct StoreMockCallbacks {
    state: AppState,
    workspace_id: String,
    run_id: String,
    task: TaskNode,
    agent_name: String,
    compiled_plan: CompiledPlan,
    channels: Vec<DiscussionChannel>,
    worktree: Option<(lokiro_runtime::WorktreeInfo, String)>,
}

impl MockRuntimeCallbacks for StoreMockCallbacks {
    fn on_register(&self, workspace_id: &str, agent_id: &str) -> BoxFuture<'_, LokiroResult<()>> {
        let store = self.state.store.clone();
        let workspace_id = workspace_id.to_string();
        let agent_id = agent_id.to_string();
        let agent_name = self.agent_name.clone();
        let task_meta = self.task.metadata.clone();
        Box::pin(async move {
            let now = Utc::now();
            let mut metadata = json!({ "mock": true });
            let configured_model = clean_non_empty_str(task_meta.get("model").and_then(Value::as_str));
            let configured_effort = task_meta
                .get("effort")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<ReasoningEffort>().ok());
            if configured_model.is_some() || configured_effort.is_some() {
                let telemetry = resolve_model_telemetry(
                    AgentProvider::Mock,
                    AgentTransport::InProcess,
                    configured_model,
                    configured_effort,
                );
                if let Some(obj) = metadata.as_object_mut() {
                    telemetry.write_to_json_object(obj, None);
                }
            }
            store
                .register_agent(AgentInfo {
                    id: agent_id,
                    workspace_id,
                    name: agent_name,
                    provider: AgentProvider::Mock,
                    transport: AgentTransport::InProcess,
                    status: AgentStatus::Idle,
                    capabilities: vec!["mock".to_string(), "code".to_string()],
                    current_task_id: None,
                    last_heartbeat_at: now,
                    metadata,
                    registered_at: now,
                })
                .await?;
            Ok(())
        })
    }

    fn on_claim(&self, task_id: &str, agent_id: &str) -> BoxFuture<'_, LokiroResult<()>> {
        let state = self.state.clone();
        let workspace_id = self.workspace_id.clone();
        let run_id = self.run_id.clone();
        let task_id = task_id.to_string();
        let agent_id = agent_id.to_string();
        Box::pin(async move {
            let claimed = state
                .store
                .claim_task_atomic(&workspace_id, Some(&run_id), &task_id, &agent_id, Some(300))
                .await?;
            state.track_leases(&claimed.leases);
            Ok(())
        })
    }

    fn on_peer_discover(
        &self,
        task_id: &str,
        _agent_id: &str,
    ) -> BoxFuture<'_, LokiroResult<Vec<String>>> {
        let peers = allowed_peers(&self.compiled_plan, task_id);
        Box::pin(async move { Ok(peers) })
    }

    fn on_discussion_post(
        &self,
        task_id: &str,
        agent_id: &str,
        message: &str,
    ) -> BoxFuture<'_, LokiroResult<()>> {
        let store = self.state.store.clone();
        let allowed = allowed_channels(&self.compiled_plan, task_id);
        let channel = self.channels.iter().find(|ch| {
            allowed.contains(&ch.name)
                && (ch.participant_task_ids.is_empty()
                    || ch.participant_task_ids.iter().any(|id| id == task_id))
        });
        let channel_id = channel.map(|ch| ch.id.clone());
        let task_id = task_id.to_string();
        let agent_id = agent_id.to_string();
        let agent_name = self.agent_name.clone();
        let message = message.to_string();

        Box::pin(async move {
            let Some(cid) = channel_id else {
                return Ok(());
            };
            match store
                .post_discussion_message(
                    &cid,
                    &agent_id,
                    &agent_name,
                    SenderType::Agent,
                    Some(&task_id),
                    &message,
                    None,
                )
                .await
            {
                Ok(_) => Ok(()),
                Err(LokiroError::PolicyViolation(_)) => Ok(()),
                Err(e) => Err(e),
            }
        })
    }

    fn on_handoff(
        &self,
        task_id: &str,
        agent_id: &str,
        summary: &str,
    ) -> BoxFuture<'_, LokiroResult<()>> {
        let state = self.state.clone();
        let workspace_id = self.workspace_id.clone();
        let run_id = self.run_id.clone();
        let task = self.task.clone();
        let worktree = self.worktree.clone();
        let task_id = task_id.to_string();
        let agent_id = agent_id.to_string();
        let summary = summary.to_string();

        Box::pin(async move {
            // Optional Master Context patch proposal declared in task metadata.
            if let Some(patch_spec) = task.metadata.get("mock_propose_context_patch") {
                maybe_propose_mock_context_patch(
                    &state,
                    &workspace_id,
                    &task_id,
                    &agent_id,
                    patch_spec,
                )
                .await?;
            }

            let mut diff_summary: Option<String> = None;
            let mut has_commit = false;

            if let Some((ref wt_info, ref target_branch)) = worktree {
                let captured = state
                    .worktree_mgr
                    .capture_diff_summary(&wt_info.worktree_path)
                    .await?;
                if !captured.stat.trim().is_empty() {
                    diff_summary = Some(captured.stat.clone());
                } else if !captured.changed_files.is_empty() {
                    diff_summary = Some(format!("changed: {}", captured.changed_files.join(", ")));
                }
                let commit_msg = format!("lokiro({}): {}", short_id(&run_id), task.title);
                if state
                    .worktree_mgr
                    .commit_worktree_changes(&wt_info.worktree_path, &commit_msg)
                    .await?
                    .is_some()
                    || state
                        .worktree_mgr
                        .has_commits_ahead(&wt_info.repo_root, &wt_info.branch, target_branch)
                        .await
                {
                    has_commit = true;
                }
            }

            // Register pending worktree merge BEFORE submit_task_handoff so an immediate
            // human approval cannot race ahead of pending_worktree_merges registration.
            let pre_registered_merge = worktree.as_ref().map(|(wt_info, target_branch)| {
                PendingWorktreeMerge {
                    worktree: wt_info.clone(),
                    target_branch: target_branch.clone(),
                    run_id: run_id.clone(),
                    task_id: task_id.clone(),
                }
            });
            if has_commit
                && let Some(ref merge_item) = pre_registered_merge
            {
                let _ = persist_pending_worktree_merge(&state.store, merge_item).await;
            }

            let handoff = match state
                .store
                .submit_task_handoff(
                    &workspace_id,
                    Some(&run_id),
                    &task_id,
                    &agent_id,
                    &summary,
                    diff_summary.as_deref(),
                    false,
                )
                .await
            {
                Ok(h) => h,
                Err(err) => {
                    if pre_registered_merge.is_some() {
                        let _ = take_pending_worktree_merge_item(&state.store, &run_id, &task_id).await;
                    }
                    return Err(err);
                }
            };
            let _ = state.lease_mgr.release_for_task(&task_id);
            state.reconcile_workspace_leases(&workspace_id).await;

            if handoff.task_status == TaskStatus::InReview {
                if !has_commit
                    && let Some(merge_item) =
                        take_pending_worktree_merge_item(&state.store, &run_id, &task_id)
                            .await
                            .or(pre_registered_merge)
                {
                    let _ = cleanup_worktree_only(&state, &merge_item).await;
                }
                advance_run_waves_for_in_review_task(&state, &workspace_id, &run_id, &task_id)
                    .await;
            } else if handoff.task_status == TaskStatus::Done {
                if let Some(merge_item) =
                    take_pending_worktree_merge_item(&state.store, &run_id, &task_id)
                        .await
                        .or(pre_registered_merge)
                {
                    if has_commit {
                        match finalize_worktree_merge_or_resolve_conflict(
                            &state,
                            &merge_item,
                            Some(&agent_id),
                            None,
                            None,
                        )
                        .await
                        {
                            Ok(MergeFinalization::Merged { .. }) => {
                                advance_and_dispatch_run(&state, &workspace_id, &run_id).await;
                            }
                            Ok(MergeFinalization::Escalated { .. }) => {
                                // Hold wave advancement until FileConflictOverride resolves.
                            }
                            Err(err) => {
                                if !is_merge_already_in_flight_err(&err) {
                                    let _ = persist_pending_worktree_merge(
                                        &state.store,
                                        &merge_item,
                                    )
                                    .await;
                                    emit_worktree_merge_failed(
                                        &state,
                                        &workspace_id,
                                        &merge_item,
                                        Some(&agent_id),
                                        &err.to_string(),
                                    )
                                    .await;
                                }
                                return Err(err);
                            }
                        }
                    } else {
                        cleanup_worktree_only(&state, &merge_item).await?;
                        advance_and_dispatch_run(&state, &workspace_id, &run_id).await;
                    }
                } else {
                    advance_and_dispatch_run(&state, &workspace_id, &run_id).await;
                }
            }

            Ok(())
        })
    }
}

async fn maybe_propose_mock_context_patch(
    state: &AppState,
    workspace_id: &str,
    task_id: &str,
    agent_id: &str,
    spec: &Value,
) -> LokiroResult<()> {
    let doc = if let Some(doc_id) = spec.get("doc_id").and_then(Value::as_str) {
        state.store.get_context_doc(doc_id).await?
    } else if let Some(slug) = spec.get("slug").and_then(Value::as_str) {
        state
            .store
            .get_context_doc_by_slug(workspace_id, slug)
            .await?
    } else {
        return Ok(());
    };

    let proposed_content = spec
        .get("proposed_content")
        .and_then(Value::as_str)
        .unwrap_or(&doc.content);
    let diff_summary = spec
        .get("diff_summary")
        .and_then(Value::as_str)
        .unwrap_or("Mock agent proposed context update");
    let rationale = spec
        .get("rationale")
        .and_then(Value::as_str)
        .unwrap_or("Update Master Context with task deliverable summary");

    state
        .store
        .propose_context_patch(
            workspace_id,
            &doc.id,
            doc.version,
            proposed_content,
            diff_summary,
            rationale,
            Some(agent_id),
            Some(task_id),
        )
        .await?;

    Ok(())
}

const MAX_CONFLICT_RESOLUTION_ROUNDS: u32 = 2;
const CONFLICT_TRANSCRIPT_MAX_MESSAGES: usize = 12;
const CONFLICT_TRANSCRIPT_MAX_TOTAL_BYTES: usize = 12 * 1024;
const CONFLICT_TRANSCRIPT_MAX_MSG_BYTES: usize = 2 * 1024;
const CONFLICT_STEP_CONTEXT_MAX_BYTES: usize = 2 * 1024;
const CONFLICT_TIMELINE_RUN_WINDOW: usize = 32;
const CONFLICT_TIMELINE_WS_WINDOW: usize = 64;

struct ConflictMemoryTrimGuard;

impl Drop for ConflictMemoryTrimGuard {
    fn drop(&mut self) {
        trim_process_memory(false);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MergeFinalization {
    Merged {
        merge_sha: String,
    },
    Escalated {
        conflict_id: String,
        approval_id: String,
    },
}

#[derive(Debug, Clone)]
enum ConflictRoundOutcome {
    ReadyToMerge { summary: String },
    RetryNeeded { reason: String },
    Escalate { reason: String },
}

fn extract_task_agent_from_timeline(events: Vec<AuditEvent>, task_id: &str) -> Option<String> {
    for ev in events.into_iter().rev() {
        if ev.task_id.as_deref() == Some(task_id)
            && matches!(
                ev.event_type.as_str(),
                "task.handoff" | "orchestrator.step_dispatched" | "task.claimed"
            )
            && let Some(aid) = ev.agent_id.filter(|s| !s.trim().is_empty())
        {
            return Some(aid);
        }
    }
    None
}

async fn resolve_task_agent_id(
    store: &lokiro_store::Store,
    workspace_id: &str,
    run_id: &str,
    task_id: &str,
    hint: Option<&str>,
) -> Option<String> {
    if let Some(h) = hint.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(h.to_string());
    }
    if let Ok(steps) = store.list_run_steps(run_id).await
        && let Some(aid) = steps
            .into_iter()
            .find(|s| s.task_id == task_id)
            .and_then(|s| s.agent_id)
            .filter(|s| !s.trim().is_empty())
    {
        return Some(aid);
    }
    if let Ok(task) = store.get_task(task_id).await
        && let Some(aid) = task.assigned_agent_id.filter(|s| !s.trim().is_empty())
    {
        return Some(aid);
    }
    if let Ok(events) = store
        .list_latest_timeline(
            workspace_id,
            Some(run_id),
            Some(0),
            None,
            Some(CONFLICT_TIMELINE_RUN_WINDOW),
        )
        .await
        && let Some(aid) = extract_task_agent_from_timeline(events, task_id)
    {
        return Some(aid);
    }
    if let Ok(events) = store
        .list_latest_timeline(
            workspace_id,
            None,
            Some(0),
            None,
            Some(CONFLICT_TIMELINE_WS_WINDOW),
        )
        .await
        && let Some(aid) = extract_task_agent_from_timeline(events, task_id)
    {
        return Some(aid);
    }
    None
}

async fn match_merged_events_to_counterparty(
    store: &lokiro_store::Store,
    workspace_id: &str,
    run_id: &str,
    incoming_task_id: &str,
    target_commits: &HashSet<&str>,
    conflicted_paths: &[String],
    events: Vec<AuditEvent>,
) -> Option<(String, Option<String>, Option<String>)> {
    // `list_latest_timeline` returns ascending `seq`, so iterate in reverse for newest-first.
    for ev in events.into_iter().rev() {
        let Some(cp_task_id) = ev.task_id.as_deref().filter(|id| *id != incoming_task_id) else {
            continue;
        };
        let merge_sha = ev
            .payload
            .get("merge_sha")
            .and_then(Value::as_str)
            .map(str::to_string);
        let head_sha = ev
            .payload
            .get("head_sha")
            .and_then(Value::as_str)
            .map(str::to_string);
        let sha_match = merge_sha
            .as_deref()
            .is_some_and(|s| target_commits.contains(s))
            || head_sha
                .as_deref()
                .is_some_and(|s| target_commits.contains(s));
        let file_match = ev
            .payload
            .get("changed_files")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .any(|p| conflicted_paths.iter().any(|cp| cp == p))
            });
        if sha_match || file_match {
            let cp_agent = ev
                .payload
                .get("agent_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or(ev.agent_id.clone());
            let resolved_agent =
                resolve_task_agent_id(store, workspace_id, run_id, cp_task_id, cp_agent.as_deref())
                    .await;
            return Some((cp_task_id.to_string(), resolved_agent, merge_sha));
        }
    }
    None
}

async fn identify_conflicting_counterparty(
    store: &lokiro_store::Store,
    workspace_id: &str,
    run_id: &str,
    incoming_task_id: &str,
    conflict: &MergeConflictDetails,
) -> Option<(String, Option<String>, Option<String>)> {
    let target_commits: HashSet<&str> = conflict
        .conflicted_files
        .iter()
        .flat_map(|f| f.target_commits.iter().map(String::as_str))
        .collect();
    let conflicted_paths: Vec<String> = conflict
        .conflicted_files
        .iter()
        .map(|f| f.path.clone())
        .collect();

    // Stage 1: Prefer most recent `worktree.merged` events within the same run.
    if let Ok(events) = store
        .list_latest_timeline(
            workspace_id,
            Some(run_id),
            Some(0),
            Some("worktree.merged"),
            Some(CONFLICT_TIMELINE_RUN_WINDOW),
        )
        .await
        && let Some(found) = match_merged_events_to_counterparty(
            store,
            workspace_id,
            run_id,
            incoming_task_id,
            &target_commits,
            &conflicted_paths,
            events,
        )
        .await
    {
        return Some(found);
    }

    // Stage 2: Fall back to most recent workspace-wide `worktree.merged` events.
    if let Ok(events) = store
        .list_latest_timeline(
            workspace_id,
            None,
            Some(0),
            Some("worktree.merged"),
            Some(CONFLICT_TIMELINE_WS_WINDOW),
        )
        .await
        && let Some(found) = match_merged_events_to_counterparty(
            store,
            workspace_id,
            run_id,
            incoming_task_id,
            &target_commits,
            &conflicted_paths,
            events,
        )
        .await
    {
        return Some(found);
    }

    // Fallback: match completed tasks in this run whose write_scope overlaps any conflicted file.
    if let Ok(steps) = store.list_run_steps(run_id).await {
        for step in steps {
            if step.task_id == incoming_task_id || step.status != TaskStatus::Done {
                continue;
            }
            if let Ok(t) = store.get_task(&step.task_id).await
                && !t.write_scope.is_empty()
                && scopes_overlap(&t.write_scope, &conflicted_paths)
            {
                let cp_agent = resolve_task_agent_id(
                    store,
                    workspace_id,
                    run_id,
                    &t.id,
                    step.agent_id.as_deref(),
                )
                .await;
                return Some((t.id, cp_agent, None));
            }
        }
    }

    None
}

fn build_conflict_channel_name(incoming_task_id: &str, counterparty_task_id: Option<&str>) -> String {
    match counterparty_task_id {
        Some(cp) => format!("conflict:{}+{}", short_id(incoming_task_id), short_id(cp)),
        None => format!("conflict:{}", short_id(incoming_task_id)),
    }
}

async fn post_conflict_channel_msg(
    store: &lokiro_store::Store,
    channel_id: &str,
    sender_id: &str,
    sender_name: &str,
    sender_type: SenderType,
    task_id: Option<&str>,
    content: &str,
) {
    match store
        .post_discussion_message(
            channel_id,
            sender_id,
            sender_name,
            sender_type,
            task_id,
            content,
            None,
        )
        .await
    {
        Ok(_) => {}
        Err(LokiroError::PolicyViolation(_)) if sender_type == SenderType::Agent => {
            let _ = store
                .post_discussion_message(
                    channel_id,
                    sender_id,
                    sender_name,
                    SenderType::System,
                    task_id,
                    content,
                    None,
                )
                .await;
        }
        Err(err) => {
            tracing::debug!(%channel_id, error = %err, "failed to post conflict channel message");
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn emit_conflict_party_event(
    store: &lokiro_store::Store,
    workspace_id: &str,
    run_id: &str,
    conflict_id: &str,
    channel_id: &str,
    task_id: Option<&str>,
    parent_task_id: Option<&str>,
    agent_id: Option<&str>,
    role: &str,
    phase: &str,
    round: u32,
    summary: &str,
) {
    let actor = agent_id
        .map(|a| format!("agent:{a}"))
        .unwrap_or_else(|| "system".to_string());
    let _ = store
        .append_audit_event(
            workspace_id,
            Some(run_id),
            task_id,
            agent_id,
            "worktree.conflict_party_responded",
            &actor,
            json!({
                "conflict_id": conflict_id,
                "conflict_channel_id": channel_id,
                "parent_task_id": parent_task_id,
                "role": role,
                "phase": phase,
                "round": round,
                "summary": summary,
            }),
        )
        .await;
}

fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_string();
    }
    const SUFFIX: &str = "... [truncated]";
    if max_bytes <= SUFFIX.len() {
        let mut end = max_bytes.min(input.len());
        while end > 0 && !input.is_char_boundary(end) {
            end -= 1;
        }
        return input[..end].to_string();
    }
    let budget = max_bytes - SUFFIX.len();
    let mut end = budget.min(input.len());
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + SUFFIX.len());
    out.push_str(&input[..end]);
    out.push_str(SUFFIX);
    out
}

fn format_bounded_conflict_transcript(
    messages: &[DiscussionMessage],
    max_messages: usize,
    max_total_bytes: usize,
    max_per_msg_bytes: usize,
) -> String {
    if messages.is_empty() || max_messages == 0 || max_total_bytes == 0 {
        return String::new();
    }

    let start = messages.len().saturating_sub(max_messages);
    let tail = &messages[start..];

    let mut selected_rev: Vec<String> = Vec::with_capacity(tail.len());
    let mut used_bytes: usize = 0;

    for msg in tail.iter().rev() {
        let content = truncate_utf8_bytes(&msg.content, max_per_msg_bytes);
        let formatted = format!("- [{}]: {}", msg.sender_name, content);
        let sep_bytes = usize::from(!selected_rev.is_empty());

        if used_bytes + sep_bytes + formatted.len() <= max_total_bytes {
            used_bytes += sep_bytes + formatted.len();
            selected_rev.push(formatted);
        } else if selected_rev.is_empty() {
            // Always retain at least the newest message (safely clipped to total budget).
            selected_rev.push(truncate_utf8_bytes(&formatted, max_total_bytes));
            break;
        } else {
            break;
        }
    }

    selected_rev.reverse();
    selected_rev.join("\n")
}

fn synthesize_counterparty_advisory_from_step(
    cp_task: &TaskNode,
    cp_agent: &str,
    conflicted_paths: &[String],
    handoff_summary: Option<&str>,
    diff_summary: Option<&str>,
    human_guidance: Option<&str>,
) -> Option<String> {
    let handoff = handoff_summary.map(str::trim).filter(|s| !s.is_empty());
    let diff = diff_summary.map(str::trim).filter(|s| !s.is_empty());
    if handoff.is_none() && diff.is_none() {
        return None;
    }

    let mut sections = vec![format!(
        "[Structured Preservation Constraints] Counterparty task `{}` ('{}', agent `{}`) already merged changes affecting [{}]. Preserve its contracts and edits when integrating.",
        cp_task.id,
        cp_task.title,
        cp_agent,
        conflicted_paths.join(", ")
    )];

    if let Some(h) = handoff {
        sections.push(format!(
            "Handoff Summary:\n{}",
            truncate_utf8_bytes(h, CONFLICT_STEP_CONTEXT_MAX_BYTES)
        ));
    }
    if let Some(d) = diff {
        sections.push(format!(
            "Merged Diff Context:\n{}",
            truncate_utf8_bytes(d, CONFLICT_STEP_CONTEXT_MAX_BYTES)
        ));
    }
    if let Some(g) = human_guidance.map(str::trim).filter(|s| !s.is_empty()) {
        sections.push(format!(
            "Human Guidance:\n{}",
            truncate_utf8_bytes(g, CONFLICT_STEP_CONTEXT_MAX_BYTES)
        ));
    }

    Some(sections.join("\n\n"))
}

struct LiveConflictPartyContext {
    binding: ResolvedLiveBinding,
    session_id: Option<String>,
    cache_key: Option<String>,
}

async fn resolve_conflict_session_and_cache_key(
    state: &AppState,
    workspace_id: &str,
    run_id: &str,
    task: &TaskNode,
    binding: &ResolvedLiveBinding,
) -> (Option<String>, Option<String>) {
    let session_key = task
        .parent_task_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&task.id);
    let cache_key = Some(format!("lokiro:{workspace_id}:{session_key}"));

    if !is_resumable_transport(binding.transport) || !shared_conversation_enabled(task) {
        return (None, cache_key);
    }

    let mut prior_session = match load_shared_session(&state.store, run_id, session_key).await {
        Some(s) => Some(s),
        None => load_shared_session(&state.store, &format!("ws:{workspace_id}"), session_key).await,
    };
    if prior_session.is_none() && session_key != task.id {
        prior_session = load_shared_session(&state.store, run_id, &task.id).await;
    }

    if let Some(session) = prior_session
        && session.provider == binding.provider
        && is_resumable_transport(session.transport)
        && session.transport == binding.transport
        && !session.conversation_id.trim().is_empty()
    {
        return (Some(session.conversation_id), cache_key);
    }

    if let Some(meta_conv_id) = task
        .metadata
        .get("shared_conversation_id")
        .or_else(|| task.metadata.get("parent_conversation_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let meta_provider_ok = task
            .metadata
            .get("shared_conversation_provider")
            .and_then(Value::as_str)
            .is_none_or(|p| p == binding.provider.as_str());
        let meta_transport_ok = task
            .metadata
            .get("shared_conversation_transport")
            .and_then(Value::as_str)
            .is_none_or(|t| t == binding.transport.as_str());
        if meta_provider_ok && meta_transport_ok {
            return (Some(meta_conv_id.to_string()), cache_key);
        }
    }

    (None, cache_key)
}

fn resolve_conflict_markers_combined(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut lines = raw.lines().peekable();
    let mut saw_conflict = false;

    while let Some(line) = lines.next() {
        if line.starts_with("<<<<<<<") {
            saw_conflict = true;
            let mut ours = Vec::new();
            let mut theirs = Vec::new();
            let mut in_theirs = false;
            let mut closed = false;
            for inner in lines.by_ref() {
                if inner.starts_with("<<<<<<<") {
                    return None;
                } else if inner.starts_with("=======") {
                    if in_theirs {
                        return None;
                    }
                    in_theirs = true;
                } else if inner.starts_with(">>>>>>>") {
                    if !in_theirs {
                        return None;
                    }
                    closed = true;
                    break;
                } else if in_theirs {
                    theirs.push(inner);
                } else {
                    ours.push(inner);
                }
            }
            if !closed {
                return None;
            }
            // Emit target_branch (theirs during worktree merge) first, then incoming (ours),
            // deduplicating only against the current conflict block's `theirs` in O(1).
            let mut theirs_set: HashSet<&str> = HashSet::with_capacity(theirs.len());
            for l in theirs {
                theirs_set.insert(l);
                out.push_str(l);
                out.push('\n');
            }
            for l in ours {
                if l.trim().is_empty() || !theirs_set.contains(l) {
                    out.push_str(l);
                    out.push('\n');
                }
            }
        } else if line.starts_with("=======") || line.starts_with(">>>>>>>") {
            return None;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }

    if !saw_conflict {
        return Some(raw.to_string());
    }
    Some(out)
}

fn parse_conflict_signoff_verdict(summary: &str) -> (bool, String) {
    let trimmed = summary.trim();
    if let Some(start) = trimmed.find('{')
        && let Some(end) = trimmed.rfind('}')
        && let Ok(val) = serde_json::from_str::<Value>(&trimmed[start..=end])
        && let Some(approved) = val.get("approved").and_then(Value::as_bool)
    {
        let feedback = val
            .get("feedback")
            .and_then(Value::as_str)
            .unwrap_or(trimmed)
            .to_string();
        return (approved, feedback);
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("\"approved\":false")
        || lower.contains("\"approved\": false")
        || lower.starts_with("reject")
        || lower.contains("not approved")
    {
        (false, trimmed.to_string())
    } else {
        (true, trimmed.to_string())
    }
}

fn extract_outcome_conversation_id(outcome: &lokiro_runtime::ExecutionOutcome) -> Option<String> {
    let raw = outcome.raw_output.as_ref()?;
    clean_non_empty_str(
        raw.get("conversation_id")
            .or_else(|| raw.get("thread_id"))
            .or_else(|| raw.get("response_id"))
            .and_then(Value::as_str),
    )
}

fn extract_outcome_preferred_text(outcome: &lokiro_runtime::ExecutionOutcome) -> &str {
    outcome
        .raw_output
        .as_ref()
        .and_then(|v| v.get("assistant_text"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| outcome.summary.trim())
}

const CONFLICT_SYSTEM_PROMPT: &str = "You are participating in Lokiro two-party Git worktree merge conflict resolution. Follow each phase's exact read-only or edit instructions, preserve both parties' invariants, and never run `git commit` or `git merge --abort`.";

#[allow(clippy::too_many_arguments)]
async fn execute_conflict_turn(
    state: &AppState,
    adapter: &dyn RuntimeAdapter,
    workspace_id: &str,
    workspace_root: &Path,
    working_dir: &Path,
    run_id: &str,
    step_id: &str,
    agent_id: &str,
    task: &TaskNode,
    model: Option<String>,
    effort: Option<ReasoningEffort>,
    prompt: String,
    system_prompt: Option<String>,
    session_continuation: Option<SessionContinuation>,
    cache_key: Option<String>,
    conversation_history: Vec<ConversationTurn>,
    fallback_full_prompt: Option<String>,
) -> LokiroResult<(lokiro_runtime::ExecutionOutcome, Option<String>)> {
    let provider = adapter.provider();
    let transport = adapter.transport();
    let (events_tx, mut events_rx) = mpsc::channel(32);
    let store_c = state.store.clone();
    let ws_c = workspace_id.to_string();
    let rid_c = run_id.to_string();
    let tid_c = task.id.clone();
    let aid_c = agent_id.to_string();
    let step_c = step_id.to_string();
    let relay_handle = tokio::spawn(async move {
        let actor = format!("agent:{aid_c}");
        let mut cid: Option<String> = None;
        while let Some(evt) = events_rx.recv().await {
            match evt {
                AdapterEvent::Progress {
                    percent, message, ..
                } => {
                    let _ = store_c
                        .append_audit_event(
                            &ws_c,
                            Some(&rid_c),
                            Some(&tid_c),
                            Some(&aid_c),
                            "task.progress",
                            &actor,
                            json!({
                                "phase": "conflict_resolution",
                                "step_id": step_c,
                                "percent": percent,
                                "message": message,
                            }),
                        )
                        .await;
                }
                AdapterEvent::ConversationState {
                    conversation_id,
                    provider,
                    model,
                    run_state,
                    summary,
                    ..
                } => {
                    if !conversation_id.trim().is_empty() {
                        cid = Some(conversation_id.clone());
                    }
                    let _ = store_c
                        .append_audit_event(
                            &ws_c,
                            Some(&rid_c),
                            Some(&tid_c),
                            Some(&aid_c),
                            "task.conversation_state",
                            &actor,
                            json!({
                                "phase": "conflict_resolution",
                                "step_id": step_c,
                                "conversation_id": conversation_id,
                                "provider": provider,
                                "model": model,
                                "run_state": run_state,
                                "summary": summary,
                            }),
                        )
                        .await;
                }
                _ => {}
            }
        }
        cid
    });
    let mut conflict_meta = task.metadata.clone();
    let resolved_ws_root =
        enrich_workspace_exec_metadata(state, &mut conflict_meta, workspace_id, workspace_root)
            .await;
    if let Some(ref fb) = fallback_full_prompt
        && let Some(obj) = conflict_meta.as_object_mut()
    {
        obj.insert("fallback_full_prompt".to_string(), json!(fb));
    }
    let prompt_for_usage = match system_prompt.as_deref() {
        Some(sys) if !sys.trim().is_empty() && !prompt.starts_with(sys) => {
            format!("{sys}\n\n{prompt}")
        }
        _ => prompt.clone(),
    };
    let model_hint = model.clone();
    let ctx = ExecutionContext {
        workspace_id: workspace_id.to_string(),
        run_id: Some(run_id.to_string()),
        step_id: step_id.to_string(),
        agent_id: agent_id.to_string(),
        task: task.clone(),
        workspace_root: resolved_ws_root,
        working_dir: working_dir.to_path_buf(),
        mcp_server_url: Some(format!("http://127.0.0.1:{}/mcp", state.http_port)),
        prompt,
        system_prompt,
        session_continuation,
        cache_key: cache_key
            .or_else(|| Some(format!("lokiro:{workspace_id}:conflict:{}", task.id))),
        conversation_history,
        model,
        effort,
        approval_handler: None,
        metadata: conflict_meta,
    };
    let outcome = adapter.execute(ctx, events_tx).await?;
    let event_cid = relay_handle.await.ok().flatten();
    let final_cid = event_cid.or_else(|| extract_outcome_conversation_id(&outcome));
    record_step_usage(
        state,
        workspace_id,
        Some(run_id),
        Some(&task.id),
        Some(step_id),
        Some(agent_id),
        provider,
        transport,
        model_hint.as_deref(),
        "conflict_resolution",
        &prompt_for_usage,
        &outcome,
    )
    .await;
    Ok((outcome, final_cid))
}

#[allow(clippy::too_many_arguments)]
async fn run_mock_joint_conflict_resolution(
    state: &AppState,
    ws_id: &str,
    item: &PendingWorktreeMerge,
    conflict_id: &str,
    channel_id: &str,
    incoming_task: &TaskNode,
    incoming_agent_id: &str,
    counterparty_task: Option<&TaskNode>,
    counterparty_agent_id: Option<&str>,
    conflicted_paths: &[String],
    round: u32,
    human_guidance: Option<&str>,
) -> LokiroResult<ConflictRoundOutcome> {
    if let (Some(cp_task), Some(cp_agent)) = (counterparty_task, counterparty_agent_id) {
        let proposal = format!(
            "[Round {round} Proposal] Counterparty task '{}' ({}) requires preserving its merged edits in [{}].{}",
            cp_task.title,
            cp_agent,
            conflicted_paths.join(", "),
            human_guidance
                .map(|g| format!(" Human guidance: {g}"))
                .unwrap_or_default()
        );
        post_conflict_channel_msg(
            &state.store,
            channel_id,
            cp_agent,
            cp_agent,
            SenderType::Agent,
            Some(&cp_task.id),
            &proposal,
        )
        .await;
        emit_conflict_party_event(
            &state.store,
            ws_id,
            &item.run_id,
            conflict_id,
            channel_id,
            Some(&cp_task.id),
            incoming_task.parent_task_id.as_deref(),
            Some(cp_agent),
            "counterparty",
            "proposal",
            round,
            &proposal,
        )
        .await;
    }

    if incoming_task
        .metadata
        .get("mock_conflict_fail")
        .and_then(Value::as_bool)
        == Some(true)
    {
        let reason = "Incoming mock worker simulated unresolvable conflict (mock_conflict_fail=true)".to_string();
        post_conflict_channel_msg(
            &state.store,
            channel_id,
            incoming_agent_id,
            incoming_agent_id,
            SenderType::Agent,
            Some(&incoming_task.id),
            &reason,
        )
        .await;
        emit_conflict_party_event(
            &state.store,
            ws_id,
            &item.run_id,
            conflict_id,
            channel_id,
            Some(&incoming_task.id),
            incoming_task.parent_task_id.as_deref(),
            Some(incoming_agent_id),
            "incoming",
            "resolution",
            round,
            &reason,
        )
        .await;
        return Ok(ConflictRoundOutcome::Escalate { reason });
    }

    for rel in conflicted_paths {
        let full = item.worktree.worktree_path.join(rel);
        let raw = tokio::fs::read_to_string(&full).await.map_err(|e| {
            LokiroError::Runtime(format!("failed to read conflicted file {}: {e}", full.display()))
        })?;
        // `resolve_conflict_markers_combined` guarantees zero conflict markers in `resolved`,
        // avoiding a redundant full-file re-read after writing to disk.
        let Some(resolved) = resolve_conflict_markers_combined(&raw) else {
            return Ok(ConflictRoundOutcome::RetryNeeded {
                reason: format!("malformed conflict markers in {rel}"),
            });
        };
        tokio::fs::write(&full, resolved).await.map_err(|e| {
            LokiroError::Runtime(format!("failed to write resolved file {}: {e}", full.display()))
        })?;
    }

    let resolution_note = format!(
        "[Round {round} Resolution] Incoming task '{}' ({}) combined both parties' edits in [{}] with zero conflict markers.",
        incoming_task.title,
        incoming_agent_id,
        conflicted_paths.join(", ")
    );
    post_conflict_channel_msg(
        &state.store,
        channel_id,
        incoming_agent_id,
        incoming_agent_id,
        SenderType::Agent,
        Some(&incoming_task.id),
        &resolution_note,
    )
    .await;
    emit_conflict_party_event(
        &state.store,
        ws_id,
        &item.run_id,
        conflict_id,
        channel_id,
        Some(&incoming_task.id),
        incoming_task.parent_task_id.as_deref(),
        Some(incoming_agent_id),
        "incoming",
        "resolution",
        round,
        &resolution_note,
    )
    .await;

    if let (Some(cp_task), Some(cp_agent)) = (counterparty_task, counterparty_agent_id) {
        let signoff = format!(
            "{{\"approved\": true, \"feedback\": \"Counterparty '{}' verified preserved edits in [{}].\"}}",
            cp_task.title,
            conflicted_paths.join(", ")
        );
        post_conflict_channel_msg(
            &state.store,
            channel_id,
            cp_agent,
            cp_agent,
            SenderType::Agent,
            Some(&cp_task.id),
            &signoff,
        )
        .await;
        emit_conflict_party_event(
            &state.store,
            ws_id,
            &item.run_id,
            conflict_id,
            channel_id,
            Some(&cp_task.id),
            incoming_task.parent_task_id.as_deref(),
            Some(cp_agent),
            "counterparty",
            "signoff",
            round,
            &signoff,
        )
        .await;
    }

    Ok(ConflictRoundOutcome::ReadyToMerge {
        summary: format!(
            "Joint mock resolution completed in round {round} for [{}]",
            conflicted_paths.join(", ")
        ),
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_live_joint_conflict_resolution(
    state: &AppState,
    ws_id: &str,
    workspace_root: &Path,
    item: &PendingWorktreeMerge,
    conflict_id: &str,
    channel_id: &str,
    channel_name: &str,
    incoming_task: &TaskNode,
    incoming_agent_id: &str,
    counterparty_task: Option<&TaskNode>,
    counterparty_agent_id: Option<&str>,
    in_party: &mut LiveConflictPartyContext,
    cp_party: Option<&mut LiveConflictPartyContext>,
    details: &MergeConflictDetails,
    conflicted_paths: &[String],
    round: u32,
    human_guidance: Option<&str>,
    prior_feedback: Option<&str>,
) -> LokiroResult<ConflictRoundOutcome> {
    if in_party.binding.provider == AgentProvider::Mock
        && cp_party
            .as_deref()
            .is_none_or(|b| b.binding.provider == AgentProvider::Mock)
    {
        return run_mock_joint_conflict_resolution(
            state,
            ws_id,
            item,
            conflict_id,
            channel_id,
            incoming_task,
            incoming_agent_id,
            counterparty_task,
            counterparty_agent_id,
            conflicted_paths,
            round,
            human_guidance,
        )
        .await;
    }

    let Some(in_adapter) = in_party.binding.adapter.as_deref() else {
        return Ok(ConflictRoundOutcome::Escalate {
            reason: in_party
                .binding
                .fallback_reason
                .clone()
                .unwrap_or_else(|| {
                    "No live adapter available for incoming conflicting task".to_string()
                }),
        });
    };

    let mut cp_party = cp_party;

    // Phase 1: Counterparty Agent A advisory proposal (round 1).
    // Fast-path: reuse persisted `handoff_summary` / `diff_summary` from `run_steps` to avoid
    // an unnecessary cold-start read-only LLM turn whenever handoff context is already available.
    let conflict_cache_key = Some(format!("lokiro:{ws_id}:conflict:{conflict_id}"));
    let cp_conflict_key = format!("conflict:{conflict_id}:counterparty");
    let in_conflict_key = format!("conflict:{conflict_id}:incoming");

    async fn resolve_conflict_party_session(
        store: &lokiro_store::Store,
        workspace_id: &str,
        run_id: &str,
        conflict_party_key: &str,
        task_id: &str,
        provider: AgentProvider,
        transport: AgentTransport,
    ) -> (
        Option<SharedConversationSession>,
        Option<SessionContinuation>,
        String,
    ) {
        if !is_resumable_transport(transport) {
            return (None, None, CONFLICT_SYSTEM_PROMPT.to_string());
        }
        let compatible = |s: &SharedConversationSession| {
            s.provider == provider && s.transport == transport && is_resumable_transport(s.transport)
        };
        if let Some(existing) = load_workspace_shared_session(
            store,
            workspace_id,
            Some(run_id),
            conflict_party_key,
        )
        .await
        .filter(compatible)
        {
            let sys = existing
                .frozen_system_prompt
                .clone()
                .unwrap_or_else(|| CONFLICT_SYSTEM_PROMPT.to_string());
            let cont = SessionContinuation::Resume {
                session_id: existing.conversation_id.clone(),
            };
            return (Some(existing), Some(cont), sys);
        }
        let task_key = format!("task:{task_id}");
        if let Some(task_sess) =
            load_workspace_shared_session(store, workspace_id, Some(run_id), &task_key)
                .await
                .filter(compatible)
        {
            let sys = task_sess
                .frozen_system_prompt
                .clone()
                .unwrap_or_else(|| CONFLICT_SYSTEM_PROMPT.to_string());
            let cont = SessionContinuation::Fork {
                session_id: task_sess.conversation_id.clone(),
            };
            return (Some(task_sess), Some(cont), sys);
        }
        (None, None, CONFLICT_SYSTEM_PROMPT.to_string())
    }
    if round == 1
        && let (Some(cp_task), Some(cp_agent)) = (counterparty_task, counterparty_agent_id)
    {
        let synthesized_advisory = if let Ok(steps) = state.store.list_run_steps(&item.run_id).await
            && let Some(cp_step) = steps.into_iter().find(|s| s.task_id == cp_task.id)
        {
            synthesize_counterparty_advisory_from_step(
                cp_task,
                cp_agent,
                conflicted_paths,
                cp_step.handoff_summary.as_deref(),
                cp_step.diff_summary.as_deref(),
                human_guidance,
            )
        } else {
            None
        };

        if let Some(advisory) = synthesized_advisory {
            post_conflict_channel_msg(
                &state.store,
                channel_id,
                cp_agent,
                cp_agent,
                SenderType::Agent,
                Some(&cp_task.id),
                &advisory,
            )
            .await;
            emit_conflict_party_event(
                &state.store,
                ws_id,
                &item.run_id,
                conflict_id,
                channel_id,
                Some(&cp_task.id),
                incoming_task.parent_task_id.as_deref(),
                Some(cp_agent),
                "counterparty",
                "proposal",
                round,
                &advisory,
            )
            .await;
        } else if let Some(cp_ctx) = cp_party.as_deref_mut()
            && let Some(cp_adapter) = cp_ctx.binding.adapter.as_deref()
        {
            let excerpts = details
                .conflicted_files
                .iter()
                .map(|f| format!("### {}\n{}", f.path, f.conflict_excerpt))
                .collect::<Vec<_>>()
                .join("\n\n");
            let (cp_prior, cp_cont_resolved, cp_sys_prompt) = resolve_conflict_party_session(
                &state.store,
                ws_id,
                &item.run_id,
                &cp_conflict_key,
                &cp_task.id,
                cp_ctx.binding.provider,
                cp_ctx.binding.transport,
            )
            .await;
            let proposal_prompt = format!(
                "You are Counterparty Agent `{cp_agent}` for already-merged task `{cp_id}` ('{cp_title}').\n\
                 Incoming task `{in_id}` ('{in_title}', agent `{incoming_agent_id}`) hit a Git merge conflict on branch `{branch}` -> `{target}`.\n\
                 Conflict Channel: `{channel_name}` (id `{channel_id}`)\n\
                 Conflicted Files: {files}\n\
                 {guidance}\n\n\
                 ## Conflict Excerpts\n{excerpts}\n\n\
                 ## Instructions (Read-Only Advisory)\n\
                 1. Do NOT modify files in `{ws_root}`.\n\
                 2. Explain the invariants, contracts, and lines from task '{cp_title}' that MUST be preserved when integrating '{in_title}'.",
                cp_id = cp_task.id,
                cp_title = cp_task.title,
                in_id = incoming_task.id,
                in_title = incoming_task.title,
                branch = item.worktree.branch,
                target = item.target_branch,
                files = conflicted_paths.join(", "),
                guidance = human_guidance
                    .map(|g| format!("Human Guidance: {g}"))
                    .unwrap_or_default(),
                ws_root = workspace_root.display(),
            );
            let step_id = format!("conflict-cp-prop-{}-r{round}", short_id(&cp_task.id));
            let cp_cont = cp_cont_resolved.or_else(|| {
                cp_ctx
                    .session_id
                    .as_ref()
                    .map(|sid| SessionContinuation::Resume {
                        session_id: sid.clone(),
                    })
            });
            let cp_history = cp_prior.as_ref().map(|s| s.turns.clone()).unwrap_or_default();
            let cp_fallback = format!("{cp_sys_prompt}\n\n{proposal_prompt}");
            match execute_conflict_turn(
                state,
                cp_adapter,
                ws_id,
                workspace_root,
                workspace_root,
                &item.run_id,
                &step_id,
                cp_agent,
                cp_task,
                cp_ctx.binding.telemetry.adapter_model.clone(),
                cp_ctx.binding.effort,
                proposal_prompt.clone(),
                Some(cp_sys_prompt.clone()),
                cp_cont,
                conflict_cache_key.clone().or_else(|| cp_ctx.cache_key.clone()),
                cp_history,
                Some(cp_fallback),
            )
            .await
            {
                Ok((out, out_cid)) => {
                    let effective_cid = out_cid.or_else(|| extract_outcome_conversation_id(&out));
                    let preferred = extract_outcome_preferred_text(&out);
                    let msg = if preferred.is_empty() {
                        format!(
                            "Counterparty '{}' provided merge invariants for [{}].",
                            cp_task.title,
                            conflicted_paths.join(", ")
                        )
                    } else {
                        preferred.to_string()
                    };
                    if let Some(cid) = effective_cid {
                        if is_resumable_transport(cp_ctx.binding.transport) {
                            cp_ctx.session_id = Some(cid.clone());
                        }
                        let mut turns = cp_prior.as_ref().map(|s| s.turns.clone()).unwrap_or_default();
                        append_session_turn_bounded(&mut turns, proposal_prompt, msg.clone());
                        let mut sess = cp_prior.unwrap_or(SharedConversationSession {
                            conversation_id: cid.clone(),
                            provider: cp_ctx.binding.provider,
                            transport: cp_ctx.binding.transport,
                            model: cp_ctx.binding.telemetry.effective_model.clone(),
                            turns: Vec::new(),
                            frozen_system_prompt: Some(cp_sys_prompt.clone()),
                            prefix_sha256: Some(short_sha256(&cp_sys_prompt)),
                            seen_doc_versions: BTreeMap::new(),
                            seen_message_ids: Vec::new(),
                            seen_handoff_fingerprints: BTreeMap::new(),
                            seen_supplement_count: 0,
                            seen_task_ids: vec![cp_task.id.clone()],
                        });
                        sess.conversation_id = cid;
                        sess.turns = turns;
                        sess.frozen_system_prompt = Some(cp_sys_prompt);
                        save_workspace_shared_session(
                            &state.store,
                            ws_id,
                            Some(&item.run_id),
                            &cp_conflict_key,
                            &sess,
                        )
                        .await;
                    }
                    post_conflict_channel_msg(
                        &state.store,
                        channel_id,
                        cp_agent,
                        cp_agent,
                        SenderType::Agent,
                        Some(&cp_task.id),
                        &msg,
                    )
                    .await;
                    emit_conflict_party_event(
                        &state.store,
                        ws_id,
                        &item.run_id,
                        conflict_id,
                        channel_id,
                        Some(&cp_task.id),
                        incoming_task.parent_task_id.as_deref(),
                        Some(cp_agent),
                        "counterparty",
                        "proposal",
                        round,
                        &msg,
                    )
                    .await;
                }
                Err(err) => {
                    tracing::warn!(%conflict_id, error = %err, "counterparty proposal turn failed");
                }
            }
        }
    }

    // Phase 2: Incoming Agent B edits files inside isolated worktree with bounded transcript context.
    let (in_prior, in_cont_resolved, in_sys_prompt) = resolve_conflict_party_session(
        &state.store,
        ws_id,
        &item.run_id,
        &in_conflict_key,
        &incoming_task.id,
        in_party.binding.provider,
        in_party.binding.transport,
    )
    .await;

    let transcript_msgs = state
        .store
        .list_discussion_messages(channel_id, None, Some(50))
        .await
        .unwrap_or_default();
    let seen_msg_ids: HashSet<&str> = in_prior
        .as_ref()
        .map(|s| s.seen_message_ids.iter().map(String::as_str).collect())
        .unwrap_or_default();
    let mut updated_in_msg_ids: Vec<String> = in_prior
        .as_ref()
        .map(|s| s.seen_message_ids.clone())
        .unwrap_or_default();
    let full_transcript = format_bounded_conflict_transcript(
        &transcript_msgs,
        CONFLICT_TRANSCRIPT_MAX_MESSAGES,
        CONFLICT_TRANSCRIPT_MAX_TOTAL_BYTES,
        CONFLICT_TRANSCRIPT_MAX_MSG_BYTES,
    );
    let full_file_paths = conflicted_paths
        .iter()
        .map(|f| format!("- `{}`", item.worktree.worktree_path.join(f).display()))
        .collect::<Vec<_>>()
        .join("\n");
    let delta_transcript_lines: Vec<String> = transcript_msgs
        .iter()
        .filter(|m| !seen_msg_ids.contains(m.id.as_str()))
        .map(|m| {
            if !updated_in_msg_ids.iter().any(|id| id == &m.id) {
                updated_in_msg_ids.push(m.id.clone());
            }
            format!("- [{}]: {}", m.sender_name, m.content)
        })
        .collect();
    let effective_transcript = if in_prior.is_some() && round > 1 {
        if delta_transcript_lines.is_empty() {
            "(no new channel messages since prior round)".to_string()
        } else {
            delta_transcript_lines.join("\n")
        }
    } else {
        for m in &transcript_msgs {
            if !updated_in_msg_ids.iter().any(|id| id == &m.id) {
                updated_in_msg_ids.push(m.id.clone());
            }
        }
        full_transcript.clone()
    };

    let build_resolve_prompt = |transcript_body: &str| {
        format!(
            "You are Incoming Agent `{incoming_agent_id}` for task `{in_id}` ('{in_title}').\n\
             Your worktree `{wt_dir}` has an active merge from `{target}` with conflicts in: {files}.\n\
             Conflict Channel: `{channel_name}` (id `{channel_id}`)\n\
             {feedback_line}{guidance_line}\n\n\
             ## Conflicted File Paths (Edit ONLY inside `{wt_dir}`)\n{full_file_paths}\n\n\
             ## Joint Conflict Channel Transcript\n{transcript_body}\n\n\
             ## Instructions\n\
             1. Edit ONLY the conflicted files listed above inside `{wt_dir}` to resolve every `<<<<<<<`, `=======`, and `>>>>>>>` marker while preserving BOTH parties' changes. Do NOT edit files in `{ws_root}`.\n\
             2. Do NOT run `git commit` or `git merge --abort` — Lokiro will verify markers, run counterparty sign-off, commit, and merge.\n\
             3. Complete the entire conflict resolution autonomously in a single turn. Do NOT pause to ask the user questions, request clarification, or wait for follow-up in chat.\n\
             4. Summarize the exact resolution applied.",
            in_id = incoming_task.id,
            in_title = incoming_task.title,
            wt_dir = item.worktree.worktree_path.display(),
            ws_root = workspace_root.display(),
            target = item.target_branch,
            files = conflicted_paths.join(", "),
            feedback_line = prior_feedback
                .map(|f| format!("Prior Round Feedback: {f}\n"))
                .unwrap_or_default(),
            guidance_line = human_guidance
                .map(|g| format!("Human Guidance: {g}\n"))
                .unwrap_or_default(),
        )
    };
    let resolve_prompt = build_resolve_prompt(&effective_transcript);
    let resolve_fallback = format!("{in_sys_prompt}\n\n{}", build_resolve_prompt(&full_transcript));

    let in_step_id = format!("conflict-in-res-{}-r{round}", short_id(&incoming_task.id));
    let in_cont = in_cont_resolved.or_else(|| {
        in_party
            .session_id
            .as_ref()
            .map(|sid| SessionContinuation::Resume {
                session_id: sid.clone(),
            })
    });
    let in_history = in_prior.as_ref().map(|s| s.turns.clone()).unwrap_or_default();
    let (in_outcome, in_out_cid) = match execute_conflict_turn(
        state,
        in_adapter,
        ws_id,
        workspace_root,
        &item.worktree.worktree_path,
        &item.run_id,
        &in_step_id,
        incoming_agent_id,
        incoming_task,
        in_party.binding.telemetry.adapter_model.clone(),
        in_party.binding.effort,
        resolve_prompt.clone(),
        Some(in_sys_prompt.clone()),
        in_cont,
        conflict_cache_key.clone().or_else(|| in_party.cache_key.clone()),
        in_history,
        Some(resolve_fallback),
    )
    .await
    {
        Ok(out) => out,
        Err(err) => {
            return Ok(ConflictRoundOutcome::RetryNeeded {
                reason: format!("Incoming agent conflict resolution turn failed: {err}"),
            });
        }
    };

    let effective_in_cid = in_out_cid.or_else(|| extract_outcome_conversation_id(&in_outcome));
    if is_resumable_transport(in_party.binding.transport)
        && let Some(ref cid) = effective_in_cid
    {
        in_party.session_id = Some(cid.clone());
    }

    let in_preferred = extract_outcome_preferred_text(&in_outcome);
    let in_summary = if in_preferred.is_empty() {
        format!(
            "Incoming agent resolved conflicts in [{}].",
            conflicted_paths.join(", ")
        )
    } else {
        in_preferred.to_string()
    };
    if let Some(cid) = effective_in_cid {
        let mut turns = in_prior.as_ref().map(|s| s.turns.clone()).unwrap_or_default();
        append_session_turn_bounded(&mut turns, resolve_prompt, in_summary.clone());
        let mut sess = in_prior.unwrap_or(SharedConversationSession {
            conversation_id: cid.clone(),
            provider: in_party.binding.provider,
            transport: in_party.binding.transport,
            model: in_party.binding.telemetry.effective_model.clone(),
            turns: Vec::new(),
            frozen_system_prompt: Some(in_sys_prompt.clone()),
            prefix_sha256: Some(short_sha256(&in_sys_prompt)),
            seen_doc_versions: BTreeMap::new(),
            seen_message_ids: Vec::new(),
            seen_handoff_fingerprints: BTreeMap::new(),
            seen_supplement_count: 0,
            seen_task_ids: vec![incoming_task.id.clone()],
        });
        sess.conversation_id = cid;
        sess.turns = turns;
        sess.seen_message_ids = updated_in_msg_ids;
        sess.frozen_system_prompt = Some(in_sys_prompt);
        save_workspace_shared_session(
            &state.store,
            ws_id,
            Some(&item.run_id),
            &in_conflict_key,
            &sess,
        )
        .await;
    }
    post_conflict_channel_msg(
        &state.store,
        channel_id,
        incoming_agent_id,
        incoming_agent_id,
        SenderType::Agent,
        Some(&incoming_task.id),
        &in_summary,
    )
    .await;
    emit_conflict_party_event(
        &state.store,
        ws_id,
        &item.run_id,
        conflict_id,
        channel_id,
        Some(&incoming_task.id),
        incoming_task.parent_task_id.as_deref(),
        Some(incoming_agent_id),
        "incoming",
        "resolution",
        round,
        &in_summary,
    )
    .await;

    let remaining = state
        .worktree_mgr
        .find_remaining_conflict_markers(&item.worktree.worktree_path, conflicted_paths)
        .await?;
    if !remaining.is_empty() {
        let reason = format!(
            "Conflict markers still present in [{}] after round {round}",
            remaining.join(", ")
        );
        post_conflict_channel_msg(
            &state.store,
            channel_id,
            "system",
            "Lokiro Merge Verifier",
            SenderType::System,
            None,
            &reason,
        )
        .await;
        return Ok(ConflictRoundOutcome::RetryNeeded { reason });
    }

    // Phase 3: Counterparty Agent A joint sign-off (reuses binding, session, and cache_key).
    if let (Some(cp_task), Some(cp_agent), Some(cp_ctx)) = (
        counterparty_task,
        counterparty_agent_id,
        cp_party.as_deref_mut(),
    ) && let Some(cp_adapter) = cp_ctx.binding.adapter.as_deref()
    {
        let (cp_prior, cp_cont_resolved, cp_sys_prompt) = resolve_conflict_party_session(
            &state.store,
            ws_id,
            &item.run_id,
            &cp_conflict_key,
            &cp_task.id,
            cp_ctx.binding.provider,
            cp_ctx.binding.transport,
        )
        .await;
        let diff_text = state
            .worktree_mgr
            .capture_conflict_resolution_diff(
                &item.worktree.worktree_path,
                &item.target_branch,
                conflicted_paths,
            )
            .await
            .unwrap_or_default();
        let signoff_prompt = format!(
            "You are Counterparty Agent `{cp_agent}` for task `{cp_id}` ('{cp_title}').\n\
             Incoming Agent `{incoming_agent_id}` ('{in_title}') resolved the conflict in [{}].\n\
             ## Proposed Resolution Diff against `{target}`\n```diff\n{diff_text}\n```\n\n\
             ## Instructions\n\
             Verify that task '{cp_title}' changes and invariants are preserved without regressions. Do NOT modify files.\n\
             Respond with JSON: {{\"approved\": true, \"feedback\": \"...\"}} or {{\"approved\": false, \"feedback\": \"...\"}}.",
            conflicted_paths.join(", "),
            cp_id = cp_task.id,
            cp_title = cp_task.title,
            in_title = incoming_task.title,
            target = item.target_branch,
        );
        let step_id = format!("conflict-cp-sign-{}-r{round}", short_id(&cp_task.id));
        let cp_cont = cp_cont_resolved.or_else(|| {
            cp_ctx
                .session_id
                .as_ref()
                .map(|sid| SessionContinuation::Resume {
                    session_id: sid.clone(),
                })
        });
        let cp_history = cp_prior.as_ref().map(|s| s.turns.clone()).unwrap_or_default();
        let cp_fallback = format!("{cp_sys_prompt}\n\n{signoff_prompt}");
        let (signoff_out, signoff_cid) = match execute_conflict_turn(
            state,
            cp_adapter,
            ws_id,
            workspace_root,
            workspace_root,
            &item.run_id,
            &step_id,
            cp_agent,
            cp_task,
            cp_ctx.binding.telemetry.adapter_model.clone(),
            cp_ctx.binding.effort,
            signoff_prompt.clone(),
            Some(cp_sys_prompt.clone()),
            cp_cont,
            conflict_cache_key.or_else(|| cp_ctx.cache_key.clone()),
            cp_history,
            Some(cp_fallback),
        )
        .await
        {
            Ok(out) => out,
            Err(err) => {
                return Ok(ConflictRoundOutcome::RetryNeeded {
                    reason: format!("Counterparty sign-off turn failed: {err}"),
                });
            }
        };

        let effective_signoff_cid =
            signoff_cid.or_else(|| extract_outcome_conversation_id(&signoff_out));
        let signoff_text = extract_outcome_preferred_text(&signoff_out);
        if let Some(cid) = effective_signoff_cid {
            if is_resumable_transport(cp_ctx.binding.transport) {
                cp_ctx.session_id = Some(cid.clone());
            }
            let mut turns = cp_prior.as_ref().map(|s| s.turns.clone()).unwrap_or_default();
            append_session_turn_bounded(&mut turns, signoff_prompt, signoff_text.to_string());
            let mut sess = cp_prior.unwrap_or(SharedConversationSession {
                conversation_id: cid.clone(),
                provider: cp_ctx.binding.provider,
                transport: cp_ctx.binding.transport,
                model: cp_ctx.binding.telemetry.effective_model.clone(),
                turns: Vec::new(),
                frozen_system_prompt: Some(cp_sys_prompt.clone()),
                prefix_sha256: Some(short_sha256(&cp_sys_prompt)),
                seen_doc_versions: BTreeMap::new(),
                seen_message_ids: Vec::new(),
                seen_handoff_fingerprints: BTreeMap::new(),
                seen_supplement_count: 0,
                seen_task_ids: vec![cp_task.id.clone()],
            });
            sess.conversation_id = cid;
            sess.turns = turns;
            sess.frozen_system_prompt = Some(cp_sys_prompt);
            save_workspace_shared_session(
                &state.store,
                ws_id,
                Some(&item.run_id),
                &cp_conflict_key,
                &sess,
            )
            .await;
        }

        let (approved, feedback) = parse_conflict_signoff_verdict(signoff_text);
        post_conflict_channel_msg(
            &state.store,
            channel_id,
            cp_agent,
            cp_agent,
            SenderType::Agent,
            Some(&cp_task.id),
            signoff_text,
        )
        .await;
        emit_conflict_party_event(
            &state.store,
            ws_id,
            &item.run_id,
            conflict_id,
            channel_id,
            Some(&cp_task.id),
            incoming_task.parent_task_id.as_deref(),
            Some(cp_agent),
            "counterparty",
            "signoff",
            round,
            signoff_text,
        )
        .await;

        if !approved {
            return Ok(ConflictRoundOutcome::RetryNeeded { reason: feedback });
        }
    }

    Ok(ConflictRoundOutcome::ReadyToMerge {
        summary: format!(
            "Joint live resolution approved in round {round}: {in_summary}"
        ),
    })
}

async fn finalize_worktree_merge_or_resolve_conflict(
    state: &AppState,
    item: &PendingWorktreeMerge,
    incoming_agent_hint: Option<&str>,
    approval: Option<&ApprovalRequest>,
    human_guidance: Option<&str>,
) -> LokiroResult<MergeFinalization> {
    let guard_key = AppState::conflict_guard_key(&item.run_id, &item.task_id);
    {
        let mut guard = state.in_flight_conflicts.lock().await;
        if !guard.insert(guard_key.clone()) {
            return Err(LokiroError::Conflict(format!(
                "merge/conflict resolution already in flight for task '{}'",
                item.task_id
            )));
        }
    }

    let result = finalize_worktree_merge_inner(
        state,
        item,
        incoming_agent_hint,
        approval,
        human_guidance,
    )
    .await;

    state.in_flight_conflicts.lock().await.remove(&guard_key);
    result
}

#[derive(Debug, Clone, Default)]
struct ParentMergeProgress {
    parent_task_id: Option<String>,
    merged_child_count: usize,
    total_child_count: usize,
}

async fn resolve_parent_merge_progress(
    store: &lokiro_store::Store,
    ws_id: &str,
    run_id: &str,
    task_id: &str,
    include_current_task: bool,
) -> ParentMergeProgress {
    let incoming_task = store.get_task(task_id).await.ok();
    let parent_task_id = incoming_task.and_then(|t| t.parent_task_id);
    let Some(ref pid) = parent_task_id else {
        return ParentMergeProgress {
            parent_task_id: None,
            merged_child_count: usize::from(include_current_task),
            total_child_count: 0,
        };
    };

    let all_tasks = store.list_tasks(ws_id, None).await.unwrap_or_default();
    let children: Vec<&TaskNode> = all_tasks
        .iter()
        .filter(|t| {
            t.parent_task_id.as_deref() == Some(pid.as_str()) && t.status != TaskStatus::Cancelled
        })
        .collect();
    let total_child_count = children.len();

    let merged_events = store
        .list_latest_timeline(ws_id, Some(run_id), None, Some("worktree.merged"), Some(400))
        .await
        .unwrap_or_default();
    let merged_task_ids: HashSet<String> = merged_events
        .into_iter()
        .filter_map(|ev| ev.task_id)
        .collect();

    let mut merged_child_count = 0usize;
    for child in &children {
        if child.id == task_id {
            if include_current_task {
                merged_child_count += 1;
            }
        } else if merged_task_ids.contains(&child.id)
            || (child.status == TaskStatus::Done
                && child.isolation_mode != IsolationMode::GitWorktree)
        {
            merged_child_count += 1;
        }
    }

    ParentMergeProgress {
        parent_task_id,
        merged_child_count,
        total_child_count,
    }
}

async fn emit_worktree_merge_failed(
    state: &AppState,
    ws_id: &str,
    item: &PendingWorktreeMerge,
    agent_id: Option<&str>,
    err_msg: &str,
) {
    let progress = resolve_parent_merge_progress(
        &state.store,
        ws_id,
        &item.run_id,
        &item.task_id,
        false,
    )
    .await;
    let _ = state
        .store
        .append_audit_event(
            ws_id,
            Some(&item.run_id),
            Some(&item.task_id),
            agent_id,
            "worktree.merge_failed",
            "system",
            json!({
                "branch": item.worktree.branch,
                "target_branch": item.target_branch,
                "parent_task_id": progress.parent_task_id,
                "merged_child_count": progress.merged_child_count,
                "total_child_count": progress.total_child_count,
                "error": err_msg,
            }),
        )
        .await;
}

fn collect_rollup_child_task_ids(
    compiled_plan: &CompiledPlan,
    task: &TaskNode,
    all_tasks: &[TaskNode],
) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for t in all_tasks {
        if t.parent_task_id.as_deref() == Some(task.id.as_str())
            && t.status != TaskStatus::Cancelled
            && seen.insert(t.id.clone())
        {
            ids.push(t.id.clone());
        }
    }
    if let Some(entry) = compiled_plan
        .context_plan
        .iter()
        .find(|c| c.task_id == task.id)
    {
        for uid in &entry.upstream_handoff_task_ids {
            if uid != &task.id && seen.insert(uid.clone()) {
                ids.push(uid.clone());
            }
        }
    }
    ids
}

fn is_parent_rollup_task(
    compiled_plan: &CompiledPlan,
    task: &TaskNode,
    all_tasks: &[TaskNode],
) -> bool {
    if compiled_plan
        .leaf_task_ids
        .iter()
        .any(|id| id == &task.id)
    {
        return false;
    }
    let lane_is_leaf = compiled_plan
        .waves
        .iter()
        .flat_map(|w| w.lanes.iter())
        .find(|l| l.task_id == task.id)
        .is_some_and(|l| l.is_leaf);
    if lane_is_leaf {
        return false;
    }
    !collect_rollup_child_task_ids(compiled_plan, task, all_tasks).is_empty()
}

async fn is_task_actively_running(store: &lokiro_store::Store, task_id: &str) -> bool {
    store
        .get_task(task_id)
        .await
        .is_ok_and(|t| matches!(t.status, TaskStatus::Claimed | TaskStatus::Running))
}

async fn finalize_worktree_merge_inner(
    state: &AppState,
    item: &PendingWorktreeMerge,
    incoming_agent_hint: Option<&str>,
    approval: Option<&ApprovalRequest>,
    human_guidance: Option<&str>,
) -> LokiroResult<MergeFinalization> {
    let ws_id = if let Some(app) = approval {
        app.workspace_id.clone()
    } else {
        state.store.get_run(&item.run_id).await?.workspace_id
    };

    let incoming_agent_id = resolve_task_agent_id(
        &state.store,
        &ws_id,
        &item.run_id,
        &item.task_id,
        incoming_agent_hint,
    )
    .await
    .unwrap_or_else(|| format!("agent-{}", short_id(&item.task_id)));

    let merge_progress_before = resolve_parent_merge_progress(
        &state.store,
        &ws_id,
        &item.run_id,
        &item.task_id,
        false,
    )
    .await;

    let existing_conflict = state
        .store
        .list_worktree_merge_conflicts(&ws_id, Some(&item.run_id))
        .await
        .unwrap_or_default()
        .into_iter()
        .find(|c| {
            c.incoming_task_id == item.task_id
                && c.status != WorktreeConflictStatus::Resolved
        });

    let _ = state
        .store
        .append_audit_event(
            &ws_id,
            Some(&item.run_id),
            Some(&item.task_id),
            Some(&incoming_agent_id),
            "worktree.merge_started",
            "system",
            json!({
                "branch": item.worktree.branch,
                "target_branch": item.target_branch,
                "parent_task_id": merge_progress_before.parent_task_id,
                "merged_child_count": merge_progress_before.merged_child_count,
                "total_child_count": merge_progress_before.total_child_count,
                "agent_id": incoming_agent_id,
            }),
        )
        .await;

    let initial_outcome = {
        let lock = state.repo_lock(item.worktree.repo_root.clone()).await;
        let _guard = lock.lock().await;
        state
            .worktree_mgr
            .merge_worktree_to_base_detailed(
                &item.worktree.repo_root,
                &item.worktree.branch,
                &item.target_branch,
            )
            .await?
    };

    let mut details = match initial_outcome {
        MergeWorktreeOutcome::Merged {
            merge_sha,
            merged_files,
            branch_head_sha,
        } => {
            let resolved_by = if let Some(ref existing) = existing_conflict {
                let merge_progress_after = resolve_parent_merge_progress(
                    &state.store,
                    &ws_id,
                    &item.run_id,
                    &item.task_id,
                    true,
                )
                .await;
                let summary = format!(
                    "Resolved and merged cleanly into '{}' on retry ({})",
                    item.target_branch, merge_sha
                );
                let _ = state
                    .store
                    .update_worktree_merge_conflict_status(
                        &existing.id,
                        WorktreeConflictStatus::Resolved,
                        None,
                        Some(&merge_sha),
                        Some(&summary),
                        None,
                    )
                    .await;
                let _ = state
                    .store
                    .append_audit_event(
                        &ws_id,
                        Some(&item.run_id),
                        Some(&item.task_id),
                        Some(&incoming_agent_id),
                        "worktree.merge_conflict_resolved",
                        "system",
                        json!({
                            "conflict_id": existing.id,
                            "conflict_channel_id": existing.conflict_channel_id,
                            "parent_task_id": merge_progress_after.parent_task_id,
                            "merged_child_count": merge_progress_after.merged_child_count,
                            "total_child_count": merge_progress_after.total_child_count,
                            "incoming_task_id": item.task_id,
                            "incoming_agent_id": incoming_agent_id,
                            "counterparty_task_id": existing.counterparty_task_id,
                            "counterparty_agent_id": existing.counterparty_agent_id,
                            "merge_sha": merge_sha,
                            "rounds_attempted": existing.rounds_attempted,
                            "summary": summary,
                        }),
                    )
                    .await;
                let mut parties = vec![incoming_agent_id.clone()];
                if let Some(ref cpa) = existing.counterparty_agent_id {
                    parties.push(cpa.clone());
                }
                Some(parties)
            } else {
                None
            };
            emit_merged_and_cleanup(
                state,
                &ws_id,
                item,
                &merge_sha,
                branch_head_sha.as_deref(),
                &incoming_agent_id,
                &merged_files,
                resolved_by.as_deref(),
            )
            .await?;
            return Ok(MergeFinalization::Merged { merge_sha });
        }
        MergeWorktreeOutcome::Conflict(d) => d,
    };

    // Repo lock is NOT held across conflict resolution or agent turns.
    // Bound concurrent conflict resolutions to avoid subprocess/memory spikes and trim heap on exit.
    let _conflict_permit = state
        .conflict_resolution_semaphore
        .acquire()
        .await
        .map_err(|_| LokiroError::Internal("conflict resolution semaphore closed".to_string()))?;
    let _trim_guard = ConflictMemoryTrimGuard;

    let cp_info = identify_conflicting_counterparty(
        &state.store,
        &ws_id,
        &item.run_id,
        &item.task_id,
        &details,
    )
    .await;
    let cp_task_id = cp_info
        .as_ref()
        .map(|(tid, _, _)| tid.clone())
        .or_else(|| {
            existing_conflict
                .as_ref()
                .and_then(|c| c.counterparty_task_id.clone())
        });
    let cp_agent_id = cp_info
        .as_ref()
        .and_then(|(_, aid, _)| aid.clone())
        .or_else(|| {
            existing_conflict
                .as_ref()
                .and_then(|c| c.counterparty_agent_id.clone())
        });

    let channel_name = build_conflict_channel_name(&item.task_id, cp_task_id.as_deref());
    let mut participants = vec![item.task_id.clone()];
    if let Some(ref cid) = cp_task_id {
        participants.push(cid.clone());
    }
    let conflicted_paths: Vec<String> = details
        .conflicted_files
        .iter()
        .map(|f| f.path.clone())
        .collect();
    let conflict_channel = state
        .store
        .ensure_conflict_channel(
            &ws_id,
            &item.run_id,
            &channel_name,
            &format!(
                "Joint worktree merge conflict resolution for [{}]",
                conflicted_paths.join(", ")
            ),
            participants,
            40,
        )
        .await?;

    let now = Utc::now();
    let conflict_id = existing_conflict
        .as_ref()
        .map(|c| c.id.clone())
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let prior_rounds = existing_conflict
        .as_ref()
        .map(|c| c.rounds_attempted)
        .unwrap_or(0);

    state
        .store
        .upsert_worktree_merge_conflict(WorktreeMergeConflictRecord {
            id: conflict_id.clone(),
            workspace_id: ws_id.clone(),
            run_id: item.run_id.clone(),
            incoming_task_id: item.task_id.clone(),
            incoming_agent_id: Some(incoming_agent_id.clone()),
            counterparty_task_id: cp_task_id.clone(),
            counterparty_agent_id: cp_agent_id.clone(),
            branch: item.worktree.branch.clone(),
            target_branch: item.target_branch.clone(),
            worktree_path: item.worktree.worktree_path.to_string_lossy().to_string(),
            conflicted_files: conflicted_paths.clone(),
            conflict_channel_id: Some(conflict_channel.id.clone()),
            status: WorktreeConflictStatus::Resolving,
            rounds_attempted: prior_rounds,
            resolved_merge_sha: None,
            resolution_summary: None,
            last_error: None,
            created_at: existing_conflict
                .as_ref()
                .map(|c| c.created_at)
                .unwrap_or(now),
            updated_at: now,
            resolved_at: None,
        })
        .await?;

    let kickoff_msg = format!(
        "Worktree merge conflict detected merging `{}` into `{}`.\nIncoming: task `{}` (agent `{}`)\nCounterparty: task `{}` (agent `{}`)\nConflicted files: {}{}",
        item.worktree.branch,
        item.target_branch,
        item.task_id,
        incoming_agent_id,
        cp_task_id.as_deref().unwrap_or("external"),
        cp_agent_id.as_deref().unwrap_or("unknown"),
        conflicted_paths.join(", "),
        human_guidance
            .map(|g| format!("\nHuman Guidance: {g}"))
            .unwrap_or_default()
    );
    post_conflict_channel_msg(
        &state.store,
        &conflict_channel.id,
        "system",
        "Lokiro Merge Coordinator",
        SenderType::System,
        None,
        &kickoff_msg,
    )
    .await;

    let _ = state
        .store
        .append_audit_event(
            &ws_id,
            Some(&item.run_id),
            Some(&item.task_id),
            Some(&incoming_agent_id),
            "worktree.merge_conflict",
            "system",
            json!({
                "conflict_id": conflict_id,
                "conflict_channel_id": conflict_channel.id,
                "conflict_channel_name": conflict_channel.name,
                "branch": item.worktree.branch,
                "target_branch": item.target_branch,
                "parent_task_id": merge_progress_before.parent_task_id,
                "merged_child_count": merge_progress_before.merged_child_count,
                "total_child_count": merge_progress_before.total_child_count,
                "incoming_task_id": item.task_id,
                "incoming_agent_id": incoming_agent_id,
                "counterparty_task_id": cp_task_id,
                "counterparty_agent_id": cp_agent_id,
                "conflicted_files": conflicted_paths,
            }),
        )
        .await;

    let incoming_task = state.store.get_task(&item.task_id).await?;
    let cp_task = if let Some(ref tid) = cp_task_id {
        state.store.get_task(tid).await.ok()
    } else {
        None
    };
    let dispatch_mode = run_dispatch_mode(&state.store, &item.run_id).await;

    let mut total_rounds = prior_rounds;
    let mut last_failure_reason = String::from("Joint conflict resolution did not complete");
    let mut prior_feedback: Option<String> = None;
    let mut worktree_merge_prepared = false;
    let mut prepared_target_head: Option<String> = None;
    let mut active_unmerged_paths: Vec<String> = Vec::new();
    let mut live_parties: Option<(LiveConflictPartyContext, Option<LiveConflictPartyContext>)> =
        None;

    for round in 1..=MAX_CONFLICT_RESOLUTION_ROUNDS {
        total_rounds += 1;
        let current_paths: Vec<String> = details
            .conflicted_files
            .iter()
            .map(|f| f.path.clone())
            .collect();

        let current_target_head =
            resolve_git_branch_head_sha(&item.worktree.repo_root, &item.target_branch).await;
        let can_reuse_prepared_wt = worktree_merge_prepared
            && prepared_target_head.is_some()
            && prepared_target_head == current_target_head
            && !active_unmerged_paths.is_empty();

        if !can_reuse_prepared_wt {
            // Operates exclusively inside the task's isolated worktree; no shared repo_lock needed.
            active_unmerged_paths = state
                .worktree_mgr
                .prepare_conflict_resolution_worktree(
                    &item.worktree.worktree_path,
                    &item.target_branch,
                )
                .await?;
            prepared_target_head =
                resolve_git_branch_head_sha(&item.worktree.repo_root, &item.target_branch).await;
            worktree_merge_prepared = true;
        }

        let round_outcome = if active_unmerged_paths.is_empty() {
            ConflictRoundOutcome::ReadyToMerge {
                summary: format!(
                    "Merged '{}' cleanly inside worktree during round {round}",
                    item.target_branch
                ),
            }
        } else if dispatch_mode == RunDispatchMode::Mock {
            match run_mock_joint_conflict_resolution(
                state,
                &ws_id,
                item,
                &conflict_id,
                &conflict_channel.id,
                &incoming_task,
                &incoming_agent_id,
                cp_task.as_ref(),
                cp_agent_id.as_deref(),
                &active_unmerged_paths,
                round,
                human_guidance,
            )
            .await
            {
                Ok(o) => o,
                Err(err) => ConflictRoundOutcome::Escalate {
                    reason: err.to_string(),
                },
            }
        } else {
            if live_parties.is_none() {
                let run_override = run_model_override(&state.store, &item.run_id).await;
                let in_binding = resolve_live_binding(
                    state,
                    &ws_id,
                    &item.worktree.repo_root,
                    &incoming_task,
                    run_override.as_ref(),
                )
                .await;
                let (in_session_id, in_cache_key) = resolve_conflict_session_and_cache_key(
                    state,
                    &ws_id,
                    &item.run_id,
                    &incoming_task,
                    &in_binding,
                )
                .await;
                let in_ctx = LiveConflictPartyContext {
                    binding: in_binding,
                    session_id: in_session_id,
                    cache_key: in_cache_key,
                };
                let cp_ctx = if let Some(cp_t) = cp_task.as_ref() {
                    let cp_binding = resolve_live_binding(
                        state,
                        &ws_id,
                        &item.worktree.repo_root,
                        cp_t,
                        run_override.as_ref(),
                    )
                    .await;
                    let (cp_session_id, cp_cache_key) = resolve_conflict_session_and_cache_key(
                        state,
                        &ws_id,
                        &item.run_id,
                        cp_t,
                        &cp_binding,
                    )
                    .await;
                    Some(LiveConflictPartyContext {
                        binding: cp_binding,
                        session_id: cp_session_id,
                        cache_key: cp_cache_key,
                    })
                } else {
                    None
                };
                live_parties = Some((in_ctx, cp_ctx));
            }
            let (in_party, cp_party) = live_parties.as_mut().expect("initialized above");
            match run_live_joint_conflict_resolution(
                state,
                &ws_id,
                &item.worktree.repo_root,
                item,
                &conflict_id,
                &conflict_channel.id,
                &conflict_channel.name,
                &incoming_task,
                &incoming_agent_id,
                cp_task.as_ref(),
                cp_agent_id.as_deref(),
                in_party,
                cp_party.as_mut(),
                &details,
                &active_unmerged_paths,
                round,
                human_guidance,
                prior_feedback.as_deref(),
            )
            .await
            {
                Ok(o) => o,
                Err(err) => ConflictRoundOutcome::Escalate {
                    reason: err.to_string(),
                },
            }
        };

        match round_outcome {
            ConflictRoundOutcome::ReadyToMerge { summary } => {
                let merge_attempt = {
                    let lock = state.repo_lock(item.worktree.repo_root.clone()).await;
                    let _guard = lock.lock().await;
                    let commit_msg = format!(
                        "lokiro({}): resolve merge conflict with {}",
                        short_id(&item.task_id),
                        cp_task_id.as_deref().map(short_id).unwrap_or_else(|| item.target_branch.clone())
                    );
                    state
                        .worktree_mgr
                        .commit_conflict_resolution(&item.worktree.worktree_path, &commit_msg)
                        .await?;
                    worktree_merge_prepared = false;
                    prepared_target_head = None;
                    state
                        .worktree_mgr
                        .merge_worktree_to_base_detailed(
                            &item.worktree.repo_root,
                            &item.worktree.branch,
                            &item.target_branch,
                        )
                        .await?
                };

                match merge_attempt {
                    MergeWorktreeOutcome::Merged {
                        merge_sha,
                        merged_files,
                        branch_head_sha,
                    } => {
                        let _ = state
                            .store
                            .update_worktree_merge_conflict_status(
                                &conflict_id,
                                WorktreeConflictStatus::Resolved,
                                Some(total_rounds),
                                Some(&merge_sha),
                                Some(&summary),
                                None,
                            )
                            .await;
                        let merge_progress_after = resolve_parent_merge_progress(
                            &state.store,
                            &ws_id,
                            &item.run_id,
                            &item.task_id,
                            true,
                        )
                        .await;
                        let _ = state
                            .store
                            .append_audit_event(
                                &ws_id,
                                Some(&item.run_id),
                                Some(&item.task_id),
                                Some(&incoming_agent_id),
                                "worktree.merge_conflict_resolved",
                                "system",
                                json!({
                                    "conflict_id": conflict_id,
                                    "conflict_channel_id": conflict_channel.id,
                                    "parent_task_id": merge_progress_after.parent_task_id,
                                    "merged_child_count": merge_progress_after.merged_child_count,
                                    "total_child_count": merge_progress_after.total_child_count,
                                    "incoming_task_id": item.task_id,
                                    "incoming_agent_id": incoming_agent_id,
                                    "counterparty_task_id": cp_task_id,
                                    "counterparty_agent_id": cp_agent_id,
                                    "merge_sha": merge_sha,
                                    "rounds_attempted": total_rounds,
                                    "summary": summary,
                                }),
                            )
                            .await;

                        let mut resolved_by = vec![incoming_agent_id.clone()];
                        if let Some(ref cpa) = cp_agent_id {
                            resolved_by.push(cpa.clone());
                        }
                        emit_merged_and_cleanup(
                            state,
                            &ws_id,
                            item,
                            &merge_sha,
                            branch_head_sha.as_deref(),
                            &incoming_agent_id,
                            &merged_files,
                            Some(&resolved_by),
                        )
                        .await?;
                        return Ok(MergeFinalization::Merged { merge_sha });
                    }
                    MergeWorktreeOutcome::Conflict(next_details) => {
                        details = next_details;
                        last_failure_reason = format!(
                            "Target branch '{}' advanced while merging; re-resolving [{}]",
                            item.target_branch,
                            current_paths.join(", ")
                        );
                        prior_feedback = Some(last_failure_reason.clone());
                    }
                }
            }
            ConflictRoundOutcome::RetryNeeded { reason } => {
                // Preserve in-progress worktree edits so the next round can apply incremental
                // fixes when `target_branch` HEAD has not moved.
                last_failure_reason = reason.clone();
                prior_feedback = Some(reason);
            }
            ConflictRoundOutcome::Escalate { reason } => {
                if worktree_merge_prepared {
                    let _ = state
                        .worktree_mgr
                        .abort_worktree_merge(&item.worktree.worktree_path)
                        .await;
                    worktree_merge_prepared = false;
                }
                last_failure_reason = reason;
                break;
            }
        }
    }

    // Escalate to HITL FileConflictOverride while preserving worktree & pending merge for retry.
    if worktree_merge_prepared {
        let _ = state
            .worktree_mgr
            .abort_worktree_merge(&item.worktree.worktree_path)
            .await;
    }
    let _ = persist_pending_worktree_merge(&state.store, item).await;

    let _ = state
        .store
        .update_worktree_merge_conflict_status(
            &conflict_id,
            WorktreeConflictStatus::Escalated,
            Some(total_rounds),
            None,
            None,
            Some(&last_failure_reason),
        )
        .await;

    let escalated_paths: Vec<String> = details
        .conflicted_files
        .iter()
        .map(|f| f.path.clone())
        .collect();
    let app = state
        .store
        .create_approval(ApprovalRequest {
            id: Uuid::new_v4().to_string(),
            workspace_id: ws_id.clone(),
            run_id: Some(item.run_id.clone()),
            task_id: Some(item.task_id.clone()),
            agent_id: Some(incoming_agent_id.clone()),
            kind: ApprovalKind::FileConflictOverride,
            title: format!("Worktree Merge Conflict: {}", incoming_task.title),
            description: format!(
                "Joint two-agent conflict resolution could not auto-merge '{}' into '{}' ({last_failure_reason}). Inspect channel '{}' and approve/retry.",
                item.worktree.branch, item.target_branch, conflict_channel.name
            ),
            payload: json!({
                "conflict_id": conflict_id,
                "conflict_channel_id": conflict_channel.id,
                "conflict_channel_name": conflict_channel.name,
                "conflicted_files": escalated_paths,
                "incoming_task_id": item.task_id,
                "incoming_agent_id": incoming_agent_id,
                "counterparty_task_id": cp_task_id,
                "counterparty_agent_id": cp_agent_id,
                "worktree_path": item.worktree.worktree_path.to_string_lossy(),
                "branch": item.worktree.branch,
                "target_branch": item.target_branch,
                "error": last_failure_reason,
            }),
            status: ApprovalStatus::Pending,
            decided_by: None,
            decision_note: None,
            created_at: Utc::now(),
            decided_at: None,
        })
        .await?;

    let merge_progress_escalated = resolve_parent_merge_progress(
        &state.store,
        &ws_id,
        &item.run_id,
        &item.task_id,
        false,
    )
    .await;
    let _ = state
        .store
        .append_audit_event(
            &ws_id,
            Some(&item.run_id),
            Some(&item.task_id),
            Some(&incoming_agent_id),
            "worktree.merge_conflict_escalated",
            "system",
            json!({
                "conflict_id": conflict_id,
                "approval_id": app.id,
                "conflict_channel_id": conflict_channel.id,
                "parent_task_id": merge_progress_escalated.parent_task_id,
                "merged_child_count": merge_progress_escalated.merged_child_count,
                "total_child_count": merge_progress_escalated.total_child_count,
                "conflicted_files": escalated_paths,
                "error": last_failure_reason,
            }),
        )
        .await;

    Ok(MergeFinalization::Escalated {
        conflict_id,
        approval_id: app.id,
    })
}

#[allow(clippy::too_many_arguments)]
async fn emit_merged_and_cleanup(
    state: &AppState,
    ws_id: &str,
    item: &PendingWorktreeMerge,
    merge_sha: &str,
    head_sha: Option<&str>,
    agent_id: &str,
    changed_files: &[String],
    conflict_resolved_by: Option<&[String]>,
) -> LokiroResult<()> {
    let merge_progress = resolve_parent_merge_progress(
        &state.store,
        ws_id,
        &item.run_id,
        &item.task_id,
        true,
    )
    .await;
    let mut payload = json!({
        "branch": item.worktree.branch,
        "target_branch": item.target_branch,
        "merge_sha": merge_sha,
        "head_sha": head_sha,
        "agent_id": agent_id,
        "changed_files": changed_files,
        "parent_task_id": merge_progress.parent_task_id,
        "merged_child_count": merge_progress.merged_child_count,
        "total_child_count": merge_progress.total_child_count,
    });
    if let Some(parties) = conflict_resolved_by
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("conflict_resolved_by".to_string(), json!(parties));
    }

    let _ = state
        .store
        .append_audit_event(
            ws_id,
            Some(&item.run_id),
            Some(&item.task_id),
            Some(agent_id),
            "worktree.merged",
            "system",
            payload,
        )
        .await;

    {
        let lock = state.repo_lock(item.worktree.repo_root.clone()).await;
        let _guard = lock.lock().await;
        state
            .worktree_mgr
            .cleanup_worktree(
                &item.worktree.repo_root,
                &item.worktree.worktree_path,
                Some(&item.worktree.branch),
            )
            .await?;
    }

    let _ = state
        .store
        .append_audit_event(
            ws_id,
            Some(&item.run_id),
            Some(&item.task_id),
            Some(agent_id),
            "worktree.removed",
            "system",
            json!({
                "branch": item.worktree.branch,
                "parent_task_id": merge_progress.parent_task_id,
                "worktree_path": item.worktree.worktree_path.to_string_lossy(),
            }),
        )
        .await;

    Ok(())
}

async fn retry_conflict_resolution(
    state: &AppState,
    conflict_id: &str,
    human_guidance: Option<&str>,
) -> LokiroResult<Option<MergeFinalization>> {
    let rec = state.store.get_worktree_merge_conflict(conflict_id).await?;
    if rec.status == WorktreeConflictStatus::Resolved {
        return Ok(None);
    }

    let ws = state.store.get_workspace(&rec.workspace_id).await?;
    let pending = take_pending_worktree_merge_item(&state.store, &rec.run_id, &rec.incoming_task_id)
        .await
        .unwrap_or_else(|| PendingWorktreeMerge {
            worktree: WorktreeInfo {
                repo_root: std::path::PathBuf::from(&ws.root_path),
                worktree_path: std::path::PathBuf::from(&rec.worktree_path),
                branch: rec.branch.clone(),
                base_ref: rec.target_branch.clone(),
            },
            target_branch: rec.target_branch.clone(),
            run_id: rec.run_id.clone(),
            task_id: rec.incoming_task_id.clone(),
        });

    let outcome = match finalize_worktree_merge_or_resolve_conflict(
        state,
        &pending,
        rec.incoming_agent_id.as_deref(),
        None,
        human_guidance,
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(err) => {
            if !is_merge_already_in_flight_err(&err) {
                let _ = persist_pending_worktree_merge(&state.store, &pending).await;
                emit_worktree_merge_failed(
                    state,
                    &rec.workspace_id,
                    &pending,
                    rec.incoming_agent_id.as_deref(),
                    &err.to_string(),
                )
                .await;
            }
            return Err(err);
        }
    };

    if matches!(outcome, MergeFinalization::Merged { .. }) {
        // Auto-resolve any still-pending FileConflictOverride approvals tied to this conflict so
        // manual retry via `/api/v1/worktree-conflicts/{id}/retry` settles the approval gate
        // without triggering a duplicate retry or duplicate wave dispatch.
        if let Ok(pending_approvals) = state
            .store
            .list_approvals(&rec.workspace_id, Some(ApprovalStatus::Pending))
            .await
        {
            for app in pending_approvals {
                if app.kind == ApprovalKind::FileConflictOverride
                    && app
                        .payload
                        .get("conflict_id")
                        .and_then(Value::as_str)
                        == Some(conflict_id)
                {
                    let _ = state.mark_approval_handled(&app.id).await;
                    let _ = state
                        .store
                        .resolve_approval_with_options(
                            &app.id,
                            true,
                            "system:conflict_retry",
                            human_guidance
                                .or(Some("Auto-resolved after worktree conflict merge succeeded")),
                            false,
                        )
                        .await;
                }
            }
        }
        advance_and_dispatch_run(state, &rec.workspace_id, &rec.run_id).await;
    }

    Ok(Some(outcome))
}

async fn cleanup_worktree_only(
    state: &AppState,
    item: &PendingWorktreeMerge,
) -> LokiroResult<()> {
    let _ = take_pending_worktree_merge_item(&state.store, &item.run_id, &item.task_id).await;
    let lock = state.repo_lock(item.worktree.repo_root.clone()).await;
    let _guard = lock.lock().await;

    state
        .worktree_mgr
        .cleanup_worktree(
            &item.worktree.repo_root,
            &item.worktree.worktree_path,
            Some(&item.worktree.branch),
        )
        .await?;

    let ws_id = state.store.get_run(&item.run_id).await?.workspace_id;
    let _ = state
        .store
        .append_audit_event(
            &ws_id,
            Some(&item.run_id),
            Some(&item.task_id),
            None,
            "worktree.removed",
            "system",
            json!({
                "branch": item.worktree.branch,
                "worktree_path": item.worktree.worktree_path.to_string_lossy(),
            }),
        )
        .await;

    Ok(())
}

/// Best-effort cleanup of persisted pending Git worktrees orphaned by task deletion.
pub(crate) async fn cleanup_orphaned_worktree_records(
    state: &AppState,
    records: Vec<PendingWorktreeMergeRecord>,
) {
    for rec in records {
        let item = record_to_pending_merge(rec);
        if let Err(err) = cleanup_worktree_only(state, &item).await {
            tracing::warn!(
                run_id = %item.run_id,
                task_id = %item.task_id,
                worktree_path = %item.worktree.worktree_path.display(),
                error = %err,
                "best-effort cleanup of orphaned worktree failed after task deletion"
            );
        }
    }
}

fn read_git_head_fast(dir: &Path) -> Option<(bool, Option<String>)> {
    let git_dir = dir.join(".git");
    if !git_dir.is_dir() {
        return None;
    }
    let head_raw = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let trimmed = head_raw.trim();
    if let Some(ref_part) = trimmed.strip_prefix("ref:") {
        let ref_name = ref_part.trim();
        let branch = ref_name.strip_prefix("refs/heads/").map(ToString::to_string);
        let loose_ref = git_dir.join(ref_name);
        if loose_ref.is_file() {
            return Some((true, branch));
        }
        if let Ok(packed) = std::fs::read_to_string(git_dir.join("packed-refs")) {
            let found = packed.lines().any(|line| {
                let l = line.trim();
                !l.is_empty()
                    && !l.starts_with('#')
                    && !l.starts_with('^')
                    && l.split_whitespace().nth(1) == Some(ref_name)
            });
            if found {
                return Some((true, branch));
            }
        }
        return None;
    }
    if trimmed.len() >= 40 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some((true, None));
    }
    None
}

async fn is_git_repo_with_head(dir: &Path) -> bool {
    if !dir.join(".git").exists() {
        return false;
    }
    if let Some((has_head, _)) = read_git_head_fast(dir) {
        return has_head;
    }
    Command::new(resolve_git_binary())
        .args(["rev-parse", "--verify", "HEAD"])
        .current_dir(dir)
        .output()
        .await
        .map(|o| o.status.success())
        .unwrap_or(false)
}

async fn current_git_branch(dir: &Path) -> Option<String> {
    if let Ok(head_raw) = std::fs::read_to_string(dir.join(".git").join("HEAD"))
        && let Some(ref_part) = head_raw.trim().strip_prefix("ref:")
        && let Some(branch) = ref_part.trim().strip_prefix("refs/heads/")
        && !branch.is_empty()
    {
        return Some(branch.to_string());
    }
    let out = Command::new(resolve_git_binary())
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(dir)
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if name.is_empty() || name == "HEAD" {
        None
    } else {
        Some(name)
    }
}

async fn resolve_git_branch_head_sha(repo_root: &Path, branch: &str) -> Option<String> {
    let loose_ref = repo_root.join(".git").join("refs").join("heads").join(branch);
    if let Ok(raw) = tokio::fs::read_to_string(&loose_ref).await {
        let sha = raw.trim();
        if (sha.len() == 40 || sha.len() == 64) && sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(sha.to_string());
        }
    }
    let out = Command::new(resolve_git_binary())
        .args(["rev-parse", "--verify", branch])
        .current_dir(repo_root)
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!sha.is_empty()).then_some(sha)
}

// =============================================================================
// Live Compliant Runtime Auto-Dispatch (Antigravity ConversationService / Codex / API)
// =============================================================================

fn is_resumable_transport(t: AgentTransport) -> bool {
    matches!(
        t,
        AgentTransport::CodexExec
            | AgentTransport::CodexAppServer
            | AgentTransport::CodexApi
            | AgentTransport::GeminiApi
    )
}

fn is_single_prompt_batch_transport(t: AgentTransport) -> bool {
    matches!(
        t,
        AgentTransport::AntigravityConversation | AgentTransport::AntigravityCli
    )
}

fn shared_conversation_enabled(task: &TaskNode) -> bool {
    task.metadata
        .get("shared_conversation")
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

async fn dispatch_live_wave(state: &AppState, run_id: &str) -> LokiroResult<()> {
    let run = state.store.get_run(run_id).await?;
    if run.status != lokiro_core::RunStatus::Running {
        return Ok(());
    }

    let workspace = state.store.get_workspace(&run.workspace_id).await?;
    let workspace_root = Path::new(&workspace.root_path);
    let steps = state.store.list_run_steps(run_id).await?;
    let decomposing_tasks_for_run = state
        .store
        .get_active_decomposing_task_ids(run_id)
        .await
        .unwrap_or_default();

    let ready_steps: Vec<_> = steps
        .into_iter()
        .filter(|s| {
            s.wave_index == run.current_wave
                && s.status == TaskStatus::Ready
                && !decomposing_tasks_for_run.contains(&s.task_id)
        })
        .collect();

    if ready_steps.is_empty() {
        return Ok(());
    }

    let run_override = run_model_override(&state.store, run_id).await;

    struct Candidate {
        step: lokiro_core::RunStep,
        task: TaskNode,
        binding: ResolvedLiveBinding,
    }

    let mut candidates = Vec::new();
    for step in ready_steps {
        let key = (run_id.to_string(), step.task_id.clone());
        if state.in_flight_steps.lock().await.contains(&key) {
            continue;
        }
        let Ok(task) = state.store.get_task(&step.task_id).await else {
            continue;
        };
        let binding = resolve_live_binding(
            state,
            &workspace.id,
            workspace_root,
            &task,
            run_override.as_ref(),
        )
        .await;
        candidates.push(Candidate {
            step,
            task,
            binding,
        });
    }

    #[derive(Hash, PartialEq, Eq, Clone)]
    struct SiblingGroupKey {
        parent_id: String,
        provider: AgentProvider,
        transport: AgentTransport,
        model: Option<String>,
        effort: Option<ReasoningEffort>,
    }

    let mut batch_groups: HashMap<SiblingGroupKey, Vec<Candidate>> = HashMap::new();
    let mut resumable_groups: HashMap<SiblingGroupKey, Vec<Candidate>> = HashMap::new();
    let mut individuals: Vec<Candidate> = Vec::new();

    for c in candidates {
        if c.binding.adapter.is_some()
            && c.task.created_by_type == TaskAuthorType::Agent
            && shared_conversation_enabled(&c.task)
            && let Some(ref pid) = c.task.parent_task_id
        {
            let gkey = SiblingGroupKey {
                parent_id: pid.clone(),
                provider: c.binding.provider,
                transport: c.binding.transport,
                model: c.binding.model.clone(),
                effort: c.binding.effort,
            };
            if is_single_prompt_batch_transport(c.binding.transport) {
                batch_groups.entry(gkey).or_default().push(c);
                continue;
            }
            let serial_resume = c
                .task
                .metadata
                .get("shared_conversation_mode")
                .and_then(Value::as_str)
                .is_some_and(|m| m == "serial_resume");
            if is_resumable_transport(c.binding.transport) && serial_resume {
                resumable_groups.entry(gkey).or_default().push(c);
                continue;
            }
        }
        individuals.push(c);
    }

    // Move singleton single-prompt groups to individuals; keep >=2 sibling batches together.
    let mut active_batch_groups = Vec::new();
    for (gkey, mut items) in batch_groups {
        if items.len() >= 2 {
            items.sort_by(|a, b| {
                a.step
                    .lane_index
                    .cmp(&b.step.lane_index)
                    .then_with(|| a.task.id.cmp(&b.task.id))
            });
            active_batch_groups.push((gkey, items));
        } else if let Some(single) = items.pop() {
            individuals.push(single);
        }
    }

    // 1. Dispatch single-prompt shared sibling batches (AntigravityConversation / AntigravityCli)
    for (gkey, items) in active_batch_groups {
        let mut claimed_items = Vec::new();
        {
            let mut in_flight = state.in_flight_steps.lock().await;
            for item in items {
                let key = (run_id.to_string(), item.step.task_id.clone());
                if in_flight.insert(key) {
                    claimed_items.push(item);
                }
            }
        }
        if claimed_items.is_empty() {
            continue;
        }
        if claimed_items.len() == 1 {
            let single = claimed_items.pop().unwrap();
            state
                .in_flight_steps
                .lock()
                .await
                .remove(&(run_id.to_string(), single.step.task_id.clone()));
            individuals.push(single);
            continue;
        }

        let state_c = state.clone();
        let workspace_c = workspace.clone();
        let plan_c = run.compiled_plan.clone();
        let run_id_c = run_id.to_string();
        let parent_id_c = gkey.parent_id;
        let first_binding = claimed_items.remove(0);
        let binding = first_binding.binding;
        let mut steps_and_tasks = Vec::with_capacity(claimed_items.len() + 1);
        steps_and_tasks.push((first_binding.step, first_binding.task));
        for item in claimed_items {
            steps_and_tasks.push((item.step, item.task));
        }
        let keys: Vec<(String, String)> = steps_and_tasks
            .iter()
            .map(|(s, _)| (run_id_c.clone(), s.task_id.clone()))
            .collect();

        tokio::spawn(async move {
            let res = execute_live_shared_group(
                &state_c,
                &workspace_c.id,
                Path::new(&workspace_c.root_path),
                &run_id_c,
                &plan_c,
                &parent_id_c,
                &steps_and_tasks,
                binding,
            )
            .await;

            {
                let mut in_flight = state_c.in_flight_steps.lock().await;
                for k in &keys {
                    in_flight.remove(k);
                }
            }

            if let Err(err) = res {
                tracing::warn!(
                    run_id = %run_id_c,
                    parent_task_id = %parent_id_c,
                    error = %err,
                    "shared sibling conversation execution failed"
                );
                for (step, _) in &steps_and_tasks {
                    let fallback_agent = format!(
                        "live-{}-{}",
                        short_id(&run_id_c),
                        short_id(&step.task_id)
                    );
                    handle_worker_step_error(
                        &state_c,
                        &workspace_c.id,
                        &run_id_c,
                        &step.task_id,
                        &fallback_agent,
                        &err,
                    )
                    .await;
                }
            }
        });
    }

    // 2. Dispatch multi-turn resumable sibling groups sequentially per parent lane (parallel across parents)
    for (gkey, mut items) in resumable_groups {
        items.sort_by(|a, b| {
            a.step
                .lane_index
                .cmp(&b.step.lane_index)
                .then_with(|| a.task.id.cmp(&b.task.id))
        });
        let mut claimed_items = Vec::new();
        {
            let mut in_flight = state.in_flight_steps.lock().await;
            for item in items {
                let key = (run_id.to_string(), item.step.task_id.clone());
                if in_flight.insert(key) {
                    claimed_items.push(item);
                }
            }
        }
        if claimed_items.is_empty() {
            continue;
        }

        let state_c = state.clone();
        let workspace_c = workspace.clone();
        let plan_c = run.compiled_plan.clone();
        let run_id_c = run_id.to_string();
        let parent_id_c = gkey.parent_id;
        let step_items: Vec<(lokiro_core::RunStep, TaskNode)> = claimed_items
            .into_iter()
            .map(|c| (c.step, c.task))
            .collect();
        let keys: Vec<(String, String)> = step_items
            .iter()
            .map(|(s, _)| (run_id_c.clone(), s.task_id.clone()))
            .collect();

        tokio::spawn(async move {
            let lock = state_c
                .workspace_parent_session_lock(&workspace_c.id, Some(&run_id_c), &parent_id_c)
                .await;
            let _guard = lock.lock().await;

            for (step, _) in &step_items {
                let res = execute_live_step_with_session(
                    &state_c,
                    &workspace_c.id,
                    Path::new(&workspace_c.root_path),
                    &run_id_c,
                    &plan_c,
                    &step.id,
                    &step.task_id,
                    step.lane_index,
                    Some(&parent_id_c),
                )
                .await;

                let key = (run_id_c.clone(), step.task_id.clone());
                state_c.in_flight_steps.lock().await.remove(&key);

                if let Err(err) = res {
                    tracing::warn!(
                        run_id = %run_id_c,
                        task_id = %step.task_id,
                        error = %err,
                        "resumable sibling step execution failed"
                    );
                    let fallback_agent = format!(
                        "live-{}-{}",
                        short_id(&run_id_c),
                        short_id(&step.task_id)
                    );
                    handle_worker_step_error(
                        &state_c,
                        &workspace_c.id,
                        &run_id_c,
                        &step.task_id,
                        &fallback_agent,
                        &err,
                    )
                    .await;
                }
            }

            let mut in_flight = state_c.in_flight_steps.lock().await;
            for k in &keys {
                in_flight.remove(k);
            }
        });
    }

    // 3. Dispatch remaining individual steps (singletons, parent roll-ups, MCP pull tasks)
    for item in individuals {
        let key = (run_id.to_string(), item.step.task_id.clone());
        {
            let mut in_flight = state.in_flight_steps.lock().await;
            if !in_flight.insert(key.clone()) {
                continue;
            }
        }

        let state_cloned = state.clone();
        let workspace_cloned = workspace.clone();
        let plan_cloned = run.compiled_plan.clone();
        let run_id_owned = run_id.to_string();
        let step = item.step;

        tokio::spawn(async move {
            let res = execute_live_step_with_session(
                &state_cloned,
                &workspace_cloned.id,
                Path::new(&workspace_cloned.root_path),
                &run_id_owned,
                &plan_cloned,
                &step.id,
                &step.task_id,
                step.lane_index,
                None,
            )
            .await;

            state_cloned.in_flight_steps.lock().await.remove(&key);

            if let Err(err) = res {
                tracing::warn!(
                    run_id = %run_id_owned,
                    task_id = %step.task_id,
                    error = %err,
                    "live runtime step execution failed"
                );
                let fallback_agent = format!(
                    "live-{}-{}",
                    short_id(&run_id_owned),
                    short_id(&step.task_id)
                );
                handle_worker_step_error(
                    &state_cloned,
                    &workspace_cloned.id,
                    &run_id_owned,
                    &step.task_id,
                    &fallback_agent,
                    &err,
                )
                .await;
            }
        });
    }

    Ok(())
}

/// Normalized configured, requested, and resolved/effective model telemetry for an agent run.
#[derive(Debug, Clone)]
struct ModelTelemetrySpec {
    adapter_model: Option<String>,
    configured_model: Option<String>,
    requested_model: Option<String>,
    effective_model: Option<String>,
    fallback_tier: Option<String>,
    resolved_model: Option<String>,
    fallback_used: bool,
    effort: Option<ReasoningEffort>,
}

fn clean_non_empty_str(val: Option<&str>) -> Option<String> {
    val.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

impl ModelTelemetrySpec {
    fn apply_conversation_state(&mut self, event_model: Option<&str>) {
        let Some(cleaned) = clean_non_empty_str(event_model) else {
            return;
        };
        self.effective_model = Some(cleaned.clone());
        if self.fallback_tier.as_deref() == Some(cleaned.as_str())
            && self.requested_model.as_deref() != Some(cleaned.as_str())
        {
            self.fallback_used = true;
        } else if self.requested_model.as_deref() != Some(cleaned.as_str()) {
            self.resolved_model = Some(cleaned);
        }
    }

    fn merge_raw_output(&mut self, raw: Option<&Value>, usage: Option<&LlmUsageStats>) {
        if let Some(v) = raw {
            if let Some(s) = clean_non_empty_str(v.get("configured_model").and_then(Value::as_str)) {
                self.configured_model = Some(s);
            }
            if let Some(s) = clean_non_empty_str(v.get("requested_model").and_then(Value::as_str)) {
                self.requested_model = Some(s);
            }
            if let Some(s) = clean_non_empty_str(v.get("fallback_tier").and_then(Value::as_str)) {
                self.fallback_tier = Some(s);
            }
            if let Some(s) = clean_non_empty_str(v.get("resolved_model").and_then(Value::as_str)) {
                self.resolved_model = Some(s);
            }
            if let Some(b) = v.get("fallback_used").and_then(Value::as_bool) {
                self.fallback_used = b;
            }
            if let Some(s) = clean_non_empty_str(
                v.get("effective_model")
                    .or_else(|| v.get("resolved_model"))
                    .or_else(|| v.get("model"))
                    .and_then(Value::as_str),
            ) {
                self.effective_model = Some(s);
            }
        }
        if let Some(u) = usage
            && let Some(s) = clean_non_empty_str(u.model.as_deref())
            && self.effective_model.as_deref() != Some(s.as_str())
        {
            self.effective_model = Some(s);
        }
    }

    fn write_to_json_object(&self, obj: &mut serde_json::Map<String, Value>, conv_id: Option<&str>) {
        obj.insert("model".to_string(), json!(self.effective_model));
        obj.insert("configured_model".to_string(), json!(self.configured_model));
        obj.insert("requested_model".to_string(), json!(self.requested_model));
        obj.insert("effective_model".to_string(), json!(self.effective_model));
        obj.insert("fallback_used".to_string(), json!(self.fallback_used));
        if let Some(ref resolved) = self.resolved_model {
            obj.insert("resolved_model".to_string(), json!(resolved));
        }
        if let Some(ref tier) = self.fallback_tier {
            obj.insert("fallback_tier".to_string(), json!(tier));
        }
        if let Some(eff) = self.effort {
            obj.insert("effort".to_string(), json!(eff.as_str()));
        }
        if let Some(cid) = clean_non_empty_str(conv_id) {
            obj.insert("conversation_id".to_string(), json!(cid));
        }
    }
}

/// Resolves configured model/effort into adapter input and initial requested/effective telemetry.
fn resolve_model_telemetry(
    provider: AgentProvider,
    transport: AgentTransport,
    raw_model: Option<String>,
    raw_effort: Option<ReasoningEffort>,
) -> ModelTelemetrySpec {
    let configured_model = clean_non_empty_str(raw_model.as_deref());

    match provider {
        AgentProvider::Antigravity => {
            let resolution = AntigravityConversationAdapter::resolve_model_with_effort(
                configured_model.as_deref(),
                raw_effort,
            );
            let requested_model = match transport {
                AgentTransport::AntigravityCli => configured_model
                    .clone()
                    .or_else(|| Some(resolution.request_model.clone())),
                _ => Some(resolution.request_model.clone()),
            };
            ModelTelemetrySpec {
                adapter_model: resolution.configured_model.clone(),
                configured_model: resolution.configured_model,
                requested_model: requested_model.clone(),
                effective_model: requested_model,
                fallback_tier: Some(resolution.fallback_tier.as_str().to_string()),
                resolved_model: None,
                fallback_used: false,
                effort: Some(raw_effort.unwrap_or(resolution.effective_effort)),
            }
        }
        AgentProvider::Codex => {
            let requested = configured_model.clone().or_else(|| {
                (transport == AgentTransport::CodexApi)
                    .then(|| DEFAULT_CODEX_API_MODEL.to_string())
            });
            ModelTelemetrySpec {
                adapter_model: configured_model.clone(),
                configured_model,
                requested_model: requested.clone(),
                effective_model: requested,
                fallback_tier: None,
                resolved_model: None,
                fallback_used: false,
                effort: raw_effort,
            }
        }
        AgentProvider::Gemini => {
            let requested = configured_model
                .clone()
                .or_else(|| Some(DEFAULT_GEMINI_MODEL.to_string()));
            let fallback_tier = requested
                .as_deref()
                .and_then(find_antigravity_model_preset)
                .map(|p| p.tier.as_str().to_string());
            ModelTelemetrySpec {
                adapter_model: configured_model.clone(),
                configured_model,
                requested_model: requested.clone(),
                effective_model: requested,
                fallback_tier,
                resolved_model: None,
                fallback_used: false,
                effort: raw_effort,
            }
        }
        AgentProvider::Mock | AgentProvider::Claude | AgentProvider::Custom => ModelTelemetrySpec {
            adapter_model: configured_model.clone(),
            configured_model: configured_model.clone(),
            requested_model: configured_model.clone(),
            effective_model: configured_model,
            fallback_tier: None,
            resolved_model: None,
            fallback_used: false,
            effort: raw_effort,
        },
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AgentSyncSignature {
    effective_model: Option<String>,
    resolved_model: Option<String>,
    fallback_used: bool,
    conversation_id: Option<String>,
}

#[derive(Debug, Clone)]
struct RuntimeTelemetryState {
    telemetry: ModelTelemetrySpec,
    conversation_id: Option<String>,
    last_synced_signature: Option<AgentSyncSignature>,
}

impl RuntimeTelemetryState {
    fn new(telemetry: ModelTelemetrySpec) -> Self {
        let initial_sig = AgentSyncSignature {
            effective_model: telemetry.effective_model.clone(),
            resolved_model: telemetry.resolved_model.clone(),
            fallback_used: telemetry.fallback_used,
            conversation_id: None,
        };
        Self {
            telemetry,
            conversation_id: None,
            last_synced_signature: Some(initial_sig),
        }
    }

    fn current_signature(&self) -> AgentSyncSignature {
        AgentSyncSignature {
            effective_model: self.telemetry.effective_model.clone(),
            resolved_model: self.telemetry.resolved_model.clone(),
            fallback_used: self.telemetry.fallback_used,
            conversation_id: self.conversation_id.clone(),
        }
    }

    fn mark_sync_needed(&mut self) -> Option<(ModelTelemetrySpec, Option<String>)> {
        let sig = self.current_signature();
        if self.last_synced_signature.as_ref() == Some(&sig) {
            None
        } else {
            self.last_synced_signature = Some(sig);
            Some((self.telemetry.clone(), self.conversation_id.clone()))
        }
    }

    fn merge_outcome(&mut self, outcome: &lokiro_runtime::ExecutionOutcome) {
        if let Some(cid) = clean_non_empty_str(
            outcome
                .raw_output
                .as_ref()
                .and_then(|v| v.get("conversation_id"))
                .and_then(Value::as_str),
        ) {
            self.conversation_id = Some(cid);
        }
        self.telemetry
            .merge_raw_output(outcome.raw_output.as_ref(), outcome.usage.as_ref());
    }
}

#[derive(Clone)]
struct TelemetryRelayContext {
    transport: AgentTransport,
    shared: Arc<tokio::sync::Mutex<RuntimeTelemetryState>>,
    sync_agent_metadata: bool,
    job_ids: Vec<String>,
}

/// Persists updated model telemetry onto an existing `AgentInfo.metadata` without clobbering status.
async fn sync_agent_model_telemetry(
    store: &lokiro_store::Store,
    agent_id: &str,
    telemetry: &ModelTelemetrySpec,
    conversation_id: Option<&str>,
) {
    let Ok(mut agent) = store.get_agent(agent_id).await else {
        return;
    };
    if !agent.metadata.is_object() {
        agent.metadata = json!({});
    }
    if let Some(obj) = agent.metadata.as_object_mut() {
        telemetry.write_to_json_object(obj, conversation_id);
    }
    agent.last_heartbeat_at = Utc::now();
    let _ = store.register_agent(agent).await;
}

fn copy_telemetry_keys_from_map(
    target: &mut serde_json::Map<String, Value>,
    source: &serde_json::Map<String, Value>,
) {
    for key in [
        "model",
        "configured_model",
        "requested_model",
        "effective_model",
        "resolved_model",
        "fallback_tier",
        "fallback_used",
        "effort",
        "conversation_id",
        "provider",
        "transport",
    ] {
        if !target.contains_key(key)
            && let Some(val) = source.get(key)
        {
            target.insert(key.to_string(), val.clone());
        }
    }
}

fn backfill_model_aliases(target: &mut serde_json::Map<String, Value>) {
    if let Some(model_val) = target.get("model").cloned().filter(|v| !v.is_null()) {
        if !target.contains_key("effective_model") {
            target.insert("effective_model".to_string(), model_val.clone());
        }
        if !target.contains_key("requested_model") {
            target.insert("requested_model".to_string(), model_val);
        }
    }
}

fn apply_agent_telemetry_to_payload(payload: &mut Value, agent: &AgentInfo) {
    let Some(target) = payload.as_object_mut() else {
        return;
    };
    if !target.contains_key("provider") {
        target.insert("provider".to_string(), json!(agent.provider));
    }
    if !target.contains_key("transport") {
        target.insert("transport".to_string(), json!(agent.transport));
    }
    if let Some(meta) = agent.metadata.as_object() {
        copy_telemetry_keys_from_map(target, meta);
    }
    backfill_model_aliases(target);
}

/// Enriches `task.handoff` and `run.step_completed` audit events with requested/effective model
/// telemetry recorded on `AgentInfo.metadata` or prior execution events without duplicating rows.
pub(crate) async fn enrich_audit_events(
    store: &lokiro_store::Store,
    workspace_id: &str,
    events: &mut [AuditEvent],
) {
    let needs_enrichment = events
        .iter()
        .any(|ev| matches!(ev.event_type.as_str(), "task.handoff" | "run.step_completed"));
    if !needs_enrichment {
        return;
    }

    let agent_map: HashMap<String, AgentInfo> = store
        .list_agents(workspace_id)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|a| (a.id.clone(), a))
        .collect();

    let mut fallback_by_key: HashMap<(Option<String>, Option<String>), serde_json::Map<String, Value>> =
        HashMap::new();
    for ev in events.iter() {
        if matches!(
            ev.event_type.as_str(),
            "orchestrator.step_dispatched" | "task.conversation_state"
        ) && let Some(src) = ev.payload.as_object()
        {
            let entry = fallback_by_key
                .entry((ev.task_id.clone(), ev.agent_id.clone()))
                .or_default();
            for (k, v) in src {
                if matches!(
                    k.as_str(),
                    "model"
                        | "configured_model"
                        | "requested_model"
                        | "effective_model"
                        | "resolved_model"
                        | "fallback_tier"
                        | "fallback_used"
                        | "effort"
                        | "conversation_id"
                        | "provider"
                        | "transport"
                ) {
                    entry.insert(k.clone(), v.clone());
                }
            }
        }
    }

    for ev in events.iter_mut() {
        if !matches!(ev.event_type.as_str(), "task.handoff" | "run.step_completed") {
            continue;
        }
        if let Some(ref aid) = ev.agent_id
            && let Some(agent) = agent_map.get(aid)
        {
            apply_agent_telemetry_to_payload(&mut ev.payload, agent);
        }
        if let Some(src) = fallback_by_key.get(&(ev.task_id.clone(), ev.agent_id.clone()))
            && let Some(target) = ev.payload.as_object_mut()
        {
            copy_telemetry_keys_from_map(target, src);
            backfill_model_aliases(target);
        }
    }
}

/// Enriches a single streaming `task.handoff` or `run.step_completed` audit event from stored
/// `AgentInfo.metadata` before WebSocket delivery.
pub(crate) async fn enrich_audit_event(store: &lokiro_store::Store, event: &mut AuditEvent) {
    if !matches!(
        event.event_type.as_str(),
        "task.handoff" | "run.step_completed"
    ) {
        return;
    }
    if let Some(ref aid) = event.agent_id
        && let Ok(agent) = store.get_agent(aid).await
    {
        apply_agent_telemetry_to_payload(&mut event.payload, &agent);
    }
}

struct ResolvedLiveBinding {
    provider: AgentProvider,
    transport: AgentTransport,
    model: Option<String>,
    effort: Option<ReasoningEffort>,
    telemetry: ModelTelemetrySpec,
    adapter: Option<Box<dyn RuntimeAdapter>>,
    fallback_reason: Option<String>,
}

async fn resolve_live_binding(
    state: &AppState,
    workspace_id: &str,
    workspace_root: &Path,
    task: &TaskNode,
    override_cfg: Option<&OrchestratorModelOverride>,
) -> ResolvedLiveBinding {
    let profile = if let Some(pid) = task
        .metadata
        .get("connector_profile_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        state.store.get_connector_profile(pid).await.ok()
    } else {
        None
    };

    let profiles = state
        .store
        .list_connector_profiles(workspace_id)
        .await
        .unwrap_or_default();

    let agy_conv_override = state
        .antigravity_conversation_override
        .read()
        .await
        .clone();
    let agy_conv_env = AntigravityConversationAdapter::from_env();
    let agy_conv = agy_conv_override.or(agy_conv_env);

    let override_provider = override_cfg.and_then(|o| o.provider);
    let mut provider = task
        .preferred_provider
        .or_else(|| profile.as_ref().map(|p| p.provider))
        .or(override_provider)
        .unwrap_or_else(|| {
            if agy_conv.is_some() || AntigravityCliAdapter::default().is_available() {
                AgentProvider::Antigravity
            } else if find_binary_in_path("codex").is_some() {
                AgentProvider::Codex
            } else {
                AgentProvider::Antigravity
            }
        });

    let matching_profile = profile.or_else(|| {
        profiles
            .into_iter()
            .find(|p| p.enabled && p.provider == provider)
    });

    if task.preferred_provider.is_none()
        && override_provider.is_none()
        && let Some(ref mp) = matching_profile
    {
        provider = mp.provider;
    }

    let override_model = clean_non_empty_str(override_cfg.and_then(|o| o.model.as_deref()));
    let raw_model = clean_non_empty_str(task.metadata.get("model").and_then(Value::as_str))
        .or(override_model)
        .or_else(|| matching_profile.as_ref().and_then(|p| p.model.clone()));

    let override_effort = override_cfg.and_then(|o| o.effort);
    let raw_effort = task
        .metadata
        .get("effort")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<ReasoningEffort>().ok())
        .or(override_effort)
        .or_else(|| matching_profile.as_ref().and_then(|p| p.effort));

    let hint_transport = task
        .metadata
        .get("runtime_hint")
        .and_then(Value::as_str)
        .and_then(|s| s.trim().parse::<AgentTransport>().ok());

    let preferred_transport = hint_transport.or_else(|| matching_profile.as_ref().map(|p| p.transport));

    let (transport, adapter, fallback_reason): (
        AgentTransport,
        Option<Box<dyn RuntimeAdapter>>,
        Option<String>,
    ) = match provider {
        AgentProvider::Antigravity => {
            let _ = AntigravityConnector::write_mcp_config(workspace_root, state.http_port).await;
            if preferred_transport == Some(AgentTransport::AntigravityCli)
                && AntigravityCliAdapter::default().is_available()
            {
                (
                    AgentTransport::AntigravityCli,
                    Some(Box::new(AntigravityCliAdapter::default())),
                    None,
                )
            } else if let Some(conv_adapter) = agy_conv {
                (
                    AgentTransport::AntigravityConversation,
                    Some(Box::new(conv_adapter)),
                    None,
                )
            } else if AntigravityCliAdapter::default().is_available() {
                (
                    AgentTransport::AntigravityCli,
                    Some(Box::new(AntigravityCliAdapter::default())),
                    None,
                )
            } else {
                (
                    AgentTransport::McpStreamableHttp,
                    None,
                    Some(
                        "Neither official Antigravity ConversationService env (ANTIGRAVITY_LS_ADDRESS/ANTIGRAVITY_CSRF_TOKEN) nor `agy` CLI is available; task remains Ready for manual MCP pull."
                            .to_string(),
                    ),
                )
            }
        }
        AgentProvider::Codex => {
            if preferred_transport == Some(AgentTransport::CodexApi) {
                let mut codex_api = CodexApiAdapter::new();
                if let Some(ep) = matching_profile
                    .as_ref()
                    .and_then(|p| p.extra_config.get("endpoint_url"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    codex_api = codex_api.with_endpoint(ep);
                }
                (
                    AgentTransport::CodexApi,
                    Some(Box::new(codex_api)),
                    None,
                )
            } else if find_binary_in_path("codex").is_some() {
                if preferred_transport == Some(AgentTransport::CodexAppServer) {
                    (
                        AgentTransport::CodexAppServer,
                        Some(Box::new(CodexAppServerAdapter::default())),
                        None,
                    )
                } else {
                    (
                        AgentTransport::CodexExec,
                        Some(Box::new(CodexExecAdapter::default())),
                        None,
                    )
                }
            } else {
                (
                    AgentTransport::McpStreamableHttp,
                    None,
                    Some(
                        "`codex` binary not found on PATH; task remains Ready for MCP client pull."
                            .to_string(),
                    ),
                )
            }
        }
        AgentProvider::Gemini => {
            let mut gemini_api = GeminiApiAdapter::new();
            if let Some(base) = matching_profile
                .as_ref()
                .and_then(|p| p.extra_config.get("base_url"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                gemini_api = gemini_api.with_base_url(base);
            }
            (
                AgentTransport::GeminiApi,
                Some(Box::new(gemini_api)),
                None,
            )
        }
        AgentProvider::Mock => (
            AgentTransport::InProcess,
            Some(Box::new(MockAgentAdapter::default())),
            None,
        ),
        AgentProvider::Claude | AgentProvider::Custom => (
            AgentTransport::McpStreamableHttp,
            None,
            Some(format!(
                "Provider {:?} uses MCP Pull mode; connect your client to http://127.0.0.1:{}/mcp and call task_claim_next.",
                provider, state.http_port
            )),
        ),
    };

    let telemetry = resolve_model_telemetry(provider, transport, raw_model, raw_effort);
    ResolvedLiveBinding {
        provider,
        transport,
        model: telemetry.effective_model.clone(),
        effort: telemetry.effort,
        telemetry,
        adapter,
        fallback_reason,
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_adapter_event_relay(
    store: lokiro_store::Store,
    workspace_id: String,
    run_id: Option<String>,
    task_id: String,
    agent_id: String,
    phase: &'static str,
    telemetry_ctx: TelemetryRelayContext,
    inherited_from_parent: bool,
    mut events_rx: mpsc::Receiver<AdapterEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let actor = format!("agent:{agent_id}");
        while let Some(evt) = events_rx.recv().await {
            match evt {
                AdapterEvent::Progress {
                    percent, message, ..
                } => {
                    let _ = store
                        .report_task_progress(
                            &workspace_id,
                            run_id.as_deref(),
                            &task_id,
                            &agent_id,
                            percent,
                            &message,
                        )
                        .await;
                }
                AdapterEvent::ConversationState {
                    conversation_id,
                    provider,
                    model,
                    run_state,
                    summary,
                    ..
                } => {
                    let (snapshot, sync_payload) = {
                        let mut guard = telemetry_ctx.shared.lock().await;
                        guard.conversation_id = Some(conversation_id.clone());
                        guard.telemetry.apply_conversation_state(model.as_deref());
                        let sync = if telemetry_ctx.sync_agent_metadata {
                            guard.mark_sync_needed()
                        } else {
                            None
                        };
                        (guard.telemetry.clone(), sync)
                    };
                    if let Some((sync_tel, sync_cid)) = sync_payload {
                        sync_agent_model_telemetry(
                            &store,
                            &agent_id,
                            &sync_tel,
                            sync_cid.as_deref(),
                        )
                        .await;
                    }
                    for jid in &telemetry_ctx.job_ids {
                        let _ = store
                            .update_runtime_job_conversation(
                                jid,
                                &conversation_id,
                                snapshot.effective_model.as_deref(),
                            )
                            .await;
                    }
                    let mut payload = json!({
                        "phase": phase,
                        "conversation_id": conversation_id,
                        "provider": provider,
                        "transport": telemetry_ctx.transport,
                        "run_state": run_state,
                        "summary": summary,
                    });
                    if let Some(obj) = payload.as_object_mut() {
                        snapshot.write_to_json_object(obj, None);
                    }
                    if inherited_from_parent {
                        payload["inherited_from_parent"] = json!(true);
                    }
                    let _ = store
                        .append_audit_event(
                            &workspace_id,
                            run_id.as_deref(),
                            Some(&task_id),
                            Some(&agent_id),
                            "task.conversation_state",
                            &actor,
                            payload,
                        )
                        .await;
                    if matches!(phase, "decomposing" | "executing")
                        && run_state != "RUN_STATE_IDLE"
                        && let Some(ref candidate) = summary
                    {
                        maybe_sync_generated_task_title(
                            &store,
                            &task_id,
                            candidate,
                            "conversation_state",
                        )
                        .await;
                    }
                }
                AdapterEvent::Completed { raw_output, .. } => {
                    let (sync_payload, cid_opt, model_opt) = {
                        let mut guard = telemetry_ctx.shared.lock().await;
                        if let Some(cid) = clean_non_empty_str(
                            raw_output
                                .as_ref()
                                .and_then(|v| v.get("conversation_id"))
                                .and_then(Value::as_str),
                        ) {
                            guard.conversation_id = Some(cid);
                        }
                        guard.telemetry.merge_raw_output(raw_output.as_ref(), None);
                        let sync = if telemetry_ctx.sync_agent_metadata {
                            guard.mark_sync_needed()
                        } else {
                            None
                        };
                        (
                            sync,
                            guard.conversation_id.clone(),
                            guard.telemetry.effective_model.clone(),
                        )
                    };
                    if let Some((sync_tel, sync_cid)) = sync_payload {
                        sync_agent_model_telemetry(
                            &store,
                            &agent_id,
                            &sync_tel,
                            sync_cid.as_deref(),
                        )
                        .await;
                    }
                    if let Some(cid) = cid_opt {
                        for jid in &telemetry_ctx.job_ids {
                            let _ = store
                                .update_runtime_job_conversation(
                                    jid,
                                    &cid,
                                    model_opt.as_deref(),
                                )
                                .await;
                        }
                    }
                    if matches!(phase, "decomposing" | "executing")
                        && let Some(ref raw) = raw_output
                        && let Some(candidate) = extract_generated_title_from_raw_output(raw)
                    {
                        maybe_sync_generated_task_title(
                            &store,
                            &task_id,
                            &candidate,
                            "conversation_completed",
                        )
                        .await;
                    }
                }
                AdapterEvent::ToolCall {
                    tool_name,
                    arguments,
                    ..
                } => {
                    let _ = store
                        .append_audit_event(
                            &workspace_id,
                            run_id.as_deref(),
                            Some(&task_id),
                            Some(&agent_id),
                            "runtime.tool_call",
                            &actor,
                            json!({
                                "phase": phase,
                                "tool_name": tool_name,
                                "arguments": arguments,
                            }),
                        )
                        .await;
                }
                _ => {}
            }
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn spawn_shared_group_event_relay(
    store: lokiro_store::Store,
    workspace_id: String,
    run_id: String,
    parent_task_id: String,
    targets: Vec<(String, String)>,
    telemetry_ctx: TelemetryRelayContext,
    mut events_rx: mpsc::Receiver<AdapterEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let sibling_count = targets.len();
        while let Some(evt) = events_rx.recv().await {
            match evt {
                AdapterEvent::Progress {
                    percent, message, ..
                } => {
                    for (tid, aid) in &targets {
                        if !is_task_actively_running(&store, tid).await {
                            continue;
                        }
                        let _ = store
                            .report_task_progress(
                                &workspace_id,
                                Some(&run_id),
                                tid,
                                aid,
                                percent,
                                &message,
                            )
                            .await;
                    }
                }
                AdapterEvent::ConversationState {
                    conversation_id,
                    provider,
                    model,
                    run_state,
                    summary,
                    ..
                } => {
                    let (snapshot, sync_payload) = {
                        let mut guard = telemetry_ctx.shared.lock().await;
                        guard.conversation_id = Some(conversation_id.clone());
                        guard.telemetry.apply_conversation_state(model.as_deref());
                        let sync = if telemetry_ctx.sync_agent_metadata {
                            guard.mark_sync_needed()
                        } else {
                            None
                        };
                        (guard.telemetry.clone(), sync)
                    };
                    if let Some((sync_tel, sync_cid)) = sync_payload {
                        for (_, aid) in &targets {
                            sync_agent_model_telemetry(
                                &store,
                                aid,
                                &sync_tel,
                                sync_cid.as_deref(),
                            )
                            .await;
                        }
                    }
                    for jid in &telemetry_ctx.job_ids {
                        let _ = store
                            .update_runtime_job_conversation(
                                jid,
                                &conversation_id,
                                snapshot.effective_model.as_deref(),
                            )
                            .await;
                    }
                    let is_active_run_state =
                        run_state == "RUN_STATE_RUNNING" || run_state == "starting";
                    for (tid, aid) in &targets {
                        if is_active_run_state && !is_task_actively_running(&store, tid).await {
                            continue;
                        }
                        let actor = format!("agent:{aid}");
                        let mut payload = json!({
                            "phase": "executing",
                            "conversation_id": conversation_id,
                            "provider": provider,
                            "transport": telemetry_ctx.transport,
                            "run_state": run_state,
                            "summary": summary,
                            "shared_conversation": true,
                            "shared_parent_task_id": parent_task_id,
                            "shared_sibling_count": sibling_count,
                        });
                        if let Some(obj) = payload.as_object_mut() {
                            snapshot.write_to_json_object(obj, None);
                        }
                        let _ = store
                            .append_audit_event(
                                &workspace_id,
                                Some(&run_id),
                                Some(tid),
                                Some(aid),
                                "task.conversation_state",
                                &actor,
                                payload,
                            )
                            .await;
                    }
                    if run_state != "RUN_STATE_IDLE"
                        && let Some(ref candidate) = summary
                    {
                        maybe_sync_generated_task_title(
                            &store,
                            &parent_task_id,
                            candidate,
                            "shared_conversation_state",
                        )
                        .await;
                    }
                }
                AdapterEvent::Completed { raw_output, .. } => {
                    let (sync_payload, cid_opt, model_opt) = {
                        let mut guard = telemetry_ctx.shared.lock().await;
                        if let Some(cid) = clean_non_empty_str(
                            raw_output
                                .as_ref()
                                .and_then(|v| v.get("conversation_id"))
                                .and_then(Value::as_str),
                        ) {
                            guard.conversation_id = Some(cid);
                        }
                        guard.telemetry.merge_raw_output(raw_output.as_ref(), None);
                        let sync = if telemetry_ctx.sync_agent_metadata {
                            guard.mark_sync_needed()
                        } else {
                            None
                        };
                        (
                            sync,
                            guard.conversation_id.clone(),
                            guard.telemetry.effective_model.clone(),
                        )
                    };
                    if let Some((sync_tel, sync_cid)) = sync_payload {
                        for (_, aid) in &targets {
                            sync_agent_model_telemetry(
                                &store,
                                aid,
                                &sync_tel,
                                sync_cid.as_deref(),
                            )
                            .await;
                        }
                    }
                    if let Some(cid) = cid_opt {
                        for jid in &telemetry_ctx.job_ids {
                            let _ = store
                                .update_runtime_job_conversation(
                                    jid,
                                    &cid,
                                    model_opt.as_deref(),
                                )
                                .await;
                        }
                    }
                    if let Some(ref raw) = raw_output
                        && let Some(candidate) = extract_generated_title_from_raw_output(raw)
                    {
                        maybe_sync_generated_task_title(
                            &store,
                            &parent_task_id,
                            &candidate,
                            "shared_conversation_completed",
                        )
                        .await;
                    }
                }
                AdapterEvent::ToolCall {
                    tool_name,
                    arguments,
                    ..
                } => {
                    if let Some((first_tid, first_aid)) = targets.first() {
                        let actor = format!("agent:{first_aid}");
                        let _ = store
                            .append_audit_event(
                                &workspace_id,
                                Some(&run_id),
                                Some(first_tid),
                                Some(first_aid),
                                "runtime.tool_call",
                                &actor,
                                json!({
                                    "phase": "executing",
                                    "tool_name": tool_name,
                                    "arguments": arguments,
                                    "shared_conversation": true,
                                    "shared_parent_task_id": parent_task_id,
                                }),
                            )
                            .await;
                    }
                }
                _ => {}
            }
        }
    })
}

async fn provision_step_worktree(
    state: &AppState,
    workspace_id: &str,
    workspace_root: &Path,
    run_id: &str,
    task: &TaskNode,
    agent_id: &str,
) -> LokiroResult<(std::path::PathBuf, Option<(WorktreeInfo, String)>)> {
    if task.isolation_mode == IsolationMode::GitWorktree && is_git_repo_with_head(workspace_root).await
    {
        if let Some(pending) = take_pending_worktree_merge_item(&state.store, run_id, &task.id).await
            && pending.worktree.worktree_path.exists()
        {
            // Keep `pending_worktree_merges` persisted immediately on reuse so a mid-turn MCP
            // self-handoff cannot race ahead of worktree commit & merge.
            let _ = persist_pending_worktree_merge(&state.store, &pending).await;
            let dir = pending.worktree.worktree_path.clone();
            return Ok((dir, Some((pending.worktree, pending.target_branch))));
        }

        let lock = state.repo_lock(workspace_root.to_path_buf()).await;
        let _guard = lock.lock().await;
        let target_branch = current_git_branch(workspace_root)
            .await
            .unwrap_or_else(|| "main".to_string());

        let run_short = short_id(run_id);
        let task_short = short_id(&task.id);
        let existing_wt_path = workspace_root
            .join(".lokiro")
            .join("worktrees")
            .join(&run_short)
            .join(&task_short);
        if existing_wt_path.join(".git").exists() {
            let wt_info = WorktreeInfo {
                repo_root: workspace_root.to_path_buf(),
                worktree_path: existing_wt_path.clone(),
                branch: format!("lokiro/{run_short}/{task_short}"),
                base_ref: target_branch.clone(),
            };
            let _ = state
                .store
                .update_run_step_worktree(run_id, &task.id, &existing_wt_path.to_string_lossy())
                .await;
            let pending = PendingWorktreeMerge {
                worktree: wt_info.clone(),
                target_branch: target_branch.clone(),
                run_id: run_id.to_string(),
                task_id: task.id.clone(),
            };
            let _ = persist_pending_worktree_merge(&state.store, &pending).await;
            return Ok((existing_wt_path, Some((wt_info, target_branch))));
        }

        let wt_info = state
            .worktree_mgr
            .create_worktree(workspace_root, run_id, &task.id, None)
            .await?;
        state
            .store
            .update_run_step_worktree(run_id, &task.id, &wt_info.worktree_path.to_string_lossy())
            .await?;
        let pending = PendingWorktreeMerge {
            worktree: wt_info.clone(),
            target_branch: target_branch.clone(),
            run_id: run_id.to_string(),
            task_id: task.id.clone(),
        };
        let _ = persist_pending_worktree_merge(&state.store, &pending).await;
        let _ = state
            .store
            .append_audit_event(
                workspace_id,
                Some(run_id),
                Some(&task.id),
                Some(agent_id),
                "worktree.created",
                &format!("agent:{agent_id}"),
                json!({
                    "branch": wt_info.branch,
                    "worktree_path": wt_info.worktree_path.to_string_lossy(),
                }),
            )
            .await;
        let dir = wt_info.worktree_path.clone();
        Ok((dir, Some((wt_info, target_branch))))
    } else {
        Ok((workspace_root.to_path_buf(), None))
    }
}

async fn reconcile_task_outcome(
    state: &AppState,
    workspace_id: &str,
    run_id: &str,
    compiled_plan: &CompiledPlan,
    task: &TaskNode,
    agent_id: &str,
    outcome_summary: &str,
    worktree_pair: Option<(lokiro_runtime::WorktreeInfo, String)>,
) -> LokiroResult<()> {
    let task_id = task.id.as_str();
    let current_task = state.store.get_task(task_id).await?;
    match current_task.status {
        TaskStatus::Claimed | TaskStatus::Running => {
            let mut diff_summary = None;
            let mut has_worktree_commits = false;
            if let Some((ref wt_info, ref target_branch)) = worktree_pair {
                let (diff_opt, has_commits) = commit_worktree_and_check_ahead(
                    state,
                    wt_info,
                    target_branch,
                    task_id,
                    &task.title,
                )
                .await;
                diff_summary = diff_opt;
                has_worktree_commits = has_commits;
            }

            let in_confirm_gate = compiled_plan
                .human_confirm_task_ids
                .iter()
                .any(|id| id == task_id);
            let requires_approval = in_confirm_gate
                || matches!(
                    task.approval_policy,
                    ApprovalPolicy::OnComplete | ApprovalPolicy::Always
                );
            let pending_item = worktree_pair.map(|(wt_info, target_branch)| PendingWorktreeMerge {
                worktree: wt_info,
                target_branch,
                run_id: run_id.to_string(),
                task_id: task_id.to_string(),
            });

            if !requires_approval {
                // Non-approval tasks (e.g. parent roll-up nodes): merge/cleanup FIRST, then
                // submit handoff and advance waves so Wave N+1 / run completion always sees
                // merged commits and never races ahead of conflict escalation.
                let mut hold_wave_advancement = false;
                if let Some(pending) = pending_item {
                    if has_worktree_commits {
                        let item = take_pending_worktree_merge_item(&state.store, run_id, task_id)
                            .await
                            .unwrap_or(pending);
                        match finalize_worktree_merge_or_resolve_conflict(
                            state,
                            &item,
                            Some(agent_id),
                            None,
                            None,
                        )
                        .await
                        {
                            Ok(MergeFinalization::Merged { .. }) => {
                                let _ = take_pending_worktree_merge_item(
                                    &state.store,
                                    run_id,
                                    task_id,
                                )
                                .await;
                            }
                            Ok(MergeFinalization::Escalated { .. }) => {
                                // `finalize_worktree_merge_inner` keeps `pending_worktree_merge`
                                // persisted; submit handoff so task is Done while holding waves
                                // until FileConflictOverride resolves.
                                hold_wave_advancement = true;
                            }
                            Err(err) => {
                                if !is_merge_already_in_flight_err(&err) {
                                    let _ = persist_pending_worktree_merge(&state.store, &item)
                                        .await;
                                    emit_worktree_merge_failed(
                                        state,
                                        workspace_id,
                                        &item,
                                        Some(agent_id),
                                        &err.to_string(),
                                    )
                                    .await;
                                }
                                tracing::warn!(
                                    run_id = %run_id,
                                    task_id = %task_id,
                                    error = %err,
                                    "worktree merge failed"
                                );
                                return Err(err);
                            }
                        }
                    } else {
                        let _ = cleanup_worktree_only(state, &pending).await;
                    }
                }

                let handoff = state
                    .store
                    .submit_task_handoff(
                        workspace_id,
                        Some(run_id),
                        task_id,
                        agent_id,
                        outcome_summary,
                        diff_summary.as_deref(),
                        false,
                    )
                    .await?;
                let _ = state.lease_mgr.release_for_task(task_id);
                state.reconcile_workspace_leases(workspace_id).await;

                if !hold_wave_advancement {
                    if handoff.task_status == TaskStatus::Done {
                        advance_and_dispatch_run(state, workspace_id, run_id).await;
                    } else {
                        advance_run_waves_for_in_review_task(state, workspace_id, run_id, task_id)
                            .await;
                    }
                }
            } else {
                // Approval-gated tasks (e.g. leaf cases): register pending worktree merge BEFORE
                // `submit_task_handoff` so an immediate human approval cannot race ahead.
                if has_worktree_commits
                    && let Some(ref item) = pending_item
                {
                    let _ = persist_pending_worktree_merge(&state.store, item).await;
                } else if !has_worktree_commits && pending_item.is_some() {
                    let _ = take_pending_worktree_merge_item(&state.store, run_id, task_id).await;
                }

                let handoff = match state
                    .store
                    .submit_task_handoff(
                        workspace_id,
                        Some(run_id),
                        task_id,
                        agent_id,
                        outcome_summary,
                        diff_summary.as_deref(),
                        true,
                    )
                    .await
                {
                    Ok(h) => h,
                    Err(err) => {
                        if has_worktree_commits && pending_item.is_some() {
                            let _ =
                                take_pending_worktree_merge_item(&state.store, run_id, task_id)
                                    .await;
                        }
                        return Err(err);
                    }
                };
                let _ = state.lease_mgr.release_for_task(task_id);
                state.reconcile_workspace_leases(workspace_id).await;

                if handoff.task_status == TaskStatus::InReview {
                    if !has_worktree_commits
                        && let Some(pending) = pending_item
                    {
                        let _ = cleanup_worktree_only(state, &pending).await;
                    }
                    advance_run_waves_for_in_review_task(state, workspace_id, run_id, task_id)
                        .await;
                } else if let Some(pending) = pending_item {
                    if has_worktree_commits {
                        let item = take_pending_worktree_merge_item(&state.store, run_id, task_id)
                            .await
                            .unwrap_or(pending);
                        match finalize_worktree_merge_or_resolve_conflict(
                            state,
                            &item,
                            Some(agent_id),
                            None,
                            None,
                        )
                        .await
                        {
                            Ok(MergeFinalization::Merged { .. }) => {
                                advance_and_dispatch_run(state, workspace_id, run_id).await;
                            }
                            Ok(MergeFinalization::Escalated { .. }) => {}
                            Err(err) => {
                                if !is_merge_already_in_flight_err(&err) {
                                    let _ = persist_pending_worktree_merge(&state.store, &item)
                                        .await;
                                    emit_worktree_merge_failed(
                                        state,
                                        workspace_id,
                                        &item,
                                        Some(agent_id),
                                        &err.to_string(),
                                    )
                                    .await;
                                }
                                tracing::warn!(
                                    run_id = %run_id,
                                    task_id = %task_id,
                                    error = %err,
                                    "worktree merge failed"
                                );
                                return Err(err);
                            }
                        }
                    } else {
                        let _ = cleanup_worktree_only(state, &pending).await;
                        advance_and_dispatch_run(state, workspace_id, run_id).await;
                    }
                } else {
                    advance_and_dispatch_run(state, workspace_id, run_id).await;
                }
            }
        }
        TaskStatus::Done => {
            let _ = state.lease_mgr.release_for_task(task_id);
            state.reconcile_workspace_leases(workspace_id).await;
            if let Some((wt_info, target_branch)) = worktree_pair {
                let (_diff_opt, has_commits) = commit_worktree_and_check_ahead(
                    state,
                    &wt_info,
                    &target_branch,
                    task_id,
                    &task.title,
                )
                .await;
                let pending = PendingWorktreeMerge {
                    worktree: wt_info,
                    target_branch,
                    run_id: run_id.to_string(),
                    task_id: task_id.to_string(),
                };
                if has_commits {
                    let item = take_pending_worktree_merge_item(&state.store, run_id, task_id)
                        .await
                        .unwrap_or(pending);
                    match finalize_worktree_merge_or_resolve_conflict(
                        state,
                        &item,
                        Some(agent_id),
                        None,
                        None,
                    )
                    .await
                    {
                        Ok(MergeFinalization::Merged { .. }) => {
                            let _ =
                                take_pending_worktree_merge_item(&state.store, run_id, task_id)
                                    .await;
                            advance_and_dispatch_run(state, workspace_id, run_id).await;
                        }
                        Ok(MergeFinalization::Escalated { .. }) => {
                            // Keep pending_worktree_merge persisted and hold wave advancement.
                        }
                        Err(err) => {
                            if !is_merge_already_in_flight_err(&err) {
                                let _ = persist_pending_worktree_merge(&state.store, &item).await;
                                emit_worktree_merge_failed(
                                    state,
                                    workspace_id,
                                    &item,
                                    Some(agent_id),
                                    &err.to_string(),
                                )
                                .await;
                            }
                            tracing::warn!(
                                run_id = %run_id,
                                task_id = %task_id,
                                error = %err,
                                "self-handoff worktree merge failed"
                            );
                            return Err(err);
                        }
                    }
                } else {
                    let _ = cleanup_worktree_only(state, &pending).await;
                    advance_and_dispatch_run(state, workspace_id, run_id).await;
                }
            } else {
                advance_and_dispatch_run(state, workspace_id, run_id).await;
            }
        }
        TaskStatus::InReview => {
            let _ = state.lease_mgr.release_for_task(task_id);
            state.reconcile_workspace_leases(workspace_id).await;
            if let Some((wt_info, target_branch)) = worktree_pair {
                let (_diff_opt, has_commits) = commit_worktree_and_check_ahead(
                    state,
                    &wt_info,
                    &target_branch,
                    task_id,
                    &task.title,
                )
                .await;
                let pending = PendingWorktreeMerge {
                    worktree: wt_info,
                    target_branch,
                    run_id: run_id.to_string(),
                    task_id: task_id.to_string(),
                };
                if has_commits {
                    let _ = persist_pending_worktree_merge(&state.store, &pending).await;
                    if let Ok(latest) = state.store.get_task(task_id).await
                        && latest.status == TaskStatus::Done
                        && let Some(item) =
                            take_pending_worktree_merge_item(&state.store, run_id, task_id).await
                    {
                        match finalize_worktree_merge_or_resolve_conflict(
                            state,
                            &item,
                            Some(agent_id),
                            None,
                            None,
                        )
                        .await
                        {
                            Ok(MergeFinalization::Merged { .. }) => {
                                advance_and_dispatch_run(state, workspace_id, run_id).await;
                            }
                            Ok(MergeFinalization::Escalated { .. }) => {}
                            Err(err) => {
                                if !is_merge_already_in_flight_err(&err) {
                                    let _ =
                                        persist_pending_worktree_merge(&state.store, &item).await;
                                    emit_worktree_merge_failed(
                                        state,
                                        workspace_id,
                                        &item,
                                        Some(agent_id),
                                        &err.to_string(),
                                    )
                                    .await;
                                }
                                tracing::warn!(
                                    run_id = %run_id,
                                    task_id = %task_id,
                                    error = %err,
                                    "late-approval self-handoff worktree merge failed"
                                );
                                return Err(err);
                            }
                        }
                    } else {
                        advance_run_waves_for_in_review_task(state, workspace_id, run_id, task_id)
                            .await;
                    }
                } else {
                    let _ = cleanup_worktree_only(state, &pending).await;
                    advance_run_waves_for_in_review_task(state, workspace_id, run_id, task_id)
                        .await;
                }
            } else {
                advance_run_waves_for_in_review_task(state, workspace_id, run_id, task_id).await;
            }
        }
        TaskStatus::Failed
        | TaskStatus::Ready
        | TaskStatus::Backlog
        | TaskStatus::Blocked
        | TaskStatus::Cancelled => {
            if let Some((wt_info, target_branch)) = worktree_pair {
                let pending = PendingWorktreeMerge {
                    worktree: wt_info,
                    target_branch,
                    run_id: run_id.to_string(),
                    task_id: task_id.to_string(),
                };
                let _ = cleanup_worktree_only(state, &pending).await;
            }
        }
    }
    Ok(())
}

async fn merge_task_metadata(state: &AppState, task_id: &str, patch_entries: &[(&str, Value)]) {
    let Ok(task) = state.store.get_task(task_id).await else {
        return;
    };
    let mut map = match task.metadata {
        Value::Object(m) => m,
        _ => serde_json::Map::new(),
    };
    for (k, v) in patch_entries {
        map.insert((*k).to_string(), v.clone());
    }
    let _ = state
        .store
        .update_task(
            task_id,
            TaskUpdatePatch {
                metadata: Some(Value::Object(map)),
                expected_version: Some(task.version),
                ..Default::default()
            },
        )
        .await;
}

#[allow(clippy::too_many_arguments)]
async fn execute_live_step_with_session(
    state: &AppState,
    workspace_id: &str,
    workspace_root: &Path,
    run_id: &str,
    compiled_plan: &CompiledPlan,
    step_id: &str,
    task_id: &str,
    lane_index: usize,
    session_parent_override: Option<&str>,
) -> LokiroResult<()> {
    let task = state.store.get_task(task_id).await?;
    let run_override = run_model_override(&state.store, run_id).await;
    let binding =
        resolve_live_binding(state, workspace_id, workspace_root, &task, run_override.as_ref())
            .await;

    let Some(adapter) = binding.adapter else {
        let _ = state
            .store
            .append_audit_event(
                workspace_id,
                Some(run_id),
                Some(task_id),
                None,
                "orchestrator.awaiting_mcp_agent",
                "system",
                json!({
                    "provider": binding.provider,
                    "transport": binding.transport,
                    "reason": binding.fallback_reason,
                    "mcp_url": format!("http://127.0.0.1:{}/mcp", state.http_port),
                }),
            )
            .await;
        return Ok(());
    };

    let task_session_key = format!("task:{}", task.id);
    let is_compatible_session = |s: &SharedConversationSession| -> bool {
        s.provider == binding.provider
            && is_resumable_transport(s.transport)
            && (s.transport == binding.transport
                || matches!(
                    (s.transport, binding.transport),
                    (AgentTransport::CodexExec, AgentTransport::CodexExec)
                        | (AgentTransport::CodexAppServer, AgentTransport::CodexAppServer)
                        | (AgentTransport::CodexApi, AgentTransport::CodexApi)
                        | (AgentTransport::GeminiApi, AgentTransport::GeminiApi)
                ))
    };

    let load_compatible_meta_session = || -> Option<SharedConversationSession> {
        let meta_conv_id = task
            .metadata
            .get("shared_conversation_id")
            .or_else(|| task.metadata.get("parent_conversation_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let meta_provider_ok = task
            .metadata
            .get("shared_conversation_provider")
            .and_then(Value::as_str)
            .is_none_or(|p| p == binding.provider.as_str());
        let meta_transport_ok = task
            .metadata
            .get("shared_conversation_transport")
            .and_then(Value::as_str)
            .is_none_or(|t| t == binding.transport.as_str());
        if !(meta_provider_ok && meta_transport_ok) {
            return None;
        }
        Some(SharedConversationSession {
            conversation_id: meta_conv_id.to_string(),
            provider: binding.provider,
            transport: binding.transport,
            model: binding.model.clone(),
            turns: Vec::new(),
            frozen_system_prompt: None,
            prefix_sha256: None,
            seen_doc_versions: BTreeMap::new(),
            seen_message_ids: Vec::new(),
            seen_handoff_fingerprints: BTreeMap::new(),
            seen_supplement_count: 0,
            seen_task_ids: Vec::new(),
        })
    };

    let mut compatible_session: Option<SharedConversationSession> = None;
    let mut session_continuation: Option<SessionContinuation> = None;
    let mut session_strategy = "fresh_shared_prefix";
    let mut lock_key: Option<String> = None;
    let mut session_key: Option<String> = None;

    if is_resumable_transport(binding.transport) && shared_conversation_enabled(&task) {
        // Priority 1: Own task revision resume (task:<task_id>).
        if let Some(own_sess) =
            load_workspace_shared_session(&state.store, workspace_id, Some(run_id), &task_session_key)
                .await
                .filter(is_compatible_session)
        {
            session_continuation = Some(SessionContinuation::Resume {
                session_id: own_sess.conversation_id.clone(),
            });
            compatible_session = Some(own_sess);
            session_strategy = "task_resume";
            lock_key = Some(task_session_key.clone());
            session_key = Some(task_session_key.clone());
        } else if let Some(pid) = session_parent_override {
            // Priority 2: Explicit serial sibling resume (when shared_conversation_mode == "serial_resume").
            let loaded =
                load_workspace_shared_session(&state.store, workspace_id, Some(run_id), pid)
                    .await
                    .or_else(load_compatible_meta_session)
                    .filter(is_compatible_session);
            if let Some(s) = loaded {
                session_continuation = Some(SessionContinuation::Resume {
                    session_id: s.conversation_id.clone(),
                });
                compatible_session = Some(s);
                session_strategy = "serial_sibling_resume";
                session_key = Some(pid.to_string());
            }
        } else if task.created_by_type == TaskAuthorType::Agent {
            // Priority 3: Parallel Fork from immutable parent decompose anchor (no parent lock!).
            if let Some(ref pid) = task.parent_task_id {
                let loaded =
                    load_workspace_shared_session(&state.store, workspace_id, Some(run_id), pid)
                        .await
                        .or_else(load_compatible_meta_session)
                        .filter(is_compatible_session);
                if let Some(s) = loaded {
                    session_continuation = Some(SessionContinuation::Fork {
                        session_id: s.conversation_id.clone(),
                    });
                    compatible_session = Some(s);
                    session_strategy = "parent_fork";
                    session_key = Some(pid.clone());
                }
            }
        } else {
            // Priority 4: Human parent roll-up resuming its own decompose anchor session.
            let loaded =
                load_workspace_shared_session(&state.store, workspace_id, Some(run_id), &task.id)
                    .await
                    .or_else(load_compatible_meta_session)
                    .filter(is_compatible_session);
            if let Some(s) = loaded {
                session_continuation = Some(SessionContinuation::Resume {
                    session_id: s.conversation_id.clone(),
                });
                compatible_session = Some(s);
                session_strategy = "parent_rollup_resume";
                lock_key = Some(task.id.clone());
                session_key = Some(task.id.clone());
            }
        }
    }

    // Acquire per-workspace session lock only when resuming a mutable session (not for parallel parent_fork).
    let _session_guard = if session_parent_override.is_none()
        && let Some(ref lk) = lock_key
    {
        let lock = state
            .workspace_parent_session_lock(workspace_id, Some(run_id), lk)
            .await;
        Some(lock.lock_owned().await)
    } else {
        None
    };

    let inherited_from_parent = session_continuation.is_some();

    let agent_id = format!(
        "live-{}-{}-{}",
        binding.provider.as_str(),
        short_id(run_id),
        short_id(task_id)
    );
    let mut agent_meta = json!({ "lane": lane_index });
    if let Some(obj) = agent_meta.as_object_mut() {
        binding.telemetry.write_to_json_object(obj, None);
    }

    state
        .store
        .register_agent(AgentInfo {
            id: agent_id.clone(),
            workspace_id: workspace_id.to_string(),
            name: format!(
                "{} Worker ({})",
                binding.provider.as_str(),
                task.title
            ),
            provider: binding.provider,
            transport: binding.transport,
            status: AgentStatus::Idle,
            capabilities: task
                .metadata
                .get("role_tag")
                .and_then(Value::as_str)
                .map(|r| vec![r.to_string()])
                .unwrap_or_default(),
            current_task_id: None,
            last_heartbeat_at: Utc::now(),
            metadata: agent_meta,
            registered_at: Utc::now(),
        })
        .await?;

    let claimed = state
        .store
        .claim_task_atomic(workspace_id, Some(run_id), task_id, &agent_id, Some(600))
        .await?;
    state.track_leases(&claimed.leases);

    let all_tasks = state
        .store
        .list_tasks(workspace_id, None)
        .await
        .unwrap_or_default();
    let is_parent_rollup = is_parent_rollup_task(compiled_plan, &task, &all_tasks);
    let step_phase: &'static str = if is_parent_rollup {
        "optimizing"
    } else {
        "executing"
    };
    let step_role: &'static str = if is_parent_rollup {
        "parent_rollup"
    } else {
        "leaf"
    };
    let child_task_ids = if is_parent_rollup {
        collect_rollup_child_task_ids(compiled_plan, &task, &all_tasks)
    } else {
        Vec::new()
    };

    let step_job = state
        .store
        .create_runtime_job(RuntimeJob {
            id: String::new(),
            workspace_id: workspace_id.to_string(),
            run_id: Some(run_id.to_string()),
            task_id: task_id.to_string(),
            job_kind: RuntimeJobKind::Step,
            status: RuntimeJobStatus::Running,
            provider: Some(binding.provider),
            transport: Some(binding.transport),
            agent_id: Some(agent_id.clone()),
            conversation_id: None,
            model: binding.telemetry.effective_model.clone(),
            effort: binding.effort,
            attempt_count: 1,
            last_error: None,
            payload_json: json!({
                "step_id": step_id,
                "lane_index": lane_index,
                "session_key": session_key,
                "phase": step_phase,
                "step_role": step_role,
                "child_task_ids": child_task_ids,
                "session_strategy": session_strategy,
            }),
            started_at: Utc::now(),
            updated_at: Utc::now(),
            finished_at: None,
        })
        .await?;

    let (working_dir, worktree_pair) = match provision_step_worktree(
        state,
        workspace_id,
        workspace_root,
        run_id,
        &task,
        &agent_id,
    )
    .await
    {
        Ok(res) => res,
        Err(err) => {
            let _ = state
                .store
                .finish_runtime_job(&step_job.id, RuntimeJobStatus::Failed, Some(&err.to_string()))
                .await;
            return Err(err);
        }
    };

    let prompt_bundle = build_live_task_prompt_parts(
        state,
        workspace_id,
        workspace_root,
        run_id,
        &agent_id,
        &task,
        compiled_plan,
        &working_dir,
        compatible_session.as_ref(),
    )
    .await;

    let mut dispatch_payload = json!({
        "provider": binding.provider,
        "transport": binding.transport,
        "agent_id": agent_id,
        "phase": step_phase,
        "step_role": step_role,
        "child_task_ids": child_task_ids,
        "inherited_from_parent": inherited_from_parent,
        "session_strategy": session_strategy,
        "prefix_sha256": prompt_bundle.prefix_sha256,
        "parent_session_id": session_continuation.as_ref().map(|c| match c {
            SessionContinuation::Resume { session_id }
            | SessionContinuation::Fork { session_id } => session_id.as_str(),
        }),
    });
    if let Some(obj) = dispatch_payload.as_object_mut() {
        binding.telemetry.write_to_json_object(obj, None);
        obj.insert("workspace_id".to_string(), json!(workspace_id));
        obj.insert(
            "workspace_root".to_string(),
            json!(crate::workspace_path::normalize_workspace_root_path(
                &workspace_root.to_string_lossy()
            )),
        );
    }
    let _ = state
        .store
        .append_audit_event(
            workspace_id,
            Some(run_id),
            Some(task_id),
            Some(&agent_id),
            "orchestrator.step_dispatched",
            "system",
            dispatch_payload,
        )
        .await;
    let start_msg = if is_parent_rollup {
        "Parent rollup optimization started"
    } else {
        "Worker started execution"
    };
    let _ = state
        .store
        .report_task_progress(
            workspace_id,
            Some(run_id),
            task_id,
            &agent_id,
            Some(5),
            start_msg,
        )
        .await;

    let (effective_prompt, effective_sys_prompt, conversation_history) = match binding.transport {
        AgentTransport::CodexApi | AgentTransport::GeminiApi => (
            prompt_bundle.delta_prompt.clone(),
            Some(prompt_bundle.effective_system_prefix.clone()),
            compatible_session
                .as_ref()
                .map(|s| s.turns.clone())
                .unwrap_or_default(),
        ),
        AgentTransport::AntigravityConversation => (
            prompt_bundle.delta_prompt.clone(),
            Some(prompt_bundle.effective_system_prefix.clone()),
            Vec::new(),
        ),
        AgentTransport::CodexExec | AgentTransport::CodexAppServer => {
            if session_continuation.is_some() {
                (
                    prompt_bundle.delta_prompt.clone(),
                    Some(prompt_bundle.effective_system_prefix.clone()),
                    Vec::new(),
                )
            } else {
                (
                    prompt_bundle.full_prompt.clone(),
                    Some(prompt_bundle.effective_system_prefix.clone()),
                    Vec::new(),
                )
            }
        }
        _ => (prompt_bundle.full_prompt.clone(), None, Vec::new()),
    };

    let mut exec_metadata = task.metadata.clone();
    let resolved_ws_root =
        enrich_workspace_exec_metadata(state, &mut exec_metadata, workspace_id, workspace_root)
            .await;
    if let Some(obj) = exec_metadata.as_object_mut() {
        obj.insert(
            "fallback_full_prompt".to_string(),
            json!(prompt_bundle.fallback_full_prompt),
        );
    }

    let cache_key = Some(format!(
        "lokiro:{}:ctx:{}",
        workspace_id, prompt_bundle.workspace_prefix_hash
    ));

    let approval_callback = if binding.transport == AgentTransport::CodexAppServer {
        Some(
            spawn_approval_bridge_relay(
                state.clone(),
                workspace_id.to_string(),
                Some(run_id.to_string()),
                Some(task_id.to_string()),
                Some(agent_id.clone()),
            )
            .into_callback(),
        )
    } else {
        None
    };

    let (events_tx, events_rx) = mpsc::channel(64);
    let runtime_telemetry = Arc::new(tokio::sync::Mutex::new(RuntimeTelemetryState::new(
        binding.telemetry.clone(),
    )));
    let events_handle = spawn_adapter_event_relay(
        state.store.clone(),
        workspace_id.to_string(),
        Some(run_id.to_string()),
        task_id.to_string(),
        agent_id.clone(),
        step_phase,
        TelemetryRelayContext {
            transport: binding.transport,
            shared: runtime_telemetry.clone(),
            sync_agent_metadata: true,
            job_ids: vec![step_job.id.clone()],
        },
        inherited_from_parent,
        events_rx,
    );

    let ctx = ExecutionContext {
        workspace_id: workspace_id.to_string(),
        run_id: Some(run_id.to_string()),
        step_id: step_id.to_string(),
        agent_id: agent_id.clone(),
        task: task.clone(),
        workspace_root: resolved_ws_root,
        working_dir: working_dir.clone(),
        mcp_server_url: Some(format!("http://127.0.0.1:{}/mcp", state.http_port)),
        prompt: effective_prompt.clone(),
        system_prompt: effective_sys_prompt,
        session_continuation,
        cache_key,
        conversation_history,
        model: binding.telemetry.adapter_model.clone(),
        effort: binding.effort,
        approval_handler: approval_callback,
        metadata: exec_metadata,
    };

    let outcome = match adapter.execute(ctx, events_tx).await {
        Ok(outcome) => {
            let _ = events_handle.await;
            outcome
        }
        Err(err) => {
            let _ = events_handle.await;
            let _ = state
                .store
                .finish_runtime_job(&step_job.id, RuntimeJobStatus::Failed, Some(&err.to_string()))
                .await;
            if let Some((wt_info, target_branch)) = worktree_pair {
                let pending = PendingWorktreeMerge {
                    worktree: wt_info,
                    target_branch,
                    run_id: run_id.to_string(),
                    task_id: task_id.to_string(),
                };
                let _ = cleanup_worktree_only(state, &pending).await;
            }
            return Err(err);
        }
    };

    let (final_telemetry, conv_id) = {
        let mut guard = runtime_telemetry.lock().await;
        guard.merge_outcome(&outcome);
        let needs_sync = guard.mark_sync_needed();
        let telemetry = guard.telemetry.clone();
        let cid = guard.conversation_id.clone();
        drop(guard);
        if let Some((sync_tel, sync_cid)) = needs_sync {
            sync_agent_model_telemetry(&state.store, &agent_id, &sync_tel, sync_cid.as_deref())
                .await;
        }
        (telemetry, cid)
    };

    record_antigravity_project_outcome(
        state,
        workspace_id,
        Some(run_id),
        Some(task_id),
        Some(&agent_id),
        step_phase,
        &outcome,
    )
    .await;

    record_step_usage(
        state,
        workspace_id,
        Some(run_id),
        Some(task_id),
        Some(step_id),
        Some(&agent_id),
        binding.provider,
        binding.transport,
        final_telemetry.effective_model.as_deref(),
        step_phase,
        &effective_prompt,
        &outcome,
    )
    .await;

    if let Some(ref cid) = conv_id {
        let mut next_turns = compatible_session
            .as_ref()
            .map(|s| s.turns.clone())
            .unwrap_or_default();
        append_session_turn_bounded(&mut next_turns, effective_prompt, outcome.summary.clone());

        let mut seen_task_ids = compatible_session
            .as_ref()
            .map(|s| s.seen_task_ids.clone())
            .unwrap_or_default();
        if !seen_task_ids.iter().any(|id| id == &task.id) {
            seen_task_ids.push(task.id.clone());
        }

        let session = SharedConversationSession {
            conversation_id: cid.clone(),
            provider: binding.provider,
            transport: binding.transport,
            model: final_telemetry.effective_model.clone(),
            turns: next_turns,
            frozen_system_prompt: Some(prompt_bundle.effective_system_prefix),
            prefix_sha256: Some(prompt_bundle.prefix_sha256),
            seen_doc_versions: prompt_bundle.delivered_doc_versions,
            seen_message_ids: prompt_bundle.delivered_message_ids,
            seen_handoff_fingerprints: prompt_bundle.delivered_handoff_fingerprints,
            seen_supplement_count: prompt_bundle.total_supplement_count,
            seen_task_ids,
        };
        // Always persist under task's own session key (`task:<id>`) for revision retries & conflict forks.
        save_workspace_shared_session(
            &state.store,
            workspace_id,
            Some(run_id),
            &task_session_key,
            &session,
        )
        .await;
        // Only update the shared/parent key for explicit serial resume or parent roll-up;
        // NEVER overwrite the immutable parent decompose anchor on `parent_fork`.
        if matches!(session_strategy, "serial_sibling_resume" | "parent_rollup_resume")
            && let Some(ref sk) = session_key
        {
            save_workspace_shared_session(&state.store, workspace_id, Some(run_id), sk, &session)
                .await;
        }
        merge_task_metadata(
            state,
            task_id,
            &[
                ("shared_conversation_id", json!(cid)),
                ("shared_conversation_provider", json!(binding.provider.as_str())),
                ("shared_conversation_transport", json!(binding.transport.as_str())),
                ("workspace_id", json!(workspace_id)),
            ],
        )
        .await;
    }

    if let Some(candidate) = extract_generated_title_from_outcome(&outcome) {
        maybe_sync_generated_task_title(&state.store, task_id, &candidate, "execution_outcome")
            .await;
    }

    if let Err(err) = reconcile_task_outcome(
        state,
        workspace_id,
        run_id,
        compiled_plan,
        &task,
        &agent_id,
        &outcome.summary,
        worktree_pair,
    )
    .await
    {
        let _ = state
            .store
            .finish_runtime_job(&step_job.id, RuntimeJobStatus::Failed, Some(&err.to_string()))
            .await;
        return Err(err);
    }

    let _ = state
        .store
        .finish_runtime_job(&step_job.id, RuntimeJobStatus::Completed, None)
        .await;

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn execute_live_shared_group(
    state: &AppState,
    workspace_id: &str,
    workspace_root: &Path,
    run_id: &str,
    compiled_plan: &CompiledPlan,
    parent_task_id: &str,
    steps_and_tasks: &[(lokiro_core::RunStep, TaskNode)],
    binding: ResolvedLiveBinding,
) -> LokiroResult<()> {
    let Some(adapter) = binding.adapter else {
        return Ok(());
    };

    let parent_task = state.store.get_task(parent_task_id).await.ok();
    let parent_title = parent_task
        .as_ref()
        .map(|t| t.title.clone())
        .unwrap_or_else(|| parent_task_id.to_string());

    struct PreparedSibling {
        task: TaskNode,
        agent_id: String,
        job_id: String,
        working_dir: std::path::PathBuf,
        worktree_pair: Option<(lokiro_runtime::WorktreeInfo, String)>,
    }

    let mut prepared: Vec<PreparedSibling> = Vec::with_capacity(steps_and_tasks.len());
    let sibling_count = steps_and_tasks.len();

    let cleanup_prepared = |items: Vec<PreparedSibling>, fail_err: LokiroError| {
        let state = state.clone();
        let workspace_id = workspace_id.to_string();
        let run_id = run_id.to_string();
        async move {
            let err_msg = fail_err.to_string();
            for p in items {
                let _ = state
                    .store
                    .finish_runtime_job(&p.job_id, RuntimeJobStatus::Failed, Some(&err_msg))
                    .await;
                if let Some((wt_info, target_branch)) = p.worktree_pair {
                    let pending = PendingWorktreeMerge {
                        worktree: wt_info,
                        target_branch,
                        run_id: run_id.clone(),
                        task_id: p.task.id.clone(),
                    };
                    let _ = cleanup_worktree_only(&state, &pending).await;
                }
                handle_worker_step_error(
                    &state,
                    &workspace_id,
                    &run_id,
                    &p.task.id,
                    &p.agent_id,
                    &fail_err,
                )
                .await;
            }
        }
    };

    for (step, task) in steps_and_tasks {
        let agent_id = format!(
            "live-{}-{}-{}",
            binding.provider.as_str(),
            short_id(run_id),
            short_id(&task.id)
        );

        let mut agent_meta = json!({
            "lane": step.lane_index,
            "shared_conversation": true,
            "shared_parent_task_id": parent_task_id,
        });
        if let Some(obj) = agent_meta.as_object_mut() {
            binding.telemetry.write_to_json_object(obj, None);
        }

        if let Err(err) = state
            .store
            .register_agent(AgentInfo {
                id: agent_id.clone(),
                workspace_id: workspace_id.to_string(),
                name: format!("{} Shared Worker ({})", binding.provider.as_str(), task.title),
                provider: binding.provider,
                transport: binding.transport,
                status: AgentStatus::Idle,
                capabilities: task
                    .metadata
                    .get("role_tag")
                    .and_then(Value::as_str)
                    .map(|r| vec![r.to_string()])
                    .unwrap_or_default(),
                current_task_id: None,
                last_heartbeat_at: Utc::now(),
                metadata: agent_meta,
                registered_at: Utc::now(),
            })
            .await
        {
            cleanup_prepared(prepared, LokiroError::Runtime(err.to_string())).await;
            return Err(err);
        }

        match state
            .store
            .claim_task_atomic(workspace_id, Some(run_id), &task.id, &agent_id, Some(600))
            .await
        {
            Ok(claimed) => state.track_leases(&claimed.leases),
            Err(err) => {
                let err_copy = match &err {
                    LokiroError::Conflict(msg) => LokiroError::Conflict(msg.clone()),
                    other => LokiroError::Runtime(other.to_string()),
                };
                cleanup_prepared(prepared, err_copy).await;
                return Err(err);
            }
        }

        let job = match state
            .store
            .create_runtime_job(RuntimeJob {
                id: String::new(),
                workspace_id: workspace_id.to_string(),
                run_id: Some(run_id.to_string()),
                task_id: task.id.clone(),
                job_kind: RuntimeJobKind::SharedGroup,
                status: RuntimeJobStatus::Running,
                provider: Some(binding.provider),
                transport: Some(binding.transport),
                agent_id: Some(agent_id.clone()),
                conversation_id: None,
                model: binding.telemetry.effective_model.clone(),
                effort: binding.effort,
                attempt_count: 1,
                last_error: None,
                payload_json: json!({
                    "parent_task_id": parent_task_id,
                    "step_id": step.id,
                    "lane_index": step.lane_index,
                }),
                started_at: Utc::now(),
                updated_at: Utc::now(),
                finished_at: None,
            })
            .await
        {
            Ok(j) => j,
            Err(err) => {
                let err_copy = LokiroError::Runtime(err.to_string());
                cleanup_prepared(prepared, err_copy).await;
                return Err(err);
            }
        };

        let mut dispatch_payload = json!({
            "provider": binding.provider,
            "transport": binding.transport,
            "agent_id": agent_id,
            "phase": "executing",
            "step_role": "leaf",
            "shared_conversation": true,
            "shared_parent_task_id": parent_task_id,
            "shared_sibling_count": sibling_count,
        });
        if let Some(obj) = dispatch_payload.as_object_mut() {
            binding.telemetry.write_to_json_object(obj, None);
            obj.insert("workspace_id".to_string(), json!(workspace_id));
            obj.insert(
                "workspace_root".to_string(),
                json!(crate::workspace_path::normalize_workspace_root_path(
                    &workspace_root.to_string_lossy()
                )),
            );
        }
        let _ = state
            .store
            .append_audit_event(
                workspace_id,
                Some(run_id),
                Some(&task.id),
                Some(&agent_id),
                "orchestrator.step_dispatched",
                "system",
                dispatch_payload,
            )
            .await;
        let _ = state
            .store
            .report_task_progress(
                workspace_id,
                Some(run_id),
                &task.id,
                &agent_id,
                Some(5),
                "Shared worker started execution",
            )
            .await;

        match provision_step_worktree(
            state,
            workspace_id,
            workspace_root,
            run_id,
            task,
            &agent_id,
        )
        .await
        {
            Ok((working_dir, worktree_pair)) => {
                prepared.push(PreparedSibling {
                    task: task.clone(),
                    agent_id,
                    job_id: job.id,
                    working_dir,
                    worktree_pair,
                });
            }
            Err(err) => {
                let _ = state
                    .store
                    .finish_runtime_job(&job.id, RuntimeJobStatus::Failed, Some(&err.to_string()))
                    .await;
                handle_worker_step_error(
                    state,
                    workspace_id,
                    run_id,
                    &task.id,
                    &agent_id,
                    &err,
                )
                .await;
                cleanup_prepared(prepared, LokiroError::Runtime(err.to_string())).await;
                return Err(err);
            }
        }
    }

    let prompt_entries: Vec<(&TaskNode, &str, &Path)> = prepared
        .iter()
        .map(|p| (&p.task, p.agent_id.as_str(), p.working_dir.as_path()))
        .collect();
    let (static_system_prefix, dynamic_batch_body, workspace_prefix_hash) = build_shared_group_prompt(
        state,
        workspace_id,
        workspace_root,
        run_id,
        parent_task_id,
        &parent_title,
        compiled_plan,
        &prompt_entries,
    )
    .await;

    let lead = &prepared[0];
    let targets: Vec<(String, String)> = prepared
        .iter()
        .map(|p| (p.task.id.clone(), p.agent_id.clone()))
        .collect();
    let job_ids: Vec<String> = prepared.iter().map(|p| p.job_id.clone()).collect();

    let (events_tx, events_rx) = mpsc::channel(64);
    let runtime_telemetry = Arc::new(tokio::sync::Mutex::new(RuntimeTelemetryState::new(
        binding.telemetry.clone(),
    )));
    let events_handle = spawn_shared_group_event_relay(
        state.store.clone(),
        workspace_id.to_string(),
        run_id.to_string(),
        parent_task_id.to_string(),
        targets,
        TelemetryRelayContext {
            transport: binding.transport,
            shared: runtime_telemetry.clone(),
            sync_agent_metadata: true,
            job_ids,
        },
        events_rx,
    );

    let full_group_prompt = format!("{static_system_prefix}\n\n{dynamic_batch_body}");
    let mut group_meta = lead.task.metadata.clone();
    clear_exec_conversation_title_override(&mut group_meta);
    if let Some(obj) = group_meta.as_object_mut() {
        obj.insert(
            "conversation_tags".to_string(),
            json!(["shared-context", format!("parent:{parent_task_id}")]),
        );
        obj.insert("fallback_full_prompt".to_string(), json!(full_group_prompt));
    }
    let resolved_ws_root =
        enrich_workspace_exec_metadata(state, &mut group_meta, workspace_id, workspace_root).await;

    let mut group_anchor_task = parent_task.unwrap_or_else(|| lead.task.clone());
    if group_anchor_task.isolation_mode == IsolationMode::ReadOnly {
        group_anchor_task.isolation_mode = lead.task.isolation_mode;
    }

    let (effective_group_prompt, effective_group_sys_prompt) = match binding.transport {
        AgentTransport::CodexApi
        | AgentTransport::GeminiApi
        | AgentTransport::AntigravityConversation => (
            dynamic_batch_body.clone(),
            Some(static_system_prefix.clone()),
        ),
        _ => (full_group_prompt.clone(), None),
    };

    let prompt_for_usage = full_group_prompt;
    let step_id_for_usage = format!("shared-{}", short_id(parent_task_id));
    let ctx = ExecutionContext {
        workspace_id: workspace_id.to_string(),
        run_id: Some(run_id.to_string()),
        step_id: step_id_for_usage.clone(),
        agent_id: lead.agent_id.clone(),
        task: group_anchor_task,
        workspace_root: resolved_ws_root.clone(),
        working_dir: resolved_ws_root,
        mcp_server_url: Some(format!("http://127.0.0.1:{}/mcp", state.http_port)),
        prompt: effective_group_prompt,
        system_prompt: effective_group_sys_prompt,
        session_continuation: None,
        cache_key: Some(format!(
            "lokiro:{workspace_id}:ctx:{workspace_prefix_hash}"
        )),
        conversation_history: Vec::new(),
        model: binding.telemetry.adapter_model.clone(),
        effort: binding.effort,
        approval_handler: None,
        metadata: group_meta,
    };

    let outcome = match adapter.execute(ctx, events_tx).await {
        Ok(outcome) => {
            let _ = events_handle.await;
            outcome
        }
        Err(err) => {
            let _ = events_handle.await;
            cleanup_prepared(prepared, LokiroError::Runtime(err.to_string())).await;
            return Err(err);
        }
    };

    let (final_telemetry, conv_id) = {
        let mut guard = runtime_telemetry.lock().await;
        guard.merge_outcome(&outcome);
        let needs_sync = guard.mark_sync_needed();
        let telemetry = guard.telemetry.clone();
        let cid = guard.conversation_id.clone();
        drop(guard);
        if let Some((sync_tel, sync_cid)) = needs_sync {
            for p in &prepared {
                sync_agent_model_telemetry(&state.store, &p.agent_id, &sync_tel, sync_cid.as_deref())
                    .await;
            }
        }
        (telemetry, cid)
    };

    record_antigravity_project_outcome(
        state,
        workspace_id,
        Some(run_id),
        Some(parent_task_id),
        Some(&lead.agent_id),
        "executing",
        &outcome,
    )
    .await;

    record_step_usage(
        state,
        workspace_id,
        Some(run_id),
        Some(parent_task_id),
        Some(&step_id_for_usage),
        Some(&lead.agent_id),
        binding.provider,
        binding.transport,
        final_telemetry.effective_model.as_deref(),
        "executing",
        &prompt_for_usage,
        &outcome,
    )
    .await;

    if let Some(ref cid) = conv_id {
        let prefix_sha = short_sha256(&static_system_prefix);
        let session = SharedConversationSession {
            conversation_id: cid.clone(),
            provider: binding.provider,
            transport: binding.transport,
            model: final_telemetry.effective_model.clone(),
            turns: Vec::new(),
            frozen_system_prompt: Some(static_system_prefix),
            prefix_sha256: Some(prefix_sha),
            seen_doc_versions: BTreeMap::new(),
            seen_message_ids: Vec::new(),
            seen_handoff_fingerprints: BTreeMap::new(),
            seen_supplement_count: 0,
            seen_task_ids: prepared.iter().map(|p| p.task.id.clone()).collect(),
        };
        save_workspace_shared_session(
            &state.store,
            workspace_id,
            Some(run_id),
            parent_task_id,
            &session,
        )
        .await;
        merge_task_metadata(
            state,
            parent_task_id,
            &[
                ("shared_conversation_id", json!(cid)),
                ("workspace_id", json!(workspace_id)),
            ],
        )
        .await;
    }

    if let Some(candidate) = extract_generated_title_from_outcome(&outcome) {
        maybe_sync_generated_task_title(
            &state.store,
            parent_task_id,
            &candidate,
            "shared_execution_outcome",
        )
        .await;
    }

    for p in prepared {
        if let Some(ref cid) = conv_id {
            merge_task_metadata(
                state,
                &p.task.id,
                &[
                    ("shared_conversation_id", json!(cid)),
                    ("shared_conversation_provider", json!(binding.provider.as_str())),
                    ("shared_conversation_transport", json!(binding.transport.as_str())),
                ],
            )
            .await;
        }
        if let Err(err) = reconcile_task_outcome(
            state,
            workspace_id,
            run_id,
            compiled_plan,
            &p.task,
            &p.agent_id,
            &outcome.summary,
            p.worktree_pair,
        )
        .await
        {
            let _ = state
                .store
                .finish_runtime_job(&p.job_id, RuntimeJobStatus::Failed, Some(&err.to_string()))
                .await;
            return Err(err);
        }
        let _ = state
            .store
            .finish_runtime_job(&p.job_id, RuntimeJobStatus::Completed, None)
            .await;
    }

    Ok(())
}

async fn commit_worktree_and_check_ahead(
    state: &AppState,
    wt_info: &lokiro_runtime::WorktreeInfo,
    target_branch: &str,
    task_id: &str,
    task_title: &str,
) -> (Option<String>, bool) {
    let diff_summary = match state
        .worktree_mgr
        .capture_diff_summary(&wt_info.worktree_path)
        .await
    {
        Ok(diff) if !diff.changed_files.is_empty() => {
            Some(format!("{} files: {}", diff.changed_files.len(), diff.stat))
        }
        _ => None,
    };
    let committed = {
        let lock = state.repo_lock(wt_info.repo_root.clone()).await;
        let _guard = lock.lock().await;
        state
            .worktree_mgr
            .commit_worktree_changes(
                &wt_info.worktree_path,
                &format!("lokiro({}): {}", short_id(task_id), task_title),
            )
            .await
            .ok()
            .flatten()
    };
    let has_commits = committed.is_some()
        || state
            .worktree_mgr
            .has_commits_ahead(&wt_info.repo_root, &wt_info.branch, target_branch)
            .await;
    (diff_summary, has_commits)
}

fn collect_ancestor_chain(
    task: &TaskNode,
    all_tasks: &[TaskNode],
    all_edges: &[TaskEdge],
) -> Vec<AncestorContextSlice> {
    let task_map: HashMap<&str, &TaskNode> =
        all_tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    let mut ancestors_rev: Vec<AncestorContextSlice> = Vec::new();
    let mut visited: BTreeSet<String> = BTreeSet::new();
    visited.insert(task.id.clone());

    let mut curr = task;
    loop {
        let next_parent_id = curr
            .parent_task_id
            .as_deref()
            .filter(|pid| !visited.contains(*pid))
            .map(str::to_string)
            .or_else(|| {
                let mut candidates: Vec<&str> = all_edges
                    .iter()
                    .filter(|e| e.to_task_id == curr.id && !visited.contains(&e.from_task_id))
                    .map(|e| e.from_task_id.as_str())
                    .collect();
                candidates.sort_unstable();
                candidates.first().map(|s| (*s).to_string())
            });

        let Some(pid) = next_parent_id else {
            break;
        };
        if !visited.insert(pid.clone()) {
            break;
        }
        let Some(parent_node) = task_map.get(pid.as_str()).copied() else {
            break;
        };
        let decomposition_summary = parent_node
            .metadata
            .get("decomposition_summary")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let shared_conversation_id = parent_node
            .metadata
            .get("shared_conversation_id")
            .or_else(|| parent_node.metadata.get("decomposition_conversation_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        ancestors_rev.push(AncestorContextSlice {
            task_id: parent_node.id.clone(),
            title: parent_node.title.clone(),
            description: parent_node.description.clone(),
            decomposition_summary,
            shared_conversation_id,
        });
        curr = parent_node;
    }

    ancestors_rev.reverse();
    ancestors_rev
}

fn collect_sibling_slices(
    parent_id: &str,
    exclude_task_id: Option<&str>,
    all_tasks: &[TaskNode],
    step_map: &HashMap<&str, &lokiro_core::RunStep>,
    fallback_handoffs: &HashMap<String, (Option<String>, Option<String>)>,
) -> Vec<SiblingTaskSlice> {
    let mut siblings: Vec<SiblingTaskSlice> = all_tasks
        .iter()
        .filter(|t| {
            t.status != TaskStatus::Cancelled
                && t.parent_task_id.as_deref() == Some(parent_id)
                && exclude_task_id.is_none_or(|ex| t.id != ex)
        })
        .map(|t| {
            let step = step_map.get(t.id.as_str()).copied();
            let handoff_summary = step
                .and_then(|s| s.handoff_summary.clone())
                .or_else(|| fallback_handoffs.get(&t.id).and_then(|f| f.0.clone()));
            SiblingTaskSlice {
                task_id: t.id.clone(),
                title: t.title.clone(),
                status: t.status,
                write_scope: t.write_scope.clone(),
                handoff_summary,
            }
        })
        .collect();
    siblings.sort_by(|a, b| a.task_id.cmp(&b.task_id));
    siblings
}

fn has_pinned_architecture_doc(pinned_docs: &[&MasterContextDoc]) -> bool {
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

/// Builds the strictly static, byte-stable KV-cache prefix shared across sibling tasks and waves.
///
/// Includes ONLY:
/// - Workspace header & MCP URL & execution order
/// - Sorted pinned Master Context docs (+ auto-cached Workspace Architecture & Hot-File Map when missing)
/// - Immutable ancestor goal chain & sanitized parent decomposition understanding
///
/// Strictly EXCLUDES volatile runtime state (`Shared Sibling Plan` statuses/handoffs,
/// task-specific `scoped_docs`, single-call `extra_parent_hint`, and `Recent Visible Channel Messages`).
pub fn build_cacheable_context_prefix(
    workspace_id: &str,
    port: u16,
    workspace_root: Option<&Path>,
    docs: &[MasterContextDoc],
    anchor_task: &TaskNode,
    all_tasks: &[TaskNode],
    all_edges: &[TaskEdge],
) -> String {
    build_static_context_prefix(
        workspace_id,
        None,
        port,
        workspace_root,
        docs,
        anchor_task,
        all_tasks,
        all_edges,
        None,
        None,
    )
    .system_prefix
}

#[allow(dead_code)]
fn render_scoped_docs_section(scoped_docs: &[MasterContextDoc]) -> String {
    if scoped_docs.is_empty() {
        return String::new();
    }
    let body = scoped_docs
        .iter()
        .map(|d| format!("### {} ({})\n{}", d.title, d.slug, d.content))
        .collect::<Vec<_>>()
        .join("\n\n");
    format!("## Task-Scoped Context\n{body}")
}

#[allow(dead_code)]
fn render_sibling_plan_section(
    parent_id: &str,
    all_tasks: &[TaskNode],
    step_map: &HashMap<&str, &lokiro_core::RunStep>,
    fallback_handoffs: &HashMap<String, (Option<String>, Option<String>)>,
) -> String {
    let siblings = collect_sibling_slices(parent_id, None, all_tasks, step_map, fallback_handoffs);
    if siblings.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = siblings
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
            if let Some(ref raw_h) = s.handoff_summary {
                let clean = sanitize_context_summary(raw_h, 128);
                if !clean.is_empty() {
                    line.push_str(&format!(" — Handoff: {clean}"));
                }
            }
            line
        })
        .collect();
    format!(
        "## Shared Sibling Plan (Parent `{parent_id}`)\n{}",
        lines.join("\n")
    )
}

fn doc_versions_map(docs: &[MasterContextDoc]) -> BTreeMap<String, i64> {
    docs.iter().map(|d| (d.id.clone(), d.version)).collect()
}

struct CacheablePrefixBundle {
    workspace_prefix_hash: String,
    system_prefix: String,
    prefix_sha256: String,
    pinned_doc_versions: BTreeMap<String, i64>,
}

#[allow(clippy::too_many_arguments)]
fn build_static_context_prefix(
    workspace_id: &str,
    workspace_name: Option<&str>,
    port: u16,
    workspace_root: Option<&Path>,
    docs: &[MasterContextDoc],
    anchor_task: &TaskNode,
    all_tasks: &[TaskNode],
    all_edges: &[TaskEdge],
    extra_parent_hint: Option<&str>,
    include_siblings_for_parent: Option<&str>,
) -> CacheablePrefixBundle {
    // Layer 0 (Workspace Immutable Prefix): pinned Master Context docs ONLY (no per-task scoped docs).
    let mut pinned_docs: Vec<&MasterContextDoc> = docs.iter().filter(|d| d.pinned).collect();
    pinned_docs.sort_by(|a, b| a.slug.cmp(&b.slug).then_with(|| a.id.cmp(&b.id)));
    let pinned_doc_versions: BTreeMap<String, i64> =
        pinned_docs.iter().map(|d| (d.id.clone(), d.version)).collect();

    let mut master_blocks: Vec<String> = pinned_docs
        .iter()
        .map(|d| format!("### {} ({})\n{}", d.title, d.slug, d.content))
        .collect();

    if !has_pinned_architecture_doc(&pinned_docs)
        && let Some(root) = workspace_root
    {
        let arch_map = build_or_get_workspace_arch_map(root);
        if !arch_map.is_empty() {
            master_blocks.push(arch_map);
        }
    }

    let ctx_section = if master_blocks.is_empty() {
        "(No pinned context docs)".to_string()
    } else {
        master_blocks.join("\n\n")
    };
    let execution_order_label =
        "Unified Bottom-Up (Leaf cases implemented & human-verified first, then parent roll-up)";
    let resolved_root_str = workspace_root
        .map(|r| crate::workspace_path::resolve_local_workspace_root_path(&r.to_string_lossy()))
        .filter(|s| !s.is_empty());
    let ws_name_clean = workspace_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            resolved_root_str
                .as_deref()
                .map(crate::workspace_path::default_workspace_name_from_path)
        });
    let workspace_identity_line = match (ws_name_clean.as_deref(), resolved_root_str.as_deref()) {
        (Some(name), Some(root)) => {
            format!("Workspace Name: `{name}` | Workspace Root Path: `{root}`\n")
        }
        (Some(name), None) => format!("Workspace Name: `{name}`\n"),
        (None, Some(root)) => format!("Workspace Root Path: `{root}`\n"),
        (None, None) => String::new(),
    };
    let layer0 = format!(
        "Lokiro Workspace `{workspace_id}` | MCP Server URL: `http://127.0.0.1:{port}/mcp`\n\
         {workspace_identity_line}\
         Workflow Execution Order: {execution_order_label}\n\n\
         ## Master Context\n\
         {ctx_section}"
    );
    let workspace_prefix_hash = short_sha256(&layer0);

    // Layer 1: Inherited Ancestor & Parent Context (bounded, sanitized decomposition summaries).
    let ancestors = collect_ancestor_chain(anchor_task, all_tasks, all_edges);
    let mut ancestor_lines = Vec::new();
    let mut seen_summaries: HashSet<String> = HashSet::new();
    for anc in &ancestors {
        let mut line = format!("- `{}` **{}**: {}", anc.task_id, anc.title, anc.description);
        if let Some(ref raw_sum) = anc.decomposition_summary {
            let clean = sanitize_context_summary(raw_sum, 256);
            if !clean.is_empty() {
                seen_summaries.insert(clean.clone());
                line.push_str(&format!("\n  - Decomposition Understanding: {clean}"));
            }
        }
        ancestor_lines.push(line);
    }
    if let Some(raw_self_sum) = anchor_task
        .metadata
        .get("decomposition_summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let clean_self = sanitize_context_summary(raw_self_sum, 256);
        if !clean_self.is_empty() && !seen_summaries.contains(&clean_self) {
            ancestor_lines.push(format!("- Inherited Parent Understanding: {clean_self}"));
        }
    }
    if let Some(hint) = extra_parent_hint.map(str::trim).filter(|s| !s.is_empty()) {
        ancestor_lines.push(format!("- Director / Parent Hint: {hint}"));
    }
    let ancestor_section = if ancestor_lines.is_empty() {
        String::new()
    } else {
        format!(
            "\n\n## Inherited Ancestor & Parent Context\n{}",
            ancestor_lines.join("\n")
        )
    };

    // Layer 2: Static Shared Sibling Plan (task IDs, titles, write scopes ONLY — no volatile status/handoffs).
    let sibling_section = if let Some(pid) = include_siblings_for_parent {
        let mut siblings: Vec<&TaskNode> = all_tasks
            .iter()
            .filter(|t| {
                t.status != TaskStatus::Cancelled
                    && t.parent_task_id.as_deref() == Some(pid)
            })
            .collect();
        siblings.sort_by(|a, b| a.id.cmp(&b.id));
        if siblings.is_empty() {
            String::new()
        } else {
            let lines: Vec<String> = siblings
                .iter()
                .map(|s| {
                    let scope = if s.write_scope.is_empty() {
                        "unrestricted".to_string()
                    } else {
                        s.write_scope.join(", ")
                    };
                    format!("- `{}` **{}** (scope: {})", s.id, s.title, scope)
                })
                .collect();
            format!(
                "\n\n## Shared Sibling Plan (Parent `{pid}`)\n{}",
                lines.join("\n")
            )
        }
    } else {
        String::new()
    };

    let system_prefix = format!("{layer0}{ancestor_section}{sibling_section}");
    let prefix_sha256 = short_sha256(&system_prefix);

    CacheablePrefixBundle {
        workspace_prefix_hash,
        system_prefix,
        prefix_sha256,
        pinned_doc_versions,
    }
}

struct LiveTaskPromptBundle {
    effective_system_prefix: String,
    prefix_sha256: String,
    workspace_prefix_hash: String,
    full_prompt: String,
    delta_prompt: String,
    fallback_full_prompt: String,
    delivered_doc_versions: BTreeMap<String, i64>,
    delivered_message_ids: Vec<String>,
    delivered_handoff_fingerprints: BTreeMap<String, String>,
    total_supplement_count: usize,
}

#[allow(clippy::too_many_arguments)]
async fn build_live_task_prompt_parts(
    state: &AppState,
    workspace_id: &str,
    workspace_root: &Path,
    run_id: &str,
    agent_id: &str,
    task: &TaskNode,
    compiled_plan: &CompiledPlan,
    working_dir: &Path,
    prior_session: Option<&SharedConversationSession>,
) -> LiveTaskPromptBundle {
    let docs = state
        .store
        .list_context_docs(workspace_id)
        .await
        .unwrap_or_default();
    let steps = state
        .store
        .list_run_steps(run_id)
        .await
        .unwrap_or_default();
    let all_tasks = state
        .store
        .list_tasks(workspace_id, None)
        .await
        .unwrap_or_default();
    let all_edges = state
        .store
        .list_edges(workspace_id)
        .await
        .unwrap_or_default();
    let title_map: std::collections::HashMap<&str, &str> = all_tasks
        .iter()
        .map(|t| (t.id.as_str(), t.title.as_str()))
        .collect();
    let edge_kind_map: std::collections::HashMap<(&str, &str), EdgeKind> = all_edges
        .iter()
        .map(|e| ((e.from_task_id.as_str(), e.to_task_id.as_str()), e.kind))
        .collect();
    let step_map: std::collections::HashMap<&str, &lokiro_core::RunStep> =
        steps.iter().map(|s| (s.task_id.as_str(), s)).collect();

    let upstream_ids: Vec<String> = compiled_plan
        .context_plan
        .iter()
        .find(|entry| entry.task_id == task.id)
        .map(|entry| entry.upstream_handoff_task_ids.clone())
        .unwrap_or_default();
    let child_tasks: Vec<&TaskNode> = all_tasks
        .iter()
        .filter(|t| {
            t.parent_task_id.as_deref() == Some(task.id.as_str())
                && t.status != TaskStatus::Cancelled
        })
        .collect();
    let is_parent_rollup = !child_tasks.is_empty();

    let mut handoff_lookup_ids = upstream_ids.clone();
    if let Some(ref pid) = task.parent_task_id {
        for t in &all_tasks {
            if t.parent_task_id.as_deref() == Some(pid.as_str())
                && !handoff_lookup_ids.contains(&t.id)
            {
                handoff_lookup_ids.push(t.id.clone());
            }
        }
    }
    for child in &child_tasks {
        if !handoff_lookup_ids.contains(&child.id) {
            handoff_lookup_ids.push(child.id.clone());
        }
    }
    let fallback_handoffs = state
        .store
        .latest_task_handoffs(workspace_id, &handoff_lookup_ids)
        .await
        .unwrap_or_default();

    let upstream_handoffs: Vec<UpstreamHandoffSlice> = upstream_ids
        .iter()
        .filter_map(|uid| {
            let step = step_map.get(uid.as_str()).copied();
            let fallback = fallback_handoffs.get(uid);
            let handoff_summary = step
                .and_then(|s| s.handoff_summary.clone())
                .or_else(|| fallback.and_then(|f| f.0.clone()));
            let diff_summary = step
                .and_then(|s| s.diff_summary.clone())
                .or_else(|| fallback.and_then(|f| f.1.clone()));
            if handoff_summary.is_none() && diff_summary.is_none() && step.is_none() {
                return None;
            }
            let edge_kind = edge_kind_map
                .get(&(task.id.as_str(), uid.as_str()))
                .copied()
                .unwrap_or(EdgeKind::HardDependency);
            Some(UpstreamHandoffSlice {
                task_id: uid.clone(),
                task_title: title_map
                    .get(uid.as_str())
                    .copied()
                    .unwrap_or(uid.as_str())
                    .to_string(),
                edge_kind,
                diff_summary,
                handoff_summary,
            })
        })
        .collect();
    let visible_ch_names = allowed_channels(compiled_plan, &task.id);
    let visible_channels_spec: Vec<_> = compiled_plan
        .channels
        .iter()
        .filter(|ch| visible_ch_names.iter().any(|n| n == &ch.name))
        .cloned()
        .collect();

    // Single build_context_packet call (active leases omitted here; only needed by MCP agents claiming leases).
    let packet = build_context_packet(
        task,
        Some(run_id),
        &docs,
        upstream_handoffs,
        Vec::new(),
        visible_channels_spec,
        None,
    );

    let ws_name_opt = state
        .store
        .get_workspace(workspace_id)
        .await
        .ok()
        .map(|w| w.name);
    let prefix_bundle = build_static_context_prefix(
        workspace_id,
        ws_name_opt.as_deref(),
        state.http_port,
        Some(workspace_root),
        &docs,
        task,
        &all_tasks,
        &all_edges,
        None,
        task.parent_task_id.as_deref(),
    );

    let (effective_system_prefix, effective_prefix_sha256, effective_ws_prefix_hash) =
        match prior_session.and_then(|s| {
            s.frozen_system_prompt
                .as_ref()
                .map(|p| (p, s.prefix_sha256.as_ref()))
        }) {
            Some((frozen, sha)) => {
                let frozen_layer0 = frozen
                    .split("\n\n## Inherited Ancestor & Parent Context")
                    .next()
                    .unwrap_or(frozen)
                    .split("\n\n## Shared Sibling Plan")
                    .next()
                    .unwrap_or(frozen);
                (
                    frozen.clone(),
                    sha.cloned().unwrap_or_else(|| short_sha256(frozen)),
                    short_sha256(frozen_layer0),
                )
            }
            None => (
                prefix_bundle.system_prefix.clone(),
                prefix_bundle.prefix_sha256.clone(),
                prefix_bundle.workspace_prefix_hash.clone(),
            ),
        };

    // Track which docs are delivered (either in fresh Layer 0 or as deltas in Layer 3).
    let mut delivered_doc_versions = prior_session
        .map(|s| s.seen_doc_versions.clone())
        .unwrap_or_default();
    if prior_session.and_then(|s| s.frozen_system_prompt.as_ref()).is_none() {
        for (doc_id, ver) in &prefix_bundle.pinned_doc_versions {
            delivered_doc_versions.insert(doc_id.clone(), *ver);
        }
    }

    // Updated or newly pinned Master Context docs when resuming a frozen system prompt.
    let updated_pinned_section = if let Some(prior) = prior_session
        && prior.frozen_system_prompt.is_some()
    {
        let updated_docs: Vec<&MasterContextDoc> = packet
            .pinned_docs
            .iter()
            .filter(|d| prior.seen_doc_versions.get(&d.id).copied() != Some(d.version))
            .collect();
        if updated_docs.is_empty() {
            String::new()
        } else {
            let rendered: Vec<String> = updated_docs
                .iter()
                .map(|d| {
                    delivered_doc_versions.insert(d.id.clone(), d.version);
                    format!("### {} ({}, v{})\n{}", d.title, d.slug, d.version, d.content)
                })
                .collect();
            format!("\n\n## Updated Master Context Docs\n{}", rendered.join("\n\n"))
        }
    } else {
        String::new()
    };

    // Scoped docs live in Layer 3 (task delta), never inside the shared system prefix.
    let build_scoped_docs_section = |filter_seen: bool, versions_out: &mut BTreeMap<String, i64>| {
        let selected: Vec<&MasterContextDoc> = packet
            .scoped_docs
            .iter()
            .filter(|d| {
                if !filter_seen {
                    return true;
                }
                prior_session
                    .is_none_or(|p| p.seen_doc_versions.get(&d.id).copied() != Some(d.version))
            })
            .collect();
        if selected.is_empty() {
            String::new()
        } else {
            let rendered: Vec<String> = selected
                .iter()
                .map(|d| {
                    versions_out.insert(d.id.clone(), d.version);
                    format!("### {} ({})\n{}", d.title, d.slug, d.content)
                })
                .collect();
            format!("\n\n## Scoped Context Docs\n{}", rendered.join("\n\n"))
        }
    };
    let scoped_docs_delta_section = build_scoped_docs_section(true, &mut delivered_doc_versions);
    let mut full_fallback_versions = doc_versions_map(&packet.pinned_docs);
    let scoped_docs_full_section = build_scoped_docs_section(false, &mut full_fallback_versions);

    // Upstream handoffs & non-overlapping completed sibling handoffs (deduplicated by task_id & fingerprint).
    let mut delivered_handoff_fingerprints = prior_session
        .map(|s| s.seen_handoff_fingerprints.clone())
        .unwrap_or_default();

    let mut upstream_lines_delta = Vec::new();
    let mut upstream_lines_full = Vec::new();
    let mut seen_upstream_ids: HashSet<String> = HashSet::new();
    for u in packet
        .upstream_handoffs
        .iter()
        .filter(|u| u.handoff_summary.is_some() || u.diff_summary.is_some())
    {
        seen_upstream_ids.insert(u.task_id.clone());
        let h_raw = u.handoff_summary.as_deref().unwrap_or("");
        let d_raw = u.diff_summary.as_deref().unwrap_or("");
        let fp = short_sha256(&format!("{h_raw}|{d_raw}"));

        let mut parts = Vec::new();
        if let Some(s) = u.handoff_summary.as_deref() {
            parts.push(format!(
                "Handoff: {}",
                truncate_text_bounded(s, MAX_HANDOFF_PROMPT_CHARS)
            ));
        }
        if let Some(d) = u.diff_summary.as_deref() {
            parts.push(format!(
                "Diff: {}",
                truncate_text_bounded(d, MAX_HANDOFF_PROMPT_CHARS)
            ));
        }
        let line = format!(
            "- Task '{}' (`{}`, {:?}): {}",
            u.task_title,
            u.task_id,
            u.edge_kind,
            parts.join(" | ")
        );
        upstream_lines_full.push(line.clone());

        let already_seen = prior_session
            .is_some_and(|p| p.seen_handoff_fingerprints.get(&u.task_id).map(String::as_str) == Some(fp.as_str()));
        if !already_seen {
            delivered_handoff_fingerprints.insert(u.task_id.clone(), fp);
            upstream_lines_delta.push(line);
        }
    }

    let mut sibling_handoff_lines_delta = Vec::new();
    let mut sibling_handoff_lines_full = Vec::new();
    if let Some(ref pid) = task.parent_task_id {
        let siblings = collect_sibling_slices(
            pid,
            Some(&task.id),
            &all_tasks,
            &step_map,
            &fallback_handoffs,
        );
        for sib in siblings {
            if seen_upstream_ids.contains(&sib.task_id) {
                continue;
            }
            if let Some(ref h_raw) = sib.handoff_summary
                && !h_raw.trim().is_empty()
            {
                let fp = short_sha256(h_raw);
                let line = format!(
                    "- Sibling '{}' (`{}`): {}",
                    sib.title,
                    sib.task_id,
                    truncate_text_bounded(h_raw, MAX_HANDOFF_PROMPT_CHARS)
                );
                sibling_handoff_lines_full.push(line.clone());
                let already_seen = prior_session.is_some_and(|p| {
                    p.seen_handoff_fingerprints
                        .get(&sib.task_id)
                        .map(String::as_str)
                        == Some(fp.as_str())
                });
                if !already_seen {
                    delivered_handoff_fingerprints.insert(sib.task_id, fp);
                    sibling_handoff_lines_delta.push(line);
                }
            }
        }
    }

    let format_handoff_sections = |up: &[String], sib: &[String]| -> String {
        let mut out = String::new();
        if !up.is_empty() {
            out.push_str(&format!("\n## Upstream Handoffs\n{}", up.join("\n")));
        }
        if !sib.is_empty() {
            out.push_str(&format!("\n\n## Completed Sibling Handoffs\n{}", sib.join("\n")));
        }
        out
    };
    let handoff_delta_section =
        format_handoff_sections(&upstream_lines_delta, &sibling_handoff_lines_delta);
    let handoff_full_section =
        format_handoff_sections(&upstream_lines_full, &sibling_handoff_lines_full);

    // Recent visible channel messages (deduplicated by message ID against prior_session).
    let mut delivered_message_ids = prior_session
        .map(|s| s.seen_message_ids.clone())
        .unwrap_or_default();
    let prior_msg_id_set: HashSet<&str> = prior_session
        .map(|s| s.seen_message_ids.iter().map(String::as_str).collect())
        .unwrap_or_default();

    let mut recent_messages_delta_lines = Vec::new();
    let mut recent_messages_full_lines = Vec::new();
    if let Ok(run_channels) = state.store.list_channels(workspace_id, Some(run_id)).await {
        for ch in run_channels
            .into_iter()
            .filter(|ch| visible_ch_names.iter().any(|n| n == &ch.name))
        {
            if let Ok(msgs) = state.store.list_discussion_messages(&ch.id, None, Some(10)).await {
                for m in msgs {
                    let line = format!(
                        "- [#{}] {}: {}",
                        ch.name,
                        m.sender_name,
                        truncate_text_bounded(&m.content, MAX_CHANNEL_MSG_CHARS)
                    );
                    if recent_messages_full_lines.len() < 15 {
                        recent_messages_full_lines.push(line.clone());
                    }
                    if !prior_msg_id_set.contains(m.id.as_str())
                        && recent_messages_delta_lines.len() < 15
                    {
                        recent_messages_delta_lines.push(line);
                        if !delivered_message_ids.iter().any(|id| id == &m.id) {
                            delivered_message_ids.push(m.id);
                        }
                    }
                }
            }
            if recent_messages_full_lines.len() >= 15 && recent_messages_delta_lines.len() >= 15 {
                break;
            }
        }
    }
    let recent_messages_delta_section = if recent_messages_delta_lines.is_empty() {
        String::new()
    } else {
        format!(
            "\n\n## Recent Visible Channel Messages\n{}",
            recent_messages_delta_lines.join("\n")
        )
    };
    let recent_messages_full_section = if recent_messages_full_lines.is_empty() {
        String::new()
    } else {
        format!(
            "\n\n## Recent Visible Channel Messages\n{}",
            recent_messages_full_lines.join("\n")
        )
    };

    let visible_peers = allowed_peers(compiled_plan, &task.id);
    let visible_channels = allowed_channels(compiled_plan, &task.id);
    let confirm_note = if compiled_plan
        .human_confirm_task_ids
        .iter()
        .any(|id| id == &task.id)
    {
        "\n   - **Human Acceptance Gate**: This is a leaf / reviewed case. Submitting handoff places it in `in_review` until the Human Director confirms completion before parent waves unlock."
    } else {
        ""
    };

    let mut supplement_lines = Vec::new();
    if let Some(arr) = task
        .metadata
        .get("human_supplements")
        .and_then(Value::as_array)
    {
        for (idx, item) in arr.iter().enumerate() {
            if let Some(note) = item
                .get("note")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let by = item
                    .get("decided_by")
                    .and_then(Value::as_str)
                    .unwrap_or("human_director");
                supplement_lines.push(format!("{}. [{}] {}", idx + 1, by, note));
            }
        }
    }
    if supplement_lines.is_empty()
        && let Some(latest) = task
            .metadata
            .get("latest_human_supplement")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        supplement_lines.push(format!("1. [human_director] {latest}"));
    }
    let total_supplement_count = supplement_lines.len();

    let build_revision_section = |lines: &[String], include_prior_handoff: bool| -> String {
        if lines.is_empty() {
            return String::new();
        }
        let prior_handoff = if include_prior_handoff {
            step_map
                .get(task.id.as_str())
                .and_then(|s| s.handoff_summary.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|h| format!("Previous Handoff Summary: {h}\n"))
                .unwrap_or_default()
        } else {
            String::new()
        };
        format!(
            "\n\n## Human Director Revision Feedback (Must Address)\n{prior_handoff}Feedback History:\n{}\nIMPORTANT: Continue from the current working directory state, address every item in the Human Director's feedback above, verify your changes, and submit an updated handoff via `task_submit_handoff`.",
            lines.join("\n")
        )
    };
    let full_revision_section = build_revision_section(&supplement_lines, true);

    let parent_rollup_section = if is_parent_rollup {
        let child_id_set: std::collections::HashSet<&str> =
            child_tasks.iter().map(|c| c.id.as_str()).collect();
        let child_lines: Vec<String> = child_tasks
            .iter()
            .map(|c| {
                let step = step_map.get(c.id.as_str()).copied();
                let fallback = fallback_handoffs.get(&c.id);
                let handoff = step
                    .and_then(|s| s.handoff_summary.as_deref())
                    .or_else(|| fallback.and_then(|f| f.0.as_deref()))
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let diff = step
                    .and_then(|s| s.diff_summary.as_deref())
                    .or_else(|| fallback.and_then(|f| f.1.as_deref()))
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let scope = if c.write_scope.is_empty() {
                    "unrestricted".to_string()
                } else {
                    c.write_scope.join(", ")
                };
                let mut details = vec![format!("status: {:?}", c.status), format!("scope: {scope}")];
                if let Some(h) = handoff {
                    details.push(format!("handoff: {h}"));
                }
                if let Some(d) = diff {
                    details.push(format!("diff: {d}"));
                }
                format!("- `{}` **{}** ({})", c.id, c.title, details.join(" | "))
            })
            .collect();

        let run_conflicts = state
            .store
            .list_worktree_merge_conflicts(workspace_id, Some(run_id))
            .await
            .unwrap_or_default();
        let conflict_lines: Vec<String> = run_conflicts
            .iter()
            .filter(|c| {
                child_id_set.contains(c.incoming_task_id.as_str())
                    || c.counterparty_task_id
                        .as_deref()
                        .is_some_and(|cid| child_id_set.contains(cid))
            })
            .map(|c| {
                let mut parts = vec![
                    format!("status: {:?}", c.status),
                    format!("incoming: `{}`", c.incoming_task_id),
                ];
                if let Some(ref cp) = c.counterparty_task_id {
                    parts.push(format!("counterparty: `{cp}`"));
                }
                if !c.conflicted_files.is_empty() {
                    parts.push(format!("files: [{}]", c.conflicted_files.join(", ")));
                }
                if let Some(ref sha) = c.resolved_merge_sha {
                    parts.push(format!("merge_sha: `{sha}`"));
                }
                if let Some(ref summary) = c.resolution_summary {
                    parts.push(format!("resolution: {summary}"));
                }
                if let Some(ref err) = c.last_error {
                    parts.push(format!("last_error: {err}"));
                }
                format!("- Conflict `{}` ({})", c.id, parts.join(" | "))
            })
            .collect();

        let conflicts_block = if conflict_lines.is_empty() {
            String::new()
        } else {
            format!(
                "\n### Child Worktree Merge Conflicts\n{}",
                conflict_lines.join("\n")
            )
        };
        format!(
            "\n\n## Parent Roll-Up & Conflict Integration Context\nAll child subtasks below have completed and been merged into the base branch for this roll-up pass:\n{}{conflicts_block}",
            child_lines.join("\n")
        )
    } else {
        String::new()
    };

    let instructions_section = if is_parent_rollup {
        format!(
            "## Instructions\n\
             1. This is a **Parent Roll-Up & Conflict Integration** step. Verify that all child changes integrate cleanly and directly resolve any remaining cross-child merge, conflict, compile, or test issues inside `{workdir}` in a single autonomous pass (respecting your Write Scope).\n\
             2. **DO NOT pause to ask the user questions, request confirmation, or wait for follow-up in chat.** Complete verification and any needed conflict fixes autonomously in this turn.\n\
             3. **ALWAYS call `task_submit_handoff(workspace_id=\"{workspace_id}\", run_id=\"{run_id}\", task_id=\"{task_id}\", agent_id=\"{agent_id}\", handoff_summary=...)`** before finishing — even when all child changes already integrated cleanly and zero additional code edits are required.{confirm_note}\n\
             4. Summarize integration verification, any conflict fixes applied, and test results in your final response.",
            workdir = working_dir.display(),
            task_id = task.id,
            confirm_note = confirm_note,
        )
    } else {
        format!(
            "## Instructions\n\
             1. Complete this task within `{workdir}` respecting your Write Scope.\n\
             2. If the `lokiro` MCP tools are available in this session, you may use `peer_discover`, `discussion_read`/`discussion_post`, `context_propose_patch`, and call `task_submit_handoff(workspace_id=\"{workspace_id}\", run_id=\"{run_id}\", task_id=\"{task_id}\", agent_id=\"{agent_id}\", handoff_summary=...)` when finished.{confirm_note}\n\
             3. Summarize concrete changes and test results in your final response.",
            workdir = working_dir.display(),
            task_id = task.id,
            confirm_note = confirm_note,
        )
    };

    let is_compact_revision = prior_session
        .is_some_and(|s| s.seen_task_ids.iter().any(|id| id == &task.id))
        && !supplement_lines.is_empty();

    let full_delta_prompt = format!(
        "You are executing Lokiro workflow task `{task_id}` (Run `{run_id}`, Agent `{agent_id}`, Workspace `{workspace_id}`).\n\
         Working directory: `{workdir}`\n\
         Lokiro MCP Server URL: `http://127.0.0.1:{port}/mcp`\n\n\
         ## Task\n\
         Title: {title}\n\
         Description: {desc}\n\
         Write Scope: {write_scope}\n\
         Visible Peers: {peers}\n\
         Visible Channels: {chans}{scoped_docs_section}\n\
         {upstream_section}{parent_rollup_section}{recent_messages_section}{revision_section}\n\n\
         {instructions_section}",
        task_id = task.id,
        workdir = working_dir.display(),
        port = state.http_port,
        title = task.title,
        desc = task.description,
        write_scope = if task.write_scope.is_empty() {
            "unrestricted".to_string()
        } else {
            task.write_scope.join(", ")
        },
        peers = if visible_peers.is_empty() {
            "none".to_string()
        } else {
            visible_peers.join(", ")
        },
        chans = if visible_channels.is_empty() {
            "none".to_string()
        } else {
            visible_channels.join(", ")
        },
        scoped_docs_section = scoped_docs_full_section,
        upstream_section = handoff_full_section,
        parent_rollup_section = parent_rollup_section,
        recent_messages_section = recent_messages_full_section,
        revision_section = full_revision_section,
        instructions_section = instructions_section,
    );

    let delta_prompt = if is_compact_revision {
        let seen_count = prior_session.map_or(0, |s| s.seen_supplement_count);
        let new_supplements: &[String] = if seen_count < supplement_lines.len() {
            &supplement_lines[seen_count..]
        } else {
            &supplement_lines[supplement_lines.len() - 1..]
        };
        let compact_revision_section = build_revision_section(new_supplements, false);
        format!(
            "Continue Lokiro workflow task `{task_id}` (Run `{run_id}`, Agent `{agent_id}`, Workspace `{workspace_id}`).\n\
             Working directory: `{workdir}`\
             {updated_pinned_section}{scoped_docs_delta_section}{handoff_delta_section}{recent_messages_delta_section}{compact_revision_section}\n\n\
             ## Instructions\n\
             1. Update your changes inside `{workdir}` addressing the feedback above and verify them.\n\
             2. Call `task_submit_handoff(workspace_id=\"{workspace_id}\", run_id=\"{run_id}\", task_id=\"{task_id}\", agent_id=\"{agent_id}\", handoff_summary=...)` when finished.{confirm_note}",
            task_id = task.id,
            workdir = working_dir.display(),
            confirm_note = confirm_note,
        )
    } else if prior_session.is_some() {
        format!(
            "You are executing Lokiro workflow task `{task_id}` (Run `{run_id}`, Agent `{agent_id}`, Workspace `{workspace_id}`).\n\
             Working directory: `{workdir}`\n\
             Lokiro MCP Server URL: `http://127.0.0.1:{port}/mcp`\n\n\
             ## Task\n\
             Title: {title}\n\
             Description: {desc}\n\
             Write Scope: {write_scope}\n\
             Visible Peers: {peers}\n\
             Visible Channels: {chans}{updated_pinned_section}{scoped_docs_delta_section}\n\
             {handoff_delta_section}{parent_rollup_section}{recent_messages_delta_section}{full_revision_section}\n\n\
             {instructions_section}",
            task_id = task.id,
            workdir = working_dir.display(),
            port = state.http_port,
            title = task.title,
            desc = task.description,
            write_scope = if task.write_scope.is_empty() {
                "unrestricted".to_string()
            } else {
                task.write_scope.join(", ")
            },
            peers = if visible_peers.is_empty() {
                "none".to_string()
            } else {
                visible_peers.join(", ")
            },
            chans = if visible_channels.is_empty() {
                "none".to_string()
            } else {
                visible_channels.join(", ")
            },
        )
    } else {
        full_delta_prompt.clone()
    };

    let full_prompt = format!("{effective_system_prefix}\n\n{delta_prompt}");
    let fallback_full_prompt = format!("{}\n\n{}", prefix_bundle.system_prefix, full_delta_prompt);

    LiveTaskPromptBundle {
        effective_system_prefix,
        prefix_sha256: effective_prefix_sha256,
        workspace_prefix_hash: effective_ws_prefix_hash,
        full_prompt,
        delta_prompt,
        fallback_full_prompt,
        delivered_doc_versions,
        delivered_message_ids,
        delivered_handoff_fingerprints,
        total_supplement_count,
    }
}

#[allow(clippy::too_many_arguments)]
async fn build_shared_group_prompt(
    state: &AppState,
    workspace_id: &str,
    workspace_root: &Path,
    run_id: &str,
    parent_task_id: &str,
    parent_title: &str,
    compiled_plan: &CompiledPlan,
    entries: &[(&TaskNode, &str, &Path)],
) -> (String, String, String) {
    let docs = state
        .store
        .list_context_docs(workspace_id)
        .await
        .unwrap_or_default();
    let steps = state
        .store
        .list_run_steps(run_id)
        .await
        .unwrap_or_default();
    let all_tasks = state
        .store
        .list_tasks(workspace_id, None)
        .await
        .unwrap_or_default();
    let all_edges = state
        .store
        .list_edges(workspace_id)
        .await
        .unwrap_or_default();

    let title_map: HashMap<&str, &str> = all_tasks
        .iter()
        .map(|t| (t.id.as_str(), t.title.as_str()))
        .collect();
    let edge_kind_map: HashMap<(&str, &str), EdgeKind> = all_edges
        .iter()
        .map(|e| ((e.from_task_id.as_str(), e.to_task_id.as_str()), e.kind))
        .collect();
    let step_map: HashMap<&str, &lokiro_core::RunStep> =
        steps.iter().map(|s| (s.task_id.as_str(), s)).collect();

    let mut upstream_ref_counts: HashMap<String, usize> = HashMap::new();
    let mut all_lookup_ids = Vec::new();
    for (task, _, _) in entries {
        if let Some(entry) = compiled_plan.context_plan.iter().find(|e| e.task_id == task.id) {
            for uid in &entry.upstream_handoff_task_ids {
                *upstream_ref_counts.entry(uid.clone()).or_insert(0) += 1;
                if !all_lookup_ids.contains(uid) {
                    all_lookup_ids.push(uid.clone());
                }
            }
        }
    }
    for t in &all_tasks {
        if t.parent_task_id.as_deref() == Some(parent_task_id) && !all_lookup_ids.contains(&t.id) {
            all_lookup_ids.push(t.id.clone());
        }
    }
    let fallback_handoffs = state
        .store
        .latest_task_handoffs(workspace_id, &all_lookup_ids)
        .await
        .unwrap_or_default();

    let anchor = all_tasks
        .iter()
        .find(|t| t.id == parent_task_id)
        .unwrap_or(entries[0].0);
    let ws_name_opt = state
        .store
        .get_workspace(workspace_id)
        .await
        .ok()
        .map(|w| w.name);
    let prefix_bundle = build_static_context_prefix(
        workspace_id,
        ws_name_opt.as_deref(),
        state.http_port,
        Some(workspace_root),
        &docs,
        anchor,
        &all_tasks,
        &all_edges,
        None,
        Some(parent_task_id),
    );
    let system_prefix = prefix_bundle.system_prefix;

    // Collect deduplicated union of non-pinned scoped docs across anchor and sibling entries.
    let mut scoped_docs_by_id: BTreeMap<String, MasterContextDoc> = BTreeMap::new();
    let anchor_pkt = build_context_packet(anchor, Some(run_id), &docs, Vec::new(), Vec::new(), Vec::new(), None);
    for d in anchor_pkt.scoped_docs {
        scoped_docs_by_id.entry(d.id.clone()).or_insert(d);
    }
    for (task, _, _) in entries {
        let pkt = build_context_packet(task, Some(run_id), &docs, Vec::new(), Vec::new(), Vec::new(), None);
        for d in pkt.scoped_docs {
            scoped_docs_by_id.entry(d.id.clone()).or_insert(d);
        }
    }
    let mut scoped_docs_list: Vec<MasterContextDoc> = scoped_docs_by_id.into_values().collect();
    scoped_docs_list.sort_by(|a, b| a.slug.cmp(&b.slug).then_with(|| a.id.cmp(&b.id)));
    let scoped_docs_section = if scoped_docs_list.is_empty() {
        String::new()
    } else {
        let rendered: Vec<String> = scoped_docs_list
            .iter()
            .map(|d| format!("### {} ({})\n{}", d.title, d.slug, d.content))
            .collect();
        format!("## Scoped Context Docs\n{}\n\n", rendered.join("\n\n"))
    };

    // Lift upstream handoffs referenced by >= 2 siblings once into `## Shared Upstream Handoffs`.
    let format_upstream_line = |uid: &str, edge_kind: EdgeKind| -> Option<String> {
        let step = step_map.get(uid).copied();
        let fallback = fallback_handoffs.get(uid);
        let handoff_summary = step
            .and_then(|s| s.handoff_summary.clone())
            .or_else(|| fallback.and_then(|f| f.0.clone()));
        let diff_summary = step
            .and_then(|s| s.diff_summary.clone())
            .or_else(|| fallback.and_then(|f| f.1.clone()));
        if handoff_summary.is_none() && diff_summary.is_none() {
            return None;
        }
        let mut parts = Vec::new();
        if let Some(s) = handoff_summary {
            parts.push(format!(
                "Handoff: {}",
                truncate_text_bounded(&s, MAX_HANDOFF_PROMPT_CHARS)
            ));
        }
        if let Some(d) = diff_summary {
            parts.push(format!(
                "Diff: {}",
                truncate_text_bounded(&d, MAX_HANDOFF_PROMPT_CHARS)
            ));
        }
        let title = title_map.get(uid).copied().unwrap_or(uid);
        Some(format!(
            "- Task '{title}' (`{uid}`, {edge_kind:?}): {}",
            parts.join(" | ")
        ))
    };

    let mut shared_upstream_ids: Vec<String> = upstream_ref_counts
        .iter()
        .filter_map(|(uid, count)| (*count >= 2).then(|| uid.clone()))
        .collect();
    shared_upstream_ids.sort();
    let shared_upstream_set: HashSet<String> = shared_upstream_ids.iter().cloned().collect();
    let shared_upstream_lines: Vec<String> = shared_upstream_ids
        .iter()
        .filter_map(|uid| format_upstream_line(uid, EdgeKind::HardDependency))
        .collect();
    let shared_upstream_section = if shared_upstream_lines.is_empty() {
        String::new()
    } else {
        format!(
            "## Shared Upstream Handoffs\n{}\n\n",
            shared_upstream_lines.join("\n")
        )
    };

    let mut visible_ch_union: BTreeSet<String> = BTreeSet::new();
    for (task, _, _) in entries {
        for ch in allowed_channels(compiled_plan, &task.id) {
            visible_ch_union.insert(ch);
        }
    }
    let mut recent_messages_lines = Vec::new();
    if let Ok(run_channels) = state.store.list_channels(workspace_id, Some(run_id)).await {
        for ch in run_channels
            .into_iter()
            .filter(|ch| visible_ch_union.contains(&ch.name))
        {
            if let Ok(msgs) = state.store.list_discussion_messages(&ch.id, None, Some(10)).await {
                for m in msgs {
                    recent_messages_lines.push(format!(
                        "- [#{}] {}: {}",
                        ch.name,
                        m.sender_name,
                        truncate_text_bounded(&m.content, MAX_CHANNEL_MSG_CHARS)
                    ));
                    if recent_messages_lines.len() >= 15 {
                        break;
                    }
                }
            }
            if recent_messages_lines.len() >= 15 {
                break;
            }
        }
    }
    let recent_messages_section = if recent_messages_lines.is_empty() {
        String::new()
    } else {
        format!(
            "## Recent Visible Channel Messages\n{}\n\n",
            recent_messages_lines.join("\n")
        )
    };

    let mut subtask_blocks = Vec::with_capacity(entries.len());
    for (idx, (task, agent_id, working_dir)) in entries.iter().enumerate() {
        let visible_peers = allowed_peers(compiled_plan, &task.id);
        let visible_channels = allowed_channels(compiled_plan, &task.id);
        let upstream_ids: Vec<String> = compiled_plan
            .context_plan
            .iter()
            .find(|e| e.task_id == task.id)
            .map(|e| e.upstream_handoff_task_ids.clone())
            .unwrap_or_default();
        let upstream_lines: Vec<String> = upstream_ids
            .iter()
            .filter(|uid| !shared_upstream_set.contains(*uid))
            .filter_map(|uid| {
                let kind = edge_kind_map
                    .get(&(task.id.as_str(), uid.as_str()))
                    .copied()
                    .unwrap_or(EdgeKind::HardDependency);
                format_upstream_line(uid, kind)
            })
            .collect();

        let confirm_note = if compiled_plan
            .human_confirm_task_ids
            .iter()
            .any(|id| id == &task.id)
        {
            " (Human Acceptance Gate: handoff places it in `in_review`)"
        } else {
            ""
        };
        let upstream_block = if upstream_lines.is_empty() {
            String::new()
        } else {
            format!("\nUpstream Handoffs:\n{}", upstream_lines.join("\n"))
        };

        let mut supplement_lines = Vec::new();
        if let Some(arr) = task
            .metadata
            .get("human_supplements")
            .and_then(Value::as_array)
        {
            for (s_idx, item) in arr.iter().enumerate() {
                if let Some(note) = item
                    .get("note")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let by = item
                        .get("decided_by")
                        .and_then(Value::as_str)
                        .unwrap_or("human_director");
                    supplement_lines.push(format!("{}. [{}] {}", s_idx + 1, by, note));
                }
            }
        }
        if supplement_lines.is_empty()
            && let Some(latest) = task
                .metadata
                .get("latest_human_supplement")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            supplement_lines.push(format!("1. [human_director] {latest}"));
        }
        let revision_block = if supplement_lines.is_empty() {
            String::new()
        } else {
            format!(
                "\nHuman Director Revision Feedback (Must Address):\n{}",
                supplement_lines.join("\n")
            )
        };

        subtask_blocks.push(format!(
            "### Sibling Subtask {num}: `{task_id}`\n\
             Task `{task_id}` (Run `{run_id}`, Agent `{agent_id}`, Workspace `{workspace_id}`)\n\
             Working directory: `{workdir}`\n\
             Title: {title}\n\
             Description: {desc}\n\
             Write Scope: {write_scope}\n\
             Visible Peers: {peers}\n\
             Visible Channels: {chans}{confirm_note}{upstream_block}{revision_block}\n\
             Required Handoff Call: `task_submit_handoff(workspace_id=\"{workspace_id}\", run_id=\"{run_id}\", task_id=\"{task_id}\", agent_id=\"{agent_id}\", handoff_summary=...)`",
            num = idx + 1,
            task_id = task.id,
            workdir = working_dir.display(),
            title = task.title,
            desc = task.description,
            write_scope = if task.write_scope.is_empty() {
                "unrestricted".to_string()
            } else {
                task.write_scope.join(", ")
            },
            peers = if visible_peers.is_empty() {
                "none".to_string()
            } else {
                visible_peers.join(", ")
            },
            chans = if visible_channels.is_empty() {
                "none".to_string()
            } else {
                visible_channels.join(", ")
            },
        ));
    }

    let dynamic_body = format!(
        "{scoped_docs_section}{shared_upstream_section}{recent_messages_section}\
         ## Shared Sibling Execution Batch (Parent `{parent_task_id}`: {parent_title})\n\
         You are executing {count} sibling subtasks of parent `{parent_task_id}` inside ONE shared conversation context to maximize cache sharing and cross-subtask consistency.\n\n\
         {subtasks}\n\n\
         ## Shared Batch Instructions\n\
         1. Execute EACH sibling subtask above within its own `Working directory` and declared `Write Scope`.\n\
         2. Call `task_submit_handoff` separately for EACH `task_id` using its matching `agent_id` once its changes are verified.\n\
         3. Summarize concrete changes and test results for every sibling subtask in your final response.",
        count = entries.len(),
        subtasks = subtask_blocks.join("\n\n"),
    );

    (
        system_prefix,
        dynamic_body,
        prefix_bundle.workspace_prefix_hash,
    )
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct DecomposeTaskOutcome {
    pub parent_task_id: String,
    pub created_tasks: Vec<TaskNode>,
    pub created_edges: Vec<TaskEdge>,
    pub remaining_child_slots: usize,
    pub summary: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct BatchDecomposeItemOutcome {
    pub task_id: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<DecomposeTaskOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct BatchDecomposeOutcome {
    pub workspace_id: String,
    pub total_requested: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub results: Vec<BatchDecomposeItemOutcome>,
}

#[derive(Debug, serde::Deserialize)]
struct PlannedSubtaskSpec {
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    write_scope: Vec<String>,
    #[serde(default)]
    read_scope: Vec<String>,
    #[serde(default)]
    isolation_mode: Option<IsolationMode>,
    #[serde(default)]
    priority: Option<i32>,
}

#[derive(Debug, serde::Deserialize)]
struct PlannedSubtasksEnvelope {
    subtasks: Vec<PlannedSubtaskSpec>,
}

fn parse_planned_subtasks(raw: &str) -> Vec<PlannedSubtaskSpec> {
    let trimmed = raw.trim();
    if let Ok(env) = serde_json::from_str::<PlannedSubtasksEnvelope>(trimmed) {
        return env.subtasks;
    }
    if let Ok(arr) = serde_json::from_str::<Vec<PlannedSubtaskSpec>>(trimmed) {
        return arr;
    }
    if let Some(start) = trimmed.find('{')
        && let Some(end) = trimmed.rfind('}')
        && end > start
        && let Ok(env) = serde_json::from_str::<PlannedSubtasksEnvelope>(&trimmed[start..=end])
    {
        return env.subtasks;
    }
    if let Some(start) = trimmed.find('[')
        && let Some(end) = trimmed.rfind(']')
        && end > start
        && let Ok(arr) = serde_json::from_str::<Vec<PlannedSubtaskSpec>>(&trimmed[start..=end])
    {
        return arr;
    }
    Vec::new()
}

/// Performs Stage 1 Top-Down understanding & decomposition in parallel across all Human-created
/// nodes reachable from `entry_task_ids`, replanning incrementally and pipelining ready subtask
/// execution as soon as each branch finishes decomposing.
pub async fn run_top_down_decompose_phase(
    state: &AppState,
    run_id: &str,
    use_mock: bool,
) -> LokiroResult<usize> {
    let run = state.store.get_run(run_id).await?;
    let ws_id = run.workspace_id.clone();
    let run_override = run_model_override(&state.store, run_id).await;
    let mode = if use_mock {
        RunDispatchMode::Mock
    } else {
        RunDispatchMode::Live
    };
    let _ = ensure_run_runtime_state(&state.store, run_id, &ws_id, mode).await;
    let _ = state.store.set_run_decomposing(run_id, true).await;

    let res =
        run_top_down_decompose_phase_inner(state, &run, &ws_id, use_mock, run_override).await;

    let _ = state.store.set_run_decomposing(run_id, false).await;

    if let Err(ref err) = res {
        let _ = state
            .store
            .append_audit_event(
                &ws_id,
                Some(run_id),
                None,
                None,
                "run.decomposing_completed",
                "system",
                json!({ "created_subtasks": 0, "error": err.to_string() }),
            )
            .await;
    }

    res
}

async fn run_top_down_decompose_phase_inner(
    state: &AppState,
    run: &lokiro_core::WorkflowRun,
    ws_id: &str,
    use_mock: bool,
    run_override: Option<OrchestratorModelOverride>,
) -> LokiroResult<usize> {
    let run_id = run.id.as_str();
    let _ = state
        .store
        .append_audit_event(
            ws_id,
            Some(run_id),
            None,
            None,
            "run.decomposing_started",
            "system",
            json!({
                "entry_task_ids": run.compiled_plan.entry_task_ids,
                "mode": if use_mock { "mock" } else { "live" },
                "parallel": true,
            }),
        )
        .await;

    let all_tasks = state.store.list_tasks(ws_id, None).await?;
    let all_edges = state.store.list_edges(ws_id).await?;
    let task_by_id: HashMap<&str, &TaskNode> =
        all_tasks.iter().map(|t| (t.id.as_str(), t)).collect();

    struct DecomposeTarget {
        task_id: String,
        requested: Option<usize>,
        hint: Option<String>,
    }

    let mut queue: VecDeque<String> = run.compiled_plan.entry_task_ids.iter().cloned().collect();
    let mut visited: HashSet<String> = HashSet::new();
    let mut parent_hints: HashMap<String, String> = HashMap::new();
    let mut targets: Vec<DecomposeTarget> = Vec::new();

    while let Some(node_id) = queue.pop_front() {
        if !visited.insert(node_id.clone()) {
            continue;
        }
        let Some(&node) = task_by_id.get(node_id.as_str()) else {
            continue;
        };
        if node.status == TaskStatus::Cancelled || node.created_by_type != TaskAuthorType::Human {
            continue;
        }

        let mut child_ids: Vec<String> = all_tasks
            .iter()
            .filter(|t| {
                t.parent_task_id.as_deref() == Some(node.id.as_str())
                    && t.status != TaskStatus::Cancelled
            })
            .map(|t| t.id.clone())
            .collect();
        for edge in &all_edges {
            if edge.from_task_id == node.id
                && task_by_id
                    .get(edge.to_task_id.as_str())
                    .is_some_and(|t| t.status != TaskStatus::Cancelled)
                && !child_ids.contains(&edge.to_task_id)
            {
                child_ids.push(edge.to_task_id.clone());
            }
        }

        let has_agent_child = child_ids.iter().any(|cid| {
            task_by_id
                .get(cid.as_str())
                .is_some_and(|c| c.created_by_type == TaskAuthorType::Agent)
        });
        let parent_ctx = parent_hints.get(&node.id).cloned();

        for cid in &child_ids {
            if let Some(child) = task_by_id.get(cid.as_str())
                && child.created_by_type == TaskAuthorType::Human
            {
                let combined_hint = match &parent_ctx {
                    Some(p) => format!("{p} -> Human task '{}' ({})", node.title, node.description),
                    None => format!("Top goal '{}' ({})", node.title, node.description),
                };
                parent_hints
                    .entry(child.id.clone())
                    .or_insert(combined_hint);
                queue.push_back(child.id.clone());
            }
        }

        if child_ids.len() >= MAX_CHILDREN_PER_PARENT
            || has_agent_child
            || node.status == TaskStatus::Done
        {
            continue;
        }

        if child_ids.is_empty() {
            targets.push(DecomposeTarget {
                task_id: node.id.clone(),
                requested: if use_mock { Some(2) } else { None },
                hint: parent_ctx,
            });
        } else if !use_mock {
            let existing_list: Vec<String> = child_ids
                .iter()
                .filter_map(|cid| task_by_id.get(cid.as_str()).map(|t| format!("- {}", t.title)))
                .collect();
            let supplement_hint = format!(
                "{}Existing human child tasks:\n{}\nOnly add new child cases (<= {} total) if a critical sub-problem is missing; otherwise return {{\"subtasks\": []}} and summarize how the parent goal breaks down.",
                parent_ctx
                    .as_ref()
                    .map(|p| format!("Parent understanding: {p}\n"))
                    .unwrap_or_default(),
                existing_list.join("\n"),
                MAX_CHILDREN_PER_PARENT,
            );
            targets.push(DecomposeTarget {
                task_id: node.id.clone(),
                requested: None,
                hint: Some(supplement_hint),
            });
        }
    }

    if targets.is_empty() {
        let _ = state
            .store
            .append_audit_event(
                ws_id,
                Some(run_id),
                None,
                None,
                "run.decomposing_completed",
                "system",
                json!({ "created_subtasks": 0 }),
            )
            .await;
        return Ok(0);
    }

    let mut still_decomposing: HashSet<String> =
        targets.iter().map(|t| t.task_id.clone()).collect();

    // Pre-create durable Pending RuntimeJobs for every decomposition target before spawning workers
    // so crash recovery sees all in-flight targets even if the process terminates before spawn.
    let mut queued_targets: Vec<(DecomposeTarget, String)> = Vec::with_capacity(targets.len());
    for target in targets {
        let job = state
            .store
            .create_runtime_job(RuntimeJob {
                id: String::new(),
                workspace_id: ws_id.to_string(),
                run_id: Some(run_id.to_string()),
                task_id: target.task_id.clone(),
                job_kind: RuntimeJobKind::Decompose,
                status: RuntimeJobStatus::Pending,
                provider: run_override.as_ref().and_then(|o| o.provider),
                transport: None,
                agent_id: None,
                conversation_id: None,
                model: run_override.as_ref().and_then(|o| o.model.clone()),
                effort: run_override.as_ref().and_then(|o| o.effort),
                attempt_count: 1,
                last_error: None,
                payload_json: json!({
                    "requested_count": target.requested,
                    "hint": target.hint,
                    "use_mock": use_mock,
                }),
                started_at: Utc::now(),
                updated_at: Utc::now(),
                finished_at: None,
            })
            .await?;
        queued_targets.push((target, job.id));
    }

    // Immediately block decomposing nodes (and their ancestors) while dispatching any already-ready leaves at t=0.
    let _ = state
        .store
        .replan_run_preserving_progress(run_id, run.compiled_plan.clone(), &still_decomposing)
        .await;
    if use_mock {
        let _ = dispatch_mock_wave(state, run_id).await;
    } else {
        let _ = dispatch_live_wave(state, run_id).await;
    }

    let sem = Arc::new(Semaphore::new(MAX_PARALLEL_DECOMPOSES));
    let mut join_set: JoinSet<(String, LokiroResult<DecomposeTaskOutcome>)> = JoinSet::new();

    for (target, job_id) in queued_targets {
        let sem_c = Arc::clone(&sem);
        let state_c = state.clone();
        let ws_id_c = ws_id.to_string();
        let run_id_c = run_id.to_string();
        let override_c = run_override.clone();

        join_set.spawn(async move {
            let _permit = sem_c.acquire_owned().await;
            let res = decompose_task_top_down_in_run(
                &state_c,
                &ws_id_c,
                Some(&run_id_c),
                &target.task_id,
                target.requested,
                target.hint.as_deref(),
                use_mock,
                override_c.as_ref(),
                Some(job_id),
            )
            .await;
            (target.task_id, res)
        });
    }

    let mut total_created = 0usize;
    while let Some(join_res) = join_set.join_next().await {
        match join_res {
            Ok((tid, dec_res)) => {
                still_decomposing.remove(&tid);
                match dec_res {
                    Ok(outcome) => {
                        total_created += outcome.created_tasks.len();
                    }
                    Err(err) => {
                        tracing::warn!(
                            run_id = %run_id,
                            task_id = %tid,
                            error = %err,
                            "parallel top-down decompose skipped"
                        );
                    }
                }

                // Stop replanning/dispatching if the run was cancelled or terminated mid-decompose.
                if let Ok(latest_run) = state.store.get_run(run_id).await
                    && !matches!(
                        latest_run.status,
                        lokiro_core::RunStatus::Running | lokiro_core::RunStatus::WaitingApproval
                    )
                {
                    join_set.abort_all();
                    break;
                }

                // Incrementally recompile and dispatch newly ready subtasks without waiting for slower branches.
                let tasks = state.store.list_tasks(ws_id, None).await?;
                let edges = state.store.list_edges(ws_id).await?;
                let docs = state.store.list_context_docs(ws_id).await?;
                let new_plan = compile_workflow_with_docs(
                    &tasks,
                    &edges,
                    &docs,
                    &run.compiled_plan.entry_task_ids,
                    &CompileOptions {
                        entry_task_ids: run.compiled_plan.entry_task_ids.clone(),
                        max_parallel_per_wave: None,
                        include_pinned_context: true,
                    },
                )?;
                let _ = state
                    .store
                    .replan_run_preserving_progress(run_id, new_plan, &still_decomposing)
                    .await;
                if use_mock {
                    let _ = dispatch_mock_wave(state, run_id).await;
                } else {
                    let _ = dispatch_live_wave(state, run_id).await;
                }
            }
            Err(join_err) => {
                tracing::warn!(run_id = %run_id, error = %join_err, "decompose task join error");
            }
        }
    }

    let _ = state.store.set_run_decomposing(run_id, false).await;

    let _ = state.store.advance_run_waves(run_id).await;
    let _ = state
        .store
        .append_audit_event(
            ws_id,
            Some(run_id),
            None,
            None,
            "run.decomposing_completed",
            "system",
            json!({ "created_subtasks": total_created }),
        )
        .await;

    if use_mock {
        let _ = dispatch_mock_wave(state, run_id).await;
    } else {
        let _ = dispatch_live_wave(state, run_id).await;
    }

    Ok(total_created)
}

/// Performs Top-Down planning & decomposition on a human-defined task node, creating up to
/// [`MAX_CHILDREN_PER_PARENT`] (3) agent-authored child cases one layer below the parent.
pub async fn decompose_task_top_down(
    state: &AppState,
    workspace_id: &str,
    parent_task_id: &str,
    requested_count: Option<usize>,
    hint: Option<&str>,
    use_mock: bool,
    override_cfg: Option<&OrchestratorModelOverride>,
) -> LokiroResult<DecomposeTaskOutcome> {
    decompose_task_top_down_in_run(
        state,
        workspace_id,
        None,
        parent_task_id,
        requested_count,
        hint,
        use_mock,
        override_cfg,
        None,
    )
    .await
}

/// Decomposes multiple human-created tasks concurrently (up to `MAX_PARALLEL_DECOMPOSES`).
#[allow(clippy::too_many_arguments)]
pub async fn decompose_tasks_batch(
    state: &AppState,
    workspace_id: &str,
    task_ids: &[String],
    max_subtasks: Option<usize>,
    hint: Option<&str>,
    use_mock: bool,
    override_cfg: Option<&OrchestratorModelOverride>,
    max_parallel: Option<usize>,
) -> LokiroResult<BatchDecomposeOutcome> {
    let _ = state.store.get_workspace(workspace_id).await?;
    let mut unique_ids = Vec::new();
    let mut seen = HashSet::new();
    for tid in task_ids {
        let clean = tid.trim();
        if !clean.is_empty() && seen.insert(clean.to_string()) {
            unique_ids.push(clean.to_string());
        }
    }

    let total_requested = unique_ids.len();
    let concurrency = max_parallel
        .unwrap_or(MAX_PARALLEL_DECOMPOSES)
        .clamp(1, MAX_PARALLEL_DECOMPOSES);
    let sem = Arc::new(Semaphore::new(concurrency));
    let mut join_set: JoinSet<(usize, String, LokiroResult<DecomposeTaskOutcome>)> = JoinSet::new();

    for (idx, tid) in unique_ids.into_iter().enumerate() {
        let sem_c = Arc::clone(&sem);
        let state_c = state.clone();
        let ws_c = workspace_id.to_string();
        let hint_c = hint.map(ToString::to_string);
        let override_c = override_cfg.cloned();
        join_set.spawn(async move {
            let _permit = sem_c.acquire_owned().await;
            let res = decompose_task_top_down(
                &state_c,
                &ws_c,
                &tid,
                max_subtasks,
                hint_c.as_deref(),
                use_mock,
                override_c.as_ref(),
            )
            .await;
            (idx, tid, res)
        });
    }

    let mut ordered: Vec<(usize, BatchDecomposeItemOutcome)> = Vec::with_capacity(total_requested);
    let mut succeeded = 0usize;
    let mut failed = 0usize;
    while let Some(joined) = join_set.join_next().await {
        match joined {
            Ok((idx, tid, Ok(outcome))) => {
                succeeded += 1;
                ordered.push((
                    idx,
                    BatchDecomposeItemOutcome {
                        task_id: tid,
                        status: "succeeded".to_string(),
                        outcome: Some(outcome),
                        error: None,
                    },
                ));
            }
            Ok((idx, tid, Err(err))) => {
                failed += 1;
                ordered.push((
                    idx,
                    BatchDecomposeItemOutcome {
                        task_id: tid,
                        status: "failed".to_string(),
                        outcome: None,
                        error: Some(err.to_string()),
                    },
                ));
            }
            Err(join_err) => {
                failed += 1;
                ordered.push((
                    usize::MAX,
                    BatchDecomposeItemOutcome {
                        task_id: String::new(),
                        status: "failed".to_string(),
                        outcome: None,
                        error: Some(join_err.to_string()),
                    },
                ));
            }
        }
    }
    ordered.sort_by_key(|(idx, _)| *idx);
    let results = ordered.into_iter().map(|(_, item)| item).collect();

    Ok(BatchDecomposeOutcome {
        workspace_id: workspace_id.to_string(),
        total_requested,
        succeeded,
        failed,
        results,
    })
}

#[allow(clippy::too_many_arguments)]
async fn decompose_task_top_down_in_run(
    state: &AppState,
    workspace_id: &str,
    run_id: Option<&str>,
    parent_task_id: &str,
    requested_count: Option<usize>,
    hint: Option<&str>,
    use_mock: bool,
    override_cfg: Option<&OrchestratorModelOverride>,
    precreated_job_id: Option<String>,
) -> LokiroResult<DecomposeTaskOutcome> {
    let job_id = if let Some(existing_id) = precreated_job_id {
        existing_id
    } else {
        if state
            .store
            .has_active_runtime_job_for_task(parent_task_id, RuntimeJobKind::Decompose)
            .await?
        {
            return Err(LokiroError::Conflict(format!(
                "task '{parent_task_id}' is already being decomposed"
            )));
        }
        let job = state
            .store
            .create_runtime_job(RuntimeJob {
                id: String::new(),
                workspace_id: workspace_id.to_string(),
                run_id: run_id.map(ToString::to_string),
                task_id: parent_task_id.to_string(),
                job_kind: RuntimeJobKind::Decompose,
                status: RuntimeJobStatus::Running,
                provider: override_cfg.and_then(|o| o.provider),
                transport: None,
                agent_id: None,
                conversation_id: None,
                model: override_cfg.and_then(|o| o.model.clone()),
                effort: override_cfg.and_then(|o| o.effort),
                attempt_count: 1,
                last_error: None,
                payload_json: json!({
                    "requested_count": requested_count,
                    "hint": hint,
                    "use_mock": use_mock,
                }),
                started_at: Utc::now(),
                updated_at: Utc::now(),
                finished_at: None,
            })
            .await?;
        job.id
    };

    let result = decompose_task_top_down_inner(
        state,
        workspace_id,
        run_id,
        parent_task_id,
        requested_count,
        hint,
        use_mock,
        override_cfg,
        &job_id,
    )
    .await;

    match &result {
        Ok(_) => {
            let _ = state
                .store
                .finish_runtime_job(&job_id, RuntimeJobStatus::Completed, None)
                .await;
        }
        Err(err) => {
            let _ = state
                .store
                .finish_runtime_job(&job_id, RuntimeJobStatus::Failed, Some(&err.to_string()))
                .await;
        }
    }

    result
}

#[allow(clippy::too_many_arguments)]
async fn decompose_task_top_down_inner(
    state: &AppState,
    workspace_id: &str,
    run_id: Option<&str>,
    parent_task_id: &str,
    requested_count: Option<usize>,
    hint: Option<&str>,
    use_mock: bool,
    override_cfg: Option<&OrchestratorModelOverride>,
    job_id: &str,
) -> LokiroResult<DecomposeTaskOutcome> {
    let workspace = state.store.get_workspace(workspace_id).await?;
    let mut parent = state.store.get_task(parent_task_id).await?;
    if parent.workspace_id != workspace_id {
        return Err(LokiroError::NotFound(format!(
            "task '{parent_task_id}' in workspace '{workspace_id}'"
        )));
    }
    if parent.created_by_type != TaskAuthorType::Human {
        return Err(LokiroError::PolicyViolation(format!(
            "agents may only decompose human-created tasks (max 1 layer under human nodes); '{parent_task_id}' was created by an agent"
        )));
    }

    let existing_count = state
        .store
        .count_task_children(workspace_id, parent_task_id)
        .await?;
    if existing_count >= MAX_CHILDREN_PER_PARENT {
        return Err(LokiroError::PolicyViolation(format!(
            "task '{parent_task_id}' already has {existing_count} child nodes (max {MAX_CHILDREN_PER_PARENT} per layer)"
        )));
    }

    let remaining = MAX_CHILDREN_PER_PARENT - existing_count;
    let target_count = requested_count.unwrap_or(remaining).clamp(1, remaining);

    let workspace_root = Path::new(&workspace.root_path);
    if parent.isolation_mode == IsolationMode::SharedLock && is_git_repo_with_head(workspace_root).await {
        if let Ok(upgraded) = state
            .store
            .update_task(
                parent_task_id,
                TaskUpdatePatch {
                    isolation_mode: Some(IsolationMode::GitWorktree),
                    expected_version: Some(parent.version),
                    ..Default::default()
                },
            )
            .await
        {
            parent = upgraded;
        }
    }
    let binding =
        resolve_live_binding(state, workspace_id, workspace_root, &parent, override_cfg).await;

    let agent_id = format!(
        "planner-{}-{}",
        binding.provider.as_str(),
        short_id(parent_task_id)
    );

    if use_mock || binding.provider == AgentProvider::Mock {
        let mut created_tasks = Vec::new();
        let mut created_edges = Vec::new();
        let mut decompose_dispatch_payload = json!({
            "provider": AgentProvider::Mock,
            "transport": binding.transport,
        });
        if let Some(obj) = decompose_dispatch_payload.as_object_mut() {
            binding.telemetry.write_to_json_object(obj, None);
        }
        let _ = state
            .store
            .append_audit_event(
                workspace_id,
                run_id,
                Some(parent_task_id),
                Some(&agent_id),
                "task.decompose_dispatched",
                "system",
                decompose_dispatch_payload,
            )
            .await;

        let summary = format!(
            "Created {target_count} bottom-level optimization case(s) under '{}'. Ready for Bottom-Up execution.",
            parent.title
        );
        let mock_base_title = compact_readable_title(&parent.title, 28);
        for idx in 1..=target_count {
            let ordinal = existing_count + idx;
            let mut child_meta = serde_json::Map::new();
            for key in ["model", "effort", "connector_profile_id", "runtime_hint"] {
                if let Some(val) = parent.metadata.get(key) {
                    child_meta.insert(key.to_string(), val.clone());
                }
            }
            child_meta.insert(
                "decomposed_by".to_string(),
                Value::String("top_down_planner".to_string()),
            );
            child_meta.insert("case_index".to_string(), json!(ordinal));
            child_meta.insert("decomposition_summary".to_string(), json!(summary));
            child_meta.insert("shared_context_group".to_string(), json!(parent_task_id));
            let res = match state
                .store
                .create_subtask(CreateSubtaskInput {
                    workspace_id: workspace_id.to_string(),
                    parent_task_id: parent_task_id.to_string(),
                    title: format!("{mock_base_title} — Case {ordinal}"),
                    description: format!(
                        "Top-down decomposed optimization case #{ordinal} for '{}'.{}",
                        parent.title,
                        hint.map(|h| format!(" Focus: {h}")).unwrap_or_default()
                    ),
                    created_by_type: TaskAuthorType::Agent,
                    created_by_id: agent_id.clone(),
                    priority: Some(parent.priority),
                    isolation_mode: Some(if parent.isolation_mode == IsolationMode::ReadOnly {
                        IsolationMode::ReadOnly
                    } else {
                        IsolationMode::GitWorktree
                    }),
                    approval_policy: Some(ApprovalPolicy::OnComplete),
                    write_scope: parent.write_scope.clone(),
                    read_scope: parent.read_scope.clone(),
                    preferred_provider: parent.preferred_provider,
                    edge_kind: Some(EdgeKind::HardDependency),
                    metadata: Some(Value::Object(child_meta)),
                })
                .await
            {
                Ok(r) => r,
                Err(err) => {
                    let _ = state
                        .store
                        .append_audit_event(
                            workspace_id,
                            run_id,
                            Some(parent_task_id),
                            Some(&agent_id),
                            "task.decompose_failed",
                            &format!("agent:{agent_id}"),
                            json!({
                                "provider": AgentProvider::Mock,
                                "transport": binding.transport,
                                "error": err.to_string(),
                            }),
                        )
                        .await;
                    return Err(err);
                }
            };
            created_tasks.push(res.task);
            created_edges.push(res.edge);
        }

        merge_task_metadata(
            state,
            parent_task_id,
            &[("decomposition_summary", json!(summary))],
        )
        .await;
        let sibling_ids: Vec<String> = created_tasks.iter().map(|t| t.id.clone()).collect();
        for ct in &mut created_tasks {
            merge_task_metadata(state, &ct.id, &[("sibling_task_ids", json!(sibling_ids))]).await;
            if let Ok(refreshed) = state.store.get_task(&ct.id).await {
                *ct = refreshed;
            }
        }

        let final_count = state
            .store
            .count_task_children(workspace_id, parent_task_id)
            .await?;
        let remaining_child_slots = MAX_CHILDREN_PER_PARENT.saturating_sub(final_count);
        let mut mock_complete_payload = json!({
            "provider": AgentProvider::Mock,
            "transport": binding.transport,
            "created_count": created_tasks.len(),
            "remaining_child_slots": remaining_child_slots,
            "summary": summary,
        });
        if let Some(obj) = mock_complete_payload.as_object_mut() {
            binding.telemetry.write_to_json_object(obj, None);
        }
        let _ = state
            .store
            .append_audit_event(
                workspace_id,
                run_id,
                Some(parent_task_id),
                Some(&agent_id),
                "task.decompose_completed",
                &format!("agent:{agent_id}"),
                mock_complete_payload,
            )
            .await;

        let mock_model = binding
            .model
            .clone()
            .unwrap_or_else(|| "mock-planner".to_string());
        let est_in = (estimate_tokens(&parent.description) as u64).max(600);
        let cache_read = est_in * 70 / 100;
        let _ = state
            .store
            .record_llm_usage(LlmUsageRecord {
                id: String::new(),
                workspace_id: workspace_id.to_string(),
                run_id: run_id.map(ToString::to_string),
                task_id: Some(parent_task_id.to_string()),
                step_id: Some(format!("decompose-{}", short_id(parent_task_id))),
                agent_id: Some(agent_id.clone()),
                provider: AgentProvider::Mock,
                transport: AgentTransport::InProcess,
                model: mock_model.clone(),
                phase: "decomposing".to_string(),
                input_tokens: est_in.saturating_sub(cache_read),
                cache_read_tokens: cache_read,
                cache_write_tokens: 0,
                output_tokens: 280,
                thinking_tokens: 80,
                context_window: Some(default_context_window(&mock_model)),
                context_used_tokens: Some(est_in.saturating_add(280)),
                ttft_ms: Some(150),
                streaming_ms: Some(250),
                duration_ms: 420,
                tool_calls_count: created_tasks.len() as u64,
                tool_exec_ms: 25,
                cost_usd: None,
                cache_savings_usd: None,
                estimated: true,
                metadata: json!({ "created_count": created_tasks.len() }),
                created_at: Utc::now(),
            })
            .await;

        return Ok(DecomposeTaskOutcome {
            parent_task_id: parent_task_id.to_string(),
            created_tasks,
            created_edges,
            remaining_child_slots,
            summary,
        });
    }

    let Some(adapter) = binding.adapter else {
        return Err(LokiroError::Runtime(
            binding
                .fallback_reason
                .unwrap_or_else(|| "No live runtime adapter available for AI decomposition; pass use_mock=true or connect an agent runtime.".to_string()),
        ));
    };

    let all_tasks_before = state.store.list_tasks(workspace_id, None).await?;
    let all_edges_before = state.store.list_edges(workspace_id).await?;
    let docs = state.store.list_context_docs(workspace_id).await?;

    let existing_children_ids: HashSet<String> = all_tasks_before
        .iter()
        .filter(|t| t.parent_task_id.as_deref() == Some(parent_task_id))
        .map(|t| t.id.clone())
        .collect();

    let ws_info = state.store.get_workspace(workspace_id).await.ok();
    let resolved_ws_root_str =
        crate::workspace_path::resolve_local_workspace_root_path(&workspace_root.to_string_lossy());
    let ws_name_display = ws_info
        .as_ref()
        .map(|w| w.name.clone())
        .unwrap_or_else(|| {
            crate::workspace_path::default_workspace_name_from_path(&resolved_ws_root_str)
        });
    let prefix_bundle = build_static_context_prefix(
        workspace_id,
        Some(ws_name_display.as_str()),
        state.http_port,
        Some(workspace_root),
        &docs,
        &parent,
        &all_tasks_before,
        &all_edges_before,
        hint,
        None,
    );
    let system_prefix = prefix_bundle.system_prefix;

    let parent_packet = build_context_packet(&parent, run_id, &docs, Vec::new(), Vec::new(), Vec::new(), None);
    let mut decompose_seen_doc_versions = prefix_bundle.pinned_doc_versions.clone();
    let scoped_docs_section = if parent_packet.scoped_docs.is_empty() {
        String::new()
    } else {
        let rendered: Vec<String> = parent_packet
            .scoped_docs
            .iter()
            .map(|d| {
                decompose_seen_doc_versions.insert(d.id.clone(), d.version);
                format!("### {} ({})\n{}", d.title, d.slug, d.content)
            })
            .collect();
        format!("\n\n## Scoped Context Docs\n{}", rendered.join("\n\n"))
    };

    let antigravity_mcp_note = if binding.transport == AgentTransport::AntigravityConversation {
        format!(
            "\n7. IMPORTANT (Antigravity Conversation Mode): `ConversationService` only returns a short summary, so you MUST register every child task via MCP tool `task_create_subtask(workspace_id=\"{workspace_id}\", parent_task_id=\"{parent_task_id}\", agent_id=\"{agent_id}\", ...)` using the `lokiro` MCP endpoint `http://127.0.0.1:{}/mcp`.",
            state.http_port
        )
    } else {
        String::new()
    };

    let delta_prompt = format!(
        "You are performing Top-Down planning & decomposition in Lokiro for human-created task `{parent_task_id}` (Workspace `{workspace_id}`).\n\
         Workspace Name: {ws_name_display}\n\
         Workspace Root Path: `{resolved_ws_root_str}`\n\
         Parent Title: {title}\n\
         Parent Description: {desc}\n\
         Existing children: {existing_count} / {MAX_CHILDREN_PER_PARENT} (you may create at most {target_count} more).\n\
         {hint_line}{scoped_docs_section}\
         \nRules:\n\
         1. Do NOT implement code edits yet — only decompose into concrete bottom-level optimization cases that can later run Bottom-Up.\n\
         2. Maximum {MAX_CHILDREN_PER_PARENT} total children per layer; create at most {target_count} child case(s), strictly one layer under `{parent_task_id}`.\n\
         3. All implementation subtasks MUST use `isolation_mode=\"git_worktree\"` (each subtask runs inside its own isolated Git worktree; any merge conflicts on integration will be resolved jointly by both conflicting agents). Assign disjoint `write_scope` globs across siblings when possible so they schedule in the same wave and share a single conversation context.\n\
         4. Use the Workspace Architecture & Hot-File Map above to name the exact target file paths, key functions/structs, and `write_scope`/`read_scope` globs inside each subtask's description so downstream workers jump straight to target code instead of re-scanning the repository.\n\
         5. Keep every subtask `title` short and scannable (Chinese <= 18 chars or English <= 48 chars): use a crisp verb-object phrase describing the core action. Do NOT copy the parent title, do NOT append crate/module parenthetical suffixes or long comma-separated lists — put all paths, symbols, and acceptance criteria inside `description`.\n\
         6. Either call MCP tool `task_create_subtask(workspace_id=\"{workspace_id}\", parent_task_id=\"{parent_task_id}\", agent_id=\"{agent_id}\", ...)` for each case, OR return JSON strictly matching: {{\"subtasks\": [{{\"title\": \"...\", \"description\": \"...\", \"write_scope\": [\"...\"]}}]}}.{antigravity_mcp_note}",
        title = parent.title,
        desc = parent.description,
        hint_line = hint.map(|h| format!("Director Hint: {h}\n")).unwrap_or_default(),
        scoped_docs_section = scoped_docs_section,
        antigravity_mcp_note = antigravity_mcp_note,
    );

    let full_prompt = format!("{system_prefix}\n\n{delta_prompt}");
    let (effective_prompt, effective_sys_prompt) = match binding.transport {
        AgentTransport::CodexApi
        | AgentTransport::GeminiApi
        | AgentTransport::AntigravityConversation => {
            (delta_prompt.clone(), Some(system_prefix.clone()))
        }
        AgentTransport::CodexExec | AgentTransport::CodexAppServer => {
            (full_prompt.clone(), Some(system_prefix.clone()))
        }
        _ => (full_prompt.clone(), Some(system_prefix.clone())),
    };

    let mut live_dispatch_payload = json!({
        "provider": binding.provider,
        "transport": binding.transport,
    });
    if let Some(obj) = live_dispatch_payload.as_object_mut() {
        binding.telemetry.write_to_json_object(obj, None);
    }
    let _ = state
        .store
        .append_audit_event(
            workspace_id,
            run_id,
            Some(parent_task_id),
            Some(&agent_id),
            "task.decompose_dispatched",
            "system",
            live_dispatch_payload,
        )
        .await;

    let (events_tx, events_rx) = mpsc::channel(32);
    let runtime_telemetry = Arc::new(tokio::sync::Mutex::new(RuntimeTelemetryState::new(
        binding.telemetry.clone(),
    )));
    let events_handle = spawn_adapter_event_relay(
        state.store.clone(),
        workspace_id.to_string(),
        run_id.map(ToString::to_string),
        parent_task_id.to_string(),
        agent_id.clone(),
        "decomposing",
        TelemetryRelayContext {
            transport: binding.transport,
            shared: runtime_telemetry.clone(),
            sync_agent_metadata: false,
            job_ids: vec![job_id.to_string()],
        },
        false,
        events_rx,
    );
    let prompt_for_usage = full_prompt;
    let step_id_for_usage = format!("decompose-{}", short_id(parent_task_id));
    let mut decompose_meta = parent.metadata.clone();
    let resolved_ws_root =
        enrich_workspace_exec_metadata(state, &mut decompose_meta, workspace_id, workspace_root)
            .await;
    let ctx = ExecutionContext {
        workspace_id: workspace_id.to_string(),
        run_id: run_id.map(ToString::to_string),
        step_id: step_id_for_usage.clone(),
        agent_id: agent_id.clone(),
        task: parent.clone(),
        workspace_root: resolved_ws_root.clone(),
        working_dir: resolved_ws_root,
        mcp_server_url: Some(format!("http://127.0.0.1:{}/mcp", state.http_port)),
        prompt: effective_prompt.clone(),
        system_prompt: effective_sys_prompt,
        session_continuation: None,
        cache_key: Some(format!(
            "lokiro:{workspace_id}:ctx:{}",
            prefix_bundle.workspace_prefix_hash
        )),
        conversation_history: Vec::new(),
        model: binding.telemetry.adapter_model.clone(),
        effort: binding.effort,
        approval_handler: None,
        metadata: decompose_meta,
    };

    let outcome = match adapter.execute(ctx, events_tx).await {
        Ok(outcome) => {
            let _ = events_handle.await;
            outcome
        }
        Err(err) => {
            let _ = events_handle.await;
            let (err_telemetry, conv_id) = {
                let guard = runtime_telemetry.lock().await;
                (guard.telemetry.clone(), guard.conversation_id.clone())
            };
            let mut fail_payload = json!({
                "provider": binding.provider,
                "transport": binding.transport,
                "conversation_id": conv_id,
                "error": err.to_string(),
            });
            if let Some(obj) = fail_payload.as_object_mut() {
                err_telemetry.write_to_json_object(obj, conv_id.as_deref());
            }
            let _ = state
                .store
                .append_audit_event(
                    workspace_id,
                    run_id,
                    Some(parent_task_id),
                    Some(&agent_id),
                    "task.decompose_failed",
                    &format!("agent:{agent_id}"),
                    fail_payload,
                )
                .await;
            return Err(err);
        }
    };

    let (final_telemetry, conv_id) = {
        let mut guard = runtime_telemetry.lock().await;
        guard.merge_outcome(&outcome);
        (guard.telemetry.clone(), guard.conversation_id.clone())
    };
    let effective_model = final_telemetry.effective_model.clone();

    record_antigravity_project_outcome(
        state,
        workspace_id,
        run_id,
        Some(parent_task_id),
        Some(&agent_id),
        "decomposing",
        &outcome,
    )
    .await;

    record_step_usage(
        state,
        workspace_id,
        run_id,
        Some(parent_task_id),
        Some(&step_id_for_usage),
        Some(&agent_id),
        binding.provider,
        binding.transport,
        effective_model.as_deref(),
        "decomposing",
        &prompt_for_usage,
        &outcome,
    )
    .await;

    let generated_title = extract_generated_title_from_outcome(&outcome);

    finalize_decompose_outcome(FinalizeDecomposeParams {
        state,
        workspace_id,
        run_id,
        parent: &parent,
        agent_id: &agent_id,
        provider: binding.provider,
        transport: binding.transport,
        telemetry: &final_telemetry,
        conversation_id: conv_id,
        generated_title,
        summary: outcome.summary,
        prompt_text: Some(effective_prompt),
        system_prefix: Some(system_prefix),
        prefix_sha256: Some(prefix_bundle.prefix_sha256),
        seen_doc_versions: decompose_seen_doc_versions,
        existing_children_ids,
        target_count,
        recovered: false,
    })
    .await
}

struct FinalizeDecomposeParams<'a> {
    state: &'a AppState,
    workspace_id: &'a str,
    run_id: Option<&'a str>,
    parent: &'a TaskNode,
    agent_id: &'a str,
    provider: AgentProvider,
    transport: AgentTransport,
    telemetry: &'a ModelTelemetrySpec,
    conversation_id: Option<String>,
    generated_title: Option<String>,
    summary: String,
    prompt_text: Option<String>,
    system_prefix: Option<String>,
    prefix_sha256: Option<String>,
    seen_doc_versions: BTreeMap<String, i64>,
    existing_children_ids: HashSet<String>,
    target_count: usize,
    recovered: bool,
}

async fn finalize_decompose_outcome(
    params: FinalizeDecomposeParams<'_>,
) -> LokiroResult<DecomposeTaskOutcome> {
    let FinalizeDecomposeParams {
        state,
        workspace_id,
        run_id,
        parent,
        agent_id,
        provider,
        transport,
        telemetry,
        conversation_id,
        generated_title,
        summary,
        prompt_text,
        system_prefix,
        prefix_sha256,
        seen_doc_versions,
        existing_children_ids,
        target_count,
        recovered,
    } = params;

    let parent_task_id = parent.id.as_str();
    let effective_model = telemetry.effective_model.clone();
    let mut created_tasks = Vec::new();
    let mut created_edges = Vec::new();

    // Check if the live agent already created child tasks via MCP `task_create_subtask`.
    let all_tasks_after = state.store.list_tasks(workspace_id, None).await?;
    let all_edges_after = state.store.list_edges(workspace_id).await?;
    for t in all_tasks_after {
        if t.parent_task_id.as_deref() == Some(parent_task_id)
            && t.status != TaskStatus::Cancelled
            && !existing_children_ids.contains(&t.id)
        {
            if let Some(edge) = all_edges_after
                .iter()
                .find(|e| e.from_task_id == parent_task_id && e.to_task_id == t.id)
            {
                created_edges.push(edge.clone());
            }
            created_tasks.push(t);
        }
    }

    // If the live agent returned JSON subtasks instead of calling MCP directly, persist them safely.
    if created_tasks.is_empty() && !summary.trim().is_empty() && target_count > 0 {
        let parsed = parse_planned_subtasks(&summary);
        for spec in parsed.into_iter().take(target_count) {
            if spec.title.trim().is_empty() {
                continue;
            }
            let mut child_meta = serde_json::Map::new();
            for key in ["model", "effort", "connector_profile_id", "runtime_hint"] {
                if let Some(val) = parent.metadata.get(key) {
                    child_meta.insert(key.to_string(), val.clone());
                }
            }
            child_meta.insert(
                "decomposed_by".to_string(),
                Value::String("top_down_planner".to_string()),
            );

            let res = match state
                .store
                .create_subtask(CreateSubtaskInput {
                    workspace_id: workspace_id.to_string(),
                    parent_task_id: parent_task_id.to_string(),
                    title: spec.title,
                    description: spec.description,
                    created_by_type: TaskAuthorType::Agent,
                    created_by_id: agent_id.to_string(),
                    priority: spec.priority.or(Some(parent.priority)),
                    isolation_mode: Some(match spec.isolation_mode {
                        Some(IsolationMode::ReadOnly) => IsolationMode::ReadOnly,
                        _ => IsolationMode::GitWorktree,
                    }),
                    approval_policy: Some(ApprovalPolicy::OnComplete),
                    write_scope: if spec.write_scope.is_empty() {
                        parent.write_scope.clone()
                    } else {
                        spec.write_scope
                    },
                    read_scope: spec.read_scope,
                    preferred_provider: parent.preferred_provider,
                    edge_kind: Some(EdgeKind::HardDependency),
                    metadata: Some(Value::Object(child_meta)),
                })
                .await
            {
                Ok(r) => r,
                Err(err) => {
                    let mut fail_payload = json!({
                        "provider": provider,
                        "transport": transport,
                        "conversation_id": conversation_id,
                        "error": err.to_string(),
                    });
                    if let Some(obj) = fail_payload.as_object_mut() {
                        telemetry.write_to_json_object(obj, conversation_id.as_deref());
                    }
                    let _ = state
                        .store
                        .append_audit_event(
                            workspace_id,
                            run_id,
                            Some(parent_task_id),
                            Some(agent_id),
                            "task.decompose_failed",
                            &format!("agent:{agent_id}"),
                            fail_payload,
                        )
                        .await;
                    return Err(err);
                }
            };
            created_tasks.push(res.task);
            created_edges.push(res.edge);
        }
    }

    // Non-destructively normalize overly long newly created agent subtask titles while keeping
    // concise titles untouched and preserving the full original title in metadata + description.
    for ct in &mut created_tasks {
        let manually_edited = ct
            .metadata
            .get("title_manually_edited")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if ct.created_by_type == TaskAuthorType::Agent
            && !manually_edited
            && is_overly_long_task_title(&ct.title)
        {
            let compacted = compact_readable_title(&ct.title, 40);
            if !compacted.is_empty() && compacted != ct.title {
                let original_title = ct.title.clone();
                let next_desc = if ct.description.trim().is_empty() {
                    original_title.clone()
                } else if ct.description.contains(&original_title) {
                    ct.description.clone()
                } else {
                    format!("{original_title}\n\n{}", ct.description.trim())
                };
                let mut meta_map = match ct.metadata.clone() {
                    Value::Object(m) => m,
                    _ => serde_json::Map::new(),
                };
                meta_map
                    .entry("original_title".to_string())
                    .or_insert_with(|| json!(original_title));
                meta_map.insert("title_auto_compacted".to_string(), json!(true));
                if let Ok(updated) = state
                    .store
                    .update_task(
                        &ct.id,
                        TaskUpdatePatch {
                            title: Some(compacted),
                            description: Some(next_desc),
                            metadata: Some(Value::Object(meta_map)),
                            expected_version: None,
                            ..Default::default()
                        },
                    )
                    .await
                {
                    *ct = updated;
                }
            }
        }
    }

    // Persist sanitized decomposition understanding & conversation ID onto parent and all newly created subtasks.
    let clean_summary = sanitize_decomposition_summary(&summary, &parent.title, &created_tasks);
    let mut parent_patch = Vec::new();
    if !clean_summary.is_empty() {
        parent_patch.push(("decomposition_summary", json!(clean_summary)));
    }
    if let Some(ref cid) = conversation_id {
        parent_patch.push(("decomposition_conversation_id", json!(cid)));
        parent_patch.push(("shared_conversation_id", json!(cid)));
        parent_patch.push(("shared_conversation_provider", json!(provider.as_str())));
        parent_patch.push(("shared_conversation_transport", json!(transport.as_str())));
    }
    if !parent_patch.is_empty() {
        merge_task_metadata(state, parent_task_id, &parent_patch).await;
    }
    if let Some(ref candidate) = generated_title {
        maybe_sync_generated_task_title(&state.store, parent_task_id, candidate, "decompose_outcome")
            .await;
    }

    let sibling_ids: Vec<String> = created_tasks.iter().map(|t| t.id.clone()).collect();
    for ct in &mut created_tasks {
        let mut child_patch = vec![
            ("inherited_parent_title", json!(parent.title)),
            ("inherited_parent_description", json!(parent.description)),
            ("shared_context_group", json!(parent_task_id)),
            ("sibling_task_ids", json!(sibling_ids)),
        ];
        if !clean_summary.is_empty() {
            child_patch.push(("decomposition_summary", json!(clean_summary)));
        }
        for key in ["model", "effort", "connector_profile_id", "runtime_hint"] {
            if !ct.metadata.get(key).is_some_and(|v| !v.is_null())
                && let Some(val) = parent.metadata.get(key)
            {
                child_patch.push((key, val.clone()));
            }
        }
        if let Some(ref cid) = conversation_id {
            child_patch.push(("parent_conversation_id", json!(cid)));
            child_patch.push(("shared_conversation_id", json!(cid)));
            child_patch.push(("shared_conversation_provider", json!(provider.as_str())));
            child_patch.push(("shared_conversation_transport", json!(transport.as_str())));
        }
        merge_task_metadata(state, &ct.id, &child_patch).await;
        if let Ok(refreshed) = state.store.get_task(&ct.id).await {
            *ct = refreshed;
        }
    }

    if let Some(ref cid) = conversation_id {
        let mut turns = Vec::new();
        if let Some(pt) = prompt_text {
            append_session_turn_bounded(
                &mut turns,
                pt,
                if clean_summary.is_empty() {
                    summary.clone()
                } else {
                    clean_summary.clone()
                },
            );
        }
        let session = SharedConversationSession {
            conversation_id: cid.clone(),
            provider,
            transport,
            model: effective_model.clone(),
            turns,
            frozen_system_prompt: system_prefix,
            prefix_sha256,
            seen_doc_versions,
            seen_message_ids: Vec::new(),
            seen_handoff_fingerprints: BTreeMap::new(),
            seen_supplement_count: 0,
            seen_task_ids: vec![parent_task_id.to_string()],
        };
        save_workspace_shared_session(
            &state.store,
            workspace_id,
            run_id,
            parent_task_id,
            &session,
        )
        .await;
    }

    let final_count = state
        .store
        .count_task_children(workspace_id, parent_task_id)
        .await?;
    let remaining_child_slots = MAX_CHILDREN_PER_PARENT.saturating_sub(final_count);

    let outcome_summary = if clean_summary.is_empty() {
        summary
    } else {
        clean_summary
    };

    let mut completed_payload = json!({
        "provider": provider,
        "transport": transport,
        "conversation_id": conversation_id,
        "created_count": created_tasks.len(),
        "remaining_child_slots": remaining_child_slots,
        "summary": outcome_summary,
        "recovered": recovered,
    });
    if let Some(obj) = completed_payload.as_object_mut() {
        telemetry.write_to_json_object(obj, conversation_id.as_deref());
    }
    let _ = state
        .store
        .append_audit_event(
            workspace_id,
            run_id,
            Some(parent_task_id),
            Some(agent_id),
            "task.decompose_completed",
            &format!("agent:{agent_id}"),
            completed_payload,
        )
        .await;

    Ok(DecomposeTaskOutcome {
        parent_task_id: parent_task_id.to_string(),
        created_tasks,
        created_edges,
        remaining_child_slots,
        summary: outcome_summary,
    })
}

#[allow(clippy::too_many_arguments)]
async fn record_step_usage(
    state: &AppState,
    workspace_id: &str,
    run_id: Option<&str>,
    task_id: Option<&str>,
    step_id: Option<&str>,
    agent_id: Option<&str>,
    provider: AgentProvider,
    transport: AgentTransport,
    model_hint: Option<&str>,
    phase: &str,
    prompt: &str,
    outcome: &lokiro_runtime::ExecutionOutcome,
) {
    let mut stats: LlmUsageStats = outcome.usage.clone().unwrap_or_else(|| {
        let est_in = (estimate_tokens(prompt) as u64).max(1);
        let est_out = (estimate_tokens(&outcome.summary) as u64).max(1);
        LlmUsageStats {
            model: model_hint.map(ToString::to_string),
            input_tokens: est_in,
            output_tokens: est_out,
            context_used_tokens: Some(est_in.saturating_add(est_out)),
            estimated: true,
            ..Default::default()
        }
    });

    let resolved_model = stats
        .model
        .take()
        .or_else(|| {
            outcome
                .raw_output
                .as_ref()
                .and_then(|v| {
                    v.get("effective_model")
                        .or_else(|| v.get("resolved_model"))
                        .or_else(|| v.get("model"))
                        .and_then(Value::as_str)
                })
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        })
        .or_else(|| {
            model_hint
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        })
        .unwrap_or_else(|| provider.as_str().to_string());

    // When AntigravityConversation finishes and local transcript turns exist, upsert those exact
    // turns first and skip writing a redundant coarse fallback estimate.
    if transport == AgentTransport::AntigravityConversation
        && let Some(conv_id) = outcome
            .raw_output
            .as_ref()
            .and_then(|v| v.get("conversation_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        let binding = crate::telemetry_sync::ConversationBinding {
            workspace_id: workspace_id.to_string(),
            primary_task_id: task_id.map(ToString::to_string),
            candidate_task_ids: task_id.map(|t| vec![t.to_string()]).unwrap_or_default(),
            run_id: run_id.map(ToString::to_string),
            agent_id: agent_id.map(ToString::to_string),
            phase: phase.to_string(),
            fallback_model: Some(resolved_model.clone()),
        };
        if crate::telemetry_sync::sync_single_antigravity_conversation(
            &state.store,
            conv_id,
            &binding,
        )
        .await
            > 0
        {
            return;
        }
    }

    let record = LlmUsageRecord {
        id: String::new(),
        workspace_id: workspace_id.to_string(),
        run_id: run_id.map(ToString::to_string),
        task_id: task_id.map(ToString::to_string),
        step_id: step_id.map(ToString::to_string),
        agent_id: agent_id.map(ToString::to_string),
        provider,
        transport,
        model: resolved_model,
        phase: phase.to_string(),
        input_tokens: stats.input_tokens,
        cache_read_tokens: stats.cache_read_tokens,
        cache_write_tokens: stats.cache_write_tokens,
        output_tokens: stats.output_tokens,
        thinking_tokens: stats.thinking_tokens,
        context_window: stats.context_window,
        context_used_tokens: stats.context_used_tokens,
        ttft_ms: stats.ttft_ms,
        streaming_ms: stats.streaming_ms,
        duration_ms: stats.duration_ms,
        tool_calls_count: stats.tool_calls_count,
        tool_exec_ms: stats.tool_exec_ms,
        cost_usd: None,
        cache_savings_usd: None,
        estimated: stats.estimated,
        metadata: json!({
            "changed_files_count": outcome.changed_files.len(),
        }),
        created_at: Utc::now(),
    };

    if let Err(err) = state.store.record_llm_usage(record).await {
        tracing::warn!(error = %err, "failed to record step LLM usage telemetry");
    }
}

/// Structured AI conclusion summary stored in `approvals.payload_json["ai_summary"]`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalAiSummary {
    pub conclusion: String,
    #[serde(default)]
    pub highlights: Vec<String>,
    #[serde(default)]
    pub verification: String,
    #[serde(default)]
    pub risks: Vec<String>,
    pub recommendation: String,
    #[serde(default)]
    pub recommendation_reason: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub model: String,
    pub generated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SubmitApprovalSummaryInput {
    pub conclusion: String,
    #[serde(default)]
    pub highlights: Vec<String>,
    #[serde(default)]
    pub verification: Option<String>,
    #[serde(default)]
    pub risks: Vec<String>,
    #[serde(default)]
    pub recommendation: Option<String>,
    #[serde(default)]
    pub recommendation_reason: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
}

fn normalize_recommendation(raw: Option<&str>) -> String {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("approve" | "approved" | "accept") => "approve".to_string(),
        Some("reject" | "rejected" | "decline") => "reject".to_string(),
        Some("continue" | "supplement" | "revise" | "request_changes") => "continue".to_string(),
        _ => "approve".to_string(),
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let prefix: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

fn extract_json_object_str(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        return Some(trimmed);
    }
    if let Some(start) = trimmed.find("```json") {
        let rest = &trimmed[start + 7..];
        if let Some(end) = rest.find("```") {
            let inner = rest[..end].trim();
            if inner.starts_with('{') && inner.ends_with('}') {
                return Some(inner);
            }
        }
    }
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    (end > start).then_some(&trimmed[start..=end])
}

fn extract_fallback_fields(
    approval: &ApprovalRequest,
    language: &str,
    linked_task: Option<&TaskNode>,
    diff_summary: Option<&str>,
) -> (String, Vec<String>, String, Vec<String>, String, String) {
    let is_en = language.eq_ignore_ascii_case("en");
    let raw_handoff = approval
        .payload
        .get("handoff_summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let d = approval.description.trim();
            (!d.is_empty()).then_some(d)
        })
        .unwrap_or(approval.title.as_str());

    let conclusion = truncate_chars(
        raw_handoff
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or(approval.title.as_str()),
        220,
    );

    let mut highlights = Vec::new();
    for line in raw_handoff.lines() {
        let cleaned = line.trim().trim_start_matches(['-', '*', '•', ' ']).trim();
        if cleaned.len() >= 12 && highlights.len() < 4 && !highlights.iter().any(|h| h == cleaned) {
            highlights.push(truncate_chars(cleaned, 140));
        }
    }
    if highlights.is_empty()
        && let Some(t) = linked_task
    {
        highlights.push(if is_en {
            format!("Task: {}", t.title)
        } else {
            format!("关联任务：{}", t.title)
        });
    }

    let lower_all = format!("{raw_handoff}\n{}", diff_summary.unwrap_or_default()).to_ascii_lowercase();
    let verification = if let Some(line) = raw_handoff.lines().find(|l| {
        let ll = l.to_ascii_lowercase();
        ll.contains("test")
            || ll.contains("passed")
            || ll.contains("clippy")
            || ll.contains("typecheck")
            || ll.contains("build")
            || l.contains("通过")
            || l.contains("验证")
    }) {
        truncate_chars(line, 180)
    } else if let Some(diff) = diff_summary.map(str::trim).filter(|s| !s.is_empty()) {
        let line_count = diff.lines().count();
        if is_en {
            format!("Diff captured ({line_count} lines); no explicit test output detected.")
        } else {
            format!("已捕获代码变更（{line_count} 行）；正文未包含显式测试结果。")
        }
    } else if is_en {
        "No explicit test or verification log mentioned.".to_string()
    } else {
        "未在交付文本中检测到明确的测试/构建验证记录。".to_string()
    };

    let mut risks = Vec::new();
    let looks_like_echo = raw_handoff.starts_with("You are executing Lokiro workflow task")
        || raw_handoff.len() < 30;
    if looks_like_echo {
        risks.push(if is_en {
            "Agent handoff summary appears incomplete or echoes task prompt."
        } else {
            "交付内容过短或疑似回显提示词，建议确认实际产出。"
        }
        .to_string());
    }
    if lower_all.contains("fail") || lower_all.contains("error") || lower_all.contains("panic") {
        risks.push(if is_en {
            "Failure or error keywords detected in payload."
        } else {
            "交付文本中出现失败/错误关键词，请重点核对。"
        }
        .to_string());
    }

    let (recommendation, reason) = if looks_like_echo || !risks.is_empty() {
        (
            "continue".to_string(),
            if is_en {
                "Recommend reviewing details or requesting a supplemental pass before final approval."
            } else {
                "建议补充具体验收/修改要求后继续推进，或核对原始详情。"
            }
            .to_string(),
        )
    } else {
        (
            "approve".to_string(),
            if is_en {
                "Deliverable summary is clear with no obvious blockers."
            } else {
                "交付结论清晰且未发现明显阻塞风险，可确认批准。"
            }
            .to_string(),
        )
    };

    (
        conclusion,
        highlights,
        verification,
        risks,
        recommendation,
        reason,
    )
}

fn parse_ai_summary_from_output(
    raw_output: &str,
    approval: &ApprovalRequest,
    language: &str,
    linked_task: Option<&TaskNode>,
    diff_summary: Option<&str>,
    provider: &str,
    model: &str,
    now_str: &str,
) -> ApprovalAiSummary {
    let (fb_conc, fb_high, fb_ver, fb_risk, fb_rec, fb_reason) =
        extract_fallback_fields(approval, language, linked_task, diff_summary);

    if let Some(json_slice) = extract_json_object_str(raw_output)
        && let Ok(v) = serde_json::from_str::<Value>(json_slice)
        && let Some(conc) = v
            .get("conclusion")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        let highlights = v
            .get("highlights")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
            })
            .filter(|v| !v.is_empty())
            .unwrap_or(fb_high);
        let verification = v
            .get("verification")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or(fb_ver);
        let risks = v
            .get("risks")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or(fb_risk);
        let recommendation = normalize_recommendation(v.get("recommendation").and_then(Value::as_str));
        let recommendation_reason = v
            .get("recommendation_reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or(fb_reason);
        return ApprovalAiSummary {
            conclusion: conc.to_string(),
            highlights,
            verification,
            risks,
            recommendation,
            recommendation_reason,
            provider: provider.to_string(),
            model: model.to_string(),
            generated_at: now_str.to_string(),
        };
    }

    let trimmed = raw_output.trim();
    let is_generic_conv_msg = trimmed.is_empty()
        || trimmed.starts_with("Antigravity conversation ")
        || trimmed.starts_with("You are summarizing ");
    ApprovalAiSummary {
        conclusion: if is_generic_conv_msg {
            fb_conc
        } else {
            truncate_chars(trimmed, 420)
        },
        highlights: fb_high,
        verification: fb_ver,
        risks: fb_risk,
        recommendation: fb_rec,
        recommendation_reason: fb_reason,
        provider: provider.to_string(),
        model: model.to_string(),
        generated_at: now_str.to_string(),
    }
}

/// Persists an externally submitted structured summary (e.g., from Antigravity conversation callback).
pub async fn submit_approval_summary(
    state: &AppState,
    approval_id: &str,
    input: SubmitApprovalSummaryInput,
) -> LokiroResult<(ApprovalRequest, ApprovalAiSummary)> {
    let conclusion = input.conclusion.trim();
    if conclusion.is_empty() {
        return Err(LokiroError::Validation(
            "summary conclusion cannot be empty".to_string(),
        ));
    }
    let summary = ApprovalAiSummary {
        conclusion: conclusion.to_string(),
        highlights: input
            .highlights
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        verification: input.verification.unwrap_or_default().trim().to_string(),
        risks: input
            .risks
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        recommendation: normalize_recommendation(input.recommendation.as_deref()),
        recommendation_reason: input
            .recommendation_reason
            .unwrap_or_default()
            .trim()
            .to_string(),
        provider: input
            .provider
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "antigravity".to_string()),
        model: input
            .model
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_ANTIGRAVITY_MODEL.to_string()),
        generated_at: Utc::now().to_rfc3339(),
    };
    let updated = state
        .store
        .update_approval_ai_summary(
            approval_id,
            serde_json::to_value(&summary).map_err(|e| LokiroError::Internal(e.to_string()))?,
        )
        .await?;
    Ok((updated, summary))
}

/// Summarizes an approval item using the selected/configured model (or fast local fallback when
/// running in mock/offline mode) and caches the result on `approvals.payload["ai_summary"]`.
pub async fn summarize_approval_with_model(
    state: &AppState,
    approval_id: &str,
    override_cfg: Option<&OrchestratorModelOverride>,
    language: Option<&str>,
    use_mock: bool,
) -> LokiroResult<(ApprovalRequest, ApprovalAiSummary)> {
    let started_at = Utc::now();
    let approval = state.store.get_approval(approval_id).await?;
    let workspace = state.store.get_workspace(&approval.workspace_id).await?;
    let workspace_root = Path::new(&workspace.root_path);
    let lang = language.unwrap_or("zh");

    let linked_task = if let Some(ref tid) = approval.task_id {
        state.store.get_task(tid).await.ok()
    } else {
        None
    };

    let run_step = if let (Some(rid), Some(tid)) = (&approval.run_id, &approval.task_id) {
        state
            .store
            .list_run_steps(rid)
            .await
            .ok()
            .and_then(|steps| steps.into_iter().find(|s| s.task_id == *tid))
    } else {
        None
    };

    let proposal_detail = if let Some(pid) = approval.payload.get("proposal_id").and_then(Value::as_str) {
        state.store.get_context_proposal(pid).await.ok()
    } else {
        None
    };

    let diff_summary = approval
        .payload
        .get("diff_summary")
        .and_then(Value::as_str)
        .or_else(|| run_step.as_ref().and_then(|s| s.diff_summary.as_deref()))
        .or_else(|| proposal_detail.as_ref().map(|p| p.diff_summary.as_str()));

    let synthetic_task = TaskNode {
        id: format!("summarize-{}", short_id(approval_id)),
        workspace_id: workspace.id.clone(),
        title: compact_readable_title(&approval.title, 36),
        description: String::new(),
        status: TaskStatus::Ready,
        priority: 0,
        isolation_mode: IsolationMode::SharedLock,
        approval_policy: ApprovalPolicy::None,
        discovery_policy: Default::default(),
        write_scope: Vec::new(),
        read_scope: Vec::new(),
        context_doc_ids: Vec::new(),
        assigned_agent_id: None,
        preferred_provider: override_cfg.and_then(|o| o.provider),
        created_by_type: TaskAuthorType::Human,
        created_by_id: "human_director".to_string(),
        parent_task_id: None,
        kanban_column: "ready".to_string(),
        position_x: 0.0,
        position_y: 0.0,
        version: 1,
        metadata: Value::Object(Default::default()),
        created_at: started_at,
        updated_at: started_at,
    };

    let effective_override = override_cfg.cloned().unwrap_or_default();

    let binding = resolve_live_binding(
        state,
        &workspace.id,
        workspace_root,
        &synthetic_task,
        Some(&effective_override),
    )
    .await;

    let now_str = Utc::now().to_rfc3339();
    if use_mock || binding.provider == AgentProvider::Mock || binding.adapter.is_none() {
        let model_label = if use_mock {
            "local-summarizer".to_string()
        } else {
            binding
                .model
                .clone()
                .unwrap_or_else(|| "local-fallback".to_string())
        };
        let summary = parse_ai_summary_from_output(
            "",
            &approval,
            lang,
            linked_task.as_ref(),
            diff_summary,
            if use_mock { "mock" } else { "local_fallback" },
            &model_label,
            &now_str,
        );
        let updated = state
            .store
            .update_approval_ai_summary(
                approval_id,
                serde_json::to_value(&summary).map_err(|e| LokiroError::Internal(e.to_string()))?,
            )
            .await?;
        return Ok((updated, summary));
    }

    let Some(adapter) = binding.adapter else {
        unreachable!("checked above")
    };

    let handoff_text = approval
        .payload
        .get("handoff_summary")
        .and_then(Value::as_str)
        .or_else(|| run_step.as_ref().and_then(|s| s.handoff_summary.as_deref()))
        .unwrap_or("");

    let lang_instruction = if lang.eq_ignore_ascii_case("en") {
        "Write all summary strings in concise, natural English."
    } else {
        "请使用简洁清晰的中文输出所有字段内容。"
    };
    let callback_note = if binding.transport == AgentTransport::AntigravityConversation {
        format!(
            "\nIMPORTANT (Antigravity Conversation Mode): `ConversationService` only preserves a short text summary, so if you have local HTTP access, POST your JSON object to `http://127.0.0.1:{}/api/v1/approvals/{approval_id}/summary` (`Content-Type: application/json`), AND return the final JSON or concise conclusion in your final response.",
            state.http_port
        )
    } else {
        String::new()
    };

    let static_system_prompt = format!(
        "You are reviewing a Lokiro Human-in-the-Loop approval item to give the Human Director a clear final conclusion.\n\
         {lang_instruction}\n\
         Do NOT modify repository files or run destructive commands.\n\n\
         Return STRICT JSON matching this schema:\n\
         {{\"conclusion\": \"1-2 sentence final conclusion\", \"highlights\": [\"key change 1\", \"key change 2\"], \"verification\": \"test/build status\", \"risks\": [\"any missing check or risk\"], \"recommendation\": \"approve|continue|reject\", \"recommendation_reason\": \"why\"}}"
    );

    let mut filtered_payload = approval.payload.clone();
    if let Some(obj) = filtered_payload.as_object_mut() {
        obj.remove("handoff_summary");
        obj.remove("diff_summary");
        obj.remove("ai_summary");
    }
    let raw_payload_section = if filtered_payload.is_null()
        || filtered_payload
            .as_object()
            .is_some_and(|m| m.is_empty())
    {
        String::new()
    } else {
        let pretty = serde_json::to_string_pretty(&filtered_payload)
            .map_err(|e| LokiroError::Internal(e.to_string()))?;
        format!("\n\n## Raw Payload\n{}", truncate_chars(&pretty, 2000))
    };

    let handoff_section = if handoff_text.trim().is_empty() {
        String::new()
    } else {
        format!(
            "\n\n## Handoff Summary\n{}",
            truncate_chars(handoff_text, 2500)
        )
    };
    let diff_section = match diff_summary.map(str::trim).filter(|s| !s.is_empty()) {
        Some(diff) => format!("\n\n## Diff Summary\n{}", truncate_chars(diff, 2000)),
        None => String::new(),
    };

    let prompt = format!(
        "## Approval Metadata\n\
         Approval ID: `{approval_id}`\n\
         Kind: `{:?}`\n\
         Title: {title}\n\
         Task: {task_title}\n\
         Agent: {agent_id}\n\n\
         ## Description\n\
         {desc}{handoff_section}{diff_section}{raw_payload_section}{callback_note}",
        approval.kind,
        title = approval.title,
        task_title = linked_task
            .as_ref()
            .map(|t| t.title.as_str())
            .unwrap_or("(none)"),
        agent_id = approval.agent_id.as_deref().unwrap_or("(none)"),
        desc = truncate_chars(&approval.description, 2500),
    );

    let (events_tx, _events_rx) = mpsc::channel(32);
    let step_id = format!("summarize-{}", short_id(approval_id));
    let model_hint = binding.model.clone();
    let mut summarize_meta = Value::Object(Default::default());
    let resolved_ws_root =
        enrich_workspace_exec_metadata(state, &mut summarize_meta, &workspace.id, workspace_root)
            .await;
    let prompt_for_usage = format!("{static_system_prompt}\n\n{prompt}");
    let ctx = ExecutionContext {
        workspace_id: workspace.id.clone(),
        run_id: approval.run_id.clone(),
        step_id: step_id.clone(),
        agent_id: "approval-summarizer".to_string(),
        task: synthetic_task,
        workspace_root: resolved_ws_root.clone(),
        working_dir: resolved_ws_root,
        mcp_server_url: None,
        prompt: prompt.clone(),
        system_prompt: Some(static_system_prompt),
        session_continuation: None,
        cache_key: Some(format!("lokiro:{}:approval-summary:{lang}", workspace.id)),
        conversation_history: Vec::new(),
        model: binding.model.clone(),
        effort: binding.effort,
        approval_handler: None,
        metadata: summarize_meta,
    };

    let outcome = adapter.execute(ctx, events_tx).await?;
    record_antigravity_project_outcome(
        state,
        &workspace.id,
        approval.run_id.as_deref(),
        approval.task_id.as_deref(),
        Some("approval-summarizer"),
        "approval_summary",
        &outcome,
    )
    .await;
    record_step_usage(
        state,
        &workspace.id,
        approval.run_id.as_deref(),
        approval.task_id.as_deref(),
        Some(&step_id),
        Some("approval-summarizer"),
        binding.provider,
        binding.transport,
        model_hint.as_deref(),
        "approval_summary",
        &prompt_for_usage,
        &outcome,
    )
    .await;

    // Check if live Antigravity agent already POSTed structured summary via /summary callback.
    let latest_approval = state.store.get_approval(approval_id).await?;
    if let Some(cb_val) = latest_approval.payload.get("ai_summary")
        && let Ok(mut cb_summary) = serde_json::from_value::<ApprovalAiSummary>(cb_val.clone())
        && let Ok(cb_ts) = chrono::DateTime::parse_from_rfc3339(&cb_summary.generated_at)
        && cb_ts.with_timezone(&Utc) >= started_at
    {
        if cb_summary.provider.is_empty() {
            cb_summary.provider = binding.provider.as_str().to_string();
        }
        if cb_summary.model.is_empty() {
            cb_summary.model = binding
                .model
                .clone()
                .unwrap_or_else(|| binding.provider.as_str().to_string());
        }
        return Ok((latest_approval, cb_summary));
    }

    let eff_model = outcome
        .raw_output
        .as_ref()
        .and_then(|v| {
            v.get("effective_model")
                .or_else(|| v.get("resolved_model"))
                .and_then(Value::as_str)
        })
        .map(ToString::to_string)
        .or(binding.model)
        .unwrap_or_else(|| binding.provider.as_str().to_string());

    let summary = parse_ai_summary_from_output(
        &outcome.summary,
        &approval,
        lang,
        linked_task.as_ref(),
        diff_summary,
        binding.provider.as_str(),
        &eff_model,
        &Utc::now().to_rfc3339(),
    );

    let updated = state
        .store
        .update_approval_ai_summary(
            approval_id,
            serde_json::to_value(&summary).map_err(|e| LokiroError::Internal(e.to_string()))?,
        )
        .await?;
    Ok((updated, summary))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GenerateTaskTitleOutcome {
    pub title: String,
    pub description: String,
    pub generated_by: String,
    pub compacted: bool,
}

fn merge_preserved_description(raw_text: &str, existing_desc: &str, final_title: &str) -> String {
    let trimmed_text = raw_text.trim();
    let trimmed_desc = existing_desc.trim();
    if final_title.trim() == trimmed_text {
        return trimmed_desc.to_string();
    }
    if trimmed_desc.is_empty() {
        trimmed_text.to_string()
    } else if trimmed_desc.contains(trimmed_text) {
        trimmed_desc.to_string()
    } else {
        format!("{trimmed_text}\n\n{trimmed_desc}")
    }
}

fn parse_generated_title_from_model_text(raw_output: &str) -> Option<String> {
    let trimmed = raw_output.trim();
    if trimmed.is_empty() {
        return None;
    }
    // 1. Try JSON object extraction (`{"title": "..."}`), optionally inside markdown code fences.
    let mut candidates_to_parse = vec![trimmed.to_string()];
    if let Some(start) = trimmed.find('{')
        && let Some(end) = trimmed.rfind('}')
        && end > start
    {
        candidates_to_parse.push(trimmed[start..=end].to_string());
    }
    for json_str in candidates_to_parse {
        if let Ok(val) = serde_json::from_str::<Value>(&json_str)
            && let Some(t) = val.get("title").and_then(Value::as_str)
        {
            let compact = compact_readable_title(t, 44);
            if let Some(valid) = validate_generated_title_candidate(&compact) {
                return Some(valid);
            }
        }
    }
    // 2. Fallback to first non-empty non-fence line.
    for line in trimmed.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with("```") || l.starts_with('{') || l.starts_with('}') {
            continue;
        }
        let cleaned = l
            .strip_prefix("Title:")
            .or_else(|| l.strip_prefix("title:"))
            .or_else(|| l.strip_prefix("标题："))
            .or_else(|| l.strip_prefix("标题:"))
            .unwrap_or(l)
            .trim();
        let compact = compact_readable_title(cleaned, 44);
        if let Some(valid) = validate_generated_title_candidate(&compact) {
            return Some(valid);
        }
    }
    None
}

/// Generates a concise, readable task title from a verbose user prompt or requirement text,
/// reusing the workspace's live model binding pipeline (preferring lightweight models) with an
/// instant deterministic local compaction fallback in mock/offline environments.
pub async fn generate_concise_task_title(
    state: &AppState,
    workspace_id: &str,
    raw_text: &str,
    description: Option<&str>,
    language: Option<&str>,
    override_cfg: Option<&OrchestratorModelOverride>,
    use_mock: bool,
) -> LokiroResult<GenerateTaskTitleOutcome> {
    let workspace = state.store.get_workspace(workspace_id).await?;
    let trimmed_text = raw_text.trim();
    if trimmed_text.is_empty() {
        return Err(LokiroError::Validation("text must not be empty".into()));
    }
    let trimmed_desc = description.map(str::trim).unwrap_or("");
    let local_title = compact_readable_title(trimmed_text, 40);

    if use_mock {
        let merged_desc = merge_preserved_description(trimmed_text, trimmed_desc, &local_title);
        return Ok(GenerateTaskTitleOutcome {
            compacted: local_title != trimmed_text,
            title: local_title,
            description: merged_desc,
            generated_by: "local_compactor".to_string(),
        });
    }

    let workspace_root = Path::new(&workspace.root_path);
    let started_at = Utc::now();
    let synthetic_id = format!("gen-title-{}", short_id(&Uuid::new_v4().to_string()));
    let synthetic_task = TaskNode {
        id: synthetic_id.clone(),
        workspace_id: workspace.id.clone(),
        title: local_title.clone(),
        description: String::new(),
        status: TaskStatus::Ready,
        priority: 0,
        isolation_mode: IsolationMode::ReadOnly,
        approval_policy: ApprovalPolicy::None,
        discovery_policy: Default::default(),
        write_scope: Vec::new(),
        read_scope: Vec::new(),
        context_doc_ids: Vec::new(),
        assigned_agent_id: None,
        preferred_provider: override_cfg.and_then(|o| o.provider),
        created_by_type: TaskAuthorType::Human,
        created_by_id: "human_director".to_string(),
        parent_task_id: None,
        kanban_column: "ready".to_string(),
        position_x: 0.0,
        position_y: 0.0,
        version: 1,
        metadata: Value::Object(Default::default()),
        created_at: started_at,
        updated_at: started_at,
    };

    let mut effective_override = override_cfg.cloned().unwrap_or_default();
    if effective_override.model.is_none() && effective_override.effort.is_none() {
        effective_override.effort = Some(ReasoningEffort::Minimal);
    }

    let binding = resolve_live_binding(
        state,
        &workspace.id,
        workspace_root,
        &synthetic_task,
        Some(&effective_override),
    )
    .await;

    if binding.provider == AgentProvider::Mock || binding.adapter.is_none() {
        let merged_desc = merge_preserved_description(trimmed_text, trimmed_desc, &local_title);
        return Ok(GenerateTaskTitleOutcome {
            compacted: local_title != trimmed_text,
            title: local_title,
            description: merged_desc,
            generated_by: "local_fallback".to_string(),
        });
    }

    let Some(adapter) = binding.adapter else {
        unreachable!("checked above");
    };

    let lang_hint = match language.map(str::trim) {
        Some(l) if l.eq_ignore_ascii_case("en") => "Write the title in concise natural English (<= 48 chars).",
        Some(l) if l.eq_ignore_ascii_case("zh") => "请使用简洁自然的中文标题（不超过 18 个汉字）。",
        _ => "Match the language of the input text (Chinese <= 18 chars, English <= 48 chars).",
    };
    let system_prompt = format!(
        "You distill verbose software engineering task requests into a single concise, scannable title.\n\
         {lang_hint}\n\
         Rules:\n\
         - Use a crisp verb-object phrase summarizing the core objective.\n\
         - No prefixes (no '[ws]', no 'Lokiro:', no quotes, no numbering).\n\
         - Do NOT modify any files or run any tools.\n\
         - Reply with STRICT JSON only: {{\"title\": \"...\"}}"
    );
    let prompt = if trimmed_desc.is_empty() {
        format!("Requirement:\n{}", truncate_chars(trimmed_text, 1500))
    } else {
        format!(
            "Requirement:\n{}\n\nAdditional Context:\n{}",
            truncate_chars(trimmed_text, 1200),
            truncate_chars(trimmed_desc, 1200)
        )
    };

    let (events_tx, _events_rx) = mpsc::channel(16);
    let model_hint = binding.model.clone();
    let mut title_meta = Value::Object(Default::default());
    let resolved_ws_root =
        enrich_workspace_exec_metadata(state, &mut title_meta, &workspace.id, workspace_root).await;
    let prompt_for_usage = format!("{system_prompt}\n\n{prompt}");
    let ctx = ExecutionContext {
        workspace_id: workspace.id.clone(),
        run_id: None,
        step_id: synthetic_id.clone(),
        agent_id: "title-generator".to_string(),
        task: synthetic_task,
        workspace_root: resolved_ws_root.clone(),
        working_dir: resolved_ws_root,
        mcp_server_url: None,
        prompt,
        system_prompt: Some(system_prompt),
        session_continuation: None,
        cache_key: Some(format!("lokiro:{}:title-gen", workspace.id)),
        conversation_history: Vec::new(),
        model: binding.model.clone(),
        effort: binding.effort,
        approval_handler: None,
        metadata: title_meta,
    };

    match adapter.execute(ctx, events_tx).await {
        Ok(outcome) => {
            record_antigravity_project_outcome(
                state,
                &workspace.id,
                None,
                None,
                Some("title-generator"),
                "title_generation",
                &outcome,
            )
            .await;
            let eff_model = outcome
                .raw_output
                .as_ref()
                .and_then(|v| {
                    v.get("effective_model")
                        .or_else(|| v.get("resolved_model"))
                        .and_then(Value::as_str)
                })
                .map(ToString::to_string)
                .or(model_hint)
                .unwrap_or_else(|| binding.provider.as_str().to_string());
            record_step_usage(
                state,
                &workspace.id,
                None,
                None,
                Some(&synthetic_id),
                Some("title-generator"),
                binding.provider,
                binding.transport,
                Some(&eff_model),
                "title_generation",
                &prompt_for_usage,
                &outcome,
            )
            .await;

            let assistant_text = outcome
                .raw_output
                .as_ref()
                .and_then(|v| v.get("assistant_text"))
                .and_then(Value::as_str);

            let parsed_title = assistant_text
                .and_then(parse_generated_title_from_model_text)
                .or_else(|| parse_generated_title_from_model_text(&outcome.summary))
                .or_else(|| extract_generated_title_from_outcome(&outcome));

            if let Some(model_title) = parsed_title {
                let merged_desc =
                    merge_preserved_description(trimmed_text, trimmed_desc, &model_title);
                Ok(GenerateTaskTitleOutcome {
                    compacted: model_title != trimmed_text,
                    title: model_title,
                    description: merged_desc,
                    generated_by: format!("{}:{}", binding.provider.as_str(), eff_model),
                })
            } else {
                let merged_desc =
                    merge_preserved_description(trimmed_text, trimmed_desc, &local_title);
                Ok(GenerateTaskTitleOutcome {
                    compacted: local_title != trimmed_text,
                    title: local_title,
                    description: merged_desc,
                    generated_by: "local_fallback".to_string(),
                })
            }
        }
        Err(_) => {
            let merged_desc = merge_preserved_description(trimmed_text, trimmed_desc, &local_title);
            Ok(GenerateTaskTitleOutcome {
                compacted: local_title != trimmed_text,
                title: local_title,
                description: merged_desc,
                generated_by: "local_fallback".to_string(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{MAX_CONCURRENT_CONFLICT_RESOLUTIONS, MAX_HANDLED_APPROVALS};
    use lokiro_core::{Workspace, compile_workflow};
    use lokiro_runtime::ConflictedFileInfo;
    use std::path::PathBuf;

    fn sample_task_node(id: &str, ws_id: &str, title: &str) -> TaskNode {
        let now = Utc::now();
        TaskNode {
            id: id.to_string(),
            workspace_id: ws_id.to_string(),
            title: title.to_string(),
            description: "unit test task".to_string(),
            status: TaskStatus::Ready,
            priority: 10,
            isolation_mode: IsolationMode::GitWorktree,
            approval_policy: ApprovalPolicy::None,
            discovery_policy: Default::default(),
            write_scope: vec!["src/**".to_string()],
            read_scope: vec![],
            context_doc_ids: vec![],
            assigned_agent_id: None,
            preferred_provider: None,
            created_by_type: TaskAuthorType::Human,
            created_by_id: "human_director".to_string(),
            parent_task_id: None,
            kanban_column: "ready".to_string(),
            position_x: 0.0,
            position_y: 0.0,
            version: 1,
            metadata: json!({}),
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn resolve_conflict_markers_combined_dedup_semantics_and_linear_perf() {
        // 1. Cross-block preservation: lines appearing before the conflict (e.g. `return Ok(());`
        //    and `earlier_only();`) must NOT be falsely dropped from `ours`; only lines identical
        //    to current `theirs` within the same conflict block are deduplicated.
        let raw = "\
fn earlier() -> Result<(), ()> {
    earlier_only();
    return Ok(());
}
<<<<<<< HEAD
    shared_in_block();
    earlier_only();
    return Ok(());
=======
    shared_in_block();
    theirs_only();
>>>>>>> main
";
        let resolved = resolve_conflict_markers_combined(raw).expect("valid conflict markers");
        assert!(resolved.contains("theirs_only();"));
        assert_eq!(
            resolved.matches("shared_in_block();").count(),
            1,
            "duplicate line inside the same conflict block should be deduplicated once"
        );
        assert_eq!(
            resolved.matches("return Ok(());").count(),
            2,
            "line appearing in an earlier unrelated block must NOT be dropped from ours: {resolved}"
        );
        assert_eq!(
            resolved.matches("earlier_only();").count(),
            2,
            "lines from earlier blocks must not suppress matching lines in ours: {resolved}"
        );
        assert!(!resolved.contains("<<<<<<<"));
        assert!(!resolved.contains("======="));
        assert!(!resolved.contains(">>>>>>>"));

        // 2. Malformed markers are rejected cleanly.
        assert!(resolve_conflict_markers_combined("<<<<<<< HEAD\nno closing").is_none());
        assert!(resolve_conflict_markers_combined("stray\n=======\nline\n").is_none());
        assert!(resolve_conflict_markers_combined("<<<<<<< A\n<<<<<<< B\n=======\n>>>>>>> C\n").is_none());

        // 3. Large input performance check (20,000+ lines with a 10,000-line conflict block).
        let mut big = String::with_capacity(600_000);
        for i in 0..10_000 {
            big.push_str(&format!("prefix_line_{i}\n"));
        }
        big.push_str("<<<<<<< HEAD\n");
        for i in 0..5_000 {
            big.push_str(&format!("ours_line_{i}\n"));
        }
        big.push_str("shared_hunk_line\n");
        big.push_str("=======\n");
        for i in 0..5_000 {
            big.push_str(&format!("theirs_line_{i}\n"));
        }
        big.push_str("shared_hunk_line\n");
        big.push_str(">>>>>>> main\n");

        let started = std::time::Instant::now();
        let big_resolved = resolve_conflict_markers_combined(&big).expect("resolve big conflict");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "O(N) conflict merge took too long: {:?}",
            started.elapsed()
        );
        assert_eq!(big_resolved.matches("shared_hunk_line").count(), 1);
        assert!(big_resolved.contains("ours_line_4999"));
        assert!(big_resolved.contains("theirs_line_4999"));
        assert!(!big_resolved.contains("<<<<<<<"));
    }

    #[test]
    fn bounded_conflict_transcript_caps_messages_bytes_and_preserves_utf8() {
        let now = Utc::now();
        let mut msgs = Vec::new();
        for i in 1..=30 {
            msgs.push(DiscussionMessage {
                id: format!("m-{i}"),
                channel_id: "ch-1".to_string(),
                workspace_id: "ws-1".to_string(),
                sender_id: format!("agent-{i}"),
                sender_name: format!("Agent{i}"),
                sender_type: SenderType::Agent,
                task_id: None,
                content: format!("消息{i:02}-{}", "中文约束内容测试".repeat(200)),
                reply_to_id: None,
                created_at: now,
            });
        }

        let transcript = format_bounded_conflict_transcript(
            &msgs,
            CONFLICT_TRANSCRIPT_MAX_MESSAGES,
            CONFLICT_TRANSCRIPT_MAX_TOTAL_BYTES,
            CONFLICT_TRANSCRIPT_MAX_MSG_BYTES,
        );
        assert!(
            transcript.len() <= CONFLICT_TRANSCRIPT_MAX_TOTAL_BYTES,
            "transcript exceeded 12 KiB: {} bytes",
            transcript.len()
        );
        assert!(transcript.contains("消息30-"), "must keep newest message");
        assert!(!transcript.contains("消息01-"), "must drop oldest messages");
        assert!(transcript.contains("... [truncated]"));
        assert!(transcript.lines().count() <= CONFLICT_TRANSCRIPT_MAX_MESSAGES);

        // Single huge message exceeding total budget still fits cleanly within max_total_bytes.
        let single_huge = vec![DiscussionMessage {
            id: "huge".to_string(),
            channel_id: "ch-1".to_string(),
            workspace_id: "ws-1".to_string(),
            sender_id: "ag".to_string(),
            sender_name: "HugeAgent".to_string(),
            sender_type: SenderType::Agent,
            task_id: None,
            content: "超大消息内容".repeat(5000),
            reply_to_id: None,
            created_at: now,
        }];
        let clipped = format_bounded_conflict_transcript(&single_huge, 12, 1024, 2048);
        assert!(clipped.len() <= 1024);
        assert!(clipped.ends_with("... [truncated]"));
    }

    #[test]
    fn synthesize_counterparty_advisory_uses_handoff_or_diff_only_when_present() {
        let task = sample_task_node("t-cp", "ws-1", "Counterparty Task");
        let files = vec!["src/lib.rs".to_string()];

        assert!(
            synthesize_counterparty_advisory_from_step(&task, "ag-cp", &files, None, None, None)
                .is_none()
        );
        assert!(
            synthesize_counterparty_advisory_from_step(
                &task,
                "ag-cp",
                &files,
                Some("   "),
                Some("\n"),
                Some("human hint")
            )
            .is_none()
        );

        let advisory = synthesize_counterparty_advisory_from_step(
            &task,
            "ag-cp",
            &files,
            Some("Keep validation check in parse()"),
            Some("diff --git a/src/lib.rs b/src/lib.rs"),
            Some("Prefer strict validation"),
        )
        .expect("should synthesize structured advisory");
        assert!(advisory.contains("Structured Preservation Constraints"));
        assert!(advisory.contains("Keep validation check in parse()"));
        assert!(advisory.contains("diff --git a/src/lib.rs"));
        assert!(advisory.contains("Prefer strict validation"));
    }

    #[tokio::test]
    async fn identify_counterparty_and_agent_find_latest_events_past_oldest_300() {
        let store = lokiro_store::Store::in_memory().await.unwrap();
        let now = Utc::now();
        store
            .create_workspace(Workspace {
                id: "ws-tl".to_string(),
                name: "Timeline WS".to_string(),
                root_path: "/tmp/ws-tl".to_string(),
                description: None,
                default_isolation: IsolationMode::GitWorktree,
                antigravity_project_id: None,
                created_at: now,
                updated_at: now,
            })
            .await
            .unwrap();

        let t_old = store
            .create_task(sample_task_node("t-old", "ws-tl", "Old Task"))
            .await
            .unwrap();
        let t_latest = store
            .create_task(sample_task_node("t-latest", "ws-tl", "Latest CP Task"))
            .await
            .unwrap();
        let t_inc = store
            .create_task(sample_task_node("t-inc", "ws-tl", "Incoming Task"))
            .await
            .unwrap();

        let plan = compile_workflow(
            &[t_old.clone(), t_latest.clone(), t_inc.clone()],
            &[],
            &[t_old.id.clone(), t_latest.id.clone(), t_inc.id.clone()],
            &CompileOptions {
                entry_task_ids: vec![t_old.id.clone(), t_latest.id.clone(), t_inc.id.clone()],
                max_parallel_per_wave: None,
                include_pinned_context: true,
            },
        )
        .unwrap();
        let (run, _, _) = store
            .start_run("ws-tl", plan, "human_director")
            .await
            .unwrap();

        // Emit 310 older `worktree.merged` events so naive `list_timeline(..., Some(300))` ASC would miss #311.
        for i in 0..310 {
            store
                .append_audit_event(
                    "ws-tl",
                    Some(&run.id),
                    Some(&t_old.id),
                    Some("ag-old"),
                    "worktree.merged",
                    "system",
                    json!({
                        "merge_sha": format!("old-sha-{i:04}"),
                        "changed_files": ["unrelated.rs"],
                    }),
                )
                .await
                .unwrap();
        }

        // Emit latest task.claimed + worktree.merged past event #310.
        store
            .append_audit_event(
                "ws-tl",
                Some(&run.id),
                Some(&t_latest.id),
                Some("ag-latest-cp"),
                "task.claimed",
                "agent:ag-latest-cp",
                json!({}),
            )
            .await
            .unwrap();
        store
            .append_audit_event(
                "ws-tl",
                Some(&run.id),
                Some(&t_latest.id),
                None,
                "worktree.merged",
                "system",
                json!({
                    "merge_sha": "sha-latest-311",
                    "changed_files": ["src/shared.rs"],
                }),
            )
            .await
            .unwrap();

        let details = MergeConflictDetails {
            branch: "lokiro/r/inc".to_string(),
            target_branch: "main".to_string(),
            merge_base_sha: None,
            target_head_sha: Some("sha-latest-311".to_string()),
            branch_head_sha: None,
            conflicted_files: vec![ConflictedFileInfo {
                path: "src/shared.rs".to_string(),
                target_commits: vec!["sha-latest-311".to_string()],
                conflict_excerpt: String::new(),
            }],
            raw_output: String::new(),
        };

        let found = identify_conflicting_counterparty(
            &store,
            "ws-tl",
            &run.id,
            &t_inc.id,
            &details,
        )
        .await
        .expect("should identify latest counterparty beyond 300 older events");

        assert_eq!(found.0, t_latest.id);
        assert_eq!(found.1.as_deref(), Some("ag-latest-cp"));
        assert_eq!(found.2.as_deref(), Some("sha-latest-311"));
    }

    #[tokio::test]
    async fn in_flight_conflict_guard_key_matches_recover_run_and_caches_prune() {
        let store = lokiro_store::Store::in_memory().await.unwrap();
        let (state, _rx) = AppState::new(store);
        assert_eq!(
            state.conflict_resolution_semaphore.available_permits(),
            MAX_CONCURRENT_CONFLICT_RESOLUTIONS
        );

        let now = Utc::now();
        state
            .store
            .create_workspace(Workspace {
                id: "ws-rec".to_string(),
                name: "Recovery WS".to_string(),
                root_path: "/tmp/ws-rec".to_string(),
                description: None,
                default_isolation: IsolationMode::GitWorktree,
                antigravity_project_id: None,
                created_at: now,
                updated_at: now,
            })
            .await
            .unwrap();
        let task = state
            .store
            .create_task(sample_task_node("t-rec", "ws-rec", "Conflict Task"))
            .await
            .unwrap();
        let plan = compile_workflow(
            std::slice::from_ref(&task),
            &[],
            std::slice::from_ref(&task.id),
            &CompileOptions {
                entry_task_ids: vec![task.id.clone()],
                max_parallel_per_wave: None,
                include_pinned_context: true,
            },
        )
        .unwrap();
        let (run, _, _) = state
            .store
            .start_run("ws-rec", plan, "human_director")
            .await
            .unwrap();

        let conflict_id = "conf-active-1".to_string();
        state
            .store
            .upsert_worktree_merge_conflict(WorktreeMergeConflictRecord {
                id: conflict_id.clone(),
                workspace_id: "ws-rec".to_string(),
                run_id: run.id.clone(),
                incoming_task_id: task.id.clone(),
                incoming_agent_id: Some("ag-1".to_string()),
                counterparty_task_id: None,
                counterparty_agent_id: None,
                branch: "lokiro/r/t".to_string(),
                target_branch: "main".to_string(),
                worktree_path: "/tmp/wt/t".to_string(),
                conflicted_files: vec!["src/lib.rs".to_string()],
                conflict_channel_id: None,
                status: WorktreeConflictStatus::Resolving,
                rounds_attempted: 1,
                resolved_merge_sha: None,
                resolution_summary: None,
                last_error: None,
                created_at: now,
                updated_at: now,
                resolved_at: None,
            })
            .await
            .unwrap();

        // Mark conflict as actively in flight using canonical guard key.
        let guard_key = AppState::conflict_guard_key(&run.id, &task.id);
        state
            .in_flight_conflicts
            .lock()
            .await
            .insert(guard_key.clone());

        recover_run(&state, &run.id).await.unwrap();
        let still_resolving = state
            .store
            .get_worktree_merge_conflict(&conflict_id)
            .await
            .unwrap();
        assert_eq!(
            still_resolving.status,
            WorktreeConflictStatus::Resolving,
            "active in-flight conflict must NOT be downgraded to Escalated by recover_run"
        );

        // Once no longer in flight, recover_run escalates the interrupted conflict for retry.
        state.in_flight_conflicts.lock().await.remove(&guard_key);
        recover_run(&state, &run.id).await.unwrap();
        let escalated = state
            .store
            .get_worktree_merge_conflict(&conflict_id)
            .await
            .unwrap();
        assert_eq!(escalated.status, WorktreeConflictStatus::Escalated);

        // Verify AppState cache pruning cleans idle locks while keeping active ones and caps handled_approvals.
        let active_repo_lock = state.repo_lock(PathBuf::from("/tmp/active-repo")).await;
        let _idle_repo_lock = state.repo_lock(PathBuf::from("/tmp/idle-repo")).await;
        drop(_idle_repo_lock);

        let active_sess_lock = state
            .parent_session_lock("run-1".to_string(), "p-active".to_string())
            .await;
        let _idle_sess_lock = state
            .parent_session_lock("run-1".to_string(), "p-idle".to_string())
            .await;
        drop(_idle_sess_lock);

        for i in 0..(MAX_HANDLED_APPROVALS + 50) {
            assert!(state.mark_approval_handled(&format!("app-{i}")).await);
        }
        state.prune_idle_caches().await;

        assert_eq!(state.git_repo_locks.lock().await.len(), 1);
        assert_eq!(state.parent_session_locks.lock().await.len(), 1);
        assert_eq!(
            state.handled_approvals.lock().await.len(),
            MAX_HANDLED_APPROVALS
        );
        // Oldest approvals evicted; newest retained.
        assert!(!state.handled_approvals.lock().await.contains("app-0"));
        assert!(
            state
                .handled_approvals
                .lock()
                .await
                .contains(&format!("app-{}", MAX_HANDLED_APPROVALS + 49))
        );
        drop(active_repo_lock);
        drop(active_sess_lock);
    }

    #[tokio::test]
    async fn shared_group_event_relay_skips_in_review_and_done_siblings() {
        let store = lokiro_store::Store::in_memory().await.unwrap();
        let now = Utc::now();
        store
            .create_workspace(Workspace {
                id: "ws-shared-relay".to_string(),
                name: "Shared Relay WS".to_string(),
                root_path: "/tmp/ws-shared-relay".to_string(),
                description: None,
                default_isolation: IsolationMode::GitWorktree,
                antigravity_project_id: None,
                created_at: now,
                updated_at: now,
            })
            .await
            .unwrap();

        let make_node = |id: &str, status: TaskStatus, parent: Option<&str>| TaskNode {
            id: id.to_string(),
            workspace_id: "ws-shared-relay".to_string(),
            title: id.to_string(),
            description: String::new(),
            status,
            priority: 1,
            isolation_mode: IsolationMode::GitWorktree,
            approval_policy: ApprovalPolicy::OnComplete,
            discovery_policy: lokiro_core::DiscoveryPolicy::default(),
            write_scope: vec![],
            read_scope: vec![],
            context_doc_ids: vec![],
            assigned_agent_id: None,
            preferred_provider: Some(AgentProvider::Antigravity),
            created_by_type: if parent.is_none() {
                TaskAuthorType::Human
            } else {
                TaskAuthorType::Agent
            },
            created_by_id: if parent.is_none() {
                "human_director".to_string()
            } else {
                "agent".to_string()
            },
            parent_task_id: parent.map(ToString::to_string),
            kanban_column: status.as_str().to_string(),
            position_x: 0.0,
            position_y: 0.0,
            version: 1,
            metadata: json!({}),
            created_at: now,
            updated_at: now,
        };

        let parent = store
            .create_task(make_node("p-shared", TaskStatus::Blocked, None))
            .await
            .unwrap();
        let c_done = store
            .create_task(make_node("c-done", TaskStatus::Done, Some(&parent.id)))
            .await
            .unwrap();
        let c_review = store
            .create_task(make_node("c-review", TaskStatus::InReview, Some(&parent.id)))
            .await
            .unwrap();
        let c_running = store
            .create_task(make_node("c-running", TaskStatus::Running, Some(&parent.id)))
            .await
            .unwrap();

        let edges = vec![
            TaskEdge {
                id: "e-p-done".to_string(),
                workspace_id: "ws-shared-relay".to_string(),
                from_task_id: parent.id.clone(),
                to_task_id: c_done.id.clone(),
                kind: EdgeKind::HardDependency,
                condition: None,
                created_at: now,
            },
            TaskEdge {
                id: "e-p-review".to_string(),
                workspace_id: "ws-shared-relay".to_string(),
                from_task_id: parent.id.clone(),
                to_task_id: c_review.id.clone(),
                kind: EdgeKind::HardDependency,
                condition: None,
                created_at: now,
            },
            TaskEdge {
                id: "e-p-running".to_string(),
                workspace_id: "ws-shared-relay".to_string(),
                from_task_id: parent.id.clone(),
                to_task_id: c_running.id.clone(),
                kind: EdgeKind::HardDependency,
                condition: None,
                created_at: now,
            },
        ];
        let plan = lokiro_core::compile_workflow(
            &[parent.clone(), c_done.clone(), c_review.clone(), c_running.clone()],
            &edges,
            &[],
            &CompileOptions {
                entry_task_ids: vec![parent.id.clone()],
                max_parallel_per_wave: None,
                include_pinned_context: false,
            },
        )
        .unwrap();
        assert!(is_parent_rollup_task(
            &plan,
            &parent,
            &[parent.clone(), c_done.clone(), c_review.clone(), c_running.clone()]
        ));
        assert!(!is_parent_rollup_task(
            &plan,
            &c_running,
            &[parent.clone(), c_done.clone(), c_review.clone(), c_running.clone()]
        ));

        let (events_tx, events_rx) = mpsc::channel(16);
        let shared_tel = Arc::new(tokio::sync::Mutex::new(RuntimeTelemetryState::new(
            resolve_model_telemetry(
                AgentProvider::Antigravity,
                AgentTransport::AntigravityConversation,
                None,
                None,
            ),
        )));
        let handle = spawn_shared_group_event_relay(
            store.clone(),
            "ws-shared-relay".to_string(),
            "run-shared-1".to_string(),
            parent.id.clone(),
            vec![
                (c_done.id.clone(), "ag-done".to_string()),
                (c_review.id.clone(), "ag-review".to_string()),
                (c_running.id.clone(), "ag-running".to_string()),
            ],
            TelemetryRelayContext {
                transport: AgentTransport::AntigravityConversation,
                shared: shared_tel,
                sync_agent_metadata: false,
                job_ids: vec![],
            },
            events_rx,
        );

        events_tx
            .send(AdapterEvent::Progress {
                step_id: "step-shared-1".to_string(),
                percent: Some(50),
                message: "Sibling still executing".to_string(),
            })
            .await
            .unwrap();
        events_tx
            .send(AdapterEvent::ConversationState {
                step_id: "step-shared-1".to_string(),
                conversation_id: "conv-shared-1".to_string(),
                provider: AgentProvider::Antigravity,
                model: Some("gemini-pro".to_string()),
                run_state: "RUN_STATE_RUNNING".to_string(),
                summary: Some("Working on c-running".to_string()),
            })
            .await
            .unwrap();
        drop(events_tx);
        handle.await.unwrap();

        let timeline = store
            .list_timeline("ws-shared-relay", None, None, None, Some(100))
            .await
            .unwrap();
        let has_event_for = |tid: &str, et: &str| {
            timeline
                .iter()
                .any(|ev| ev.task_id.as_deref() == Some(tid) && ev.event_type == et)
        };

        assert!(has_event_for("c-running", "task.progress"));
        assert!(has_event_for("c-running", "task.conversation_state"));
        assert!(
            !has_event_for("c-done", "task.progress")
                && !has_event_for("c-done", "task.conversation_state"),
            "done sibling must not be overwritten by shared group events"
        );
        assert!(
            !has_event_for("c-review", "task.progress")
                && !has_event_for("c-review", "task.conversation_state"),
            "in_review sibling must not be overwritten by shared group events"
        );
    }

    #[tokio::test]
    async fn enrich_workspace_exec_metadata_and_auto_writeback_project_id() {
        let store = lokiro_store::Store::in_memory().await.unwrap();
        let (state, _rx) = AppState::new(store);
        *state.antigravity_session_override.write().await =
            Some(crate::state::AntigravitySessionOverride {
                ls_base_url: None,
                csrf_token: None,
                host_project_id: Some("proj-lokiro-host".to_string()),
                host_workspace_root: Some(r"D:\Users\Desktop\home\code\coding_space\lokiro".to_string()),
            });

        let now = Utc::now();
        state
            .store
            .create_workspace(Workspace {
                id: "ws-beluga".to_string(),
                name: "beluga-claw".to_string(),
                root_path: r"D:\Users\Desktop\home\code\coding_space".to_string(),
                description: None,
                default_isolation: IsolationMode::GitWorktree,
                antigravity_project_id: None,
                created_at: now,
                updated_at: now,
            })
            .await
            .unwrap();

        // Connector profile fallback when workspace.antigravity_project_id is None
        state
            .store
            .create_connector_profile(lokiro_core::ConnectorProfile {
                id: "prof-agy-1".to_string(),
                workspace_id: "ws-beluga".to_string(),
                name: "AGY Beluga".to_string(),
                provider: AgentProvider::Antigravity,
                transport: AgentTransport::AntigravityConversation,
                model: None,
                effort: None,
                roles: vec![],
                mcp_server_name: "lokiro".to_string(),
                custom_mcp_url: None,
                extra_config: json!({ "antigravity_project_id": "proj-from-profile" }),
                enabled: true,
                created_at: now,
                updated_at: now,
            })
            .await
            .unwrap();

        let mut meta = json!({});
        let resolved = enrich_workspace_exec_metadata(
            &state,
            &mut meta,
            "ws-beluga",
            Path::new(r"D:\Users\Desktop\home\code\coding_space"),
        )
        .await;
        assert_eq!(resolved, PathBuf::from("D:/Users/Desktop/home/code/coding_space"));
        assert_eq!(meta["workspace_name"], "beluga-claw");
        assert_eq!(meta["workspace_root"], "D:/Users/Desktop/home/code/coding_space");
        assert_eq!(
            meta["host_workspace_root"],
            "D:/Users/Desktop/home/code/coding_space/lokiro"
        );
        assert_eq!(meta["antigravity_project_id"], "proj-from-profile");

        // Record auto-resolved LS match outcome -> writes back to workspaces.antigravity_project_id
        let outcome = lokiro_runtime::ExecutionOutcome {
            step_id: "step-1".to_string(),
            summary: "Done".to_string(),
            changed_files: vec![],
            raw_output: Some(json!({
                "conversation_id": "conv-auto-1",
                "project_id": "proj-beluga-ls",
                "project_resolution_source": "ls_project_match",
                "returned_project_id": "proj-beluga-ls",
                "project_mismatch": false,
                "workspace_root": "D:/Users/Desktop/home/code/coding_space",
                "host_workspace_root": "D:/Users/Desktop/home/code/coding_space/lokiro",
            })),
            usage: None,
            completed_at: Utc::now(),
        };
        record_antigravity_project_outcome(
            &state,
            "ws-beluga",
            None,
            None,
            Some("ag-1"),
            "executing",
            &outcome,
        )
        .await;

        let updated_ws = state.store.get_workspace("ws-beluga").await.unwrap();
        assert_eq!(
            updated_ws.antigravity_project_id.as_deref(),
            Some("proj-beluga-ls")
        );

        // Now workspace.antigravity_project_id takes priority over profile fallback
        let mut meta2 = json!({});
        let _ = enrich_workspace_exec_metadata(
            &state,
            &mut meta2,
            "ws-beluga",
            Path::new(r"D:\Users\Desktop\home\code\coding_space"),
        )
        .await;
        assert_eq!(meta2["antigravity_project_id"], "proj-beluga-ls");

        // Verify audit events were recorded
        let timeline = state
            .store
            .list_timeline("ws-beluga", None, None, None, Some(50))
            .await
            .unwrap();
        assert!(
            timeline
                .iter()
                .any(|ev| ev.event_type == "antigravity.project_resolved")
        );
        assert!(
            timeline
                .iter()
                .any(|ev| ev.event_type == "workspace.antigravity_project_bound")
        );
    }
}
