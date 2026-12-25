//! Synchronizes per-turn LLM usage and KV-cache metrics from Antigravity transcript logs into SQLite.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};

use lokiro_core::{AgentProvider, AgentTransport, AuditEvent, LlmUsageRecord, default_context_window, estimate_tokens, read_nonempty_json_str};
use lokiro_store::Store;

pub const WORKSPACE_TELEMETRY_SYNC_DEDUP_TTL: Duration = Duration::from_secs(20);
pub const TRANSCRIPT_IDLE_TTL_GAP_SECONDS: i64 = 240;
const MAX_WORKSPACE_TELEMETRY_SYNC_CACHE_ENTRIES: usize = 256;

type TranscriptCacheKey = (String, PathBuf, Option<String>, usize, Option<String>, String);
type TranscriptFingerprint = (u64, u128);
type WorkspaceSyncCacheKey = (PathBuf, String);

#[derive(Debug, Clone, Copy)]
struct WorkspaceSyncFingerprint { max_audit_seq: i64, event_count: usize, synced_at: Instant }

fn workspace_telemetry_sync_dedup_ttl() -> Duration {
    std::env::var("LOKIRO_TELEMETRY_SYNC_DEDUP_TTL_SECS").ok().and_then(|s| s.trim().parse().ok())
        .map_or(WORKSPACE_TELEMETRY_SYNC_DEDUP_TTL, Duration::from_secs)
}
fn workspace_sync_cache() -> &'static Mutex<HashMap<WorkspaceSyncCacheKey, WorkspaceSyncFingerprint>> {
    static CACHE: OnceLock<Mutex<HashMap<WorkspaceSyncCacheKey, WorkspaceSyncFingerprint>>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}
fn transcript_fingerprint_cache() -> &'static Mutex<HashMap<TranscriptCacheKey, TranscriptFingerprint>> {
    static CACHE: OnceLock<Mutex<HashMap<TranscriptCacheKey, TranscriptFingerprint>>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

pub fn invalidate_workspace_telemetry_sync_cache(workspace_id: Option<&str>) {
    if let Ok(mut g) = workspace_sync_cache().lock() {
        if let Some(ws_id) = workspace_id { g.retain(|(_, cached_ws), _| cached_ws != ws_id); } else { g.clear(); }
    }
}

#[derive(Debug, Deserialize)]
struct MinimalToolCall { #[serde(default)] name: Option<String> }
#[derive(Debug, Deserialize)]
struct MinimalTranscriptLine {
    #[serde(rename = "type", default)] kind: Option<String>, #[serde(default)] created_at: Option<String>,
    #[serde(default)] content: Option<String>, #[serde(default)] step_index: Option<u64>, #[serde(default)] model: Option<String>,
    #[serde(default)] input_tokens: Option<u64>, #[serde(default)] cache_read_tokens: Option<u64>,
    #[serde(default)] cache_write_tokens: Option<u64>, #[serde(default)] cache_creation_input_tokens: Option<u64>,
    #[serde(default)] output_tokens: Option<u64>, #[serde(default)] thinking_tokens: Option<u64>,
    #[serde(default)] thinking_output_tokens: Option<u64>, #[serde(default)] thinking: Option<String>,
    #[serde(default)] tool_calls: Option<Vec<MinimalToolCall>>,
}

pub fn resolve_antigravity_brain_dir() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("ANTIGRAVITY_BRAIN_DIR") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() { return Some(PathBuf::from(trimmed)); }
    }
    let dir = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from)?
        .join(".gemini").join("antigravity").join("brain");
    dir.is_dir().then_some(dir)
}

#[derive(Debug, Clone)]
pub struct ConversationBinding {
    pub workspace_id: String, pub primary_task_id: Option<String>, pub candidate_task_ids: Vec<String>,
    pub run_id: Option<String>, pub agent_id: Option<String>, pub phase: String, pub fallback_model: Option<String>,
}

pub async fn sync_workspace_antigravity_telemetry(store: &Store, workspace_id: &str, audit_events: &[AuditEvent]) -> usize {
    if audit_events.is_empty() { return 0; }
    let Some(brain_dir) = resolve_antigravity_brain_dir() else { return 0; };
    let (max_audit_seq, event_count, dedup_ttl) = (audit_events.iter().map(|ev| ev.seq).max().unwrap_or(0), audit_events.len(), workspace_telemetry_sync_dedup_ttl());
    let ws_cache_key: WorkspaceSyncCacheKey = (brain_dir.clone(), workspace_id.to_string());

    if !dedup_ttl.is_zero()
        && let Ok(g) = workspace_sync_cache().lock()
        && let Some(prev) = g.get(&ws_cache_key)
        && prev.max_audit_seq == max_audit_seq && prev.event_count == event_count && prev.synced_at.elapsed() < dedup_ttl
    { return 0; }

    let mut bindings: BTreeMap<String, ConversationBinding> = BTreeMap::new();
    for ev in audit_events {
        let Some(conv_id) = read_nonempty_json_str(&ev.payload, "conversation_id") else { continue; };
        if ev.payload.get("provider").and_then(Value::as_str).is_some_and(|p| !p.eq_ignore_ascii_case("antigravity")) { continue; }
        let phase = read_nonempty_json_str(&ev.payload, "phase").unwrap_or_else(|| "executing".to_string());
        let model = ["effective_model", "actual_model", "model"].iter().find_map(|k| read_nonempty_json_str(&ev.payload, k));
        let entry = bindings.entry(conv_id).or_insert_with(|| ConversationBinding {
            workspace_id: workspace_id.to_string(), primary_task_id: ev.task_id.clone(), candidate_task_ids: Vec::new(),
            run_id: ev.run_id.clone(), agent_id: ev.agent_id.clone(), phase: phase.clone(), fallback_model: model.clone(),
        });
        if entry.primary_task_id.is_none() { entry.primary_task_id = ev.task_id.clone(); }
        if let Some(ref tid) = ev.task_id && !entry.candidate_task_ids.contains(tid) { entry.candidate_task_ids.push(tid.clone()); }
        if entry.run_id.is_none() { entry.run_id = ev.run_id.clone(); }
        if entry.agent_id.is_none() { entry.agent_id = ev.agent_id.clone(); }
        if model.is_some() { entry.fallback_model = model; }
    }

    let mut all_records = Vec::new();
    for (conv_id, binding) in &bindings { all_records.extend(parse_conversation_transcript_if_changed(&brain_dir, conv_id, binding).await); }
    let upserted = if all_records.is_empty() { Ok(0) } else { store.upsert_llm_usage_batch(all_records).await };
    match upserted {
        Ok(n) => {
            if !dedup_ttl.is_zero() && let Ok(mut g) = workspace_sync_cache().lock() {
                if g.len() >= MAX_WORKSPACE_TELEMETRY_SYNC_CACHE_ENTRIES {
                    g.retain(|_, v| v.synced_at.elapsed() < dedup_ttl);
                    if g.len() >= MAX_WORKSPACE_TELEMETRY_SYNC_CACHE_ENTRIES { g.clear(); }
                }
                g.insert(ws_cache_key, WorkspaceSyncFingerprint { max_audit_seq, event_count, synced_at: Instant::now() });
            }
            n
        }
        Err(err) => { tracing::warn!(error = %err, "failed to upsert Antigravity transcript telemetry batch"); 0 }
    }
}

pub async fn sync_single_antigravity_conversation(store: &Store, conv_id: &str, binding: &ConversationBinding) -> usize {
    let Some(brain_dir) = resolve_antigravity_brain_dir() else { return 0; };
    let records = parse_conversation_transcript_if_changed(&brain_dir, conv_id, binding).await;
    if records.is_empty() { return 0; }
    match store.upsert_llm_usage_batch(records).await {
        Ok(n) => { invalidate_workspace_telemetry_sync_cache(Some(&binding.workspace_id)); n }
        Err(err) => { tracing::warn!(error = %err, conv_id = %conv_id, "failed to sync single Antigravity conversation telemetry"); 0 }
    }
}

async fn parse_conversation_transcript_if_changed(brain_dir: &Path, conv_id: &str, binding: &ConversationBinding) -> Vec<LlmUsageRecord> {
    let path = brain_dir.join(conv_id).join(".system_generated").join("logs").join("transcript.jsonl");
    let Ok(meta) = tokio::fs::metadata(&path).await else { return Vec::new(); };
    let fingerprint = (meta.len(), meta.modified().ok().and_then(|ts| ts.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos()));
    let key: TranscriptCacheKey = (binding.workspace_id.clone(), path.clone(), binding.primary_task_id.clone(), binding.candidate_task_ids.len(), binding.fallback_model.clone(), binding.phase.clone());
    if let Ok(g) = transcript_fingerprint_cache().lock() && g.get(&key) == Some(&fingerprint) { return Vec::new(); }
    let records = parse_conversation_transcript(&path, conv_id, binding).await;
    if let Ok(mut g) = transcript_fingerprint_cache().lock() { if g.len() >= 512 { g.clear(); } g.insert(key, fingerprint); }
    records
}

pub async fn parse_conversation_transcript(transcript_path: &Path, conv_id: &str, binding: &ConversationBinding) -> Vec<LlmUsageRecord> {
    let Ok(file) = tokio::fs::File::open(transcript_path).await else { return Vec::new(); };
    let (mut reader, mut line) = (BufReader::with_capacity(16 * 1024, file), String::with_capacity(4096));
    let (mut current_task_id, mut records, mut seen_steps) = (binding.primary_task_id.clone(), Vec::new(), HashSet::new());
    let mut pending_record: Option<(LlmUsageRecord, Option<DateTime<Utc>>)> = None;
    let (mut parsed_idx, mut prev_model, mut prev_ts, mut prev_in) = (0u64, None::<String>, None::<DateTime<Utc>>, 0u64);

    loop {
        line.clear();
        if reader.read_line(&mut line).await.unwrap_or(0) == 0 { break; }
        let trimmed = line.trim();
        if trimmed.is_empty() { continue; }
        let Ok(entry) = serde_json::from_str::<MinimalTranscriptLine>(trimmed) else { continue; };
        let line_ts = entry.created_at.as_deref().and_then(|s| DateTime::parse_from_rfc3339(s).ok()).map(|dt| dt.with_timezone(&Utc));

        if let Some((mut prev_rec, prev_line_ts)) = pending_record.take() {
            let duration_ms = prev_line_ts.zip(line_ts).filter(|(t0, t1)| t1 > t0)
                .and_then(|(t0, t1)| u64::try_from((t1 - t0).num_milliseconds()).ok()).filter(|&d| d > 0)
                .map_or(0, |d| d.clamp(200, 180_000));
            prev_rec.duration_ms = duration_ms;
            prev_rec.streaming_ms = (duration_ms > 0).then_some(duration_ms);
            records.push(prev_rec);
        }

        let current_idx = parsed_idx;
        parsed_idx = parsed_idx.saturating_add(1);
        if entry.kind.as_deref() == Some("USER_INPUT")
            && let Some(content) = entry.content.as_deref()
            && let Some(tid) = binding.candidate_task_ids.iter().find(|tid| content.contains(tid.as_str()))
        { current_task_id = Some(tid.clone()); }

        if entry.input_tokens.is_none() && entry.cache_read_tokens.is_none() && entry.output_tokens.is_none() { continue; }
        let (input_tokens, cache_read_tokens) = (entry.input_tokens.unwrap_or(0), entry.cache_read_tokens.unwrap_or(0));
        let (cache_write_tokens, output_tokens) = (entry.cache_write_tokens.or(entry.cache_creation_input_tokens).unwrap_or(0), entry.output_tokens.unwrap_or(0));
        let total_input = input_tokens.saturating_add(cache_read_tokens).saturating_add(cache_write_tokens);
        if total_input.saturating_add(output_tokens) == 0 { continue; }
        let step_index = entry.step_index.unwrap_or(current_idx);
        if !seen_steps.insert(step_index) { continue; }

        let model = entry.model.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string)
            .or_else(|| binding.fallback_model.clone()).unwrap_or_else(|| "antigravity".to_string());
        let thinking_tokens = entry.thinking_tokens.or(entry.thinking_output_tokens).unwrap_or_else(|| {
            entry.thinking.as_deref().filter(|t| !t.trim().is_empty()).map_or(0, |t| (estimate_tokens(t) as u64).min(output_tokens))
        });
        let tool_names: Vec<String> = entry.tool_calls.unwrap_or_default().into_iter().filter_map(|tc| tc.name).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();

        let prev_gap = prev_ts.zip(line_ts).map(|(t0, t1)| (t1 - t0).num_seconds().max(0));
        let model_switched = prev_model.as_deref().is_some_and(|pm| !pm.eq_ignore_ascii_case(&model));
        let recomputed = input_tokens.saturating_sub(total_input.saturating_sub(prev_in));
        let is_drop = prev_in > 0 && recomputed >= 500 && (cache_read_tokens == 0 || recomputed.saturating_mul(5) >= prev_in);
        let drop_reason = if !is_drop { None } else if model_switched { Some("model_switch") }
            else if prev_gap.is_some_and(|g| g > TRANSCRIPT_IDLE_TTL_GAP_SECONDS) { Some("idle_ttl_gap") } else { Some("prefix_invalidation") };

        let mut metadata = json!({ "source": "antigravity_transcript", "conversation_id": conv_id, "step_index": step_index, "tool_names": tool_names, "model_switched": model_switched });
        if let Some(gap) = prev_gap { metadata["prev_turn_gap_sec"] = json!(gap); }
        if let Some(reason) = drop_reason { metadata["cache_drop_reason"] = json!(reason); }

        prev_model = Some(model.clone()); prev_ts = line_ts; prev_in = total_input;
        pending_record = Some((LlmUsageRecord {
            id: format!("agy-transcript:{conv_id}:{step_index}"), workspace_id: binding.workspace_id.clone(),
            run_id: binding.run_id.clone(), task_id: current_task_id.clone(), step_id: Some(format!("turn-{step_index}")),
            agent_id: binding.agent_id.clone(), provider: AgentProvider::Antigravity,
            transport: AgentTransport::AntigravityConversation, context_window: Some(default_context_window(&model)),
            context_used_tokens: Some(total_input.saturating_add(output_tokens)), model, phase: binding.phase.clone(),
            input_tokens, cache_read_tokens, cache_write_tokens, output_tokens, thinking_tokens,
            ttft_ms: None, streaming_ms: None, duration_ms: 0, tool_calls_count: tool_names.len() as u64,
            tool_exec_ms: 0, cost_usd: None, cache_savings_usd: None, estimated: false, metadata,
            created_at: line_ts.unwrap_or_else(Utc::now),
        }, line_ts));
    }
    if let Some((prev_rec, _)) = pending_record { records.push(prev_rec); }
    records
}
