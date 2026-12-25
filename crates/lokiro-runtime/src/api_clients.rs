//! Official API clients for OpenAI Responses API (`CodexApiAdapter`, Semaphore `< 16`)
//! and Google Gemini API (`GeminiApiAdapter` via `X-Goog-Api-Key`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::sync::{Semaphore, mpsc};

use lokiro_core::{
    AgentProvider, AgentTransport, LokiroError, LokiroResult, ReasoningEffort, estimate_tokens,
    extract_usage_from_json, read_nonempty_json_str, sha256_hex, truncate_utf8_bytes,
};

use crate::adapter::{
    AdapterEvent, BoxFuture, ConversationTurn, EventSink, ExecutionContext, ExecutionOutcome,
    RuntimeAdapter, RuntimeHealth, UsageSpec, apply_working_dir_switch_context,
    detect_local_runtimes, extract_json_error_message, finish_execution, insert_conversation_id,
    strip_system_prefix,
};
use crate::non_empty_trimmed;

pub const MAX_CODEX_API_CONCURRENCY: usize = 15;
pub const DEFAULT_OPENAI_RESPONSES_URL: &str = "https://api.openai.com/v1/responses";
pub const DEFAULT_CODEX_API_MODEL: &str = "gpt-4.1";
pub const MAX_PROMPT_CACHE_KEY_LEN: usize = 64;
pub const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
pub const DEFAULT_GEMINI_MODEL: &str = "gemini-2.5-flash";
pub const DEFAULT_GEMINI_HISTORY_TOKEN_BUDGET: usize = 24_000;

/// Normalizes an arbitrary cache key into a deterministic `<= 64`-character ASCII string.
pub fn normalize_prompt_cache_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() { return String::new(); }
    if trimmed.len() <= MAX_PROMPT_CACHE_KEY_LEN && trimmed.is_ascii() { return trimmed.to_string(); }
    let hash32 = &sha256_hex(trimmed.as_bytes())[..32];
    let prefix: String = trimmed.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '-' | '_' | '.')).take(31).collect();
    format!("{}:{hash32}", if prefix.is_empty() { "lokiro" } else { &prefix })
}

/// Deterministically bounds a multi-turn Gemini `conversation_history` to `max_tokens`.
pub fn compact_gemini_conversation_history(history: &[ConversationTurn], max_tokens: usize) -> Vec<ConversationTurn> {
    if history.is_empty() || max_tokens == 0 { return Vec::new(); }
    if history.iter().map(|t| estimate_tokens(&t.text)).sum::<usize>() <= max_tokens { return history.to_vec(); }
    fn trunc(s: &str, max: usize) -> String { if max == 0 || s.is_empty() { String::new() } else { truncate_utf8_bytes(s, max.saturating_mul(4), "...") } }
    if history.len() == 1 {
        return vec![ConversationTurn { role: history[0].role.clone(), text: trunc(&history[0].text, max_tokens) }];
    }

    let mut remaining = max_tokens;
    let anchor = (history.len() >= 3 && max_tokens >= 64).then(|| {
        let text = trunc(&history[0].text, (max_tokens / 5).clamp(16, (max_tokens / 2).max(16)));
        let used = estimate_tokens(&text);
        (used > 0 && used < remaining).then(|| { remaining -= used; ConversationTurn { role: history[0].role.clone(), text } })
    }).flatten();

    let start_idx = usize::from(anchor.is_some());
    let marker_reserve = if remaining > 40 { 24 } else { 0 };
    let mut tail_budget = remaining.saturating_sub(marker_reserve);
    let (mut recent_rev, mut first_kept) = (Vec::new(), history.len());

    for idx in (start_idx..history.len()).rev() {
        let turn = &history[idx];
        let tok = estimate_tokens(&turn.text);
        if tok <= tail_budget {
            tail_budget -= tok;
            recent_rev.push(turn.clone());
            first_kept = idx;
        } else if recent_rev.is_empty() && tail_budget > 0 {
            let text = trunc(&turn.text, tail_budget);
            tail_budget = tail_budget.saturating_sub(estimate_tokens(&text));
            recent_rev.push(ConversationTurn { role: turn.role.clone(), text });
            first_kept = idx;
            break;
        } else { break; }
    }

    recent_rev.reverse();
    let dropped = first_kept.saturating_sub(start_idx);
    let mut out = Vec::with_capacity(recent_rev.len() + 2);
    if let Some(a) = anchor { out.push(a); }
    if dropped > 0 {
        let marker = trunc(&format!("[Compacted {dropped} earlier conversation turn(s) to preserve bounded context]"), tail_budget.saturating_add(marker_reserve));
        if !marker.is_empty() { out.push(ConversationTurn { role: "user".into(), text: marker }); }
    }
    out.extend(recent_rev);
    out
}

fn require_api_key(name: &str, adapter: &str) -> LokiroResult<String> {
    let val = std::env::var(name).map_err(|_| LokiroError::Runtime(format!("{name} environment variable is not set for {adapter}")))?;
    if val.trim().is_empty() { return Err(LokiroError::Runtime(format!("{name} environment variable is empty"))); }
    Ok(val)
}

fn extract_response_id(val: &Value) -> Option<&str> {
    val.get("response").and_then(|r| r.get("id")).or_else(|| val.get("id")).and_then(Value::as_str).and_then(non_empty_trimmed)
}

fn extract_responses_completed_text(val: &Value) -> String {
    val.get("response").and_then(|r| r.get("output")).and_then(Value::as_array)
        .map(|out| out.iter().filter_map(|i| i.get("content").and_then(Value::as_array)).flatten().filter_map(|c| c.get("text").and_then(Value::as_str)).collect())
        .unwrap_or_default()
}

struct ApiFinalize<'a> {
    provider: AgentProvider, model: &'a str, conv_id: Option<&'a str>, extra_in: u64,
    started_at: Instant, first_delta_at: Option<Instant>, emit_completed: bool,
}

async fn finalize_api_outcome(
    ctx: &ExecutionContext, sink: EventSink<'_>, text: String, label: &str, mut raw: Option<Value>, fin: ApiFinalize<'_>,
) -> ExecutionOutcome {
    let summary = if text.trim().is_empty() { format!("{label} completed task {}", ctx.task.id) } else { text };
    if let Some(cid) = fin.conv_id {
        insert_conversation_id(&mut raw, cid);
        sink.conv_state(cid, fin.provider, Some(fin.model.into()), "RUN_STATE_IDLE", Some(summary.clone())).await;
    }
    let sys_tokens = ctx.system_prompt.as_deref().map(estimate_tokens).unwrap_or(0) as u64;
    let prompt_tokens = sys_tokens.saturating_add(fin.extra_in).saturating_add(estimate_tokens(&ctx.prompt) as u64);
    let spec = UsageSpec {
        reported: raw.as_ref().and_then(extract_usage_from_json), model: fin.model, prompt_tokens,
        started_at: fin.started_at, first_delta_at: fin.first_delta_at, tool_calls: None,
    };
    finish_execution(sink, summary, raw, spec, fin.emit_completed).await
}

#[derive(Debug, Clone)]
pub struct CodexApiAdapter {
    client: reqwest::Client, endpoint_url: String, default_model: String,
    max_concurrency: usize, semaphore: Arc<Semaphore>,
}

impl Default for CodexApiAdapter { fn default() -> Self { Self::new() } }

impl CodexApiAdapter {
    pub fn new() -> Self {
        Self {
            client: crate::shared_http_client(), endpoint_url: DEFAULT_OPENAI_RESPONSES_URL.into(),
            default_model: DEFAULT_CODEX_API_MODEL.into(), max_concurrency: MAX_CODEX_API_CONCURRENCY,
            semaphore: Arc::new(Semaphore::new(MAX_CODEX_API_CONCURRENCY)),
        }
    }

    pub fn with_concurrency(max_concurrency: usize) -> LokiroResult<Self> {
        if max_concurrency == 0 || max_concurrency >= 16 {
            return Err(LokiroError::Validation(format!("CodexApiAdapter concurrency must be in 1..=15 (strictly < 16), got {max_concurrency}")));
        }
        Ok(Self { max_concurrency, semaphore: Arc::new(Semaphore::new(max_concurrency)), ..Self::new() })
    }

    pub fn with_endpoint(mut self, endpoint_url: impl Into<String>) -> Self { self.endpoint_url = endpoint_url.into(); self }
    pub fn with_default_model(mut self, model: impl Into<String>) -> Self { self.default_model = model.into(); self }
    pub fn max_concurrency(&self) -> usize { self.max_concurrency }
    pub fn semaphore(&self) -> &Arc<Semaphore> { &self.semaphore }
    pub fn normalize_prompt_cache_key(raw: &str) -> String { normalize_prompt_cache_key(raw) }

    pub fn parse_sse_event(step_id: &str, event_name: Option<&str>, data: &str) -> Option<AdapterEvent> {
        let trimmed = data.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" { return None; }
        let val = serde_json::from_str::<Value>(trimmed).ok()?;
        match val.get("type").and_then(Value::as_str).or(event_name).unwrap_or("") {
            "response.created" => extract_response_id(&val).map(|id| AdapterEvent::ConversationState {
                step_id: step_id.into(), conversation_id: id.into(), provider: AgentProvider::Codex,
                model: val.get("response").and_then(|r| r.get("model")).and_then(Value::as_str).map(Into::into),
                run_state: "RUN_STATE_RUNNING".into(), summary: None,
            }),
            "response.output_text.delta" => Some(AdapterEvent::OutputDelta {
                step_id: step_id.into(), stream: "assistant".into(), text: val.get("delta").and_then(Value::as_str).unwrap_or("").into(),
            }),
            "response.function_call_arguments.delta" => Some(AdapterEvent::Progress {
                step_id: step_id.into(), percent: None, message: "streaming tool call arguments".into(),
            }),
            "response.completed" => Some(AdapterEvent::Completed {
                step_id: step_id.into(), summary: extract_responses_completed_text(&val), raw_output: Some(val),
            }),
            "response.failed" | "error" => Some(AdapterEvent::Failed {
                step_id: step_id.into(), error: extract_json_error_message(&val).unwrap_or_else(|| "OpenAI Responses API error".into()),
            }),
            _ => None,
        }
    }
}

#[derive(Default)]
struct SseResult { accumulated: String, raw_completed: Option<Value>, response_id: Option<String>, first_delta_at: Option<Instant> }

impl SseResult {
    async fn flush(&mut self, step_id: &str, event_name: Option<&str>, data: &mut Vec<String>, allow_fail: bool, sink: EventSink<'_>) -> LokiroResult<()> {
        if data.is_empty() { return Ok(()); }
        let payload = data.join("\n");
        data.clear();
        if let Some(evt) = CodexApiAdapter::parse_sse_event(step_id, event_name, &payload) {
            match &evt {
                AdapterEvent::ConversationState { conversation_id, .. } => self.response_id = Some(conversation_id.clone()),
                AdapterEvent::OutputDelta { text, .. } => {
                    if !text.is_empty() { self.first_delta_at.get_or_insert_with(Instant::now); }
                    self.accumulated.push_str(text);
                }
                AdapterEvent::Completed { summary, raw_output, .. } => {
                    if self.accumulated.is_empty() && !summary.is_empty() { self.accumulated = summary.clone(); }
                    if let Some(rid) = raw_output.as_ref().and_then(extract_response_id) { self.response_id = Some(rid.into()); }
                    self.raw_completed = raw_output.clone();
                }
                AdapterEvent::Failed { error, .. } if allow_fail => { sink.send(evt.clone()).await; return Err(LokiroError::Runtime(error.clone())); }
                _ => {}
            }
            sink.send(evt).await;
        }
        Ok(())
    }
}

async fn consume_openai_sse(mut resp: reqwest::Response, step_id: &str, sink: EventSink<'_>) -> LokiroResult<SseResult> {
    let (mut buf, mut event, mut data, mut res) = (String::new(), None::<String>, Vec::new(), SseResult::default());
    while let Some(chunk) = resp.chunk().await.map_err(|err| LokiroError::Runtime(format!("error reading OpenAI SSE stream: {err}")))? {
        buf.push_str(&String::from_utf8_lossy(&chunk));
        while let Some(pos) = buf.find('\n') {
            let line = buf[..pos].trim_end_matches('\r').to_string();
            buf.drain(..=pos);
            if line.is_empty() { res.flush(step_id, event.as_deref(), &mut data, true, sink).await?; event = None; }
            else if let Some(ev) = line.strip_prefix("event:") { event = Some(ev.trim().into()); }
            else if let Some(d) = line.strip_prefix("data:") { data.push(d.trim_start().into()); }
        }
    }
    res.flush(step_id, event.as_deref(), &mut data, false, sink).await?;
    Ok(res)
}

impl RuntimeAdapter for CodexApiAdapter {
    fn name(&self) -> &'static str { "codex-api" }
    fn provider(&self) -> AgentProvider { AgentProvider::Codex }
    fn transport(&self) -> AgentTransport { AgentTransport::CodexApi }
    fn health_check(&self) -> BoxFuture<'_, LokiroResult<RuntimeHealth>> { Box::pin(async { Ok(detect_local_runtimes().await) }) }

    fn execute(&self, ctx: ExecutionContext, events: mpsc::Sender<AdapterEvent>) -> BoxFuture<'_, LokiroResult<ExecutionOutcome>> {
        Box::pin(async move {
            let api_key = require_api_key("OPENAI_API_KEY", "CodexApiAdapter")?;
            let _permit = self.semaphore.acquire().await.map_err(|_| LokiroError::Internal("CodexApiAdapter semaphore closed".into()))?;
            let sink = EventSink::new(&events, &ctx.step_id);
            sink.started(AgentProvider::Codex, AgentTransport::CodexApi).await;

            let model = ctx.effective_model(&self.default_model);
            let retention = read_nonempty_json_str(&ctx.metadata, "prompt_cache_retention");
            fn build_body(ctx: &ExecutionContext, model: &str, retention: Option<&str>, use_cont: bool, prompt_text: &str) -> Value {
                let delta = strip_system_prefix(ctx.system_prompt.as_deref(), prompt_text).to_string();
                let effective_input = if use_cont { apply_working_dir_switch_context(ctx, delta) } else { delta };
                let mut body = json!({ "model": model, "input": effective_input, "stream": true });
                if let Some(effort) = ctx.effort { body["reasoning"] = json!({ "effort": effort.as_str() }); }
                if let Some(norm) = ctx.cache_key.as_deref().map(CodexApiAdapter::normalize_prompt_cache_key).filter(|k| !k.is_empty()) { body["prompt_cache_key"] = json!(norm); }
                if let Some(r) = retention { body["prompt_cache_retention"] = json!(r); }
                if let Some(sys) = ctx.system_prompt.as_deref().and_then(non_empty_trimmed) { body["instructions"] = json!(sys); }
                if use_cont && let Some(ref cont) = ctx.session_continuation { body["previous_response_id"] = json!(cont.session_id()); }
                body
            }
            let send = |body: Value| self.client.post(&self.endpoint_url).bearer_auth(&api_key).header("Accept", "text/event-stream").json(&body).send();

            let started_at = Instant::now();
            let mut used_continuation = ctx.session_continuation.is_some();
            let mut resp = send(build_body(&ctx, model, retention.as_deref(), used_continuation, &ctx.prompt)).await
                .map_err(|err| LokiroError::Runtime(format!("OpenAI Responses request failed: {err}")))?;
            if matches!(resp.status(), StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND) && used_continuation {
                used_continuation = false;
                let fallback = read_nonempty_json_str(&ctx.metadata, "fallback_full_prompt").unwrap_or_else(|| ctx.prompt.clone());
                resp = send(build_body(&ctx, model, retention.as_deref(), false, &fallback)).await
                    .map_err(|err| LokiroError::Runtime(format!("OpenAI Responses fallback request failed: {err}")))?;
            }
            if !resp.status().is_success() {
                let status = resp.status();
                return Err(LokiroError::Runtime(format!("OpenAI Responses API HTTP {status}: {}", resp.text().await.unwrap_or_default())));
            }

            let mut sse = consume_openai_sse(resp, &ctx.step_id, sink).await?;
            let previous_response_id = used_continuation
                .then(|| ctx.session_continuation.as_ref().map(|c| c.session_id().to_string()))
                .flatten();
            if sse.response_id.is_none()
                && let Some(ref prev_id) = previous_response_id
            {
                sse.response_id = Some(prev_id.clone());
            }
            if let Some(ref prev_id) = previous_response_id {
                let raw_obj = sse.raw_completed.get_or_insert_with(|| json!({}));
                if let Some(map) = raw_obj.as_object_mut() {
                    map.entry("previous_response_id".to_string()).or_insert_with(|| json!(prev_id));
                }
            }
            let fin = ApiFinalize { provider: AgentProvider::Codex, model, conv_id: sse.response_id.as_deref(), extra_in: 0, started_at, first_delta_at: sse.first_delta_at, emit_completed: false };
            Ok(finalize_api_outcome(&ctx, sink, sse.accumulated, "Codex API", sse.raw_completed, fin).await)
        })
    }
}

#[derive(Debug, Clone)]
pub struct GeminiApiAdapter {
    client: reqwest::Client, base_url: String, default_model: String, max_retries: u32, max_history_tokens: usize,
}

impl Default for GeminiApiAdapter { fn default() -> Self { Self::new() } }

impl GeminiApiAdapter {
    pub fn new() -> Self {
        Self {
            client: crate::shared_http_client(), base_url: DEFAULT_GEMINI_BASE_URL.into(),
            default_model: DEFAULT_GEMINI_MODEL.into(), max_retries: 2, max_history_tokens: DEFAULT_GEMINI_HISTORY_TOKEN_BUDGET,
        }
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self { self.base_url = base_url.into().trim_end_matches('/').into(); self }
    pub fn with_default_model(mut self, model: impl Into<String>) -> Self { self.default_model = model.into(); self }
    pub fn with_max_history_tokens(mut self, max_tokens: usize) -> Self { self.max_history_tokens = max_tokens; self }
    pub fn compact_conversation_history(history: &[ConversationTurn], max_tokens: usize) -> Vec<ConversationTurn> { compact_gemini_conversation_history(history, max_tokens) }
    pub fn build_endpoint_url(&self, model: &str) -> String { format!("{}/models/{model}:generateContent", self.base_url) }

    pub fn extract_response_text(val: &Value) -> String {
        val.get("candidates").and_then(Value::as_array).and_then(|c| c.first())
            .and_then(|f| f.get("content")).and_then(|c| c.get("parts")).and_then(Value::as_array)
            .map(|parts| parts.iter().filter_map(|p| p.get("text").and_then(Value::as_str)).collect())
            .unwrap_or_default()
    }
}

impl RuntimeAdapter for GeminiApiAdapter {
    fn name(&self) -> &'static str { "gemini-api" }
    fn provider(&self) -> AgentProvider { AgentProvider::Gemini }
    fn transport(&self) -> AgentTransport { AgentTransport::GeminiApi }
    fn health_check(&self) -> BoxFuture<'_, LokiroResult<RuntimeHealth>> { Box::pin(async { Ok(detect_local_runtimes().await) }) }

    fn execute(&self, ctx: ExecutionContext, events: mpsc::Sender<AdapterEvent>) -> BoxFuture<'_, LokiroResult<ExecutionOutcome>> {
        Box::pin(async move {
            let api_key = require_api_key("GEMINI_API_KEY", "GeminiApiAdapter")?;
            let sink = EventSink::new(&events, &ctx.step_id);
            sink.started(AgentProvider::Gemini, AgentTransport::GeminiApi).await;

            let model = ctx.effective_model(&self.default_model);
            let url = self.build_endpoint_url(model);
            let budget = ctx.metadata.get("max_history_tokens").and_then(Value::as_u64).map(|v| v as usize).unwrap_or(self.max_history_tokens);
            let mut contents: Vec<Value> = Self::compact_conversation_history(&ctx.conversation_history, budget).into_iter().map(|t| {
                let trimmed_role = t.role.trim();
                let role = if trimmed_role.eq_ignore_ascii_case("assistant") || trimmed_role.eq_ignore_ascii_case("model") { "model" } else { "user" };
                json!({ "role": role, "parts": [{ "text": t.text }] })
            }).collect();
            let effective_prompt = apply_working_dir_switch_context(&ctx, strip_system_prefix(ctx.system_prompt.as_deref(), &ctx.prompt).to_string());
            contents.push(json!({ "role": "user", "parts": [{ "text": effective_prompt }] }));

            let cached_content = read_nonempty_json_str(&ctx.metadata, "gemini_cached_content");
            let build_body = |use_cached: bool| {
                let mut body = json!({ "contents": contents });
                if use_cached && let Some(ref cc) = cached_content { body["cachedContent"] = json!(cc); }
                else if let Some(sys) = ctx.system_prompt.as_deref().and_then(non_empty_trimmed) { body["systemInstruction"] = json!({ "parts": [{ "text": sys }] }); }
                if let Some(effort) = ctx.effort {
                    let tb = match effort {
                        ReasoningEffort::Minimal => 128, ReasoningEffort::Low => 1024, ReasoningEffort::Medium => 4096,
                        ReasoningEffort::High => 8192, ReasoningEffort::XHigh => 16384, ReasoningEffort::Max => 24576,
                    };
                    body["generationConfig"] = json!({ "thinkingConfig": { "thinkingBudget": tb } });
                }
                body
            };

            let (mut using_cached, mut attempt) = (cached_content.is_some(), 0u32);
            let mut body = build_body(using_cached);
            let session_id = ctx.session_continuation.as_ref().map(|c| c.session_id().to_string())
                .or_else(|| ctx.cache_key.clone()).unwrap_or_else(|| format!("gemini-{}", ctx.task.id));
            sink.conv_state(&session_id, AgentProvider::Gemini, Some(model.into()), "RUN_STATE_RUNNING", None).await;

            let started_at = Instant::now();
            let resp_json = loop {
                let resp = self.client.post(&url).header("X-Goog-Api-Key", &api_key).json(&body).send().await
                    .map_err(|err| LokiroError::Runtime(format!("Gemini API request failed: {err}")))?;
                let status = resp.status();
                if status.is_success() {
                    break resp.json::<Value>().await.map_err(|err| LokiroError::Runtime(format!("invalid Gemini API JSON response: {err}")))?;
                }
                if using_cached && matches!(status, StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND) {
                    using_cached = false;
                    body = build_body(false);
                    sink.progress(None, format!("Gemini cachedContent returned HTTP {status}; retrying with inline systemInstruction")).await;
                    continue;
                }
                if matches!(status, StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE) && attempt < self.max_retries {
                    attempt += 1;
                    tokio::time::sleep(Duration::from_millis(200u64 * (1u64 << attempt))).await;
                    continue;
                }
                let msg = format!("Gemini API HTTP {status}: {}", resp.text().await.unwrap_or_default());
                sink.failed(&msg).await;
                return Err(LokiroError::Runtime(msg));
            };

            let text = Self::extract_response_text(&resp_json);
            if !text.is_empty() { sink.delta("assistant", &text).await; }
            let hist_tokens: u64 = ctx.conversation_history.iter().map(|t| estimate_tokens(&t.text) as u64).sum();
            let fin = ApiFinalize { provider: AgentProvider::Gemini, model, conv_id: Some(&session_id), extra_in: hist_tokens, started_at, first_delta_at: None, emit_completed: true };
            Ok(finalize_api_outcome(&ctx, sink, text, "Gemini API", Some(resp_json), fin).await)
        })
    }
}
