//! Synchronizes real per-turn LLM usage and KV-cache metrics from Antigravity
//! conversation transcript logs (`<brain>/<conversation_id>/.system_generated/logs/transcript.jsonl`)
//! into Lokiro's `llm_usage_records` table.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};

use lokiro_core::{ AgentProvider, AgentTransport, AuditEvent, LlmUsageRecord, default_context_window, estimate_tokens };
use lokiro_store::Store;

/// Default short TTL for skipping redundant workspace telemetry scans when `(workspace_id, latest_seq)` is unchanged.
pub const WORKSPACE_TELEMETRY_SYNC_DEDUP_TTL: Duration = Duration::from_secs(20);
const MAX_WORKSPACE_TELEMETRY_SYNC_CACHE_ENTRIES: usize = 256;

type TranscriptCacheKey = (String, PathBuf, Option<String>, usize, Option<String>, String);
type TranscriptFingerprint = (u64, u128);
type WorkspaceSyncCacheKey = (PathBuf, String);

#[derive(Debug, Clone, Copy)]
struct WorkspaceSyncFingerprint {
    max_audit_seq: i64,
    event_count: usize,
    synced_at: Instant,
}

fn workspace_telemetry_sync_dedup_ttl() -> Duration {
    if let Ok(raw) = std::env::var("LOKIRO_TELEMETRY_SYNC_DEDUP_TTL_SECS")
        && let Ok(secs) = raw.trim().parse::<u64>()
    {
        return Duration::from_secs(secs);
    }
    WORKSPACE_TELEMETRY_SYNC_DEDUP_TTL
}

fn workspace_sync_cache() -> &'static Mutex<HashMap<WorkspaceSyncCacheKey, WorkspaceSyncFingerprint>> {
    static CACHE: OnceLock<Mutex<HashMap<WorkspaceSyncCacheKey, WorkspaceSyncFingerprint>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Invalidates cached `(brain_dir, workspace_id, max_audit_seq)` telemetry sync fingerprints.
pub fn invalidate_workspace_telemetry_sync_cache(workspace_id: Option<&str>) {
    if let Ok(mut guard) = workspace_sync_cache().lock() {
        if let Some(ws_id) = workspace_id {
            guard.retain(|(_, cached_ws), _| cached_ws != ws_id);
        } else {
            guard.clear();
        }
    }
}

fn transcript_fingerprint_cache() -> &'static Mutex<HashMap<TranscriptCacheKey, TranscriptFingerprint>>
{
    static CACHE: OnceLock<Mutex<HashMap<TranscriptCacheKey, TranscriptFingerprint>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Debug, Deserialize)]
struct MinimalToolCall { #[serde(default)] name: Option<String> }

#[derive(Debug, Deserialize)]
struct MinimalTranscriptLine {
    #[serde(rename = "type", default)] kind: Option<String>,
    #[serde(default)] created_at: Option<String>,
    #[serde(default)] content: Option<String>,
    #[serde(default)] step_index: Option<u64>,
    #[serde(default)] model: Option<String>,
    #[serde(default)] input_tokens: Option<u64>,
    #[serde(default)] cache_read_tokens: Option<u64>,
    #[serde(default)] cache_write_tokens: Option<u64>,
    #[serde(default)] cache_creation_input_tokens: Option<u64>,
    #[serde(default)] output_tokens: Option<u64>,
    #[serde(default)] thinking_tokens: Option<u64>,
    #[serde(default)] thinking_output_tokens: Option<u64>,
    #[serde(default)] thinking: Option<String>,
    #[serde(default)] tool_calls: Option<Vec<MinimalToolCall>>,
}

/// Resolves the local Antigravity `brain` root directory, respecting `ANTIGRAVITY_BRAIN_DIR`
/// override (used in tests) and otherwise checking `%USERPROFILE%\.gemini\antigravity\brain`
/// or `$HOME/.gemini/antigravity/brain`.
pub fn resolve_antigravity_brain_dir() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("ANTIGRAVITY_BRAIN_DIR") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() { return Some(PathBuf::from(trimmed)); }
    }

    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from)?;
    let candidate = home.join(".gemini").join("antigravity").join("brain");
    candidate.is_dir().then_some(candidate)
}

#[derive(Debug, Clone)]
pub struct ConversationBinding {
    pub workspace_id: String,
    pub primary_task_id: Option<String>,
    pub candidate_task_ids: Vec<String>,
    pub run_id: Option<String>,
    pub agent_id: Option<String>,
    pub phase: String,
    pub fallback_model: Option<String>,
}

/// Scans `audit_events` for Antigravity `conversation_id`s, parses their local `transcript.jsonl`
/// turns, and idempotently upserts them into SQLite (`llm_usage_records`).
///
/// Deduplicates repeated calls for the same `(brain_dir, workspace_id, max_audit_seq)` within a
/// short TTL so periodic dashboard polling avoids rescanning thousands of audit events & stat calls.
pub async fn sync_workspace_antigravity_telemetry(store: &Store, workspace_id: &str, audit_events: &[AuditEvent]) -> usize {
    if audit_events.is_empty() { return 0; }
    let Some(brain_dir) = resolve_antigravity_brain_dir() else { return 0; };

    let max_audit_seq = audit_events.iter().map(|ev| ev.seq).max().unwrap_or(0);
    let event_count = audit_events.len();
    let dedup_ttl = workspace_telemetry_sync_dedup_ttl();
    let ws_cache_key: WorkspaceSyncCacheKey = (brain_dir.clone(), workspace_id.to_string());

    if !dedup_ttl.is_zero()
        && let Ok(guard) = workspace_sync_cache().lock()
        && let Some(prev) = guard.get(&ws_cache_key)
        && prev.max_audit_seq == max_audit_seq
        && prev.event_count == event_count
        && prev.synced_at.elapsed() < dedup_ttl
    {
        return 0;
    }

    let mut bindings: BTreeMap<String, ConversationBinding> = BTreeMap::new();
    for ev in audit_events {
        let Some(conv_id) = ev.payload.get("conversation_id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
        else { continue; };

        // Ignore non-Antigravity providers if explicitly specified.
        if let Some(prov) = ev.payload.get("provider").and_then(Value::as_str)
            && !prov.eq_ignore_ascii_case("antigravity")
        { continue; }

        let phase = ev.payload.get("phase").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).unwrap_or("executing").to_string();

        let model = ev.payload.get("effective_model").or_else(|| ev.payload.get("actual_model")).or_else(|| ev.payload.get("model")).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string);

        let entry = bindings.entry(conv_id.to_string()).or_insert_with(|| ConversationBinding {
                workspace_id: workspace_id.to_string(), primary_task_id: ev.task_id.clone(), candidate_task_ids: Vec::new(), run_id: ev.run_id.clone(), agent_id: ev.agent_id.clone(), phase: phase.clone(), fallback_model: model.clone(),
            });

        if entry.primary_task_id.is_none() { entry.primary_task_id = ev.task_id.clone(); }
        if let Some(ref tid) = ev.task_id
            && !entry.candidate_task_ids.contains(tid)
        { entry.candidate_task_ids.push(tid.clone()); }
        if entry.run_id.is_none() { entry.run_id = ev.run_id.clone(); }
        if entry.agent_id.is_none() { entry.agent_id = ev.agent_id.clone(); }
        if model.is_some() { entry.fallback_model = model; }
    }

    let mut all_records = Vec::new();
    for (conv_id, binding) in &bindings {
        let mut parsed = parse_conversation_transcript_if_changed(&brain_dir, conv_id, binding).await;
        all_records.append(&mut parsed);
    }

    let upserted = if all_records.is_empty() {
        Ok(0)
    } else {
        store.upsert_llm_usage_batch(all_records).await
    };

    match upserted {
        Ok(n) => {
            if !dedup_ttl.is_zero()
                && let Ok(mut guard) = workspace_sync_cache().lock()
            {
                if guard.len() >= MAX_WORKSPACE_TELEMETRY_SYNC_CACHE_ENTRIES {
                    guard.retain(|_, v| v.synced_at.elapsed() < dedup_ttl);
                    if guard.len() >= MAX_WORKSPACE_TELEMETRY_SYNC_CACHE_ENTRIES {
                        guard.clear();
                    }
                }
                guard.insert(
                    ws_cache_key,
                    WorkspaceSyncFingerprint { max_audit_seq, event_count, synced_at: Instant::now() },
                );
            }
            n
        }
        Err(err) => { tracing::warn!(error = %err, "failed to upsert Antigravity transcript telemetry batch"); 0 }
    }
}

/// Syncs a single Antigravity conversation's transcript turns right after execution finishes.
pub async fn sync_single_antigravity_conversation(store: &Store, conv_id: &str, binding: &ConversationBinding) -> usize {
    let Some(brain_dir) = resolve_antigravity_brain_dir() else { return 0; };
    let records = parse_conversation_transcript_if_changed(&brain_dir, conv_id, binding).await;
    if records.is_empty() { return 0; }
    match store.upsert_llm_usage_batch(records).await {
        Ok(n) => {
            invalidate_workspace_telemetry_sync_cache(Some(&binding.workspace_id));
            n
        }
        Err(err) => { tracing::warn!(error = %err, conv_id = %conv_id, "failed to sync single Antigravity conversation telemetry"); 0 }
    }
}

async fn parse_conversation_transcript_if_changed(brain_dir: &Path, conv_id: &str, binding: &ConversationBinding) -> Vec<LlmUsageRecord> {
    let transcript_path = brain_dir.join(conv_id).join(".system_generated").join("logs").join("transcript.jsonl");

    let Ok(meta) = tokio::fs::metadata(&transcript_path).await else { return Vec::new(); };
    let modified_nanos = meta.modified().ok().and_then(|ts| ts.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_nanos()).unwrap_or(0);
    let fingerprint: TranscriptFingerprint = (meta.len(), modified_nanos);
    let cache_key: TranscriptCacheKey = (binding.workspace_id.clone(), transcript_path.clone(), binding.primary_task_id.clone(), binding.candidate_task_ids.len(), binding.fallback_model.clone(), binding.phase.clone());

    if let Ok(guard) = transcript_fingerprint_cache().lock()
        && guard.get(&cache_key) == Some(&fingerprint)
    { return Vec::new(); }

    let records = parse_conversation_transcript(&transcript_path, conv_id, binding).await;

    if let Ok(mut guard) = transcript_fingerprint_cache().lock() { if guard.len() >= 512 { guard.clear(); } guard.insert(cache_key, fingerprint); }

    records
}

/// Idle gap threshold (in seconds) above which a mid-session KV-cache drop is annotated
/// as `idle_ttl_gap` in `LlmUsageRecord.metadata`.
pub const TRANSCRIPT_IDLE_TTL_GAP_SECONDS: i64 = 240;

pub async fn parse_conversation_transcript(transcript_path: &Path, conv_id: &str, binding: &ConversationBinding) -> Vec<LlmUsageRecord> {
    let Ok(file) = tokio::fs::File::open(transcript_path).await else { return Vec::new(); };

    let mut reader = BufReader::with_capacity(16 * 1024, file);
    let mut line = String::with_capacity(4096);
    let mut current_task_id = binding.primary_task_id.clone();
    let mut records = Vec::new();
    let mut seen_steps = HashSet::new();
    let mut pending_record: Option<(LlmUsageRecord, Option<DateTime<Utc>>)> = None;
    let mut parsed_idx: u64 = 0;
    let mut prev_turn_model: Option<String> = None;
    let mut prev_turn_ts: Option<DateTime<Utc>> = None;
    let mut prev_turn_total_input: u64 = 0;

    loop {
        line.clear();
        if reader.read_line(&mut line).await.unwrap_or(0) == 0 { break; }
        let trimmed = line.trim();
        if trimmed.is_empty() { continue; }
        let Ok(entry) = serde_json::from_str::<MinimalTranscriptLine>(trimmed) else { continue; };

        let line_ts = entry.created_at.as_deref().and_then(|s| DateTime::parse_from_rfc3339(s).ok()).map(|dt| dt.with_timezone(&Utc));

        if let Some((mut prev_rec, prev_ts)) = pending_record.take() {
            let duration_ms: u64 = match (prev_ts, line_ts) {
                (Some(t0), Some(t1)) if t1 > t0 => {
                    let delta = (t1 - t0).num_milliseconds();
                    if delta > 0 { (delta as u64).clamp(200, 180_000) } else { 0 }
                }
                _ => 0,
            };
            prev_rec.duration_ms = duration_ms;
            prev_rec.streaming_ms = (duration_ms > 0).then_some(duration_ms);
            records.push(prev_rec);
        }

        let current_idx = parsed_idx;
        parsed_idx = parsed_idx.saturating_add(1);

        if entry.kind.as_deref() == Some("USER_INPUT")
            && let Some(content) = entry.content.as_deref()
        { for tid in &binding.candidate_task_ids { if content.contains(tid.as_str()) { current_task_id = Some(tid.clone()); break; } } }

        let has_token_fields = entry.input_tokens.is_some()
            || entry.cache_read_tokens.is_some()
            || entry.output_tokens.is_some();
        if !has_token_fields { continue; }

        let input_tokens = entry.input_tokens.unwrap_or(0);
        let cache_read_tokens = entry.cache_read_tokens.unwrap_or(0);
        let cache_write_tokens = entry.cache_write_tokens.or(entry.cache_creation_input_tokens).unwrap_or(0);
        let output_tokens = entry.output_tokens.unwrap_or(0);

        let total_tokens = input_tokens.saturating_add(cache_read_tokens).saturating_add(cache_write_tokens).saturating_add(output_tokens);
        if total_tokens == 0 { continue; }

        let step_index = entry.step_index.unwrap_or(current_idx);
        if !seen_steps.insert(step_index) { continue; }

        let model = entry.model.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string).or_else(|| binding.fallback_model.clone()).unwrap_or_else(|| "antigravity".to_string());

        let thinking_tokens = entry.thinking_tokens.or(entry.thinking_output_tokens).unwrap_or_else(|| { entry.thinking.as_deref().filter(|t| !t.trim().is_empty()).map(|t| (estimate_tokens(t) as u64).min(output_tokens)).unwrap_or(0) });

        let tool_names: Vec<String> = entry.tool_calls.unwrap_or_default().into_iter().filter_map(|tc| tc.name).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();

        let created_at = line_ts.unwrap_or_else(Utc::now);
        let total_input = input_tokens.saturating_add(cache_read_tokens).saturating_add(cache_write_tokens);
        let context_window = Some(default_context_window(&model));
        let context_used_tokens = Some(total_input.saturating_add(output_tokens));

        let prev_turn_gap_sec = match (prev_turn_ts, line_ts) { (Some(t0), Some(t1)) => Some((t1 - t0).num_seconds().max(0)), _ => None };
        let model_switched = prev_turn_model.as_deref().is_some_and(|pm| !pm.eq_ignore_ascii_case(&model));
        let delta_in = total_input.saturating_sub(prev_turn_total_input);
        let recomputed_prefix = input_tokens.saturating_sub(delta_in);
        let is_cache_drop = prev_turn_total_input > 0
            && recomputed_prefix >= 500
            && (cache_read_tokens == 0 || recomputed_prefix.saturating_mul(5) >= prev_turn_total_input);
        let cache_drop_reason = if is_cache_drop {
            if model_switched { Some("model_switch") } else if prev_turn_gap_sec.is_some_and(|gap| gap > TRANSCRIPT_IDLE_TTL_GAP_SECONDS) {
                Some("idle_ttl_gap")
            } else { Some("prefix_invalidation") }
        } else { None };

        let mut metadata = json!({ "source": "antigravity_transcript", "conversation_id": conv_id, "step_index": step_index, "tool_names": tool_names, "model_switched": model_switched });
        if let Some(gap) = prev_turn_gap_sec { metadata["prev_turn_gap_sec"] = json!(gap); }
        if let Some(reason) = cache_drop_reason { metadata["cache_drop_reason"] = json!(reason); }

        prev_turn_model = Some(model.clone());
        prev_turn_ts = line_ts;
        prev_turn_total_input = total_input;

        pending_record = Some((
            LlmUsageRecord {
                id: format!("agy-transcript:{conv_id}:{step_index}"), workspace_id: binding.workspace_id.clone(), run_id: binding.run_id.clone(),
                task_id: current_task_id.clone(), step_id: Some(format!("turn-{step_index}")), agent_id: binding.agent_id.clone(), provider: AgentProvider::Antigravity,
                transport: AgentTransport::AntigravityConversation, model, phase: binding.phase.clone(), input_tokens, cache_read_tokens, cache_write_tokens, output_tokens,
                thinking_tokens, context_window, context_used_tokens, ttft_ms: None, streaming_ms: None, duration_ms: 0, tool_calls_count: tool_names.len() as u64,
                tool_exec_ms: 0, cost_usd: None, cache_savings_usd: None, estimated: false, metadata, created_at,
            },
            line_ts,
        ));
    }

    if let Some((prev_rec, _)) = pending_record { records.push(prev_rec); }

    records
}
