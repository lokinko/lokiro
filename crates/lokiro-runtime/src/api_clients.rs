//! Official API clients for OpenAI Responses API (`CodexApiAdapter`, Semaphore `< 16`)
//! and Google Gemini API (`GeminiApiAdapter` via `X-Goog-Api-Key`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use futures::StreamExt;
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::sync::{Semaphore, mpsc};

use lokiro_core::{
    AgentProvider, AgentTransport, LlmUsageStats, LokiroError, LokiroResult, ReasoningEffort,
    default_context_window, estimate_tokens, extract_usage_from_json,
};

use crate::adapter::{
    AdapterEvent, BoxFuture, ConversationTurn, ExecutionContext, ExecutionOutcome, RuntimeAdapter,
    RuntimeHealth, SessionContinuation, detect_local_runtimes,
};

/// Hard ceiling enforced by Lokiro for parallel Codex Responses API calls (`< 16`).
pub const MAX_CODEX_API_CONCURRENCY: usize = 15;
pub const DEFAULT_OPENAI_RESPONSES_URL: &str = "https://api.openai.com/v1/responses";
pub const DEFAULT_CODEX_API_MODEL: &str = "gpt-4.1";

/// Maximum length accepted by OpenAI Responses API `prompt_cache_key`.
pub const MAX_PROMPT_CACHE_KEY_LEN: usize = 64;

pub const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
pub const DEFAULT_GEMINI_MODEL: &str = "gemini-2.5-flash";

/// Default token budget applied when replaying multi-turn `conversation_history` to Gemini API.
pub const DEFAULT_GEMINI_HISTORY_TOKEN_BUDGET: usize = 24_000;

/// Standard FIPS 180-4 SHA-256 lowercase hex digest (zero external dependency to keep Cargo.lock untouched).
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

/// Normalizes an arbitrary cache key into a deterministic `<= 64`-character ASCII string
/// suitable for OpenAI `prompt_cache_key`.
///
/// Keys already `<= 64` ASCII bytes are returned unchanged (trimmed). Longer or non-ASCII keys
/// are deterministically hashed via SHA-256 (`<prefix_up_to_31>:<sha256_32>`).
pub fn normalize_prompt_cache_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.len() <= MAX_PROMPT_CACHE_KEY_LEN && trimmed.is_ascii() {
        return trimmed.to_string();
    }
    let hex_full = sha256_hex(trimmed.as_bytes());
    let hash32 = &hex_full[..32];
    let prefix_raw: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '-' | '_' | '.'))
        .take(31)
        .collect();
    let prefix = if prefix_raw.is_empty() {
        "lokiro"
    } else {
        prefix_raw.as_str()
    };
    format!("{prefix}:{hash32}")
}

fn dedup_prompt_against_system(system_prompt: Option<&str>, prompt: &str) -> String {
    let Some(sys) = system_prompt.map(str::trim).filter(|s| !s.is_empty()) else {
        return prompt.to_string();
    };
    if let Some(rest) = prompt.trim_start().strip_prefix(sys) {
        let cleaned = rest.trim_start_matches(['\r', '\n', ' ', '\t']);
        if !cleaned.is_empty() {
            return cleaned.to_string();
        }
    }
    prompt.to_string()
}

fn truncate_text_utf8_tokens(text: &str, max_tokens: usize) -> String {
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

/// Deterministically bounds a multi-turn Gemini `conversation_history` to `max_tokens`
/// using an anchor-preserving sliding window so long conversations do not grow quadratically.
pub fn compact_gemini_conversation_history(
    history: &[ConversationTurn],
    max_tokens: usize,
) -> Vec<ConversationTurn> {
    if history.is_empty() || max_tokens == 0 {
        return Vec::new();
    }

    let total_tokens: usize = history.iter().map(|t| estimate_tokens(&t.text)).sum();
    if total_tokens <= max_tokens {
        return history.to_vec();
    }

    if history.len() == 1 {
        let truncated = truncate_text_utf8_tokens(&history[0].text, max_tokens);
        return vec![ConversationTurn {
            role: history[0].role.clone(),
            text: truncated,
        }];
    }

    // Reserve an optional prefix anchor (first turn) when there are >= 3 turns and enough budget.
    let keep_anchor = history.len() >= 3 && max_tokens >= 64;
    let mut anchor_turn: Option<ConversationTurn> = None;
    let mut remaining = max_tokens;

    if keep_anchor {
        let anchor_budget = (max_tokens / 5).clamp(16, (max_tokens / 2).max(16));
        let anchor_text = truncate_text_utf8_tokens(&history[0].text, anchor_budget);
        let used = estimate_tokens(&anchor_text);
        if used > 0 && used < remaining {
            remaining -= used;
            anchor_turn = Some(ConversationTurn {
                role: history[0].role.clone(),
                text: anchor_text,
            });
        }
    }

    let start_idx = if anchor_turn.is_some() { 1 } else { 0 };
    // Reserve modest space for a compaction marker turn if middle turns end up omitted.
    let marker_reserve = if remaining > 40 { 24 } else { 0 };
    let mut tail_budget = remaining.saturating_sub(marker_reserve);
    let mut recent_rev: Vec<ConversationTurn> = Vec::new();
    let mut first_kept_tail_idx = history.len();

    for idx in (start_idx..history.len()).rev() {
        let turn = &history[idx];
        let tok = estimate_tokens(&turn.text);
        if tok <= tail_budget {
            tail_budget -= tok;
            recent_rev.push(turn.clone());
            first_kept_tail_idx = idx;
        } else if recent_rev.is_empty() && tail_budget > 0 {
            let truncated = truncate_text_utf8_tokens(&turn.text, tail_budget);
            let used = estimate_tokens(&truncated);
            tail_budget = tail_budget.saturating_sub(used);
            recent_rev.push(ConversationTurn {
                role: turn.role.clone(),
                text: truncated,
            });
            first_kept_tail_idx = idx;
            break;
        } else {
            break;
        }
    }

    recent_rev.reverse();
    let dropped_count = first_kept_tail_idx.saturating_sub(start_idx);

    let mut result = Vec::with_capacity(recent_rev.len() + 2);
    if let Some(anchor) = anchor_turn {
        result.push(anchor);
    }

    if dropped_count > 0 {
        let marker_budget = tail_budget.saturating_add(marker_reserve);
        if marker_budget > 0 {
            let marker_raw = format!(
                "[Compacted {dropped_count} earlier conversation turn(s) to preserve bounded context]"
            );
            let marker_text = truncate_text_utf8_tokens(&marker_raw, marker_budget);
            if !marker_text.is_empty() {
                result.push(ConversationTurn {
                    role: "user".to_string(),
                    text: marker_text,
                });
            }
        }
    }

    result.extend(recent_rev);
    result
}

/// Native `reqwest` SSE client for OpenAI `POST /v1/responses`, strictly gated to `< 16` concurrent calls.
#[derive(Debug, Clone)]
pub struct CodexApiAdapter {
    client: reqwest::Client,
    endpoint_url: String,
    default_model: String,
    max_concurrency: usize,
    semaphore: Arc<Semaphore>,
}

impl Default for CodexApiAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl CodexApiAdapter {
    /// Creates an adapter with the maximum allowed concurrency (`15`, strictly `< 16`).
    pub fn new() -> Self {
        Self {
            client: crate::shared_http_client(),
            endpoint_url: DEFAULT_OPENAI_RESPONSES_URL.to_string(),
            default_model: DEFAULT_CODEX_API_MODEL.to_string(),
            max_concurrency: MAX_CODEX_API_CONCURRENCY,
            semaphore: Arc::new(Semaphore::new(MAX_CODEX_API_CONCURRENCY)),
        }
    }

    /// Creates an adapter with a custom concurrency cap, rejecting `0` or `>= 16`.
    pub fn with_concurrency(max_concurrency: usize) -> LokiroResult<Self> {
        if max_concurrency == 0 || max_concurrency >= 16 {
            return Err(LokiroError::Validation(format!(
                "CodexApiAdapter concurrency must be in 1..=15 (strictly < 16), got {max_concurrency}"
            )));
        }
        Ok(Self {
            client: crate::shared_http_client(),
            endpoint_url: DEFAULT_OPENAI_RESPONSES_URL.to_string(),
            default_model: DEFAULT_CODEX_API_MODEL.to_string(),
            max_concurrency,
            semaphore: Arc::new(Semaphore::new(max_concurrency)),
        })
    }

    pub fn with_endpoint(mut self, endpoint_url: impl Into<String>) -> Self {
        self.endpoint_url = endpoint_url.into();
        self
    }

    pub fn with_default_model(mut self, model: impl Into<String>) -> Self {
        self.default_model = model.into();
        self
    }

    pub fn max_concurrency(&self) -> usize {
        self.max_concurrency
    }

    pub fn semaphore(&self) -> &Arc<Semaphore> {
        &self.semaphore
    }

    /// Normalizes a raw cache key into a deterministic `<= 64`-character `prompt_cache_key`.
    pub fn normalize_prompt_cache_key(raw: &str) -> String {
        normalize_prompt_cache_key(raw)
    }

    /// Parses one SSE event (`event:` + `data:`) from the OpenAI `/v1/responses` stream.
    pub fn parse_sse_event(
        step_id: &str,
        event_name: Option<&str>,
        data: &str,
    ) -> Option<AdapterEvent> {
        let trimmed = data.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            return None;
        }

        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            return None;
        };

        let kind = val
            .get("type")
            .and_then(Value::as_str)
            .or(event_name)
            .unwrap_or("");

        match kind {
            "response.created" => {
                let resp_id = val
                    .get("response")
                    .and_then(|r| r.get("id"))
                    .or_else(|| val.get("id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                resp_id.map(|id| AdapterEvent::ConversationState {
                    step_id: step_id.to_string(),
                    conversation_id: id.to_string(),
                    provider: AgentProvider::Codex,
                    model: val
                        .get("response")
                        .and_then(|r| r.get("model"))
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                    run_state: "RUN_STATE_RUNNING".to_string(),
                    summary: None,
                })
            }
            "response.output_text.delta" => {
                let text = val
                    .get("delta")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                Some(AdapterEvent::OutputDelta {
                    step_id: step_id.to_string(),
                    stream: "assistant".to_string(),
                    text,
                })
            }
            "response.function_call_arguments.delta" => Some(AdapterEvent::Progress {
                step_id: step_id.to_string(),
                percent: None,
                message: "streaming tool call arguments".to_string(),
            }),
            "response.completed" => {
                let summary = extract_responses_completed_text(&val);
                Some(AdapterEvent::Completed {
                    step_id: step_id.to_string(),
                    summary,
                    raw_output: Some(val),
                })
            }
            "response.failed" | "error" => {
                let error_msg = val
                    .get("error")
                    .and_then(|e| e.get("message").and_then(Value::as_str).or_else(|| e.as_str()))
                    .or_else(|| {
                        val.get("response")
                            .and_then(|r| r.get("error"))
                            .and_then(|e| e.get("message"))
                            .and_then(Value::as_str)
                    })
                    .unwrap_or("OpenAI Responses API error")
                    .to_string();
                Some(AdapterEvent::Failed {
                    step_id: step_id.to_string(),
                    error: error_msg,
                })
            }
            _ => None,
        }
    }
}

impl RuntimeAdapter for CodexApiAdapter {
    fn name(&self) -> &'static str {
        "codex-api"
    }

    fn provider(&self) -> AgentProvider {
        AgentProvider::Codex
    }

    fn transport(&self) -> AgentTransport {
        AgentTransport::CodexApi
    }

    fn health_check(&self) -> BoxFuture<'_, LokiroResult<RuntimeHealth>> {
        Box::pin(async { Ok(detect_local_runtimes().await) })
    }

    fn execute(
        &self,
        ctx: ExecutionContext,
        events: mpsc::Sender<AdapterEvent>,
    ) -> BoxFuture<'_, LokiroResult<ExecutionOutcome>> {
        Box::pin(async move {
            let api_key = std::env::var("OPENAI_API_KEY").map_err(|_| {
                LokiroError::Runtime(
                    "OPENAI_API_KEY environment variable is not set for CodexApiAdapter"
                        .to_string(),
                )
            })?;
            if api_key.trim().is_empty() {
                return Err(LokiroError::Runtime(
                    "OPENAI_API_KEY environment variable is empty".to_string(),
                ));
            }

            let step_id = ctx.step_id.clone();
            let _permit = self
                .semaphore
                .acquire()
                .await
                .map_err(|_| LokiroError::Internal("CodexApiAdapter semaphore closed".into()))?;

            let _ = events
                .send(AdapterEvent::Started {
                    step_id: step_id.clone(),
                    provider: AgentProvider::Codex,
                    transport: AgentTransport::CodexApi,
                })
                .await;

            let model = ctx
                .model
                .as_deref()
                .filter(|m| !m.trim().is_empty())
                .unwrap_or(&self.default_model);

            let prompt_cache_retention = ctx
                .metadata
                .get("prompt_cache_retention")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);

            let build_body = |use_continuation: bool, prompt_text: &str| -> Value {
                let effective_input =
                    dedup_prompt_against_system(ctx.system_prompt.as_deref(), prompt_text);
                let mut body = json!({
                    "model": model,
                    "input": effective_input,
                    "stream": true,
                });
                if let Some(effort) = ctx.effort {
                    body["reasoning"] = json!({ "effort": effort.as_str() });
                }
                if let Some(ref key) = ctx.cache_key {
                    let normalized = Self::normalize_prompt_cache_key(key);
                    if !normalized.is_empty() {
                        body["prompt_cache_key"] = json!(normalized);
                    }
                }
                if let Some(ref retention) = prompt_cache_retention {
                    body["prompt_cache_retention"] = json!(retention);
                }
                if let Some(ref sys) = ctx.system_prompt
                    && !sys.trim().is_empty()
                {
                    body["instructions"] = json!(sys);
                }
                if use_continuation && let Some(ref cont) = ctx.session_continuation {
                    let prev_id = match cont {
                        SessionContinuation::Resume { session_id }
                        | SessionContinuation::Fork { session_id } => session_id,
                    };
                    body["previous_response_id"] = json!(prev_id);
                }
                body
            };

            let mut body = build_body(ctx.session_continuation.is_some(), &ctx.prompt);
            let started_at = Instant::now();

            let mut resp = self
                .client
                .post(&self.endpoint_url)
                .bearer_auth(&api_key)
                .header("Accept", "text/event-stream")
                .json(&body)
                .send()
                .await
                .map_err(|err| {
                    LokiroError::Runtime(format!("OpenAI Responses request failed: {err}"))
                })?;

            if (resp.status() == StatusCode::BAD_REQUEST || resp.status() == StatusCode::NOT_FOUND)
                && ctx.session_continuation.is_some()
            {
                let fallback_raw = ctx
                    .metadata
                    .get("fallback_full_prompt")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&ctx.prompt);
                let fallback_prompt = if let Some(sys) = ctx
                    .system_prompt
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    fallback_raw
                        .strip_prefix(sys)
                        .map(str::trim_start)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(fallback_raw)
                } else {
                    fallback_raw
                };
                body = build_body(false, fallback_prompt);
                resp = self
                    .client
                    .post(&self.endpoint_url)
                    .bearer_auth(&api_key)
                    .header("Accept", "text/event-stream")
                    .json(&body)
                    .send()
                    .await
                    .map_err(|err| {
                        LokiroError::Runtime(format!(
                            "OpenAI Responses fallback request failed: {err}"
                        ))
                    })?;
            }

            if !resp.status().is_success() {
                let status = resp.status();
                let err_body = resp.text().await.unwrap_or_default();
                return Err(LokiroError::Runtime(format!(
                    "OpenAI Responses API HTTP {status}: {err_body}"
                )));
            }

            let mut stream = resp.bytes_stream();
            let mut buffer = String::new();
            let mut current_event: Option<String> = None;
            let mut data_lines: Vec<String> = Vec::new();
            let mut accumulated = String::new();
            let mut raw_completed: Option<Value> = None;
            let mut captured_response_id: Option<String> = None;
            let mut first_delta_at: Option<Instant> = None;

            while let Some(chunk_res) = stream.next().await {
                let chunk = chunk_res.map_err(|err| {
                    LokiroError::Runtime(format!("error reading OpenAI SSE stream: {err}"))
                })?;
                buffer.push_str(&String::from_utf8_lossy(&chunk));

                while let Some(pos) = buffer.find('\n') {
                    let mut line = buffer[..pos].to_string();
                    buffer.drain(..=pos);
                    if line.ends_with('\r') {
                        line.pop();
                    }

                    if line.is_empty() {
                        if !data_lines.is_empty() {
                            let payload = data_lines.join("\n");
                            if let Some(evt) = Self::parse_sse_event(
                                &step_id,
                                current_event.as_deref(),
                                &payload,
                            ) {
                                match &evt {
                                    AdapterEvent::ConversationState {
                                        conversation_id, ..
                                    } => {
                                        captured_response_id = Some(conversation_id.clone());
                                    }
                                    AdapterEvent::OutputDelta { text, .. } => {
                                        if first_delta_at.is_none() && !text.is_empty() {
                                            first_delta_at = Some(Instant::now());
                                        }
                                        accumulated.push_str(text);
                                    }
                                    AdapterEvent::Completed {
                                        summary,
                                        raw_output,
                                        ..
                                    } => {
                                        if accumulated.is_empty() && !summary.is_empty() {
                                            accumulated = summary.clone();
                                        }
                                        if let Some(raw) = raw_output
                                            && let Some(rid) = raw
                                                .get("response")
                                                .and_then(|r| r.get("id"))
                                                .or_else(|| raw.get("id"))
                                                .and_then(Value::as_str)
                                                .map(str::trim)
                                                .filter(|s| !s.is_empty())
                                        {
                                            captured_response_id = Some(rid.to_string());
                                        }
                                        raw_completed = raw_output.clone();
                                    }
                                    AdapterEvent::Failed { error, .. } => {
                                        let _ = events.send(evt.clone()).await;
                                        return Err(LokiroError::Runtime(error.clone()));
                                    }
                                    _ => {}
                                }
                                let _ = events.send(evt).await;
                            }
                            data_lines.clear();
                            current_event = None;
                        }
                        continue;
                    }

                    if let Some(ev) = line.strip_prefix("event:") {
                        current_event = Some(ev.trim().to_string());
                    } else if let Some(d) = line.strip_prefix("data:") {
                        data_lines.push(d.trim_start().to_string());
                    }
                }
            }

            if !data_lines.is_empty() {
                let payload = data_lines.join("\n");
                if let Some(evt) =
                    Self::parse_sse_event(&step_id, current_event.as_deref(), &payload)
                {
                    if let AdapterEvent::OutputDelta { text, .. } = &evt {
                        accumulated.push_str(text);
                    } else if let AdapterEvent::Completed { raw_output, .. } = &evt {
                        if let Some(raw) = raw_output
                            && let Some(rid) = raw
                                .get("response")
                                .and_then(|r| r.get("id"))
                                .or_else(|| raw.get("id"))
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                        {
                            captured_response_id = Some(rid.to_string());
                        }
                        raw_completed = raw_output.clone();
                    }
                    let _ = events.send(evt).await;
                }
            }

            let summary = if accumulated.trim().is_empty() {
                format!("Codex API completed task {}", ctx.task.id)
            } else {
                accumulated
            };

            if let Some(ref rid) = captured_response_id {
                let _ = events
                    .send(AdapterEvent::ConversationState {
                        step_id: step_id.clone(),
                        conversation_id: rid.clone(),
                        provider: AgentProvider::Codex,
                        model: Some(model.to_string()),
                        run_state: "RUN_STATE_IDLE".to_string(),
                        summary: Some(summary.clone()),
                    })
                    .await;
                let mut raw = raw_completed.unwrap_or_else(|| json!({}));
                if let Some(obj) = raw.as_object_mut() {
                    obj.insert("conversation_id".to_string(), json!(rid));
                }
                raw_completed = Some(raw);
            }

            let finished_at = Instant::now();
            let duration_ms = finished_at.duration_since(started_at).as_millis() as u64;
            let ttft_ms = first_delta_at.map(|t| t.duration_since(started_at).as_millis() as u64);
            let streaming_ms = first_delta_at.map(|t| finished_at.duration_since(t).as_millis() as u64);

            let mut usage = raw_completed
                .as_ref()
                .and_then(extract_usage_from_json)
                .unwrap_or_else(|| {
                    let sys_tokens = ctx
                        .system_prompt
                        .as_deref()
                        .map(estimate_tokens)
                        .unwrap_or(0) as u64;
                    let est_in = sys_tokens.saturating_add(estimate_tokens(&ctx.prompt) as u64);
                    let est_out = estimate_tokens(&summary) as u64;
                    LlmUsageStats {
                        model: Some(model.to_string()),
                        input_tokens: est_in,
                        output_tokens: est_out,
                        context_used_tokens: Some(est_in.saturating_add(est_out)),
                        estimated: true,
                        ..Default::default()
                    }
                });
            if usage.model.is_none() {
                usage.model = Some(model.to_string());
            }
            if usage.context_window.is_none() {
                usage.context_window = Some(default_context_window(
                    usage.model.as_deref().unwrap_or(model),
                ));
            }
            usage.ttft_ms = ttft_ms;
            usage.streaming_ms = streaming_ms;
            usage.duration_ms = duration_ms.max(1);

            let _ = events
                .send(AdapterEvent::Usage {
                    step_id: step_id.clone(),
                    usage: usage.clone(),
                })
                .await;

            Ok(ExecutionOutcome {
                step_id,
                summary,
                changed_files: Vec::new(),
                raw_output: raw_completed,
                usage: Some(usage),
                completed_at: Utc::now(),
            })
        })
    }
}

/// Official Google Gemini REST client authenticating exclusively via `X-Goog-Api-Key`.
#[derive(Debug, Clone)]
pub struct GeminiApiAdapter {
    client: reqwest::Client,
    base_url: String,
    default_model: String,
    max_retries: u32,
    max_history_tokens: usize,
}

impl Default for GeminiApiAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl GeminiApiAdapter {
    pub fn new() -> Self {
        Self {
            client: crate::shared_http_client(),
            base_url: DEFAULT_GEMINI_BASE_URL.to_string(),
            default_model: DEFAULT_GEMINI_MODEL.to_string(),
            max_retries: 2,
            max_history_tokens: DEFAULT_GEMINI_HISTORY_TOKEN_BUDGET,
        }
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into().trim_end_matches('/').to_string();
        self
    }

    pub fn with_default_model(mut self, model: impl Into<String>) -> Self {
        self.default_model = model.into();
        self
    }

    /// Configures the token budget applied when compacting multi-turn `conversation_history`.
    pub fn with_max_history_tokens(mut self, max_tokens: usize) -> Self {
        self.max_history_tokens = max_tokens;
        self
    }

    /// Deterministically compacts `conversation_history` to fit within `max_tokens`.
    pub fn compact_conversation_history(
        history: &[ConversationTurn],
        max_tokens: usize,
    ) -> Vec<ConversationTurn> {
        compact_gemini_conversation_history(history, max_tokens)
    }

    pub fn build_endpoint_url(&self, model: &str) -> String {
        format!("{}/models/{model}:generateContent", self.base_url)
    }

    /// Extracts concatenated candidate text from a Gemini `generateContent` JSON response.
    pub fn extract_response_text(val: &Value) -> String {
        let Some(candidates) = val.get("candidates").and_then(Value::as_array) else {
            return String::new();
        };
        let Some(first) = candidates.first() else {
            return String::new();
        };
        let Some(parts) = first
            .get("content")
            .and_then(|c| c.get("parts"))
            .and_then(Value::as_array)
        else {
            return String::new();
        };
        parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("")
    }
}

impl RuntimeAdapter for GeminiApiAdapter {
    fn name(&self) -> &'static str {
        "gemini-api"
    }

    fn provider(&self) -> AgentProvider {
        AgentProvider::Gemini
    }

    fn transport(&self) -> AgentTransport {
        AgentTransport::GeminiApi
    }

    fn health_check(&self) -> BoxFuture<'_, LokiroResult<RuntimeHealth>> {
        Box::pin(async { Ok(detect_local_runtimes().await) })
    }

    fn execute(
        &self,
        ctx: ExecutionContext,
        events: mpsc::Sender<AdapterEvent>,
    ) -> BoxFuture<'_, LokiroResult<ExecutionOutcome>> {
        Box::pin(async move {
            let api_key = std::env::var("GEMINI_API_KEY").map_err(|_| {
                LokiroError::Runtime(
                    "GEMINI_API_KEY environment variable is not set for GeminiApiAdapter"
                        .to_string(),
                )
            })?;
            if api_key.trim().is_empty() {
                return Err(LokiroError::Runtime(
                    "GEMINI_API_KEY environment variable is empty".to_string(),
                ));
            }

            let step_id = ctx.step_id.clone();
            let _ = events
                .send(AdapterEvent::Started {
                    step_id: step_id.clone(),
                    provider: AgentProvider::Gemini,
                    transport: AgentTransport::GeminiApi,
                })
                .await;

            let model = ctx
                .model
                .as_deref()
                .filter(|m| !m.trim().is_empty())
                .unwrap_or(&self.default_model);

            let url = self.build_endpoint_url(model);
            let history_budget = ctx
                .metadata
                .get("max_history_tokens")
                .and_then(Value::as_u64)
                .map(|v| v as usize)
                .unwrap_or(self.max_history_tokens);
            let compacted_history =
                Self::compact_conversation_history(&ctx.conversation_history, history_budget);

            let mut contents: Vec<Value> = compacted_history
                .iter()
                .map(|turn| {
                    let role = if turn.role == "assistant" || turn.role == "model" {
                        "model"
                    } else {
                        "user"
                    };
                    json!({
                        "role": role,
                        "parts": [{ "text": turn.text }]
                    })
                })
                .collect();
            let effective_prompt =
                dedup_prompt_against_system(ctx.system_prompt.as_deref(), &ctx.prompt);
            contents.push(json!({
                "role": "user",
                "parts": [
                    { "text": effective_prompt }
                ]
            }));

            let cached_content = ctx
                .metadata
                .get("gemini_cached_content")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);

            let build_gemini_body = |use_cached_content: bool| -> Value {
                let mut body = json!({
                    "contents": contents
                });
                if use_cached_content && let Some(ref cc) = cached_content {
                    body["cachedContent"] = json!(cc);
                } else if let Some(ref sys) = ctx.system_prompt
                    && !sys.trim().is_empty()
                {
                    body["systemInstruction"] = json!({
                        "parts": [{ "text": sys }]
                    });
                }
                if let Some(effort) = ctx.effort {
                    let thinking_budget = match effort {
                        ReasoningEffort::Minimal => 128,
                        ReasoningEffort::Low => 1024,
                        ReasoningEffort::Medium => 4096,
                        ReasoningEffort::High => 8192,
                        ReasoningEffort::XHigh => 16384,
                        ReasoningEffort::Max => 24576,
                    };
                    body["generationConfig"] = json!({
                        "thinkingConfig": {
                            "thinkingBudget": thinking_budget
                        }
                    });
                }
                body
            };

            let mut using_cached_content = cached_content.is_some();
            let mut body = build_gemini_body(using_cached_content);

            let session_id = ctx
                .session_continuation
                .as_ref()
                .map(|c| match c {
                    SessionContinuation::Resume { session_id }
                    | SessionContinuation::Fork { session_id } => session_id.clone(),
                })
                .or_else(|| ctx.cache_key.clone())
                .unwrap_or_else(|| format!("gemini-{}", ctx.task.id));

            let _ = events
                .send(AdapterEvent::ConversationState {
                    step_id: step_id.clone(),
                    conversation_id: session_id.clone(),
                    provider: AgentProvider::Gemini,
                    model: Some(model.to_string()),
                    run_state: "RUN_STATE_RUNNING".to_string(),
                    summary: None,
                })
                .await;

            let started_at = Instant::now();
            let mut attempt = 0u32;
            let mut resp_json: Value = loop {
                let resp = self
                    .client
                    .post(&url)
                    .header("X-Goog-Api-Key", &api_key)
                    .json(&body)
                    .send()
                    .await
                    .map_err(|err| {
                        LokiroError::Runtime(format!("Gemini API request failed: {err}"))
                    })?;

                let status = resp.status();
                if status.is_success() {
                    break resp.json::<Value>().await.map_err(|err| {
                        LokiroError::Runtime(format!("invalid Gemini API JSON response: {err}"))
                    })?;
                }

                if using_cached_content
                    && (status == StatusCode::BAD_REQUEST || status == StatusCode::NOT_FOUND)
                {
                    using_cached_content = false;
                    body = build_gemini_body(false);
                    let _ = events
                        .send(AdapterEvent::Progress {
                            step_id: step_id.clone(),
                            percent: None,
                            message: format!(
                                "Gemini cachedContent returned HTTP {status}; retrying with inline systemInstruction"
                            ),
                        })
                        .await;
                    continue;
                }

                let retryable =
                    status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::SERVICE_UNAVAILABLE;
                if retryable && attempt < self.max_retries {
                    attempt += 1;
                    let backoff_ms = 200u64 * (1u64 << attempt);
                    tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                    continue;
                }

                let err_body = resp.text().await.unwrap_or_default();
                let msg = format!("Gemini API HTTP {status}: {err_body}");
                let _ = events
                    .send(AdapterEvent::Failed {
                        step_id: step_id.clone(),
                        error: msg.clone(),
                    })
                    .await;
                return Err(LokiroError::Runtime(msg));
            };

            let text = Self::extract_response_text(&resp_json);
            if !text.is_empty() {
                let _ = events
                    .send(AdapterEvent::OutputDelta {
                        step_id: step_id.clone(),
                        stream: "assistant".to_string(),
                        text: text.clone(),
                    })
                    .await;
            }

            let summary = if text.trim().is_empty() {
                format!("Gemini API completed task {}", ctx.task.id)
            } else {
                text
            };

            if let Some(obj) = resp_json.as_object_mut() {
                obj.insert("conversation_id".to_string(), json!(session_id));
            }

            let _ = events
                .send(AdapterEvent::ConversationState {
                    step_id: step_id.clone(),
                    conversation_id: session_id,
                    provider: AgentProvider::Gemini,
                    model: Some(model.to_string()),
                    run_state: "RUN_STATE_IDLE".to_string(),
                    summary: Some(summary.clone()),
                })
                .await;

            let duration_ms = started_at.elapsed().as_millis() as u64;
            let mut usage = extract_usage_from_json(&resp_json).unwrap_or_else(|| {
                let sys_tokens = ctx
                    .system_prompt
                    .as_deref()
                    .map(estimate_tokens)
                    .unwrap_or(0) as u64;
                let history_tokens: u64 = ctx
                    .conversation_history
                    .iter()
                    .map(|t| estimate_tokens(&t.text) as u64)
                    .sum();
                let est_in = sys_tokens
                    .saturating_add(history_tokens)
                    .saturating_add(estimate_tokens(&ctx.prompt) as u64);
                let est_out = estimate_tokens(&summary) as u64;
                LlmUsageStats {
                    model: Some(model.to_string()),
                    input_tokens: est_in,
                    output_tokens: est_out,
                    context_used_tokens: Some(est_in.saturating_add(est_out)),
                    estimated: true,
                    ..Default::default()
                }
            });
            if usage.model.is_none() {
                usage.model = Some(model.to_string());
            }
            if usage.context_window.is_none() {
                usage.context_window = Some(default_context_window(
                    usage.model.as_deref().unwrap_or(model),
                ));
            }
            usage.duration_ms = duration_ms.max(1);

            let _ = events
                .send(AdapterEvent::Usage {
                    step_id: step_id.clone(),
                    usage: usage.clone(),
                })
                .await;

            let _ = events
                .send(AdapterEvent::Completed {
                    step_id: step_id.clone(),
                    summary: summary.clone(),
                    raw_output: Some(resp_json.clone()),
                })
                .await;

            Ok(ExecutionOutcome {
                step_id,
                summary,
                changed_files: Vec::new(),
                raw_output: Some(resp_json),
                usage: Some(usage),
                completed_at: Utc::now(),
            })
        })
    }
}

fn extract_responses_completed_text(val: &Value) -> String {
    let Some(output) = val
        .get("response")
        .and_then(|r| r.get("output"))
        .and_then(Value::as_array)
    else {
        return String::new();
    };

    let mut parts = Vec::new();
    for item in output {
        if let Some(content) = item.get("content").and_then(Value::as_array) {
            for c in content {
                if let Some(text) = c.get("text").and_then(Value::as_str) {
                    parts.push(text);
                }
            }
        }
    }
    parts.join("")
}
